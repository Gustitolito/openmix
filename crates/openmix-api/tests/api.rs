use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use openmix_api::{
    ApiAuthConfig, ApiConfig, ApiDispatchError, ApiDispatcher, ApiServer, ApiServerHandle,
    AuthMode, BoxFuture, CallControlAction, CommandSink, DispatchResult, EngineCommandSink,
    TestEngineActor, XmlRootMode,
    shortcuts::{
        ActivatorKind, ActivatorOutputTarget, ActivatorRule, InputTriggerKind, KeyInputEvent,
        KeyModifiers, MidiInboundEvent, MidiMessageKind, MockMidiBackend, MockOscBackend,
        OscInboundEvent, ShortcutAction, ShortcutEngine, ShortcutRule, TriggerSource,
    },
};
use openmix_core::{
    AudioMeterFrame, CallConnectionState, CallRuntimeStatus, CoreCommand as C, InputCategory,
    InputId, InputSourceConfig as Source, InputState, InputTarget, MixId, OutputRoutingSource,
    ProductionSettings, SourceHealth, StudioEngine, StudioEvent, StudioSnapshot,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    task::JoinHandle,
    time::{self, Instant},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
const DEADLINE: Duration = Duration::from_secs(2);

struct Fixture {
    config: ApiConfig,
    token: CancellationToken,
    sink: Arc<EngineCommandSink>,
    actor: JoinHandle<()>,
    shortcuts: ShortcutEngine,
    ids: [InputId; 3],
}

impl Fixture {
    async fn new(config: ApiConfig, capacity: usize) -> Self {
        Self::with_cadence(config, capacity, Duration::from_millis(10)).await
    }

    async fn with_cadence(mut config: ApiConfig, capacity: usize, cadence: Duration) -> Self {
        config.http_bind = (Ipv4Addr::LOCALHOST, 0).into();
        config.tcp_bind = (Ipv4Addr::LOCALHOST, 0).into();
        let token = CancellationToken::new();
        let (sink, actor) = TestEngineActor::spawn_with_cadence(
            StudioEngine::new(ProductionSettings::default()),
            token.clone(),
            cadence,
            capacity,
        );
        let sink = Arc::new(sink);
        let shortcuts = ShortcutEngine::new(
            ApiDispatcher::new(sink.clone(), &config, token.child_token()),
            &token,
        );
        let ids = [InputId::new(), InputId::new(), InputId::new()];
        for ((id, title), source) in ids
            .into_iter()
            .zip(["Camera & One", "Title", "MultiBox \u{e9}"])
            .zip([
                Source::VideoFile {
                    path: "intro.mp4".into(),
                },
                Source::Title {
                    template_path: "title.json".into(),
                },
                Source::Blank,
            ])
        {
            sink.dispatch(C::AddInput {
                id: Some(id),
                title: title.into(),
                short_title: None,
                category: InputCategory::None,
                source,
                insert_at: None,
                auto_assign_bus: true,
            })
            .await
            .unwrap();
        }
        sink.dispatch(C::CutDirect {
            mix: MixId::Main,
            input: ids[0],
        })
        .await
        .unwrap();
        sink.dispatch(C::SetPreview {
            mix: MixId::Main,
            input: ids[1],
        })
        .await
        .unwrap();
        Self {
            config,
            token,
            sink,
            actor,
            shortcuts,
            ids,
        }
    }

    async fn start(&self) -> ApiServerHandle {
        ApiServer::serve(
            self.config.clone(),
            self.sink.clone(),
            Some(self.shortcuts.clone()),
            self.token.clone(),
        )
        .await
        .unwrap()
    }

    async fn apply(&self, cmd: C) {
        self.sink.dispatch(cmd).await.unwrap();
    }

    async fn finish(self, server: ApiServerHandle) {
        self.token.cancel();
        time::timeout(DEADLINE, server.wait())
            .await
            .unwrap()
            .unwrap();
        self.actor.await.unwrap();
    }
}

struct Http {
    headers: String,
    body: String,
}

impl Http {
    fn status(&self) -> u16 {
        self.headers
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|err| panic!("{err}: {}", self.body))
    }
}

async fn http(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> Http {
    http_with_host(addr, &addr.to_string(), method, path, headers, body).await
}

async fn http_with_host(
    addr: SocketAddr,
    host: &str,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> Http {
    time::timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap_or_else(|| panic!("invalid HTTP response: {response:?}"));
        Http { headers: headers.into(), body: body.into() }
    }).await.unwrap()
}

async fn get(server: &ApiServerHandle, path: &str) -> Http {
    http(server.http_addr, "GET", path, "", "").await
}
async fn post(server: &ApiServerHandle, path: &str, value: Value) -> Http {
    http(
        server.http_addr,
        "POST",
        path,
        "Content-Type: application/json\r\n",
        &value.to_string(),
    )
    .await
}

const CALLS: &str = "/api/v1/calls";
const CALL_SERVER_URL: &str = "https://call.example.test";
const CALL_AUTH: &str = "Authorization: Bearer studio-test-fixture\r\n";
const CALL_JSON: &str =
    "Authorization: Bearer studio-test-fixture\r\nContent-Type: application/json\r\n";

fn call_api_config() -> ApiConfig {
    ApiConfig {
        auth: ApiAuthConfig {
            mode: AuthMode::BearerToken {
                token: "studio-test-fixture".into(),
            },
            ..ApiAuthConfig::default()
        },
        ..ApiConfig::default()
    }
}

async fn post_call(server: &ApiServerHandle, path: &str, value: Value) -> Http {
    http(
        server.http_addr,
        "POST",
        path,
        CALL_JSON,
        &value.to_string(),
    )
    .await
}

#[derive(Debug, Default)]
struct RecordedCalls(std::sync::Mutex<Vec<CallControlAction>>);

#[derive(Debug)]
struct CallTestSink {
    engine: Arc<EngineCommandSink>,
    recorded: Arc<RecordedCalls>,
}

