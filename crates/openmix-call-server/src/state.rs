use std::{collections::BTreeMap, sync::Arc};

use subtle::ConstantTimeEq as _;
use tokio::{
    sync::{Mutex, mpsc, watch},
    time::Instant,
};

use crate::{Config, SignalMessage, SlotSummary, config::digest};

pub(crate) type Rooms = BTreeMap<String, Room>;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) config: Arc<Config>,
    pub(crate) rooms: Arc<Mutex<Rooms>>,
}

impl AppState {
    pub(crate) fn new(config: Config) -> Self {
        Self {
            config: Arc::new(config),
            rooms: Arc::default(),
        }
    }

    pub(crate) async fn expire_idle_rooms(&self) {
        self.rooms.lock().await.retain(|_, room| {
            room.studio.is_some()
                || room.slots.values().any(|slot| slot.guest.is_some())
                || room.last_disconnect.elapsed() < self.config.room_idle_ttl
        });
    }
}

pub(crate) struct Room {
    pub(crate) host_digest: [u8; 32],
    pub(crate) label: String,
    pub(crate) max_slots: usize,
    pub(crate) last_disconnect: Instant,
    pub(crate) studio: Option<Peer>,
    pub(crate) slots: BTreeMap<String, Slot>,
}

impl Room {
    pub(crate) fn slot_summaries(&self, config: &Config) -> Vec<SlotSummary> {
        self.slots
            .iter()
            .map(|(id, slot)| SlotSummary {
                slot_id: id.clone(),
                label: slot.label.clone(),
                connected: slot.guest.is_some(),
                guest_display_name: slot.guest.as_ref().map(|guest| guest.display_name.clone()),
                join_url: config.join_url(&slot.token),
            })
            .collect()
    }

    pub(crate) fn close_guest(&mut self, slot_id: &str, close: Disconnect) {
        let Some(guest) = self
            .slots
            .get_mut(slot_id)
            .and_then(|slot| slot.guest.take())
        else {
            return;
        };
        guest.peer.close(close);
        self.guest_left(slot_id, close.event);
    }

    pub(crate) fn guest_left(&mut self, slot_id: &str, reason: &str) {
        self.last_disconnect = Instant::now();
        if let Some(studio) = &self.studio {
            studio.send(SignalMessage::GuestLeft {
                slot_id: slot_id.to_owned(),
                reason: reason.to_owned(),
            });
        }
    }
}

pub(crate) struct Slot {
    pub(crate) label: String,
    pub(crate) token: String,
    pub(crate) token_digest: [u8; 32],
    pub(crate) guest: Option<Guest>,
}

pub(crate) struct Guest {
    pub(crate) display_name: String,
    pub(crate) peer: Peer,
}

pub(crate) fn find_slot(rooms: &Rooms, token: &str) -> Option<(String, String)> {
    let digest = digest(token);
    let mut found = None;
    for (room_id, room) in rooms {
        for (slot_id, slot) in &room.slots {
            if bool::from(slot.token_digest.ct_eq(&digest)) {
                found = Some((room_id, slot_id));
            }
        }
    }
    found.map(|(room, slot)| (room.clone(), slot.clone()))
}

#[derive(Clone, Copy)]
pub(crate) struct Disconnect {
    pub(crate) code: u16,
    pub(crate) reason: &'static str,
    pub(crate) event: &'static str,
}

impl Disconnect {
    pub(crate) const ROTATED: Self = Self {
        code: 4003,
        reason: "Token rotated",
        event: "token_rotated",
    };
    pub(crate) const KICKED: Self = Self {
        code: 4002,
        reason: "Kicked",
        event: "kicked",
    };
    pub(crate) const SLOT_DELETED: Self = Self {
        code: 4002,
        reason: "Slot deleted",
        event: "slot_deleted",
    };
    pub(crate) const ROOM_DELETED: Self = Self {
        code: 4002,
        reason: "Room deleted",
        event: "room_deleted",
    };
    pub(crate) const REPLACED: Self = Self {
        code: 4002,
        reason: "Connection replaced",
        event: "replaced",
    };
    const BUSY: Self = Self {
        code: 1013,
        reason: "Signaling queue full",
        event: "disconnected",
    };
}

pub(crate) struct Peer {
    pub(crate) messages: mpsc::Sender<SignalMessage>,
    pub(crate) disconnect: watch::Sender<Option<Disconnect>>,
}

impl Peer {
    pub(crate) fn send(&self, message: SignalMessage) {
        if self.messages.try_send(message).is_err() {
            self.close(Disconnect::BUSY);
        }
    }

    pub(crate) fn close(&self, close: Disconnect) {
        self.disconnect.send_replace(Some(close));
    }
}
