//! The `CoreCommand` enum: every studio state mutation.

use crate::{
    DataBindingTargetKind, DataFieldBinding, DataSourceHealth, DataSourceId, DataSourcePreset,
    DynamicFieldUpdate, ReplayChannel, ReplayConfig, ReplayEventId, ReplayRuntimeStatus,
    TitleConfig, TitlePlaybackPhase,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::audio::{
    AudioBusId, AudioBusRouting, AudioChannelMode, AudioDspConfig, HeadphonesState,
};
use crate::call::{CallReturnAudio, CallRuntimeStatus, CallVideoPreset};
use crate::ids::{
    DynamicSlot, InputId, LayerSlot, MixId, OverlayChannel, ProductionSettings, SlotNumber,
    StingerSlot, TransitionSlotIndex,
};
use crate::input::{InputCategory, InputSourceConfig, InputState, SourceHealth};
use crate::outputs::{OutputRoutingSource, StreamStatus};
use crate::overlay::OverlayLayout;
use crate::preset::StudioPreset;
use crate::switcher::{StingerConfig, TransitionKind, TransitionSlotConfig};
use crate::visual::{
    AspectFitMode, ChromaKeyConfig, ColorCorrectionConfig, CropRect, LayerConfig, LumaKeyConfig,
    Transform2D3D,
};

/// All studio state mutations pass through `CoreCommand`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CoreCommand {
    SetCaptionConfig {
        config: crate::CaptionConfig,
    },
    SetCaptionsEnabled {
        enabled: bool,
    },
    PushCaptionText {
        text: String,
        is_final: bool,
        speaker: Option<String>,
    },
    ClearCaptions,
    ReportCaptionRuntimeStatus {
        stt_status: Option<crate::CaptionSttStatus>,
        cea608_packets_emitted: Option<u64>,
    },
    SetExternalOutputSource {
        source: crate::OutputRoutingSource,
    },
    SetVirtualCameraName {
        name: String,
    },
    ReportExternalOutputStatus {
        backend: String,
        frames_sent: u64,
        last_error: Option<String>,
    },
    /// Atomically deactivates an external output that failed to open and records `error`,
    /// ignoring stale reports whose `start_revision` does not match the live session.
    ReportExternalOutputFailed {
        error: String,
        #[serde(default)]
        start_revision: Option<u64>,
    },
    UpdateWebBrowserConfig {
        id: InputId,
        config: crate::WebBrowserConfig,
    },
    SetInputPtzConfig {
        id: InputId,
        config: Option<crate::PtzConfig>,
    },
    PtzSavePreset {
        id: InputId,
        slot: u8,
        name: Option<String>,
        remote_token: Option<String>,
        pan: Option<f32>,
        tilt: Option<f32>,
        zoom: Option<f32>,
        recall_speed: Option<f32>,
    },
    PtzRemovePreset {
        id: InputId,
        slot: u8,
    },
    ReportPtzStatus {
        id: InputId,
        status: crate::PtzRuntimeStatus,
    },
    SetReplayConfig {
        config: ReplayConfig,
    },
    SetReplayRecording {
        active: bool,
    },
    SelectReplayChannel {
        channel: ReplayChannel,
    },
    SelectReplayBank {
        bank: u8,
    },
    ReplayMarkIn {
        at_ms: Option<u64>,
    },
    ReplayMarkOut {
        at_ms: Option<u64>,
        name: Option<String>,
        bank: Option<u8>,
        camera: Option<u8>,
        speed: Option<f32>,
    },
    ReplayMarkCancel,
    ReplayMarkLastSeconds {
        seconds: u32,
        name: Option<String>,
        bank: Option<u8>,
        camera: Option<u8>,
        speed: Option<f32>,
    },
    UpdateReplayEvent {
        id: ReplayEventId,
        name: Option<String>,
        bank: Option<u8>,
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
        default_camera: Option<u8>,
        speed: Option<f32>,
        favorite: Option<bool>,
    },
    RemoveReplayEvent {
        id: ReplayEventId,
    },
    ClearReplayBank {
        bank: u8,
    },
    ReorderReplayEvent {
        id: ReplayEventId,
        target_index_in_bank: usize,
    },
    ReplayChannelPlay {
        channel: ReplayChannel,
    },
    ReplayChannelPause {
        channel: ReplayChannel,
    },
    ReplayChannelTogglePlayPause {
        channel: ReplayChannel,
    },
    ReplayChannelStop {
        channel: ReplayChannel,
        return_to_live: bool,
    },
    ReplayChannelSetSpeed {
        channel: ReplayChannel,
        speed: f32,
    },
    ReplayChannelSelectCamera {
        channel: ReplayChannel,
        camera: u8,
    },
    ReplayChannelSeek {
        channel: ReplayChannel,
        position_ms: u64,
    },
    ReplayChannelJumpRelative {
        channel: ReplayChannel,
        delta_ms: i64,
    },
    ReplayChannelStepFrames {
        channel: ReplayChannel,
        delta_frames: i32,
    },
    ReplayChannelGoLive {
        channel: ReplayChannel,
    },
    ReplaySetQuadView {
        channel: ReplayChannel,
        enabled: bool,
    },
    ReplayChannelSetLoop {
        channel: ReplayChannel,
        enabled: bool,
    },
    ReplayPlayEvent {
        channel: ReplayChannel,
        event_id: ReplayEventId,
        camera: Option<u8>,
        speed: Option<f32>,
        to_air: bool,
    },
    ReplayPlayLastEvent {
        channel: ReplayChannel,
        camera: Option<u8>,
        speed: Option<f32>,
        to_air: bool,
    },
    ReplayPlayBank {
        channel: ReplayChannel,
        bank: u8,
        to_air: bool,
    },
    ReplayTransitionToAir {
        channel: ReplayChannel,
    },
    ReplayReturnToLive {
        channel: ReplayChannel,
    },
    ReportReplayRuntime {
        status: ReplayRuntimeStatus,
        channel_positions_ms: [u64; 2],
        channel_completed: [bool; 2],
    },

    // --- Clock ---
    Tick {
        dt_us: u64,
    },

    // --- Production Settings ---
    SetProductionSettings(ProductionSettings),

    // --- Input Rack Management ---
    /// Adds an input to the rack.
    ///
    /// **Replay determinism (AC-CORE-10):** `id: None` draws a random UUID v4,
    /// so a command log is only replayable bit-for-bit when every `AddInput`
    /// carries an explicit `id` (record the resolved id, e.g. from the emitted
    /// `StudioEventKind::InputAdded`, before persisting the log).
    AddInput {
        /// `None` => generate UUID v4 (non-deterministic; see above).
        id: Option<InputId>,
        title: String,
        short_title: Option<String>,
        category: InputCategory,
        source: InputSourceConfig,
        /// `None` => append at N+1.
        insert_at: Option<SlotNumber>,
        /// Default `true`.
        auto_assign_bus: bool,
    },
    /// Appends a copy of `source` to the rack.
    ///
    /// **Replay determinism (AC-CORE-10):** as with `AddInput`, `new_id: None`
    /// draws a random UUID v4; deterministic replay requires an explicit
    /// `new_id` (or a resolved command log with `new_id` populated).
    DuplicateInput {
        source: InputId,
        /// `None` => generate UUID v4 (non-deterministic; see above).
        new_id: Option<InputId>,
        title: Option<String>,
    },
    RemoveInput {
        id: InputId,
    },
    ReorderInput {
        id: InputId,
        new_slot: SlotNumber,
    },
    RenameInput {
        id: InputId,
        title: String,
        short_title: Option<String>,
    },
    SetInputCategory {
        id: InputId,
        category: InputCategory,
    },

    // --- Titles and data feeds ---
    SetInputFieldVisibility {
        id: InputId,
        field_name: String,
        visible: bool,
    },
    SetTitleConfig {
        id: InputId,
        config: TitleConfig,
    },
    TriggerTitleAnimation {
        id: InputId,
        phase: TitlePlaybackPhase,
    },
    SetTitleRenderPaused {
        id: InputId,
        paused: bool,
    },
    UpsertDataSource {
        source: DataSourcePreset,
    },
    RemoveDataSource {
        id: DataSourceId,
    },
    SetDataSourceRow {
        id: DataSourceId,
        row: usize,
    },
    StepDataSourceRow {
        id: DataSourceId,
        delta: isize,
    },
    RequestDataSourceRefresh {
        id: DataSourceId,
    },
    ReportDataSourceStatus {
        id: DataSourceId,
        health: DataSourceHealth,
        row_count: usize,
        last_updated_ms: Option<u64>,
        preview_fields: BTreeMap<String, String>,
    },
    UpsertDataBinding {
        binding: DataFieldBinding,
    },
    RemoveDataBinding {
        input_id: InputId,
        field_name: String,
        target_kind: DataBindingTargetKind,
    },
    ApplyDynamicFieldBatch {
        updates: Vec<DynamicFieldUpdate>,
    },

    // --- Call Configuration & Telemetry ---
    SetCallReturnVideo {
        id: InputId,
        source: OutputRoutingSource,
    },
    SetCallReturnAudio {
        id: InputId,
        audio: CallReturnAudio,
    },
    SetCallVideoPreset {
        id: InputId,
        preset: CallVideoPreset,
    },
    SetCallRelayOnly {
        id: InputId,
        relay_only: bool,
    },
    ReportCallStatus {
        id: InputId,
        status: CallRuntimeStatus,
    },

    // --- Input Playback & Source Telemetry ---
    PlayInput {
        id: InputId,
    },
    PauseInput {
        id: InputId,
    },
    PlayPauseInput {
        id: InputId,
    },
    RestartInput {
        id: InputId,
    },
    SeekInput {
        id: InputId,
        position_ms: u64,
    },
    SetInputLoop {
        id: InputId,
        enabled: bool,
    },
    SetInputPlaybackRate {
        id: InputId,
        rate: f32,
    },
    SetInputTrim {
        input: InputId,
        entry: Option<usize>,
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
        #[serde(default)]
        skip_segments: Vec<crate::SkipSegment>,
        #[serde(default)]
        cues: Vec<crate::CuePoint>,
    },
    JumpToCue {
        input: InputId,
        cue: crate::CueId,
    },
    NextCue {
        input: InputId,
    },
    PreviousCue {
        input: InputId,
    },
    SetInputMarkPoints {
        id: InputId,
        mark_in_ms: Option<u64>,
        mark_out_ms: Option<u64>,
    },
    SetInputAutoPlayback {
        id: InputId,
        auto_play: bool,
        auto_restart: bool,
        auto_pause_out: bool,
    },
    /// Ephemeral feedback reported by `openmix-video` / `openmix-audio` threads.
    ReportPlaylistPlayback {
        id: InputId,
        index: usize,
        state: InputState,
        position_ms: u64,
        duration_ms: u64,
    },
    ReportInputPlayback {
        id: InputId,
        state: InputState,
        position_ms: u64,
        duration_ms: u64,
    },
    ReportSourceHealth {
        id: InputId,
        health: SourceHealth,
    },
    ReportInputAudioCapability {
        id: InputId,
        has_audio: bool,
    },
    /// Select a specific 0-based entry inside an `InputKind::Playlist` input.
    SelectPlaylistItem {
        id: InputId,
        index: usize,
    },

    // --- Visual Pipeline, Layers & Dynamic Title Fields ---
    SetInputTransform {
        id: InputId,
        transform: Transform2D3D,
    },
    ResetInputTransform {
        id: InputId,
    },
    SetInputCrop {
        id: InputId,
        crop: CropRect,
    },
    SetInputFitMode {
        id: InputId,
        fit_mode: AspectFitMode,
    },
    SetInputChromaKey {
        id: InputId,
        config: ChromaKeyConfig,
    },
    SetInputLumaKey {
        id: InputId,
        config: LumaKeyConfig,
    },
    SetInputColorCorrection {
        id: InputId,
        config: ColorCorrectionConfig,
    },
    ResetInputColorCorrection {
        id: InputId,
    },
    SetLayer {
        parent: InputId,
        layer_slot: LayerSlot,
        layer: Option<LayerConfig>,
    },
    SetLayerVisibility {
        parent: InputId,
        layer_slot: LayerSlot,
        visible: bool,
    },
    SetLayerTransform {
        parent: InputId,
        layer_slot: LayerSlot,
        transform: Transform2D3D,
    },
    SetLayerCrop {
        parent: InputId,
        layer_slot: LayerSlot,
        crop: CropRect,
    },
    SetInputTextField {
        id: InputId,
        field_name: String,
        value: String,
    },
    SetInputImageField {
        id: InputId,
        field_name: String,
        path: String,
    },
    SetInputColorField {
        id: InputId,
        field_name: String,
        rgba: [u8; 4],
    },

    // --- Switcher Buses & Transitions ---
    SetPreview {
        mix: MixId,
        input: InputId,
    },
    Cut {
        mix: MixId,
    },
    CutDirect {
        mix: MixId,
        input: InputId,
    },
    StartTransition {
        mix: MixId,
        kind: TransitionKind,
        duration_ms: Option<u32>,
        target_input: Option<InputId>,
    },
    TriggerTransitionSlot {
        mix: MixId,
        transition_slot: TransitionSlotIndex,
        target_input: Option<InputId>,
    },
    QuickPlay {
        mix: MixId,
        input: InputId,
    },
    SetTBar {
        mix: MixId,
        position: f32,
    },
    ReverseTransition {
        mix: MixId,
    },
    CancelTransition {
        mix: MixId,
    },
    ConfigureTransitionSlot {
        config: TransitionSlotConfig,
    },
    ConfigureStinger {
        config: StingerConfig,
    },
    SetTBarEffect {
        kind: TransitionKind,
    },
    ToggleFadeToBlack,
    SetFadeToBlack {
        active: bool,
        duration_ms: Option<u32>,
    },

    // --- Overlay Channels 1..8 ---
    OverlayIn {
        channel: OverlayChannel,
        input: InputId,
    },
    OverlayOut {
        channel: OverlayChannel,
    },
    OverlayToggle {
        channel: OverlayChannel,
        input: InputId,
    },
    OverlayPreview {
        channel: OverlayChannel,
        input: InputId,
    },
    OverlayOff {
        channel: OverlayChannel,
    },
    OverlayAllOff {
        immediate: bool,
    },
    OverlayLast {
        channel: OverlayChannel,
    },
    OverlayZoom {
        channel: OverlayChannel,
    },
    ConfigureOverlay {
        channel: OverlayChannel,
        effect: TransitionKind,
        duration_ms: u32,
        is_stinger: bool,
        stinger_slot: Option<StingerSlot>,
        layout: OverlayLayout,
        auto_off_ms: Option<u32>,
    },

    // --- Audio Control Plane ---
    SetInputVolume {
        id: InputId,
        volume: f32,
    },
    SetInputGainDb {
        id: InputId,
        gain_db: f32,
    },
    SetInputBalance {
        id: InputId,
        balance: f32,
    },
    SetInputMute {
        id: InputId,
        muted: bool,
    },
    ToggleInputMute {
        id: InputId,
    },
    SetInputSolo {
        id: InputId,
        solo: bool,
    },
    SetInputSoloPfl {
        id: InputId,
        pfl: bool,
    },
    SetInputAutoMix {
        id: InputId,
        enabled: bool,
    },
    SetInputAudioBuses {
        id: InputId,
        buses: AudioBusRouting,
    },
    ToggleInputAudioBus {
        id: InputId,
        bus: AudioBusId,
    },
    SetInputAudioDelay {
        id: InputId,
        delay_ms: u16,
    },
    SetInputAudioChannelMode {
        id: InputId,
        mode: AudioChannelMode,
    },
    SetInputAudioDsp {
        id: InputId,
        dsp: AudioDspConfig,
    },
    SetBusVolume {
        bus: AudioBusId,
        volume: f32,
    },
    SetBusGainDb {
        bus: AudioBusId,
        gain_db: f32,
    },
    SetBusMute {
        bus: AudioBusId,
        muted: bool,
    },
    ToggleBusMute {
        bus: AudioBusId,
    },
    SetBusSolo {
        bus: AudioBusId,
        solo: bool,
    },
    SetBusSendToMaster {
        bus: AudioBusId,
        enabled: bool,
    },
    SetBusDsp {
        bus: AudioBusId,
        dsp: AudioDspConfig,
    },
    SetAudioDuckingConfig {
        config: crate::AutoDuckConfig,
    },
    SetAudioDuckingEnabled {
        enabled: bool,
    },
    SetLoudnessTarget {
        target: crate::LoudnessTargetConfig,
    },
    ApplyInputAudioDspPreset {
        id: InputId,
        preset: crate::AudioDspPresetKind,
    },
    ApplyBusAudioDspPreset {
        bus: AudioBusId,
        preset: crate::AudioDspPresetKind,
    },
    SetHeadphones {
        headphones: HeadphonesState,
    },

    // --- Outputs, Recording, Streaming, ISO Recorder, Fullscreen, Playlist ---
    SetRecording {
        active: bool,
    },
    SetRecordingPaused {
        paused: bool,
    },
    /// `channel: None` => all 3 channels (1..=3).
    SetStreaming {
        channel: Option<u8>,
        active: bool,
    },
    /// Worker feedback scoped to the start which created its transport.
    #[serde(skip)]
    ReportStreamStatusAt {
        channel: u8,
        start_revision: u64,
        status: StreamStatus,
    },
    ReportStreamStatus {
        channel: u8,
        status: StreamStatus,
    },
    SetExternalOutput {
        active: bool,
    },
    SetIsoRecorder {
        active: bool,
    },
    SetDualRecordingEnabled {
        enabled: bool,
    },
    SetDualCanvasConfig {
        config: crate::DualCanvasConfig,
    },
    SetDualCanvasEnabled {
        enabled: bool,
    },
    SetDualCanvasProgram {
        input: Option<InputId>,
    },
    SetDualCanvasInputFraming {
        input: InputId,
        framing: crate::VerticalFraming,
    },
    ClearDualCanvasInputFraming {
        input: InputId,
    },
    SetDualCanvasSafeArea {
        safe_area: crate::VerticalSafeAreaPreset,
    },
    SetMultiviewConfig {
        config: crate::MultiviewConfig,
    },
    SetMultiviewLayout {
        layout: crate::MultiviewLayout,
    },
    SetMultiviewCellOverride {
        cell: u8,
        source: crate::MultiviewCellSource,
    },
    SetIsoAudioBuses {
        #[serde(default)]
        audio_buses: Vec<AudioBusId>,
        #[serde(default)]
        per_input_audio_buses: BTreeMap<String, Vec<AudioBusId>>,
    },
    SetIsoRecorderInputs {
        inputs: Vec<InputId>,
    },
    /// `output_index`: 1 or 2.
    SetFullscreen {
        output_index: u8,
        active: bool,
    },
    SetFullscreenSource {
        output_index: u8,
        source: OutputRoutingSource,
    },
    SetFullscreenMonitor {
        output_index: u8,
        monitor_index: Option<usize>,
    },
    SetPlaylistActive {
        active: bool,
        playlist_name: Option<String>,
    },
    /// Set 0-based active item index on the studio-level session playlist (`OutputsState::playlist`).
    SetSessionPlaylistIndex {
        index: usize,
    },

    // --- Dynamic Slots ---
    SetDynamicInput {
        dynamic_slot: DynamicSlot,
        input: Option<InputId>,
    },
    SetDynamicValue {
        dynamic_slot: DynamicSlot,
        value: String,
    },

    // --- Live Show Rundown ---
    RundownGo,
    RundownSetHold {
        held: bool,
    },
    RundownToggleHold,
    RundownSkip {
        cue_id: Option<crate::CueId>,
    },
    RundownSetCueSkipped {
        cue_id: crate::CueId,
        skipped: bool,
    },
    RundownSelectNext {
        cue_id: crate::CueId,
    },
    RundownJumpAndGo {
        cue_id: crate::CueId,
    },
    RundownStop,
    RundownSetAutoAdvance {
        enabled: bool,
    },
    RundownToggleAutoAdvance,
    RundownSetAutoPreviewNext {
        enabled: bool,
    },
    RundownSetName {
        name: String,
    },
    RundownAddCue {
        cue: crate::RundownCue,
        insert_at: Option<usize>,
    },
    RundownUpdateCue {
        cue: crate::RundownCue,
    },
    RundownRemoveCue {
        cue_id: crate::CueId,
    },
    RundownReorderCue {
        cue_id: crate::CueId,
        new_index: usize,
    },
    RundownReplace {
        definition: crate::RundownDefinition,
    },

    // --- Voice-Activity Auto-Switching ---
    SetAutoSwitchConfig {
        config: crate::AutoSwitchConfig,
    },
    SetAutoSwitchEnabled {
        enabled: bool,
    },
    /// Cancels a manual-override hold immediately (ephemeral, not undoable).
    ClearAutoSwitchOverride,

    // --- Automation (Macros, Shortcuts, Activators, MIDI/OSC) ---
    UpsertMacro {
        macro_def: crate::MacroDefinition,
    },
    RemoveMacro {
        id: uuid::Uuid,
    },
    UpsertAutomationShortcut {
        rule: crate::PersistedShortcutRule,
    },
    RemoveAutomationShortcut {
        id: uuid::Uuid,
    },
    UpsertAutomationActivator {
        rule: crate::PersistedActivatorRule,
    },
    RemoveAutomationActivator {
        id: uuid::Uuid,
    },
    SetMidiOscSettings {
        settings: crate::MidiOscSettings,
    },
    ReplaceAutomationConfig {
        config: crate::AutomationConfig,
    },

    // --- Presets & Session Lifecycle ---
    LoadPreset {
        preset: Box<StudioPreset>,
    },
    MarkPresetSaved,
    /// Local writer acknowledgement for an asynchronous save of this snapshot.
    /// This is not part of the serialized command protocol.
    #[serde(skip)]
    MarkPresetSavedAt {
        revision: u64,
    },
    ResetStudio,
    Undo,
    Redo,
}
