//! Overlay channels 1–8: the full 5-state machine, replacement, reversal,
//! auto-off, recall, zoom, and the normative catch-all no-op rule.

mod common;

use common::{
    add_color, apply, assert_close, assert_noop, assert_rejected, engine, has_event, tick_ms,
    tick_us,
};
use openmix_core::{
    CoreCommand, CoreError, InputId, OverlayChannel, OverlayChannelState, OverlayLayout,
    OverlayState, StudioEngine, StudioEventKind, TransitionKind,
};

const CH1: OverlayChannel = OverlayChannel::Channel1;

fn overlay(engine: &StudioEngine, channel: OverlayChannel) -> OverlayChannelState {
    engine.state().overlay(channel).clone()
}

fn state_of(engine: &StudioEngine, channel: OverlayChannel) -> (OverlayState, Option<InputId>) {
    let overlay = engine.state().overlay(channel);
    (overlay.state, overlay.input)
}

fn configure(channel: OverlayChannel, duration_ms: u32, auto_off_ms: Option<u32>) -> CoreCommand {
    CoreCommand::ConfigureOverlay {
        channel,
        effect: TransitionKind::Fade,
        duration_ms,
        is_stinger: false,
        stinger_slot: None,
        layout: OverlayLayout::default(),
        auto_off_ms,
    }
}

fn overlay_in(channel: OverlayChannel, input: InputId) -> CoreCommand {
    CoreCommand::OverlayIn { channel, input }
}

fn toggle(channel: OverlayChannel, input: InputId) -> CoreCommand {
    CoreCommand::OverlayToggle { channel, input }
}

fn preview(channel: OverlayChannel, input: InputId) -> CoreCommand {
    CoreCommand::OverlayPreview { channel, input }
}

/// Engine with a Program input and three overlay graphics (`x`, `y`, `z`).
fn studio() -> (StudioEngine, [InputId; 3]) {
    let mut engine = engine();
    add_color(&mut engine, 1, "Program");
    let graphics = [
        add_color(&mut engine, 10, "X"),
        add_color(&mut engine, 11, "Y"),
        add_color(&mut engine, 12, "Z"),
    ];
    (engine, graphics)
}

/// Puts `input` fully on air (default 500 ms fade).
fn on_air(engine: &mut StudioEngine, channel: OverlayChannel, input: InputId) {
    apply(engine, overlay_in(channel, input));
    tick_ms(engine, 500);
    assert_eq!(
        state_of(engine, channel),
        (OverlayState::OnAir, Some(input))
    );
}

#[test]
fn full_lifecycle_runs_independently_on_every_channel() {
    let mut engine = engine();
    add_color(&mut engine, 1, "Program");
    for (n, channel) in (20u8..).zip(OverlayChannel::ALL) {
        let graphic = add_color(&mut engine, u128::from(n), "Graphic");
        let others = || {
            OverlayChannel::ALL
                .into_iter()
                .filter(move |c| *c != channel)
        };
        apply(&mut engine, preview(channel, graphic));
        assert_eq!(
            state_of(&engine, channel),
            (OverlayState::Previewing, Some(graphic))
        );

        let outcome = apply(&mut engine, overlay_in(channel, graphic));
        let current = overlay(&engine, channel);
        assert_eq!(
            (current.state, current.last_input),
            (OverlayState::TransitionIn, Some(graphic))
        );
        assert_close(current.progress, 0.0);
        assert!(has_event(
            &outcome,
            &StudioEventKind::OverlayStateChanged {
                channel,
                state: OverlayState::TransitionIn,
                input: Some(graphic),
                progress: 0.0
            }
        ));
        tick_ms(&mut engine, 250);
        assert_close(overlay(&engine, channel).progress, 0.5);
        let outcome = tick_ms(&mut engine, 250);
        assert_eq!(
            state_of(&engine, channel),
            (OverlayState::OnAir, Some(graphic))
        );
        assert!(has_event(
            &outcome,
            &StudioEventKind::OverlayStateChanged {
                channel,
                state: OverlayState::OnAir,
                input: Some(graphic),
                progress: 1.0
            }
        ));
        for other in others() {
            assert_eq!(
                state_of(&engine, other),
                (OverlayState::Off, None),
                "{other:?} untouched"
            );
        }
        apply(&mut engine, CoreCommand::OverlayOut { channel });
        assert_eq!(state_of(&engine, channel).0, OverlayState::TransitionOut);
        tick_ms(&mut engine, 250);
        assert_close(overlay(&engine, channel).progress, 0.5);
        tick_ms(&mut engine, 250);
        assert_eq!(state_of(&engine, channel), (OverlayState::Off, None));
        assert_eq!(overlay(&engine, channel).last_input, Some(graphic));
    }
}

