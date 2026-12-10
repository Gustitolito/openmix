#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

mod common;

use std::f64::consts::{SQRT_2, TAU};

use common::{BLOCK, RATE, active_dsp, headless, input_state, sine};
use openmix_audio::{
    AudioBackend, AudioBusConsumer, AudioBusId, AudioChannelParams, AudioCommand, AudioController,
    AudioError, AudioGraph, AudioInputProducer, AudioTarget, MAX_MIX_MINUS_SINKS,
};
use openmix_core::{AudioControlDelta, InputId};

const MASTER: AudioBusId = AudioBusId::Master;
const AUX: AudioBusId = AudioBusId::BusA;
const HOST: f64 = 1000.0;
const GUEST_1: f64 = 440.0;
const GUEST_2: f64 = 1700.0;
const AMPLITUDE: f32 = 0.25;
const WINDOW: usize = 4800;
// Smoothed f32 gains can settle a few millionths from the commanded level.
const RMS_TOLERANCE: f64 = 1e-5;

fn source(ctl: &mut AudioController, bus: AudioBusId) -> AudioInputProducer {
    let id = InputId::new();
    let mut state = input_state();
    state.buses = bus.routing_flag();
    ctl.apply_core_delta(AudioControlDelta::InputAdded { id, state })
        .unwrap();
    ctl.attach_input_stream(id, RATE, 2).unwrap()
}

fn render(
    graph: &mut AudioGraph,
    sources: &mut [(&mut AudioInputProducer, f64)],
    taps: &mut [&mut AudioBusConsumer],
) -> Vec<Vec<f32>> {
    let mut output = vec![Vec::with_capacity(WINDOW * 2); taps.len()];
    let (mut left, mut right) = ([0.0; BLOCK], [0.0; BLOCK]);
    let silence = [0.0; BLOCK * 2];
    let mut pcm = silence;
    // Settle the bus fader, pan and fade-to-black smoothing before measuring.
    for _ in 0..32 {
        for (producer, _) in &mut *sources {
            assert_eq!(producer.push_interleaved(&silence), BLOCK);
        }
        graph.process_block(&mut left, &mut right);
        for tap in &mut *taps {
            assert_eq!(tap.pop_stereo_interleaved(&mut pcm), BLOCK);
        }
    }
    for start in (0..WINDOW).step_by(BLOCK) {
        for (producer, hz) in &mut *sources {
            for (i, frame) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                frame.fill(sine(start + i, *hz, AMPLITUDE, f64::from(RATE)));
            }
            assert_eq!(producer.push_interleaved(&pcm), BLOCK);
        }
        graph.process_block(&mut left, &mut right);
        for (tap, samples) in taps.iter_mut().zip(&mut output) {
            assert_eq!(tap.pop_stereo_interleaved(&mut pcm), BLOCK);
            samples.extend_from_slice(&pcm[..2 * BLOCK.min(WINDOW - start)]);
        }
    }
    output
}

fn assert_mix(samples: &[f32], excluded_hz: f64, retained: &[(f64, [f64; 2])]) {
    assert_eq!(samples.len(), 2 * WINDOW);
    for channel in 0..2 {
        let tone_rms = |hz: f64| {
            let (mut sin, mut cos) = (0.0, 0.0);
            for (i, &sample) in samples.iter().skip(channel).step_by(2).enumerate() {
                let (s, c) = (TAU * i as f64 * hz / f64::from(RATE)).sin_cos();
                sin += f64::from(sample) * s;
                cos += f64::from(sample) * c;
            }
            sin.hypot(cos) * SQRT_2 / WINDOW as f64
        };
        let excluded_dbfs = 20.0 * tone_rms(excluded_hz).log10();
        assert!(
            excluded_dbfs < -120.0,
            "excluded tone leaked at {excluded_dbfs} dBFS"
        );
        for (hz, gain) in retained {
            let expected = f64::from(AMPLITUDE) * gain[channel] / SQRT_2;
            let actual = tone_rms(*hz);
            assert!(
                (actual - expected).abs() < RMS_TOLERANCE,
                "{hz} Hz: {actual} vs {expected}"
            );
        }
        let rms = (samples
            .iter()
            .skip(channel)
            .step_by(2)
            .map(|&sample| f64::from(sample).powi(2))
            .sum::<f64>()
            / WINDOW as f64)
            .sqrt();
        let expected_power = retained
            .iter()
            .map(|(_, gain)| (f64::from(AMPLITUDE) * gain[channel]).powi(2) / 2.0)
            .sum::<f64>();
        assert!((rms - expected_power.sqrt()).abs() < RMS_TOLERANCE);
    }
}

#[test]
fn mix_minus_cancels_excluded_caller_completely() {
    let (mut ctl, mut driver, _) = headless();
    let mut graph = driver.stop().unwrap();
    let mut guest = source(&mut ctl, MASTER);
    let mut host = source(&mut ctl, MASTER);
    let mut tap = ctl.attach_mix_minus_tap(MASTER, guest.input_id()).unwrap();
    let pcm = render(
        &mut graph,
        &mut [(&mut guest, GUEST_1), (&mut host, HOST)],
        &mut [&mut tap],
    );
    assert_mix(&pcm[0], GUEST_1, &[(HOST, [1.0; 2])]);
}

