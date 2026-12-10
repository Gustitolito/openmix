//! The REST and WebSocket subset used by a native Studio.
#![forbid(unsafe_code)]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use webrtc::ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer};

pub(super) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone)]
pub(super) struct Rest {
    client: Client,
    base: Url,
    key: String,
}

#[derive(Deserialize)]
pub(super) struct RoomCredentials {
    pub(super) room_id: String,
    host_token: String,
}

#[derive(Deserialize)]
pub(super) struct SlotInfo {
    pub(super) slot_id: String,
    pub(super) join_url: String,
    #[serde(default)]
    pub(super) connected: bool,
    pub(super) guest_display_name: Option<String>,
}

#[derive(Deserialize)]
struct RoomInfo {
    slots: Vec<SlotInfo>,
}

#[derive(Deserialize)]
pub(super) struct IceServer {
    urls: Vec<String>,
    username: Option<String>,
    credential: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Incoming {
    AuthOk {
        role: String,
        room_id: String,
        ice_servers: Vec<IceServer>,
        slots: Option<Vec<SlotInfo>>,
    },
    AuthError,
    GuestJoined {
        slot_id: String,
        display_name: String,
    },
    GuestLeft {
        slot_id: String,
    },
    Answer {
        slot_id: String,
        sdp: String,
    },
    IceCandidate {
        slot_id: String,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    MediaState {
        slot_id: String,
        audio_muted: bool,
        video_muted: bool,
    },
    Pong {
        ts_ms: u64,
    },
    #[serde(other)]
    Other,
}

pub(super) struct Session {
    pub(super) socket: Socket,
    pub(super) ice_servers: Vec<RTCIceServer>,
    pub(super) slots: Vec<SlotInfo>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum SignalError {
    Unavailable,
    Unauthorized,
    MissingRoom,
    RoomTokenUnavailable,
    RequestRejected,
}

impl SignalError {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "Call server is unavailable",
            Self::Unauthorized => "Call server rejected Studio authentication",
            Self::MissingRoom => "Call room no longer exists",
            Self::RoomTokenUnavailable => {
                "Call room host token is unavailable in this Studio session"
            }
            Self::RequestRejected => "Call server rejected the request",
        }
    }
}

impl Rest {
    pub(super) fn new(client: Client, base: Url, key: String) -> Self {
        Self { client, base, key }
    }

    pub(super) async fn create_room(&self) -> Result<RoomCredentials, SignalError> {
        self.request(Method::POST, &[], Some(json!({})))
            .await?
            .json()
            .await
            .map_err(|_| SignalError::RequestRejected)
    }

    pub(super) async fn room_exists(&self, id: &str) -> Result<(), SignalError> {
        self.request(Method::GET, &[id], None).await?;
        Ok(())
    }

    pub(super) async fn slots(&self, room: &str) -> Result<Vec<SlotInfo>, SignalError> {
        let info: RoomInfo = self
            .request(Method::GET, &[room], None)
            .await?
            .json()
            .await
            .map_err(|_| SignalError::RequestRejected)?;
        Ok(info.slots)
    }

    pub(super) async fn create_slot(
        &self,
        room: &str,
        label: &str,
    ) -> Result<SlotInfo, SignalError> {
        self.request(
            Method::POST,
            &[room, "slots"],
            Some(json!({"label": label})),
        )
        .await?
        .json()
        .await
        .map_err(|_| SignalError::RequestRejected)
    }

    pub(super) async fn rotate(&self, room: &str, slot: &str) -> Result<SlotInfo, SignalError> {
        self.request(Method::POST, &[room, "slots", slot, "rotate"], None)
            .await?
            .json()
            .await
            .map_err(|_| SignalError::RequestRejected)
    }

    pub(super) async fn delete_slot(&self, room: &str, slot: &str) -> Result<(), SignalError> {
        self.request(Method::DELETE, &[room, "slots", slot], None)
            .await?;
        Ok(())
    }

