//! Input rack: slot contiguity, ids, titles, audio devices, playlists, target
//! resolution, simulated playback, and cascading cleanup on removal.

mod common;

use common::{
    add, add_cmd, add_color, add_video, apply, assert_contiguous, assert_no_dangling, assert_noop,
    assert_rejected, engine, has_event, id, order, reject, sim_engine, slot, tick_ms, tick_us,
    video_source,
};
use openmix_core::{
    AudioControlDelta, CoreCommand, CoreError, DynamicSlot, InputCategory, InputId, InputKind,
    InputSourceConfig, InputState, InputTarget, LayerConfig, LayerSlot, MixId, OutputRoutingSource,
    OverlayChannel, OverlayState, PlaylistEntry, SlotNumber, StingerConfig, StingerSlot,
    StudioEngine, StudioEventKind, Transform2D3D, TransitionKind,
};

fn insert_cmd(id: InputId, title: &str, at: SlotNumber) -> CoreCommand {
    CoreCommand::AddInput {
        id: Some(id),
        title: title.to_owned(),
        short_title: None,
        category: InputCategory::Blue,
        source: video_source("clip.mp4"),
        insert_at: Some(at),
        auto_assign_bus: true,
    }
}

fn duplicate_cmd(source: InputId, new_id: InputId, title: Option<&str>) -> CoreCommand {
    CoreCommand::DuplicateInput {
        source,
        new_id: Some(new_id),
        title: title.map(str::to_owned),
    }
}

fn title_of(engine: &StudioEngine, input: InputId) -> (String, String) {
    let record = engine.state().input_by_id(input).expect("input exists");
    (record.title.clone(), record.short_title.clone())
}

#[test]
fn add_and_insert_keep_slots_contiguous() {
    let mut engine = engine();
    let a = add_video(&mut engine, 1, "A");
    let b = add_video(&mut engine, 2, "B");
    let c = add_video(&mut engine, 3, "C");
    assert_contiguous(engine.state());

    let outcome = apply(&mut engine, insert_cmd(id(4), "D", slot(1)));
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputAdded {
            id: id(4),
            slot: slot(1)
        }
    ));
    assert_eq!(order(engine.state()), vec![id(4), a, b, c]);
    assert_contiguous(engine.state());

    apply(&mut engine, insert_cmd(id(5), "E", slot(3)));
    assert_eq!(order(engine.state()), vec![id(4), a, id(5), b, c]);
    assert_contiguous(engine.state());

    apply(&mut engine, insert_cmd(id(6), "F", slot(6)));
    assert_eq!(order(engine.state()), vec![id(4), a, id(5), b, c, id(6)]);
    assert_contiguous(engine.state());
    assert_eq!(
        engine.state().input_by_id(id(6)).map(|r| r.category),
        Some(InputCategory::Blue)
    );

    assert_rejected(
        &mut engine,
        insert_cmd(id(7), "G", slot(8)),
        &CoreError::SlotOutOfRange { slot: 8, max: 7 },
    );
    // Inserting does not steal the auto-assigned Program / Preview.
    assert_eq!(engine.state().mix(MixId::Main).program, Some(a));
    assert_eq!(engine.state().mix(MixId::Main).preview, Some(b));
}

