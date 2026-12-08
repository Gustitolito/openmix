//! Switcher buses: auto-assignment, cuts, aux mixes, feedback guard,
//! Fade-to-Black, and tally semantics.

mod common;

use common::{
    add, add_cmd, add_color, add_video, apply, assert_close, assert_rejected, engine, has_event,
    id, tick_ms, tick_us,
};
use openmix_core::{
    AudioBusId, AudioControlDelta, CommandOutcome, CoreCommand, CoreError, InputCategory, InputId,
    InputKind, InputSourceConfig, InputState, LayerConfig, LayerSlot, MixId, OverlayChannel,
    OverlayMask, ProductionSettings, StudioEngine, StudioEventKind, TallyState, TransitionKind,
};

fn start(mix: MixId, kind: TransitionKind, duration_ms: u32) -> CoreCommand {
    CoreCommand::StartTransition {
        mix,
        kind,
        duration_ms: Some(duration_ms),
        target_input: None,
    }
}

fn program_preview(engine: &StudioEngine, mix: MixId) -> (Option<InputId>, Option<InputId>) {
    let bus = engine.state().mix(mix);
    (bus.program, bus.preview)
}

fn ftb_gains(outcome: &CommandOutcome) -> Vec<f32> {
    outcome
        .audio_deltas
        .iter()
        .filter_map(|delta| match delta {
            AudioControlDelta::FadeToBlackGain { gain } => Some(*gain),
            _ => None,
        })
        .collect()
}

fn ftb(engine: &StudioEngine) -> (bool, f32, bool) {
    let state = &engine.state().mix(MixId::Main).fade_to_black;
    (state.active, state.progress, state.transitioning)
}

#[test]
fn first_and_second_inputs_auto_assign_to_main() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    assert_eq!(program_preview(&engine, MixId::Main), (Some(a), None));
    let b = add_color(&mut engine, 2, "B");
    assert_eq!(program_preview(&engine, MixId::Main), (Some(a), Some(b)));
    add_color(&mut engine, 3, "C");
    assert_eq!(program_preview(&engine, MixId::Main), (Some(a), Some(b)));
    for mix in [MixId::Mix2, MixId::Mix3, MixId::Mix4] {
        assert_eq!(
            program_preview(&engine, mix),
            (None, None),
            "aux mixes are never auto-assigned"
        );
    }

    let mut manual = common::engine();
    apply(
        &mut manual,
        CoreCommand::AddInput {
            id: Some(id(1)),
            title: "Manual".to_owned(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus: false,
        },
    );
    assert_eq!(program_preview(&manual, MixId::Main), (None, None));
    let second = add_color(&mut manual, 2, "Second");
    assert_eq!(program_preview(&manual, MixId::Main), (None, Some(second)));
}

#[test]
fn set_preview_updates_tally_and_is_blocked_by_transitions() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    add_color(&mut engine, 2, "B");
    let c = add_color(&mut engine, 3, "C");
    let outcome = apply(
        &mut engine,
        CoreCommand::SetPreview {
            mix: MixId::Main,
            input: c,
        },
    );
    assert_eq!(program_preview(&engine, MixId::Main), (Some(a), Some(c)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TallyChanged {
            mix: MixId::Main,
            program: Some(a),
            preview: Some(c),
            tally_string: "102".to_owned(),
        }
    ));
    assert_rejected(
        &mut engine,
        CoreCommand::SetPreview {
            mix: MixId::Main,
            input: id(9),
        },
        &CoreError::InputNotFound(id(9)),
    );
    apply(&mut engine, start(MixId::Main, TransitionKind::Fade, 1000));
    assert_rejected(
        &mut engine,
        CoreCommand::SetPreview {
            mix: MixId::Main,
            input: a,
        },
        &CoreError::TransitionInProgress { mix: MixId::Main },
    );
}

