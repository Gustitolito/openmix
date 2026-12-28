use super::*;
use openmix_core::{
    CoreCommand as C, DataSourceId, DataSourceKind, DataSourcePreset, InputCategory,
    InputSourceConfig as Source, PtzConfig, StreamProtocol, StreamStatus, StudioEngine,
};
use std::time::Duration;

fn engine() -> StudioEngine {
    StudioEngine::new(openmix_core::ProductionSettings::default())
}

fn add(engine: &mut StudioEngine, title: &str, source: Source) {
    engine
        .apply(C::AddInput {
            id: None,
            title: title.into(),
            short_title: None,
            category: InputCategory::None,
            source,
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
}

#[test]
fn persistent_generation_advances_while_dirty_but_not_for_clocks_or_status() {
    let mut engine = engine();
    add(&mut engine, "Camera", Source::Blank);
    let first = engine.preset_revision();
    add(
        &mut engine,
        "Local",
        Source::VideoFile {
            path: "C:\\Clip.mov".into(),
        },
    );
    let second = engine.preset_revision();
    assert!(second > first);
    engine.tick(Duration::from_secs(1));
    engine
        .apply(C::ReportExternalOutputStatus {
            backend: "test".into(),
            frames_sent: 10,
            last_error: None,
        })
        .unwrap();
    engine
        .apply(C::ReportSourceHealth {
            id: engine.state().inputs[0].id,
            health: openmix_core::SourceHealth::Connecting,
        })
        .unwrap();
    assert_eq!(engine.preset_revision(), second);
    let copy = sanitize::encode(engine.state()).unwrap();
    assert!(copy.contains("Clip.mov"));
    assert!(engine.state().preset_dirty);
    assert_eq!(engine.preset_revision(), second);
    engine.apply(C::MarkPresetSaved).unwrap();
    assert!(engine.preset_revision() > second);
    assert!(!engine.state().preset_dirty);
}

#[test]
fn restore_is_transactional_unsaved_and_disarmed_even_after_late_reports() {
    let mut previous = engine();
    add(&mut previous, "Camera", Source::Blank);
    let mut snapshot = previous.snapshot();
    snapshot.outputs.streaming.channels[0].status = StreamStatus::Live;
    snapshot.outputs.external.active = true;
    snapshot.outputs.recording.active = true;
    snapshot.outputs.recording.paused = true;
    snapshot.outputs.iso_recorder.active = true;
    snapshot.outputs.fullscreen.active = true;
    snapshot.outputs.fullscreen.output_2_active = true;
    snapshot.replay.recording = true;
    let preset = sanitize::decode(&sanitize::encode(&snapshot).unwrap()).unwrap();
    let mut studio = engine();
    let mut invalid = preset.clone();
    invalid.metadata.schema_version = 99;
    assert!(studio.restore_recovery(invalid).is_err());
    assert_eq!(studio.revision(), 0);
    let commit = studio.restore_recovery(preset).unwrap();
    assert!(studio.state().preset_dirty);
    assert_eq!(commit.revision, studio.preset_revision());
    for status in [
        StreamStatus::Live,
        StreamStatus::Connecting,
        StreamStatus::Reconnecting { attempt: 1 },
    ] {
        studio
            .apply(C::ReportStreamStatus { channel: 1, status })
            .unwrap();
    }
    studio
        .apply(C::ReportExternalOutputStatus {
            backend: "old".into(),
            frames_sent: 7,
            last_error: None,
        })
        .unwrap();
    studio
        .apply(C::ReportReplayRuntime {
            status: openmix_core::ReplayRuntimeStatus {
                buffer_end_ms: 99,
                ..Default::default()
            },
            channel_positions_ms: [7; 2],
            channel_completed: [false; 2],
        })
        .unwrap();
    assert_eq!(studio.revision(), commit.revision);
    let state = studio.state();
    assert!(!state.replay.recording);
    assert!(!state.outputs.external.active);
    assert!(!state.outputs.recording.active);
    assert!(!state.outputs.recording.paused);
    assert!(!state.outputs.iso_recorder.active);
    assert!(!state.outputs.fullscreen.active);
    assert!(!state.outputs.fullscreen.output_2_active);
    assert!(
        state
            .outputs
            .streaming
            .channels
            .iter()
            .all(|c| c.status == StreamStatus::Stopped)
    );
    studio
        .apply(C::SetStreaming {
            channel: Some(1),
            active: true,
        })
        .unwrap();
    studio
        .apply(C::ReportStreamStatus {
            channel: 1,
            status: StreamStatus::Live,
        })
        .unwrap();
    assert_eq!(
        studio.state().outputs.streaming.channels[0].status,
        StreamStatus::Live
    );
}

#[test]
fn secrets_never_reach_serialization_or_disk() {
    let mut engine = engine();
    add(&mut engine, "Camera", Source::Blank);
    add(
        &mut engine,
        "SENTINEL",
        Source::NetworkStream {
            protocol: StreamProtocol::Srt,
            url: "srt://me:SENTINEL@private:9000?passphrase=SENTINEL".into(),
            latency_ms: 150,
        },
    );
    add(
        &mut engine,
        "Browser",
        Source::WebBrowser(openmix_core::WebBrowserConfig {
            url: "https://private/SENTINEL".into(),
            ..Default::default()
        }),
    );
    add(
        &mut engine,
        "Call",
        Source::Call(openmix_core::CallSourceConfig {
            server_url: "https://me:SENTINEL@private".into(),
            room_id: "SENTINEL".into(),
            slot_id: "SENTINEL".into(),
            label: "SENTINEL".into(),
            return_video: openmix_core::OutputRoutingSource::Program,
            return_audio: openmix_core::CallReturnAudio::default(),
            return_video_preset: openmix_core::CallVideoPreset::default(),
            relay_only: false,
        }),
    );
    let mut snapshot = engine.snapshot();
    Arc::make_mut(&mut snapshot.inputs[0]).ptz = Some(PtzConfig {
        username: "SENTINEL".into(),
        password: "SENTINEL".into(),
        profile_token: "SENTINEL".into(),
        ..Default::default()
    });
    snapshot.data_sources.push(
        DataSourcePreset {
            id: DataSourceId::new(),
            name: "Feed".into(),
            enabled: true,
            selected_row: 0,
            kind: DataSourceKind::HttpJson {
                url: "https://SENTINEL@private/SENTINEL".into(),
                poll_interval_ms: 2000,
                headers: [
                    ("Authorization".into(), "Bearer SENTINEL".into()),
                    ("X-API-Key".into(), "SENTINEL".into()),
                ]
                .into(),
            },
        }
        .into(),
    );
    snapshot.outputs.streaming.channels[0].destination_label = "SENTINEL".into();
    snapshot.outputs.streaming.channels[1].profile_name = "SENTINEL".into();
    snapshot.dynamic_slots.values[0] = "SENTINEL".into();
    let encoded = sanitize::encode(&snapshot).unwrap();
    assert!(!encoded.contains("SENTINEL"));
    let copy = sanitize::decode(&encoded).unwrap();
    assert!(
        copy.inputs
            .iter()
            .all(|i| i.ptz.is_none() && i.source == Source::Blank)
    );
    assert!(!copy.data_sources[0].enabled);
    assert_eq!(snapshot.dynamic_slots.values[0], "SENTINEL");
    let temp = tempfile::tempdir().unwrap();
    let root = storage::private_root(temp.path(), None).unwrap();
    let mut session = storage::Session::create(&root).unwrap();
    session
        .publish(encoded.as_bytes(), || {
            for dir in root.read_dir().unwrap() {
                for file in dir.unwrap().path().read_dir().unwrap() {
                    let file = file.unwrap();
                    if file.file_name() == "lease" {
                        assert_eq!(file.metadata().unwrap().len(), 0);
                        continue;
                    }
                    let contents = std::fs::read_to_string(file.path()).unwrap();
                    assert!(!contents.contains("SENTINEL"));
                }
            }
            true
        })
        .unwrap();
    drop(session);
    let (_, offer) = storage::discover(&root).unwrap().0.unwrap();
    assert!(!format!("{offer:?}").contains("SENTINEL"));
    assert_eq!(offer.preset, copy);
}

#[test]
fn one_mailbox_slot_and_bounded_delay_even_if_the_disk_stalls() {
    let temp = tempfile::tempdir().unwrap();
    let root = storage::private_root(temp.path(), None).unwrap();
    let (tx, rx) = mpsc::channel();
    let worker = Recovery::spawn(
        move || {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            Ok(root)
        },
        false,
    );
    let mut engine = engine();
    for n in 0..50 {
        add(&mut engine, &n.to_string(), Source::Blank);
        worker.edit(Arc::new(engine.snapshot()));
        engine.tick(Duration::from_millis(16));
    }
    assert_eq!(engine.state().clock_us, 800_000);
    {
        let mut state = worker.shared.state.lock();
        let pending = state.latest.as_mut().unwrap();
        assert_eq!(pending.snapshot.inputs.len(), 50);
        pending.first = pending.last.checked_sub(MAX_DELAY).unwrap();
        assert_eq!(pending.due(), pending.last);
    }
    worker.retire();
    assert!(worker.shared.state.lock().latest.is_none());
    tx.send(()).unwrap();
    assert!(worker.close(true));
}

#[test]
fn failed_directory_is_a_nonblocking_redacted_warning() {
    let mut worker = Recovery::spawn(
        || {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "SENTINEL",
            ))
        },
        true,
    );
    worker
        .finished
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    for _ in 0..1000 {
        if let Some(event) = worker.poll() {
            assert!(matches!(event, Event::StorageWarning));
            assert!(!format!("{event:?}").contains("SENTINEL"));
            return;
        }
        std::thread::yield_now();
    }
    panic!("missing storage warning");
}

