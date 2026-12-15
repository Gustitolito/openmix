use std::{
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

use openmix_core::{
    FrameRate, InputId, InputSourceConfig, InputState, ProductionSettings, ScreenCaptureTarget,
    SourceHealth,
};

use crate::{
    AudioIngestStream, CaptureDeviceBackend, CaptureDeviceDescriptor, CaptureFormatDescriptor,
    ClockTick, DisplayCaptureDescriptor, FfmpegCliBackend, FrameBufferPool, MediaFileSource,
    ScreenCaptureBackend, SourceCapabilities, SourceControl, SourceTelemetry, VideoError,
    VideoFrame, VideoSource, WindowCaptureDescriptor,
};

#[derive(Debug, Clone)]
pub struct PlatformCaptureBackend {
    ffmpeg: FfmpegCliBackend,
    production: ProductionSettings,
}

impl PlatformCaptureBackend {
    #[must_use]
    pub const fn new(ffmpeg: FfmpegCliBackend, production: ProductionSettings) -> Self {
        Self { ffmpeg, production }
    }
}

impl CaptureDeviceBackend for PlatformCaptureBackend {
    fn enumerate_devices(&self) -> Result<Vec<CaptureDeviceDescriptor>, VideoError> {
        Ok(platform_devices(&self.ffmpeg))
    }

    fn open_device(
        &self,
        id: InputId,
        config: &InputSourceConfig,
        pool: Arc<FrameBufferPool>,
        _audio: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        let InputSourceConfig::CaptureDevice {
            device_id,
            width,
            height,
            fps,
            pixel_format,
        } = config
        else {
            return Err(VideoError::UnsupportedSourceOperation {
                id,
                op: "camera configuration",
            });
        };
        if let Some(fps) = fps {
            crate::clock::validate_rate(*fps)?;
        }
        let camera = platform_camera(&self.ffmpeg, device_id);
        let mode = select_camera_format(
            &camera.formats,
            *width,
            *height,
            *fps,
            pixel_format.as_deref(),
        );
        let requested_size = width.is_some() || height.is_some();
        let mut production = self.production.clone();
        production.width = mode.map(|f| f.width).or(*width).unwrap_or(production.width);
        production.height = mode
            .map(|f| f.height)
            .or(*height)
            .unwrap_or(production.height);
        production.frame_rate = mode
            .map(|f| f.fps)
            .or(*fps)
            .unwrap_or(production.frame_rate);
        crate::clock::validate_rate(production.frame_rate)?;
        let rate = production.frame_rate;
        let macos = cfg!(target_os = "macos");
        let mut defaults = args(&[
            "-f",
            if cfg!(windows) {
                "dshow"
            } else if macos {
                "avfoundation"
            } else {
                "v4l2"
            },
        ]);
        let mut options = defaults.clone();
        if mode.is_some() || requested_size || macos {
            options.extend(args(&[
                "-video_size",
                &format!("{}x{}", production.width, production.height),
            ]));
        }
        if mode.is_some() || fps.is_some() || macos {
            options.extend(args(&["-framerate", &format!("{}/{}", rate.num, rate.den)]));
        }
        let format_args = mode
            .map(|f| f.wire_encoding.as_str())
            .or(pixel_format.as_deref())
            .and_then(camera_input_format);
        if macos {
            defaults.extend(args(&["-pixel_format", "nv12"]));
        }
        options.extend(format_args.into_iter().flatten());
        if macos && !options.iter().any(|arg| arg == "-pixel_format") {
            options.extend(args(&["-pixel_format", "nv12"]));
        }
        let destination = if cfg!(windows) {
            format!("video={}", camera.selector)
        } else if macos {
            format!("{}:none", camera.selector)
        } else {
            camera.selector
        };
        if !cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            return Err(capture_error(device_id, "camera adapter unavailable"));
        }
        let fallback = options != defaults;
        let source = MediaFileSource::capture_input(
            id,
            destination,
            options,
            self.ffmpeg.clone(),
            &production,
            pool,
        );
        Ok(Box::new(if fallback {
            source.with_capture_default_options(defaults)
        } else {
            source
        }))
    }
}

