//! Transition engine: all 19 kinds, quick slots, deterministic ticks, T-Bar,
//! reversal, takeover, stingers, and `QuickPlay`.

mod common;

use std::time::Duration;

use common::{
    add_color, add_video, apply, assert_close, assert_noop, assert_rejected, engine, has_event, id,
    reject, tick_ms, tick_us,
};
use openmix_core::{
    ActiveTransition, AudioControlDelta, CommandOutcome, CoreCommand, CoreError,
    DEFAULT_TRANSITION_DURATION_MS, InputId, InputState, MixId, StingerConfig, StingerSlot,
    StudioEngine, StudioEventKind, TBarState, TransitionDirection, TransitionDriver,
    TransitionKind, TransitionSlotConfig, TransitionSlotIndex,
};

const MAIN: MixId = MixId::Main;

fn start(kind: TransitionKind, duration_ms: Option<u32>) -> CoreCommand {
    CoreCommand::StartTransition {
        mix: MAIN,
        kind,
        duration_ms,
        target_input: None,
    }
}

fn tbar(position: f32) -> CoreCommand {
    CoreCommand::SetTBar {
        mix: MAIN,
        position,
    }
}

fn active(engine: &StudioEngine) -> ActiveTransition {
    engine
        .state()
        .mix(MAIN)
        .active_transition
        .clone()
        .expect("transition is active")
}

fn is_idle(engine: &StudioEngine) -> bool {
    engine.state().mix(MAIN).active_transition.is_none()
}

fn program_preview(engine: &StudioEngine) -> (Option<InputId>, Option<InputId>) {
    let bus = engine.state().mix(MAIN);
    (bus.program, bus.preview)
}

fn two_inputs(engine: &mut StudioEngine) -> (InputId, InputId) {
    (add_color(engine, 1, "A"), add_color(engine, 2, "B"))
}

fn stinger(slot: StingerSlot, input: InputId, duration_ms: u32, cut_point: f32) -> CoreCommand {
    CoreCommand::ConfigureStinger {
        config: StingerConfig {
            slot,
            input_id: Some(input),
            duration_ms,
            cut_point,
        },
    }
}

fn stinger_kinds() -> Vec<(TransitionKind, StingerSlot)> {
    TransitionKind::ALL
        .into_iter()
        .filter_map(|kind| kind.stinger_slot().map(|slot| (kind, slot)))
        .collect()
}

fn cut_point_events(outcome: &CommandOutcome) -> usize {
    outcome
        .events
        .iter()
        .filter(|event| matches!(event.kind, StudioEventKind::StingerCutPointReached { .. }))
        .count()
}

fn crossfades(outcome: &CommandOutcome) -> Vec<f32> {
    outcome
        .audio_deltas
        .iter()
        .filter_map(|delta| match delta {
            AudioControlDelta::TransitionAudioCrossfade { progress, .. } => Some(*progress),
            _ => None,
        })
        .collect()
}

fn run_kind(kind: TransitionKind) {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    let duration_ms = match kind.stinger_slot() {
        Some(slot) => {
            let graphic = add_color(&mut engine, 10, "Stinger");
            apply(&mut engine, stinger(slot, graphic, 800, 0.5));
            800
        }
        None if kind == TransitionKind::Cut => 0,
        None => DEFAULT_TRANSITION_DURATION_MS,
    };
    let outcome = apply(&mut engine, start(kind, None));
    let completed = StudioEventKind::TransitionCompleted {
        mix: MAIN,
        kind,
        new_program: Some(b),
    };
    if duration_ms == 0 {
        assert!(is_idle(&engine));
        assert!(has_event(&outcome, &completed));
        assert_eq!(program_preview(&engine), (Some(b), Some(a)));
        return;
    }
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionStarted {
            mix: MAIN,
            kind,
            from: Some(a),
            to: Some(b),
            duration_ms
        }
    ));
    let transition = active(&engine);
    assert_eq!(
        (transition.kind, transition.duration_ms),
        (kind, duration_ms)
    );
    assert_eq!(
        (transition.direction, transition.driver),
        (TransitionDirection::Forward, TransitionDriver::Auto)
    );
    let mut ticks = 0;
    let mut saw_completion = false;
    while !is_idle(&engine) {
        saw_completion |= has_event(&tick_ms(&mut engine, 100), &completed);
        ticks += 1;
        assert!(ticks <= 20, "{kind:?} never completed");
    }
    assert!(saw_completion);
    assert_eq!(
        ticks,
        duration_ms / 100,
        "{kind:?} completes exactly on its last tick"
    );
    assert_eq!(program_preview(&engine), (Some(b), Some(a)));
}

