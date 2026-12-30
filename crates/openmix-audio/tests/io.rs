#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use common::{BLOCK, MASTER, RATE, close, headless, input_state, sine};
use openmix_audio::{
    AudioBackend, AudioBusId, AudioChannelParams, AudioCommand, AudioDspRackParams, AudioError,
    AudioTarget, BlockAdapter, SendMode,
};
use openmix_core::{
    AudioBusRouting, AudioChannelMode, AudioControlDelta, AudioControlState, AudioFullSyncPayload,
    ChannelMatrixEntry, InputId,
};

fn tone_residual(samples: &[f32], hz: f64) -> f64 {
    let offset = std::f64::consts::TAU * hz / f64::from(RATE);
    let (mut ii, mut iq, mut qq, mut xi, mut xq, mut energy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, &x) in samples.iter().enumerate() {
        let (s, c) = (offset * i as f64).sin_cos();
        let x = f64::from(x);
        ii += c * c;
        iq += c * s;
        qq += s * s;
        xi += x * c;
        xq += x * s;
        energy += x * x;
    }
    let det = ii * qq - iq * iq;
    let fitted = (qq * xi * xi - 2.0 * iq * xi * xq + ii * xq * xq) / det;
    (1.0 - fitted / energy).max(1e-18)
}

#[test]
fn asrc_44k1_and_300ppm_drift() {
    const SOURCE: f64 = 44_100.0;
    let n = 60 * RATE as usize / BLOCK;
    for ppm in [-300.0, 300.0] {
        let (mut ctl, mut driver, _) = headless();
        let mut source = ctl.attach_input_stream(InputId::new(), 44_100, 1).unwrap();
        ctl.dispatch(AudioCommand::SetDspChain {
            target: MASTER,
            rack: AudioDspRackParams::default(),
        })
        .unwrap();
        let effective = SOURCE * (1.0 + ppm * 1e-6);
        let mut pcm = [0.0; 1280];
        let mut l = [0.0; BLOCK];
        let mut r = l;
        let mut last = 0;
        let mut analyzed = [0.0; BLOCK * 4];
        for i in 0..n {
            let until = 882
                + ((i + 1) as f64 * BLOCK as f64 * effective / f64::from(RATE)).round() as usize;
            for (j, x) in pcm[..until - last].iter_mut().enumerate() {
                *x = sine(last + j, 375.0, 0.5, SOURCE);
            }
            assert_eq!(source.push_interleaved(&pcm[..until - last]), until - last);
            last = until;
            let snap = driver.render_block(&mut l, &mut r).unwrap();
            assert_eq!(
                (
                    snap.telemetry.input_underruns,
                    snap.telemetry.input_overruns
                ),
                (0, 0)
            );
            if i >= n - 4 {
                analyzed[(i + 4 - n) * BLOCK..(i + 5 - n) * BLOCK].copy_from_slice(&l);
            }
        }
        let mut low = 374.0;
        let mut high = 376.0;
        for _ in 0..32 {
            let first = (2.0 * low + high) / 3.0;
            let second = (low + 2.0 * high) / 3.0;
            if tone_residual(&analyzed, first) < tone_residual(&analyzed, second) {
                high = second;
            } else {
                low = first;
            }
        }
        let thdn = 10.0 * tone_residual(&analyzed, f64::midpoint(low, high)).log10();
        assert!(thdn < -75.0, "THD+N {thdn} dB, {ppm} ppm");
    }
}

