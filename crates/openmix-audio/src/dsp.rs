#![forbid(unsafe_code)]
use std::f64::consts::{FRAC_1_SQRT_2, PI};

use openmix_core::{AudioDspConfig, DeEsserConfig, db_to_linear};

use crate::signal::{Gain, Stereo, Timing, frames, mix, pole, scale, smooth};
use crate::{
    AudioDspRackParams, CompressorParams, EqBandKind, EqBandParams, HpfParams, HpfSlope,
    LimiterParams, NoiseGateParams,
};

pub trait AudioEffect: Send {
    fn reset(&mut self);
    fn process_block(&mut self, left: &mut [f32], right: &mut [f32]);
    fn latency_samples(&self) -> usize {
        0
    }
}

impl Default for AudioDspRackParams {
    fn default() -> Self {
        AudioDspConfig::default().into()
    }
}
impl From<AudioDspConfig> for AudioDspRackParams {
    fn from(d: AudioDspConfig) -> Self {
        let p = d.pro;
        Self {
            hpf: HpfParams {
                enabled: d.hpf_enabled,
                freq_hz: d.hpf_freq_hz,
                slope: p.hpf_slope,
            },
            eq_enabled: d.eq_enabled,
            eq_bands: d.effective_eq_bands(),
            deesser: p.deesser,
            gate: NoiseGateParams {
                enabled: d.gate_enabled,
                threshold_db: d.gate_threshold_db,
                hysteresis_db: p.gate_hysteresis_db,
                attack_ms: p.gate_attack_ms,
                hold_ms: p.gate_hold_ms,
                release_ms: p.gate_release_ms,
                range_db: p.gate_range_db,
            },
            compressor: CompressorParams {
                enabled: d.comp_enabled,
                threshold_db: d.comp_threshold_db,
                ratio: d.comp_ratio,
                knee_db: p.comp_knee_db,
                attack_ms: p.comp_attack_ms,
                release_ms: p.comp_release_ms,
                makeup_db: p.comp_makeup_db,
                auto_makeup: p.comp_auto_makeup,
            },
            limiter: LimiterParams {
                enabled: d.limiter_enabled,
                ceiling_dbtp: d.limiter_ceiling_db,
                lookahead_ms: p.limiter_lookahead_ms,
                release_ms: p.limiter_release_ms,
                true_peak_mode: p.limiter_true_peak,
            },
        }
    }
}
impl AudioDspRackParams {
    pub(crate) fn merge_core(&mut self, old: Option<AudioDspConfig>, new: AudioDspConfig) {
        let new = Self::from(new);
        let Some(old) = old.map(Self::from) else {
            *self = new;
            return;
        };
        // Preserve direct rack edits to fields untouched by this core delta.
        macro_rules! patch {
            ($dst:expr, $prev:expr, $next:expr; $($field:ident),+) => {
                $(if $prev.$field != $next.$field { $dst.$field = $next.$field; })+
            };
        }
        patch!(self, old, new; eq_enabled);
        patch!(self.hpf, old.hpf, new.hpf; enabled, freq_hz, slope);
        for i in 0..5 {
            patch!(self.eq_bands[i], old.eq_bands[i], new.eq_bands[i];
                enabled, kind, freq_hz, q, gain_db);
        }
        patch!(self.deesser, old.deesser, new.deesser;
            enabled, freq_hz, q, threshold_db, max_reduction_db, attack_ms, release_ms);
        patch!(self.gate, old.gate, new.gate;
            enabled, threshold_db, hysteresis_db, attack_ms, hold_ms, release_ms, range_db);
        patch!(self.compressor, old.compressor, new.compressor;
            enabled, threshold_db, ratio, knee_db, attack_ms, release_ms, makeup_db, auto_makeup);
        patch!(self.limiter, old.limiter, new.limiter;
            enabled, ceiling_dbtp, lookahead_ms, release_ms, true_peak_mode);
    }
}
pub(crate) type Coeff = [f64; 5];
const IDENTITY: Coeff = [1.0, 0.0, 0.0, 0.0, 0.0];

