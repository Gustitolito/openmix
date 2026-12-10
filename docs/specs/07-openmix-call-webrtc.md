# Spec 07 — OpenMix Call: Self-Hosted WebRTC Remote Guests & Automatic Mix-Minus

- **Document ID:** `SPEC-07`
- **Crates:** `crates/openmix-call-server` (new), `crates/openmix-core`, `crates/openmix-audio`, `crates/openmix-video`, `crates/openmix-api`, `crates/openmix-ui`, `crates/openmix-app`
- **Deployment Artifacts:** `deploy/openmix-call/` (`Dockerfile`, `docker-compose.yml`, `.env.example`, `turnserver.conf.template`, `README.md`)
- **Status:** Draft v1.0 (`v0.2.0` Milestone — Issue `#6`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`unsafe_code = "warn"`, `missing_debug_implementations = "warn"`, `clippy::all` & `clippy::pedantic` clean, `#![forbid(unsafe_code)]` across all pure-Rust modules)

---

## 0. Scope & Clean-Room Invariants

**OpenMix Call** enables live remote guests to join an OpenMix Studio production directly from any modern web browser (Chrome, Edge, Firefox, Safari on desktop or mobile) with **zero client install**, **end-to-end DTLS-SRTP media encryption**, **live Program/Preview return video**, **real-time Tally indicators**, and **automatic per-caller Mix-Minus audio** so guests hear everyone in the production except themselves.

### 0.1 Clean-Room Invariants

1. **100% Public Standards:** Built exclusively on public IETF/W3C specifications: WebRTC 1.0 (W3C), ICE (RFC 8445), STUN (RFC 8489), TURN (RFC 8656) & TURN REST ephemeral HMAC-SHA1 credentials (`draft-uberti-behave-turn-rest`), DTLS-SRTP (RFC 5764), RTP/RTCP (RFC 3550), RTP H.264 payload format (RFC 6184), RTP Opus payload format (RFC 7587), Opus codec (RFC 6716), WebSocket (RFC 6455), and HTTP/JSON.
2. **Unconditionally Unlocked & Self-Hostable:** Zero guest-count licensing tiers, zero SaaS lock-in, zero watermarks. Any operator can self-host `deploy/openmix-call/` on a generic Linux VPS behind HTTPS in minutes.
3. **Zero Secrets or Personal Infrastructure in Public Repo:** No personal domains, VPS IP addresses, API keys, TURN secrets, or live invite tokens may ever appear in source code, presets, tests, logs, or `Debug` output.
4. **Pure-Rust Cross-Platform CI Discipline:** All Rust crates MUST compile and pass tests on both `windows-latest` (`x86_64-pc-windows-msvc`) and `ubuntu-latest` (`x86_64-unknown-linux-gnu`) without requiring C++ `libwebrtc`, OpenSSL headers, or extra system C audio libraries.
5. **Acyclic Crate Dependency Graph Preserved:**
   - `openmix-call-server` is a standalone workspace crate (depends only on `axum`, `tokio`, `serde`, `hmac`, `sha1`, `subtle`, etc. — no dependency on GPU/audio/video crates).
   - `openmix-core` owns canonical Call config/status/command types.
   - `openmix-audio` owns lock-free real-time Mix-Minus taps without knowing about WebRTC.
   - `openmix-video` owns WebRTC peer media transport, signaling client, Opus audio bridge, and single-encode return-video fan-out, communicating with `openmix-audio` exclusively through `AudioBridgeFactory` traits.
   - `openmix-app` wires `AudioBridge`, `VideoEngine`, `CoreEngine`, `openmix-api`, and `openmix-ui`.

---

## 1. System Topology & Security Model