#[test]
fn every_transition_kind_completes_with_its_resolved_duration() {
    assert_eq!(TransitionKind::ALL.len(), 19);
    for kind in TransitionKind::ALL {
        run_kind(kind);
    }
}

#[test]
fn stingers_require_a_configured_existing_input() {
    let mut engine = engine();
    two_inputs(&mut engine);
    let graphic = add_color(&mut engine, 10, "Stinger");
    for (kind, slot) in stinger_kinds() {
        assert_rejected(
            &mut engine,
            start(kind, None),
            &CoreError::StingerNotConfigured { slot },
        );
        apply(&mut engine, stinger(slot, graphic, 1000, 0.5));
    }
    apply(&mut engine, CoreCommand::RemoveInput { id: graphic });
    for (kind, slot) in stinger_kinds() {
        assert_eq!(engine.state().transitions.stinger(slot).input_id, None);
        assert_rejected(
            &mut engine,
            start(kind, Some(400)),
            &CoreError::StingerNotConfigured { slot },
        );
        assert_rejected(
            &mut engine,
            stinger(slot, id(99), 1000, 0.5),
            &CoreError::InputNotFound(id(99)),
        );
    }
    let a = engine.state().inputs[0].id;
    let err = reject(&mut engine, stinger(StingerSlot::Stinger1, a, 1000, 1.5));
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "cut_point",
            ..
        }
    ));
    let err = reject(&mut engine, stinger(StingerSlot::Stinger1, a, 0, 0.5));
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "duration_ms",
            ..
        }
    ));
}

#[test]
fn cut_and_zero_duration_transitions_complete_synchronously() {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    let outcome = apply(&mut engine, start(TransitionKind::Cut, Some(2000)));
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(b), Some(a)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MAIN,
            kind: TransitionKind::Cut,
            new_program: Some(b)
        }
    ));
    assert!(
        outcome
            .events
            .iter()
            .any(|e| matches!(e.kind, StudioEventKind::TallyChanged { mix: MAIN, .. }))
    );
    assert!(
        outcome
            .events
            .iter()
            .all(|e| !matches!(e.kind, StudioEventKind::TransitionStarted { .. }))
    );

    let outcome = apply(&mut engine, start(TransitionKind::Merge, Some(0)));
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(a), Some(b)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MAIN,
            kind: TransitionKind::Merge,
            new_program: Some(a)
        }
    ));
    assert_close(engine.state().mix(MAIN).tbar.position, 0.0);

    let config = TransitionSlotConfig {
        slot: TransitionSlotIndex::Slot2,
        effect: TransitionKind::Zoom,
        duration_ms: 0,
    };
    apply(&mut engine, CoreCommand::ConfigureTransitionSlot { config });
    apply(
        &mut engine,
        CoreCommand::TriggerTransitionSlot {
            mix: MAIN,
            transition_slot: TransitionSlotIndex::Slot2,
            target_input: None,
        },
    );
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(b), Some(a)));
}

