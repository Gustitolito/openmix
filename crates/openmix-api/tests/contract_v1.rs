#[path = "support/http.rs"]
mod http_support;

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use futures_util::StreamExt;
use http_support::{get, http, http_with_host};
use openmix_api::{
    ApiAuthConfig, ApiConfig, ApiServer, ApiServerHandle, AuthMode, TestEngineActor,
};
use openmix_core::{
    CoreCommand, InputCategory, InputSourceConfig, ProductionSettings, StudioEngine,
};
use quick_xml::{Reader, events::Event};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
use tokio_util::sync::CancellationToken;

const DEADLINE: Duration = Duration::from_secs(3);
const TOKEN: &str = "contract-test-token";
const AUTH: &str = "Authorization: Bearer contract-test-token\r\n";
const PREFIX: &str = "/api/v1";
const VERSION_HEADER: &str = "x-openmix-api-version";

struct Fixture {
    server: ApiServerHandle,
    shutdown: CancellationToken,
    actor: JoinHandle<()>,
    program: openmix_core::InputId,
}

impl Fixture {
    async fn start() -> Self {
        let config = ApiConfig {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            tcp_bind: "127.0.0.1:0".parse().unwrap(),
            auth: ApiAuthConfig {
                mode: AuthMode::BearerToken {
                    token: TOKEN.to_owned(),
                },
                allow_unauthenticated_health: true,
            },
            ..ApiConfig::default()
        };
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let program = openmix_core::InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(program),
                title: "Program".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Blank,
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
        let shutdown = CancellationToken::new();
        let (sink, actor) = TestEngineActor::spawn_with_cadence(
            engine,
            shutdown.clone(),
            Duration::from_secs(60),
            256,
        );
        let server = ApiServer::serve(config, Arc::new(sink), None, shutdown.child_token())
            .await
            .unwrap();
        Self {
            server,
            shutdown,
            actor,
            program,
        }
    }

    async fn get(&self, resource: &str) -> http_support::Http {
        http(
            self.server.http_addr,
            "GET",
            &format!("{PREFIX}/{resource}"),
            AUTH,
            "",
        )
        .await
    }

