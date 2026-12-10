//! Signaling and guest lifecycle for one Studio room.
#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::future::join_all;
use openmix_core::{
    CallConnectionState as State, CallRuntimeStatus, CallSourceConfig, InputId, TallyState,
};
use parking_lot::Mutex;
use serde_json::json;
use tokio::{
    sync::{mpsc, watch},
    time::{self, Instant, MissedTickBehavior},
};
use tokio_util::sync::CancellationToken;
use webrtc::{
    ice_transport::ice_candidate::RTCIceCandidateInit,
    peer_connection::peer_connection_state::RTCPeerConnectionState,
};

use super::{
    Action, MediaContext, Reporter, Requested,
    peer::{self, EventKind, Peer},
    signaling::{self, Incoming, Rest, RoomCredentials, Session, SignalError, SlotInfo},
};

const KEEPALIVE: Duration = Duration::from_secs(15);
const TELEMETRY: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(15);
type Requests = BTreeMap<InputId, Requested>;

pub(super) struct RoomHandle {
    pub(super) desired: watch::Sender<Requests>,
    pub(super) actions: mpsc::Sender<(InputId, Action)>,
    pub(super) actual_id: Arc<Mutex<Option<String>>>,
    pub(super) stop: CancellationToken,
}

pub(super) fn start(
    rest: Rest,
    explicit_id: String,
    initial: Requests,
    media: &MediaContext,
) -> RoomHandle {
    let (desired, request_rx) = watch::channel(initial);
    let (actions, action_rx) = mpsc::channel(128);
    let (events, event_rx) = mpsc::channel(256);
    let handle = RoomHandle {
        desired,
        actions,
        actual_id: Arc::default(),
        stop: CancellationToken::new(),
    };
    let room = Room {
        rest,
        explicit_id,
        media: media.clone(),
        stop: handle.stop.clone(),
        actual_id: handle.actual_id.clone(),
        credentials: None,
        request_rx,
        action_rx,
        events,
        event_rx,
        generation: 0,
        slots: BTreeMap::new(),
        delete_pending: HashSet::new(),
        retry_at: Instant::now(),
    };
    media.tasks.spawn(room.run());
    handle
}

struct Room {
    rest: Rest,
    explicit_id: String,
    credentials: Option<RoomCredentials>,
    media: MediaContext,
    stop: CancellationToken,
    actual_id: Arc<Mutex<Option<String>>>,
    request_rx: watch::Receiver<Requests>,
    action_rx: mpsc::Receiver<(InputId, Action)>,
    events: mpsc::Sender<peer::Event>,
    event_rx: mpsc::Receiver<peer::Event>,
    slots: BTreeMap<InputId, Slot>,
    delete_pending: HashSet<String>,
    generation: u64,
    retry_at: Instant,
}

struct Slot {
    config: CallSourceConfig,
    tally: TallyState,
    last_tally: Option<TallyState>,
    status: CallRuntimeStatus,
    report: Reporter,
    peer: Option<Peer>,
    reconnect: Option<(Instant, u32)>,
}

impl Slot {
    fn new(request: Requested) -> Self {
        Self {
            config: request.config,
            tally: request.tally,
            last_tally: None,
            report: Reporter::new(request.source),
            status: CallRuntimeStatus {
                state: State::ConnectingSignaling,
                ..CallRuntimeStatus::default()
            },
            peer: None,
            reconnect: None,
        }
    }

    fn publish(&mut self, id: InputId, media: &MediaContext) {
        self.report.publish(id, &self.status, media.core.as_deref());
    }

    fn attach(&mut self, room_id: &str, info: SlotInfo) {
        self.status.room_id = Some(room_id.to_owned());
        self.status.slot_id = Some(info.slot_id);
        self.status.join_url = Some(info.join_url);
        self.status.state = State::WaitingForGuest;
        self.last_tally = None;
    }

    async fn close_peer(&mut self) {
        if let Some(peer) = self.peer.take() {
            self.report.source.video.rcu(|video| {
                video
                    .as_ref()
                    .filter(|video| !Arc::ptr_eq(video, &peer.frames))
                    .cloned()
            });
            peer.close().await;
        }
        self.status.rtt_ms = None;
        self.status.jitter_ms = None;
        self.status.packet_loss_pct = None;
        self.status.rx_bitrate_kbps = None;
        self.status.tx_bitrate_kbps = None;
    }

