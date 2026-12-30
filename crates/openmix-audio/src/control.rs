#![forbid(unsafe_code)]

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use openmix_core::{
    AudioBusState, AudioChannelMode, AudioControlDelta, AudioMeterFrame, HeadphonesState,
    InputAudioState, InputId, LoudnessReading, StereoMeterReading,
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::graph::{
    Command, Fold, InputParams, InputStrip, Reclaimed, RtAudioCommand, STEREO_FOLD, StripParams,
    Target,
};
use crate::meter::{MeterReader, exchange};
use crate::pcm::{AudioClock, BusSink, Ingest};
use crate::{
    AudioBusConsumer, AudioBusId, AudioChannelParams, AudioCommand, AudioDspRackParams,
    AudioEngineConfig, AudioError, AudioGraph, AudioHeadphonesConsumer, AudioInputProducer,
    AudioMeterSnapshot, AudioTarget, ChannelMeter, CrossfadeLaw, EqBandKind, MAX_INPUT_SLOTS,
    MAX_MATRIX_DESTS, MAX_MIX_MINUS_SINKS, MAX_SINKS_PER_BUS, MAX_SOURCE_CHANNELS, MatrixPreset,
    SlotIndex, StereoChannelMode,
};

#[derive(Debug, Clone)]
struct Input {
    id: InputId,
    core: Option<InputAudioState>,
    params: InputParams,
}

#[derive(Debug, Clone)]
struct Bus {
    core: Option<AudioBusState>,
    params: StripParams,
    route: bool,
    sinks: [Option<u16>; MAX_SINKS_PER_BUS],
}

#[derive(Debug, Clone)]
struct State {
    ducking: openmix_core::AutoDuckConfig,
    // These control-thread snapshots contain both core and rack DSP settings.
    // Keep the fixed bank off the stack when constructing or cloning a controller.
    inputs: Box<[Option<Input>]>,
    buses: [Bus; 8],
    hp: StripParams,
    hp_sinks: [Option<u16>; MAX_SINKS_PER_BUS],
    monitor: HeadphonesState,
    core_hp: Option<HeadphonesState>,
    exclusive: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            ducking: openmix_core::AutoDuckConfig::default(),
            inputs: vec![None; MAX_INPUT_SLOTS].into_boxed_slice(),
            buses: std::array::from_fn(|i| {
                let mut params = StripParams::default();
                params.dsp.limiter.enabled = i == 0;
                Bus {
                    core: None,
                    params,
                    route: i != 0,
                    sinks: [None; MAX_SINKS_PER_BUS],
                }
            }),
            hp: StripParams::default(),
            hp_sinks: [None; MAX_SINKS_PER_BUS],
            monitor: HeadphonesState::default(),
            core_hp: None,
            exclusive: false,
        }
    }
}

#[derive(Debug)]
pub struct AudioController {
    config: AudioEngineConfig,
    state: State,
    commands: Producer<Command>,
    reclaim: Consumer<Reclaimed>,
    reader: MeterReader,
    next_sink: u16,
    mix_minus_closed: [Option<Arc<AtomicBool>>; MAX_MIX_MINUS_SINKS],
}

