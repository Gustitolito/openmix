# Spec 03 — `openmix-compositor`: GPU Pipeline, Color Science, Transitions, Overlays & Multiview

- **Status:** Wave 1 Clean-Room Specification (M0 — v1.0)
- **Crate:** `crates/openmix-compositor`
- **License:** Apache-2.0 (100% Original Clean-Room Formulation)
- **Target Rust Edition:** 2024 (`unsafe_code = "warn"` with zero manual `unsafe` blocks; `missing_debug_implementations = "warn"` clean; `clippy::pedantic` clean)
- **GPU Stack:** `wgpu` targeting DirectX 12 & Vulkan (Windows primary), Vulkan (Linux desktop & Lavapipe headless CI), Metal (macOS), and DX12 WARP (Windows headless CI)

---

## 0. Scope, Clean-Room Posture & Cross-Crate Alignment

`openmix-compositor` is the deterministic, zero-allocation-hot-path **GPU rendering, color-processing, transition, downstream-keying, and multiview engine** of OpenMix. On every Master Production Clock tick, it consumes an immutable `Arc<StudioSnapshot>` and `Arc<AudioMeterFrame>` from `openmix-core`, ingests decoded/synthetic video planes, composites all active switcher buses (`MixId::Main` and `MixId::Mix2..Mix4`), applies downstream `OverlayChannel::Channel1..Channel4` and `FadeToBlack`, renders the configurable Multiview monitor wall, exposes zero-copy `wgpu::TextureView` handles to `openmix-ui`, and schedules non-blocking GPU-to-CPU frame readbacks for `openmix-video` recording and streaming sinks.

### 0.1 Clean-Room & Capability Invariants

1. **100% First-Principles Clean-Room Formulation:** Every render-graph data structure, uniform ABI layout, WGSL shader snippet, color-space conversion matrix, chroma/luma key equation, 3D perspective transition model, and procedural HUD layout in this specification is derived strictly from public broadcast standards (ITU-R BT.601-7, ITU-R BT.709-6, IEC 61966-2-1 sRGB), Porter-Duff compositing algebra, and projective computer graphics.
2. **All Broadcast Features Unconditionally Unlocked:** There are no feature tiers, watermarks, resolution locks, or bus caps. All 4 Mixes (`Main`, `Mix2..Mix4`), 19 transition variants, 4 downstream Overlay channels, 10-layer per-input MultiView composition, Chroma/Luma keying, 3-way Color Correction, Multiview layouts, and hardware/software readback pipelines are available unconditionally.
3. **Migration from Bootstrap Skeleton:** The placeholder `TransitionKind` enum currently in `crates/openmix-compositor/src/lib.rs` is superseded by `openmix_core::TransitionKind` (all 19 variants defined in `01-core-state-presets.md` §3.1). Room B shall delete the duplicate placeholder enum and import canonical domain types directly from `openmix_core`.

### 0.2 Crate Dependency Budget & Canonical External Types

`crates/openmix-compositor/Cargo.toml` depends only on `openmix-core` within the workspace (keeping `openmix-compositor` and `openmix-video` decoupled as sibling crates per `ARCHITECTURE.md`):

- `openmix-core` (workspace) — canonical domain identifiers, state snapshots, and meter structs
- `wgpu` — cross-platform GPU device, queue, render/compute pipelines, and staging buffers
- `bytemuck` (features: `["derive"]`) — compile-time verified `Pod + Zeroable` uniform structs without manual `unsafe` code
- `thiserror` — typed `CompositorError` definitions
- `tracing` — structured non-allocating / throttled diagnostics

**Canonical Types Imported from `openmix-core` (`01-core-state-presets.md`) — Never Redefined Locally:**
- **Identity & Indexing:** `InputId(Uuid)`, `SlotNumber(NonZeroU32)` (`1..=N`), `LayerSlot` (`L1 = 1 .. L10 = 10`, array index `(slot as usize) - 1` in `0..10`), `MixId` (`Main = 0, Mix2 = 1, Mix3 = 2, Mix4 = 3`), `OverlayChannel` (`Channel1 = 1 .. Channel4 = 4`, array index `0..4`), `StingerSlot` (`Stinger1 = 1 .. Stinger4 = 4`), `AudioBusId` (`Master = 0, BusA = 1 .. BusG = 7`).
- **Per-Input Visual Pipeline:** `InputRecord`, `InputKind`, `InputSourceConfig`, `TestPatternKind`, `Transform2D3D`, `CropRect`, `AspectFitMode` (`Letterbox`, `Cover`, `Stretch`, `PixelExact`), `BorderConfig`, `LayerConfig`, `LayerStack`, `ChromaKeyConfig`, `LumaKeyConfig`, `ColorCorrectionConfig`.
- **Switcher, Transitions & Overlays:** `StudioSnapshot`, `StudioStore`, `MixBusState`, `TransitionKind` (all 19 variants), `ActiveTransition`, `TransitionDirection`, `TransitionDriver`, `StingerConfig`, `FadeToBlackState`, `OverlayChannelState`, `OverlayState`, `OverlayLayout`, `TallyState`, `OverlayMask`, `OutputRoutingSource`.
- **Audio Metering:** `AudioMeterFrame`, `StereoMeterReading` (`peak_left`, `peak_right`, `rms_left`, `rms_right`, `clip`).

**Canonical Types Exported by `openmix-compositor` for `openmix-ui` (`06-studio-ui-ux.md`) and `openmix-app`:**
- `SurfaceTarget`, `SharedTextureHandle`, `UiTextureShare`, `CompositorContext`, `CompositorConfig`, `CompositorError`, `CompositorFrameView<'a>`, `VideoPlaneRef<'a>`, `CompositorPixelFormat`, `ColorMatrix`, `ColorRange`, `AlphaMode`, `ChromaSiting`, `MultiviewConfig`, `MultiviewLayout`, `MultiviewCellSource`, `ReadbackFormat`, `ReadbackFrame`, `TickOutcome`.

---

## 1. GPU Pipeline & Render Graph Architecture

### 1.1 `wgpu` Backend Selection, Adapter Ranking & Portable Limits

`openmix-compositor` supports two initialization modes sharing an identical rendering pipeline:

1. **Shared Windowed Mode (`CompositorContext::from_shared_device`):** `openmix-app` initializes `eframe` with `wgpu` configured for surface compatibility, then passes the shared `Arc<wgpu::Device>` and `Arc<wgpu::Queue>` into `CompositorContext`. Compositor command buffers are submitted on the shared `wgpu::Queue` strictly **before** `egui_wgpu` submits the UI pass each frame, ensuring zero-copy GPU visibility without CPU-GPU fences or stalls.
2. **Standalone / Headless Mode (`CompositorContext::new_headless`):** Creates a headless `wgpu::Instance` (`Backends::DX12 | Backends::VULKAN | Backends::METAL`, no window or surface) for dedicated switcher servers, benchmarks, and deterministic CI tests.

**Deterministic Adapter Selection Order:**
- **OS Backend Preference:**
  - Windows: `Backends::DX12` primary, `Backends::VULKAN` secondary.
  - Linux: `Backends::VULKAN`.
  - macOS: `Backends::METAL`.
- **Device Type Ranking (within backend):** `DiscreteGpu` > `IntegratedGpu` > `VirtualGpu` > `Cpu` (unless `config.adapter_selector == AdapterSelector::SoftwareFallback`, which inverts priority to select `Cpu` / software rasterizers — **Windows DX12 WARP** or **Linux Vulkan Lavapipe** — deterministically for headless CI). Ties break deterministically by `(vendor_id, device_id, name)`.
- If `enumerate_adapters` returns no software adapter when `config.adapter_selector == AdapterSelector::SoftwareFallback`, call `request_adapter` with `force_fallback_adapter: true` and re-verify required limits. If device creation fails on the top candidate, iterate to the next eligible adapter before returning `CompositorError::NoSuitableAdapter`.

**Baseline Feature & Limit Contract (Software-Adapter Safe):**
- `required_features`: `wgpu::Features::empty()`. No native multi-planar NV12 sampling, bindless texture arrays, push constants, storage-texture read-write, or timestamp queries are required on the baseline path so WARP and Lavapipe always succeed. (`TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES` or compute/timestamp features may only be requested as strictly optional enhancements).
- `required_limits`: `wgpu::Limits::default()` verified against `ProductionSettings { width, height }` (`max_texture_dimension_2d >= max(width, height)`), `sample_count = 1`, `min_uniform_buffer_offset_alignment` (typically `256`), and filterable/blendable `Rgba16Float` single-sample color attachments (guaranteed by core WebGPU/wgpu). Oversized rasters exceeding adapter limits are rejected upfront with `CompositorError::UnsupportedResolution`.

```rust
use std::sync::Arc;
use openmix_core::{
    AudioMeterFrame, FrameRate, InputId, MixId, OutputRoutingSource, StudioSnapshot,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterSelector {
    Auto,
    SoftwareFallback,
    SubstringName(String),
    VendorDevice { vendor_id: u32, device_id: u32 },
}

#[derive(Debug, Clone)]
pub struct CompositorConfig {
    pub width: u32,                        // default: 1920 (64..=7680)
    pub height: u32,                       // default: 1080 (64..=4320)
    pub frame_rate: FrameRate,             // default: 60/1
    pub adapter_selector: AdapterSelector, // default: AdapterSelector::Auto
    pub max_inputs_capacity: usize,        // default: 64 (initial pre-sized slab capacity)
    pub max_vram_bytes: Option<u64>,       // default: None (when Some(cap), checked against estimated pool VRAM)
    pub thumbnail_width: u32,              // default: 320
    pub thumbnail_height: u32,             // default: 180
    pub enable_aux_mixes: [bool; 3],       // default: [true, true, true] for Mix2..Mix4
    pub external_route: OutputRoutingSource,
    pub readback_format: Option<ReadbackFormat>, // None disables GPU->CPU readback ring
    pub multiview: MultiviewConfig,
}

#[derive(Debug, thiserror::Error)]
pub enum CompositorError {
    #[error("no eligible wgpu adapter found matching selector {selector:?}")]
    NoSuitableAdapter { selector: AdapterSelector },

    #[error("failed to create wgpu device: {message}")]
    DeviceRequestFailed { message: String },

    #[error("production resolution {width}x{height} exceeds adapter max_texture_dimension_2d ({max_dim})")]
    UnsupportedResolution { width: u32, height: u32, max_dim: u32 },

    #[error("estimated VRAM budget ({required_bytes} B) exceeds configured cap ({cap_bytes} B)")]
    VramBudgetExceeded { required_bytes: u64, cap_bytes: u64 },

    #[error("invalid video frame geometry or plane byte bounds for input {input_id}: {reason}")]
    InvalidFrameLayout { input_id: InputId, reason: &'static str },

    #[error("plane {plane_index} stride {stride} is smaller than active row bytes {row_bytes}")]
    InvalidPlaneStride { plane_index: usize, stride: usize, row_bytes: usize },

    #[error("shader module or pipeline validation failed: {stage}")]
    ShaderValidationFailed { stage: &'static str },

    #[error("GPU device lost; compositor context requires rebuild")]
    DeviceLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TickOutcome {
    pub tick_id: u64,
    pub deadline_pts_ns: u64,
    pub submitted: bool,
    pub uploaded_inputs: u32,
    pub readback_scheduled: bool,
    pub readback_harvested: u32,
    pub dropped_output_ring_full: u64,
    pub dropped_readback_ring_full: u64,
    pub cyclic_edges_suppressed: u32,
}

#[derive(Debug)]
pub struct CompositorContext {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    limits: wgpu::Limits,
    config: CompositorConfig,
    pipelines: PipelineCache,
    resources: ResourcePool,
}

impl CompositorContext {
    /// Initializes the compositor sharing an existing `wgpu::Device` & `wgpu::Queue` (e.g. from `eframe`).
    pub fn from_shared_device(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        config: CompositorConfig,
    ) -> Result<Self, CompositorError>;

    /// Initializes a standalone headless `wgpu` instance, adapter, device, and resource pool.
    pub fn new_headless(config: CompositorConfig) -> Result<Self, CompositorError>;

    /// Validates plane strides/bounds and stages an input video frame for upload on the next `render_tick`.
    pub fn submit_input_frame(
        &mut self,
        input_id: InputId,
        frame: CompositorFrameView<'_>,
    ) -> Result<(), CompositorError>;

    /// Marks an `InputId`'s GPU textures for safe retirement and zero-clear recycling.
    pub fn remove_input(&mut self, input_id: InputId);

    /// Executes all 7 deterministic render-graph phases for `tick_id`.
    pub fn render_tick(
        &mut self,
        tick_id: u64,
        snapshot: &StudioSnapshot,
        meters: &AudioMeterFrame,
    ) -> Result<TickOutcome, CompositorError>;

    /// Returns the most recently completed output `TextureView` bundle (`None` before the first completed tick).
    #[must_use]
    pub fn outputs(&self) -> Option<CompositorOutputs>;

    /// Harvests the next completed non-blocking CPU readback frame in monotonic `tick_id` order.
    pub fn try_pop_readback(&mut self) -> Option<ReadbackFrame>;

    /// Reconfigures the master production canvas resolution (`width x height`), bumping `SharedTextureHandle` generations.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), CompositorError>;

    /// Updates Multiview layout, cell routing overrides, and HUD visibility flags.
    pub fn set_multiview_config(&mut self, multiview: MultiviewConfig);

    #[must_use]
    pub fn device(&self) -> &Arc<wgpu::Device>;

    #[must_use]
    pub fn queue(&self) -> &Arc<wgpu::Queue>;

    #[must_use]
    pub fn config(&self) -> &CompositorConfig;
}

impl UiTextureShare for CompositorContext {
    fn surface_handles(&self) -> Arc<[SharedTextureHandle]>;
}
```

