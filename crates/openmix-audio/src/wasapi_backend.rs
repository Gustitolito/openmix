//! Native event-driven WASAPI render and desktop loopback capture.

#![allow(unsafe_code)]

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient,
    IAudioClient, IAudioClient3, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::core::{GUID, Interface, PCWSTR, implement, w};

use super::{AudioBackend, BlockAdapter};
use crate::{AudioEngineConfig, AudioError, AudioGraph, AudioInputProducer};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WasapiMode {
    #[default]
    Shared,
    Exclusive,
}

#[derive(Debug, Default)]
struct Status {
    hardware: AtomicBool,
    shared_fallback: AtomicBool,
}

#[derive(Debug)]
pub struct WasapiBackend {
    config: AudioEngineConfig,
    mode: WasapiMode,
    endpoint: Option<String>,
    pending: Option<AudioGraph>,
    thread: Option<JoinHandle<AudioGraph>>,
    stop: Arc<AtomicBool>,
    status: Arc<Status>,
}

impl WasapiBackend {
    #[must_use]
    pub fn new(config: AudioEngineConfig) -> Self {
        Self {
            config,
            mode: WasapiMode::Shared,
            endpoint: None,
            pending: None,
            thread: None,
            stop: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Status::default()),
        }
    }
    #[must_use]
    pub fn with_mode(mut self, mode: WasapiMode) -> Self {
        self.mode = mode;
        self
    }
    #[must_use]
    pub fn with_endpoint(mut self, id: impl Into<String>) -> Self {
        self.endpoint = Some(id.into());
        self
    }
    #[must_use]
    pub fn is_using_device(&self) -> bool {
        self.status.hardware.load(Ordering::Acquire)
    }
    #[must_use]
    pub fn exclusive_fell_back_to_shared(&self) -> bool {
        self.status.shared_fallback.load(Ordering::Acquire)
    }
}

impl AudioBackend for WasapiBackend {
    fn name(&self) -> &'static str {
        "WASAPI"
    }
    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn block_size(&self) -> usize {
        self.config.block_size
    }
    fn start(&mut self, graph: AudioGraph) -> Result<(), AudioError> {
        if self.thread.is_some() {
            return Err(AudioError::InvalidBackendState("WASAPI is running"));
        }
        self.pending = Some(graph);
        self.stop.store(false, Ordering::Release);
        let stop = self.stop.clone();
        let status = self.status.clone();
        let endpoint = self.endpoint.clone();
        let mode = self.mode;
        let (tx, rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("openmix-wasapi".into())
            .spawn(move || {
                let graph = rx.recv().expect("graph handoff");
                render_loop(graph, mode, endpoint.as_deref(), &stop, &status)
            })
            .map_err(|e| AudioError::BackendUnavailable(e.to_string()))?;
        if let Some(graph) = self.pending.take()
            && let Err(e) = tx.send(graph)
        {
            self.pending = Some(e.0);
            return Err(AudioError::InvalidBackendState("WASAPI handoff failed"));
        }
        self.thread = Some(thread);
        Ok(())
    }
    fn stop(&mut self) -> Result<AudioGraph, AudioError> {
        if let Some(thread) = self.thread.take() {
            self.stop.store(true, Ordering::Release);
            thread.thread().unpark();
            return thread
                .join()
                .map_err(|_| AudioError::InvalidBackendState("WASAPI thread terminated"));
        }
        self.pending
            .take()
            .ok_or(AudioError::InvalidBackendState("WASAPI is stopped"))
    }
}

impl Drop for WasapiBackend {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.stop();
        }
    }
}

pub(crate) struct Com;

impl Com {
    pub(crate) fn init() -> windows::core::Result<Self> {
        // SAFETY: All endpoint and stream objects stay on this COM-initialized thread.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: This balances successful COM initialization on the same worker thread.
        unsafe {
            CoUninitialize();
        }
    }
}

struct Event(HANDLE);

