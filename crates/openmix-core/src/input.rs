//! Input kinds, typed source configuration, playback state, and the input record.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::audio::InputAudioState;
use crate::call::CallSourceConfig;
use crate::error::CoreError;
use crate::ids::{FrameRate, InputId, MixId, SlotNumber};
use crate::trim::{CuePoint, SkipSegment, TrimView};
use crate::validate::{float_range, int_range};
use crate::visual::{
    AspectFitMode, ChromaKeyConfig, ColorCorrectionConfig, CropRect, LayerStack, LumaKeyConfig,
    Transform2D3D,
};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppAudioTarget {
    /// Executable or application name used for display and PID auto-rediscovery
    /// (e.g., `"Spotify.exe"`, `"Discord.exe"`, `"firefox"`).
    pub process_name: String,
    /// Optional last-known OS PID (ephemeral hint; falls back to `process_name` if stale).
    pub pid: Option<u32>,
    /// Optional window title hint for disambiguating multi-process apps.
    pub window_title: Option<String>,
    /// `false` (default) = capture ONLY this process tree; `true` = capture everything EXCEPT this process tree.
    pub exclude_target: bool,
}

/// High-level functional classification of an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputKind {
    WebBrowser,
    Blank,
    Color,
    TestPattern,
    VideoFile,
    Image,
    ImageSequence,
    AudioFile,
    AudioDevice,
    CaptureDevice,
    ScreenCapture,
    NetworkStream,
    Title,
    Playlist,
    Virtual,
    Mix,
    Call,
    Replay,
}

impl InputKind {
    /// Time-based sources own a playhead and default to `Paused`.
    #[must_use]
    pub const fn is_time_based(self) -> bool {
        matches!(
            self,
            Self::VideoFile | Self::AudioFile | Self::ImageSequence | Self::Playlist | Self::Replay
        )
    }

    /// Initial `InputAudioState::has_audio` assigned on `AddInput`.
    #[must_use]
    pub const fn default_has_audio(self) -> bool {
        matches!(
            self,
            Self::AudioDevice
                | Self::AudioFile
                | Self::VideoFile
                | Self::CaptureDevice
                | Self::ScreenCapture
                | Self::NetworkStream
                | Self::Playlist
                | Self::Replay
                | Self::Call
        )
    }

    /// Initial Audio-Follow-Video flag: enabled for video/media sources, disabled
    /// for live audio devices and remote Call guests.
    #[must_use]
    pub const fn default_auto_mix(self) -> bool {
        !matches!(self, Self::AudioDevice | Self::Call)
    }
}

/// Typed source-specific configuration stored on an `InputRecord`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputSourceConfig {
    WebBrowser(crate::WebBrowserConfig),
    Blank,
    Color {
        /// Default `[0, 0, 0, 255]`.
        rgba: [u8; 4],
    },
    TestPattern {
        pattern: TestPatternKind,
        animated: bool,
    },
    VideoFile {
        path: String,
    },
    Image {
        path: String,
    },
    ImageSequence {
        directory: String,
        fps: FrameRate,
    },
    AudioFile {
        path: String,
    },
    /// Live hardware audio capture device (microphone, line-in, audio interface, or OS loopback).
    AudioDevice {
        device_id: String,
        /// `1..=16`, default `2`.
        channels: u8,
        /// `None` => inherit `ProductionSettings::sample_rate_hz`.
        sample_rate_hz: Option<u32>,
        /// `true` for desktop/output loopback capture.
        loopback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_audio: Option<AppAudioTarget>,
    },
    CaptureDevice {
        device_id: String,
        width: Option<u32>,
        height: Option<u32>,
        fps: Option<FrameRate>,
        pixel_format: Option<String>,
    },
    ScreenCapture {
        target: ScreenCaptureTarget,
        capture_cursor: bool,
    },
    NetworkStream {
        protocol: StreamProtocol,
        /// Full stream URI. For SRT, standard query parameters are encoded in the URL
        /// (e.g. `srt://host:9000?mode=caller&streamid=...&latency=200000&passphrase=...`).
        /// Security note: preset files persist `url` verbatim; UI/API callers should warn
        /// operators before saving plaintext credentials or passphrases to shared preset files.
        url: String,
        latency_ms: u32,
    },
    Title {
        template_path: String,
    },
    Playlist {
        items: Vec<PlaylistEntry>,
        shuffle: bool,
    },
    /// Independent virtual input referencing another input's decoded media while
    /// owning its own transform, crop, keying, color correction, and layer stack.
    Virtual {
        source_input: InputId,
    },
    /// Re-entry input displaying the live output of auxiliary Mix 2..4.
    /// `MixId::Main` is rejected with `CoreError::FeedbackMixProhibited`.
    Mix {
        mix: MixId,
    },
    Call(CallSourceConfig),
    Replay(crate::ReplayInputConfig),
}

