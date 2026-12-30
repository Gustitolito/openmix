//! Audio control plane: routing wire format, fader/gain/balance math, parameter
//! bounds, bus commands, the AFV matrix, and `AudioControlDelta` emission.

mod common;

use common::{
    add_color, add_video, apply, assert_close, assert_close_tol, assert_rejected, engine,
    has_event, reject, tick_ms,
};
use openmix_core::{
    AudioBusId, AudioBusRouting, AudioBusState, AudioChannelMode, AudioControlDelta,
    AudioDspConfig, ChannelMatrixEntry, CommandOutcome, CoreCommand, CoreError, HeadphonesState,
    InputId, LayerConfig, LayerSlot, MixId, OverlayChannel, ProductionSettings, SoloMode,
    StudioEngine, StudioEventKind, TransitionKind, amplitude_to_fader, balance_gains, db_to_linear,
    effective_channel_volumes, fader_to_amplitude,
};

fn on_air(engine: &StudioEngine, input: InputId) -> bool {
    engine
        .state()
        .input_by_id(input)
        .expect("input")
        .audio
        .effective_on_air
}

fn crossfades(outcome: &CommandOutcome) -> Vec<(Option<InputId>, Option<InputId>, f32)> {
    outcome
        .audio_deltas
        .iter()
        .filter_map(|delta| match delta {
            AudioControlDelta::TransitionAudioCrossfade { from, to, progress } => {
                Some((*from, *to, *progress))
            }
            _ => None,
        })
        .collect()
}

fn full_sync(outcome: &CommandOutcome) -> Option<&openmix_core::AudioFullSyncPayload> {
    outcome.audio_deltas.iter().find_map(|delta| match delta {
        AudioControlDelta::FullSync(payload) => Some(payload.as_ref()),
        _ => None,
    })
}

#[test]
fn routing_bitmask_wire_format_round_trips() {
    let mag = AudioBusRouting::MASTER | AudioBusRouting::BUS_A | AudioBusRouting::BUS_G;
    assert_eq!(mag.to_wire_string(), "M,A,G");
    assert_eq!(AudioBusRouting::from_wire_str("M,A,G"), Ok(mag));
    assert_eq!(
        AudioBusRouting::from_wire_str(" g , m ,a "),
        Ok(mag),
        "whitespace, case, and order"
    );
    assert_eq!(
        AudioBusRouting::from_wire_str("master,b"),
        Ok(AudioBusRouting::MASTER | AudioBusRouting::BUS_B)
    );
    assert_eq!(AudioBusRouting::all().to_wire_string(), "M,A,B,C,D,E,F,G");
    assert_eq!(AudioBusRouting::empty().to_wire_string(), "");
    assert_eq!(
        AudioBusRouting::from_wire_str(""),
        Ok(AudioBusRouting::empty())
    );
    assert_eq!(
        AudioBusRouting::from_wire_str("   "),
        Ok(AudioBusRouting::empty())
    );
    for (raw, token) in [("M,X", "X"), ("M,,A", ""), ("H", "H")] {
        assert_eq!(
            AudioBusRouting::from_wire_str(raw),
            Err(CoreError::InvalidParameter {
                field: "buses",
                detail: format!("unknown audio bus token '{token}'"),
            })
        );
    }
    for (index, bus) in AudioBusId::ALL.into_iter().enumerate() {
        assert_eq!(bus.index(), index);
        assert_eq!(AudioBusId::from_index(index), Some(bus));
        assert_eq!(u32::from(bus.routing_flag().bits()), 1 << index);
        assert_eq!(AudioBusId::from_wire_token(bus.wire_token()), Some(bus));
        assert!(AudioBusRouting::all().routes_to(bus));
        assert_eq!(
            mag.routes_to(bus),
            matches!(
                bus,
                AudioBusId::Master | AudioBusId::BusA | AudioBusId::BusG
            )
        );
        let single = AudioBusRouting::from_wire_str(bus.wire_token()).expect("token parses");
        assert_eq!(single, bus.routing_flag());
    }
    assert_eq!(AudioBusId::from_index(8), None);
}

