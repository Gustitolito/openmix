#![forbid(unsafe_code)]

use std::{net::SocketAddr, time::Duration};

use axum::{
    body::Bytes,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use futures_util::{SinkExt as _, StreamExt as _};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use openmix_call_server::{Config, SignalMessage, serve};
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const KEY_FIXTURE: &str = "fixture-for-studio-auth-only";
const IO_TIMEOUT: Duration = Duration::from_secs(8);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Server {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(settings: &[(&str, &str)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = Config::from_lookup(
            |name| {
                settings
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).into())
                    .or_else(|| match name {
                        "HOST_API_KEY" => Some(KEY_FIXTURE.into()),
                        "CALL_PUBLIC_URL" => Some(format!("http://{addr}")),
                        _ => None,
                    })
            },
            false,
        )
        .unwrap();
        let task = tokio::spawn(async move { serve(listener, config).await.unwrap() });
        Self { addr, task }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        key: Option<&str>,
        payload: Option<Value>,
        guest_header: Option<&str>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        timeout(IO_TIMEOUT, async {
            let stream = TcpStream::connect(self.addr).await.unwrap();
            let (mut send, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .unwrap();
            tokio::spawn(connection);
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, self.addr.to_string());
            if let Some(key) = key {
                request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
            }
            if let Some(token) = guest_header {
                request = request.header("x-guest-token", token);
            }
            let body = payload.map_or_else(Bytes::new, |value| Bytes::from(value.to_string()));
            if !body.is_empty() {
                request = request.header(header::CONTENT_TYPE, "application/json");
            }
            let response = send
                .send_request(request.body(Full::new(body)).unwrap())
                .await
                .unwrap();
            let (parts, body) = response.into_parts();
            (
                parts.status,
                parts.headers,
                body.collect().await.unwrap().to_bytes(),
            )
        })
        .await
        .unwrap()
    }

    async fn studio_api(
        &self,
        method: Method,
        path: &str,
        payload: Option<Value>,
        expected: StatusCode,
    ) -> Value {
        let (status, _, body) = self
            .request(method, path, Some(KEY_FIXTURE), payload, None)
            .await;
        assert_eq!(status, expected);
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        }
    }

    async fn bootstrap(&self, token: &str, expected: StatusCode) -> Value {
        let (status, _, body) = self
            .request(
                Method::POST,
                "/api/v1/guest/bootstrap",
                None,
                Some(json!({"token": token})),
                None,
            )
            .await;
        assert_eq!(status, expected);
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        }
    }

    async fn ws(&self, path: &str) -> Socket {
        timeout(
            IO_TIMEOUT,
            connect_async(format!("ws://{}{path}", self.addr)),
        )
        .await
        .unwrap()
        .unwrap()
        .0
    }

    async fn health(&self) -> Value {
        let (status, _, body) = self
            .request(Method::GET, "/healthz", None, None, None)
            .await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }

    async fn room(&self) -> Value {
        self.studio_api(
            Method::POST,
            "/api/v1/rooms",
            Some(json!({"label": "Control", "max_slots": 1})),
            StatusCode::CREATED,
        )
        .await
    }

    async fn slot(&self, room_path: &str) -> Value {
        self.studio_api(
            Method::POST,
            &format!("{room_path}/slots"),
            Some(json!({"label": "Interview"})),
            StatusCode::CREATED,
        )
        .await
    }

    async fn guest(&self, token: &str, display_name: &str) -> Socket {
        let mut ws = self.ws("/ws/guest").await;
        send(
            &mut ws,
            &json!({"type": "guest_auth", "token": token, "display_name": display_name}),
        )
        .await;
        ws
    }

    async fn studio(&self, room: &Value) -> Socket {
        let mut ws = self.ws("/ws/studio").await;
        send(&mut ws, &json!({"type": "studio_auth", "host_token": room["host_token"], "room_id": room["room_id"]})).await;
        ws
    }
}