#[test]
fn zero_duration_snaps_directly_on_and_off() {
    let (mut engine, [x, ..]) = studio();
    for channel in OverlayChannel::ALL {
        apply(&mut engine, configure(channel, 0, None));
        apply(&mut engine, overlay_in(channel, x));
        assert_eq!(state_of(&engine, channel), (OverlayState::OnAir, Some(x)));
        assert_close(overlay(&engine, channel).progress, 1.0);
        apply(&mut engine, CoreCommand::OverlayOut { channel });
        assert_eq!(state_of(&engine, channel), (OverlayState::Off, None));
    }
}

#[test]
fn overlay_preview_toggles_and_replaces() {
    let (mut engine, [x, y, _]) = studio();
    apply(&mut engine, preview(CH1, x));
    assert_eq!(state_of(&engine, CH1), (OverlayState::Previewing, Some(x)));
    apply(&mut engine, preview(CH1, x));
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));
    apply(&mut engine, preview(CH1, x));
    apply(&mut engine, preview(CH1, y));
    assert_eq!(state_of(&engine, CH1), (OverlayState::Previewing, Some(y)));
    apply(&mut engine, CoreCommand::OverlayOut { channel: CH1 });
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));
    assert_rejected(
        &mut engine,
        preview(CH1, common::id(99)),
        &CoreError::InputNotFound(common::id(99)),
    );
}

#[test]
fn overlay_toggle_acts_as_in_then_out() {
    let (mut engine, [x, y, _]) = studio();
    apply(&mut engine, toggle(CH1, x));
    assert_eq!(
        state_of(&engine, CH1),
        (OverlayState::TransitionIn, Some(x))
    );
    apply(&mut engine, toggle(CH1, x));
    assert_eq!(state_of(&engine, CH1).0, OverlayState::TransitionOut);
    tick_ms(&mut engine, 500);
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));

    apply(&mut engine, preview(CH1, y));
    apply(&mut engine, toggle(CH1, x));
    assert_eq!(
        state_of(&engine, CH1),
        (OverlayState::TransitionIn, Some(x)),
        "Previewing acts as OverlayIn"
    );
    tick_ms(&mut engine, 500);
    apply(&mut engine, toggle(CH1, x));
    assert_eq!(
        state_of(&engine, CH1).0,
        OverlayState::TransitionOut,
        "OnAir toggles out"
    );
    assert_eq!(overlay(&engine, CH1).pending_input, None);
}

#[test]
fn new_input_replaces_smoothly_through_pending_input() {
    let (mut engine, [x, y, z]) = studio();
    apply(&mut engine, overlay_in(CH1, x));
    tick_ms(&mut engine, 100);
    apply(&mut engine, overlay_in(CH1, y));
    let current = overlay(&engine, CH1);
    assert_eq!(
        (current.state, current.input, current.pending_input),
        (OverlayState::TransitionOut, Some(x), Some(y))
    );
    tick_ms(&mut engine, 100);
    let current = overlay(&engine, CH1);
    assert_eq!(
        (current.state, current.input, current.pending_input),
        (OverlayState::TransitionIn, Some(y), None)
    );
    assert_eq!(current.last_input, Some(y));
    tick_ms(&mut engine, 500);
    assert_eq!(state_of(&engine, CH1), (OverlayState::OnAir, Some(y)));

    apply(&mut engine, overlay_in(CH1, z));
    assert_eq!(overlay(&engine, CH1).pending_input, Some(z));
    tick_ms(&mut engine, 500);
    assert_eq!(
        state_of(&engine, CH1),
        (OverlayState::TransitionIn, Some(z))
    );
    tick_ms(&mut engine, 500);

    apply(&mut engine, CoreCommand::OverlayOut { channel: CH1 });
    apply(&mut engine, toggle(CH1, x));
    let current = overlay(&engine, CH1);
    assert_eq!(
        (current.state, current.input, current.pending_input),
        (OverlayState::TransitionOut, Some(z), Some(x))
    );
    apply(&mut engine, overlay_in(CH1, y));
    assert_eq!(
        overlay(&engine, CH1).pending_input,
        Some(y),
        "latest request wins"
    );
    tick_ms(&mut engine, 500);
    assert_eq!(
        state_of(&engine, CH1),
        (OverlayState::TransitionIn, Some(y))
    );
}

