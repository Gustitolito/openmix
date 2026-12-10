//! Native Studio Call runtime and its bridge to the video coordinator.
#![forbid(unsafe_code)]

mod decode;
mod h264;
mod opus;
mod peer;
mod return_video;
mod room;
mod signaling;
mod source;

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Duration,
};

use openmix_core::{
    CallConnectionState, CallRuntimeStatus, CallSourceConfig, CoreCommand, InputId,
    InputSourceConfig, SourceHealth, StudioSnapshot, TallyState,
};
use parking_lot::RwLock;
use reqwest::Url;
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
    task::JoinHandle,
    time,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    AudioBridgeFactory, CallServerConfig, CoreCommandSender, FfmpegCliBackend, FrameBufferPool,
};

pub(crate) use return_video::CallReturnEncoders;
pub(crate) use source::{CallSourceState, CallVideoSource};

pub(crate) type CallSources = RwLock<BTreeMap<InputId, Arc<CallSourceState>>>;

#[derive(Debug)]
pub(crate) enum Action {
    Rotate,
    Kick,
    Cue(String),
}

#[derive(Clone)]
struct MediaContext {
    audio: Option<Arc<dyn AudioBridgeFactory>>,
    core: Option<Arc<dyn CoreCommandSender>>,
    ffmpeg: FfmpegCliBackend,
    pool: Arc<FrameBufferPool>,
    encoders: Arc<CallReturnEncoders>,
    tasks: TaskTracker,
}

#[derive(Clone)]
struct Requested {
    config: CallSourceConfig,
    tally: TallyState,
    source: Arc<CallSourceState>,
}

type Requests = BTreeMap<InputId, Requested>;

struct Reporter {
    source: Arc<CallSourceState>,
    reported: Option<CallRuntimeStatus>,
    health: Option<SourceHealth>,
}

impl Reporter {
    fn new(source: Arc<CallSourceState>) -> Self {
        Self {
            source,
            reported: None,
            health: None,
        }
    }

    fn publish(
        &mut self,
        id: InputId,
        status: &CallRuntimeStatus,
        core: Option<&dyn CoreCommandSender>,
    ) {
        if **self.source.status.load() != *status {
            self.source.status.store(Arc::new(status.clone()));
        }
        if let Some(core) = core {
            if self.reported.as_ref() != Some(status)
                && core
                    .try_send_core(CoreCommand::ReportCallStatus {
                        id,
                        status: status.clone(),
                    })
                    .is_ok()
            {
                self.reported = Some(status.clone());
            }
            let health = source::health(&status.state);
            if self.health.as_ref() != Some(&health)
                && core
                    .try_send_core(CoreCommand::ReportSourceHealth {
                        id,
                        health: health.clone(),
                    })
                    .is_ok()
            {
                self.health = Some(health);
            }
        }
    }
}

#[derive(Default)]
struct Desired {
    config: CallServerConfig,
    calls: Requests,
}

pub(crate) struct CallManager {
    desired: watch::Sender<Arc<Desired>>,
    actions: mpsc::Sender<(InputId, Action)>,
    stop: CancellationToken,
    worker: JoinHandle<()>,
    runtime: Option<Runtime>,
}

impl std::fmt::Debug for CallManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallManager")
            .field("running", &self.runtime.is_some())
            .finish_non_exhaustive()
    }
}

impl CallManager {
    pub(crate) fn start(
        audio: Option<Arc<dyn AudioBridgeFactory>>,
        core: Option<Arc<dyn CoreCommandSender>>,
        ffmpeg: FfmpegCliBackend,
        pool: Arc<FrameBufferPool>,
        encoders: Arc<CallReturnEncoders>,
    ) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_name("openmix-call")
            .build()?;
        let (desired, desired_rx) = watch::channel(Arc::new(Desired::default()));
        let (actions, action_rx) = mpsc::channel(128);
        let stop = CancellationToken::new();
        let media = MediaContext {
            audio,
            core,
            ffmpeg,
            pool,
            encoders,
            tasks: TaskTracker::new(),
        };
        let worker = runtime.spawn(manage(desired_rx, action_rx, stop.clone(), media));
        Ok(Self {
            desired,
            actions,
            stop,
            worker,
            runtime: Some(runtime),
        })
    }

    pub(crate) fn update(
        &self,
        config: &CallServerConfig,
        snapshot: &StudioSnapshot,
        sources: &CallSources,
    ) {
        let mut sources = sources.write();
        let mut calls = BTreeMap::new();
        for input in &snapshot.inputs {
            if let InputSourceConfig::Call(config) = &input.source {
                let source = sources.entry(input.id).or_default().clone();
                calls.insert(
                    input.id,
                    Requested {
                        config: config.clone(),
                        tally: snapshot.tally_for_input(input.id),
                        source,
                    },
                );
            }
        }
        sources.retain(|id, _| calls.contains_key(id));
        self.desired.send_if_modified(|previous| {
            if previous.config == *config && same_requests(&previous.calls, &calls) {
                return false;
            }
            *previous = Arc::new(Desired {
                config: config.clone(),
                calls,
            });
            true
        });
    }

    pub(crate) fn action(&self, id: InputId, action: Action) {
        let _ = self.actions.try_send((id, action));
    }

    pub(crate) fn shutdown(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        self.stop.cancel();
        if runtime
            .block_on(async { time::timeout(Duration::from_secs(6), &mut self.worker).await })
            .is_err()
        {
            self.worker.abort();
        }
        runtime.shutdown_timeout(Duration::from_millis(500));
    }
}