impl ScreenCaptureBackend for PlatformCaptureBackend {
    fn enumerate_displays(&self) -> Result<Vec<DisplayCaptureDescriptor>, VideoError> {
        #[cfg(windows)]
        return crate::capture_win::enumerate_displays();
        #[cfg(target_os = "linux")]
        return crate::capture_linux::enumerate_displays();
        #[cfg(target_os = "macos")]
        return Ok(crate::capture_macos::enumerate_displays(&self.ffmpeg));
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        Ok(Vec::new())
    }

    fn enumerate_windows(&self) -> Result<Vec<WindowCaptureDescriptor>, VideoError> {
        #[cfg(windows)]
        return crate::capture_win::enumerate_windows();
        #[cfg(target_os = "linux")]
        return crate::capture_linux::enumerate_windows();
        #[cfg(not(any(windows, target_os = "linux")))]
        Ok(Vec::new())
    }

    #[cfg(windows)]
    fn open_screen_source(
        &self,
        id: InputId,
        target: &ScreenCaptureTarget,
        capture_cursor: bool,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        if let Ok(source) = crate::capture_win::open_screen_source(
            id,
            target,
            capture_cursor,
            &pool,
            self.production.frame_rate,
        ) {
            return Ok(source);
        }
        let cursor = if capture_cursor { "1" } else { "0" };
        let rate = self.production.frame_rate;
        let fps = format!("{}/{}", rate.num, rate.den);
        let target = crate::capture_win::resolve_window_target(target);
        let (destination, options) = if let ScreenCaptureTarget::Display(index) = target {
            let display = crate::capture_win::fallback_display(index);
            if let Some(dxgi_index) = display.as_ref().and_then(|d| d.dxgi_index)
                && self.ffmpeg.supports_ddagrab()
            {
                windows_screen_input(
                    &ScreenCaptureTarget::Display(dxgi_index),
                    &fps,
                    cursor,
                    true,
                )?
            } else if let Some(display) = display {
                // gdigrab accepts desktop coordinates relative to the primary monitor.
                let (destination, mut options) =
                    windows_screen_input(&ScreenCaptureTarget::Display(0), &fps, cursor, false)?;
                options.extend(args(&[
                    "-offset_x",
                    &display.offset_x.to_string(),
                    "-offset_y",
                    &display.offset_y.to_string(),
                    "-video_size",
                    &format!("{}x{}", display.width, display.height),
                ]));
                (destination, options)
            } else {
                windows_screen_input(&target, &fps, cursor, self.ffmpeg.supports_ddagrab())?
            }
        } else {
            windows_screen_input(&target, &fps, cursor, false)?
        };
        Ok(Box::new(MediaFileSource::capture_input(
            id,
            destination,
            options,
            self.ffmpeg.clone(),
            &self.production,
            pool,
        )))
    }

    #[cfg(target_os = "linux")]
    fn open_screen_source(
        &self,
        id: InputId,
        target: &ScreenCaptureTarget,
        capture_cursor: bool,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        crate::capture_linux::open_screen_source(
            id,
            target,
            capture_cursor,
            pool,
            &self.ffmpeg,
            &self.production,
        )
    }