```mermaid
flowchart LR
    subgraph Guest["Remote Guest Browser (Zero Install)"]
        GW["Embedded Guest Web App\n(Camera/Mic + Return Video + Tally)"]
    end

    subgraph VPS["Self-Hosted VPS (deploy/openmix-call)"]
        PROXY["Existing HTTPS Reverse Proxy\n(TLS 443 -> 127.0.0.1:8910)"]
        SRV["openmix-call-server\n(REST + WSS Signaling + Static UI)"]
        TURN["coturn STUN/TURN\n(UDP/TCP 3478 + Relay UDP Range\nEphemeral HMAC-SHA1 Auth)"]
        PROXY --> SRV
    end

    subgraph Studio["OpenMix Studio (Windows / Linux)"]
        CORE["openmix-core\n(Call State & Tally)"]
        VID["openmix-video\n(WebRTC Peers + Return H.264 Fan-Out\n+ Opus Codec)"]
        AUD["openmix-audio\n(Lock-Free RT Mix-Minus Taps)"]
        UI["openmix-ui / openmix-api\n(Call Manager + Copy Link)"]
    end

    GW <-->|"HTTPS / WSS Signaling"| PROXY
    VID <-->|"HTTPS / WSS Signaling"| PROXY
    GW <-->|"DTLS-SRTP Media (Direct P2P via STUN\nor Relayed via TURN)"| VID
    GW -.->|"ICE / TURN Relay"| TURN
    VID -.->|"ICE / TURN Relay"| TURN
    AUD <-->|"Lock-Free PCM Ring Buffers\n(Ingest + Per-Caller Mix-Minus)"| VID
    CORE <-->|"Commands / Telemetry / Tally"| VID
    UI <--> CORE
```

### 1.1 Security & Authentication Rules

1. **No Unauthenticated Room Creation or Media Publishing:**
   - Studio REST endpoints (`/api/v1/rooms/**`) require `Authorization: Bearer <HOST_API_KEY>`, verified in constant time (`subtle::ConstantTimeEq`). Missing or invalid credentials MUST return `401 Unauthorized`.
   - If `HOST_API_KEY` is unset or shorter than 24 characters on startup, `openmix-call-server` MUST fail closed and refuse to start (unless `--dev-insecure-ephemeral-key` is explicitly passed for local automated tests).
2. **Unguessable Revocable Per-Guest Tokens:**
   - Each guest slot receives a 128-bit CSPRNG URL-safe base64 token (`guest_token`, 22 chars) and a separate `host_token` per room.
   - Rotating a slot token (`POST /api/v1/rooms/{room_id}/slots/{slot_id}/rotate`) invalidates the prior token immediately and closes any active WebSocket session for that slot with close code `4003` (`Token rotated`).
   - Deleting a slot or room closes active WebSocket sessions immediately.
3. **No Tokens in WebSocket Query Strings or Logs:**
   - Both `/ws/studio` and `/ws/guest` authenticate via their **first WebSocket text frame** (`StudioAuth` / `GuestAuth`) within a 5-second auth timeout (closing with `4001` on timeout/failure), preventing token leakage into Nginx/proxy access logs.
   - Note: `GET /join/{guest_token}` serves the HTML shell; `/api/v1/guest/bootstrap` accepts the token in `X-Guest-Token` header or JSON POST body (`POST /api/v1/guest/bootstrap`) to keep sensitive credentials out of reverse-proxy URL logs wherever possible.
4. **Ephemeral TURN Credentials Only (No Open Relay):**
   - `openmix-call-server` derives short-lived TURN credentials using RFC/TURN-REST HMAC-SHA1:
     - `username = "<unix_expiry_secs>:<slot_id_or_studio>"`
     - `credential = base64(HMAC-SHA1(TURN_SHARED_SECRET, username))`
   - Default TTL: `21600` seconds (6 hours), configurable via `TURN_CREDENTIAL_TTL_SECS`.
   - `coturn` configuration MUST set `use-auth-secret`, `no-cli`, `no-multicast-peers`, and `denied-peer-ip` for `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `::1`, `fc00::/7`, `fe80::/10` to prevent SSRF/LAN pivoting through the TURN server.
5. **Secret Redaction in OpenMix Studio:**
   - `CallServerSettings.host_api_key`, `CallRuntimeStatus.join_url`, and TURN credentials MUST be redacted in `Debug` implementations (`"<REDACTED>"`) and MUST NOT be persisted in shareable `.omx` preset files.
6. **Input Validation & Resource Bounds:**
   - Bounded rooms (`MAX_ROOMS`, default `64`), bounded slots per room (`MAX_SLOTS_PER_ROOM`, default `16`), bounded WebSocket frame size (`64 KiB`), bounded display name length (`64` UTF-8 chars, HTML-escaped in Guest UI), and idle room expiration (`ROOM_IDLE_TTL_SECS`, default `14400` = 4 hours when no studio or guest is connected).

---

## 2. `openmix-call-server` Specification (`crates/openmix-call-server`)

### 2.1 Environment Configuration

| Variable | Required | Default | Description |
|---|---|---|---|
| `CALL_BIND_ADDR` | No | `127.0.0.1:8910` | HTTP/WS bind address (keep loopback behind reverse proxy) |
| `CALL_PUBLIC_URL` | Yes (prod) | `http://127.0.0.1:8910` | Public HTTPS base URL used to construct `join_url` (e.g. `https://call.example.com`) |
| `HOST_API_KEY` | Yes | — | Master Bearer key (`>= 24` chars) for Studio REST API |
| `STUN_URLS` | No | `stun:stun.l.google.com:19302` | Comma-separated STUN URLs |
| `TURN_URLS` | No | *(empty)* | Comma-separated TURN URLs (e.g. `turn:call.example.com:3478?transport=udp,turn:call.example.com:3478?transport=tcp`) |
| `TURN_SHARED_SECRET` | If `TURN_URLS` set | — | Shared HMAC-SHA1 secret matching `coturn` `static-auth-secret` |
| `TURN_CREDENTIAL_TTL_SECS` | No | `21600` | Ephemeral TURN credential validity window |
| `MAX_ROOMS` | No | `64` | Maximum concurrent rooms |
| `MAX_SLOTS_PER_ROOM` | No | `16` | Maximum guest slots per room |
| `ROOM_IDLE_TTL_SECS` | No | `14400` | Automatic cleanup TTL for abandoned rooms |