#[test]
fn same_input_during_fade_out_reverses_from_current_progress() {
    let (mut engine, [x, y, _]) = studio();
    on_air(&mut engine, CH1, x);
    apply(&mut engine, CoreCommand::OverlayOut { channel: CH1 });
    tick_ms(&mut engine, 200);
    assert_close(overlay(&engine, CH1).progress, 0.6);
    apply(&mut engine, overlay_in(CH1, x));
    let current = overlay(&engine, CH1);
    assert_eq!(
        (current.state, current.pending_input),
        (OverlayState::TransitionIn, None)
    );
    assert_close(current.progress, 0.6);
    tick_ms(&mut engine, 100);
    assert_close(overlay(&engine, CH1).progress, 0.8);
    tick_ms(&mut engine, 100);
    assert_eq!(state_of(&engine, CH1), (OverlayState::OnAir, Some(x)));

    apply(&mut engine, overlay_in(CH1, y));
    tick_ms(&mut engine, 100);
    apply(&mut engine, toggle(CH1, x));
    let current = overlay(&engine, CH1);
    assert_eq!(
        (current.state, current.input, current.pending_input),
        (OverlayState::TransitionIn, Some(x), None)
    );
    assert_close(current.progress, 0.8);
}

#[test]
fn overlay_preview_is_rejected_while_live() {
    let (mut engine, [x, y, _]) = studio();
    let busy = CoreError::OverlayChannelBusy { channel: CH1 };
    apply(&mut engine, overlay_in(CH1, x));
    assert_rejected(&mut engine, preview(CH1, y), &busy);
    tick_ms(&mut engine, 500);
    assert_rejected(&mut engine, preview(CH1, y), &busy);
    apply(&mut engine, CoreCommand::OverlayOut { channel: CH1 });
    assert_rejected(&mut engine, preview(CH1, x), &busy);
}

#[test]
fn auto_off_starts_fading_out_at_the_exact_on_air_tick() {
    let (mut engine, [x, ..]) = studio();
    apply(&mut engine, configure(CH1, 500, Some(1000)));
    on_air(&mut engine, CH1, x);
    for _ in 0..9 {
        tick_ms(&mut engine, 100);
    }
    assert_eq!(overlay(&engine, CH1).elapsed_on_air_ms, 900);
    tick_ms(&mut engine, 99);
    assert_eq!(state_of(&engine, CH1).0, OverlayState::OnAir);
    let outcome = tick_ms(&mut engine, 1);
    assert_eq!(state_of(&engine, CH1).0, OverlayState::TransitionOut);
    assert!(outcome.events.iter().any(|e| matches!(
        e.kind,
        StudioEventKind::OverlayStateChanged {
            state: OverlayState::TransitionOut,
            ..
        }
    )));
    tick_ms(&mut engine, 500);
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));

    // Long lower-third timers are not capped.
    apply(&mut engine, configure(CH1, 0, Some(60_000)));
    apply(&mut engine, overlay_in(CH1, x));
    tick_ms(&mut engine, 59_999);
    assert_eq!(state_of(&engine, CH1).0, OverlayState::OnAir);
    tick_ms(&mut engine, 1);
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));
}

#[test]
fn overlay_off_cuts_immediately_from_any_state() {
    let (mut engine, [x, y, _]) = studio();
    on_air(&mut engine, CH1, x);
    apply(&mut engine, CoreCommand::OverlayZoom { channel: CH1 });
    tick_ms(&mut engine, 300);
    apply(&mut engine, overlay_in(CH1, y));
    let current = overlay(&engine, CH1);
    assert!(current.zoomed && current.elapsed_on_air_ms == 300 && current.pending_input == Some(y));

    let outcome = apply(&mut engine, CoreCommand::OverlayOff { channel: CH1 });
    let current = overlay(&engine, CH1);
    assert_eq!(
        (current.state, current.input, current.pending_input),
        (OverlayState::Off, None, None)
    );
    assert!(!current.zoomed);
    assert_eq!(current.elapsed_on_air_ms, 0);
    assert_close(current.progress, 0.0);
    assert!(has_event(
        &outcome,
        &StudioEventKind::OverlayStateChanged {
            channel: CH1,
            state: OverlayState::Off,
            input: None,
            progress: 0.0
        }
    ));
    assert_noop(&mut engine, CoreCommand::OverlayOff { channel: CH1 });

    apply(&mut engine, preview(CH1, x));
    apply(&mut engine, CoreCommand::OverlayOff { channel: CH1 });
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));
    apply(&mut engine, overlay_in(CH1, x));
    apply(&mut engine, CoreCommand::OverlayOff { channel: CH1 });
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));
}

