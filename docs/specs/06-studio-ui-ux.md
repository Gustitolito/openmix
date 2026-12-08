# Specification 06 — Studio UI & Operator UX (`openmix-ui`)

- **Crate**: `openmix-ui`
- **Status**: Wave 1 Clean-Room Specification (M0 — Revision 4, Full 6-Spec Gate C Aligned)
- **License**: Apache-2.0 (100% original clean-room design)
- **Workspace Constraints**: Rust 2024 edition, `#![forbid(unsafe_code)]` at crate root (`crates/openmix-ui/src/lib.rs`), `Debug` on all public types (`missing_debug_implementations = "warn"`), `clippy::pedantic` clean, cross-platform Windows (primary) + Linux/macOS (CI & desktop).

---

## 1. Scope & Clean-Room Boundaries

`openmix-ui` implements the desktop live-production control surface for OpenMix. It presents real-time video monitors, transition controls, an input rack, a broadcast audio mixer, live telemetry, and operator configuration dialogs.

**Clean-Room Invariants**:
1. **No proprietary assets**: All icons, tally indicators, fader tracks, T-bar geometry, meters, and test-pattern previews MUST be rendered procedurally via `egui::Painter` or original Apache-2.0 SVG/vector paths authored for OpenMix. Zero external proprietary bitmaps, XAML/WinForms templates, or copyrighted font bundles.
2. **No edition/licensing gating**: Every feature (all 8 audio mix buses `Master` + `BusA`–`BusG`, 4 overlay channels, 4 video mixes `Mix 1`–`Mix 4`, ISO Record, up to 3 simultaneous streams, 10-layer MultiView per input) is unconditionally available in the UI.
3. **Pure control-plane consumer**: `openmix-ui` owns presentation state only (scroll offsets, active filter tab, open dialog, T-bar pointer drag tracking, collapsed dock flag). Authoritative switcher, audio, and compositor states (including `preset_dirty` and authoritative T-bar state) live in `openmix-core` (`01-core-state-presets.md`), `openmix-audio` (`05-audio-mixer-buses.md`), and `openmix-compositor` (`03-compositor-gpu-transitions.md`).

---

## 2. UI Framework, Threading & GPU Integration

### 2.1 Recommended Rust Desktop Stack
- **Windowing & Event Loop**: `eframe` (`wgpu` feature enabled, `default-features = false` + explicit `wgpu`, `accesskit`, `wayland`/`x11` on Linux, native DX12/Vulkan on Windows).
- **Immediate-Mode UI**: `egui` + `egui_wgpu`.
- **Native File Dialogs**: `rfd` invoked strictly behind `UiBackend::request_file_dialog` on a background worker task so the UI loop never blocks and headless CI tests never touch OS display servers or XDG desktop portals.
- **Lock-Free Snapshot Reads**: `arc_swap::ArcSwap<StudioSnapshot>` and `ArcSwap<AudioMeterFrame>` via `openmix_core::StudioStore`.

### 2.2 Zero-Copy GPU Texture Sharing (`openmix-compositor` -> `openmix-ui`)
`openmix-compositor` (`03-compositor-gpu-transitions.md` §6.2) renders Program, Preview, Multiview, and Input Thumbnails on the shared `wgpu::Device` / `wgpu::Queue` owned by `eframe::CreationContext::wgpu_render_state`, and **owns/exports** `SurfaceTarget`, `SharedTextureHandle`, and `UiTextureShare`. `openmix-ui` imports those types directly rather than redefining them:

```rust
use openmix_compositor::{SharedTextureHandle, SurfaceTarget};

/// Cached UI texture registration entry tracked per `SurfaceTarget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegisteredSurface {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub texture_id: egui::TextureId,
}
```

**GPU Synchronization & Lifecycle Rules**:
1. **Shared `wgpu::Device` & Submission Order**: `openmix-app` initializes `eframe` with `wgpu_options` selecting DX12 (Windows primary) or Vulkan/Metal, then passes `RenderState.device` and `RenderState.queue` to `openmix-compositor`. Compositor render passes are encoded and submitted to the shared `wgpu::Queue` strictly **before** `egui_wgpu` encodes and submits the UI render pass in each frame, guaranteeing GPU memory visibility without CPU-GPU stalls.
2. **Texture Registry Abstraction (`TextureRegistry`)**: All texture registration/update/free calls pass through a trait so runtime uses `egui_wgpu::Renderer` while headless CI tests use `MockTextureRegistry` without a GPU:
   ```rust
   pub trait TextureRegistry: std::fmt::Debug {
       fn register(&mut self, handle: &SharedTextureHandle) -> egui::TextureId;
       fn update(&mut self, texture_id: egui::TextureId, handle: &SharedTextureHandle);
       fn free(&mut self, texture_id: egui::TextureId);
   }
   ```
3. **Cache Policy**:
   - When `handle.target` is absent from `registered: HashMap<SurfaceTarget, RegisteredSurface>`: call `registry.register(&handle)` and insert `RegisteredSurface`.
   - When `handle.generation != cached.generation` or `(handle.width, handle.height) != (cached.width, cached.height)`: call `registry.update(cached.texture_id, &handle)` and update `cached`.
   - When `handle.generation == cached.generation` and dimensions match: reuse `cached.texture_id` at zero cost (zero `wgpu` allocations per frame).
   - When a `SurfaceTarget` disappears from the latest `surface_handles()` slice (e.g., an `InputId` is removed): call `registry.free(cached.texture_id)` and drop the entry within the same frame to prevent VRAM leaks.
4. **Headless Placeholder Mode**: When `surface_handles()` has no entry for a visible monitor/thumbnail (e.g., headless CI or initial frame), `openmix-ui` renders a deterministic procedural placeholder rect using identical 16:9 aspect-ratio geometry.

### 2.3 Threading, Reactive Updates & Non-Blocking Contracts
```text
+-------------------+   Arc<StudioSnapshot> (lock-free read)   +------------------+
|   openmix-core    | ---------------------------------------> |                  |
+-------------------+                                          |                  |
        ^                                                      |                  |
        | try_send(CoreCommand)                                |    openmix-ui    |
+-------+-----------+   Arc<[SharedTextureHandle]>             |  (60fps main UI) |
| openmix-compositor| ---------------------------------------> |                  |
+-------------------+                                          |                  |
        ^                                                      |                  |
        | Arc<AudioMeterFrame> + TelemetrySnapshot             |                  |
+-------+-----------+ ---------------------------------------> +------------------+
|   openmix-audio   |
+-------------------+
```

1. **Zero Blocking on UI Thread**:
   - `StudioApp::update()` MUST NEVER block on mutexes held by audio callbacks, video decoders, network streams, disk I/O, or blocking channel sends.
   - Command dispatch uses bounded non-blocking `try_send()`. On `UiDispatchError::QueueFull`, log a warning and surface a `UiNotice::DispatchFailed` toast rather than stalling the window.
   - File pickers (`Open Preset`, `Save Preset As`, `Add Media File`, `Browse Record Folder`) execute asynchronously behind `UiBackend::request_file_dialog` and return `FileDialogResult` polled at the top of `update()`.
2. **Audio Meter Decoupling**:
   - `openmix-ui` reads `Arc<AudioMeterFrame>` (defined in `01-core-state-presets.md` §4.4, populated from `openmix-audio` `05-audio-mixer-buses.md` §6) at UI frame rate (~60 Hz) without locking audio threads. Master LUFS (`short_term_lufs` / `momentary_lufs`) is read directly from `AudioMeterFrame.master_loudness`.
3. **Frame Pacing & Repaint Policy**:
   - While any video input is `InputState::Running`, a transition or FTB fade is active, audio levels exceed `-90.0 dBFS`, or Record/Stream/ISO/External timers are active, call `ctx.request_repaint_after(Duration::from_millis(16))`.
   - When all inputs are paused/static and outputs are idle, wait reactively for input/event wakeups.

### 2.4 Backend Trait & UI Data Contracts
```rust
use openmix_audio::{AudioCommand, AudioTarget};
use openmix_compositor::{SharedTextureHandle, SurfaceTarget};
use openmix_core::{
    AudioBusId, AudioMeterFrame, CoreCommand, InputCategory, InputId, MixId,
    StudioEvent, StudioSnapshot,
};

