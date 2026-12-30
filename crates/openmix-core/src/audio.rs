//! Audio control-plane model (buses, routing, per-input audio, headphones,
//! meters) and the canonical fader / gain / balance math shared by every crate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::InputId;
use crate::input::InputKind;
use crate::validate::{finite, float_range, int_range};
use crate::{AudioDspProConfig, AutoDuckConfig, LoudnessTargetConfig};

/// Canonical broadcast audio buses. All buses A–G are unconditionally unlocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum AudioBusId {
    Master = 0,
    BusA = 1,
    BusB = 2,
    BusC = 3,
    BusD = 4,
    BusE = 5,
    BusF = 6,
    BusG = 7,
}

impl AudioBusId {
    /// Every bus in index order (`Master`, `BusA`..`BusG`).
    pub const ALL: [Self; 8] = [
        Self::Master,
        Self::BusA,
        Self::BusB,
        Self::BusC,
        Self::BusD,
        Self::BusE,
        Self::BusF,
        Self::BusG,
    ];

    /// The 0-based internal array index (`Master = 0`, `BusA = 1` .. `BusG = 7`).
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Looks up a bus by its 0-based index.
    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// Wire token (`"M"`, `"A"`..`"G"`).
    #[must_use]
    pub const fn wire_token(self) -> &'static str {
        match self {
            Self::Master => "M",
            Self::BusA => "A",
            Self::BusB => "B",
            Self::BusC => "C",
            Self::BusD => "D",
            Self::BusE => "E",
            Self::BusF => "F",
            Self::BusG => "G",
        }
    }

    /// Parses a wire token (case-insensitive `"M"`/`"Master"`, `"A"`..`"G"`).
    #[must_use]
    pub fn from_wire_token(token: &str) -> Option<Self> {
        let token = token.trim();
        if token.eq_ignore_ascii_case("master") {
            return Some(Self::Master);
        }
        Self::ALL
            .iter()
            .copied()
            .find(|bus| bus.wire_token().eq_ignore_ascii_case(token))
    }

    /// Default display name (`"Master"`, `"Bus A"` .. `"Bus G"`).
    #[must_use]
    pub const fn default_name(self) -> &'static str {
        match self {
            Self::Master => "Master",
            Self::BusA => "Bus A",
            Self::BusB => "Bus B",
            Self::BusC => "Bus C",
            Self::BusD => "Bus D",
            Self::BusE => "Bus E",
            Self::BusF => "Bus F",
            Self::BusG => "Bus G",
        }
    }

    /// The routing bit corresponding to this bus.
    #[must_use]
    pub const fn routing_flag(self) -> AudioBusRouting {
        match self {
            Self::Master => AudioBusRouting::MASTER,
            Self::BusA => AudioBusRouting::BUS_A,
            Self::BusB => AudioBusRouting::BUS_B,
            Self::BusC => AudioBusRouting::BUS_C,
            Self::BusD => AudioBusRouting::BUS_D,
            Self::BusE => AudioBusRouting::BUS_E,
            Self::BusF => AudioBusRouting::BUS_F,
            Self::BusG => AudioBusRouting::BUS_G,
        }
    }
}

bitflags::bitflags! {
    /// Zero-allocation routing bitmask assigning an input to Master and/or Buses A–G.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct AudioBusRouting: u8 {
        const MASTER = 1 << 0;
        const BUS_A  = 1 << 1;
        const BUS_B  = 1 << 2;
        const BUS_C  = 1 << 3;
        const BUS_D  = 1 << 4;
        const BUS_E  = 1 << 5;
        const BUS_F  = 1 << 6;
        const BUS_G  = 1 << 7;
    }
}

impl AudioBusRouting {
    /// Formats the canonical comma-separated wire string in `M,A,..,G` order
    /// (empty string if no bus is assigned).
    #[must_use]
    pub fn to_wire_string(&self) -> String {
        AudioBusId::ALL
            .iter()
            .filter(|bus| self.contains(bus.routing_flag()))
            .map(|bus| bus.wire_token())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Parses a comma-separated wire string (`"M,A,G"`); tokens are trimmed and
    /// case-insensitive. An empty (or whitespace-only) string yields no buses.
    pub fn from_wire_str(s: &str) -> Result<Self, CoreError> {
        if s.trim().is_empty() {
            return Ok(Self::empty());
        }
        s.split(',').try_fold(Self::empty(), |routing, token| {
            AudioBusId::from_wire_token(token)
                .map(|bus| routing | bus.routing_flag())
                .ok_or_else(|| CoreError::InvalidParameter {
                    field: "buses",
                    detail: format!("unknown audio bus token '{}'", token.trim()),
                })
        })
    }

    /// True when the given bus bit is set.
    #[must_use]
    pub const fn routes_to(&self, bus: AudioBusId) -> bool {
        self.contains(bus.routing_flag())
    }
}

/// Headphone solo listening point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SoloMode {
    /// Pre-Fader Listen.
    #[default]
    Pfl,
    /// After-Fader Listen.
    Afl,
}

