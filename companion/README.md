# OpenMix Bitfocus Companion Module

First-party, standalone **Bitfocus Companion** connection module for **OpenMix Studio**, licensed under **Apache-2.0** and decoupled from the Rust Cargo workspace.

## Runtime & SDK Compatibility

- **SDK:** `@companion-module/base` `2.2.2` (API 2.x, native ESM)
- **Declared Runtime:** `node22` (`nodejs-ipc`, `apiVersion: "2.0.0"`, `companion/manifest.json`)
- **Node.js:** `^22.20 || ^26.5`
- **License:** `Apache-2.0` (matches OpenMix; no third-party catalog submission or publication is performed by this package)

## Two-Transport Protocol Architecture

This module communicates with OpenMix exclusively through OpenMix's two documented non-WebSocket control transports (it never opens `/api/v1/ws` or requests `/api/v1/ws-ticket`):

1. **HTTP/JSON v1 (`:8088` default):**
   - Verifies `X-OpenMix-Api-Version: 1` and `api_major === 1` via `GET /api/v1/version`, inspecting `capabilities` (and optional `GET /api/v1/functions`) so `v1.2.0` extensions (`rundown` and media cue jumps) enable only when advertised by the server.
   - Seeds authoritative studio state via `GET /api/v1/state` (retaining `ETag` for conditional `If-None-Match` refreshes) and `GET /api/v1/diagnostics` (Virtual Camera status and cached Preflight assessment).
   - Dispatches all mutations via `POST /api/v1/command` (`kind: "function"` or `kind: "core"`) and typed `/api/v1/...` routes (e.g., `POST /api/v1/titles/{input}/animation`), branching strictly on application error `code`.
2. **TCP Tally & Activators (`:8099` default):**
   - Validates the initial `VERSION OK ...` banner, authenticates via `AUTH` when configured, and subscribes to `SUBSCRIBE TALLY` (initial `TALLY OK <digits>` + push updates) and `SUBSCRIBE ACTS` (diff-only `ACTS OK` push updates reconciled on top of the HTTP seed).

## Installation (Local / Developer Module in Bitfocus Companion)

1. Install dependencies in this directory:
   ```bash
   cd companion
   npm ci --ignore-scripts
   ```
2. In **Bitfocus Companion** (v4.3+ with API 2.x / `node22` runtime support):
   - Point Companion's **Developer Modules Path** to the parent directory containing this `companion/` folder (or copy/symlink `companion/` as `companion-module-openmix` inside your developer modules directory).
   - Add a new **OpenMix** connection.
