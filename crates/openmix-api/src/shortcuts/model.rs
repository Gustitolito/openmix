pub use super::phase1_types::{
    AudioBusId, DynamicSlot, InputId, InputTarget, MixId, OverlayChannel, SlotNumber,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriggerSource {
    Keyboard {
        key: String, // e.g. "Space", "F1", "KeyA", "Digit1"
        modifiers: KeyModifiers,
        global: bool, // false = app-focused only, true = OS-global hotkey
    },
    Http {
        endpoint_tag: String,
    },
    Tcp {
        command_tag: String,
    },
    WebSocket {
        client_tag: String,
    },
    Midi {
        device: Option<String>,  // None = any connected MIDI device
        channel: u8,             // 1..=16
        kind: MidiMessageKind,   // NoteOn, NoteOff, ControlChange, PitchBend
        number: u8,              // 0..=127 (note or CC number)
        value_match: Option<u8>, // None = any value (or continuous fader), Some(v) = exact match
    },
    Osc {
        address: String, // e.g. "/openmix/cut"
    },
    InputEvent {
        input: InputId,
        kind: InputTriggerKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each independently held modifier is a public boolean in the shortcut schema"
)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiMessageKind {
    NoteOn,
    NoteOff,
    ControlChange,
    PitchBend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputTriggerKind {
    OnTransitionIn,
    OnTransitionOut,
    OnOverlayIn,
    OnOverlayOut,
    OnCompletion,
    /// Audio level threshold in hundredths of a decibel (`-600` = `-6.0 dB`, `-1200` = `-12.0 dB`).
    OnAudioThresholdDb {
        threshold_centi_db: i32,
    },
    OnSourceConnected,
    OnSourceDisconnected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutAction {
    pub function: String,            // Any function from Section 3
    pub target: Option<InputTarget>, // Supports Id, Slot, Active, Preview, Title, Dynamic(1..4)
    pub value: String,               // Supports "Dynamic1".."Dynamic4" substitution
    pub duration_ms: u32,
    pub selected_name: Option<String>,
    pub selected_index: Option<i32>,
    pub mix: MixId,
    pub channel: Option<u8>,
    pub delay_ms: u32, // 0 = immediate; >0 schedules via Tokio sleep
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShortcutRule {
    pub id: Uuid,
    pub title: String,
    pub enabled: bool,
    pub trigger: TriggerSource,
    pub action: ShortcutAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInputEvent {
    pub key: String,
    pub modifiers: KeyModifiers,
    pub global: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivatorKind {
    InputProgram,
    InputPreview,
    InputPlaying,
    InputAudio,
    InputAudioAuto,
    InputSolo,
    OverlayActive(OverlayChannel),
    FadeToBlack,
    Recording,
    Streaming,
    External,
    IsoRecording,
    Fullscreen,
    MasterAudio,
    BusAudio(AudioBusId),
    BusVolume(AudioBusId),
    InputVolume,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivatorOutputTarget {
    MidiOut {
        device: Option<String>,
        channel: u8, // 1..=16
        kind: MidiMessageKind,
        number: u8,    // 0..=127
        on_value: u8,  // 0..=127
        off_value: u8, // 0..=127
    },
    OscOut {
        target_addr: std::net::SocketAddr,
        address: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivatorRule {
    pub id: Uuid,
    pub kind: ActivatorKind,
    pub input: Option<InputId>,
    pub target: ActivatorOutputTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiInboundEvent {
    pub device: String,
    pub channel: u8, // 1..=16
    pub kind: MidiMessageKind,
    pub number: u8, // 0..=127
    pub value: u8,  // 0..=127 (or 14-bit scaled to 0..=127)
}

#[derive(Debug, Clone, PartialEq)]
pub struct OscInboundEvent {
    pub source: std::net::SocketAddr,
    pub address: String,
    pub value: Option<f32>,
}

pub trait MidiBackend: Send + Sync + std::fmt::Debug {
    fn send_message(&self, device: Option<&str>, bytes: [u8; 3]) -> Result<(), String>;
    fn take_inbound_rx(&self) -> Option<tokio::sync::mpsc::Receiver<MidiInboundEvent>>;
}

pub trait OscBackend: Send + Sync + std::fmt::Debug {
    fn send_osc(&self, addr: std::net::SocketAddr, path: &str, arg: f32) -> Result<(), String>;
    fn take_inbound_rx(&self) -> Option<tokio::sync::mpsc::Receiver<OscInboundEvent>>;
}