#[test]
fn duplicate_and_remove_keep_slots_contiguous() {
    let mut engine = engine();
    let a = add_video(&mut engine, 1, "A");
    let b = add_video(&mut engine, 2, "B");
    let c = add_video(&mut engine, 3, "C");
    let transform = Transform2D3D {
        pan_x: 0.5,
        ..Transform2D3D::default()
    };
    apply(
        &mut engine,
        CoreCommand::SetInputTransform { id: a, transform },
    );

    let outcome = apply(&mut engine, duplicate_cmd(a, id(10), None));
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputAdded {
            id: id(10),
            slot: slot(4)
        }
    ));
    assert!(outcome.audio_deltas.iter().any(
        |delta| matches!(delta, AudioControlDelta::InputAdded { id: added, .. } if *added == id(10))
    ));
    let copy = engine
        .state()
        .input_by_id(id(10))
        .expect("duplicate exists");
    assert_eq!(
        (copy.title.as_str(), copy.short_title.as_str()),
        ("A Copy", "A Copy")
    );
    assert_eq!(copy.transform, transform);
    assert_eq!(copy.source, video_source("A.mp4"));
    assert!(!copy.audio.effective_on_air, "the copy is not on Program");

    apply(&mut engine, duplicate_cmd(b, id(11), Some("Alt")));
    assert_eq!(
        title_of(&engine, id(11)),
        ("Alt".to_owned(), "Alt".to_owned())
    );
    apply(&mut engine, duplicate_cmd(c, id(12), Some("   ")));
    assert_eq!(title_of(&engine, id(12)).0, "C Copy");
    assert_eq!(order(engine.state()), vec![a, b, c, id(10), id(11), id(12)]);
    assert_contiguous(engine.state());

    assert_rejected(
        &mut engine,
        duplicate_cmd(a, b, None),
        &CoreError::DuplicateInputId(b),
    );
    assert_rejected(
        &mut engine,
        duplicate_cmd(id(99), id(13), None),
        &CoreError::InputNotFound(id(99)),
    );

    let outcome = apply(&mut engine, CoreCommand::RemoveInput { id: c });
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputRemoved {
            id: c,
            former_slot: slot(3)
        }
    ));
    assert!(
        outcome
            .audio_deltas
            .contains(&AudioControlDelta::InputRemoved { id: c })
    );
    assert_eq!(order(engine.state()), vec![a, b, id(10), id(11), id(12)]);
    assert_contiguous(engine.state());
    assert_rejected(
        &mut engine,
        CoreCommand::RemoveInput { id: c },
        &CoreError::InputNotFound(c),
    );
}

#[test]
fn reorder_moves_forward_backward_and_validates() {
    let mut engine = engine();
    let ids: Vec<InputId> = (1..=5)
        .map(|n| add_video(&mut engine, n, &format!("I{n}")))
        .collect();

    let outcome = apply(
        &mut engine,
        CoreCommand::ReorderInput {
            id: ids[0],
            new_slot: slot(4),
        },
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputReordered {
            id: ids[0],
            from_slot: slot(1),
            to_slot: slot(4)
        }
    ));
    assert_eq!(
        order(engine.state()),
        vec![ids[1], ids[2], ids[3], ids[0], ids[4]]
    );
    assert_contiguous(engine.state());

    apply(
        &mut engine,
        CoreCommand::ReorderInput {
            id: ids[4],
            new_slot: slot(2),
        },
    );
    assert_eq!(
        order(engine.state()),
        vec![ids[1], ids[4], ids[2], ids[3], ids[0]]
    );
    assert_contiguous(engine.state());

    assert_noop(
        &mut engine,
        CoreCommand::ReorderInput {
            id: ids[2],
            new_slot: slot(3),
        },
    );
    assert_rejected(
        &mut engine,
        CoreCommand::ReorderInput {
            id: ids[2],
            new_slot: slot(6),
        },
        &CoreError::SlotOutOfRange { slot: 6, max: 5 },
    );
    assert_rejected(
        &mut engine,
        CoreCommand::ReorderInput {
            id: id(99),
            new_slot: slot(1),
        },
        &CoreError::InputNotFound(id(99)),
    );
}

