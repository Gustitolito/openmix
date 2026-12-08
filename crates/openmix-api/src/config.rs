use crate::ApiError;
use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum XmlRootMode {
    #[default]
    OpenMix,
    CompatAlias(String),
}

#[must_use]
pub fn validate_xml_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(xml_name_start)
        && chars.all(|c| xml_name_start(c) || matches!(c, '0'..='9' | '.' | '-' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}'))
        && !name.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("xml"))
}

fn xml_name_start(c: char) -> bool {
    matches!(c,
        'A'..='Z' | 'a'..='z' | '_' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}'
        | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}'
        | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}'
        | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}'
        | '\u{10000}'..='\u{effff}')
}

impl XmlRootMode {
    pub fn effective_root_tag(&self) -> Result<&str, ApiError> {
        match self {
            Self::OpenMix => Ok("openmix"),
            Self::CompatAlias(tag) if validate_xml_element_name(tag) => Ok(tag),
            Self::CompatAlias(_) => Err(ApiError::invalid(
                "xml_root_mode",
                "expected a valid XML element name",
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HttpErrorMode {
    #[default]
    Legacy500,
    StrictSemantic,
}
impl From<bool> for HttpErrorMode {
    fn from(strict: bool) -> Self {
        if strict {
            Self::StrictSemantic
        } else {
            Self::Legacy500
        }
    }
}
impl From<HttpErrorMode> for bool {
    fn from(mode: HttpErrorMode) -> Self {
        mode == HttpErrorMode::StrictSemantic
    }
}

#[derive(Clone, PartialEq, Eq, Default)]
pub enum AuthMode {
    #[default]
    None,
    BearerToken {
        token: String,
    },
    Basic {
        username: String,
        password: String,
    },
}
impl fmt::Debug for AuthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::BearerToken { .. } => f
                .debug_struct("BearerToken")
                .field("token", &"[REDACTED]")
                .finish(),
            Self::Basic { username, .. } => f
                .debug_struct("Basic")
                .field("username", username)
                .field("password", &"[REDACTED]")
                .finish(),
        }
    }
}
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ApiAuthConfig {
    pub mode: AuthMode,
    pub allow_unauthenticated_health: bool,
}
impl fmt::Debug for ApiAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiAuthConfig")
            .field("mode", &self.mode)
            .field(
                "allow_unauthenticated_health",
                &self.allow_unauthenticated_health,
            )
            .finish()
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct ApiConfig {
    /// Legacy port override used when `http_bind` retains its default address.
    pub http_port: u16,
    pub http_bind: SocketAddr,
    pub tcp_bind: SocketAddr,
    pub allow_lan_bind: bool,
    pub auth: ApiAuthConfig,
    pub xml_root_mode: XmlRootMode,
    pub strict_http_status: bool,
    /// Additional HTTP Host authorities. A host without a port permits any port.
    pub http_allowed_hosts: Vec<String>,
    pub cors_allowed_origins: Vec<String>,
    pub max_http_body_bytes: usize,
    pub default_meter_interval_ms: u64,
    /// Concurrent HTTP connections and, separately, combined TCP and WebSocket sessions.
    pub max_connections: usize,
    pub preset_sandbox_dir: Option<PathBuf>,
}
impl fmt::Debug for ApiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiConfig")
            .field("http_port", &self.http_port)
            .field("http_bind", &self.http_bind)
            .field("tcp_bind", &self.tcp_bind)
            .field("allow_lan_bind", &self.allow_lan_bind)
            .field("auth", &self.auth)
            .field("xml_root_mode", &self.xml_root_mode)
            .field("strict_http_status", &self.strict_http_status)
            .field("http_allowed_hosts", &self.http_allowed_hosts)
            .field("cors_allowed_origins", &self.cors_allowed_origins)
            .field("max_http_body_bytes", &self.max_http_body_bytes)
            .field("default_meter_interval_ms", &self.default_meter_interval_ms)
            .field("max_connections", &self.max_connections)
            .field("preset_sandbox_dir", &self.preset_sandbox_dir)
            .finish()
    }
}
impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            http_port: 8088,
            http_bind: (Ipv4Addr::LOCALHOST, 8088).into(),
            tcp_bind: (Ipv4Addr::LOCALHOST, 8099).into(),
            allow_lan_bind: false,
            auth: ApiAuthConfig::default(),
            xml_root_mode: XmlRootMode::default(),
            strict_http_status: false,
            http_allowed_hosts: Vec::new(),
            cors_allowed_origins: Vec::new(),
            max_http_body_bytes: 1_048_576,
            default_meter_interval_ms: 50,
            max_connections: 128,
            preset_sandbox_dir: None,
        }
    }
}
impl ApiConfig {
    pub fn validate(&self) -> Result<(), ApiError> {
        let local = self.http_bind.ip().is_loopback() && self.tcp_bind.ip().is_loopback();
        if !(local || self.allow_lan_bind) {
            return Err(ApiError::invalid(
                "allow_lan_bind",
                "non-loopback binding requires allow_lan_bind",
            ));
        }
        self.xml_root_mode.effective_root_tag()?;
        Ok(())
    }
    #[must_use]
    pub fn http_port(&self) -> u16 {
        self.effective_http_bind().port()
    }

    pub(crate) fn effective_http_bind(&self) -> SocketAddr {
        if self.http_bind == SocketAddr::from((Ipv4Addr::LOCALHOST, 8088)) {
            (Ipv4Addr::LOCALHOST, self.http_port).into()
        } else {
            self.http_bind
        }
    }
    #[must_use]
    pub const fn tcp_port(&self) -> u16 {
        self.tcp_bind.port()
    }
    #[must_use]
    pub fn http_error_mode(&self) -> HttpErrorMode {
        self.strict_http_status.into()
    }
}
