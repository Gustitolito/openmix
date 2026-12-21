use openmix_core::{
    AudioControlDelta, ConfigHistorySummary, CoreCommand as C, CoreError, InputCategory, InputId,
    InputSourceConfig, MAX_UNDO_DEPTH, MixId, OverlayChannel, ProductionSettings, ReplayChannel,
    ReplayConfig, StudioEngine, StudioEventKind,
};

fn add(engine: &mut StudioEngine, title: &str, auto_assign_bus: bool) -> InputId {
    let id = InputId::new();
    engine
        .apply(C::AddInput {
            id: Some(id),
            title: title.into(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus,
        })
        .unwrap();
    id
}

fn rename(id: InputId, title: &str) -> C {
    C::RenameInput {
        id,
        title: title.into(),
        short_title: None,
    }
}

#[test]
fn allowlist_excludes_transport_and_irreversible_operations() {
    let id = InputId::new();
    for command in [
        rename(id, "Camera"),
        C::RemoveInput { id },
        C::SetInputVolume { id, volume: 0.5 },
        C::SetReplayConfig {
            config: ReplayConfig::default(),
        },
    ] {
        assert!(command.is_undoable_config_command(), "{command:?}");
    }
    for command in [
        C::Cut { mix: MixId::Main },
        C::QuickPlay {
            mix: MixId::Main,
            input: id,
        },
        C::PlayInput { id },
        C::OverlayOut {
            channel: OverlayChannel::Channel1,
        },
        C::SetStreaming {
            channel: None,
            active: true,
        },
        C::SetRecording { active: false },
        C::SetRecordingPaused { paused: true },
        C::SetIsoRecorder { active: true },
        C::SetReplayRecording { active: true },
        C::ReplayMarkIn { at_ms: None },
        C::ReplaySetQuadView {
            channel: ReplayChannel::A,
            enabled: true,
        },
        C::RundownGo,
        C::RundownStop,
        C::Tick { dt_us: 16_667 },
        C::Undo,
        C::Redo,
    ] {
        assert!(!command.is_undoable_config_command(), "{command:?}");
    }
}

#[test]
fn history_preserves_live_switcher_outputs_and_clocks_and_returns_to_saved_config() {
    let mut engine = StudioEngine::new(ProductionSettings::default());
    let id = add(&mut engine, "Camera", true);
    engine
        .apply(C::OverlayIn {
            channel: OverlayChannel::Channel1,
            input: id,
        })
        .unwrap();
    engine.apply(C::SetRecording { active: true }).unwrap();
    engine
        .apply(C::SeekInput {
            id,
            position_ms: 240,
        })
        .unwrap();
    engine
        .apply(C::ReplaySetQuadView {
            channel: ReplayChannel::B,
            enabled: true,
        })
        .unwrap();
    engine.apply(C::MarkPresetSaved).unwrap();
    engine.apply(rename(id, "Angle")).unwrap();
    engine.tick(std::time::Duration::from_millis(240));
    let live = engine.snapshot();
    let result = engine.apply(C::Undo).unwrap();
    let state = engine.state();
    assert_eq!(state.input_by_id(id).unwrap().title, "Camera");
    assert_eq!(
        state.input_by_id(id).unwrap().playback,
        live.input_by_id(id).unwrap().playback
    );
    assert_eq!(state.mixes, live.mixes);
    assert_eq!(state.overlays, live.overlays);
    assert_eq!(state.outputs, live.outputs);
    assert_eq!(state.replay, live.replay);
    assert_eq!(state.clock_us, live.clock_us);
    assert!(!state.preset_dirty);
    assert!(state.history.can_redo);
    assert!(matches!(
        result.audio_deltas.as_slice(),
        [AudioControlDelta::FullSync(_)]
    ));
    assert!(result.events.iter().any(|event| matches!(
        event.kind,
        StudioEventKind::ConfigHistoryApplied { undo: true, .. }
    )));
    engine.apply(C::Redo).unwrap();
    assert_eq!(engine.state().input_by_id(id).unwrap().title, "Angle");
    assert!(engine.state().preset_dirty);
}

#[test]
fn protected_routes_reject_undo_and_redo_atomically() {
    let mut engine = StudioEngine::new(ProductionSettings::default());
    add(&mut engine, "Program", true);
    let snapshot = engine.snapshot();
    assert!(matches!(engine.apply(C::Undo), Err(CoreError::Conflict(_))));
    assert_eq!(engine.snapshot(), snapshot);

    let other = add(&mut engine, "Camera", false);
    engine.apply(C::RemoveInput { id: other }).unwrap();
    engine.apply(C::Undo).unwrap();
    engine
        .apply(C::SetIsoRecorderInputs {
            inputs: vec![other],
        })
        .unwrap();
    engine.apply(C::SetIsoRecorder { active: true }).unwrap();
    let snapshot = engine.snapshot();
    assert!(matches!(engine.apply(C::Undo), Err(CoreError::Conflict(_))));
    assert_eq!(engine.snapshot(), snapshot);

    engine.apply(C::SetIsoRecorder { active: false }).unwrap();
    engine.apply(C::RemoveInput { id: other }).unwrap();
    engine.apply(C::Undo).unwrap();
    engine
        .apply(C::OverlayIn {
            channel: OverlayChannel::Channel2,
            input: other,
        })
        .unwrap();
    let snapshot = engine.snapshot();
    assert!(matches!(engine.apply(C::Redo), Err(CoreError::Conflict(_))));
    assert_eq!(engine.snapshot(), snapshot);
}

#[test]
fn history_is_bounded_and_scoped_to_the_session() {
    let mut engine = StudioEngine::new(ProductionSettings::default());
    let id = add(&mut engine, "Camera", false);
    for index in 0..MAX_UNDO_DEPTH + 5 {
        engine
            .apply(rename(id, &format!("Camera {index}")))
            .unwrap();
    }
    assert_eq!(engine.state().history.undo_depth, MAX_UNDO_DEPTH);
    engine.apply(C::Undo).unwrap();
    assert!(engine.state().history.can_redo);
    engine.apply(rename(id, "Branch")).unwrap();
    assert!(!engine.state().history.can_redo);

    let preset = engine.export_preset("Current", "");
    assert!(
        serde_json::to_value(&preset)
            .unwrap()
            .get("history")
            .is_none()
    );
    engine
        .apply(C::LoadPreset {
            preset: Box::new(preset),
        })
        .unwrap();
    assert_eq!(engine.state().history, ConfigHistorySummary::default());
    engine.apply(rename(id, "Edit")).unwrap();
    engine.apply(C::Undo).unwrap();
    assert!(engine.state().history.can_redo);
    engine.apply(C::ResetStudio).unwrap();
    assert_eq!(engine.state().history, ConfigHistorySummary::default());
}

#[test]
fn replay_directory_overrides_round_trip_and_validate() {
    let mut config = ReplayConfig {
        storage_directory: "replay-default".into(),
        ..ReplayConfig::default()
    };
    assert!(
        serde_json::to_value(&config)
            .unwrap()
            .get("camera_storage_directories")
            .is_none()
    );
    config
        .camera_storage_directories
        .insert("2".into(), "  cam2  ".into());
    config
        .camera_storage_directories
        .insert("3".into(), "  ".into());
    assert_eq!(config.storage_directory_for_camera(2), "cam2");
    assert_eq!(config.storage_directory_for_camera(3), "replay-default");
    let encoded = toml::to_string(&config).unwrap();
    assert_eq!(toml::from_str::<ReplayConfig>(&encoded).unwrap(), config);
    for (key, path) in [
        ("0", "camera"),
        ("05", "camera"),
        ("2", "../camera"),
        ("2", ".openmix-recovery-v1/camera"),
        ("2", "camera:stream"),
        ("2", "camera\0"),
        ("2", "C:\\show\\..\\camera"),
    ] {
        let mut invalid = config.clone();
        invalid
            .camera_storage_directories
            .insert(key.into(), path.into());
        assert!(invalid.validate().is_err(), "{key} {path:?}");
    }
}

#[test]
fn a_live_rundown_skip_survives_undo_of_a_definition_edit() {
    use openmix_core::{CueId, RundownCue, RundownCueAction};
    let mut engine = StudioEngine::new(ProductionSettings::default());
    let id = CueId::new();
    let cue = RundownCue::new(id, "Segment", RundownCueAction::SegmentMarker);
    engine
        .apply(C::RundownAddCue {
            cue,
            insert_at: None,
        })
        .unwrap();
    let old_name = engine.state().rundown.definition.name.clone();
    engine
        .apply(C::RundownSetName {
            name: "Updated Show".into(),
        })
        .unwrap();
    engine.apply(C::RundownSkip { cue_id: Some(id) }).unwrap();
    assert_eq!(
        engine.state().history.undo_action.as_deref(),
        Some("RundownSetName")
    );
    engine.apply(C::Undo).unwrap();
    assert_eq!(engine.state().rundown.definition.name, old_name);
    assert!(engine.state().rundown.cue_by_id(id).unwrap().skipped);
}

#[test]
fn undoing_an_edit_to_an_unsaved_recovery_keeps_the_preset_dirty() {
    let mut engine = StudioEngine::new(ProductionSettings::default());
    let id = add(&mut engine, "Recovered camera", false);
    let recovered = engine.export_preset("Recovered", "");
    engine.restore_recovery(recovered).unwrap();
    assert_eq!(engine.state().history, ConfigHistorySummary::default());
    engine.apply(rename(id, "New name")).unwrap();
    engine.apply(C::Undo).unwrap();
    assert_eq!(
        engine.state().input_by_id(id).unwrap().title,
        "Recovered camera"
    );
    assert!(engine.state().preset_dirty);
}
