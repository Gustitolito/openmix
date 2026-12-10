use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl fmt::Debug for IceServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IceServer")
            .field("username", &self.username.as_ref().map(|_| "<REDACTED>"))
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<REDACTED>"),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SlotSummary {
    pub slot_id: String,
    pub label: String,
    pub connected: bool,
    pub guest_display_name: Option<String>,
    pub join_url: String,
}

impl fmt::Debug for SlotSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotSummary")
            .field("slot_id", &self.slot_id)
            .field("connected", &self.connected)
            .field("join_url", &"<REDACTED>")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Studio,
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TallyState {
    Off,
    Preview,
    Program,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SignalMessage {
    StudioAuth {
        room_id: String,
        host_token: String,
    },
    GuestAuth {
        token: String,
        display_name: String,
    },
    AuthOk {
        role: Role,
        room_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        slot_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        slot_label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        studio_online: Option<bool>,
        ice_servers: Vec<IceServer>,
        #[serde(skip_serializing_if = "Option::is_none")]
        slots: Option<Vec<SlotSummary>>,
    },
    AuthError {
        message: String,
    },
    GuestJoined {
        slot_id: String,
        display_name: String,
    },
    GuestLeft {
        slot_id: String,
        reason: String,
    },
    StudioPresence {
        online: bool,
    },
    KickGuest {
        slot_id: String,
        reason: String,
    },
    Offer {
        slot_id: String,
        sdp: String,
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
    Tally {
        slot_id: String,
        state: TallyState,
    },
    MediaState {
        slot_id: String,
        audio_muted: bool,
        video_muted: bool,
    },
    DirectorCue {
        slot_id: String,
        text: String,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
}

impl fmt::Debug for SignalMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::StudioAuth { .. } => "StudioAuth",
            Self::GuestAuth { .. } => "GuestAuth",
            Self::AuthOk { .. } => "AuthOk",
            Self::AuthError { .. } => "AuthError",
            Self::GuestJoined { .. } => "GuestJoined",
            Self::GuestLeft { .. } => "GuestLeft",
            Self::StudioPresence { .. } => "StudioPresence",
            Self::KickGuest { .. } => "KickGuest",
            Self::Offer { .. } => "Offer",
            Self::Answer { .. } => "Answer",
            Self::IceCandidate { .. } => "IceCandidate",
            Self::Tally { .. } => "Tally",
            Self::MediaState { .. } => "MediaState",
            Self::DirectorCue { .. } => "DirectorCue",
            Self::Ping { .. } => "Ping",
            Self::Pong { .. } => "Pong",
        };
        f.debug_tuple(variant).field(&"<REDACTED>").finish()
    }
}