impl Event {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: Independent, nonsignaled auto-reset event with default security.
        unsafe { CreateEventW(None, false, false, None).map(Self) }
    }
    fn wait(&self, ms: u32) -> windows::core::Result<bool> {
        // SAFETY: This instance owns the valid event until Drop.
        match unsafe { WaitForSingleObject(self.0, ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(windows::core::Error::from_win32()),
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: This guard owns the valid event handle created by CreateEventW.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct ProAudio(HANDLE);

impl ProAudio {
    fn enter() -> Option<Self> {
        // SAFETY: Register this thread with MMCSS and keep the registration handle.
        unsafe {
            AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0)
                .ok()
                .map(Self)
        }
    }
}

impl Drop for ProAudio {
    fn drop(&mut self) {
        // SAFETY: The handle belongs to this worker's active MMCSS registration.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

struct Started(IAudioClient);

impl Started {
    fn new(client: &IAudioClient) -> windows::core::Result<Self> {
        // SAFETY: Every caller has initialized the client and set its event.
        unsafe {
            client.Start()?;
        }
        Ok(Self(client.clone()))
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: This guard retains the initialized client after Start succeeds.
        let _ = unsafe { self.0.Stop() };
    }
}

#[implement(windows::Win32::Media::Audio::IMMNotificationClient)]
struct DeviceNotifications(Arc<AtomicBool>);

impl windows::Win32::Media::Audio::IMMNotificationClient_Impl for DeviceNotifications {
    fn OnDeviceStateChanged(
        &self,
        _: &PCWSTR,
        _: windows::Win32::Media::Audio::DEVICE_STATE,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(
        &self,
        flow: windows::Win32::Media::Audio::EDataFlow,
        role: windows::Win32::Media::Audio::ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            self.0.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(
        &self,
        _: &PCWSTR,
        _: &windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

struct NotificationSubscription {
    devices: IMMDeviceEnumerator,
    listener: windows::Win32::Media::Audio::IMMNotificationClient,
}

impl NotificationSubscription {
    fn new(changed: Arc<AtomicBool>) -> windows::core::Result<Self> {
        let listener = DeviceNotifications(changed).into();
        // SAFETY: Register and hold the listener for the lifespan of the COM worker.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            devices.RegisterEndpointNotificationCallback(&listener)?;
            Ok(Self { devices, listener })
        }
    }
}

impl Drop for NotificationSubscription {
    fn drop(&mut self) {
        // SAFETY: Both interfaces are valid and this thread retains its COM guard.
        let _ = unsafe {
            self.devices
                .UnregisterEndpointNotificationCallback(&self.listener)
        };
    }
}

pub(crate) fn device(id: Option<&str>) -> windows::core::Result<IMMDevice> {
    readiness_endpoint(id, true)
}

pub(crate) fn readiness_capture(id: &str, loopback: bool) -> openmix_core::preflight::CheckCode {
    use openmix_core::preflight::CheckCode as C;
    let Ok(_com) = Com::init() else {
        return C::DeviceUnknown;
    };
    let endpoint = (!id.is_empty() && id != "default").then_some(id);
    match readiness_endpoint(endpoint, loopback).and_then(|device| {
        // windows 0.54 projects the HRESULT return as DEVICE_STATE and the
        // documented output parameter as a pointer to its underlying DWORD.
        let mut state = 0;
        // SAFETY: COM is held, the endpoint is owned and the out pointer is valid.
        let status = unsafe { device.GetState(&raw mut state) };
        windows::core::HRESULT(status.0.cast_signed()).ok()?;
        Ok(windows::Win32::Media::Audio::DEVICE_STATE(state))
    }) {
        Ok(state) if state == windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE => C::DevicePresent,
        Ok(_) => C::DeviceMissing,
        Err(error) => match error.code().0.cast_unsigned() {
            0x8007_0490 => C::DeviceMissing,          // ERROR_NOT_FOUND
            0x8007_0005 => C::DevicePermissionDenied, // E_ACCESSDENIED
            0x8889_000A => C::DeviceBusy,             // AUDCLNT_E_DEVICE_IN_USE
            _ => C::DeviceUnknown,
        },
    }
}

fn readiness_endpoint(id: Option<&str>, loopback: bool) -> windows::core::Result<IMMDevice> {
    // SAFETY: The caller holds a COM guard and the optional endpoint string is NUL-terminated.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        if let Some(id) = id {
            let id: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            devices.GetDevice(PCWSTR(id.as_ptr()))
        } else {
            let flow = if loopback {
                eRender
            } else {
                windows::Win32::Media::Audio::eCapture
            };
            devices.GetDefaultAudioEndpoint(flow, eConsole)
        }
    }
}

fn pcm_format(rate: u32, channels: u16, bits: u16, tag: u16) -> WAVEFORMATEX {
    let align = channels * (bits / 8);
    WAVEFORMATEX {
        wFormatTag: tag,
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * u32::from(align),
        nBlockAlign: align,
        wBitsPerSample: bits,
        cbSize: 0,
    }
}

#[derive(Clone, Copy)]
enum Format {
    Float,
    Pcm16,
    Pcm24,
}

impl Format {
    fn wave(self, rate: u32) -> WAVEFORMATEXTENSIBLE {
        let (bits, valid, tag, sub) = match self {
            Self::Float => (32, 32, 3, 3),
            Self::Pcm16 => (16, 16, 1, 1),
            Self::Pcm24 => (32, 24, 0xfffe, 1),
        };
        let mut format = pcm_format(rate, 2, bits, tag);
        if matches!(self, Self::Pcm24) {
            format.cbSize = 22;
        }
        WAVEFORMATEXTENSIBLE {
            Format: format,
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: valid,
            },
            dwChannelMask: 3,
            SubFormat: GUID::from_values(sub, 0, 0x0010, [0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]),
        }
    }

    #[allow(clippy::cast_ptr_alignment)]
    fn write(self, adapter: &mut BlockAdapter, raw: *mut u8, len: usize) {
        // SAFETY: The only caller passes a WASAPI buffer for len samples in this
        // negotiated PCM format. The slices do not outlive ReleaseBuffer.
        unsafe {
            if raw.is_null() {
                return;
            }
            // The render client's contents are unspecified until the application fills them.
            std::ptr::write_bytes(
                raw,
                0,
                len * if matches!(self, Self::Pcm16) { 2 } else { 4 },
            );
            match self {
                Self::Float => adapter.render_interleaved(
                    std::slice::from_raw_parts_mut(raw.cast::<f32>(), len),
                    2,
                    |x| x,
                ),
                Self::Pcm16 => adapter.render_interleaved(
                    std::slice::from_raw_parts_mut(raw.cast::<i16>(), len),
                    2,
                    |x| (x.clamp(-1.0, 1.0) * 32768.0).round() as i16,
                ),
                Self::Pcm24 => adapter.render_interleaved(
                    std::slice::from_raw_parts_mut(raw.cast::<i32>(), len),
                    2,
                    |x| ((x.clamp(-1.0, 1.0) * 8_388_608.0).round() as i32).min(8_388_607) << 8,
                ),
            }
        }
    }
}

fn open_exclusive(device: &IMMDevice, rate: u32) -> windows::core::Result<(IAudioClient, Format)> {
    let mut last = windows::core::Error::from_win32();
    for format in [Format::Float, Format::Pcm24, Format::Pcm16] {
        let wave = format.wave(rate);
        // SAFETY: The format is fully initialized and its extension is contiguous.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mut minimum = 0;
            client.GetDevicePeriod(None, Some(&raw mut minimum))?;
            match client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                minimum,
                minimum,
                std::ptr::addr_of!(wave.Format),
                None,
            ) {
                Ok(()) => return Ok((client, format)),
                Err(e) => last = e,
            }
        }
    }
    Err(last)
}

fn open_shared(device: &IMMDevice, rate: u32, block: usize) -> windows::core::Result<IAudioClient> {
    let wave = pcm_format(rate, 2, 32, 3);
    // SAFETY: Device is valid on this COM thread and wave is a complete IEEE float format.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        if let Ok(low_latency) = client.cast::<IAudioClient3>() {
            let (mut default, mut fundamental, mut minimum, mut maximum) = (0, 0, 0, 0);
            if low_latency
                .GetSharedModeEnginePeriod(
                    &raw const wave,
                    &raw mut default,
                    &raw mut fundamental,
                    &raw mut minimum,
                    &raw mut maximum,
                )
                .is_ok()
                && fundamental != 0
                && minimum <= maximum
            {
                let period = ((block as u32).clamp(minimum, maximum) / fundamental * fundamental)
                    .max(minimum);
                if low_latency
                    .InitializeSharedAudioStream(
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        period,
                        &raw const wave,
                        None,
                    )
                    .is_ok()
                {
                    return Ok(client);
                }
            }
        }
        // A failed low-latency initialization can leave the first client unusable.
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &raw const wave,
            None,
        )?;
        Ok(client)
    }
}

