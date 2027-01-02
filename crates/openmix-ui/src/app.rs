use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egui::{Context, Key, Rect, Ui, ViewportCommand, pos2, vec2};
use openmix_audio::{AudioCommand, AudioTarget};
use openmix_core::{
    AudioBusId, AudioMeterFrame, CoreCommand, InputCategory, InputId, InputSourceConfig,
    InputState, MixId, OverlayChannel, OverlayState, SlotNumber, StudioEventKind, StudioSnapshot,
    TransitionSlotIndex,
};
use openmix_i18n::{Locale, Message};
use openmix_video::{CallServerConfig, OutputSinkConfig, VideoCommand};

use crate::backend::{
    ActiveModal, FileDialogKind, FileDialogRequest, FileDialogResult, InputSettingsTab,
    OutputSettingsTab, PendingPresetAction, ShortcutHandled, StudioUiState, TelemetrySnapshot,
    ToastMessage, ToastSeverity, UiBackend, UiDispatchError, UiKeyEvent, UiNotice,
};
use crate::dialogs::ptz::PtzHoldState;
use crate::dialogs::{
    AddInputDraft, AutoSwitchDraft, AutomationDraft, AutomationTab, BrowserDraft, DataDraft,
    PtzDraft, ReplayDraft, ShortcutDraft, TitleDraft,
};
use crate::fullscreen::{FullscreenViewportState, MonitorDescriptor};
use crate::i18n::{Language, format, shortcut_hint, tr, with_locale};
use crate::palette::{BORDER_SUBTLE, STATUS_WARN, TALLY_PROGRAM, TEXT_PRIMARY, icon, install};
use crate::{SurfaceCache, TextureRegistry};

mod guard;

/// Responsive layout measured in logical points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakpoint {
    Wide,
    Standard,
    Compact,
}

impl Breakpoint {
    #[must_use]
    pub fn for_width(width: f32) -> Self {
        if width >= 1500.0 {
            Self::Wide
        } else if width >= 1180.0 {
            Self::Standard
        } else {
            Self::Compact
        }
    }
}

#[derive(Debug)]
pub(crate) struct FrameData {
    pub snapshot: Arc<StudioSnapshot>,
    pub meters: Arc<AudioMeterFrame>,
    pub telemetry: TelemetrySnapshot,
}

/// Presentation state and egui frame renderer shared by desktop and headless callers.
#[derive(Debug)]
pub struct StudioApp {
    pub state: StudioUiState,
    pub surfaces: SurfaceCache,
    pub breakpoint: Breakpoint,
    pub(crate) show_vertical: bool,
    pub monitor_rects: [Rect; 2],
    pub(crate) monitors: Vec<MonitorDescriptor>,
    pub(crate) fullscreen_viewports: [Arc<FullscreenViewportState>; 2],
    pub(crate) backend: Arc<dyn UiBackend>,
    #[cfg(feature = "desktop")]
    pub(crate) updates: Option<crate::updates::UpdateChecks>,
    pub(crate) added: AddInputDraft,
    pub(crate) title_editor: Option<TitleDraft>,
    pub(crate) ptz: Option<PtzDraft>,
    pub(crate) ptz_held: Option<PtzHoldState>,
    pub(crate) browser: Option<BrowserDraft>,
    pub(crate) auto_switch_draft: Option<AutoSwitchDraft>,
    browser_preview: Option<InputId>,
    pub(crate) data: Option<DataDraft>,
    pub(crate) trim_editor: crate::dialogs::trim::Editor,
    pub(crate) rundown_editor: crate::dialogs::rundown::Editor,
    pub(crate) replay: ReplayDraft,
    pub(crate) call_server: CallServerConfig,
    pub(crate) call_server_draft: CallServerConfig,
    pub(crate) call_cue: String,
    pub(crate) caption_text: String,
    pub(crate) caption_speaker: String,
    pub(crate) caption_draft: Option<openmix_core::CaptionConfig>,
    pub(crate) call_copied: Option<(InputId, f64)>,
    pub(crate) output: Option<OutputSinkConfig>,
    pub(crate) output_base: Option<OutputSinkConfig>,
    pub(crate) pending_vcam_start: Option<(u64, openmix_video::ExternalOutputConfig)>,
    pub(crate) dual_record_draft: Option<bool>,
    pub(crate) shortcuts: ShortcutDraft,
    pub(crate) automation: AutomationDraft,
    pub(crate) preflight_panel: crate::dialogs::preflight::PreflightPanel,
    pub(crate) preset_name: Option<String>,
    pub(crate) language: Language,
    pub(crate) tbar_last_raw: Option<f32>,
    pub(crate) transition_slot: Option<(MixId, TransitionSlotIndex, u64)>,
    pub(crate) clip_clear_pending: HashSet<AudioTarget>,
    pub(crate) lock_aspect: bool,
    pub(crate) layout_height: f32,
    pub(crate) mixer_width: Option<f32>,
    configured: bool,
    compact_open: bool,
    close_allowed: bool,
    guard: guard::SessionGuard,
    pub(crate) recovery_pending: bool,
    recovery_source: String,
    recovery_fallback: bool,
    saving_path: Option<PathBuf>,
    next_dialog_id: u64,
    dialogs: HashMap<u64, FileDialogKind>,
}