#[test]
fn input_ids_are_random_v4_and_duplicates_are_rejected() {
    let first = InputId::default();
    let second = InputId::default();
    assert_ne!(first, second);
    assert_eq!(first.0.get_version_num(), 4);
    assert_eq!(InputId::new().0.get_version_num(), 4);

    let mut engine = engine();
    apply(
        &mut engine,
        CoreCommand::AddInput {
            id: None,
            title: "Generated".to_owned(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus: true,
        },
    );
    let generated = engine.state().inputs[0].id;
    assert_eq!(generated.0.get_version_num(), 4);

    assert_rejected(
        &mut engine,
        add_cmd(generated, "Clash", InputSourceConfig::Blank),
        &CoreError::DuplicateInputId(generated),
    );
    assert_eq!(engine.state().inputs.len(), 1);
}

#[test]
fn blank_titles_fall_back_to_slot_names() {
    let mut engine = engine();
    let blank = add(&mut engine, id(1), "   ", InputSourceConfig::Blank);
    assert_eq!(
        title_of(&engine, blank),
        ("Input 1".to_owned(), "Input 1".to_owned())
    );

    let with_short = |n: u128, short: Option<&str>| CoreCommand::AddInput {
        id: Some(id(n)),
        title: "Camera".to_owned(),
        short_title: short.map(str::to_owned),
        category: InputCategory::None,
        source: InputSourceConfig::Blank,
        insert_at: None,
        auto_assign_bus: true,
    };
    apply(&mut engine, with_short(2, Some("  ")));
    assert_eq!(
        title_of(&engine, id(2)),
        ("Camera".to_owned(), "Camera".to_owned())
    );
    apply(&mut engine, with_short(3, Some("CAM")));
    assert_eq!(
        title_of(&engine, id(3)),
        ("Camera".to_owned(), "CAM".to_owned())
    );

    apply(&mut engine, insert_cmd(id(4), "", slot(2)));
    assert_eq!(title_of(&engine, id(4)).0, "Input 2");

    // Renaming uses the input's current slot for the fallback.
    apply(
        &mut engine,
        CoreCommand::RenameInput {
            id: id(3),
            title: " ".to_owned(),
            short_title: None,
        },
    );
    assert_eq!(
        title_of(&engine, id(3)),
        ("Input 4".to_owned(), "Input 4".to_owned())
    );
    apply(
        &mut engine,
        CoreCommand::RenameInput {
            id: id(3),
            title: "News".to_owned(),
            short_title: Some("N".to_owned()),
        },
    );
    assert_eq!(
        title_of(&engine, id(3)),
        ("News".to_owned(), "N".to_owned())
    );
    apply(
        &mut engine,
        CoreCommand::RenameInput {
            id: id(3),
            title: "Desk".to_owned(),
            short_title: Some(String::new()),
        },
    );
    assert_eq!(
        title_of(&engine, id(3)),
        ("Desk".to_owned(), "Desk".to_owned())
    );
    apply(
        &mut engine,
        CoreCommand::SetInputCategory {
            id: id(3),
            category: InputCategory::Pink,
        },
    );
    assert_eq!(
        engine.state().input_by_id(id(3)).map(|r| r.category),
        Some(InputCategory::Pink)
    );
}

fn audio_device(channels: u8) -> InputSourceConfig {
    InputSourceConfig::AudioDevice {
        device_id: "mic-0".to_owned(),
        channels,
        sample_rate_hz: None,
        loopback: false,
        app_audio: None,
    }
}

#[test]
fn audio_device_channels_are_validated_and_live_by_default() {
    let mut engine = engine();
    for channels in [0, 17] {
        assert_rejected(
            &mut engine,
            add_cmd(id(1), "Mic", audio_device(channels)),
            &CoreError::InvalidParameter {
                field: "channels",
                detail: format!("{channels} is not in 1..=16"),
            },
        );
    }
    add_color(&mut engine, 9, "Program");
    add(&mut engine, id(1), "Mono", audio_device(1));
    add(&mut engine, id(2), "Interface", audio_device(16));
    for mic in [id(1), id(2)] {
        let record = engine.state().input_by_id(mic).expect("mic exists");
        assert_eq!(record.kind(), InputKind::AudioDevice);
        assert!(record.audio.has_audio);
        assert!(
            !record.audio.auto_mix,
            "live microphones do not follow video"
        );
        assert_eq!(record.playback.state, InputState::Running);
        assert_eq!(record.playback.duration_ms, 0);
        assert!(
            record.audio.effective_on_air,
            "AFV-off mics are always live"
        );
    }
}

#[test]
fn report_input_audio_capability_is_ephemeral() {
    let mut engine = engine();
    let a = add_video(&mut engine, 1, "A");
    apply(&mut engine, CoreCommand::MarkPresetSaved);
    assert!(
        engine
            .state()
            .input_by_id(a)
            .expect("a")
            .audio
            .effective_on_air
    );

    let outcome = apply(
        &mut engine,
        CoreCommand::ReportInputAudioCapability {
            id: a,
            has_audio: false,
        },
    );
    let record = engine.state().input_by_id(a).expect("a");
    assert!(!record.audio.has_audio);
    assert!(!record.audio.effective_on_air);
    assert!(
        !engine.state().preset_dirty,
        "capability reports never dirty the preset"
    );
    assert!(outcome.events.iter().any(|event| matches!(
        event.kind,
        StudioEventKind::InputAudioChanged { id, effective_on_air: false, .. } if id == a
    )));
    assert!(
        outcome
            .events
            .iter()
            .all(|event| !matches!(event.kind, StudioEventKind::PresetDirtyChanged { .. }))
    );
    assert!(outcome.audio_deltas.iter().any(|delta| matches!(
        delta,
        AudioControlDelta::InputUpdated { id, state } if *id == a && !state.has_audio && !state.effective_on_air
    )));

    assert_noop(
        &mut engine,
        CoreCommand::ReportInputAudioCapability {
            id: a,
            has_audio: false,
        },
    );
    apply(
        &mut engine,
        CoreCommand::ReportInputAudioCapability {
            id: a,
            has_audio: true,
        },
    );
    assert!(
        engine
            .state()
            .input_by_id(a)
            .expect("a")
            .audio
            .effective_on_air
    );
    assert_rejected(
        &mut engine,
        CoreCommand::ReportInputAudioCapability {
            id: id(9),
            has_audio: true,
        },
        &CoreError::InputNotFound(id(9)),
    );
}

fn playlist() -> InputSourceConfig {
    let entry = |n: u64| PlaylistEntry {
        path: format!("item{n}.mp4"),
        title: format!("Item {n}"),
        duration_ms: n * 1000,
    };
    InputSourceConfig::Playlist {
        items: vec![entry(1), entry(2), entry(3)],
        shuffle: false,
    }
}

#[test]
fn select_playlist_item_validates_kind_and_index() {
    let mut engine = engine();
    let list = add(&mut engine, id(1), "List", playlist());
    let clip = add_video(&mut engine, 2, "Clip");
    let record = engine.state().input_by_id(list).expect("playlist");
    assert_eq!(record.playback.active_playlist_index, Some(0));
    assert_eq!(record.playback.duration_ms, 1000);
    assert_eq!(record.playback.state, InputState::Paused);
    apply(&mut engine, CoreCommand::MarkPresetSaved);

    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: list,
            position_ms: 500,
        },
    );
    let outcome = apply(
        &mut engine,
        CoreCommand::SelectPlaylistItem { id: list, index: 2 },
    );
    let playback = &engine.state().input_by_id(list).expect("playlist").playback;
    assert_eq!(playback.active_playlist_index, Some(2));
    assert_eq!(playback.duration_ms, 3000);
    assert_eq!(playback.position_ms, 0);
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputUpdated { id: list }
    ));
    assert!(!engine.state().preset_dirty);

    assert_rejected(
        &mut engine,
        CoreCommand::SelectPlaylistItem { id: list, index: 3 },
        &CoreError::InvalidParameter {
            field: "index",
            detail: "3 is out of bounds for 3 playlist items".to_owned(),
        },
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SelectPlaylistItem { id: clip, index: 0 },
        &CoreError::NotAPlaylistInput(clip),
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SelectPlaylistItem {
            id: id(9),
            index: 0,
        },
        &CoreError::InputNotFound(id(9)),
    );
}

