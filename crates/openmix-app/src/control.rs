use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use openmix_api::{ApiDispatchError, BoxFuture, CommandSink, DispatchResult};
use openmix_audio::AudioCommand;
use openmix_core::{
    AudioMeterFrame, CommandOutcome, CoreCommand, InputId, InputSourceConfig, MixId, StudioEngine,
    StudioEvent, StudioPreset, StudioSnapshot, StudioStore, TestPatternKind, deserialize_preset,
    serialize_preset,
};
use openmix_ui::{CaptureDeviceOption, UiNotice};
use openmix_video::{
    CoreCommandSender, VideoCommand, VideoEngine, VideoError, VideoEvent, VideoTelemetrySnapshot,
};
use parking_lot::Mutex;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    AppConfig, AppError, AppUiBackend, audio::AudioBridge, preset_format, video::VideoBridge,
};

#[derive(Debug)]
pub(crate) enum Request {
    Core(Box<CoreCommand>, Option<oneshot::Sender<DispatchResult>>),
    Audio(AudioCommand),
    Video(Box<VideoCommand>),
    Open(PathBuf),
    Save(PathBuf, String),
    DiscardRecovery(PathBuf),
}

#[derive(Debug)]
pub(crate) struct Gateway {
    pub(crate) store: StudioStore,
    pub(crate) commands: mpsc::Sender<Request>,
    events: broadcast::Sender<StudioEvent>,
    preset_name: Mutex<Option<String>>,
    ticks: watch::Sender<u64>,
}

impl Gateway {
    pub(crate) fn new(
        snapshot: StudioSnapshot,
        name: Option<String>,
    ) -> (Arc<Self>, mpsc::Receiver<Request>) {
        let (commands, receiver) = mpsc::channel(256);
        let (events, _) = broadcast::channel(256);
        let (ticks, _) = watch::channel(0);
        (
            Arc::new(Self {
                store: StudioStore::new(snapshot),
                commands,
                events,
                preset_name: Mutex::new(name),
                ticks,
            }),
            receiver,
        )
    }

    pub(crate) fn send(&self, request: Request) -> Result<(), ApiDispatchError> {
        self.commands
            .try_send(request)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => ApiDispatchError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => ApiDispatchError::Closed,
            })
    }
}

impl CommandSink for Gateway {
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

    fn snapshot(&self) -> Arc<StudioSnapshot> {
        self.store.load_snapshot()
    }
    fn meters(&self) -> Arc<AudioMeterFrame> {
        self.store.load_meters()
    }
    fn subscribe_events(&self) -> broadcast::Receiver<StudioEvent> {
        self.events.subscribe()
    }
    fn preset_name(&self) -> Option<String> {
        self.preset_name.lock().clone()
    }
}

