#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::float_cmp
)]

mod common;

use common::{BLOCK, MASTER, RATE, Rig, close, headless, input_state, sine};
use openmix_audio::{
    AudioBusId, AudioChannelParams, AudioCommand, AudioDspRackParams, AudioTarget, MatrixCell,
    MatrixMode, MatrixPreset, PanLaw, SendMode,
};
use openmix_core::{AudioBusRouting, AudioControlDelta, InputId, SoloMode};

#[test]
fn fader_quartic_and_subfaders() {
    let mut rig = Rig::new(2);
    for v in [0.0, 25.0, 50.0, 70.71, 75.0, 84.09, 100.0] {
        rig.cmd(AudioCommand::SetFader {
            target: rig.input(),
            value_0_100: v,
        });
        for _ in 0..20 {
            rig.block(&[0.5; BLOCK * 2]);
        }
        close(rig.left[255], 0.5 * (v / 100.0).powi(4), 1e-5);
    }
    for law in [PanLaw::BalanceLinear, PanLaw::ConstantPower] {
        for (balance, expected) in [
            (-1.0, [1.0, 0.0]),
            (
                0.0,
                if law == PanLaw::BalanceLinear {
                    [1.0; 2]
                } else {
                    [std::f32::consts::FRAC_1_SQRT_2; 2]
                },
            ),
            (1.0, [0.0, 1.0]),
        ] {
            rig.cmd(AudioCommand::SetChannelParams {
                target: rig.input(),
                params: AudioChannelParams {
                    balance,
                    pan_law: law,
                    left_sub_fader: 0.25,
                    right_sub_fader: 0.75,
                    ..AudioChannelParams::default()
                },
            });
            for _ in 0..20 {
                rig.block(&[0.5; BLOCK * 2]);
            }
            close(rig.left[255], 0.125 * expected[0], 1e-5);
            close(rig.right[255], 0.375 * expected[1], 1e-5);
        }
    }
}

#[test]
fn bus_routing_isolation_m_and_a_g() {
    let (mut ctl, mut driver, _) = headless();
    ctl.dispatch(AudioCommand::SetDspChain {
        target: MASTER,
        rack: AudioDspRackParams::default(),
    })
    .unwrap();
    let mut ios = AudioBusId::ALL.map(|bus| {
        if bus != AudioBusId::Master {
            ctl.dispatch(AudioCommand::SetBusMasterRoute { bus, routed: false })
                .unwrap();
        }
        let id = InputId::new();
        let mut state = input_state();
        state.buses = bus.routing_flag();
        ctl.apply_core_delta(AudioControlDelta::InputAdded { id, state })
            .unwrap();
        (
            ctl.attach_input_stream(id, RATE, 1).unwrap(),
            ctl.attach_bus_sink(bus).unwrap().1,
        )
    });
    let mut l = [0.0; BLOCK];
    let mut r = l;
    let mut pcm = l;
    let mut tap = [0.0; BLOCK * 2];
    for block in 0..16 {
        for (index, (source, _)) in ios.iter_mut().enumerate() {
            let hz = 200.0 * (index + 1) as f64;
            for (j, p) in pcm.iter_mut().enumerate() {
                *p = sine(block * BLOCK + j, hz, 0.2, f64::from(RATE));
            }
            assert_eq!(source.push_interleaved(&pcm), BLOCK);
        }
        driver.render_block(&mut l, &mut r).unwrap();
        for (index, (_, sink)) in ios.iter_mut().enumerate() {
            assert_eq!(sink.pop_stereo_interleaved(&mut tap), BLOCK);
            if block >= 4 {
                for (j, [left, right]) in tap.as_chunks::<2>().0.iter().enumerate() {
                    close(
                        *left,
                        sine(
                            block * BLOCK + j,
                            200.0 * (index + 1) as f64,
                            0.2,
                            f64::from(RATE),
                        ),
                        1e-7,
                    );
                    assert_eq!(*right, 0.0);
                }
            }
        }
    }
    ctl.dispatch(AudioCommand::SetBusMasterRoute {
        bus: AudioBusId::BusA,
        routed: true,
    })
    .unwrap();
    for _ in 0..5 {
        for (index, (source, _)) in ios.iter_mut().enumerate() {
            assert_eq!(
                source.push_interleaved(&[0.05 * (index + 1) as f32; BLOCK]),
                BLOCK
            );
        }
        driver.render_block(&mut l, &mut r).unwrap();
    }
    close(l[255], 0.15, 1e-7);
}