#[derive(Debug)]
pub(crate) struct Biquad {
    pub(crate) coeff: Coeff,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl Biquad {
    pub(crate) const fn new(coeff: Coeff) -> Self {
        Self {
            coeff,
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }
    pub(crate) fn tick(&mut self, x: Stereo) -> Stereo {
        let [b0, b1, b2, a1, a2] = self.coeff;
        std::array::from_fn(|ch| {
            let x = f64::from(x[ch]);
            let y = b0 * x + self.z1[ch];
            self.z1[ch] = flush(b1 * x - a1 * y + self.z2[ch]);
            self.z2[ch] = flush(b2 * x - a2 * y);
            y as f32
        })
    }
}

fn flush(x: f64) -> f64 {
    if x.abs() < 1e-20 { 0.0 } else { x }
}

pub(crate) fn filter(rate: u32, hz: f64, q: f64, high: bool) -> Coeff {
    let (s, c) = (2.0 * PI * hz / f64::from(rate)).sin_cos();
    let alpha = s / (2.0 * q);
    let b = if high {
        f64::midpoint(1.0, c)
    } else {
        (1.0 - c) * 0.5
    };
    let b1 = if high { -2.0 * b } else { 2.0 * b };
    normalize([b, b1, b], [1.0 + alpha, -2.0 * c, 1.0 - alpha])
}

fn normalize(b: [f64; 3], a: [f64; 3]) -> Coeff {
    [
        b[0] / a[0],
        b[1] / a[0],
        b[2] / a[0],
        a[1] / a[0],
        a[2] / a[0],
    ]
}

fn eq(rate: u32, band: EqBandParams) -> Coeff {
    if band.gain_db.abs() < 0.001 {
        return IDENTITY;
    }
    let hz = f64::from(band.freq_hz).min(0.45 * f64::from(rate));
    let (s, c) = (2.0 * PI * hz / f64::from(rate)).sin_cos();
    let a = 10_f64.powf(f64::from(band.gain_db) / 40.0);
    let alpha = s / (2.0 * f64::from(band.q));
    let beta = 2.0 * a.sqrt() * alpha;
    let plus = a + 1.0;
    let minus = a - 1.0;
    match band.kind {
        EqBandKind::Peaking => normalize(
            [1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a],
        ),
        EqBandKind::LowShelf => normalize(
            [
                a * (plus - minus * c + beta),
                2.0 * a * (minus - plus * c),
                a * (plus - minus * c - beta),
            ],
            [
                plus + minus * c + beta,
                -2.0 * (minus + plus * c),
                plus + minus * c - beta,
            ],
        ),
        EqBandKind::HighShelf => normalize(
            [
                a * (plus + minus * c + beta),
                -2.0 * a * (minus + plus * c),
                a * (plus + minus * c - beta),
            ],
            [
                plus - minus * c + beta,
                2.0 * (minus - plus * c),
                plus - minus * c - beta,
            ],
        ),
    }
}

/// Steady-state magnitude of just the linear stages, evaluated at z = exp(jw).
#[must_use]
pub fn eq_response_db(dsp: &AudioDspConfig, sample_rate: u32, freq_hz: f32) -> f32 {
    let w = 2.0 * PI * f64::from(freq_hz.clamp(20.0, 20000.0)) / f64::from(sample_rate.max(1));
    let (s, c) = w.sin_cos();
    let power = |a: f64, b: f64, d: f64| ((a + d) * c + b).powi(2) + ((a - d) * s).powi(2);
    let response = |[b0, b1, b2, a1, a2]: Coeff| {
        10.0 * (power(b0, b1, b2) / power(1.0, a1, a2)).max(1e-24).log10()
    };
    let mut db = 0.0;
    if dsp.hpf_enabled {
        db = response(filter(
            sample_rate,
            f64::from(dsp.hpf_freq_hz),
            FRAC_1_SQRT_2,
            true,
        ));
        if dsp.pro.hpf_slope == HpfSlope::Db24PerOct {
            db *= 2.0;
        }
    }
    if dsp.eq_enabled {
        for b in dsp.effective_eq_bands() {
            if b.enabled {
                db += response(eq(sample_rate, b));
            }
        }
    }
    db as f32
}

#[derive(Debug)]
struct FilterStage {
    filter: Biquad,
    target: Coeff,
    change: Gain,
    original: Coeff,
    wet: Gain,
}

impl FilterStage {
    fn new() -> Self {
        Self {
            filter: Biquad::new(IDENTITY),
            target: IDENTITY,
            original: IDENTITY,
            change: Gain::new(1.0),
            wet: Gain::new(0.0),
        }
    }
    fn set(&mut self, target: Coeff, active: bool, timing: Timing, initial: bool) {
        let wet = f32::from(u8::from(active));
        if initial {
            self.filter = Biquad::new(target);
            self.target = target;
            self.wet = Gain::new(wet);
        } else {
            if target != self.target {
                self.original = self.filter.coeff;
                self.target = target;
                self.change = Gain::new(0.0);
                self.change.ramp(1.0, timing.switch, false);
            }
            self.wet.ramp(wet, timing.switch, false);
        }
    }
    fn tick(&mut self, x: Stereo) -> Stereo {
        let wet = self.wet.step();
        if wet == 0.0 {
            self.filter.coeff = self.target;
            self.change = Gain::new(1.0);
            return x;
        }
        let t = f64::from(self.change.step());
        self.filter.coeff = if t == 1.0 {
            self.target
        } else {
            std::array::from_fn(|i| self.original[i] + t * (self.target[i] - self.original[i]))
        };
        mix(x, self.filter.tick(x), wet)
    }
}

#[derive(Debug)]
struct DeEsser {
    band: FilterStage,
    wet: Gain,
    envelope: f32,
    attack: f32,
    release: f32,
    threshold: f32,
    limit: f32,
}
impl DeEsser {
    fn new() -> Self {
        Self {
            band: FilterStage::new(),
            wet: Gain::new(0.0),
            envelope: 0.0,
            attack: 0.0,
            release: 0.0,
            threshold: 0.0,
            limit: 0.0,
        }
    }
    fn set(&mut self, params: DeEsserConfig, timing: Timing, initial: bool) {
        let (sin, cos) =
            (2.0 * PI * (f64::from(params.freq_hz) / f64::from(timing.rate)).min(0.45)).sin_cos();
        let alpha = sin / (2.0 * f64::from(params.q));
        // Constant 0 dB peak RBJ bandpass. Only blend the subtracted band.
        self.band.set(
            normalize([alpha, 0.0, -alpha], [1.0 + alpha, -2.0 * cos, 1.0 - alpha]),
            true,
            timing,
            initial,
        );
        self.attack = pole(params.attack_ms, timing.rate);
        self.release = pole(params.release_ms, timing.rate);
        self.threshold = params.threshold_db;
        self.limit = params.max_reduction_db;
        set_wet(&mut self.wet, params.enabled, timing, initial);
    }
    fn tick(&mut self, x: Stereo) -> (Stereo, f32) {
        let wet = self.wet.step();
        if wet == 0.0 {
            self.envelope = 0.0;
            self.band.filter = Biquad::new(self.band.target);
            return (x, 0.0);
        }
        let bp = self.band.tick(x);
        let level = peak(bp);
        self.envelope = smooth(
            self.envelope,
            level,
            if level > self.envelope {
                self.attack
            } else {
                self.release
            },
        );
        let gr = (self.threshold - 20.0 * self.envelope.max(1e-6).log10()).clamp(-self.limit, 0.0);
        let remove = wet * (1.0 - db_to_linear(gr));
        (std::array::from_fn(|i| x[i] - bp[i] * remove), wet * gr)
    }
}
#[derive(Debug, Clone, Copy)]
enum GatePhase {
    Closed,
    Attack,
    Open,
    Hold(usize),
    Release,
}

#[derive(Debug)]
struct Gate {
    phase: GatePhase,
    gain: f32,
    open: f32,
    close: f32,
    floor: f32,
    attack: f32,
    release: f32,
    hold: usize,
    wet: Gain,
}

impl Gate {
    fn new() -> Self {
        Self {
            phase: GatePhase::Closed,
            gain: 0.01,
            open: 0.0,
            close: 0.0,
            floor: 0.01,
            attack: 0.0,
            release: 0.0,
            hold: 0,
            wet: Gain::new(0.0),
        }
    }
    fn set(&mut self, p: NoiseGateParams, t: Timing, initial: bool) {
        self.open = db_to_linear(p.threshold_db);
        self.close = db_to_linear(p.threshold_db - p.hysteresis_db);
        self.floor = db_to_linear(p.range_db);
        self.attack = 1.0 / frames(p.attack_ms, t.rate).max(1) as f32;
        self.release = pole(p.release_ms, t.rate);
        self.hold = frames(p.hold_ms, t.rate);
        set_wet(&mut self.wet, p.enabled, t, initial);
        if initial {
            self.gain = self.floor;
        }
    }
    fn tick(&mut self, x: Stereo) -> Stereo {
        use GatePhase::{Attack, Closed, Hold, Open, Release};
        let wet = self.wet.step();
        if wet == 0.0 {
            return x;
        }
        let peak = peak(x);
        self.phase = match self.phase {
            Closed | Release if peak >= self.open => Attack,
            Open if peak < self.close && self.hold == 0 => Release,
            Open if peak < self.close => Hold(self.hold),
            Hold(_) if peak >= self.open => Open,
            Hold(0) => Release,
            Hold(n) => Hold(n - 1),
            phase => phase,
        };
        match self.phase {
            Closed => self.gain = self.floor,
            Attack => {
                self.gain = (self.gain + self.attack).min(1.0);
                if self.gain >= 0.999 {
                    self.gain = 1.0;
                    self.phase = Open;
                }
            }
            Open | Hold(_) => self.gain = 1.0,
            Release => {
                self.gain = smooth(self.gain, self.floor, self.release);
                if (self.gain - self.floor).abs() < 1e-5 {
                    self.gain = self.floor;
                    self.phase = Closed;
                }
            }
        }
        scale(x, 1.0 + wet * (self.gain - 1.0))
    }
}

/// Static stereo-linked soft-knee gain reduction in dB.
#[must_use]
pub fn compressor_gain_reduction_db(
    level_db: f32,
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
) -> f32 {
    let delta = level_db - threshold_db;
    let half = knee_db * 0.5;
    let slope = ratio.recip() - 1.0;
    if delta <= -half {
        0.0
    } else if delta >= half {
        slope * delta
    } else {
        slope * (delta + half).powi(2) / (2.0 * knee_db)
    }
}

fn peak(x: Stereo) -> f32 {
    x[0].abs().max(x[1].abs())
}

fn set_wet(wet: &mut Gain, enabled: bool, t: Timing, initial: bool) {
    let value = f32::from(u8::from(enabled));
    if initial {
        *wet = Gain::new(value);
    } else {
        wet.ramp(value, t.switch, false);
    }
}

#[derive(Debug)]
struct Compressor {
    p: CompressorParams,
    gain_db: f32,
    attack: f32,
    release: f32,
    makeup: f32,
    wet: Gain,
}

impl Compressor {
    fn new(p: CompressorParams) -> Self {
        Self {
            p,
            gain_db: 0.0,
            attack: 0.0,
            release: 0.0,
            makeup: 0.0,
            wet: Gain::new(0.0),
        }
    }
    fn set(&mut self, p: CompressorParams, t: Timing, initial: bool) {
        self.p = p;
        self.attack = pole(p.attack_ms, t.rate);
        self.release = pole(p.release_ms, t.rate);
        let auto = if p.auto_makeup {
            (-p.threshold_db * (1.0 - p.ratio.recip()) * 0.5).clamp(0.0, 12.0)
        } else {
            0.0
        };
        self.makeup = p.makeup_db + auto;
        set_wet(&mut self.wet, p.enabled, t, initial);
    }
    fn tick(&mut self, x: Stereo) -> (Stereo, f32) {
        let wet = self.wet.step();
        if wet == 0.0 {
            self.gain_db = 0.0;
            return (x, 0.0);
        }
        let p = self.p;
        let target = compressor_gain_reduction_db(
            20.0 * peak(x).max(1e-6).log10(),
            p.threshold_db,
            p.ratio,
            p.knee_db,
        );
        self.gain_db = smooth(
            self.gain_db,
            target,
            if target < self.gain_db {
                self.attack
            } else {
                self.release
            },
        );
        (
            scale(
                x,
                1.0 + wet * (db_to_linear(self.gain_db + self.makeup) - 1.0),
            ),
            wet * self.gain_db,
        )
    }
}

#[derive(Debug)]
pub(crate) struct TruePeak {
    coeff: [[f32; 12]; 4],
    history: [Stereo; 12],
    pos: usize,
    active: usize,
}

impl TruePeak {
    pub(crate) fn new() -> Self {
        let coeff = std::array::from_fn(|phase| {
            let taps: [f64; 12] = std::array::from_fn(|i| {
                let x = i as f64 - 5.0 - phase as f64 / 4.0;
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    (PI * x).sin() / (PI * x)
                };
                sinc * (0.5 + 0.5 * (PI * x / 6.0).cos())
            });
            let sum: f64 = taps.iter().sum();
            taps.map(|tap| (tap / sum) as f32)
        });
        Self {
            coeff,
            history: [[0.0; 2]; 12],
            pos: 0,
            active: 0,
        }
    }
    pub(crate) fn tick(&mut self, x: Stereo) -> Stereo {
        if x == [0.0; 2] {
            if self.active == 0 {
                return x;
            }
            self.active -= 1;
        } else {
            self.active = self.history.len();
        }
        self.history[self.pos] = x;
        let mut result = x.map(f32::abs);
        let history: [Stereo; 12] = std::array::from_fn(|i| self.history[(self.pos + 12 - i) % 12]);
        for taps in &self.coeff[1..] {
            let mut y = [0.0; 2];
            for (sample, weight) in history.iter().zip(taps) {
                y[0] += sample[0] * weight;
                y[1] += sample[1] * weight;
            }
            for (p, s) in result.iter_mut().zip(y) {
                *p = p.max(s.abs());
            }
        }
        self.pos = (self.pos + 1) % 12;
        result
    }
    pub(crate) fn reset(&mut self) {
        self.history = [[0.0; 2]; 12];
        self.active = 0;
    }
}

#[derive(Debug)]
struct PeakWindow {
    deque: Box<[(u64, f32)]>,
    head: usize,
    tail: usize,
}

impl PeakWindow {
    fn new(cap: usize) -> Self {
        Self {
            deque: vec![(0, 0.0); cap].into_boxed_slice(),
            head: 0,
            tail: 0,
        }
    }
    fn reset(&mut self) {
        self.head = 0;
        self.tail = 0;
    }
    fn push(&mut self, index: u64, peak: f32, width: usize) -> f32 {
        let cap = self.deque.len();
        while self.head != self.tail && index.wrapping_sub(self.deque[self.head].0) >= width as u64
        {
            self.head = (self.head + 1) % cap;
        }
        while self.head != self.tail {
            let last = (self.tail + cap - 1) % cap;
            if self.deque[last].1 > peak {
                break;
            }
            self.tail = last;
        }
        self.deque[self.tail] = (index, peak);
        self.tail = (self.tail + 1) % cap;
        self.deque[self.head].1
    }
}

#[derive(Debug)]
pub(crate) struct Limiter {
    delay: Box<[Stereo]>,
    monitor_delay: Option<Box<[Option<Stereo>]>>,
    pos: usize,
    index: u64,
    window: PeakWindow,
    local_window: PeakWindow,
    peak_history: Box<[f32]>,
    warmed: usize,
    attack: f32,
    detector: TruePeak,
    wet: Gain,
    gain: f32,
    ceiling: f32,
    release: f32,
    lookahead: usize,
    true_peak: bool,
}

impl Limiter {
    fn new(rate: u32) -> Self {
        let max = frames(10.0, rate);
        Self {
            delay: vec![[0.0; 2]; (max + 1).next_power_of_two()].into_boxed_slice(),
            monitor_delay: None,
            pos: 0,
            index: 0,
            window: PeakWindow::new(max + 32),
            local_window: PeakWindow::new(32),
            peak_history: vec![0.0; (max + 1).next_power_of_two()].into_boxed_slice(),
            warmed: 0,
            attack: 0.0,
            detector: TruePeak::new(),
            wet: Gain::new(0.0),
            gain: 1.0,
            ceiling: 1.0,
            release: 0.0,
            lookahead: 0,
            true_peak: true,
        }
    }
    pub(crate) fn enable_monitor(&mut self) {
        self.monitor_delay = Some(vec![None; self.delay.len()].into_boxed_slice());
    }
    fn set(&mut self, p: LimiterParams, t: Timing, initial: bool) {
        let lookahead = frames(p.lookahead_ms, t.rate);
        if self.lookahead != lookahead || self.true_peak != p.true_peak_mode {
            self.window.reset();
            self.local_window.reset();
            self.warmed = 0;
        }
        self.lookahead = lookahead;
        self.attack = (-6.0 / lookahead as f32).exp();
        self.ceiling = db_to_linear(p.ceiling_dbtp);
        self.release = pole(p.release_ms, t.rate);
        self.true_peak = p.true_peak_mode;
        set_wet(&mut self.wet, p.enabled, t, initial);
    }
    pub(crate) fn latency(&self) -> usize {
        if self.wet.value > 0.0 || self.wet.target > 0.0 {
            self.lookahead
        } else {
            0
        }
    }
    pub(crate) fn tick(&mut self, x: Stereo) -> (Stereo, f32) {
        let (post, reduction, _) = self.tick_with_monitor(x, None);
        (post, reduction)
    }
    pub(crate) fn tick_with_monitor(
        &mut self,
        x: Stereo,
        monitor: Option<Stereo>,
    ) -> (Stereo, f32, Option<Stereo>) {
        let mask = self.delay.len() - 1;
        let current = self.pos;
        self.delay[current] = x;
        let tap = current.wrapping_sub(self.lookahead) & mask;
        let delayed = self.delay[tap];
        // The clean monitor uses the bus limiter's lookahead tap and gain.
        // A missing frame selects the corresponding regular bus output.
        let delayed_monitor = self.monitor_delay.as_mut().and_then(|delay| {
            delay[current] = monitor;
            delay[tap]
        });
        self.pos = (current + 1) & mask;
        let wet = self.wet.step();
        if wet == 0.0 {
            self.gain = 1.0;
            if self.warmed != 0 {
                self.window.reset();
                self.local_window.reset();
                self.detector.reset();
                self.warmed = 0;
            }
            return (x, 0.0, monitor);
        }
        let detected = if self.true_peak {
            peak(self.detector.tick(x))
        } else {
            peak(x)
        };
        // Anticipate the peak across the full lookahead. Separately cap gain
        // by the peak in the FIR support at the sample currently leaving the delay.
        self.peak_history[current] = detected;
        let max = self.window.push(self.index, detected, self.lookahead + 13);
        let offset = self.lookahead - if self.true_peak { 12 } else { 0 };
        let local = if self.warmed >= offset {
            self.peak_history[current.wrapping_sub(offset) & mask]
        } else {
            0.0
        };
        let safety = self
            .local_window
            .push(self.index, local, if self.true_peak { 25 } else { 1 });
        self.index = self.index.wrapping_add(1);
        self.warmed = (self.warmed + 1).min(self.peak_history.len());
        let ceiling = if self.true_peak {
            self.ceiling * 0.994
        } else {
            self.ceiling
        };
        let target = (ceiling / max.max(1e-9)).min(1.0);
        let coefficient = if target < self.gain {
            self.attack
        } else {
            self.release
        };
        self.gain = smooth(self.gain, target, coefficient).min(ceiling / safety.max(1e-9));
        let y = scale(delayed, self.gain).map(|s| s.clamp(-ceiling, ceiling));
        let monitored = if wet == 1.0 {
            delayed_monitor.map(|pcm| scale(pcm, self.gain))
        } else if monitor.is_some() || delayed_monitor.is_some() {
            Some(mix(
                monitor.unwrap_or(x),
                delayed_monitor.map_or(y, |pcm| scale(pcm, self.gain)),
                wet,
            ))
        } else {
            None
        };
        (mix(x, y, wet), 20.0 * self.gain.log10() * wet, monitored)
    }
}

#[derive(Debug)]
pub(crate) struct Rack {
    filters: [FilterStage; 7],
    deesser: DeEsser,
    gate: Gate,
    compressor: Compressor,
    pub(crate) limiter: Limiter,
}

impl Rack {
    pub(crate) fn new(p: AudioDspRackParams, t: Timing) -> Self {
        let mut rack = Self {
            filters: std::array::from_fn(|_| FilterStage::new()),
            deesser: DeEsser::new(),
            gate: Gate::new(),
            compressor: Compressor::new(p.compressor),
            limiter: Limiter::new(t.rate),
        };
        rack.set(p, t, true);
        rack
    }
    pub(crate) fn set(&mut self, p: AudioDspRackParams, t: Timing, initial: bool) {
        let coeff = filter(t.rate, f64::from(p.hpf.freq_hz), FRAC_1_SQRT_2, true);
        self.filters[0].set(coeff, p.hpf.enabled, t, initial);
        self.filters[1].set(
            coeff,
            p.hpf.enabled && p.hpf.slope == HpfSlope::Db24PerOct,
            t,
            initial,
        );
        for (stage, band) in self.filters[2..].iter_mut().zip(p.eq_bands) {
            stage.set(
                eq(t.rate, band),
                p.eq_enabled && band.enabled && band.gain_db.abs() >= 0.001,
                t,
                initial,
            );
        }
        self.deesser.set(p.deesser, t, initial);
        self.gate.set(p.gate, t, initial);
        self.compressor.set(p.compressor, t, initial);
        self.limiter.set(p.limiter, t, initial);
    }
    pub(crate) fn tick(&mut self, mut x: Stereo) -> (Stereo, f32) {
        for stage in &mut self.filters {
            x = stage.tick(x);
        }
        let (x, de) = self.deesser.tick(x);
        let (y, comp) = self.compressor.tick(self.gate.tick(x));
        (y, de + comp)
    }
}
