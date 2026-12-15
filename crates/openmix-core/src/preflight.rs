//! Shared preflight diagnostics and local media relinking types.

use crate::{InputId, InputRecord};
use serde::Serialize;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    #[default]
    Unchecked,
    Pending,
    Fresh,
    Stale,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Pass,
    Warning,
    Error,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckCode {
    MediaReadable,
    MediaMissing,
    MediaInaccessible,
    MediaUnsupported,
    MediaUnchecked,
    DevicePresent,
    DeviceMissing,
    DeviceBusy,
    DevicePermissionDenied,
    DeviceUnknown,
    DestinationWritable,
    DestinationInaccessible,
    DiskLow,
    DiskInsufficient,
    DiskUnknown,
    ToolAvailable,
    ToolUnavailable,
    EncoderUnavailable,
    EncoderHeadroomUnknown,
}

impl CheckCode {
    #[must_use]
    pub const fn severity(self) -> Severity {
        use CheckCode as C;
        match self {
            C::MediaReadable | C::DevicePresent | C::DestinationWritable | C::ToolAvailable => {
                Severity::Pass
            }
            C::DiskLow => Severity::Warning,
            C::MediaUnchecked | C::DeviceUnknown | C::DiskUnknown | C::EncoderHeadroomUnknown => {
                Severity::Unknown
            }
            _ => Severity::Error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckTarget {
    InputMedia,
    PlaylistEntry,
    Stinger,
    TitleTemplate,
    TitleImage,
    VideoCapture,
    AudioCapture,
    ProgramRecording,
    DualRecording,
    IsoRecording,
    Stream,
    Ffmpeg,
    Ffprobe,
}

/// Explicitly typed wire data. Paths, labels and process output never cross this boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CheckDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<Codec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_encoder: Option<Encoder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listed_encoder: Option<Encoder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software_fallback_listed: Option<bool>,
    // Listing an encoder does not establish a session limit or remaining headroom.
    pub session_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_origin: Option<ToolOrigin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    ProRes422,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoder {
    Auto,
    Nvenc,
    Qsv,
    Amf,
    Vaapi,
    VideoToolbox,
    Software,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOrigin {
    Bundled,
    Override,
    SearchPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub code: CheckCode,
    pub severity: Severity,
    pub target: CheckTarget,
    pub item_id: Option<InputId>,
    pub details: CheckDetails,
}

impl Check {
    #[must_use]
    pub fn new(code: CheckCode, target: CheckTarget) -> Self {
        Self {
            code,
            severity: code.severity(),
            target,
            item_id: None,
            details: CheckDetails::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Assessment {
    /// Studio revision captured when the check started, independent of subsequent ticks.
    pub revision: Option<u64>,
    pub freshness: Freshness,
    pub checks: Arc<[Check]>,
}

/// A local path on an input. Playlist entries have no separate ID, so an edit
/// also verifies the input configuration captured when the plan was created.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MediaField {
    Source,
    PlaylistEntry(usize),
    TitleImage(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaTarget {
    pub input: InputId,
    pub field: MediaField,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelinkEdit {
    pub target: MediaTarget,
    pub expected_input: Arc<InputRecord>,
    pub expected_override: Option<String>,
    pub replacement: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedRoute {
    ProgramTransitionOrOverlay,
    Recording,
    Streaming,
    Iso,
    Replay,
    External,
    VirtualCamera,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelinkError {
    Stale,
    InvalidReplacement,
    Busy,
    TimedOut,
    Protected(ProtectedRoute),
}
