# Spec 10 — Low-Latency Native Screen/Window Capture & Physical Camera Polish (`openmix-video`, `openmix-ui`, `openmix-app`)

- **Document ID:** `SPEC-10`
- **Crates:** `crates/openmix-video` (primary), `crates/openmix-ui`, `crates/openmix-app`
- **Status:** Draft v1.0 (`v0.3.0` Milestone — Issue `#4`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`unsafe_code = "warn"`, `clippy::pedantic` clean, `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

Replaces high-latency FFmpeg subprocess capture (`ddagrab` / `gdigrab` / pipe swizzle) on desktop studio builds with **native in-process 60 fps screen & window capture** on Windows (**DXGI Desktop Duplication** + **Windows.Graphics.Capture**), a clean **PipeWire / XDG Desktop Portal ScreenCast** boundary on Linux (with zero extra C build dependencies on CI), and **physical camera enumeration, format negotiation, and UI reconnect indicators**.

1. **100% Public OS & Multimedia APIs:**
   - Windows: Microsoft `windows` crate (`0.62`, already in workspace `Cargo.lock`) using `Windows.Graphics.Capture` (`IGraphicsCaptureItemInterop`, `Direct3D11CaptureFramePool::CreateFreeThreaded`), `DXGI Desktop Duplication` (`IDXGIOutputDuplication`), `Win32_Media_MediaFoundation` (`MFEnumDeviceSources`, `IMFSourceReader`), and `EnumDisplayMonitors` / `EnumWindows`.
   - Linux: Pure-Rust `XDG Desktop Portal ScreenCast` D-Bus contract + `gst-launch-1.0 pipewiresrc` runtime bridge with `x11grab` fallback, plus `V4L2` `ioctl` format/FPS enumeration (`VIDIOC_ENUM_FMT`, `VIDIOC_ENUM_FRAMESIZES`, `VIDIOC_ENUM_FRAMEINTERVALS`). No `libpipewire-0.3-dev` or `libclang` required at compile time!
2. **Strict Safety Isolation (`SPEC-04` §0.1 Rule 4):**
   - Pure-Rust modules in `openmix-video` retain `#![forbid(unsafe_code)]`.
   - Platform FFI modules (`capture_win.rs`, `capture_linux.rs`) isolate `unsafe` strictly inside small, audited OS boundary functions with `#[allow(unsafe_code)]`, `#![warn(clippy::undocumented_unsafe_blocks)]`, and explicit `// SAFETY:` comments on every `unsafe` block.
3. **Zero-Swizzle `Bgra8` Pipeline & Steady-State Pool Reuse:**
   - Native Windows/Linux capture publishes `PixelFormat::Bgra8` (`Colorimetry::SRGB_FULL`, `AlphaMode::Opaque`) directly into `FrameBufferPool::acquire` (`256`-byte row-aligned `PooledFramePlanes`) — eliminating FFmpeg subprocess overhead and CPU `BGRA->RGBA` conversion!

---

## 1. Screen & Window Source Discovery (`openmix-video`, `openmix-ui`, `openmix-app`)

### 1.1 Descriptors & Events (`openmix-video`)
Add clean-room descriptors in `crates/openmix-video/src/bridge.rs` (re-exported at crate root):
```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCaptureDescriptor {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub backend: &'static str, // "dxgi-duplication", "wgc", "x11", "pipewire", "mock"
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCaptureDescriptor {
    pub title: String,
    pub handle: u64,
    pub app_name: String,
    pub backend: &'static str, // "wgc", "x11", "pipewire", "mock"
}
```
Extend `ScreenCaptureBackend` trait with non-breaking default methods:
```rust
fn enumerate_displays(&self) -> Result<Vec<DisplayCaptureDescriptor>, VideoError> { Ok(Vec::new()) }
fn enumerate_windows(&self) -> Result<Vec<WindowCaptureDescriptor>, VideoError> { Ok(Vec::new()) }
```
Add `VideoEvent::ScreenSourcesEnumerated { displays: Vec<DisplayCaptureDescriptor>, windows: Vec<WindowCaptureDescriptor> }`, emitted during `VideoEngine` background `RefreshDevices` alongside `VideoEvent::DevicesEnumerated`.

---

## 2. Windows Native Capture (`crates/openmix-video/src/capture_win.rs`, `#[cfg(windows)]`)

### 2.1 Cargo Dependencies (`crates/openmix-video/Cargo.toml`)
Under `[target.'cfg(windows)'.dependencies]`:
`windows = { version = "0.62", features = [ "Foundation", "Graphics_Capture", "Graphics_DirectX", "Graphics_DirectX_Direct3D11", "Win32_Foundation", "Win32_Graphics_Gdi", "Win32_Graphics_Direct3D", "Win32_Graphics_Direct3D11", "Win32_Graphics_Dxgi", "Win32_Graphics_Dxgi_Common", "Win32_Media_MediaFoundation", "Win32_System_Com", "Win32_System_WinRT", "Win32_System_WinRT_Direct3D11", "Win32_System_WinRT_Graphics_Capture", "Win32_UI_WindowsAndMessaging" ] }`

### 2.2 Native Screen & Window Capture Ladder
1. **`ScreenCaptureTarget::Window { title_hint, handle_hint }`:**
   - **Primary:** Native **Windows.Graphics.Capture (WGC)** (`IGraphicsCaptureItemInterop::CreateForWindow(hwnd)`).
     - If `handle_hint` is `Some(h)` and `IsWindow(HWND(h))` is true, targets that exact window; otherwise resolves the first matching visible window from `enumerate_windows()` whose title contains `title_hint` (case-insensitive).
     - Runs on a dedicated worker thread (`openmix-vid-wgc-<slot>`) initialized with `RoInitialize(RO_INIT_MULTITHREADED)`.
     - Creates D3D11 device (`D3D11_CREATE_DEVICE_BGRA_SUPPORT`), WinRT `IDirect3DDevice`, `Direct3D11CaptureFramePool::CreateFreeThreaded(..., DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)`, and `GraphicsCaptureSession`.
     - Configures `SetIsCursorCaptureEnabled(capture_cursor)` and best-effort `SetIsBorderRequired(false)` (never failing if OS version restricts borderless capture).
     - On `FrameArrived`, copies `ID3D11Texture2D` into a reusable `D3D11_USAGE_STAGING` texture (reallocated only on dimension change), maps via `Map(D3D11_MAP_READ)`, copies into `FrameBufferPool::acquire(w, h, PixelFormat::Bgra8)`, and pushes into a bounded drop-oldest `FrameQueue` (`cap = 3`).
     - Subscribes to `GraphicsCaptureItem::Closed` -> reports `SourceHealth::Disconnected` so `ResilientCapture` automatically retries/reconnects!
   - **Fallback:** `FfmpegCliBackend` (`gdigrab` `hwnd=...` / `title=...`).
2. **`ScreenCaptureTarget::Display(index)`:**
   - **Primary:** Native **DXGI Desktop Duplication (`IDXGIOutputDuplication`)** when `capture_cursor == false` OR after compositing DXGI hardware/software pointer (`GetFramePointerShape` + `PointerPosition`), OR **WGC (`CreateForMonitor(hmonitor)`)**!
   - Specifically:
     - When `capture_cursor == false`: prefer **DXGI Desktop Duplication** (zero capture border on Windows 10 & 11, sub-ms `AcquireNextFrame(16ms)` -> staging copy -> `FrameBufferPool` `Bgra8`), falling back to **WGC (`CreateForMonitor`)** on `DXGI_ERROR_UNSUPPORTED` (e.g., hybrid multi-GPU laptops).
     - When `capture_cursor == true`: try **WGC (`CreateForMonitor`)** first (`IsCursorCaptureEnabled(true)` handles cursor compositing cleanly in hardware!), falling back to **DXGI Desktop Duplication** (with `GetFramePointerShape` software cursor composite or raw desktop) if WGC cannot initialize!
     - **Final Fallback:** `FfmpegCliBackend` (`ddagrab` / `gdigrab`).
3. **60 fps Pacing:** `FramePacer` / worker latest-frame hold repeats the most recent captured frame cleanly at `production.frame_rate` when screen content is static (so compositor always gets `60.0 fps` without busy-polling D3D11!), while delivering every new `FrameArrived` / `AcquireNextFrame` up to `60 fps` under motion.

### 2.3 Windows Physical Camera Enumeration & Negotiation
- **Enumeration:** Enumerates video capture devices via **Media Foundation** (`MFEnumDeviceSources` with `MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID`), extracting `MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME`, symbolic link (`device_id`), and supported `CaptureFormatDescriptor`s (`width`, `height`, `fps`, `wire_encoding` mapped from `MFVideoFormat_NV12 | YUY2 | UYVY | MJPG | RGB32 | H264` via `IMFSourceReader::GetNativeMediaType`).
- Merges/falls back to existing `ffmpeg -list_devices true -f dshow -i dummy` (2s bounded timeout) so virtual DirectShow devices (like software virtual cameras not exposed as MF endpoints) remain discoverable!
- **Format Negotiation:** When opening a `CaptureDevice` without explicit `width`/`height`/`fps`/`pixel_format` (or when requested format isn't exact), selects the nearest supported `CaptureFormatDescriptor` (prioritizing `1080p`/`720p`, `>= 30/60 fps`, `NV12`/`YUY2`/`MJPG`), ensuring reliable open without silent FFmpeg mismatch failures.

---

## 3. Linux Native Capture (`crates/openmix-video/src/capture_linux.rs`, `#[cfg(target_os = "linux")]`)

1. **Zero Extra C Build Dependencies:** Compiles cleanly on bare `ubuntu-latest` (`libasound2-dev pkg-config mesa-vulkan-drivers libvulkan1 ffmpeg libxkbcommon-dev libwayland-dev libx11-dev libdbus-1-dev`) without `libpipewire-0.3-dev` or `libclang`.
2. **PipeWire / XDG Desktop Portal Boundary:**
   - Defines clean testable `ScreenPortalAdapter` trait (`negotiate_screencast(target, capture_cursor) -> Result<PipeWireStreamSpec, VideoError>`) with a deterministic mock implementation for CI tests.
   - At runtime on Wayland (`WAYLAND_DISPLAY` present) when `gst-launch-1.0` (`pipewiresrc`) and portal D-Bus (`org.freedesktop.portal.ScreenCast`) are available, negotiates a PipeWire stream (`node_id` + `fd`) and ingests `BGRx`/`BGRA` frames into `FrameBufferPool`.
   - Falls back cleanly to `x11grab` when `DISPLAY` is set (and returns `VideoError::DeviceOpenFailed` cleanly in headless environments with no display server).
3. **V4L2 Physical Camera Format Enumeration:**
   - Queries `/dev/videoN` via `libc::ioctl` (`VIDIOC_QUERYCAP`, `VIDIOC_ENUM_FMT`, `VIDIOC_ENUM_FRAMESIZES`, `VIDIOC_ENUM_FRAMEINTERVALS`) to populate `CaptureDeviceDescriptor.formats` and negotiate exact/nearest mode in `open_device`.

---

## 4. Studio UI & App Integration (`openmix-ui`, `openmix-app`)

1. Extend `CaptureDeviceOption` (`openmix-ui/src/backend.rs`) with `pub formats: Vec<CaptureFormatOption>` (`width`, `height`, `fps`, `encoding`, `label`).
2. Add `DisplayCaptureOption` and `WindowCaptureOption` + `UiBackend::screen_sources(&self) -> (Vec<DisplayCaptureOption>, Vec<WindowCaptureOption>)`, populated by `openmix-app` from `VideoEvent::ScreenSourcesEnumerated`.
3. Upgrade `AddInput` dialog (`openmix-ui/src/dialogs/add.rs`):
   - **Capture Device tab:** Selecting a device offers a `Format` preset selector (`Auto / Device Default` + enumerated `WxH @ FPS (Encoding)` modes).
   - **Screen / Window tab:** Displays a `Refresh sources` button + enumerated **Display dropdown** (e.g. `Display 0 · 2560×1440 (Primary)`) and **Window dropdown** (populating both `title_hint` and `handle_hint`) alongside manual fallback fields.
4. **Reconnect / Health Indicators (`openmix-ui/src/inputs.rs`):**
   - Render a compact health status badge on Input Rack cards whenever `input.health != SourceHealth::Ready` (`CONNECTING`, `BUFFERING`, `RECONNECTING`, `ERROR` with full `SourceHealth` hover tooltip), giving immediate operator feedback on camera disconnects or capture interruptions.

---

## 5. Verification & Performance Targets

1. **Automated Unit & Mock Tests (`cargo test -p openmix-video` & `-p openmix-ui`):**
   - Mock `ScreenCaptureBackend` and `LinuxScreenPortal` verifying `Display` / `Window` opening, `ResilientCapture` disconnect/reconnect recovery, `FrameBufferPool` `Bgra8` steady-state zero-alloc recycling, and 60 fps sustained delivery (`>= 120` frames).
   - Camera format negotiation tests (exact match, nearest match, fallback to device default).
   - UI tests verifying Capture format selection, Screen/Window picker selection (`handle_hint` populated), and Input Card reconnect health badge rendering.
2. **Windows Live Hardware Benchmark (`openmix-video` test / `openmix.exe`):**
   - Verify live WGC / DXGI Desktop Duplication capture of Display `0` on Windows achieves `>= 55–60 fps` frame delivery into `FrameBufferPool` with bounded RSS and clean shutdown (`0` orphan handles/threads).
