#![forbid(unsafe_code)]

use openmix_core::{
    AudioBusRouting, HeadphonesState, InputId, MAX_DUCK_RULES, SoloMode, db_to_linear,
};
use rtrb::{Consumer, Producer};

use crate::dsp::Rack;
use crate::meter::{Levels, Loudness, MeterTiming, MeterWriter};
use crate::pcm::{AudioClock, BusSink, Ingest, RawFrame};
use crate::signal::{Delay, Gain, Stereo, Timing, mix, pan, scale, stereo_mode, sum};
use crate::{
    AudioChannelParams, AudioDspRackParams, AudioEngineConfig, AudioMeterSnapshot, InputMeterSlot,
    MAX_INPUT_SLOTS, MAX_MATRIX_DESTS, MAX_MIX_MINUS_SINKS, MAX_SINKS_PER_BUS, MAX_SOURCE_CHANNELS,
    MatrixMode, SendMode, SlotIndex, StereoChannelMode,
};

pub(crate) type Fold = [[f32; 2]; MAX_SOURCE_CHANNELS];
pub(crate) const STEREO_FOLD: Fold = {
    let mut fold = [[0.0; 2]; MAX_SOURCE_CHANNELS];
    fold[0][0] = 1.0;
    fold[1][1] = 1.0;
    fold
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct StripParams {
    pub(crate) fader: f32,
    pub(crate) mute: bool,
    pub(crate) enabled: bool,
    pub(crate) solo: bool,
    pub(crate) pfl: Option<bool>,
    pub(crate) channel: AudioChannelParams,
    pub(crate) dsp: AudioDspRackParams,
}

impl Default for StripParams {
    fn default() -> Self {
        Self {
            fader: 100.0,
            mute: false,
            enabled: true,
            solo: false,
            pfl: None,
            channel: AudioChannelParams::default(),
            dsp: AudioDspRackParams::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct InputParams {
    pub(crate) strip: StripParams,
    pub(crate) routes: AudioBusRouting,
    pub(crate) video: f32,
    pub(crate) afv: bool,
    pub(crate) timed: bool,
}

impl Default for InputParams {
    fn default() -> Self {
        Self {
            strip: StripParams::default(),
            routes: AudioBusRouting::MASTER,
            video: 1.0,
            afv: false,
            timed: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Target {
    Input(SlotIndex),
    Bus(usize),
    Headphones,
}

// Inline parameter patches keep heap ownership out of the RT update path.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub(crate) enum Command {
    Attach(SlotIndex, Box<InputStrip>),
    Bind(SlotIndex, Box<Ingest>),
    Detach(SlotIndex),
    AddInputSink(SlotIndex, BusSink),
    RemoveInputSink(SlotIndex),
    AddSink(usize, usize, BusSink),
    AddMixMinusSink(usize, usize, SlotIndex, BusSink),
    RemoveSink(usize, usize),
    Set(RtAudioCommand),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum RtAudioCommand {
    Input(SlotIndex, InputParams, Option<Fold>),
    Bus(usize, StripParams, bool),
    Headphones(StripParams, HeadphonesState),
    MatrixMode(SlotIndex, MatrixMode),
    MatrixCell(SlotIndex, usize, usize, f32),
    Send(SlotIndex, usize, f32, SendMode),
    SoloAllOff,
    Ftb(f32),
    ClearClip(Option<Target>),
    DuckingEnabled(bool),
    DuckRuleSet(usize, Option<RtDuckRule>),
    ResetLoudness,
}

#[derive(Debug)]
pub(crate) enum Reclaimed {
    Strip(Box<InputStrip>),
    Ingest(Box<Ingest>),
    Sink(BusSink),
}

impl Reclaimed {
    pub(crate) fn release(self) {
        match self {
            Self::Strip(x) => drop(x),
            Self::Ingest(x) => drop(x),
            Self::Sink(x) => drop(x),
        }
    }
}

fn flag(value: bool) -> f32 {
    f32::from(u8::from(value))
}

const CHANNEL_MODES: [StereoChannelMode; 5] = [
    StereoChannelMode::Stereo,
    StereoChannelMode::MonoSum,
    StereoChannelMode::LeftOnly,
    StereoChannelMode::RightOnly,
    StereoChannelMode::SwapLR,
];

#[derive(Clone, Copy)]
struct PreGain {
    trim: f32,
    polarity: Stereo,
    mode: StereoChannelMode,
    mode_mix: Option<[f32; 5]>,
}

impl PreGain {
    fn apply(self, x: Stereo) -> Stereo {
        let x = std::array::from_fn(|i| x[i] * self.trim * self.polarity[i]);
        let Some(weights) = self.mode_mix else {
            return stereo_mode(x, self.mode);
        };
        let mut y = [0.0; 2];
        for (w, mode) in weights.into_iter().zip(CHANNEL_MODES) {
            if w != 0.0 {
                sum(&mut y, stereo_mode(x, mode), w);
            }
        }
        y
    }
}

#[derive(Clone, Copy)]
struct BusGain {
    pre: PreGain,
    fader: f32,
    pan: Stereo,
}

impl BusGain {
    const UNITY: Self = Self {
        pre: PreGain {
            trim: 1.0,
            polarity: [1.0; 2],
            mode: StereoChannelMode::Stereo,
            mode_mix: None,
        },
        fader: 1.0,
        pan: [1.0; 2],
    };

    fn apply(self, x: Stereo) -> Stereo {
        self.apply_post(self.pre.apply(x))
    }

    fn apply_post(self, x: Stereo) -> Stereo {
        std::array::from_fn(|i| x[i] * self.fader * self.pan[i])
    }
}

#[derive(Debug)]
struct LevelsAndGain {
    p: StripParams,
    fader: Gain,
    mute: Gain,
    enabled: Gain,
    trim: Gain,
    pad: Gain,
    polarity: [Gain; 2],
    pan: [Gain; 2],
    mode: [Gain; 5],
    mode_transition: usize,
    solo: Gain,
    pfl: Gain,
    headphones: Gain,
}

impl LevelsAndGain {
    fn new(p: StripParams, t: Timing) -> Self {
        let unity = Gain::new(1.0);
        let mut value = Self {
            p,
            fader: unity,
            mute: unity,
            enabled: unity,
            trim: unity,
            pad: unity,
            polarity: [unity; 2],
            pan: [unity; 2],
            mode: [Gain::new(0.0); 5],
            mode_transition: 0,
            solo: unity,
            pfl: unity,
            headphones: unity,
        };
        value.set(p, t, true);
        value
    }
    fn set(&mut self, p: StripParams, t: Timing, initial: bool) {
        let channel = p.channel;
        let balance = pan(channel.balance, channel.pan_law);
        for (gain, target) in [
            (&mut self.fader, (p.fader / 100.0).powi(4)),
            (&mut self.trim, db_to_linear(channel.gain_db)),
        ] {
            if initial {
                *gain = Gain::new(target);
            } else {
                gain.target = target;
            }
        }
        let switches = [
            (&mut self.mute, flag(!p.mute)),
            (&mut self.enabled, flag(p.enabled)),
            (&mut self.pad, if channel.pad_20db { 0.1 } else { 1.0 }),
            (&mut self.headphones, flag(!channel.mute_headphones)),
            (&mut self.solo, flag(p.solo)),
        ];
        for (gain, target) in switches {
            if initial {
                *gain = Gain::new(target);
            } else {
                gain.ramp(target, t.switch, true);
            }
        }
        for (i, (invert, sub)) in [
            (channel.invert_l, channel.left_sub_fader),
            (channel.invert_r, channel.right_sub_fader),
        ]
        .into_iter()
        .enumerate()
        {
            let polarity = if invert { -1.0 } else { 1.0 };
            let pan = balance[i] * sub;
            if initial {
                self.polarity[i] = Gain::new(polarity);
                self.pan[i] = Gain::new(pan);
            } else {
                self.polarity[i].ramp(polarity, t.switch, false);
                self.pan[i].target = pan;
            }
        }
        if !initial && channel.channel_mode != self.p.channel.channel_mode {
            self.mode_transition = t.switch;
        }
        for (i, gain) in self.mode.iter_mut().enumerate() {
            let target = flag(i == channel.channel_mode as usize);
            if initial {
                *gain = Gain::new(target);
            } else {
                gain.ramp(target, t.switch, false);
            }
        }
        self.p = p;
    }
    fn pre(&mut self, x: Stereo, t: Timing) -> Stereo {
        self.pre_gain(t).apply(x)
    }
    fn pre_gain(&mut self, t: Timing) -> PreGain {
        let trim = self.trim.follow(t.alpha) * self.pad.step() * self.enabled.step();
        let polarity = std::array::from_fn(|i| self.polarity[i].step());
        let mode_mix = (self.mode_transition > 0).then(|| {
            self.mode_transition -= 1;
            std::array::from_fn(|i| self.mode[i].step())
        });
        PreGain {
            trim,
            polarity,
            mode: self.p.channel.channel_mode,
            mode_mix,
        }
    }
    fn post(&mut self, x: Stereo, alpha: f32, gain: f32) -> Stereo {
        let gain = self.fader_gain(alpha, gain);
        self.post_pan(x, alpha, gain)
    }
    fn fader_gain(&mut self, alpha: f32, gain: f32) -> f32 {
        self.fader.follow(alpha) * gain
    }
    fn post_pan(&mut self, x: Stereo, alpha: f32, gain: f32) -> Stereo {
        std::array::from_fn(|i| x[i] * gain * self.pan[i].follow(alpha))
    }
    fn solo_tap(
        &mut self,
        pre: Stereo,
        post: Stereo,
        monitor: f32,
        mode: SoloMode,
        t: Timing,
    ) -> Stereo {
        self.pfl.ramp(
            flag(self.p.pfl.unwrap_or(mode == SoloMode::Pfl)),
            t.switch,
            true,
        );
        scale(mix(post, pre, self.pfl.step()), self.solo.step() * monitor)
    }
}

#[derive(Debug)]
struct Route {
    on: Gain,
    gain: Gain,
    pre: Gain,
}

#[derive(Default)]
struct InputMix {
    buses: [Stereo; 9],
    clean_buses: [Stereo; 8],
    solo: Stereo,
    headphones_excluded: [bool; 8],
}

type BusContributions = [Stereo; 8];

#[derive(Debug)]
struct Matrix {
    cells: [[Gain; MAX_MATRIX_DESTS]; MAX_SOURCE_CHANNELS],
    masks: [u32; MAX_SOURCE_CHANNELS],
    rows: u16,
    direct: Gain,
}

impl Matrix {
    fn new() -> Self {
        let mut matrix = Self {
            cells: [[Gain::new(0.0); MAX_MATRIX_DESTS]; MAX_SOURCE_CHANNELS],
            masks: [0; MAX_SOURCE_CHANNELS],
            rows: 0,
            direct: Gain::new(0.0),
        };
        matrix.cell(0, 0, 1.0, 0);
        matrix.cell(1, 1, 1.0, 0);
        matrix
    }
    fn cell(&mut self, src: usize, dst: usize, value: f32, length: usize) {
        self.cells[src][dst].ramp(value, length, false);
        self.rows |= 1 << src;
        self.masks[src] |= 1 << dst;
    }
    fn tick(
        &mut self,
        x: &RawFrame,
        out: &mut InputMix,
        gain: f32,
        monitor: f32,
        mut contribution: Option<&mut BusContributions>,
    ) {
        let mut rows = self.rows;
        while rows != 0 {
            let src = rows.trailing_zeros() as usize;
            rows &= rows - 1;
            let mut dests = self.masks[src];
            while dests != 0 {
                let dst = dests.trailing_zeros() as usize;
                dests &= dests - 1;
                let cell = &mut self.cells[src][dst];
                let weight = cell.step();
                let sample = x[src] * weight * gain;
                let (bus, ch) = (dst / 2, dst % 2);
                out.buses[bus][ch] += sample;
                if bus < out.clean_buses.len() {
                    if let Some(contribution) = &mut contribution {
                        contribution[bus][ch] += sample;
                    }
                    out.clean_buses[bus][ch] += sample * monitor;
                    out.headphones_excluded[bus] |= monitor != 1.0 && weight != 0.0;
                }
                if weight == 0.0 && cell.target == 0.0 {
                    self.masks[src] &= !(1 << dst);
                }
            }
            if self.masks[src] == 0 {
                self.rows &= !(1 << src);
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct InputStrip {
    sink: Option<BusSink>,
    id: InputId,
    pub(crate) ingest: Option<Box<Ingest>>,
    controls: LevelsAndGain,
    params: InputParams,
    routes: [Route; 8],
    afv: Gain,
    fold_from: Fold,
    fold: Fold,
    fold_blend: Gain,
    fold_mask: u16,
    matrix: Matrix,
    delay: Delay,
    dsp: Rack,
    pre: Levels,
    post: Levels,
    detach: Gain,
    retiring: bool,
}

impl InputStrip {
    pub(crate) fn new(id: InputId, p: InputParams, fold: Fold, config: AudioEngineConfig) -> Self {
        let t = config.into();
        let mut delay = Delay::new(config);
        delay.set(
            p.strip.channel.delay_ms * config.sample_rate as f32 / 1000.0,
            true,
        );
        Self {
            id,
            sink: None,
            ingest: None,
            controls: LevelsAndGain::new(p.strip, t),
            params: p,
            routes: std::array::from_fn(|i| Route {
                on: Gain::new(flag(p.routes.bits() & (1 << i) != 0)),
                gain: Gain::new(1.0),
                pre: Gain::new(0.0),
            }),
            afv: Gain::new(if p.afv { p.video } else { 1.0 }),
            fold_from: fold,
            fold,
            fold_blend: Gain::new(1.0),
            fold_mask: Self::fold_mask(fold),
            matrix: Matrix::new(),
            delay,
            dsp: Rack::new(p.strip.dsp, t),
            pre: Levels::default(),
            post: Levels::default(),
            detach: Gain::new(1.0),
            retiring: false,
        }
    }
    fn fold_mask(fold: Fold) -> u16 {
        fold.iter().enumerate().fold(0, |mask, (i, s)| {
            if *s == [0.0; 2] {
                mask
            } else {
                mask | (1 << i)
            }
        })
    }
    fn set_fold(&mut self, fold: Fold, t: Timing) {
        let w = self.fold_blend.value;
        for (from, target) in self.fold_from.iter_mut().zip(self.fold) {
            *from = mix(*from, target, w);
        }
        self.fold_mask = Self::fold_mask(self.fold_from) | Self::fold_mask(fold);
        self.fold = fold;
        self.fold_blend = Gain::new(0.0);
        self.fold_blend.ramp(1.0, t.switch, false);
    }
    fn update(&mut self, p: InputParams, t: Timing) {
        self.controls.set(p.strip, t, false);
        if self.params.strip.dsp != p.strip.dsp {
            self.dsp.set(p.strip.dsp, t, false);
        }
        if self.params.strip.channel.delay_ms != p.strip.channel.delay_ms {
            self.delay.set(
                p.strip.channel.delay_ms * t.rate as f32 / 1000.0,
                self.ingest.is_none(),
            );
        }
        for (i, route) in self.routes.iter_mut().enumerate() {
            route
                .on
                .ramp(flag(p.routes.bits() & (1 << i) != 0), t.switch, false);
        }
        let afv = if p.afv { p.video } else { 1.0 };
        if p.timed && p.afv {
            self.afv.target = afv;
        } else if self.params.timed {
            // Discard the old timed target before starting the cut ramp.
            self.afv = Gain::new(self.afv.value);
            self.afv.ramp(afv, t.afv, true);
        } else {
            self.afv.ramp(afv, t.afv, true);
        }
        self.params = p;
    }
    fn begin(&mut self) -> (u64, u64) {
        self.pre.begin();
        self.post.begin();
        if let Some(ingest) = &mut self.ingest {
            let before = ingest.overruns;
            ingest.begin();
            (ingest.underruns, ingest.overruns - before)
        } else {
            (0, 0)
        }
    }
    fn tick(
        &mut self,
        out: &mut InputMix,
        mode: SoloMode,
        t: Timing,
        m: MeterTiming,
        mut contribution: Option<&mut BusContributions>,
        duck_db: f32,
    ) -> f32 {
        let duck = gain_for_duck(duck_db);
        let x = self
            .ingest
            .as_mut()
            .map_or([0.0; MAX_SOURCE_CHANNELS], |ingest| ingest.tick());
        let detach = self.detach.step();
        let matrix = self.matrix.direct.step();
        let mute = self.controls.mute.step();
        let monitor = self.controls.headphones.step();
        out.headphones_excluded[0] |= monitor != 1.0;
        let afv = if self.params.timed && self.params.afv {
            self.afv.follow(t.alpha)
        } else {
            self.afv.step()
        };
        if matrix != 0.0 || self.matrix.direct.target != 0.0 {
            self.matrix.tick(
                &x,
                out,
                matrix * mute * afv * detach * self.controls.enabled.value * duck,
                monitor,
                contribution.as_deref_mut(),
            );
        }
        let mut raw = [0.0; 2];
        let wet = self.fold_blend.step();
        let mut rows = self.fold_mask;
        while rows != 0 {
            let src = rows.trailing_zeros() as usize;
            rows &= rows - 1;
            sum(
                &mut raw,
                mix(self.fold_from[src], self.fold[src], wet),
                x[src],
            );
        }
        let pre = self.controls.pre(raw, t);
        if let Some(sink) = &mut self.sink {
            sink.push(pre);
        }
        self.pre.tick(pre, 0.0, m, false);
        let (y, comp) = self.dsp.tick(pre);
        let (y, lim) = self.dsp.limiter.tick(y);
        let y = self.delay.tick(y);
        let key = stereo_peak(y);
        let pre = scale(y, duck);
        self.post.duck = duck_db;
        let post = self.controls.post(pre, t.alpha, mute * afv);
        self.post.tick(post, comp + lim, m, false);
        let strip = detach * (1.0 - matrix);
        let tap = self.controls.solo_tap(pre, post, monitor, mode, t);
        sum(&mut out.solo, tap, strip);
        for (i, (route, bus)) in self.routes.iter_mut().zip(&mut out.buses).enumerate() {
            let on = route.on.step();
            let gain = route.gain.follow(t.alpha);
            let pre_wet = route.pre.step();
            if on != 0.0 {
                let send = mix(post, scale(pre, mute), pre_wet);
                let gain = on * gain * strip;
                sum(bus, send, gain);
                if let Some(contribution) = &mut contribution {
                    sum(&mut contribution[i], send, gain);
                }
                sum(&mut out.clean_buses[i], send, gain * monitor);
                out.headphones_excluded[i] |= monitor != 1.0;
            }
        }
        key
    }
    fn snapshot(&self) -> InputMeterSlot {
        InputMeterSlot {
            active: true,
            input_id: Some(self.id),
            pre_fader: self.pre.read(),
            post_fader: self.post.read(),
            effective_afv_gain: self.afv.value,
        }
    }
    fn clear_clip(&mut self) {
        self.pre.clear_clip();
        self.post.clear_clip();
    }
}

#[derive(Debug)]
struct Bus {
    controls: LevelsAndGain,
    dsp: Rack,
    route: Gain,
    meter: Levels,
    sinks: [Option<BusSink>; MAX_SINKS_PER_BUS],
}

struct BusFrame {
    key: f32,
    post: Stereo,
    pre: Stereo,
    monitor: Option<Stereo>,
    linear_gain: BusGain,
}

impl Bus {
    fn new(master: bool, t: Timing) -> Self {
        let mut p = StripParams::default();
        p.dsp.limiter.enabled = master;
        let mut dsp = Rack::new(p.dsp, t);
        dsp.limiter.enable_monitor();
        Self {
            controls: LevelsAndGain::new(p, t),
            dsp,
            route: Gain::new(flag(!master)),
            meter: Levels::default(),
            sinks: std::array::from_fn(|_| None),
        }
    }
    fn update(&mut self, p: StripParams, route: bool, t: Timing) {
        if p.dsp != self.controls.p.dsp {
            self.dsp.set(p.dsp, t, false);
        }
        self.controls.set(p, t, false);
        self.route.ramp(flag(route), t.switch, false);
    }
    #[allow(clippy::too_many_arguments)]
    fn tick(
        &mut self,
        x: Stereo,
        duck_db: f32,
        clean_monitor: Option<Stereo>,
        ftb: f32,
        t: Timing,
        m: MeterTiming,
        master: bool,
    ) -> BusFrame {
        let pre_gain = self.controls.pre_gain(t);
        let (pre, comp) = self.dsp.tick(pre_gain.apply(x));
        let key = stereo_peak(pre);
        // Apply to the program, clean monitor and downstream recording/stream sinks.
        // Keep linear mix-minus returns and per-input pre-fader taps independent.
        let duck = gain_for_duck(duck_db);
        self.meter.duck = duck_db;
        let pre = scale(pre, duck);
        let mute = self.controls.mute.step();
        let gain = self.controls.fader_gain(t.alpha, mute * ftb);
        let linear_gain = BusGain {
            pre: pre_gain,
            fader: gain,
            pan: std::array::from_fn(|i| self.controls.pan[i].follow(t.alpha)),
        };
        let post = linear_gain.apply_post(pre);
        let clean_monitor = clean_monitor.map(|pcm| scale(pcm, gain * duck));
        let (post, lim, monitor) = self.dsp.limiter.tick_with_monitor(post, clean_monitor);
        self.meter.tick(post, comp + lim, m, master);
        for sink in self.sinks.iter_mut().flatten() {
            sink.push(post);
        }
        BusFrame {
            key,
            post,
            pre,
            monitor,
            linear_gain,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExcludedStrip {
    Active(SlotIndex),
    Retiring(usize),
}

#[derive(Debug)]
struct MixMinusSink {
    bus: usize,
    excluded: Option<ExcludedStrip>,
    sink: BusSink,
}

struct MixMinusBlock {
    active: [Option<usize>; MAX_INPUT_SLOTS],
    retiring: [Option<usize>; MAX_INPUT_SLOTS],
    taps: [(usize, Option<usize>); MAX_MIX_MINUS_SINKS],
    count: usize,
    has_master: bool,
}

impl MixMinusBlock {
    fn new(sinks: &[Option<MixMinusSink>; MAX_MIX_MINUS_SINKS]) -> Self {
        let mut block = Self {
            active: [None; MAX_INPUT_SLOTS],
            retiring: [None; MAX_INPUT_SLOTS],
            taps: [(0, None); MAX_MIX_MINUS_SINKS],
            count: 0,
            has_master: false,
        };
        for (index, sink) in sinks.iter().enumerate() {
            let Some(sink) = sink.as_ref().filter(|sink| !sink.sink.is_abandoned()) else {
                continue;
            };
            let contribution = sink.excluded.map(|strip| {
                let entry = match strip {
                    ExcludedStrip::Active(slot) => &mut block.active[usize::from(slot.0)],
                    ExcludedStrip::Retiring(index) => &mut block.retiring[index],
                };
                *entry.get_or_insert(index)
            });
            block.taps[block.count] = (index, contribution);
            block.count += 1;
            block.has_master |= sink.bus == 0;
        }
        block
    }
}

#[derive(Debug)]
pub struct AudioGraph {
    ducking: Ducking,
    config: AudioEngineConfig,
    timing: Timing,
    meter_timing: MeterTiming,
    commands: Consumer<Command>,
    reclaim: Producer<Reclaimed>,
    held_reclaim: Option<Reclaimed>,
    slots: [Option<Box<InputStrip>>; MAX_INPUT_SLOTS],
    retiring: [Option<Box<InputStrip>>; MAX_INPUT_SLOTS],
    buses: [Bus; 8],
    headphones: LevelsAndGain,
    monitor: [Gain; 8],
    solo_mode: SoloMode,
    solo_mix: Gain,
    hp_meter: Levels,
    hp_sinks: [Option<BusSink>; MAX_SINKS_PER_BUS],
    mix_minus_sinks: [Option<MixMinusSink>; MAX_MIX_MINUS_SINKS],
    loudness: Loudness,
    ftb: Gain,
    clock: AudioClock,
    publisher: MeterWriter,
    snapshot: AudioMeterSnapshot,
    host_latency: usize,
}

impl AudioGraph {
    pub(crate) fn new(
        config: AudioEngineConfig,
        commands: Consumer<Command>,
        reclaim: Producer<Reclaimed>,
        clock: AudioClock,
        publisher: MeterWriter,
        snapshot: &AudioMeterSnapshot,
    ) -> Self {
        let timing = config.into();
        Self {
            config,
            timing,
            meter_timing: MeterTiming::new(config.sample_rate),
            ducking: Ducking::default(),
            commands,
            reclaim,
            held_reclaim: None,
            slots: std::array::from_fn(|_| None),
            retiring: std::array::from_fn(|_| None),
            buses: std::array::from_fn(|i| Bus::new(i == 0, timing)),
            headphones: LevelsAndGain::new(StripParams::default(), timing),
            monitor: std::array::from_fn(|i| Gain::new(flag(i == 0))),
            solo_mode: SoloMode::Pfl,
            solo_mix: Gain::new(0.0),
            hp_meter: Levels::default(),
            hp_sinks: std::array::from_fn(|_| None),
            mix_minus_sinks: std::array::from_fn(|_| None),
            loudness: Loudness::new(config.sample_rate),
            ftb: Gain::new(1.0),
            clock,
            publisher,
            snapshot: *snapshot,
            host_latency: 0,
        }
    }
    #[must_use]
    pub const fn block_size(&self) -> usize {
        self.config.block_size
    }
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn recycle(&mut self, value: Reclaimed) {
        if let Err(rtrb::PushError::Full(value)) = self.reclaim.push(value) {
            self.held_reclaim = Some(value);
        }
    }
    fn update_input_sink(&mut self, slot: SlotIndex, sink: Option<BusSink>) {
        let old = if let Some(strip) = &mut self.slots[usize::from(slot.0)] {
            // A replacement tap may have arrived before the old consumer retired.
            if sink.is_none() && !strip.sink.as_ref().is_some_and(BusSink::is_abandoned) {
                return;
            }
            std::mem::replace(&mut strip.sink, sink)
        } else {
            sink
        };
        if let Some(old) = old {
            self.recycle(Reclaimed::Sink(old));
        }
    }
    fn drain(&mut self) {
        if let Some(value) = self.held_reclaim.take() {
            self.recycle(value);
        }
        for consumed in 0..128 {
            // The producer always publishes the enable flag and 16 slots together.
            // Defer the entire patch if it would straddle the callback budget.
            if consumed + MAX_DUCK_RULES >= 128
                && matches!(
                    self.commands.peek(),
                    Ok(Command::Set(RtAudioCommand::DuckingEnabled(_)))
                )
            {
                break;
            }
            if self.held_reclaim.is_some() {
                break;
            }
            if matches!(self.commands.peek(), Ok(Command::Detach(_)))
                && self.retiring.iter().all(Option::is_some)
            {
                break;
            }
            let Ok(command) = self.commands.pop() else {
                break;
            };
            match command {
                Command::Attach(slot, strip) => {
                    if let Some(old) = self.slots[usize::from(slot.0)].replace(strip) {
                        self.recycle(Reclaimed::Strip(old));
                    }
                }
                Command::Bind(slot, ingest) => {
                    let retired = if let Some(strip) = &mut self.slots[usize::from(slot.0)] {
                        strip.ingest.replace(ingest)
                    } else {
                        Some(ingest)
                    };
                    if let Some(old) = retired {
                        old.close();
                        self.recycle(Reclaimed::Ingest(old));
                    }
                }
                Command::Detach(slot) => {
                    self.ducking.detach(usize::from(slot.0));
                    if let Some(mut strip) = self.slots[usize::from(slot.0)].take() {
                        if let Some(ingest) = &strip.ingest {
                            ingest.close();
                        }
                        strip.detach.ramp(0.0, self.timing.switch, true);
                        strip.retiring = true;
                        // The queue guard above ensures a retirement slot is available.
                        if let Some(index) = self.retiring.iter().position(Option::is_none) {
                            self.retiring[index] = Some(strip);
                            self.move_exclusion(
                                ExcludedStrip::Active(slot),
                                Some(ExcludedStrip::Retiring(index)),
                            );
                        } else {
                            self.recycle(Reclaimed::Strip(strip));
                        }
                    }
                }
                Command::AddInputSink(slot, sink) => self.update_input_sink(slot, Some(sink)),
                Command::RemoveInputSink(slot) => self.update_input_sink(slot, None),
                Command::AddSink(bus, index, sink) => {
                    if let Some(old) = self.sinks(bus)[index].replace(sink) {
                        self.recycle(Reclaimed::Sink(old));
                    }
                }
                Command::AddMixMinusSink(index, bus, excluded, sink) => {
                    let tap = MixMinusSink {
                        bus,
                        excluded: Some(ExcludedStrip::Active(excluded)),
                        sink,
                    };
                    if let Some(old) = self.mix_minus_sinks[index].replace(tap) {
                        self.recycle(Reclaimed::Sink(old.sink));
                    }
                }
                Command::RemoveSink(bus, index) => {
                    if let Some(old) = self.sinks(bus)[index].take() {
                        self.recycle(Reclaimed::Sink(old));
                    }
                }
                Command::Set(command) => self.update(&command),
            }
        }
        self.finish_drain();
    }
    fn finish_drain(&mut self) {
        for index in 0..self.mix_minus_sinks.len() {
            if self.held_reclaim.is_some() {
                break;
            }
            if self.mix_minus_sinks[index]
                .as_ref()
                .is_some_and(|tap| tap.sink.is_abandoned())
                && let Some(tap) = self.mix_minus_sinks[index].take()
            {
                self.recycle(Reclaimed::Sink(tap.sink));
            }
        }
        let solo = self
            .slots
            .iter()
            .flatten()
            .chain(self.retiring.iter().flatten())
            .any(|s| s.params.strip.solo && !s.retiring)
            || self.buses[1..].iter().any(|bus| bus.controls.p.solo);
        self.solo_mix.ramp(flag(solo), self.timing.switch, true);
    }
    fn move_exclusion(&mut self, from: ExcludedStrip, to: Option<ExcludedStrip>) {
        for tap in self.mix_minus_sinks.iter_mut().flatten() {
            if tap.excluded == Some(from) {
                tap.excluded = to;
            }
        }
    }
    fn sinks(&mut self, bus: usize) -> &mut [Option<BusSink>; MAX_SINKS_PER_BUS] {
        if bus == self.buses.len() {
            &mut self.hp_sinks
        } else {
            &mut self.buses[bus].sinks
        }
    }
    fn update(&mut self, command: &RtAudioCommand) {
        let t = self.timing;
        let slots = &mut self.slots;

        match *command {
            RtAudioCommand::Input(index, p, fold) => {
                if let Some(s) = slots[usize::from(index.0)].as_deref_mut() {
                    s.update(p, t);
                    if let Some(fold) = fold {
                        s.set_fold(fold, t);
                    }
                }
            }
            RtAudioCommand::Bus(index, p, route) => self.buses[index].update(p, route, t),
            RtAudioCommand::Headphones(p, hp) => {
                self.headphones.set(p, t, false);
                self.solo_mode = hp.solo_mode;
                for (i, g) in self.monitor.iter_mut().enumerate() {
                    g.ramp(flag(i == hp.monitor_bus.index()), t.switch, true);
                }
            }
            RtAudioCommand::MatrixMode(index, mode) => {
                if let Some(s) = slots[usize::from(index.0)].as_deref_mut() {
                    s.matrix.direct.ramp(
                        flag(mode == MatrixMode::DirectBusMatrix),
                        t.switch,
                        false,
                    );
                }
            }
            RtAudioCommand::MatrixCell(index, src, dst, value) => {
                if let Some(s) = slots[usize::from(index.0)].as_deref_mut() {
                    s.matrix.cell(src, dst, value, t.switch);
                }
            }
            RtAudioCommand::Send(index, bus, gain, mode) => {
                if let Some(s) = slots[usize::from(index.0)].as_deref_mut() {
                    s.routes[bus].gain.target = gain;
                    s.routes[bus]
                        .pre
                        .ramp(flag(mode == SendMode::PreFader), t.switch, false);
                }
            }
            RtAudioCommand::SoloAllOff => {
                for s in self.slots.iter_mut().flatten() {
                    let mut p = s.params;
                    p.strip.solo = false;
                    s.update(p, t);
                }
                for bus in &mut self.buses[1..] {
                    let mut p = bus.controls.p;
                    p.solo = false;
                    bus.update(p, bus.route.target != 0.0, t);
                }
            }
            RtAudioCommand::Ftb(gain) => self.ftb.target = gain,
            RtAudioCommand::ClearClip(target) => self.clear_clip(target),
            RtAudioCommand::DuckingEnabled(on) => self.ducking.enabled = on,
            RtAudioCommand::DuckRuleSet(i, r) => self.ducking.set(i, r),
            RtAudioCommand::ResetLoudness => self.loudness.reset(),
        }
    }
    fn clear_clip(&mut self, target: Option<Target>) {
        match target {
            Some(Target::Input(index)) => {
                if let Some(s) = &mut self.slots[usize::from(index.0)] {
                    s.clear_clip();
                }
            }
            Some(Target::Bus(i)) => self.buses[i].meter.clear_clip(),
            Some(Target::Headphones) => self.hp_meter.clear_clip(),
            None => {
                for s in self.slots.iter_mut().flatten() {
                    s.clear_clip();
                }
                for b in &mut self.buses {
                    b.meter.clear_clip();
                }
                self.hp_meter.clear_clip();
            }
        }
    }
    fn mix_inputs(
        &mut self,
        active: &[usize],
        retiring: &[usize],
        mix_minus: &MixMinusBlock,
        inputs: &mut InputMix,
        contributions: &mut [BusContributions; MAX_MIX_MINUS_SINKS],
    ) {
        let t = self.timing;
        let m = self.meter_timing;
        for &index in active {
            if let Some(strip) = &mut self.slots[index] {
                let contribution = mix_minus.active[index].map(|i| &mut contributions[i]);
                self.ducking.prev_input_key[index] = strip.tick(
                    inputs,
                    self.solo_mode,
                    t,
                    m,
                    contribution,
                    self.ducking.input_duck_db[index],
                );
            }
        }
        for &index in retiring {
            if let Some(strip) = &mut self.retiring[index] {
                let contribution = mix_minus.retiring[index].map(|i| &mut contributions[i]);
                strip.tick(inputs, self.solo_mode, t, m, contribution, strip.post.duck);
            }
        }
    }
    fn publish_mix_minus(
        &mut self,
        mix_minus: &MixMinusBlock,
        contributions: &[BusContributions; MAX_MIX_MINUS_SINKS],
        return_pre: &BusContributions,
        bus_gains: &[BusGain; 8],
        route_gains: &[f32; 8],
    ) {
        for &(index, contribution) in &mix_minus.taps[..mix_minus.count] {
            let Some(tap) = &mut self.mix_minus_sinks[index] else {
                continue;
            };
            let mut pcm = return_pre[tap.bus];
            if let Some(contribution) = contribution {
                let excluded = &contributions[contribution];
                let mut total = excluded[tap.bus];
                if tap.bus == 0 {
                    for i in 1..bus_gains.len() {
                        sum(&mut total, bus_gains[i].apply(excluded[i]), route_gains[i]);
                    }
                }
                sum(&mut pcm, total, -1.0);
            }
            tap.sink.push(
                bus_gains[tap.bus]
                    .apply(pcm)
                    .map(|sample| sample.clamp(-1.0, 1.0)),
            );
        }
    }
    fn tick(
        &mut self,
        active: &[usize],
        retiring: &[usize],
        mix_minus: &MixMinusBlock,
    ) -> (Stereo, Stereo) {
        let t = self.timing;
        let m = self.meter_timing;
        self.ducking.tick();
        let mut inputs = InputMix::default();
        let mut contributions = [[[0.0; 2]; 8]; MAX_MIX_MINUS_SINKS];
        self.mix_inputs(active, retiring, mix_minus, &mut inputs, &mut contributions);
        let mut master = inputs.buses[0];
        let mut return_pre: BusContributions = std::array::from_fn(|i| inputs.buses[i]);
        let mut bus_gains = [BusGain::UNITY; 8];
        let mut route_gains = [0.0; 8];
        for (i, bus) in self.buses.iter_mut().enumerate().skip(1) {
            let clean = inputs.headphones_excluded[i].then_some(inputs.clean_buses[i]);
            let BusFrame {
                key,
                post,
                pre,
                monitor,
                linear_gain,
            } = bus.tick(
                inputs.buses[i],
                self.ducking.bus_duck_db[i],
                clean,
                1.0,
                t,
                m,
                false,
            );
            self.ducking.prev_bus_key[i] = key;
            inputs.buses[i] = post;
            let route = bus.route.step();
            sum(&mut master, post, route);
            bus_gains[i] = linear_gain;
            route_gains[i] = route;
            if mix_minus.has_master {
                // The return path uses the live linear controls. Compressor, EQ
                // and limiter state belong to the shared program bus.
                let aux = linear_gain.apply(return_pre[i]);
                sum(&mut return_pre[0], aux, route);
            }
            // The selected auxiliary monitor uses its regular bus output. Only its
            // contribution to the clean Master monitor is filtered here.
            sum(&mut inputs.clean_buses[0], monitor.unwrap_or(post), route);
            inputs.headphones_excluded[0] |= route != 0.0 && monitor.is_some();
            let monitor = bus.controls.headphones.step();
            let tap = bus.controls.solo_tap(pre, post, monitor, self.solo_mode, t);
            sum(&mut inputs.solo, tap, 1.0);
        }
        let clean = inputs.headphones_excluded[0].then_some(inputs.clean_buses[0]);
        let BusFrame {
            key,
            post: master,
            monitor,
            linear_gain,
            ..
        } = self.buses[0].tick(
            master,
            self.ducking.bus_duck_db[0],
            clean,
            self.ftb.follow(t.alpha),
            t,
            m,
            true,
        );
        self.ducking.prev_bus_key[0] = key;
        bus_gains[0] = linear_gain;
        self.publish_mix_minus(
            mix_minus,
            &contributions,
            &return_pre,
            &bus_gains,
            &route_gains,
        );
        inputs.buses[0] = monitor.unwrap_or(master);
        self.loudness.tick(master);
        let mut normal = [0.0; 2];
        for (gain, pcm) in self.monitor.iter_mut().zip(inputs.buses) {
            sum(&mut normal, pcm, gain.step());
        }
        let mut hp = mix(normal, inputs.solo, self.solo_mix.step());
        sum(&mut hp, inputs.buses[8], 1.0);
        let hp = self.headphones.pre(hp, t);
        let mute = self.headphones.mute.step();
        let hp = self.headphones.post(hp, t.alpha, mute);
        self.hp_meter.tick(hp, 0.0, m, false);
        for sink in self.hp_sinks.iter_mut().flatten() {
            sink.push(hp);
        }
        (master, hp)
    }
    /// Renders exactly one configured block. Invalid lengths are silenced.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.render(left, right, None);
    }
    /// Renders Master and Headphones from the same graph tick.
    pub fn process_block_with_headphones(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        hp_l: &mut [f32],
        hp_r: &mut [f32],
    ) {
        self.render(left, right, Some((hp_l, hp_r)));
    }
    pub(crate) fn render(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        mut hp: Option<(&mut [f32], &mut [f32])>,
    ) {
        let n = self.block_size();
        if left.len() != n
            || right.len() != n
            || hp
                .as_ref()
                .is_some_and(|(l, r)| l.len() != n || r.len() != n)
        {
            left.fill(0.0);
            right.fill(0.0);
            if let Some((l, r)) = hp {
                l.fill(0.0);
                r.fill(0.0);
            }
            return;
        }
        let _denormals = crate::signal::DenormalGuard::new();
        self.drain();
        let mix_minus = MixMinusBlock::new(&self.mix_minus_sinks);
        let mut underruns = 0;
        let mut overruns = 0;
        let mut active = [0; MAX_INPUT_SLOTS];
        let mut retiring = [0; MAX_INPUT_SLOTS];
        let mut counts = [0; 2];
        for (group, (slots, indices)) in [
            (&mut self.slots, &mut active),
            (&mut self.retiring, &mut retiring),
        ]
        .into_iter()
        .enumerate()
        {
            for (index, slot) in slots.iter_mut().enumerate() {
                if let Some(strip) = slot {
                    indices[counts[group]] = index;
                    counts[group] += 1;
                    let (u, o) = strip.begin();
                    underruns += u;
                    overruns += o;
                }
            }
        }
        for b in &mut self.buses {
            b.meter.begin();
        }
        self.hp_meter.begin();
        for (i, (l, r)) in left.iter_mut().zip(right).enumerate() {
            let (master, headphones) =
                self.tick(&active[..counts[0]], &retiring[..counts[1]], &mix_minus);
            [*l, *r] = master;
            if let Some((hl, hr)) = &mut hp {
                [hl[i], hr[i]] = headphones;
            }
        }
        let total = self
            .slots
            .iter()
            .flatten()
            .chain(self.retiring.iter().flatten())
            .filter_map(|s| s.ingest.as_ref())
            .map(|i| i.underruns)
            .sum::<u64>();
        self.snapshot.telemetry.input_underruns += total - underruns;
        self.snapshot.telemetry.input_overruns += overruns;
        for i in 0..self.retiring.len() {
            if self.held_reclaim.is_some() {
                break;
            }
            if self.retiring[i]
                .as_ref()
                .is_some_and(|s| s.detach.value == 0.0)
                && let Some(strip) = self.retiring[i].take()
            {
                self.move_exclusion(ExcludedStrip::Retiring(i), None);
                self.recycle(Reclaimed::Strip(strip));
            }
        }
        self.clock
            .advance(n, self.host_latency + self.buses[0].dsp.limiter.latency());
        self.snapshot.sequence += 1;
        self.snapshot.telemetry.callbacks_processed += 1;
        self.snapshot.telemetry.samples_processed = self.clock.samples_processed();
        self.snapshot.buses = std::array::from_fn(|i| self.buses[i].meter.read());
        self.snapshot.headphones = self.hp_meter.read();
        self.snapshot.inputs = std::array::from_fn(|i| {
            self.slots[i]
                .as_ref()
                .map_or_else(InputMeterSlot::default, |s| s.snapshot())
        });
        self.snapshot.master_loudness = self.loudness.finish();
        self.publisher.publish(&self.snapshot);
    }
    #[cfg(any(feature = "cpal-backend", all(windows, feature = "wasapi-backend")))]
    pub(crate) fn set_host_latency(&mut self, frames: usize) {
        self.host_latency = frames;
    }

    #[cfg(any(feature = "cpal-backend", all(windows, feature = "wasapi-backend")))]
    pub(crate) fn output_xrun(&mut self) {
        self.snapshot.telemetry.output_xruns += 1;
    }

    pub(crate) fn record_process_time(&mut self, micros: u32) {
        let telemetry = &mut self.snapshot.telemetry;
        telemetry.last_process_us = micros;
        telemetry.max_process_us = telemetry.max_process_us.max(micros);
        telemetry.cpu_load_pct = micros as f32 * self.config.sample_rate as f32
            / (self.config.block_size as f32 * 10_000.0);
    }

    pub(crate) fn last_snapshot(&self) -> AudioMeterSnapshot {
        self.snapshot
    }
}

fn stereo_peak(x: Stereo) -> f32 {
    x[0].abs().max(x[1].abs())
}
fn gain_for_duck(db: f32) -> f32 {
    if db == 0.0 { 1.0 } else { db_to_linear(db) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DuckEndpoint {
    Input(usize),
    Bus(usize),
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct RtDuckRule {
    pub source: DuckEndpoint,
    pub target: DuckEndpoint,
    pub threshold: f32,
    pub amount: f32,
    pub attack_step: f32,
    pub hold: usize,
    pub release_step: f32,
}

#[derive(Debug, Default, Clone, Copy)]
struct DuckEnvelope {
    gain_db: f32,
    hold_remaining: usize,
    active_duck_db: f32,
}
impl DuckEnvelope {
    fn tick(&mut self, r: RtDuckRule, enabled: bool, key: f32) -> f32 {
        if enabled && key >= r.threshold {
            self.active_duck_db = r.amount;
            self.hold_remaining = r.hold;
        } else if enabled && self.hold_remaining > 0 {
            self.hold_remaining -= 1;
        } else {
            self.active_duck_db = 0.0;
            self.hold_remaining = 0;
        }
        self.gain_db += (self.active_duck_db - self.gain_db).clamp(-r.attack_step, r.release_step);
        self.gain_db
    }
}
#[derive(Debug, Default, Clone, Copy)]
struct DuckSlot {
    rule: Option<RtDuckRule>,
    env: DuckEnvelope,
}

// A removed rule must release independently of active rules sharing its target.
// Keep the tail on the destination even when a slot is immediately reused.
#[derive(Debug, Default, Clone, Copy)]
struct DuckTail {
    gain_db: f32,
    step: f32,
}

impl DuckTail {
    fn release(&mut self, gain_db: f32, step: f32) {
        if gain_db < self.gain_db {
            *self = Self { gain_db, step };
        }
    }
    fn tick(&mut self) -> f32 {
        self.gain_db = (self.gain_db + self.step).min(0.0);
        self.gain_db
    }
}

#[derive(Debug)]
struct Ducking {
    enabled: bool,
    running: bool,
    slots: [DuckSlot; MAX_DUCK_RULES],
    prev_input_key: [f32; MAX_INPUT_SLOTS],
    prev_bus_key: [f32; 8],
    input_duck_db: [f32; MAX_INPUT_SLOTS],
    bus_duck_db: [f32; 8],
    input_tails: [DuckTail; MAX_INPUT_SLOTS],
    bus_tails: [DuckTail; 8],
}
impl Default for Ducking {
    fn default() -> Self {
        Self {
            enabled: false,
            running: false,
            slots: [DuckSlot::default(); MAX_DUCK_RULES],
            prev_input_key: [0.0; MAX_INPUT_SLOTS],
            prev_bus_key: [0.0; 8],
            input_duck_db: [0.0; MAX_INPUT_SLOTS],
            bus_duck_db: [0.0; 8],
            input_tails: [DuckTail::default(); MAX_INPUT_SLOTS],
            bus_tails: [DuckTail::default(); 8],
        }
    }
}
impl Ducking {
    fn detach(&mut self, i: usize) {
        self.prev_input_key[i] = 0.0;
        self.input_duck_db[i] = 0.0;
        self.input_tails[i] = DuckTail::default();
        for slot in &mut self.slots {
            if slot
                .rule
                .is_some_and(|r| r.target == DuckEndpoint::Input(i))
            {
                *slot = DuckSlot::default();
            }
        }
    }
    fn set(&mut self, i: usize, rule: Option<RtDuckRule>) {
        let slot = &mut self.slots[i];
        if let Some(old) = slot.rule
            && rule.is_none_or(|r| r.target != old.target || r.source != old.source)
        {
            let tail = match old.target {
                DuckEndpoint::Input(j) => &mut self.input_tails[j],
                DuckEndpoint::Bus(j) => &mut self.bus_tails[j],
            };
            tail.release(slot.env.gain_db, old.release_step);
            slot.env = DuckEnvelope::default();
        }
        slot.rule = rule;
        self.running = true;
    }
    // Read all previous keys before any strip writes the next sample. Even
    // cross-coupled bus/input routes have a one-sample causal delay.
    fn tick(&mut self) {
        if !self.running {
            return;
        }
        self.running = false;
        for (db, tail) in self
            .input_duck_db
            .iter_mut()
            .zip(&mut self.input_tails)
            .chain(self.bus_duck_db.iter_mut().zip(&mut self.bus_tails))
        {
            *db = tail.tick();
            self.running |= *db < 0.0;
        }
        for slot in &mut self.slots {
            let Some(r) = slot.rule else { continue };
            self.running = true;
            let key = match r.source {
                DuckEndpoint::Input(i) => self.prev_input_key[i],
                DuckEndpoint::Bus(i) => self.prev_bus_key[i],
            };
            let db = slot.env.tick(r, self.enabled, key);
            let dest = match r.target {
                DuckEndpoint::Input(i) => &mut self.input_duck_db[i],
                DuckEndpoint::Bus(i) => &mut self.bus_duck_db[i],
            };
            *dest = dest.min(db);
        }
    }
}