    async fn guest_left(&mut self) {
        self.close_peer().await;
        self.status.guest_display_name = None;
        self.status.guest_audio_muted = false;
        self.status.guest_video_muted = false;
        self.status.state = State::WaitingForGuest;
        self.reconnect = None;
    }

    async fn tally(&mut self, session: &mut Session, force: bool) -> Result<(), SignalError> {
        if let Some(slot_id) = &self.status.slot_id
            && (force || self.last_tally != Some(self.tally))
        {
            let state = match self.tally {
                TallyState::Off => "off",
                TallyState::Preview => "preview",
                TallyState::Program => "program",
            };
            signaling::send(
                &mut session.socket,
                json!({"type": "tally", "slot_id": slot_id, "state": state}),
            )
            .await?;
            self.last_tally = Some(self.tally);
        }
        Ok(())
    }

    async fn retry_peer(&mut self) {
        self.close_peer().await;
        let previous = match self.status.state {
            State::Reconnecting { attempt } => attempt,
            _ => 0,
        };
        let attempt = previous.saturating_add(1);
        self.status.state = State::Reconnecting { attempt };
        self.reconnect = Some((Instant::now() + backoff(attempt), attempt));
    }
}

impl Room {
    async fn run(mut self) {
        let stop = self.stop.clone();
        tokio::select! {
            biased;
            () = stop.cancelled() => {}
            () = self.reconnect() => {}
        }
        let slots = self
            .slots
            .values()
            .filter_map(|slot| slot.status.slot_id.clone())
            .chain(self.delete_pending.iter().cloned())
            .collect::<Vec<_>>();
        let close = join_all(self.slots.values_mut().map(Slot::close_peer));
        let cleanup = async {
            if let Some(room) = &self.credentials {
                let _ = time::timeout(
                    Duration::from_secs(1),
                    join_all(
                        slots
                            .iter()
                            .map(|slot| self.rest.delete_slot(&room.room_id, slot)),
                    ),
                )
                .await;
                self.rest.delete_room(&room.room_id).await;
            }
        };
        tokio::join!(close, cleanup);
    }

    async fn reconnect(&mut self) {
        let mut attempts = 0_u32;
        loop {
            self.update_requests().await;
            let result = self.connect().await;
            let error = match result {
                Ok(mut session) => {
                    let connected = Instant::now();
                    let result = self.exchange(&mut session).await;
                    if connected.elapsed() >= KEEPALIVE {
                        attempts = 0;
                    }
                    let _ =
                        time::timeout(Duration::from_millis(200), session.socket.close(None)).await;
                    result.err().unwrap_or(SignalError::Unavailable)
                }
                Err(error) => error,
            };
            attempts = attempts.saturating_add(1);
            let missing = matches!(error, SignalError::MissingRoom);
            if missing {
                self.credentials = None;
                *self.actual_id.lock() = None;
                self.delete_pending.clear();
            }
            for (id, slot) in &mut self.slots {
                slot.guest_left().await;
                slot.last_tally = None;
                if missing {
                    slot.status = CallRuntimeStatus::default();
                }
                slot.status.state =
                    if matches!(error, SignalError::Unavailable | SignalError::MissingRoom) {
                        State::Reconnecting { attempt: attempts }
                    } else {
                        State::Error(error.message().into())
                    };
                slot.publish(*id, &self.media);
            }
            let delay = time::sleep(backoff(attempts));
            tokio::pin!(delay);
            loop {
                tokio::select! {
                    () = &mut delay => break,
                    changed = self.request_rx.changed() => {
                        if changed.is_err() { return; }
                        self.update_requests().await;
                    }
                    action = self.action_rx.recv() => match action {
                        Some((id, Action::Rotate)) => self.rotate(id).await,
                        Some(_) => {}
                        None => return,
                    },
                }
            }
        }
    }

    async fn connect(&mut self) -> Result<Session, SignalError> {
        if self.credentials.is_none() {
            if !self.explicit_id.is_empty() {
                match self.rest.room_exists(&self.explicit_id).await {
                    Ok(()) => return Err(SignalError::RoomTokenUnavailable),
                    Err(SignalError::MissingRoom) => {}
                    Err(error) => return Err(error),
                }
            }
            let room = self.rest.create_room().await?;
            *self.actual_id.lock() = Some(room.room_id.clone());
            self.credentials = Some(room);
        }
        let room = self.credentials.as_ref().unwrap();
        match self.rest.connect(room).await {
            Err(SignalError::Unauthorized) => {
                self.rest.room_exists(&room.room_id).await?;
                Err(SignalError::Unauthorized)
            }
            result => result,
        }
    }