impl CommandSink for CallTestSink {
    fn dispatch(&self, cmd: C) -> BoxFuture<'_, DispatchResult> {
        self.engine.dispatch(cmd)
    }

    fn dispatch_call_action(&self, action: CallControlAction) -> Result<(), ApiDispatchError> {
        self.recorded.0.lock().unwrap().push(action);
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

#[tokio::test]
async fn calls_routes_follow_auth_and_http_policy() {
    let fixture = Fixture::new(call_api_config(), 32).await;
    let server = fixture.start().await;
    let id = fixture.ids[0];
    for (method, path) in [
        ("GET", CALLS.to_owned()),
        ("POST", CALLS.to_owned()),
        ("POST", format!("{CALLS}/server")),
        ("POST", format!("{CALLS}/{id}/return")),
        ("POST", format!("{CALLS}/{id}/rotate")),
        ("POST", format!("{CALLS}/{id}/kick")),
        ("POST", format!("{CALLS}/{id}/cue")),
        ("GET", "/api/v1/state".to_owned()),
        ("GET", "/api/v1/snapshot".to_owned()),
    ] {
        assert_eq!(
            http(server.http_addr, method, &path, "", "").await.status(),
            401
        );
    }
    for (host, headers) in [
        ("other.example.test", CALL_AUTH),
        (
            "localhost",
            "Authorization: Bearer studio-test-fixture\r\nOrigin: https://other.example.test\r\n",
        ),
    ] {
        assert_eq!(
            http_with_host(server.http_addr, host, "GET", CALLS, headers, "")
                .await
                .status(),
            403
        );
    }
    let rejected = post_call(
        &server,
        &format!("{CALLS}/server"),
        json!({
            "server_url": CALL_SERVER_URL,
            "host_api_key": "synthetic-fixture"
        }),
    )
    .await;
    assert_eq!(rejected.status(), 501);
    assert!(!rejected.body.contains("synthetic-fixture"));
    fixture.finish(server).await;
}

#[tokio::test]
async fn calls_create_list_update_and_serialize_snapshots() {
    const INVITE: &str = "https://call.example.test/join/synthetic-invite";
    let fixture = Fixture::new(call_api_config(), 32).await;
    let server = fixture.start().await;
    let list = || http(server.http_addr, "GET", CALLS, CALL_AUTH, "");
    assert_eq!(list().await.json(), json!([]));
    let created = post_call(
        &server,
        CALLS,
        json!({
            "label": "Guest 1", "title": "Interview", "category": "Red",
            "server_url": CALL_SERVER_URL, "room_id": "room-fixture", "slot_id": "slot-fixture",
            "return_video": "Preview", "return_video_preset": "standard540p30",
            "return_audio": {"mode": "mix_minus", "bus": "BusB"}, "relay_only": true
        }),
    )
    .await;
    assert_eq!(created.status(), 201, "{}", created.body);
    let id: InputId = serde_json::from_value(created.json()["input_id"].clone()).unwrap();
    let snapshot = fixture.sink.snapshot();
    let input = snapshot.input_by_id(id).unwrap();
    assert_eq!(input.title, "Interview");
    assert_eq!(input.category, InputCategory::Red);
    let listed = list().await.json();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["input_id"], json!(id));
    assert_eq!(listed[0]["status"]["state"], "idle");
    assert_eq!(listed[0]["config"]["room_id"], "room-fixture");
    assert_eq!(listed[0]["config"]["slot_id"], "slot-fixture");
    assert_eq!(
        listed[0]["config"]["return_audio"],
        json!({"mode": "mix_minus", "bus": "BusB"})
    );

    let update = post_call(
        &server,
        &format!("{CALLS}/{id}/return"),
        json!({
            "return_video": {"Mix": "Mix3"}, "return_audio": {"mode": "muted"},
            "return_video_preset": "low360p30", "relay_only": false
        }),
    )
    .await;
    assert_eq!(update.status(), 200, "{}", update.body);
    fixture
        .apply(C::ReportCallStatus {
            id,
            status: CallRuntimeStatus {
                state: CallConnectionState::Connected,
                join_url: Some(INVITE.into()),
                guest_display_name: Some("Remote guest".into()),
                rtt_ms: Some(28.0),
                rx_bitrate_kbps: Some(1800),
                ..CallRuntimeStatus::default()
            },
        })
        .await;
    let response = list().await;
    assert!(response.headers.contains("cache-control: no-store"));
    let listed = response.json();
    let call = &listed[0];
    assert_eq!(call["config"]["return_video"], json!({"Mix": "Mix3"}));
    assert_eq!(call["config"]["return_audio"], json!({"mode": "muted"}));
    assert_eq!(call["config"]["return_video_preset"], "low360p30");
    assert_eq!(call["config"]["relay_only"], false);
    assert_eq!(call["status"]["join_url"], INVITE);
    assert_eq!(call["status"]["guest_display_name"], "Remote guest");
    assert_eq!(call["status"]["rtt_ms"], 28.0);
    assert_eq!(call["status"]["rx_bitrate_kbps"], 1800);
    for path in ["/api/v1/state", "/api/v1/snapshot"] {
        let state = http(server.http_addr, "GET", path, CALL_AUTH, "").await;
        assert_eq!(state.json()["calls"][id.to_string()]["join_url"], INVITE);
    }
    let xml = http(server.http_addr, "GET", "/api/", CALL_AUTH, "").await;
    assert_eq!(xml.status(), 200);
    assert!(xml.body.contains("type=\"Call\""));
    assert!(!xml.body.contains(INVITE) && !xml.body.contains("join_url"));
    fixture.finish(server).await;
}

#[tokio::test]
async fn calls_control_dispatches_and_redacts_the_host_key() {
    let fixture = Fixture::new(call_api_config(), 32).await;
    let recorded = Arc::new(RecordedCalls::default());
    let server = ApiServer::serve(
        fixture.config.clone(),
        Arc::new(CallTestSink {
            engine: fixture.sink.clone(),
            recorded: recorded.clone(),
        }),
        None,
        fixture.token.clone(),
    )
    .await
    .unwrap();
    let created = post_call(
        &server,
        CALLS,
        json!({"label": "Guest 1", "server_url": CALL_SERVER_URL}),
    )
    .await;
    assert_eq!(created.status(), 201);
    let id: InputId = serde_json::from_value(created.json()["input_id"].clone()).unwrap();
    let key = Uuid::new_v4().to_string();
    let path = format!("{CALLS}/server");
    let configured = post_call(
        &server,
        &path,
        json!({"server_url": CALL_SERVER_URL, "host_api_key": &key}),
    )
    .await;
    assert_eq!(configured.status(), 200);
    assert!(!configured.body.contains(&key));
    let invalid = post_call(
        &server,
        &path,
        json!({"server_url": "bad", "host_api_key": &key}),
    )
    .await;
    assert_eq!(invalid.status(), 400);
    assert!(!invalid.body.contains(&key));
    let malformed = post_call(
        &server,
        &path,
        json!({"server_url": CALL_SERVER_URL, "host_api_key": [&key]}),
    )
    .await;
    assert_eq!(malformed.status(), 400);
    assert!(!malformed.body.contains(&key));
    for action in ["rotate", "kick"] {
        let response = http(
            server.http_addr,
            "POST",
            &format!("{CALLS}/{id}/{action}"),
            CALL_AUTH,
            "",
        )
        .await;
        assert_eq!(response.status(), 200);
    }
    let text = "\u{00e9}".repeat(240);
    let cue = post_call(
        &server,
        &format!("{CALLS}/{id}/cue"),
        json!({"text": &text}),
    )
    .await;
    assert_eq!(cue.status(), 200);
    let actions = std::mem::take(&mut *recorded.0.lock().unwrap());
    assert!(!format!("{actions:?}").contains(&key));
    assert!(format!("{actions:?}").contains("<REDACTED>"));
    assert_eq!(
        actions,
        [
            CallControlAction::ConfigureServer {
                server_url: CALL_SERVER_URL.into(),
                host_api_key: key
            },
            CallControlAction::RotateInvite { id },
            CallControlAction::KickGuest { id },
            CallControlAction::SendCue { id, text },
        ]
    );
    fixture.finish(server).await;
}

