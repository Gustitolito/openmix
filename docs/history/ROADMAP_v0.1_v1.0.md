# OpenMix Roadmap — Era 1 Archive (`v0.1.0` – `v1.0.0`)

> **Archived Historical Roadmap:** All milestones from **`v0.1.0`** through **`v1.0.0`** are shipped and certified. For the active post-`v1.0.0` Cycle 2 roadmap (`v1.1.0` → `v1.6.0`), see [ROADMAP.md](../../ROADMAP.md). For full release history, see [CHANGELOG.md](../../CHANGELOG.md).

This document preserves OpenMix's Era 1 engineering milestones from **`v0.1.0`** through **`v1.0.0`**. It corresponds to closed [GitHub Milestones](https://github.com/Gustitolito/openmix/milestones?state=closed) and [GitHub Issues](https://github.com/Gustitolito/openmix/issues?q=is%3Aissue+is%3Aclosed).

OpenMix follows [Semantic Versioning](https://semver.org/):
- **Patch (`v0.1.x`)** — Stability, hardware compatibility, and performance fixes discovered in soak and field testing.
- **Minor (`v0.x.0`)** — Major studio feature milestones listed below.
- **Major (`v1.0.0`)** — Feature-complete broadcast studio with frozen preset/API schemas, multi-hour soak certification, and native installers.

---

## Shipped — `v0.1.0` (Core Studio & Broadcast Engine)

- [x] **Core State & Switching (`openmix-core`):** Preview/Program, Mix 2–4, 4 Overlays, 19 transitions, T-Bar, Stingers, 10-layer MultiView/PiP, recursive AFV, JSON/TOML presets.
- [x] **GPU Compositor (`openmix-compositor`):** `wgpu` pipeline, 7 pixel formats (`Rgba8`–`P010Le`), BT.601/709/2020, Chroma/Luma Key, 3-way color grading, 8 Multiview HUD layouts, GPU NV12 readback, zero-copy UI texture sharing.
- [x] **Video I/O, Recording & Streaming (`openmix-video`):** Rational `MasterClock`, CFR pacing with 120-step catch-up, native `-stream_loop -1` MP4 looping, HW encoder probe/fallback (NVENC/QSV/AMF/VAAPI/Software), 3-channel RTMP/SRT streaming, MKV/fMP4/MOV recording, multi-input ISO Recorder.
- [x] **Real-Time Audio Mixer (`openmix-audio`):** Lock-free audio graph, Master + Buses A–G + Headphones (PFL/AFL), quartic faders, 0–500 ms input delay, 16×18 matrix, HPF, 5-band RBJ EQ, Noise Gate, Soft-Knee Compressor, 4× True-Peak Limiter, EBU R128 LUFS, WASAPI/CPAL/null backends.
- [x] **Control & Automation (`openmix-api`):** HTTP/XML, JSON v1, TCP Tally/Activators (`:8099`), WebSocket (`/api/v1/ws`), Shortcuts/Triggers, MIDI/OSC, constant-time auth, preset path sandbox.
- [x] **Desktop & Headless Runtime (`openmix-ui`, `openmix-app`):** Single `openmix` binary for desktop UI and `--headless` server mode; automated Windows/Linux GitHub Releases.

---

## Shipped — `v0.1.1` (Field Soak Hardening & Multi-Monitor Capture)

- [x] **20-Min External VPS Soak Verification:** Verified 1080p60 NVENC MKV recording + remote MediaMTX SRT streaming (`+55 ms` drift over 20 min, `0.91 s` reconnect recovery, flat `376 MiB` RAM, `6.35%` avg CPU).
- [x] **Multi-Monitor Capture & UI Polish:** Windows `ddagrab` secondary monitor capture, 2s DirectShow probe timeout, crisp vector-painted stream status dots, and showcase screenshots in `README.md`.

---

## Shipped — `v0.2.0` — OpenMix Call (Self-Hosted Remote Guests)

- [x] **Self-Hosted WebRTC Signaling, Guest Web App & TURN Stack (`openmix-call-server`):** Lightweight Apache-2.0 Rust signaling server + embedded zero-install browser guest UI + Docker Compose (`coturn` with ephemeral HMAC credentials) deployable on any VPS behind HTTPS (`deploy/openmix-call/`).
- [x] **Native Call Inputs in OpenMix (`openmix-core`, `openmix-video`, `openmix-ui`, `openmix-api`):** Add remote guest channels directly to the Input Rack with one-click copyable invite links, token rotation, live Preview/Program Tally sent to guests, per-caller RTT/jitter/loss/bitrate telemetry, and automatic reconnect.
- [x] **Automatic Lock-Free Mix-Minus Audio Routing (`openmix-audio`):** Dedicated return video (Program/Preview/Mix with single-encode fan-out) and real-time zero-allocation per-caller Mix-Minus audio taps (`Master` or `Bus A–G` minus caller's own voice, `< -120 dBFS` cancellation) so guests hear everyone except themselves with zero echo.

---

## Shipped — `v0.2.1` — OpenMix Call field fixes

- [x] Copy guest invitations to the operating system clipboard and receive camera and microphone tracks from Chromium guests.

---

## Shipped — `v0.3.0` — Native Capture, Fullscreen Output & Web Controller

- [x] **Low-Latency Native Screen & Window Capture:** Direct Windows Graphics Capture (WGC) / DXGI Desktop Duplication and Linux PipeWire/XDG Portal capture with pooled BGRA frames and production-rate pacing.
- [x] **Physical Camera & HDMI Capture Polish:** DirectShow / MediaFoundation (Windows) and V4L2 (Linux) capture device selection, resolution/fps negotiation, and automatic reconnect UI indicators.
- [x] **Dedicated Fullscreen Output (2nd Monitor):** Hardware-accelerated borderless fullscreen window routing Program, Preview, Multiview, or Mix 2–4 to any secondary display.
- [x] **Built-in Web Controller:** Responsive mobile/tablet web UI served directly by `openmix-api` for live switching, overlay toggling, audio faders, and tally over LAN.

---

## Shipped — `v0.4.0` — Animated Titles, Graphics & Live Data Sources

- [x] **Animated Titles & Lower Thirds:** Six original Apache-2.0 SVG templates + custom `.svg` loading with intro/outro animations, scrolling news ticker, live clock/date macros, typography overrides, and automatic on-air overlay sync.
- [x] **Live Data Sources:** Dynamic field bindings driven by local JSON/CSV files, HTTP JSON polling, and WebSocket JSON feeds with row stepping and redacted credential storage.
- [x] **Built-in Title Editor:** In-app visual editor with live GPU preview, toggleable 90%/80% Broadcast Safe Margins, inline data binding, typography/motion controls, and a Data Sources manager.

---

## Shipped — `v0.4.1` — Animated Title Motion Alignment Fix

- [x] Keep staggered animated title elements (`data-openmix-delay-ms`) spatially locked to their background geometry across all slide, scale, and wipe transitions, and center Title Editor Safe Margin guide badges clear of top-left templates.

---

## Shipped — `v0.5.1` — Instant Replay Throughput & Rolling Window Polish

- [x] Direct strided RGB8 multi-camera capture downscaling with reusable per-worker buffers to dramatically reduce dropped frames under 4-camera 1080p60 capture, plus dedicated contiguous rolling-window telemetry (`rolling_start_ms`) independent of older pinned highlights.

---

## Shipped — `v0.5.0` — Instant Replay & Multi-Camera Buffer

- [x] **Multi-Camera Rolling Disk/RAM Buffer:** Continuous synchronized capture of up to 4 inputs into bounded RAM or segmented `.omxr` disk buffers with event pinning and multi-consumer audio tapping.
- [x] **Replay Events & Slow Motion:** Mark In/Out and quick-mark (`-5s`/`-10s`/`-20s`) hotkeys, variable speed playback (`0.10x`–`1.00x`) with frame blending, instant camera angle switching, 8 highlight banks/playlists, Stinger transitions in/out with auto-return to live, MP4/MKV/MOV clip export, Web Controller Replay tab, and Desktop Replay Controller UI.

---

## Shipped — `v0.6.1` — Desktop PTZ D-Pad Telemetry & HTML Data-URL Polish

- [x] Upgraded Desktop PTZ Controller direction/zoom/focus buttons (`Sense::click_and_drag()` with `160 ms` minimum tap nudge + continuous hold) with live Pan/Tilt/Zoom/Preset telemetry, automatic `#` escaping for non-base64 `data:text/html,...` browser URLs, and clean password `autocomplete` in the mobile Web Controller.

---

## Shipped — `v0.6.0` — Ecosystem, Virtual Camera & Hardware Control

- [x] **Virtual Camera Output:** Native virtual webcam sink (`openmix_vcam.dll` DirectShow filter with per-user HKCU registration on Windows, `v4l2loopback` on Linux, lock-free Shared Memory ring, and HTTP MJPEG preview bridge) for Zoom, Teams, Meet, and conferencing apps.
- [x] **Web Browser Input:** Live HTML5/CSS3/JS pages (overlays, alerts, dashboards) rendered via local Chromium/Edge CDP with true 32-bit transparent alpha, custom CSS, lifecycle suspension, and interactive mouse/keyboard forwarding.
- [x] **PTZ Camera Control:** VISCA-over-IP (UDP/TCP/Raw), ONVIF SOAP 1.2 + WS-Discovery, and Virtual PTZ with up to 16 named presets, Desktop PTZ Controller, shortcuts, and mobile Web Controller PTZ tab.
- [x] **Optional Network Media Plugins:** Versioned clean-room C ABI v1 (`openmix_plugin_v1.h`), safe dynamic `.dll`/`.so` loader, source discovery, external sinks, and Tally forwarding for optional NDI and external SDI/capture hardware plugins.
- [x] **Per-Application Audio Capture:** Isolated desktop application audio capture on Windows (WASAPI process loopback) and Linux (PipeWire) with active app discovery and automatic PID rediscovery.

---

## Shipped — `v1.0.0` — Production Broadcast Milestone

- [x] **4+ Hour Continuous Soak Certification:** Verified `14,460 s` (4h 01m) continuous RTX 3080 broadcast soak (`1080p60` switching, NVENC MKV + 2× ISO recording at `60.000 fps` with `21.0 ms` A/V delta and `0` decode errors, SRT egress + mid-soak reconnect, 4-cam `.omxr` Instant Replay, live animated scoreboard data, Virtual Camera, OpenMix Call, `5.57 MiB/hr` post-warmup Private WS slope, clean exit `0`, `0` orphans) plus `4K60` verification ([docs/SOAK_CERTIFICATION_v1.0.0.md](../SOAK_CERTIFICATION_v1.0.0.md)).
- [x] **Frozen Preset & API v1 Contracts:** Formalized `schema_version = 1` JSON/TOML preset persistence with deterministic migration pipeline, 8 golden backward-compatibility fixtures (`v0.1`–`v0.6`), JSON Schema (`docs/contracts/preset-v1.schema.json`), `GET /api/v1/version`, `GET /api/v1/diagnostics`, `X-OpenMix-Api-Version: 1` header, frozen wire docs (`docs/contracts/api-v1.md`), and full HTTP/XML/WebSocket/TCP contract tests.
- [x] **Native Installers, Bundled LGPL FFmpeg & macOS Apple Silicon Support:** Native Windows WiX `.msi` installer + `winget` manifests, Linux `.deb` + `AppImage` + multi-arch `Flatpak` manifest, and macOS Apple Silicon (`aarch64-apple-darwin`, Metal + CoreAudio + VideoToolbox + AVFoundation + `macos-15` CI) `.dmg` / `.tar.gz` bundles — all shipping pinned, checksum-verified LGPL FFmpeg & FFprobe in `ffmpeg/` with 100% LGPL encoder compatibility.

---

Want to see what comes next? Check the active [Cycle 2 Roadmap](../../ROADMAP.md), [CONTRIBUTING.md](../../CONTRIBUTING.md), and open issues on [GitHub Issues](https://github.com/Gustitolito/openmix/issues)!
