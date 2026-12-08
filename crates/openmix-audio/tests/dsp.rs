#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::float_cmp
)]

mod common;

use common::{BLOCK, MASTER, Rig, active_dsp, close, input_state};
use openmix_audio::{AudioCommand, AudioDspRackParams, compressor_gain_reduction_db};

#[test]
fn rt_nan_inf_sanitization() {
    let mut rig = Rig::new(2);
    rig.dsp(active_dsp());
    rig.cmd(AudioCommand::SetDspChain {
        target: MASTER,
        rack: active_dsp(),
    });
    let mut pcm = [0.2; BLOCK * 2];
    pcm[..3].copy_from_slice(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
    for _ in 0..20 {
        let snap = rig.block(&pcm);
        assert!(rig.left.iter().chain(&rig.right).all(|v| v.is_finite()));
        for m in snap.buses {
            assert!(
                [
                    m.peak_l,
                    m.peak_r,
                    m.rms_l,
                    m.rms_r,
                    m.gain_reduction_db,
                    m.peak_hold_l,
                    m.meter_l
                ]
                .into_iter()
                .all(f32::is_finite)
            );
        }
        let l = snap.master_loudness;
        assert!(
            [
                l.integrated_lufs,
                l.momentary_lufs,
                l.short_term_lufs,
                l.max_true_peak_dbtp
            ]
            .into_iter()
            .all(f32::is_finite)
        );
    }
}

#[test]
fn rt_denormal_silence_stability() {
    let mut rig = Rig::new(2);
    let mut rack = active_dsp();
    rack.limiter.enabled = false;
    rig.dsp(rack);
    let mut pcm = [0.0; BLOCK * 2];
    pcm[0] = 1.0;
    for _ in 0..=480_000 / BLOCK {
        rig.block(&pcm);
        pcm[0] = 0.0;
        assert!(rig.left.iter().all(|v| v.is_finite()));
    }
    assert!(rig.left.iter().all(|&v| v == 0.0));
    assert!(rig.right.iter().all(|&v| v == 0.0));
}

#[test]
fn dsp_hpf_butterworth_response() {
    let mut rig = Rig::new(2);
    let mut rack = AudioDspRackParams::default();
    rack.hpf.enabled = true;
    rack.hpf.freq_hz = 100.0;
    rig.dsp(rack);
    for (hz, db, tol) in [
        (50.0, -12.3, 0.3),
        (100.0, -3.01, 0.15),
        (1000.0, 0.0, 0.05),
    ] {
        let rms = rig.tone(hz, 0.5, 150);
        close((20.0 * (rms * 2.0 * 2_f64.sqrt()).log10()) as f32, db, tol);
    }
    rack.hpf.slope = openmix_audio::HpfSlope::Db24PerOct;
    rig.dsp(rack);
    close(
        (20.0 * (rig.tone(100.0, 0.5, 150) * 2.0 * 2_f64.sqrt()).log10()) as f32,
        -6.02,
        0.15,
    );
}

#[test]
fn dsp_parametric_eq_rbj_accuracy() {
    let mut rig = Rig::new(2);
    let mut rack = AudioDspRackParams {
        eq_enabled: true,
        ..AudioDspRackParams::default()
    };
    for (i, center, gain, q) in [
        (0, 120.0, 6.0, std::f32::consts::FRAC_1_SQRT_2),
        (2, 1000.0, -6.0, 2.0),
        (4, 8000.0, 4.0, std::f32::consts::FRAC_1_SQRT_2),
    ] {
        rack.eq_bands[i].freq_hz = center;
        rack.eq_bands[i].gain_db = gain;
        rack.eq_bands[i].q = q;
        rig.dsp(rack);
        let expected = if i == 2 { gain } else { gain * 0.5 };
        close(
            (20.0 * (rig.tone(f64::from(center), 0.5, 150) * 2.0 * 2_f64.sqrt()).log10()) as f32,
            expected,
            0.15,
        );
        rack.eq_bands[i].gain_db = 0.0;
    }
    rig.dsp(rack);
    close(
        (20.0 * (rig.tone(1000.0, 0.5, 150) * 2.0 * 2_f64.sqrt()).log10()) as f32,
        0.0,
        0.001,
    );
}

#[test]
fn dsp_noise_gate_state_machine() {
    let mut rig = Rig::new(1);
    let mut rack = AudioDspRackParams::default();
    rack.gate.enabled = true;
    rack.gate.threshold_db = -20.0;
    rack.gate.range_db = -40.0;
    rack.gate.release_ms = 10.0;
    rig.dsp(rack);
    for _ in 0..10 {
        rig.block(&[0.05; BLOCK]);
    }
    close(rig.left[255], 0.0005, 1e-6);
    rig.block(&[0.2; BLOCK]);
    assert!(rig.left[0] < 0.01 && rig.left[255] > 0.199);
    for _ in 0..12 {
        rig.block(&[0.08; BLOCK]);
    }
    close(rig.left[255], 0.08, 1e-6);
    for _ in 0..8 {
        rig.block(&[0.04; BLOCK]);
    }
    close(rig.left[255], 0.04, 1e-6);
    rig.block(&[0.04; BLOCK]);
    rig.block(&[0.04; BLOCK]);
    assert!(rig.left[255] > 0.0004 && rig.left[255] < 0.04);
    for _ in 0..40 {
        rig.block(&[0.04; BLOCK]);
    }
    close(rig.left[255], 0.0004, 1e-6);
}

#[test]
fn dsp_compressor_soft_knee_and_gr() {
    assert_eq!(
        compressor_gain_reduction_db(-20.0, -20.0, 4.0, 6.0),
        -0.5625
    );
    let mut rig = Rig::new(2);
    let mut rack = AudioDspRackParams::default();
    rack.compressor.enabled = true;
    rack.compressor.threshold_db = -20.0;
    rack.compressor.makeup_db = 3.0;
    rig.dsp(rack);
    for (level, reduction) in [(-30.0, 0.0), (-20.0, -0.5625), (-8.0, -9.0)] {
        let amp = 10_f32.powf(level / 20.0);
        let early = rig.block(&[amp; BLOCK * 2]);
        let mut snap = early;
        for _ in 0..250 {
            snap = rig.block(&[amp; BLOCK * 2]);
        }
        close(snap.inputs[0].post_fader.gain_reduction_db, reduction, 0.01);
        close(20.0 * (rig.left[255] / amp).log10(), reduction + 3.0, 0.01);
        if reduction < -1.0 {
            assert!(early.inputs[0].post_fader.gain_reduction_db > reduction);
        }
    }
}

#[test]
fn dsp_limiter_brickwall_true_peak() {
    let mut rig = Rig::new(2);
    let mut rack = AudioDspRackParams::default();
    rack.limiter.enabled = true;
    rig.cmd(AudioCommand::SetDspChain {
        target: MASTER,
        rack,
    });
    for _ in 0..8 {
        rig.block(&[0.0; BLOCK * 2]);
    }
    let mut pcm = [0.0; BLOCK * 2];
    pcm[100..180].fill(10_f32.powf(12.0 / 20.0));
    for _ in 0..4 {
        let snap = rig.block(&pcm);
        assert!(
            snap.master_loudness.max_true_peak_dbtp <= -0.9,
            "{:?}",
            snap.master_loudness
        );
    }
    for (i, frame) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        frame.fill(if i % 4 < 2 { 0.9 } else { -0.9 });
    }
    for _ in 0..40 {
        let snap = rig.block(&pcm);
        assert!(
            snap.master_loudness.max_true_peak_dbtp <= -0.9,
            "{:?}",
            snap.master_loudness
        );
        assert!(rig.left.iter().all(|v| v.is_finite()));
    }
    assert!(rig.ctl.meter_snapshot().buses[0].gain_reduction_db < -2.0);
}