#[test]
fn quartic_fader_curve_matches_reference_points() {
    for (fader, amplitude) in [
        (0.0, 0.0),
        (25.0, 0.003_906_25),
        (50.0, 0.0625),
        (75.0, 0.316_406_25),
        (100.0, 1.0),
    ] {
        assert_close_tol(fader_to_amplitude(fader), amplitude, 1e-7);
        assert_close_tol(amplitude_to_fader(amplitude), fader, 1e-4);
    }
    for step in 0..=20u8 {
        let fader = f32::from(step) * 5.0;
        assert_close_tol(amplitude_to_fader(fader_to_amplitude(fader)), fader, 1e-3);
    }
    assert_close(fader_to_amplitude(150.0), 1.0);
    assert_close(fader_to_amplitude(-10.0), 0.0);
    assert_close(amplitude_to_fader(2.0), 100.0);
}

#[test]
fn balance_and_gain_math() {
    let cases = [
        (-1.0, (1.0, 0.0)),
        (0.0, (1.0, 1.0)),
        (1.0, (0.0, 1.0)),
        (-0.5, (1.0, 0.5)),
        (0.5, (0.5, 1.0)),
    ];
    for (balance, (left, right)) in cases {
        let (f1, f2) = effective_channel_volumes(100.0, 0.0, balance);
        assert_close(f1, left);
        assert_close(f2, right);
        let (l, r) = balance_gains(balance);
        assert_close(l, left);
        assert_close(r, right);
    }
    for (db, linear) in [
        (0.0, 1.0),
        (6.0, 1.995_262_3),
        (-6.0, 0.501_187_2),
        (24.0, 15.848_932),
        (-24.0, 0.063_095_73),
    ] {
        assert_close_tol(db_to_linear(db), linear, 1e-5);
    }
    let (f1, f2) = effective_channel_volumes(50.0, 6.0, 0.5);
    assert_close(f1, 0.0625 * 1.995_262_3 * 0.5);
    assert_close(f2, 0.0625 * 1.995_262_3);
}

#[test]
fn input_gain_and_balance_commands_are_bounded() {
    let mut engine = engine();
    let clip = add_video(&mut engine, 1, "Clip");
    apply(
        &mut engine,
        CoreCommand::SetInputVolume {
            id: clip,
            volume: 50.0,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputGainDb {
            id: clip,
            gain_db: 6.0,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputBalance {
            id: clip,
            balance: 0.5,
        },
    );
    let (f1, f2) = engine
        .state()
        .input_by_id(clip)
        .expect("clip")
        .audio
        .channel_volumes();
    assert_close(f1, 0.0625 * 1.995_262_3 * 0.5);
    assert_close(f2, 0.0625 * 1.995_262_3);
    for gain_db in [-24.0, 24.0] {
        apply(
            &mut engine,
            CoreCommand::SetInputGainDb { id: clip, gain_db },
        );
    }
    for (cmd, field) in [
        (
            CoreCommand::SetInputGainDb {
                id: clip,
                gain_db: 24.5,
            },
            "gain_db",
        ),
        (
            CoreCommand::SetInputGainDb {
                id: clip,
                gain_db: -24.5,
            },
            "gain_db",
        ),
        (
            CoreCommand::SetInputVolume {
                id: clip,
                volume: 100.5,
            },
            "volume",
        ),
        (
            CoreCommand::SetInputBalance {
                id: clip,
                balance: -1.5,
            },
            "balance",
        ),
    ] {
        assert!(
            matches!(reject(&mut engine, cmd), CoreError::InvalidParameter { field: f, .. } if f == field)
        );
    }
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputVolume {
            id: clip,
            volume: f32::NAN,
        },
        &CoreError::NonFiniteFloat { field: "volume" },
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputBalance {
            id: clip,
            balance: f32::INFINITY,
        },
        &CoreError::NonFiniteFloat { field: "balance" },
    );
}

#[test]
fn lip_sync_delay_is_bounded() {
    let mut engine = engine();
    let clip = add_video(&mut engine, 1, "Clip");
    for delay_ms in [0, 250, 500] {
        apply(
            &mut engine,
            CoreCommand::SetInputAudioDelay { id: clip, delay_ms },
        );
    }
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputAudioDelay {
            id: clip,
            delay_ms: 501,
        },
        &CoreError::InvalidParameter {
            field: "delay_ms",
            detail: "501 is not in 0..=500".to_owned(),
        },
    );
}

