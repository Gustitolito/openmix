//! The only native plugin boundary. A plugin is trusted executable code.
#![warn(clippy::undocumented_unsafe_blocks)]
use crate::plugins::{
    Geometry, Input, PluginMetadata, Source,
    abi::{
        CAP_HARDWARE_SDI_SINK, CAP_HARDWARE_SDI_SOURCE, CAP_NETWORK_SINK, CAP_NETWORK_SOURCE,
        CAP_TALLY, OPENMIX_PLUGIN_ABI_VERSION, OpenMixAudioFrameC, OpenMixPluginVTable,
        OpenMixSinkConfigC, OpenMixVideoFrameC, PROTOCOL_CUSTOM, PROTOCOL_NDI, PROTOCOL_OMT,
        PROTOCOL_SDI, PROTOCOL_WEBRTC,
    },
    failure,
};
use crate::{
    AudioIngestStream, CompositorOutputFrame, DiscoveredNetworkSource, ExternalMediaPlugin,
    ExternalOutputConfig, FrameBufferPool, PixelFormat, VideoError, VideoSink, VideoSource,
};
use libloading::Library;
use openmix_core::{InputId, StreamProtocol};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    sync::Arc,
};

pub(super) fn matches_name(path: &Path) -> bool {
    let (prefix, suffix) = if cfg!(windows) {
        ("openmix_plugin_", ".dll")
    } else if cfg!(target_os = "macos") {
        ("libopenmix_plugin_", ".dylib")
    } else {
        ("libopenmix_plugin_", ".so")
    };
    matches_filename(path, prefix, suffix)
}

fn matches_filename(path: &Path, prefix: &str, suffix: &str) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(prefix))
        .and_then(|s| s.strip_suffix(suffix))
        .is_some_and(|s| !s.is_empty())
}

