# Spec 04 — `openmix-video`: Video Ingest, Master Clock, Hardware Acceleration, Streaming & Recording

- **Document ID:** `SPEC-04`
- **Crate:** `crates/openmix-video`
- **Status:** Draft v1.1 / R2 (Wave 1 / M0 Clean-Room Specification — Gate C Verified with `SPEC-01`, `SPEC-02`, `SPEC-03`, `SPEC-05`, `SPEC-06`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`unsafe_code = "warn"`, `missing_debug_implementations = "warn"`, `clippy::all` & `clippy::pedantic` clean)
- **Platform Support:** Windows (Primary: Media Foundation, DirectShow enumeration bridge, DXGI Desktop Duplication, Windows.Graphics.Capture, D3D11VA/NVDEC/NVENC/QSV/AMF, FFmpeg 8) and Linux/macOS (V4L2, PipeWire/X11 boundary, VAAPI/NVDEC/NVENC/QSV, FFmpeg 8, plus 100% dependency-free deterministic Synthetic & Mock backends for headless CI)

---

## 0. Scope, Clean-Room Invariants & Crate Boundaries

`openmix-video` owns all real-time video acquisition, demuxing, decoding, synthetic test-pattern generation, master production frame pacing, A/V lip-sync timestamping, hardware/software video encoding, multi-destination live streaming (RTMP/RTMPS/SRT), crash-safe local program recording (MKV/fMP4/MOV), multi-input isolated recording (**ISO Recorder**), and external/virtual-camera video output boundaries.

### 0.1 Clean-Room Invariants

1. **100% Original Specification:** Grounded exclusively in public broadcast and multimedia standards: ITU-R BT.601-7, ITU-R BT.709-6, ITU-R BT.2020-2, ITU-R BT.1359-1 (A/V synchronization), SMPTE RP 219-1:2002 (HD color bars), ISO/IEC 14496-12 (ISO BMFF / Fragmented MP4), IETF RFC 9559 / Matroska (`MKV`), Haivision SRT Open Source Protocol Technical Overview, Adobe RTMP / Enhanced RTMP v1/v2 (`fourcc` FLV signaling), IETF RFC 2326 (`RTSP`), FFmpeg 8.x CLI & `libav*` public APIs, Microsoft Media Foundation / DXGI / `Windows.Graphics.Capture`, and Linux Video4Linux2 (`V4L2`).
2. **Unconditionally Unlocked Capabilities:** Every feature — unlimited media/capture/network inputs, all 3 simultaneous streaming channels (`1..=3`), simultaneous dual/program recording, multi-input **ISO Recorder** (`IsoRecorder`), all 8 audio bus taps (`Master` + `BusA`..`BusG`), and hardware-accelerated encode/decode — is available unconditionally under Apache-2.0 with zero edition, tier, watermark, or licensing logic.
3. **Apache-2.0 License Isolation for Optional Proprietary Ecosystems:** Optional third-party transports whose vendor SDKs carry non-Apache-compatible redistribution licenses (such as NDI®) are **never** linked into `openmix-video` or required to build or test the workspace. Instead, `openmix-video` defines a clean, open dynamic-plugin / IPC trait boundary (`ExternalMediaPlugin`, §3.5.3 & §5.4) so operators can load user-supplied runtime plugins without tainting the core repository.
4. **Safety & Workspace Lint Discipline:** All pure-Rust modules (`clock`, `frame`, `pool`, `synthetic`, `cadence`, `queue`, `router`, `title`, `ffmpeg_cli`, `config`) MUST carry `#[forbid(unsafe_code)]`. Platform-specific FFI (`#[cfg(feature = "ffmpeg-ffi")]`, Windows COM/DXGI/Media Foundation, Linux `v4l2` `ioctl`) is isolated inside dedicated OS/FFI backend modules where every `unsafe` block carries an explicit `// SAFETY:` invariant comment. Every public type implements `std::fmt::Debug`.
5. **Migration from Bootstrap Skeleton:** `crates/openmix-video/src/lib.rs` currently contains a bootstrap `PixelFormat { Rgba8, Bgra8, Nv12 }` enum and the `pixel_formats_are_distinct` unit test. Room B shall retain `openmix_video::PixelFormat` at the crate root (extending it with the canonical broadcast variants in §2.2) so existing workspace imports and tests remain green.

### 0.2 Acyclic Crate Dependency Graph & Inter-Crate Contracts

Per `docs/ARCHITECTURE.md`, `openmix-video` depends **only** on `openmix-core`:

```text
openmix-app ──┬──> openmix-ui ─────────┬──> openmix-video ──────┐
              ├──> openmix-api ────────┤                        v
              │                        ├──> openmix-compositor ─┼──> openmix-core
              │                        └──> openmix-audio ──────┘
              └── (wires lock-free frame, audio & clock bridges across siblings)
```

`openmix-video` MUST NOT depend on `openmix-compositor` or `openmix-audio` (and neither depends on `openmix-video`). Sibling crates communicate strictly through:
1. **Canonical shared control-plane types owned by `openmix-core` (`SPEC-01`):**
   - `InputId`, `SlotNumber`, `FrameRate`, `ProductionSettings`, `InputKind`, `InputSourceConfig`, `TestPatternKind`, `ScreenCaptureTarget`, `StreamProtocol`, `PlaylistEntry`, `InputState`, `SourceHealth`, `PlaybackState`, `InputDynamicFields`, `MixId`, `AudioBusId`, `StreamStatus`, `OutputRoutingSource`, `CoreCommand`, `StudioSnapshot`, `StudioEvent`, `StudioEventKind`.
   - `openmix-video` imports these types directly from `openmix_core` and **never** redefines shadow copies.
2. **Zero-dependency bridge traits defined in `openmix-video::bridge` and wired by `openmix-app`:**
   - `AudioBridgeFactory` / `AudioIngestStream` (§2.5.1): wraps `openmix_audio::AudioInputProducer` (`SPEC-05` §7.1: `push_interleaved(&mut self, &[f32]) -> usize`, `available_frames`, `capacity_frames`, `sample_rate`, `channels`, `input_id`) so each demux/capture worker owns its dedicated lock-free SPSC producer directly with zero mutexes and without `openmix-video` importing `openmix-audio`.
   - `AudioBusTap` (§2.5.1): wraps `openmix_audio::AudioBusConsumer` (`SPEC-05` §7.1: `pop_stereo_interleaved(&mut self, &mut [f32]) -> usize`, `available_frames`, `bus`, `sample_rate`, `samples_read`, `dropped_frames`) so streaming, recording, and external sinks pull mixed `48_000 Hz` stereo interleaved `f32` PCM blocks from any `AudioBusId` (`Master`, `BusA`..`BusG`).
   - `ReferenceClock` (§2.5.1): matches `openmix_audio::AudioClock` (`SPEC-05` §7.3: `sample_rate`, `samples_processed`, `now_pts_us`, `output_latency_samples`) 1:1, with a built-in `MonotonicWallClock` fallback for audio-free unit tests and headless CI.
   - `CompositorFrameSink` & `CompositorOutputTap` (§1.2): zero-copy adapter boundary mapping `Arc<VideoFrame>` planes directly to `openmix_compositor::CompositorFrameView<'a>` (`SPEC-03` §2.1) and consuming tightly-packed `openmix_compositor::ReadbackFrame` buffers (`SPEC-03` §6.1) directly into `openmix-video`'s `OutputRouter`.
3. **UI & Control-Plane Command Alignment (`SPEC-06` §2.4 & Appendix A):**
   - `openmix-ui` dispatches `openmix_video::VideoCommand` via `UiBackend::dispatch_video(cmd: VideoCommand)` (specifically including `VideoCommand::RefreshDevices` and `VideoCommand::UpdateOutputConfig { config: OutputSinkConfig }`, §5.0), while transport start/stop commands (`CoreCommand::SetRecording`, `SetRecordingPaused`, `SetStreaming`, `SetIsoRecorder`, `SetIsoRecorderInputs`, `SetExternalOutput`) flow through `openmix-core` (`StudioSnapshot.outputs`) and are observed reactively by `VideoEngine`.
   - `openmix-video` reports runtime playback progress, audio stream presence, source health, and stream connection states back to `openmix-core` via a non-blocking `CoreCommandSender` (§6.1.1, `try_send`):
     - `CoreCommand::ReportInputPlayback { id, state, position_ms, duration_ms }` (throttled to `<= 15 Hz` per running time-based input, plus immediate dispatch on state transition `Paused | Running | Completed` so `StudioSnapshot` avoids high-frequency revision churn per `SPEC-01` §0 Invariant 4).
     - `CoreCommand::ReportInputAudioCapability { id, has_audio }` (emitted once on stream probe/open and whenever elementary streams change).
     - `CoreCommand::ReportSourceHealth { id, health }` (emitted on transitions among `Ready`, `Connecting`, `Buffering`, `Disconnected`, `Error(String)`).
     - `CoreCommand::ReportStreamStatus { channel, status }` (`channel: 1..=3`, `StreamStatus::{Stopped, Connecting, Live, Reconnecting { attempt }, Error(String)}`).

### 0.3 End-to-End Media Pipeline Dataflow

```mermaid
flowchart LR
    subgraph Ingest["openmix-video Ingest Workers (OS Threads)"]
        SYN["Synthetic Generators\n(SMPTE / Sweep / Color)"]
        FFI["FFmpeg 8 Media / Image /\nSequence / Playlist"]
        CAP["Capture Devices\n(Media Foundation / V4L2)"]
        SCR["Screen / Window\n(DXGI Duplication / WGC)"]
        NET["Network Ingest\n(SRT / RTMP / RTSP)"]
        TTL["Vector Title Rasterizer\n(SVG / Dynamic Fields)"]
    end

    POOL["FrameBufferPool\n(Pre-allocated 256B-aligned\nCPU Planes + GPU Handles)"]
    POOL -. "acquire / Drop return" .-> Ingest

    SYN & FFI & CAP & SCR & NET & TTL --> VQ["Per-Input Bounded FrameQueue\n(Live: cap 3 Drop-Oldest\nFile: cap 12 Backpressure)"]
    FFI & CAP & NET -- "Demuxed f32 PCM" --> AQ["AudioIngestStream\n(SPSC -> openmix-audio)"]

    VQ -- "poll_frame(master_pts)" --> COMP["openmix-compositor\n(wgpu Render Graph)"]
    COMP -- "Async Readback / Shared Tex\n(Program, Mix2..4, Multiview)" --> ROUTER["OutputRouter\n(openmix-video)"]
    VQ -- "Clean ISO Feed\n(Raw Frame or Packet Copy)" --> ISO["IsoRecorderSink\n(Per-Input MKV / fMP4)"]

    ATAP["AudioBusTap\n(Master / BusA..BusG SPSC)"] --> ROUTER
    CLK["MasterClock + ReferenceClock\n(Rational u128 Tick & AudioClock)"] --> COMP & ROUTER

    ROUTER --> STR1["Stream Channel 1\n(RTMP/RTMPS/SRT)"]
    ROUTER --> STR2["Stream Channel 2\n(RTMP/RTMPS/SRT)"]
    ROUTER --> STR3["Stream Channel 3\n(RTMP/RTMPS/SRT)"]
    ROUTER --> REC["Program Recorder\n(Crash-Safe MKV / fMP4 / MOV\n+ Optional Dual Record)"]
    ROUTER --> EXT["External / Virtual Cam\n(Shared-Mem / v4l2loopback / Plugin)"]
```

### 0.4 Crate Dependency Budget (`crates/openmix-video/Cargo.toml`)

- **Always-enabled portable dependencies (compile cleanly on bare `windows-latest` & `ubuntu-latest` CI with zero C headers):**
  - `openmix-core` (workspace path dependency)
  - `crossbeam-channel` — bounded MPSC/SPSC worker control & frame queues
  - `parking_lot` — fast non-poisoning mutexes strictly off the hot path (buffer pool slab return list, device cache, sink supervision)
  - `arc-swap` — lock-free telemetry (`VideoTelemetrySnapshot`) and device catalog publishing
  - `thiserror` — `VideoError` definitions
  - `tracing` — structured diagnostics (`warn!`, `info!`, `debug!`)
  - `serde` (features: `derive`) & `serde_json` — output sink profile persistence & FFprobe JSON metadata parsing
  - `image` (features: `png`, `jpeg`, `webp`, `bmp`, `tiff`) — pure-Rust still image & image-sequence decoding without requiring external binaries
  - `resvg` + `tiny-skia` — pure-Rust SVG/vector template and text rasterization for `InputKind::Title`
- **Platform-gated OS dependencies:**
  - `[target.'cfg(windows)'.dependencies]`: `windows` (Microsoft official Rust crate: `Win32_Media_MediaFoundation`, `Win32_Graphics_Dxgi`, `Win32_Graphics_Direct3D11`, `Graphics_Capture`)
  - `[target.'cfg(target_os = "linux")'.dependencies]`: `libc` (for pure `ioctl`-based `V4L2` mmap capture without requiring `libclang` bindgen in CI)
- **Opt-in Cargo feature flags (never required for default `cargo test --workspace`):**
  - `ffmpeg-ffi`: Enables in-process `libavformat` / `libavcodec` / `libavutil` / `libswscale` / `libswresample` bindings targeting FFmpeg 8 (`rsmpeg` or `ffmpeg-next`). Default builds use the zero-header `FfmpegCliBackend` (§3.3.1).

---

## 1. Zero-Allocation Frame Buffer Pool & Compositor Bridge

### 1.1 `FrameBufferPool` Architecture

Allocating multi-megabyte frame buffers per tick (`1920 * 1080 * 4 = 8.29 MiB` at `60 fps` = `497 MiB/s` per input) causes allocator fragmentation and page-fault jitter. `openmix-video` eliminates steady-state heap allocations via `FrameBufferPool`:

1. **Row Pitch Alignment (`ROW_PITCH_ALIGNMENT = 256`):**
   - Every plane's `stride_bytes` is rounded up to an integer multiple of **`256` bytes**:
     $$\text{stride\_bytes} = \left\lceil \frac{\text{min\_row\_bytes}}{256} \right\rceil \times 256$$
   - `256` bytes simultaneously satisfies `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` (`256`), AVX-512 (`64`), AVX2 (`32`), D3D11 staging pitch rules, and FFmpeg SIMD padding, enabling direct single-call `queue.write_texture` uploads in `openmix-compositor` without row-repacking copies!
2. **Bucketed Slab Recycling:**
   - Buffers are keyed by `BufferBucketKey { total_bytes: usize }` (quantized to exact frame allocation size for `(width, height, format)`, plus `64` trailing SIMD guard bytes).
   - `FrameBufferPool::acquire(width, height, format) -> Result<PooledFramePlanes, VideoError>` pops a pre-allocated buffer from the matching bucket free-list in $O(1)$ time, or allocates up to `max_pool_bytes` (default `512 MiB` shared or `24` frames per active high-res source).
   - When `Arc<FramePayload>` reaches strong-count `0` (after `openmix-compositor` uploads the frame or a newer frame displaces it in a live queue), `PooledFramePlanes::drop` returns the backing `Box<[u8]>` (aligned via a custom 256-byte aligned byte slab `AlignedBytes`) directly to its bucket free-list if the pool is still alive and below high-water capacity.
   - **Zero Steady-State Allocations:** After warm-up (first `capacity` frames of a source), `acquire` + `Drop` performs **zero** system heap allocations or deallocations.

```rust
use std::sync::Arc;

/// Mandatory row stride alignment in bytes (matches `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`).
pub const ROW_PITCH_ALIGNMENT: usize = 256;

/// Trailing padding bytes appended to every plane allocation for safe 64-byte SIMD loads.
pub const SIMD_PLANE_PADDING: usize = 64;

/// Computes 256-byte aligned row stride for a given unaligned byte width.
#[must_use]
pub const fn align_stride_256(min_row_bytes: usize) -> usize {
    (min_row_bytes + (ROW_PITCH_ALIGNMENT - 1)) & !(ROW_PITCH_ALIGNMENT - 1)
}

/// Metadata for a single planar or packed image plane inside a contiguous slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneLayout {
    pub offset_bytes: usize,
    pub stride_bytes: usize,
    pub width_samples: u32,
    pub height_rows: u32,
}

/// CPU-accessible pooled pixel memory for up to 3 image planes (e.g., Y, U, V).
/// Automatically recycles its backing allocation into `FrameBufferPool` on `Drop`.
#[derive(Debug)]
pub struct PooledFramePlanes {
    /* private: aligned backing buffer, [PlaneLayout; 3], plane_count: u8, Weak<PoolInner> */
}

impl PooledFramePlanes {
    #[must_use]
    pub fn plane_count(&self) -> usize;
    #[must_use]
    pub fn plane_layout(&self, index: usize) -> Option<PlaneLayout>;
    #[must_use]
    pub fn plane_bytes(&self, index: usize) -> Option<&[u8]>;
    pub fn plane_bytes_mut(&mut self, index: usize) -> Option<&mut [u8]>;
}
```