#[test]
fn channel_modes_and_custom_matrix_bounds() {
    let mut engine = engine();
    let clip = add_video(&mut engine, 1, "Clip");
    let entry = |source_channel, dest_channel, gain| ChannelMatrixEntry {
        source_channel,
        dest_channel,
        gain,
    };
    let modes = [
        AudioChannelMode::Stereo,
        AudioChannelMode::MonoSum,
        AudioChannelMode::LeftOnly,
        AudioChannelMode::RightOnly,
        AudioChannelMode::SwapLR,
        AudioChannelMode::CustomMatrix(vec![entry(0, 0, 0.0), entry(15, 1, 2.0)]),
    ];
    for mode in modes {
        apply(
            &mut engine,
            CoreCommand::SetInputAudioChannelMode {
                id: clip,
                mode: mode.clone(),
            },
        );
        assert_eq!(
            engine
                .state()
                .input_by_id(clip)
                .expect("clip")
                .audio
                .channel_mode,
            mode
        );
    }
    let matrix = |e| CoreCommand::SetInputAudioChannelMode {
        id: clip,
        mode: AudioChannelMode::CustomMatrix(vec![e]),
    };
    assert_rejected(
        &mut engine,
        matrix(entry(16, 0, 1.0)),
        &CoreError::InvalidParameter {
            field: "source_channel",
            detail: "16 is not in 0..=15".to_owned(),
        },
    );
    assert_rejected(
        &mut engine,
        matrix(entry(0, 2, 1.0)),
        &CoreError::InvalidParameter {
            field: "dest_channel",
            detail: "2 is not in 0..=1".to_owned(),
        },
    );
    assert!(matches!(
        reject(&mut engine, matrix(entry(0, 1, 2.5))),
        CoreError::InvalidParameter {
            field: "matrix_gain",
            ..
        }
    ));
    assert_rejected(
        &mut engine,
        matrix(entry(0, 1, f32::NAN)),
        &CoreError::NonFiniteFloat {
            field: "matrix_gain",
        },
    );
}

#[test]
fn dsp_settings_are_validated_on_inputs_and_buses() {
    let mut engine = engine();
    let clip = add_video(&mut engine, 1, "Clip");
    let dsp = AudioDspConfig {
        hpf_enabled: true,
        hpf_freq_hz: 120.0,
        eq_enabled: true,
        eq_low_gain_db: -18.0,
        eq_high_gain_db: 18.0,
        comp_enabled: true,
        comp_ratio: 20.0,
        limiter_enabled: true,
        limiter_ceiling_db: -12.0,
        ..AudioDspConfig::default()
    };
    apply(&mut engine, CoreCommand::SetInputAudioDsp { id: clip, dsp });
    apply(
        &mut engine,
        CoreCommand::SetBusDsp {
            bus: AudioBusId::BusB,
            dsp,
        },
    );
    assert_eq!(engine.state().audio.bus(AudioBusId::BusB).dsp, dsp);
    let bad_hpf = AudioDspConfig {
        hpf_freq_hz: 10.0,
        ..dsp
    };
    assert!(matches!(
        reject(
            &mut engine,
            CoreCommand::SetInputAudioDsp {
                id: clip,
                dsp: bad_hpf
            }
        ),
        CoreError::InvalidParameter {
            field: "hpf_freq_hz",
            ..
        }
    ));
    let bad_ratio = AudioDspConfig {
        comp_ratio: f32::NAN,
        ..dsp
    };
    assert_rejected(
        &mut engine,
        CoreCommand::SetBusDsp {
            bus: AudioBusId::Master,
            dsp: bad_ratio,
        },
        &CoreError::NonFiniteFloat {
            field: "comp_ratio",
        },
    );
}

