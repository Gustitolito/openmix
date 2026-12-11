//! X11 discovery, XDG `ScreenCast` and V4L2 capture.
use crate::{
    AlphaMode, CaptureDeviceDescriptor, CaptureFormatDescriptor, ClockTick, Colorimetry,
    DisplayCaptureDescriptor, FfmpegCliBackend, FrameBufferPool, FrameInfo, MediaFileSource,
    PixelFormat, Rational, RationalTimestamp, SourceCapabilities, SourceControl, SourceTelemetry,
    VideoError, VideoFrame, VideoSource, WindowCaptureDescriptor,
};
use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode, Screencast, SourceType},
};
use command_fds::{CommandFdExt, FdMapping};
use openmix_core::{
    FrameRate, InputId, InputState, ProductionSettings, ScreenCaptureTarget, SourceHealth,
};
use std::{
    ffi::OsString,
    process::{Command, Stdio},
    sync::Arc,
    time::Instant,
};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        xproto::{AtomEnum, ConnectionExt as _},
    },
    rust_connection::RustConnection,
};

fn error(message: impl std::fmt::Display) -> VideoError {
    VideoError::DeviceOpenFailed {
        device_id: "screen".into(),
        detail: message.to_string(),
    }
}

pub(crate) fn enumerate_devices() -> Vec<CaptureDeviceDescriptor> {
    let mut devices = Vec::new();
    for entry in std::fs::read_dir("/sys/class/video4linux")
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let Some(node) = name.to_str().filter(|n| {
            n.strip_prefix("video")
                .and_then(|i| i.parse::<u32>().ok())
                .is_some()
        }) else {
            continue;
        };
        let id = format!("/dev/{node}");
        let label =
            std::fs::read_to_string(entry.path().join("name")).unwrap_or_else(|_| node.into());
        let Some(formats) = camera_formats(&id) else {
            continue;
        };
        devices.push(CaptureDeviceDescriptor {
            device_id: id,
            display_name: label.trim().into(),
            backend: "v4l2",
            formats,
        });
    }
    devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    devices
}

/// Enumerating capture formats filters out output-only and metadata nodes.
pub(crate) fn camera_formats(id: &str) -> Option<Vec<CaptureFormatDescriptor>> {
    let camera = rscam::new(id).ok()?;
    let mut supported = camera.formats().map_while(Result::ok).peekable();
    supported.peek()?;
    let mut modes = Vec::new();
    for format in supported {
        let Ok(resolutions) = camera.resolutions(&format.format) else {
            continue;
        };
        let sizes = match resolutions {
            rscam::ResolutionInfo::Discretes(list) => list,
            rscam::ResolutionInfo::Stepwise { min, max, step } => {
                let mut sizes = vec![min, max];
                for (w, h) in [(640, 480), (1280, 720), (1920, 1080), (3840, 2160)] {
                    if w >= min.0
                        && w <= max.0
                        && h >= min.1
                        && h <= max.1
                        && (w - min.0).is_multiple_of(step.0.max(1))
                        && (h - min.1).is_multiple_of(step.1.max(1))
                        && !sizes.contains(&(w, h))
                    {
                        sizes.push((w, h));
                    }
                }
                sizes
            }
        };
        for (width, height) in sizes {
            let Ok(intervals) = camera.intervals(&format.format, (width, height)) else {
                continue;
            };
            let intervals = match intervals {
                rscam::IntervalInfo::Discretes(list) => list,
                rscam::IntervalInfo::Stepwise { min, max, .. } => vec![min, max],
            };
            for (den, num) in intervals {
                if den > 0 && num > 0 {
                    modes.push(CaptureFormatDescriptor {
                        width,
                        height,
                        fps: FrameRate::new(num, den),
                        wire_encoding: String::from_utf8_lossy(&format.format).trim().to_owned(),
                    });
                }
            }
        }
    }
    Some(modes)
}

fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[derive(Debug)]
struct Monitor {
    desc: DisplayCaptureDescriptor,
    screen: usize,
    x: i16,
    y: i16,
}

