//! Explicit Stream Copy (`-c copy`) and Frame-Accurate Re-Encode media export engine.
//!
//! Exports never silently fall back between modes, never overwrite existing files or the
//! source file in place, enforce recorder disk-space thresholds, write to sibling temporary
//! files and commit atomically on exit-code-0 completion.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use openmix_core::{CoreError, SkipSegment, TrimView};
use serde::{Deserialize, Serialize};

use crate::{
    DiskSpace, EncoderPreference, FfmpegCliBackend, HwAccelProbe, MediaMetadata, SystemDiskSpace,
    VideoCodec, VideoError,
};

use super::{
    JobId, JobSignals, JobSnapshot, JobTable, MediaJobError, TimeSpan, input_arg, invalid,
    path::{
        ExportContainer, ExportStaging, ValidatedDestination, check_disk_space,
        validate_destination, validate_source_path,
    },
    probe_local, remaining_timeout, run_tool, run_tool_range, seconds,
};

/// Default concurrency limit for background export workers.
pub const DEFAULT_MAX_EXPORT_JOBS: usize = 2;
/// Default hard timeout for one export job.
pub const DEFAULT_EXPORT_TIMEOUT: Duration = Duration::from_secs(600);

const MAX_SPLICE_CROSSFADE_MS: u64 = 500;
const MIN_VIDEO_BITRATE_KBPS: u32 = 200;
const MAX_VIDEO_BITRATE_KBPS: u32 = 250_000;
const MIN_AUDIO_BITRATE_KBPS: u32 = 64;
const MAX_AUDIO_BITRATE_KBPS: u32 = 512;
const INLINE_FILTER_LIMIT: usize = 4_096;

/// Explicit export strategy selected by the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportMode {
    /// Lossless `-c copy` remux (single span or multi-span concat); cuts align to keyframes.
    StreamCopy,
    /// Exact millisecond/frame re-encode via verified LGPL encoders, with optional audio fades.
    FrameAccurate,
}

/// Non-destructive trim and skip definition applied to an export.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrimSpec {
    pub mark_in_ms: Option<u64>,
    pub mark_out_ms: Option<u64>,
    #[serde(default)]
    pub skip_segments: Vec<SkipSegment>,
}

impl TrimSpec {
    #[must_use]
    pub fn as_view(&self) -> TrimView<'_> {
        TrimView {
            mark_in_ms: self.mark_in_ms,
            mark_out_ms: self.mark_out_ms,
            skip_segments: &self.skip_segments,
            cues: &[],
        }
    }

    pub fn validate(&self, duration_ms: u64) -> Result<(), MediaJobError> {
        self.as_view()
            .validate(duration_ms)
            .map_err(|error| match error {
                CoreError::InvalidParameter { field, detail } => {
                    MediaJobError::InvalidParameter { field, detail }
                }
                other => invalid("trim", other.to_string()),
            })
    }

    /// Validates the trim specification against `duration_ms` and returns ordered kept spans.
    pub fn kept_spans(&self, duration_ms: u64) -> Result<Vec<TimeSpan>, MediaJobError> {
        if duration_ms == 0 {
            return Err(invalid("duration_ms", "media duration must be > 0"));
        }
        self.validate(duration_ms)?;
        let (in_ms, out_ms) = self.as_view().bounds(duration_ms);
        let mut spans = Vec::with_capacity(self.skip_segments.len() + 1);
        let mut cursor = in_ms;
        for skip in &self.skip_segments {
            let start = skip.start_ms.clamp(in_ms, out_ms);
            let end = skip.end_ms.clamp(in_ms, out_ms);
            if start > cursor {
                spans.push(TimeSpan {
                    start_ms: cursor,
                    end_ms: start,
                });
            }
            cursor = cursor.max(end);
        }
        if cursor < out_ms {
            spans.push(TimeSpan {
                start_ms: cursor,
                end_ms: out_ms,
            });
        }
        if spans.is_empty() {
            return Err(invalid(
                "skip_segments",
                "trim and skip bounds leave no playable duration",
            ));
        }
        Ok(spans)
    }
}

