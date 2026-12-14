//! Bounded capture handoff. Each camera has a FIFO worker so completion
//! order cannot perturb the timestamp index, even with asymmetric loads.
#![forbid(unsafe_code)]
mod codec;
mod export;
mod source;
mod storage;
#[cfg(test)]
mod tests;
use crate::{
    ClockTick, CoreCommandSender, VideoFrame,
    iso_audio::{AudioTapConsumer, InputAudioRelay},
};
use arc_swap::ArcSwap;
use codec::{EncodeScratch, ReplayFrameCodec};
use crossbeam_channel::{Sender, bounded};
use openmix_core::{CoreCommand, InputId, ReplayState};
use parking_lot::Mutex;
pub(crate) use source::ReplaySource;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};
use storage::Store;

// Difference of rounded endpoints prevents losing a sample every third
// tick at 60 Hz, and works for fractional production rates as well.
fn audio_frames(tick: ClockTick) -> usize {
    let end = u64::try_from(tick.pts.to_micros()).unwrap_or_default();
    let start = end.saturating_sub(tick.dt_us.min(1_000_000));
    let frames = |us: u64| (u128::from(us) * 48 + 500) / 1000;
    usize::try_from(frames(end) - frames(start)).unwrap_or_default()
}

#[derive(Debug, Default, Clone, Copy)]
struct Feedback {
    seq: u64,
    ms: u64,
    complete: bool,
}
#[derive(Debug, Default)]
pub(crate) struct ReplayHub {
    state: ArcSwap<ReplayState>,
    store: Mutex<Store>,
    feedback: [Mutex<Feedback>; 2],
    halted: AtomicBool,
}
struct Job {
    frame: Arc<VideoFrame>,
    ms: u64,
    pcm: Vec<f32>,
}
fn encode(hub: &ReplayHub, camera: usize, job: Job, scratch: &mut EncodeScratch) {
    if hub.halted.load(Ordering::Acquire) {
        return;
    }
    let snapshot = hub.state.load();
    let config = &snapshot.config;
    let codec = ReplayFrameCodec::Jpeg {
        quality: config.jpeg_quality,
    };
    let result = codec.encode(&job.frame, config.capture_profile, scratch);
    drop(job.frame);
    let mut store = hub.store.lock();
    let state = hub.state.load();
    let result = result
        .and_then(|(format, data)| store.insert(camera, job.ms, format, data, &job.pcm, &state));
    if let Err(e) = result {
        store.status.last_error = Some(e.to_string());
        hub.halted.store(true, Ordering::Release);
    }
}
#[derive(Debug)]
pub(crate) struct ReplayCoordinator {
    pub hub: Arc<ReplayHub>,
    senders: Vec<Sender<Job>>,
    workers: Vec<JoinHandle<()>>,
    dropped: [u64; 4],
    last_report: u64,
    export: Option<JoinHandle<()>>,
}
impl ReplayCoordinator {
    pub fn new() -> Self {
        let hub = Arc::new(ReplayHub::default());
        let mut senders = Vec::new();
        let mut workers = Vec::new();
        for camera in 0..4 {
            let (tx, rx) = bounded(2);
            let shared = hub.clone();
            workers.push(
                thread::Builder::new()
                    .name(format!("replay-encode-{camera}"))
                    .spawn(move || {
                        let mut scratch = EncodeScratch::default();
                        for job in rx {
                            encode(&shared, camera, job, &mut scratch);
                        }
                    })
                    .expect("replay worker"),
            );
            senders.push(tx);
        }
        Self {
            hub,
            workers,
            senders,
            dropped: [0; 4],
            last_report: 0,
            export: None,
        }
    }
    pub fn tick(
        &mut self,
        tick: ClockTick,
        state: &ReplayState,
        relay: &InputAudioRelay,
        core: Option<&Arc<dyn CoreCommandSender>>,
        frame: impl Fn(InputId) -> Option<Arc<VideoFrame>>,
    ) {
        let ms = u64::try_from(tick.pts.to_micros()).unwrap_or_default() / 1000;
        let old = self.hub.state.load();
        let changed = **old != *state;
        if changed {
            if !old.recording && state.recording {
                self.hub.halted.store(false, Ordering::Release);
                if let Some(mut store) = self.hub.store.try_lock() {
                    store.status.last_error = None;
                }
            }
            for id in old.config.camera_inputs.iter().flatten() {
                if old.recording
                    && (!state.recording || !state.config.camera_inputs.contains(&Some(*id)))
                {
                    relay.unregister_consumer(AudioTapConsumer::Replay, *id);
                }
            }
            for id in state.config.camera_inputs.iter().flatten() {
                if state.recording
                    && (!old.recording || !old.config.camera_inputs.contains(&Some(*id)))
                {
                    relay.register_consumer(AudioTapConsumer::Replay, *id);
                }
            }
            self.hub.state.store(Arc::new(state.clone()));
        }
        let halted = self.hub.halted.load(Ordering::Acquire);
        if state.recording && !halted {
            for (camera, id) in state.config.camera_inputs.iter().enumerate() {
                let Some(id) = *id else { continue };
                let count = audio_frames(tick);
                let mut pcm = vec![0.; count * 2];
                relay.read_consumer(AudioTapConsumer::Replay, id, &mut pcm);
                if frame(id).is_none_or(|frame| {
                    self.senders[camera]
                        .try_send(Job { frame, ms, pcm })
                        .is_err()
                }) {
                    self.dropped[camera] += 1;
                }
            }
        }
        let Some(core) = core else { return };
        if halted && state.recording {
            let _ = core.try_send_core(CoreCommand::SetReplayRecording { active: false });
        }
        let feedback = self.hub.feedback.each_ref().map(|f| *f.lock());
        let completed = std::array::from_fn(|i| {
            feedback[i].complete && feedback[i].seq == state.channels[i].transport_seq
        });
        if !completed.contains(&true) && !halted && ms.saturating_sub(self.last_report) < 100 {
            return;
        }
        let Some(store) = self.hub.store.try_lock() else {
            return;
        };
        let mut status = store.status.clone();
        drop(store);
        for (counter, dropped) in status.dropped_frames.iter_mut().zip(self.dropped) {
            *counter += dropped;
        }
        let positions = std::array::from_fn(|i| {
            if feedback[i].seq == state.channels[i].transport_seq {
                feedback[i].ms
            } else {
                state.channels[i].position_ms
            }
        });
        if !state.recording
            && !completed.contains(&true)
            && status == state.runtime
            && positions == state.channels.each_ref().map(|c| c.position_ms)
        {
            return;
        }
        if core
            .try_send_core(CoreCommand::ReportReplayRuntime {
                status,
                channel_positions_ms: positions,
                channel_completed: completed,
            })
            .is_ok()
        {
            self.last_report = ms;
            for (i, done) in completed.into_iter().enumerate() {
                if done {
                    self.hub.feedback[i].lock().complete = false;
                }
            }
        }
    }
}
impl Drop for ReplayCoordinator {
    fn drop(&mut self) {
        self.senders.clear();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        if let Some(export) = self.export.take() {
            let _ = export.join();
        }
    }
}
