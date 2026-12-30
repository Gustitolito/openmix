//! Engine unit tests covering the trickiest state-machine semantics.

use std::time::Duration;

use crate::audio::{AudioBusRouting, fader_to_amplitude};
use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{AudioControlDelta, StudioEventKind};
use crate::ids::{
    DynamicSlot, EngineConfig, InputId, LayerSlot, MixId, OverlayChannel, ProductionSettings,
    SlotNumber, StingerSlot,
};
use crate::input::{InputCategory, InputSourceConfig, InputState};
use crate::outputs::OutputRoutingSource;
use crate::overlay::OverlayState;
use crate::preset::{PresetFormat, deserialize_preset, serialize_preset};
use crate::switcher::{StingerConfig, TransitionKind};
use crate::visual::{CropRect, LayerConfig};

use super::StudioEngine;

fn engine() -> StudioEngine {
    StudioEngine::new(ProductionSettings::default())
}

fn add(engine: &mut StudioEngine, title: &str, source: InputSourceConfig) -> InputId {
    let id = InputId::new();
    engine
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: title.to_owned(),
            short_title: None,
            category: InputCategory::None,
            source,
            insert_at: None,
            auto_assign_bus: true,
        })
        .expect("add input");
    id
}

fn video(engine: &mut StudioEngine, title: &str) -> InputId {
    add(
        engine,
        title,
        InputSourceConfig::VideoFile {
            path: format!("{title}.mp4"),
        },
    )
}

fn kinds(outcome: &crate::event::CommandOutcome) -> Vec<&StudioEventKind> {
    outcome.events.iter().map(|event| &event.kind).collect()
}

#[test]
fn first_inputs_auto_assign_and_blank_titles_fall_back() {
    let mut engine = engine();
    let a = add(&mut engine, "  ", InputSourceConfig::Blank);
    let b = video(&mut engine, "B");
    let state = engine.state();
    assert_eq!(state.mix(MixId::Main).program, Some(a));
    assert_eq!(state.mix(MixId::Main).preview, Some(b));
    assert_eq!(state.inputs[0].title, "Input 1");
    assert_eq!(state.inputs[0].short_title, "Input 1");
    assert!(state.preset_dirty);
    assert_eq!(state.tally_string(), "12");
}

#[test]
fn failed_command_never_mutates() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let revision = engine.revision();
    let before = engine.snapshot();
    let err = engine
        .apply(CoreCommand::SetInputCrop {
            id: a,
            crop: CropRect {
                left: 0.6,
                right: 0.4,
                top: 0.0,
                bottom: 0.0,
            },
        })
        .unwrap_err();
    assert_eq!(err, CoreError::InvalidCropRect);
    let err = engine
        .apply(CoreCommand::SetInputVolume {
            id: a,
            volume: f32::NAN,
        })
        .unwrap_err();
    assert_eq!(err, CoreError::NonFiniteFloat { field: "volume" });
    assert_eq!(engine.revision(), revision);
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn resolve_input_ref_follows_precedence() {
    let mut engine = engine();
    let a = video(&mut engine, "Camera");
    let b = video(&mut engine, "camera");
    let c = video(&mut engine, "2");
    let state = engine.state();
    assert_eq!(state.resolve_input_ref("", MixId::Main), Some(b));
    assert_eq!(state.resolve_input_ref("0", MixId::Main), Some(b));
    assert_eq!(state.resolve_input_ref("-1", MixId::Main), Some(a));
    assert_eq!(
        state.resolve_input_ref(&c.to_string(), MixId::Main),
        Some(c)
    );
    assert_eq!(state.resolve_input_ref("2", MixId::Main), Some(b));
    assert_eq!(state.resolve_input_ref("camera", MixId::Main), Some(b));
    assert_eq!(state.resolve_input_ref("CAMERA", MixId::Main), Some(a));
    assert_eq!(state.resolve_input_ref("missing", MixId::Main), None);
}

#[test]
fn layer_and_virtual_cycles_are_rejected() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let b = video(&mut engine, "B");
    let c = add(
        &mut engine,
        "C",
        InputSourceConfig::Virtual { source_input: a },
    );
    let set = |parent, source| CoreCommand::SetLayer {
        parent,
        layer_slot: LayerSlot::L1,
        layer: Some(LayerConfig::new(source)),
    };
    assert_eq!(
        engine.apply(set(a, a)).unwrap_err(),
        CoreError::LayerCycleDetected {
            parent: a,
            target: a
        }
    );
    engine.apply(set(b, c)).unwrap();
    // A -> B -> C -(virtual)-> A
    assert_eq!(
        engine.apply(set(a, b)).unwrap_err(),
        CoreError::LayerCycleDetected {
            parent: a,
            target: b
        }
    );
}