/// Optional audio fade-in, fade-out and interior splice crossfade durations (frame-accurate only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioFadeSpec {
    #[serde(default)]
    pub fade_in_ms: u64,
    #[serde(default)]
    pub fade_out_ms: u64,
    #[serde(default)]
    pub splice_crossfade_ms: u64,
}

impl AudioFadeSpec {
    #[must_use]
    pub const fn is_active(self) -> bool {
        self.fade_in_ms > 0 || self.fade_out_ms > 0 || self.splice_crossfade_ms > 0
    }
}

/// Encoder preferences used exclusively in [`ExportMode::FrameAccurate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameAccurateOptions {
    #[serde(default)]
    pub encoder: EncoderPreference,
    #[serde(default)]
    pub video_codec: VideoCodec,
    #[serde(default = "default_video_bitrate_kbps")]
    pub video_bitrate_kbps: u32,
    #[serde(default = "default_audio_bitrate_kbps")]
    pub audio_bitrate_kbps: u32,
}

const fn default_video_bitrate_kbps() -> u32 {
    6_000
}

const fn default_audio_bitrate_kbps() -> u32 {
    192
}

impl Default for FrameAccurateOptions {
    fn default() -> Self {
        Self {
            encoder: EncoderPreference::AutoHw,
            video_codec: VideoCodec::H264,
            video_bitrate_kbps: default_video_bitrate_kbps(),
            audio_bitrate_kbps: default_audio_bitrate_kbps(),
        }
    }
}

impl FrameAccurateOptions {
    fn validate(&self) -> Result<(), MediaJobError> {
        if !matches!(self.video_codec, VideoCodec::H264 | VideoCodec::Hevc) {
            return Err(invalid(
                "encode.video_codec",
                "frame-accurate export supports H264 or HEVC",
            ));
        }
        if !(MIN_VIDEO_BITRATE_KBPS..=MAX_VIDEO_BITRATE_KBPS).contains(&self.video_bitrate_kbps) {
            return Err(invalid(
                "encode.video_bitrate_kbps",
                format!("expected {MIN_VIDEO_BITRATE_KBPS}..={MAX_VIDEO_BITRATE_KBPS} kbps"),
            ));
        }
        if !(MIN_AUDIO_BITRATE_KBPS..=MAX_AUDIO_BITRATE_KBPS).contains(&self.audio_bitrate_kbps) {
            return Err(invalid(
                "encode.audio_bitrate_kbps",
                format!("expected {MIN_AUDIO_BITRATE_KBPS}..={MAX_AUDIO_BITRATE_KBPS} kbps"),
            ));
        }
        Ok(())
    }
}

/// Request to render a standalone trimmed/cut media file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaExportRequest {
    pub source: PathBuf,
    pub destination: PathBuf,
    #[serde(default)]
    pub sandbox_dir: Option<PathBuf>,
    pub mode: ExportMode,
    #[serde(default)]
    pub trim: TrimSpec,
    #[serde(default)]
    pub fades: AudioFadeSpec,
    #[serde(default)]
    pub encode: FrameAccurateOptions,
    #[serde(skip)]
    pub timeout: Option<Duration>,
}

impl MediaExportRequest {
    /// Check a remote submission on a blocking I/O executor before accepting it.
    /// The worker repeats the checks when it actually starts writing.
    pub fn validate_paths(&self) -> Result<(), MediaJobError> {
        validate_request_params(self)?;
        let src = validate_source_path(&self.source)?;
        validate_destination(&src, &self.destination, self.sandbox_dir.as_deref())?;
        Ok(())
    }
}