    async fn stop(self) {
        self.shutdown.cancel();
        timeout(DEADLINE, self.server.wait())
            .await
            .unwrap()
            .unwrap();
        timeout(DEADLINE, self.actor).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn version_and_health_preserve_auth_and_advertise_the_contract() {
    let fixture = Fixture::start().await;
    let health = get(&fixture.server, "/api/v1/health").await;
    assert_eq!(health.status(), 200);
    assert_eq!(health.header(VERSION_HEADER), Some("1"));
    let health = health.json();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health["api_version"], "1.0");
    assert_eq!(health["preset_schema_version"], 1);
    for key in ["revision", "clock_us", "ws_clients", "tcp_clients"] {
        assert!(health[key].is_u64(), "{key}");
    }
    for path in ["/api/v1/version", "/api/v1/diagnostics"] {
        let unauthenticated = get(&fixture.server, path).await;
        assert_eq!(unauthenticated.status(), 401);
        assert_eq!(unauthenticated.header(VERSION_HEADER), Some("1"));
        assert_eq!(unauthenticated.json()["error"]["code"], "Unauthorized");
    }
    let version = fixture.get("version").await;
    assert_eq!(version.status(), 200);
    assert_eq!(version.header(VERSION_HEADER), Some("1"));
    assert_eq!(
        version.json(),
        json!({
            "app_version":env!("CARGO_PKG_VERSION"), "api_version":"1.0", "api_major":1,
            "preset_format":"openmix-preset", "preset_schema_version":1, "plugin_abi_version":1,
            "protocols":{"http_json":"1.0","legacy_xml":"1.0","websocket":"1.0","tcp_tally":"1.0"},
            "capabilities":[
                "switcher", "overlays", "extended_overlays", "audio_mixer", "recording", "iso_recording", "streaming",
                "openmix_call", "fullscreen_outputs", "web_controller", "animated_titles",
                "live_data_sources", "instant_replay", "virtual_camera", "web_browser", "ptz",
                "media_plugins", "app_audio", "media_trim", "media_cues", "rundown", "multiview_24", "iso_audio_buses", "replay_quad_view", "config_history", "dual_canvas",
                "omt_transport", "reference_plugins", "live_captions", "closed_captions_cea608", "voice_auto_switch",
                "broadcast_audio_dsp", "audio_auto_ducking", "macros", "native_osc", "native_midi",
            ],
        })
    );
    fixture.stop().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "contract test checks state cache, errors, catalog, and Track B additive routes"
)]
async fn state_cache_errors_and_catalog_keep_their_wire_shape() {
    let fixture = Fixture::start().await;
    let addr = fixture.server.http_addr;
    let state = http(
        addr,
        "GET",
        "/api/v1/state",
        &format!("{AUTH}Origin: http://localhost\r\n"),
        "",
    )
    .await;
    assert_eq!(state.status(), 200);
    assert_eq!(state.header(VERSION_HEADER), Some("1"));
    let exposed: BTreeSet<_> = state
        .header("access-control-expose-headers")
        .unwrap()
        .split(',')
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    assert_eq!(
        exposed,
        ["etag".to_owned(), VERSION_HEADER.to_owned()].into()
    );
    let revision = state.json()["revision"].as_u64().unwrap();
    let etag = format!("\"{revision}\"");
    assert_eq!(state.header("etag"), Some(etag.as_str()));
    let cached = http(
        addr,
        "GET",
        "/api/v1/state",
        &format!("{AUTH}If-None-Match: W/{etag}\r\n"),
        "",
    )
    .await;
    assert_eq!(cached.status(), 304);
    assert_eq!(cached.header(VERSION_HEADER), Some("1"));
    assert_eq!(cached.header("etag"), Some(etag.as_str()));
    assert_eq!(cached.body, "");

    let error = http(
        addr,
        "POST",
        "/api/v1/command",
        &format!("{AUTH}Content-Type: application/json\r\n"),
        r#"{"kind":"invalid"}"#,
    )
    .await;
    assert_eq!(error.status(), 400);
    assert_eq!(error.header(VERSION_HEADER), Some("1"));
    let error = error.json();
    assert_eq!(error["ok"], false);
    assert_eq!(error["error"]["code"], "InvalidParameter");
    assert_eq!(error["error"]["field"], "kind");
    assert_eq!(error["error"]["code"], error["code"]);
    assert_eq!(error["error"]["message"], error["message"]);
    assert_ne!(error["message"].as_str().unwrap(), "");
    let unknown = fixture.get("unknown").await;
    assert_eq!(unknown.status(), 404);
    assert_eq!(unknown.header(VERSION_HEADER), Some("1"));
    let blocked = http_with_host(addr, "blocked.example", "GET", "/api/v1/health", "", "").await;
    assert_eq!(blocked.status(), 403);
    assert_eq!(blocked.header(VERSION_HEADER), Some("1"));

    let catalog = fixture.get("functions").await;
    assert_eq!(catalog.status(), 200);
    let catalog = catalog.json();
    let mut names = BTreeSet::new();
    for function in catalog.as_array().unwrap() {
        let name = function["name"].as_str().unwrap();
        assert_ne!(name, "");
        assert!(names.insert(name));
        assert_ne!(function["category"].as_str().unwrap(), "");
        assert!(function["parameters"].is_array());
    }
    for required in include_str!("support/function_names_v1.txt").lines() {
        assert!(names.contains(required), "missing {required}");
    }
    for channel in 5..=8 {
        for suffix in ["", "In", "Out", "Off", "Zoom", "Last"] {
            assert!(names.contains(format!("OverlayInput{channel}{suffix}").as_str()));
        }
        assert!(names.contains(format!("PreviewOverlayInput{channel}").as_str()));
        assert!(names.contains(format!("Stinger{channel}").as_str()));
    }
    for name in [
        "UndoConfig",
        "RedoConfig",
        "ReplaySetQuadView",
        "ReplayToggleQuadView",
        "ApplyAudioDspPreset",
        "SetDuckingEnabled",
        "ToggleDucking",
        "ResetLoudness",
        "RunMacro",
        "StopMacro",
        "StopAllMacros",
    ] {
        assert!(names.contains(name), "missing function {name}");
    }
    for route in [
        "/api/v1/macros",
        "/api/v1/activators",
        "/api/v1/automation/midi-osc",
    ] {
        let resp = http(addr, "GET", route, AUTH, "").await;
        assert_eq!(resp.status(), 200, "route {route}");
        assert_eq!(resp.header(VERSION_HEADER), Some("1"), "route {route}");
    }
    let rescan = http(addr, "POST", "/api/v1/automation/midi/rescan", AUTH, "").await;
    assert_eq!(rescan.status(), 200);
    assert_eq!(rescan.header(VERSION_HEADER), Some("1"));
    let json_hdr = format!("{AUTH}Content-Type: application/json\r\n");
    let m_id = uuid::Uuid::new_v4();
    let m_create = http(
        addr,
        "POST",
        "/api/v1/macros",
        &json_hdr,
        &json!({"id": m_id, "name": "Contract Macro", "steps": []}).to_string(),
    )
    .await;
    assert_eq!(m_create.status(), 200);
    assert_eq!(m_create.header(VERSION_HEADER), Some("1"));
    let m_del = http(addr, "DELETE", &format!("/api/v1/macros/{m_id}"), AUTH, "").await;
    assert_eq!(m_del.status(), 204);
    assert_eq!(m_del.header(VERSION_HEADER), Some("1"));
    let a_id = uuid::Uuid::new_v4();
    let a_create = http(
        addr,
        "POST",
        "/api/v1/activators",
        &json_hdr,
        &json!({
            "id": a_id,
            "kind": "Recording",
            "target": {"OscOut": {"target_addr": "127.0.0.1:9001", "address": "/tally/rec"}}
        })
        .to_string(),
    )
    .await;
    assert_eq!(a_create.status(), 200);
    assert_eq!(a_create.header(VERSION_HEADER), Some("1"));
    let a_del = http(
        addr,
        "DELETE",
        &format!("/api/v1/activators/{a_id}"),
        AUTH,
        "",
    )
    .await;
    assert_eq!(a_del.status(), 204);
    assert_eq!(a_del.header(VERSION_HEADER), Some("1"));
    let mo = http(
        addr,
        "POST",
        "/api/v1/automation/midi-osc",
        &json_hdr,
        r#"{"osc_enabled":false,"midi_enabled":false}"#,
    )
    .await;
    assert_eq!(mo.status(), 200);
    assert_eq!(mo.header(VERSION_HEADER), Some("1"));
    assert!(mo.json()["backend_status"].is_object());
    fixture.stop().await;
}

