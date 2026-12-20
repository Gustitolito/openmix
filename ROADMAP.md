# OpenMix Roadmap — Cycle 2 (`v1.1.0` → `v1.6.0`)

This document tracks OpenMix's post-`v1.0.0` engineering milestones. It is kept in sync with [GitHub Milestones](https://github.com/Gustitolito/openmix/milestones) and [GitHub Issues](https://github.com/Gustitolito/openmix/issues).

> **Era 1 Archive (`v0.1.0` – `v1.0.0`):** Every Era 1 milestone — core broadcast engine, OpenMix Call, native capture, fullscreen output, Web Controller, animated titles & live data, 4-camera Instant Replay, Virtual Camera, Web Browser CDP, PTZ, media plugin C ABI v1, per-app audio, macOS Apple Silicon, bundled LGPL FFmpeg installers, frozen v1 contracts, and 4h+ RTX 3080 soak certification — is shipped and archived in [docs/history/ROADMAP_v0.1_v1.0.md](docs/history/ROADMAP_v0.1_v1.0.md) and [CHANGELOG.md](CHANGELOG.md).

## Versioning & Stability Guarantee (`v1.x`)

OpenMix follows [Semantic Versioning](https://semver.org/) and enforces frozen `v1` contracts across the entire `v1.x` series:
- **Patch (`v1.x.y`)** — Bug fixes, hardware compatibility updates, translation/UI fixes, and stability hardening.
- **Minor (`v1.x.0`)** — Backward-compatible, additive-only studio capabilities. Existing `v1.0.0` JSON/TOML presets (`docs/contracts/preset-v1.schema.json`) and API v1 clients (`docs/contracts/api-v1.md`) remain supported via automatic migrations and additive wire fields.
- **Major (`v2.0.0`)** — Reserved exclusively for intentional breaking schema/API changes (none currently planned).
- **Release Gate:** Reliability determines the calendar. Every minor release passes cross-OS CI (`windows-latest`, `ubuntu-latest`, `macos-15`), `i18n` completeness checks, contract regression tests, and hardware verification before tagging.

---

## Shipped — `v1.1.0` (Experience, Localization & Operational Safety)

*Foundation release: establish full multilingual UX, audit and polish the Desktop & Web interfaces, harden live operational safety and crash recovery, and publish through native package managers.*

- [x] **Internationalization (`en`, `pt-BR`, `es`) & Latin Typography (#19):** Shared typed locale catalogs (`openmix-i18n`) across Desktop (`openmix-ui`) and Web Controller (`openmix-api`), OS locale auto-detection + persistent language switcher, bundled OFL Latin fonts (eliminating ASCII-only UI constraints), and CI locale catalog validation + glyph coverage + pseudo-localization layout gates.
- [x] **UI/UX Layout Resilience & Live Operational Safety (#20):** Guards requiring explicit confirmation before exit, session reset, or preset replacement while streaming, recording, or virtual camera outputs are active, plus automated Desktop layout and hit-test coverage across `en`/`pt-BR`/`es`, pseudo-localization, simulated 100%–200% DPI, and 125% zoom, and Web Controller script tests in all three languages plus a 12-layout browser check (3 languages × 320/375/768/1366 px widths) with no horizontal overflow or clipped controls. Verification on physical displays at each DPI scale is not yet complete.
- [x] **Auto-Save & Safe Crash Recovery (#21):** Background atomic debounced recovery writer (`StudioPreset::from_snapshot`, rotating generations, private per-user recovery directory, credential redaction, preserving `preset_dirty`) paired with safe, disarmed startup recovery prompts (never auto-restarting live outputs).
- [x] **Preflight Checks & Media Relinking (#22):** Pre-broadcast readiness checks for missing media files (with folder-match preview and relinking), unavailable capture/audio devices, encoder availability, and recording destination free space, exposed in Desktop and authenticated `GET /api/v1/diagnostics`.
- [x] **Distribution Polish (#23):** Debug symbol files (`.wixpdb`) excluded from public release assets, release inventory + SHA-256 checksum verification, and opt-in asynchronous stable-release update check (off by default, suppressed while outputs are active).
- [ ] **Package Manager Publication (#23):** No public `winget`, Flathub (`io.github.gustitolito.OpenMix`), or Homebrew Cask tap submissions yet. Each depends on the published `v1.1.0` release asset hashes, followed by external review and acceptance, tracked separately without blocking release tagging.

---

## Shipped — `v1.2.0` (Fast Media Trim/Cue Editor, Live Show Rundown & Companion)

*Operator workflow acceleration: non-destructive clip trimming on inputs, structured live show rundowns, and native hardware deck control.*

- [x] **Per-Entry Non-Destructive Trim & Cue Editor (#25):** Per-item Mark In/Out, skip segments (trimming black frames or dead air without re-encoding), cue/chapter points, bundled-LGPL FFmpeg automatic black-frame & silence detection, and explicit export modes distinguishing instant keyframe-aligned stream copy (`-c copy`) from frame-accurate re-encode with audio fade-in/out.
- [x] **Live Show Rundown Engine (#26):** Operator-driven segment rundown (`GO` / `HOLD` / `SKIP` / `Auto-Advance`), planned vs. elapsed & over/under timers shared across Desktop UI, Multiview HUD, and Web Controller, built on a validated cue model designed to be shared with 24/7 Playout.
- [x] **Bitfocus Companion & Stream Deck Integration (#27):** Official Companion module leveraging OpenMix's TCP Tally/Activators (`:8099`) and HTTP/JSON v1 API with rich feedback, preset banks, and dynamic variables.

---

## Planned — `v1.3.0` (24/7 Broadcast Playout Automation — TV Play Style)

*Dedicated unattended broadcast automation engineered and qualified to station-grade reliability.*

- [ ] **Wall-Clock 24/7 Playout Scheduler:** Absolute date/time schedule blocks, monotonic execution deadlines anchored to wall-clock time (resilient to NTP adjustments and DST transitions), automated commercials/bumpers, scheduled overlay triggers (station bug/clock/lower-third), and automatic Live Switch-In / Switch-Out windows.
- [ ] **Emergency Fallback & As-Run Logs:** Preloaded anti-black emergency slate/loop with automatic decoder-failure failover and one-click manual override, plus tamper-evident As-Run logs recording actual air times, commercial delivery, and operator overrides.
- [ ] **Unattended Extended Soak Qualification:** Multi-day unattended soak certification covering missing/corrupt media, live overruns, clock shifts, restarts, and bounded storage cleanup.

---

## Planned — `v1.4.0` (Expanded Production — 8 Overlays/Stingers, MultiView 24 & Audio ISO)

*High-channel-count studio expansion while strictly preserving `v1` preset and API compatibility.*

- [ ] **8 Overlays & 8 Stingers (`v1`-Compatible Extension):** Additive extension collections for channels 5–8 preserving legacy 1–4 fields, updated compositor plan, shortcuts, activators, and Web Controller controls.
- [ ] **MultiView 24 & Selectable Bus ISO Audio:** Expand MultiView layouts up to 24 cells (building on existing 10/12/18 layouts) and allow per-track audio bus selection (`Master`, `Bus A–G`, multi-bus groups) in ISO/MultiCorder recording.
- [ ] **Replay Quad View, Multi-Drive Storage & Config Undo/Redo:** Simultaneous 4-angle Replay preview, per-camera disk assignment for high-bitrate `.omxr` capture, and safe configuration Undo/Redo (excluding irreversible on-air actions).

---

## Planned — `v1.5.0` (Dual-Canvas 16:9 + 9:16 & Open Network OMT)

*Modern multi-aspect delivery and open-source LAN video transport.*

- [ ] **Dual-Canvas Simultaneous Production (`16:9` + `9:16`):** Independent secondary vertical composition sharing decoded GPU textures with separate framing/transforms, safe areas, readback, and dedicated streaming/recording outputs for simultaneous horizontal + Reels/TikTok/Shorts delivery.
- [ ] **Open Media Transport (OMT) & Reference Hardware Plugins:** Native/plugin integration of the open-source MIT **OMT** protocol (initially prototyped over OpenMix C ABI v1, validating LAN discovery, alpha, reconnects, and 4K performance) alongside external reference plugins (DeckLink/SDI and optional NDI).

---

## Planned — `v1.6.0` (Accessibility & Local Smart Automation)

*Accessible broadcasts and intelligent assisted switching.*

- [ ] **Live Captions (Open & Closed):** Real-time local speech-to-text / live-text Open Captions overlay first, followed by embedded Closed Captions (`CEA-608/708`) in broadcast streams.
- [ ] **Voice-Activity Auto-Switching:** Assisted camera switching for podcasts, panels, and talk shows driven by audio mixer metering with configurable hysteresis, minimum shot duration, multi-speaker wide-shot fallback, and instant manual operator override.

---

Want to contribute to Cycle 2? Read [CONTRIBUTING.md](CONTRIBUTING.md), review [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md), and check open issues on [GitHub Issues](https://github.com/Gustitolito/openmix/issues)!
