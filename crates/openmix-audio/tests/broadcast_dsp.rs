#![forbid(unsafe_code)]
// The shared test harness generates f32 PCM from a double-precision phase.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
mod common;
use common::{BLOCK, RATE, Rig, close};
use openmix_core::{
    AudioBusId, AudioControlDelta, AudioDspConfig, AudioDspPresetKind,
    AudioDuckEndpoint as Endpoint, AutoDuckConfig, AutoDuckRule,
};

#[test]
fn deesser_rejects_sibilance_and_preserves_fundamental() {
    let mut rig = Rig::new(2);
    let mut d = AudioDspConfig::default();
    d.pro.deesser.enabled = true;
    rig.dsp(d.into());
    for (hz, expected) in [(6500.0, -8.0), (400.0, 0.0)] {
        let rms = rig.tone(hz, 0.5, 100);
        let db = 20.0 * (rms * 2.0_f64.sqrt() / 0.5).log10();
        assert!((db - expected).abs() < 0.5, "{hz} Hz {db} dB");
        if hz > 1000.0 {
            assert!(rig.ctl.export_core_meter_frame().inputs[&rig.id].gain_reduction_db < -7.0);
        }
    }
}
#[test]
fn response_tracks_steady_state_biquads() {
    let mut rig = Rig::new(2);
    let mut d = AudioDspPresetKind::PodcastVocal.to_dsp_config();
    d.pro.deesser.enabled = false;
    d.comp_enabled = false;
    d.gate_enabled = false;
    d.limiter_enabled = false;
    d.pro.eq_bands[2].gain_db = 4.0;
    d.pro.eq_bands[3].gain_db = -3.0;
    rig.dsp(d.into());
    for hz in [60.0, 120.0, 280.0, 1000.0, 4000.0, 8000.0, 18000.0] {
        let rms = rig.tone(f64::from(hz), 0.1, 120);
        let db = 20.0 * (rms * 2.0_f64.sqrt() / 0.1).log10();
        let predicted = openmix_audio::eq_response_db(&d, RATE, hz);
        assert!(
            (f64::from(predicted) - db).abs() < 0.2,
            "{hz}: {predicted} vs {db}"
        );
    }
}
#[test]
fn duck_attack_hold_release_and_rule_cleanup() {
    let mut r = Rig::new(2);
    let mut config = AutoDuckConfig {
        enabled: true,
        rules: vec![AutoDuckRule {
            source: Endpoint::Input(r.id),
            target: Endpoint::Bus(AudioBusId::Master),
            attack_ms: 10.0,
            hold_ms: 16.0,
            release_ms: 32.0,
            ..Default::default()
        }],
    };
    let sync = |r: &mut Rig, c: &AutoDuckConfig| {
        r.ctl
            .apply_core_delta(AudioControlDelta::DuckingUpdated { config: c.clone() })
            .unwrap();
    };
    let block = |r: &mut Rig, x| r.block(&[x; BLOCK * 2]).buses[0].duck_reduction_db;
    sync(&mut r, &config);
    close(block(&mut r, 0.5), -6.375, 0.05);
    close(block(&mut r, 0.5), -12.0, 0.05);
    close(
        r.left[BLOCK - 1],
        0.5 * openmix_core::db_to_linear(-12.0),
        0.001,
    );
    for _ in 0..3 {
        close(block(&mut r, 0.0), -12.0, 0.05);
    }
    close(block(&mut r, 0.0), -10.0, 0.05);
    for _ in 0..5 {
        block(&mut r, 0.0);
    }
    close(block(&mut r, 0.0), 0.0, 0.05);
    for remove in [false, true] {
        config.enabled = true;
        sync(&mut r, &config);
        block(&mut r, 0.5);
        close(block(&mut r, 0.5), -12.0, 0.05);
        if remove {
            config.rules.clear();
        } else {
            config.enabled = false;
        }
        sync(&mut r, &config);
        close(block(&mut r, 0.5), -10.0, 0.05);
        for _ in 0..6 {
            block(&mut r, 0.5);
        }
        close(
            r.ctl.export_core_meter_frame().buses[0].duck_reduction_db,
            0.0,
            0.01,
        );
    }
}