fn pump_render(
    client: &IAudioClient,
    format: Format,
    exclusive: bool,
    adapter: &mut BlockAdapter,
    stop: &AtomicBool,
    status: &Status,
    changed: &AtomicBool,
) -> windows::core::Result<()> {
    let event = Event::new()?;
    // SAFETY: The initialized client and event are retained throughout the stream.
    let (render, capacity) = unsafe {
        client.SetEventHandle(event.0)?;
        (
            client.GetService::<IAudioRenderClient>()?,
            client.GetBufferSize()?,
        )
    };
    adapter.update_latency(capacity as usize);
    let _priority = ProAudio::enter();
    // SAFETY: Prime the whole available buffer as silence before starting.
    unsafe {
        render.GetBuffer(capacity)?;
        render.ReleaseBuffer(capacity, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
    }
    let _started = Started::new(client)?;
    status.hardware.store(true, Ordering::Release);
    while !stop.load(Ordering::Acquire) && !changed.load(Ordering::Acquire) {
        if !event.wait(50)? {
            // Querying padding on timeouts detects invalidation even without callbacks.
            // SAFETY: The initialized client is still owned by this COM worker.
            let _ = unsafe { client.GetCurrentPadding()? };
            continue;
        }
        // SAFETY: Use and release exactly the available frames for this event.
        unsafe {
            let padding = if exclusive {
                0
            } else {
                client.GetCurrentPadding()?
            };
            let frames = capacity.saturating_sub(padding);
            adapter.update_latency(if exclusive { capacity } else { padding } as usize);
            if frames != 0 {
                let ptr = render.GetBuffer(frames)?;
                format.write(adapter, ptr, frames as usize * 2);
                render.ReleaseBuffer(frames, 0)?;
            }
        }
    }
    Ok(())
}

fn render_loop(
    graph: AudioGraph,
    mode: WasapiMode,
    endpoint: Option<&str>,
    stop: &AtomicBool,
    status: &Status,
) -> AudioGraph {
    let rate = graph.sample_rate();
    let block = graph.block_size();
    let mut out = vec![0.0; block * 2];
    let com = Com::init().ok();
    let changed = Arc::new(AtomicBool::new(false));
    let _notifications = if com.is_some() && endpoint.is_none() {
        NotificationSubscription::new(changed.clone()).ok()
    } else {
        None
    };
    let mut adapter = BlockAdapter::new(graph);
    let mut backoff = Duration::from_millis(250);
    while !stop.load(Ordering::Acquire) {
        changed.store(false, Ordering::Release);
        if com.is_some()
            && let Ok(device) = device(endpoint)
        {
            let exclusive = (mode == WasapiMode::Exclusive)
                .then(|| open_exclusive(&device, rate))
                .and_then(Result::ok);
            let using_exclusive = exclusive.is_some();
            status.shared_fallback.store(
                mode == WasapiMode::Exclusive && !using_exclusive,
                Ordering::Release,
            );
            let stream = exclusive.map_or_else(
                || open_shared(&device, rate, block).map(|client| (client, Format::Float)),
                Ok,
            );
            if let Ok((client, format)) = stream {
                let _ = pump_render(
                    &client,
                    format,
                    using_exclusive,
                    &mut adapter,
                    stop,
                    status,
                    &changed,
                );
                if status.hardware.swap(false, Ordering::AcqRel) {
                    if !stop.load(Ordering::Acquire) {
                        adapter.output_xrun();
                    }
                    backoff = Duration::from_millis(250);
                }
            }
        }
        if changed.load(Ordering::Acquire) {
            continue;
        }
        adapter.update_latency(0);
        let epoch = Instant::now();
        let mut blocks = 0;
        while !stop.load(Ordering::Acquire) && epoch.elapsed() < backoff {
            adapter.render_interleaved(&mut out, 2, |x| x);
            blocks += 1;
            let next = epoch + Duration::from_secs_f64((blocks * block) as f64 / f64::from(rate));
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
        backoff = (backoff * 2).min(Duration::from_secs(2));
    }
    adapter.into_graph()
}

#[derive(Debug)]
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Event-driven desktop capture. An unavailable endpoint supplies clocked silence.
#[derive(Debug)]
pub struct WasapiLoopbackSource(Worker);

impl WasapiLoopbackSource {
    pub fn start(
        mut producer: AudioInputProducer,
        endpoint: Option<String>,
    ) -> Result<Self, AudioError> {
        if producer.channels() > 2 {
            return Err(AudioError::InvalidParameter {
                field: "channels",
                detail: "loopback requires mono or stereo".into(),
            });
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("openmix-wasapi-loopback".into())
            .spawn(move || {
                loopback_loop(&mut producer, endpoint.as_deref(), &thread_stop);
            })
            .map_err(|e| AudioError::BackendUnavailable(e.to_string()))?;
        Ok(Self(Worker {
            stop,
            thread: Some(thread),
        }))
    }

    pub fn stop(&mut self) {
        self.0.stop();
    }
}

fn loopback_loop(producer: &mut AudioInputProducer, endpoint: Option<&str>, stop: &AtomicBool) {
    let com = Com::init().ok();
    let mut backoff = Duration::from_millis(250);
    while !stop.load(Ordering::Acquire) {
        if com.is_some() && pump_loopback(producer, endpoint, stop).is_ok() {
            break;
        }
        let start = Instant::now();
        let mut paced = start;
        while !stop.load(Ordering::Acquire) && start.elapsed() < backoff {
            thread::park_timeout(Duration::from_millis(20));
            silence(producer, &mut paced);
        }
        backoff = (backoff * 2).min(Duration::from_secs(2));
    }
}

fn pump_loopback(
    producer: &mut AudioInputProducer,
    endpoint: Option<&str>,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    let device = device(endpoint)?;
    // SAFETY: COM is initialized and device is a live render endpoint.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
    pump_capture(producer, stop, client, || true)
}
#[allow(clippy::cast_ptr_alignment)]
pub(crate) fn pump_capture(
    producer: &mut AudioInputProducer,
    stop: &AtomicBool,
    client: IAudioClient,
    mut alive: impl FnMut() -> bool,
) -> windows::core::Result<()> {
    let channels = usize::from(producer.channels());
    let format = pcm_format(
        producer.sample_rate(),
        u16::from(producer.channels()),
        32,
        3,
    );
    let event = Event::new()?;
    // SAFETY: The complete PCM format and event are valid for the initialized stream.
    let (client, capture) = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            0,
            0,
            &raw const format,
            None,
        )?;
        client.SetEventHandle(event.0)?;
        let capture = client.GetService::<IAudioCaptureClient>()?;
        (client, capture)
    };
    let _priority = ProAudio::enter();
    let _started = Started::new(&client)?;
    let mut paced = Instant::now();
    while !stop.load(Ordering::Acquire) && alive() {
        let _ = event.wait(20)?;
        let mut received = false;
        // SAFETY: A packet is read only when available, and each successful GetBuffer
        // is paired with ReleaseBuffer before the next packet or thread exit.
        unsafe {
            while capture.GetNextPacketSize()? != 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                capture.GetBuffer(&raw mut data, &raw mut frames, &raw mut flags, None, None)?;
                if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    zeros(producer, frames as usize);
                } else {
                    producer.push_interleaved(std::slice::from_raw_parts(
                        data.cast::<f32>(),
                        frames as usize * channels,
                    ));
                }
                capture.ReleaseBuffer(frames)?;
                received = true;
            }
        }
        if received {
            paced = Instant::now();
        } else if paced.elapsed() >= Duration::from_millis(20) {
            silence(producer, &mut paced);
        }
    }
    Ok(())
}

