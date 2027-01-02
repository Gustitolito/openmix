# Changelog

All notable changes to OpenMix are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.6.1] - 2027-01-02

### Fixed

- **Input Audio DSP Modal Layout & Localization (`openmix-ui`, `openmix-i18n`):** Raised the default height of the Input Audio DSP, Bus DSP, and Auto-Ducking/Loudness modals to `780 px` and compacted Input Gain, Balance, Delay, and Channel Mode into a single wrapped header row so the full 5-band parametric EQ curve renders cleanly on initial open without scrolling or bottom clipping. Localized remaining English `"Gate"` and `"sidechain"` labels in `pt-BR` and `es` (`"Porta de ruído"`, `"Atenuação automática"`, `"Puerta de ruido"`).
- **Desktop Mixer True-Peak Readout & Session Maximum Hold (`openmix-audio`, `openmix-ui`):** Added a live True-Peak (`dBTP`) meter next to LUFS in the Desktop mixer header (`>= 360 px` panel width, preserving compact `1024×640` `AFV` visibility) and updated `AudioController::export_core_meter_frame()` to export the held session maximum True Peak (`max_true_peak_dbtp`), preventing transient peaks from immediately snapping back to `-120.0 dBTP` between bursts while still resetting cleanly on `ResetLoudness`.
- **Silence Gate for Loudness & True-Peak Alerts (`openmix-ui`, `openmix-api`):** Applied the ITU-R BS.1770 / EBU R128 `-70.0` silence gate before highlighting LUFS or True-Peak alerts in both the Desktop UI and Web Controller so muted/silent `-120.0 LUFS` / `-120.0 dBTP` readings remain visually neutral instead of flashing false amber alerts.
- **Macro/Shortcut Function Search Picker & `--preset` Startup Title (`openmix-ui`, `openmix-app`):** Configured `function_picker` with `PopupCloseBehavior::CloseOnClickOutside` (and explicit close on selection) so clicking the *"Filter functions"* search field keeps the dropdown open while typing, and propagated `--preset` initial preset name and file path into `StudioApp` on startup so the top bar displays the loaded preset name instead of *"Untitled"* and `Ctrl+S` saves back to the loaded file.

## [1.6.0] - 2026-12-31

### Added

- **Broadcast Audio DSP Pro (`#43`):**
  - Added zero-allocation real-time **Sidechain Auto-Ducking** (`openmix-audio`, up to 16 concurrent Input/Bus → Input/Bus rules with threshold, duck depth, attack, hold, and release, 1-sample causal key evaluation, smooth click-free release tails, and compact incremental RT SPSC commands) with live `duck_reduction_db` and additive `gain_reduction_db` (`DeEsser + Compressor + Limiter`) metering on `AudioMeterFrame`.
  - Added a zero-allocation split-band **De-Esser** (`3–12 kHz` constant-0 dB-peak RBJ bandpass sidechain with smooth coefficient and wet ramping, `#![forbid(unsafe_code)]` across `dsp.rs`) and full additive `v1`-compatible `AudioDspProConfig` exposure on `AudioDspConfig` (5-band parametric EQ with per-band enable/kind/frequency/Q/gain, HPF 12/24 dB/oct slope, full Noise Gate hysteresis/attack/hold/release/range, full Compressor knee/attack/release/makeup/auto-makeup, True-Peak Limiter lookahead/release/4× oversampling toggle, and 6 one-click Broadcast DSP Presets: `Flat`, `BroadcastVoice`, `PodcastVocal`, `MusicBed`, `MasterEbuR128`, `MasterStreaming14`) while keeping all 5 legacy golden `v1` presets byte-identical.
  - Added **Broadcast Loudness Targets** (`EbuR128` `-23 LUFS`, `AtscA85` `-24 LUFS`, `Streaming14` `-14 LUFS`, `Podcast16` `-16 LUFS`, `Custom`) with safe Undo/Redo, crash-recovery auto-ducking disarm/scrubbing, HTTP/JSON v1 routes (`/api/v1/audio/dsp/{input,bus,preset}`, `/api/v1/audio/ducking*`, `/api/v1/audio/loudness-target`, `/api/v1/audio/loudness/reset`), named functions (`ApplyAudioDspPreset`, `SetDuckingEnabled`, `ToggleDucking`, `ResetLoudness`), capabilities (`"broadcast_audio_dsp"`, `"audio_auto_ducking"`), interactive Desktop 5-band EQ curve canvas (`openmix_audio::eq_response_db`) + Auto-Ducking & Loudness modal, Web Controller broadcast audio strip, Bitfocus Companion `1.6.0` support, and full `en`/`pt-BR`/`es` localization.
- **Multi-Step Macros, Persisted Triggers & Native MIDI/OSC Control Surfaces (`#44`):**
  - Added a deterministic, deadlock-free **Multi-Step Macro Engine** (`MacroDefinition`, `MacroStepKind::{Function, Wait}`, `continue_on_error`, `allow_concurrent` superseding, `MACRO_CALL_CTX` direct/indirect cycle & depth-4 guard, RAII 16-run concurrency cap, `RunMacro`/`StopMacro`/`StopAllMacros`, and session-isolated cancellation on `LoadPreset`/`ResetStudio`/`ClearPendingTriggers`).
  - Added strictly additive `v1` persistence (`StudioPreset.automation`, verified against Draft 2020-12 JSON Schema via `boon`) for Macros, Keyboard/MIDI/OSC/Input Triggers, Bidirectional Activators, and MIDI/OSC transport settings with monotonic `(session_revision, revision)` synchronization, Undo/Redo, and exhaustive crash-recovery disarm/redaction.
  - Added a pure-Rust (`#![forbid(unsafe_code)]`) **Native OSC 1.0 UDP Backend** (messages & bundles up to depth 4, `<= 4096 B`, strict 4-byte alignment/UTF-8/finite-float validation, canonical IP-literal loopback policy with explicit `allow_remote_osc` gate, self-loop suppression, persistent inbound channel across live `reconfigure()`, and bounded `120 msg/s` control rate limiter + per-rule continuous fader coalescing) and a cross-platform **Native MIDI Backend** (`midir` behind `midi-backend` feature for WinMM/ALSA/CoreMIDI with hot-rescan, Note/CC/PitchBend inbound control, outbound LED/fader activators, and graceful unavailable fallback).
  - Added HTTP/JSON v1 routes (`/api/v1/macros*`, `/api/v1/activators*`, `/api/v1/automation/midi-osc`, `/api/v1/automation/midi/rescan`), capabilities (`"macros"`, `"native_osc"`, `"native_midi"`), unified 4-tab Desktop **Automation & Control** modal (`MACROS` top-bar pill, visual step builder, 1-click **MIDI Learn** & **OSC Learn** with monotonic sequence tracking, searchable function picker, full 17-variant activator editor, live activity monitor, and authoritative save acknowledgements), Web Controller Macro Deck, Bitfocus Companion `1.6.0` macro controls, and full `en`/`pt-BR`/`es` localization.