#[test]
fn headphones_are_validated_and_synced() {
    let mut engine = engine();
    let headphones = HeadphonesState {
        volume: 80.0,
        muted: true,
        solo_mode: SoloMode::Afl,
        monitor_bus: AudioBusId::BusC,
    };
    let outcome = apply(&mut engine, CoreCommand::SetHeadphones { headphones });
    assert_eq!(engine.state().audio.headphones, headphones);
    assert!(has_event(&outcome, &StudioEventKind::HeadphonesChanged));
    assert!(
        outcome
            .audio_deltas
            .contains(&AudioControlDelta::HeadphonesUpdated { state: headphones })
    );
    let loud = HeadphonesState {
        volume: 101.0,
        ..headphones
    };
    assert!(matches!(
        reject(&mut engine, CoreCommand::SetHeadphones { headphones: loud }),
        CoreError::InvalidParameter {
            field: "volume",
            ..
        }
    ));
    assert_eq!(HeadphonesState::default().solo_mode, SoloMode::Pfl);
    assert_eq!(HeadphonesState::default().monitor_bus, AudioBusId::Master);
}

#[test]
fn bus_commands_apply_to_master_and_buses_a_to_g() {
    let mut engine = engine();
    for bus in AudioBusId::ALL {
        let state = engine.state().audio.bus(bus).clone();
        assert_eq!(state, AudioBusState::new(bus));
        assert_eq!(
            (state.name.as_str(), state.enabled, state.solo),
            (bus.default_name(), true, false)
        );
        assert_eq!(state.send_to_master, bus != AudioBusId::Master);

        let outcome = apply(&mut engine, CoreCommand::SetBusVolume { bus, volume: 80.0 });
        assert!(has_event(
            &outcome,
            &StudioEventKind::AudioBusChanged {
                bus,
                muted: false,
                solo: false,
                volume: 80.0
            }
        ));
        assert!(
            outcome
                .audio_deltas
                .iter()
                .any(|d| matches!(d, AudioControlDelta::BusUpdated { state } if state.id == bus))
        );
        apply(
            &mut engine,
            CoreCommand::SetBusGainDb { bus, gain_db: -6.0 },
        );
        apply(&mut engine, CoreCommand::SetBusMute { bus, muted: true });
        assert!(engine.state().audio.bus(bus).muted);
        apply(&mut engine, CoreCommand::ToggleBusMute { bus });
        assert!(!engine.state().audio.bus(bus).muted);
        common::assert_noop(&mut engine, CoreCommand::SetBusMute { bus, muted: false });

        if bus == AudioBusId::Master {
            assert_rejected(
                &mut engine,
                CoreCommand::SetBusSolo { bus, solo: true },
                &CoreError::InvalidParameter {
                    field: "bus",
                    detail: "solo is only applicable to buses A..G".to_owned(),
                },
            );
            assert_rejected(
                &mut engine,
                CoreCommand::SetBusSendToMaster { bus, enabled: true },
                &CoreError::InvalidParameter {
                    field: "bus",
                    detail: "send_to_master is only applicable to buses A..G".to_owned(),
                },
            );
        } else {
            let outcome = apply(&mut engine, CoreCommand::SetBusSolo { bus, solo: true });
            assert!(has_event(
                &outcome,
                &StudioEventKind::AudioBusChanged {
                    bus,
                    muted: false,
                    solo: true,
                    volume: 80.0
                }
            ));
            apply(
                &mut engine,
                CoreCommand::SetBusSendToMaster {
                    bus,
                    enabled: false,
                },
            );
            assert!(!engine.state().audio.bus(bus).send_to_master);
        }
        let state = engine.state().audio.bus(bus);
        assert_close(state.volume, 80.0);
        assert_close(state.gain_db, -6.0);
        assert!(matches!(
            reject(
                &mut engine,
                CoreCommand::SetBusVolume { bus, volume: 120.0 }
            ),
            CoreError::InvalidParameter {
                field: "volume",
                ..
            }
        ));
        assert_rejected(
            &mut engine,
            CoreCommand::SetBusGainDb {
                bus,
                gain_db: f32::NAN,
            },
            &CoreError::NonFiniteFloat { field: "gain_db" },
        );
    }
    let master = engine.state().audio.bus(AudioBusId::Master);
    assert!(
        master.enabled && !master.solo && !master.send_to_master,
        "Master invariants hold"
    );
}