fn zeros(producer: &mut AudioInputProducer, frames: usize) {
    let data = [0.0; 512];
    let channels = usize::from(producer.channels());
    let mut remaining = frames;
    while remaining != 0 {
        let n = remaining.min(data.len() / channels);
        if producer.push_interleaved(&data[..n * channels]) != n {
            break;
        }
        remaining -= n;
    }
}

fn silence(producer: &mut AudioInputProducer, paced: &mut Instant) {
    let rate = f64::from(producer.sample_rate());
    let frames = (paced.elapsed().as_secs_f64() * rate) as usize;
    *paced += Duration::from_secs_f64(frames as f64 / rate);
    zeros(producer, frames);
}

/// Independent endpoint for a Master, aux or Headphones PCM tap.
#[derive(Debug)]
pub struct WasapiTapOutput {
    engine: crate::AudioEngine,
    feeder: Worker,
}

impl WasapiTapOutput {
    pub fn start_bus(
        tap: crate::AudioBusConsumer,
        endpoint: impl Into<String>,
        mode: WasapiMode,
    ) -> Result<Self, AudioError> {
        Self::start(tap, endpoint.into(), mode)
    }

    pub fn start_headphones(
        tap: crate::AudioHeadphonesConsumer,
        endpoint: impl Into<String>,
        mode: WasapiMode,
    ) -> Result<Self, AudioError> {
        Self::start(tap.0, endpoint.into(), mode)
    }

