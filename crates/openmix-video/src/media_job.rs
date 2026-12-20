//! Shared plumbing for bounded, cancellable background media jobs (analysis and export).
//!
//! Every job runs on its own named worker thread, so submitting, polling or cancelling
//! one never touches the control loop, audio engine, compositor or live playback.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt,
    io::{BufRead, BufReader},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::{DiskSpace, FfmpegCliBackend, MediaMetadata};

mod analysis;
mod export;
mod path;
#[cfg(test)]
mod tests;

pub use analysis::{
    BlackDetectConfig, DEFAULT_ANALYSIS_TIMEOUT, DEFAULT_MAX_ANALYSIS_JOBS, DetectionKind,
    DetectionProposal, MediaAnalysisRequest, MediaAnalysisResult, MediaAnalyzer, ProposalRole,
    SilenceDetectConfig,
};
pub use export::{
    AudioFadeSpec, DEFAULT_EXPORT_TIMEOUT, DEFAULT_MAX_EXPORT_JOBS, ExportMode,
    FrameAccurateOptions, MediaExportRequest, MediaExportResult, MediaExporter, TrimSpec,
};

/// Combined handle owning bounded background workers for media analysis and export.
#[derive(Debug, Clone)]
pub struct MediaJobService {
    pub analysis: MediaAnalyzer,
    pub export: MediaExporter,
}

impl MediaJobService {
    /// Creates an analysis and export service using the system disk-space probe.
    #[must_use]
    pub fn new(backend: FfmpegCliBackend) -> Self {
        Self {
            analysis: MediaAnalyzer::new(backend.clone()),
            export: MediaExporter::new(backend),
        }
    }

    /// Creates an analysis and export service with a custom disk-space policy provider.
    #[must_use]
    pub fn with_disk_space(backend: FfmpegCliBackend, disk_space: Arc<dyn DiskSpace>) -> Self {
        Self {
            analysis: MediaAnalyzer::new(backend.clone()),
            export: MediaExporter::with_options(backend, disk_space, DEFAULT_MAX_EXPORT_JOBS),
        }
    }
}

/// Finished jobs retained for status queries before the oldest are pruned.
const MAX_RETAINED_FINISHED: usize = 64;
/// Matching stderr lines retained from one tool run.
const MAX_KEPT_LINES: usize = 50_000;
/// Trailing stderr lines retained for diagnostics.
const TAIL_LINES: usize = 12;

/// Half-open `[start_ms, end_ms)` span in integer milliseconds from media start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TimeSpan {
    pub start_ms: u64,
    pub end_ms: u64,
}

impl TimeSpan {
    #[must_use]
    pub const fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// Typed failure of a media job or of its submission.
#[derive(Debug, Clone, PartialEq, thiserror::Error, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MediaJobError {
    #[error("invalid parameter '{field}': {detail}")]
    InvalidParameter { field: &'static str, detail: String },
    #[error("forbidden path: {0}")]
    ForbiddenPath(String),
    #[error("destination already exists: {0}")]
    DestinationExists(String),
    #[error("source unreadable: {0}")]
    SourceUnreadable(String),
    #[error("insufficient disk space: {available_bytes} bytes free (minimum {required_bytes})")]
    InsufficientDiskSpace {
        available_bytes: u64,
        required_bytes: u64,
    },
    #[error("too many active jobs (limit {max})")]
    TooManyJobs { max: usize },
    #[error("ffmpeg tooling unavailable: {0}")]
    ToolUnavailable(String),
    #[error("ffmpeg failed: {0}")]
    ToolFailed(String),
    #[error("i/o error: {0}")]
    Io(String),
    #[error("job cancelled")]
    Cancelled,
    #[error("job timed out")]
    TimedOut,
}

pub(crate) fn invalid(field: &'static str, detail: impl Into<String>) -> MediaJobError {
    MediaJobError::InvalidParameter {
        field,
        detail: detail.into(),
    }
}

/// Opaque identifier of a submitted job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Lifecycle of a job. `Running` progress is in permille (`0..=999` until finished).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState<T> {
    Running { progress_permille: u16 },
    Succeeded { result: T },
    Failed { error: MediaJobError },
    Cancelled,
    TimedOut,
}

impl<T> JobState<T> {
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        !matches!(self, Self::Running { .. })
    }
}

/// Point-in-time view of one job, ready to serialize for a UI or API.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JobSnapshot<T> {
    pub id: JobId,
    #[serde(flatten)]
    pub state: JobState<T>,
}