    async fn update_requests(&mut self) {
        let mut desired = self.request_rx.borrow_and_update().clone();
        let removed: Vec<_> = self
            .slots
            .iter()
            .filter_map(|(id, slot)| {
                let keep = desired.get(id).is_some_and(|requested| {
                    Arc::ptr_eq(&requested.source, &slot.report.source)
                        && (requested.config.slot_id.is_empty()
                            || requested.config.slot_id == slot.config.slot_id
                            || slot.status.slot_id.as_ref() == Some(&requested.config.slot_id))
                });
                (!keep).then_some(*id)
            })
            .collect();
        for id in removed {
            let mut slot = self.slots.remove(&id).unwrap();
            if let Some(slot_id) = slot.status.slot_id.clone() {
                self.delete_pending.insert(slot_id);
            }
            slot.close_peer().await;
        }
        for (id, slot) in &mut self.slots {
            let requested = desired.remove(id).unwrap();
            if slot.config.relay_only != requested.config.relay_only && slot.peer.is_some() {
                slot.retry_peer().await;
            }
            slot.config = requested.config;
            slot.tally = requested.tally;
            if let Some(peer) = &slot.peer {
                peer.update(&slot.config);
            }
        }
        for (id, requested) in desired {
            self.slots.insert(id, Slot::new(requested));
        }
        for (&id, slot) in &mut self.slots {
            slot.publish(id, &self.media);
        }
    }

    async fn flush_slots(&mut self, session: &mut Session) -> Result<(), SignalError> {
        let Some(room) = &self.credentials else {
            return Ok(());
        };
        let room = &room.room_id;
        let mut claimed: HashSet<String> = self
            .slots
            .values()
            .filter_map(|slot| slot.status.slot_id.clone())
            .collect();
        let mut offer_to = Vec::new();
        for slot_id in self.delete_pending.drain().collect::<Vec<_>>() {
            session.slots.retain(|slot| slot.slot_id != slot_id);
            if let Err(error) = self.rest.delete_slot(room, &slot_id).await
                && !matches!(error, SignalError::MissingRoom)
            {
                self.delete_pending.insert(slot_id);
            }
        }
        for (&id, slot) in &mut self.slots {
            if slot.status.slot_id.is_some() {
                slot.tally(session, false).await?;
                continue;
            }
            let explicit = &slot.config.slot_id;
            let available = !explicit.is_empty()
                && !claimed.contains(explicit)
                && !self.delete_pending.contains(explicit);
            let find = |slots: &[SlotInfo]| slots.iter().position(|info| info.slot_id == *explicit);
            let mut existing = available.then(|| find(&session.slots)).flatten();
            if available && existing.is_none() {
                session.slots = self.rest.slots(room).await?;
                existing = find(&session.slots);
            }
            let info = if let Some(index) = existing {
                Ok(session.slots.swap_remove(index))
            } else {
                self.rest.create_slot(room, &slot.config.label).await
            };
            match info {
                Ok(info) => {
                    claimed.insert(info.slot_id.clone());
                    if info.connected {
                        slot.status
                            .guest_display_name
                            .clone_from(&info.guest_display_name);
                        offer_to.push(id);
                    }
                    slot.attach(room, info);
                    slot.publish(id, &self.media);
                    slot.tally(session, false).await?;
                }
                Err(error @ SignalError::MissingRoom) => return Err(error),
                Err(error) => {
                    slot.status.state = State::Error(error.message().into());
                    slot.publish(id, &self.media);
                }
            }
        }
        for id in offer_to {
            self.offer(id, session, None).await?;
        }
        self.retry_at = Instant::now() + RETRY_MAX;
        Ok(())
    }