#[test]
fn pre_vs_post_fader_bus_send() {
    let mut state = input_state();
    state.volume = 0.0;
    state.buses = AudioBusRouting::MASTER | AudioBusRouting::BUS_A;
    let mut rig = Rig::with_state(2, state);
    rig.cmd(AudioCommand::SetBusMasterRoute {
        bus: AudioBusId::BusA,
        routed: false,
    });
    rig.cmd(AudioCommand::SetBusSend {
        input_id: rig.id,
        bus: AudioBusId::BusA,
        gain_linear: 1.0,
        mode: SendMode::PreFader,
    });
    let mut reading = rig.ctl.meter_snapshot();
    for _ in 0..8 {
        reading = rig.block(&[0.25; BLOCK * 2]);
    }
    close(reading.buses[0].peak_l, 0.0, 1e-6);
    close(reading.buses[1].peak_l, 0.25, 1e-6);
    rig.cmd(AudioCommand::SetMute {
        target: rig.input(),
        muted: true,
    });
    for _ in 0..4 {
        reading = rig.block(&[0.25; BLOCK * 2]);
    }
    close(reading.buses[1].peak_l, 0.0, 1e-6);
}

#[test]
fn solo_pfl_afl_master_invariance() {
    let mut state = input_state();
    state.muted = true;
    state.volume = 0.0;
    let mut rig = Rig::with_state(2, state);
    let mut source = rig
        .ctl
        .attach_input_stream(InputId::new(), RATE, 2)
        .unwrap();
    let mut baseline = [0.0; BLOCK];
    for _ in 0..8 {
        assert_eq!(source.push_interleaved(&[0.25; BLOCK * 2]), BLOCK);
        rig.block(&[0.5; BLOCK * 2]);
        baseline = rig.left;
    }
    for (pfl, expected) in [(true, 0.5), (false, 0.0)] {
        rig.cmd(AudioCommand::SetSolo {
            target: rig.input(),
            solo: true,
            pfl_override: Some(pfl),
        });
        for _ in 0..5 {
            assert_eq!(source.push_interleaved(&[0.25; BLOCK * 2]), BLOCK);
            rig.block(&[0.5; BLOCK * 2]);
            assert_eq!(rig.left.map(f32::to_bits), baseline.map(f32::to_bits));
        }
        close(rig.headphones[0][255], expected, 1e-6);
    }
}