### 2.2 HTTP API Contract

1. **`GET /healthz`** (Public, no auth, no secrets):
   - Response `200 OK`:
     ```json
     { "status": "ok", "service": "openmix-call-server", "version": "0.2.0", "rooms": 1, "connected_guests": 2 }
     ```
2. **`POST /api/v1/rooms`** (`Authorization: Bearer <HOST_API_KEY>`):
   - Body: `{ "label": "Studio Main", "max_slots": 8 }` (all optional).
   - Response `201 Created`:
     ```json
     {
       "room_id": "rm_...",
       "host_token": "ht_...",
       "label": "Studio Main",
       "max_slots": 8,
       "ws_studio_url": "wss://call.example.com/ws/studio"
     }
     ```
3. **`GET /api/v1/rooms/{room_id}`** (`Authorization: Bearer <HOST_API_KEY>`):
   - Returns room metadata and slot summary (`slot_id`, `label`, `connected`, `guest_display_name`, `join_url`).
4. **`DELETE /api/v1/rooms/{room_id}`** (`Authorization: Bearer <HOST_API_KEY>`):
   - Closes room, kicks all connected guests and studio sockets, returns `204 No Content`.
5. **`POST /api/v1/rooms/{room_id}/slots`** (`Authorization: Bearer <HOST_API_KEY>`):
   - Body: `{ "label": "Guest 1" }`.
   - Response `201 Created`:
     ```json
     {
       "slot_id": "sl_...",
       "label": "Guest 1",
       "guest_token": "<22-char-urlsafe>",
       "join_url": "https://call.example.com/join/<guest_token>"
     }
     ```
6. **`POST /api/v1/rooms/{room_id}/slots/{slot_id}/rotate`** (`Authorization: Bearer <HOST_API_KEY>`):
   - Invalidates old `guest_token`, disconnects any active guest on that slot, returns updated `{ "slot_id", "guest_token", "join_url" }`.
7. **`DELETE /api/v1/rooms/{room_id}/slots/{slot_id}`** (`Authorization: Bearer <HOST_API_KEY>`):
   - Disconnects guest and deletes slot, returns `204 No Content`.
8. **`POST /api/v1/guest/bootstrap`** (Public endpoint authenticated by JSON body `{ "token": "<guest_token>" }`):
   - Validates `guest_token` in constant time against active slots. Returns `401` if invalid/revoked.
   - Response `200 OK`:
     ```json
     {
       "room_label": "Studio Main",
       "slot_id": "sl_...",
       "slot_label": "Guest 1",
       "ws_url": "wss://call.example.com/ws/guest",
       "ice_servers": [
         { "urls": ["stun:call.example.com:3478"] },
         { "urls": ["turn:call.example.com:3478?transport=udp", "turn:call.example.com:3478?transport=tcp"], "username": "...", "credential": "..." }
       ]
     }
     ```
9. **`GET /` and `GET /join/{token}`**:
   - Serves the embedded single-file responsive Browser Guest Web App (`text/html; charset=utf-8`, strict `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`).

### 2.3 WebSocket Signaling Protocol (`v = 1`)

All messages are UTF-8 JSON objects tagged by `"type"` (snake_case):

