use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use openmix_core::{
    FrameRate, InputId, InputState, PlaylistEntry, ProductionSettings, SourceHealth, StreamProtocol,
};
use serde::Deserialize;

use crate::{
    AlphaMode, AudioBridgeFactory, AudioIngestStream, ClockTick, Colorimetry, EncoderPreference,
    FrameBufferPool, FrameInfo, FramePacer, FrameQueue, HwDecoderKind, MediaQueue, PixelFormat,
    QueuePolicy, Rational, RationalTimestamp, SourceCapabilities, SourceControl, SourceTelemetry,
    StillImageSource, VideoCodec, VideoError, VideoEvent, VideoFrame, VideoSource,
    frame_rates::FPS_30, source::Transport,
};

#[derive(Debug, Clone, Default)]
pub struct FfmpegPaths {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
}

type VerifiedEncoders =
    HashMap<(EncoderPreference, VideoCodec), Arc<parking_lot::Mutex<Option<&'static str>>>>;

#[derive(Debug, Clone)]
pub struct FfmpegCliBackend {
    pub(crate) ffmpeg: PathBuf,
    pub(crate) ffprobe: PathBuf,
    #[cfg(windows)]
    has_ddagrab: Arc<std::sync::OnceLock<bool>>,
    pub(crate) verified_encoders: Arc<parking_lot::Mutex<VerifiedEncoders>>,
}

impl FfmpegCliBackend {
    #[must_use]
    pub fn new(paths: FfmpegPaths) -> Self {
        Self {
            ffmpeg: find_binary(paths.ffmpeg, "ffmpeg", "OPENMIX_FFMPEG_PATH"),
            ffprobe: find_binary(paths.ffprobe, "ffprobe", "OPENMIX_FFPROBE_PATH"),
            #[cfg(windows)]
            has_ddagrab: Arc::default(),
            verified_encoders: Arc::default(),
        }
    }

    pub fn probe() -> Result<Self, VideoError> {
        Self::probe_with_paths(FfmpegPaths::default())
    }

    pub fn probe_with_paths(paths: FfmpegPaths) -> Result<Self, VideoError> {
        let backend = Self::new(paths);
        let cancelled = AtomicBool::new(false);
        for path in [&backend.ffmpeg, &backend.ffprobe] {
            if capture(
                command(path).arg("-version"),
                Duration::from_secs(2),
                &cancelled,
            )
            .is_none()
            {
                return Err(unavailable("ffmpeg or ffprobe is missing or unusable"));
            }
        }
        Ok(backend)
    }

    pub(crate) fn ffmpeg(&self) -> Command {
        command(&self.ffmpeg)
    }

    #[cfg(windows)]
    pub(crate) fn supports_ddagrab(&self) -> bool {
        if let Some(&supported) = self.has_ddagrab.get() {
            return supported;
        }
        let Some(bytes) = capture(
            self.ffmpeg().args(["-hide_banner", "-filters"]),
            Duration::from_secs(2),
            &AtomicBool::new(false),
        ) else {
            return false;
        };
        let supported = String::from_utf8_lossy(&bytes)
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some("ddagrab"));
        *self.has_ddagrab.get_or_init(|| supported)
    }

    #[must_use]
    pub fn supports_protocol(&self, protocol: &str) -> bool {
        capture(
            self.ffmpeg().args(["-hide_banner", "-protocols"]),
            Duration::from_secs(2),
            &AtomicBool::new(false),
        )
        .is_some_and(|bytes| {
            String::from_utf8_lossy(&bytes)
                .lines()
                .any(|line| line.trim() == protocol)
        })
    }

    pub fn probe_media(&self, target: &str) -> Result<MediaMetadata, VideoError> {
        self.probe_media_cancel(target, &AtomicBool::new(false))
    }

    pub(crate) fn probe_media_cancel(
        &self,
        target: &str,
        cancelled: &AtomicBool,
    ) -> Result<MediaMetadata, VideoError> {
        let mut cmd = command(&self.ffprobe);
        cmd.args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-i",
            target,
        ]);
        let json = capture(&mut cmd, Duration::from_secs(5), cancelled)
            .ok_or_else(|| probe_error(target, "ffprobe failed or timed out"))?;
        let info: Probe = serde_json::from_slice(&json)
            .map_err(|_| probe_error(target, "invalid probe response"))?;
        let video = info.streams.iter().find(|stream| {
            stream.codec_type == "video"
                && stream
                    .disposition
                    .as_ref()
                    .is_none_or(|value| value.attached_pic == 0)
        });
        let audio = info
            .streams
            .iter()
            .find(|stream| stream.codec_type == "audio");
        let duration = info
            .format
            .duration
            .as_deref()
            .and_then(decimal_ms)
            .unwrap_or(0);
        let mut rate = video
            .and_then(|s| {
                s.avg_frame_rate
                    .as_deref()
                    .and_then(parse_rate)
                    .or_else(|| s.r_frame_rate.as_deref().and_then(parse_rate))
            })
            .unwrap_or(FPS_30);
        let deinterlace = video
            .and_then(|s| s.field_order.as_deref())
            .is_some_and(|order| matches!(order, "tt" | "bb" | "tb" | "bt"));
        if deinterlace {
            rate.num = rate.num.saturating_mul(2);
        }
        Ok(MediaMetadata {
            width: video.and_then(|s| s.width).unwrap_or(0),
            height: video.and_then(|s| s.height).unwrap_or(0),
            rate,
            duration_ms: duration,
            audio_tracks: info
                .streams
                .iter()
                .filter(|s| s.codec_type == "audio")
                .count(),
            audio_channels: audio.and_then(|s| s.channels).unwrap_or(0).min(16),
            audio_sample_rate: audio
                .and_then(|s| s.sample_rate.as_deref())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            alpha: video.and_then(|s| s.pix_fmt.as_deref()).is_some_and(|p| {
                p.starts_with("yuva")
                    || p.starts_with("gbrap")
                    || matches!(p, "rgba" | "bgra" | "argb" | "abgr")
            }) || video.is_some_and(|s| {
                s.tags
                    .iter()
                    .any(|(k, v)| v.as_str() == Some("1") && k.eq_ignore_ascii_case("alpha_mode"))
            }),
            codec_name: video.and_then(|s| s.codec_name.clone()),
            audio_codec_name: audio.and_then(|s| s.codec_name.clone()),
            deinterlace,
        })
    }
}

