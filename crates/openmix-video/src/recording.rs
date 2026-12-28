use crate::captions::ts_inject::{CaptionFeed, TsCaptionInjector};
use std::{
    collections::BTreeMap,
    io::{BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use openmix_core::{AudioBusId, FrameRate, InputId, OutputRoutingSource, ProductionSettings};
use parking_lot::Mutex;

use crate::{
    AudioEncoderCodec, CompositorOutputFrame, EncoderPreference, FfmpegCliBackend, H264Profile,
    HwAccelProbe, IsoRecorderConfig, PixelFormat, RateControlMode, RecordingConfig,
    RecordingContainer, VideoCodec, VideoEncodeSettings, VideoError, VideoEvent, VideoSink,
    ffmpeg::kill_child,
};

pub const MIN_START_DISK_BYTES: u64 = 512 * 1024 * 1024;
pub const WARN_DISK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const STOP_DISK_BYTES: u64 = 256 * 1024 * 1024;
const MAX_RECORDING_STEM_CHARS: usize = 120;
// Accommodate a 120-step CFR burst with room for encoder startup backlog.
pub(crate) const ENCODER_VIDEO_QUEUE_CAPACITY: usize = 180;
pub(crate) const GRACEFUL_DRAIN_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(740);

pub trait DiskSpace: Send + Sync + std::fmt::Debug {
    fn available_bytes(&self, path: &Path) -> std::io::Result<u64>;
}

#[derive(Debug, Default)]
pub struct SystemDiskSpace;

impl DiskSpace for SystemDiskSpace {
    fn available_bytes(&self, path: &Path) -> std::io::Result<u64> {
        fs2::available_space(path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskAction {
    Continue,
    Warn(u64),
    Stop(u64),
}

#[derive(Debug)]
pub struct DiskGuard {
    space: Arc<dyn DiskSpace>,
    warned: bool,
}

impl DiskGuard {
    #[must_use]
    pub fn new(space: Arc<dyn DiskSpace>) -> Self {
        Self {
            space,
            warned: false,
        }
    }

    pub fn preflight(&self, path: &Path) -> Result<(), VideoError> {
        let bytes = self
            .space
            .available_bytes(path)
            .map_err(|_| recording_error(path, "could not query free space"))?;
        if bytes < MIN_START_DISK_BYTES {
            return Err(VideoError::InsufficientDiskSpace {
                path: path.display().to_string(),
                available_bytes: bytes,
                required_bytes: MIN_START_DISK_BYTES,
            });
        }
        Ok(())
    }

    pub fn check(&mut self, path: &Path) -> Result<DiskAction, VideoError> {
        let bytes = self
            .space
            .available_bytes(path)
            .map_err(|_| recording_error(path, "could not query free space"))?;
        if bytes < STOP_DISK_BYTES {
            return Ok(DiskAction::Stop(bytes));
        }
        if bytes < WARN_DISK_BYTES {
            if !std::mem::replace(&mut self.warned, true) {
                return Ok(DiskAction::Warn(bytes));
            }
        } else {
            self.warned = false;
        }
        Ok(DiskAction::Continue)
    }
}

fn recording_error(path: &Path, reason: &str) -> VideoError {
    VideoError::RecordingIoError {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct EncoderOptions {
    pub video: VideoEncodeSettings,
    pub fps: FrameRate,
    pub audio_tracks: usize,
    pub audio_titles: Vec<&'static str>,
    pub audio_codec: AudioEncoderCodec,
    pub audio_bitrate: u32,
    pub events: Option<Sender<VideoEvent>>,
}

pub(crate) trait TransportReader: Send + Sync + std::fmt::Debug {
    fn read(&self, input: &mut dyn Read);
}

#[derive(Debug, Clone)]
pub(crate) enum EncodeTarget {
    File {
        captions: Option<CaptionFeed>,
        path: PathBuf,
        container: RecordingContainer,
    },
    Transport(Arc<dyn TransportReader>),
}

#[derive(Debug)]
pub(crate) struct EncoderWorker {
    input: Option<Sender<CompositorOutputFrame>>,
    audio: Vec<Option<Sender<PcmBlock>>>,
    thread: Option<JoinHandle<Result<(), VideoError>>>,
    cancel: Arc<AtomicBool>,
    closed_at: Arc<Mutex<Option<Instant>>>,
    remux_at: Arc<std::sync::OnceLock<Instant>>,
    pub encoded: Arc<AtomicU64>,
    pub dropped: u64,
    pub active: Arc<Mutex<Option<EncoderPreference>>>,
    process: Arc<Mutex<Option<Child>>>,
}

#[derive(Debug)]
struct PcmBlock {
    samples: Vec<f32>,
    start: u64,
}

impl EncoderWorker {
    pub(crate) fn start(
        backend: FfmpegCliBackend,
        options: EncoderOptions,
        target: EncodeTarget,
        capacity: usize,
    ) -> Self {
        let (input, video) = bounded(capacity);
        let (send, recv): (Vec<_>, Vec<_>) =
            (0..options.audio_tracks).map(|_| bounded(300)).unzip();
        let cancel = Arc::new(AtomicBool::new(false));
        let closed_at = Arc::new(Mutex::new(None));
        let encoded = Arc::new(AtomicU64::new(0));
        let active = Arc::new(Mutex::new(None));
        let process = Arc::new(Mutex::new(None));
        let job = EncodeJob {
            backend,
            options,
            target,
            cancel: cancel.clone(),
            closed_at: closed_at.clone(),
            remux_at: Arc::default(),
            encoded: encoded.clone(),
            active: active.clone(),
            process: process.clone(),
        };
        let remux_at = job.remux_at.clone();
        let thread = thread::spawn(move || job.run(&video, recv));
        Self {
            input: Some(input),
            audio: send.into_iter().map(Some).collect(),
            thread: Some(thread),
            cancel,
            closed_at,
            remux_at,
            encoded,
            dropped: 0,
            active,
            process,
        }
    }

    pub(crate) fn push(&mut self, frame: CompositorOutputFrame) -> Result<bool, VideoError> {
        let input = self.input.as_ref().ok_or(VideoError::EngineDisconnected)?;
        match input.try_send(frame) {
            Ok(()) => Ok(true),
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                self.dropped += 1;
                Ok(false)
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                Err(VideoError::EngineDisconnected)
            }
        }
    }

    pub(crate) fn push_audio(
        &self,
        track: usize,
        samples: &[f32],
        start: u64,
    ) -> Result<(), VideoError> {
        let sender = self
            .audio
            .get(track)
            .and_then(Option::as_ref)
            .ok_or(VideoError::EngineDisconnected)?;
        if !samples.len().is_multiple_of(2) || samples.len() > 96_000 {
            return Err(VideoError::EngineDisconnected);
        }
        sender
            .try_send(PcmBlock {
                samples: samples.to_vec(),
                start,
            })
            .map_err(|_| VideoError::EngineDisconnected)
    }

    pub(crate) fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(crate) fn close_audio(&mut self) {
        self.audio.clear();
    }

    pub(crate) fn finish_async(&mut self) {
        self.closed_at.lock().get_or_insert_with(Instant::now);
        self.input = None;
        for channel in &mut self.audio {
            *channel = None;
        }
    }

    pub(crate) fn abort(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(child) = &mut *self.process.lock() {
            kill_child(child);
        }
        self.finish_async();
    }

    pub(crate) fn finish_with_timeout(
        &mut self,
        timeout: Duration,
        shutdown: Option<&AtomicBool>,
    ) -> Result<(), VideoError> {
        self.finish_async();
        let Some(worker) = self.thread.take() else {
            return Ok(());
        };
        let closed = self.closed_at.lock().expect("encoder input closed");
        while !worker.is_finished() {
            let deadline = if timeout == GRACEFUL_DRAIN_TIMEOUT {
                self.remux_at.get().copied().unwrap_or(closed).max(closed) + timeout
            } else {
                closed + timeout
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || shutdown.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                self.abort();
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(4)));
        }
        worker.join().unwrap_or(Err(VideoError::EngineDisconnected))
    }
}

impl Drop for EncoderWorker {
    fn drop(&mut self) {
        let _ = self.finish_with_timeout(SHUTDOWN_DRAIN_TIMEOUT, None);
    }
}

#[derive(Debug)]
struct EncodeJob {
    backend: FfmpegCliBackend,
    options: EncoderOptions,
    target: EncodeTarget,
    cancel: Arc<AtomicBool>,
    closed_at: Arc<Mutex<Option<Instant>>>,
    remux_at: Arc<std::sync::OnceLock<Instant>>,
    encoded: Arc<AtomicU64>,
    active: Arc<Mutex<Option<EncoderPreference>>>,
    process: Arc<Mutex<Option<Child>>>,
}

impl EncodeJob {
    #[allow(clippy::too_many_lines)] // Both encoders share one scoped process and pipe lifetime.
    fn run(
        &self,
        video: &Receiver<CompositorOutputFrame>,
        audio: Vec<Receiver<PcmBlock>>,
    ) -> Result<(), VideoError> {
        let Ok(first) = video.recv() else {
            return Ok(());
        };
        crate::clock::validate_rate(self.options.fps)?;
        let geometry = first.geometry();
        let out_w = self.options.video.width.unwrap_or(geometry.0) & !1;
        let out_h = self.options.video.height.unwrap_or(geometry.1) & !1;
        let selected = HwAccelProbe::open_encoder(
            self.options.video.encoder,
            self.options.video.codec,
            "output",
            |kind| {
                if kind == EncoderPreference::VideoToolbox && (out_w < 128 || out_h < 128) {
                    return Err(encoder_error(
                        "VideoToolbox requires encoded dimensions of at least 128x128",
                    ));
                }
                let probe = HwAccelProbe::new(self.backend.clone());
                probe
                    .verify_encoder(kind, self.options.video.codec, &self.cancel)
                    .ok_or_else(|| encoder_error("selected codec failed its smoke test"))
            },
            |event| {
                if let Some(sender) = &self.options.events {
                    let _ = sender.try_send(event);
                }
            },
        )?;
        *self.active.lock() = Some(selected.0);
        if self.cancel.load(Ordering::Relaxed) {
            return Err(VideoError::EngineDisconnected);
        }
        let listeners = (0..audio.len())
            .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| encoder_error("could not bind audio pipe"))?;
        let remux = self
            .caption_feed()
            .map(|feed| {
                self.remux_command(selected.1, &listeners)
                    .map(|cmd| (feed.clone(), cmd))
            })
            .transpose()?;
        let mut cmd = self.command(geometry, selected, &listeners)?;
        cmd.stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|_| encoder_error("ffmpeg executable could not start"))?;
        let stdin = child.stdin.take().expect("piped video");
        let mut stdout = child.stdout.take();
        let mut remux = if let Some((feed, mut cmd)) = remux {
            let Ok(process) = cmd.spawn() else {
                kill_child(&mut child);
                return Err(encoder_error("caption remuxer failed to start"));
            };
            Some((feed, process, stdout.take().expect("TS stdout")))
        } else {
            None
        };
        let stderr = child.stderr.take();
        *self.process.lock() = Some(child);
        thread::scope(|scope| {
            let remux_stderr = remux
                .as_mut()
                .and_then(|(_, process, _)| process.stderr.take())
                .map(|err| scope.spawn(move || stderr_tail(err)));
            let mux = remux.map(|(feed, mut process, out)| {
                let mut pipe = process.stdin.take().expect("remux stdin");
                let transfer = scope.spawn(move || {
                    let mut input = TsCaptionInjector::new(BufReader::new(out), feed);
                    let result = std::io::copy(&mut input, &mut pipe);
                    drop(pipe);
                    self.remux_at.get_or_init(Instant::now);
                    result
                });
                scope.spawn(move || {
                    let result = self.watch_remux(&mut process);
                    let copy = transfer
                        .join()
                        .map_err(|_| encoder_error("caption transfer failed"))?;
                    result?;
                    copy.map_err(|_| encoder_error("caption remux pipe closed"))
                })
            });
            let output = match (&self.target, stdout) {
                (EncodeTarget::Transport(reader), Some(out)) => {
                    Some(scope.spawn(move || reader.read(&mut BufReader::new(out))))
                }
                _ => None,
            };
            let stderr_task = stderr.map(|err| scope.spawn(move || stderr_tail(err)));
            let pcm = listeners
                .into_iter()
                .zip(audio)
                .map(|(listener, channel)| {
                    scope.spawn(move || write_audio(&listener, &channel, &self.cancel))
                })
                .collect::<Vec<_>>();
            let writer = scope.spawn(move || self.write_video(stdin, first, video, geometry));
            let mut result = self.watch_child(&writer);
            if result.is_err() {
                self.cancel.store(true, Ordering::Relaxed);
            }
            if let Some(mux) = mux {
                let mux_result = mux.join().unwrap_or(Err(VideoError::EngineDisconnected));
                result = result.and(mux_result.map(|_| ()));
            }
            self.cancel.store(true, Ordering::Relaxed);
            let _ = writer.join();
            for task in pcm {
                let _ = task.join();
            }
            if let Some(task) = output {
                let _ = task.join();
            }
            for task in [stderr_task, remux_stderr].into_iter().flatten() {
                if let Ok(detail) = task.join()
                    && !detail.is_empty()
                    && let Err(VideoError::EncoderInitFailed { reason }) = &mut result
                {
                    *reason = format!("{reason}: {detail}");
                }
            }
            result
        })
    }

    fn write_video(
        &self,
        pipe: impl Write,
        first: CompositorOutputFrame,
        video: &Receiver<CompositorOutputFrame>,
        geometry: (u32, u32, PixelFormat),
    ) {
        // Buffer strided pooled frames (1080-2160 rows/frame) to avoid thousands of small pipe writes.
        let mut pipe = std::io::BufWriter::with_capacity(1024 * 1024, pipe);
        let mut frame = first;
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                break;
            }
            if frame.geometry() == geometry {
                if frame.write_tight(&mut pipe).is_err() {
                    break;
                }
                self.encoded.fetch_add(1, Ordering::Relaxed);
            }
            loop {
                match video.recv_timeout(Duration::from_millis(8)) {
                    Ok(next) => {
                        frame = next;
                        break;
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout)
                        if !self.cancel.load(Ordering::Relaxed) => {}
                    Err(_) => {
                        let _ = pipe.flush();
                        return;
                    }
                }
            }
        }
        let _ = pipe.flush();
    }

    fn watch_remux(&self, child: &mut Child) -> Result<(), VideoError> {
        loop {
            match child.try_wait() {
                Ok(Some(exit)) if exit.success() => return Ok(()),
                Ok(Some(_)) => return Err(encoder_error("caption remuxer failed")),
                Ok(None)
                    if !self.cancel.load(Ordering::Relaxed)
                        && self
                            .remux_at
                            .get()
                            .is_none_or(|time| time.elapsed() < GRACEFUL_DRAIN_TIMEOUT) =>
                {
                    thread::sleep(Duration::from_millis(4));
                }
                _ => {
                    kill_child(child);
                    return Err(encoder_error("caption remuxer aborted"));
                }
            }
        }
    }
    fn watch_child(&self, writer: &thread::ScopedJoinHandle<'_, ()>) -> Result<(), VideoError> {
        let began = Instant::now();
        loop {
            let mut process = self.process.lock();
            let Some(child) = &mut *process else {
                break;
            };
            match child.try_wait() {
                Ok(Some(status)) => {
                    *process = None;
                    if status.success() {
                        return Ok(());
                    }
                    return Err(encoder_error("ffmpeg terminated with a media output error"));
                }
                Err(_) => {
                    kill_child(child);
                    *process = None;
                    break;
                }
                Ok(None) => {}
            }
            let expired = self
                .closed_at
                .lock()
                .is_some_and(|time| time.elapsed() >= GRACEFUL_DRAIN_TIMEOUT);
            let stalled = writer.is_finished() && self.closed_at.lock().is_none();
            let init_stall = began.elapsed() >= Duration::from_secs(5)
                && self.encoded.load(Ordering::Relaxed) == 0;
            if self.cancel.load(Ordering::Relaxed) || expired || stalled || init_stall {
                kill_child(child);
                *process = None;
                break;
            }
            drop(process);
            thread::sleep(Duration::from_millis(4));
        }
        Err(encoder_error("encoder stopped before writing its trailer"))
    }

    fn command(
        &self,
        geometry: (u32, u32, PixelFormat),
        selected: (EncoderPreference, &str),
        listeners: &[TcpListener],
    ) -> Result<Command, VideoError> {
        let (w, h, format) = geometry;
        let mut cmd = self.backend.ffmpeg();
        let rate = self.options.fps;
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-filter_threads",
            "1",
            "-f",
            "rawvideo",
            "-pixel_format",
            format.ffmpeg_name(),
            "-video_size",
            &format!("{w}x{h}"),
            "-framerate",
            &format!("{}/{}", rate.num, rate.den),
            "-i",
            "pipe:0",
        ])
        .stdin(Stdio::piped());
        if self.caption_feed().is_some() {
            let video_only = EncoderOptions {
                audio_tracks: 0,
                ..self.options.clone()
            };
            apply_encoding(&mut cmd, &video_only, selected, geometry)?;
            cmd.args([
                "-an",
                "-f",
                "mpegts",
                "-mpegts_flags",
                "+resend_headers",
                "-pcr_period",
                "20",
                "-muxdelay",
                "0",
                "-flush_packets",
                "1",
                "pipe:1",
            ])
            .stdout(Stdio::piped());
            return Ok(cmd);
        }
        Self::audio_inputs(&mut cmd, listeners)?;
        apply_encoding(&mut cmd, &self.options, selected, geometry)?;
        self.destination(&mut cmd, selected.1);
        Ok(cmd)
    }
    fn caption_feed(&self) -> Option<&CaptionFeed> {
        match &self.target {
            EncodeTarget::File { captions, .. } => captions.as_ref(),
            EncodeTarget::Transport(_) => None,
        }
    }
    fn audio_inputs(cmd: &mut Command, listeners: &[TcpListener]) -> Result<(), VideoError> {
        for listener in listeners {
            let addr = listener
                .local_addr()
                .map_err(|_| encoder_error("invalid audio pipe"))?;
            cmd.args([
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-f",
                "f32le",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-i",
                &format!("tcp://{addr}"),
            ]);
        }
        cmd.args(["-map", "0:v:0"]);
        for index in 1..=listeners.len() {
            cmd.args(["-map", &format!("{index}:a:0")]);
        }
        Ok(())
    }
    fn destination(&self, cmd: &mut Command, encoder: &str) {
        for (track, title) in self.options.audio_titles.iter().enumerate() {
            let stream = format!("-metadata:s:a:{track}");
            cmd.args([&stream, &format!("title={title}")]);
            // MOV and fMP4 expose track names through the media handler.
            cmd.args([&stream, &format!("handler_name={title}")]);
        }
        match &self.target {
            EncodeTarget::File {
                path, container, ..
            } => {
                if encoder == "hevc_videotoolbox" && *container != RecordingContainer::Mkv {
                    cmd.args(["-tag:v", "hvc1"]);
                }
                match container {
                    RecordingContainer::Mkv => {
                        cmd.args(["-f", "matroska", "-cluster_time_limit", "350"]);
                    }
                    RecordingContainer::FragmentedMp4 => {
                        cmd.args([
                            "-f",
                            "mp4",
                            "-movflags",
                            "+empty_moov+default_base_moof+frag_keyframe",
                        ]);
                    }
                    RecordingContainer::Mov => {
                        cmd.args([
                            "-f",
                            "mov",
                            "-movflags",
                            "+empty_moov+default_base_moof+frag_keyframe",
                        ]);
                    }
                }
                cmd.args(["-flush_packets", "1"]).arg(path);
            }
            EncodeTarget::Transport(_) => {
                cmd.args([
                    "-f",
                    "mpegts",
                    "-mpegts_flags",
                    "+resend_headers",
                    "-pcr_period",
                    "20",
                    "-muxdelay",
                    "0",
                    "-flush_packets",
                    "1",
                    "pipe:1",
                ])
                .stdout(Stdio::piped());
            }
        }
    }
    fn remux_command(
        &self,
        encoder: &str,
        listeners: &[TcpListener],
    ) -> Result<Command, VideoError> {
        let mut cmd = self.backend.ffmpeg();
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-probesize",
            "262144",
            "-analyzeduration",
            "100000",
            "-f",
            "mpegts",
            "-i",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped());
        Self::audio_inputs(&mut cmd, listeners)?;
        cmd.args(["-c:v", "copy"]);
        audio_encoding(&mut cmd, &self.options);
        self.destination(&mut cmd, encoder);
        Ok(cmd)
    }
}