#[test]
fn afv_follows_program_preview_and_transitions() {
    let mut engine = engine();
    let a = add_video(&mut engine, 1, "A");
    let b = add_video(&mut engine, 2, "B");
    let c = add_video(&mut engine, 3, "C");
    assert_eq!(
        [on_air(&engine, a), on_air(&engine, b), on_air(&engine, c)],
        [true, false, false]
    );
    apply(
        &mut engine,
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(1000),
            target_input: None,
        },
    );
    assert_eq!(
        [on_air(&engine, a), on_air(&engine, b), on_air(&engine, c)],
        [true, true, false]
    );
    let outcome = tick_ms(&mut engine, 1000);
    assert_eq!(
        [on_air(&engine, a), on_air(&engine, b), on_air(&engine, c)],
        [false, true, false]
    );
    assert!(outcome.events.iter().any(|e| matches!(e.kind, StudioEventKind::InputAudioChanged { id, effective_on_air: false, .. } if id == a)));

    apply(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix2,
            input: c,
        },
    );
    assert!(!on_air(&engine, c), "aux mixes do not drive AFV");
}

#[test]
fn afv_follows_active_overlays_only() {
    let mut engine = engine();
    add_color(&mut engine, 1, "Program");
    let clip = add_video(&mut engine, 2, "Clip");
    let channel = OverlayChannel::Channel2;
    apply(
        &mut engine,
        CoreCommand::OverlayPreview {
            channel,
            input: clip,
        },
    );
    assert!(!on_air(&engine, clip), "Previewing");
    apply(
        &mut engine,
        CoreCommand::OverlayIn {
            channel,
            input: clip,
        },
    );
    assert!(on_air(&engine, clip), "TransitionIn");
    tick_ms(&mut engine, 500);
    assert!(on_air(&engine, clip), "OnAir");
    apply(&mut engine, CoreCommand::OverlayOut { channel });
    assert!(on_air(&engine, clip), "TransitionOut");
    tick_ms(&mut engine, 500);
    assert!(!on_air(&engine, clip), "Off");
}

#[test]
fn afv_follows_visible_layers_recursively() {
    let mut engine = engine();
    let program = add_color(&mut engine, 1, "Program");
    let preview = add_color(&mut engine, 2, "Preview");
    let first = add_video(&mut engine, 3, "First");
    let second = add_video(&mut engine, 4, "Second");
    let layer = |parent, source| CoreCommand::SetLayer {
        parent,
        layer_slot: LayerSlot::L1,
        layer: Some(LayerConfig::new(source)),
    };
    let visibility = |parent, visible| CoreCommand::SetLayerVisibility {
        parent,
        layer_slot: LayerSlot::L1,
        visible,
    };
    apply(&mut engine, layer(preview, second));
    assert!(!on_air(&engine, second), "preview layers are not on air");
    apply(&mut engine, layer(program, first));
    assert!(on_air(&engine, first), "1-hop visible layer");
    apply(&mut engine, layer(first, second));
    assert!(on_air(&engine, second), "2-hop visible layer");
    apply(&mut engine, visibility(first, false));
    assert!(
        on_air(&engine, first) && !on_air(&engine, second),
        "hidden 2nd hop"
    );
    apply(&mut engine, visibility(first, true));
    apply(&mut engine, visibility(program, false));
    assert!(
        !on_air(&engine, first) && !on_air(&engine, second),
        "hidden 1st hop hides the chain"
    );
}

