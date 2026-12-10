use std::{
    env, fmt,
    net::SocketAddr,
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;
use url::Url;

use crate::protocol::IceServer;

/// Call server settings loaded from the environment or a supplied lookup.
#[derive(Clone)]
pub struct Config {
    bind_addr: SocketAddr,
    public_url: String,
    ws_origin: String,
    host_key_digest: [u8; 32],
    stun_urls: Vec<String>,
    turn_urls: Vec<String>,
    turn_shared_secret: String,
    turn_credential_ttl_secs: u64,
    pub(crate) max_rooms: usize,
    pub(crate) max_slots_per_room: usize,
    pub(crate) room_idle_ttl: Duration,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("bind_addr", &self.bind_addr)
            .field("public_url", &self.public_url)
            .field("host_api_key", &"<REDACTED>")
            .field("turn_shared_secret", &"<REDACTED>")
            .field("max_rooms", &self.max_rooms)
            .field("max_slots_per_room", &self.max_slots_per_room)
            .field("room_idle_ttl", &self.room_idle_ttl)
            .finish_non_exhaustive()
    }
}

/// A configuration error that never includes an environment variable's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(&'static str);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn from_env(dev_insecure_ephemeral_key: bool) -> Result<Self, ConfigError> {
        Self::load(dev_insecure_ephemeral_key, |key| match env::var(key) {
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => Err(ConfigError(key)),
        })
    }

    /// Load named settings without changing process-wide environment variables.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        dev_insecure_ephemeral_key: bool,
    ) -> Result<Self, ConfigError> {
        Self::load(dev_insecure_ephemeral_key, |key| Ok(lookup(key)))
    }

    fn load(
        dev: bool,
        lookup: impl Fn(&'static str) -> Result<Option<String>, ConfigError>,
    ) -> Result<Self, ConfigError> {
        let bind_addr: SocketAddr = setting(&lookup, "CALL_BIND_ADDR", "127.0.0.1:8910")?;
        let public_url: Url = setting(&lookup, "CALL_PUBLIC_URL", "http://127.0.0.1:8910")?;
        if !matches!(public_url.scheme(), "http" | "https")
            || public_url.host().is_none()
            || !public_url.username().is_empty()
            || public_url.password().is_some()
            || public_url.path() != "/"
            || public_url.query().is_some()
            || public_url.fragment().is_some()
        {
            return Err(ConfigError("CALL_PUBLIC_URL must be an HTTP(S) origin"));
        }
        let public_url = public_url.origin().ascii_serialization();
        let ws_origin = format!("ws{}", &public_url[4..]);
        if dev && !bind_addr.ip().is_loopback() {
            return Err(ConfigError(
                "ephemeral development mode requires a loopback bind address",
            ));
        }
        let host_key = match lookup("HOST_API_KEY")? {
            Some(key) if key.chars().count() >= 24 => key,
            _ if dev => random_token::<32>()
                .map_err(|_| ConfigError("could not generate a development key"))?,
            _ => {
                return Err(ConfigError(
                    "HOST_API_KEY must contain at least 24 characters",
                ));
            }
        };
        let stun_urls = list(
            lookup("STUN_URLS")?
                .as_deref()
                .unwrap_or("stun:stun.l.google.com:19302"),
        );
        let turn_urls = list(lookup("TURN_URLS")?.as_deref().unwrap_or_default());
        let turn_shared_secret = lookup("TURN_SHARED_SECRET")?.unwrap_or_default();
        if !turn_urls.is_empty() && turn_shared_secret.trim().is_empty() {
            return Err(ConfigError(
                "TURN_SHARED_SECRET is required when TURN_URLS is set",
            ));
        }
        let turn_credential_ttl_secs = positive(&lookup, "TURN_CREDENTIAL_TTL_SECS", "21600")?;
        if unix_seconds()
            .checked_add(turn_credential_ttl_secs)
            .is_none()
        {
            return Err(ConfigError("TURN_CREDENTIAL_TTL_SECS is too large"));
        }
        Ok(Self {
            bind_addr,
            public_url,
            ws_origin,
            host_key_digest: digest(&host_key),
            stun_urls,
            turn_urls,
            turn_shared_secret,
            turn_credential_ttl_secs,
            max_rooms: positive(&lookup, "MAX_ROOMS", "64")?,
            max_slots_per_room: positive(&lookup, "MAX_SLOTS_PER_ROOM", "16")?,
            room_idle_ttl: Duration::from_secs(positive(&lookup, "ROOM_IDLE_TTL_SECS", "14400")?),
        })
    }

    #[must_use]
    pub fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    pub(crate) fn host_authorized(&self, candidate: &str) -> bool {
        bool::from(self.host_key_digest.ct_eq(&digest(candidate)))
    }

    pub(crate) fn ws_origin(&self) -> &str {
        &self.ws_origin
    }

    pub(crate) fn join_url(&self, token: &str) -> String {
        format!("{}/join/{token}", self.public_url)
    }

    pub(crate) fn ice_servers(&self, identity: &str) -> Vec<IceServer> {
        self.ice_servers_at(identity, unix_seconds())
    }

    fn ice_servers_at(&self, identity: &str, now: u64) -> Vec<IceServer> {
        let mut servers = Vec::with_capacity(2);
        if !self.stun_urls.is_empty() {
            servers.push(IceServer {
                urls: self.stun_urls.clone(),
                username: None,
                credential: None,
            });
        }
        if !self.turn_urls.is_empty() {
            let username = format!(
                "{}:{identity}",
                now.saturating_add(self.turn_credential_ttl_secs)
            );
            let credential = turn_password(&self.turn_shared_secret, &username);
            servers.push(IceServer {
                urls: self.turn_urls.clone(),
                username: Some(username),
                credential: Some(credential),
            });
        }
        servers
    }
}

