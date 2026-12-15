# OpenMix — Architecture Overview (`v1.0.0+`)

OpenMix is a 100% open-source (**Apache-2.0**), clean-room Rust live video production, switching, audio mixing, Instant Replay, and broadcast streaming studio running natively on **Windows (`x86_64`)**, **Linux (`x86_64`)**, and **macOS Apple Silicon (`aarch64-apple-darwin`)**.

## Design Principles

1. **Deterministic Broadcast Pipeline:** Decouple UI presentation (`openmix-ui`), control/automation APIs (`openmix-api`), deterministic state engine (`openmix-core`), real-time audio (`openmix-audio`), media/codec I/O (`openmix-video`), and GPU compositing (`openmix-compositor`) via lock-free channels and immutable state snapshots (`StudioSnapshot`).
2. **Zero-Allocation Real-Time Hot Paths:** Audio callback threads (`openmix-audio`) and per-frame GPU submission/compositing loops (`openmix-compositor`) avoid heap allocations and blocking I/O.
3. **Safety & Clean-Room Engineering:** Workspace crates default to `#![forbid(unsafe_code)]`, isolating strictly necessary FFI/OS boundaries (`WASAPI`, `WGC`/`DXGI`, DirectShow COM filter, dynamic plugin loading) with documented safety invariants. See [docs/CLEAN_ROOM_POLICY.md](CLEAN_ROOM_POLICY.md).
4. **3-OS Native Media & LGPL Compliance:** Use native GPU (`DirectX 12` / `Vulkan` / `Metal` via `wgpu`), native audio (`WASAPI` / `PipeWire` / `CoreAudio` / `CPAL`), and native hardware encoders (`NVENC` / `QSV` / `AMF` / `VAAPI` / `VideoToolbox` with software fallback) with 100% LGPL-compatible FFmpeg/FFprobe binaries bundled under `ffmpeg/`.
5. **Frozen `v1` Contracts & Protocol Interoperability:** Stable JSON/TOML Preset Schema v1 (`docs/contracts/preset-v1.schema.json`) with deterministic migration pipeline and stable HTTP/XML, JSON v1 (`X-OpenMix-Api-Version: 1`), WebSocket, and TCP Tally/Activators (`:8099`) contracts (`docs/contracts/api-v1.md`).

---

## Workspace Crate Architecture (11 Crates)

```text
+---------------------------------------------------------------------------+
|                           openmix-app (Binary)                            |
|  Desktop Studio Runtime + Headless Server (--headless) + CLI/Signals      |
+---------------------+----------------------------------+------------------+
                      |                                  |
          +-----------v-----------+          +-----------v-----------+
          |      openmix-ui       |          |      openmix-api      |
          |  egui Desktop Studio  |          | HTTP/XML, JSON v1, WS |
          |  Modals, Title Editor |          | TCP :8099, Web Ctrl   |
          |  Replay, PTZ, Output  |          | MIDI/OSC, Shortcuts   |
          +-----------+-----------+          +-----------+-----------+
                      |                                  |
                      +----------------+-----------------+
                                       |
          +----------------------------+----------------------------+
          |                            |                            |
+---------v---------+        +---------v----------+       +---------v---------+
|   openmix-video   |        | openmix-compositor |       |   openmix-audio   |
| MasterClock, CFR  |        | wgpu GPU Pipeline  |       | Lock-Free RT Graph|
| FFmpeg LGPL I/O   |        | 7 Pixel Formats    |       | Master + Bus A-G  |
| RTMP/SRT, MKV/ISO |        | Keying, Grading    |       | DSP: EQ/Comp/Lim  |
| 4-Cam .omxr Replay|        | Transitions, HUD   |       | LUFS, Mix-Minus   |
| Browser CDP, PTZ  |        | Zero-Copy UI Share |       | WASAPI/CPAL/App   |
| Plugins C ABI v1  |        | Fullscreen Output  |       | CoreAudio/Null    |
| VCam SHM/v4l2/MJPG|        +---------+----------+       +---------+---------+
+---------+---------+                  |                            |
          |                            |                            |
          +----------------------------+----------------------------+
                                       |
                             +---------v---------+
                             |   openmix-core    |
                             | Pure State Engine |
                             | Presets & Migrate |
                             | Titles & LiveData |
                             +-------------------+

Shared, companion and platform crates
- openmix-recovery    : Per-session, redacted recovery snapshots and atomic publication
- openmix-i18n        : Typed, build-validated message catalogs for en, pt-BR and es
- openmix-call-server : Standalone self-hosted WebRTC signaling & guest web app (OpenMix Call)
- openmix-vcam-win    : Clean-room Windows DirectShow Virtual Camera DLL (HKCU, no Admin)
```

