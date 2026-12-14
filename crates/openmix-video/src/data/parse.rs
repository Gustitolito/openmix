//! In-memory selectors and bounded inspection of live payloads.
use super::{Payload, Preview};
use openmix_core::{
    DataBindingTargetKind, DataFieldBinding, DynamicFieldUpdate, InputDynamicFields,
};
use serde_json::Value;
use std::path::Component;

fn primitive(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => value.to_string(),
    }
}

/// Resolve a selector relative to the selected row. An explicit root index bypasses it.
#[must_use]
pub fn extract_json_value(root: &Value, selected_row: usize, selector: &str) -> Option<String> {
    let path = selector.strip_prefix('$').unwrap_or(selector);
    let path = path.strip_prefix('.').unwrap_or(path);
    let absolute = selector.starts_with("$[") || path.split('.').next()?.parse::<usize>().is_ok();
    let mut current = if root.is_array() && !absolute {
        root.get(selected_row)?
    } else {
        root
    };
    if path.is_empty() {
        return (selector == "$").then(|| primitive(current));
    }
    for part in path.split('.') {
        if part.is_empty() {
            return None;
        }
        let mut items = part.split('[');
        let key = items.next()?;
        if !key.is_empty() {
            current = if current.is_array() {
                current.get(key.parse::<usize>().ok()?)?
            } else {
                current.get(key)?
            };
        }
        for index in items {
            current = current.get(index.strip_suffix(']')?.parse::<usize>().ok()?)?;
        }
    }
    Some(primitive(current))
}

/// Decoded UTF-8 with end offsets, avoiding a heap allocation per field or empty row.
#[derive(Debug, Default)]
pub struct CsvTable {
    text: String,
    fields: Vec<usize>,
    rows: Vec<usize>,
    has_header: bool,
}

impl CsvTable {
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.len().saturating_sub(usize::from(self.has_header))
    }

    fn row(&self, n: usize) -> impl Iterator<Item = &str> {
        let end = self.rows.get(n).copied().unwrap_or_default();
        let start = n
            .checked_sub(1)
            .and_then(|i| self.rows.get(i))
            .copied()
            .unwrap_or_default();
        (start..end).map(|i| {
            let offset = i.checked_sub(1).map_or(0, |j| self.fields[j]);
            &self.text[offset..self.fields[i]]
        })
    }

    #[must_use]
    pub fn value(&self, row: usize, selector: &str) -> Option<&str> {
        let header = if self.has_header {
            self.row(0).position(|s| s == selector).or_else(|| {
                let folded = selector.to_lowercase();
                self.row(0).position(|s| {
                    if s.is_ascii() {
                        s.eq_ignore_ascii_case(selector)
                    } else {
                        s.to_lowercase() == folded
                    }
                })
            })
        } else {
            None
        };
        let index = header.or_else(|| selector.parse().ok())?;
        self.row(row.checked_add(usize::from(self.has_header))?)
            .nth(index)
    }

    #[must_use]
    pub fn preview_fields(&self, row: usize) -> Preview {
        let mut headers = self.row(0);
        self.row(row.saturating_add(usize::from(self.has_header)))
            .take(64)
            .enumerate()
            .map(|(i, v)| {
                let key = headers
                    .next()
                    .filter(|s| self.has_header && !s.is_empty())
                    .map_or_else(|| i.to_string(), bounded);
                (key, bounded(v))
            })
            .collect()
    }
}

/// Decode RFC 4180 quoting, retaining embedded delimiters, CRLFs and escaped quotes.
#[must_use]
pub fn parse_csv(text: &str, delimiter: char, has_header: bool) -> CsvTable {
    let mut table = CsvTable {
        has_header,
        ..CsvTable::default()
    };
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let mut quoted = false;
    let mut field_start = true;
    let mut pending = false;
    while let Some(c) = chars.next() {
        pending = true;
        if quoted {
            if c != '"' || chars.next_if_eq(&'"').is_some() {
                table.text.push(c);
            } else {
                quoted = false;
            }
        } else if c == '"' && field_start {
            quoted = true;
            field_start = false;
        } else if c == delimiter || matches!(c, '\r' | '\n') {
            table.fields.push(table.text.len());
            field_start = true;
            if c != delimiter {
                if c == '\r' {
                    chars.next_if_eq(&'\n');
                }
                table.rows.push(table.fields.len());
                pending = false;
            }
        } else {
            table.text.push(c);
            field_start = false;
        }
    }
    if pending {
        table.fields.push(table.text.len());
        table.rows.push(table.fields.len());
    }
    table
}

