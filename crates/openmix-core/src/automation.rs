//! Persisted multi-step macros, automation triggers, activators, and MIDI/OSC
//! configuration (`v1`-additive).
//!
//! All runtime execution (macro step timers, OSC UDP sockets, OS MIDI ports)
//! lives outside `openmix-core` in `openmix-api` / `openmix-app`.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::AudioBusId;
use crate::error::CoreError;
use crate::ids::{InputId, InputTarget, MixId, OverlayChannel};
use crate::input::InputCategory;
use crate::validate::{duration_ms, int_range};

/// Maximum number of saved macros per studio preset.
pub const MAX_MACROS: usize = 128;
/// Maximum number of steps in a single macro definition.
pub const MAX_MACRO_STEPS: usize = 64;
/// Maximum wait duration for a `MacroStepKind::Wait` step in milliseconds.
pub const MAX_MACRO_WAIT_MS: u32 = 60_000;
/// Maximum nested macro call depth (`A -> B -> C -> D`).
pub const MAX_MACRO_CALL_DEPTH: usize = 4;
/// Maximum number of concurrently running macro tasks.
pub const MAX_CONCURRENT_MACRO_RUNS: usize = 16;
/// Maximum number of persisted shortcut/trigger rules.
pub const MAX_SHORTCUT_RULES: usize = 256;
/// Maximum number of persisted outbound activator rules.
pub const MAX_ACTIVATOR_RULES: usize = 256;
/// Maximum delayed execution offset for a shortcut action in milliseconds.
pub const MAX_ACTION_DELAY_MS: u32 = 60_000;
/// Maximum OSC address string length.
pub const MAX_OSC_ADDRESS_LEN: usize = 128;
/// Default loopback listen host for the OSC 1.0 UDP listener.
pub const DEFAULT_OSC_LISTEN_HOST: &str = "127.0.0.1";
/// Default UDP port for the OSC 1.0 listener.
pub const DEFAULT_OSC_LISTEN_PORT: u16 = 9000;

const MAX_NAME_CHARS: usize = 64;
const MAX_DESC_CHARS: usize = 256;
const MAX_VALUE_CHARS: usize = 1024;
const MAX_DEVICE_CHARS: usize = 128;
const MAX_KEY_CHARS: usize = 64;
const MAX_TAG_CHARS: usize = 64;

fn default_true() -> bool {
    true
}

fn default_osc_host() -> String {
    DEFAULT_OSC_LISTEN_HOST.to_owned()
}