pub(crate) fn engine_parts(
    config: AudioEngineConfig,
) -> Result<(AudioController, AudioGraph, AudioClock), AudioError> {
    if !matches!(config.sample_rate, 44_100 | 48_000 | 96_000) {
        return Err(AudioError::InvalidSampleRate(config.sample_rate));
    }
    if !matches!(config.block_size, 128 | 256 | 512) {
        return Err(AudioError::InvalidBlockSize(config.block_size));
    }
    range("afv_fade_ms", config.afv_fade_ms, 5.0, 50.0)?;
    range("switch_ramp_ms", config.switch_ramp_ms, 5.0, 20.0)?;
    let (commands, command_rx) = RingBuffer::new(1024);
    let (reclaim_tx, reclaim) = RingBuffer::new(128);
    let snapshot = AudioMeterSnapshot {
        telemetry: crate::EngineTelemetry {
            sample_rate: config.sample_rate,
            block_size: config.block_size as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let (publisher, reader) = exchange(&snapshot);
    let clock = AudioClock::new(config.sample_rate);
    clock.advance(0, crate::signal::frames(5.0, config.sample_rate));
    let graph = AudioGraph::new(
        config,
        command_rx,
        reclaim_tx,
        clock.clone(),
        publisher,
        &snapshot,
    );
    Ok((
        AudioController {
            config,
            state: State::default(),
            commands,
            reclaim,
            reader,
            next_sink: 0,
            mix_minus_closed: std::array::from_fn(|_| None),
        },
        graph,
        clock,
    ))
}

pub(crate) fn invalid(field: &'static str, detail: impl Into<String>) -> AudioError {
    AudioError::InvalidParameter {
        field,
        detail: detail.into(),
    }
}

fn range(field: &'static str, x: f32, min: f32, max: f32) -> Result<(), AudioError> {
    if !x.is_finite() {
        return Err(AudioError::NonFiniteParameter { field });
    }
    if !(min..=max).contains(&x) {
        return Err(invalid(field, format!("expected {min}..={max}, got {x}")));
    }
    Ok(())
}

fn validate_channel(p: AudioChannelParams) -> Result<(), AudioError> {
    for (field, value, min, max) in [
        ("gain_db", p.gain_db, -24.0, 24.0),
        ("balance", p.balance, -1.0, 1.0),
        ("left_sub_fader", p.left_sub_fader, 0.0, 1.0),
        ("right_sub_fader", p.right_sub_fader, 0.0, 1.0),
        ("delay_ms", p.delay_ms, 0.0, 500.0),
    ] {
        range(field, value, min, max)?;
    }
    Ok(())
}

fn validate_dsp(p: AudioDspRackParams) -> Result<(), AudioError> {
    p.deesser
        .validate()
        .map_err(|e| invalid("deesser", e.to_string()))?;
    let g = p.gate;
    let c = p.compressor;
    let l = p.limiter;
    for (field, value, min, max) in [
        ("hpf.freq_hz", p.hpf.freq_hz, 20.0, 500.0),
        ("gate.threshold_db", g.threshold_db, -80.0, 0.0),
        ("gate.hysteresis_db", g.hysteresis_db, 0.0, 12.0),
        ("gate.attack_ms", g.attack_ms, 0.1, 50.0),
        ("gate.hold_ms", g.hold_ms, 0.0, 1000.0),
        ("gate.release_ms", g.release_ms, 5.0, 2000.0),
        ("gate.range_db", g.range_db, -80.0, 0.0),
        ("compressor.threshold_db", c.threshold_db, -60.0, 0.0),
        ("compressor.ratio", c.ratio, 1.0, 20.0),
        ("compressor.knee_db", c.knee_db, 0.0, 24.0),
        ("compressor.attack_ms", c.attack_ms, 0.1, 200.0),
        ("compressor.release_ms", c.release_ms, 10.0, 2000.0),
        ("compressor.makeup_db", c.makeup_db, -12.0, 24.0),
        ("limiter.ceiling_dbtp", l.ceiling_dbtp, -12.0, 0.0),
        ("limiter.lookahead_ms", l.lookahead_ms, 1.0, 10.0),
        ("limiter.release_ms", l.release_ms, 10.0, 500.0),
    ] {
        range(field, value, min, max)?;
    }
    for band in p.eq_bands {
        let (freq_min, freq_max, q_min, q_max) = match band.kind {
            EqBandKind::LowShelf => (20.0, 1000.0, 0.4, 4.0),
            EqBandKind::Peaking => (20.0, 20_000.0, 0.3, 12.0),
            EqBandKind::HighShelf => (1000.0, 20_000.0, 0.4, 4.0),
        };
        range("eq.freq_hz", band.freq_hz, freq_min, freq_max)?;
        range("eq.gain_db", band.gain_db, -18.0, 18.0)?;
        range("eq.q", band.q, q_min, q_max)?;
    }
    Ok(())
}

fn fold_down(mode: &AudioChannelMode) -> Result<(StereoChannelMode, Fold), AudioError> {
    let mode = match mode {
        AudioChannelMode::Stereo => StereoChannelMode::Stereo,
        AudioChannelMode::MonoSum => StereoChannelMode::MonoSum,
        AudioChannelMode::LeftOnly => StereoChannelMode::LeftOnly,
        AudioChannelMode::RightOnly => StereoChannelMode::RightOnly,
        AudioChannelMode::SwapLR => StereoChannelMode::SwapLR,
        AudioChannelMode::CustomMatrix(entries) => {
            let mut fold = [[0.0; 2]; MAX_SOURCE_CHANNELS];
            for cell in entries {
                range("matrix_gain", cell.gain, 0.0, 2.0)?;
                let Some(gain) = fold
                    .get_mut(usize::from(cell.source_channel))
                    .and_then(|row| row.get_mut(usize::from(cell.dest_channel)))
                else {
                    return Err(invalid(
                        "matrix_channel",
                        "expected source 0..16 and destination 0..2",
                    ));
                };
                *gain = cell.gain;
            }
            return Ok((StereoChannelMode::Stereo, fold));
        }
    };
    Ok((mode, STEREO_FOLD))
}

fn preset_fold(preset: MatrixPreset) -> Fold {
    use MatrixPreset::{
        DualMono12, MonoCh1ToLR, MonoCh2ToLR, Stereo12, Surround51DownmixItu775, Swap12,
    };
    let mut fold = [[0.0; 2]; MAX_SOURCE_CHANNELS];
    match preset {
        Stereo12 | DualMono12 => return STEREO_FOLD,
        MonoCh1ToLR => fold[0] = [1.0; 2],
        MonoCh2ToLR => fold[1] = [1.0; 2],
        Swap12 => {
            fold[0][1] = 1.0;
            fold[1][0] = 1.0;
        }
        Surround51DownmixItu775 => {
            let k = std::f32::consts::FRAC_1_SQRT_2 * 0.5;
            fold[0][0] = 0.5;
            fold[1][1] = 0.5;
            fold[2] = [k; 2];
            fold[4][0] = k;
            fold[5][1] = k;
        }
    }
    fold
}

impl State {
    fn find(&self, id: InputId) -> Option<usize> {
        self.inputs
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|s| s.id == id))
    }
    fn index(&self, id: InputId) -> Result<usize, AudioError> {
        self.find(id).ok_or(AudioError::UnknownInput(id))
    }
    fn free(&self) -> Result<usize, AudioError> {
        self.inputs
            .iter()
            .position(Option::is_none)
            .ok_or(AudioError::NoFreeInputSlots)
    }
    fn target(&self, target: AudioTarget) -> Result<Target, AudioError> {
        Ok(match target {
            AudioTarget::Input(id) => Target::Input(SlotIndex(self.index(id)? as u16)),
            AudioTarget::Bus(id) => Target::Bus(id.index()),
            AudioTarget::Headphones => Target::Headphones,
        })
    }
    fn read(&self, target: Target) -> StripParams {
        match target {
            Target::Input(i) => {
                self.inputs[usize::from(i.0)]
                    .as_ref()
                    .expect("resolved slot")
                    .params
                    .strip
            }
            Target::Bus(i) => self.buses[i].params,
            Target::Headphones => self.hp,
        }
    }
    fn update(&mut self, target: Target, p: StripParams) -> RtAudioCommand {
        match target {
            Target::Input(i) => {
                let s = self.inputs[usize::from(i.0)]
                    .as_mut()
                    .expect("resolved slot");
                s.params.strip = p;
                RtAudioCommand::Input(i, s.params, None)
            }
            Target::Bus(i) => {
                let b = &mut self.buses[i];
                b.params = p;
                RtAudioCommand::Bus(i, p, b.route)
            }
            Target::Headphones => {
                self.hp = p;
                RtAudioCommand::Headphones(p, self.monitor)
            }
        }
    }
    fn solo_off(&mut self) {
        for i in self.inputs.iter_mut().flatten() {
            i.params.strip.solo = false;
        }
        for b in &mut self.buses {
            b.params.solo = false;
        }
    }
    fn input_delta(
        &mut self,
        id: InputId,
        new: InputAudioState,
        c: AudioEngineConfig,
        out: &mut Vec<Command>,
    ) -> Result<(), AudioError> {
        let existing = self.find(id);
        let i = if let Some(i) = existing {
            i
        } else {
            self.free()?
        };
        let index = SlotIndex(i as u16);
        let entry = self.inputs[i].get_or_insert_with(|| Input {
            id,
            core: None,
            params: InputParams::default(),
        });
        let old = entry.core.as_ref();
        let p = &mut entry.params;
        macro_rules! changed {
            ($from:ident, $($field:tt)+) => {
                if old.is_none_or(|o|o.$from!=new.$from) {p.$($field)+ = new.$from;}
            };
        }
        range("volume", new.volume, 0.0, 100.0)?;
        changed!(volume, strip.fader);
        changed!(gain_db, strip.channel.gain_db);
        changed!(balance, strip.channel.balance);
        changed!(muted, strip.mute);
        changed!(solo, strip.solo);
        changed!(has_audio, strip.enabled);
        changed!(auto_mix, afv);
        changed!(buses, routes);
        if old.is_none_or(|o| o.solo_pfl != new.solo_pfl) {
            p.strip.pfl = Some(new.solo_pfl);
        }
        if old.is_none_or(|o| o.delay_ms != new.delay_ms) {
            p.strip.channel.delay_ms = f32::from(new.delay_ms);
        }
        if old.is_none_or(|o| {
            o.effective_on_air != new.effective_on_air
                || o.auto_mix != new.auto_mix
                || o.muted != new.muted
                || o.has_audio != new.has_audio
        }) && !p.timed
        {
            // Core folds mute into effective_on_air. Keep the last independent video
            // weight while muted so pre-fader/solo and unmute use their own ramps.
            if !new.muted {
                p.video = if new.effective_on_air { 1.0 } else { 0.0 };
            }
        }
        let fold = if old.is_none_or(|o| o.channel_mode != new.channel_mode) {
            let (mode, fold) = fold_down(&new.channel_mode)?;
            p.strip.channel.channel_mode = mode;
            Some(fold)
        } else {
            None
        };
        p.strip.dsp.merge_core(old.map(|o| o.dsp), new.dsp);
        validate_channel(p.strip.channel)?;
        validate_dsp(p.strip.dsp)?;
        let params = *p;
        let engage = old.is_none_or(|o| !o.solo) && new.solo && self.exclusive;
        entry.core = Some(new);
        if engage {
            self.solo_off();
            out.push(Command::Set(RtAudioCommand::SoloAllOff));
        }
        self.inputs[i].as_mut().expect("reserved input").params = params;
        if existing.is_some() {
            // Translate every custom cell on the control thread and publish the
            // completed fixed-size patch together with the channel mode.
            out.push(Command::Set(RtAudioCommand::Input(index, params, fold)));
        } else {
            out.push(Command::Attach(
                index,
                Box::new(InputStrip::new(id, params, fold.unwrap_or(STEREO_FOLD), c)),
            ));
        }
        Ok(())
    }
    fn bus_delta(&mut self, new: AudioBusState, out: &mut Vec<Command>) -> Result<(), AudioError> {
        let index = new.id.index();
        let b = &mut self.buses[index];
        let old = b.core.as_ref();
        let mut p = b.params;
        macro_rules! changed {
            ($from:ident, $($field:tt)+) => {
                if old.is_none_or(|o|o.$from!=new.$from) {p.$($field)+ = new.$from;}
            };
        }
        range("volume", new.volume, 0.0, 100.0)?;
        changed!(volume, fader);
        changed!(gain_db, channel.gain_db);
        changed!(muted, mute);
        if index != 0 {
            changed!(enabled, enabled);
            changed!(solo, solo);
            if old.is_none_or(|o| o.send_to_master != new.send_to_master) {
                b.route = new.send_to_master;
            }
        }
        let engage = index != 0 && old.is_none_or(|o| !o.solo) && new.solo && self.exclusive;
        p.dsp.merge_core(old.map(|o| o.dsp), new.dsp);
        validate_channel(p.channel)?;
        validate_dsp(p.dsp)?;
        b.core = Some(new);
        if engage {
            self.solo_off();
            out.push(Command::Set(RtAudioCommand::SoloAllOff));
        }
        out.push(Command::Set(self.update(Target::Bus(index), p)));
        Ok(())
    }
    fn headphones_delta(
        &mut self,
        new: HeadphonesState,
        out: &mut Vec<Command>,
    ) -> Result<(), AudioError> {
        range("volume", new.volume, 0.0, 100.0)?;
        let mut p = self.hp;
        if self.core_hp.is_none_or(|o| o.volume != new.volume) {
            p.fader = new.volume;
        }
        if self.core_hp.is_none_or(|o| o.muted != new.muted) {
            p.mute = new.muted;
        }
        if self
            .core_hp
            .is_none_or(|o| o.monitor_bus != new.monitor_bus)
        {
            self.monitor.monitor_bus = new.monitor_bus;
        }
        if self.core_hp.is_none_or(|o| o.solo_mode != new.solo_mode) {
            self.monitor.solo_mode = new.solo_mode;
        }
        self.core_hp = Some(new);
        out.push(Command::Set(self.update(Target::Headphones, p)));
        Ok(())
    }
    fn crossfade(
        &mut self,
        from: Option<InputId>,
        to: Option<InputId>,
        p: f32,
        law: CrossfadeLaw,
        out: &mut Vec<Command>,
    ) {
        for (i, input) in self.inputs.iter_mut().enumerate() {
            let Some(input) = input else {
                continue;
            };
            let old = input.params;
            let current = &mut input.params;
            let weight = if from == Some(input.id) && to == Some(input.id) {
                Some(1.0)
            } else if from == Some(input.id) {
                Some(1.0 - p)
            } else if to == Some(input.id) {
                Some(p)
            } else {
                None
            };
            if let Some(weight) = weight {
                current.video = if law == CrossfadeLaw::EqualPower {
                    weight.sqrt()
                } else {
                    weight
                };
                current.timed = p < 1.0;
            } else if old.timed {
                current.timed = false;
                current.video = if input.core.as_ref().is_some_and(|s| s.effective_on_air) {
                    1.0
                } else {
                    0.0
                };
            }
            if old.video != current.video || old.timed != current.timed {
                out.push(Command::Set(RtAudioCommand::Input(
                    SlotIndex(i as u16),
                    *current,
                    None,
                )));
            }
        }
    }
}

