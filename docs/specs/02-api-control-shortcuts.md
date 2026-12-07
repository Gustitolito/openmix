# Spec 02 — `openmix-api`: HTTP/XML/JSON API, TCP Control, WebSockets & Shortcuts

- **Status:** Draft v1.0 (Wave 1 / M0)
- **Crate:** `crates/openmix-api`
- **License:** Apache-2.0 (100% Clean-Room Implementation)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]`, `clippy::pedantic` clean, `missing_debug_implementations` clean)
- **Platform Support:** Cross-platform Tokio async server (Windows, Linux, macOS, headless CI — zero GPU, camera, or hardware MIDI dependencies required)

---

## 0. Architectural Role & Clean-Room Scope

`openmix-api` implements the external control-plane, automation, and broadcast-controller interoperability layer for OpenMix. It exposes four synchronized transports plus an event-driven shortcut/trigger/activator engine:

1. **HTTP Compatibility & Native JSON REST Server** (default `127.0.0.1:8088`):
   - Legacy broadcast-controller XML snapshot (`GET /api/`) and query/form function execution (`GET`/`POST /api/?Function=...`).
   - OpenMix native JSON v1 API (`/api/v1/state`, `/api/v1/command`, `/api/v1/health`, `/api/v1/shortcuts`).
2. **Line-Delimited TCP Control & Live Subscription Server** (default `127.0.0.1:8099`):
   - Stateful `\r\n`-delimited command protocol (`VERSION`, `FUNCTION`, `XML`, `XMLTEXT`, `TALLY`, `SUBSCRIBE TALLY`, `SUBSCRIBE ACTS`, `ACTS`, `QUIT`) for hardware tally lights, Stream Deck bridges, Bitfocus Companion, and embedded controllers.
3. **WebSocket Real-Time API** (`GET /api/v1/ws` on HTTP listener):
   - Initial state snapshot, incremental `StudioEvent` push, throttled `AudioMeterFrame` VU/loudness telemetry, and bidirectional command dispatch.
4. **Shortcuts, Triggers & Activators Subsystem**:
   - Unified automation rule engine mapping Keyboard, HTTP, TCP, WebSocket, MIDI, OSC, and internal `StudioEvent` triggers to delayed or immediate `CoreCommand` actions and bidirectional activator feedback.

### Clean-Room Invariants

1. **Zero Proprietary Artifacts:** No proprietary code, web assets, HTML/JS controller bundles, icons, or licensing/DRM/edition checks exist in `openmix-api`.
2. **All Capabilities Unconditionally Accessible:** Every Mix bus (`Main` + `Mix2..4`), Overlay channel (`1..4`), Audio bus (`Master` + `A..G`), Stinger (`1..4`), Stream channel (`1..3`), ISO Recorder, and Dynamic slot (`1..4`) is exposed unconditionally via all APIs.
3. **Interoperability Without Trademark Misuse:** OpenMix identifies itself cleanly (`OpenMix 0.1.0`, default XML root `<openmix>`). Where unmodified third-party broadcast controllers (e.g., Bitfocus Companion modules) rely on specific wire-protocol element names (`<multiCorder>`, `StartMultiCorder`, or configurable legacy root tag via `XmlRootMode::CompatAlias`), this specification explicitly documents those as wire-interoperability aliases mapped to OpenMix's native clean-room domain (`CoreCommand`, `StudioSnapshot`).

### Crate Dependency Budget

Recommended dependencies for `crates/openmix-api/Cargo.toml`:
- `openmix-core` (workspace dependency — `CoreCommand`, `CoreError`, `StudioSnapshot`, `StudioStore`, `StudioEvent`, `AudioMeterFrame`, `resolve_input_ref`, fader helpers)
- `tokio` (features: `rt-multi-thread`, `net`, `sync`, `time`, `macros`, `io-util`)
- `tokio-util` (features: `sync` — `CancellationToken`)
- `axum` (features: `ws`, `json`, `query`, `form`) + `tower` / `tower-http` (CORS, body limit)
- `serde` (`derive`), `serde_json`
- `quick-xml` (deterministic XML writer + lightweight DOM/XPath evaluator for `XMLTEXT`)
- `subtle` (constant-time token/credential verification)
- `thiserror`, `tracing`, `uuid`
- Optional feature-gated hardware adapters: `midir` (`feature = "midi"`), `rosc` (`feature = "osc"`) — abstracted behind traits so headless CI tests run without OS MIDI/UDP hardware.

---

## 1. Core Bridge & Concurrency Architecture

`openmix-api` never mutates `StudioEngine` directly and never blocks the core tick loop or audio/compositor threads.

```text
  HTTP (/api/, /api/v1/*) ──┐
  WebSocket (/api/v1/ws)  ──┼──► ApiDispatcher::execute(cmd)
  TCP (port 8099)         ──┤         │
  Shortcuts / MIDI / OSC  ──┘         ▼ (bounded mpsc::Sender<ApiCommandEnvelope>)
                               openmix-core / openmix-app loop
                                      │
          ┌───────────────────────────┴───────────────────────────┐
          ▼                                                       ▼
  StudioStore (ArcSwap)                               tokio::sync::broadcast<StudioEvent>
  - load_snapshot() -> Arc<StudioSnapshot>            - Tally / Acts / WS fan-out
  - load_meters()   -> Arc<AudioMeterFrame>           - Lag recovery via load_snapshot()
```

### 1.1 Command Dispatch Trait (`CommandSink`) & Optional Capture Sink

To allow `openmix-api` to be tested standalone with either a live `StudioEngine` actor or a mock sink in headless CI without needing extra proc-macro crates:

```rust
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use openmix_core::{
    AudioMeterFrame, CommandOutcome, CoreCommand, CoreError, InputId, StudioEvent, StudioSnapshot,
};

/// Result returned by executing a `CoreCommand` through the studio control loop.
pub type DispatchResult = Result<CommandOutcome, ApiDispatchError>;

/// Boxed future helper for object-safe `Arc<dyn CommandSink>`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ApiDispatchError {
    #[error("core rejected command: {0}")]
    Core(#[from] CoreError),
    #[error("control plane queue is full (backpressure)")]
    QueueFull,
    #[error("control plane shut down")]
    Closed,
    #[error("command execution timed out")]
    Timeout,
}

/// Async boundary between `openmix-api` servers and the single-writer `StudioEngine`.
pub trait CommandSink: Send + Sync + std::fmt::Debug {
    fn dispatch(&self, cmd: CoreCommand) -> BoxFuture<'_, DispatchResult>;
    fn snapshot(&self) -> Arc<StudioSnapshot>;
    fn meters(&self) -> Arc<AudioMeterFrame>;
    fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<StudioEvent>;
}

/// Optional sink wired by `openmix-app` for `Snapshot` / `SnapshotInput` frame capture
/// without introducing a crate dependency from `openmix-api` to `openmix-compositor`.
pub trait SnapshotCaptureSink: Send + Sync + std::fmt::Debug {
    fn capture_program(&self, path: &std::path::Path) -> BoxFuture<'_, Result<(), String>>;
    fn capture_input(&self, id: InputId, path: &std::path::Path) -> BoxFuture<'_, Result<(), String>>;
}
```

### 1.2 Engine Actor Ownership, Non-Blocking & Backpressure Rules

1. **Engine Actor & `Tick` Ownership:**
   - **Production (`openmix-app`):** A single-writer Engine Actor task owns `&mut StudioEngine`, drains the bounded `mpsc::Receiver<(CoreCommand, oneshot::Sender<Result<CommandOutcome, CoreError>>)>`, drives `StudioEngine::tick(dt)` on the production frame cadence, publishes immutable `Arc<StudioSnapshot>` values to `StudioStore` whenever `revision` increments, and fans out `StudioEvent`s on `tokio::sync::broadcast`.
   - **Headless CI Tests (`crates/openmix-api/tests/`):** Test-support code defines a deterministic `TestEngineActor` backing `EngineCommandSink` that drives both `StudioEngine::apply` and `StudioEngine::tick` under `tokio::time::pause()` / `advance()` so timed transitions, overlay animations, and `SetVolumeFade` ramps complete deterministically without real GPUs or audio hardware.
2. **Bounded Command Channel:** `EngineCommandSink::dispatch()` enqueues onto a bounded channel (default capacity `1024`) using `try_send` or a short `50 ms` queue wait (`2000 ms` execution timeout). Never use unbounded queues.
3. **Wait-Free State Reads:** `GET /api/`, `GET /api/v1/state`, TCP `XML`, `XMLTEXT`, and `TALLY` read `StudioStore::load_snapshot()` and `StudioStore::load_meters()` atomically without acquiring any lock on the writer thread.
4. **Broadcast Lag Recovery:** If a TCP or WebSocket subscriber receives `RecvError::Lagged(skipped)` from `broadcast::Receiver<StudioEvent>`:
   - **TCP `SUBSCRIBE TALLY`:** Reloads `snapshot.tally_string()`, compares to `last_sent_tally`, and pushes `TALLY OK <digits>\r\n` if different.
   - **TCP `SUBSCRIBE ACTS`:** Reloads `snapshot` and re-emits changed activator states.
   - **WebSocket `/api/v1/ws`:** Sends a `{ "type": "snapshot", "revision": ..., "snapshot": ..., "meters": ... }` resync frame so the client never stays out of sync.
5. **Slow Client Protection:** Each TCP and WebSocket connection owns a bounded outbound queue (default `256` messages for WS, `128` lines for TCP). If a client stops reading and the queue fills:
   - Coalescable messages (VU meter ticks, intermediate `TALLY` updates) are dropped/replaced with the newest state.
   - If non-coalescable frames cannot be queued within `write_timeout` (default `5 s`), the server closes that slow client cleanly without affecting other subscribers.

### 1.3 Canonical `ApiError` & Protocol Error Mapping

```rust
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ApiError {
    #[error("missing required parameter 'Function'")]
    MissingFunction,
    #[error("unknown function: {0}")]
    UnknownFunction(String),
    #[error("input not found: {0}")]
    InputNotFound(String),
    #[error("preview bus is empty")]
    EmptyPreview,
    #[error("program bus is empty")]
    EmptyProgram,
    #[error("dynamic input slot {0} is unassigned")]
    DynamicInputEmpty(u8),
    #[error("invalid parameter '{param}': {detail}")]
    InvalidParameter { param: &'static str, detail: String },
    #[error("unsupported operation in v1: {0}")]
    Unsupported(String),
    #[error("authentication required or invalid credentials")]
    Unauthorized,
    #[error("path '{0}' is outside the configured preset/output sandbox")]
    ForbiddenPath(String),
    #[error("request body exceeds maximum allowed size")]
    PayloadTooLarge,
    #[error("command dispatch error: {0}")]
    Dispatch(#[from] ApiDispatchError),
    #[error("i/o error: {0}")]
    Io(String),
}
```

| `ApiError` Variant | Legacy `/api/` Status | Strict / `/api/v1/` Status | JSON `code` | TCP `<CMD> ER ...` |
|---|---|---|---|---|
| `MissingFunction` / `InvalidParameter` | `500` | `400 Bad Request` (`422` for range/crop) | `"InvalidParameter"` | `<CMD> ER <msg>` |
| `Unauthorized` | `401` | `401 Unauthorized` | `"Unauthorized"` | `ER Authentication required` / `AUTH ER ...` |
| `ForbiddenPath` | `500` | `403 Forbidden` | `"ForbiddenPath"` | `FUNCTION ER Forbidden path` |
| `UnknownFunction` / `InputNotFound` / `DynamicInputEmpty` | `500` | `404 Not Found` | `"UnknownFunction"` / `"InputNotFound"` / `"DynamicInputEmpty"` | `<CMD> ER <msg>` |
| `EmptyPreview` / `EmptyProgram` / `CoreError::TransitionInProgress` / `CoreError::EmptyPreview` | `500` | `409 Conflict` | `"EmptyPreview"` / `"TransitionInProgress"` | `FUNCTION ER <msg>` |
| `PayloadTooLarge` | `413` | `413 Payload Too Large` | `"PayloadTooLarge"` | `ER Line too long` |
| `Unsupported` / `CoreError::UnsupportedOnAuxMix` | `500` | `501 Not Implemented` (`422` for aux mix) | `"Unsupported"` | `FUNCTION ER <msg>` |
| `ApiDispatchError::QueueFull` / `Timeout` / `Closed` | `500` | `503 Service Unavailable` | `"ServiceUnavailable"` | `FUNCTION ER <msg>` |
| `Io` / other `CoreError` | `500` | `500 Internal Server Error` (`422` for core validation) | `"InternalError"` / `"CoreValidationError"` | `<CMD> ER <msg>` |

---

## 2. HTTP API (`/api/` Compatibility & `/api/v1/` Native JSON)

### 2.1 Configuration & Root Mode

```rust
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum XmlRootMode {
    /// Default clean-room root element `<openmix>` with `<application>OpenMix</application>`.
    #[default]
    OpenMix,
    /// Interoperability alias allowing operators to specify a custom/legacy root element
    /// name (configured at runtime) for unmodified third-party controllers.
    CompatAlias(String),
}
```

- Default `GET /api/` emits `<openmix>` unless `ApiConfig::xml_root_mode` is configured as `XmlRootMode::CompatAlias(tag)` (validated as a legal XML element name).
- Regardless of root mode, **no `<edition>`, license key, tier limit, or activation status element is ever emitted**.

### 2.2 `GET /api/` — XML State Snapshot Schema

When `GET /api/` (or `GET /api`) is called with **no `Function` query parameter**, the server returns `200 OK` with `Content-Type: application/xml; charset=utf-8` and `Cache-Control: no-store`.

#### Exact XML Element Hierarchy & Attributes

```xml
<openmix>
  <version>0.1.0</version>
  <application>OpenMix</application>
  <preset>SundayBroadcast</preset>
  <inputs>
    <input key="26cae087-b7b6-4d45-98e4-de03ab4feb6b"
           number="1"
           type="VideoFile"
           title="Intro Clip.mp4"
           shortTitle="Intro"
           state="Running"
           position="1540"
           duration="10500"
           loop="False"
           muted="False"
           volume="100"
           balance="0"
           solo="False"
           audiobusses="M,A"
           meterF1="0.412"
           meterF2="0.398"
           gainDb="0"
           selectedIndex="0">Intro Clip.mp4</input>
    <input key="877bb3e7-58bd-46a1-85ce-0d673aec6bf5"
           number="2"
           type="Title"
           title="LowerThird"
           shortTitle="LowerThird"
           state="Paused"
           position="0"
           duration="0"
           loop="False"
           muted="True"
           volume="100"
           balance="0"
           solo="False"
           audiobusses="M"
           meterF1="0"
           meterF2="0"
           gainDb="0">LowerThird
      <text index="0" name="Headline">Breaking News</text>
      <image index="0" name="Logo">C:\Assets\logo.png</image>
      <color index="0" name="Accent">#E53935FF</color>
    </input>
    <input key="a1111111-2222-4333-8444-555555555555"
           number="3"
           type="Blank"
           title="MultiBox"
           shortTitle="MultiBox"
           state="Running"
           position="0"
           duration="0"
           loop="False"
           muted="True"
           volume="100"
           balance="0"
           solo="False"
           audiobusses=""
           meterF1="0"
           meterF2="0"
           gainDb="0">MultiBox
      <overlay index="0" key="26cae087-b7b6-4d45-98e4-de03ab4feb6b">
        <position panX="-0.5" panY="0" zoomX="0.48" zoomY="0.48" cropX1="0" cropY1="0" cropX2="1" cropY2="1"/>
      </overlay>
    </input>
  </inputs>
  <overlays>
    <overlay number="1"/>
    <overlay number="2" preview="True">2</overlay>
    <overlay number="3">2</overlay>
    <overlay number="4"/>
  </overlays>
  <preview>2</preview>
  <active>1</active>
  <fadeToBlack>False</fadeToBlack>
  <transitions>
    <transition number="1" effect="Fade" duration="500"/>
    <transition number="2" effect="Merge" duration="1000"/>
    <transition number="3" effect="Wipe" duration="500"/>
    <transition number="4" effect="CubeZoom" duration="1000"/>
  </transitions>
  <recording duration="0" filename1="">False</recording>
  <external>False</external>
  <streaming channel1="False" channel2="False" channel3="False">False</streaming>
  <playList>False</playList>
  <multiCorder>False</multiCorder>
  <fullscreen>False</fullscreen>
  <mix number="2">
    <preview>1</preview>
    <active>3</active>
  </mix>
  <mix number="3">
    <preview>0</preview>
    <active>0</active>
  </mix>
  <mix number="4">
    <preview>0</preview>
    <active>0</active>
  </mix>
  <audio>
    <master volume="100" muted="False" meterF1="0.245" meterF2="0.239" headphonesVolume="100"/>
    <busA volume="100" muted="False" meterF1="0.120" meterF2="0.118" sendToMaster="True" name="Bus A"/>
    <busB volume="100" muted="False" meterF1="0" meterF2="0" sendToMaster="True" name="Bus B"/>
    <busC volume="100" muted="False" meterF1="0" meterF2="0" sendToMaster="True" name="Bus C"/>
    <busD volume="100" muted="False" meterF1="0" meterF2="0" sendToMaster="True" name="Bus D"/>
    <busE volume="100" muted="False" meterF1="0" meterF2="0" sendToMaster="True" name="Bus E"/>
    <busF volume="100" muted="False" meterF1="0" meterF2="0" sendToMaster="True" name="Bus F"/>
    <busG volume="100" muted="False" meterF1="0" meterF2="0" sendToMaster="True" name="Bus G"/>
  </audio>
  <dynamic>
    <input1>26cae087-b7b6-4d45-98e4-de03ab4feb6b</input1>
    <input2></input2>
    <input3></input3>
    <input4></input4>
    <value1>TeamA</value1>
    <value2></value2>
    <value3></value3>
    <value4></value4>
  </dynamic>
</openmix>
```

#### Field Mapping & Formatting Rules (`StudioSnapshot` + `AudioMeterFrame` -> XML)

1. **Boolean Format:** Capitalized `"True"` / `"False"` in XML attributes and element text to ensure drop-in compatibility with Companion/Stream Deck XML parsers.
2. **Float Format:** Invariant decimal notation (dot `.` separator, never comma), stripping trailing unnecessary zeros or fixed precision up to 4 decimal places (`-0.0` normalized to `0`).
3. **Top-Level Elements:**
   - `<version>`: Crate/app semver string (e.g., `"0.1.0"`).
   - `<application>`: `"OpenMix"`.
   - `<preset>`: Present when a preset name/path is active; omitted or empty if untitled.
   - `<preview>` / `<active>`: 1-based `SlotNumber` of `mixes[0].preview` / `mixes[0].program`, or `"0"` when `None`.
   - `<fadeToBlack>`: `"True"` when `mixes[0].fade_to_black.active` is `true`.
   - `<overlays>`: 4 `<overlay number="1..4">` elements:
     - When `state == Off`: empty element (`<overlay number="1"/>`).
     - When `state == Previewing`: `preview="True"` attribute and inner text = 1-based slot of `input`.
     - When `state` is `TransitionIn | OnAir | TransitionOut`: inner text = 1-based slot of `input` (no `preview` attribute).
   - `<recording>`: `"True"` when `outputs.recording.active`; optional attributes `duration="<elapsed_sec>"` and `filename1="<path>"` when present.
   - `<external>`: `"True"` when `outputs.external.active`.
   - `<streaming>`: `"True"` when `outputs.streaming.any_active()`. Attribute `channel1..channel3="True"` when channel status is `Live | Connecting | Reconnecting`.
   - `<playList>`: `"True"` when `outputs.playlist.active`.
   - `<multiCorder>`: `"True"` when `outputs.iso_recorder.active` *(wire-compatibility tag for ISO multi-track recording)*.
   - `<fullscreen>`: `"True"` when `outputs.fullscreen.active`.
   - `<mix number="2..4">`: Emitted for `Mix2..Mix4` (`mixes[1..=3]`) with `<preview>` and `<active>` 1-based slot numbers (`0` if `None`).
   - `<audio>`:
     - `<master>`: `volume` (`0..=100`), `muted`, `meterF1`, `meterF2` (`AudioMeterFrame.buses[0].peak_left`/`peak_right`), `headphonesVolume` (`0..=100`).
     - `<busA>`..`<busG>`: `volume`, `muted`, `meterF1`, `meterF2`, `sendToMaster`, `name`.
   - `<transitions>`: 4 `<transition number="1..4" effect="<TransitionKind>" duration="<ms>"/>` elements from `snapshot.transitions.slots`.
   - `<dynamic>`: `<input1>..<input4>` (UUID string of `dynamic_slots.inputs[i]`, or empty) and `<value1>..<value4>` (`dynamic_slots.values[i]`).
4. **`<input>` Element Mapping:**
   - `key`: `record.id.0.to_string()` (hyphenated lowercase UUID).
   - `number`: `record.slot.0.get()` (`1..=N`).
   - `type`: `InputKind` variant name (`Blank`, `Color`, `TestPattern`, `VideoFile`, `Image`, `ImageSequence`, `AudioFile`, `AudioDevice`, `CaptureDevice`, `ScreenCapture`, `NetworkStream`, `Title`, `Playlist`, `Virtual`, `Mix`).
   - `title` / `shortTitle`: `record.title` / `record.short_title`. Inner text of `<input>` equals `record.title` (XML-escaped).
   - `state`: `"Paused" | "Running" | "Completed"`.
   - `position` / `duration`: `playback.position_ms` / `playback.duration_ms`. Optional `markIn` / `markOut` emitted when `Some`.
   - `loop`: `playback.loop_enabled`.
   - `muted`, `volume` (`0..=100`), `balance` (`-1.0..=1.0`), `solo`, `audiobusses` (`"M,A,..."`), `gainDb`, `meterF1`, `meterF2` (omitted or `"0"` if `!audio.has_audio`), `selectedIndex` (emitted for `Playlist` / `ImageSequence` when `active_playlist_index` is `Some`).
   - Child `<overlay index="0..9" key="<source_uuid>">` emitted for each `Some(layer)` in `record.layers.slots` (`index` is 0-based `slot_idx` matching `LayerSlot::L1..L10` - 1), with nested `<position panX panY zoomX zoomY cropX1 cropY1 cropX2 cropY2/>` where `cropX1 = crop.left`, `cropY1 = crop.top`, `cropX2 = 1.0 - crop.right`, `cropY2 = 1.0 - crop.bottom`.
   - Child `<text index name>`, `<image index name>`, `<color index name>` emitted from `record.dynamic_fields` in `BTreeMap` deterministic order.

### 2.3 `GET` / `POST /api/?Function=...` Command Execution Contract

#### Accepted Request Formats
- **`GET /api/?Function=<Name>&...`**: Query parameters.
- **`POST /api/`**: Accepts query parameters, `application/x-www-form-urlencoded` body, or `application/json` body (query parameters override or merge if body is empty; query parameter keys are matched **case-insensitively**).

#### Standard Parameters
| Parameter | Type | Default | Description |
|---|---|---|---|
| `Function` | `String` | *(required)* | Case-insensitive function name from Section 3 (e.g., `Cut`, `Fade`, `SetText`). |
| `Input` | `String` | `""` (`Preview`) | Target input reference resolved per Section 2.4. |
| `Value` | `String` | `""` | Function-specific payload; supports `Dynamic1`..`Dynamic4` substitution (Section 6.3). |
| `Duration` | `u32` | `0` (function default) | Transition or fade duration in milliseconds (`0..=30_000`). |
| `SelectedName` | `String` | `""` | Field name for Title functions (`SetText`, `SetImage`, `SetColor`, etc.). |
| `SelectedIndex` | `i32` | `-1` | 0-based field index fallback when `SelectedName` is empty, or 1-based list index where noted. |
| `Mix` | `String` | `"0"` | Mix index `0..=3` (`0`=Main, `1`=Mix2, `2`=Mix3, `3`=Mix4) OR comma-separated list `"0,1"` (executes sequentially on each target mix). |
| `Channel` | `String` | `""` | Optional sub-channel / stream index (`1..=3`) / audio sub-channel. |
| `Extra` | `String` | `""` | Extension string for custom/shortcut/script triggers. |

#### HTTP Status Codes & Response Format on `/api/`
- **Success (`200 OK`):**
  - Default `Content-Type: text/plain; charset=utf-8` body: `"Function completed successfully."`
  - If `Accept: application/json` (or `?format=json`): `Content-Type: application/json` body `{ "ok": true, "function": "<Name>", "revision": <u64> }`.
- **Error:**
  - In **Legacy Compatibility Mode** (default on `/api/`): returns **`500 Internal Server Error`** with `text/plain` error description (e.g., `"Input not found: 99"` or `"Unknown function: FooBar"`), matching broadcast-controller expectations.
  - When `ApiConfig::strict_http_status == true` (or on `/api/v1/*`): returns semantic HTTP status codes (`400 Bad Request` for missing/malformed params, `401 Unauthorized`, `404 Not Found` for missing input/function, `409 Conflict` for `TransitionInProgress` / `EmptyPreview`, `422 Unprocessable Entity` for out-of-range parameters / `LayerCycleDetected`, `503 Service Unavailable` for `QueueFull`).

### 2.4 Input Resolution Contract

When a function requires an `Input`, `openmix-api` resolves the raw `Input` parameter against `StudioSnapshot` in this exact deterministic order:

1. **Dynamic Input Tokens** (case-insensitive):
   - `"Dynamic1"` or `"DynamicInput1"` or `"-4"` -> `snapshot.dynamic_slots.inputs[0]` (error `DynamicInputEmpty(1)` if `None`).
   - `"Dynamic2"` or `"DynamicInput2"` or `"-5"` -> `snapshot.dynamic_slots.inputs[1]`.
   - `"Dynamic3"` or `"DynamicInput3"` or `"-6"` -> `snapshot.dynamic_slots.inputs[2]`.
   - `"Dynamic4"` or `"DynamicInput4"` or `"-7"` -> `snapshot.dynamic_slots.inputs[3]`.
2. **UI-Only Hover Token (`"-3"`):** Rejected in HTTP/TCP/WS APIs with `InvalidParameter("Hover input (-3) is not supported in remote API calls")`.
3. **Preview & Active Tokens:**
   - `""` (empty/omitted) or `"0"` -> `snapshot.mixes[mix_idx].preview` (error `EmptyPreview` if `None`).
   - `"-1"` -> `snapshot.mixes[mix_idx].program` (error `EmptyProgram` if `None`).
4. **UUID (`InputId`):** If `raw` parses as a valid UUID, exact `snapshot.input_by_id(id)`.
5. **1-Based Slot Number:** If `raw` parses as positive integer `n >= 1`, `snapshot.input_by_slot(SlotNumber(n))`.
6. **Title / Short Title:**
   - Exact case-sensitive match against `record.title` or `record.short_title` (lowest `SlotNumber` wins on tie).
   - Fallback case-insensitive match against `record.title` or `record.short_title` (lowest `SlotNumber` wins on tie).
7. **Not Found:** Returns `ApiError::InputNotFound(raw)`.

*(Note: Steps 3–6 delegate directly to `StudioSnapshot::resolve_input_ref` in `01-core-state-presets.md`; Step 1 resolves `DynamicSlot` prior to calling `resolve_input_ref` or via `resolve_target(&InputTarget::Dynamic(slot))`.)*

### 2.5 OpenMix Native JSON v1 API (`/api/v1/*`)

| Endpoint | Method | Purpose & Payload |
|---|---|---|
| `/api/v1/health` | `GET` | `200 OK` JSON: `{ "status": "ok", "version": "0.1.0", "revision": u64, "clock_us": u64, "ws_clients": usize, "tcp_clients": usize }`. |
| `/api/v1/state` | `GET` | `200 OK` JSON serialization of `StudioSnapshot`. Optional `?meters=true` returns `{ "snapshot": StudioSnapshot, "meters": AudioMeterFrame }`. Supports `If-None-Match: "<revision>"` -> `304 Not Modified`. |
| `/api/v1/command` | `POST` | Accepts JSON body either as typed `CoreCommand` (`{ "kind": "core", "command": { ... } }`) OR named function (`{ "kind": "function", "function": "Cut", "input": "1", "value": "", "duration": 500, "mix": 0 }`). Returns `200 OK` `{ "ok": true, "revision": u64, "events": [...] }` or semantic `4xx`/`5xx` JSON `{ "ok": false, "code": "...", "message": "..." }`. |
| `/api/v1/functions` | `GET` | Machine-readable JSON catalog of all supported API functions, categories, and parameter schemas (for UI autocomplete and external controller discovery). |
| `/api/v1/shortcuts` | `GET`, `POST` | List or upsert `ShortcutRule` entries (Section 6). |
| `/api/v1/shortcuts/{id}` | `DELETE` | Remove a `ShortcutRule` by UUID. |
| `/api/v1/ws` | `GET` | Upgrades to WebSocket Real-Time API (Section 5). |

### 2.6 Index-Base Conversion Table

To eliminate off-by-one ambiguity across XML, HTTP, TCP, JSON v1, and `openmix-core`:

| Concept | Legacy HTTP/TCP Wire | XML Snapshot | JSON v1 (`/api/v1/*`) & `openmix-core` |
|---|---|---|---|
| **Input Slot** | `1..=N` (plus `0`/empty=Preview, `-1`=Active, `-4..-7`=Dynamic1..4) | `number="1..=N"`, `<preview>1..=N\|0</preview>`, `<active>1..=N\|0</active>` | `SlotNumber(1..=N)` (1-based) |
| **Mix Bus** | `Mix=0..=3` (`0`=Main, `1..=3`=Mix 2..4) | Main at root; `<mix number="2..=4">` | `MixId::Main(0) \| Mix2(1) \| Mix3(2) \| Mix4(3)` |
| **Overlay Channel** | Function suffix `1..=4` | `<overlay number="1..=4">` | `OverlayChannel::Channel1..Channel4` (`1..=4`) |
| **MultiView Layer** | `SetLayer` / `LayerOn` `Value="1..=10"` | `<overlay index="0..=9">` (0-based) | `LayerSlot::L1..L10` (`1..=10`) |
| **Stream Channel** | `StartStreaming` `Value="0..=2"` (or `""`=all) | `<streaming channel1..channel3="True\|False">` | `channel: Option<u8>` (`Some(1..=3)` / `None`=all) |
| **Title Field Index** | `SelectedIndex` `0`-based into sorted `BTreeMap` | `<text index="0..">` | `field_name: String` key in `BTreeMap` |
| **List / Playlist Item** | `SelectIndex` `Value="1..=M"` (1-based) | `selectedIndex="0.."` (0-based) | `active_playlist_index: Option<usize>` (0-based) |

---

## 3. Priority Function Catalog & `openmix-core` Mapping

All function names are matched **case-insensitively**. Whenever `Mix` is comma-separated (e.g. `"0,1"`), the command executes for each specified `MixId` in order. Where `Value` is `"Dynamic1"`..`"Dynamic4"`, it is substituted from `dynamic_slots.values[0..3]` before parsing unless the function is `SetDynamicValue1..4` itself.

### 3.1 Transition Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `Cut` | `Input?`, `Mix?` | If `Input` omitted/`0`: `CoreCommand::Cut { mix }`. If `Input` provided: stages `CoreCommand::SetPreview { mix, input }` then executes `CoreCommand::Cut { mix }` (use `CutDirect` to leave Preview unchanged). |
| `CutDirect` | `Input`, `Mix?` | `CoreCommand::CutDirect { mix, input }` (cuts `Input` directly to `Program` without changing `Preview`). |
| `Fade`, `Zoom`, `Wipe`, `Slide`, `Fly`, `CrossZoom`, `FlyRotate`, `Cube`, `CubeZoom`, `VerticalWipe`, `VerticalSlide`, `Merge`, `WipeReverse`, `SlideReverse` | `Input?`, `Duration?`, `Mix?` | Maps directly to `CoreCommand::StartTransition { mix, kind: TransitionKind::<Name>, duration_ms: non_zero(Duration).or(Some(500)), target_input: resolved_if_non_empty }`. |
| `Stinger1`..`Stinger4` | `Input?`, `Duration?`, `Mix?` | `CoreCommand::StartTransition { mix, kind: TransitionKind::Stinger1..4, duration_ms: non_zero(Duration), target_input }`. |
| `QuickPlay` | `Input?`, `Mix?` | `CoreCommand::QuickPlay { mix, input }` (if `Input` omitted, uses `mix.preview`). |
| `Transition1`..`Transition4` | `Input?`, `Mix?` | `CoreCommand::TriggerTransitionSlot { mix, transition_slot: TransitionSlotIndex::Slot1..4, target_input }`. |
| `SetTransitionEffect1`..`SetTransitionEffect4` | `Value` (`TransitionKind`) | Reads current slot duration from `snapshot.transitions.slots[i].duration_ms`, emits `CoreCommand::ConfigureTransitionSlot { config: TransitionSlotConfig { slot, effect, duration_ms } }`. |
| `SetTransitionDuration1`..`SetTransitionDuration4` | `Value` (`u32` ms) | Reads current slot effect, emits `CoreCommand::ConfigureTransitionSlot { config: TransitionSlotConfig { slot, effect, duration_ms } }`. |
| `SetFader` | `Value` (`0..=255`), `Mix?` | Computes `norm = val.clamp(0.0, 255.0) / 255.0` and converts via `snapshot.mixes[mix as usize].tbar.raw_to_logical(norm)` (handling `tbar.inverted` normatively per `01-core-state-presets.md`), then emits `CoreCommand::SetTBar { mix, position }`. |
| `FadeToBlack` | `Duration?` | If `Duration > 0`: `CoreCommand::SetFadeToBlack { active: !current_ftb, duration_ms: Some(Duration) }`, else `CoreCommand::ToggleFadeToBlack`. |
| `ReverseTransition` *(OpenMix ext)* | `Mix?` | `CoreCommand::ReverseTransition { mix }`. |
| `CancelTransition` *(OpenMix ext)* | `Mix?` | `CoreCommand::CancelTransition { mix }`. |

### 3.2 Overlay Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `OverlayInput1`..`OverlayInput4` | `Input?` | Resolves `Input` (when omitted/`""`/`"0"`, uses `snapshot.mixes[0].preview`, returning `EmptyPreview` if `None`) and emits `CoreCommand::OverlayToggle { channel: Channel1..4, input }`. |
| `OverlayInput1In`..`OverlayInput4In` | `Input` | `CoreCommand::OverlayIn { channel: Channel1..4, input }`. |
| `OverlayInput1Out`..`OverlayInput4Out` | *(none)* | `CoreCommand::OverlayOut { channel: Channel1..4 }`. |
| `OverlayInput1Off`..`OverlayInput4Off` | *(none)* | `CoreCommand::OverlayOff { channel: Channel1..4 }` (immediate cut off). |
| `OverlayInput1Zoom`..`OverlayInput4Zoom` | *(none)* | `CoreCommand::OverlayZoom { channel: Channel1..4 }`. |
| `OverlayInput1Last`..`OverlayInput4Last` | *(none)* | `CoreCommand::OverlayLast { channel: Channel1..4 }`. |
| `PreviewOverlayInput1`..`PreviewOverlayInput4` | `Input` | `CoreCommand::OverlayPreview { channel: Channel1..4, input }`. |
| `OverlayInputAllOff` | `Value?` (`"immediate"`) | `CoreCommand::OverlayAllOff { immediate: value.eq_ignore_ascii_case("immediate") }`. |

### 3.3 Audio Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `Audio` / `AudioOn` / `AudioOff` | `Input` | `ToggleInputMute { id }` / `SetInputMute { id, muted: false }` / `SetInputMute { id, muted: true }`. |
| `AudioAuto` / `AudioAutoOn` / `AudioAutoOff` | `Input` | `SetInputAutoMix { id, enabled: !cur / true / false }` (AFV toggle/on/off). |
| `SetVolume` | `Input`, `Value` (`0..=100` or `+=N`/`-=N`) | Supports absolute `0..=100` or relative `+=delta` / `-=delta` clamped `0..=100`; emits `CoreCommand::SetInputVolume { id, volume }`. |
| `SetVolumeFade` | `Input`, `Value` (`"vol,ms"`) | Parses `"target_vol,duration_ms"` (`target_vol` clamped `0.0..=100.0`, `duration_ms` clamped `1..=60_000`); spawns a cancellable Tokio ramp task in `openmix-api` interpolating `SetInputVolume` linearly in perceptual `0..=100` space at `20 ms` steps (cancels any prior fade task on the same `InputId`). |
| `SetBalance` | `Input`, `Value` (`-1.0..=1.0`) | `CoreCommand::SetInputBalance { id, balance }`. |
| `SetGain` | `Input`, `Value` (`-24..=24` or `0..=24` dB) | `CoreCommand::SetInputGainDb { id, gain_db }`. |
| `Solo` / `SoloOn` / `SoloOff` | `Input` | `CoreCommand::SetInputSolo { id, solo: !cur / true / false }`. |
| `AudioBus` / `AudioBusOn` / `AudioBusOff` | `Input`, `Value` (`"M,A..G"`) | Parses bus token (`M`, `A`..`G`, or comma-separated mask); emits `ToggleInputAudioBus` or `SetInputAudioBuses`. |
| `SetAudioDelay` | `Input`, `Value` (`0..=500` ms) | `CoreCommand::SetInputAudioDelay { id, delay_ms }`. |
| `SetMasterVolume` / `SetBusAVolume`..`SetBusGVolume` | `Value` (`0..=100` or `+=N`/`-=N`) | `CoreCommand::SetBusVolume { bus: Master | BusA..BusG, volume }`. |
| `SetHeadphonesVolume` | `Value` (`0..=100`) | Updates `headphones.volume` via `CoreCommand::SetHeadphones`. |
| `MasterAudio` / `MasterAudioOn` / `MasterAudioOff` | *(none)* | `ToggleBusMute { bus: Master }` / `SetBusMute { bus: Master, muted: false/true }`. |
| `BusAAudio` / `BusAAudioOn` / `BusAAudioOff`, `BusBAudio*` | *(none)* | `ToggleBusMute` / `SetBusMute` for `BusA` / `BusB`. |
| `BusXAudio` / `BusXAudioOn` / `BusXAudioOff` | `Value` (`"M,A..G"`) | `ToggleBusMute` / `SetBusMute` for the specified bus(es). |
| `BusXSendToMaster` / `BusXSendToMasterOn` / `BusXSendToMasterOff` | `Value` (`"A..G"`) | `CoreCommand::SetBusSendToMaster { bus, enabled }` (rejects `Master` with `InvalidParameter`). |
| `BusXSolo` / `BusXSoloOn` / `BusXSoloOff` | `Value` (`"A..G"`) | `CoreCommand::SetBusSolo { bus, solo }`. |

### 3.4 Input & Playback Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `PreviewInput` | `Input`, `Mix?` | `CoreCommand::SetPreview { mix, input }`. |
| `PreviewInputNext` / `PreviewInputPrevious` | `Mix?` | Computes next/previous 1-based slot wrapping `[1..=N]` from `mix.preview`, emits `CoreCommand::SetPreview { mix, input }`. |
| `ActiveInput` | `Input`, `Mix?` | `CoreCommand::CutDirect { mix, input }`. |
| `Play` / `Pause` / `PlayPause` / `Restart` | `Input` | `PlayInput` / `PauseInput` / `PlayPauseInput` / `RestartInput`. |
| `SetPosition` | `Input`, `Value` (`ms` or `+=N`/`-=N`) | `CoreCommand::SeekInput { id, position_ms }`. |
| `LoopOn` / `LoopOff` | `Input` | `CoreCommand::SetInputLoop { id, enabled: true / false }`. |
| `SetRate` | `Input`, `Value` (`0.1..=4.0`) | `CoreCommand::SetInputPlaybackRate { id, rate }`. |
| `MarkIn` / `MarkOut` / `MarkReset` / `MarkResetIn` / `MarkResetOut` | `Input` | Reads current `playback.position_ms` / existing marks and emits `CoreCommand::SetInputMarkPoints`. |
| `AutoPlayOn`/`Off`, `AutoPauseOn`/`Off`, `AutoRestartOn`/`Off` | `Input` | Updates corresponding flag on `SetInputAutoPlayback` preserving the other two flags. |
| `AddInput` | `Value` (`"Type\|PathOrSpec"`) | Parses `"Video\|path"`, `"Image\|path"`, `"AudioFile\|path"`, `"AudioDevice\|device_id"`, `"Colour\|#RRGGBB"`, `"TestPattern\|SmpteBars"`, `"Blank"`, etc. -> `CoreCommand::AddInput { ..., auto_assign_bus: true }`. |
| `RemoveInput` | `Input` | `CoreCommand::RemoveInput { id }`. |
| `MoveInput` | `Input`, `Value` (`1..=N`) | `CoreCommand::ReorderInput { id, new_slot }`. |
| `SetInputName` | `Input`, `Value` | `CoreCommand::RenameInput { id, title: value, short_title: None }`. |
| `NextItem` / `PreviousItem` / `SelectIndex` | `Input`, `Value` (`1-based index`) | For `InputKind::Playlist`, computes `index` (wrapping/clamping `active_playlist_index ± 1` for `NextItem`/`PreviousItem`, or `val - 1` 0-based for `SelectIndex`) and emits `CoreCommand::SelectPlaylistItem { id, index }` (core returns `CoreError::NotAPlaylistInput` / `InvalidParameter` if invalid). |
| `CreateVirtualInput` | `Input` | `CoreCommand::AddInput { source: InputSourceConfig::Virtual { source_input: id }, ..., auto_assign_bus: true }`. |
| `ResetInput` | `Input` | Resets visual/keying/CC state to defaults via `ResetInputTransform`, `SetInputCrop`, `SetInputFitMode`, `SetInputChromaKey`, `SetInputLumaKey`, `ResetInputColorCorrection`. |

### 3.5 Layer / MultiView & Visual Transform Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `SetLayer` / `SetMultiViewOverlay` | `Input` (parent), `Value` (`"layer_1_10,target_input"`) | Parses 1-based `LayerSlot::L1..L10` (`1..=10`) and resolves `target_input` (or `""`/`"None"` to clear); emits `CoreCommand::SetLayer { parent, layer_slot, layer }`. |
| `MoveLayer` / `MoveMultiViewOverlay` | `Input`, `Value` (`"from_1_10,to_1_10"`) | Swaps/moves layer slot configs via two `CoreCommand::SetLayer` commands. |
| `LayerOnOff` / `MultiViewOverlay` | `Input`, `Value` (`1..=10`) | Toggles `visible` on `LayerSlot` -> `CoreCommand::SetLayerVisibility { parent, layer_slot, visible }`. |
| `LayerOn` / `MultiViewOverlayOn` | `Input`, `Value` (`1..=10`) | `CoreCommand::SetLayerVisibility { parent, layer_slot, visible: true }`. |
| `LayerOff` / `MultiViewOverlayOff` | `Input`, `Value` (`1..=10`) | `CoreCommand::SetLayerVisibility { parent, layer_slot, visible: false }`. |
| `SetZoom` / `SetPanX` / `SetPanY` | `Input`, `Value` (`f32`) | Updates `zoom_x`/`zoom_y` (uniform) or `pan_x` or `pan_y` on `CoreCommand::SetInputTransform`. |
| `SetAlpha` | `Input`, `Value` (`0..=255`), `SelectedIndex?` (`1..=10`) | When `SelectedIndex` is `1..=10`, maps `0..=255` -> `opacity = val / 255.0` on that layer via `CoreCommand::SetLayer { parent, layer_slot, layer }`. When `SelectedIndex` is omitted/`-1`, normatively returns `ApiError::Unsupported("whole-input opacity is not supported in v1; specify SelectedIndex=1..10 for layer opacity".into())`. |
| `SetCCLiftRGB`/`R`/`G`/`B`, `SetCCGammaRGB`/`R`/`G`/`B`, `SetCCGainRGB`/`R`/`G`/`B`, `SetCCSaturation`, `SetCCHue` | `Input`, `Value` (`f32`) | Updates target field in `ColorCorrectionConfig` (enabling `enabled: true`) via `CoreCommand::SetInputColorCorrection`. |
| `ColourCorrectionReset` | `Input` | Emits `CoreCommand::ResetInputColorCorrection { id }`. |

### 3.6 Title & Text Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `SetText` | `Input`, `Value`, `SelectedName?`, `SelectedIndex?` | Resolves field name (`SelectedName`, or `SelectedIndex`-th key in `dynamic_fields.text` `BTreeMap`, or `"Text"` fallback) and emits `CoreCommand::SetInputTextField { id, field_name, value }`. |
| `SetImage` | `Input`, `Value` (path), `SelectedName?`, `SelectedIndex?` | Emits `CoreCommand::SetInputImageField { id, field_name, path: value }`. |
| `SetColor` / `SetTextColour` | `Input`, `Value` (`#RRGGBB` or `#RRGGBBAA`), `SelectedName?`, `SelectedIndex?` | Parses HTML hex color (`alpha` defaults `0xFF`) and emits `CoreCommand::SetInputColorField { id, field_name, rgba }`. |
| `SetTextVisible` / `On` / `Off`, `SetImageVisible` / `On` / `Off` | `Input`, `SelectedName?`, `SelectedIndex?` | Normatively returns `ApiError::Unsupported("title field visibility toggles are not supported in v1".into())` (title schema has no per-field visibility flag). |
| `PauseRender` / `ResumeRender` | `Input` | Normatively a **success no-op** (`200 OK` / `FUNCTION OK Completed`), as `StudioEngine` publishes every field mutation atomically per snapshot. |

### 3.7 Output, Recording, Streaming & Playlist Domain

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `StartRecording` / `StopRecording` / `StartStopRecording` | *(none)* | `CoreCommand::SetRecording { active: true / false / !cur }`. |
| `StartStreaming` / `StopStreaming` / `StartStopStreaming` | `Value?` (`""` or `"0"\|"1"\|"2"`) | Normative wire mapping: empty/omitted `Value` -> `channel: None` (all 3 channels); `"0"`, `"1"`, `"2"` -> `channel: Some(1)`, `Some(2)`, `Some(3)` respectively; any other value returns `ApiError::InvalidParameter`. Emits `CoreCommand::SetStreaming { channel, active }`. |
| `StartExternal` / `StopExternal` / `StartStopExternal` | *(none)* | `CoreCommand::SetExternalOutput { active: true / false / !cur }`. |
| `StartIsoRecord` / `StopIsoRecord` / `StartStopIsoRecord` *(and compat aliases `StartMultiCorder` / `StopMultiCorder` / `StartStopMultiCorder`)* | *(none)* | `CoreCommand::SetIsoRecorder { active: true / false / !cur }`. |
| `Fullscreen` / `FullscreenOn` / `FullscreenOff` | *(none)* | `CoreCommand::SetFullscreen { output_index: 1, active: !cur / true / false }`. |
| `SetOutputFullscreen` / `SetOutputFullscreen2` | `Value` (`Output\|Preview\|MultiView\|Input`), `Input?` | `CoreCommand::SetFullscreenSource { output_index: 1|2, source: OutputRoutingSource }`. |
| `StartPlayList` / `StopPlayList` / `SelectPlayList` | `Value?` (name) | `CoreCommand::SetPlaylistActive { active, playlist_name }`. |
| `NextPlayListEntry` / `PreviousPlayListEntry` | *(none)* | Computes `outputs.playlist.current_item_index ± 1` (clamped `>= 0`) and emits `CoreCommand::SetSessionPlaylistIndex { index }`. |
| `Snapshot` / `SnapshotInput` | `Input?`, `Value` (path) | Invokes optional `SnapshotCaptureSink::capture_program` / `capture_input` after validating `Value` is non-empty and within allowed output directory (returns `ApiError::Unsupported` if no capture sink is attached). |

### 3.8 Dynamic Slots, Presets & Auxiliary Mixes (Mix 2–4)

| Function | Params Used | Semantics & Mapping to `openmix-core` |
|---|---|---|
| `SetDynamicInput1`..`SetDynamicInput4` | `Value` (input ref) | Resolves `Value` (if empty/`"None"`, clears to `None`; else resolves `InputId`) and emits `CoreCommand::SetDynamicInput { dynamic_slot: Slot1..4, input }`. |
| `SetDynamicValue1`..`SetDynamicValue4` | `Value` (`String`) | `CoreCommand::SetDynamicValue { dynamic_slot: Slot1..4, value }` (never performs `Dynamic1..4` self-substitution on itself unless desired — stores literal `Value`). |
| `OpenPreset` | `Value` (path) | Validates `Value` within `preset_sandbox_dir` (when configured, rejecting traversal with `ForbiddenPath`); reads `.omx.json`/`.omx.toml` on `spawn_blocking`, calls `deserialize_preset`, and dispatches `CoreCommand::LoadPreset { preset }`. |
| `SavePreset` | `Value` (path) | Validates `Value` within `preset_sandbox_dir` (when configured, rejecting traversal with `ForbiddenPath`); calls `StudioPreset::from_snapshot(&sink.snapshot(), name, "")` + `serialize_preset`, performs an atomic temp-file + rename write on `spawn_blocking`, then dispatches `CoreCommand::MarkPresetSaved`. |
| `ResetStudio` *(OpenMix ext)* | *(none)* | `CoreCommand::ResetStudio`. |
| **Mix 2–4 Control** | `Mix=1\|2\|3` (or `"0,1"`) | Any Transition (`Cut`, `Fade`, `Wipe`, ..., `QuickPlay`, `Transition1..4`, `SetFader`), `PreviewInput`, `PreviewInputNext/Previous`, `ActiveInput`, or `CutDirect` accepts `Mix=0..3` (`0=Main`, `1=Mix2`, `2=Mix3`, `3=Mix4`). Attempting `FadeToBlack` with `Mix != 0` returns `UnsupportedOnAuxMix`. |

---

## 4. TCP Control & Live Subscription Protocol (Port 8099)

The TCP server listens on `127.0.0.1:8099` by default. Every message is UTF-8 encoded and framed by `\r\n` (accepts `\n` leniently on input; **always** emits `\r\n` on output).

### 4.1 Connection Lifecycle & Handshake

1. Immediately upon TCP accept (unless `require_auth` delays or gates commands — see Section 7.2), the server sends:
   ```text
   VERSION OK OpenMix 0.1.0\r\n
   ```
2. The client sends one command per line terminated by `\r\n` (max line length `65_536` bytes; exceeding returns `ER Line too long\r\n` and closes connection).
3. Command verbs are case-insensitive; response prefixes match the uppercase canonical verb.

### 4.2 Complete TCP Command Reference

| Client Request | Server Success Response | Server Error Response |
|---|---|---|
| `VERSION\r\n` | `VERSION OK OpenMix 0.1.0\r\n` | — |
| `FUNCTION <Name> [url_encoded_params]\r\n` | `FUNCTION OK Completed\r\n` | `FUNCTION ER <reason>\r\n` |
| `XML\r\n` | `XML <byte_len>\r\n<raw_utf8_xml>` | `XML ER <reason>\r\n` |
| `XMLTEXT <xpath>\r\n` | `XMLTEXT OK <text_value>\r\n` | `XMLTEXT ER <reason>\r\n` |
| `TALLY\r\n` | `TALLY OK <digits>\r\n` (e.g. `TALLY OK 1200\r\n`) | `TALLY ER <reason>\r\n` |
| `SUBSCRIBE TALLY\r\n` | `SUBSCRIBE OK TALLY\r\n` (followed by initial `TALLY OK <digits>\r\n` push) | `SUBSCRIBE ER <reason>\r\n` |
| `UNSUBSCRIBE TALLY\r\n` | `UNSUBSCRIBE OK TALLY\r\n` | `UNSUBSCRIBE ER <reason>\r\n` |
| `SUBSCRIBE ACTS\r\n` | `SUBSCRIBE OK ACTS\r\n` | `SUBSCRIBE ER <reason>\r\n` |
| `UNSUBSCRIBE ACTS\r\n` | `UNSUBSCRIBE OK ACTS\r\n` | `UNSUBSCRIBE ER <reason>\r\n` |
| `ACTS <Name> [InputSlot]\r\n` | `ACTS OK <Name> [InputSlot] <val>\r\n` | `ACTS ER <reason>\r\n` |
| `QUIT\r\n` | `QUIT OK\r\n` (then closes TCP socket gracefully) | — |
| *(unknown verb)* | — | `ER Unknown command\r\n` |

#### `FUNCTION` Parsing Rules
- Format: `FUNCTION <Name>` optionally followed by whitespace and URL-encoded `key=value&...` pairs, e.g.:
  - `FUNCTION Cut\r\n`
  - `FUNCTION PreviewInput Input=2&Mix=0\r\n`
  - `FUNCTION SetText Input=3&SelectedName=Headline&Value=Hello%20World\r\n`
- Query keys are parsed case-insensitively and percent-decoded (`application/x-www-form-urlencoded`).

#### `XML` Framing Rules
- `<byte_len>` is the exact UTF-8 **byte** length of the XML document (not character count).
- `<raw_utf8_xml>` immediately follows `\r\n` with no extra trailing delimiter required (clients read `<byte_len>` bytes).

#### `XMLTEXT <xpath>` Supported Subset
Clean-room XPath evaluator over the rendered XML snapshot supporting:
- Root normalization: leading `openmix/` (or the configured `XmlRootMode::CompatAlias(tag)` prefix when active) resolves to the document root.
- Element path traversal: `openmix/active`, `openmix/inputs/input[1]/@title`, `openmix/inputs/input[@number='2']/@state`.
- 1-based positional predicates: `[1]`, `[2]`, ...
- Attribute equality predicates: `[@attr='value']` or `[@attr="value"]`, `[@key='...']`, `[@number='1']`, `[@name='Headline']`.
- Terminal extraction: `/@attr` returns attribute value; terminal element returns element inner text (for `<input>` returns title text; for `<recording>` returns `"True"`/`"False"`).
- Missing node or invalid XPath returns `XMLTEXT ER Path not found\r\n` / `XMLTEXT ER Invalid XPath\r\n`.

#### `SUBSCRIBE TALLY` & Tally Digit Semantics
- Digits correspond 1:1 to slots `1..=N` in `StudioSnapshot::tally_string()`:
  - `'0'` = Off
  - `'1'` = Program (`Main.program`, either side of active `Main` transition, `OnAir`/`TransitionIn`/`TransitionOut` on Overlay `1..4`, or visible Program layer)
  - `'2'` = Preview (`Main.preview` or `Previewing` on Overlay `1..4`, when not Program)
- Whenever a `StudioEventKind::TallyChanged`, `InputAdded`, `InputRemoved`, `InputReordered`, `OverlayStateChanged`, `PresetLoaded`, or `StudioReset` changes `tally_string()`, subscribed sockets receive:
  `TALLY OK <digits>\r\n`
- Duplicate consecutive identical tally strings are suppressed.

#### `SUBSCRIBE ACTS` & Activator Wire Format
When subscribed via `SUBSCRIBE ACTS`, state changes emit one line per changed activator:
`ACTS OK <ActivatorName> [InputNumber] <Value>\r\n`
Where `<Value>` is `"1"`/`"0"` for boolean states or normalized float `"0.0000"`..`"1.0000"` for continuous faders.

Supported Activator Names (clean-room subset matching broadcast hardware surfaces):
- **Per-Input (`InputNumber` = 1-based slot):**
  - `Input` (`1` if input is Program on Main Mix, else `0`)
  - `InputMix2`, `InputMix3`, `InputMix4` (`1` if Program on Mix 2..4)
  - `InputPreview` (`1` if Preview on Main Mix)
  - `InputPreviewMix2`, `InputPreviewMix3`, `InputPreviewMix4`
  - `InputDynamic1`..`InputDynamic4` (`1` if assigned to `DynamicSlot::Slot1..4`)
  - `InputPlaying` (`1` if `PlaybackState::state == InputState::Running`)
  - `InputVolume` (`volume / 100.0`)
  - `InputAudio` (`1` if `!audio.muted && audio.has_audio`)
  - `InputAudioAuto` (`1` if `audio.auto_mix`)
  - `InputSolo` (`1` if `audio.solo`)
  - `InputMasterAudio`, `InputBusAAudio`..`InputBusGAudio` (`1` if routed to that bus)
  - `Overlay1`..`Overlay4` (`1` if this input is `OnAir`/`TransitionIn`/`TransitionOut` on that overlay channel)
- **Global / Bus Activators (no `InputNumber`):**
  - `Overlay1Any`..`Overlay4Any` (`1` if channel has any input active)
  - `FadeToBlack` (`1` if FTB active)
  - `Recording`, `Streaming`, `External`, `MultiCorder` (ISO recording alias), `Fullscreen` (`1` if active)
  - `MasterVolume`, `BusAVolume`..`BusGVolume` (`volume / 100.0`)
  - `MasterAudio`, `BusAAudio`..`BusGAudio` (`1` if `!bus.muted`)
  - `MasterHeadphones` (`1` if `!headphones.muted`)
  - `BusASolo`..`BusGSolo` (`1` if `bus.solo`)

---

## 5. WebSocket Real-Time API (`/api/v1/ws`)

### 5.1 Connection & Initial Handshake

1. Client connects to `ws://<host>:8088/api/v1/ws` (authenticated per Section 7.2 if auth is enabled).
2. Server immediately sends a `hello` + initial `snapshot` frame:
   ```json
   {
     "type": "snapshot",
     "version": "0.1.0",
     "revision": 42,
     "snapshot": { "...": "StudioSnapshot" },
     "meters": { "...": "AudioMeterFrame" }
   }
   ```

### 5.2 Server-to-Client Frames

| `type` | Trigger | Payload Summary |
|---|---|---|
| `snapshot` | Connect or `resync` on lag | Full `StudioSnapshot` + latest `AudioMeterFrame`. |
| `event` | Each `StudioEvent` from broadcast | `{ "type": "event", "revision": u64, "timestamp_us": u64, "event": StudioEventKind }`. |
| `tally` | Any tally change (convenience frame) | `{ "type": "tally", "revision": u64, "tally_string": "1200", "program": InputId?, "preview": InputId? }`. |
| `meters` | Throttled timer (default `50 ms` = `20 Hz`) | `{ "type": "meters", "meters": AudioMeterFrame }` — **suppressed** if client unsubscribed from `"meters"` or if all meters are unchanged below noise floor (`< 1e-5`) and no clip changed. |
| `ack` | Response to client command | `{ "type": "ack", "id": "req-1", "ok": true, "revision": u64 }`. |
| `error` | Failed command or invalid frame | `{ "type": "error", "id": "req-1", "code": "EmptyPreview", "message": "..." }`. |
| `pong` | Heartbeat response | `{ "type": "pong", "ts": u64 }`. |

### 5.3 Client-to-Server Frames

1. **Execute Named Function:**
   ```json
   {
     "type": "function",
     "id": "req-1",
     "function": "Fade",
     "params": { "Input": "2", "Duration": 500, "Mix": 0 }
   }
   ```
2. **Execute Typed `CoreCommand`:**
   ```json
   {
     "type": "command",
     "id": "req-2",
     "command": { "Cut": { "mix": "Main" } }
   }
   ```
3. **Configure Subscriptions & Meter Throttle:**
   ```json
   {
     "type": "subscribe",
     "streams": ["events", "tally", "meters"],
     "meter_interval_ms": 50
   }
   ```
   (`meter_interval_ms` clamped to `16..=1000` ms.)
4. **Ping:** `{ "type": "ping", "ts": 123456 }` -> `{ "type": "pong", "ts": 123456 }`.

---

## 6. Shortcuts, Triggers & Activators Subsystem

### 6.1 Shortcut & Trigger Rule Data Model

All shortcuts, internal input triggers, and hardware activator bindings are stored in a clean-room JSON/TOML-serializable rule bank managed by `ShortcutEngine`:

```rust
use uuid::Uuid;
use openmix_core::{InputId, InputTarget, MixId};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriggerSource {
    Keyboard {
        key: String,           // e.g. "Space", "F1", "KeyA", "Digit1"
        modifiers: KeyModifiers,
        global: bool,          // false = app-focused only, true = OS-global hotkey
    },
    Http { endpoint_tag: String },
    Tcp { command_tag: String },
    WebSocket { client_tag: String },
    Midi {
        device: Option<String>, // None = any connected MIDI device
        channel: u8,            // 1..=16
        kind: MidiMessageKind,  // NoteOn, NoteOff, ControlChange, PitchBend
        number: u8,             // 0..=127 (note or CC number)
        value_match: Option<u8>,// None = any value (or continuous fader), Some(v) = exact match
    },
    Osc {
        address: String,        // e.g. "/openmix/cut"
    },
    InputEvent {
        input: InputId,
        kind: InputTriggerKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MidiMessageKind {
    NoteOn,
    NoteOff,
    ControlChange,
    PitchBend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputTriggerKind {
    OnTransitionIn,
    OnTransitionOut,
    OnOverlayIn,
    OnOverlayOut,
    OnCompletion,
    /// Audio level threshold in hundredths of a decibel (`-600` = `-6.0 dB`, `-1200` = `-12.0 dB`).
    OnAudioThresholdDb { threshold_centi_db: i32 },
    OnSourceConnected,
    OnSourceDisconnected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutAction {
    pub function: String,             // Any function from Section 3
    pub target: Option<InputTarget>,  // Supports Id, Slot, Active, Preview, Title, Dynamic(1..4)
    pub value: String,                // Supports "Dynamic1".."Dynamic4" substitution
    pub duration_ms: u32,
    pub selected_name: Option<String>,
    pub selected_index: Option<i32>,
    pub mix: MixId,
    pub channel: Option<u8>,
    pub delay_ms: u32,                // 0 = immediate; >0 schedules via Tokio sleep
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShortcutRule {
    pub id: Uuid,
    pub title: String,
    pub enabled: bool,
    pub trigger: TriggerSource,
    pub action: ShortcutAction,
}
```

### 6.2 Trigger Execution, Delay & Anti-Loop Guards

1. **Delayed Execution:** If `action.delay_ms > 0`, `ShortcutEngine` spawns a cancellable Tokio timer task (`tokio::time::sleep(Duration::from_millis(delay_ms))`) that re-resolves `Dynamic` targets at fire time and dispatches to `CommandSink`. Calling `ClearPendingTriggers` or removing the rule cancels pending timers cleanly.
2. **Continuous Fader Scaling & Lever Inversion (MIDI CC / OSC Float):**
   - For continuous-value functions (`SetVolume`, `SetMasterVolume`, `SetBus*Volume`, `SetFader`, `SetPanX/Y`, `SetZoom`, `SetBalance`) triggered by MIDI CC (`0..=127`) or OSC float (`0.0..=1.0`), when `action.value` is empty, `ShortcutEngine` maps the incoming normalized `0.0..=1.0` value linearly to the function's target range (`0..=100` for volume, `-1.0..=1.0` for balance; for `SetFader`, calls `snapshot.mixes[mix].tbar.raw_to_logical(norm)` before emitting `CoreCommand::SetTBar`).
3. **Keyboard Event Integration & Precedence (`openmix-ui` <-> `openmix-app` <-> `openmix-api`):**
   - Per `ARCHITECTURE.md`, `openmix-ui` does **not** depend on `openmix-api`. Instead, `openmix-api` exposes `ShortcutEngine::handle_key(&self, event: KeyInputEvent) -> bool` (non-blocking; spawns async dispatch and returns `true` if an enabled `TriggerSource::Keyboard` rule matched).
   - `openmix-app` wires `openmix-ui`'s post-focus-guard unfocused key events (when `!ctx.wants_keyboard_input() && !modal_key_capture_active`) to `ShortcutEngine::handle_key` **first**. If a user-configured `ShortcutRule` matches, it executes and suppresses `openmix-ui`'s built-in default hotkey for that key; otherwise `openmix-ui` executes its default hotkey from `06-studio-ui-ux.md`.
   - `TriggerSource::Keyboard { global: true, .. }` (OS-wide background hotkeys) is strictly optional and feature-gated in `openmix-app` (`feature = "global-hotkeys"`); headless CI in `openmix-api` tests `ShortcutEngine::handle_key` directly.
4. **Self-Transition Safety Guard:** Rules bound to `InputTriggerKind::OnTransitionIn` or `OnTransitionOut` **must not** execute Main-Mix transition functions (`Transition1..4`, `Stinger1..4`, `Cut`, `Fade`, etc. targeting `MixId::Main`) — rejected at validation time and ignored at runtime to prevent infinite transition feedback.
5. **Rate-Limit Anti-Loop Guard:** Each `ShortcutRule` tracks a sliding `10 s` execution timestamp window. If a single `InputEvent` trigger fires more than **5 times within 10 seconds**, further automated firings are suppressed for the remainder of the window with a `tracing::warn!` log.

### 6.3 Dynamic Inputs (`DynamicInput1..4`) & Dynamic Values (`DynamicValue1..4`)

- Stored authoritatively in `openmix-core::DynamicSlotsState` (`inputs: [Option<InputId>; 4]`, `values: [String; 4]`).
- Updated via `SetDynamicInput1..4` / `SetDynamicValue1..4` from HTTP, TCP, WS, or Shortcuts.
- Whenever a `ShortcutAction` or HTTP/TCP function has `Input` equal to `Dynamic1..4` (or `InputTarget::Dynamic(Slot1..4)`), it resolves to `snapshot.dynamic_slots.inputs[slot]` at execution time.
- Whenever `Value` equals `"Dynamic1"`..`"Dynamic4"` (exact case-insensitive match), it substitutes `snapshot.dynamic_slots.values[slot]` at execution time.

#### `ActivatorRule` & Trait Boundaries (`MidiBackend`, `OscBackend`)

- **Bidirectional Activator Rules (`ActivatorRule`):**
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub enum ActivatorKind {
      InputProgram,
      InputPreview,
      InputPlaying,
      InputAudio,
      InputAudioAuto,
      InputSolo,
      OverlayActive(openmix_core::OverlayChannel),
      FadeToBlack,
      Recording,
      Streaming,
      External,
      IsoRecording,
      Fullscreen,
      MasterAudio,
      BusAudio(openmix_core::AudioBusId),
      BusVolume(openmix_core::AudioBusId),
      InputVolume,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub enum ActivatorOutputTarget {
      MidiOut {
          device: Option<String>,
          channel: u8,         // 1..=16
          kind: MidiMessageKind,
          number: u8,          // 0..=127
          on_value: u8,        // 0..=127
          off_value: u8,       // 0..=127
      },
      OscOut {
          target_addr: std::net::SocketAddr,
          address: String,
      },
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct ActivatorRule {
      pub id: Uuid,
      pub kind: ActivatorKind,
      pub input: Option<InputId>,
      pub target: ActivatorOutputTarget,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct MidiInboundEvent {
      pub device: String,
      pub channel: u8, // 1..=16
      pub kind: MidiMessageKind,
      pub number: u8,  // 0..=127
      pub value: u8,   // 0..=127 (or 14-bit scaled to 0..=127)
  }

  #[derive(Debug, Clone, PartialEq)]
  pub struct OscInboundEvent {
      pub source: std::net::SocketAddr,
      pub address: String,
      pub value: Option<f32>,
  }
  ```
- **Trait Isolation for CI:**
  ```rust
  pub trait MidiBackend: Send + Sync + std::fmt::Debug {
      fn send_message(&self, device: Option<&str>, bytes: [u8; 3]) -> Result<(), String>;
      fn take_inbound_rx(&self) -> Option<tokio::sync::mpsc::Receiver<MidiInboundEvent>>;
  }

  pub trait OscBackend: Send + Sync + std::fmt::Debug {
      fn send_osc(&self, addr: std::net::SocketAddr, path: &str, arg: f32) -> Result<(), String>;
      fn take_inbound_rx(&self) -> Option<tokio::sync::mpsc::Receiver<OscInboundEvent>>;
  }
  ```
  Production builds wire `midir` / `rosc` UDP sockets; Room B tests wire `MockMidiBackend` / `MockOscBackend` with deterministic in-memory channels.

---

## 7. Security, Binding & Concurrency Contract

### 7.1 Network Binding Defaults

```rust
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ApiAuthConfig {
    pub mode: AuthMode,
    /// If true, `GET /api/v1/health` responds without credentials for local/probe checks.
    pub allow_unauthenticated_health: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ApiConfig {
    /// Default: `127.0.0.1:8088` (HTTP + WebSocket).
    pub http_bind: std::net::SocketAddr,
    /// Default: `127.0.0.1:8099` (TCP control protocol).
    pub tcp_bind: std::net::SocketAddr,
    /// Must be explicitly set `true` to bind non-loopback interfaces (e.g., `0.0.0.0`).
    pub allow_lan_bind: bool,
    /// Optional bearer/basic authentication across HTTP, WS, and TCP.
    pub auth: ApiAuthConfig,
    /// Default: `XmlRootMode::OpenMix`.
    pub xml_root_mode: XmlRootMode,
    /// Default: `false` (`/api/` returns 500 on command error for legacy compat).
    pub strict_http_status: bool,
    /// Allowed CORS origins (empty = same-origin / localhost only).
    pub cors_allowed_origins: Vec<String>,
    /// Max HTTP request body bytes (default: 1 MiB).
    pub max_http_body_bytes: usize,
    /// Default WebSocket meter push interval (default: 50 ms).
    pub default_meter_interval_ms: u64,
    /// Max concurrent TCP + WS connections (default: 128).
    pub max_connections: usize,
    /// Optional sandbox directory restricting `OpenPreset` / `SavePreset` / `Snapshot` file paths.
    pub preset_sandbox_dir: Option<std::path::PathBuf>,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            http_bind: std::net::SocketAddr::from(([127, 0, 0, 1], 8088)),
            tcp_bind: std::net::SocketAddr::from(([127, 0, 0, 1], 8099)),
            allow_lan_bind: false,
            auth: ApiAuthConfig::default(),
            xml_root_mode: XmlRootMode::OpenMix,
            strict_http_status: false,
            cors_allowed_origins: Vec::new(),
            max_http_body_bytes: 1_048_576,
            default_meter_interval_ms: 50,
            max_connections: 128,
            preset_sandbox_dir: None,
        }
    }
}
```

- **Secret-Redacting `Debug`:** `AuthMode`, `ApiAuthConfig`, and `ApiConfig` MUST implement `std::fmt::Debug` manually, redacting `token` and `password` as `"[REDACTED]"` so configuration logs never leak credentials.
- **Localhost-First Security Invariant:** Out of the box, `ApiConfig::default()` binds strictly to loopback (`127.0.0.1:8088` and `127.0.0.1:8099`).
- **Opt-In LAN Binding:** Binding to a non-loopback address (e.g., `0.0.0.0:8088`) requires explicit user opt-in in config (`allow_lan_bind: bool`). If `allow_lan_bind == true` and `auth.mode == AuthMode::None`, the server logs a prominent startup warning (`tracing::warn!`).

### 7.2 Authentication Contract

```rust
#[derive(Clone, PartialEq, Eq, Default)]
pub enum AuthMode {
    #[default]
    None,
    BearerToken { token: String },
    Basic { username: String, password: String },
}
```

1. **Constant-Time Verification:** All token and password comparisons MUST use `subtle::ConstantTimeEq` over fixed-length digests or equal-length checks to avoid timing side-channels. Never log raw tokens/passwords.
2. **HTTP & WebSocket:**
   - Checks `Authorization: Bearer <token>` or `Authorization: Basic <base64>` header on `/api/`, `/api/v1/*`, and `/api/v1/ws` (excluding `/api/v1/health` minimal liveness probe if `allow_unauthenticated_health == true`).
   - Returns `401 Unauthorized` with `WWW-Authenticate` header on failure.
3. **TCP Port 8099:**
   - When `AuthMode != None`, newly accepted connections enter `Unauthenticated` state (server sends `VERSION OK OpenMix 0.1.0\r\n` or `AUTH REQUIRED\r\n`, configurable; default sends `VERSION OK` and rejects any command other than `AUTH <token>\r\n` / `QUIT\r\n` with `ER Authentication required\r\n`).
   - Sending `AUTH <token_or_user:pass>\r\n` transitions the session to `Authenticated` with `AUTH OK\r\n`, or `AUTH ER Invalid credentials\r\n` (disconnecting after 3 failed attempts).

### 7.3 Graceful Shutdown & Lifecycle

`ApiServer::serve(config, sink, shortcuts, shutdown_token)` binds listeners (supporting port `:0` ephemeral binding for parallel CI tests and returning the bound `SocketAddr`s immediately via a readiness handle), spawns the HTTP/WS `axum::serve` task, TCP accept loop, and `ShortcutEngine` event-listener task on Tokio:
1. When `CancellationToken::cancel()` fires:
   - Stops accepting new HTTP, WS, and TCP connections immediately.
   - Sends WebSocket `Close` frames (`1001 Going Away`) and TCP `QUIT OK\r\n` / EOF cleanly.
   - Aborts/cancels pending `SetVolumeFade` and delayed `ShortcutAction` timers.
   - Awaits all active connection tasks up to a bounded drain deadline (`2 s`), then returns `Ok(())` cleanly with zero leaked tasks.

---

## 8. Acceptance Criteria & Integration Test Matrix (Room B)

### 8.1 Acceptance Criteria

| ID | Criterion | Verification |
|---|---|---|
| `AC-API-01` | `#![forbid(unsafe_code)]`, passes `cargo fmt --all -- --check`, `cargo clippy -p openmix-api --all-targets -- -D warnings`, and `cargo test -p openmix-api` on Windows and Linux CI. | CI gate |
| `AC-API-02` | `GET /api/` produces valid UTF-8 XML matching the Section 2.2 schema with `<openmix>`, `<version>`, `<inputs>`, `<overlays>`, `<preview>`, `<active>`, `<fadeToBlack>`, `<transitions>`, `<recording>`, `<external>`, `<streaming>`, `<playList>`, `<multiCorder>`, `<fullscreen>`, `<mix>`, `<audio>` (`<master>` + `<busA>..<busG>`), `<dynamic>`, and zero proprietary edition/license fields. | Unit + XML schema tests |
| `AC-API-03` | `GET`/`POST /api/?Function=...` and `/api/v1/command` support the full Section 3 catalog, deterministic 7-step input resolution (`Dynamic1..4`, Preview `0`/empty, Active `-1`, UUID, slot `1..N`, exact title, case-insensitive title), `DynamicValue1..4` substitution, and multi-mix `"0,1"` targeting. | Integration tests |
| `AC-API-04` | TCP port `8099` implements `\r\n` framing, `VERSION OK`, `FUNCTION`, `XML <len>\r\n`, `XMLTEXT <xpath>`, `TALLY`, `SUBSCRIBE/UNSUBSCRIBE TALLY` (push on change, deduplicated), `SUBSCRIBE/UNSUBSCRIBE ACTS`, `ACTS`, `QUIT`, and `<CMD> ER ...` without blocking other clients if one client stalls. | TCP integration tests |
| `AC-API-05` | WebSocket `/api/v1/ws` delivers initial `snapshot`, live incremental `event` frames, throttled `meters` frames, bidirectional `command`/`function` acks, and automatic `resync` on broadcast lag. | WS integration tests |
| `AC-API-06` | `ShortcutEngine` evaluates Keyboard, HTTP, TCP, WS, MIDI (`MockMidiBackend`), OSC (`MockOscBackend`), and `InputEvent` triggers, enforces delay timers, continuous CC scaling, self-transition recursion ban, and `>5 / 10s` loop suppression. | Unit + async tests |
| `AC-API-07` | Default localhost binding (`127.0.0.1`), constant-time Bearer/Basic/TCP `AUTH` enforcement, connection limits, and clean `CancellationToken` graceful shutdown pass with zero dangling tasks. | Security & lifecycle tests |

### 8.2 Room B Integration Test Matrix (`crates/openmix-api/tests/`)

All tests bind to `127.0.0.1:0` (ephemeral OS-assigned ports) against an in-process `StudioEngine` + `EngineCommandSink` (zero GPU, audio device, or camera dependencies):

| Test ID | Scope | Scenario & Assertions |
|---|---|---|
| `API-01` | XML Snapshot Schema | Populate 3 inputs (Video, Title with `<text>`/`<image>`/`<color>`, MultiView layer input), set Program=1, Preview=2, Overlay 3=2, Bus A routed, `Dynamic1`=Input 1, `DynamicValue1`="Live". `GET /api/` -> verify `200 OK`, `application/xml`, exact XML tags/attributes, `<version>`, zero `<edition>` tags, and `AudioMeterFrame` `meterF1`/`meterF2` values. |
| `API-02` | XML Compat Mode | Enable `XmlRootMode::CompatAlias("studio".into())`; verify root element switches to `<studio>` and `XMLTEXT` resolves both `openmix/...` and `studio/...`. |
| `API-03` | Input Resolution Order | Test `Input=` empty/`0` (Preview), `-1` (Active), `-3` (rejected), UUID, `1..N` slot, exact case-sensitive title, case-insensitive fallback, `Dynamic1..4`, and unknown input error (`500` on `/api/`, `404` on `/api/v1/command`). |
| `API-04` | HTTP GET & POST Commands | Execute `PreviewInput`, `Cut`, `Fade&Duration=250`, `SetFader&Value=128`, `OverlayInput1In`, `SetVolume&Value=50`, `AudioBusOn&Value=B`, `SetText&SelectedName=Headline&Value=Dynamic1` via both `GET` query and `POST` form/JSON; verify `"Function completed successfully."` and mutated `StudioSnapshot`. |
| `API-05` | Multi-Mix & Aux Commands | Execute `PreviewInput&Input=3&Mix=1`, `Cut&Mix=1`, and `Fade&Mix=0,1`; verify `mixes[1]` updates independently from `mixes[0]`; verify `FadeToBlack&Mix=1` returns error (`UnsupportedOnAuxMix`). |
| `API-06` | Native JSON v1 REST | Exercise `GET /api/v1/health`, `GET /api/v1/state` (`If-None-Match` -> `304`), `GET /api/v1/state?meters=true`, `POST /api/v1/command` (both typed `CoreCommand` and named function), and `400`/`409`/`422` semantic status codes. |
| `API-07` | Async Volume Fade | Call `SetVolumeFade&Input=1&Value=20,100` using `tokio::time::pause()` / advance; verify smooth interpolation to `20.0`, and verify a second `SetVolumeFade` cancels the first cleanly. |
| `API-08` | TCP Handshake & Commands | Connect TCP client; assert immediate `VERSION OK OpenMix 0.1.0\r\n`; send `VERSION`, `TALLY`, `FUNCTION Cut`, `XML` (parse exact `<byte_len>` payload), `QUIT` -> assert `QUIT OK\r\n` and EOF. |
| `API-09` | TCP `XMLTEXT` XPath | Query `openmix/active`, `openmix/inputs/input[1]/@title`, `openmix/inputs/input[@number='2']/@state`, `openmix/audio/busA/@muted`, and invalid path -> verify exact `XMLTEXT OK ...` and `XMLTEXT ER ...`. |
| `API-10` | TCP `SUBSCRIBE TALLY` | Subscribe two TCP clients; perform `SetPreview` (Slot 2), `Cut`, `OverlayInput3In` (Slot 3); assert both receive `TALLY OK 211` / updated digit strings with zero duplicate pushes; test `UNSUBSCRIBE TALLY` stops pushes. |
| `API-11` | TCP `SUBSCRIBE ACTS` | Send `SUBSCRIBE ACTS`; toggle `SetRecording`, `SetStreaming`, `SetInputMute`, `OverlayInput1In`, `ToggleFadeToBlack`; assert `ACTS OK Recording 1`, `ACTS OK InputAudio 1 0`, `ACTS OK Overlay1 2 1`, `ACTS OK FadeToBlack 1` lines arrive; verify `ACTS Input 1` one-shot query. |
| `API-12` | TCP Slow-Client Isolation | Connect one stalling TCP client (never reads) alongside a healthy `SUBSCRIBE TALLY` client; send 200 rapid `Cut` commands; assert healthy client receives updates within `< 500 ms` and server outbound queue/memory stays strictly bounded. |
| `API-13` | WebSocket Snapshot & Events | Connect `/api/v1/ws`; assert initial `snapshot` frame; dispatch `{ "type": "function", "id": "1", "function": "Cut" }`; assert `ack` + `event` (`TallyChanged`, `TransitionCompleted`) + `tally` frames. |
| `API-14` | WebSocket Meter Throttling | Configure `meter_interval_ms: 50`; push 100 `AudioMeterFrame` updates in `200 ms`; assert WS client receives ~`4–5` coalesced `meters` frames (never 100), and `subscribe` without `"meters"` suppresses meter frames. |
| `API-15` | WebSocket Lag Recovery | Force `broadcast::Receiver` overflow on a slow WS subscriber; assert server emits `{ "type": "snapshot", ... }` resync frame cleanly. |
| `API-16` | Shortcuts & Delayed Triggers | Register `Keyboard(Space -> Cut)`, `InputEvent(OnTransitionIn -> AudioOn, delay_ms: 50)`, `InputEvent(OnCompletion -> PreviewInputNext)`; verify execution, delay timing, and `DELETE /api/v1/shortcuts/{id}`. |
| `API-17` | Anti-Loop & Recursion Guards | Attempt registering `OnTransitionIn -> Fade (Mix=Main)` -> rejected; fire an `InputEvent` rule 8 times inside 2 seconds -> assert executions `1..=5` run and `6..=8` are suppressed. |
| `API-18` | MIDI & OSC Mock Integration | Wire `MockMidiBackend` & `MockOscBackend`; inject MIDI CC `7` value `64` mapped to `SetVolume` -> verify ~`50.4` volume; inject OSC `/openmix/cut` -> verify `Cut`; verify `ActivatorRule` emits MIDI feedback bytes on `TallyChanged`. |
| `API-19` | Authentication & Limits | Enable `AuthMode::BearerToken`; verify unauthenticated `GET /api/`, `/api/v1/state`, `/api/v1/ws` return `401`; verify TCP rejects `FUNCTION Cut` before `AUTH` and disconnects after 3 bad `AUTH` attempts; verify oversized HTTP body returns `413` and oversized TCP line returns `ER`. |
| `API-20` | Graceful Shutdown | With active HTTP, WS, TCP (`SUBSCRIBE TALLY`), and `SetVolumeFade` timer tasks running, trigger `CancellationToken::cancel()`; assert WS receives `Close`, TCP closes cleanly, and `ApiServer::serve` exits within `2 s` with zero leaked tasks. |
