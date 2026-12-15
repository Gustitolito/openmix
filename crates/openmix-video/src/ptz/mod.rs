//! Per-input camera sessions. Network operations are ordered independently of video ticks.
#![forbid(unsafe_code)]
pub mod onvif;
#[cfg(test)]
mod tests;
mod virtual_ptz;
mod visca;
use crate::{CoreCommandSender, VideoCommand as V};
pub use onvif::discover_onvif_cameras;
use openmix_core::{
    CoreCommand, InputId, PtzConfig, PtzPresetSlot, PtzProtocol, PtzRuntimeStatus, StudioSnapshot,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{runtime::Runtime, sync::Notify, task::JoinHandle};
use virtual_ptz::VirtualCamera;
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PtzFocusCommand {
    Auto,
    Manual,
    Near(f32),
    Far(f32),
    Stop,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPtzCamera {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub xaddr: String,
    pub protocol: PtzProtocol,
}
#[derive(Debug)]
enum Action {
    Move([f32; 3]),
    Focus(PtzFocusCommand),
    Home,
    Recall(PtzPresetSlot),
    Save(PtzPresetSlot),
}
type Sender = Option<Arc<dyn CoreCommandSender>>;
fn emit(core: &Sender, cmd: CoreCommand) {
    if let Some(core) = core {
        let _ = core.try_send_core(cmd);
    }
}
fn save(id: InputId, p: PtzPresetSlot) -> CoreCommand {
    CoreCommand::PtzSavePreset {
        id,
        slot: p.slot,
        name: Some(p.name),
        remote_token: p.remote_token,
        pan: Some(p.pan),
        tilt: Some(p.tilt),
        zoom: Some(p.zoom),
        recall_speed: Some(p.recall_speed),
    }
}

// A slow camera must never accumulate seconds of stale joystick samples.
// Preserve ordering across discrete operations, replacing adjacent velocities.
#[derive(Debug, Default)]
struct Pending {
    actions: parking_lot::Mutex<VecDeque<Action>>,
    ready: Notify,
}
impl Pending {
    fn push(&self, action: Action) {
        let mut queue = self.actions.lock();
        if matches!(action, Action::Move(_)) && matches!(queue.back(), Some(Action::Move(_))) {
            queue.pop_back();
        }
        if queue.len() >= 64 {
            queue.pop_front();
        }
        queue.push_back(action);
        self.ready.notify_one();
    }
    async fn next(&self) -> Action {
        loop {
            if let Some(action) = self.actions.lock().pop_front() {
                return action;
            }
            self.ready.notified().await;
        }
    }
}
#[derive(Debug)]
struct Network {
    config: PtzConfig,
    pending: Arc<Pending>,
    task: JoinHandle<()>,
}
impl Drop for Network {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn worker(id: InputId, c: PtzConfig, core: Sender, pending: Arc<Pending>) {
    let mut transport = visca::Transport::default();
    let mut client = None;
    let mut status = PtzRuntimeStatus::default();
    loop {
        let action = pending.next().await;
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            if c.protocol == PtzProtocol::Onvif {
                if client.is_none() {
                    client = Some(onvif::Client::connect(&c).await?);
                }
                client.as_ref().expect("connected").send(&action).await
            } else {
                transport.send(&c, &action).await.map(|()| None)
            }
        })
        .await;
        if let Ok(Ok(token)) = result {
            status.connected = true;
            status.last_error = None;
            match action {
                Action::Move(v) => {
                    status.moving = v.iter().any(|x| *x != 0.);
                    status.active_preset = None;
                }
                Action::Recall(p) => {
                    status.active_preset = Some(p.slot);
                    status.moving = false;
                }
                Action::Save(mut p) => {
                    p.remote_token = token.or(p.remote_token);
                    emit(&core, save(id, p));
                }
                Action::Home => {
                    status.active_preset = None;
                    status.moving = false;
                }
                Action::Focus(_) => {}
            }
        } else {
            client = None;
            status.connected = false;
            status.moving = false;
            status.last_error = Some("PTZ request failed or timed out".into());
        }
        emit(
            &core,
            CoreCommand::ReportPtzStatus {
                id,
                status: status.clone(),
            },
        );
    }
}
#[derive(Debug, Default)]
pub struct PtzController {
    core: Sender,
    virtuals: HashMap<InputId, VirtualCamera>,
    network: HashMap<InputId, Network>,
    runtime: Option<Runtime>,
    scan: Option<JoinHandle<()>>,
}
pub(crate) type Cameras = Arc<arc_swap::ArcSwap<Vec<DiscoveredPtzCamera>>>;
impl PtzController {
    pub(crate) fn new(core: Sender) -> Self {
        Self {
            core,
            ..Self::default()
        }
    }
    fn runtime(&mut self) -> &Runtime {
        self.runtime.get_or_insert_with(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("camera runtime")
        })
    }
    pub(crate) fn discover(&mut self, cameras: Cameras) {
        if self.scan.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        self.scan = Some(self.runtime().spawn(async move {
            let found = discover_onvif_cameras(Duration::from_millis(1500))
                .await
                .unwrap_or_default();
            cameras.store(Arc::new(found));
        }));
    }
    pub(crate) fn sync(&mut self, s: &StudioSnapshot) {
        let config = |id| {
            s.input_by_id(id)
                .and_then(|r| r.ptz.as_ref())
                .filter(|p| p.enabled)
        };
        self.virtuals
            .retain(|id, _| config(*id).is_some_and(|p| p.protocol == PtzProtocol::Virtual));
        self.network.retain(|id, n| {
            config(*id).is_some_and(|p| {
                p.protocol == n.config.protocol
                    && p.host == n.config.host
                    && p.port == n.config.port
                    && p.camera_address == n.config.camera_address
                    && p.username == n.config.username
                    && p.password == n.config.password
                    && p.profile_token == n.config.profile_token
            })
        });
    }
    pub(crate) fn tick(&mut self, dt: Duration) {
        for (&id, cam) in &mut self.virtuals {
            if cam.status.moving {
                cam.tick(dt.as_secs_f32());
                emit(
                    &self.core,
                    CoreCommand::ReportPtzStatus {
                        id,
                        status: cam.status.clone(),
                    },
                );
            }
        }
    }
    pub(crate) fn command(&mut self, cmd: V, s: &StudioSnapshot) {
        let id = match &cmd {
            V::PtzMove { id, .. }
            | V::PtzStop { id }
            | V::PtzHome { id }
            | V::PtzFocus { id, .. }
            | V::PtzSavePreset { id, .. }
            | V::PtzRecallPreset { id, .. } => *id,
            _ => return,
        };
        let Some(c) = s
            .input_by_id(id)
            .and_then(|r| r.ptz.as_ref())
            .filter(|p| p.enabled && p.validate().is_ok())
        else {
            return;
        };
        let preset = |slot| {
            c.presets
                .iter()
                .find(|p| p.slot == slot)
                .cloned()
                .unwrap_or_else(|| PtzPresetSlot {
                    slot,
                    name: format!("Preset {slot}"),
                    ..PtzPresetSlot::default()
                })
        };
        let action = match cmd {
            V::PtzMove {
                pan, tilt, zoom, ..
            } if [pan, tilt, zoom]
                .into_iter()
                .all(|x| (-1. ..=1.).contains(&x)) =>
            {
                Action::Move([
                    if c.invert_pan { -pan } else { pan },
                    if c.invert_tilt { -tilt } else { tilt },
                    zoom,
                ])
            }
            V::PtzStop { .. } => Action::Move([0.; 3]),
            V::PtzHome { .. } => Action::Home,
            V::PtzFocus { mode, .. } => Action::Focus(mode),
            V::PtzRecallPreset {
                slot: slot @ 1..=16,
                ..
            } => Action::Recall(preset(slot)),
            V::PtzSavePreset {
                slot: slot @ 1..=16,
                name,
                ..
            } => {
                let mut p = preset(slot);
                if let Some(name) = name {
                    p.name = name;
                }
                Action::Save(p)
            }
            _ => return,
        };
        if c.protocol == PtzProtocol::Virtual {
            let cam = self.virtuals.entry(id).or_default();
            if let Action::Save(mut p) = action {
                p.pan = cam.status.pan;
                p.tilt = cam.status.tilt;
                p.zoom = cam.status.zoom;
                emit(&self.core, save(id, p));
                cam.status.connected = true;
            } else {
                cam.apply(action);
            }
            emit(
                &self.core,
                CoreCommand::ReportPtzStatus {
                    id,
                    status: cam.status.clone(),
                },
            );
        } else {
            let handle = self.runtime().handle().clone();
            let network = self.network.entry(id).or_insert_with(|| {
                let pending = Arc::new(Pending::default());
                Network {
                    config: c.clone(),
                    pending: pending.clone(),
                    task: handle.spawn(worker(id, c.clone(), self.core.clone(), pending)),
                }
            });
            network.pending.push(action);
        }
    }
}