#[test]
fn ebu_r128_calibration_and_gating() {
    for (channels, amp, expected) in [
        (2, 10_f32.powf(-23.0 / 20.0), -23.0),
        (1, 1.0, -3.01),
        (2, 1.0, 0.0),
    ] {
        let mut rig = Rig::new(channels);
        rig.tone(1000.0, amp, 940);
        let l = rig.ctl.meter_snapshot().master_loudness;
        for actual in [l.momentary_lufs, l.short_term_lufs, l.integrated_lufs] {
            close(actual, expected, 0.15);
        }
    }
    let mut rig = Rig::with_state(2, input_state());
    rig.tone(1000.0, 10_f32.powf(-23.0 / 20.0), 563);
    rig.tone(1000.0, 10_f32.powf(-75.0 / 20.0), 563);
    // Windows spanning the abrupt transition still pass the absolute gate.
    close(
        rig.ctl.meter_snapshot().master_loudness.integrated_lufs,
        -23.20,
        0.05,
    );
    rig.cmd(AudioCommand::ResetLoudness);
    rig.tone(1000.0, 0.1, 1500);
    rig.tone(1000.0, 10_f32.powf(-35.0 / 20.0), 940);
    close(
        rig.ctl.meter_snapshot().master_loudness.integrated_lufs,
        -20.0,
        0.15,
    );
}