#[test]
fn cut_swaps_program_and_preview_or_reports_empty_preview() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    assert_rejected(
        &mut engine,
        CoreCommand::Cut { mix: MixId::Main },
        &CoreError::EmptyPreview { mix: MixId::Main },
    );
    assert_rejected(
        &mut engine,
        CoreCommand::Cut { mix: MixId::Mix2 },
        &CoreError::EmptyPreview { mix: MixId::Mix2 },
    );
    let b = add_color(&mut engine, 2, "B");
    let outcome = apply(&mut engine, CoreCommand::Cut { mix: MixId::Main });
    assert_eq!(program_preview(&engine, MixId::Main), (Some(b), Some(a)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MixId::Main,
            kind: TransitionKind::Cut,
            new_program: Some(b)
        }
    ));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TallyChanged {
            mix: MixId::Main,
            program: Some(b),
            preview: Some(a),
            tally_string: "21".to_owned(),
        }
    ));
    assert_eq!(engine.state().tally_string(), "21");
}

fn playhead(engine: &StudioEngine, input: InputId) -> (InputState, u64) {
    let playback = &engine.state().input_by_id(input).expect("input").playback;
    (playback.state, playback.position_ms)
}

fn auto_playback(input: InputId, auto_play: bool, auto_restart: bool) -> CoreCommand {
    CoreCommand::SetInputAutoPlayback {
        id: input,
        auto_play,
        auto_restart,
        auto_pause_out: true,
    }
}

fn report(input: InputId, state: InputState, position_ms: u64) -> CoreCommand {
    CoreCommand::ReportInputPlayback {
        id: input,
        state,
        position_ms,
        duration_ms: 10_000,
    }
}

#[test]
fn cut_with_program_equal_to_preview_still_runs_hooks() {
    let mut engine = engine();
    let clip = add_video(&mut engine, 1, "Clip");
    add_color(&mut engine, 2, "B");
    apply(
        &mut engine,
        CoreCommand::SetPreview {
            mix: MixId::Main,
            input: clip,
        },
    );
    assert_eq!(
        program_preview(&engine, MixId::Main),
        (Some(clip), Some(clip))
    );

    apply(&mut engine, auto_playback(clip, true, true));
    apply(&mut engine, report(clip, InputState::Running, 4000));
    let revision = engine.revision();
    let outcome = apply(&mut engine, CoreCommand::Cut { mix: MixId::Main });
    assert_eq!(outcome.revision, revision + 1);
    assert_eq!(
        playhead(&engine, clip),
        (InputState::Running, 0),
        "auto-restart while running"
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputPlaybackStateChanged {
            id: clip,
            state: InputState::Running,
            position_ms: 0
        }
    ));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MixId::Main,
            kind: TransitionKind::Cut,
            new_program: Some(clip)
        }
    ));
    assert_eq!(
        program_preview(&engine, MixId::Main),
        (Some(clip), Some(clip))
    );

    apply(&mut engine, auto_playback(clip, true, false));
    apply(&mut engine, report(clip, InputState::Paused, 2000));
    apply(&mut engine, CoreCommand::Cut { mix: MixId::Main });
    assert_eq!(
        playhead(&engine, clip),
        (InputState::Running, 2000),
        "auto-play without restart"
    );

    apply(&mut engine, auto_playback(clip, false, false));
    apply(&mut engine, report(clip, InputState::Paused, 3000));
    let outcome = apply(&mut engine, CoreCommand::Cut { mix: MixId::Main });
    assert_eq!(playhead(&engine, clip), (InputState::Paused, 3000));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MixId::Main,
            kind: TransitionKind::Cut,
            new_program: Some(clip)
        }
    ));
}

#[test]
fn cut_away_pauses_media_only_when_no_longer_visible() {
    let mut engine = engine();
    let clip = add_video(&mut engine, 1, "Clip");
    let other = add_color(&mut engine, 2, "Other");
    apply(&mut engine, report(clip, InputState::Running, 100));
    apply(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix2,
            input: clip,
        },
    );
    apply(&mut engine, CoreCommand::Cut { mix: MixId::Main });
    assert_eq!(
        program_preview(&engine, MixId::Main),
        (Some(other), Some(clip))
    );
    assert_eq!(
        playhead(&engine, clip).0,
        InputState::Running,
        "still on air on Mix 2"
    );

    apply(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix2,
            input: other,
        },
    );
    assert_eq!(
        playhead(&engine, clip).0,
        InputState::Paused,
        "auto-pause once nowhere visible"
    );
}

