#![forbid(unsafe_code)]

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use openmix_core::InputId;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::dsp::{Biquad, filter};
use crate::signal::{Gain, Stereo, frames, mix, sanitize};
use crate::{AudioBusId, MAX_SOURCE_CHANNELS};

const INGEST_CAP: usize = 8192;
const SINK_CAP: usize = 16_384;
pub(crate) type RawFrame = [f32; MAX_SOURCE_CHANNELS];

#[derive(Debug)]
struct ClockState {
    rate: u32,
    samples: AtomicU64,
    latency: AtomicU32,
}

#[derive(Debug, Clone)]
pub struct AudioClock(Arc<ClockState>);

impl AudioClock {
    pub(crate) fn new(rate: u32) -> Self {
        Self(Arc::new(ClockState {
            rate,
            samples: AtomicU64::new(0),
            latency: AtomicU32::new(0),
        }))
    }
    pub(crate) fn advance(&self, n: usize, latency: usize) {
        self.0.latency.store(latency as u32, Ordering::Release);
        self.0.samples.fetch_add(n as u64, Ordering::Release);
    }
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.0.rate
    }
    #[must_use]
    pub fn samples_processed(&self) -> u64 {
        self.0.samples.load(Ordering::Acquire)
    }
    #[must_use]
    pub fn now_pts_us(&self) -> i64 {
        i64::try_from(
            u128::from(self.samples_processed()) * 1_000_000 / u128::from(self.sample_rate()),
        )
        .unwrap_or(i64::MAX)
    }
    #[must_use]
    pub fn output_latency_samples(&self) -> u32 {
        self.0.latency.load(Ordering::Acquire)
    }
}

#[derive(Debug)]
pub struct AudioInputProducer {
    ring: Producer<RawFrame>,
    id: InputId,
    rate: u32,
    channels: u8,
    closed: Arc<AtomicBool>,
}

impl AudioInputProducer {
    pub fn push_interleaved(&mut self, samples: &[f32]) -> usize {
        let count = self.available_frames();
        let mut pushed = 0;
        for frame in samples.chunks_exact(usize::from(self.channels)).take(count) {
            let mut full = [0.0; MAX_SOURCE_CHANNELS];
            full[..frame.len()].copy_from_slice(frame);
            if self.ring.push(full).is_err() {
                break;
            }
            pushed += 1;
        }
        pushed
    }
    #[must_use]
    pub fn available_frames(&self) -> usize {
        if self.closed.load(Ordering::Acquire) || self.ring.is_abandoned() {
            0
        } else {
            self.ring.slots()
        }
    }
    #[must_use]
    pub fn capacity_frames(&self) -> usize {
        INGEST_CAP
    }
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    #[must_use]
    pub fn channels(&self) -> u8 {
        self.channels
    }
    #[must_use]
    pub fn input_id(&self) -> InputId {
        self.id
    }
}

#[derive(Debug)]
pub struct AudioBusConsumer {
    ring: Consumer<Stereo>,
    bus: AudioBusId,
    rate: u32,
    read: u64,
    drops: Arc<AtomicU64>,
    closed: Option<Arc<AtomicBool>>,
}

impl Drop for AudioBusConsumer {
    fn drop(&mut self) {
        if let Some(closed) = &self.closed {
            closed.store(true, Ordering::Release);
        }
    }
}

impl AudioBusConsumer {
    pub fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize {
        let count = self.ring.slots();
        let mut popped = 0;
        for frame in dst.as_chunks_mut::<2>().0.iter_mut().take(count) {
            let Ok(x) = self.ring.pop() else { break };
            frame.copy_from_slice(&x);
            popped += 1;
        }
        self.read += popped as u64;
        popped
    }
    #[must_use]
    pub fn available_frames(&self) -> usize {
        self.ring.slots()
    }
    #[must_use]
    pub fn bus(&self) -> AudioBusId {
        self.bus
    }
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    #[must_use]
    pub fn samples_read(&self) -> u64 {
        self.read
    }
    #[must_use]
    pub fn dropped_frames(&self) -> u64 {
        self.drops.load(Ordering::Relaxed)
    }
}

/// Stereo PCM tap from the dedicated Headphones mix.
#[derive(Debug)]
pub struct AudioHeadphonesConsumer(pub(crate) AudioBusConsumer);