impl InputSourceConfig {
    /// Derives the functional [`InputKind`] so kind and config can never diverge.
    #[must_use]
    pub const fn kind(&self) -> InputKind {
        match self {
            Self::WebBrowser(_) => InputKind::WebBrowser,
            Self::Blank => InputKind::Blank,
            Self::Color { .. } => InputKind::Color,
            Self::TestPattern { .. } => InputKind::TestPattern,
            Self::VideoFile { .. } => InputKind::VideoFile,
            Self::Image { .. } => InputKind::Image,
            Self::ImageSequence { .. } => InputKind::ImageSequence,
            Self::AudioFile { .. } => InputKind::AudioFile,
            Self::AudioDevice { .. } => InputKind::AudioDevice,
            Self::CaptureDevice { .. } => InputKind::CaptureDevice,
            Self::ScreenCapture { .. } => InputKind::ScreenCapture,
            Self::NetworkStream { .. } => InputKind::NetworkStream,
            Self::Title { .. } => InputKind::Title,
            Self::Playlist { .. } => InputKind::Playlist,
            Self::Virtual { .. } => InputKind::Virtual,
            Self::Mix { .. } => InputKind::Mix,
            Self::Replay(_) => InputKind::Replay,
            Self::Call(_) => InputKind::Call,
        }
    }

    /// The `source_input` of a `Virtual` input.
    #[must_use]
    pub const fn virtual_source(&self) -> Option<InputId> {
        match self {
            Self::Virtual { source_input } => Some(*source_input),
            _ => None,
        }
    }

    /// Validates self-contained bounds (referential checks such as `Virtual`
    /// existence and acyclicity are performed by the engine).
    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::WebBrowser(config) => config.validate(),
            Self::ImageSequence { fps, .. } => validate_frame_rate("fps", *fps),
            Self::AudioDevice {
                channels,
                sample_rate_hz,
                app_audio,
                ..
            } => {
                if let Some(t) = app_audio {
                    int_range("channels", *channels, 1, 2)?;
                    if (t.pid.is_none() && t.process_name.trim().is_empty())
                        || t.process_name.chars().count() > 260
                        || t.process_name.chars().any(char::is_control)
                    {
                        return Err(CoreError::InvalidParameter {
                            field: "process_name",
                            detail: "invalid application name or missing PID".into(),
                        });
                    }
                }
                int_range("channels", *channels, 1, 16)?;
                if let Some(rate) = sample_rate_hz {
                    int_range("sample_rate_hz", *rate, 8_000, 192_000)?;
                }
                Ok(())
            }
            Self::CaptureDevice {
                width, height, fps, ..
            } => {
                if let Some(width) = width {
                    int_range("width", *width, 1, u32::MAX)?;
                }
                if let Some(height) = height {
                    int_range("height", *height, 1, u32::MAX)?;
                }
                if let Some(fps) = fps {
                    validate_frame_rate("fps", *fps)?;
                }
                Ok(())
            }
            Self::Mix { mix } if *mix == MixId::Main => Err(CoreError::FeedbackMixProhibited),

            Self::Call(config) => config.validate(),
            Self::Playlist { items, .. } => items.iter().try_for_each(PlaylistEntry::validate),
            _ => Ok(()),
        }
    }
}

fn validate_frame_rate(field: &'static str, fps: FrameRate) -> Result<(), CoreError> {
    if fps.is_valid() {
        Ok(())
    } else {
        Err(CoreError::InvalidParameter {
            field,
            detail: format!("{}/{} must have num > 0 and den > 0", fps.num, fps.den),
        })
    }
}

/// Built-in test pattern generators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TestPatternKind {
    SmpteBars,
    ColorBars75,
    Checkerboard,
    MovingSweep,
    Grid,
}

/// Screen capture target selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenCaptureTarget {
    Display(u32),
    Window {
        title_hint: String,
        handle_hint: Option<u64>,
    },
}

/// Network ingest protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamProtocol {
    Srt,
    Rtmp,
    Rtsp,
    HttpHls,
    Ndi,
    WebRtc,
    Sdi,
    Custom,
    /// Open Media Transport (`omt://host:port/name`), served by the built-in transport or a
    /// user-installed native plugin.
    Omt,
}

impl StreamProtocol {
    /// Whether ingest and playout are served by an `ExternalMediaPlugin` instead of `FFmpeg`.
    #[must_use]
    pub const fn uses_media_plugin(self) -> bool {
        matches!(
            self,
            Self::Ndi | Self::WebRtc | Self::Sdi | Self::Custom | Self::Omt
        )
    }
}

/// One media item inside a `Playlist` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub path: String,
    pub title: String,
    pub duration_ms: u64,
    /// Per-entry in-point; unset falls back to the input-level mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_in_ms: Option<u64>,
    /// Per-entry out-point; unset falls back to the input-level mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_out_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_segments: Vec<SkipSegment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<CuePoint>,
}