#[test]
fn cut_direct_sets_program_only_and_cancels_transitions() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    let b = add_color(&mut engine, 2, "B");
    let c = add_color(&mut engine, 3, "C");
    let outcome = apply(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: c,
        },
    );
    assert_eq!(program_preview(&engine, MixId::Main), (Some(c), Some(b)));
    assert!(outcome.events.iter().any(|e| matches!(
        e.kind,
        StudioEventKind::TallyChanged {
            mix: MixId::Main,
            ..
        }
    )));

    apply(&mut engine, start(MixId::Main, TransitionKind::Fade, 1000));
    tick_ms(&mut engine, 300);
    let outcome = apply(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: a,
        },
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCancelled { mix: MixId::Main }
    ));
    assert!(engine.state().mix(MixId::Main).active_transition.is_none());
    assert_eq!(program_preview(&engine, MixId::Main), (Some(a), Some(b)));
    assert_rejected(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Main,
            input: id(9),
        },
        &CoreError::InputNotFound(id(9)),
    );
}

fn has_crossfade(outcome: &CommandOutcome) -> bool {
    outcome
        .audio_deltas
        .iter()
        .any(|delta| matches!(delta, AudioControlDelta::TransitionAudioCrossfade { .. }))
}

#[test]
fn aux_mixes_operate_independently_from_main() {
    let mut engine = engine();
    let a = add_video(&mut engine, 1, "A");
    let b = add_video(&mut engine, 2, "B");
    let c = add_color(&mut engine, 3, "C");
    let d = add_color(&mut engine, 4, "D");
    let main_before = engine.state().mix(MixId::Main).clone();
    for mix in [MixId::Mix2, MixId::Mix3, MixId::Mix4] {
        apply(&mut engine, CoreCommand::SetPreview { mix, input: c });
        apply(&mut engine, CoreCommand::CutDirect { mix, input: d });
        let outcome = apply(&mut engine, CoreCommand::Cut { mix });
        assert_eq!(program_preview(&engine, mix), (Some(c), Some(d)));
        assert!(
            outcome.events.iter().any(
                |event| matches!(event.kind, StudioEventKind::TallyChanged { mix: bus, .. } if bus == mix)
            )
        );
        assert!(!outcome.events.iter().any(|event| matches!(
            event.kind,
            StudioEventKind::TallyChanged {
                mix: MixId::Main,
                ..
            }
        )));

        let outcome = apply(&mut engine, start(mix, TransitionKind::Wipe, 200));
        assert!(
            !has_crossfade(&outcome),
            "audio crossfades follow Main only"
        );
        let outcome = tick_ms(&mut engine, 200);
        assert!(!has_crossfade(&outcome));
        assert_eq!(program_preview(&engine, mix), (Some(d), Some(c)));
        assert_eq!(engine.state().mix(MixId::Main), &main_before);
        assert_eq!(
            engine.state().tally_string(),
            "1200",
            "tally reflects Main only"
        );
    }
    let effective: Vec<bool> = [a, b]
        .iter()
        .map(|input| {
            engine
                .state()
                .input_by_id(*input)
                .expect("in")
                .audio
                .effective_on_air
        })
        .collect();
    assert_eq!(effective, vec![true, false]);
}

#[test]
fn mix_inputs_cannot_feed_back_main() {
    let mut engine = engine();
    assert_rejected(
        &mut engine,
        add_cmd(
            id(1),
            "Feedback",
            InputSourceConfig::Mix { mix: MixId::Main },
        ),
        &CoreError::FeedbackMixProhibited,
    );
    for (n, mix) in [(2, MixId::Mix2), (3, MixId::Mix3), (4, MixId::Mix4)] {
        let input = add(&mut engine, id(n), "Aux", InputSourceConfig::Mix { mix });
        let record = engine.state().input_by_id(input).expect("mix input");
        assert_eq!(record.kind(), InputKind::Mix);
        assert_eq!(record.playback.state, InputState::Running);
    }
}