impl AudioHeadphonesConsumer {
    pub fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize {
        self.0.pop_stereo_interleaved(dst)
    }
    #[must_use]
    pub fn available_frames(&self) -> usize {
        self.0.available_frames()
    }
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.0.sample_rate()
    }
    #[must_use]
    pub fn samples_read(&self) -> u64 {
        self.0.samples_read()
    }
    #[must_use]
    pub fn dropped_frames(&self) -> u64 {
        self.0.dropped_frames()
    }
}

#[derive(Debug)]
pub(crate) struct BusSink {
    ring: Producer<Stereo>,
    drops: Arc<AtomicU64>,
}

impl BusSink {
    pub(crate) fn pair(bus: AudioBusId, rate: u32) -> (Self, AudioBusConsumer) {
        let (producer, consumer) = RingBuffer::new(SINK_CAP);
        let drops = Arc::new(AtomicU64::new(0));
        (
            Self {
                ring: producer,
                drops: drops.clone(),
            },
            AudioBusConsumer {
                ring: consumer,
                bus,
                rate,
                read: 0,
                drops,
                closed: None,
            },
        )
    }
    pub(crate) fn pair_mix_minus(
        bus: AudioBusId,
        rate: u32,
    ) -> (Self, AudioBusConsumer, Arc<AtomicBool>) {
        let (sink, mut consumer) = Self::pair(bus, rate);
        let closed = Arc::new(AtomicBool::new(false));
        consumer.closed = Some(closed.clone());
        (sink, consumer, closed)
    }

    pub(crate) fn is_abandoned(&self) -> bool {
        self.ring.is_abandoned()
    }

    pub(crate) fn push(&mut self, x: Stereo) {
        if self.ring.push(x).is_err() {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Debug)]
pub(crate) struct Ingest {
    ring: Consumer<RawFrame>,
    closed: Arc<AtomicBool>,
    pub(crate) width: usize,
    rate_ratio: f64,
    step: f64,
    position: f64,
    integral: f64,
    fill: f64,
    target: usize,
    direct: bool,
    ready: bool,
    history: [RawFrame; 4],
    anti_alias: Option<[Biquad; 8]>,
    last: RawFrame,
    gap_origin: RawFrame,
    gap: Gain,
    recovery: Gain,
    fade: usize,
    pub(crate) underruns: u64,
    pub(crate) overruns: u64,
}

impl Ingest {
    pub(crate) fn pair(
        id: InputId,
        rate: u32,
        channels: u8,
        engine_rate: u32,
        independent_clock: bool,
    ) -> (Box<Self>, AudioInputProducer) {
        let (producer, consumer) = RingBuffer::new(INGEST_CAP);
        let closed = Arc::new(AtomicBool::new(false));
        let ratio = f64::from(rate) / f64::from(engine_rate);
        let anti_alias = (rate > engine_rate).then(|| {
            let c = filter(
                rate,
                0.45 * f64::from(engine_rate),
                std::f64::consts::FRAC_1_SQRT_2,
                false,
            );
            std::array::from_fn(|_| Biquad::new(c))
        });
        let target = frames(20.0, rate).clamp(4, INGEST_CAP / 2);
        let ingest = Self {
            ring: consumer,
            closed: closed.clone(),
            width: usize::from(channels),
            rate_ratio: ratio,
            step: ratio,
            position: 0.0,
            integral: 0.0,
            fill: target as f64,
            target,
            direct: rate == engine_rate && !independent_clock,
            ready: false,
            history: [[0.0; MAX_SOURCE_CHANNELS]; 4],
            anti_alias,
            last: [0.0; MAX_SOURCE_CHANNELS],
            gap_origin: [0.0; MAX_SOURCE_CHANNELS],
            gap: Gain::new(0.0),
            recovery: Gain::new(0.0),
            fade: frames(5.0, engine_rate),
            underruns: 0,
            overruns: 0,
        };
        (
            Box::new(ingest),
            AudioInputProducer {
                ring: producer,
                id,
                rate,
                channels,
                closed,
            },
        )
    }
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
    fn pop(&mut self) -> Option<RawFrame> {
        let mut x = self.ring.pop().ok()?;
        for a in &mut x[..self.width] {
            *a = sanitize(*a);
        }
        if let Some(filters) = &mut self.anti_alias {
            for (f, pair) in filters
                .iter_mut()
                .zip(x.as_chunks_mut::<2>().0)
                .take(self.width.div_ceil(2))
            {
                *pair = f.tick(*pair);
            }
        }
        Some(x)
    }
    #[cfg(test)]
    pub(crate) fn queued_frames(&self) -> usize {
        self.ring.slots()
    }