fn parse_rate(raw: &str) -> Option<FrameRate> {
    let (num, den) = raw.split_once('/')?;
    let rate = FrameRate {
        num: num.parse().ok()?,
        den: den.parse().ok()?,
    };
    crate::clock::validate_rate(rate).ok().map(|()| rate)
}

fn decimal_ms(raw: &str) -> Option<u64> {
    let (s, part) = raw.split_once('.').unwrap_or((raw, ""));
    let whole = s.parse::<u64>().ok()?.checked_mul(1_000)?;
    let mut millis = 0;
    for (i, digit) in part.bytes().take(3).enumerate() {
        if !digit.is_ascii_digit() {
            return None;
        }
        millis += u64::from(digit - b'0') * [100, 10, 1][i];
    }
    whole.checked_add(millis)
}

#[derive(Debug, Default, Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Probe {
    #[serde(default)]
    format: ProbeFormat,
    #[serde(default)]
    streams: Vec<ProbeStream>,
}

#[derive(Debug, Deserialize)]
struct ProbeStream {
    codec_type: String,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    pix_fmt: Option<String>,
    channels: Option<u8>,
    sample_rate: Option<String>,
    field_order: Option<String>,
    disposition: Option<Disposition>,
    #[serde(default)]
    tags: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct Disposition {
    attached_pic: u8,
}

#[derive(Debug, Clone)]
pub struct MediaMetadata {
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub duration_ms: u64,
    pub audio_tracks: usize,
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
    pub alpha: bool,
    pub codec_name: Option<String>,
    pub audio_codec_name: Option<String>,
    pub deinterlace: bool,
}

fn find_binary(explicit: Option<PathBuf>, name: &str, variable: &str) -> PathBuf {
    let executable = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    explicit
        .or_else(|| std::env::var_os(variable).map(PathBuf::from))
        .or_else(|| {
            let bundled = std::env::current_exe()
                .ok()?
                .parent()?
                .join("ffmpeg")
                .join(&executable);
            bundled.is_file().then_some(bundled)
        })
        .unwrap_or_else(|| PathBuf::from(executable))
}

pub(crate) fn command(path: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub(crate) fn capture(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Vec<u8>> {
    capture_result(cmd, timeout, cancel).ok()
}

pub(crate) enum CaptureFailure {
    Exit,
    Unknown,
}

pub(crate) fn capture_result(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, CaptureFailure> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| CaptureFailure::Unknown)?;
    let stdout = child.stdout.take().expect("piped command output");
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stdout = stdout;
        if (&mut stdout)
            .take(8 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return Vec::new();
        }
        let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        bytes
    });
    let result = wait_child_result(&mut child, timeout, cancel);
    let output = reader.join().map_err(|_| CaptureFailure::Unknown)?;
    result.map(|()| output)
}

// Device-list commands print to stderr and normally exit with an input error.
// A killed or truncated command cannot establish that a device is absent.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn device_listing(cmd: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    const LIMIT: u64 = 512 * 1024;
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stderr = child.stderr.take()?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= LIMIT).then_some(bytes)
    });
    let result = wait_child_result(&mut child, timeout, &AtomicBool::new(false));
    let bytes = reader.join().ok()??;
    match result {
        Ok(()) | Err(CaptureFailure::Exit) => Some(bytes),
        Err(CaptureFailure::Unknown) => None,
    }
}

#[cfg(all(test, unix))]
#[test]
fn camera_listing_ignores_partial_stderr_on_timeout() {
    let run = |script: &str| {
        device_listing(
            Command::new("sh").args(["-c", script]),
            Duration::from_millis(200),
        )
    };
    assert_eq!(run("echo camera >&2; exit 1"), Some(b"camera\n".to_vec()));
    assert_eq!(run("echo camera >&2; exec sleep 3"), None);
}

fn wait_child_result(
    child: &mut Child,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(), CaptureFailure> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()).ok_or(CaptureFailure::Exit),
            Err(_) => break,
            Ok(None) => {}
        }
        if cancel.load(Ordering::Relaxed) || start.elapsed() >= timeout {
            break;
        }
        thread::sleep(Duration::from_millis(4));
    }
    kill_child(child);
    Err(CaptureFailure::Unknown)
}

pub(crate) fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn unavailable(reason: &str) -> VideoError {
    VideoError::BackendUnavailable {
        backend: "ffmpeg-cli",
        reason: reason.into(),
    }
}

fn probe_error(target: &str, reason: &str) -> VideoError {
    VideoError::MediaProbeFailed {
        redacted_target: crate::redact_media_url(target),
        reason: reason.into(),
    }
}

#[derive(Clone)]
struct DecodeTarget {
    destination: String,
    options: Vec<OsString>,
    live: bool,
}

impl std::fmt::Debug for DecodeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodeTarget")
            .field("destination", &crate::redact_media_url(&self.destination))
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct DecodeSession {
    child: Child,
    native_loop: bool,
    frames: Arc<FrameQueue>,
    audio: Arc<MediaQueue<Vec<f32>>>,
    cancel: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
    count: Arc<AtomicU64>,
    finished: Arc<AtomicBool>,
    missing_audio: Arc<AtomicBool>,
    last_frame: Instant,
}

impl Drop for DecodeSession {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.frames.close();
        self.audio.close();
        kill_child(&mut self.child);
        for thread in self.readers.drain(..) {
            let _ = thread.join();
        }
    }
}

