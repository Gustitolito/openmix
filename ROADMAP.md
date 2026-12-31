# OpenMix Roadmap — Cycle 3 (`v1.6.0` → `v1.8.0`)

This document tracks OpenMix's Cycle 3 engineering milestones (*Autonomous Broadcast Studio*). It is kept in sync with [GitHub Milestones](https://github.com/Gustitolito/openmix/milestones) and [GitHub Issues](https://github.com/Gustitolito/openmix/issues).

> **Shipped Archives:**
> - **Era 1 (`v0.1.0` – `v1.0.0`):** Core broadcast engine, OpenMix Call, native capture, fullscreen output, Web Controller, animated titles & live data, 4-camera Instant Replay, Virtual Camera, Web Browser CDP, PTZ, media plugin C ABI v1, per-app audio, macOS Apple Silicon, bundled LGPL FFmpeg installers, frozen `v1` contracts, and 4h+ RTX 3080 soak certification — [docs/history/ROADMAP_v0.1_v1.0.md](docs/history/ROADMAP_v0.1_v1.0.md).
> - **Cycle 2 (`v1.1.0` – `v1.5.1`):** `en`/`pt-BR`/`es` i18n, live operational safety, auto-save crash recovery, preflight & relinking, non-destructive trim/cue editor, Live Show Rundown, Bitfocus Companion module, 8 Overlays/Stingers, MultiView 24, ISO multi-bus audio, Replay Quad View & multi-drive storage, Config Undo/Redo, Dual-Canvas `16:9` + `9:16`, native OMT transport & reference hardware plugins, Open & Closed `CEA-608/708` Live Captions with local STT, and Voice-Activity Auto-Switching — [docs/history/ROADMAP_v1.1_v1.5.md](docs/history/ROADMAP_v1.1_v1.5.md).

## Versioning & Stability Guarantee (`v1.x`)