fn titled(engine: &mut StudioEngine, n: u128, title: &str, short: &str) -> InputId {
    apply(
        engine,
        CoreCommand::AddInput {
            id: Some(id(n)),
            title: title.to_owned(),
            short_title: Some(short.to_owned()),
            category: InputCategory::None,
            source: InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus: true,
        },
    );
    id(n)
}

#[test]
fn resolve_input_ref_follows_six_step_priority() {
    let mut engine = engine();
    let cam = titled(&mut engine, 1, "Camera", "Cam");
    let lower = titled(&mut engine, 2, "camera", "cam lower");
    let two = titled(&mut engine, 3, "2", "two");
    let answer = titled(&mut engine, 4, "42", "answer");
    let dup_short = titled(&mut engine, 5, "Other", "Cam");
    let state = engine.state();

    assert_eq!(state.resolve_input_ref("", MixId::Main), Some(lower));
    assert_eq!(state.resolve_input_ref("0", MixId::Main), Some(lower));
    assert_eq!(state.resolve_input_ref("-1", MixId::Main), Some(cam));
    assert_eq!(
        state.resolve_input_ref(&two.to_string(), MixId::Main),
        Some(two)
    );
    assert_eq!(
        state.resolve_input_ref(&id(77).to_string(), MixId::Main),
        None
    );
    assert_eq!(
        state.resolve_input_ref("2", MixId::Main),
        Some(lower),
        "slot beats title"
    );
    assert_eq!(
        state.resolve_input_ref("42", MixId::Main),
        Some(answer),
        "no slot 42 -> title"
    );
    assert_eq!(
        state.resolve_input_ref("camera", MixId::Main),
        Some(lower),
        "exact beats folded"
    );
    assert_eq!(
        state.resolve_input_ref("Cam", MixId::Main),
        Some(cam),
        "lowest slot wins"
    );
    assert_eq!(
        state.resolve_input_ref("CAMERA", MixId::Main),
        Some(cam),
        "folded, lowest slot"
    );
    assert_eq!(
        state.resolve_input_ref("OTHER", MixId::Main),
        Some(dup_short)
    );
    assert_eq!(state.resolve_input_ref("unknown", MixId::Main), None);
    assert_eq!(state.resolve_input_ref("", MixId::Mix2), None);
    assert_eq!(state.resolve_input_ref("-1", MixId::Mix2), None);

    apply(
        &mut engine,
        CoreCommand::SetPreview {
            mix: MixId::Mix2,
            input: two,
        },
    );
    apply(
        &mut engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix2,
            input: answer,
        },
    );
    let state = engine.state();
    assert_eq!(state.resolve_input_ref("0", MixId::Mix2), Some(two));
    assert_eq!(state.resolve_input_ref("-1", MixId::Mix2), Some(answer));
}

