//! Bounded command bridge and single-writer studio task.
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use openmix_core::{
    AudioMeterFrame, CommandOutcome, CoreCommand, InputId, ReplayEventId, StudioEngine,
    StudioEvent, StudioSnapshot, StudioStore,
};
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    task::JoinHandle,
    time::{self, Instant, MissedTickBehavior},
};
use tokio_util::sync::CancellationToken;

use crate::{ApiDispatchError, ApiError};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type DispatchResult = Result<CommandOutcome, ApiDispatchError>;

tokio::task_local! {
    /// Scoped to the future executing a shortcut, including async file actions.
    pub(crate) static TRIGGER_SESSION: u64;
}

/// For command bridges: carry this optional source session through the queue
/// and compare it with the writer's session immediately before applying work.
#[must_use]
pub fn trigger_session() -> Option<u64> {
    TRIGGER_SESSION.try_with(|session| *session).ok()
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReplayControlAction {
    ExportClip {
        event_id: ReplayEventId,
        camera: u8,
        speed: f32,
        output_path: PathBuf,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub enum CallControlAction {
    ConfigureServer {
        server_url: String,
        host_api_key: String,
    },
    RotateInvite {
        id: InputId,
    },
    KickGuest {
        id: InputId,
    },
    SendCue {
        id: InputId,
        text: String,
    },
}

impl std::fmt::Debug for CallControlAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigureServer { .. } => f
                .debug_struct("ConfigureServer")
                .field("host_api_key", &"<REDACTED>")
                .finish_non_exhaustive(),
            Self::RotateInvite { id } => f.debug_struct("RotateInvite").field("id", id).finish(),
            Self::KickGuest { id } => f.debug_struct("KickGuest").field("id", id).finish(),
            Self::SendCue { id, text } => f
                .debug_struct("SendCue")
                .field("id", id)
                .field("text", text)
                .finish(),
        }
    }
}

pub trait CommandSink: Send + Sync + std::fmt::Debug {
    /// Return only the most recent cached read model. No probes run on API requests.
    fn preflight(&self) -> openmix_core::preflight::Assessment {
        openmix_core::preflight::Assessment::default()
    }
    fn dispatch(&self, cmd: CoreCommand) -> BoxFuture<'_, DispatchResult>;
    fn dispatch_call_action(&self, _action: CallControlAction) -> Result<(), ApiDispatchError> {
        Err(ApiDispatchError::CallControlUnsupported)
    }
    fn dispatch_replay_action(&self, _action: ReplayControlAction) -> Result<(), ApiError> {
        Err(ApiError::BadRequest(
            "replay clip export unavailable".into(),
        ))
    }
    /// Submit a PTZ or browser runtime action.
    fn dispatch_ecosystem_action(
        &self,
        _action: openmix_video::VideoCommand,
    ) -> Result<(), ApiError> {
        Err(ApiError::Unsupported("ecosystem runtime controls".into()))
    }
    fn discovered_ptz_cameras(&self) -> Vec<openmix_video::DiscoveredPtzCamera> {
        Vec::new()
    }
    fn discover_ptz_cameras(
        &self,
    ) -> BoxFuture<'_, Result<Vec<openmix_video::DiscoveredPtzCamera>, ApiError>> {
        Box::pin(async { Err(ApiError::Unsupported("PTZ discovery".into())) })
    }
    fn virtual_camera_status(&self) -> crate::VirtualCameraStatus {
        crate::VirtualCameraStatus::default()
    }
    fn virtual_camera_latest_jpeg(
        &self,
        _after: Option<u64>,
    ) -> BoxFuture<'_, Option<(u64, Arc<[u8]>)>> {
        Box::pin(async { None })
    }
    fn configure_virtual_camera(
        &self,
        _config: crate::VirtualCameraConfig,
    ) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async { Err(ApiError::Unsupported("virtual camera".into())) })
    }
    fn external_output_status(&self) -> crate::ExternalOutputStatus {
        crate::ExternalOutputStatus::new(
            &openmix_video::ExternalOutputConfig::default(),
            &self.snapshot().outputs.external,
        )
    }
    fn configure_external_output(
        &self,
        _request: crate::ExternalOutputRequest,
    ) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async { Err(ApiError::Unsupported("external output".into())) })
    }
    fn plugin_status(&self) -> openmix_video::PluginStatus {
        openmix_video::PluginStatus::default()
    }
    fn rescan_plugins(&self) -> BoxFuture<'_, Result<openmix_video::PluginStatus, ApiError>> {
        Box::pin(async { Err(ApiError::Unsupported("plugin rescan".into())) })
    }
    fn audio_applications(&self) -> BoxFuture<'_, Vec<openmix_audio::AudioApplicationInfo>> {
        Box::pin(async { Vec::new() })
    }
    fn snapshot(&self) -> Arc<StudioSnapshot>;
    fn reset_loudness(&self) -> Result<(), ApiError> {
        Err(ApiError::Unsupported("loudness reset unavailable".into()))
    }
    fn meters(&self) -> Arc<AudioMeterFrame>;
    /// Latest ephemeral voice auto-switch telemetry (levels, countdowns).
    fn auto_switch_runtime(&self) -> Arc<openmix_core::AutoSwitchRuntimeState> {
        Arc::default()
    }
    fn subscribe_events(&self) -> broadcast::Receiver<StudioEvent>;
    fn preset_name(&self) -> Option<String> {
        None
    }
}

