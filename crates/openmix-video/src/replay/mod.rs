//! Bounded capture handoff. Each camera has a FIFO worker so completion
//! order cannot perturb the timestamp index, even with asymmetric loads.
#![forbid(unsafe_code)]
mod codec;
mod export;
mod quad;
mod source;
mod storage;
#[cfg(test)]
mod tests;
use crate::{
    ClockTick, CoreCommandSender, VideoFrame,
    iso_audio::{AudioTapConsumer, InputAudioRelay},
};
use arc_swap::{ArcSwap, ArcSwapOption};
use codec::{EncodeScratch, ReplayFrameCodec};
use crossbeam_channel::{Sender, bounded};
use openmix_core::{
    CoreCommand, InputId, InputSourceConfig, ProductionSettings, ReplayChannel, ReplayState,
    StudioSnapshot,
};
use parking_lot::Mutex;
pub(crate) use source::ReplaySource;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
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
    quad_frames: [ArcSwapOption<VideoFrame>; 2],
    source_quads: [ArcSwapOption<VideoFrame>; 2],
    halted: AtomicBool,
    pending: AtomicUsize,
}
struct Job {
    hub: Arc<ReplayHub>,
    state: Arc<ReplayState>,
    frame: Arc<VideoFrame>,
    ms: u64,
    pcm: Vec<f32>,
}
fn encode(camera: usize, job: Job, scratch: &mut EncodeScratch) {
    let hub = &job.hub;
    if hub.halted.load(Ordering::Acquire) {
        return;
    }
    let config = &job.state.config;
    let codec = ReplayFrameCodec::Jpeg {
        quality: config.jpeg_quality,
    };
    let result = codec.encode(&job.frame, config.capture_profile, scratch);
    drop(job.frame);
    let mut store = hub.store.lock();
    let result = result.and_then(|(format, data)| {
        store.insert(camera, job.ms, format, data, &job.pcm, &job.state)
    });
    if let Err(e) = result {
        store.status.last_error = Some(e.to_string());
        hub.halted.store(true, Ordering::Release);
    }
}
struct QuadJob {
    hub: Arc<ReplayHub>,
    tick: ClockTick,
    production: ProductionSettings,
    follow_source: bool,
}