fn x_monitors() -> Result<Vec<Monitor>, VideoError> {
    let (conn, default) = x11rb::connect(None).map_err(error)?;
    let mut monitors = Vec::new();
    for (screen, root) in conn.setup().roots.iter().enumerate() {
        if let Some(reply) = conn
            .randr_get_monitors(root.root, true)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.monitors.is_empty())
        {
            for m in reply.monitors {
                let name = conn
                    .get_atom_name(m.name)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map_or_else(
                        || format!("Monitor {}", monitors.len()),
                        |r| String::from_utf8_lossy(&r.name).into_owned(),
                    );
                monitors.push(Monitor {
                    screen,
                    x: m.x,
                    y: m.y,
                    desc: DisplayCaptureDescriptor {
                        index: u32::try_from(monitors.len()).map_err(error)?,
                        name,
                        width: m.width.into(),
                        height: m.height.into(),
                        is_primary: m.primary,
                        backend: "x11",
                    },
                });
            }
        } else {
            monitors.push(Monitor {
                screen,
                x: 0,
                y: 0,
                desc: DisplayCaptureDescriptor {
                    index: u32::try_from(monitors.len()).map_err(error)?,
                    name: format!("Screen {screen}"),
                    width: root.width_in_pixels.into(),
                    height: root.height_in_pixels.into(),
                    is_primary: screen == default,
                    backend: "x11",
                },
            });
        }
    }
    Ok(monitors)
}

pub(crate) fn enumerate_displays() -> Result<Vec<DisplayCaptureDescriptor>, VideoError> {
    if wayland() {
        return Ok(Vec::new());
    } // Portal owns the picker.
    Ok(x_monitors()?.into_iter().map(|m| m.desc).collect())
}

fn atom(conn: &RustConnection, name: &[u8]) -> Option<u32> {
    conn.intern_atom(true, name)
        .ok()?
        .reply()
        .ok()
        .map(|reply| reply.atom)
        .filter(|a| *a != 0)
}
pub(crate) fn enumerate_windows() -> Result<Vec<WindowCaptureDescriptor>, VideoError> {
    if wayland() {
        return Ok(Vec::new());
    }
    x_windows()
}

fn x_windows() -> Result<Vec<WindowCaptureDescriptor>, VideoError> {
    let (conn, _) = x11rb::connect(None).map_err(error)?;
    let Some(clients) = atom(&conn, b"_NET_CLIENT_LIST") else {
        return Ok(Vec::new());
    };
    let title = atom(&conn, b"_NET_WM_NAME");
    let mut result = Vec::new();
    for root in &conn.setup().roots {
        let reply = conn
            .get_property(false, root.root, clients, AtomEnum::WINDOW, 0, 8192)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        for win in reply.value32().into_iter().flatten() {
            let name = [title, Some(AtomEnum::WM_NAME.into())]
                .into_iter()
                .flatten()
                .find_map(|key| {
                    let bytes = conn
                        .get_property(false, win, key, AtomEnum::ANY, 0, 1024)
                        .ok()?
                        .reply()
                        .ok()?
                        .value;
                    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
                });
            if let Some(title) = name {
                result.push(WindowCaptureDescriptor {
                    title,
                    handle: win.into(),
                    app_name: String::new(),
                    backend: "x11",
                });
            }
        }
    }
    Ok(result)
}

