use crate::{XmlRootMode, config::validate_xml_element_name};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use std::{collections::BTreeMap, num::NonZeroUsize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum XPathError {
    #[error("Invalid XPath")]
    InvalidXPath(String),
    #[error("Path not found")]
    PathNotFound,
}

impl From<XPathError> for crate::tcp::protocol::TcpResponse {
    fn from(error: XPathError) -> Self {
        Self::CommandError {
            verb: "XMLTEXT",
            reason: error.to_string(),
        }
    }
}
#[derive(Default)]
struct Element {
    name: String,
    attributes: BTreeMap<String, String>,
    text: String,
    children: Vec<usize>,
}
impl Element {
    fn read(tag: &BytesStart<'_>) -> Option<Self> {
        let name = std::str::from_utf8(tag.name().as_ref()).ok()?.to_owned();
        let mut attributes = BTreeMap::new();
        for attr in tag.attributes() {
            let attr = attr.ok()?;
            let key = std::str::from_utf8(attr.key.as_ref()).ok()?;
            attributes.insert(key.into(), attr.unescape_value().ok()?.into_owned());
        }
        Some(Self {
            name,
            attributes,
            ..Self::default()
        })
    }
}

/// Arena indices keep traversal and destruction iterative even for deeply nested XML.
fn document(xml: &str) -> Option<Vec<Element>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut elements: Vec<Element> = Vec::new();
    let mut parents: Vec<usize> = Vec::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(tag) => {
                let index = elements.len();
                if let Some(&parent) = parents.last() {
                    elements[parent].children.push(index);
                } else if index != 0 {
                    return None;
                }
                elements.push(Element::read(&tag)?);
                parents.push(index);
            }
            Event::Text(text) => {
                let text = text.unescape().ok()?;
                if let Some(&parent) = parents.last() {
                    elements[parent].text.push_str(&text);
                } else if !text.trim().is_empty() {
                    return None;
                }
            }
            Event::CData(data) => elements[*parents.last()?]
                .text
                .push_str(std::str::from_utf8(&data).ok()?),
            Event::End(_) => {
                parents.pop()?;
            }
            Event::Eof => return (!elements.is_empty() && parents.is_empty()).then_some(elements),
            _ => (),
        }
    }
}
enum Predicate<'a> {
    FirstOrAll,
    Position(NonZeroUsize),
    Attribute(&'a str, &'a str),
}
struct Step<'a> {
    name: &'a str,
    predicate: Predicate<'a>,
}
fn parse_step(raw: &str) -> Option<Step<'_>> {
    let (name, predicate) = if let Some((name, tail)) = raw.split_once('[') {
        let expr = tail.strip_suffix(']')?;
        let predicate = if let Some(pair) = expr.strip_prefix('@') {
            let (key, lit) = pair.split_once('=')?;
            let quote = lit.chars().next()?;
            if !validate_xml_element_name(key) || !matches!(quote, '\'' | '"') {
                return None;
            }
            let value = lit.strip_prefix(quote)?.strip_suffix(quote)?;
            if value.contains(quote) {
                return None;
            }
            Predicate::Attribute(key, value)
        } else {
            if !expr.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            Predicate::Position(expr.parse().ok()?)
        };
        (name, predicate)
    } else {
        (raw, Predicate::FirstOrAll)
    };
    validate_xml_element_name(name).then_some(Step { name, predicate })
}

fn segments(path: &str) -> Vec<&str> {
    let mut quote = None;
    path.split(|c| {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if quote.is_none() && c == '/' {
            return true;
        }
        false
    })
    .collect()
}

pub fn evaluate_xpath(
    xml: &str,
    xpath: &str,
    root_mode: &XmlRootMode,
) -> Result<String, XPathError> {
    let invalid = || XPathError::InvalidXPath(xpath.into());
    let path = xpath.trim();
    let mut parts = segments(path.strip_prefix('/').unwrap_or(path));
    let attribute = parts.last().and_then(|p| p.strip_prefix('@'));
    if let Some(key) = attribute {
        if !validate_xml_element_name(key) {
            return Err(invalid());
        }
        parts.pop();
    }
    let root = parts.first().copied();
    if root.is_some_and(|r| !validate_xml_element_name(r)) {
        return Err(invalid());
    }
    let steps = parts
        .iter()
        .skip(1)
        .map(|p| parse_step(p).ok_or_else(invalid))
        .collect::<Result<Vec<_>, _>>()?;
    let configured = root_mode
        .effective_root_tag()
        .map_err(|_| XPathError::PathNotFound)?;
    if root.is_some_and(|r| r != "openmix" && r != configured) {
        return Err(XPathError::PathNotFound);
    }
    let elements = document(xml).ok_or(XPathError::PathNotFound)?;
    if elements[0].name != configured {
        return Err(XPathError::PathNotFound);
    }
    let mut matches = vec![0];
    for step in steps {
        let mut next = Vec::new();
        for parent in matches {
            let mut children = elements[parent]
                .children
                .iter()
                .copied()
                .filter(|&id| elements[id].name == step.name);
            match &step.predicate {
                Predicate::FirstOrAll => next.extend(children),
                Predicate::Position(n) => next.extend(children.nth(n.get() - 1)),
                Predicate::Attribute(key, value) => next.extend(children.filter(|&id| {
                    elements[id]
                        .attributes
                        .get(*key)
                        .is_some_and(|v| v == value)
                })),
            }
        }
        matches = next;
    }
    matches
        .into_iter()
        .find_map(|i| match attribute {
            Some(key) => elements[i].attributes.get(key).cloned(),
            None => Some(elements[i].text.trim().to_owned()),
        })
        .ok_or(XPathError::PathNotFound)
}
