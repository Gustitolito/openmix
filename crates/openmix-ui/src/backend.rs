use openmix_audio::{AudioCommand, AudioTarget};
use openmix_compositor::SharedTextureHandle;
use openmix_core::{
    AudioBusId, AudioMeterFrame, CoreCommand, InputCategory, InputId, MixId, ReplayEventId,
    StudioEvent, StudioSnapshot,
};
use openmix_video::VideoCommand;

/// Errors returned by non-blocking command dispatch from `openmix-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiDispatchError {
    QueueFull,
    Disconnected,
}

/// Real-time video/system telemetry aggregated by `openmix-app` for footer display.
/// Note: Master audio LUFS is read from `AudioMeterFrame.master_loudness`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TelemetrySnapshot {
    pub fps_actual: f32,
    pub fps_target: f32,
    pub render_ms: f32,
    pub cpu_pct: f32,
    pub gpu_pct: f32,
    pub dropped_compositor: u64,
    pub dropped_encoder: u64,
}

/// App-level notifications delivered to `openmix-ui` outside `openmix-core::StudioEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiNotice {
    GuardFailed(GuardFailure),
    ConfigHistoryConflict,
    SessionFailed(String),
    SessionClosed,
    SessionOpened(std::path::PathBuf),
    SessionReset,
    RecoveryAvailable {
        timestamp: String,
        source: String,
        fallback: bool,
    },
    RecoveryResolved {
        restored: bool,
    },
    RecoveryFailed,
    RecoveryWarning,
    PresetSaved {
        path: std::path::PathBuf,
    },
    ReplayExportFinished {
        event_id: ReplayEventId,
        path: std::path::PathBuf,
    },
    ReplayExportFailed {
        event_id: ReplayEventId,
        reason: String,
    },
    DispatchFailed(UiDispatchError),
    FileIoError(String),
}

