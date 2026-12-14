# OpenMix

[![CI](https://github.com/Gustitolito/openmix/actions/workflows/ci.yml/badge.svg)](https://github.com/Gustitolito/openmix/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Gustitolito/openmix?display_name=tag)](https://github.com/Gustitolito/openmix/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)

**OpenMix** is an open-source, clean-room live broadcast production studio written in Rust. It combines GPU video switching (`wgpu`), transitions and overlays, a lock-free multibus audio mixer, CFR recording and ISO capture, RTMP/SRT streaming, and broadcast remote control in a single binary that runs both as a desktop studio and in `--headless` server mode.

OpenMix is licensed under **Apache-2.0** and developed using a strict two-room clean-room process. See [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md).

**Download and install:** extract the Windows ZIP and open `openmix.exe`, or extract the Linux x86-64 tarball and run `./openmix`. Install FFmpeg for media and video calls. Both archives contain Studio and the optional Call Server. [Downloads](https://github.com/Gustitolito/openmix/releases/latest) · [Guia de instalação em português](INSTALAR.md)

![OpenMix Studio — Preview, Program with Overlay 1, Input Rack, and Multibus Audio Mixer](docs/assets/01-studio-main.png)

| Live T-Bar Transition (50% Fade) | Bus Audio DSP & Parametric Equalizer |
| :---: | :---: |
| ![OpenMix T-Bar Transition](docs/assets/02-tbar-transition.png) | ![OpenMix Audio Mixer DSP](docs/assets/03-audio-mixer-dsp.png) |

---

## Verified 1080p60 Broadcast Benchmarks (`v0.1.0`)

Measured on Windows 11 with NVIDIA RTX 3080 (`h264_nvenc` + AAC 48 kHz, 1920×1080 @ 60 fps):

| Scenario | Result | Measured Metrics |
| --- | --- | --- |
| **20-Min External Soak (MKV + Remote VPS MediaMTX SRT)** | **Pass** | REC `1,200.533 s` → MKV `1,200.588 s` (**+55 ms** over 20 min), 40 switches, **`0.91 s`** SRT reconnect recovery, **`6.35%`** avg CPU, flat RSS **`375.9–377.4 MiB`** (zero leak across 608 samples) |
| **CFR Mixed Load (3 min)** *(MKV + live SRT + looping MP4 + 60 Cut/Fade switches)* | **Pass** | REC `180.216 s` → MKV `180.221 s` (**+5 ms**), SRT `180.055 s`, max track delta `0.183 s`, flat RAM `364–367 MiB` (peak `393.6 MiB`) |
| **ISO Recorder (3 simultaneous inputs, 30 s)** | **Pass** | Counter `30.133 s` → all 3 MKVs `30.155 s`, max video/audio delta **`0.032 s`**, native source geometry preserved |
| **A/V Lip-Sync (90 s clapper test)** | **Pass** | MKV `90.138 s`, **`90 / 90` flashes paired (100%)**, `0.00 ms` start-to-end median delta, `−0.33 ms` linear trend over 90 s |
| **Native MP4 Loop & T-Bar UI** | **Pass** | 3 consecutive loops with zero pauses `>= 0.25 s`, mouse T-Bar partial reversal (`0% → 74% → 30% → 0%`) & commit, zero orphaned FFmpeg processes on exit |

---

## Feature Status (`v0.5.0` vs Roadmap to `v1.0.0`)

| Area | Shipped in `v0.5.0` | Planned ([ROADMAP.md](ROADMAP.md)) |
| --- | --- | --- |
| **Switching, Graphics & Compositor** | Preview/Program, Mix 2–4, 4 Overlays, 19 transitions, T-Bar, Stingers, 10-layer MultiView/PiP, Chroma/Luma Key, 3-way grading, 8 Multiview HUDs, GPU NV12 readback, two independently routed fullscreen outputs, animated SVG Titles/Lower Thirds, scrolling ticker, Live Data Sources (JSON/CSV/HTTP/WS), and built-in Title Editor with Safe Margins | Web Browser input (`v0.6`) |
| **Video I/O, Replay & Outputs** | **Instant Replay (4-camera synchronized RAM/Disk `.omxr` rolling buffer, dual A/B channels, `0.10x`–`1.00x` blended slow motion, 8 highlight banks, Stinger auto-return, MP4/MKV/MOV clip export)**, MKV/fMP4/MOV recording, 3-ch RTMP/SRT streaming, multi-input ISO Recorder, seamless `-stream_loop -1` MP4 playback, native Windows display/window capture, Linux portal/PipeWire and X11 capture, HW encoder probe/fallback | Virtual Camera (`v0.6`) |
| **Audio Mixer** | Lock-free Master + Buses A–G + Headphones (PFL/AFL), automatic lock-free Mix-Minus taps (up to 16 callers, `< -120 dBFS`), multi-consumer ISO + Replay audio taps, 5-band RBJ EQ, Gate, Compressor, 4× True-Peak Limiter, EBU R128 LUFS, AFV, 0–500 ms delay, WASAPI/CPAL/null | Per-application audio capture (`v0.6`) |
| **Remote Guests & Control** | **OpenMix Call** (self-hosted WebRTC guests + embedded browser UI + `coturn` Docker stack + live Tally + Mix-Minus), HTTP/XML, JSON v1 (`/api/v1/calls*`, `/api/v1/titles*`, `/api/v1/data-sources*`, `/api/v1/replay*`), TCP Tally/Activators (`:8099`), WebSocket (`/api/v1/ws`), Shortcuts/Triggers (including 27 Replay functions), MIDI/OSC, JSON/TOML presets, bilingual touch Web Controller with Switcher, Audio, Titles & Replay tabs | PTZ control (`v0.6`) |

See the full milestone plan in [ROADMAP.md](ROADMAP.md).

---

## Downloads & Releases

Prebuilt binaries for **Windows (`x86_64-pc-windows-msvc`)** and **Linux (`x86_64-unknown-linux-gnu`)** with `SHA256SUMS.txt` are published on the [GitHub Releases](https://github.com/Gustitolito/openmix/releases) page. See [CHANGELOG.md](CHANGELOG.md) for release notes.

**Runtime prerequisites:**
- A `wgpu`-compatible GPU adapter (Direct3D 12 / Vulkan / Metal).
- `ffmpeg` and `ffprobe` available on `PATH` for media ingest, recording, ISO capture, and RTMP/SRT streaming.

---

## Quick Start (From Source)

```sh
cargo run --release
cargo run -- --headless
```

The studio boots with SMPTE color bars on Program and an animated sweep test pattern with stereo clapper audio on Preview. Press `Ctrl+C` to stop headless mode. Windows uses WASAPI when available; pass `--audio-null` to keep the mixer and meters active without hardware audio output.

| Option | Purpose |
| --- | --- |
| `--headless` | Run the studio without a desktop window |
| `--http-bind <ADDR>` | HTTP and WebSocket listener (default `127.0.0.1:8088`) |
| `--tcp-bind <ADDR>` | TCP tally/command listener (default `127.0.0.1:8099`) |
| `--no-api` | Disable HTTP, WebSocket, and TCP listeners |
| `--preset <PATH>` | Boot from a saved JSON or TOML studio preset |
| `--preset-dir <PATH>` | Directory sandbox for API preset file operations |
| `--audio-null` | Use the wall-clock null audio driver |
| `--no-default-inputs` | Start with an empty input rack when no preset is supplied |
| `--call-server-url <URL>` | Default OpenMix Call signaling server URL (API key read from `OPENMIX_CALL_API_KEY`) |
| `--log-level <FILTER>` | Override `RUST_LOG` tracing filter |

For self-hosting remote WebRTC guests, see [deploy/openmix-call/README.md](deploy/openmix-call/README.md).

---

## Workspace Architecture

| Crate | Responsibility |
| --- | --- |
| `openmix-core` | Authoritative studio state, switching, tally, events, and presets |
| `openmix-api` | HTTP/XML, JSON v1, TCP tally, WebSocket control, and shortcut execution |
| `openmix-audio` | Real-time lock-free audio graph, Master and A–G buses, DSP, and metering |
| `openmix-compositor` | `wgpu` compositing, transitions, overlays, multiview, and GPU texture sharing |
| `openmix-video` | Media ingest, rational `MasterClock`, native WebRTC Call engine, recording, ISO capture, and streaming |
| `openmix-call-server` | Self-hosted WebRTC signaling server, ephemeral TURN auth, and embedded Browser Guest Web App |
| `openmix-ui` | Desktop Preview and Program monitors, input rack, mixer, and controls |
| `openmix-app` | The `openmix` binary and shared desktop/headless production runtime |

---

## Remote Control

Open `http://127.0.0.1:8088/controller` in a browser on the Studio machine. For a phone or tablet on the production LAN, set `OPENMIX_API_TOKEN` to a private token and start the Studio with `--http-bind <studio-lan-ip>:8088`. Open `http://<studio-lan-ip>:8088/controller` on the device and enter the token. LAN HTTP carries credentials in cleartext. Use a trusted production network or a TLS endpoint.

```sh
curl "http://127.0.0.1:8088/api/"
curl "http://127.0.0.1:8088/api/?Function=Cut"
curl "http://127.0.0.1:8088/api/?Function=OverlayInput1In&Input=1"
curl "http://127.0.0.1:8088/api/v1/state"
```

- **TCP Tally (`:8099`):** Connect and send `SUBSCRIBE TALLY\r\n` to receive live tally state changes after cuts and overlays (`TALLY\r\n` for a one-time query).
- **WebSocket (`ws://127.0.0.1:8088/api/v1/ws`):** Sends the initial studio snapshot on connect and accepts JSON commands:
  ```json
  {"type":"function","id":"cut-1","function":"Cut"}
  ```

See the full protocol specification in [docs/specs/02-api-control-shortcuts.md](docs/specs/02-api-control-shortcuts.md).

---

## Verification & Contributing

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Contributions are welcome! Read [CONTRIBUTING.md](CONTRIBUTING.md) and browse [GitHub Issues](https://github.com/Gustitolito/openmix/issues) or [ROADMAP.md](ROADMAP.md) to get started.