fn x11_source(
    id: InputId,
    target: &ScreenCaptureTarget,
    cursor: bool,
    pool: Arc<FrameBufferPool>,
    ffmpeg: &FfmpegCliBackend,
    production: &ProductionSettings,
) -> Result<Box<dyn VideoSource>, VideoError> {
    let display = std::env::var("DISPLAY").map_err(error)?;
    let fps = production.frame_rate;
    let mut options: Vec<OsString> = [
        "-f",
        "x11grab",
        "-draw_mouse",
        if cursor { "1" } else { "0" },
        "-framerate",
        &format!("{}/{}", fps.num, fps.den),
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let destination = match target {
        ScreenCaptureTarget::Display(idx) => {
            let m = x_monitors()?
                .into_iter()
                .find(|m| m.desc.index == *idx)
                .ok_or_else(|| error("Display unavailable"))?;
            options.extend([
                "-video_size".into(),
                format!("{}x{}", m.desc.width, m.desc.height).into(),
            ]);
            let (host, number) = display
                .rsplit_once(':')
                .ok_or_else(|| error("Invalid DISPLAY"))?;
            format!(
                "{host}:{}.{}+{},{}",
                number.split('.').next().unwrap_or(number),
                m.screen,
                m.x,
                m.y
            )
        }
        ScreenCaptureTarget::Window {
            handle_hint,
            title_hint,
        } => {
            let handle = match handle_hint {
                Some(h) => *h,
                None => {
                    x_windows()?
                        .into_iter()
                        .find(|w| !title_hint.is_empty() && w.title.contains(title_hint))
                        .ok_or_else(|| error("Window unavailable"))?
                        .handle
                }
            };
            options.extend(["-window_id".into(), handle.to_string().into()]);
            display
        }
    };
    Ok(Box::new(MediaFileSource::capture_input(
        id,
        destination,
        options,
        ffmpeg.clone(),
        production,
        pool,
    )))
}

// ashpd shares its D-Bus connection. Its I/O dispatcher must outlive individual sources.
static PORTAL_RUNTIME: std::sync::LazyLock<std::io::Result<tokio::runtime::Runtime>> =
    std::sync::LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("openmix-portal")
            .enable_all()
            .build()
    });

pub(crate) fn open_screen_source(
    id: InputId,
    target: &ScreenCaptureTarget,
    cursor: bool,
    pool: Arc<FrameBufferPool>,
    ffmpeg: &FfmpegCliBackend,
    production: &ProductionSettings,
) -> Result<Box<dyn VideoSource>, VideoError> {
    if !wayland() {
        return x11_source(id, target, cursor, pool, ffmpeg, production);
    }
    let runtime = PORTAL_RUNTIME.as_ref().map_err(error)?;
    let cancel = CancellationToken::new();
    let state = Arc::new(parking_lot::Mutex::new(PortalState::Waiting));
    let job = ScreenJob {
        id,
        pool,
        production: production.clone(),
        state: state.clone(),
        cancel: cancel.clone(),
    };
    let target = target.clone();
    let ffmpeg = ffmpeg.clone();
    let (finished, completion) = crossbeam_channel::bounded(1);
    runtime.spawn(async move {
        if let Err(e) = job.run(target, cursor, ffmpeg).await {
            *job.state.lock() = PortalState::Failed(e.to_string());
        }
        let _ = finished.send(());
    });
    Ok(Box::new(PortalSource {
        id,
        state,
        cancel,
        completion: Some(completion),
        fallback: None,
        fps: production.frame_rate,
    }))
}

#[derive(Debug)]
enum PortalState {
    Waiting,
    Live(Arc<VideoFrame>),
    Failed(String),
    Fallback(Option<Box<dyn VideoSource>>),
}

struct ScreenJob {
    id: InputId,
    pool: Arc<FrameBufferPool>,
    production: ProductionSettings,
    state: Arc<parking_lot::Mutex<PortalState>>,
    cancel: CancellationToken,
}

