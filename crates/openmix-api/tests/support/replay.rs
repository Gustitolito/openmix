use super::{
    ApiConfig, ApiServer, ApiServerHandle, Arc, AudioMeterFrame, BoxFuture, C, CommandSink,
    DispatchResult, EngineCommandSink, Fixture, InputId, MixId, Source, StudioEvent,
    StudioSnapshot, Value, get, http, json, post, success, websocket, ws_frame, ws_until,
};
use openmix_api::{ApiError, ReplayControlAction};
use openmix_core::{
    ReplayChannel, ReplayConfig, ReplayEventId, ReplayInputConfig, ReplayRuntimeStatus,
    TransitionKind,
};

const REPLAY: &str = "/api/v1/replay";
const EVENTS: &str = "/api/v1/replay/events";
const MARK: &str = "/api/v1/replay/mark";
const TRANSPORT: &str = "/api/v1/replay/channel/A/transport";

async fn report(fixture: &Fixture, end_ms: u64) {
    fixture
        .apply(C::ReportReplayRuntime {
            status: ReplayRuntimeStatus {
                buffer_start_ms: 1_000,
                rolling_start_ms: end_ms.saturating_sub(60_000),
                buffer_end_ms: end_ms,
                captured_frames: [50, 50, 0, 0],
                ..ReplayRuntimeStatus::default()
            },
            channel_positions_ms: [4_000, 4_000],
            channel_completed: [false; 2],
        })
        .await;
}

async fn configure(fixture: &Fixture) -> (ReplayConfig, InputId) {
    let ids = ReplayChannel::ALL.map(|_| InputId::new());
    for (channel, id) in ReplayChannel::ALL.into_iter().zip(ids) {
        fixture
            .apply(C::AddInput {
                id: Some(id),
                title: format!("Replay {}", channel.label()),
                short_title: None,
                category: openmix_core::InputCategory::None,
                source: Source::Replay(ReplayInputConfig { channel }),
                insert_at: None,
                auto_assign_bus: false,
            })
            .await;
    }
    let config = ReplayConfig {
        camera_inputs: [Some(fixture.ids[0]), Some(fixture.ids[1]), None, None],
        transition_in: TransitionKind::Cut,
        transition_out: TransitionKind::Cut,
        default_clip_seconds: 3,
        ..ReplayConfig::default()
    };
    report(fixture, 10_000).await;
    (config, ids[0])
}

async fn send(server: &ApiServerHandle, route: &str, body: Value) -> Value {
    let response = post(server, route, body).await;
    assert_eq!(response.status(), 200, "{route}: {}", response.body);
    let value = response.json();
    assert_eq!(value["ok"], true);
    value
}