#[test]
fn fade_to_black_fades_in_and_out_over_ticks() {
    let mut engine = engine();
    add_color(&mut engine, 1, "A");
    let outcome = apply(&mut engine, CoreCommand::ToggleFadeToBlack);
    assert_eq!(ftb(&engine), (true, 0.0, true));
    assert!(has_event(
        &outcome,
        &StudioEventKind::FadeToBlackChanged {
            active: true,
            progress: 0.0,
            transitioning: true
        }
    ));

    let outcome = tick_ms(&mut engine, 250);
    assert_close(ftb(&engine).1, 0.5);
    assert_eq!(ftb_gains(&outcome).len(), 1);
    assert_close(ftb_gains(&outcome)[0], 0.5);
    let outcome = tick_ms(&mut engine, 250);
    assert_eq!(ftb(&engine), (true, 1.0, false));
    assert!(has_event(
        &outcome,
        &StudioEventKind::FadeToBlackChanged {
            active: true,
            progress: 1.0,
            transitioning: false
        }
    ));
    assert!(
        tick_ms(&mut engine, 100).audio_deltas.is_empty(),
        "settled FTB stays quiet"
    );

    apply(&mut engine, CoreCommand::ToggleFadeToBlack);
    assert_eq!(ftb(&engine), (false, 1.0, true));
    tick_ms(&mut engine, 500);
    assert_eq!(ftb(&engine), (false, 0.0, false));
}

#[test]
fn fade_to_black_reverses_instantly_mid_fade() {
    let mut engine = engine();
    apply(&mut engine, CoreCommand::ToggleFadeToBlack);
    tick_ms(&mut engine, 200);
    assert_close(ftb(&engine).1, 0.4);
    let outcome = apply(&mut engine, CoreCommand::ToggleFadeToBlack);
    let (active, progress, transitioning) = ftb(&engine);
    assert!(!active && transitioning);
    assert_close(progress, 0.4);
    assert!(
        ftb_gains(&outcome).is_empty(),
        "reversal does not jump the gain"
    );
    tick_ms(&mut engine, 100);
    assert_close(ftb(&engine).1, 0.2);
    let outcome = tick_ms(&mut engine, 100);
    assert_eq!(ftb(&engine), (false, 0.0, false));
    assert_eq!(ftb_gains(&outcome), vec![1.0]);
}

#[test]
fn fade_to_black_zero_duration_snaps() {
    let mut engine = engine();
    let outcome = apply(
        &mut engine,
        CoreCommand::SetFadeToBlack {
            active: true,
            duration_ms: Some(0),
        },
    );
    assert_eq!(ftb(&engine), (true, 1.0, false));
    assert_eq!(ftb_gains(&outcome), vec![0.0]);
    assert_eq!(engine.state().mix(MixId::Main).fade_to_black.duration_ms, 0);
    let outcome = apply(
        &mut engine,
        CoreCommand::SetFadeToBlack {
            active: false,
            duration_ms: None,
        },
    );
    assert_eq!(ftb(&engine), (false, 0.0, false));
    assert_eq!(ftb_gains(&outcome), vec![1.0]);
    let err = common::reject(
        &mut engine,
        CoreCommand::SetFadeToBlack {
            active: true,
            duration_ms: Some(30_001),
        },
    );
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "duration_ms",
            ..
        }
    ));
}