#[test]
fn remove_input_cascades_every_reference() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let x = video(&mut engine, "X");
    let v = add(
        &mut engine,
        "V",
        InputSourceConfig::Virtual { source_input: x },
    );
    let commands = [
        CoreCommand::SetLayer {
            parent: a,
            layer_slot: LayerSlot::L3,
            layer: Some(LayerConfig::new(x)),
        },
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot2,
            input: Some(x),
        },
        CoreCommand::ConfigureStinger {
            config: StingerConfig {
                input_id: Some(x),
                ..StingerConfig::new(StingerSlot::Stinger1)
            },
        },
        CoreCommand::SetIsoRecorderInputs { inputs: vec![a, x] },
        CoreCommand::SetFullscreenSource {
            output_index: 2,
            source: OutputRoutingSource::Input(x),
        },
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel2,
            input: x,
        },
    ];
    for command in commands {
        engine.apply(command).unwrap();
    }
    let outcome = engine.apply(CoreCommand::RemoveInput { id: x }).unwrap();
    assert!(
        outcome
            .audio_deltas
            .contains(&AudioControlDelta::InputRemoved { id: x })
    );
    let state = engine.state();
    assert_eq!(state.inputs.len(), 2);
    assert_eq!(state.inputs[1].id, v);
    assert_eq!(state.inputs[1].slot, SlotNumber::new(2).unwrap());
    assert_eq!(state.inputs[1].source, InputSourceConfig::Blank);
    assert!(state.inputs[0].layers.is_empty());
    assert_eq!(state.mix(MixId::Main).preview, None);
    assert_eq!(state.dynamic_slots.inputs, [None; 4]);
    assert_eq!(state.transitions.stingers[0].input_id, None);
    assert_eq!(state.outputs.iso_recorder.selected_inputs, vec![a]);
    assert_eq!(
        state.outputs.fullscreen.source_2,
        OutputRoutingSource::Program
    );
    let overlay = state.overlay(OverlayChannel::Channel2);
    assert_eq!(overlay.state, OverlayState::Off);
    assert_eq!((overlay.input, overlay.last_input), (None, None));
}

#[test]
fn auto_transition_completes_on_exact_60fps_tick() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let b = video(&mut engine, "B");
    engine
        .apply(CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: None,
            target_input: None,
        })
        .unwrap();
    assert_eq!(engine.state().tally_string(), "11");
    for _ in 0..30 {
        engine.tick(Duration::from_micros(16_666));
    }
    assert!(engine.state().mix(MixId::Main).active_transition.is_some());
    let outcome = engine.tick(Duration::from_micros(16_666));
    assert!(
        kinds(&outcome).contains(&&StudioEventKind::TransitionCompleted {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            new_program: Some(b),
        })
    );
    let main = engine.state().mix(MixId::Main);
    assert_eq!((main.program, main.preview), (Some(b), Some(a)));
    assert!(engine.tick(Duration::ZERO).is_noop());
}

#[test]
fn tbar_drag_completes_flips_and_cancels() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let b = video(&mut engine, "B");
    let set = |position| CoreCommand::SetTBar {
        mix: MixId::Main,
        position,
    };
    engine.apply(set(0.4)).unwrap();
    engine.apply(set(0.0)).unwrap();
    let main = engine.state().mix(MixId::Main);
    assert_eq!((main.program, main.preview), (Some(a), Some(b)));
    assert!(main.active_transition.is_none());

    engine.apply(set(0.5)).unwrap();
    engine.apply(set(1.0)).unwrap();
    let main = engine.state().mix(MixId::Main);
    assert_eq!((main.program, main.preview), (Some(b), Some(a)));
    assert!(main.tbar.inverted);
    // Physical lever still at 1.0 maps back to logical 0.0.
    assert!(main.tbar.raw_to_logical(1.0).abs() < f32::EPSILON);

    // Manual drag -> Auto takeover continues from the current progress.
    engine.apply(set(0.25)).unwrap();
    engine
        .apply(CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(1000),
            target_input: None,
        })
        .unwrap();
    engine.tick(Duration::from_millis(250));
    let progress = engine
        .state()
        .mix(MixId::Main)
        .active_transition
        .as_ref()
        .unwrap()
        .progress;
    assert!((progress - 0.5).abs() < 1e-6);
}