#[tokio::test]
async fn replay_rest_marks_edit_filter_delete_and_clear_and_broadcasts_events() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    let (config, _) = configure(&fixture).await;
    let server = fixture.start().await;
    let mut ws = websocket(&server).await;
    assert_eq!(
        ws_frame(&mut ws).await["snapshot"]["replay"]["recording"],
        false
    );
    assert_eq!(get(&server, REPLAY).await.json()["recording"], false);
    send(&server, "/api/v1/replay/config", json!(config)).await;
    assert_eq!(
        get(&server, REPLAY).await.json()["config"]["default_clip_seconds"],
        3
    );
    send(&server, "/api/v1/replay/recording", json!({"active":true})).await;
    let change = ws_until(&mut ws, |frame| {
        frame["event"] == "ReplayStateChanged" && frame["replay"]["recording"] == true
    })
    .await;
    assert!(change["replay_revision"].as_u64().unwrap() >= change["revision"].as_u64().unwrap());
    send(&server, MARK, json!({"action":"in","at_ms":5000})).await;
    assert_eq!(
        get(&server, REPLAY).await.json()["pending_mark_in_ms"],
        5000
    );
    send(&server, MARK, json!({"action":"cancel"})).await;
    assert!(get(&server, REPLAY).await.json()["pending_mark_in_ms"].is_null());
    send(&server, MARK, json!({"action":"in","at_ms":5000})).await;
    send(
        &server,
        MARK,
        json!({"action":"out","name":"Cut","bank":2,"camera":2,"speed":0.75}),
    )
    .await;
    let marked = ws_until(&mut ws, |frame| {
        frame["event"]["ReplayEventMarked"]["bank"] == 1
    })
    .await;
    let id = marked["event"]["ReplayEventMarked"]["event_id"]
        .as_str()
        .unwrap();
    let changed = ws_until(&mut ws, |frame| {
        frame["event"] == "ReplayStateChanged" && frame["replay"]["events"][0]["id"] == id
    })
    .await;
    assert_eq!(changed["replay"]["events"][0]["default_camera"], 1);
    let xml = get(&server, "/api").await.body;
    assert!(
        xml.contains(
            r#"<replay recording="true" channel="A" bank="1" events="1" bufferMs="9000"/>"#
        )
    );

    send(&server, MARK, json!({"action":"last_seconds"})).await;
    let all = get(&server, EVENTS).await.json();
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert_eq!(all[1]["mark_in_ms"], 7000);
    assert_eq!(
        get(&server, &format!("{EVENTS}?bank=2")).await.json(),
        json!([all[0]])
    );
    let event_path = format!("{EVENTS}/{id}");
    send(
        &server,
        &event_path,
        json!({
            "name":"Edited","bank":3,"mark_in_ms":5500,"mark_out_ms":9500,
            "default_camera":1,"speed":0.5,"favorite":true
        }),
    )
    .await;
    let event = &get(&server, &format!("{EVENTS}?bank=3")).await.json()[0];
    for (key, value) in json!({
        "id":id,"name":"Edited","bank":2,"mark_in_ms":5500,"mark_out_ms":9500,
        "default_camera":0,"speed":0.5,"favorite":true
    })
    .as_object()
    .unwrap()
    {
        assert_eq!(&event[key], value, "{key}");
    }
    let response = http(server.http_addr, "DELETE", &event_path, "", "").await;
    assert_eq!(response.status(), 200);
    send(&server, "/api/v1/replay/banks/1/clear", json!({})).await;
    assert_eq!(get(&server, EVENTS).await.json(), json!([]));
    send(&server, "/api/v1/replay/recording", json!({"active":false})).await;
    assert_eq!(get(&server, REPLAY).await.json()["recording"], false);
    drop(ws);
    fixture.finish(server).await;
}

#[tokio::test]
async fn pinned_highlight_does_not_extend_xml_buffer() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    configure(&fixture).await;
    let server = fixture.start().await;
    send(&server, MARK, json!({"action":"last_seconds","seconds":5})).await;
    report(&fixture, 365_000).await;
    assert!(
        get(&server, "/api")
            .await
            .body
            .contains(r#"events="1" bufferMs="60000""#)
    );
    assert_eq!(
        get(&server, REPLAY).await.json()["runtime"]["rolling_start_ms"],
        305_000
    );
    fixture.finish(server).await;
}

async fn channel(server: &ApiServerHandle) -> Value {
    get(server, REPLAY).await.json()["channels"][0].clone()
}

#[tokio::test]
async fn replay_rest_transport_routes_all_actions() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    let (config, replay) = configure(&fixture).await;
    fixture.apply(C::SetReplayConfig { config }).await;
    let server = fixture.start().await;
    send(&server, MARK, json!({"action":"last_seconds","seconds":5})).await;
    let event = get(&server, EVENTS).await.json()[0]["id"].clone();
    for (body, key, expected) in [
        (json!({"action":"play"}), "playing", json!(true)),
        (json!({"action":"pause"}), "playing", json!(false)),
        (json!({"action":"toggle"}), "playing", json!(true)),
        (json!({"action":"speed","speed":0.75}), "speed", json!(0.75)),
        (
            json!({"action":"camera","camera":4}),
            "active_camera",
            json!(3),
        ),
        (
            json!({"action":"seek","position_ms":8000}),
            "position_ms",
            json!(8000),
        ),
        (
            json!({"action":"jump_relative","delta_ms":-250}),
            "position_ms",
            json!(7750),
        ),
        (
            json!({"action":"step_frames","delta_frames":-2}),
            "pending_step_frames",
            json!(-2),
        ),
        (
            json!({"action":"loop","enabled":true}),
            "looping",
            json!(true),
        ),
        (json!({"action":"live"}), "live_follow", json!(true)),
        (json!({"action":"stop"}), "live_follow", json!(false)),
        (
            json!({"action":"play_last","camera":2}),
            "active_camera",
            json!(1),
        ),
        (
            json!({"action":"play_bank","bank":1}),
            "active_playlist_bank",
            json!(0),
        ),
        (
            json!({"action":"play_event","event_id":event,"speed":0.25}),
            "active_event_id",
            event,
        ),
        (json!({"action":"to_air"}), "auto_return_armed", json!(true)),
        (
            json!({"action":"return_to_live"}),
            "auto_return_armed",
            json!(false),
        ),
    ] {
        send(&server, TRANSPORT, body).await;
        assert_eq!(channel(&server).await[key], expected, "{key}");
    }
    send(
        &server,
        TRANSPORT,
        json!({"action":"play_bank","bank":1,"to_air":true}),
    )
    .await;
    assert_eq!(
        fixture.sink.snapshot().mix(MixId::Main).program,
        Some(replay)
    );
    send(&server, TRANSPORT, json!({"action":"return_to_live"})).await;
    assert_eq!(
        fixture.sink.snapshot().mix(MixId::Main).program,
        Some(fixture.ids[0])
    );
    send(
        &server,
        "/api/v1/replay/channel/b/transport",
        json!({"action":"play"}),
    )
    .await;
    assert!(fixture.sink.snapshot().replay.channels[1].playing);
    fixture.finish(server).await;
}

