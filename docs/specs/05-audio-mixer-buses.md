# OpenMix Specification 05 — Real-Time Audio Mixer, Buses & DSP Engine (`openmix-audio`)

- **Document ID**: `SPEC-05`
- **Crate**: `crates/openmix-audio`
- **Status**: Draft v1.2 (Wave 1 / M0 Clean-Room Specification — R2 Revised for All `SPEC-01`/`SPEC-06`/Verifier R1 Items)
- **Target Rust Edition**: 2024 (`#![warn(unsafe_code)]`, `#![warn(missing_debug_implementations)]`, `clippy::pedantic`)
- **License**: Apache-2.0
- **Clean-Room Status**: 100% original functional, architectural, and mathematical specification for Room B implementation. All audio buses (`Master`, `BusA`–`BusG`, `Headphones`) and DSP processors are unconditionally unlocked for all users.

---

## 1. Purpose, Crate Boundaries & Type Ownership

`openmix-audio` is OpenMix's deterministic, real-time, multi-bus broadcast audio mixing and DSP engine. It executes an isolated, zero-allocation real-time audio graph decoupled from UI rendering, video compositing, and network API handlers.

### 1.1 Responsibilities

- Real-time mixing of up to `MAX_INPUT_SLOTS = 64` concurrent audio input strips (compile-time extensible up to `128`) into **Master (`M`)**, **7 Stereo Auxiliary Buses (`A`–`G`)**, and a dedicated **Headphones / Monitor (`PFL`/`AFL` Solo)** bus.
- Per-input channel strip processing: 16-channel input matrix, dual-channel sub-faders (`left_sub_fader` / `right_sub_fader`), pre-gain trim, `-20 dB` pad, polarity invert, stereo/mono/balance laws, 0–500 ms lip-sync delay line, click-free Mute / Bus-Toggle / Audio-Follow-Video (AFV) ramping, and per-strip DSP rack.
- Per-bus DSP rack (HPF, 5-band Parametric EQ, Noise Gate, Compressor, Brickwall True-Peak Limiter) and configurable aux-bus-to-Master summing.
- Lock-free real-time metering (Pre/Post L/R Peak, Ballistic Peak, RMS, Peak-Hold, Clip, Compressor/Limiter Gain Reduction) and Master **EBU R128 / ITU-R BS.1770-4** loudness metering (Momentary, Short-Term, Integrated LUFS, 4x Oversampled True Peak dBTP).
- Host audio I/O drivers: Windows **WASAPI** (Shared, Exclusive, Loopback capture), cross-platform **`cpal`** (Linux PipeWire/PulseAudio/ALSA, macOS CoreAudio), opt-in feature-gated ASIO trait boundary, and a first-class deterministic **`NullAudioDriver`** for headless CI testing and offline rendering.
- Asynchronous sample-rate conversion (ASRC) and PI buffer-fill clock-drift compensation for external capture and network audio sources.

### 1.2 Inter-Crate Contracts & Canonical Type Ownership

To guarantee zero duplicate type definitions across workspace crates:

| Type(s) | Authoritative Owner | Usage in `openmix-audio` |
| :--- | :--- | :--- |
| `InputId`, `AudioBusId`, `AudioBusRouting`, `SoloMode`, `AudioChannelMode`, `ChannelMatrixEntry`, `AudioDspConfig`, `AudioBusState`, `HeadphonesState`, `InputAudioState`, `AudioControlState`, `AudioControlDelta`, `StereoMeterReading`, `LoudnessReading`, `AudioMeterFrame`, `StudioStore` | `openmix-core` (`01-core-state-presets.md`) | Imported directly from `openmix_core` (`pub use openmix_core::AudioBusId;` replaces the bootstrap placeholder `AudioBus` in `crates/openmix-audio/src/lib.rs`). |
| `AudioTarget`, `AudioCommand`, `StereoChannelMode`, `AudioMeterSnapshot` (optional richer alias `MeterSnapshot`), `AudioChannelParams`, `AudioDspRackParams`, `AudioClock`, `AudioInputProducer`, `AudioBusConsumer`, `AudioBackend`, `NullAudioDriver`, `AudioError` | `openmix-audio` (this spec) | Owned and exported by `openmix-audio`; consumed by `openmix-app`, `openmix-ui` (`06-studio-ui-ux.md`), `openmix-api` (`02-api-control-shortcuts.md`), and `openmix-video` (`04-video-io-streaming.md`). |

#### Control-Plane & Meter Bridge (`openmix-core` <-> `openmix-audio`)

- **Control-Plane Sync (Diff-Preserving)**: `openmix-core`'s `StudioEngine` emits `AudioControlDelta` values on every audio-affecting command or transition tick. `AudioController::apply_core_delta(&mut self, delta: AudioControlDelta)` runs on the non-RT control thread, translates `InputId -> SlotIndex`, allocates/retires `Box<InputStrip>` when inputs are added/removed, and enqueues fixed-size zero-allocation `RtAudioCommand` entries into the lock-free SPSC command ring.
  - **Extended RT Parameter Preservation (`05-C1`)**: `AudioController` caches the last-applied `InputAudioState` per slot and `AudioBusState` per bus. On `InputUpdated`, `BusUpdated`, or `FullSync`, it diffs the incoming core state against the cached core state and emits RT updates **only for core-owned fields that actually changed**. Unrelated control-plane updates (e.g., toggling `muted` or dragging `volume`) MUST NOT overwrite RT-extended parameters (`AudioDspRackParams` EQ bands 1 & 3, compressor `knee_db`/`attack_ms`/`release_ms`/`makeup_db`, gate `hysteresis_db`/`hold_ms`/`range_db`, `pad_20db`, `invert_l`/`invert_r`, `pan_law`, `left_sub_fader`/`right_sub_fader`, `SendMode::PreFader`, or custom 16x18 matrix gains).
  - **Non-`Copy` `AudioChannelMode::CustomMatrix` Translation**: Because `openmix_core::AudioChannelMode::CustomMatrix(Vec<ChannelMatrixEntry>)` allocates a `Vec`, `apply_core_delta` expands it on the control thread into `Copy` `RtAudioCommand::ClearSlotFoldDown { slot }` + per-entry `RtAudioCommand::SetSlotFoldDownCell { slot, src_ch, dst_lr, gain_linear }` commands — the `Vec` is NEVER transferred to or dropped on the RT thread.
- **Direct UI/API Bridge**: In full studio mode (`openmix-app`), persisted audio controls (fader, mute, solo, AFV, bus routing, core DSP) flow through `openmix-core::CoreCommand` so `StudioSnapshot` and presets remain authoritative (per `SPEC-01` & `SPEC-06` R3). `AudioController::dispatch(&mut self, cmd: AudioCommand)` handles RT-only operations (`ClearClip`, `ResetLoudness`, extended 5-band EQ/dynamics, pre-fader sends, 16x18 matrix) as well as standalone `openmix-audio` usage and tests.
- **Meter Publishing**: The RT thread publishes a fixed-size, zero-allocation `AudioMeterSnapshot` into a wait-free `TripleBuffer<AudioMeterSnapshot>` on every block. `AudioController::export_core_meter_frame(&self) -> AudioMeterFrame` maps active slots into `openmix_core::AudioMeterFrame` (exact field mapping in §6.3) for `StudioStore::publish_meters(...)` used by `openmix-ui` and `openmix-api`; UI components that want richer pre/post-fader, peak-hold, or gain-reduction meters may optionally read `AudioMeterSnapshot` (`MeterSnapshot`) directly.

---

## 2. Real-Time Engine Architecture

### 2.1 Internal Audio Format & Block Processing

| Parameter | Specification | Notes |
| :--- | :--- | :--- |
| **Sample Rate** | `48_000 Hz` default (`44_100`, `48_000`, or `96_000 Hz` at init) | Immutable for the lifetime of an `AudioEngine` instance. External sources at other rates are resampled on ingest. |
| **Sample Representation** | `f32` IEEE 754 single precision, nominal full scale `[-1.0, +1.0]` (`0.0 dBFS`) | Internal IIR biquad states and coefficients MUST use `f64` for numerical stability at low frequencies (`20 Hz`). |
| **Buffer Layout** | Planar (de-interleaved) `&[f32]` slices per channel (`left: [f32; N]`, `right: [f32; N]`) | Maximizes SIMD / auto-vectorization. Interleaving occurs only at hardware driver or external stream boundaries. |
| **Fixed DSP Block Size** | `128`, `256` (default), or `512` frames (`256` @ `48 kHz` = `5.333 ms`) | Constant across all DSP nodes. A pre-allocated **Block Adapter Ring** decouples variable OS callback sizes (e.g., `441`, `480`, `1024`) so `AudioGraph::process_block` ALWAYS executes exact `block_size` frames. |
| **Input Channel Width** | Stereo (`2 ch`) default; up to `16 ch` raw input via Channel Matrix | All internal mixing buses (`Master`, `BusA`–`BusG`, `Headphones`) are stereo (`2 ch`). |
| **Max Active Input Slots** | `MAX_INPUT_SLOTS = 64` (`pub const MAX_INPUT_SLOTS: usize = 64;`) | Pre-allocated fixed slot array `[Option<Box<InputStrip>>; MAX_INPUT_SLOTS]` indexed by `SlotIndex(u16)`. |

### 2.2 Strict Real-Time Audio Thread Invariants

The audio processing callback (`AudioGraph::process_block`) runs on a high-priority OS audio thread (e.g., Windows MMCSS `"Pro Audio"`) and MUST satisfy all six hard real-time guarantees:

1. **Zero Heap Allocations**: No `malloc`, `free`, `Vec::push` (beyond pre-reserved capacity), `Box::new`, `String`, `HashMap`/`BTreeMap` mutation, or `Arc::new` inside the audio thread.
2. **Zero Blocking Synchronization**: No `std::sync::Mutex`, `RwLock`, `Condvar`, `Barrier`, or blocking channels. Only wait-free atomics (`Acquire`/`Release`/`Relaxed`) and bounded lock-free SPSC ring buffers.
3. **Zero OS System Calls**: No file I/O, logging/stdout, networking, thread sleep, thread spawning, or non-vDSO wall-clock syscalls inside the audio callback.
4. **Zero Panics / Unwinds**: All array/slice indexing is statically bounded or clamped. Any `NaN` or `±Inf` sample arriving from an input ring is sanitized to `0.0` at ingest before touching any IIR filter, delay buffer, dynamics envelope, or loudness accumulator.
5. **Denormal / Subnormal Protection**:
   - Where safe or isolated inside a tiny, documented `#[cfg]` guard, enable hardware Flush-To-Zero (`FTZ`) and Denormals-Are-Zero (`DAZ`) for the audio callback thread (`MXCSR` on `x86_64`, `FPCR` on `aarch64`), restoring prior state on exit.
   - Mandatory portable guard (required even without hardware FTZ): every IIR biquad state update MUST flush `|z| < 1e-20_f64` to `0.0_f64`, and every envelope/smoother state with `|state - target| < 1e-6_f32` snaps directly to `target`.
6. **Deferred Memory Reclamation (No RT `Drop`)**: When an input slot or bus sink is detached, the RT thread MUST NOT drop heap-owning objects (`Box<InputStrip>`, `AudioBusSinkProducer`). Instead, it moves the retired object into a bounded lock-free **Reclaim SPSC Queue** (`capacity = 128`) drained and dropped on the non-RT control thread.

### 2.3 Threading & Lock-Free Dataflow Topology