fn setting<T: FromStr>(
    lookup: &impl Fn(&'static str) -> Result<Option<String>, ConfigError>,
    name: &'static str,
    default: &str,
) -> Result<T, ConfigError> {
    lookup(name)?
        .as_deref()
        .unwrap_or(default)
        .parse()
        .map_err(|_| ConfigError(name))
}

fn positive<T: FromStr + Default + PartialOrd>(
    lookup: &impl Fn(&'static str) -> Result<Option<String>, ConfigError>,
    name: &'static str,
    default: &str,
) -> Result<T, ConfigError> {
    let value = setting(lookup, name, default)?;
    if value <= T::default() {
        return Err(ConfigError(name));
    }
    Ok(value)
}

fn list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

pub(crate) fn random_token<const N: usize>() -> Result<String, getrandom::Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn turn_password(secret: &str, username: &str) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts arbitrary key lengths");
    mac.update(username.as_bytes());
    STANDARD.encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_FIXTURE: &str = "studio-key-for-assertions";
    const TURN_FIXTURE: &str = "turn-fixture";

    #[test]
    fn startup_fails_closed_and_development_mode_is_loopback_only() {
        assert!(Config::from_lookup(|_| None, false).is_err());
        assert!(
            Config::from_lookup(
                |name| (name == "HOST_API_KEY").then(|| "short".into()),
                false
            )
            .is_err()
        );
        assert!(Config::from_lookup(|_| None, true).is_ok());
        assert!(
            Config::from_lookup(
                |name| (name == "CALL_BIND_ADDR").then(|| "0.0.0.0:8910".into()),
                true
            )
            .is_err()
        );
        assert!(
            Config::from_lookup(
                |name| match name {
                    "HOST_API_KEY" => Some(KEY_FIXTURE.into()),
                    "TURN_URLS" => Some("turn:call.example.com".into()),
                    _ => None,
                },
                false
            )
            .is_err()
        );
    }

    #[test]
    fn host_comparison_rejects_mismatches_at_every_position() {
        let config = Config::from_lookup(
            |name| (name == "HOST_API_KEY").then(|| KEY_FIXTURE.into()),
            false,
        )
        .unwrap();
        assert!(config.host_authorized(KEY_FIXTURE));
        for index in 0..KEY_FIXTURE.len() {
            let mut candidate = KEY_FIXTURE.to_owned();
            candidate.replace_range(index..=index, "!");
            assert!(!config.host_authorized(&candidate));
        }
        assert!(!config.host_authorized(&KEY_FIXTURE[..24]));
    }

    #[test]
    fn turn_rest_credentials_use_standard_base64_and_unix_expiry() {
        let config = Config::from_lookup(
            |name| match name {
                "HOST_API_KEY" => Some(KEY_FIXTURE.into()),
                "STUN_URLS" => Some("stun:call.example.com".into()),
                "TURN_URLS" => Some("turn:call.example.com".into()),
                "TURN_SHARED_SECRET" => Some(TURN_FIXTURE.into()),
                _ => None,
            },
            false,
        )
        .unwrap();
        let servers = config.ice_servers_at("sl_fixture", 1_700_000_000);
        assert_eq!(servers[0].urls, ["stun:call.example.com"]);
        assert!(servers[0].credential.is_none());
        assert_eq!(
            servers[1].username.as_deref(),
            Some("1700021600:sl_fixture")
        );
        assert_eq!(
            servers[1].credential.as_deref(),
            Some("t4DwzEZwEpIRh7UOSCc9lFj78sw=")
        );
        assert_eq!(
            config.ice_servers_at("studio", 1_700_000_001)[1]
                .username
                .as_deref(),
            Some("1700021601:studio")
        );
        let config_debug = format!("{config:?}");
        assert!(config_debug.contains("<REDACTED>"));
        assert!(!config_debug.contains(KEY_FIXTURE));
        assert!(!config_debug.contains(TURN_FIXTURE));
        let ice_debug = format!("{servers:?}");
        assert!(ice_debug.contains("<REDACTED>"));
        assert!(!ice_debug.contains(servers[1].username.as_ref().unwrap()));
        assert!(!ice_debug.contains(servers[1].credential.as_ref().unwrap()));
    }
}
