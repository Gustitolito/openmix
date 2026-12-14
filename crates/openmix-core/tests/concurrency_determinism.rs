//! `AC-CORE-09` lock-free `StudioStore` stress test and `AC-CORE-10`
//! bit-for-bit determinism of command + tick replays.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{add_cmd, assert_contiguous, assert_no_dangling, color_source, id, video_source};
use openmix_core::{
    AudioBusId, AudioMeterFrame, CommandOutcome, CoreCommand, CoreError, DynamicSlot,
    HeadphonesState, InputCategory, InputId, InputSourceConfig, InputState, LayerConfig, LayerSlot,
    LoudnessReading, MixId, OverlayChannel, PresetFormat, SlotNumber, SoloMode, StereoMeterReading,
    StingerConfig, StingerSlot, StreamStatus, StudioEngine, StudioEventKind, StudioPreset,
    StudioSnapshot, StudioStore, TransitionKind, serialize_preset,
};

const WRITER_STEPS: u32 = 5_000;
const READERS: usize = 4;
const MAX_INPUTS: usize = 12;

fn pick(state: &StudioSnapshot, step: u32) -> Option<InputId> {
    let len = u32::try_from(state.inputs.len())
        .ok()
        .filter(|len| *len > 0)?;
    let index = usize::try_from(step % len).ok()?;
    state.inputs.get(index).map(|record| record.id)
}

/// `step % modulus` as an exact `f32` (modulus must fit in `u16`).
fn fraction(step: u32, modulus: u16) -> f32 {
    let rest = u16::try_from(step % u32::from(modulus)).expect("remainder fits in u16");
    f32::from(rest) / f32::from(modulus)
}

/// Deterministic mixed workload derived from the current state.
fn writer_command(state: &StudioSnapshot, step: u32) -> CoreCommand {
    let target = pick(state, step);
    match (step % 12, target) {
        (0, _) if state.inputs.len() < MAX_INPUTS => {
            let source = if step.is_multiple_of(24) {
                video_source("clip.mp4")
            } else {
                color_source()
            };
            add_cmd(id(1_000 + u128::from(step)), "Stress", source)
        }
        (0, Some(_)) => CoreCommand::RemoveInput {
            id: state.inputs[0].id,
        },
        (1, _) => CoreCommand::Cut { mix: MixId::Main },
        (2, Some(input)) => CoreCommand::SetPreview {
            mix: MixId::Main,
            input,
        },
        (3, _) => CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(50),
            target_input: None,
        },
        (5, Some(input)) => {
            let channel = OverlayChannel::ALL[usize::try_from(step % 4).expect("small")];
            CoreCommand::OverlayIn { channel, input }
        }
        (6, _) => CoreCommand::SetTBar {
            mix: MixId::Main,
            position: fraction(step, 10),
        },
        (7, Some(input)) => CoreCommand::SetInputVolume {
            id: input,
            volume: fraction(step, 100) * 100.0,
        },
        (8, Some(input)) => {
            let len = u32::try_from(state.inputs.len()).expect("small rack");
            CoreCommand::ReorderInput {
                id: input,
                new_slot: SlotNumber::new(step % len + 1).expect("non-zero"),
            }
        }
        (9, Some(source)) => CoreCommand::SetLayer {
            parent: state.inputs[0].id,
            layer_slot: LayerSlot::ALL[usize::try_from(step % 10).expect("small")],
            layer: Some(LayerConfig::new(source)),
        },
        (10, _) => CoreCommand::ToggleFadeToBlack,
        (11, _) => CoreCommand::OverlayAllOff {
            immediate: step.is_multiple_of(2),
        },
        _ => CoreCommand::Tick { dt_us: 16_667 },
    }
}

fn meter_frame(step: u32) -> AudioMeterFrame {
    let level = fraction(step, 100);
    let reading = StereoMeterReading {
        peak_left: level,
        peak_right: level,
        rms_left: level / 2.0,
        rms_right: level / 2.0,
        clip: false,
    };
    AudioMeterFrame {
        buses: [reading; 8],
        master_loudness: LoudnessReading {
            momentary_lufs: -23.0,
            ..LoudnessReading::default()
        },
        inputs: BTreeMap::from([(id(1), reading)]),
    }
}