#[test]
fn stinger_cut_point_fires_once_and_resets() {
    let mut engine = engine();
    video(&mut engine, "A");
    video(&mut engine, "B");
    let sting = video(&mut engine, "Sting");
    engine
        .apply(CoreCommand::ConfigureStinger {
            config: StingerConfig {
                input_id: Some(sting),
                ..StingerConfig::new(StingerSlot::Stinger2)
            },
        })
        .unwrap();
    engine
        .apply(CoreCommand::SetTBarEffect {
            kind: TransitionKind::Stinger2,
        })
        .unwrap();
    let fired = |outcome: &crate::event::CommandOutcome| {
        outcome
            .events
            .iter()
            .filter(|e| matches!(e.kind, StudioEventKind::StingerCutPointReached { .. }))
            .count()
    };
    let tbar = |position| CoreCommand::SetTBar {
        mix: MixId::Main,
        position,
    };
    assert_eq!(fired(&engine.apply(tbar(0.3)).unwrap()), 0);
    assert_eq!(fired(&engine.apply(tbar(0.6)).unwrap()), 1);
    assert_eq!(fired(&engine.apply(tbar(0.7)).unwrap()), 0);
    engine.apply(tbar(0.4)).unwrap();
    let transition = engine
        .state()
        .mix(MixId::Main)
        .active_transition
        .clone()
        .unwrap();
    assert!(!transition.stinger_cut_executed);
    assert_eq!(fired(&engine.apply(tbar(0.55)).unwrap()), 1);
}

#[test]
fn overlay_lifecycle_replacement_and_catch_all_noops() {
    let mut engine = engine();
    let x = video(&mut engine, "X");
    let y = video(&mut engine, "Y");
    let ch = OverlayChannel::Channel3;
    let revision = engine.revision();
    for noop in [
        CoreCommand::OverlayOut { channel: ch },
        CoreCommand::OverlayZoom { channel: ch },
    ] {
        let outcome = engine.apply(noop).unwrap();
        assert!(outcome.is_noop());
    }
    assert_eq!(engine.revision(), revision);

    engine
        .apply(CoreCommand::OverlayPreview {
            channel: ch,
            input: x,
        })
        .unwrap();
    assert_eq!(engine.state().tally_string(), "12");
    engine
        .apply(CoreCommand::OverlayToggle {
            channel: ch,
            input: x,
        })
        .unwrap();
    assert_eq!(engine.state().overlay(ch).state, OverlayState::TransitionIn);
    assert_eq!(
        engine
            .apply(CoreCommand::OverlayPreview {
                channel: ch,
                input: y
            })
            .unwrap_err(),
        CoreError::OverlayChannelBusy { channel: ch }
    );
    engine.tick(Duration::from_millis(500));
    assert_eq!(engine.state().overlay(ch).state, OverlayState::OnAir);
    assert!(
        engine
            .apply(CoreCommand::OverlayLast { channel: ch })
            .unwrap()
            .is_noop()
    );

    engine
        .apply(CoreCommand::OverlayIn {
            channel: ch,
            input: y,
        })
        .unwrap();
    let overlay = engine.state().overlay(ch);
    assert_eq!(
        (overlay.state, overlay.pending_input),
        (OverlayState::TransitionOut, Some(y))
    );
    engine.tick(Duration::from_millis(500));
    let overlay = engine.state().overlay(ch);
    assert_eq!(
        (overlay.state, overlay.input),
        (OverlayState::TransitionIn, Some(y))
    );
    engine
        .apply(CoreCommand::OverlayOff { channel: ch })
        .unwrap();
    engine
        .apply(CoreCommand::OverlayLast { channel: ch })
        .unwrap();
    assert_eq!(engine.state().overlay(ch).input, Some(y));
}

#[test]
fn overlay_auto_off_triggers_at_exact_tick() {
    let mut engine = engine();
    let x = video(&mut engine, "X");
    let ch = OverlayChannel::Channel1;
    engine
        .apply(CoreCommand::ConfigureOverlay {
            channel: ch,
            effect: TransitionKind::Cut,
            duration_ms: 0,
            is_stinger: false,
            stinger_slot: None,
            layout: crate::overlay::OverlayLayout::default(),
            auto_off_ms: Some(1),
        })
        .unwrap();
    engine
        .apply(CoreCommand::OverlayIn {
            channel: ch,
            input: x,
        })
        .unwrap();
    engine.tick(Duration::from_micros(999));
    assert_eq!(engine.state().overlay(ch).state, OverlayState::OnAir);
    engine.tick(Duration::from_micros(1));
    assert_eq!(engine.state().overlay(ch).state, OverlayState::Off);
}

