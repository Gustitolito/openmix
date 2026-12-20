//! On-demand black-frame (`blackdetect`) and audio-silence (`silencedetect`) analysis.
//!
//! Analysis runs asynchronously on bounded background workers and returns proposals only;
//! it never mutates studio state or interrupts live playback.

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::FfmpegCliBackend;

use super::{
    JobId, JobSignals, JobSnapshot, JobTable, MediaJobError, TimeSpan, input_arg, invalid,
    path::validate_source_path, probe_local, remaining_timeout, run_tool, seconds,
};

/// Default concurrency limit for background analysis workers.
pub const DEFAULT_MAX_ANALYSIS_JOBS: usize = 2;
/// Default hard timeout for one analysis job.
pub const DEFAULT_ANALYSIS_TIMEOUT: Duration = Duration::from_secs(120);

const MIN_DETECT_DURATION_MS: u64 = 10;
const MAX_DETECT_DURATION_MS: u64 = 3_600_000;
const BOUNDARY_TOLERANCE_MS: u64 = 50;
const ANALYSIS_MARKERS: &[&str] = &["black_start:", "silence_start:", "silence_end:"];

/// Parameters for `FFmpeg`'s LGPL `blackdetect` video filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlackDetectConfig {
    /// Minimum contiguous black duration in milliseconds (default `500`).
    pub min_duration_ms: u64,
    /// Fraction of pixels in a frame that must be black (`pic_th`, `0.0..=1.0`, default `0.98`).
    pub picture_ratio: f64,
    /// Normalized pixel luminance threshold (`pix_th`, `0.0..=1.0`, default `0.10`).
    pub pixel_threshold: f64,
}

impl Default for BlackDetectConfig {
    fn default() -> Self {
        Self {
            min_duration_ms: 500,
            picture_ratio: 0.98,
            pixel_threshold: 0.10,
        }
    }
}

impl BlackDetectConfig {
    pub(crate) fn validate(&self) -> Result<(), MediaJobError> {
        if !(MIN_DETECT_DURATION_MS..=MAX_DETECT_DURATION_MS).contains(&self.min_duration_ms) {
            return Err(invalid(
                "black.min_duration_ms",
                format!(
                    "expected {MIN_DETECT_DURATION_MS}..={MAX_DETECT_DURATION_MS} ms, got {}",
                    self.min_duration_ms
                ),
            ));
        }
        if !self.picture_ratio.is_finite() || !(0.0..=1.0).contains(&self.picture_ratio) {
            return Err(invalid("black.picture_ratio", "expected finite 0.0..=1.0"));
        }
        if !self.pixel_threshold.is_finite() || !(0.0..=1.0).contains(&self.pixel_threshold) {
            return Err(invalid(
                "black.pixel_threshold",
                "expected finite 0.0..=1.0",
            ));
        }
        Ok(())
    }
}

/// Parameters for `FFmpeg`'s LGPL `silencedetect` audio filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SilenceDetectConfig {
    /// Noise floor in dBFS (`-120.0..=0.0`, default `-50.0`).
    pub noise_db: f64,
    /// Minimum contiguous silence duration in milliseconds (default `500`).
    pub min_duration_ms: u64,
}

impl Default for SilenceDetectConfig {
    fn default() -> Self {
        Self {
            noise_db: -50.0,
            min_duration_ms: 500,
        }
    }
}

impl SilenceDetectConfig {
    pub(crate) fn validate(&self) -> Result<(), MediaJobError> {
        if !self.noise_db.is_finite() || !(-120.0..=0.0).contains(&self.noise_db) {
            return Err(invalid("silence.noise_db", "expected finite -120.0..=0.0"));
        }
        if !(MIN_DETECT_DURATION_MS..=MAX_DETECT_DURATION_MS).contains(&self.min_duration_ms) {
            return Err(invalid(
                "silence.min_duration_ms",
                format!(
                    "expected {MIN_DETECT_DURATION_MS}..={MAX_DETECT_DURATION_MS} ms, got {}",
                    self.min_duration_ms
                ),
            ));
        }
        Ok(())
    }
}

/// Request to analyze a local media asset for black frames and/or silence spans.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaAnalysisRequest {
    pub source: PathBuf,
    #[serde(default)]
    pub black: Option<BlackDetectConfig>,
    #[serde(default)]
    pub silence: Option<SilenceDetectConfig>,
    #[serde(skip)]
    pub timeout: Option<Duration>,
}