#[test]
fn resolve_target_covers_every_variant() {
    let mut engine = engine();
    let cam = titled(&mut engine, 1, "Camera", "Cam");
    let wide = titled(&mut engine, 2, "Wide", "W");
    apply(
        &mut engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot1,
            input: Some(wide),
        },
    );
    let state = engine.state();
    let main = MixId::Main;
    assert_eq!(state.resolve_target(&InputTarget::Id(cam), main), Some(cam));
    assert_eq!(state.resolve_target(&InputTarget::Id(id(9)), main), None);
    assert_eq!(
        state.resolve_target(&InputTarget::Slot(slot(2)), main),
        Some(wide)
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Slot(slot(3)), main),
        None
    );
    assert_eq!(state.resolve_target(&InputTarget::Active, main), Some(cam));
    assert_eq!(
        state.resolve_target(&InputTarget::Preview, main),
        Some(wide)
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Active, MixId::Mix3),
        None
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Title("cam".to_owned()), main),
        Some(cam)
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Title("W".to_owned()), main),
        Some(wide)
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Title("none".to_owned()), main),
        None
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Dynamic(DynamicSlot::Slot1), main),
        Some(wide)
    );
    assert_eq!(
        state.resolve_target(&InputTarget::Dynamic(DynamicSlot::Slot2), main),
        None
    );
}

fn sim_video(engine: &mut StudioEngine, duration_ms: u64) -> InputId {
    add_color(engine, 100, "Black");
    let clip = add_video(engine, 1, "Clip");
    apply(
        engine,
        CoreCommand::ReportInputPlayback {
            id: clip,
            state: InputState::Paused,
            position_ms: 0,
            duration_ms,
        },
    );
    clip
}

fn playback(engine: &StudioEngine, input: InputId) -> (InputState, u64) {
    let record = engine.state().input_by_id(input).expect("input exists");
    (record.playback.state, record.playback.position_ms)
}