impl AudioController {
    fn sync_ducking(&self, state: &State, commands: &mut Vec<Command>) -> Result<(), AudioError> {
        use crate::graph::{DuckEndpoint, RtDuckRule};
        use crate::signal::frames;
        use openmix_core::{AudioDuckEndpoint, MAX_DUCK_RULES, db_to_linear};
        let config = &state.ducking;
        if config.is_default() && self.state.ducking.is_default() {
            return Ok(());
        }
        config
            .validate()
            .map_err(|e| invalid("ducking", e.to_string()))?;
        let resolve = |endpoint| match endpoint {
            AudioDuckEndpoint::Input(id) => state.find(id).map(DuckEndpoint::Input),
            AudioDuckEndpoint::Bus(bus) => Some(DuckEndpoint::Bus(bus.index())),
        };
        let rate = self.config.sample_rate;
        commands.push(Command::Set(RtAudioCommand::DuckingEnabled(config.enabled)));
        for i in 0..MAX_DUCK_RULES {
            let rule = config.rules.get(i).filter(|r| r.enabled).and_then(|r| {
                Some(RtDuckRule {
                    source: resolve(r.source)?,
                    target: resolve(r.target)?,
                    // Comparing linear amplitudes avoids logarithms on the audio thread.
                    threshold: db_to_linear(r.threshold_db),
                    amount: r.duck_amount_db,
                    attack_step: -r.duck_amount_db / frames(r.attack_ms, rate).max(1) as f32,
                    hold: frames(r.hold_ms, rate),
                    release_step: -r.duck_amount_db / frames(r.release_ms, rate).max(1) as f32,
                })
            });
            commands.push(Command::Set(RtAudioCommand::DuckRuleSet(i, rule)));
        }
        Ok(())
    }
    fn commit(&mut self, state: State, commands: Vec<Command>) -> Result<(), AudioError> {
        self.reclaim_retired();
        // Publish the group in one producer commit. A consumer cannot observe
        // a partial group while it is being written or after an overflow.
        let chunk = self
            .commands
            .write_chunk_uninit(commands.len())
            .map_err(|_| AudioError::CommandQueueFull)?;
        chunk.fill_from_iter(commands);
        self.state = state;
        Ok(())
    }