impl MediaAnalysisRequest {
    /// Creates a request enabling both black-frame and silence detection with default thresholds.
    #[must_use]
    pub fn new(source: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            black: Some(BlackDetectConfig::default()),
            silence: Some(SilenceDetectConfig::default()),
            timeout: None,
        }
    }

    pub(crate) fn validate(&self) -> Result<Duration, MediaJobError> {
        if self.black.is_none() && self.silence.is_none() {
            return Err(invalid(
                "detectors",
                "at least one of black or silence detection must be enabled",
            ));
        }
        if let Some(black) = &self.black {
            black.validate()?;
        }
        if let Some(silence) = &self.silence {
            silence.validate()?;
        }
        let timeout = self.timeout.unwrap_or(DEFAULT_ANALYSIS_TIMEOUT);
        if timeout.is_zero() {
            return Err(invalid("timeout", "timeout must be > 0"));
        }
        Ok(timeout)
    }
}

/// Signal modality that triggered a detected candidate span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionKind {
    Black,
    Silence,
    BlackAndSilence,
}

/// Operator review role suggested for a detected span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalRole {
    /// Leading dead section; candidate to accept as `mark_in_ms = span.end_ms`.
    LeadingTrim,
    /// Trailing dead section; candidate to accept as `mark_out_ms = span.start_ms`.
    TrailingTrim,
    /// Interior dead section; candidate to accept as a `SkipSegment`.
    InteriorSkip,
}

/// Proposal returned for operator review without mutating studio state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectionProposal {
    pub span: TimeSpan,
    pub kind: DetectionKind,
    pub role: ProposalRole,
}

/// Normalized results and operator review proposals from a completed analysis job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAnalysisResult {
    pub duration_ms: u64,
    pub has_video: bool,
    pub has_audio: bool,
    pub black_spans: Vec<TimeSpan>,
    pub silence_spans: Vec<TimeSpan>,
    pub proposals: Vec<DetectionProposal>,
    pub suggested_mark_in_ms: Option<u64>,
    pub suggested_mark_out_ms: Option<u64>,
    pub suggested_skips: Vec<TimeSpan>,
}

/// Bounded asynchronous runner for black-frame and silence detection jobs.
#[derive(Debug, Clone)]
pub struct MediaAnalyzer {
    backend: FfmpegCliBackend,
    jobs: JobTable<MediaAnalysisResult>,
}

impl MediaAnalyzer {
    #[must_use]
    pub fn new(backend: FfmpegCliBackend) -> Self {
        Self::with_max_active(backend, DEFAULT_MAX_ANALYSIS_JOBS)
    }

    #[must_use]
    pub fn with_max_active(backend: FfmpegCliBackend, max_active: usize) -> Self {
        Self {
            backend,
            jobs: JobTable::new(max_active),
        }
    }

    /// Validates parameters, then checks the file and runs detection on a worker.
    pub fn submit(&self, request: MediaAnalysisRequest) -> Result<JobId, MediaJobError> {
        let timeout = request.validate()?;
        let backend = self.backend.clone();
        self.jobs.spawn("openmix-media-analyze", move |signals| {
            let source = validate_source_path(&request.source)?;
            run_analysis(&backend, &source, &request, timeout, signals)
        })
    }

    #[must_use]
    pub fn status(&self, id: JobId) -> Option<JobSnapshot<MediaAnalysisResult>> {
        self.jobs.snapshot(id)
    }

    #[must_use]
    pub fn list(&self) -> Vec<JobSnapshot<MediaAnalysisResult>> {
        self.jobs.list()
    }

    /// Requests cancellation of an active job. Returns `true` if a running job was signalled.
    #[must_use]
    pub fn cancel(&self, id: JobId) -> bool {
        self.jobs.cancel(id)
    }
}

