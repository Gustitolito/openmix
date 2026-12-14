//! Free-threaded `DirectShow` source. The single capture pin shares the filter's lifetime.
#![allow(unsafe_code)]
// windows::implement emits inline(always) and reference casts in each generated COM vtable.
#![allow(clippy::inline_always, clippy::ref_as_ptr)]
#![warn(clippy::undocumented_unsafe_blocks)]
use openmix_video::vcam::{
    convert::{CameraFormat, convert},
    shm::VirtualCameraShmReader,
    windows_registration::{
        CLSID_OPEN_MIX_VIRTUAL_CAM, register_vcam_current_user, unregister_vcam_current_user,
    },
};
use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_NOTIMPL,
            E_OUTOFMEMORY, E_POINTER, HMODULE, S_FALSE, S_OK, SIZE, TRUE,
        },
        Media::{
            DirectShow::{
                ALLOCATOR_PROPERTIES, FILTER_INFO, FILTER_STATE, IAMStreamConfig,
                IAMStreamConfig_Impl, IBaseFilter, IBaseFilter_Impl, IEnumMediaTypes,
                IEnumMediaTypes_Impl, IEnumPins, IEnumPins_Impl, IFilterGraph, IMediaFilter_Impl,
                IMemAllocator, IMemInputPin, IPin, IPin_Impl, IQualityControl,
                IQualityControl_Impl, PIN_DIRECTION, PIN_INFO, PINDIR_OUTPUT, Quality,
                VFW_E_ALREADY_CONNECTED, VFW_E_INVALID_DIRECTION, VFW_E_NOT_CONNECTED,
                VFW_E_NOT_FOUND, VFW_E_TYPE_NOT_ACCEPTED, VIDEO_STREAM_CONFIG_CAPS,
            },
            IReferenceClock,
            KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl},
            MediaFoundation::{
                AM_MEDIA_TYPE, AMPROPSETID_Pin, CLSID_MemoryAllocator, FORMAT_VideoInfo,
                MEDIASUBTYPE_RGB32, MEDIATYPE_Video, PIN_CATEGORY_CAPTURE, VIDEOINFOHEADER,
            },
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IClassFactory, IClassFactory_Impl,
                IPersist_Impl,
            },
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
        },
    },
    core::{
        BOOL, Error, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, OutRef, PCWSTR, PWSTR, Ref,
        Result, implement,
    },
};
const CLASS: GUID = GUID::from_u128(CLSID_OPEN_MIX_VIRTUAL_CAM);
const WIDTH: i32 = 1280;
const HEIGHT: i32 = 720;
const BYTES: i32 = WIDTH * HEIGHT * 4;
const PERIOD: i64 = 333_333;
static COUNT: AtomicUsize = AtomicUsize::new(0);
struct Lease;
impl Lease {
    fn new() -> Self {
        COUNT.fetch_add(1, SeqCst);
        Self
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        COUNT.fetch_sub(1, SeqCst);
    }
}
fn query(object: &IUnknown, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
    if out.is_null() || iid.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: COM callers supply a valid IID and writable interface output slot.
    unsafe {
        out.write(ptr::null_mut());
        object.query(iid, out).ok()
    }
}
#[unsafe(no_mangle)]
extern "system" fn DllGetClassObject(
    class: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || class.is_null() {
        return E_POINTER;
    }
    // SAFETY: COM passes a readable CLSID and writable output pointer.
    unsafe {
        out.write(ptr::null_mut());
        if class.read() != CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
    }
    let factory: IUnknown = Factory(Lease::new()).into();
    query(&factory, iid, out).into()
}
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if COUNT.load(SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
#[unsafe(no_mangle)]
extern "system" fn DllRegisterServer() -> HRESULT {
    use std::os::windows::ffi::OsStringExt;
    let mut module = HMODULE::default();
    let mut path = vec![0u16; 32768];
    // SAFETY: FROM_ADDRESS uses this function's address, and the buffer covers the reported length.
    unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR((DllRegisterServer as *const ()).cast::<u16>()),
            &raw mut module,
        )
        .is_err()
        {
            return E_FAIL;
        }
        let n = GetModuleFileNameW(Some(module), &mut path) as usize;
        if n == 0 || n >= path.len() {
            return E_FAIL;
        }
        if register_vcam_current_user(std::path::Path::new(&std::ffi::OsString::from_wide(
            &path[..n],
        )))
        .is_ok()
        {
            S_OK
        } else {
            E_FAIL
        }
    }
}
#[unsafe(no_mangle)]
extern "system" fn DllUnregisterServer() -> HRESULT {
    if unregister_vcam_current_user().is_ok() {
        S_OK
    } else {
        E_FAIL
    }
}
#[implement(IClassFactory)]
struct Factory(Lease);
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let source: IUnknown = Source {
            _lease: Lease::new(),
            state: AtomicI32::new(0),
            inner: Mutex::default(),
        }
        .into();
        query(&source, iid, out)
    }
    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            COUNT.fetch_add(1, SeqCst);
        } else {
            COUNT.fetch_sub(1, SeqCst);
        }
        Ok(())
    }
}
#[derive(Default)]
struct Inner {
    // The graph owns the filter and calls JoinFilterGraph(NULL) before detaching.
    graph: Option<ManuallyDrop<IFilterGraph>>,
    clock: Option<IReferenceClock>,
    peer: Option<IPin>,
    connection: Option<Connection>,
    worker: Option<Worker>,
}
#[derive(Clone)]
struct Connection {
    input: IMemInputPin,
    allocator: IMemAllocator,
}
// SAFETY: DirectShow requires downstream IMemInputPin and allocator methods to be callable from streaming threads. Clones own COM references.
unsafe impl Send for Connection {}
struct Worker {
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<()>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        self.join.thread().unpark();
    }
}
#[implement(IBaseFilter, IPin, IAMStreamConfig, IKsPropertySet, IQualityControl)]
struct Source {
    _lease: Lease,
    state: AtomicI32,
    inner: Mutex<Inner>,
}
impl IPersist_Impl for Source_Impl {
    fn GetClassID(&self) -> Result<GUID> {
        Ok(CLASS)
    }
}
impl IMediaFilter_Impl for Source_Impl {
    fn Stop(&self) -> Result<()> {
        self.state.store(0, SeqCst);
        let worker = self.inner.lock().unwrap().worker.take();
        if let Some(w) = worker {
            w.stop.store(true, SeqCst);
            w.join.thread().unpark();
            let connection = self.inner.lock().unwrap().connection.clone();
            // SAFETY: The allocator and peer are retained while unblocking any pending delivery.
            unsafe {
                if let Some(c) = connection {
                    let _ = c.allocator.Decommit();
                    if let Ok(pin) = c.input.cast::<IPin>() {
                        let _ = pin.BeginFlush();
                        while !w.join.is_finished() {
                            thread::sleep(Duration::from_millis(1));
                        }
                        let _ = pin.EndFlush();
                    }
                }
            }
        }
        Ok(())
    }
    fn Pause(&self) -> Result<()> {
        self.Stop()?;
        self.state.store(1, SeqCst);
        Ok(())
    }
    fn Run(&self, _: i64) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if inner.worker.is_none()
            && let Some(conn) = inner.connection.clone()
        {
            // SAFETY: The negotiated allocator remains referenced through the streaming loop.
            unsafe {
                conn.allocator.Commit()?;
            }
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let guard = Lease::new();
            let join = thread::Builder::new()
                .name("OpenMix DirectShow".into())
                .spawn(move || {
                    let _lease = guard;
                    stream(&conn, &flag);
                })
                .map_err(|_| Error::from(E_FAIL))?;
            inner.worker = Some(Worker { stop, join });
        }
        self.state.store(2, SeqCst);
        Ok(())
    }
    fn GetState(&self, _: u32) -> Result<FILTER_STATE> {
        Ok(FILTER_STATE(self.state.load(SeqCst)))
    }
    fn SetSyncSource(&self, clock: Ref<IReferenceClock>) -> Result<()> {
        self.inner.lock().unwrap().clock = clock.cloned();
        Ok(())
    }
    fn GetSyncSource(&self) -> Result<IReferenceClock> {
        self.inner
            .lock()
            .unwrap()
            .clock
            .clone()
            .ok_or_else(|| E_FAIL.into())
    }
}
fn name(dst: &mut [u16], value: &str) {
    for (d, s) in dst.iter_mut().zip(value.encode_utf16()) {
        *d = s;
    }
}
impl IBaseFilter_Impl for Source_Impl {
    fn EnumPins(&self) -> Result<IEnumPins> {
        Ok(Pins {
            _lease: Lease::new(),
            pin: self.to_interface(),
            used: AtomicBool::new(false),
        }
        .into())
    }
    fn FindPin(&self, id: &PCWSTR) -> Result<IPin> {
        // SAFETY: The pin identifier is a COM-supplied terminated UTF-16 string.
        if !id.is_null() && unsafe { id.to_string() }.is_ok_and(|s| s == "Capture") {
            Ok(self.to_interface())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }
    fn QueryFilterInfo(&self, out: *mut FILTER_INFO) -> Result<()> {
        let mut info = FILTER_INFO {
            pGraph: ManuallyDrop::new(self.inner.lock().unwrap().graph.as_deref().cloned()),
            ..Default::default()
        };
        name(&mut info.achName, "OpenMix Virtual Camera");
        put(out, info)
    }
    fn JoinFilterGraph(&self, g: Ref<IFilterGraph>, _: &PCWSTR) -> Result<()> {
        // SAFETY: The graph keeps its own reference alive while joined. Hold a
        // non-owning interface under the same lock used by QueryFilterInfo.
        self.inner.lock().unwrap().graph = g
            .as_ref()
            .map(|graph| unsafe { ManuallyDrop::new(IFilterGraph::from_raw(graph.as_raw())) });
        Ok(())
    }
    fn QueryVendorInfo(&self) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}
fn put<T>(out: *mut T, value: T) -> Result<()> {
    if out.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: Internal COM entry points pass their ABI-defined writable out parameters.
    unsafe { out.write_unaligned(value) }
    Ok(())
}
fn alloc<T>(value: T) -> Result<*mut T> {
    // SAFETY: CoTaskMemAlloc returns storage suitable for these COM structures. Ownership transfers to the caller.
    unsafe {
        let p = CoTaskMemAlloc(size_of::<T>()).cast::<T>();
        if p.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        p.write(value);
        Ok(p)
    }
}
fn media() -> Result<AM_MEDIA_TYPE> {
    let mut info = VIDEOINFOHEADER {
        AvgTimePerFrame: PERIOD,
        ..Default::default()
    };
    info.bmiHeader.biSize = 40;
    info.bmiHeader.biWidth = WIDTH;
    info.bmiHeader.biHeight = HEIGHT;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biSizeImage = BYTES.unsigned_abs();
    Ok(AM_MEDIA_TYPE {
        majortype: MEDIATYPE_Video,
        subtype: MEDIASUBTYPE_RGB32,
        bFixedSizeSamples: TRUE,
        lSampleSize: BYTES.unsigned_abs(),
        formattype: FORMAT_VideoInfo,
        cbFormat: u32::try_from(size_of_val(&info)).unwrap(),
        pbFormat: alloc(info)?.cast(),
        ..Default::default()
    })
}
fn accepts(p: *const AM_MEDIA_TYPE) -> bool {
    // SAFETY: DirectShow callers provide a media type and a format block of cbFormat bytes.
    unsafe {
        let Some(mt) = p.as_ref() else { return false };
        if mt.majortype != MEDIATYPE_Video
            || mt.subtype != MEDIASUBTYPE_RGB32
            || mt.formattype != FORMAT_VideoInfo
            || mt.pbFormat.is_null()
            || (mt.cbFormat as usize) < size_of::<VIDEOINFOHEADER>()
        {
            return false;
        }
        let info = mt.pbFormat.cast::<VIDEOINFOHEADER>().read_unaligned();
        info.bmiHeader.biWidth == WIDTH
            && info.bmiHeader.biHeight == HEIGHT
            && info.bmiHeader.biBitCount == 32
            && info.bmiHeader.biCompression == 0
            && (info.AvgTimePerFrame == 0 || info.AvgTimePerFrame == PERIOD)
    }
}
impl IPin_Impl for Source_Impl {
    fn Connect(&self, peer: Ref<IPin>, requested: *const AM_MEDIA_TYPE) -> Result<()> {
        let peer = peer.ok()?;
        if !requested.is_null() && !accepts(requested) {
            return Err(VFW_E_TYPE_NOT_ACCEPTED.into());
        }
        if self.inner.lock().unwrap().peer.is_some() {
            return Err(VFW_E_ALREADY_CONNECTED.into());
        }
        let input: IMemInputPin = peer.cast()?;
        let mt = media()?;
        // SAFETY: Both pins and the complete media type live through negotiation. The temporary format is owned here.
        unsafe {
            let result = peer.ReceiveConnection(&self.to_interface::<IPin>(), &raw const mt);
            CoTaskMemFree(Some(mt.pbFormat.cast()));
            result?;
            let negotiated = (|| -> Result<IMemAllocator> {
                let allocator: IMemAllocator = input.GetAllocator().or_else(|_| {
                    CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)
                })?;
                let req = ALLOCATOR_PROPERTIES {
                    cBuffers: 3,
                    cbBuffer: BYTES,
                    cbAlign: 1,
                    cbPrefix: 0,
                };
                let actual = allocator.SetProperties(&raw const req)?;
                if actual.cbBuffer < BYTES {
                    return Err(E_FAIL.into());
                }
                input.NotifyAllocator(&allocator, false)?;
                Ok(allocator)
            })();
            let allocator = negotiated.inspect_err(|_| {
                let _ = peer.Disconnect();
            })?;
            let mut s = self.inner.lock().unwrap();
            s.peer = Some(peer.clone());
            s.connection = Some(Connection { input, allocator });
        }
        Ok(())
    }
    fn ReceiveConnection(&self, _: Ref<IPin>, _: *const AM_MEDIA_TYPE) -> Result<()> {
        Err(VFW_E_INVALID_DIRECTION.into())
    }
    fn Disconnect(&self) -> Result<()> {
        self.Stop()?;
        let mut inner = self.inner.lock().unwrap();
        inner.connection = None;
        inner.peer = None;
        Ok(())
    }
    fn ConnectedTo(&self) -> Result<IPin> {
        self.inner
            .lock()
            .unwrap()
            .peer
            .clone()
            .ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }
    fn ConnectionMediaType(&self, out: *mut AM_MEDIA_TYPE) -> Result<()> {
        self.ConnectedTo()?;
        put(out, media()?)
    }
    fn QueryPinInfo(&self, out: *mut PIN_INFO) -> Result<()> {
        let mut info = PIN_INFO {
            pFilter: ManuallyDrop::new(Some(self.to_interface())),
            dir: PINDIR_OUTPUT,
            ..Default::default()
        };
        name(&mut info.achName, "Capture");
        put(out, info)
    }
    fn QueryDirection(&self) -> Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }
    fn QueryId(&self) -> Result<PWSTR> {
        Ok(PWSTR(
            alloc([67u16, 97, 112, 116, 117, 114, 101, 0])?.cast(),
        ))
    }
    fn QueryAccept(&self, p: *const AM_MEDIA_TYPE) -> HRESULT {
        if accepts(p) { S_OK } else { S_FALSE }
    }
    fn EnumMediaTypes(&self) -> Result<IEnumMediaTypes> {
        Ok(Types {
            _lease: Lease::new(),
            used: AtomicBool::new(false),
        }
        .into())
    }
    fn QueryInternalConnections(&self, _: OutRef<IPin>, _: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EndOfStream(&self) -> Result<()> {
        Ok(())
    }
    fn BeginFlush(&self) -> Result<()> {
        Ok(())
    }
    fn EndFlush(&self) -> Result<()> {
        Ok(())
    }
    fn NewSegment(&self, _: i64, _: i64, _: f64) -> Result<()> {
        Ok(())
    }
}
#[implement(IEnumPins)]
struct Pins {
    _lease: Lease,
    pin: IPin,
    used: AtomicBool,
}
#[implement(IEnumMediaTypes)]
struct Types {
    _lease: Lease,
    used: AtomicBool,
}
fn next<T>(
    used: &AtomicBool,
    n: u32,
    out: *mut T,
    count: *mut u32,
    item: impl FnOnce() -> Result<T>,
) -> HRESULT {
    if out.is_null() || (count.is_null() && n != 1) {
        return E_POINTER;
    }
    let _ = put(count, 0);
    if n == 0 {
        return S_OK;
    }
    if used.swap(true, SeqCst) {
        return S_FALSE;
    }
    if let Err(e) = item().and_then(|v| put(out, v)) {
        return e.code();
    }
    let _ = put(count, 1);
    if n == 1 { S_OK } else { S_FALSE }
}
fn skip(used: &AtomicBool, n: u32) -> Result<()> {
    if n == 0 || (!used.swap(true, SeqCst) && n == 1) {
        Ok(())
    } else {
        Err(Error::from_hresult(S_FALSE))
    }
}
impl IEnumPins_Impl for Pins_Impl {
    fn Next(&self, n: u32, out: *mut Option<IPin>, count: *mut u32) -> HRESULT {
        next(&self.used, n, out, count, || Ok(Some(self.pin.clone())))
    }
    fn Skip(&self, n: u32) -> Result<()> {
        skip(&self.used, n)
    }
    fn Reset(&self) -> Result<()> {
        self.used.store(false, SeqCst);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumPins> {
        Ok(Pins {
            _lease: Lease::new(),
            pin: self.pin.clone(),
            used: AtomicBool::new(self.used.load(SeqCst)),
        }
        .into())
    }
}
impl IEnumMediaTypes_Impl for Types_Impl {
    fn Next(&self, n: u32, out: *mut *mut AM_MEDIA_TYPE, count: *mut u32) -> HRESULT {
        next(&self.used, n, out, count, || alloc(media()?))
    }
    fn Skip(&self, n: u32) -> Result<()> {
        skip(&self.used, n)
    }
    fn Reset(&self) -> Result<()> {
        self.used.store(false, SeqCst);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumMediaTypes> {
        Ok(Types {
            _lease: Lease::new(),
            used: AtomicBool::new(self.used.load(SeqCst)),
        }
        .into())
    }
}
impl IAMStreamConfig_Impl for Source_Impl {
    fn SetFormat(&self, p: *const AM_MEDIA_TYPE) -> Result<()> {
        if p.is_null() || accepts(p) {
            Ok(())
        } else {
            Err(VFW_E_TYPE_NOT_ACCEPTED.into())
        }
    }
    fn GetFormat(&self) -> Result<*mut AM_MEDIA_TYPE> {
        alloc(media()?)
    }
    fn GetNumberOfCapabilities(&self, n: *mut i32, size: *mut i32) -> Result<()> {
        put(n, 1)?;
        put(
            size,
            i32::try_from(size_of::<VIDEO_STREAM_CONFIG_CAPS>()).unwrap(),
        )
    }
    fn GetStreamCaps(&self, index: i32, out: *mut *mut AM_MEDIA_TYPE, buf: *mut u8) -> Result<()> {
        if index != 0 {
            return Err(Error::from_hresult(S_FALSE));
        }
        let size = SIZE {
            cx: WIDTH,
            cy: HEIGHT,
        };
        let caps = VIDEO_STREAM_CONFIG_CAPS {
            guid: FORMAT_VideoInfo,
            InputSize: size,
            MinCroppingSize: size,
            MaxCroppingSize: size,
            MinOutputSize: size,
            MaxOutputSize: size,
            MinFrameInterval: PERIOD,
            MaxFrameInterval: PERIOD,
            MinBitsPerSecond: BYTES * 240,
            MaxBitsPerSecond: BYTES * 240,
            ..Default::default()
        };
        put(buf.cast(), caps)?;
        put(out, self.GetFormat()?)
    }
}
impl IKsPropertySet_Impl for Source_Impl {
    fn Set(
        &self,
        _: *const GUID,
        _: u32,
        _: *const c_void,
        _: u32,
        _: *const c_void,
        _: u32,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Get(
        &self,
        set: *const GUID,
        id: u32,
        _: *const c_void,
        _: u32,
        out: *mut c_void,
        size: u32,
        returned: *mut u32,
    ) -> Result<()> {
        self.QuerySupported(set, id)?;
        let _ = put(returned, 16);
        if out.is_null() && !returned.is_null() {
            return Ok(());
        }
        if size < 16 {
            return Err(E_INVALIDARG.into());
        }
        put(out.cast(), PIN_CATEGORY_CAPTURE)
    }
    fn QuerySupported(&self, set: *const GUID, id: u32) -> Result<u32> {
        // SAFETY: A non-null COM property set argument points to a GUID.
        if !set.is_null() && unsafe { set.read() } == AMPROPSETID_Pin && id == 0 {
            Ok(1)
        } else {
            Err(E_NOTIMPL.into())
        }
    }
}
impl IQualityControl_Impl for Source_Impl {
    fn Notify(&self, _: Ref<IBaseFilter>, _: &Quality) -> Result<()> {
        Ok(())
    }
    fn SetSink(&self, _: Ref<IQualityControl>) -> Result<()> {
        Ok(())
    }
}
fn stream(conn: &Connection, stop: &AtomicBool) {
    let reader = VirtualCameraShmReader::new().ok();
    let mut data = vec![];
    let mut bgra = vec![];
    let mut start = 0;
    let mut next = Instant::now();
    // SAFETY: Streaming thread owns its apartment and each sample until Receive returns.
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        while !stop.load(SeqCst) {
            let end = start + PERIOD;
            let mut sample = None;
            if conn
                .allocator
                .GetBuffer(&raw mut sample, None, None, 0)
                .is_err()
            {
                break;
            }
            let Some(sample) = sample else { break };
            let Ok(p) = sample.GetPointer() else { break };
            if sample.GetSize() < BYTES || p.is_null() {
                break;
            }
            let dst = std::slice::from_raw_parts_mut(p, BYTES as usize);
            render(reader.as_ref(), &mut data, &mut bgra, dst);
            if sample
                .SetTime(Some(&raw const start), Some(&raw const end))
                .is_err()
                || sample.SetSyncPoint(true).is_err()
                || sample.SetActualDataLength(BYTES).is_err()
                || conn.input.Receive(&sample).is_err()
            {
                break;
            }
            start = end;
            next += Duration::from_nanos(33_333_333);
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
        if initialized {
            CoUninitialize();
        }
    }
}
fn render(
    reader: Option<&VirtualCameraShmReader>,
    data: &mut Vec<u8>,
    bgra: &mut Vec<u8>,
    dst: &mut [u8],
) {
    if let Some((_, info)) = reader.and_then(|r| r.read_latest(data)) {
        let width = info.width as usize;
        let height = info.height as usize;
        let pixels = match info.pixel_format {
            CameraFormat::Bgra8 => data,
            CameraFormat::Nv12 => {
                if convert(
                    data,
                    info.width,
                    info.height,
                    openmix_video::PixelFormat::Nv12,
                    CameraFormat::Bgra8,
                    bgra,
                )
                .is_err()
                {
                    return;
                }
                bgra
            }
            CameraFormat::Rgb24 => {
                bgra.clear();
                for &[red, green, blue] in data.as_chunks::<3>().0 {
                    bgra.extend_from_slice(&[blue, green, red, 255]);
                }
                bgra
            }
            CameraFormat::Yuy2 => {
                bgra.clear();
                for &[first, cb, second, cr] in data.as_chunks::<4>().0 {
                    let u = i32::from(cb) - 128;
                    let v = i32::from(cr) - 128;
                    for luma in [first, second] {
                        let y = 298 * (i32::from(luma) - 16);
                        let [red, green, blue] = [y + 459 * v, y - 55 * u - 136 * v, y + 541 * u]
                            .map(|c| u8::try_from(((c + 128) >> 8).clamp(0, 255)).unwrap());
                        bgra.extend_from_slice(&[blue, green, red, 255]);
                    }
                }
                bgra
            }
        };
        for (y, row) in dst.as_chunks_mut::<5120>().0.iter_mut().rev().enumerate() {
            let base = y * height / 720 * width;
            if width == 1280 {
                row.copy_from_slice(&pixels[base * 4..base * 4 + 5120]);
                continue;
            }
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let offset = (base + x * width / 1280) * 4;
                pixel.copy_from_slice(&pixels[offset..offset + 4]);
            }
        }
    } else {
        standby(dst);
    }
}
fn standby(dst: &mut [u8]) {
    for p in dst.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&[36, 25, 18, 255]);
    }
    // Seven original 5x7 glyphs on a dark studio background.
    let glyphs = [
        [14, 17, 17, 17, 17, 17, 14],
        [30, 17, 17, 30, 16, 16, 16],
        [31, 16, 16, 30, 16, 16, 31],
        [17, 25, 25, 21, 19, 19, 17],
        [17, 27, 21, 21, 17, 17, 17],
        [31, 4, 4, 4, 4, 4, 31],
        [17, 17, 10, 4, 10, 17, 17],
    ];
    for (i, glyph) in glyphs.iter().enumerate() {
        for (y, bits) in glyph.iter().enumerate() {
            for x in 0..5 {
                if bits & (16 >> x) != 0 {
                    for v in 0..12 {
                        let index = ((401 - y * 12 - v) * 1280 + 394 + i * 72 + x * 12) * 4;
                        for p in dst[index..index + 48].as_chunks_mut::<4>().0 {
                            p.copy_from_slice(if i < 4 {
                                &[248, 245, 242, 255]
                            } else {
                                &[198, 222, 65, 255]
                            });
                        }
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn factory_pin_and_format() -> Result<()> {
        let mut raw = ptr::null_mut();
        DllGetClassObject(&CLASS, &IClassFactory::IID, &raw mut raw).ok()?;
        // SAFETY: The successful factory call transfers one interface reference. All returned
        // COM allocations are released by their owning wrappers or CoTaskMemFree below.
        unsafe {
            let factory = IClassFactory::from_raw(raw);
            let filter: IBaseFilter = factory.CreateInstance(None)?;
            assert_eq!(filter.GetClassID()?, CLASS);
            let pins = filter.EnumPins()?;
            let mut slot = [None];
            pins.Next(&mut slot, None).ok()?;
            let pin = slot[0].as_ref().unwrap();
            assert_eq!(pin.QueryDirection()?, PINDIR_OUTPUT);
            let config = pin.cast::<IAMStreamConfig>()?;
            let mt = config.GetFormat()?;
            assert!(accepts(mt));
            config.SetFormat(mt)?;
            CoTaskMemFree(Some((*mt).pbFormat.cast()));
            CoTaskMemFree(Some(mt.cast()));
            let _ = pin.cast::<IKsPropertySet>()?;
            let _ = pin.cast::<IQualityControl>()?;
            assert_eq!(DllCanUnloadNow(), S_FALSE);
        }
        Ok(())
    }
    #[test]
    fn live_then_standby() {
        use openmix_video::vcam::shm::{CameraFrameInfo, VirtualCameraShmWriter};
        let name = format!("_COM_test_{}", std::process::id());
        let mut writer = VirtualCameraShmWriter::named(&name).unwrap();
        let reader = VirtualCameraShmReader::named(&name).unwrap();
        let info = CameraFrameInfo {
            width: 2,
            height: 2,
            fps_num: 30,
            fps_den: 1,
            pixel_format: CameraFormat::Bgra8,
        };
        writer.write(info, &[3, 7, 11, 255].repeat(4)).unwrap();
        let mut dst = vec![0; BYTES as usize];
        let mut raw = vec![];
        let mut pixels = vec![];
        render(Some(&reader), &mut raw, &mut pixels, &mut dst);
        assert_eq!(&dst[..4], &[3, 7, 11, 255]);
        drop(writer);
        render(Some(&reader), &mut raw, &mut pixels, &mut dst);
        assert_ne!(&dst[..4], &[3, 7, 11, 255]);
    }
}
