use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

use arc_swap::ArcSwap;
use openmix_api::{
    ApiDispatchError, CommandSink,
    shortcuts::{KeyInputEvent, KeyModifiers, ShortcutEngine},
};
use openmix_audio::AudioCommand;
use openmix_compositor::SharedTextureHandle;
use openmix_core::{AudioMeterFrame, CoreCommand, InputTarget, StudioEvent, StudioSnapshot};
use openmix_ui::{
    ActivatorEvent, CaptureDeviceOption, FileDialogRequest, FileDialogResult, MacroRuntimeView,
    MidiDeviceInventoryView, MidiInboundView, MidiOscStatusView, OscInboundView, RuleTrigger,
    ShortcutEdit, ShortcutHandled, ShortcutRule, TelemetrySnapshot, UiBackend, UiDispatchError,
    UiKeyEvent, UiNotice, desktop::spawn_file_dialog_in, request_fullscreen_repaint,
};
use openmix_video::{
    CallServerConfig, OutputSinkConfig, StreamStats, VideoCommand, VideoTelemetrySnapshot,
};
use parking_lot::Mutex;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::{
    AppConfig,
    control::{Gateway, Request},
    video::VideoBridge,
};

type Dialog = (FileDialogRequest, mpsc::Receiver<FileDialogResult>);

/// Desktop controls and read models backed by the same production actor as the API.
#[derive(Debug)]
pub struct AppUiBackend {
    pub(crate) gateway: Arc<Gateway>,
    pub(crate) video: Arc<VideoBridge>,
    pub(crate) stats: ArcSwap<VideoTelemetrySnapshot>,
    pub(crate) screens: ArcSwap<openmix_ui::ScreenSources>,
    pub(crate) devices: ArcSwap<Vec<CaptureDeviceOption>>,
    browser_binary: Option<String>,
    applications: Arc<ArcSwap<Vec<openmix_audio::AudioApplicationInfo>>>,
    refreshing_applications: Arc<std::sync::atomic::AtomicBool>,
    shortcuts: ShortcutEngine,
    events: Mutex<broadcast::Receiver<StudioEvent>>,
    notices: Mutex<Vec<UiNotice>>,
    external_output_conflict: AtomicBool,
    invalid_omt_target: Mutex<Option<String>>,
    next_vcam_start: AtomicU64,
    vcam_start_outcomes: Mutex<Vec<(u64, Option<openmix_video::ExternalOutputConfig>)>>,
    context: Mutex<Option<egui::Context>>,
    dialogs: Mutex<Vec<Dialog>>,
    initial_call_server: Option<CallServerConfig>,
    initial_preset_path: Option<PathBuf>,
}

impl AppUiBackend {
    #[must_use]
    pub fn virtual_camera(&self) -> &openmix_video::NativeVirtualCameraBackend {
        &self.gateway.camera
    }
    pub(crate) fn new(
        gateway: Arc<Gateway>,
        video: Arc<VideoBridge>,
        shortcuts: ShortcutEngine,
        config: &AppConfig,
    ) -> Self {
        let events = Mutex::new(gateway.subscribe_events());
        Self {
            gateway,
            video,
            shortcuts,
            events,
            initial_call_server: config.call_server.clone(),
            initial_preset_path: config.preset.clone(),
            stats: ArcSwap::default(),
            screens: ArcSwap::default(),
            devices: ArcSwap::default(),
            browser_binary: openmix_video::browser::discover_browser_binary()
                .map(|binary| binary.name),
            applications: Arc::default(),
            refreshing_applications: Arc::default(),
            notices: Mutex::default(),
            external_output_conflict: AtomicBool::new(false),
            invalid_omt_target: Mutex::default(),
            next_vcam_start: AtomicU64::new(0),
            vcam_start_outcomes: Mutex::default(),
            context: Mutex::default(),
            dialogs: Mutex::default(),
        }
    }

    pub(crate) fn notice(&self, notice: UiNotice) {
        self.notices.lock().push(notice);
        self.repaint();
    }

    pub(crate) fn external_output_conflict(&self) {
        self.external_output_conflict.store(true, Ordering::Release);
        self.repaint();
    }

