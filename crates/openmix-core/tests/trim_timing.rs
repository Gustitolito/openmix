//! Regression tests for playable-time step invariance, skip overshoots,
//! out-point completion, zero out-point validation, and full-span staleness.

mod common;

use common::{add, apply, id, sim_engine, tick_ms, video_source};
use openmix_core::{
    CoreCommand, InputId, InputState, SkipSegment, StudioEngine, TrimPosition, TrimView,
};

const fn skip(start_ms: u64, end_ms: u64) -> SkipSegment {
    SkipSegment {
        start_ms,
        end_ms,
        label: None,
    }
}

const fn view(
    mark_in_ms: Option<u64>,
    mark_out_ms: Option<u64>,
    skip_segments: &[SkipSegment],
) -> TrimView<'_> {
    TrimView {
        mark_in_ms,
        mark_out_ms,
        skip_segments,
        cues: &[],
    }
}

fn step_trim_view(
    trim: TrimView<'_>,
    start_ms: u64,
    total_ms: u64,
    step_ms: u64,
    duration_ms: u64,
) -> TrimPosition {
    let mut pos = start_ms;
    let mut remaining = total_ms;
    while remaining > 0 {
        let dt = remaining.min(step_ms);
        match trim.advance(pos, dt, duration_ms) {
            TrimPosition::At(next) => pos = next,
            TrimPosition::End => return TrimPosition::End,
        }
        remaining -= dt;
    }
    TrimPosition::At(pos)
}

fn setup_engine(
    mark_out_ms: Option<u64>,
    skips: &[SkipSegment],
    start_ms: u64,
    duration_ms: u64,
) -> (StudioEngine, InputId) {
    let mut studio = sim_engine();
    let input = add(&mut studio, id(1), "Clip", video_source("clip.mp4"));
    let mut preset = studio.export_preset("TrimTiming", "");
    preset.inputs[0].playback.mark_out_ms = mark_out_ms;
    preset.inputs[0].playback.skip_segments = skips.to_vec();
    apply(
        &mut studio,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    apply(
        &mut studio,
        CoreCommand::ReportInputPlayback {
            id: input,
            state: InputState::Running,
            position_ms: start_ms,
            duration_ms,
        },
    );
    (studio, input)
}

fn run_engine_steps(
    mark_out_ms: Option<u64>,
    skips: &[SkipSegment],
    start_ms: u64,
    total_ms: u64,
    step_ms: u64,
    duration_ms: u64,
) -> (InputState, u64) {
    let (mut studio, input) = setup_engine(mark_out_ms, skips, start_ms, duration_ms);
    let mut remaining = total_ms;
    while remaining > 0 {
        let dt = remaining.min(step_ms);
        tick_ms(&mut studio, dt);
        remaining -= dt;
    }
    let playback = &studio.state().input_by_id(input).unwrap().playback;
    (playback.state, playback.position_ms)
}

#[test]
fn playable_time_step_invariance_across_short_multiple_and_adjacent_skips() {
    let short_skip = [skip(100, 110)];
    let short_view = view(None, Some(1_000), &short_skip);
    assert_eq!(short_view.advance(90, 30, 1_000), TrimPosition::At(130));
    assert_eq!(
        step_trim_view(short_view, 90, 30, 1, 1_000),
        TrimPosition::At(130)
    );
    assert_eq!(
        run_engine_steps(Some(1_000), &short_skip, 90, 30, 30, 1_000),
        (InputState::Running, 130)
    );
    assert_eq!(
        run_engine_steps(Some(1_000), &short_skip, 90, 30, 1, 1_000),
        (InputState::Running, 130)
    );

    let multi_adjacent = [skip(100, 120), skip(120, 150), skip(170, 200)];
    let multi_view = view(None, Some(1_000), &multi_adjacent);
    assert_eq!(multi_view.advance(90, 50, 1_000), TrimPosition::At(220));
    assert_eq!(
        step_trim_view(multi_view, 90, 50, 1, 1_000),
        TrimPosition::At(220)
    );
    assert_eq!(
        run_engine_steps(Some(1_000), &multi_adjacent, 90, 50, 50, 1_000),
        (InputState::Running, 220)
    );
    assert_eq!(
        run_engine_steps(Some(1_000), &multi_adjacent, 90, 50, 1, 1_000),
        (InputState::Running, 220)
    );
}

#[test]
fn overshoot_across_long_skip_is_step_invariant() {
    let long_skip = [skip(100, 500)];
    let trim = view(None, Some(1_000), &long_skip);
    assert_eq!(trim.advance(90, 20, 1_000), TrimPosition::At(510));
    assert_eq!(
        step_trim_view(trim, 90, 20, 1, 1_000),
        TrimPosition::At(510)
    );
    assert_eq!(
        run_engine_steps(Some(1_000), &long_skip, 90, 20, 20, 1_000),
        (InputState::Running, 510)
    );
    assert_eq!(
        run_engine_steps(Some(1_000), &long_skip, 90, 20, 1, 1_000),
        (InputState::Running, 510)
    );
}

#[test]
fn playback_completes_at_out_point() {
    let skips = [skip(150, 180)];
    let trim = view(None, Some(200), &skips);
    assert_eq!(trim.advance(140, 29, 0), TrimPosition::At(199));
    assert_eq!(trim.advance(140, 30, 0), TrimPosition::End);
    assert_eq!(step_trim_view(trim, 140, 30, 1, 0), TrimPosition::End);
    assert_eq!(
        run_engine_steps(Some(200), &skips, 140, 30, 30, 1_000),
        (InputState::Completed, 200)
    );
    assert_eq!(
        run_engine_steps(Some(200), &skips, 140, 30, 1, 1_000),
        (InputState::Completed, 200)
    );
}

#[test]
fn trim_view_rejects_implicit_in_with_explicit_zero_out() {
    let zero_out = view(None, Some(0), &[]);
    assert!(zero_out.validate(0).is_err());
    assert!(zero_out.validate(1_000).is_err());
}

#[test]
fn stale_when_replacement_duration_matches_full_skip() {
    let full_skip = [skip(0, 1_000)];
    let trim = view(None, None, &full_skip);
    assert!(trim.is_stale(1_000));
}