/// Runs the writer and returns `(final revision, snapshots published)`.
fn writer(mut engine: StudioEngine, store: &StudioStore, done: &AtomicBool) -> (u64, u32) {
    let mut last_revision = engine.revision();
    let mut publishes = 0;
    let mut applied = 0;
    for step in 0..WRITER_STEPS {
        let cmd = writer_command(engine.state(), step);
        if engine.apply(cmd).is_ok() {
            applied += 1;
        }
        if engine.revision() != last_revision {
            last_revision = engine.revision();
            store.publish_snapshot(Arc::new(engine.snapshot()));
            publishes += 1;
        }
        if step.is_multiple_of(3) {
            store.publish_meters(Arc::new(meter_frame(step)));
        }
    }
    assert!(
        applied > WRITER_STEPS / 2,
        "most stress commands must succeed ({applied})"
    );
    done.store(true, Ordering::Release);
    (last_revision, publishes)
}

fn check_snapshot(snapshot: &StudioSnapshot, last_revision: &mut u64) {
    assert!(snapshot.revision >= *last_revision, "revision regressed");
    *last_revision = snapshot.revision;
    assert_contiguous(snapshot);
    assert_no_dangling(snapshot);
    for mix in &snapshot.mixes {
        for input in mix.program.into_iter().chain(mix.preview) {
            assert!(snapshot.input_by_id(input).is_some());
        }
    }
    assert_eq!(snapshot.tally_string().len(), snapshot.inputs.len());
}

fn check_meters(frame: &AudioMeterFrame) {
    let first = frame.buses[0];
    assert!((0.0..=1.0).contains(&first.peak_left));
    assert!(first.rms_left <= first.peak_left && !first.clip);
    assert!(
        frame.buses.iter().all(|reading| *reading == first),
        "torn meter frame"
    );
}

/// Reads until the writer finishes; returns `(loads, last revision seen)`.
fn reader(store: &StudioStore, done: &AtomicBool) -> (u64, u64) {
    let mut last_revision = 0;
    let mut loads = 0;
    loop {
        let finished = done.load(Ordering::Acquire);
        let snapshot = store.load_snapshot();
        check_snapshot(&snapshot, &mut last_revision);
        let guard = store.snapshot_guard();
        check_snapshot(&guard, &mut last_revision);
        drop(guard);
        check_meters(&store.load_meters());
        loads += 1;
        if finished {
            return (loads, last_revision);
        }
    }
}

#[test]
fn store_serves_consistent_snapshots_to_concurrent_readers() {
    let engine = common::engine();
    let store = StudioStore::new(engine.snapshot());
    let done = AtomicBool::new(false);
    let (final_revision, publishes, readers) = std::thread::scope(|scope| {
        let readers: Vec<_> = (0..READERS)
            .map(|_| scope.spawn(|| reader(&store, &done)))
            .collect();
        let writer = scope.spawn(|| writer(engine, &store, &done));
        let (final_revision, publishes) = writer.join().expect("writer thread");
        let readers: Vec<(u64, u64)> = readers
            .into_iter()
            .map(|h| h.join().expect("reader thread"))
            .collect();
        (final_revision, publishes, readers)
    });
    assert!(publishes > 1_000, "writer published {publishes} snapshots");
    assert_eq!(store.load_snapshot().revision, final_revision);
    for (loads, last_revision) in readers {
        assert!(loads > 0);
        assert_eq!(
            last_revision, final_revision,
            "every reader observes the final snapshot"
        );
    }
    let clone = store.clone();
    assert!(
        Arc::ptr_eq(&clone.load_snapshot(), &store.load_snapshot()),
        "clones share one slot"
    );
}

// --- AC-CORE-10 determinism ---------------------------------------------------

fn ticks(count: usize, dt_us: u64) -> Vec<CoreCommand> {
    vec![CoreCommand::Tick { dt_us }; count]
}