## [1.5.1] - 2026-12-29

### Fixed

- **9:16 Vertical Open Captions Wrapping & Font Scaling (`openmix-video`):** Scaled Open Captions by the canvas short edge (`min(width, height) / 1080.0`) instead of `height / 1080.0` so `1080×1920` Dual-Canvas captions do not inflate by `1.78×`, and replaced vertical line truncation with lossless word wrapping within `max_lines` so active words are never silently dropped on vertical monitors.
- **Voice-Activity Auto-Switch Temporary Manual Override Preset Cleanliness (`openmix-core`):** Kept `preset_dirty` clean when an operator performs a temporary manual override switch (`Cut`, `CutDirect`, timed transitions, etc.) on an auto-switched mix in `PauseForDuration` or `HoldUntilNextSpeaker` mode (while preserving `preset_dirty` for `ManualOverrideMode::Disarm` and normal switching when Auto-Switch is disabled).
- **WebVTT / SubRip Sidecar Cue Finalization (`openmix-video`):** Held the currently active caption cue open in `RecordingSidecars` and finalized its end timestamp on the next cue, `ClearCaptions`, caption disable, `clear_after_ms` expiry, recording split, or recording stop so sidecar cues never overlap or extend past the recorded video duration.
- **Desktop Toast Notification Layout (`openmix-ui`):** Anchored operator notice toasts with explicit natural/max widths so short notices such as *"Preset salvo"* render horizontally on a single line instead of collapsing into a narrow vertical column.

## [1.5.0] - 2026-12-28

### Added

- **Live Captions — Open GPU Overlay, Embedded `CEA-608/708` Closed Captions & Local VAD/STT (`#38`):**
  - Added additive `v1`-compatible `CaptionConfig`, `OpenCaptionStyle`, `CaptionRuntimeState`, deterministic word-wrapping and auto-clear on `tick(dt)`, safe config Undo/Redo, and crash-recovery disarm/redaction (`openmix-core`, `openmix-recovery`, `preset-v1.schema.json`), preserving byte-identical round-trips of all legacy golden `v1` presets.
  - Added an off-thread premultiplied linear-color caption rasterizer (`resvg`/`tiny_skia` with cached resident fonts) and dedicated zero-allocation GPU compositor caption textures (`TexRef::OpenCaptions` & `TexRef::VerticalOpenCaptions` for `16:9` Program and `9:16` Dual-Canvas) composited before Fade-to-Black without consuming any of the 8 Overlay channels.
  - Added a pure-Rust (`#![forbid(unsafe_code)]`) broadcast `CEA-608` (Roll-Up 2/3/4 & Pop-On, odd parity, extended Latin) + `CEA-708` DTVCC ATSC A/53 `GA94` SEI encoder and MPEG-TS Annex-B injector (`TsCaptionInjector`) supporting H.264 & HEVC streaming (RTMP/SRT) and two-stage video-copy recording (MKV/fMP4/MOV across AAC/Opus/PCM16/PCM24 audio codecs with preserved track metadata and `-tag:v hvc1`), plus live synchronized WebVTT (`.vtt`) and SubRip (`.srt`) sidecar export.
  - Added a lock-free audio tap (Master, Bus A–G, and single-slot per-input RT sink reclaimed off-thread) with 48 kHz → 16 kHz mono anti-aliased decimation, RMS + hangover VAD chunking, and pluggable local STT adapters (`LiveText`, loopback-guarded `LocalHttpStt` for `whisper.cpp` `whisper-server`/OpenAI-compatible servers, and shell-free `LocalCommandStt`) with preflight `caption_stt_unavailable` diagnostics, HTTP API v1 (`/api/v1/captions*`, `"live_captions"`, `"closed_captions_cea608"`), Web Controller controls, Bitfocus Companion `1.5.0` actions/feedbacks/variables, Desktop `CC` panel with live text composer & transcript, and full `en`/`pt-BR`/`es` localization.
- **Voice-Activity Auto-Switching (`#39`):**
  - Added a deterministic audio-meter-driven camera director (`AutoSwitchConfig`, `AutoSwitchSpeakerRule`, `AutoSwitchRuntimeState`) inside `openmix-core` with per-speaker Schmitt-trigger hysteresis (`activation_threshold_db`, `release_hysteresis_db`), mic-bleed rejection (`dominance_margin_db`), `attack_hold_ms`, `min_shot_duration_ms`, `max_shot_duration_ms` variety, simultaneous multi-speaker `wide_shot_input` fallback, extended-silence fallback, pre/post-fader metering with `respect_input_mute`, FTB/transition guards, atomic post-dispatch manual override (`PauseForDuration`, `Disarm`, `HoldUntilNextSpeaker`), zero `StudioSnapshot::revision` churn on steady-state meter ticks, non-dirty timed transitions, safe config Undo/Redo, and disarmed crash recovery.
  - Added single-lock atomic `AudioBridge::read_meters_and_auto_switch` metering with `ArcSwap<AutoSwitchRuntimeState>` live telemetry, HTTP API v1 (`/api/v1/auto-switch*`, `"voice_auto_switch"`), Web Controller status/toggle/resume controls, Bitfocus Companion `1.5.0` controls, Desktop toolbar `AUTO` status/countdown pill + Voice Auto-Switch panel (with Podcast/Panel/Debate quick presets and live per-speaker dBFS meters), and full `en`/`pt-BR`/`es` localization.