#[tokio::test]
async fn replay_quad_and_history_are_additive_v1_operations() {
    let fixture = Fixture::start().await;
    let addr = fixture.server.http_addr;
    let headers = format!("{AUTH}Content-Type: application/json\r\n");
    let response = http(
        addr,
        "POST",
        "/api/v1/replay/config",
        &headers,
        r#"{"camera_storage_directories":{"2":"replay-secondary"}}"#,
    )
    .await;
    assert_eq!(response.status(), 200);
    let response = http(
        addr,
        "POST",
        "/api/v1/replay/channel/b/transport",
        &headers,
        r#"{"action":"quad_view","enabled":true}"#,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        fixture.get("replay").await.json()["channels"][1]["quad_view"],
        true
    );
    let response = http(addr, "POST", "/api/v1/history/undo", AUTH, "").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json()["events"][0]["kind"]["ConfigHistoryApplied"]["action"],
        "SetReplayConfig"
    );
    let replay = fixture.get("replay").await.json();
    assert!(replay["config"].get("camera_storage_directories").is_none());
    assert_eq!(replay["channels"][1]["quad_view"], true);

    let response = http(addr, "GET", "/api?Function=RedoConfig", AUTH, "").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        fixture.get("replay").await.json()["config"]["camera_storage_directories"]["2"],
        "replay-secondary"
    );
    let response = http(
        addr,
        "GET",
        "/api?Function=ReplayToggleQuadView&Channel=b",
        AUTH,
        "",
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        fixture.get("replay").await.json()["channels"][1]["quad_view"],
        false
    );

    let response = http(addr, "POST", "/api/v1/history/undo", AUTH, "").await;
    assert_eq!(response.status(), 200);
    let response = http(addr, "POST", "/api/v1/history/undo", AUTH, "").await;
    assert_eq!(response.status(), 409);
    assert_eq!(response.json()["error"]["code"], "CoreConflict");
    fixture.stop().await;
}

#[tokio::test]
async fn legacy_xml_has_the_frozen_root_and_sections() {
    let fixture = Fixture::start().await;
    let xml = http(fixture.server.http_addr, "GET", "/api", AUTH, "").await;
    assert_eq!(xml.status(), 200);
    assert_eq!(xml.header(VERSION_HEADER), None);
    let mut reader = Reader::from_str(&xml.body);
    let mut tags = BTreeSet::new();
    let mut depth = 0;
    loop {
        match reader.read_event().unwrap() {
            Event::Start(tag) => {
                if depth == 0 {
                    assert_eq!(tag.name().as_ref(), b"openmix");
                } else if depth == 1 {
                    tags.insert(String::from_utf8(tag.name().as_ref().to_vec()).unwrap());
                }
                depth += 1;
            }
            Event::Empty(tag) if depth == 1 => {
                tags.insert(String::from_utf8(tag.name().as_ref().to_vec()).unwrap());
            }
            Event::End(_) => depth -= 1,
            Event::Eof => break,
            _ => {}
        }
    }
    for name in [
        "inputs",
        "overlays",
        "mix",
        "audio",
        "replay",
        "recording",
        "streaming",
        "external",
        "fullscreen",
        "fadeToBlack",
    ] {
        assert!(tags.contains(name), "missing XML element {name}");
    }
    fixture.stop().await;
}