#[test]
fn identifies_native_plugin_names_for_all_platforms() {
    let patterns = [
        ("openmix_plugin_", ".dll"),
        ("libopenmix_plugin_", ".dylib"),
        ("libopenmix_plugin_", ".so"),
    ];
    for (prefix, suffix) in patterns {
        for (p, s) in patterns {
            let filename = format!("{p}sample{s}");
            if p == prefix && s == suffix {
                assert!(matches_filename(Path::new(&filename), prefix, suffix));
            } else {
                assert!(!matches_filename(Path::new(&filename), prefix, suffix));
            }
        }
        for filename in [
            format!("{prefix}{suffix}"),
            format!("{prefix}sample{suffix}.bak"),
        ] {
            assert!(!matches_filename(Path::new(&filename), prefix, suffix));
        }
    }
}
pub(super) fn checked_path(dir: &Path, path: &Path) -> Result<PathBuf, String> {
    let root = dir.canonicalize().map_err(|e| e.to_string())?;
    let file = path.canonicalize().map_err(|e| e.to_string())?;
    if !matches_name(path) || !file.starts_with(root) || !file.is_file() || !matches_name(&file) {
        return Err("invalid plugin path or link outside plugin directory".into());
    }
    Ok(file)
}
pub(super) fn validate_header(version: u32, size: u32) -> Result<(), String> {
    if version != OPENMIX_PLUGIN_ABI_VERSION {
        return Err(format!("unsupported ABI version {version}, expected 1"));
    }
    if (size as usize) < size_of::<OpenMixPluginVTable>() {
        return Err(format!("truncated vtable ({size} bytes)"));
    }
    Ok(())
}
#[derive(Debug)]
struct Handle(NonNull<c_void>);
// SAFETY: The SDK requires movable native contexts. Source and sink handles have exclusive owners.
unsafe impl Send for Handle {}
#[derive(Debug)]
struct Session {
    table: OpenMixPluginVTable,
    ctx: Handle,
    info: PluginMetadata,
    _library: Library,
}
// SAFETY: ABI v1 requires concurrent discovery and open calls on the shared plugin context.
unsafe impl Sync for Session {}
impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: Last Arc, no streams remain, and the library is still loaded.
        unsafe {
            (self.table.shutdown.unwrap())(self.ctx.0.as_ptr());
        }
    }
}
#[derive(Debug)]
struct Native(Arc<Session>);
unsafe fn string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: ABI strings are NUL-terminated and valid through the calling operation.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
pub(super) fn load(path: &Path) -> Result<Arc<dyn ExternalMediaPlugin>, String> {
    // SAFETY: The registry passes canonical files from trusted plugin directories.
    // The exported entry must return a static, aligned table with at least the two u32 header fields.
    let (library, ptr) = unsafe {
        let library = Library::new(path).map_err(|e| e.to_string())?;
        let entry = library
            .get::<unsafe extern "C" fn() -> *const OpenMixPluginVTable>(
                b"openmix_plugin_v1_entry\0",
            )
            .map_err(|e| e.to_string())?;
        let table = entry();
        (library, table)
    };
    if ptr.is_null() {
        return Err("null vtable".into());
    }
    // SAFETY: Read only the mandatory prefix before trusting the declared table size.
    let [version, size] = unsafe { ptr.cast::<[u32; 2]>().read() };
    validate_header(version, size)?;
    // SAFETY: The plugin declares a complete v1 table. Nullable function pointers use Option.
    let table = unsafe { ptr.read() };
    let get_info = table.get_info.ok_or("missing get_info")?;
    let init = table.init.ok_or("missing init")?;
    table.shutdown.ok_or("missing shutdown")?;
    // SAFETY: Validated ABI and required exports, metadata strings remain valid until unload.
    let info = unsafe {
        let raw = get_info();
        let protocol = match raw.protocol {
            PROTOCOL_NDI => StreamProtocol::Ndi,
            PROTOCOL_WEBRTC => StreamProtocol::WebRtc,
            PROTOCOL_SDI => StreamProtocol::Sdi,
            PROTOCOL_OMT => StreamProtocol::Omt,
            PROTOCOL_CUSTOM => StreamProtocol::Custom,
            _ => return Err("unsupported plugin protocol".into()),
        };
        PluginMetadata {
            id: string(raw.id),
            display_name: string(raw.display_name),
            version: string(raw.version),
            vendor: string(raw.vendor),
            license: string(raw.license),
            capabilities: raw.capabilities,
            protocol,
            builtin: false,
        }
    };
    if info.id.is_empty() {
        return Err("empty plugin id".into());
    }
    if info.capabilities & (CAP_NETWORK_SOURCE | CAP_HARDWARE_SDI_SOURCE) != 0
        && (table.open_source.is_none()
            || table.close_source.is_none()
            || table.poll_source_video.is_none())
    {
        return Err("incomplete source callbacks".into());
    }
    if info.capabilities & (CAP_NETWORK_SINK | CAP_HARDWARE_SDI_SINK) != 0
        && (table.open_sink.is_none()
            || table.close_sink.is_none()
            || table.push_sink_video.is_none())
    {
        return Err("incomplete sink callbacks".into());
    }
    if info.capabilities & CAP_TALLY != 0 && table.set_source_tally.is_none() {
        return Err("missing tally callback".into());
    }
    // SAFETY: ABI v1 reserves the host context and requires NULL.
    let ctx = Handle(NonNull::new(unsafe { init(ptr::null_mut()) }).ok_or("plugin init failed")?);
    Ok(Arc::new(Native(Arc::new(Session {
        table,
        ctx,
        info,
        _library: library,
    }))))
}
struct Discovery {
    protocol: StreamProtocol,
    sources: Vec<DiscoveredNetworkSource>,
}
unsafe extern "C" fn collect(name: *const c_char, url: *const c_char, user: *mut c_void) {
    // SAFETY: discover_sources passes our exclusive stack object back synchronously with borrowed strings.
    unsafe {
        let d = &mut *user.cast::<Discovery>();
        d.sources.push(DiscoveredNetworkSource {
            protocol: d.protocol,
            name: string(name),
            url: string(url),
        });
    }
}
impl ExternalMediaPlugin for Native {
    fn protocol(&self) -> StreamProtocol {
        self.0.info.protocol
    }
    fn metadata(&self) -> Option<PluginMetadata> {
        Some(self.0.info.clone())
    }
    fn discover_sources(&self) -> Vec<DiscoveredNetworkSource> {
        let mut d = Discovery {
            protocol: self.protocol(),
            sources: vec![],
        };
        if let Some(discover) = self.0.table.discover_sources {
            // SAFETY: Session is live, callback and user data are valid throughout this synchronous call.
            if unsafe { discover(self.0.ctx.0.as_ptr(), collect, ptr::from_mut(&mut d).cast()) } < 0
            {
                return vec![];
            }
        }
        d.sources
    }
    fn open_source(
        &self,
        id: InputId,
        url: &str,
        latency: u32,
        pool: Arc<FrameBufferPool>,
        ingest: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        if self.0.info.capabilities & (CAP_NETWORK_SOURCE | CAP_HARDWARE_SDI_SOURCE) == 0 {
            return Err(failure("no source capability"));
        }
        let url = CString::new(url).map_err(|_| failure("invalid URL"))?;
        let open = self.0.table.open_source.unwrap();
        // SAFETY: Validated callback group. URL lives for this call, and the session outlives the returned handle.
        let ctx = Handle(
            NonNull::new(unsafe { open(self.0.ctx.0.as_ptr(), url.as_ptr(), latency) })
                .ok_or_else(|| failure("source open failed"))?,
        );
        Ok(Source::boxed(
            id,
            pool,
            ingest,
            NativeInput {
                session: self.0.clone(),
                ctx,
            },
        ))
    }
    fn open_sink(&self, c: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError> {
        let cap = if matches!(
            c.backend,
            crate::ExternalOutputBackendKind::HardwareSdiPlugin
        ) {
            CAP_HARDWARE_SDI_SINK
        } else {
            CAP_NETWORK_SINK
        };
        if self.0.info.capabilities & cap == 0 {
            return Err(failure("no sink capability"));
        }
        let name = CString::new(c.device_or_target_name.as_str())
            .map_err(|_| failure("invalid sink name"))?;
        let config = OpenMixSinkConfigC {
            target: name.as_ptr(),
            pixel_format: code(c.pixel_format),
        };
        let open = self.0.table.open_sink.unwrap();
        // SAFETY: Validated callback group. Both borrowed config and target live through open_sink.
        let ctx = Handle(
            NonNull::new(unsafe { open(self.0.ctx.0.as_ptr(), &raw const config) })
                .ok_or_else(|| failure("sink open failed"))?,
        );
        Ok(Box::new(NativeSink {
            session: self.0.clone(),
            ctx: Some(ctx),
            scratch: Vec::new(),
        }))
    }
}
const FORMATS: [PixelFormat; 7] = [
    PixelFormat::Rgba8,
    PixelFormat::Bgra8,
    PixelFormat::Nv12,
    PixelFormat::Yuv420p,
    PixelFormat::Uyvy,
    PixelFormat::Yuy2,
    PixelFormat::P010Le,
];
fn code(format: PixelFormat) -> u32 {
    u32::try_from(FORMATS.iter().position(|&f| f == format).unwrap() + 1).unwrap()
}
#[derive(Debug)]
struct NativeInput {
    session: Arc<Session>,
    ctx: Handle,
}
impl Input for NativeInput {
    fn video(&mut self, staging: &mut Vec<u8>) -> Result<Option<Geometry>, VideoError> {
        let mut f = OpenMixVideoFrameC::default();
        // SAFETY: Exclusive live source and writable frame descriptor.
        let rc = unsafe {
            (self.session.table.poll_source_video.unwrap())(self.ctx.0.as_ptr(), &raw mut f)
        };
        if rc < 0 {
            return Err(failure("video poll failed"));
        }
        if rc == 0 {
            return Ok(None);
        }
        let format = *FORMATS
            .get((f.pixel_format as usize).wrapping_sub(1))
            .ok_or_else(|| failure("unknown pixel format"))?;
        if f.data.is_null()
            || f.len > 256 * 1024 * 1024
            || crate::pool::tight_size(f.width, f.height, format) != Some(f.len)
        {
            return Err(failure("invalid plugin frame"));
        }
        // SAFETY: ABI requires the validated byte range to remain readable until the next source call.
        let data = unsafe { std::slice::from_raw_parts(f.data, f.len) };
        // Reuse the staging capacity: a 4K60 source would otherwise allocate ~2 GB/s.
        staging.clear();
        staging.extend_from_slice(data);
        Ok(Some(Geometry {
            width: f.width,
            height: f.height,
            format,
            premultiplied: false,
        }))
    }
    fn audio(&mut self, ingest: &mut dyn AudioIngestStream) -> Result<(), VideoError> {
        let Some(poll) = self.session.table.poll_source_audio else {
            return Ok(());
        };
        let mut a = OpenMixAudioFrameC::default();
        // SAFETY: Exclusive live source and writable audio descriptor.
        let rc = unsafe { poll(self.ctx.0.as_ptr(), &raw mut a) };
        if rc < 0 {
            return Err(failure("audio poll failed"));
        }
        if rc == 0 {
            return Ok(());
        }
        if a.samples.is_null()
            || !a.samples.is_aligned()
            || a.sample_count > 192_000
            || a.sample_rate != ingest.sample_rate()
            || a.channels != u32::from(ingest.channels())
            || a.channels == 0
            || !a.sample_count.is_multiple_of(a.channels as usize)
        {
            return Err(failure("invalid plugin audio"));
        }
        // SAFETY: Aligned, bounded f32 buffer is borrowed until the next source operation.
        ingest.push_interleaved(unsafe { std::slice::from_raw_parts(a.samples, a.sample_count) });
        Ok(())
    }
    fn tally(&mut self, program: bool, preview: bool) {
        if let Some(set) = self.session.table.set_source_tally {
            // SAFETY: Exclusive live source, flags encoded as 0 or 1.
            unsafe {
                set(self.ctx.0.as_ptr(), program.into(), preview.into());
            }
        }
    }
}
impl Drop for NativeInput {
    fn drop(&mut self) {
        // SAFETY: Sole owner of the validated handle and session is still live.
        unsafe {
            (self.session.table.close_source.unwrap())(self.ctx.0.as_ptr());
        }
    }
}
#[derive(Debug)]
struct NativeSink {
    session: Arc<Session>,
    ctx: Option<Handle>,
    scratch: Vec<u8>,
}
impl NativeSink {
    fn ptr(&self) -> Result<*mut c_void, VideoError> {
        self.ctx
            .as_ref()
            .map(|h| h.0.as_ptr())
            .ok_or_else(|| failure("sink closed"))
    }
}
impl VideoSink for NativeSink {
    fn name(&self) -> &str {
        &self.session.info.display_name
    }
    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError> {
        let ctx = self.ptr()?;
        let pts_ns = match &frame {
            CompositorOutputFrame::TightReadback { pts_ns, .. } => *pts_ns,
            CompositorOutputFrame::Pooled(f) => u64::try_from(f.pts.to_nanos()).unwrap_or_default(),
        };
        let (image, pixels) = crate::plugins::tight_pixels(&frame, &mut self.scratch)?;
        let f = OpenMixVideoFrameC {
            data: pixels.as_ptr(),
            len: pixels.len(),
            width: image.width,
            height: image.height,
            pixel_format: code(image.format),
            pts_ns,
        };
        // SAFETY: Validated sink callback borrows our tight buffer only until return.
        if unsafe { (self.session.table.push_sink_video.unwrap())(ctx, &raw const f) } < 0 {
            return Err(failure("video push failed"));
        }
        Ok(())
    }
    fn push_audio_interleaved(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        start_sample_offset: u64,
    ) -> Result<(), VideoError> {
        let Some(push) = self.session.table.push_sink_audio else {
            return Ok(());
        };
        let a = OpenMixAudioFrameC {
            samples: samples.as_ptr(),
            sample_count: samples.len(),
            channels: 2,
            sample_rate,
            start_sample_offset,
        };
        // SAFETY: Validated sink callback borrows the caller's slice only until return.
        if unsafe { push(self.ptr()?, &raw const a) } < 0 {
            return Err(failure("audio push failed"));
        }
        Ok(())
    }
    fn finalize_and_stop(&mut self) -> Result<(), VideoError> {
        if let Some(ctx) = self.ctx.take() {
            // SAFETY: take consumes the only handle exactly once, while session is pinned.
            unsafe {
                (self.session.table.close_sink.unwrap())(ctx.0.as_ptr());
            }
        }
        Ok(())
    }
}
impl Drop for NativeSink {
    fn drop(&mut self) {
        let _ = self.finalize_and_stop();
    }
}