/// Cancellation flag and progress shared between a job and its observers.
#[derive(Debug, Default)]
pub(crate) struct JobSignals {
    cancel: AtomicBool,
    progress: AtomicU16,
}

impl JobSignals {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn set_progress(&self, permille: u16) {
        self.progress.store(permille.min(999), Ordering::Relaxed);
    }

    pub(crate) fn flag(&self) -> &AtomicBool {
        &self.cancel
    }
}

struct JobCell<T> {
    signals: Arc<JobSignals>,
    state: Mutex<JobState<T>>,
}

struct TableInner<T> {
    next: AtomicU64,
    max_active: usize,
    jobs: Mutex<BTreeMap<JobId, Arc<JobCell<T>>>>,
}

impl<T> Drop for TableInner<T> {
    fn drop(&mut self) {
        for cell in self.jobs.lock().values() {
            cell.signals.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Bounded registry of background jobs. Dropping the last handle cancels every running job.
pub(crate) struct JobTable<T> {
    inner: Arc<TableInner<T>>,
}

impl<T> Clone for JobTable<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T> fmt::Debug for JobTable<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobTable")
            .field("max_active", &self.inner.max_active)
            .field("tracked_jobs", &self.inner.jobs.lock().len())
            .finish()
    }
}

impl<T: Clone + Send + 'static> JobTable<T> {
    pub(crate) fn new(max_active: usize) -> Self {
        Self {
            inner: Arc::new(TableInner {
                next: AtomicU64::new(1),
                max_active: max_active.max(1),
                jobs: Mutex::default(),
            }),
        }
    }

    pub(crate) fn spawn(
        &self,
        name: &str,
        work: impl FnOnce(&JobSignals) -> Result<T, MediaJobError> + Send + 'static,
    ) -> Result<JobId, MediaJobError> {
        let signals = Arc::new(JobSignals::default());
        let cell = Arc::new(JobCell {
            signals: signals.clone(),
            state: Mutex::new(JobState::Running {
                progress_permille: 0,
            }),
        });
        let id = {
            let mut jobs = self.inner.jobs.lock();
            let active = jobs
                .values()
                .filter(|cell| !cell.state.lock().is_finished())
                .count();
            if active >= self.inner.max_active {
                return Err(MediaJobError::TooManyJobs {
                    max: self.inner.max_active,
                });
            }
            let finished: Vec<JobId> = jobs
                .iter()
                .filter(|(_, cell)| cell.state.lock().is_finished())
                .map(|(id, _)| *id)
                .collect();
            let excess = (finished.len() + 1).saturating_sub(MAX_RETAINED_FINISHED);
            for id in finished.into_iter().take(excess) {
                jobs.remove(&id);
            }
            let id = JobId(self.inner.next.fetch_add(1, Ordering::Relaxed));
            jobs.insert(id, cell.clone());
            id
        };
        let worker = cell.clone();
        let spawned = thread::Builder::new().name(name.into()).spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| work(&worker.signals)))
                .unwrap_or_else(|_| Err(MediaJobError::ToolFailed("job panicked".into())));
            *worker.state.lock() = match outcome {
                Ok(result) => JobState::Succeeded { result },
                Err(MediaJobError::Cancelled) => JobState::Cancelled,
                Err(MediaJobError::TimedOut) => JobState::TimedOut,
                Err(error) => JobState::Failed { error },
            };
        });
        if let Err(error) = spawned {
            self.inner.jobs.lock().remove(&id);
            return Err(MediaJobError::Io(error.to_string()));
        }
        Ok(id)
    }

    pub(crate) fn snapshot(&self, id: JobId) -> Option<JobSnapshot<T>> {
        let cell = self.inner.jobs.lock().get(&id)?.clone();
        let mut state = cell.state.lock().clone();
        if let JobState::Running { progress_permille } = &mut state {
            *progress_permille = cell.signals.progress.load(Ordering::Relaxed);
        }
        Some(JobSnapshot { id, state })
    }

    pub(crate) fn list(&self) -> Vec<JobSnapshot<T>> {
        let ids: Vec<JobId> = self.inner.jobs.lock().keys().copied().collect();
        ids.into_iter().filter_map(|id| self.snapshot(id)).collect()
    }

    /// Requests cancellation; returns whether a still-running job was signalled.
    pub(crate) fn cancel(&self, id: JobId) -> bool {
        let Some(cell) = self.inner.jobs.lock().get(&id).cloned() else {
            return false;
        };
        let running = !cell.state.lock().is_finished();
        if running {
            cell.signals.cancel.store(true, Ordering::Relaxed);
        }
        running
    }
}