- **Handshake:**
  - Studio → Server: `{"type":"studio_auth","room_id":"...","host_token":"..."}`
  - Server → Studio: `{"type":"auth_ok","role":"studio","room_id":"...","ice_servers":[...],"slots":[...]}`
  - Guest → Server: `{"type":"guest_auth","token":"...","display_name":"Maria"}`
  - Server → Guest: `{"type":"auth_ok","role":"guest","room_id":"...","slot_id":"...","slot_label":"Guest 1","studio_online":true,"ice_servers":[...]}`
  - Server → Either (on failure): `{"type":"auth_error","message":"..."}` followed by WS close.
- **Presence & Lifecycle:**
  - Server → Studio: `{"type":"guest_joined","slot_id":"...","display_name":"Maria"}`
  - Server → Studio: `{"type":"guest_left","slot_id":"...","reason":"disconnected"}`
  - Server → Guest: `{"type":"studio_presence","online":true}`
  - Studio → Server: `{"type":"kick_guest","slot_id":"...","reason":"Removed by director"}`
- **WebRTC Negotiation (Relayed between Studio and specific `slot_id`):**
  - **Offerer Role:** The **Studio** is always the **SDP Offerer** once `guest_joined` is received (or on ICE restart). This guarantees deterministic codec ordering (H.264 Constrained Baseline/Main + Opus 48kHz stereo/mono) and zero glare!
  - Studio → Guest (via Server): `{"type":"offer","slot_id":"...","sdp":"v=0..."}`
  - Guest → Studio (via Server): `{"type":"answer","slot_id":"...","sdp":"v=0..."}`
  - Bidirectional (via Server): `{"type":"ice_candidate","slot_id":"...","candidate":"...","sdp_mid":"0","sdp_mline_index":0}`
- **Live Broadcast Controls:**
  - Studio → Guest: `{"type":"tally","slot_id":"...","state":"off"|"preview"|"program"}`
  - Guest → Studio: `{"type":"media_state","slot_id":"...","audio_muted":false,"video_muted":false}`
  - Studio → Guest: `{"type":"director_cue","slot_id":"...","text":"You are up next in 10 seconds"}`
  - Keepalive: `{"type":"ping","ts_ms":...}` / `{"type":"pong","ts_ms":...}`

### 2.4 Embedded Browser Guest Web App UX Requirements

- **Pre-Join Lobby:**
  - Camera preview (`getUserMedia` with echoCancellation: true, noiseSuppression: true, autoGainControl: true — browser AEC acts as a second safety layer alongside Studio Mix-Minus!).
  - Camera, Microphone, and Audio Output (where `setSinkId` is supported) dropdown selectors.
  - Display Name input + real-time local mic level bar + **Join Call** button.
  - Bilingual UI (Portuguese / English toggle, auto-detected from `navigator.language`).
- **In-Call Live Stage:**
  - Full-viewport **Return Program Video** (`<video playsinline autoplay>`), with draggable/corner self-view PiP.
  - Prominent **Tally Frame Border & Top Pill**:
    - `off`: subtle dark slate (`STANDBY`)
    - `preview`: bright green border + `PREVIEW — PREPARE-SE` / `PREVIEW — STANDBY`
    - `program`: bright red border + `NO AR / ON AIR`
  - Bottom control dock: Mic Mute, Camera Off, Device Settings popover, Connection Quality badge (RTT ms, packet loss %, resolution/fps), and Leave Call button.
  - Automatic WebSocket & WebRTC reconnect if the studio restarts or guest switches Wi-Fi/4G.
  - Zero external CDN dependencies (100% self-contained HTML/CSS/JS embedded in binary so it works on isolated LANs and strict CSP!).

---

## 3. Core Domain State (`crates/openmix-core`)

### 3.1 New Input Kind & Source Config

