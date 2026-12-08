use parking_lot::{Condvar, Mutex};
use std::{collections::VecDeque, sync::Arc, time::Duration};

use crate::VideoFrame;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePolicy {
    LiveDropOldest,
    FileBackpressure,
}

#[derive(Debug)]
struct State<T> {
    frames: VecDeque<T>,
    dropped: u64,
    closed: bool,
}

#[derive(Debug)]
pub struct MediaQueue<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
    capacity: usize,
    policy: QueuePolicy,
}

pub type FrameQueue = MediaQueue<Arc<VideoFrame>>;

impl<T> MediaQueue<T> {
    #[must_use]
    pub fn new(capacity: usize, policy: QueuePolicy) -> Self {
        assert!(capacity > 0);
        Self {
            state: Mutex::new(State {
                frames: VecDeque::with_capacity(capacity),
                dropped: 0,
                closed: false,
            }),
            changed: Condvar::new(),
            capacity,
            policy,
        }
    }

    pub fn try_push(&self, frame: T) -> Result<(), T> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(frame);
        }
        if state.frames.len() == self.capacity {
            if self.policy == QueuePolicy::FileBackpressure {
                return Err(frame);
            }
            state.frames.pop_front();
            state.dropped += 1;
        }
        state.frames.push_back(frame);
        self.changed.notify_one();
        Ok(())
    }

    pub fn push_interruptible(
        &self,
        frame: T,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<(), T> {
        let mut pending = frame;
        loop {
            if cancelled() {
                return Err(pending);
            }
            match self.try_push(pending) {
                Ok(()) => return Ok(()),
                Err(frame) => pending = frame,
            }
            let mut state = self.state.lock();
            if state.closed {
                return Err(pending);
            }
            if state.frames.len() == self.capacity {
                self.changed.wait_for(&mut state, Duration::from_millis(4));
            }
        }
    }

    pub fn pop(&self) -> Option<T> {
        let frame = self.state.lock().frames.pop_front();
        if frame.is_some() {
            self.changed.notify_one();
        }
        frame
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock().frames.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.state.lock().dropped
    }

    pub fn clear(&self) {
        self.state.lock().frames.clear();
        self.changed.notify_all();
    }

    pub fn close(&self) {
        self.state.lock().closed = true;
        self.changed.notify_all();
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CadenceStats {
    pub frames_presented: u64,
    pub frames_repeated_cadence: u64,
    pub frames_dropped_cadence: u64,
    pub frames_starved: u64,
}

#[derive(Debug, Default)]
pub struct FramePacer {
    active: Option<Arc<VideoFrame>>,
    pub stats: CadenceStats,
}

impl FramePacer {
    pub fn reset(&mut self) {
        self.active = None;
    }

    pub fn select_frame(
        &mut self,
        queue: &FrameQueue,
        target: crate::RationalTimestamp,
        master_rate: openmix_core::FrameRate,
    ) -> Option<Arc<VideoFrame>> {
        let target_ns = target.to_nanos();
        let period = crate::RationalTimestamp {
            ticks: 1,
            timebase: crate::Rational::frame_period(master_rate),
        }
        .to_nanos();
        let mut state = queue.state.lock();
        let jitter = (period / 4).min(2_000_000);
        let mut empty = state.frames.is_empty();
        while state
            .frames
            .get(1)
            .is_some_and(|frame| frame.pts.to_nanos() <= target_ns + jitter)
        {
            state.frames.pop_front();
            self.stats.frames_dropped_cadence += 1;
        }
        if state
            .frames
            .front()
            .is_some_and(|frame| frame.pts.to_nanos() <= target_ns + 1)
        {
            self.active = state.frames.pop_front();
            self.stats.frames_presented += 1;
            queue.changed.notify_one();
            empty = false;
        } else if let Some(active) = &self.active {
            let duration = crate::RationalTimestamp {
                ticks: 1,
                timebase: active.duration,
            }
            .to_nanos();
            if empty && target_ns + 1 >= active.pts.to_nanos() + duration {
                self.stats.frames_starved += 1;
            } else {
                self.stats.frames_repeated_cadence += 1;
            }
        } else if empty {
            self.stats.frames_starved += 1;
        }
        if !empty {
            queue.changed.notify_one();
        }
        self.active.clone()
    }
}
