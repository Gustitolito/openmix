# Spec 09 — Dedicated Fullscreen Output Window (2nd Monitor)

- **Document ID:** `SPEC-09`
- **Crates:** `crates/openmix-core`, `crates/openmix-compositor`, `crates/openmix-api`, `crates/openmix-ui`, `crates/openmix-app`
- **Status:** Draft v1.0 (`v0.3.0` Milestone — Issue `#3`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]`, `clippy::pedantic` clean, `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

OpenMix provides up to **two independent, hardware-accelerated, borderless Fullscreen output windows** (`output_index` `1` and `2`) routable to `Program`, `Preview`, `Multiview`, `Mix 2..4`, or any individual `Input #N` on any connected monitor.

1. **Zero-Copy Shared `wgpu::Device` Rendering:** Fullscreen viewports run inside `eframe`'s native multi-viewport renderer (`show_viewport_deferred`), sharing the exact `wgpu::Device`, `wgpu::Queue`, and `WgpuTextureRegistry` (`egui::TextureId`) with the Studio main window — zero CPU readback for fullscreen display!
2. **Clean-Room & Safe:** Zero `unsafe` code (`#![forbid(unsafe_code)]` preserved across `openmix-core`, `openmix-compositor`, `openmix-ui`, `openmix-app`).
3. **Unconditional Multi-Output Access:** Both Fullscreen 1 and Fullscreen 2 and all routing targets (`Program`, `Preview`, `Multiview`, `Mix 2..4`, `Input`) are unconditionally available.

---

## 1. Core & Preset State (`openmix-core`)

### 1.1 Monitor Target Fields & Commands
Extend `FullscreenState` (`crates/openmix-core/src/outputs.rs`) backward-compatibly:
```rust
pub struct FullscreenState {
    pub active: bool,
    pub output_2_active: bool,
    pub source_1: OutputRoutingSource,
    pub source_2: OutputRoutingSource,
    /// Target OS monitor index (0-based into `available_monitors()`).
    /// `None` => automatic selection (first non-primary monitor if available, else primary `0`).
    #[serde(default)]
    pub monitor_1: Option<usize>,
    #[serde(default)]
    pub monitor_2: Option<usize>,
}
```
Add `CoreCommand::SetFullscreenMonitor { output_index: u8, monitor_index: Option<usize> }` (`output_index` validated in `1..=2`, updates `monitor_1`/`monitor_2` and marks preset dirty).

Extend `OutputsConfigPreset` (`crates/openmix-core/src/preset.rs`) with `#[serde(default)] pub fullscreen_monitor_1: Option<usize>` and `#[serde(default)] pub fullscreen_monitor_2: Option<usize>` so existing `.omx.json`/`.omx.toml` presets deserialize identically.

### 1.2 API & Shortcut Extensions (`openmix-api`)
- Support `Fullscreen2`, `Fullscreen2On`, `Fullscreen2Off` in `openmix-api` function catalog & dispatcher (`output_index: 2`).
- Extend `SetOutputFullscreen` / `SetOutputFullscreen2` `Value` parsing to accept `"Mix2"`, `"Mix3"`, `"Mix4"` (case-insensitive) in addition to `"Output"`, `"Preview"`, `"Multiview"`, `"Input"`.
- Emit `<fullscreen2>True|False</fullscreen2>` alongside `<fullscreen>` only if non-breaking, OR keep `<fullscreen>` unchanged and document `fullscreen_2` in JSON `/api/v1/state` (`StudioSnapshot.outputs.fullscreen` already serializes all fields in JSON!). *(Keep existing XML schema untouched so strict XML snapshot tests stay green.)*

---

## 2. Full-Resolution Input Routing in Compositor (`openmix-compositor`)

For `Program`, `Preview`, `Multiview`, and `Mix 2..4`, `CompositorContext` already publishes full canvas-resolution `OUTPUT_FORMAT` stable textures (`SurfaceTarget::Program(MixId)`, `SurfaceTarget::Preview(MixId)`, `SurfaceTarget::Multiview`).

To ensure `OutputRoutingSource::Input(id)` ALSO displays at full production canvas resolution (`1920x1080` / `3840x2160`) rather than a `320x180` thumbnail:
1. Add `SurfaceTarget::Fullscreen(u8)` (`1` or `2`) in `openmix-compositor`.
2. When `snapshot.outputs.fullscreen.active` (for `1`) or `output_2_active` (for `2`) routes `OutputRoutingSource::Input(id)`:
   - `CompositorContext` resolves `TexRef::Canvas(handle)` via `PipelineKind::Resolve` into a lazily-allocated `OUTPUT_FORMAT` stable texture (`SurfaceTarget::Fullscreen(1|2)`), incurring **zero VRAM and zero extra render passes** when fullscreen is inactive or routing `Program`/`Preview`/`Multiview`/`Mix 2..4`.
   - Update `CompositorPlan` / `OutputSlot` cleanly while preserving `zero_alloc_tick.rs` (`0` heap allocations in steady-state ticks!).