### 1.2 Master Frame Clock & 7-Phase Deterministic Render Graph

For tick index `n` (`tick_id: u64`) at rational frame rate `N / D` (`FrameRate { num: N, den: D }`), the production deadline timestamp in integer nanoseconds from session epoch is:

$$\text{deadline\_ns}(n) = \left\lfloor \frac{n \cdot D \cdot 1\,000\,000\,000}{N} \right\rfloor \quad (\text{computed via } u128 \text{ integer arithmetic})$$

Supported standard broadcast frame rates (`24000/1001`, `24/1`, `25/1`, `30000/1001`, `30/1`, `50/1`, `60000/1001`, `60/1`) accumulate **zero** floating-point drift over multi-day 24/7 operation. Never advance transition progress by counting rendered GPU frames — `openmix-compositor` renders the exact declarative state present in `snapshot: &StudioSnapshot` for `tick_id`. Duplicate or stale `tick_id <= last_tick_id` within the same session epoch are ignored as safe no-ops.

For each live/file input queue, the compositor selects the newest queued frame whose `pts_ns <= deadline_ns(n)` (latest arrival wins equal PTS), retains future frames (`pts_ns > deadline_ns(n)`) in the input queue, and repeats the input's last normalized texture if no new frame has arrived.

Each `render_tick(tick_id, snapshot, meters)` executes **7 strictly ordered phases**:

```text
[Phase 1: Reconcile & Upload]  Poll non-blocking map/work completions; match InputId slabs;
                               row-pad & upload only dirty input planes + 1 consolidated Uniform Arena write.
              |
              v
[Phase 2: Input Normalize]     Per dirty input: unpack RGBA/BGRA/NV12/I420/UYVY/YUY2 -> YUV-to-RGB
                               -> Chroma Key + Spill + Luma Key -> 3-Way Color Grade
                               -> Linear Premultiplied Rgba16Float normalized input surface.
              |
              v
[Phase 3: Input LayerStack]    Iterative topological order (leaves first): compose base input + visible
                               LayerSlot::L1..L10 (with 2D/3D DVE transform, crop & SDF border)
                               -> per-input composed Rgba16Float canvas + 320x180 downscaled UI thumbnail.
              |
              v
[Phase 4: Bus Composition]     Compose Auxiliary Mix2..Mix4 first (so InputSourceConfig::Mix re-entry
                               inputs have fresh current-tick textures!), then Main Clean Preview and
                               Main Clean Program (or ActiveTransition(from, to, progress)).
              |
              v
[Phase 5: Main Downstream]     Main Preview += Previewing Overlays (1..4 in numeric order).
                               Main Program += Active Overlays (Channel1 -> Channel2 -> Channel3 -> Channel4)
                                            -> Fade-To-Black (FTB) multiplier.
              |
              v
[Phase 6: Multiview & Aux]     Render Multiview monitor wall (cells, safe guides, label strip, glyph atlas,
                               stereo Peak/RMS bars, tally borders & overlay badges) + External route view.
              |
              v
[Phase 7: Deliver & Readback]  Encode sRGB display outputs, copy completed views to stable UI display
                               surfaces, enqueue async staging readback copy (RGBA8 or GPU NV12), submit
                               1 CommandBuffer to wgpu::Queue, and atomically publish OutputRing generation.
```

**Render-Pass Attachment & Hazard Rules:**
- Within every `wgpu::RenderPass`, no texture subresource is ever simultaneously bound as `TEXTURE_BINDING` and `RENDER_ATTACHMENT`.
- Empty buses (`program == None` or `preview == None`) clear to opaque black `(0.0, 0.0, 0.0, 1.0)`. Intermediate input and layer canvases clear to transparent black `(0.0, 0.0, 0.0, 0.0)` so 3D DVE card borders, perspective tilts, `Merge` layer morphs, and PiP overlays preserve clean alpha edges. Final Program, Preview, Multiview, and Aux outputs flatten over opaque black (`a = 1.0`).

### 1.3 Double/Triple-Buffered `OutputRing` (`N = 3`)

Every output bus (`Program(Main)`, `Preview(Main)`, `Multiview`, `Aux/External`, and enabled `Program(Mix2..4)` / `Preview(Mix2..4)`) uses a 3-slot ring (`N = 3`):

- **Slot States & Atomic Lease Pinning:** Each slot `i in 0..3` holds its pre-allocated `wgpu::Texture`, `Arc<wgpu::TextureView>`, `generation: u64`, `tick_id: u64`, `submission_index: Option<wgpu::SubmissionIndex>`, and atomic `reader_pins: AtomicU32`.
- **Write-Slot Selection:** At the start of a tick, the compositor claims a slot `write_idx` satisfying:
  1. `write_idx != published_idx` (never overwrite the most recently published frame),
  2. `reader_pins == 0` (no active `OutputLease` or pending UI/readback copy holds the slot), and
  3. Any prior GPU submission writing or reading that slot has completed.
- With `N = 3`, one slot can be held by a consumer (`reader_pins > 0`), one slot holds `published_idx`, and the third slot is guaranteed free for `write_idx` under normal steady-state pacing. If all 3 slots are simultaneously pinned by stalled consumers, the compositor skips writing that optional sink, increments `dropped_output_ring_full`, and keeps `published_idx` intact without blocking.

### 1.4 Zero-Allocation Steady-State Hot-Path Contract

Once `ResourcePool` is warmed up for the current input count and canvas resolution, `CompositorContext::render_tick` executes with **zero heap allocations** on the compositor decision/encoding path:

1. **Pre-Allocated Uniform Arena with Dynamic Offsets:** All per-draw uniform records (`GradeKeyUniforms`, `PlacementUniforms`, `TransitionUniforms`, `HudInstanceRecord`) are packed into a pre-allocated CPU byte slab (`Vec<u8>` with fixed capacity) at offsets aligned to `limits.min_uniform_buffer_offset_alignment` (e.g., `256` bytes), mirrored into a triple-buffered `wgpu::Buffer` (`UNIFORM | COPY_DST`). Each bind group binds a single record's `size_of::<T>()` with `has_dynamic_offset: true` (never the entire arena as one giant uniform struct), and **one** `queue.write_buffer` uploads the contiguous used span for the tick prior to `queue.submit`.
2. **Pre-Built BindGroups & Pipelines:** All `RenderPipeline` variants, `Sampler` handles (`clamp_linear`, `clamp_nearest`), and per-slab `BindGroup` descriptors are cached in `PipelineCache` and `ResourcePool` at startup or when an input slab is created/resized — never inside steady-state `render_tick`.
3. **Pre-Sized Row-Padding Scratch Buffer:** Uploads with non-256-byte-aligned row pitches copy into a reusable pre-allocated staging scratch buffer (`UploadScratchArena`) before `queue.write_texture`, avoiding per-frame `Vec<u8>` allocations.
4. **Amortized Off-Hot-Path Slab Expansion:** `ResourcePool` pre-allocates capacity for `max_inputs_capacity` (default `64`) inputs and HUD glyph instances (`4096` quads). If a production dynamically grows past `max_inputs_capacity`, slab reallocation is performed on a background resource-preparation task and swapped in at a tick boundary; until ready, newly added excess inputs render as transparent blank while existing inputs render with zero interruption.
5. **wgpu Backend Driver Isolation:** Because internal `wgpu` backend drivers (DX12/Vulkan command allocators) may perform driver-internal small allocations during `create_command_encoder` / `queue.submit`, `openmix-compositor` cleanly separates `CompositorPlan::prepare_tick` (pure Rust render-graph scheduling, topological sort, uniform arena packing, and fixed-capacity draw-packet generation — **strictly 0 Rust heap allocations**, verified by `AC-COMP-02`) from `GpuBackendExecutor::execute_packet` (submitting the pre-built fixed-capacity draw packet to `wgpu::Device` / `wgpu::Queue`).

### 1.5 `InputTexturePool` Lifecycle & Fallback Semantics

`InputTexturePool` maps `InputId` to a pooled `InputSlab` keyed by `(CompositorPixelFormat, width, height)`:

- **Built-In Procedural & Audio-Only Inputs (Zero Video Upload Required):**
  - `InputSourceConfig::Blank`, `InputSourceConfig::AudioFile { .. }`, and `InputSourceConfig::AudioDevice { .. }`: resolve directly to a shared immutable `1x1` transparent texture `(0, 0, 0, 0)` (appearing as opaque black when selected alone on a bus while displaying live `AudioMeterFrame` stereo bars and labels in Multiview).
  - `InputSourceConfig::Color { rgba }`: resolves via uniform color / `1x1` sRGB texture without requiring frames from `openmix-video`.
  - `InputSourceConfig::TestPattern { pattern, animated }`: uses uploaded frames when `openmix-video` supplies them, or falls back to a built-in deterministic procedural WGSL generator (`SmpteBars`, `ColorBars75`, `Checkerboard`, `MovingSweep`, `Grid`) driven by `snapshot.clock_us` so `openmix-compositor` can render full productions standalone in headless tests.
- ** Missing / Disconnected / Removed Frames:**
  - Newly added media/capture input before its first uploaded frame: renders transparent black `(0, 0, 0, 0)` (appearing as opaque black on a bare Program bus).
  - Live source entering `SourceHealth::Disconnected | Error(_)` after having uploaded frames: freezes and repeats the **last complete normalized frame** for that `(InputId, epoch)` until a new frame arrives, the input is reset, or the input is removed.
  - Removed `InputId` or recycled slab: slab textures are returned to the free list **only** after their last referencing `SubmissionIndex` completes, and are explicitly cleared to `(0, 0, 0, 0)` before reassignment so a previous input's pixels can **never** leak into a new input.
  - Resolution or pixel-format change on an existing `InputId` (e.g., adaptive network stream): allocates/claims a matching slab for the new geometry and switches atomically only once all planes of the first frame in the new geometry validate and upload completely.

---

## 2. Color Spaces, Pixel Formats & Premultiplied Alpha Pipeline

### 2.1 Input Upload Formats, Plane Topologies & 256-Byte Row Alignment

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositorPixelFormat {
    Rgba8,
    Bgra8,
    Nv12,
    Yuv420p, // I420 planar 4:2:0
    Uyvy,    // Packed 4:2:2: [Cb0, Y0, Cr0, Y1]
    Yuy2,    // Packed 4:2:2 (YUYV): [Y0, Cb0, Y1, Cr0]
    P010Le,  // Semi-planar 10-bit 4:2:0 in 16-bit LE words (MSB-aligned; unpacked to 8-bit/16-bit unorm on upload)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorMatrix {
    #[default]
    Bt709,        // Kr = 0.2126, Kb = 0.0722 (HD/UHD default for height > 576)
    Bt601,        // Kr = 0.2990, Kb = 0.1140 (SD fallback for height <= 576)
    Bt2020,       // Kr = 0.2627, Kb = 0.0593 (UHD SDR/10-bit ingest compatibility with openmix-video)
    SrgbIdentity, // Identity RGB for Rgba8 / Bgra8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorRange {
    #[default]
    Limited, // Y in [16, 235], Cb/Cr in [16, 240]
    Full,    // Y in [0, 255], Cb/Cr in [0, 255] centered at 128
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,        // Force alpha = 1.0 (all YUV formats, RGB capture without alpha)
    Straight,      // RGB is unassociated; compositor premultiplies after linearizing
    Premultiplied, // RGB is already multiplied by alpha in encoded space
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChromaSiting {
    #[default]
    Centered,   // MPEG-2 / H.264 default for 4:2:0: horizontally left or centered; see §2.2
    CositedLeft, // Standard BT.601/BT.709 4:2:2 cosited with even luma sample
}

#[derive(Debug, Clone, Copy)]
pub struct VideoPlaneRef<'a> {
    pub data: &'a [u8],
    pub offset: usize,
    pub stride: usize, // Bytes per row in producer buffer (>= active row_bytes)
}