impl PlaylistEntry {
    /// Entry without trim, skip or cue edits.
    #[must_use]
    pub fn new(path: impl Into<String>, title: impl Into<String>, duration_ms: u64) -> Self {
        Self {
            path: path.into(),
            title: title.into(),
            duration_ms,
            mark_in_ms: None,
            mark_out_ms: None,
            skip_segments: Vec::new(),
            cues: Vec::new(),
        }
    }

    /// Trim view where unset entry marks fall back to the input-level marks;
    /// skips and cues belong to the entry exclusively.
    #[must_use]
    pub fn trim_view(
        &self,
        fallback_in_ms: Option<u64>,
        fallback_out_ms: Option<u64>,
    ) -> TrimView<'_> {
        TrimView {
            mark_in_ms: self.mark_in_ms.or(fallback_in_ms),
            mark_out_ms: self.mark_out_ms.or(fallback_out_ms),
            skip_segments: &self.skip_segments,
            cues: &self.cues,
        }
    }

    /// Validates the entry's own edits (fallback marks are clamped at runtime).
    pub fn validate(&self) -> Result<(), CoreError> {
        self.trim_view(None, None).validate(0)
    }
}

/// Transport/playback state of an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputState {
    Paused,
    Running,
    Completed,
}

/// Live source connectivity/decoder health (ephemeral — excluded from presets).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SourceHealth {
    #[default]
    Ready,
    Connecting,
    Buffering,
    Disconnected,
    Error(String),
}

/// Playback timing and automation behavior for time-based inputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackState {
    /// `Paused`, `Running`, `Completed`.
    pub state: InputState,
    /// Current playhead position (ephemeral).
    pub position_ms: u64,
    /// Total duration in ms (`0` for live/infinite sources).
    pub duration_ms: u64,
    /// Wrap to `mark_in` (or `0`) upon reaching end.
    pub loop_enabled: bool,
    /// `0.1..=4.0`, default `1.0`.
    pub playback_rate: f32,
    /// Optional in-point clamp.
    pub mark_in_ms: Option<u64>,
    /// Optional out-point clamp (must be `> mark_in` if both set).
    pub mark_out_ms: Option<u64>,
    /// Sorted, non-overlapping skip spans (single-file inputs only).
    #[serde(default)]
    pub skip_segments: Vec<SkipSegment>,
    /// Cue/chapter points sorted by `(position_ms, id)` (single-file inputs only).
    #[serde(default)]
    pub cues: Vec<CuePoint>,
    /// Start running when entering Program/Overlay.
    pub auto_play_on_transition: bool,
    /// Seek to `mark_in`/`0` when entering Program/Overlay.
    pub auto_restart_on_transition: bool,
    /// Pause when leaving Program/Overlay.
    pub auto_pause_on_transition_out: bool,
    /// For `InputKind::Playlist`.
    pub active_playlist_index: Option<usize>,
}

impl PlaybackState {
    /// Minimum accepted playback rate.
    pub const MIN_RATE: f32 = 0.1;
    /// Maximum accepted playback rate.
    pub const MAX_RATE: f32 = 4.0;

    /// Default playback state for a freshly added input with the given source.
    #[must_use]
    pub fn for_source(source: &InputSourceConfig) -> Self {
        let mut playback = Self {
            state: InputState::Running,
            position_ms: 0,
            duration_ms: 0,
            loop_enabled: false,
            playback_rate: 1.0,
            mark_in_ms: None,
            mark_out_ms: None,
            skip_segments: Vec::new(),
            cues: Vec::new(),
            auto_play_on_transition: true,
            auto_restart_on_transition: false,
            auto_pause_on_transition_out: true,
            active_playlist_index: None,
        };
        playback.reset_ephemeral(source);
        playback
    }

    /// Resets the ephemeral transport fields (`state`, `position_ms`, `duration_ms`,
    /// `active_playlist_index`) to their per-kind load defaults.
    pub fn reset_ephemeral(&mut self, source: &InputSourceConfig) {
        let kind = source.kind();
        self.state = if kind.is_time_based() {
            InputState::Paused
        } else {
            InputState::Running
        };
        self.position_ms = match self.trim_view().start_position(0) {
            crate::TrimPosition::At(p) => p,
            crate::TrimPosition::End => self.mark_out_ms.unwrap_or(0),
        };
        self.duration_ms = 0;
        self.active_playlist_index = None;
        if let InputSourceConfig::Playlist { items, .. } = source
            && let Some(first) = items.first()
        {
            self.active_playlist_index = Some(0);
            self.duration_ms = first.duration_ms;
            let view = first.trim_view(self.mark_in_ms, self.mark_out_ms);
            self.position_ms = match view.start_position(first.duration_ms) {
                crate::TrimPosition::At(p) => p,
                crate::TrimPosition::End => view.bounds(first.duration_ms).1,
            };
        }
    }