#[derive(Debug)]
pub struct MediaFileSource {
    id: InputId,
    backend: FfmpegCliBackend,
    target: DecodeTarget,
    capture_default_options: Option<Vec<OsString>>,
    metadata: MediaMetadata,
    pool: Arc<FrameBufferPool>,
    transport: Transport,
    audio_bridge: Option<Arc<dyn AudioBridgeFactory>>,
    audio: Option<Box<dyn AudioIngestStream>>,
    session: Option<DecodeSession>,
    stats: SourceTelemetry,
    pacer: FramePacer,
    held: Option<Arc<VideoFrame>>,
    retry_at: Instant,
    retries: u32,
    ordinal: u64,
    audio_pending: Option<(Vec<f32>, usize)>,
    audio_budget: u64,
    audio_start_us: Option<i64>,
    reference_clock: Option<Arc<dyn crate::ReferenceClock>>,
    av_sync: crate::AvSyncController,
    live_anchored: bool,
    decoder_candidates: Vec<HwDecoderKind>,
    events: Option<crossbeam_channel::Sender<VideoEvent>>,
    disconnect: crate::OnDisconnectBehavior,
}

pub type AudioOnlyFileSource = MediaFileSource;
pub type NetworkStreamSource = MediaFileSource;

impl MediaFileSource {
    pub fn open(
        id: InputId,
        path: &str,
        backend: FfmpegCliBackend,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Self, VideoError> {
        Self::open_cancellable(id, path, backend, pool, &AtomicBool::new(false))
    }

    pub(crate) fn open_cancellable(
        id: InputId,
        path: &str,
        backend: FfmpegCliBackend,
        pool: Arc<FrameBufferPool>,
        cancel: &AtomicBool,
    ) -> Result<Self, VideoError> {
        let metadata = backend.probe_media_cancel(path, cancel)?;
        if metadata.width == 0 && metadata.audio_tracks == 0 {
            return Err(probe_error(path, "no decodable media"));
        }
        Ok(Self::from_target(
            id,
            backend,
            DecodeTarget {
                destination: path.into(),
                options: vec![],
                live: false,
            },
            metadata,
            pool,
        ))
    }

    fn from_target(
        id: InputId,
        backend: FfmpegCliBackend,
        target: DecodeTarget,
        metadata: MediaMetadata,
        pool: Arc<FrameBufferPool>,
    ) -> Self {
        let mut transport = Transport::new(metadata.duration_ms);
        if target.live {
            transport.state = InputState::Running;
        }
        let stats = SourceTelemetry {
            health: if target.live {
                SourceHealth::Connecting
            } else {
                SourceHealth::Buffering
            },
            width: metadata.width,
            height: metadata.height,
            nominal_fps: Some(metadata.rate),
            codec_name: metadata
                .codec_name
                .clone()
                .or_else(|| metadata.audio_codec_name.clone()),
            ..SourceTelemetry::default()
        };
        Self {
            id,
            backend,
            target,
            capture_default_options: None,
            metadata,
            pool,
            transport,
            audio_bridge: None,
            audio: None,
            session: None,
            stats,
            pacer: FramePacer::default(),
            held: None,
            retry_at: Instant::now(),
            retries: 0,
            ordinal: 0,
            audio_pending: None,
            audio_budget: 0,
            audio_start_us: None,
            reference_clock: None,
            av_sync: crate::AvSyncController::default(),
            live_anchored: false,
            decoder_candidates: vec![HwDecoderKind::Software],
            events: None,
            disconnect: crate::OnDisconnectBehavior::HoldLastFrame,
        }
    }

    pub fn network(
        id: InputId,
        protocol: StreamProtocol,
        url: &str,
        latency_ms: u32,
        backend: FfmpegCliBackend,
        production: &ProductionSettings,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Self, VideoError> {
        let mut target = DecodeTarget {
            destination: url.into(),
            options: vec![],
            live: true,
        };
        match protocol {
            StreamProtocol::Srt => {
                target.destination = crate::streaming::srt_url(url, None, None, None, latency_ms)?;
            }
            StreamProtocol::Rtsp => {
                target.options.extend([
                    "-rtsp_transport".into(),
                    if url.contains("rtsp_transport=udp") {
                        "udp"
                    } else {
                        "tcp"
                    }
                    .into(),
                ]);
            }
            StreamProtocol::Rtmp | StreamProtocol::HttpHls => {}
            other => return Err(VideoError::PluginUnavailable(other)),
        }
        target.options.extend([
            "-rw_timeout".into(),
            "5000000".into(),
            "-probesize".into(),
            "32768".into(),
            "-analyzeduration".into(),
            "200000".into(),
        ]);
        Ok(Self::from_target(
            id,
            backend,
            target,
            live_metadata(production, true),
            pool,
        ))
    }

    pub(crate) fn capture_input(
        id: InputId,
        destination: String,
        options: Vec<OsString>,
        backend: FfmpegCliBackend,
        production: &ProductionSettings,
        pool: Arc<FrameBufferPool>,
    ) -> Self {
        Self::from_target(
            id,
            backend,
            DecodeTarget {
                destination,
                options,
                live: true,
            },
            live_metadata(production, false),
            pool,
        )
    }

    pub(crate) fn with_capture_default_options(mut self, options: Vec<OsString>) -> Self {
        self.capture_default_options = Some(options);
        self
    }

    #[must_use]
    pub fn with_audio_bridge(mut self, audio: Option<Arc<dyn AudioBridgeFactory>>) -> Self {
        self.audio_bridge = audio;
        self
    }

    #[must_use]
    pub fn with_reference_clock(mut self, clock: Option<Arc<dyn crate::ReferenceClock>>) -> Self {
        self.reference_clock = clock;
        self
    }

    #[must_use]
    pub fn with_decoder(
        mut self,
        requested: HwDecoderKind,
        events: Option<crossbeam_channel::Sender<VideoEvent>>,
    ) -> Self {
        self.decoder_candidates = crate::HwAccelProbe::decoder_candidates(requested);
        self.events = events;
        self
    }

    #[must_use]
    pub fn with_disconnect_behavior(mut self, behavior: crate::OnDisconnectBehavior) -> Self {
        self.disconnect = behavior;
        self
    }

    fn reset_session(&mut self) {
        if let Some(session) = self.session.take() {
            self.ordinal += session.count.load(Ordering::Relaxed);
            self.stats.frames_dropped_queue += session.frames.dropped();
        }
        self.pacer.reset();
        self.audio_pending = None;
        self.audio_budget = 0;
        self.audio_start_us = None;
        self.live_anchored = false;
        if let Some(audio) = &mut self.audio {
            audio.flush();
        }
    }

    fn file_position_us(&self) -> u64 {
        let position = self.transport.position_us;
        if self.session.as_ref().is_some_and(|s| s.native_loop)
            && let Some(duration) = self.transport.end_us()
        {
            return position % duration;
        }
        position
    }

    #[allow(clippy::too_many_lines)]
    fn start_session(&mut self) -> Result<(), VideoError> {
        if self.audio.is_none() && self.metadata.audio_tracks > 0 {
            self.audio = self
                .audio_bridge
                .as_ref()
                .and_then(|b| b.attach_input_ingest(self.id, 48_000, self.metadata.audio_channels));
        }
        let origin_us = if self.target.live {
            0
        } else {
            self.transport.position_us
        };
        let decoder = self.decoder_candidates[0];
        let listener = (self.audio.is_some() || self.metadata.width == 0)
            .then(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
            .transpose()
            .map_err(|_| unavailable("audio pipe could not bind"))?;
        let mut cmd = self.backend.ffmpeg();
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "2",
            "-filter_threads",
            "1",
        ]);
        if let Some(hw) = crate::hardware::decoder_name(decoder) {
            cmd.args(["-hwaccel", hw]);
        }
        if origin_us > 0 {
            cmd.args(["-ss", &format_seconds(origin_us)]);
        }
        if self.metadata.alpha && self.metadata.codec_name.as_deref() == Some("vp9") {
            cmd.args(["-c:v", "libvpx-vp9"]);
        }
        let native_loop = !self.target.live
            && self.transport.looping
            && self.transport.end_us().is_some()
            && self.transport.mark_in_ms.is_none()
            && self.transport.end_ms.is_none()
            && origin_us == 0;
        if native_loop {
            cmd.args(["-stream_loop", "-1"]);
        }
        cmd.args(&self.target.options)
            .args(["-i", &self.target.destination]);
        if self.metadata.width > 0 {
            let size = format!("{}:{}", self.metadata.width, self.metadata.height);
            let filter = if self.target.live {
                format!(
                    "scale={size},fps={}/{}",
                    self.metadata.rate.num, self.metadata.rate.den
                )
            } else if self.metadata.deinterlace {
                "yadif=mode=send_field".into()
            } else {
                "null".into()
            };
            cmd.args([
                "-map",
                "0:V:0",
                "-an",
                "-sn",
                "-vf",
                &filter,
                "-threads:v",
                "1",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdout(Stdio::piped());
        }
        if let Some(listener) = &listener {
            cmd.stderr(Stdio::piped());
            let endpoint = format!(
                "tcp://{}",
                listener
                    .local_addr()
                    .map_err(|_| unavailable("invalid audio pipe"))?
            );
            if self.transport.rate_milli() != 1_000 {
                let mut tempo = self.transport.rate_milli();
                let mut filters = Vec::new();
                while tempo > 2_000 {
                    filters.push("atempo=2.0".to_owned());
                    tempo /= 2;
                }
                while tempo < 500 {
                    filters.push("atempo=0.5".to_owned());
                    tempo *= 2;
                }
                filters.push(format!("atempo={}.{:03}", tempo / 1_000, tempo % 1_000));
                cmd.args(["-af", &filters.join(",")]);
            }
            cmd.args([
                "-map",
                "0:a:0?",
                "-vn",
                "-sn",
                "-ac",
                &self.metadata.audio_channels.to_string(),
                "-ar",
                "48000",
                "-f",
                "f32le",
                &endpoint,
            ]);
        }
        let child = cmd
            .spawn()
            .map_err(|_| unavailable("ffmpeg executable could not start"))?;
        let policy = if self.target.live {
            QueuePolicy::LiveDropOldest
        } else {
            QueuePolicy::FileBackpressure
        };
        let mut session = DecodeSession {
            child,
            native_loop,
            frames: Arc::new(FrameQueue::new(
                if self.target.live { 4 } else { 12 },
                policy,
            )),
            audio: Arc::new(MediaQueue::new(48, policy)),
            cancel: Arc::new(AtomicBool::new(false)),
            readers: Vec::new(),
            count: Arc::new(AtomicU64::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            missing_audio: Arc::new(AtomicBool::new(false)),
            last_frame: Instant::now(),
        };
        if let Some(stdout) = session.child.stdout.take() {
            let job = FrameReadJob {
                id: self.id,
                metadata: self.metadata.clone(),
                pool: self.pool.clone(),
                origin_us,
                ordinal: self.ordinal,
                frames: session.frames.clone(),
                cancel: session.cancel.clone(),
                count: session.count.clone(),
                finished: session.finished.clone(),
            };
            session
                .readers
                .push(thread::spawn(move || job.read(stdout)));
        }
        if let Some(listener) = listener {
            let queue = session.audio.clone();
            let cancel = session.cancel.clone();
            let finished = session.finished.clone();
            let audio_only = self.metadata.width == 0;
            let channels = self.metadata.audio_channels;
            session.readers.push(thread::spawn(move || {
                read_audio(&listener, &queue, &cancel, channels);
                if audio_only {
                    finished.store(true, Ordering::Release);
                }
            }));
        }
        if let Some(stderr) = session.child.stderr.take() {
            let missing = session.missing_audio.clone();
            session.readers.push(thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if line.contains("does not contain any stream") {
                        missing.store(true, Ordering::Release);
                    }
                }
            }));
        }
        self.stats.hw_decoder = Some(decoder);
        self.session = Some(session);
        Ok(())
    }

    fn deliver_audio(&mut self, dt_us: u64) {
        let Some(session) = &self.session else {
            return;
        };
        let channels = usize::from(self.metadata.audio_channels.max(1));
        self.audio_budget = self
            .audio_budget
            .saturating_add(dt_us.saturating_mul(48_000))
            .min(96_000_000_000);
        while self.audio_budget >= 1_000_000 {
            if self.audio_pending.is_none() {
                self.audio_pending = session.audio.pop().map(|data| (data, 0));
            }
            let Some((data, offset)) = &mut self.audio_pending else {
                break;
            };
            let count = (data.len() - *offset) / channels;
            let max_frames = usize::try_from(self.audio_budget / 1_000_000).unwrap_or(usize::MAX);
            let frames = count.min(max_frames);
            let accepted = self.audio.as_mut().map_or(frames, |sink| {
                sink.push_interleaved(&data[*offset..*offset + frames * channels])
            });
            if accepted == 0 {
                break;
            }
            *offset += accepted * channels;
            self.audio_budget -= u64::try_from(accepted).unwrap_or(0) * 1_000_000;
            if *offset >= data.len() {
                self.audio_pending = None;
            }
            self.stats.health = SourceHealth::Ready;
        }
    }

    fn retry(&mut self) {
        self.stats.health = SourceHealth::Disconnected;
        self.retries = self.retries.saturating_add(1);
        let backoff = (500 << self.retries.saturating_sub(1).min(5)).min(15_000);
        let jitter = crate::streaming::jitter_ms(self.ordinal ^ u64::from(self.retries));
        self.retry_at = Instant::now() + Duration::from_millis(backoff + jitter);
        if self.disconnect != crate::OnDisconnectBehavior::HoldLastFrame {
            let rgba = if self.disconnect == crate::OnDisconnectBehavior::OutputBlack {
                [0, 0, 0, 255]
            } else {
                [0; 4]
            };
            let production = ProductionSettings {
                width: self.metadata.width,
                height: self.metadata.height,
                frame_rate: self.metadata.rate,
                ..ProductionSettings::default()
            };
            let mut blank =
                crate::SyntheticSource::color(self.id, production, self.pool.clone(), rgba);
            self.held = blank.poll_frame(ClockTick {
                tick_index: 0,
                pts: crate::synthetic::ZERO_PTS,
                dt_us: 0,
                missed_ticks: 0,
            });
        }
    }

    fn fallback(&mut self) -> bool {
        if self.decoder_candidates.len() <= 1 {
            let Some(options) = self.capture_default_options.take() else {
                return false;
            };
            self.reset_session();
            self.target.options = options;
            self.stats.health = SourceHealth::Connecting;
            return true;
        }
        let requested = self.decoder_candidates.remove(0);
        if let Some(events) = &self.events {
            let _ = events.try_send(VideoEvent::HwAccelFallback {
                context: format!("input {}", self.id),
                requested: format!("{requested:?}"),
                selected: format!("{:?}", self.decoder_candidates[0]),
                reason: "decoder session failed before five frames".into(),
            });
        }
        self.transport.position_us = self.file_position_us();
        self.reset_session();
        true
    }
}

fn live_metadata(production: &ProductionSettings, audio: bool) -> MediaMetadata {
    MediaMetadata {
        width: production.width,
        height: production.height,
        rate: production.frame_rate,
        duration_ms: 0,
        audio_tracks: usize::from(audio),
        audio_channels: if audio { 2 } else { 0 },
        audio_sample_rate: 48_000,
        alpha: false,
        codec_name: None,
        audio_codec_name: None,
        deinterlace: false,
    }
}

pub(crate) fn format_seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

#[derive(Debug)]
struct FrameReadJob {
    id: InputId,
    metadata: MediaMetadata,
    pool: Arc<FrameBufferPool>,
    origin_us: u64,
    ordinal: u64,
    frames: Arc<FrameQueue>,
    cancel: Arc<AtomicBool>,
    count: Arc<AtomicU64>,
    finished: Arc<AtomicBool>,
}

impl FrameReadJob {
    fn read(self, input: impl Read) {
        let mut input = BufReader::with_capacity(128 * 1024, input);
        let rate = Rational::frame_period(self.metadata.rate);
        let mut index = 0u64;
        while !self.cancel.load(Ordering::Relaxed) {
            let offset = RationalTimestamp {
                ticks: i64::try_from(index).unwrap_or(i64::MAX),
                timebase: rate,
            }
            .to_micros();
            let info = FrameInfo {
                source_id: Some(self.id),
                sequence: self.ordinal + index,
                pts: RationalTimestamp::from_micros(
                    i64::try_from(self.origin_us)
                        .unwrap_or(i64::MAX)
                        .saturating_add(offset),
                ),
                duration: rate,
                width: self.metadata.width,
                height: self.metadata.height,
                format: PixelFormat::Rgba8,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: if self.metadata.alpha {
                    AlphaMode::Straight
                } else {
                    AlphaMode::Opaque
                },
            };
            let frame = self.pool.render_frame(info, |planes| {
                planes
                    .read_tight(&mut input)
                    .map_err(|_| unavailable("end of raw video pipe"))
            });
            match frame {
                Ok(frame) => {
                    index += 1;
                    self.count.store(index, Ordering::Relaxed);
                    if self
                        .frames
                        .push_interruptible(frame, || self.cancel.load(Ordering::Relaxed))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(VideoError::PoolExhausted { .. }) => thread::sleep(Duration::from_millis(4)),
                Err(_) => break,
            }
        }
        self.finished.store(true, Ordering::Release);
    }
}

fn read_audio(
    listener: &TcpListener,
    queue: &MediaQueue<Vec<f32>>,
    cancel: &AtomicBool,
    channels: u8,
) {
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    let mut socket = loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        match listener.accept() {
            Ok((socket, _)) => {
                if socket.set_nonblocking(false).is_err() {
                    return;
                }
                break socket;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(4));
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    };
    let mut pcm = vec![0; usize::from(channels.max(1)) * 4 * 240];
    while !cancel.load(Ordering::Relaxed) {
        let mut len = 0;
        while len < pcm.len() {
            match socket.read(&mut pcm[len..]) {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => break,
                Ok(count) => len += count,
            }
        }
        let samples: Vec<_> = pcm[..len]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        if !samples.is_empty()
            && queue
                .push_interruptible(samples, || cancel.load(Ordering::Relaxed))
                .is_err()
        {
            break;
        }
        if len < pcm.len() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HwAccelProbe;
    use std::{io::Write, net::TcpStream};

    #[test]
    fn full_file_loop_wraps_without_respawn_and_finishes_when_disabled() {
        let Some(backend) = crate::tests::ffmpeg() else {
            return;
        };
        let fixture = crate::tests::Fixture::new();
        let path = fixture.path().join("loop.mp4");
        capture(
            backend
                .ffmpeg()
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=64x64:r=25",
                    "-frames:v",
                    "10",
                    "-c:v",
                    "mpeg4",
                    "-threads:v",
                    "1",
                ])
                .arg(&path),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .expect("create loop fixture");
        let mut source = MediaFileSource::open(
            InputId::new(),
            path.to_str().unwrap(),
            backend,
            Arc::new(FrameBufferPool::default()),
        )
        .unwrap();
        source.control(SourceControl::SetLoop(true)).unwrap();
        source.control(SourceControl::Play).unwrap();
        let poll = |source: &mut MediaFileSource, dt_us| {
            source.poll_frame(ClockTick {
                tick_index: 0,
                pts: crate::synthetic::ZERO_PTS,
                dt_us,
                missed_ticks: 0,
            })
        };
        poll(&mut source, 0);
        let session = source.session.as_ref().unwrap();
        assert!(session.native_loop);
        let pid = session.child.id();
        assert_eq!(source.telemetry().duration_ms, 400);

        for index in 0..20 {
            let deadline = Instant::now() + Duration::from_secs(5);
            while poll(&mut source, 0).is_none_or(|frame| frame.sequence != index) {
                assert!(
                    Instant::now() < deadline,
                    "decoder stalled at frame {index}"
                );
                thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(source.session.as_ref().unwrap().child.id(), pid);
            assert_eq!(source.telemetry().position_ms, (index % 10) * 40);
            if index == 12 {
                source.control(SourceControl::SetLoop(false)).unwrap();
                assert_eq!(source.telemetry().position_ms, 80);
            }
            poll(&mut source, 40_000);
        }
        assert_eq!(source.telemetry().state, InputState::Completed);
        assert_eq!(source.telemetry().position_ms, 400);
        assert!(source.session.is_none());

        source.control(SourceControl::SetLoop(true)).unwrap();
        source.control(SourceControl::Restart).unwrap();
        poll(&mut source, 0);
        assert!(source.session.as_ref().unwrap().native_loop);
        source
            .control(SourceControl::SetMarkPoints {
                mark_in_ms: Some(0),
                mark_out_ms: Some(200),
            })
            .unwrap();
        assert!(source.session.is_none());
        poll(&mut source, 0);
        assert!(!source.session.as_ref().unwrap().native_loop);
    }

    #[test]
    fn backend_clones_reuse_verified_encoders() {
        let Ok(backend) = FfmpegCliBackend::probe() else {
            return;
        };
        let kind = EncoderPreference::Software;
        let codec = VideoCodec::H264;
        let cancel = AtomicBool::new(false);
        let mut clone = backend.clone();
        let selected = HwAccelProbe::new(backend)
            .verify_encoder(kind, codec, &cancel)
            .expect("FFmpeg software H.264 encoder");
        clone.ffmpeg =
            std::env::temp_dir().join(format!("openmix-unavailable-ffmpeg-{}", InputId::new()));
        let probe = HwAccelProbe::new(clone);
        assert_eq!(probe.verify_encoder(kind, codec, &cancel), Some(selected));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(probe.verify_encoder(kind, codec, &cancel), None);
    }

    #[test]
    fn pcm_reader_survives_delayed_loopback_writes() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let queue = MediaQueue::new(4, QueuePolicy::FileBackpressure);
        let cancel = AtomicBool::new(false);
        let first = [0.25_f32; 240];
        let second = [-0.5_f32; 125];
        let first_bytes = first.map(f32::to_le_bytes);
        let second_bytes = second.map(f32::to_le_bytes);
        sender.write_all(first_bytes.as_flattened()).unwrap();
        thread::scope(|scope| {
            let reader = scope.spawn(|| read_audio(&listener, &queue, &cancel, 1));
            let deadline = Instant::now() + Duration::from_secs(2);
            while queue.is_empty() && !reader.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(4));
            }
            thread::sleep(Duration::from_millis(40));
            let transfer = sender.write_all(second_bytes.as_flattened());
            drop(sender);
            reader.join().unwrap();
            transfer.unwrap();
            assert_eq!(queue.pop().as_deref(), Some(first.as_slice()));
            assert_eq!(queue.pop().as_deref(), Some(second.as_slice()));
            assert!(queue.is_empty());
        });
    }
}