    pub fn apply_core_delta(&mut self, delta: AudioControlDelta) -> Result<(), AudioError> {
        use AudioControlDelta::{
            BusUpdated, FadeToBlackGain, FullSync, HeadphonesUpdated, InputAdded, InputRemoved,
            InputUpdated, TransitionAudioCrossfade,
        };
        let mut state = self.state.clone();
        let mut commands = Vec::new();
        let sync = matches!(
            &delta,
            InputAdded { .. }
                | InputRemoved { .. }
                | FullSync(_)
                | AudioControlDelta::DuckingUpdated { .. }
        );
        match delta {
            AudioControlDelta::DuckingUpdated { config } => state.ducking = config,
            InputAdded { id, state: new } | InputUpdated { id, state: new } => {
                state.input_delta(id, new, self.config, &mut commands)?;
            }
            InputRemoved { id } => {
                if let Some(i) = state.find(id) {
                    state.inputs[i] = None;
                    commands.push(Command::Detach(SlotIndex(i as u16)));
                }
            }
            BusUpdated { state: new } => state.bus_delta(new, &mut commands)?,
            HeadphonesUpdated { state: new } => state.headphones_delta(new, &mut commands)?,
            FadeToBlackGain { gain } => {
                range("ftb_gain", gain, 0.0, 1.0)?;
                commands.push(Command::Set(RtAudioCommand::Ftb(gain)));
            }
            TransitionAudioCrossfade { from, to, progress } => {
                range("progress", progress, 0.0, 1.0)?;
                state.crossfade(from, to, progress, self.config.crossfade_law, &mut commands);
            }
            FullSync(payload) => {
                let payload = *payload;
                state.ducking = payload.ducking;
                if payload.sample_rate_hz != self.config.sample_rate {
                    return Err(invalid(
                        "sample_rate_hz",
                        "full sync requires a graph at the core sample rate",
                    ));
                }
                range("ftb_gain", payload.ftb_gain, 0.0, 1.0)?;
                for (i, s) in state.inputs.iter_mut().enumerate() {
                    if s.as_ref()
                        .is_some_and(|s| !payload.inputs.iter().any(|(id, _)| *id == s.id))
                    {
                        *s = None;
                        commands.push(Command::Detach(SlotIndex(i as u16)));
                    } else if let Some(s) = s
                        && s.params.timed
                    {
                        s.params.timed = false;
                        if let Some((_, new)) = payload.inputs.iter().find(|(id, _)| *id == s.id) {
                            s.params.video = if new.effective_on_air { 1.0 } else { 0.0 };
                        }
                    }
                }
                for (id, new) in payload.inputs {
                    state.input_delta(id, new, self.config, &mut commands)?;
                }
                for b in payload.buses {
                    state.bus_delta(b, &mut commands)?;
                }
                state.headphones_delta(payload.headphones, &mut commands)?;
                commands.push(Command::Set(RtAudioCommand::Ftb(payload.ftb_gain)));
            }
        }
        if sync {
            self.sync_ducking(&state, &mut commands)?;
        }
        self.commit(state, commands)
    }

