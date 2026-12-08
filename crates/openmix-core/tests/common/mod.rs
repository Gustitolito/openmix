//! Shared helpers for the `openmix-core` integration suites (public API only).

// Each integration suite compiles this module separately and uses a different
// subset of the helpers.
#![allow(dead_code)]

use std::time::Duration;

use openmix_core::{
    CommandOutcome, CoreCommand, CoreError, EngineConfig, InputCategory, InputId,
    InputSourceConfig, OutputRoutingSource, ProductionSettings, SlotNumber, StudioEngine,
    StudioEventKind, StudioSnapshot,
};
use uuid::Uuid;

/// Deterministic input id.
pub fn id(n: u128) -> InputId {
    InputId(Uuid::from_u128(n))
}

/// 1-based slot number.
pub fn slot(n: u32) -> SlotNumber {
    SlotNumber::new(n).expect("slot numbers start at 1")
}

/// Engine with default production settings.
pub fn engine() -> StudioEngine {
    StudioEngine::new(ProductionSettings::default())
}

/// Engine that advances media playheads on `tick`.
pub fn sim_engine() -> StudioEngine {
    StudioEngine::with_config(
        ProductionSettings::default(),
        EngineConfig {
            simulate_playback_on_tick: true,
        },
    )
}

/// `AddInput` with a fixed id, automatic bus assignment, appended at N+1.
pub fn add_cmd(id: InputId, title: &str, source: InputSourceConfig) -> CoreCommand {
    CoreCommand::AddInput {
        id: Some(id),
        title: title.to_owned(),
        short_title: None,
        category: InputCategory::None,
        source,
        insert_at: None,
        auto_assign_bus: true,
    }
}

pub fn add(
    engine: &mut StudioEngine,
    id: InputId,
    title: &str,
    source: InputSourceConfig,
) -> InputId {
    apply(engine, add_cmd(id, title, source));
    id
}

pub fn video_source(path: &str) -> InputSourceConfig {
    InputSourceConfig::VideoFile {
        path: path.to_owned(),
    }
}

pub fn color_source() -> InputSourceConfig {
    InputSourceConfig::Color {
        rgba: [10, 20, 30, 255],
    }
}

/// Adds a `VideoFile` input with id `n`.
pub fn add_video(engine: &mut StudioEngine, n: u128, title: &str) -> InputId {
    add(engine, id(n), title, video_source(&format!("{title}.mp4")))
}

/// Adds a `Color` input (no audio) with id `n`.
pub fn add_color(engine: &mut StudioEngine, n: u128, title: &str) -> InputId {
    add(engine, id(n), title, color_source())
}

/// Applies a command that must succeed.
pub fn apply(engine: &mut StudioEngine, cmd: CoreCommand) -> CommandOutcome {
    let description = format!("{cmd:?}");
    engine
        .apply(cmd)
        .unwrap_or_else(|err| panic!("{description} failed: {err}"))
}

pub fn tick_ms(engine: &mut StudioEngine, ms: u64) -> CommandOutcome {
    engine.tick(Duration::from_millis(ms))
}

pub fn tick_us(engine: &mut StudioEngine, us: u64) -> CommandOutcome {
    engine.tick(Duration::from_micros(us))
}

/// Event kinds of an outcome, in emission order.
pub fn kinds(outcome: &CommandOutcome) -> Vec<StudioEventKind> {
    outcome
        .events
        .iter()
        .map(|event| event.kind.clone())
        .collect()
}

pub fn has_event(outcome: &CommandOutcome, kind: &StudioEventKind) -> bool {
    outcome.events.iter().any(|event| event.kind == *kind)
}

/// Applies a command that must fail and asserts it changed nothing at all.
pub fn reject(engine: &mut StudioEngine, cmd: CoreCommand) -> CoreError {
    let before = engine.snapshot();
    let description = format!("{cmd:?}");
    let err = engine
        .apply(cmd)
        .err()
        .unwrap_or_else(|| panic!("{description} unexpectedly succeeded"));
    assert_eq!(
        engine.revision(),
        before.revision,
        "{description} bumped the revision"
    );
    assert_eq!(engine.snapshot(), before, "{description} mutated state");
    err
}

/// Applies a command that must fail with exactly `expected` and zero mutation.
pub fn assert_rejected(engine: &mut StudioEngine, cmd: CoreCommand, expected: &CoreError) {
    let err = reject(engine, cmd);
    assert_eq!(&err, expected);
}

/// Applies a command that must be a deterministic no-op: no revision bump,
/// no events, no audio deltas, no state change.
pub fn assert_noop(engine: &mut StudioEngine, cmd: CoreCommand) {
    let before = engine.snapshot();
    let description = format!("{cmd:?}");
    let outcome = apply(engine, cmd);
    assert!(
        outcome.events.is_empty(),
        "{description} emitted {:?}",
        outcome.events
    );
    assert!(
        outcome.audio_deltas.is_empty(),
        "{description} emitted {:?}",
        outcome.audio_deltas
    );
    assert_eq!(
        outcome.revision, before.revision,
        "{description} bumped the revision"
    );
    assert_eq!(engine.snapshot(), before, "{description} mutated state");
}

/// Rack ids in slot order.
pub fn order(state: &StudioSnapshot) -> Vec<InputId> {
    state.inputs.iter().map(|record| record.id).collect()
}

/// Asserts slot numbers are exactly `1..=N` in rack order.
pub fn assert_contiguous(state: &StudioSnapshot) {
    for (index, record) in state.inputs.iter().enumerate() {
        assert_eq!(
            Some(record.slot),
            SlotNumber::from_index(index),
            "rack slots must be contiguous 1..=N"
        );
        assert_eq!(
            state.input_by_slot(record.slot).map(|r| r.id),
            Some(record.id)
        );
    }
}

/// Every `InputId` referenced anywhere in the snapshot.
pub fn referenced_ids(state: &StudioSnapshot) -> Vec<InputId> {
    let mut ids = Vec::new();
    for mix in &state.mixes {
        ids.extend(mix.program);
        ids.extend(mix.preview);
        if let Some(transition) = &mix.active_transition {
            ids.extend(transition.from);
            ids.extend(transition.to);
        }
    }
    for overlay in &state.overlays {
        ids.extend(overlay.input);
        ids.extend(overlay.pending_input);
        ids.extend(overlay.last_input);
    }
    ids.extend(state.transitions.stingers.iter().filter_map(|s| s.input_id));
    ids.extend(state.outputs.iso_recorder.selected_inputs.iter().copied());
    for source in [
        state.outputs.fullscreen.source_1,
        state.outputs.fullscreen.source_2,
    ] {
        if let OutputRoutingSource::Input(id) = source {
            ids.push(id);
        }
    }
    ids.extend(state.dynamic_slots.inputs.iter().flatten().copied());
    for record in &state.inputs {
        ids.extend(
            record
                .layers
                .slots
                .iter()
                .flatten()
                .map(|layer| layer.source),
        );
        ids.extend(record.source.virtual_source());
    }
    ids
}

/// Asserts that no reference points at an input missing from the rack.
pub fn assert_no_dangling(state: &StudioSnapshot) {
    for id in referenced_ids(state) {
        assert!(state.contains_input(id), "dangling reference to {id}");
    }
}

pub fn assert_close(actual: f32, expected: f32) {
    assert_close_tol(actual, expected, 1e-5);
}

pub fn assert_close_tol(actual: f32, expected: f32, tolerance: f32) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected} (±{tolerance}), got {actual}"
    );
}
