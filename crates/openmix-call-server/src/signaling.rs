use std::time::Duration;

use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    response::Response,
};
use subtle::ConstantTimeEq as _;
use tokio::{
    sync::{mpsc, watch},
    time::{self, Instant},
};

use crate::{
    Role,
    SignalMessage::{
        self, Answer, AuthError, AuthOk, DirectorCue, GuestAuth, GuestJoined, IceCandidate,
        KickGuest, MediaState, Offer, Ping, Pong, StudioAuth, StudioPresence, Tally,
    },
    config::digest,
    state::{AppState, Disconnect, Guest, Peer, Room, find_slot},
};

const MAX_MESSAGE_SIZE: usize = 64 * 1024;
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const OUTBOUND_CAPACITY: usize = 32;

pub(crate) async fn studio(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    websocket(upgrade, state, Role::Studio)
}

pub(crate) async fn guest(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    websocket(upgrade, state, Role::Guest)
}

fn websocket(upgrade: WebSocketUpgrade, state: AppState, role: Role) -> Response {
    upgrade
        .max_message_size(MAX_MESSAGE_SIZE)
        .max_frame_size(MAX_MESSAGE_SIZE)
        .write_buffer_size(0)
        .on_upgrade(move |socket| run(socket, state, role))
}

struct Session {
    room_id: String,
    slot_id: Option<String>,
    messages: mpsc::Sender<SignalMessage>,
}

async fn run(mut socket: WebSocket, state: AppState, role: Role) {
    let (messages, mut inbox) = mpsc::channel(OUTBOUND_CAPACITY);
    let (disconnect, mut closing) = watch::channel(None);
    let peer = Peer {
        messages: messages.clone(),
        disconnect,
    };
    let auth = time::timeout(AUTH_TIMEOUT, receive_auth(&mut socket))
        .await
        .ok()
        .flatten();
    let authenticated = authenticate(&state, role, auth, peer).await;
    let Some((room_id, slot_id, initial)) = authenticated else {
        send(
            &mut socket,
            AuthError {
                message: "Authentication failed".into(),
            },
        )
        .await;
        close(&mut socket, 4001, "Authentication failed").await;
        return;
    };
    let session = Session {
        room_id,
        slot_id,
        messages,
    };

    let shutdown = tokio::select! {
        biased;
        reason = closing.wait_for(Option::is_some) => reason.ok().and_then(|value| *value),
        () = exchange(&mut socket, &state, &session, &mut inbox, initial) => None,
    };
    detach(&state, &session).await;
    if let Some(reason) = shutdown {
        close(&mut socket, reason.code, reason.reason).await;
    }
}

async fn receive_auth(socket: &mut WebSocket) -> Option<SignalMessage> {
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            Message::Text(text) => return serde_json::from_str(&text).ok(),
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Binary(_) | Message::Close(_) => break,
        }
    }
    None
}

async fn authenticate(
    state: &AppState,
    role: Role,
    auth: Option<SignalMessage>,
    peer: Peer,
) -> Option<(String, Option<String>, Vec<SignalMessage>)> {
    match (role, auth?) {
        (
            Role::Studio,
            StudioAuth {
                room_id,
                host_token,
            },
        ) => {
            let mut rooms = state.rooms.lock().await;
            let room = rooms.get_mut(&room_id)?;
            if !bool::from(room.host_digest.ct_eq(&digest(&host_token))) {
                return None;
            }
            let mut initial = vec![AuthOk {
                role,
                room_id: room_id.clone(),
                slot_id: None,
                slot_label: None,
                studio_online: None,
                ice_servers: state.config.ice_servers("studio"),
                slots: Some(room.slot_summaries(&state.config)),
            }];
            let previous = room.studio.replace(peer);
            for (slot_id, slot) in &room.slots {
                if let Some(guest) = &slot.guest {
                    guest.peer.send(StudioPresence { online: true });
                    initial.push(GuestJoined {
                        slot_id: slot_id.clone(),
                        display_name: guest.display_name.clone(),
                    });
                }
            }
            if let Some(previous) = previous {
                previous.close(Disconnect::REPLACED);
            }
            Some((room_id, None, initial))
        }
        (
            Role::Guest,
            GuestAuth {
                token,
                display_name,
            },
        ) => {
            if display_name.chars().count() > 64 {
                return None;
            }
            let mut rooms = state.rooms.lock().await;
            let (room_id, slot_id) = find_slot(&rooms, &token)?;
            let room = rooms.get_mut(&room_id)?;
            let slot = room.slots.get_mut(&slot_id)?;
            let initial = vec![AuthOk {
                role,
                room_id: room_id.clone(),
                slot_id: Some(slot_id.clone()),
                slot_label: Some(slot.label.clone()),
                studio_online: Some(room.studio.is_some()),
                ice_servers: state.config.ice_servers(&slot_id),
                slots: None,
            }];
            let previous = slot.guest.replace(Guest {
                display_name: display_name.clone(),
                peer,
            });
            if let Some(previous) = previous {
                previous.peer.close(Disconnect::REPLACED);
                room.guest_left(&slot_id, Disconnect::REPLACED.event);
            }
            if let Some(studio) = &room.studio {
                studio.send(GuestJoined {
                    slot_id: slot_id.clone(),
                    display_name,
                });
            }
            Some((room_id, Some(slot_id), initial))
        }
        _ => None,
    }
}

