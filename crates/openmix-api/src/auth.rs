use crate::{ApiAuthConfig, ApiError, AuthMode};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};
use subtle::{Choice, ConstantTimeEq};

fn digest_eq(a: &str, b: &str) -> Choice {
    Sha256::digest(a.as_bytes()).ct_eq(&Sha256::digest(b.as_bytes()))
}
#[must_use]
pub fn constant_time_str_eq(a: &str, b: &str) -> bool {
    digest_eq(a, b).into()
}

fn basic_eq(credential: &str, username: &str, password: &str) -> bool {
    credential
        .split_once(':')
        .is_some_and(|(u, p)| bool::from(digest_eq(u, username) & digest_eq(p, password)))
}

pub fn verify_http_authorization(
    auth_cfg: &ApiAuthConfig,
    auth_header: Option<&str>,
    is_health_endpoint: bool,
) -> Result<(), ApiError> {
    if matches!(auth_cfg.mode, AuthMode::None)
        || (is_health_endpoint && auth_cfg.allow_unauthenticated_health)
    {
        return Ok(());
    }
    let (scheme, value) = auth_header
        .and_then(|h| h.split_once(' '))
        .ok_or(ApiError::Unauthorized)?;
    let valid = match &auth_cfg.mode {
        AuthMode::BearerToken { token } if scheme.eq_ignore_ascii_case("Bearer") => {
            constant_time_str_eq(value.trim(), token)
        }
        AuthMode::Basic { username, password } if scheme.eq_ignore_ascii_case("Basic") => STANDARD
            .decode(value.trim())
            .ok()
            .and_then(|v| String::from_utf8(v).ok())
            .is_some_and(|s| basic_eq(&s, username, password)),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(ApiError::Unauthorized)
    }
}
#[must_use]
pub const fn www_authenticate_header_value(mode: &AuthMode) -> Option<&'static str> {
    match mode {
        AuthMode::None => None,
        AuthMode::BearerToken { .. } => Some("Bearer realm=\"OpenMix\""),
        AuthMode::Basic { .. } => Some("Basic realm=\"OpenMix\""),
    }
}
#[must_use]
pub fn verify_tcp_credential(mode: &AuthMode, credential: &str) -> bool {
    match mode {
        AuthMode::None => true,
        AuthMode::BearerToken { token } => constant_time_str_eq(credential, token),
        AuthMode::Basic { username, password } => basic_eq(credential, username, password),
    }
}
pub const MAX_TCP_AUTH_ATTEMPTS: u8 = 3;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpAuthOutcome {
    Authenticated,
    Failed { disconnect: bool },
}
#[derive(Debug)]
pub struct TcpAuthSession<'a> {
    mode: &'a AuthMode,
    authenticated: bool,
    failed_attempts: u8,
}
impl<'a> TcpAuthSession<'a> {
    #[must_use]
    pub const fn new(mode: &'a AuthMode) -> Self {
        Self {
            mode,
            authenticated: matches!(mode, AuthMode::None),
            failed_attempts: 0,
        }
    }
    #[must_use]
    pub const fn authenticated(&self) -> bool {
        self.authenticated
    }
    #[must_use]
    pub const fn failed_attempts(&self) -> u8 {
        self.failed_attempts
    }
    pub fn authenticate(&mut self, credential: &str) -> TcpAuthOutcome {
        if self.failed_attempts >= MAX_TCP_AUTH_ATTEMPTS {
            return TcpAuthOutcome::Failed { disconnect: true };
        }
        self.authenticated = verify_tcp_credential(self.mode, credential);
        if self.authenticated {
            self.failed_attempts = 0;
            TcpAuthOutcome::Authenticated
        } else {
            self.failed_attempts += 1;
            TcpAuthOutcome::Failed {
                disconnect: self.failed_attempts == MAX_TCP_AUTH_ATTEMPTS,
            }
        }
    }
}

impl From<io::Error> for ApiError {
    fn from(error: io::Error) -> Self {
        ApiError::Io(error.to_string())
    }
}

/// Resolve each existing component before interpreting the next parent step.
/// The result describes the filesystem at validation time.
pub fn validate_sandboxed_path(
    raw_path: &str,
    sandbox_dir: Option<&Path>,
) -> Result<PathBuf, ApiError> {
    if raw_path.trim().is_empty() || raw_path.contains('\0') {
        return Err(ApiError::invalid("path", "empty path or embedded NUL"));
    }
    let path = Path::new(raw_path);
    let forbidden = || ApiError::ForbiddenPath(raw_path.to_owned());
    let Some(sandbox) = sandbox_dir else {
        if matches!(raw_path.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..])
            || raw_path.starts_with(r"\??\")
        {
            return Err(forbidden());
        }
        return Ok(path.to_owned());
    };
    let root = fs::canonicalize(sandbox)?;
    if !root.is_dir() {
        return Err(ApiError::Io("configured sandbox is not a directory".into()));
    }
    let absolute_sandbox = std::path::absolute(sandbox)?;
    let relative = if path.is_absolute() {
        path.strip_prefix(&root)
            .or_else(|_| path.strip_prefix(&absolute_sandbox))
            .map_err(|_| forbidden())?
    } else {
        path
    };
    let mut resolved = root.clone();
    for component in relative.components() {
        match component {
            Component::CurDir => continue,
            Component::ParentDir if resolved != root => {
                resolved.pop();
            }
            Component::Normal(name) => {
                // Joining an isolated Windows drive prefix could replace the base.
                if !Path::new(name).components().eq([Component::Normal(name)]) {
                    return Err(forbidden());
                }
                resolved.push(name);
                match fs::symlink_metadata(&resolved) {
                    Ok(_) => resolved = fs::canonicalize(&resolved)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e.into()),
                }
            }
            _ => return Err(forbidden()),
        }
        if !resolved.starts_with(&root) {
            return Err(forbidden());
        }
    }
    Ok(resolved)
}