#[tokio::test]
async fn replay_rest_rejects_invalid_parameters() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    let server = fixture.start().await;
    for (route, body, status) in [
        ("/api/v1/replay/config", json!({"buffer_seconds":1}), 422),
        ("/api/v1/replay/recording", json!({"active":"yes"}), 400),
        ("/api/v1/replay/recording", json!({"active":true}), 422),
        (MARK, json!({"action":"unknown"}), 400),
        (MARK, json!({"action":"last_seconds","bank":0}), 422),
        (TRANSPORT, json!({"action":"camera","camera":5}), 422),
        (TRANSPORT, json!({"action":"speed","speed":1.1}), 422),
        (TRANSPORT, json!({"action":"step_frames"}), 400),
        (
            "/api/v1/replay/channel/C/transport",
            json!({"action":"play"}),
            400,
        ),
        ("/api/v1/replay/events/invalid", json!({}), 400),
        ("/api/v1/replay/banks/9/clear", json!({}), 422),
    ] {
        let response = post(&server, route, body).await;
        assert_eq!(response.status(), status, "{route}: {}", response.body);
        assert_eq!(response.json()["ok"], false);
    }
    assert_eq!(
        get(&server, &format!("{EVENTS}?bank=0")).await.status(),
        422
    );
    assert_eq!(
        get(&server, &format!("{EVENTS}?bank=a")).await.status(),
        400
    );
    fixture.finish(server).await;
}

#[derive(Debug)]
struct ExportSink {
    engine: Arc<EngineCommandSink>,
    exports: std::sync::Mutex<Vec<ReplayControlAction>>,
}

impl CommandSink for ExportSink {
    fn dispatch(&self, command: C) -> BoxFuture<'_, DispatchResult> {
        self.engine.dispatch(command)
    }
    fn dispatch_replay_action(&self, action: ReplayControlAction) -> Result<(), ApiError> {
        self.exports.lock().unwrap().push(action);
        Ok(())
    }
    fn snapshot(&self) -> Arc<StudioSnapshot> {
        self.engine.snapshot()
    }
    fn meters(&self) -> Arc<AudioMeterFrame> {
        self.engine.meters()
    }
    fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<StudioEvent> {
        self.engine.subscribe_events()
    }
}

async fn assert_export_rejections(
    server: &ApiServerHandle,
    route: &str,
    storage: &std::path::Path,
) {
    for path in ["take/../escape.mp4", "../escape.mkv", "..\\escape.mov"] {
        assert_eq!(
            post(server, route, json!({"output_path":path}))
                .await
                .status(),
            403
        );
    }
    let parent = storage.parent().unwrap();
    let outside = parent.join("outside.mp4");
    assert_eq!(
        post(server, route, json!({"output_path":outside}))
            .await
            .status(),
        403
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(parent, storage.join("linked")).unwrap();
        assert_eq!(
            post(server, route, json!({"output_path":"linked/outside.mp4"}))
                .await
                .status(),
            403
        );
    }
    for (body, status) in [
        (json!({"output_path":"clip.avi"}), 400),
        (json!({"output_path":"clip.mp4","camera":4}), 422),
        (json!({"output_path":"clip.mp4","speed":0}), 422),
        (json!({}), 400),
    ] {
        assert_eq!(post(server, route, body).await.status(), status);
    }
    let missing = format!("{EVENTS}/{}/export", ReplayEventId::new());
    assert_eq!(
        post(server, &missing, json!({"output_path":"clip.mp4"}))
            .await
            .status(),
        400
    );
}