async fn send(ws: &mut Socket, message: &Value) {
    ws.send(Message::Text(message.to_string().into()))
        .await
        .unwrap();
}

async fn receive(ws: &mut Socket) -> Message {
    timeout(IO_TIMEOUT, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn receive_json(ws: &mut Socket) -> Value {
    let message = receive(ws).await;
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn expect_close(ws: &mut Socket, expected: u16) {
    let Message::Close(Some(close)) = receive(ws).await else {
        panic!("expected WebSocket close frame");
    };
    assert_eq!(u16::from(close.code), expected);
}

fn string<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap()
}

#[tokio::test]
async fn rest_routes_require_bearer_before_parsing_the_body() {
    let server = Server::start(&[]).await;
    for (method, path) in [
        (Method::POST, "/api/v1/rooms"),
        (Method::GET, "/api/v1/rooms/rm_missing"),
        (Method::DELETE, "/api/v1/rooms/rm_missing"),
        (Method::POST, "/api/v1/rooms/rm_missing/slots"),
        (
            Method::POST,
            "/api/v1/rooms/rm_missing/slots/sl_missing/rotate",
        ),
        (Method::DELETE, "/api/v1/rooms/rm_missing/slots/sl_missing"),
    ] {
        for auth in [None, Some("fixture-for-studio-auth-onlX")] {
            let (status, headers, _) = server
                .request(method.clone(), path, auth, Some(json!(false)), None)
                .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(headers[header::WWW_AUTHENTICATE], "Bearer");
        }
    }
    server
        .bootstrap("inactive-token", StatusCode::UNAUTHORIZED)
        .await;
    assert_eq!(
        server.health().await,
        json!({
            "status": "ok", "service": "openmix-call-server", "version": env!("CARGO_PKG_VERSION"),
            "rooms": 0, "connected_guests": 0
        })
    );
}

#[tokio::test]
async fn guest_html_has_a_hash_only_inline_policy_and_no_referrer() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest as _, Sha256};

    let server = Server::start(&[]).await;
    for path in ["/", "/join/untrusted"] {
        let (status, headers, body) = server.request(Method::GET, path, None, None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.contains("default-src 'none'"));
        assert!(policy.contains("frame-ancestors 'none'"));
        assert!(!policy.contains("unsafe-inline"));
        let html = std::str::from_utf8(&body).unwrap();
        for tag in ["script", "style"] {
            let (_, remainder) = html.split_once(&format!("<{tag}>")).unwrap();
            let (inline, _) = remainder.split_once(&format!("</{tag}>")).unwrap();
            let hash = STANDARD.encode(Sha256::digest(inline.replace("\r\n", "\n")));
            assert!(policy.contains(&format!("{tag}-src 'sha256-{hash}'")));
        }
    }
}

#[tokio::test]
async fn websocket_auth_rejects_bad_first_frames_and_overlong_names() {
    let server = Server::start(&[]).await;
    let room = server.room().await;
    let room_path = format!("/api/v1/rooms/{}", string(&room, "room_id"));
    let slot = server.slot(&room_path).await;
    let mut wrong_role = server.ws("/ws/studio").await;
    send(&mut wrong_role, &json!({"type": "ping", "ts_ms": 5})).await;
    assert_eq!(receive_json(&mut wrong_role).await["type"], "auth_error");
    expect_close(&mut wrong_role, 4001).await;
    let mut wrong_host = server.ws("/ws/studio").await;
    send(
        &mut wrong_host,
        &json!({"type": "studio_auth", "host_token": "invalid", "room_id": room["room_id"]}),
    )
    .await;
    assert_eq!(receive_json(&mut wrong_host).await["type"], "auth_error");
    expect_close(&mut wrong_host, 4001).await;
    let mut overlong = server
        .guest(string(&slot, "guest_token"), &"ç".repeat(65))
        .await;
    assert_eq!(receive_json(&mut overlong).await["type"], "auth_error");
    expect_close(&mut overlong, 4001).await;
}