#[test]
fn afv_respects_mute_auto_mix_and_has_audio() {
    let mut engine = engine();
    let program = add_video(&mut engine, 1, "Program");
    add_color(&mut engine, 2, "Preview");
    let backstage = add_video(&mut engine, 3, "Backstage");
    apply(
        &mut engine,
        CoreCommand::SetInputMute {
            id: program,
            muted: true,
        },
    );
    assert!(!on_air(&engine, program), "manual mute overrides AFV");
    apply(&mut engine, CoreCommand::ToggleInputMute { id: program });
    assert!(on_air(&engine, program));

    assert!(!on_air(&engine, backstage));
    apply(
        &mut engine,
        CoreCommand::SetInputAutoMix {
            id: backstage,
            enabled: false,
        },
    );
    assert!(
        on_air(&engine, backstage),
        "AFV off: always live when unmuted"
    );
    apply(
        &mut engine,
        CoreCommand::SetInputMute {
            id: backstage,
            muted: true,
        },
    );
    assert!(!on_air(&engine, backstage));

    let mut silent = common::engine();
    let color = add_color(&mut silent, 1, "Color");
    assert!(!on_air(&silent, color), "no audio track");
    apply(
        &mut silent,
        CoreCommand::ReportInputAudioCapability {
            id: color,
            has_audio: true,
        },
    );
    assert!(on_air(&silent, color));

    apply(
        &mut engine,
        CoreCommand::SetInputSolo {
            id: backstage,
            solo: true,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputSoloPfl {
            id: backstage,
            pfl: false,
        },
    );
    let audio = &engine
        .state()
        .input_by_id(backstage)
        .expect("backstage")
        .audio;
    assert!(audio.solo && !audio.solo_pfl);
}

#[test]
fn input_and_bus_audio_deltas_are_emitted() {
    let mut engine = engine();
    let outcome = apply(
        &mut engine,
        common::add_cmd(common::id(1), "A", common::video_source("a.mp4")),
    );
    let a = common::id(1);
    assert!(outcome.audio_deltas.iter().any(|d| matches!(d, AudioControlDelta::InputAdded { id, state } if *id == a && state.effective_on_air)));
    assert!(
        !outcome
            .audio_deltas
            .iter()
            .any(|d| matches!(d, AudioControlDelta::InputUpdated { .. }))
    );

    let outcome = apply(
        &mut engine,
        CoreCommand::SetInputVolume {
            id: a,
            volume: 50.0,
        },
    );
    assert!(outcome.audio_deltas.iter().any(|d| matches!(d, AudioControlDelta::InputUpdated { id, state } if *id == a && state.volume > 49.9 && state.volume < 50.1)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputAudioChanged {
            id: a,
            muted: false,
            effective_on_air: true,
            volume: 50.0,
            buses: AudioBusRouting::MASTER
        }
    ));
    apply(
        &mut engine,
        CoreCommand::SetInputAudioBuses {
            id: a,
            buses: AudioBusRouting::MASTER | AudioBusRouting::BUS_A,
        },
    );
    let outcome = apply(
        &mut engine,
        CoreCommand::ToggleInputAudioBus {
            id: a,
            bus: AudioBusId::BusG,
        },
    );
    let expected = AudioBusRouting::MASTER | AudioBusRouting::BUS_A | AudioBusRouting::BUS_G;
    assert!(outcome.audio_deltas.iter().any(
        |d| matches!(d, AudioControlDelta::InputUpdated { state, .. } if state.buses == expected)
    ));
    let outcome = apply(
        &mut engine,
        CoreCommand::SetInputMute { id: a, muted: true },
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputAudioChanged {
            id: a,
            muted: true,
            effective_on_air: false,
            volume: 50.0,
            buses: expected
        }
    ));
}

