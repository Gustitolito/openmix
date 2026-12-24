//! Recording, streaming, external output, ISO recorder, fullscreen, playlist
//! session, and dynamic slot registers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::audio::AudioBusId;

use crate::error::CoreError;
use crate::ids::{DynamicSlot, InputId, MixId};

/// Program recording state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecordingState {
    /// Ephemeral.
    pub active: bool,
    /// Ephemeral.
    pub paused: bool,
    /// Ephemeral; advances on `tick(dt)` when `active && !paused`.
    pub elapsed_ms: u64,
    /// Ephemeral active output file path.
    pub filename: Option<String>,
    /// Persisted.
    pub profile_name: String,
    /// Persisted.
    pub dual_record: bool,
}

/// Connection status of a stream channel.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StreamStatus {
    #[default]
    Stopped,
    Connecting,
    Live,
    Reconnecting {
        attempt: u32,
    },
    Error(String),
}

impl StreamStatus {
    /// True for `Connecting | Live | Reconnecting { .. }`.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Live | Self::Reconnecting { .. }
        )
    }
}

/// One of the 3 streaming channels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamChannelState {
    /// 1, 2, or 3.
    pub channel: u8,
    /// Ephemeral.
    pub status: StreamStatus,
    /// Local identity of the latest explicit start, stable across reconnects.
    #[serde(skip)]
    pub start_revision: u64,
    /// Ephemeral; advances on `tick(dt)` when `status == Live`.
    pub elapsed_ms: u64,
    /// Persisted.
    pub profile_name: String,
    /// Persisted.
    pub destination_label: String,
}

impl StreamChannelState {
    /// Stopped channel with empty profile and destination.
    #[must_use]
    pub const fn new(channel: u8) -> Self {
        Self {
            channel,
            status: StreamStatus::Stopped,
            start_revision: 0,
            elapsed_ms: 0,
            profile_name: String::new(),
            destination_label: String::new(),
        }
    }
}

/// Valid stream channel numbers.
pub const STREAM_CHANNEL_RANGE: std::ops::RangeInclusive<u8> = 1..=3;
/// Valid fullscreen output indices.
pub const FULLSCREEN_OUTPUT_RANGE: std::ops::RangeInclusive<u8> = 1..=2;

/// Validates a 1-based channel number against an inclusive range.
pub fn validate_channel(
    channel: u8,
    range: &std::ops::RangeInclusive<u8>,
) -> Result<(), CoreError> {
    if range.contains(&channel) {
        Ok(())
    } else {
        Err(CoreError::ChannelOutOfRange {
            channel,
            min: *range.start(),
            max: *range.end(),
        })
    }
}

/// All 3 streaming channels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingState {
    pub channels: [StreamChannelState; 3],
}

impl Default for StreamingState {
    fn default() -> Self {
        Self {
            channels: [1, 2, 3].map(StreamChannelState::new),
        }
    }
}

impl StreamingState {
    /// True when any channel is `Connecting`, `Live`, or `Reconnecting`.
    #[must_use]
    pub fn any_active(&self) -> bool {
        self.channels.iter().any(|c| {
            matches!(
                c.status,
                StreamStatus::Connecting | StreamStatus::Live | StreamStatus::Reconnecting { .. }
            )
        })
    }
}

/// External (virtual camera / SDI) output state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalOutputState {
    pub source: OutputRoutingSource,
    pub virtual_camera_name: String,
    pub active_backend: String,
    pub frames_sent: u64,
    pub last_error: Option<String>,
    /// Ephemeral.
    pub active: bool,
    /// Local identity of the latest explicit start, stable across stop/restart observation races.
    #[serde(skip)]
    pub start_revision: u64,
    /// Ephemeral.
    pub elapsed_ms: u64,
}

pub(crate) fn camera_name() -> String {
    "OpenMix Virtual Camera".into()
}
impl Default for ExternalOutputState {
    fn default() -> Self {
        Self {
            active: false,
            start_revision: 0,
            elapsed_ms: 0,
            source: OutputRoutingSource::Program,
            virtual_camera_name: camera_name(),
            active_backend: String::new(),
            frames_sent: 0,
            last_error: None,
        }
    }
}
/// Multi-track isolated per-input recording (ISO Recorder).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IsoRecorderState {
    /// Ephemeral.
    pub active: bool,
    /// Ephemeral.
    pub elapsed_ms: u64,
    /// Persisted.
    pub selected_inputs: Vec<InputId>,
    /// Identifies the current recording session even if an observer misses a stop.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub start_revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_buses: Vec<AudioBusId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub per_input_audio_buses: BTreeMap<String, Vec<AudioBusId>>,
}

/// Source routed to a fullscreen output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OutputRoutingSource {
    #[default]
    Program,
    Preview,
    Multiview,
    VerticalProgram,
    Mix(MixId),
    Input(InputId),
}

/// Fullscreen outputs 1 and 2.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FullscreenState {
    /// Ephemeral (Output 1).
    pub active: bool,
    /// Ephemeral (Output 2).
    pub output_2_active: bool,
    /// Persisted.
    pub source_1: OutputRoutingSource,
    /// Persisted.
    pub source_2: OutputRoutingSource,
    /// Zero-based OS monitor index, or automatic selection.
    #[serde(default)]
    pub monitor_1: Option<usize>,
    /// Zero-based OS monitor index, or automatic selection.
    #[serde(default)]
    pub monitor_2: Option<usize>,
}