#[tokio::test]
async fn websocket_auth_times_out_without_a_first_frame() {
    let server = Server::start(&[]).await;
    let room = server.room().await;
    let path = format!("/api/v1/rooms/{}", string(&room, "room_id"));
    let slot = server.slot(&path).await;
    let mut ws = server
        .ws(&format!("/ws/guest?token={}", string(&slot, "guest_token")))
        .await;
    assert_eq!(receive_json(&mut ws).await["type"], "auth_error");
    expect_close(&mut ws, 4001).await;
}

async fn join(server: &Server, studio_ws: &mut Socket, token: &str, slot_id: &str) -> Socket {
    let mut guest_ws = server.guest(token, "Maria").await;
    let auth = receive_json(&mut guest_ws).await;
    assert_eq!(auth["type"], "auth_ok");
    assert_eq!(auth["role"], "guest");
    assert_eq!(auth["slot_id"], slot_id);
    assert_eq!(auth["studio_online"], true);
    assert_eq!(
        receive_json(studio_ws).await,
        json!({"type": "guest_joined", "slot_id": slot_id, "display_name": "Maria"})
    );
    guest_ws
}

async fn exercise_signaling(studio: &mut Socket, guest: &mut Socket, slot_id: &str) {
    send(
        guest,
        &json!({"type": "answer", "slot_id": "sl_elsewhere", "sdp": "wrong"}),
    )
    .await;
    send(
        guest,
        &json!({"type": "offer", "slot_id": slot_id, "sdp": "wrong role"}),
    )
    .await;
    let ice = json!({"type": "ice_candidate", "slot_id": slot_id, "candidate": "candidate:1", "sdp_mid": "0", "sdp_mline_index": 0});
    for message in [
        json!({"type": "offer", "slot_id": slot_id, "sdp": "v=0\r\n"}),
        ice.clone(),
        json!({"type": "tally", "slot_id": slot_id, "state": "preview"}),
        json!({"type": "tally", "slot_id": slot_id, "state": "program"}),
        json!({"type": "director_cue", "slot_id": slot_id, "text": "You are up next"}),
    ] {
        send(studio, &message).await;
        assert_eq!(receive_json(guest).await, message);
    }
    for message in [
        json!({"type": "answer", "slot_id": slot_id, "sdp": "v=0\r\n"}),
        ice,
        json!({"type": "media_state", "slot_id": slot_id, "audio_muted": true, "video_muted": false}),
    ] {
        send(guest, &message).await;
        assert_eq!(receive_json(studio).await, message);
    }
    send(guest, &json!({"type": "ping", "ts_ms": 42})).await;
    assert_eq!(
        receive_json(guest).await,
        json!({"type": "pong", "ts_ms": 42})
    );
}

async fn rotate_and_kick(
    server: &Server,
    studio: &mut Socket,
    slot: &Value,
    slot_path: &str,
) -> Socket {
    let slot_id = string(slot, "slot_id");
    let token = string(slot, "guest_token");
    let mut peer = join(server, studio, token, slot_id).await;
    assert_eq!(server.health().await["connected_guests"], 1);
    exercise_signaling(studio, &mut peer, slot_id).await;

    let rotated = server
        .studio_api(
            Method::POST,
            &format!("{slot_path}/rotate"),
            None,
            StatusCode::OK,
        )
        .await;
    let new_token = string(&rotated, "guest_token");
    assert_ne!(new_token, token);
    expect_close(&mut peer, 4003).await;
    assert_eq!(receive_json(studio).await["reason"], "token_rotated");
    server.bootstrap(token, StatusCode::UNAUTHORIZED).await;
    let mut revoked = server.guest(token, "Maria").await;
    assert_eq!(receive_json(&mut revoked).await["type"], "auth_error");
    expect_close(&mut revoked, 4001).await;
    server.bootstrap(new_token, StatusCode::OK).await;

    let mut peer = join(server, studio, new_token, slot_id).await;
    send(
        studio,
        &json!({"type": "kick_guest", "slot_id": slot_id, "reason": "Removed by director"}),
    )
    .await;
    expect_close(&mut peer, 4002).await;
    assert_eq!(receive_json(studio).await["reason"], "kicked");
    join(server, studio, new_token, slot_id).await
}