```text
+------------------------------------------------------------------------+
| Non-RT Control Plane (openmix-core / openmix-app / openmix-ui / API)   |
|  - AudioController owns InputId <-> SlotIndex table                    |
|  - Allocates Box<InputStrip> on add; drains Reclaim SPSC Queue on drop |
|  - Translates AudioControlDelta / AudioCommand -> RtAudioCommand       |
|  - Reads TripleBuffer<AudioMeterSnapshot> (wait-free) -> UI / Core     |
+------------------+----------------------------------+------------------+
                   | SPSC RtCommand Ring (cap: 1024)  ^ TripleBuffer<AudioMeterSnapshot>
                   |                                  | + SPSC Reclaim Ring (cap: 128)
                   v                                  |
+------------------------------------------------------------------------+
| Real-Time Audio Thread (AudioGraph::process_block)                     |
|  1. Drain SPSC RtCommand Ring (bounded: max 128 cmds/block)            |
|  2. Pull PCM from per-slot SPSC Ingest Rings (+ NaN guard + ASRC/PI)   |
|  3. Process Active Input Strips:                                       |
|       Matrix/Mixer -> Trim/Pad/Polarity -> StereoMode -> Pre-Meter     |
|       -> Input DSP (HPF -> 5-Band EQ -> Gate -> Comp) -> Delay Line    |
|       -> PFL Tap -> Pre-Fader Sends -> Fader*SubFaders*Bal*Mute*AFV    |
|       -> Post-Meter -> AFL Tap -> Post-Fader Sends                     |
|  4. Sum Aux Buses A..G -> Bus DSP -> Bus Fader/Mute -> Bus Meters      |
|       -> Bus SPSC Sink Taps -> Optional send_to_master -> Master Sum   |
|  5. Sum Master M -> Master DSP -> Master Fader/Mute/FTB                |
|       -> Master Brickwall True-Peak Limiter -> Master Meter + EBU R128 |
|  6. Mix Headphones / Monitor Bus (Normal Monitor <-> Solo PFL/AFL)     |
|  7. Push Master & Aux PCM to attached SPSC Bus Sink Taps               |
|  8. Deliver output block to AudioBackend (WASAPI / cpal / Null)        |
|  9. Publish AudioMeterSnapshot to TripleBuffer; advance AudioClock     |
+--------+----------------------------------------------------+----------+
         ^ Per-slot SPSC PCM Ingest Rings                     | Per-bus SPSC PCM Sink Rings
         | (from openmix-video / WASAPI loopback / capture)   v (to recording / streaming / ext)
```

### 2.4 Public Engine Configuration & Command Types

```rust
use openmix_core::{
    AudioBusId, AudioBusRouting, AudioChannelMode, AudioControlDelta, AudioDspConfig,
    AudioMeterFrame, ChannelMatrixEntry, InputId, LoudnessReading, SoloMode, StereoMeterReading,
};

/// Maximum concurrent input audio strips supported without RT reallocation.
pub const MAX_INPUT_SLOTS: usize = 64;

/// Maximum raw source channels per input strip (for 16-channel matrix).
pub const MAX_SOURCE_CHANNELS: usize = 16;

/// Matrix destinations: Master L/R (0..2), BusA..G L/R (2..16), Headphones L/R (16..18).
pub const MAX_MATRIX_DESTS: usize = 18;

/// Maximum attached SPSC consumer taps per mixing bus (e.g. Recording + Streaming + External + ISO).
pub const MAX_SINKS_PER_BUS: usize = 4;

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
    pub gain_db: f32,                 // -24.0..=+24.0, default 0.0
    pub pad_20db: bool,               // default false
    pub invert_l: bool,               // default false
    pub invert_r: bool,               // default false
    pub balance: f32,                 // -1.0..=+1.0, default 0.0
    pub pan_law: PanLaw,              // default BalanceLinear
    pub channel_mode: StereoChannelMode, // default Stereo
    pub left_sub_fader: f32,          // 0.0..=1.0 linear, default 1.0
    pub right_sub_fader: f32,         // 0.0..=1.0 linear, default 1.0
    pub delay_ms: f32,                // 0.0..=500.0, default 0.0
    pub mute_headphones: bool,        // default false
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
#[derive(Debug, Clone, PartialEq)]
pub enum AudioCommand {
    /// Set perceptual fader (`0.0..=100.0`; up to `141.2538` when overdrive is enabled).
    SetFader { target: AudioTarget, value_0_100: f32 },
    /// Set explicit mute state or toggle current mute state.
    SetMute { target: AudioTarget, muted: bool },
    ToggleMute { target: AudioTarget },
    /// Set explicit solo state or toggle solo state.
    SetSolo { target: AudioTarget, solo: bool, pfl_override: Option<bool> },
    ToggleSolo { target: AudioTarget },
    SoloAllOff,
    /// Clear latched clip indicator for a target (or all targets if `None`).
    ClearClip { target: Option<AudioTarget> },
    /// Toggle Audio Follow Video on an input.
    SetAfv { input_id: InputId, enabled: bool },
    /// Set or toggle a single input -> bus routing assignment (`M`, `A`..`G`).
    SetBusRouting { input_id: InputId, bus: AudioBusId, routed: bool },
    /// Replace full input bus routing bitmask atomically.
    SetBusRoutingMask { input_id: InputId, mask: AudioBusRouting },
    /// Configure pre/post-fader send mode and send trim (`0.0..=2.0` linear) for `(input, bus)`.
    SetBusSend { input_id: InputId, bus: AudioBusId, gain_linear: f32, mode: SendMode },
    /// Toggle whether auxiliary bus `BusA`..`BusG` sums into `Master`.
    SetBusMasterRoute { bus: AudioBusId, routed: bool },
    /// Update strip parameters (gain, pad, polarity, pan, sub-faders, delay, headphones mute).
    SetChannelParams { target: AudioTarget, params: AudioChannelParams },
    /// Update full DSP rack parameters on an input or bus.
    SetDspChain { target: AudioTarget, rack: AudioDspRackParams },
    /// Configure input 16-channel matrix mode, single crosspoint, or preset.
    SetMatrixMode { input_id: InputId, mode: MatrixMode },
    SetMatrixCrosspoint { input_id: InputId, src_ch: u8, dst_ch: u8, cell: MatrixCell },
    ApplyMatrixPreset { input_id: InputId, preset: MatrixPreset },
    /// Configure global headphones monitor bus parameters.
    SetHeadphonesMonitor { monitor_bus: AudioBusId, solo_mode: SoloMode, exclusive_solo: bool },
    /// Reset Master EBU R128 integrated loudness and max true-peak accumulators.
    ResetLoudness,
}
```

#### Internal RT Command Queue (`rtrb` / `ringbuf` SPSC Pattern)

- `AudioController` translates `AudioCommand` and `AudioControlDelta` into internal `RtAudioCommand` values indexed strictly by `SlotIndex` or `AudioBusId` (never `InputId` or `String`), pushed onto a bounded SPSC ring (`capacity = 1024`).
- `RtAudioCommand` variants include:
  - `AttachSlot { slot: SlotIndex, strip: Box<InputStrip> }`
  - `BindSlotIngest { slot: SlotIndex, consumer: Box<IngestRingConsumer>, source_sample_rate: u32, source_channels: u8 }` (replaces any prior ingest consumer cleanly by pushing the old consumer to the Reclaim SPSC Queue)
  - `DetachSlot { slot: SlotIndex }` (fades out over `switch_ramp_ms`, then moves `Box<InputStrip>` into the Reclaim SPSC Queue)
  - `AttachBusSink { bus: AudioBusId, sink_id: u16, producer: AudioBusSinkProducer }`
  - `DetachBusSink { bus: AudioBusId, sink_id: u16 }` (moves retired producer to Reclaim SPSC Queue)
  - All `Copy` parameter updates (`SetSlotFader`, `SetSlotChannelParams`, `SetSlotBusMask`, `SetSlotBusSend`, `SetSlotAfv`, `SetSlotVideoWeight`, `ClearSlotFoldDown`, `SetSlotFoldDownCell`, `SetSlotMatrixMode`, `SetSlotMatrixCell`, `SetSlotDsp`, `SetBusFader`, `SetBusMute`, `SetBusSolo`, `SetBusSendToMaster`, `SetBusDsp`, `SetHeadphones`, `SetFadeToBlackGain`, `SoloAllOff`, `ResetLoudness`, `ClearClip`).
- **Drain Bound**: On each `process_block`, the RT thread drains at most `128` commands to guarantee bounded worst-case execution time (WCET).
- **Queue Overflow**: If the SPSC ring is full, `AudioController` returns `Err(AudioError::CommandQueueFull)` without blocking.

### 2.5 Engine Facade, Lifecycle & Idempotent Slot Binding API

```rust
/// Owns the active `AudioBackend` driver, `AudioClock`, and non-RT `AudioController`.
pub struct AudioEngine {
    /* backend: Box<dyn AudioBackend>, graph: Option<AudioGraph>, controller: AudioController, clock: AudioClock */
}

impl AudioEngine {
    /// Creates an engine wired to a live OS backend (`WasapiBackend`, `CpalBackend`, or `NullAudioDriver::WallClock`).
    /// `AudioGraph` is constructed internally and moved into `backend.start(graph)` when `start()` is called.
    pub fn new(config: AudioEngineConfig, backend: Box<dyn AudioBackend>) -> Result<Self, AudioError>;

    /// First-class headless / CI constructor returning a concrete, non-boxed `NullAudioDriver`
    /// so tests can invoke `driver.render_block(&mut out_l, &mut out_r)` synchronously with zero audio hardware.
    pub fn new_null(
        config: AudioEngineConfig,
        mode: NullClockMode,
    ) -> Result<(AudioController, NullAudioDriver, AudioClock), AudioError>;

    pub fn start(&mut self) -> Result<(), AudioError>;
    pub fn stop(&mut self) -> Result<(), AudioError>;
    pub fn controller(&mut self) -> &mut AudioController;
    #[must_use]
    pub fn clock(&self) -> AudioClock;
    /// Wait-free snapshot read for UI/API observers (cloneable `MeterReader` handle also provided).
    #[must_use]
    pub fn meter_snapshot(&self) -> AudioMeterSnapshot;
}

/// Non-RT control handle owning `InputId <-> SlotIndex` allocation, cached core states for diffing,
/// SPSC command producer, SPSC reclaim consumer (for deferred drop), and `TripleBuffer` meter reader.
pub struct AudioController { /* ... */ }

impl AudioController {
    /// Applies a control-plane delta from `openmix-core::StudioEngine`, diffing against cached core state
    /// so unrelated mutations preserve RT-extended parameters (`05-C1`).
    pub fn apply_core_delta(&mut self, delta: AudioControlDelta) -> Result<(), AudioError>;
    /// Dispatches a direct `AudioCommand` (validates finite floats & bounds before enqueueing).
    pub fn dispatch(&mut self, cmd: AudioCommand) -> Result<(), AudioError>;
    /// Binds (or rebinds) a lock-free PCM ingest ring to `input_id` for `openmix-video` / capture producers.
    pub fn attach_input_stream(
        &mut self,
        input_id: InputId,
        source_sample_rate: u32,
        source_channels: u8,
    ) -> Result<AudioInputProducer, AudioError>;
    /// Attaches a lock-free stereo PCM tap consumer on `bus` (Master or BusA..BusG) for recording/streaming.
    pub fn attach_bus_sink(&mut self, bus: AudioBusId) -> Result<(u16, AudioBusConsumer), AudioError>;
    pub fn detach_bus_sink(&mut self, bus: AudioBusId, sink_id: u16) -> Result<(), AudioError>;
    /// Drains retired RT objects (`Box<InputStrip>`, `Box<IngestRingConsumer>`, `AudioBusSinkProducer`)
    /// and drops them off the RT thread.
    pub fn reclaim_retired(&mut self) -> usize;
    /// Reads the latest wait-free `AudioMeterSnapshot` from the internal `TripleBuffer`.
    #[must_use]
    pub fn meter_snapshot(&self) -> AudioMeterSnapshot;
    /// Converts the latest wait-free `AudioMeterSnapshot` into `openmix_core::AudioMeterFrame` for `StudioStore`.
    #[must_use]
    pub fn export_core_meter_frame(&self) -> AudioMeterFrame;
}

/// Internal RT graph owned exclusively by the active `AudioBackend` / `NullAudioDriver`.
pub struct AudioGraph { /* slots: [Option<Box<InputStrip>>; MAX_INPUT_SLOTS], buses, limiter, ebu_r128, scratch_bufs */ }

impl AudioGraph {
    /// Executes one exact `config.block_size` stereo frame block. Zero allocations, zero locks, zero syscalls.
    pub fn process_block(&mut self, master_out_l: &mut [f32], master_out_r: &mut [f32]);
}
```