#[test]
fn fade_to_black_preserves_master_mute() {
    let mut engine = engine();
    for muted in [true, false] {
        apply(
            &mut engine,
            CoreCommand::SetBusMute {
                bus: AudioBusId::Master,
                muted,
            },
        );
        let mut gains = Vec::new();
        apply(&mut engine, CoreCommand::ToggleFadeToBlack);
        for _ in 0..5 {
            gains.extend(ftb_gains(&tick_ms(&mut engine, 100)));
            assert_eq!(engine.state().audio.bus(AudioBusId::Master).muted, muted);
        }
        apply(&mut engine, CoreCommand::ToggleFadeToBlack);
        for _ in 0..5 {
            gains.extend(ftb_gains(&tick_ms(&mut engine, 100)));
            assert_eq!(engine.state().audio.bus(AudioBusId::Master).muted, muted);
        }
        let expected = [0.8, 0.6, 0.4, 0.2, 0.0, 0.2, 0.4, 0.6, 0.8, 1.0];
        assert_eq!(gains.len(), expected.len());
        for (gain, expected) in gains.into_iter().zip(expected) {
            assert_close(gain, expected);
        }
    }
}

#[test]
fn fade_to_black_is_rejected_on_aux_mixes() {
    let mut engine = engine();
    let before = engine.snapshot();
    for mix in [MixId::Mix2, MixId::Mix3, MixId::Mix4] {
        assert_eq!(
            engine.toggle_fade_to_black(mix),
            Err(CoreError::UnsupportedOnAuxMix { mix })
        );
        assert_eq!(
            engine.set_fade_to_black(mix, true, Some(100)),
            Err(CoreError::UnsupportedOnAuxMix { mix })
        );
    }
    assert_eq!(engine.snapshot(), before);
    engine
        .set_fade_to_black(MixId::Main, true, Some(0))
        .expect("Main supports FTB");
    assert_eq!(ftb(&engine), (true, 1.0, false));
    engine
        .toggle_fade_to_black(MixId::Main)
        .expect("Main supports FTB");
    assert!(!ftb(&engine).0);
}

#[test]
fn tally_precedence_across_transitions_and_overlays() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    let b = add_color(&mut engine, 2, "B");
    let c = add_color(&mut engine, 3, "C");
    let d = add_color(&mut engine, 4, "D");
    assert_eq!(engine.state().tally_string(), "1200");
    apply(&mut engine, start(MixId::Main, TransitionKind::Fade, 1000));
    assert_eq!(
        engine.state().tally_string(),
        "1100",
        "from and to are both on air"
    );
    assert_eq!(engine.state().tally_for_input(b), TallyState::Program);
    tick_ms(&mut engine, 1000);
    assert_eq!(engine.state().tally_string(), "2100");

    apply(
        &mut engine,
        CoreCommand::OverlayPreview {
            channel: OverlayChannel::Channel1,
            input: c,
        },
    );
    apply(
        &mut engine,
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel2,
            input: d,
        },
    );
    apply(
        &mut engine,
        CoreCommand::OverlayPreview {
            channel: OverlayChannel::Channel3,
            input: b,
        },
    );
    apply(
        &mut engine,
        CoreCommand::OverlayPreview {
            channel: OverlayChannel::Channel4,
            input: a,
        },
    );
    let state = engine.state();
    assert_eq!(state.tally_string(), "2121", "Program beats Preview");
    assert_eq!(state.tally_for_input(c), TallyState::Preview);
    assert_eq!(state.overlay_mask_for_input(c), OverlayMask::OVERLAY_1);
    assert_eq!(state.overlay_mask_for_input(d), OverlayMask::OVERLAY_2);
    assert_eq!(state.overlay_mask_for_input(b), OverlayMask::OVERLAY_3);
    assert_eq!(state.overlay_mask_for_input(a), OverlayMask::OVERLAY_4);

    tick_ms(&mut engine, 500);
    assert_eq!(
        engine.state().tally_for_input(d),
        TallyState::Program,
        "OnAir"
    );
    apply(
        &mut engine,
        CoreCommand::OverlayOut {
            channel: OverlayChannel::Channel2,
        },
    );
    assert_eq!(
        engine.state().tally_for_input(d),
        TallyState::Program,
        "TransitionOut"
    );
    tick_ms(&mut engine, 500);
    assert_eq!(engine.state().tally_for_input(d), TallyState::Off);
    assert_eq!(
        engine.state().overlay_mask_for_input(d),
        OverlayMask::empty()
    );
    apply(
        &mut engine,
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel1,
            input: c,
        },
    );
    assert_eq!(
        engine.state().tally_string(),
        "2110",
        "Previewing -> TransitionIn promotes C"
    );
}