#[tokio::test]
async fn full_call_lifecycle_relays_and_revokes_sessions() {
    let server = Server::start(&[("MAX_ROOMS", "1"), ("MAX_SLOTS_PER_ROOM", "1")]).await;
    let room = server.room().await;
    server
        .studio_api(Method::POST, "/api/v1/rooms", None, StatusCode::CONFLICT)
        .await;
    let room_path = format!("/api/v1/rooms/{}", string(&room, "room_id"));
    let slot = server.slot(&room_path).await;
    let slot_path = format!("{room_path}/slots/{}", string(&slot, "slot_id"));
    server
        .studio_api(
            Method::POST,
            &format!("{room_path}/slots"),
            Some(json!({"label": "Extra"})),
            StatusCode::CONFLICT,
        )
        .await;
    let token = string(&slot, "guest_token");
    assert_eq!(token.len(), 22);
    assert!(
        token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    );
    let bootstrap = server.bootstrap(token, StatusCode::OK).await;
    assert_eq!(bootstrap["room_label"], "Control");
    assert_eq!(bootstrap["slot_label"], "Interview");
    assert_eq!(bootstrap["slot_id"], slot["slot_id"]);
    assert_eq!(
        bootstrap["ws_url"],
        format!("ws://{}/ws/guest", server.addr)
    );
    let (header_status, _, _) = server
        .request(
            Method::POST,
            "/api/v1/guest/bootstrap",
            None,
            None,
            Some(token),
        )
        .await;
    assert_eq!(header_status, StatusCode::OK);

    let mut studio_ws = server.studio(&room).await;
    let auth = receive_json(&mut studio_ws).await;
    assert_eq!(auth["type"], "auth_ok");
    assert_eq!(auth["role"], "studio");
    assert_eq!(auth["slots"][0]["join_url"], slot["join_url"]);
    let mut guest_ws = rotate_and_kick(&server, &mut studio_ws, &slot, &slot_path).await;
    let status = server
        .studio_api(Method::GET, &room_path, None, StatusCode::OK)
        .await;
    assert_eq!(status["slots"][0]["connected"], true);
    assert_eq!(status["slots"][0]["guest_display_name"], "Maria");

    server
        .studio_api(Method::DELETE, &slot_path, None, StatusCode::NO_CONTENT)
        .await;
    expect_close(&mut guest_ws, 4002).await;
    assert_eq!(receive_json(&mut studio_ws).await["reason"], "slot_deleted");
    let invite = server.slot(&room_path).await;
    let token = string(&invite, "guest_token");
    let mut guest_ws = join(&server, &mut studio_ws, token, string(&invite, "slot_id")).await;
    server
        .studio_api(Method::DELETE, &room_path, None, StatusCode::NO_CONTENT)
        .await;
    expect_close(&mut guest_ws, 4002).await;
    expect_close(&mut studio_ws, 4002).await;
    server.bootstrap(token, StatusCode::UNAUTHORIZED).await;
    assert_eq!(server.health().await["rooms"], 0);
}