/// Normalized keyboard event forwarded to `openmix-app` / `ShortcutEngine` (`02` section 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiKeyEvent {
    pub key: String, // e.g. "Space", "Enter", "F1", "Digit1"
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutHandled {
    Consumed,
    Unhandled,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FileDialogKind {
    OpenPreset,
    SavePresetAs,
    SelectMediaFile,
    SelectImageOrFolder,
    SelectImageFolder,
    SelectAudioFile,
    SelectCaptionCli,
    SelectCaptionModel,
    SelectTitleTemplate,
    SelectTitleImage,
    SelectDataSourceFile,
    SelectRecordDirectory,
    SelectIsoDirectory,
    SelectReplayDirectory,
    SelectReplayCameraDirectory {
        camera: u8,
    },
    RelinkMedia {
        target: Option<openmix_core::preflight::MediaTarget>,
        directory: bool,
        generation: u64,
    },
    ExportReplayClip {
        event_id: ReplayEventId,
        camera: u8,
        speed: f32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileDialogRequest {
    pub request_id: u64,
    pub kind: FileDialogKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileDialogResult {
    pub request_id: u64,
    pub kind: FileDialogKind,
    pub path: Option<std::path::PathBuf>,
}

/// Backend boundary decoupling `openmix-ui` from live threads, GPU, and OS dialogs.
pub trait UiBackend: Send + Sync + std::fmt::Debug {
    fn preflight(&self) -> crate::PreflightView {
        crate::PreflightView::default()
    }
    fn refresh_preflight(&self) {}
    fn preview_relink(&self, _generation: u64, _directory: std::path::PathBuf) {}
    fn apply_relink(&self, _selection: crate::RelinkSelection) {}
    fn relink_update(&self) -> crate::RelinkUpdate {
        crate::RelinkUpdate::default()
    }
    fn dismiss_relink(&self) {}
    /// Submit any pending compositor pass to the shared queue before egui paints.
    /// A backend that publishes already-submitted surfaces can leave this empty.
    fn prepare_frame(&self) {}
    fn discovered_browser_binary(&self) -> Option<String> {
        None
    }
    fn discovered_ptz_cameras(&self) -> Vec<openmix_video::DiscoveredPtzCamera> {
        Vec::new()
    }
    fn plugin_status(&self) -> openmix_video::PluginStatus {
        openmix_video::PluginStatus::default()
    }
    fn audio_applications(&self) -> Vec<openmix_audio::AudioApplicationInfo> {
        Vec::new()
    }
    fn refresh_audio_applications(&self) {}
    fn virtual_camera_registered(&self) -> bool {
        false
    }
    fn register_virtual_camera(&self) -> Result<(), String> {
        Err("Driver registration is unavailable".into())
    }
    fn unregister_virtual_camera(&self) -> Result<(), String> {
        Err("Driver registration is unavailable".into())
    }
    /// Runtime activity outside the core snapshot, including the live virtual camera
    /// and output starts or stops that are still awaiting backend confirmation.
    /// The desktop update worker also calls this method, so use cached state only.
    #[cfg(feature = "desktop")]
    fn update_output_busy(&self) -> bool {
        false
    }
    fn snapshot(&self) -> std::sync::Arc<StudioSnapshot>;
    /// Read an activity stamp for a single local confirmation. Never serialize it.
    fn session_guard(&self) -> GuardStamp {
        let state = self.snapshot();
        GuardStamp {
            preset: state.revision,
            outputs: state.protected_outputs(),
            ..GuardStamp::default()
        }
    }
    /// Recheck the consent stamp at the writer before any destructive action.
    fn submit_session(&self, action: SessionAction, guard: GuardStamp) -> Result<(), UiNotice>;
    fn meters(&self) -> std::sync::Arc<AudioMeterFrame>;
    /// Live voice auto-switch telemetry (levels, countdowns); never part of the snapshot.
    fn auto_switch_runtime(&self) -> std::sync::Arc<openmix_core::AutoSwitchRuntimeState> {
        std::sync::Arc::default()
    }
    fn telemetry(&self) -> TelemetrySnapshot;
    fn surface_handles(&self) -> std::sync::Arc<[SharedTextureHandle]>;
    fn poll_events(&self) -> Vec<StudioEvent>;
    fn poll_notices(&self) -> Vec<UiNotice>;
    fn dispatch_core(&self, cmd: CoreCommand) -> Result<(), UiDispatchError>;
    fn dispatch_audio(&self, cmd: AudioCommand) -> Result<(), UiDispatchError>;
    fn dispatch_video(&self, cmd: VideoCommand) -> Result<(), UiDispatchError>;
    /// Atomically applies virtual camera settings and starts the output, returning a
    /// correlation ID whose actor outcome is reported by [`Self::poll_vcam_start_outcomes`].
    fn start_virtual_camera(
        &self,
        _config: openmix_video::ExternalOutputConfig,
    ) -> Result<u64, UiDispatchError> {
        Err(UiDispatchError::Disconnected)
    }
    /// Drains actor outcomes `(request_id, Some(confirmed_config) | None)` for prior
    /// [`Self::start_virtual_camera`] requests.
    fn poll_vcam_start_outcomes(&self) -> Vec<(u64, Option<openmix_video::ExternalOutputConfig>)> {
        Vec::new()
    }
    /// Atomically merges primary and dual recording settings inside the runtime actor.
    fn update_dual_recording(
        &self,
        _recording: openmix_video::RecordingConfig,
        _dual_recording: Option<openmix_video::RecordingConfig>,
    ) -> Result<(), UiDispatchError> {
        Err(UiDispatchError::Disconnected)
    }
    /// Atomically applies non-disruptive live routing fields to an active external output.
    fn update_external_output_live_routing(
        &self,
        _video_source: Option<openmix_core::OutputRoutingSource>,
        _audio_bus: Option<AudioBusId>,
    ) -> Result<(), UiDispatchError> {
        Err(UiDispatchError::Disconnected)
    }
    /// Returns true once when the control actor rejected a disruptive live external-output edit.
    fn take_external_output_conflict(&self) -> bool {
        false
    }
    /// Returns an OMT target validation detail once when the control actor rejected an edit.
    fn take_invalid_omt_target(&self) -> Option<String> {
        None
    }
    /// Queue preset I/O on a background worker and eventually publish the resulting core event or notice.
    fn open_preset(&self, path: &std::path::Path) -> Result<(), UiNotice>;
    /// Queue save and report completion with `UiNotice::PresetSaved` after `MarkPresetSaved`.
    fn save_preset(&self, path: &std::path::Path, name: &str) -> Result<(), UiNotice>;
    fn restore_recovery(&self) -> Result<(), UiNotice>;
    fn discard_recovery(&self) -> Result<(), UiNotice>;
    /// Forwards non-text-focused key presses to `ShortcutEngine` (`02` section 6) before built-in defaults run.
    fn forward_key_event(&self, event: UiKeyEvent) -> ShortcutHandled;
    fn request_file_dialog(&self, req: FileDialogRequest);
    fn poll_file_dialog_results(&self) -> Vec<FileDialogResult>;
    /// Installs a wakeup callback for asynchronous snapshots and events.
    /// Native host confirms that the inactive viewport has left the window list.
    fn fullscreen_closed(&self, _index: usize, _revision: u64) {}
    fn connect_repaint(&self, _ctx: &egui::Context) {}
    /// Latest application-owned output configuration.
    fn output_config(&self) -> Option<openmix_video::OutputSinkConfig> {
        None
    }
    /// Initial runtime Call configuration for the studio session.
    fn initial_call_server(&self) -> Option<openmix_video::CallServerConfig> {
        None
    }
    /// Initial preset name loaded at startup (e.g. via `--preset`).
    fn initial_preset_name(&self) -> Option<String> {
        None
    }
    /// Initial preset file path loaded at startup (e.g. via `--preset`).
    fn initial_preset_path(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn output_stats(&self, _channel: u8) -> Option<openmix_video::StreamStats> {
        None
    }
    fn free_record_bytes(&self) -> Option<u64> {
        None
    }
    fn screen_sources(&self) -> std::sync::Arc<ScreenSources> {
        std::sync::Arc::default()
    }

    fn capture_device_list(&self) -> std::sync::Arc<Vec<CaptureDeviceOption>> {
        std::sync::Arc::new(self.capture_devices())
    }

    fn capture_devices(&self) -> Vec<CaptureDeviceOption> {
        Vec::new()
    }
    fn shortcut_rules(&self) -> Vec<ShortcutRule> {
        Vec::new()
    }
    fn apply_shortcut_edit(&self, _edit: ShortcutEdit) -> Result<(), UiNotice> {
        Err(UiNotice::FileIoError(
            "Shortcut editing is unavailable".into(),
        ))
    }
    /// Applies a core automation mutation and waits for the authoritative actor
    /// acknowledgement so Desktop editors keep drafts open on rejection (M8).
    fn apply_automation_command(&self, command: CoreCommand) -> Result<(), UiNotice> {
        self.dispatch_core(command)
            .map_err(UiNotice::DispatchFailed)
    }
    fn macro_runtime(&self) -> MacroRuntimeView {
        MacroRuntimeView::default()
    }
    fn run_macro(&self, _id: uuid::Uuid) -> Result<(), UiNotice> {
        Err(UiNotice::FileIoError("Macro runner is unavailable".into()))
    }
    fn stop_macro(&self, _id: uuid::Uuid) {}
    fn stop_all_macros(&self) {}
    fn midi_osc_status(&self) -> MidiOscStatusView {
        MidiOscStatusView::default()
    }
    fn rescan_midi(&self) -> MidiDeviceInventoryView {
        MidiDeviceInventoryView::default()
    }
    fn function_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// A color picked from a backend-provided preview, if sampling is supported.
    fn request_preview_color(&self, _input: InputId) {}
    fn poll_preview_colors(&self) -> Vec<(InputId, [u8; 3])> {
        Vec::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardDensity {
    Compact,
    #[default]
    Standard,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RackViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MixerFilter {
    #[default]
    All,
    ActiveOnly,
    BusesOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputSettingsTab {
    #[default]
    General,
    PositionCrop,
    Vertical,
    ColorCorrection,
    Keying,
    Layers,
    AudioDsp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputSettingsTab {
    DualCanvas,
    Multiview,
    #[default]
    Streaming,
    Recording,
    IsoRecord,
    ExternalFullscreen,
    Plugins,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveModal {
    Captions,
    Trim,
    Rundown,
    AutoSwitch,
    Preflight,
    AddInput,
    Ptz {
        input_id: Option<InputId>,
    },
    Browser {
        input_id: InputId,
    },
    TitleEditor {
        input_id: InputId,
    },
    DataSources,
    ReplayController,
    CallManager {
        input_id: InputId,
    },
    InputSettings {
        input_id: InputId,
        tab: InputSettingsTab,
    },
    DuckingLoudness,
    BusDsp {
        bus: AudioBusId,
    },
    OutputSettings(OutputSettingsTab),
    ShortcutsAndTriggers,
    ConfirmDirtyPreset,
    ConfirmInterrupt,
    ProtectedInput,
    ConfirmRemoveOnAir {
        input_id: InputId,
    },
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingPresetAction {
    NewPreset,
    OpenPreset,
    CloseApp,
    Restore,
}

/// The specific target is owned by the local confirmation until it is consumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionAction {
    New,
    Open(std::path::PathBuf),
    Close,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardFailure {
    Changed,
    Shutdown,
    Busy,
    SaveChanged,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuardStamp {
    pub preset: u64,
    pub activity: u64,
    pub outputs: openmix_core::ProtectedOutputs,
}

impl GuardStamp {
    #[must_use]
    pub fn is_protected(self) -> bool {
        !self.outputs.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToastNotice {
    Public(UiNotice),
    ExternalOutputConflict,
    InvalidCameraName,
    InvalidOmtTarget(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastMessage {
    /// Original notification, retained so visible notices can change language in place.
    pub(crate) notice: ToastNotice,
    pub severity: ToastSeverity,
    pub text: String,
    pub remaining_ms: u32,
}

/// Presentation-only UI state owned by `openmix-ui`.
/// Authoritative switcher state (including `preset_dirty` and `tbar`) lives in `StudioSnapshot`.
#[derive(Debug, Clone)]
pub struct StudioUiState {
    pub active_mix: MixId,
    pub tbar_dragging: bool,
    pub tbar_drag_start_y: f32,
    pub tbar_drag_start_raw: f32,
    pub active_category: Option<InputCategory>, // None = All
    pub search_query: String,
    pub search_focus_requested: bool,
    pub card_density: CardDensity,
    pub view_mode: RackViewMode,
    pub mixer_collapsed: bool,
    pub mixer_filter: MixerFilter,
    pub show_unused_buses: bool,
    pub show_safe_guides: bool,
    pub double_click_cuts: bool,
    pub ui_scale: f32, // 0.85..=1.50
    pub active_preset_path: Option<std::path::PathBuf>,
    pub recovery_banner_timestamp: Option<String>,
    pub open_modal: Option<ActiveModal>,
    pub modal_key_capture_active: bool,
    pub pending_preset_action: Option<PendingPresetAction>,
    pub local_clip_latched: std::collections::HashMap<AudioTarget, bool>,
    pub toasts: Vec<ToastMessage>,
}

impl Default for StudioUiState {
    fn default() -> Self {
        Self {
            active_mix: MixId::Main,
            tbar_dragging: false,
            tbar_drag_start_y: 0.0,
            tbar_drag_start_raw: 0.0,
            active_category: None,
            search_query: String::new(),
            search_focus_requested: false,
            card_density: CardDensity::default(),
            view_mode: RackViewMode::default(),
            mixer_collapsed: false,
            mixer_filter: MixerFilter::default(),
            show_unused_buses: true,
            show_safe_guides: false,
            double_click_cuts: true,
            ui_scale: 1.0,
            active_preset_path: None,
            recovery_banner_timestamp: None,
            open_modal: None,
            modal_key_capture_active: false,
            pending_preset_action: None,
            local_clip_latched: std::collections::HashMap::new(),
            toasts: Vec::new(),
        }
    }
}

/// A device reported by the application after an asynchronous enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureDeviceOption {
    pub id: String,
    pub label: String,
    pub audio: bool,
    pub formats: Vec<openmix_video::CaptureFormatDescriptor>,
}

#[derive(Debug, Default)]
pub struct ScreenSources {
    pub displays: Vec<openmix_video::DisplayCaptureDescriptor>,
    pub windows: Vec<openmix_video::WindowCaptureDescriptor>,
}

/// Application-owned event binding exposed through the UI boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivatorEvent {
    OnTransitionIn,
    OnTransitionOut,
    OnCompletion,
    OnOverlayIn,
    OnOverlayOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleTrigger {
    Keyboard(UiKeyEvent),
    Activator(ActivatorEvent),
}

/// Preserves the host function names and values without depending on openmix-api.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRule {
    pub id: Option<uuid::Uuid>,
    pub enabled: bool,
    pub trigger: RuleTrigger,
    pub function: String,
    pub input: Option<InputId>,
    pub value: String,
    pub duration_ms: u32,
    pub delay_ms: u32,
    pub mix: MixId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutEdit {
    Upsert(ShortcutRule),
    Remove(uuid::Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacroRuntimeView {
    pub running_macro_ids: Vec<uuid::Uuid>,
    pub active_run_count: usize,
    pub total_runs: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MidiDeviceInventoryView {
    pub available: bool,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiInboundView {
    pub seq: u64,
    pub device: String,
    pub channel: u8,
    pub kind: openmix_core::PersistedMidiMessageKind,
    pub number: u8,
    pub value: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OscInboundView {
    pub seq: u64,
    pub source: String,
    pub address: String,
    pub value_display: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MidiOscStatusView {
    pub midi_devices: MidiDeviceInventoryView,
    pub osc_bound_addr: Option<String>,
    pub last_midi: Option<MidiInboundView>,
    pub last_osc: Option<OscInboundView>,
    pub desired_revision: u64,
    pub applied_revision: Option<u64>,
    pub osc_error: Option<String>,
    pub midi_error: Option<String>,
}
