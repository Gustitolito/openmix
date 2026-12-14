# Spec 13 — Ecosystem, Virtual Camera, Web Browser, PTZ, Media Plugins & Per-App Audio (`v0.6.0`)

- **Document ID:** `SPEC-13`
- **Crates:** `openmix-core`, `openmix-audio`, `openmix-video`, `openmix-vcam-win` (Windows DirectShow filter), `openmix-api`, `openmix-ui`, `openmix-app`
- **Status:** Active (`v0.6.0` Milestone #7 — Issues `#10`, `#11`, `#12`, `#13`, `#14`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]` default; narrowly isolated `#![warn(clippy::undocumented_unsafe_blocks)]` only on OS FFI / COM / shared-memory / `dlopen` boundaries; `clippy::pedantic` clean; `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

`v0.6.0` transforms OpenMix from a standalone switcher into an open broadcast ecosystem covering five cleanly separated subsystems:

1. **Virtual Camera Output (`#10`):** Route Program, Preview, Multiview, Mix 2–4, or any Input to conferencing and streaming apps (Zoom, Teams, Google Meet, Discord, browsers) via:
   - **Windows:** Lock-free Shared Memory video ring (`Local\OpenMixVirtualCam_Video_v1` + named frame event) paired with a clean-room Apache-2.0 DirectShow video capture source filter (`openmix_vcam.dll` / `crates/openmix-vcam-win`) supporting per-user `HKCU` registration (no Administrator elevation required) as `"OpenMix Virtual Camera"`.
   - **Linux:** Native `v4l2loopback` device enumerator and output writer (`/dev/videoN` with `V4L2_CAP_VIDEO_OUTPUT`, negotiating `YUYV` / `NV12` / `RGB24`).
   - **Cross-Platform / Headless Fallback:** Built-in HTTP MJPEG virtual camera preview stream (`GET /api/v1/outputs/virtual-camera/stream.mjpeg` when active) plus `VirtualCameraReader` for deterministic E2E pixel verification on both Windows and Linux CI.
2. **Web Browser Input (`#11`):** Render live HTML5/CSS3/JS pages (alerts, scoreboards, dashboards, transparent broadcast overlays) at `1..=60` fps with **true 32-bit transparent alpha (`Rgba8`, `AlphaMode::Straight`)** by driving a user-installed local Chromium / Microsoft Edge binary over the standard **Chrome DevTools Protocol (CDP)** (`--headless=new --remote-debugging-port=0`), with zero bundled proprietary/LGPL 250 MB browser binaries, isolated temporary profile directories, strict URL scheme policy, interactive mouse/keyboard/scroll forwarding, custom CSS injection, and zero-orphan process teardown.
3. **PTZ Camera Control (`#12`):** Per-input Pan/Tilt/Zoom/Focus camera control supporting public **Sony VISCA-over-IP** (UDP and TCP with 8-byte packet framing), **Raw VISCA-over-UDP**, **ONVIF Profile S/T SOAP 1.2** (with WS-UsernameToken SHA-1 digest auth and **WS-Discovery** LAN scanner), and **Virtual/Simulated PTZ** (for local software testing and digital Pan/Tilt/Zoom). Up to 16 named presets per camera, controllable via Shortcuts, REST/WebSocket API, Mobile Web Controller (`PTZ` tab), and Desktop PTZ Controller UI.
4. **Optional Network & Hardware Media Plugins (`#13`):** Clean-room, versioned **OpenMix Media Plugin C ABI v1** (`docs/plugin-sdk/openmix_plugin_v1.h`), safe dynamic library loader (`.dll` / `.so`), plugin registry with source discovery, video+audio ingest, external output sink, and Preview/Program Tally forwarding. Enables third-party or user-built NDI, SDI, and capture-hardware adapters without bundling any proprietary SDKs into OpenMix.
5. **Per-Application Audio Capture (`#14`):** Capture isolated desktop application audio without virtual audio cables:
   - **Windows 10 20H1+ / Windows 11:** Native **WASAPI Process Loopback** (`ActivateAudioInterfaceAsync` with `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` + `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`), supporting include-tree or exclude-tree mode, running audio-app enumeration, and automatic reconnect by process name.
   - **Linux:** Native **PipeWire** per-application audio node discovery (`pw-dump`) and isolated `f32` stereo capture (`pw-record --target <serial>`), with graceful fallback when PipeWire is unavailable.

### Universal Invariants
- **Preset Backward Compatibility (`PRESET_SCHEMA_VERSION = 1`):** Every new field on `StudioSnapshot`, `InputRecord`, `InputPreset`, `OutputsConfigPreset`, and `StudioPreset` MUST use `#[serde(default)]` and serialize cleanly in both JSON and TOML (no sparse `Vec<Option<T>>` in TOML!). Every `v0.1`–`v0.5` preset MUST load without error.
- **Zero-Allocation RT Audio Path:** Per-application audio capture runs on a dedicated worker thread pushing into the existing lock-free `rtrb` `AudioInputProducer`. The RT audio render callback performs zero allocations and zero syscalls.
- **Zero-Orphan Teardown:** Closing or removing any browser input, plugin source, virtual camera sink, PTZ controller, or app-audio capture MUST cleanly terminate child processes/threads and clean up temporary profile directories.
- **Credential Hygiene:** PTZ ONVIF passwords MUST be redacted (`"***"`) in `Debug`, logs, API snapshot/GET responses, and XML outputs.
- **100% ASCII UI Labels:** All Desktop UI widgets and modals in `openmix-ui` MUST use pure ASCII labels (plus vector-painted status dots/arrows via `egui::Painter`) to guarantee zero missing-glyph boxes (`[]`) on Windows and Linux fonts.

---

## 1. Domain Model (`openmix-core`)

### 1.1 Web Browser Input (`crates/openmix-core/src/input.rs`, `crates/openmix-core/src/browser.rs`)

Add `InputKind::WebBrowser`:
- `is_time_based()`: `false`
- `default_has_audio()`: `false` (browser input is muted by default; optional audio routing may be enabled in future or via per-app audio)
- `default_auto_mix()`: `true`

Add `WebBrowserConfig` in `crates/openmix-core/src/browser.rs` (re-exported from `openmix-core`):
```rust
pub const MAX_BROWSER_WIDTH: u32 = 3840;
pub const MAX_BROWSER_HEIGHT: u32 = 2160;
pub const MIN_BROWSER_DIMENSION: u32 = 64;
pub const MIN_BROWSER_FPS: u8 = 1;
pub const MAX_BROWSER_FPS: u8 = 60;
pub const MAX_BROWSER_CUSTOM_CSS_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebBrowserConfig {
    /// Target URL (`http://`, `https://`, or `data:text/html,...`).
    pub url: String,
    /// Viewport width in CSS pixels (`64..=3840`, default `1920`).
    pub width: u32,
    /// Viewport height in CSS pixels (`64..=2160`, default `1080`).
    pub height: u32,
    /// Target capture frame rate (`1..=60`, default `30`).
    pub fps: u8,
    /// Transparent RGBA background override (`default: true`).
    pub transparent_background: bool,
    /// Optional CSS injected after document load (max 64 KiB).
    pub custom_css: String,
    /// Mute browser audio output (`default: true`).
    pub mute_audio: bool,
    /// Suspend rendering when input is not active on Program, Preview, or Overlays.
    pub shutdown_when_not_visible: bool,
    /// Automatically reload page when transitioning onto Program or an Overlay.
    pub refresh_on_program: bool,
}
```
Validation rules (`WebBrowserConfig::validate()`):
- `url`: non-empty, trimmed length `<= 8192`, zero ASCII control chars (`< 0x20` or `0x7F`), scheme MUST be `http`, `https`, or `data` (specifically `data:text/html` — reject `file:`, `javascript:`, `chrome:`, `edge:`, `about:` except `about:blank`).
- `width`: `64..=3840`, `height`: `64..=2160`, `fps`: `1..=60`.
- `custom_css.len() <= 65_536`.

Extend `InputSourceConfig`:
- `InputSourceConfig::WebBrowser(WebBrowserConfig)` -> `InputKind::WebBrowser`.

Browser interaction events (`crates/openmix-core/src/browser.rs`):
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserMouseEvent {
    Move { x: f32, y: f32 },
    Down { x: f32, y: f32, button: BrowserMouseButton, click_count: u8 },
    Up { x: f32, y: f32, button: BrowserMouseButton, click_count: u8 },
    Wheel { x: f32, y: f32, delta_x: f32, delta_y: f32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserKeyEvent {
    Text { text: String },
    KeyDown { key: String, code: String, modifiers: u8 },
    KeyUp { key: String, code: String, modifiers: u8 },
}
```