impl ScreenJob {
    async fn run(
        &self,
        target: ScreenCaptureTarget,
        cursor: bool,
        ffmpeg: FfmpegCliBackend,
    ) -> Result<(), VideoError> {
        let probe = async {
            let gst = tokio::process::Command::new("gst-inspect-1.0")
                .arg("pipewiresrc")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status()
                .await
                .ok()?;
            if !gst.success() {
                return None;
            }
            let proxy = Screencast::new().await.ok()?;
            proxy.available_source_types().await.ok()?;
            Some(proxy)
        };
        let proxy = tokio::select! {
            () = self.cancel.cancelled() => return Ok(()),
            result = tokio::time::timeout(std::time::Duration::from_secs(4), probe) => result.ok().flatten(),
        };
        let Some(proxy) = proxy else {
            // A fallback is allowed only before asking the desktop for consent.
            let id = self.id;
            let pool = self.pool.clone();
            let production = self.production.clone();
            let source = tokio::task::spawn_blocking(move || {
                x11_source(id, &target, cursor, pool, &ffmpeg, &production)
            })
            .await
            .map_err(error)??;
            *self.state.lock() = PortalState::Fallback(Some(source));
            return Ok(());
        };
        let session =
            tokio::time::timeout(std::time::Duration::from_secs(2), proxy.create_session())
                .await
                .map_err(error)?
                .map_err(error)?;
        let adapter = DesktopPortal {
            proxy: &proxy,
            session: &session,
        };
        let result = self.capture(&adapter, &target, cursor).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), session.close()).await;
        result
    }

    async fn capture(
        &self,
        adapter: &impl ScreenPortalAdapter,
        target: &ScreenCaptureTarget,
        cursor: bool,
    ) -> Result<(), VideoError> {
        let stream = tokio::select! {
            ()=self.cancel.cancelled()=>return Ok(()),
            result=adapter.negotiate(target,cursor)=>result?,
        };
        self.read_pipewire(stream).await
    }
}

struct PipeWireStreamSpec {
    node: u32,
    remote: std::os::fd::OwnedFd,
}

trait ScreenPortalAdapter {
    async fn negotiate(
        &self,
        target: &ScreenCaptureTarget,
        cursor: bool,
    ) -> Result<PipeWireStreamSpec, VideoError>;
}

struct DesktopPortal<'a> {
    proxy: &'a Screencast<'a>,
    session: &'a ashpd::desktop::Session<'a, Screencast<'a>>,
}

impl ScreenPortalAdapter for DesktopPortal<'_> {
    async fn negotiate(
        &self,
        target: &ScreenCaptureTarget,
        cursor: bool,
    ) -> Result<PipeWireStreamSpec, VideoError> {
        let proxy = self.proxy;
        let session = self.session;
        let source = match target {
            ScreenCaptureTarget::Display(_) => SourceType::Monitor,
            ScreenCaptureTarget::Window { .. } => SourceType::Window,
        };
        proxy
            .select_sources(
                session,
                if cursor {
                    CursorMode::Embedded
                } else {
                    CursorMode::Hidden
                },
                source.into(),
                false,
                None,
                PersistMode::DoNot,
            )
            .await
            .map_err(error)?
            .response()
            .map_err(error)?;
        let streams = proxy
            .start(session, None)
            .await
            .map_err(error)?
            .response()
            .map_err(error)?;
        let stream = streams
            .streams()
            .first()
            .ok_or_else(|| error("Portal returned no stream"))?;
        let remote = proxy.open_pipe_wire_remote(session).await.map_err(error)?;
        Ok(PipeWireStreamSpec {
            node: stream.pipe_wire_node_id(),
            remote,
        })
    }
}