pub trait SnapshotCaptureSink: Send + Sync + std::fmt::Debug {
    fn capture_program<'a>(
        &'a self,
        path: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn capture_input<'a>(
        &'a self,
        id: openmix_core::InputId,
        path: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<(), String>>;
}

type Envelope = (CoreCommand, oneshot::Sender<DispatchResult>, Option<u64>);

#[derive(Debug, Clone)]
pub struct EngineCommandSink {
    commands: mpsc::Sender<Envelope>,
    store: Arc<StudioStore>,
    events: broadcast::Sender<StudioEvent>,
    preset_name: tokio::sync::watch::Receiver<Option<String>>,
}

impl EngineCommandSink {
    #[must_use]
    pub fn store(&self) -> &StudioStore {
        &self.store
    }
}

impl CommandSink for EngineCommandSink {
    fn dispatch(&self, cmd: CoreCommand) -> BoxFuture<'_, DispatchResult> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            self.commands
                .try_send((cmd, reply, trigger_session()))
                .map_err(|err| match err {
                    mpsc::error::TrySendError::Full(_) => ApiDispatchError::QueueFull,
                    mpsc::error::TrySendError::Closed(_) => ApiDispatchError::Closed,
                })?;
            time::timeout(Duration::from_secs(2), result)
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
        self.preset_name.borrow().clone()
    }
}

#[derive(Debug)]
pub struct EngineActor;

impl EngineActor {
    #[must_use]
    pub fn spawn(
        engine: StudioEngine,
        shutdown: CancellationToken,
    ) -> (EngineCommandSink, JoinHandle<()>) {
        Self::spawn_actor(engine, shutdown, None, 1024, 256)
    }

    #[must_use]
    pub fn spawn_with_options(
        engine: StudioEngine,
        shutdown: CancellationToken,
        cadence: Duration,
        queue_capacity: usize,
        event_capacity: usize,
    ) -> (EngineCommandSink, JoinHandle<()>) {
        Self::spawn_actor(
            engine,
            shutdown,
            Some(cadence),
            queue_capacity,
            event_capacity,
        )
    }

    fn spawn_actor(
        mut engine: StudioEngine,
        shutdown: CancellationToken,
        fixed_cadence: Option<Duration>,
        queue_capacity: usize,
        event_capacity: usize,
    ) -> (EngineCommandSink, JoinHandle<()>) {
        let (commands, mut receiver) = mpsc::channel::<Envelope>(queue_capacity.max(1));
        let (events, _) = broadcast::channel(event_capacity.max(1));
        let store = Arc::new(StudioStore::new(engine.snapshot()));
        let (name, preset_name) = tokio::sync::watch::channel(None);
        let sink = EngineCommandSink {
            commands,
            store: store.clone(),
            events: events.clone(),
            preset_name,
        };
        let task = tokio::spawn(async move {
            let mut previous_tick = Instant::now();
            let cadence_for = |engine: &StudioEngine| {
                fixed_cadence
                    .unwrap_or_else(|| {
                        Duration::from_secs_f64(1.0 / engine.state().production.frame_rate.as_f64())
                    })
                    .max(Duration::from_micros(1))
            };
            let mut cadence = cadence_for(&engine);
            let mut timer = time::interval_at(previous_tick + cadence, cadence);
            timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let publish = |engine: &StudioEngine, outcome: &CommandOutcome| {
                if store.load_snapshot().revision != outcome.revision {
                    store.publish_snapshot(Arc::new(engine.snapshot()));
                }
                for event in &outcome.events {
                    let _ = events.send(event.clone());
                }
            };
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = timer.tick() => {
                        let now = Instant::now();
                        let outcome = engine.tick(now - previous_tick);
                        previous_tick = now;
                        publish(&engine, &outcome);
                    }
                    message = receiver.recv() => {
                        let Some((cmd, reply, source_session)) = message else { break; };
                        if reply.is_closed() { continue; }
                        if source_session.is_some_and(|session| session != engine.state().session_revision) {
                            let _ = reply.send(Err(ApiDispatchError::Closed));
                            continue;
                        }
                        let preset = match &cmd {
                            CoreCommand::LoadPreset { preset } => Some(Some(preset.metadata.name.clone())),
                            CoreCommand::ResetStudio => Some(None),
                            _ => None,
                        };
                        let result = engine.apply(cmd).map_err(ApiDispatchError::from);
                        if let Ok(outcome) = &result {
                            if let Some(preset) = preset { name.send_replace(preset); }
                            publish(&engine, outcome);
                            let next_cadence = cadence_for(&engine);
                            if next_cadence != cadence {
                                cadence = next_cadence;
                                timer = time::interval_at(previous_tick + cadence, cadence);
                                timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
                            }
                        }
                        let _ = reply.send(result);
                    }
                }
            }
        });
        (sink, task)
    }
}