#[test]
fn transition_and_fade_to_black_audio_deltas_are_emitted() {
    let mut engine = engine();
    let a = add_video(&mut engine, 1, "A");
    let b = add_video(&mut engine, 2, "B");
    let outcome = apply(
        &mut engine,
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(400),
            target_input: None,
        },
    );
    assert_eq!(crossfades(&outcome), vec![(Some(a), Some(b), 0.0)]);
    let mut progress = Vec::new();
    for _ in 0..4 {
        progress.extend(
            crossfades(&tick_ms(&mut engine, 100))
                .into_iter()
                .map(|(_, _, p)| p),
        );
    }
    assert_eq!(progress, vec![0.25, 0.5, 0.75, 1.0]);
    apply(
        &mut engine,
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(400),
            target_input: None,
        },
    );
    let outcome = apply(
        &mut engine,
        CoreCommand::CancelTransition { mix: MixId::Main },
    );
    assert_eq!(crossfades(&outcome), vec![(Some(b), Some(a), 0.0)]);

    let outcome = apply(
        &mut engine,
        CoreCommand::SetFadeToBlack {
            active: true,
            duration_ms: Some(0),
        },
    );
    assert!(
        outcome
            .audio_deltas
            .contains(&AudioControlDelta::FadeToBlackGain { gain: 0.0 })
    );
    let outcome = apply(&mut engine, CoreCommand::RemoveInput { id: b });
    assert!(
        outcome
            .audio_deltas
            .contains(&AudioControlDelta::InputRemoved { id: b })
    );
}

#[test]
fn full_sync_on_sample_rate_change_preset_load_and_reset() {
    let mut engine = engine();
    add_video(&mut engine, 1, "A");
    let wider = ProductionSettings {
        width: 1280,
        height: 720,
        ..ProductionSettings::default()
    };
    assert!(
        full_sync(&apply(
            &mut engine,
            CoreCommand::SetProductionSettings(wider.clone())
        ))
        .is_none()
    );
    let resampled = ProductionSettings {
        sample_rate_hz: 44_100,
        ..wider
    };
    let outcome = apply(&mut engine, CoreCommand::SetProductionSettings(resampled));
    let payload = full_sync(&outcome).expect("sample-rate change resyncs audio");
    assert_eq!((payload.sample_rate_hz, payload.inputs.len()), (44_100, 1));
    assert_eq!(
        outcome.audio_deltas.len(),
        1,
        "FullSync replaces per-input deltas"
    );

    apply(
        &mut engine,
        CoreCommand::SetFadeToBlack {
            active: true,
            duration_ms: Some(0),
        },
    );
    let preset = engine.export_preset("Show", "");
    let outcome = apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    let payload = full_sync(&outcome).expect("preset load resyncs audio");
    assert_close(payload.ftb_gain, 1.0);
    assert_eq!(payload.buses, engine.state().audio.buses);

    let outcome = apply(&mut engine, CoreCommand::ResetStudio);
    let payload = full_sync(&outcome).expect("reset resyncs audio");
    assert_eq!(
        payload.inputs,
        [] as [(openmix_core::InputId, openmix_core::InputAudioState); 0]
    );
    assert_eq!(payload.sample_rate_hz, 48_000);
    assert_eq!(payload.headphones, HeadphonesState::default());
}