    pub fn dispatch(&mut self, cmd: AudioCommand) -> Result<(), AudioError> {
        let mut state = self.state.clone();
        let mut commands = Vec::new();
        self.translate(&mut state, cmd, &mut commands)?;
        self.commit(state, commands)
    }

    #[allow(clippy::too_many_lines)]
    fn translate(
        &self,
        state: &mut State,
        cmd: AudioCommand,
        out: &mut Vec<Command>,
    ) -> Result<(), AudioError> {
        use AudioCommand::{
            ApplyMatrixPreset, ClearClip, ResetLoudness, SetAfv, SetBusMasterRoute, SetBusRouting,
            SetBusRoutingMask, SetBusSend, SetChannelParams, SetDspChain, SetFader,
            SetHeadphonesMonitor, SetMatrixCrosspoint, SetMatrixMode, SetMute, SetSolo, SoloAllOff,
            ToggleMute, ToggleSolo,
        };
        let update = match cmd {
            SetFader {
                target,
                value_0_100,
            } => {
                let max = if self.config.allow_fader_overdrive {
                    100.0 * 10_f32.powf(12.0 / 80.0)
                } else {
                    100.0
                };
                range("value_0_100", value_0_100, 0.0, max)?;
                let t = state.target(target)?;
                let mut p = state.read(t);
                p.fader = value_0_100;
                state.update(t, p)
            }
            SetMute { target, .. } | ToggleMute { target } => {
                let t = state.target(target)?;
                let mut p = state.read(t);
                p.mute = if let SetMute { muted, .. } = cmd {
                    muted
                } else {
                    !p.mute
                };
                state.update(t, p)
            }
            SetSolo { target, .. } | ToggleSolo { target } => {
                let t = state.target(target)?;
                if matches!(t, Target::Bus(0) | Target::Headphones) {
                    return Err(invalid("target", "solo requires an input or auxiliary bus"));
                }
                let mut p = state.read(t);
                if let SetSolo {
                    solo, pfl_override, ..
                } = cmd
                {
                    p.solo = solo;
                    p.pfl = pfl_override;
                } else {
                    p.solo = !p.solo;
                }
                if p.solo && state.exclusive {
                    state.solo_off();
                    out.push(Command::Set(RtAudioCommand::SoloAllOff));
                }
                state.update(t, p)
            }
            SoloAllOff => {
                state.solo_off();
                RtAudioCommand::SoloAllOff
            }
            ClearClip { target } => {
                RtAudioCommand::ClearClip(target.map(|t| state.target(t)).transpose()?)
            }
            SetAfv { input_id, enabled } => {
                let i = state.index(input_id)?;
                let s = state.inputs[i].as_mut().expect("resolved input");
                s.params.afv = enabled;
                if !s.params.timed
                    && let Some(c) = &s.core
                {
                    s.params.video = if c.effective_on_air { 1.0 } else { 0.0 };
                }
                RtAudioCommand::Input(SlotIndex(i as u16), s.params, None)
            }
            SetBusRouting { input_id, .. } | SetBusRoutingMask { input_id, .. } => {
                let i = state.index(input_id)?;
                let s = state.inputs[i].as_mut().expect("resolved input");
                if let SetBusRouting { bus, routed, .. } = cmd {
                    s.params.routes.set(bus.routing_flag(), routed);
                }
                if let SetBusRoutingMask { mask, .. } = cmd {
                    s.params.routes = mask;
                }
                RtAudioCommand::Input(SlotIndex(i as u16), s.params, None)
            }
            SetBusSend {
                input_id,
                bus,
                gain_linear,
                mode,
            } => {
                range("gain_linear", gain_linear, 0.0, 2.0)?;
                RtAudioCommand::Send(
                    SlotIndex(state.index(input_id)? as u16),
                    bus.index(),
                    gain_linear,
                    mode,
                )
            }
            SetBusMasterRoute { bus, routed } => {
                if bus == AudioBusId::Master {
                    return Err(invalid("bus", "route requires an auxiliary bus"));
                }
                let index = bus.index();
                state.buses[index].route = routed;
                RtAudioCommand::Bus(index, state.buses[index].params, routed)
            }
            SetChannelParams { target, params } => {
                validate_channel(params)?;
                let t = state.target(target)?;
                if !matches!(t, Target::Input(_)) && params.delay_ms != 0.0 {
                    return Err(invalid("delay_ms", "delay requires an input"));
                }
                let mut p = state.read(t);
                p.channel = params;
                state.update(t, p)
            }
            SetDspChain { target, rack } => {
                validate_dsp(rack)?;
                let t = state.target(target)?;
                if matches!(t, Target::Headphones) {
                    return Err(invalid("target", "DSP requires an input or mix bus"));
                }
                let mut p = state.read(t);
                p.dsp = rack;
                state.update(t, p)
            }
            SetMatrixMode { input_id, mode } => {
                RtAudioCommand::MatrixMode(SlotIndex(state.index(input_id)? as u16), mode)
            }
            SetMatrixCrosspoint {
                input_id,
                src_ch,
                dst_ch,
                cell,
            } => {
                range("gain_linear", cell.gain_linear, 0.0, 3.981_072)?;
                let (src, dst) = (usize::from(src_ch), usize::from(dst_ch));
                if src >= MAX_SOURCE_CHANNELS || dst >= MAX_MATRIX_DESTS {
                    return Err(invalid(
                        "matrix_channel",
                        "expected source 0..16 and destination 0..18",
                    ));
                }
                let gain = if !cell.active {
                    0.0
                } else if cell.invert {
                    -cell.gain_linear
                } else {
                    cell.gain_linear
                };
                RtAudioCommand::MatrixCell(SlotIndex(state.index(input_id)? as u16), src, dst, gain)
            }
            ApplyMatrixPreset { input_id, preset } => {
                let i = state.index(input_id)?;
                let index = SlotIndex(i as u16);
                let s = state.inputs[i].as_mut().expect("resolved input");
                s.params.strip.channel.channel_mode = StereoChannelMode::Stereo;
                RtAudioCommand::Input(index, s.params, Some(preset_fold(preset)))
            }
            SetHeadphonesMonitor {
                monitor_bus,
                solo_mode,
                exclusive_solo,
            } => {
                state.exclusive = exclusive_solo;
                state.monitor.monitor_bus = monitor_bus;
                state.monitor.solo_mode = solo_mode;
                RtAudioCommand::Headphones(state.hp, state.monitor)
            }
            ResetLoudness => RtAudioCommand::ResetLoudness,
        };
        out.push(Command::Set(update));
        Ok(())
    }

