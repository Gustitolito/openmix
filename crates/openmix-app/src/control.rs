mod recovery;

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use openmix_api::{
    ApiDispatchError, ApiError, BoxFuture, CallControlAction, CommandSink, DispatchResult,
    ExternalOutputRequest, ExternalOutputStatus, ReplayControlAction, VirtualCameraConfig,
    VirtualCameraStatus,
};
use openmix_audio::AudioCommand;
use openmix_core::{
    AudioMeterFrame, CommandOutcome, CoreCommand, InputId, InputSourceConfig, MixId, StudioEngine,
    StudioEvent, StudioPreset, StudioSnapshot, StudioStore, TestPatternKind, deserialize_preset,
    serialize_preset,
};
use openmix_ui::{CaptureDeviceOption, GuardStamp, SessionAction, UiNotice};
use openmix_video::{
    CallServerConfig, CoreCommandSender, VideoCommand, VideoEngine, VideoError, VideoEvent,
    VideoTelemetrySnapshot,
};
use parking_lot::Mutex;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    AppConfig, AppError, AppUiBackend, audio::AudioBridge, preset_format, video::VideoBridge,
};

use openmix_recovery::MAX_PRESET_BYTES;
type JpegFrame = (u64, Arc<[u8]>);

mod safety;
use safety::{OutputGuard, Replacement, SessionWork};

#[derive(Debug)]
pub(crate) enum Request {
    VirtualCamera(
        VirtualCameraConfig,
        Option<oneshot::Sender<Result<(), ApiError>>>,
        Option<u64>,
    ),
    ExternalOutput(
        ExternalOutputRequest,
        Option<oneshot::Sender<Result<(), ApiError>>>,
    ),
    Core(Box<CoreCommand>, Option<oneshot::Sender<DispatchResult>>),
    Audio(AudioCommand),
    Video(Box<VideoCommand>),
    UpdateDualRecording(
        Box<(
            openmix_video::RecordingConfig,
            Option<openmix_video::RecordingConfig>,
        )>,
    ),
    Session(SessionAction, GuardStamp),
    RestoreRecovery(GuardStamp),
    Save(PathBuf, String, u64),
    DiscardRecovery,
    RefreshPreflight,
    Relink {
        generation: u64,
        deadline: std::time::Instant,
        edits: Vec<openmix_core::preflight::RelinkEdit>,
    },
}

pub(crate) type QueuedRequest = (u64, Request, Option<u64>);

#[derive(Debug)]
pub(crate) struct Gateway {
    pub(crate) camera: Arc<openmix_video::NativeVirtualCameraBackend>,
    pub(crate) store: StudioStore,
    pub(crate) outputs: arc_swap::ArcSwap<openmix_video::OutputSinkConfig>,
    /// Live voice auto-switch telemetry, published every tick without touching the revision.
    pub(crate) auto_switch: arc_swap::ArcSwap<openmix_core::AutoSwitchRuntimeState>,
    pub(crate) preflight: crate::preflight::Preflight,
    plugins: watch::Sender<Arc<openmix_video::PluginStatus>>,
    cameras: watch::Sender<Arc<Vec<openmix_video::DiscoveredPtzCamera>>>,
    jpeg: Arc<tokio::sync::Mutex<Option<JpegFrame>>>,
    commands: mpsc::Sender<QueuedRequest>,
    recovery_epoch: AtomicU64,
    pub(crate) deliberate_exit: AtomicBool,
    pub(crate) fullscreen_closed: [AtomicU64; 2],
    interactive: bool,
    events: broadcast::Sender<StudioEvent>,
    preset_name: Mutex<Option<String>>,
    ticks: watch::Sender<u64>,
    guard: Mutex<OutputGuard>,
}

impl Gateway {
    pub(crate) fn new(
        snapshot: StudioSnapshot,
        name: Option<String>,
        config: &AppConfig,
        interactive: bool,
    ) -> (Arc<Self>, mpsc::Receiver<QueuedRequest>) {
        let (commands, receiver) = mpsc::channel(256);
        let (events, _) = broadcast::channel(256);
        let (ticks, _) = watch::channel(0);
        (
            Arc::new(Self {
                camera: Arc::new(config.virtual_camera_namespace.clone().map_or_else(
                    openmix_video::NativeVirtualCameraBackend::default,
                    openmix_video::NativeVirtualCameraBackend::named,
                )),
                outputs: arc_swap::ArcSwap::from_pointee(config.outputs.clone()),
                auto_switch: arc_swap::ArcSwap::from_pointee(
                    openmix_core::AutoSwitchRuntimeState::default(),
                ),
                preflight: crate::preflight::Preflight::default(),
                plugins: watch::Sender::new(Arc::default()),
                cameras: watch::Sender::new(Arc::default()),
                jpeg: Arc::default(),
                guard: Mutex::new(OutputGuard::new(&snapshot)),
                store: StudioStore::new(snapshot),
                commands,
                recovery_epoch: AtomicU64::new(0),
                deliberate_exit: AtomicBool::new(false),
                fullscreen_closed: std::array::from_fn(|_| {
                    AtomicU64::new(if interactive { 0 } else { u64::MAX })
                }),
                interactive,
                events,
                preset_name: Mutex::new(name),
                ticks,
            }),
            receiver,
        )
    }