impl CoreCommandSender for Gateway {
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
        let video = VideoEngine::builder()
            .with_audio_bridge(audio.clone())
            .with_reference_clock(audio.clone())
            .with_compositor_sink(bridge.clone())
            .with_compositor_output_tap(bridge)
            .with_core_sender(gateway.clone())
            .build(gateway.snapshot(), config.outputs.clone())?;
        Ok(Self {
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
        mut commands: mpsc::Receiver<Request>,
        stop: CancellationToken,
    ) {
        let mut ticks = self.gateway.ticks.subscribe();
        let mut previous_us = 0;
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                result = ticks.changed() => {
                    if result.is_err() { break; }
                    let now_us = *ticks.borrow_and_update();
                    self.tick(now_us - previous_us, now_us);
                    previous_us = now_us;
                }
                request = commands.recv() => {
                    let Some(request) = request else { break; };
                    self.request(request).await;
                }
            }
        }
        commands.close();
        // Join the coordinator and all source/output workers before the audio bridge is released.
        let _ = tokio::task::spawn_blocking(move || self.video.shutdown()).await;
    }

    fn tick(&mut self, dt_us: u64, media_us: u64) {
        let outcome = self
            .engine
            .apply(CoreCommand::Tick { dt_us })
            .expect("valid media tick");
        self.publish(&outcome);
        self.gateway
            .store
            .publish_meters(Arc::new(self.audio.meters()));
        self.render
            .send_replace(Some((media_us, self.video.telemetry())));
        self.ui.stats.store(self.video.telemetry());
        for event in self.video.poll_events() {
            if let VideoEvent::DevicesEnumerated {
                capture_devices, ..
            } = event
            {
                let devices = capture_devices
                    .into_iter()
                    .map(|device| CaptureDeviceOption {
                        id: device.device_id,
                        label: device.display_name,
                        audio: false,
                    })
                    .collect();
                self.ui.devices.store(Arc::new(devices));
            } else {
                tracing::debug!(?event, "Video engine event");
            }
        }
    }

    fn apply(&mut self, command: CoreCommand) -> DispatchResult {
        let name = match &command {
            CoreCommand::LoadPreset { preset } => Some(Some(preset.metadata.name.clone())),
            CoreCommand::ResetStudio => Some(None),
            _ => None,
        };
        let outcome = self.engine.apply(command)?;
        if let Some(name) = name {
            *self.gateway.preset_name.lock() = name;
        }
        self.publish(&outcome);
        Ok(outcome)
    }

    fn publish(&self, outcome: &CommandOutcome) {
        if let Err(error) = self.audio.apply(&outcome.audio_deltas) {
            tracing::error!(%error, "Could not apply studio audio controls");
        }
        if self.gateway.snapshot().revision != outcome.revision {
            let snapshot = Arc::new(self.engine.snapshot());
            self.gateway.store.publish_snapshot(snapshot.clone());
            let _ = self.video.notify_snapshot(snapshot);
        }
        for event in &outcome.events {
            let _ = self.gateway.events.send(event.clone());
        }
        if !outcome.events.is_empty() {
            self.ui.repaint();
        }
    }

    async fn request(&mut self, request: Request) {
        match request {
            Request::Core(command, reply) => {
                if reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
                    return;
                }
                let result = self.apply(*command);
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                } else if let Err(error) = result {
                    tracing::debug!(%error, "Studio command rejected");
                }
            }
            Request::Audio(command) => {
                if let Err(error) = self.audio.dispatch(command) {
                    self.ui.notice(UiNotice::FileIoError(error.to_string()));
                }
            }
            Request::Video(command) => self.dispatch_video(*command),
            Request::Open(path) => {
                match tokio::task::spawn_blocking(move || load_preset(&path)).await {
                    Ok(Ok(preset)) => {
                        if let Err(error) = self.apply(CoreCommand::LoadPreset {
                            preset: Box::new(preset),
                        }) {
                            self.ui.notice(UiNotice::FileIoError(error.to_string()));
                        }
                    }
                    Ok(Err(error)) => self.ui.notice(UiNotice::FileIoError(error.to_string())),
                    Err(error) => self.ui.notice(UiNotice::FileIoError(error.to_string())),
                }
            }
            Request::Save(path, name) => {
                let preset = StudioPreset::from_snapshot(self.engine.state(), &name, "");
                let destination = path.clone();
                match tokio::task::spawn_blocking(move || save_preset(&destination, &preset)).await
                {
                    Ok(Ok(())) => {
                        *self.gateway.preset_name.lock() = Some(name);
                        let _ = self.apply(CoreCommand::MarkPresetSaved);
                        self.ui.notice(UiNotice::PresetSaved { path });
                    }
                    Ok(Err(error)) => self.ui.notice(UiNotice::FileIoError(error.to_string())),
                    Err(error) => self.ui.notice(UiNotice::FileIoError(error.to_string())),
                }
            }
            Request::DiscardRecovery(path) => {
                if let Err(error) = tokio::fs::remove_file(path).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    self.ui.notice(UiNotice::FileIoError(error.to_string()));
                }
            }
        }
    }

    fn dispatch_video(&self, command: VideoCommand) {
        let mut config = (**self.ui.outputs.load()).clone();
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
        match self.video.dispatch(command) {
            Ok(()) => self.ui.outputs.store(Arc::new(config)),
            Err(error) => self.ui.notice(UiNotice::FileIoError(error.to_string())),
        }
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
    Ok(deserialize_preset(
        &std::fs::read_to_string(path)?,
        preset_format(path)?,
    )?)
}

fn save_preset(path: &Path, preset: &StudioPreset) -> Result<(), AppError> {
    let contents = serialize_preset(preset, preset_format(path)?)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