fn default_osc_port() -> u16 {
    DEFAULT_OSC_LISTEN_PORT
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
fn is_default_mix(mix: &MixId) -> bool {
    *mix == MixId::Main
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
fn is_default_category(category: &InputCategory) -> bool {
    *category == InputCategory::None
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
fn is_true(value: &bool) -> bool {
    *value
}

fn invalid(field: &'static str, detail: impl Into<String>) -> CoreError {
    CoreError::InvalidParameter {
        field,
        detail: detail.into(),
    }
}

fn check_max_chars(field: &'static str, value: &str, max: usize) -> Result<(), CoreError> {
    if value.chars().count() > max {
        Err(invalid(field, format!("at most {max} characters")))
    } else {
        Ok(())
    }
}

fn check_nonempty_chars(field: &'static str, value: &str, max: usize) -> Result<(), CoreError> {
    if value.trim().is_empty() {
        return Err(invalid(field, "must not be empty"));
    }
    check_max_chars(field, value, max)
}

/// Returns `true` when `ip`, after canonicalizing IPv4-mapped IPv6 addresses,
/// is a loopback address (`127.0.0.0/8` or `::1`).
#[must_use]
pub fn is_canonical_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

fn is_broadcast_v4(ip: IpAddr) -> bool {
    matches!(ip.to_canonical(), IpAddr::V4(v4) if v4 == Ipv4Addr::BROADCAST)
}

/// Validates an OSC UDP listen host literal (never performs DNS resolution).
pub fn validate_osc_listen_host(host: &str, allow_remote_osc: bool) -> Result<IpAddr, CoreError> {
    let ip: IpAddr = host.trim().parse().map_err(|_| {
        invalid(
            "automation.midi_osc.osc_listen_host",
            "must be an IP literal",
        )
    })?;
    let canon = ip.to_canonical();
    if canon.is_multicast() || is_broadcast_v4(canon) {
        return Err(invalid(
            "automation.midi_osc.osc_listen_host",
            "multicast and broadcast addresses are not allowed",
        ));
    }
    if !allow_remote_osc && (canon.is_unspecified() || !canon.is_loopback()) {
        return Err(invalid(
            "automation.midi_osc.osc_listen_host",
            "non-loopback or unspecified host requires allow_remote_osc",
        ));
    }
    Ok(canon)
}

/// Validates an outbound `OscOut.target_addr` literal (`ip:port`, no DNS).
pub fn validate_osc_target_addr(
    addr: &str,
    allow_remote_osc: bool,
) -> Result<SocketAddr, CoreError> {
    let parsed: SocketAddr = addr.trim().parse().map_err(|_| {
        invalid(
            "automation.activators.target_addr",
            "must be a valid IP:port literal",
        )
    })?;
    let canon = parsed.ip().to_canonical();
    if canon.is_unspecified() || canon.is_multicast() || is_broadcast_v4(canon) {
        return Err(invalid(
            "automation.activators.target_addr",
            "unspecified, multicast, and broadcast targets are not allowed",
        ));
    }
    if parsed.port() == 0 {
        return Err(invalid(
            "automation.activators.target_addr",
            "port must be in 1..=65535",
        ));
    }
    if !allow_remote_osc && !canon.is_loopback() {
        return Err(invalid(
            "automation.activators.target_addr",
            "non-loopback OSC target requires allow_remote_osc",
        ));
    }
    Ok(SocketAddr::new(canon, parsed.port()))
}

/// Validates an OSC 1.0 address pattern syntax.
pub fn validate_osc_address(address: &str) -> Result<(), CoreError> {
    if address.is_empty() || !address.starts_with('/') {
        return Err(invalid("osc.address", "must start with '/'"));
    }
    if address.len() > MAX_OSC_ADDRESS_LEN {
        return Err(invalid(
            "osc.address",
            format!("at most {MAX_OSC_ADDRESS_LEN} bytes"),
        ));
    }
    if !address.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(invalid(
            "osc.address",
            "must contain only printable non-whitespace ASCII",
        ));
    }
    Ok(())
}

fn validate_midi_values(channel: u8, number: u8, value: u8) -> Result<(), CoreError> {
    int_range("midi.channel", channel, 1, 16)?;
    int_range("midi.number", number, 0, 127)?;
    int_range("midi.value", value, 0, 127)?;
    Ok(())
}

/// Kind of step executed inside a [`MacroDefinition`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacroStepKind {
    Function {
        function: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<InputTarget>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        value: String,
        #[serde(default, skip_serializing_if = "is_zero_u32")]
        duration_ms: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_index: Option<i32>,
        #[serde(default, skip_serializing_if = "is_default_mix")]
        mix: MixId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<u8>,
    },
    Wait {
        duration_ms: u32,
    },
}

impl MacroStepKind {
    fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::Function {
                function,
                value,
                duration_ms: dur,
                selected_name,
                ..
            } => {
                check_nonempty_chars("automation.macros.steps.function", function, MAX_NAME_CHARS)?;
                check_max_chars("automation.macros.steps.value", value, MAX_VALUE_CHARS)?;
                duration_ms("automation.macros.steps.duration_ms", *dur)?;
                if let Some(name) = selected_name {
                    check_max_chars(
                        "automation.macros.steps.selected_name",
                        name,
                        MAX_NAME_CHARS,
                    )?;
                }
                Ok(())
            }
            Self::Wait { duration_ms: dur } => int_range(
                "automation.macros.steps.wait_ms",
                *dur,
                0,
                MAX_MACRO_WAIT_MS,
            ),
        }
    }
}

/// One step in a [`MacroDefinition`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroStep {
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub continue_on_error: bool,
    pub kind: MacroStepKind,
}