#[tokio::test]
async fn live_transports_and_diagnostics_share_the_studio() {
    let fixture = Fixture::start().await;
    let initial = fixture.get("diagnostics").await.json();
    let mut request = format!("ws://{}/api/v1/ws", fixture.server.http_addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    request
        .headers_mut()
        .insert("sec-websocket-protocol", "openmix-v1".parse().unwrap());
    let (mut ws, upgrade) = timeout(DEADLINE, connect_async(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(upgrade.headers()[VERSION_HEADER], "1");
    assert_eq!(upgrade.headers()["sec-websocket-protocol"], "openmix-v1");
    let frame = timeout(DEADLINE, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(frame["type"], "snapshot");
    assert_eq!(
        frame["hello"],
        json!({"type":"hello","api_version":"1.0","api_major":1})
    );
    assert_eq!(frame["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(frame["revision"], frame["snapshot"]["revision"]);
    assert_eq!(frame["snapshot"]["inputs"][0]["id"], json!(fixture.program));
    assert!(frame["meters"].is_object());

    let mut tcp = BufReader::new(TcpStream::connect(fixture.server.tcp_addr).await.unwrap());
    assert_eq!(line(&mut tcp).await, "VERSION OK OpenMix 0.1.0\r\n");
    assert_eq!(
        exchange(&mut tcp, &format!("AUTH {TOKEN}")).await,
        "AUTH OK\r\n"
    );
    assert_eq!(
        exchange(&mut tcp, "VERSION").await,
        "VERSION OK OpenMix 0.1.0\r\n"
    );
    assert_eq!(exchange(&mut tcp, "TALLY").await, "TALLY OK 1\r\n");
    assert_eq!(
        exchange(&mut tcp, "SUBSCRIBE TALLY").await,
        "SUBSCRIBE OK TALLY\r\n"
    );
    assert_eq!(line(&mut tcp).await, "TALLY OK 1\r\n");

    let diagnostic = fixture.get("diagnostics").await;
    assert_eq!(diagnostic.status(), 200);
    assert_eq!(diagnostic.header(VERSION_HEADER), Some("1"));
    let diagnostic = diagnostic.json();
    assert_eq!(diagnostic["app_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(diagnostic["api_version"], "1.0");
    assert!(diagnostic["uptime_ms"].as_u64().unwrap() >= initial["uptime_ms"].as_u64().unwrap());
    assert!(diagnostic["revision"].is_u64());
    assert!(diagnostic["clock_us"].is_u64());
    assert_eq!(diagnostic["input_count"], 1);
    assert_eq!(diagnostic["active_program_input"], json!(fixture.program));
    assert_eq!(diagnostic["ws_clients"], 1);
    assert_eq!(diagnostic["tcp_clients"], 1);
    assert_eq!(diagnostic["streaming_active_channels"], 0);
    for key in [
        "recording_active",
        "iso_active",
        "virtual_camera_active",
        "replay_recording",
        "replay_playing",
    ] {
        assert_eq!(diagnostic[key], false, "{key}");
    }
    drop((ws, tcp));
    fixture.stop().await;
}

async fn line(tcp: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    assert_ne!(
        timeout(DEADLINE, tcp.read_line(&mut line))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    line
}

async fn exchange(tcp: &mut BufReader<TcpStream>, command: &str) -> String {
    tcp.get_mut()
        .write_all(format!("{command}\r\n").as_bytes())
        .await
        .unwrap();
    line(tcp).await
}

#[tokio::test]
async fn operator_actions_require_auth_and_share_rundown_and_trim_state() {
    use openmix_core::{CueId, InputId, RundownCue, RundownCueAction};
    let f = Fixture::start().await;
    let addr = f.server.http_addr;
    let post = async |resource: &str, body: Value| {
        let response = http(
            addr,
            "POST",
            &format!("{PREFIX}/{resource}"),
            &format!("{AUTH}Content-Type: application/json\r\n"),
            &body.to_string(),
        )
        .await;
        assert_eq!(response.status(), 200, "{resource}: {:?}", response.json());
        response.json()
    };
    for url in ["rundown", "media-jobs/analysis/1"] {
        assert_eq!(
            get(&f.server, &format!("{PREFIX}/{url}")).await.status(),
            401
        );
    }
    let clip = InputId::new();
    let add = CoreCommand::AddInput {
        id: Some(clip),
        title: "Film".into(),
        short_title: None,
        category: InputCategory::None,
        source: InputSourceConfig::VideoFile {
            path: "film.mp4".into(),
        },
        insert_at: None,
        auto_assign_bus: false,
    };
    post("command", json!({"kind":"core","command":add})).await;
    let point = CueId::new();
    post(&format!("inputs/{clip}/trim"),json!({"mark_in_ms":100,"mark_out_ms":3200,"skip_segments":[{"start_ms":300,"end_ms":800}],"cues":[{"id":point,"position_ms":350,"label":"Intro"}]})).await;
    post(
        "command",
        json!({"kind":"function","Function":"JumpToCue","Input":clip,"Value":point}),
    )
    .await;
    assert_eq!(
        f.get("state").await.json()["inputs"][1]["playback"]["position_ms"],
        800
    );
    let cue = RundownCue::new(CueId::new(), "Welcome", RundownCueAction::SegmentMarker);
    post("rundown/cues", json!({"cue":cue})).await;
    post("command", json!({"kind":"function","Function":"RundownGo"})).await;
    let active = f.get("rundown").await.json();
    assert_eq!(active["status"], "running");
    assert_eq!(active["active_cue_id"], json!(cue.id));
    post("rundown/hold", json!({"enabled":true})).await;
    assert_eq!(f.get("state").await.json()["rundown"]["status"], "held");
    post("rundown/stop", json!({})).await;
    assert_eq!(f.get("rundown").await.json()["status"], "idle");
    f.stop().await;
}

#[tokio::test]
async fn extended_overlays_share_named_functions_xml_and_tcp_activators() {
    let fixture = Fixture::start().await;
    let mut stream = BufReader::new(TcpStream::connect(fixture.server.tcp_addr).await.unwrap());
    assert_eq!(line(&mut stream).await, "VERSION OK OpenMix 0.1.0\r\n");
    assert_eq!(
        exchange(&mut stream, &format!("AUTH {TOKEN}")).await,
        "AUTH OK\r\n"
    );
    assert_eq!(
        exchange(&mut stream, "SUBSCRIBE ACTS").await,
        "SUBSCRIBE OK ACTS\r\n"
    );
    let addr = fixture.server.http_addr;
    for channel in 5..=8 {
        let path = format!("/api?Function=OverlayInput{channel}In&Input=1");
        assert_eq!(http(addr, "GET", &path, AUTH, "").await.status(), 200);
        let mut expected = BTreeSet::from([
            format!("ACTS OK Overlay{channel} 1 1\r\n"),
            format!("ACTS OK Overlay{channel}Any 1\r\n"),
        ]);
        timeout(DEADLINE, async {
            while !expected.is_empty() {
                expected.remove(&line(&mut stream).await);
            }
        })
        .await
        .unwrap();
    }

    let xml = http(addr, "GET", "/api", AUTH, "").await;
    let overlays = xml
        .body
        .split_once("<overlays>")
        .unwrap()
        .1
        .split_once("</overlays>")
        .unwrap()
        .0;
    let mut reader = Reader::from_str(overlays);
    let mut numbers = Vec::new();
    loop {
        match reader.read_event().unwrap() {
            Event::Start(tag) | Event::Empty(tag) if tag.name().as_ref() == b"overlay" => {
                let attr = tag.try_get_attribute("number").unwrap().unwrap();
                numbers.push(
                    std::str::from_utf8(attr.value.as_ref())
                        .unwrap()
                        .parse::<u8>()
                        .unwrap(),
                );
            }
            Event::Eof => break,
            _ => {}
        }
    }
    assert_eq!(numbers, (1..=8).collect::<Vec<_>>());
    drop(stream);
    fixture.stop().await;
}

#[tokio::test]
async fn caption_routes_and_named_functions() {
    let fixture = Fixture::start().await;
    let post = async |resource: &str, body: Value| {
        let response = http(
            fixture.server.http_addr,
            "POST",
            &format!("{PREFIX}/{resource}"),
            &format!("{AUTH}Content-Type: application/json\r\n"),
            &body.to_string(),
        )
        .await;
        assert_eq!(response.header(VERSION_HEADER), Some("1"));
        response
    };
    let initial = fixture.get("captions").await;
    assert_eq!(initial.header(VERSION_HEADER), Some("1"));
    assert_eq!(initial.json()["config"]["enabled"], false);
    let config = json!({
        "enabled": true,
        "stt_endpoint_url": "http://a:secret@localhost/inference?token=secret"
    });
    assert_eq!(post("captions/config", config).await.status(), 200);
    assert_eq!(
        post("captions/text", json!({"text":"Hello","speaker":"Ana"}))
            .await
            .status(),
        200
    );
    let state = fixture.get("captions").await.json();
    assert!(!state.to_string().contains("secret"));
    assert_eq!(state["runtime"]["active_lines"][0], "Ana: Hello");
    assert_eq!(post("captions/clear", json!({})).await.status(), 200);
    for (name, params) in [
        ("SetCaptionsEnabled", json!({"Value":"false"})),
        ("ToggleCaptions", json!({})),
        (
            "PushCaptionText",
            json!({"Value":"Hi","SelectedName":"Sam"}),
        ),
        ("ClearCaptions", json!({})),
    ] {
        assert_eq!(
            post(
                "command",
                json!({"kind":"function","function":name,"params":params})
            )
            .await
            .status(),
            200
        );
    }
    fixture.stop().await;
}

#[tokio::test]
async fn dual_canvas_routes_and_named_functions() {
    let fixture = Fixture::start().await;
    let post = async |resource: &str, body: Value| {
        http(
            fixture.server.http_addr,
            "POST",
            &format!("{PREFIX}/{resource}"),
            &format!("{AUTH}Content-Type: application/json\r\n"),
            &body.to_string(),
        )
        .await
    };
    let canvas = "outputs/dual-canvas";
    assert_eq!(fixture.get(canvas).await.json()["enabled"], false);
    let ack = post(canvas, json!({"enabled":true,"follow_main_program":false})).await;
    assert_eq!(ack.status(), 200);
    assert!(
        ack.json()["events"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    );
    for (name, params) in [
        ("SetDualCanvasEnabled", json!({"Value":"false"})),
        ("ToggleDualCanvas", json!({})),
        ("SetDualCanvasProgram", json!({"Input":fixture.program})),
        ("SetDualCanvasSafeArea", json!({"Value":"Reels"})),
    ] {
        assert_eq!(
            post(
                "command",
                json!({"kind":"function","function":name,"params":params})
            )
            .await
            .status(),
            200
        );
    }
    let framing = format!("{canvas}/framing/{}", fixture.program);
    assert_eq!(
        post(&framing, json!({"fit_mode":"Letterbox"}))
            .await
            .status(),
        200
    );
    let read = fixture.get(canvas).await.json();
    assert_eq!(read["enabled"], true);
    assert_eq!(read["safe_area"], "Reels");
    assert_eq!(read["program_input"], json!(fixture.program));
    assert_eq!(
        read["input_framings"][fixture.program.to_string()]["fit_mode"],
        "Letterbox"
    );
    assert_eq!(
        http(
            fixture.server.http_addr,
            "DELETE",
            &format!("{PREFIX}/{framing}"),
            AUTH,
            ""
        )
        .await
        .status(),
        200
    );
    assert!(
        fixture
            .get(canvas)
            .await
            .json()
            .get("input_framings")
            .is_none()
    );
    assert_eq!(post(canvas, json!({"width":701})).await.status(), 422);
    fixture.stop().await;
}

async fn post_json(fixture: &Fixture, resource: &str, body: Value) -> http_support::Http {
    http(
        fixture.server.http_addr,
        "POST",
        &format!("{PREFIX}/{resource}"),
        &format!("{AUTH}Content-Type: application/json\r\n"),
        &body.to_string(),
    )
    .await
}

#[tokio::test]
async fn auto_switch_routes_validate_arm_and_resume() {
    let fixture = Fixture::start().await;
    let unauthenticated = http(
        fixture.server.http_addr,
        "GET",
        &format!("{PREFIX}/auto-switch"),
        "",
        "",
    )
    .await;
    assert_eq!(unauthenticated.status(), 401);
    let initial = fixture.get("auto-switch").await;
    assert_eq!(initial.status(), 200);
    assert_eq!(initial.header(VERSION_HEADER), Some("1"));
    assert_eq!(initial.json()["config"]["enabled"], false);
    assert_eq!(initial.json()["runtime"]["status"], "Disabled");

    let id = fixture.program;
    let config = json!({
        "speakers":[{"camera_input":id,"audio_input":id,"label":"Host"}],
        "wide_shot_input":id, "activation_threshold_db":-40.0
    });
    let ack = post_json(&fixture, "auto-switch", config).await;
    assert_eq!(ack.status(), 200);
    assert_eq!(ack.json()["ok"], true);
    assert!(
        ack.json()["events"]
            .to_string()
            .contains("AutoSwitchUpdated")
    );
    let read = fixture.get("auto-switch").await.json();
    assert_eq!(read["config"]["speakers"][0]["label"], "Host");
    assert_eq!(read["config"]["activation_threshold_db"], -40.0);
    assert_eq!(
        read["config"]["attack_hold_ms"], 350,
        "omitted fields default"
    );

    let enabled = post_json(&fixture, "auto-switch/enabled", json!({"enabled":true})).await;
    assert_eq!(enabled.status(), 200);
    let read = fixture.get("auto-switch").await.json();
    assert_eq!(read["config"]["enabled"], true);
    assert_eq!(read["runtime"]["status"], "Armed");
    assert_eq!(
        post_json(&fixture, "auto-switch/resume", json!({}))
            .await
            .status(),
        200
    );

    let dead = "00000000-0000-0000-0000-00000000dead";
    for bad in [
        json!({"activation_threshold_db": 5.0}),
        json!({"wide_shot_input": dead}),
        json!({"speakers":[{"camera_input":id,"audio_input":id},{"camera_input":id,"audio_input":id}]}),
    ] {
        let status = post_json(&fixture, "auto-switch", bad).await.status();
        assert!((400..500).contains(&status), "{status}");
    }
    let unknown = post_json(
        &fixture,
        "auto-switch/enabled",
        json!({"enabled":true,"extra":1}),
    )
    .await;
    assert_eq!(unknown.status(), 400);
    let read = fixture.get("auto-switch").await.json();
    assert_eq!(read["config"]["speakers"][0]["label"], "Host");
    fixture.stop().await;
}

#[tokio::test]
async fn auto_switch_named_functions_toggle_set_and_resume() {
    let fixture = Fixture::start().await;
    let call = async |function: &str, params: Value| {
        post_json(
            &fixture,
            "command",
            json!({"kind":"function","function":function,"params":params}),
        )
        .await
        .status()
    };
    let armed = async || fixture.get("auto-switch").await.json()["config"]["enabled"].clone();
    assert_eq!(call("ToggleAutoSwitch", json!({})).await, 200);
    assert_eq!(armed().await, true);
    assert_eq!(call("ToggleAutoSwitch", json!({})).await, 200);
    assert_eq!(armed().await, false);
    assert_eq!(
        call("SetAutoSwitchEnabled", json!({"Value":"true"})).await,
        200
    );
    assert_eq!(armed().await, true);
    assert_eq!(
        call("SetAutoSwitchEnabled", json!({"Value":"maybe"})).await,
        400
    );
    assert_eq!(call("ResumeAutoSwitch", json!({})).await, 200);
    let catalog = fixture.get("functions").await.json();
    let names: Vec<_> = catalog
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    for name in [
        "SetAutoSwitchEnabled",
        "ToggleAutoSwitch",
        "ResumeAutoSwitch",
    ] {
        assert!(names.contains(&name), "missing {name}");
    }
    fixture.stop().await;
}

#[tokio::test]
async fn multiview_and_iso_audio_routes_round_trip_and_guard_active_iso() {
    let fixture = Fixture::start().await;
    let post = async |resource: &str, body: Value| {
        http(
            fixture.server.http_addr,
            "POST",
            &format!("{PREFIX}/{resource}"),
            &format!(
                "{AUTH}Content-Type: application/json
"
            ),
            &body.to_string(),
        )
        .await
    };
    assert_eq!(
        fixture.get("outputs/multiview").await.json()["layout"],
        "TopPreviewProgram8"
    );
    let mv = json!({"layout":"TopPreviewProgram24", "show_rundown":false,
        "cell_overrides":{"1":"VerticalProgram","26":{"Input":fixture.program}}});
    assert_eq!(post("outputs/multiview", mv.clone()).await.status(), 200);
    let read = fixture.get("outputs/multiview").await.json();
    assert_eq!(read["cell_overrides"], mv["cell_overrides"]);
    assert_eq!(read["show_rundown"], false);
    assert_eq!(
        post(
            "outputs/multiview",
            json!({"cell_overrides":{"27":"Blank"}})
        )
        .await
        .status(),
        422
    );
    assert_eq!(
        post(
            "command",
            json!({"kind":"function","function":"SetMultiviewLayout",
        "params":{"Value":"Grid6x4"}})
        )
        .await
        .status(),
        200
    );
    let read = fixture.get("outputs/multiview").await.json();
    assert_eq!(read["layout"], "Grid6x4");
    assert_eq!(read["cell_overrides"], mv["cell_overrides"]);

    let iso = "outputs/iso/audio-buses";
    let selection = json!({"audio_buses":["BusG","Master"], "per_input_audio_buses":{
        fixture.program.to_string():["BusB","BusA"]}});
    assert_eq!(post(iso, selection.clone()).await.status(), 200);
    let snapshot = fixture.get("state").await.json();
    assert_eq!(
        snapshot["outputs"]["iso_recorder"]["audio_buses"],
        selection["audio_buses"]
    );
    assert_eq!(
        snapshot["outputs"]["iso_recorder"]["per_input_audio_buses"],
        selection["per_input_audio_buses"]
    );
    for invalid in [
        json!({"audio_buses":["BusB","BusB"]}),
        json!({"per_input_audio_buses":{"not-a-uuid":[]}}),
    ] {
        assert_eq!(post(iso, invalid).await.status(), 422);
    }
    assert_eq!(
        post(
            "command",
            json!({"kind":"core","command":{"SetIsoRecorder":{"active":true}}})
        )
        .await
        .status(),
        200
    );
    assert_eq!(post(iso, selection).await.status(), 200);
    let response = post(iso, json!({})).await;
    assert_eq!(response.status(), 409);
    assert_eq!(response.json()["error"]["code"], "CoreConflict");
    fixture.stop().await;
}

#[tokio::test]
async fn broadcast_controls_preserve_v1() {
    let fixture = Fixture::start().await;
    let post = async |path: &str, body: Value, status: u16| {
        let response = post_json(&fixture, path, body).await;
        assert_eq!(response.header(VERSION_HEADER), Some("1"));
        assert_eq!(response.status(), status, "{path}");
    };
    let call = async |name: &str, params: Value, status: u16| {
        post(
            "command",
            json!({"kind":"function","function":name,"params":params}),
            status,
        )
        .await;
    };
    for path in [
        "audio/dsp/input/1",
        "audio/dsp/bus/master",
        "audio/dsp/bus/M",
        "audio/dsp/bus/G",
    ] {
        let get = fixture.get(path).await;
        assert_eq!(get.header(VERSION_HEADER), Some("1"));
        let mut dsp = get.json()["dsp"].clone();
        dsp["hpf_enabled"] = json!(true);
        post(path, dsp.clone(), 200).await;
        assert_eq!(fixture.get(path).await.json()["dsp"], dsp);
    }
    post(
        "audio/dsp/preset",
        json!({"target":{"Input":fixture.program},"preset":"BroadcastVoice"}),
        200,
    )
    .await;
    assert_eq!(
        fixture.get("audio/dsp/input/1").await.json()["dsp"]["pro"]["deesser"]["enabled"],
        true
    );
    call(
        "ApplyAudioDspPreset",
        json!({"Bus":"M","Value":"MasterStreaming14"}),
        200,
    )
    .await;
    assert_eq!(
        fixture.get("audio/dsp/bus/M").await.json()["dsp"]["comp_ratio"],
        2.5
    );
    call(
        "ApplyAudioDspPreset",
        json!({"Input":"1","Value":"Flat"}),
        200,
    )
    .await;
    post(
        "audio/ducking",
        json!({"rules":[{"id":"00000000-0000-4000-8000-000000000043","source":{"Input":fixture.program},"target":{"Bus":"Master"}}]}),
        200,
    )
    .await;
    post("audio/ducking/enabled", json!({"enabled":true}), 200).await;
    call("ToggleDucking", json!({}), 200).await;
    assert_eq!(fixture.get("audio/ducking").await.json()["enabled"], false);
    call("SetDuckingEnabled", json!({"Value":"on"}), 200).await;
    assert_eq!(fixture.get("audio/ducking").await.json()["enabled"], true);
    post(
        "audio/loudness-target",
        json!({"standard":"Custom","target_lufs":-18.0}),
        200,
    )
    .await;
    let target = fixture.get("audio/loudness-target").await.json();
    assert_eq!(target["target"]["target_lufs"], -18.0);
    assert!(target["current"].is_object());
    // The test actor has no real-time audio device.
    post("audio/loudness/reset", json!({}), 501).await;
    call("ResetLoudness", json!({}), 501).await;
    fixture.stop().await;
}