#[derive(Debug)]
pub(crate) struct ReplayCoordinator {
    pub hub: Arc<ReplayHub>,
    senders: Vec<Sender<Job>>,
    workers: Vec<JoinHandle<()>>,
    quad_senders: Vec<Sender<QuadJob>>,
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
            let (tx, rx) = bounded::<Job>(2);
            workers.push(
                thread::Builder::new()
                    .name(format!("replay-encode-{camera}"))
                    .spawn(move || {
                        let mut scratch = EncodeScratch::default();
                        for job in rx {
                            let hub = job.hub.clone();
                            encode(camera, job, &mut scratch);
                            hub.pending.fetch_sub(1, Ordering::AcqRel);
                        }
                    })
                    .expect("replay worker"),
            );
            senders.push(tx);
        }
        let quad_senders = ReplayChannel::ALL
            .into_iter()
            .map(|channel| {
                let (tx, rx) = bounded::<QuadJob>(1);
                workers.push(
                    thread::Builder::new()
                        .name(format!("replay-quad-{channel:?}"))
                        .spawn(move || {
                            let pool = Arc::new(crate::FrameBufferPool::default());
                            let mut current: Option<(
                                Arc<ReplayHub>,
                                ProductionSettings,
                                ReplaySource,
                            )> = None;
                            let mut last_tick = None;
                            for mut job in rx {
                                if current.as_ref().is_none_or(|(hub, production, _)| {
                                    !Arc::ptr_eq(hub, &job.hub) || *production != job.production
                                }) {
                                    let mut monitor = job.production.clone();
                                    let width = monitor.width.min(960);
                                    monitor.height =
                                        (monitor.height * width / monitor.width).max(2);
                                    monitor.width = width;
                                    let source = ReplaySource::new(
                                        channel.quad_surface_id(),
                                        channel,
                                        job.hub.clone(),
                                        pool.clone(),
                                        monitor,
                                        None,
                                    );
                                    current = Some((job.hub.clone(), job.production, source));
                                    last_tick = None;
                                }
                                if let Some(previous) = last_tick.replace(job.tick.pts) {
                                    let elapsed = job
                                        .tick
                                        .pts
                                        .to_micros()
                                        .saturating_sub(previous.to_micros());
                                    job.tick.dt_us =
                                        u64::try_from(elapsed).unwrap_or(job.tick.dt_us);
                                }
                                let (_, _, source) = current.as_mut().expect("quad worker source");
                                if let Some(frame) =
                                    source.monitor_quad(job.tick, job.follow_source)
                                {
                                    job.hub.quad_frames[channel.index()].store(Some(frame));
                                }
                            }
                        })
                        .expect("replay quad worker"),
                );
                tx
            })
            .collect();
        Self {
            hub,
            workers,
            quad_senders,
            senders,
            dropped: [0; 4],
            last_report: 0,
            export: None,
        }
    }
    /// Keep old exports and retired source workers on their original store.
    pub fn new_session(&mut self) {
        self.hub = Arc::default();
        self.dropped = [0; 4];
        self.last_report = 0;
    }

    /// A stopped capture is acknowledged only after every accepted frame has
    /// left its encoder and its final store operation has completed.
    pub fn capture_synced(&self) -> Option<bool> {
        if self.hub.state.load().recording {
            return Some(true);
        }
        if self.hub.pending.load(Ordering::Acquire) != 0 {
            return None;
        }
        Some(!self.hub.halted.swap(false, Ordering::AcqRel))
    }

    pub fn sync_state(&self, state: &ReplayState, relay: &InputAudioRelay) {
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
    }

    pub fn publish_quad(
        &self,
        tick: ClockTick,
        snapshot: &StudioSnapshot,
        compositor: &dyn crate::CompositorFrameSink,
    ) {
        for channel in ReplayChannel::ALL {
            if !snapshot.wants_replay_quad(channel)
                || snapshot.contains_input(channel.quad_surface_id())
            {
                continue;
            }
            let follow_source = snapshot.inputs.iter().any(|input| {
                matches!(&input.source, InputSourceConfig::Replay(config) if config.channel == channel)
            });
            let index = channel.index();
            let frame = if follow_source && snapshot.replay.channels[index].quad_view {
                self.hub.source_quads[index].load_full()
            } else {
                let _ = self.quad_senders[index].try_send(QuadJob {
                    hub: self.hub.clone(),
                    tick,
                    production: snapshot.production.clone(),
                    follow_source,
                });
                self.hub.quad_frames[index].load_full()
            };
            if let Some(frame) = frame {
                compositor.submit_input_frame(channel.quad_surface_id(), frame);
            }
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
        self.sync_state(state, relay);
        let halted = self.hub.halted.load(Ordering::Acquire);
        if state.recording && !halted {
            for (camera, id) in state.config.camera_inputs.iter().enumerate() {
                let Some(id) = *id else { continue };
                let count = audio_frames(tick);
                let mut pcm = vec![0.; count * 2];
                relay.read_consumer(AudioTapConsumer::Replay, id, &mut pcm);
                if frame(id).is_none_or(|frame| {
                    let job = Job {
                        hub: self.hub.clone(),
                        state: self.hub.state.load_full(),
                        frame,
                        ms,
                        pcm,
                    };
                    self.hub.pending.fetch_add(1, Ordering::AcqRel);
                    if self.senders[camera].try_send(job).is_err() {
                        self.hub.pending.fetch_sub(1, Ordering::AcqRel);
                        return true;
                    }
                    false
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
        self.quad_senders.clear();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        if let Some(export) = self.export.take() {
            let _ = export.join();
        }
    }
}
