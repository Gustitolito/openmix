# Spec 19 — Live Captions (Open & Closed `CEA-608/708`) & Voice-Activity Auto-Switching (`v1.5.0`)

**SPEC-19** · Cycle 2 · Milestone [#12](https://github.com/Gustitolito/openmix/milestone/12) · Issues [#38](https://github.com/Gustitolito/openmix/issues/38)–[#39](https://github.com/Gustitolito/openmix/issues/39) · Apache-2.0

This document defines the clean-room functional specification and acceptance criteria for the [v1.5.0 roadmap](../../ROADMAP.md) (*Accessibility & Local Smart Automation*). It describes intended behavior ready for parallel implementation across two cleanly separated engineering tracks:

- **Track A ([#38](https://github.com/Gustitolito/openmix/issues/38)):** Live Captions (Open Captions GPU Overlay + Embedded `CEA-608/708` Closed Captions + Local Audio VAD/STT & Live-Text)
- **Track B ([#39](https://github.com/Gustitolito/openmix/issues/39)):** Voice-Activity Auto-Switching (Audio-Meter-Driven Camera Director with Hysteresis, Multi-Speaker Wide-Shot Fallback & Instant Manual Override)

Release completion requires recorded verification evidence on the release candidate across all 3 operating systems (`windows-latest`, `ubuntu-latest`, `macos-15`) plus live local RTX 3080 headless verification.

---

## 1. Scope, Compatibility & Non-Goals

`v1.5.0` adds broadcast accessibility and local assisted switching while strictly preserving OpenMix's frozen `v1` contracts, zero-allocation real-time hot paths, localization parity, clean-room boundary, `#![forbid(unsafe_code)]`, and live operational safety:

- **Frozen `v1` contracts:**
  - Preserve [preset schema v1](../contracts/preset-v1.schema.json) and [API v1](../contracts/api-v1.md). `PRESET_SCHEMA_VERSION` remains `1` with zero breaking migrations.
  - All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`, JSON and TOML) MUST load with `steps_applied == []`, `normalized_legacy_fields == []`, and round-trip identically through `StudioPreset::from_snapshot(&engine.snapshot()) == preset`, omitting all new default fields (`captions`, `auto_switch`).
  - All new preset fields MUST use `#[serde(default, skip_serializing_if = "...")]` with TOML-safe representations (no sparse null arrays, no heterogeneous arrays, string keys for any maps).
  - All existing frozen v1 API function names (`tests/support/function_names_v1.txt`) MUST remain intact.
  - New `/api/v1/version` `capabilities`:
    - Track A: `"live_captions"`, `"closed_captions_cea608"`
    - Track B: `"voice_auto_switch"`
- **Deterministic core & zero-allocation real-time paths:**
  - `openmix-core` (`StudioEngine`) remains the single writer of studio state; time advances solely via deterministic ticks (`tick(dt)` / `step_auto_switch(..., dt_us)`).
  - `CompositorPlan::prepare_tick` MUST remain strictly zero-heap-allocation (`crates/openmix-compositor/tests/zero_alloc_tick.rs`), including when Open Captions are enabled on both `16:9` Program and `9:16` Dual-Canvas alongside 8 overlays and MultiView 24.
  - Real-time audio threads (`openmix-audio`) MUST perform zero heap allocations, zero blocking I/O, and zero network/process calls. Audio tapping for STT and meter reads for auto-switching use lock-free ring buffers / atomic meter snapshots exclusively.
  - All SVG/text rasterization, STT HTTP/CLI calls, sidecar `.vtt`/`.srt` file writes, and MPEG-TS/Annex-B CEA-608/708 SEI packet injection MUST run off the compositor and real-time audio threads.
- **Clean-Room, Licensing & Security:**
  - Follow [CLEAN_ROOM_POLICY.md](../CLEAN_ROOM_POLICY.md). All new Rust code is 100% clean-room Apache-2.0 and preserves `#![forbid(unsafe_code)]`.
  - Bundled FFmpeg remains 100% LGPL (no GPL / nonfree flags). Do NOT embed proprietary cloud SDKs or heavy C++/libclang ML build dependencies in the workspace.
  - **Local-first privacy & command safety:**
    - `LocalHttpStt` restricts target URLs to loopback (`127.0.0.1`, `::1`, `localhost`) by default; non-loopback endpoints are rejected unless `allow_remote_stt == true` is explicitly set. Credentials in STT URLs are redacted in API responses, diagnostics, and logs.
    - `LocalCommandStt` spawns the validated executable directly via `std::process::Command::new(path)` with explicit argv (NEVER via `cmd /C` or `sh -c`), enforcing strict timeouts and temp-file cleanup.
  - **Crash Recovery Safety (`openmix-recovery`):**
    - On crash-recovery sanitization (`crates/openmix-recovery/src/sanitize.rs`), BOTH `preset.captions.enabled` and `preset.auto_switch.enabled` MUST be forced to `false` (disarmed), remote/sensitive `stt_endpoint_url` / `stt_command_path` / `stt_model_path` MUST be scrubbed/cleared, and speaker labels MUST be scrubbed via `scrub()`. A recovered studio MUST never auto-switch cameras or auto-contact external STT endpoints without explicit operator action.
- **Localization & Live UI Safety:**
  - All new Desktop and Web UI strings live in `openmix-i18n` (`en`, `pt-BR`, `es`) with strict key/placeholder parity, bundled OFL Latin glyph coverage, and unchanged strict SHA-256 Web Controller CSP.
  - All Web Controller changes pass the 12-layout responsive check (`en`/`pt-BR`/`es` × `320/375/768/1366 px`) with zero horizontal overflow.
- **Explicit Non-Goals:**
  - Do not bundle gigabyte neural model weights inside OpenMix installers; users may connect any local `whisper.cpp` (`whisper-server` / `whisper-cli`), OpenAI-compatible local STT server, or live-text captioner.
  - Do not implement 24/7 unattended playout or cloud-only proprietary caption services.

---

## 2. Track A — Live Captions (Open & Closed `CEA-608/708`) (#38)

### 2.1 Core Data Model, Validation, Auto-Clear, Undo/Redo & `v1` Persistence (`openmix-core`)

1. **New module `crates/openmix-core/src/captions.rs`:**
   - **`CaptionSourceMode`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `LiveText` (default — real-time operator/API/WebSocket/Companion text push; zero external dependencies)
     - `LocalHttpStt` (local `whisper.cpp` `whisper-server` `/inference` or OpenAI-compatible `/v1/audio/transcriptions` HTTP multipart WAV endpoint)
     - `LocalCommandStt` (local validated STT CLI binary such as `whisper-cli`)
   - **`CaptionAudioSource`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `Master` (default)
     - `Bus(AudioBusId)`
     - `Input(InputId)`
   - **`CaptionPosition`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `Bottom` (default)
     - `Top`
     - `CustomY`
   - **`CaptionAlignment`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `Center` (default)
     - `Left`
     - `Right`
   - **`ClosedCaptionMode`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `RollUp2` (default — broadcast live 2-row roll-up)
     - `RollUp3` (3-row roll-up)
     - `RollUp4` (4-row roll-up)
     - `PopOn` (pop-on complete cue block)
   - **`CaptionSidecarFormat`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `None` (default)
     - `WebVtt` (writes synchronized `.vtt` alongside active recording)
     - `SubRip` (writes synchronized `.srt` alongside active recording)
   - **`OpenCaptionStyle`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `pub position: CaptionPosition` (`Bottom`)
     - `pub custom_y_pct: f32` (`0.86`, validated finite `0.05..=0.95`)
     - `pub alignment: CaptionAlignment` (`Center`)
     - `pub font_size_px: u16` (`42`, validated `16..=120`)
     - `pub max_lines: u8` (`2`, validated `1..=4`)
     - `pub max_chars_per_line: u8` (`42`, validated `16..=80`)
     - `pub text_color: String` (`"#FFFFFF"`, validated `#RRGGBB` or `#RRGGBBAA`)
     - `pub background_color: String` (`"#000000"`, validated `#RRGGBB`)
     - `pub background_opacity: f32` (`0.78`, validated finite `0.0..=1.0`)
     - `pub safe_margin_pct: f32` (`0.06`, validated finite `0.0..=0.25`)
   - **`CaptionConfig`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `pub enabled: bool` (`false`)
     - `pub open_captions_enabled: bool` (`true`)
     - `pub open_captions_vertical: bool` (`true` — also composite onto `DualCanvas` `9:16` when active)
     - `pub closed_captions_enabled: bool` (`false` — embed ATSC A/53 `GA94` `CEA-608/708` SEI in H.264/HEVC streams & recordings)
     - `pub source_mode: CaptionSourceMode` (`LiveText`)
     - `pub audio_source: CaptionAudioSource` (`Master`; if `Input(id)`, validated to exist in rack)
     - `pub language: String` (`"en"`, validated non-empty, `<= 16` chars, ASCII alphanumeric + `-`)
     - `pub stt_endpoint_url: String` (`""`, validated `<= 512` chars; when non-empty must be `http://` or `https://` with no control chars; must be loopback unless `allow_remote_stt == true`)
     - `pub allow_remote_stt: bool` (`false`)
     - `pub stt_command_path: String` (`""`, validated `<= 512` chars, no NUL/control chars)
     - `pub stt_model_path: String` (`""`, validated `<= 512` chars, no NUL/control chars)
     - `pub vad_threshold_db: f32` (`-38.0`, validated finite `-70.0..=-6.0`)
     - `pub chunk_duration_ms: u32` (`2500`, validated `500..=10_000`)
     - `pub silence_flush_ms: u32` (`600`, validated `150..=3_000`)
     - `pub clear_after_ms: u32` (`6000`, validated `0..=60_000`; `0` = manual clear only)
     - `pub style: OpenCaptionStyle`
     - `pub cea608_channel: u8` (`1`, validated `1..=4` for CC1..CC4)
     - `pub cea608_mode: ClosedCaptionMode` (`RollUp2`)
     - `pub sidecar_export: CaptionSidecarFormat` (`None`)
     - Helper `CaptionConfig::is_default(&self) -> bool` returns `true` iff every field equals `CaptionConfig::default()`.
     - Helper `CaptionConfig::redacted(&self) -> Self` redacts any userinfo/query secrets in `stt_endpoint_url` for API/diagnostic display.
   - **Ephemeral Runtime Types (`CaptionSttStatus`, `CaptionCue`, `CaptionRuntimeState`, `CaptionState`):**
     - `CaptionSttStatus`: `Idle` (default) | `Listening` | `Transcribing` | `Error(String)` (error truncated to `<= 240` chars, redacted).
     - `CaptionCue`: `id: u64`, `clock_us: u64`, `speaker: Option<String>`, `text: String`, `is_final: bool`.
     - `CaptionRuntimeState` (ephemeral; NOT persisted in `StudioPreset`, reset on `LoadPreset` / `ResetStudio`):
       - `revision: u64` (increments monotonically on any change to visible `active_lines` or `interim_text`)
       - `active_lines: Vec<String>` (word-wrapped display lines, bounded `<= style.max_lines`)
       - `interim_text: String` (bounded `<= 512` bytes)
       - `recent_cues: Vec<CaptionCue>` (rolling history, capped at `32` entries)
       - `last_activity_clock_us: u64`
       - `stt_status: CaptionSttStatus`
       - `cea608_packets_emitted: u64`
     - `CaptionState` on `StudioSnapshot` (`#[serde(default)]`): `{ pub config: CaptionConfig, pub runtime: CaptionRuntimeState }`.
   - **Deterministic Word-Wrapping & Auto-Clear:**
     - `wrap_caption_lines(text: &str, max_chars: usize, max_lines: usize) -> Vec<String>`: normalizes ASCII control chars/newlines to spaces, trims runs of whitespace, word-wraps respecting UTF-8 char counts (never splitting mid-codepoint!), hard-breaks overlong tokens cleanly, and keeps the **latest** `max_lines` lines (broadcast roll-up order).
     - On `PushCaptionText { text, is_final, speaker }`:
       - Sanitizes text (strips control chars, caps to `512` bytes). If empty after trimming, no-ops cleanly.
       - Prefixes optional `speaker` (`"Speaker: text"`) when provided and non-empty (capped to `64` bytes).
       - Updates `active_lines` (combining recent finalized text + current interim/final utterance wrapped to `style.max_lines` × `style.max_chars_per_line`), bumps `runtime.revision`, sets `last_activity_clock_us = self.state.clock_us`.
       - When `is_final == true`, clears `interim_text` and appends a `CaptionCue` (monotonic `cue_id`, retaining latest `32`), emitting `StudioEventKind::CaptionCuePublished { cue_id, is_final: true }`. When `is_final == false`, updates `interim_text` and emits `CaptionCuePublished { cue_id, is_final: false }`.
     - On `StudioEngine::tick(dt)`:
       - If `captions.config.clear_after_ms > 0` and (`!active_lines.is_empty()` || `!interim_text.is_empty()`) and `clock_us.saturating_sub(last_activity_clock_us) >= u64::from(clear_after_ms) * 1_000`: clears `active_lines` and `interim_text`, increments `runtime.revision`, emits `StudioEventKind::CaptionsUpdated`.
   - **Core Commands, Events, Input Removal, Float Canonicalization & Undo/Redo:**
     - `CoreCommand` additive variants:
       - `SetCaptionConfig { config: CaptionConfig }` (undoable in `engine/history.rs`)
       - `SetCaptionsEnabled { enabled: bool }` (undoable in `engine/history.rs`)
       - `PushCaptionText { text: String, is_final: bool, speaker: Option<String> }` (ephemeral — NOT in config undo history)
       - `ClearCaptions` (ephemeral — NOT in config undo history)
       - `ReportCaptionRuntimeStatus { stt_status: CaptionSttStatus, cea608_packets_emitted: Option<u64> }` (ephemeral telemetry — NOT in config undo history; does NOT mark `preset_dirty`)
     - **Undo/Redo Restoration (`crates/openmix-core/src/engine/history.rs`):** MUST update `restore()` to patch `self.state.captions.config` from the checkpoint AND update `apply_config_history()` to emit `StudioEventKind::CaptionsUpdated` when `captions.config` changed.
     - `StudioEventKind` additive variants:
       - `CaptionsUpdated`
       - `CaptionCuePublished { cue_id: u64, is_final: bool }`
     - Removing an input (`crates/openmix-core/src/engine/rack.rs`) referenced by `captions.config.audio_source == CaptionAudioSource::Input(id)` automatically resets `audio_source` to `CaptionAudioSource::Master`.
     - `StudioPreset`: add `#[serde(default, skip_serializing_if = "CaptionConfig::is_default")] pub captions: CaptionConfig;` (placed before `auto_switch` for deterministic Track A/B merge ordering) and canonicalize all `f32` fields (`vad_threshold_db`, `custom_y_pct`, `background_opacity`, `safe_margin_pct`) in `visit_floats`.
     - Update `docs/contracts/preset-v1.schema.json` additively with `CaptionConfig`, `OpenCaptionStyle`, and all caption enums (with `CaptionAudioSource` using the same `oneOf` externally-tagged enum shape as `OutputRoutingSource`), AND update `crates/openmix-core/tests/preset_contract_v1.rs` schema-property coverage test to mutate `captions` to a non-default value before asserting key parity.
     - Keep new core code in dedicated modules `crates/openmix-core/src/captions.rs` and `crates/openmix-core/src/engine/captions.rs` to minimize merge overlap with Track B.

---

### 2.2 Open Captions Rasterizer & Zero-Alloc GPU Overlay (`openmix-video`, `openmix-compositor`, `openmix-app`)

1. **Off-Thread High-Contrast Caption Rasterizer (`crates/openmix-video/src/captions/raster.rs`):**
   - Pure safe Rust (`#![forbid(unsafe_code)]`) using existing `resvg`/`usvg`/`tiny_skia` and resident cached font database (matching `title.rs`'s cached `OnceLock<Arc<usvg::fontdb::Database>>` so zero font disk I/O occurs per cue!).
   - Input: `(&CaptionConfig, &CaptionRuntimeState, canvas_width: u32, canvas_height: u32)`.
   - Cache key: `(runtime.revision, style_hash, canvas_width, canvas_height, open_captions_enabled && enabled)`. Re-rasterizes ONLY when the cache key changes!
   - Renders clean premultiplied linear color output (note: `tiny_skia` rasterizes premultiplied **sRGB** `RGBA8`, while compositor `TargetRef::BusProgram` and `TargetRef::VerticalOverlay` are `LINEAR_FORMAT` `Rgba16Float`! Therefore the off-thread rasterizer MUST unpremultiply sRGB `RGBA8`, convert `sRGB -> linear` per channel, and re-premultiply in linear space — or upload as linear premultiplied pixels — so GPU compositing blits with `matrix.w = 0.0` with **zero shader changes**, zero bright text halos, and exact backdrop opacity!):
     - XML-escaped UTF-8 text (full accented Latin support: `áàâãéêíóôõúçñü¡¿` etc.).
     - Rounded semi-transparent pill/bar backdrop (`background_color` + `background_opacity`), subtle text drop-shadow for broadcast readability, configurable `position` (`Bottom` / `Top` / `CustomY`), `alignment` (`Left` / `Center` / `Right`), `font_size_px` scaled proportionally to canvas height (reference 1080p) and clamped cleanly inside safe margins (`safe_margin_pct`).
     - For `9:16` Vertical (`DualCanvas`), automatically adapts wrap width and vertical safe margins (respecting `dual_canvas.safe_area` keep-out zones when set, e.g., Reels/TikTok/Shorts bottom action area!) so vertical captions never collide with platform UI.
     - When disabled or `active_lines` is empty, marks caption surface non-resident (0 GPU work).

2. **Zero-Allocation GPU Compositor Layer (`openmix-compositor`):**
   - Add `TexRef::OpenCaptions` and `TexRef::VerticalOpenCaptions` to `crates/openmix-compositor/src/plan.rs`.
   - Add `open_captions: Option<GpuTexture>` and `vertical_open_captions: Option<GpuTexture>` to `ResourcePool` (`crates/openmix-compositor/src/gpu/mod.rs`) with `CompositorContext::set_open_captions(primary: Option<&CompositorFrameView>, vertical: Option<&CompositorFrameView>)` (uploads ONLY when dirty, clears residency cleanly when `None`).
   - Add lightweight `CompositorPlan::set_open_captions_residency(&mut self, primary: bool, vertical: bool)` mirroring `set_residency` (`plan.rs`) — do NOT place dynamic residency flags inside `PlanConfig` (avoids cloning `MultiviewConfig` on caption toggles!).
   - **Composition order in `CompositorPlan::prepare_tick` (strictly 0 heap allocations):**
     - On `TargetRef::BusProgram(MixId::Main)` (using load-preserving overlay pass, `matrix.w = 0.0`): if `snapshot.captions.config.enabled && snapshot.captions.config.open_captions_enabled && self.open_captions_resident`, emit 1 fullscreen premultiplied alpha-over blit of `TexRef::OpenCaptions` **after** `Overlay 1..8` and **before** Fade-To-Black (so FTB fades captions out smoothly!).
     - On `TargetRef::VerticalOverlay` (NOT `TargetRef::VerticalBus`, because `VerticalBus` clears with `load: false` while `VerticalOverlay` preserves with `load: true`!) when `dual_canvas.enabled && snapshot.captions.config.enabled && snapshot.captions.config.open_captions_enabled && snapshot.captions.config.open_captions_vertical && self.vertical_open_captions_resident`: emit 1 fullscreen premultiplied alpha-over blit of `TexRef::VerticalOpenCaptions` (`matrix.w = 0.0`) before FTB / resolve.
     - Never consumes any of the 8 Overlay channels (`Channel1..Channel8`).
   - **Zero-Alloc Gate:** Expand `crates/openmix-compositor/tests/zero_alloc_tick.rs` to assert **0 heap allocations** in `CompositorPlan::prepare_tick` with Open Captions resident on BOTH `16:9` Program and `9:16` Dual-Canvas alongside active transition, 8 overlays, and MultiView 24 (updating the `TargetRef::VerticalOverlay` pass-count assertion cleanly from `8` to `9` when vertical Open Captions are resident!).

---

### 2.3 Closed Captions (`CEA-608/708` ATSC A/53 `GA94` SEI) & Sidecar Export (`openmix-video`)

1. **Standards-Compliant Pure-Rust CEA-608/708 Encoder (`crates/openmix-video/src/captions/cea.rs`, `#![forbid(unsafe_code)]`):**
   - **CEA-608 Byte-Pair Generator (`Cea608Encoder`):**
     - Generates odd-parity 7-bit + parity bytes per ANSI/CTA-608-E (`parity_byte(b)` guarantees odd bit count).
     - Supports channels `CC1..CC4` (Field 1 primary `CC1` `0x14`/`0x15` and `CC2` `0x1C`/`0x1D`; Field 2 `CC3`/`CC4` via `cc_type = 0b01`).
     - Supports `RollUp2` (`0x14 0x25`), `RollUp3` (`0x14 0x26`), `RollUp4` (`0x14 0x27`), Carriage Return (`0x14 0x2D`), Erase Displayed Memory (`0x14 0x2C`), Preamble Address Codes (bottom row 15), and `PopOn` (`RCL 0x14 0x20` → `ENM 0x14 0x2E` → text → `EOC 0x14 0x2F`).
     - Per CTA-608-E, transmits control code pairs twice for noise resilience when needed (or cleanly deduplicated per standard) and maps basic ASCII (`0x20..=0x7E`) + CEA-608 special North American characters (`á é í ó ú ç ñ ¡ ¿` etc.) with clean ASCII transliteration fallback for unmapped Unicode glyphs.
   - **CEA-708 DTVCC Wrapper & ATSC A/53 `GA94` SEI Builder (`build_atsc_a53_sei_nalu`):**
     - Packs `cc_data` triplets per video frame rate (2 triplets/frame at 29.97/30 fps, 1 active triplet/frame at 59.94/60 fps, padded cleanly with valid empty triplets `0x80 0x80` when queue is idle so broadcast decoders maintain continuous caption sync!).
     - Encodes BOTH Field 1 CEA-608 triplet (`cc_type = 0b00`) AND CEA-708 DTVCC Service 1 packet (`cc_type = 0b11` packet start / `0b10` packet data) carrying Service 1 text inside the same ATSC A/53 `GA94` (`itu_t_t35_country_code = 0xB5`, `provider_code = 0x0031`, `user_identifier = b"GA94"`, `user_data_type_code = 0x03`) payload.
     - Builds valid Annex-B NAL units with proper **EPB (`0x00 0x00 0x03`) emulation prevention escaping** and RBSP stop bit (`0x80`) for:
       - **H.264 / AVC:** start code `00 00 00 01`, NAL header `0x06` (SEI), payload type `4` (`user_data_registered_itu_t_t35`).
       - **HEVC / H.265:** start code `00 00 00 01`, NAL header `0x4E 0x01` (`PREFIX_SEI_NUT = 39`, `nuh_layer_id = 0`, `nuh_temporal_id_plus1 = 1`), payload type `4`.

2. **MPEG-TS / Annex-B Bitstream Injection (`crates/openmix-video/src/captions/ts_inject.rs`):**
   - Pure safe Rust (`#![forbid(unsafe_code)]`) streaming `Read` wrapper operating on the `188`-byte MPEG-TS stream emitted by `EncoderWorker` (`-bf 0`, so decode order == presentation order!).
   - Parses PAT/PMT to identify the H.264 (`stream_type = 0x1B`) or HEVC (`stream_type = 0x24`) video PID directly (do NOT rely on `TsFramer`, which does not parse PMT `stream_type`!), reassembles each video PES access unit, locates the insertion point right after AUD / SPS / PPS / VPS NALUs and immediately before the first VCL slice NAL unit, inserts the frame's `GA94` SEI NAL unit, updates PES framing (using unbounded `PES_packet_length = 0` per ISO/IEC 13818-1 for video PES), flushes the final buffered access unit cleanly on EOF, and re-packetizes into valid `188`-byte TS packets maintaining monotonic per-PID 4-bit continuity counters (`0..=15`) and preserving PCR / RAI adaptation fields verbatim!
   - **Zero-Overhead Pass-Through when Disabled:** When `closed_captions_enabled == false` (or codec is AV1/ProRes), passes TS packets through untouched with zero latency overhead.
   - **Streaming (`RTMP` & `SRT`):** Placed as a `Read` wrapper **upstream** of `TsFramer` inside `PacketPublisher::read` (`crates/openmix-video/src/streaming.rs`). Both RTMP (`-f flv -c copy`, H.264) and SRT (`-f mpegts -c copy`, H.264/HEVC) fan-outs automatically carry standards-compliant `CEA-608/708` captions!
   - **Recording (`MKV` / `fMP4` / `MOV`):** When `captions.config.enabled && captions.config.closed_captions_enabled` is active on a recording using H.264 or HEVC, stage 1 encodes **video only** to MPEG-TS stdout → `TsCaptionInjector` → stage 2 lightweight FFmpeg remuxer (`-c:v copy`) which directly receives the PCM audio tracks (encoding audio once into the requested `AudioEncoderCodec` — supporting **all** audio codecs: `Aac`, `Opus`, `PcmS16Le`, `PcmS24Le` without MPEG-TS audio restrictions!), re-applies `-metadata:s:a:N title=...` & `handler_name=...`, `-tag:v hvc1` (for `hevc_videotoolbox` on MP4/MOV), `-cluster_time_limit 350` (MKV), and `-movflags +empty_moov+default_base_moof+frag_keyframe` (fMP4/MOV)! Recorded files contain verifiable embedded `CEA-608/708` SEI (`ffprobe` confirms `closed_captions=1` and `Closed Captions (EIA-608 / CEA-708)` frame side data, and `ffmpeg -f lavfi -i movie=<file>[out0+subcc]` decodes the exact caption text!).

3. **Live Sidecar Caption File Writer (`crates/openmix-video/src/captions/sidecar.rs`):**
   - When `sidecar_export` is `WebVtt` or `SubRip` and recording is active, writes a sibling `<recording_stem>.vtt` (with `WEBVTT\n\n` header and `HH:MM:SS.mmm --> HH:MM:SS.mmm` cues) or `<recording_stem>.srt` (`HH:MM:SS,mmm --> HH:MM:SS,mmm` cues) synchronized to the recording's relative elapsed timestamp (`elapsed_ms`), flushed safely on cue publication and closed cleanly on recording stop (never overwriting existing files without unique stem / matching recording no-clobber discipline).

---

### 2.4 Local Audio Tap, VAD Chunker & Pluggable Local STT Worker (`openmix-video`, `openmix-audio`, `openmix-app`)

1. **Lock-Free Audio Tap & 48 kHz → 16 kHz Mono Resampler (`crates/openmix-video/src/captions/stt.rs`):**
   - Reuses `AudioBridgeFactory::attach_bus_tap` (`crates/openmix-app/src/audio.rs`) for `CaptionAudioSource::Master` and `CaptionAudioSource::Bus(bus)`.
   - For `CaptionAudioSource::Input(id)`, adds a single fixed-slot `sink: Option<BusSink>` on `InputStrip` (`crates/openmix-audio/src/graph.rs`) plus `Command::AddInputSink` / `Command::RemoveInputSink` (reclaimed via existing `Reclaimed::Sink` off the RT thread!) and `AudioBridgeFactory::attach_input_tap(id)` — preserving 0 allocations on the RT audio thread!
   - Downmixes stereo 48 kHz `f32` to mono and decimates cleanly 3:1 (with simple anti-alias FIR low-pass filter, pure safe Rust) to 16 kHz `i16` PCM (standard Whisper/Vosk input format!).
2. **Deterministic RMS + Hangover VAD Chunker:**
   - Computes 20 ms frame RMS in dBFS against `vad_threshold_db`.
   - Accumulates speech segments up to `chunk_duration_ms` (hard cap `10_000 ms`), flushing early after `silence_flush_ms` of trailing silence (with 100 ms pre-roll ring buffer so initial syllables are never clipped!).
   - Encodes chunk as in-memory RIFF/WAVE (`16 kHz`, `1 ch`, `16-bit PCM`).
3. **Pluggable Local STT Worker Thread (bounded, non-blocking, cancellable):**
   - **`LiveText`:** idle (no audio tap or background HTTP/CLI work).
   - **`LocalHttpStt`:** validates URL (`http`/`https`, loopback-only unless `allow_remote_stt == true`), constructs a clean RFC 7578 `multipart/form-data` body in pure safe Rust (no extra `reqwest` feature churn!) containing `file=chunk.wav` + `language` + `response_format=json`, sends `POST` with bounded connect/request timeout (`10 s`), parses JSON `text` field (supports both `whisper.cpp` `whisper-server` `{"text":"..."}` and OpenAI-compatible `{"text":"..."}` responses), and dispatches `CoreCommand::PushCaptionText { text, is_final: true, speaker: None }` via `CoreCommandSender`.
   - **`LocalCommandStt`:** validates executable path (exists, regular file, no shell), writes WAV to a private temp file, executes `Command::new(stt_command_path)` with explicit safe arguments (`-m <model>` if configured, `-l <lang>`, `-f <wav_path>`, `--no-timestamps`), enforces bounded timeout (`15 s`), kills child on timeout/shutdown, removes temp WAV unconditionally, and dispatches trimmed stdout text as `PushCaptionText`.
   - Updates `CaptionSttStatus` (`Idle` / `Listening` / `Transcribing` / `Error(...)`) via `ReportCaptionRuntimeStatus` only on state transitions (no tick spam).
4. **Preflight Check (`openmix-core`, `openmix-app`):**
   - Add `CheckCode::CaptionSttUnavailable` (`Severity::Warning`) and `CheckTarget::Captions` to `crates/openmix-core/src/preflight.rs`.
   - When `captions.config.enabled` and `source_mode == LocalCommandStt`, verify `stt_command_path` (and non-empty `stt_model_path`) exist and are readable. When `source_mode == LocalHttpStt`, verify `stt_endpoint_url` is non-empty and passes URL/loopback policy. Never leak local file paths or URL credentials into public `CheckDetails`!

---

### 2.5 API v1, Web Controller, Desktop UI, Companion & i18n (Track A)

1. **HTTP/JSON v1 & Named Functions (`openmix-api`):**
   - `GET /api/v1/captions` → returns `CaptionState` (with `config.redacted()` so URL secrets are never returned in plaintext).
   - `POST /api/v1/captions/config` → replaces `CaptionConfig` via `CoreCommand::SetCaptionConfig` (omitted fields use defaults; returns `ok`, `revision`, `events`).
   - `POST /api/v1/captions/text` → accepts `{"text": "...", "is_final": true, "speaker": "..."}` (default `is_final = true`), dispatches `CoreCommand::PushCaptionText`, returns `ok`, `revision`, `events`.
   - `POST /api/v1/captions/clear` → dispatches `CoreCommand::ClearCaptions`, returns `ok`, `revision`, `events`.
   - Named functions (additive to `functions/catalog.rs`, keeping existing catalog parameter types intact — `SelectedName` optionally carries speaker):
     - `SetCaptionsEnabled` (`Value`: bool)
     - `ToggleCaptions`
     - `PushCaptionText` (`Value`: caption text published as final cue, optional `SelectedName`: speaker label; full `{text, is_final, speaker}` control is provided via `POST /api/v1/captions/text`)
     - `ClearCaptions`
   - Advertise `"live_captions"` and `"closed_captions_cea608"` (placed before `"voice_auto_switch"` in `http/mod.rs` and `tests/contract_v1.rs`) in `GET /api/v1/version` `capabilities`.
   - Keep new API routes in dedicated `crates/openmix-api/src/http/captions.rs` and update `docs/contracts/api-v1.md` additively.
2. **Desktop UI (`openmix-ui`):**
   - Toolbar **`CC`** toggle/open button (highlighted green when captions are enabled & live) opening the **Live Captions** dialog/panel:
     - Master enable toggle, Open Captions (`16:9`) toggle, Vertical Open Captions (`9:16`) toggle, Closed Captions (`CEA-608/708`) toggle, Sidecar export selector (`None` / `WebVTT (.vtt)` / `SubRip (.srt)`).
     - Source tab/section: Source Mode (`Live Text`, `Local HTTP STT`, `Local CLI STT`), Audio Source (`Master`, `Bus A..G`, rack Input), Language tag, STT Endpoint URL + `Allow Remote STT` opt-in / CLI Binary + Model file pickers, VAD threshold & chunk/silence/auto-clear timing, live STT status pill + CEA-608 packet counter.
     - Style section: Position (`Bottom`/`Top`/`Custom Y`), Alignment (`Left`/`Center`/`Right`), Font Size, Max Lines (`1..4`), Max Chars/Line, Text & Background Colors, Background Opacity, Safe Margin.
     - Closed Captions section: Channel (`CC1..CC4`), Mode (`Roll-Up 2/3/4`, `Pop-On`).
     - **Live Text Composer:** Speaker (optional) + text input field (`Enter` sends final cue, `Clear` button clears immediately) + live active lines preview box + scrollable recent cue transcript.
3. **Web Controller (`openmix-api/src/http/controller.html`):**
   - Compact Live Captions panel with status pill, Toggle `CC` button, Clear button, and Live Text push input + Send button; zero horizontal overflow across all 12 responsive layouts (`en`/`pt-BR`/`es` × `320/375/768/1366 px`), strict SHA-256 CSP preserved.
4. **Companion (`companion/`):**
   - Add actions `captions_toggle`, `captions_set_enabled`, `captions_push_text`, `captions_clear`, feedback `captions_active`, variables `captions_enabled`, `captions_live_text`, and presets.
5. **i18n (`openmix-i18n`):**
   - All new strings localized in `en`, `pt-BR`, and `es`, passing `i18n_completeness` and Latin glyph coverage tests.

---

## 3. Track B — Voice-Activity Auto-Switching (#39)

### 3.1 Core Data Model, Deterministic State Machine & `v1` Persistence (`openmix-core`)

1. **New module `crates/openmix-core/src/auto_switch.rs`:**
   - **`ManualOverrideMode`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `PauseForDuration` (default — pauses auto-switching for `manual_override_hold_ms` on any manual operator switch, then resumes automatically)
     - `Disarm` (immediately sets `enabled = false` on any manual operator switch; operator re-arms explicitly)
     - `HoldUntilNextSpeaker` (holds the operator's chosen camera until a different speaker becomes cleanly dominant for `attack_hold_ms`, respecting `min_shot_duration_ms`)
   - **`AutoSwitchReason`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]`):
     - `SingleSpeaker`
     - `MultiSpeakerWide`
     - `SilenceFallback`
     - `MaxShotVariety`
   - **`AutoSwitchStatus`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]`):
     - `Disabled` (default)
     - `Armed` (enabled, waiting for configured speakers / initial voice activity)
     - `Active` (enabled and actively tracking voice activity)
     - `ManualOverrideHold` (suspended due to manual operator intervention)
     - `PausedByFtb` (suspended while Fade-To-Black is active)
     - `PausedByTransition` (suspended while a transition is in progress)
   - **`AutoSwitchSpeakerRule`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`):
     - `pub camera_input: InputId` (validated to exist in rack)
     - `pub audio_input: InputId` (validated to exist in rack; may equal `camera_input` or point to a dedicated microphone/audio input)
     - `pub label: String` (optional human label, `<= 64` chars)
     - `pub enabled: bool` (default `true`)
     - `pub priority: u8` (`0..=100`, default `50`; deterministic tie-breaker when two speakers have equal effective level)
     - `pub weight_db: f32` (`0.0`, validated finite `-24.0..=+24.0`; compensates for quieter/louder mics without changing broadcast mix faders!)
     - `#[serde(default, skip_serializing_if = "Option::is_none")] pub threshold_override_db: Option<f32>` (default `None`; when `Some(db)`, validated finite `-70.0..=-6.0`, omitted cleanly in both JSON and TOML when `None`)
   - **`AutoSwitchConfig`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `pub enabled: bool` (`false`)
     - `pub mix: MixId` (`MixId::Main`)
     - `pub transition_kind: TransitionKind` (`TransitionKind::Cut`)
     - `pub transition_duration_ms: u32` (`0`, validated `0..=5_000`; forced to `0` semantics for `Cut`, or validated `50..=5_000` for non-Cut transitions if `> 0`)
     - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub speakers: Vec<AutoSwitchSpeakerRule>` (max `16` rules; duplicate `(camera_input, audio_input)` pairs rejected)
     - `pub wide_shot_input: Option<InputId>` (validated to exist in rack when `Some`)
     - `pub silence_fallback_input: Option<InputId>` (validated to exist in rack when `Some`)
     - `pub use_post_fader_meters: bool` (`false` — pre-fader by default so AFV-gated mics still detect speech!)
     - `pub respect_input_mute: bool` (`true` — a deliberately muted audio input NEVER triggers a camera switch, even in pre-fader mode!)
     - `pub activation_threshold_db: f32` (`-32.0`, validated finite `-70.0..=-6.0`)
     - `pub release_hysteresis_db: f32` (`6.0`, validated finite `0.0..=24.0`)
     - `pub dominance_margin_db: f32` (`4.0`, validated finite `0.0..=24.0`)
     - `pub attack_hold_ms: u32` (`350`, validated `50..=5_000`)
     - `pub min_shot_duration_ms: u32` (`2500`, validated `250..=30_000`)
     - `pub max_shot_duration_ms: u32` (`0`, validated `0..=120_000`; `0` = disabled)
     - `pub multi_speaker_window_ms: u32` (`600`, validated `100..=5_000`)
     - `pub silence_fallback_ms: u32` (`4000`, validated `0..=60_000`; `0` = hold last shot on silence)
     - `pub manual_override_mode: ManualOverrideMode` (`PauseForDuration`)
     - `pub manual_override_hold_ms: u32` (`8000`, validated `500..=120_000`)
     - `pub pause_during_ftb: bool` (`true`)
     - `pub pause_during_transition: bool` (`true`)
     - Helper `AutoSwitchConfig::is_default(&self) -> bool` returns `true` iff every field equals `AutoSwitchConfig::default()`.
   - **Ephemeral Runtime & Live Telemetry Types (`AutoSwitchSpeakerTelemetry`, `AutoSwitchRuntimeState`, `AutoSwitchState`):**
     - `AutoSwitchSpeakerTelemetry`: `camera_input: InputId`, `audio_input: InputId`, `effective_db: f32`, `is_speaking: bool`, `is_dominant: bool`.
     - `AutoSwitchRuntimeState` (ephemeral; NOT persisted in `StudioPreset`):
       - `status: AutoSwitchStatus`
       - `active_camera: Option<InputId>`
       - `candidate_camera: Option<InputId>`
       - `candidate_hold_ms: u32`
       - `current_shot_elapsed_ms: u32`
       - `multi_speaker_elapsed_ms: u32`
       - `silence_elapsed_ms: u32`
       - `override_remaining_ms: u32`
       - `last_switch_reason: Option<AutoSwitchReason>`
       - `switches_performed: u64`
       - `speaker_levels: Vec<AutoSwitchSpeakerTelemetry>`
     - `AutoSwitchState` on `StudioSnapshot` (`#[serde(default)]`): `{ pub config: AutoSwitchConfig, pub status: AutoSwitchStatus, pub last_switch_reason: Option<AutoSwitchReason>, pub switches_performed: u64 }` (keeps `StudioSnapshot` lightweight & avoids 30 Hz revision churn!), while full millisecond-granular `AutoSwitchRuntimeState` (including live per-speaker dBFS bars, `override_remaining_ms`, `candidate_hold_ms`) is exposed via `StudioEngine::auto_switch_runtime()` / `Gateway` / `GET /api/v1/auto-switch` / `UiBackend::auto_switch_runtime()`.

2. **Deterministic State Machine Semantics (`StudioEngine::step_auto_switch`):**
   - Signature: `pub fn step_auto_switch(&mut self, meter_samples: &[AutoSwitchMeterSample], dt_us: u64) -> Option<CommandOutcome>` where `AutoSwitchMeterSample { pub input_id: InputId, pub pre_fader_rms: f32, pub post_fader_rms: f32 }`.
   - Linear RMS → dBFS conversion: `20.0 * rms.max(1e-6).log10()` (clamped to `[-120.0, 0.0]`), plus `rule.weight_db`.
   - **Per-Speaker Hysteresis (Schmitt Trigger):**
     - Each speaker rule tracks its own `is_speaking: bool` gate:
       - If `rule.enabled == false`, or `respect_input_mute && input.audio.muted`, or `!input.audio.has_audio`: `is_speaking = false`, effective level `-120.0 dBFS`.
       - Otherwise: turns `true` when `effective_db >= threshold_db`; turns `false` only when `effective_db < threshold_db - release_hysteresis_db`.
   - **Guards (evaluated in strict priority order):**
     1. If `!config.enabled` or no enabled speaker rules exist → status `Disabled` / `Armed`, return `None` unless status changed.
     2. If `config.pause_during_ftb && self.state.mix(config.mix).fade_to_black.active` → status `PausedByFtb`, freeze candidate/silence timers.
     3. If `config.pause_during_transition && self.state.mix(config.mix).active_transition.is_some()` → status `PausedByTransition`, freeze candidate timer.
     4. If in `ManualOverrideHold`:
        - For `PauseForDuration`: decrement `override_remaining_ms` by `dt_ms`; remain paused until `0`, then transition cleanly back to `Active` (emitting `AutoSwitchUpdated` once!).
        - For `HoldUntilNextSpeaker`: stay paused until a speaker whose `camera_input != current_program` holds dominance for `attack_hold_ms` (respecting `min_shot_duration_ms`).
   - **Decision Rules (when `Active`):**
     1. Increment `current_shot_elapsed_ms` by `dt_ms`.
     2. Count currently speaking rules (`speaking_rules`):
        - **Case A — Multi-Speaker Cross-Talk (`speaking_rules.len() >= 2`):**
          - Identify top two speaking rules (`top1`, `top2`, sorted by `effective_db` descending, then `priority` descending, then rule index ascending for 100% determinism).
          - If `top1.effective_db - top2.effective_db < dominance_margin_db` (two speakers talking simultaneously at comparable volume, NOT just faint mic bleed!):
            - Increment `multi_speaker_elapsed_ms += dt_ms`; reset `silence_elapsed_ms = 0` and single-speaker candidate timer.
            - If `wide_shot_input` is `Some(wide)` and `current_program != Some(wide)` and `current_shot_elapsed_ms >= min_shot_duration_ms` and `multi_speaker_elapsed_ms >= multi_speaker_window_ms`: execute switch to `wide` with reason `MultiSpeakerWide`!
          - Else (`top1` clearly dominates `top2` by `>= dominance_margin_db`): treat as **Case B** with dominant speaker `top1` (bleed rejection!).
        - **Case B — Single Dominant Speaker (`top1`):**
          - Reset `multi_speaker_elapsed_ms = 0`, `silence_elapsed_ms = 0`.
          - If `current_program == Some(top1.camera_input)`:
            - Reset candidate timer.
            - If `max_shot_duration_ms > 0` and `current_shot_elapsed_ms >= max_shot_duration_ms` and `wide_shot_input` is `Some(wide)` and `wide != top1.camera_input`: execute switch to `wide` with reason `MaxShotVariety`!
          - Else (challenger camera `top1.camera_input != current_program`):
            - If current program is another currently-speaking rule `curr`, require `top1.effective_db >= curr.effective_db + dominance_margin_db` (unless `curr` is no longer speaking!).
            - If `candidate_camera == Some(top1.camera_input)`, increment `candidate_hold_ms += dt_ms`; else set `candidate_camera = Some(top1.camera_input)` and `candidate_hold_ms = dt_ms`.
            - If `candidate_hold_ms >= attack_hold_ms` and `current_shot_elapsed_ms >= min_shot_duration_ms`: execute switch to `top1.camera_input` with reason `SingleSpeaker`!
        - **Case C — All Speakers Silent (`speaking_rules.is_empty()`):**
          - Reset `multi_speaker_elapsed_ms = 0`, `candidate_camera = None`, `candidate_hold_ms = 0`.
          - If `silence_fallback_ms > 0`:
            - Increment `silence_elapsed_ms += dt_ms`.
            - Target `fallback = silence_fallback_input.or(wide_shot_input)`.
            - If `fallback` is `Some(fb)` and `current_program != Some(fb)` and `current_shot_elapsed_ms >= min_shot_duration_ms` and `silence_elapsed_ms >= silence_fallback_ms`: execute switch to `fb` with reason `SilenceFallback`!
   - **Executing an Auto-Switch:**
     - Sets Preview of `config.mix` to target (or direct switch per `transition_kind`):
       - If `transition_kind == TransitionKind::Cut` or `transition_duration_ms == 0`: executes atomic cut to `target` on `config.mix` (updating tally + AFV cleanly, emitting `TallyChanged` + `AutoSwitchSwitched { mix, target_input, reason }`).
       - Otherwise: starts `transition_kind` with `transition_duration_ms` toward `target` on `config.mix` (emitting `TransitionStarted` + `AutoSwitchSwitched`).
     - Resets `current_shot_elapsed_ms = 0`, `candidate_camera = None`, `candidate_hold_ms = 0`, `multi_speaker_elapsed_ms = 0`, `silence_elapsed_ms = 0`, increments `switches_performed`.
     - **CRITICAL:** Does NOT trigger `on_manual_override()` (internal auto-switch origin!).
     - **CRITICAL:** Does NOT mark `preset_dirty = true` and is NOT pushed onto config Undo/Redo history!
   - **Atomic Instant Manual Override:**
     - Inside `StudioEngine::apply`, **immediately AFTER `self.dispatch(cmd, &mut tx)?` succeeds** (so rejected commands like `EmptyPreview` or `TransitionInProgress` NEVER falsely trigger override!), whenever an operator switching command affecting `auto_switch.config.mix` succeeds while `auto_switch.config.enabled == true`:
       - Covered `CoreCommand` variants (`crates/openmix-core/src/command.rs`):
         - Mix-targeted (when `cmd_mix == auto_switch.config.mix`): `Cut { mix }`, `CutDirect { mix, .. }`, `StartTransition { mix, .. }`, `TriggerTransitionSlot { mix, .. }`, `QuickPlay { mix, .. }`, `SetTBar { mix, .. }`, `ReverseTransition { mix }`, `CancelTransition { mix }`
         - Main-mix global commands (when `auto_switch.config.mix == MixId::Main`): `ToggleFadeToBlack`, `SetFadeToBlack { .. }`, `RundownGo`, `RundownJumpAndGo { .. }`, `ReplayTransitionToAir { .. }`, `ReplayReturnToLive { .. }`
       - Invokes `on_manual_override()` atomically inside the same `apply()` transaction:
         - `ManualOverrideMode::PauseForDuration`: sets status `ManualOverrideHold`, `override_remaining_ms = config.manual_override_hold_ms`, resets candidate/silence timers, emits `AutoSwitchUpdated`.
         - `ManualOverrideMode::Disarm`: sets `config.enabled = false`, status `Disabled`, emits `AutoSwitchUpdated`.
         - `ManualOverrideMode::HoldUntilNextSpeaker`: sets status `ManualOverrideHold`, `override_remaining_ms = 0`, resets candidate timer, records operator's chosen camera so auto-switch only wakes up for a genuinely different dominant speaker!
   - **Zero Revision Churn Guarantee:**
     - Calling `step_auto_switch` when no switch occurs and `status` did not change MUST return `None` and MUST NOT increment `StudioSnapshot::revision`!

3. **Core Commands, Events, Input Removal, Float Canonicalization & Undo/Redo:**
   - `CoreCommand` additive variants:
     - `SetAutoSwitchConfig { config: AutoSwitchConfig }` (undoable in `engine/history.rs`)
     - `SetAutoSwitchEnabled { enabled: bool }` (undoable in `engine/history.rs`)
     - `ClearAutoSwitchOverride` (ephemeral — cancels `ManualOverrideHold` immediately and returns to `Active`)
   - **Undo/Redo Restoration (`crates/openmix-core/src/engine/history.rs`):** MUST update `restore()` to patch `self.state.auto_switch.config` (and reconcile runtime status) from the checkpoint AND update `apply_config_history()` to emit `StudioEventKind::AutoSwitchUpdated` when `auto_switch.config` changed.
   - `StudioEventKind` additive variants:
     - `AutoSwitchUpdated`
     - `AutoSwitchSwitched { mix: MixId, target_input: InputId, reason: AutoSwitchReason }`
   - Removing an input (`crates/openmix-core/src/engine/rack.rs`) automatically prunes speaker rules referencing that `camera_input` or `audio_input`, and clears `wide_shot_input` / `silence_fallback_input` if matching.
   - `StudioPreset`: add `#[serde(default, skip_serializing_if = "AutoSwitchConfig::is_default")] pub auto_switch: AutoSwitchConfig;` (placed after `captions` for deterministic Track A/B merge ordering) and canonicalize all `f32` fields (`activation_threshold_db`, `release_hysteresis_db`, `dominance_margin_db`, rule `weight_db`, rule `threshold_override_db`) in `visit_floats`.
   - Update `docs/contracts/preset-v1.schema.json` additively with `AutoSwitchConfig`, `AutoSwitchSpeakerRule`, and all auto-switch enums, AND update `crates/openmix-core/tests/preset_contract_v1.rs` schema-property coverage test to mutate `auto_switch` to a non-default value before asserting key parity.
   - Keep new core code in dedicated modules `crates/openmix-core/src/auto_switch.rs` and `crates/openmix-core/src/engine/auto_switch.rs` to minimize merge overlap with Track A.

---

### 3.2 Live Audio Metering Bridge (`openmix-audio`, `openmix-app`)

1. **Single-Read Pre-Fader & Post-Fader Meter Export (`openmix-app/src/audio.rs`):**
   - `openmix-audio`'s `AudioMeterSnapshot` already computes lock-free per-input `pre_fader` (`rms_l`, `rms_r`, using a 300 ms RMS smoothing pole in `openmix-audio/src/meter.rs`) and `post_fader` (`rms_l`, `rms_r`) with zero heap allocations!
   - Expose a single atomic method `AudioBridge::read_meters_and_auto_switch(&self) -> (AudioMeterFrame, Vec<AutoSwitchMeterSample>)` that locks `session.engine` **once** and derives BOTH the exported `AudioMeterFrame` AND the per-input `AutoSwitchMeterSample` vector (`rms_l.max(rms_r)` for pre-fader and post-fader) from the exact same `AudioMeterSnapshot` sequence — eliminating double-lock and torn-sequence races!
   - Keep `attack_hold_ms` (default 350 ms) and `release_hysteresis_db` (default 6.0 dB) calibrated cleanly with `openmix-audio`'s 300 ms RMS smoothing constant.
2. **Control Actor Tick Integration (`openmix-app/src/control.rs`):**
   - Inside `ControlActor::tick(dt_us, media_us)`:
     - Read the lock-free audio meters and call `self.engine.step_auto_switch(&samples, dt_us)`.
     - Always publish the latest lightweight `AutoSwitchRuntimeState` into `Gateway` (`ArcSwap<AutoSwitchRuntimeState>`) so UI and `GET /api/v1/auto-switch` display live smooth dBFS bars and countdown timers with **zero `StudioSnapshot::revision` churn**.
     - When `step_auto_switch` returns `Some(outcome)` (status changed or a camera switch fired), publish `outcome` through `self.publish(&outcome)` so tally, compositor, audio AFV, WebSocket, and TCP `:8099` update atomically!

---

### 3.3 API v1, Web Controller, Desktop UI, Companion & i18n (Track B)

1. **HTTP/JSON v1 & Named Functions (`openmix-api`):**
   - `GET /api/v1/auto-switch` → returns `{ "config": AutoSwitchConfig, "runtime": AutoSwitchRuntimeState }`.
   - `POST /api/v1/auto-switch` → replaces `AutoSwitchConfig` via `CoreCommand::SetAutoSwitchConfig` (omitted fields use defaults; returns `ok`, `revision`, `events`).
   - `POST /api/v1/auto-switch/enabled` → accepts `{"enabled": true|false}`, dispatches `CoreCommand::SetAutoSwitchEnabled`, returns `ok`, `revision`, `events`.
   - `POST /api/v1/auto-switch/resume` → dispatches `CoreCommand::ClearAutoSwitchOverride`, returns `ok`, `revision`, `events`.
   - Named functions (additive to `functions/catalog.rs`):
     - `SetAutoSwitchEnabled` (`Value`: bool)
     - `ToggleAutoSwitch`
     - `ResumeAutoSwitch`
   - Advertise `"voice_auto_switch"` (placed after `"live_captions"` and `"closed_captions_cea608"` in `http/mod.rs` and `tests/contract_v1.rs`) in `GET /api/v1/version` `capabilities`.
   - Keep new API routes in dedicated `crates/openmix-api/src/http/auto_switch.rs` and update `docs/contracts/api-v1.md` additively. Note: when integrating Track A and Track B on `controller.html`, recompute the strict SHA-256 CSP script hash cleanly.
2. **Desktop UI (`openmix-ui`):**
   - Toolbar **`AUTO`** status pill button (gray = Off, green = Active/Armed, amber = Manual Override with live remaining seconds) opening the **Voice Auto-Switch** dialog/panel:
     - Master Arm/Disarm toggle + **Resume Now** button (visible/enabled during `ManualOverrideHold`) + live status & total switches counter.
     - Quick presets bar: *2-Host Podcast*, *4-Person Panel*, *Fast Debate* (populates sensible hysteresis/hold/min-shot timings with 1 click).
     - Mix bus selector (`Main`, `Mix 2..4`), Transition Kind & Duration.
     - **Speaker Rules Table:** Add/Remove speaker row (`Camera Input`, `Audio Mic Input`, `Label`, `Enabled`, `Priority`, `Weight dB`, `Threshold Override`), with live dBFS mini-meter bar + `SPEAKING` / `DOMINANT` badge per row!
     - **Fallback Cameras:** Multi-Speaker Wide Shot + Silence Fallback selectors.
     - **Timing & Hysteresis Controls:** Activation Threshold (`dBFS`), Release Hysteresis (`dB`), Dominance Margin (`dB`), Attack Hold (`ms`), Min Shot Duration (`ms`), Max Shot Duration (`ms`), Multi-Speaker Window (`ms`), Silence Fallback (`ms`), Pre/Post-Fader toggle, Respect Input Mute toggle, Manual Override Mode (`Pause` / `Disarm` / `Hold Until Next Speaker`) + Override Hold Duration, Pause during FTB & Transition toggles.
3. **Web Controller (`openmix-api/src/http/controller.html`):**
   - Compact Auto-Switch card/bar with live status badge (`OFF` / `ACTIVE` / `OVERRIDE`), Toggle Auto-Switch button, and Resume Override button; zero horizontal overflow across all 12 responsive layouts (`en`/`pt-BR`/`es` × `320/375/768/1366 px`), strict SHA-256 CSP preserved.
4. **Companion (`companion/`):**
   - Add actions `auto_switch_toggle`, `auto_switch_set_enabled`, `auto_switch_resume`, feedbacks `auto_switch_enabled`, `auto_switch_override_active`, variables `auto_switch_status`, `auto_switch_switches`, and presets.
5. **i18n (`openmix-i18n`):**
   - All new strings localized in `en`, `pt-BR`, and `es`, passing `i18n_completeness` and Latin glyph coverage tests.

---

## 4. Verification & Acceptance Criteria

Release `v1.5.0` is complete only when ALL of the following pass on the release candidate:

1. **Frozen `v1` Contract & Recovery Gates:**
   - `preset_contract_v1`: All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`) load with zero migration steps and round-trip identically in JSON and TOML (omitting default `captions` and `auto_switch`); `preset-v1.schema.json` validates `v1.5.0` presets containing full `captions` and `auto_switch` configurations.
   - `contract_v1`: All frozen v1 function names preserved; new `/api/v1/captions*`, `/api/v1/auto-switch*`, named functions, and capabilities (`"live_captions"`, `"closed_captions_cea608"`, `"voice_auto_switch"`) verified with `X-OpenMix-Api-Version: 1`.
   - `openmix-recovery` tests verify that crash recovery ALWAYS disarms both `captions.enabled` and `auto_switch.enabled`, scrubs speaker labels, and scrubs/clears sensitive/remote STT URLs and paths.
2. **Track A — Live Captions Gates:**
   - **Open Captions & Zero-Alloc Compositor:** `crates/openmix-compositor/tests/zero_alloc_tick.rs` asserts **0 heap allocations** per tick with Open Captions active on both `16:9` Program and `9:16` VerticalProgram alongside transitions, 8 overlays, and MultiView 24. GPU render test confirms visible non-zero caption pixels on Program/VerticalProgram and clean disappearance after `ClearCaptions` or `clear_after_ms` expiry, plus smooth fade under FTB.
   - **Closed Captions (`CEA-608/708`) Bitstream & FFprobe Gate:**
     - Unit tests verify CTA-608 odd parity, Roll-Up 2/3/4 & Pop-On control codes, extended Latin mapping, CEA-708 DTVCC packet framing, H.264/HEVC EPB escaping, and MPEG-TS packetization continuity counters (`0..=15`).
     - Real FFmpeg integration test encodes H.264 through the `TsCaptionInjector` pipeline and verifies with `ffprobe` (`closed_captions=1` / `Closed Captions (EIA-608 / CEA-708)` frame side data) and `ffmpeg -f lavfi -i movie=<file>[out0+subcc]` that the exact injected caption text decodes cleanly with zero bitstream errors!
     - Sidecar export test verifies valid `.vtt` and `.srt` files generated with monotonic timestamps.
   - **Local VAD/STT Gate:**
     - Unit & loopback HTTP server test feeds synthetic 48 kHz spoken-energy PCM → 16 kHz mono WAV chunking → mock local `whisper-server` HTTP endpoint → verifies `PushCaptionText` fires, loopback SSRF policy rejects non-loopback URLs unless `allow_remote_stt == true`, and URL credentials are redacted.
3. **Track B — Voice-Activity Auto-Switching Gates:**
   - Deterministic `openmix-core` test suite verifying every state-machine invariant:
     1. Hysteresis prevents rapid chatter near threshold (`activation_threshold_db` vs `release_hysteresis_db`).
     2. Mic bleed below `dominance_margin_db` NEVER steals the shot.
     3. Transient cough/laugh shorter than `attack_hold_ms` NEVER triggers a switch.
     4. `min_shot_duration_ms` strictly prevents rapid ping-pong cutting.
     5. Simultaneous speakers within `dominance_margin_db` for `multi_speaker_window_ms` cleanly cut to `wide_shot_input`.
     6. Extended silence (`silence_fallback_ms`) cleanly falls back to `silence_fallback_input` / `wide_shot_input`.
     7. Muted mic (`respect_input_mute == true`) NEVER triggers a switch even in pre-fader mode.
     8. Manual operator `Cut` / `CutDirect` / `StartTransition` / `ToggleFadeToBlack` / `RundownGo` immediately activates `ManualOverrideHold` (`PauseForDuration`), `Disarm`, or `HoldUntilNextSpeaker` with zero fight-back (while rejected commands never trigger override), and `ClearAutoSwitchOverride` resumes immediately.
     9. Steady-state meter ticks produce **zero** `StudioSnapshot::revision` increments.
     10. Deleting a referenced input prunes rules and clears fallbacks safely; Undo/Redo restores config cleanly.
4. **i18n, UI Layout & Companion Gates:**
   - `openmix-i18n` `i18n_completeness` + Latin glyph coverage tests 100% green (`en`, `pt-BR`, `es`).
   - `openmix-ui` `locale_tests` (DPI 100%–200%, 125% zoom, pseudo-locale, hit-testing) and Web Controller 12-layout responsive check green with Captions and Auto-Switch UI.
   - `companion/`: `npm test`, `npm run check`, `npm pack --dry-run` 100% green.
5. **Workspace, 3-OS CI & Live RTX 3080 Headless QA Gates:**
   - `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gate checks (`wasapi-backend`, `cpal-backend`, `desktop`), `cargo test --workspace -j 2`, and 3-OS GitHub Actions CI (`windows-latest`, `ubuntu-latest`, `macos-15`) 100% green.
   - Live RTX 3080 headless QA run verifying: (a) Open Captions visible on `16:9` + `9:16` outputs, (b) live recorded H.264 NVENC video carrying real embedded `CEA-608/708` captions verified via `ffprobe`/`ffmpeg` + `.vtt` sidecar with 0 decode errors, (c) local loopback mock HTTP STT transcribing live audio bus PCM into captions, and (d) live audio-driven Voice-Activity Auto-Switching switching cameras deterministically and respecting instant manual override over `/api/v1`!