#[test]
fn start_transition_resolves_default_durations_and_targets() {
    let mut engine = engine();
    let (a, _) = two_inputs(&mut engine);
    let c = add_color(&mut engine, 3, "C");
    let outcome = apply(
        &mut engine,
        CoreCommand::StartTransition {
            mix: MAIN,
            kind: TransitionKind::Fade,
            duration_ms: None,
            target_input: Some(c),
        },
    );
    assert_eq!(
        engine.state().mix(MAIN).preview,
        Some(c),
        "target staged into Preview"
    );
    assert_eq!(
        (active(&engine).to, active(&engine).duration_ms),
        (Some(c), 500)
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionStarted {
            mix: MAIN,
            kind: TransitionKind::Fade,
            from: Some(a),
            to: Some(c),
            duration_ms: 500
        }
    ));
    apply(&mut engine, CoreCommand::Cut { mix: MAIN });

    let graphic = add_color(&mut engine, 10, "Stinger");
    apply(
        &mut engine,
        stinger(StingerSlot::Stinger3, graphic, 1200, 0.5),
    );
    apply(&mut engine, start(TransitionKind::Stinger3, None));
    assert_eq!(active(&engine).duration_ms, 1200);
    apply(&mut engine, CoreCommand::Cut { mix: MAIN });
    apply(&mut engine, start(TransitionKind::Stinger3, Some(300)));
    assert_eq!(
        active(&engine).duration_ms,
        300,
        "explicit duration overrides the stinger"
    );
    apply(&mut engine, CoreCommand::Cut { mix: MAIN });

    let err = reject(&mut engine, start(TransitionKind::Fade, Some(30_001)));
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "duration_ms",
            ..
        }
    ));
    assert_rejected(
        &mut engine,
        CoreCommand::StartTransition {
            mix: MAIN,
            kind: TransitionKind::Fade,
            duration_ms: None,
            target_input: Some(id(99)),
        },
        &CoreError::InputNotFound(id(99)),
    );
    assert_rejected(
        &mut engine,
        CoreCommand::StartTransition {
            mix: MixId::Mix4,
            kind: TransitionKind::Fade,
            duration_ms: None,
            target_input: None,
        },
        &CoreError::EmptyPreview { mix: MixId::Mix4 },
    );
}

#[test]
fn quick_transition_slots_configure_and_trigger() {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    let c = add_color(&mut engine, 3, "C");
    let defaults: Vec<(TransitionKind, u32)> = engine
        .state()
        .transitions
        .slots
        .iter()
        .map(|slot| (slot.effect, slot.duration_ms))
        .collect();
    assert_eq!(
        defaults,
        vec![
            (TransitionKind::Fade, 500),
            (TransitionKind::Merge, 1000),
            (TransitionKind::Wipe, 500),
            (TransitionKind::CubeZoom, 1000),
        ]
    );
    let zoom = TransitionSlotConfig {
        slot: TransitionSlotIndex::Slot3,
        effect: TransitionKind::Zoom,
        duration_ms: 750,
    };
    apply(&mut engine, CoreCommand::MarkPresetSaved);
    apply(
        &mut engine,
        CoreCommand::ConfigureTransitionSlot { config: zoom },
    );
    assert_eq!(
        engine.state().transitions.slot(TransitionSlotIndex::Slot3),
        &zoom
    );
    assert!(engine.state().preset_dirty);
    assert_noop(
        &mut engine,
        CoreCommand::ConfigureTransitionSlot { config: zoom },
    );

    for (index, slot) in TransitionSlotIndex::ALL.into_iter().enumerate() {
        assert_eq!(
            (slot.index(), usize::from(slot.number())),
            (index, index + 1)
        );
        let config = *engine.state().transitions.slot(slot);
        apply(
            &mut engine,
            CoreCommand::TriggerTransitionSlot {
                mix: MAIN,
                transition_slot: slot,
                target_input: None,
            },
        );
        assert_eq!(
            (active(&engine).kind, active(&engine).duration_ms),
            (config.effect, config.duration_ms)
        );
        apply(&mut engine, CoreCommand::Cut { mix: MAIN });
    }
    apply(
        &mut engine,
        CoreCommand::TriggerTransitionSlot {
            mix: MAIN,
            transition_slot: TransitionSlotIndex::Slot1,
            target_input: Some(c),
        },
    );
    assert_eq!(active(&engine).to, Some(c));
    assert!(
        matches!(program_preview(&engine), (Some(program), Some(preview)) if preview == c && (program == a || program == b))
    );

    let invalid = TransitionSlotConfig {
        duration_ms: 40_000,
        ..zoom
    };
    let err = reject(
        &mut engine,
        CoreCommand::ConfigureTransitionSlot { config: invalid },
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
fn sixty_fps_ticks_complete_exactly_and_zero_dt_is_a_noop() {
    let mut engine = engine();
    let (_, b) = two_inputs(&mut engine);
    apply(&mut engine, start(TransitionKind::Fade, Some(500)));
    let pattern = [16_667, 16_667, 16_666];
    for frame in 0..29 {
        tick_us(&mut engine, pattern[frame % 3]);
        assert!(!is_idle(&engine), "completed early at frame {frame}");
    }
    assert_close(active(&engine).progress, 0.966_668);
    let outcome = tick_us(&mut engine, 16_666);
    assert!(is_idle(&engine), "30 frames at 60 fps == 500 ms");
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MAIN,
            kind: TransitionKind::Fade,
            new_program: Some(b)
        }
    ));
    assert_eq!(engine.state().clock_us, 500_000);

    let before = engine.snapshot();
    let outcome = engine.tick(Duration::ZERO);
    assert!(outcome.is_noop());
    assert_eq!(outcome.revision, before.revision);
    assert_eq!(engine.snapshot(), before);
    assert_noop(&mut engine, CoreCommand::Tick { dt_us: 0 });

    apply(&mut engine, start(TransitionKind::Slide, Some(500)));
    let outcome = tick_ms(&mut engine, 10_000);
    assert!(is_idle(&engine));
    let completions = outcome
        .events
        .iter()
        .filter(|e| matches!(e.kind, StudioEventKind::TransitionCompleted { .. }))
        .count();
    assert_eq!(completions, 1, "oversized dt clamps and completes once");
    assert_eq!(crossfades(&outcome), vec![1.0]);
}

