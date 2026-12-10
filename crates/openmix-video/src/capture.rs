use std::{
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

use openmix_core::{
    InputId, InputSourceConfig, InputState, ProductionSettings, ScreenCaptureTarget, SourceHealth,
};

use crate::{
    AudioIngestStream, CaptureDeviceBackend, CaptureDeviceDescriptor, ClockTick, FfmpegCliBackend,
    FrameBufferPool, MediaFileSource, ScreenCaptureBackend, SourceCapabilities, SourceControl,
    SourceTelemetry, VideoError, VideoFrame, VideoSource,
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
        let mut production = self.production.clone();
        production.width = width.unwrap_or(production.width);
        production.height = height.unwrap_or(production.height);
        production.frame_rate = fps.unwrap_or(production.frame_rate);
        crate::clock::validate_rate(production.frame_rate)?;
        let rate = production.frame_rate;
        let mut options = args(&["-f", if cfg!(windows) { "dshow" } else { "v4l2" }]);
        if width.is_some() || height.is_some() {
            options.extend(args(&[
                "-video_size",
                &format!("{}x{}", production.width, production.height),
            ]));
        }
        if fps.is_some() {
            options.extend(args(&["-framerate", &format!("{}/{}", rate.num, rate.den)]));
        }
        if let Some(pixel_format) = pixel_format {
            let value = match pixel_format.to_ascii_lowercase().as_str() {
                "yuy2" | "yuyv" => "yuyv422".into(),
                "uyvy" => "uyvy422".into(),
                "mjpg" => "mjpeg".into(),
                value => value.to_owned(),
            };
            options.extend(args(&[
                if cfg!(windows) {
                    "-pixel_format"
                } else {
                    "-input_format"
                },
                &value,
            ]));
        }
        let destination = if cfg!(windows) {
            format!("video={device_id}")
        } else {
            device_id.clone()
        };
        if !cfg!(any(windows, target_os = "linux")) {
            return Err(capture_error(device_id, "camera adapter unavailable"));
        }
        Ok(Box::new(MediaFileSource::capture_input(
            id,
            destination,
            options,
            self.ffmpeg.clone(),
            &production,
            pool,
        )))
    }
}

impl ScreenCaptureBackend for PlatformCaptureBackend {
    fn open_screen_source(
        &self,
        id: InputId,
        target: &ScreenCaptureTarget,
        capture_cursor: bool,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        let cursor = if capture_cursor { "1" } else { "0" };
        let rate = self.production.frame_rate;
        let fps = format!("{}/{}", rate.num, rate.den);
        let (destination, options) = if cfg!(windows) {
            let has_ddagrab =
                matches!(target, ScreenCaptureTarget::Display(_)) && self.ffmpeg.supports_ddagrab();
            windows_screen_input(target, &fps, cursor, has_ddagrab)?
        } else if cfg!(target_os = "linux") {
            let display = std::env::var("DISPLAY")
                .map_err(|_| capture_error("display", "X11 display unavailable"))?;
            let mut options = args(&["-f", "x11grab", "-draw_mouse", cursor, "-framerate", &fps]);
            let destination = match target {
                ScreenCaptureTarget::Display(index) => format!(
                    "{}.{}",
                    display.split('.').next().unwrap_or(&display),
                    index
                ),
                ScreenCaptureTarget::Window {
                    handle_hint: Some(handle),
                    ..
                } => {
                    options.extend(args(&["-window_id", &handle.to_string()]));
                    display
                }
                ScreenCaptureTarget::Window { .. } => {
                    return Err(capture_error("window", "X11 window ID required"));
                }
            };
            (destination, options)
        } else {
            return Err(capture_error("display", "screen adapter unavailable"));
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
}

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

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

fn capture_error(device: &str, detail: &str) -> VideoError {
    VideoError::DeviceOpenFailed {
        device_id: crate::redact_media_url(device),
        detail: detail.into(),
    }
}

#[cfg(target_os = "linux")]
fn platform_devices(_: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    let mut devices = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            name.strip_prefix("video")?.parse::<u32>().ok()?;
            let sysfs = std::path::Path::new("/sys/class/video4linux")
                .join(name)
                .join("name");
            let display_name =
                std::fs::read_to_string(sysfs).map_or_else(|_| name.into(), |s| s.trim().into());
            Some(CaptureDeviceDescriptor {
                device_id: entry.path().display().to_string(),
                display_name,
                backend: "v4l2",
                formats: Vec::new(),
            })
        })
        .collect::<Vec<_>>();
    devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    devices
}

#[cfg(windows)]
fn platform_devices(backend: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    use std::{io::Read, process::Stdio, sync::atomic::AtomicBool};
    let mut cmd = backend.ffmpeg();
    cmd.args([
        "-hide_banner",
        "-list_devices",
        "true",
        "-f",
        "dshow",
        "-i",
        "dummy",
    ])
    .stderr(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };
    let stderr = child.stderr.take().expect("piped dshow");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.take(512 * 1024).read_to_string(&mut text);
        text
    });
    let _ = crate::ffmpeg::wait_child(
        &mut child,
        Duration::from_millis(2000),
        &AtomicBool::new(false),
    );
    reader
        .join()
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (_, quoted) = line.split_once('"')?;
            let (name, kind) = quoted.split_once('"')?;
            kind.contains("(video)").then(|| CaptureDeviceDescriptor {
                device_id: name.into(),
                display_name: name.into(),
                backend: "directshow-bridge",
                formats: Vec::new(),
            })
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_devices(_: &FfmpegCliBackend) -> Vec<CaptureDeviceDescriptor> {
    Vec::new()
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
            let reconnect = matches!(
                self.telemetry.health,
                SourceHealth::Disconnected | SourceHealth::Error(_)
            ) || (frame.is_none()
                && now.duration_since(self.new_frame_at) > Duration::from_millis(1_500));
            if reconnect {
                inner.shutdown();
                self.inner = None;
                self.telemetry.health = SourceHealth::Disconnected;
                self.retry = now + Duration::from_secs(2);
            } else if let Some(frame) = frame {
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