#[test]
fn simulated_playback_completes_or_loops() {
    let mut engine = sim_engine();
    let clip = sim_video(&mut engine, 1000);
    tick_ms(&mut engine, 100);
    assert_eq!(
        playback(&engine, clip),
        (InputState::Paused, 0),
        "paused media does not advance"
    );

    apply(&mut engine, CoreCommand::PlayInput { id: clip });
    tick_ms(&mut engine, 400);
    assert_eq!(playback(&engine, clip), (InputState::Running, 400));
    let outcome = tick_ms(&mut engine, 700);
    assert_eq!(playback(&engine, clip), (InputState::Completed, 1000));
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputPlaybackCompleted { id: clip }
    ));

    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 300,
        },
    );
    assert_eq!(
        playback(&engine, clip),
        (InputState::Paused, 300),
        "seeking a completed input pauses it"
    );
    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 5000,
        },
    );
    assert_eq!(
        playback(&engine, clip),
        (InputState::Paused, 1000),
        "seek clamps to the end"
    );

    apply(
        &mut engine,
        CoreCommand::SetInputLoop {
            id: clip,
            enabled: true,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 900,
        },
    );
    apply(&mut engine, CoreCommand::PlayInput { id: clip });
    let outcome = tick_ms(&mut engine, 150);
    assert_eq!(
        playback(&engine, clip),
        (InputState::Running, 0),
        "loop wraps to the in-point"
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputPlaybackStateChanged {
            id: clip,
            state: InputState::Running,
            position_ms: 0
        }
    ));
    assert!(!has_event(
        &outcome,
        &StudioEventKind::InputPlaybackCompleted { id: clip }
    ));

    // Overshooting the end inside one tick still wraps exactly to the in-point.
    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 990,
        },
    );
    tick_ms(&mut engine, 25);
    assert_eq!(playback(&engine, clip), (InputState::Running, 0));
    apply(&mut engine, CoreCommand::PauseInput { id: clip });
    assert_eq!(playback(&engine, clip).0, InputState::Paused);
    apply(&mut engine, CoreCommand::PlayPauseInput { id: clip });
    assert_eq!(playback(&engine, clip).0, InputState::Running);
}

#[test]
fn mark_points_are_validated_and_clamp_playback() {
    let mut engine = sim_engine();
    let clip = sim_video(&mut engine, 1000);
    for (mark_in, mark_out) in [(500, 500), (500, 400)] {
        assert_rejected(
            &mut engine,
            CoreCommand::SetInputMarkPoints {
                id: clip,
                mark_in_ms: Some(mark_in),
                mark_out_ms: Some(mark_out),
            },
            &CoreError::InvalidParameter {
                field: "mark_out_ms",
                detail: format!("mark_out_ms {mark_out} must be > mark_in_ms {mark_in}"),
            },
        );
    }
    apply(
        &mut engine,
        CoreCommand::SetInputMarkPoints {
            id: clip,
            mark_in_ms: Some(200),
            mark_out_ms: Some(800),
        },
    );
    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 50,
        },
    );
    assert_eq!(playback(&engine, clip).1, 50);
    apply(&mut engine, CoreCommand::RestartInput { id: clip });
    assert_eq!(
        playback(&engine, clip),
        (InputState::Paused, 200),
        "restart seeks to mark_in"
    );

    apply(&mut engine, CoreCommand::PlayInput { id: clip });
    tick_ms(&mut engine, 700);
    assert_eq!(
        playback(&engine, clip),
        (InputState::Completed, 800),
        "clamped at mark_out"
    );
    apply(&mut engine, CoreCommand::PlayInput { id: clip });
    assert_eq!(
        playback(&engine, clip),
        (InputState::Running, 200),
        "replay restarts at mark_in"
    );

    apply(
        &mut engine,
        CoreCommand::SetInputLoop {
            id: clip,
            enabled: true,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 790,
        },
    );
    tick_ms(&mut engine, 30);
    assert_eq!(
        playback(&engine, clip),
        (InputState::Running, 200),
        "loop wraps to mark_in"
    );
    apply(
        &mut engine,
        CoreCommand::SeekInput {
            id: clip,
            position_ms: 950,
        },
    );
    assert_eq!(playback(&engine, clip).1, 800, "seek clamps to mark_out");
}