#[test]
fn afv_follows_program_overlays_and_visible_layers() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let b = video(&mut engine, "B");
    let c = video(&mut engine, "C");
    let mic = add(
        &mut engine,
        "Mic",
        InputSourceConfig::AudioDevice {
            device_id: "mic".to_owned(),
            channels: 2,
            sample_rate_hz: None,
            loopback: false,
            app_audio: None,
        },
    );
    let on_air = |engine: &StudioEngine, id| {
        engine
            .state()
            .input_by_id(id)
            .unwrap()
            .audio
            .effective_on_air
    };
    assert!(on_air(&engine, a) && !on_air(&engine, b) && !on_air(&engine, c));
    assert!(
        on_air(&engine, mic),
        "AFV is off by default for audio devices"
    );

    let mut layer = LayerConfig::new(c);
    layer.visible = false;
    engine
        .apply(CoreCommand::SetLayer {
            parent: a,
            layer_slot: LayerSlot::L10,
            layer: Some(layer),
        })
        .unwrap();
    assert!(!on_air(&engine, c));
    let outcome = engine
        .apply(CoreCommand::SetLayerVisibility {
            parent: a,
            layer_slot: LayerSlot::L10,
            visible: true,
        })
        .unwrap();
    assert!(on_air(&engine, c));
    assert!(outcome.audio_deltas.iter().any(|delta| matches!(
        delta,
        AudioControlDelta::InputUpdated { id, state } if *id == c && state.effective_on_air
    )));
    engine
        .apply(CoreCommand::SetInputMute { id: a, muted: true })
        .unwrap();
    assert!(!on_air(&engine, a));
}

#[test]
fn fade_to_black_scales_master_without_touching_mute() {
    let mut engine = engine();
    engine
        .apply(CoreCommand::SetBusMute {
            bus: crate::audio::AudioBusId::Master,
            muted: true,
        })
        .unwrap();
    engine.toggle_fade_to_black(MixId::Main).unwrap();
    engine.tick(Duration::from_millis(250));
    let outcome = engine.tick(Duration::from_millis(100));
    assert!(outcome.audio_deltas.iter().any(|delta| matches!(
        delta,
        AudioControlDelta::FadeToBlackGain { gain } if (*gain - 0.3).abs() < 1e-5
    )));
    engine.apply(CoreCommand::ToggleFadeToBlack).unwrap();
    engine.tick(Duration::from_millis(400));
    let ftb = &engine.state().mix(MixId::Main).fade_to_black;
    assert!(!ftb.active && !ftb.transitioning && ftb.progress <= 0.0);
    assert!(engine.state().audio.buses[0].muted);
    assert_eq!(
        engine.toggle_fade_to_black(MixId::Mix3).unwrap_err(),
        CoreError::UnsupportedOnAuxMix { mix: MixId::Mix3 }
    );
}

#[test]
fn output_timers_accumulate_sub_millisecond_ticks() {
    let mut engine = engine();
    engine
        .apply(CoreCommand::SetRecording { active: true })
        .unwrap();
    for _ in 0..1500 {
        engine.tick(Duration::from_micros(333));
    }
    assert_eq!(engine.state().outputs.recording.elapsed_ms, 499);
    assert_eq!(
        engine
            .apply(CoreCommand::SetStreaming {
                channel: Some(4),
                active: true
            })
            .unwrap_err(),
        CoreError::ChannelOutOfRange {
            channel: 4,
            min: 1,
            max: 3
        }
    );
    assert!(!engine.state().preset_dirty);
}

