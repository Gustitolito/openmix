#![warn(clippy::undocumented_unsafe_blocks)]

use std::{
    collections::BTreeSet,
    ffi::c_void,
    mem::size_of,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, bounded};
use openmix_core::{FrameRate, InputId, InputState, ScreenCaptureTarget, SourceHealth};
use parking_lot::Mutex;
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
            IDirect3D11CaptureFramePoolStatics2, IGraphicsCaptureSessionStatics,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{CloseHandle, E_FAIL, E_POINTER, HMODULE, HWND, LPARAM, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN},
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Multithread, ID3D11Texture2D,
            },
            Dxgi::{
                Common::{
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY,
                    DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180,
                    DXGI_MODE_ROTATION_ROTATE270,
                },
                CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
                DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
                IDXGIOutputDuplication, IDXGIResource,
            },
            Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
        },
        System::{
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
                RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
            IsWindowVisible, MONITORINFOF_PRIMARY,
        },
    },
    core::{BOOL, Error, Interface, PWSTR},
};

use crate::{
    AlphaMode, ClockTick, Colorimetry, DisplayCaptureDescriptor, FrameBufferPool, FrameInfo,
    FrameQueue, PixelFormat, PooledFramePlanes, QueuePolicy, Rational, RationalTimestamp,
    SourceCapabilities, SourceControl, SourceTelemetry, VideoError, VideoFrame, VideoSource,
    WindowCaptureDescriptor, capture::capture_error,
};

mod camera;
pub(crate) use camera::{camera_modes, enumerate_cameras, readiness_camera_inventory};

const WGC_FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const WGC_BUFFERS: i32 = 2;
const DXGI: &str = "dxgi-duplication";
const WGC: &str = "wgc";
static ACTIVE_CAPTURES: Mutex<BTreeSet<InputId>> = Mutex::new(BTreeSet::new());

struct Monitor {
    handle: HMONITOR,
    name: String,
    bounds: RECT,
    primary: bool,
}

fn monitors() -> windows::core::Result<Vec<Monitor>> {
    let mut found = Vec::<Monitor>::new();
    // SAFETY: EnumDisplayMonitors calls collect_monitor synchronously while found is live.
    unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(std::ptr::from_mut(&mut found) as isize),
        )
        .ok()?;
    }
    found.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name)));
    Ok(found)
}

