use crate::AudioBusId;
use openmix_core::{AudioBusRouting, InputId, SoloMode};
/// Maximum concurrent input audio strips supported without RT reallocation.
pub const MAX_INPUT_SLOTS: usize = 64;

/// Maximum raw source channels per input strip (for 16-channel matrix).
pub const MAX_SOURCE_CHANNELS: usize = 16;

/// Matrix destinations: Master L/R (0..2), BusA..G L/R (2..16), Headphones L/R (16..18).
pub const MAX_MATRIX_DESTS: usize = 18;

/// Maximum attached SPSC consumer taps per mixing bus (e.g. Recording + Streaming + External + ISO).
pub const MAX_SINKS_PER_BUS: usize = 4;
pub const MAX_MIX_MINUS_SINKS: usize = 16;

/// Dense slot index inside the RT audio engine (`0..MAX_INPUT_SLOTS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotIndex(pub u16);

/// Engine initialization configuration (immutable after creation).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioEngineConfig {
    /// Internal sample rate in Hz: `44_100`, `48_000` (default), or `96_000`.
    pub sample_rate: u32,
    /// Fixed DSP block size in frames: `128`, `256` (default), or `512`.
    pub block_size: usize,
    /// Default AFV instant-cut fade duration in ms (`5.0..=50.0`, default `15.0`).
    pub afv_fade_ms: f32,
    /// Default click-free switch ramp duration in ms (`5.0..=20.0`, default `10.0`).
    pub switch_ramp_ms: f32,
    /// Default crossfade law for timed video transitions / T-Bar.
    pub crossfade_law: CrossfadeLaw,
    /// Allow extended fader overdrive above `100.0` (up to `+12.0 dB` at `141.2538`).
    pub allow_fader_overdrive: bool,
}

impl Default for AudioEngineConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            block_size: 256,
            afv_fade_ms: 15.0,
            switch_ramp_ms: 10.0,
            crossfade_law: CrossfadeLaw::EqualPower,
            allow_fader_overdrive: false,
        }
    }
}

/// Identifies any addressable mixer strip target (shared with `openmix-ui` and `openmix-api`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioTarget {
    Input(InputId),
    Bus(AudioBusId),
    Headphones,
}

/// Stereo panning / balance attenuation law.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PanLaw {
    /// 0 dB at center (`(1.0, 1.0)`), linear attenuation on opposite channel (matches `SPEC-01` §4.2).
    #[default]
    BalanceLinear,
    /// Constant-power `-3.01 dB` at center (`cos(theta)`, `sin(theta)`), ideal for mono sources.
    ConstantPower,
}

/// Tap location for an input's send to a specific bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SendMode {
    /// Tapped after input fader, sub-faders, balance, mute, and AFV ramp.
    #[default]
    PostFader,
    /// Tapped after input DSP + delay, before fader and AFV (ideal for IFB / mix-minus).
    PreFader,
}

/// Crossfade amplitude curve used during timed transitions and manual T-Bar moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CrossfadeLaw {
    #[default]
    EqualPower,
    Linear,
}

/// RT-safe `Copy` stereo channel operation mode (mirrors the non-allocating variants of
/// `openmix_core::AudioChannelMode`; `AudioChannelMode::CustomMatrix(Vec<ChannelMatrixEntry>)`
/// is translated on the control thread into `Copy` `SetSlotFoldDownCell` RT commands).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StereoChannelMode {
    #[default]
    Stereo,
    MonoSum,
    LeftOnly,
    RightOnly,
    SwapLR,
}

/// Channel strip parameters updated via `AudioCommand::SetChannelParams`.
/// Strictly `Copy` so it travels across the RT SPSC ring with zero allocations or RT drops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioChannelParams {
    pub gain_db: f32,                    // -24.0..=+24.0, default 0.0
    pub pad_20db: bool,                  // default false
    pub invert_l: bool,                  // default false
    pub invert_r: bool,                  // default false
    pub balance: f32,                    // -1.0..=+1.0, default 0.0
    pub pan_law: PanLaw,                 // default BalanceLinear
    pub channel_mode: StereoChannelMode, // default Stereo
    pub left_sub_fader: f32,             // 0.0..=1.0 linear, default 1.0
    pub right_sub_fader: f32,            // 0.0..=1.0 linear, default 1.0
    pub delay_ms: f32,                   // 0.0..=500.0, default 0.0
    pub mute_headphones: bool,           // default false
}

