#![forbid(unsafe_code)]
use crate::{
    CoreError,
    validate::{float_range, int_range},
};
use serde::{Deserialize, Serialize};
pub const MAX_PTZ_PRESETS: u8 = 16;
pub const DEFAULT_VISCA_UDP_PORT: u16 = 52381;
pub const DEFAULT_VISCA_TCP_PORT: u16 = 5678;
pub const DEFAULT_ONVIF_PORT: u16 = 80;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtzProtocol {
    #[default]
    ViscaOverIpUdp,
    ViscaOverIpTcp,
    ViscaRawUdp,
    Onvif,
    Virtual,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PtzPresetSlot {
    /// 1-based slot index (`1..=16`).
    pub slot: u8,
    pub name: String,
    /// Optional camera-side ONVIF preset token (or VISCA memory index `slot - 1`).
    pub remote_token: Option<String>,
    /// Optional virtual/cached normalized coordinates (`-1.0..=1.0` pan/tilt, `0.0..=1.0` zoom).
    pub pan: f32,
    pub tilt: f32,
    pub zoom: f32,
    /// Recall speed (`0.05..=1.0`, default `0.5`).
    pub recall_speed: f32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PtzConfig {
    pub enabled: bool,
    pub protocol: PtzProtocol,
    /// Hostname or IP address (e.g., `"192.168.1.100"`). Required for network protocols.
    pub host: String,
    /// Target UDP/TCP/HTTP port (`1..=65535`).
    pub port: u16,
    /// VISCA camera address (`1..=7`, default `1`).
    pub camera_address: u8,
    /// ONVIF HTTP username (optional).
    pub username: String,
    /// ONVIF HTTP password (redacted in Debug & API GET responses!).
    pub password: String,
    /// Optional ONVIF media profile token (auto-selected if empty).
    pub profile_token: String,
    /// Default manual movement speed (`0.05..=1.0`, default `0.5`).
    pub default_speed: f32,
    /// Flip horizontal pan direction.
    pub invert_pan: bool,
    /// Flip vertical tilt direction.
    pub invert_tilt: bool,
    /// Up to 16 named presets (unique `slot` in `1..=16`, sorted by `slot`).
    pub presets: Vec<PtzPresetSlot>,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PtzRuntimeStatus {
    pub connected: bool,
    pub moving: bool,
    pub active_preset: Option<u8>,
    pub pan: f32,
    pub tilt: f32,
    pub zoom: f32,
    pub last_error: Option<String>,
}

impl Default for PtzPresetSlot {
    fn default() -> Self {
        Self {
            slot: 1,
            name: String::new(),
            remote_token: None,
            pan: 0.,
            tilt: 0.,
            zoom: 0.,
            recall_speed: 0.5,
        }
    }
}
impl PtzPresetSlot {
    pub fn validate(&self) -> Result<(), CoreError> {
        int_range("slot", self.slot, 1, MAX_PTZ_PRESETS)?;
        float_range("pan", self.pan, -1., 1.)?;
        float_range("tilt", self.tilt, -1., 1.)?;
        float_range("zoom", self.zoom, 0., 1.)?;
        float_range("recall_speed", self.recall_speed, 0.05, 1.)
    }
}
impl Default for PtzConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            protocol: PtzProtocol::default(),
            host: String::new(),
            port: DEFAULT_VISCA_UDP_PORT,
            camera_address: 1,
            username: String::new(),
            password: String::new(),
            profile_token: String::new(),
            default_speed: 0.5,
            invert_pan: false,
            invert_tilt: false,
            presets: vec![],
        }
    }
}
impl PtzConfig {
    #[must_use]
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        if !copy.password.is_empty() {
            copy.password = "***".into();
        }
        copy
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.protocol != PtzProtocol::Virtual
            && (self.enabled || !self.host.is_empty())
            && (self.host.is_empty()
                || self
                    .host
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || "/?#@".contains(c))
                || (self.host.parse::<std::net::IpAddr>().is_err()
                    && url::Host::parse(&self.host).is_err()))
        {
            return Err(CoreError::InvalidParameter {
                field: "host",
                detail: "expected camera hostname or IP".into(),
            });
        }
        int_range("port", self.port, 1, u16::MAX)?;
        int_range("camera_address", self.camera_address, 1, 7)?;
        float_range("default_speed", self.default_speed, 0.05, 1.)?;
        let mut last = 0;
        for p in &self.presets {
            p.validate()?;
            if p.slot <= last {
                return Err(CoreError::InvalidParameter {
                    field: "slot",
                    detail: "preset slots must be unique and sorted".into(),
                });
            }
            last = p.slot;
        }
        Ok(())
    }
}
impl std::fmt::Debug for PtzConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let safe = self.redacted();
        f.debug_struct("PtzConfig")
            .field("enabled", &safe.enabled)
            .field("protocol", &safe.protocol)
            .field("host", &safe.host)
            .field("port", &safe.port)
            .field("camera_address", &safe.camera_address)
            .field("username", &safe.username)
            .field("password", &safe.password)
            .field("profile_token", &safe.profile_token)
            .field("default_speed", &safe.default_speed)
            .field("invert_pan", &safe.invert_pan)
            .field("invert_tilt", &safe.invert_tilt)
            .field("presets", &safe.presets)
            .finish()
    }
}
#[allow(clippy::ref_option)] // serde serialize_with signature
pub(crate) fn public_config<S: serde::Serializer>(
    value: &Option<PtzConfig>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value
        .as_ref()
        .map(PtzConfig::redacted)
        .serialize(serializer)
}
