#![forbid(unsafe_code)]

use std::cell::Cell;
use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicU8, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
        fence,
    },
};

use crate::dsp::{Biquad, TruePeak};
use crate::signal::{Stereo, frames, pole};
use crate::{
    AudioMeterSnapshot, ChannelMeter, EngineTelemetry, InputMeterSlot, LoudnessSnapshot,
    MAX_INPUT_SLOTS,
};

impl Default for AudioMeterSnapshot {
    fn default() -> Self {
        Self {
            sequence: 0,
            buses: [ChannelMeter::default(); 8],
            headphones: ChannelMeter::default(),
            master_loudness: LoudnessSnapshot::default(),
            inputs: [InputMeterSlot::default(); MAX_INPUT_SLOTS],
            telemetry: EngineTelemetry::default(),
        }
    }
}

impl Default for LoudnessSnapshot {
    fn default() -> Self {
        Self {
            momentary_lufs: -120.0,
            short_term_lufs: -120.0,
            integrated_lufs: -120.0,
            true_peak_l_dbtp: -120.0,
            true_peak_r_dbtp: -120.0,
            max_true_peak_dbtp: -120.0,
        }
    }
}

// Atomic fields allow the writer to cycle through all three slots even if
// multiple meter observers are preempted mid-read. An observer accepts a copy
// only when the slot's generation remains stable.
#[derive(Debug, Default)]
struct AtomicFloat(AtomicU32);

impl AtomicFloat {
    fn store(&self, value: f32, order: std::sync::atomic::Ordering) {
        self.0.store(value.to_bits(), order);
    }
    fn load(&self, order: std::sync::atomic::Ordering) -> f32 {
        f32::from_bits(self.0.load(order))
    }
}

macro_rules! atomic_reading {
    ($name:ident, $reading:ident, { $($field:ident : $atomic:ty),+ $(,)? }) => {
        #[derive(Debug, Default)]
        struct $name { $($field: $atomic),+ }
        impl $name {
            fn store(&self, value: $reading) { $(self.$field.store(value.$field, Relaxed);)+ }
            fn load(&self) -> $reading { $reading { $($field: self.$field.load(Relaxed)),+ } }
        }
    };
}

atomic_reading!(AtomicLevels, ChannelMeter, {
    peak_l: AtomicFloat, peak_r: AtomicFloat,
    meter_l: AtomicFloat, meter_r: AtomicFloat,
    rms_l: AtomicFloat, rms_r: AtomicFloat,
    peak_hold_l: AtomicFloat, peak_hold_r: AtomicFloat,
    clip_l: AtomicBool, clip_r: AtomicBool,
    gain_reduction_db: AtomicFloat,duck_reduction_db:AtomicFloat,
});

atomic_reading!(AtomicLoudness, LoudnessSnapshot, {
    momentary_lufs: AtomicFloat, short_term_lufs: AtomicFloat, integrated_lufs: AtomicFloat,
    true_peak_l_dbtp: AtomicFloat, true_peak_r_dbtp: AtomicFloat, max_true_peak_dbtp: AtomicFloat,
});

atomic_reading!(AtomicTelemetry, EngineTelemetry, {
    sample_rate: AtomicU32, block_size: AtomicU32,
    callbacks_processed: AtomicU64, samples_processed: AtomicU64,
    output_xruns: AtomicU64, input_underruns: AtomicU64, input_overruns: AtomicU64,
    last_process_us: AtomicU32, max_process_us: AtomicU32, cpu_load_pct: AtomicFloat,
});

#[derive(Debug, Default)]
struct AtomicInput {
    active: AtomicBool,
    has_id: AtomicBool,
    id_low: AtomicU64,
    id_high: AtomicU64,
    pre: AtomicLevels,
    post: AtomicLevels,
    afv: AtomicFloat,
}