## [1.4.1] - 2026-12-24

### Fixed

- **Desktop External Output Live Conflict Guard & Atomic Routing (`openmix-ui`, `openmix-app`, `openmix-i18n`):** Guarded live External Output (`OMT`, `NDI`, `SDI`, `Virtual Camera`) edits in Desktop Output Settings and the control actor so changing the sink, target/port, or pixel format while active is blocked with a localized warning (`en`, `pt-BR`, `es`) instead of silently tearing down and reopening the live output. Made live video/audio routing updates field-granular and atomic inside the control actor, isolated stream/recording/dual-recording saves so unrelated tabs never overwrite live external routing or trigger false conflicts, correlated Virtual Camera start confirmations by request ID, preserved authoritative core external routing across Undo/direct route changes, and added automated Desktop UI and live OMT E2E regression tests.

## [1.4.0] - 2026-12-24

### Added

- **Dual-Canvas Simultaneous Production (`16:9` + `9:16` — `#34`):** Added an independent secondary vertical composition (`DualCanvasConfig`, default `1080×1920`) sharing Phase-1/Phase-2 decoded and normalized GPU textures with zero duplicate uploads and zero heap allocations in `CompositorPlan::prepare_tick`. Supports Follow-Main (including transitions and Fade-to-Black) or independent vertical Program, per-input `VerticalFraming` (`fit_mode`, transform, crop), opted-in overlay mask (`Overlay 1..8`), non-destructive UI/MultiView safe-area guides (`Reels`, `TikTok`, `Shorts`, `Broadcast 9:16`), native-resolution pipelined vertical readback, simultaneous `16:9` + `9:16` streaming/recording/external/fullscreen/MultiView routing (`OutputRoutingSource::VerticalProgram`), two-layer `ProtectedOutputs` (`409 CoreConflict`) guards, `GET/POST /api/v1/outputs/dual-canvas`, framing routes, named functions, `"dual_canvas"` capability, Desktop vertical monitor & framing controls, Web Controller controls (12/12 responsive layouts), Bitfocus Companion `1.4.0` support, and full `en`/`pt-BR`/`es` localization while keeping legacy `v1` presets byte-for-byte compatible.
- **Open Media Transport (OMT) & Reference Hardware Plugins (`#35`):** Added a built-in, clean-room, 100% safe Rust OMT transport (`openmix.omt.builtin`): `StreamProtocol::Omt` inputs (`omt://host:port/name`) and OMT network outputs over framed TCP with straight/premultiplied RGBA/BGRA alpha, UYVY/NV12, 48 kHz stereo audio with silence skipping, bidirectional XML tally and metadata, bounded concurrent receiver admission (`max_clients`, default 32) and per-receiver queues, inactivity and frame-completion deadlines (`?timeout_ms=`), automatic reconnect with validated-chunk exponential backoff, and `_omt._tcp.local.` mDNS discovery that degrades cleanly to loopback and direct URLs. Added `PROTOCOL_OMT = 4` to the unchanged C ABI v1, straight alpha preservation for plugin RGBA8/BGRA8 frames, reusable plugin staging buffers, and Apache-2.0 C99/CMake reference plugins (`plugins/omt-libomt`, `plugins/sdi-decklink`, `plugins/ndi-bridge`) that dynamically load optional external vendor runtimes at run time with strict overflow/alignment validation and automated 3-OS C ABI conformance tests. Added `GET`/`POST /api/v1/outputs/external`, atomic generation-guarded external output failure reporting, live external reconfiguration `409 CoreConflict` protection, the `omt_transport` and `reference_plugins` capabilities, `media_plugin_unavailable` preflight checks, and localized OMT controls in Add Input, Output Settings, and the Plugins tab (`en`, `pt-BR`, `es`).

## [1.3.1] - 2026-12-21

### Fixed

- **Desktop Stinger Source Picker (`openmix-ui`):** Replaced the nested `ComboBox` inside the `Stinger -> Stinger 1..8` submenu with a native submenu source picker (`ScrollArea`), preventing the Stinger submenu from closing before the operator can select an input source. Added an interactive pointer-click regression test covering `Stinger 8` source assignment.

## [1.3.0] - 2026-12-21

### Added

- **8 Overlays & 8 Stingers (`v1`-Compatible Extension — `#29`):** Expanded overlay channels and stinger slots from 4 to 8 across the compositor, shortcuts, TCP `:8099` activators (`Overlay5`–`8`, `Overlay5Any`–`8Any`), legacy XML, Desktop UI, Web Controller, and Bitfocus Companion module, while storing customized slots 5–8 in optional additive `v1` preset extensions (`extended_overlays`, `extended_stingers`) so legacy 4-slot presets round-trip identically.
- **MultiView 24 & Selectable Bus ISO Audio (`#30`):** Added `Grid6x4` (24-cell) and `TopPreviewProgram24` (26-cell) MultiView layouts with persistent HUD toggles and per-cell source overrides wired live to the zero-allocation GPU compositor. Added global and per-input selectable audio mixer bus routing (`Master`, `Bus A`–`G`) for ISO/MultiCorder recording, writing each selected bus as a titled stereo track with preflight validation and active-recording `CoreConflict` protection.
- **Replay Quad View, Multi-Drive `.omxr` Storage & Safe Config Undo/Redo (`#31`):** Added time-synced 2×2 4-angle Replay Quad View preview (with click-to-switch camera angle and off-thread compositing), per-camera `.omxr` storage directory overrides with independent per-drive free-space and retention checks, and a bounded 64-step configuration Undo/Redo engine (`Ctrl+Z` / `Ctrl+Y` / `/api/v1/history/{undo,redo}`) strictly excluding irreversible on-air actions and enforcing `ProtectedOutputs` conflict guards.

## [1.2.0] - 2026-12-20

### Added