#[test]
fn headphones_exclusion_preserves_master_and_aux_monitoring() {
    let mut state = input_state();
    state.buses = AudioBusRouting::MASTER | AudioBusRouting::BUS_A;
    let mut rig = Rig::with_state(2, state);
    let other = InputId::new();
    let mut source = rig.ctl.attach_input_stream(other, RATE, 2).unwrap();
    rig.cmd(AudioCommand::SetBusMasterRoute {
        bus: AudioBusId::BusA,
        routed: false,
    });
    let mut render = |rig: &mut Rig| {
        assert_eq!(source.push_interleaved(&[0.125; BLOCK * 2]), BLOCK);
        rig.block(&[0.5; BLOCK * 2]);
    };
    for _ in 0..4 {
        render(&mut rig);
    }
    assert_eq!(rig.headphones, [rig.left, rig.right]);
    rig.cmd(AudioCommand::SetChannelParams {
        target: rig.input(),
        params: AudioChannelParams {
            mute_headphones: true,
            ..AudioChannelParams::default()
        },
    });
    render(&mut rig);
    assert!((0.60..0.625).contains(&rig.headphones[0][0]));
    for _ in 0..4 {
        render(&mut rig);
    }
    assert_eq!([rig.left, rig.right], [[0.625; BLOCK]; 2]);
    assert_eq!(rig.headphones, [[0.125; BLOCK]; 2]);

    for (target, expected) in [(rig.input(), 0.0), (AudioTarget::Input(other), 0.125)] {
        rig.cmd(AudioCommand::SoloAllOff);
        rig.cmd(AudioCommand::SetSolo {
            target,
            solo: true,
            pfl_override: Some(true),
        });
        for _ in 0..4 {
            render(&mut rig);
        }
        assert_eq!(rig.headphones, [[expected; BLOCK]; 2]);
    }
    rig.cmd(AudioCommand::SoloAllOff);
    rig.cmd(AudioCommand::SetHeadphonesMonitor {
        monitor_bus: AudioBusId::BusA,
        solo_mode: SoloMode::Pfl,
        exclusive_solo: false,
    });
    for _ in 0..4 {
        render(&mut rig);
    }
    assert_eq!(rig.headphones, [[0.5; BLOCK]; 2]);

    rig.cmd(AudioCommand::SetBusRouting {
        input_id: rig.id,
        bus: AudioBusId::Master,
        routed: false,
    });
    rig.cmd(AudioCommand::SetBusMasterRoute {
        bus: AudioBusId::BusA,
        routed: true,
    });
    rig.cmd(AudioCommand::SetHeadphonesMonitor {
        monitor_bus: AudioBusId::Master,
        solo_mode: SoloMode::Pfl,
        exclusive_solo: false,
    });
    for _ in 0..4 {
        render(&mut rig);
    }
    assert_eq!([rig.left, rig.right], [[0.625; BLOCK]; 2]);
    assert_eq!(rig.headphones, [[0.125; BLOCK]; 2]);
}

#[test]
fn clean_master_monitor_shares_master_gain_and_limiter_lookahead() {
    let mut rig = Rig::new(2);
    let other = InputId::new();
    let mut source = rig.ctl.attach_input_stream(other, RATE, 2).unwrap();
    rig.cmd(AudioCommand::SetChannelParams {
        target: rig.input(),
        params: AudioChannelParams {
            mute_headphones: true,
            ..AudioChannelParams::default()
        },
    });
    rig.cmd(AudioCommand::SetFader {
        target: MASTER,
        value_0_100: 80.0,
    });
    rig.ctl
        .apply_core_delta(AudioControlDelta::FadeToBlackGain { gain: 0.5 })
        .unwrap();
    let excluded =
        std::array::from_fn::<_, { BLOCK * 2 }, _>(|i| if i % 2 == 0 { 8.0 } else { 0.0 });
    let audible =
        std::array::from_fn::<_, { BLOCK * 2 }, _>(|i| sine(i / 2, 1500.0, 0.25, f64::from(RATE)));
    for _ in 0..20 {
        assert_eq!(source.push_interleaved(&audible), BLOCK);
        rig.block(&excluded);
    }
    let gain = 0.8_f32.powi(4) * 0.5;
    for (i, frame) in audible.as_chunks::<2>().0.iter().enumerate() {
        close(rig.right[i], frame[0] * gain, 3e-6);
        close(rig.headphones[0][i], rig.right[i], 1e-7);
    }

    let mut rack = AudioDspRackParams::default();
    rack.limiter.enabled = true;
    rig.cmd(AudioCommand::SetDspChain {
        target: MASTER,
        rack,
    });
    for _ in 0..12 {
        assert_eq!(source.push_interleaved(&audible), BLOCK);
        rig.block(&excluded);
    }
    let peak = rig.right.iter().fold(0.0_f32, |p, v| p.max(v.abs()));
    assert!(peak > 0.0 && peak < 0.25 * gain);
    for i in 0..BLOCK {
        close(rig.headphones[0][i], rig.right[i], 1e-7);
        close(rig.headphones[1][i], rig.right[i], 1e-7);
    }

    rig.cmd(AudioCommand::SetMute {
        target: MASTER,
        muted: true,
    });
    for _ in 0..8 {
        assert_eq!(source.push_interleaved(&audible), BLOCK);
        rig.block(&excluded);
    }
    assert_eq!(rig.headphones, [[0.0; BLOCK]; 2]);
}