### 1.2 Lock-Free Compositor Handoff Traits (`openmix-video::bridge`, `SPEC-03` Aligned)

In `openmix-app`, thin zero-cost adapter structs bridge `openmix-video` and `openmix-compositor` (`SPEC-03` §2.1 & §6.1):
- **Ingest (`VideoFrame` $\rightarrow$ `CompositorFrameView<'a>`):** Each `PooledFramePlanes` plane (`offset_bytes`, `stride_bytes` `256`-byte aligned) borrows directly as `openmix_compositor::VideoPlaneRef<'a> { data, offset: layout.offset_bytes, stride: layout.stride_bytes }`, with `pts_ns = frame.pts.to_nanos().max(0) as u64`, `ColorSpace::{Bt709, Bt601, Bt2020, Srgb} -> ColorMatrix::{Bt709, Bt601, Bt2020, SrgbIdentity}`, and `ChromaLocation::{Left, Center} -> ChromaSiting::{CositedLeft, Centered}` — enabling direct `queue.write_texture` upload without touching `UploadScratchArena`!
- **Readback (`openmix_compositor::ReadbackFrame` $\rightarrow$ `CompositorOutputFrame`):** `SPEC-03` §6.1 harvests completed Program/Aux GPU renders asynchronously into `ReadbackFrame` (`ReadbackFormat::Nv12` `1.5 B/px` or `ReadbackFormat::Rgba8` `4.0 B/px` tightly packed in `Arc<[u8]>` with 256-byte row padding already stripped). Because `FfmpegCliBackend` (`-f rawvideo`) and packetized encoders expect tightly-packed rows, `CompositorOutputFrame::TightReadback` passes `Arc<[u8]>` straight to encoder stdin/planes with **zero** repacking copies!

```rust
use openmix_core::{FrameRate, InputId, OutputRoutingSource};
use std::sync::Arc;

/// Non-blocking frame delivery boundary from `openmix-video` to `openmix-compositor` (`SPEC-03` §2.1).
pub trait CompositorFrameSink: Send + Sync + std::fmt::Debug {
    /// Publishes the frame scheduled for the current/upcoming Master Clock tick.
    fn submit_input_frame(&self, input_id: InputId, frame: Arc<VideoFrame>);
    /// Notifies the compositor that an input was removed so its cached GPU texture slab can be recycled.
    fn clear_input(&self, input_id: InputId);
}

/// Composited frame harvested from `openmix-compositor` (`SPEC-03` §6.1 `ReadbackFrame` or pooled `VideoFrame`).
#[derive(Debug, Clone)]
pub enum CompositorOutputFrame {
    /// Zero-copy wrapper around `openmix_compositor::ReadbackFrame` (`Rgba8` or `Nv12` tightly packed `Arc<[u8]>`).
    TightReadback {
        tick_id: u64,
        pts_ns: u64,
        frame_rate: FrameRate,
        width: u32,
        height: u32,
        format: PixelFormat, // PixelFormat::Rgba8 or PixelFormat::Nv12
        colorimetry: Colorimetry,
        data: Arc<[u8]>,
    },
    /// Pooled 256-byte row-aligned frame (or GPU shared surface handle for direct hardware encode).
    Pooled(Arc<VideoFrame>),
}

/// Non-blocking consumer of composited output frames read back from `openmix-compositor` (`SPEC-03` §6.1).
pub trait CompositorOutputTap: Send + Sync + std::fmt::Debug {
    /// Polls the next harvested composited frame for a routing target (e.g. `Program` or `Mix(Mix2)`).
    fn try_recv_output(&self, source: OutputRoutingSource) -> Option<CompositorOutputFrame>;
}
```

---

## 2. Video Frame Descriptor, Master Production Clock & A/V Sync

### 2.1 Rational Timebase & Timestamps

Floating-point timestamps (`f64` seconds) suffer precision decay over 24/7 broadcast uptimes and accumulate drift at fractional NTSC rates (`30000/1001`, `60000/1001`). All timestamps in `openmix-video` use exact 64-bit rational arithmetic widened to `i128`/`u128` for intermediate products:

```rust
use openmix_core::FrameRate;
use serde::{Deserialize, Serialize};

/// Exact signed rational value (`num / den`, invariant `den > 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const ZERO: Self = Self { num: 0, den: 1 };
    pub const MICROSECOND_TB: Self = Self { num: 1, den: 1_000_000 };
    pub const NANOSECOND_TB: Self = Self { num: 1, den: 1_000_000_000 };
    pub const MPEG_TS_TB: Self = Self { num: 1, den: 90_000 };

    /// Constructs a reduced rational via Euclidean GCD; returns `None` if `den <= 0`.
    #[must_use]
    pub fn new(num: i64, den: i64) -> Option<Self>;

    /// Frame duration (`den / num` seconds) for a `FrameRate` (e.g. `60000/1001` -> `1001/60000`).
    #[must_use]
    pub const fn frame_period(fps: FrameRate) -> Self {
        Self {
            num: fps.den as i64,
            den: fps.num as i64,
        }
    }
}

/// Media presentation or decode timestamp expressed in an explicit rational timebase.
/// Actual time in seconds = `ticks * timebase.num / timebase.den`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RationalTimestamp {
    pub ticks: i64,
    pub timebase: Rational,
}

impl RationalTimestamp {
    #[must_use]
    pub const fn from_micros(us: i64) -> Self {
        Self { ticks: us, timebase: Rational::MICROSECOND_TB }
    }

    /// Exact integer rescaling to `target_tb` using `i128` round-half-to-even arithmetic:
    /// `round(ticks * src.num * dst.den / (src.den * dst.num))`.
    #[must_use]
    pub fn rescale(self, target_tb: Rational) -> Self;

    /// Converts timestamp to signed microseconds (`i64`).
    #[must_use]
    pub fn to_micros(self) -> i64 {
        self.rescale(Rational::MICROSECOND_TB).ticks
    }

    /// Converts timestamp to signed nanoseconds (`i128`).
    #[must_use]
    pub fn to_nanos(self) -> i128;
}
```

### 2.2 Pixel Formats, Colorimetry & Zero-Copy Payloads

`PixelFormat` extends the workspace bootstrap enum at `openmix_video::PixelFormat` and matches `openmix-compositor` (`SPEC-03` §2) 1:1:

```rust
/// Canonical uncompressed pixel memory layouts across `openmix-video` and `openmix-compositor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    /// Packed 8-bit R, G, B, A (`4` bytes/px, 1 plane).
    Rgba8,
    /// Packed 8-bit B, G, R, A (`4` bytes/px, 1 plane; native DXGI / WGC layout).
    Bgra8,
    /// Semi-planar 8-bit 4:2:0: Plane 0 = Y (`W x H`), Plane 1 = interleaved UV (`W x H/2`).
    /// Primary hardware decode/encode surface format (D3D11VA, NVDEC, QSV, VAAPI, AMF, NVENC).
    Nv12,
    /// Planar 8-bit 4:2:0 (`I420`): Plane 0 = Y (`W x H`), Plane 1 = U (`W/2 x H/2`), Plane 2 = V (`W/2 x H/2`).
    Yuv420p,
    /// Packed 8-bit 4:2:2 macro-pixel `U0 Y0 V0 Y1` (`2` bytes/px, 1 plane; SDI / capture cards).
    Uyvy,
    /// Packed 8-bit 4:2:2 macro-pixel `Y0 U0 Y1 V0` (`2` bytes/px, 1 plane; UVC / V4L2 webcams).
    Yuy2,
    /// Semi-planar 10-bit 4:2:0 in 16-bit little-endian words (MSB-aligned; HDR / 10-bit HEVC/ProRes bridge).
    P010Le,
}
```

**Dimension Alignment Rule (`SPEC-03` §2.1 Parity):** Let $C_w = \lceil W / 2 \rceil = (W + 1) / 2$ and $C_h = \lceil H / 2 \rceil = (H + 1) / 2$, matching `openmix-compositor` (`SPEC-03` §2.1) identically so odd-dimension decoded rasters never truncate edge pixels during upload. For **output encoders** using `4:2:0` (`H264` / `Hevc` / `Av1` in `Nv12` / `Yuv420p`), output target dimensions are validated/rounded down to even integers (`width & !1`, `height & !1`) because hardware codec ASICs mandate `2x2` macroblock alignment.

| `PixelFormat` | Planes | Plane 0 `(min_row_bytes, rows)` | Plane 1 `(min_row_bytes, rows)` | Plane 2 `(min_row_bytes, rows)` |
|---|---:|---|---|---|
| `Rgba8` / `Bgra8` | 1 | `(4 * W, H)` | — | — |
| `Nv12` | 2 | `(W, H)` | `(2 * C_w, C_h)` | — |
| `Yuv420p` | 3 | `(W, H)` | `(C_w, C_h)` | `(C_w, C_h)` |
| `Uyvy` / `Yuy2` | 1 | `(4 * C_w, H)` | — | — |
| `P010Le` | 2 | `(2 * W, H)` | `(4 * C_w, C_h)` | — |

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColorSpace {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
    Srgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColorRange {
    /// Broadcast studio swing: 8-bit Y in `16..=235`, Cb/Cr in `16..=240`.
    #[default]
    Limited,
    /// Full digital swing: 8-bit components in `0..=255` (default for `Rgba8`/`Bgra8`/`Srgb`).
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TransferCharacteristics {
    #[default]
    Bt709,
    Srgb,
    Linear,
    PqSt2084,
    HlgStdB67,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChromaLocation {
    #[default]
    Left,   // MPEG-2 / H.264 / HEVC standard
    Center, // JPEG / MPEG-1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Colorimetry {
    pub space: ColorSpace,
    pub range: ColorRange,
    pub transfer: TransferCharacteristics,
    pub chroma_location: ChromaLocation,
}

impl Colorimetry {
    pub const HD_BT709_LIMITED: Self = Self {
        space: ColorSpace::Bt709,
        range: ColorRange::Limited,
        transfer: TransferCharacteristics::Bt709,
        chroma_location: ChromaLocation::Left,
    };

    pub const SRGB_FULL: Self = Self {
        space: ColorSpace::Srgb,
        range: ColorRange::Full,
        transfer: TransferCharacteristics::Srgb,
        chroma_location: ChromaLocation::Center,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AlphaMode {
    #[default]
    Opaque,
    Straight,
    Premultiplied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FieldOrder {
    #[default]
    Progressive,
    TopFieldFirst,
    BottomFieldFirst,
}
```

**Deinterlacing Policy:** Interlaced sources (`TopFieldFirst` / `BottomFieldFirst`, e.g., `1080i50` or `1080i59.94` SDI/MPEG-2 capture) are deinterlaced at ingest before entering `openmix-compositor` (`yadif=mode=send_field` / `bwdif` in FFmpeg or hardware processor bob/motion-adaptive deinterlace to double-rate `50p`/`59.94p`), stamping outgoing `VideoFrame.field_order = FieldOrder::Progressive`.

### 2.3 `VideoFrame` & `FramePayload`

```rust
use openmix_core::InputId;
use std::sync::Arc;
use std::time::Instant;

/// RAII lifecycle guard keeping an underlying OS GPU texture/FD alive until all `VideoFrame` clones drop.
pub trait GpuSurfaceLease: Send + Sync + std::fmt::Debug {}

/// Optional OS/GPU zero-copy surface descriptor paired with an RAII lease guard.
/// Note: Intentionally `Clone` (via `Arc<dyn GpuSurfaceLease>`) and NOT `Copy` so raw OS handles
/// (`HANDLE` / DMA-BUF `RawFd`) cannot outlive their owning resource or suffer use-after-close.
#[derive(Debug, Clone)]
pub enum GpuSurfaceHandle {
    /// Windows DXGI shared NT handle (`IDXGIResource1::CreateSharedHandle`) + D3D11 texture array subresource.
    DxgiSharedHandle {
        nt_handle: usize,
        array_slice: u32,
        keyed_mutex: bool,
        lease: Arc<dyn GpuSurfaceLease>,
    },
    /// Linux DMA-BUF file descriptor + DRM format modifier for Vulkan/VAAPI import.
    DmaBuf {
        fd: i32,
        drm_fourcc: u32,
        modifier: u64,
        offset: u32,
        pitch: u32,
        lease: Arc<dyn GpuSurfaceLease>,
    },
}

/// Backing pixel storage for a `VideoFrame`.
#[derive(Debug)]
pub enum FramePayload {
    /// Pre-allocated, 256-byte row-aligned CPU planes recycled into `FrameBufferPool` on drop.
    Cpu(PooledFramePlanes),
    /// Zero-copy GPU surface handle with an optional pre-mapped CPU fallback buffer.
    /// Contract: If `cpu_fallback` is `None` and a downstream consumer lacks matching GPU device
    /// affinity, the producer's surface-download adapter MUST materialize `Cpu` before crossing
    /// process or software-encoder boundaries.
    Gpu {
        handle: GpuSurfaceHandle,
        cpu_fallback: Option<PooledFramePlanes>,
    },
}

/// Immutable, reference-counted video frame descriptor passed zero-copy across queues,
/// compositor upload, and multi-sink encoding pipelines.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    /// Strictly increasing per-source sequence number (`0, 1, 2, ...`).
    pub sequence: u64,
    /// Owning input (`None` for composited Program / Mix / Multiview output frames).
    pub source_id: Option<InputId>,
    /// Presentation timestamp in source/production rational timebase.
    pub pts: RationalTimestamp,
    /// Optional decode timestamp (present when B-frame reordering applies prior to decode).
    pub dts: Option<RationalTimestamp>,
    /// Nominal display duration of this frame.
    pub duration: Rational,
    /// Monotonic host instant when the frame entered OpenMix.
    pub capture_instant: Instant,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub colorimetry: Colorimetry,
    pub alpha: AlphaMode,
    pub field_order: FieldOrder,
    pub payload: Arc<FramePayload>,
}
```

### 2.4 Master Production Clock (`MasterClock`) & Broadcast Frame Rates

`MasterClock` drives the entire video switcher, `openmix-compositor` tick loop, `openmix-core` `StudioEngine::tick(dt)`, and output encoder pacing. It supports all **8 canonical broadcast frame rates** (plus arbitrary valid `FrameRate { num, den }` from `ProductionSettings`):

| Broadcast Standard | `FrameRate { num, den }` | Exact Frame Period | Exact Period (ns) | Cumulative Drift @ 100k Ticks |
|---|---|---|---|---|
| **23.976p** (Film NTSC) | `24_000 / 1_001` | `1_001 / 24_000 s` | `41_708_333.333... ns` | `< 1 ns` (`u128` exact) |
| **24p** (True Cinema) | `24 / 1` | `1 / 24 s` | `41_666_666.666... ns` | `< 1 ns` (`u128` exact) |
| **25p** (PAL / EBU SD/HD) | `25 / 1` | `1 / 25 s` | `40_000_000 ns` | `0 ns` |
| **29.97p** (NTSC) | `30_000 / 1_001` | `1_001 / 30_000 s` | `33_366_666.666... ns` | `< 1 ns` (`u128` exact) |
| **30p** | `30 / 1` | `1 / 30 s` | `33_333_333.333... ns` | `< 1 ns` (`u128` exact) |
| **50p** (PAL / EBU Progressive) | `50 / 1` | `1 / 50 s` | `20_000_000 ns` | `0 ns` |
| **59.94p** (ATSC / Broadcast HD) | `60_000 / 1_001` | `1_001 / 60_000 s` | `16_683_333.333... ns` | `< 1 ns` (`u128` exact) |
| **60p** (Default OpenMix) | `60 / 1` | `1 / 60 s` | `16_666_666.666... ns` | `< 1 ns` (`u128` exact) |

#### Zero-Drift Integer Deadline Formula

`MasterClock` NEVER computes `deadline += frame_duration_ns` incrementally (which would lose `0.333... ns` every tick and drift `1.2 ms/hour` at `59.94` or `60` fps). Instead, every tick `k: u64` computes its absolute nanosecond offset from `epoch: Instant` directly via `u128` integer division:

$$t_{\text{ns}}(k) = \left\lfloor \frac{k \cdot 1\,000\,000\,000 \cdot \text{den} + (\text{num} / 2)}{\text{num}} \right\rfloor$$