#[test]
fn late_stream_binding_and_slot_reuse_do_not_leave_stale_keys() {
    let mut rig = Rig::new(2);
    let id = openmix_core::InputId::new();
    let target = Endpoint::Input(rig.id);
    let mut rule = AutoDuckRule::new(Endpoint::Input(id), target);
    rule.attack_ms = 1.0;
    rule.release_ms = 20.0;
    let mut weaker = AutoDuckRule::new(Endpoint::Bus(AudioBusId::Master), target);
    weaker.duck_amount_db = -4.0;
    weaker.attack_ms = 1.0;
    weaker.release_ms = 20.0;
    let config = AutoDuckConfig {
        enabled: true,
        rules: vec![rule, weaker],
    };
    rig.ctl
        .apply_core_delta(AudioControlDelta::DuckingUpdated { config })
        .unwrap();
    let mut key = rig.ctl.attach_input_stream(id, RATE, 2).unwrap();
    key.push_interleaved(&[0.25; BLOCK * 2]);
    rig.block(&[0.5; BLOCK * 2]);
    close(
        rig.ctl.export_core_meter_frame().inputs[&rig.id].duck_reduction_db,
        -12.0,
        0.01,
    );
    rig.ctl
        .apply_core_delta(AudioControlDelta::InputRemoved { id })
        .unwrap();
    let mut other = rig
        .ctl
        .attach_input_stream(openmix_core::InputId::new(), RATE, 2)
        .unwrap();
    for _ in 0..8 {
        other.push_interleaved(&[0.25; BLOCK * 2]);
        rig.block(&[0.5; BLOCK * 2]);
    }
    close(
        rig.ctl.export_core_meter_frame().inputs[&rig.id].duck_reduction_db,
        -4.0,
        0.01,
    );
}

#[test]
fn removing_a_weaker_rule_does_not_extend_the_stronger_rules_release() {
    let mut rig = Rig::new(2);
    let mut strong = AutoDuckRule::new(Endpoint::Input(rig.id), Endpoint::Bus(AudioBusId::Master));
    strong.attack_ms = 1.0;
    strong.release_ms = 20.0;
    let mut weak = AutoDuckRule::new(strong.source, strong.target);
    weak.attack_ms = 1.0;
    weak.duck_amount_db = -2.0;
    weak.release_ms = 1000.0;
    let mut config = AutoDuckConfig {
        enabled: true,
        rules: vec![strong, weak],
    };
    rig.ctl
        .apply_core_delta(AudioControlDelta::DuckingUpdated {
            config: config.clone(),
        })
        .unwrap();
    close(
        rig.block(&[0.5; BLOCK * 2]).buses[0].duck_reduction_db,
        -12.0,
        0.01,
    );
    config.rules.pop();
    config.enabled = false;
    rig.ctl
        .apply_core_delta(AudioControlDelta::DuckingUpdated { config })
        .unwrap();
    for _ in 0..4 {
        rig.block(&[0.5; BLOCK * 2]);
    }
    close(
        rig.ctl.export_core_meter_frame().buses[0].duck_reduction_db,
        -1.96,
        0.01,
    );
}

#[test]
fn master_true_peak_holds_session_max_until_loudness_reset() {
    let mut rig = Rig::new(2);
    // Drive a brief loud burst (~ -6 dBFS) followed by silence.
    let _ = rig.tone(1000.0, 0.5, 4);
    let peak_after_burst = rig
        .ctl
        .export_core_meter_frame()
        .master_loudness
        .true_peak_dbtp;
    assert!(
        peak_after_burst > -10.0,
        "expected audible true peak after burst, got {peak_after_burst}"
    );
    // Subsequent silent blocks must hold the session maximum true peak (never drop back to -120 dBTP).
    rig.block(&[0.0; BLOCK * 2]);
    let peak_after_tail = rig
        .ctl
        .export_core_meter_frame()
        .master_loudness
        .true_peak_dbtp;
    assert!(
        peak_after_tail >= peak_after_burst - 0.01,
        "expected session max true peak to hold >= {peak_after_burst}, got {peak_after_tail}"
    );
    for _ in 0..8 {
        rig.block(&[0.0; BLOCK * 2]);
    }
    let held_peak = rig
        .ctl
        .export_core_meter_frame()
        .master_loudness
        .true_peak_dbtp;
    close(held_peak, peak_after_tail, 0.01);
    // Explicit loudness reset clears the held session maximum back to floor.
    rig.ctl
        .dispatch(openmix_audio::AudioCommand::ResetLoudness)
        .unwrap();
    rig.block(&[0.0; BLOCK * 2]);
    let reset_peak = rig
        .ctl
        .export_core_meter_frame()
        .master_loudness
        .true_peak_dbtp;
    assert!(
        reset_peak <= -119.0,
        "expected true peak to reset to silence floor after ResetLoudness, got {reset_peak}"
    );
}