    /// Attaches PCM at its declared rate. Matching-rate sources use the exact
    /// sample path for offline rendering and capture synchronized to the engine.
    pub fn attach_input_stream(
        &mut self,
        id: InputId,
        rate: u32,
        channels: u8,
    ) -> Result<AudioInputProducer, AudioError> {
        self.attach_stream(id, rate, channels, false)
    }

    /// Attaches a source with its own clock, enabling drift correction even
    /// when the source and engine share the same nominal rate.
    pub fn attach_clocked_input_stream(
        &mut self,
        id: InputId,
        rate: u32,
        channels: u8,
    ) -> Result<AudioInputProducer, AudioError> {
        self.attach_stream(id, rate, channels, true)
    }

    fn attach_stream(
        &mut self,
        id: InputId,
        rate: u32,
        channels: u8,
        independent_clock: bool,
    ) -> Result<AudioInputProducer, AudioError> {
        if !(8000..=384_000).contains(&rate) {
            return Err(invalid("source_sample_rate", "expected 8000..=384000 Hz"));
        }
        if !(1..=MAX_SOURCE_CHANNELS).contains(&usize::from(channels)) {
            return Err(invalid("source_channels", "expected 1..=16"));
        }
        let mut state = self.state.clone();
        let (ingest, producer) = Ingest::pair(
            id,
            rate,
            channels,
            self.config.sample_rate,
            independent_clock,
        );
        let command = if let Some(i) = state.find(id) {
            Command::Bind(SlotIndex(i as u16), ingest)
        } else {
            let i = state.free()?;
            let params = InputParams::default();
            let mut strip = InputStrip::new(id, params, STEREO_FOLD, self.config);
            strip.ingest = Some(ingest);
            state.inputs[i] = Some(Input {
                id,
                core: None,
                params,
            });
            Command::Attach(SlotIndex(i as u16), Box::new(strip))
        };
        let mut commands = vec![command];
        self.sync_ducking(&state, &mut commands)?;
        self.commit(state, commands)?;
        Ok(producer)
    }

