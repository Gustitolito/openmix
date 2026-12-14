mod common;
use common::{add, add_cmd, add_color, apply, engine, id, reject, tick_ms};
use openmix_core::{
    CoreCommand as C, InputSourceConfig as Source, MixId, PresetFormat, ReplayChannel::A,
    ReplayConfig, ReplayInputConfig, ReplayPreset, ReplayRuntimeStatus, ReplayStorageMode,
    StingerConfig, StingerSlot, StudioEngine, TransitionKind, deserialize_preset, serialize_preset,
};
fn setup() -> StudioEngine {
    let mut s = engine();
    let live = add_color(&mut s, 1, "Live");
    add(
        &mut s,
        id(2),
        "Replay",
        Source::Replay(ReplayInputConfig::default()),
    );
    apply(
        &mut s,
        C::CutDirect {
            mix: MixId::Main,
            input: live,
        },
    );
    apply(
        &mut s,
        C::SetReplayConfig {
            config: ReplayConfig {
                camera_inputs: [Some(live), None, None, None],
                transition_in: TransitionKind::Cut,
                transition_out: TransitionKind::Cut,
                ..ReplayConfig::default()
            },
        },
    );
    s
}
fn report(s: &mut StudioEngine, done: bool) {
    apply(
        s,
        C::ReportReplayRuntime {
            status: ReplayRuntimeStatus {
                buffer_start_ms: 1000,
                buffer_end_ms: 12000,
                captured_frames: [300, 0, 0, 0],
                ..ReplayRuntimeStatus::default()
            },
            channel_positions_ms: [12000, 0],
            channel_completed: [done, false],
        },
    );
}
fn mark(s: &mut StudioEngine) {
    apply(
        s,
        C::ReplayMarkLastSeconds {
            seconds: 5,
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
    );
}
fn report_pinned(s: &mut StudioEngine) {
    apply(
        s,
        C::ReportReplayRuntime {
            status: ReplayRuntimeStatus {
                buffer_start_ms: 7_017,
                rolling_start_ms: 305_000,
                buffer_end_ms: 365_000,
                captured_frames: [500, 0, 0, 0],
                ..ReplayRuntimeStatus::default()
            },
            channel_positions_ms: [365_000; 2],
            channel_completed: [false; 2],
        },
    );
}
#[test]
fn new_marks_stay_in_the_rolling_window() {
    let mut s = setup();
    report(&mut s, false);
    mark(&mut s);
    apply(
        &mut s,
        C::ReplayMarkIn {
            at_ms: Some(11_000),
        },
    );
    report_pinned(&mut s);
    assert_eq!(s.state().replay.runtime.rolling_duration_ms(), 60_000);
    reject(
        &mut s,
        C::ReplayMarkOut {
            at_ms: None,
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
    );
    reject(
        &mut s,
        C::ReplayMarkIn {
            at_ms: Some(304_999),
        },
    );
    apply(
        &mut s,
        C::ReplayMarkIn {
            at_ms: Some(305_000),
        },
    );
    apply(
        &mut s,
        C::ReplayMarkLastSeconds {
            seconds: 120,
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
    );
    assert_eq!(s.state().replay.events[1].mark_in_ms, 305_000);
    apply(
        &mut s,
        C::ReplayChannelSeek {
            channel: A,
            position_ms: 9_000,
        },
    );
    assert_eq!(s.state().replay.channels[0].position_ms, 305_000);
}

#[test]
fn old_highlights_remain_editable_and_seekable() {
    let mut s = setup();
    report(&mut s, false);
    mark(&mut s);
    let id = s.state().replay.events[0].id;
    report_pinned(&mut s);
    apply(
        &mut s,
        C::ReplayPlayEvent {
            channel: A,
            event_id: id,
            camera: None,
            speed: None,
            to_air: false,
        },
    );
    assert_eq!(s.state().replay.channels[0].position_ms, 7_000);
    apply(
        &mut s,
        C::UpdateReplayEvent {
            id,
            name: Some("Goal".into()),
            bank: None,
            mark_in_ms: Some(8_000),
            mark_out_ms: None,
            default_camera: None,
            speed: Some(0.75),
            favorite: None,
        },
    );
    apply(
        &mut s,
        C::ReplayPlayEvent {
            channel: A,
            event_id: id,
            camera: None,
            speed: None,
            to_air: false,
        },
    );
    assert_eq!(s.state().replay.events[0].name, "Goal");
    assert_eq!(
        s.state().replay.channels[0].speed.to_bits(),
        0.75_f32.to_bits()
    );
    apply(
        &mut s,
        C::ReplayChannelSeek {
            channel: A,
            position_ms: 100_000,
        },
    );
    assert_eq!(s.state().replay.channels[0].position_ms, 12_000);
    apply(
        &mut s,
        C::ReplayChannelJumpRelative {
            channel: A,
            delta_ms: -10_000,
        },
    );
    assert_eq!(s.state().replay.channels[0].position_ms, 8_000);
    apply(
        &mut s,
        C::ReplayPlayBank {
            channel: A,
            bank: 0,
            to_air: false,
        },
    );
    assert_eq!(s.state().replay.channels[0].active_event_id, Some(id));
}

#[test]
fn validation_and_references() {
    let mut s = setup();
    reject(
        &mut s,
        add_cmd(
            id(3),
            "duplicate",
            Source::Replay(ReplayInputConfig::default()),
        ),
    );
    for camera in [1, 2, 99] {
        let mut config = s.state().replay.config.clone();
        config.camera_inputs[1] = Some(id(camera));
        reject(&mut s, C::SetReplayConfig { config });
    }
    let mut config = s.state().replay.config.clone();
    config.storage_mode = ReplayStorageMode::Disk;
    apply(&mut s, C::SetReplayConfig { config });
    reject(&mut s, C::SetReplayRecording { active: true });
    for speed in [0.09, 1.01, f32::NAN, f32::INFINITY] {
        assert!(
            ReplayConfig {
                default_speed: speed,
                ..ReplayConfig::default()
            }
            .validate()
            .is_err()
        );
    }
    reject(&mut s, C::SelectReplayBank { bank: 8 });
    apply(&mut s, C::ReplayTransitionToAir { channel: A });
    assert_eq!(s.state().replay.return_input_id, Some(id(1)));
    apply(&mut s, C::RemoveInput { id: id(1) });
    assert_eq!(s.state().replay.return_input_id, None);
    assert_eq!(s.state().replay.config.camera_inputs, [None; 4]);
}
#[test]
fn schema_one_before_replay_and_persisted_subset() {
    let mut s = setup();
    report(&mut s, false);
    mark(&mut s);
    apply(&mut s, C::SetReplayRecording { active: true });
    apply(&mut s, C::SelectReplayBank { bank: 3 });
    let preset = s.export_preset("demo", "");
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let raw = serialize_preset(&preset, format).unwrap();
        let loaded = deserialize_preset(&raw, format).unwrap();
        assert_eq!(loaded, preset);
        let mut fresh = engine();
        apply(
            &mut fresh,
            C::LoadPreset {
                preset: Box::new(loaded),
            },
        );
        assert!(!fresh.state().replay.recording);
        assert_eq!(fresh.state().replay.events, vec![]);
        assert_eq!(fresh.state().replay.selected_bank, 3);
    }
    let legacy = engine().export_preset("legacy", "");
    let mut json = serde_json::to_value(&legacy).unwrap();
    json.as_object_mut().unwrap().remove("replay");
    let mut toml = toml::Value::try_from(&legacy).unwrap();
    toml.as_table_mut().unwrap().remove("replay");
    for (raw, format) in [
        (json.to_string(), PresetFormat::Json),
        (toml::to_string(&toml).unwrap(), PresetFormat::Toml),
    ] {
        assert_eq!(
            deserialize_preset(&raw, format).unwrap().replay,
            ReplayPreset::default()
        );
    }
}
#[test]
fn marks_edits_playlist_and_auto_return() {
    let mut s = setup();
    apply(&mut s, C::MarkPresetSaved);
    report(&mut s, false);
    apply(&mut s, C::ReplayMarkIn { at_ms: Some(2000) });
    reject(
        &mut s,
        C::ReplayMarkOut {
            at_ms: Some(1900),
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
    );
    apply(
        &mut s,
        C::ReplayMarkOut {
            at_ms: Some(4000),
            name: None,
            bank: None,
            camera: None,
            speed: None,
        },
    );
    mark(&mut s);
    let first = s.state().replay.events[0].id;
    apply(
        &mut s,
        C::UpdateReplayEvent {
            id: first,
            name: Some("Goal".into()),
            bank: None,
            mark_in_ms: Some(2100),
            mark_out_ms: None,
            default_camera: None,
            speed: Some(0.25),
            favorite: Some(true),
        },
    );
    apply(
        &mut s,
        C::ReorderReplayEvent {
            id: first,
            target_index_in_bank: 1,
        },
    );
    assert!(s.state().replay.events[1].favorite);
    apply(
        &mut s,
        C::ReplayPlayBank {
            channel: A,
            bank: 0,
            to_air: true,
        },
    );
    assert_eq!(s.state().mix(MixId::Main).program, Some(id(2)));
    assert_eq!(s.state().replay.channels[0].position_ms, 7000);
    apply(&mut s, C::MarkPresetSaved);
    report(&mut s, true);
    let c = &s.state().replay.channels[0];
    assert_eq!(c.active_event_id, Some(first));
    assert_eq!(c.position_ms, 2100);
    assert_eq!(c.active_playlist_index, 1);
    report(&mut s, true);
    assert_eq!(s.state().mix(MixId::Main).program, Some(id(1)));
    assert!(!s.state().replay.channels[0].playing);
    assert!(!s.state().preset_dirty);
    apply(&mut s, C::RemoveReplayEvent { id: first });
    apply(&mut s, C::ClearReplayBank { bank: 0 });
    assert_eq!(s.state().replay.events, vec![]);
}
#[test]
fn stinger_duration_and_manual_override() {
    for (slot, kind) in StingerSlot::ALL.into_iter().zip([
        TransitionKind::Stinger1,
        TransitionKind::Stinger2,
        TransitionKind::Stinger3,
        TransitionKind::Stinger4,
    ]) {
        let mut s = setup();
        let graphic = add_color(&mut s, 3, "Graphic");
        apply(
            &mut s,
            C::ConfigureStinger {
                config: StingerConfig {
                    slot,
                    input_id: Some(graphic),
                    duration_ms: 820,
                    cut_point: 0.5,
                },
            },
        );
        let mut config = s.state().replay.config.clone();
        config.transition_in = kind;
        config.transition_in_ms = 0;
        config.transition_out = kind;
        config.transition_out_ms = 360;
        apply(&mut s, C::SetReplayConfig { config });
        report(&mut s, false);
        mark(&mut s);
        apply(
            &mut s,
            C::ReplayPlayLastEvent {
                channel: A,
                camera: None,
                speed: None,
                to_air: true,
            },
        );
        assert_eq!(
            s.state()
                .mix(MixId::Main)
                .active_transition
                .as_ref()
                .unwrap()
                .duration_ms,
            820
        );
        tick_ms(&mut s, 820);
        report(&mut s, true);
        assert_eq!(
            s.state()
                .mix(MixId::Main)
                .active_transition
                .as_ref()
                .unwrap()
                .duration_ms,
            360
        );
        tick_ms(&mut s, 360);
        assert_eq!(s.state().mix(MixId::Main).program, Some(id(1)));
    }
}

#[test]
fn transport_keeps_angles_in_sync_and_rejects_invalid_requests() {
    let mut s = setup();
    report(&mut s, false);
    apply(
        &mut s,
        C::ReplayChannelSeek {
            channel: A,
            position_ms: 2500,
        },
    );
    apply(
        &mut s,
        C::ReplayChannelJumpRelative {
            channel: A,
            delta_ms: -10000,
        },
    );
    assert_eq!(s.state().replay.channels[0].position_ms, 1000);
    apply(
        &mut s,
        C::ReplayChannelStepFrames {
            channel: A,
            delta_frames: -1,
        },
    );
    let seq = s.state().replay.channels[0].transport_seq;
    apply(
        &mut s,
        C::ReplayChannelSelectCamera {
            channel: A,
            camera: 1,
        },
    );
    assert_eq!(seq, s.state().replay.channels[0].transport_seq);
    assert_eq!(s.state().replay.channels[0].pending_step_frames, -1);
    reject(
        &mut s,
        C::ReplayChannelSelectCamera {
            channel: A,
            camera: 4,
        },
    );
    reject(
        &mut s,
        C::ReplayChannelSetSpeed {
            channel: A,
            speed: 1.2,
        },
    );
    apply(&mut s, C::ReplayChannelTogglePlayPause { channel: A });
    assert!(s.state().replay.channels[0].playing);
    apply(&mut s, C::ReplayChannelGoLive { channel: A });
    assert!(s.state().replay.channels[0].live_follow);
    assert_eq!(s.state().replay.channels[0].position_ms, 12000);
}