- Non-destructive media edits for files and individual playlist entries. Set marks, remove intervals from playback, jump to named cues and review suggestions from black-frame and silence detection.
- Background exports with a choice of keyframe-aligned stream copy or frame-accurate re-encoding with audio fades. Existing files are protected against replacement.
- A live rundown with manual and automatic advances, hold and skip controls, and elapsed and over/under timing on Desktop, the Web Controller and Multiview.
- An [OpenMix module for Bitfocus Companion](companion/README.md) with preset banks, controls, feedback and variables using HTTP v1 and TCP tally.
- Additive [preset](docs/contracts/preset-v1.schema.json) and [API v1](docs/contracts/api-v1.md) extensions. Previous shows load with no active rundown. See the [operator guide](docs/OPERATOR_WORKFLOWS.md).

## [1.1.0] - 2026-12-15

### Added

- Desktop and Web Controller language selection in English, Brazilian Portuguese and Spanish, with per-client preferences and shared catalogs. Desktop bundles Latin fonts under the SIL Open Font License.
- Live output confirmations for session replacement and exit. Remote requests that could interrupt a show or remove a routed input return a conflict.
- Background recovery copies of unsaved work. Operators can restore an interrupted session with its outputs off and save it to a new file.
- Preflight checks for media, capture devices, recording destinations and encoder availability. Desktop can preview folder matches and relink selected files. Authenticated diagnostics expose the cached results.
- Optional checks for stable GitHub releases. Checks are off by default and suppressed while outputs are active.

### Changed

- Release packaging checks the complete binary inventory and its SHA-256 checksums. WiX debug symbols stay out of public downloads.
- Preset schema v1 and API contract 1.0 remain in use.

## [1.0.0] - 2026-12-15

**Production Broadcast Milestone** — Frozen v1 Contracts, macOS Apple Silicon, Native Multi-OS Installers with Bundled LGPL FFmpeg, and 4+ Hour Continuous Broadcast Soak Certification (Issues `#15`, `#16`, `#17`, `#18`).

### Added

- **Frozen Preset Schema v1 & Migration Pipeline (`openmix-core`, `docs/contracts/` — `#15`):**
  - Formally froze `openmix-preset` `schema_version = 1` across JSON and TOML with a deterministic versioned migration pipeline (`StudioPreset::load_json_migrated`, `StudioPreset::load_toml_migrated`, `PresetMigrationReport`, `LoadedPreset`), rejecting version `0` and versions above `PRESET_SCHEMA_VERSION` before decoding.
  - Added 8 golden backward-compatibility fixtures covering shipped `v0.1`–`v0.6` release eras and published the machine-readable JSON Schema ([docs/contracts/preset-v1.schema.json](docs/contracts/preset-v1.schema.json)), verified automatically against serialized `StudioPreset` structures.
- **Frozen Control API v1 Contracts (`openmix-api`, `docs/contracts/` — `#15`):**
  - Published [docs/contracts/api-v1.md](docs/contracts/api-v1.md) locking HTTP JSON v1, Legacy XML (`/api`), WebSocket (`/api/v1/ws`), TCP Tally/Activators (`:8099`), and the 296-function v1 shortcut catalog.
  - Added authenticated `GET /api/v1/version` (advertising contract/protocol versions and capabilities), authenticated `GET /api/v1/diagnostics` (monotonic uptime and live runtime telemetry), additive contract version fields on `GET /api/v1/health`, and `X-OpenMix-Api-Version: 1` response header across all `/api/v1/*` routes.
- **macOS Apple Silicon Support (`aarch64-apple-darwin` — `#16`):**
  - Native **Metal** GPU compositor and desktop UI (`wgpu::Backends::METAL`), native **CoreAudio** runtime output (`cpal-backend` with automatic headless `NullAudioDriver` fallback), **VideoToolbox** hardware encode/decode (`h264_videotoolbox`, `hevc_videotoolbox`, `prores_videotoolbox` with `-allow_sw 1` and automatic `< 128x128` software cascade), **AVFoundation** camera/screen capture parser and adapter, macOS `.app` Chromium/Chrome/Edge/Brave browser discovery, `.dylib` media plugin loader + `~/Library/Application Support/OpenMix/plugins` search path, and full automated `macos-15` Apple Silicon CI.
- **Native Multi-OS Installers & Bundled LGPL FFmpeg (`packaging/`, `.github/workflows/release.yml`, `INSTALAR.md` — `#17`):**
  - **Bundled LGPL FFmpeg & FFprobe:** All release archives and native installers now embed checksum-verified LGPL builds of `ffmpeg` and `ffprobe` (with full LGPL attribution & provenance notices) inside `ffmpeg/`, automatically discovered by OpenMix with zero manual FFmpeg setup required.
  - **Windows (`x86_64-pc-windows-msvc`):** Native WiX v5 `.msi` installer (Studio + Call Server + `openmix_vcam.dll` + bundled LGPL v3.0 FFmpeg + Start Menu shortcut + HKCU virtual-camera uninstall cleanup), portable `.zip`, and reproducible `winget` v1.6 manifest generator (`packaging/winget/`).
  - **Linux (`x86_64-unknown-linux-gnu`):** Debian/Ubuntu `.deb` (`/opt/openmix/` + `/usr/bin/` symlinks), portable `AppImage`, `.tar.gz`, multi-arch (`x86_64` / `aarch64`) `Flatpak` manifest, Freedesktop `.desktop`, AppStream metainfo, and original Apache-2.0 SVG icon (`packaging/icons/openmix.svg`).
  - **macOS Apple Silicon (`aarch64-apple-darwin`):** Ad-hoc signed `OpenMix.app` bundle in compressed `.dmg` disk image (with camera/mic/screen/local-network usage descriptions and bundled LGPL v2.1 + OpenSSL FFmpeg) plus portable `.tar.gz`.
- **4+ Hour Continuous Broadcast Soak Certification (`tools/soak_certify.ps1`, `docs/SOAK_CERTIFICATION_v1.0.0.md` — `#18`):**
  - Added repeatable headless broadcast soak certification harness (`tools/soak_certify.ps1`) and `--stream-url` CLI flag for headless RTMP/SRT Channel 1 egress.
  - Completed continuous **4h 01m (`14,460 s`) RTX 3080 1080p60 certification soak** (`940` live switches, `940` live JSON scoreboard updates, `318` Instant Replay cycles, `119` OpenMix Call invite rotations, Virtual Camera active, outbound SRT Channel 1 Live + mid-soak reconnect verified with `256` decoded frames, `100%` `479/479` API `200 OK`, `5.57 MiB/hr` post-warmup Private Working Set slope, clean `CTRL_C_EVENT` exit `0`, `0` orphaned processes, `0` `.omxr` leftovers; `9.21 GiB` of Program + 2× ISO MKVs audited frame-by-frame with **`0` decode errors**, **`60.000 fps`**, and **`21.0 ms` A/V delta over 4+ hours**), plus `4K60` (`3840x2160 @ 60.000 fps`, `21.0 ms` A/V delta, `0` decode errors) verification.