#[allow(clippy::too_many_lines)]
fn apply_encoding(
    cmd: &mut Command,
    options: &EncoderOptions,
    (kind, encoder): (EncoderPreference, &str),
    (w, h, in_format): (u32, u32, PixelFormat),
) -> Result<(), VideoError> {
    let settings = &options.video;
    let width = settings.width.unwrap_or(w) & !1;
    let height = settings.height.unwrap_or(h) & !1;
    if width == 0 || height == 0 {
        return Err(encoder_error(
            "encoded frame dimensions must be at least 2x2",
        ));
    }
    let rate = settings.fps.unwrap_or(options.fps);
    crate::clock::validate_rate(rate)?;
    let gop = ((u64::from(rate.num) * u64::from(settings.keyframe_interval_secs.clamp(1, 10))
        + u64::from(rate.den) / 2)
        / u64::from(rate.den))
    .max(1);
    let resized = (width, height) != (w, h);
    let prores = settings.codec == VideoCodec::ProRes422;
    let vaapi = kind == EncoderPreference::Vaapi;
    let encoder_format = crate::hardware::encoder_pixel_format(encoder);
    if in_format != PixelFormat::Nv12 || resized || prores || vaapi {
        let mut filter = if resized {
            format!("scale={width}:{height},")
        } else {
            String::new()
        };
        if vaapi {
            cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
            filter.push_str("format=nv12,hwupload");
        } else {
            filter.push_str("format=");
            filter.push_str(encoder_format.unwrap_or(if prores {
                "yuv422p10le"
            } else {
                "yuv420p"
            }));
        }
        cmd.args(["-vf", &filter]);
    }
    cmd.args([
        "-c:v",
        encoder,
        "-threads:v",
        "2",
        "-r",
        &format!("{}/{}", rate.num, rate.den),
        "-g",
        &gop.to_string(),
        "-bf",
        "0",
    ]);
    if let Some(format) = encoder_format {
        cmd.args(["-pix_fmt", format]);
    }
    if settings.codec == VideoCodec::H264 && !vaapi && encoder != "libopenh264" {
        cmd.args([
            "-profile:v",
            match (encoder, settings.h264_profile) {
                ("h264_mf", H264Profile::Baseline) => "66",
                ("h264_mf", H264Profile::Main) => "77",
                ("h264_mf", H264Profile::High) => "100",
                ("h264_amf", H264Profile::Baseline) => "constrained_baseline",
                (_, H264Profile::Baseline) => "baseline",
                (_, H264Profile::Main) => "main",
                (_, H264Profile::High) => "high",
            },
        ]);
    }
    if kind == EncoderPreference::VideoToolbox {
        if prores {
            cmd.args(["-profile:v", "standard"]);
        } else {
            cmd.args(["-allow_sw", "1"]);
        }
    }
    if encoder == "libx264" {
        cmd.args([
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
            "-sc_threshold",
            "0",
            "-flags",
            "+cgop",
        ]);
        if options.video.rate_control == RateControlMode::Cbr {
            cmd.args(["-x264-params", "nal-hrd=cbr:force-cfr=1"]);
        }
    }
    if encoder == "libsvtav1" {
        cmd.args(["-preset", "10", "-svtav1-params", "lp=2"]);
    }
    if encoder == "libx265" {
        cmd.args([
            "-preset",
            "veryfast",
            "-x265-params",
            "pools=2:scenecut=0:open-gop=0",
        ]);
    }
    let bitrate = settings.bitrate_kbps.clamp(200, 250_000);
    match settings.rate_control {
        RateControlMode::Crf { crf }
            if matches!(encoder, "libx264" | "libx265" | "libaom-av1" | "libsvtav1") =>
        {
            cmd.args(["-crf", &crf.clamp(14, 35).to_string()]);
        }
        control => {
            cmd.args(["-b:v", &format!("{bitrate}k")]);
            if kind != EncoderPreference::VideoToolbox {
                let max = if let RateControlMode::Vbr { max_bitrate_kbps } = control {
                    max_bitrate_kbps.max(bitrate)
                } else {
                    bitrate
                };
                cmd.args([
                    "-maxrate",
                    &format!("{max}k"),
                    "-bufsize",
                    &format!("{}k", max.saturating_mul(2)),
                ]);
                if control == RateControlMode::Cbr
                    && !matches!(encoder, "libopenh264" | "h264_mf" | "hevc_mf")
                {
                    cmd.args(["-minrate", &format!("{bitrate}k")]);
                }
            }
        }
    }
    audio_encoding(cmd, options);
    Ok(())
}