OpenMix follows [Semantic Versioning](https://semver.org/) and enforces frozen `v1` contracts across the entire `v1.x` series:
- **Patch (`v1.x.y`)** — Bug fixes, hardware compatibility updates, translation/UI fixes, and stability hardening.
- **Minor (`v1.x.0`)** — Backward-compatible, additive-only studio capabilities. Existing `v1.0.0` JSON/TOML presets (`docs/contracts/preset-v1.schema.json`) and API v1 clients (`docs/contracts/api-v1.md`) remain supported via additive wire fields with zero breaking migrations.
- **Major (`v2.0.0`)** — Reserved exclusively for intentional breaking schema/API changes (none currently planned).
- **Release Gate:** Reliability determines the calendar. Every minor release passes cross-OS CI (`windows-latest`, `ubuntu-latest`, `macos-15`), `i18n` completeness checks, contract regression tests, cross-model clean-room review, and live RTX 3080 hardware verification before tagging.

---

## Shipped — `v1.6.0` (Broadcast Audio DSP Pro, Macros & Native MIDI/OSC)

*Broadcast-grade real-time audio processing and autonomous hardware/macro studio control — [Milestone #13](https://github.com/Gustitolito/openmix/milestone/13), [SPEC-20](docs/specs/20-v160-audio-dsp-macros-midi-osc.md).*

- [x] **Broadcast Audio DSP Pro (#43):** Zero-allocation real-time **Sidechain Auto-Ducking** (up to 16 input/bus ducking rules with threshold, depth, attack, hold, release), **De-Esser** (split-band sibilance sidechain `3–12 kHz`), additive `v1` exposure of full **5-band parametric EQ** (per-band enable, kind, frequency, Q, gain), HPF `12/24 dB/oct`, full Noise Gate & Compressor dynamics, and True-Peak Limiter controls, **Broadcast Loudness Targets** (EBU R128 `-23 LUFS`, ATSC A/85 `-24 LUFS`, Streaming `-14 LUFS`, Podcast `-16 LUFS`, Custom), live **Gain Reduction (GR)** and **Ducking** telemetry, interactive Desktop EQ response graph & 1-click Broadcast DSP Presets, HTTP/JSON v1 API, Web Controller quick controls, Companion `1.6.0`, and `en`/`pt-BR`/`es`.
- [x] **Multi-Step Macros, Persisted Triggers & Native MIDI/OSC Control Surfaces (#44):** Named ordered **Multi-Step Macro Engine** (`Function` + `Wait` steps, recursion/loop guard, live running status, `RunMacro`/`StopMacro`/`StopAllMacros`), additive `v1` persistence of Macros, Shortcuts, Input Triggers, Bidirectional Activators, and MIDI/OSC settings in `StudioPreset` (with Undo/Redo and safe crash-recovery sanitization), **Native Pure-Rust OSC 1.0 UDP Backend** (`#![forbid(unsafe_code)]`, loopback default, bidirectional activators), **Native Cross-Platform MIDI I/O Backend** (`midir`, WinMM/ALSA/CoreMIDI, device enumeration, fader scaling, bidirectional LED/fader feedback), interactive **MIDI/OSC Learn** & unified Desktop Automation UI, Web Controller Macro Deck, Companion `1.6.0`, and `en`/`pt-BR`/`es`.

---

## Planned — `v1.7.0` (Broadcast Visual Scopes, 3D LUTs & Animated Scene Layouts)

*Broadcast video engineering tools and rapid visual scene composition on the zero-alloc GPU pipeline.*

- [ ] **Real-Time GPU Broadcast Scopes:** Zero-copy `wgpu` compute/render Waveform (Luma/RGB), Vectorscope (BT.709 targets + skin-tone line), and RGB Parade monitors selectable on Program, Preview, or any Input.
- [ ] **3D `.cube` LUT Color Grading:** Per-input and Program 3D LUT loading/validation (`17³`/`33³` `.cube`), blend intensity slider, built-in broadcast/log-to-Rec.709 LUT presets, and additive `v1` persistence.
- [ ] **Animated Multi-Box / SuperSource Scene Layouts:** Reusable multi-layer layout templates with smooth eased GPU interpolation between box compositions (solo, 2-up, 3-up, 4-up, host + screen + ticker) callable from Macros, Rundown, API, and Companion.

---

## Planned — `v1.8.0` (Resilient Broadcast Transport & Multi-Operator Control)

*Mission-critical transmission continuity and collaborative live production teams.*

- [ ] **Dual-Path Stream Redundancy & Health Telemetry:** Primary + backup SRT/RTMP egress pairs with automatic health monitoring, packet-loss/RTT alerts, and instant or automatic failover without interrupting recording or switching.
- [ ] **Multi-Operator Role-Based Web Control & Tally Intercom:** Scoped operator views and tokens (Director, Audio Engineer, Graphics/Titles, Replay Operator, Camera Tally) over the hardened Web Controller + WebSocket v1 API.

---

## Ongoing External Tracking

- [ ] **Package Manager Publication (#23):** Homebrew Cask tap is live (`Gustitolito/homebrew-openmix`), `winget` PR (`microsoft/winget-pkgs#508170`) is updated to `1.5.1` awaiting community moderation, and the offline Flathub bundle (`io.github.gustitolito.OpenMix`) is ready for submission. Tracked independently without blocking minor releases.

## Scope Boundary — Future Ecosystem

- **24/7 Broadcast Playout Automation (Out of Scope for OpenMix):** Unattended wall-clock 24/7 TV playout (calendar traffic grids, NTP/DST scheduling, commercial break compliance, and regulatory As-Run logging) remains intentionally separate from OpenMix so the studio stays lean and focused on live production. Because OpenMix's video, audio, and compositing engines are modular Rust crates, a dedicated 24/7 playout server can be built as a separate sister project reusing those crates.

---

Want to contribute to Cycle 3? Read [CONTRIBUTING.md](CONTRIBUTING.md), review [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md), and check open issues on [GitHub Issues](https://github.com/Gustitolito/openmix/issues)!