impl VideoSource for MediaFileSource {
    fn id(&self) -> InputId {
        self.id
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            is_live: self.target.live,
            seekable: !self.target.live,
            has_video: self.metadata.width > 0,
            has_audio: self.metadata.audio_tracks > 0,
            supports_variable_rate: !self.target.live,
            is_playlist: false,
        }
    }

    fn control(&mut self, cmd: SourceControl) -> Result<(), VideoError> {
        if self.target.live {
            return Err(self.unsupported("media transport"));
        }
        let decoder_position = self.transport.position_us;
        let before = self.file_position_us();
        let previous_rate = self.transport.rate_milli();
        self.transport.position_us = before;
        if !self.transport.control(&cmd) {
            self.transport.position_us = decoder_position;
            return Err(self.unsupported("media transport"));
        }
        let marked_native_loop = self.session.as_ref().is_some_and(|s| s.native_loop)
            && (self.transport.mark_in_ms.is_some() || self.transport.end_ms.is_some());
        if before != self.transport.position_us
            || previous_rate != self.transport.rate_milli()
            || marked_native_loop
            || matches!(cmd, SourceControl::Seek { .. } | SourceControl::Restart)
        {
            self.reset_session();
            self.stats.health = SourceHealth::Buffering;
        } else {
            self.transport.position_us = decoder_position;
        }
        if matches!(cmd, SourceControl::Pause | SourceControl::Play) {
            self.audio_start_us = None;
        }
        Ok(())
    }

    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        if self.transport.state == InputState::Completed {
            return self.held.clone();
        }
        if self.session.is_none()
            && Instant::now() >= self.retry_at
            && !matches!(self.stats.health, SourceHealth::Error(_))
        {
            self.stats.health = SourceHealth::Connecting;
            if self.start_session().is_err() && !self.fallback() {
                if self.target.live {
                    self.retry();
                } else {
                    self.stats.health = SourceHealth::Error("media decoder could not start".into());
                }
            }
        }
        self.poll_session(tick);
        self.held.clone()
    }

    fn telemetry(&self) -> SourceTelemetry {
        let mut stats = self.stats.clone();
        self.transport.telemetry(&mut stats);
        stats.position_ms = self.file_position_us() / 1_000;
        stats.frames_decoded = self.ordinal
            + self
                .session
                .as_ref()
                .map_or(0, |s| s.count.load(Ordering::Relaxed));
        stats.frames_dropped_queue += self.session.as_ref().map_or(0, |s| s.frames.dropped());
        stats.frames_dropped_cadence += self.pacer.stats.frames_dropped_cadence;
        stats.frames_repeated_cadence += self.pacer.stats.frames_repeated_cadence;
        stats.av_resync_events = self.av_sync.resync_events;
        stats.frames_starved = self.pacer.stats.frames_starved;
        stats
    }

    fn shutdown(&mut self) {
        self.reset_session();
    }
}