impl AtomicInput {
    fn store(&self, input: InputMeterSlot) {
        self.active.store(input.active, Relaxed);
        self.has_id.store(input.input_id.is_some(), Relaxed);
        if let Some(id) = input.input_id {
            let id = id.0.as_u128();
            self.id_low.store(id as u64, Relaxed);
            self.id_high.store((id >> 64) as u64, Relaxed);
        }
        self.pre.store(input.pre_fader);
        self.post.store(input.post_fader);
        self.afv.store(input.effective_afv_gain, Relaxed);
    }

    fn load(&self) -> InputMeterSlot {
        let input_id = self.has_id.load(Relaxed).then(|| {
            let high = u128::from(self.id_high.load(Relaxed));
            let low = u128::from(self.id_low.load(Relaxed));
            openmix_core::InputId(uuid::Uuid::from_u128((high << 64) | low))
        });
        InputMeterSlot {
            active: self.active.load(Relaxed),
            input_id,
            pre_fader: self.pre.load(),
            post_fader: self.post.load(),
            effective_afv_gain: self.afv.load(Relaxed),
        }
    }
}

#[derive(Debug)]
struct Slot {
    generation: AtomicU64,
    sequence: AtomicU64,
    buses: [AtomicLevels; 8],
    headphones: AtomicLevels,
    loudness: AtomicLoudness,
    inputs: [AtomicInput; MAX_INPUT_SLOTS],
    telemetry: AtomicTelemetry,
}

impl Slot {
    fn new(snapshot: &AudioMeterSnapshot) -> Self {
        let slot = Self {
            generation: AtomicU64::new(0),
            sequence: AtomicU64::new(0),
            buses: std::array::from_fn(|_| AtomicLevels::default()),
            headphones: AtomicLevels::default(),
            loudness: AtomicLoudness::default(),
            inputs: std::array::from_fn(|_| AtomicInput::default()),
            telemetry: AtomicTelemetry::default(),
        };
        slot.write(snapshot);
        slot
    }

    fn write(&self, snapshot: &AudioMeterSnapshot) {
        self.generation.fetch_add(1, Relaxed);
        fence(Release);
        self.sequence.store(snapshot.sequence, Relaxed);
        for (slot, meter) in self.buses.iter().zip(snapshot.buses) {
            slot.store(meter);
        }
        self.headphones.store(snapshot.headphones);
        self.loudness.store(snapshot.master_loudness);
        for (slot, input) in self.inputs.iter().zip(snapshot.inputs) {
            slot.store(input);
        }
        self.telemetry.store(snapshot.telemetry);
        self.generation.fetch_add(1, Release);
    }

    fn read(&self) -> Option<AudioMeterSnapshot> {
        let first = self.generation.load(Acquire);
        if first & 1 != 0 {
            return None;
        }
        let snapshot = AudioMeterSnapshot {
            sequence: self.sequence.load(Relaxed),
            buses: self.buses.each_ref().map(AtomicLevels::load),
            headphones: self.headphones.load(),
            master_loudness: self.loudness.load(),
            inputs: self.inputs.each_ref().map(AtomicInput::load),
            telemetry: self.telemetry.load(),
        };
        // A field read from a newer generation synchronizes with the writer's
        // release fence, making its odd generation visible to this final load.
        fence(Acquire);
        (first == self.generation.load(Relaxed)).then_some(snapshot)
    }
}

#[derive(Debug)]
struct TripleBuffer {
    slots: [Slot; 3],
    published: AtomicU8,
}

#[derive(Debug)]
pub(crate) struct MeterWriter(Arc<TripleBuffer>);

/// Independent bounded-time reader. Clone for each observing thread.
#[derive(Debug, Clone)]
pub struct MeterReader {
    buffer: Arc<TripleBuffer>,
    cached: Cell<AudioMeterSnapshot>,
}

pub(crate) fn exchange(snapshot: &AudioMeterSnapshot) -> (MeterWriter, MeterReader) {
    let buffer = Arc::new(TripleBuffer {
        slots: std::array::from_fn(|_| Slot::new(snapshot)),
        published: AtomicU8::new(0),
    });
    (
        MeterWriter(buffer.clone()),
        MeterReader {
            buffer,
            cached: Cell::new(*snapshot),
        },
    )
}