impl StudioApp {
    #[must_use]
    pub fn new(backend: Arc<dyn UiBackend>) -> Self {
        let call_server = backend.initial_call_server().unwrap_or_default();
        let initial_preset_path = backend.initial_preset_path();
        let preset_name = backend
            .initial_preset_name()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                initial_preset_path
                    .as_deref()
                    .and_then(|path| path.file_stem())
                    .map(|stem| stem.to_string_lossy().into_owned())
            });
        let state = StudioUiState {
            active_preset_path: initial_preset_path,
            ..StudioUiState::default()
        };
        Self {
            state,
            surfaces: SurfaceCache::default(),
            breakpoint: Breakpoint::Standard,
            show_vertical: true,
            monitor_rects: [Rect::NOTHING; 2],
            monitors: Vec::new(),
            fullscreen_viewports: std::array::from_fn(|_| Arc::default()),
            backend,
            #[cfg(feature = "desktop")]
            updates: None,
            added: AddInputDraft::default(),
            title_editor: None,
            ptz: None,
            ptz_held: None,
            browser: None,
            auto_switch_draft: None,
            browser_preview: None,
            data: None,
            trim_editor: crate::dialogs::trim::Editor::default(),
            rundown_editor: crate::dialogs::rundown::Editor::default(),
            replay: ReplayDraft::default(),
            call_server,
            call_server_draft: CallServerConfig::default(),
            call_cue: String::new(),
            caption_text: String::new(),
            caption_speaker: String::new(),
            caption_draft: None,
            call_copied: None,
            output: None,
            output_base: None,
            pending_vcam_start: None,
            dual_record_draft: None,
            shortcuts: ShortcutDraft::default(),
            automation: AutomationDraft::default(),
            preflight_panel: crate::dialogs::preflight::PreflightPanel::default(),
            preset_name,
            language: Language::default(),
            tbar_last_raw: None,
            transition_slot: None,
            clip_clear_pending: HashSet::new(),
            lock_aspect: false,
            layout_height: 0.42,
            mixer_width: None,
            configured: false,
            compact_open: false,
            close_allowed: false,
            guard: guard::SessionGuard::default(),
            recovery_pending: false,
            recovery_source: String::new(),
            recovery_fallback: false,
            saving_path: None,
            next_dialog_id: 0,
            dialogs: HashMap::new(),
        }
    }

    /// Current UI language. The default constructor uses English without accessing storage.
    #[must_use]
    pub fn locale(&self) -> Locale {
        self.language.effective()
    }

    /// Select a language without recreating the studio or mutating the production.
    pub fn set_locale(&mut self, locale: Locale) {
        self.select_language(Some(locale));
    }

    pub(crate) fn select_language(&mut self, preference: Option<Locale>) {
        self.language.preference = preference;
        self.refresh_notices();
    }

    /// Stress the current layout with accented, expanded English. Never persisted.
    pub fn set_pseudo_locale(&mut self, enabled: bool) {
        self.language.pseudo = enabled;
        self.refresh_notices();
    }

    fn refresh_notices(&mut self) {
        with_locale(self.locale(), self.language.pseudo, || {
            for toast in &mut self.state.toasts {
                toast.text = notice_text(&toast.notice);
            }
        });
    }

    /// Run inside an egui pass. The host submits its compositor work before this call.
    pub fn show(&mut self, ui: &mut Ui, textures: &mut impl TextureRegistry) {
        self.backend.prepare_frame();
        let handles = self.backend.surface_handles();
        self.surfaces.sync(&handles, textures);
        self.show_registered(ui);
    }

    /// Draw using registrations supplied by the host renderer.
    pub fn show_registered(&mut self, root: &mut Ui) {
        with_locale(self.locale(), self.language.pseudo, || self.render(root));
    }

    fn render(&mut self, root: &mut Ui) {
        let ctx = root.ctx().clone();
        if !self.configured {
            install(&ctx);
            self.backend.connect_repaint(&ctx);
            self.configured = true;
        }
        ctx.set_zoom_factor(self.state.ui_scale.clamp(0.85, 1.50));
        let frame = FrameData {
            snapshot: self.backend.snapshot(),
            meters: self.backend.meters(),
            telemetry: self.backend.telemetry(),
        };
        self.poll(&ctx, &frame.snapshot);
        self.show_fullscreen(&ctx, &frame.snapshot.outputs.fullscreen);
        let keyboard_was_focused = ctx.egui_wants_keyboard_input();
        self.breakpoint = Breakpoint::for_width(ctx.content_rect().width());

        egui::CentralPanel::default().show(root, |ui| {
            // Avoid a second action replacing the target underneath a confirmation.
            if matches!(
                self.state.open_modal,
                Some(
                    ActiveModal::ConfirmInterrupt
                        | ActiveModal::ConfirmDirtyPreset
                        | ActiveModal::ConfirmRemoveOnAir { .. }
                        | ActiveModal::ProtectedInput
                )
            ) {
                ui.disable();
            }
            self.top_bar(ui, &frame.snapshot);
            self.recovery(ui);
            let space = ui.available_rect_before_wrap();
            let footer_height = if self.breakpoint == Breakpoint::Wide {
                38.0
            } else {
                59.0
            };
            let workspace_height = (space.height() - footer_height - 12.0).max(0.0);
            let height = (workspace_height * self.layout_height).clamp(
                240.0_f32.min(workspace_height),
                (space.height() * 0.65).max(240.0).min(workspace_height),
            );
            let top = Rect::from_min_size(space.min, vec2(space.width(), height));
            ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
                self.deck(ui, &frame);
            });
            let split = Rect::from_min_size(top.left_bottom(), vec2(top.width(), 8.0));
            let resize = ui.interact(
                split,
                ui.scope_id().with("top splitter"),
                egui::Sense::drag(),
            );
            ui.painter().hline(
                split.x_range(),
                split.center().y,
                egui::Stroke::new(1.0, BORDER_SUBTLE),
            );
            if resize
                .on_hover_cursor(egui::CursorIcon::ResizeVertical)
                .dragged()
            {
                self.layout_height = (self.layout_height
                    + ctx.input(|i| i.pointer.delta().y) / workspace_height.max(1.0))
                .clamp(0.25, 0.65);
            }

            let bottom = Rect::from_min_max(
                split.left_bottom(),
                pos2(space.right(), space.bottom() - footer_height - 4.0),
            );
            self.workspace(ui, bottom, &frame);
            let footer = Rect::from_min_max(pos2(space.left(), bottom.bottom() + 4.0), space.max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(footer), |ui| {
                // Long output timers and expanded telemetry may need another row.
                egui::ScrollArea::vertical()
                    .id_salt("transport rows")
                    .min_scrolled_height(0.0)
                    .max_height(footer.height())
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.transport(ui, &frame));
            });
        });
        self.modals(&ctx, &frame.snapshot);
        self.keyboard(&ctx, &frame.snapshot, keyboard_was_focused);
        self.clear_closed_dialogs();
        self.sync_ecosystem_dialogs(&ctx);
        #[cfg(feature = "desktop")]
        if let Some(updates) = &mut self.updates {
            let closing =
                self.close_allowed || ctx.input(|input| input.viewport().close_requested());
            updates.tick(&ctx, &self.backend, closing);
        }
        self.toast_area(&ctx);
        if is_animating(&frame) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn clear_output_draft(&mut self) {
        self.output = None;
        self.output_base = None;
        self.pending_vcam_start = None;
    }

    fn clear_closed_dialogs(&mut self) {
        if !matches!(self.state.open_modal, Some(ActiveModal::OutputSettings(_))) {
            self.clear_output_draft();
        }
        if self.state.open_modal != Some(ActiveModal::DataSources) {
            self.data = None;
        }
        if self.state.open_modal != Some(ActiveModal::ReplayController) {
            self.replay = ReplayDraft::default();
        }
        if self.state.open_modal != Some(ActiveModal::AutoSwitch) {
            self.auto_switch_draft = None;
        }
        if self.state.open_modal != Some(ActiveModal::ShortcutsAndTriggers) {
            self.automation.midi_osc_draft = None;
            self.automation.midi_learn = false;
            self.automation.osc_learn = false;
        }
        if !matches!(
            self.state.open_modal,
            Some(ActiveModal::TitleEditor { .. } | ActiveModal::DataSources)
        ) {
            self.title_editor = None;
        }
    }

    fn sync_ecosystem_dialogs(&mut self, ctx: &egui::Context) {
        let ptz_input = if let Some(ActiveModal::Ptz { input_id }) = self.state.open_modal {
            input_id
        } else {
            self.ptz = None;
            None
        };
        if let Some(hold) = &mut self.ptz_held {
            let (focused, primary_down) =
                ctx.input(|input| (input.focused, input.pointer.primary_down()));
            if Some(hold.id) != ptz_input || !focused {
                self.stop_ptz();
            } else {
                hold.pointer_released |= !primary_down;
                if hold.pointer_released && hold.started_at.elapsed() >= Duration::from_millis(160)
                {
                    self.stop_ptz();
                }
            }
            if self.ptz_held.is_some() {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
        let browser = if let Some(ActiveModal::Browser { input_id }) = self.state.open_modal {
            Some(input_id)
        } else {
            self.browser = None;
            None
        };
        if browser != self.browser_preview {
            if let Some(id) = self.browser_preview {
                if !self.video(VideoCommand::BrowserPreview { id, visible: false }) {
                    ctx.request_repaint_after(Duration::from_millis(16));
                    return;
                }
                self.browser_preview = None;
            }
            if let Some(id) = browser {
                if self.video(VideoCommand::BrowserPreview { id, visible: true }) {
                    self.browser_preview = Some(id);
                } else {
                    ctx.request_repaint_after(Duration::from_millis(16));
                }
            }
        }
    }

    fn workspace(&mut self, ui: &mut Ui, rect: Rect, frame: &FrameData) {
        let compact = self.breakpoint == Breakpoint::Compact;
        let collapsed = if compact {
            !self.compact_open
        } else {
            self.state.mixer_collapsed
        };
        let default = rect.width()
            * if self.breakpoint == Breakpoint::Wide {
                0.32
            } else {
                0.30
            };
        let max = (rect.width() * 0.55).min(rect.width() - 426.0).max(32.0);
        let width = if collapsed {
            32.0
        } else {
            self.mixer_width
                .unwrap_or(default)
                .clamp(280.0_f32.min(max), max)
        };
        let mixer_rect = Rect::from_min_max(pos2(rect.right() - width, rect.top()), rect.max);
        let rack_rect = Rect::from_min_max(
            rect.min,
            pos2((mixer_rect.left() - 6.0).max(rect.left()), rect.bottom()),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(rack_rect), |ui| {
            ui.set_clip_rect(rack_rect.intersect(ui.clip_rect()));
            self.rack(ui, frame);
        });
        if !collapsed {
            let gutter = Rect::from_min_max(rack_rect.right_top(), mixer_rect.left_bottom());
            let resize = ui.interact(
                gutter,
                ui.scope_id().with("mixer splitter"),
                egui::Sense::drag(),
            );
            if resize
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
                .dragged()
            {
                self.mixer_width = Some(
                    (width - ui.input(|i| i.pointer.delta().x)).clamp(280.0_f32.min(max), max),
                );
            }
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(mixer_rect), |ui| {
            ui.set_clip_rect(mixer_rect.intersect(ui.clip_rect()));
            if collapsed {
                if icon(ui, "<", tr(Message::DesktopExpandMixer)).clicked() {
                    if compact {
                        self.compact_open = true;
                    } else {
                        self.state.mixer_collapsed = false;
                    }
                }
            } else if self.mixer(ui, frame) {
                if compact {
                    self.compact_open = false;
                } else {
                    self.state.mixer_collapsed = true;
                }
            }
        });
    }

    fn top_bar(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        ui.horizontal_wrapped(|ui| {
            ui.heading("OpenMix");
            ui.separator();
            self.preset_buttons(ui, snapshot);
            let name = self
                .preset_name
                .as_deref()
                .unwrap_or_else(|| tr(Message::DesktopUntitled));
            ui.add(egui::Label::new(name).truncate())
                .on_hover_text(name);
            ui.separator();
            for mix in MixId::ALL {
                ui.selectable_value(
                    &mut self.state.active_mix,
                    mix,
                    format(
                        Message::DesktopMixShort,
                        &[("number", &(mix.index() + 1).to_string())],
                    ),
                );
            }
            ui.separator();
            if ui
                .button(tr(Message::DesktopData))
                .on_hover_text(tr(Message::DesktopManageSources))
                .clicked()
            {
                self.state.open_modal = Some(ActiveModal::DataSources);
            }
            if !snapshot.data_sources.is_empty() {
                let active = snapshot
                    .data_sources
                    .iter()
                    .filter(|s| s.enabled && s.health == openmix_core::DataSourceHealth::Active)
                    .count();
                ui.weak(format(
                    Message::DesktopActiveCount,
                    &[
                        ("active", &active.to_string()),
                        ("total", &snapshot.data_sources.len().to_string()),
                    ],
                ))
                .on_hover_text(tr(Message::DesktopActiveSources));
            }
            if ui.button(tr(Message::TrimTitle)).clicked() {
                self.state.open_modal = Some(ActiveModal::Trim);
            }
            if ui.button(tr(Message::RunTitle)).clicked() {
                self.state.open_modal = Some(ActiveModal::Rundown);
            }
            let mut caption_button = egui::Button::new("CC");
            if snapshot.captions.config.enabled {
                caption_button = caption_button.fill(egui::Color32::from_rgb(22, 120, 67));
            }
            if ui
                .add(caption_button)
                .on_hover_text(tr(Message::CaptionsTitle))
                .clicked()
            {
                self.caption_draft = Some(snapshot.captions.config.clone());
                self.state.open_modal = Some(ActiveModal::Captions);
            }
            self.replay_button(ui, tr(Message::Replay), snapshot.replay.recording);
            self.auto_switch_button(ui, snapshot);
            if ui.button(tr(Message::Ptz)).clicked() {
                self.open_ptz(None);
            }
            let macros_running = self.backend.macro_runtime().active_run_count > 0;
            let macros_btn = egui::Button::new(tr(Message::MacrosTopButton));
            if ui
                .add(if macros_running {
                    macros_btn.fill(egui::Color32::from_rgb(0x1f, 0x5c, 0x2d))
                } else {
                    macros_btn
                })
                .clicked()
            {
                self.automation.tab = AutomationTab::Macros;
                self.state.open_modal = Some(ActiveModal::ShortcutsAndTriggers);
            }
            if ui.button(tr(Message::DesktopShortcuts)).clicked() {
                self.automation.tab = AutomationTab::Shortcuts;
                self.state.open_modal = Some(ActiveModal::ShortcutsAndTriggers);
            }
            if ui.button(tr(Message::DesktopSettings)).clicked() {
                self.state.open_modal =
                    Some(ActiveModal::OutputSettings(OutputSettingsTab::Streaming));
            }
            if ui.button(tr(Message::PreflightTitle)).clicked() {
                self.state.open_modal = Some(ActiveModal::Preflight);
            }
            if icon(ui, "?", tr(Message::DesktopAbout)).clicked() {
                self.state.open_modal = Some(ActiveModal::About);
            }
        });
        ui.separator();
    }

    fn preset_buttons(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        if ui
            .button(tr(Message::DesktopNew))
            .on_hover_text(shortcut_hint(Message::DesktopNew, "Ctrl+N"))
            .clicked()
        {
            self.guard_preset(snapshot, PendingPresetAction::NewPreset);
        }
        if ui
            .button(tr(Message::DesktopOpen))
            .on_hover_text(shortcut_hint(Message::DesktopOpen, "Ctrl+O"))
            .clicked()
        {
            self.guard_preset(snapshot, PendingPresetAction::OpenPreset);
        }
        if ui
            .button(if snapshot.preset_dirty {
                tr(Message::DesktopSaveDirty)
            } else {
                tr(Message::DesktopSave)
            })
            .on_hover_text(shortcut_hint(Message::DesktopSave, "Ctrl+S"))
            .clicked()
        {
            self.save(false);
        }
        if ui
            .button(tr(Message::DesktopSaveAs))
            .on_hover_text(shortcut_hint(Message::DesktopSaveAs, "Ctrl+Shift+S"))
            .clicked()
        {
            self.save(true);
        }
        for (enabled, action, label, hint, command) in [
            (
                snapshot.history.can_undo,
                snapshot.history.undo_action.as_deref(),
                Message::DesktopUndo,
                "Ctrl+Z",
                CoreCommand::Undo,
            ),
            (
                snapshot.history.can_redo,
                snapshot.history.redo_action.as_deref(),
                Message::DesktopRedo,
                "Ctrl+Y / Ctrl+Shift+Z",
                CoreCommand::Redo,
            ),
        ] {
            let tooltip = shortcut_hint(label, hint);
            let tooltip = action.map_or_else(
                || tooltip.clone(),
                |action| {
                    format(
                        Message::DesktopHistoryAction,
                        &[("shortcut", &tooltip), ("action", action)],
                    )
                },
            );
            if ui
                .add_enabled(enabled, egui::Button::new(tr(label)))
                .on_hover_text(tooltip)
                .clicked()
            {
                self.core(command);
            }
        }
    }

    pub(crate) fn replay_button(&mut self, ui: &mut Ui, label: &str, dot: bool) -> bool {
        let mut button = egui::Button::new(label);
        if dot {
            button = button.right_text("   ");
        }
        let response = ui.add(button).on_hover_text(tr(Message::DesktopOpenReplay));
        if dot {
            ui.painter().circle_filled(
                pos2(response.rect.right() - 8.0, response.rect.center().y),
                3.0,
                TALLY_PROGRAM,
            );
        }
        if response.clicked() {
            self.state.open_modal = Some(ActiveModal::ReplayController);
        }
        response.clicked()
    }

    pub(crate) fn core(&mut self, cmd: CoreCommand) -> bool {
        #[cfg(feature = "desktop")]
        if let Some(updates) = &mut self.updates {
            updates.observe_command(&cmd);
        }
        let result = self.backend.dispatch_core(cmd);
        self.dispatched(result)
    }

    pub(crate) fn audio(&mut self, cmd: AudioCommand) -> bool {
        let result = self.backend.dispatch_audio(cmd);
        self.dispatched(result)
    }

    pub(crate) fn video(&mut self, cmd: VideoCommand) -> bool {
        let result = self.backend.dispatch_video(cmd);
        self.dispatched(result)
    }

    fn dispatched(&mut self, result: Result<(), UiDispatchError>) -> bool {
        if let Err(error) = result {
            tracing::warn!(?error, "Studio command was not queued");
            self.notice(UiNotice::DispatchFailed(error));
            false
        } else {
            true
        }
    }

    pub(crate) fn notice(&mut self, notice: UiNotice) {
        let severity = match &notice {
            UiNotice::GuardFailed(failure) => {
                if *failure != crate::GuardFailure::Remove {
                    self.guard.in_flight = false;
                    self.recovery_pending = false;
                }
                ToastSeverity::Error
            }
            UiNotice::SessionClosed => {
                self.close_allowed = true;
                return;
            }
            UiNotice::SessionReset => {
                self.guard.in_flight = false;
                self.state.active_preset_path = None;
                self.preset_name = None;
                return;
            }
            UiNotice::SessionOpened(path) => {
                self.guard.in_flight = false;
                self.state.active_preset_path = Some(path.clone());
                return;
            }
            UiNotice::SessionFailed(_) => {
                self.guard.in_flight = false;
                self.recovery_pending = false;
                ToastSeverity::Error
            }
            UiNotice::RecoveryAvailable {
                timestamp,
                source,
                fallback,
            } => {
                self.recovery_pending = false;
                self.recovery_source.clone_from(source);
                self.recovery_fallback = *fallback;
                self.state.recovery_banner_timestamp = Some(timestamp.clone());
                return;
            }
            UiNotice::RecoveryResolved { restored } => {
                self.guard.in_flight = false;
                self.recovery_pending = false;
                self.state.recovery_banner_timestamp = None;
                if *restored {
                    self.state.active_preset_path = None;
                    self.state.pending_preset_action = None;
                    self.saving_path = None;
                    self.dialogs.clear();
                    self.output = None;
                    self.output_base = None;
                    self.preset_name = Some(tr(Message::RecoveryName).to_owned());
                }
                ToastSeverity::Info
            }
            UiNotice::RecoveryFailed => {
                self.guard.in_flight = false;
                self.recovery_pending = false;
                ToastSeverity::Warning
            }
            UiNotice::PresetSaved { path } => {
                self.set_preset_path(path.clone());
                ToastSeverity::Info
            }
            UiNotice::RecoveryWarning
            | UiNotice::ConfigHistoryConflict
            | UiNotice::DispatchFailed(_) => ToastSeverity::Warning,
            UiNotice::FileIoError(_) | UiNotice::ReplayExportFailed { .. } => ToastSeverity::Error,
            UiNotice::ReplayExportFinished { .. } => ToastSeverity::Info,
        };
        self.push_toast(crate::backend::ToastNotice::Public(notice), severity);
    }

    pub(crate) fn push_toast(
        &mut self,
        notice: crate::backend::ToastNotice,
        severity: ToastSeverity,
    ) {
        let text = with_locale(self.locale(), self.language.pseudo, || notice_text(&notice));
        if let Some(last) = self.state.toasts.last_mut()
            && last.text == text
            && last.severity == severity
        {
            last.remaining_ms = 4500;
            return;
        }
        if self.state.toasts.len() >= 5 {
            self.state.toasts.remove(0);
        }
        self.state.toasts.push(ToastMessage {
            notice,
            severity,
            text,
            remaining_ms: 4500,
        });
    }

    fn poll_external_output_warnings(&mut self) {
        for (id, outcome) in self.backend.poll_vcam_start_outcomes() {
            self.apply_vcam_start_outcome(id, outcome);
        }
        if self.backend.take_external_output_conflict() {
            self.push_toast(
                crate::backend::ToastNotice::ExternalOutputConflict,
                ToastSeverity::Warning,
            );
        }
        if let Some(detail) = self.backend.take_invalid_omt_target() {
            self.push_toast(
                crate::backend::ToastNotice::InvalidOmtTarget(detail),
                ToastSeverity::Warning,
            );
        }
    }

    fn apply_vcam_start_outcome(
        &mut self,
        request_id: u64,
        confirmed: Option<openmix_video::ExternalOutputConfig>,
    ) {
        if self
            .pending_vcam_start
            .as_ref()
            .is_none_or(|(id, _)| *id != request_id)
        {
            return;
        }
        let (_, started) = self.pending_vcam_start.take().expect("checked above");
        let Some(confirmed) = confirmed else {
            return;
        };
        if let Some(base) = &mut self.output_base {
            base.external.clone_from(&confirmed);
        }
        if let Some(draft) = &mut self.output
            && draft.external == started
        {
            draft.external = confirmed;
        }
    }

    fn poll(&mut self, ctx: &Context, snapshot: &StudioSnapshot) {
        for event in self.backend.poll_events() {
            #[cfg(feature = "desktop")]
            if let Some(updates) = &mut self.updates {
                updates.observe_event(&event.kind);
            }
            match event.kind {
                StudioEventKind::StudioReset => {
                    self.cancel_guard();
                    self.clear_output_draft();
                    self.state.active_preset_path = None;
                    self.preset_name = None;
                }
                StudioEventKind::PresetLoaded { name } => {
                    self.cancel_guard();
                    self.clear_output_draft();
                    self.preset_name = Some(name);
                    self.state.active_preset_path = None;
                }
                StudioEventKind::InputRemoved { id, .. } => {
                    self.state
                        .local_clip_latched
                        .remove(&AudioTarget::Input(id));
                    self.clip_clear_pending.remove(&AudioTarget::Input(id));
                }
                StudioEventKind::TransitionCompleted { mix, .. }
                | StudioEventKind::TransitionCancelled { mix }
                    if self
                        .transition_slot
                        .is_some_and(|(pending_mix, _, revision)| {
                            pending_mix == mix && revision < event.revision
                        }) =>
                {
                    self.transition_slot = None;
                }
                _ => {}
            }
        }
        for notice in self.backend.poll_notices() {
            let saved = matches!(&notice, UiNotice::PresetSaved { path }
                if self.saving_path.as_ref().is_some_and(|requested|
                    requested == path || (requested.extension().is_none() && requested.with_extension("json") == *path)));
            if matches!(notice, UiNotice::PresetSaved { .. })
                && self.saving_path.is_some()
                && !saved
            {
                self.cancel_guard();
                self.saving_path = None;
                self.notice(UiNotice::GuardFailed(crate::GuardFailure::SaveChanged));
                continue;
            }
            if matches!(
                notice,
                UiNotice::FileIoError(_)
                    | UiNotice::DispatchFailed(_)
                    | UiNotice::GuardFailed(_)
                    | UiNotice::SessionFailed(_)
            ) && self.saving_path.take().is_some()
            {
                self.state.pending_preset_action = None;
            }
            self.notice(notice);
            if saved {
                self.saving_path = None;
                if let Some(action) = self.state.pending_preset_action.take() {
                    if self.backend.snapshot().preset_dirty {
                        self.notice(UiNotice::GuardFailed(crate::GuardFailure::SaveChanged));
                        continue;
                    }
                    self.guard.preset = self.backend.session_guard().preset;
                    self.perform_preset(action);
                }
            }
        }
        self.poll_external_output_warnings();
        for result in self.backend.poll_file_dialog_results() {
            if self.dialogs.remove(&result.request_id).as_ref() != Some(&result.kind) {
                continue;
            }
            self.file_result(result, snapshot);
        }
        for (id, color) in self.backend.poll_preview_colors() {
            if let Some(input) = snapshot.input_by_id(id) {
                let mut config = input.chroma_key;
                config.key_color_rgb = color;
                self.core(CoreCommand::SetInputChromaKey { id, config });
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.close_allowed {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if self.state.pending_preset_action.is_none() {
                self.guard_preset(snapshot, PendingPresetAction::CloseApp);
            }
        }
        if self.close_allowed {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    pub(crate) fn request_dialog(&mut self, kind: FileDialogKind) {
        self.start_dialog(kind);
    }

    pub(crate) fn start_dialog(&mut self, kind: FileDialogKind) -> Option<u64> {
        if self.dialogs.values().any(|pending| *pending == kind) {
            return None;
        }
        self.next_dialog_id += 1;
        self.dialogs.insert(self.next_dialog_id, kind.clone());
        self.backend.request_file_dialog(FileDialogRequest {
            request_id: self.next_dialog_id,
            kind,
        });
        Some(self.next_dialog_id)
    }

    fn file_result(&mut self, result: FileDialogResult, snapshot: &StudioSnapshot) {
        let Some(path) = result.path else {
            if result.kind == FileDialogKind::SavePresetAs {
                self.state.pending_preset_action = None;
            }
            return;
        };
        match result.kind {
            FileDialogKind::RelinkMedia {
                target, generation, ..
            } => {
                if self.state.open_modal == Some(ActiveModal::Preflight) {
                    self.preflight_panel = crate::dialogs::preflight::PreflightPanel::default();
                    if let Some(target) = target {
                        self.backend.apply_relink(crate::RelinkSelection {
                            generation,
                            replacements: vec![(target, path)],
                        });
                    } else {
                        self.backend.preview_relink(generation, path);
                    }
                }
            }
            FileDialogKind::OpenPreset => self.open_selected(path),
            FileDialogKind::SavePresetAs => self.save_at(path),
            FileDialogKind::SelectTitleImage => self.accept_title_image(result.request_id, &path),
            FileDialogKind::SelectDataSourceFile => {
                if let Some(draft) = &mut self.data {
                    draft.accept_file(result.request_id, &path);
                }
            }
            FileDialogKind::SelectTitleTemplate => {
                if self.added.template_request == Some(result.request_id) {
                    self.added.accept_file(result.kind, &path);
                }
            }
            FileDialogKind::SelectMediaFile
            | FileDialogKind::SelectImageOrFolder
            | FileDialogKind::SelectImageFolder
            | FileDialogKind::SelectAudioFile => {
                self.added.accept_file(result.kind, &path);
            }
            FileDialogKind::SelectCaptionCli => {
                if let Some(draft) = &mut self.caption_draft {
                    draft.stt_command_path = path.to_string_lossy().into_owned();
                }
            }
            FileDialogKind::SelectCaptionModel => {
                if let Some(draft) = &mut self.caption_draft {
                    draft.stt_model_path = path.to_string_lossy().into_owned();
                }
            }
            FileDialogKind::SelectRecordDirectory | FileDialogKind::SelectIsoDirectory => {
                if let Some(output) = &mut self.output {
                    if result.kind == FileDialogKind::SelectRecordDirectory {
                        output.recording.directory = path;
                    } else {
                        output.iso_recorder.directory = path;
                    }
                }
            }
            FileDialogKind::SelectReplayDirectory => {
                self.accept_replay_directory(snapshot, &path);
            }
            FileDialogKind::SelectReplayCameraDirectory { camera } => {
                self.accept_replay_camera_directory(camera, &path);
            }
            FileDialogKind::ExportReplayClip {
                event_id,
                camera,
                speed,
            } => {
                let mut output_path = path;
                if output_path.extension().is_none() {
                    output_path.set_extension("mp4");
                }
                self.video(VideoCommand::ExportReplayClip {
                    event_id,
                    camera,
                    speed,
                    output_path,
                });
            }
        }
    }

    fn set_preset_path(&mut self, path: PathBuf) {
        if let Some(stem) = path.file_stem() {
            self.preset_name = Some(stem.to_string_lossy().into_owned());
        }
        self.state.active_preset_path = Some(path);
    }

    pub(crate) fn save(&mut self, save_as: bool) {
        if self.saving_path.is_some() || self.guard.in_flight {
            return;
        }
        self.guard.save_target = self.backend.session_guard().preset;
        if let Some(path) = self.state.active_preset_path.clone().filter(|_| !save_as) {
            self.save_at(path);
        } else {
            self.request_dialog(FileDialogKind::SavePresetAs);
        }
    }

    fn save_at(&mut self, path: PathBuf) {
        if self.backend.session_guard().preset != self.guard.save_target {
            self.cancel_guard();
            self.notice(UiNotice::GuardFailed(crate::GuardFailure::SaveChanged));
            return;
        }
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .or(self.preset_name.as_deref())
            .unwrap_or_else(|| Locale::En.text(Message::DesktopUntitled));
        match self.backend.save_preset(&path, name) {
            Ok(()) => self.saving_path = Some(path),
            Err(notice) => {
                self.state.pending_preset_action = None;
                self.notice(notice);
            }
        }
    }

    fn recovery(&mut self, ui: &mut Ui) {
        if let Some(timestamp) = self.state.recovery_banner_timestamp.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    STATUS_WARN,
                    format(
                        Message::RecoveryAvailable,
                        &[
                            ("source", self.recovery_source.as_str()),
                            ("time", timestamp.as_str()),
                        ],
                    ),
                );
                if self.recovery_fallback {
                    ui.colored_label(STATUS_WARN, tr(Message::RecoveryFallback));
                }
                if self.recovery_pending {
                    ui.spinner();
                    return;
                }
                if self.guard.in_flight
                    || self.state.pending_preset_action.is_some()
                    || self.state.open_modal == Some(ActiveModal::ConfirmInterrupt)
                {
                    return;
                }
                let result = if ui.button(tr(Message::RecoveryRestore)).clicked() {
                    self.guard_preset(&self.backend.snapshot(), PendingPresetAction::Restore);
                    None
                } else if ui.button(tr(Message::RecoveryDiscard)).clicked() {
                    Some(self.backend.discard_recovery())
                } else {
                    None
                };
                match result {
                    Some(Ok(())) => self.recovery_pending = true,
                    Some(Err(notice)) => self.notice(notice),
                    None => {}
                }
            });
        }
    }

    fn toast_area(&mut self, ctx: &Context) {
        let has_notices = !self.state.toasts.is_empty();
        #[cfg(feature = "desktop")]
        let has_notices = has_notices
            || self
                .updates
                .as_ref()
                .is_some_and(|updates| updates.notification_visible(self.backend.as_ref()));
        if !has_notices {
            return;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let elapsed = ctx.input(|input| (input.unstable_dt * 1000.0).max(0.0) as u32);
        for toast in &mut self.state.toasts {
            toast.remaining_ms = toast.remaining_ms.saturating_sub(elapsed);
        }
        self.state.toasts.retain(|toast| toast.remaining_ms > 0);
        let max_width = (ctx.content_rect().width() - 32.0).clamp(64.0, 420.0);
        egui::Area::new(egui::Id::unique("operator notices"))
            .anchor(egui::Align2::RIGHT_TOP, vec2(-12.0, 48.0))
            .default_width(max_width)
            .show(ctx, |ui| {
                ui.set_max_width(max_width);
                let inner_max = (max_width - 16.0).max(48.0);
                for toast in &self.state.toasts {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        let color = match toast.severity {
                            ToastSeverity::Info => TEXT_PRIMARY,
                            ToastSeverity::Warning => STATUS_WARN,
                            ToastSeverity::Error => TALLY_PROGRAM,
                        };
                        let font = egui::TextStyle::Body.resolve(ui.style());
                        let natural = ui
                            .painter()
                            .layout_no_wrap(toast.text.clone(), font, color)
                            .size()
                            .x
                            .ceil();
                        ui.set_min_width(natural.min(inner_max));
                        ui.set_max_width(inner_max);
                        ui.add(
                            egui::Label::new(egui::RichText::new(&toast.text).color(color)).wrap(),
                        );
                    });
                }
                #[cfg(feature = "desktop")]
                if let Some(updates) = &self.updates {
                    updates.show_notification(ui, self.backend.as_ref());
                }
            });
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn keyboard(&mut self, ctx: &Context, snapshot: &StudioSnapshot, was_focused: bool) {
        let escape = ctx.input(|i| i.key_pressed(Key::Escape));
        if escape {
            if self.state.modal_key_capture_active {
                self.state.modal_key_capture_active = false;
            } else if let Some(modal) = self.state.open_modal.take() {
                if matches!(
                    modal,
                    ActiveModal::ConfirmDirtyPreset | ActiveModal::ConfirmInterrupt
                ) {
                    self.cancel_guard();
                }
            } else {
                self.state.search_query.clear();
            }
            ctx.memory_mut(|memory| {
                if let Some(id) = memory.focused() {
                    memory.surrender_focus(id);
                }
            });
            ctx.request_repaint();
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        let focus_guard =
            was_focused || ctx.egui_wants_keyboard_input() || self.state.search_focus_requested;
        for event in events {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            let event = UiKeyEvent {
                key: digit(key)
                    .map_or_else(|| format!("{key:?}"), |number| format!("Digit{number}")),
                ctrl: modifiers.ctrl,
                alt: modifiers.alt,
                shift: modifiers.shift,
                meta: modifiers.mac_cmd,
            };
            if self.state.modal_key_capture_active {
                if !matches!(key, Key::Tab) {
                    self.shortcuts.capture(event.clone());
                    self.automation.capture_key(event);
                    self.state.modal_key_capture_active = false;
                }
                return;
            }
            if focus_guard
                || matches!(
                    self.state.open_modal,
                    Some(
                        ActiveModal::ConfirmDirtyPreset
                            | ActiveModal::ConfirmInterrupt
                            | ActiveModal::ProtectedInput
                            | ActiveModal::ConfirmRemoveOnAir { .. }
                    )
                )
            {
                return;
            }
            if self.history_key(key, modifiers, snapshot) {
                return;
            }
            if self.state.open_modal == Some(ActiveModal::Rundown)
                && modifiers.command
                && !modifiers.alt
                && !modifiers.shift
                && let Some(cmd) = rundown_key(key)
            {
                self.core(cmd);
                return;
            }
            if key == Key::Q
                && (modifiers.ctrl || modifiers.mac_cmd)
                && !modifiers.alt
                && !modifiers.shift
            {
                self.guard_preset(snapshot, PendingPresetAction::CloseApp);
                return;
            }
            if self.backend.forward_key_event(event) == ShortcutHandled::Unhandled {
                self.default_key(key, modifiers, snapshot);
                ctx.request_repaint();
            }
            if self.state.search_focus_requested {
                return;
            }
        }
    }

    fn history_key(
        &mut self,
        key: Key,
        modifiers: egui::Modifiers,
        snapshot: &StudioSnapshot,
    ) -> bool {
        if !(modifiers.ctrl || modifiers.mac_cmd) || modifiers.alt {
            return false;
        }
        let (enabled, command) = match (key, modifiers.shift) {
            (Key::Z, false) => (snapshot.history.can_undo, CoreCommand::Undo),
            (Key::Z, true) | (Key::Y, false) => (snapshot.history.can_redo, CoreCommand::Redo),
            _ => return false,
        };
        if enabled {
            self.core(command);
        }
        true
    }

    fn default_key(&mut self, key: Key, mods: egui::Modifiers, snapshot: &StudioSnapshot) {
        let mix = self.state.active_mix;
        if mods.alt || mods.mac_cmd {
            return;
        }
        if mods.ctrl {
            match (key, mods.shift) {
                (Key::M, false) => {
                    self.core(CoreCommand::ToggleBusMute {
                        bus: AudioBusId::Master,
                    });
                }
                (Key::R, false) => {
                    self.core(CoreCommand::SetRecording {
                        active: !snapshot.outputs.recording.active,
                    });
                }
                (Key::F, false) => self.state.search_focus_requested = true,
                (Key::I, false) => self.open_add(),
                (Key::N, false) => self.guard_preset(snapshot, PendingPresetAction::NewPreset),
                (Key::O, false) => self.guard_preset(snapshot, PendingPresetAction::OpenPreset),
                (Key::S, shift) => self.save(shift),
                _ => {}
            }
        } else if mods.shift {
            if let Some(channel) = digit(key)
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| OverlayChannel::ALL.get(n as usize))
            {
                let overlay = snapshot.overlay(*channel);
                if let Some(input) = overlay.input.or(snapshot.mix(MixId::Main).preview) {
                    self.core(CoreCommand::OverlayToggle {
                        channel: *channel,
                        input,
                    });
                }
            }
        } else {
            let slot = match key {
                Key::Enter | Key::F1 => Some(TransitionSlotIndex::Slot1),
                Key::F2 => Some(TransitionSlotIndex::Slot2),
                Key::F3 => Some(TransitionSlotIndex::Slot3),
                Key::F4 => Some(TransitionSlotIndex::Slot4),
                _ => None,
            };
            if key == Key::F11 {
                self.core(CoreCommand::SetFullscreen {
                    output_index: 1,
                    active: !snapshot.outputs.fullscreen.active,
                });
            } else if let Some(slot) = slot {
                self.trigger_slot(slot, snapshot);
            } else if let Some(input) = digit(key)
                .and_then(|n| SlotNumber::new(if n == 0 { 10 } else { n }))
                .and_then(|slot| snapshot.input_by_slot(slot))
            {
                self.core(CoreCommand::SetPreview {
                    mix,
                    input: input.id,
                });
            } else if key == Key::Space {
                self.core(CoreCommand::Cut { mix });
            } else if key == Key::F9 {
                self.core(CoreCommand::ToggleFadeToBlack);
            }
        }
    }

    pub(crate) fn trigger_slot(&mut self, slot: TransitionSlotIndex, snapshot: &StudioSnapshot) {
        let mix = self.state.active_mix;
        if self.core(CoreCommand::TriggerTransitionSlot {
            mix,
            transition_slot: slot,
            target_input: None,
        }) {
            self.transition_slot = Some((mix, slot, snapshot.revision));
        }
    }

    pub(crate) fn open_add(&mut self) {
        self.added = AddInputDraft::default();
        self.call_server_draft = self.call_server.clone();
        self.state.open_modal = Some(ActiveModal::AddInput);
    }

    pub(crate) fn add(
        &mut self,
        title: String,
        category: InputCategory,
        source: InputSourceConfig,
    ) -> bool {
        self.core(CoreCommand::AddInput {
            id: None,
            title,
            short_title: None,
            category,
            source,
            insert_at: None,
            auto_assign_bus: true,
        })
    }

    pub(crate) fn settings(&mut self, input_id: InputId, tab: InputSettingsTab) {
        self.state.open_modal = Some(ActiveModal::InputSettings { input_id, tab });
    }
}

fn notice_text(notice: &crate::backend::ToastNotice) -> String {
    let notice = match notice {
        crate::backend::ToastNotice::Public(notice) => notice,
        crate::backend::ToastNotice::ExternalOutputConflict => {
            return tr(Message::DlgExternalActiveGuard).to_owned();
        }
        crate::backend::ToastNotice::InvalidCameraName => {
            return tr(Message::DlgInvalidCameraName).to_owned();
        }
        crate::backend::ToastNotice::InvalidOmtTarget(detail) => {
            return format(Message::DlgInvalidOmtTarget, &[("detail", detail)]);
        }
    };
    match notice {
        UiNotice::ConfigHistoryConflict => tr(Message::DesktopHistoryConflict).to_owned(),
        UiNotice::GuardFailed(failure) => {
            use crate::GuardFailure as F;
            tr(match failure {
                F::Changed => Message::GuardChanged,
                F::Busy => Message::GuardBusy,
                F::Shutdown => Message::GuardShutdownFailed,
                F::SaveChanged => Message::GuardSaveChanged,
                F::Remove => Message::GuardRemove,
            })
            .into()
        }
        UiNotice::SessionFailed(reason) => reason.clone(),
        UiNotice::SessionClosed | UiNotice::SessionOpened(_) | UiNotice::SessionReset => {
            String::new()
        }
        UiNotice::PresetSaved { .. } => tr(Message::DesktopPresetSaved).into(),
        UiNotice::DispatchFailed(UiDispatchError::QueueFull) => {
            tr(Message::DesktopQueueFull).into()
        }
        UiNotice::DispatchFailed(UiDispatchError::Disconnected) => {
            tr(Message::DesktopDisconnected).into()
        }
        UiNotice::FileIoError(error) => format(Message::DesktopFileError, &[("reason", error)]),
        UiNotice::ReplayExportFinished { path, .. } => format(
            Message::DesktopExportFinished,
            &[("path", &path.display().to_string())],
        ),
        UiNotice::ReplayExportFailed { reason, .. } => {
            format(Message::DesktopExportFailed, &[("reason", reason)])
        }
        UiNotice::RecoveryResolved { restored } => tr(if *restored {
            Message::RecoveryRestored
        } else {
            Message::RecoveryDiscarded
        })
        .into(),
        UiNotice::RecoveryFailed => tr(Message::RecoveryFailed).into(),
        UiNotice::RecoveryWarning => tr(Message::RecoveryWarning).into(),
        UiNotice::RecoveryAvailable { timestamp, .. } => {
            format(Message::DesktopRecovery, &[("timestamp", timestamp)])
        }
    }
}

fn digit(key: Key) -> Option<u32> {
    [
        Key::Num0,
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ]
    .into_iter()
    .zip(0..=9)
    .find_map(|(candidate, number)| (candidate == key).then_some(number))
}

fn is_animating(frame: &FrameData) -> bool {
    let snapshot = &frame.snapshot;
    let outputs = &snapshot.outputs;
    snapshot
        .inputs
        .iter()
        .any(|input| input.playback.state == InputState::Running)
        || snapshot.mixes.iter().any(|mix| {
            mix.active_transition.is_some()
                || mix.fade_to_black.transitioning
                || mix.fade_to_black.active
        })
        || snapshot.overlays.iter().any(|overlay| {
            matches!(
                overlay.state,
                OverlayState::TransitionIn | OverlayState::TransitionOut
            )
        })
        || frame
            .meters
            .buses
            .iter()
            .chain(frame.meters.inputs.values())
            .any(|reading| reading.peak_left > 0.000_031_623 || reading.peak_right > 0.000_031_623)
        || outputs.recording.active
        || outputs.streaming.any_active()
        || outputs.iso_recorder.active
        || outputs.external.active
        || snapshot.replay.recording
        || snapshot
            .replay
            .channels
            .iter()
            .any(|channel| channel.playing)
}

pub(crate) fn timecode(ms: u64) -> String {
    let seconds = ms / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn rundown_key(key: Key) -> Option<CoreCommand> {
    match key {
        Key::Enter => Some(CoreCommand::RundownGo),
        Key::H => Some(CoreCommand::RundownToggleHold),
        Key::K => Some(CoreCommand::RundownSkip { cue_id: None }),
        _ => None,
    }
}