#[tokio::test]
async fn calls_invalid_requests_are_rejected_before_dispatch() {
    let fixture = Fixture::new(call_api_config(), 32).await;
    let server = fixture.start().await;
    for label in [String::new(), "x".repeat(65)] {
        let response = post_call(
            &server,
            CALLS,
            json!({"label": label, "server_url": CALL_SERVER_URL}),
        )
        .await;
        assert!(matches!(response.status(), 400 | 422));
    }
    let response = post_call(
        &server,
        CALLS,
        json!({"label": "Guest", "server_url": "file:///guest"}),
    )
    .await;
    assert_eq!(response.status(), 400);
    let created = post_call(
        &server,
        CALLS,
        json!({"label": "Guest", "server_url": CALL_SERVER_URL}),
    )
    .await;
    let id: InputId = serde_json::from_value(created.json()["input_id"].clone()).unwrap();
    for invalid in ["  ".to_owned(), "x".repeat(241)] {
        let cue = post_call(
            &server,
            &format!("{CALLS}/{id}/cue"),
            json!({"text": invalid}),
        )
        .await;
        assert_eq!(cue.status(), 400);
    }
    for (path, status) in [
        (format!("{CALLS}/invalid/rotate"), 400),
        (format!("{CALLS}/{}/kick", InputId::new()), 404),
        (format!("{CALLS}/{}/rotate", fixture.ids[0]), 422),
    ] {
        assert_eq!(
            http(server.http_addr, "POST", &path, CALL_AUTH, "")
                .await
                .status(),
            status
        );
    }
    assert_eq!(
        post_call(&server, &format!("{CALLS}/{id}/return"), json!({}))
            .await
            .status(),
        400
    );
    let non_call = post_call(
        &server,
        &format!("{CALLS}/{}/return", fixture.ids[0]),
        json!({"relay_only": true}),
    )
    .await;
    assert_eq!(non_call.status(), 422);
    fixture.finish(server).await;
}

async fn function(server: &ApiServerHandle, query: &str) -> Http {
    get(server, &format!("/api/?Function={query}")).await
}
async fn success(server: &ApiServerHandle, query: &str) {
    let response = function(server, query).await;
    assert_eq!(response.status(), 200, "{query}: {}", response.body);
    assert_eq!(response.body, "Function completed successfully.");
}

