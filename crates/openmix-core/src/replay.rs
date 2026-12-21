//! Replay preferences, session highlights, dual transports and media telemetry.
use crate::{CoreError, InputId, ReplayEventId, TransitionKind};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
pub const MAX_REPLAY_CAMERAS: usize = 4;
pub const MAX_REPLAY_BANKS: usize = 8;
pub const MAX_REPLAY_EVENTS: usize = 256;
pub const MIN_REPLAY_SPEED: f32 = 0.10;
pub const MAX_REPLAY_SPEED: f32 = 1.00;
pub const MIN_BUFFER_SECONDS: u32 = 5;
pub const MAX_BUFFER_SECONDS: u32 = 600;
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ReplayChannel {
    #[default]
    A,
    B,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReplayInputConfig {
    #[serde(default)]
    pub channel: ReplayChannel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayStorageMode {
    #[default]
    Ram,
    Disk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCaptureProfile {
    /// Captures at production resolution (up to 1920x1080).
    Native,
    /// Scales capture to 1280x720 for balanced 4-cam CPU/RAM/disk usage.
    #[default]
    P720,
    /// Scales capture to 960x540 for ultra-lightweight 4-cam RAM rolling buffers.
    P540,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplaySlowMoMode {
    /// Crisp nearest-frame hold (minimum CPU).
    Nearest,
    /// Linearly blends adjacent frames during fractional slow-motion (`speed < 1.0`).
    #[default]
    Blend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayAudioMode {
    /// Plays synchronized audio at 1.0x and automatically mutes during slow motion (< 0.99x).
    #[default]
    MuteInSlowMo,
    /// Plays time-stretched/resampled audio at all speeds.
    TimeScaled,
    /// Always muted.
    Muted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayConfig {
    /// Up to 4 studio inputs mapped to Camera 1..4 (`None` = unassigned).
    #[serde(
        default,
        serialize_with = "crate::dynamic_inputs_serde::serialize",
        deserialize_with = "camera_inputs"
    )]
    pub camera_inputs: [Option<InputId>; MAX_REPLAY_CAMERAS],
    /// Rolling buffer storage backend (`Ram` or `Disk`).
    #[serde(default)]
    pub storage_mode: ReplayStorageMode,
    /// Directory for `.omxr` rolling segments when `storage_mode == Disk` (and default export folder).
    #[serde(default)]
    pub storage_directory: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub camera_storage_directories: BTreeMap<String, String>,
    /// Target rolling window in seconds (`5..=600`, default `60`).
    #[serde(default = "default_buffer_seconds")]
    pub buffer_seconds: u32,
    /// Maximum RAM budget across all cameras in MiB (`64..=8192`, default `512`).
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u32,
    /// Minimum free disk space safety floor in MiB (`256..=65536`, default `2048`).
    #[serde(default = "default_min_free_disk_mb")]
    pub min_free_disk_mb: u32,
    /// Capture resolution profile (`Native`, `P720`, `P540`).
    #[serde(default)]
    pub capture_profile: ReplayCaptureProfile,
    /// Intra-frame JPEG quality (`50..=95`, default `82`).
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
    /// Slow-motion frame synthesis mode.
    #[serde(default)]
    pub slow_mo_mode: ReplaySlowMoMode,
    /// Replay playback audio behavior.
    #[serde(default)]
    pub audio_mode: ReplayAudioMode,
    /// Default playback speed assigned to newly marked events (`0.10..=1.00`, default `0.50`).
    #[serde(default = "default_event_speed")]
    pub default_speed: f32,
    /// Default quick-mark clip length in seconds (`2..=120`, default `10`).
    #[serde(default = "default_quick_mark_seconds")]
    pub default_clip_seconds: u32,
    /// Transition used when bringing Replay onto Main Program (`Cut`, `Fade`, `Stinger1..8`, etc.).
    #[serde(default = "default_replay_transition")]
    pub transition_in: TransitionKind,
    /// Duration in ms for `transition_in` (`0..=10_000`, default `500`; ignored for `Cut`, uses stinger config if `0`).
    #[serde(default = "default_replay_transition_ms")]
    pub transition_in_ms: u32,
    /// Transition used when returning from Replay back to the live Program input.
    #[serde(default = "default_replay_transition")]
    pub transition_out: TransitionKind,
    /// Duration in ms for `transition_out` (`0..=10_000`, default `500`).
    #[serde(default = "default_replay_transition_ms")]
    pub transition_out_ms: u32,
    /// Automatically transition back to the remembered live input when an on-air Replay event/playlist finishes.
    #[serde(default = "default_true")]
    pub auto_return_to_live: bool,
    /// Crossfade duration in ms between sequential events during highlight playlist playback (`0..=2000`, default `250`).
    #[serde(default = "default_playlist_crossfade_ms")]
    pub playlist_crossfade_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayEvent {
    pub id: ReplayEventId,
    pub name: String,
    /// Event bank / highlight playlist index (`0..MAX_REPLAY_BANKS`, UI shows `B1..B8`).
    #[serde(default)]
    pub bank: u8,
    /// Clip start timestamp on the rolling timeline in milliseconds.
    pub mark_in_ms: u64,
    /// Clip end timestamp on the rolling timeline in milliseconds (`mark_out_ms > mark_in_ms`).
    pub mark_out_ms: u64,
    /// Preferred camera angle index (`0..MAX_REPLAY_CAMERAS`).
    #[serde(default)]
    pub default_camera: u8,
    /// Cameras that had buffered video during this event window.
    #[serde(default = "default_enabled_cameras")]
    pub enabled_cameras: [bool; MAX_REPLAY_CAMERAS],
    /// Playback speed (`0.10..=1.00`).
    #[serde(default = "default_event_speed")]
    pub speed: f32,
    #[serde(default)]
    pub favorite: bool,
    /// Capture wall/timeline timestamp when marked.
    #[serde(default)]
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayChannelState {
    pub channel: ReplayChannel,
    pub playing: bool,
    #[serde(default)]
    pub quad_view: bool,
    /// When true, playhead tracks the live rolling buffer edge.
    pub live_follow: bool,
    pub looping: bool,
    /// Active camera angle (`0..MAX_REPLAY_CAMERAS`).
    pub active_camera: u8,
    /// Current playback speed (`0.10..=1.00`).
    pub speed: f32,
    /// Current timeline position in milliseconds.
    pub position_ms: u64,
    /// Currently loaded single event, if any.
    pub active_event_id: Option<ReplayEventId>,
    /// Currently playing highlight bank (`0..MAX_REPLAY_BANKS`), if running a bank playlist.
    pub active_playlist_bank: Option<u8>,
    /// Index inside the active bank playlist.
    pub active_playlist_index: usize,
    /// If true, when playback completes, core automatically transitions Main Program back to `return_input_id`.
    pub auto_return_armed: bool,
    /// Monotonic counter bumped on explicit seek/step/load/play actions so `ReplaySource` reacts immediately.
    pub transport_seq: u64,
    /// Last discrete frame-step request (`-1`, `+1`, etc.) consumed per `transport_seq`.
    pub pending_step_frames: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReplayRuntimeStatus {
    /// Oldest retained frame, including pinned highlights.
    pub buffer_start_ms: u64,
    /// First retained frame inside the live capture window.
    #[serde(default)]
    pub rolling_start_ms: u64,
    pub buffer_end_ms: u64,
    pub captured_frames: [u64; MAX_REPLAY_CAMERAS],
    pub dropped_frames: [u64; MAX_REPLAY_CAMERAS],
    pub storage_used_bytes: u64,
    pub storage_limit_bytes: u64,
    pub last_error: Option<String>,
    pub export_in_progress: bool,
    pub last_export_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayState {
    #[serde(default)]
    pub config: ReplayConfig,
    #[serde(default)]
    pub recording: bool,
    #[serde(default)]
    pub selected_channel: ReplayChannel,
    #[serde(default)]
    pub selected_bank: u8,
    /// Pending Mark In timestamp (ms) awaiting `MarkOut`.
    #[serde(default)]
    pub pending_mark_in_ms: Option<u64>,
    /// Remembered live Program input on `MixId::Main` before Replay transitioned on air.
    #[serde(default)]
    pub return_input_id: Option<InputId>,
    #[serde(default = "default_channels")]
    pub channels: [ReplayChannelState; 2],
    /// Ephemeral events captured during the current rolling session (not persisted as dead pointers in presets).
    #[serde(default)]
    pub events: Vec<ReplayEvent>,
    /// Ephemeral telemetry reported by `openmix-video`.
    #[serde(default)]
    pub runtime: ReplayRuntimeStatus,
}
impl ReplayRuntimeStatus {
    #[must_use]
    pub fn rolling_window_start_ms(&self) -> u64 {
        self.rolling_start_ms
            .max(self.buffer_start_ms)
            .min(self.buffer_end_ms)
    }

    #[must_use]
    pub fn rolling_duration_ms(&self) -> u64 {
        self.buffer_end_ms
            .saturating_sub(self.rolling_window_start_ms())
    }
}

impl ReplayState {
    /// Older highlights have their own seekable interval across a gap in storage.
    #[must_use]
    pub fn seek_bounds(&self, channel: &ReplayChannelState) -> (u64, u64) {
        let start = self.runtime.rolling_window_start_ms();
        if let Some(id) = channel.active_event_id
            && let Some(event) = self
                .events
                .iter()
                .find(|e| e.id == id && e.mark_in_ms < start)
        {
            return (event.mark_in_ms, event.mark_out_ms);
        }
        (start, self.runtime.buffer_end_ms)
    }
}

fn default_buffer_seconds() -> u32 {
    60
}
fn default_max_memory_mb() -> u32 {
    512
}
fn default_min_free_disk_mb() -> u32 {
    2048
}
fn default_jpeg_quality() -> u8 {
    82
}
fn default_event_speed() -> f32 {
    0.5
}
fn default_quick_mark_seconds() -> u32 {
    10
}
fn default_replay_transition() -> TransitionKind {
    TransitionKind::Fade
}
fn default_replay_transition_ms() -> u32 {
    500
}
fn default_true() -> bool {
    true
}
fn default_playlist_crossfade_ms() -> u32 {
    250
}
fn default_enabled_cameras() -> [bool; 4] {
    [true; 4]
}
impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            camera_inputs: [None; 4],
            storage_mode: ReplayStorageMode::default(),
            storage_directory: String::new(),
            camera_storage_directories: BTreeMap::new(),
            buffer_seconds: default_buffer_seconds(),
            max_memory_mb: default_max_memory_mb(),
            min_free_disk_mb: default_min_free_disk_mb(),
            capture_profile: ReplayCaptureProfile::default(),
            jpeg_quality: default_jpeg_quality(),
            slow_mo_mode: ReplaySlowMoMode::default(),
            audio_mode: ReplayAudioMode::default(),
            default_speed: default_event_speed(),
            default_clip_seconds: default_quick_mark_seconds(),
            transition_in: default_replay_transition(),
            transition_in_ms: default_replay_transition_ms(),
            transition_out: default_replay_transition(),
            transition_out_ms: default_replay_transition_ms(),
            auto_return_to_live: default_true(),
            playlist_crossfade_ms: default_playlist_crossfade_ms(),
        }
    }
}
impl Default for ReplayState {
    fn default() -> Self {
        Self {
            config: ReplayConfig::default(),
            recording: false,
            selected_channel: ReplayChannel::default(),
            selected_bank: 0,
            pending_mark_in_ms: None,
            return_input_id: None,
            channels: default_channels(),
            events: Vec::new(),
            runtime: ReplayRuntimeStatus::default(),
        }
    }
}

impl ReplayChannel {
    /// Internal frame target shared by the Replay worker and the compositor.
    #[must_use]
    pub const fn quad_surface_id(self) -> InputId {
        InputId(uuid::Uuid::from_u128(
            0x4f70_656e_4d69_7800_0052_6570_6c61_7900 + self.index() as u128,
        ))
    }

    #[must_use]
    pub fn from_quad_surface_id(id: InputId) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|channel| channel.quad_surface_id() == id)
    }

    pub const ALL: [Self; 2] = [Self::A, Self::B];
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}
fn default_channels() -> [ReplayChannelState; 2] {
    ReplayChannel::ALL.map(|channel| ReplayChannelState {
        channel,
        playing: false,
        quad_view: false,
        live_follow: true,
        looping: false,
        active_camera: 0,
        speed: 1.0,
        position_ms: 0,
        active_event_id: None,
        active_playlist_bank: None,
        active_playlist_index: 0,
        auto_return_armed: false,
        transport_seq: 0,
        pending_step_frames: 0,
    })
}
fn valid_storage_directory(path: &str) -> bool {
    let path = path.trim();
    let rest = if path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(1) == Some(&b':')
        && path
            .as_bytes()
            .get(2)
            .is_some_and(|b| matches!(b, b'/' | b'\\'))
    {
        &path[2..]
    } else {
        path
    };
    !rest.contains(['\0', ':'])
        && !path.starts_with("\\\\?\\")
        && !path.starts_with("\\\\.\\")
        && !rest.split(['/', '\\']).any(|part| {
            let trimmed = part.trim_end_matches(' ');
            trimmed == ".."
                || trimmed
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(".openmix-recovery-v1")
        })
}

impl ReplayConfig {
    #[must_use]
    pub fn storage_directory_for_camera(&self, camera_1_based: u8) -> &str {
        ["1", "2", "3", "4"]
            .get(usize::from(camera_1_based).wrapping_sub(1))
            .and_then(|key| self.camera_storage_directories.get(*key))
            .map(|path| path.trim())
            .filter(|path| !path.is_empty())
            .unwrap_or(&self.storage_directory)
    }

    /// Checks a resolved destination before opening or probing a replay directory.
    #[must_use]
    pub fn is_safe_resolved_storage_directory(path: &std::path::Path) -> bool {
        let path = path.to_string_lossy();
        // Windows canonicalization adds an extended-length prefix to local paths.
        let local = path.strip_prefix(r"\\?\").unwrap_or(&path);
        valid_storage_directory(local) && !local.starts_with("UNC\\")
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if !valid_storage_directory(&self.storage_directory) {
            return Err(CoreError::Validation(
                "invalid replay storage directory".into(),
            ));
        }
        for (camera, path) in &self.camera_storage_directories {
            if !matches!(camera.as_str(), "1" | "2" | "3" | "4") {
                return Err(CoreError::Validation(
                    "invalid replay storage camera".into(),
                ));
            }
            if !valid_storage_directory(path) {
                return Err(CoreError::Validation(
                    "invalid replay storage directory".into(),
                ));
            }
        }
        if !(MIN_BUFFER_SECONDS..=MAX_BUFFER_SECONDS).contains(&self.buffer_seconds) {
            return Err(CoreError::Validation(
                "invalid replay buffer_seconds".into(),
            ));
        }
        if !(64..=8192).contains(&self.max_memory_mb) {
            return Err(CoreError::Validation("invalid replay max_memory_mb".into()));
        }
        if !(256..=65536).contains(&self.min_free_disk_mb) {
            return Err(CoreError::Validation(
                "invalid replay min_free_disk_mb".into(),
            ));
        }
        if !(50..=95).contains(&self.jpeg_quality) {
            return Err(CoreError::Validation("invalid replay jpeg_quality".into()));
        }
        if !(MIN_REPLAY_SPEED..=MAX_REPLAY_SPEED).contains(&self.default_speed) {
            return Err(CoreError::Validation("invalid replay default_speed".into()));
        }
        if !(2..=120).contains(&self.default_clip_seconds) {
            return Err(CoreError::Validation(
                "invalid replay default_clip_seconds".into(),
            ));
        }
        if !(0..=10000).contains(&self.transition_in_ms) {
            return Err(CoreError::Validation(
                "invalid replay transition_in_ms".into(),
            ));
        }
        if !(0..=10000).contains(&self.transition_out_ms) {
            return Err(CoreError::Validation(
                "invalid replay transition_out_ms".into(),
            ));
        }
        if !(0..=2000).contains(&self.playlist_crossfade_ms) {
            return Err(CoreError::Validation(
                "invalid replay playlist_crossfade_ms".into(),
            ));
        }

        for (i, id) in self.camera_inputs.iter().enumerate() {
            if id.is_some() && self.camera_inputs[..i].contains(id) {
                return Err(CoreError::Validation("duplicate replay camera".into()));
            }
        }
        Ok(())
    }
}

// TOML cannot encode null array elements. Accept both the sparse preset
// representation and fixed-length camera arrays in JSON commands.
fn camera_inputs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<[Option<InputId>; 4], D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Cameras {
        Array([Option<InputId>; 4]),
        Sparse(
            #[serde(deserialize_with = "crate::dynamic_inputs_serde::deserialize")]
            [Option<InputId>; 4],
        ),
    }
    let (Cameras::Array(inputs) | Cameras::Sparse(inputs)) = Cameras::deserialize(deserializer)?;
    Ok(inputs)
}