/// Metadata returned when an export finishes and has been committed atomically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaExportResult {
    pub destination: PathBuf,
    pub mode: ExportMode,
    /// `true` in `StreamCopy` mode to disclose keyframe/GOP cut alignment tolerance.
    pub keyframe_aligned: bool,
    pub kept_spans: Vec<TimeSpan>,
    pub expected_duration_ms: u64,
    pub actual_duration_ms: u64,
    pub bytes_written: u64,
    pub has_video: bool,
    pub has_audio: bool,
    pub video_encoder: Option<String>,
    pub audio_encoder: Option<String>,
    /// Populated when free disk space was below 2 GiB (but at least 512 MiB) at job start.
    pub low_disk_space_warning_bytes: Option<u64>,
}

/// Bounded asynchronous runner for media export jobs.
#[derive(Debug, Clone)]
pub struct MediaExporter {
    backend: FfmpegCliBackend,
    disk_space: Arc<dyn DiskSpace>,
    jobs: JobTable<MediaExportResult>,
}

impl MediaExporter {
    #[must_use]
    pub fn new(backend: FfmpegCliBackend) -> Self {
        Self::with_options(backend, Arc::new(SystemDiskSpace), DEFAULT_MAX_EXPORT_JOBS)
    }

    #[must_use]
    pub fn with_options(
        backend: FfmpegCliBackend,
        disk_space: Arc<dyn DiskSpace>,
        max_active: usize,
    ) -> Self {
        Self {
            backend,
            disk_space,
            jobs: JobTable::new(max_active),
        }
    }

    /// Checks parameters synchronously, then validates paths and free space on a bounded worker,
    /// before opening any output file.
    pub fn submit(&self, request: MediaExportRequest) -> Result<JobId, MediaJobError> {
        let timeout = validate_request_params(&request)?;
        let disk_space = self.disk_space.clone();
        let backend = self.backend.clone();
        self.jobs.spawn("openmix-media-export", move |signals| {
            let source = validate_source_path(&request.source)?;
            let dest = validate_destination(
                &source,
                &request.destination,
                request.sandbox_dir.as_deref(),
            )?;
            let low_disk_space_warning_bytes = check_disk_space(disk_space.as_ref(), &dest.parent)?;

            run_export(
                &backend,
                &source,
                &dest,
                &request,
                timeout,
                low_disk_space_warning_bytes,
                signals,
            )
        })
    }

    #[must_use]
    pub fn status(&self, id: JobId) -> Option<JobSnapshot<MediaExportResult>> {
        self.jobs.snapshot(id)
    }

    #[must_use]
    pub fn list(&self) -> Vec<JobSnapshot<MediaExportResult>> {
        self.jobs.list()
    }

    /// Requests cancellation of an active export. Partial temp files are removed automatically.
    #[must_use]
    pub fn cancel(&self, id: JobId) -> bool {
        self.jobs.cancel(id)
    }
}

fn validate_request_params(request: &MediaExportRequest) -> Result<Duration, MediaJobError> {
    let timeout = request.timeout.unwrap_or(DEFAULT_EXPORT_TIMEOUT);
    if timeout.is_zero() {
        return Err(invalid("timeout", "timeout must be > 0"));
    }
    request.trim.validate(0)?;
    match request.mode {
        ExportMode::StreamCopy => {
            if request.fades.is_active() {
                return Err(invalid(
                    "fades",
                    "audio fades and splice crossfades are not supported in stream_copy mode",
                ));
            }
        }
        ExportMode::FrameAccurate => {
            request.encode.validate()?;
            if request.fades.splice_crossfade_ms > MAX_SPLICE_CROSSFADE_MS {
                return Err(invalid(
                    "fades.splice_crossfade_ms",
                    format!("expected 0..={MAX_SPLICE_CROSSFADE_MS} ms"),
                ));
            }
            let total_fade = request
                .fades
                .fade_in_ms
                .checked_add(request.fades.fade_out_ms)
                .ok_or_else(|| invalid("fades", "fade durations overflow"))?;
            if let Some(playable) = request.trim.as_view().playable_duration_ms(0)
                && total_fade > playable
            {
                return Err(invalid(
                    "fades",
                    format!(
                        "fade_in_ms + fade_out_ms ({total_fade}) exceeds playable ({playable})"
                    ),
                ));
            }
        }
    }
    Ok(timeout)
}

