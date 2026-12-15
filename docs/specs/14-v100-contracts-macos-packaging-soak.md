# Spec 14 — Production Broadcast Milestone: Frozen Contracts, macOS Apple Silicon, Native Installers & 4h+ Soak Certification (`v1.0.0`)

- **Document ID:** `SPEC-14`
- **Crates & Paths:** `openmix-core`, `openmix-api`, `openmix-audio`, `openmix-video`, `openmix-app`, `docs/contracts/`, `packaging/`, `.github/workflows/`, `tools/`
- **Status:** Active (`v1.0.0` Milestone — Issues `#15`, `#16`, `#17`, `#18`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]` default; narrowly isolated `#![warn(clippy::undocumented_unsafe_blocks)]` only on OS FFI boundaries; `clippy::pedantic` clean; `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

`v1.0.0` graduates OpenMix to a **Production Broadcast Studio** with four engineering deliverables:

1. **Frozen Preset Schema v1, Migration Pipeline & API v1 Contracts (`#15`):**
   - Formalize and freeze `schema_version = 1` for both JSON and TOML studio presets with a deterministic versioned migration pipeline (`openmix-core::preset::migrate`) and golden backward-compatibility fixtures covering every shipped release era (`v0.1.0` through `v0.6.1`).
   - Freeze HTTP JSON v1 (`/api/v1/*`), Legacy XML (`/api`), TCP Tally/Activators (`:8099`), and WebSocket (`/api/v1/ws`) contracts, adding `GET /api/v1/version`, `X-OpenMix-Api-Version: 1` response header on all `/api/v1/*` routes, machine-readable JSON Schema (`docs/contracts/preset-v1.schema.json`), API v1 stability document (`docs/contracts/api-v1.md`), and regression contract tests.
2. **macOS Apple Silicon Support (`#16`):**
   - Enable native `aarch64-apple-darwin` builds and automated CI verification on `macos-14`:
     - GPU compositor & Desktop UI: native **Metal** (`wgpu::Backends::METAL`, already selected in `openmix-compositor` and `openmix-ui`).
     - Audio engine: native **CoreAudio** output via `openmix-audio` (`cpal-backend`) wired into `openmix-app` on `cfg(target_os = "macos")` with automatic fallback to `NullAudioDriver` on headless macOS machines/runners.
     - Hardware video codec acceleration: **VideoToolbox** (`HwDecoderKind::VideoToolbox`, `EncoderPreference::VideoToolbox` → `h264_videotoolbox`, `hevc_videotoolbox`, `prores_videotoolbox`) integrated into `openmix-video` probing, recording, and streaming.
     - Capture & Ecosystem: **AVFoundation** camera and screen capture discovery/adapters (`capture_macos.rs`), macOS `.app` Chromium/Chrome/Edge/Brave browser discovery, `.dylib` plugin loading + `~/Library/Application Support/OpenMix/plugins` search path.
3. **Native Installers & Multi-OS Packaging (`#17`):**
   - **Windows (`x86_64-pc-windows-msvc`):** Portable `.zip` (retained) + native WiX v4/v5 **`.msi`** installer (`openmix-vX.Y.Z-x86_64.msi`) installing `openmix.exe`, `openmix-call-server.exe`, `openmix_vcam.dll` (with per-user/per-machine DirectShow registration option and clean uninstall), Start Menu shortcut, and docs + reproducible **`winget`** manifest templates & generator (`packaging/winget/`).
   - **Linux (`x86_64-unknown-linux-gnu`):** Portable `.tar.gz` (retained) + Debian/Ubuntu **`.deb`** package (`openmix_X.Y.Z_amd64.deb`) + portable **`AppImage`** (`openmix-vX.Y.Z-x86_64.AppImage`) + **`Flatpak`** manifest (`packaging/flatpak/io.github.gustitolito.OpenMix.yml`) + Freedesktop `.desktop`, AppStream metainfo (`io.github.gustitolito.OpenMix.metainfo.xml`), and original Apache-2.0 SVG icon (`packaging/icons/openmix.svg`).
   - **macOS Apple Silicon (`aarch64-apple-darwin`):** Portable `.tar.gz` + native **`OpenMix.app`** application bundle packaged into a **`.dmg`** disk image (`openmix-vX.Y.Z-aarch64-apple-darwin.dmg`) with `Info.plist` containing camera, microphone, and screen-recording usage descriptions.
   - All native artifacts built and checksummed automatically in `.github/workflows/release.yml` into `SHA256SUMS.txt`.