impl MacroStep {
    fn validate(&self) -> Result<(), CoreError> {
        check_max_chars("automation.macros.steps.label", &self.label, MAX_NAME_CHARS)?;
        self.kind.validate()
    }
}

/// Declarative, persisted multi-step macro definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroDefinition {
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "is_default_category")]
    pub category: InputCategory,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_concurrent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<MacroStep>,
}

impl MacroDefinition {
    /// Validates all macro bounds and step payloads.
    pub fn validate(&self) -> Result<(), CoreError> {
        check_nonempty_chars("automation.macros.name", &self.name, MAX_NAME_CHARS)?;
        check_max_chars(
            "automation.macros.description",
            &self.description,
            MAX_DESC_CHARS,
        )?;
        if self.steps.len() > MAX_MACRO_STEPS {
            return Err(invalid(
                "automation.macros.steps",
                format!("at most {MAX_MACRO_STEPS} steps"),
            ));
        }
        for step in &self.steps {
            step.validate()?;
        }
        Ok(())
    }
}

/// Persisted keyboard modifier flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedKeyModifiers {
    #[serde(default, skip_serializing_if = "is_false")]
    pub ctrl: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub shift: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub meta: bool,
}

impl PersistedKeyModifiers {
    /// Returns `true` when no modifier keys are set.
    #[must_use]
    pub fn is_default(&self) -> bool {
        !self.ctrl && !self.alt && !self.shift && !self.meta
    }
}

/// Persisted MIDI channel-voice message type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PersistedMidiMessageKind {
    NoteOn,
    NoteOff,
    ControlChange,
    PitchBend,
}

/// Persisted input-event trigger kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PersistedInputTriggerKind {
    OnTransitionIn,
    OnTransitionOut,
    OnOverlayIn,
    OnOverlayOut,
    OnCompletion,
    /// Audio level threshold in hundredths of a decibel (`-600` = `-6.0 dB`).
    OnAudioThresholdDb {
        threshold_centi_db: i32,
    },
    OnSourceConnected,
    OnSourceDisconnected,
}

/// Persisted trigger source matching `openmix_api::shortcuts::TriggerSource`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PersistedTriggerSource {
    Keyboard {
        key: String,
        #[serde(default, skip_serializing_if = "PersistedKeyModifiers::is_default")]
        modifiers: PersistedKeyModifiers,
        #[serde(default, skip_serializing_if = "is_false")]
        global: bool,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        channel: u8,
        kind: PersistedMidiMessageKind,
        number: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_match: Option<u8>,
    },
    Osc {
        address: String,
    },
    InputEvent {
        input: InputId,
        kind: PersistedInputTriggerKind,
    },
}

impl PersistedTriggerSource {
    fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::Keyboard { key, .. } => {
                check_nonempty_chars("automation.shortcuts.trigger.key", key, MAX_KEY_CHARS)
            }
            Self::Http { endpoint_tag } => check_nonempty_chars(
                "automation.shortcuts.trigger.endpoint_tag",
                endpoint_tag,
                MAX_TAG_CHARS,
            ),
            Self::Tcp { command_tag } => check_nonempty_chars(
                "automation.shortcuts.trigger.command_tag",
                command_tag,
                MAX_TAG_CHARS,
            ),
            Self::WebSocket { client_tag } => check_nonempty_chars(
                "automation.shortcuts.trigger.client_tag",
                client_tag,
                MAX_TAG_CHARS,
            ),
            Self::Midi {
                device,
                channel,
                number,
                value_match,
                ..
            } => {
                if let Some(name) = device {
                    check_max_chars(
                        "automation.shortcuts.trigger.midi.device",
                        name,
                        MAX_DEVICE_CHARS,
                    )?;
                }
                validate_midi_values(*channel, *number, value_match.unwrap_or(0))
            }
            Self::Osc { address } => validate_osc_address(address),
            Self::InputEvent { .. } => Ok(()),
        }
    }
}

/// Persisted shortcut action payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedShortcutAction {
    pub function: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<InputTarget>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub duration_ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<i32>,
    #[serde(default, skip_serializing_if = "is_default_mix")]
    pub mix: MixId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub delay_ms: u32,
}