fn start(root: PathBuf, interactive: bool) -> Recovery {
    Recovery::spawn(move || Ok(root), interactive)
}

fn receive(worker: &Recovery) -> Event {
    worker.events.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn unattended_start_and_clean_close_leave_unresolved_recovery_alone() {
    let temp = tempfile::tempdir().unwrap();
    let root = storage::private_root(temp.path(), None).unwrap();
    let mut active = storage::Session::create(&root).unwrap();
    let snapshot = engine().snapshot();
    active
        .publish(sanitize::encode(&snapshot).unwrap().as_bytes(), || true)
        .unwrap();
    drop(active);
    let unattended = start(root.clone(), false);
    assert!(unattended.close(true));
    assert!(unattended.events.try_recv().is_err());

    let ignored = start(root.clone(), true);
    assert!(matches!(receive(&ignored), Event::Available(_)));
    assert!(storage::discover(&root).unwrap().0.is_none());
    ignored.retire();
    assert!(ignored.close(true));

    let offered = start(root.clone(), true);
    assert!(matches!(receive(&offered), Event::Available(_)));
    offered.discard();
    assert!(matches!(receive(&offered), Event::Discarded));
    assert!(storage::discover(&root).unwrap().0.is_none());
    assert!(offered.close(true));
}

#[test]
fn a_restored_copy_survives_another_crash_until_a_clean_save() {
    let temp = tempfile::tempdir().unwrap();
    let root = storage::private_root(temp.path(), None).unwrap();
    let snapshot = Arc::new(engine().snapshot());
    let worker = start(root.clone(), false);
    worker.edit(snapshot.clone());
    // Advance the debounce clock, wait for the actual worker to publish,
    // then release the lease without signaling a deliberate close.
    {
        let mut state = worker.shared.state.lock();
        state.latest.as_mut().unwrap().first = Instant::now().checked_sub(MAX_DELAY).unwrap();
        worker.shared.ready.notify_one();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let state = worker.shared.state.lock();
            if state.latest.is_none() && state.busy_since.is_none() {
                assert!(!state.warning);
                break;
            }
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(worker.close(false));
    let first = start(root.clone(), true);
    assert!(matches!(receive(&first), Event::Available(_)));
    first.restored(snapshot.clone());
    assert!(first.close(false));
    let second = start(root.clone(), true);
    assert!(matches!(receive(&second), Event::Available(_)));
    second.restored(snapshot);
    second.retire();
    assert!(second.close(false));
    assert!(storage::discover(&root).unwrap().0.is_none());
}

#[test]
fn private_media_becomes_blank_and_local_cut_labels_are_scrubbed() {
    use openmix_core::{CueId, CuePoint, SkipSegment};
    let mut studio = engine();
    for path in ["https://example.invalid/private?token=secret", "local.mp4"] {
        add(&mut studio, "Clip", Source::VideoFile { path: path.into() });
        studio
            .apply(C::SetInputTrim {
                input: studio.state().inputs.last().unwrap().id,
                entry: None,
                mark_in_ms: None,
                mark_out_ms: None,
                skip_segments: vec![SkipSegment {
                    start_ms: 10,
                    end_ms: 100,
                    label: Some("password=secret".into()),
                }],
                cues: vec![CuePoint {
                    id: CueId::new(),
                    position_ms: 1,
                    label: "Bearer secret".into(),
                }],
            })
            .unwrap();
    }
    let copy = sanitize::encode(studio.state()).unwrap();
    assert!(!copy.contains("secret"));
    let preset = sanitize::decode(&copy).unwrap();
    assert!(matches!(preset.inputs[0].source, Source::Blank));
    assert!(
        preset.inputs[0].playback.cues.is_empty(),
        "unexpected entries in {}",
        stringify!(preset.inputs[0].playback.cues)
    );
    assert_eq!(preset.inputs[1].playback.cues[0].label, "Removed");
    assert_eq!(preset.inputs[1].playback.skip_segments[0].end_ms, 100);
}

#[test]
fn recovery_always_disarms_auto_switch_and_scrubs_speaker_labels() {
    use openmix_core::{AutoSwitchConfig, AutoSwitchSpeakerRule};
    let mut studio = engine();
    add(
        &mut studio,
        "Cam 1",
        Source::Color {
            rgba: [1, 2, 3, 255],
        },
    );
    add(
        &mut studio,
        "Cam 2",
        Source::Color {
            rgba: [3, 2, 1, 255],
        },
    );
    let (cam1, cam2) = (studio.state().inputs[0].id, studio.state().inputs[1].id);
    let mut host = AutoSwitchSpeakerRule::new(cam1, cam1);
    host.label = "Host token=secret".into();
    let mut guest = AutoSwitchSpeakerRule::new(cam2, cam2);
    guest.label = "Guest".into();
    studio
        .apply(C::SetAutoSwitchConfig {
            config: AutoSwitchConfig {
                enabled: true,
                speakers: vec![host, guest],
                wide_shot_input: Some(cam1),
                ..AutoSwitchConfig::default()
            },
        })
        .unwrap();
    assert!(studio.state().auto_switch.config.enabled);
    let copy = sanitize::encode(studio.state()).unwrap();
    assert!(!copy.contains("secret"));
    let preset = sanitize::decode(&copy).unwrap();
    assert!(!preset.auto_switch.enabled);
    assert_eq!(preset.auto_switch.speakers[0].label, "Removed");
    assert_eq!(preset.auto_switch.speakers[1].label, "Guest");
    // Configuration other than the arm flag survives for the operator to re-arm.
    assert_eq!(preset.auto_switch.wide_shot_input, Some(cam1));

    // Older recoveries written while armed are disarmed on decode too.
    let mut armed = preset;
    armed.auto_switch.enabled = true;
    let raw = openmix_core::serialize_preset(&armed, openmix_core::PresetFormat::Json).unwrap();
    let preset = sanitize::decode(&raw).unwrap();
    assert!(!preset.auto_switch.enabled);
    let mut restored = engine();
    restored.restore_recovery(preset).unwrap();
    assert!(!restored.state().auto_switch.config.enabled);
    assert_eq!(
        restored.state().auto_switch.status,
        openmix_core::AutoSwitchStatus::Disabled
    );
}