    pub(crate) fn begin(&mut self) {
        let mut available = self.ring.slots();
        if available > INGEST_CAP * 85 / 100 {
            if let Ok(chunk) = self.ring.read_chunk(available - self.target) {
                chunk.commit_all();
            }
            available = self.target;
            self.overruns += 1;
            self.ready = false;
            self.fade_from_last();
        }
        if self.direct {
            return;
        }
        self.fill += 0.05 * (available as f64 - self.fill);
        let error = (self.fill - self.target as f64) / self.target as f64;
        self.integral = (self.integral + 0.000_02 * error).clamp(-0.002, 0.002);
        self.step =
            self.rate_ratio * (1.0 + (0.0005 * error + self.integral).clamp(-0.0025, 0.0025));
    }
    fn fade_from_last(&mut self) {
        self.gap_origin = self.last;
        self.gap = Gain::new(1.0);
        self.gap.ramp(0.0, self.fade, false);
    }
    fn underrun(&mut self) -> RawFrame {
        if self.ready {
            self.ready = false;
            self.underruns += 1;
            self.fade_from_last();
        }
        let gain = self.gap.step();
        let mut y = [0.0; MAX_SOURCE_CHANNELS];
        for (dst, old) in y[..self.width].iter_mut().zip(self.gap_origin) {
            *dst = old * gain;
        }
        self.last = y;
        y
    }
    fn prime(&mut self) -> bool {
        let threshold = if self.underruns == 0 && self.overruns == 0 {
            3
        } else {
            self.target / 2
        };
        if self.ring.slots() < threshold {
            return false;
        }
        let Some(x) = self.pop() else {
            return false;
        };
        let Some(y) = self.pop() else {
            return false;
        };
        let Some(z) = self.pop() else {
            return false;
        };
        self.history = [x, x, y, z];
        self.position = 0.0;
        self.ready = true;
        if self.underruns + self.overruns > 0 {
            self.gap_origin = self.last;
            self.recovery = Gain::new(0.0);
            self.recovery.ramp(1.0, self.fade, false);
        } else {
            self.recovery = Gain::new(1.0);
        }
        true
    }
    pub(crate) fn tick(&mut self) -> RawFrame {
        if self.direct {
            let recovering = self.underruns + self.overruns > 0;
            if !self.ready && recovering && self.ring.slots() < self.target / 2 {
                return self.underrun();
            }
            if let Some(x) = self.pop() {
                if !self.ready {
                    self.ready = true;
                    if recovering {
                        self.gap_origin = self.last;
                        self.recovery = Gain::new(0.0);
                        self.recovery.ramp(1.0, self.fade, false);
                    } else {
                        self.recovery = Gain::new(1.0);
                    }
                }
                return self.crossfade(x);
            }
            return self.underrun();
        }
        if !self.ready && !self.prime() {
            return self.underrun();
        }
        while self.position >= 1.0 {
            let Some(x) = self.pop() else {
                return self.underrun();
            };
            self.history.rotate_left(1);
            self.history[3] = x;
            self.position -= 1.0;
        }
        let [prev, center, next, far] = &self.history;
        let t = self.position as f32;
        let mut y = [0.0; MAX_SOURCE_CHANNELS];
        for i in 0..self.width {
            let c1 = 0.5 * (next[i] - prev[i]);
            let c2 = prev[i] - 2.5 * center[i] + 2.0 * next[i] - 0.5 * far[i];
            let c3 = 0.5 * (far[i] - prev[i]) + 1.5 * (center[i] - next[i]);
            y[i] = ((c3 * t + c2) * t + c1) * t + center[i];
        }
        self.position += self.step;
        self.crossfade(y)
    }
    fn crossfade(&mut self, mut x: RawFrame) -> RawFrame {
        let wet = self.recovery.step();
        if wet != 1.0 {
            for (pair, old) in x
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(self.gap_origin.as_chunks::<2>().0)
                .take(self.width.div_ceil(2))
            {
                *pair = mix(*old, *pair, wet);
            }
        }
        self.last = x;
        x
    }
}