### Fixed & Improved

- **100% LGPL FFmpeg Encoder Compatibility (`openmix-video`):** Eliminated all mandatory `libx264` assumptions across recording, streaming, OpenMix Call return video (dynamic Annex-B H.264 encoder probing across `libx264`, NVENC, VideoToolbox, MediaFoundation, QSV, AMF, VAAPI, and `libopenh264`), HW decoder probes, and test fixtures — verified live against pinned LGPL FFmpeg builds.
- **FFmpeg 9+ Compatibility & Diagnostics (`openmix-video`):** Removed deprecated input-side `-thread_queue_size` flags rejected by FFmpeg 9+ and surfaced bounded FFmpeg `stderr` context in media output encoder errors.
- **High-Throughput ISO Pipe Buffering (`openmix-video`):** Wrapped strided pooled-frame writes to FFmpeg `stdin` in a `1 MiB` `BufWriter`, collapsing thousands of row-by-row pipe syscalls per frame and raising simultaneous 1080p60 ISO recording throughput to sustained `60.000 fps` (`100%` 4h coverage).

## [0.6.1] - 2026-12-15

### Fixed & Improved

- **Desktop PTZ Controller D-pad & Live Telemetry (`openmix-ui`):** Upgraded PTZ direction, zoom, and focus rocker buttons to `Sense::click_and_drag()` with a `160 ms` minimum nudge window on brief clicks/taps (while preserving continuous press-and-hold movement until pointer release) and added live ASCII status telemetry (`Connected`/`Standby`/`Moving`, `Pan`, `Tilt`, `Zoom`, `Preset`) directly inside the PTZ modal.
- **Unencoded `#` in `data:text/html,...` Browser URLs (`openmix-video`):** Automatically percent-encode raw `#` characters inside non-base64 `data:text/html,...` payloads before CDP `Page.navigate` so inline HTML snippets containing CSS hex colors (e.g., `#e11d48`) render cleanly with transparent alpha instead of truncating at the URL fragment.
- **Web Controller Password Field (`openmix-api`):** Added `autocomplete="current-password"` to the login secret input under the existing strict SHA-256 CSP to eliminate browser DOM autocomplete console hints.

## [0.6.0] - 2026-12-14

**Ecosystem, Virtual Camera & Hardware Control** (Issues `#10`, `#11`, `#12`, `#13`, `#14`).

### Added

- **Virtual Camera Output (`openmix-core`, `openmix-video`, `openmix-vcam-win`, `openmix-api`, `openmix-ui` — `#10`):**
  - Route Program, Preview, Multiview, Mix 2–4, or any Input to conferencing and streaming apps using fast zero-per-frame-allocation pixel converters (`NV12`, `YUY2`, `BGRA8`, `RGB24`).
  - **Windows:** Lock-free double-buffered Shared Memory video ring (`Local\OpenMixVirtualCam_Video_v1`) paired with a clean-room Apache-2.0 DirectShow Virtual Camera source filter (`openmix_vcam.dll`, bundled in the Windows release ZIP) supporting one-click per-user `HKCU` registration without Administrator elevation, plus a crisp standby slate when inactive.
  - **Linux:** Native `v4l2loopback` output device enumeration and format-negotiated frame output (`/dev/video*` with `V4L2_CAP_VIDEO_OUTPUT`).
  - **HTTP MJPEG Preview Bridge & Control:** Authenticated live MJPEG preview stream (`GET /api/v1/outputs/virtual-camera/stream.mjpeg`), JSON v1 configuration/status endpoints, `Start`/`Stop`/`ToggleVirtualCamera` shortcuts, top-bar Web Controller Virtual Cam pill, and upgraded Desktop Output Settings panel.
- **Web Browser Input with Transparent Alpha (`openmix-core`, `openmix-video`, `openmix-compositor`, `openmix-api`, `openmix-ui` — `#11`):**
  - First-class `InputKind::WebBrowser` driving local Chromium/Edge/Chrome over the Chrome DevTools Protocol (CDP) in isolated per-session temporary profiles with zero bundled proprietary browser binaries and zero-orphan teardown.
  - True 32-bit transparent alpha rendering (`Rgba8`, `AlphaMode::Straight`) composited cleanly over live video, configurable resolution/FPS, custom CSS injection, live URL navigation/reload, strict URL scheme policy (blocking `file://`, `javascript:`, `chrome://`, `edge://`), `refresh_on_program` and `shutdown_when_not_visible` lifecycle controls, interactive mouse/scroll/keyboard forwarding, and zero-copy Desktop Browser preview modal.
- **PTZ Camera Control (`openmix-core`, `openmix-video`, `openmix-api`, `openmix-ui` — `#12`):**
  - Per-input Pan/Tilt/Zoom/Focus control supporting **Sony VISCA-over-IP** (UDP & TCP 8-byte framed), **Raw VISCA-over-UDP**, **ONVIF Profile S/T SOAP 1.2** (with WS-UsernameToken SHA-1 digest auth and **WS-Discovery** LAN camera scanner), and **Virtual PTZ** smooth interpolation.
  - Up to 16 named presets per camera, redacted credential handling across `Debug`/API/snapshots, 18 `PTZ*` shortcut functions, `/api/v1/ptz/*` REST endpoints, bilingual (`EN`/`PT-BR`) mobile Web Controller **PTZ** tab with touch press-and-hold D-pad under strict SHA-256 CSP, and a dedicated Desktop **PTZ Controller** modal.