fn run_export(
    backend: &FfmpegCliBackend,
    source: &Path,
    dest: &ValidatedDestination,
    request: &MediaExportRequest,
    timeout: Duration,
    low_disk_space_warning_bytes: Option<u64>,
    signals: &JobSignals,
) -> Result<MediaExportResult, MediaJobError> {
    let deadline = Instant::now() + timeout;
    let meta = probe_local(backend, source, signals)?;
    let _ = remaining_timeout(deadline)?;

    let has_video = meta.width > 0;
    let has_audio = meta.audio_tracks > 0;
    if has_video && !dest.container.allows_video() {
        return Err(invalid(
            "destination",
            "video exports require .mp4, .mkv or .mov",
        ));
    }

    let kept_spans = request.trim.kept_spans(meta.duration_ms)?;
    let expected_duration_ms: u64 = kept_spans.iter().map(TimeSpan::duration_ms).sum();
    if request.mode == ExportMode::FrameAccurate {
        let total_fade = request
            .fades
            .fade_in_ms
            .checked_add(request.fades.fade_out_ms)
            .ok_or_else(|| invalid("fades", "fade durations overflow"))?;
        if total_fade > expected_duration_ms {
            return Err(invalid(
                "fades",
                format!(
                    "fade_in_ms + fade_out_ms ({total_fade}) exceeds playable ({expected_duration_ms})"
                ),
            ));
        }
    }

    let staging = ExportStaging::create(dest)?;
    let (video_encoder, audio_encoder) = match request.mode {
        ExportMode::StreamCopy => {
            run_stream_copy(
                backend,
                source,
                &meta,
                &kept_spans,
                dest.container,
                &staging,
                deadline,
                signals,
            )?;
            (
                has_video.then(|| "copy".to_owned()),
                has_audio.then(|| "copy".to_owned()),
            )
        }
        ExportMode::FrameAccurate => run_frame_accurate(
            backend,
            source,
            &meta,
            &kept_spans,
            expected_duration_ms,
            request,
            dest.container,
            &staging,
            deadline,
            signals,
        )?,
    };

    if signals.cancelled() {
        return Err(MediaJobError::Cancelled);
    }
    let _ = remaining_timeout(deadline)?;

    let bytes_written = staging.verify_file(staging.path())?.len();
    if bytes_written == 0 {
        return Err(MediaJobError::ToolFailed(
            "export produced an empty output file".into(),
        ));
    }
    let out_meta = probe_local(backend, staging.path(), signals)?;
    if signals.cancelled() {
        return Err(MediaJobError::Cancelled);
    }

    staging.commit_no_overwrite()?;

    Ok(MediaExportResult {
        destination: dest.path.clone(),
        mode: request.mode,
        keyframe_aligned: request.mode == ExportMode::StreamCopy,
        kept_spans,
        expected_duration_ms,
        actual_duration_ms: out_meta.duration_ms,
        bytes_written,
        has_video: out_meta.width > 0,
        has_audio: out_meta.audio_tracks > 0,
        video_encoder,
        audio_encoder,
        low_disk_space_warning_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_stream_copy(
    backend: &FfmpegCliBackend,
    source: &Path,
    meta: &MediaMetadata,
    spans: &[TimeSpan],
    container: ExportContainer,
    staging: &ExportStaging<'_>,
    deadline: Instant,
    signals: &JobSignals,
) -> Result<(), MediaJobError> {
    let temp_output = staging.path();
    if spans.len() == 1 {
        let span = spans[0];
        let cmd = build_stream_copy_span_command(
            backend,
            source,
            meta,
            span,
            container,
            true,
            temp_output,
        );
        let timeout = remaining_timeout(deadline)?;
        staging.verify_new_output(temp_output)?;
        run_tool(
            cmd,
            &[],
            span.duration_ms().saturating_mul(1_000),
            timeout,
            signals,
        )?;
        return Ok(());
    }

    let total_ms: u64 = spans.iter().map(TimeSpan::duration_ms).sum();
    let mut elapsed_ms = 0_u64;
    let mut concat_manifest = String::from("ffconcat version 1.0\n");
    let mut segments = Vec::with_capacity(spans.len());

    for (index, &span) in spans.iter().enumerate() {
        let seg_name = format!("seg_{index:04}.{}", container.extension());
        let seg_path = staging.dir().join(&seg_name);
        let start_permille = scaled_permille(elapsed_ms, total_ms, 800);
        elapsed_ms = elapsed_ms.saturating_add(span.duration_ms());
        let end_permille = scaled_permille(elapsed_ms, total_ms, 800).max(start_permille);

        let cmd = build_stream_copy_span_command(
            backend, source, meta, span, container, false, &seg_path,
        );
        let timeout = remaining_timeout(deadline)?;
        staging.verify_new_output(&seg_path)?;
        run_tool_range(
            cmd,
            &[],
            span.duration_ms().saturating_mul(1_000),
            (start_permille, end_permille),
            timeout,
            signals,
        )?;
        let _ = writeln!(concat_manifest, "file '{seg_name}'");
        segments.push(seg_path);
    }

    let list_path = staging.dir().join("list.ffconcat");
    staging.write_file(&list_path, &concat_manifest)?;

    let mut concat_cmd = backend.ffmpeg();
    concat_cmd.current_dir(staging.dir()).args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-n",
        "-progress",
        "pipe:1",
        "-f",
        "concat",
        "-safe",
        "1",
        "-i",
        "list.ffconcat",
        "-map",
        "0",
        "-c",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
    ]);
    if container.uses_faststart() {
        concat_cmd.args(["-movflags", "+faststart"]);
    }
    concat_cmd
        .args(["-f", container.ffmpeg_muxer()])
        .arg(temp_output);

    let timeout = remaining_timeout(deadline)?;
    staging.verify_file(&list_path)?;
    for segment in segments {
        staging.verify_file(&segment)?;
    }
    staging.verify_new_output(temp_output)?;
    run_tool_range(
        concat_cmd,
        &[],
        total_ms.saturating_mul(1_000),
        (800, 999),
        timeout,
        signals,
    )?;
    Ok(())
}

fn build_stream_copy_span_command(
    backend: &FfmpegCliBackend,
    source: &Path,
    meta: &MediaMetadata,
    span: TimeSpan,
    container: ExportContainer,
    final_output: bool,
    output_path: &Path,
) -> Command {
    let mut cmd = backend.ffmpeg();
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-n",
        "-progress",
        "pipe:1",
    ]);
    if span.start_ms > 0 {
        cmd.args(["-ss", &seconds(span.start_ms)]);
    }
    cmd.arg("-i").arg(input_arg(source));
    if span.start_ms > 0 || span.end_ms < meta.duration_ms {
        cmd.args(["-t", &seconds(span.duration_ms())]);
    }
    if meta.width > 0 {
        cmd.args(["-map", "0:V:0"]);
    } else {
        cmd.arg("-vn");
    }
    if meta.audio_tracks > 0 {
        cmd.args(["-map", "0:a:0"]);
    } else {
        cmd.arg("-an");
    }
    cmd.args([
        "-sn",
        "-dn",
        "-c",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
    ]);
    if final_output && container.uses_faststart() {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.args(["-f", container.ffmpeg_muxer()]).arg(output_path);
    cmd
}