3. Configure connection parameters:
   - **Host / IP:** Defaults to `127.0.0.1` (respecting OpenMix's loopback default unless `allow_lan_bind` is enabled in OpenMix).
   - **HTTP API Port:** `8088` (default).
   - **TCP Tally/Activators Port:** `8099` (default).
   - **Authentication Mode:**
     - `None`
     - `Bearer Token` (`Authorization: Bearer <token>` on HTTP; `AUTH <token>` on TCP)
     - `Basic` (`Authorization: Basic <base64(user:pass)>` on HTTP; `AUTH <user>:<pass>` on TCP)

## Authentication, Safety & Reconnection

- **Secret Hygiene:** Bearer tokens and Basic passwords use Companion API 2.x `secret-text` config fields (`secrets` object) and are redacted from logs, status messages, and dynamic variables.
- **Lockout Protection:** On HTTP `401` or TCP `AUTH ER` / `ER Authentication required`, the instance immediately enters `AuthenticationFailure` and halts automatic retries until credentials are updated, avoiding OpenMix's 3-attempt TCP lockout.
- **Live Output Safety:** `CoreConflict` (HTTP `409`) rejections from OpenMix's protected-output guards log a non-crashing warning without disconnecting or mutating on-air state.
- **Reconnect & Zero Stale Replay:** On transport loss, the module enters `ConnectionFailure`, drops any button presses triggered while disconnected (never queuing/replaying stale presses), reconnects with bounded exponential backoff + jitter, re-verifies `/api/v1/version`, re-seeds full state + diagnostics, re-subscribes `TALLY` + `ACTS`, and refreshes dynamic dropdowns, variables, presets, and feedbacks.

## Supported Surfaces

- **Actions (`v1` baseline):** Switcher (`Cut`, `CutDirect`, `QuickPlay`, 23 transition effects, `Transition1`–`4`, `PreviewInput`, `ActiveInput`, `FadeToBlack`, `SetFader`, `ReverseTransition`, `CancelTransition`), Overlays 1–8 & `OverlayInputAllOff`, Audio Mixer (per-input mute/AFV/solo/volume/bus routing, Master & Bus A–G mute/solo/volume), Outputs (Recording + `SetRecordingPaused`, Streaming all/1–3, External, Virtual Camera, ISO `StartIsoRecord`/`StopIsoRecord`/`StartStopIsoRecord`, Fullscreen 1 & 2), Media transport & playlist navigation, Instant Replay, Title animations, Live Data Sources, and PTZ.
- **Broadcast audio (v1.6.0)** adds `audio_dsp_apply_preset`, `audio_reset_loudness` and the `audio_loudness_target_lufs` variable with `broadcast_audio_dsp`. With `audio_auto_ducking`, use `audio_ducking_toggle`, `audio_ducking_set_enabled`, and the `audio_ducking_enabled` feedback and variable. The Broadcast Audio preset bank follows the advertised capabilities.
- **Actions (Optional `v1.2.0` capability-gated):** Media Cues (`JumpToCue`, `NextCue`, `PreviousCue`) and Live Show Rundown (`RundownGo`, `RundownHold`/`On`/`Off`, `RundownSkip`, `RundownAutoAdvance`/`On`/`Off`, `RundownSelectNext`, `RundownStop`). Optional `v1.5.0` Voice Auto-Switch (`voice_auto_switch` capability): actions `auto_switch_toggle`, `auto_switch_set_enabled`, `auto_switch_resume`; feedbacks `auto_switch_enabled`, `auto_switch_override_active`; variables `auto_switch_status`, `auto_switch_switches`; and a Voice Auto-Switch preset bank.
- **Feedbacks:** Main & Mix 2–4 Program/Preview tally, Overlay 1–8 On-Air & Previewing, Fade-to-Black, Recording active/paused, Streaming any & per-channel 1–3, ISO Recorder, External, Virtual Camera, Fullscreen 1 & 2 individually, Audio input & bus mute/solo/AFV/routing, Media playing, Replay recording/playing, Preflight warning/error/stale, and optional Rundown status & Live/Next cue feedbacks.
- **Preset Banks:** Switcher PVW/PGM & Transitions, Overlays & FTB, Audio Mixer, Outputs & ISO/Safety, Media & Cues, Live Show Rundown (when advertised), and Instant Replay.
- **Dynamic Variables:** Mix 1–4 Program/Preview titles & slots, Overlay 1–8 titles & states, Recording status/paused/elapsed, Stream 1–3 status/elapsed, Master & Bus A–G volume/mute, Program media remaining time & active cue label, Preflight freshness & worst severity, and optional Rundown status, live/next cue titles, cue elapsed/remaining/overrun, show elapsed, and show over/under variance.

## Running Tests & Syntax Checks

Requires Node.js 22+:

```bash
cd companion
npm ci --ignore-scripts
npm run check
npm test
```

The test suite uses Node's built-in `node:test` runner and an in-process mock OpenMix Studio (HTTP/JSON v1 + TCP `:8099`) covering manifest compliance, protocol framing, `ETag`/`If-None-Match`, `None`/`Bearer`/`Basic` auth & lockout prevention, state/feedback/variable/preset reconciliation, action dispatch & `CoreConflict` handling, and disconnect/reconnect recovery.