async fn tcp(server: &ApiServerHandle) -> BufReader<TcpStream> {
    let mut stream = BufReader::new(TcpStream::connect(server.tcp_addr).await.unwrap());
    assert_eq!(line(&mut stream).await, "VERSION OK OpenMix 0.1.0\r\n");
    stream
}
async fn line(stream: &mut BufReader<TcpStream>) -> String {
    let mut output = String::new();
    time::timeout(DEADLINE, stream.read_line(&mut output))
        .await
        .unwrap()
        .unwrap();
    output
}
async fn send(stream: &mut BufReader<TcpStream>, command: &str) {
    stream
        .get_mut()
        .write_all(format!("{command}\r\n").as_bytes())
        .await
        .unwrap();
}
async fn exchange(stream: &mut BufReader<TcpStream>, command: &str) -> String {
    send(stream, command).await;
    line(stream).await
}
async fn until_line(stream: &mut BufReader<TcpStream>, expected: &str) {
    time::timeout(DEADLINE, async {
        loop {
            let received = line(stream).await;
            assert_ne!(received, "");
            if received == expected {
                break;
            }
        }
    })
    .await
    .unwrap();
}
async fn no_line(stream: &mut BufReader<TcpStream>) {
    let mut output = String::new();
    assert!(
        time::timeout(Duration::from_millis(35), stream.read_line(&mut output))
            .await
            .is_err(),
        "{output:?}"
    );
}
async fn websocket(server: &ApiServerHandle) -> Ws {
    connect_async(format!("ws://{}/api/v1/ws", server.http_addr))
        .await
        .unwrap()
        .0
}
async fn ws_frame(socket: &mut Ws) -> Value {
    let message = time::timeout(DEADLINE, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}
async fn ws_send(socket: &mut Ws, frame: Value) {
    socket
        .send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
}
async fn ws_until(socket: &mut Ws, mut predicate: impl FnMut(&Value) -> bool) -> Value {
    time::timeout(DEADLINE, async {
        loop {
            let frame = ws_frame(socket).await;
            if predicate(&frame) {
                break frame;
            }
        }
    })
    .await
    .unwrap()
}

async fn eventually(mut predicate: impl FnMut() -> bool) {
    time::timeout(DEADLINE, async {
        while !predicate() {
            time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn api_01_xml_snapshot_schema() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    for query in [
        "SetText&Input=2&SelectedName=Headline&Value=Breaking+News",
        "SetImage&Input=2&SelectedName=Logo&Value=logo.png",
        "SetColor&Input=2&SelectedName=Accent&Value=%23E53935",
        "SetLayer&Input=3&Value=1,1",
        "OverlayInput3In&Input=2",
        "AudioBusOn&Input=1&Value=A",
        "SetDynamicInput1&Value=1",
        "SetDynamicValue1&Value=Live",
    ] {
        success(&server, query).await;
    }
    let mut meters = AudioMeterFrame::default();
    meters.inputs.entry(f.ids[0]).or_default().peak_left = 0.412;
    meters.inputs.entry(f.ids[0]).or_default().peak_right = 0.398;
    f.sink.store().publish_meters(Arc::new(meters));
    let response = get(&server, "/api/").await;
    assert_eq!(response.status(), 200);
    assert!(
        response
            .headers
            .contains("content-type: application/xml; charset=utf-8")
    );
    assert!(response.headers.contains("cache-control: no-store"));
    for token in [
        "<openmix>",
        concat!("<version>", env!("CARGO_PKG_VERSION"), "</version>"),
        "<application>OpenMix</application>",
        "<active>1</active>",
        "<preview>2</preview>",
        "<overlays>",
        "<overlay number=\"3\">2</overlay>",
        "<fadeToBlack>",
        "<transitions>",
        "<recording ",
        "<external>",
        "<streaming ",
        "<playList>",
        "<multiCorder>",
        "<fullscreen>",
        "<mix number=\"4\">",
        "<audio>",
        "<master ",
        "<busG ",
        "<dynamic>",
        "<value1>Live</value1>",
        "<text index=\"0\" name=\"Headline\">Breaking News</text>",
        "<image index=\"0\" name=\"Logo\">logo.png</image>",
        "<color index=\"0\" name=\"Accent\">#E53935FF</color>",
        "<overlay index=\"0\" key=",
        "audiobusses=\"M,A\"",
        "meterF1=\"0.412\" meterF2=\"0.398\"",
        "Camera &amp; One",
    ] {
        assert!(response.body.contains(token), "{token}: {}", response.body);
    }
    assert!(!response.body.contains("<edition"));
    f.finish(server).await;
}

#[tokio::test]
async fn api_02_xml_alias() {
    let f = Fixture::new(
        ApiConfig {
            xml_root_mode: XmlRootMode::CompatAlias("studio".into()),
            ..ApiConfig::default()
        },
        256,
    )
    .await;
    let server = f.start().await;
    assert!(get(&server, "/api").await.body.starts_with("<studio>"));
    let mut stream = tcp(&server).await;
    for root in ["openmix", "studio"] {
        assert_eq!(
            exchange(&mut stream, &format!("XMLTEXT {root}/active")).await,
            "XMLTEXT OK 1\r\n"
        );
    }
    f.finish(server).await;
}

#[tokio::test]
async fn api_03_input_resolution() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    for index in 1..=4 {
        success(&server, &format!("SetDynamicInput{index}&Value=3")).await;
    }
    let uuid = f.ids[2].to_string();
    for (reference, slot) in [
        ("", 2),
        ("0", 2),
        ("-1", 1),
        (&uuid, 3),
        ("3", 3),
        ("Title", 2),
        ("title", 2),
        ("Dynamic1", 3),
        ("dynamicINPUT2", 3),
        ("-6", 3),
        ("Dynamic4", 3),
    ] {
        success(
            &server,
            &format!("SetText&Input={reference}&Value=resolved"),
        )
        .await;
        assert_eq!(
            f.sink.snapshot().inputs[slot - 1].dynamic_fields.text["Text"],
            "resolved"
        );
    }
    for reference in ["-3", "unknown"] {
        assert_eq!(
            function(&server, &format!("Play&Input={reference}"))
                .await
                .status(),
            500
        );
    }
    let missing = post(
        &server,
        "/api/v1/command",
        json!({"kind":"function","function":"Play","input":"unknown"}),
    )
    .await;
    assert_eq!(missing.status(), 404);
    assert_eq!(missing.json()["code"], "InputNotFound");
    f.finish(server).await;
}

#[tokio::test]
async fn api_04_http_commands() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    success(&server, "SetDynamicValue1&Value=Live").await;
    success(&server, "PreviewInput&Input=2").await;
    success(&server, "Cut").await;
    success(&server, "Fade&Input=1&Duration=250").await;
    assert!(f.sink.snapshot().mixes[0].active_transition.is_some());
    eventually(|| f.sink.snapshot().mixes[0].active_transition.is_none()).await;
    for query in [
        "SetFader&Value=128",
        "OverlayInput1In&Input=2",
        "SetVolume&Input=1&Value=50",
        "AudioBusOn&Input=1&Value=B",
        "SetText&Input=2&SelectedName=Headline&Value=Dynamic1",
    ] {
        success(&server, query).await;
    }
    let response = http(
        server.http_addr,
        "POST",
        "/api/?Input=1",
        "Content-Type: application/x-www-form-urlencoded\r\n",
        "fUnCtIoN=SetVolume&Input=2&Value=45",
    )
    .await;
    assert_eq!(response.body, "Function completed successfully.");
    assert_eq!(post(&server,"/api/",json!({"FUNCTION":"SetText","Input":2,"SelectedName":"Headline","Value":"Dynamic1","format":"json"})).await.json()["ok"],true);
    let snapshot = f.sink.snapshot();
    assert!((snapshot.inputs[0].audio.volume - 45.0).abs() < f32::EPSILON);
    assert!(
        snapshot.inputs[0]
            .audio
            .buses
            .routes_to(openmix_core::AudioBusId::BusB)
    );
    assert_eq!(snapshot.inputs[1].dynamic_fields.text["Headline"], "Live");
    assert_eq!(snapshot.overlays[0].input, Some(f.ids[1]));
    f.finish(server).await;
}

#[tokio::test]
async fn api_05_multi_mix() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    success(&server, "PreviewInput&Input=3&Mix=1").await;
    success(&server, "Cut&Mix=1").await;
    assert_eq!(f.sink.snapshot().mixes[0].program, Some(f.ids[0]));
    assert_eq!(f.sink.snapshot().mixes[1].program, Some(f.ids[2]));
    success(&server, "Fade&Mix=0,1&Input=2&Duration=40").await;
    eventually(|| {
        f.sink.snapshot().mixes[..2]
            .iter()
            .all(|mix| mix.program == Some(f.ids[1]))
    })
    .await;
    assert_eq!(function(&server, "FadeToBlack&Mix=1").await.status(), 500);
    f.finish(server).await;
}

#[tokio::test]
async fn fullscreen_functions_route_both_outputs_and_publish_native_state() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    for (value, mix) in [
        ("Mix2", MixId::Mix2),
        ("MIX3", MixId::Mix3),
        ("mix4", MixId::Mix4),
    ] {
        success(&server, &format!("SetOutputFullscreen2&Value={value}")).await;
        assert_eq!(
            f.sink.snapshot().outputs.fullscreen.source_2,
            OutputRoutingSource::Mix(mix)
        );
    }
    success(&server, "SetOutputFullscreen&Value=Mix3").await;
    success(&server, "Fullscreen2On").await;
    let state = get(&server, "/api/v1/state").await.json();
    let fullscreen = &state["outputs"]["fullscreen"];
    assert_eq!(fullscreen["active"], false);
    assert_eq!(fullscreen["output_2_active"], true);
    assert_eq!(
        f.sink.snapshot().outputs.fullscreen.source_1,
        OutputRoutingSource::Mix(MixId::Mix3)
    );
    let xml = get(&server, "/api").await.body;
    assert!(xml.contains("<fullscreen>False</fullscreen>"));
    assert!(!xml.contains("<fullscreen2>"));

    success(&server, "Fullscreen2").await;
    assert!(!f.sink.snapshot().outputs.fullscreen.output_2_active);
    success(&server, "Fullscreen2").await;
    assert!(f.sink.snapshot().outputs.fullscreen.output_2_active);
    success(&server, "Fullscreen2Off").await;
    assert!(!f.sink.snapshot().outputs.fullscreen.output_2_active);
    f.finish(server).await;
}

#[tokio::test]
async fn api_06_native_json_and_presets() {
    let sandbox = tempfile::tempdir().unwrap();
    // Keep the snapshot revision stable between conditional HTTP requests.
    let f = Fixture::with_cadence(
        ApiConfig {
            preset_sandbox_dir: Some(sandbox.path().into()),
            ..ApiConfig::default()
        },
        256,
        Duration::from_secs(60),
    )
    .await;
    let server = f.start().await;
    assert_eq!(get(&server, "/api/v1/health").await.json()["status"], "ok");
    let state = get(&server, "/api/v1/state").await;
    let tag = state
        .headers
        .lines()
        .find(|line| line.starts_with("etag:"))
        .unwrap()
        .replacen("etag:", "If-None-Match:", 1);
    assert_eq!(
        http(
            server.http_addr,
            "GET",
            "/api/v1/state",
            &format!("{tag}\r\n"),
            ""
        )
        .await
        .status(),
        304
    );
    assert!(get(&server, "/api/v1/state?meters=true").await.json()["meters"].is_object());
    assert!(
        get(&server, "/api/v1/functions")
            .await
            .json()
            .as_array()
            .unwrap()
            .len()
            > 150
    );
    assert_eq!(
        post(
            &server,
            "/api/v1/command",
            json!({"kind":"core","command":C::SetRecording { active: true }})
        )
        .await
        .json()["ok"],
        true
    );
    for (payload, status) in [
        (json!({"kind":"invalid"}), 400),
        (json!({"kind":"function","function":"Cut","mix":3}), 409),
        (
            json!({"kind":"function","function":"SetBalance","input":1,"value":20}),
            422,
        ),
        (
            json!({"kind":"function","function":"SavePreset","value":"../outside.omx.json"}),
            403,
        ),
    ] {
        assert_eq!(
            post(&server, "/api/v1/command", payload).await.status(),
            status
        );
    }
    success(&server, "SavePreset&Value=roundtrip.omx.json").await;
    assert!(!f.sink.snapshot().preset_dirty);
    success(&server, "ResetStudio").await;
    assert_eq!(f.sink.snapshot().inputs.len(), 0);
    success(&server, "OpenPreset&Value=roundtrip.omx.json").await;
    assert_eq!(f.sink.snapshot().inputs.len(), 3);
    assert!(
        get(&server, "/api")
            .await
            .body
            .contains("<preset>roundtrip</preset>")
    );
    f.finish(server).await;
}