impl PersistedShortcutAction {
    fn validate(&self) -> Result<(), CoreError> {
        check_nonempty_chars(
            "automation.shortcuts.action.function",
            &self.function,
            MAX_NAME_CHARS,
        )?;
        check_max_chars(
            "automation.shortcuts.action.value",
            &self.value,
            MAX_VALUE_CHARS,
        )?;
        duration_ms("automation.shortcuts.action.duration_ms", self.duration_ms)?;
        int_range(
            "automation.shortcuts.action.delay_ms",
            self.delay_ms,
            0,
            MAX_ACTION_DELAY_MS,
        )?;
        if let Some(name) = &self.selected_name {
            check_max_chars(
                "automation.shortcuts.action.selected_name",
                name,
                MAX_NAME_CHARS,
            )?;
        }
        Ok(())
    }
}

/// Persisted shortcut or trigger rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedShortcutRule {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    pub trigger: PersistedTriggerSource,
    pub action: PersistedShortcutAction,
}

impl PersistedShortcutRule {
    /// Validates the rule's title, trigger, and action bounds.
    pub fn validate(&self) -> Result<(), CoreError> {
        check_max_chars("automation.shortcuts.title", &self.title, MAX_NAME_CHARS)?;
        self.trigger.validate()?;
        self.action.validate()
    }
}

/// Persisted state source driving an outbound activator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistedActivatorKind {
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

/// Persisted destination for an outbound activator message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistedActivatorTarget {
    MidiOut {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        channel: u8,
        kind: PersistedMidiMessageKind,
        number: u8,
        on_value: u8,
        off_value: u8,
    },
    OscOut {
        target_addr: String,
        address: String,
    },
}

impl PersistedActivatorTarget {
    fn validate(&self, allow_remote_osc: bool) -> Result<(), CoreError> {
        match self {
            Self::MidiOut {
                device,
                channel,
                number,
                on_value,
                off_value,
                ..
            } => {
                if let Some(name) = device {
                    check_max_chars("automation.activators.midi.device", name, MAX_DEVICE_CHARS)?;
                }
                validate_midi_values(*channel, *number, (*on_value).max(*off_value))
            }
            Self::OscOut {
                target_addr,
                address,
            } => {
                let _ = validate_osc_target_addr(target_addr, allow_remote_osc)?;
                validate_osc_address(address)
            }
        }
    }
}

/// Persisted outbound MIDI/OSC tally/feedback activator rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedActivatorRule {
    pub id: Uuid,
    pub kind: PersistedActivatorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<InputId>,
    pub target: PersistedActivatorTarget,
}

impl PersistedActivatorRule {
    /// Validates the activator's target payload under the given remote-OSC policy.
    pub fn validate(&self, allow_remote_osc: bool) -> Result<(), CoreError> {
        self.target.validate(allow_remote_osc)
    }
}

fn is_default_osc_host(host: &str) -> bool {
    host == DEFAULT_OSC_LISTEN_HOST
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes &T"
)]
fn is_default_osc_port(port: &u16) -> bool {
    *port == DEFAULT_OSC_LISTEN_PORT
}

/// Persisted MIDI and OSC 1.0 UDP transport settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MidiOscSettings {
    #[serde(default, skip_serializing_if = "is_false")]
    pub osc_enabled: bool,
    #[serde(
        default = "default_osc_host",
        skip_serializing_if = "is_default_osc_host"
    )]
    pub osc_listen_host: String,
    #[serde(
        default = "default_osc_port",
        skip_serializing_if = "is_default_osc_port"
    )]
    pub osc_listen_port: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_remote_osc: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub midi_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_input_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_output_device: Option<String>,
}

impl Default for MidiOscSettings {
    fn default() -> Self {
        Self {
            osc_enabled: false,
            osc_listen_host: default_osc_host(),
            osc_listen_port: default_osc_port(),
            allow_remote_osc: false,
            midi_enabled: false,
            midi_input_device: None,
            midi_output_device: None,
        }
    }
}