    pub(crate) fn invalid_omt_target(&self, reason: String) {
        *self.invalid_omt_target.lock() = Some(reason);
        self.repaint();
    }

    pub(crate) fn record_vcam_start_outcome(
        &self,
        id: u64,
        confirmed: Option<openmix_video::ExternalOutputConfig>,
    ) {
        self.vcam_start_outcomes.lock().push((id, confirmed));
        self.repaint();
    }

    pub(crate) fn repaint(&self) {
        if let Some(ctx) = self.context.lock().clone() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
            request_fullscreen_repaint(&ctx, &self.gateway.snapshot().outputs.fullscreen);
        }
    }

    fn send(&self, request: Request) -> Result<(), UiDispatchError> {
        self.gateway.send(request).map_err(|error| match error {
            ApiDispatchError::QueueFull => UiDispatchError::QueueFull,
            _ => UiDispatchError::Disconnected,
        })
    }

    pub(crate) fn clear_pending_triggers(&self) {
        self.shortcuts.clear_pending_triggers();
    }
}

impl UiBackend for AppUiBackend {
    fn preflight(&self) -> openmix_ui::PreflightView {
        self.gateway.preflight.view()
    }

    fn refresh_preflight(&self) {
        if self.send(Request::RefreshPreflight).is_err() {
            self.gateway
                .preflight
                .show_error(openmix_core::preflight::RelinkError::Busy);
        }
    }

    fn preview_relink(&self, generation: u64, directory: PathBuf) {
        self.gateway.preflight.preview_folder(generation, directory);
    }

    fn apply_relink(&self, selection: openmix_ui::RelinkSelection) {
        crate::preflight::Preflight::validate_selection(&self.gateway, selection);
    }

    fn relink_update(&self) -> openmix_ui::RelinkUpdate {
        self.gateway.preflight.relink_update()
    }

    fn dismiss_relink(&self) {
        self.gateway.preflight.dismiss_relink();
    }
    fn discovered_browser_binary(&self) -> Option<String> {
        self.browser_binary.clone()
    }

    fn discovered_ptz_cameras(&self) -> Vec<openmix_video::DiscoveredPtzCamera> {
        self.gateway.discovered_ptz_cameras()
    }

    fn plugin_status(&self) -> openmix_video::PluginStatus {
        self.gateway.plugin_status()
    }

    fn audio_applications(&self) -> Vec<openmix_audio::AudioApplicationInfo> {
        self.applications.load_full().as_ref().clone()
    }

    fn refresh_audio_applications(&self) {
        use std::sync::atomic::Ordering;
        if self.refreshing_applications.swap(true, Ordering::AcqRel) {
            return;
        }
        let applications = self.applications.clone();
        let refreshing = self.refreshing_applications.clone();
        let context = self.context.lock().clone();
        std::thread::spawn(move || {
            applications.store(Arc::new(openmix_audio::enumerate_audio_applications()));
            refreshing.store(false, Ordering::Release);
            if let Some(context) = context {
                context.request_repaint();
            }
        });
    }

    fn virtual_camera_registered(&self) -> bool {
        openmix_video::vcam::windows_registration::is_vcam_registered()
    }

