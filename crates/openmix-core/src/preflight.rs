//! Shared preflight diagnostics and local media relinking types.

use crate::{CueHealthIssue, CueId, InputId, InputRecord};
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
    MediaTrimStale,
    DevicePresent,
    DeviceMissing,
    DeviceBusy,
    DevicePermissionDenied,
    DeviceUnknown,
    AudioBusAvailable,
    AudioBusUnavailable,
    CaptionSttUnavailable,
    DualCanvasDisabledForRoute,
    DestinationWritable,
    DestinationInaccessible,
    DiskLow,
    DiskInsufficient,
    DiskUnknown,
    ToolAvailable,
    ToolUnavailable,
    EncoderUnavailable,
    EncoderHeadroomUnknown,
    RundownTargetMissing,
    /// A plugin-backed input or external output has no loaded plugin with the needed capability.
    MediaPluginUnavailable,
}

impl CheckCode {
    #[must_use]
    pub const fn severity(self) -> Severity {
        use CheckCode as C;
        match self {
            C::MediaReadable
            | C::DevicePresent
            | C::DestinationWritable
            | C::ToolAvailable
            | C::AudioBusAvailable => Severity::Pass,
            C::CaptionSttUnavailable
            | C::DualCanvasDisabledForRoute
            | C::DiskLow
            | C::MediaTrimStale
            | C::RundownTargetMissing
            | C::MediaPluginUnavailable => Severity::Warning,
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
    Captions,
    InputMedia,
    PlaylistEntry,
    Stinger,
    TitleTemplate,
    TitleImage,
    VideoCapture,
    AudioCapture,
    ExternalOutput,
    ProgramRecording,
    DualRecording,
    IsoRecording,
    Stream,
    Ffmpeg,
    Ffprobe,
    RundownCue,
    ReplayStorage,
    Plugin,
}

/// Explicitly typed wire data. Paths, labels and process output never cross this boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CheckDetails {
    /// Local operator details. Paths are omitted from the public preflight response.
    #[serde(skip)]
    pub directory: Option<std::path::PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_bus: Option<crate::AudioBusId>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cue_id: Option<CueId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rundown_issue: Option<CueHealthIssue>,
    /// Protocol whose plugin is missing, for `MediaPluginUnavailable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<crate::StreamProtocol>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_stale_and_rundown_target_checks_are_nonblocking_warnings() {
        assert_eq!(CheckCode::MediaTrimStale.severity(), Severity::Warning);
        assert_eq!(
            CheckCode::RundownTargetMissing.severity(),
            Severity::Warning
        );

        let mut trim = Check::new(CheckCode::MediaTrimStale, CheckTarget::InputMedia);
        trim.details.media_duration_ms = Some(1_250);
        let trim_json = serde_json::to_value(&trim).unwrap();
        assert_eq!(trim_json["code"], "media_trim_stale");
        assert_eq!(trim_json["severity"], "warning");
        assert_eq!(trim_json["target"], "input_media");
        assert_eq!(trim_json["details"]["media_duration_ms"], 1_250);
        assert!(trim_json["details"].get("cue_id").is_none());
        assert!(trim_json["details"].get("rundown_issue").is_none());

        let cue_id = CueId::new();
        let input_id = InputId::new();
        let mut rundown = Check::new(CheckCode::RundownTargetMissing, CheckTarget::RundownCue);
        rundown.item_id = Some(input_id);
        rundown.details.channel = Some(2);
        rundown.details.cue_id = Some(cue_id);
        rundown.details.rundown_issue = Some(CueHealthIssue::MissingInput { input_id });
        let rundown_json = serde_json::to_value(&rundown).unwrap();
        assert_eq!(rundown_json["code"], "rundown_target_missing");
        assert_eq!(rundown_json["severity"], "warning");
        assert_eq!(rundown_json["target"], "rundown_cue");
        assert_eq!(rundown_json["details"]["channel"], 2);
        assert_eq!(rundown_json["details"]["cue_id"], cue_id.to_string());
        assert_eq!(
            rundown_json["details"]["rundown_issue"]["kind"],
            "missing_input"
        );
        assert!(rundown_json["details"].get("media_duration_ms").is_none());
    }
}