#[test]
fn tally_follows_visible_program_layers_when_enabled() {
    let mut engine = engine();
    let program = add_color(&mut engine, 1, "Program");
    let preview = add_color(&mut engine, 2, "Preview");
    let child = add_color(&mut engine, 3, "Child");
    let grandchild = add_color(&mut engine, 4, "Grandchild");
    let preview_child = add_color(&mut engine, 5, "Preview child");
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
    apply(&mut engine, layer(program, child));
    apply(&mut engine, layer(child, grandchild));
    apply(&mut engine, layer(preview, preview_child));
    assert_eq!(
        engine.state().tally_string(),
        "12110",
        "1- and 2-hop program layers; preview layers stay off"
    );

    apply(&mut engine, visibility(program, false));
    assert_eq!(engine.state().tally_string(), "12000");
    apply(&mut engine, visibility(program, true));
    apply(&mut engine, visibility(child, false));
    assert_eq!(engine.state().tally_string(), "12100");

    let settings = ProductionSettings {
        tally_includes_layers: false,
        ..ProductionSettings::default()
    };
    apply(&mut engine, CoreCommand::SetProductionSettings(settings));
    assert_eq!(engine.state().tally_string(), "12000");
    assert_eq!(engine.state().tally_for_input(child), TallyState::Off);
    assert_eq!(
        engine.state().tally_for_input(preview_child),
        TallyState::Off
    );
}

#[test]
fn fade_to_black_zero_duration_mid_fade_snaps_immediately() {
    for target in [true, false] {
        let mut engine = engine();
        apply(&mut engine, CoreCommand::ToggleFadeToBlack);
        if !target {
            tick_ms(&mut engine, 500);
            apply(&mut engine, CoreCommand::ToggleFadeToBlack);
        }
        tick_ms(&mut engine, 200);
        assert!(ftb(&engine).2, "fade in progress");

        let outcome = apply(
            &mut engine,
            CoreCommand::SetFadeToBlack {
                active: target,
                duration_ms: Some(0),
            },
        );
        let progress = if target { 1.0 } else { 0.0 };
        assert_eq!(ftb(&engine), (target, progress, false));
        assert!(has_event(
            &outcome,
            &StudioEventKind::FadeToBlackChanged {
                active: target,
                progress,
                transitioning: false
            }
        ));
        assert_eq!(ftb_gains(&outcome), vec![1.0 - progress]);
        assert!(
            tick_ms(&mut engine, 100).audio_deltas.is_empty(),
            "nothing left for the next tick"
        );
    }
}

#[test]
fn fade_to_black_microsecond_ticks_advance_in_both_directions() {
    let mut engine = engine();
    apply(
        &mut engine,
        CoreCommand::SetFadeToBlack {
            active: true,
            duration_ms: Some(30_000),
        },
    );
    let mut previous = ftb(&engine).1;
    for _ in 0..100 {
        tick_us(&mut engine, 1);
        let (_, progress, transitioning) = ftb(&engine);
        assert!(transitioning);
        assert!(
            progress > previous,
            "1 µs forward tick must not snap to 0.0"
        );
        previous = progress;
    }

    tick_ms(&mut engine, 30_000);
    assert_eq!(ftb(&engine), (true, 1.0, false));
    apply(&mut engine, CoreCommand::ToggleFadeToBlack);
    for _ in 0..100 {
        let outcome = tick_us(&mut engine, 1);
        assert_eq!(ftb_gains(&outcome).len(), 1);
    }
    let (active, progress, transitioning) = ftb(&engine);
    assert!(!active && transitioning);
    assert!(
        progress < 1.0,
        "1 µs reverse ticks must not stick at 1.0 (got {progress})"
    );
}