#[allow(clippy::too_many_arguments)]
fn run_frame_accurate(
    backend: &FfmpegCliBackend,
    source: &Path,
    meta: &MediaMetadata,
    spans: &[TimeSpan],
    expected_duration_ms: u64,
    request: &MediaExportRequest,
    container: ExportContainer,
    staging: &ExportStaging<'_>,
    deadline: Instant,
    signals: &JobSignals,
) -> Result<(Option<String>, Option<String>), MediaJobError> {
    let has_video = meta.width > 0;
    let has_audio = meta.audio_tracks > 0;

    let selected_video = if has_video {
        Some(select_video_encoder(
            backend,
            meta,
            &request.encode,
            signals,
        )?)
    } else {
        None
    };
    let _ = remaining_timeout(deadline)?;

    let odd_dimensions =
        has_video && (!meta.width.is_multiple_of(2) || !meta.height.is_multiple_of(2));
    let graph = build_frame_accurate_filtergraph(
        spans,
        has_video,
        has_audio,
        odd_dimensions,
        selected_video,
        request.fades,
        expected_duration_ms,
    );

    let (cmd, script_path, video_encoder_name, audio_encoder_name) = build_frame_accurate_command(
        backend,
        source,
        meta,
        &graph,
        selected_video,
        has_audio,
        &request.encode,
        container,
        staging,
    )?;

    let timeout = remaining_timeout(deadline)?;
    if let Some(path) = script_path {
        staging.verify_file(&path)?;
    }
    staging.verify_new_output(staging.path())?;
    run_tool(
        cmd,
        &[],
        expected_duration_ms.saturating_mul(1_000),
        timeout,
        signals,
    )?;
    Ok((video_encoder_name, audio_encoder_name))
}