### 1.2 Per-Application Audio Capture (`crates/openmix-core/src/input.rs`)

Add `AppAudioTarget` (re-exported from `openmix-core`):
```rust
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppAudioTarget {
    /// Executable or application name used for display and PID auto-rediscovery
    /// (e.g., `"Spotify.exe"`, `"Discord.exe"`, `"firefox"`).
    pub process_name: String,
    /// Optional last-known OS PID (ephemeral hint; falls back to `process_name` if stale).
    pub pid: Option<u32>,
    /// Optional window title hint for disambiguating multi-process apps.
    pub window_title: Option<String>,
    /// `false` (default) = capture ONLY this process tree; `true` = capture everything EXCEPT this process tree.
    pub exclude_target: bool,
}
```
Extend `InputSourceConfig::AudioDevice` with a backward-compatible defaulted field:
```rust
    AudioDevice {
        device_id: String,
        channels: u8,
        sample_rate_hz: Option<u32>,
        loopback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_audio: Option<AppAudioTarget>,
    },
```
Validation:
- When `app_audio` is `Some(target)`: `target.process_name.trim()` must be non-empty (unless `target.pid.is_some()`), length `<= 260`, no control characters; `channels` must be `1..=2`.

### 1.3 PTZ Camera Control (`crates/openmix-core/src/ptz.rs`)

Constants:
- `pub const MAX_PTZ_PRESETS: u8 = 16;`
- `pub const DEFAULT_VISCA_UDP_PORT: u16 = 52381;`
- `pub const DEFAULT_VISCA_TCP_PORT: u16 = 5678;`
- `pub const DEFAULT_ONVIF_PORT: u16 = 80;`

