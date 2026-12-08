use crate::http::query::CaseInsensitiveParams;
use std::fmt;

pub const MAX_TCP_LINE_BYTES: usize = 65_536;
pub const OPENMIX_VERSION_BANNER: &str = "OpenMix 0.1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionTopic {
    Tally,
    Acts,
}
impl SubscriptionTopic {
    const fn label(self) -> &'static str {
        match self {
            Self::Tally => "TALLY",
            Self::Acts => "ACTS",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum TcpCommand {
    Version,
    Function {
        name: String,
        params: CaseInsensitiveParams,
    },
    Xml,
    XmlText {
        xpath: String,
    },
    Tally,
    Subscribe(SubscriptionTopic),
    Unsubscribe(SubscriptionTopic),
    Acts {
        name: String,
        input_slot: Option<u32>,
    },
    Auth {
        credential: String,
    },
    Quit,
}
impl fmt::Debug for TcpCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version => f.write_str("Version"),
            Self::Xml => f.write_str("Xml"),
            Self::Quit => f.write_str("Quit"),
            Self::Tally => f.write_str("Tally"),
            Self::Auth { .. } => f
                .debug_struct("Auth")
                .field("credential", &"[REDACTED]")
                .finish(),
            Self::Function { name, params } => f
                .debug_struct("Function")
                .field("name", name)
                .field("params", params)
                .finish(),
            Self::XmlText { xpath } => f.debug_struct("XmlText").field("xpath", xpath).finish(),
            Self::Acts { name, input_slot } => f
                .debug_struct("Acts")
                .field("name", name)
                .field("input_slot", input_slot)
                .finish(),
            Self::Subscribe(topic) => f.debug_tuple("Subscribe").field(topic).finish(),
            Self::Unsubscribe(topic) => f.debug_tuple("Unsubscribe").field(topic).finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TcpParseError {
    #[error("Empty line")]
    EmptyLine,
    #[error("Line too long")]
    LineTooLong,
    #[error("Unknown command")]
    UnknownCommand(String),
    #[error("{detail}")]
    MalformedArguments { verb: &'static str, detail: String },
    #[error("Invalid UTF-8 or embedded line break")]
    InvalidLine,
}
impl TcpParseError {
    #[must_use]
    pub fn to_response(&self) -> TcpResponse {
        match self {
            Self::MalformedArguments { verb, detail } => TcpResponse::CommandError {
                verb,
                reason: detail.clone(),
            },
            e => TcpResponse::GeneralError(e.to_string()),
        }
    }
}

pub fn parse_tcp_line(raw: &[u8]) -> Result<Option<TcpCommand>, TcpParseError> {
    if raw.len() > MAX_TCP_LINE_BYTES {
        return Err(TcpParseError::LineTooLong);
    }
    let s = std::str::from_utf8(raw).map_err(|_| TcpParseError::InvalidLine)?;
    match parse_tcp_command(s) {
        Ok(command) => Ok(Some(command)),
        Err(TcpParseError::EmptyLine) => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn parse_tcp_command(line: &str) -> Result<TcpCommand, TcpParseError> {
    if line.len() > MAX_TCP_LINE_BYTES {
        return Err(TcpParseError::LineTooLong);
    }
    let line = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line);
    if line.contains(['\n', '\r']) {
        return Err(TcpParseError::InvalidLine);
    }
    let (verb, rest) = line
        .trim_start()
        .split_once(char::is_whitespace)
        .unwrap_or((line.trim_start(), ""));
    let args = rest.trim();
    let malformed = |verb, detail: &str| TcpParseError::MalformedArguments {
        verb,
        detail: detail.into(),
    };
    let simple = |verb, command| {
        if args.is_empty() {
            Ok(command)
        } else {
            Err(malformed(verb, "Unexpected arguments"))
        }
    };
    match verb.to_ascii_uppercase().as_str() {
        "" => Err(TcpParseError::EmptyLine),
        "VERSION" => simple("VERSION", TcpCommand::Version),
        "XML" => simple("XML", TcpCommand::Xml),
        "TALLY" => simple("TALLY", TcpCommand::Tally),
        "QUIT" => simple("QUIT", TcpCommand::Quit),
        "FUNCTION" => {
            if args.is_empty() {
                return Err(malformed("FUNCTION", "Missing function name"));
            }
            let (name, query) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
            Ok(TcpCommand::Function {
                name: name.into(),
                params: CaseInsensitiveParams::from_query(query.trim_start()),
            })
        }
        "XMLTEXT" if !args.is_empty() => Ok(TcpCommand::XmlText { xpath: args.into() }),
        "XMLTEXT" => Err(malformed("XMLTEXT", "Missing XPath")),
        "AUTH" if !rest.is_empty() => Ok(TcpCommand::Auth {
            credential: rest.into(),
        }),
        "AUTH" => Err(malformed("AUTH", "Missing credential")),
        "SUBSCRIBE" | "UNSUBSCRIBE" => {
            let subscribe = verb.eq_ignore_ascii_case("SUBSCRIBE");
            let topic = match args.to_ascii_uppercase().as_str() {
                "TALLY" => SubscriptionTopic::Tally,
                "ACTS" => SubscriptionTopic::Acts,
                _ => {
                    return Err(malformed(
                        if subscribe {
                            "SUBSCRIBE"
                        } else {
                            "UNSUBSCRIBE"
                        },
                        "Unknown topic",
                    ));
                }
            };
            Ok(if subscribe {
                TcpCommand::Subscribe(topic)
            } else {
                TcpCommand::Unsubscribe(topic)
            })
        }
        "ACTS" => {
            let mut words = args.split_whitespace();
            let name = words
                .next()
                .ok_or_else(|| malformed("ACTS", "Missing activator name"))?;
            let input_slot = words
                .next()
                .map(|v| {
                    v.parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| malformed("ACTS", "Invalid input slot"))
                })
                .transpose()?;
            if words.next().is_some() {
                return Err(malformed("ACTS", "Unexpected arguments"));
            }
            Ok(TcpCommand::Acts {
                name: name.into(),
                input_slot,
            })
        }
        _ => Err(TcpParseError::UnknownCommand(verb.into())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TcpResponse {
    VersionOk,
    FunctionOk,
    XmlPayload(String),
    XmlTextOk(String),
    TallyOk(String),
    SubscribeOk(SubscriptionTopic),
    UnsubscribeOk(SubscriptionTopic),
    ActsOk {
        name: String,
        input_slot: Option<u32>,
        value: String,
    },
    AuthOk,
    QuitOk,
    CommandError {
        verb: &'static str,
        reason: String,
    },
    GeneralError(String),
}
fn sanitize(s: &str) -> String {
    s.replace(['\r', '\n'], "")
}
pub(crate) fn error_line(verb: Option<&str>, reason: &str) -> String {
    let reason = sanitize(reason);
    match verb {
        Some(v) => format!("{} ER {reason}\r\n", sanitize(v)),
        None => format!("ER {reason}\r\n"),
    }
}
impl TcpResponse {
    #[must_use]
    pub fn to_wire(&self) -> String {
        match self {
            Self::VersionOk => format!("VERSION OK {OPENMIX_VERSION_BANNER}\r\n"),
            Self::FunctionOk => "FUNCTION OK Completed\r\n".into(),
            Self::XmlPayload(xml) => format!("XML {}\r\n{xml}", xml.len()),
            Self::XmlTextOk(v) => format!("XMLTEXT OK {}\r\n", sanitize(v)),
            Self::TallyOk(v) => format!("TALLY OK {}\r\n", sanitize(v)),
            Self::SubscribeOk(t) => format!("SUBSCRIBE OK {}\r\n", t.label()),
            Self::UnsubscribeOk(t) => format!("UNSUBSCRIBE OK {}\r\n", t.label()),
            Self::ActsOk {
                name,
                input_slot,
                value,
            } => {
                let slot = input_slot.map_or_else(String::new, |s| format!(" {s}"));
                format!("ACTS OK {}{slot} {}\r\n", sanitize(name), sanitize(value))
            }
            Self::AuthOk => "AUTH OK\r\n".into(),
            Self::QuitOk => "QUIT OK\r\n".into(),
            Self::CommandError { verb, reason } => error_line(Some(verb), reason),
            Self::GeneralError(reason) => error_line(None, reason),
        }
    }
}