type EncodeCommand = (Command, Option<PathBuf>, Option<String>, Option<String>);

#[allow(clippy::too_many_arguments)]
fn build_frame_accurate_command(
    backend: &FfmpegCliBackend,
    source: &Path,
    meta: &MediaMetadata,
    graph: &str,
    selected_video: Option<(EncoderPreference, &'static str)>,
    has_audio: bool,
    encode: &FrameAccurateOptions,
    container: ExportContainer,
    staging: &ExportStaging<'_>,
) -> Result<EncodeCommand, MediaJobError> {
    let mut script_path = None;
    let mut cmd = backend.ffmpeg();
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-n",
        "-threads",
        "2",
        "-filter_threads",
        "1",
        "-progress",
        "pipe:1",
    ]);

    let vaapi = matches!(selected_video, Some((EncoderPreference::Vaapi, _)));
    if vaapi {
        cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
    }
    cmd.arg("-i").arg(input_arg(source));

    if graph.len() > INLINE_FILTER_LIMIT {
        let path = staging.dir().join("graph.txt");
        staging.write_file(&path, graph)?;
        cmd.arg("-filter_complex_script").arg(&path);
        script_path = Some(path);
    } else {
        cmd.args(["-filter_complex", graph]);
    }

    let video_encoder_name =
        apply_video_encode_args(&mut cmd, meta, selected_video, encode, container, vaapi);
    let audio_encoder_name = apply_audio_encode_args(&mut cmd, has_audio, encode, container);

    cmd.args(["-sn", "-dn"]);
    if container.uses_faststart() {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.args(["-f", container.ffmpeg_muxer()])
        .arg(staging.path());
    Ok((cmd, script_path, video_encoder_name, audio_encoder_name))
}