#[tokio::test]
async fn api_07_volume_fade() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    // Decode the real HTTP function before switching to deterministic timer steps.
    time::pause();
    success(&server, "SetVolumeFade&Input=1&Value=20,100").await;
    time::advance(Duration::from_millis(40)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let volume = f.sink.snapshot().inputs[0].audio.volume;
    assert!((20.0..100.0).contains(&volume), "{volume}");
    success(&server, "SetVolumeFade&Input=1&Value=70,40").await;
    time::advance(Duration::from_millis(200)).await;
    eventually(|| (f.sink.snapshot().inputs[0].audio.volume - 70.0).abs() < f32::EPSILON).await;
    f.finish(server).await;
}

#[tokio::test]
async fn api_08_tcp_commands() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut stream = tcp(&server).await;
    assert_eq!(
        exchange(&mut stream, "VERSION").await,
        "VERSION OK OpenMix 0.1.0\r\n"
    );
    assert_eq!(exchange(&mut stream, "TALLY").await, "TALLY OK 120\r\n");
    assert_eq!(
        exchange(&mut stream, "FUNCTION Cut").await,
        "FUNCTION OK Completed\r\n"
    );
    let header = exchange(&mut stream, "XML").await;
    let n = header.strip_prefix("XML ").unwrap().trim().parse().unwrap();
    let mut data = vec![0; n];
    time::timeout(DEADLINE, stream.read_exact(&mut data))
        .await
        .unwrap()
        .unwrap();
    let xml = str::from_utf8(&data).unwrap();
    assert!(xml.contains("<active>2</active>"));
    assert!(xml.contains("MultiBox \u{e9}"));
    assert!(xml.ends_with("</openmix>"));
    assert_eq!(exchange(&mut stream, "QUIT").await, "QUIT OK\r\n");
    assert_eq!(line(&mut stream).await, "");
    f.finish(server).await;
}

#[tokio::test]
async fn api_09_xmltext() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut stream = tcp(&server).await;
    for (xpath, expected) in [
        ("openmix/active", "OK 1"),
        ("openmix/inputs/input[1]/@title", "OK Camera & One"),
        ("openmix/inputs/input[@number='2']/@state", "OK Running"),
        ("openmix/audio/busA/@muted", "OK False"),
        ("openmix/missing", "ER Path not found"),
        ("openmix/inputs/input[0]", "ER Invalid XPath"),
    ] {
        assert_eq!(
            exchange(&mut stream, &format!("XMLTEXT {xpath}")).await,
            format!("XMLTEXT {expected}\r\n")
        );
    }
    f.finish(server).await;
}

#[tokio::test]
async fn api_10_tally_subscriptions() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut left = tcp(&server).await;
    let mut right = tcp(&server).await;
    for stream in [&mut left, &mut right] {
        assert_eq!(
            exchange(stream, "SUBSCRIBE TALLY").await,
            "SUBSCRIBE OK TALLY\r\n"
        );
        assert_eq!(line(stream).await, "TALLY OK 120\r\n");
    }
    success(&server, "PreviewInput&Input=3").await;
    for stream in [&mut left, &mut right] {
        assert_eq!(line(stream).await, "TALLY OK 102\r\n");
    }
    success(&server, "Cut").await;
    for stream in [&mut left, &mut right] {
        assert_eq!(line(stream).await, "TALLY OK 201\r\n");
    }
    success(&server, "OverlayInput3In&Input=2").await;
    for stream in [&mut left, &mut right] {
        assert_eq!(line(stream).await, "TALLY OK 211\r\n");
    }
    no_line(&mut right).await;
    assert_eq!(
        exchange(&mut left, "UNSUBSCRIBE TALLY").await,
        "UNSUBSCRIBE OK TALLY\r\n"
    );
    success(&server, "OverlayInput3Off").await;
    assert_eq!(line(&mut right).await, "TALLY OK 201\r\n");
    no_line(&mut left).await;
    f.finish(server).await;
}

#[tokio::test]
async fn api_11_activators() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut stream = tcp(&server).await;
    assert_eq!(
        exchange(&mut stream, "SUBSCRIBE ACTS").await,
        "SUBSCRIBE OK ACTS\r\n"
    );
    for (query, update) in [
        ("StartRecording", "Recording 1"),
        ("StartStreaming&Value=1", "Streaming 1"),
        ("AudioOff&Input=1", "InputAudio 1 0"),
        ("OverlayInput1In&Input=2", "Overlay1 2 1"),
        ("FadeToBlack", "FadeToBlack 1"),
    ] {
        success(&server, query).await;
        until_line(&mut stream, &format!("ACTS OK {update}\r\n")).await;
    }
    send(&mut stream, "ACTS Input 1").await;
    until_line(&mut stream, "ACTS OK Input 1 1\r\n").await;
    assert_eq!(
        exchange(&mut stream, "UNSUBSCRIBE ACTS").await,
        "UNSUBSCRIBE OK ACTS\r\n"
    );
    success(&server, "StopRecording").await;
    no_line(&mut stream).await;
    f.finish(server).await;
}

#[tokio::test]
async fn api_12_slow_tcp_isolation() {
    let f = Fixture::new(ApiConfig::default(), 16).await;
    let server = f.start().await;
    let mut stalled = TcpStream::connect(server.tcp_addr).await.unwrap();
    stalled
        .write_all("XML\r\n".repeat(2500).as_bytes())
        .await
        .unwrap();
    let mut healthy = tcp(&server).await;
    assert_eq!(
        exchange(&mut healthy, "SUBSCRIBE TALLY").await,
        "SUBSCRIBE OK TALLY\r\n"
    );
    let _ = line(&mut healthy).await;
    time::timeout(Duration::from_millis(500), async {
        f.apply(C::Cut { mix: MixId::Main }).await;
        assert_eq!(line(&mut healthy).await, "TALLY OK 210\r\n");
        for _ in 1..200 {
            f.apply(C::Cut { mix: MixId::Main }).await;
        }
        assert!(line(&mut healthy).await.starts_with("TALLY OK "));
    })
    .await
    .unwrap();
    f.finish(server).await;
}