fn run_analysis(
    backend: &FfmpegCliBackend,
    source: &Path,
    request: &MediaAnalysisRequest,
    timeout: Duration,
    signals: &JobSignals,
) -> Result<MediaAnalysisResult, MediaJobError> {
    let deadline = Instant::now() + timeout;
    let meta = probe_local(backend, source, signals)?;
    let remaining = remaining_timeout(deadline)?;
    let has_video = meta.width > 0;
    let has_audio = meta.audio_tracks > 0;
    let black_cfg = request.black.as_ref().filter(|_| has_video);
    let silence_cfg = request.silence.as_ref().filter(|_| has_audio);

    if black_cfg.is_none() && silence_cfg.is_none() {
        return Ok(MediaAnalysisResult {
            duration_ms: meta.duration_ms,
            has_video,
            has_audio,
            black_spans: Vec::new(),
            silence_spans: Vec::new(),
            proposals: Vec::new(),
            suggested_mark_in_ms: None,
            suggested_mark_out_ms: None,
            suggested_skips: Vec::new(),
        });
    }

    let cmd = build_analysis_command(backend, source, black_cfg, silence_cfg);
    let total_us = meta.duration_ms.saturating_mul(1_000);
    let output = run_tool(cmd, ANALYSIS_MARKERS, total_us, remaining, signals)?;
    let (raw_black, raw_silence) = parse_detection_lines(&output.kept, meta.duration_ms);
    let black_spans = normalize_spans(raw_black, meta.duration_ms);
    let silence_spans = normalize_spans(raw_silence, meta.duration_ms);
    let (proposals, suggested_mark_in_ms, suggested_mark_out_ms, suggested_skips) =
        build_proposals(meta.duration_ms, &black_spans, &silence_spans);

    Ok(MediaAnalysisResult {
        duration_ms: meta.duration_ms,
        has_video,
        has_audio,
        black_spans,
        silence_spans,
        proposals,
        suggested_mark_in_ms,
        suggested_mark_out_ms,
        suggested_skips,
    })
}

pub(crate) fn build_analysis_command(
    backend: &FfmpegCliBackend,
    source: &Path,
    black: Option<&BlackDetectConfig>,
    silence: Option<&SilenceDetectConfig>,
) -> Command {
    let mut cmd = backend.ffmpeg();
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-nostats",
        "-loglevel",
        "info",
        "-threads",
        "2",
        "-filter_threads",
        "1",
        "-progress",
        "pipe:1",
        "-i",
    ])
    .arg(input_arg(source));

    if let Some(cfg) = black {
        let filter = format!(
            "blackdetect=d={}:pic_th={:.4}:pix_th={:.4}",
            seconds(cfg.min_duration_ms),
            cfg.picture_ratio,
            cfg.pixel_threshold,
        );
        cmd.args(["-map", "0:V:0", "-vf", &filter]);
    } else {
        cmd.arg("-vn");
    }

    if let Some(cfg) = silence {
        let filter = format!(
            "silencedetect=noise={:.2}dB:d={}",
            cfg.noise_db,
            seconds(cfg.min_duration_ms),
        );
        cmd.args(["-map", "0:a:0", "-af", &filter]);
    } else {
        cmd.arg("-an");
    }

    cmd.args(["-sn", "-dn", "-f", "null", "-"]);
    cmd
}

pub(crate) fn parse_detection_lines(
    lines: &[String],
    duration_ms: u64,
) -> (Vec<TimeSpan>, Vec<TimeSpan>) {
    let mut black = Vec::new();
    let mut silence = Vec::new();
    let mut open_silence_start: Option<u64> = None;

    for line in lines {
        if let (Some(start_ms), Some(end_ms)) = (
            extract_metric_ms(line, "black_start:"),
            extract_metric_ms(line, "black_end:"),
        ) {
            black.push(TimeSpan { start_ms, end_ms });
        }
        if let Some(start_ms) = extract_metric_ms(line, "silence_start:") {
            open_silence_start = Some(start_ms);
        }
        if let Some(end_ms) = extract_metric_ms(line, "silence_end:") {
            let start_ms = open_silence_start.take().or_else(|| {
                extract_metric_ms(line, "silence_duration:")
                    .map(|duration| end_ms.saturating_sub(duration))
            });
            if let Some(start_ms) = start_ms {
                silence.push(TimeSpan { start_ms, end_ms });
            }
        }
    }

    // `silencedetect` emits `silence_start` only after `min_duration` has elapsed and may
    // omit `silence_end` when silence extends to EOF.
    if let Some(start_ms) = open_silence_start
        && start_ms < duration_ms
    {
        silence.push(TimeSpan {
            start_ms,
            end_ms: duration_ms,
        });
    }

    (black, silence)
}

fn extract_metric_ms(line: &str, key: &str) -> Option<u64> {
    let rest = line.split_once(key)?.1.trim_start();
    let token = rest
        .split(|ch: char| ch.is_whitespace() || ch == '|')
        .next()?;
    parse_seconds_to_ms(token)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "non-negative finite FFmpeg timestamp in seconds is clamped before converting to ms"
)]
fn parse_seconds_to_ms(token: &str) -> Option<u64> {
    let value: f64 = token.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    if value <= 0.0 {
        return Some(0);
    }
    let ms = (value * 1_000.0).round();
    Some(ms.min(u64::MAX as f64) as u64)
}