fn audio_encoding(cmd: &mut Command, options: &EncoderOptions) {
    if options.audio_tracks > 0 {
        cmd.args([
            "-c:a",
            match options.audio_codec {
                AudioEncoderCodec::AacLc => "aac",
                AudioEncoderCodec::Opus => "libopus",
                AudioEncoderCodec::PcmS16Le => "pcm_s16le",
                AudioEncoderCodec::PcmS24Le => "pcm_s24le",
            },
            "-b:a",
            &format!("{}k", options.audio_bitrate),
            "-max_interleave_delta",
            "200000",
        ]);
    }
}

#[test]
fn encoding_filters_only_when_conversion_is_needed() {
    use EncoderPreference::{Amf, Nvenc, Qsv, Software, Vaapi};
    use PixelFormat::{Nv12, Rgba8};
    use VideoCodec::{H264, Hevc, ProRes422};

    for (codec, kind, encoder, format, width, expected) in [
        (H264, Nvenc, "h264_nvenc", Nv12, None, None),
        (Hevc, Nvenc, "hevc_nvenc", Nv12, None, None),
        (H264, Software, "libx264", Nv12, None, None),
        (Hevc, Software, "libx265", Nv12, None, None),
        (Hevc, Qsv, "hevc_qsv", Nv12, None, None),
        (H264, Amf, "h264_amf", Nv12, None, None),
        (
            H264,
            Nvenc,
            "h264_nvenc",
            Rgba8,
            None,
            Some("format=yuv420p"),
        ),
        (
            Hevc,
            Nvenc,
            "hevc_nvenc",
            Nv12,
            Some(1280),
            Some("scale=1280:1080,format=yuv420p"),
        ),
        (
            ProRes422,
            Software,
            "prores_ks",
            Nv12,
            None,
            Some("format=yuv422p10le"),
        ),
        (
            H264,
            Vaapi,
            "h264_vaapi",
            Nv12,
            None,
            Some("format=nv12,hwupload"),
        ),
    ] {
        let options = EncoderOptions {
            video: VideoEncodeSettings {
                codec,
                width,
                ..VideoEncodeSettings::default()
            },
            fps: FrameRate::new(60, 1),
            audio_tracks: 0,
            audio_titles: Vec::new(),
            audio_codec: AudioEncoderCodec::AacLc,
            audio_bitrate: 128,
            events: None,
        };
        let mut cmd = Command::new("ffmpeg");
        apply_encoding(&mut cmd, &options, (kind, encoder), (1920, 1080, format)).unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        let filter = args.windows(2).find(|pair| pair[0] == "-vf");
        assert_eq!(
            filter.and_then(|pair| pair[1].to_str()),
            expected,
            "{encoder}, {format:?}"
        );
    }
}