/// Uses the same actor with a fixed cadence compatible with Tokio's paused clock.
#[derive(Debug)]
pub struct TestEngineActor;

impl TestEngineActor {
    #[must_use]
    pub fn spawn(
        engine: StudioEngine,
        shutdown: CancellationToken,
    ) -> (EngineCommandSink, JoinHandle<()>) {
        Self::spawn_with_cadence(engine, shutdown, Duration::from_millis(10), 256)
    }

    #[must_use]
    pub fn spawn_with_cadence(
        engine: StudioEngine,
        shutdown: CancellationToken,
        cadence: Duration,
        event_capacity: usize,
    ) -> (EngineCommandSink, JoinHandle<()>) {
        EngineActor::spawn_with_options(engine, shutdown, cadence, 1024, event_capacity)
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::{
        ApiConfig, ApiDispatcher,
        shortcuts::{
            InputTriggerKind, ShortcutAction, ShortcutEngine, ShortcutRule, TriggerSource,
        },
    };
    use openmix_core::{MixId, ProductionSettings, StudioEventKind};

    #[tokio::test]
    async fn writer_rejects_a_trigger_queued_behind_a_session_reset() {
        let shutdown = CancellationToken::new();
        let (sink, actor) = TestEngineActor::spawn(
            StudioEngine::new(ProductionSettings::default()),
            shutdown.clone(),
        );
        let old = sink.snapshot().session_revision;
        let (reset, start) = tokio::join!(
            biased;
            sink.dispatch(CoreCommand::ResetStudio),
            TRIGGER_SESSION.scope(old, sink.dispatch(CoreCommand::SetRecording { active: true })),
        );
        reset.unwrap();
        assert!(matches!(start, Err(ApiDispatchError::Closed)));
        assert!(!sink.snapshot().outputs.recording.active);
        let current = sink.snapshot().session_revision;
        TRIGGER_SESSION
            .scope(
                current,
                sink.dispatch(CoreCommand::SetRecording { active: true }),
            )
            .await
            .unwrap();
        assert!(sink.snapshot().outputs.recording.active);
        shutdown.cancel();
        actor.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn buffered_and_delayed_trigger_events_cannot_cross_a_restore() {
        let shutdown = CancellationToken::new();
        let (commands, mut queue) = mpsc::channel(8);
        let sink = Arc::new(EngineCommandSink {
            commands,
            store: Arc::new(StudioStore::new(StudioSnapshot::new(
                ProductionSettings::default(),
            ))),
            events: broadcast::channel(8).0,
            preset_name: tokio::sync::watch::channel(None).1,
        });
        let shortcuts = ShortcutEngine::new(
            ApiDispatcher::new(sink.clone(), &ApiConfig::default(), shutdown.child_token()),
            &shutdown,
        );
        let id = InputId::new();
        let trigger = TriggerSource::InputEvent {
            input: id,
            kind: InputTriggerKind::OnCompletion,
        };
        shortcuts
            .upsert(ShortcutRule {
                id: uuid::Uuid::new_v4(),
                title: "Record".into(),
                enabled: true,
                trigger: trigger.clone(),
                action: ShortcutAction {
                    function: "StartRecording".into(),
                    target: None,
                    value: String::new(),
                    duration_ms: 0,
                    selected_name: None,
                    selected_index: None,
                    mix: MixId::Main,
                    channel: None,
                    delay_ms: 50,
                },
            })
            .unwrap();
        shortcuts.start();
        let completed = |revision| StudioEvent {
            revision,
            timestamp_us: 0,
            kind: StudioEventKind::InputPlaybackCompleted { id },
        };

        // No await between publishing the old event and replacing the snapshot.
        // The subscription must discard this event even after tokens are renewed.
        sink.events.send(completed(1)).unwrap();
        shortcuts.clear_pending_triggers();
        assert!(shortcuts.handle_trigger(&trigger));
        let mut snapshot = (*sink.snapshot()).clone();
        snapshot.revision = 2;
        snapshot.session_revision = 2;
        sink.store.publish_snapshot(Arc::new(snapshot.clone()));
        assert!(
            time::timeout(Duration::from_millis(200), queue.recv())
                .await
                .is_err()
        );

        snapshot.revision = 3;
        sink.store.publish_snapshot(Arc::new(snapshot));
        sink.events.send(completed(3)).unwrap();
        let (command, reply, session) = time::timeout(Duration::from_millis(200), queue.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session, Some(2));
        assert_eq!(command, CoreCommand::SetRecording { active: true });
        drop(reply);
        shortcuts.stop().await;
    }
}