impl Default for AudioChannelParams {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            pad_20db: false,
            invert_l: false,
            invert_r: false,
            balance: 0.0,
            pan_law: PanLaw::BalanceLinear,
            channel_mode: StereoChannelMode::Stereo,
            left_sub_fader: 1.0,
            right_sub_fader: 1.0,
            delay_ms: 0.0,
            mute_headphones: false,
        }
    }
}

/// High-level control-plane commands accepted by `AudioController::dispatch`
/// (directly compatible with `openmix-ui` `UiBackend::dispatch_audio` in `SPEC-06`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioCommand {
    /// Set perceptual fader (`0.0..=100.0`; up to `141.2538` when overdrive is enabled).
    SetFader {
        target: AudioTarget,
        value_0_100: f32,
    },
    /// Set explicit mute state or toggle current mute state.
    SetMute {
        target: AudioTarget,
        muted: bool,
    },
    ToggleMute {
        target: AudioTarget,
    },
    /// Set explicit solo state or toggle solo state.
    SetSolo {
        target: AudioTarget,
        solo: bool,
        pfl_override: Option<bool>,
    },
    ToggleSolo {
        target: AudioTarget,
    },
    SoloAllOff,
    /// Clear latched clip indicator for a target (or all targets if `None`).
    ClearClip {
        target: Option<AudioTarget>,
    },
    /// Toggle Audio Follow Video on an input.
    SetAfv {
        input_id: InputId,
        enabled: bool,
    },
    /// Set or toggle a single input -> bus routing assignment (`M`, `A`..`G`).
    SetBusRouting {
        input_id: InputId,
        bus: AudioBusId,
        routed: bool,
    },
    /// Replace full input bus routing bitmask atomically.
    SetBusRoutingMask {
        input_id: InputId,
        mask: AudioBusRouting,
    },
    /// Configure pre/post-fader send mode and send trim (`0.0..=2.0` linear) for `(input, bus)`.
    SetBusSend {
        input_id: InputId,
        bus: AudioBusId,
        gain_linear: f32,
        mode: SendMode,
    },
    /// Toggle whether auxiliary bus `BusA`..`BusG` sums into `Master`.
    SetBusMasterRoute {
        bus: AudioBusId,
        routed: bool,
    },
    /// Update strip parameters (gain, pad, polarity, pan, sub-faders, delay, headphones mute).
    SetChannelParams {
        target: AudioTarget,
        params: AudioChannelParams,
    },
    /// Update full DSP rack parameters on an input or bus.
    SetDspChain {
        target: AudioTarget,
        rack: AudioDspRackParams,
    },
    /// Configure input 16-channel matrix mode, single crosspoint, or preset.
    SetMatrixMode {
        input_id: InputId,
        mode: MatrixMode,
    },
    SetMatrixCrosspoint {
        input_id: InputId,
        src_ch: u8,
        dst_ch: u8,
        cell: MatrixCell,
    },
    ApplyMatrixPreset {
        input_id: InputId,
        preset: MatrixPreset,
    },
    /// Configure global headphones monitor bus parameters.
    SetHeadphonesMonitor {
        monitor_bus: AudioBusId,
        solo_mode: SoloMode,
        exclusive_solo: bool,
    },
    /// Reset Master EBU R128 integrated loudness and max true-peak accumulators.
    ResetLoudness,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MatrixMode {
    /// Fold source channels 0..15 into stereo L/R (default ch0->L, ch1->R) then run full channel strip.
    #[default]
    StandardStrip,
    /// Route source channels 0..15 directly to the 18 bus destination channels via `16 x 18` crosspoints.
    DirectBusMatrix,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatrixCell {
    pub active: bool,
    pub gain_linear: f32, // 0.0..=3.981 (+12 dB), default 1.0 when active
    pub invert: bool,
}

impl Default for MatrixCell {
    fn default() -> Self {
        Self {
            active: false,
            gain_linear: 1.0,
            invert: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatrixPreset {
    Stereo12,
    MonoCh1ToLR,
    MonoCh2ToLR,
    Swap12,
    DualMono12,
    /// ITU-R BS.775 5.1 -> Stereo downmix:
    /// L' = 0.5 * (L + 0.70710678 * C + 0.70710678 * Ls)
    /// R' = 0.5 * (R + 0.70710678 * C + 0.70710678 * Rs)
    Surround51DownmixItu775,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HpfSlope {
    /// Single 2nd-order Butterworth section (12 dB/octave, Q = 1/sqrt(2)).
    #[default]
    Db12PerOct,
    /// Two cascaded 2nd-order Butterworth sections (24 dB/octave Linkwitz-Riley).
    Db24PerOct,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HpfParams {
    pub enabled: bool,   // default false
    pub freq_hz: f32,    // 20.0..=500.0, default 80.0
    pub slope: HpfSlope, // default Db12PerOct
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EqBandKind {
    LowShelf,
    Peaking,
    HighShelf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBandParams {
    pub enabled: bool,
    pub kind: EqBandKind,
    pub freq_hz: f32, // clamped to [20.0, 0.45 * sample_rate]
    pub gain_db: f32, // -18.0..=+18.0, default 0.0
    pub q: f32,       // 0.3..=12.0 (shelf: 0.4..=4.0), default 1.0 / 0.7071
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseGateParams {
    pub enabled: bool,      // default false
    pub threshold_db: f32,  // -80.0..=0.0, default -45.0
    pub hysteresis_db: f32, // 0.0..=12.0, default 4.0
    pub attack_ms: f32,     // 0.1..=50.0, default 2.0
    pub hold_ms: f32,       // 0.0..=1000.0, default 50.0
    pub release_ms: f32,    // 5.0..=2000.0, default 150.0
    pub range_db: f32,      // -80.0..=0.0, default -40.0
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorParams {
    pub enabled: bool,     // default false
    pub threshold_db: f32, // -60.0..=0.0, default -18.0
    pub ratio: f32,        // 1.0..=20.0, default 4.0 (matches `SPEC-01` AudioDspConfig)
    pub knee_db: f32,      // 0.0..=24.0, default 6.0
    pub attack_ms: f32,    // 0.1..=200.0, default 10.0
    pub release_ms: f32,   // 10.0..=2000.0, default 120.0
    pub makeup_db: f32,    // -12.0..=+24.0, default 0.0
    pub auto_makeup: bool, // default false
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterParams {
    pub enabled: bool,        // default true on Master, false on Inputs/Aux Buses
    pub ceiling_dbtp: f32,    // -12.0..=0.0, default -1.0
    pub lookahead_ms: f32,    // 1.0..=10.0, default 5.0
    pub release_ms: f32,      // 10.0..=500.0, default 80.0
    pub true_peak_mode: bool, // default true
}

/// Complete per-strip / per-bus DSP rack parameters.
/// Hydratable from `openmix_core::AudioDspConfig` via `From<AudioDspConfig>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioDspRackParams {
    pub hpf: HpfParams,
    pub eq_enabled: bool,
    pub eq_bands: [EqBandParams; 5],
    pub gate: NoiseGateParams,
    pub compressor: CompressorParams,
    pub limiter: LimiterParams,
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChannelMeter {
    pub peak_l: f32,
    pub peak_r: f32,
    pub meter_l: f32, // Ballistic peak -> XML meterF1
    pub meter_r: f32, // Ballistic peak -> XML meterF2
    pub rms_l: f32,
    pub rms_r: f32,
    pub peak_hold_l: f32,
    pub peak_hold_r: f32,
    pub clip_l: bool,
    pub clip_r: bool,
    pub gain_reduction_db: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InputMeterSlot {
    pub active: bool,
    /// `Copy` UUID identifier copied from control plane on slot attach (zero allocation).
    pub input_id: Option<InputId>,
    pub pre_fader: ChannelMeter,
    pub post_fader: ChannelMeter,
    pub effective_afv_gain: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessSnapshot {
    pub momentary_lufs: f32,
    pub short_term_lufs: f32,
    pub integrated_lufs: f32,
    pub true_peak_l_dbtp: f32,
    pub true_peak_r_dbtp: f32,
    pub max_true_peak_dbtp: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EngineTelemetry {
    pub sample_rate: u32,
    pub block_size: u32,
    pub callbacks_processed: u64,
    pub samples_processed: u64,
    pub output_xruns: u64,
    pub input_underruns: u64,
    pub input_overruns: u64,
    pub last_process_us: u32,
    pub max_process_us: u32,
    pub cpu_load_pct: f32,
}

/// Fixed-size zero-allocation RT meter snapshot published via `TripleBuffer`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioMeterSnapshot {
    pub sequence: u64,
    /// Indexed by `AudioBusId as usize` (`0 = Master`, `1..=7 = BusA..BusG`).
    pub buses: [ChannelMeter; 8],
    pub headphones: ChannelMeter,
    pub master_loudness: LoudnessSnapshot,
    /// Indexed by `SlotIndex.0 as usize`.
    pub inputs: [InputMeterSlot; MAX_INPUT_SLOTS],
    pub telemetry: EngineTelemetry,
}

/// Optional alias for UI/API components that consume rich pre/post-fader, peak-hold, and GR meters
/// (basic UI/API VU & LUFS reads use `openmix_core::AudioMeterFrame` via `export_core_meter_frame`).
pub type MeterSnapshot = AudioMeterSnapshot;
