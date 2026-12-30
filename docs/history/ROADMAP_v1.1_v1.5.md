# OpenMix Roadmap Archive — Cycle 2 (`v1.1.0` → `v1.5.1`)

Cycle 2 is 100% shipped and visually validated across Windows (`x86_64`), Linux (`x86_64`), and macOS Apple Silicon (`aarch64`). Active engineering now continues in [ROADMAP.md](../../ROADMAP.md) (**Cycle 3**).

---

## Shipped — `v1.1.0` (Experience, Localization & Operational Safety)

- [x] **Internationalization (`en`, `pt-BR`, `es`) & Latin Typography (#19):** Shared typed locale catalogs (`openmix-i18n`) across Desktop (`openmix-ui`) and Web Controller (`openmix-api`), OS locale auto-detection + persistent language switcher, bundled OFL Latin fonts, and CI locale catalog + glyph coverage + pseudo-localization layout gates.
- [x] **UI/UX Layout Resilience & Live Operational Safety (#20):** Confirmation guards before exit, session reset, or preset replacement while live outputs are active, Desktop layout/hit-test matrix (`en`/`pt-BR`/`es`, 100%–200% DPI, 125% zoom), and Web Controller 12-layout responsive check with zero horizontal overflow.
- [x] **Auto-Save & Safe Crash Recovery (#21):** Atomic debounced background recovery snapshots with credential redaction and safe disarmed startup recovery prompts.
- [x] **Preflight Checks & Media Relinking (#22):** Pre-broadcast readiness checks for missing media (with folder-match relinking), capture/audio devices, hardware encoders, and recording disk space in Desktop UI and `GET /api/v1/diagnostics`.
- [x] **Distribution Polish (#23):** Clean release artifacts, `SHA256SUMS.txt` verification, opt-in stable update check, Homebrew Cask tap (`Gustitolito/homebrew-openmix`, live at `1.5.1`), `winget` submission (`microsoft/winget-pkgs#508170` updated to `1.5.1`), and offline Flathub bundle (`io.github.gustitolito.OpenMix`) prepared. *(External package-manager review/acceptance tracked separately in #23.)*

## Shipped — `v1.2.0` (Fast Media Trim/Cue Editor, Live Show Rundown & Companion)

- [x] **Per-Entry Non-Destructive Trim & Cue Editor (#25):** Per-item Mark In/Out, skip segments, cue points, LGPL FFmpeg black-frame & silence detection, and instant stream-copy vs. frame-accurate export with audio fades.
- [x] **Live Show Rundown Engine (#26):** Operator-driven segment rundown (`GO` / `HOLD` / `SKIP` / `Auto-Advance`) with planned/elapsed/over-under timers across Desktop, Multiview HUD, and Web Controller.
- [x] **Bitfocus Companion & Stream Deck Integration (#27):** Official clean-room Apache-2.0 Companion module (`companion/`) over HTTP/JSON v1 + TCP `:8099`.

## Shipped — `v1.3.0` & `v1.3.1` (Expanded Production — 8 Overlays/Stingers, MultiView 24 & Audio ISO)

- [x] **8 Overlays & 8 Stingers (`v1`-Compatible Extension) (#29):** Additive channels 5–8 across core, zero-alloc compositor, API/TCP/Web/Desktop/Companion (`v1.3.1` fixed Desktop Stinger 1..8 submenu popup behavior).
- [x] **MultiView 24 & Selectable Bus ISO Audio (#30):** `Grid6x4` (24-cell) and `TopPreviewProgram24` (26-cell) layouts plus per-track ISO audio bus routing (`Master`, `Bus A–G`).
- [x] **Replay Quad View, Multi-Drive Storage & Config Undo/Redo (#31):** 4-angle Replay Quad View, per-camera `.omxr` storage directories, and 64-step safe configuration Undo/Redo.

## Shipped — `v1.4.0` & `v1.4.1` (Dual-Canvas 16:9 + 9:16 & Open Network OMT)

- [x] **Dual-Canvas Simultaneous Production (`16:9` + `9:16`) (#34):** Independent vertical composition sharing decoded GPU textures with per-input framing, safe-area presets (`Reels`/`TikTok`/`Shorts`), and independent output routing.
- [x] **Open Media Transport (OMT) & Reference Hardware Plugins (#35):** Built-in 100% Rust OMT LAN transport (`#![forbid(unsafe_code)]`, mDNS discovery, alpha, 48 kHz silence-skip audio, XML tally) + C ABI v1 `PROTOCOL_OMT` + Apache-2.0 reference C99 plugins (`omt-libomt`, `sdi-decklink`, `ndi-bridge`). (`v1.4.1` added live External Output conflict guards in Desktop UI.)

## Shipped — `v1.5.0` & `v1.5.1` (Accessibility & Local Smart Automation)

- [x] **Live Captions (Open & Closed `CEA-608/708`) (#38):** Zero-alloc GPU Open Captions (`16:9` + `9:16`), embedded `ATSC A/53 GA94` `CEA-608/708` SEI in H.264/HEVC streams/recordings, `.vtt`/`.srt` sidecars, and lock-free local VAD + pluggable local HTTP/CLI STT (`v1.5.1` added lossless 9:16 wrapping and exact sidecar end-time clamping).
- [x] **Voice-Activity Auto-Switching (#39):** Assisted camera director driven by single-read audio metering with Schmitt-trigger hysteresis, bleed rejection, multi-speaker wide-shot & silence fallbacks, and instant manual operator override (`v1.5.1` preserved clean `preset_dirty` during temporary overrides and fixed Desktop toast layout).
