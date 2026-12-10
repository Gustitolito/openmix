# Spec 08 — Built-in Mobile/Tablet Web Controller (`openmix-api`)

- **Document ID:** `SPEC-08`
- **Crate:** `crates/openmix-api` (plus optional CLI ergonomics in `crates/openmix-app`)
- **Status:** Draft v1.0 (`v0.3.0` Milestone — Issue `#5`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]`, `clippy::pedantic` clean, `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

`openmix-api` serves a responsive, touch-first mobile and tablet live-production Web Controller directly from the studio's existing HTTP + WebSocket listener (`127.0.0.1:8088` or LAN bind) with **zero external CDN dependencies** and **zero proprietary web assets**.

1. **Zero Proprietary Assets & Dependencies:** Single embedded HTML/CSS/JS file (`crates/openmix-api/src/http/controller.html`) included via `include_str!`. Zero external scripts, fonts, stylesheets, or tracking.
2. **All Capabilities Unconditionally Exposed:** Full access to Preview/Program switching across `Mix 1..4`, Cut / Quick Transitions `T1..T4` / FTB, all `4` Overlay channels, Master + `Bus A..G` + Audio Input faders/Mute/Solo/AFV, and `REC` / `STREAM` / `ISO` / `EXT` / `FS` transport controls.
3. **Zero-Trust Security Parity:** Strict Content Security Policy (`sha256` script & style hashes), zero secrets embedded in HTML, XSS-safe DOM updates (`textContent` / programmatic nodes only, never `innerHTML` with studio strings), DNS-rebinding protection preserved, and authenticated WebSocket ticket handoff without putting credentials in URL query strings.

---

## 1. HTTP & WebSocket Endpoints

### 1.1 Controller Shell Routes (Secret-Free Static Shell)

- `GET /controller`, `GET /controller/`, `GET /web`:
  - Returns `200 OK` with `Content-Type: text/html; charset=utf-8` serving `controller.html`.
  - Accessible without prior `Authorization` header (contains zero state or credentials) so mobile browsers load the login/connect UI cleanly when `AuthMode` is `BearerToken` or `Basic`.
- `GET /`:
  - Redirects (`307 Temporary Redirect`) to `/controller`.
- **Mandatory Security Headers on HTML Responses:**
  - `Content-Security-Policy`:
    `default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; script-src 'sha256-<SCRIPT_SHA256>'; style-src 'sha256-<STYLE_SHA256>'; connect-src 'self' ws://<HOST> wss://<HOST>; img-src 'self' data:`
    *(Inline `<script>` and `<style>` hashes computed at runtime/LazyLock over `\r\n`-normalized content using `sha2::Sha256` + base64; `<HOST>` derived from the validated `Host` header).*
  - `X-Content-Type-Options: nosniff`
  - `Referrer-Policy: no-referrer`
  - `Cache-Control: no-store`

### 1.2 Auth Discovery & Short-Lived WebSocket Tickets

1. **`GET /api/v1/controller/auth-info`** (public, zero secrets):
   - Returns `200 OK`:
     ```json
     {
       "auth_required": true,
       "scheme": "bearer"
     }
     ```
     (`"scheme"` is `"none" | "bearer" | "basic"`).
2. **`POST /api/v1/ws-ticket`** (protected by `authorize` middleware):
   - Requires valid `Authorization: Bearer ...` or `Authorization: Basic ...` whenever `auth.mode != AuthMode::None`.
   - Generates a 256-bit CSPRNG opaque ticket (`ticket`), stores `Sha256(ticket)` with a `30 s` TTL in a bounded server-side ticket table (max `64` pending entries; expired entries purged on every issue/verify; oldest evicted if full), and returns:
     ```json
     { "ticket": "<opaque>", "expires_in_secs": 30 }
     ```
3. **`GET /api/v1/ws` Authentication Update:**
   - Continues to require `Authorization` header when `auth.mode != AuthMode::None`, **EXCEPT** when the upgrade request presents a valid, unexpired, single-use `Sec-WebSocket-Protocol` entry `openmix-ticket.<ticket>` (verified in constant time via `Sha256` + `subtle::ConstantTimeEq` and consumed atomically).
   - Unauthenticated `GET /api/v1/ws` without a valid header or valid ticket MUST continue returning `401 Unauthorized` + `WWW-Authenticate`.
   - `WebSocketUpgrade::protocols(["openmix-v1"])` negotiates `"openmix-v1"` without ever echoing `"openmix-ticket.<ticket>"` in response headers.

### 1.3 LAN Binding Host Validation (`RequestPolicy`)

