#![allow(dead_code)]

use openmix_audio::{
    AudioBusId, AudioClock, AudioCommand, AudioController, AudioDspRackParams, AudioEngine,
    AudioEngineConfig, AudioInputProducer, AudioMeterSnapshot, AudioTarget, NullAudioDriver,
    NullClockMode,
};
use openmix_core::{AudioControlDelta, InputAudioState, InputId, InputKind};

pub const BLOCK: usize = 256;
pub const RATE: u32 = 48_000;
pub const MASTER: AudioTarget = AudioTarget::Bus(AudioBusId::Master);

pub fn input_state() -> InputAudioState {
    let mut state = InputAudioState::for_kind(InputKind::AudioDevice);
    state.auto_mix = false;
    state.effective_on_air = true;
    state
}

pub fn headless() -> (AudioController, NullAudioDriver, AudioClock) {
    AudioEngine::new_null(AudioEngineConfig::default(), NullClockMode::ManualStep).unwrap()
}

pub struct Rig {
    pub ctl: AudioController,
    pub driver: NullAudioDriver,
    pub producer: AudioInputProducer,
    pub id: InputId,
    pub left: [f32; BLOCK],
    pub right: [f32; BLOCK],
    pub headphones: [[f32; BLOCK]; 2],
}

impl Rig {
    pub fn new(channels: u8) -> Self {
        Self::with_state(channels, input_state())
    }
    pub fn with_state(channels: u8, state: InputAudioState) -> Self {
        let (mut ctl, driver, _) = headless();
        let id = InputId::new();
        ctl.apply_core_delta(AudioControlDelta::InputAdded { id, state })
            .unwrap();
        let producer = ctl.attach_input_stream(id, RATE, channels).unwrap();
        ctl.dispatch(AudioCommand::SetDspChain {
            target: MASTER,
            rack: AudioDspRackParams::default(),
        })
        .unwrap();
        let mut rig = Self {
            ctl,
            driver,
            producer,
            id,
            left: [0.0; BLOCK],
            right: [0.0; BLOCK],
            headphones: [[0.0; BLOCK]; 2],
        };
        let zeros = vec![0.0; BLOCK * usize::from(channels)];
        for _ in 0..4 {
            rig.block(&zeros);
        }
        rig
    }
    pub fn input(&self) -> AudioTarget {
        AudioTarget::Input(self.id)
    }
    pub fn dsp(&mut self, rack: AudioDspRackParams) {
        self.ctl
            .dispatch(AudioCommand::SetDspChain {
                target: self.input(),
                rack,
            })
            .unwrap();
    }
    pub fn cmd(&mut self, command: AudioCommand) {
        self.ctl.dispatch(command).unwrap();
    }
    pub fn block(&mut self, frames: &[f32]) -> AudioMeterSnapshot {
        assert_eq!(self.producer.push_interleaved(frames), BLOCK);
        let [hl, hr] = &mut self.headphones;
        self.driver
            .render_block_with_headphones(&mut self.left, &mut self.right, hl, hr)
            .unwrap()
    }
    pub fn tone(&mut self, freq: f64, amp: f32, blocks: usize) -> f64 {
        let width = usize::from(self.producer.channels());
        let mut pcm = vec![0.0; BLOCK * width];
        let mut power = 0.0;
        let retain = blocks / 2;
        for i in 0..blocks {
            for (j, frame) in pcm.chunks_exact_mut(width).enumerate() {
                frame.fill(sine(i * BLOCK + j, freq, amp, f64::from(RATE)));
            }
            self.block(&pcm);
            if i >= blocks - retain {
                power += self.left.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
            }
        }
        (power / (retain * BLOCK) as f64).sqrt()
    }
}

pub fn sine(sample: usize, hz: f64, amp: f32, rate: f64) -> f32 {
    (std::f64::consts::TAU * sample as f64 * hz / rate).sin() as f32 * amp
}

pub fn close(value: f32, expected: f32, tolerance: f32) {
    assert!(
        (value - expected).abs() <= tolerance,
        "{value} vs {expected} +/- {tolerance}"
    );
}

pub fn active_dsp() -> AudioDspRackParams {
    let mut rack = AudioDspRackParams::default();
    rack.hpf.enabled = true;
    rack.eq_enabled = true;
    for (i, band) in rack.eq_bands.iter_mut().enumerate() {
        band.gain_db = if i % 2 == 0 { 3.0 } else { -3.0 };
    }
    rack.gate.enabled = true;
    rack.compressor.enabled = true;
    rack.limiter.enabled = true;
    rack
}