#### Idempotent Slot Binding Order (`apply_core_delta` vs `attach_input_stream`)

Because `openmix-core` and `openmix-video` initialize asynchronously, `apply_core_delta(AudioControlDelta::InputAdded { id, state })` and `attach_input_stream(id, source_sample_rate, source_channels)` MUST be **order-independent and idempotent**:

1. **Core first (`InputAdded` -> `attach_input_stream`)**: `InputAdded` reserves `SlotIndex`, allocates `Box<InputStrip>` with `ingest = None` (outputs silence), applies `state`, and sends `AttachSlot`. When `attach_input_stream` arrives later for the same `id`, it reuses the existing `SlotIndex` and sends `BindSlotIngest` without resetting fader/DSP/routing state.
2. **Stream first (`attach_input_stream` -> `InputAdded`)**: `attach_input_stream` reserves `SlotIndex`, allocates `Box<InputStrip>` with the bound ingest ring and default `InputAudioState`, and sends `AttachSlot`. When `InputAdded` arrives later for the same `id`, it reuses the existing `SlotIndex` and applies `state` as a diff update without dropping or disrupting the live PCM stream.
3. **Re-attachment (source reconnect / sample-rate change)**: Calling `attach_input_stream` again on an already-bound `id` creates a fresh SPSC ring + ASRC configuration and issues `BindSlotIngest`, retiring the old ingest consumer to the Reclaim SPSC Queue with zero audio thread drop.
4. **Removal (`InputRemoved`)**: Sends `DetachSlot { slot }` (click-free `switch_ramp_ms` fade-out -> Reclaim Queue) and frees `id -> slot` from `AudioController`'s slot table. Any lingering `AudioInputProducer` sees a closed ring and returns `0` frames pushed cleanly.

- **`InputStrip`**: Pre-allocated on the control thread when an input slot is reserved (`Box<InputStrip>`), owning its optional ingest `rtrb::Consumer<f32>`, ASRC/PI drift state, `16 x 2` fold-down weights, `16 x 18` direct matrix cells, gain/mute/AFV/bus ramps, `500 ms` circular delay line, DSP rack state (HPF, 5-band EQ, Noise Gate, Compressor), and pre/post meter trackers.
- **`AudioBusSinkProducer`**: RT-side `rtrb::Producer<f32>` paired with `AudioBusConsumer` (capacity `16_384` stereo frames = `341 ms` @ `48 kHz`); if a slow encoder consumer lags behind and the sink ring fills, the RT thread drops the excess sink frames and increments a per-sink `AtomicU64` drop counter without ever stalling the audio callback.

---

## 3. Bus & Routing Graph

### 3.1 Signal Flow DAG

Every processing block executes strictly in topological order (2-tier cycle-free DAG):

```text
[Per Active Input Slot 0..MAX_INPUT_SLOTS-1]
  Ingest SPSC Ring (1..16 ch)
   -> NaN/Inf Sanitizer
   -> ASRC / PI Drift Compensator (to engine sample_rate)
   -> Input Channel Fold-Down (1..16 ch -> Stereo L/R)  [or DirectBusMatrix path]
   -> Pre-Gain Trim (gain_db) * Pad (-20 dB) * Polarity Invert (L, R)
   -> StereoChannelMode (Stereo / MonoSum / LeftOnly / RightOnly / SwapLR)
   -> [TAP: Pre-Fader Peak/RMS/Clip Meter]
   -> Input DSP Rack: HPF -> 5-Band Parametric EQ -> Noise Gate -> Compressor
   -> Lip-Sync Delay Line (0.0..=500.0 ms)
   -> [TAP: PFL Solo Feed]
   -> [TAP: Pre-Fader Bus Sends (for buses in routing mask with SendMode::PreFader)]
   -> Post-Fader Gain: A(volume) * (left_sub_fader, right_sub_fader) * BalanceLaw
      * MuteRamp * AfvRamp
   -> [TAP: Post-Fader Peak/RMS/Clip Meter]
   -> [TAP: AFL Solo Feed]
   -> [TAP: Post-Fader Bus Sends (for buses in routing mask with SendMode::PostFader)]

[Auxiliary Buses BusA..BusG (evaluated before Master)]
  Sum all routed Input sends + DirectBusMatrix crosspoints targeting Bus X
   -> Bus X DSP Rack: HPF -> 5-Band EQ -> Noise Gate -> Compressor -> Optional Limiter
   -> Bus X Fader * Bus X Gain Trim * Bus X MuteRamp
   -> [TAP: Bus X Peak/RMS/Peak-Hold/Clip/GR Meter]
   -> [TAP: Bus X SPSC Sink Producers (Recording / Streaming / ISO / Secondary Out)]
   -> [TAP: Bus X Solo Feed]
   -> If Bus X.send_to_master == true: accumulate into Master pre-DSP sum (via smooth ramp)

[Master Bus M]
  Sum all Input sends to M + DirectBusMatrix crosspoints to M + Aux Buses with send_to_master
   -> Master DSP Rack: HPF -> 5-Band EQ -> Noise Gate -> Compressor
   -> Master Fader * Master Gain Trim * Master MuteRamp * FtbAudioRamp
   -> Master Brickwall True-Peak Limiter (lookahead, default -1.0 dBTP)
   -> [TAP: Master Peak/RMS/Peak-Hold/Clip/GR Meter + EBU R128 LUFS / True-Peak Estimator]
   -> [TAP: Master SPSC Sink Producers + Primary Hardware Audio Output]

[Headphones / Monitor Bus]
  Normal Monitor Feed = MonitorBus output (with `mute_headphones` inputs excluded on Master)
  Solo Monitor Feed   = Sum of all soloed Inputs (PFL or AFL tap) + soloed Aux Buses
  -> Crossfade (Normal <-> Solo) over `switch_ramp_ms` raised-cosine ramp
  -> Headphones Fader * Headphones MuteRamp
  -> [TAP: Headphones Peak/RMS Meter + Secondary Monitor Hardware Output]
```

> **Clean `mute_headphones` Implementation**: While summing post-fader inputs into `Master`, inputs with `mute_headphones == false` are simultaneously summed into an internal scratch stereo buffer `monitor_clean_buf` (zero allocation, pre-allocated per engine). When `Headphones.monitor_bus == AudioBusId::Master` and `any_solo_active == false` and at least one input has `mute_headphones == true`, `Headphones` derives its normal feed from `monitor_clean_buf` multiplied by the Master bus's instantaneous post-DSP scalar gain envelope (fader * mute * FTB * limiter gain), guaranteeing phase-coherent host-mic exclusion without running a duplicate Master DSP rack.

### 3.2 Routing Rules & Send Modes

1. **Per-Input Routing Bitmask (`AudioBusRouting`)**:
   - Imported directly from `openmix-core`: bit `0` = `MASTER`, bits `1..=7` = `BUS_A`..`BUS_G`.
   - Default for newly added inputs: `AudioBusRouting::MASTER`.
   - Each `(slot, bus)` route maintains an independent smooth enable ramp (`switch_ramp_ms`, `0.0 <-> 1.0`) so live bus assignments never click.
2. **Pre-Fader vs. Post-Fader Sends (`SendMode`)**:
   - Default for every `(slot, bus)` route: `SendMode::PostFader`, `send_gain = 1.0`.
   - `SendMode::PreFader` taps post-DSP, post-delay, pre-fader/pre-AFV (still honoring explicit manual `muted` unless an explicit pre-mute override is set), enabling clean IFB / mix-minus feeds to remote callers on Buses `A`–`G`.
3. **Aux Bus to Master Routing (`send_to_master`)**:
   - Controlled by `AudioBusState.send_to_master` (`SPEC-01` §4.1, default `true` for `BusA`–`BusG`, ignored on `Master`).
   - When `true`, `BusX` sums into `Master` pre-Master-DSP via a smooth `switch_ramp_ms` ramp. Operators building isolated mix-minus or clean-feed sub-mixes set `send_to_master = false` on that aux bus.
   - Aux buses CANNOT route to other aux buses or back to inputs; the routing topology is a strict 2-tier DAG, preventing acoustic feedback loops by construction.

### 3.3 Solo & Monitor (`Headphones`) State Machine

| Solo Mode | Tap Point | Impact on `Master` & `BusA`–`BusG` |
| :--- | :--- | :--- |
| **`SoloMode::Pfl`** (Pre-Fader Listen, default) | Post-DSP, Post-Delay, **Pre-Fader / Pre-Mute / Pre-AFV** | **Zero impact** (bit-exact invariance on all program & aux buses). |
| **`SoloMode::Afl`** (After-Fader Listen) | **Post-Fader, Post-Balance, Post-Mute, Post-AFV** | **Zero impact** (bit-exact invariance on all program & aux buses). |

- **Per-Input Override**: Each input stores `solo_pfl: Option<bool>` (hydrated from `InputAudioState.solo_pfl` in `SPEC-01`, defaulting to `Some(true)`). `Some(true)` forces PFL; `Some(false)` forces AFL; `None` inherits global `HeadphonesState.solo_mode`.
- **Additive vs. Exclusive Solo**:
  - `exclusive_solo == false` (default): multiple inputs and/or aux buses may be soloed simultaneously and summed into `Headphones`.
  - `exclusive_solo == true`: engaging solo on any target clears all other solo flags atomically before activating the new target.
- **`SoloAllOff`**: Clears solo on every input slot and every aux bus in a single RT command.
- **Smooth Crossfade**: Transitioning between normal monitoring and solo monitoring crossfades over `switch_ramp_ms` (`10 ms` default) using a raised-cosine curve.

### 3.4 Audio Follow Video (AFV) State Machine

Inputs with `auto_mix == true` (AFV enabled) track on-air visibility reported by `openmix-core` (`AudioControlDelta::InputUpdated` and `AudioControlDelta::TransitionAudioCrossfade`):

```text
                       auto_mix == false
  +----------------------------------------------------------+
  |                                                          v
  |                                                  [ ManualOpen ] (afv_gain = 1.0)
  |                                                          |
  |                                                    auto_mix == true
  |                                                          v
  |  target_weight == 0.0                            [ EvaluateWeight ]
  |  +---------------------------------------------------+---+---+
  |  |                                                           |
  |  v                target_weight > 0.0                        v
[ OffAir ]  ----------------------------------------------> [ RampingIn ]
(gain=0.0)                                                  (smooth ramp -> target)
  ^                                                              |
  |  ramp reaches 0.0                                            | ramp reaches 1.0
  |                                                              v
[ RampingOut ] <------------------------------------------- [ OnAir ]
(smooth ramp -> 0.0)       target_weight == 0.0             (gain = 1.0)
```

#### AFV & Switch Ramping Laws

1. **Instant Video Cut** (`effective_on_air` flips `false <-> true` without active transition):
   - Ramps `afv_gain` between `0.0` and `1.0` over `afv_fade_ms` (default **`15.0 ms`**, range `5.0..=50.0 ms`) using a raised-cosine S-curve:
     $$g(t) = 0.5 - 0.5\cos(\pi t), \quad t \in [0, 1]$$
   - If reversed mid-ramp (rapid double-cut), the new ramp starts from the current instantaneous `afv_gain` with zero discontinuity.
2. **Timed Video Transition / Manual T-Bar** (`AudioControlDelta::TransitionAudioCrossfade { from, to, progress }`, `progress` $p \in [0.0, 1.0]$):
   - For outgoing AFV input (`from`): target weight $w_{\text{out}} = 1.0 - p$.
   - For incoming AFV input (`to`): target weight $w_{\text{in}} = p$.
   - Mapped to target amplitude via `CrossfadeLaw`:
     - **`CrossfadeLaw::EqualPower` (default)**: $g_{\text{target}} = \sqrt{w}$ (preserves constant acoustic power $g_{\text{out}}^2 + g_{\text{in}}^2 = 1$).
     - **`CrossfadeLaw::Linear`**: $g_{\text{target}} = w$.
   - Tracked per sample by a 1-pole de-zipper smoother ($\tau = 5.0\text{ ms}$) so stepped 60 Hz UI/T-Bar updates never cause zipper noise.