#[test]
fn recording_and_streaming_build_lgpl_encoder_commands() {
    #[derive(Debug)]
    struct Transport;
    impl TransportReader for Transport {
        fn read(&self, _: &mut dyn Read) {}
    }

    use EncoderPreference::{Software, VideoToolbox};
    use VideoCodec::{H264, Hevc, ProRes422};
    for (codec, kind, encoder, format) in [
        (H264, VideoToolbox, "h264_videotoolbox", "nv12"),
        (Hevc, VideoToolbox, "hevc_videotoolbox", "nv12"),
        (ProRes422, VideoToolbox, "prores_videotoolbox", "p210le"),
        (H264, Software, "libopenh264", "yuv420p"),
        (H264, Software, "h264_mf", "nv12"),
    ] {
        for streaming in [false, true] {
            if streaming && codec == ProRes422 {
                continue;
            }
            let job = EncodeJob {
                backend: FfmpegCliBackend::new(crate::FfmpegPaths::default()),
                options: EncoderOptions {
                    video: VideoEncodeSettings {
                        codec,
                        rate_control: RateControlMode::Crf { crf: 20 },
                        bitrate_kbps: 4000,
                        keyframe_interval_secs: 2,
                        ..VideoEncodeSettings::default()
                    },
                    fps: FrameRate::new(30, 1),
                    audio_tracks: 0,
                    audio_titles: Vec::new(),
                    audio_codec: AudioEncoderCodec::AacLc,
                    audio_bitrate: 128,
                    events: None,
                },
                target: if streaming {
                    EncodeTarget::Transport(Arc::new(Transport))
                } else {
                    EncodeTarget::File {
                        captions: None,
                        path: "recording.mov".into(),
                        container: RecordingContainer::Mov,
                    }
                },
                cancel: Arc::default(),
                closed_at: Arc::default(),
                remux_at: Arc::default(),
                encoded: Arc::default(),
                active: Arc::default(),
                process: Arc::default(),
            };
            if !streaming {
                let remux = job.remux_command(encoder, &[]).unwrap();
                let args: Vec<_> = remux.get_args().collect();
                assert!(args.windows(2).any(|pair| pair == ["-probesize", "262144"]));
                assert!(
                    args.windows(2)
                        .any(|pair| pair == ["-analyzeduration", "100000"])
                );
            }
            let command = job
                .command((1920, 1080, PixelFormat::Rgba8), (kind, encoder), &[])
                .unwrap();
            let args: Vec<_> = command.get_args().collect();
            let has = |pair: [&str; 2]| args.windows(2).any(|arg| arg == pair);
            assert!(has(["-c:v", encoder]));
            assert!(has(["-pix_fmt", format]));
            assert!(has(["-vf", &format!("format={format}")]));
            assert!(has(["-b:v", "4000k"]));
            assert_eq!(has(["-maxrate", "4000k"]), kind != VideoToolbox);
            assert_eq!(has(["-bufsize", "8000k"]), kind != VideoToolbox);
            assert!(has(["-g", "60"]));
            assert_eq!(
                has(["-allow_sw", "1"]),
                kind == VideoToolbox && codec != ProRes422
            );
            assert_eq!(has(["-tag:v", "hvc1"]), codec == Hevc && !streaming);
            assert_eq!(has(["-profile:v", "standard"]), codec == ProRes422);
            assert!(has(["-f", if streaming { "mpegts" } else { "mov" }]));
            for invalid in ["-preset", "-tune", "-x264-params", "-crf", "-realtime"] {
                assert!(
                    !args.iter().any(|arg| *arg == invalid),
                    "{encoder}: {args:?}"
                );
            }
        }
    }
}