    pub(super) async fn delete_room(&self, room: &str) {
        let _ = self.request(Method::DELETE, &[room], None).await;
    }

    async fn request(
        &self,
        method: Method,
        segments: &[&str],
        body: Option<Value>,
    ) -> Result<reqwest::Response, SignalError> {
        let mut url = self.endpoint(&["api", "v1", "rooms"]);
        url.path_segments_mut()
            .expect("HTTP URL has path segments")
            .extend(segments);
        let mut request = self.client.request(method, url).bearer_auth(&self.key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| SignalError::Unavailable)?;
        match response.status() {
            status if status.is_success() => Ok(response),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SignalError::Unauthorized),
            StatusCode::NOT_FOUND => Err(SignalError::MissingRoom),
            status if status.is_server_error() => Err(SignalError::Unavailable),
            _ => Err(SignalError::RequestRejected),
        }
    }

    fn endpoint(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("HTTP URL has path segments")
            .pop_if_empty()
            .extend(segments);
        url
    }

    pub(super) async fn connect(&self, room: &RoomCredentials) -> Result<Session, SignalError> {
        timeout(IO_TIMEOUT, self.authenticate(room))
            .await
            .map_err(|_| SignalError::Unavailable)?
    }

    async fn authenticate(&self, room: &RoomCredentials) -> Result<Session, SignalError> {
        let mut url = self.endpoint(&["ws", "studio"]);
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|()| SignalError::RequestRejected)?;
        let config = WebSocketConfig::default()
            .max_frame_size(Some(64 * 1024))
            .max_message_size(Some(64 * 1024));
        let (mut socket, _) = connect_async_with_config(url.as_str(), Some(config), false)
            .await
            .map_err(|_| SignalError::Unavailable)?;
        send(
            &mut socket,
            json!({
                "type": "studio_auth", "room_id": room.room_id, "host_token": room.host_token,
            }),
        )
        .await?;
        match receive(&mut socket).await? {
            Incoming::AuthOk {
                role,
                room_id,
                ice_servers,
                slots,
            } if role == "studio" && room_id == room.room_id => Ok(Session {
                socket,
                ice_servers: ice_servers
                    .into_iter()
                    .map(|server| RTCIceServer {
                        urls: server.urls,
                        username: server.username.unwrap_or_default(),
                        credential: server.credential.unwrap_or_default(),
                    })
                    .collect(),
                slots: slots.unwrap_or_default(),
            }),
            Incoming::AuthError => Err(SignalError::Unauthorized),
            _ => Err(SignalError::RequestRejected),
        }
    }
}

pub(super) fn base_url(value: &str) -> Option<Url> {
    let mut url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    // Canonicalize trailing slashes so equivalent inputs share a room.
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Some(url)
}

pub(super) async fn send(socket: &mut Socket, message: Value) -> Result<(), SignalError> {
    timeout(
        IO_TIMEOUT,
        socket.send(Message::Text(message.to_string().into())),
    )
    .await
    .map_err(|_| SignalError::Unavailable)?
    .map_err(|_| SignalError::Unavailable)
}

pub(super) async fn receive(socket: &mut Socket) -> Result<Incoming, SignalError> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => {
                if let Ok(message) = serde_json::from_str(&text) {
                    return Ok(message);
                }
            }
            Some(Ok(Message::Ping(_))) => {
                timeout(IO_TIMEOUT, socket.flush())
                    .await
                    .map_err(|_| SignalError::Unavailable)?
                    .map_err(|_| SignalError::Unavailable)?;
            }
            Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(SignalError::Unavailable),
            _ => {}
        }
    }
}

pub(super) fn candidate_message(slot_id: &str, ice: &RTCIceCandidateInit) -> Value {
    json!({
        "type": "ice_candidate", "slot_id": slot_id, "candidate": ice.candidate,
        "sdp_mid": ice.sdp_mid, "sdp_mline_index": ice.sdp_mline_index,
    })
}
