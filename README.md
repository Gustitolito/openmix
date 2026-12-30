# OpenMix

[![CI](https://github.com/Gustitolito/openmix/actions/workflows/ci.yml/badge.svg)](https://github.com/Gustitolito/openmix/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Gustitolito/openmix?display_name=tag)](https://github.com/Gustitolito/openmix/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)

**OpenMix** is an open-source, clean-room live broadcast production studio written in Rust. It combines GPU video switching (`wgpu`), transitions and overlays, a lock-free multibus audio mixer, CFR recording and ISO capture, RTMP/SRT streaming, and broadcast remote control in a single binary that runs both as a desktop studio and in `--headless` server mode.

OpenMix is licensed under **Apache-2.0** and developed using a strict two-room clean-room process. See [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md).

**Download and install:** grab the native installer for your platform — Windows `.msi` (or portable `.zip`), Linux `.deb` / `AppImage` (or `.tar.gz`), or macOS Apple Silicon `.dmg` (or `.tar.gz`). Every package bundles **OpenMix Studio**, the optional **OpenMix Call Server**, and a checksum-verified **LGPL FFmpeg + FFprobe** build inside `ffmpeg/` so it works out of the box with no manual FFmpeg setup. [Downloads](https://github.com/Gustitolito/openmix/releases/latest) · [Guia de instalação em português](INSTALAR.md)

![OpenMix Studio — Preview, Program with Overlay 1, Input Rack, and Multibus Audio Mixer](docs/assets/01-studio-main.png)

| Live T-Bar Transition (50% Fade) | Bus Audio DSP & Parametric Equalizer |
| :---: | :---: |
| ![OpenMix T-Bar Transition](docs/assets/02-tbar-transition.png) | ![OpenMix Audio Mixer DSP](docs/assets/03-audio-mixer-dsp.png) |

---

## Operating a show with OpenMix 1.5

- **Multilingual & Safe Operations (`en`, `pt-BR`, `es`):** Choose a language in **Settings** on Desktop or in the Web Controller. Run **Preflight** before going live to catch missing media (with folder-match relinking), unavailable devices, or STT/plugin issues. Live output guards require explicit confirmation before stopping active streams, recordings, or Virtual Camera, and crash recovery restores sessions safely disarmed.
- **Show Automation & Speed:** Trim media non-destructively with Mark In/Out, skip segments, and cue points; drive live shows from the **Rundown** (`GO` / `HOLD` / `SKIP` / `Auto-Advance`) or **Bitfocus Companion** (`companion/`); undo/redo configuration edits safely (`Ctrl+Z` / `Ctrl+Y`) without disturbing on-air switching.
- **Dual-Canvas, OMT, Captions & Voice Auto-Switch:** Produce simultaneous `16:9` horizontal and `9:16` vertical (Reels/TikTok/Shorts) programs sharing GPU textures, exchange low-latency LAN video/audio/tally over native **OMT**, deliver GPU **Open Captions** + embedded **CEA-608/708 Closed Captions** + `.vtt`/`.srt` sidecars (via Live-Text or local loopback STT), and let **Voice-Activity Auto-Switching** cut podcasts/panels automatically with instant manual operator override.
- **Opt-In Updates:** Enable optional GitHub release checks in **About** (off by default and strictly suppressed while outputs are active).

## Verified Broadcast Certification & Benchmarks (`v1.0.0`)

Measured on Windows 11 with NVIDIA RTX 3080 (`h264_nvenc` + AAC 48 kHz, Direct3D 12):

| Scenario | Result | Measured Metrics |
| --- | --- | --- |
| **4+ Hour Continuous Certification Soak (`v1.0.0`, 1080p60)** *(Program MKV + 2× ISO MKV + SRT egress & reconnect + 4-cam `.omxr` Replay + Live Data Scoreboard + Virtual Cam + OpenMix Call + 940 live switches)* | **Certified Pass** | **`14,460.0 s` (4h 01m)** continuous, Program `14,465.58 s` vid / `14,465.61 s` aud (**`21.0 ms` A/V delta**), both ISOs `14,465.85 s` (**`60.000 fps`**, **`0` decode errors** across `9.21 GiB`), mid-soak SRT reconnect verified (`256` frames), `5.57 MiB/hr` post-warmup Private WS slope (plateau `861.7 MiB`), `479/479 (100%)` API `200 OK`, clean exit `0`, `0` orphans ([full report](docs/SOAK_CERTIFICATION_v1.0.0.md)) |
| **4K60 Multi-Output Verification (`v1.0.0`, 3840×2160 @ 60 fps)** | **Pass** | Program MKV **`3840×2160 @ 60.000 fps`**, **`21.0 ms` A/V delta**, **`0` decode errors**, 4K60 SRT reconnect verified (`281` frames), clean exit `0`, `0` orphans |
| **20-Min External VPS Soak (`v0.1.1`, MKV + Remote MediaMTX SRT)** | **Pass** | REC `1,200.533 s` → MKV `1,200.588 s` (**+55 ms** over 20 min), 40 switches, **`0.91 s`** SRT reconnect recovery, **`6.35%`** avg CPU, flat RSS **`375.9–377.4 MiB`** |
| **A/V Lip-Sync (90 s clapper test)** | **Pass** | MKV `90.138 s`, **`90 / 90` flashes paired (100%)**, `0.00 ms` start-to-end median delta, `−0.33 ms` linear trend over 90 s |

---

## Feature Overview (`v1.5.1`)

| Area | Shipped through `v1.5.1` |
| --- | --- |
| **Switching, Graphics & Compositor** | Preview/Program, Mix 2–4, **8 Overlays & 8 Stingers**, 19 transitions, T-Bar, **Dual-Canvas Simultaneous `16:9` + `9:16`** (shared GPU textures, per-input framing, Reels/TikTok/Shorts safe areas), **MultiView up to 24 cells** (`Grid6x4`, `TopPreviewProgram24`), Chroma/Luma Key, 3-way grading, GPU NV12 readback (Direct3D 12 / Vulkan / Metal), two independently routed fullscreen outputs, animated SVG Titles/Lower Thirds, scrolling ticker, Live Data Sources (JSON/CSV/HTTP/WS), built-in Title Editor, and transparent-alpha Chromium/Edge **Web Browser** inputs |
| **Live Captions & Smart Automation** | **Live Captions** (zero-alloc `16:9` & `9:16` GPU Open Captions, embedded broadcast **CEA-608/708** ATSC A/53 `GA94` SEI in H.264/HEVC streams & recordings, `.vtt`/`.srt` sidecars, lock-free 16 kHz VAD tap + pluggable local HTTP/CLI STT & Live-Text), **Voice-Activity Auto-Switching** (Schmitt-trigger hysteresis, bleed rejection, multi-speaker wide-shot & silence fallbacks, live per-speaker dBFS meters, instant manual override without dirtying presets), **Live Show Rundown** (`GO`/`HOLD`/`SKIP`/timers), non-destructive **Trim & Cue Editor** (black/silence detection + stream-copy/re-encode export), and 64-step **Config Undo/Redo** |
| **Video I/O, Replay & Network** | **4-Camera Instant Replay** (synchronized RAM/Disk `.omxr` rolling buffer, **2×2 Quad View**, multi-drive per-camera storage, dual A/B slow-mo channels, 8 highlight banks, Stinger auto-return), MKV/fMP4/MOV recording, 3-ch RTMP/SRT streaming, multi-input **ISO Recorder with selectable multi-bus audio**, built-in clean-room **Open Media Transport (OMT)** LAN video/audio/tally (`mDNS`), **Virtual Camera** (`openmix_vcam.dll` / `v4l2loopback` / MJPEG), native WGC/DXGI, PipeWire/Portal, and AVFoundation capture, **PTZ Control** (VISCA-over-IP, ONVIF, Virtual PTZ), Apache-2.0 C ABI v1 reference hardware/network plugins (`plugins/`), and NVENC/QSV/AMF/VAAPI/VideoToolbox/LGPL software encoding |
| **Audio Mixer** | Lock-free Master + Buses A–G + Headphones (PFL/AFL), automatic lock-free Mix-Minus taps (up to 16 callers, `< -120 dBFS`), per-application audio capture (WASAPI process loopback & PipeWire), multi-consumer ISO + Replay + STT audio taps, 5-band RBJ EQ, Gate, Compressor, 4× True-Peak Limiter, EBU R128 LUFS, AFV, 0–500 ms delay, WASAPI / CoreAudio / CPAL / null backends |
| **Remote Control, Safety & Packaging** | **OpenMix Call** (self-hosted WebRTC guests + embedded browser UI + `coturn` Docker stack), official **Bitfocus Companion** module (`companion/`), frozen **Preset Schema v1** ([preset-v1.schema.json](docs/contracts/preset-v1.schema.json)) and **Control API v1** ([api-v1.md](docs/contracts/api-v1.md)) (HTTP JSON v1, Legacy XML, TCP Tally `:8099`, WebSocket, Shortcuts/Triggers, MIDI/OSC), touch **Web Controller** (`/controller`), full `en`/`pt-BR`/`es` localization, Preflight + Media Relinking, Crash Recovery, and native Windows, Linux, and macOS Apple Silicon packages with bundled LGPL FFmpeg |

See the full milestone history in [ROADMAP.md](ROADMAP.md).

---

## Downloads & Releases

Native installers and portable archives for **Windows (`x86_64`)**, **Linux (`x86_64`)**, and **macOS Apple Silicon (`aarch64`)** — all bundling LGPL `ffmpeg` and `ffprobe` in `ffmpeg/` with unified `SHA256SUMS.txt` verification — are published on the [GitHub Releases](https://github.com/Gustitolito/openmix/releases) page. See [CHANGELOG.md](CHANGELOG.md) for release notes and [INSTALAR.md](INSTALAR.md) for step-by-step installation instructions.

**Package managers:**
- **macOS (Homebrew Cask, Apple Silicon):**
  ```sh
  brew tap Gustitolito/openmix
  brew install --cask openmix
  ```
- **Windows (`winget`, awaiting community review in `microsoft/winget-pkgs#508170`):**
  ```powershell
  winget install --id Gustitolito.OpenMix --exact
  ```
- **Linux (Debian/Ubuntu `.deb`, portable `AppImage`, and Flatpak manifest):** install the `.deb` via `sudo apt install ./openmix_<version>_amd64.deb`, run the `AppImage`, or build locally from `packaging/flatpak/io.github.gustitolito.OpenMix.yml`.

**Runtime prerequisites:**
- A `wgpu`-compatible GPU adapter (Direct3D 12 on Windows, Vulkan on Linux, Metal on macOS Apple Silicon).
- `ffmpeg` and `ffprobe` are bundled inside `ffmpeg/` in all official release packages (or override via `OPENMIX_FFMPEG_PATH` / `OPENMIX_FFPROBE_PATH`).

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
| `--stream-url <URL>` | Default Stream Channel 1 destination URL (`srt://`, `rtmp://`, `rtmps://`; fallback `OPENMIX_STREAM_URL`) |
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