fn write_audio(listener: &TcpListener, recv: &Receiver<PcmBlock>, cancel: &AtomicBool) {
    let Some(mut socket) = accept_audio(listener, cancel) else {
        return;
    };
    let _ = socket.set_write_timeout(Some(Duration::from_millis(60)));
    let mut expected = None;
    let mut bytes = Vec::new();
    while !cancel.load(Ordering::Relaxed) {
        let block = match recv.recv_timeout(Duration::from_millis(8)) {
            Ok(block) => block,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        };
        let frames = (block.samples.len() / 2) as u64;
        let offset = *expected.get_or_insert(block.start);
        let fill = block.start.saturating_sub(offset).min(48_000) as usize;
        let skip = usize::try_from(offset.saturating_sub(block.start).min(frames)).unwrap_or(0);
        bytes.clear();
        bytes.resize(fill * 8, 0);
        bytes.extend(
            block.samples[skip * 2..]
                .iter()
                .flat_map(|sample| sample.to_le_bytes()),
        );
        if socket.write_all(&bytes).is_err() {
            break;
        }
        expected = Some(offset.max(block.start.saturating_add(frames)));
    }
}

fn accept_audio(listener: &TcpListener, cancel: &AtomicBool) -> Option<TcpStream> {
    listener.set_nonblocking(true).ok()?;
    while !cancel.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((socket, _)) => {
                if socket.set_nonblocking(false).is_err() {
                    return None;
                }
                return Some(socket);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(4));
            }
            Err(_) => return None,
        }
    }
    None
}