4. **4+ Hour Continuous Broadcast Soak Certification (`#18`):**
   - Repeatable automated soak certification harness (`tools/soak_certify.ps1`) + live runtime diagnostics telemetry (`GET /api/v1/diagnostics`) driving a full multi-load RTX 3080 broadcast session continuously for **>= 4 hours (14,400 seconds)** with switching/transitions/overlays, NVENC MKV recording, multi-input ISO recording, SRT streaming, Instant Replay rolling `.omxr` buffer, live animated title data updates, Virtual Camera output, and active OpenMix Call WebRTC loopback/signaling.
   - Objective pass/fail gates published in `docs/SOAK_CERTIFICATION_v1.0.0.md` with `ffprobe` and `ffmpeg -v error -xerror` verification of the 4h+ output media.

### Universal Invariants
- **Zero Breaking Changes:** Every `v0.1.0`–`v0.6.1` preset and API client MUST continue to work seamlessly on `v1.0.0`.
- **Zero-Allocation RT Audio Path:** macOS CoreAudio (`cpal-backend`) callback remains strictly lock-free and allocation-free.
- **Zero Proprietary Dependencies:** All installers, icons, manifests, and macOS integrations are 100% original Apache-2.0 assets and public OS/tool APIs.
- **No `unsafe` Creep:** Every new module in `openmix-core`, `openmix-api`, `openmix-app`, and `openmix-video` (`capture_macos.rs`, `hardware.rs`) MUST retain `#![forbid(unsafe_code)]`.

---

## 1. Frozen Preset Schema v1 & Migration Pipeline (`#15`, `openmix-core`)

### 1.1 Schema Versioning Constants & Policy
In `crates/openmix-core/src/preset.rs`:
- `PRESET_FORMAT_ID: &str = "openmix-preset"` (frozen for all v1.x).
- `PRESET_SCHEMA_VERSION: u32 = 1` (current schema version).
- `MIN_SUPPORTED_PRESET_SCHEMA_VERSION: u32 = 1`.
- **Additive-Only Evolution Policy (`v1.x`):**
  - Within `schema_version = 1`, all future fields added in `v1.x` MUST carry `#[serde(default)]` (and omit-if-default / TOML-safe representations — never sparse `Vec<Option<T>>`).
  - Existing field names, types, and enum wire tags MUST NOT change or be removed during `v1.x`.
  - Any future breaking structural change MUST increment `PRESET_SCHEMA_VERSION` to `2` and register a deterministic `1 -> 2` step in the migration registry.