#[test]
fn afv_cut_and_tbar_click_free() {
    let mut state = input_state();
    state.auto_mix = true;
    let mut rig = Rig::with_state(1, state.clone());
    let mut previous = 0.0;
    for block in 0..10 {
        match block {
            1 | 2 => {
                state.effective_on_air = block == 2;
                rig.ctl
                    .apply_core_delta(AudioControlDelta::InputUpdated {
                        id: rig.id,
                        state: state.clone(),
                    })
                    .unwrap();
            }
            3 | 4 => rig.cmd(AudioCommand::ToggleMute {
                target: rig.input(),
            }),
            5 => rig.cmd(AudioCommand::SetChannelParams {
                target: rig.input(),
                params: AudioChannelParams {
                    invert_l: true,
                    pad_20db: true,
                    ..AudioChannelParams::default()
                },
            }),
            6 | 7 => rig.cmd(AudioCommand::SetBusRouting {
                input_id: rig.id,
                bus: AudioBusId::Master,
                routed: block == 7,
            }),
            _ => {}
        }
        let pcm = std::array::from_fn::<_, BLOCK, _>(|i| {
            sine(block * BLOCK + i, 1000.0, 0.5, f64::from(RATE))
        });
        rig.block(&pcm);
        for v in rig.left {
            assert!((v - previous).abs() < 0.069);
            previous = v;
        }
    }
    rig.ctl
        .apply_core_delta(AudioControlDelta::TransitionAudioCrossfade {
            from: Some(rig.id),
            to: None,
            progress: 0.5,
        })
        .unwrap();
    for _ in 0..20 {
        rig.block(&[0.4; BLOCK]);
    }
    close(
        rig.ctl.meter_snapshot().inputs[0].effective_afv_gain,
        std::f32::consts::FRAC_1_SQRT_2,
        1e-5,
    );
}

#[test]
fn delay_line_impulse_and_sweep() {
    for delay in [0_u16, 10, 250, 500] {
        let mut state = input_state();
        state.delay_ms = delay;
        let mut rig = Rig::with_state(1, state);
        let arrival = usize::from(delay) * 48;
        let mut pcm = [0.0; BLOCK];
        pcm[0] = 0.5;
        for i in 0..=(arrival / BLOCK + 1) {
            rig.block(&pcm);
            for (j, &actual) in rig.left.iter().enumerate() {
                assert_eq!(actual, if i * BLOCK + j == arrival { 0.5 } else { 0.0 });
            }
            pcm[0] = 0.0;
        }
    }
    let mut state = input_state();
    state.delay_ms = 10;
    let mut rig = Rig::with_state(1, state);
    let mut last = 0.0;
    for block in 0..50 {
        if block == 24 {
            rig.cmd(AudioCommand::SetChannelParams {
                target: rig.input(),
                params: AudioChannelParams {
                    delay_ms: 120.0,
                    ..AudioChannelParams::default()
                },
            });
        }
        let pcm = std::array::from_fn::<_, BLOCK, _>(|i| {
            sine(block * BLOCK + i, 377.0, 0.5, f64::from(RATE))
        });
        rig.block(&pcm);
        for v in rig.left {
            assert!((v - last).abs() < 0.027);
            last = v;
        }
    }
}