Extend `InputKind` with `InputKind::Call` (`is_time_based = false`, `default_has_audio = true`, `default_auto_mix = false` — remote guests default to manual/persistent audio or explicit AFV toggle; wait: let's set `default_auto_mix = false` so the director can talk to guests cleanly or let the operator enable AFV when desired!).

Add to `InputSourceConfig`:

```rust
Call(CallSourceConfig)
```

Where:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallVideoPreset {
    /// 640x360 @ 30 fps (~600 kbps) — lowest upload bandwidth.
    Low360p30,
    /// 960x540 @ 30 fps (~1_100 kbps) — balanced multi-guest return.
    Standard540p30,
    /// 1280x720 @ 30 fps (~1_800 kbps) — crisp studio return (default).
    #[default]
    High720p30,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CallReturnAudio {
    /// Target bus audio minus this caller's own input contribution (zero echo).
    MixMinus { bus: AudioBusId },
    /// Direct bus audio without excluding this caller (advanced/monitoring use).
    Bus { bus: AudioBusId },
    /// Silence sent to caller.
    Muted,
}

impl Default for CallReturnAudio {
    fn default() -> Self {
        Self::MixMinus { bus: AudioBusId::Master }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSourceConfig {
    /// Base HTTPS/HTTP URL of the self-hosted openmix-call-server (no trailing slash).
    pub server_url: String,
    /// Optional explicit room ID (empty => Studio uses/creates its active session room).
    pub room_id: String,
    /// Optional explicit slot ID (empty => allocated automatically on activation).
    pub slot_id: String,
    /// Friendly caller slot label (e.g., "Guest 1").
    pub label: String,
    /// Return video feed routed back to the guest browser.
    pub return_video: OutputRoutingSource,
    /// Return audio feed routed back to the guest browser (defaults to Mix-Minus Master).
    pub return_audio: CallReturnAudio,
    /// Return video resolution/bitrate preset.
    pub return_video_preset: CallVideoPreset,
    /// Force TURN relay candidates only (masks Studio IP from remote guests).
    pub relay_only: bool,
}
```

### 3.2 Ephemeral Runtime Status on `StudioSnapshot`

Add `pub calls: BTreeMap<InputId, CallRuntimeStatus>` to `StudioSnapshot` (ephemeral — excluded from presets, just like `SourceHealth`!):

```rust
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallConnectionState {
    #[default]
    Idle,
    ConnectingSignaling,
    WaitingForGuest,
    Negotiating,
    Connected,
    Reconnecting { attempt: u32 },
    Error(String),
}

#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CallRuntimeStatus {
    pub state: CallConnectionState,
    pub room_id: Option<String>,
    pub slot_id: Option<String>,
    /// Full HTTPS guest invite link (redacted in Debug; never persisted to presets).
    pub join_url: Option<String>,
    pub guest_display_name: Option<String>,
    pub guest_audio_muted: bool,
    pub guest_video_muted: bool,
    pub rtt_ms: Option<f32>,
    pub jitter_ms: Option<f32>,
    pub packet_loss_pct: Option<f32>,
    pub rx_bitrate_kbps: Option<u32>,
    pub tx_bitrate_kbps: Option<u32>,
}
```

`CallRuntimeStatus` MUST implement manual `std::fmt::Debug` redacting `join_url` to `Some("<REDACTED>")`!

### 3.3 Core Commands & Events

Add `CoreCommand` variants:
- `SetCallReturnVideo { id: InputId, source: OutputRoutingSource }`
- `SetCallReturnAudio { id: InputId, audio: CallReturnAudio }`
- `SetCallVideoPreset { id: InputId, preset: CallVideoPreset }`
- `SetCallRelayOnly { id: InputId, relay_only: bool }`
- `ReportCallStatus { id: InputId, status: CallRuntimeStatus }`

Validation:
- `CallSourceConfig::validate()` verifies `server_url` starts with `https://` or `http://` (non-empty host) and `label.len() <= 64`.
- `SetCallReturnVideo`/`SetCallReturnAudio`/`SetCallVideoPreset`/`SetCallRelayOnly` return `CoreError::InvalidOperation` if `id` is not an `InputKind::Call`.
- Removing a Call input automatically removes its entry from `StudioSnapshot.calls`.

---

## 4. Real-Time Automatic Mix-Minus Audio (`crates/openmix-audio`)

### 4.1 Zero-Allocation RT Mix-Minus Specification

To guarantee **zero echo** without consuming any of the 7 auxiliary buses (`BusA..BusG`), `openmix-audio` provides native lock-free Mix-Minus bus taps inside `AudioGraph`:

1. **Capacity:** `pub const MAX_MIX_MINUS_SINKS: usize = 16;` (supports up to 16 simultaneous isolated remote guests).
2. **Controller API (`AudioController`):**
   ```rust
   pub fn attach_mix_minus_tap(
       &mut self,
       bus: AudioBusId,
       exclude_input: InputId,
   ) -> Result<AudioBusConsumer, AudioError>
   ```
   - Allocates the `rtrb` ring buffer on the control thread (NEVER on the RT audio thread).
   - Resolves `exclude_input` to its `SlotIndex` (or returns `AudioError::UnknownInput` if not attached).
   - Sends `Command::AddMixMinusSink(slot_pos, bus_idx, excluded_slot, BusSink)` via the existing lock-free `rtrb` command queue.
   - Dropping the returned `AudioBusConsumer` automatically stops delivery (just like existing `BusSink`), and retired sinks are reclaimed off-thread via `Reclaimed::Sink`.
3. **RT Audio Thread Math (`AudioGraph::process_block`):**
   - Zero heap allocations, zero locks, `#![forbid(unsafe_code)]`.
   - For each sample in the block:
     - Maintain a stack-allocated contribution accumulator `excluded_contrib: [[Stereo; 8]; MAX_MIX_MINUS_SINKS]` (or tracked directly for active mix-minus sinks).
     - When `InputStrip` at `slot_idx` sums its stereo send `send * gain` into `bus_i` (`0..8`):
       - For every active `MixMinusSink` `k` where `sink_k.excluded_slot == slot_idx`, add `send * gain` into `excluded_contrib[k][bus_i]`.
     - When sub-buses `BusA..BusG` (`b = 1..8`) process and route into `Master` (`0`):
       - Each sub-bus applies its linear post-gain + route gain (`bus_route_gain[b]`).
       - For any `MixMinusSink` `k` targeting `Master` (`bus_idx == 0`), the total contribution of `excluded_slot` entering `Master` is:
         `direct_master_contrib + sum_{b=1..7}(excluded_contrib[k][b] * sub_bus_effective_gain[b])`.
     - For each active `MixMinusSink` `k` targeting `bus_idx`:
       - Compute `pre_minus = bus_input[bus_idx] - excluded_total[k]`.
       - Apply the target bus's current linear fader/mute/FTB/pan gain (and soft-limit/clamp to `[-1.0, 1.0]`).
       - Push the resulting stereo frame to `sink_k.sink.push(sample)`.
4. **Acceptance Criteria (`AC-CALL-AUD`):**
   - `rt_zero_alloc` test verifies **0 heap allocations** while 4 active Mix-Minus taps run across multiple blocks.
   - Unit test `mix_minus_cancels_excluded_caller_completely` feeds a `440 Hz` sine into Guest 1 and a `1000 Hz` sine into Host Mic, both routed to `Master`:
     - Guest 1's Mix-Minus tap contains Host Mic (`1000 Hz`) at expected amplitude AND Guest 1's `440 Hz` signal energy is `< -120 dBFS` (exact cancellation within `f32` precision!).
   - Works for both direct `Master` routing and `BusA -> Master` sub-bus routing!

---

## 5. Native WebRTC Media Engine (`crates/openmix-video`)

### 5.1 Bridge Extensions (`openmix-video::bridge`)

Add to `AudioBridgeFactory`:
```rust
fn attach_mix_minus_tap(
    &self,
    _bus: AudioBusId,
    _exclude_input: InputId,
) -> Option<Box<dyn AudioBusTap>> {
    None
}
```
And in `openmix-app/src/audio.rs`, implement `AudioBridge::attach_mix_minus_tap` delegating to `AudioController::attach_mix_minus_tap`.

### 5.2 Runtime Configuration (`VideoCommand` & `CallServerConfig`)

Add `CallServerConfig` (runtime-only, NOT serialized to `.omx` presets, secret-redacting `Debug`):
```rust
#[derive(Clone, PartialEq, Eq, Default)]
pub struct CallServerConfig {
    pub server_url: String,
    pub host_api_key: String,
}
```
Add `VideoCommand` variants:
- `UpdateCallServerConfig { config: CallServerConfig }`
- `RotateCallInvite { id: InputId }`
- `KickCallGuest { id: InputId }`
- `SendCallCue { id: InputId, text: String }`

### 5.3 WebRTC Peer & Codec Architecture

1. **Signaling & Room Session Manager:**
   - Dedicated background `tokio` task (`CallRuntime`) manages:
     - Creating/reusing a room on `openmix-call-server` via `POST /api/v1/rooms`.
     - Allocating a slot per `InputSourceConfig::Call` input via `POST /api/v1/rooms/{room_id}/slots` (reusing explicit `room_id`/`slot_id` if already allocated).
     - Maintaining an authenticated WebSocket (`/ws/studio`) with exponential backoff reconnect (`1s..15s`) and 15s keepalive ping/pong.
     - Observing `StudioSnapshot` tally state changes and pushing `TallyUpdate` (`off`/`preview`/`program`) to each slot immediately.
     - Reporting `CoreCommand::ReportCallStatus` (throttled `<= 4 Hz` for telemetry stats, immediate on state/link transitions) and `CoreCommand::ReportSourceHealth`.
2. **Pure-Rust WebRTC PeerConnection (`webrtc` crate):**
   - Uses pure-Rust DTLS-SRTP + ICE + STUN + TURN client (`RTCIceServer` populated directly from server `auth_ok.ice_servers`).
   - Honors `CallSourceConfig.relay_only` via `ICETransportPolicy::Relay` vs `ICETransportPolicy::All`.
   - Negotiates two bidirectional transceivers:
     - **Video (`H264` Constrained Baseline `42e01f`, 90 kHz clock):** `sendrecv`.
     - **Audio (`opus/48000/2`, `useinbandfec=1`, `minptime=10`):** `sendrecv`.
   - Handles incoming RTCP `PLI`/`FIR` packets by requesting an immediate IDR keyframe from the shared `CallReturnEncoder`.
   - Collects periodic RTCP/transport telemetry (`rtt_ms`, `jitter_ms`, `packet_loss_pct`, `rx_bitrate_kbps`, `tx_bitrate_kbps`).
3. **In-Process Pure-Rust Opus Audio (`mousiki`):**
   - **Incoming Guest Audio:** Opus RTP packet → `mousiki` decoder (`48_000 Hz`, stereo `f32`, with Opus PLC on dropped sequence numbers) → pushed lock-free into `AudioBridgeFactory::attach_input_ingest(input_id, 48_000, 2)`.
   - **Outgoing Return Audio:** Pulls 20 ms (`960` stereo frames) every 20 ms from:
     - `CallReturnAudio::MixMinus { bus }` → `AudioBridgeFactory::attach_mix_minus_tap(bus, input_id)`
     - `CallReturnAudio::Bus { bus }` → `AudioBridgeFactory::attach_bus_tap(bus)`
     - `CallReturnAudio::Muted` → silence / DTX skip
     → encodes via `mousiki` (`48_000 Hz`, stereo, `64_000 bps`, `Application::Audio` / `Voip` with FEC) → sends `Sample` over WebRTC audio track.
4. **Incoming Guest Video & Shared Single-Encode Return Video Fan-Out:**
   - **Incoming:** H.264 RTP depacketizer (RFC 6184: single NALU, STAP-A, FU-A) reassembles complete Annex-B access units → piped to low-latency FFmpeg H.264 decoder (`-flags low_delay -fflags nobuffer -f h264 -i pipe:0 -f rawvideo -pix_fmt rgba pipe:1`) → published to `CallVideoSource` (`impl VideoSource`). While waiting for guest or when guest mutes camera, renders a clean dark studio slate (`Waiting for Guest...` / hold-last-frame) with zero starvation stalls.
   - **Outgoing Return Video Fan-Out (`CallReturnEncoder`):**
     - Keyed by `(OutputRoutingSource, CallVideoPreset)` so 4 guests watching `Program @ 720p30` share **ONE** H.264 encoder!
     - Pulls RGBA/NV12 frames from the studio output router at `30 fps` (half-rate decimation from 60 fps production clock), encodes via FFmpeg (`-tune zerolatency` / NVENC `p1` low-latency / baseline profile `42e01f`, `-bf 0`, `-g 30`, `-f h264 pipe:1`), splits Annex-B access units, and fans out `Arc<Bytes>` to all subscribed Call peer tracks.

---

## 6. API & Studio UI (`openmix-api`, `openmix-ui`, `openmix-app`)

### 6.1 `openmix-api`

- Expose Call status in `/api/v1/snapshot` (with `join_url` included ONLY on authenticated requests, omitted/redacted if unauthenticated read-only is ever enabled).
- Add REST endpoints under `/api/v1/calls`:
  - `POST /api/v1/calls` — add a new Call input (`label`, `server_url`, `return_video`, `return_audio`, `return_video_preset`, `relay_only`).
  - `POST /api/v1/calls/{input_id}/return` — update return video/audio/preset/relay settings.
  - `POST /api/v1/calls/{input_id}/rotate` — rotate invite link (dispatches `VideoCommand::RotateCallInvite`).
  - `POST /api/v1/calls/{input_id}/kick` — disconnect guest (`VideoCommand::KickCallGuest`).
  - `POST /api/v1/calls/{input_id}/cue` — send director text cue (`VideoCommand::SendCallCue`).

### 6.2 `openmix-ui`

- **Add Input Dialog (`dialogs/add.rs`):**
  - Add `SourceGroup::Call` (`"OpenMix Call"`) with fields:
    - Call Server URL (persisted in app session settings, pre-filled when previously configured)
    - Host API Key (password-masked input box, stored in runtime `CallServerConfig`, never in presets)
    - Guest Slot Label (e.g. `"Guest 1"`)
    - Return Video (`Program`, `Preview`, `Mix 2..4`)
    - Return Audio (`Mix-Minus (Master)`, `Mix-Minus (Bus A..G)`, `Bus (Master/A..G)`, `Muted`)
    - Return Quality (`360p30`, `540p30`, `720p30`)
    - `Force TURN Relay (Hide Studio IP)` checkbox
- **Call Card & Manager Controls (in Input Rack / Call Inspector):**
  - Status pill (`WAITING`, `CONNECTING`, `LIVE`, `RECONNECTING`, `ERROR`) with vector-painted colored dot (zero missing glyphs!).
  - Telemetry readout (`RTT 28ms | Loss 0.0% | 1.8 Mbps`).
  - **1-click `[Copy Link]`** button (uses `ui.ctx().copy_text(url)` + brief `"Copied!"` feedback!).
  - **`[Rotate Link]`**, **`[Kick]`**, and quick dropdowns for Return Video / Return Audio.

---

## 7. Deployment & Self-Hosting (`deploy/openmix-call/`)

The public repository ships a clean, generic, production-ready deployment package under `deploy/openmix-call/`:
- `Dockerfile`: multi-stage Rust build (`rust:1-slim` → `debian:bookworm-slim` with `ca-certificates` & `curl`, non-root user `openmix`).
- `docker-compose.yml`:
  - `openmix-call-server` bound to `127.0.0.1:${CALL_HTTP_PORT:-8910}:8910` with JSON log rotation, memory limit (`256m`), and `/healthz` Docker healthcheck.
  - `coturn` (`coturn/coturn:4.6-alpine`) bound to `${TURN_PORT:-3478}:3478/udp`, `${TURN_PORT:-3478}:3478/tcp`, and `${TURN_MIN_PORT:-49152}-${TURN_MAX_PORT:-49400}:${TURN_MIN_PORT:-49152}-${TURN_MAX_PORT:-49400}/udp` (or `network_mode: host` option documented cleanly for optimal NAT/UDP performance on VPS).
- `.env.example` & `turnserver.conf.template` & `README.md`: step-by-step HTTPS reverse proxy (Nginx/Caddy) + firewall + TURN verification guide.

---

## 8. Acceptance Criteria & Verification Matrix

| ID | Criterion | Verification Method |
|---|---|---|
| `AC-CALL-01` | Unauthenticated requests to `/api/v1/rooms*` return `401`; invalid guest tokens return `401` | Automated unit/integration tests in `openmix-call-server` + live `curl` on VPS |
| `AC-CALL-02` | Ephemeral TURN HMAC-SHA1 credentials validate against `draft-uberti-behave-turn-rest` and expire at TTL | Unit tests in `openmix-call-server` |
| `AC-CALL-03` | Token rotation disconnects active guest WS (`4003`) and rejects old token immediately | Integration test in `openmix-call-server` |
| `AC-CALL-04` | Mix-Minus audio cancels caller's own signal (`< -120 dBFS`) with **0 heap allocations** on RT audio thread | `openmix-audio` `mix_minus` & `rt_zero_alloc` tests |
| `AC-CALL-05` | `CallRuntimeStatus` and `CallServerConfig` redact secrets/URLs in `Debug` and omit secrets from `.omx` presets | Unit tests in `openmix-core` & `openmix-video` |
| `AC-CALL-06` | Studio ↔ Guest WebRTC loopback exchanges H.264 video + Opus Mix-Minus audio + live Tally (`Off`/`Preview`/`Program`) | End-to-end automated test + real browser guest over `https://call.tvliderto.com.br` |
| `AC-CALL-07` | Full workspace passes `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` on Windows & Linux CI | Local verification + GitHub Actions `windows-latest` & `ubuntu-latest` |