#[test]
fn broadcast_audio_history_and_legacy_eq() {
    use openmix_core::{
        AudioDspPresetKind, AudioDuckEndpoint, AutoDuckConfig, AutoDuckRule, LoudnessStandard,
        LoudnessTargetConfig,
    };
    let mut e = engine();
    let id = add_video(&mut e, 1, "Host");
    let legacy = AudioDspConfig {
        eq_enabled: true,
        eq_low_gain_db: 1.5,
        eq_mid_gain_db: -2.0,
        eq_high_gain_db: 3.0,
        ..Default::default()
    };
    let mut dsp = legacy;
    dsp.pro.deesser.enabled = true;
    for d in [legacy, dsp] {
        apply(&mut e, CoreCommand::SetInputAudioDsp { id, dsp: d });
    }
    let current = e.state().input_by_id(id).unwrap().audio.dsp;
    assert_eq!(legacy.effective_eq_bands(), current.effective_eq_bands());
    let mut collapsed = current;
    collapsed.pro.deesser.enabled = false;
    collapsed.normalize_eq_sync(Some(&current));
    assert_eq!(collapsed, legacy);
    let preset = AudioDspPresetKind::PodcastVocal;
    apply(&mut e, CoreCommand::ApplyInputAudioDspPreset { id, preset });
    apply(&mut e, CoreCommand::Undo);
    assert_eq!(e.state().input_by_id(id).unwrap().audio.dsp, current);
    apply(&mut e, CoreCommand::Redo);
    assert_eq!(
        e.state().input_by_id(id).unwrap().audio.dsp,
        preset.to_dsp_config()
    );
    let target = LoudnessTargetConfig::for_standard(LoudnessStandard::AtscA85);
    apply(&mut e, CoreCommand::SetLoudnessTarget { target });
    assert!(has_event(
        &apply(&mut e, CoreCommand::Undo),
        &StudioEventKind::LoudnessTargetUpdated
    ));
    apply(&mut e, CoreCommand::Redo);
    assert_eq!(e.state().audio.loudness_target, target);
    let config = AutoDuckConfig {
        enabled: true,
        rules: vec![AutoDuckRule {
            source: AudioDuckEndpoint::Input(id),
            ..Default::default()
        }],
    };
    apply(
        &mut e,
        CoreCommand::SetAudioDuckingConfig {
            config: config.clone(),
        },
    );
    let removed = apply(&mut e, CoreCommand::RemoveInput { id });
    assert!(has_event(&removed, &StudioEventKind::AudioDuckingUpdated));
    assert_eq!(
        e.state().audio.ducking.rules,
        [] as [openmix_core::AutoDuckRule; 0]
    );
    let restored = apply(&mut e, CoreCommand::Undo);
    assert!(has_event(&restored, &StudioEventKind::AudioDuckingUpdated));
    assert_eq!(full_sync(&restored).unwrap().ducking, config);
    apply(&mut e, CoreCommand::Redo);
    assert_eq!(
        e.state().audio.ducking.rules,
        [] as [openmix_core::AutoDuckRule; 0]
    );
    assert!(
        e.apply(CoreCommand::SetAudioDuckingConfig { config })
            .is_err()
    );
}

#[test]
fn invalid_broadcast_settings_are_transactional() {
    use openmix_core::{AutoDuckConfig, AutoDuckRule, LoudnessTargetConfig, MAX_DUCK_RULES};
    let mut e = engine();
    let rule = AutoDuckRule::default();
    for rules in [
        vec![AutoDuckRule {
            target: rule.source,
            ..rule.clone()
        }],
        vec![AutoDuckRule {
            name: "x".repeat(65),
            ..rule.clone()
        }],
        vec![AutoDuckRule {
            hold_ms: f32::NAN,
            ..rule.clone()
        }],
        vec![AutoDuckRule {
            duck_amount_db: 0.0,
            ..rule.clone()
        }],
        vec![rule.clone(), rule.clone()],
        (0..=MAX_DUCK_RULES)
            .map(|_| AutoDuckRule::new(rule.source, rule.target))
            .collect(),
    ] {
        assert!(
            e.apply(CoreCommand::SetAudioDuckingConfig {
                config: AutoDuckConfig {
                    enabled: true,
                    rules
                }
            })
            .is_err()
        );
    }
    assert!(
        e.apply(CoreCommand::SetLoudnessTarget {
            target: LoudnessTargetConfig {
                target_lufs: -16.0,
                ..Default::default()
            }
        })
        .is_err()
    );
    assert!(e.state().audio.ducking.is_default());
    assert!(e.state().audio.loudness_target.is_default());
}