/// Channel routing patch entry for multi-channel audio inputs (0..=15).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ChannelMatrixEntry {
    /// `0..=15`.
    pub source_channel: u8,
    /// `0..=1` (L/R stereo mix bus).
    pub dest_channel: u8,
    /// `0.0..=2.0`.
    pub gain: f32,
}

/// Per-input channel layout handling.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum AudioChannelMode {
    #[default]
    Stereo,
    MonoSum,
    LeftOnly,
    RightOnly,
    SwapLR,
    CustomMatrix(Vec<ChannelMatrixEntry>),
}

impl AudioChannelMode {
    /// Validates `CustomMatrix` entries (`source 0..=15`, `dest 0..=1`, `gain 0.0..=2.0`).
    pub fn validate(&self) -> Result<(), CoreError> {
        if let Self::CustomMatrix(entries) = self {
            for entry in entries {
                int_range("source_channel", entry.source_channel, 0, 15)?;
                int_range("dest_channel", entry.dest_channel, 0, 1)?;
                float_range("matrix_gain", entry.gain, 0.0, 2.0)?;
            }
        }
        Ok(())
    }
}

/// Persisted DSP settings mirrored in control plane and synced to `openmix-audio`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioDspConfig {
    pub hpf_enabled: bool,
    /// `20.0..=500.0`, default `80.0`.
    pub hpf_freq_hz: f32,
    pub eq_enabled: bool,
    /// `-18.0..=+18.0`, default `0.0`.
    pub eq_low_gain_db: f32,
    /// `-18.0..=+18.0`, default `0.0`.
    pub eq_mid_gain_db: f32,
    /// `-18.0..=+18.0`, default `0.0`.
    pub eq_high_gain_db: f32,
    pub gate_enabled: bool,
    /// `-80.0..=0.0`, default `-45.0`.
    pub gate_threshold_db: f32,
    pub comp_enabled: bool,
    /// `-60.0..=0.0`, default `-18.0`.
    pub comp_threshold_db: f32,
    /// `1.0..=20.0`, default `4.0`.
    pub comp_ratio: f32,
    /// Primarily for Master/Buses; ceiling -1.0 dBTP.
    pub limiter_enabled: bool,
    /// `-12.0..=0.0`, default `-1.0`.
    pub limiter_ceiling_db: f32,
    #[serde(default, skip_serializing_if = "AudioDspProConfig::is_default")]
    pub pro: AudioDspProConfig,
}

impl Default for AudioDspConfig {
    fn default() -> Self {
        Self {
            hpf_enabled: false,
            hpf_freq_hz: 80.0,
            eq_enabled: false,
            eq_low_gain_db: 0.0,
            eq_mid_gain_db: 0.0,
            eq_high_gain_db: 0.0,
            gate_enabled: false,
            gate_threshold_db: -45.0,
            comp_enabled: false,
            comp_threshold_db: -18.0,
            comp_ratio: 4.0,
            limiter_enabled: false,
            limiter_ceiling_db: -1.0,
            pro: AudioDspProConfig::default(),
        }
    }
}

impl AudioDspConfig {
    /// Validates every DSP parameter (finite first, then documented range).
    pub fn validate(&self) -> Result<(), CoreError> {
        let fields = [
            ("hpf_freq_hz", self.hpf_freq_hz),
            ("eq_low_gain_db", self.eq_low_gain_db),
            ("eq_mid_gain_db", self.eq_mid_gain_db),
            ("eq_high_gain_db", self.eq_high_gain_db),
            ("gate_threshold_db", self.gate_threshold_db),
            ("comp_threshold_db", self.comp_threshold_db),
            ("comp_ratio", self.comp_ratio),
            ("limiter_ceiling_db", self.limiter_ceiling_db),
        ];
        for (field, value) in fields {
            finite(field, value)?;
        }
        float_range("hpf_freq_hz", self.hpf_freq_hz, 20.0, 500.0)?;
        float_range("eq_low_gain_db", self.eq_low_gain_db, -18.0, 18.0)?;
        float_range("eq_mid_gain_db", self.eq_mid_gain_db, -18.0, 18.0)?;
        float_range("eq_high_gain_db", self.eq_high_gain_db, -18.0, 18.0)?;
        float_range("gate_threshold_db", self.gate_threshold_db, -80.0, 0.0)?;
        float_range("comp_threshold_db", self.comp_threshold_db, -60.0, 0.0)?;
        float_range("comp_ratio", self.comp_ratio, 1.0, 20.0)?;
        float_range("limiter_ceiling_db", self.limiter_ceiling_db, -12.0, 0.0)?;
        self.pro.validate()
    }
}