#[tokio::test]
async fn replay_export_dispatches_validated_paths_and_rejects_traversal() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    let (mut config, _) = configure(&fixture).await;
    let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let storage = directory.path().join("storage");
    std::fs::create_dir(&storage).unwrap();
    config.storage_directory = storage.to_str().unwrap().to_owned();
    fixture
        .apply(C::SetReplayConfig {
            config: config.clone(),
        })
        .await;
    fixture
        .apply(C::ReplayMarkLastSeconds {
            seconds: 3,
            name: None,
            bank: None,
            camera: Some(1),
            speed: Some(0.5),
        })
        .await;
    let id = fixture.sink.snapshot().replay.events[0].id;
    report(&fixture, 365_000).await;
    let route = format!("{EVENTS}/{id}/export");
    let default = fixture.start().await;
    let unsupported = post(&default, &route, json!({"output_path":"clip.mp4"})).await;
    assert_eq!(unsupported.status(), 400);
    assert_eq!(
        unsupported.json()["message"],
        "replay clip export unavailable"
    );

    let sink = Arc::new(ExportSink {
        engine: fixture.sink.clone(),
        exports: std::sync::Mutex::default(),
    });
    let server = ApiServer::serve(
        fixture.config.clone(),
        sink.clone(),
        None,
        fixture.token.clone(),
    )
    .await
    .unwrap();
    assert_export_rejections(&server, &route, &storage).await;
    assert!(sink.exports.lock().unwrap().is_empty());
    let absolute = storage.join("selected.mkv");
    for path in ["clip.MP4", absolute.to_str().unwrap(), "clip.mov"] {
        assert_eq!(
            post(&server, &route, json!({"output_path":path}))
                .await
                .status(),
            202
        );
    }
    for (action, file) in
        sink.exports
            .lock()
            .unwrap()
            .iter()
            .zip(["clip.MP4", "selected.mkv", "clip.mov"])
    {
        assert_eq!(
            *action,
            ReplayControlAction::ExportClip {
                event_id: id,
                camera: 1,
                speed: 0.5,
                output_path: storage.canonicalize().unwrap().join(file),
            }
        );
    }
    config.storage_directory.clear();
    fixture.apply(C::SetReplayConfig { config }).await;
    assert_eq!(
        post(&server, &route, json!({"output_path":"../clip.mp4"}))
            .await
            .status(),
        403
    );
    assert_eq!(
        post(
            &server,
            &route,
            json!({"output_path":"clip.mov","camera":1,"speed":0.75})
        )
        .await
        .status(),
        202
    );
    assert_eq!(
        sink.exports.lock().unwrap().last(),
        Some(&ReplayControlAction::ExportClip {
            event_id: id,
            camera: 0,
            speed: 0.75,
            output_path: std::path::absolute("clip.mov").unwrap(),
        })
    );
    fixture.finish(server).await;
    default.wait().await.unwrap();
}

async fn shortcut(server: &ApiServerHandle, name: &str, value: &str) {
    success(server, &format!("{name}&Value={value}")).await;
}

#[tokio::test]
async fn replay_shortcuts_record_and_mark_and_select_channels_and_banks() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    let (config, _) = configure(&fixture).await;
    fixture.apply(C::SetReplayConfig { config }).await;
    let server = fixture.start().await;
    for (name, expected) in [
        ("ReplayStartRecording", true),
        ("ReplayStopRecording", false),
        ("ReplayToggleRecording", true),
    ] {
        shortcut(&server, name, "").await;
        assert_eq!(fixture.sink.snapshot().replay.recording, expected);
    }
    shortcut(&server, "ReplaySelectChannel", "b").await;
    shortcut(&server, "ReplaySelectBank", "8").await;
    assert_eq!(
        fixture.sink.snapshot().replay.selected_channel,
        ReplayChannel::B
    );
    assert_eq!(fixture.sink.snapshot().replay.selected_bank, 7);
    shortcut(&server, "ReplayMarkIn", "").await;
    assert_eq!(
        fixture.sink.snapshot().replay.pending_mark_in_ms,
        Some(10_000)
    );
    shortcut(&server, "ReplayMarkCancel", "").await;
    assert_eq!(fixture.sink.snapshot().replay.pending_mark_in_ms, None);
    shortcut(&server, "ReplayMarkIn", "").await;
    report(&fixture, 11_000).await;
    shortcut(&server, "ReplayMarkOut", "").await;
    shortcut(&server, "ReplayMarkInOut", "").await;
    shortcut(&server, "ReplayMarkInOut", "5").await;
    let snapshot = fixture.sink.snapshot();
    assert_eq!(
        snapshot
            .replay
            .events
            .iter()
            .map(|e| (e.bank, e.mark_in_ms))
            .collect::<Vec<_>>(),
        [(7, 10_000), (7, 8_000), (7, 6_000)]
    );
    fixture.finish(server).await;
}