unsafe extern "system" fn collect_monitor(
    handle: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize =
        u32::try_from(size_of::<MONITORINFOEXW>()).expect("Win32 struct size");
    // SAFETY: monitorInfo is the prefix of the writable MONITORINFOEXW. The size selects EXW.
    if unsafe { GetMonitorInfoW(handle, &raw mut info.monitorInfo) }.as_bool() {
        // SAFETY: monitors exclusively lends the vector to this synchronous callback.
        let found = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        found.push(Monitor {
            handle,
            name: String::from_utf16_lossy(info.szDevice.split(|&c| c == 0).next().unwrap_or(&[])),
            bounds: info.monitorInfo.rcMonitor,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    true.into()
}

pub(crate) fn enumerate_displays() -> Result<Vec<DisplayCaptureDescriptor>, VideoError> {
    monitors()
        .map_err(|err| os_error("displays", &err))
        .map(|monitors| {
            monitors
                .into_iter()
                .zip(0..)
                .filter_map(|(monitor, index)| {
                    let bounds = monitor.bounds;
                    Some(DisplayCaptureDescriptor {
                        index,
                        name: monitor.name.trim_start_matches(r"\\.\").into(),
                        width: u32::try_from(bounds.right.checked_sub(bounds.left)?).ok()?,
                        height: u32::try_from(bounds.bottom.checked_sub(bounds.top)?).ok()?,
                        is_primary: monitor.primary,
                        backend: DXGI,
                    })
                })
                .collect()
        })
}

fn window_handle(raw: u64) -> Option<HWND> {
    let handle = HWND(usize::try_from(raw).ok()? as *mut c_void);
    // SAFETY: IsWindow permits arbitrary handle values and does not dereference the caller's pointer.
    unsafe { IsWindow(Some(handle)).as_bool().then_some(handle) }
}

pub(crate) fn enumerate_windows() -> Result<Vec<WindowCaptureDescriptor>, VideoError> {
    let mut found = Vec::<WindowCaptureDescriptor>::new();
    // SAFETY: EnumWindows calls collect_window synchronously while found is live.
    unsafe {
        EnumWindows(
            Some(collect_window),
            LPARAM(std::ptr::from_mut(&mut found) as isize),
        )
    }
    .map_err(|err| os_error("windows", &err))?;
    Ok(found)
}

unsafe extern "system" fn collect_window(handle: HWND, data: LPARAM) -> BOOL {
    if let Some(title) = visible_window_title(handle) {
        // SAFETY: enumerate_windows exclusively lends the vector to this synchronous callback.
        let windows = unsafe { &mut *(data.0 as *mut Vec<WindowCaptureDescriptor>) };
        windows.push(WindowCaptureDescriptor {
            title,
            handle: handle.0 as usize as u64,
            app_name: window_app_name(handle),
            backend: WGC,
        });
    }
    true.into()
}

fn visible_window_title(handle: HWND) -> Option<String> {
    // SAFETY: The handle came from EnumWindows and may harmlessly become stale.
    let len = unsafe {
        if !IsWindowVisible(handle).as_bool() {
            return None;
        }
        usize::try_from(GetWindowTextLengthW(handle)).ok()?
    };
    if len == 0 {
        return None;
    }
    let mut text = vec![0; len + 1];
    // SAFETY: The initialized UTF-16 buffer bounds the native write.
    let len = usize::try_from(unsafe { GetWindowTextW(handle, &mut text) }).ok()?;
    (len > 0).then(|| String::from_utf16_lossy(&text[..len]))
}

fn window_app_name(handle: HWND) -> String {
    let mut pid = 0;
    // SAFETY: pid is writable and the handle came from EnumWindows.
    if unsafe { GetWindowThreadProcessId(handle, Some(&raw mut pid)) } == 0 {
        return String::new();
    }
    // SAFETY: OpenProcess returns an owned handle for a live PID or fails cleanly.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut text = [0_u16; 1024];
    let mut len = 1024;
    // SAFETY: process is owned here and len starts at the writable UTF-16 array's capacity.
    let result = unsafe {
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(text.as_mut_ptr()),
            &raw mut len,
        );
        let _ = CloseHandle(process);
        result
    };
    if result.is_err() {
        return String::new();
    }
    let path = String::from_utf16_lossy(&text[..len as usize]);
    Path::new(&path)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

fn resolve_window(title: &str, hint: Option<u64>) -> Option<HWND> {
    hint.and_then(window_handle).or_else(|| {
        if title.is_empty() {
            return None;
        }
        let title = title.to_lowercase();
        enumerate_windows()
            .ok()?
            .into_iter()
            .find(|w| w.title.to_lowercase().contains(&title))
            .and_then(|w| window_handle(w.handle))
    })
}

pub(crate) fn resolve_window_target(target: &ScreenCaptureTarget) -> ScreenCaptureTarget {
    match target {
        ScreenCaptureTarget::Window {
            title_hint,
            handle_hint,
        } => ScreenCaptureTarget::Window {
            title_hint: title_hint.clone(),
            handle_hint: resolve_window(title_hint, *handle_hint)
                .map(|hwnd| hwnd.0 as usize as u64),
        },
        ScreenCaptureTarget::Display(index) => ScreenCaptureTarget::Display(*index),
    }
}

struct Apartment;

impl Apartment {
    fn mta() -> windows::core::Result<Self> {
        // SAFETY: The guard balances this thread's successful WinRT initialization.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: The guard stays on the initialized thread and is dropped once.
        unsafe { RoUninitialize() };
    }
}

fn os_error(context: &str, err: &windows::core::Error) -> VideoError {
    capture_error(context, &err.to_string())
}

fn target_monitor(target: &ScreenCaptureTarget) -> windows::core::Result<HMONITOR> {
    let ScreenCaptureTarget::Display(index) = target else {
        return Err(Error::new(E_FAIL, "Desktop Duplication requires a display"));
    };
    monitors()?
        .into_iter()
        .nth(*index as usize)
        .map(|monitor| monitor.handle)
        .ok_or_else(|| Error::new(E_FAIL, format!("Display {index} is unavailable")))
}

pub(crate) struct FallbackDisplay {
    pub dxgi_index: Option<u32>,
    pub offset_x: i32,
    pub offset_y: i32,
    pub width: i32,
    pub height: i32,
}

pub(crate) fn fallback_display(index: u32) -> Option<FallbackDisplay> {
    let monitor = monitors().ok()?.into_iter().nth(index as usize)?;
    let bounds = monitor.bounds;
    Some(FallbackDisplay {
        dxgi_index: default_adapter_output_index(monitor.handle).ok().flatten(),
        offset_x: bounds.left,
        offset_y: bounds.top,
        width: bounds.right.checked_sub(bounds.left)?,
        height: bounds.bottom.checked_sub(bounds.top)?,
    })
}

fn default_adapter_output_index(monitor: HMONITOR) -> windows::core::Result<Option<u32>> {
    // SAFETY: The requested type is a DXGI factory interface and adapter zero is bounds-checked.
    let adapter = unsafe { CreateDXGIFactory1::<IDXGIFactory1>()?.EnumAdapters1(0)? };
    for index in 0.. {
        // SAFETY: adapter is live and EnumOutputs bounds-checks the index.
        let output = match unsafe { adapter.EnumOutputs(index) } {
            Ok(output) => output,
            Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(err) => return Err(err),
        };
        // SAFETY: output is a live DXGI object.
        let desc = unsafe { output.GetDesc()? };
        if desc.AttachedToDesktop.as_bool() && desc.Monitor == monitor {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy)]
enum CaptureApi {
    Wgc,
    Dxgi,
}

impl CaptureApi {
    const fn name(self) -> &'static str {
        match self {
            Self::Wgc => WGC,
            Self::Dxgi => DXGI,
        }
    }
}

pub(crate) fn open_screen_source(
    id: InputId,
    target: &ScreenCaptureTarget,
    cursor: bool,
    pool: &Arc<FrameBufferPool>,
    rate: FrameRate,
) -> Result<Box<dyn VideoSource>, VideoError> {
    let ladder: &[_] = match target {
        ScreenCaptureTarget::Display(_) if !cursor => &[CaptureApi::Dxgi, CaptureApi::Wgc],
        ScreenCaptureTarget::Window { .. } | ScreenCaptureTarget::Display(_) => &[CaptureApi::Wgc],
    };
    let mut failure = None;
    for &api in ladder {
        match NativeCapture::spawn(api, id, target.clone(), cursor, pool.clone(), rate) {
            Ok(source) => return Ok(Box::new(source)),
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.expect("native API ladder is nonempty"))
}

#[derive(Debug)]
struct NativeCapture {
    id: InputId,
    frames: Arc<FrameQueue>,
    worker: Option<JoinHandle<()>>,
    done: Receiver<()>,
    errors: Receiver<VideoError>,
    stop: Arc<AtomicBool>,
    held: Option<Arc<VideoFrame>>,
    telemetry: SourceTelemetry,
}

impl NativeCapture {
    fn spawn(
        api: CaptureApi,
        id: InputId,
        target: ScreenCaptureTarget,
        cursor: bool,
        pool: Arc<FrameBufferPool>,
        rate: FrameRate,
    ) -> Result<Self, VideoError> {
        crate::clock::validate_rate(rate)?;
        let slot = ActiveCapture::begin(id, api)?;
        let frames = Arc::new(FrameQueue::new(3, QueuePolicy::LiveDropOldest));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = bounded(1);
        let (done_tx, done) = bounded(0);
        let (errors_tx, errors) = bounded(1);
        let writer = CaptureWriter {
            stop: stop.clone(),
            frames: frames.clone(),
            id,
            pool,
            rate,
        };
        let worker = thread::Builder::new()
            .name(format!("openmix-vid-{}-{id}", api.name()))
            .spawn(move || {
                let _done = done_tx;
                let _slot = slot;
                if let Err(error) = writer.run(api, &target, cursor, &ready_tx) {
                    let _ = ready_tx.try_send(Err(error.clone()));
                    let _ = errors_tx.try_send(error);
                }
            })
            .map_err(|err| capture_error(api.name(), &err.to_string()))?;
        let mut source = Self {
            id,
            frames,
            worker: Some(worker),
            done,
            errors,
            stop,
            held: None,
            telemetry: SourceTelemetry {
                state: InputState::Running,
                health: SourceHealth::Buffering,
                nominal_fps: Some(rate),
                ..SourceTelemetry::default()
            },
        };
        if let Err(error) = ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|err| {
                Err(capture_error(
                    api.name(),
                    &format!("No initial frame: {err}"),
                ))
            })
        {
            source.shutdown();
            return Err(error);
        }
        Ok(source)
    }
}

impl VideoSource for NativeCapture {
    fn id(&self) -> InputId {
        self.id
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(false, true)
    }

    fn control(&mut self, _: SourceControl) -> Result<(), VideoError> {
        Err(self.unsupported("screen capture transport"))
    }

    fn poll_frame(&mut self, _: ClockTick) -> Option<Arc<VideoFrame>> {
        let mut latest = None;
        while let Some(frame) = self.frames.pop() {
            self.telemetry.frames_dropped_cadence += u64::from(latest.replace(frame).is_some());
        }
        if let Some(frame) = latest {
            self.telemetry.frames_decoded = frame.sequence + 1;
            self.telemetry.width = frame.width;
            self.telemetry.height = frame.height;
            self.telemetry.health = SourceHealth::Ready;
            self.held = Some(frame);
        } else if self.held.is_some() {
            self.telemetry.frames_repeated_cadence += 1;
        }
        if self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            if let Ok(error) = self.errors.try_recv() {
                self.telemetry.health = SourceHealth::Error(error.to_string());
            } else if !matches!(self.telemetry.health, SourceHealth::Error(_)) {
                self.telemetry.health = SourceHealth::Disconnected;
            }
        }
        self.telemetry.frames_presented += u64::from(self.held.is_some());
        self.held.clone()
    }

    fn telemetry(&self) -> SourceTelemetry {
        let mut stats = self.telemetry.clone();
        stats.frames_dropped_queue = self.frames.dropped();
        stats
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.frames.close();
        if let Some(worker) = self.worker.take()
            && (worker.is_finished()
                || self.done.recv_timeout(Duration::from_secs(1))
                    == Err(crossbeam_channel::RecvTimeoutError::Disconnected))
        {
            let _ = worker.join();
        }
        self.frames.clear();
        self.held = None;
        self.telemetry.health = SourceHealth::Disconnected;
    }
}

struct ActiveCapture(InputId);

impl ActiveCapture {
    fn begin(id: InputId, api: CaptureApi) -> Result<Self, VideoError> {
        if !ACTIVE_CAPTURES.lock().insert(id) {
            return Err(capture_error(
                api.name(),
                "Previous capture worker is still shutting down",
            ));
        }
        Ok(Self(id))
    }
}

impl Drop for ActiveCapture {
    fn drop(&mut self) {
        ACTIVE_CAPTURES.lock().remove(&self.0);
    }
}

impl Drop for NativeCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct CaptureWriter {
    stop: Arc<AtomicBool>,
    frames: Arc<FrameQueue>,
    id: InputId,
    pool: Arc<FrameBufferPool>,
    rate: FrameRate,
}

impl CaptureWriter {
    fn run(
        &self,
        api: CaptureApi,
        target: &ScreenCaptureTarget,
        cursor: bool,
        ready: &crossbeam_channel::Sender<Result<(), VideoError>>,
    ) -> Result<(), VideoError> {
        let context = |err| os_error(api.name(), &err);
        let _apartment = Apartment::mta().map_err(context)?;
        let mut capture = match api {
            CaptureApi::Wgc => CaptureSession::Wgc(WgcSession::open(target, cursor)?),
            CaptureApi::Dxgi => CaptureSession::Dxgi(DxgiSession::open(target).map_err(context)?),
        };
        let duration = Rational::frame_period(self.rate);
        let period = Duration::from_nanos(
            u64::from(self.rate.den) * 1_000_000_000 / u64::from(self.rate.num),
        );
        let epoch = Instant::now();
        let mut due = epoch;
        let mut sequence = 0;
        while !self.stop.load(Ordering::Acquire) {
            if matches!(&capture, CaptureSession::Wgc(session) if session.closed.load(Ordering::Acquire))
            {
                break;
            }
            let stamp = FrameStamp {
                sequence,
                id: self.id,
                duration,
                pts: RationalTimestamp::from_micros(
                    i64::try_from(epoch.elapsed().as_micros()).unwrap_or(i64::MAX),
                ),
            };
            if let Some(frame) = capture.next_frame(&self.pool, stamp, due)? {
                sequence += 1;
                let _ = self.frames.try_push(frame);
                if sequence == 1 && ready.send(Ok(())).is_err() {
                    return Ok(());
                }
                let now = Instant::now();
                due = (due + period).max(now.checked_sub(period / 2).unwrap_or(now));
            }
        }
        Ok(())
    }
}

enum CaptureSession {
    Wgc(WgcSession),
    Dxgi(DxgiSession),
}

impl CaptureSession {
    fn next_frame(
        &mut self,
        pool: &FrameBufferPool,
        stamp: FrameStamp,
        due: Instant,
    ) -> Result<Option<Arc<VideoFrame>>, VideoError> {
        let result = match self {
            Self::Wgc(capture) => capture.next_frame(pool, stamp, due),
            Self::Dxgi(capture) => capture.next_frame(pool, stamp, due),
        };
        match result {
            Err(VideoError::PoolExhausted { .. }) => Ok(None),
            result => result,
        }
    }
}

fn capture_due(due: Instant) -> bool {
    // Drive both paths with OS arrivals. Allow a small phase tolerance for display
    // refresh jitter so a 60 Hz producer does not unnecessarily skip a full refresh.
    due.saturating_duration_since(Instant::now()) <= Duration::from_millis(2)
}

#[derive(Clone, Copy)]
struct FrameStamp {
    sequence: u64,
    id: InputId,
    pts: RationalTimestamp,
    duration: Rational,
}

struct WgcSession {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: IDirect3DDevice,
    copier: Staging,
    frame_event: Option<i64>,
    closed_event: Option<i64>,
    wake: Receiver<()>,
    closed: Arc<AtomicBool>,
    size: SizeInt32,
    window: Option<u64>,
}

fn wgc_is_supported() -> windows::core::Result<bool> {
    // Resolve the public factory in each worker apartment. The static windows-rs
    // wrappers retain the factory after RoUninitialize tears down the last apartment.
    let factory =
        windows::core::factory::<GraphicsCaptureSession, IGraphicsCaptureSessionStatics>()?;
    let mut supported = false;
    // SAFETY: The owned factory is live in this apartment and supported is writable.
    unsafe { (factory.vtable().IsSupported)(factory.as_raw(), &raw mut supported).ok()? };
    Ok(supported)
}

fn free_threaded_pool(
    device: &IDirect3DDevice,
    size: SizeInt32,
) -> windows::core::Result<Direct3D11CaptureFramePool> {
    let factory =
        windows::core::factory::<Direct3D11CaptureFramePool, IDirect3D11CaptureFramePoolStatics2>(
        )?;
    let mut pool = std::ptr::null_mut();
    // SAFETY: Both interfaces are live in this apartment and pool is a writable COM slot.
    unsafe {
        (factory.vtable().CreateFreeThreaded)(
            factory.as_raw(),
            device.as_raw(),
            WGC_FORMAT,
            WGC_BUFFERS,
            size,
            &raw mut pool,
        )
        .ok()?;
        if pool.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        // The factory transfers one reference to the frame pool on success.
        Ok(Direct3D11CaptureFramePool::from_raw(pool))
    }
}

impl WgcSession {
    fn open(target: &ScreenCaptureTarget, cursor: bool) -> Result<Self, VideoError> {
        if !wgc_is_supported().map_err(|err| os_error(WGC, &err))? {
            return Err(capture_error(
                WGC,
                "Windows Graphics Capture is unavailable",
            ));
        }
        let context = |stage, err| capture_error(WGC, &format!("{stage}: {err}"));
        let factory = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|err| context("capture item factory", err))?;
        let (item, window) = match target {
            ScreenCaptureTarget::Display(_) => {
                let monitor =
                    target_monitor(target).map_err(|err| context("display selection", err))?;
                // SAFETY: The factory accepts a monitor handle from EnumDisplayMonitors.
                (unsafe { factory.CreateForMonitor(monitor) }, None)
            }
            ScreenCaptureTarget::Window {
                title_hint,
                handle_hint,
            } => {
                let window = resolve_window(title_hint, *handle_hint)
                    .ok_or_else(|| capture_error(WGC, "Capture window is unavailable"))?;
                // SAFETY: The factory checks the window handle, which was freshly resolved.
                (
                    unsafe { factory.CreateForWindow(window) },
                    Some(window.0 as usize as u64),
                )
            }
        };
        let item = item.map_err(|err| context("create capture item", err))?;
        Self::open_item(item, window, cursor).map_err(|err| context("create capture session", err))
    }

    fn open_item(
        item: GraphicsCaptureItem,
        window: Option<u64>,
        cursor: bool,
    ) -> windows::core::Result<Self> {
        let copier = Staging::new(None)?;
        let multithread: ID3D11Multithread = copier.context.cast()?;
        // SAFETY: Free-threaded WGC may touch the same D3D11 device from its internal
        // worker. Enable the runtime's immediate context protection before sharing it.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
        let dxgi: IDXGIDevice = copier.device.cast()?;
        // SAFETY: dxgi is the interface of our owned D3D11 device.
        let device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let size = item.Size()?;
        let pool = free_threaded_pool(&device, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        let (notify, wake) = bounded(1);
        let closed = Arc::new(AtomicBool::new(false));
        let mut capture = Self {
            item,
            pool,
            session,
            device,
            size,
            copier,
            wake,
            closed,
            window,
            frame_event: None,
            closed_event: None,
        };
        if cursor {
            // Older Windows versions capture the cursor by default and lack this setter.
            let _ = capture.session.SetIsCursorCaptureEnabled(true);
        } else {
            capture.session.SetIsCursorCaptureEnabled(false)?;
        }
        let _ = capture.session.SetIsBorderRequired(false);
        let frame_notify = notify.clone();
        capture.frame_event = Some(capture.pool.FrameArrived(&TypedEventHandler::new(
            move |_, _| {
                let _ = frame_notify.try_send(());
                Ok(())
            },
        ))?);
        let closed = capture.closed.clone();
        capture.closed_event =
            Some(capture.item.Closed(&TypedEventHandler::new(move |_, _| {
                closed.store(true, Ordering::Release);
                let _ = notify.try_send(());
                Ok(())
            }))?);
        capture.session.StartCapture()?;
        Ok(capture)
    }

    fn next_frame(
        &mut self,
        pool: &FrameBufferPool,
        stamp: FrameStamp,
        due: Instant,
    ) -> Result<Option<Arc<VideoFrame>>, VideoError> {
        let wake = self.wake.recv_timeout(Duration::from_millis(25));
        if wake.is_err()
            && self
                .window
                .is_some_and(|window| window_handle(window).is_none())
        {
            self.closed.store(true, Ordering::Release);
        }
        if wake.is_err() || self.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let os = |err| os_error(WGC, &err);
        let mut latest = None;
        // Every callback wakes this worker. Drain the pool because notifications may coalesce.
        for _ in 0..WGC_BUFFERS {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(previous) = latest.replace(frame) {
                        let _ = previous.Close();
                    }
                }
                // WinRT returns a null frame when drained. windows-rs represents a
                // successful HRESULT with a null interface as an empty Error.
                Err(err) if err.code().is_ok() || err.code() == E_POINTER => break,
                Err(err) => return Err(os(err)),
            }
        }
        let Some(frame) = latest else {
            return Ok(None);
        };
        if !capture_due(due) {
            frame.Close().map_err(os)?;
            return Ok(None);
        }
        let size = frame.ContentSize().map_err(os)?;
        let dimensions = u32::try_from(size.Width)
            .ok()
            .zip(u32::try_from(size.Height).ok());
        let Some((width, height)) = dimensions.filter(|&(w, h)| w > 0 && h > 0) else {
            frame.Close().map_err(os)?;
            return Ok(None);
        };
        if size != self.size {
            frame.Close().map_err(os)?;
            self.pool
                .Recreate(&self.device, WGC_FORMAT, WGC_BUFFERS, size)
                .map_err(os)?;
            self.size = size;
            return Ok(None);
        }
        let access: IDirect3DDxgiInterfaceAccess =
            frame.Surface().map_err(os)?.cast().map_err(os)?;
        // SAFETY: The frame's surface exposes its underlying texture via this interop interface.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(os)?;
        let captured = self.copier.copy(
            &texture,
            (width, height),
            DXGI_MODE_ROTATION_IDENTITY,
            pool,
            stamp,
        );
        frame.Close().map_err(os)?;
        captured.map(Some)
    }
}

impl Drop for WgcSession {
    fn drop(&mut self) {
        if let Some(token) = self.closed_event {
            let _ = self.item.RemoveClosed(token);
        }
        if let Some(token) = self.frame_event {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct DxgiSession {
    desktop: IDXGIOutputDuplication,
    copier: Staging,
    rotation: DXGI_MODE_ROTATION,
}

impl DxgiSession {
    fn open(target: &ScreenCaptureTarget) -> windows::core::Result<Self> {
        let monitor = target_monitor(target)?;
        let (adapter, output) = dxgi_output(monitor)?;
        let copier = Staging::new(Some(&adapter))?;
        // SAFETY: The D3D11 device was created on the same DXGI adapter as the output.
        let desktop = unsafe { output.DuplicateOutput(&copier.device)? };
        // SAFETY: desktop is an owned duplication interface.
        let rotation = unsafe { desktop.GetDesc() }.Rotation;
        Ok(Self {
            desktop,
            copier,
            rotation,
        })
    }

    fn next_frame(
        &mut self,
        pool: &FrameBufferPool,
        stamp: FrameStamp,
        due: Instant,
    ) -> Result<Option<Arc<VideoFrame>>, VideoError> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: Both outputs are writable and the previous acquisition was released.
        match unsafe {
            self.desktop
                .AcquireNextFrame(16, &raw mut info, &raw mut resource)
        } {
            Ok(()) => {}
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(err) => return Err(os_error(DXGI, &err)),
        }
        let _acquired = AcquiredFrame(&self.desktop);
        if !capture_due(due) || (info.LastPresentTime == 0 && stamp.sequence > 0) {
            return Ok(None); // Pointer-only event when the DXGI path omits the pointer.
        }
        let texture: ID3D11Texture2D = resource
            .ok_or_else(|| capture_error(DXGI, "Desktop texture is unavailable"))?
            .cast()
            .map_err(|err| os_error(DXGI, &err))?;
        let shape = texture_description(&texture);
        self.copier
            .copy(
                &texture,
                (shape.Width, shape.Height),
                self.rotation,
                pool,
                stamp,
            )
            .map(Some)
    }
}

struct AcquiredFrame<'a>(&'a IDXGIOutputDuplication);

impl Drop for AcquiredFrame<'_> {
    fn drop(&mut self) {
        // SAFETY: The guard exists only after one successful acquisition and drops exactly once.
        let _ = unsafe { self.0.ReleaseFrame() };
    }
}

fn dxgi_output(monitor: HMONITOR) -> windows::core::Result<(IDXGIAdapter, IDXGIOutput1)> {
    // SAFETY: The result type is a supported DXGI factory interface.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    for index in 0.. {
        // SAFETY: The factory is live and the API checks the adapter index.
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(err) => return Err(err),
        };
        for index in 0.. {
            // SAFETY: The adapter is live and the API checks the output index.
            let output = match unsafe { adapter.EnumOutputs(index) } {
                Ok(output) => output,
                Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(err) => return Err(err),
            };
            // SAFETY: output is a live DXGI object.
            let desc = unsafe { output.GetDesc()? };
            if desc.AttachedToDesktop.as_bool() && desc.Monitor == monitor {
                return Ok((adapter.cast()?, output.cast()?));
            }
        }
    }
    Err(Error::new(
        DXGI_ERROR_NOT_FOUND,
        "No DXGI output for the selected monitor",
    ))
}