3. **Fade To Black (FTB)**:
   - Driven by `AudioControlDelta::FadeToBlackGain { gain }` (`1.0` when FTB off, `0.0` when FTB fully active and `mute_master_audio == true`).
   - Applied smoothly (with `5.0 ms` de-zipper or `switch_ramp_ms` on instant snap) to `Master` pre-limiter. Aux buses `BusA`–`BusG` are unaffected by FTB so isolated sub-mixes/IFB feeds remain live.
4. **Universal Click-Free Invariant**:
   - Every boolean audio switch — Input/Bus/Headphones Mute, Bus routing bit toggle, `send_to_master` toggle, Polarity invert, Pad toggle, and DSP stage enable/bypass — MUST apply a smooth ramp over `switch_ramp_ms` (`10.0 ms` default = `480` samples at `48 kHz`). Hard `0 <-> 1` sample steps are prohibited everywhere in the audio graph.

---

## 4. Channel Strip & Fader Law

### 4.1 Volume Fader Taper Curve & HTTP/XML API Compatibility

To achieve exact numerical parity with `openmix-core` (`SPEC-01` §4.2), `openmix-ui` (`SPEC-06`), and external broadcast controllers using the HTTP/XML API (`SPEC-02`), OpenMix uses the **quartic (4th-power) perceptual fader curve**:

#### Exact Mathematical Mapping

Let $v$ denote the perceptual fader slider value (`volume`):

1. **Canonical Broadcast Scale ($v \in [0.0, 100.0]$ — default)**:
   - **Perceptual Slider -> Linear Amplitude**:
     $$A(v) = \left(\frac{\operatorname{clamp}(v, 0.0, 100.0)}{100.0}\right)^4$$
   - **Linear Amplitude -> Perceptual Slider**:
     $$v(A) = 100.0 \cdot (\operatorname{clamp}(A, 0.0, 1.0))^{0.25}$$
   - **Perceptual Slider -> Decibels ($\text{dBFS}$)**:
     $$\text{dB}(v) = \begin{cases} -\infty & v \le 0.0 \\ 20\log_{10}(A(v)) = 80\log_{10}(v / 100.0) & v > 0.0 \end{cases}$$
   - **Decibels -> Perceptual Slider**:
     $$v(\text{dB}) = 100.0 \cdot 10^{\text{dB} / 80.0}$$

2. **Extended Fader Headroom Mode (opt-in `allow_fader_overdrive = true`, up to `+12.0 dB`)**:
   - Extends the exact same smooth curve continuously above `100.0` up to $v_{\max} = 100.0 \cdot 10^{12/80} \approx 141.2538$ ($A = 10^{12/20} \approx 3.98107$, `+12.0 dB`):
     - `v = 100.00` -> `A = 1.0000` (`0.00 dB`, unity)
     - `v = 118.92` -> `A = 2.0000` (`+6.02 dB`)
     - `v = 141.25` -> `A = 3.9811` (`+12.00 dB`)
   - Legacy XML API serializers clamp `volume` to `[0.0, 100.0]`, while native JSON APIs expose full `fader_db` and `gain_db`.

#### Canonical Calibration Table

| UI / API `volume` | Linear Amplitude `A` | Relative Gain (`dB`) | Broadcast Role |
| ---: | ---: | ---: | :--- |
| `0.00` | `0.000000` | `-\infty dB` | Closed fader / off |
| `10.00` | `0.000100` | `-80.00 dB` | Fade tail |
| `25.00` | `0.003906` | `-48.16 dB` | Deep background |
| `50.00` | `0.062500` | `-24.08 dB` | Ducked music bed |
| `70.71` | `0.250000` | `-12.04 dB` | Nominal bed |
| `75.00` | `0.316406` | `-10.00 dB` | Moderate trim |
| `84.09` | `0.500000` | `-6.02 dB` | Half amplitude |
| `90.00` | `0.656100` | `-3.66 dB` | Fine trim |
| `100.00` | `1.000000` | `0.00 dB` | **Unity Gain (0 dB)** |
| `118.92` *(ext)* | `2.000000` | `+6.02 dB` | Extended overdrive (+6 dB) |
| `141.25` *(ext)* | `3.981072` | `+12.00 dB` | Max overdrive (+12 dB) |

#### Per-Channel Effective Multipliers (`volumeF1` / `volumeF2`)

Aligning `SPEC-01` §4.2 and HTTP/XML dual-channel semantics (`SetVolumeChannel1` / `SetVolumeChannel2`):
- Each input maintains `left_sub_fader: f32` and `right_sub_fader: f32` (`0.0..=1.0` linear, default `1.0`). When driven from a `0..100` API slider (`SetVolumeChannel1`/`2`), the control plane maps via $A(v) = (v/100)^4$.
- Combined steady-state per-channel multipliers:
  $$\text{volume\_f1} = A(\text{volume}) \cdot 10^{\text{gain\_db} / 20.0} \cdot g_{\text{bal},L} \cdot \text{left\_sub\_fader}$$
  $$\text{volume\_f2} = A(\text{volume}) \cdot 10^{\text{gain\_db} / 20.0} \cdot g_{\text{bal},R} \cdot \text{right\_sub\_fader}$$
- When `left_sub_fader == 1.0` and `right_sub_fader == 1.0` (default), this is mathematically identical to `SPEC-01` §4.2.

### 4.2 Parameter De-Zipper Smoothing

All continuous gain, trim, balance, and send parameters use a per-sample 1-pole exponential smoother inside the RT thread:
$$y[n] = \alpha \cdot y[n-1] + (1 - \alpha) \cdot x_{\text{target}}, \qquad \alpha = e^{-1 / (\tau \cdot f_s)}$$
- Default time constant: $\tau = 5.0\text{ ms}$.
- Snap guard: when $|x_{\text{target}} - y[n]| < 10^{-6}$, snap $y[n] \leftarrow x_{\text{target}}$ to prevent denormal tails and enable stationary scalar fast paths.

### 4.3 Pan / Balance Law, Gain Trim, Pad, Polarity & Stereo Modes

