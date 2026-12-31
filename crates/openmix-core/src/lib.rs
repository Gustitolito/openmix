//! Deterministic, single-writer control-plane state engine for `OpenMix`.
//!
//! `openmix-core` owns the authoritative production state (input rack, switcher
//! buses, transitions, overlays, audio control plane, outputs, presets), mutated
//! exclusively through [`CoreCommand`] values applied to a [`StudioEngine`] and
//! published to lock-free readers as immutable [`StudioSnapshot`]s via
//! [`StudioStore`]. Time only advances through explicit `tick(dt)` calls.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod browser;
pub mod ptz;
pub use browser::*;
pub use ptz::*;
pub mod audio;
pub mod audio_dsp;
pub use audio_dsp::*;
pub mod auto_switch;
pub mod automation;
pub mod call;
pub mod command;
pub mod data;
pub mod engine;
pub mod error;
pub mod event;
pub mod ids;
pub mod input;
pub mod outputs;
pub mod overlay;
pub mod preflight;
pub mod preset;
pub mod replay;
pub mod rundown;
pub use ids::ReplayEventId;
pub use preset::ReplayPreset;
pub use replay::*;
pub mod snapshot;
pub mod store;
pub mod switcher;
pub mod title;
pub mod trim;
pub mod visual;

mod graph;
mod guard;
pub use guard::ProtectedOutputs;
mod num;
mod validate;

pub use crate::audio::{
    AudioBusId, AudioBusRouting, AudioBusState, AudioChannelMode, AudioControlState,
    AudioDspConfig, AudioMeterFrame, ChannelMatrixEntry, HeadphonesState, InputAudioState,
    LoudnessReading, SoloMode, StereoMeterReading, amplitude_to_fader, balance_gains, db_to_linear,
    effective_channel_volumes, fader_to_amplitude,
};
pub use crate::auto_switch::{
    AutoSwitchConfig, AutoSwitchMeterSample, AutoSwitchReason, AutoSwitchRuntimeState,
    AutoSwitchSpeakerRule, AutoSwitchSpeakerTelemetry, AutoSwitchState, AutoSwitchStatus,
    MAX_AUTO_SWITCH_SPEAKERS, ManualOverrideMode,
};
pub use crate::automation::*;
pub use crate::call::{
    CallConnectionState, CallReturnAudio, CallRuntimeStatus, CallSourceConfig, CallVideoPreset,
};
pub use crate::command::CoreCommand;
pub use crate::data::{
    DataBindingTargetKind, DataFieldBinding, DataSourceHealth, DataSourceId, DataSourceKind,
    DataSourcePreset, DataSourceRecord, DynamicFieldUpdate,
};
pub use crate::title::{
    TitleAnimationConfig, TitleAnimationKind, TitleConfig, TitleEasing, TitlePlaybackPhase,
    TitleTypographyConfig,
};
/// The single writer uses the same layout as published snapshots.
pub type StudioState = StudioSnapshot;
pub use crate::engine::StudioEngine;
pub use crate::error::CoreError;
pub use crate::event::{
    AudioControlDelta, AudioFullSyncPayload, CommandOutcome, OutputEventKind, StudioEvent,
    StudioEventKind,
};
pub use crate::ids::{
    DynamicSlot, EngineConfig, FrameRate, InputId, InputTarget, LayerSlot, MixId, OverlayChannel,
    ProductionSettings, SlotNumber, StingerSlot, TransitionSlotIndex,
};
pub use crate::input::{
    AppAudioTarget, InputCategory, InputDynamicFields, InputKind, InputRecord, InputSourceConfig,
    InputState, PlaybackState, PlaylistEntry, ScreenCaptureTarget, SourceHealth, StreamProtocol,
    TestPatternKind,
};
pub mod captions;
pub use captions::*;
pub mod dual_canvas;
pub use dual_canvas::{DualCanvasConfig, VerticalFraming, VerticalSafeAreaPreset};
pub mod multiview;
pub use crate::engine::MAX_UNDO_DEPTH;
pub use crate::outputs::{
    DynamicSlotsState, ExternalOutputState, FullscreenState, IsoRecorderState, OutputRoutingSource,
    OutputsState, PlaylistSessionState, RecordingState, StreamChannelState, StreamStatus,
    StreamingState, dynamic_inputs_serde, iso_audio_buses_for_input, validate_iso_audio_buses,
};
pub use crate::overlay::{OverlayChannelState, OverlayLayout, OverlayState};
pub use crate::preset::{
    InputAudioPreset, InputPreset, LoadedPreset, MIN_SUPPORTED_PRESET_SCHEMA_VERSION, MixBusPreset,
    OutputsConfigPreset, OverlayPreset, PRESET_FORMAT_ID, PRESET_SCHEMA_VERSION, PlaybackPreset,
    PresetFormat, PresetMetadata, PresetMigrationReport, StreamChannelPreset, StudioPreset,
    SwitcherPreset, deserialize_preset, serialize_preset,
};
pub use crate::rundown::{
    CueAdvanceMode, CueHealthIssue, MAX_CUE_DURATION_MS, MAX_RUNDOWN_CUES, MAX_RUNDOWN_NAME_CHARS,
    MAX_RUNDOWN_NOTES_CHARS, MAX_RUNDOWN_TITLE_CHARS, PairedOverlayAction, RundownCue,
    RundownCueAction, RundownDataRowOperation, RundownDefinition, RundownFault, RundownFaultKind,
    RundownMediaOperation, RundownOverlayOperation, RundownPreset, RundownState, RundownStatus,
    RundownTransitionOverride, cue_media_playable_duration_ms,
};
pub use crate::snapshot::{ConfigHistorySummary, StudioSnapshot};
pub use crate::store::StudioStore;
pub use crate::switcher::{
    ActiveTransition, DEFAULT_TRANSITION_DURATION_MS, FadeToBlackState, MixBusState, OverlayMask,
    StingerConfig, TBarState, TallyState, TransitionBankState, TransitionDirection,
    TransitionDriver, TransitionKind, TransitionSlotConfig,
};
pub use crate::trim::{CueId, CuePoint, SkipSegment, TrimPosition, TrimView};
pub use crate::visual::{
    AspectFitMode, BorderConfig, ChromaKeyConfig, ColorCorrectionConfig, CropRect, LayerConfig,
    LayerStack, LumaKeyConfig, Transform2D3D, layer_slots_serde,
};
pub use multiview::{MultiviewCellSource, MultiviewConfig, MultiviewLayout};