    pub(crate) fn send(&self, request: Request) -> Result<(), ApiDispatchError> {
        self.send_in_session(request, openmix_api::engine::trigger_session())
    }

    fn is_current(&self, epoch: u64, source_session: Option<u64>, state: &StudioSnapshot) -> bool {
        epoch == self.recovery_epoch.load(Ordering::Acquire)
            && source_session.is_none_or(|session| session == state.session_revision)
    }

    fn send_in_session(
        &self,
        request: Request,
        source_session: Option<u64>,
    ) -> Result<(), ApiDispatchError> {
        let epoch = self.recovery_epoch.load(Ordering::Acquire);
        if source_session.is_some_and(|session| session != self.snapshot().session_revision) {
            return Err(ApiDispatchError::Closed);
        }
        let slot = self.commands.try_reserve().map_err(|error| match error {
            mpsc::error::TrySendError::Full(()) => ApiDispatchError::QueueFull,
            mpsc::error::TrySendError::Closed(()) => ApiDispatchError::Closed,
        })?;
        let flags = request.output_flags();
        self.guard.lock().enqueue(flags)?;
        slot.send((epoch, request, source_session));
        Ok(())
    }
}

async fn next_scan<T: Clone>(mut receiver: watch::Receiver<Arc<T>>) -> Result<T, ApiError> {
    tokio::time::timeout(Duration::from_secs(10), receiver.changed())
        .await
        .map_err(|_| ApiDispatchError::Timeout)?
        .map_err(|_| ApiDispatchError::Closed)?;
    Ok(receiver.borrow().as_ref().clone())
}

impl CommandSink for Gateway {
    fn reset_loudness(&self) -> Result<(), ApiError> {
        self.send(Request::Audio(AudioCommand::ResetLoudness))?;
        Ok(())
    }
    fn preflight(&self) -> openmix_core::preflight::Assessment {
        self.preflight.assessment()
    }

    fn dispatch_ecosystem_action(&self, action: VideoCommand) -> Result<(), ApiError> {
        self.send(Request::Video(Box::new(action)))?;
        Ok(())
    }

    fn discovered_ptz_cameras(&self) -> Vec<openmix_video::DiscoveredPtzCamera> {
        self.cameras.borrow().as_ref().clone()
    }

    fn discover_ptz_cameras(
        &self,
    ) -> BoxFuture<'_, Result<Vec<openmix_video::DiscoveredPtzCamera>, ApiError>> {
        Box::pin(async {
            let receiver = self.cameras.subscribe();
            self.dispatch_ecosystem_action(VideoCommand::DiscoverPtzCameras)?;
            next_scan(receiver).await
        })
    }

    fn plugin_status(&self) -> openmix_video::PluginStatus {
        self.plugins.borrow().as_ref().clone()
    }

    fn rescan_plugins(&self) -> BoxFuture<'_, Result<openmix_video::PluginStatus, ApiError>> {
        Box::pin(async {
            let receiver = self.plugins.subscribe();
            self.dispatch_ecosystem_action(VideoCommand::RescanPlugins)?;
            next_scan(receiver).await
        })
    }

    fn audio_applications(&self) -> BoxFuture<'_, Vec<openmix_audio::AudioApplicationInfo>> {
        Box::pin(async {
            tokio::task::spawn_blocking(openmix_audio::enumerate_audio_applications)
                .await
                .unwrap_or_default()
        })
    }

    fn virtual_camera_status(&self) -> VirtualCameraStatus {
        let studio = self.snapshot();
        let state = &studio.outputs.external;
        let runtime = self.camera.snapshot();
        let active = state.active
            && self.outputs.load().external.backend
                == openmix_video::ExternalOutputBackendKind::VirtualCamera;
        VirtualCameraStatus {
            active,
            source: state.source,
            name: state.virtual_camera_name.clone(),
            backend: if runtime.active && active {
                if cfg!(windows) {
                    "windows-shm-dshow"
                } else {
                    "linux-shm-v4l2"
                }
                .into()
            } else {
                String::new()
            },
            frames_sent: if active { runtime.frames_sent } else { 0 },
            vcam_registered: openmix_video::vcam::windows_registration::is_vcam_registered(),
            last_error: if active {
                runtime.last_error.or_else(|| state.last_error.clone())
            } else {
                None
            },
        }
    }

    fn virtual_camera_latest_jpeg(
        &self,
        after: Option<u64>,
    ) -> BoxFuture<'_, Option<(u64, Arc<[u8]>)>> {
        Box::pin(async move {
            let mut cached = self.jpeg.clone().lock_owned().await;
            let sequence = self.camera.latest_frame_sequence()?;
            if Some(sequence) == after {
                return None;
            }
            if let Some(frame) = cached.as_ref().filter(|(cached, _)| *cached == sequence) {
                return Some(frame.clone());
            }
            // Keep the encoding slot occupied even if the client disconnects mid-frame.
            let camera = self.camera.clone();
            tokio::task::spawn_blocking(move || {
                *cached = camera.latest_jpeg_frame_after(after);
                cached.clone()
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn configure_virtual_camera(
        &self,
        config: VirtualCameraConfig,
    ) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async move {
            let (reply, receive) = oneshot::channel();
            self.send(Request::VirtualCamera(config, Some(reply), None))?;
            tokio::time::timeout(Duration::from_secs(2), receive)
                .await
                .map_err(|_| ApiDispatchError::Timeout)?
                .map_err(|_| ApiDispatchError::Closed)?
        })
    }

    fn external_output_status(&self) -> ExternalOutputStatus {
        ExternalOutputStatus::new(
            &self.outputs.load().external,
            &self.snapshot().outputs.external,
        )
    }

    fn configure_external_output(
        &self,
        request: ExternalOutputRequest,
    ) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async move {
            let (reply, receive) = oneshot::channel();
            self.send(Request::ExternalOutput(request, Some(reply)))?;
            tokio::time::timeout(Duration::from_secs(2), receive)
                .await
                .map_err(|_| ApiDispatchError::Timeout)?
                .map_err(|_| ApiDispatchError::Closed)?
        })
    }

    fn dispatch(&self, command: CoreCommand) -> BoxFuture<'_, DispatchResult> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            self.send(Request::Core(Box::new(command), Some(reply)))?;
            tokio::time::timeout(Duration::from_secs(2), result)
                .await
                .map_err(|_| ApiDispatchError::Timeout)?
                .map_err(|_| ApiDispatchError::Closed)?
        })
    }

    fn dispatch_call_action(&self, action: CallControlAction) -> Result<(), ApiDispatchError> {
        let command = match action {
            CallControlAction::ConfigureServer {
                server_url,
                host_api_key,
            } => VideoCommand::UpdateCallServerConfig {
                config: CallServerConfig {
                    server_url,
                    host_api_key,
                },
            },
            CallControlAction::RotateInvite { id } => VideoCommand::RotateCallInvite { id },
            CallControlAction::KickGuest { id } => VideoCommand::KickCallGuest { id },
            CallControlAction::SendCue { id, text } => VideoCommand::SendCallCue { id, text },
        };
        self.send(Request::Video(Box::new(command)))
    }

    fn dispatch_replay_action(&self, action: ReplayControlAction) -> Result<(), ApiError> {
        let ReplayControlAction::ExportClip {
            event_id,
            camera,
            speed,
            output_path,
        } = action;
        self.send(Request::Video(Box::new(VideoCommand::ExportReplayClip {
            event_id,
            camera,
            speed,
            output_path,
        })))?;
        Ok(())
    }

    fn snapshot(&self) -> Arc<StudioSnapshot> {
        self.store.load_snapshot()
    }
    fn meters(&self) -> Arc<AudioMeterFrame> {
        self.store.load_meters()
    }
    fn auto_switch_runtime(&self) -> Arc<openmix_core::AutoSwitchRuntimeState> {
        self.auto_switch.load_full()
    }
    fn subscribe_events(&self) -> broadcast::Receiver<StudioEvent> {
        self.events.subscribe()
    }
    fn preset_name(&self) -> Option<String> {
        self.preset_name.lock().clone()
    }
}