impl Drop for CallManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn same_requests(previous: &Requests, next: &Requests) -> bool {
    previous.len() == next.len()
        && next.iter().all(|(id, next)| {
            previous.get(id).is_some_and(|previous| {
                previous.config == next.config
                    && previous.tally == next.tally
                    && Arc::ptr_eq(&previous.source, &next.source)
            })
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RoomKey {
    base: Url,
    room: String,
}

struct ActiveRoom {
    handle: room::RoomHandle,
    api_key: String,
}

#[derive(Default)]
struct Rooms {
    groups: HashMap<RoomKey, ActiveRoom>,
    routes: BTreeMap<InputId, RoomKey>,
    unavailable: BTreeMap<InputId, Reporter>,
}

impl Rooms {
    fn reconcile(&mut self, desired: &Desired, media: &MediaContext, client: &reqwest::Client) {
        let mut groups: HashMap<RoomKey, Requests> = HashMap::new();
        self.routes.clear();
        self.unavailable.retain(|id, reporter| {
            desired
                .calls
                .get(id)
                .is_some_and(|request| Arc::ptr_eq(&request.source, &reporter.source))
        });
        for (id, request) in &desired.calls {
            match self.room_key(&desired.config, &request.config) {
                Ok(key) => {
                    self.unavailable.remove(id);
                    groups
                        .entry(key.clone())
                        .or_default()
                        .insert(*id, request.clone());
                    self.routes.insert(*id, key);
                }
                Err(message) => {
                    let status = CallRuntimeStatus {
                        state: CallConnectionState::Error(message.into()),
                        ..CallRuntimeStatus::default()
                    };
                    self.unavailable
                        .entry(*id)
                        .or_insert_with(|| Reporter::new(request.source.clone()))
                        .publish(*id, &status, media.core.as_deref());
                }
            }
        }
        self.groups.retain(|key, active| {
            let keep = groups.contains_key(key) && active.api_key == desired.config.host_api_key;
            if !keep {
                active.handle.stop.cancel();
            }
            keep
        });
        for (key, requests) in groups {
            if let Some(active) = self.groups.get(&key) {
                active.handle.desired.send_if_modified(|previous| {
                    if same_requests(previous, &requests) {
                        return false;
                    }
                    *previous = requests;
                    true
                });
            } else {
                let api_key = desired.config.host_api_key.clone();
                let rest = signaling::Rest::new(client.clone(), key.base.clone(), api_key.clone());
                let handle = room::start(rest, key.room.clone(), requests, media);
                self.groups.insert(key, ActiveRoom { handle, api_key });
            }
        }
    }

    fn room_key(
        &self,
        server: &CallServerConfig,
        request: &CallSourceConfig,
    ) -> Result<RoomKey, &'static str> {
        if server.host_api_key.trim().is_empty() {
            return Err("Call server API key not configured");
        }
        let url = if server.server_url.trim().is_empty() {
            &request.server_url
        } else {
            &server.server_url
        };
        let base =
            signaling::base_url(url).ok_or("Call server URL is invalid or not configured")?;
        let room = &request.room_id;
        if !room.is_empty() {
            if !room
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                return Err("Call room ID is invalid");
            }
            for (key, active) in &self.groups {
                if key.base == base && active.handle.actual_id.lock().as_ref() == Some(room) {
                    return Ok(key.clone());
                }
            }
        }
        Ok(RoomKey {
            base,
            room: room.clone(),
        })
    }
}

async fn manage(
    mut desired: watch::Receiver<Arc<Desired>>,
    mut actions: mpsc::Receiver<(InputId, Action)>,
    stop: CancellationToken,
    media: MediaContext,
) {
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(signaling::IO_TIMEOUT)
        .build()
    else {
        return;
    };
    let mut rooms = Rooms::default();
    let mut retry = time::interval(Duration::from_secs(1));
    retry.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        let next = desired.borrow_and_update().clone();
        rooms.reconcile(&next, &media, &client);
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                change = desired.changed() => if change.is_ok() { break; } else { return; },
                _ = retry.tick(), if !rooms.unavailable.is_empty() => break,
                action = actions.recv() => {
                    let Some((id, action)) = action else { return };
                    if let Some(key) = rooms.routes.get(&id)
                        && let Some(active) = rooms.groups.get(key)
                    {
                        let _ = active.handle.actions.try_send((id, action));
                    }
                }
            }
        }
        if stop.is_cancelled() {
            break;
        }
    }
    for active in rooms.groups.values() {
        active.handle.stop.cancel();
    }
    media.tasks.close();
    media.tasks.wait().await;
}
