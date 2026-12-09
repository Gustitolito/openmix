# OpenMix Roadmap

This document tracks OpenMix's engineering milestones from **`v0.1.0`** through **`v1.0.0`**. It is kept in sync with [GitHub Milestones](https://github.com/Gustitolito/openmix/milestones) and [GitHub Issues](https://github.com/Gustitolito/openmix/issues).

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

## Next — `v0.1.x` (Field & Long-Duration Soak Hardening)

- [ ] **30–60 min Soak Testing:** Extended 1080p60 NVENC recording + live RTMP/SRT streaming to external media servers (e.g. MediaMTX), including network drop/reconnect recovery.
- [ ] **Real Hardware Capture Verification:** Field testing with physical USB/HDMI cameras, secondary monitor desktop capture, and device hot-plug resilience.
- [ ] **Showcase Media & Docs:** Real studio screenshots and quick walkthroughs for contributors and operators.

---

## `v0.2.0` — Native Capture, Fullscreen Output & Web Controller

- [ ] **Low-Latency Native Screen & Window Capture:** Direct Windows Graphics Capture (WGC) / DXGI Desktop Duplication and Linux PipeWire/XDG Portal capture at 60 fps with minimal CPU copy overhead.
- [ ] **Physical Camera & HDMI Capture Polish:** Verified DirectShow / MediaFoundation (Windows) and V4L2 (Linux) capture device selection, resolution/fps negotiation, and automatic reconnect UI indicators.
- [ ] **Dedicated Fullscreen Output (2nd Monitor):** Hardware-accelerated borderless fullscreen window routing Program, Preview, Multiview, or Mix 2–4 to any secondary display.
- [ ] **Built-in Web Controller:** Responsive mobile/tablet web UI served directly by `openmix-api` for live switching, overlay toggling, audio faders, and tally over LAN.

---

## `v0.3.0` — OpenMix Call (Self-Hosted Remote Guests)

- [ ] **Self-Hosted WebRTC Signaling & Media Relay:** Lightweight open-source Docker stack (deployable on any VPS with HTTPS/TLS) allowing remote guests to join via a browser link with no client install.
- [ ] **Native Call Inputs in OpenMix:** Add remote guest channels directly to the Input Rack with per-caller status, bitrate/jitter telemetry, and automatic reconnect.
- [ ] **Automatic Mix-Minus Audio Routing:** Dedicated return video (Program/Mix) and per-caller mix-minus audio bus routing so guests hear everyone except themselves.

---

## `v0.4.0` — Animated Titles, Graphics & Live Data Sources

- [ ] **Animated Titles & Lower Thirds:** Rich graphics templates (SVG/vector animations and optional HTML/browser-based overlays) with intro/outro animations.
- [ ] **Live Data Sources:** Bind title fields dynamically to JSON, CSV, local files, or HTTP/WebSocket feeds (scoreboards, tickers, live stats).
- [ ] **Built-in Title Editor:** In-app visual editor for text, typography, safe margins, and live field updates.

---

## `v0.5.0` — Instant Replay & Multi-Camera Buffer

- [ ] **Multi-Camera Rolling Disk/RAM Buffer:** Continuous synchronized capture of up to 4 inputs for instant playback.
- [ ] **Replay Events & Slow Motion:** Mark In/Out hotkeys, variable speed playback (`0.25x`–`1.0x`), replay playlists/highlights, and stinger transitions in/out of replay.

---

## `v0.6.0` — Ecosystem, Virtual Camera & Hardware Control

- [ ] **Virtual Camera Output:** Native virtual webcam sink for Zoom, Teams, Meet, and conferencing apps.
- [ ] **Web Browser Input:** Render live web pages (overlays, alerts, dashboards) as studio inputs with transparent alpha.
- [ ] **PTZ Camera Control:** VISCA-over-IP and ONVIF pan/tilt/zoom presets and smooth recalls.
- [ ] **Optional Network Media Plugins:** Clean plugin integration for NDI and external SDI/capture hardware SDKs.
- [ ] **Per-Application Audio Capture:** Capture isolated desktop application audio on Windows (WASAPI process loopback) and Linux (PipeWire).

---

## `v1.0.0` — Production Broadcast Milestone

- [ ] **4+ Hour Continuous Soak Certification:** Verified multi-hour stability under simultaneous 1080p60/4K60 switching, recording, ISO capture, streaming, and remote guests.
- [ ] **Frozen Preset & API v1 Contracts:** Backward-compatible preset migrations and versioned HTTP/TCP/WebSocket guarantees.
- [ ] **Native Installers & macOS Support:** Windows installer (`.msi` / `winget`), Linux packages (AppImage/Flatpak/deb), and macOS Apple Silicon (Metal + CoreAudio) release artifacts.

---

Want to help build one of these milestones? Check [CONTRIBUTING.md](CONTRIBUTING.md) and pick an open issue on [GitHub Issues](https://github.com/Gustitolito/openmix/issues)!