/// Studio-level playlist session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlaylistSessionState {
    /// Ephemeral.
    pub active: bool,
    /// Ephemeral.
    pub active_playlist_name: Option<String>,
    /// Ephemeral.
    pub current_item_index: usize,
}

/// Every output subsystem.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OutputsState {
    #[serde(default, skip_serializing_if = "crate::DualCanvasConfig::is_default")]
    pub dual_canvas: crate::DualCanvasConfig,
    pub recording: RecordingState,
    pub streaming: StreamingState,
    pub external: ExternalOutputState,
    pub iso_recorder: IsoRecorderState,
    #[serde(default, skip_serializing_if = "crate::MultiviewConfig::is_default")]
    pub multiview: crate::MultiviewConfig,
    pub fullscreen: FullscreenState,
    pub playlist: PlaylistSessionState,
}

/// Dynamic input and string value registers (`DynamicInput1..4`, `DynamicValue1..4`).
/// TOML-safe serde: `inputs` serializes as a deterministic sparse `BTreeMap<String, InputId>`
/// keyed by `"1"`..`"4"` (omitting `None` slots) so both JSON and TOML round-trip cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DynamicSlotsState {
    #[serde(with = "dynamic_inputs_serde")]
    pub inputs: [Option<InputId>; 4],
    pub values: [String; 4],
}

impl DynamicSlotsState {
    /// Input assigned to a dynamic slot.
    #[must_use]
    pub fn input(&self, slot: DynamicSlot) -> Option<InputId> {
        self.inputs[slot.index()]
    }

    /// Value stored in a dynamic slot.
    #[must_use]
    pub fn value(&self, slot: DynamicSlot) -> &str {
        &self.values[slot.index()]
    }
}

/// Sparse `"1"`..`"4"` map encoding for `[Option<InputId>; 4]`.
pub mod dynamic_inputs_serde {
    use std::collections::BTreeMap;

    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::ids::{DynamicSlot, InputId};

    const KEYS: [&str; 4] = ["1", "2", "3", "4"];

    /// Serializes populated slots as a `BTreeMap` keyed by `"1"`..`"4"`.
    pub fn serialize<S>(inputs: &[Option<InputId>; 4], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let map: BTreeMap<&'static str, InputId> = KEYS
            .iter()
            .zip(inputs)
            .filter_map(|(key, input)| input.map(|input| (*key, input)))
            .collect();
        map.serialize(serializer)
    }

    /// Deserializes a sparse `"1"`..`"4"` map, rejecting unknown keys.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<[Option<InputId>; 4], D::Error>
    where
        D: Deserializer<'de>,
    {
        let map = BTreeMap::<String, InputId>::deserialize(deserializer)?;
        let mut inputs = [None; 4];
        for (key, input) in map {
            let index = KEYS
                .iter()
                .position(|candidate| *candidate == key)
                .ok_or_else(|| {
                    D::Error::custom(format!("unknown dynamic slot key '{key}' (expected 1..4)"))
                })?;
            let slot = DynamicSlot::ALL[index];
            inputs[slot.index()] = Some(input);
        }
        Ok(inputs)
    }
}

/// Resolves ordered ISO bus tracks. An explicit empty input override selects no buses.
#[must_use]
pub fn iso_audio_buses_for_input<'a>(
    input: InputId,
    global: &'a [AudioBusId],
    per_input: &'a BTreeMap<String, Vec<AudioBusId>>,
    legacy_master: bool,
) -> &'a [AudioBusId] {
    let mut key = uuid::Uuid::encode_buffer();
    if let Some(buses) = per_input.get(input.0.as_hyphenated().encode_lower(&mut key) as &str) {
        buses
    } else if global.is_empty() && legacy_master {
        &[AudioBusId::Master]
    } else {
        global
    }
}

/// Validates bus lists and returns the input IDs referenced by canonical UUID keys.
pub fn validate_iso_audio_buses(
    global: &[AudioBusId],
    per_input: &BTreeMap<String, Vec<AudioBusId>>,
) -> Result<Vec<InputId>, CoreError> {
    let validate = |buses: &[AudioBusId], field| {
        let mut seen = [false; AudioBusId::ALL.len()];
        if buses
            .iter()
            .any(|bus| std::mem::replace(&mut seen[bus.index()], true))
        {
            return Err(CoreError::InvalidParameter {
                field,
                detail: "expected up to eight distinct audio buses".into(),
            });
        }
        Ok(())
    };
    validate(global, "audio_buses")?;
    per_input
        .iter()
        .map(|(key, buses)| {
            let id = key
                .parse::<uuid::Uuid>()
                .ok()
                .filter(|id| id.to_string() == *key)
                .ok_or_else(|| CoreError::InvalidParameter {
                    field: "per_input_audio_buses",
                    detail: "expected canonical input UUID keys".into(),
                })?;
            validate(buses, "per_input_audio_buses")?;
            Ok(InputId(id))
        })
        .collect()
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde passes the field by reference"
)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}