fn rack_script() -> Vec<CoreCommand> {
    let (a, b, c, title, list) = (id(1), id(2), id(3), id(4), id(5));
    vec![
        CoreCommand::SetProductionSettings(openmix_core::ProductionSettings {
            width: 1280,
            height: 720,
            ..Default::default()
        }),
        add_cmd(a, "A", video_source("a.mp4")),
        add_cmd(b, "B", video_source("b.mp4")),
        add_cmd(c, "C", color_source()),
        add_cmd(
            title,
            "Title",
            InputSourceConfig::Title {
                template_path: "t.gtzip".to_owned(),
            },
        ),
        add_cmd(
            list,
            "List",
            InputSourceConfig::Playlist {
                items: vec![openmix_core::PlaylistEntry {
                    path: "x.mp4".to_owned(),
                    title: "X".to_owned(),
                    duration_ms: 300,
                }],
                shuffle: false,
            },
        ),
        add_cmd(
            id(6),
            "Mic",
            InputSourceConfig::AudioDevice {
                device_id: "mic".to_owned(),
                channels: 1,
                sample_rate_hz: None,
                loopback: false,
                app_audio: None,
            },
        ),
        add_cmd(
            id(7),
            "Virtual",
            InputSourceConfig::Virtual { source_input: a },
        ),
        CoreCommand::ReportInputPlayback {
            id: a,
            state: InputState::Paused,
            position_ms: 0,
            duration_ms: 2_000,
        },
        CoreCommand::ReportInputPlayback {
            id: b,
            state: InputState::Paused,
            position_ms: 0,
            duration_ms: 1_000,
        },
        CoreCommand::SetInputLoop {
            id: b,
            enabled: true,
        },
        CoreCommand::SetInputPlaybackRate { id: a, rate: 1.25 },
        CoreCommand::SetLayer {
            parent: c,
            layer_slot: LayerSlot::L1,
            layer: Some(LayerConfig::new(a)),
        },
        CoreCommand::SetLayer {
            parent: c,
            layer_slot: LayerSlot::L2,
            layer: Some(LayerConfig {
                visible: false,
                ..LayerConfig::new(title)
            }),
        },
        CoreCommand::SetLayer {
            parent: a,
            layer_slot: LayerSlot::L3,
            layer: Some(LayerConfig::new(c)),
        },
        CoreCommand::ReorderInput {
            id: list,
            new_slot: SlotNumber::FIRST,
        },
        CoreCommand::PlayInput { id: list },
    ]
}

fn switcher_script() -> Vec<CoreCommand> {
    let mut script = vec![CoreCommand::StartTransition {
        mix: MixId::Main,
        kind: TransitionKind::Fade,
        duration_ms: Some(500),
        target_input: None,
    }];
    script.extend(ticks(10, 16_667));
    script.extend([
        CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 0.3,
        },
        CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 0.6,
        },
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: None,
            target_input: None,
        },
    ]);
    script.extend(ticks(20, 16_666));
    script.extend([
        CoreCommand::ConfigureStinger {
            config: StingerConfig {
                input_id: Some(id(4)),
                cut_point: 0.3,
                ..StingerConfig::new(StingerSlot::Stinger1)
            },
        },
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Stinger1,
            duration_ms: None,
            target_input: Some(id(3)),
        },
        CoreCommand::Tick { dt_us: 400_000 },
        CoreCommand::ReverseTransition { mix: MixId::Main },
        CoreCommand::Tick { dt_us: 250_000 },
        CoreCommand::Cut { mix: MixId::Mix3 },
        CoreCommand::QuickPlay {
            mix: MixId::Main,
            input: id(1),
        },
        CoreCommand::ToggleFadeToBlack,
    ]);
    script.extend(ticks(15, 33_333));
    script.extend([
        CoreCommand::ToggleFadeToBlack,
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel1,
            input: id(4),
        },
        CoreCommand::ConfigureOverlay {
            channel: OverlayChannel::Channel2,
            effect: TransitionKind::Wipe,
            duration_ms: 200,
            is_stinger: false,
            stinger_slot: None,
            layout: openmix_core::OverlayLayout::default(),
            auto_off_ms: Some(300),
        },
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel2,
            input: id(2),
        },
    ]);
    script.extend(ticks(12, 50_000));
    script.extend([
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel1,
            input: id(3),
        },
        CoreCommand::Tick { dt_us: 250_000 },
        CoreCommand::OverlayAllOff { immediate: false },
        CoreCommand::Tick { dt_us: 1_000_000 },
    ]);
    script
}