    #[cfg(target_os = "macos")]
    fn open_screen_source(
        &self,
        id: InputId,
        target: &ScreenCaptureTarget,
        capture_cursor: bool,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        let ScreenCaptureTarget::Display(screen) = *target else {
            return Err(capture_error(
                "window",
                "AVFoundation supports display capture only",
            ));
        };
        let index =
            crate::capture_macos::display_device(&self.ffmpeg, screen).ok_or_else(|| {
                capture_error(
                    &format!("display {screen}"),
                    "AVFoundation display unavailable",
                )
            })?;
        let p = &self.production;
        let rate = p.frame_rate;
        let options = args(&[
            "-f",
            "avfoundation",
            "-framerate",
            &format!("{}/{}", rate.num, rate.den),
            "-video_size",
            &format!("{}x{}", p.width, p.height),
            "-pixel_format",
            "bgra",
            "-capture_cursor",
            if capture_cursor { "1" } else { "0" },
        ]);
        Ok(Box::new(MediaFileSource::capture_input(
            id,
            format!("{index}:none"),
            options,
            self.ffmpeg.clone(),
            p,
            pool,
        )))
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    fn open_screen_source(
        &self,
        _id: InputId,
        _target: &ScreenCaptureTarget,
        _capture_cursor: bool,
        _pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        Err(capture_error("display", "screen adapter unavailable"))
    }
}

#[cfg(any(windows, test))]
fn windows_screen_input(
    target: &ScreenCaptureTarget,
    fps: &str,
    cursor: &str,
    has_ddagrab: bool,
) -> Result<(String, Vec<OsString>), VideoError> {
    let destination = match target {
        ScreenCaptureTarget::Display(index) if has_ddagrab => {
            return Ok((
                format!(
                    "ddagrab=output_idx={index}:framerate={fps}:draw_mouse={cursor}:dup_frames=true,hwdownload,format=bgra"
                ),
                args(&["-f", "lavfi"]),
            ));
        }
        ScreenCaptureTarget::Display(0) => "desktop".into(),
        ScreenCaptureTarget::Display(index) => {
            return Err(capture_error(
                &format!("display {index}"),
                "secondary monitor capture requires FFmpeg with the ddagrab filter",
            ));
        }
        ScreenCaptureTarget::Window {
            title_hint,
            handle_hint,
        } => handle_hint.map_or_else(
            || format!("title={title_hint}"),
            |handle| format!("hwnd={handle}"),
        ),
    };
    Ok((
        destination,
        args(&["-f", "gdigrab", "-draw_mouse", cursor, "-framerate", fps]),
    ))
}

pub(crate) fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

pub(crate) fn capture_error(device: &str, detail: &str) -> VideoError {
    VideoError::DeviceOpenFailed {
        device_id: crate::redact_media_url(device),
        detail: detail.into(),
    }
}

#[cfg(target_os = "linux")]
fn platform_devices(_: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    crate::capture_linux::enumerate_devices()
}

#[cfg(windows)]
fn platform_devices(backend: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    crate::capture_win::enumerate_cameras(backend)
}

#[cfg(target_os = "macos")]
fn platform_devices(backend: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    crate::capture_macos::enumerate_cameras(backend)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_devices(_: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    Vec::new()
}

pub(crate) struct CameraModeList {
    pub selector: String,
    pub formats: Vec<CaptureFormatDescriptor>,
}

#[cfg(windows)]
fn platform_camera(backend: &FfmpegCliBackend, device_id: &str) -> CameraModeList {
    crate::capture_win::camera_modes(backend, device_id)
}

#[cfg(target_os = "linux")]
fn platform_camera(_: &FfmpegCliBackend, device_id: &str) -> CameraModeList {
    CameraModeList {
        selector: device_id.into(),
        formats: crate::capture_linux::camera_formats(device_id).unwrap_or_default(),
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_camera(_: &FfmpegCliBackend, device_id: &str) -> CameraModeList {
    CameraModeList {
        selector: device_id.into(),
        formats: Vec::new(),
    }
}

fn ffmpeg_camera_encoding(encoding: &str) -> String {
    match encoding.to_ascii_lowercase().as_str() {
        "yuy2" | "yuyv" => "yuyv422".into(),
        "uyvy" => "uyvy422".into(),
        "mjpg" | "jpeg" => "mjpeg".into(),
        "bgr3" => "bgr24".into(),
        "rgb3" => "rgb24".into(),
        "rgb32" => "bgra".into(),
        value => value.to_owned(),
    }
}

fn camera_input_format(encoding: &str) -> Option<[OsString; 2]> {
    let value = ffmpeg_camera_encoding(encoding);
    let compressed = matches!(value.as_str(), "mjpeg" | "h264");
    let flag = if cfg!(windows) && compressed {
        "-vcodec"
    } else if cfg!(target_os = "macos") && compressed {
        // AVFoundation negotiates raw formats rather than a camera wire codec.
        return None;
    } else if cfg!(any(windows, target_os = "macos")) {
        "-pixel_format"
    } else {
        "-input_format"
    };
    Some([flag.into(), value.into()])
}

fn select_camera_format<'a>(
    formats: &'a [CaptureFormatDescriptor],
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<FrameRate>,
    encoding: Option<&str>,
) -> Option<&'a CaptureFormatDescriptor> {
    let milli_hz = |rate: FrameRate| u64::from(rate.num) * 1_000 / u64::from(rate.den.max(1));
    let desired_encoding = encoding.map(ffmpeg_camera_encoding);
    let desired_rate = fps.map_or(30_000, milli_hz);
    let encoding_rank = |candidate: &str| match candidate {
        "nv12" => 0,
        "yuyv422" => 1,
        "mjpeg" => 2,
        _ => 3,
    };
    formats
        .iter()
        .filter(|mode| mode.width > 0 && mode.height > 0 && mode.fps.num > 0 && mode.fps.den > 0)
        .min_by_key(|mode| {
            let rate = milli_hz(mode.fps);
            let encoding = ffmpeg_camera_encoding(&mode.wire_encoding);
            let explicit_size_distance = u64::from(width.map_or(0, |w| mode.width.abs_diff(w)))
                + u64::from(height.map_or(0, |h| mode.height.abs_diff(h)));
            let typical_size_distance = u64::from(width.map_or(mode.width.abs_diff(1920), |_| 0))
                + u64::from(height.map_or(mode.height.abs_diff(1080), |_| 0));
            (
                explicit_size_distance,
                fps.is_some() && rate != desired_rate,
                desired_encoding
                    .as_ref()
                    .is_some_and(|desired| *desired != encoding),
                fps.map_or(0, |_| desired_rate.abs_diff(rate)),
                fps.is_none() && rate < 29_970,
                typical_size_distance,
                encoding_rank(&encoding),
                desired_rate.abs_diff(rate),
            )
        })
}

pub(crate) type LiveOpen = Box<dyn FnMut() -> Result<Box<dyn VideoSource>, VideoError> + Send>;

pub struct ResilientCapture {
    id: InputId,
    open: LiveOpen,
    inner: Option<Box<dyn VideoSource>>,
    telemetry: SourceTelemetry,
    last: Option<Arc<VideoFrame>>,
    retry: Instant,
    new_frame_at: Instant,
}

impl std::fmt::Debug for ResilientCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResilientCapture")
            .field("id", &self.id)
            .field("health", &self.telemetry.health)
            .finish_non_exhaustive()
    }
}