And exact tick `dt_us` passed to `openmix-core` (`CoreCommand::Tick { dt_us }`) is computed via telescoping difference `us(k) - us(k - 1)` where `us(k) = (k as u128 * 1_000_000 * den as u128) / num as u128`, guaranteeing that `sum_{j=1..k} dt_us(j) == us(k)` with **zero rounding drift over infinite uptime**!

```rust
use openmix_core::FrameRate;
use std::time::{Duration, Instant};

/// Canonical broadcast frame-rate constants matching `openmix_core::FrameRate`.
pub mod frame_rates {
    use openmix_core::FrameRate;
    pub const FPS_23_976: FrameRate = FrameRate { num: 24_000, den: 1_001 };
    pub const FPS_24: FrameRate     = FrameRate { num: 24,     den: 1 };
    pub const FPS_25: FrameRate     = FrameRate { num: 25,     den: 1 };
    pub const FPS_29_97: FrameRate  = FrameRate { num: 30_000, den: 1_001 };
    pub const FPS_30: FrameRate     = FrameRate { num: 30,     den: 1 };
    pub const FPS_50: FrameRate     = FrameRate { num: 50,     den: 1 };
    pub const FPS_59_94: FrameRate  = FrameRate { num: 60_000, den: 1_001 };
    pub const FPS_60: FrameRate     = FrameRate { num: 60,     den: 1 };

    pub const ALL_BROADCAST: [FrameRate; 8] = [
        FPS_23_976, FPS_24, FPS_25, FPS_29_97, FPS_30, FPS_50, FPS_59_94, FPS_60,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockMode {
    /// Real-time production pacing using hybrid OS sleep + sub-1.5ms spin-wait (`std::hint::spin_loop`).
    RealTime,
    /// Deterministic headless stepping for CI tests (`advance_tick()` returns immediately with zero sleep).
    ManualStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockTick {
    pub tick_index: u64,
    /// Exact rational PTS `{ ticks: tick_index as i64 * den as i64, timebase: 1 / num }`.
    pub pts: RationalTimestamp,
    /// Exact telescoping microsecond delta since previous tick (`sum(dt_us) == pts_us`).
    pub dt_us: u64,
    /// Number of production ticks missed if the render loop stalled by `>= 2` periods.
    pub missed_ticks: u64,
}

#[derive(Debug)]
pub struct MasterClock {
    /* epoch: Instant, frame_rate: FrameRate, tick_index: u64, last_us: u64, mode: ClockMode */
}

impl MasterClock {
    #[must_use]
    pub fn new(frame_rate: FrameRate, mode: ClockMode) -> Self;
    #[must_use]
    pub fn frame_rate(&self) -> FrameRate;
    #[must_use]
    pub fn current_tick(&self) -> u64;
    /// Exact nanosecond offset from epoch for arbitrary `tick_index`.
    #[must_use]
    pub fn tick_offset_ns(&self, tick_index: u64) -> u64;
    /// Waits until the next frame deadline (in `RealTime` mode) or steps immediately (`ManualStep`).
    /// If real-time execution falls behind by `>= 2` frame periods, jumps forward to the current
    /// wall-clock tick and reports `missed_ticks` instead of bursting catch-up frames.
    pub fn wait_next_tick(&mut self) -> ClockTick;
}
```