- **Optional Network & Hardware Media Plugins (`openmix-video`, `openmix-api`, `openmix-ui`, `docs/plugin-sdk/` — `#13`):**
  - Clean-room Apache-2.0 **OpenMix Media Plugin C ABI v1** (`docs/plugin-sdk/openmix_plugin_v1.h`, compilable `example.c`, and `docs/PLUGIN_DEVELOPMENT.md`) for optional third-party NDI, SDI, and capture-hardware plugins without bundling proprietary SDKs.
  - Safe dynamic `.dll`/`.so` plugin loader with canonical path validation, ABI version/size verification, source discovery, video/audio ingest, external output sink support, Preview/Program Tally forwarding, built-in `LoopbackMediaPlugin`, `/api/v1/plugins` endpoints, and Desktop `Settings -> Plugins` manager.
- **Per-Application Audio Capture (`openmix-core`, `openmix-audio`, `openmix-api`, `openmix-ui`, `openmix-app` — `#14`):**
  - **Windows 10 20H1+ / Windows 11:** Native **WASAPI Process Loopback** (`ActivateAudioInterfaceAsync` with `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`) supporting include-tree or exclude-tree capture, active audio-session app enumeration, automatic PID rediscovery on app restart, and lock-free zero-allocation RT mixer ingest.
  - **Linux:** Native **PipeWire** per-application node discovery (`pw-dump`) and isolated stereo `f32` capture (`pw-record --target <serial>`) with clocked-silence standby fallback.
  - Integrated into `+ Add Input -> Audio Input` and `GET /api/v1/audio/applications`.

## [0.5.1] - 2026-12-14

### Fixed & Improved

- **High-Throughput 4-Camera Replay Capture (`openmix-video`):** Replaced full-frame intermediate copies and generic `imageops::thumbnail` downscaling with reusable per-worker scratch buffers and single-pass strided direct-to-RGB8 sampling across `Rgba8`, `Bgra8`, and all five YUV capture formats (`~0.87 ms` median 1080p→720p sampling vs `~55 ms` previously), dramatically cutting capture drops under simultaneous 4-camera 1080p60 recording.
- **Accurate Rolling Window Telemetry with Pinned Events (`openmix-core`, `openmix-video`, `openmix-api`, `openmix-ui`):** Added `rolling_start_ms` / `rolling_duration_ms()` on `ReplayRuntimeStatus` so the Desktop Replay gauge, live scrub bar, legacy XML `<replay bufferMs>`, and mobile Web Controller accurately track the contiguous rolling window (`<= buffer_seconds`) even while older marked highlights remain pinned, playable, editable, and exportable.

## [0.5.0] - 2026-12-14

**Instant Replay & Multi-Camera Rolling Buffer** (Issue `#8`).

### Added

- **Synchronized 4-Camera Rolling Buffer (`openmix-core`, `openmix-video`):**
  - First-class `InputKind::Replay` channels (`Replay A` and `Replay B`) backed by up to 4 synchronized studio camera lanes on the rational `MasterClock` timeline, persisted backward-compatibly in `.omx` presets (`schema_version = 1`).
  - Dual rolling storage backends: bounded **RAM** ring buffer (`max_memory_mb` + `buffer_seconds`) and segmented **Disk** `.omxr` store (5-second rotating segments with `O(log N)` binary-search random seek, `fs2` free-disk floor protection, and automatic shutdown cleanup).
  - Non-blocking per-camera JPEG encode workers (`Native` / `720p` / `540p`, zero `FrameBufferPool` slab retention) and automatic **event pinning** so rolling eviction never destroys saved highlights.
  - Multi-consumer `InputAudioRelay` allowing **ISO Recorder** and **Instant Replay** to simultaneously tap 48 kHz stereo PCM from the same camera inputs without sample starvation.
- **Slow-Motion Playback, Highlight Banks, Stingers & Clip Export (`openmix-core`, `openmix-video`):**
  - Variable slow-motion playback (`0.10x`–`1.00x`, presets `0.25x`/`0.50x`/`0.75x`/`1.00x`) with linear frame-blending (`Blend` / `Nearest`), 2-frame decode caching, frame-accurate `-1f`/`+1f` stepping, instant mid-playback camera-angle switching (`Cam 1`–`Cam 4`), live-follow mode, and selectable audio modes (`MuteInSlowMo`, `TimeScaled`, `Muted`).
  - Eight highlight banks (`B1`–`B8`), `Mark In`/`Mark Out`, instant `-5s`/`-10s`/`-20s` quick marks, inline clip trimming, sequential highlight playlist playback, configurable Transition In/Out (including `Stinger 1`–`4`), and automatic return to the live Program input on completion.
  - Background FFmpeg clip export (`MP4` / `MKV` / `MOV`) with strict path-traversal and directory-sandbox enforcement.
- **Replay Control API, Mobile Web Controller & Desktop UI (`openmix-api`, `openmix-compositor`, `openmix-ui`, `openmix-app`):**
  - 27 `Category::Replay` shortcut functions, 10 native REST endpoints under `/api/v1/replay/*`, live WebSocket replay state frames, legacy XML `<replay>` telemetry, and a bilingual (`EN`/`PT-BR`) **Replay** tab in the mobile Web Controller (`/controller`) under strict SHA-256 CSP.
  - Zero-copy full-resolution GPU preview (`SurfaceTarget::Input`) for Replay inputs in `openmix-compositor`.
  - Dedicated Desktop **Replay Controller** modal (accessible from Top Bar, Footer status pill, and Input Rack) with live GPU monitor, interactive scrub timeline, 4 clickable live camera angle tiles, transport/speed/mark deck, highlight banks, setup drawer, and native folder/export dialogs.

## [0.4.1] - 2026-12-14

### Fixed

- **Animated Title Motion Alignment (`openmix-video`):** Locked spatial intro/outro motion (`SlideUp`, `SlideDown`, `SlideLeft`, `SlideRight`, `ScalePop`, `WipeLeft`, `WipeRight`) uniformly across the entire SVG graphic so background shapes and staggered text (`data-openmix-delay-ms`) never drift out of alignment during transitions; per-element delays now animate smoothly in opacity inside their aligned containers.
- **Title Editor Safe Margins Labels (`openmix-ui`):** Centered the `90% Action` and `80% Title` guide badges along the top edge of their dashed frames so they no longer overlap the default top-left `Scoreboard` template in the editor preview.

