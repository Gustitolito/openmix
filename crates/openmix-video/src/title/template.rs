//! Original OpenMix artwork and schema discovery. The SVG is the source of defaults.
use super::{VideoError, title_error};
use openmix_core::title::BUILTIN_TITLE_TEMPLATE_CATALOG;
use roxmltree::Node;
use std::{
    collections::BTreeMap,
    fs,
    io::Read as _,
    path::{Component, Path, PathBuf, Prefix},
};

#[derive(Clone, Copy, Debug)]
pub struct BuiltinTitleTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub svg: &'static str,
}

const fn template(index: usize, svg: &'static str) -> BuiltinTitleTemplate {
    let info = BUILTIN_TITLE_TEMPLATE_CATALOG[index];
    BuiltinTitleTemplate {
        id: info.id,
        name: info.name,
        description: info.description,
        svg,
    }
}

pub const BUILTIN_TITLE_TEMPLATES: &[BuiltinTitleTemplate] = &[
    template(0, include_str!("lower-third-clean.svg")),
    template(1, include_str!("lower-third-accent.svg")),
    template(2, include_str!("scoreboard.svg")),
    template(3, include_str!("breaking-ticker.svg")),
    template(4, include_str!("corner-bug.svg")),
    template(5, include_str!("full-slate.svg")),
];

// Reject remote and device prefixes before any file access, including canonicalization.
pub(crate) fn check_local_path(path: &Path) -> Result<(), VideoError> {
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    {
        return Err(title_error("expected a local disk path"));
    }
    Ok(())
}

pub(super) fn load(path: &str) -> Result<(String, Option<PathBuf>), VideoError> {
    if let Some(item) = BUILTIN_TITLE_TEMPLATES.iter().find(|item| item.id == path) {
        return Ok((item.svg.to_owned(), None));
    }
    let path = Path::new(path);
    check_local_path(path)?;
    let svg = fs::read_to_string(path).map_err(|_| title_error("template could not be read"))?;
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok((svg, Some(directory.to_owned())))
}

/// Each map associates the editable field name with its template default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TitleTemplateSchema {
    pub text_fields: BTreeMap<String, String>,
    pub color_fields: BTreeMap<String, [u8; 4]>,
    pub image_fields: BTreeMap<String, String>,
    pub has_ticker: bool,
}

pub(super) fn parse(svg: &str) -> Result<roxmltree::Document<'_>, VideoError> {
    let doc =
        roxmltree::Document::parse(svg).map_err(|_| title_error("invalid SVG template XML"))?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err(title_error("missing SVG root"));
    }
    Ok(doc)
}

pub(super) fn href<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.attribute("href")
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
}

pub(super) fn is_live_macro(key: &str) -> bool {
    super::LIVE_MACROS
        .iter()
        .any(|(pattern, _)| pattern.trim_matches(['{', '}']) == key)
}

/// Inspect external images in a local SVG. Dynamic image fields carry their name.
pub fn inspect_local_title_images(
    path: &Path,
) -> Result<Vec<(Option<String>, String)>, VideoError> {
    const MAX_BYTES: u64 = 4 * 1024 * 1024;
    check_local_path(path)?;
    if !fs::metadata(path).is_ok_and(|info| info.is_file() && info.len() <= MAX_BYTES) {
        return Err(title_error("expected a regular template of at most 4 MiB"));
    }
    let mut svg = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_string(&mut svg))
        .map_err(|_| title_error("template could not be read"))?;
    if svg.len() as u64 > MAX_BYTES {
        return Err(title_error("template exceeds 4 MiB"));
    }
    let document = parse(&svg)?;
    Ok(document
        .descendants()
        .filter_map(|node| {
            if node.tag_name().name() != "image" {
                return None;
            }
            let value = href(node)?;
            if value.is_empty() || value.starts_with('#') || value.contains("{{") {
                return None;
            }
            Some((
                node.attribute("data-openmix-image").map(str::to_owned),
                value.to_owned(),
            ))
        })
        .collect())
}

fn tokens(value: &str) -> impl Iterator<Item = &str> {
    value
        .split("{{")
        .skip(1)
        .filter_map(|s| s.split_once("}}").map(|(key, _)| key.trim()))
        .filter(|key| !key.is_empty() && !is_live_macro(key))
}

fn fill(node: Node<'_, '_>) -> [u8; 4] {
    let c = node
        .ancestors()
        .find_map(|n| n.attribute("fill"))
        .and_then(|v| v.parse::<svgtypes::Color>().ok())
        .unwrap_or_else(svgtypes::Color::black);
    let opacity = node
        .attribute("fill-opacity")
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let alpha = (opacity * f32::from(c.alpha)).round() as u8;
    [c.red, c.green, c.blue, alpha]
}

pub fn inspect_title_template(template_path: &str) -> Result<TitleTemplateSchema, VideoError> {
    let (svg, _) = load(template_path)?;
    let doc = parse(&svg)?;
    let mut schema = TitleTemplateSchema::default();
    for node in doc.descendants().filter(Node::is_element) {
        let ticker = node.attribute("data-openmix-ticker");
        schema.has_ticker |= ticker.is_some();
        for key in [node.attribute("data-openmix-text"), ticker]
            .into_iter()
            .flatten()
        {
            let text = node
                .descendants()
                .filter(Node::is_text)
                .filter_map(|n| n.text())
                .collect::<String>();
            schema.text_fields.insert(key.to_owned(), text);
        }
        if let Some(key) = node.attribute("data-openmix-fill") {
            schema.color_fields.insert(key.to_owned(), fill(node));
        }
        if let Some(key) = node.attribute("data-openmix-image") {
            schema
                .image_fields
                .insert(key.to_owned(), href(node).unwrap_or_default().to_owned());
        }
        for attr in node.attributes() {
            for key in tokens(attr.value()) {
                match attr.name() {
                    "fill" | "stroke" => {
                        schema
                            .color_fields
                            .entry(key.into())
                            .or_insert([0, 0, 0, 255]);
                    }
                    "href" if node.tag_name().name() == "image" => {
                        schema.image_fields.entry(key.into()).or_default();
                    }
                    _ => {
                        schema.text_fields.entry(key.into()).or_default();
                    }
                }
            }
        }
        for key in node
            .children()
            .filter(Node::is_text)
            .filter_map(|n| n.text())
            .flat_map(tokens)
        {
            schema.text_fields.entry(key.into()).or_default();
        }
    }
    Ok(schema)
}

#[cfg(all(test, unix))]
#[test]
fn preflight_rejects_a_fifo_before_opening_it() {
    let temp = tempfile::tempdir().unwrap();
    let fifo = temp.path().join("pipe.svg");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert!(inspect_local_title_images(&fifo).is_err());
}
