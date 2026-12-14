//! Resolve data at edit time, outside the per-tick animation path.
use super::{
    VideoError,
    template::{self, macro_format},
    title_error,
};
use base64::Engine as _;
use openmix_core::{InputDynamicFields, TitleTypographyConfig};
use roxmltree::Node;
use std::{collections::BTreeMap, fmt::Write as _, path::Path};

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn image_href(value: &str, directory: Option<&Path>) -> Result<String, VideoError> {
    if value.starts_with("data:image/") || value.is_empty() {
        return Ok(value.to_owned());
    }
    let path = Path::new(value);
    let failure = || title_error("dynamic image could not be read");
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        let root = directory
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()
            .map_err(|_| failure())?;
        let resolved = root.join(path).canonicalize().map_err(|_| failure())?;
        if !resolved.starts_with(root) {
            return Err(title_error("relative image escapes the template directory"));
        }
        resolved
    };
    let bytes = std::fs::read(path).map_err(|_| failure())?;
    let mime = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::Jpeg) => "jpeg",
        Ok(image::ImageFormat::WebP) => "webp",
        _ => return Err(title_error("expected a PNG, JPEG or WebP image")),
    };
    Ok(format!(
        "data:image/{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

fn color([r, g, b, _]: [u8; 4]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

struct Binding<'a> {
    svg: &'a str,
    fields: &'a InputDynamicFields,
    style: &'a TitleTypographyConfig,
    directory: Option<&'a Path>,
}

impl Binding<'_> {
    // Expand placeholders before escaping. Values cannot introduce XML markup.
    fn expand(&self, mut input: &str) -> String {
        let mut out = String::new();
        while let Some((before, token)) = input.split_once("{{") {
            let Some((key, rest)) = token.split_once("}}") else {
                break;
            };
            out.push_str(before);
            let key = key.trim();
            if macro_format(key).is_some() {
                write!(out, "{{{{{key}}}}}").unwrap();
            } else if let Some(text) = self.fields.text.get(key) {
                out.push_str(text);
            } else if let Some(rgba) = self.fields.color.get(key) {
                out.push_str(&color(*rgba));
            } else if let Some(path) = self.fields.image.get(key) {
                out.push_str(path);
            }
            input = rest;
        }
        out.push_str(input);
        out
    }

    fn overrides(&self, node: Node<'_, '_>) -> Result<BTreeMap<&'static str, String>, VideoError> {
        let mut attrs = BTreeMap::new();
        if node.has_attribute("data-openmix-ticker") && !node.has_attribute("id") {
            attrs.insert("id", format!("om-ticker-{}", node.range().start));
        }
        if [
            "data-openmix-field",
            "data-openmix-text",
            "data-openmix-fill",
            "data-openmix-image",
            "data-openmix-ticker",
        ]
        .iter()
        .any(|name| {
            node.attribute(*name)
                .is_some_and(|key| self.fields.hidden_fields.contains(key))
        }) {
            attrs.insert("display", "none".into());
        }
        if let Some(rgba) = node
            .attribute("data-openmix-fill")
            .and_then(|key| self.fields.color.get(key))
        {
            attrs.insert("fill", color(*rgba));
            attrs.insert("fill-opacity", (f32::from(rgba[3]) / 255.0).to_string());
        }
        if node.tag_name().name() == "image" {
            let image = node
                .attribute("data-openmix-image")
                .and_then(|key| self.fields.image.get(key))
                .cloned()
                .or_else(|| template::href(node).map(|s| self.expand(s)));
            if let Some(path) = image {
                attrs.insert("href", image_href(&path, self.directory)?);
            }
        }
        if node.tag_name().name() == "text" && !self.style.font_family.is_empty() {
            attrs.insert("font-family", self.style.font_family.clone());
        }
        if (self.style.font_scale - 1.0).abs() > f32::EPSILON
            && let Some(raw) = node.attribute("font-size")
            && let Ok(size) = raw.trim_end_matches("px").parse::<f32>()
        {
            attrs.insert("font-size", (size * self.style.font_scale).to_string());
        }
        Ok(attrs)
    }

    fn element(&self, node: Node<'_, '_>, out: &mut String) -> Result<(), VideoError> {
        // Keep namespace declarations, qualified tag names and untouched attributes verbatim.
        let range = node.range();
        let raw = &self.svg[range.clone()];
        let end = raw
            .find(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '/' | '>'))
            .unwrap_or(raw.len());
        let tag = &raw[1..end];
        out.push_str(&raw[..end]);
        let mut attrs = self.overrides(node)?;
        let mut cursor = range.start + end;
        for attr in node.attributes() {
            let value = attrs.remove(attr.name()).or_else(|| {
                attr.value()
                    .contains("{{")
                    .then(|| self.expand(attr.value()))
            });
            if let Some(value) = value {
                let r = attr.range_value();
                out.push_str(&self.svg[cursor..r.start]);
                out.push_str(&escape(&value));
                cursor = r.end;
            }
        }
        let content_start = node.first_child().map_or_else(
            || {
                raw.rfind("</")
                    .map_or(range.end - 2, |n| range.start + n - 1)
            },
            |n| n.range().start - 1,
        );
        out.push_str(&self.svg[cursor..content_start]);
        for (name, value) in attrs {
            write!(out, " {name}=\"{}\"", escape(&value)).unwrap();
        }
        out.push('>');
        let key = node
            .attribute("data-openmix-text")
            .or_else(|| node.attribute("data-openmix-ticker"));
        if let Some(value) = key.and_then(|key| self.fields.text.get(key)) {
            out.push_str(&escape(&self.expand(value)));
        } else {
            for child in node.children() {
                if child.is_element() {
                    self.element(child, out)?;
                } else if child.is_text() {
                    out.push_str(&escape(&self.expand(child.text().unwrap_or_default())));
                }
            }
        }
        write!(out, "</{tag}>").unwrap();
        Ok(())
    }
}

pub(super) fn bind_svg(
    svg: &str,
    fields: &InputDynamicFields,
    directory: Option<&Path>,
    style: &TitleTypographyConfig,
) -> Result<String, VideoError> {
    let doc = template::parse(svg)?;
    let binding = Binding {
        svg,
        fields,
        style,
        directory,
    };
    let mut out = String::with_capacity(svg.len());
    binding.element(doc.root_element(), &mut out)?;
    Ok(out)
}