### 1.2 Migration Pipeline (`crates/openmix-core/src/preset/migrate.rs` or `preset.rs`)
Add a pure, `#![forbid(unsafe_code)]`, deterministic JSON/TOML value migration entry point:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetMigrationReport {
    pub source_schema_version: u32,
    pub target_schema_version: u32,
    pub steps_applied: Vec<String>,
    pub normalized_legacy_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadedPreset {
    pub preset: StudioPreset,
    pub report: PresetMigrationReport,
}
```
Functions exported by `openmix-core`:
- `StudioPreset::load_json_migrated(input: &str) -> Result<LoadedPreset, CoreError>`
- `StudioPreset::load_toml_migrated(input: &str) -> Result<LoadedPreset, CoreError>`
- Existing `StudioPreset::from_json` / `from_toml` delegate cleanly through the migration pipeline so every preset load path (`CoreCommand::LoadPreset`, CLI `--preset`, API `OpenPreset`) gets identical validation and migration semantics.
- Behavior:
  1. Parse into `serde_json::Value` (or `toml::Value` converted cleanly via typed parse / header pre-check).
  2. Inspect `metadata.format` (must equal `"openmix-preset"`) and `metadata.schema_version`:
     - If `schema_version == 0` → reject with `CoreError::UnsupportedPresetVersion { found: 0, max_supported: PRESET_SCHEMA_VERSION }`.
     - If `schema_version > PRESET_SCHEMA_VERSION` → reject with `CoreError::UnsupportedPresetVersion { found, max_supported: PRESET_SCHEMA_VERSION }` (never silently drop future fields).
     - If `schema_version < PRESET_SCHEMA_VERSION` → run registered sequential migration steps `(v -> v+1)` up to `PRESET_SCHEMA_VERSION`, recording each step ID in `steps_applied`.
  3. Deserialize into `StudioPreset`, canonicalize floats (`-0.0 -> +0.0`, reject NaN/Inf), and run `StudioPreset::validate()`.
  4. Provide a clean internal registry `migrate_value(value: serde_json::Value) -> Result<(serde_json::Value, PresetMigrationReport), CoreError>` with unit tests verifying step chaining, future-version rejection, and zero-version rejection.

### 1.3 Golden Backward-Compatibility Fixtures
Add committed golden fixtures under `crates/openmix-core/tests/fixtures/presets/`:
- `v0_1_minimal.json` & `v0_1_minimal.toml` (only v0.1.0 fields: no `title_config`, no `data_sources`, no `data_bindings`, no `replay`, no `ptz`, no `external_source`, no `virtual_camera_name`, no `fullscreen_monitor_*`)
- `v0_3_fullscreen_call.json` (with `OpenMixCall` input + `fullscreen_monitor_1/2`)
- `v0_4_titles_data.json` (with `title_config` + `data_sources` + `data_bindings`)
- `v0_5_replay.json` & `v0_5_replay.toml` (with `Replay` input + `replay` section)
- `v0_6_ecosystem.json` & `v0_6_ecosystem.toml` (with `WebBrowser`, `PtzConfig`, `AppAudioTarget`, `external_source`, `virtual_camera_name`)

Integration test `crates/openmix-core/tests/preset_contract_v1.rs`:
- Loads every fixture through `load_json_migrated` / `load_toml_migrated`, asserts `source_schema_version == 1`, `target_schema_version == 1`, loads into a live `StudioEngine` via `CoreCommand::LoadPreset`, round-trips back via `StudioPreset::from_snapshot` -> JSON & TOML -> reload, and verifies semantic equivalence + deterministic float canonicalization.

### 1.4 Machine-Readable Schema Artifact
- Commit `docs/contracts/preset-v1.schema.json` (JSON Schema Draft 2020-12) documenting all top-level and nested objects of `StudioPreset` (`metadata`, `production`, `inputs`, `data_sources`, `data_bindings`, `switcher`, `overlays`, `transitions`, `audio`, `dynamic_slots`, `outputs_config`, `replay`).
- Add a test in `preset_contract_v1.rs` that parses `docs/contracts/preset-v1.schema.json` and verifies all required top-level keys of a serialized `StudioPreset` match the schema's declared `properties` and `required` set (preventing schema drift!).

---

## 2. Frozen API v1 Contracts (`#15`, `openmix-api`, `docs/contracts/`)

### 2.1 Version & Contract Negotiation
In `crates/openmix-api`:
- Export constants:
  - `pub const API_CONTRACT_VERSION: &str = "1.0";`
  - `pub const API_MAJOR_VERSION: u32 = 1;`
- Add **`GET /api/v1/version`** (protected by standard auth, or public alongside `/api/v1/health`? Keep `/api/v1/version` authenticated with the same `authorize` layer as `/api/v1/state`, while `/api/v1/health` stays unauthenticated when `allow_unauthenticated_health` is enabled AND includes `api_version` & `preset_schema_version`!):
  - **`GET /api/v1/health`** response (additive, 100% backward compatible):
    ```json
    {
      "status": "ok",
      "version": "1.0.0",
      "api_version": "1.0",
      "preset_schema_version": 1,
      "revision": 42,
      "clock_us": 1234567,
      "ws_clients": 1,
      "tcp_clients": 0
    }
    ```
  - **`GET /api/v1/version`** response:
    ```json
    {
      "app_version": "1.0.0",
      "api_version": "1.0",
      "api_major": 1,
      "preset_format": "openmix-preset",
      "preset_schema_version": 1,
      "plugin_abi_version": 1,
      "protocols": {
        "http_json": "1.0",
        "legacy_xml": "1.0",
        "websocket": "1.0",
        "tcp_tally": "1.0"
      },
      "capabilities": [
        "switcher", "overlays", "audio_mixer", "recording", "iso_recording",
        "streaming", "openmix_call", "fullscreen_outputs", "web_controller",
        "animated_titles", "live_data_sources", "instant_replay",
        "virtual_camera", "web_browser", "ptz", "media_plugins", "app_audio"
      ]
    }
    ```
- Add **`X-OpenMix-Api-Version: 1`** response header middleware on all `/api/v1/*` responses (and expose it in CORS `expose_headers` alongside `ETag`).
- Add **`GET /api/v1/diagnostics`** (authenticated): lightweight JSON telemetry snapshot useful for production monitoring and soak certification:
  ```json
  {
    "app_version": "1.0.0",
    "api_version": "1.0",
    "uptime_ms": 3600000,
    "revision": 1234,
    "clock_us": 3600000000,
    "input_count": 6,
    "active_program_input": "...",
    "ws_clients": 1,
    "tcp_clients": 0,
    "recording_active": true,
    "iso_active": true,
    "streaming_active_channels": 1,
    "virtual_camera_active": true,
    "replay_recording": true,
    "replay_playing": false
  }
  ```

### 2.2 Frozen Wire Contract Documentation (`docs/contracts/api-v1.md`)
Document the complete frozen `v1` surface and SemVer stability guarantees:
- HTTP JSON v1 routes (`/api/v1/health`, `/api/v1/version`, `/api/v1/diagnostics`, `/api/v1/state`, `/api/v1/snapshot`, `/api/v1/command`, `/api/v1/functions`, `/api/v1/shortcuts`, `/api/v1/calls/*`, `/api/v1/titles/*`, `/api/v1/data-sources/*`, `/api/v1/data-bindings`, `/api/v1/replay/*`, `/api/v1/ptz/*`, `/api/v1/browser/*`, `/api/v1/outputs/virtual-camera*`, `/api/v1/plugins*`, `/api/v1/audio/applications`, `/api/v1/ws`, `/api/v1/ws-ticket`)
- Standard JSON error envelope (`{ "error": { "code": "...", "message": "...", "field": ... } }`) and HTTP status mapping
- Legacy XML (`/api`) element contract (`<openmix>`, `<inputs>`, `<overlays>`, `<mix>`, `<audio>`, `<replay>`, `<recording>`, `<streaming>`, `<external>`, `<fullscreen>`, `<fadeToBlack>`)
- WebSocket (`/api/v1/ws`) message frame types (`hello`, `snapshot`, `event`, `meters`, `error`, `pong`)
- TCP Tally/Activators (`:8099`) command/response grammar (`VERSION`, `TALLY`, `XML`, `FUNCTION`, `SUBSCRIBE TALLY`, `SUBSCRIBE ACTS`, `UNSUBSCRIBE`, `QUIT`)
- Deprecation & additive-evolution rules for `v1.x`

### 2.3 API v1 Contract Regression Test Suite
Add `crates/openmix-api/tests/contract_v1.rs`:
- Verifies `GET /api/v1/health`, `GET /api/v1/version`, `GET /api/v1/diagnostics`, `X-OpenMix-Api-Version: 1` header presence, `ETag` + `304 Not Modified` on `/api/v1/state`, JSON error payload shape on invalid commands, Legacy XML root & required tags, WebSocket initial `hello`/`snapshot` handshake, TCP `VERSION`/`TALLY`/`SUBSCRIBE TALLY` framing, and function catalog stability (all core function names present and non-empty).

---

## 3. macOS Apple Silicon Support (`#16`, `openmix-audio`, `openmix-video`, `openmix-app`, CI)

### 3.1 GPU & Desktop UI (`openmix-compositor`, `openmix-ui`)
- Already selects `wgpu::Backends::METAL` on `cfg!(target_os = "macos")`.
- Verify zero compilation warnings or `winit`/`eframe` feature incompatibilities on `aarch64-apple-darwin` (note: `openmix-ui/Cargo.toml` enables `eframe` features `["wgpu", "accesskit", "clipboard", "default_fonts", "wayland", "x11"]` — confirm `eframe` ignores `wayland`/`x11` cleanly on macOS or gate them via `[target.'cfg(target_os = "linux")'.dependencies]` if needed).

### 3.2 CoreAudio Runtime Output (`openmix-audio`, `openmix-app`)
- In `crates/openmix-app/Cargo.toml`:
  ```toml
  [target.'cfg(target_os = "macos")'.dependencies]
  openmix-audio = { path = "../openmix-audio", features = ["cpal-backend"] }
  ```
- In `crates/openmix-app/src/audio.rs`:
  - Add `#[cfg(target_os = "macos")]` `CoreAudioOutput` wrapper (mirroring `WindowsOutput` for WASAPI) using `openmix_audio::CpalBackend::new(self.config)`.
  - On `start()`: attempt `CpalBackend::start(graph)`. If no usable CoreAudio output device exists (e.g., headless GitHub Actions `macos-14` runner or `--audio-null`), cleanly fall back to `NullAudioDriver::new(config, NullClockMode::WallClock)` with an `info!` log — zero panics, deterministic clock!
  - Respect `--audio-null` flag identically across Windows, Linux, and macOS.

### 3.3 VideoToolbox Hardware Acceleration (`openmix-video`)
In `crates/openmix-video/src/hardware.rs`, `recording.rs`, `streaming.rs`:
- Add `HwDecoderKind::VideoToolbox` (`hwaccel_name() -> Some("videotoolbox")`) and `EncoderPreference::VideoToolbox`:
  - H.264 → `h264_videotoolbox`
  - HEVC → `hevc_videotoolbox`
  - ProRes → `prores_videotoolbox` (when `VideoCodec::ProRes`)
  - AV1 → falls back cleanly to software (`libsvtav1` / `libaom-av1`) when VideoToolbox AV1 is unavailable.
- In `EncoderPreference::AutoHw` probe order:
  - On `cfg!(target_os = "macos")`: prioritize `[EncoderPreference::VideoToolbox, EncoderPreference::Software]`.
  - Keep Windows (`Nvenc`, `Qsv`, `Amf`, `Software`) and Linux (`Nvenc`, `Vaapi`, `Qsv`, `Software`) unchanged.
- In `recording.rs` and `streaming.rs`: map `(VideoCodec, EncoderPreference::VideoToolbox)` to clean FFmpeg flags (`-c:v h264_videotoolbox -realtime true -b:v ... -maxrate ... -bufsize ... -pix_fmt nv12` / `yuv420p`, `hevc_videotoolbox -tag:v hvc1`, `prores_videotoolbox`), with unit tests covering encoder argument generation on all platforms!

### 3.4 AVFoundation Capture, Browser Discovery & `.dylib` Plugins (`openmix-video`)
- **AVFoundation Camera & Screen Capture (`crates/openmix-video/src/capture_macos.rs`, `#![forbid(unsafe_code)]`):**
  - Parse `ffmpeg -hide_banner -f avfoundation -list_devices true -i ""` stderr output cleanly (with pure-Rust parser + comprehensive unit tests runnable on Windows/Linux/macOS!) separating `[AVFoundation indev @ ...] AVFoundation video devices:` (cameras vs `"Capture screen N"` entries) and audio devices.
  - Wire `enumerate_capture_devices()` and `enumerate_displays()` on `cfg(target_os = "macos")` to return `CaptureDeviceDescriptor` (`backend: "avfoundation"`) and `DisplayDescriptor` entries, and route `CaptureSource` / `DesktopCaptureSource` FFmpeg args on macOS to `-f avfoundation -framerate <fps> -video_size <w>x<h> -i "<index>:none"` (with clean pixel-format negotiation `nv12` / `uyvy422` / `bgra`).
- **macOS Browser Discovery (`crates/openmix-video/src/browser/discovery.rs`):**
  - On `cfg(target_os = "macos")`, check standard `.app` bundle executables before falling back to `PATH`:
    - `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`
    - `/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge`
    - `/Applications/Brave Browser.app/Contents/MacOS/Brave Browser`
    - `/Applications/Chromium.app/Contents/MacOS/Chromium`
    - plus `~/Applications/...` equivalents.
- **macOS Plugin Loader (`crates/openmix-video/src/plugins/loader.rs` & `mod.rs`):**
  - On `cfg(target_os = "macos")`, accept `("libopenmix_plugin_", ".dylib")` in `matches_name()` and add `~/Library/Application Support/OpenMix/plugins` to `search_paths()`.
- **macOS Per-App Audio & Virtual Camera Graceful Reporting:**
  - `openmix-audio::app_audio`: return clear empty/unsupported-backend status on macOS without panicking (future ScreenCaptureKit / CoreAudio Process Tap extension point).
  - `openmix-video::vcam`: run cleanly in HTTP MJPEG / Shared Memory preview mode on macOS with descriptive backend status (`"macos-mjpeg-bridge"`).

### 3.5 macOS Apple Silicon CI (`.github/workflows/ci.yml`)
- Expand CI matrix to:
  - `windows-latest` (`x86_64-pc-windows-msvc`)
  - `ubuntu-latest` (`x86_64-unknown-linux-gnu`)
  - `macos-14` (`aarch64-apple-darwin`, Apple Silicon!)
- On `macos-14`:
  - Install `ffmpeg` via Homebrew (`brew install ffmpeg`) if not already present.
  - Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo clippy -p openmix-audio --all-targets --features cpal-backend -- -D warnings`, `cargo clippy -p openmix-ui --all-targets --features desktop -- -D warnings`, and `cargo test --workspace`.

---

## 4. Native Installers & Multi-OS Packaging (`#17`, `packaging/`, `release.yml`)

### 4.1 Shared Brand Asset (`packaging/icons/openmix.svg`)
- Original Apache-2.0 geometric vector icon representing OpenMix (broadcast switcher dual-monitor / mixer motif in clean dark navy + emerald/crimson tally accents) — zero third-party/trademarked elements.
- Scriptable PNG/ICO/ICNS generation during CI packaging (using standard tools: `ffmpeg`/`python3`/ImageMagick/`sips`/`iconutil`) without bloating Git with huge binaries.

### 4.2 Windows Installer & `winget` (`packaging/windows/`, `packaging/winget/`)
- **WiX v4/v5 MSI (`packaging/windows/openmix.wxs`):**
  - Installs `openmix.exe`, `openmix-call-server.exe`, `openmix_vcam.dll`, `README.md`, `INSTALAR.md`, `LICENSE`, `CHANGELOG.md`, and `deploy/openmix-call/README.md` under `%ProgramFiles%\OpenMix\` (or per-user `%LocalAppData%\Programs\OpenMix\` — **per-user default or `Scope="perMachine"` with deterministic UpgradeCode GUID**, Start Menu shortcut for **OpenMix Studio**, clean uninstall).
  - Note: keep `openmix_vcam.dll` alongside `openmix.exe` so OpenMix's built-in one-click HKCU registration works cleanly without requiring manual regsvr32 steps, AND add an optional custom action or documented silent switch for per-user virtual camera registration.
  - Built in `release.yml` on `windows-latest` using `wix build` → `openmix-vX.Y.Z-x86_64.msi` + `.sha256`.
- **`winget` Manifests (`packaging/winget/`):**
  - Reproducible multi-file `winget` v1.6 manifests (`Gustitolito.OpenMix.yaml`, `Gustitolito.OpenMix.installer.yaml`, `Gustitolito.OpenMix.locale.en-US.yaml`, `Gustitolito.OpenMix.locale.pt-BR.yaml`) plus a PowerShell generator (`packaging/winget/generate-manifests.ps1`) that stamps exact version, GitHub Release MSI URL, and SHA-256 hash.

### 4.3 Linux Packages (`packaging/linux/`, `packaging/flatpak/`)
- **Desktop & AppStream Metadata:**
  - `packaging/linux/io.github.gustitolito.OpenMix.desktop`
  - `packaging/linux/io.github.gustitolito.OpenMix.metainfo.xml` (AppStream 1.0 compliant)
- **Debian/Ubuntu `.deb` (`packaging/linux/build-deb.sh`):**
  - Builds clean `openmix_<version>_amd64.deb` via `dpkg-deb --build --root-owner-group` installing `/usr/bin/openmix`, `/usr/bin/openmix-call-server`, `/usr/share/applications/...desktop`, `/usr/share/metainfo/...metainfo.xml`, `/usr/share/icons/hicolor/scalable/apps/io.github.gustitolito.OpenMix.svg`, and `/usr/share/doc/openmix/*`, with proper `Depends` (`libc6`, `libasound2t64 | libasound2`, `libvulkan1`, `libxkbcommon0`, `libdbus-1-3`) and `Recommends` (`ffmpeg`, `xdg-desktop-portal`, `gstreamer1.0-pipewire`).
- **AppImage (`packaging/linux/build-appimage.sh`):**
  - Builds portable `openmix-v<version>-x86_64.AppImage` using standard `AppDir` (`AppRun`, `.desktop`, SVG icon, `usr/bin/openmix`, `usr/bin/openmix-call-server`) + `appimagetool` (or cleanly falls back/fetches pinned `appimagetool` in `release.yml`).
- **Flatpak Manifest (`packaging/flatpak/io.github.gustitolito.OpenMix.yml`):**
  - Ready-to-build Freedesktop SDK Flatpak manifest granting Wayland/X11, DRI/Vulkan, PulseAudio/PipeWire, network, and portal access, validated syntactically in CI.

### 4.4 macOS Apple Silicon Bundle & `.dmg` (`packaging/macos/`)
- **`packaging/macos/Info.plist.template`** & **`packaging/macos/build-dmg.sh`:**
  - Assembles `OpenMix.app` (`Contents/MacOS/openmix`, `Contents/MacOS/openmix-call-server`, `Contents/Info.plist` with `NSCameraUsageDescription`, `NSMicrophoneUsageDescription`, `NSScreenCaptureUsageDescription`, `LSMinimumSystemVersion=13.0`, `NSHighResolutionCapable=true`, `Contents/Resources/openmix.icns`).
  - Ad-hoc signs (`codesign --force --deep --sign - OpenMix.app`) so Apple Silicon Gatekeeper/exec requirements are satisfied locally.
  - Builds compressed UDZO disk image (`openmix-v<version>-aarch64-apple-darwin.dmg`) with an `/Applications` symlink using native `hdiutil create`.
- Also retains `openmix-v<version>-aarch64-apple-darwin.tar.gz` for CLI/headless/server users.

### 4.5 Automated Release Pipeline (`.github/workflows/release.yml`)
- Matrix targets:
  1. `windows-latest` (`x86_64-pc-windows-msvc`): produces `.zip` + `.msi` + `.sha256`
  2. `ubuntu-latest` (`x86_64-unknown-linux-gnu`): produces `.tar.gz` + `.deb` + `.AppImage` + `.sha256`
  3. `macos-14` (`aarch64-apple-darwin`): produces `.tar.gz` + `.dmg` + `.sha256`
- `publish` job merges all `.sha256` files into a single sorted `SHA256SUMS.txt` and attaches all artifacts to the GitHub Release.
- Update `INSTALAR.md` with clear PT-BR instructions for Windows `.msi`/ZIP, Linux `.deb`/AppImage/tar.gz, and macOS Apple Silicon `.dmg`/tar.gz.

---

## 5. 4+ Hour Continuous Broadcast Soak Certification (`#18`)

### 5.1 Repeatable Soak Harness (`tools/soak_certify.ps1`)
A self-contained PowerShell 5.1 certification harness targeting the release binary (`openmix.exe --headless`):
- Configurable parameters: `-DurationSeconds` (default `14400` = 4h, with `-QuickSeconds 60` smoke test mode), `-Resolution` (`1920x1080` @ 60fps default, optional `3840x2160` @ 60fps burst phase), `-OutputDir`, `-SrtUrl` (local loopback SRT listener or external MediaMTX).
- Active concurrent broadcast workload during the soak:
  1. **Multi-input studio:** 4 synthetic/pattern/title/browser/media sources + 1 animated Scoreboard/Lower-Third title bound to a live-updating JSON data file (updated every 15s via atomic file write) + 1 Replay input (`4-cam Disk .omxr` rolling 60s buffer, exercising segment rotation & disk reclamation over 4+ hours!).
  2. **Continuous live switching:** automated Cut / Fade / Wipe transitions and Overlay 1–2 toggles every 10–15 seconds via HTTP JSON v1 API + periodic Replay quick-mark & playback cycles.
  3. **Simultaneous outputs:**
     - Main NVENC MKV Program recording (segmented or continuous 4h+ file)
     - Multi-input ISO Recorder (recording 2+ inputs concurrently)
     - Active Virtual Camera output (`windows-shm-dshow`)
     - Live SRT stream output (to local `ffmpeg` SRT listener or external MediaMTX) with mid-soak disconnect/reconnect verification
     - Active local `openmix-call-server` room & WebRTC slot registration/telemetry check (plus optional live loopback guest phase)
- **Periodic Telemetry Sampling (every 30s):**
  - `GET /api/v1/diagnostics` & `GET /api/v1/health`
  - Process RSS / WorkingSet64 / PrivateMemorySize64 / HandleCount / ThreadCount / CPU% for `openmix.exe` and child `ffmpeg.exe` processes
  - Disk usage of `.omxr` replay folder (proving bounded rolling cleanup over 4+ hours!)
  - Writes `soak-metrics.csv` and `soak-report.json` + Markdown summary.

### 5.2 Objective Certification Pass/Fail Criteria
A `v1.0.0` soak run passes ONLY if ALL criteria hold across **>= 14,400 seconds (4.0 hours)**:
1. **Zero Crashes / Zero Restarts:** `openmix.exe` runs continuously with same PID from `t = 0` to `t >= 14,400 s` and exits cleanly (`exit 0`, zero orphaned `ffmpeg.exe` / browser / `.omxr` leftovers).
2. **Memory Stability (Zero Leak):** After 15-minute warm-up (`t = 900 s` to `t = 14,400 s`), `openmix.exe` Private Working Set growth slope is **`<= 10 MiB/hour`** (and peak RSS stays comfortably bounded, `< 2.0 GiB`).
3. **Handle & Thread Stability:** Zero unbounded OS handle or thread leaks over the 4-hour window.
4. **Media Integrity & Sync:** Final Program MKV and ISO recordings pass `ffprobe` inspection and `ffmpeg -v error -xerror -f null -` with **0 decode errors**, target frame rate within `±0.5%` of 60 fps, and A/V track duration delta within **`<= 250 ms`** over 4+ hours.
5. **Bounded Replay Disk Store:** `.omxr` segment count and folder size stay bounded by the configured rolling window (zero runaway disk growth over 4+ hours).
6. **API Responsiveness:** `GET /api/v1/health` and `GET /api/v1/diagnostics` maintain 100% `200 OK` responses throughout the soak.

### 5.3 Certification Report
Commit the signed-off summary (with exact commit SHA, hardware specs, CSV summary stats, `ffprobe` results, and pass/fail checklist) to `docs/SOAK_CERTIFICATION_v1.0.0.md` before cutting tag `v1.0.0`.

---

## 6. Execution Wave Plan

| Wave | Scope | Crates / Paths | Verification Gate |
|---|---|---|---|
| **Wave 1 (`#15`)** | Frozen Preset Schema v1, Migration Pipeline, API v1 Contracts, `/api/v1/version`, `/api/v1/diagnostics`, JSON Schema & Contract Tests | `openmix-core`, `openmix-api`, `docs/contracts/` | Cross-model review (`APPROVED`) + `fmt`/`clippy`/`test` + CI Green |
| **Wave 2 (`#16`)** | macOS Apple Silicon (CoreAudio, VideoToolbox, AVFoundation capture, macOS browser discovery, `.dylib` plugins, `macos-14` CI) | `openmix-audio`, `openmix-video`, `openmix-app`, `openmix-ui`, `.github/workflows/ci.yml` | Cross-model review (`APPROVED`) + Windows/Ubuntu/**macOS-14** CI 100% Green |
| **Wave 3 (`#17`)** | Native Installers (Windows WiX `.msi` + `winget`, Linux `.deb`/`AppImage`/`Flatpak`, macOS `.app`/`.dmg`, `release.yml`, `INSTALAR.md`) | `packaging/`, `.github/workflows/release.yml`, `INSTALAR.md` | Cross-model review (`APPROVED`) + Local packaging dry-run + CI Green |
| **Wave 4 (`#18`)** | Soak Certification Harness (`tools/soak_certify.ps1`) + 4+ Hour Continuous RTX 3080 Hardware Soak + `docs/SOAK_CERTIFICATION_v1.0.0.md` | `tools/`, `docs/SOAK_CERTIFICATION_v1.0.0.md` | 4h+ continuous run meeting all 6 pass criteria + `ffprobe` zero errors |
| **Release `v1.0.0`** | Version bump `1.0.0`, `CHANGELOG.md`, `ROADMAP.md`, `README.md`, tag `v1.0.0`, verify all 3-OS GitHub Release artifacts & `SHA256SUMS.txt` | Root workspace & GitHub Release | 100% Green CI (3 OSes) + Release Workflow (3 OSes) + SHA-256 verification |