#[tokio::test]
async fn api_13_ws_commands_and_events() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut ws = websocket(&server).await;
    assert_eq!(ws_frame(&mut ws).await["type"], "snapshot");
    ws_send(
        &mut ws,
        json!({"type":"function","id":"1","function":"Cut"}),
    )
    .await;
    let ack = ws_frame(&mut ws).await;
    assert_eq!(
        (ack["type"].as_str(), ack["id"].as_str()),
        (Some("ack"), Some("1"))
    );
    let mut tally = false;
    let mut changed = false;
    let mut completed = false;
    ws_until(&mut ws, |frame| {
        tally |= frame["type"] == "tally";
        changed |= frame["event"].get("TallyChanged").is_some();
        completed |= frame["event"].get("TransitionCompleted").is_some();
        tally && changed && completed
    })
    .await;
    ws_send(
        &mut ws,
        json!({"type":"command","id":2,"command":C::SetRecording { active: true }}),
    )
    .await;
    assert_eq!(ws_until(&mut ws, |v| v["type"] == "ack").await["id"], 2);
    f.finish(server).await;
}

#[tokio::test]
async fn api_14_meter_throttle() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut ws = websocket(&server).await;
    assert_eq!(ws_frame(&mut ws).await["type"], "snapshot");
    ws_send(
        &mut ws,
        json!({"type":"subscribe","streams":["meters"],"meter_interval_ms":50}),
    )
    .await;
    ws_send(&mut ws, json!({"type":"ping","ts":1})).await;
    ws_until(&mut ws, |frame| frame["type"] == "pong" && frame["ts"] == 1).await;
    let started = time::Instant::now();
    let mut count = 0_u32;
    for batch in 0_u16..4 {
        for index in 1_u16..=25 {
            let mut meters = AudioMeterFrame::default();
            meters.buses[0].peak_left = f32::from(batch * 25 + index) / 100.0;
            f.sink.store().publish_meters(Arc::new(meters));
        }
        let frame = ws_until(&mut ws, |frame| frame["type"] == "meters").await;
        assert_eq!(frame["type"], "meters");
        count += 1;
    }
    assert_eq!(count, 4);
    assert!(
        started.elapsed() >= Duration::from_millis(120),
        "expected throttled ~50ms cadence across 4 meter frames, elapsed={:?}",
        started.elapsed()
    );
    // Drain any buffered frame while switching subscription away from meters.
    ws_send(&mut ws, json!({"type":"subscribe","streams":["events"]})).await;
    ws_send(&mut ws, json!({"type":"ping","ts":2})).await;
    ws_until(&mut ws, |frame| frame["type"] == "pong" && frame["ts"] == 2).await;
    f.sink
        .store()
        .publish_meters(Arc::new(AudioMeterFrame::default()));
    assert!(
        time::timeout(Duration::from_millis(120), ws.next())
            .await
            .is_err()
    );
    f.finish(server).await;
}

#[tokio::test]
async fn api_15_ws_lag_resync() {
    let f = Fixture::new(ApiConfig::default(), 1).await;
    let server = f.start().await;
    let mut ws = websocket(&server).await;
    let initial = ws_frame(&mut ws).await;
    ws_send(
        &mut ws,
        json!({"type":"function","id":"lag","function":"Cut"}),
    )
    .await;
    let ack = ws_frame(&mut ws).await;
    assert_eq!(ack["type"], "ack");
    let resync = ws_until(&mut ws, |frame| frame["type"] == "snapshot").await;
    assert!(resync["revision"].as_u64() > initial["revision"].as_u64());
    assert_eq!(resync["snapshot"]["mixes"][0]["program"], json!(f.ids[1]));
    f.finish(server).await;
}

fn rule(
    trigger: TriggerSource,
    function: &str,
    target: Option<InputTarget>,
    value: &str,
    delay_ms: u32,
) -> ShortcutRule {
    ShortcutRule {
        id: Uuid::new_v4(),
        title: function.into(),
        enabled: true,
        trigger,
        action: ShortcutAction {
            function: function.into(),
            target,
            value: value.into(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms,
        },
    }
}

#[tokio::test]
async fn api_16_shortcuts_and_delays() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let space = KeyInputEvent {
        key: "Space".into(),
        modifiers: KeyModifiers::default(),
        global: false,
    };
    let keyboard = rule(
        TriggerSource::Keyboard {
            key: space.key.clone(),
            modifiers: space.modifiers,
            global: false,
        },
        "Cut",
        None,
        "",
        0,
    );
    let delayed = rule(
        TriggerSource::InputEvent {
            input: f.ids[0],
            kind: InputTriggerKind::OnTransitionIn,
        },
        "AudioOn",
        Some(InputTarget::Dynamic(openmix_core::DynamicSlot::Slot1)),
        "",
        50,
    );
    let complete = rule(
        TriggerSource::InputEvent {
            input: f.ids[0],
            kind: InputTriggerKind::OnCompletion,
        },
        "PreviewInputNext",
        None,
        "",
        0,
    );
    for item in [&keyboard, &delayed, &complete] {
        assert_eq!(
            post(&server, "/api/v1/shortcuts", json!(item))
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        get(&server, "/api/v1/shortcuts")
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        3
    );
    success(&server, "AudioOff&Input=1").await;
    success(&server, "AudioOff&Input=3").await;
    success(&server, "SetDynamicInput1&Value=1").await;
    assert!(f.shortcuts.handle_key(space.clone()));
    eventually(|| f.sink.snapshot().mixes[0].program == Some(f.ids[1])).await;
    time::pause();
    assert!(f.shortcuts.handle_key(space.clone()));
    eventually(|| f.sink.snapshot().mixes[0].program == Some(f.ids[0])).await;
    assert!(f.sink.snapshot().inputs[2].audio.muted);
    success(&server, "SetDynamicInput1&Value=3").await;
    time::advance(Duration::from_millis(60)).await;
    eventually(|| !f.sink.snapshot().inputs[2].audio.muted).await;
    assert!(f.sink.snapshot().inputs[0].audio.muted);
    f.apply(C::ReportInputPlayback {
        id: f.ids[0],
        state: InputState::Completed,
        position_ms: 100,
        duration_ms: 100,
    })
    .await;
    eventually(|| f.sink.snapshot().mixes[0].preview == Some(f.ids[2])).await;
    assert_eq!(
        http(
            server.http_addr,
            "DELETE",
            &format!("/api/v1/shortcuts/{}", keyboard.id),
            "",
            ""
        )
        .await
        .status(),
        204
    );
    assert!(!f.shortcuts.handle_key(space));

    check_remote_shortcut_triggers(&f, &server).await;
    f.finish(server).await;
}

async fn check_remote_shortcut_triggers(f: &Fixture, server: &ApiServerHandle) {
    for (trigger, path) in [
        (
            TriggerSource::Http {
                endpoint_tag: "web-trigger".into(),
            },
            "/api/?Function=web-trigger",
        ),
        (
            TriggerSource::Tcp {
                command_tag: "line-trigger".into(),
            },
            "",
        ),
        (
            TriggerSource::WebSocket {
                client_tag: "socket-trigger".into(),
            },
            "",
        ),
    ] {
        let target = Some(InputTarget::Id(f.ids[0]));
        f.shortcuts
            .upsert(rule(trigger.clone(), "AudioOn", target, "", 0))
            .unwrap();
        f.apply(C::SetInputMute {
            id: f.ids[0],
            muted: true,
        })
        .await;
        match trigger {
            TriggerSource::Http { .. } => assert_eq!(get(server, path).await.status(), 200),
            TriggerSource::Tcp { .. } => {
                let mut socket = tcp(server).await;
                assert_eq!(
                    exchange(&mut socket, "FUNCTION line-trigger").await,
                    "FUNCTION OK Completed\r\n"
                );
            }
            TriggerSource::WebSocket { .. } => {
                let mut socket = websocket(server).await;
                assert_eq!(ws_frame(&mut socket).await["type"], "snapshot");
                ws_send(
                    &mut socket,
                    json!({"type":"function","id":"ws-trigger","function":"socket-trigger"}),
                )
                .await;
                assert_eq!(ws_frame(&mut socket).await["type"], "ack");
            }
            _ => unreachable!(),
        }
        eventually(|| !f.sink.snapshot().inputs[0].audio.muted).await;
    }
}

#[tokio::test]
async fn api_17_anti_loop_and_recursion() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let trigger = TriggerSource::InputEvent {
        input: f.ids[0],
        kind: InputTriggerKind::OnTransitionIn,
    };
    let invalid = rule(trigger, "Fade", None, "", 0);
    assert_eq!(
        post(&server, "/api/v1/shortcuts", json!(invalid))
            .await
            .status(),
        400
    );
    let trigger = TriggerSource::InputEvent {
        input: f.ids[0],
        kind: InputTriggerKind::OnSourceConnected,
    };
    f.shortcuts
        .upsert(rule(trigger, "PreviewInputNext", None, "", 0))
        .unwrap();
    time::pause();
    let mut preview = 1;
    for index in 0..8 {
        f.apply(C::ReportSourceHealth {
            id: f.ids[0],
            health: SourceHealth::Disconnected,
        })
        .await;
        f.apply(C::ReportSourceHealth {
            id: f.ids[0],
            health: SourceHealth::Ready,
        })
        .await;
        if index < 5 {
            preview = (preview + 1) % 3;
            eventually(|| f.sink.snapshot().mixes[0].preview == Some(f.ids[preview])).await;
        } else {
            time::sleep(Duration::from_millis(20)).await;
            assert_eq!(f.sink.snapshot().mixes[0].preview, Some(f.ids[preview]));
        }
    }
    time::advance(Duration::from_secs(10)).await;
    f.apply(C::ReportSourceHealth {
        id: f.ids[0],
        health: SourceHealth::Disconnected,
    })
    .await;
    f.apply(C::ReportSourceHealth {
        id: f.ids[0],
        health: SourceHealth::Ready,
    })
    .await;
    eventually(|| f.sink.snapshot().mixes[0].preview == Some(f.ids[(preview + 1) % 3])).await;
    f.finish(server).await;
}