fn bounded(s: &str) -> String {
    s.chars().take(256).collect()
}

fn flatten(value: &Value, key: &str, out: &mut Preview) {
    match value {
        Value::Object(object) => {
            for (name, item) in object {
                if out.len() == 64 {
                    break;
                }
                let name = bounded(name);
                let path = if key.is_empty() {
                    name
                } else {
                    format!("{key}.{name}")
                };
                flatten(item, &path, out);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                if out.len() == 64 {
                    break;
                }
                flatten(item, &format!("{key}[{i}]"), out);
            }
        }
        _ => {
            let name = if key.is_empty() { "$" } else { key };
            out.insert(bounded(name), bounded(&primitive(value)));
        }
    }
}

impl Payload {
    pub(super) fn row_count(&self) -> usize {
        match self {
            Self::Json(Value::Array(values)) => values.len(),
            Self::Json(_) => 1,
            Self::Csv(table) => table.row_count(),
        }
    }

    pub(super) fn preview(&self, row: usize) -> Preview {
        let mut out = Preview::new();
        match self {
            Self::Csv(table) => return table.preview_fields(row),
            Self::Json(Value::Array(values)) => {
                if let Some(value) = values.get(row) {
                    flatten(value, "", &mut out);
                }
            }
            Self::Json(value) => flatten(value, "", &mut out),
        }
        out
    }

    fn select(&self, row: usize, selector: &str) -> Option<String> {
        match self {
            Self::Json(value) => extract_json_value(value, row, selector),
            Self::Csv(table) => table.value(row, selector).map(str::to_owned),
        }
    }
}

pub(super) fn color(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(((value << 8) | 255).to_be_bytes()),
        8 => Some(value.to_be_bytes()),
        _ => None,
    }
}

pub(super) fn formatted(binding: &DataFieldBinding, value: Option<String>) -> String {
    let Some(value) = value.filter(|s| !s.is_empty()) else {
        return binding.fallback.clone();
    };
    if binding.format_template.is_empty() {
        return value;
    }
    // Bound expansion before allocation. A small template with many substitutions
    // can otherwise amplify a single multi-megabyte cell into gigabytes.
    let slots = binding.format_template.matches("{value}").count();
    let fixed = binding.format_template.len() - slots * "{value}".len();
    if fixed.saturating_add(slots.saturating_mul(value.len())) > 4 * 1024 * 1024 {
        return binding.fallback.clone();
    }
    binding.format_template.replace("{value}", &value)
}

pub(super) fn change(
    payload: Option<&Payload>,
    row: usize,
    binding: &DataFieldBinding,
    current: &InputDynamicFields,
) -> Option<DynamicFieldUpdate> {
    let raw = payload.and_then(|data| data.select(row, &binding.selector));
    let mut value = formatted(binding, raw);
    if binding.target_kind == DataBindingTargetKind::Image {
        // The renderer treats a dynamic image as an operator override. A feed
        // must not grant itself that privilege by supplying an absolute path.
        let path = std::path::Path::new(&value);
        if path.components().any(|part| {
            matches!(
                part,
                Component::RootDir | Component::Prefix(_) | Component::ParentDir
            )
        }) {
            value.clone_from(&binding.fallback);
        }
    }
    let input_id = binding.input_id;
    let field_name = binding.field_name.clone();
    match binding.target_kind {
        DataBindingTargetKind::Text if current.text.get(&field_name) != Some(&value) => {
            Some(DynamicFieldUpdate::Text {
                input_id,
                field_name,
                value,
            })
        }
        DataBindingTargetKind::Image if current.image.get(&field_name) != Some(&value) => {
            Some(DynamicFieldUpdate::Image {
                input_id,
                field_name,
                path: value,
            })
        }
        DataBindingTargetKind::Color => {
            let rgba = color(&value).or_else(|| color(&binding.fallback))?;
            (current.color.get(&field_name) != Some(&rgba)).then_some(DynamicFieldUpdate::Color {
                input_id,
                field_name,
                rgba,
            })
        }
        _ => None,
    }
}
