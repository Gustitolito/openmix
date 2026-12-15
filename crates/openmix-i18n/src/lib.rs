//! Shared, build-validated message catalogs for OpenMix interfaces.

#![forbid(unsafe_code)]

use std::fmt;

mod template;

/// Version of the shared catalog format exposed to consumers.
pub const CATALOG_VERSION: u32 = 1;

/// A locale supported by the OpenMix interfaces.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Locale {
    #[default]
    En,
    PtBr,
    Es,
}

impl Locale {
    /// Supported locales in their canonical order.
    pub const ALL: [Self; 3] = [Self::En, Self::PtBr, Self::Es];

    /// The canonical language tag for storage or display.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::PtBr => "pt-BR",
            Self::Es => "es",
        }
    }

    /// Resolves a locale using its primary language subtag, including POSIX locale names.
    /// Unknown and empty names resolve to English.
    #[must_use]
    pub fn detect(name: &str) -> Self {
        let primary = name.trim().split(['-', '_', '.', '@']).next().unwrap_or("");
        if primary.eq_ignore_ascii_case("pt") {
            Self::PtBr
        } else if primary.eq_ignore_ascii_case("es") {
            Self::Es
        } else {
            Self::En
        }
    }

    /// The message template or plain text in the selected locale.
    #[must_use]
    pub const fn text(self, message: Message) -> &'static str {
        let index = match self {
            Self::En => 0,
            Self::PtBr => 1,
            Self::Es => 2,
        };
        message.translations()[index]
    }

    /// Renders the named placeholders in a message with their first matching argument.
    /// Argument values are inserted verbatim and unused arguments are ignored.
    pub fn format(
        self,
        message: Message,
        arguments: &[(&str, &str)],
    ) -> Result<String, FormatError> {
        let source = self.text(message);
        let mut rendered = String::with_capacity(source.len());
        for token in template::Tokens::new(source) {
            match token.expect("catalog templates are validated at build time") {
                template::Token::Text(text) => rendered.push_str(text),
                template::Token::Argument(name) => {
                    let value = arguments
                        .iter()
                        .find_map(|&(key, value)| (key == name).then_some(value))
                        .ok_or(FormatError { name })?;
                    rendered.push_str(value);
                }
            }
        }
        Ok(rendered)
    }
}

/// A template argument required by the selected message was omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatError {
    /// The required placeholder name.
    pub name: &'static str,
}

impl fmt::Display for FormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "missing message argument {:?}", self.name)
    }
}

impl std::error::Error for FormatError {}

include!(concat!(env!("OUT_DIR"), "/catalog.rs"));