/// Errors returned by non-blocking command dispatch from `openmix-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiDispatchError {
    QueueFull,
    Disconnected,
}

/// Real-time video/system telemetry aggregated by `openmix-app` for footer display.
/// Note: Master audio LUFS is read from `AudioMeterFrame.master_loudness`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TelemetrySnapshot {
    pub fps_actual: f32,
    pub fps_target: f32,
    pub render_ms: f32,
    pub cpu_pct: f32,
    pub gpu_pct: f32,
    pub dropped_compositor: u64,
    pub dropped_encoder: u64,
}

/// App-level notifications delivered to `openmix-ui` outside `openmix-core::StudioEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiNotice {
    RecoveryAvailable { timestamp: String },
    PresetSaved { path: std::path::PathBuf },
    DispatchFailed(UiDispatchError),
    FileIoError(String),
}

/// Normalized keyboard event forwarded to `openmix-app` / `ShortcutEngine` (`02` §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiKeyEvent {
    pub key: String, // e.g. "Space", "Enter", "F1", "Digit1"
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutHandled {
    Consumed,
    Unhandled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDialogKind {
    OpenPreset,
    SavePresetAs,
    SelectMediaFile,
    SelectImageOrFolder,
    SelectAudioFile,
    SelectRecordDirectory,
    SelectIsoDirectory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDialogRequest {
    pub request_id: u64,
    pub kind: FileDialogKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDialogResult {
    pub request_id: u64,
    pub kind: FileDialogKind,
    pub path: Option<std::path::PathBuf>,
}

/// Backend boundary decoupling `openmix-ui` from live threads, GPU, and OS dialogs.
pub trait UiBackend: Send + Sync + std::fmt::Debug {
    fn snapshot(&self) -> std::sync::Arc<StudioSnapshot>;
    fn meters(&self) -> std::sync::Arc<AudioMeterFrame>;
    fn telemetry(&self) -> TelemetrySnapshot;
    fn surface_handles(&self) -> std::sync::Arc<[SharedTextureHandle]>;
    fn poll_events(&self) -> Vec<StudioEvent>;
    fn poll_notices(&self) -> Vec<UiNotice>;
    fn dispatch_core(&self, cmd: CoreCommand) -> Result<(), UiDispatchError>;
    fn dispatch_audio(&self, cmd: AudioCommand) -> Result<(), UiDispatchError>;
    fn dispatch_video(&self, cmd: VideoCommand) -> Result<(), UiDispatchError>;
    /// App-implemented preset file I/O (deserialize + LoadPreset / from_snapshot + write + MarkPresetSaved).
    fn open_preset(&self, path: &std::path::Path) -> Result<(), UiNotice>;
    fn save_preset(&self, path: &std::path::Path, name: &str) -> Result<(), UiNotice>;
    fn restore_recovery(&self) -> Result<(), UiNotice>;
    fn discard_recovery(&self) -> Result<(), UiNotice>;
    /// Forwards non-text-focused key presses to `ShortcutEngine` (`02` §6) before built-in defaults run.
    fn forward_key_event(&self, event: UiKeyEvent) -> ShortcutHandled;
    fn request_file_dialog(&self, req: FileDialogRequest);
    fn poll_file_dialog_results(&self) -> Vec<FileDialogResult>;
}
```

**External Types Referenced by `openmix-ui`**:
- From `openmix-core` (`01-core-state-presets.md`): `InputId`, `SlotNumber`, `LayerSlot`, `MixId`, `OverlayChannel`, `OverlayState`, `OverlayMask`, `TallyState`, `TransitionKind`, `TransitionSlotIndex`, `TransitionSlotConfig`, `StingerSlot`, `TBarState`, `InputKind`, `InputSourceConfig`, `InputState`, `InputCategory`, `AspectFitMode`, `Transform2D3D`, `CropRect`, `ChromaKeyConfig`, `LumaKeyConfig`, `ColorCorrectionConfig`, `LayerConfig`, `AudioBusId`, `AudioBusRouting`, `AudioChannelMode`, `AudioDspConfig`, `HeadphonesState`, `StreamStatus`, `OutputRoutingSource`, `CoreCommand`, `StudioSnapshot`, `StudioEvent`, `StudioEventKind`, `AudioMeterFrame`, `StereoMeterReading`, `LoudnessReading`.
- From `openmix-compositor` (`03-compositor-gpu-transitions.md` §6.2): `SurfaceTarget`, `SharedTextureHandle`, `UiTextureShare`.
- From `openmix-audio` (`05-audio-mixer-buses.md`): `AudioCommand`, `AudioTarget` (`Input(InputId)`, `Bus(AudioBusId)`, `Headphones`).
- From `openmix-video` (`04-video-io-streaming.md`): `VideoCommand` (device enumeration refresh and encoder/output sink profile updates).

### 2.5 UI-Owned Presentation State (`StudioUiState`)
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardDensity {
    Compact,
    #[default]
    Standard,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RackViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MixerFilter {
    #[default]
    All,
    ActiveOnly,
    BusesOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputSettingsTab {
    #[default]
    General,
    PositionCrop,
    ColorCorrection,
    Keying,
    Layers,
    AudioDsp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputSettingsTab {
    #[default]
    Streaming,
    Recording,
    IsoRecord,
    ExternalFullscreen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    AddInput,
    InputSettings { input_id: InputId, tab: InputSettingsTab },
    BusDsp { bus: AudioBusId },
    OutputSettings(OutputSettingsTab),
    ShortcutsAndTriggers,
    ConfirmDirtyPreset,
    ConfirmRemoveOnAir { input_id: InputId },
    About,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingPresetAction {
    NewPreset,
    OpenPreset,
    CloseApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastMessage {
    pub severity: ToastSeverity,
    pub text: String,
    pub remaining_ms: u32,
}

/// Presentation-only UI state owned by `openmix-ui`.
/// Authoritative switcher state (including `preset_dirty` and `tbar`) lives in `StudioSnapshot`.
#[derive(Debug, Clone)]
pub struct StudioUiState {
    pub active_mix: MixId,
    pub tbar_dragging: bool,
    pub tbar_drag_start_y: f32,
    pub tbar_drag_start_raw: f32,
    pub active_category: Option<InputCategory>, // None = All
    pub search_query: String,
    pub search_focus_requested: bool,
    pub card_density: CardDensity,
    pub view_mode: RackViewMode,
    pub mixer_collapsed: bool,
    pub mixer_filter: MixerFilter,
    pub show_unused_buses: bool,
    pub show_safe_guides: bool,
    pub double_click_cuts: bool,
    pub ui_scale: f32, // 0.85..=1.50
    pub active_preset_path: Option<std::path::PathBuf>,
    pub recovery_banner_timestamp: Option<String>,
    pub open_modal: Option<ActiveModal>,
    pub modal_key_capture_active: bool,
    pub pending_preset_action: Option<PendingPresetAction>,
    pub local_clip_latched: std::collections::HashMap<AudioTarget, bool>,
    pub toasts: Vec<ToastMessage>,
}
```

### 2.6 Index-Base & Naming Policy (Normative)
To prevent off-by-one bugs across crates and UI widgets, `openmix-ui` enforces these exact canonical `openmix-core` types and index bases:

| Concept | UI Display | Canonical Rust Type & Base | Notes |
| :--- | :--- | :--- | :--- |
| Input Slot | `1`..`N` | `SlotNumber(NonZeroU32)` (`1`-based) | Never `0`-based. |
| Video Mix | `M1`..`M4` | `MixId::{Main, Mix2, Mix3, Mix4}` (`0..=3`) | Never called "mix bus". |
| Quick Transition Slot | `T1`..`T4` | `TransitionSlotIndex::Slot1..Slot4` (`1..=4`) | Distinct from `SlotNumber`. |
| Overlay Channel | `1`..`4` | `OverlayChannel::Channel1..Channel4` (`1..=4`) | Global to `MixId::Main`. |
| MultiView Layer | `Layer 1`..`Layer 10` | `LayerSlot::L1..L10` (`1..=10`) | `L1` bottommost above base, `L10` topmost. |
| Audio Bus | `M`, `A`..`G` | `AudioBusId::{Master, BusA..BusG}` (`0..=7`) | Exactly 8 mix buses; Solo uses `Headphones`. |
| Audio Channel Matrix | `Ch 1`..`Ch 16` | `source_channel: u8` (`0..=15`) | 0-based `ChannelMatrixEntry` (`01` §4.1). |
| Stream Destination | `Stream 1`..`Stream 3` | `channel: u8` (`1..=3`) | `CoreCommand::SetStreaming { channel: Option<u8>, active }`. |

---

## 3. Design System & Visual Tokens

### 3.1 Broadcast Dark Theme Palette
High-contrast neutral charcoal surfaces preserve operator color judgment when inspecting live video exposure and color correction.

| Token | Hex | Usage |
| :--- | :--- | :--- |
| `BG_CANVAS` | `#121316` | Main window background, inter-panel gutters |
| `BG_PANEL` | `#1A1C20` | Top bar, Input Rack, Audio Mixer Dock, Transport bar |
| `BG_CARD` | `#22252B` | Input Cards, Mixer Channel Strips, Modal surfaces |
| `BG_ELEVATED` | `#2A2E36` | Hover states, active tabs, dropdown menus, input fields |
| `BORDER_SUBTLE` | `#323741` | 1px panel dividers, idle card outlines |
| `BORDER_FOCUS` | `#5C9CE6` | Keyboard focus ring (2px high-visibility accent) |
| `TEXT_PRIMARY` | `#F1F3F5` | Primary labels, active titles, numeric readouts |
| `TEXT_SECONDARY` | `#A6ADB8` | Secondary labels, inactive tabs, units (`dB`, `ms`) |
| `TEXT_MUTED` | `#6E7684` | Disabled controls, placeholder text, dB scale ticks |
| `TALLY_PROGRAM` | `#E53935` | Program monitor border, Program card tally, `ON AIR` & `REC` badges |
| `TALLY_PREVIEW` | `#2E7D32` | Preview monitor border, Preview card tally, ready indicators |
| `TALLY_OVERLAY_PRV` | `#FFB300` | Input card dashed amber tally accent when input is in Overlay Preview only |
| `OVERLAY_1` | `#FB8C00` | Overlay Channel 1 pill/indicator (Amber) |
| `OVERLAY_2` | `#1E88E5` | Overlay Channel 2 pill/indicator (Blue) |
| `OVERLAY_3` | `#00ACC1` | Overlay Channel 3 pill/indicator (Cyan) |
| `OVERLAY_4` | `#8E24AA` | Overlay Channel 4 pill/indicator (Purple) |
| `STATUS_WARN` | `#F59E0B` | Streaming connecting/warning, AFV active, dropped frame warning |
| `STATUS_FTB` | `#D84315` | Fade-To-Black latched accent (pulses between `#D84315` and `#E53935`) |
| `METER_GREEN` | `#43A047` | Audio meter `-inf` to `-18.0 dBFS` |
| `METER_YELLOW` | `#FDD835` | Audio meter `-18.0` to `-6.0 dBFS` |
| `METER_RED` | `#E53935` | Audio meter `-6.0` to `0.0 dBFS` |
| `METER_CLIP` | `#FF1744` | Latched clip LED (`clip == true`) |

**Category Tag Colors** (`openmix_core::InputCategory` — 8 colors + `None`):
- `Red` `#E53935`, `Orange` `#FB8C00`, `Yellow` `#FDD835`, `Green` `#43A047`, `Cyan` `#00ACC1`, `Blue` `#1E88E5`, `Purple` `#8E24AA`, `Pink` `#EC407A`.

### 3.2 Typography & Spacing
- **Fonts**:
  - `UI Sans`: Geometric sans-serif (egui default proportional or bundled Apache-2.0 Inter), `12.5px` base body, `11px` compact labels, `14px` section headers.
  - `UI Mono`: Tabular monospace (`egui::FontFamily::Monospace`) with fixed glyph advance for ALL live counters: timecodes (`00:14:32`), dB/LUFS values (`-14.2 dB`), FPS (`59.94`), render time (`2.1 ms`), and input slot numbers.
- **Density & Geometry**:
  - Corner radius: `4px` on cards/buttons, `6px` on modals, `2px` on compact pills/badges.
  - Standard control height: `26px` buttons, `22px` compact pills, `6px` inter-card gap, `8px` panel padding.
  - Minimum hit target: `22x22 px` for icon pills, `>= 32px` height for primary transition buttons (`Cut`, `T1`–`T4`, `FTB`).

---

## 4. Studio Main Window Layout

### 4.1 Spatial Architecture
```text
+-----------------------------------------------------------------------------------+
| [OpenMix]  New | Open | Save* | Save As   [Mix: M1 M2 M3 M4]   [Settings] [?]     |  28px Top Bar
+-----------------------------+-----------------------+-----------------------------+
| PREVIEW  [Slot 2: Cam B]    |    TRANSITION DECK    | PROGRAM  [ON AIR] [00:12:44]|
| +-------------------------+ | [CUT]   [QUICK PLAY]  | +-------------------------+ |
| |                         | | [Fade 500ms v]        | |                         | |  Top Deck
| |   16:9 Live Preview     | | [Wipe 500ms v]  [T]   | |   16:9 Live Program     | |  (38%..52% H)
| |   (Green Tally #2E7D32) | | [Merge 750ms v] [B]   | |   (Red Tally #E53935)   | |
| |                         | | [Zoom 500ms v]  [A]   | |                         | |
| +-------------------------+ | [FTB]  [1][2][3][4]   | +-------------------------+ |
+-----------------------------+-----------------------+-----------------------------+
| INPUT RACK                                      | AUDIO MIXER DOCK          [>>]  |
| [All][Red][Org][Grn][Blu] [Search...] [Size v]  | [All][Active][Buses]            |
| +----------+ +----------+ +----------+          | +---+ +---+ +---+ +---+ +---+   |
| |1 Cam A   | |2 Cam B   | |3 Lower3rd|          | | M | | A | | B | | 1 | | 2 |   |  Bottom
| |[thumb]   | |[thumb]   | |[thumb]   |          | | | | | | | | | | | | | | | |   |  Workspace
| |[VU][1234]| |[VU][1234]| |[VU][1234]|          | | | | | | | | | | | | | | | |   |
| |[M][AFV]* | |[M][AFV]* | |[M][AFV]* |          | |M S| |M S| |M S| |M S| |M S|   |
| +----------+ +----------+ +----------+          | +---+ +---+ +---+ +---+ +---+   |
+-------------------------------------------------+---------------------------------+
| [+ Add Input] | [REC 00:00:00] [STREAM] [EXT] [ISO] [FS] [PLAYLIST] | 60fps 2ms   |  38px Footer
+-----------------------------------------------------------------------------------+
```

### 4.2 Top Menu & Preset Strip (`28px` fixed height)
- **Left**: OpenMix wordmark + Preset actions (`New`, `Open...`, `Save`, `Save As...`) + active preset filename + `*` dirty badge driven strictly by `snapshot.preset_dirty`.
- **Center**: **Active Video Mix Selector** (`M1`, `M2`, `M3`, `M4`). Updates `ui_state.active_mix`, switches the Top Deck monitors to `SurfaceTarget::Preview(active_mix)` / `Program(active_mix)`, and displays a clear `MIX 2`..`MIX 4` pill in monitor headers when `active_mix != MixId::Main`.
- **Right**: `Shortcuts`, `Settings`, `About (?)`.

### 4.3 Top Deck (Monitors & Transition Deck)
Height is adjustable via horizontal splitter (`default: 42%` workspace height, clamped `[240px, 65% viewport]`).

1. **Preview Monitor (Left)**:
   - Renders `SurfaceTarget::Preview(ui_state.active_mix)` inside a 16:9 letterboxed/pillarboxed frame.
   - **Tally Border**: `3px` solid `TALLY_PREVIEW` (`#2E7D32`) when a non-blank input is assigned; `1px` `BORDER_SUBTLE` when `None`/Blank.
   - **Header Strip (`24px`)**: `PRV` badge + Slot `#` + Title, resolution/fps badge, Safe Guides toggle (`[+]` 90% Action / 80% Title / Center cross), Audio PFL/Cue toggle, Input Settings gear.

2. **Center Transition Deck (`236px` wide; `204px` in Standard breakpoint)**:
   - **Primary Actions**:
     - `CUT` button (hotkey `Space`): emits `CoreCommand::Cut { mix: ui_state.active_mix }`.
     - `QUICK PLAY` button: resolves `preview_id = snapshot.mixes[ui_state.active_mix as usize].preview`; if `Some(input)`, emits `CoreCommand::QuickPlay { mix: ui_state.active_mix, input }`.
   - **4 Configurable Quick Transition Slots (`T1`–`T4`, `TransitionSlotIndex::Slot1..Slot4`)**:
     - Trigger button (~72% width): shows `TransitionKind` + `duration_ms` and renders a live progress fill when `active_transition` is running from this slot. Click emits `CoreCommand::TriggerTransitionSlot { mix: ui_state.active_mix, transition_slot, target_input: None }`.
     - Config chevron (`v`, ~28% width): popup to set `TransitionKind` (all 19 variants: `Cut`, `Fade`, `Zoom`, `Wipe`, `Slide`, `Fly`, `CrossZoom`, `FlyRotate`, `Cube`, `CubeZoom`, `VerticalWipe`, `VerticalSlide`, `Merge`, `WipeReverse`, `SlideReverse`, `Stinger1`..`Stinger4`) and `duration_ms` (`0..=30_000 ms`) via `CoreCommand::ConfigureTransitionSlot { config: TransitionSlotConfig { slot, effect, duration_ms } }`.
   - **Vertical T-Bar Slider**:
     - Authoritative state lives in `snapshot.mixes[mix as usize].tbar` (`TBarState { position: f32, inverted: bool }` per `01` §3.2). External API moves are reflected immediately in the slider handle!
     - Visual lever coordinate: `raw_handle_y = if tbar.inverted { 1.0 - tbar.position } else { tbar.position }`.
     - **Inversion & Snap Contract (`01` §3.3 rule 4)**: While dragging, UI computes `raw` (`0.0..=1.0` from top/bottom travel), converts to `logical = if tbar.inverted { 1.0 - raw } else { raw }`, and emits `CoreCommand::SetTBar { mix, position: logical }`. On pointer release, UI applies snap thresholds locally before emitting the final `SetTBar`: if `logical <= 0.03` emit `SetTBar { mix, position: 0.0 }` (core cancels transition); if `logical >= 0.97` emit `SetTBar { mix, position: 1.0 }` (core completes Program/Preview swap and flips `tbar.inverted`); otherwise emit `SetTBar { mix, position: logical }` so the transition holds mid-way.
     - Double-clicking T-Bar emits `CoreCommand::SetTBar { mix, position: if tbar.position >= 0.5 { 1.0 } else { 0.0 } }`.
     - Numeric readout displays `(tbar.position * 100.0).round()`% in `UI Mono`.
   - **Bottom Global Controls (Main Mix Output)**:
     - **`FTB` Button**: Global Main Mix Fade To Black (`CoreCommand::ToggleFadeToBlack`). Pulses `STATUS_FTB` / `TALLY_PROGRAM` when `snapshot.mixes[0].fade_to_black.active`. (Disabled with tooltip when `active_mix != MixId::Main` or always routes to Main Mix with clear `MAIN FTB` label.)
     - **4 Overlay Channel Quick Indicators (`1`, `2`, `3`, `4`)**: Global Main Mix overlays (`OverlayChannel::Channel1..Channel4`). Visual states mapped from `OverlayState`:
       - `Off`: dark card `#22252B`, muted label.
       - `Previewing`: dashed `2px` border in `OVERLAY_1..4`, colored label.
       - `TransitionIn` / `TransitionOut`: animated progress fill in `OVERLAY_1..4`.
       - `OnAir`: solid `OVERLAY_1..4` fill with high-contrast label + tooltip with assigned input title.
       - Left-click: resolves `target = overlay.input.or(overlay.last_input).or(main.preview)`; if `Some(input)`, emits `CoreCommand::OverlayToggle { channel, input }` (if channel is `OnAir` and `overlay.input == Some(x)`, passing `x` transitions it out per `01` §2.2).
       - Shift+Left-click: if `main.preview` is `Some(input)`, emits `CoreCommand::OverlayPreview { channel, input }`.
       - Right-click: opens quick overlay settings popover (`ConfigureOverlay`).

3. **Program / Output Monitor (Right)**:
   - Renders `SurfaceTarget::Program(ui_state.active_mix)` in a 16:9 viewport.
   - **Tally Border**: `3px` solid `TALLY_PROGRAM` (`#E53935`), plus `FTB` dim overlay badge when `snapshot.mixes[0].fade_to_black.active`.
   - **Header Strip (`24px`)**: `PGM` / `ON AIR` pill + Slot `#` + Title, live elapsed active stream/recording timer (`HH:MM:SS` in `UI Mono`), Safe Guides toggle, Master Audio indicator.

### 4.4 Bottom-Left: Input Rack
Occupies left side of Bottom Workspace (`default: 68%` width, min `420px`).

1. **Rack Toolbar (`32px`)**:
   - **Category Filter Tabs**: `All` + the 8 `InputCategory` tabs (`Red`, `Orange`, `Yellow`, `Green`, `Cyan`, `Blue`, `Purple`, `Pink`).
   - **Search Input**: Compact `TextEdit` (`Ctrl+F`), case-insensitive match on slot number or title, with `[x]` clear button.
   - **View Controls**: `CardDensity` cycle (`Compact`, `Standard`, `Large`) + `Grid / List` toggle.

2. **Responsive Input Card Grid (`ScrollArea::vertical`)**:
   - Columns: `((available_width + gap) / (target_card_width + gap)).floor().max(1)`.
   - **Input Card (`BG_CARD`, `4px` radius)**:
     - **Top Tally Accent (`3px`) + Header (`22px`)**:
       - Tally priority: `TALLY_PROGRAM` (`#E53935`) if `snapshot.tally_for_input(input.id) == TallyState::Program`; `TALLY_PREVIEW` (`#2E7D32`) if `TallyState::Preview` via Preview bus; `TALLY_OVERLAY_PRV` (`#FFB300` dashed strip) if `TallyState::Preview` exclusively via an Overlay in `OverlayState::Previewing`; `BORDER_SUBTLE` if `TallyState::Off`.
       - Displays `input.slot` (`UI Mono`), truncated `short_title`/`title` (tooltip shows full title), and `InputCategory` dot.
     - **Live Thumbnail (`16:9`)**:
       - Renders `SurfaceTarget::InputThumbnail(input.id)` (or vector audio badge for `AudioFile` / `AudioDevice`).
       - Single-click emits `CoreCommand::SetPreview { mix: ui_state.active_mix, input: input.id }`. Double-click emits `CoreCommand::Cut { mix: ui_state.active_mix }` (or `QuickPlay` if `double_click_cuts == false` / configured).
       - Dragging card header renders ghost + `#5C9CE6` drop insertion marker; drop emits `CoreCommand::ReorderInput { id: input.id, new_slot }`.
     - **Playback Scrubber** (for `VideoFile`, `AudioFile`, `ImageSequence`, `Playlist` with `playback.duration_ms > 0`):
       - Play/Pause icon (`CoreCommand::PlayPauseInput { id }`), horizontal scrub slider (`CoreCommand::SeekInput { id, position_ms }`), Loop toggle (`CoreCommand::SetInputLoop { id, enabled }`), remaining time (`-01:24` in `UI Mono`).
     - **Mini Stereo VU Bar**: Compact L/R bar reading `meters.inputs.get(&input.id)` (`StereoMeterReading`), colored `METER_GREEN` / `METER_YELLOW` / `METER_RED`.
     - **Card Control Strip (`24px`)**:
       - `1` `2` `3` `4` Overlay pills: lit when `snapshot.overlay_mask_for_input(input.id)` contains the channel. Left-click -> `CoreCommand::OverlayToggle { channel, input: input.id }`; Shift+Left-click -> `CoreCommand::OverlayPreview { channel, input: input.id }`.
       - Mute icon (`CoreCommand::ToggleInputMute { id }`), `AFV` pill (`CoreCommand::SetInputAutoMix { id, enabled: !input.audio.auto_mix }`), Quick Play icon (`CoreCommand::QuickPlay { mix: ui_state.active_mix, input: input.id }`), Settings gear (opens `ActiveModal::InputSettings`).
     - **Context Menu**: `Send to Preview`, `Cut to Program` (`CutDirect`), `Quick Play`, `Duplicate Input` (`DuplicateInput`), `Reset Input` (composed reset commands), `Category Color > ...` (`SetInputCategory`), `Move to Slot...` (`ReorderInput`), `Remove Input` (`RemoveInput` — confirms if `tally == Program`).

### 4.5 Bottom-Right: Audio Mixer Dock
Occupies right side of Bottom Workspace (`default: 32%` width, clamped `[280px, 55% viewport]`, collapsible to a `32px` rail via `[>>]`).

1. **Dock Header (`32px`)**: `AUDIO MIXER`, Master LUFS badge (`meters.master_loudness.short_term_lufs`), filter tabs (`All`, `ActiveOnly`, `BusesOnly`), `Show Unused Buses` toggle, Collapse button `[>>]` / `[<<]`.
2. **Channel Strips (`ScrollArea::horizontal`)**:
   - **Strict Bus Set**: Audio mix buses are **exclusively** `AudioBusId::Master` (`M`) and `BusA`..`BusG` (`A`..`G`, 8 buses total). `Solo` (`PFL`/`AFL`) routes soloed signals to the dedicated hardware **Headphones / Monitor output** (`HeadphonesState`), which is a monitor output rather than an additional mix bus.
   - **Order**: `Master` first -> `BusA`..`BusG` -> Audio input strips (`input.audio.has_audio == true`) ordered by `slot`.
   - **Per-Strip Controls (`64px–74px` wide)**:
     - **Header (`22px`)**: Bus letter or Input `slot` + short title + live tally dot.
     - **Routing Matrix Pills**: Input strips have 2x4 grid `M`, `A`..`G` (`CoreCommand::ToggleInputAudioBus { id, bus }`); Buses `A`..`G` have `-> M` pill (`CoreCommand::SetBusSendToMaster { bus, enabled }`).
     - **Vertical Fader + Dual-Bar L/R Meter**:
       - Fader operates on `0.0..=100.0` quartic perceptual scale (`amp = (v / 100.0)^4` per `01` §4.2), where `100.0` = `0.0 dB` (full-scale unity `1.0`) and `0.0` = `-inf dB`. Double-click resets to `100.0` (`0.0 dB`); `Shift+Drag` gives `0.25x` fine control. Emits `CoreCommand::SetInputVolume { id, volume }` or `CoreCommand::SetBusVolume { bus, volume }`.
       - Dual-bar L/R meter renders `rms_left/right` (`METER_GREEN`/`YELLOW`/`RED`), `peak_left/right` (with optional lightweight UI-side peak-hold decay), dB scale ticks (`0, -6, -12, -24, -48`), and top `4px` Clip LED (`METER_CLIP` when `reading.clip == true` or `local_clip_latched`). Clicking Clip LED clears `local_clip_latched` and emits `AudioCommand::ClearClip { target: Some(audio_target) }`.
     - **Numeric Gain Readout**: `UI Mono` dB string computed via `20.0 * ((v / 100.0).powi(4)).log10()` (`0.0 dB`, `-12.4`, `-inf`).
     - **Bottom Row**: `M` Mute (`ToggleInputMute` / `ToggleBusMute`), `S` Solo (`SetInputSolo` / `SetBusSolo` with `!current`), `AFV` on input strips (`SetInputAutoMix`), and DSP Settings gear.

### 4.6 Bottom Transport & Telemetry Bar (`38px` fixed height)
1. **Left — Creation CTA**: `+ Add Input` button (opens `ActiveModal::AddInput`; `Ctrl+I`) + quick dropdown (`Blank`, `Color`, `TestPattern`).
2. **Center — Output & Automation Toggles**:
   - `Record`: Red dot + elapsed `HH:MM:SS` (`outputs.recording.elapsed_ms`); emits `CoreCommand::SetRecording { active: !current }`.
   - `Stream`: Red when any channel `Live`, amber when `Connecting`/`Reconnecting`, 3 health dots (`1·2·3`); emits `CoreCommand::SetStreaming { channel: None, active: !any_active }`.
   - `External`: `CoreCommand::SetExternalOutput { active: !current }`.
   - `ISO` (`ISO Record`): `CoreCommand::SetIsoRecorder { active: !current }`.
   - `Fullscreen`: `CoreCommand::SetFullscreen { output_index: 1, active: !current }`.
   - `Playlist`: `CoreCommand::SetPlaylistActive { active: !current, playlist_name: None }`.
   - Each toggle has an adjacent gear icon opening `ActiveModal::OutputSettings(...)`.
3. **Right — Live Telemetry Strip (`UI Mono`)**:
   - `FPS`: `telemetry.fps_actual / telemetry.fps_target` (amber `< 95%`, red `< 85%`)
   - `GPU`: `telemetry.render_ms` (amber `> 12.0 ms`, red `> 16.6 ms` at 60fps)
   - `CPU / GPU %`: `telemetry.cpu_pct% · telemetry.gpu_pct%`
   - `DROP`: `telemetry.dropped_compositor + telemetry.dropped_encoder` (amber/red when `> 0`)
   - `LUFS`: `meters.master_loudness.short_term_lufs` (e.g., `-14.1 LUFS`)

---

## 5. Key Operator Dialogs & Workflows

All modals use `BG_CARD`, `1px` `BORDER_SUBTLE`, `6px` radius, close `[X]`, `Escape` dismiss, and non-blocking command dispatch.

### 5.1 Add Input Modal (1:1 `InputKind` / `InputSourceConfig` Mapping)
Two-pane layout: Left Category Rail (`180px`) + Right Form + `Cancel` / `Add Input` footer.

| UI Category Tab | `InputKind` / `InputSourceConfig` Variant(s) | Key Form Fields |
| :--- | :--- | :--- |
| `Color / Test Pattern` | `InputKind::Color`, `TestPattern`, `Blank` | Mode (`Solid Color`, `TestPatternKind`, `Blank`), RGBA color, Animated toggle |
| `Video / Media File` | `InputKind::VideoFile`, `Playlist` | File path (`SelectMediaFile`) or Playlist entries, Loop, Auto-Play |
| `Image / Sequence` | `InputKind::Image`, `ImageSequence` | File/folder (`SelectImageOrFolder`), Sequence `FrameRate` |
| `Audio` | `InputKind::AudioFile`, `AudioDevice` *(per `01` R1)* | File (`SelectAudioFile`) OR enumerated audio capture device + channels |
| `Capture Device` | `InputKind::CaptureDevice` | Enumerated camera/card (`VideoCommand::RefreshDevices`), Res, FPS, PixFmt |
| `Screen / Window` | `InputKind::ScreenCapture` | `ScreenCaptureTarget::Display` vs `Window`, `capture_cursor` |
| `Network Stream` | `InputKind::NetworkStream` | `StreamProtocol` (`Srt`, `Rtmp`, `Rtsp`, `HttpHls`, `Ndi`, `WebRtc`), URL (SRT mode/streamid/passphrase query params per `01`), `latency_ms` |
| `Title / Graphic` | `InputKind::Title` | Built-in vector template (`template_path`), `InputDynamicFields` text/color overrides |
| `Virtual / Mix` | `InputKind::Virtual`, `Mix` | Source `InputId` (for Virtual) or auxiliary `MixId::Mix2..Mix4` (for Mix re-entry) |

### 5.2 Input Settings Drawer / Modal (`InputSettingsTab`)
Non-blocking floating window allowing live visual tuning against Preview/Program:
1. **`General`**: Title / Short Title (`CoreCommand::RenameInput`), `InputCategory` (`SetInputCategory`), `AspectFitMode` (`Letterbox`, `Cover`, `Stretch`, `PixelExact` via `SetInputFitMode`), Auto-Playback (`auto_play`, `auto_restart`, `auto_pause_out` via `SetInputAutoPlayback`), `Loop` (`SetInputLoop`).
2. **`PositionCrop`**: `Transform2D3D` (`pan_x/y`, `zoom_x/y`, `rotation_x/y/z_deg`, `Lock Aspect` UI helper) + `CropRect` (`left/top/right/bottom`) + `Reset` (`ResetInputTransform` + zero `SetInputCrop`).
3. **`ColorCorrection`**: `ColorCorrectionConfig` (`enabled`, `lift`, `gamma`, `gain`, `brightness`, `contrast`, `saturation`, `hue_deg`) + `Reset` (`ResetInputColorCorrection`).
4. **`Keying`**: `ChromaKeyConfig` (`enabled`, `key_color_rgb` + preview eyedropper, `similarity`, `smoothness`, `spill_suppression`) and `LumaKeyConfig` (`enabled`, `threshold_min`, `threshold_max`, `smoothness`, `invert`). Emits `SetInputChromaKey` / `SetInputLumaKey`.
5. **`Layers`** (`LayerSlot::L1..L10`, UI `Layer 1..Layer 10`):
   - 10-slot list with eye visibility (`SetLayerVisibility`), source `InputId` selector (`SetLayer`), `Transform2D3D` (`SetLayerTransform`), `CropRect` (`SetLayerCrop`), `BorderConfig`, and quick layout presets (`PiP`, `Side-by-Side`, `3-Up`, `Quad`).
6. **`AudioDsp`**:
   - Strip params: `gain_db` (`-24..=+24 dB`), `balance` (`-1.0..=+1.0`), `delay_ms` (`0..=500 ms`), `AudioChannelMode` (`Stereo`, `MonoSum`, `LeftOnly`, `RightOnly`, `SwapLR`, `CustomMatrix` 16-ch grid `0..=15`).
   - `AudioDspConfig` (`01` §4.1): `hpf_enabled`/`hpf_freq_hz`, `eq_enabled`/3-band (`eq_low_gain_db`, `eq_mid_gain_db`, `eq_high_gain_db`), `gate_enabled`/`gate_threshold_db`, `comp_enabled`/`comp_threshold_db`/`comp_ratio`, `limiter_enabled`/`limiter_ceiling_db`. Emits `CoreCommand::SetInputAudioDsp` (or `SetBusDsp` in `ActiveModal::BusDsp`).

### 5.3 Streaming, Recording, ISO & Output Settings Modal
1. **Streaming (`channel: 1..=3`)**: Enable, Start/Stop (`CoreCommand::SetStreaming { channel: Some(c), active }`), Protocol, URL, masked Stream Key, Encoder (`Auto HW`, `NVENC`, `QSV`, `AMF`, `Software x264`), Bitrate, Audio Bus, live RTT/Dropped stats (`VideoCommand::UpdateOutputConfig`).
2. **Recording**: Directory (`SelectRecordDirectory`), Filename template, Container (`Fragmented MP4`, `MKV`, `MOV`), Encoder/Quality, Audio Bus, Free disk space.
3. **ISO Record (`IsoRecorder`)**: Directory (`SelectIsoDirectory`), Container, per-input checkboxes emitting `CoreCommand::SetIsoRecorderInputs { inputs }`.
4. **External & Fullscreen**: External sink (`NDI` / `Virtual Camera` / `SDI`), Fullscreen display `1`/`2` target monitor and `OutputRoutingSource` (`CoreCommand::SetFullscreenSource`).

### 5.4 Shortcuts & Triggers Editor
- **Shortcuts Tab**: Filterable table (`Trigger` -> `Function`, `Input`, `Value`, `Duration`, `Mix`), Add/Edit dialog with `Capture Key` mode (`ui_state.modal_key_capture_active = true`), conflict indicator. Rules are managed via `ShortcutEngine` (`02` §6).
- **Triggers / Activators Tab**: Rules bound to `OnTransitionIn`, `OnTransitionOut`, `OnCompletion`, `OnOverlayIn`, `OnOverlayOut` -> Target Function + Input + Delay (`ms`).

### 5.5 Preset Flows (`New`, `Open`, `Save`, `Save As`, Crash Recovery)
- `snapshot.preset_dirty` triggers `ActiveModal::ConfirmDirtyPreset` (`Save`, `Don't Save`, `Cancel`) on `New` (`CoreCommand::ResetStudio`), `Open`, or window close.
- `Open` / `Save` / `Save As` invoke `UiBackend::open_preset` / `save_preset` (which handle file I/O + `CoreCommand::LoadPreset` / `StudioPreset::from_snapshot` + `CoreCommand::MarkPresetSaved`).
- On `UiNotice::RecoveryAvailable { timestamp }`, display top non-blocking banner with `[Restore Session]` (`UiBackend::restore_recovery`) and `[Discard]` (`UiBackend::discard_recovery`).

---

## 6. Keyboard Navigation, Accessibility & Responsiveness

### 6.1 Key Precedence & Focus-Guard Invariant (`02` §6 Alignment)
Because `openmix-ui` does not depend on `openmix-api`, keyboard shortcuts obey a strict two-stage dispatch order:
1. **Focus-Guard Gate**: Whenever `ctx.wants_keyboard_input() || ui_state.modal_key_capture_active` is `true`, **ALL** live switcher and output hotkeys (`Space`, `Enter`, `0`..`9`, `Shift+1..4`, `F1..F4`, `F9`, `Ctrl+M`, `Ctrl+R`) are suppressed. Only `Escape` and standard text-editing keys execute inside focused text fields.
2. **User `ShortcutEngine` Precedence**: If the focus guard is clear, `openmix-ui` forwards the `UiKeyEvent` via `UiBackend::forward_key_event(event)`. If `ShortcutEngine` (`02` §6) has an enabled `TriggerSource::Keyboard` rule matching that key, it returns `ShortcutHandled::Consumed` and `openmix-ui` **does not** also fire its built-in default action.
3. **Built-In Defaults** (executed only on `ShortcutHandled::Unhandled`):

| Key Combination | Action | Command Emitted |
| :--- | :--- | :--- |
| `Space` | Cut Preview -> Program (active Mix) | `CoreCommand::Cut { mix }` |
| `Enter` | Trigger Quick Transition `T1` | `CoreCommand::TriggerTransitionSlot { mix, transition_slot: Slot1, target_input: None }` |
| `1`..`9` | Select Slot `1`..`9` to Preview | Resolve `snapshot.input_by_slot(1..=9)` -> `CoreCommand::SetPreview` (no-op if absent) |
| `0` | Select Slot `10` to Preview | Resolve `snapshot.input_by_slot(10)` -> `CoreCommand::SetPreview` (no-op if <10) |
| `Shift+1`..`Shift+4` | Toggle Overlay `Channel1..Channel4` | Uses Main Preview if channel Off (`CoreCommand::OverlayToggle { channel, input }`) |
| `F1`..`F4` | Trigger Quick Transition `T1`..`T4` | `CoreCommand::TriggerTransitionSlot { mix, transition_slot: Slot1..4, target_input: None }` |
| `F9` | Toggle Fade To Black (`FTB`) | `CoreCommand::ToggleFadeToBlack` |
| `Ctrl+M` | Toggle Master Audio Mute | `CoreCommand::ToggleBusMute { bus: AudioBusId::Master }` |
| `Ctrl+R` | Toggle Recording | `CoreCommand::SetRecording { active: !current }` |
| `Ctrl+F` | Focus Input Rack search box | Sets `ui_state.search_focus_requested = true` |
| `Ctrl+I` | Open Add Input modal | Opens `ActiveModal::AddInput` |
| `Ctrl+N` / `O` / `S` / `Shift+S` | New / Open / Save / Save As Preset | Dirty check / file dialog / `ResetStudio` / `save_preset` |
| `Escape` | Close top modal / clear search / release focus | UI local action |

### 6.2 Accessibility & Colorblind Safety
- **Shape + Text + Color**: Tally and status indicators never rely solely on color (`PRV`/`PGM`/`ON AIR` text badges; solid vs dashed vs muted overlay buttons; `M`/`S` letters + icons; `REC`/`LIVE`/`ISO` labels + timers).
- **AccessKit & Tooltips**: All icon-only buttons attach `WidgetInfo::labeled(WidgetType::Button, enabled, "<label>")` and hover tooltips showing bound hotkeys.

### 6.3 Responsive Breakpoints & DPI Scaling
- **DPI Scaling**: `ctx.set_pixels_per_point(native_ppp * ui_state.ui_scale)` (`0.85..=1.50`).
- **Breakpoints** (logical points `screen_rect.width()`):
  - **Wide (`>= 1500 pt`)**: Full Top Deck (`236pt` Transition Deck), 4–6 cards/row, expanded Audio Mixer (`32%` width).
  - **Standard (`1180..1499 pt`)**: Transition Deck `204pt`, 3–4 cards/row, Audio Mixer `30%` width.
  - **Compact (`< 1180 pt`, min `1024x640 pt`)**: Audio Mixer defaults to collapsed `32pt` rail (expandable as drawer), Input Rack full width (2–3 cards/row), Top Deck maintains 16:9 aspect ratio.

---

## 7. Acceptance Criteria & Test Matrix (Room B)

### 7.1 Acceptance Criteria
1. **Zero Unsafe & Clean Lint**: `openmix-ui` has `#![forbid(unsafe_code)]`, passes `cargo fmt --all -- --check`, and passes `cargo clippy --workspace --all-targets -- -D warnings`.
2. **Performance Budget**: Headless `criterion` benchmark (`cargo bench -p openmix-ui`) renders 1 frame with 32 inputs, 8 audio buses, and active animations in `< 4 ms` median; CI stress test uses a non-flaky `< 16 ms` ceiling (or `#[ignore]`).
3. **Headless CI Independence**: All tests `UI-01..UI-17` execute deterministically via `MockUiBackend` + `MockTextureRegistry` + `egui::Context::run` on Windows and Linux CI without GPUs, display servers, cameras, or OS file-dialog portals.
4. **GPU Texture Lifecycle**: Adding, resizing (`generation` bump), and removing inputs accurately calls `register`, `update`, and `free` on `TextureRegistry` with zero leaked IDs.
5. **Focus-Guard & Authority**: Typing into text fields never emits switcher/output commands; `ShortcutEngine` overrides built-in hotkeys when returning `Consumed`; T-Bar and `preset_dirty` follow `StudioSnapshot`.

### 7.2 Headless UI State & Interaction Test Matrix

| Test ID | Category | Scenario & Synthetic Input | Expected Assertion |
| :--- | :--- | :--- | :--- |
| `UI-01` | Layout & Breakpoints | Render `StudioApp` at `1920x1080`, `1280x720`, `1024x640` with 12 inputs | Zero panics/negative rects; 16:9 monitors preserved; `< 1180 pt` auto-collapses mixer rail. |
| `UI-02` | Tally & Snapshot Sync | `StudioSnapshot` with Slot 1 Program, Slot 2 Preview, Slot 3 Overlay 1 (`OnAir`) | Preview shows `#2`, Program `#1` + `ON AIR`, Card 1 `TALLY_PROGRAM`, Card 2 `TALLY_PREVIEW`, Card 3 Overlay `1` active. |
| `UI-03` | Hotkey Dispatch | Press `Space`, `Enter`, `F2`, `F9`, `1`, `0`, `Shift+3` unfocused (`Unhandled` by mock shortcuts) | Emits `Cut`, `TriggerTransitionSlot(Slot1)`, `TriggerTransitionSlot(Slot2)`, `ToggleFadeToBlack`, `SetPreview(slot 1)`, `SetPreview(slot 10)` (or no-op if <10), `OverlayToggle(Channel3, main_preview)`. |
| `UI-04` | Focus-Guard Safety | Focus search (`Ctrl+F`), press `1`, `Space`, `Enter`, `Ctrl+M`, `Ctrl+R`; then `Escape` + `Space` | **Zero** switcher/mute/record commands while focused; after `Escape`, `Space` emits `Cut`. |
| `UI-05` | T-Bar Drag & Release | Drag T-Bar `0.0 -> 0.50` (release), then `0.50 -> 0.98` (release); also push external `tbar.position = 0.4`, `inverted = true` | Emits `SetTBar { position: 0.50 }`, then snap `SetTBar { position: 1.0 }`; UI handle reflects inverted external `0.4`. |
| `UI-06` | T-Bar Cancel Drag | Drag T-Bar `0.0 -> 0.25 -> 0.02` and release | Emits snap `CoreCommand::SetTBar { mix, position: 0.0 }`. |
| `UI-07` | Card Drag-Reorder | Drag Input Card 1 header to Card 3 drop target | Emits `CoreCommand::ReorderInput { id: slot1_id, new_slot: SlotNumber(3) }`. |
| `UI-08` | Category & Search | 3 `Red` + 2 `Pink` inputs; select `Red`, then filter text | Cards narrow `5 -> 3 -> 1`; `All` restores `5`. |
| `UI-09` | Audio Fader & Routing | Double-click Bus `A` fader, Mute Input 1, toggle Bus `B` pill on Input 1, toggle `-> M` on Bus `A` | Emits `SetBusVolume(BusA, 100.0)`, `ToggleInputMute`, `ToggleInputAudioBus(Input1, BusB)`, `SetBusSendToMaster(BusA, ...)`. |
| `UI-10` | Meter Clip & Telemetry | Push `AudioMeterFrame` (`clip = true`, `short_term_lufs = -14.2`) + `TelemetrySnapshot` (`dropped_encoder = 3`) | Clip LED latches; footer shows `-14.2 LUFS` and `3` warning; clicking clip LED emits `AudioCommand::ClearClip`. |
| `UI-11` | Add Input Modal | Open Add Input, pick `Network Stream`, enter SRT URL/port/latency, click `Add Input` | Emits `CoreCommand::AddInput` with `InputSourceConfig::NetworkStream` and closes modal. |
| `UI-12` | Input Settings Live Edit | Open Slot 2 settings, switch to `Keying`, enable Chroma & drag similarity | Emits live `CoreCommand::SetInputChromaKey`; `Reset` restores defaults. |
| `UI-13` | MultiView 10-Layer Editor | Open `Layers`, enable `Layer 1` & `Layer 2`, click `Side-by-Side` | Emits `CoreCommand::SetLayer` for `LayerSlot::L1` and `LayerSlot::L2` with side-by-side coordinates. |
| `UI-14` | Preset Dirty Guard | `snapshot.preset_dirty = true`, click `New` -> confirmation modal -> `Cancel` | Guard modal appears; `Cancel` aborts without emitting `CoreCommand::ResetStudio`. |
| `UI-15` | GPU Texture Lifecycle | Run `MockTextureRegistry` with `SharedTextureHandle` add, `generation` bump, input removal | Calls `register` (1x), `update` (only on generation bump), and `free` (on removal); zero orphaned handles. |
| `UI-16` | Multi-Mix Selector | Click `M2` in Top Bar, select Card 4, press `Space` | Headers display `MIX 2`; commands emit with `mix: MixId::Mix2`. |
| `UI-17` | Shortcut Override | Mock `forward_key_event` returns `ShortcutHandled::Consumed` on `Space` | `openmix-ui` does **not** emit default `CoreCommand::Cut`. |

---

## Appendix A — Complete UI Command Contract Matrix

Every user interaction in `openmix-ui` maps deterministically to one of these typed commands (`CoreCommand` in `01-core-state-presets.md`, `AudioCommand` in `05-audio-mixer-buses.md`, `VideoCommand` in `04-video-io-streaming.md`):

| UI Interaction | Command Enum & Variant | Exact Typed Fields (`01` / `05` / `04`) |
| :--- | :--- | :--- |
| Cut (`Space` / Button / DblClick) | `CoreCommand::Cut` | `{ mix: MixId }` |
| Deck Quick Play | `CoreCommand::QuickPlay` | `{ mix: MixId, input: InputId }` (UI resolves `mix.preview`) |
| Card Quick Play | `CoreCommand::QuickPlay` | `{ mix: MixId, input: InputId }` |
| Quick Transition (`T1`–`T4` / `Enter` / `F1`–`F4`) | `CoreCommand::TriggerTransitionSlot` | `{ mix: MixId, transition_slot: TransitionSlotIndex, target_input: None }` |
| Configure `T1`–`T4` Slot | `CoreCommand::ConfigureTransitionSlot` | `{ config: TransitionSlotConfig { slot, effect, duration_ms } }` |
| T-Bar Drag / Snap Release | `CoreCommand::SetTBar` | `{ mix: MixId, position: f32 }` (UI applies inversion & `0.03`/`0.97` snap) |
| Fade To Black (`FTB` / `F9`) | `CoreCommand::ToggleFadeToBlack` | unit variant (global Main Mix) |
| Overlay Toggle (Deck / Card / `Shift+1..4`) | `CoreCommand::OverlayToggle` | `{ channel: OverlayChannel, input: InputId }` |
| Overlay Preview (`Shift+Click`) | `CoreCommand::OverlayPreview` | `{ channel: OverlayChannel, input: InputId }` |
| Overlay Configure (Right-Click) | `CoreCommand::ConfigureOverlay` | `{ channel, effect, duration_ms, is_stinger, stinger_slot, layout, auto_off_ms }` |
| Select Input to Preview (Card Click / `1..9,0`) | `CoreCommand::SetPreview` | `{ mix: MixId, input: InputId }` |
| Context Menu Direct Cut | `CoreCommand::CutDirect` | `{ mix: MixId, input: InputId }` |
| Add Input Modal `OK` | `CoreCommand::AddInput` | `{ id: None, title, short_title: None, category, source, insert_at: None, auto_assign_bus: true }` |
| Duplicate / Remove Input | `CoreCommand::DuplicateInput` / `RemoveInput` | `{ source, new_id: None, title: None }` / `{ id }` |
| Reset Input (Context Menu) | Composed `CoreCommand`s | `ResetInputTransform`, `ResetInputColorCorrection`, zero `SetInputCrop`, disable `Chroma`/`LumaKey` |
| Reorder Card Drag-Drop / Move | `CoreCommand::ReorderInput` | `{ id: InputId, new_slot: SlotNumber }` |
| Rename Input / Set Category Color | `CoreCommand::RenameInput` / `SetInputCategory` | `{ id, title, short_title }` / `{ id, category: InputCategory }` |
| Media Play/Pause / Loop / Auto-Play | `CoreCommand::PlayPauseInput` / `SetInputLoop` / `SetInputAutoPlayback` | `{ id }` / `{ id, enabled }` / `{ id, auto_play, auto_restart, auto_pause_out }` |
| Media Scrub Bar | `CoreCommand::SeekInput` | `{ id: InputId, position_ms: u64 }` |
| Input Transform / Crop / Fit | `CoreCommand::SetInputTransform` / `SetInputCrop` / `SetInputFitMode` | `{ id, transform }` / `{ id, crop }` / `{ id, fit_mode }` |
| Color Correction | `CoreCommand::SetInputColorCorrection` / `ResetInputColorCorrection` | `{ id, config }` / `{ id }` |
| Chroma / Luma Keying | `CoreCommand::SetInputChromaKey` / `SetInputLumaKey` | `{ id, config }` |
| MultiView Layer Edit | `CoreCommand::SetLayer` / `SetLayerVisibility` / `SetLayerTransform` / `SetLayerCrop` | `{ parent: InputId, layer_slot: LayerSlot, ... }` |
| Transport: Record / External / ISO / FS / Playlist | `CoreCommand::SetRecording` / `SetExternalOutput` / `SetIsoRecorder` / `SetFullscreen` / `SetPlaylistActive` | `{ active: !current }` (`SetFullscreen` adds `output_index: 1 | 2`) |
| Transport: Stream Toggle | `CoreCommand::SetStreaming` | `{ channel: Option<u8>, active: bool }` |
| Preset `New` | `CoreCommand::ResetStudio` | unit variant (after dirty guard) |
| Preset `Open` / `Save` / Recovery | `UiBackend::open_preset` / `save_preset` / `restore_recovery` / `discard_recovery` | File I/O + `LoadPreset` / `from_snapshot` + `MarkPresetSaved` |
| Audio Fader Drag / Unity (`100.0`) | `CoreCommand::SetInputVolume` / `SetBusVolume` | `{ id, volume: 0.0..=100.0 }` / `{ bus, volume: 0.0..=100.0 }` |
| Audio Mute / Solo / AFV | `CoreCommand::ToggleInputMute` / `ToggleBusMute` / `SetInputSolo` / `SetBusSolo` / `SetInputAutoMix` | `{ id, ... }` / `{ bus, ... }` |
| Input -> Bus Route Pill (`M`, `A`..`G`) | `CoreCommand::ToggleInputAudioBus` | `{ id: InputId, bus: AudioBusId }` |
| Bus `A`..`G` -> Master Route (`-> M`) | `CoreCommand::SetBusSendToMaster` | `{ bus: AudioBusId, enabled: bool }` |
| Gain / Balance / Delay / Matrix / DSP | `CoreCommand::SetInputGainDb` / `SetInputBalance` / `SetInputAudioDelay` / `SetInputAudioChannelMode` / `SetInputAudioDsp` / `SetBusDsp` | `{ id | bus, ... }` |
| Clear Clip LED / Reset Loudness | `AudioCommand::ClearClip` / `ResetLoudness` | `{ target: Option<AudioTarget> }` / unit variant |
| Refresh Devices / Output Sink Config | `VideoCommand::RefreshDevices` / `UpdateOutputConfig` | `{}` / `{ config: OutputSinkConfig }` |