/// Input argument for ffmpeg that is always read as a local file, never a protocol URL.
pub(crate) fn input_arg(path: &Path) -> OsString {
    let mut arg = OsString::from("file:");
    arg.push(path);
    arg
}

/// Seconds with millisecond precision for ffmpeg filter and option values.
pub(crate) fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// Remaining time until `deadline`, or [`MediaJobError::TimedOut`] once expired.
pub(crate) fn remaining_timeout(deadline: Instant) -> Result<Duration, MediaJobError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(MediaJobError::TimedOut)
}

/// Probes a local file for duration and stream layout, honouring job cancellation.
pub(crate) fn probe_local(
    backend: &FfmpegCliBackend,
    path: &Path,
    signals: &JobSignals,
) -> Result<MediaMetadata, MediaJobError> {
    if signals.cancelled() {
        return Err(MediaJobError::Cancelled);
    }
    let target = input_arg(path)
        .into_string()
        .map_err(|_| invalid("source", "path is not valid UTF-8"))?;
    let meta = backend
        .probe_media_cancel(&target, signals.flag())
        .map_err(|error| {
            if signals.cancelled() {
                MediaJobError::Cancelled
            } else {
                MediaJobError::SourceUnreadable(error.to_string())
            }
        })?;
    if meta.duration_ms == 0 {
        return Err(MediaJobError::SourceUnreadable(
            "media duration is unknown or zero".into(),
        ));
    }
    if meta.width == 0 && meta.audio_tracks == 0 {
        return Err(MediaJobError::SourceUnreadable(
            "no audio or video stream".into(),
        ));
    }
    Ok(meta)
}

/// Output of one supervised tool run.
pub(crate) struct ToolRun {
    /// Stderr lines containing one of the requested markers, in order.
    pub(crate) kept: Vec<String>,
}

/// Runs `cmd` to completion under a hard timeout and cancellation flag, killing the child
/// on either. `-progress pipe:1` output on stdout drives `signals` against `total_us`.
pub(crate) fn run_tool(
    cmd: Command,
    markers: &'static [&str],
    total_us: u64,
    timeout: Duration,
    signals: &JobSignals,
) -> Result<ToolRun, MediaJobError> {
    run_tool_range(cmd, markers, total_us, (0, 999), timeout, signals)
}

/// Runs `cmd` like [`run_tool`], scaling progress into `[range.0, range.1]` permille.
pub(crate) fn run_tool_range(
    mut cmd: Command,
    markers: &'static [&str],
    total_us: u64,
    range: (u16, u16),
    timeout: Duration,
    signals: &JobSignals,
) -> Result<ToolRun, MediaJobError> {
    if signals.cancelled() {
        return Err(MediaJobError::Cancelled);
    }
    if timeout.is_zero() {
        return Err(MediaJobError::TimedOut);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|error| MediaJobError::ToolUnavailable(error.to_string()))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (lo, hi) = (range.0.min(999), range.1.min(999));
    let span = u64::from(hi.saturating_sub(lo));
    let outcome = thread::scope(|scope| {
        let progress = scope.spawn(|| {
            for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                if let Some(value) = line.strip_prefix("out_time_us=")
                    && let Ok(us) = value.trim().parse::<u64>()
                    && total_us > 0
                {
                    let delta = us.saturating_mul(span) / total_us;
                    let permille = u64::from(lo).saturating_add(delta).min(u64::from(hi));
                    signals.set_progress(u16::try_from(permille).unwrap_or(hi));
                }
            }
        });
        let diagnostics = scope.spawn(|| {
            let mut kept = Vec::new();
            let mut tail = std::collections::VecDeque::new();
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).trim_end().to_owned();
                if markers.iter().any(|marker| line.contains(marker)) {
                    if kept.len() < MAX_KEPT_LINES {
                        kept.push(line);
                    }
                    continue;
                }
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
            (kept, tail.into_iter().collect::<Vec<_>>())
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(error) => break Err(MediaJobError::Io(error.to_string())),
            }
            if signals.cancelled() {
                break Err(MediaJobError::Cancelled);
            }
            if start.elapsed() >= timeout {
                break Err(MediaJobError::TimedOut);
            }
            thread::sleep(Duration::from_millis(10));
        };
        if status.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = progress.join();
        let (kept, tail) = diagnostics.join().unwrap_or_default();
        status.map(|status| (status, kept, tail))
    });
    let (status, kept, tail) = outcome?;
    if !status.success() {
        return Err(MediaJobError::ToolFailed(if tail.is_empty() {
            format!("exit status {status}")
        } else {
            tail.join(" | ")
        }));
    }
    Ok(ToolRun { kept })
}