#[test]
fn tbar_raw_to_logical_inverts_across_consecutive_pulls() {
    let upright = TBarState {
        position: 0.0,
        inverted: false,
    };
    let flipped = TBarState {
        position: 0.0,
        inverted: true,
    };
    assert_close(upright.raw_to_logical(0.3), 0.3);
    assert_close(flipped.raw_to_logical(0.3), 0.7);
    assert_close(upright.raw_to_logical(-0.5), 0.0);
    assert_close(upright.raw_to_logical(1.5), 1.0);
    assert_close(flipped.raw_to_logical(1.5), 0.0);

    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    // Converts a physical lever reading exactly like a UI / hardware controller would.
    let pull = |engine: &mut StudioEngine, raw: f32| {
        let position = engine.state().mix(MAIN).tbar.raw_to_logical(raw);
        tbar(position)
    };
    // First pull: physical 0.0 -> 1.0.
    let cmd = pull(&mut engine, 0.5);
    apply(&mut engine, cmd);
    let cmd = pull(&mut engine, 1.0);
    apply(&mut engine, cmd);
    assert_eq!(program_preview(&engine), (Some(b), Some(a)));
    assert!(engine.state().mix(MAIN).tbar.inverted);
    // Second pull: physical 1.0 -> 0.0 starts cleanly at logical 0.0.
    let cmd = pull(&mut engine, 1.0);
    assert_eq!(cmd, tbar(0.0));
    assert_noop(&mut engine, cmd);
    let cmd = pull(&mut engine, 0.6);
    apply(&mut engine, cmd);
    assert_close(active(&engine).progress, 0.4);
    assert_eq!(
        program_preview(&engine),
        (Some(b), Some(a)),
        "no snap to the far end"
    );
    let cmd = pull(&mut engine, 0.0);
    apply(&mut engine, cmd);
    assert_eq!(program_preview(&engine), (Some(a), Some(b)));
    assert!(!engine.state().mix(MAIN).tbar.inverted);
}