    fn start(
        mut tap: crate::AudioBusConsumer,
        endpoint: String,
        mode: WasapiMode,
    ) -> Result<Self, AudioError> {
        let config = AudioEngineConfig {
            sample_rate: tap.sample_rate(),
            ..AudioEngineConfig::default()
        };
        let backend = WasapiBackend::new(config)
            .with_mode(mode)
            .with_endpoint(endpoint);
        let mut engine = crate::AudioEngine::new(config, Box::new(backend))?;
        let controller = engine.controller();
        let mut source = controller.attach_clocked_input_stream(
            openmix_core::InputId::new(),
            tap.sample_rate(),
            2,
        )?;
        controller.dispatch(crate::AudioCommand::SetDspChain {
            target: crate::AudioTarget::Bus(crate::AudioBusId::Master),
            rack: crate::AudioDspRackParams::default(),
        })?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("openmix-wasapi-bus".into())
            .spawn(move || {
                let mut pcm = [0.0; 1024];
                while !thread_stop.load(Ordering::Acquire) {
                    let frames = source.available_frames().min(pcm.len() / 2);
                    let read = tap.pop_stereo_interleaved(&mut pcm[..frames * 2]);
                    if read != 0 {
                        source.push_interleaved(&pcm[..read * 2]);
                    }
                    if read < frames || frames == 0 {
                        thread::park_timeout(Duration::from_millis(2));
                    }
                }
            })
            .map_err(|e| AudioError::BackendUnavailable(e.to_string()))?;
        let feeder = Worker {
            stop,
            thread: Some(thread),
        };
        engine.start()?;
        Ok(Self { engine, feeder })
    }

    pub fn stop(&mut self) -> Result<(), AudioError> {
        self.feeder.stop();
        self.engine.stop()
    }
}