/// Control-plane state of one output bus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioBusState {
    pub id: AudioBusId,
    /// Default: `"Master"`, `"Bus A"` .. `"Bus G"`.
    pub name: String,
    /// Master always true; A–G default true.
    pub enabled: bool,
    /// `0.0..=100.0` perceptual fader scale, default `100.0`.
    pub volume: f32,
    /// `-24.0..=+24.0` trim, default `0.0`.
    pub gain_db: f32,
    /// Default `false`.
    pub muted: bool,
    /// Default `false` (applicable to A–G).
    pub solo: bool,
    /// Default `true` for A–G; ignored on Master.
    pub send_to_master: bool,
    pub dsp: AudioDspConfig,
}

impl AudioBusState {
    /// Default state for the given bus.
    #[must_use]
    pub fn new(id: AudioBusId) -> Self {
        Self {
            id,
            name: id.default_name().to_owned(),
            enabled: true,
            volume: 100.0,
            gain_db: 0.0,
            muted: false,
            solo: false,
            send_to_master: id != AudioBusId::Master,
            dsp: AudioDspConfig::default(),
        }
    }

    /// Validates volume, trim, and DSP parameters.
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_volume(self.volume)?;
        validate_gain_db(self.gain_db)?;
        self.dsp.validate()
    }
}

/// Headphone / monitor output state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadphonesState {
    /// `0.0..=100.0`, default `100.0`.
    pub volume: f32,
    /// Default `false`.
    pub muted: bool,
    /// Default `Pfl`.
    pub solo_mode: SoloMode,
    /// Default `Master`.
    pub monitor_bus: AudioBusId,
}

impl Default for HeadphonesState {
    fn default() -> Self {
        Self {
            volume: 100.0,
            muted: false,
            solo_mode: SoloMode::Pfl,
            monitor_bus: AudioBusId::Master,
        }
    }
}

impl HeadphonesState {
    /// Validates the headphone volume.
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_volume(self.volume)
    }
}

/// Per-input audio control-plane state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputAudioState {
    pub has_audio: bool,
    /// `0.0..=100.0` perceptual fader scale, default `100.0`.
    pub volume: f32,
    /// `-24.0..=+24.0` pre-fader gain trim, default `0.0`.
    pub gain_db: f32,
    /// `-1.0` (full L) ..= `+1.0` (full R), default `0.0`.
    pub balance: f32,
    /// Manual mute switch, default `false`.
    pub muted: bool,
    /// Route to Solo/Monitor bus, default `false`.
    pub solo: bool,
    /// Per-input PFL preference, default `true`.
    pub solo_pfl: bool,
    /// Audio Follow Video (AFV), default `true` for video/media.
    pub auto_mix: bool,
    /// Default `AudioBusRouting::MASTER`.
    pub buses: AudioBusRouting,
    /// `0..=500` ms lip-sync delay, default `0`.
    pub delay_ms: u16,
    pub channel_mode: AudioChannelMode,
    pub dsp: AudioDspConfig,
    /// Derived control-plane flag: true if `has_audio && !muted && (!auto_mix || afv_eligible)`.
    pub effective_on_air: bool,
}

impl InputAudioState {
    /// Maximum lip-sync delay in milliseconds.
    pub const MAX_DELAY_MS: u16 = 500;

    /// Default audio state for a freshly added input of the given kind.
    #[must_use]
    pub fn for_kind(kind: InputKind) -> Self {
        Self {
            has_audio: kind.default_has_audio(),
            volume: 100.0,
            gain_db: 0.0,
            balance: 0.0,
            muted: false,
            solo: false,
            solo_pfl: true,
            auto_mix: kind.default_auto_mix(),
            buses: AudioBusRouting::MASTER,
            delay_ms: 0,
            channel_mode: AudioChannelMode::Stereo,
            dsp: AudioDspConfig::default(),
            effective_on_air: false,
        }
    }

    /// Evaluates the AFV rule for this input given its switcher eligibility.
    #[must_use]
    pub const fn compute_effective_on_air(&self, afv_eligible: bool) -> bool {
        self.has_audio && !self.muted && (!self.auto_mix || afv_eligible)
    }

    /// Effective `(volume_f1, volume_f2)` channel multipliers.
    #[must_use]
    pub fn channel_volumes(&self) -> (f32, f32) {
        effective_channel_volumes(self.volume, self.gain_db, self.balance)
    }

    /// Validates every persisted parameter.
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_volume(self.volume)?;
        validate_gain_db(self.gain_db)?;
        validate_balance(self.balance)?;
        validate_delay_ms(self.delay_ms)?;
        self.channel_mode.validate()?;
        self.dsp.validate()
    }
}

