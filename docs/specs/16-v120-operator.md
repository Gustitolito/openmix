# Spec 16 — Media trim & cue editor, live show rundown and Companion (`v1.2.0`)

**SPEC-16** · Cycle 2 · Issues [#25](https://github.com/Gustitolito/openmix/issues/25)–[#27](https://github.com/Gustitolito/openmix/issues/27) · Apache-2.0

This document defines the clean-room functional specification and acceptance criteria for the [v1.2.0 roadmap](../../ROADMAP.md). It describes intended behavior ready for implementation. Release completion requires recorded verification evidence on the release candidate.

## 1. Scope, compatibility and non-goals

An operator can non-destructively trim, skip dead sections, cue, analyze and export media items; drive a structured live show rundown with synchronized timers across Desktop, Multiview HUD and Web Controller; and operate the studio from hardware control surfaces through OpenMix's first-party Companion module.

- **Frozen `v1` contracts:** Preserve [preset schema v1](../contracts/preset-v1.schema.json) and [API v1](../contracts/api-v1.md). All schema, snapshot, event, route, named-function and TCP activator additions are additive-only with TOML-safe defaults. Existing `v1.0.0` and `v1.1.0` JSON/TOML presets and API v1 clients must continue working without modification.
- **Deterministic core and real-time isolation:** `openmix-core` (`StudioEngine`) remains the single writer of studio state; time advances solely via `tick(dt_us)`. Keep FFmpeg analysis, media export, probing, file I/O and network handling off real-time audio (`openmix-audio`) and GPU compositor (`openmix-compositor`) paths. Background workers use bounded queues, explicit cancellation and finite timeouts so the control loop keeps ticking if storage or a subprocess stalls.
- **Localization and live safety:** All new Desktop and Web UI strings live in `openmix-i18n` (`en`, `pt-BR`, `es`) with strict key/argument parity, bundled OFL Latin glyph coverage and unchanged strict SHA-256 Web Controller CSP. Preserve [SPEC-15](15-v110-i18n-ux-safety-recovery-preflight.md) `ProtectedOutputs` guards, `CoreConflict` rejection semantics, sanitized atomic `openmix-recovery` snapshots and disarmed startup recovery.
- **Clean-room and safe Rust:** Follow the [clean-room policy](../CLEAN_ROOM_POLICY.md) and preserve `#![forbid(unsafe_code)]` across workspace crates. Use only bundled LGPL-compatible FFmpeg/FFprobe capabilities and public protocols.
- **Explicit non-goals:** Do not implement `v1.3.0` 24/7 Playout Automation features (wall-clock date/time scheduler, NTP/DST deadline anchoring, automated commercial/bumper insertion, live switch-in/out windows, emergency anti-black failover slate, tamper-evident As-Run logs or multi-day unattended soak) or `v1.4+` scope. External Bitfocus Companion catalog submission or third-party acceptance is out of scope for `v1.2.0` release gating, and no license changes or extra gates beyond the `v1.x` gate in [ROADMAP.md](../../ROADMAP.md) apply.

## 2. Per-entry non-destructive trim & cue editor (#25)

### 2.1 Data model and persistence

1. Extend non-destructive media editing additively across time-based file inputs (`VideoFile`, `AudioFile`, `ImageSequence`) and per-item `PlaylistEntry` records inside `Playlist` inputs.
2. Each editable item stores optional `mark_in_ms`, optional `mark_out_ms`, an ordered list of skip segments (`start_ms`, `end_ms`, optional label) and an ordered list of cue/chapter points (stable UUID, label, `position_ms`). Single-file inputs extend `PlaybackState` / `PlaybackPreset` additively while keeping existing `mark_in_ms` and `mark_out_ms` fields intact. `PlaylistEntry` gains optional per-entry trim, skip and cue fields that default to empty/unset when absent in legacy presets.
3. **Precedence on playlists:** When a `Playlist` entry defines its own `mark_in_ms`, `mark_out_ms`, skip segments or cues, those values govern that entry exclusively without mutating sibling entries. When a playlist entry leaves `mark_in_ms` or `mark_out_ms` unset, legacy input-level `PlaybackState` marks remain the fallback so pre-`v1.2.0` presets and named functions (`MarkIn`, `MarkOut`, `MarkReset*`) retain backward-compatible behavior.
4. Editing marks, skip segments or cue points marks `preset_dirty` and persists through `StudioPreset::from_snapshot` and `openmix-recovery` in both JSON and TOML. Ephemeral transport position, analysis progress and export jobs are excluded from presets.
5. **Relinking preservation:** `StudioEngine::relink_media` preserves per-entry marks, skip segments and cue points when substituting a local path. If a relinked replacement asset is shorter than persisted marks or skips, playback must not stall or panic; runtime clamps traversal to the new duration and surfaces a non-blocking warning in the editor and preflight view so the operator can adjust or clear stale bounds.

### 2.2 Deterministic time boundaries and playback semantics

All source timeline positions use integer milliseconds (`u64`) anchored to media start `0`.

| Rule | Deterministic behavior |
| --- | --- |
| Effective clip bounds | `in_ms = mark_in_ms.unwrap_or(0)`. When `mark_out_ms` is set and `duration_ms > 0`, `out_ms = min(mark_out_ms, duration_ms)`; when only `mark_out_ms` is set, `out_ms = mark_out_ms`; otherwise `out_ms = duration_ms` (`0` means unbounded). Validation rejects `mark_out_ms <= mark_in_ms` and rejects `mark_in_ms >= duration_ms` when `duration_ms > 0`. |
| Skip segments | Half-open intervals `[start_ms, end_ms)` stored sorted by `start_ms`. Validation requires `start_ms < end_ms`, non-overlapping intervals (`prev.end_ms <= next.start_ms`), bounds inside `[in_ms, out_ms]` when bounded, and strictly positive remaining playable duration (`playable_duration_ms > 0`). |
| Playable duration | When bounded (`out_ms > in_ms`), `playable_duration_ms = (out_ms - in_ms) - sum(overlap([start_ms, end_ms), [in_ms, out_ms)))`. Media countdowns and rundown media-duration calculations use `playable_duration_ms`, not raw file duration. |
| Start and restart | Play from `Completed`, `Restart`, playlist item selection and `auto_restart_on_transition` position the playhead at the first non-skipped millisecond `>= in_ms` (chaining across adjacent skips `[a, b)` followed by `[b, c)`). |
| Skip traversal | During `Running` playback (`StudioEngine::tick_playback` and real media playback), whenever the playhead enters or lands on any `[start_ms, end_ms)`, it immediately advances to `end_ms` (repeating across contiguous skips). If `end_ms >= out_ms`, the item completes immediately on that boundary. |
| Seek and cue jump | Cue points store `(id, label, position_ms)` sorted deterministically by `(position_ms, id)`. Jumping to a cue or seeking during normal playback clamps to `[in_ms, out_ms]` and, if the target lies inside an active skip segment, snaps forward to `skip.end_ms` (or end). Inside the Trim Editor modal, an explicit local preview bypass toggle may scrub across trimmed/skipped regions for inspection without affecting live on-air inputs. |
| Completion and loop | Reaching `position_ms >= out_ms` transitions to the next entry in a `Playlist` (applying that entry's own marks/skips), wraps to the first non-skipped position `>= in_ms` when `loop_enabled` is true, or enters `Completed` holding the final valid frame before `out_ms` and silencing audio. |

Still-image entries inside a `Playlist` continue using their configured display `duration_ms` (default 5000 ms) and reject or ignore skip-segment edits cleanly.

### 2.3 Real A/V playback and audio continuity

1. `openmix-video` (`MediaFileSource`, `PlaylistSource`) and `openmix-audio` must enforce `mark_in_ms`, `mark_out_ms` and `skip_segments` on actual decoded video frames and `48 kHz` interleaved `f32` audio PCM — not solely in `openmix-core`'s simulated playhead.
2. Disable FFmpeg `-stream_loop -1` (`native_loop`) whenever `mark_in_ms`, `mark_out_ms` or any skip segment is active on the playing item.
3. On a skip-segment crossing, the media source cleanly resets/seeks the decode session to `skip.end_ms`, discards queued stale video frames and PCM packets originating inside the skipped span, and re-anchors A/V sync (`ReferenceClock` / `AvSyncController`) so skipped frames and audio never leak to Program or audio buses.
4. Apply a short, deterministic click-free audio ramp (5–15 ms fade-out/in or clean zero-crossing mute across the seek discontinuity) at skip boundaries, mark-out completion and loop wraps so transitions produce no audible pops or DC clicks.
5. Applying non-destructive mark/skip edits to an active or on-air input must never freeze the compositor, drop protected outputs or stall audio callbacks; the engine validates bounds first and updates the active source asynchronously, clamping the playhead only if the current position is now outside `[in_ms, out_ms)` or inside a newly added skip segment.

### 2.4 Automatic black-frame and silence detection

1. Provide on-demand analysis using bundled LGPL FFmpeg filters (`blackdetect` for video black spans and `silencedetect` for audio silence spans) against local `VideoFile`, `AudioFile` and `PlaylistEntry` assets.
2. Expose configurable, validated detection parameters with sensible defaults: black minimum duration, black picture ratio and pixel luminance threshold; silence noise floor (dBFS) and minimum silence duration.
3. Run detection on a dedicated bounded background worker with explicit cancellation, finite timeout and progress/status reporting. Running or cancelling analysis must never block the UI, control loop, audio engine or compositor, and must never disrupt live playback of the same file.
4. Detection results are **proposals only**: they return normalized `[start_ms, end_ms)` candidate spans (clamped to asset duration) for operator review and explicit acceptance as Mark In/Out trims (leading/trailing black or silence) or interior skip segments. Analysis never mutates studio state automatically.

### 2.5 Explicit export modes and failure safety

Operators can render a trimmed/cut standalone file from any local `VideoFile`, `AudioFile` or `PlaylistEntry` item using one of two explicitly selected modes. The runtime must never silently fall back from one mode to the other without operator consent.

| Mode | Behavior and constraints |
| --- | --- |
| **Fast Stream Copy (`-c copy`)** | Losslessly remuxes kept spans (`[in_ms, out_ms)` minus `skip_segments`) without re-encoding video or audio (using multi-span concat remux when skip segments split the clip). Cuts align to nearest keyframe/GOP boundaries; UI and API explicitly disclose keyframe-alignment tolerance. Audio fade-in/out options are unavailable and rejected with a structured validation error (`InvalidParameter`) if requested in stream-copy mode. |
| **Frame-Accurate Re-Encode** | Cuts at exact millisecond/frame boundaries across `mark_in_ms`, `mark_out_ms` and every skip segment using OpenMix's verified LGPL hardware/software encoder chain (`H264`/`HEVC` or audio-only codec for `AudioFile`). Supports explicit `fade_in_ms` and `fade_out_ms` audio ramps validated so `fade_in_ms + fade_out_ms <= playable_duration_ms`, plus optional short splice crossfades (e.g., 10–30 ms) across interior skip cuts. |

Export safety requirements:
- **Path and sandbox policy:** Validate destination paths with the same sandbox, traversal (`..`), Windows alternate-stream/trailing-dot-space and extension checks used by Replay export (`.mp4`, `.mkv`, `.mov` for video; `.wav`, `.flac`, `.m4a`, `.ogg` additionally permitted for audio-only items). Refuse overwriting the active source file in place and refuse paths inside `.openmix-recovery-v1`.
- **Disk space and atomic output:** Enforce the recorder's disk policy (refuse start below 512 MiB free; warn below 2 GiB free). Write to a sibling temporary file and atomically rename on exit-code-0 completion; on error or cancellation, terminate FFmpeg cleanly, remove partial temporary artifacts and leave any prior destination file untouched.
- **Isolation:** Exports run asynchronously with bounded concurrency, cancellation and progress reporting; starting, cancelling or failing an export never mutates live playback state or interrupts active outputs.

### 2.6 Operator UX and API

- **Desktop UI (`openmix-ui`):** Provide a localized Trim & Cue Editor accessible from single-file inputs and individual `Playlist` entries, displaying timeline, Mark In/Out handles, skip segments, cue markers, playable duration, black/silence detection controls with proposal accept/reject, and explicit Stream Copy vs Frame-Accurate export controls with progress and cancel.
- **API v1 (`openmix-api`):** Add additive `CoreCommand`s and `/api/v1/inputs/{input}/...` (and playlist-entry) routes for skip segments, cue points, cue-jump, black/silence analysis jobs and export jobs (returning HTTP 202 with job ID and status/cancel routes), plus additive named functions (`JumpToCue`, `NextCue`, `PreviousCue`) while preserving all existing playback functions.

## 3. Live show rundown engine (#26)

### 3.1 Shared cue model and persistence

1. Introduce a validated, deterministic **Cue Model** designed to be reused directly by `v1.3.0` 24/7 Playout without schema breakage. Separate **persistent cue definitions** (what a segment is and what it triggers) from **execution policy/runtime state** (`v1.2.0` operator-driven rundown vs future `v1.3.0` wall-clock scheduler).
2. Each `RundownCue` carries: stable `id` (`CueId` UUID), non-empty `title`, optional `notes`, `planned_duration_ms` (`u64`), `advance_mode` (`Manual`, `AutoOnDuration`, `AutoOnMediaComplete`), optional `transition` override (`TransitionKind` + `duration_ms`), `skipped` flag, and a validated `action` payload.
3. Supported `v1.2.0` cue actions reuse authoritative `CoreCommand` semantics:
   - **Switch Program:** Cut or transition an `InputId` onto Main Program (with optional `playlist_index` or `cue_point_id` pre-seek before taking air, and optional overlay toggle/clear paired atomically).
   - **Overlay Control:** `OverlayIn`, `OverlayOut` or `OverlayToggle` on `Channel1..Channel4` for a target `InputId`.
   - **Media / Title / Data Action:** Play/restart a media input or playlist entry, trigger a title animation phase (`Intro`/`Outro`/`Hold`/`Hide`), or select/step a live data source row.
   - **Segment Marker (No-Switch):** Timed live segment (e.g., host intro, Q&A) that tracks planned/elapsed/overrun timing without changing switcher buses.
4. Persist the rundown definition (`name`, `auto_advance_enabled`, `auto_preview_next`, ordered `cues`) additively in `StudioPreset` (`rundown`, defaulted to empty on older v1 presets, TOML-safe).
5. **Ephemeral execution state and recovery safety:** Active cue ID, armed next cue ID, execution status (`Idle`/`Running`/`Held`), elapsed timers and runtime fault flags are ephemeral: excluded from presets, reset to `Idle` (disarmed) on preset load, studio reset and crash recovery so a loaded or recovered show never auto-fires `GO` or outputs.

### 3.2 Deterministic state machine and operator controls

Execution is owned exclusively by `StudioEngine` and advances deterministically on `tick(dt_us)` with microsecond remainder accumulation.

| Control / Event | Deterministic behavior |
| --- | --- |
| **`GO`** | Executes the currently armed next cue (or first eligible non-skipped cue from `Idle`), transitions rundown status to `Running`, resets `cue_elapsed_ms = 0`, advances the armed next pointer to the next non-skipped cue, and (when `auto_preview_next` is enabled) loads the next switchable cue's input into Main Preview without disturbing Program. If the target input/overlay/entry was deleted or is invalid, `GO` rejects cleanly with a structured error/fault, leaves Main Program untouched and does not advance past the broken cue until skipped or repaired. |
| **`HOLD`** | Toggles or sets `Held` while active (`Running <-> Held`). `HOLD` suppresses `Auto-Advance` while **continuing** to advance `cue_elapsed_ms`, `show_elapsed_ms` and overrun timers so operators always see true on-air time. Releasing `HOLD` after a cue's auto-advance trigger already passed must **not** surprise-fire immediately; advancement requires an explicit `GO` (or the next future trigger if still ahead). Ignored cleanly when `Idle`. |
| **`SKIP`** | Marks a targeted pending cue as skipped (or skips the currently armed next cue and advances the armed pointer to the following eligible non-skipped cue) without altering Main Program or active cue timing. Unskipping restores eligibility in list order. |
| **`Auto-Advance`** | Fires automatically only when global `auto_advance_enabled` is true, state is `Running` (not `Held`), and the active cue's mode triggers: `AutoOnDuration` when `planned_duration_ms > 0 && cue_elapsed_ms >= planned_duration_ms`, or `AutoOnMediaComplete` when the cue's target input/entry emits `InputPlaybackCompleted` (honoring its trim/skip bounds). If the armed next cue is missing/invalid, or if zero-duration cues would chain more than one step in a single tick, auto-advance halts into `Held` with a visible fault instead of looping. |
| **`SelectNext` / `JumpAndGo` / `Stop`** | `SelectNext(cue_id)` re-arms any non-skipped cue as Next without firing. `JumpAndGo(cue_id)` immediately executes the chosen cue. `Stop` (disarm) returns rundown state to `Idle`, preserving current Main Program, overlays and live outputs. |
| **Live editing safety** | Operators may add, edit, reorder or delete cues while on air. Editing the active cue's `planned_duration_ms` recalculates remaining/overrun immediately without resetting `cue_elapsed_ms`. Deleting the active cue disarms to `Idle` cleanly without cutting Program; deleting the armed next cue advances the pointer to the next eligible cue. Removing a studio input referenced by a cue marks that cue's health as missing-target (also surfaced in preflight) without crashing or mutating Program. |

Destructive rundown replacement (preset load / studio reset) continues to pass through SPEC-15 `ProtectedOutputs` confirmation and `CoreConflict` guards.

### 3.3 Shared timers and variance calculation

All clients render from the single authoritative `StudioSnapshot::rundown` timing state:

- **Cue Planned:** `planned_duration_ms` of the active cue (`0` if untimed).
- **Cue Elapsed:** `cue_elapsed_ms`, advancing monotonically via `tick(dt_us)` while `Running` or `Held`.
- **Cue Remaining / Overrun:** Signed `cue_remaining_ms = (planned_duration_ms as i64) - (cue_elapsed_ms as i64)` when `planned_duration_ms > 0` (positive = remaining, negative = overrun displayed as `+MM:SS` over-time).
- **Show Planned Total:** Sum of `planned_duration_ms` across all non-skipped cues.
- **Show Elapsed:** `show_elapsed_ms`, accumulated across active rundown execution (`Running` and `Held`), reset on `Stop`/reset.
- **Show Over / Under:** Deterministic cumulative schedule variance `show_variance_ms` (signed `i64`): sum of `(actual_ms - planned_duration_ms)` over completed timed cues (`planned_duration_ms > 0`) plus `max(0, cue_elapsed_ms - active_planned_ms)` when the active cue has `active_planned_ms > 0` (untimed cues with `planned_duration_ms == 0` contribute `0` variance; positive = over schedule / late, negative = under schedule / ahead). Displayed consistently with explicit `+`/`-` sign across all surfaces.

### 3.4 Multi-surface presentation and API

1. **Desktop UI (`openmix-ui`):** Dedicated localized Rundown panel showing ordered cues, distinct non-color-only Live / Next / Skipped / Fault indicators, `GO` / `HOLD` / `SKIP` / `Auto-Advance` / `Stop` controls, cue & show timers, cue editor and safe keyboard shortcut bindings (ignoring auto-repeat on `GO`). Compliant with SPEC-15 layout matrix (`1920×1080`, `1280×720`, `1024×640`, 100%–200% DPI, 125% zoom, `en`/`pt-BR`/`es` and pseudo-locale).
2. **Multiview HUD (`openmix-compositor`):** Add a toggleable rundown status strip in `MultiviewConfig` displaying state (`RUN`/`HOLD`/`IDLE`), active cue number/timer (`REM` or `+OVR`), next cue number and show over/under (`+/-MM:SS`). Must perform **zero heap allocations** inside `CompositorPlan::prepare_tick`, remain strictly within `HUD_CAPACITY` and use the embedded 5×7 ASCII glyph atlas with safe ASCII sanitization/truncation.
3. **Web Controller (`openmix-api`):** Add a localized Rundown view and operator controls (`GO`, `HOLD`, `SKIP`, `Auto-Advance`, `SelectNext`, `Stop`) synchronized over `/api/v1/ws` snapshots and events. Preserve strict SHA-256 CSP, existing authentication, disconnected-state lockout (never replaying stale button presses on reconnect) and responsive 320–1366 px layout rules.
4. **API v1 & TCP extensions:** Add `rundown` to `GET /api/v1/version` `capabilities`; expose `rundown` in `StudioSnapshot`; add `/api/v1/rundown` read/edit/control routes (`go`, `hold`, `skip`, `select-next`, `auto-advance`, `stop`, cue CRUD/reorder); emit typed `StudioEventKind` rundown notifications over `/api/v1/ws`; register named functions (`RundownGo`, `RundownHold`, `RundownHoldOn`, `RundownHoldOff`, `RundownSkip`, `RundownAutoAdvance`, `RundownAutoAdvanceOn`, `RundownAutoAdvanceOff`, `RundownSelectNext`, `RundownStop`); and expose global TCP `:8099` activators (`RundownActive`, `RundownHold`, `RundownAutoAdvance`, `RundownOvertime`, `RundownFault`).

## 4. Bitfocus Companion & Stream Deck integration (#27)

### 4.1 Independent module architecture, runtime and dual-transport protocol

1. **First-party module vs. external catalog:** Deliver OpenMix's clean-room, first-party official Companion module in an isolated package directory decoupled from the Rust Cargo workspace build, retaining OpenMix's **Apache-2.0** license (no license change). The module must build and package for direct installation in Bitfocus Companion (e.g., as a local/developer module). Any future submission to, or acceptance by, Bitfocus's external module catalog is tracked separately outside `v1.2.0` release gating; this specification claims no third-party review or approval.
2. **SDK and runtime target:** Target `@companion-module/base` **API 2.x (ESM)** using a compatible declared Companion runtime (`companion/manifest.json` runtime type, API version and Node.js compatibility verified against the pinned SDK package and Companion packaging rules at implementation time — do not assume Companion API v3).
3. **Two-transport protocol contract (no third transport):** The module interacts with OpenMix exclusively over OpenMix's documented **HTTP/JSON v1** (`:8088`) and **TCP Tally/Activators** (`:8099`) protocols. Do **not** open `/api/v1/ws`, request `/api/v1/ws-ticket` or introduce a third transport.
   - **HTTP/JSON v1 plane (`http://<host>:<http_port>/api/v1/...`, default `:8088`):**
     - On connect, query `GET /api/v1/version`, verify `X-OpenMix-Api-Version: 1` and `api_major == 1`, and inspect `capabilities`. Optional `v1.2.0` extensions (`rundown` and media cue jumps) are enabled only when advertised by the server so the module degrades cleanly against `v1.0`/`v1.1` servers.
     - **Seed and reconcile full state:** Bootstrap initial state from `GET /api/v1/state` (retaining `ETag` for `If-None-Match` conditional refreshes) and `GET /api/v1/diagnostics`. Trigger conditional HTTP refreshes on relevant TCP state changes (or bounded periodic ticks while active timers such as Recording, Streaming or Rundown are running) to keep rich fields synchronized without polling storms.
     - **Command execution:** Dispatch mutations over HTTP using `POST /api/v1/command` (`kind: "function"` or `kind: "core"`) and typed `/api/v1/...` routes (mapped in §4.3), branching strictly on application error `code` rather than localized display text.
   - **TCP Tally/Activators plane (`<host>:<tcp_port>`, default `:8099`):**
     - Connect, validate the initial `VERSION OK ...` banner, authenticate when configured, then issue `SUBSCRIBE TALLY` and `SUBSCRIBE ACTS`.
     - **Exact subscription semantics:** `SUBSCRIBE TALLY` returns `SUBSCRIBE OK TALLY` immediately followed by `TALLY OK <digits>` (initial slot-ordered `0`/`1`/`2` Main tally) and pushes subsequent tally changes. `SUBSCRIBE ACTS` returns `SUBSCRIBE OK ACTS` and emits **diffs only after subscription** (no initial dump). The module must seed initial activator-backed state from HTTP `GET /api/v1/state` (or explicit `ACTS <name> [slot]` queries) before applying incremental `ACTS OK` updates.

| State domain | Authoritative Companion data source |
| --- | --- |
| Main Program/Preview tally (`0`/`1`/`2`) | TCP `SUBSCRIBE TALLY` (initial digits + push updates), mapped to inputs via HTTP `GET /api/v1/state` |
| Live per-input/bus push flags & volumes (`Input`, `InputPreview` + `Mix2..Mix4`, `InputDynamic1..4`, `InputPlaying`, `InputAudio`, `InputAudioAuto`, `InputSolo`, `InputMasterAudio`, `InputBusA..GAudio`, `Overlay1..4`, `InputVolume`, `Overlay1..4Any`, `FadeToBlack`, `Recording`, `Streaming`, `External`, `MultiCorder`, `Fullscreen`, `MasterHeadphones`, `MasterAudio`, `BusA..GAudio`, `BusA..GSolo`, `MasterVolume`, `BusA..GVolume`) | Seeded from HTTP `GET /api/v1/state` (or explicit TCP `ACTS <name> [slot]`), then updated via TCP `SUBSCRIBE ACTS` diffs |
| Rich state absent from TCP activators: input UUIDs/titles/slots, Recording `paused` & `elapsed_ms`, per-channel Streaming 1–3 status & `elapsed_ms`, separate Fullscreen 1 vs. Fullscreen 2 flags (TCP `Fullscreen` is combined), Overlay `Previewing` state, Virtual Camera status, Instant Replay state (`recording`, channels A/B, banks, events), media position/remaining/cues, and Preflight freshness/severity | HTTP `GET /api/v1/state` (`ETag` / `If-None-Match`) and `GET /api/v1/diagnostics` |
| **Optional `v1.2.0` extension** — Rundown flags (`RundownActive`, `RundownHold`, `RundownAutoAdvance`, `RundownOvertime`, `RundownFault`) and rundown cue list/titles/timers/over-under variance | Flags via TCP `SUBSCRIBE ACTS` (seeded from HTTP) when `rundown` capability is present; cue metadata and timers via HTTP `GET /api/v1/state` |

### 4.2 Authentication, lifecycle and failure safety

- **Authentication parity:** Support `None`, `Bearer` token (`Authorization: Bearer <token>` on HTTP; `AUTH <token>` on TCP) and `Basic` (`Authorization: Basic <base64(username:password)>` on HTTP; `AUTH <username>:<password>` on TCP). Respect OpenMix's loopback default, `allow_lan_bind`, Host/Origin policy and TCP 3-attempt auth lockout: upon HTTP `401` or TCP `AUTH ER`, transition immediately to Companion `AuthenticationFailure` status and halt automatic credential retries until configuration changes so the module never triggers lockout loops.
- **Secret hygiene:** Mark tokens and passwords as secret Companion config fields; redact credentials from module logs, status messages and dynamic variables.
- **Connection state and reconnect:** Map lifecycle cleanly to Companion instance statuses (`Connecting`, `Ok`, `AuthenticationFailure`, `ConnectionFailure`, `BadConfig`). On TCP or HTTP transport loss, reconnect with bounded exponential backoff plus jitter, re-run `GET /api/v1/version` and auth, re-seed state via `GET /api/v1/state` and `GET /api/v1/diagnostics`, re-subscribe `TALLY` and `ACTS`, refresh dynamic dropdown choices and feedbacks, and **never** replay stale button presses queued while disconnected.
- **Safety boundary:** Companion actions never bypass OpenMix's SPEC-15 live-output protections; `CoreConflict` rejections surface clear non-crashing warnings in Companion logs/status without mutating on-air state.

### 4.3 Actions, feedbacks, preset banks and dynamic variables

Targets support both stable IDs (`InputId` / `CueId` UUIDs) for rename/reorder resilience and 1-based slot numbers for fixed hardware layouts; dropdown choices refresh automatically when studio inputs, buses or rundown cues change. All actions map directly to existing API v1 routes/commands, with `v1.2.0` additive extensions clearly marked.

| Surface | Required v1.2.0 coverage and API v1 binding |
| --- | --- |
| **Actions — Switcher, Overlays & Audio (`v1` baseline)** | **Switcher** (`POST /api/v1/command`, `kind: "function"`): `Cut`, `CutDirect`, `QuickPlay`, `Fade` (and transition effects), `Transition1`–`Transition4`, `PreviewInput`, `ActiveInput`, `FadeToBlack`, `SetFader`, `ReverseTransition`, `CancelTransition` (`Mix` `0..=3`, `FadeToBlack` Main only). **Overlays 1–4** (`kind: "function"`): `OverlayInput1`–`4`, `OverlayInput1In`–`4In`, `OverlayInput1Out`–`4Out`, `OverlayInput1Off`–`4Off`, `PreviewOverlayInput1`–`4`, `OverlayInputAllOff`. **Audio** (`kind: "function"`): `Audio`/`AudioOn`/`AudioOff`, `AudioAuto`/`AudioAutoOn`/`AudioAutoOff`, `Solo`/`SoloOn`/`SoloOff`, `SetVolume` (absolute or `+=`/`-=` step), `AudioBus`/`AudioBusOn`/`AudioBusOff`, `MasterAudio`/`MasterAudioOn`/`MasterAudioOff`, `BusAAudio`–`BusGAudio` (`On`/`Off`/toggle), `BusXSolo`/`BusXSoloOn`/`BusXSoloOff`, `SetMasterVolume`, `SetBusAVolume`–`SetBusGVolume`. |
| **Actions — Outputs, Media, Replay, Titles, Data & PTZ (`v1` baseline)** | **Outputs**: Recording `StartRecording`/`StopRecording`/`StartStopRecording` (`kind: "function"`) + pause/resume via `CoreCommand::SetRecordingPaused` (`kind: "core"`); Streaming (`Channel` `1..=3` or all) `StartStreaming`/`StopStreaming`/`StartStopStreaming`; External `StartExternal`/`StopExternal`/`StartStopExternal`; Virtual Camera `StartVirtualCamera`/`StopVirtualCamera`/`ToggleVirtualCamera` (or `POST /api/v1/outputs/virtual-camera`); **ISO Recorder** `StartIsoRecord`/`StopIsoRecord`/`StartStopIsoRecord` (aliases `StartMultiCorder`/`StopMultiCorder`/`StartStopMultiCorder`); Fullscreen 1 & 2 `Fullscreen`/`FullscreenOn`/`FullscreenOff`, `Fullscreen2`/`Fullscreen2On`/`Fullscreen2Off`. **Media** (`kind: "function"`): `Play`, `Pause`, `PlayPause`, `Restart`, `SetPosition`, `LoopOn`/`LoopOff`, `NextItem`, `PreviousItem`, `SelectIndex`. **Replay**: `ReplayStartRecording`/`ReplayStopRecording`/`ReplayToggleRecording`, `ReplayMarkIn`, `ReplayMarkOut`, `ReplayMarkInOut`, `ReplayMarkCancel`, `ReplayPlay`/`ReplayPause`/`ReplayPlayPause`/`ReplayStop`, `ReplayPlayLastEvent`(`ToOutput`), `ReplayPlayEventByIndex`(`ToOutput`), `ReplayPlayAllEvents`(`ToOutput`), `ReplaySetSpeed`, `ReplayChangeSpeed`, `ReplaySelectCamera`, `ReplaySelectBank`, `ReplaySelectChannel`, `ReplayLive`, `ReplayTransitionToAir`, `ReplayReturnToLive` (or typed `/api/v1/replay/...` routes). **Titles & Data**: `POST /api/v1/titles/{input}/animation` (`intro`, `outro`, `hold`, `hide`, `pause`, `resume`), `DataSourceNextRow`/`DataSourcePreviousRow`/`DataSourceSelectRow`/`DataSourceRefresh` (or `/api/v1/data-sources/{id}/row` and `/refresh`). **PTZ**: `PTZRecallPreset`, `PTZSavePreset`, `PTZHome`, `PTZStop`, `PTZMove*`, `PTZZoom*`, `PTZFocus*` (or `/api/v1/ptz/{input}/...`). |
| **Actions — Optional `v1.2.0` extensions** | Enabled when advertised by `GET /api/v1/version` `capabilities`: **Media Cues** (`JumpToCue`, `NextCue`, `PreviousCue` via `POST /api/v1/command`) and **Rundown** (`RundownGo`, `RundownHold`/`On`/`Off`, `RundownSkip`, `RundownAutoAdvance`/`On`/`Off`, `RundownSelectNext`, `RundownStop` via `POST /api/v1/command` or `/api/v1/rundown/...`). |
| **Feedbacks** | Main & Mix 2–4 Program/Preview tally; Overlay 1–4 On-Air & Previewing; Fade-To-Black; Recording active & paused; Streaming any & per-channel 1–3 state; ISO Recorder (`MultiCorder`); External & Virtual Camera; Fullscreen 1 & Fullscreen 2 individually; Audio Mute/Solo/AFV/Bus routing; Media Playing; Replay Recording/Playing; Preflight warning/error indicator; and (**optional `v1.2.0` `rundown` extension**) Rundown `Running`/`Held`/`Auto-Advance`/`Overtime`/`Fault` and cue `Live`/`Next`. |
| **Preset Banks** | Ready-to-use Stream Deck button banks grouped by operator role: Switcher PVW/PGM & Transitions, Overlays & FTB, Audio Mixer, Outputs & ISO/Safety, Media & Cues, Live Show Rundown (when supported), and Instant Replay. |
| **Dynamic Variables** | Main & Mix 2–4 Program/Preview input title and slot; Overlay 1–4 active titles; Recording status/paused & elapsed timer; Stream 1–3 status & elapsed timers; Master & Bus A–G volume/mute; Program media remaining time & active cue label (when present); Preflight freshness & worst severity; and (**optional `v1.2.0` `rundown` extension**) Rundown status (`IDLE`/`RUN`/`HOLD`), live cue title, next cue title, cue elapsed, cue remaining/overrun, show elapsed, show over/under (`+MM:SS`/`-MM:SS`). |

## 5. Measurable acceptance, regression and release QA

### 5.1 Feature verification

- **Trim & Cue Editor (#25):**
  - Core deterministic unit tests covering mark bounds, sorted non-overlapping skip validation, zero-playable-duration rejection, contiguous skip chaining, cue jumps, playlist per-entry precedence, legacy mark fallback, JSON/TOML round-trip and `relink_media` preservation (including shorter replacement assets).
  - Real FFmpeg A/V integration tests verifying: frame-accurate playback skipping black/tone test spans with zero skipped frames presented and clean audio continuity (no clipped/pop spikes); `-stream_loop -1` disabled when marks/skips exist; `blackdetect` and `silencedetect` proposal accuracy, cancellation and timeout handling on synthetic fixtures; explicit **Stream Copy** vs **Frame-Accurate Re-Encode** exports (with fade-in/out and rejection of fades in stream-copy mode), verified by FFprobe duration/codec/stream checks, atomic cleanup on cancel/disk-full and path-sandbox/in-place-overwrite rejection.
- **Live Show Rundown (#26):**
  - Core state-machine determinism tests covering `GO`, `HOLD` (including timer continuation and non-surprise release after deadline), `SKIP`/unskip, `Auto-Advance` (`AutoOnDuration` and `AutoOnMediaComplete` with trimmed/skipped media), `SelectNext`, `JumpAndGo`, `Stop`, zero-duration chain guard, live cue edits/deletions, missing-input fault isolation, disarmed preset load/recovery, and exact cue/show variance math.
  - Compositor test extending `zero_alloc_tick` to prove the Multiview rundown HUD allocates zero bytes per tick and stays within `HUD_CAPACITY` across layouts and long/non-ASCII titles.
  - Desktop and Web Controller automated tests verifying synchronized rundown controls and timer formatting across `en`, `pt-BR`, `es` and pseudo-locale, strict Web CSP hash verification, responsive widths (`320`–`1366` px), and disconnected lockout without stale command replay.
- **Bitfocus Companion Module (#27):**
  - Manifest/packaging verification against the pinned `@companion-module/base` API 2.x ESM SDK and declared Companion runtime rules, retaining Apache-2.0 licensing with zero Cargo workspace coupling.
  - Automated protocol harness tests against a real OpenMix API server (HTTP/JSON v1 `:8088` + TCP `:8099` only — no WebSocket transport) covering: `None`/`Bearer`/`Basic` auth, bad-credential `AuthenticationFailure` without retry storm, initial state seeding from `GET /api/v1/state` + `GET /api/v1/diagnostics` alongside `SUBSCRIBE TALLY` initial digits and diff-only `SUBSCRIBE ACTS` updates, `ETag`/`If-None-Match` reconciliation for rich fields absent from TCP activators (Recording paused, per-channel Streaming 1–3, separate Fullscreen 1/2, Replay, Preflight, Rundown timers), action dispatch for all mapped v1 routes/functions (including ISO `StartIsoRecord`/`StopIsoRecord`/`StartStopIsoRecord`) and optional `v1.2.0` capability-gated extensions, graceful degradation against servers without `rundown`, `CoreConflict` handling while protected outputs are active, and disconnect/reconnect full state resync with zero stale command replay.

### 5.2 Regression and cross-OS CI

Run the existing `v1.x` release gate on `windows-latest`, `ubuntu-latest` and `macos-15`:
- `cargo fmt --check`, workspace and feature-specific Clippy (`-D warnings`), and full workspace test suite.
- Frozen contract suites: `preset_contract_v1` (verifying unmodified `v1.0.0` and `v1.1.0` presets load cleanly alongside new `v1.2.0` optional fields in JSON and TOML) and `contract_v1` (HTTP/JSON, XML, WebSocket, TCP `:8099`, auth, error envelopes and `X-OpenMix-Api-Version: 1`).
- `i18n_completeness`, bundled OFL glyph coverage and pseudo-localized Desktop/Web layout checks across `en`, `pt-BR` and `es`.
- SPEC-15 live-output safety (`ProtectedOutputs`, `CoreConflict`) and `openmix-recovery` redaction/disarmed-startup regression tests.
- Companion module unit, lint and protocol integration checks in its standalone test suite.

### 5.3 Actual release-candidate QA

Record actual release-candidate QA results separately from this specification (capturing commit SHA, executable digests and platform details):
- **Media workflow QA:** Trim and add skip segments and cues to real video, audio and multi-item playlist files; verify smooth on-air A/V playback across skip cuts; run black/silence detection and accept proposals; export in both Stream Copy and Frame-Accurate Re-Encode (with audio fades) and confirm container, stream, duration and decode integrity with FFprobe and media playback.
- **Rundown QA:** Run a multi-segment live show combining switches, trimmed media auto-advance, overlays, `HOLD` overrun and `SKIP` while confirming synchronized timers and state across Desktop UI, Multiview HUD and Web Controller (including Desktop/Web disconnect and recovery check).
- **Companion QA:** Load OpenMix's packaged first-party module in Bitfocus Companion (local/developer module path), connect to an authenticated OpenMix studio (`Bearer` and `Basic`) over HTTP/JSON v1 and TCP `:8099`, operate a physical Stream Deck or Companion emulator across switcher, audio, overlay, output/ISO and rundown preset banks, verify live tally/activator/variable feedback, test reconnect recovery and confirm protected-output safety rejections.