#[tokio::test]
async fn studio_reconnect_announces_presence_and_existing_guest_then_room_expires() {
    let server = Server::start(&[("ROOM_IDLE_TTL_SECS", "1")]).await;
    let room = server.room().await;
    let path = format!("/api/v1/rooms/{}", string(&room, "room_id"));
    let slot = server.slot(&path).await;
    let token = string(&slot, "guest_token");
    let mut guest_ws = server.guest(token, &"ç".repeat(64)).await;
    assert_eq!(receive_json(&mut guest_ws).await["studio_online"], false);
    sleep(Duration::from_millis(1100)).await;
    assert_eq!(server.health().await["rooms"], 1);
    for _ in 0..2 {
        let mut studio_ws = server.studio(&room).await;
        assert_eq!(
            receive_json(&mut studio_ws).await["slots"][0]["connected"],
            true
        );
        assert_eq!(receive_json(&mut studio_ws).await["type"], "guest_joined");
        assert_eq!(
            receive_json(&mut guest_ws).await,
            json!({"type": "studio_presence", "online": true})
        );
        studio_ws.close(None).await.unwrap();
        assert_eq!(
            receive_json(&mut guest_ws).await,
            json!({"type": "studio_presence", "online": false})
        );
    }
    guest_ws.close(None).await.unwrap();
    timeout(Duration::from_secs(4), async {
        while server.health().await["rooms"] != 0 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    server.bootstrap(token, StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
async fn oversized_messages_disconnect_the_sender() {
    let server = Server::start(&[]).await;
    let room = server.room().await;
    let path = format!("/api/v1/rooms/{}", string(&room, "room_id"));
    let slot = server.slot(&path).await;
    let mut studio = server.studio(&room).await;
    assert_eq!(receive_json(&mut studio).await["type"], "auth_ok");
    let mut guest = join(
        &server,
        &mut studio,
        string(&slot, "guest_token"),
        string(&slot, "slot_id"),
    )
    .await;
    send(
        &mut guest,
        &json!({"type": "answer", "slot_id": slot["slot_id"], "sdp": "x".repeat(64 * 1024)}),
    )
    .await;
    assert_eq!(receive_json(&mut studio).await["type"], "guest_left");
    assert_eq!(server.health().await["connected_guests"], 0);
}

#[test]
fn signaling_debug_redacts_payload_credentials_and_invite_urls() {
    let message: SignalMessage = serde_json::from_value(json!({
        "type": "auth_ok",
        "role": "studio",
        "room_id": "rm_fixture",
        "ice_servers": [{"urls": ["turn:call.example.com"], "username": "fixture-username", "credential": "fixture-credential"}],
        "slots": [{"slot_id": "sl_fixture", "label": "Guest", "connected": false, "join_url": "https://call.example.com/join/fixture-invite"}]
    })).unwrap();
    let debug = format!("{message:?}");
    assert!(debug.contains("<REDACTED>"));
    assert!(!debug.contains("fixture-credential"));
    assert!(!debug.contains("fixture-username"));
    assert!(!debug.contains("fixture-invite"));
    let SignalMessage::AuthOk {
        slots: Some(slots), ..
    } = message
    else {
        panic!("expected studio auth reply")
    };
    assert!(format!("{slots:?}").contains("<REDACTED>"));
    assert!(!format!("{slots:?}").contains("fixture-invite"));
    for auth in [
        json!({"type": "studio_auth", "room_id": "rm_fixture", "host_token": "fixture-credential"}),
        json!({"type": "guest_auth", "token": "fixture-credential", "display_name": "Guest"}),
    ] {
        let message: SignalMessage = serde_json::from_value(auth).unwrap();
        assert!(format!("{message:?}").contains("<REDACTED>"));
        assert!(!format!("{message:?}").contains("fixture-credential"));
    }
}

#[tokio::test]
async fn guest_html_sets_sendrecv_direction_before_answering() {
    let server = Server::start(&[]).await;
    let (status, _, body) = server.request(Method::GET, "/", None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let html = std::str::from_utf8(&body).unwrap();
    let (_, answer) = html.split_once("case 'offer':").unwrap();
    let (setup, _) = answer.split_once("pc.createAnswer()").unwrap();
    assert!(setup.contains("target.direction = 'sendrecv';"));
    assert!(setup.contains("if (track) await target.sender.replaceTrack(track);"));
}