#[tokio::test]
async fn replay_shortcuts_play_events_transport_and_route_to_program() {
    let fixture = Fixture::new(ApiConfig::default(), 256).await;
    let (config, replay) = configure(&fixture).await;
    fixture.apply(C::SetReplayConfig { config }).await;
    let server = fixture.start().await;
    shortcut(&server, "ReplayMarkInOut", "5").await;
    let first = fixture.sink.snapshot().replay.events[0].id;
    report(&fixture, 11_000).await;
    shortcut(&server, "ReplayMarkInOut", "4").await;
    let last = fixture.sink.snapshot().replay.events[1].id;
    report(&fixture, 12_000).await;
    send(&server, MARK, json!({"action":"last_seconds","bank":2})).await;

    for (name, value, key, expected) in [
        ("ReplayPlayLastEvent", "", "position_ms", json!(9000)),
        (
            "ReplayPlayEventByIndex",
            "2",
            "active_event_id",
            json!(last),
        ),
        ("ReplayPlayAllEvents", "", "active_event_id", json!(first)),
        ("ReplaySetSpeed", "0.75", "speed", json!(0.75)),
        ("ReplayChangeSpeed", "-0.25", "speed", json!(0.5)),
        ("ReplaySelectCamera", "2", "active_camera", json!(1)),
        ("ReplayJumpSeconds", "-1.25", "position_ms", json!(3750)),
        ("ReplayJumpFrames", "-2", "pending_step_frames", json!(-2)),
        ("ReplayPlay", "", "playing", json!(true)),
        ("ReplayPause", "", "playing", json!(false)),
        ("ReplayPlayPause", "", "playing", json!(true)),
        ("ReplayStop", "", "playing", json!(false)),
        ("ReplayLive", "", "live_follow", json!(true)),
    ] {
        shortcut(&server, name, value).await;
        assert_eq!(channel(&server).await[key], expected, "{name}");
    }
    for (name, value) in [
        ("ReplayPlayLastEventToOutput", ""),
        ("ReplayPlayEventByIndexToOutput", "2"),
        ("ReplayPlayAllEventsToOutput", "1"),
        ("ReplayTransitionToAir", ""),
    ] {
        shortcut(&server, name, value).await;
        assert_eq!(
            fixture.sink.snapshot().mix(MixId::Main).program,
            Some(replay),
            "{name}"
        );
        shortcut(&server, "ReplayReturnToLive", "").await;
        if name == "ReplayPlayAllEventsToOutput" {
            let snapshot = fixture.sink.snapshot();
            assert_eq!(snapshot.mix(MixId::Main).program, Some(replay));
            assert_eq!(snapshot.replay.channels[0].active_event_id, Some(last));
            shortcut(&server, "ReplayReturnToLive", "").await;
        }
        assert_eq!(
            fixture.sink.snapshot().mix(MixId::Main).program,
            Some(fixture.ids[0])
        );
    }
    let catalog = get(&server, "/api/v1/functions").await.json();
    assert_eq!(
        catalog
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["category"] == "replay")
            .count(),
        29
    );
    for query in [
        "ReplayPlayEventByIndex&Value=0",
        "ReplaySelectCamera&Value=5",
        "ReplaySelectBank&Value=9",
        "ReplaySelectChannel&Value=C",
        "ReplaySetSpeed&Value=NaN",
    ] {
        let response = get(&server, &format!("/api?Function={query}")).await;
        assert!(response.status() >= 400, "{query}");
    }
    fixture.finish(server).await;
}