#[test]
fn mix_minus_handles_sub_bus_to_master() {
    let (mut ctl, mut driver, _) = headless();
    let mut graph = driver.stop().unwrap();
    let mut guest = source(&mut ctl, AUX);
    let mut host = source(&mut ctl, MASTER);
    ctl.dispatch(AudioCommand::SetBusRouting {
        input_id: guest.input_id(),
        bus: MASTER,
        routed: true,
    })
    .unwrap();
    // Keep both the direct and auxiliary send active. Also route the host to
    // the auxiliary bus so the test checks its return level through both paths.
    ctl.dispatch(AudioCommand::SetBusRouting {
        input_id: host.input_id(),
        bus: AUX,
        routed: true,
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetFader {
        target: AudioTarget::Bus(AUX),
        value_0_100: 80.0,
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetDspChain {
        target: AudioTarget::Bus(AUX),
        rack: active_dsp(),
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetChannelParams {
        target: AudioTarget::Bus(AUX),
        params: AudioChannelParams {
            balance: 0.25,
            ..AudioChannelParams::default()
        },
    })
    .unwrap();
    ctl.apply_core_delta(AudioControlDelta::FadeToBlackGain { gain: 0.5 })
        .unwrap();
    let mut master = ctl.attach_mix_minus_tap(MASTER, guest.input_id()).unwrap();
    let mut aux = ctl.attach_mix_minus_tap(AUX, guest.input_id()).unwrap();
    let pcm = render(
        &mut graph,
        &mut [(&mut guest, GUEST_1), (&mut host, HOST)],
        &mut [&mut master, &mut aux],
    );
    let aux_gain = [0.8_f64.powi(4) * 0.75, 0.8_f64.powi(4)];
    assert_mix(
        &pcm[0],
        GUEST_1,
        &[(HOST, aux_gain.map(|gain| f64::midpoint(1.0, gain)))],
    );
    assert_mix(&pcm[1], GUEST_1, &[(HOST, aux_gain)]);
}

#[test]
fn mix_minus_multi_guest_isolation() {
    let (mut ctl, mut driver, _) = headless();
    let mut graph = driver.stop().unwrap();
    let mut host = source(&mut ctl, MASTER);
    let mut guest_1 = source(&mut ctl, MASTER);
    let mut guest_2 = source(&mut ctl, MASTER);
    let mut tap_1 = ctl
        .attach_mix_minus_tap(MASTER, guest_1.input_id())
        .unwrap();
    let mut tap_2 = ctl
        .attach_mix_minus_tap(MASTER, guest_2.input_id())
        .unwrap();
    let pcm = render(
        &mut graph,
        &mut [
            (&mut host, HOST),
            (&mut guest_1, GUEST_1),
            (&mut guest_2, GUEST_2),
        ],
        &mut [&mut tap_1, &mut tap_2],
    );
    assert_mix(&pcm[0], GUEST_1, &[(HOST, [1.0; 2]), (GUEST_2, [1.0; 2])]);
    assert_mix(&pcm[1], GUEST_2, &[(HOST, [1.0; 2]), (GUEST_1, [1.0; 2])]);
}

#[test]
fn mix_minus_reclaims_closed_taps_and_does_not_exclude_reused_input_slot() {
    let (mut ctl, mut driver, _) = headless();
    let mut graph = driver.stop().unwrap();
    let missing = InputId::new();
    assert!(matches!(ctl.attach_mix_minus_tap(MASTER, missing),
        Err(AudioError::UnknownInput(id)) if id == missing));
    let mut guest = source(&mut ctl, MASTER);
    let id = guest.input_id();
    let mut taps: Vec<_> = (0..MAX_MIX_MINUS_SINKS)
        .map(|_| ctl.attach_mix_minus_tap(MASTER, id).unwrap())
        .collect();
    assert!(matches!(
        ctl.attach_mix_minus_tap(MASTER, id),
        Err(AudioError::MixMinusSinkLimitReached)
    ));

    let (mut left, mut right) = ([0.0; BLOCK], [0.0; BLOCK]);
    graph.process_block(&mut left, &mut right);
    drop(taps.pop());
    let mut replacement = ctl.attach_mix_minus_tap(MASTER, id).unwrap();
    graph.process_block(&mut left, &mut right);
    assert_eq!(ctl.reclaim_retired(), 1);

    // Keep guest PCM in flight while the strip fades out and its slot is reused.
    assert_eq!(guest.push_interleaved(&[0.25; 4 * BLOCK]), 2 * BLOCK);
    ctl.apply_core_delta(AudioControlDelta::InputRemoved { id })
        .unwrap();
    let mut host = source(&mut ctl, MASTER);
    let mut frames = [0.0; 2 * BLOCK];
    assert_eq!(replacement.pop_stereo_interleaved(&mut frames), BLOCK);
    assert_eq!(host.push_interleaved(&[0.125; 2 * BLOCK]), BLOCK);
    graph.process_block(&mut left, &mut right);
    assert_eq!(replacement.pop_stereo_interleaved(&mut frames), BLOCK);
    assert!(frames.iter().all(|sample| (*sample - 0.125).abs() < 1e-6));
    let pcm = render(
        &mut graph,
        &mut [(&mut host, HOST)],
        &mut [&mut replacement],
    );
    assert_mix(&pcm[0], GUEST_1, &[(HOST, [1.0; 2])]);
}