#[derive(Debug, Clone, Copy)]
pub struct CompositorFrameView<'a> {
    pub width: u32,
    pub height: u32,
    pub pts_ns: u64,
    pub format: CompositorPixelFormat,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    pub alpha: AlphaMode,
    pub siting: ChromaSiting,
    pub planes: &'a [VideoPlaneRef<'a>], // 1 plane (RGBA/BGRA/UYVY/YUY2), 2 (NV12/P010Le), or 3 (YUV420P)
}
```

Let $C_w = \lceil W / 2 \rceil = (W + 1) / 2$ and $C_h = \lceil H / 2 \rceil = (H + 1) / 2$ so odd dimensions never truncate edge pixels:

| `CompositorPixelFormat` | Plane Count | GPU Texture Topologies (`wgpu::TextureFormat`) | Active `row_bytes` per Plane |
| :--- | :---: | :--- | :--- |
| `Rgba8` | 1 | Plane 0: `W × H` `Rgba8Unorm` (or `Rgba8UnormSrgb` for `Straight`/`Opaque` bypass) | `4 * W` |
| `Bgra8` | 1 | Plane 0: `W × H` `Bgra8Unorm` (or `Bgra8UnormSrgb` for `Straight`/`Opaque` bypass) | `4 * W` |
| `Nv12` | 2 | Plane 0 (Y): `W × H` `R8Unorm`; Plane 1 (UV): `C_w × C_h` `Rg8Unorm` (`r = Cb, g = Cr`) | Plane 0: `W`; Plane 1: `2 * C_w` |
| `Yuv420p` | 3 | Plane 0 (Y): `W × H` `R8Unorm`; Plane 1 (U): `C_w × C_h` `R8Unorm`; Plane 2 (V): `C_w × C_h` `R8Unorm` | Plane 0: `W`; Planes 1–2: `C_w` |
| `Uyvy` | 1 | Plane 0: `C_w × H` `Rgba8Unorm` (`r = Cb0, g = Y0, b = Cr0, a = Y1` macro-pixel) | `4 * C_w` |
| `Yuy2` | 1 | Plane 0: `C_w × H` `Rgba8Unorm` (`r = Y0, g = Cb0, b = Y1, a = Cr0` macro-pixel) | `4 * C_w` |
| `P010Le` | 2 | Baseline (`Features::empty()`): MSB-unpacked (`u16_le >> 8`) into `W × H` `R8Unorm` (Y) + `C_w × C_h` `Rg8Unorm` (UV) | Source Plane 0: `2 * W`; Source Plane 1: `4 * C_w` |

**Checked Upload Validation & 256-Byte Row Alignment:**
1. Validate every plane using checked integer arithmetic (`checked_mul`, `checked_add`): `width > 0`, `height > 0`, `plane.stride >= row_bytes`, and `plane.data.len() >= plane.offset + plane.stride * (plane_rows - 1) + row_bytes`. Any malformed frame is rejected atomically with `CompositorError::InvalidFrameLayout` / `InvalidPlaneStride` without touching existing GPU textures.
2. `wgpu` requires `bytes_per_row` to be a multiple of `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` (`256` bytes) whenever `plane_rows > 1`:
   $$P = (\text{row\_bytes} + 255) \ \& \ \sim 255$$
   If `plane.stride == P`, upload directly from `&plane.data[plane.offset..]`. Otherwise, copy `row_bytes` per line into `UploadScratchArena` at row pitch `P` (zeroing padding bytes `[row_bytes..P]`) and invoke `queue.write_texture` with `bytes_per_row: Some(P)`. (Note: `openmix-video`'s `FrameBufferPool` in `04-video-io-streaming.md` §1.1 natively aligns all decoded plane strides to `256` bytes, taking the fast zero-copy direct `write_texture` branch automatically! For `P010Le`, `UploadScratchArena` shifts the MSB-aligned 16-bit words `word >> 8` into `Nv12` `R8Unorm`/`Rg8Unorm` on baseline adapters when `R16Unorm` texture features are unavailable.)
3. **Zero-Copy Bridge with `openmix-video` (`04-video-io-streaming.md` §1.2):** `openmix-app` implements `openmix_video::bridge::CompositorFrameSink` by mapping each incoming `Arc<VideoFrame>` (`PixelFormat`, `ColorSpace::{Bt601, Bt709, Bt2020, Srgb}`, `ColorRange`, `ChromaLocation::{Left -> CositedLeft, Center -> Centered}`, `PooledFramePlanes`) into a zero-copy `CompositorFrameView<'_>` queued for the target `InputId`, and `clear_input(id)` releases the input's `InputTexturePool` entry.

### 2.2 GPU YUV-to-RGB Conversion Math & Packed 4:2:2 Reconstruction (WGSL)

**ITU-R Color Matrices (`matrix_id`: `0 = Bt709`, `1 = Bt601`, `2 = Bt2020`):**
- **ITU-R BT.709 (HD/UHD default):** $K_r = 0.2126, \quad K_b = 0.0722, \quad K_g = 1 - K_r - K_b = 0.7152$
- **ITU-R BT.601 (SD):** $K_r = 0.2990, \quad K_b = 0.1140, \quad K_g = 1 - K_r - K_b = 0.5870$
- **ITU-R BT.2020 (UHD non-constant luminance):** $K_r = 0.2627, \quad K_b = 0.0593, \quad K_g = 1 - K_r - K_b = 0.6780$

**Range Normalization (from 8-bit normalized texture values $y_{\text{raw}}, u_{\text{raw}}, v_{\text{raw}} \in [0, 1]$):**
- **Studio / Limited Range:**
  $$Y' = \frac{255 \cdot y_{\text{raw}} - 16}{219}, \qquad C_b = \frac{255 \cdot u_{\text{raw}} - 128}{224}, \qquad C_r = \frac{255 \cdot v_{\text{raw}} - 128}{224}$$
- **Full Range:**
  $$Y' = y_{\text{raw}}, \qquad C_b = \frac{255 \cdot u_{\text{raw}} - 128}{255}, \qquad C_r = \frac{255 \cdot v_{\text{raw}} - 128}{255}$$

**Exact Inverse Y'CbCr-to-R'G'B' Reconstruction:**
$$R' = \text{clamp}\!\left(Y' + 2(1 - K_r) C_r,\ 0,\ 1\right)$$
$$B' = \text{clamp}\!\left(Y' + 2(1 - K_b) C_b,\ 0,\ 1\right)$$
$$G' = \text{clamp}\!\left(\frac{Y' - K_r \cdot (Y' + 2(1 - K_r) C_r) - K_b \cdot (Y' + 2(1 - K_b) C_b)}{K_g},\ 0,\ 1\right)$$

**Chroma Siting & Packed 4:2:2 Horizontal Interpolation:**
- At integer luma pixel $(x, y) \in [0, W) \times [0, H)$, luma center is $(x + 0.5, y + 0.5)$.
- **4:2:0 Planar / NV12:** For `ChromaSiting::Centered`, chroma texel index is $((x - 0.5)/2, (y - 0.5)/2)$, sampled bilinearly with `AddressMode::ClampToEdge` at normalized UV $\left(\frac{(x - 0.5)/2 + 0.5}{C_w},\ \frac{(y - 0.5)/2 + 0.5}{C_h}\right)$. For `CositedLeft`, horizontal chroma index is $(x / 2.0)$ so UV is $\left(\frac{x/2.0 + 0.5}{C_w},\ \frac{(y - 0.5)/2 + 0.5}{C_h}\right)$.
- **Packed 4:2:2 (`Uyvy` / `Yuy2`):** Macro-pixel $m = \lfloor x / 2 \rfloor$ holds two exact luma samples ($Y_0$ for even $x$, $Y_1$ for odd $x$) and one chroma pair $(C_b, C_r)$. Under default `CositedLeft` 4:2:2 siting, even pixels $x = 2m$ take macro-pixel $m$'s chroma directly, while odd pixels $x = 2m + 1$ interpolate $0.5 \cdot C(m) + 0.5 \cdot C(\min(m + 1, C_w - 1))$:

```wgsl
fn unpack_422_ycbcr(
    macro_tex: texture_2d<f32>,
    xy: vec2<i32>,
    is_uyvy: bool,
    centered_chroma: bool,
) -> vec3<f32> {
    let macro_w = i32(textureDimensions(macro_tex).x);
    let pair = textureLoad(macro_tex, vec2<i32>(xy.x / 2, xy.y), 0);
    let is_odd = (xy.x & 1) != 0;

    // UYVY: (Cb0, Y0, Cr0, Y1) -> r=Cb, g=Y0, b=Cr, a=Y1
    // YUY2: (Y0, Cb0, Y1, Cr0) -> r=Y0, g=Cb, b=Y1, a=Cr
    let y_uyvy = select(pair.g, pair.a, is_odd);
    let y_yuy2 = select(pair.r, pair.b, is_odd);
    let y_raw = select(y_yuy2, y_uyvy, is_uyvy);

    let chroma_pos = (f32(xy.x) - select(0.0, 0.5, centered_chroma)) * 0.5;
    let i0 = i32(floor(chroma_pos));
    let frac = fract(chroma_pos);
    let p0 = textureLoad(macro_tex, vec2<i32>(clamp(i0, 0, macro_w - 1), xy.y), 0);
    let p1 = textureLoad(macro_tex, vec2<i32>(clamp(i0 + 1, 0, macro_w - 1), xy.y), 0);

    let uv0 = select(p0.ga, p0.rb, is_uyvy);
    let uv1 = select(p1.ga, p1.rb, is_uyvy);
    let uv_raw = mix(uv0, uv1, frac);
    return vec3<f32>(y_raw, uv_raw.x, uv_raw.y);
}

// matrix_id: 0u = Bt709, 1u = Bt601, 2u = Bt2020
fn color_matrix_kr_kb(matrix_id: u32) -> vec2<f32> {
    if matrix_id == 1u {
        return vec2<f32>(0.2990, 0.1140); // ITU-R BT.601
    }
    if matrix_id == 2u {
        return vec2<f32>(0.2627, 0.0593); // ITU-R BT.2020
    }
    return vec2<f32>(0.2126, 0.0722); // ITU-R BT.709 (default)
}

fn ycbcr_to_nonlinear_rgb(code: vec3<f32>, matrix_id: u32, is_limited: bool) -> vec3<f32> {
    let kr_kb = color_matrix_kr_kb(matrix_id);
    let kg = 1.0 - kr_kb.x - kr_kb.y;

    let y = select(code.x, (255.0 * code.x - 16.0) / 219.0, is_limited);
    let cb_cr = (255.0 * code.yz - vec2<f32>(128.0)) / select(255.0, 224.0, is_limited);

    let r_unclamped = y + 2.0 * (1.0 - kr_kb.x) * cb_cr.y;
    let b_unclamped = y + 2.0 * (1.0 - kr_kb.y) * cb_cr.x;
    let g_unclamped = (y - kr_kb.x * r_unclamped - kr_kb.y * b_unclamped) / kg;
    return clamp(vec3<f32>(r_unclamped, g_unclamped, b_unclamped), vec3<f32>(0.0), vec3<f32>(1.0));
}
```

### 2.3 Linear-Light Working Space, sRGB Transfer & Premultiplied Alpha Invariant

1. **Scene-Linear Internal Working Format (`Rgba16Float`):**
   - All normalized input surfaces, 10-layer input canvases, transition targets, and downstream overlay targets use `wgpu::TextureFormat::Rgba16Float` storing **linear-light premultiplied RGBA** `(L.r * a, L.g * a, L.b * a, a)`.
   - Blending and cross-fades in linear light prevent gamma-darkening artifacts on soft wipes, dissolves, motion blurs, anti-aliased borders, and translucent titles.