impl MediaFileSource {
    #[allow(clippy::too_many_lines)]
    fn poll_session(&mut self, tick: ClockTick) {
        let Some(session) = &mut self.session else {
            return;
        };
        if self.target.live && session.missing_audio.load(Ordering::Acquire) {
            self.metadata.audio_tracks = 0;
            self.audio = None;
            self.reset_session();
            return;
        }
        let running = self.transport.state == InputState::Running;
        if self.target.live {
            let mut latest = None;
            while let Some(frame) = session.frames.pop() {
                self.stats.frames_dropped_cadence += u64::from(latest.is_some());
                latest = Some(frame);
            }
            if let Some(frame) = latest {
                session.last_frame = Instant::now();
                self.stats.health = SourceHealth::Ready;
                self.retries = 0;
                let action = compare_live_clock(
                    &mut self.av_sync,
                    &mut self.live_anchored,
                    &frame,
                    self.reference_clock
                        .as_deref()
                        .filter(|_| self.audio.is_some()),
                );
                match action {
                    crate::SyncAction::Present => self.held = Some(frame),
                    crate::SyncAction::Hold => self.stats.frames_repeated_cadence += 1,
                    crate::SyncAction::Drop => self.stats.frames_dropped_cadence += 1,
                    crate::SyncAction::Resync => {
                        session.frames.clear();
                        session.audio.clear();
                        self.audio_pending = None;
                        self.audio_budget = 0;
                        if let Some(audio) = &mut self.audio {
                            audio.flush();
                        }
                    }
                }
            }
        } else if running || self.stats.health != SourceHealth::Ready {
            let position = self.transport.position_us;
            let target = RationalTimestamp::from_micros(
                i64::try_from(position)
                    .unwrap_or(i64::MAX)
                    .saturating_add(1),
            );
            if let Some(frame) =
                self.pacer
                    .select_frame(&session.frames, target, self.metadata.rate)
            {
                if self
                    .held
                    .as_ref()
                    .is_none_or(|last| !Arc::ptr_eq(last, &frame))
                {
                    session.last_frame = Instant::now();
                }
                self.held = Some(frame);
                self.stats.health = SourceHealth::Ready;
            }
        }
        self.stats.frames_presented += u64::from(self.held.is_some());
        let finished = session.finished.load(Ordering::Acquire) && session.frames.is_empty();
        let failed = session
            .child
            .try_wait()
            .ok()
            .flatten()
            .is_some_and(|status| !status.success());
        let early_failure = failed && session.count.load(Ordering::Relaxed) < 5;
        let timeout = if self.target.destination.contains("://")
            && self.stats.health == SourceHealth::Connecting
        {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(1_500)
        };
        let disconnected = self.target.live && (finished || session.last_frame.elapsed() > timeout);
        let native_loop = session.native_loop;
        let capture_start_timeout = disconnected
            && self.capture_default_options.is_some()
            && session.count.load(Ordering::Relaxed) == 0;
        if (early_failure || capture_start_timeout) && self.fallback() {
            return;
        }
        if disconnected {
            self.reset_session();
            self.retry();
            return;
        }
        if failed && self.stats.health != SourceHealth::Ready {
            self.stats.health = SourceHealth::Error("media decoder failed".into());
        }
        if running {
            self.deliver_audio(tick.dt_us);
            if self.stats.health == SourceHealth::Ready && !self.target.live {
                let dt = self.file_elapsed(tick.dt_us);
                self.advance_file(dt, native_loop, finished);
            }
        }
    }

