use std::{net::SocketAddr, ops::Deref, time::Duration};

use futures_util::{SinkExt, StreamExt};
use openmix_api::{ApiAuthConfig, ApiConfig, AuthMode};
use openmix_app::{AppConfig, StudioRuntime};
use openmix_compositor::{ReadbackFormat, SurfaceTarget};
use openmix_core::{
    CoreCommand, FrameRate, InputId, MixId, OverlayChannel, ProductionSettings, StudioEventKind,
};
use openmix_ui::{
    RuleTrigger, ShortcutEdit, ShortcutHandled, ShortcutRule, UiBackend, UiKeyEvent, UiNotice,
};
use openmix_video::CallServerConfig;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(25);

fn studio_config() -> AppConfig {
    let loopback = "127.0.0.1:0".parse().unwrap();
    AppConfig {
        api: ApiConfig {
            http_bind: loopback,
            tcp_bind: loopback,
            ..ApiConfig::default()
        },
        production: ProductionSettings {
            width: 160,
            height: 90,
            frame_rate: FrameRate::new(24, 1),
            ..ProductionSettings::default()
        },
        audio_null: true,
        ..AppConfig::default()
    }
}

static HEADLESS_GPU_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct TestStudio {
    studio: StudioRuntime,
    guard: tokio::sync::MutexGuard<'static, ()>,
}

impl Deref for TestStudio {
    type Target = StudioRuntime;

    fn deref(&self) -> &Self::Target {
        &self.studio
    }
}

async fn boot_with(config: AppConfig) -> TestStudio {
    let guard = HEADLESS_GPU_LOCK.lock().await;
    let studio = StudioRuntime::headless(config).await.unwrap();
    TestStudio { studio, guard }
}

async fn boot() -> TestStudio {
    boot_with(studio_config()).await
}