    /// Playhead start position (`mark_in_ms.unwrap_or(0)`).
    #[must_use]
    pub fn start_position_ms(&self) -> u64 {
        self.mark_in_ms.unwrap_or(0)
    }

    /// Effective end position (`mark_out_ms.unwrap_or(duration_ms)`); `0` means unbounded.
    #[must_use]
    pub fn effective_end_ms(&self) -> u64 {
        self.mark_out_ms.unwrap_or(self.duration_ms)
    }

    /// True when the playhead sits at (or past) a bounded effective end.
    #[must_use]
    pub fn at_end(&self) -> bool {
        let end = self.effective_end_ms();
        end > 0 && self.position_ms >= end
    }

    /// Input-level trim view (single-file inputs).
    #[must_use]
    pub fn trim_view(&self) -> TrimView<'_> {
        TrimView {
            mark_in_ms: self.mark_in_ms,
            mark_out_ms: self.mark_out_ms,
            skip_segments: &self.skip_segments,
            cues: &self.cues,
        }
    }

    /// Validates a playback rate.
    pub fn validate_rate(rate: f32) -> Result<(), CoreError> {
        float_range("playback_rate", rate, Self::MIN_RATE, Self::MAX_RATE)
    }

    /// Validates mark points (`mark_out > mark_in` when both are set).
    pub fn validate_marks(
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
    ) -> Result<(), CoreError> {
        let mark_in = mark_in_ms.unwrap_or(0);
        if let Some(mark_out) = mark_out_ms
            && mark_out <= mark_in
        {
            return Err(CoreError::InvalidParameter {
                field: "mark_out_ms",
                detail: format!("mark_out_ms {mark_out} must be > mark_in_ms {mark_in}"),
            });
        }
        Ok(())
    }
}

/// Color category tags used to filter and visually group inputs in the studio rack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum InputCategory {
    #[default]
    None,
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
    Blue,
    Purple,
    Pink,
}

/// Key-value dynamic fields for Title / Graphic inputs (deterministic sorted maps).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InputDynamicFields {
    pub text: BTreeMap<String, String>,
    pub image: BTreeMap<String, String>,
    pub color: BTreeMap<String, [u8; 4]>,
    #[serde(default)]
    pub hidden_fields: std::collections::BTreeSet<String>,
}

/// Complete domain record for a single input inside the production.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputRecord {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::ptz::public_config"
    )]
    pub ptz: Option<crate::PtzConfig>,
    #[serde(default)]
    pub ptz_status: crate::PtzRuntimeStatus,
    pub id: InputId,
    pub slot: SlotNumber,
    pub title: String,
    pub short_title: String,
    pub category: InputCategory,
    pub source: InputSourceConfig,
    pub playback: PlaybackState,
    /// Ephemeral runtime status.
    pub health: SourceHealth,
    pub transform: Transform2D3D,
    pub crop: CropRect,
    pub fit_mode: AspectFitMode,
    pub chroma_key: ChromaKeyConfig,
    pub luma_key: LumaKeyConfig,
    pub color_correction: ColorCorrectionConfig,
    pub layers: LayerStack,
    pub dynamic_fields: InputDynamicFields,
    #[serde(default)]
    pub title_config: crate::TitleConfig,
    pub audio: InputAudioState,
}

impl InputRecord {
    /// Functional kind derived from the source configuration.
    #[must_use]
    pub const fn kind(&self) -> InputKind {
        self.source.kind()
    }

    /// Trim view governing the item currently selected for playback: the active
    /// playlist entry (unset marks fall back to the input-level marks) or the
    /// input-level settings for single-file inputs.
    #[must_use]
    pub fn active_trim_view(&self) -> TrimView<'_> {
        let playback = &self.playback;
        if let InputSourceConfig::Playlist { items, .. } = &self.source {
            let index = playback.active_playlist_index.unwrap_or(0);
            return match items.get(index) {
                Some(entry) => entry.trim_view(playback.mark_in_ms, playback.mark_out_ms),
                None => TrimView {
                    mark_in_ms: playback.mark_in_ms,
                    mark_out_ms: playback.mark_out_ms,
                    skip_segments: &[],
                    cues: &[],
                },
            };
        }
        playback.trim_view()
    }

    /// Outgoing graph edges (every populated layer source regardless of
    /// visibility, plus the `Virtual` source) used for acyclicity checks.
    pub fn reference_edges(&self) -> impl Iterator<Item = InputId> + '_ {
        self.layers
            .slots
            .iter()
            .flatten()
            .map(|layer| layer.source)
            .chain(self.source.virtual_source())
    }
}
