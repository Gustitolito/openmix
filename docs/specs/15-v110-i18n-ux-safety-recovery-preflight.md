# Spec 15 — Languages, operator safety, recovery and preflight (`v1.1.0`)

**SPEC-15** · Cycle 2 · Issues [#19](https://github.com/Gustitolito/openmix/issues/19)–[#23](https://github.com/Gustitolito/openmix/issues/23) · Apache-2.0

This document defines acceptance criteria for the [v1.1.0 roadmap](../../ROADMAP.md). It describes intended behavior. Completion requires evidence on the release candidate.

## 1. Scope and compatibility

An operator can change language, prepare a show, go live, and recover work after a crash without accidentally resuming a broadcast. The Desktop and Web Controller share presentation text. The studio remains the single authority on live state.

- Preserve [preset schema v1](../contracts/preset-v1.schema.json) and [API v1](../contracts/api-v1.md), including existing function names, status values, error codes and serialized IDs. Extensions are additive. Preferences and automatic recovery metadata live outside portable presets.
- Keep catalog loading, file operations, probing, network calls and serialization off real-time audio and compositor paths. Background services use bounded work queues, cancellation and finite timeouts. The control loop must continue ticking while storage or a device stalls.
- Use original UI, licensed fonts with redistribution notices, and public interfaces. Follow the [clean-room policy](../CLEAN_ROOM_POLICY.md). Preserve the workspace's safe Rust boundaries.
- Deliver in independently testable increments. Start with catalogs and Web, then Desktop and typography. Apply the same output activity definition to safety, recovery and updates. Preflight and packaging can proceed independently.

## 2. Shared language system (#19)

### Catalog and language selection

1. Embed a versioned UTF-8 catalog in the application. `openmix-i18n` provides typed locale and message identifiers and the same catalog data to both clients. Stable keys describe meaning. Named arguments such as `{input}` may move in a sentence. Substitute once, preserving literal braces and punctuation in argument values.
2. Support `en`, `pt-BR` and `es`. An explicit supported preference wins. Otherwise match the OS language on Desktop or the browser language on Web by primary subtag, case-insensitively. Map Portuguese variants to `pt-BR`, Spanish variants to `es`, and use English when no supported language matches. Handle POSIX locale suffixes. Invalid or unavailable preference storage must leave the UI usable.
3. Provide a persistent Desktop Settings selector and a keyboard-accessible Web selector with recognizable language names. Store Desktop preferences per user and Web preferences per browser origin. Preserve `openmix_ctrl_lang`, including legacy `pt`. A change takes effect without restart, reconnect, loss of focus, reset of mixer controls or mutation of the studio revision. Use stable widget IDs independent of translated text.
4. Cover static labels, accessible names, tooltips, confirmations, validation, notices and dynamic status text. Keep user content, filenames, URLs, protocol values and machine-readable diagnostics intact. Format quantities for display only. The language of operator controls must never alter titles or program video.
5. Serve the controller with the existing restrictive CSP. Embed only trusted catalog data, encode it for its HTML context, and calculate SHA-256 hashes over the final script and style as parsed with normalized line endings. Render substitutions as text. No runtime translation service, inline event handlers or CSP relaxation.

### Acceptance

- Run `i18n_completeness` on CI. Reject missing, extra, duplicate, malformed or blank entries, invalid placeholder syntax and mismatched argument names or counts. Exercise reordered arguments, non-recursive substitution and a negative fixture for each failure.
- Bundle redistributable proportional and monospaced Latin fonts with their license notices. Replace ASCII-only assertions with glyph checks against the actual installed font chains for every catalog, including accents, punctuation and symbols. Include decomposed accent samples and the pseudo-locale. Missing glyphs must fail CI.
- Exercise language changes and persistence across restart, reset and preset load, including legacy Web preferences, disabled storage and unsupported regions. Check the actual HTTP body and CSP hashes. Test dynamic controls and user-supplied text resembling markup. Keep authorization and WebSocket behavior unchanged.
- Pseudo-localize with accents, delimiters and at least 30% expansion of representative strings while preserving arguments. In CI verify actionable bounds and clipping in the layouts below. A successful lookup alone does not prove that a button is usable.

## 3. Operator safety and UI audit (#20)

### Activity and destructive actions

A protected output includes any stream connecting, live or reconnecting, Program recording (including paused), active ISO recording, or an enabled virtual camera. Include pending starts and stops until the backend confirms inactivity. Active external output, either fullscreen output and replay capture each independently trigger the same protection, including suppression of update checks.

| Trigger | Required behavior |
| --- | --- |
| Window close, quit shortcut, new/reset session, open/replace preset, restore recovery | Check live activity independently of unsaved changes. Name the action and affected outputs. Default to Cancel. Require explicit confirmation before any interruption. |
| Dirty session | Preserve Save, Discard and Cancel. Saving alone grants no permission to interrupt outputs. Cancelled or failed saves abort the pending action. |
| Delayed file picker, save completion or queued command | Recheck immediately before executing. A changed target, session or newly active output invalidates prior consent. Consume confirmation once. |
| Shortcut, named function or remote core dispatch | Enforce the same protection at the authoritative command boundary. If confirmation cannot be collected, reject a destructive request while protected with a structured error. Preserve ordinary on-air controls and explicit stop commands. |
| Confirmed replacement | Validate the candidate before interrupting the current show. Stop affected outputs through normal shutdown, including recording finalization. If shutdown fails, report it and hold replacement. |

Cancellation, Escape, modal close and repeated key events must never imply consent. Rejection preserves inputs, routes, dirty state and running outputs. Test clean and dirty sessions for each output alone and combined, including activation during a pending action. Exercise remote and local paths. Apply the guard to `ResetStudio`, `OpenPreset` (core `LoadPreset`) and their UI equivalents. While protected, reject `RemoveInput` when the input feeds an active route, directly or via Program, layers, overlays, ISO or replay. Require the operator to reroute or stop that output first. Preserve existing local Program removal safeguards even when no output is running. Saving, switching and unrelated input edits remain available.

For a valid remote command rejected by this guard, reuse `CoreConflict` in the v1 error envelope (HTTP 409 in strict mode, existing 500 mapping in legacy compatibility mode). Keep the existing error framing on other transports. Authentication, input validation and path restrictions still apply before disclosing live state.

### Layout matrix

Test Desktop at 1920×1080, 1280×720 and 1024×640 logical layouts, and Web at narrow phone, tablet and desktop widths. Vary native scale at 100%, 125%, 150% and 200% separately from application zoom. Include all languages and expanded text. Record viewport, scale and evidence for failures.

- Verify the transition bar, Preview/Program tally, input rack, mixer, footer, settings, modal actions and recovery/preflight screens. Critical text and actions remain accessible via reflow or scrolling. Show full truncated names on focus or hover.
- Verify visible keyboard focus, logical Tab order, modal focus containment and return, touch operation without hover, and tally cues independent of color. Show actionable errors and a distinct disconnected state. Disable unavailable remote actions and never replay stale commands on reconnect.

## 4. Automatic recovery (#21)

### Write lifecycle

- Capture immutable snapshots after persistent edits. Coalesce bursts after a short idle period and bound the maximum delay during sustained editing. Ignore clocks, meters, health polls and transport progress. An already dirty session can change again. Keep at most one write and the latest pending snapshot per session.
- Build a recovery copy using `StudioPreset::from_snapshot` on a background worker. Autosave never marks the preset saved, changes its path, overwrites an operator file or clears `preset_dirty`.
- Sanitize the copy **before** writing anything. Omit credentials, authorization headers, URL userinfo, private endpoints containing tokens or stream keys, SRT passphrases, PTZ passwords and Call secrets. Disable affected connections until explicitly reconfigured. Preserve a valid, reloadable preset. Apply the same confidentiality to temporary files, errors and logs.
- Use a private per-user directory outside the API file sandbox. Isolate concurrent sessions. Write a unique sibling temporary file, flush and sync it, then atomically publish it. Rotate bounded generations only after success, retaining a prior good copy. Honor the reader's size limit. Never follow untrusted links or promote incomplete files.
- Tie work to the originating session and generation. A late completion cannot recreate discarded recovery, overwrite a newer generation or masquerade as a new session. Clean save and deliberate close retire only resolved work. A storage error leaves prior recovery available and surfaces a nonblocking warning.

### Startup and acceptance

1. On an interrupted session, present time and source for the newest valid generation. Fall back on corruption and explain the fallback. Offer **Restore** and **Discard**. Keep unresolved data until completion is acknowledged. An unattended launch never accepts recovery on the operator's behalf.
2. Restore through the validated v1 loader as a new unsaved session without the earlier save target. Start **disarmed**. Streaming, recording, ISO, replay capture, virtual camera, fullscreen and external outputs remain off. Suppress stale status events, queued starts, startup flags and automatic reconnects from the interrupted session. Require fresh explicit actions to resume outputs.
3. Test abrupt termination during each publication step, disk full, access denied, corrupt newest file, generation rotation, repeated edits, delayed writes after discard, concurrent instances and restore failures. Check sentinel credentials across every persisted byte and diagnostic. Verify ticking during a stalled write and inject a delayed live notification after restore. Confirm zero output starts and no unintended reconnects.

## 5. Broadcast preflight and relinking (#22)

The Desktop panel and authenticated `GET /api/v1/diagnostics` share the same cached assessment. Add a `preflight` object with assessment revision, freshness and checks. Each check carries a stable code, severity, affected item ID when applicable and safe structured details. Localize explanations in the client. Remote diagnostics exclude paths, credentials, headers and raw subprocess output. Existing fields keep their meanings.

| Check | Evidence and action |
| --- | --- |
| Media | Test readability of local input, stinger and title dependencies. Distinguish missing, inaccessible and unsupported assets. Offer file or folder relinking. |
| Devices | Compare configured stable video and audio IDs with a fresh, non-disruptive inventory. Distinguish missing, busy, permission denied and unknown. Never steal a live device. |
| Recording | Verify destination writability without overwriting files. Reuse the recorder's disk policy, currently below 512 MiB for start failure and below 2 GiB for warning. Check Program and ISO destinations. |
| Encoding | Report bundled FFmpeg/FFprobe availability, selected codec and backend, hardware/software fallback and known capacity limits. Show unknown headroom when unmeasured. A listed encoder does not establish available sessions. |

Run bounded probes asynchronously. Refresh on demand and invalidate stale results after configuration changes. A pending, stale or timed-out probe cannot report a pass. Polling diagnostics must never initiate expensive work. Retain existing start-time safety checks.

A relink targets a stable item ID. Validate the replacement, preview affected matches for folders, and require explicit selection for ambiguous names. Preserve unaffected IDs, timing, routing and metadata. Apply validated changes together, mark dirty and recheck. Cancellation, stale targets and failures leave the show unchanged. Refuse the entire batch if any target feeds Program, an active transition or overlay, ISO, replay, external, virtual camera or fullscreen output. Recheck dependencies at commit time. Explain which route must be cleared before retrying. Never queue a deferred replacement. Test duplicate basenames, unreadable files, device removal, disk boundaries, encoder unavailability and API redaction with deterministic fixtures.

## 6. Distribution and updates (#23)

- Publish only intended MSI, ZIP, DEB, AppImage, Linux/macOS tarballs, DMG and `SHA256SUMS.txt`. Exclude WiX debug symbols (`.wixpdb`) and intermediate files from upload and publication. Check that every binary has exactly one matching checksum and that all checksums verify.
- A per-user, default-off option enables asynchronous checks for a newer stable GitHub release. Compare semantic versions. Use bounded timeouts and minimal requests. Never install automatically. While any protected output is active, do not initiate checks or present results. Cancel or suppress in-flight work if a show starts. Recheck consent and activity before notification. Test opt-out, active output, late response, offline, malformed response, prerelease and version ordering.
- Prepare, validate and track winget, Flathub (`io.github.gustitolito.OpenMix`) and Homebrew Cask submissions separately using published hashes. Record submission and acceptance independently. External review does not block tagging.

## 7. Release evidence

Run formatting, workspace and feature-specific Clippy, workspace tests, `preset_contract_v1`, `contract_v1`, catalog, glyph and expanded-layout tests on Windows, Linux and macOS. Require independent review of clean-room compliance, concurrency, shutdown and regression coverage. Record the candidate commit and executable digest for Desktop and Web verification. Exercise active outputs, cancel and recovery on hardware. Confirm recording integrity with FFprobe and decode checks. Record actual results separately from this specification.