impl MidiOscSettings {
    /// Returns `true` when every field matches its safe default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Validates IP literal, loopback policy, port range, and device names.
    pub fn validate(&self) -> Result<(), CoreError> {
        let _ = validate_osc_listen_host(&self.osc_listen_host, self.allow_remote_osc)?;
        if self.osc_listen_port != 0 && self.osc_listen_port < 1024 {
            return Err(invalid(
                "automation.midi_osc.osc_listen_port",
                "must be 0 or in 1024..=65535",
            ));
        }
        if let Some(name) = &self.midi_input_device {
            check_max_chars(
                "automation.midi_osc.midi_input_device",
                name,
                MAX_DEVICE_CHARS,
            )?;
        }
        if let Some(name) = &self.midi_output_device {
            check_max_chars(
                "automation.midi_osc.midi_output_device",
                name,
                MAX_DEVICE_CHARS,
            )?;
        }
        Ok(())
    }
}

/// Persisted studio automation configuration (`StudioSnapshot::automation` /
/// `StudioPreset::automation`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macros: Vec<MacroDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shortcuts: Vec<PersistedShortcutRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activators: Vec<PersistedActivatorRule>,
    #[serde(default, skip_serializing_if = "MidiOscSettings::is_default")]
    pub midi_osc: MidiOscSettings,
}

impl AutomationConfig {
    /// Returns `true` iff all collections are empty and `midi_osc` is default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.macros.is_empty()
            && self.shortcuts.is_empty()
            && self.activators.is_empty()
            && self.midi_osc.is_default()
    }

    /// Validates collection caps, unique IDs, all items, and MIDI/OSC settings.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.midi_osc.validate()?;
        if self.macros.len() > MAX_MACROS {
            return Err(invalid(
                "automation.macros",
                format!("at most {MAX_MACROS} macros"),
            ));
        }
        if self.shortcuts.len() > MAX_SHORTCUT_RULES {
            return Err(invalid(
                "automation.shortcuts",
                format!("at most {MAX_SHORTCUT_RULES} shortcuts"),
            ));
        }
        if self.activators.len() > MAX_ACTIVATOR_RULES {
            return Err(invalid(
                "automation.activators",
                format!("at most {MAX_ACTIVATOR_RULES} activators"),
            ));
        }
        let mut seen_ids = BTreeSet::new();
        for macro_def in &self.macros {
            if !seen_ids.insert(macro_def.id) {
                return Err(invalid(
                    "automation.macros.id",
                    "duplicate automation id across macros/shortcuts/activators",
                ));
            }
            macro_def.validate()?;
        }
        for rule in &self.shortcuts {
            if !seen_ids.insert(rule.id) {
                return Err(invalid(
                    "automation.shortcuts.id",
                    "duplicate automation id across macros/shortcuts/activators",
                ));
            }
            rule.validate()?;
        }
        for rule in &self.activators {
            if !seen_ids.insert(rule.id) {
                return Err(invalid(
                    "automation.activators.id",
                    "duplicate automation id across macros/shortcuts/activators",
                ));
            }
            rule.validate(self.midi_osc.allow_remote_osc)?;
        }
        Ok(())
    }

    /// Checks that every `InputEvent` trigger and `ActivatorRule::input`
    /// references an input accepted by `check_input`.
    pub fn validate_input_refs(
        &self,
        mut check_input: impl FnMut(InputId) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        for rule in &self.shortcuts {
            if let PersistedTriggerSource::InputEvent { input, .. } = rule.trigger {
                check_input(input)?;
            }
        }
        for rule in &self.activators {
            if let Some(input) = rule.input {
                check_input(input)?;
            }
        }
        Ok(())
    }

    /// Removes `InputEvent` triggers and `ActivatorRule`s referencing `id`.
    /// Returns `true` if any rule was pruned.
    pub fn prune_input(&mut self, id: InputId) -> bool {
        let old_shortcuts = self.shortcuts.len();
        self.shortcuts.retain(|rule| {
            !matches!(
                rule.trigger,
                PersistedTriggerSource::InputEvent { input, .. } if input == id
            )
        });
        let old_activators = self.activators.len();
        self.activators.retain(|rule| rule.input != Some(id));
        self.shortcuts.len() != old_shortcuts || self.activators.len() != old_activators
    }
}