fn audio_outputs_script() -> Vec<CoreCommand> {
    let mut script = vec![
        CoreCommand::SetInputVolume {
            id: id(1),
            volume: 75.0,
        },
        CoreCommand::SetInputMute {
            id: id(6),
            muted: true,
        },
        CoreCommand::SetInputAutoMix {
            id: id(2),
            enabled: false,
        },
        CoreCommand::SetBusVolume {
            bus: AudioBusId::BusA,
            volume: 60.0,
        },
        CoreCommand::SetHeadphones {
            headphones: HeadphonesState {
                volume: 50.0,
                muted: false,
                solo_mode: SoloMode::Afl,
                monitor_bus: AudioBusId::BusB,
            },
        },
        CoreCommand::SetRecording { active: true },
        CoreCommand::SetStreaming {
            channel: None,
            active: true,
        },
        CoreCommand::ReportStreamStatus {
            channel: 2,
            status: StreamStatus::Live,
        },
        CoreCommand::SetIsoRecorderInputs {
            inputs: vec![id(1), id(6)],
        },
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot3,
            input: Some(id(3)),
        },
        CoreCommand::SetDynamicValue {
            dynamic_slot: DynamicSlot::Slot1,
            value: "42".to_owned(),
        },
        CoreCommand::PlayInput { id: id(2) },
    ];
    script.extend(ticks(25, 41_667));
    script.extend([
        CoreCommand::RemoveInput { id: id(2) },
        CoreCommand::MarkPresetSaved,
        CoreCommand::Tick { dt_us: 7 },
    ]);
    script
}

/// A preset built deterministically from fixed ids (no random UUIDs).
fn scratch_preset() -> StudioPreset {
    let mut engine = common::engine();
    for cmd in [
        add_cmd(id(50), "Loaded A", video_source("la.mp4")),
        add_cmd(id(51), "Loaded B", color_source()),
        CoreCommand::SetLayer {
            parent: id(51),
            layer_slot: LayerSlot::L4,
            layer: Some(LayerConfig::new(id(50))),
        },
    ] {
        engine.apply(cmd).expect("scratch command");
    }
    engine.export_preset("Loaded", "deterministic")
}

fn script() -> Vec<CoreCommand> {
    let mut script = rack_script();
    script.extend(switcher_script());
    script.extend(audio_outputs_script());
    script.push(CoreCommand::LoadPreset {
        preset: Box::new(scratch_preset()),
    });
    script.extend([
        add_cmd(id(52), "After Load", video_source("after.mp4")),
        CoreCommand::Cut { mix: MixId::Main },
        CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Merge,
            duration_ms: Some(100),
            target_input: Some(id(52)),
        },
        CoreCommand::Tick { dt_us: 60_000 },
        CoreCommand::Tick { dt_us: 60_000 },
    ]);
    script
}

fn sim() -> StudioEngine {
    common::sim_engine()
}

/// Asserts that two replicas agree on the full `StudioSnapshot` and on the
/// emitted `StudioEvent` sequence (plus audio deltas / errors) after `step`.
fn assert_lockstep(
    step: usize,
    (left, left_outcome): (&StudioEngine, &Result<CommandOutcome, CoreError>),
    (right, right_outcome): (&StudioEngine, &Result<CommandOutcome, CoreError>),
) {
    let events = |outcome: &Result<CommandOutcome, CoreError>| {
        outcome
            .as_ref()
            .map_or_default(|outcome| outcome.events.clone())
    };
    assert_eq!(
        events(left_outcome),
        events(right_outcome),
        "event sequences diverged at step {step}"
    );
    assert_eq!(
        left_outcome, right_outcome,
        "outcomes diverged at step {step}"
    );
    assert_eq!(
        left.state(),
        right.state(),
        "snapshots diverged at step {step}"
    );
}