---

## 3. Multi-Monitor Enumeration & Fullscreen Viewport (`openmix-ui` & `openmix-app`)

### 3.1 Monitor Enumeration (`openmix-ui`)
```rust
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorDescriptor {
    pub index: usize,
    pub name: String,
    pub width_px: u32,
    pub height_px: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}
```
- In `desktop.rs` (`DesktopApp`), enumerate monitors from `frame.winit_window()` (`window.available_monitors()` + `window.primary_monitor()`, which matches `egui_winit`'s `ViewportBuilder::with_monitor(idx)` and `ViewportCommand::SetMonitor(idx)` 1:1!) and publish into `UiBackend` / `StudioApp`.
- Deterministic monitor resolution helper (`resolve_monitor_index(configured: Option<usize>, output_index: u8, monitors: &[MonitorDescriptor]) -> Option<usize>`):
  - If `Some(idx)` and `idx < monitors.len()`, returns `Some(idx)`.
  - If `None` (`Auto`):
    - Output 1 picks the first monitor where `!m.is_primary`, falling back to `0` if only 1 monitor exists.
    - Output 2 picks the second non-primary monitor (or first non-primary if different from Output 1), falling back to `0`.

### 3.2 Borderless Fullscreen Viewports (`show_viewport_deferred`)
For each active fullscreen output (`1` when `snapshot.outputs.fullscreen.active`, `2` when `snapshot.outputs.fullscreen.output_2_active`):
- Maintain a stable `ViewportId` (`ViewportId::from_hash_of(("openmix_fullscreen_output", output_index))`).
- Update a shared `Arc<FullscreenViewportState>` (`output_1`, `output_2`) every root frame containing the resolved `RegisteredSurface` (`egui::TextureId`, `width`, `height`) and a repaint helper.
- Call `ctx.show_viewport_deferred(viewport_id, builder, move |ui, _| { ... })` with:
  - `ViewportBuilder::default().with_title(format!("OpenMix Fullscreen {output_index}")).with_decorations(false).with_fullscreen(true)`
  - Plus `.with_monitor(idx)` when `resolve_monitor_index` returns `Some(idx)`.
- Inside the fullscreen viewport:
  - Fill black (`Color32::BLACK`) with zero inner/outer margins (`Frame::NONE.fill(Color32::BLACK)`).
  - Paint the resolved `TextureId` centered and aspect-ratio-fitted (`16:9` / surface ratio) across the viewport rect.
  - Pressing `Escape` or double-clicking the fullscreen window (or handling `ViewportEvent::Close`) dispatches `CoreCommand::SetFullscreen { output_index, active: false }`.
- **Repaint Coordination:** When `Fullscreen` is active, `StudioApp::show_registered` and `AppUiBackend::repaint` call `ctx.request_repaint_of(viewport_id)` so the secondary monitor updates smoothly at 60 fps even when the Studio main window is unfocused or minimized!

### 3.3 Studio UI Controls
- Footer `FS` button toggles Fullscreen 1 (`SetFullscreen { output_index: 1, active: !active }`), shows tooltip with monitor + source, and supports right-click quick source/monitor menu.
- Built-in `F11` hotkey (when focus guard is clear) toggles Fullscreen 1.
- `Output Settings -> External / Fullscreen` tab provides for both Fullscreen Display 1 and Display 2:
  - Target Monitor dropdown (`Auto (Secondary)` + enumerated monitors `Monitor N · WxH (Primary)`).
  - Source dropdown (`Program`, `Preview`, `Multiview`, `Mix 2..4`, `Input #N`).
  - Active toggle button (`Activate / Deactivate`).

---

## 4. Acceptance Criteria

1. `CoreCommand::SetFullscreenMonitor`, `FullscreenState::{monitor_1, monitor_2}`, and preset backward compatibility pass unit & integration tests in `openmix-core`.
2. `CompositorContext` renders `SurfaceTarget::Fullscreen(1|2)` at full canvas resolution when `OutputRoutingSource::Input(id)` is active, with `0` extra steady-state heap allocations and clean `read_surface_blocking` verification.
3. `openmix-ui` unit tests (headless `TestBackend`) verify `resolve_monitor_index`, `F11` toggle, footer `FS` toggle, `OutputSettings` monitor/source controls, and fullscreen render state resolution for `Program`, `Preview`, `Multiview`, `Mix2..4`, and `Input`.
4. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo clippy -p openmix-ui --all-targets --features desktop -- -D warnings`, and `cargo test --workspace` pass on Windows and Linux.