#[test]
fn tbar_partial_drag_cancels_at_zero_without_swapping() {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    let outcome = apply(&mut engine, tbar(0.3));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionStarted {
            mix: MAIN,
            kind: TransitionKind::Fade,
            from: Some(a),
            to: Some(b),
            duration_ms: 500
        }
    ));
    let transition = active(&engine);
    assert_eq!(transition.driver, TransitionDriver::ManualTBar);
    assert_close(transition.progress, 0.3);
    assert_close(engine.state().mix(MAIN).tbar.position, 0.3);
    tick_ms(&mut engine, 1000);
    assert_close(active(&engine).progress, 0.3);

    let outcome = apply(&mut engine, tbar(0.6));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionProgress {
            mix: MAIN,
            progress: 0.6
        }
    ));
    let outcome = apply(&mut engine, tbar(0.0));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCancelled { mix: MAIN }
    ));
    assert_eq!(crossfades(&outcome), vec![0.0]);
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(a), Some(b)));
    assert_eq!(
        engine.state().mix(MAIN).tbar,
        TBarState::default(),
        "inverted unchanged on cancel"
    );

    assert_rejected(
        &mut engine,
        tbar(f32::NAN),
        &CoreError::NonFiniteFloat { field: "position" },
    );
    let err = reject(&mut engine, tbar(1.5));
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "position",
            ..
        }
    ));
    apply(
        &mut engine,
        CoreCommand::SetTBarEffect {
            kind: TransitionKind::Wipe,
        },
    );
    apply(&mut engine, tbar(0.2));
    assert_eq!(active(&engine).kind, TransitionKind::Wipe);

    let mut lonely = common::engine();
    add_color(&mut lonely, 1, "Only");
    assert_rejected(
        &mut lonely,
        tbar(0.5),
        &CoreError::EmptyPreview { mix: MAIN },
    );
}

#[test]
fn tbar_drag_to_one_completes_and_flips_inversion() {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    apply(&mut engine, tbar(0.5));
    let outcome = apply(&mut engine, tbar(1.0));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MAIN,
            kind: TransitionKind::Fade,
            new_program: Some(b)
        }
    ));
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(b), Some(a)));
    assert_eq!(
        engine.state().mix(MAIN).tbar,
        TBarState {
            position: 0.0,
            inverted: true
        }
    );

    let outcome = apply(&mut engine, tbar(1.0));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MAIN,
            kind: TransitionKind::Cut,
            new_program: Some(a)
        }
    ));
    assert_eq!(
        engine.state().mix(MAIN).tbar,
        TBarState {
            position: 0.0,
            inverted: false
        }
    );
}

#[test]
fn reverse_and_cancel_transitions() {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    assert_rejected(
        &mut engine,
        CoreCommand::ReverseTransition { mix: MAIN },
        &CoreError::NoActiveTransition { mix: MAIN },
    );
    assert_rejected(
        &mut engine,
        CoreCommand::CancelTransition { mix: MAIN },
        &CoreError::NoActiveTransition { mix: MAIN },
    );

    apply(&mut engine, start(TransitionKind::Fade, Some(1000)));
    tick_ms(&mut engine, 400);
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    assert_eq!(
        (active(&engine).direction, active(&engine).driver),
        (TransitionDirection::Reverse, TransitionDriver::Auto)
    );
    tick_ms(&mut engine, 300);
    assert_close(active(&engine).progress, 0.1);
    let outcome = tick_ms(&mut engine, 200);
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCancelled { mix: MAIN }
    ));
    assert_eq!(crossfades(&outcome), vec![0.0]);
    assert_eq!(
        program_preview(&engine),
        (Some(a), Some(b)),
        "reversal never swaps"
    );

    apply(&mut engine, start(TransitionKind::Fade, Some(1000)));
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    assert_eq!(active(&engine).direction, TransitionDirection::Forward);
    let outcome = apply(&mut engine, CoreCommand::CancelTransition { mix: MAIN });
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCancelled { mix: MAIN }
    ));
    assert!(is_idle(&engine));

    apply(&mut engine, tbar(0.5));
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    assert_eq!(
        (active(&engine).direction, active(&engine).driver),
        (TransitionDirection::Reverse, TransitionDriver::Auto)
    );
    tick_ms(&mut engine, 250);
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(a), Some(b)));
}

#[test]
fn cut_mid_transition_completes_immediately() {
    let mut engine = engine();
    let (a, b) = two_inputs(&mut engine);
    apply(&mut engine, start(TransitionKind::Cube, Some(1000)));
    tick_ms(&mut engine, 300);
    let outcome = apply(&mut engine, CoreCommand::Cut { mix: MAIN });
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine), (Some(b), Some(a)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionCompleted {
            mix: MAIN,
            kind: TransitionKind::Cube,
            new_program: Some(b)
        }
    ));
    assert_eq!(crossfades(&outcome), vec![1.0]);
    assert_close(engine.state().mix(MAIN).tbar.position, 0.0);
}