When `ApiConfig::http_bind.ip().is_unspecified()` (`0.0.0.0` or `[::]`) and `allow_lan_bind == true`:
- `listen_http` attaches the accepted TCP socket's `local_addr().ip()` as a request extension (`LocalSocketIp(IpAddr)`).
- `RequestPolicy::allows_host` permits loopback, explicitly configured `http_allowed_hosts`, OR an IP literal `host_ip(host)` equal to the connection's `LocalSocketIp` (matching the LAN interface the tablet/phone actually connected to, while still rejecting arbitrary hostnames like `evil.com` with `403 Forbidden` to prevent DNS rebinding).

---

## 2. Web Controller Functional & UI Contract (`controller.html`)

### 2.1 Connection, Auth & Localization
- **Auto-detect Language:** Defaults to `PT-BR` when `navigator.language` starts with `pt`, otherwise `EN`, with one-tap `PT / EN` toggle persisted in `localStorage` (`openmix_ctrl_lang`).
- **Authentication Flow:**
  1. Queries `/api/v1/controller/auth-info`.
  2. If `auth_required` is `false`, opens WebSocket `/api/v1/ws` directly.
  3. If `auth_required` is `true`, restores stored `Authorization` header from `sessionStorage` (if present) or displays a clean sign-in card (Bearer Token field or Basic Username + Password).
  4. Validates credentials via `POST /api/v1/ws-ticket` (obtaining `ticket`), then opens `new WebSocket(wsUrl, ["openmix-v1", "openmix-ticket." + ticket])`.
  5. Provides a `Lock / Disconnect` action that clears `sessionStorage` and closes the WebSocket.
- **Reconnection:** Exponential backoff (`500 ms` -> `5000 ms`), requesting a fresh `ws-ticket` before every reconnect when authenticated, and updating connection badge (`LIVE` / `RECONNECTING` / `OFFLINE`).

### 2.2 Live State Synchronization
- Subscribes on `/api/v1/ws` with `{"type":"subscribe","streams":["events","tally","meters"],"meter_interval_ms":50}`.
- Renders full initial `"snapshot"` (`snapshot` + `meters`), applies incremental `"event"`, `"tally"`, and `"meters"` updates, and triggers a clean `GET /api/v1/state?meters=true` refresh if an uncommon structural event requires resync.

### 2.3 Touch-Friendly Layout (`>= 44x44 px` tap targets)
Uses the OpenMix Broadcast Dark palette (`#121316` background, `#1A1C20` panels, `#22252B` cards, `#E53935` Program/ON AIR, `#2E7D32` Preview, `#FFB300` Overlay Preview):
1. **Top Status & Output Bar:**
   - Connection pill, Active Mix selector (`M1`, `M2`, `M3`, `M4`), `REC` / `STREAM` / `ISO` / `EXT` / `FS` status toggles, `PT/EN` toggle, `Lock` button.
2. **Transition & Overlay Deck:**
   - Large `CUT` button (`Cut`), `T1..T4` Quick Transition buttons (`Transition1..4` showing effect + ms + live progress), `FTB` toggle (`FadeToBlack`, pulsing when active).
   - 4 Overlay channel pills (`1`, `2`, `3`, `4`) color-coded Amber/Blue/Cyan/Purple showing `OFF` / `PRV` / `ON AIR` and dispatching `OverlayInput1..4` (using active Mix preview if unassigned).
3. **Switcher Input Grid:**
   - Responsive grid of inputs sorted by `slot` (`1..N`), showing `#slot`, title, category color dot, `ON AIR` / `PRV` / `OVR` tally badge, live mini stereo meter bar, and quick `PRV` (tap) / `PGM` (double-tap or `Direct Cut` safety toggle) action.
4. **Audio Mixer Section (tabbed on phones, side-by-side/bottom on tablets):**
   - `Master`, `Bus A..G`, and audio-capable inputs (`audio.has_audio == true`).
   - Touch fader (`0..=100` quartic perceptual dB display `0.0 dB`..`-inf`), live dual L/R meter bars, `M` (Mute), `S` (Solo), and `AFV` (inputs) toggles.
   - Fader drag messages are throttled (`~40 ms`) with a guaranteed final commit on pointer release.

---

## 3. Acceptance Criteria

1. `GET /controller` and `GET /web` return `200 OK` HTML with strict SHA-256 CSP, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store`, and zero external URLs/CDNs.
2. `POST /api/v1/ws-ticket` returns `401` when unauthenticated and issues single-use, 30s-TTL tickets when authenticated; `/api/v1/ws` accepts `openmix-ticket.<ticket>` via `Sec-WebSocket-Protocol` once (rejecting reuse and invalid/expired tickets with `401`), while preserving `401` for unauthenticated plain `/api/v1/ws` requests.
3. Binding `0.0.0.0:0` with `allow_lan_bind = true` accepts requests whose `Host` IP matches the accepted local socket IP while still rejecting foreign hostnames/hosts with `403`.
4. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass cleanly on Windows and Linux.