impl MeterWriter {
    pub(crate) fn publish(&mut self, snapshot: &AudioMeterSnapshot) {
        let back = (self.0.published.load(Relaxed) + 1) % 3;
        self.0.slots[usize::from(back)].write(snapshot);
        self.0.published.store(back, Release);
    }
}

impl MeterReader {
    #[must_use]
    pub fn meter_snapshot(&self) -> AudioMeterSnapshot {
        for _ in 0..3 {
            let index = usize::from(self.buffer.published.load(Acquire));
            if let Some(snapshot) = self.buffer.slots[index].read() {
                if snapshot.sequence >= self.cached.get().sequence {
                    self.cached.set(snapshot);
                    return snapshot;
                }
                break;
            }
        }
        self.cached.get()
    }
}

#[derive(Debug, Default)]
pub(crate) struct Levels {
    peak: Stereo,
    ballistic: Stereo,
    mean_square: [f64; 2],
    held: Stereo,
    remaining: [usize; 2],
    clip: [bool; 2],
    streak: [u8; 2],
    gr: f32,
    pub(crate) duck: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MeterTiming {
    alpha: f64,
    decay: f32,
    hold: usize,
}

impl MeterTiming {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            alpha: f64::from(pole(300.0, rate)),
            decay: 10_f32.powf(-1.0 / rate as f32),
            hold: frames(1500.0, rate),
        }
    }
}