**Precision Pacing Loop (`ClockMode::RealTime`):**
- On Windows, `VideoEngine::start` requests `timeBeginPeriod(1)` (or uses Windows 10 1803+ high-resolution waitable timer `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) on the clock thread, sleeping via OS timer until `deadline - 1.2 ms` and finishing the final `< 1.2 ms` via `std::hint::spin_loop()` so tick jitter stays `< 150 µs`.

#### 2.4.1 Per-Input Cadence, Frame Duplication & Drop Policy (`FramePacer`)

Inputs rarely run at the exact same rate or phase as `MasterClock` (e.g., `23.976` cinema clip, `25` fps PAL stream, or `30` fps webcam inside a `59.94` or `60` fps production):

1. **Presentation Window Matching:** Each Master tick `k` defines presentation target `T_k = tick.pts.to_micros()` and half-period tolerance `H = period_us / 2`.
2. **Pull & Cadence Rule (`FramePacer::select_frame`):**
   - Inspect queued frames at the head of the input's `FrameQueue` (`f_0, f_1, ...`):
   - **Drop Overrun Frames:** While a *subsequent* frame `f_1` exists and `f_1.pts_us <= T_k + J` (where phase jitter tolerance `J = min(2_000 µs, period_us / 4)`), discard `f_0` (`stats.frames_dropped_cadence += 1`) and advance to `f_1`. For `60 -> 30 fps`, this deterministically drops every alternate frame (`0, 2, 4, ...`).
   - **Present New Frame:** If `f_0.pts_us <= T_k + H`, pop and latch `f_0` as `active_frame` (`stats.frames_presented += 1`).
   - **Hold / Duplicate on Underrun or Lower-FPS Cadence:** If queue is empty or `f_0.pts_us > T_k + H`:
     - Re-present latched `active_frame` (`Arc::clone`, zero copy!).
     - If the hold is expected fractional cadence (`source_fps < master_fps`, e.g., `24 -> 60` produces exact **3:2 pulldown** `3, 2, 3, 2` ticks per source frame; `30 -> 60` produces exact **2:2 cadence** `2, 2, 2, 2`), increment `stats.frames_repeated_cadence += 1`.
     - If the queue was empty past `active_frame.pts_us + active_frame.duration_us + H`, increment `stats.frames_starved += 1` (underrun hold).
3. **Disconnect Policy (`OnDisconnectBehavior`):**
   - Configurable per live source (`HoldLastFrame` default for live cameras/SRT so brief cable/network glitches never flash black on-air; optional `OutputBlack` or `OutputTransparent`):
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
   pub enum OnDisconnectBehavior {
       /// Repeat the last decoded valid frame while reconnecting (broadcast default).
       #[default]
       HoldLastFrame,
       /// Emit an opaque black frame (`[0, 0, 0, 255]`).
       OutputBlack,
       /// Emit a premultiplied transparent frame (`[0, 0, 0, 0]`).
       OutputTransparent,
   }
   ```

### 2.5 A/V Synchronization Contract with `openmix-audio` (`SPEC-05`)

#### 2.5.1 Audio Clock & Lock-Free SPSC Bridge Traits (`SPEC-05` R2 1:1 Alignment)

Per `SPEC-05` §7.1 & §7.3, `openmix-audio` exposes single-owner lock-free SPSC handles (`AudioInputProducer`, `AudioBusConsumer`) and `AudioClock`. `openmix-video` mirrors their exact `&mut self` SPSC method signatures so `openmix-app`'s bridge impls are zero-cost, zero-mutex, zero-allocation newtypes:

```rust
use openmix_core::{AudioBusId, InputId};

/// Read-only view of the master audio sample clock (`openmix_audio::AudioClock` in `SPEC-05` §7.3).
pub trait ReferenceClock: Send + Sync + std::fmt::Debug {
    fn sample_rate(&self) -> u32;
    fn samples_processed(&self) -> u64;
    fn now_pts_us(&self) -> i64;
    fn output_latency_samples(&self) -> u32;
}

/// Single-producer SPSC handle owned exclusively by one input's decode/capture thread
/// (1:1 wrapper over `openmix_audio::AudioInputProducer` in `SPEC-05` §7.1).
pub trait AudioIngestStream: Send + std::fmt::Debug {
    /// Pushes as many complete interleaved frames (`samples.len() / channels()`) as fit without blocking.
    /// Returns the number of **frames** written. `openmix-audio` performs ASRC + PI drift compensation.
    fn push_interleaved(&mut self, samples: &[f32]) -> usize;
    fn available_frames(&self) -> usize;
    fn capacity_frames(&self) -> usize;
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u8;
    fn input_id(&self) -> InputId;
}

/// Single-consumer SPSC handle owned exclusively by one output encoder/muxer thread
/// (1:1 wrapper over `openmix_audio::AudioBusConsumer` in `SPEC-05` §7.1).
pub trait AudioBusTap: Send + std::fmt::Debug {
    /// Pops up to `dst.len() / 2` stereo interleaved frames (`[L0, R0, L1, R1, ...]`) without blocking.
    /// Returns the number of stereo **frames** written into `dst`. Zero heap allocation!
    fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize;
    fn available_frames(&self) -> usize;
    fn bus(&self) -> AudioBusId;
    fn sample_rate(&self) -> u32;
    /// Cumulative stereo frames read by this tap (exact rational PTS = `samples_read / sample_rate`).
    fn samples_read(&self) -> u64;
    /// Cumulative stereo frames dropped by the RT thread if this consumer ever lagged behind ring capacity.
    fn dropped_frames(&self) -> u64;
}

/// Factory injected by `openmix-app` allowing `VideoEngine` to attach SPSC audio streams on demand.
pub trait AudioBridgeFactory: Send + Sync + std::fmt::Debug {
    /// Allocates/attaches an `AudioInputProducer` for `input_id` at `(source_sample_rate, channels)`.
    fn attach_input_ingest(
        &self,
        input_id: InputId,
        source_sample_rate: u32,
        channels: u8,
    ) -> Option<Box<dyn AudioIngestStream>>;

    /// Allocates/attaches an `AudioBusConsumer` tap (`up to MAX_SINKS_PER_BUS = 4` in `SPEC-05` §2.4) for `bus`.
    fn attach_bus_tap(&self, bus: AudioBusId) -> Option<Box<dyn AudioBusTap>>;
}
```

#### 2.5.2 Lip-Sync Alignment Rules (`AvSyncController`)

1. **Shared Session Epoch:** When `openmix-app` starts the studio runtime, `MasterClock` and `AudioClock` capture a shared monotonic anchor (`epoch_instant`). Output muxers stamp audio packets from `start_sample_offset` (`RationalTimestamp { ticks: start_sample_offset as i64, timebase: 1 / sample_rate }`) and video frames from `ReferenceClock::now_pts_us()`, keeping output stream/recording A/V alignment within **`±10 ms`** (well inside ITU-R BT.1359's `+45 ms / -125 ms` broadcast window).
2. **File & Network Ingest A/V Correlation (`AvSyncZone`):**
   - For demuxed A/V sources (`VideoFile`, `Playlist`, `NetworkStream`), each video frame's stream `pts_us` is compared against the stream `audio_pts_us` currently playing through `AudioIngestStream` (compensated by `AudioClock::output_latency_samples()`):
     $$\Delta_{\text{av}} = \text{pts}_{\text{video,us}} - \text{pts}_{\text{audio,us}}$$
   - **Zone 1 — Deadband (`|\Delta_av| <= 15_000 µs` / `±15 ms`):** Normal cadence presentation; zero corrective frame drops or repeats.
   - **Zone 2 — Soft Slew (`15 ms < |\Delta_av| <= 250 ms`):**
     - For **Live sources** (`CaptureDevice`, `NetworkStream`): `openmix-audio`'s PI buffer-fill ASRC controller (`±0.25%` max rate trim per `SPEC-05` §7.2) absorbs oscillator drift continuously; if video lags past `-40 ms`, `FramePacer` drops 1 late video frame; if video leads past `+40 ms`, `FramePacer` holds 1 frame.
     - For **File playback** (`VideoFile`, `Playlist`): `AudioClock` is master! The video `FramePacer` compares `video_pts_us` directly against `clip_origin_audio_us + elapsed_audio_us * playback_rate`, naturally holding or advancing video frames to stay phase-locked to the decoded audio track.
   - **Zone 3 — Hard Resync (`|\Delta_av| > 250_000 µs` / `> 250 ms`, e.g., stream discontinuity, MPEG-TS PCR wrap, or seek):** Flush both video `FrameQueue` and audio decode staging buffer, re-anchor `stream_pts_origin_us` to the next incoming keyframe + audio packet pair (`5 ms` click-free audio fade handled by `openmix-audio` underrun/overrun ramp), and increment `stats.av_resync_events`.
3. **User Audio Delay Separation:** Manual per-input lip-sync delay (`InputAudioState::delay_ms` `0..=500 ms`, `CoreCommand::SetInputAudioDelay`) is applied downstream inside `openmix-audio`'s per-strip delay line (`SPEC-05` §4.4) and does **not** perturb `AvSyncController`'s transport demux offset.

---

## 3. Input Source Trait (`VideoSource`) & Decoders

### 3.1 Unified `VideoSource` Trait & Lifecycle

Every visual or A/V `InputSourceConfig` variant (`SPEC-01` §1.3) maps deterministically to a `VideoSource` implementation managed by `VideoEngine` (except pure- compositing meta-inputs `InputKind::Virtual` and `InputKind::Mix`, which `openmix-compositor` resolves directly on the GPU without spawning duplicate decoders, and `InputKind::AudioDevice`, which `openmix-audio` captures directly):

| `openmix_core::InputKind` | `openmix-video` Implementation | Threading Model | Queue Policy |
|---|---|---|---|
| `Blank` | `BlankSource` | Inline zero-cost (1 cached transparent/black frame) | Static (`1` frame) |
| `Color` | `SolidColorSource` | Inline on-change (re-fills 1 pooled frame on `Color` change) | Static (`1` frame) |
| `TestPattern` | `TestPatternSource` | Inline if `animated == false`; lightweight generator worker if `animated == true` | Static / Paced (`cap = 4`) |
| `Image` | `StillImageSource` (`image` crate) | One-shot background load -> cached `Arc<VideoFrame>` | Static (`1` frame) |
| `ImageSequence` | `ImageSequenceSource` (`image` / FFmpeg) | Dedicated decode worker (`openmix-vid-seq-<slot>`) | Backpressure (`cap = 12`) |
| `VideoFile` | `MediaFileSource` (FFmpeg 8) | Dedicated decode worker (`openmix-vid-dec-<slot>`) | Backpressure (`cap = 12`) |
| `AudioFile` | `AudioOnlyFileSource` (FFmpeg 8) | Dedicated audio decode worker (`openmix-aud-dec-<slot>`) | Audio SPSC backpressure |
| `Playlist` | `PlaylistSource` (wraps `MediaFileSource` / `StillImageSource`) | Dedicated decode worker with pre-roll next-item open | Backpressure (`cap = 12`) |
| `CaptureDevice` | `CaptureDeviceSource` (MF / V4L2 / Mock) | Dedicated capture worker (`openmix-vid-cap-<slot>`) | **Drop-Oldest** (`cap = 3`) |
| `ScreenCapture` | `ScreenCaptureSource` (DXGI / WGC / X11-PipeWire / Mock) | Dedicated capture worker (`openmix-vid-scr-<slot>`) | **Drop-Oldest** (`cap = 3`) |
| `NetworkStream` | `NetworkStreamSource` (FFmpeg 8 SRT/RTMP/RTSP/HLS + Plugin) | Dedicated ingest worker (`openmix-vid-net-<slot>`) | **Drop-Oldest** (`cap = 4`) |
| `Title` | `TitleSource` (`resvg` + `tiny-skia`) | On-dirty worker rasterizer (`openmix-vid-ttl-<slot>`) | Latest-frame (`cap = 2`) |
| `AudioDevice` | *(Handled by `openmix-audio` `SPEC-05`)* | No `VideoSource` spawned | — |
| `Virtual` / `Mix` | *(Handled by `openmix-compositor` `SPEC-03`)* | No `VideoSource` spawned | — |

```rust
use openmix_core::{
    FrameRate, InputDynamicFields, InputId, InputState, SourceHealth,
};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceCapabilities {
    pub is_live: bool,
    pub seekable: bool,
    pub has_video: bool,
    pub has_audio: bool,
    pub supports_variable_rate: bool,
    pub is_playlist: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeekMode {
    /// Fast seek to nearest preceding IDR/keyframe (`< 25 ms` typical).
    Keyframe,
    /// Seek to preceding keyframe and decode forward silently to exact target PTS.
    Exact,
}

/// Transport and dynamic mutation commands sent to an active `VideoSource`.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceControl {
    Play,
    Pause,
    Restart,
    Seek { position_ms: u64, mode: SeekMode },
    SetLoop(bool),
    SetPlaybackRate(f32), // clamped 0.1..=4.0
    SetMarkPoints { mark_in_ms: Option<u64>, mark_out_ms: Option<u64> },
    SelectPlaylistIndex(usize),
    UpdateColor([u8; 4]),
    UpdateDynamicFields(InputDynamicFields),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourceTelemetry {
    pub health: SourceHealth,
    pub state: InputState,
    pub width: u32,
    pub height: u32,
    pub nominal_fps: Option<FrameRate>,
    pub codec_name: Option<String>,
    pub hw_decoder: Option<HwDecoderKind>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub frames_decoded: u64,
    pub frames_presented: u64,
    pub frames_repeated_cadence: u64,
    pub frames_dropped_queue: u64,
    pub frames_dropped_cadence: u64,
    pub frames_starved: u64,
    pub av_resync_events: u64,
    pub network_rtt_ms: Option<f32>,
    pub network_bitrate_kbps: Option<u32>,
    pub network_packet_loss_pct: Option<f32>,
}

/// Trait implemented by all video / A/V input providers inside `openmix-video`.
pub trait VideoSource: Send + std::fmt::Debug {
    fn id(&self) -> InputId;
    fn capabilities(&self) -> SourceCapabilities;
    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError>;
    /// Non-blocking frame pull invoked once per Master Clock tick on the coordinator thread.
    /// Applies `FramePacer` cadence/drop/hold logic and returns the `VideoFrame` for `tick`.
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>>;
    fn telemetry(&self) -> SourceTelemetry;
    fn shutdown(&mut self);
}
```

### 3.2 Synthetic Generators (Built-In, Zero External Dependencies, Deterministic CI)

Synthetic generators are 100% pure safe Rust, require zero external binaries or GPUs, and produce bit-exact deterministic frames as pure functions of `(width, height, tick_index, config)`:

1. **`BlankSource` (`InputSourceConfig::Blank`):**
   - Produces a single cached `Rgba8` frame filled with `[0, 0, 0, 0]` (`AlphaMode::Premultiplied`), allowing downstream compositing to treat `Blank` as transparent black.
2. **`SolidColorSource` (`InputSourceConfig::Color { rgba }`):**
   - Initial RGBA color comes from `InputSourceConfig::Color { rgba }`; live runtime color overrides read `InputRecord.dynamic_fields.color.get("color")` (`InputDynamicFields.color` in `SPEC-01` §1.5), mutated via `CoreCommand::SetInputColorField { id, field_name: "color".into(), rgba }` and forwarded to `SolidColorSource` as `SourceControl::UpdateColor(rgba)`. Fills a pooled `Rgba8` frame (`Colorimetry::SRGB_FULL`) with premultiplied `[r*a/255, g*a/255, b*a/255, a]` (or `AlphaMode::Opaque` when `a == 255`).
3. **`TestPatternSource` (`InputSourceConfig::TestPattern { pattern, animated }`):**
   - Implements all 5 `openmix_core::TestPatternKind` variants (`SPEC-01` §1.3):
     - **`TestPatternKind::SmpteBars` (SMPTE RP 219-1:2002 HD Color Bars):**
       - Vertical regions:
         - Top `67%` (`0 <= y < 12 * H / 18` or `2/3 H`): **7 equal-width 75% intensity color bars** in standard order: **75% Gray (White), Yellow, Cyan, Green, Magenta, Red, Blue**.
           - Exact 8-bit full-range sRGB (`Rgba8`) code values (`75% = 191`):
             - Gray: `[191, 191, 191, 255]`
             - Yellow: `[191, 191, 0, 255]`
             - Cyan: `[0, 191, 191, 255]`
             - Green: `[0, 191, 0, 255]`
             - Magenta: `[191, 0, 191, 255]`
             - Red: `[191, 0, 0, 255]`
             - Blue: `[0, 0, 191, 255]`
           - (When requested in `PixelFormat::Nv12` / `Yuv420p` BT.709 `ColorRange::Limited`, uses exact ITU-R BT.709-6 studio-swing `YCbCr` code values: 75% Gray `(180, 128, 128)`, Yellow `(168, 44, 136)`, Cyan `(145, 147, 44)`, Green `(133, 63, 52)`, Magenta `(63, 193, 204)`, Red `(51, 109, 212)`, Blue `(28, 212, 120)`.)
         - Middle `8%` (`2/3 H <= y < 3/4 H`): Reverse castellated sub-bars (`Blue, Black, Magenta, Black, Cyan, Black, 75% Gray`).
         - Bottom `25%` (`3/4 H <= y < H`): Sub-black / Reference White / **PLUGE** (`-I`, `100% White [255,255,255]`, `+Q`, `0% Black [0,0,0]`, PLUGE `-2% / 0% / +2% / +4%` black level calibration strips, `0% Black`).
     - **`TestPatternKind::ColorBars75`:** Full-height 8-column 75% EBU color bars (`White 100%, Yellow 75%, Cyan 75%, Green 75%, Magenta 75%, Red 75%, Blue 75%, Black 0%`).
     - **`TestPatternKind::Checkerboard`:** `64x64 px` alternating dark/mid charcoal `[36, 36, 40, 255]` and `[72, 72, 80, 255]` squares (shifts by `(tick_index * 2) % 128` px horizontally when `animated == true`).
     - **`TestPatternKind::Grid`:** Broadcast alignment crosshatch (`64 px` minor lines, center crosshair, `90%` Action-Safe and `80%` Title-Safe rectangles, aspect circle).
     - **`TestPatternKind::MovingSweep` (Deterministic CI Frame-Stamp & A/V Sync Clapper):**
       - Background gradient + diagonal sweeping bar at horizontal X position `sweep_x = ((tick_index * 8) % width as u64) as u32` (`16 px` wide high-contrast white `[255, 255, 255, 255]`).
       - **Machine-Readable Binary Frame Stamp:** Top-left row band `y in 0..8`, `x in 0..256` encodes the 32-bit `tick_index as u32` as **32 crisp `8x8 px` blocks** (bit `b` from MSB `31` down to `0` at `x = (31 - b) * 8`: bit `1` = `[255, 255, 255, 255]`, bit `0` = `[0, 0, 0, 255]`). Because `8x8` aligns with H.264/HEVC DCT macroblocks and 4:2:0 chroma pairs, the binary frame number survives lossy `NV12` / H.264 encode-decode roundtrips and lets CI tests recover the exact `tick_index` from decoded pixels with simple luminance thresholding (`Y > 128`)!
       - **Synthetic Reference Tone & A/V Clapper Audio:** When `animated == true`, `TestPatternSource` optionally synthesizes a deterministic `48_000 Hz` stereo `-20.0 dBFS` (`amplitude = 0.1`) `1_000 Hz` sine wave (`SmpteBars`), or a `1_000 Hz` `20 ms` audio clapper pip on every `tick_index % fps == 0` coinciding with a full-border white flash (`MovingSweep`), enabling automated end-to-end A/V lip-sync measurement in CI!

### 3.3 Media File, Playlist, Image & Image Sequence Inputs (FFmpeg 8 Dual-Backend Strategy)

#### 3.3.1 Dual-Tier `FfmpegBackend` Architecture (Windows + Linux CI Guaranteed)

Note that `.github/workflows/ci.yml` executes bare `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` on `windows-latest` and `ubuntu-latest` **without** requiring `libavcodec-dev`, `libclang`, `pkg-config`, or `vcpkg`. To make `openmix-video` always buildable out-of-the-box while taking full advantage of FFmpeg 8 (`8.x` primary, compatible with `6.1+` / `7.x` distro packages):

1. **Tier 1 — Default Zero-Header Subprocess Pipe Backend (`FfmpegCliBackend`, always compiled):**
   - Discovers `ffmpeg` and `ffprobe` binaries via: (a) explicit `FfmpegPaths` config, (b) `OPENMIX_FFMPEG_PATH` / `OPENMIX_FFPROBE_PATH` env vars, (c) sibling `ffmpeg/` bundle directory next to the OpenMix executable, (d) OS `PATH`.
   - **Probing:** Runs `ffprobe -v quiet -print_format json -show_format -show_streams <input>` once on source open with a `5 s` timeout to extract exact resolution, `r_frame_rate` / `avg_frame_rate`, pixel format, color space/range, duration, and audio stream channels/sample rate.
   - **Video + Audio Demux/Decode Pipe:**
     - Video pipe: spawns `ffmpeg -hide_banner -loglevel error [-hwaccel auto] [-ss <seek>] -i <src> -f rawvideo -pix_fmt <nv12|rgba> pipe:1` reading exact frame-sized byte chunks directly into `FrameBufferPool` planes (unpacking unpadded rows into 256-byte aligned plane strides in a single pass with zero intermediate heap allocation).
     - Paired audio: either decoded concurrently into a second OS pipe / local named pipe (`\\.\pipe\openmix-aud-<uuid>` on Windows, anonymous fd pipe on Unix) as `f32le` `48000 Hz`, or via lightweight packet framing (`nut` / `matroska` / OpenMix TLV chunked pipe header `{ stream_kind: u8, pts_us: i64, byte_len: u32 }` via custom tiny mux or dual pipe) so video PTS and audio samples stay 100% locked! *(Normative choice for `FfmpegCliBackend`: **dual pipe** — `stdout` (`fd 1`) for raw video frames + named/anonymous OS pipe for raw `f32le` audio, anchored to probed `start_time` and exact frame/sample counters, avoiding container remux overhead.)*
   - **Graceful Absence Behavior:** If `ffmpeg` is not installed on a developer/CI machine, `FfmpegCliBackend::probe()` returns `Err(VideoError::BackendUnavailable { backend: "ffmpeg-cli", reason })` cleanly without panicking; synthetic, clock, pool, cadence, router, and mock-backend tests execute unconditionally, while `@ffmpeg` integration tests auto-run whenever `ffmpeg` is present on `PATH` (standard on GitHub `ubuntu-latest` and `windows-latest` runners, or installed in 1 line in CI).
2. **Tier 2 — Opt-In In-Process Native Libav FFI Backend (`#[cfg(feature = "ffmpeg-ffi")]`):**
   - Implements the exact same internal `MediaDemuxDecoder` and `MediaMuxEncoder` traits using FFmpeg 8 C libraries (`libavutil >= 60`, `libavcodec >= 62`, `libavformat >= 62`, `libswscale`, `libswresample`).
   - Provides sub-millisecond `av_seek_frame` keyframe + exact-PTS scrubbing without process respawn, direct `AVHWDeviceContext` (`AV_HWDEVICE_TYPE_D3D11VA` / `CUDA` / `VAAPI` / `QSV`) GPU texture extraction into `GpuSurfaceHandle`, and zero-copy compressed `AVPacket` passthrough for **ISO Recorder** stream-copy (`§5.3.2`).

#### 3.3.2 Supported Container & Codec Matrix

| Category | Formats / Codecs | Alpha Channel Support |
|---|---|---|
| **Containers** | `.mp4`, `.mov`, `.mkv`, `.webm`, `.mxf`, `.ts` / `.m2ts`, `.avi`, `.flv` | Yes (in `.mov`, `.mkv`, `.webm`) |
| **Video Codecs** | H.264 / AVC, H.265 / HEVC, AV1 (`dav1d` / HW), VP9, Apple ProRes (`422` / `4444`), Avid DNxHD / DNxHR, MPEG-2, MJPEG | ProRes 4444, VP9+alpha, PNG-in-MOV -> decoded as `Rgba8` (`AlphaMode::Straight` -> converted/tagged for compositor) |
| **Audio Codecs** | PCM (`s16le`/`s24le`/`f32le`), AAC-LC / HE-AAC, Opus, MP3, FLAC, Vorbis, AC-3 / E-AC-3 | Up to `16` channels forwarded to `AudioIngestStream` |
| **Still Images & Sequences** | `.png`, `.jpg`/`.jpeg`, `.webp`, `.tiff`, `.bmp` (decoded natively via pure-Rust `image` crate!) | 8-bit/16-bit PNG, WebP, TIFF alpha preserved (`Rgba8`) |

#### 3.3.3 Transport Semantics (`VideoFile`, `AudioFile`, `Image`, `ImageSequence`, `Playlist`)

- **Initial State (`SPEC-01` §1.4 alignment):**
  - `VideoFile`, `AudioFile`, `ImageSequence`, `Playlist`: open in `InputState::Paused`, decode and publish frame `0` (at `mark_in_ms.unwrap_or(0)`) immediately so Preview/Thumbnails display the poster frame, emit `CoreCommand::ReportInputAudioCapability { id, has_audio }` and `CoreCommand::ReportInputPlayback { id, state: InputState::Paused, position_ms, duration_ms }`.
  - `Image`: decodes immediately via the pure-Rust `image` crate into a single cached `Arc<VideoFrame>`, sets `duration_ms = 0`, `state = InputState::Running`, `has_audio = false`.
- **Seeking, Trim Points & Loop:**
  - Effective start `start_ms = mark_in_ms.unwrap_or(0)` and effective end `end_ms = mark_out_ms.unwrap_or(duration_ms).min(duration_ms)`.
  - On reaching `end_ms`:
    - If `loop_enabled == true`: seamlessly wraps decoder to `start_ms` (keeping `InputState::Running`). In `ffmpeg-ffi` mode (and `ImageSequenceSource`), pre-buffers across the loop boundary with zero black frames; in `FfmpegCliBackend`, pre-spawns or uses `-stream_loop -1` when `mark_in/out` are unset.
    - If `loop_enabled == false`: holds the final frame, transitions to `InputState::Completed`, and immediately dispatches `CoreCommand::ReportInputPlayback { id, state: InputState::Completed, position_ms: end_ms, duration_ms }` (which causes `openmix-core` to emit `StudioEventKind::InputPlaybackCompleted { id }` and trigger `OnCompletion` shortcuts/activators!).
- **Variable Playback Speed (`playback_rate` in `0.1..=4.0`):**
  - Video frame presentation timestamps scale by `1.0 / playback_rate`; accompanying audio applies pitch-preserving tempo scaling (`atempo` chain in FFmpeg or silent mute outside `0.5..=2.0` if configured).
- **Playlist & Slideshow (`InputSourceConfig::Playlist { items, shuffle }`):**
  - Supports mixed lists of video files, audio files, and still images (where a `PlaylistEntry` pointing to a still image uses `entry.duration_ms` — default `5_000 ms` if `0` — as its slide hold duration!).
  - Responds to `CoreCommand::SelectPlaylistItem { id, index }` (`SPEC-01` R2 §6.2) via `SourceControl::SelectPlaylistIndex(index)`. When item `i` completes, automatically advances to `(i + 1)` (or next deterministic Fisher-Yates permutation index when `shuffle == true`); when the final item completes and `loop_enabled == false`, transitions the playlist input to `InputState::Completed`.
- **Stinger Graphic Playback (`StingerSlot::Stinger1..4`, `SPEC-01` §3.1 & `SPEC-03` §4.5):**
  - Stingers reference an ordinary rack `InputId` (`StingerConfig.input_id`, typically an alpha-channel `VideoFile` ProRes 4444 / VP9+alpha, `ImageSequence`, or animated `Title`). When `openmix-core` starts `TransitionKind::Stinger1..4` (restarting and setting that input to `InputState::Running`), `openmix-video` decodes and uploads its `Rgba8` alpha frames via `CompositorFrameSink::submit_input_frame` so `openmix-compositor` composites the stinger's Phase-3 canvas seamlessly over the cut-point.

### 3.4 Hardware Capture Devices (`InputSourceConfig::CaptureDevice`)

```rust
use openmix_core::FrameRate;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureFormatDescriptor {
    pub width: u32,
    pub height: u32,
    pub fps: FrameRate,
    /// Wire/sensor pixel encoding: `"NV12"`, `"YUY2"`, `"UYVY"`, `"BGRA"`, `"MJPG"`, `"H264"`.
    pub wire_encoding: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureDeviceDescriptor {
    /// Stable OS identifier (`MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK` on Windows;
    /// `/dev/v4l/by-id/...` or `/dev/videoN` on Linux; `"mock://cam0"` in headless tests).
    pub device_id: String,
    pub display_name: String,
    pub backend: &'static str, // "media-foundation", "directshow-bridge", "v4l2", "mock"
    pub formats: Vec<CaptureFormatDescriptor>,
}

pub trait CaptureDeviceBackend: Send + Sync + std::fmt::Debug {
    fn enumerate_devices(&self) -> Result<Vec<CaptureDeviceDescriptor>, VideoError>;
    fn open_device(
        &self,
        input_id: openmix_core::InputId,
        config: &openmix_core::InputSourceConfig,
        pool: std::sync::Arc<FrameBufferPool>,
        audio_ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError>;
}
```

1. **Windows Backend (`MfCaptureBackend`):**
   - Uses **Windows Media Foundation** (`MFEnumDeviceSources` + `IMFSourceReader` in asynchronous/synchronous worker loop) as primary capture stack for UVC webcams, HDMI-to-USB dongles, and WDM/MF PCIe capture cards.
   - **Format Negotiation & Compressed Wire Decode:** If `InputSourceConfig::CaptureDevice` specifies optional `(width, height, fps, pixel_format)`, selects the closest matching `IMFMediaType`; otherwise prefers native uncompressed `NV12` > `YUY2` > `UYVY` > `MJPG` at `ProductionSettings` resolution/fps. When a high-fps USB 2.0/3.0 card outputs `MJPG`, decodes MJPEG via Media Foundation hardware/software MFT (or FFmpeg pipe) into pooled `Nv12` / `Yuv420p` planes.
   - **Legacy DirectShow Fallback:** Devices present only as legacy 64-bit DirectShow filters (certain broadcast SDI/HDMI PCIe cards without MF transforms) are automatically bridged via `FfmpegCliBackend` (`ffmpeg -f dshow -video_size WxH -framerate F -i video="<name>"`) so operators get broad card compatibility without writing unsafe custom DirectShow COM graphs in Rust.
2. **Linux Backend (`V4l2CaptureBackend`):**
   - Enumerates `/dev/video*` (`VIDIOC_QUERYCAP` filtering `V4L2_CAP_VIDEO_CAPTURE`), queries `VIDIOC_ENUM_FMT` / `VIDIOC_ENUM_FRAMESIZES` / `VIDIOC_ENUM_FRAMEINTERVALS`, maps `4` kernel buffers via `V4L2_MEMORY_MMAP` (`VIDIOC_QBUF` / `VIDIOC_DQBUF`), and copies/decodes `YUYV` (`Yuy2`), `UYVY`, `NV12`, or `MJPG` into `FrameBufferPool`.
3. **USB Unplug & Hot-Reconnect Resilience:**
   - If `ReadSample` / `VIDIOC_DQBUF` fails with device-removed (`MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED` / `ENODEV`) or stalls for `> 1_500 ms`:
     - Emits `CoreCommand::ReportSourceHealth { id, health: SourceHealth::Disconnected }`.
     - Holds the last valid frame (per `OnDisconnectBehavior::HoldLastFrame`) so live Program output never crashes or tears.
     - Enters a non-blocking reconnect loop polling device re-arrival every `2_000 ms`; upon re-opening `device_id`, resumes live frame delivery and emits `SourceHealth::Ready`.

### 3.5 Screen, Window & Network Ingest

#### 3.5.1 Screen & Window Capture (`InputSourceConfig::ScreenCapture { target, capture_cursor }`)

- **Windows Primary Backends:**
  - **`ScreenCaptureTarget::Display(monitor_idx)` -> DXGI Desktop Duplication (`IDXGIOutputDuplication`):** Captures full desktop monitors directly on the GPU as `DXGI_FORMAT_B8G8R8A8_UNORM` (`PixelFormat::Bgra8`). If `AcquireNextFrame` returns `DXGI_ERROR_WAIT_TIMEOUT` (static desktop with zero changed pixels), the worker **re-uses the previously captured `Arc<VideoFrame>` at zero GPU/CPU copy cost**! Handles `DXGI_ERROR_ACCESS_LOST` (UAC prompt, fullscreen mode switch, resolution change) by smoothly recreating the duplication interface in `< 100 ms`.
  - **`ScreenCaptureTarget::Window { title_hint, handle_hint }` -> `Windows.Graphics.Capture` (`GraphicsCaptureItem` / `Direct3D11CaptureFramePool::CreateFreeThreaded`):** Captures individual `HWND` windows (matched by `handle_hint` if valid, else substring/exact match on `title_hint`) even when partially occluded by other windows. Configures `IsCursorCaptureEnabled(capture_cursor)` and `IsBorderRequired(false)` (where supported on Windows 11+, gracefully ignoring `E_ACCESSDENIED` / older builds). Dynamically resizes pooled buffers when `ContentSize` changes.
- **Linux / Cross-Platform & Headless CI Boundary (`ScreenCaptureBackend` trait):**
  - Linux runtime uses `FfmpegCliBackend` (`x11grab` on X11) or PipeWire XDG Desktop Portal stream fd boundary (`#[cfg(feature = "pipewire")]`).
  - Headless CI injects `MockScreenCaptureBackend`, generating synthetic desktop/window frames without requiring an active display server.

#### 3.5.2 Network Ingest (`InputSourceConfig::NetworkStream { protocol, url, latency_ms }`)

Handles `StreamProtocol::{Srt, Rtmp, Rtsp, HttpHls}` via FFmpeg 8 (`libsrt`, `librtmp`/native RTMP, RTSP RTP/TCP+UDP, HLS demuxer) and `StreamProtocol::{Ndi, WebRtc}` via `ExternalMediaPlugin`:

1. **SRT (`StreamProtocol::Srt`, `srt://host:port?...`):**
   - Supports all three SRT connection modes parsed from URL query parameters (with UI/config defaults applied when omitted):
     - **`mode=caller`**: Dials remote SRT listener/gateway.
     - **`mode=listener`**: Binds local UDP port and accepts incoming contribution encoder (OBS, hardware beltpack, mobile camera app).
     - **`mode=rendezvous`**: Symmetric firewall-traversal handshake between two peers.
   - Supported SRT parameters: `latency` (microseconds or ms per libsrt convention; `InputSourceConfig::NetworkStream.latency_ms`, default `120 ms`, valid `20..=8_000 ms`, mapped to `latency = latency_ms * 1000` µs in `libsrt`), `streamid`, `passphrase` (`10..=79` chars) + `pbkeylen` (`16` / `24` / `32` for AES-128/192/256), `maxbw`, `rcvbuf`, `tlpktdrop=1`.
   - **Credential Redaction Invariant:** Any log message, `VideoError`, or `SourceHealth::Error(msg)` produced by `openmix-video` MUST strip/redact `passphrase=...` query values and RTMP stream keys (`rtmp://host/app/<REDACTED>`) before logging or sending to `openmix-core`!
2. **RTMP / RTMPS & RTSP / HLS:**
   - **RTMP/RTMPS:** Pull client (`rtmp://` / `rtmps://`) and optional local single-client RTMP listener (`-listen 1 rtmp://0.0.0.0:1935/live/<key>`) with `fflags=nobuffer` low-latency demuxing.
   - **RTSP:** Supports `rtsp_transport=tcp` (default reliable firewall-friendly mode) and `udp` low-latency PTZ camera feeds (H.264/HEVC + AAC/G.711).
   - **Auto-Reconnect:** Network stream workers never terminate on socket EOF or timeout; they report `SourceHealth::Disconnected` upon drop, transition to `SourceHealth::Connecting` during each dial attempt (returning to `SourceHealth::Ready` once packets resume, matching `openmix_core::SourceHealth` in `SPEC-01` §1.4), hold the last decoded frame per `OnDisconnectBehavior`, and retry connection with jittered exponential backoff (`500 ms -> 1 s -> 2 s -> 4 s -> max 15 s`) until the input is removed.

#### 3.5.3 Clean-Room Plugin Boundary for NDI & WebRTC (`ExternalMediaPlugin`)

To preserve 100% Apache-2.0 purity while supporting `StreamProtocol::Ndi` and `StreamProtocol::WebRtc` (WHIP/WHEP):

```rust
/// Safe Rust plugin trait for optional out-of-tree network protocols (e.g. NDI runtime bridge,
/// WebRTC WHIP/WHEP GStreamer/str0m adapter). Registered on `VideoEngineBuilder`.
pub trait ExternalMediaPlugin: Send + Sync + std::fmt::Debug {
    fn protocol(&self) -> openmix_core::StreamProtocol;
    fn discover_sources(&self) -> Vec<DiscoveredNetworkSource>;
    fn open_source(
        &self,
        input_id: openmix_core::InputId,
        url: &str,
        latency_ms: u32,
        pool: std::sync::Arc<FrameBufferPool>,
        audio_ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError>;
    fn open_sink(
        &self,
        config: &ExternalOutputConfig,
    ) -> Result<Box<dyn VideoSink>, VideoError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredNetworkSource {
    pub protocol: openmix_core::StreamProtocol,
    pub name: String,
    pub url: String,
}
```

If no plugin is registered for `StreamProtocol::Ndi` or `StreamProtocol::WebRtc`, opening such an input sets `SourceHealth::Error("protocol plugin not installed: Ndi".into())` and returns `VideoError::PluginUnavailable(StreamProtocol::Ndi)` cleanly without failing compilation or crashing.

### 3.6 Vector Title & Dynamic Overlay Source (`InputSourceConfig::Title`)

`TitleSource` provides clean-room broadcast lower-thirds, bugs, scoreboards, and full-screen graphics without proprietary title formats or embedded browser engines:

1. **Clean-Room SVG Template Contract (`.omx.svg` / `.svg`):**
   - Standard W3C SVG 1.1 / 2.0 documents authored by users or shipped as Apache-2.0 built-in templates (`builtin://lower-third-clean`, `builtin://scoreboard`, `builtin://corner-bug`, `builtin://full-slate`).
   - Dynamic binding convention via standard XML attributes (`data-openmix-text="<field_name>"`, `data-openmix-fill="<color_field>"`, `data-openmix-image="<image_field>"`) or `{{field_name}}` token substitution (XML-escaped!) prior to SVG tree parse.
2. **Pure-Rust Premultiplied RGBA Rasterization (`resvg` + `tiny-skia`):**
   - Renders at `ProductionSettings { width, height }` directly into a pooled `PixelFormat::Rgba8` buffer with **`AlphaMode::Premultiplied`** (`tiny_skia::PixmapMut::from_bytes` outputs premultiplied RGBA8 natively, matching `openmix-compositor`'s premultiplied alpha pipeline in `SPEC-03` §2!).
3. **Dirty-Flag Zero-Cost Caching:**
   - Static titles rasterize **once** on load and **only** re-rasterize on a background worker thread when `CoreCommand::SetInputTextField` / `SetInputImageField` / `SetInputColorField` updates `InputRecord.dynamic_fields` (`InputDynamicFields` in `SPEC-01` §1.5). While clean, `poll_frame` clones the cached `Arc<VideoFrame>` in `O(1)` (`~5 ns`)!

---

## 4. Hardware Acceleration Strategy & Automatic Software Fallback

Live production requires offloading multi-stream H.264/HEVC/AV1 decode and encode to dedicated silicon, while CI (`windows-latest`, `ubuntu-latest`) and virtualized servers often lack GPUs or hit consumer driver session limits.

### 4.1 Hardware Capability Probe (`HwAccelProbe`)

At `VideoEngine` initialization (and on `VideoCommand::RefreshDevices`), `HwAccelProbe` runs a fast (`< 250 ms` parallelized) one-frame `256x256` smoke encode/decode test against candidate backends and caches the verified `HwCapabilities`:

```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum HwDecoderKind {
    #[default]
    Auto,
    D3d11va,  // Windows Direct3D 11 Video Acceleration (NVIDIA, AMD, Intel)
    Nvdec,    // NVIDIA NVDEC / CUVID (Windows & Linux)
    Qsv,      // Intel Quick Sync Video / oneVPL (Windows & Linux)
    Vaapi,    // Linux Video Acceleration API (AMD, Intel)
    Software, // Multithreaded FFmpeg CPU decoder (always available when FFmpeg present)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EncoderPreference {
    /// Automatically picks highest-priority verified hardware encoder, falling back to Software.
    #[default]
    AutoHw,
    Nvenc,    // h264_nvenc / hevc_nvenc / av1_nvenc
    Qsv,      // h264_qsv / hevc_qsv / av1_qsv
    Amf,      // h264_amf / hevc_amf / av1_amf (Windows AMD)
    Vaapi,    // h264_vaapi / hevc_vaapi / av1_vaapi (Linux AMD/Intel)
    Software, // libx264 / libx265 / libsvtav1 / prores_ks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
    ProRes422, // Recording only (MOV / MKV)
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HwCapabilities {
    pub available_decoders: Vec<HwDecoderKind>,
    pub available_encoders: Vec<(EncoderPreference, VideoCodec)>,
}
```

#### Deterministic Priority Ladders (`Auto` / `AutoHw`)

- **Decode Fallback Ladder:**
  - **Windows:** `D3d11va` $\rightarrow$ `Nvdec` $\rightarrow$ `Qsv` $\rightarrow$ `Software`
  - **Linux:** `Vaapi` $\rightarrow$ `Nvdec` $\rightarrow$ `Qsv` $\rightarrow$ `Software`
- **Encode Fallback Ladder (for `H264` / `Hevc` / `Av1`):**
  - **Windows:** `Nvenc` $\rightarrow$ `Qsv` $\rightarrow$ `Amf` $\rightarrow$ `Software` (`libx264` / `libx265` / `libsvtav1`, with `mf` `h264_mf` or `openh264` secondary fallback if GPL `libx264` is absent in a custom LGPL FFmpeg build!)
  - **Linux:** `Nvenc` $\rightarrow$ `Vaapi` $\rightarrow$ `Qsv` $\rightarrow$ `Software` (`libx264` / `libx265` / `libsvtav1`)

### 4.2 Mandatory Automatic Self-Healing Fallback Contract

Even if an encoder passes startup probing, runtime session creation can fail mid-show (e.g., consumer GPU concurrent NVENC session cap reached when starting ISO Recorder + 3 Streams simultaneously, GPU TDR reset `DXGI_ERROR_DEVICE_REMOVED`, or unsupported 10-bit/4:4:4 profile):

1. **Zero-Failure Cascade:** When opening any decoder or encoder with preference `P` (whether `AutoHw` or an explicitly requested hardware encoder such as `EncoderPreference::Nvenc`), if session initialization fails or crashes within the first `5` frames, `openmix-video` **automatically** walks down the remaining priority ladder ending at `Software` (`libx264` `-preset veryfast -tune zerolatency` for streaming; `-preset superfast` for high-bitrate recording).
2. **Structured Event & Telemetry:** Every fallback logs `tracing::warn!` and pushes `VideoEvent::HwAccelFallback { context, requested, selected, reason }` so `openmix-app` / `openmix-ui` can surface a non-blocking informational notice while the stream or recording proceeds **without dropping the operator's `SetStreaming` / `SetRecording` command**.
3. **Headless CI Guarantee:** On `windows-latest` and `ubuntu-latest` GitHub Actions runners (no discrete GPU, no VAAPI `/dev/dri/renderD128`), `AutoHw` deterministically resolves to `Software` in `< 20 ms` with zero errors.

---

## 5. Output Sinks (`VideoSink`), Dispersion Hub & Commands

### 5.0 Control-Plane Commands (`VideoCommand` & `OutputSinkConfig`)

While start/stop transport state (`outputs.recording.active`, `outputs.streaming.channels[0..3].status`, `outputs.iso_recorder.active`, `outputs.external.active`) is owned by `openmix-core` (`SPEC-01` §2.3 / §6.2) so HTTP/TCP/WebSocket/UI triggers share one source of truth, detailed encoder, destination URL, directory, and hardware-device parameters are dispatched to `openmix-video` via `VideoCommand` (matching `openmix-ui` `SPEC-06` §2.4 & Appendix A 1:1):

```rust
use openmix_core::{AudioBusId, FrameRate, InputId, OutputRoutingSource, StreamProtocol};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Runtime configuration and device commands accepted by `VideoEngine::dispatch`
/// (referenced directly by `openmix_ui::UiBackend::dispatch_video` in `SPEC-06`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum VideoCommand {
    /// Re-enumerates hardware capture devices, audio-capable video cards, external plugins,
    /// and hardware codec capabilities on a background thread without blocking callers.
    RefreshDevices,
    /// Atomically updates the complete output sink configuration (streaming profiles 1..=3,
    /// program/dual recording, ISO Recorder settings, and external/virtual-camera target).
    UpdateOutputConfig { config: OutputSinkConfig },
    /// Updates a single streaming channel profile (`channel` in `1..=3`).
    UpdateStreamProfile { channel: u8, profile: StreamOutputProfile },
    /// Updates program recording configuration.
    UpdateRecordingConfig { config: RecordingConfig },
    /// Updates ISO Recorder encoding/container/directory settings.
    UpdateIsoRecorderConfig { config: IsoRecorderConfig },
    /// Updates external / virtual-camera sink configuration.
    UpdateExternalOutputConfig { config: ExternalOutputConfig },
    /// Requests an immediate IDR keyframe on an active stream (`Some(1..=3)`) or all active streams (`None`).
    ForceKeyframe { channel: Option<u8> },
}

/// Complete persisted/runtime configuration bundle for all `openmix-video` output sinks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSinkConfig {
    pub streams: [StreamOutputProfile; 3],
    pub recording: RecordingConfig,
    pub dual_recording: Option<RecordingConfig>,
    pub iso_recorder: IsoRecorderConfig,
    pub external: ExternalOutputConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RateControlMode {
    /// Strict Constant Bitrate (`VBV maxrate == bitrate`, `bufsize = 2 * bitrate`, NAL filler enabled).
    #[default]
    Cbr,
    /// Constrained Variable Bitrate (`bitrate` target, `max_bitrate_kbps` cap).
    Vbr { max_bitrate_kbps: u32 },
    /// Constant Quality / CRF for high-efficiency local recording (`14..=35`, default `18`).
    Crf { crf: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum H264Profile {
    Baseline,
    Main,
    #[default]
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AudioEncoderCodec {
    #[default]
    AacLc,
    Opus,
    PcmS16Le, // Supported in MKV / MOV
    PcmS24Le, // Supported in MKV / MOV
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoEncodeSettings {
    pub encoder: EncoderPreference, // default AutoHw
    pub codec: VideoCodec,          // default H264
    pub h264_profile: H264Profile,  // default High
    /// Target output width (`None` => inherit `ProductionSettings::width`).
    pub width: Option<u32>,
    /// Target output height (`None` => inherit `ProductionSettings::height`).
    pub height: Option<u32>,
    /// Target output frame rate (`None` => inherit `ProductionSettings::frame_rate`).
    pub fps: Option<FrameRate>,
    pub bitrate_kbps: u32,          // default 6_000 for stream, 25_000 for record (valid 200..=250_000)
    pub rate_control: RateControlMode,
    /// Keyframe interval in seconds (default `2` seconds for streaming/fMP4; valid `1..=10`).
    pub keyframe_interval_secs: u8,
}
```

*(Apply-Timing Rule: Modifying a profile in `OutputSinkConfig` while its corresponding channel/recorder is `Stopped` takes effect immediately on next start; modifying an actively running channel stages `pending_config` and applies cleanly on the next stop/restart cycle without tearing an on-air mux!)*

#### 5.0.1 Unified `VideoSink` Trait

Every output destination (RTMP/SRT stream worker, MKV/fMP4/MOV recorder, ISO per-input recorder, OS Virtual Camera, SDI/NDI/WebRTC external plugin, and `NullMemorySink`) implements `VideoSink`:

```rust
/// Trait implemented by all encoded or raw video/audio output destinations.
pub trait VideoSink: Send + std::fmt::Debug {
    fn name(&self) -> &str;
    /// Non-blocking enqueue of a composited or raw video frame; returns `Err` or increments local
    /// drop counter on bounded queue saturation without ever blocking the caller.
    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError>;
    /// Non-blocking enqueue of stereo interleaved `f32` PCM frames (`[L0, R0, ...]`) at `sample_rate`
    /// with exact cumulative `start_sample_offset`.
    fn push_audio_interleaved(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        start_sample_offset: u64,
    ) -> Result<(), VideoError>;
    /// Flushes trailers/fragments and joins internal I/O threads cleanly within `<= 1_000 ms`.
    fn finalize_and_stop(&mut self) -> Result<(), VideoError>;
}
```

### 5.1 Output Dispersion Hub & Shared-Encoder Fan-Out (`OutputRouter`)

`OutputRouter` pulls composited `CompositorOutputFrame`s (`TightReadback` `ReadbackFrame` or `Pooled` `Arc<VideoFrame>`) from `CompositorOutputTap` (default `OutputRoutingSource::Program`, or per-sink `Mix(Mix2..Mix4)`) and synchronized `48_000 Hz` stereo interleaved `f32` PCM blocks from `AudioBusTap`:

1. **Zero-Copy Frame Fan-Out:** Raw composited frames are wrapped in `Arc<VideoFrame>` and cloned into each active sink's isolated bounded ring queue (`O(1)` atomic refcount bump, zero pixel copy).
2. **Shared Elementary Stream Optimization (`EncoderGroupKey`):**
   - If two or more active streaming channels (`1..=3`) share an **identical** `(video_source, VideoEncodeSettings, audio_bus, AudioEncoderCodec, audio_bitrate_kbps)` tuple (for example, simulcasting 1080p60 6 Mbps H.264 + Master AAC 160k to YouTube RTMPS on Channel 1 and Twitch RTMP on Channel 2), `OutputRouter` instantiates **one shared encoder worker** and fans out immutable `Arc<EncodedPacket>`s (plus cached `SPS/PPS/VPS` `CodecExtradata` headers) to each destination's network transport thread!
   - When profiles differ (e.g., Channel 1 = `1080p60` `6_000 kbps` `Master`, Channel 2 = `720p30` `2_500 kbps` `BusA` international feed, Program Record = `1080p60` `25_000 kbps` `MKV`), `OutputRouter` spawns independent scaler + encoder workers per distinct `EncoderGroupKey`.
   - If one destination triggers `VideoCommand::ForceKeyframe { channel: Some(2) }` or reconnects mid-stream on a shared encoder group, the shared encoder emits an immediate IDR packet + `CodecExtradata`, allowing the reconnecting sink to synchronize cleanly at the new GOP boundary without interrupting sibling sinks.

```rust
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub is_video: bool,
    pub is_keyframe: bool,
    pub pts: RationalTimestamp,
    pub dts: RationalTimestamp,
    pub data: std::sync::Arc<[u8]>,
}
```

### 5.2 Multi-Destination Live Streaming (`StreamSinkManager`, Channels `1..=3`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StreamEgressProtocol {
    #[default]
    Rtmp,         // rtmp:// (FLV mux; Enhanced RTMP fourcc enabled automatically for Hevc/Av1)
    Rtmps,        // rtmps:// (TLS 1.2/1.3 over TCP)
    SrtCaller,    // srt://host:port?mode=caller (MPEG-TS mux)
    SrtListener,  // srt://0.0.0.0:port?mode=listener (MPEG-TS mux)
    SrtRendezvous,// srt://host:port?mode=rendezvous (MPEG-TS mux)
}

/// Streaming profile for one of the 3 simultaneous stream channels (`1..=3`).
/// SECURITY INVARIANT: Implements manual secret-redacting `std::fmt::Debug` so `stream_key`,
/// `srt_passphrase`, and URL query credentials (`passphrase=...`, `token=...`, `key=...`) are
/// ALWAYS formatted as `"<REDACTED>"` and never leak into logs or error messages (`AC-VID-14`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOutputProfile {
    /// 1-based channel number (`1`, `2`, or `3`), matching `SPEC-01` §1.1 & §2.3.
    pub channel: u8,
    pub enabled: bool,
    pub label: String,
    pub video_source: OutputRoutingSource, // default OutputRoutingSource::Program
    pub protocol: StreamEgressProtocol,
    /// Server ingest base URL (e.g. `"rtmps://a.rtmp.youtube.com/live2"` or `"srt://ingest.example:9000"`).
    pub url: String,
    /// Stream key (for RTMP/RTMPS) or SRT `streamid` (redacted in `Debug` & logs!).
    pub stream_key: String,
    pub srt_latency_ms: u32,               // default 120 ms (valid 20..=8_000)
    pub srt_passphrase: Option<String>,    // Optional AES-128/256 passphrase (10..=79 chars; redacted in `Debug`!)
    pub video: VideoEncodeSettings,
    pub audio_bus: AudioBusId,             // default AudioBusId::Master; any Master or BusA..BusG
    pub audio_codec: AudioEncoderCodec,    // default AacLc
    pub audio_bitrate_kbps: u32,           // default 160 (valid 64..=320)
}

/// Pure helper masking `passphrase=`, `key=`, `token=`, URL `user:pass@`, and RTMP stream-key path tails.
#[must_use]
pub fn redact_media_url(raw_url: &str) -> String;

impl std::fmt::Debug for StreamOutputProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamOutputProfile")
            .field("channel", &self.channel)
            .field("enabled", &self.enabled)
            .field("label", &self.label)
            .field("video_source", &self.video_source)
            .field("protocol", &self.protocol)
            .field("url", &redact_media_url(&self.url))
            .field(
                "stream_key",
                &if self.stream_key.is_empty() { "" } else { "<REDACTED>" },
            )
            .field("srt_latency_ms", &self.srt_latency_ms)
            .field(
                "srt_passphrase",
                &self.srt_passphrase.as_ref().map(|_| "<REDACTED>"),
            )
            .field("video", &self.video)
            .field("audio_bus", &self.audio_bus)
            .field("audio_codec", &self.audio_codec)
            .field("audio_bitrate_kbps", &self.audio_bitrate_kbps)
            .finish()
    }
}
```

#### 5.2.1 Strict Broadcast CBR, GOP Discipline & Protocol Framing

- **Strict Keyframe Interval:** `gop_frames = round(effective_fps * keyframe_interval_secs)` (e.g. `120` frames for `2s @ 60 fps`, `60` frames for `2s @ 30 fps`) with `sc_threshold = 0` / `no-scenecut` and closed-GOP (`-flags +cgop`) so CDN HLS/DASH segmenters receive exact, drift-free 2.0-second IDR boundaries.
- **Enhanced RTMP:** When `protocol` is `Rtmp` or `Rtmps` and `video.codec` is `VideoCodec::Hevc` (`hvc1`) or `VideoCodec::Av1` (`av01`), muxes via Enhanced RTMP FLV fourcc packet headers (supported natively in FFmpeg 6.1–8.x `flv` muxer).
- **SRT Egress:** Muxes video + audio into low-latency **MPEG-TS** (`mpegts` with `-mpegts_flags +resend_headers`, PCR interval `<= 20 ms`, `AudioEncoderCodec::AacLc` or `Opus`).

#### 5.2.2 Resilient Reconnect State Machine & Network Congestion Policy

```mermaid
stateDiagram-v2
    [*] --> Stopped
    Stopped --> Connecting: CoreCommand::SetStreaming(active = true)
    Connecting --> Live: Handshake + 1st Packet ACK
    Connecting --> Reconnecting: Dial / Handshake Failure
    Live --> Reconnecting: Socket EOF / Write Timeout (> 5s)
    Reconnecting --> Connecting: Backoff Timer Fired
    Reconnecting --> Error: Unrecoverable Auth 401/403 or Max Retries Exceeded
    Connecting --> Stopped: CoreCommand::SetStreaming(active = false)
    Live --> Stopped: CoreCommand::SetStreaming(active = false)
    Reconnecting --> Stopped: CoreCommand::SetStreaming(active = false)
    Error --> Connecting: CoreCommand::SetStreaming(active = true)
    Error --> Stopped: CoreCommand::SetStreaming(active = false)