impl ScreenJob {
    async fn read_pipewire(&self, stream: PipeWireStreamSpec) -> Result<(), VideoError> {
        let (width, height) = (self.production.width, self.production.height);
        let mut command = Command::new("gst-launch-1.0");
        command
            .args([
                "-q",
                "pipewiresrc",
                "fd=3",
                &format!("path={}", stream.node),
                "!",
                "queue",
                "leaky=downstream",
                "max-size-buffers=2",
                "!",
                "videorate",
                "drop-only=true",
                &format!(
                    "max-rate={}",
                    self.production
                        .frame_rate
                        .num
                        .div_ceil(self.production.frame_rate.den.max(1))
                        .max(1)
                ),
                "!",
                "videoconvert",
                "!",
                "videoscale",
                "!",
                &format!("video/x-raw,format=BGRA,width={width},height={height}"),
                "!",
                "fdsink",
                "fd=1",
                "sync=false",
            ])
            .fd_mappings(vec![FdMapping {
                parent_fd: stream.remote,
                child_fd: 3,
            }])
            .map_err(error)?;
        let mut child = tokio::process::Command::from(command)
            .stdout(Stdio::piped())
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(error)?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| error("Missing GStreamer pipe"))?;
        let result = tokio::select! {
            ()=self.cancel.cancelled()=>Ok(()),
            result=self.read_frames(output)=>result,
        };
        let _ = child.kill().await;
        let _ = child.wait().await;
        result
    }

    async fn read_frames(
        &self,
        mut output: impl tokio::io::AsyncRead + Unpin,
    ) -> Result<(), VideoError> {
        let (width, height) = (self.production.width, self.production.height);
        let size = crate::pool::tight_size(width, height, PixelFormat::Bgra8)
            .filter(|n| *n <= 256 * 1024 * 1024)
            .ok_or_else(|| error("Invalid capture dimensions"))?;
        let mut buf = vec![0; size];
        let start = Instant::now();
        let duration = Rational::frame_period(self.production.frame_rate);
        for sequence in 0.. {
            output.read_exact(&mut buf).await.map_err(error)?;
            let info = FrameInfo {
                source_id: Some(self.id),
                sequence,
                pts: RationalTimestamp::from_micros(
                    i64::try_from(start.elapsed().as_micros()).unwrap_or(i64::MAX),
                ),
                duration,
                width,
                height,
                format: PixelFormat::Bgra8,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: AlphaMode::Opaque,
            };
            let frame = self.pool.render_frame(info, |planes| {
                planes.read_tight(buf.as_slice()).map_err(error)
            })?;
            *self.state.lock() = PortalState::Live(frame);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct PortalSource {
    id: InputId,
    fps: FrameRate,
    state: Arc<parking_lot::Mutex<PortalState>>,
    cancel: CancellationToken,
    completion: Option<crossbeam_channel::Receiver<()>>,
    fallback: Option<Box<dyn VideoSource>>,
}
impl VideoSource for PortalSource {
    fn id(&self) -> InputId {
        self.id
    }
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::still(false, true)
    }
    fn reconnect_on_failure(&self) -> bool {
        self.fallback.is_some()
    }
    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError> {
        if let Some(f) = &mut self.fallback {
            f.control(cmd)
        } else {
            Err(self.unsupported("screen capture transport"))
        }
    }
    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        match &mut *self.state.lock() {
            PortalState::Live(frame) => return Some(frame.clone()),
            PortalState::Fallback(source) if self.fallback.is_none() => {
                self.fallback = source.take();
            }
            _ => {}
        }
        self.fallback.as_mut()?.poll_frame(tick)
    }
    fn telemetry(&self) -> SourceTelemetry {
        if let Some(f) = &self.fallback {
            return f.telemetry();
        }
        let mut t = SourceTelemetry {
            state: InputState::Running,
            nominal_fps: Some(self.fps),
            ..SourceTelemetry::default()
        };
        t.health = match &*self.state.lock() {
            PortalState::Live(f) => {
                t.width = f.width;
                t.height = f.height;
                t.frames_decoded = f.sequence + 1;
                SourceHealth::Ready
            }
            PortalState::Failed(msg) => SourceHealth::Error(msg.clone()),
            _ => SourceHealth::Connecting,
        };
        t
    }
    fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(done) = self.completion.take() {
            // The source worker performs shutdown; never wait indefinitely for the desktop service.
            let _ = done.recv_timeout(std::time::Duration::from_secs(3));
        }
        if let Some(mut f) = self.fallback.take() {
            f.shutdown();
        }
    }
}
impl Drop for PortalSource {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Declined(AtomicUsize);
    impl ScreenPortalAdapter for Declined {
        fn negotiate(
            &self,
            target: &ScreenCaptureTarget,
            cursor: bool,
        ) -> impl Future<Output = Result<PipeWireStreamSpec, VideoError>> {
            assert!(matches!(target, ScreenCaptureTarget::Window { .. }));
            assert!(cursor);
            self.0.fetch_add(1, Ordering::Relaxed);
            std::future::ready(Err(error("Screen sharing declined")))
        }
    }