impl CoreCommandSender for Gateway {
    fn try_send_core_in_session(
        &self,
        session_revision: u64,
        command: CoreCommand,
    ) -> Result<(), VideoError> {
        self.send_in_session(
            Request::Core(Box::new(command), None),
            Some(session_revision),
        )
        .map_err(|_| VideoError::EngineDisconnected)
    }

    fn try_send_core(&self, command: CoreCommand) -> Result<(), VideoError> {
        if let CoreCommand::Tick { dt_us } = command {
            // Preserve elapsed time even if the control or render worker misses a frame.
            self.ticks
                .send_modify(|total| *total = total.saturating_add(dt_us));
            return Ok(());
        }
        self.send(Request::Core(Box::new(command), None))
            .map_err(|_| VideoError::EngineDisconnected)
    }
}

pub(crate) struct Actor {
    session: SessionWork,
    recovery: recovery::State,
    engine: StudioEngine,
    audio: Arc<AudioBridge>,
    video: VideoEngine,
    gateway: Arc<Gateway>,
    ui: Arc<AppUiBackend>,
    render: watch::Sender<Option<(u64, Arc<VideoTelemetrySnapshot>)>>,
}

impl Actor {
    pub(crate) fn new(
        engine: StudioEngine,
        audio: Arc<AudioBridge>,
        gateway: Arc<Gateway>,
        bridge: Arc<VideoBridge>,
        ui: Arc<AppUiBackend>,
        render: watch::Sender<Option<(u64, Arc<VideoTelemetrySnapshot>)>>,
        config: &AppConfig,
    ) -> Result<Self, VideoError> {
        audio.sync_captures(&gateway.snapshot());
        let mut video = VideoEngine::builder()
            .with_external_output_backend(gateway.camera.clone())
            .with_audio_bridge(audio.clone())
            .with_reference_clock(audio.clone())
            .with_compositor_sink(bridge.clone())
            .with_compositor_output_tap(bridge)
            .with_core_sender(gateway.clone());
        if let Some(call_server) = &config.call_server {
            video = video.with_call_server_config(call_server.clone());
        }
        let video = video.build(gateway.snapshot(), config.outputs.clone())?;
        gateway.guard.lock().stamp.preset = engine.preset_revision();
        gateway.plugins.send_replace(video.plugin_status());
        gateway.cameras.send_replace(video.ptz_discovery_snapshot());
        Ok(Self {
            session: SessionWork::default(),
            recovery: recovery::State::new(config, gateway.interactive, engine.preset_revision()),
            engine,
            audio,
            video,
            gateway,
            ui,
            render,
        })
    }