    pub fn attach_input_sink(&mut self, input: InputId) -> Result<AudioBusConsumer, AudioError> {
        let slot = SlotIndex(self.state.index(input)? as u16);
        self.reclaim_retired();
        let (sink, consumer) = BusSink::pair(AudioBusId::Master, self.config.sample_rate);
        self.commands
            .push(Command::AddInputSink(slot, sink))
            .map_err(|_| AudioError::CommandQueueFull)?;
        Ok(consumer)
    }
    /// Call after dropping the tap consumer.
    pub fn detach_input_sink(&mut self, input: InputId) -> Result<(), AudioError> {
        let slot = SlotIndex(self.state.index(input)? as u16);
        self.commands
            .push(Command::RemoveInputSink(slot))
            .map_err(|_| AudioError::CommandQueueFull)
    }
    pub fn attach_bus_sink(
        &mut self,
        bus: AudioBusId,
    ) -> Result<(u16, AudioBusConsumer), AudioError> {
        self.attach_sink(Some(bus))
    }

    /// Attaches a stereo return tap that excludes this input's bus contributions.
    /// Dropping the consumer frees its tap slot for reuse.
    pub fn attach_mix_minus_tap(
        &mut self,
        bus: AudioBusId,
        exclude_input: InputId,
    ) -> Result<AudioBusConsumer, AudioError> {
        let excluded = SlotIndex(self.state.index(exclude_input)? as u16);
        self.reclaim_retired();
        let index = self
            .mix_minus_closed
            .iter()
            .position(|closed| {
                closed
                    .as_ref()
                    .is_none_or(|closed| closed.load(Ordering::Acquire))
            })
            .ok_or(AudioError::MixMinusSinkLimitReached)?;
        let (sink, consumer, closed) = BusSink::pair_mix_minus(bus, self.config.sample_rate);
        self.commands
            .push(Command::AddMixMinusSink(index, bus.index(), excluded, sink))
            .map_err(|_| AudioError::CommandQueueFull)?;
        self.mix_minus_closed[index] = Some(closed);
        Ok(consumer)
    }

    pub fn attach_headphones_sink(&mut self) -> Result<(u16, AudioHeadphonesConsumer), AudioError> {
        let (id, tap) = self.attach_sink(None)?;
        Ok((id, AudioHeadphonesConsumer(tap)))
    }

    fn attach_sink(
        &mut self,
        bus: Option<AudioBusId>,
    ) -> Result<(u16, AudioBusConsumer), AudioError> {
        let mut state = self.state.clone();
        let (index, slots) = if let Some(bus) = bus {
            (bus.index(), &mut state.buses[bus.index()].sinks)
        } else {
            (state.buses.len(), &mut state.hp_sinks)
        };
        let i = slots.iter().position(Option::is_none).ok_or_else(|| {
            bus.map_or_else(
                || invalid("sink", "headphones sink limit reached"),
                |bus| AudioError::BusSinkLimitReached { bus },
            )
        })?;
        let mut id = self.next_sink;
        while slots.contains(&Some(id)) {
            id = id.wrapping_add(1);
        }
        slots[i] = Some(id);
        let (sink, consumer) =
            BusSink::pair(bus.unwrap_or(AudioBusId::Master), self.config.sample_rate);
        self.commit(state, vec![Command::AddSink(index, i, sink)])?;
        self.next_sink = id.wrapping_add(1);
        Ok((id, consumer))
    }

    pub fn detach_bus_sink(&mut self, bus: AudioBusId, id: u16) -> Result<(), AudioError> {
        self.detach_sink(Some(bus), id)
    }

    pub fn detach_headphones_sink(&mut self, id: u16) -> Result<(), AudioError> {
        self.detach_sink(None, id)
    }

    fn detach_sink(&mut self, bus: Option<AudioBusId>, id: u16) -> Result<(), AudioError> {
        let mut state = self.state.clone();
        let (index, slots) = if let Some(bus) = bus {
            (bus.index(), &mut state.buses[bus.index()].sinks)
        } else {
            (state.buses.len(), &mut state.hp_sinks)
        };
        let i = slots
            .iter()
            .position(|s| *s == Some(id))
            .ok_or_else(|| invalid("sink_id", "unknown audio sink"))?;
        slots[i] = None;
        self.commit(state, vec![Command::RemoveSink(index, i)])
    }

    pub fn reclaim_retired(&mut self) -> usize {
        let mut count = 0;
        while let Ok(v) = self.reclaim.pop() {
            v.release();
            count += 1;
        }
        count
    }

    #[must_use]
    pub fn meter_reader(&self) -> MeterReader {
        self.reader.clone()
    }
    #[must_use]
    pub fn meter_snapshot(&self) -> AudioMeterSnapshot {
        self.reader.meter_snapshot()
    }
    #[must_use]
    pub fn export_core_meter_frame(&self) -> AudioMeterFrame {
        frame_from_snapshot(&self.meter_snapshot())
    }

