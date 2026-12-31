pub use openmix_core::{
    AudioBusId, DynamicSlot, InputId, InputTarget, MidiOscSettings, MixId, OverlayChannel,
    PersistedActivatorKind, PersistedActivatorRule, PersistedActivatorTarget,
    PersistedInputTriggerKind, PersistedKeyModifiers, PersistedMidiMessageKind,
    PersistedShortcutAction, PersistedShortcutRule, PersistedTriggerSource, SlotNumber,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MidiDeviceInventory {
    pub available: bool,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackendApplyStatus {
    pub desired_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub osc_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiInboundSummary {
    #[serde(default)]
    pub seq: u64,
    pub device: String,
    pub channel: u8,
    pub kind: MidiMessageKind,
    pub number: u8,
    pub value: u8,
}

impl From<MidiInboundEvent> for MidiInboundSummary {
    fn from(event: MidiInboundEvent) -> Self {
        Self {
            seq: event.seq,
            device: event.device,
            channel: event.channel,
            kind: event.kind,
            number: event.number,
            value: event.value,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OscInboundSummary {
    #[serde(default)]
    pub seq: u64,
    pub source: String,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f32>,
}

impl From<OscInboundEvent> for OscInboundSummary {
    fn from(event: OscInboundEvent) -> Self {
        Self {
            seq: event.seq,
            source: event.source.to_string(),
            address: event.address,
            value: event.value,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroRunOutcome {
    pub macro_id: Uuid,
    pub success: bool,
    pub cancelled: bool,
    pub steps_executed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MacroRuntimeStatus {
    pub running_macro_ids: Vec<Uuid>,
    pub active_run_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_completed: Option<MacroRunOutcome>,
    pub total_runs: u64,
}

pub trait MidiBackend: Send + Sync + std::fmt::Debug {
    fn send_message(&self, device: Option<&str>, bytes: [u8; 3]) -> Result<(), String>;
    fn take_inbound_rx(&self) -> Option<tokio::sync::mpsc::Receiver<MidiInboundEvent>>;
    fn reconfigure(&self, _settings: &MidiOscSettings) -> Result<(), String> {
        Ok(())
    }
    fn list_devices(&self) -> MidiDeviceInventory {
        MidiDeviceInventory::default()
    }
    fn rescan(&self) -> MidiDeviceInventory {
        self.list_devices()
    }
    fn last_inbound(&self) -> Option<MidiInboundEvent> {
        None
    }
    fn generation(&self) -> u64 {
        0
    }
    fn invalidate_generation(&self) {}
    fn shutdown(&self) {}
}

pub trait OscBackend: Send + Sync + std::fmt::Debug {
    fn send_osc(&self, addr: std::net::SocketAddr, path: &str, arg: f32) -> Result<(), String>;
    fn take_inbound_rx(&self) -> Option<tokio::sync::mpsc::Receiver<OscInboundEvent>>;
    fn reconfigure(&self, _settings: &MidiOscSettings) -> Result<(), String> {
        Ok(())
    }
    fn reconfigure_async<'a>(
        &'a self,
        settings: &'a MidiOscSettings,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        let res = self.reconfigure(settings);
        Box::pin(async move { res })
    }
    fn bound_addr(&self) -> Option<std::net::SocketAddr> {
        None
    }
    fn last_inbound(&self) -> Option<OscInboundEvent> {
        None
    }
    fn generation(&self) -> u64 {
        0
    }
    fn invalidate_generation(&self) {}
    fn shutdown(&self) {}
    fn shutdown_async<'a>(
        &'a self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        self.shutdown();
        Box::pin(async {})
    }
}

// --- Lossless conversions with openmix-core::automation ---

impl From<KeyModifiers> for PersistedKeyModifiers {
    fn from(value: KeyModifiers) -> Self {
        Self {
            ctrl: value.ctrl,
            alt: value.alt,
            shift: value.shift,
            meta: value.meta,
        }
    }
}

impl From<PersistedKeyModifiers> for KeyModifiers {
    fn from(value: PersistedKeyModifiers) -> Self {
        Self {
            ctrl: value.ctrl,
            alt: value.alt,
            shift: value.shift,
            meta: value.meta,
        }
    }
}

impl From<MidiMessageKind> for PersistedMidiMessageKind {
    fn from(value: MidiMessageKind) -> Self {
        match value {
            MidiMessageKind::NoteOn => Self::NoteOn,
            MidiMessageKind::NoteOff => Self::NoteOff,
            MidiMessageKind::ControlChange => Self::ControlChange,
            MidiMessageKind::PitchBend => Self::PitchBend,
        }
    }
}

impl From<PersistedMidiMessageKind> for MidiMessageKind {
    fn from(value: PersistedMidiMessageKind) -> Self {
        match value {
            PersistedMidiMessageKind::NoteOn => Self::NoteOn,
            PersistedMidiMessageKind::NoteOff => Self::NoteOff,
            PersistedMidiMessageKind::ControlChange => Self::ControlChange,
            PersistedMidiMessageKind::PitchBend => Self::PitchBend,
        }
    }
}

impl From<InputTriggerKind> for PersistedInputTriggerKind {
    fn from(value: InputTriggerKind) -> Self {
        match value {
            InputTriggerKind::OnTransitionIn => Self::OnTransitionIn,
            InputTriggerKind::OnTransitionOut => Self::OnTransitionOut,
            InputTriggerKind::OnOverlayIn => Self::OnOverlayIn,
            InputTriggerKind::OnOverlayOut => Self::OnOverlayOut,
            InputTriggerKind::OnCompletion => Self::OnCompletion,
            InputTriggerKind::OnAudioThresholdDb { threshold_centi_db } => {
                Self::OnAudioThresholdDb { threshold_centi_db }
            }
            InputTriggerKind::OnSourceConnected => Self::OnSourceConnected,
            InputTriggerKind::OnSourceDisconnected => Self::OnSourceDisconnected,
        }
    }
}

impl From<PersistedInputTriggerKind> for InputTriggerKind {
    fn from(value: PersistedInputTriggerKind) -> Self {
        match value {
            PersistedInputTriggerKind::OnTransitionIn => Self::OnTransitionIn,
            PersistedInputTriggerKind::OnTransitionOut => Self::OnTransitionOut,
            PersistedInputTriggerKind::OnOverlayIn => Self::OnOverlayIn,
            PersistedInputTriggerKind::OnOverlayOut => Self::OnOverlayOut,
            PersistedInputTriggerKind::OnCompletion => Self::OnCompletion,
            PersistedInputTriggerKind::OnAudioThresholdDb { threshold_centi_db } => {
                Self::OnAudioThresholdDb { threshold_centi_db }
            }
            PersistedInputTriggerKind::OnSourceConnected => Self::OnSourceConnected,
            PersistedInputTriggerKind::OnSourceDisconnected => Self::OnSourceDisconnected,
        }
    }
}

impl From<TriggerSource> for PersistedTriggerSource {
    fn from(value: TriggerSource) -> Self {
        match value {
            TriggerSource::Keyboard {
                key,
                modifiers,
                global,
            } => Self::Keyboard {
                key,
                modifiers: modifiers.into(),
                global,
            },
            TriggerSource::Http { endpoint_tag } => Self::Http { endpoint_tag },
            TriggerSource::Tcp { command_tag } => Self::Tcp { command_tag },
            TriggerSource::WebSocket { client_tag } => Self::WebSocket { client_tag },
            TriggerSource::Midi {
                device,
                channel,
                kind,
                number,
                value_match,
            } => Self::Midi {
                device,
                channel,
                kind: kind.into(),
                number,
                value_match,
            },
            TriggerSource::Osc { address } => Self::Osc { address },
            TriggerSource::InputEvent { input, kind } => Self::InputEvent {
                input,
                kind: kind.into(),
            },
        }
    }
}

impl From<PersistedTriggerSource> for TriggerSource {
    fn from(value: PersistedTriggerSource) -> Self {
        match value {
            PersistedTriggerSource::Keyboard {
                key,
                modifiers,
                global,
            } => Self::Keyboard {
                key,
                modifiers: modifiers.into(),
                global,
            },
            PersistedTriggerSource::Http { endpoint_tag } => Self::Http { endpoint_tag },
            PersistedTriggerSource::Tcp { command_tag } => Self::Tcp { command_tag },
            PersistedTriggerSource::WebSocket { client_tag } => Self::WebSocket { client_tag },
            PersistedTriggerSource::Midi {
                device,
                channel,
                kind,
                number,
                value_match,
            } => Self::Midi {
                device,
                channel,
                kind: kind.into(),
                number,
                value_match,
            },
            PersistedTriggerSource::Osc { address } => Self::Osc { address },
            PersistedTriggerSource::InputEvent { input, kind } => Self::InputEvent {
                input,
                kind: kind.into(),
            },
        }
    }
}

impl From<ShortcutAction> for PersistedShortcutAction {
    fn from(value: ShortcutAction) -> Self {
        Self {
            function: value.function,
            target: value.target,
            value: value.value,
            duration_ms: value.duration_ms,
            selected_name: value.selected_name,
            selected_index: value.selected_index,
            mix: value.mix,
            channel: value.channel,
            delay_ms: value.delay_ms,
        }
    }
}

impl From<PersistedShortcutAction> for ShortcutAction {
    fn from(value: PersistedShortcutAction) -> Self {
        Self {
            function: value.function,
            target: value.target,
            value: value.value,
            duration_ms: value.duration_ms,
            selected_name: value.selected_name,
            selected_index: value.selected_index,
            mix: value.mix,
            channel: value.channel,
            delay_ms: value.delay_ms,
        }
    }
}

impl From<ShortcutRule> for PersistedShortcutRule {
    fn from(value: ShortcutRule) -> Self {
        Self {
            id: value.id,
            title: value.title,
            enabled: value.enabled,
            trigger: value.trigger.into(),
            action: value.action.into(),
        }
    }
}

impl From<PersistedShortcutRule> for ShortcutRule {
    fn from(value: PersistedShortcutRule) -> Self {
        Self {
            id: value.id,
            title: value.title,
            enabled: value.enabled,
            trigger: value.trigger.into(),
            action: value.action.into(),
        }
    }
}

impl From<ActivatorKind> for PersistedActivatorKind {
    fn from(value: ActivatorKind) -> Self {
        match value {
            ActivatorKind::InputProgram => Self::InputProgram,
            ActivatorKind::InputPreview => Self::InputPreview,
            ActivatorKind::InputPlaying => Self::InputPlaying,
            ActivatorKind::InputAudio => Self::InputAudio,
            ActivatorKind::InputAudioAuto => Self::InputAudioAuto,
            ActivatorKind::InputSolo => Self::InputSolo,
            ActivatorKind::OverlayActive(ch) => Self::OverlayActive(ch),
            ActivatorKind::FadeToBlack => Self::FadeToBlack,
            ActivatorKind::Recording => Self::Recording,
            ActivatorKind::Streaming => Self::Streaming,
            ActivatorKind::External => Self::External,
            ActivatorKind::IsoRecording => Self::IsoRecording,
            ActivatorKind::Fullscreen => Self::Fullscreen,
            ActivatorKind::MasterAudio => Self::MasterAudio,
            ActivatorKind::BusAudio(bus) => Self::BusAudio(bus),
            ActivatorKind::BusVolume(bus) => Self::BusVolume(bus),
            ActivatorKind::InputVolume => Self::InputVolume,
        }
    }
}

impl From<PersistedActivatorKind> for ActivatorKind {
    fn from(value: PersistedActivatorKind) -> Self {
        match value {
            PersistedActivatorKind::InputProgram => Self::InputProgram,
            PersistedActivatorKind::InputPreview => Self::InputPreview,
            PersistedActivatorKind::InputPlaying => Self::InputPlaying,
            PersistedActivatorKind::InputAudio => Self::InputAudio,
            PersistedActivatorKind::InputAudioAuto => Self::InputAudioAuto,
            PersistedActivatorKind::InputSolo => Self::InputSolo,
            PersistedActivatorKind::OverlayActive(ch) => Self::OverlayActive(ch),
            PersistedActivatorKind::FadeToBlack => Self::FadeToBlack,
            PersistedActivatorKind::Recording => Self::Recording,
            PersistedActivatorKind::Streaming => Self::Streaming,
            PersistedActivatorKind::External => Self::External,
            PersistedActivatorKind::IsoRecording => Self::IsoRecording,
            PersistedActivatorKind::Fullscreen => Self::Fullscreen,
            PersistedActivatorKind::MasterAudio => Self::MasterAudio,
            PersistedActivatorKind::BusAudio(bus) => Self::BusAudio(bus),
            PersistedActivatorKind::BusVolume(bus) => Self::BusVolume(bus),
            PersistedActivatorKind::InputVolume => Self::InputVolume,
        }
    }
}

impl From<ActivatorOutputTarget> for PersistedActivatorTarget {
    fn from(value: ActivatorOutputTarget) -> Self {
        match value {
            ActivatorOutputTarget::MidiOut {
                device,
                channel,
                kind,
                number,
                on_value,
                off_value,
            } => Self::MidiOut {
                device,
                channel,
                kind: kind.into(),
                number,
                on_value,
                off_value,
            },
            ActivatorOutputTarget::OscOut {
                target_addr,
                address,
            } => Self::OscOut {
                target_addr: target_addr.to_string(),
                address,
            },
        }
    }
}

impl TryFrom<PersistedActivatorTarget> for ActivatorOutputTarget {
    type Error = String;

    fn try_from(value: PersistedActivatorTarget) -> Result<Self, Self::Error> {
        match value {
            PersistedActivatorTarget::MidiOut {
                device,
                channel,
                kind,
                number,
                on_value,
                off_value,
            } => Ok(Self::MidiOut {
                device,
                channel,
                kind: kind.into(),
                number,
                on_value,
                off_value,
            }),
            PersistedActivatorTarget::OscOut {
                target_addr,
                address,
            } => {
                let parsed: std::net::SocketAddr = target_addr
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid OSC target socket address: {target_addr}"))?;
                Ok(Self::OscOut {
                    target_addr: parsed,
                    address,
                })
            }
        }
    }
}

impl From<ActivatorRule> for PersistedActivatorRule {
    fn from(value: ActivatorRule) -> Self {
        Self {
            id: value.id,
            kind: value.kind.into(),
            input: value.input,
            target: value.target.into(),
        }
    }
}

impl TryFrom<PersistedActivatorRule> for ActivatorRule {
    type Error = String;

    fn try_from(value: PersistedActivatorRule) -> Result<Self, Self::Error> {
        Ok(Self {
            id: value.id,
            kind: value.kind.into(),
            input: value.input,
            target: value.target.try_into()?,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriggerSource {
    Keyboard {
        key: String, // e.g. "Space", "F1", "KeyA", "Digit1"
        #[serde(default)]
        modifiers: KeyModifiers,
        #[serde(default)]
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
        #[serde(default)]
        device: Option<String>, // None = any connected MIDI device
        channel: u8,           // 1..=16
        kind: MidiMessageKind, // NoteOn, NoteOff, ControlChange, PitchBend
        number: u8,            // 0..=127 (note or CC number)
        #[serde(default)]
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
    pub function: String, // Any function from Section 3
    #[serde(default)]
    pub target: Option<InputTarget>, // Supports Id, Slot, Active, Preview, Title, Dynamic(1..4)
    #[serde(default)]
    pub value: String, // Supports "Dynamic1".."Dynamic4" substitution
    #[serde(default)]
    pub duration_ms: u32,
    #[serde(default)]
    pub selected_name: Option<String>,
    #[serde(default)]
    pub selected_index: Option<i32>,
    #[serde(default)]
    pub mix: MixId,
    #[serde(default)]
    pub channel: Option<u8>,
    #[serde(default)]
    pub delay_ms: u32, // 0 = immediate; >0 schedules via Tokio sleep
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShortcutRule {
    pub id: Uuid,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub trigger: TriggerSource,
    pub action: ShortcutAction,
}

fn default_true() -> bool {
    true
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
    pub seq: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OscInboundEvent {
    pub source: std::net::SocketAddr,
    pub address: String,
    pub value: Option<f32>,
    pub seq: u64,
    pub generation: u64,
}
