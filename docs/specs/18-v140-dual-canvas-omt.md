# Spec 18 — Dual-Canvas Simultaneous Production (`16:9` + `9:16`) & Open Media Transport (OMT) + Reference Hardware Plugins (`v1.4.0`)

**SPEC-18** · Cycle 2 · Issues [#34](https://github.com/Gustitolito/openmix/issues/34)–[#35](https://github.com/Gustitolito/openmix/issues/35) · Apache-2.0

This document defines the clean-room functional specification and acceptance criteria for the [v1.4.0 roadmap](../../ROADMAP.md). It describes intended behavior ready for implementation across two parallel engineering tracks:
- **Track A (#34):** Dual-Canvas Simultaneous Production (`16:9` + `9:16`)
- **Track B (#35):** Open Media Transport (OMT) & Reference Hardware Plugins

Release completion requires recorded verification evidence on the release candidate across all 3 operating systems (`windows-latest`, `ubuntu-latest`, `macos-15`) plus local RTX 3080 headless verification.

---

## 1. Scope, Compatibility & Non-Goals

`v1.4.0` adds simultaneous multi-aspect delivery and open-source LAN media transport while strictly preserving OpenMix's frozen `v1` contracts, real-time determinism, localization parity, clean-room boundary, and live operational safety:

- **Frozen `v1` contracts:**
  - Preserve [preset schema v1](../contracts/preset-v1.schema.json) and [API v1](../contracts/api-v1.md). `PRESET_SCHEMA_VERSION` remains `1` with zero breaking migrations.
  - All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`, JSON and TOML) MUST load with `steps_applied == []`, `normalized_legacy_fields == []`, and round-trip identically through `StudioPreset::from_snapshot(&engine.snapshot()) == preset`, omitting all new default fields (`dual_canvas`).
  - All new top-level or nested preset fields MUST use `#[serde(default, skip_serializing_if = "...")]` with TOML-safe representations (no sparse null arrays or heterogeneous arrays; keyed maps use string keys).
  - Existing 296 frozen v1 API function names (`tests/support/function_names_v1.txt`) MUST remain intact.
  - New `/api/v1/version` `capabilities`: `"dual_canvas"` (Track A), `"omt_transport"` and `"reference_plugins"` (Track B).
- **Deterministic core & zero-allocation real-time paths:**
  - `openmix-core` (`StudioEngine`) remains the single writer of studio state; time advances solely via `tick(dt_us)`.
  - `CompositorPlan::prepare_tick` MUST remain strictly zero-heap-allocation (`tests/zero_alloc_tick.rs`), including when Dual-Canvas (`9:16`) is enabled alongside 8 overlays and MultiView 24.
  - Keep disk I/O, network sockets, mDNS, FFmpeg encode/decode, and plugin polling off real-time audio (`openmix-audio`) and GPU compositor (`openmix-compositor`) threads.
- **C ABI v1 Binary Compatibility:**
  - `OPENMIX_PLUGIN_ABI_VERSION` remains `1`. The binary layout, `size_of`, and `offset_of` of every struct in `docs/plugin-sdk/openmix_plugin_v1.h` (`OpenMixPluginInfo`, `OpenMixVideoFrameC`, `OpenMixAudioFrameC`, `OpenMixSinkConfigC`, `OpenMixPluginVTable`) MUST remain 100% unchanged so existing compiled v1 plugins load identically.
- **Clean-room & Safe Rust:**
  - Follow [CLEAN_ROOM_POLICY.md](../CLEAN_ROOM_POLICY.md). Never vendor, copy, or statically link proprietary SDK headers, libraries, or binaries (DeckLink SDK, NDI SDK, etc.). External reference plugins dynamically load optional user-installed runtimes at runtime via OS dynamic loading (`LoadLibrary`/`dlopen`) and fail gracefully with clear diagnostics when absent.
  - Preserve `#![forbid(unsafe_code)]` across workspace crates (including the new pure-Rust OMT transport module in `openmix-video`), isolating strictly necessary FFI solely in existing `openmix-video/src/plugins/loader.rs` (`#![warn(clippy::undocumented_unsafe_blocks)]`).
- **Localization & Live Safety:**
  - All new Desktop and Web UI strings live in `openmix-i18n` (`en`, `pt-BR`, `es`) with strict key/placeholder parity, bundled OFL Latin glyph coverage, and unchanged strict SHA-256 Web Controller CSP.
  - Preserve `ProtectedOutputs` guards (`CoreConflict`, HTTP 409) when disabling Dual-Canvas or removing an input actively feeding a live vertical output.
- **Explicit Non-Goals:**
  - Do not implement `v1.5.0` Live Captions or Voice-Activity Auto-Switching, or out-of-scope 24/7 unattended playout.

---

## 2. Track A — Dual-Canvas Simultaneous Production (`16:9` + `9:16`) (#34)

### 2.1 Core Data Model, Validation, Undo/Redo & `v1` Persistence (`openmix-core`)

1. **New module `crates/openmix-core/src/dual_canvas.rs`:**
   - **`VerticalSafeAreaPreset`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `None` (default)
     - `Reels` (Instagram Reels safe zone: top 14%, bottom 20%, right 15% action rail)
     - `TikTok` (TikTok UI safe zone: top 12%, bottom 22%, right 16% action rail)
     - `Shorts` (YouTube Shorts safe zone: top 12%, bottom 20%, right 15% action rail)
     - `Broadcast9x16` (90% action safe / 80% title safe)
   - **`VerticalFraming`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`):
     - `fit_mode: AspectFitMode` (default `AspectFitMode::Cover`)
     - `transform: Transform2D3D` (default `Transform2D3D::default()`)
     - `crop: CropRect` (default `CropRect::default()`)
     - Must implement `validate(&self) -> Result<(), CoreError>` (finite floats, valid ranges) and `canonicalize_floats` integration in `preset.rs` (`visit_floats` MUST canonicalize every `f32` inside `DualCanvasConfig::input_framings`!).
   - **`DualCanvasConfig`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `pub enabled: bool` (default `false`)
     - `pub width: u32` (default `1080`, validated `64..=4320`, even — `width % 2 == 0`)
     - `pub height: u32` (default `1920`, validated `64..=7680`, even — `height % 2 == 0`)
     - `pub follow_main_program: bool` (default `true` — when `true`, mirrors Main Program & active transitions/FTB; when `false`, composes `program_input`)
     - `pub program_input: Option<InputId>` (default `None`; validated to exist in rack when `Some`)
     - `pub default_fit_mode: AspectFitMode` (default `AspectFitMode::Cover`)
     - `pub overlay_mask: u8` (default `0` — bitmask of `OverlayChannel` `Channel1..Channel8` opted-in to composite onto the secondary vertical canvas, using `OverlayMask` bit semantics so 16:9 lower-thirds do not inadvertently clip on 9:16 unless explicitly enabled)
     - `pub safe_area: VerticalSafeAreaPreset` (default `None` — guide rendered ONLY in UI preview & Multiview HUD, NEVER baked into clean vertical Program output)
     - `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub input_framings: BTreeMap<String, VerticalFraming>` (TOML-safe keyed by lowercase hyphenated `InputId` UUID string; validated on load/command so keys parse as valid existing `InputId`s; stale keys automatically pruned when an input is removed!).
     - `DualCanvasConfig::is_default(&self) -> bool` returns `true` iff every field equals `DualCanvasConfig::default()`.
     - Helper `DualCanvasConfig::framing_for_input(&self, id: InputId) -> VerticalFraming` returns the per-input override if present, else `VerticalFraming { fit_mode: self.default_fit_mode, ..Default::default() }`.

2. **Additive Output Routing & MultiView Integration:**
   - Extend `OutputRoutingSource` (`crates/openmix-core/src/outputs.rs`) additively with:
     - `VerticalProgram` — routes the clean secondary vertical composition (`dual_canvas.width × dual_canvas.height`, without safe-area guides).
   - Extend `MultiviewCellSource` (`crates/openmix-core/src/multiview.rs`) additively with:
     - `VerticalProgram` — allows displaying the vertical 9:16 canvas inside any MultiView cell (aspect-fitted with optional safe-area guide when HUD safe guides are enabled).
   - Persist `dual_canvas: DualCanvasConfig` additively on `OutputsState` and `OutputsConfigPreset` with `#[serde(default, skip_serializing_if = "DualCanvasConfig::is_default")]`.
   - Update `docs/contracts/preset-v1.schema.json` additively with `DualCanvasConfig`, `VerticalFraming`, `VerticalSafeAreaPreset`, `VerticalProgram` in `OutputRoutingSource` & `MultiviewCellSource`, and `dual_canvas` property on `OutputsConfigPreset`.

3. **Commands, Events, Tally, Guards & Undo/Redo:**
   - Add `CoreCommand` variants:
     - `SetDualCanvasConfig { config: DualCanvasConfig }`
     - `SetDualCanvasEnabled { enabled: bool }`
     - `SetDualCanvasProgram { input: Option<InputId> }`
     - `SetDualCanvasInputFraming { input: InputId, framing: VerticalFraming }`
     - `ClearDualCanvasInputFraming { input: InputId }`
     - `SetDualCanvasSafeArea { safe_area: VerticalSafeAreaPreset }`
   - Emit `StudioEvent::DualCanvasUpdated`.
   - **Input removal & Tally:**
     - Removing an input referenced by `dual_canvas.program_input` clears `program_input` (unless protected by an active live output routing `VerticalProgram`, in which case `ProtectedOutputs` guard rejects with `CoreError::Conflict`!) and removes its entry from `input_framings`.
     - `StudioSnapshot::is_visible_on_any_output` and `tally_program_set` account for `dual_canvas.program_input` when `dual_canvas.enabled && !dual_canvas.follow_main_program`.
   - **Live Safety (`ProtectedOutputs`):**
     - Disabling `dual_canvas` (`enabled: false`) or resizing `dual_canvas` while an active protected output is actively routing `OutputRoutingSource::VerticalProgram` MUST be rejected with `CoreError::Conflict` (`ProtectedOutputs`) — checked in `openmix-core` for core-owned routes (`external`, `fullscreen`) and in `openmix-app` runtime control actor for video-engine routes (`streams[0..3]`, `recording`, `dual_recording`), matching `guard.rs`'s two-layer output protection pattern. Changing framing, safe area, or overlay mask remains live-safe!
     - `StudioSnapshot::input_feeds_route(id, OutputRoutingSource::VerticalProgram)` traces the active vertical root(s) (Main Program roots when `follow_main_program`, or `dual_canvas.program_input` when independent, plus any active opted-in overlay inputs in `overlay_mask`).
   - **Safe Config Undo/Redo (`engine/history.rs`):**
     - Allowlist `SetDualCanvasConfig`, `SetDualCanvasEnabled`, `SetDualCanvasInputFraming`, `ClearDualCanvasInputFraming`, `SetDualCanvasSafeArea` in configuration history (and exclude live on-air `SetDualCanvasProgram` switching, or handle consistently with `SetProgram` exclusion). Include `dual_canvas` in the persisted configuration checkpoint and validate `ProtectedOutputs` before restoring.

---

### 2.2 GPU Compositor — Shared Decoded Textures & Zero-Alloc Vertical Pass (`openmix-compositor`)

1. **Zero Duplicate Decode or GPU Plane Upload:**
   - The secondary vertical canvas MUST share the exact same `InputTexturePool` (`PlaneSlab`, Phase-2 normalized linear premultiplied `Rgba16Float` `TexRef::Norm(handle)`, and Phase-3 composed `TexRef::Canvas(handle)`).
   - No input frame is ever decoded twice or uploaded twice to the GPU.
   - Note on source sampling for vertical framing:
     - When composing an input onto the vertical canvas (`dual_canvas.width × dual_canvas.height`), if the input has no multi-layer stack (`layers` empty), sample its Phase-2 normalized native-aspect texture `TexRef::Norm(handle)` directly so full native source resolution & aspect ratio are preserved for `Cover` / custom `pan_x`/`zoom` framing without horizontal 16:9 pillarbox/crop loss!
     - If the input has active layers (`layers` non-empty) or is a synthetic/Mix input, sample `TexRef::Canvas(handle)` (or `TexRef::BusProgram(mix)`) with the vertical framing transform/crop applied cleanly.

2. **Secondary Vertical Target, Output Ring & Zero-Alloc Plan:**
   - Add `OutputSlot::VerticalProgram` (expanding `OutputSlot::COUNT` from `10` to `11`).
   - Add `TargetRef::VerticalBus` and `TexRef::VerticalBus` (linear `Rgba16Float` at `dual_canvas.width × dual_canvas.height`).
   - Add `SurfaceTarget::VerticalProgram` to `SharedTextureHandle` / `UiTextureShare` so `openmix-ui` samples the vertical canvas zero-copy via `egui_wgpu`.
   - Add `pub vertical_program_view: Option<OutputView>` to `CompositorOutputs`.
   - Add `pub dual_canvas: Option<(u32, u32)>` (or `DualCanvasRuntimeConfig`) to `CompositorConfig`, dynamically reconciled when `snapshot.outputs.dual_canvas` toggles or changes dimensions (without tearing down the primary `16:9` `InputTexturePool` or main `OutputRing`s!).
   - **Composition Semantics in `CompositorPlan::prepare_tick` (0 heap allocations):**
     - When `dual_canvas.enabled` is `false`: emit zero vertical passes (0 GPU overhead).
     - When `dual_canvas.enabled` is `true`:
       - Determine vertical source(s):
         - If `follow_main_program`: mirror Main Mix Program (and if Main Mix is mid-transition between `A` and `B`, execute the same transition opcode & progress using each input's vertical framing, plus apply Main Fade-To-Black!).
         - If `!follow_main_program`: compose `dual_canvas.program_input` (or opaque black if `None`) with its `VerticalFraming`, applying Main FTB only if `follow_main_program` is true.
       - Apply opted-in overlays (`dual_canvas.overlay_mask` bits `0..8`) in ascending channel order (`Channel1..Channel8`) using each overlay input's vertical framing / overlay layout scaled proportionally to the vertical canvas.
       - Resolve linear `TargetRef::VerticalBus` → sRGB `TargetRef::Output(OutputSlot::VerticalProgram)` (clean output — **no** safe-area lines baked in!).
       - If any MultiView cell routes `MultiviewCellSource::VerticalProgram`, draw `TexRef::Output(OutputSlot::VerticalProgram)` aspect-fitted inside that cell.
   - **Zero-Alloc Test:** Expand `crates/openmix-compositor/tests/zero_alloc_tick.rs` to assert **0 heap allocations** per tick with `dual_canvas.enabled = true`, per-input `VerticalFraming`, active transition, 8 overlays (with vertical `overlay_mask`), and `TopPreviewProgram24` MultiView!

---

### 2.3 Video Pipeline, Native Vertical Readback & Simultaneous Egress (`openmix-video`, `openmix-app`)

1. **Native-Resolution Vertical Readback (`openmix-app/src/video.rs` & `readback.rs`):**
   - `Renderer::render` reconciles `snapshot.outputs.dual_canvas` into `CompositorContext` (enabling/disabling/resizing the vertical render target when changed).
   - When any consumer (`StreamingEngine`, `Recording`, `DualRecording`, `ExternalOutput`) polls `CompositorOutputTap::try_recv_output(OutputRoutingSource::VerticalProgram)`:
     - `Renderer::harvest_routes` schedules and harvests GPU-to-CPU readback directly from `outputs.vertical_program_view` at native `dual_canvas.width × dual_canvas.height` (e.g., `1080×1920`).
     - Ensure `RouteReadback` supports zero-stall pipelining (at least double-buffered or non-blocking ring slots) so simultaneous `16:9` (60 fps) + `9:16` (60 fps) streaming/recording achieves full framerate without alternating-frame drops!
2. **Simultaneous Horizontal + Vertical Streaming & Recording (`openmix-video`):**
   - `OutputRouter`, `StreamOutputProfile::video_source`, `RecordingConfig::video_source`, `dual_recording`, and `ExternalOutputConfig::video_source` already dispatch on `OutputRoutingSource`:
     - Verify `route_frames` (`engine.rs`) routes `OutputRoutingSource::VerticalProgram` independently alongside `OutputRoutingSource::Program` in the same CFR tick!
     - Verify `EncodeJob::run` (`recording.rs` / `streaming.rs`) inherits `1080×1920` automatically from the incoming `VerticalProgram` `CompositorOutputFrame` geometry when `VideoEncodeSettings::width`/`height` are `None` (no horizontal scaling distortion!).
     - Verify `dual_recording` can record `16:9` Program AND `9:16` VerticalProgram simultaneously into two separate MKV/fMP4/MOV files with zero decode errors (`ffprobe` confirms `1920×1080` and `1080×1920` respectively!).
     - Verify Stream Channel 1 (`Program`, `16:9`) + Stream Channel 2 (`VerticalProgram`, `9:16`) run simultaneously via separate `EncoderGroupKey`s!
   - **Preflight (`openmix-app/src/preflight/`):**
     - Emit a structured `Warning` check (`DualCanvasDisabledForRoute`) if any enabled Stream Channel, Recording/Dual Recording, or External Output targets `OutputRoutingSource::VerticalProgram` while `dual_canvas.enabled == false`.

---

### 2.4 API v1, Web Controller, Desktop UI, Companion & i18n (Track A)

1. **HTTP/JSON v1, Named Functions & Capabilities (`openmix-api`):**
   - `GET /api/v1/outputs/dual-canvas` → returns `DualCanvasConfig`.
   - `POST /api/v1/outputs/dual-canvas` → applies `CoreCommand::SetDualCanvasConfig` (returns `ok`, `revision`, `events`, or `409 CoreConflict` on `ProtectedOutputs`).
   - `POST /api/v1/outputs/dual-canvas/framing/{input}` → applies `CoreCommand::SetDualCanvasInputFraming`.
   - `DELETE /api/v1/outputs/dual-canvas/framing/{input}` → applies `CoreCommand::ClearDualCanvasInputFraming`.
   - Named functions (additive to `functions/catalog.rs`):
     - `SetDualCanvasEnabled` (`Value`: bool)
     - `ToggleDualCanvas`
     - `SetDualCanvasProgram` (`Input`: selector or empty to clear)
     - `SetDualCanvasSafeArea` (`Value`: `None|Reels|TikTok|Shorts|Broadcast9x16`)
   - Advertise `"dual_canvas"` in `GET /api/v1/version` `capabilities`.
   - Update `docs/contracts/api-v1.md` additively.
2. **Desktop UI (`openmix-ui`):**
   - **Output Settings → new `DualCanvas` tab (`9:16`):**
     - Enable/disable Dual-Canvas toggle, resolution presets (`1080×1920` 9:16, `720×1280` 9:16, `1080×1350` 4:5, `1080×1080` 1:1, custom even W×H), Follow Main Program toggle + independent Program Input picker, default fit mode (`Cover`/`Letterbox`/`Stretch`/`PixelExact`), overlay opt-in checkboxes (`OVL 1..8`), and Safe Area preset selector (`None`, `Reels`, `TikTok`, `Shorts`, `Broadcast 9:16`).
     - Allow selecting `Vertical Program (9:16)` in the `video_source` dropdown of Streaming Channels 1–3, Primary/Dual Recording, External Output, Fullscreen 1–2, and MultiView cell overrides!
   - **Live Vertical Monitor Panel (when Dual-Canvas is enabled):**
     - Compact toggleable 9:16 preview monitor docked beside Preview/Program (zero-copy `SurfaceTarget::VerticalProgram`), drawing crisp non-destructive safe-area guide overlays (Reels/TikTok/Shorts/Broadcast keep-out zones) directly in `egui` over the live vertical texture.
     - Quick per-input Vertical Framing controls (in Input Settings → `Vertical (9:16)` section or vertical monitor popover): Fit Mode, Pan X/Y, Zoom X/Y, Crop, and Reset to Default.
3. **Web Controller & Companion (`openmix-api`, `companion/`):**
   - Web Controller: Dual-Canvas status pill + toggle + safe-area selector in Output panel, zero horizontal overflow across all 12 responsive layouts (`en`/`pt-BR`/`es` × `320/375/768/1366 px`), strict SHA-256 CSP preserved.
   - Companion (`companion/`): add `dual_canvas_toggle`, `dual_canvas_safe_area`, `dual_canvas_program` actions, feedback, variable, and presets; bump package metadata cleanly; `npm test`, `npm run check`, `npm pack --dry-run` 100% green.
4. **i18n (`openmix-i18n`):**
   - All new UI labels/tooltips/errors localized in `en`, `pt-BR`, and `es` passing `i18n_completeness` and Latin glyph coverage tests.

---

## 3. Track B — Open Media Transport (OMT) & Reference Hardware Plugins (#35)

### 3.1 Core Protocol & C ABI v1 Additive Extension (`openmix-core`, `openmix-video`, `docs/plugin-sdk/`)

1. **`StreamProtocol::Omt` (`openmix-core`):**
   - Add `Omt` variant to `StreamProtocol` (`crates/openmix-core/src/input.rs`) additively.
   - Update `docs/contracts/preset-v1.schema.json` `StreamProtocol` enum with `"Omt"`.
   - Keep all legacy presets loading and round-tripping identically.

2. **Plugin C ABI v1 Additive Compatibility (`docs/plugin-sdk/openmix_plugin_v1.h`, `crates/openmix-video/src/plugins/`):**
   - Add `#define PROTOCOL_OMT 4u` to `openmix_plugin_v1.h` and `pub const PROTOCOL_OMT: u32 = 4;` to `crates/openmix-video/src/plugins/abi.rs`.
   - Map `PROTOCOL_OMT => StreamProtocol::Omt` in `crates/openmix-video/src/plugins/loader.rs`.
   - **Binary layout invariant:** `OPENMIX_PLUGIN_ABI_VERSION` stays `1`; `OpenMixPluginVTable` and every struct size/offset remain unchanged (existing `plugins/tests.rs` ABI layout assertions MUST continue passing unchanged).
   - **Alpha preservation fix (`crates/openmix-video/src/plugins/mod.rs`):**
     - In `Source::poll`, set `alpha: AlphaMode::Straight` when `image.format` is `PixelFormat::Rgba8 | PixelFormat::Bgra8`, and `AlphaMode::Opaque` for opaque YUV formats (`Nv12`, `Yuv420p`, `Uyvy`, `Yuy2`, `P010Le`). This enables native alpha-channel graphics/keying over OMT, NDI, and SDI plugins without breaking ABI v1!
   - **Plugin copy overhead reduction (`plugins/mod.rs` & `loader.rs`):**
     - Reuse a pre-allocated staging buffer inside `NativeInput` / `Source` rather than allocating a fresh `Vec<u8>` on every 4K60 frame poll (`~33 MB/frame × 60 fps = 2 GB/s` churn eliminated!).
   - **Priority override for user-installed native OMT plugin:**
     - If a user installs an external native C ABI v1 plugin providing `StreamProtocol::Omt` (such as `openmix_plugin_omt` wrapping official MIT `libomt`/`libvmx`), the registry should allow selecting/preferring an explicit plugin or routing cleanly alongside the built-in pure-Rust OMT transport plugin (for instance, matching external `libomt` plugin when loaded, or cleanly prioritizing external over built-in for `StreamProtocol::Omt` while exposing both in `PluginStatus` metadata!).

---

### 3.2 Clean-Room Native OMT Transport (`crates/openmix-video/src/omt/`)

Implement a clean-room, 100% safe Rust (`#![forbid(unsafe_code)]`) built-in `ExternalMediaPlugin` (`OmtMediaPlugin`, `id = "openmix.omt.builtin"`, `license = "Apache-2.0"`, `protocol = StreamProtocol::Omt`, `capabilities = CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY`) registered by default in `VideoEngine`:

1. **LAN Discovery (`crates/openmix-video/src/omt/discovery.rs`):**
   - Standard **mDNS / DNS-SD (`_omt._tcp.local.`)** over UDP multicast `224.0.0.251:5353` (IPv4) in pure safe Rust:
     - Active OMT senders advertise `<name>._omt._tcp.local.` with `SRV` (host + TCP port), `A` (local IPv4), and `TXT` (`version=1`, `protocol=omt`, `alpha=1`, `sender=<name>`).
     - `discover_sources()` returns currently discovered `_omt._tcp` LAN peers as `DiscoveredNetworkSource { protocol: StreamProtocol::Omt, name, url: "omt://<ip>:<port>/<encoded-name>" }`, plus any active local senders for loopback testing.
     - Graceful degradation in restricted/sandboxed CI environments (if multicast socket bind fails, log a non-fatal debug warning and keep direct `omt://host:port/name` and loopback discovery 100% functional!).
   - URL grammar: `omt://<host>:<port>/<stream-name>` (with optional `?alpha=1&quality=high|medium|low&reconnect_ms=500&timeout_ms=5000`). Reject malformed URLs, control chars, or invalid ports cleanly.

2. **TCP Media & Metadata Wire Protocol (`crates/openmix-video/src/omt/wire.rs`, `sender.rs`, `receiver.rs`):**
   - **Transport:** TCP unicast server per active OMT sender (binds requested port or dynamic port in `6400..=6600`, or `:0` when requested for tests, with `TCP_NODELAY` enabled and bounded per-client send queue so a slow receiver NEVER stalls the sender or compositor!).
   - **Framing:** Lightweight 8-byte framing header (`u32 LE payload_len` + `u32 LE frame_type`) matching the OMT framed-chunk architecture:
     - `FRAME_VIDEO (1)`: fixed binary video header (`codec_fourcc: [u8; 4]` — `BGRA`, `RGBA`, `UYVY`, `NV12`, `OMZ1` fast intra-frame RLE/delta-compressed RGBA/UYVY; `width: u32`, `height: u32`, `fps_num: u32`, `fps_den: u32`, `flags: u32` (`FLAG_ALPHA = 1`, `FLAG_PREMULTIPLIED = 2`, `FLAG_BT709 = 4`), `pts_ns: u64`, `stride: u32`) + pixel payload.
       - Cap incoming frame payload strictly (`<= 64 MiB` for 4K RGBA/BGRA) to prevent OOM DoS from malformed peers.
     - `FRAME_AUDIO (2)`: fixed binary audio header (`sample_rate: u32`, `channels: u16`, `flags: u16` (`FLAG_SILENT = 1`), `frame_samples: u32`, `pts_ns: u64`) + interleaved `f32 LE` samples.
       - **Silence-skip bandwidth optimization:** When an audio chunk is all-zero / below `-120 dBFS`, set `FLAG_SILENT` and transmit 0 sample payload bytes; receiver reconstructs exact silent frame count seamlessly!
     - `FRAME_METADATA (3)`: UTF-8 XML payload (`<= 64 KiB`) supporting OMT XML tags (`<OMTGroup>`, `<OMTTally Program="0|1" Preview="0|1" />`, `<OMTWeb Url="..." />`).
   - **Bidirectional Tally:**
     - Calling `set_tally(program, preview)` on an OMT `VideoSource` sends `<OMTTally Program="1" Preview="0" />` back over the receiver's TCP connection to the sender; the sender aggregates tally across all connected receivers (`program = any(r.program)`, `preview = any(r.preview)`) and exposes live tally status!
   - **Resilient Reconnect:**
     - Receiver worker thread automatically reconnects on TCP EOF/reset/timeout using bounded exponential backoff (`200 ms → 400 ms → 800 ms → ... → 5000 ms`), updating `SourceHealth` (`Connecting` → `Ready` → `Disconnected`/`Connecting` → `Ready`) without ever panicking, leaking threads, or blocking `poll_frame`.
     - Clean shutdown joins all worker threads promptly (`Drop` / `shutdown` / `finalize_and_stop`).

3. **4K, Alpha, Tally & Reconnect Verification Tests (`crates/openmix-video/src/omt/tests.rs`):**
   - End-to-end loopback tests over real localhost TCP sockets verifying:
     1. **Alpha preservation:** RGBA8/BGRA8 frame with known semi-transparent alpha values (`A = 0, 128, 255`) round-trips bit-exact with `FrameInfo::alpha == AlphaMode::Straight`.
     2. **Audio & silence-skip:** Non-silent 48 kHz stereo `f32` audio round-trips bit-exact, and silent frames transmit 0 payload bytes while reconstructing exact sample counts.
     3. **Bidirectional XML Tally:** `set_tally(true, false)` and `set_tally(false, true)` propagate over XML metadata back to the sender and aggregate across multiple receivers.
     4. **Drop & Auto-Reconnect:** Dropping and restarting the TCP sender on the same port triggers automatic receiver recovery and resumes frame delivery without recreating the `VideoSource`.
     5. **4K (`3840×2160`) performance test:** Transfers multiple full `3840×2160` frames over localhost TCP (`UYVY` and `BGRA8` alpha) verifying integrity, bounded memory, and high throughput (no timeout or allocation errors).
     6. **Malformed frame fuzz/bounds safety:** Oversized length headers, truncated streams, invalid dimensions, and malformed XML metadata are rejected cleanly without panic.

---

### 3.3 Clean-Room External Reference Plugins (`plugins/` + `docs/PLUGIN_DEVELOPMENT.md`)

Provide clean-room **Apache-2.0** reference C99/CMake plugin adapters under `plugins/` targeting `docs/plugin-sdk/openmix_plugin_v1.h`, demonstrating how external developers and users integrate third-party/vendor media runtimes **without ever vendoring proprietary SDKs in OpenMix**:

1. **`plugins/omt-libomt/` (`openmix_plugin_omt`):**
   - Reference C99 + CMake C ABI v1 plugin (`PROTOCOL_OMT`, `CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY`) that dynamically loads the official MIT `libomt` shared library (`libomt.dll` / `libomt.so` / `libomt.dylib` via `OPENMIX_LIBOMT_PATH` or standard OS search path) using `LoadLibraryA` / `dlopen`.
   - Maps `omt_discovery_getaddresses`, `omt_receive_create`/`omt_receive`, `omt_send_create`/`omt_send`, BGRA/UYVY alpha frames, 48kHz stereo audio, and XML tally (`<OMTTally .../>`) cleanly to `OpenMixPluginVTable`.
   - Includes a clean mock/stub mode (`OPENMIX_OMT_TEST_STUB`) or clean runtime-missing fallback so CI compiles and verifies the exact C99 plugin on Windows, Linux, and macOS!
2. **`plugins/sdi-decklink/` (`openmix_plugin_decklink`):**
   - Reference C99 + CMake C ABI v1 plugin (`PROTOCOL_SDI`, `CAP_HARDWARE_SDI_SOURCE | CAP_HARDWARE_SDI_SINK | CAP_TALLY`) documenting and scaffolding dynamic runtime probing of Blackmagic Desktop Video (`DeckLinkAPI64.dll` / `libDeckLinkAPI.so` / `DeckLinkAPI.framework`), UYVY/P010LE 10-bit SDI pixel mapping, and clean diagnostics when no DeckLink driver/card is present.
3. **`plugins/ndi-bridge/` (`openmix_plugin_ndi`):**
   - Reference C99 + CMake C ABI v1 plugin (`PROTOCOL_NDI`, `CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY`) that dynamically loads the user-installed NDI Runtime (`Processing.NDI.Lib.x64.dll` / `libndi.so` / `libndi.dylib` via `NDI_RUNTIME_DIR_V6` / `NDI_RUNTIME_DIR_V5` / OS loader) via `LoadLibraryA` / `dlopen` using clean-room minimal C function pointer typedefs (zero vendored NDI SDK headers!), exposing discovery, UYVY/BGRA alpha, 48 kHz audio, and tally, and failing cleanly when the runtime is absent.
4. **Automated C ABI v1 Conformance Suite (`crates/openmix-video/src/plugins/tests.rs`):**
   - Compile `plugins/omt-libomt`, `plugins/sdi-decklink`, and `plugins/ndi-bridge` with the host C compiler (`cc`/`cl`) in `cargo test -p openmix-video plugins::tests` (following the exact existing `example.c` pattern) and verify ABI v1 header acceptance, metadata (`id`, `license = "Apache-2.0"`, `protocol`, `capabilities`), safe init/shutdown, and graceful empty discovery when vendor runtimes are absent!
5. **Documentation (`docs/PLUGIN_DEVELOPMENT.md`):**
   - Update with `PROTOCOL_OMT = 4`, alpha preservation rules for RGBA8/BGRA8, and build/install instructions for all three reference plugins (`omt-libomt`, `sdi-decklink`, `ndi-bridge`).

---

### 3.4 API v1, Preflight, Desktop UI & i18n (Track B)

1. **API v1 (`openmix-api`):**
   - `GET /api/v1/plugins` & `POST /api/v1/plugins/rescan` automatically surface the built-in OMT plugin metadata (`openmix.omt.builtin`), any loaded external reference plugins (`openmix_plugin_omt`, `openmix_plugin_decklink`, `openmix_plugin_ndi`), load diagnostics, and discovered `omt://` / `ndi://` / `sdi://` sources.
   - Add `GET /api/v1/outputs/external` and `POST /api/v1/outputs/external` (or extend external output control) allowing API/headless activation and configuration of `ExternalOutputConfig` (`backend`: `virtual_camera` | `omt` | `sdi` | `ndi` | `custom`, `target_name`, `video_source`, `audio_bus`, `pixel_format`, `active`), so OMT output can be driven and tested end-to-end over HTTP/JSON v1!
   - Advertise `"omt_transport"` and `"reference_plugins"` in `GET /api/v1/version` `capabilities`.
   - Update `docs/contracts/api-v1.md`.
2. **Preflight (`openmix-core`, `openmix-app`):**
   - Add additive preflight check (`CheckCode::MediaPluginUnavailable` / `CheckTarget::Plugin`) warning if any `NetworkStream` input using `Omt | Ndi | Sdi | Custom` or an External Output targeting a plugin protocol has no matching loaded plugin with the required capability.
3. **Desktop UI (`openmix-ui`) & i18n (`openmix-i18n`):**
   - **Add Input → Network:** Add `OMT (Open Media Transport)` to the protocol selector (`protocol_name`), show discovered `_omt._tcp` LAN sources with 1-click populate + "Rescan Network Sources" button, and display helpful URL placeholder (`omt://host:6400/Camera1`).
   - **Output Settings → External / Fullscreen:** Add `OMT Network Output` (`ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt)`) and `Custom Plugin` alongside `Virtual Camera`, `SDI Plugin`, and `NDI Plugin`, with target stream name (e.g. `OpenMix Program`) and pixel format (`BGRA8` for alpha / `UYVY` / `NV12`).
   - **Output Settings → Plugins:** Show protocol badges (`OMT`, `SDI`, `NDI`, `Custom`), capabilities (`Source`, `Sink`, `Tally`), discovered sources count, and quick link/hint to reference plugins.
   - All new strings localized in `en`, `pt-BR`, and `es` passing `i18n_completeness` and Latin glyph coverage tests.

---

## 4. Verification & Acceptance Criteria

Release `v1.4.0` is complete only when ALL of the following pass on the release candidate:

1. **Frozen `v1` Contract & ABI Gates:**
   - `preset_contract_v1`: All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`) load with zero migration steps and round-trip identically in JSON and TOML (omitting default `dual_canvas`); `preset-v1.schema.json` validates `v1.4.0` presets with `dual_canvas` (including `input_framings`, `VerticalProgram`) and `StreamProtocol::Omt`.
   - `contract_v1`: All 296 frozen v1 function names preserved; new `/api/v1/outputs/dual-canvas*`, `/api/v1/outputs/external`, named functions, and capabilities (`"dual_canvas"`, `"omt_transport"`, `"reference_plugins"`) verified with `X-OpenMix-Api-Version: 1`.
   - `openmix-video` `plugins::tests`: ABI v1 struct size/offset assertions unchanged; `example.c` + all 3 reference C99 plugins (`omt-libomt`, `sdi-decklink`, `ndi-bridge`) compile cleanly and pass ABI conformance tests.
2. **Real-Time Compositor & Dual-Canvas Gates:**
   - `openmix-compositor` `tests/zero_alloc_tick.rs`: **0 heap allocations** in `CompositorPlan::prepare_tick` with Dual-Canvas (`1080×1920`) enabled, per-input `VerticalFraming`, active transition, 8 overlays (`overlay_mask`), and `TopPreviewProgram24` MultiView.
   - GPU render test verifying shared normalized input textures (1 upload per input) producing distinct `1920×1080` horizontal and `1080×1920` vertical outputs simultaneously with independent framing and clean output (no baked safe-area lines).
   - `ProtectedOutputs` test verifying `CoreConflict` (HTTP 409) when disabling/resizing Dual-Canvas while an active live stream/recording routes `VerticalProgram`.
3. **OMT Transport Gates:**
   - Pure-Rust `#![forbid(unsafe_code)]` OMT transport tests passing: LAN discovery (`_omt._tcp` / loopback), RGBA8/BGRA8 alpha preservation (`AlphaMode::Straight`), 48 kHz stereo audio + silence-skip, bidirectional XML tally, disconnect/auto-reconnect recovery, malformed-frame bounds rejection, and 4K (`3840×2160`) loopback frame transfer.
4. **i18n, UI Layout & Companion Gates:**
   - `openmix-i18n` `i18n_completeness` + Latin glyph coverage tests 100% green (`en`, `pt-BR`, `es`).
   - `openmix-ui` `locale_tests` (DPI 100%–200%, 125% zoom, pseudo-locale, hit-testing) and Web Controller 12-layout responsive check green with Dual-Canvas monitor/settings and OMT UI.
   - `companion/`: `npm test`, `npm run check`, `npm pack --dry-run` 100% green.
5. **Workspace, 3-OS CI & Live RTX 3080 Headless QA Gates:**
   - `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gate checks (`wasapi-backend`, `cpal-backend`, `desktop`), `cargo test --workspace -j 2`, and 3-OS GitHub Actions CI (`windows-latest`, `ubuntu-latest`, `macos-15`) 100% green.
   - Live RTX 3080 headless QA run verifying simultaneous `1920×1080` (`16:9`) + `1080×1920` (`9:16`) recording (`ffprobe` dimensions + `ffmpeg -v error -xerror -f null -` 0 decode errors) AND live OMT output → OMT input loopback with alpha + tally + reconnect over `/api/v1`!