    pub(crate) async fn run(
        mut self,
        mut commands: mpsc::Receiver<QueuedRequest>,
        stop: CancellationToken,
    ) {
        self.refresh_preflight();
        let mut ticks = self.gateway.ticks.subscribe();
        let mut previous_us = 0;
        let mut session_poll = tokio::time::interval(Duration::from_millis(20));
        session_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                _ = session_poll.tick() => {
                    self.poll_recovery();
                    self.poll_session().await;
                },
                result = ticks.changed() => {
                    if result.is_err() { break; }
                    let now_us = *ticks.borrow_and_update();
                    self.tick(now_us - previous_us, now_us);
                    previous_us = now_us;
                }
                request = commands.recv() => {
                    let Some((epoch, request, source_session)) = request else { break; };
                    let flags = request.output_flags();
                    if self.gateway.is_current(epoch, source_session, self.engine.state()) {
                        self.request(request);
                    } else {
                        self.reject_stale(request);
                    }
                    self.gateway.finish_output_request(flags);
                }
            }
        }
        commands.close();
        // Join the coordinator and all source/output workers before the audio bridge is released.
        self.video.shutdown();
        drop(self.audio);
        // Only the acknowledged desktop close resolves this production. An
        // external window teardown must not retire an unresolved session.
        let deliberate = self.gateway.deliberate_exit.load(Ordering::Acquire)
            && (!self.gateway.interactive || self.gateway.guard.lock().closing);
        if !self.recovery.worker.close(deliberate) {
            tracing::warn!("Recovery worker did not finish before shutdown");
        }
    }

    fn tick(&mut self, dt_us: u64, media_us: u64) {
        let outcome = self.engine.tick(Duration::from_micros(dt_us));
        self.publish(&outcome);
        self.observe_edits();
        // One meter read feeds both the exported frame and the voice director.
        let (frame, samples) = self.audio.read_meters_and_auto_switch();
        self.gateway.store.publish_meters(Arc::new(frame));
        if let Some(outcome) = self.engine.step_auto_switch(&samples, dt_us) {
            self.publish(&outcome);
        }
        self.gateway
            .auto_switch
            .store(Arc::new(self.engine.auto_switch_runtime().clone()));
        self.render
            .send_replace(Some((media_us, self.video.telemetry())));
        self.ui.stats.store(self.video.telemetry());
        let plugins = self.video.plugin_status();
        let cameras = self.video.ptz_discovery_snapshot();
        if !Arc::ptr_eq(&plugins, &self.gateway.plugins.borrow()) {
            // Plugin availability feeds the MediaPluginUnavailable checks.
            self.gateway.preflight.invalidate();
            self.gateway.plugins.send_replace(plugins);
        }
        if !Arc::ptr_eq(&cameras, &self.gateway.cameras.borrow()) {
            self.gateway.cameras.send_replace(cameras);
        }
        for event in self.video.poll_events() {
            match event {
                VideoEvent::DevicesEnumerated {
                    capture_devices, ..
                } => {
                    let devices = capture_devices
                        .into_iter()
                        .map(|device| CaptureDeviceOption {
                            id: device.device_id,
                            label: device.display_name,
                            audio: false,
                            formats: device.formats,
                        })
                        .collect();
                    self.ui.devices.store(Arc::new(devices));
                }
                VideoEvent::ScreenSourcesEnumerated { displays, windows } => {
                    self.ui
                        .screens
                        .store(Arc::new(openmix_ui::ScreenSources { displays, windows }));
                }
                VideoEvent::ReplayExportFinished { event_id, path } => {
                    self.ui
                        .notice(UiNotice::ReplayExportFinished { event_id, path });
                }
                VideoEvent::ReplayExportFailed { event_id, reason } => {
                    self.ui
                        .notice(UiNotice::ReplayExportFailed { event_id, reason });
                }
                _ => tracing::debug!(?event, "Video engine event"),
            }
        }
    }

    fn apply(&mut self, command: CoreCommand) -> DispatchResult {
        self.check_protected_command(&command)?;
        let name = match &command {
            CoreCommand::LoadPreset { preset } => Some(Some(preset.metadata.name.clone())),
            CoreCommand::ResetStudio => Some(None),
            _ => None,
        };
        let outcome = self.engine.apply(command)?;
        if let Some(name) = name {
            *self.gateway.preset_name.lock() = name;
            self.gateway.preflight.invalidate();
        }
        self.publish(&outcome);
        self.observe_edits();
        Ok(outcome)
    }

    fn publish(&self, outcome: &CommandOutcome) {
        if let Err(error) = self.audio.apply(&outcome.audio_deltas) {
            tracing::error!(%error, "Could not apply studio audio controls");
        }
        let previous = self.gateway.snapshot();
        if previous.revision != outcome.revision {
            let snapshot = Arc::new(self.engine.snapshot());
            if crate::preflight::inputs_changed(&previous, &snapshot) {
                self.gateway.preflight.invalidate();
            }
            self.audio.sync_captures(&snapshot);
            {
                // A reader of the new consent stamp must see the matching dirty state.
                let mut guard = self.gateway.guard.lock();
                guard.publish(&snapshot, self.engine.preset_revision(), &previous);
                self.gateway.store.publish_snapshot(snapshot.clone());
            }
            let _ = self.video.notify_snapshot(snapshot);
        }
        for event in &outcome.events {
            let _ = self.gateway.events.send(event.clone());
        }
        if !outcome.events.is_empty() {
            self.ui.repaint();
        }
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::RefreshPreflight => self.refresh_preflight(),
            Request::Relink {
                generation,
                deadline,
                edits,
            } => {
                let result = self.apply_relink(generation, deadline, &edits);
                self.gateway.preflight.finish_relink(deadline, result);
                if result.is_ok() {
                    self.refresh_preflight();
                }
                self.ui.repaint();
            }
            Request::Core(command, reply) => {
                if reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
                    return;
                }
                let result = self.apply(*command);
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                } else if let Err(error) = result {
                    if let ApiDispatchError::Core(reason) = &error {
                        match reason {
                            openmix_core::CoreError::Conflict(_) => {
                                self.ui.notice(UiNotice::ConfigHistoryConflict);
                            }
                            openmix_core::CoreError::ProtectedInput => self
                                .ui
                                .notice(UiNotice::GuardFailed(openmix_ui::GuardFailure::Remove)),
                            openmix_core::CoreError::ProtectedOutput => self
                                .ui
                                .notice(UiNotice::GuardFailed(openmix_ui::GuardFailure::Changed)),
                            _ => {}
                        }
                    }
                    tracing::debug!(%error, "Studio command rejected");
                }
            }
            Request::Audio(command) => {
                if let Err(error) = self.audio.dispatch(command) {
                    self.ui.notice(UiNotice::FileIoError(error.to_string()));
                }
            }
            Request::Video(command) => {
                self.handle_ui_video_command(*command);
            }
            Request::UpdateDualRecording(recording) => {
                let (primary, dual) = *recording;
                self.update_dual_recording(primary, dual);
            }
            Request::VirtualCamera(config, reply, confirm_id) => {
                if !reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
                    let result = self.configure_virtual_camera(config);
                    if let Some(id) = confirm_id {
                        let confirmed = result.is_ok().then(|| {
                            let mut ext = self.gateway.outputs.load().external.clone();
                            ext.video_source = self.engine.state().outputs.external.source;
                            ext.device_or_target_name.clone_from(
                                &self.engine.state().outputs.external.virtual_camera_name,
                            );
                            ext
                        });
                        self.ui.record_vcam_start_outcome(id, confirmed);
                    }
                    self.finish_output_api_request(reply, result);
                }
            }
            Request::ExternalOutput(request, reply) => {
                if !reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
                    let result = self.configure_external_output(&request);
                    self.finish_output_api_request(reply, result);
                }
            }
            Request::Session(action, guard) => match action {
                SessionAction::New => self.begin_replacement(Replacement::New, guard),
                SessionAction::Close => self.begin_replacement(Replacement::Close, guard),
                SessionAction::Open(path) => self.read_candidate(path, guard),
                SessionAction::Restore => unreachable!("recovery uses its own request"),
            },
            Request::RestoreRecovery(guard) => {
                if let Some(preset) = self.recovery_preset() {
                    self.begin_replacement(Replacement::Restore(Box::new(preset)), guard);
                } else {
                    self.recovery_failed();
                }
            }
            Request::Save(path, name, preset) => self.save_session(path, name, preset),
            Request::DiscardRecovery => self.discard_recovery(),
        }
    }

    fn sync_authoritative_external(&self, external: &mut openmix_video::ExternalOutputConfig) {
        let state = &self.engine.state().outputs.external;
        external.video_source = state.source;
        if external.backend == openmix_video::ExternalOutputBackendKind::VirtualCamera {
            external
                .device_or_target_name
                .clone_from(&state.virtual_camera_name);
        }
    }

    fn update_dual_recording(
        &self,
        primary: openmix_video::RecordingConfig,
        dual: Option<openmix_video::RecordingConfig>,
    ) {
        let mut config = (*self.gateway.outputs.load_full()).clone();
        self.sync_authoritative_external(&mut config.external);
        config.recording = primary;
        config.dual_recording = dual;
        if let Err(error) = self.dispatch_video(VideoCommand::UpdateOutputConfig { config }) {
            self.ui.notice(UiNotice::FileIoError(error.to_string()));
        }
    }

    fn finish_output_api_request(
        &self,
        reply: Option<oneshot::Sender<Result<(), ApiError>>>,
        result: Result<(), ApiError>,
    ) {
        if let Some(reply) = reply {
            let _ = reply.send(result);
        } else if let Err(error) = result {
            match error {
                ApiError::Dispatch(ApiDispatchError::Core(openmix_core::CoreError::Conflict(
                    _,
                ))) => self.ui.external_output_conflict(),
                other => self.ui.notice(UiNotice::FileIoError(other.to_string())),
            }
        }
    }

    fn refresh_preflight(&self) {
        self.gateway.preflight.refresh(
            self.gateway.snapshot(),
            self.gateway.outputs.load_full(),
            self.audio.clone(),
            self.gateway.plugins.borrow().clone(),
        );
    }

    fn apply_relink(
        &mut self,
        generation: u64,
        deadline: std::time::Instant,
        edits: &[openmix_core::preflight::RelinkEdit],
    ) -> Result<(), openmix_core::preflight::RelinkError> {
        use openmix_core::preflight::RelinkError;
        if std::time::Instant::now() >= deadline {
            return Err(RelinkError::TimedOut);
        }
        if !self.gateway.preflight.is_current(generation, deadline) {
            return Err(RelinkError::Stale);
        }
        let mut checked = std::collections::BTreeSet::new();
        for edit in edits {
            if checked.insert(edit.target.input)
                && let Some(route) = self.protected_input_route(edit.target.input)
            {
                return Err(RelinkError::Protected(route));
            }
        }
        let outcome = self.engine.relink_media(edits)?;
        self.publish(&outcome);
        self.observe_edits();
        Ok(())
    }

    fn configure_virtual_camera(&mut self, config: VirtualCameraConfig) -> Result<(), ApiError> {
        if let Some(openmix_core::OutputRoutingSource::Input(id)) = config.source
            && self.engine.state().input_by_id(id).is_none()
        {
            return Err(ApiError::InputNotFound(id.to_string()));
        }
        if config
            .name
            .as_ref()
            .is_some_and(|name| name.trim().is_empty() || name.chars().any(char::is_control))
        {
            return Err(ApiError::BadRequest("invalid virtual camera name".into()));
        }
        let mut external = self.gateway.outputs.load().external.clone();
        let camera = openmix_video::ExternalOutputBackendKind::VirtualCamera;
        let config_changed =
            config.source.is_some() || config.name.is_some() || config.pixel_format.is_some();
        if !config_changed
            && (config.active.is_none()
                || (config.active == Some(false) && external.backend != camera))
        {
            return Ok(());
        }
        // The camera endpoint must never silently tear down a live output.
        if self.engine.state().outputs.external.active && config.active != Some(false) {
            let live_name = self
                .engine
                .state()
                .outputs
                .external
                .virtual_camera_name
                .trim();
            let name_changed = config
                .name
                .as_deref()
                .is_some_and(|name| name.trim() != live_name);
            let format_changed = config.pixel_format.is_some_and(|format| {
                openmix_video::PixelFormat::from(format) != external.pixel_format
            });
            if external.backend != camera || name_changed || format_changed {
                return Err(ApiError::Dispatch(ApiDispatchError::Core(
                    openmix_core::CoreError::Conflict(
                        "stop the external output before switching or reconfiguring the virtual camera"
                            .into(),
                    ),
                )));
            }
        }
        external.backend = camera;
        external.video_source = self.engine.state().outputs.external.source;
        if let Some(format) = config.pixel_format {
            external.pixel_format = format.into();
        }
        if let Some(source) = config.source {
            external.video_source = source;
        }
        let next_name =
            if self.engine.state().outputs.external.active && config.active != Some(false) {
                None
            } else {
                config.name
            };
        if let Some(name) = &next_name {
            external.device_or_target_name.clone_from(name);
        }
        self.dispatch_video(VideoCommand::UpdateExternalOutputConfig { config: external })
            .map_err(|_| ApiDispatchError::Closed)?;
        if let Some(source) = config.source {
            self.apply(CoreCommand::SetExternalOutputSource { source })?;
        }
        if let Some(name) = next_name {
            self.apply(CoreCommand::SetVirtualCameraName { name })?;
        }
        if let Some(active) = config.active {
            self.apply(CoreCommand::SetExternalOutput { active })?;
        }
        Ok(())
    }

    /// Applies an API external output profile, then starts or stops the output.
    fn configure_external_output(
        &mut self,
        request: &ExternalOutputRequest,
    ) -> Result<(), ApiError> {
        if let Some(openmix_core::OutputRoutingSource::Input(id)) = request.video_source
            && self.engine.state().input_by_id(id).is_none()
        {
            return Err(ApiError::InputNotFound(id.to_string()));
        }
        if request.target_name.as_ref().is_some_and(|name| {
            name.trim().is_empty() || name.len() > 255 || name.chars().any(char::is_control)
        }) {
            return Err(ApiError::BadRequest("invalid output target name".into()));
        }
        if request.backend == Some(openmix_api::ExternalOutputBackend::NullMemory) {
            return Err(ApiError::BadRequest("unsupported output backend".into()));
        }
        let previous = self.gateway.outputs.load().external.clone();
        let mut external = previous.clone();
        // Always start from the authoritative core route so omitted video_source preserves Undo/Redo.
        external.video_source = self.engine.state().outputs.external.source;
        if let Some(backend) = request.backend {
            external.backend = backend.kind();
        }
        let camera = external.backend == openmix_video::ExternalOutputBackendKind::VirtualCamera;
        if let Some(name) = &request.target_name {
            name.trim().clone_into(&mut external.device_or_target_name);
        }
        if let Some(format) = request.pixel_format {
            external.pixel_format = format.into();
        }
        if let Some(source) = request.video_source {
            external.video_source = source;
        }
        if let Some(bus) = request.audio_bus {
            external.audio_bus = bus;
        }
        // Validate the complete merged profile before anything is dispatched or stored, so a
        // rejected request leaves the running output and the saved config untouched.
        if external.backend
            == openmix_video::ExternalOutputBackendKind::NetworkPlugin(
                openmix_core::StreamProtocol::Omt,
            )
        {
            openmix_video::omt::validate_sink_target(&external.device_or_target_name)
                .map_err(|reason| ApiError::BadRequest(format!("invalid OMT target: {reason}")))?;
        }
        // Backend, target and pixel format are bound when the sink opens: changing them under a
        // live output would tear it down. Require an explicit stop instead.
        let live_protected =
            self.engine.state().outputs.external.active && request.active != Some(false);
        if live_protected {
            let live_target =
                effective_external_target(&previous, &self.engine.state().outputs.external);
            let target_changed = request.target_name.is_some()
                && live_target.trim() != external.device_or_target_name.trim();
            if external.backend != previous.backend
                || target_changed
                || external.pixel_format != previous.pixel_format
            {
                return Err(ApiError::Dispatch(ApiDispatchError::Core(
                    openmix_core::CoreError::Conflict(
                        "stop the external output before changing its backend, target or pixel format"
                            .into(),
                    ),
                )));
            }
            // Preserve the exact active target string so whitespace-only requests do not rename live sinks.
            external
                .device_or_target_name
                .clone_from(&previous.device_or_target_name);
        }
        let next_camera_name = (camera && !live_protected && request.target_name.is_some())
            .then(|| external.device_or_target_name.clone());
        if external != previous {
            self.dispatch_video(VideoCommand::UpdateExternalOutputConfig { config: external })
                .map_err(|_| ApiDispatchError::Closed)?;
        }
        if let Some(source) = request.video_source {
            self.apply(CoreCommand::SetExternalOutputSource { source })?;
        }
        if let Some(name) = next_camera_name {
            self.apply(CoreCommand::SetVirtualCameraName { name })?;
        }
        if let Some(active) = request.active {
            self.apply(CoreCommand::SetExternalOutput { active })?;
        }
        Ok(())
    }

    fn handle_ui_video_command(&mut self, mut command: VideoCommand) {
        let mut sync_external = None;
        let is_external_only = matches!(command, VideoCommand::UpdateExternalOutputConfig { .. });
        let proposed_external = match &mut command {
            VideoCommand::UpdateOutputConfig { config } => Some(&mut config.external),
            VideoCommand::UpdateExternalOutputConfig { config } => Some(config),
            _ => None,
        };
        if let Some(external) = proposed_external {
            let previous = self.gateway.outputs.load_full();
            let external_state = &self.engine.state().outputs.external;
            let active = external_state.active;
            if is_external_only || *external != previous.external {
                // Live routing updates arrive through Request::ExternalOutput with field-level
                // Options; any VideoCommand mutating external config while active is stale and
                // must never tear down or overwrite live routing.
                if active {
                    self.ui.external_output_conflict();
                    return;
                }
                if let openmix_core::OutputRoutingSource::Input(id) = external.video_source
                    && self.engine.state().input_by_id(id).is_none()
                {
                    tracing::debug!(%id, "External output route references missing input");
                    return;
                }
                if external.backend == openmix_video::ExternalOutputBackendKind::VirtualCamera
                    && (external.device_or_target_name.trim().is_empty()
                        || external.device_or_target_name.chars().any(char::is_control))
                {
                    tracing::debug!("Rejected invalid virtual camera name");
                    return;
                }
                if external.backend
                    == openmix_video::ExternalOutputBackendKind::NetworkPlugin(
                        openmix_core::StreamProtocol::Omt,
                    )
                {
                    let trimmed = external.device_or_target_name.trim();
                    if let Err(reason) = openmix_video::omt::validate_sink_target(trimmed) {
                        self.ui.invalid_omt_target(reason);
                        return;
                    }
                    external.device_or_target_name = trimmed.to_owned();
                }
                sync_external = Some(external.clone());
            } else {
                // External settings matched the cached gateway snapshot; still preserve the
                // authoritative core route/name so a stale gateway copy never reverts live state.
                self.sync_authoritative_external(external);
            }
        }
        if let Err(error) = self.dispatch_video(command) {
            self.ui.notice(UiNotice::FileIoError(error.to_string()));
            return;
        }
        if let Some(external) = sync_external {
            if external.video_source != self.engine.state().outputs.external.source
                && let Err(error) = self.apply(CoreCommand::SetExternalOutputSource {
                    source: external.video_source,
                })
            {
                tracing::debug!(%error, "External output route sync rejected");
            }
            if !self.engine.state().outputs.external.active
                && external.backend == openmix_video::ExternalOutputBackendKind::VirtualCamera
                && external.device_or_target_name
                    != self.engine.state().outputs.external.virtual_camera_name
                && let Err(error) = self.apply(CoreCommand::SetVirtualCameraName {
                    name: external.device_or_target_name,
                })
            {
                tracing::debug!(%error, "Virtual camera name sync rejected");
            }
        }
    }

    fn dispatch_video(&self, command: VideoCommand) -> Result<(), VideoError> {
        let previous = self.gateway.outputs.load_full();
        let mut config = (*previous).clone();
        match &command {
            VideoCommand::UpdateOutputConfig { config: new } => config = new.clone(),
            VideoCommand::UpdateStreamProfile { channel, profile } if (1..=3).contains(channel) => {
                config.streams[usize::from(*channel - 1)] = profile.clone();
                config.streams[usize::from(*channel - 1)].channel = *channel;
            }
            VideoCommand::UpdateRecordingConfig { config: new } => config.recording = new.clone(),
            VideoCommand::UpdateIsoRecorderConfig { config: new } => {
                config.iso_recorder = new.clone();
            }
            VideoCommand::UpdateExternalOutputConfig { config: new } => {
                config.external = new.clone();
            }
            _ => {}
        }
        self.video.dispatch(command)?;
        if *previous != config {
            self.gateway.preflight.invalidate();
            self.gateway.outputs.store(Arc::new(config));
        }
        Ok(())
    }
}