async fn until(mut predicate: impl FnMut() -> bool) {
    timeout(WAIT, async {
        while !predicate() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("studio did not reach the expected state");
}

async fn finish(studio: TestStudio) {
    let TestStudio { studio, guard } = studio;
    timeout(Duration::from_secs(25), studio.shutdown())
        .await
        .expect("studio shutdown exceeded twenty-five seconds")
        .unwrap();
    drop(guard);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_01_headless_boot_renders_live_video_and_audio_meters() {
    let studio = boot().await;
    let backend = studio.backend();
    let snapshot = studio.store().load_snapshot();
    let motion = snapshot.inputs[1].id;
    assert_eq!(snapshot.inputs[0].title, "SMPTE Color Bars");
    assert_eq!(snapshot.mix(MixId::Main).preview, Some(motion));

    until(|| {
        let meters = studio.store().load_meters();
        meters
            .inputs
            .get(&motion)
            .is_some_and(|meter| meter.peak_left > 0.0 && meter.peak_right > 0.0)
            && meters.buses[0].peak_left > 0.0
    })
    .await;
    until(|| {
        let telemetry = backend.telemetry();
        telemetry.fps_actual > 0.0
            && telemetry.render_ms > 0.0
            && studio
                .latest_readback()
                .is_some_and(|frame| match frame.format {
                    ReadbackFormat::Nv12 => frame.data[..(frame.width * frame.height) as usize]
                        .iter()
                        .any(|&luma| luma > 100),
                    ReadbackFormat::Rgba8 => frame
                        .data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[..3].iter().any(|&channel| channel > 100)),
                })
            && backend
                .surface_handles()
                .iter()
                .any(|handle| handle.target == SurfaceTarget::InputThumbnail(motion))
    })
    .await;

    // Move the animated source to Program and verify its GPU readback changes across frames.
    backend
        .dispatch_core(CoreCommand::Cut { mix: MixId::Main })
        .unwrap();
    let first = studio.latest_readback().unwrap();
    until(|| {
        studio
            .latest_readback()
            .is_some_and(|frame| frame.tick_id > first.tick_id && frame.data != first.data)
    })
    .await;
    let animated = studio.latest_readback().unwrap();
    until(|| {
        studio
            .latest_readback()
            .is_some_and(|frame| frame.tick_id > animated.tick_id && frame.data != animated.data)
    })
    .await;
    finish(studio).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_vertical_recording_rejects_disruptive_changes_over_http() {
    if openmix_video::FfmpegCliBackend::probe().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut config = studio_config();
    config.outputs.recording.directory = dir.path().to_owned();
    config.outputs.recording.video_source = openmix_core::OutputRoutingSource::VerticalProgram;
    config.outputs.recording.video.encoder = openmix_video::EncoderPreference::Software;
    let studio = boot_with(config).await;
    let addr = studio.http_addr().unwrap();
    let post = async |body: &str, code| {
        http_request(
            addr,
            "POST",
            "/api/v1/outputs/dual-canvas",
            "Content-Type: application/json\r\n",
            body,
            code,
        )
        .await
    };
    post(r#"{"enabled":true,"width":90,"height":160}"#, 200).await;
    http(addr, "/api/?Function=StartRecording").await;
    until(|| studio.store().load_snapshot().outputs.recording.active).await;
    for body in [
        r#"{"enabled":false}"#,
        r#"{"enabled":true,"width":96,"height":160}"#,
    ] {
        assert!(post(body, 409).await.contains("CoreConflict"));
    }
    post(
        r#"{"enabled":true,"width":90,"height":160,"safe_area":"TikTok"}"#,
        200,
    )
    .await;
    until(|| {
        studio
            .backend()
            .surface_handles()
            .iter()
            .any(|h| h.target == SurfaceTarget::VerticalProgram && (h.width, h.height) == (90, 160))
    })
    .await;
    // Surface publication precedes asynchronous encoder startup. Wait for
    // the first muxed bytes, then let the sink finalize before shutdown.
    let file = timeout(WAIT, async {
        loop {
            if let Some(entry) = std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .find(|entry| {
                    entry
                        .metadata()
                        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
                })
            {
                break entry.path();
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("no vertical recording data written");
    http(addr, "/api/?Function=StopRecording").await;
    until(|| !studio.backend().session_guard().is_protected()).await;
    finish(studio).await;
    let meta = openmix_video::FfmpegCliBackend::probe()
        .unwrap()
        .probe_media(file.to_str().unwrap())
        .unwrap();
    assert_eq!((meta.width, meta.height), (90, 160));
}

async fn http(addr: SocketAddr, path: &str) -> String {
    http_request(addr, "GET", path, "", "", 200).await
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
    status: u16,
) -> String {
    timeout(WAIT, async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(
                format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len())
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert_eq!(head.split_whitespace().nth(1).unwrap().parse::<u16>().unwrap(), status, "{method} {path}");
        body.to_owned()
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_call_api_provisions_a_guest_and_rotates_the_invite() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let host_key = Uuid::new_v4().to_string();
    let signaling = openmix_call_server::Config::from_lookup(
        |name| match name {
            "CALL_PUBLIC_URL" => Some(server_url.clone()),
            "HOST_API_KEY" => Some(host_key.clone()),
            "STUN_URLS" => Some(String::new()),
            _ => None,
        },
        false,
    )
    .unwrap();
    let stop_server = CancellationToken::new();
    let stop = stop_server.clone();
    let call_server = tokio::spawn(async move {
        tokio::select! {
            () = stop.cancelled() => (),
            result = openmix_call_server::serve(listener, signaling) => result.unwrap(),
        }
    });
    let studio_key = Uuid::new_v4().to_string();
    let headers =
        format!("Authorization: Bearer {studio_key}\r\nContent-Type: application/json\r\n");
    let mut config = studio_config();
    config.no_default_inputs = true;
    config.api.auth = ApiAuthConfig {
        mode: AuthMode::BearerToken { token: studio_key },
        ..ApiAuthConfig::default()
    };
    config.call_server = Some(CallServerConfig {
        server_url: server_url.clone(),
        host_api_key: host_key.clone(),
    });
    assert!(!format!("{config:?}").contains(&host_key));
    let studio = boot_with(config).await;
    let addr = studio.http_addr().unwrap();
    let calls = "/api/v1/calls";
    let created = http_request(
        addr,
        "POST",
        calls,
        &headers,
        &json!({
            "label": "Remote guest", "server_url": server_url
        })
        .to_string(),
        201,
    )
    .await;
    let created: Value = serde_json::from_str(&created).unwrap();
    let id: InputId = serde_json::from_value(created["input_id"].clone()).unwrap();
    let first = wait_for_invite(addr, &headers, id, None).await;
    let token = first.strip_prefix(&format!("{server_url}/join/")).unwrap();
    assert_eq!(token.len(), 22);
    assert!(
        token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    );

    http_request(
        addr,
        "POST",
        &format!("{calls}/{id}/return"),
        &headers,
        r#"{"return_audio":{"mode":"bus","bus":"BusA"}}"#,
        200,
    )
    .await;
    let listed = list_calls(addr, &headers).await;
    assert_eq!(
        listed[0]["config"]["return_audio"],
        json!({"mode": "bus", "bus": "BusA"})
    );

    http_request(
        addr,
        "POST",
        &format!("{calls}/{id}/rotate"),
        &headers,
        "",
        200,
    )
    .await;
    let rotated = wait_for_invite(addr, &headers, id, Some(&first)).await;
    assert!(rotated.starts_with(&format!("{server_url}/join/")));
    finish(studio).await;
    stop_server.cancel();
    timeout(WAIT, call_server).await.unwrap().unwrap();
}

async fn list_calls(addr: SocketAddr, headers: &str) -> Vec<Value> {
    let body = http_request(addr, "GET", "/api/v1/calls", headers, "", 200).await;
    serde_json::from_str(&body).unwrap()
}

async fn wait_for_invite(
    addr: SocketAddr,
    headers: &str,
    id: InputId,
    old: Option<&str>,
) -> String {
    let id = json!(id);
    timeout(WAIT, async {
        loop {
            for call in list_calls(addr, headers).await {
                if call["input_id"] == id
                    && call["status"]["state"] == "waiting_for_guest"
                    && let Some(url) = call["status"]["join_url"].as_str()
                    && Some(url) != old
                {
                    return url.to_owned();
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Call did not publish an invite while waiting for the guest")
}

async fn line(reader: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    timeout(WAIT, reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    line
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_02_http_xml_and_tcp_tally_control_full_studio() {
    let studio = boot().await;
    let addr = studio.http_addr().unwrap();
    let snapshot = studio.store().load_snapshot();
    let (bars, motion) = (snapshot.inputs[0].id, snapshot.inputs[1].id);
    let xml = http(addr, "/api/").await;
    assert!(xml.contains("<active>1</active>"));
    assert!(xml.contains("<preview>2</preview>"));
    let mut tcp = BufReader::new(
        TcpStream::connect(studio.tcp_addr().unwrap())
            .await
            .unwrap(),
    );
    assert!(line(&mut tcp).await.starts_with("VERSION OK OpenMix "));
    tcp.write_all(b"SUBSCRIBE TALLY\r\n").await.unwrap();
    assert_eq!(line(&mut tcp).await, "SUBSCRIBE OK TALLY\r\n");
    assert_eq!(line(&mut tcp).await, "TALLY OK 12\r\n");

    http(addr, "/api/?Function=Cut").await;
    assert_eq!(line(&mut tcp).await, "TALLY OK 21\r\n");
    http(addr, "/api/?Function=OverlayInput1In&Input=1").await;
    assert_eq!(line(&mut tcp).await, "TALLY OK 11\r\n");
    let xml = http(addr, "/api/").await;
    assert!(xml.contains("<active>2</active>"));
    assert!(xml.contains("<preview>1</preview>"));
    assert!(xml.contains("<overlay number=\"1\">1</overlay>"), "{xml}");
    let snapshot = studio.store().load_snapshot();
    assert_eq!(snapshot.mix(MixId::Main).program, Some(motion));
    assert_eq!(snapshot.mix(MixId::Main).preview, Some(bars));
    assert_eq!(snapshot.overlays[0].input, Some(bars));
    finish(studio).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_03_ui_backend_commands_shortcuts_and_preset_roundtrip() {
    let studio = boot().await;
    let backend = studio.backend();
    let snapshot = backend.snapshot();
    let (bars, motion) = (snapshot.inputs[0].id, snapshot.inputs[1].id);
    backend
        .dispatch_core(CoreCommand::Cut { mix: MixId::Main })
        .unwrap();
    backend
        .dispatch_core(CoreCommand::SetInputVolume {
            id: motion,
            volume: 50.0,
        })
        .unwrap();
    backend
        .dispatch_core(CoreCommand::OverlayToggle {
            channel: OverlayChannel::Channel1,
            input: bars,
        })
        .unwrap();
    until(|| {
        let snapshot = backend.snapshot();
        snapshot.mix(MixId::Main).program == Some(motion)
            && (snapshot.inputs[1].audio.volume - 50.0).abs() < f32::EPSILON
            && snapshot.overlays[0].input == Some(bars)
    })
    .await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roundtrip.omx.json");
    backend.save_preset(&path, "Test Studio").unwrap();
    until(|| {
        backend
            .poll_notices()
            .contains(&UiNotice::PresetSaved { path: path.clone() })
    })
    .await;
    assert!(!backend.snapshot().preset_dirty);

    let event = UiKeyEvent {
        key: "Space".into(),
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };
    backend
        .apply_shortcut_edit(ShortcutEdit::Upsert(ShortcutRule {
            id: None,
            enabled: true,
            trigger: RuleTrigger::Keyboard(event.clone()),
            function: "Cut".into(),
            input: None,
            value: String::new(),
            duration_ms: 0,
            delay_ms: 0,
            mix: MixId::Main,
        }))
        .unwrap();
    assert_eq!(backend.forward_key_event(event), ShortcutHandled::Consumed);
    until(|| backend.snapshot().mix(MixId::Main).program == Some(bars)).await;

    backend.dispatch_core(CoreCommand::ResetStudio).unwrap();
    until(|| backend.snapshot().inputs.is_empty()).await;
    backend.open_preset(&path).unwrap();
    until(|| backend.poll_events().iter().any(|event| matches!(&event.kind, StudioEventKind::PresetLoaded { name } if name == "Test Studio"))).await;
    let snapshot = backend.snapshot();
    assert_eq!(snapshot.mix(MixId::Main).program, Some(motion));
    assert_eq!(snapshot.mix(MixId::Main).preview, Some(bars));
    assert!((snapshot.inputs[1].audio.volume - 50.0).abs() < f32::EPSILON);
    assert!(!snapshot.preset_dirty);
    finish(studio).await;
}

type WebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmed_replacement_checks_candidates_and_waits_for_shutdown() {
    use openmix_ui::{GuardFailure, SessionAction};
    let studio = boot().await;
    let backend = studio.backend();
    let original = backend.snapshot();
    let before = backend.session_guard();
    backend
        .dispatch_core(CoreCommand::SetFullscreen {
            output_index: 2,
            active: true,
        })
        .unwrap();
    assert!(backend.session_guard().is_protected());
    until(|| backend.snapshot().outputs.fullscreen.output_2_active).await;
    backend.submit_session(SessionAction::New, before).unwrap();
    until(|| {
        backend
            .poll_notices()
            .contains(&UiNotice::GuardFailed(GuardFailure::Changed))
    })
    .await;
    let live = backend.session_guard();
    let dir = tempfile::tempdir().unwrap();
    let invalid = dir.path().join("broken.json");
    std::fs::write(&invalid, b"{").unwrap();
    backend
        .submit_session(SessionAction::Open(invalid), live)
        .unwrap();
    until(|| {
        backend
            .poll_notices()
            .iter()
            .any(|notice| matches!(notice, UiNotice::SessionFailed(_)))
    })
    .await;
    assert!(backend.snapshot().outputs.fullscreen.output_2_active);
    assert_eq!(backend.snapshot().inputs[0].id, original.inputs[0].id);
    backend
        .submit_session(SessionAction::New, backend.session_guard())
        .unwrap();
    until(|| backend.poll_notices().contains(&UiNotice::SessionReset)).await;
    assert_eq!(backend.snapshot().inputs, []);
    assert!(!backend.session_guard().is_protected());
    backend.submit_session(SessionAction::Close, live).unwrap();
    until(|| {
        backend
            .poll_notices()
            .contains(&UiNotice::GuardFailed(GuardFailure::Changed))
    })
    .await;
    finish(studio).await;
}

async fn ws_until(ws: &mut WebSocket, predicate: impl Fn(&Value) -> bool) -> Value {
    timeout(WAIT, async {
        loop {
            let frame = ws.next().await.unwrap().unwrap();
            if let Message::Text(text) = frame {
                let value = serde_json::from_str(&text).unwrap();
                if predicate(&value) {
                    return value;
                }
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_04_ws_events_and_graceful_shutdown() {
    let studio = boot().await;
    let http = studio.http_addr().unwrap();
    let tcp = studio.tcp_addr().unwrap();
    let (mut ws, _) = connect_async(format!("ws://{http}/api/v1/ws"))
        .await
        .unwrap();
    let initial = ws_until(&mut ws, |value| value["type"] == "snapshot").await;
    let snapshot = studio.store().load_snapshot();
    assert_eq!(
        initial["snapshot"]["mixes"][0]["program"],
        json!(snapshot.inputs[0].id)
    );
    ws.send(Message::Text(
        json!({"type":"function","id":"e2e","function":"Cut"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    ws_until(&mut ws, |value| {
        value["type"] == "ack" && value["id"] == "e2e"
    })
    .await;
    let event = ws_until(&mut ws, |value| {
        value["event"].get("TransitionCompleted").is_some()
    })
    .await;
    assert!(event["revision"].as_u64() > initial["revision"].as_u64());
    assert_eq!(
        studio.store().load_snapshot().mix(MixId::Main).program,
        Some(snapshot.inputs[1].id)
    );
    let start = Instant::now();
    studio.shutdown_signal().cancel();
    finish(studio).await;
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(TcpStream::connect(http).await.is_err());
    assert!(TcpStream::connect(tcp).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_title_tracks_http_configured_feed_through_the_studio_gateway() {
    let studio = boot().await;
    let addr = studio.http_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lineup.json");
    std::fs::write(&path, r#"[{"guest":"Ana"},{"guest":"Bruno"}]"#).unwrap();
    let id = InputId::new();
    studio
        .backend()
        .dispatch_core(CoreCommand::AddInput {
            id: Some(id),
            title: "Guest".into(),
            short_title: None,
            category: openmix_core::InputCategory::None,
            source: openmix_core::InputSourceConfig::Title {
                template_path: "builtin://lower-third-clean".into(),
            },
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
    until(|| studio.store().load_snapshot().contains_input(id)).await;
    let headers = "Content-Type: application/json\r\n";
    let result = http_request(addr,"POST","/api/v1/data-sources",headers,
        &json!({"name":"Lineup","enabled":true,"kind":{"kind":"json_file","path":path,"poll_interval_ms":60000}}).to_string(),200).await;
    let source = serde_json::from_str::<Value>(&result).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    http_request(addr,"POST","/api/v1/data-bindings",headers,
        &json!({"source_id":source,"input_id":id,"field_name":"headline","target_kind":"Text","selector":"guest","format_template":"Guest {value}"}).to_string(),200).await;
    let shows = |text: &str| {
        studio
            .store()
            .load_snapshot()
            .input_by_id(id)
            .unwrap()
            .dynamic_fields
            .text
            .get("headline")
            .is_some_and(|s| s == text)
    };
    until(|| shows("Guest Ana")).await;
    http_request(
        addr,
        "POST",
        &format!("/api/v1/data-sources/{source}/row"),
        headers,
        r#"{"delta":1}"#,
        200,
    )
    .await;
    until(|| shows("Guest Bruno")).await;
    finish(studio).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broadcast_audio_live_sidechain_and_preset_reload() {
    let sandbox = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let mut config = studio_config();
    config.api.preset_sandbox_dir = Some(sandbox.path().into());
    let studio = boot_with(config).await;
    let addr = studio.http_addr().unwrap();
    let _stop_on_panic = studio.shutdown_signal().drop_guard();
    let key = studio.store().load_snapshot().inputs[1].id;
    // Animated bars produce a continuous reference tone for the bed.
    let bed = InputId::new();
    studio
        .backend()
        .dispatch_core(CoreCommand::AddInput {
            id: Some(bed),
            title: "Music bed".into(),
            short_title: None,
            category: openmix_core::InputCategory::None,
            source: openmix_core::InputSourceConfig::TestPattern {
                pattern: openmix_core::TestPatternKind::SmpteBars,
                animated: true,
            },
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
    until(|| studio.store().load_snapshot().contains_input(bed)).await;
    studio
        .backend()
        .dispatch_core(CoreCommand::SetInputAutoMix {
            id: bed,
            enabled: false,
        })
        .unwrap();
    let post = async |path: &str, body: Value| {
        http_request(
            addr,
            "POST",
            path,
            "Content-Type: application/json\r\n",
            &body.to_string(),
            200,
        )
        .await;
    };
    let get = async |path: &str| serde_json::from_str::<Value>(&http(addr, path).await).unwrap();
    post(
        "/api/v1/audio/dsp/preset",
        json!({"target":{"Input":key},"preset":"BroadcastVoice"}),
    )
    .await;
    let mut dsp = get("/api/v1/audio/dsp/input/2").await["dsp"].clone();
    dsp["pro"]["deesser"]["freq_hz"] = json!(7000.0);
    dsp["pro"]["eq_bands"][1]["gain_db"] = json!(-2.0);
    post("/api/v1/audio/dsp/input/2", dsp.clone()).await;
    post(
        "/api/v1/audio/loudness-target",
        json!({"standard":"Custom","target_lufs":-19.0}),
    )
    .await;
    post("/api/v1/audio/loudness/reset", json!({})).await;
    post(
        "/api/v1/audio/dsp/preset",
        json!({"target":{"Input":bed},"preset":"MusicBed"}),
    )
    .await;
    // The built-in clapper is a deterministic key even on machines without a microphone.
    post(
        "/api/v1/audio/ducking",
        json!({"enabled":true,"rules":[{
            "id":Uuid::new_v4().to_string(),"name":"Clapper","source":{"Input":key},
            "target":{"Input":bed},"threshold_db":-55.0,"attack_ms":2.0,"hold_ms":1500.0
        }]}),
    )
    .await;
    until(|| {
        studio
            .store()
            .load_meters()
            .inputs
            .get(&bed)
            .is_some_and(|reading| reading.duck_reduction_db < -6.0 && reading.peak_left > 0.0)
    })
    .await;
    let state = get("/api/v1/state?meters=true").await;
    assert!(
        state["meters"]["inputs"][bed.to_string()]["duck_reduction_db"]
            .as_f64()
            .unwrap()
            < -6.0
    );
    http(addr, "/api/?Function=SavePreset&Value=broadcast.omx.json").await;
    http(addr, "/api/?Function=ToggleDucking").await;
    assert_eq!(get("/api/v1/audio/ducking").await["enabled"], false);
    http(addr, "/api/?Function=OpenPreset&Value=broadcast.omx.json").await;
    assert_eq!(get("/api/v1/audio/ducking").await["enabled"], true);
    assert_eq!(
        get("/api/v1/audio/loudness-target").await["target"]["target_lufs"],
        -19.0
    );
    assert_eq!(get("/api/v1/audio/dsp/input/2").await["dsp"], dsp);
    finish(studio).await;
}