---

## Presentation languages

The [catalogs](../crates/openmix-i18n/locales/) use stable message keys. The build checks key parity and named arguments across languages. Rust clients use typed messages. The Web Controller embeds the same catalogs in the served document and computes its CSP hashes after rendering. Language preferences stay local to the client. Wire identifiers and user-authored text remain unchanged. See [SPEC-15](specs/15-v110-i18n-ux-safety-recovery-preflight.md) for the acceptance criteria.

The control actor checks a session revision and output activity stamp before it consumes a local confirmation. It waits for output finalization before replacing a session. The same route checks protect input removal and media relinking. The preflight worker publishes a cached assessment. Its local file paths remain separate from the public diagnostic types.

The recovery worker receives immutable snapshots after persistent edits. It coalesces changes for 750 ms, with a five-second maximum scheduling delay during continuous editing. It sanitizes and validates a copy before publication. Recovery uses a private session directory under `.openmix-recovery-v1` in the user's local application data directory on Windows or home directory on Linux and macOS. Keep the API file sandbox separate from that directory.

## Key Subsystems & Platform Backends

| Subsystem | Windows (`x86_64`) | Linux (`x86_64`) | macOS (`aarch64`) |
| :--- | :--- | :--- | :--- |
| **GPU Compositor (`wgpu`)** | DX12 / Vulkan | Vulkan (incl. Lavapipe CI) | Metal |
| **Audio Output & Capture** | WASAPI + Process Loopback | PipeWire / CPAL | CoreAudio (CPAL) + Null fallback |
| **Hardware Encode / Decode** | NVENC, QSV, AMF | VAAPI, NVENC | VideoToolbox |
| **Screen & Camera Capture** | WGC / DXGI, DirectShow | XDG Portal / PipeWire, V4L2 | AVFoundation |
| **Virtual Camera Output** | `openmix_vcam.dll` (HKCU SHM) | `v4l2loopback` + MJPEG bridge | MJPEG bridge (`macos-mjpeg-bridge`) |
| **Web Browser Input (CDP)** | Local Edge / Chrome | Local Chrome / Chromium | Local `.app` Chrome / Edge / Chromium |
| **Media Plugins (C ABI v1)** | `.dll` (`openmix_plugin_v1.h`) | `.so` (`openmix_plugin_v1.h`) | `.dylib` (`openmix_plugin_v1.h`) |
| **Distribution Packages** | `.msi` (WiX v5), `.zip`, `winget` | `.deb`, `.AppImage`, `.tar.gz`, Flatpak | `.dmg` (`OpenMix.app`), `.tar.gz` |

---

## Specifications, Contracts & Certification

- **Clean-Room Specifications:** [docs/specs/](specs/) (`01` through `14` cover Era 1 `v0.1.0`–`v1.0.0`; Cycle 2 specs continue sequentially starting at `15-`).
- **Frozen Contracts (`v1`):** [docs/contracts/preset-v1.schema.json](contracts/preset-v1.schema.json) and [docs/contracts/api-v1.md](contracts/api-v1.md).
- **Plugin SDK:** [docs/PLUGIN_DEVELOPMENT.md](PLUGIN_DEVELOPMENT.md) and [docs/plugin-sdk/openmix_plugin_v1.h](plugin-sdk/openmix_plugin_v1.h).
- **4+ Hour Broadcast Soak Certification:** [docs/SOAK_CERTIFICATION_v1.0.0.md](SOAK_CERTIFICATION_v1.0.0.md).
- **Roadmap:** [ROADMAP.md](../ROADMAP.md) (active Cycle 2) and [docs/history/ROADMAP_v0.1_v1.0.md](history/ROADMAP_v0.1_v1.0.md) (Era 1 archive).