#[test]
fn block_adapter_variable_sizes() {
    let (mut ctl, mut driver, clock) = headless();
    let mut source = ctl.attach_input_stream(InputId::new(), RATE, 2).unwrap();
    ctl.dispatch(AudioCommand::SetDspChain {
        target: MASTER,
        rack: AudioDspRackParams::default(),
    })
    .unwrap();
    let mut adapter = BlockAdapter::new(driver.stop().unwrap());
    let sizes = [137, 441, 480, 512, 99];
    let frames = sizes.iter().sum::<usize>();
    let pcm: Vec<_> = (0..frames + BLOCK)
        .flat_map(|i| {
            [
                sine(i, 731.0, 0.5, f64::from(RATE)),
                sine(i, 173.0, 0.25, f64::from(RATE)),
            ]
        })
        .collect();
    assert_eq!(source.push_interleaved(&pcm), frames + BLOCK);
    // Prime the limiter's bypass fade before comparing against fixed blocks.
    let (mut ref_ctl, mut ref_driver, _) = headless();
    let mut ref_source = ref_ctl
        .attach_input_stream(InputId::new(), RATE, 2)
        .unwrap();
    ref_ctl
        .dispatch(AudioCommand::SetDspChain {
            target: MASTER,
            rack: AudioDspRackParams::default(),
        })
        .unwrap();
    assert_eq!(ref_source.push_interleaved(&pcm), frames + BLOCK);
    let mut reference = Vec::new();
    for _ in 0..frames.div_ceil(BLOCK) {
        let mut l = [0.0; BLOCK];
        let mut r = l;
        ref_driver.render_block(&mut l, &mut r).unwrap();
        reference.extend(
            l.into_iter()
                .zip(r)
                .flat_map(|(l, r)| [l.to_bits(), r.to_bits()]),
        );
    }
    let mut cursor = 0;
    for n in sizes {
        let mut out = vec![0.0; n * 2];
        adapter.render_interleaved(&mut out, 2, |x| x);
        assert!(
            out.into_iter()
                .map(f32::to_bits)
                .eq(reference[cursor..cursor + n * 2].iter().copied())
        );
        cursor += n * 2;
    }
    assert_eq!(
        clock.samples_processed(),
        (frames.div_ceil(BLOCK) * BLOCK) as u64
    );
}

fn delta_values() -> (InputId, InputId, openmix_core::InputAudioState) {
    let mut state = input_state();
    state.channel_mode = AudioChannelMode::CustomMatrix(vec![ChannelMatrixEntry {
        source_channel: 2,
        dest_channel: 1,
        gain: 0.5,
    }]);
    state.buses = AudioBusRouting::MASTER | AudioBusRouting::BUS_A;
    (InputId::new(), InputId::new(), state)
}