#[test]
fn simulated_playback_loops_and_completes() {
    let mut engine = StudioEngine::with_config(
        ProductionSettings::default(),
        EngineConfig {
            simulate_playback_on_tick: true,
        },
    );
    let a = video(&mut engine, "A");
    engine
        .apply(CoreCommand::ReportInputPlayback {
            id: a,
            state: InputState::Running,
            position_ms: 0,
            duration_ms: 1000,
        })
        .unwrap();
    engine
        .apply(CoreCommand::SetInputMarkPoints {
            id: a,
            mark_in_ms: Some(100),
            mark_out_ms: Some(300),
        })
        .unwrap();
    for _ in 0..600 {
        engine.tick(Duration::from_micros(500));
    }
    let playback = &engine.state().input_by_id(a).unwrap().playback;
    assert_eq!(
        (playback.state, playback.position_ms),
        (InputState::Completed, 300)
    );
    engine
        .apply(CoreCommand::SetInputLoop {
            id: a,
            enabled: true,
        })
        .unwrap();
    engine.apply(CoreCommand::PlayInput { id: a }).unwrap();
    assert_eq!(
        engine.state().input_by_id(a).unwrap().playback.position_ms,
        100
    );
    engine.tick(Duration::from_millis(250));
    let playback = &engine.state().input_by_id(a).unwrap().playback;
    assert_eq!(
        (playback.state, playback.position_ms),
        (InputState::Running, 100)
    );
}

#[test]
fn presets_round_trip_deterministically_in_json_and_toml() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let b = video(&mut engine, "B");
    engine
        .apply(CoreCommand::SetLayer {
            parent: a,
            layer_slot: LayerSlot::L4,
            layer: Some(LayerConfig::new(b)),
        })
        .unwrap();
    engine
        .apply(CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot3,
            input: Some(b),
        })
        .unwrap();
    engine
        .apply(CoreCommand::SetInputBalance {
            id: b,
            balance: -0.0,
        })
        .unwrap();
    let preset = engine.export_preset("Show", "Round trip");
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let text = serialize_preset(&preset, format).unwrap();
        assert_eq!(text, serialize_preset(&preset, format).unwrap());
        // `-0.0` (not just `-0`, which random UUID segments may legitimately contain).
        assert!(!text.contains("-0.0"), "negative zero must be normalized");
        let parsed = deserialize_preset(&text, format).unwrap();
        assert_eq!(parsed.inputs[0].layers, preset.inputs[0].layers);
        assert_eq!(parsed.dynamic_slots, preset.dynamic_slots);

        let mut fresh = StudioEngine::new(ProductionSettings::default());
        let outcome = fresh
            .apply(CoreCommand::LoadPreset {
                preset: Box::new(parsed),
            })
            .unwrap();
        assert!(matches!(
            outcome.audio_deltas[..],
            [AudioControlDelta::FullSync(_)]
        ));
        assert!(!fresh.state().preset_dirty);
        assert_eq!(
            serialize_preset(&fresh.export_preset("Show", "Round trip"), format).unwrap(),
            text
        );
    }
}

#[test]
fn invalid_presets_are_rejected_without_mutation() {
    let mut engine = engine();
    let a = video(&mut engine, "A");
    let good = engine.export_preset("Show", "");
    let before = engine.snapshot();

    let mut future = good.clone();
    future.metadata.schema_version = 99;
    let mut dangling = good.clone();
    dangling.switcher.mixes[1].program = Some(InputId::new());
    let mut duplicate = good.clone();
    duplicate.inputs.push(duplicate.inputs[0].clone());
    duplicate.inputs[1].slot = SlotNumber::new(2).unwrap();
    let mut nan = good.clone();
    nan.inputs[0].transform.pan_x = f32::NAN;
    let mut feedback = good;
    feedback.inputs[0].source = InputSourceConfig::Mix { mix: MixId::Main };

    let expected = vec![
        (
            future,
            CoreError::UnsupportedPresetVersion {
                found: 99,
                max_supported: 1,
            },
        ),
        (
            dangling.clone(),
            CoreError::InputNotFound(dangling.switcher.mixes[1].program.unwrap()),
        ),
        (duplicate, CoreError::DuplicateInputId(a)),
        (nan, CoreError::NonFiniteFloat { field: "pan_x" }),
        (feedback, CoreError::FeedbackMixProhibited),
    ];
    for (preset, error) in expected {
        let result = engine.apply(CoreCommand::LoadPreset {
            preset: Box::new(preset),
        });
        assert_eq!(result.unwrap_err(), error);
        assert_eq!(engine.snapshot(), before);
    }
    assert!(matches!(
        deserialize_preset("{ not json", PresetFormat::Json),
        Err(CoreError::PresetParseError {
            format: PresetFormat::Json,
            ..
        })
    ));
}