#[test]
fn identical_scripts_produce_identical_outcomes_and_state() {
    let script = script();
    let (mut first, mut second, mut via_tick) = (sim(), sim(), sim());
    let mut events = 0;
    let mut failures = 0;
    for (step, cmd) in script.into_iter().enumerate() {
        let a: Result<CommandOutcome, CoreError> = first.apply(cmd.clone());
        let b = second.apply(cmd.clone());
        let c = match cmd {
            CoreCommand::Tick { dt_us } => Ok(via_tick.tick(Duration::from_micros(dt_us))),
            other => via_tick.apply(other),
        };
        assert_lockstep(step, (&first, &a), (&second, &b));
        assert_lockstep(step, (&first, &a), (&via_tick, &c));
        match a {
            Ok(outcome) => events += outcome.events.len(),
            Err(_) => failures += 1,
        }
    }
    assert!(
        events > 100,
        "the script exercises the engine ({events} events)"
    );
    assert!(failures >= 1, "the script includes rejected commands");

    let json = |engine: &StudioEngine| {
        serde_json::to_string(&engine.snapshot()).expect("snapshot serializes")
    };
    assert_eq!(json(&first), json(&second));
    assert_eq!(json(&first), json(&via_tick));
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let export = |engine: &StudioEngine| {
            serialize_preset(&engine.export_preset("Final", ""), format).expect("serializes")
        };
        assert_eq!(export(&first), export(&second));
    }
    assert_eq!(first.snapshot(), second.snapshot());
}

/// Fills `AddInput.id` / `DuplicateInput.new_id` from the `InputAdded` event the
/// live engine emitted, turning a non-deterministic log into a replayable one.
fn resolve(cmd: CoreCommand, outcome: &CommandOutcome) -> CoreCommand {
    let added = outcome.events.iter().find_map(|event| match event.kind {
        StudioEventKind::InputAdded { id, .. } => Some(id),
        _ => None,
    });
    match cmd {
        CoreCommand::AddInput {
            id: None,
            title,
            short_title,
            category,
            source,
            insert_at,
            auto_assign_bus,
        } => CoreCommand::AddInput {
            id: added,
            title,
            short_title,
            category,
            source,
            insert_at,
            auto_assign_bus,
        },
        CoreCommand::DuplicateInput {
            source,
            new_id: None,
            title,
        } => CoreCommand::DuplicateInput {
            source,
            new_id: added,
            title,
        },
        other => other,
    }
}

#[test]
fn resolved_command_logs_replay_generated_ids_deterministically() {
    let unresolved = |title: &str, source| CoreCommand::AddInput {
        id: None,
        title: title.to_owned(),
        short_title: None,
        category: InputCategory::None,
        source,
        insert_at: None,
        auto_assign_bus: true,
    };
    let mut live = sim();
    let mut log = Vec::new();
    let mut recorded = Vec::new();
    for step in 0..4 {
        let cmd = match step {
            0 => unresolved("Cam", video_source("cam.mp4")),
            1 => unresolved("Color", color_source()),
            2 => CoreCommand::Tick { dt_us: 16_667 },
            _ => CoreCommand::DuplicateInput {
                source: live.state().inputs[0].id,
                new_id: None,
                title: None,
            },
        };
        let outcome = live.apply(cmd.clone()).expect("live command");
        log.push(resolve(cmd, &outcome));
        recorded.push((outcome, live.snapshot()));
    }
    assert!(log.iter().all(|cmd| !matches!(
        cmd,
        CoreCommand::AddInput { id: None, .. } | CoreCommand::DuplicateInput { new_id: None, .. }
    )));

    let (mut first, mut second) = (sim(), sim());
    for (step, (cmd, (outcome, snapshot))) in log.into_iter().zip(&recorded).enumerate() {
        let a = first.apply(cmd.clone());
        let b = second.apply(cmd);
        assert_lockstep(step, (&first, &a), (&second, &b));
        assert_eq!(a.as_ref().ok(), Some(outcome), "replay diverged at {step}");
        assert_eq!(
            first.state(),
            snapshot,
            "replay snapshot diverged at {step}"
        );
    }
}