#[test]
#[allow(clippy::too_many_lines)]
fn core_delta_and_spsc_concurrency() {
    let (mut ctl, mut driver, _) = headless();
    let (a, b, mut core) = delta_values();
    ctl.apply_core_delta(AudioControlDelta::InputAdded {
        id: a,
        state: core.clone(),
    })
    .unwrap();
    let mut source_a = ctl.attach_input_stream(a, RATE, 3).unwrap();
    let mut source_b = ctl.attach_input_stream(b, RATE, 3).unwrap();
    ctl.apply_core_delta(AudioControlDelta::InputAdded {
        id: b,
        state: core.clone(),
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetBusMasterRoute {
        bus: AudioBusId::BusA,
        routed: false,
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetDspChain {
        target: MASTER,
        rack: AudioDspRackParams::default(),
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetChannelParams {
        target: AudioTarget::Input(a),
        params: AudioChannelParams {
            right_sub_fader: 0.5,
            ..AudioChannelParams::default()
        },
    })
    .unwrap();
    let mut rack = AudioDspRackParams {
        eq_enabled: true,
        ..AudioDspRackParams::default()
    };
    rack.eq_bands[1].gain_db = 6.0;
    rack.eq_bands[3].gain_db = -4.0;
    rack.compressor.enabled = true;
    rack.compressor.knee_db = 15.0;
    rack.compressor.makeup_db = 3.0;
    ctl.dispatch(AudioCommand::SetDspChain {
        target: AudioTarget::Input(a),
        rack,
    })
    .unwrap();
    ctl.dispatch(AudioCommand::SetBusSend {
        input_id: a,
        bus: AudioBusId::BusA,
        gain_linear: 1.0,
        mode: SendMode::PreFader,
    })
    .unwrap();
    let mut graph = driver.stop().unwrap();
    let left_reader = ctl.meter_reader();
    let right_reader = ctl.meter_reader();
    let running = AtomicBool::new(true);
    let mut pcm = [0.0; BLOCK * 3];
    for frame in pcm.as_chunks_mut::<3>().0 {
        frame[2] = 0.2;
    }
    thread::scope(|scope| {
        let rt = scope.spawn(|| {
            let (mut left, mut right) = ([0.0; BLOCK], [0.0; BLOCK]);
            while running.load(Ordering::Acquire) {
                graph.process_block(&mut left, &mut right);
                thread::yield_now();
            }
        });
        for reader in [left_reader, right_reader] {
            scope.spawn(move || {
                let mut previous = 0;
                for _ in 0..50_000 {
                    let read = reader.meter_snapshot();
                    assert!(read.sequence >= previous);
                    previous = read.sequence;
                    if read.sequence > 0 {
                        assert_eq!(
                            read.telemetry.samples_processed,
                            read.sequence * BLOCK as u64
                        );
                    }
                    if previous % 8 == 0 {
                        thread::yield_now();
                    }
                }
            });
        }
        for i in 0..50_000 {
            core.volume = if i % 2 == 0 { 40.0 } else { 80.0 };
            let (id, state) = (if i % 2 == 0 { a } else { b }, core.clone());
            loop {
                match ctl.apply_core_delta(AudioControlDelta::InputUpdated {
                    id,
                    state: state.clone(),
                }) {
                    Ok(()) => break,
                    Err(AudioError::CommandQueueFull) => thread::yield_now(),
                    other => panic!("{other:?}"),
                }
            }
            let _ = source_a.push_interleaved(&pcm);
            let _ = source_b.push_interleaved(&pcm);
        }
        running.store(false, Ordering::Release);
        rt.join().unwrap();
    });
    core.volume = 0.0;
    core.muted = false;
    let control = AudioControlState::default();
    let mut buses = control.buses;
    buses[1].send_to_master = false;
    ctl.apply_core_delta(AudioControlDelta::FullSync(Box::new(
        AudioFullSyncPayload {
            ducking: openmix_core::AutoDuckConfig::default(),
            sample_rate_hz: RATE,
            buses,
            headphones: control.headphones,
            inputs: vec![(a, core)],
            ftb_gain: 1.0,
        },
    )))
    .unwrap_or_else(|_| {
        let mut l = [0.0; BLOCK];
        let mut r = l;
        for _ in 0..8 {
            graph.process_block(&mut l, &mut r);
        }
        let mut state = delta_values().2;
        state.volume = 0.0;
        let control = AudioControlState::default();
        let mut buses = control.buses;
        buses[1].send_to_master = false;
        ctl.apply_core_delta(AudioControlDelta::FullSync(Box::new(
            AudioFullSyncPayload {
                ducking: openmix_core::AutoDuckConfig::default(),
                sample_rate_hz: RATE,
                buses,
                headphones: control.headphones,
                inputs: vec![(a, state)],
                ftb_gain: 1.0,
            },
        )))
        .unwrap();
    });
    // Rebind to establish a deterministic contiguous stream after the stress loop.
    source_a = ctl.attach_input_stream(a, RATE, 3).unwrap();
    let mut left = [0.0; BLOCK];
    let mut right = left;
    for _ in 0..50 {
        assert_eq!(source_a.push_interleaved(&pcm), BLOCK);
        graph.process_block(&mut left, &mut right);
    }
    assert_eq!(source_b.push_interleaved(&pcm), 0);
    let s = ctl.meter_snapshot();
    assert_eq!(s.inputs[0].input_id, Some(a));
    assert_eq!(s.inputs[1].input_id, None);
    close(s.inputs[0].pre_fader.peak_r, 0.1, 1e-6);
    assert!(s.buses[1].peak_r > 0.11);
    assert!(s.inputs[0].post_fader.gain_reduction_db < 0.0);
    assert_eq!(s.buses[0].peak_r, 0.0);
    let core = ctl.export_core_meter_frame();
    assert_eq!(core.inputs.len(), 1);
    assert_eq!(core.inputs[&a].peak_right, s.inputs[0].post_fader.meter_r);
    assert_eq!(core.buses[1].peak_right, s.buses[1].meter_r);
    assert_eq!(
        core.master_loudness.true_peak_dbtp,
        s.master_loudness
            .true_peak_l_dbtp
            .max(s.master_loudness.true_peak_r_dbtp)
    );
}