#[test]
fn playback_rate_is_bounded_and_scales_advancement() {
    let mut engine = sim_engine();
    let clip = sim_video(&mut engine, 60_000);
    for rate in [0.05, 4.5] {
        let err = reject(
            &mut engine,
            CoreCommand::SetInputPlaybackRate { id: clip, rate },
        );
        assert!(matches!(
            err,
            CoreError::InvalidParameter {
                field: "playback_rate",
                ..
            }
        ));
    }
    for rate in [f32::NAN, f32::INFINITY] {
        assert_rejected(
            &mut engine,
            CoreCommand::SetInputPlaybackRate { id: clip, rate },
            &CoreError::NonFiniteFloat {
                field: "playback_rate",
            },
        );
    }
    apply(
        &mut engine,
        CoreCommand::SetInputPlaybackRate {
            id: clip,
            rate: 0.1,
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputPlaybackRate {
            id: clip,
            rate: 4.0,
        },
    );

    apply(
        &mut engine,
        CoreCommand::SetInputPlaybackRate {
            id: clip,
            rate: 2.0,
        },
    );
    apply(&mut engine, CoreCommand::PlayInput { id: clip });
    tick_ms(&mut engine, 100);
    assert_eq!(playback(&engine, clip).1, 200, "2x advances twice as fast");

    apply(
        &mut engine,
        CoreCommand::SetInputPlaybackRate {
            id: clip,
            rate: 0.5,
        },
    );
    tick_ms(&mut engine, 100);
    assert_eq!(playback(&engine, clip).1, 250);

    apply(
        &mut engine,
        CoreCommand::SetInputPlaybackRate {
            id: clip,
            rate: 1.0,
        },
    );
    for _ in 0..3 {
        tick_us(&mut engine, 16_667);
    }
    assert_eq!(
        playback(&engine, clip).1,
        300,
        "sub-millisecond media time is accumulated"
    );
}

/// Points the stinger, ISO recorder, fullscreen outputs, and dynamic slots at `x` (and `w`).
fn reference_from_outputs(engine: &mut StudioEngine, x: InputId, w: InputId) {
    apply(
        engine,
        CoreCommand::ConfigureStinger {
            config: StingerConfig {
                input_id: Some(x),
                ..StingerConfig::new(StingerSlot::Stinger1)
            },
        },
    );
    apply(
        engine,
        CoreCommand::SetIsoRecorderInputs { inputs: vec![x, w] },
    );
    for output_index in [1, 2] {
        apply(
            engine,
            CoreCommand::SetFullscreenSource {
                output_index,
                source: OutputRoutingSource::Input(x),
            },
        );
    }
    apply(
        engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot1,
            input: Some(x),
        },
    );
    apply(
        engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot3,
            input: Some(w),
        },
    );
}