```

1. **Exponential Backoff with Jitter:**
   - On network drop or dial timeout, transitions immediately to `StreamStatus::Reconnecting { attempt }` (reported to `openmix-core` via `CoreCommand::ReportStreamStatus`), flushes stale unsent packets, and schedules retry `attempt` (`1, 2, ...`) after:
     $$d(\text{attempt}) = \min\!\left(30\,000\text{ ms},\; 1\,000\text{ ms} \times 2^{\min(\text{attempt}-1,\, 5)}\right) + \text{jitter}_{[0, 250\text{ ms}]}$$
   - Default `max_reconnect_attempts = 0` (`0` = **infinite retries** while `SetStreaming(active = true)` remains engaged, because a multi-hour broadcast must auto-recover even after a 10-minute ISP outage; explicit authentication rejection `HTTP/RTMP 401/403` transitions directly to `StreamStatus::Error` without hammering the CDN).
2. **Non-Blocking Congestion Drop Policy:**
   - Each stream destination owns an isolated bounded packet transmit ring (`capacity = 120` packets $\approx$ `2.0 s` of video+audio).
   - If TCP/RTMP send window stalls (`send_queue_fill > 85%`), the transport worker drops queued **non-keyframe video packets** up to the next incoming IDR keyframe (keeping audio packets continuous where bandwidth allows, or dropping whole GOPs cleanly) and increments `StreamStats.frames_dropped_network`. It **never** blocks `OutputRouter`, `openmix-compositor`, sibling stream channels, or local disk recording!

#### 5.2.3 Live Per-Channel Telemetry (`StreamStats`)

```rust
use openmix_core::StreamStatus;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StreamStats {
    pub channel: u8, // 1..=3
    pub status: StreamStatus,
    pub active_encoder: Option<EncoderPreference>,
    pub uptime_ms: u64,
    pub bytes_sent: u64,
    pub frames_encoded: u64,
    pub frames_dropped_encode: u64,
    pub frames_dropped_network: u64,
    pub measured_bitrate_kbps: u32,
    pub target_bitrate_kbps: u32,
    pub rtt_ms: Option<f32>,
    pub reconnect_count: u32,
}
```

### 5.3 Crash-Safe Local Recording & Multi-Input ISO Recorder

#### 5.3.1 Program & Dual Recording (`RecordingConfig`)

```rust
use openmix_core::{AudioBusId, OutputRoutingSource};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RecordingContainer {
    /// Matroska (`.mkv`): Crash-safe cluster streaming; supports multi-track AAC/Opus/PCM + H.264/HEVC/AV1/ProRes.
    #[default]
    Mkv,
    /// Fragmented ISO BMFF (`.mp4`): Written with `empty_moov + default_base_moof + frag_keyframe`
    /// every GOP (`1..2 s`) so power loss or OS crash loses at most the final in-flight GOP!
    FragmentedMp4,
    /// QuickTime (`.mov`): NLE post-production container (ProRes 422 / H.264 / PCM) with periodic fragment flush.
    Mov,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingConfig {
    pub directory: PathBuf,
    /// Filename stem pattern supporting `{date}`, `{time}`, `{preset}`, `{mix}`, `{seq}` tokens.
    /// Default: `"OpenMix_{date}_{time}_{seq}"` (sanitized against path traversal `..` / `\` / `/`).
    pub filename_template: String,
    pub container: RecordingContainer,     // default Mkv
    pub video_source: OutputRoutingSource, // default OutputRoutingSource::Program
    pub video: VideoEncodeSettings,        // default AutoHw H264 25_000 kbps
    /// Primary audio track (`Track 1`) bus selection (`Master` or `BusA`..`BusG`).
    pub primary_audio_bus: AudioBusId,     // default AudioBusId::Master
    /// Optional additional isolated audio tracks muxed into the same MKV/MOV/fMP4 file
    /// (e.g. `[BusA, BusB]` for clean dialogue + clean SFX stems in NLE post-production!).
    pub additional_audio_buses: Vec<AudioBusId>,
    pub audio_codec: AudioEncoderCodec,    // default AacLc (or PcmS24Le for Mov/ProRes)
    pub audio_bitrate_kbps: u32,           // default 256
    /// Optional seamless segment split interval in minutes (`None` = continuous single file).
    pub split_every_minutes: Option<u32>,
}
```

- **Pause / Resume (`CoreCommand::SetRecordingPaused { paused }`):** While `paused == true`, the recorder freezes outgoing mux PTS accumulation (`paused_offset_us += pause_duration_us`) and resumes cleanly on the next keyframe + aligned audio block so paused segments produce a seamless, monotone-PTS single file with zero timestamp gap!
- **Dual Record (`StudioSnapshot.outputs.recording.dual_record`):** When `dual_record == true` and `OutputSinkConfig.dual_recording` is `Some(secondary_cfg)`, starting recording launches both the primary recorder (e.g., high-bitrate `50 Mbps` local NVMe `MKV`) and secondary recorder (e.g., `8 Mbps` proxy `FragmentedMp4` on NAS/USB drive) simultaneously, isolating I/O threads so slow USB/NAS stalls on the secondary drive never drop frames on the primary NVMe recording.

#### 5.3.2 Multi-Input ISO Recorder (`IsoRecorderConfig` / `IsoRecorderSink`)

Aligned 1:1 with `SPEC-01` (`OutputsState::iso_recorder: IsoRecorderState { active, elapsed_ms, selected_inputs: Vec<InputId> }`, `CoreCommand::SetIsoRecorder`, `CoreCommand::SetIsoRecorderInputs`) and `SPEC-06` (`OutputSettingsTab::IsoRecord`):

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsoRecorderConfig {
    pub directory: PathBuf,
    pub container: RecordingContainer, // default Mkv (crash-safe)
    /// When true and the source input is an already-compressed H.264/HEVC network or camera stream
    /// (under `ffmpeg-ffi` or packet-tee ingest), remuxes compressed packets directly to disk at
    /// ~0% CPU/GPU cost! Falls back automatically to `video` encode settings for raw/synthetic inputs.
    pub prefer_stream_copy: bool,
    pub video: VideoEncodeSettings,
    pub include_input_audio: bool,     // Records raw pre-fader input audio alongside optional Master reference track
    pub include_master_audio_track: bool,
}
```

- When `iso_recorder.active == true`, `IsoRecorderManager` spawns one isolated file-writer worker per `InputId` in `snapshot.outputs.iso_recorder.selected_inputs` (`<directory>/<date>_<time>_ISO_Slot<slot>_<sanitized_title>.<ext>`).
- **Dynamic Mid-Session Resilience:** If an ISO-selected input disconnects mid-show, its ISO file stays open (or closes cleanly and opens `_part2` upon reconnect) without affecting any other ISO channel or Program recording.

#### 5.3.3 Disk Space Pre-Flight & Runtime Safety Guard

- **Pre-Flight Check:** Starting `Recording` or `IsoRecorder` verifies `directory` is writable and has `>= 512 MiB` free disk space (`VideoError::InsufficientDiskSpace`).
- **Runtime Watchdog (`5 s` poll):**
  - At `< 2 GiB` remaining: emits `VideoEvent::LowDiskSpaceWarning { path, available_bytes }`.
  - At `< 256 MiB` remaining (critical): flushes all pending fragments/clusters, writes final container trailer (`moof`/`CuePoints`), stops recording cleanly, emits `VideoEvent::RecordingStoppedDiskFull { path }`, and dispatches `CoreCommand::SetRecording { active: false }` (and/or `SetIsoRecorder { active: false }`) so the recording file is **100% playable and uncorrupted**.

### 5.4 External Output, Virtual Camera & Fullscreen Boundary

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ExternalOutputBackendKind {
    /// OS Virtual Webcam + Virtual Mic bridge (`DirectShow`/`MediaFoundation` shared-memory camera on Windows;
    /// `/dev/videoN` `v4l2loopback` device writer on Linux) for Zoom / Teams / Meet / Browser consumption.
    #[default]
    VirtualCamera,
    /// Hardware SDI / HDMI playout card (e.g. Blackmagic DeckLink / AJA) via `ExternalMediaPlugin`.
    HardwareSdiPlugin,
    /// Network output via registered `ExternalMediaPlugin` (e.g. optional user-loaded NDI or WebRTC WHIP sender).
    NetworkPlugin(openmix_core::StreamProtocol),
    /// Deterministic in-memory ring sink for headless CI verification.
    NullMemorySink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalOutputConfig {
    pub backend: ExternalOutputBackendKind,
    pub device_or_target_name: String, // e.g. "OpenMix Virtual Camera" or "/dev/video10"
    pub video_source: OutputRoutingSource,
    pub audio_bus: AudioBusId,
    pub pixel_format: PixelFormat,     // default Nv12 or Uyvy
}
```

- **Fullscreen Output Coordination (`OutputsState::fullscreen`):** Physical GPU monitor fullscreen outputs (`1` and `2`, routing `Program`, `Preview`, `Multiview`, `Mix(MixId)`, or `Input(InputId)`) are rendered zero-copy directly to secondary `wgpu::Surface` swapchains by `openmix-compositor` / `openmix-app` (`SPEC-03` & `SPEC-06` §5.3) rather than routing through CPU video encoders.

---

## 6. Threading Model, Bounded Queues, Backpressure & Error Taxonomy

### 6.1 Thread Topology & Real-Time Isolation Rules

1. **Zero `tokio` Blocking on Media Threads:** Demuxing, software/hardware decoding, scaling, SVG rasterization, encoding, and disk/socket muxing run on dedicated named OS threads (`std::thread::Builder::new().name("openmix-vid-dec-01".into())`), **never** inside `tokio` async worker tasks or on the `openmix-ui` / `openmix-compositor` / `openmix-audio` real-time threads.
2. **Thread Roster:**
   - `openmix-vid-coord` (1 thread): Lightweight control coordinator receiving `VideoCommand`s, diffing `Arc<StudioSnapshot>` revisions (reacting to input add/remove, transport play/pause/seek, and output toggles), polling non-blocking `SourceTelemetry` / `StreamStats` atomics, publishing `ArcSwap<VideoTelemetrySnapshot>`, and sending throttled `CoreCommand::Report*` updates.
   - `openmix-vid-clock` (1 high-priority thread, or driven by `openmix-app` render loop): Runs `MasterClock::wait_next_tick()`, invokes `poll_frame(tick)` across active sources to feed `CompositorFrameSink`, and dispatches `CoreCommand::Tick { dt_us }`.
   - `openmix-vid-src-<slot>` (`1` thread per active dynamic input; `0` threads for static `Blank` / `Color` / `Image` / non-animated `TestPattern` / clean `Title`!).
   - `openmix-vid-enc-<group>` (`1` thread per distinct active `EncoderGroupKey`).
   - `openmix-vid-sink-<name>` (`1` I/O thread per active RTMP/SRT network destination or disk file writer so slow network/disk syscalls never stall an encoder thread!).

#### 6.1.1 Top-Level `VideoEngine` & Lock-Free `VideoTelemetrySnapshot` Surface

```rust
use openmix_core::{CoreCommand, InputId, StudioSnapshot};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Immutable lock-free telemetry snapshot published via `ArcSwap<VideoTelemetrySnapshot>` (`<= 10 Hz`)
/// for `openmix-app`, `openmix-ui` (`TelemetrySnapshot.dropped_encoder`), and `openmix-api`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VideoTelemetrySnapshot {
    pub master_fps_actual: f32,
    pub master_missed_ticks: u64,
    pub pool_allocated_bytes: usize,
    pub pool_in_use_buffers: usize,
    pub sources: BTreeMap<InputId, SourceTelemetry>,
    pub streams: [StreamStats; 3],
    pub recording_bytes_written: u64,
    pub iso_active_writers: usize,
    /// Sum of `frames_dropped_encode + frames_dropped_network` across active encoders/sinks;
    /// maps directly to `openmix_ui::TelemetrySnapshot.dropped_encoder` (`SPEC-06` §2.4).
    pub dropped_encoder_total: u64,
}

/// Non-blocking control-plane feedback sink allowing `openmix-video` workers to report
/// `ReportInputPlayback`, `ReportSourceHealth`, `ReportInputAudioCapability`, `ReportStreamStatus`,
/// and disk-full auto-stop commands to `openmix-app`'s `StudioEngine` actor without blocking media threads.
pub trait CoreCommandSender: Send + Sync + std::fmt::Debug {
    fn try_send_core(&self, cmd: CoreCommand) -> Result<(), VideoError>;
}

/// Trait abstracting OS/mock screen and window capture providers (`§3.5.1`).
pub trait ScreenCaptureBackend: Send + Sync + std::fmt::Debug {
    fn open_screen_source(
        &self,
        input_id: InputId,
        target: &openmix_core::ScreenCaptureTarget,
        capture_cursor: bool,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError>;
}

/// Builder configuring pluggable capture/screen/plugin backends and sibling-crate bridges for `VideoEngine`.
#[derive(Debug, Default)]
pub struct VideoEngineBuilder {
    /* optional custom backends & bridges; falls back to OS defaults / MonotonicWallClock when unset */
}

impl VideoEngineBuilder {
    #[must_use]
    pub fn new() -> Self;
    #[must_use]
    pub fn with_capture_backend(self, backend: Arc<dyn CaptureDeviceBackend>) -> Self;
    #[must_use]
    pub fn with_screen_backend(self, backend: Arc<dyn ScreenCaptureBackend>) -> Self;
    #[must_use]
    pub fn with_plugin(self, plugin: Arc<dyn ExternalMediaPlugin>) -> Self;
    #[must_use]
    pub fn with_audio_bridge(self, bridge: Arc<dyn AudioBridgeFactory>) -> Self;
    #[must_use]
    pub fn with_reference_clock(self, clock: Arc<dyn ReferenceClock>) -> Self;
    #[must_use]
    pub fn with_compositor_sink(self, sink: Arc<dyn CompositorFrameSink>) -> Self;
    #[must_use]
    pub fn with_compositor_output_tap(self, tap: Arc<dyn CompositorOutputTap>) -> Self;
    #[must_use]
    pub fn with_core_sender(self, sender: Arc<dyn CoreCommandSender>) -> Self;
    #[must_use]
    pub fn with_clock_mode(self, mode: ClockMode) -> Self;
    pub fn build(
        self,
        initial_snapshot: Arc<StudioSnapshot>,
        output_config: OutputSinkConfig,
    ) -> Result<VideoEngine, VideoError>;
}

/// Top-level `openmix-video` coordinator handle owned by `openmix-app`.
#[derive(Debug)]
pub struct VideoEngine {
    /* command_tx: crossbeam_channel::Sender<VideoCommand>, telemetry: Arc<ArcSwap<VideoTelemetrySnapshot>>, ... */
}

impl VideoEngine {
    #[must_use]
    pub fn builder() -> VideoEngineBuilder {
        VideoEngineBuilder::new()
    }
    /// Non-blocking dispatch of `VideoCommand` (used by `openmix_ui::UiBackend::dispatch_video`).
    pub fn dispatch(&self, cmd: VideoCommand) -> Result<(), VideoError>;
    /// Notifies the video coordinator that a new `Arc<StudioSnapshot>` revision was published by `openmix-core`.
    pub fn notify_snapshot(&self, snapshot: Arc<StudioSnapshot>) -> Result<(), VideoError>;
    /// Wait-free O(1) read of the latest aggregated video/streaming/recording telemetry.
    #[must_use]
    pub fn telemetry(&self) -> Arc<VideoTelemetrySnapshot>;
    /// Drains pending `VideoEvent` notifications (device enumeration results, HW fallback notices, disk warnings).
    pub fn poll_events(&self) -> Vec<VideoEvent>;
    /// Gracefully finalizes all active recordings/streams and joins all worker threads within `<= 1_000 ms`.
    pub fn shutdown(&mut self);
}
```

### 6.2 Bounded Queue Capacities & Overflow Semantics

Unbounded queues (`crossbeam_channel::unbounded` or `std::sync::mpsc::channel`) are **strictly forbidden** anywhere in the frame or packet data plane (`OOM` risk under backpressure). Every media queue uses explicit bounded capacity and deterministic overflow behavior:

| Queue Boundary | Capacity | Overflow Policy | Rationale |
|---|---:|---|---|
| **Live Ingest Frame Queue** (`CaptureDevice`, `ScreenCapture`, `NetworkStream`) | `3`–`4` frames (`~50..66 ms` @ 60p) | **Drop-Oldest** (`pop_front` + push newest, `frames_dropped_queue += 1`) | Live cameras and UDP/SRT sockets cannot pause wall-clock time; keeping queue shallow guarantees ultra-low glass-to-glass latency. |
| **Offline File / Sequence Frame Queue** (`VideoFile`, `ImageSequence`, `Playlist`) | `12` frames (`200 ms` @ 60p) | **Backpressure** (decode worker parks on `send_timeout(50 ms)` while checking control channel for `Pause`/`Seek`/`Shutdown`) | Guarantees **zero dropped frames** during file playback while keeping seek/pause response `< 5 ms`. |
| **Title Rasterizer Queue** (`Title`) | `2` frames | **Latest-Wins** (coalesces rapid text updates) | Intermediate stale text renders are obsolete immediately. |
| **Output Sink Raw Frame Queue** (`OutputRouter` $\rightarrow$ Encoder Group) | `30` frames (`500 ms` @ 60p) | **Isolated Drop-Newest** (`frames_dropped_encode += 1`) | If CPU/GPU encoding overloads, drops encode frames cleanly without ever stalling the 60 fps compositor or UI! |
| **Stream Network Packet Queue** (Encoder $\rightarrow$ RTMP/SRT Socket) | `120` packets (`~2.0 s`) | **Isolated GOP-Aware Drop** (`frames_dropped_network += 1`) | A stalled RTMP socket on Channel 1 never stalls Channel 2, Channel 3, or Local Recording! |
| **Recording / ISO Disk Packet Queue** (Encoder $\rightarrow$ File Writer) | `300` packets (`~5.0 s`) | **Absorb OS Disk Flush Spikes**; drop with warning only if disk hangs `> 5 s` | Absorbs transient filesystem metadata flushes without dropping frames. |

### 6.3 Source Lifecycle State Machine & Graceful Shutdown

```mermaid
stateDiagram-v2
    [*] --> Initializing: AddInput / VideoEngine::spawn_source
    Initializing --> Ready_Paused: Probe OK (Time-Based File/Playlist, Frame 0 Cached)
    Initializing --> Ready_Running: Probe/Open OK (Live Capture / Stream / Synthetic)
    Initializing --> Disconnected: Live Device Missing / Network Unreachable
    Initializing --> Faulted: Corrupt File / Unsupported Codec / Missing Path

    Ready_Paused --> Ready_Running: Play / QuickPlay / AutoPlay
    Ready_Running --> Ready_Paused: Pause / AutoPauseOut
    Ready_Running --> Completed: EOF & !loop_enabled (Emits ReportInputPlayback::Completed)
    Completed --> Ready_Paused: Seek < end_ms
    Completed --> Ready_Running: Restart / Play

    Ready_Running --> Disconnected: USB Unplug / Socket Drop (Holds Last Frame)
    Disconnected --> Ready_Running: Background Reconnect Succeeded (2s / Exp Backoff)

    Ready_Paused --> ShutDown: RemoveInput / Engine Stop
    Ready_Running --> ShutDown: RemoveInput / Engine Stop
    Completed --> ShutDown: RemoveInput / Engine Stop
    Disconnected --> ShutDown: RemoveInput / Engine Stop
    Faulted --> ShutDown: RemoveInput / Engine Stop
    ShutDown --> [*]
```

**Deterministic Shutdown SLA:** Calling `VideoSource::shutdown()` or `VideoEngine::shutdown()` sets an `AtomicBool` cancellation flag, closes child `ffmpeg` stdin/pipes (sending `q` / closing pipe handles on Windows and `SIGTERM` fallback after `500 ms`), and joins every spawned worker thread within **`<= 1_000 ms`** with zero zombie child processes and finalized recording container trailers.

### 6.4 Complete Error & Event Taxonomy (`VideoError` & `VideoEvent`)

```rust
use openmix_core::{InputId, StreamProtocol};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VideoError {
    #[error("invalid dimensions {width}x{height} for pixel format {format:?}")]
    InvalidDimensions { width: u32, height: u32, format: PixelFormat },

    #[error("invalid frame rate {num}/{den}: numerator and denominator must be > 0")]
    InvalidFrameRate { num: u32, den: u32 },

    #[error("frame buffer pool exhausted (limit {max_bytes} bytes)")]
    PoolExhausted { max_bytes: usize },

    #[error("media backend '{backend}' unavailable: {reason}")]
    BackendUnavailable { backend: &'static str, reason: String },

    #[error("external protocol plugin not registered for {0:?}")]
    PluginUnavailable(StreamProtocol),

    #[error("source not found: {0}")]
    SourceNotFound(InputId),

    #[error("source {id} does not support operation '{op}'")]
    UnsupportedSourceOperation { id: InputId, op: &'static str },

    #[error("capture device '{device_id}' not found or busy: {detail}")]
    DeviceOpenFailed { device_id: String, detail: String },

    #[error("media open/probe failed for '{redacted_target}': {reason}")]
    MediaProbeFailed { redacted_target: String, reason: String },

    #[error("title SVG template error: {reason}")]
    TitleRenderError { reason: String },

    #[error("encoder initialization failed across all fallbacks: {reason}")]
    EncoderInitFailed { reason: String },

    #[error("invalid stream channel {channel}: expected 1..=3")]
    StreamChannelOutOfRange { channel: u8 },

    #[error("insufficient disk space at '{path}': {available_bytes} bytes free (minimum {required_bytes})")]
    InsufficientDiskSpace { path: String, available_bytes: u64, required_bytes: u64 },

    #[error("recording I/O error at '{path}': {reason}")]
    RecordingIoError { path: String, reason: String },

    #[error("control queue full or engine shut down")]
    EngineDisconnected,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VideoEvent {
    DevicesEnumerated {
        capture_devices: Vec<CaptureDeviceDescriptor>,
        discovered_network: Vec<DiscoveredNetworkSource>,
        hw_capabilities: HwCapabilities,
    },
    HwAccelFallback {
        context: String,
        requested: String,
        selected: String,
        reason: String,
    },
    RecordingStarted { path: std::path::PathBuf, is_dual: bool },
    RecordingSegmentRotated { previous_path: std::path::PathBuf, new_path: std::path::PathBuf },
    RecordingStopped { path: std::path::PathBuf, duration_ms: u64, bytes_written: u64 },
    IsoRecordingStarted { active_inputs: Vec<InputId>, directory: std::path::PathBuf },
    IsoRecordingStopped { files_finalized: usize },
    LowDiskSpaceWarning { path: std::path::PathBuf, available_bytes: u64 },
    RecordingStoppedDiskFull { path: std::path::PathBuf },
}
```

---

## 7. Acceptance Criteria & Headless CI Test Matrix (Room B)

### 7.1 Explicit Acceptance Criteria (`AC-VID-01` .. `AC-VID-16`)

1. **`AC-VID-01` (Workspace Lint & Safety Gate):** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test -p openmix-video` pass on both `windows-latest` and `ubuntu-latest` without requiring C headers, `libclang`, `vcpkg`, physical cameras, display servers, or GPUs. All non-FFI modules enforce `#[forbid(unsafe_code)]`; all public types implement `Debug`.
2. **`AC-VID-02` (Zero-Drift Master Clock):** Across all 8 broadcast rates (`23.976`, `24`, `25`, `29.97`, `30`, `50`, `59.94`, `60` fps), `MasterClock::tick_offset_ns(100_000)` matches mathematical exact rational time within `<= 1 ns`, and telescoping `sum_{k=1..100_000} dt_us(k)` equals `us(100_000)` identically (`0 µs` cumulative drift).
3. **`AC-VID-03` (256-Byte Pitch & Zero-Allocation Steady State):** Every plane allocated by `FrameBufferPool` for all 7 `PixelFormat` variants has `stride_bytes % 256 == 0`. After warm-up of `N` buffers, acquiring, wrapping in `VideoFrame`, cloning `Arc` across consumers, and dropping performs **zero** heap allocations over 10,000 cycles.
4. **`AC-VID-04` (Deterministic Synthetic Generators):** `SmpteBars` matches SMPTE RP 219-1:2002 75% code values (`[191, 191, 191, 255]`, `[191, 191, 0, 255]`, ..., PLUGE sub-bars); `MovingSweep` stamps the exact 32-bit `tick_index` into `8x8` top-left macroblocks recoverable bit-for-bit after `Rgba8 -> Nv12` conversion and H.264 encode/decode.
5. **`AC-VID-05` (Cadence & Pulldown Determinism):** `FramePacer` produces exact `3, 2, 3, 2` presentation cadence for `24 -> 60 fps`, exact `2, 2, 2, 2` cadence for `30 -> 60 fps`, exact alternate-frame drop for `60 -> 30 fps`, and clean hold-last-frame (`frames_starved += 1`) on source underrun.
6. **`AC-VID-06` (A/V Sync Deadband & Resync):** `AvSyncController` performs zero corrective drops/holds inside the `±15 ms` deadband, phase-locks file playback video presentation to `ReferenceClock` within `±1` video frame period, and triggers clean queue flush + re-anchor when stream discontinuity exceeds `±250 ms`.
7. **`AC-VID-07` (Bounded Queue Policies):** Live queues (`CaptureDevice`, `ScreenCapture`, `NetworkStream`) never block producers under consumer stall (`Drop-Oldest`, queue length bounded to `capacity`, `frames_dropped_queue` exact); file playback queues apply lossless backpressure (`0` dropped frames) while remaining responsive (`< 25 ms`) to `Pause`, `Seek`, and `Shutdown`.
8. **`AC-VID-08` (Pure-Rust Still Image, Sequence & Vector Title):** `StillImageSource` and `ImageSequenceSource` decode PNG (with alpha), JPEG, and WebP via `image`; `TitleSource` renders SVG templates with `InputDynamicFields` text/color substitutions via `resvg`/`tiny-skia` into premultiplied `Rgba8` and caches static frames with `0` re-rasterizations until fields mutate.
9. **`AC-VID-09` (FFmpeg 8 Media Playback, Trim, Loop & `OnCompletion`):** `MediaFileSource` probes duration/audio capability (`ReportInputAudioCapability`), renders poster frame `0` while `Paused`, honors `mark_in_ms`/`mark_out_ms`, loops seamlessly when `loop_enabled == true`, and transitions to `InputState::Completed` (emitting `ReportInputPlayback`) when `loop_enabled == false`.
10. **`AC-VID-10` (Playlist & Slideshow Navigation):** `PlaylistSource` sequences heterogeneous video/image entries, honors `SelectPlaylistItem { id, index }` (`SPEC-01` R2), and holds still-image entries for their configured `duration_ms`.
11. **`AC-VID-11` (Capture & Screen Disconnect Resilience):** Simulated device unplug or timeout transitions source to `SourceHealth::Disconnected` while holding the last valid `Arc<VideoFrame>`, then automatically recovers to `SourceHealth::Ready` when the mock/OS device re-arrives.
12. **`AC-VID-12` (Hardware Accel Self-Healing Fallback):** When a requested hardware decoder or encoder (`D3d11va`, `Nvenc`, `Qsv`, `Amf`, `Vaapi`) fails initialization or is absent on headless CI, `openmix-video` emits `VideoEvent::HwAccelFallback` and automatically completes opening using `Software` without failing the command.
13. **`AC-VID-13` (Output Sink Fault Isolation & Shared-Encode Fan-Out):** Identical stream profiles share 1 encoder group (`1x` encode count for `2x` destinations); stalling Stream Channel 1's network writer causes `frames_dropped_network > 0` on Channel 1 while Stream Channel 2 and Program Recording drop **`0`** frames.
14. **`AC-VID-14` (Reconnect State Machine & Secret Redaction):** Transient stream socket failure transitions `Live -> Reconnecting { attempt: 1 } -> Connecting -> Live` following exponential backoff; no `VideoError`, `SourceHealth::Error`, `StreamStatus::Error`, or `Debug` output ever leaks plaintext SRT `passphrase` or RTMP `stream_key`.
15. **`AC-VID-15` (Crash-Safe MKV / fMP4 Recording & ISO Recorder):** Program recording (`Mkv` and `FragmentedMp4` with multi-bus audio tracks `Master` + `BusA`) and multi-input `IsoRecorder` produce valid, demuxable media files with monotonic A/V PTS; forced ungraceful writer termination on `FragmentedMp4` / `Mkv` preserves playability of all previously flushed GOP fragments; critical low-disk simulation finalizes the trailer cleanly before stopping.
16. **`AC-VID-16` (Clean Shutdown & Zero Zombie Processes):** Shutting down `VideoEngine` with active decoders, streams, and recorders terminates and joins all worker threads and child `ffmpeg` processes within `<= 1_000 ms`.

### 7.2 Deterministic Headless CI Test Matrix (`cargo test -p openmix-video`)

All 18 tests run headless on `windows-latest` and `ubuntu-latest` with zero GPUs, zero cameras, and zero display servers. Tests `VID-14..VID-18` invoke the local `ffmpeg` CLI binary when detected on `PATH` (pre-installed on GitHub Actions runners and developer workstations; if `ffmpeg` is absent in a minimal sandbox, they assert `VideoError::BackendUnavailable` cleanly and test the pipe framing parser via a deterministic mock child stream):

| Test ID | Suite | Scenario & Input | Deterministically Verified Assertion |
|---|---|---|---|
| `VID-01` | `clock.rs` | Step `MasterClock` (`ManualStep`) `100_000` ticks across all 8 `ALL_BROADCAST` rates (`23.976`..`60` fps) | `\|tick_offset_ns(100_000) - exact_ns\| <= 1`; `sum(dt_us) == exact_us`; zero overflow up to `u32::MAX` ticks (~2.2 years @ 60p). |
| `VID-02` | `pool.rs` | Allocate & drop `PooledFramePlanes` across all 7 `PixelFormat`s (`1920x1080`, `1280x720`, `642x362`), including 10k steady-state reuse cycles | `stride_bytes % 256 == 0` on every plane; pool slab count post-warmup remains constant (`0` new allocations); `PoolExhausted` returned cleanly past cap. |
| `VID-03` | `synthetic.rs` | Render `SmpteBars`, `ColorBars75`, `Checkerboard`, `Grid`, `SolidColor`, `Blank`, and 300 ticks of `MovingSweep` + 48 kHz clapper audio | Exact RP 219 pixel RGB/BT.709 YCbCr values; `MovingSweep` macroblock decoder recovers `0..300` exactly; clapper audio burst aligns with tick `0, 60, 120...` (`0` sample error). |
| `VID-04` | `cadence.rs` | Feed `24 fps`, `29.97 fps`, `30 fps`, and `60 fps` timestamped frames into `FramePacer` running at `60 fps` & `30 fps`, plus 5-tick starvation gap | `24->60` yields strict `3,2,3,2` repeats; `30->60` yields `2,2,2,2`; `60->30` drops exact odd frames; starvation holds last `Arc` pointer & increments `frames_starved == 5`. |
| `VID-05` | `av_sync.rs` | Drive `AvSyncController` with `±8 ms` jitter, `+60 ms` lead, `-60 ms` lag, and `+400 ms` PTS jump against mock `ReferenceClock` | `0` drops/holds at `±8 ms`; single-frame slew correction at `±60 ms`; queue flush + `av_resync_events == 1` at `+400 ms`. |
| `VID-06` | `queues.rs` | Push 50 frames into paused `LiveDropOldest` (`cap = 3`) vs `FileBackpressure` (`cap = 12`) queues | Live queue holds latest frames `47, 48, 49` (`dropped_queue == 47`, zero producer block); File queue blocks at 12 and delivers all 50 losslessly once drained. |
| `VID-07` | `still_and_seq.rs` | Generate in-memory PNG (with alpha), JPEG, and a 10-frame PNG directory sequence; open `StillImageSource` & `ImageSequenceSource` | Exact pixel RGBA roundtrip; sequence loops at `mark_out` when `loop_enabled`, transitions to `InputState::Completed` when `!loop_enabled`. |
| `VID-08` | `title_svg.rs` | Load built-in lower-third SVG template, poll 100 ticks static, then apply `UpdateDynamicFields` (`headline = "BREAKING"`, accent color) | Rasterizes 1x initially (`Premultiplied` `Rgba8`), `0` re-renders across 100 static polls, re-renders 1x on field update with changed pixels in text/bar bounding boxes. |
| `VID-09` | `capture_mock.rs` | Enumerate `MockCaptureBackend`, open `"mock://cam0"`, pull 30 frames, trigger simulated USB unplug for 5 ticks, then replug | `RefreshDevices` emits `DevicesEnumerated`; unplug emits `ReportSourceHealth(Disconnected)` & holds frame `29` without panic; replug emits `Ready` & resumes frames. |
| `VID-10` | `hwaccel_fallback.rs` | Request `EncoderPreference::Nvenc` and `HwDecoderKind::D3d11va` against injected failing hardware initializer | Automatically cascades to `Software`, emits `VideoEvent::HwAccelFallback`, and completes session creation with `Ok`. |
| `VID-11` | `router_isolation.rs` | Configure Stream 1 & Stream 2 with identical `1080p60 6Mbps` settings (shared encoder) + Recording (`25Mbps`); freeze Stream 1 mock socket | Shared encoder encodes each input frame only **1x**; Stream 1 increments `frames_dropped_network`; Stream 2 and Recording receive **100%** of frames (`0` drops). |
| `VID-12` | `reconnect_and_redact.rs` | Simulate RTMP/SRT socket drop on Channel 2 (`url = "srt://127.0.0.1:9999?passphrase=TopSecretKey123"`, `stream_key = "live_secret_xyz"`) | Emits `ReportStreamStatus` `Live -> Reconnecting { attempt: 1 } -> Connecting -> Live`; formatted `Debug`, `VideoError`, and status strings contain `"<REDACTED>"` and zero occurrences of `"TopSecretKey123"` or `"live_secret_xyz"`. |
| `VID-13` | `disk_guard.rs` | Inject mock filesystem reporting `200 MiB` free on start, and `3 GiB -> 1.5 GiB -> 200 MiB` during active recording | Pre-flight start returns `Err(InsufficientDiskSpace)`; mid-recording drop emits `LowDiskSpaceWarning`, then `RecordingStoppedDiskFull` + `CoreCommand::SetRecording { active: false }`. |
| `VID-14` | `ffmpeg_record_mkv_fmp4.rs` | Encode 60 frames of `MovingSweep` + `Master` (1 kHz) & `BusA` (440 Hz) audio into both `Mkv` and `FragmentedMp4`, then decode back via `MediaFileSource` | Both files demux 60 progressive frames at target resolution, monotonically increasing PTS, 2 distinct audio tracks, and `MovingSweep` binary macroblock stamps `0..60` match! |
| `VID-15` | `ffmpeg_crash_safety.rs` | Write 90 frames (`3` x `1s` GOPs) to `FragmentedMp4` & `Mkv`, simulate abrupt process crash before trailer (drop file handle without finalization) | `MediaFileSource` / `ffprobe` successfully opens the unfinalized file and recovers `>= 60` frames (all completed GOP fragments intact!). |
| `VID-16` | `ffmpeg_iso_recorder.rs` | Run `IsoRecorderManager` across 3 simultaneous synthetic inputs (`Slot 1` SMPTE, `Slot 2` Sweep, `Slot 3` Color) for 45 frames | Produces 3 independent valid `.mkv` files in target temp directory with isolated clean feeds and matching frame counts. |
| `VID-17` | `ffmpeg_srt_loopback.rs` | Probe `ffmpeg -protocols` for `srt`; when `libsrt` is compiled in, start Stream Channel 1 as `SrtListener` on `127.0.0.1:<ephemeral_port>` (`MovingSweep` 30 fps) and open `NetworkStreamSource` (`Srt` `mode=caller`); if distro `ffmpeg` lacks `--enable-libsrt`, exercise SRT query-param parser, redaction, and deterministic mock MPEG-TS loopback stream | Caller connects (`SourceHealth::Ready`), decodes live frames over loopback SRT (or mock MPEG-TS fallback when `libsrt` absent), and recovers valid `MovingSweep` frame stamps + audio PCM with zero CI flakiness! |
| `VID-18` | `playlist_and_shutdown.rs` | Run `VideoEngine` with active `PlaylistSource` (2 clips + 1 PNG slide), active stream, and active recorder; invoke `SelectPlaylistItem` then `shutdown()` | Playlist switches index cleanly, emits `ReportInputPlayback`, and `VideoEngine::shutdown()` joins all threads & child processes in `< 1_000 ms`. |

---

## Appendix A — Cross-Spec Type & Command Alignment Reference

| Contract Surface | Authoritative Owner | Exact Type / Variant Used in `openmix-video` (`SPEC-04`) |
|---|---|---|
| Input & Slot IDs | `openmix-core` (`SPEC-01` §1.2) | `openmix_core::{InputId, SlotNumber, FrameRate, ProductionSettings}` |
| Input Source Configs | `openmix-core` (`SPEC-01` §1.3) | `openmix_core::{InputKind, InputSourceConfig, TestPatternKind, ScreenCaptureTarget, StreamProtocol, PlaylistEntry}` |
| Playback & Health Feedback | `openmix-core` (`SPEC-01` §1.4, §6.2) | `CoreCommand::ReportInputPlayback`, `ReportSourceHealth`, `ReportInputAudioCapability`, `InputState`, `SourceHealth` |
| Title Dynamic Bindings | `openmix-core` (`SPEC-01` §1.5, §6.2) | `openmix_core::InputDynamicFields` (`SetInputTextField`, `SetInputImageField`, `SetInputColorField`) |
| Playlist Item Selection | `openmix-core` (`SPEC-01` R2 §6.2) | `CoreCommand::SelectPlaylistItem { id: InputId, index: usize }` |
| Output State & Channels | `openmix-core` (`SPEC-01` §1.1, §2.3, §6.2) | `StreamStatus`, `OutputRoutingSource`, `IsoRecorderState` (`SetRecording`, `SetRecordingPaused`, `SetStreaming { channel: Option<u8>, active }`, `ReportStreamStatus { channel: 1..=3, status }`, `SetIsoRecorder`, `SetIsoRecorderInputs`, `SetExternalOutput`) |
| Audio Buses & RT Rings | `openmix-core` & `openmix-audio` (`SPEC-05` §2.4, §7.1, §7.3) | `openmix_core::AudioBusId` (`Master`, `BusA`..`BusG`), bridged via `AudioBridgeFactory`, `AudioIngestStream` (`AudioInputProducer`), `AudioBusTap` (`AudioBusConsumer`), and `ReferenceClock` (`AudioClock`) |
| Compositor Pixel & Surface | `openmix-compositor` (`SPEC-03` §2, §6) | `PixelFormat::{Rgba8, Bgra8, Nv12, Yuv420p, Uyvy, Yuy2, P010Le}`, `ROW_PITCH_ALIGNMENT = 256`, `AlphaMode::Premultiplied`, `CompositorFrameSink`, `CompositorOutputTap` |
| UI Video Dispatch & Telemetry | `openmix-ui` (`SPEC-06` §2.4, §5.3, Appendix A) | `VideoCommand::{RefreshDevices, UpdateOutputConfig { config: OutputSinkConfig }, ...}`, `TelemetrySnapshot.dropped_encoder` |