struct Staging {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    texture: Option<((u32, u32), ID3D11Texture2D)>,
}

impl Staging {
    fn new(adapter: Option<&IDXGIAdapter>) -> windows::core::Result<Self> {
        let driver = if adapter.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let mut device = None;
        let mut context = None;
        // SAFETY: Both out parameters are writable COM slots. An explicit adapter uses UNKNOWN.
        unsafe {
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )?;
        }
        Ok(Self {
            device: device.ok_or_else(|| Error::from_hresult(E_POINTER))?,
            context: context.ok_or_else(|| Error::from_hresult(E_POINTER))?,
            texture: None,
        })
    }

    fn copy(
        &mut self,
        source: &ID3D11Texture2D,
        size: (u32, u32),
        rotation: DXGI_MODE_ROTATION,
        pool: &FrameBufferPool,
        stamp: FrameStamp,
    ) -> Result<Arc<VideoFrame>, VideoError> {
        let desc = texture_description(source);
        let os = |err| os_error("D3D11 capture readback", &err);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || size.0 > desc.Width || size.1 > desc.Height
        {
            return Err(capture_error(
                "D3D11 capture readback",
                "Unexpected capture texture format or size",
            ));
        }
        let dimensions = (desc.Width, desc.Height);
        if self
            .texture
            .as_ref()
            .is_none_or(|(shape, _)| *shape != dimensions)
        {
            let desc = D3D11_TEXTURE2D_DESC {
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
                MiscFlags: 0,
                Usage: D3D11_USAGE_STAGING,
                ..desc
            };
            let mut staging = None;
            // SAFETY: desc describes an unbound CPU-readable texture and staging is a writable slot.
            unsafe {
                self.device
                    .CreateTexture2D(&raw const desc, None, Some(&raw mut staging))
            }
            .map_err(os)?;
            self.texture = Some((
                dimensions,
                staging.ok_or_else(|| os(Error::from_hresult(E_POINTER)))?,
            ));
        }
        let texture = &self.texture.as_ref().expect("staging texture").1;
        let mut data = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Both textures are compatible, belong to this device, and are unmapped.
        unsafe {
            self.context.CopyResource(texture, source);
            self.context
                .Map(texture, 0, D3D11_MAP_READ, 0, Some(&raw mut data))
                .map_err(os)?;
        }
        let mapped = MappedRead {
            context: &self.context,
            texture,
            data,
        };
        let (width, height) = if matches!(
            rotation,
            DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270
        ) {
            (size.1, size.0)
        } else {
            size
        };
        let info = FrameInfo {
            source_id: Some(stamp.id),
            sequence: stamp.sequence,
            pts: stamp.pts,
            duration: stamp.duration,
            width,
            height,
            format: PixelFormat::Bgra8,
            colorimetry: Colorimetry::SRGB_FULL,
            alpha: AlphaMode::Opaque,
        };
        pool.render_frame(info, |planes| mapped.copy_to(planes, size, rotation))
    }
}