## [0.4.0] - 2026-12-14

**Animated Titles, Graphics & Live Data Sources** (Issue `#7`).

### Added

- **Animated Broadcast Titles & Lower Thirds (`openmix-core`, `openmix-video`):**
  - Six original Apache-2.0 vector SVG templates (`Lower Third Clean`, `Lower Third Accent`, `Scoreboard`, `Breaking Ticker`, `Corner Bug`, `Full Slate`) plus custom `.svg` template loading with sandboxed local image resolution and dynamic field discovery.
  - Pure-Rust animation engine supporting 9 intro/outro motion modes (`None`, `Fade`, `SlideLeft/Right/Up/Down`, `ScalePop`, `WipeLeft/Right`), 4 easing curves, per-element stagger delays, continuous scrolling news ticker (`data-openmix-ticker`), live UTC clock/date macros, typography/position overrides, per-field visibility toggles, `PauseRender`/`ResumeRender`, zero-waste idle frame caching, and automatic intro/outro sync on Overlay and Program transitions.
- **Live Data Sources & Dynamic Field Bindings (`openmix-core`, `openmix-video`, `openmix-app`):**
  - Live feeds backed by local JSON files, RFC-4180 CSV/TSV tables (with row stepping), HTTP JSON polling (with bounded streaming and cross-origin header protection), and WebSocket JSON streams (with exponential-backoff reconnect).
  - Bind any Title text, color, or image field to JSON paths or CSV columns with format templates and fallbacks, persisted backward-compatibly in `.omx` presets (`schema_version = 1`) with automatic credential redaction in API/Debug output.
- **Built-in Title Editor, Data Sources UI & Control API (`openmix-ui`, `openmix-compositor`, `openmix-api`):**
  - In-app **Title Editor** with live full-resolution GPU preview (`SurfaceTarget::Input`), toggleable **Broadcast Safe Margins** (90% Action Safe / 80% Title Safe), live field editing and inline data binding, animation transport controls, and typography/motion tuning.
  - In-app **Data Sources Manager** for JSON/CSV/HTTP/WebSocket feeds with live health badges, row stepper, and parsed-field inspector.
  - JSON v1 endpoints under `/api/v1/titles/*`, `/api/v1/data-sources/*`, and `/api/v1/data-bindings`, completed Title/Data shortcut functions (`SetTextVisible*`, `SetImageVisible*`, `PauseRender`, `ResumeRender`, `TitlePlayIntro/Outro`, `DataSource*`), and a new **Titles / Títulos** tab in the mobile Web Controller.

## [0.3.0] - 2026-12-11

### Added

- Operate the Studio from a phone or tablet at `/controller`. The English and Portuguese interface includes live tally, switching, overlays, audio levels and transport controls. Set `OPENMIX_API_TOKEN` to require a token.
- Route two independent GPU fullscreen outputs to connected displays. Choose Program, Preview, Multiview, Mix 2–4 or an individual input.
- Capture displays and windows through native Windows APIs or the Linux ScreenCast portal and PipeWire. The Add Input dialog exposes available sources and camera modes, and the rack shows capture health.

## [0.2.1] - 2026-12-10

### Fixed

- The desktop Studio copies guest invites to the system clipboard from both the input card and Call Manager.
- The browser guest page negotiates outbound camera and microphone tracks with the Studio. Self-hosted operators should update the call server along with the Studio to receive the guest-page fix.

## [0.2.0] - 2026-12-10

**OpenMix Call — Self-Hosted Remote WebRTC Guests & Real-Time Automatic Mix-Minus** (Issue `#6`).

### Added

- **Self-Hosted Call Server & Browser Guest Web App (`openmix-call-server`, `deploy/openmix-call/`):**
  - Pure-Rust (`#![forbid(unsafe_code)]`) signaling server with constant-time Bearer authentication (`subtle`), revocable 128-bit per-guest invite tokens, first-frame WebSocket auth (zero tokens in URL query strings), and ephemeral HMAC-SHA1 TURN credentials (`draft-uberti-behave-turn-rest`).
  - Embedded zero-install bilingual (EN/PT-BR) Browser Guest Web App with hash-pinned CSP, camera/mic/speaker selectors, live audio level bar, full-viewport Program return video, live **Preview (green) / Program (red) Tally border**, Director Cue banner, and `getStats()` connection quality telemetry.
  - Ready-to-deploy `deploy/openmix-call/` Docker Compose stack bundling `openmix-call-server` (loopback-only HTTP) + hardened `coturn` STUN/TURN relay (`use-auth-secret`, private/loopback `denied-peer-ip` SSRF protections).
- **Real-Time Lock-Free Automatic Mix-Minus Audio (`openmix-audio`):**
  - Up to 16 simultaneous lock-free, zero-allocation Mix-Minus bus taps (`AudioController::attach_mix_minus_tap`) on the real-time audio thread.
  - Exact mathematical caller cancellation (`< -120 dBFS`) across both direct `Master`/`BusA–G` routes and sub-bus (`BusA–G -> Master`) routing, verified with `(0, 0)` RT heap allocations.
- **Native Pure-Rust WebRTC Media Engine (`openmix-video`):**
  - Built-in pure-Rust WebRTC peer stack (`webrtc` + pure-Rust `mousiki` 48 kHz Opus codec + Rustls WSS/HTTPS — zero OpenSSL or C++ `libwebrtc` dependencies).
  - RFC 6184 H.264 RTP depacketizer + low-latency FFmpeg guest video decoding and shared single-encode `CallReturnEncoder` fan-out (`360p30` / `540p30` / `720p30`) with RTCP PLI/FIR keyframe handling.
  - Live Preview/Program Tally forwarding, per-caller RTT/jitter/loss/bitrate telemetry, optional `relay_only` TURN IP-privacy mode, and live return-audio switching (`MixMinus` / `Bus` / `Muted`).