impl Levels {
    pub(crate) fn begin(&mut self) {
        self.peak = [0.0; 2];
        self.gr = 0.0;
    }
    pub(crate) fn clear_clip(&mut self) {
        self.clip = [false; 2];
        self.streak = [0; 2];
    }
    pub(crate) fn tick(&mut self, x: Stereo, gr: f32, t: MeterTiming, master: bool) {
        self.gr = self.gr.min(gr);
        for (ch, s) in x.into_iter().enumerate() {
            let a = s.abs();
            self.peak[ch] = self.peak[ch].max(a);
            self.ballistic[ch] = (self.ballistic[ch] * t.decay).max(a);
            self.mean_square[ch] =
                t.alpha * self.mean_square[ch] + (1.0 - t.alpha) * f64::from(a).powi(2);
            if a >= self.held[ch] {
                self.held[ch] = a;
                self.remaining[ch] = t.hold;
            } else if self.remaining[ch] > 0 {
                self.remaining[ch] -= 1;
            } else {
                self.held[ch] = (self.held[ch] * t.decay).max(a);
            }
            self.streak[ch] = if a >= 1.0 {
                self.streak[ch].saturating_add(1)
            } else {
                0
            };
            self.clip[ch] |= self.streak[ch] >= if master { 1 } else { 3 };
        }
    }
    pub(crate) fn read(&self) -> ChannelMeter {
        ChannelMeter {
            peak_l: self.peak[0],
            peak_r: self.peak[1],
            meter_l: self.ballistic[0],
            meter_r: self.ballistic[1],
            rms_l: self.mean_square[0].sqrt() as f32,
            rms_r: self.mean_square[1].sqrt() as f32,
            peak_hold_l: self.held[0],
            peak_hold_r: self.held[1],
            clip_l: self.clip[0],
            clip_r: self.clip[1],
            gain_reduction_db: self.gr,
            duck_reduction_db: self.duck,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Loudness {
    filters: [Biquad; 2],
    detector: TruePeak,
    block_peak: Stereo,
    bins: Box<[(u64, f64)]>,
    total: (u64, f64),
    hop_frames: usize,
    ring: [f64; 30],
    hops: usize,
    head: usize,
    count: usize,
    energy: f64,
    reading: LoudnessSnapshot,
}

fn lufs(power: f64) -> f32 {
    (-0.691 + 10.0 * power.log10()).max(-120.0) as f32
}

fn weights(rate: u32) -> [Biquad; 2] {
    let rate = f64::from(rate);
    let k = (std::f64::consts::PI * 1_681.974_450_955_533 / rate).tan();
    let vh = 10_f64.powf(3.999_843_853_973_347 / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let q = 0.707_175_236_955_419_6;
    let a0 = 1.0 + k / q + k * k;
    let shelf = [
        (vh + vb * k / q + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / q + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q + k * k) / a0,
    ];
    let k = (std::f64::consts::PI * 38.135_470_876_024_44 / rate).tan();
    let q = 0.500_327_037_323_877_3;
    let a0 = 1.0 + k / q + k * k;
    let high = [
        1.0,
        -2.0,
        1.0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q + k * k) / a0,
    ];
    [Biquad::new(shelf), Biquad::new(high)]
}

impl Loudness {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            filters: weights(rate),
            detector: TruePeak::new(),
            block_peak: [0.0; 2],
            bins: vec![(0, 0.0); 1000].into_boxed_slice(),
            total: (0, 0.0),
            hop_frames: rate as usize / 10,
            ring: [0.0; 30],
            hops: 0,
            head: 0,
            count: 0,
            energy: 0.0,
            reading: LoudnessSnapshot::default(),
        }
    }
    pub(crate) fn reset(&mut self) {
        self.bins.fill((0, 0.0));
        self.total = (0, 0.0);
        self.hops = 0;
        self.head = 0;
        self.count = 0;
        self.energy = 0.0;
        self.ring.fill(0.0);
        self.block_peak = [0.0; 2];
        self.detector.reset();
        self.reading = LoudnessSnapshot::default();
    }
    pub(crate) fn tick(&mut self, x: Stereo) {
        let p = self.detector.tick(x);
        for (high, peak) in self.block_peak.iter_mut().zip(p) {
            *high = high.max(peak);
        }
        let y = self.filters[0].tick(x);
        let y = self.filters[1].tick(y);
        self.energy += y.into_iter().map(|s| f64::from(s).powi(2)).sum::<f64>();
        self.count += 1;
        if self.count == self.hop_frames {
            self.hop();
        }
    }
    fn hop(&mut self) {
        self.ring[self.head] = self.energy / self.count as f64;
        self.energy = 0.0;
        self.count = 0;
        self.head = (self.head + 1) % 30;
        self.hops = (self.hops + 1).min(30);
        if self.hops >= 4 {
            let power = (1..=4)
                .map(|i| self.ring[(self.head + 30 - i) % 30])
                .sum::<f64>()
                / 4.0;
            let l = lufs(power);
            self.reading.momentary_lufs = l;
            if l > -70.0 {
                let bin = (((l + 70.0) * 10.0) as usize).min(999);
                self.bins[bin].0 += 1;
                self.bins[bin].1 += power;
                self.total.0 += 1;
                self.total.1 += power;
            }
            if self.total.0 > 0 {
                let gate = lufs(self.total.1 / self.total.0 as f64) - 10.0;
                let start = (((gate + 70.0) * 10.0 + 0.5).floor() as usize).min(1000);
                let (count, sum) = self.bins[start..]
                    .iter()
                    .fold((0, 0.0), |(n, p), &(bn, bp)| (n + bn, p + bp));
                if count > 0 {
                    self.reading.integrated_lufs = lufs(sum / count as f64);
                }
            }
        }
        if self.hops == 30 {
            self.reading.short_term_lufs = lufs(self.ring.iter().sum::<f64>() / 30.0);
        }
    }
    pub(crate) fn finish(&mut self) -> LoudnessSnapshot {
        let [l, r] = self.block_peak.map(|p| (20.0 * p.log10()).max(-120.0));
        self.block_peak = [0.0; 2];
        self.reading.true_peak_l_dbtp = l;
        self.reading.true_peak_r_dbtp = r;
        self.reading.max_true_peak_dbtp = self.reading.max_true_peak_dbtp.max(l).max(r);
        self.reading
    }
}