fn apply_video_encode_args(
    cmd: &mut Command,
    meta: &MediaMetadata,
    selected_video: Option<(EncoderPreference, &'static str)>,
    encode: &FrameAccurateOptions,
    container: ExportContainer,
    vaapi: bool,
) -> Option<String> {
    let Some((kind, encoder)) = selected_video else {
        cmd.arg("-vn");
        return None;
    };
    let gop = ((u64::from(meta.rate.num) * 2 + u64::from(meta.rate.den) / 2)
        / u64::from(meta.rate.den))
    .max(1);
    cmd.args([
        "-map",
        "[vout]",
        "-c:v",
        encoder,
        "-threads:v",
        "2",
        "-g",
        &gop.to_string(),
        "-b:v",
        &format!("{}k", encode.video_bitrate_kbps),
    ]);
    if !vaapi {
        let pix_fmt = crate::hardware::encoder_pixel_format(encoder).unwrap_or("yuv420p");
        cmd.args(["-pix_fmt", pix_fmt]);
    }
    if kind == EncoderPreference::VideoToolbox {
        cmd.args(["-bf", "0", "-allow_sw", "1"]);
    }
    if encoder == "hevc_videotoolbox" && container != ExportContainer::Mkv {
        cmd.args(["-tag:v", "hvc1"]);
    }
    if matches!(encoder, "libx264" | "libx265") {
        cmd.args(["-preset", "veryfast"]);
    }
    Some(encoder.to_owned())
}

fn apply_audio_encode_args(
    cmd: &mut Command,
    has_audio: bool,
    encode: &FrameAccurateOptions,
    container: ExportContainer,
) -> Option<String> {
    if !has_audio {
        cmd.arg("-an");
        return None;
    }
    let codec = container.default_audio_encoder();
    cmd.args(["-map", "[aout]", "-c:a", codec]);
    if container.audio_supports_bitrate() {
        cmd.args(["-b:a", &format!("{}k", encode.audio_bitrate_kbps)]);
    }
    Some(codec.to_owned())
}

fn select_video_encoder(
    backend: &FfmpegCliBackend,
    meta: &MediaMetadata,
    encode: &FrameAccurateOptions,
    signals: &JobSignals,
) -> Result<(EncoderPreference, &'static str), MediaJobError> {
    // Hardware probes run at 256x256; smaller clips can fall below a GPU encoder's minimum.
    let effective_pref = if (meta.width < 256 || meta.height < 256)
        && !(cfg!(target_os = "macos") && meta.width >= 128 && meta.height >= 128)
    {
        EncoderPreference::Software
    } else {
        encode.encoder
    };
    let probe = HwAccelProbe::new(backend.clone());
    HwAccelProbe::open_encoder(
        effective_pref,
        encode.video_codec,
        "media_export",
        |kind| {
            if signals.cancelled() {
                return Err(VideoError::EngineDisconnected);
            }
            if kind == EncoderPreference::VideoToolbox && (meta.width < 128 || meta.height < 128) {
                return Err(VideoError::EncoderInitFailed {
                    reason: "VideoToolbox requires encoded dimensions of at least 128x128".into(),
                });
            }
            probe
                .verify_encoder(kind, encode.video_codec, signals.flag())
                .ok_or_else(|| VideoError::EncoderInitFailed {
                    reason: "selected codec failed its smoke test".into(),
                })
        },
        |_| {},
    )
    .map_err(|error| {
        if signals.cancelled() {
            MediaJobError::Cancelled
        } else {
            MediaJobError::ToolUnavailable(error.to_string())
        }
    })
}

pub(crate) fn build_frame_accurate_filtergraph(
    spans: &[TimeSpan],
    has_video: bool,
    has_audio: bool,
    odd_dimensions: bool,
    video_encoder: Option<(EncoderPreference, &str)>,
    fades: AudioFadeSpec,
    expected_duration_ms: u64,
) -> String {
    let mut parts = Vec::new();
    if has_video {
        append_video_filter(&mut parts, spans, odd_dimensions, video_encoder);
    }
    if has_audio {
        append_audio_filter(&mut parts, spans, fades, expected_duration_ms);
    }
    parts.join(";")
}

fn append_video_filter(
    parts: &mut Vec<String>,
    spans: &[TimeSpan],
    odd_dimensions: bool,
    video_encoder: Option<(EncoderPreference, &str)>,
) {
    let count = spans.len();
    let vaapi = matches!(video_encoder, Some((EncoderPreference::Vaapi, _)));
    let pix_fmt = video_encoder
        .and_then(|(_, encoder)| crate::hardware::encoder_pixel_format(encoder))
        .unwrap_or("yuv420p");
    let odd_fix = if odd_dimensions {
        ",scale=max(2\\,trunc(iw/2)*2):max(2\\,trunc(ih/2)*2)"
    } else {
        ""
    };
    let format_tail = if vaapi {
        format!("{odd_fix},format=nv12,hwupload")
    } else {
        format!("{odd_fix},format={pix_fmt}")
    };
    if count == 1 {
        let span = spans[0];
        parts.push(format!(
            "[0:V:0]trim=start={}:end={},setpts=PTS-STARTPTS{format_tail}[vout]",
            seconds(span.start_ms),
            seconds(span.end_ms),
        ));
        return;
    }
    let mut split_labels = String::new();
    let mut concat_labels = String::new();
    for index in 0..count {
        let _ = write!(split_labels, "[vs{index}]");
        let _ = write!(concat_labels, "[v{index}]");
    }
    parts.push(format!("[0:V:0]split={count}{split_labels}"));
    for (index, span) in spans.iter().enumerate() {
        parts.push(format!(
            "[vs{index}]trim=start={}:end={},setpts=PTS-STARTPTS[v{index}]",
            seconds(span.start_ms),
            seconds(span.end_ms),
        ));
    }
    parts.push(format!(
        "{concat_labels}concat=n={count}:v=1:a=0{format_tail}[vout]"
    ));
}

fn append_audio_filter(
    parts: &mut Vec<String>,
    spans: &[TimeSpan],
    fades: AudioFadeSpec,
    expected_duration_ms: u64,
) {
    let count = spans.len();
    let mut fade_tail = String::new();
    if fades.fade_in_ms > 0 {
        let _ = write!(
            fade_tail,
            ",afade=t=in:st=0:d={}",
            seconds(fades.fade_in_ms)
        );
    }
    if fades.fade_out_ms > 0 {
        let fade_out_start = expected_duration_ms.saturating_sub(fades.fade_out_ms);
        let _ = write!(
            fade_tail,
            ",afade=t=out:st={}:d={}",
            seconds(fade_out_start),
            seconds(fades.fade_out_ms),
        );
    }
    if count == 1 {
        let span = spans[0];
        parts.push(format!(
            "[0:a:0]atrim=start={}:end={},asetpts=PTS-STARTPTS{fade_tail}[aout]",
            seconds(span.start_ms),
            seconds(span.end_ms),
        ));
        return;
    }
    let mut split_labels = String::new();
    let mut concat_labels = String::new();
    for index in 0..count {
        let _ = write!(split_labels, "[as{index}]");
        let _ = write!(concat_labels, "[a{index}]");
    }
    parts.push(format!("[0:a:0]asplit={count}{split_labels}"));
    for (index, span) in spans.iter().enumerate() {
        let mut chain = format!(
            "[as{index}]atrim=start={}:end={},asetpts=PTS-STARTPTS",
            seconds(span.start_ms),
            seconds(span.end_ms),
        );
        if fades.splice_crossfade_ms > 0 {
            let dur = span.duration_ms();
            let half = (fades.splice_crossfade_ms / 2).max(1).min(dur / 2);
            if half > 0 {
                if index > 0 {
                    let _ = write!(chain, ",afade=t=in:st=0:d={}:curve=tri", seconds(half));
                }
                if index + 1 < count {
                    let out_st = dur.saturating_sub(half);
                    let _ = write!(
                        chain,
                        ",afade=t=out:st={}:d={}:curve=tri",
                        seconds(out_st),
                        seconds(half),
                    );
                }
            }
        }
        let _ = write!(chain, "[a{index}]");
        parts.push(chain);
    }
    parts.push(format!(
        "{concat_labels}concat=n={count}:v=0:a=1{fade_tail}[aout]"
    ));
}

fn scaled_permille(done: u64, total: u64, max_permille: u16) -> u16 {
    if total == 0 {
        return max_permille;
    }
    let value = done
        .saturating_mul(u64::from(max_permille))
        .saturating_div(total)
        .min(u64::from(max_permille));
    u16::try_from(value).unwrap_or(max_permille)
}