#[test]
fn late_preset_save_acknowledgement_cannot_clear_edits_or_recovery() {
    let mut engine = engine();
    add(&mut engine, "A", InputSourceConfig::Blank);
    let saved = engine.snapshot().revision;
    add(&mut engine, "B", InputSourceConfig::Blank);
    let acknowledge = |revision| CoreCommand::MarkPresetSavedAt { revision };
    assert!(engine.apply(acknowledge(saved)).unwrap().is_noop());
    assert!(engine.state().preset_dirty);
    let snapshot = engine.snapshot();
    engine
        .restore_recovery(engine.export_preset("demo", ""))
        .unwrap();
    assert!(
        engine
            .apply(acknowledge(snapshot.revision))
            .unwrap()
            .is_noop()
    );
    assert!(engine.state().preset_dirty);
    let revision = engine.snapshot().revision;
    engine.tick(Duration::from_millis(10));
    engine.apply(acknowledge(revision)).unwrap();
    assert!(!engine.state().preset_dirty);
    assert!(serde_json::to_string(&acknowledge(revision)).is_err());
}

#[test]
fn preset_dirty_tracking_emits_changes() {
    let mut engine = engine();
    let outcome = engine
        .apply(CoreCommand::AddInput {
            id: None,
            title: "A".to_owned(),
            short_title: None,
            category: InputCategory::Red,
            source: InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
    assert!(kinds(&outcome).contains(&&StudioEventKind::PresetDirtyChanged { dirty: true }));
    let outcome = engine.apply(CoreCommand::MarkPresetSaved).unwrap();
    assert!(kinds(&outcome).contains(&&StudioEventKind::PresetDirtyChanged { dirty: false }));
    assert!(
        engine
            .apply(CoreCommand::MarkPresetSaved)
            .unwrap()
            .is_noop()
    );
    engine.tick(Duration::from_millis(5));
    assert!(!engine.state().preset_dirty);
    engine.apply(CoreCommand::ResetStudio).unwrap();
    assert_eq!(engine.state().inputs.len(), 0);
}

#[test]
fn audio_helpers_match_reference_points() {
    assert!((fader_to_amplitude(75.0) - 0.316_406_25).abs() < 1e-6);
    assert!((fader_to_amplitude(50.0) - 0.0625).abs() < 1e-7);
    let routing = AudioBusRouting::from_wire_str("M, a,G").unwrap();
    assert_eq!(routing.to_wire_string(), "M,A,G");
    assert_eq!(AudioBusRouting::empty().to_wire_string(), "");
    assert!(AudioBusRouting::from_wire_str("M,X").is_err());
}

#[test]
fn step_progress_snaps_only_onto_the_target_endpoint() {
    use super::step_progress;
    let tiny = 1.0 / 30_000_000.0; // 1 µs of a 30 s timeline
    assert!(step_progress(0.0, tiny, true) > 0.0);
    assert!(step_progress(1.0, tiny, false) < 1.0);
    assert!((step_progress(1.0 - 1e-7, tiny, true) - 1.0).abs() < f64::EPSILON);
    assert!(step_progress(1e-7, tiny, false).abs() < f64::EPSILON);
    assert!((step_progress(0.9, 0.5, true) - 1.0).abs() < f64::EPSILON);
    assert!(step_progress(0.1, 0.5, false).abs() < f64::EPSILON);
}

#[test]
fn construction_rejects_invalid_production_settings() {
    use crate::ids::FrameRate;
    let invalid = [
        ProductionSettings {
            frame_rate: FrameRate { num: 60, den: 0 },
            ..ProductionSettings::default()
        },
        ProductionSettings {
            frame_rate: FrameRate { num: 0, den: 1 },
            ..ProductionSettings::default()
        },
        ProductionSettings {
            width: 0,
            ..ProductionSettings::default()
        },
        ProductionSettings {
            height: 0,
            ..ProductionSettings::default()
        },
        ProductionSettings {
            sample_rate_hz: 0,
            ..ProductionSettings::default()
        },
    ];
    for settings in invalid {
        let expected = settings.validate().expect_err("settings are invalid");
        assert_eq!(
            StudioEngine::try_new(settings.clone()).map(|_| ()),
            Err(expected.clone())
        );
        assert_eq!(
            StudioEngine::try_with_config(settings.clone(), EngineConfig::default()).map(|_| ()),
            Err(expected)
        );
        assert!(
            std::panic::catch_unwind(|| StudioEngine::new(settings)).is_err(),
            "the infallible constructor refuses invalid settings"
        );
    }

    let settings = ProductionSettings {
        width: 1280,
        height: 720,
        ..ProductionSettings::default()
    };
    let engine = StudioEngine::try_new(settings.clone()).expect("valid settings");
    assert_eq!(engine.state().production, settings);
    assert_eq!(engine.export_preset("p", "").production, settings);
}