    fn advance_file(&mut self, dt_us: u64, native_loop: bool, finished: bool) {
        if native_loop {
            // Raw video PTS continue increasing across repeats. Only the reported
            // position wraps, and disabling loop takes effect at the next boundary.
            let before = self.transport.position_us;
            self.transport.advance_position(dt_us);
            let wrapped = self
                .transport
                .end_us()
                .is_some_and(|duration| before / duration != self.transport.position_us / duration);
            if !finished && (self.transport.looping || !wrapped) {
                return;
            }
        } else if self.transport.advance(dt_us) {
            self.reset_session();
            return;
        } else if !finished || self.metadata.duration_ms != 0 {
            return;
        }
        self.transport.finish();
        self.reset_session();
    }

    fn file_elapsed(&mut self, fallback_dt: u64) -> u64 {
        let Some(clock) = self
            .reference_clock
            .as_ref()
            .filter(|_| self.audio.is_some())
        else {
            return fallback_dt;
        };
        let latency = i64::from(clock.output_latency_samples()) * 1_000_000
            / i64::from(clock.sample_rate().max(1));
        let now = clock.now_pts_us().saturating_sub(latency);
        let previous = self.audio_start_us.replace(now).unwrap_or(now);
        u64::try_from(now.saturating_sub(previous)).unwrap_or(0)
    }
}