#[test]
fn recording_audio_socket_waits_for_loopback_data() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (ready, accepted) = bounded(1);
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut socket = accept_audio(&listener, &AtomicBool::new(false)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            ready.send(()).unwrap();
            let mut pcm = [0; 8];
            socket.read_exact(&mut pcm).unwrap();
            pcm
        });
        accepted.recv_timeout(Duration::from_secs(2)).unwrap();
        thread::sleep(Duration::from_millis(40));
        let data = [0.25_f32, -0.5].map(f32::to_le_bytes);
        let transfer = client.write_all(data.as_flattened());
        assert_eq!(server.join().unwrap(), *data.as_flattened());
        transfer.unwrap();
    });
}

#[test]
fn graceful_recording_drain_outlasts_shutdown_budget() {
    let drain = |timeout, shutdown, expect_cancel, remux: bool| {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let closed_at = Instant::now()
            .checked_sub(if remux {
                GRACEFUL_DRAIN_TIMEOUT
            } else {
                Duration::from_secs(5)
            })
            .unwrap();
        let remux_at = Arc::new(std::sync::OnceLock::new());
        if remux {
            remux_at.set(Instant::now()).unwrap();
        }
        let mut encoder = EncoderWorker {
            input: None,
            audio: Vec::new(),
            thread: Some(thread::spawn(move || {
                if expect_cancel {
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !worker_cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(4));
                    }
                } else {
                    thread::sleep(Duration::from_millis(40));
                }
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err(VideoError::EngineDisconnected);
                }
                Ok(())
            })),
            cancel,
            closed_at: Arc::new(Mutex::new(Some(closed_at))),
            remux_at,
            encoded: Arc::default(),
            dropped: 0,
            active: Arc::default(),
            process: Arc::default(),
        };
        encoder.finish_with_timeout(timeout, shutdown)
    };
    assert!(drain(GRACEFUL_DRAIN_TIMEOUT, None, false, false).is_ok());
    assert!(drain(GRACEFUL_DRAIN_TIMEOUT, None, false, true).is_ok());
    assert!(drain(SHUTDOWN_DRAIN_TIMEOUT, None, true, true).is_err());
    let shutdown = AtomicBool::new(true);
    assert!(drain(GRACEFUL_DRAIN_TIMEOUT, Some(&shutdown), true, false).is_err());
}

fn stderr_tail(mut stderr: impl Read) -> String {
    let mut tail = Vec::with_capacity(1024);
    let mut chunk = [0; 512];
    while let Ok(size) = stderr.read(&mut chunk) {
        if size == 0 {
            break;
        }
        tail.drain(..(tail.len() + size).saturating_sub(1024));
        tail.extend_from_slice(&chunk[..size]);
    }
    String::from_utf8_lossy(&tail).trim().to_owned()
}

#[test]
fn remux_diagnostics_preserve_bounded_tail() {
    let log = format!("{}trailer failed\n", "x".repeat(8192));
    let detail = stderr_tail(log.as_bytes());
    assert_eq!(detail.len(), 1023);
    assert!(detail.ends_with("trailer failed"));
}

fn encoder_error(reason: &str) -> VideoError {
    VideoError::EncoderInitFailed {
        reason: reason.into(),
    }
}

#[derive(Debug)]
pub struct RecordingSink {
    captions: Option<CaptionFeed>,
    config: RecordingConfig,
    pool_options: EncoderOptions,
    backend: FfmpegCliBackend,
    writer: EncoderWorker,
    shutdown: Option<Arc<AtomicBool>>,
    path: PathBuf,
    file_size: Mutex<(Instant, u64)>,
    guard: DiskGuard,
    dual: bool,
    sample_offsets: Vec<u64>,

    started: Instant,
    check_at: Instant,
    paused: bool,
    stopped: bool,
    geometry: Option<(u32, u32, PixelFormat)>,
}

impl RecordingSink {
    pub fn open(
        config: RecordingConfig,
        production: &ProductionSettings,
        backend: FfmpegCliBackend,
        space: Arc<dyn DiskSpace>,
    ) -> Result<Self, VideoError> {
        Self::open_with(config, production, backend, space, None, false, None)
    }