1. **Gain Trim (`gain_db`)**: `-24.0..=+24.0 dB` (default `0.0 dB`), $g_{\text{trim}} = 10^{\text{gain\_db}/20.0}$.
2. **Input Pad (`pad_20db`)**: Multiplies pre-fader gain by `0.1` (`-20.0 dB`), ramped over `switch_ramp_ms`.
3. **Polarity Invert**: Independent `invert_l`, `invert_r` (`+1.0` or `-1.0`), ramped over `switch_ramp_ms`.
4. **Stereo Channel Mode (`StereoChannelMode`, translated from `openmix_core::AudioChannelMode`)**:
   - `Stereo`: $L' = L,\; R' = R$
   - `MonoSum`: $M = 0.5(L + R),\; L' = M,\; R' = M$
   - `LeftOnly`: $L' = L,\; R' = L$
   - `RightOnly`: $L' = R,\; R' = R$
   - `SwapLR`: $L' = R,\; R' = L$
   - *(When `openmix_core::AudioChannelMode::CustomMatrix(entries)` is received via `AudioControlDelta`, `AudioController` populates the strip's `16 x 2` fold-down weights on the control thread via `Copy` `SetSlotFoldDownCell` commands and sets `StereoChannelMode::Stereo` so the RT strip applies those exact `source_channel -> L/R` gains without allocating or dropping a `Vec`.)*
5. **Pan / Balance Law** (`balance` $b \in [-1.0, +1.0]$, `0.0` = center):
   - **`PanLaw::BalanceLinear` (default — matches `SPEC-01` §4.2)**:
     $$g_{\text{bal},L} = \operatorname{clamp}(1.0 - b,\; 0.0,\; 1.0), \qquad g_{\text{bal},R} = \operatorname{clamp}(1.0 + b,\; 0.0,\; 1.0)$$
   - **`PanLaw::ConstantPower` (`-3.01 dB` center)**:
     $$\theta = \frac{(b + 1.0)\,\pi}{4.0}, \qquad g_{\text{bal},L} = \cos(\theta), \qquad g_{\text{bal},R} = \sin(\theta)$$

### 4.4 Lip-Sync Audio Delay Line (`0..500 ms`)

Each `InputStrip` owns a pre-allocated stereo circular delay buffer allocated on the control thread at slot creation:

- **Maximum delay**: `500.0 ms` (`24_000` samples at `48 kHz`, `48_000` samples at `96 kHz`).
- **Ring capacity per channel**: smallest power of two strictly greater than `max_delay_samples + block_size` (`32_768` samples = `128 KiB`/ch at `48 kHz`; `65_536` at `96 kHz`), enabling branchless bitmask wrap `idx & (cap - 1)`.
- **Zero-delay priming**: Even when `delay_ms == 0.0`, incoming samples are still written into the ring so increasing delay later transitions smoothly into real audio history instead of zeros.
- **Glitch-free live delay changes**: When `target_delay_samples` changes while live, the delay line executes a **20 ms dual-tap crossfade** (`960` samples at `48 kHz`) from `old_tap` to `new_tap` (`out = (1 - t) * read(old_tap) + t * read(new_tap)`), eliminating Doppler pitch chirps and clicks. Fractional sample delays use linear interpolation between adjacent integer samples.

### 4.5 16-Channel Input Matrix

Supports multi-channel SDI, NDI, ASIO, and broadcast capture sources (`1..=16` channels) with zero RT allocations:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MatrixMode {
    /// Fold source channels 0..15 into stereo L/R (default ch0->L, ch1->R) then run full channel strip.
    #[default]
    StandardStrip,
    /// Route source channels 0..15 directly to the 18 bus destination channels via `16 x 18` crosspoints.
    DirectBusMatrix,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MatrixCell {
    pub active: bool,
    pub gain_linear: f32, // 0.0..=3.981 (+12 dB), default 1.0 when active
    pub invert: bool,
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
```

- **Destination Indexing (`0..=17`)**: `0 = Master L`, `1 = Master R`, `2 = BusA L`, `3 = BusA R`, ..., `14 = BusG L`, `15 = BusG R`, `16 = Headphones L`, `17 = Headphones R`.
- **Sparse Fast Path**: The matrix maintains `active_row_mask: u16` and per-row `active_dest_mask: [u32; 16]` so ordinary stereo strips touch only 2 crosspoints per block rather than iterating all `288` cells.

---

## 5. DSP Plugin Chain (Clean-Room Mathematical Specifications)

Every input strip and every bus (`Master`, `BusA`–`BusG`) hosts an ordered, pre-allocated DSP rack. Every stage supports independent `enabled: bool` bypass with a **10 ms wet/dry crossfade** on toggle.

### 5.1 DSP Parameter Types

```rust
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
    pub enabled: bool,      // default false
    pub freq_hz: f32,       // 20.0..=500.0, default 80.0
    pub slope: HpfSlope,    // default Db12PerOct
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
    pub freq_hz: f32,       // clamped to [20.0, 0.45 * sample_rate]
    pub gain_db: f32,       // -18.0..=+18.0, default 0.0
    pub q: f32,             // 0.3..=12.0 (shelf: 0.4..=4.0), default 1.0 / 0.7071
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseGateParams {
    pub enabled: bool,       // default false
    pub threshold_db: f32,   // -80.0..=0.0, default -45.0
    pub hysteresis_db: f32,  // 0.0..=12.0, default 4.0
    pub attack_ms: f32,      // 0.1..=50.0, default 2.0
    pub hold_ms: f32,        // 0.0..=1000.0, default 50.0
    pub release_ms: f32,     // 5.0..=2000.0, default 150.0
    pub range_db: f32,       // -80.0..=0.0, default -40.0
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorParams {
    pub enabled: bool,       // default false
    pub threshold_db: f32,   // -60.0..=0.0, default -18.0
    pub ratio: f32,          // 1.0..=20.0, default 4.0 (matches `SPEC-01` AudioDspConfig)
    pub knee_db: f32,        // 0.0..=24.0, default 6.0
    pub attack_ms: f32,      // 0.1..=200.0, default 10.0
    pub release_ms: f32,     // 10.0..=2000.0, default 120.0
    pub makeup_db: f32,      // -12.0..=+24.0, default 0.0
    pub auto_makeup: bool,   // default false
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterParams {
    pub enabled: bool,       // default true on Master, false on Inputs/Aux Buses
    pub ceiling_dbtp: f32,   // -12.0..=0.0, default -1.0
    pub lookahead_ms: f32,   // 1.0..=10.0, default 5.0
    pub release_ms: f32,     // 10.0..=500.0, default 80.0
    pub true_peak_mode: bool,// default true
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
```

- **Hydration from `openmix_core::AudioDspConfig`**: `From<AudioDspConfig> for AudioDspRackParams` maps `eq_low_gain_db -> eq_bands[0] (LowShelf 100 Hz)`, `eq_mid_gain_db -> eq_bands[2] (Peaking 1000 Hz)`, `eq_high_gain_db -> eq_bands[4] (HighShelf 10000 Hz)`, leaving bands `1 (250 Hz)` and `3 (4000 Hz)` flat (`0.0 dB`) unless explicitly modified via `AudioCommand::SetDspChain`. All remaining parameters (`hpf`, `gate`, `compressor`, `limiter`) copy 1:1 from `AudioDspConfig` with the defaults above for advanced fields.

### 5.2 Shared Biquad Filter Core (`f64` Direct Form II Transposed)

All IIR biquads (HPF, Parametric EQ, EBU R128 K-weighting) MUST use **Direct Form II Transposed (`DF-II-T`)** in **`f64`**:

$$y[n] = b_0 x[n] + z_1[n-1]$$
$$z_1[n] = b_1 x[n] - a_1 y[n] + z_2[n-1]$$
$$z_2[n] = b_2 x[n] - a_2 y[n]$$

with coefficients pre-normalized by $A_0$ ($b_k = B_k / A_0$, $a_k = A_k / A_0$). Flush $|z_1|, |z_2| < 10^{-20}$ to `0.0` to prevent denormal stalls. Clamp cutoff $f_c \in [10.0,\; 0.45 f_s]\text{ Hz}$ before coefficient synthesis.

### 5.3 High-Pass Filter (2nd-Order Butterworth / 4th-Order Linkwitz-Riley)

With $Q = 1 / \sqrt{2} \approx 0.7071067811865476$, $\omega_0 = 2\pi f_c / f_s$, $\alpha = \sin(\omega_0) / (2Q)$:

$$B_0 = \frac{1 + \cos\omega_0}{2}, \quad B_1 = -(1 + \cos\omega_0), \quad B_2 = \frac{1 + \cos\omega_0}{2}$$
$$A_0 = 1 + \alpha, \quad A_1 = -2\cos\omega_0, \quad A_2 = 1 - \alpha$$

For `HpfSlope::Db24PerOct`, cascade two identical sections (`-6.02 dB` at $f_c$, `-24 dB/oct` roll-off).

### 5.4 5-Band Parametric EQ (RBJ Audio EQ Cookbook Formulation)

Default 5-band layout (bands `0, 2, 4` double as the compact 3-band EQ):

| Band | Kind | Default $f_c$ | $f_c$ Range | Gain Range | $Q$ Range (Default) |
| :---: | :--- | ---: | ---: | ---: | ---: |
| 0 | `LowShelf` | `100 Hz` | `20..=1_000 Hz` | `-18..=+18 dB` | `0.4..=4.0` (`0.7071`) |
| 1 | `Peaking` | `250 Hz` | `20..=20_000 Hz` | `-18..=+18 dB` | `0.3..=12.0` (`1.0`) |
| 2 | `Peaking` | `1_000 Hz` | `20..=20_000 Hz` | `-18..=+18 dB` | `0.3..=12.0` (`1.0`) |
| 3 | `Peaking` | `4_000 Hz` | `20..=20_000 Hz` | `-18..=+18 dB` | `0.3..=12.0` (`1.0`) |
| 4 | `HighShelf` | `10_000 Hz` | `1_000..=20_000 Hz` | `-18..=+18 dB` | `0.4..=4.0` (`0.7071`) |

Let $A = 10^{\text{gain\_db}/40.0}$, $\omega_0 = 2\pi f_c / f_s$, $c = \cos\omega_0$, $s = \sin\omega_0$, $\alpha = s/(2Q)$, and shelf factor $\beta = \frac{\sqrt{A}}{Q} s$ (yielding a maximally flat Butterworth shelf at $Q = 1/\sqrt{2}$). If $|\text{gain\_db}| < 0.001$, use exact identity coefficients $(1, 0, 0, 0, 0)$.

- **Peaking**:
  $$B_0 = 1 + \alpha A,\quad B_1 = -2c,\quad B_2 = 1 - \alpha A$$
  $$A_0 = 1 + \alpha/A,\quad A_1 = -2c,\quad A_2 = 1 - \alpha/A$$
- **LowShelf**:
  $$B_0 = A[(A+1) - (A-1)c + \beta],\quad B_1 = 2A[(A-1) - (A+1)c],\quad B_2 = A[(A+1) - (A-1)c - \beta]$$
  $$A_0 = (A+1) + (A-1)c + \beta,\quad A_1 = -2[(A-1) + (A+1)c],\quad A_2 = (A+1) + (A-1)c - \beta$$
- **HighShelf**:
  $$B_0 = A[(A+1) + (A-1)c + \beta],\quad B_1 = -2A[(A-1) + (A+1)c],\quad B_2 = A[(A+1) + (A-1)c - \beta]$$
  $$A_0 = (A+1) - (A-1)c + \beta,\quad A_1 = 2[(A-1) - (A+1)c],\quad A_2 = (A+1) - (A-1)c - \beta$$

When EQ parameters change live, target coefficients are computed once at the start of the block and linearly ramped across the block (if parameter deltas are small) or crossfaded smoothly so sweeping frequency/Q never destabilizes the biquad.

### 5.5 Noise Gate

- **Stereo-Linked Detector**: $x_{\text{sc}}[n] = \max(|L[n]|, |R[n]|)$, $L_{\text{sc}}[n] = 20\log_{10}(\max(x_{\text{sc}}[n], 10^{-6}))$.
- **Thresholds & Floor**: $T_{\text{open}} = \text{threshold\_db}$, $T_{\text{close}} = \text{threshold\_db} - \text{hysteresis\_db}$, $g_{\text{floor}} = 10^{\text{range\_db}/20.0}$.
- **5-State Envelope Machine**:
  - `Closed` ($g = g_{\text{floor}}$): if $L_{\text{sc}} \ge T_{\text{open}}$, enter `Attack`.
  - `Attack`: smooth $g$ toward `1.0` with $\alpha_{\text{att}} = e^{-1/(t_{\text{att}} f_s)}$ (or linear step over `attack_ms`); when $g \ge 0.999$, snap `1.0` and enter `Open`.
  - `Open` ($g = 1.0$): if $L_{\text{sc}} < T_{\text{close}}$, set `hold_remaining = round(hold_ms * fs / 1000)` and enter `Hold`.
  - `Hold` ($g = 1.0$): if $L_{\text{sc}} \ge T_{\text{open}}$, return to `Open`; else decrement `hold_remaining`, entering `Release` at `0`.
  - `Release`: exponentially decay $g[n] = \alpha_{\text{rel}} g[n-1] + (1 - \alpha_{\text{rel}}) g_{\text{floor}}$ with $\alpha_{\text{rel}} = e^{-1/(t_{\text{rel}} f_s)}$. If $L_{\text{sc}} \ge T_{\text{open}}$, immediately enter `Attack`; when $|g - g_{\text{floor}}| < 10^{-5}$, snap to $g_{\text{floor}}$ and enter `Closed`.

### 5.6 Dynamics Compressor

- **Stereo-Linked Detector**: $x_G[n] = 20\log_{10}(\max(\max(|L[n]|, |R[n]|), 10^{-6}))$.
- **Continuous Quadratic Soft-Knee Static Gain Computer**:
  Let $T = \text{threshold\_db}$, $R = \text{ratio}$, $W = \text{knee\_db}$, $\Delta = x_G - T$:
  $$y_G = \begin{cases}
  x_G & 2\Delta < -W \\
  x_G + \left(\frac{1}{R} - 1\right)\frac{(\Delta + W/2)^2}{2W} & |2\Delta| \le W \\
  T + \frac{\Delta}{R} & 2\Delta > W
  \end{cases}$$
  Instantaneous target gain reduction (dB, $\le 0$): $g_{\text{inst}}[n] = y_G - x_G$.
- **Decoupled dB-Domain Ballistics**:
  $$\alpha_{\text{att}} = e^{-1/(t_{\text{att}} f_s)}, \qquad \alpha_{\text{rel}} = e^{-1/(t_{\text{rel}} f_s)}$$
  $$g_{\text{env}}[n] = \begin{cases}
  \alpha_{\text{att}} g_{\text{env}}[n-1] + (1 - \alpha_{\text{att}}) g_{\text{inst}}[n] & g_{\text{inst}}[n] < g_{\text{env}}[n-1] \\
  \alpha_{\text{rel}} g_{\text{env}}[n-1] + (1 - \alpha_{\text{rel}}) g_{\text{inst}}[n] & g_{\text{inst}}[n] \ge g_{\text{env}}[n-1]
  \end{cases}$$
- **Makeup & Application**:
  - `effective_makeup_db = makeup_db + if auto_makeup { (-threshold_db * (1.0 - 1.0 / ratio) * 0.5).clamp(0.0, 12.0) } else { 0.0 }`.
  - $G_{\text{lin}}[n] = 10^{(g_{\text{env}}[n] + \text{effective\_makeup\_db})/20.0}$; multiply both $L[n]$ and $R[n]$ by $G_{\text{lin}}[n]$.
  - Report $\min_{n \in \text{block}} g_{\text{env}}[n]$ as `gain_reduction_db` in `ChannelMeter`.

### 5.7 Brickwall Master Limiter (Lookahead + 4x True-Peak Safety)

Enabled by default on `Master` at `-1.0 dBTP` (EBU R128 broadcast ceiling) to prevent digital and inter-sample true-peak clipping before hardware DACs and lossy streaming encoders.

1. **4x Oversampled True-Peak Detector**: When `true_peak_mode == true`, a pre-allocated 4-phase polyphase FIR interpolator (48 taps total = 12 taps/phase, Kaiser/Hann-windowed sinc per ITU-R BS.1770-4 Annex 2) computes 4 sub-sample estimates per channel; $p[n] = \max_{k \in 0..4}\max(|L_{4x,k}|, |R_{4x,k}|)$. When `false`, $p[n] = \max(|L[n]|, |R[n]|)$.
2. **Lookahead Audio Delay**: Pre-allocated stereo ring buffer of $L = \operatorname{round}(\text{lookahead\_ms} \cdot f_s / 1000)$ samples (capacity `512` at `48 kHz`, `1024` at `96 kHz`).
3. **O(1) Sliding-Window Maximum**: Pre-allocated monotonic deque ring (capacity `max_lookahead + 1`) tracking $P_{\max}[n] = \max_{0 \le k < L} p[n - k]$ in amortized $O(1)$ time with zero heap allocations.
4. **Gain Envelope & Hard Safety Backstop**:
   - Ceiling $C = 10^{\text{ceiling\_dbtp}/20.0}$; target gain $g_{\text{req}}[n] = \min(1.0,\; C / \max(P_{\max}[n], 10^{-9}))$.
   - Smooth ramp down over the lookahead window (moving-average / linear attack capped at $\le g_{\text{req}}[n]$ by peak arrival) and smooth exponential release ($\tau_{\text{rel}} = \text{release\_ms}$).
   - Final backstop clamp `sample.clamp(-C, C)` prevents single-ULP floating-point overshoot.
5. **Latency Exposure**: Exact `lookahead_samples` is published in `AudioClock::output_latency_samples()` for A/V sync compensation.

### 5.8 Extensible `AudioEffect` Trait

```rust
/// Real-time in-place stereo audio processor.
/// Implementations MUST be Send, non-blocking, panic-free, and zero-allocation in `process_block`.
pub trait AudioEffect: Send {
    fn reset(&mut self);
    fn process_block(&mut self, left: &mut [f32], right: &mut [f32]);
    fn latency_samples(&self) -> usize { 0 }
}
```

---

## 6. Metering & EBU R128 Loudness

### 6.1 Per-Input & Per-Bus Level Metering

| Field | Computation & Ballistics | Notes |
| :--- | :--- | :--- |
| `peak_l`, `peak_r` | $\max_{n \in \text{block}} |x[n]|$ | Raw block linear peak (`0.0..`). |
| `meter_l`, `meter_r` | Instant attack; exponential decay at `20.0 dB/s` ($\gamma = 10^{-\Delta t}$) | Smooth 60 fps UI meter; XML API `meterF1 = meter_l.clamp(0.0, 1.0)`, `meterF2 = meter_r.clamp(0.0, 1.0)`. |
| `rms_l`, `rms_r` | 1-pole mean-square with `300 ms` integration window, $\sqrt{E}$ | Broadcast VU-equivalent energy level. |
| `peak_hold_l`, `peak_hold_r` | Holds peak for `1500 ms`, then decays at `20.0 dB/s` | Floating peak-hold tick mark in UI. |
| `clip_l`, `clip_r` | Latches `true` on $\ge 3$ consecutive samples with `|x| >= 1.0` (or single sample `>= 1.0` on Master); cleared via `AudioCommand::ClearClip` (or optional `3000 ms` auto-clear mode). | Matches `METER_CLIP` in `SPEC-06`. |
| `gain_reduction_db` | Most negative compressor + limiter attenuation in dB during block (`<= 0.0`) | Drives UI GR meter bar. |

### 6.2 Master EBU R128 / ITU-R BS.1770-4 Loudness Estimator

Runs post-limiter on `Master` with fixed pre-allocated memory (`O(1)` memory for arbitrarily long 24/7 broadcasts):

#### K-Weighting Pre-Filter (`f64` DF-II-T Biquads)

Exact ITU-R BS.1770-4 reference coefficients at **$f_s = 48\,000\text{ Hz}$**:
- **Stage 1 (Acoustic Head Shelf, +4 dB)**:
  - $b_0 = +1.53512485958697$, $b_1 = -2.69169618940638$, $b_2 = +1.19839281085285$
  - $a_1 = -1.69065929318241$, $a_2 = +0.73248077421585$
- **Stage 2 (RLB High-Pass)**:
  - $b_0 = +1.0$, $b_1 = -2.0$, $b_2 = +1.0$
  - $a_1 = -1.99004745483398$, $a_2 = +0.99007225036621$

*(At `44_100 Hz` or `96_000 Hz`, derive exact bilinear coefficients at engine init from the ITU-R BS.1770-4 analog prototypes: Stage 1 shelf $f_0 = 1681.974450955533\text{ Hz}$, $G = +3.999843853973347\text{ dB}$, $Q = 0.7071752369554196$; Stage 2 HPF $f_0 = 38.13547087602444\text{ Hz}$, $Q = 0.5003270373238773$.)*

#### Windowed Energy & O(1)-Memory Dual-Stage Gating

Accumulate mean-square energy of K-weighted $y_L, y_R$ in **`100 ms` sub-blocks** (`4_800` samples at `48 kHz`) inside a 30-slot ring (`3.0 s` history):

1. **Momentary (`momentary_lufs`, `400 ms` window, `100 ms` hop)**:
   $$z_i^{(M)} = \frac{1}{4}\sum_{k=0}^{3} e_{i,k}, \qquad L_M = -0.691 + 10\log_{10}\!\left(z_L^{(M)} + z_R^{(M)}\right)$$
2. **Short-Term (`short_term_lufs`, `3000 ms` window, `100 ms` hop)**:
   $$z_i^{(S)} = \frac{1}{30}\sum_{k=0}^{29} e_{i,k}, \qquad L_S = -0.691 + 10\log_{10}\!\left(z_L^{(S)} + z_R^{(S)}\right)$$
3. **Integrated (`integrated_lufs`, Absolute + Relative Gated)**:
   - On each `100 ms` hop (once $\ge 400\text{ ms}$ elapsed), compute $P_j = z_L^{(M)} + z_R^{(M)}$ and $L_j = -0.691 + 10\log_{10}(P_j)$.
   - **Absolute Gate**: Ignore blocks with $L_j \le -70.0\text{ LUFS}$.
   - **Fixed-Memory Histogram**: Map $L_j \in (-70.0, +30.0]$ into `1000` fixed `0.1 LU` bins storing `(count: u64, power_sum: f64)` (`16 KiB` pre-allocated, zero heap growth over 24/7 operation).
   - **Relative Gate**: Compute $\bar{P}_{\text{abs}} = (\sum \text{power\_sum}) / (\sum \text{count})$, $\Gamma_r = (-0.691 + 10\log_{10}\bar{P}_{\text{abs}}) - 10.0\text{ LU}$; sum all bins whose center $> \Gamma_r$ to obtain $\bar{P}_{\text{rel}}$ and $L_I = -0.691 + 10\log_{10}(\bar{P}_{\text{rel}})$. If no gated blocks exist, report `-120.0` (floor sentinel).
4. **True Peak (`true_peak_l_dbtp`, `true_peak_r_dbtp`, `max_true_peak_dbtp`)**: Computed from the 4x oversampled polyphase FIR output (`20 * log10(max_4x_peak)`).

### 6.3 Lock-Free Triple-Buffered `AudioMeterSnapshot`

The RT thread publishes fixed-size snapshots via an internal wait-free **`TripleBuffer<AudioMeterSnapshot>`** (3 pre-allocated slots + single `AtomicU8` state encoding `front_idx`, `middle_idx`, `back_idx`, and `dirty` flag using `Acquire`/`Release` ordering — zero locks, zero heap allocations, Apache-2.0 clean-room).

```rust
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChannelMeter {
    pub peak_l: f32,
    pub peak_r: f32,
    pub meter_l: f32,       // Ballistic peak -> XML meterF1
    pub meter_r: f32,       // Ballistic peak -> XML meterF2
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

#[derive(Debug, Clone, Copy, Default, PartialEq)]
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
```

#### Exact Mapping: `AudioController::export_core_meter_frame(&self) -> AudioMeterFrame` (`05-C2`)

To guarantee identical VU and LUFS readouts across `openmix-core::StudioStore`, `openmix-api`, and `openmix-ui`:

1. **Buses (`0..8`, indexed by `AudioBusId as usize`)**:
   - `frame.buses[i] = StereoMeterReading { peak_left: snap.buses[i].meter_l, peak_right: snap.buses[i].meter_r, rms_left: snap.buses[i].rms_l, rms_right: snap.buses[i].rms_r, clip: snap.buses[i].clip_l || snap.buses[i].clip_r }`
2. **Inputs (every slot where `slot.active && slot.input_id.is_some()`)**:
   - Uses `slot.post_fader`:
   - `frame.inputs.insert(id, StereoMeterReading { peak_left: slot.post_fader.meter_l, peak_right: slot.post_fader.meter_r, rms_left: slot.post_fader.rms_l, rms_right: slot.post_fader.rms_r, clip: slot.post_fader.clip_l || slot.post_fader.clip_r })`
3. **Master Loudness**:
   - `frame.master_loudness = LoudnessReading { momentary_lufs: snap.master_loudness.momentary_lufs, short_term_lufs: snap.master_loudness.short_term_lufs, integrated_lufs: snap.master_loudness.integrated_lufs, true_peak_dbtp: snap.master_loudness.max_true_peak_dbtp }` (holds the session maximum True Peak until `AudioCommand::ResetLoudness`)

---

## 7. Audio Device I/O, Drift Compensation & A/V Sync

### 7.1 `AudioBackend`, Ingest/Sink Rings & Driver Implementations

```rust
/// Host audio I/O driver abstraction.
/// `start` takes ownership of `AudioGraph` (moving it onto the audio callback thread) and
/// `stop` returns `AudioGraph` cleanly so `AudioEngine` can switch devices or fail over to `NullAudioDriver`.
pub trait AudioBackend: Send {
    fn name(&self) -> &'static str;
    fn sample_rate(&self) -> u32;
    fn block_size(&self) -> usize;
    fn start(&mut self, graph: AudioGraph) -> Result<(), AudioError>;
    fn stop(&mut self) -> Result<AudioGraph, AudioError>;
}

/// Non-RT handle used by `openmix-video` / capture threads to push interleaved `f32` PCM into an input slot.
pub struct AudioInputProducer {
    /* wraps rtrb::Producer<f32>, input_id: InputId, source_sample_rate: u32, channels: u8, capacity_frames: usize */
}

impl AudioInputProducer {
    /// Pushes as many complete interleaved frames (`samples.len() / channels`) as fit without blocking.
    /// Returns the number of **frames** written (trailing partial frame samples are ignored).
    pub fn push_interleaved(&mut self, samples: &[f32]) -> usize;
    /// Free space currently available in the ingest ring, in frames.
    #[must_use]
    pub fn available_frames(&self) -> usize;
    /// Total ring capacity in frames.
    #[must_use]
    pub fn capacity_frames(&self) -> usize;
    #[must_use]
    pub fn sample_rate(&self) -> u32;
    #[must_use]
    pub fn channels(&self) -> u8;
    #[must_use]
    pub fn input_id(&self) -> InputId;
}

/// Non-RT handle used by recording/streaming/external/ISO sinks (`openmix-video`) to pull stereo `f32` PCM
/// from any mixing bus (`Master`, `BusA`..`BusG`).
pub struct AudioBusConsumer {
    /* wraps rtrb::Consumer<f32>, bus: AudioBusId, sample_rate: u32, samples_read: u64, dropped_frames: Arc<AtomicU64> */
}

impl AudioBusConsumer {
    /// Pops up to `dst.len() / 2` stereo interleaved frames (`[L0, R0, L1, R1, ...]`) without blocking.
    /// Returns the number of stereo **frames** written into `dst`.
    pub fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize;
    /// Stereo frames currently queued and ready to read.
    #[must_use]
    pub fn available_frames(&self) -> usize;
    #[must_use]
    pub fn bus(&self) -> AudioBusId;
    #[must_use]
    pub fn sample_rate(&self) -> u32;
    /// Cumulative stereo frames read by this consumer (exact rational PTS = `samples_read / sample_rate`).
    #[must_use]
    pub fn samples_read(&self) -> u64;
    /// Cumulative stereo frames dropped by the RT thread because this consumer lagged behind ring capacity.
    #[must_use]
    pub fn dropped_frames(&self) -> u64;
}

/// Clock pacing mode for the mandatory headless `NullAudioDriver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NullClockMode {
    /// Deterministic synchronous stepping (`render_block`) for CI unit & DSP tests.
    ManualStep,
    /// Monotonic wall-clock pacer for headless broadcast servers without audio hardware.
    WallClock,
}

/// Headless / deterministic audio driver (always compiled on all platforms).
/// Implements `AudioBackend` for `WallClock` failover and exposes `render_block` directly in `ManualStep` mode.
pub struct NullAudioDriver { /* mode: NullClockMode, graph: Option<AudioGraph>, ... */ }

impl NullAudioDriver {
    /// Advances the internal `AudioGraph` by one exact `block_size` block (requires `NullClockMode::ManualStep`).
    /// Writes Master stereo output into `out_l` / `out_r` (length == `block_size`) and returns the published snapshot.
    pub fn render_block(&mut self, out_l: &mut [f32], out_r: &mut [f32]) -> Result<AudioMeterSnapshot, AudioError>;
    /// Advances `AudioGraph` by `block_size` and writes both Master and Headphones stereo outputs.
    pub fn render_block_with_headphones(
        &mut self,
        master_l: &mut [f32],
        master_r: &mut [f32],
        hp_l: &mut [f32],
        hp_r: &mut [f32],
    ) -> Result<AudioMeterSnapshot, AudioError>;
    #[must_use]
    pub fn block_size(&self) -> usize;
    #[must_use]
    pub fn sample_rate(&self) -> u32;
}
```

#### Driver Matrix

1. **Windows WASAPI (`WasapiBackend`, `#[cfg(target_os = "windows")]`)**:
   - **Shared Mode (default)**: Event-driven (`AUDCLNT_STREAMFLAGS_EVENTCALLBACK`), `IAudioClient3` low-latency period negotiation when supported, `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` fallback if Windows mix format differs from `48 kHz`. Audio thread boosted via `AvSetMmThreadCharacteristicsW("Pro Audio")`.
   - **Exclusive Mode (opt-in)**: Direct hardware DMA low-latency `48 kHz` (`f32` / `i24-in-i32` / `i16` negotiation). Automatically falls back to Shared Mode with a structured control-plane warning if the device is busy (`AUDCLNT_E_DEVICE_IN_USE`) or rejects the format.
   - **WASAPI Loopback Capture (`WasapiLoopbackSource`)**: Captures system/desktop audio via `AUDCLNT_STREAMFLAGS_LOOPBACK` into an `AudioInputProducer`. **Mandatory Silence-Packet Guard**: Because Windows WASAPI loopback stops firing event packets when no application is rendering audio, the capture thread MUST detect silence timeouts (`> 20 ms`) and synthesize clock-paced zero frames so downstream mixing and recording never stall or drift.
   - **Multi-Device Output**: Supports assigning independent endpoints to `Master`, `Headphones`, and any `BusA`–`BusG` (secondary endpoints pull from their bus's `AudioBusConsumer` with independent PI drift compensation against the primary clock).
   - **Device Hot-Plug & Fault Failover**: Registers `IMMNotificationClient` on a control thread. On `AUDCLNT_E_DEVICE_INVALIDATED` (e.g., USB interface unplugged mid-show), immediately fails over to `NullAudioDriver` (`WallClock`) so live streaming and recording continue uninterrupted, then retries device reopen with exponential backoff (`250 ms -> 500 ms -> 1 s -> 2 s`).
2. **Cross-Platform Audio (`CpalBackend`, default feature `cpal-backend`)**:
   - Supports Linux (PipeWire / PulseAudio / ALSA), macOS (CoreAudio), and portable Windows fallback via `cpal`.
   - Adapts variable OS callback frame sizes via the pre-allocated **Block Adapter Ring** so `AudioGraph::process_block` always sees exact `block_size`.
3. **Optional Pro-Audio ASIO Boundary (`#[cfg(feature = "asio")]`)**:
   - Clean opt-in feature flag implementing `AudioBackend`. Never required for default Windows/Linux builds or CI.
4. **Deterministic Null / Offline Driver (`NullAudioDriver`, always compiled on all platforms)**:
   - Zero OS audio dependencies.
   - `NullClockMode::ManualStep` exposes `render_block(&mut self, out_l: &mut [f32], out_r: &mut [f32]) -> Result<AudioMeterSnapshot, AudioError>` for fast, deterministic, bit-reproducible headless CI tests.

### 7.2 Asynchronous Sample-Rate Conversion (ASRC) & Drift Compensation

External audio sources (USB microphones, HDMI capture cards, WASAPI loopback, SRT/RTMP streams, 44.1 kHz media files) run on independent clocks drifting by `±20..±500 ppm` relative to OpenMix's Master Audio Clock.

1. **Nominal Rate Ratio**: Base phase increment $r_0 = f_{\text{in}} / f_{\text{engine}}$ (e.g., `44_100 / 48_000 = 0.91875`).
2. **PI Buffer-Fill Controller** (runs once per block per active input ingest ring):
   - Target fill setpoint $Q_{\text{target}}$ = `20 ms` (`960` frames at `48 kHz`; ring capacity = `8_192` frames, power of two).
   - Normalized error $e[k] = (Q_{\text{smoothed}}[k] - Q_{\text{target}}) / Q_{\text{target}}$.
   - Anti-windup PI update ($K_p = 5 \times 10^{-4}$, $K_i = 2 \times 10^{-5}$):
     $$I[k] = \operatorname{clamp}(I[k-1] + K_i e[k],\; -0.002,\; +0.002)$$
     $$\delta r[k] = \operatorname{clamp}(K_p e[k] + I[k],\; -0.0025,\; +0.0025)$$
   - Effective step $r[k] = r_0 (1.0 + \delta r[k])$. Maximum pitch deviation is $\pm 0.25\%$ ($\pm 4.3$ cents — imperceptible).
3. **4-Point Cubic Hermite (Catmull-Rom) Fractional Interpolator**:
   Zero-allocation per-sample interpolation over 4 adjacent samples $(y_{-1}, y_0, y_1, y_2)$ at fractional phase $\mu \in [0, 1)$:
   $$c_0 = y_0,\quad c_1 = 0.5(y_1 - y_{-1})$$
   $$c_2 = y_{-1} - 2.5 y_0 + 2 y_1 - 0.5 y_2,\quad c_3 = 0.5(y_2 - y_{-1}) + 1.5(y_0 - y_1)$$
   $$y(\mu) = ((c_3 \mu + c_2)\mu + c_1)\mu + c_0$$
   For nominal downsampling ($f_{\text{in}} > f_{\text{engine}}$, e.g. `96 kHz -> 48 kHz`), apply a pre-allocated 2nd-order Butterworth anti-aliasing low-pass filter at $0.45 f_{\text{engine}}$ prior to decimation.
4. **Audio Gap Handling (Underrun / Overrun)**:
   - **Underrun** (ingest ring empties): ramp output smoothly to `0.0` over `5 ms` (`240` samples); stay silent until fill recovers to $\ge 0.5\,Q_{\text{target}}$, then ramp back in over `5 ms`; increment `input_underruns`.
   - **Overrun** (fill exceeds `0.85 * capacity`): skip excess frames back to `Q_target` using a `5 ms` crossfade between old and new read positions; increment `input_overruns`.

### 7.3 Master Audio Clock & A/V Synchronization Contract

```rust
/// Lock-free monotonic broadcast sample clock shared with `openmix-video` and `openmix-app`.
#[derive(Debug, Clone)]
pub struct AudioClock { /* Arc<AudioClockInner> with AtomicU64 samples_processed, u32 sample_rate, AtomicU32 output_latency_samples */ }

impl AudioClock {
    #[must_use]
    pub fn sample_rate(&self) -> u32;
    #[must_use]
    pub fn samples_processed(&self) -> u64;
    /// Exact rational presentation timestamp in microseconds: `(samples * 1_000_000) / sample_rate`.
    #[must_use]
    pub fn now_pts_us(&self) -> i64;
    /// Total algorithmic (limiter lookahead) + hardware output latency in samples.
    #[must_use]
    pub fn output_latency_samples(&self) -> u32;
}
```

- `openmix-video` stamps encoded audio frames directly from `AudioBusConsumer` sample counters (exact `1 / sample_rate` rational timebase) and synchronizes video frame pacing against `AudioClock::now_pts_us()`, keeping end-to-end A/V lip-sync within **$\pm 10\text{ ms}$** (well inside ITU-R BT.1359's `+45 / -125 ms` broadcast tolerance).

---

## 8. Error Handling & Edge-Case Guarantees

```rust
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    #[error("unsupported sample rate: {0} Hz (supported: 44100, 48000, 96000)")]
    InvalidSampleRate(u32),
    #[error("unsupported block size: {0} frames (supported: 128, 256, 512)")]
    InvalidBlockSize(usize),
    #[error("non-finite floating-point value for parameter '{field}'")]
    NonFiniteParameter { field: &'static str },
    #[error("invalid value for parameter '{field}': {detail}")]
    InvalidParameter { field: &'static str, detail: String },
    #[error("input slot {slot} out of range (max {max})")]
    SlotOutOfRange { slot: u16, max: u16 },
    #[error("no free input audio slots available (max {MAX_INPUT_SLOTS})")]
    NoFreeInputSlots,
    #[error("unknown input id: {0}")]
    UnknownInput(InputId),
    #[error("real-time audio command ring is full")]
    CommandQueueFull,
    #[error("audio bus sink limit reached for {bus:?} (max {MAX_SINKS_PER_BUS})")]
    BusSinkLimitReached { bus: AudioBusId },
    #[error("invalid backend state transition: {0}")]
    InvalidBackendState(&'static str),
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),
    #[error("failed to open audio device '{device}': {reason}")]
    DeviceOpenFailed { device: String, reason: String },
    #[error("audio backend unavailable: {0}")]
    BackendUnavailable(String),
}
```

#### Controller Validation Rules

Before pushing any command to the RT SPSC ring, `AudioController` validates:
- All floating-point fields (`value_0_100`, `gain_db`, `balance`, `left_sub_fader`, `right_sub_fader`, `delay_ms`, `gain_linear`, DSP frequencies/gains/Q/thresholds/ratios/times) MUST be finite (`is_finite()`), else `Err(AudioError::NonFiniteParameter { field })`.
- Out-of-bounds indices or illegal targets (`src_ch >= MAX_SOURCE_CHANNELS`, `dst_ch >= MAX_MATRIX_DESTS`, `source_channels == 0 || source_channels > MAX_SOURCE_CHANNELS`, `SetBusMasterRoute` targeting `AudioBusId::Master`, out-of-range fader/gain/delay/DSP bounds, or `render_block` called on `WallClock` mode / mismatched buffer lengths) return `Err(AudioError::InvalidParameter { field, detail })`.

### Mandatory Edge-Case Guarantees

1. **NaN / Inf Resilience**: Non-finite input samples are clamped to `0.0` before DSP; non-finite command parameters (`NaN`, `±Inf`) are rejected at `AudioController` validation before reaching the RT ring.
2. **Denormal / Silence Immunity**: Cascaded IIR filters fed an impulse followed by `10 s` of zeros flush cleanly to `0.0` with zero NaNs and no subnormal slowdown.
3. **Rapid Mid-Ramp Reversals**: Flipping Mute, Solo, Bus routing, or AFV faster than `switch_ramp_ms` reverses cleanly from the instantaneous current gain without a step jump.
4. **Hot-Unplug Survival**: Unplugging an output audio device mid-broadcast fails over automatically to `NullAudioDriver::WallClock`, keeping `Master` and `BusA`–`BusG` sink rings running without dropping stream/recording audio.
5. **Variable Host Buffer Sizes**: Host callbacks delivering alternating non-power-of-two sizes (`137, 441, 480, 512, 99`) produce continuous, phase-identical DSP output through the Block Adapter Ring.

---

## 9. Explicit Acceptance Criteria & Test Matrix for Room B

### 9.1 Acceptance Criteria (`AC-AUD`)

| ID | Acceptance Criterion | Verification |
| :--- | :--- | :--- |
| `AC-AUD-01` | `AudioGraph::process_block` executes with **0 heap allocations**, **0 deallocations**, and **0 blocking locks** across steady-state mixing, active DSP, metering, and command draining. | Dedicated `tests/rt_zero_alloc.rs` binary with thread-local counting `#[global_allocator]` over 1,000 blocks. |
| `AC-AUD-02` | `Master` (`M`), all 7 Aux Buses (`A`–`G`), and `Headphones` run simultaneously with zero edition/tier limits; `AudioBusRouting` and `send_to_master` preserve strict 2-tier DAG isolation. | Orthogonal multi-bus isolation & summing test. |
| `AC-AUD-03` | Fader law implements exact quartic curve $A = (v/100)^4$ (`< 1e-5` error), `volumeF1`/`volumeF2` sub-fader scaling, and both `PanLaw::BalanceLinear` and `PanLaw::ConstantPower`. | Deterministic math & level calibration test. |
| `AC-AUD-04` | Mute, Bus routing toggle, AFV cut/transition, Polarity invert, Pad, and DSP bypass transitions are click-free (`5–20 ms` smooth ramp; zero step discontinuities). | Sample-derivative transient click detector test. |
| `AC-AUD-05` | Solo (`PFL` and `AFL`) routes exclusively to `Headphones` with smooth crossfade and causes **bit-identical zero change** on `Master` and `BusA`–`BusG`. | Bit-exact Master comparison test. |
| `AC-AUD-06` | Lip-sync delay line supports `0.0..=500.0 ms` accurate to `±1` sample and sweeps live via dual-tap crossfade without clicks or allocations. | Impulse delay & live sweep test. |
| `AC-AUD-07` | 16-channel Matrix supports arbitrary `16 x 18` crosspoints and `Surround51DownmixItu775` preset with zero RT allocations. | Multi-channel impulse routing test. |
| `AC-AUD-08` | HPF (2nd-order Butterworth) achieves `-3.01 ± 0.15 dB` at $f_c$ and `-12.0 ± 0.5 dB/oct`; 5-band RBJ EQ matches target gains within `±0.15 dB` and is flat (`0.00 dB`) at `0 dB` gain. | Sine frequency-response test suite. |
| `AC-AUD-09` | Noise Gate adheres to `threshold_db`, `hysteresis_db`, `attack_ms`, `hold_ms`, `release_ms`, and `range_db` attenuation floor. | Stepped tone-burst envelope test. |
| `AC-AUD-10` | Compressor matches quadratic soft-knee static transfer curve within `±0.2 dB`, applies attack/release + makeup gain, and publishes accurate `gain_reduction_db`. | Multi-level steady-state & transient test. |
| `AC-AUD-11` | Brickwall Master Limiter bounds `+12 dBFS` bursts and `fs/4` inter-sample true-peak signals to `<= ceiling_dbtp + 0.1 dB` with zero NaN/Inf. | Overshoot & true-peak stress test. |
| `AC-AUD-12` | Per-input (pre/post) and per-bus Peak, Ballistic Peak (`meterF1`/`meterF2`), RMS, Peak-Hold (`1500 ms` + `20 dB/s`), and Clip latch match specification. | Synthetic tone & impulse ballistics test. |
| `AC-AUD-13` | Master EBU R128 / ITU-R BS.1770-4 measures EBU Tech 3341 Test #1 (`1 kHz` `-23.0 dBFS` peak stereo sine -> `-23.00 ± 0.15 LUFS`; with limiter bypassed: `0 dBFS` peak mono -> `-3.01 ± 0.15 LUFS`, `0 dBFS` peak stereo -> `0.00 ± 0.15 LUFS`), passes `-70 LUFS` absolute and `-10 LU` relative gates, and uses O(1) memory. | EBU Tech 3341 calibration & gating test. |
| `AC-AUD-14` | ASRC + PI drift controller converts `44.1 kHz -> 48 kHz` and absorbs `±300 ppm` clock drift over 60 s with zero underruns/overruns and THD+N `< -75 dB`. | Deterministic drift-simulation test. |
| `AC-AUD-15` | `AudioController::apply_core_delta` synchronizes cleanly with `openmix-core::AudioControlDelta` and `export_core_meter_frame` populates `openmix-core::AudioMeterFrame`. | Cross-crate integration test with `openmix-core`. |
| `AC-AUD-16` | All unit & integration tests pass headlessly on Linux and Windows CI via `NullAudioDriver` without audio hardware; `cargo clippy -p openmix-audio --all-targets -- -D warnings` passes cleanly. | CI test & lint gate; RT CPU budget (`< 20%` of 5.33 ms) verified via `criterion` benchmark (`benches/dsp_bench.rs`), not brittle CI wall-clock assertions. |

### 9.2 Automated DSP & Lock-Free Test Matrix (`crates/openmix-audio/tests/`)

Every test below runs deterministically under `cargo test -p openmix-audio` using `NullAudioDriver` (`NullClockMode::ManualStep`) with zero audio hardware:

| Test Case | Category | Stimulus & Assertions |
| :--- | :--- | :--- |
| `rt_zero_alloc_process_block` *(in standalone `tests/rt_zero_alloc.rs`)* | Real-Time Safety | Dedicated integration test binary installing thread-local counting `#[global_allocator]`; 8 active strips with all DSP enabled; enqueue 64 commands; run 1,000 blocks. Assert `allocs == 0 && deallocs == 0` on RT thread. |
| `rt_nan_inf_sanitization` | Robustness | Inject `NAN`, `INFINITY`, `NEG_INFINITY` into input ring with EQ/Gate/Comp/Limiter/LUFS active. Assert all output samples and meter fields are finite. |
| `rt_denormal_silence_stability` | Robustness | Feed 1-sample impulse into HPF + 5-band EQ + K-weighting followed by 480,000 exact zeros (`10 s`). Assert finite outputs and internal filter states flushed to `0.0`. |
| `fader_quartic_and_subfaders` | Channel Strip | Verify `volume = 0, 25, 50, 70.71, 75, 84.09, 100` match `(v/100)^4` within `1e-5`; verify `left_sub_fader`/`right_sub_fader` and both `PanLaw` modes at `b = -1, 0, +1`. |
| `bus_routing_isolation_m_and_a_g` | Bus Graph | Inject 8 orthogonal sine frequencies (`200..1600 Hz`) routed individually to `M`, `A`..`G`. Verify `> 90 dB` cross-bus isolation, then toggle `BusA.send_to_master = true` and verify summing into `Master`. |
| `pre_vs_post_fader_bus_send` | Bus Graph | Input fader `0.0`; `M` = `PostFader`, `BusA` = `PreFader`. Assert `Master < -100 dBFS` while `BusA` carries full post-DSP signal. |
| `solo_pfl_afl_master_invariance` | Monitoring | Input 1 muted (`fader = 0`), Input 2 active on `Master`. Engage `Solo(PFL)` on Input 1 -> assert `Headphones` plays Input 1 while `Master` is bit-for-bit identical to non-solo baseline. Switch to `AFL` -> assert `Headphones` follows Input 1 fader/mute. |
| `afv_cut_and_tbar_click_free` | AFV & Ramping | `1 kHz` `-6 dBFS` sine; trigger AFV cut, rapid mid-ramp reversal, and Mute toggle. Assert max `|y[n] - y[n-1]|` bounded by sine slope + ramp slope (zero step clicks). Verify `EqualPower` T-Bar at `p = 0.5` yields `sqrt(0.5)` (`-3.01 dB`). |
| `delay_line_impulse_and_sweep` | Delay Line | Impulse at `delay_ms = 0, 10, 250, 500` lands at samples `0, 480, 12000, 24000` (`±1` sample). Sweep `10 -> 120 ms` during continuous sine with zero click spike. |
| `matrix_16ch_and_itu775_downmix` | Channel Matrix | 16-channel impulse test verifying arbitrary crosspoint `(ch 11 -> BusD R)` and exact ITU-R BS.775 5.1 downmix gains. |
| `dsp_hpf_butterworth_response` | DSP Math | `100 Hz` 2nd-order Butterworth HPF: verify `-3.01 ± 0.15 dB` @ `100 Hz`, `-12.0 ± 0.5 dB` @ `50 Hz`, `0.0 ± 0.05 dB` @ `1 kHz`. |
| `dsp_parametric_eq_rbj_accuracy` | DSP Math | LowShelf `+6 dB @ 120 Hz`, Peaking `-6 dB @ 1 kHz (Q=2)`, HighShelf `+4 dB @ 8 kHz`; verify measured gains within `±0.15 dB`. |
| `dsp_noise_gate_state_machine` | DSP Math | Verify `Closed` floor (`range_db`), `Attack` open above `threshold`, `Hold` retention for `hold_ms` below `threshold - hysteresis`, and smooth `Release` decay. |
| `dsp_compressor_soft_knee_and_gr` | DSP Math | `T = -20 dBFS`, `R = 4:1`, `W = 6 dB`: verify `0 dB` GR at `-30 dBFS`, `-0.5625 ± 0.15 dB` GR at `-20 dBFS` (knee midpoint $\Delta = 0$: $(1/4 - 1) \cdot 3^2 / 12 = -0.5625\text{ dB}$), `-9.0 ± 0.2 dB` GR at `-8 dBFS`, and matching `gain_reduction_db`. |
| `dsp_limiter_brickwall_true_peak` | DSP Math | Ceiling `-1.0 dBTP`, `5 ms` lookahead, `true_peak_mode = true`: feed `+12 dBFS` burst and `fs/4` inter-sample peak `[0.9, 0.9, -0.9, -0.9]` (`+2.1 dBTP`). Assert 4x oversampled output `<= -0.9 dBTP`. |
| `ebu_r128_calibration_and_gating` | Loudness | EBU Tech 3341 Test #1: `1 kHz` `-23.0 dBFS` peak stereo sine (`5 s`, below `-1.0 dBTP` limiter) -> `-23.00 ± 0.15 LUFS` (M/S/I). With Master Limiter bypassed: `1 kHz` `0 dBFS` peak **mono** (single-channel) sine -> `-3.01 ± 0.15 LUFS`, and `0 dBFS` peak **stereo** sine -> `0.00 ± 0.15 LUFS`. Feed `3 s` `-23 LUFS` tone + `3 s` `-75 LUFS` silence -> Integrated stays `-23.00 ± 0.15 LUFS` (absolute gate). Verify `-10 LU` relative gate with `-20 LUFS` + `-35 LUFS` segments. |
| `asrc_44k1_and_300ppm_drift` | I/O & Sync | Feed `44.1 kHz` sine at `+300 ppm` and `-300 ppm` simulated drift into `48 kHz` engine for `60 s` virtual time. Assert `input_underruns == 0`, `input_overruns == 0`, THD+N `< -75 dB`. |
| `block_adapter_variable_sizes` | I/O Adapter | Feed alternating callback frame counts `[137, 441, 480, 512, 99]` into `block_size = 256` adapter; assert phase-continuous output matching fixed-256 reference. |
| `core_delta_and_spsc_concurrency` | Integration | Apply `openmix-core::AudioControlDelta` sequences across 1 RT thread + 1 control thread + 2 meter reader threads (50,000 iterations), including both `InputAdded -> attach_input_stream` and `attach_input_stream -> InputAdded` orderings, `AudioChannelMode::CustomMatrix`, diff-preserving `InputUpdated` (verifying extended RT EQ/compressor/pre-fader params survive mute/fader updates), and exact `export_core_meter_frame` field mapping; assert monotonic `sequence` and zero panics. |

---

## 10. Recommended Clean-Room Rust Dependencies (Apache-2.0 / MIT)

- **Lock-free SPSC ring buffers**: `rtrb` (MIT/Apache-2.0) or `ringbuf` (MIT/Apache-2.0)
- **Triple-buffered meter snapshot**: clean-room internal `TripleBuffer<T>` (~80 lines using `AtomicU8`, keeping uniform Apache-2.0 licensing)
- **Error ergonomics**: `thiserror` (MIT/Apache-2.0)
- **Cross-platform audio I/O**: `cpal` (Apache-2.0), behind default feature `cpal-backend`
- **Windows WASAPI (Shared/Exclusive/Loopback/MMCSS/Hot-Plug)**: `wasapi` (MIT) or `windows` (`windows-rs`, MIT/Apache-2.0) behind `#[cfg(target_os = "windows")]`
- **DSP, ASRC & EBU R128 Metering**: 100% clean-room pure Rust inside `openmix-audio` (zero proprietary binary DSP blobs, zero GPL/LGPL dependencies)
- **Benchmarks**: `criterion` (`dev-dependencies` only, for `benches/dsp_bench.rs`)