Types:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtzProtocol {
    #[default]
    ViscaOverIpUdp,
    ViscaOverIpTcp,
    ViscaRawUdp,
    Onvif,
    Virtual,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PtzPresetSlot {
    /// 1-based slot index (`1..=16`).
    pub slot: u8,
    pub name: String,
    /// Optional camera-side ONVIF preset token (or VISCA memory index `slot - 1`).
    pub remote_token: Option<String>,
    /// Optional virtual/cached normalized coordinates (`-1.0..=1.0` pan/tilt, `0.0..=1.0` zoom).
    pub pan: f32,
    pub tilt: f32,
    pub zoom: f32,
    /// Recall speed (`0.05..=1.0`, default `0.5`).
    pub recall_speed: f32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PtzConfig {
    pub enabled: bool,
    pub protocol: PtzProtocol,
    /// Hostname or IP address (e.g., `"192.168.1.100"`). Required for network protocols.
    pub host: String,
    /// Target UDP/TCP/HTTP port (`1..=65535`).
    pub port: u16,
    /// VISCA camera address (`1..=7`, default `1`).
    pub camera_address: u8,
    /// ONVIF HTTP username (optional).
    pub username: String,
    /// ONVIF HTTP password (redacted in Debug & API GET responses!).
    pub password: String,
    /// Optional ONVIF media profile token (auto-selected if empty).
    pub profile_token: String,
    /// Default manual movement speed (`0.05..=1.0`, default `0.5`).
    pub default_speed: f32,
    /// Flip horizontal pan direction.
    pub invert_pan: bool,
    /// Flip vertical tilt direction.
    pub invert_tilt: bool,
    /// Up to 16 named presets (unique `slot` in `1..=16`, sorted by `slot`).
    pub presets: Vec<PtzPresetSlot>,
}
```
Custom `Debug` for `PtzConfig` MUST replace non-empty `password` with `"***"`.
Add `PtzConfig::redacted(&self) -> Self` helper for safe API/UI serialization without leaking passwords.

Ephemeral runtime status (excluded from presets):
```rust
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PtzRuntimeStatus {
    pub connected: bool,
    pub moving: bool,
    pub active_preset: Option<u8>,
    pub pan: f32,
    pub tilt: f32,
    pub zoom: f32,
    pub last_error: Option<String>,
}
```

Extend `InputRecord` (`crates/openmix-core/src/input.rs`) and `InputPreset` (`crates/openmix-core/src/preset.rs`):
- On `InputRecord`:
  - `#[serde(default, skip_serializing_if = "Option::is_none")] pub ptz: Option<PtzConfig>`
  - `#[serde(default)] pub ptz_status: PtzRuntimeStatus` (ephemeral; reset on preset load)
- On `InputPreset`:
  - `#[serde(default, skip_serializing_if = "Option::is_none")] pub ptz: Option<PtzConfig>`

### 1.4 External Output / Virtual Camera State (`crates/openmix-core/src/outputs.rs`, `preset.rs`)

Extend `ExternalOutputState`:
```rust
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalOutputState {
    /// Ephemeral.
    pub active: bool,
    /// Ephemeral.
    pub elapsed_ms: u64,
    /// Persisted output source route (`Program`, `Preview`, `Multiview`, `Mix`, or `Input`).
    pub source: OutputRoutingSource,
    /// Persisted friendly virtual camera name (default `"OpenMix Virtual Camera"`).
    pub virtual_camera_name: String,
    /// Ephemeral active backend label (e.g., `"windows-shm-dshow"`, `"linux-v4l2loopback"`, `"null-memory"`).
    pub active_backend: String,
    /// Ephemeral frames delivered during current active session.
    pub frames_sent: u64,
    /// Ephemeral last error string, if any.
    pub last_error: Option<String>,
}
```
Extend `OutputsConfigPreset` with `#[serde(default)] pub external_source: OutputRoutingSource` and `#[serde(default)] pub virtual_camera_name: String`. On `RemoveInput`, if `outputs.external.source == OutputRoutingSource::Input(id)`, reset `outputs.external.source` to `OutputRoutingSource::Program`.

### 1.5 New `CoreCommand` & `StudioEventKind` Variants (`crates/openmix-core/src/command.rs`, `event.rs`)

Add commands:
- **External / Virtual Camera:**
  - `SetExternalOutputSource { source: OutputRoutingSource }`
  - `SetVirtualCameraName { name: String }`
  - `ReportExternalOutputStatus { backend: String, frames_sent: u64, last_error: Option<String> }`
- **Web Browser Input:**
  - `UpdateWebBrowserConfig { id: InputId, config: WebBrowserConfig }`
- **PTZ Control:**
  - `SetInputPtzConfig { id: InputId, config: Option<PtzConfig> }`
  - `PtzSavePreset { id: InputId, slot: u8, name: Option<String>, remote_token: Option<String>, pan: Option<f32>, tilt: Option<f32>, zoom: Option<f32>, recall_speed: Option<f32> }`
  - `PtzRemovePreset { id: InputId, slot: u8 }`
  - `ReportPtzStatus { id: InputId, status: PtzRuntimeStatus }`

Add corresponding `StudioEventKind` variants:
- `ExternalOutputConfigured { source: OutputRoutingSource, virtual_camera_name: String }`
- `WebBrowserConfigUpdated { id: InputId }`
- `PtzConfigUpdated { id: InputId, enabled: bool }`
- `PtzPresetUpdated { id: InputId, slot: u8 }`
- `PtzPresetRemoved { id: InputId, slot: u8 }`

*(Real-time PTZ motion commands `Move`/`Stop`/`Zoom`/`Focus`/`Home`/`RecallPreset` and Browser runtime commands `Reload`/`Navigate`/`Interact` are dispatched via `VideoCommand` so high-frequency joystick/mouse events never bloat `StudioSnapshot` clones!)*

---

## 2. PTZ Camera Engine (`openmix-video::ptz`)

Module: `crates/openmix-video/src/ptz/` (`mod.rs`, `visca.rs`, `onvif.rs`, `virtual_ptz.rs`, `tests.rs`) — **100% `#![forbid(unsafe_code)]`**.

### 2.1 VISCA Protocol Engine (`visca.rs`)
- **Packet Encoding (100% pure deterministic functions with unit tests):**
  - Camera address byte: `0x80 | (camera_address & 0x07)` (valid `1..=7`, default `0x81`).
  - Pan/Tilt Drive: `[addr, 0x01, 0x06, 0x01, pan_speed(0x01..=0x18), tilt_speed(0x01..=0x14), pan_dir(0x01=L|0x02=R|0x03=Stop), tilt_dir(0x01=U|0x02=D|0x03=Stop), 0xFF]`.
  - Zoom: Tele variable `[addr, 0x01, 0x04, 0x07, 0x20 | speed(0..=7), 0xFF]`; Wide variable `[addr, 0x01, 0x04, 0x07, 0x30 | speed(0..=7), 0xFF]`; Stop `[addr, 0x01, 0x04, 0x07, 0x00, 0xFF]`.
  - Focus: Auto `[addr, 0x01, 0x04, 0x38, 0x02, 0xFF]`, Manual `[addr, 0x01, 0x04, 0x38, 0x03, 0xFF]`, Far `[addr, 0x01, 0x04, 0x08, 0x02, 0xFF]`, Near `[addr, 0x01, 0x04, 0x08, 0x03, 0xFF]`, Stop `[addr, 0x01, 0x04, 0x08, 0x00, 0xFF]`.
  - Home: `[addr, 0x01, 0x06, 0x04, 0xFF]`.
  - Preset Set: `[addr, 0x01, 0x04, 0x3F, 0x01, slot_zero_based(0..=15), 0xFF]`.
  - Preset Recall: `[addr, 0x01, 0x04, 0x3F, 0x02, slot_zero_based(0..=15), 0xFF]`.
- **Sony VISCA-over-IP Framing (8-byte header):**
  - Payload type `0x01 0x00` (VISCA command) or `0x02 0x00` (control/sequence reset), 2-byte big-endian payload length, 4-byte big-endian monotonically incrementing `sequence_number`, followed by VISCA payload.
  - Supports `ViscaOverIpUdp` (standard Sony), `ViscaOverIpTcp`, and `ViscaRawUdp` (payload bytes without 8-byte header).

### 2.2 ONVIF SOAP 1.2 + WS-Discovery (`onvif.rs`)
- Pure Rust SOAP 1.2 envelope builder + `roxmltree` response parser + `reqwest` async HTTP transport:
  - WS-UsernameToken Digest authentication (`SHA1(nonce_bytes || created_iso8601 || password)` Base64-encoded — implement compact pure-Rust SHA-1 or use `sha1` / existing dependency in workspace).
  - Operations: `GetCapabilities` (resolve PTZ & Media XAddr), `GetProfiles` (resolve default profile token), `GetPresets`, `ContinuousMove(pan, tilt, zoom)`, `Stop(pan_tilt, zoom)`, `GotoPreset(token, speed)`, `SetPreset(name, token)`, `GotoHomePosition`.
  - **WS-Discovery Scanner:** Sends standard UDP multicast SOAP `Probe` (`dn:NetworkVideoTransmitter`) to `239.255.255.250:3702` with bounded `1500 ms` timeout, parses `ProbeMatches` (`XAddrs`, `Scopes`) into `Vec<DiscoveredPtzCamera>` (`name`, `host`, `port`, `xaddr`, `protocol: PtzProtocol::Onvif`).

### 2.3 Virtual PTZ (`virtual_ptz.rs`) & `VideoEngine` Integration
- `PtzProtocol::Virtual` smoothly integrates pan (`-1.0..=1.0`), tilt (`-1.0..=1.0`), and zoom (`0.0..=1.0`) velocities and interpolates preset recalls over time (`recall_speed`), reporting live coordinates via `CoreCommand::ReportPtzStatus`.
- `VideoCommand` additions:
  - `PtzMove { id: InputId, pan: f32, tilt: f32, zoom: f32 }` (`-1.0..=1.0`, respects `invert_pan`/`invert_tilt`)
  - `PtzStop { id: InputId }`
  - `PtzFocus { id: InputId, mode: PtzFocusCommand }` (`Auto`, `Manual`, `Near(f32)`, `Far(f32)`, `Stop`)
  - `PtzHome { id: InputId }`
  - `PtzRecallPreset { id: InputId, slot: u8 }`
  - `PtzSavePreset { id: InputId, slot: u8, name: Option<String> }`
  - `DiscoverPtzCameras` (asynchronously populates cached discovery list returned by `VideoEngine::discovered_ptz_cameras()`)

---

## 3. Clean-Room Media Plugin ABI v1 & Dynamic Loader (`openmix-video::plugins`)

Files:
- `docs/plugin-sdk/openmix_plugin_v1.h` (stable, Apache-2.0, self-contained C99 header)
- `docs/PLUGIN_DEVELOPMENT.md` (clean guide explaining how third-party authors build NDI/SDI/hardware plugins)
- `crates/openmix-video/src/plugins/mod.rs` (registry, descriptors, tally dispatcher, built-in reference loopback plugin)
- `crates/openmix-video/src/plugins/abi.rs` (`#[repr(C)]` ABI v1 structs matching `openmix_plugin_v1.h`)
- `crates/openmix-video/src/plugins/loader.rs` (narrowly scoped `unsafe` dynamic loader using `libloading` with `#![warn(clippy::undocumented_unsafe_blocks)]`)

### 3.1 C ABI v1 Contract (`OPENMIX_PLUGIN_ABI_VERSION = 1`)
- Required exported symbol: `openmix_plugin_v1_entry() -> *const OpenMixPluginVTable`.
- `OpenMixPluginVTable` contains:
  - `abi_version: u32` (MUST equal `1`; mismatched versions are rejected safely with a clear diagnostic error — never invoked!)
  - `struct_size: u32` (checked `>= size_of::<OpenMixPluginVTable>()`)
  - `get_info() -> OpenMixPluginInfo` (id, display name, version, vendor, license, capabilities bitflags: `CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_HARDWARE_SDI_SOURCE | CAP_HARDWARE_SDI_SINK | CAP_TALLY`, protocol id: `NDI = 1`, `WEBRTC = 2`, `SDI = 3`, `CUSTOM = 100`)
  - `init(host_ctx) -> *mut c_void` / `shutdown(plugin_ctx)`
  - `discover_sources(plugin_ctx, callback, user_data) -> i32`
  - `open_source(plugin_ctx, url_utf8, latency_ms) -> *mut c_void`
  - `poll_source_video(source_ctx, out_frame: *mut OpenMixVideoFrameC) -> i32`
  - `poll_source_audio(source_ctx, out_audio: *mut OpenMixAudioFrameC) -> i32`
  - `set_source_tally(source_ctx, on_program: u8, on_preview: u8) -> i32`
  - `close_source(source_ctx)`
  - `open_sink(plugin_ctx, config: *const OpenMixSinkConfigC) -> *mut c_void`
  - `push_sink_video(sink_ctx, frame: *const OpenMixVideoFrameC) -> i32`
  - `push_sink_audio(sink_ctx, audio: *const OpenMixAudioFrameC) -> i32`
  - `close_sink(sink_ctx)`
- Every dynamic plugin loaded by `PluginRegistry` is wrapped in a safe adapter implementing existing `ExternalMediaPlugin`, automatically integrating with `VideoEngine` (`NetworkStream` inputs and `ExternalOutputBackendKind::NetworkPlugin` / `HardwareSdiPlugin`)!
- **Plugin Search Paths:**
  1. Explicit paths configured via `OPENMIX_PLUGIN_DIRS` (semicolon/colon-separated) or `VideoEngineBuilder`.
  2. `<exe_dir>/plugins`
  3. OS user data dir (`%LOCALAPPDATA%\OpenMix\plugins` on Windows, `~/.local/share/openmix/plugins` on Linux).
- Security: only load files matching `openmix_plugin_*.dll` (Windows) or `libopenmix_plugin_*.so` (Linux); never follow symlinks escaping the plugin directory; catch and report ABI/symbol errors cleanly in `PluginLoadError` without crashing Studio.
- **Built-in Reference Plugin (`LoopbackMediaPlugin`):** Pure-Rust safe `ExternalMediaPlugin` (enabled for testing and optional local loopback verification) proving source discovery, frame/audio ingest, external output sink, and Preview/Program tally forwarding end-to-end.

---

## 4. Virtual Camera Output (`openmix-video::vcam` + `openmix-vcam-win`)

### 4.1 Pixel Format Conversion & Shared-Memory Transport (`crates/openmix-video/src/vcam/`)
Modules:
- `mod.rs`: `NativeVirtualCameraBackend` implementing `ExternalOutputBackend`, status snapshot (`VirtualCameraRuntimeStatus`), latest JPEG snapshot buffer (optional on-demand MJPEG encoder for `/api/v1/outputs/virtual-camera/stream.mjpeg`).
- `convert.rs`: Fast reusable-buffer converters (`Rgba8`/`Bgra8`/`Nv12` -> `Yuy2`, `Nv12`, `Bgra8`, `Rgb24`) — zero per-frame heap allocation after warmup!
- `shm.rs`: Cross-platform lock-free double-buffered shared-memory wire layout (`OPENMIX_VCAM_MAGIC = *b"OMXVCAM1"`, version `1`, `AtomicU64` sequence counter, `width`, `height`, `fps_num`, `fps_den`, `pixel_format`, `active_pid`, `heartbeat_ms`, 2 frame slots up to 1080p/4K BGRA/NV12/YUY2).
  - Windows (`shm_win.rs`, narrowly scoped `unsafe`): `CreateFileMappingW(INVALID_HANDLE_VALUE, ..., "Local\\OpenMixVirtualCam_Video_v1")` + `MapViewOfFile` + `CreateEventW("Local\\OpenMixVirtualCam_Event_v1")`.
  - Linux (`v4l2.rs`, narrowly scoped `unsafe` ioctl): Enumerates `/dev/video*`, queries `VIDIOC_QUERYCAP` for `V4L2_CAP_VIDEO_OUTPUT`, negotiates `VIDIOC_S_FMT` (`V4L2_PIX_FMT_YUYV` / `NV12` / `RGB24`), writes frames to the loopback device fd. Also supports cross-platform memory/temp-file ring reader for deterministic CI tests!

### 4.2 Windows DirectShow Virtual Camera Filter (`crates/openmix-vcam-win`)
- Compiled as a `cdylib` (`openmix_vcam.dll`) on `cfg(windows)` (stub/empty `rlib` on non-Windows so `cargo clippy --workspace --all-targets` and `cargo test --workspace` stay 100% green on `ubuntu-latest`!).
- Clean-room Apache-2.0 COM DirectShow Video Capture Source Filter (`CLSID_OpenMixVirtualCam`) implementing `IBaseFilter`, `IPin`, `IEnumPins`, `IEnumMediaTypes`, `IAMStreamConfig`, `IKsPropertySet`, `IQualityControl`, `DllGetClassObject`, `DllCanUnloadNow`, `DllRegisterServer`, `DllUnregisterServer`.
- Supports **per-user `HKCU\Software\Classes` registration** (CLSID + DirectShow Video Capture Category `{860BB310-5D01-11D0-BD3B-00A0C911CE86}`) so users can click **"Register Virtual Camera"** inside OpenMix Studio **without Administrator elevation**, AND falls back cleanly to a clean OpenMix standby slate frame when OpenMix Studio is not actively outputting!
- `openmix-video::vcam::windows_registration` exposes `is_vcam_registered()`, `register_vcam_current_user(dll_path)`, and `unregister_vcam_current_user()`.

---

## 5. Per-Application Audio Capture (`openmix-audio`)

### 5.1 Cross-Platform Application Discovery & Source API (`crates/openmix-audio/src/app_audio.rs`)
```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioApplicationInfo {
    pub pid: u32,
    pub process_name: String,
    pub window_title: Option<String>,
    pub has_active_audio_session: bool,
    pub backend: String, // "wasapi-process-loopback" | "pipewire" | "mock"
}
```
Public API in `openmix-audio`:
- `enumerate_audio_applications() -> Vec<AudioApplicationInfo>`
- `AppAudioCaptureSource` (manages background worker feeding `AudioInputProducer` with automatic PID rediscovery by `process_name` on process restart or exit, outputting clocked silence while waiting for the target app to appear — zero audio glitches!).

### 5.2 Windows WASAPI Process Loopback (`crates/openmix-audio/src/wasapi_process.rs`, gated on `wasapi-backend`)
- Uses Windows 10 20H1+ / Windows 11 `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, &PROPVARIANT(AUDIOCLIENT_ACTIVATION_PARAMS), completion_handler)`:
  - `ActivationType = AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`
  - `ProcessLoopbackMode = PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE` (or `EXCLUDE_TARGET_PROCESS_TREE` when `exclude_target == true`).
  - Initializes `IAudioClient` with `AUDCLNT_SHAREMODE_SHARED | AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` at studio sample rate (`48000 Hz`, stereo `f32`).
  - Runs at `Pro Audio` MMCSS priority, pushing captured PCM into lock-free `AudioInputProducer`.
  - Application enumerator merges active WASAPI `IAudioSessionManager2` session PIDs with `CreateToolhelp32Snapshot` process names and visible top-level window titles, sorting active audio-producing applications first.

### 5.3 Linux PipeWire Per-Application Capture (`crates/openmix-audio/src/pipewire_app.rs`, `cfg(target_os = "linux")`)
- Pure safe Rust (`#![forbid(unsafe_code)]`):
  - Parses `pw-dump` JSON output to discover `Stream/Output/Audio` nodes (`application.name`, `application.process.id`, `node.name`, `object.serial`).
  - Spawns `pw-record --target <serial> --format f32 --rate <rate> --channels <ch> -` (stdout raw IEEE-754 `f32` LE frames), reading chunks into `AudioInputProducer`.
  - Cleanly kills and waits on `pw-record` on `Drop`/stop; outputs clocked silence and retries discovery if the target app closes/restarts or if PipeWire is absent in headless CI.

---

## 6. Web Browser Input (`openmix-video::browser`)

Module: `crates/openmix-video/src/browser/` (`mod.rs`, `cdp.rs`, `discovery.rs`, `tests.rs`) — **100% `#![forbid(unsafe_code)]`**.

### 6.1 Browser Discovery & Process Isolation (`discovery.rs`)
- Search order for Chromium-based browser executable:
  1. `OPENMIX_BROWSER_PATH` environment variable (if set and executable exists).
  2. **Windows:** Microsoft Edge (`%ProgramFiles(x86)%\Microsoft\Edge\Application\msedge.exe`, `%ProgramFiles%\Microsoft\Edge\Application\msedge.exe`), Google Chrome (`chrome.exe`), Chromium (`chromium.exe`), Brave (`brave.exe`).
  3. **Linux:** `chromium`, `chromium-browser`, `google-chrome`, `google-chrome-stable`, `microsoft-edge`, `brave-browser` on `PATH`.
- Launch flags:
  - `--headless=new`
  - `--remote-debugging-port=0` (ephemeral OS-assigned localhost port parsed from stderr `DevTools listening on ws://127.0.0.1:<port>/...`)
  - `--user-data-dir=<unique_temp_dir>` (deleted automatically on stop/Drop)
  - `--no-first-run --no-default-browser-check --disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows --autoplay-policy=no-user-gesture-required --hide-scrollbars`
  - `--mute-audio` when `config.mute_audio == true`
  - `kill_on_drop(true)` + graceful CDP `Browser.close` followed by process kill + wait on shutdown so ZERO orphan `msedge.exe`/`chromium` processes remain!

### 6.2 CDP Session & Alpha-Transparent Rendering (`cdp.rs`)
- Uses `tokio-tungstenite` (already in `openmix-video`) to connect to `ws://127.0.0.1:<port>/...`:
  1. `Target.createTarget` (`about:blank`) + `Target.attachToTarget` (`flatten: true`).
  2. `Emulation.setDeviceMetricsOverride { width, height, deviceScaleFactor: 1, mobile: false }`.
  3. When `transparent_background == true`: `Emulation.setDefaultBackgroundColorOverride { color: { r: 0, g: 0, b: 0, a: 0 } }`.
  4. `Page.enable`, `Runtime.enable`.
  5. If `!custom_css.is_empty()`: `Page.addScriptToEvaluateOnNewDocument` injecting a `<style id="openmix-custom-css">` element safely via JSON-encoded string literal.
  6. `Page.navigate { url }`.
  7. Frame acquisition loop paced at `config.fps`:
     - Uses `Page.startScreencast { format: "png" (when transparent) | "jpeg" (when opaque, quality: 90), maxWidth: width, maxHeight: height, everyNthFrame: 1 }` with immediate `Page.screencastFrameAck`, supplemented by an initial `Page.captureScreenshot` after `Page.loadEventFired` so static pages immediately produce a crisp frame!
     - Decodes PNG/JPEG via `image` into pooled `PixelFormat::Rgba8` (`AlphaMode::Straight`, `Colorimetry::SRGB_FULL`) `VideoFrame` and publishes to `CompositorFrameSink`.
- **Interactive Input Forwarding (`VideoCommand::Browser*`):**
  - `BrowserReload { id }` -> `Page.reload { ignoreCache: false }`
  - `BrowserNavigate { id, url }` -> validate URL + `Page.navigate { url }`
  - `BrowserSetCustomCss { id, css }` -> validate CSS size + inject/replace `<style id="openmix-custom-css">`
  - `BrowserMouse { id, event: BrowserMouseEvent }` -> `Input.dispatchMouseEvent`
  - `BrowserKey { id, event: BrowserKeyEvent }` -> `Input.dispatchKeyEvent`
- **Lifecycle Optimization:**
  - `refresh_on_program`: detects transition of `id` into active Program/Overlay in `StudioSnapshot` and triggers `Page.reload`.
  - `shutdown_when_not_visible`: pauses screencast / tears down browser process after 3s off-air when enabled, and automatically restarts when entering Preview, Program, or Overlay!
- **Injectable `BrowserBackend` Trait:** Allows headless unit/CI tests without a browser installed to verify full `VideoEngine` + `Compositor` RGBA transparent compositing, reload, navigate, CSS, mouse/key forwarding, and visibility lifecycle, while Windows local tests additionally verify real `msedge.exe` transparent PNG alpha capture (`alpha == 0` on transparent pixels, `alpha == 255` on painted elements)!

---

## 7. Control API, Shortcuts, Web Controller & Desktop UI (`openmix-api`, `openmix-ui`, `openmix-app`)

### 7.1 Native JSON v1 HTTP Endpoints (`openmix-api`)
All mutating/authenticated routes sit behind existing `authorize` middleware and strict host/CORS validation:
- **PTZ:**
  - `GET /api/v1/ptz/{input}` — returns redacted `PtzConfig` + `PtzRuntimeStatus`
  - `POST /api/v1/ptz/{input}/config` — updates `PtzConfig` (preserves existing password if omitted/empty unless explicitly cleared)
  - `POST /api/v1/ptz/{input}/move` — `{ pan, tilt, zoom }` (`-1.0..=1.0`)
  - `POST /api/v1/ptz/{input}/stop`
  - `POST /api/v1/ptz/{input}/focus` — `{ mode: "auto"|"manual"|"near"|"far"|"stop", speed? }`
  - `POST /api/v1/ptz/{input}/home`
  - `POST /api/v1/ptz/{input}/presets/{slot}/save` — `{ name? }`
  - `POST /api/v1/ptz/{input}/presets/{slot}/recall`
  - `DELETE /api/v1/ptz/{input}/presets/{slot}`
  - `POST /api/v1/ptz/discover` — triggers/returns ONVIF WS-Discovery results
- **Virtual Camera / External Output:**
  - `GET /api/v1/outputs/virtual-camera` — status (`active`, `route`, `name`, `backend`, `frames_sent`, `vcam_registered`, `last_error`)
  - `POST /api/v1/outputs/virtual-camera` — `{ active?, source?, name?, pixel_format? }`
  - `GET /api/v1/outputs/virtual-camera/stream.mjpeg` — authenticated live `multipart/x-mixed-replace` MJPEG preview stream when Virtual Camera is active (returns `409 Conflict` if inactive)
- **Web Browser Input:**
  - `POST /api/v1/browser/{input}/reload`
  - `POST /api/v1/browser/{input}/navigate` — `{ url }`
  - `POST /api/v1/browser/{input}/css` — `{ css }`
  - `POST /api/v1/browser/{input}/interact` — mouse or keyboard event
- **Plugins & App Audio:**
  - `GET /api/v1/plugins` — loaded plugins + discovered network/SDI sources
  - `POST /api/v1/plugins/rescan` — rescan configured plugin directories
  - `GET /api/v1/audio/applications` — enumerated running audio applications

### 7.2 Shortcut Functions (`openmix-api/src/functions/`)
Add catalog entries (`Category::Ptz`, `Category::Browser`, `Category::Output`):
- `PTZMoveUp`, `PTZMoveDown`, `PTZMoveLeft`, `PTZMoveRight`, `PTZMoveUpLeft`, `PTZMoveUpRight`, `PTZMoveDownLeft`, `PTZMoveDownRight`, `PTZStop`, `PTZZoomIn`, `PTZZoomOut`, `PTZZoomStop`, `PTZFocusAuto`, `PTZFocusNear`, `PTZFocusFar`, `PTZHome`, `PTZRecallPreset`, `PTZSavePreset`
- `BrowserReload`, `BrowserNavigate`
- `StartVirtualCamera`, `StopVirtualCamera`, `ToggleVirtualCamera`

### 7.3 Mobile Web Controller (`/controller`)
- Preserve strict SHA-256 CSP (zero inline scripts/styles, zero external CDNs).
- Add bilingual (`EN` / `PT-BR`) **PTZ** tab:
  - Camera dropdown (lists all inputs with PTZ enabled),
  - Touch-friendly D-pad (`Up`/`Down`/`Left`/`Right`/`Stop`, press-and-hold pointerdown/pointerup!),
  - `Zoom -` / `Zoom +` / `Home` / `Auto Focus` controls + Speed slider (`0.10`–`1.00`),
  - 16 Preset buttons (tap to Recall, toggle `Save Mode` to store current position).
- Add **Virtual Cam** status pill in top status bar (toggleable).

### 7.4 Desktop Studio UI (`openmix-ui`)
All labels 100% ASCII; zero missing-glyph boxes:
- **`+ Add Input` Dialog:**
  - **Web Browser** category: URL input, Resolution presets (`1920x1080`, `1280x720`, `800x600`, Custom), FPS (`1..=60`), Transparent Alpha checkbox, Mute Audio checkbox, Refresh on Program, Shutdown when Hidden, Custom CSS editor, detected local browser path/status badge.
  - **Audio Input** category: toggle between **Hardware / System Loopback** and **Application Audio (Process Loopback)** with live `Refresh Apps` button, selectable application list (`Process Name [PID] — Window Title [ACTIVE]`), and `Exclude target process tree` checkbox.
  - **Network / Plugin** category: `Discover Sources` button displaying discovered sources from loaded ABI v1 plugins alongside SRT/RTMP/RTSP/HLS.
- **PTZ Controller Modal (`dialogs/ptz.rs`):**
  - Accessible from Top Bar (`PTZ` button) and any Input Rack card (`PTZ` quick button when enabled or via gear menu).
  - Camera selector, interactive D-pad (hold-to-move, auto-stop on pointer release), Zoom In/Out & Focus Near/Far/Auto rockers, Speed slider, Home button, 16 Preset buttons (Recall / Save / Rename / Clear), collapsible Setup drawer (Protocol: VISCA UDP / VISCA TCP / VISCA Raw / ONVIF / Virtual, Host, Port, Camera Addr, Username, masked Password, Invert Pan/Tilt, ONVIF `Discover LAN` button).
- **Web Browser Controls Drawer / Modal (`dialogs/browser.rs`):**
  - Accessible from any `WebBrowser` input card (`Browser` button): live GPU preview with direct click/scroll/text interaction forwarding, URL bar + `Go` + `Reload`, Transparent Alpha toggle, FPS, Custom CSS editor, `Apply`.
- **Output Settings -> External / Fullscreen (`dialogs/output.rs`):**
  - Upgraded **Virtual Camera** section: `Start / Stop Virtual Camera` button, Source Route selector (`Program`, `Preview`, `Multiview`, `Mix 2..4`, `Input #N`), Friendly Name, Pixel Format (`NV12`, `YUY2`, `BGRA8`), live status badge (`ACTIVE · 1240 frames · windows-shm-dshow`), Windows per-user `Register / Unregister DirectShow Driver` button (showing exact status without requiring Admin), and MJPEG stream URL hint.
- **Settings -> Plugins Tab (`dialogs/settings.rs`):**
  - Lists configured plugin search directories, `Rescan Plugins` button, table of loaded ABI v1 plugins (ID, Name, Version, Protocol/Capabilities, Status) and discovered sources.

---

## 8. Acceptance Criteria

1. **AC-V060-CORE:** All `v0.1`–`v0.5` JSON and TOML presets deserialize cleanly (`PRESET_SCHEMA_VERSION = 1`). All new `WebBrowser`, `AppAudioTarget`, `PtzConfig`, and `ExternalOutputState` fields round-trip cleanly in both JSON and TOML. ONVIF passwords are redacted in `Debug` and API GET outputs.
2. **AC-V060-PTZ:** VISCA-over-IP (UDP & TCP) and raw VISCA binary frames match Sony protocol bytes verified against a local UDP/TCP mock camera; ONVIF SOAP 1.2 `ContinuousMove`/`Stop`/`GotoPreset`/`SetPreset`/`GetProfiles` with WS-UsernameToken SHA-1 digest verified against a local HTTP mock ONVIF camera; Virtual PTZ smoothly interpolates pan/tilt/zoom presets.
3. **AC-V060-PLUGIN:** C ABI v1 header (`openmix_plugin_v1.h`) matches `#[repr(C)]` Rust layout; invalid ABI versions are rejected without UB; dynamic/reference plugin registers into `VideoEngine`, discovers sources, ingests video+audio frames, accepts external sink frames, and receives Preview/Program tally updates.
4. **AC-V060-VCAM:** Compositor Program/Preview/Mix frames route cleanly to `VirtualCamera` sink, convert to `NV12`/`YUY2`/`BGRA8` without per-frame heap allocations, publish over shared memory (`VirtualCameraReader` verifies pixel integrity & monotonically increasing sequence counter), and stream over `/api/v1/outputs/virtual-camera/stream.mjpeg`. On Windows, `openmix_vcam.dll` builds cleanly and registers/unregisters in `HKCU` without Admin elevation.
5. **AC-V060-APPAUDIO:** Windows `wasapi-backend` compiles cleanly with `ActivateAudioInterfaceAsync` Process Loopback + app enumerator; Linux `pipewire_app` parses `pw-dump` JSON and handles `pw-record` lifecycle cleanly; fallback clocked silence keeps RT audio graph allocation-free and glitch-free when target app exits/restarts.
6. **AC-V060-BROWSER:** URL policy blocks `file://`/`javascript:`/`chrome://`; CDP client drives local Chromium/Edge with transparent alpha background (`a == 0` verified on transparent HTML canvas + `a == 255` on solid overlay box on Windows `msedge.exe`), injects custom CSS, reloads, forwards mouse/key events, and leaves ZERO orphan browser processes or temp dirs on teardown.
7. **AC-V060-API-UI-CI:** All new REST endpoints, shortcuts, Web Controller `PTZ` tab (under strict SHA-256 CSP), and Desktop UI dialogs pass unit + headless E2E tests (`e2e_v060.rs`), `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gated clippy (`wasapi-backend`, `cpal-backend`, `desktop`), and `cargo test --workspace` on both `windows-latest` and `ubuntu-latest`.