    pub(crate) fn open_with(
        config: RecordingConfig,
        production: &ProductionSettings,
        backend: FfmpegCliBackend,
        space: Arc<dyn DiskSpace>,
        events: Option<Sender<VideoEvent>>,
        dual: bool,
        audio_titles: Option<Vec<&'static str>>,
    ) -> Result<Self, VideoError> {
        Self::open_with_captions(
            config,
            production,
            backend,
            space,
            events,
            dual,
            audio_titles,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_with_captions(
        config: RecordingConfig,
        production: &ProductionSettings,
        backend: FfmpegCliBackend,
        space: Arc<dyn DiskSpace>,
        events: Option<Sender<VideoEvent>>,
        dual: bool,
        audio_titles: Option<Vec<&'static str>>,
        captions: Option<CaptionFeed>,
    ) -> Result<Self, VideoError> {
        std::fs::create_dir_all(&config.directory)
            .map_err(|_| recording_error(&config.directory, "directory is not writable"))?;
        let guard = DiskGuard::new(space);
        guard.preflight(&config.directory)?;
        let path = reserve_path(&config)?;
        let pool_options = EncoderOptions {
            video: config.video.clone(),
            fps: production.frame_rate,
            audio_tracks: audio_titles
                .as_ref()
                .map_or(1 + config.additional_audio_buses.len(), Vec::len),
            audio_titles: audio_titles.unwrap_or_default(),
            audio_codec: config.audio_codec,
            audio_bitrate: config.audio_bitrate_kbps,
            events,
        };
        let captions =
            captions.filter(|_| matches!(config.video.codec, VideoCodec::H264 | VideoCodec::Hevc));
        let writer = open_writer(
            &backend,
            &pool_options,
            &path,
            config.container,
            captions.clone(),
        );
        let now = Instant::now();
        let sink = Self {
            captions,
            config,
            sample_offsets: vec![0; pool_options.audio_tracks],
            pool_options,
            backend,
            writer,
            shutdown: None,
            path,
            file_size: Mutex::new((now, 0)),
            guard,
            dual,
            started: now,
            check_at: now + Duration::from_secs(5),
            paused: false,
            stopped: false,
            geometry: None,
        };
        sink.emit(VideoEvent::RecordingStarted {
            path: sink.path.clone(),
            is_dual: sink.dual,
        });
        Ok(sink)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        let mut file_size = self.file_size.lock();
        if file_size.0.elapsed() >= Duration::from_secs(1) {
            *file_size = (Instant::now(), self.read_file_size());
        }
        file_size.1
    }

    fn read_file_size(&self) -> u64 {
        std::fs::metadata(&self.path).map_or(0, |m| m.len())
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn push_track(
        &mut self,
        track: usize,
        samples: &[f32],
        sample_rate: u32,
        _start_sample_offset: u64,
    ) -> Result<(), VideoError> {
        if self.paused || self.stopped {
            return Ok(());
        }
        if sample_rate != 48_000 {
            return Err(encoder_error("recording PCM must be stereo at 48 kHz"));
        }
        let offset = self
            .sample_offsets
            .get_mut(track)
            .ok_or(VideoError::EngineDisconnected)?;
        self.writer.push_audio(track, samples, *offset)?;
        *offset += (samples.len() / 2) as u64;
        Ok(())
    }

    pub fn check_disk(&mut self) -> Result<DiskAction, VideoError> {
        if self.stopped {
            return Ok(DiskAction::Continue);
        }
        let action = self.guard.check(&self.config.directory)?;
        match action {
            DiskAction::Warn(available_bytes) => self.emit(VideoEvent::LowDiskSpaceWarning {
                path: self.path.clone(),
                available_bytes,
            }),
            DiskAction::Stop(_) => {
                let result = self.finalize_and_stop();
                self.emit(VideoEvent::RecordingStoppedDiskFull {
                    path: self.path.clone(),
                });
                result?;
            }
            DiskAction::Continue => {}
        }
        self.check_at = Instant::now() + Duration::from_secs(5);
        Ok(action)
    }

    pub(crate) fn check_if_due(&mut self) -> Result<DiskAction, VideoError> {
        if Instant::now() >= self.check_at {
            self.check_disk()
        } else {
            Ok(DiskAction::Continue)
        }
    }

    pub(crate) fn begin_stop(&mut self) {
        self.writer.finish_async();
    }

    pub(crate) fn set_shutdown_signal(&mut self, shutdown: Arc<AtomicBool>) {
        self.shutdown = Some(shutdown);
    }

    pub fn abort(&mut self) {
        self.writer.abort();
        let _ = self
            .writer
            .finish_with_timeout(SHUTDOWN_DRAIN_TIMEOUT, None);
        self.stopped = true;
    }

    fn emit(&self, event: VideoEvent) {
        if let Some(events) = &self.pool_options.events {
            let _ = events.try_send(event);
        }
    }

    fn rotate_if_due(&mut self, geometry: (u32, u32, PixelFormat)) -> Result<(), VideoError> {
        let due = self.config.split_every_minutes.is_some_and(|minutes| {
            minutes > 0 && self.started.elapsed() >= Duration::from_secs(u64::from(minutes) * 60)
        }) || self.geometry.is_some_and(|previous| previous != geometry);
        self.geometry = Some(geometry);
        if !due {
            return Ok(());
        }
        let next = reserve_path(&self.config)?;
        if let Err(error) = self
            .writer
            .finish_with_timeout(GRACEFUL_DRAIN_TIMEOUT, self.shutdown.as_deref())
        {
            let _ = std::fs::remove_file(next);
            return Err(error);
        }
        let previous_path = std::mem::replace(&mut self.path, next);
        *self.file_size.get_mut() = (Instant::now(), 0);
        self.writer = open_writer(
            &self.backend,
            &self.pool_options,
            &self.path,
            self.config.container,
            self.captions.clone(),
        );
        self.sample_offsets.fill(0);

        self.started = Instant::now();
        self.emit(VideoEvent::RecordingSegmentRotated {
            previous_path,
            new_path: self.path.clone(),
        });
        Ok(())
    }
    pub(crate) fn push_video_frame_checked(
        &mut self,
        frame: CompositorOutputFrame,
    ) -> Result<bool, VideoError> {
        if self.paused || self.stopped {
            return Ok(false);
        }
        self.rotate_if_due(frame.geometry())?;
        self.writer.push(frame)
    }
}

impl VideoSink for RecordingSink {
    fn name(&self) -> &'static str {
        "recording"
    }

    fn push_video_frame(&mut self, frame: CompositorOutputFrame) -> Result<(), VideoError> {
        self.push_video_frame_checked(frame).map(|_| ())
    }

    fn push_audio_interleaved(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        start_sample_offset: u64,
    ) -> Result<(), VideoError> {
        self.push_track(0, samples, sample_rate, start_sample_offset)
    }

    fn finalize_and_stop(&mut self) -> Result<(), VideoError> {
        self.finish_with_timeout(GRACEFUL_DRAIN_TIMEOUT)
    }
}

impl RecordingSink {
    pub(crate) fn finish_with_timeout(&mut self, timeout: Duration) -> Result<(), VideoError> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        let shutdown = (timeout == GRACEFUL_DRAIN_TIMEOUT)
            .then_some(self.shutdown.as_deref())
            .flatten();
        let result = self.writer.finish_with_timeout(timeout, shutdown);
        let bytes_written = self.read_file_size();
        *self.file_size.get_mut() = (Instant::now(), bytes_written);
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if bytes_written == 0 {
            let _ = std::fs::remove_file(&self.path);
        }
        if result.is_ok() {
            self.emit(VideoEvent::RecordingStopped {
                path: self.path.clone(),
                duration_ms,
                bytes_written,
            });
        }
        result
    }
}

fn open_writer(
    backend: &FfmpegCliBackend,
    options: &EncoderOptions,
    path: &Path,
    container: RecordingContainer,
    captions: Option<CaptionFeed>,
) -> EncoderWorker {
    EncoderWorker::start(
        backend.clone(),
        options.clone(),
        EncodeTarget::File {
            path: path.to_owned(),
            container,
            captions,
        },
        ENCODER_VIDEO_QUEUE_CAPACITY,
    )
}

fn reserve_path(config: &RecordingConfig) -> Result<PathBuf, VideoError> {
    let timestamp = chrono::Utc::now();
    let date = timestamp.format("%Y-%m-%d").to_string();
    let time = timestamp.format("%H-%M-%S").to_string();
    let mix = match config.video_source {
        OutputRoutingSource::VerticalProgram => "VerticalProgram".to_owned(),
        OutputRoutingSource::Mix(mix) => format!("Mix{}", mix.index() + 1),
        _ => "Program".to_owned(),
    };
    let extension = match config.container {
        RecordingContainer::Mkv => "mkv",
        RecordingContainer::FragmentedMp4 => "mp4",
        RecordingContainer::Mov => "mov",
    };
    let template = config
        .filename_template
        .replace("{date}", &date)
        .replace("{time}", &time)
        .replace("{mix}", &mix)
        .replace("{preset}", "OpenMix");
    let explicit_sequence = template.split_once("{seq}");
    for sequence in 1..=10_000 {
        let stem = if let Some((prefix, suffix)) = explicit_sequence {
            let number = format!("{sequence:04}");
            let prefix: String = prefix
                .chars()
                .take(MAX_RECORDING_STEM_CHARS - number.len())
                .collect();
            format!("{prefix}{number}{}", suffix.replace("{seq}", &number))
        } else if sequence == 1 {
            template.clone()
        } else {
            let suffix = format!("_{sequence}");
            let prefix: String = template
                .chars()
                .take(MAX_RECORDING_STEM_CHARS - suffix.len())
                .collect();
            format!("{prefix}{suffix}")
        };
        let path = config
            .directory
            .join(format!("{}.{extension}", sanitize_stem(&stem)));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(recording_error(&path, "could not reserve output path")),
        }
    }
    Err(recording_error(
        &config.directory,
        "no unique recording filename available",
    ))
}

