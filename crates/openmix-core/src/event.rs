//! Studio event broadcast stream, audio control deltas, and command outcomes.

use serde::{Deserialize, Serialize};

use crate::audio::{AudioBusId, AudioBusRouting, AudioBusState, HeadphonesState, InputAudioState};
use crate::ids::{DynamicSlot, InputId, MixId, OverlayChannel, SlotNumber, StingerSlot};
use crate::input::{InputState, SourceHealth};
use crate::outputs::StreamStatus;
use crate::overlay::OverlayState;
use crate::switcher::TransitionKind;

/// A single state-change notification stamped with the revision that produced it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudioEvent {
    pub revision: u64,
    pub timestamp_us: u64,
    pub kind: StudioEventKind,
}

/// Every kind of studio state-change notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StudioEventKind {
    CaptionsUpdated,
    CaptionCuePublished {
        cue_id: u64,
        is_final: bool,
    },
    ConfigHistoryApplied {
        action: String,
        undo: bool,
    },
    ExternalOutputConfigured {
        source: crate::OutputRoutingSource,
        virtual_camera_name: String,
    },
    WebBrowserConfigUpdated {
        id: InputId,
    },
    PtzConfigUpdated {
        id: InputId,
        enabled: bool,
    },
    PtzPresetUpdated {
        id: InputId,
        slot: u8,
    },
    PtzPresetRemoved {
        id: InputId,
        slot: u8,
    },
    ReplayStateChanged,
    ReplayUpdated,
    ReplayEventMarked {
        event_id: crate::ReplayEventId,
        bank: u8,
    },
    ProductionSettingsChanged,
    MultiviewConfigUpdated,
    DualCanvasUpdated,
    AutoSwitchUpdated,
    AutoSwitchSwitched {
        mix: MixId,
        target_input: InputId,
        reason: crate::AutoSwitchReason,
    },
    AutomationUpdated,
    DualRecordingUpdated,
    IsoAudioBusesUpdated,
    InputAdded {
        id: InputId,
        slot: SlotNumber,
    },
    InputRemoved {
        id: InputId,
        former_slot: SlotNumber,
    },
    InputReordered {
        id: InputId,
        from_slot: SlotNumber,
        to_slot: SlotNumber,
    },
    InputUpdated {
        id: InputId,
    },
    InputPlaybackStateChanged {
        id: InputId,
        state: InputState,
        position_ms: u64,
    },
    PlaylistEntryCompleted {
        id: InputId,
        index: usize,
    },
    InputPlaybackCompleted {
        id: InputId,
    },
    SourceHealthChanged {
        id: InputId,
        health: SourceHealth,
    },
    TallyChanged {
        mix: MixId,
        program: Option<InputId>,
        preview: Option<InputId>,
        tally_string: String,
    },
    TransitionStarted {
        mix: MixId,
        kind: TransitionKind,
        from: Option<InputId>,
        to: Option<InputId>,
        duration_ms: u32,
    },
    TransitionProgress {
        mix: MixId,
        progress: f32,
    },
    TransitionCompleted {
        mix: MixId,
        kind: TransitionKind,
        new_program: Option<InputId>,
    },
    TransitionCancelled {
        mix: MixId,
    },
    StingerCutPointReached {
        mix: MixId,
        slot: StingerSlot,
    },
    FadeToBlackChanged {
        active: bool,
        progress: f32,
        transitioning: bool,
    },
    OverlayStateChanged {
        channel: OverlayChannel,
        state: OverlayState,
        input: Option<InputId>,
        progress: f32,
    },
    InputAudioChanged {
        id: InputId,
        muted: bool,
        effective_on_air: bool,
        volume: f32,
        buses: AudioBusRouting,
    },
    AudioBusChanged {
        bus: AudioBusId,
        muted: bool,
        solo: bool,
        volume: f32,
    },
    HeadphonesChanged,
    AudioDuckingUpdated,
    LoudnessTargetUpdated,
    OutputStateChanged {
        output: OutputEventKind,
    },
    DynamicSlotChanged {
        dynamic_slot: DynamicSlot,
    },
    RundownUpdated,
    RundownStateChanged {
        status: crate::RundownStatus,
        active_cue_id: Option<crate::CueId>,
        next_cue_id: Option<crate::CueId>,
        auto_advance_enabled: bool,
    },
    RundownCueExecuted {
        cue_id: crate::CueId,
        auto_advanced: bool,
    },
    RundownFaultRaised {
        cue_id: Option<crate::CueId>,
        fault: crate::RundownFaultKind,
    },
    PresetDirtyChanged {
        dirty: bool,
    },
    PresetLoaded {
        name: String,
    },
    StudioReset,
}

/// Output subsystem that changed state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputEventKind {
    Recording { active: bool, paused: bool },
    Streaming { channel: u8, status: StreamStatus },
    External { active: bool },
    IsoRecorder { active: bool },
    Fullscreen { output_index: u8, active: bool },
    Playlist { active: bool },
}

/// Complete audio control-plane state for (re)initializing `openmix-audio`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFullSyncPayload {
    pub sample_rate_hz: u32,
    pub buses: [AudioBusState; 8],
    pub headphones: HeadphonesState,
    pub ducking: crate::AutoDuckConfig,
    pub inputs: Vec<(InputId, InputAudioState)>,
    pub ftb_gain: f32,
}

/// Control-plane -> real-time audio engine parameter update.
#[derive(Debug, Clone, PartialEq)]
pub enum AudioControlDelta {
    FullSync(Box<AudioFullSyncPayload>),
    InputAdded {
        id: InputId,
        state: InputAudioState,
    },
    InputRemoved {
        id: InputId,
    },
    InputUpdated {
        id: InputId,
        state: InputAudioState,
    },
    BusUpdated {
        state: AudioBusState,
    },
    DuckingUpdated {
        config: crate::AutoDuckConfig,
    },
    HeadphonesUpdated {
        state: HeadphonesState,
    },
    TransitionAudioCrossfade {
        from: Option<InputId>,
        to: Option<InputId>,
        progress: f32,
    },
    FadeToBlackGain {
        gain: f32,
    },
}

/// Result of a successful `StudioEngine::apply` / `tick`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    /// Engine revision after the command (unchanged for no-ops).
    pub revision: u64,
    pub events: Vec<StudioEvent>,
    pub audio_deltas: Vec<AudioControlDelta>,
}

impl CommandOutcome {
    /// True when the command changed no state (no revision bump, no events).
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.events.is_empty() && self.audio_deltas.is_empty()
    }
}