#[test]
fn auto_and_manual_takeovers_continue_from_current_progress() {
    let mut engine = engine();
    let (_, b) = two_inputs(&mut engine);
    apply(&mut engine, tbar(0.4));
    let outcome = apply(&mut engine, start(TransitionKind::Fade, Some(1000)));
    let transition = active(&engine);
    assert_eq!(
        (transition.driver, transition.direction),
        (TransitionDriver::Auto, TransitionDirection::Forward)
    );
    assert_close(transition.progress, 0.4);
    assert!(has_event(
        &outcome,
        &StudioEventKind::TransitionProgress {
            mix: MAIN,
            progress: 0.4
        }
    ));
    tick_ms(&mut engine, 100);
    assert_close(active(&engine).progress, 0.5);
    assert_rejected(
        &mut engine,
        start(TransitionKind::Fade, None),
        &CoreError::TransitionInProgress { mix: MAIN },
    );

    apply(&mut engine, tbar(0.7));
    assert_eq!(active(&engine).driver, TransitionDriver::ManualTBar);
    assert_close(active(&engine).progress, 0.7);
    tick_ms(&mut engine, 100);
    assert_close(active(&engine).progress, 0.7);

    apply(&mut engine, start(TransitionKind::Zoom, None));
    assert_eq!(
        (active(&engine).kind, active(&engine).duration_ms),
        (TransitionKind::Fade, 1000)
    );
    tick_ms(&mut engine, 300);
    assert!(is_idle(&engine));
    assert_eq!(program_preview(&engine).0, Some(b));
}

#[test]
fn stinger_cut_point_fires_once_per_forward_crossing() {
    let mut engine = engine();
    two_inputs(&mut engine);
    let graphic = add_color(&mut engine, 10, "Stinger");
    apply(
        &mut engine,
        stinger(StingerSlot::Stinger1, graphic, 1000, 0.5),
    );
    apply(&mut engine, start(TransitionKind::Stinger1, None));
    assert_eq!(cut_point_events(&tick_ms(&mut engine, 400)), 0);
    let outcome = tick_ms(&mut engine, 100);
    assert!(has_event(
        &outcome,
        &StudioEventKind::StingerCutPointReached {
            mix: MAIN,
            slot: StingerSlot::Stinger1
        }
    ));
    assert_eq!(cut_point_events(&outcome), 1);
    assert!(active(&engine).stinger_cut_executed);
    assert_eq!(
        cut_point_events(&tick_ms(&mut engine, 100)),
        0,
        "fires only once"
    );

    apply(&mut engine, tbar(0.3));
    assert!(
        !active(&engine).stinger_cut_executed,
        "pulled back below the cut point"
    );
    assert_eq!(
        cut_point_events(&apply(&mut engine, tbar(0.6))),
        1,
        "re-crossing fires again"
    );
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    tick_ms(&mut engine, 200);
    assert!(
        !active(&engine).stinger_cut_executed,
        "auto reversal below the cut point resets"
    );
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    assert_eq!(cut_point_events(&tick_ms(&mut engine, 200)), 1);

    for (kind, slot) in stinger_kinds() {
        apply(&mut engine, CoreCommand::CancelTransition { mix: MAIN });
        apply(&mut engine, stinger(slot, graphic, 1000, 0.3));
        apply(&mut engine, CoreCommand::SetTBarEffect { kind });
        assert_eq!(cut_point_events(&apply(&mut engine, tbar(0.2))), 0);
        let outcome = apply(&mut engine, tbar(0.35));
        assert!(has_event(
            &outcome,
            &StudioEventKind::StingerCutPointReached { mix: MAIN, slot }
        ));
        apply(&mut engine, tbar(0.1));
        assert!(!active(&engine).stinger_cut_executed);
        assert_eq!(cut_point_events(&apply(&mut engine, tbar(0.31))), 1);
        apply(&mut engine, tbar(0.5));
    }
}