/// Complete audio control plane: 8 buses plus headphones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioControlState {
    /// Fixed 8-bus array indexed by `AudioBusId as usize` (`0 = Master`, `1..=7 = BusA..BusG`).
    pub buses: [AudioBusState; 8],
    pub headphones: HeadphonesState,
    #[serde(default, skip_serializing_if = "AutoDuckConfig::is_default")]
    pub ducking: AutoDuckConfig,
    #[serde(default, skip_serializing_if = "LoudnessTargetConfig::is_default")]
    pub loudness_target: LoudnessTargetConfig,
}

impl Default for AudioControlState {
    fn default() -> Self {
        Self {
            buses: AudioBusId::ALL.map(AudioBusState::new),
            headphones: HeadphonesState::default(),
            ducking: AutoDuckConfig::default(),
            loudness_target: LoudnessTargetConfig::default(),
        }
    }
}

impl AudioControlState {
    /// State of the given bus.
    #[must_use]
    pub fn bus(&self, id: AudioBusId) -> &AudioBusState {
        &self.buses[id.index()]
    }
}

/// Validates a perceptual fader value (`0.0..=100.0`).
pub fn validate_volume(volume: f32) -> Result<(), CoreError> {
    float_range("volume", volume, 0.0, 100.0)
}

/// Validates a gain trim (`-24.0..=+24.0` dB).
pub fn validate_gain_db(gain_db: f32) -> Result<(), CoreError> {
    float_range("gain_db", gain_db, -24.0, 24.0)
}

/// Validates a stereo balance (`-1.0..=+1.0`).
pub fn validate_balance(balance: f32) -> Result<(), CoreError> {
    float_range("balance", balance, -1.0, 1.0)
}

/// Validates a lip-sync delay (`0..=500` ms).
pub fn validate_delay_ms(delay_ms: u16) -> Result<(), CoreError> {
    int_range("delay_ms", delay_ms, 0, InputAudioState::MAX_DELAY_MS)
}

/// Perceptual fader (`0.0..=100.0`) to linear amplitude (`0.0..=1.0`): `(v / 100)^4`.
#[must_use]
pub fn fader_to_amplitude(volume: f32) -> f32 {
    (volume.clamp(0.0, 100.0) / 100.0).powi(4)
}

/// Linear amplitude (`0.0..=1.0`) to perceptual fader (`0.0..=100.0`): `100 * amp^0.25`.
#[must_use]
pub fn amplitude_to_fader(amplitude: f32) -> f32 {
    100.0 * amplitude.clamp(0.0, 1.0).powf(0.25)
}

/// Decibel gain trim to linear multiplier: `10^(dB / 20)`.
#[must_use]
pub fn db_to_linear(gain_db: f32) -> f32 {
    10.0_f32.powf(gain_db / 20.0)
}

/// Stereo balance (`-1.0..=+1.0`) to `(left_bal, right_bal)` multipliers.
#[must_use]
pub fn balance_gains(balance: f32) -> (f32, f32) {
    let balance = balance.clamp(-1.0, 1.0);
    (
        (1.0 - balance).clamp(0.0, 1.0),
        (1.0 + balance).clamp(0.0, 1.0),
    )
}

/// Effective `(volume_f1, volume_f2)` channel multipliers:
/// `amplitude(volume) * gain_linear(gain_db) * (left_bal, right_bal)`.
#[must_use]
pub fn effective_channel_volumes(volume: f32, gain_db: f32, balance: f32) -> (f32, f32) {
    let base = fader_to_amplitude(volume) * db_to_linear(gain_db);
    let (left, right) = balance_gains(balance);
    (base * left, base * right)
}

/// Stereo peak/RMS meter reading in linear amplitude (`0.0..=1.0+`; `> 1.0` indicates clip).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct StereoMeterReading {
    pub peak_left: f32,
    pub peak_right: f32,
    pub rms_left: f32,
    pub rms_right: f32,
    pub clip: bool,
    #[serde(default)]
    pub gain_reduction_db: f32,
    #[serde(default)]
    pub duck_reduction_db: f32,
}

/// EBU R128 style loudness reading.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LoudnessReading {
    /// 400 ms window.
    pub momentary_lufs: f32,
    /// 3 s window.
    pub short_term_lufs: f32,
    /// Session integrated.
    pub integrated_lufs: f32,
    pub true_peak_dbtp: f32,
}

/// Lock-free meter frame published by `openmix-audio` into `StudioStore` and read by UI/API.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AudioMeterFrame {
    pub buses: [StereoMeterReading; 8],
    pub master_loudness: LoudnessReading,
    pub inputs: BTreeMap<InputId, StereoMeterReading>,
}
