use std::collections::BTreeMap;
use std::fmt;

use serde::Deserializer as _;
use serde::de::{self, MapAccess, Visitor};

use crate::template::{Token, Tokens};

pub(crate) type Catalog = BTreeMap<String, String>;

pub(crate) fn parse_catalog(source: &str) -> Result<Catalog, String> {
    let mut deserializer = serde_json::Deserializer::from_str(source);
    let catalog = deserializer
        .deserialize_map(CatalogVisitor)
        .map_err(|error| error.to_string())?;
    deserializer.end().map_err(|error| error.to_string())?;
    if catalog.is_empty() {
        return Err("empty catalog".into());
    }
    Ok(catalog)
}

pub(crate) fn validate_translation(
    reference: &Catalog,
    translation: &Catalog,
) -> Result<(), String> {
    for key in translation.keys() {
        if !reference.contains_key(key) {
            return Err(format!("extra message key {key:?}"));
        }
    }
    for (key, template) in reference {
        let localized = translation
            .get(key)
            .ok_or_else(|| format!("missing message key {key:?}"))?;
        let expected = placeholders(key, template)?;
        let actual = placeholders(key, localized)?;
        if actual != expected {
            return Err(format!(
                "placeholder mismatch for {key:?}: expected {expected:?}, found {actual:?}"
            ));
        }
    }
    Ok(())
}

fn placeholders<'a>(key: &str, template: &'a str) -> Result<BTreeMap<&'a str, usize>, String> {
    let mut names = BTreeMap::new();
    for token in Tokens::new(template) {
        if let Token::Argument(name) = token.map_err(|error| format!("message {key:?}: {error}"))? {
            *names.entry(name).or_default() += 1;
        }
    }
    Ok(names)
}

struct CatalogVisitor;

impl<'de> Visitor<'de> for CatalogVisitor {
    type Value = Catalog;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a flat object of message keys and string values")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut catalog = Catalog::new();
        while let Some((key, text)) = map.next_entry::<String, String>()? {
            if !is_message_key(&key) {
                return Err(de::Error::custom(format!("invalid message key {key:?}")));
            }
            if text.trim().is_empty() {
                return Err(de::Error::custom(format!("empty message {key:?}")));
            }
            placeholders(&key, &text).map_err(de::Error::custom)?;
            if catalog.insert(key.clone(), text).is_some() {
                return Err(de::Error::custom(format!("duplicate message key {key:?}")));
            }
        }
        Ok(catalog)
    }
}

fn is_message_key(key: &str) -> bool {
    // These would collide with the Rust self type or the enumeration constant.
    if matches!(key, "self" | "aLL") {
        return false;
    }
    let mut bytes = key.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_alphanumeric())
}