#[derive(Debug)]
pub struct PlaylistSource {
    id: InputId,
    order: Vec<usize>,
    index: usize,
    item: Box<dyn VideoSource>,
    image_transport: Option<Transport>,
    init: PlaylistOpen,
    looping: bool,
    rate: f32,
    marks: (Option<u64>, Option<u64>),
}

impl PlaylistSource {
    pub fn open(
        id: InputId,
        items: Vec<PlaylistEntry>,
        shuffle: bool,
        backend: FfmpegCliBackend,
        pool: Arc<FrameBufferPool>,
    ) -> Result<Self, VideoError> {
        Self::open_with(PlaylistOpen {
            id,
            items,
            shuffle,
            backend,
            pool,
            audio: None,
            reference: None,
            cancel: Arc::new(AtomicBool::new(false)),
            decoder: HwDecoderKind::Software,
            events: None,
        })
    }

    pub(crate) fn open_with(init: PlaylistOpen) -> Result<Self, VideoError> {
        let mut order: Vec<_> = (0..init.items.len()).collect();
        if init.shuffle {
            let mut random = 0x6c8e_9cf5_u64;
            for i in (1..order.len()).rev() {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                order.swap(i, usize::try_from(random % (i as u64 + 1)).unwrap_or(0));
            }
        }
        let index = *order
            .first()
            .ok_or_else(|| probe_error("<playlist>", "playlist is empty"))?;
        let (item, image_transport) = open_item(&init, index)?;
        Ok(Self {
            id: init.id,
            order,
            index,
            item,
            image_transport,
            init,
            looping: false,
            rate: 1.0,
            marks: (None, None),
        })
    }

    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.index
    }

    fn select(&mut self, index: usize, running: bool) -> Result<(), VideoError> {
        let (mut item, mut image) = open_item(&self.init, index)?;
        let mut apply = |cmd| {
            if let Some(transport) = &mut image {
                transport.control(&cmd);
                Ok(())
            } else {
                item.control(cmd)
            }
        };
        apply(SourceControl::SetPlaybackRate(self.rate))?;
        apply(SourceControl::SetMarkPoints {
            mark_in_ms: self.marks.0,
            mark_out_ms: self.marks.1,
        })?;
        if running {
            apply(SourceControl::Play)?;
        }
        self.item.shutdown();
        self.item = item;
        self.image_transport = image;
        self.index = index;
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct PlaylistOpen {
    pub id: InputId,
    pub items: Vec<PlaylistEntry>,
    pub shuffle: bool,
    pub backend: FfmpegCliBackend,
    pub pool: Arc<FrameBufferPool>,
    pub audio: Option<Arc<dyn AudioBridgeFactory>>,
    pub reference: Option<Arc<dyn crate::ReferenceClock>>,
    pub cancel: Arc<AtomicBool>,
    pub decoder: HwDecoderKind,
    pub events: Option<crossbeam_channel::Sender<VideoEvent>>,
}

fn open_item(
    init: &PlaylistOpen,
    index: usize,
) -> Result<(Box<dyn VideoSource>, Option<Transport>), VideoError> {
    let item = init
        .items
        .get(index)
        .ok_or(VideoError::UnsupportedSourceOperation {
            id: init.id,
            op: "playlist index",
        })?;
    let path = Path::new(&item.path);
    if crate::visual::is_image(path) {
        let source = StillImageSource::open(init.id, path, &init.pool)?;
        let duration = if item.duration_ms == 0 {
            5_000
        } else {
            item.duration_ms
        };
        Ok((Box::new(source), Some(Transport::new(duration))))
    } else {
        let source = MediaFileSource::open_cancellable(
            init.id,
            &item.path,
            init.backend.clone(),
            init.pool.clone(),
            &init.cancel,
        )?
        .with_audio_bridge(init.audio.clone())
        .with_reference_clock(init.reference.clone())
        .with_decoder(init.decoder, init.events.clone());
        Ok((Box::new(source), None))
    }
}

impl VideoSource for PlaylistSource {
    fn id(&self) -> InputId {
        self.id
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            is_playlist: true,
            seekable: true,
            supports_variable_rate: true,
            ..self.item.capabilities()
        }
    }

    fn control(&mut self, control: SourceControl) -> Result<(), VideoError> {
        match control {
            SourceControl::SelectPlaylistIndex(index) => {
                return self.select(index, self.telemetry().state == InputState::Running);
            }
            SourceControl::SetLoop(looping) => {
                self.looping = looping;
                return Ok(());
            }
            SourceControl::SetPlaybackRate(rate) => self.rate = rate,
            SourceControl::SetMarkPoints {
                mark_in_ms,
                mark_out_ms,
            } => self.marks = (mark_in_ms, mark_out_ms),
            _ => {}
        }
        if let Some(transport) = &mut self.image_transport
            && transport.control(&control)
        {
            return Ok(());
        }
        self.item.control(control)
    }

    fn poll_frame(&mut self, tick: ClockTick) -> Option<Arc<VideoFrame>> {
        let was_running = self.telemetry().state == InputState::Running;
        let frame = self.item.poll_frame(tick);
        if let Some(t) = &mut self.image_transport {
            t.advance(tick.dt_us);
        }
        if was_running && self.telemetry().state == InputState::Completed {
            let next = self
                .order
                .iter()
                .position(|i| *i == self.index)
                .and_then(|i| self.order.get(i + 1).copied())
                .or_else(|| self.looping.then(|| self.order[0]));
            if let Some(index) = next {
                let _ = self.select(index, true);
            }
        }
        frame
    }

    fn telemetry(&self) -> SourceTelemetry {
        let mut stats = self.item.telemetry();
        if let Some(transport) = &self.image_transport {
            transport.telemetry(&mut stats);
        }
        stats
    }

    fn shutdown(&mut self) {
        self.item.shutdown();
    }
}

fn compare_live_clock(
    sync: &mut crate::AvSyncController,
    anchored: &mut bool,
    frame: &VideoFrame,
    clock: Option<&dyn crate::ReferenceClock>,
) -> crate::SyncAction {
    let Some(clock) = clock else {
        return crate::SyncAction::Present;
    };
    let latency = i64::from(clock.output_latency_samples()) * 1_000_000
        / i64::from(clock.sample_rate().max(1));
    let audio_us = clock.now_pts_us().saturating_sub(latency);
    let video_us = frame.pts.to_micros();
    if !*anchored {
        sync.reanchor(video_us, audio_us);
        *anchored = true;
    }
    let period = RationalTimestamp {
        ticks: 1,
        timebase: frame.duration,
    }
    .to_micros();
    sync.compare(video_us, audio_us, period)
}