async fn exchange(
    socket: &mut WebSocket,
    state: &AppState,
    session: &Session,
    inbox: &mut mpsc::Receiver<SignalMessage>,
    initial: Vec<SignalMessage>,
) {
    for message in initial {
        if !send(socket, message).await {
            return;
        }
    }
    loop {
        let outgoing = tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str(&text) {
                        Ok(message) => relay(state, session, message).await,
                        Err(_) => None,
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                _ => None,
            },
            outgoing = inbox.recv() => outgoing,
        };
        if let Some(message) = outgoing
            && !send(socket, message).await
        {
            return;
        }
    }
}

async fn relay(
    state: &AppState,
    session: &Session,
    message: SignalMessage,
) -> Option<SignalMessage> {
    let mut rooms = state.rooms.lock().await;
    let room = rooms.get_mut(&session.room_id)?;
    if !room
        .peer(session)
        .is_some_and(|peer| peer.messages.same_channel(&session.messages))
    {
        return None;
    }
    if let Ping { ts_ms } = message {
        return Some(Pong { ts_ms });
    }

    if let Some(own_slot) = &session.slot_id {
        match &message {
            Answer { slot_id, .. } | IceCandidate { slot_id, .. } | MediaState { slot_id, .. }
                if slot_id == own_slot =>
            {
                if let Some(studio) = &room.studio {
                    studio.send(message);
                }
            }
            _ => {}
        }
    } else {
        match &message {
            Offer { slot_id, .. }
            | IceCandidate { slot_id, .. }
            | Tally { slot_id, .. }
            | DirectorCue { slot_id, .. } => {
                if let Some(guest) = room.slots.get(slot_id).and_then(|slot| slot.guest.as_ref()) {
                    guest.peer.send(message);
                }
            }
            KickGuest { slot_id, .. } => room.close_guest(slot_id, Disconnect::KICKED),
            _ => {}
        }
    }
    None
}

impl Room {
    fn peer(&self, session: &Session) -> Option<&Peer> {
        if let Some(slot_id) = &session.slot_id {
            self.slots
                .get(slot_id)?
                .guest
                .as_ref()
                .map(|guest| &guest.peer)
        } else {
            self.studio.as_ref()
        }
    }
}

async fn detach(state: &AppState, session: &Session) {
    let mut rooms = state.rooms.lock().await;
    let Some(room) = rooms.get_mut(&session.room_id) else {
        return;
    };
    if !room
        .peer(session)
        .is_some_and(|peer| peer.messages.same_channel(&session.messages))
    {
        return;
    }
    if let Some(slot_id) = &session.slot_id {
        if let Some(slot) = room.slots.get_mut(slot_id) {
            slot.guest = None;
        }
        room.guest_left(slot_id, "disconnected");
    } else {
        room.studio = None;
        room.last_disconnect = Instant::now();
        for slot in room.slots.values() {
            if let Some(guest) = &slot.guest {
                guest.peer.send(StudioPresence { online: false });
            }
        }
    }
}

async fn send(socket: &mut WebSocket, message: SignalMessage) -> bool {
    let text = serde_json::to_string(&message).expect("signaling messages are JSON serializable");
    matches!(
        time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(text.into()))).await,
        Ok(Ok(()))
    )
}

async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = time::timeout(
        WRITE_TIMEOUT,
        socket.send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        }))),
    )
    .await;
}