    struct Waiting;
    impl ScreenPortalAdapter for Waiting {
        async fn negotiate(
            &self,
            _: &ScreenCaptureTarget,
            _: bool,
        ) -> Result<PipeWireStreamSpec, VideoError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn removing_an_input_cancels_the_pending_picker() {
        let job = job();
        let capture = job.capture(&Waiting, &ScreenCaptureTarget::Display(0), false);
        tokio::pin!(capture);
        tokio::select! {
            biased;
            _ = &mut capture => panic!("The picker should wait for consent"),
            () = tokio::task::yield_now() => {}
        }
        job.cancel.cancel();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), capture)
                .await
                .unwrap()
                .is_ok()
        );
    }

    fn job() -> ScreenJob {
        ScreenJob {
            id: InputId::new(),
            pool: Arc::default(),
            production: ProductionSettings {
                width: 17,
                height: 7,
                frame_rate: FrameRate::new(60, 1),
                ..Default::default()
            },
            state: Arc::new(parking_lot::Mutex::new(PortalState::Waiting)),
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn declined_window_does_not_open_a_fallback_capture() {
        let adapter = Declined(AtomicUsize::new(0));
        let target = ScreenCaptureTarget::Window {
            title_hint: "Editor".into(),
            handle_hint: None,
        };
        assert!(job().capture(&adapter, &target, true).await.is_err());
        assert_eq!(adapter.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[ignore = "needs a Wayland compositor, ScreenCast portal, and an operator or CI output picker"]
    fn live_wayland_portal_delivers_bgra() {
        assert!(wayland());
        let job = job();
        let settings = ProductionSettings {
            width: 320,
            height: 180,
            ..job.production
        };
        let mut source = open_screen_source(
            job.id,
            &ScreenCaptureTarget::Display(0),
            false,
            job.pool,
            &FfmpegCliBackend::new(crate::FfmpegPaths::default()),
            &settings,
        )
        .unwrap();
        let start = Instant::now();
        loop {
            let tick = ClockTick {
                tick_index: 0,
                pts: RationalTimestamp::from_micros(0),
                dt_us: 16_667,
                missed_ticks: 0,
            };
            if let Some(frame) = source.poll_frame(tick) {
                assert_eq!(
                    (frame.width, frame.height, frame.format),
                    (320, 180, PixelFormat::Bgra8)
                );
                assert_eq!(frame.source_id, Some(job.id));
                break;
            }
            let health = source.telemetry().health;
            assert!(!matches!(health, SourceHealth::Error(_)), "{health:?}");
            assert!(
                start.elapsed() < std::time::Duration::from_secs(30),
                "Portal timed out: {health:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        source.shutdown();
    }

    #[tokio::test]
    async fn portal_frames_preserve_bgra_and_use_bounded_pool() {
        let job = job();
        let frame_bytes = 17 * 7 * 4;
        let mut data = vec![0; frame_bytes * 120];
        for (n, frame) in data.chunks_exact_mut(frame_bytes).enumerate() {
            frame.fill(u8::try_from(n).unwrap());
        }
        assert!(job.read_frames(data.as_slice()).await.is_err()); // EOS after 120 complete frames
        let guard = job.state.lock();
        let PortalState::Live(frame) = &*guard else {
            panic!("No complete frame")
        };
        assert_eq!(frame.sequence, 119);
        assert_eq!(frame.format, PixelFormat::Bgra8);
        assert_eq!(
            frame.duration,
            Rational::frame_period(FrameRate::new(60, 1))
        );
        let mut tight = Vec::new();
        frame.cpu_planes().unwrap().write_tight(&mut tight).unwrap();
        assert_eq!(tight, vec![119; frame_bytes]);
        assert!(job.pool.allocated_bytes() < 8192);
    }
}