fn sanitize_stem(raw: &str) -> String {
    let stem: String = raw
        .chars()
        .take(MAX_RECORDING_STEM_CHARS)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '-' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if stem.trim().is_empty() {
        "OpenMix".into()
    } else {
        stem
    }
}

#[derive(Debug, Default)]
pub struct IsoRecorderManager {
    writers: BTreeMap<InputId, RecordingSink>,
    shutdown: Option<Arc<AtomicBool>>,
}

impl IsoRecorderManager {
    #[cfg(test)]
    pub(crate) fn hold_encoder_queues(
        &mut self,
        id: InputId,
        capacity: usize,
    ) -> impl Fn() -> (usize, Vec<(u64, usize)>) + use<> {
        let writer = &mut self.writers.get_mut(&id).unwrap().writer;
        let (video_tx, video_rx) = bounded(capacity);
        let (audio_tx, audio_rx) = bounded::<PcmBlock>(capacity + 1);
        writer.input = Some(video_tx);
        writer.audio[0] = Some(audio_tx);
        move || {
            (
                video_rx.try_iter().count(),
                audio_rx
                    .try_iter()
                    .map(|block| (block.start, block.samples.len() / 2))
                    .collect(),
            )
        }
    }

    pub(crate) fn with_shutdown_signal(shutdown: Arc<AtomicBool>) -> Self {
        Self {
            shutdown: Some(shutdown),
            ..Self::default()
        }
    }

    pub fn add(
        &mut self,
        id: InputId,
        slot: u32,
        title: &str,
        config: &IsoRecorderConfig,
        production: &ProductionSettings,
        backend: FfmpegCliBackend,
    ) -> Result<(), VideoError> {
        self.add_with(
            id,
            slot,
            title,
            config,
            production,
            backend,
            Arc::new(SystemDiskSpace),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_with(
        &mut self,
        id: InputId,
        slot: u32,
        title: &str,
        config: &IsoRecorderConfig,
        production: &ProductionSettings,
        backend: FfmpegCliBackend,
        disk: Arc<dyn DiskSpace>,
        events: Option<Sender<VideoEvent>>,
    ) -> Result<(), VideoError> {
        if self.writers.contains_key(&id) {
            return Ok(());
        }
        let config_record = RecordingConfig {
            directory: config.directory.clone(),
            container: config.container,
            filename_template: format!(
                "{{date}}_{{time}}_ISO_Slot{slot}_{}_",
                sanitize_stem(title)
            ) + "{seq}",
            video: config.video.clone(),
            video_source: OutputRoutingSource::Input(id),
            primary_audio_bus: AudioBusId::Master,
            ..RecordingConfig::default()
        };
        openmix_core::validate_iso_audio_buses(&config.audio_buses, &config.per_input_audio_buses)
            .map_err(|error| encoder_error(&error.to_string()))?;
        let titles = config
            .include_input_audio
            .then_some("Input Audio")
            .into_iter()
            .chain(
                config
                    .buses_for_input(id)
                    .iter()
                    .map(|bus| bus.default_name()),
            )
            .collect();
        let mut writer = RecordingSink::open_with(
            config_record,
            production,
            backend,
            disk,
            events,
            false,
            Some(titles),
        )?;
        if let Some(shutdown) = &self.shutdown {
            writer.set_shutdown_signal(shutdown.clone());
        }
        self.writers.insert(id, writer);
        Ok(())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.writers.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.writers.is_empty()
    }

    pub fn push_frame(
        &mut self,
        id: InputId,
        frame: Arc<crate::VideoFrame>,
    ) -> Result<(), VideoError> {
        self.push_frame_checked(id, frame).map(|_| ())
    }

    /// Returns whether the frame was accepted by the encoder queue.
    pub fn push_frame_checked(
        &mut self,
        id: InputId,
        frame: Arc<crate::VideoFrame>,
    ) -> Result<bool, VideoError> {
        self.writers
            .get_mut(&id)
            .ok_or(VideoError::SourceNotFound(id))?
            .push_video_frame_checked(CompositorOutputFrame::Pooled(frame))
    }

    pub fn push_audio(
        &mut self,
        id: InputId,
        track: usize,
        samples: &[f32],
        start: u64,
    ) -> Result<(), VideoError> {
        self.writers
            .get_mut(&id)
            .ok_or(VideoError::SourceNotFound(id))?
            .push_track(track, samples, 48_000, start)
    }

    #[must_use]
    pub fn path(&self, id: InputId) -> Option<&Path> {
        Some(self.writers.get(&id)?.path())
    }

    pub(crate) fn retain_inputs(&mut self, inputs: &[InputId]) {
        for (id, sink) in &mut self.writers {
            if !inputs.contains(id) {
                sink.begin_stop();
            }
        }
        self.writers.retain(|id, sink| {
            let retain = inputs.contains(id);
            if !retain {
                let _ = sink.finalize_and_stop();
            }
            retain
        });
    }

    pub(crate) fn check_disks(&mut self) -> bool {
        self.writers
            .values_mut()
            .any(|writer| matches!(writer.check_if_due(), Ok(DiskAction::Stop(_))))
    }

    pub fn stop(&mut self) -> usize {
        self.stop_with_timeout(GRACEFUL_DRAIN_TIMEOUT)
    }

    pub(crate) fn stop_with_timeout(&mut self, timeout: Duration) -> usize {
        self.begin_stop();
        std::mem::take(&mut self.writers)
            .into_values()
            .filter_map(|mut sink| sink.finish_with_timeout(timeout).ok())
            .count()
    }

    pub(crate) fn begin_stop(&mut self) {
        for sink in self.writers.values_mut() {
            sink.begin_stop();
        }
    }
}