- **Call Control API & Studio UI (`openmix-core`, `openmix-api`, `openmix-ui`, `openmix-app`):**
  - First-class `InputKind::Call` input with ephemeral runtime status (never serialized to `.omx` presets; invite links and API keys redacted in `Debug`).
  - REST endpoints under `/api/v1/calls*` (create/list calls, configure runtime server credentials, update return video/audio/preset/relay, rotate invites, kick guest, send director cue).
  - **Add Input -> OpenMix Call** dialog, vector-painted live status dots & telemetry on Call cards, **1-click `Copy Link`** button, and **Call Manager** modal.
  - Runtime `--call-server-url` (`OPENMIX_CALL_SERVER_URL`) and environment-only `OPENMIX_CALL_API_KEY` support in headless and desktop modes.

### Verified

- **Full Cross-Platform CI (`windows-latest` + `ubuntu-latest`):** `cargo fmt`, workspace & feature-gate Clippy (`-D warnings`), and full test suite including real bidirectional WebRTC H.264 + Opus + Tally + Invite-Rotation loopback tests.
- **Live Self-Hosted VPS End-to-End Homologation:** Verified `openmix.exe --headless` connecting over HTTPS/WSS to a live `openmix-call-server` + `coturn` deployment, minting revocable guest links, delivering ephemeral STUN/TURN credentials, and enforcing HTTP `401` immediately upon invite rotation.

## [0.1.1] - 2026-12-09

Stability, multi-monitor capture, and desktop UI polish patch following extended 20-minute external soak testing.

### Fixed & Improved

- **Windows Multi-Monitor Screen Capture (`openmix-video`):** Added `ddagrab` (DXGI Desktop Duplication) support for secondary monitors (`Display(0, 1, 2...)`) on Windows, with automatic fallback to `gdigrab` for primary desktop and window capture.
- **DirectShow Device Enumeration (`openmix-video`):** Raised Windows DirectShow device probe timeout from `300 ms` to `2000 ms` to prevent cold-start truncation.
- **Desktop UI Controls & Stream Status Indicators (`openmix-ui`):** Eliminated all missing-glyph boxes (`[]`) across deck controls, media transport, and mixer buses by switching to universally supported ASCII labels (`Cfg`, `v`, `>`, `||`, `Loop`, `Rst`, `>M`, `Audio`) and crisp vector-painted stream health dots, backed by a font-coverage unit test.
- **Documentation & Showcase:** Added [ROADMAP.md](ROADMAP.md), [CONTRIBUTING.md](CONTRIBUTING.md), updated 1920×1080 showcase screenshots under `docs/assets/`, and published 20-minute external VPS MediaMTX SRT soak metrics in [README.md](README.md) (`+55 ms` over 20 min, `0.91 s` reconnect recovery, `6.35%` avg CPU, flat `375.9–377.4 MiB` RSS).

## [0.1.0] - 2026-12-09

First public release of **OpenMix**, an open-source (Apache-2.0), clean-room live broadcast production studio written in Rust.

### Highlights

- **Core Studio Engine (`openmix-core`):** Authoritative Preview/Program switching, Mix 2–4, 4 overlay channels, 19 transitions, T-Bar control, Stingers, 10-layer MultiView compositions, recursive Audio-Follows-Video (AFV), and deterministic JSON/TOML presets.
- **GPU Compositor (`openmix-compositor`):** `wgpu` rendering pipeline with clean-room WGSL shaders, 7 pixel formats (`Rgba8` through `P010Le`), BT.601/709/2020 colorimetry, chroma/luma keying, 3-way color grading, 8 Multiview HUD layouts, zero-copy UI texture sharing, and GPU NV12 readback.
- **Video I/O, Recording & Streaming (`openmix-video`):** Rational `MasterClock`, CFR frame pacing with 120-step stall catch-up, FFmpeg-backed media ingest with seamless native `-stream_loop -1` MP4 looping, hardware encoder probing/fallback (NVENC/QSV/AMF/VAAPI/software), 3-channel RTMP/SRT streaming, crash-safe MKV/fMP4/MOV recording, and multi-input ISO Recorder.
- **Real-Time Audio Mixer (`openmix-audio`):** Lock-free real-time graph with Master, Buses A–G, and Headphones (PFL/AFL), quartic faders, 0–500 ms input delay, 16×18 channel matrix, HPF, 5-band RBJ EQ, noise gate, soft-knee compressor, 4× true-peak limiter, EBU R128 LUFS metering, and WASAPI/CPAL/null audio backends.
- **Remote Control & Automation (`openmix-api`):** HTTP/XML and JSON v1 endpoints, TCP tally/activator/command server (`:8099`), WebSocket snapshot/event stream (`/api/v1/ws`), shortcuts, triggers, MIDI/OSC, constant-time authentication, and preset path sandboxing.
- **Desktop & Headless Studio (`openmix-ui`, `openmix-app`):** Single `openmix` binary running either the dark broadcast desktop UI or `--headless` server mode.

### Verified 1080p60 NVENC QA Benchmarks (Windows 11, RTX 3080)

- **CFR Mixed Load (3 min, MKV + live SRT + looping MP4 + 60 Cut/Fade switches):** REC `180.216 s` → MKV `180.221 s` (`+5 ms`), SRT `180.055 s`, max per-track delta `0.183 s`, resident RAM flat at `364–367 MiB` (peak `393.6 MiB`), 100% clean decode.
- **ISO Recorder (3 simultaneous inputs, 30 s):** Counter `30.133 s` → all 3 MKVs declare `30.155 s`, max video/audio track delta `0.032 s`, native source geometry preserved.
- **A/V Lip-Sync (90 s clapper test):** MKV `90.138 s`, `90 / 90` flashes paired (`100%`), median offset `−18.00 ms` start vs `−18.00 ms` end (`0.00 ms` delta, `−0.33 ms` linear trend over 90 s).
- **Native MP4 Loop & Desktop UI:** 3 consecutive loops with zero freezes `>= 0.25 s`, clean `Loop = Off` completion, T-Bar mouse partial reversal (`0% → 74% → 30% → 0%`) and commit (`0% → 100%`), clean exit with zero orphaned FFmpeg processes.

### Runtime Prerequisites

- A `wgpu`-compatible GPU adapter (Direct3D 12 / Vulkan / Metal).
- `ffmpeg` and `ffprobe` available on `PATH` for media file playback, recording, ISO capture, and RTMP/SRT streaming.