#[tokio::test]
async fn api_18_midi_osc_and_feedback() {
    let mut f = Fixture::new(ApiConfig::default(), 256).await;
    let midi = Arc::new(MockMidiBackend::default());
    let osc = Arc::new(MockOscBackend::default());
    f.shortcuts = f
        .shortcuts
        .with_backends(Some(midi.clone()), Some(osc.clone()));
    f.shortcuts
        .upsert(rule(
            TriggerSource::Midi {
                device: None,
                channel: 1,
                kind: MidiMessageKind::ControlChange,
                number: 7,
                value_match: None,
            },
            "SetVolume",
            Some(InputTarget::Id(f.ids[0])),
            "",
            0,
        ))
        .unwrap();
    f.shortcuts
        .upsert(rule(
            TriggerSource::Osc {
                address: "/openmix/cut".into(),
            },
            "Cut",
            None,
            "",
            0,
        ))
        .unwrap();
    f.shortcuts
        .upsert_activator(ActivatorRule {
            id: Uuid::new_v4(),
            kind: ActivatorKind::InputProgram,
            input: Some(f.ids[1]),
            target: ActivatorOutputTarget::MidiOut {
                device: None,
                channel: 1,
                kind: MidiMessageKind::NoteOn,
                number: 12,
                on_value: 127,
                off_value: 0,
            },
        })
        .unwrap();
    let server = f.start().await;
    midi.inbound_sender()
        .send(MidiInboundEvent {
            device: "mock".into(),
            channel: 1,
            kind: MidiMessageKind::ControlChange,
            number: 7,
            value: 64,
        })
        .await
        .unwrap();
    eventually(|| (f.sink.snapshot().inputs[0].audio.volume - 50.4).abs() < 0.02).await;
    osc.inbound_sender()
        .send(OscInboundEvent {
            source: server.tcp_addr,
            address: "/openmix/cut".into(),
            value: None,
        })
        .await
        .unwrap();
    eventually(|| f.sink.snapshot().mixes[0].program == Some(f.ids[1])).await;
    eventually(|| {
        midi.take_sent()
            .iter()
            .any(|(_, bytes)| *bytes == [0x90, 12, 127])
    })
    .await;
    f.finish(server).await;
}

#[tokio::test]
async fn api_19_authentication_and_limits() {
    let f = Fixture::new(
        ApiConfig {
            auth: ApiAuthConfig {
                mode: AuthMode::BearerToken {
                    token: "secret".into(),
                },
                allow_unauthenticated_health: true,
            },
            max_http_body_bytes: 128,
            max_connections: 1,
            ..ApiConfig::default()
        },
        256,
    )
    .await;
    let server = f.start().await;
    for path in ["/api/", "/api/v1/state", "/api/v1/ws"] {
        let response = get(&server, path).await;
        assert_eq!(response.status(), 401);
        assert!(response.headers.contains("www-authenticate: Bearer"));
    }
    assert_eq!(get(&server, "/api/v1/health").await.status(), 200);
    let auth = "Authorization: Bearer secret\r\n";
    let forbidden_origin = http(
        server.http_addr,
        "GET",
        "/api/v1/ws",
        "Authorization: Bearer secret\r\nOrigin: https://other.example\r\n",
        "",
    )
    .await;
    assert_eq!(forbidden_origin.status(), 403);
    assert_eq!(
        http(server.http_addr, "GET", "/api/", auth, "")
            .await
            .status(),
        200
    );
    assert_eq!(
        http(server.http_addr, "POST", "/api/", auth, &"X".repeat(129))
            .await
            .status(),
        413
    );
    let mut stream = tcp(&server).await;
    assert_eq!(
        exchange(&mut stream, "FUNCTION Cut").await,
        "ER Authentication required\r\n"
    );
    let mut extra = BufReader::new(TcpStream::connect(server.tcp_addr).await.unwrap());
    assert_eq!(line(&mut extra).await, "");
    for _ in 0..3 {
        assert_eq!(
            exchange(&mut stream, "AUTH wrong").await,
            "AUTH ER Invalid credentials\r\n"
        );
    }
    assert_eq!(line(&mut stream).await, "");
    let mut stream = tcp(&server).await;
    assert_eq!(exchange(&mut stream, "AUTH secret").await, "AUTH OK\r\n");
    assert_eq!(
        exchange(&mut stream, "FUNCTION Cut").await,
        "FUNCTION OK Completed\r\n"
    );
    // Send exactly the bounded overflow amount without relying on a socket reset.
    stream
        .get_mut()
        .write_all(&vec![b'X'; 65_537])
        .await
        .unwrap();
    assert_eq!(line(&mut stream).await, "ER Line too long\r\n");
    assert_eq!(line(&mut stream).await, "");
    f.finish(server).await;
}