    #[cfg(windows)]
    fn register_virtual_camera(&self) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let profiles = [
            PathBuf::from("target/debug"),
            PathBuf::from("target/release"),
        ];
        let dll = exe.parent().map(Path::to_path_buf).into_iter().chain(profiles)
            .map(|dir| dir.join("openmix_vcam.dll"))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| "openmix_vcam.dll was not found next to openmix.exe or in target/debug or target/release".to_owned())?;
        let dll = std::path::absolute(dll).map_err(|error| error.to_string())?;
        openmix_video::vcam::windows_registration::register_vcam_current_user(&dll)
    }

    #[cfg(windows)]
    fn unregister_virtual_camera(&self) -> Result<(), String> {
        openmix_video::vcam::windows_registration::unregister_vcam_current_user()
    }

    fn initial_call_server(&self) -> Option<CallServerConfig> {
        self.initial_call_server.clone()
    }

    fn snapshot(&self) -> Arc<StudioSnapshot> {
        self.gateway.snapshot()
    }
    fn meters(&self) -> Arc<AudioMeterFrame> {
        self.gateway.meters()
    }
    fn auto_switch_runtime(&self) -> Arc<openmix_core::AutoSwitchRuntimeState> {
        self.gateway.auto_switch.load_full()
    }
    fn telemetry(&self) -> TelemetrySnapshot {
        **self.video.telemetry.load()
    }
    fn surface_handles(&self) -> Arc<[SharedTextureHandle]> {
        self.video.surfaces.load().as_ref().clone()
    }

    fn poll_events(&self) -> Vec<StudioEvent> {
        let mut receiver = self.events.lock();
        let mut events = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(event) => events.push(event),
                Err(broadcast::error::TryRecvError::Lagged(_)) => (),
                Err(_) => return events,
            }
        }
    }

    fn poll_notices(&self) -> Vec<UiNotice> {
        std::mem::take(&mut *self.notices.lock())
    }

    fn dispatch_core(&self, command: CoreCommand) -> Result<(), UiDispatchError> {
        self.send(Request::Core(Box::new(command), None))
    }

    fn dispatch_audio(&self, command: AudioCommand) -> Result<(), UiDispatchError> {
        self.send(Request::Audio(command))
    }

    fn dispatch_video(&self, command: VideoCommand) -> Result<(), UiDispatchError> {
        self.send(Request::Video(Box::new(command)))
    }

    fn start_virtual_camera(
        &self,
        config: openmix_video::ExternalOutputConfig,
    ) -> Result<u64, UiDispatchError> {
        use openmix_api::{VirtualCameraConfig, VirtualCameraPixelFormat};
        use openmix_video::PixelFormat;
        let pixel_format = match config.pixel_format {
            PixelFormat::Nv12 => Some(VirtualCameraPixelFormat::Nv12),
            PixelFormat::Yuy2 => Some(VirtualCameraPixelFormat::Yuy2),
            PixelFormat::Bgra8 => Some(VirtualCameraPixelFormat::Bgra8),
            _ => None,
        };
        let id = self.next_vcam_start.fetch_add(1, Ordering::AcqRel) + 1;
        self.send(Request::VirtualCamera(
            VirtualCameraConfig {
                active: Some(true),
                source: Some(config.video_source),
                name: Some(config.device_or_target_name),
                pixel_format,
            },
            None,
            Some(id),
        ))?;
        Ok(id)
    }

    fn poll_vcam_start_outcomes(&self) -> Vec<(u64, Option<openmix_video::ExternalOutputConfig>)> {
        std::mem::take(&mut *self.vcam_start_outcomes.lock())
    }

    fn update_dual_recording(
        &self,
        recording: openmix_video::RecordingConfig,
        dual_recording: Option<openmix_video::RecordingConfig>,
    ) -> Result<(), UiDispatchError> {
        self.send(Request::UpdateDualRecording(Box::new((
            recording,
            dual_recording,
        ))))
    }

    fn update_external_output_live_routing(
        &self,
        video_source: Option<openmix_core::OutputRoutingSource>,
        audio_bus: Option<openmix_core::AudioBusId>,
    ) -> Result<(), UiDispatchError> {
        self.send(Request::ExternalOutput(
            openmix_api::ExternalOutputRequest {
                video_source,
                audio_bus,
                ..Default::default()
            },
            None,
        ))
    }

    fn take_external_output_conflict(&self) -> bool {
        self.external_output_conflict.swap(false, Ordering::AcqRel)
    }

    fn take_invalid_omt_target(&self) -> Option<String> {
        self.invalid_omt_target.lock().take()
    }

    fn open_preset(&self, path: &Path) -> Result<(), UiNotice> {
        let mut guard = self.session_guard();
        guard.outputs = openmix_core::ProtectedOutputs::empty();
        self.submit_session(openmix_ui::SessionAction::Open(path.to_owned()), guard)
    }

    fn fullscreen_closed(&self, index: usize, revision: u64) {
        self.gateway.fullscreen_closed[index]
            .fetch_max(revision, std::sync::atomic::Ordering::Release);
    }

    fn update_output_busy(&self) -> bool {
        self.session_guard().is_protected()
    }

    fn session_guard(&self) -> openmix_ui::GuardStamp {
        self.gateway.session_guard()
    }

    fn submit_session(
        &self,
        action: openmix_ui::SessionAction,
        guard: openmix_ui::GuardStamp,
    ) -> Result<(), UiNotice> {
        let request = if action == openmix_ui::SessionAction::Restore {
            Request::RestoreRecovery(guard)
        } else {
            Request::Session(action, guard)
        };
        self.send(request).map_err(UiNotice::DispatchFailed)
    }

    fn save_preset(&self, path: &Path, name: &str) -> Result<(), UiNotice> {
        self.send(Request::Save(
            path.to_owned(),
            name.to_owned(),
            self.session_guard().preset,
        ))
        .map_err(UiNotice::DispatchFailed)
    }

    fn restore_recovery(&self) -> Result<(), UiNotice> {
        let mut guard = self.session_guard();
        if self.snapshot().preset_dirty {
            return Err(UiNotice::GuardFailed(openmix_ui::GuardFailure::Changed));
        }
        guard.outputs = openmix_core::ProtectedOutputs::empty();
        self.submit_session(openmix_ui::SessionAction::Restore, guard)
    }

    fn discard_recovery(&self) -> Result<(), UiNotice> {
        self.send(Request::DiscardRecovery)
            .map_err(UiNotice::DispatchFailed)
    }

    fn forward_key_event(&self, event: UiKeyEvent) -> ShortcutHandled {
        if self.shortcuts.handle_key(KeyInputEvent {
            modifiers: modifiers(&event),
            key: event.key,
            global: false,
        }) {
            ShortcutHandled::Consumed
        } else {
            ShortcutHandled::Unhandled
        }
    }

    fn request_file_dialog(&self, request: FileDialogRequest) {
        if let Some(ctx) = self.context.lock().clone() {
            use openmix_ui::FileDialogKind as Kind;
            let snapshot = self.snapshot();
            let config = &snapshot.replay.config;
            let directory = match request.kind {
                Kind::SelectReplayCameraDirectory { camera } => {
                    config.storage_directory_for_camera(camera)
                }
                Kind::SelectReplayDirectory | Kind::ExportReplayClip { .. } => {
                    config.storage_directory.trim()
                }
                _ => "",
            };
            let directory = (!directory.is_empty()).then(|| PathBuf::from(directory));
            let receiver = spawn_file_dialog_in(request.clone(), ctx, directory);
            self.dialogs.lock().push((request, receiver));
        }
    }

    fn poll_file_dialog_results(&self) -> Vec<FileDialogResult> {
        let mut completed = Vec::new();
        self.dialogs
            .lock()
            .retain(|(request, dialog)| match dialog.try_recv() {
                Ok(result) => {
                    completed.push(result);
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                // Release the pending request even if the native picker exits early.
                Err(mpsc::TryRecvError::Disconnected) => {
                    completed.push(FileDialogResult {
                        request_id: request.request_id,
                        kind: request.kind.clone(),
                        path: None,
                    });
                    false
                }
            });
        completed
    }

    fn connect_repaint(&self, ctx: &egui::Context) {
        *self.context.lock() = Some(ctx.clone());
    }
    fn output_config(&self) -> Option<OutputSinkConfig> {
        Some((**self.gateway.outputs.load()).clone())
    }
    fn output_stats(&self, channel: u8) -> Option<StreamStats> {
        self.stats
            .load()
            .streams
            .get(usize::from(channel.checked_sub(1)?))
            .cloned()
    }
    fn screen_sources(&self) -> Arc<openmix_ui::ScreenSources> {
        self.screens.load_full()
    }

    fn capture_device_list(&self) -> Arc<Vec<CaptureDeviceOption>> {
        self.devices.load_full()
    }

    fn capture_devices(&self) -> Vec<CaptureDeviceOption> {
        (**self.devices.load()).clone()
    }

    fn shortcut_rules(&self) -> Vec<ShortcutRule> {
        self.snapshot()
            .automation
            .shortcuts
            .iter()
            .filter_map(|rule| {
                let input = match rule.action.target {
                    Some(InputTarget::Id(id)) => Some(id),
                    _ => None,
                };
                let trigger = match &rule.trigger {
                    openmix_core::PersistedTriggerSource::Keyboard {
                        key,
                        modifiers,
                        global: false,
                    } => RuleTrigger::Keyboard(UiKeyEvent {
                        key: key.clone(),
                        ctrl: modifiers.ctrl,
                        alt: modifiers.alt,
                        shift: modifiers.shift,
                        meta: modifiers.meta,
                    }),
                    openmix_core::PersistedTriggerSource::InputEvent { kind, .. } => {
                        RuleTrigger::Activator(match kind {
                            openmix_core::PersistedInputTriggerKind::OnTransitionIn => {
                                ActivatorEvent::OnTransitionIn
                            }
                            openmix_core::PersistedInputTriggerKind::OnTransitionOut => {
                                ActivatorEvent::OnTransitionOut
                            }
                            openmix_core::PersistedInputTriggerKind::OnCompletion => {
                                ActivatorEvent::OnCompletion
                            }
                            openmix_core::PersistedInputTriggerKind::OnOverlayIn => {
                                ActivatorEvent::OnOverlayIn
                            }
                            openmix_core::PersistedInputTriggerKind::OnOverlayOut => {
                                ActivatorEvent::OnOverlayOut
                            }
                            _ => return None,
                        })
                    }
                    _ => return None,
                };
                Some(ShortcutRule {
                    id: Some(rule.id),
                    enabled: rule.enabled,
                    trigger,
                    function: rule.action.function.clone(),
                    input,
                    value: rule.action.value.clone(),
                    duration_ms: rule.action.duration_ms,
                    delay_ms: rule.action.delay_ms,
                    mix: rule.action.mix,
                })
            })
            .collect()
    }

    fn apply_shortcut_edit(&self, edit: ShortcutEdit) -> Result<(), UiNotice> {
        let cmd = match edit {
            ShortcutEdit::Remove(id) => CoreCommand::RemoveAutomationShortcut { id },
            ShortcutEdit::Upsert(rule) => {
                let id = rule.id.unwrap_or_else(Uuid::new_v4);
                let trigger = match rule.trigger {
                    RuleTrigger::Keyboard(event) => {
                        openmix_core::PersistedTriggerSource::Keyboard {
                            modifiers: openmix_core::PersistedKeyModifiers {
                                ctrl: event.ctrl,
                                alt: event.alt,
                                shift: event.shift,
                                meta: event.meta,
                            },
                            key: event.key,
                            global: false,
                        }
                    }
                    RuleTrigger::Activator(event) => {
                        openmix_core::PersistedTriggerSource::InputEvent {
                            input: rule.input.ok_or_else(|| {
                                UiNotice::FileIoError("Select a trigger input".into())
                            })?,
                            kind: match event {
                                ActivatorEvent::OnTransitionIn => {
                                    openmix_core::PersistedInputTriggerKind::OnTransitionIn
                                }
                                ActivatorEvent::OnTransitionOut => {
                                    openmix_core::PersistedInputTriggerKind::OnTransitionOut
                                }
                                ActivatorEvent::OnCompletion => {
                                    openmix_core::PersistedInputTriggerKind::OnCompletion
                                }
                                ActivatorEvent::OnOverlayIn => {
                                    openmix_core::PersistedInputTriggerKind::OnOverlayIn
                                }
                                ActivatorEvent::OnOverlayOut => {
                                    openmix_core::PersistedInputTriggerKind::OnOverlayOut
                                }
                            },
                        }
                    }
                };
                CoreCommand::UpsertAutomationShortcut {
                    rule: openmix_core::PersistedShortcutRule {
                        id,
                        title: rule.function.clone(),
                        enabled: rule.enabled,
                        trigger,
                        action: openmix_core::PersistedShortcutAction {
                            function: rule.function,
                            target: rule.input.map(InputTarget::Id),
                            value: rule.value,
                            duration_ms: rule.duration_ms,
                            delay_ms: rule.delay_ms,
                            mix: rule.mix,
                            selected_name: None,
                            selected_index: None,
                            channel: None,
                        },
                    },
                }
            }
        };
        self.apply_automation_command(cmd)
    }

    fn apply_automation_command(&self, command: CoreCommand) -> Result<(), UiNotice> {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        self.send(Request::Core(Box::new(command), Some(tx)))
            .map_err(UiNotice::DispatchFailed)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let result = loop {
            match rx.try_recv() {
                Ok(res) => break res,
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    return Err(UiNotice::DispatchFailed(UiDispatchError::Disconnected));
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(UiNotice::FileIoError(
                            "Timed out waiting for automation command acknowledgement".into(),
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        };
        match result {
            Ok(_) => {
                let snap = self.snapshot();
                self.shortcuts.sync_from_automation(
                    &snap.automation,
                    snap.session_revision,
                    snap.revision,
                    false,
                );
                Ok(())
            }
            Err(ApiDispatchError::Core(openmix_core::CoreError::Conflict(_))) => {
                Err(UiNotice::ConfigHistoryConflict)
            }
            Err(err) => Err(UiNotice::FileIoError(err.to_string())),
        }
    }

    fn macro_runtime(&self) -> MacroRuntimeView {
        let status = self.shortcuts.macro_runtime_status();
        MacroRuntimeView {
            running_macro_ids: status.running_macro_ids,
            active_run_count: status.active_run_count,
            total_runs: status.total_runs,
            last_error: status.last_completed.and_then(|o| o.error),
        }
    }

    fn run_macro(&self, id: Uuid) -> Result<(), UiNotice> {
        let snap = self.snapshot();
        self.shortcuts.sync_from_automation(
            &snap.automation,
            snap.session_revision,
            snap.revision,
            false,
        );
        self.shortcuts
            .run_macro(id)
            .map_err(|err| UiNotice::FileIoError(err.to_string()))
    }

    fn stop_macro(&self, id: Uuid) {
        let _ = self.shortcuts.stop_macro(id);
    }

    fn stop_all_macros(&self) {
        let _ = self.shortcuts.stop_all_macros();
    }

    fn midi_osc_status(&self) -> MidiOscStatusView {
        let inv = self.shortcuts.midi_devices();
        let apply = self.shortcuts.backend_apply_status();
        let last_midi = self
            .shortcuts
            .last_midi_inbound()
            .map(|ev| MidiInboundView {
                seq: ev.seq,
                device: ev.device,
                channel: ev.channel,
                kind: ev.kind.into(),
                number: ev.number,
                value: ev.value,
            });
        let last_osc = self.shortcuts.last_osc_inbound().map(|ev| OscInboundView {
            seq: ev.seq,
            source: ev.source,
            address: ev.address,
            value_display: ev.value.map(|v| format!("{v:.3}")),
        });
        MidiOscStatusView {
            midi_devices: MidiDeviceInventoryView {
                available: inv.available,
                inputs: inv.inputs,
                outputs: inv.outputs,
                error: inv.error,
            },
            osc_bound_addr: self.shortcuts.osc_bound_addr().map(|a| a.to_string()),
            last_midi,
            last_osc,
            desired_revision: apply.desired_revision,
            applied_revision: apply.applied_revision,
            osc_error: apply.osc_error,
            midi_error: apply.midi_error,
        }
    }

    fn rescan_midi(&self) -> MidiDeviceInventoryView {
        let inv = self.shortcuts.rescan_midi();
        MidiDeviceInventoryView {
            available: inv.available,
            inputs: inv.inputs,
            outputs: inv.outputs,
            error: inv.error,
        }
    }

    fn function_names(&self) -> Vec<String> {
        openmix_api::functions::function_catalog()
            .iter()
            .map(|entry| entry.name.to_owned())
            .collect()
    }

    fn initial_preset_name(&self) -> Option<String> {
        self.gateway.preset_name()
    }

    fn initial_preset_path(&self) -> Option<PathBuf> {
        self.initial_preset_path.clone()
    }
}

fn modifiers(event: &UiKeyEvent) -> KeyModifiers {
    KeyModifiers {
        ctrl: event.ctrl,
        alt: event.alt,
        shift: event.shift,
        meta: event.meta,
    }
}
