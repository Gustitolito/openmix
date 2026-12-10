# Changelog

All notable changes to OpenMix are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
