# Spec 17 — Expanded Production: 8 Overlays/Stingers, MultiView 24, Bus ISO Audio, Replay Quad/Multi-Drive & Config Undo/Redo (`v1.3.0`)

**SPEC-17** · Cycle 2 · Issues [#29](https://github.com/Gustitolito/openmix/issues/29)–[#31](https://github.com/Gustitolito/openmix/issues/31) · Apache-2.0

This document defines the clean-room functional specification and acceptance criteria for the [v1.3.0 roadmap](../../ROADMAP.md). It describes intended behavior ready for implementation. Release completion requires recorded verification evidence on the release candidate.

## 1. Scope, compatibility and non-goals

`v1.3.0` expands studio production capacity while keeping OpenMix's frozen `v1` contracts, real-time determinism, localization parity, and live operational safety intact:

- **Frozen `v1` contracts:** Preserve [preset schema v1](../contracts/preset-v1.schema.json) and [API v1](../contracts/api-v1.md). `PRESET_SCHEMA_VERSION` remains `1` with zero breaking migrations. All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`, JSON and TOML) MUST load with `steps_applied == []`, `normalized_legacy_fields == []`, and round-trip identically through `StudioPreset::from_snapshot(&engine.snapshot()) == preset`. All new top-level or nested preset fields MUST use `#[serde(default, skip_serializing_if = "...")]` with TOML-safe representations (no heterogeneous arrays or sparse null arrays).
- **Deterministic core and real-time isolation:** `openmix-core` (`StudioEngine`) remains the single writer of studio state; time advances solely via `tick(dt_us)`. Keep disk I/O, FFmpeg encoding/decoding, and probe work off real-time audio (`openmix-audio`) and GPU compositor (`openmix-compositor`) paths. `CompositorPlan::prepare_tick` MUST remain strictly zero-heap-allocation (`tests/zero_alloc_tick.rs`).
- **Localization and live safety:** All new Desktop and Web UI strings live in `openmix-i18n` (`en`, `pt-BR`, `es`) with strict key/placeholder parity, bundled OFL Latin glyph coverage, and unchanged strict SHA-256 Web Controller CSP. Preserve [SPEC-15](15-v110-i18n-ux-safety-recovery-preflight.md) `ProtectedOutputs` guards, `CoreConflict` rejection semantics, sanitized atomic `openmix-recovery` snapshots, and disarmed startup recovery.
- **Clean-room and safe Rust:** Follow the [clean-room policy](../CLEAN_ROOM_POLICY.md) and preserve `#![forbid(unsafe_code)]` across workspace crates.
- **Explicit non-goals:** Do not implement `v1.4.0` Dual-Canvas `16:9 + 9:16` or OMT transport, `v1.5.0` Live Captions or Voice-Activity Auto-Switching, or out-of-scope 24/7 unattended playout.

---

## 2. 8 Overlays & 8 Stingers (`v1`-Compatible Extension) (#29)

### 2.1 Core data model and `v1` persistence

1. **8 Overlay channels:** Expand `OverlayChannel` (`crates/openmix-core/src/ids.rs`) from 4 to 8 variants (`Channel1`..`Channel8`, 1-based indices `1..=8`). Expand `OverlayMask` (`bitflags` over `u8`) with `OVERLAY_5 = 1 << 4` through `OVERLAY_8 = 1 << 7` (`ALL` covers bits `0..8`).
2. **8 Stinger slots:** Expand `StingerSlot` (`crates/openmix-core/src/ids.rs`) from 4 to 8 variants (`Stinger1`..`Stinger8`, 1-based indices `1..=8`). Expand `TransitionKind` with `Stinger5`, `Stinger6`, `Stinger7`, `Stinger8`, updating `TransitionKind::ALL`, `stinger_slot()`, and `from_stinger_slot()`.
3. **Runtime state (`StudioSnapshot` / `StudioEngine`):**
   - `StudioSnapshot::overlays` expands to `[OverlayChannelState; 8]`.
   - `StudioEngine` overlay timers (`overlay_progress`, `overlay_on_air_us`) expand to `[f64; 8]` and `[u64; 8]`.
   - `StudioSnapshot::overlay_mask_for_input()` maps all 8 channels cleanly.
   - `TransitionBankState` supports all 8 stinger configs at runtime via `stinger(StingerSlot)` / `stinger_mut(StingerSlot)` / `all_stingers()`.
4. **Strict `v1` Preset Compatibility (Additive Extension Collections):**
   - **Overlays:** `StudioPreset::overlays` remains `[OverlayPreset; 4]` (channels 1–4, preserving legacy `minItems: 4, maxItems: 4` in `preset-v1.schema.json`). Add an optional top-level TOML-safe additive field:
     ```rust
     #[serde(default, skip_serializing_if = "is_default_extended_overlays")]
     pub extended_overlays: Vec<OverlayPreset>, // 0 or up to 4 entries for Channel5..Channel8
     ```
     When `Channel5..Channel8` are all at their canonical defaults, `extended_overlays` is empty and omitted on serialization, so legacy `v1.0`–`v1.2` presets round-trip byte-for-byte identically. When any of `Channel5..Channel8` is customized, `extended_overlays` persists those channels (validated for unique channels in `Channel5..Channel8`, sorted by channel index).
   - **Stingers:** `TransitionBankState::stingers` remains `[StingerConfig; 4]` (slots 1–4, preserving legacy `minItems: 4, maxItems: 4`). Add an optional TOML-safe additive field inside `TransitionBankState`:
     ```rust
     #[serde(default, skip_serializing_if = "is_default_extended_stingers")]
     pub extended_stingers: Vec<StingerConfig>, // 0 or up to 4 entries for Stinger5..Stinger8
     ```
     Omitted when `Stinger5..Stinger8` are at their canonical defaults; validated for unique slots in `Stinger5..Stinger8` and valid stinger input references when present.
   - Update `docs/contracts/preset-v1.schema.json` additively (`extended_overlays` property, `extended_stingers` on `TransitionBankState`, `Channel5..Channel8` in `OverlayChannel`, `Stinger5..Stinger8` in `StingerSlot` and `TransitionKind`).

### 2.2 Compositor, API, TCP, Shortcuts, Web, Desktop UI & Companion

1. **Compositor (`openmix-compositor`):**
   - `CompositorPlan` composites all 8 overlay channels in ascending z-order (`Channel1` bottom → `Channel8` top) with existing transition easing and pip/crop/key support.
   - `opcode_for(TransitionKind)` maps `Stinger5..Stinger8 => GpuTransitionOpcode::Stinger` and resolves the corresponding `StingerConfig` via `snapshot.transitions.stinger(slot)`.
   - `COLOR_OVERLAY` expands from `[u32; 4]` to `[u32; 8]` with 8 visually distinct broadcast-safe badge colors for Multiview HUD overlay badges (`1..8`).
2. **API v1, Named Functions, Shortcuts, XML & TCP `:8099` (`openmix-api`):**
   - Add named functions `Stinger5`..`Stinger8`, `OverlayInput5`..`OverlayInput8` (`In`, `Out`, `Off`, `Zoom`, `Last`), and `PreviewOverlayInput5`..`PreviewOverlayInput8` to `functions/catalog.rs` and `shortcuts/mod.rs` while keeping every existing `v1` function name intact.
   - Legacy XML (`GET /api`) emits `<overlay number="1..8">` for all 8 channels (preserving existing attributes for 1–4 and appending 5–8 cleanly).
   - TCP `:8099` activators emit `Overlay5..8` (per-input) and `Overlay5Any..8Any` (global) using existing `ACTS OK` framing.
   - Rundown `OverlayControl` cue actions automatically accept `Channel1..Channel8`.
   - Advertise `"extended_overlays"` in `/api/v1/version` `capabilities`.
3. **Desktop UI (`openmix-ui`) & Web Controller (`openmix-api`):**
   - `palette::overlay_color` provides distinct colors for `Channel1..Channel8`.
   - Desktop overlay deck, input strip overlay buttons, transition/stinger settings, and rundown cue editor support all 8 overlays and 8 stingers without clipping or horizontal overflow across SPEC-15 layout matrices (`1920×1080`, `1280×720`, `1024×640`, 100%–200% DPI, 125% zoom, `en`/`pt-BR`/`es`, pseudo-locale). Compact 2×4 or expandable 1–4 / 5–8 bank ergonomics are preferred on narrow viewports so buttons stay within hit-target minimums.
   - Web Controller (`controller.html`) supports all 8 overlay channels (2 rows of 4 or responsive 4/8 grid with distinct `:nth-child(5..8)` accents) and stingers 1–8 across `320/375/768/1366 px` widths with zero horizontal overflow.
4. **Bitfocus Companion (`companion/`):**
   - Update `constants.js`, `actions.js`, `feedbacks.js`, `presets.js`, `variables.js`, and `state.js` so overlay channels `1..8`, stingers `1..8`, and TCP activators `Overlay1..8` / `Overlay1Any..8Any` work end-to-end, keeping `npm test`, `npm run check`, and `npm pack --dry-run` green.

---

## 3. MultiView 24 & Selectable Bus ISO Audio (#30)

### 3.1 MultiView 24 layout, core persistence & live wiring

1. **Core MultiView Model (`openmix-core`):**
   - Define `MultiviewLayout`, `MultiviewCellSource`, and `MultiviewConfig` in `openmix-core` (re-exported by `openmix-compositor` so there is a single source of truth).
   - Supported `MultiviewLayout` variants:
     - Existing: `TopPreviewProgram8` (10 cells), `TopPreviewProgram10` (12 cells), `TopPreviewProgram16` (18 cells), `Grid2x2` (4), `Grid3x3` (9), `Grid4x4` (16), `PreviewProgramSplit` (2), `ProgramOnly` (1).
     - New `v1.3.0`: `Grid6x4` (**24 cells**, 6 columns × 4 rows) and `TopPreviewProgram24` (**26 cells**: top row Preview + Program, bottom 3×8 = 24 source cells).
   - `MultiviewCellSource` supports `Auto`, `Program`, `Preview`, `Input(InputId)`, `MixProgram(MixId)`, `MixPreview(MixId)`, `ReplayChannel(ReplayChannel)`, `ReplayQuad(ReplayChannel)`, and `Blank`.
   - Persist `multiview: MultiviewConfig` additively inside `OutputsConfigPreset` (and `OutputsState` in `StudioSnapshot`) with `#[serde(default, skip_serializing_if = "MultiviewConfig::is_default")]` using TOML-safe keyed cell overrides (`BTreeMap<String, MultiviewCellSource>` keyed by 1-based cell index `"1".."26"`, or `Vec` of `{ cell: u8, source }`). When at default (`TopPreviewProgram8`, no overrides, default flags), it is omitted on serialization so legacy `v1` presets round-trip identically.
   - Add `CoreCommand::SetMultiviewConfig { config: MultiviewConfig }` and `CoreCommand::SetMultiviewLayout { layout: MultiviewLayout }` (plus cell override command), emitting `StudioEvent::MultiviewConfigUpdated`.
2. **Compositor & Real-Time Guarantees (`openmix-compositor` + `openmix-app`):**
   - Expand `MAX_CELLS` to `26` and increase `HUD_CAPACITY` (e.g., `8192`) and `MAX_DRAWS` if needed so all 26 cells with tally borders, sanitized labels, audio meters, 8 overlay badges, and the rundown HUD strip render cleanly with **zero heap allocations** inside `CompositorPlan::prepare_tick` (`tests/zero_alloc_tick.rs` MUST cover `TopPreviewProgram24` and `Grid6x4`!).
   - Wire `openmix-app/src/video.rs` to synchronize `snapshot.outputs.multiview` to `compositor.set_multiview_config(...)` whenever the MultiView config revision changes.
3. **Desktop UI & API (`openmix-ui`, `openmix-api`):**
   - Expose MultiView layout selector (including `Grid 6×4 (24)` and `Top PVW/PGM + 24`), HUD toggles (`labels`, `meters`, `tally`, `safe guides`, `rundown`), and per-cell source override editor in Desktop UI (Output / Multiview settings) and via `/api/v1/outputs/multiview` (`GET`/`POST`) + named function `SetMultiviewLayout`.
   - Advertise `"multiview_24"` in `/api/v1/version` `capabilities`.

### 3.2 Selectable Bus ISO Audio (ISO / MultiCorder)

1. **Data Model & Legacy Compatibility:**
   - Extend `IsoRecorderConfig` (`openmix-core` / `openmix-video` / `OutputsConfigPreset`) additively with:
     - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub audio_buses: Vec<AudioBusId>` — ordered, deduplicated global list of audio mixer buses (`Master`, `BusA`..`BusG`) to record as stereo audio tracks on each ISO file.
     - `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub per_input_audio_buses: BTreeMap<String, Vec<AudioBusId>>` — optional per-input override (keyed by `InputId` UUID string, TOML-safe) allowing specific ISO tracks to capture a distinct bus or multi-bus group (e.g., Cam 1 records `BusA` + `BusB`, Cam 2 records `Master`).
   - **Backward compatibility:** When an input has no per-input override AND `audio_buses` is empty, preserve exact legacy behavior: record `AudioBusId::Master` if `include_master_audio_track` is true (plus pre-fader input audio if `include_input_audio` is true). When `audio_buses` (or a per-input override) is explicitly specified, record each selected bus in order as a dedicated stereo audio track alongside optional pre-fader `include_input_audio`.
   - Validate bus lists (deduplicate, reject duplicates or invalid input UUIDs on API commands, cap at 8 buses per ISO track).
2. **Recording Engine (`openmix-video`) & Preflight (`openmix-app`):**
   - Update `IsoRecorderManager` (`crates/openmix-video/src/recording.rs`) and `VideoEngine::sync_iso` (`crates/openmix-video/src/engine.rs`) to attach a `BusReader` per distinct selected `AudioBusId` (reusing `AudioBridgeFactory::attach_bus_tap(bus)`), writing each selected bus as a distinct stereo audio stream (`-map`) in the MKV/MOV/fMP4 ISO file with proper stream metadata titles (e.g., `"Input Audio"`, `"Master"`, `"Bus A"`..`"Bus G"`).
   - Ensure changing ISO audio bus selection while ISO recording is active is either rejected with `CoreConflict` or cleanly queued/validated without disrupting active writers.
   - Update `crates/openmix-app/src/preflight/mod.rs` to verify audio bus availability/taps for every selected ISO bus (global and per-input), not solely `AudioBusId::Master`.
3. **Desktop UI & API:**
   - Update ISO/MultiCorder settings dialog (`openmix-ui/src/dialogs/output.rs`) to allow selecting global buses (`Master`, `Bus A`–`G`, multi-select checkboxes/pills) and optional per-input bus overrides, localized in `en`/`pt-BR`/`es`.
   - Expose ISO audio bus configuration via `CoreCommand::SetIsoAudioBuses` (or `SetIsoConfig`), `POST /api/v1/outputs/iso/audio-buses`, and advertise `"iso_audio_buses"` in `/api/v1/version` `capabilities`.

---

## 4. Replay Quad View, Multi-Drive `.omxr` Storage & Safe Config Undo/Redo (#31)

### 4.1 Replay Quad View (4-Angle Simultaneous Preview)

1. **Core State & Commands (`openmix-core`):**
   - Add `#[serde(default)] pub quad_view: bool` to `ReplayChannelState` (ephemeral transport/preview flag, default `false` so legacy presets and snapshots remain backward-compatible).
   - Add `CoreCommand::ReplaySetQuadView { channel: ReplayChannel, enabled: bool }`, emitting `StudioEvent::ReplayUpdated`.
   - Extend `POST /api/v1/replay/channel/{channel}/transport` with action `"quad_view"` (`{"action":"quad_view","enabled":true|false}`), plus named function `ReplayToggleQuadView` / `ReplaySetQuadView`.
   - Advertise `"replay_quad_view"` in `/api/v1/version` `capabilities`.
2. **Video Decoding & Compositing (`openmix-video`):**
   - When `quad_view` is enabled on a Replay channel (`A` or `B`), `ReplaySource` samples all 4 camera lanes (`lanes[0..4]`) synchronized to the channel's `playhead_ms` and composites a 2×2 quad RGBA frame (top-left Cam 1, top-right Cam 2, bottom-left Cam 3, bottom-right Cam 4) with a subtle highlight border on the channel's `active_camera` and clean dark placeholder tiles for unconfigured/empty camera lanes.
   - **Performance & RT safety:** Decode/downsample each quadrant to half-resolution (`width/2 × height/2`) off the compositor thread on the Replay worker, reusing pre-allocated frame buffers so 4-angle preview never stalls the GPU compositor, main audio thread, or active `.omxr` disk writers.
3. **Desktop UI (`openmix-ui`) & MultiView:**
   - Add a localized **Quad View** toggle in the Instant Replay controller (`crates/openmix-ui/src/dialogs/replay.rs`) for Channel A / B, and display the time-synced 2×2 Replay Quad View preview (falling back cleanly to live camera thumbnails when replay is idle/not loaded).
   - Clicking any quadrant in the Replay Controller switches `active_camera` to that angle (`1..4`) immediately.

### 4.2 Multi-Drive `.omxr` Storage (Per-Camera Disk Assignment)

1. **Core Config & Persistence (`openmix-core`):**
   - Extend `ReplayConfig` additively with:
     ```rust
     #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
     pub camera_storage_directories: BTreeMap<String, String>, // keys "1".."4" -> directory path
     ```
     (TOML-safe, omitted when empty so all legacy `v1` presets round-trip identically!).
   - Provide helper `ReplayConfig::storage_directory_for_camera(&self, camera_1_based: u8) -> &str` returning the trimmed per-camera override if non-empty, otherwise falling back to `self.storage_directory`.
   - Validate keys (`"1".."4"` only) and path safety (reject traversal/NUL/ADS/recovery-dir paths using the same path sanitization rules as `storage_directory`).
2. **Storage Engine & Preflight (`openmix-video`, `openmix-app`):**
   - Update `DiskLaneStore::open(camera, ...)` in `crates/openmix-video/src/replay/storage.rs` to resolve the target directory via `cfg.storage_directory_for_camera(camera)`, verify `fs2::available_space(dir)` independently per drive/volume against `min_free_disk_mb`, and enforce `.omxr` retention cleanup independently per lane directory.
   - Update `crates/openmix-app/src/preflight/mod.rs` to inspect free disk space and writability for every distinct configured Replay camera directory (reporting camera index and target path in preflight details).
3. **Desktop UI & API:**
   - Update Replay Settings (`openmix-ui/src/dialogs/replay.rs`) to show optional per-camera storage directory overrides (Cam 1–Cam 4) with native folder picker buttons and "Use default" clear action, localized in `en`/`pt-BR`/`es`.
   - `POST /api/v1/replay/config` accepts `camera_storage_directories` additively.

### 4.3 Safe Configuration Undo/Redo

1. **Authoritative History Engine (`openmix-core`):**
   - Maintain a bounded, ephemeral configuration history stack inside `StudioEngine` (`MAX_UNDO_DEPTH = 64`), completely excluded from `StudioPreset` and `openmix-recovery`.
   - Expose read-only ephemeral status on `StudioSnapshot` (`#[serde(default)] pub history: ConfigHistorySummary`, containing `can_undo: bool`, `can_redo: bool`, `undo_depth: usize`, `redo_depth: usize`, `undo_action: Option<String>`, `redo_action: Option<String>`).
   - **Strict Allowlist (Safe Configuration Only):**
     - Only commands explicitly classified as pure configuration edits push a pre-mutation config checkpoint onto the undo stack (and clear the redo stack). Examples:
       - Input rack edits: `AddInput`, `RemoveInput`, `ReorderInput`, `SetInputTitle`, `SetInputCategory`, `SetInputSource`, `SetInputTransform`, `SetInputCrop`, `SetInputChromaKey`, `SetInputColorCorrection`, `SetInputBorder`, `SetInputLayers`, `SetInputTrimMarks`, `SetInputSkipSegments`, `SetInputCuePoints`, `RelinkMedia`.
       - Audio config: `SetInputAudioGain`, `SetInputAudioVolume`, `SetInputAudioBalance`, `SetInputAudioMute`, `SetInputAudioSolo`, `SetInputAudioRouting`, `SetInputAudioDelay`, `SetInputAudioChannelMode`, `SetInputAudioDsp`, `SetBusConfig`, `SetBusDsp`, `SetHeadphonesConfig`.
       - Switcher/Overlay/Transition config (non-on-air): `SetOverlayConfig`, `SetTransitionSlot`, `SetStingerConfig`, `SetProductionSettings`.
       - Titles, Data Sources & Rundown definition edits: `SetTitleField`, `UpsertDataSource`, `DeleteDataSource`, `UpsertDataBinding`, `DeleteDataBinding`, `RundownAddCue`, `RundownUpdateCue`, `RundownRemoveCue`, `RundownReorderCue`, `RundownSetSettings`.
       - Outputs/Replay/MultiView config (non-active-toggle): `SetMultiviewConfig`, `SetMultiviewLayout`, `SetIsoAudioBuses`, `SetReplayConfig`, `SetVirtualCameraConfig` (config only, not active start/stop).
     - **Explicitly Excluded (Irreversible / On-Air / Runtime):**
       - `Cut`, `CutDirect`, `StartTransition`, `TriggerTransitionSlot`, `QuickPlay`, `SetPreview`, `SetProgram`, `SetTBar`, `ToggleFadeToBlack`, `SetFadeToBlack`, `OverlayIn`, `OverlayOut`, `OverlayToggle`, `OverlayOff`, `OverlayAllOff`, `OverlayPreview`.
       - `SetRecording`, `SetStreaming`, `SetExternalOutput`, `SetIsoRecorder`, `SetFullscreen`, `SetVirtualCameraActive`, `SetReplayRecording`, `ReplayTransport*`, `ReplayMark*`, `ReplayDeleteEvent`, `ReplayClearBank`.
       - `RundownGo`, `RundownHold`, `RundownSkip`, `RundownStop`, `RundownSelectNext`, `RundownJumpAndGo`.
       - `Tick`, `Report*`, `InputPlay`, `InputPause`, `InputRestart`, `InputSeek`, `CallRotate`, `CallKick`, `CallCue`, `PtzMove`, `BrowserInteract`.
     - **Session boundaries:** `LoadPreset` and `ResetStudio` clear both undo and redo stacks.
2. **Live-Safe Restoration Semantics:**
   - A checkpoint captures only the **persisted configuration slice** (production settings, inputs config/transforms/audio/trim/titles, audio mixer config, overlay channel configs without live on-air state, transition/stinger configs, data sources/bindings, rundown definition without live execution state, multiview/ISO/replay configs).
   - Executing `CoreCommand::Undo` or `CoreCommand::Redo`:
     - **ProtectedOutputs Guard:** Before restoring a checkpoint, verify that the restoration would NOT remove or break any `InputId` currently feeding a protected live output (streaming, recording, ISO, virtual camera, fullscreen, active program/overlay on air). If it would, reject cleanly with `CoreError::Conflict` (`ProtectedOutputs`) without mutating state or popping the stack!
     - **Preserve Live Ephemeral State:** Keep active recording/streaming/external/ISO/fullscreen/virtual camera states, live switcher Program/Preview/active transitions/FTB/on-air overlays, live playback clocks/positions, active replay recording/events, and live call connection statuses intact.
     - **Audio & Dirty Tracking:** Emit `AudioControlDelta::FullSync` and `StudioEvent::ConfigHistoryApplied` so the audio engine, compositor, and UI immediately synchronize. Track the clean saved checkpoint identity so undoing all edits back to the last saved preset restores `preset_dirty = false`.
3. **Desktop UI & API:**
   - Add `CoreCommand::Undo` and `CoreCommand::Redo`.
   - Add `POST /api/v1/history/undo` and `POST /api/v1/history/redo`, plus named functions `UndoConfig` and `RedoConfig`, and advertise `"config_history"` in `/api/v1/version` `capabilities`.
   - Add localized **Undo** (`Ctrl+Z`) and **Redo** (`Ctrl+Y` / `Ctrl+Shift+Z`) buttons in the Desktop top bar with tooltip showing the next undo/redo action, disabled cleanly when empty, and ignoring keyboard auto-repeat when a text input has focus.

---

## 5. Verification & Acceptance Criteria

Release `v1.3.0` is complete only when all of the following pass on the release candidate:

1. **Frozen `v1` Contract Tests:**
   - `preset_contract_v1`: All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`) load with zero migration steps and round-trip identically in JSON and TOML; `preset-v1.schema.json` matches serialized top-level keys and validates `v1.3.0` extended presets (8 overlays, 8 stingers, multiview 24, ISO audio buses, multi-drive replay).
   - `contract_v1`: All frozen `v1` function names preserved; new endpoints/functions/capabilities verified under `/api/v1` with `X-OpenMix-Api-Version: 1`.
2. **Real-Time & Determinism Tests:**
   - `openmix-compositor` `tests/zero_alloc_tick.rs`: 0 heap allocations in `CompositorPlan::prepare_tick` with 8 active overlays, stingers 5–8, and `TopPreviewProgram24` / `Grid6x4` MultiView layouts.
   - Audio ISO multi-bus recording test: verified multi-track MKV/MOV output via `ffprobe` showing exact expected audio stream count and zero decode errors (`ffmpeg -v error -xerror -f null -`).
   - Replay Quad View & Multi-Drive test: verified 4-camera `.omxr` writes to 2+ distinct directories, per-drive preflight checks, and 2×2 quad frame generation.
   - Safe Config Undo/Redo tests: verify allowlisted config commands undo/redo accurately, excluded live/on-air commands never enter history, live outputs/clocks survive undo/redo, and `ProtectedOutputs` blocks unsafe input-removal undo with `CoreConflict`.
3. **i18n, UI Layout & Companion Gates:**
   - `openmix-i18n` `i18n_completeness` + Latin glyph coverage tests 100% green across `en`, `pt-BR`, `es`.
   - `openmix-ui` `locale_tests` (DPI 100%–200%, 125% zoom, pseudo-locale, hit-testing) and Web Controller 12-layout responsive check green with 8 overlays/stingers and Undo/Redo toolbar.
   - `companion/`: `npm test`, `npm run check`, `npm pack --dry-run` 100% green with 8 overlays/stingers.
4. **Workspace & 3-OS CI Gates:**
   - `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gate checks (`wasapi-backend`, `cpal-backend`, `desktop`), `cargo test --workspace -j 2`, and 3-OS GitHub Actions CI (`windows-latest`, `ubuntu-latest`, `macos-15`) 100% green.
   - Headless RTX 3080 QA run validating MultiView 24, 8 overlays/stingers, multi-bus ISO recording, multi-drive Replay + Quad View, and Undo/Redo via live HTTP/JSON v1 API.