fn texture_description(texture: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: The descriptor out pointer is valid and the texture is live.
    unsafe { texture.GetDesc(&raw mut desc) };
    desc
}

struct MappedRead<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
    data: D3D11_MAPPED_SUBRESOURCE,
}

impl MappedRead<'_> {
    fn copy_to(
        &self,
        planes: &mut PooledFramePlanes,
        size: (u32, u32),
        rotation: DXGI_MODE_ROTATION,
    ) -> Result<(), VideoError> {
        let (width, height) = (size.0 as usize, size.1 as usize);
        let row_bytes = width * 4;
        let source_stride = self.data.RowPitch as usize;
        let bytes = source_stride
            .checked_mul(height.saturating_sub(1))
            .and_then(|bytes| bytes.checked_add(row_bytes))
            .filter(|&bytes| isize::try_from(bytes).is_ok() && row_bytes <= source_stride);
        let Some(bytes) = bytes.filter(|_| !self.data.pData.is_null()) else {
            return Err(capture_error(
                "D3D11 capture readback",
                "Invalid mapped texture pitch",
            ));
        };
        let stride = planes.plane_layout(0).expect("BGRA layout").stride_bytes;
        let output = planes.plane_bytes_mut(0).expect("BGRA plane");
        // SAFETY: Map returned a read-only region valid up to the last pixel in the checked rows.
        // The mapped guard owns the mapping until after this copy.
        let input = unsafe { std::slice::from_raw_parts(self.data.pData.cast::<u8>(), bytes) };
        if matches!(
            rotation,
            DXGI_MODE_ROTATION_ROTATE90
                | DXGI_MODE_ROTATION_ROTATE180
                | DXGI_MODE_ROTATION_ROTATE270
        ) {
            for y in 0..height {
                for x in 0..width {
                    let (dx, dy) = match rotation {
                        DXGI_MODE_ROTATION_ROTATE90 => (height - 1 - y, x),
                        DXGI_MODE_ROTATION_ROTATE180 => (width - 1 - x, height - 1 - y),
                        _ => (y, width - 1 - x),
                    };
                    let src = y * source_stride + x * 4;
                    let dst = dy * stride + dx * 4;
                    output[dst..dst + 4].copy_from_slice(&input[src..src + 4]);
                }
            }
        } else {
            for (y, dst) in output.chunks_exact_mut(stride).take(height).enumerate() {
                let offset = y * source_stride;
                dst[..row_bytes].copy_from_slice(&input[offset..offset + row_bytes]);
            }
        }
        Ok(())
    }
}

