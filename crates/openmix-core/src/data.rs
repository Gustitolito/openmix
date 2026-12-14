//! Persisted data feeds, runtime observations, and typed dynamic field changes.
use crate::{CoreError, InputId, validate::int_range};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};
use uuid::Uuid;

/// Stable globally unique identifier for a data source within a production and across presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DataSourceId(pub Uuid);

impl DataSourceId {
    /// Generates a fresh random (UUID v4) source identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for DataSourceId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DataSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DataSourceKind {
    JsonFile {
        path: String,
        /// Polling fallback interval in ms (`100..=60_000`, default `500`).
        #[serde(default = "file_poll_ms")]
        poll_interval_ms: u32,
    },
    CsvFile {
        path: String,
        /// Single-byte ASCII delimiter (default `','`).
        #[serde(default = "csv_delimiter")]
        delimiter: char,
        has_header: bool,
        /// Polling fallback interval in ms (`100..=60_000`, default `500`).
        #[serde(default = "file_poll_ms")]
        poll_interval_ms: u32,
    },
    HttpJson {
        url: String,
        /// Polling interval in ms (`250..=300_000`, default `2_000`).
        #[serde(default = "http_poll_ms")]
        poll_interval_ms: u32,
        /// Optional HTTP request headers (e.g., `Authorization`, `X-API-Key`).
        /// Redacted in API/UI snapshots and Debug output.
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    WebSocketJson {
        url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub enum DataBindingTargetKind {
    #[default]
    Text,
    Color,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataFieldBinding {
    pub input_id: InputId,
    pub field_name: String,
    pub target_kind: DataBindingTargetKind,
    pub source_id: DataSourceId,
    /// JSON path (e.g. `home.score`, `items[0].title`, `$.clock`) or CSV column name/index.
    pub selector: String,
    /// Optional format template where `{value}` is replaced by the resolved string (empty = raw value).
    #[serde(default)]
    pub format_template: String,
    /// Fallback value if selector is missing or source has not delivered data yet.
    #[serde(default)]
    pub fallback: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DataSourceHealth {
    #[default]
    Idle,
    Active,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourceRecord {
    pub id: DataSourceId,
    pub name: String,
    pub enabled: bool,
    #[serde(serialize_with = "serialize_public_kind")]
    pub kind: DataSourceKind,
    /// Zero-based selected row index for CSV tables or JSON top-level arrays.
    #[serde(default)]
    pub selected_row: usize,
    /// Ephemeral runtime telemetry (not persisted in preset).
    #[serde(skip)]
    pub health: DataSourceHealth,
    #[serde(skip)]
    pub row_count: usize,
    #[serde(skip)]
    pub last_updated_ms: Option<u64>,
    /// Bounded preview of the latest flattened key -> value map (max 64 entries, values truncated to 256 chars) for Editor/API inspection.
    #[serde(skip)]
    pub preview_fields: BTreeMap<String, String>,
    /// Monotonic manual refresh counter.
    #[serde(skip)]
    pub refresh_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourcePreset {
    pub id: DataSourceId,
    pub name: String,
    pub enabled: bool,
    pub kind: DataSourceKind,
    #[serde(default)]
    pub selected_row: usize,
}

fn file_poll_ms() -> u32 {
    500
}
fn http_poll_ms() -> u32 {
    2000
}
fn csv_delimiter() -> char {
    ','
}

impl From<DataSourcePreset> for DataSourceRecord {
    fn from(source: DataSourcePreset) -> Self {
        Self {
            id: source.id,
            name: source.name,
            enabled: source.enabled,
            kind: source.kind,
            selected_row: source.selected_row,
            health: DataSourceHealth::Idle,
            row_count: 0,
            last_updated_ms: None,
            preview_fields: BTreeMap::new(),
            refresh_seq: 0,
        }
    }
}

impl From<&DataSourceRecord> for DataSourcePreset {
    fn from(source: &DataSourceRecord) -> Self {
        Self {
            id: source.id,
            name: source.name.clone(),
            enabled: source.enabled,
            kind: source.kind.clone(),
            selected_row: source.selected_row,
        }
    }
}

const REDACTED_VALUE: &str = "[REDACTED]";

fn sensitive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["auth", "token", "key", "secret", "cookie"]
        .iter()
        .any(|part| lower.contains(part))
}

impl DataSourceRecord {
    #[must_use]
    pub fn redacted_for_api(&self) -> Self {
        let mut public = self.clone();
        public.kind.redact();
        public
    }
}

// Even serializing the writer's borrowed state directly must not disclose credentials.
// Only DataSourcePreset serializes the configured header values verbatim.
fn serialize_public_kind<S: serde::Serializer>(
    kind: &DataSourceKind,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut public = kind.clone();
    public.redact();
    public.serialize(serializer)
}

impl DataSourceKind {
    // An editor can round-trip a public record without knowing its credentials.
    pub(crate) fn restore_redacted_url(&mut self, previous: &Self) {
        match (self, previous) {
            (Self::HttpJson { url, .. }, Self::HttpJson { url: stored, .. })
            | (Self::WebSocketJson { url }, Self::WebSocketJson { url: stored })
                if url == REDACTED_VALUE =>
            {
                url.clone_from(stored);
            }
            _ => {}
        }
    }

    pub(crate) fn restore_redacted_headers(&mut self, previous: &Self) {
        if let (
            Self::HttpJson { headers, url, .. },
            Self::HttpJson {
                headers: stored,
                url: old_url,
                ..
            },
        ) = (self, previous)
        {
            for (name, value) in headers {
                if url == old_url
                    && value == REDACTED_VALUE
                    && let Some(old) = stored.get(name)
                {
                    value.clone_from(old);
                }
            }
        }
    }

    fn redact(&mut self) {
        if let Self::HttpJson { url, .. } | Self::WebSocketJson { url } = self
            && url.contains(['?', '#', '@'])
        {
            *url = REDACTED_VALUE.into();
        }
        if let Self::HttpJson { headers, .. } = self {
            for (name, value) in headers {
                if sensitive(name) {
                    *value = REDACTED_VALUE.into();
                }
            }
        }
    }
}

impl fmt::Debug for DataSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::JsonFile {
                path,
                poll_interval_ms,
            } => f
                .debug_struct("JsonFile")
                .field("path", path)
                .field("poll_interval_ms", poll_interval_ms)
                .finish(),
            Self::CsvFile {
                path,
                delimiter,
                has_header,
                poll_interval_ms,
            } => f
                .debug_struct("CsvFile")
                .field("path", path)
                .field("delimiter", delimiter)
                .field("has_header", has_header)
                .field("poll_interval_ms", poll_interval_ms)
                .finish(),
            Self::HttpJson {
                headers,
                poll_interval_ms,
                ..
            } => {
                let safe: BTreeMap<_, _> =
                    headers.keys().map(|key| (key, REDACTED_VALUE)).collect();
                f.debug_struct("HttpJson")
                    .field("url", &REDACTED_VALUE)
                    .field("headers", &safe)
                    .field("poll_interval_ms", poll_interval_ms)
                    .finish()
            }
            Self::WebSocketJson { .. } => f
                .debug_struct("WebSocketJson")
                .field("url", &REDACTED_VALUE)
                .finish(),
        }
    }
}

pub(crate) fn nonempty(field: &'static str, value: &str) -> Result<(), CoreError> {
    if value.trim().is_empty() {
        Err(CoreError::InvalidParameter {
            field,
            detail: "must not be blank".into(),
        })
    } else {
        Ok(())
    }
}

fn validate_url(value: &str, schemes: [&str; 2]) -> Result<(), CoreError> {
    if !value.contains(['\r', '\n'])
        && value.split_once("://").is_some_and(|(scheme, rest)| {
            schemes.iter().any(|s| scheme.eq_ignore_ascii_case(s)) && !rest.starts_with('/')
        })
        && url::Url::parse(value).is_ok_and(|url| url.has_host())
    {
        Ok(())
    } else {
        Err(CoreError::InvalidParameter {
            field: "url",
            detail: format!("expected {} or {} URL with host", schemes[0], schemes[1]),
        })
    }
}

impl DataSourcePreset {
    pub fn validate(&self) -> Result<(), CoreError> {
        nonempty("name", &self.name)?;
        match &self.kind {
            DataSourceKind::CsvFile { delimiter, .. }
                if !delimiter.is_ascii() || matches!(delimiter, '\r' | '\n' | '"' | '\0') =>
            {
                Err(CoreError::InvalidParameter {
                    field: "delimiter",
                    detail: "expected a single ASCII column separator".into(),
                })
            }
            DataSourceKind::JsonFile {
                path,
                poll_interval_ms,
            }
            | DataSourceKind::CsvFile {
                path,
                poll_interval_ms,
                ..
            } => {
                nonempty("path", path)?;
                int_range("poll_interval_ms", *poll_interval_ms, 100, 60_000)
            }
            DataSourceKind::HttpJson {
                url,
                poll_interval_ms,
                headers,
            } => {
                validate_url(url, ["http", "https"])?;
                for (name, value) in headers {
                    nonempty("headers", name)?;
                    if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
                        return Err(CoreError::InvalidParameter {
                            field: "headers",
                            detail: "header names and values must not contain line breaks".into(),
                        });
                    }
                }
                int_range("poll_interval_ms", *poll_interval_ms, 250, 300_000)
            }
            DataSourceKind::WebSocketJson { url } => validate_url(url, ["ws", "wss"]),
        }
    }
}

impl DataFieldBinding {
    pub(crate) fn validate(&self) -> Result<(), CoreError> {
        nonempty("field_name", &self.field_name)?;
        nonempty("selector", &self.selector)
    }
    pub(crate) fn target(&self) -> (InputId, &str, DataBindingTargetKind) {
        (self.input_id, &self.field_name, self.target_kind)
    }
}

/// A resolved change. Colors are parsed before entering the control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DynamicFieldUpdate {
    Text {
        input_id: InputId,
        field_name: String,
        value: String,
    },
    Image {
        input_id: InputId,
        field_name: String,
        path: String,
    },
    Color {
        input_id: InputId,
        field_name: String,
        rgba: [u8; 4],
    },
}