    /// Derives the exported meter frame and the voice auto-switch samples
    /// (`max(L, R)` RMS, pre- and post-fader) from one meter snapshot, so both
    /// views share the same sequence number.
    #[must_use]
    pub fn export_core_meter_frame_and_auto_switch(
        &self,
    ) -> (AudioMeterFrame, Vec<openmix_core::AutoSwitchMeterSample>) {
        let snap = self.meter_snapshot();
        let samples = snap
            .inputs
            .iter()
            .filter(|slot| slot.active)
            .filter_map(|slot| {
                Some(openmix_core::AutoSwitchMeterSample {
                    input_id: slot.input_id?,
                    pre_fader_rms: slot.pre_fader.rms_l.max(slot.pre_fader.rms_r),
                    post_fader_rms: slot.post_fader.rms_l.max(slot.post_fader.rms_r),
                })
            })
            .collect();
        (frame_from_snapshot(&snap), samples)
    }
}

fn frame_from_snapshot(snap: &AudioMeterSnapshot) -> AudioMeterFrame {
    fn levels(m: ChannelMeter) -> StereoMeterReading {
        StereoMeterReading {
            peak_left: m.meter_l,
            peak_right: m.meter_r,
            rms_left: m.rms_l,
            rms_right: m.rms_r,
            clip: m.clip_l || m.clip_r,
            gain_reduction_db: m.gain_reduction_db,
            duck_reduction_db: m.duck_reduction_db,
        }
    }
    let l = snap.master_loudness;
    AudioMeterFrame {
        buses: snap.buses.map(levels),
        master_loudness: LoudnessReading {
            momentary_lufs: l.momentary_lufs,
            short_term_lufs: l.short_term_lufs,
            integrated_lufs: l.integrated_lufs,
            true_peak_dbtp: l.true_peak_l_dbtp.max(l.true_peak_r_dbtp),
        },
        inputs: snap
            .inputs
            .iter()
            .filter(|s| s.active)
            .filter_map(|s| s.input_id.map(|id| (id, levels(s.post_fader))))
            .collect(),
    }
}

#[cfg(test)]
mod parity {
    use super::validate_dsp;
    use openmix_core::{AudioDspConfig, CoreEqBandKind};
    #[test]
    fn core_and_rack_accept_identical_boundaries() {
        macro_rules! check {
            ($d:ident,$field:expr,$lo:expr,$hi:expr) => {
                for (value, valid) in [
                    ($lo, true),
                    ($hi, true),
                    ($lo - 0.125, false),
                    ($hi + 0.125, false),
                    (f32::NAN, false),
                    (f32::INFINITY, false),
                ] {
                    $field = value;
                    assert_eq!(
                        $d.validate().is_ok(),
                        valid,
                        "core {} {value}",
                        stringify!($field)
                    );
                    assert_eq!(
                        validate_dsp($d.into()).is_ok(),
                        valid,
                        "rack {} {value}",
                        stringify!($field)
                    );
                }
                $field = $lo;
                assert!($d.validate().is_ok());
            };
        }
        let mut d = AudioDspConfig::default();
        check!(d, d.hpf_freq_hz, 20.0, 500.0);
        check!(d, d.gate_threshold_db, -80.0, 0.0);
        check!(d, d.comp_threshold_db, -60.0, 0.0);
        check!(d, d.comp_ratio, 1.0, 20.0);
        check!(d, d.limiter_ceiling_db, -12.0, 0.0);
        check!(d, d.eq_low_gain_db, -18.0, 18.0);
        check!(d, d.eq_mid_gain_db, -18.0, 18.0);
        check!(d, d.eq_high_gain_db, -18.0, 18.0);
        check!(d, d.pro.gate_hysteresis_db, 0.0, 12.0);
        check!(d, d.pro.gate_attack_ms, 0.1, 50.0);
        check!(d, d.pro.gate_hold_ms, 0.0, 1000.0);
        check!(d, d.pro.gate_release_ms, 5.0, 2000.0);
        check!(d, d.pro.gate_range_db, -80.0, 0.0);
        check!(d, d.pro.comp_knee_db, 0.0, 24.0);
        check!(d, d.pro.comp_attack_ms, 0.1, 200.0);
        check!(d, d.pro.comp_release_ms, 10.0, 2000.0);
        check!(d, d.pro.comp_makeup_db, -12.0, 24.0);
        check!(d, d.pro.limiter_lookahead_ms, 1.0, 10.0);
        check!(d, d.pro.limiter_release_ms, 10.0, 500.0);
        check!(d, d.pro.deesser.freq_hz, 3000.0, 12000.0);
        check!(d, d.pro.deesser.q, 0.5, 8.0);
        check!(d, d.pro.deesser.threshold_db, -60.0, 0.0);
        check!(d, d.pro.deesser.max_reduction_db, 0.0, 24.0);
        check!(d, d.pro.deesser.attack_ms, 0.2, 20.0);
        check!(d, d.pro.deesser.release_ms, 10.0, 300.0);

        for kind in [
            CoreEqBandKind::LowShelf,
            CoreEqBandKind::HighShelf,
            CoreEqBandKind::Peaking,
        ] {
            let mut d = AudioDspConfig::default();
            let (lo, hi, qlo, qhi) = kind.limits();
            d.pro.eq_bands[1].kind = kind;
            check!(d, d.pro.eq_bands[1].freq_hz, lo, hi);
            check!(d, d.pro.eq_bands[1].q, qlo, qhi);
            check!(d, d.pro.eq_bands[1].gain_db, -18.0, 18.0);
        }
    }
}