#[test]
fn matrix_16ch_and_itu775_downmix() {
    let mut rig = Rig::new(16);
    rig.cmd(AudioCommand::SetBusMasterRoute {
        bus: AudioBusId::BusD,
        routed: false,
    });
    rig.cmd(AudioCommand::SetMatrixMode {
        input_id: rig.id,
        mode: MatrixMode::DirectBusMatrix,
    });
    rig.cmd(AudioCommand::SetMatrixCrosspoint {
        input_id: rig.id,
        src_ch: 11,
        dst_ch: 9,
        cell: MatrixCell {
            active: true,
            gain_linear: 0.75,
            invert: false,
        },
    });
    let mut pcm = [0.0; BLOCK * 16];
    for _ in 0..5 {
        rig.block(&pcm);
    }
    pcm[11] = 0.5;
    let snap = rig.block(&pcm);
    close(snap.buses[4].peak_r, 0.375, 1e-7);
    close(snap.buses[4].peak_l, 0.0, 1e-7);
    close(snap.buses[0].peak_r, 0.0, 1e-7);
    rig.cmd(AudioCommand::SetChannelParams {
        target: rig.input(),
        params: AudioChannelParams {
            mute_headphones: true,
            ..AudioChannelParams::default()
        },
    });
    pcm.fill(0.0);
    pcm[0] = 0.5;
    for _ in 0..4 {
        rig.block(&pcm);
    }
    close(rig.left[0], 0.5, 1e-7);
    assert_eq!(rig.headphones, [[0.0; BLOCK]; 2]);

    rig.cmd(AudioCommand::SetMatrixMode {
        input_id: rig.id,
        mode: MatrixMode::StandardStrip,
    });
    rig.cmd(AudioCommand::ApplyMatrixPreset {
        input_id: rig.id,
        preset: MatrixPreset::Surround51DownmixItu775,
    });
    pcm.fill(0.0);
    for _ in 0..5 {
        rig.block(&pcm);
    }
    for (index, want_l, want_r) in [
        (0, 0.5, 0.0),
        (1, 0.0, 0.5),
        (2, 0.353_553_38, 0.353_553_38),
        (3, 0.0, 0.0),
        (4, 0.353_553_38, 0.0),
        (5, 0.0, 0.353_553_38),
    ] {
        pcm[index] = 1.0;
        rig.block(&pcm);
        close(rig.left[0], want_l, 1e-7);
        close(rig.right[0], want_r, 1e-7);
        pcm[index] = 0.0;
    }
}

#[test]
fn meter_peak_rms_hold_and_clip_ballistics() {
    let mut rig = Rig::new(2);
    let mut pcm = [0.5; BLOCK * 2];
    let mut snap = rig.block(&pcm);
    for _ in 0..400 {
        snap = rig.block(&pcm);
    }
    close(snap.inputs[0].post_fader.rms_l, 0.5, 0.001);
    pcm.fill(0.0);
    pcm[0] = 1.25;
    snap = rig.block(&pcm);
    assert!(snap.buses[0].clip_l);
    assert!(!snap.inputs[0].post_fader.clip_l);
    close(snap.inputs[0].pre_fader.peak_l, 1.25, 1e-6);
    pcm[0] = 0.0;
    for _ in 0..200 {
        snap = rig.block(&pcm);
    }
    close(snap.buses[0].peak_hold_l, 1.25, 1e-6);
    close(
        snap.buses[0].meter_l,
        1.25 * 10_f32.powf(-((201 * BLOCK - 1) as f32) / 48_000.0),
        1e-4,
    );
    for _ in 0..176 {
        snap = rig.block(&pcm);
    }
    assert!(snap.buses[0].clip_l);
    assert!(snap.buses[0].peak_hold_l < 0.5);
    rig.cmd(AudioCommand::ClearClip { target: None });
    assert!(!rig.block(&pcm).buses[0].clip_l);
}