pub(crate) fn normalize_spans(spans: Vec<TimeSpan>, duration_ms: u64) -> Vec<TimeSpan> {
    let mut cleaned: Vec<TimeSpan> = spans
        .into_iter()
        .map(|span| TimeSpan {
            start_ms: span.start_ms.min(duration_ms),
            end_ms: span.end_ms.min(duration_ms),
        })
        .filter(|span| span.start_ms < span.end_ms)
        .collect();
    cleaned.sort();

    let mut merged: Vec<TimeSpan> = Vec::with_capacity(cleaned.len());
    for span in cleaned {
        if let Some(last) = merged.last_mut()
            && span.start_ms <= last.end_ms
        {
            last.end_ms = last.end_ms.max(span.end_ms);
            continue;
        }
        merged.push(span);
    }
    merged
}

pub(crate) fn build_proposals(
    duration_ms: u64,
    black_spans: &[TimeSpan],
    silence_spans: &[TimeSpan],
) -> (
    Vec<DetectionProposal>,
    Option<u64>,
    Option<u64>,
    Vec<TimeSpan>,
) {
    let mut black_matched = vec![false; black_spans.len()];
    let mut silence_matched = vec![false; silence_spans.len()];
    let mut candidates: Vec<(TimeSpan, DetectionKind)> = Vec::new();

    for (bi, b) in black_spans.iter().enumerate() {
        for (si, s) in silence_spans.iter().enumerate() {
            let start_ms = b.start_ms.max(s.start_ms);
            let end_ms = b.end_ms.min(s.end_ms);
            if start_ms < end_ms {
                black_matched[bi] = true;
                silence_matched[si] = true;
                candidates.push((
                    TimeSpan { start_ms, end_ms },
                    DetectionKind::BlackAndSilence,
                ));
            }
        }
    }
    for (bi, b) in black_spans.iter().enumerate() {
        if !black_matched[bi] {
            candidates.push((*b, DetectionKind::Black));
        }
    }
    for (si, s) in silence_spans.iter().enumerate() {
        if !silence_matched[si] {
            candidates.push((*s, DetectionKind::Silence));
        }
    }

    let trailing_edge = duration_ms.saturating_sub(BOUNDARY_TOLERANCE_MS);
    let mut proposals: Vec<DetectionProposal> = candidates
        .into_iter()
        .filter_map(|(span, kind)| {
            let touches_start = span.start_ms <= BOUNDARY_TOLERANCE_MS;
            let touches_end = span.end_ms >= trailing_edge;
            let role = match (touches_start, touches_end) {
                (true, false) if span.end_ms < duration_ms => ProposalRole::LeadingTrim,
                (false, true) if span.start_ms > 0 => ProposalRole::TrailingTrim,
                (false, false) => ProposalRole::InteriorSkip,
                _ => return None,
            };
            Some(DetectionProposal { span, kind, role })
        })
        .collect();
    proposals.sort_by_key(|proposal| (proposal.span.start_ms, proposal.span.end_ms));

    let suggested_mark_in_ms = proposals
        .iter()
        .filter(|p| p.role == ProposalRole::LeadingTrim)
        .map(|p| p.span.end_ms)
        .max();
    let raw_mark_out_ms = proposals
        .iter()
        .filter(|p| p.role == ProposalRole::TrailingTrim)
        .map(|p| p.span.start_ms)
        .min();

    let (suggested_mark_in_ms, suggested_mark_out_ms) =
        match (suggested_mark_in_ms, raw_mark_out_ms) {
            (Some(in_ms), Some(out_ms)) if in_ms >= out_ms => (None, None),
            pair => pair,
        };

    let eff_in = suggested_mark_in_ms.unwrap_or(0);
    let eff_out = suggested_mark_out_ms.unwrap_or(duration_ms);
    let raw_skips: Vec<TimeSpan> = proposals
        .iter()
        .filter(|p| p.role == ProposalRole::InteriorSkip)
        .map(|p| TimeSpan {
            start_ms: p.span.start_ms.max(eff_in),
            end_ms: p.span.end_ms.min(eff_out),
        })
        .collect();
    let mut suggested_skips = normalize_spans(raw_skips, eff_out);
    let skipped_ms: u64 = suggested_skips.iter().map(TimeSpan::duration_ms).sum();
    if skipped_ms >= eff_out.saturating_sub(eff_in) {
        suggested_skips.clear();
    }

    (
        proposals,
        suggested_mark_in_ms,
        suggested_mark_out_ms,
        suggested_skips,
    )
}