fn effective_external_target<'a>(
    config: &'a openmix_video::ExternalOutputConfig,
    state: &'a openmix_core::ExternalOutputState,
) -> &'a str {
    if config.backend == openmix_video::ExternalOutputBackendKind::VirtualCamera {
        &state.virtual_camera_name
    } else {
        &config.device_or_target_name
    }
}

pub(crate) fn initial_state(
    config: &AppConfig,
    preset: Option<&StudioPreset>,
) -> Result<(StudioEngine, Arc<AudioBridge>), AppError> {
    let production = preset.map_or(&config.production, |p| &p.production);
    production.validate()?;
    let mut engine = StudioEngine::new(production.clone());
    let audio = Arc::new(AudioBridge::start(
        production.sample_rate_hz,
        config.audio_null,
    )?);
    let mut apply = |command| -> Result<(), AppError> {
        let outcome = engine.apply(command)?;
        audio.apply(&outcome.audio_deltas)?;
        Ok(())
    };
    if let Some(preset) = preset {
        apply(CoreCommand::LoadPreset {
            preset: Box::new(preset.clone()),
        })?;
    } else if !config.no_default_inputs {
        let bars = InputId::new();
        let motion = InputId::new();
        for (id, title, pattern, animated) in [
            (bars, "SMPTE Color Bars", TestPatternKind::SmpteBars, false),
            (
                motion,
                "Moving Test Pattern",
                TestPatternKind::MovingSweep,
                true,
            ),
        ] {
            apply(CoreCommand::AddInput {
                id: Some(id),
                title: title.into(),
                short_title: None,
                category: openmix_core::InputCategory::None,
                source: InputSourceConfig::TestPattern { pattern, animated },
                insert_at: None,
                auto_assign_bus: true,
            })?;
        }
        apply(CoreCommand::CutDirect {
            mix: MixId::Main,
            input: bars,
        })?;
        apply(CoreCommand::SetPreview {
            mix: MixId::Main,
            input: motion,
        })?;
        apply(CoreCommand::ReportInputAudioCapability {
            id: motion,
            has_audio: true,
        })?;
        // Keep the test clapper metering while the moving source is on Preview.
        apply(CoreCommand::SetInputAutoMix {
            id: motion,
            enabled: false,
        })?;
        apply(CoreCommand::MarkPresetSaved)?;
    }
    Ok((engine, audio))
}