impl Drop for MappedRead<'_> {
    fn drop(&mut self) {
        // SAFETY: This guard represents the single outstanding map of subresource zero.
        unsafe { self.context.Unmap(self.texture, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClockMode, MasterClock};
    use windows::{
        Win32::{
            Graphics::Gdi::{
                BLACK_BRUSH, FillRect, GetDC, GetStockObject, HBRUSH, ReleaseDC, WHITE_BRUSH,
            },
            System::Threading::{GetCurrentProcess, GetProcessHandleCount},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
                SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WS_EX_APPWINDOW,
                WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
            },
        },
        core::w,
    };

    const RATE: FrameRate = FrameRate { num: 60, den: 1 };

    struct MotionWindow(HWND);

    impl MotionWindow {
        fn new() -> Self {
            // SAFETY: This thread creates and owns a window of the built-in STATIC class.
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_APPWINDOW,
                    w!("STATIC"),
                    w!("OpenMix capture benchmark"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    64,
                    64,
                    320,
                    160,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("benchmark window");
            Self(window)
        }

        fn step(&self, tick: u64) {
            let x = 64 + i32::try_from(tick % 32).unwrap();
            // SAFETY: The live window belongs to this thread. Dispatch uses a local MSG filled
            // by PeekMessageW, draining the queue without blocking.
            unsafe {
                SetWindowPos(
                    self.0,
                    None,
                    x,
                    64,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .expect("move benchmark window");
                let mut message = MSG::default();
                while PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&raw const message);
                }
                let dc = GetDC(Some(self.0));
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: 240,
                    bottom: 80,
                };
                let color = if tick.is_multiple_of(2) {
                    BLACK_BRUSH
                } else {
                    WHITE_BRUSH
                };
                FillRect(dc, &raw const rect, HBRUSH(GetStockObject(color).0));
                ReleaseDC(Some(self.0), dc);
            }
        }
    }

    impl Drop for MotionWindow {
        fn drop(&mut self) {
            // SAFETY: This is the creating thread and it owns the live window until Drop.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn handles() -> u32 {
        let mut count = 0;
        // SAFETY: GetCurrentProcess returns a pseudo-handle, and count is writable.
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) }.unwrap();
        count
    }

    fn benchmark_display(api: CaptureApi) {
        let pool = Arc::new(FrameBufferPool::default());
        let mut capture = NativeCapture::spawn(
            api,
            InputId::new(),
            ScreenCaptureTarget::Display(0),
            matches!(api, CaptureApi::Wgc),
            pool.clone(),
            RATE,
        )
        .unwrap();
        let mut clock = MasterClock::new(RATE, ClockMode::RealTime);
        for _ in 0..30 {
            let tick = clock.wait_next_tick();
            capture.poll_frame(tick);
        }
        let before = capture.telemetry();
        let mut contiguous = 0_u32;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            let tick = clock.wait_next_tick();
            if let Some(frame) = capture.poll_frame(tick) {
                assert_eq!(frame.format, PixelFormat::Bgra8);
                contiguous += 1;
            }
        }
        let elapsed = start.elapsed().as_secs_f64();
        let after = capture.telemetry();
        let fresh = u32::try_from(after.frames_decoded - before.frames_decoded).unwrap();
        let delivered_fps = f64::from(contiguous) / elapsed;
        let captured_fps = f64::from(fresh) / elapsed;
        let slab_bytes =
            crate::align_stride_256(after.width as usize * 4) * after.height as usize + 319;
        let allocated = pool.allocated_bytes();
        eprintln!(
            "{} {}x{}: {captured_fps:.1} fresh fps, {delivered_fps:.1} delivered fps, {allocated} pool bytes",
            api.name(),
            after.width,
            after.height,
        );
        assert!(allocated <= 6 * slab_bytes);
        assert_eq!(after.health, SourceHealth::Ready);
        capture.shutdown();
        assert!(capture.worker.is_none());
        assert!(!ACTIVE_CAPTURES.lock().contains(&capture.id()));
        assert_eq!(pool.in_use_buffers(), 0);
        assert!(
            delivered_fps >= 55.0,
            "{} delivery below target",
            api.name()
        );
        assert!(fresh > 0, "{} did not capture motion", api.name());
    }

    #[test]
    #[ignore = "needs an interactive Windows desktop and moves a small test window"]
    fn dxgi_display_hardware_benchmark() {
        benchmark_desktop(CaptureApi::Dxgi);
    }

    #[test]
    #[ignore = "needs an interactive Windows desktop and moves a small test window"]
    fn wgc_display_hardware_benchmark() {
        benchmark_desktop(CaptureApi::Wgc);
    }

    fn benchmark_desktop(api: CaptureApi) {
        let monitors = enumerate_displays().unwrap();
        assert!(
            monitors
                .iter()
                .any(|display| display.index == 0 && display.is_primary)
        );
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, live) = bounded(1);
        let motion_stop = stop.clone();
        let motion = thread::spawn(move || {
            let window = MotionWindow::new();
            let _ = ready.send(());
            let mut clock = MasterClock::new(RATE, ClockMode::RealTime);
            while !motion_stop.load(Ordering::Acquire) {
                let tick = clock.wait_next_tick();
                window.step(tick.tick_index);
            }
        });
        live.recv().unwrap();
        let before = handles();
        let result = std::panic::catch_unwind(|| benchmark_display(api));
        stop.store(true, Ordering::Release);
        motion.join().unwrap();
        let after = handles();
        eprintln!("Process handle count {before} before, {after} after");
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[test]
    #[ignore = "needs an interactive Windows desktop and creates a small test window"]
    fn wgc_window_close_reports_disconnected() {
        let window = MotionWindow::new();
        window.step(0);
        let title = "OpenMix capture benchmark".to_lowercase();
        let handle = window.0.0 as usize as u64;
        assert!(
            enumerate_windows()
                .unwrap()
                .iter()
                .any(|entry| entry.handle == handle)
        );
        let target = ScreenCaptureTarget::Window {
            title_hint: title,
            handle_hint: Some(handle),
        };
        let mut source = NativeCapture::spawn(
            CaptureApi::Wgc,
            InputId::new(),
            target,
            false,
            Arc::new(FrameBufferPool::default()),
            RATE,
        )
        .unwrap();
        let mut clock = MasterClock::new(RATE, ClockMode::RealTime);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            let tick = clock.wait_next_tick();
            window.step(tick.tick_index);
            if source.poll_frame(tick).is_some() {
                break;
            }
        }
        assert_eq!(source.telemetry().health, SourceHealth::Ready);
        drop(window);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2)
            && source.telemetry().health != SourceHealth::Disconnected
        {
            source.poll_frame(clock.wait_next_tick());
        }
        assert_eq!(source.telemetry().health, SourceHealth::Disconnected);
        source.shutdown();
    }
}