    async fn exchange(&mut self, session: &mut Session) -> Result<(), SignalError> {
        // Reconcile retained slots against the server's inventory after reconnecting.
        let mut existing: HashMap<_, _> = session
            .slots
            .iter()
            .map(|info| (&info.slot_id, &info.join_url))
            .collect();
        for slot in self.slots.values_mut() {
            if let Some(id) = &slot.status.slot_id {
                if let Some(url) = existing.remove(id) {
                    slot.status.join_url = Some(url.clone());
                    slot.status.state = State::WaitingForGuest;
                } else {
                    slot.status = CallRuntimeStatus::default();
                }
            }
        }
        drop(existing);
        self.flush_slots(session).await?;
        let mut keepalive = time::interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
        let mut periodic = time::interval(TELEMETRY);
        periodic.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut pending_ping = None;
        loop {
            tokio::select! {
                changed = self.request_rx.changed() => {
                    if changed.is_err() { return Ok(()); }
                    self.update_requests().await;
                    self.flush_slots(session).await?;
                }
                action = self.action_rx.recv() => {
                    let Some((id, action)) = action else { return Ok(()) };
                    self.action(id, action, session).await?;
                }
                incoming = signaling::receive(&mut session.socket) => match incoming? {
                    Incoming::Pong { ts_ms } if pending_ping == Some(ts_ms) => pending_ping = None,
                    message => self.incoming(message, session).await?,
                },
                event = self.event_rx.recv() => {
                    if let Some(event) = event {
                        self.peer_event(event, session).await?;
                    }
                }
                _ = keepalive.tick() => {
                    if pending_ping.is_some() { return Err(SignalError::Unavailable); }
                    let ts_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)
                        .unwrap_or_default().as_millis()).unwrap_or(u64::MAX);
                    signaling::send(&mut session.socket, json!({"type": "ping", "ts_ms": ts_ms})).await?;
                    pending_ping = Some(ts_ms);
                }
                _ = periodic.tick() => self.periodic(session).await?,
            }
        }
    }

    async fn periodic(&mut self, session: &mut Session) -> Result<(), SignalError> {
        if Instant::now() >= self.retry_at {
            self.flush_slots(session).await?;
        }
        let mut reoffer = Vec::new();
        for (&id, slot) in &mut self.slots {
            if let Some(peer) = &mut slot.peer {
                if slot.status.state == State::Connected {
                    peer.stats(&mut slot.status).await;
                } else if peer.created.elapsed() >= peer::NEGOTIATION_TIMEOUT {
                    slot.retry_peer().await;
                }
            }
            if let Some((when, attempt)) = slot.reconnect
                && Instant::now() >= when
            {
                reoffer.push((id, attempt));
            }
            slot.publish(id, &self.media);
        }
        for (id, attempt) in reoffer {
            self.offer(id, session, Some(attempt)).await?;
        }
        Ok(())
    }

    async fn action(
        &mut self,
        id: InputId,
        action: Action,
        session: &mut Session,
    ) -> Result<(), SignalError> {
        let Some(slot) = self.slots.get_mut(&id) else {
            return Ok(());
        };
        let Some(slot_id) = slot.status.slot_id.clone() else {
            return Ok(());
        };
        match action {
            Action::Rotate => {
                self.rotate(id).await;
            }
            Action::Kick => {
                signaling::send(
                    &mut session.socket,
                    json!({
                        "type": "kick_guest", "slot_id": slot_id, "reason": "Removed by director",
                    }),
                )
                .await?;
                slot.guest_left().await;
                slot.publish(id, &self.media);
            }
            Action::Cue(text) => {
                signaling::send(
                    &mut session.socket,
                    json!({"type": "director_cue", "slot_id": slot_id, "text": text}),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn rotate(&mut self, id: InputId) {
        let (Some(room), Some(slot)) = (&self.credentials, self.slots.get_mut(&id)) else {
            return;
        };
        let Some(slot_id) = &slot.status.slot_id else {
            return;
        };
        match self.rest.rotate(&room.room_id, slot_id).await {
            Ok(info) => {
                slot.guest_left().await;
                slot.attach(&room.room_id, info);
            }
            Err(error) => slot.status.state = State::Error(error.message().into()),
        }
        slot.publish(id, &self.media);
    }

    async fn incoming(
        &mut self,
        message: Incoming,
        session: &mut Session,
    ) -> Result<(), SignalError> {
        let (Incoming::GuestJoined { slot_id, .. }
        | Incoming::GuestLeft { slot_id }
        | Incoming::Answer { slot_id, .. }
        | Incoming::IceCandidate { slot_id, .. }
        | Incoming::MediaState { slot_id, .. }) = &message
        else {
            return Ok(());
        };
        let Some((&id, slot)) = self
            .slots
            .iter_mut()
            .find(|(_, slot)| slot.status.slot_id.as_ref() == Some(slot_id))
        else {
            return Ok(());
        };
        match message {
            Incoming::GuestJoined { display_name, .. } => {
                if slot.peer.is_some()
                    && slot.status.guest_display_name.as_ref() == Some(&display_name)
                {
                    return Ok(());
                }
                slot.guest_left().await;
                slot.status.guest_display_name = Some(display_name);
                slot.tally(session, true).await?;
                return self.offer(id, session, None).await;
            }
            Incoming::GuestLeft { .. } => slot.guest_left().await,
            Incoming::Answer { sdp, .. } => {
                if let Some(peer) = &mut slot.peer
                    && peer.answer(sdp).await.is_err()
                {
                    slot.retry_peer().await;
                }
            }
            Incoming::IceCandidate {
                candidate,
                sdp_mid,
                sdp_mline_index,
                ..
            } => {
                if let Some(peer) = &mut slot.peer {
                    peer.candidate(RTCIceCandidateInit {
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                        username_fragment: None,
                    })
                    .await;
                }
            }
            Incoming::MediaState {
                audio_muted,
                video_muted,
                ..
            } => {
                slot.status.guest_audio_muted = audio_muted;
                slot.status.guest_video_muted = video_muted;
                if let Some(peer) = &slot.peer {
                    peer.frames.muted.store(video_muted, Ordering::Relaxed);
                    if video_muted {
                        peer.frames.frame.store(None);
                    }
                }
            }
            _ => {}
        }
        slot.publish(id, &self.media);
        Ok(())
    }

    async fn offer(
        &mut self,
        id: InputId,
        session: &mut Session,
        attempt: Option<u32>,
    ) -> Result<(), SignalError> {
        let slot = self.slots.get_mut(&id).unwrap();
        let Some(slot_id) = slot.status.slot_id.clone() else {
            return Ok(());
        };
        slot.close_peer().await;
        slot.reconnect = None;
        slot.status.state = attempt.map_or(State::Negotiating, |attempt| State::Reconnecting {
            attempt,
        });
        slot.publish(id, &self.media);
        self.generation = self.generation.wrapping_add(1);
        if let Ok((peer, sdp)) = Peer::open(
            id,
            self.generation,
            &slot.config,
            session.ice_servers.clone(),
            self.events.clone(),
            &self.media,
        )
        .await
        {
            peer.frames
                .muted
                .store(slot.status.guest_video_muted, Ordering::Relaxed);
            slot.report.source.video.store(Some(peer.frames.clone()));
            slot.peer = Some(peer);
            signaling::send(
                &mut session.socket,
                json!({"type": "offer", "slot_id": slot_id, "sdp": sdp}),
            )
            .await?;
        } else {
            slot.retry_peer().await;
            slot.publish(id, &self.media);
        }
        Ok(())
    }

    async fn peer_event(
        &mut self,
        event: peer::Event,
        session: &mut Session,
    ) -> Result<(), SignalError> {
        let Some(slot) = self.slots.get_mut(&event.id) else {
            return Ok(());
        };
        if slot
            .peer
            .as_ref()
            .is_none_or(|peer| peer.generation != event.generation)
        {
            return Ok(());
        }
        match event.kind {
            EventKind::Candidate(candidate) => {
                let slot_id = slot.status.slot_id.as_deref().unwrap();
                signaling::send(
                    &mut session.socket,
                    signaling::candidate_message(slot_id, &candidate),
                )
                .await?;
            }
            EventKind::State(RTCPeerConnectionState::Connected) => {
                slot.status.state = State::Connected;
                slot.publish(event.id, &self.media);
            }
            EventKind::State(
                RTCPeerConnectionState::Failed
                | RTCPeerConnectionState::Closed
                | RTCPeerConnectionState::Disconnected,
            ) => {
                slot.retry_peer().await;
                slot.publish(event.id, &self.media);
            }
            EventKind::State(_) => {}
        }
        Ok(())
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1 << attempt.saturating_sub(1).min(4)).min(RETRY_MAX)
}