impl ResilientCapture {
    #[must_use]
    pub fn new(
        id: InputId,
        open: impl FnMut() -> Result<Box<dyn VideoSource>, VideoError> + Send + 'static,
    ) -> Self {
        let now = Instant::now();
        Self {
            id,
            open: Box::new(open),
            inner: None,
            telemetry: SourceTelemetry {
                health: SourceHealth::Connecting,
                state: InputState::Running,
                ..SourceTelemetry::default()
            },
            last: None,
            retry: now,
            new_frame_at: now,
        }
    }
}

impl VideoSource for ResilientCapture {
    fn id(&self) -> InputId {
        self.id
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.inner
            .as_ref()
            .map_or(SourceCapabilities::still(false, true), |inner| {
                inner.capabilities()
            })
    }

    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError> {
        self.inner
            .as_mut()
            .ok_or(VideoError::SourceNotFound(self.id))?
            .control(cmd)
    }

    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        let now = Instant::now();
        if self.inner.is_none() && now >= self.retry {
            self.inner = (self.open)().ok();
            self.new_frame_at = now;
            self.retry = now + Duration::from_secs(2);
            self.telemetry.health = if self.inner.is_some() {
                SourceHealth::Connecting
            } else {
                SourceHealth::Disconnected
            };
        }
        if let Some(inner) = &mut self.inner {
            let frame = inner.poll_frame(tick);
            self.telemetry = inner.telemetry();
            let failed = matches!(
                self.telemetry.health,
                SourceHealth::Disconnected | SourceHealth::Error(_)
            );
            let stalled = frame.is_none()
                && self.telemetry.health != SourceHealth::Connecting
                && now.duration_since(self.new_frame_at) > Duration::from_millis(1_500);
            if (failed || stalled) && inner.reconnect_on_failure() {
                inner.shutdown();
                self.inner = None;
                self.telemetry.health = SourceHealth::Disconnected;
                self.retry = now + Duration::from_secs(2);
            } else if !failed && let Some(frame) = frame {
                self.telemetry.health = SourceHealth::Ready;
                self.new_frame_at = now;
                self.last = Some(frame);
            }
        }
        self.last.clone()
    }

    fn telemetry(&self) -> SourceTelemetry {
        self.telemetry.clone()
    }

    fn shutdown(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            inner.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AlphaMode, ClockMode, Colorimetry, FrameInfo, MasterClock, PixelFormat, Rational};
    use std::sync::atomic::{AtomicBool, Ordering};

    const RATE: FrameRate = FrameRate { num: 60, den: 1 };

    #[test]
    fn camera_modes_match_explicit_requests_then_choose_the_nearest() {
        let mode = |width, height, num, encoding: &str| CaptureFormatDescriptor {
            width,
            height,
            fps: FrameRate { num, den: 1 },
            wire_encoding: encoding.into(),
        };
        let formats = [
            mode(3840, 2160, 15, "NV12"),
            mode(1920, 1080, 30, "NV12"),
            mode(1280, 720, 60, "MJPG"),
            mode(1280, 720, 60, "YUY2"),
        ];
        assert_eq!(
            select_camera_format(&formats, Some(1280), Some(720), Some(RATE), Some("mjpeg")),
            Some(&formats[2])
        );
        assert_eq!(
            select_camera_format(&formats, Some(1280), None, Some(RATE), None),
            Some(&formats[3])
        );
        assert_eq!(
            select_camera_format(&formats, Some(1900), Some(1080), Some(RATE), Some("NV12")),
            Some(&formats[1])
        );
        assert_eq!(
            select_camera_format(&formats, None, None, None, None),
            Some(&formats[1])
        );
        assert_eq!(select_camera_format(&[], None, None, None, None), None);
    }

    #[derive(Debug, Clone, Default)]
    struct MockScreen {
        disconnected: Arc<AtomicBool>,
    }

    impl ScreenCaptureBackend for MockScreen {
        fn enumerate_displays(&self) -> Result<Vec<DisplayCaptureDescriptor>, VideoError> {
            Ok(vec![DisplayCaptureDescriptor {
                index: 0,
                name: "Studio display".into(),
                width: 8,
                height: 4,
                is_primary: true,
                backend: "mock",
            }])
        }

        fn enumerate_windows(&self) -> Result<Vec<WindowCaptureDescriptor>, VideoError> {
            Ok(vec![WindowCaptureDescriptor {
                title: "Studio window".into(),
                handle: 42,
                app_name: "Studio".into(),
                backend: "mock",
            }])
        }

        fn open_screen_source(
            &self,
            id: InputId,
            target: &ScreenCaptureTarget,
            _cursor: bool,
            pool: Arc<FrameBufferPool>,
        ) -> Result<Box<dyn VideoSource>, VideoError> {
            if self.disconnected.load(Ordering::Relaxed)
                || !matches!(
                    target,
                    ScreenCaptureTarget::Display(0)
                        | ScreenCaptureTarget::Window {
                            handle_hint: Some(42),
                            ..
                        }
                )
            {
                return Err(capture_error("mock", "Target unavailable"));
            }
            Ok(Box::new(MockScreenSource {
                id,
                pool,
                disconnected: self.disconnected.clone(),
            }))
        }
    }

    #[derive(Debug)]
    struct MockScreenSource {
        id: InputId,
        pool: Arc<FrameBufferPool>,
        disconnected: Arc<AtomicBool>,
    }

    impl VideoSource for MockScreenSource {
        fn id(&self) -> InputId {
            self.id
        }

        fn capabilities(&self) -> SourceCapabilities {
            SourceCapabilities::still(false, true)
        }

        fn control(&mut self, _: SourceControl) -> Result<(), VideoError> {
            Err(self.unsupported("transport"))
        }

        fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
            if self.disconnected.load(Ordering::Relaxed) {
                return None;
            }
            self.pool
                .render_frame(
                    FrameInfo {
                        source_id: Some(self.id),
                        sequence: tick.tick_index,
                        pts: tick.pts,
                        duration: Rational::frame_period(RATE),
                        width: 8,
                        height: 4,
                        format: PixelFormat::Bgra8,
                        colorimetry: Colorimetry::SRGB_FULL,
                        alpha: AlphaMode::Opaque,
                    },
                    |planes| {
                        planes.plane_bytes_mut(0).unwrap().fill(45);
                        Ok(())
                    },
                )
                .ok()
        }

        fn telemetry(&self) -> SourceTelemetry {
            SourceTelemetry {
                health: if self.disconnected.load(Ordering::Relaxed) {
                    SourceHealth::Disconnected
                } else {
                    SourceHealth::Ready
                },
                ..SourceTelemetry::default()
            }
        }

        fn shutdown(&mut self) {}
    }

    #[test]
    fn mock_screen_reconnects_and_recycles_bgra_at_production_cadence() {
        let backend = MockScreen::default();
        let display = backend.enumerate_displays().unwrap().pop().unwrap();
        let window = backend.enumerate_windows().unwrap().pop().unwrap();
        let serialized_display = serde_json::to_string(&display).unwrap();
        let deserialized_display: DisplayCaptureDescriptor =
            serde_json::from_str(&serialized_display).unwrap();
        assert_eq!(display, deserialized_display);
        for target in [
            ScreenCaptureTarget::Display(display.index),
            ScreenCaptureTarget::Window {
                title_hint: window.title,
                handle_hint: Some(window.handle),
            },
        ] {
            let pool = Arc::new(FrameBufferPool::default());
            let mock = backend.clone();
            let buffers = pool.clone();
            let id = InputId::new();
            let mut source = ResilientCapture::new(id, move || {
                mock.open_screen_source(id, &target, true, buffers.clone())
            });
            let mut clock = MasterClock::new(RATE, ClockMode::ManualStep);
            for _ in 0..4 {
                source.poll_frame(clock.advance_tick()).unwrap();
            }
            let allocated = pool.allocated_bytes();
            let first_idx = clock.current_tick() + 1;
            for index in first_idx..first_idx + 120 {
                let frame = source.poll_frame(clock.advance_tick()).unwrap();
                assert_eq!(frame.sequence, index);
                assert_eq!(frame.format, PixelFormat::Bgra8);
                assert_eq!(
                    frame
                        .cpu_planes()
                        .unwrap()
                        .plane_layout(0)
                        .unwrap()
                        .stride_bytes,
                    256
                );
            }
            assert_eq!(pool.allocated_bytes(), allocated);
            backend.disconnected.store(true, Ordering::Relaxed);
            assert_eq!(
                source.poll_frame(clock.advance_tick()).unwrap().sequence,
                first_idx + 119
            );
            assert_eq!(source.telemetry().health, SourceHealth::Disconnected);
            backend.disconnected.store(false, Ordering::Relaxed);
            source.retry = Instant::now();
            let tick = clock.advance_tick();
            assert_eq!(source.poll_frame(tick).unwrap().sequence, tick.tick_index);
            assert_eq!(source.telemetry().health, SourceHealth::Ready);
        }
    }

    #[test]
    fn windows_displays_use_ddagrab() {
        let (destination, options) =
            windows_screen_input(&ScreenCaptureTarget::Display(0), "60/1", "1", true).unwrap();
        assert_eq!(options, args(&["-f", "lavfi"]));
        assert_eq!(
            destination,
            "ddagrab=output_idx=0:framerate=60/1:draw_mouse=1:dup_frames=true,hwdownload,format=bgra"
        );

        let (destination, options) =
            windows_screen_input(&ScreenCaptureTarget::Display(1), "60000/1001", "0", true)
                .unwrap();
        assert_eq!(options, args(&["-f", "lavfi"]));
        assert_eq!(
            destination,
            "ddagrab=output_idx=1:framerate=60000/1001:draw_mouse=0:dup_frames=true,hwdownload,format=bgra"
        );
    }

    #[test]
    fn windows_display_fallback_requires_primary_monitor() {
        let (destination, options) =
            windows_screen_input(&ScreenCaptureTarget::Display(0), "60/1", "0", false).unwrap();
        assert_eq!(destination, "desktop");
        assert_eq!(
            options,
            args(&["-f", "gdigrab", "-draw_mouse", "0", "-framerate", "60/1"])
        );

        let error =
            windows_screen_input(&ScreenCaptureTarget::Display(1), "60/1", "0", false).unwrap_err();
        assert!(error.to_string().contains("ddagrab"));
    }

    #[test]
    fn windows_uses_gdigrab_for_window_title_and_handle() {
        for (handle_hint, expected) in [(None, "title=Studio Window"), (Some(42), "hwnd=42")] {
            let (destination, options) = windows_screen_input(
                &ScreenCaptureTarget::Window {
                    title_hint: "Studio Window".into(),
                    handle_hint,
                },
                "60/1",
                "1",
                true,
            )
            .unwrap();
            assert_eq!(destination, expected);
            assert_eq!(
                options,
                args(&["-f", "gdigrab", "-draw_mouse", "1", "-framerate", "60/1"])
            );
        }
    }
}