2. **sRGB Electro-Optical / Opto-Electronic Transfer Functions (IEC 61966-2-1):**
   - **Decode (`srgb_to_linear`):** For $c \in [0, 1]$:
     $$L(c) = \begin{cases} c / 12.92 & \text{if } c \le 0.04045 \\ \left(\frac{c + 0.055}{1.055}\right)^{2.4} & \text{if } c > 0.04045 \end{cases}$$
   - **Encode (`linear_to_srgb`):** For $L \in [0, 1]$:
     $$c(L) = \begin{cases} 12.92 \cdot L & \text{if } L \le 0.0031308 \\ 1.055 \cdot L^{1 / 2.4} - 0.055 & \text{if } L > 0.0031308 \end{cases}$$
   - Standard SDR broadcast video (`Bt709`/`Bt601` after Y'CbCr matrix conversion) and 8-bit graphics (`Rgba8`/`Bgra8`) share the display-referred sRGB viewing transfer on desktop/control-room monitors so color bars, titles, and camera feeds match without double-gamma distortion.
   - **NaN-Safe WGSL Guard:** Because WGSL `select(a, b, cond)` evaluates both arguments eagerly, all `pow(base, exp)` calls MUST guard the base with `max(base, vec3<f32>(0.0))`.
3. **Ingest Alpha Normalization Rules:**
   - `AlphaMode::Opaque`: ignore input alpha channel, set $a = 1.0$, decode nonlinear $R'G'B'$ to linear $L$, output `(L, 1.0)`.
   - `AlphaMode::Straight`: never bilinear-filter straight RGB across alpha boundaries before premultiplication! At texel resolution, evaluate keying/grading on straight nonlinear $R'G'B'$, decode to linear $L$, and premultiply: `(L * a, a)` (returning `(0, 0, 0, 0)` when $a \le 0$).
   - `AlphaMode::Premultiplied`: upload via non-sRGB `Unorm` view; if $a \le 10^{-5}$, output `(0, 0, 0, 0)`; otherwise unpremultiply in encoded space $R'G'B' = \text{clamp}(\text{rgb}_{\text{enc}} / a, 0, 1)$, evaluate keying/grading, decode to linear $L$, and re-premultiply `(L * a_out, a_out)`.
4. **Porter-Duff `SourceOver` Blend State:**
   Every compositing pass over an intermediate or bus surface uses premultiplied `SourceOver`:
   $$\text{Out} = S + D \cdot (1 - S_a)$$
   configured identically on both `color` and `alpha` components of `wgpu::BlendState`:
   `src_factor: BlendFactor::One`, `dst_factor: BlendFactor::OneMinusSrcAlpha`, `operation: BlendOperation::Add`.
5. **Output Encoding Contract (UI & Readback):**
   Final output surfaces (`Program`, `Preview`, `Multiview`, `InputThumbnail`, `Aux`) resolve from linear `Rgba16Float` to `Rgba8Unorm` with explicit `linear_to_srgb` encoding once in the resolve shader (matching `egui_wgpu`'s standard gamma-encoded UI texture sampling contract and standard sRGB 8-bit `Rgba8` CPU readback bytes).

---

## 3. Per-Input Transform, Keying, Color Correction & 10-Layer Stack

### 3.1 16-Byte Aligned Uniform Layouts (`bytemuck::Pod + Zeroable`)

All uniform structs use `#[repr(C)]` composed exclusively of 16-byte lanes (`[f32; 4]` / `[u32; 4]`) so Rust field offsets match WGSL `uniform` address-space rules (`align(16)`, zero implicit padding, zero `bool` or Rust `enum` across ABI):

```rust
use std::mem::{offset_of, size_of};

/// 128-byte uniform block for Phase 2 Keying & Color Correction.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GradeKeyUniforms {
    /// [key_r_srgb, key_g_srgb, key_b_srgb, similarity]
    pub key_color_sim: [f32; 4],
    /// [chroma_smoothness, spill_suppression, edge_gain (default 1.0), 0.0]
    pub chroma_edge: [f32; 4],
    /// [threshold_min, threshold_max, luma_smoothness, 0.0]
    pub luma_params: [f32; 4],
    /// [lift_r, lift_g, lift_b, master_lift (default 0.0)]
    pub lift: [f32; 4],
    /// [gamma_r, gamma_g, gamma_b, master_gamma (default 1.0)]
    pub gamma: [f32; 4],
    /// [gain_r, gain_g, gain_b, master_gain (default 1.0)]
    pub gain: [f32; 4],
    /// [brightness, contrast, saturation, hue_radians]
    pub adjust: [f32; 4],
    /// [chroma_enabled (0|1), luma_enabled (0|1), luma_invert (0|1), color_cc_enabled (0|1)]
    pub flags: [u32; 4],
}

/// 112-byte uniform block for Phase 3 2D/3D DVE Placement, Crop & Procedural Border.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PlacementUniforms {
    /// [fitted_half_w, fitted_half_h, canvas_aspect (Cw/Ch), camera_focal_d]
    pub geom: [f32; 4],
    /// [pan_x, pan_y, zoom_x, zoom_y]
    pub pose: [f32; 4],
    /// [rot_x_rad, rot_y_rad, rot_z_rad, opacity]
    pub angles_opacity: [f32; 4],
    /// [crop_left, crop_top, crop_right, crop_bottom]
    pub crop: [f32; 4],
    /// [thickness_px, corner_radius_px, feather_px (default 0.0), border_enabled (0.0 | 1.0)]
    pub border_geom: [f32; 4],
    /// Straight linear-light RGBA border color [r, g, b, a]
    pub border_color_lin: [f32; 4],
    /// [fitted_width_px, fitted_height_px, 0.0, 0.0]
    pub fitted_px: [f32; 4],
}

const _: () = {
    assert!(size_of::<GradeKeyUniforms>() == 128);
    assert!(offset_of!(GradeKeyUniforms, flags) == 112);
    assert!(size_of::<PlacementUniforms>() == 112);
    assert!(offset_of!(PlacementUniforms, fitted_px) == 96);
};
```

### 3.2 Chroma Key, Spill Suppression, Luma Key & 3-Way Color Correction

All parameter fields map 1:1 from `openmix-core` (`01-core-state-presets.md` §1.5):

| Control Group (`openmix-core` struct) | Parameter & Range | Neutral / Default | Mathematical Role |
| :--- | :--- | :--- | :--- |
| `ChromaKeyConfig` | `key_color_rgb: [u8; 3]` | `[0, 177, 64]` | Target backdrop color converted to `[0.0, 1.0]` sRGB $\mathbf{k}_{\text{rgb}}$ |
| `ChromaKeyConfig` | `similarity: f32` (`0.0..=1.0`) | `0.25` | Inner Euclidean radius $\tau$ in normalized BT.709 $(C_b, C_r)$ plane where alpha $= 0$ |
| `ChromaKeyConfig` | `smoothness: f32` (`0.0..=1.0`) | `0.10` | Smoothstep ramp width $\sigma$ from $\tau$ to $\tau + \sigma$ where alpha transitions $0 \to 1$ |
| `ChromaKeyConfig` | `spill_suppression: f32` (`0.0..=1.0`) | `0.20` | Attenuates positive chroma projection onto key axis while holding luminance $Y'$ constant |
| `LumaKeyConfig` | `threshold_min`, `threshold_max` (`0.0..=1.0`) | `0.0`, `0.15` | Luminance band $[L_{\min}, L_{\max}]$ keyed out (or kept when `invert == true`) |
| `LumaKeyConfig` | `smoothness: f32` (`0.0..=1.0`), `invert: bool` | `0.05`, `false` | Exterior feather band width around $[L_{\min}, L_{\max}]$ |
| `ColorCorrectionConfig` | `lift: [f32; 3]` (`-1.0..=1.0`) | `[0.0; 3]` | Per-channel RGB shadow offset |
| `ColorCorrectionConfig` | `gamma: [f32; 3]` (`0.1..=4.0`) | `[1.0; 3]` | Per-channel RGB inverse power exponent $1 / \gamma_c$ |
| `ColorCorrectionConfig` | `gain: [f32; 3]` (`0.0..=4.0`) | `[1.0; 3]` | Per-channel RGB highlight multiplier |
| `ColorCorrectionConfig` | `brightness` (`-1..1`), `contrast` (`0..4`) | `0.0`, `1.0` | Post-CDL pivot contrast around $0.5$ plus brightness offset |
| `ColorCorrectionConfig` | `saturation` (`0..4`), `hue_deg` (`-180..180`) | `1.0`, `0.0` | Luma-preserving $(C_b, C_r)$ radial scale and 2D angle rotation $\theta = \text{radians}(\text{hue\_deg})$ |

**Clean-Room WGSL Keying & Color-Correction Shader:**

```wgsl
struct GradeKeyUniforms {
    key_color_sim: vec4<f32>,
    chroma_edge: vec4<f32>,
    luma_params: vec4<f32>,
    lift: vec4<f32>,
    gamma: vec4<f32>,
    gain: vec4<f32>,
    adjust: vec4<f32>,
    flags: vec4<u32>,
}

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

fn rgb_to_cbcr(c: vec3<f32>, y: f32) -> vec2<f32> {
    return vec2<f32>(
        (c.b - y) / (2.0 * (1.0 - LUMA_709.b)),
        (c.r - y) / (2.0 * (1.0 - LUMA_709.r)),
    );
}

fn ycbcr_rebuild_709(y: f32, cbcr: vec2<f32>) -> vec3<f32> {
    let b = y + 2.0 * (1.0 - LUMA_709.b) * cbcr.x;
    let r = y + 2.0 * (1.0 - LUMA_709.r) * cbcr.y;
    let g = (y - LUMA_709.r * r - LUMA_709.b * b) / LUMA_709.g;
    return vec3<f32>(r, g, b);
}

fn srgb_to_linear_safe(c: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = pow(max((clamped + vec3<f32>(0.055)) / 1.055, vec3<f32>(0.0)), vec3<f32>(2.4));
    let lo = clamped / 12.92;
    return select(hi, lo, clamped <= vec3<f32>(0.04045));
}

fn evaluate_key_and_grade(straight_srgb: vec3<f32>, in_alpha: f32, u: GradeKeyUniforms) -> vec4<f32> {
    let y0 = dot(LUMA_709, straight_srgb);
    var rgb = straight_srgb;
    var alpha = clamp(in_alpha, 0.0, 1.0);

    // 1. Chroma Key & Luma-Preserving Spill Suppression
    if u.flags.x != 0u {
        let uv = rgb_to_cbcr(straight_srgb, y0);
        let key_y = dot(LUMA_709, u.key_color_sim.rgb);
        let key_uv = rgb_to_cbcr(u.key_color_sim.rgb, key_y);
        let dist = length(uv - key_uv);

        let sim = u.key_color_sim.w;
        let smooth_w = u.chroma_edge.x;
        var mask = select(0.0, 1.0, dist > sim);
        if smooth_w > 0.0 {
            mask = smoothstep(sim, sim + smooth_w, dist);
        }

        let key_axis = key_uv / max(length(key_uv), 1e-6);
        let spill_proj = max(dot(uv, key_axis), 0.0);
        let despill_uv = uv - key_axis * spill_proj * u.chroma_edge.y * (1.0 - mask);
        rgb = clamp(ycbcr_rebuild_709(y0, despill_uv), vec3<f32>(0.0), vec3<f32>(1.0));
        alpha = alpha * clamp(mask * u.chroma_edge.z, 0.0, 1.0);
    }

    // 2. Luma Key ( evaluated against unmodified source luminance y0 )
    if u.flags.y != 0u {
        let dist_outside = max(u.luma_params.x - y0, y0 - u.luma_params.y);
        var luma_mask = select(0.0, 1.0, dist_outside > 0.0);
        if u.luma_params.z > 0.0 {
            luma_mask = smoothstep(0.0, u.luma_params.z, dist_outside);
        }
        alpha = alpha * select(luma_mask, 1.0 - luma_mask, u.flags.z != 0u);
    }

    // 3. 3-Way Lift/Gamma/Gain + Contrast/Brightness + Luma-Preserving Saturation/Hue
    if u.flags.w != 0u {
        let lifted = clamp(
            (rgb + u.lift.rgb + vec3<f32>(u.lift.w)) * (u.gain.rgb * u.gain.w),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        let inv_gamma = vec3<f32>(1.0) / max(u.gamma.rgb * u.gamma.w, vec3<f32>(0.05));
        var graded = pow(max(lifted, vec3<f32>(0.0)), inv_gamma);
        graded = (graded - vec3<f32>(0.5)) * u.adjust.y + vec3<f32>(0.5 + u.adjust.x);

        let y_cc = dot(LUMA_709, graded);
        let uv_cc = rgb_to_cbcr(graded, y_cc) * u.adjust.z;
        let cos_h = cos(u.adjust.w);
        let sin_h = sin(u.adjust.w);
        let uv_rot = vec2<f32>(
            cos_h * uv_cc.x - sin_h * uv_cc.y,
            sin_h * uv_cc.x + cos_h * uv_cc.y,
        );
        rgb = clamp(ycbcr_rebuild_709(y_cc, uv_rot), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    let lin = srgb_to_linear_safe(rgb);
    return vec4<f32>(lin * alpha, alpha);
}
```

### 3.3 2D/3D Spatial Transform, Aspect Fit, Cropping & Anti-Aliased SDF Border

**Coordinate & Aspect-Fit Conventions:**
- **Texture UV Space:** $(u, v) \in [0, 1]^2$, top-left origin $(0, 0)$, $+u$ right, $+v$ down.
- **Operator Pan Space (`Transform2D3D`):** Center $(0, 0)$; `pan_x = +1.0` shifts right by half canvas width, `pan_y = +1.0` shifts **down** by half canvas height (`-4.0..=+4.0`).
- **3D World Camera Space:** Right-handed coordinates with $+X$ right, $+Y$ **up**, $+Z$ toward camera. Half canvas height $= 1.0$ world unit; half canvas width $= A = C_x / C_y$ world units. Camera sits at $(0, 0, d)$ looking toward $-Z$ with vertical field-of-view $\text{FOV}_y = 45^\circ$, so focal distance $d = \cot(22.5^\circ) \approx 2.41421356$.
- **Aspect Ratio Fit (`AspectFitMode` for source dimensions $S_x \times S_y$ on canvas $C_x \times C_y$):**
  - `AspectFitMode::Letterbox`: $F = S \cdot \min(C_x / S_x,\ C_y / S_y)$ (fit inside frame, preserve aspect ratio).
  - `AspectFitMode::Cover`: $F = S \cdot \max(C_x / S_x,\ C_y / S_y)$ (fill frame, crop overflow).
  - `AspectFitMode::Stretch`: $F = (C_x, C_y)$ (non-uniform fill).
  - `AspectFitMode::PixelExact`: $F = (S_x, S_y)$ (1:1 source pixels centered).
  - Fitted world half-extents: $(h_x, h_y) = (F_x / C_y,\ F_y / C_y)$.
- **Cropping (`CropRect`):** Clips source UV rectangle $[l, 1 - r) \times [t, 1 - b)$ **without** shifting the uncropped transform pivot or recomputing aspect fit. If $1 - r \le l$ or $1 - b \le t$ or `zoom_x <= 0.0` or `zoom_y <= 0.0`, the quad emits zero coverage.

**Clean-Room WGSL Vertex Projection & Uniform-Flow SDF Rounded Border Fragment Shader:**
(Note: `fwidth(dist)` is evaluated unconditionally at the top of `apply_crop_and_border` in uniform control flow so `naga` uniformity validation succeeds across DX12/HLSL, Vulkan/SPIR-V, and Metal/MSL.)

```wgsl
struct PlacementUniforms {
    geom: vec4<f32>,
    pose: vec4<f32>,
    angles_opacity: vec4<f32>,
    crop: vec4<f32>,
    border_geom: vec4<f32>,
    border_color_lin: vec4<f32>,
    fitted_px: vec4<f32>,
}

fn rotate2d(v: vec2<f32>, angle: f32) -> vec2<f32> {
    let c = cos(angle);
    let s = sin(angle);
    return vec2<f32>(c * v.x - s * v.y, s * v.x + c * v.y);
}

// Projects quad corner uv in [0, 1]^2 into clip space (x, y, z_ndc [0..1], w_clip).
fn project_quad_vertex(uv: vec2<f32>, p: PlacementUniforms) -> vec4<f32> {
    let local_x = (2.0 * uv.x - 1.0) * p.geom.x * p.pose.z;
    let local_y = (1.0 - 2.0 * uv.y) * p.geom.y * p.pose.w;

    // Intrinsic Euler rotation X -> Y -> Z
    let yz = rotate2d(vec2<f32>(local_y, 0.0), p.angles_opacity.x);
    let zx = rotate2d(vec2<f32>(yz.y, local_x), p.angles_opacity.y);
    let xy = rotate2d(vec2<f32>(zx.y, yz.x), p.angles_opacity.z)
        + vec2<f32>(p.pose.x * p.geom.z, -p.pose.y);

    let d = p.geom.w;
    let w_clip = d - zx.x;
    let z_near = 0.01;
    let z_far = 256.0;
    let z_clip = z_far * (w_clip - z_near) / (z_far - z_near);
    return vec4<f32>(d * xy.x / p.geom.z, d * xy.y, z_clip, w_clip);
}

fn sdf_rounded_box(pt_px: vec2<f32>, half_ext_px: vec2<f32>, radius_px: f32) -> f32 {
    let r = min(radius_px, min(half_ext_px.x, half_ext_px.y));
    let q = abs(pt_px) - half_ext_px + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn apply_crop_and_border(premult_src: vec4<f32>, uv: vec2<f32>, p: PlacementUniforms) -> vec4<f32> {
    let lo = p.crop.xy;
    let hi = vec2<f32>(1.0) - p.crop.zw;
    let center_uv = 0.5 * (lo + hi);
    let half_px = max(0.5 * (hi - lo) * p.fitted_px.xy, vec2<f32>(0.0));
    let pt_px = (uv - center_uv) * p.fitted_px.xy;

    // Evaluated in uniform control flow before any conditional selection:
    let dist = sdf_rounded_box(pt_px, half_px, p.border_geom.y);
    let aa = max(0.5 * fwidth(dist), 0.001) + 0.5 * p.border_geom.z;

    if any(hi <= lo) {
        return vec4<f32>(0.0);
    }
    if p.border_geom.w == 0.0 {
        let inside = all(uv >= lo) && all(uv < hi);
        return select(vec4<f32>(0.0), premult_src * p.angles_opacity.w, inside);
    }

    let outer_cov = 1.0 - smoothstep(-aa, aa, dist);
    let inner_cov = 1.0 - smoothstep(-aa, aa, dist + p.border_geom.x);
    let border_premult = vec4<f32>(p.border_color_lin.rgb * p.border_color_lin.a, p.border_color_lin.a);
    let ring_blend = border_premult + premult_src * (1.0 - border_premult.a);
    let combined = inner_cov * premult_src + (outer_cov - inner_cov) * ring_blend;
    return combined * p.angles_opacity.w;
}
```

### 3.4 10-Layer Per-Input Composition (`LayerStack`) & Cycle Defense

1. **Back-to-Front Layer Order:** For each input `I`:
   - Clear `I`'s composed `Rgba16Float` canvas to `(0, 0, 0, 0)`.
   - Draw `I`'s normalized base image with `I.transform`, `I.crop`, `I.fit_mode`, and `border_enabled = false`.
   - Iterate `I.layers.slots[0..10]` (`LayerSlot::L1` at index `0` bottommost above base through `LayerSlot::L10` at index `9` topmost). For each `Some(layer)` where `layer.visible && layer.opacity > 0.0`, sample `layer.source`'s **completed** Phase-3 canvas and composite it via `SourceOver` using `layer.transform`, `layer.crop`, `layer.border`, and `layer.opacity`.
2. **Virtual & Re-Entry Mix Inputs:**
   - `InputSourceConfig::Virtual { source_input }`: samples `source_input`'s completed Phase-3 canvas as its raw source before applying the virtual input's own keying, color correction, transform, and `LayerStack`.
   - `InputSourceConfig::Mix { mix }`: for `MixId::Mix2..Mix4`, samples that auxiliary mix's completed Phase-4 bus canvas (for `MixId::Main`, defensively substitutes opaque black).
3. **Iterative Topological Sort & Cycle Guard (Defense-in-Depth):**
   Although `openmix-core` rejects cycles on `SetLayer` / `AddInput` (`CoreError::LayerCycleDetected`), `openmix-compositor` performs a non-recursive iterative 3-color DFS (`White` / `Gray` / `Black`) whenever `snapshot.revision` changes. Any back-edge targeting a `Gray` ancestor is suppressed to transparent blank and increments `TickOutcome::cyclic_edges_suppressed`, guaranteeing `render_tick` can **never** infinite-loop or stack-overflow even if fed a synthetic malformed snapshot in tests.
4. **Thumbnail Downscale (`320 × 180`):** After an input's Phase-3 canvas completes, it is downscaled (via `2:1` box-filter mip pyramid steps for large reductions followed by bilinear letterbox fit) into its `320 × 180` thumbnail surface for Multiview cells and `SurfaceTarget::InputThumbnail(id)`.

---

## 4. Transition Engine (Clean-Room Mathematical & WGSL Specs)

### 4.1 `TransitionParams` Uniform ABI (`80` Bytes, 16-Byte Aligned)

```rust
use std::mem::{offset_of, size_of};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum TransitionEasing {
    #[default]
    Linear = 0,
    SmoothStep = 1,
    EaseInOutCubic = 2,
}

/// Canonical GPU opcode mapping for all 19 `openmix_core::TransitionKind` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum GpuTransitionOpcode {
    Cut = 0,
    Fade = 1,
    Wipe = 2,       // Covers Wipe, WipeReverse, VerticalWipe via `angle_rad`
    Slide = 3,      // Covers Slide, SlideReverse, VerticalSlide via `dir_xy`
    Zoom = 4,
    CrossZoom = 5,
    Fly = 6,
    FlyRotate = 7,
    Cube = 8,
    CubeZoom = 9,
    Merge = 10,     // Executed via multi-layer geometry interpolation pass (§4.4)
    Stinger = 11,   // Covers Stinger1..Stinger4 via `stinger_channel`
}

/// 80-byte uniform block bound to the Transition render pass.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TransitionParams {
    /// Byte 0:  [opcode, easing (0..2), spatial_reverse (0|1), slide_push (0|1)]
    pub mode: [u32; 4],
    /// Byte 16: [raw_progress (0.0..=1.0), wipe_angle_rad, wipe_softness, cross_zoom_k]
    pub time: [f32; 4],
    /// Byte 32: [center_x, center_y, fly_slide_dir_x, fly_slide_dir_y]
    pub anchor: [f32; 4],
    /// Byte 48: [canvas_aspect, camera_focal_d, cube_z_peak, stinger_cut_point]
    pub camera: [f32; 4],
    /// Byte 64: [stinger_channel (0..=4), stinger_cut_executed (0|1), luma_matte_flag (0|1), 0]
    pub media: [u32; 4],
}

const _: () = {
    assert!(size_of::<TransitionParams>() == 80);
    assert!(offset_of!(TransitionParams, time) == 16);
    assert!(offset_of!(TransitionParams, anchor) == 32);
    assert!(offset_of!(TransitionParams, camera) == 48);
    assert!(offset_of!(TransitionParams, media) == 64);
};
```

**Endpoint Invariant & Progress Semantics:**
- Let $r = \text{clamp}(\text{active\_transition.progress}, 0.0, 1.0)$ be the raw normalized progress from `openmix-core` (`Auto` or `ManualTBar`, forward or reversed).
- **Exact Endpoint Shortcut:** For every two-source transition (`A` = outgoing `from` bus picture, `B` = incoming `to` bus picture), $r \le 0.0$ returns exact `A(u)` and $r \ge 1.0$ returns exact `B(u)` without resampling distortion. For $0 < r < 1$, let $t = \text{ease}(r)$:
  - `Linear`: $t = r$
  - `SmoothStep`: $t = r^2 (3 - 2r)$
  - `EaseInOutCubic`: $t = 4r^3$ for $r < 0.5$, else $1 - \frac{(2 - 2r)^3}{2}$.

### 4.2 Mathematical Definitions & WGSL Shader Formulation for All 19 `TransitionKind`s + `FadeToBlack`

```wgsl
struct TransitionUniforms {
    mode: vec4<u32>,
    time: vec4<f32>,
    anchor: vec4<f32>,
    camera: vec4<f32>,
    media: vec4<u32>,
}

fn eval_easing(r: f32, easing_mode: u32) -> f32 {
    if easing_mode == 1u {
        return r * r * (3.0 - 2.0 * r);
    }
    if easing_mode == 2u {
        let u = 2.0 * (1.0 - r);
        return select(1.0 - 0.5 * u * u * u, 4.0 * r * r * r, r < 0.5);
    }
    return r;
}

fn directional_wipe_mask(uv: vec2<f32>, t: f32, angle_rad: f32, softness: f32) -> f32 {
    let n = vec2<f32>(cos(angle_rad), sin(angle_rad));
    let span = abs(n.x) + abs(n.y);
    let proj = 0.5 + dot(uv - vec2<f32>(0.5), n) / max(span, 1e-6);
    if softness <= 0.0 {
        return select(0.0, 1.0, proj <= t);
    }
    let edge = mix(-0.5 * softness, 1.0 + 0.5 * softness, t);
    return 1.0 - smoothstep(edge - 0.5 * softness, edge + 0.5 * softness, proj);
}

fn sample_bounded_card(tex: texture_2d<f32>, samp: sampler, uv: vec2<f32>) -> vec4<f32> {
    let c = textureSampleLevel(tex, samp, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
    let in_bounds = all(uv >= vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0));
    return select(vec4<f32>(0.0), c, in_bounds);
}

fn blend_over(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    return src + dst * (1.0 - src.a);
}

fn radial_zoom_blur(
    tex: texture_2d<f32>,
    samp: sampler,
    uv: vec2<f32>,
    center: vec2<f32>,
    scale: f32,
    t: f32,
) -> vec4<f32> {
    var acc = vec4<f32>(0.0);
    let sin_env = sin(3.14159265 * t);
    for (var i = 0u; i < 8u; i = i + 1u) {
        let tap_pull = 1.0 - 0.12 * sin_env * (f32(i) / 7.0);
        let sample_uv = center + (uv - center) * (tap_pull / max(scale, 1e-4));
        acc = acc + textureSampleLevel(tex, samp, clamp(sample_uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
    }
    return acc * 0.125;
}
```

| Transition Variant (`openmix_core::TransitionKind`) | Clean-Room Mathematical Formulation at Output UV $\mathbf{u} \in [0, 1]^2$ |
| :--- | :--- |
| **1. `Cut`** | Synchronous 0-tick bus swap in `openmix-core`. If evaluated directly at $r$: $\text{select}(A(\mathbf{u}),\ B(\mathbf{u}),\ r \ge 0.5)$. |
| **2. `Fade`** | Linear-light premultiplied cross-dissolve: $(1 - t) A(\mathbf{u}) + t B(\mathbf{u})$. |
| **3. `Wipe` & `WipeReverse`** | $\text{mix}(A(\mathbf{u}),\ B(\mathbf{u}),\ \text{directional\_wipe\_mask}(\mathbf{u}, t, \theta, w))$. `Wipe` default $\theta = 0$ (left $\to$ right); `WipeReverse` sets $\theta = \pi$ (right $\to$ left); default feather $w = 0.0$ (configurable $w \in [0, 1]$). |
| **4. `VerticalWipe`** | Unified directional wipe with $\theta = +\pi / 2$ (top $\to$ bottom; $-\pi / 2$ if spatially reversed). |
| **5. `Slide` & `SlideReverse`** | Let $\mathbf{v} = (+1, 0)$ for `Slide` (incoming $B$ enters from left edge to cover $A$: $S = \text{sample\_bounded\_card}(B, \mathbf{u} + (1 - t)\mathbf{v})$) and $\mathbf{v} = (-1, 0)$ for `SlideReverse` (enters from right). Default cover mode: $\text{blend\_over}(S, A(\mathbf{u}))$; optional push mode (`slide_push = 1`): $\text{blend\_over}(S, \text{sample\_bounded\_card}(A, \mathbf{u} - t\mathbf{v}))$ over opaque black. |
| **6. `VerticalSlide`** | Same formulation as `Slide` with $\mathbf{v} = (0, +1)$ (incoming $B$ slides top $\to$ bottom; $(0, -1)$ when reversed). |
| **7. `Zoom`** | Anchor $\mathbf{c} = (0.5, 0.5)$. Incoming scale $s = t$; $S = \text{sample\_bounded\_card}(B, \mathbf{c} + (\mathbf{u} - \mathbf{c}) / s) \cdot \text{smoothstep}(0.0, 0.05, t)$; output $\text{blend\_over}(S, A(\mathbf{u}))$. |
| **8. `CrossZoom`** | Outgoing $A$ zooms in ($s_A = 1 + k t$, default $k = 0.6$) while incoming $B$ settles from zoomed-in ($s_B = 1 + k(1 - t) \to 1.0$) with 8-tap radial zoom blur converging on $\mathbf{c}$: $\text{mix}(\text{radial\_zoom\_blur}(A, \mathbf{u}, \mathbf{c}, s_A, t),\ \text{radial\_zoom\_blur}(B, \mathbf{u}, \mathbf{c}, s_B, t),\ t)$. |
| **9. `Fly`** | Normalized motion vector $\mathbf{v}$ (default $(1, 0)$), scale $s = 0.8 + 0.2 t$, translation $\mathbf{h} = -(1 - t)\mathbf{v}$, card UV $\mathbf{q} = \mathbf{c} + (\mathbf{u} - \mathbf{h} - \mathbf{c}) / s$. Drop-shadow alpha $\alpha_{\text{sh}} = 0.22 \sin(\pi t) \cdot \text{sample\_bounded\_card}(B, \mathbf{q} - (0.015, 0.02)/s).a$. Composite shadow black $(0, 0, 0, \alpha_{\text{sh}})$ over $A(\mathbf{u})$, then composite $S = \text{sample\_bounded\_card}(B, \mathbf{q})$ over the shadowed base. |
| **10. `FlyRotate`** | Draw $A$ full-screen. Draw $B$ via the §3.3 3D perspective quad (`project_quad_vertex`) with $h_x = \text{aspect}, h_y = 1$, uniform `zoom` $= 0.75 + 0.25 t$, `pan` $= -2(1 - t)\mathbf{v}$, $r_y = \pm(1 - t)\frac{\pi}{3}$, $r_z = \pm(1 - t)\frac{\pi}{8}$, $r_x = 0$, composited via `SourceOver`. |
| **11. `Cube`** | 3D perspective rotating prism (§4.3 below): front face $A$ rotates $0 \to -90^\circ$ around $Y$ while perpendicular right face $B$ rotates $+90^\circ \to 0^\circ$ around prism center $(0, 0, -a)$. |
| **12. `CubeZoom`** | Exact 3D `Cube` geometry with simultaneous camera-axis $Z$ pullback $\Delta z(t) = -z_{\text{peak}} \sin(\pi t)$ (default $z_{\text{peak}} = 0.5$ world units), receding smoothly at $t = 0.5$ and landing flush with the screen at $t \in \{0, 1\}$. |
| **13. `Merge`** | Smart layer-position & transform morph across shared `InputId` layers (§4.4 below), falling back cleanly to `Fade` when zero `InputId`s match. |
| **14–17. `Stinger1..Stinger4`** | Animated alpha/track-matte overlay (`transitions.stingers[slot]`) composited over the cut-point base switch (§4.5 below). |
| **Downstream `FadeToBlack`** | Post-overlay Main Program pass: for $f = \text{clamp}(\text{main.fade\_to\_black.progress}, 0, 1)$, outputs $\text{vec4}(P_{\text{rgb}} \cdot (1 - f),\ 1.0)$. Never affects Preview or `Mix2..Mix4`. |

### 4.3 3D `Cube` & `CubeZoom` Exact Perspective Geometry

Model a rectangular prism with front-face world half-width $a = \text{aspect} = C_x / C_y$, half-height $1.0$, and half-depth $a$, pivoted around world center $\mathbf{p}_0 = (0, 0, -a)$:

1. Parameterize face-local coordinates from each face's own texture UV $(u, v) \in [0, 1]^2$: $q = 2u - 1 \in [-1, 1]$, $h = 1 - 2v \in [-1, 1]$.
2. In pivot-relative coordinates before rotation:
   - Outgoing front face $A$: $\mathbf{X}_A(u, v) = (a \cdot q,\ h,\ +a)$
   - Incoming adjacent right face $B$: $\mathbf{X}_B(u, v) = (+a,\ h,\ -a \cdot q)$ (sharing the seam $u_A = 1 \leftrightarrow u_B = 0$ at $(+a, h, +a)$; for spatial reverse, left face $\mathbf{X}_B = (-a,\ h,\ +a \cdot q)$).
3. Rotate around the $Y$ axis by $\phi(t) = -t \frac{\pi}{2}$ (or $+t \frac{\pi}{2}$ if reversed):
   $$\mathbf{X}' = \begin{pmatrix} \cos\phi & 0 & \sin\phi \\ 0 & 1 & 0 \\ -\sin\phi & 0 & \cos\phi \end{pmatrix} \mathbf{X}$$
4. Translate to world coordinates with optional `CubeZoom` pullback ($z_{\text{pull}} = z_{\text{peak}} \sin(\pi t)$ for `CubeZoom`, $0$ for `Cube`):
   $$\mathbf{W} = \mathbf{X}' + (0,\ 0,\ -a - z_{\text{pull}})$$
5. Project via the §3.3 perspective camera at $(0, 0, d)$ ($w_{\text{clip}} = d - W_z$), clear color to opaque black `(0, 0, 0, 1)` and depth to `1.0`, enable back-face culling (or outward normal visibility check $\mathbf{n}' \cdot ((0, 0, d) - \mathbf{W}_{\text{center}}) > 0$) and `CompareFunction::LessEqual` depth testing, and rasterize two perspective-correct triangles per visible face.

### 4.4 `Merge` Smart Layer-Morph Algorithm

When `ActiveTransition.kind == TransitionKind::Merge`, instead of blending two flattened bitmaps, `openmix-compositor` morphs matching inputs across `from` (`A`) and `to` (`B`):

1. **Extract Flattened Layer Lists:** From composition `A` and composition `B`, collect up to 11 visible draw records each: rank `0` is the base input (identified by its underlying `InputId`, resolving `Virtual { source_input }` to `source_input`), followed by visible occupied `LayerSlot::L1..L10` children (ranks `1..=10`, identified by `layer.source`).
2. **Deterministic UUID Pairing:** Pair records between `A` and `B` sharing the same `InputId` in ascending occurrence order.
   - **Zero-Match Fallback:** If zero records pair between `A` and `B`, execute a linear-light `Fade` between the completed `A` and `B` canvases.
3. **Attribute Interpolation (for each paired `(rec_a, rec_b)` at eased $t$):**
   - Linearly interpolate `pan_x`, `pan_y`, `zoom_x`, `zoom_y`, `crop` (`left, top, right, bottom`), `opacity`, fitted half-extents `(hx, hy)`, fitted pixel size, border `thickness_px`, `corner_radius_px`, and linear border RGBA (treating a disabled border on one side as `thickness_px = 0.0` and border alpha `0.0`, while inheriting the enabled side's RGB so borders grow/shrink without dark halos).
   - Interpolate Euler angles `(rot_x, rot_y, rot_z)` along the shortest signed angular delta $\Delta\theta \in (-\pi, +\pi]$ (exact $\pi$ tie breaking positive).
   - If `rec_a` and `rec_b` have distinct Phase-2 graded surfaces (e.g., two `Virtual` inputs referencing the same camera with different color grades), sample both at the morphed UV and `mix(sample_a, sample_b, t)`.
   - Depth rank of a paired record is $z_{\text{rank}} = (1 - t)\,\text{rank}_A + t\,\text{rank}_B$.
4. **Unmatched Records:** Records present only in `A` keep `A`'s geometry with `opacity *= (1.0 - t)` and $z_{\text{rank}} = \text{rank}_A$; records present only in `B` keep `B`'s geometry with `opacity *= t` and $z_{\text{rank}} = \text{rank}_B$.
5. **Deterministic Draw Order:** Sort the $\le 22$ fixed-capacity scratch records stably by `(z_rank, origin_priority [Matched < AOnly < BOnly], original_rank, input_uuid)` and draw back-to-front via `SourceOver` onto an opaque black canvas.

### 4.5 `Stinger1..Stinger4` Alpha / Track-Matte Cut-Point Compositing

For `TransitionKind::Stinger1..Stinger4`:
1. Look up `StingerConfig` (`slot`, `input_id`, `duration_ms`, `cut_point`) in `snapshot.transitions.stingers[(slot as usize) - 1]`.
2. **Underlying Bus Cut Selection:** Respect `active_transition.stinger_cut_executed` maintained by `openmix-core` (`false` $\implies$ base is `A`; `true` $\implies$ base is `B`, including reversible T-Bar scrubbing across `cut_point`).
3. **Stinger Media Sampling (Decoded by `openmix-video`):** `openmix-compositor` never opens or decodes media files directly; `openmix-video` observes `TransitionStarted` / T-Bar scrub state (`r * duration_ms`) on `stinger.input_id` and uploads decoded frames via `CompositorContext::submit_input_frame`. `openmix-compositor` samples `input_id`'s latest completed Phase-3 canvas $S(\mathbf{u})$. If `input_id` is `None` or has no uploaded frame yet, $S = (0, 0, 0, 0)$ and the underlying cut at `cut_point` still executes cleanly on schedule.
4. Composite $\text{Out}(\mathbf{u}) = \text{blend\_over}(S(\mathbf{u}),\ \text{Base}(\mathbf{u}))$.

---

## 5. Overlay Channels (1–4) & Configurable Multiview Output

### 5.1 Downstream Composition Order & Overlay State Envelopes

Main Mix output strictly follows this downstream layering stack:

$$\text{Clean Base } \big(\text{Program or ActiveTransition}(A, B, r)\big) \longrightarrow \text{Overlay 1} \longrightarrow \text{Overlay 2} \longrightarrow \text{Overlay 3} \longrightarrow \text{Overlay 4} \longrightarrow \text{FadeToBlack}$$

For each `OverlayChannelState` (`Channel1` through `Channel4`):
- **`OverlayState::Off`:** Draws nothing.
- **`OverlayState::Previewing`:** Never drawn on Main Program. Instead, drawn onto **Main Preview** (in numeric channel order `1..=4` at full visibility $e = 1.0$) so operators can verify lower-third / PiP placement before going on air.
- **`OverlayState::OnAir`:** Drawn onto Main Program at envelope $e = 1.0$.
- **`OverlayState::TransitionIn` / `TransitionOut`:** Drawn onto Main Program at envelope $e = \text{clamp}(\text{overlay.progress}, 0.0, 1.0)$ (`openmix-core` ramps `progress` $0 \to 1$ on `TransitionIn` and $1 \to 0$ on `TransitionOut`). Note: `pending_input` is queued in `openmix-core` and is never rendered until `openmix-core` swaps it into `overlay.input`.
- **Placement (`OverlayLayout` + `zoomed`):**
  - If `overlay.layout.full_screen || overlay.zoomed` is `true`, place `overlay.input`'s completed Phase-3 transparent canvas full-screen (identity transform).
  - Otherwise (Picture-in-Picture), place `overlay.input`'s completed Phase-3 canvas using `overlay.layout.transform` and `overlay.layout.crop` (without re-applying the input's internal transform a second time).
- **Entry/Exit Envelope (`overlay.effect`):**
  - `Fade` (default): premultiplied scale $e \cdot S(\mathbf{u})$.
  - `Cut`: full coverage whenever $e > 0$.
  - `Zoom`: scale placed overlay quad around its center by $e$.
  - `Slide` / `SlideReverse` / `VerticalSlide`: translate placed overlay quad by $-(1 - e)\mathbf{v}$.
  - `Wipe` / `WipeReverse` / `VerticalWipe`: multiply premultiplied RGBA by `directional_wipe_mask(u, e, theta, 0.0)`.
  - `Stinger1..4` (or `overlay.is_stinger`): play stinger input envelope over Program.

### 5.2 Configurable Multiview Layouts & Procedural GPU HUD

```rust
use openmix_core::{AudioBusId, InputId, MixId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MultiviewLayout {
    #[default]
    TopPreviewProgram8,  // Top half: Preview (left) + Program (right); Bottom half: 2x4 = 8 input cells
    TopPreviewProgram10, // Top half: Preview (left) + Program (right); Bottom half: 2x5 = 10 input cells
    TopPreviewProgram16, // Top half: Preview (left) + Program (right); Bottom half: 2x8 = 16 input cells
    Grid2x2,             // Full screen 2x2 = 4 equal cells
    Grid3x3,             // Full screen 3x3 = 9 equal cells
    Grid4x4,             // Full screen 4x4 = 16 equal cells
    PreviewProgramSplit, // Full screen side-by-side Preview (left) + Program (right)
    ProgramOnly,         // Full screen Main Program clean/HUD monitor
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MultiviewCellSource {
    Program(MixId),
    Preview(MixId),
    Input(InputId),
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiviewConfig {
    pub layout: MultiviewLayout,
    /// Optional explicit per-cell routing overrides indexed by cell order (0..cell_count).
    /// Unspecified slots default to Top=[Preview(Main), Program(Main)] and ascending rack SlotNumber 1..=N.
    pub cell_overrides: Vec<MultiviewCellSource>,
    pub show_labels: bool,       // default: true
    pub show_audio_meters: bool, // default: true
    pub show_tally_borders: bool,// default: true
    pub show_safe_guides: bool,  // default: true on Preview/Program cells
    pub program_meter_bus: AudioBusId, // default: AudioBusId::Master
}
```

**Gap-Free Integer Cell Partitioning (Even & Odd Rasters):**
For a grid region $[x_0, x_1) \times [y_0, y_1)$ subdivided into $N_{\text{cols}} \times N_{\text{rows}}$, column $c \in [0, N_{\text{cols}})$ spans $\left[x_0 + \lfloor \frac{c (x_1 - x_0)}{N_{\text{cols}}} \rfloor,\ x_0 + \lfloor \frac{(c + 1)(x_1 - x_0)}{N_{\text{cols}}} \rfloor\right)$ and similarly for rows. Adjacent cells share exact integer pixel edges with zero 1-pixel cracks on odd resolutions (e.g., `641 × 361` or `1366 × 768`). Each cell draws its assigned source letterboxed over opaque black (`#121316` / black) with hardware scissor clipping enabled.

**Per-Cell GPU HUD Stack (Back-to-Front Order, Scaled by $H / 1080$ with Minimum `1 px`):**
All HUD elements are rendered on the GPU in a single batched instanced quad pass using an embedded procedural Apache-2.0 bitmap/SDF ASCII + Unicode-ellipsis glyph atlas (zero external proprietary `.ttf` or OS font dependencies):

1. **Title-Safe & Action-Safe Guides (Preview & Program Monitor Cells when `show_safe_guides == true`):**
   - `1 px` white lines at `60%` opacity (`sRGB #FFFFFF`, `a = 0.60`) drawn strictly over the fitted 16:9 picture rect:
     - **Action-Safe:** `90%` width/height (`5%` inset from each edge).
     - **Title-Safe:** `80%` width/height (`10%` inset from each edge) + center crosshair (`2%` arm length).
   - Never drawn onto the clean `Program` surface fed to encoders/streamers.
2. **Bottom Label Bar & Media Countdown Timer (`24 px` height at 1080p):**
   - Semi-transparent dark backing (`rgba(0, 0, 0, 0.65)`) across the bottom inside the tally border.
   - Left-aligned white (`#F1F3F5`) text (`4 px` horizontal padding): `"{slot}  {short_title}"` for input cells (`"PGM  Mix 1"`, `"PRV  Mix 1"` for bus cells), truncated cleanly with `"..."` on glyph boundaries.
   - Right-aligned countdown timer `MM:SS` (or `H:MM:SS` when $\ge 1$ hour) for media inputs where `playback.duration_ms > 0`: `rem_s = ceil(max(0, effective_end_ms - position_ms) / 1000.0)`. Hidden for live/static sources (`duration_ms == 0`).
3. **Overlay On-Air Channel Pills:**
   - Query `snapshot.overlay_mask_for_input(id)` (`OverlayMask::OVERLAY_1..4`). Render compact numeral badges `1`..`4` in the top-left corner using the studio design-system colors (`Ch1 = #FB8C00`, `Ch2 = #1E88E5`, `Ch3 = #00ACC1`, `Ch4 = #8E24AA`).
4. **Stereo L/R Audio Level Meters (`AudioMeterFrame`):**
   - Two `4 px`-wide vertical bars (`2 px` gap) docked near the cell's right edge above the label bar (`Input` cells read `meters.inputs.get(&id)`; `Program(Main)` reads `meters.buses[program_meter_bus as usize]`).
   - Convert linear amplitude $x \in [0, \infty)$ from `StereoMeterReading` (`rms_left`, `rms_right`, `peak_left`, `peak_right`) to $\text{dBFS} = 20 \log_{10}(\max(x, 10^{-6}))$, clamped to $[-60.0, 0.0]$, normalized height $h = (\text{dBFS} + 60.0) / 60.0 \in [0, 1]$ (`NaN` or missing entry treated as `-60 dBFS` silence).
   - Segmented `2 px` bars (`1 px` gap) filled up to `rms`, plus a `1 px` peak-hold marker at `peak` (and solid red top cap when `reading.clip || peak > 1.0`):
     - `[-60, -18) dBFS`: Broadcast Green `#43A047`
     - `[-18, -6) dBFS`: Caution Yellow `#FDD835`
     - `[-6, 0] dBFS`: Peak Red `#E53935`
5. **Inside Tally Border (`3 px` thickness at 1080p):**
   - Queries `snapshot.tally_for_input(id)` (`Program > Preview > Off` precedence from `openmix-core` §2.1):
     - **Program (`TallyState::Program` or `Program(Main)` cell):** Broadcast Red `#E53935`
     - **Preview (`TallyState::Preview` or `Preview(Main)` cell):** Broadcast Green `#2E7D32`
     - **Idle (`TallyState::Off`):** Subtle Charcoal `#2A2D34` (converted from sRGB hex to linear before GPU blending).

---

## 6. Async Readback Ring & Zero-Copy UI Sharing

### 6.1 Non-Blocking `ReadbackRing` (`K = 4` Staging Slots) & Optional GPU NV12 Pass

To feed `openmix-video` encoders (Recording, 3-channel Streaming, ISO / External software sinks) without ever calling `Maintain::Wait` or stalling the GPU render loop:

```rust
use std::sync::Arc;
use openmix_core::FrameRate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadbackFormat {
    Rgba8, // 4.0 bytes/pixel tightly packed sRGB RGBA8
    Nv12,  // 1.5 bytes/pixel (62.5% PCIe bandwidth reduction) for even W x H rasters
}

/// Completed CPU video frame harvested asynchronously from `ReadbackRing`.
/// Backing storage comes from a pre-allocated fixed-size buffer pool (`Arc<[u8]>` or recycled slab).
#[derive(Debug, Clone)]
pub struct ReadbackFrame {
    pub source: OutputRoutingSource,
    pub tick_id: u64,
    pub pts_ns: u64,
    pub frame_rate: FrameRate,
    pub width: u32,
    pub height: u32,
    pub format: ReadbackFormat,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    /// Tightly packed bytes (row padding stripped; or 256B-aligned when bridging directly into `openmix-video::FrameBufferPool` via `CompositorOutputTap`):
    /// - Rgba8: length = 4 * W * H
    /// - Nv12:  Y plane [0 .. W*H] + interleaved UV plane [W*H .. W*H + W*(H/2)]
    pub data: Arc<[u8]>,
}
```

**Per-Slot Staging State Machine (`K = 4` Pre-Allocated `MAP_READ | COPY_DST` Buffers):**
```text
   +------+   encode copy_texture_to_buffer + submit + buffer.slice(..).map_async(Read)
   | Idle | ---------------------------------------------------------------------------> +------------+
   +------+                                                                              | MapPending |
      ^                                                                                  +-----+------+
      |       strip 256-byte row padding into pooled ReadbackFrame + buffer.unmap()            |
      +----------------------------------------------------------------------------------------+
                                              |
                            device.poll(Poll) sets atomic ready bit -> MappedReady
```

1. **Start-of-Tick Non-Blocking Harvest (Phase 1):** Calls `device.poll(wgpu::Maintain::Poll)` (or `wgpu` version-equivalent non-blocking poll). Any slot whose `map_async` callback fired transitions `MapPending -> MappedReady`. For each `MappedReady` slot (in monotonically increasing `tick_id` order), copy active `row_bytes` from each 256-byte-padded staging row `y * P` into a pre-allocated pooled CPU buffer, drop the `BufferView`, call `buffer.unmap()`, and return the slot to `Idle`.
2. **End-of-Tick Copy Schedule (Phase 7):** Claim one `Idle` slot, encode `encoder.copy_texture_to_buffer` from the completed `Program` texture, submit the command buffer, and immediately register `map_async(wgpu::MapMode::Read, ...)` setting state to `MapPending`.
3. **Backpressure Isolation:** If all `K = 4` staging slots are still `MapPending` (or downstream encoder queues are full), skip scheduling a readback for the current tick, increment `TickOutcome::dropped_readback_ring_full`, and continue rendering live UI / Multiview / Fullscreen outputs at full 60 fps without stalling.
4. **GPU RGBA-to-NV12 Downsample Pass (`ReadbackFormat::Nv12`):** For even `W × H`, an optional two-attachment render pass converts linear `Program` RGB to BT.709 limited-range (or configured matrix/range) `R8Unorm` (`W × H` luma $Y' = 16 + 219 Y'_{\text{norm}}$) and `Rg8Unorm` (`(W/2) × (H/2)` $2 \times 2$ box-averaged chroma $C = 128 + 224 C_{\text{norm}}$) prior to `copy_texture_to_buffer`, cutting PCIe readback traffic from `8.29 MB/frame` to `3.11 MB/frame` at 1080p60 (`62.5%` reduction).

### 6.2 Zero-Copy `openmix-ui` Texture Sharing Contract (`SurfaceTarget` & `SharedTextureHandle`)

`openmix-compositor` owns and exports the exact zero-copy UI sharing types consumed by `openmix-ui` (`06-studio-ui-ux.md` §2.2):

```rust
use std::sync::Arc;
use openmix_core::{InputId, MixId};

/// Canonical surface key consumed by `openmix-ui` (`06-studio-ui-ux.md` §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceTarget {
    Program(MixId),
    Preview(MixId),
    Multiview,
    InputThumbnail(InputId),
}

/// Stable GPU display handle published by `openmix-compositor` for zero-copy `egui_wgpu` sampling.
#[derive(Debug, Clone)]
pub struct SharedTextureHandle {
    pub target: SurfaceTarget,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub view: Arc<wgpu::TextureView>,
}

/// Raw ring-leased output descriptor for low-level GPU consumers (fullscreen/external swapchains).
#[derive(Debug, Clone)]
pub struct OutputView {
    pub view: Arc<wgpu::TextureView>,
    pub format: wgpu::TextureFormat,
    pub width: u32,
    pub height: u32,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct CompositorOutputs {
    pub tick_id: u64,
    pub program_view: OutputView,
    pub preview_view: OutputView,
    pub multiview_view: OutputView,
    pub aux_views: [Option<OutputView>; 3], // Mix2, Mix3, Mix4 Program outputs
}

pub trait UiTextureShare: Send + Sync + std::fmt::Debug {
    /// Returns stable display `TextureView` handles for all active monitors and input thumbnails.
    /// Rebuilt only when active targets are added, removed, or resized (`generation` increments ONLY
    /// on texture creation/resize/device-rebuild — never on steady-state frame ticks).
    fn surface_handles(&self) -> Arc<[SharedTextureHandle]>;
}
```

**Zero-Hazard Synchronization Rule between `OutputRing` and Stable UI Views:**
- `egui_wgpu::Renderer::register_native_texture` expects a stable `wgpu::TextureView` across frames without re-registering every 16.6 ms as `OutputRing` rotates `0 -> 1 -> 2`.
- Therefore, `openmix-compositor` maintains one dedicated device-local **stable display texture** (`TEXTURE_BINDING | COPY_DST`, **never** bound as `RENDER_ATTACHMENT` by compositor passes) per active `SurfaceTarget`.
- At the end of Phase 7, an inexpensive GPU-local `encoder.copy_texture_to_texture` copies the newly completed `OutputRing[write_idx]` into the target's stable display texture on the shared `wgpu::Queue` strictly **before** `egui_wgpu` encodes its UI pass. Thus:
  1. `openmix-ui` never samples a texture currently attached as `RENDER_ATTACHMENT`,
  2. `SharedTextureHandle.generation` remains constant across all steady-state frames (zero `egui` descriptor churn), and
  3. `generation` increments strictly when canvas resolution changes, an input is added/recreated, or a lost GPU device is rebuilt.

---

## 7. Acceptance Criteria & Headless CI Render Test Matrix

### 7.1 Acceptance Criteria (`AC-COMP-01` .. `AC-COMP-15`)

| ID | Criterion | Verification |
| :--- | :--- | :--- |
| `AC-COMP-01` | Compiles cleanly under Rust 2024 with zero manual `unsafe` blocks, `#![warn(missing_debug_implementations)]`, `cargo clippy -p openmix-compositor -- -D warnings`, and `cargo fmt --check`; initializes headless `wgpu` on both Windows DX12 WARP and Linux Vulkan Lavapipe with `Features::empty()`. | CI compile & headless init gate |
| `AC-COMP-02` | **Zero-Allocation Hot Path:** Using a standalone integration test binary (`crates/openmix-compositor/tests/zero_alloc_tick.rs`) with a thread-scoped counting `#[global_allocator]`, `CompositorPlan::prepare_tick` (graph schedule, topological traversal, uniform arena packing, and draw-packet generation) records **0 heap allocations (`alloc` / `realloc`)** across 100 consecutive steady-state ticks driving dirty uploads, active transitions, 4 overlays, Multiview HUD, UI publication, and readback. | `tests/zero_alloc_tick.rs` |
| `AC-COMP-03` | All 7 upload formats (`Rgba8`, `Bgra8`, `Nv12`, `Yuv420p`, `Uyvy`, `Yuy2`, `P010Le`) handle arbitrary valid row strides ($\ge$ active bytes), non-zero plane offsets, 256-byte row alignment padding, and odd dimensions ($65 \times 33$); isolated BT.601, BT.709 & BT.2020 Limited/Full YUV-to-RGB matches an independent `f64` CPU reference within **$\le 1 / 255$** per channel. | `tests/color_formats.rs` |
| `AC-COMP-04` | `Opaque`, `Straight`, and `Premultiplied` alpha ingest normalize accurately into linear `Rgba16Float`; `SourceOver` compositing, linear-light `Fade`, and single-pass `linear_to_srgb` output resolve match independent `f64` CPU oracle within **$\le 2 / 255$** per RGBA8 channel with zero dark-fringe double-premultiplication. | `tests/alpha_pipeline.rs` |
| `AC-COMP-05` | Chroma Key removes target key color ($\alpha = 0$), preserves distant hues ($\alpha = 1$), produces monotonic `smoothstep` edge alpha, and `spill_suppression` attenuates positive key-axis chroma while preserving BT.709 luminance; Luma Key and `invert` complement each other accurately. | `tests/keying.rs` |
| `AC-COMP-06` | Neutral `ColorCorrectionConfig` is an exact identity; RGBLift, Gamma, Gain, Brightness, Contrast, Saturation (`0.0` $\implies$ exact Rec.709 grayscale), and Hue rotation ($\pm 90^\circ, \pm 180^\circ$) match `f64` scalar oracle with zero `NaN`/`Inf` at extreme valid bounds. | `tests/color_grading.rs` |
| `AC-COMP-07` | All 4 `AspectFitMode`s (`Letterbox`, `Cover`, `Stretch`, `PixelExact`), `CropRect` edge clipping, signed `pan_x`/`pan_y`, anisotropic `zoom_x`/`zoom_y`, and 3D perspective `rotation_x/y/z_deg` match CPU-projected landmark coordinates without near-plane wraparound artifacts. | `tests/transforms_3d.rs` |
| `AC-COMP-08` | 10-slot `LayerStack` (`L1..L10`) composites in strict back-to-front order with rounded SDF borders, handles `Virtual` and `Mix2..Mix4` re-entry inputs, suppresses synthetic cyclic `Layer`/`Virtual` back-edges deterministically without recursion or hangs, and clears recycled `InputTexturePool` slabs so prior pixels never leak. | `tests/layers_and_pool.rs` |
| `AC-COMP-09` | All 19 `openmix_core::TransitionKind` variants (`Cut`, `Fade`, `Zoom`, `Wipe`, `Slide`, `Fly`, `CrossZoom`, `FlyRotate`, `Cube`, `CubeZoom`, `VerticalWipe`, `VerticalSlide`, `Merge`, `WipeReverse`, `SlideReverse`, `Stinger1..4`) plus downstream `FadeToBlack` match independent `f64` oracles at $r = 0.0, 0.5, 1.0$ under both `Auto` and reversible `ManualTBar`. | `tests/transitions_golden.rs` |
| `AC-COMP-10` | `Merge` matches shared `InputId` records across reordered slots, smoothly interpolates position/scale/crop/rotation/border once per shared input, fades unmatched `A`-only / `B`-only layers, and falls back to `Fade` when zero `InputId`s match. | `tests/merge_transition.rs` |
| `AC-COMP-11` | Downstream Main bus enforces `Base/Transition -> Channel1 -> Channel2 -> Channel3 -> Channel4 -> FTB`; `OverlayState::Previewing` renders exclusively on Main Preview; `OverlayLayout` + `zoomed` toggle between PiP and full-screen; `Mix2..Mix4` render independently without FTB or Main overlay bleed. | `tests/overlays_and_mixes.rs` |
| `AC-COMP-12` | All 8 `MultiviewLayout` variants partition even ($1920 \times 1080$) and odd ($641 \times 361$) rasters without gaps, rendering accurate `#E53935` PGM / `#2E7D32` PRV tally borders, Overlay `1..4` badges, action/title-safe guides, slot/title/timer glyph strips, and `-60/-18/-6/0 dBFS` segmented stereo audio bars from `AudioMeterFrame`. | `tests/multiview_hud.rs` |
| `AC-COMP-13` | `UiTextureShare::surface_handles()` exposes stable `SharedTextureHandle` views matching `06-studio-ui-ux.md` 1:1; `generation` stays invariant across steady-state ring rotations, increments on resize/recreation, and pinned `OutputRing` slots are never overwritten while leased. | `tests/ui_sharing.rs` |
| `AC-COMP-14` | `ReadbackRing` harvests frames solely via non-blocking `Maintain::Poll`, strips 256-byte row padding into tight `ReadbackFrame` buffers, preserves monotonic PTS, never stalls `render_tick` when all `K = 4` slots are saturated, and validates optional GPU `Nv12` plane sizing (`1.5 B/px`) and color values. | `tests/async_readback.rs` |
| `AC-COMP-15` | Disconnected sources freeze last good frame; newly added sources before first upload render transparent blank; truncated/out-of-bounds plane slices return typed `CompositorError` with zero partial texture corruption; full 1080p60 render-tick `criterion` benchmark (`benches/compositor_tick.rs`) measures GPU/CPU frame budget outside flaky CI wall-clock assertions. | `tests/fault_resilience.rs` + bench |

### 7.2 Headless CI Render Test Matrix & Independent `f64` Oracles

All headless integration tests run in CI without physical cameras, monitors, or proprietary SDKs via:
`cargo test -p openmix-compositor -- --test-threads=1`
using `AdapterSelector::SoftwareFallback` (Windows DX12 **WARP**, Linux Vulkan **Lavapipe**). Goldens are **never** self-recorded from the shader under test; every assertion compares read-back pixels against an independent scalar `f64` CPU oracle (`<= 1/255` tolerance on isolated matrix conversions; `<= 2/255` per RGBA8 channel on full linear-light render passes, probing interior pixels $\ge 2\text{ px}$ from geometric silhouettes):

| Test Suite | Synthetic Inputs & Deterministic Oracle Assertions |
| :--- | :--- |
| **`color_formats.rs`** | Generate 8-bar SMPTE color bars in `f64` $R'G'B'$, quantize forward to `Nv12`, `Yuv420p`, `Uyvy`, `Yuy2`, and MSB-aligned 10-bit `P010Le` across `{Bt601, Bt709, Bt2020} × {Limited, Full}` at both `128×72` (stride `= row_bytes`) and `65×33` (stride `= row_bytes + 37`, non-zero offset, `0xA5` padding sentinel). Verify black `(16,128,128) -> (0,0,0)`, white `(235,128,128) -> (255,255,255)`, primary bars, `P010Le` MSB-shift upload parity, and left-cosited vs centered chroma interpolation at odd columns $x = 2m + 1$. |
| **`alpha_pipeline.rs`** | Composite straight translucent red `(255, 0, 0, 128)` and premultiplied `(128, 0, 0, 128)` in `Rgba8` and `Bgra8` over opaque blue `(0, 0, 255, 255)`. Verify identical linear result `(128/255, 0, 127/255, 1.0)` and sRGB output `(188, 0, 187, 255)` ($\pm 2$). Verify transparent red `(255, 0, 0, 0)` adjacent to opaque white `(255, 255, 255, 255)` exhibits zero red fringe bleed under bilinear zoom. |
| **`keying_and_grading.rs`** | Green-screen subject (`[0, 177, 64]` backdrop + skin-tone/blue foreground + green-spill gray edge) composited over magenta: verify backdrop $\alpha = 0$, foreground $\alpha = 1$, fractional smoothstep ramp, and reduced $+C_b/C_r$ green projection with unchanged $Y'$ when `spill_suppression = 1.0`. Luma ramp `[0.0 .. 1.0]` keyed at `[0.1, 0.5]` normal vs `invert = true`. Color grade probes on `0.25` neutral gray: `gamma = 2.0 -> 0.5`, `gain = 2.0 -> 0.5`, `lift = 0.1 -> 0.35`, `saturation = 0.0` on pure red `-> sRGB(0.2126)`, `hue_deg = +90.0` preserves $Y'$. |
| **`transforms_layers.rs`** | `32×16` 4-quadrant marker texture placed on `64×64` canvas across `Letterbox` (`64×32`), `PixelExact` (`32×16`), `Cover`, and `Stretch`; `CropRect { left: 0.25, ..0 }` clips left quarter without shifting center; `pan_x = 0.5` shifts $+16\text{ px}$; 3D Euler tilt `(20°, -25°, 30°)` matches CPU ray-plane intersection; 10 translucent color bands in `LayerSlot::L1..L10` verify $L_{10}$ occludes $L_9 \dots L_1$ and `BorderConfig { enabled: true, thickness_px: 3.0, corner_radius_px: 8.0 }` matches SDF oracle; cyclic `A -> B -> A` snapshot terminates in 1 tick with `cyclic_edges_suppressed == 1`. |
| **`transitions_golden.rs`** | Render all 19 `TransitionKind`s + `FadeToBlack` at $r \in \{0.0, 0.5, 1.0\}$ (`128×72`, distinct striped red `A` and striped blue `B`):<br>- **Endpoints ($r=0, 1$):** Exact match to clean `A` / `B` across entire raster.<br>- **Midpoints ($r=0.5$):** `Cut` ($r=0.499 \to A$, $0.5 \to B$); `Fade` (linear `(0.5, 0, 0.5, 1)` $\to$ sRGB `(188, 0, 188)`); `Wipe`/`WipeReverse`/`VerticalWipe` (quadrant split + feather ramp); `Slide`/`SlideReverse`/`VerticalSlide` (shifted UV landmark `x + 0.5` / stationary `A`); `Zoom` (central `50%` box = `B`, outer corners = `A`); `CrossZoom` (8-tap `f64` radial average on off-center stripe); `Fly` (`0.9` scale shifted card + drop-shadow alpha probe); `FlyRotate` (CPU 3D inverse-projected probes at $r_y = \pi/6, r_z = \pi/16$); `Cube` & `CubeZoom` (CPU ray-plane intersection against both $\pm 45^\circ$ rotated prism faces, verifying `CubeZoom` recedes toward center vs `Cube`); `Merge` (shared square translated `x: 0.25 -> 0.75` sits cleanly at `x = 0.50` while `A`-only/`B`-only patches sit at `50%` alpha, plus 0-match `Fade` fallback); `Stinger1..4` (`50%` alpha graphic over `A` at $r=0.49$ and over `B` at $r=0.50$, plus reversible T-Bar pullback below `cut_point`); `FadeToBlack` (`50%` linear downstream attenuation after overlays while Preview & `Mix2..4` stay unattenuated). |
| **`multiview_and_io.rs`** | Render all 8 `MultiviewLayout`s at `1920×1080` and odd `641×361`; assert `#E53935` red border on PGM input, `#2E7D32` green border on PRV input, Overlay `1..4` badge pixels, `5%`/`10%` safe-guide white pixels on Preview/Program cells (and absence on clean Program output), and green/yellow/red stereo meter bar heights for `-20 dBFS` L / `-4 dBFS` R `AudioMeterFrame`. Exercise `OutputRing` 3-slot pinning, stable `SharedTextureHandle` generation invariance across 10 ticks + bump on resize, and `ReadbackRing` 4-slot saturation + non-blocking harvest (`Rgba8` and `Nv12`). |