#[test]
fn quick_play_starts_paused_or_completed_media_and_transitions() {
    let mut engine = engine();
    two_inputs(&mut engine);
    let clip = add_video(&mut engine, 3, "Clip");
    apply(
        &mut engine,
        CoreCommand::ReportInputPlayback {
            id: clip,
            state: InputState::Completed,
            position_ms: 5000,
            duration_ms: 5000,
        },
    );
    let outcome = apply(
        &mut engine,
        CoreCommand::QuickPlay {
            mix: MAIN,
            input: clip,
        },
    );
    let playback = &engine.state().input_by_id(clip).expect("clip").playback;
    assert_eq!(
        (playback.state, playback.position_ms),
        (InputState::Running, 0),
        "completed media restarts"
    );
    assert_eq!(engine.state().mix(MAIN).preview, Some(clip));
    assert_eq!(
        (
            active(&engine).kind,
            active(&engine).duration_ms,
            active(&engine).to
        ),
        (TransitionKind::Fade, 500, Some(clip))
    );
    assert!(
        outcome
            .events
            .iter()
            .any(|e| matches!(e.kind, StudioEventKind::TransitionStarted { .. }))
    );
    tick_ms(&mut engine, 500);
    assert_eq!(program_preview(&engine).0, Some(clip));

    let second = add_video(&mut engine, 4, "Second");
    apply(
        &mut engine,
        CoreCommand::ReportInputPlayback {
            id: second,
            state: InputState::Paused,
            position_ms: 1200,
            duration_ms: 10_000,
        },
    );
    apply(
        &mut engine,
        CoreCommand::QuickPlay {
            mix: MAIN,
            input: second,
        },
    );
    let playback = &engine.state().input_by_id(second).expect("second").playback;
    assert_eq!(
        (playback.state, playback.position_ms),
        (InputState::Running, 1200),
        "paused media resumes"
    );
    assert_rejected(
        &mut engine,
        CoreCommand::QuickPlay {
            mix: MAIN,
            input: id(99),
        },
        &CoreError::InputNotFound(id(99)),
    );
}

#[test]
fn microsecond_ticks_advance_long_transitions_in_both_directions() {
    let mut engine = engine();
    two_inputs(&mut engine);
    apply(&mut engine, start(TransitionKind::Fade, Some(30_000)));
    let mut previous = active(&engine).progress;
    for _ in 0..100 {
        tick_us(&mut engine, 1);
        let progress = active(&engine).progress;
        assert!(
            progress > previous,
            "1 µs forward tick must not snap to 0.0"
        );
        previous = progress;
    }

    // Park just below the end, then auto-reverse with 1 µs ticks.
    let start_position = 1.0 - f32::EPSILON / 2.0;
    apply(&mut engine, tbar(start_position));
    apply(&mut engine, CoreCommand::ReverseTransition { mix: MAIN });
    for _ in 0..100 {
        tick_us(&mut engine, 1);
    }
    let transition = active(&engine);
    assert_eq!(transition.direction, TransitionDirection::Reverse);
    assert!(
        transition.progress < start_position,
        "1 µs reverse ticks must not stick at 1.0 (got {})",
        transition.progress
    );
}

#[test]
fn tbar_drag_from_below_cut_point_to_end_fires_stinger_cut() {
    let mut engine = engine();
    two_inputs(&mut engine);
    let graphic = add_color(&mut engine, 10, "Stinger");
    apply(
        &mut engine,
        stinger(StingerSlot::Stinger1, graphic, 1000, 0.5),
    );
    apply(
        &mut engine,
        CoreCommand::SetTBarEffect {
            kind: TransitionKind::Stinger1,
        },
    );
    assert_eq!(cut_point_events(&apply(&mut engine, tbar(0.2))), 0);
    let outcome = apply(&mut engine, tbar(1.0));
    assert!(is_idle(&engine));
    assert_eq!(cut_point_events(&outcome), 1);
    let position = |wanted: fn(&StudioEventKind) -> bool| {
        outcome
            .events
            .iter()
            .position(|event| wanted(&event.kind))
            .expect("event emitted")
    };
    assert!(
        position(|kind| matches!(kind, StudioEventKind::StingerCutPointReached { .. }))
            < position(|kind| matches!(kind, StudioEventKind::TransitionCompleted { .. })),
        "the cut point fires before the swap completes"
    );

    // Already past the cut point: completing does not fire it a second time.
    apply(&mut engine, tbar(0.7));
    assert!(active(&engine).stinger_cut_executed);
    assert_eq!(cut_point_events(&apply(&mut engine, tbar(1.0))), 0);
}