pub(crate) fn load_preset(path: &Path) -> Result<StudioPreset, AppError> {
    let format = preset_format(path)?;
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other("Preset path must be a regular file").into());
    }
    let too_large = || std::io::Error::other("Preset file exceeds the 16 MiB size limit");
    if meta.len() > MAX_PRESET_BYTES {
        return Err(too_large().into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_PRESET_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PRESET_BYTES {
        return Err(too_large().into());
    }
    Ok(deserialize_preset(std::str::from_utf8(&bytes)?, format)?)
}

fn save_preset(path: &Path, preset: &StudioPreset) -> Result<(), AppError> {
    let format = preset_format(path)?;
    if path.file_name().is_none() || path.is_dir() {
        return Err(std::io::Error::other("Preset destination must name a file").into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(std::io::Error::other("Preset destination parent must be a directory").into());
    }
    let contents = serialize_preset(preset, format)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_preset_checks_extension_before_accessing_path() {
        let dir = tempfile::tempdir().unwrap();
        let error = load_preset(&dir.path().join("missing.txt")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Presets require a .json or .toml extension"
        );
    }

    #[test]
    fn load_preset_rejects_directories_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("directory.json");
        std::fs::create_dir(&directory).unwrap();
        let error = load_preset(&directory).unwrap_err();
        assert_eq!(error.to_string(), "Preset path must be a regular file");

        let oversized = dir.path().join("oversized.toml");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(MAX_PRESET_BYTES + 1)
            .unwrap();
        let error = load_preset(&oversized).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Preset file exceeds the 16 MiB size limit"
        );
    }

    #[test]
    fn save_preset_rejects_directory_targets_and_missing_parents() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("directory.json");
        std::fs::create_dir(&directory).unwrap();
        let engine = StudioEngine::new(openmix_core::ProductionSettings::default());
        let preset = StudioPreset::from_snapshot(engine.state(), "Test", "");

        let error = save_preset(&directory, &preset).unwrap_err();
        assert_eq!(error.to_string(), "Preset destination must name a file");
        assert!(directory.is_dir());

        let missing_parent = dir.path().join("missing").join("preset.json");
        let error = save_preset(&missing_parent, &preset).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Preset destination parent must be a directory"
        );
    }
}