/// Builds a studio where `x` is referenced from every place that can hold an input id.
fn studio_referencing(engine: &mut StudioEngine) -> [InputId; 5] {
    let x = add_video(engine, 1, "X");
    let y = add_video(engine, 2, "Y");
    let parent = add_color(engine, 3, "Parent");
    let virt = add(
        engine,
        id(4),
        "Virtual",
        InputSourceConfig::Virtual { source_input: x },
    );
    let w = add_color(engine, 5, "W");
    let layer = |source| Some(LayerConfig::new(source));
    apply(
        engine,
        CoreCommand::SetLayer {
            parent,
            layer_slot: LayerSlot::L1,
            layer: layer(x),
        },
    );
    apply(
        engine,
        CoreCommand::SetLayer {
            parent,
            layer_slot: LayerSlot::L2,
            layer: layer(y),
        },
    );
    apply(
        engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix2,
            input: x,
        },
    );
    apply(
        engine,
        CoreCommand::SetPreview {
            mix: MixId::Mix2,
            input: w,
        },
    );
    apply(
        engine,
        CoreCommand::CutDirect {
            mix: MixId::Mix3,
            input: w,
        },
    );
    apply(
        engine,
        CoreCommand::SetPreview {
            mix: MixId::Mix3,
            input: x,
        },
    );
    // Ch1 shows `x`; Ch2 fades `w` out with `x` pending; Ch3 only remembers `x`.
    for (channel, input) in [
        (OverlayChannel::Channel1, x),
        (OverlayChannel::Channel2, w),
        (OverlayChannel::Channel2, x),
        (OverlayChannel::Channel3, x),
    ] {
        apply(engine, CoreCommand::OverlayIn { channel, input });
    }
    apply(
        engine,
        CoreCommand::OverlayOff {
            channel: OverlayChannel::Channel3,
        },
    );
    reference_from_outputs(engine, x, w);
    for mix in [MixId::Main, MixId::Mix3] {
        apply(
            engine,
            CoreCommand::StartTransition {
                mix,
                kind: TransitionKind::Fade,
                duration_ms: Some(1000),
                target_input: None,
            },
        );
    }
    [x, y, parent, virt, w]
}

#[test]
fn removing_an_input_cascades_through_every_reference() {
    let mut engine = engine();
    let [x, y, parent, virt, w] = studio_referencing(&mut engine);
    let overlay2 = engine.state().overlay(OverlayChannel::Channel2).clone();
    assert_eq!(
        (overlay2.state, overlay2.pending_input),
        (OverlayState::TransitionOut, Some(x))
    );

    let outcome = apply(&mut engine, CoreCommand::RemoveInput { id: x });
    for kind in [
        StudioEventKind::TransitionCancelled { mix: MixId::Main },
        StudioEventKind::TransitionCancelled { mix: MixId::Mix3 },
        StudioEventKind::InputUpdated { id: parent },
        StudioEventKind::InputUpdated { id: virt },
        StudioEventKind::DynamicSlotChanged {
            dynamic_slot: DynamicSlot::Slot1,
        },
        StudioEventKind::InputRemoved {
            id: x,
            former_slot: slot(1),
        },
    ] {
        assert!(has_event(&outcome, &kind), "missing {kind:?}");
    }
    let state = engine.state();
    let main = state.mix(MixId::Main);
    assert_eq!(
        (main.program, main.preview, main.active_transition.is_none()),
        (None, Some(y), true)
    );
    let mix2 = state.mix(MixId::Mix2);
    assert_eq!((mix2.program, mix2.preview), (None, Some(w)));
    let mix3 = state.mix(MixId::Mix3);
    assert_eq!(
        (mix3.program, mix3.preview, mix3.active_transition.is_none()),
        (Some(w), None, true)
    );
    let overlay1 = state.overlay(OverlayChannel::Channel1);
    assert_eq!((overlay1.state, overlay1.input), (OverlayState::Off, None));
    let overlay2 = state.overlay(OverlayChannel::Channel2);
    assert_eq!((overlay2.input, overlay2.pending_input), (Some(w), None));
    assert_eq!(state.overlay(OverlayChannel::Channel3).last_input, None);
    assert_eq!(
        state.transitions.stinger(StingerSlot::Stinger1).input_id,
        None
    );
    assert_eq!(state.outputs.iso_recorder.selected_inputs, vec![w]);
    assert_eq!(
        state.outputs.fullscreen.source_1,
        OutputRoutingSource::Program
    );
    assert_eq!(
        state.outputs.fullscreen.source_2,
        OutputRoutingSource::Program
    );
    assert_eq!(state.dynamic_slots.inputs, [None, None, Some(w), None]);
    let parent_record = state.input_by_id(parent).expect("parent");
    assert!(parent_record.layers.get(LayerSlot::L1).is_none());
    assert_eq!(
        parent_record.layers.get(LayerSlot::L2).map(|l| l.source),
        Some(y)
    );
    assert_eq!(
        state.input_by_id(virt).map(|r| r.source.clone()),
        Some(InputSourceConfig::Blank)
    );
    assert_contiguous(state);
    assert_no_dangling(state);
}