#[test]
fn overlay_all_off_dismisses_every_live_channel() {
    let (mut engine, [x, y, z]) = studio();
    let [ch1, ch2, ch3, ch4, .., ch8] = OverlayChannel::ALL;
    on_air(&mut engine, ch8, x);
    on_air(&mut engine, ch1, x);
    apply(&mut engine, preview(ch2, y));
    on_air(&mut engine, ch3, z);
    apply(&mut engine, overlay_in(ch3, x));
    apply(&mut engine, CoreCommand::OverlayAllOff { immediate: false });
    assert_eq!(state_of(&engine, ch1).0, OverlayState::TransitionOut);
    assert_eq!(state_of(&engine, ch2), (OverlayState::Off, None));
    let third = overlay(&engine, ch3);
    assert_eq!(
        (third.state, third.pending_input),
        (OverlayState::TransitionOut, None),
        "pending replacement dropped"
    );
    assert_eq!(state_of(&engine, ch4), (OverlayState::Off, None));
    tick_ms(&mut engine, 500);
    for channel in OverlayChannel::ALL {
        assert_eq!(state_of(&engine, channel), (OverlayState::Off, None));
    }

    apply(&mut engine, overlay_in(ch1, x));
    on_air(&mut engine, ch2, y);
    apply(&mut engine, preview(ch3, z));
    apply(&mut engine, CoreCommand::OverlayAllOff { immediate: true });
    for channel in OverlayChannel::ALL {
        assert_eq!(state_of(&engine, channel), (OverlayState::Off, None));
    }
    assert_noop(&mut engine, CoreCommand::OverlayAllOff { immediate: true });
    assert_noop(&mut engine, CoreCommand::OverlayAllOff { immediate: false });
}

#[test]
fn overlay_last_recalls_the_previous_input() {
    let (mut engine, [x, ..]) = studio();
    for channel in OverlayChannel::ALL {
        assert_rejected(
            &mut engine,
            CoreCommand::OverlayLast { channel },
            &CoreError::NoPreviousOverlayInput { channel },
        );
    }
    on_air(&mut engine, CH1, x);
    apply(&mut engine, CoreCommand::OverlayOut { channel: CH1 });
    tick_ms(&mut engine, 500);
    assert_eq!(state_of(&engine, CH1), (OverlayState::Off, None));
    apply(&mut engine, CoreCommand::OverlayLast { channel: CH1 });
    assert_eq!(
        state_of(&engine, CH1),
        (OverlayState::TransitionIn, Some(x))
    );
}

#[test]
fn overlay_zoom_toggles_only_on_air() {
    let (mut engine, [x, ..]) = studio();
    on_air(&mut engine, CH1, x);
    apply(&mut engine, CoreCommand::OverlayZoom { channel: CH1 });
    assert!(overlay(&engine, CH1).zoomed);
    apply(&mut engine, CoreCommand::OverlayZoom { channel: CH1 });
    assert!(!overlay(&engine, CH1).zoomed);
}

#[test]
fn unlisted_state_trigger_pairs_are_deterministic_noops() {
    let (mut engine, [x, y, _]) = studio();
    let zoom = CoreCommand::OverlayZoom { channel: CH1 };
    let last = CoreCommand::OverlayLast { channel: CH1 };
    let out = CoreCommand::OverlayOut { channel: CH1 };

    assert_noop(&mut engine, out.clone());
    assert_noop(&mut engine, zoom.clone());

    apply(&mut engine, preview(CH1, x));
    assert_noop(&mut engine, zoom.clone());
    assert_noop(&mut engine, last.clone());

    apply(&mut engine, overlay_in(CH1, x));
    assert_noop(&mut engine, zoom.clone());
    assert_noop(&mut engine, last.clone());
    assert_noop(&mut engine, overlay_in(CH1, x));

    tick_ms(&mut engine, 500);
    assert_noop(&mut engine, overlay_in(CH1, x));
    assert_noop(&mut engine, last.clone());

    apply(&mut engine, out.clone());
    assert_noop(&mut engine, out);
    assert_noop(&mut engine, zoom);
    assert_noop(&mut engine, last);
    apply(&mut engine, overlay_in(CH1, y));
    assert_noop(&mut engine, overlay_in(CH1, y));
}

#[test]
fn microsecond_ticks_advance_long_overlay_transitions_in_both_directions() {
    let (mut engine, [x, ..]) = studio();
    apply(&mut engine, configure(CH1, 30_000, None));
    apply(&mut engine, overlay_in(CH1, x));
    let mut previous = overlay(&engine, CH1).progress;
    for _ in 0..100 {
        tick_us(&mut engine, 1);
        let progress = overlay(&engine, CH1).progress;
        assert!(
            progress > previous,
            "1 µs forward tick must not snap to 0.0"
        );
        previous = progress;
    }
    assert_eq!(state_of(&engine, CH1).0, OverlayState::TransitionIn);

    tick_ms(&mut engine, 30_000);
    assert_eq!(state_of(&engine, CH1), (OverlayState::OnAir, Some(x)));
    apply(&mut engine, CoreCommand::OverlayOut { channel: CH1 });
    for _ in 0..100 {
        tick_us(&mut engine, 1);
    }
    let current = overlay(&engine, CH1);
    assert_eq!(current.state, OverlayState::TransitionOut);
    assert!(
        current.progress < 1.0,
        "1 µs reverse ticks must not stick at 1.0 (got {})",
        current.progress
    );
}