#[tokio::test]
async fn api_20_graceful_shutdown() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let mut tcp = tcp(&server).await;
    assert_eq!(
        exchange(&mut tcp, "SUBSCRIBE TALLY").await,
        "SUBSCRIBE OK TALLY\r\n"
    );
    let _ = line(&mut tcp).await;
    let mut ws = websocket(&server).await;
    assert_eq!(ws_frame(&mut ws).await["type"], "snapshot");
    success(&server, "SetVolumeFade&Input=1&Value=0,60000").await;
    let key = KeyInputEvent {
        key: "F3".into(),
        modifiers: KeyModifiers::default(),
        global: false,
    };
    f.shortcuts
        .upsert(rule(
            TriggerSource::Keyboard {
                key: key.key.clone(),
                modifiers: key.modifiers,
                global: false,
            },
            "Cut",
            None,
            "",
            60_000,
        ))
        .unwrap();
    assert!(f.shortcuts.handle_key(key));
    let mut partial_request = TcpStream::connect(server.http_addr).await.unwrap();
    partial_request
        .write_all(
            b"POST /api/v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{",
        )
        .await
        .unwrap();
    let start = Instant::now();
    f.token.cancel();
    let close = time::timeout(DEADLINE, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(close,Message::Close(Some(frame)) if frame.code == tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Away)
    );
    assert_eq!(line(&mut tcp).await, "QUIT OK\r\n");
    assert_eq!(line(&mut tcp).await, "");
    f.finish(server).await;
    let mut response = Vec::new();
    let _ = time::timeout(DEADLINE, partial_request.read_to_end(&mut response))
        .await
        .unwrap();
    assert!(start.elapsed() < DEADLINE);
}

#[tokio::test]
async fn browser_request_checks_cover_reads_commands_and_preflights() {
    let f = Fixture::new(
        ApiConfig {
            http_allowed_hosts: vec!["mixer.example:8443".into()],
            cors_allowed_origins: vec!["https://panel.example".into()],
            ..ApiConfig::default()
        },
        256,
    )
    .await;
    let server = f.start().await;
    let addr = server.http_addr;
    for path in ["/api/", "/api/v1/state", "/api/v1/health"] {
        assert_eq!(
            http_with_host(addr, "rebind.example", "GET", path, "", "")
                .await
                .status(),
            403
        );
    }
    for headers in [
        "Origin: https://untrusted.example\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
        "Origin: https://panel.example\r\nSec-Fetch-Site: cross-site\r\n",
    ] {
        assert_eq!(
            http(addr, "GET", "/api/?Function=Cut", headers, "")
                .await
                .status(),
            403
        );
    }
    assert_eq!(f.sink.snapshot().mixes[0].program, Some(f.ids[0]));
    let preflight = "Origin: https://panel.example\r\nAccess-Control-Request-Method: POST\r\n";
    let response = http_with_host(
        addr,
        "mixer.example:8443",
        "OPTIONS",
        "/api/v1/command",
        preflight,
        "",
    )
    .await;
    assert_eq!(response.status(), 200);
    assert!(
        response
            .headers
            .contains("access-control-allow-origin: https://panel.example")
    );
    assert_eq!(
        http_with_host(
            addr,
            "rebind.example",
            "OPTIONS",
            "/api/v1/command",
            preflight,
            ""
        )
        .await
        .status(),
        403
    );
    for (host, status) in [
        ("mixer.example:8443", 200),
        ("mixer.example:8444", 403),
        ("[::1]:8443", 200),
    ] {
        assert_eq!(
            http_with_host(
                addr,
                host,
                "GET",
                "/api/v1/state",
                "Origin: https://panel.example\r\n",
                ""
            )
            .await
            .status(),
            status
        );
    }
    f.finish(server).await;
}

#[tokio::test]
async fn v1_posts_require_json_before_dispatch() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    let addr = server.http_addr;
    let command = json!({"kind":"function","function":"Cut"}).to_string();
    let shortcut = serde_json::to_string(&rule(
        TriggerSource::Http {
            endpoint_tag: "test".into(),
        },
        "Cut",
        None,
        "",
        0,
    ))
    .unwrap();
    for (path, payload) in [
        ("/api/v1/command", command),
        ("/api/v1/shortcuts", shortcut),
    ] {
        for headers in [
            "",
            "Content-Type: text/plain\r\n",
            "Content-Type: application/json\r\nContent-Type: text/plain\r\n",
        ] {
            assert_eq!(
                http(addr, "POST", path, headers, &payload).await.status(),
                415
            );
        }
        assert_eq!(f.sink.snapshot().mixes[0].program, Some(f.ids[0]));
        assert_eq!(f.shortcuts.rules(), []);
        // Check a parameterized media type without changing the fixture state.
        assert_eq!(
            http(
                addr,
                "POST",
                path,
                "Content-Type: application/json; charset=utf-8\r\n",
                "{"
            )
            .await
            .status(),
            400
        );
    }
    f.finish(server).await;
}

#[tokio::test]
async fn unsandboxed_file_functions_reject_windows_network_and_device_paths() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    for (name, path) in [
        (
            "OpenPreset",
            r"\\localhost\openmix-test-missing\file.omx.json",
        ),
        ("SavePreset", r"\\?\C:\openmix-test-missing\file.omx.json"),
        ("Snapshot", r"\\.\C:\file.png"),
    ] {
        let response = post(
            &server,
            "/api/v1/command",
            json!({"kind":"function","function":name,"value":path}),
        )
        .await;
        assert_eq!(response.status(), 403, "{}", response.body);
        assert_eq!(response.json()["code"], "ForbiddenPath");
    }
    f.finish(server).await;
}

#[tokio::test]
async fn cancelling_api_leaves_the_caller_token_and_engine_running() {
    let f = Fixture::new(ApiConfig::default(), 256).await;
    let server = f.start().await;
    server.cancel();
    time::timeout(DEADLINE, server.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!f.token.is_cancelled());
    time::timeout(DEADLINE, f.sink.dispatch(C::SetRecording { active: true }))
        .await
        .unwrap()
        .unwrap();
    f.token.cancel();
    f.actor.await.unwrap();
}

#[tokio::test]
async fn http_header_timeout_releases_a_saturated_connection_slot() {
    let f = Fixture::new(
        ApiConfig {
            max_connections: 1,
            ..ApiConfig::default()
        },
        256,
    )
    .await;
    let server = f.start().await;
    let mut slow = BufReader::new(TcpStream::connect(server.http_addr).await.unwrap());
    slow.get_mut()
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    assert!(line(&mut slow).await.starts_with("HTTP/1.1 200"));
    slow.get_mut()
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost:")
        .await
        .unwrap();

    let mut queued = BufReader::new(TcpStream::connect(server.http_addr).await.unwrap());
    queued
        .get_mut()
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    assert!(
        time::timeout(
            Duration::from_millis(250),
            queued.read_to_string(&mut response)
        )
        .await
        .is_err()
    );
    assert_eq!(response, "");
    time::timeout(Duration::from_secs(8), queued.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"));
    let mut remaining = Vec::new();
    time::timeout(DEADLINE, slow.read_to_end(&mut remaining))
        .await
        .unwrap()
        .unwrap();
    f.finish(server).await;
}
