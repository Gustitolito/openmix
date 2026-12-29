use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use crossbeam_channel::{Receiver, Sender, bounded};
use openmix_core::preflight::ProtectedRoute;
use openmix_core::{
    AudioBusId, CoreCommand, FrameRate, InputId, InputRecord, InputSourceConfig, InputState, MixId,
    OutputRoutingSource, OverlayState, ProductionSettings, SourceHealth, StreamProtocol,
    StreamStatus, StudioSnapshot,
};

use crate::{
    AudioBridgeFactory, AudioBusTap, CaptureDeviceBackend, ClockMode, ClockTick,
    CompositorFrameSink, CompositorOutputFrame, CompositorOutputTap, CoreCommandSender, DiskAction,
    DiskSpace, EncoderGroupKey, ExternalMediaPlugin, ExternalOutputBackend,
    ExternalOutputBackendKind, FfmpegCliBackend, FfmpegPaths, FrameBufferPool, HwAccelProbe,
    HwDecoderKind, ImageSequenceSource, IsoRecorderManager, MasterClock, MediaFileSource,
    NullMemorySink, OutputSinkConfig, PlatformCaptureBackend, PlaylistSource, RecordingSink,
    ReferenceClock, ResilientCapture, ScreenCaptureBackend, SeekMode, SourceControl,
    SourceTelemetry, StillImageSource, StreamSinkManager, StreamStats, SyntheticSource,
    SystemDiskSpace, TitleSource, VideoCommand, VideoError, VideoEvent, VideoFrame, VideoSink,
    VideoSource,
    call::{Action as CallAction, CallManager, CallReturnEncoders, CallSources, CallVideoSource},
    ffmpeg::PlaylistOpen,
    recording::{GRACEFUL_DRAIN_TIMEOUT, SHUTDOWN_DRAIN_TIMEOUT},
    streaming::channel_index,
};

/// Actual or opening video route with the audio buses attached to that sink.
pub type SinkRoute = (ProtectedRoute, OutputRoutingSource, Vec<AudioBusId>);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct VideoTelemetrySnapshot {
    pub master_fps_actual: f32,
    pub master_missed_ticks: u64,
    pub pool_allocated_bytes: usize,
    pub pool_in_use_buffers: usize,
    pub sources: BTreeMap<InputId, SourceTelemetry>,
    pub streams: [StreamStats; 3],
    pub recording_bytes_written: u64,
    pub iso_active_writers: usize,
    pub dropped_encoder_total: u64,
}

#[derive(Debug, Default)]
pub struct VideoEngineBuilder {
    browser: Option<Arc<dyn crate::BrowserBackend>>,
    capture: Option<Arc<dyn CaptureDeviceBackend>>,
    screen: Option<Arc<dyn ScreenCaptureBackend>>,
    external_backend: Option<Arc<dyn ExternalOutputBackend>>,
    plugin_dirs: Option<Vec<std::path::PathBuf>>,
    plugins: Vec<Arc<dyn ExternalMediaPlugin>>,
    audio: Option<Arc<dyn AudioBridgeFactory>>,
    reference: Option<Arc<dyn ReferenceClock>>,
    compositor: Option<Arc<dyn CompositorFrameSink>>,
    output: Option<Arc<dyn CompositorOutputTap>>,
    core: Option<Arc<dyn CoreCommandSender>>,
    clock_mode: ClockMode,
    ffmpeg: FfmpegPaths,
    decoder: HwDecoderKind,
    disk: Option<Arc<dyn DiskSpace>>,
    call_server: crate::CallServerConfig,
}

impl VideoEngineBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_browser_backend(mut self, backend: Arc<dyn crate::BrowserBackend>) -> Self {
        self.browser = Some(backend);
        self
    }

    #[must_use]
    pub fn with_capture_backend(mut self, backend: Arc<dyn CaptureDeviceBackend>) -> Self {
        self.capture = Some(backend);
        self
    }

    #[must_use]
    pub fn with_screen_backend(mut self, backend: Arc<dyn ScreenCaptureBackend>) -> Self {
        self.screen = Some(backend);
        self
    }

    #[must_use]
    pub fn with_plugin_dirs(mut self, dirs: Vec<std::path::PathBuf>) -> Self {
        self.plugin_dirs = Some(dirs);
        self
    }
    #[must_use]
    pub fn with_plugin(mut self, plugin: Arc<dyn ExternalMediaPlugin>) -> Self {
        self.plugins.push(plugin);
        self
    }

    #[must_use]
    pub fn with_external_output_backend(mut self, backend: Arc<dyn ExternalOutputBackend>) -> Self {
        self.external_backend = Some(backend);
        self
    }

    #[must_use]
    pub fn with_audio_bridge(mut self, bridge: Arc<dyn AudioBridgeFactory>) -> Self {
        self.audio = Some(bridge);
        self
    }

    #[must_use]
    pub fn with_reference_clock(mut self, clock: Arc<dyn ReferenceClock>) -> Self {
        self.reference = Some(clock);
        self
    }

    #[must_use]
    pub fn with_compositor_sink(mut self, sink: Arc<dyn CompositorFrameSink>) -> Self {
        self.compositor = Some(sink);
        self
    }

    #[must_use]
    pub fn with_compositor_output_tap(mut self, tap: Arc<dyn CompositorOutputTap>) -> Self {
        self.output = Some(tap);
        self
    }

    #[must_use]
    pub fn with_core_sender(mut self, sender: Arc<dyn CoreCommandSender>) -> Self {
        self.core = Some(sender);
        self
    }

    #[must_use]
    pub const fn with_clock_mode(mut self, mode: ClockMode) -> Self {
        self.clock_mode = mode;
        self
    }

    #[must_use]
    pub fn with_ffmpeg_paths(mut self, paths: FfmpegPaths) -> Self {
        self.ffmpeg = paths;
        self
    }

    #[must_use]
    pub const fn with_decoder(mut self, decoder: HwDecoderKind) -> Self {
        self.decoder = decoder;
        self
    }

    #[must_use]
    pub fn with_disk_space(mut self, disk: Arc<dyn DiskSpace>) -> Self {
        self.disk = Some(disk);
        self
    }

    #[must_use]
    pub fn with_call_server_config(mut self, config: crate::CallServerConfig) -> Self {
        self.call_server = config;
        self
    }

    pub fn build(
        self,
        initial_snapshot: Arc<StudioSnapshot>,
        output_config: OutputSinkConfig,
    ) -> Result<VideoEngine, VideoError> {
        let clock = MasterClock::try_new(initial_snapshot.production.frame_rate, self.clock_mode)?;
        let (tx, rx) = bounded(128);
        let (events_tx, events) = bounded(256);
        let (wake_tx, wake_rx) = bounded(1);
        let shared = Arc::new(EngineShared {
            plugin_status: ArcSwap::from_pointee(crate::plugins::PluginStatus::default()),
            cameras: Arc::default(),
            snapshot: ArcSwap::from(initial_snapshot.clone()),
            applied_outputs: AtomicU64::new(0),
            failed_stop: AtomicU64::new(0),
            routes: ArcSwap::from_pointee(Vec::new()),
            telemetry: ArcSwap::from_pointee(VideoTelemetrySnapshot::default()),
            wake: wake_tx,
            stop: Arc::new(AtomicBool::new(false)),
        });
        let init = shared.clone();
        let run = thread::Builder::new()
            .name("openmix-vid-coord".into())
            .spawn(move || {
                Coordinator::new(
                    self,
                    &initial_snapshot,
                    output_config,
                    events_tx,
                    init.stop.clone(),
                )
                .run(clock, &rx, &wake_rx, &init);
            })
            .map_err(|_| VideoError::EngineDisconnected)?;
        Ok(VideoEngine {
            shared,
            tx,
            events,
            run: Some(run),
        })
    }
}

#[derive(Debug)]
struct EngineShared {
    applied_outputs: AtomicU64,
    failed_stop: AtomicU64,
    plugin_status: ArcSwap<crate::plugins::PluginStatus>,
    cameras: crate::ptz::Cameras,
    snapshot: ArcSwap<StudioSnapshot>,
    telemetry: ArcSwap<VideoTelemetrySnapshot>,
    routes: ArcSwap<Vec<SinkRoute>>,
    wake: Sender<()>,
    stop: Arc<AtomicBool>,
}

#[derive(Debug)]
enum EngineMessage {
    Video(Box<VideoCommand>),
    Step(Sender<()>),
    Source(InputId, SourceControl),
}

pub struct VideoEngine {
    shared: Arc<EngineShared>,
    tx: Sender<EngineMessage>,
    events: Receiver<VideoEvent>,
    run: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for VideoEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoEngine")
            .field(
                "running",
                &self
                    .run
                    .as_ref()
                    .is_some_and(|thread| !thread.is_finished()),
            )
            .finish_non_exhaustive()
    }
}

impl VideoEngine {
    #[must_use]
    pub fn plugin_status(&self) -> Arc<crate::plugins::PluginStatus> {
        self.shared.plugin_status.load_full()
    }
    #[must_use]
    pub fn discovered_ptz_cameras(&self) -> Vec<crate::DiscoveredPtzCamera> {
        self.ptz_discovery_snapshot().as_ref().clone()
    }

    #[must_use]
    pub fn ptz_discovery_snapshot(&self) -> Arc<Vec<crate::DiscoveredPtzCamera>> {
        self.shared.cameras.load_full()
    }
    #[must_use]
    pub fn builder() -> VideoEngineBuilder {
        VideoEngineBuilder::new()
    }

    pub fn dispatch(&self, command: VideoCommand) -> Result<(), VideoError> {
        match &command {
            VideoCommand::UpdateStreamProfile { channel, .. }
            | VideoCommand::ForceKeyframe {
                channel: Some(channel),
            } => {
                channel_index(*channel)?;
            }
            _ => {}
        }
        self.send(EngineMessage::Video(Box::new(command)))
    }

    fn send(&self, message: EngineMessage) -> Result<(), VideoError> {
        self.tx
            .try_send(message)
            .map_err(|_| VideoError::EngineDisconnected)?;
        let _ = self.shared.wake.try_send(());
        Ok(())
    }

    pub fn dispatch_source(&self, id: InputId, command: SourceControl) -> Result<(), VideoError> {
        self.send(EngineMessage::Source(id, command))
    }

    pub fn notify_snapshot(&self, snapshot: Arc<StudioSnapshot>) -> Result<(), VideoError> {
        if self.shared.stop.load(Ordering::Relaxed) {
            return Err(VideoError::EngineDisconnected);
        }
        self.shared.snapshot.store(snapshot);
        let _ = self.shared.wake.try_send(());
        Ok(())
    }

    /// Last snapshot synchronized by the coordinator and latest failed stop revision.
    /// The applied revision advances only after recording and ISO finalizers return.
    #[must_use]
    pub fn output_revisions(&self) -> (u64, u64) {
        (
            self.shared.applied_outputs.load(Ordering::Acquire),
            self.shared.failed_stop.load(Ordering::Acquire),
        )
    }

    pub fn step(&self) -> Result<(), VideoError> {
        let (done, wait) = bounded(1);
        self.send(EngineMessage::Step(done))?;
        wait.recv_timeout(Duration::from_secs(1))
            .map_err(|_| VideoError::EngineDisconnected)
    }

    #[must_use]
    pub fn output_routes(&self) -> Arc<Vec<SinkRoute>> {
        self.shared.routes.load_full()
    }

    #[must_use]
    pub fn telemetry(&self) -> Arc<VideoTelemetrySnapshot> {
        self.shared.telemetry.load_full()
    }

    #[must_use]
    pub fn poll_events(&self) -> Vec<VideoEvent> {
        self.events.try_iter().collect()
    }

    pub fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = self.shared.wake.try_send(());
        if let Some(run) = self.run.take() {
            let _ = run.join();
        }
    }
}

impl Drop for VideoEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone)]
struct SourceContext {
    browser: Arc<dyn crate::BrowserBackend>,
    replay: Arc<crate::replay::ReplayHub>,
    capture: Option<Arc<dyn CaptureDeviceBackend>>,
    screen: Option<Arc<dyn ScreenCaptureBackend>>,
    plugins: Vec<Arc<dyn ExternalMediaPlugin>>,
    audio: Option<Arc<dyn AudioBridgeFactory>>,
    reference: Option<Arc<dyn ReferenceClock>>,
    backend: FfmpegCliBackend,
    production: ProductionSettings,
    pool: Arc<FrameBufferPool>,
    decoder: HwDecoderKind,
    events: Sender<VideoEvent>,
    calls: Arc<CallSources>,
}

impl SourceContext {
    fn platform_capture(&self) -> PlatformCaptureBackend {
        PlatformCaptureBackend::new(self.backend.clone(), self.production.clone())
    }

    fn capture_backend(&self) -> Arc<dyn CaptureDeviceBackend> {
        self.capture
            .clone()
            .unwrap_or_else(|| Arc::new(self.platform_capture()))
    }

    fn screen_backend(&self) -> Arc<dyn ScreenCaptureBackend> {
        self.screen
            .clone()
            .unwrap_or_else(|| Arc::new(self.platform_capture()))
    }

    #[allow(clippy::too_many_lines)]
    fn open(
        &self,
        record: &InputRecord,
        cancel: Arc<AtomicBool>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        let id = record.id;
        let pool = &self.pool;
        let production = &self.production;
        let backend = &self.backend;
        let media = |source: MediaFileSource| {
            source
                .with_audio_bridge(self.audio.clone())
                .with_reference_clock(self.reference.clone())
                .with_decoder(self.decoder, Some(self.events.clone()))
        };
        Ok(match &record.source {
            InputSourceConfig::WebBrowser(config) => Box::new(crate::BrowserSource::new(
                id,
                config.clone(),
                pool.clone(),
                self.browser.clone(),
            )),
            InputSourceConfig::Replay(cfg) => Box::new(crate::replay::ReplaySource::new(
                id,
                cfg.channel,
                self.replay.clone(),
                pool.clone(),
                production.clone(),
                self.audio
                    .as_ref()
                    .and_then(|a| a.attach_input_ingest(id, 48000, 2)),
            )),
            InputSourceConfig::Blank => {
                Box::new(SyntheticSource::blank(id, production.clone(), pool.clone()))
            }
            InputSourceConfig::Color { rgba } => Box::new(SyntheticSource::color(
                id,
                production.clone(),
                pool.clone(),
                *rgba,
            )),
            InputSourceConfig::Call(_) => Box::new(CallVideoSource::new(
                id,
                production.clone(),
                pool.clone(),
                self.calls.read().get(&id).cloned().unwrap_or_default(),
            )),
            InputSourceConfig::TestPattern { pattern, animated } => {
                let source = SyntheticSource::pattern(
                    id,
                    production.clone(),
                    pool.clone(),
                    *pattern,
                    *animated,
                );
                let audio = if *animated {
                    self.audio
                        .as_ref()
                        .and_then(|b| b.attach_input_ingest(id, 48_000, 2))
                } else {
                    None
                };
                Box::new(if let Some(audio) = audio {
                    source.with_audio(audio)
                } else {
                    source
                })
            }
            InputSourceConfig::VideoFile { path } | InputSourceConfig::AudioFile { path } => {
                Box::new(media(MediaFileSource::open_cancellable(
                    id,
                    path,
                    backend.clone(),
                    pool.clone(),
                    &cancel,
                )?))
            }
            InputSourceConfig::Image { path } => {
                Box::new(StillImageSource::open(id, Path::new(path), pool)?)
            }
            InputSourceConfig::ImageSequence { directory, fps } => Box::new(
                ImageSequenceSource::open(id, Path::new(directory), *fps, pool.clone())?,
            ),
            InputSourceConfig::Playlist { items, shuffle } => {
                Box::new(PlaylistSource::open_with(PlaylistOpen {
                    id,
                    items: items.clone(),
                    shuffle: *shuffle,
                    backend: backend.clone(),
                    pool: pool.clone(),
                    audio: self.audio.clone(),
                    reference: self.reference.clone(),
                    cancel,
                    decoder: self.decoder,
                    events: Some(self.events.clone()),
                })?)
            }
            InputSourceConfig::Title { template_path } => Box::new(TitleSource::open(
                id,
                template_path,
                production.clone(),
                pool.clone(),
                record.dynamic_fields.clone(),
            )?),
            InputSourceConfig::CaptureDevice { .. } => {
                let capture = self.capture_backend();
                let config = record.source.clone();
                let pool = pool.clone();
                let audio = self.audio.clone();
                Box::new(ResilientCapture::new(id, move || {
                    capture.open_device(
                        id,
                        &config,
                        pool.clone(),
                        audio
                            .as_ref()
                            .and_then(|b| b.attach_input_ingest(id, 48_000, 2)),
                    )
                }))
            }
            InputSourceConfig::ScreenCapture {
                target,
                capture_cursor,
            } => {
                let backend = self.screen_backend();
                let pool = pool.clone();
                let target = target.clone();
                let cursor = *capture_cursor;
                Box::new(ResilientCapture::new(id, move || {
                    backend.open_screen_source(id, &target, cursor, pool.clone())
                }))
            }
            InputSourceConfig::NetworkStream {
                protocol,
                url,
                latency_ms,
            } => {
                if protocol.uses_media_plugin() {
                    self.plugins
                        .iter()
                        .filter(|plugin| plugin.protocol() == *protocol)
                        .find_map(|plugin| {
                            plugin
                                .open_source(
                                    id,
                                    url,
                                    *latency_ms,
                                    pool.clone(),
                                    self.audio
                                        .as_ref()
                                        .and_then(|b| b.attach_input_ingest(id, 48_000, 2)),
                                )
                                .ok()
                        })
                        .ok_or(VideoError::PluginUnavailable(*protocol))?
                } else {
                    Box::new(media(MediaFileSource::network(
                        id,
                        *protocol,
                        url,
                        *latency_ms,
                        backend.clone(),
                        production,
                        pool.clone(),
                    )?))
                }
            }
            _ => {
                return Err(VideoError::UnsupportedSourceOperation {
                    id,
                    op: "source creation",
                });
            }
        })
    }
}

#[derive(Debug)]
struct SourceWorker {
    tally: Arc<AtomicU8>,
    cancel: Arc<AtomicBool>,
    tick: Sender<ClockTick>,
    controls: Sender<SourceControl>,
    frame: Arc<ArcSwapOption<VideoFrame>>,
    status: Arc<ArcSwap<WorkerStatus>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Debug, Default)]
struct WorkerStatus {
    stats: SourceTelemetry,
    has_audio: Option<bool>,
}

impl SourceWorker {
    fn start(record: Arc<InputRecord>, context: SourceContext) -> Self {
        let (tick, ticks) = bounded(1);
        let (controls, commands) = bounded(32);
        let cancel = Arc::new(AtomicBool::new(false));
        let frame = Arc::new(ArcSwapOption::empty());
        let status = Arc::new(ArcSwap::from_pointee(WorkerStatus {
            stats: SourceTelemetry {
                health: SourceHealth::Connecting,
                ..SourceTelemetry::default()
            },
            has_audio: None,
        }));
        let tally = Arc::new(AtomicU8::new(0));
        let flags = tally.clone();
        let working = cancel.clone();
        let output = frame.clone();
        let publish = status.clone();
        let thread = thread::spawn(move || {
            let mut source = match context.open(&record, working.clone()) {
                Ok(source) => source,
                Err(error) => {
                    let reason = if matches!(error, VideoError::PluginUnavailable(_)) {
                        error.to_string()
                    } else {
                        "source could not be opened".into()
                    };
                    publish.store(Arc::new(WorkerStatus {
                        stats: SourceTelemetry {
                            health: SourceHealth::Error(reason),
                            ..SourceTelemetry::default()
                        },
                        has_audio: None,
                    }));
                    return;
                }
            };
            for command in transport_changes(None, &record) {
                let _ = source.control(command);
            }
            if matches!(record.source, InputSourceConfig::Color { .. }) {
                let _ = source.control(SourceControl::UpdateDynamicFields(
                    record.dynamic_fields.clone(),
                ));
            }
            let mut last = None;
            let mut previous = None;
            while !working.load(Ordering::Relaxed) {
                let current = flags.load(Ordering::Relaxed);
                if previous.replace(current) != Some(current) {
                    source.set_tally(current & 1 != 0, current & 2 != 0);
                }
                crossbeam_channel::select_biased! {
                    recv(commands) -> command => {
                        let Ok(command) = command else { break; };
                        let _ = source.control(command);
                    }
                    recv(ticks) -> tick => {
                        let Ok(mut tick): Result<ClockTick, _> = tick else { break; };
                        if let Some(previous) = last.replace(tick.pts) {
                            let elapsed = tick.pts.to_micros().saturating_sub(previous.to_micros());
                            tick.dt_us = u64::try_from(elapsed).unwrap_or(tick.dt_us);
                        }
                        if let Some(frame) = source.poll_frame(tick) { output.store(Some(frame)); }
                    }
                    default(Duration::from_millis(8)) => continue,
                }
                let mut telemetry = source.telemetry();
                if matches!(
                    record.source,
                    InputSourceConfig::NetworkStream {
                        protocol: StreamProtocol::Ndi
                            | StreamProtocol::WebRtc
                            | StreamProtocol::Sdi
                            | StreamProtocol::Custom
                            | StreamProtocol::Omt,
                        ..
                    }
                ) && matches!(telemetry.health, SourceHealth::Error(_))
                {
                    telemetry.health =
                        SourceHealth::Error("external network plugin reported an error".into());
                }
                publish.store(Arc::new(WorkerStatus {
                    stats: telemetry,
                    has_audio: Some(
                        matches!(record.source, InputSourceConfig::Call(_))
                            || source.capabilities().has_audio,
                    ),
                }));
            }
            source.shutdown();
        });
        Self {
            tally,
            cancel,
            tick,
            controls,
            frame,
            status,
            thread: Some(thread),
        }
    }

    fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for SourceWorker {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn transport_changes(previous: Option<&InputRecord>, current: &InputRecord) -> Vec<SourceControl> {
    let mut updates = Vec::new();
    let prev_pb = previous.map(|p| &p.playback);
    let curr_pb = &current.playback;
    if let InputSourceConfig::Playlist { items, .. } = &current.source {
        if previous.is_some_and(|p| p.source != current.source) {
            updates.push(SourceControl::UpdatePlaylistItems(items.clone()));
        }
        if prev_pb.is_none_or(|p| {
            (p.mark_in_ms, p.mark_out_ms) != (curr_pb.mark_in_ms, curr_pb.mark_out_ms)
        }) {
            updates.push(SourceControl::SetMarkPoints {
                mark_in_ms: curr_pb.mark_in_ms,
                mark_out_ms: curr_pb.mark_out_ms,
            });
        }
    } else {
        let current_trim = current.active_trim_view();
        let trim_changed = previous.is_none_or(|p| {
            let prev_trim = p.active_trim_view();
            (
                prev_trim.mark_in_ms,
                prev_trim.mark_out_ms,
                prev_trim.skip_segments,
            ) != (
                current_trim.mark_in_ms,
                current_trim.mark_out_ms,
                current_trim.skip_segments,
            )
        });
        if trim_changed {
            updates.push(SourceControl::SetTrim {
                mark_in_ms: current_trim.mark_in_ms,
                mark_out_ms: current_trim.mark_out_ms,
                skip_segments: current_trim.skip_segments.to_vec(),
            });
        }
    }
    if prev_pb.is_none_or(|p| p.loop_enabled != curr_pb.loop_enabled) {
        updates.push(SourceControl::SetLoop(curr_pb.loop_enabled));
    }
    if prev_pb.is_none_or(|p| p.playback_rate.to_bits() != curr_pb.playback_rate.to_bits()) {
        updates.push(SourceControl::SetPlaybackRate(curr_pb.playback_rate));
    }
    if let Some(index) = curr_pb.active_playlist_index
        && prev_pb.is_none_or(|p| p.active_playlist_index != Some(index))
    {
        updates.push(SourceControl::SelectPlaylistIndex(index));
    }
    if prev_pb.is_none_or(|p| p.position_ms != curr_pb.position_ms) {
        updates.push(SourceControl::Seek {
            position_ms: curr_pb.position_ms,
            mode: SeekMode::Exact,
        });
    }
    if prev_pb.is_none_or(|p| p.state != curr_pb.state) {
        match curr_pb.state {
            InputState::Paused => updates.push(SourceControl::Pause),
            InputState::Running => updates.push(SourceControl::Play),
            InputState::Completed => {}
        }
    }
    updates
}

fn same_source_worker(previous: &InputSourceConfig, current: &InputSourceConfig) -> bool {
    if previous == current {
        return true;
    }
    match (previous, current) {
        (InputSourceConfig::Call(_), InputSourceConfig::Call(_))
        | (InputSourceConfig::WebBrowser(_), InputSourceConfig::WebBrowser(_)) => true,
        (
            InputSourceConfig::Playlist {
                items: old_items,
                shuffle: old_shuffle,
            },
            InputSourceConfig::Playlist {
                items: new_items,
                shuffle: new_shuffle,
            },
        ) => {
            old_shuffle == new_shuffle
                && old_items.len() == new_items.len()
                && old_items
                    .iter()
                    .zip(new_items)
                    .all(|(old, new)| old.path == new.path)
        }
        _ => false,
    }
}

const PLAYBACK_REPORT_HISTORY: usize = 16;

struct SourceEntry {
    worker: SourceWorker,
    desired: Arc<InputRecord>,
    title_on_air: bool,
    pending: VecDeque<SourceControl>,
    reported: Option<SourceTelemetry>,
    playback_reports: VecDeque<(InputState, u64, Option<usize>)>,
    reported_audio: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct BusReader {
    bus: AudioBusId,
    tap: Option<Box<dyn AudioBusTap>>,
    scratch: Vec<f32>,
    phase: u128,
    offset: u64,
    input: Option<(InputId, Arc<crate::iso_audio::InputAudioRelay>)>,
}

#[derive(Debug)]
struct IsoAudioTracks {
    input: Option<BusReader>,
    buses: Vec<AudioBusId>,
}

impl BusReader {
    fn new(bus: AudioBusId, audio: Option<&Arc<dyn AudioBridgeFactory>>) -> Self {
        Self {
            bus,
            ..Self::from_tap(audio.and_then(|b| b.attach_bus_tap(bus)))
        }
    }

    pub(crate) fn from_tap(tap: Option<Box<dyn AudioBusTap>>) -> Self {
        Self {
            bus: AudioBusId::Master,
            tap,
            scratch: Vec::new(),
            phase: 0,
            offset: 0,
            input: None,
        }
    }

    pub(crate) fn has_tap(&self) -> bool {
        self.tap.is_some()
    }

    pub(crate) fn reserve_frames(&self, rate: FrameRate, steps: u64) -> usize {
        let numerator = 48_000 * u128::from(rate.den);
        let denominator = u128::from(rate.num.max(1));
        let steps = u128::from(steps);
        // Use the same fractional phase and per-step limit as read().
        let numerator = numerator.min(48_000 * denominator);
        let tap_rate = u128::from(self.tap.as_ref().map_or(48_000, |tap| tap.sample_rate()));
        if tap_rate == 48_000 {
            let frames = (self.phase + numerator * steps) / denominator;
            return usize::try_from(frames).unwrap_or(usize::MAX);
        }
        // Resampling rounds each input block up to a whole tap frame.
        let short = numerator / denominator;
        let long_steps = (self.phase + numerator % denominator * steps) / denominator;
        let native_frames = |frames: u128| (frames * tap_rate).div_ceil(48_000);
        let frames =
            native_frames(short) * (steps - long_steps) + native_frames(short + 1) * long_steps;
        usize::try_from(frames).unwrap_or(usize::MAX)
    }

    pub(crate) fn read(&mut self, rate: FrameRate, reserve_frames: usize) -> (&[f32], u64) {
        self.phase += 48_000 * u128::from(rate.den);
        let count = usize::try_from(self.phase / u128::from(rate.num.max(1)))
            .unwrap_or(48_000)
            .min(48_000);
        self.phase %= u128::from(rate.num.max(1));
        self.scratch.resize(count * 2, 0.0);
        self.scratch.fill(0.0);
        if let Some(tap) = &mut self.tap {
            if tap.sample_rate() == 48_000 {
                read_bus_audio(tap.as_mut(), &mut self.scratch, reserve_frames);
            } else {
                let tap_rate = tap.sample_rate() as usize;
                let needed = (count * tap_rate).div_ceil(48_000);
                let mut samples = vec![0.0; needed * 2];
                read_bus_audio(tap.as_mut(), &mut samples, reserve_frames);
                for (index, pair) in self.scratch.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let i = (index * tap.sample_rate() as usize / 48_000) * 2;
                    if let Some(samples) = samples.get(i..i + 2) {
                        pair.copy_from_slice(samples);
                    }
                }
            }
        }
        if let Some((id, relay)) = &self.input {
            relay.read(*id, &mut self.scratch);
        }
        let start = self.offset;
        self.offset += count as u64;
        (&self.scratch, start)
    }
}

fn read_bus_audio(tap: &mut dyn AudioBusTap, samples: &mut [f32], reserve_frames: usize) {
    let rate = tap.sample_rate() as usize;
    let backlog = tap
        .available_frames()
        .saturating_sub(reserve_frames.max(samples.len() / 2));
    if backlog > rate / 100 {
        // Keep 6 ms beyond the burst for the producer's next callback. Drop whole
        // stereo frames so the output sample count and CFR timestamps stay fixed.
        let mut stale = backlog - rate * 6 / 1000;
        let mut discarded = [0.0; 512];
        while stale > 0 {
            let frames = stale.min(discarded.len() / 2);
            if tap.pop_stereo_interleaved(&mut discarded[..frames * 2]) != frames {
                break;
            }
            stale -= frames;
        }
    }
    tap.pop_stereo_interleaved(samples);
}

struct ActiveRecording {
    sink: RecordingSink,
    route: OutputRoutingSource,
    audio: Vec<BusReader>,
    sidecars: crate::captions::sidecar::RecordingSidecars,
    last_caption_cue: u64,
    caption_feed: Option<crate::captions::ts_inject::CaptionFeed>,
}

struct ActiveExternal {
    frames_sent: u64,
    last_error: Option<String>,
    route: OutputRoutingSource,
    audio: BusReader,
    sink: Box<dyn VideoSink>,
}

#[derive(Default)]
struct PacketTelemetry {
    total: u64,
    reported: u64,
    last: Option<Instant>,
    last_packet: Option<Instant>,
}

impl PacketTelemetry {
    fn update(
        &mut self,
        count: u64,
        stopped: bool,
        now: Instant,
        send: impl FnOnce(CoreCommand) -> bool,
    ) {
        self.total = self.total.saturating_add(count);
        if count > 0 {
            self.last_packet = Some(now);
        }
        let idle = self
            .last_packet
            .is_some_and(|last| now.duration_since(last) >= Duration::from_millis(100));
        if self.total == self.reported
            || (!stopped
                && !idle
                && self
                    .last
                    .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1)))
        {
            return;
        }
        if send(CoreCommand::ReportCaptionRuntimeStatus {
            stt_status: None,
            cea608_packets_emitted: Some(self.total),
        }) {
            self.reported = self.total;
            self.last = Some(now);
        }
    }
}

#[test]
fn packet_reports_throttle_flush_and_retry() {
    let mut packets = PacketTelemetry::default();
    let start = Instant::now();
    let mut totals = Vec::new();
    let mut send = |cmd| {
        let CoreCommand::ReportCaptionRuntimeStatus {
            stt_status: None,
            cea608_packets_emitted: Some(total),
        } = cmd
        else {
            panic!("unexpected status")
        };
        totals.push(total);
        true
    };
    for frame in 0..60 {
        packets.update(
            1,
            false,
            start + Duration::from_millis(frame * 17),
            &mut send,
        );
    }
    let now = start + Duration::from_millis(1010);
    packets.update(2, false, now, &mut send);
    packets.update(0, false, now, &mut send);
    assert_eq!(packets.reported, 60);
    let now = now + Duration::from_millis(100);
    packets.update(0, false, now, &mut send);
    assert_eq!(packets.reported, 62);
    packets.update(3, true, now, |_| false);
    packets.update(0, true, now, &mut send);
    assert_eq!(totals, [1, 60, 62, 65]);
}

fn caption_feed_config(
    snapshot: &StudioSnapshot,
) -> Option<crate::captions::ts_inject::CaptionFeedConfig> {
    let config = &snapshot.captions.config;
    if !(config.enabled && config.closed_captions_enabled) {
        return None;
    }
    let channel = crate::captions::cea::Cea608Channel::try_from(config.cea608_channel).ok()?;
    let mode = match config.cea608_mode {
        openmix_core::ClosedCaptionMode::RollUp2 => crate::captions::cea::Cea608Mode::RollUp2,
        openmix_core::ClosedCaptionMode::RollUp3 => crate::captions::cea::Cea608Mode::RollUp3,
        openmix_core::ClosedCaptionMode::RollUp4 => crate::captions::cea::Cea608Mode::RollUp4,
        openmix_core::ClosedCaptionMode::PopOn => crate::captions::cea::Cea608Mode::PopOn,
    };
    let fps_at_least_50 = u64::from(snapshot.production.frame_rate.num)
        >= 50 * u64::from(snapshot.production.frame_rate.den);
    Some(crate::captions::ts_inject::CaptionFeedConfig::new(
        channel,
        mode,
        fps_at_least_50,
    ))
}

impl ActiveExternal {
    fn push(&mut self, frame: CompositorOutputFrame, rate: FrameRate, remaining: u64) {
        match self.sink.push_video_frame(frame) {
            Ok(()) => {
                self.frames_sent = self.frames_sent.saturating_add(1);
                self.last_error = None;
            }
            Err(err) => self.last_error = Some(err.to_string()),
        }
        let (samples, start) = self
            .audio
            .read(rate, self.audio.reserve_frames(rate, remaining));
        if self
            .sink
            .push_audio_interleaved(samples, 48_000, start)
            .is_err()
        {
            self.last_error = Some("external audio delivery failed".into());
        }
    }
}
struct Coordinator {
    stt: crate::captions::stt::Worker,
    registry: crate::plugins::PluginRegistry,
    plugin_scan: Option<JoinHandle<crate::plugins::PluginRegistry>>,
    ptz: crate::ptz::PtzController,
    replay: crate::replay::ReplayCoordinator,
    context: SourceContext,
    stop: Arc<AtomicBool>,
    mode: ClockMode,
    core: Option<Arc<dyn CoreCommandSender>>,
    compositor: Option<Arc<dyn CompositorFrameSink>>,
    output: Option<Arc<dyn CompositorOutputTap>>,
    last_routed: HashMap<OutputRoutingSource, CompositorOutputFrame>,
    disk: Arc<dyn DiskSpace>,
    sources: BTreeMap<InputId, SourceEntry>,
    browser_previews: HashSet<InputId>,
    retired_sources: Vec<SourceWorker>,
    active_snapshot: Option<Arc<StudioSnapshot>>,
    // Cache invalidation by a plugin scan or backend change must not erase
    // the identity of the production owning replay workers and buffered media.
    session_revision: u64,
    config: OutputSinkConfig,
    streams: StreamSinkManager,
    stream_audio: HashMap<EncoderGroupKey, BusReader>,
    recording: [Option<ActiveRecording>; 2],
    iso: IsoRecorderManager,
    iso_audio: BTreeMap<InputId, IsoAudioTracks>,
    iso_buses: BTreeMap<AudioBusId, BusReader>,
    audio_relay: Arc<crate::iso_audio::InputAudioRelay>,
    iso_config: Option<crate::IsoRecorderConfig>,
    external: Option<ActiveExternal>,
    external_backend: Option<Arc<dyn ExternalOutputBackend>>,
    pending_external_failure: Option<(u64, String)>,
    record_requested: bool,
    stop_failed: bool,
    external_requested: bool,
    external_start_revision: u64,
    iso_requested: bool,
    iso_start_revision: u64,
    device_job: Option<DeviceDiscovery>,
    telemetry: VideoTelemetrySnapshot,
    next_report: Instant,
    last_tick: Option<Instant>,
    call_server: crate::CallServerConfig,
    calls: Option<CallManager>,
    call_encoders: Arc<CallReturnEncoders>,
    call_frame_phase: u64,
    caption_config: Option<crate::captions::ts_inject::CaptionFeedConfig>,
    last_caption_feed_cue: u64,
    last_caption_feed_revision: u64,
    caption_packets: PacketTelemetry,
}

struct DeviceDiscovery {
    cancel: Arc<AtomicBool>,
    done: Receiver<()>,
    worker: JoinHandle<()>,
}

impl Coordinator {
    fn new(
        builder: VideoEngineBuilder,
        snapshot: &StudioSnapshot,
        config: OutputSinkConfig,
        events: Sender<VideoEvent>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        let backend = FfmpegCliBackend::new(builder.ffmpeg);
        let mut streams = StreamSinkManager::new(
            backend.clone(),
            snapshot.production.clone(),
            builder.core.clone(),
            Some(events.clone()),
        );
        let caption_config = caption_feed_config(snapshot);
        streams.set_caption_config(caption_config);
        let audio_relay = Arc::new(crate::iso_audio::InputAudioRelay::default());
        let replay = crate::replay::ReplayCoordinator::new();
        let registry = crate::plugins::PluginRegistry::with_defaults(
            builder
                .plugin_dirs
                .unwrap_or_else(crate::plugins::search_paths),
            builder.plugins,
            vec![Arc::new(crate::omt::OmtMediaPlugin::default())],
        );
        let context = SourceContext {
            replay: replay.hub.clone(),
            browser: builder
                .browser
                .unwrap_or_else(|| Arc::new(crate::CdpBrowserBackend::default())),
            capture: builder.capture,
            screen: builder.screen,
            plugins: registry.plugins().to_vec(),
            audio: Some(Arc::new(crate::iso_audio::IsoAudioBridge {
                upstream: builder.audio,
                relay: audio_relay.clone(),
            })),
            reference: builder.reference,
            production: snapshot.production.clone(),
            backend,
            pool: Arc::new(FrameBufferPool::default()),
            decoder: builder.decoder,
            events,
            calls: Arc::default(),
        };
        Self {
            registry,
            plugin_scan: None,
            context,
            replay,
            mode: builder.clock_mode,
            stt: crate::captions::stt::Worker::default(),
            ptz: crate::ptz::PtzController::new(builder.core.clone()),
            core: builder.core,
            compositor: builder.compositor,
            output: builder.output,
            last_routed: HashMap::new(),
            disk: builder.disk.unwrap_or_else(|| Arc::new(SystemDiskSpace)),
            sources: BTreeMap::new(),
            browser_previews: HashSet::new(),
            retired_sources: Vec::new(),
            active_snapshot: None,
            session_revision: snapshot.session_revision,
            config,
            streams,
            stream_audio: HashMap::new(),
            recording: [None, None],
            iso: IsoRecorderManager::with_shutdown_signal(stop.clone()),
            stop,
            iso_audio: BTreeMap::new(),
            iso_buses: BTreeMap::new(),
            audio_relay,
            iso_config: None,
            external: None,
            external_backend: builder.external_backend,
            pending_external_failure: None,
            record_requested: false,
            stop_failed: false,
            external_requested: false,
            external_start_revision: 0,
            iso_requested: false,
            iso_start_revision: 0,
            device_job: None,
            telemetry: VideoTelemetrySnapshot::default(),
            next_report: Instant::now(),
            last_tick: None,
            call_server: builder.call_server,
            calls: None,
            call_encoders: Arc::default(),
            call_frame_phase: 0,
            caption_config,
            last_caption_feed_cue: 0,
            last_caption_feed_revision: 0,
            caption_packets: PacketTelemetry::default(),
        }
    }

    fn run(
        mut self,
        mut clock: MasterClock,
        commands: &Receiver<EngineMessage>,
        wake: &Receiver<()>,
        shared: &EngineShared,
    ) {
        shared
            .plugin_status
            .store(Arc::new(self.registry.status().clone()));
        self.refresh_devices();
        while !shared.stop.load(Ordering::Relaxed) {
            self.finish_plugin_scan(shared);
            let snapshot = shared.snapshot.load_full();
            if self
                .active_snapshot
                .as_ref()
                .is_none_or(|previous| !Arc::ptr_eq(previous, &snapshot))
            {
                self.sync_snapshot(&snapshot, &mut clock);
            }
            for command in commands.try_iter().take(128) {
                match command {
                    EngineMessage::Video(command) => self.command(*command, shared),
                    EngineMessage::Step(done) => {
                        if self.mode == ClockMode::ManualStep {
                            self.sync_and_publish_routes(&snapshot, &shared.routes);
                            self.tick(clock.advance_tick(), &snapshot);
                            self.publish(shared);
                        }
                        let _ = done.try_send(());
                    }
                    EngineMessage::Source(id, control) => {
                        if let Some(source) = self.sources.get_mut(&id) {
                            enqueue(source, control);
                        }
                    }
                }
            }
            self.sync_and_publish_routes(&snapshot, &shared.routes);
            self.flush_commands();
            let wait = if self.mode == ClockMode::RealTime {
                let mut wait = clock.time_until_next();
                if wait.is_zero() {
                    self.tick(clock.step_realtime(), &snapshot);
                    wait = clock.time_until_next();
                }
                wait.min(Duration::from_millis(8))
            } else {
                Duration::from_millis(8)
            };
            let capture = self.replay.capture_synced();
            self.stop_failed |= capture == Some(false);
            if std::mem::take(&mut self.stop_failed) {
                shared
                    .failed_stop
                    .store(snapshot.revision, Ordering::Release);
            }
            if capture.is_some() {
                shared
                    .applied_outputs
                    .store(snapshot.revision, Ordering::Release);
            }
            if Instant::now() >= self.next_report {
                self.publish(shared);
                self.next_report = Instant::now() + Duration::from_millis(100);
            }
            let _ = wake.recv_timeout(wait);
        }
        self.shutdown();
    }

    // Discovery may wait on a vendor device. Only swap complete registries between video ticks.
    fn finish_plugin_scan(&mut self, shared: &EngineShared) {
        if self
            .plugin_scan
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
            && let Some(job) = self.plugin_scan.take()
            && let Ok(registry) = job.join()
        {
            self.registry = registry;
            self.context.plugins = self.registry.plugins().to_vec();
            shared
                .plugin_status
                .store(Arc::new(self.registry.status().clone()));
            self.sources.retain(|_, entry| {
                !matches!(
                    entry.desired.source,
                    InputSourceConfig::NetworkStream {
                        protocol: StreamProtocol::Ndi
                            | StreamProtocol::WebRtc
                            | StreamProtocol::Custom
                            | StreamProtocol::Sdi
                            | StreamProtocol::Omt,
                        ..
                    }
                ) || !matches!(
                    entry.worker.status.load().stats.health,
                    SourceHealth::Error(_)
                )
            });
            self.active_snapshot = None;
            if self.external.is_none() {
                self.external_requested = false;
                self.pending_external_failure = None;
            }
            self.refresh_devices();
        }
    }

    fn browser_command(&mut self, id: InputId, command: crate::browser::BrowserCommand) {
        if let Some(entry) = self.sources.get_mut(&id)
            && matches!(entry.desired.source, InputSourceConfig::WebBrowser(_))
        {
            enqueue(entry, SourceControl::Browser(command));
        }
    }

    fn command(&mut self, command: VideoCommand, shared: &EngineShared) {
        use crate::browser::BrowserCommand;
        match command {
            VideoCommand::BrowserPreview { id, visible } => {
                if visible {
                    self.browser_previews.insert(id);
                } else {
                    self.browser_previews.remove(&id);
                }
                if let Some(entry) = self.sources.get_mut(&id)
                    && matches!(entry.desired.source, InputSourceConfig::WebBrowser(_))
                {
                    enqueue(entry, SourceControl::SetBrowserPreview(visible));
                }
            }
            VideoCommand::BrowserReload { id } => self.browser_command(id, BrowserCommand::Reload),
            VideoCommand::BrowserNavigate { id, url } => {
                self.browser_command(id, BrowserCommand::Navigate(url));
            }
            VideoCommand::BrowserSetCustomCss { id, css } => {
                self.browser_command(id, BrowserCommand::SetCustomCss(css));
            }
            VideoCommand::BrowserMouse { id, event } => {
                self.browser_command(id, BrowserCommand::Mouse(event));
            }
            VideoCommand::BrowserKey { id, event } => {
                self.browser_command(id, BrowserCommand::Key(event));
            }
            VideoCommand::ExportReplayClip { .. } => self.replay.export_clip(
                command,
                // A newly marked event can be exported before the next capture tick.
                &shared.snapshot.load().replay,
                self.context.backend.clone(),
                self.context.production.frame_rate,
                self.context.events.clone(),
            ),
            VideoCommand::DiscoverPtzCameras => self.ptz.discover(shared.cameras.clone()),
            VideoCommand::PtzMove { .. }
            | VideoCommand::PtzStop { .. }
            | VideoCommand::PtzHome { .. }
            | VideoCommand::PtzFocus { .. }
            | VideoCommand::PtzSavePreset { .. }
            | VideoCommand::PtzRecallPreset { .. } => {
                self.ptz.command(command, &shared.snapshot.load());
            }
            VideoCommand::RescanPlugins => {
                if self.plugin_scan.is_none() {
                    let mut next = self.registry.clone();
                    self.plugin_scan = Some(thread::spawn(move || {
                        next.rescan();
                        next
                    }));
                }
            }
            VideoCommand::RefreshDevices => self.refresh_devices(),
            VideoCommand::UpdateOutputConfig { config } => {
                self.update_external_config(&config.external);
                self.config = config;
            }
            VideoCommand::UpdateStreamProfile {
                channel,
                mut profile,
            } => {
                if let Ok(index) = channel_index(channel) {
                    profile.channel = channel;
                    self.config.streams[index] = profile;
                }
            }
            VideoCommand::UpdateRecordingConfig { config } => self.config.recording = config,
            VideoCommand::UpdateIsoRecorderConfig { config } => self.config.iso_recorder = config,
            VideoCommand::UpdateExternalOutputConfig { config } => {
                self.update_external_config(&config);
                self.config.external = config;
            }
            VideoCommand::ForceKeyframe { channel } => {
                let _ = self.streams.force_keyframe(channel);
            }
            VideoCommand::UpdateCallServerConfig { config } => {
                self.call_server = config;
                if let Some(snapshot) = self.active_snapshot.clone() {
                    self.sync_calls(&snapshot);
                }
            }
            VideoCommand::RotateCallInvite { id } => self.call_action(id, CallAction::Rotate),
            VideoCommand::KickCallGuest { id } => self.call_action(id, CallAction::Kick),
            VideoCommand::SendCallCue { id, text } => self.call_action(id, CallAction::Cue(text)),
        }
    }

    fn update_external_config(&mut self, config: &crate::ExternalOutputConfig) {
        let active = &self.config.external;
        // Plugin sinks bind their target when opened; camera names follow the studio state.
        let renamed = config.backend != ExternalOutputBackendKind::VirtualCamera
            && config.device_or_target_name != active.device_or_target_name;
        if config.backend != active.backend || config.pixel_format != active.pixel_format || renamed
        {
            self.external.take();
            self.external_requested = false;
            self.pending_external_failure = None;
            self.active_snapshot = None;
        }
    }

    fn call_action(&self, id: InputId, action: CallAction) {
        if let Some(calls) = &self.calls {
            calls.action(id, action);
        }
    }

    fn sync_calls(&mut self, snapshot: &StudioSnapshot) {
        if self.calls.is_none()
            && snapshot
                .inputs
                .iter()
                .any(|input| matches!(input.source, InputSourceConfig::Call(_)))
        {
            self.calls = CallManager::start(
                self.context.audio.clone(),
                self.core.clone(),
                self.context.backend.clone(),
                self.context.pool.clone(),
                self.call_encoders.clone(),
            )
            .ok();
        }
        if let Some(calls) = &self.calls {
            calls.update(&self.call_server, snapshot, &self.context.calls);
        }
    }

    fn refresh_devices(&mut self) {
        if let Some(job) = &self.device_job
            && !job.worker.is_finished()
        {
            return;
        }
        if let Some(job) = self.device_job.take() {
            let _ = job.worker.join();
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let context = self.context.clone();
        let stop = cancel.clone();
        let (done_tx, done) = crossbeam_channel::bounded(0);
        self.device_job = Some(DeviceDiscovery {
            cancel,
            done,
            worker: thread::spawn(move || {
                let _done = done_tx;
                let screen = context.screen_backend();
                let displays = screen.enumerate_displays().unwrap_or_default();
                let windows = screen.enumerate_windows().unwrap_or_default();
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let _ = context
                    .events
                    .try_send(VideoEvent::ScreenSourcesEnumerated { displays, windows });
                let capture_devices = context
                    .capture_backend()
                    .enumerate_devices()
                    .unwrap_or_default();
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let discovered_network = context
                    .plugins
                    .iter()
                    .flat_map(|plugin| plugin.discover_sources())
                    .collect::<Vec<_>>();
                let hw_capabilities = HwAccelProbe::new(context.backend).probe_cancellable(&stop);
                let _ = context.events.try_send(VideoEvent::DevicesEnumerated {
                    capture_devices,
                    discovered_network,
                    hw_capabilities,
                });
            }),
        });
    }

    fn reconfigure(&mut self, production: &ProductionSettings) {
        for entry in self.sources.values() {
            entry.worker.stop();
        }
        for (id, entry) in std::mem::take(&mut self.sources) {
            if let Some(sink) = &self.compositor {
                sink.clear_input(id);
            }
            self.retired_sources.push(entry.worker);
        }
        self.stop_outputs(GRACEFUL_DRAIN_TIMEOUT);
        self.last_routed.clear();
        self.call_frame_phase = 0;
        self.context.production = production.clone();
        self.streams = StreamSinkManager::new(
            self.context.backend.clone(),
            production.clone(),
            self.core.clone(),
            Some(self.context.events.clone()),
        );
        self.streams.set_caption_config(self.caption_config);
    }

    fn sync_snapshot(&mut self, snapshot: &Arc<StudioSnapshot>, clock: &mut MasterClock) {
        let new_session = self.session_revision != snapshot.session_revision;
        if new_session {
            self.last_caption_feed_cue = 0;
            self.caption_packets = PacketTelemetry::default();
            self.last_caption_feed_revision = 0;
            self.streams.clear_caption_cues();
            if let Some(sink) = &self.compositor {
                for channel in openmix_core::ReplayChannel::ALL {
                    sink.clear_input(channel.quad_surface_id());
                }
            }
            self.replay.new_session();
            self.context.replay = self.replay.hub.clone();
            self.last_routed.clear();
        }
        if self.context.production != snapshot.production
            && crate::clock::validate_rate(snapshot.production.frame_rate).is_ok()
        {
            self.reconfigure(&snapshot.production);
            *clock = MasterClock::new(snapshot.production.frame_rate, self.mode);
        }
        let captions = caption_feed_config(snapshot);
        if self.caption_config != captions {
            self.caption_config = captions;
            self.streams.set_caption_config(captions);
            if let Some(config) = captions {
                for feed in self
                    .recording
                    .iter()
                    .flatten()
                    .filter_map(|rec| rec.caption_feed.as_ref())
                {
                    feed.lock().configure(config);
                }
            } else {
                self.clear_embedded();
            }
        }
        self.sync_external_config(snapshot);
        self.ptz.sync(snapshot);
        self.sync_calls(snapshot);
        self.sync_sources(snapshot, new_session);
        self.stt
            .sync(snapshot, self.context.audio.as_ref(), self.core.as_ref());
        self.session_revision = snapshot.session_revision;
        self.active_snapshot = Some(snapshot.clone());
    }

    fn sync_sources(&mut self, snapshot: &StudioSnapshot, new_session: bool) {
        let program = snapshot.tally_program_set();
        let preview = snapshot.tally_preview_set();
        let mut previous = std::mem::take(&mut self.sources);
        for record in &snapshot.inputs {
            if matches!(
                record.source,
                InputSourceConfig::AudioDevice { .. }
                    | InputSourceConfig::Virtual { .. }
                    | InputSourceConfig::Mix { .. }
            ) {
                continue;
            }
            let entry = previous.remove(&record.id);
            let entry = if let Some(mut entry) = entry {
                // A restored preset can preserve both the input ID and its
                // source path. The previous playhead still belongs to the old show.
                let reset_transport = new_session && record.kind().is_time_based();
                if !reset_transport && same_source_worker(&entry.desired.source, &record.source) {
                    sync_title(&mut entry, record, snapshot, false);
                    sync_source(&mut entry, record);
                    entry
                } else {
                    entry.worker.stop();
                    self.retired_sources.push(entry.worker);
                    if reset_transport {
                        self.audio_relay.clear(record.id);
                        if let Some(sink) = &self.compositor {
                            sink.clear_input(record.id);
                        }
                    }
                    self.new_source(record, snapshot)
                }
            } else {
                self.new_source(record, snapshot)
            };
            if matches!(
                record.source,
                InputSourceConfig::WebBrowser(_) | InputSourceConfig::NetworkStream { .. }
            ) {
                entry.worker.tally.store(
                    u8::from(program.contains(&record.id))
                        | u8::from(preview.contains(&record.id)) << 1,
                    Ordering::Relaxed,
                );
            }
            self.sources.insert(record.id, entry);
        }
        for (id, entry) in previous {
            entry.worker.stop();
            self.audio_relay.clear(id);
            self.retired_sources.push(entry.worker);
            if let Some(sink) = &self.compositor {
                sink.clear_input(id);
            }
        }
    }

    fn new_source(&self, record: &Arc<InputRecord>, snapshot: &StudioSnapshot) -> SourceEntry {
        let mut entry = SourceEntry {
            worker: SourceWorker::start(record.clone(), self.context.clone()),
            desired: record.clone(),
            title_on_air: false,
            pending: VecDeque::with_capacity(16),
            reported: None,
            playback_reports: VecDeque::with_capacity(PLAYBACK_REPORT_HISTORY),
            reported_audio: None,
        };
        sync_title(&mut entry, record, snapshot, true);
        if matches!(record.source, InputSourceConfig::WebBrowser(_))
            && self.browser_previews.contains(&record.id)
        {
            enqueue(&mut entry, SourceControl::SetBrowserPreview(true));
        }
        entry
    }

    fn flush_commands(&mut self) {
        self.retired_sources.retain(|worker| {
            worker
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
        });
        for entry in self.sources.values_mut() {
            while let Some(command) = entry.pending.pop_front() {
                match entry.worker.controls.try_send(command) {
                    Ok(()) => {}
                    Err(crossbeam_channel::TrySendError::Full(command)) => {
                        entry.pending.push_front(command);
                        break;
                    }
                    Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                        entry.pending.clear();
                        break;
                    }
                }
            }
        }
    }

    fn active_routes(&self) -> Vec<SinkRoute> {
        use ProtectedRoute as P;
        let mut routes = Vec::new();
        for sink in self.recording.iter().flatten() {
            routes.push((
                P::Recording,
                sink.route,
                sink.audio.iter().map(|reader| reader.bus).collect(),
            ));
        }
        for key in self.streams.group_keys() {
            routes.push((P::Streaming, key.video_source, vec![key.audio_bus]));
        }
        if let Some(sink) = &self.external {
            routes.push((self.external_kind(), sink.route, vec![sink.audio.bus]));
        }
        for (&id, audio) in &self.iso_audio {
            routes.push((P::Iso, OutputRoutingSource::Input(id), audio.buses.clone()));
        }
        routes
    }

    fn external_kind(&self) -> ProtectedRoute {
        if self.config.external.backend == ExternalOutputBackendKind::VirtualCamera {
            ProtectedRoute::VirtualCamera
        } else {
            ProtectedRoute::External
        }
    }

    fn sync_and_publish_routes(
        &mut self,
        snapshot: &StudioSnapshot,
        published: &ArcSwap<Vec<SinkRoute>>,
    ) {
        use ProtectedRoute as P;
        let outputs = &snapshot.outputs;
        let mut opening = Vec::new();
        let active_count = self.recording.iter().flatten().count()
            + self.streams.group_count()
            + self.iso_audio.len()
            + usize::from(self.external.is_some());
        let external_restarting = outputs.external.active
            && self.external_requested
            && self.external_start_revision != outputs.external.start_revision;
        let mut changing = published.load().len() != active_count
            || self.record_requested != outputs.recording.active
            || self.external_requested != outputs.external.active
            || external_restarting;
        if outputs.recording.active && !self.record_requested {
            for config in std::iter::once(&self.config.recording).chain(
                self.config
                    .dual_recording
                    .as_ref()
                    .filter(|_| outputs.recording.dual_record),
            ) {
                let audio = std::iter::once(config.primary_audio_bus)
                    .chain(config.additional_audio_buses.iter().copied())
                    .collect();
                opening.push((P::Recording, config.video_source, audio));
            }
        }
        for state in &outputs.streaming.channels {
            if state.status.is_active() != self.streams.is_active(state.channel) {
                changing = true;
                if state.status.is_active()
                    && let Ok(index) = channel_index(state.channel)
                {
                    let config = &self.config.streams[index];
                    opening.push((P::Streaming, config.video_source, vec![config.audio_bus]));
                }
            }
        }
        let external = &self.config.external;
        if outputs.external.active
            && (!self.external_requested
                || external_restarting
                || self
                    .external
                    .as_ref()
                    .is_some_and(|sink| sink.route != external.video_source))
        {
            opening.push((
                self.external_kind(),
                external.video_source,
                vec![external.audio_bus],
            ));
        }
        let iso = &outputs.iso_recorder;
        let restarting = iso.active && self.iso_start_revision != iso.start_revision;
        changing |= self.iso_requested != iso.active
            || restarting
            || (iso.active
                && (self.iso_audio.len() != iso.selected_inputs.len()
                    || self
                        .iso_audio
                        .keys()
                        .any(|id| !iso.selected_inputs.contains(id))));
        if iso.active {
            let next_config;
            let config = if let Some(config) = self.iso_config.as_ref().filter(|_| !restarting) {
                config
            } else {
                next_config = self.config.iso_recorder.with_studio_routing(iso);
                &next_config
            };
            for &id in &iso.selected_inputs {
                if restarting || !self.iso_audio.contains_key(&id) {
                    let audio = config.buses_for_input(id).to_vec();
                    opening.push((P::Iso, OutputRoutingSource::Input(id), audio));
                }
            }
        }
        // Retain prior routes throughout a blocking start/stop. Only replace the
        // publication with the routes actually attached once all sinks settle.
        if !opening.is_empty() {
            changing = true;
            opening.extend(published.load().iter().cloned());
            published.store(Arc::new(opening));
        }
        self.sync_outputs(snapshot);
        if changing {
            published.store(Arc::new(self.active_routes()));
        }
    }

    fn sync_outputs(&mut self, snapshot: &StudioSnapshot) {
        self.replay.sync_state(&snapshot.replay, &self.audio_relay);
        self.sync_streams(snapshot);
        self.sync_recording(snapshot);
        self.sync_iso(snapshot);
        self.sync_external(snapshot);
        self.last_routed.retain(|route, _| {
            self.stream_audio
                .keys()
                .any(|key| key.video_source == *route)
                || self
                    .recording
                    .iter()
                    .flatten()
                    .any(|recording| recording.route == *route)
                || self
                    .external
                    .as_ref()
                    .is_some_and(|external| external.route == *route)
        });
    }

    fn sync_streams(&mut self, snapshot: &StudioSnapshot) {
        for state in &snapshot.outputs.streaming.channels {
            let channel = state.channel;
            let Ok(index) = channel_index(channel) else {
                continue;
            };
            // The snapshot handoff can coalesce a stop then restart. Never
            // reuse a transport or accept its delayed feedback across starts.
            if let Some(running) = self.streams.start_revision(channel)
                && (!state.status.is_active() || running != state.start_revision)
            {
                self.stop_failed |= self.streams.stop(channel).is_err();
                self.report_caption_packets(true);
            }
            if state.status.is_active() && !self.streams.is_active(channel) {
                let mut profile = self.config.streams[index].clone();
                profile.channel = channel;
                if !profile.enabled
                    || self
                        .streams
                        .start_at(profile, state.start_revision)
                        .is_err()
                {
                    self.report(CoreCommand::ReportStreamStatusAt {
                        channel,
                        start_revision: state.start_revision,
                        status: StreamStatus::Error(
                            "stream profile configuration is unavailable (<REDACTED>)".into(),
                        ),
                    });
                }
            }
        }
        self.stream_audio
            .retain(|key, _| self.streams.group_keys().any(|active| active == key));
        for key in self.streams.group_keys() {
            self.stream_audio
                .entry(key.clone())
                .or_insert_with(|| BusReader::new(key.audio_bus, self.context.audio.as_ref()));
        }
    }

    fn sync_recording(&mut self, snapshot: &StudioSnapshot) {
        let state = &snapshot.outputs.recording;
        if state.active && !self.record_requested {
            let config = [
                Some(self.config.recording.clone()),
                self.config
                    .dual_recording
                    .clone()
                    .filter(|_| state.dual_record),
            ];
            for (index, config) in config.into_iter().enumerate() {
                let Some(config) = config else {
                    continue;
                };
                let route = config.video_source;
                let audio = std::iter::once(config.primary_audio_bus)
                    .chain(config.additional_audio_buses.iter().copied())
                    .map(|bus| BusReader::new(bus, self.context.audio.as_ref()))
                    .collect();
                let caption_feed = self
                    .caption_config
                    .map(crate::captions::ts_inject::CaptionFeedConfig::feed);
                match RecordingSink::open_with_captions(
                    config,
                    &snapshot.production,
                    self.context.backend.clone(),
                    self.disk.clone(),
                    Some(self.context.events.clone()),
                    index == 1,
                    None,
                    caption_feed.clone(),
                ) {
                    Ok(mut sink) => {
                        sink.set_shutdown_signal(self.stop.clone());
                        self.recording[index] = Some(ActiveRecording {
                            sink,
                            route,
                            audio,
                            sidecars: crate::captions::sidecar::RecordingSidecars::default(),
                            last_caption_cue: snapshot
                                .captions
                                .runtime
                                .recent_cues
                                .last()
                                .map_or(0, |cue| cue.id),
                            caption_feed,
                        });
                    }
                    Err(_) if index == 0 => {
                        self.report(CoreCommand::SetRecording { active: false });
                    }
                    Err(_) => {}
                }
            }
        } else if !state.active && self.record_requested {
            self.stop_recording(GRACEFUL_DRAIN_TIMEOUT);
        }
        self.record_requested = state.active;
        for recording in self.recording.iter_mut().flatten() {
            recording.sink.set_paused(state.paused);
        }
    }

    fn sync_iso(&mut self, snapshot: &StudioSnapshot) {
        let state = &snapshot.outputs.iso_recorder;
        if state.active {
            if self.iso_requested && self.iso_start_revision != state.start_revision {
                self.stop_iso(GRACEFUL_DRAIN_TIMEOUT);
            }
            self.iso_start_revision = state.start_revision;
            self.iso.retain_inputs(&state.selected_inputs);
            self.iso_audio.retain(|id, _| {
                let keep = state.selected_inputs.contains(id);
                if !keep {
                    self.audio_relay
                        .unregister_consumer(crate::iso_audio::AudioTapConsumer::Iso, *id);
                }
                keep
            });
            let config = self
                .iso_config
                .get_or_insert_with(|| self.config.iso_recorder.with_studio_routing(state));
            let mut opened = Vec::new();
            for id in &state.selected_inputs {
                if self.iso.path(*id).is_some() {
                    continue;
                }
                let Some(record) = snapshot.inputs.iter().find(|record| record.id == *id) else {
                    continue;
                };
                if self
                    .iso
                    .add_with(
                        *id,
                        record.slot.get(),
                        &record.title,
                        config,
                        &snapshot.production,
                        self.context.backend.clone(),
                        self.disk.clone(),
                        Some(self.context.events.clone()),
                    )
                    .is_ok()
                {
                    let input = config.include_input_audio.then(|| {
                        let mut reader = BusReader::new(AudioBusId::Master, None);
                        self.audio_relay
                            .register_consumer(crate::iso_audio::AudioTapConsumer::Iso, *id);
                        reader.input = Some((*id, self.audio_relay.clone()));
                        reader
                    });
                    let buses = config.buses_for_input(*id).to_vec();
                    let phase = self
                        .iso_buses
                        .values()
                        .next()
                        .map_or(0, |reader| reader.phase);
                    for &bus in &buses {
                        self.iso_buses.entry(bus).or_insert_with(|| {
                            let mut reader = BusReader::new(bus, self.context.audio.as_ref());
                            reader.phase = phase;
                            reader
                        });
                    }
                    self.iso_audio.insert(*id, IsoAudioTracks { input, buses });
                    opened.push(*id);
                }
            }
            self.iso_buses.retain(|bus, _| {
                self.iso_audio
                    .values()
                    .any(|audio| audio.buses.contains(bus))
            });
            if !opened.is_empty() {
                let _ = self
                    .context
                    .events
                    .try_send(VideoEvent::IsoRecordingStarted {
                        active_inputs: opened,
                        directory: config.directory.clone(),
                    });
            }
        } else if self.iso_requested {
            self.stop_iso(GRACEFUL_DRAIN_TIMEOUT);
        }
        self.iso_requested = state.active;
    }

    // Preserve application-provided legacy settings until a persisted route or name changes.
    fn sync_external_config(&mut self, snapshot: &StudioSnapshot) {
        let defaults = openmix_core::ExternalOutputState::default();
        let previous = self
            .active_snapshot
            .as_ref()
            .map_or(&defaults, |s| &s.outputs.external);
        let state = &snapshot.outputs.external;
        let config = &mut self.config.external;
        if config.backend == ExternalOutputBackendKind::VirtualCamera
            || state.source != previous.source
        {
            config.video_source = state.source;
        }
        if state.virtual_camera_name != config.device_or_target_name
            && config.backend == ExternalOutputBackendKind::VirtualCamera
        {
            config
                .device_or_target_name
                .clone_from(&state.virtual_camera_name);
            self.external.take();
            self.external_requested = false;
            self.pending_external_failure = None;
        }
    }

    fn flush_external_failure(&mut self) {
        let Some((start_revision, error)) = self.pending_external_failure.as_ref() else {
            return;
        };
        let Some(core) = &self.core else {
            self.pending_external_failure = None;
            return;
        };
        if core
            .try_send_core(CoreCommand::ReportExternalOutputFailed {
                error: error.clone(),
                start_revision: Some(*start_revision),
            })
            .is_ok()
        {
            self.pending_external_failure = None;
        }
    }

    fn sync_external(&mut self, snapshot: &StudioSnapshot) {
        let state = &snapshot.outputs.external;
        let active = state.active;
        let restarted = active
            && self.external_requested
            && self.external_start_revision != state.start_revision;
        if restarted {
            if let Some(mut external) = self.external.take() {
                self.stop_failed |= external.sink.finalize_and_stop().is_err();
            }
            self.pending_external_failure = None;
            self.external_requested = false;
        }
        if let Some(external) = &mut self.external {
            external.route = self.config.external.video_source;
        }
        if active && !self.external_requested {
            self.external_start_revision = state.start_revision;
            let mut config = self.config.external.clone();
            config.device_or_target_name = config.device_or_target_name.trim().to_owned();
            let config = &config;
            let mut failure = None;
            let mut open = |plugin: &Arc<dyn ExternalMediaPlugin>| {
                plugin
                    .open_sink(config)
                    .map_err(|err| failure = Some(err.to_string()))
                    .ok()
            };
            let sink: Option<Box<dyn VideoSink>> = match config.backend {
                ExternalOutputBackendKind::NullMemorySink => Some(Box::new(NullMemorySink::new(3))),
                ExternalOutputBackendKind::NetworkPlugin(protocol) => self
                    .context
                    .plugins
                    .iter()
                    .filter(|plugin| plugin.protocol() == protocol)
                    .filter(|plugin| {
                        protocol != StreamProtocol::Omt
                            || crate::omt::can_open_sink(
                                plugin.as_ref(),
                                &config.device_or_target_name,
                            )
                    })
                    .find_map(&mut open)
                    .or_else(|| {
                        failure.get_or_insert_with(|| {
                            VideoError::PluginUnavailable(protocol).to_string()
                        });
                        None
                    }),
                ExternalOutputBackendKind::HardwareSdiPlugin => self
                    .context
                    .plugins
                    .iter()
                    .filter(|p| {
                        p.metadata().is_none_or(|m| {
                            m.capabilities & crate::plugins::abi::CAP_HARDWARE_SDI_SINK != 0
                        })
                    })
                    .find_map(&mut open)
                    .or_else(|| {
                        failure.get_or_insert_with(|| {
                            VideoError::PluginUnavailable(StreamProtocol::Sdi).to_string()
                        });
                        None
                    }),
                ExternalOutputBackendKind::VirtualCamera => self
                    .external_backend
                    .as_ref()
                    .and_then(|backend| match backend.open_output(config) {
                        Ok(sink) => Some(sink),
                        Err(err) => {
                            failure = Some(err.to_string());
                            None
                        }
                    }),
            };
            if sink.is_none() {
                // Atomically switch the failed output off and publish why; retry on queue pressure.
                let error = failure.unwrap_or_else(|| "external output backend unavailable".into());
                self.pending_external_failure = Some((state.start_revision, error));
                self.flush_external_failure();
            }
            if let Some(sink) = sink {
                self.pending_external_failure = None;
                self.external = Some(ActiveExternal {
                    frames_sent: 0,
                    last_error: None,
                    route: config.video_source,
                    audio: BusReader::new(config.audio_bus, self.context.audio.as_ref()),
                    sink,
                });
            }
        } else if !active {
            self.pending_external_failure = None;
            self.external_start_revision = 0;
            if let Some(mut external) = self.external.take() {
                self.stop_failed |= external.sink.finalize_and_stop().is_err();
            }
        } else if self.external.is_none() {
            self.flush_external_failure();
        }
        self.external_requested = active;
    }

    fn tick(&mut self, tick: ClockTick, snapshot: &StudioSnapshot) {
        self.ptz.tick(Duration::from_micros(tick.dt_us));
        self.report(CoreCommand::Tick { dt_us: tick.dt_us });
        self.replay.tick(
            tick,
            &snapshot.replay,
            &self.audio_relay,
            self.core.as_ref(),
            |id| self.sources.get(&id)?.worker.frame.load_full(),
        );
        if let Some(compositor) = &self.compositor {
            self.replay
                .publish_quad(tick, snapshot, compositor.as_ref());
        }
        self.telemetry.master_missed_ticks += tick.missed_ticks;
        let now = Instant::now();
        if let Some(last) = self.last_tick.replace(now) {
            self.telemetry.master_fps_actual =
                1.0 / now.duration_since(last).as_secs_f32().max(f32::EPSILON);
        }
        for (id, source) in &self.sources {
            let _ = source.worker.tick.try_send(tick);
            if let Some(compositor) = &self.compositor
                && let Some(frame) = source.worker.frame.load_full()
            {
                compositor.submit_input_frame(*id, frame);
            }
        }
        self.route_frames(
            tick.missed_ticks.saturating_add(1).min(120),
            &snapshot.outputs.iso_recorder.selected_inputs,
        );
        self.flush_caption_sidecars(snapshot);
        self.publish_caption_feed(snapshot);
        let disk_full = self
            .recording
            .iter_mut()
            .flatten()
            .any(|record| matches!(record.sink.check_if_due(), Ok(DiskAction::Stop(_))));
        if disk_full {
            self.stop_recording(GRACEFUL_DRAIN_TIMEOUT);
            self.report(CoreCommand::SetRecording { active: false });
        }
        if self.iso.check_disks() {
            self.stop_iso(GRACEFUL_DRAIN_TIMEOUT);
            self.report(CoreCommand::SetIsoRecorder { active: false });
        }
    }

    fn clear_embedded(&mut self) {
        self.streams.clear_caption_cues();
        for feed in self
            .recording
            .iter()
            .flatten()
            .filter_map(|rec| rec.caption_feed.as_ref())
        {
            feed.lock().clear();
        }
    }

    fn publish_caption_feed(&mut self, snapshot: &StudioSnapshot) {
        let r = &snapshot.captions.runtime;
        if self.last_caption_feed_revision == r.revision {
            return;
        }
        self.last_caption_feed_revision = r.revision;
        let last = self.last_caption_feed_cue;
        self.last_caption_feed_cue = r.recent_cues.last().map_or(last, |cue| cue.id);
        if self.caption_config.is_none() {
            return;
        }
        if r.active_lines.is_empty() {
            self.clear_embedded();
            return;
        }
        for cue in r.recent_cues.iter().filter(|cue| cue.id > last) {
            let text = cue.display_text();
            self.streams.push_caption_cue(&text);
            if !snapshot.outputs.recording.paused {
                for feed in self
                    .recording
                    .iter()
                    .flatten()
                    .filter_map(|rec| rec.caption_feed.as_ref())
                {
                    feed.lock().push_cue(&text);
                }
            }
        }
    }

    fn flush_caption_sidecars(&mut self, snapshot: &StudioSnapshot) {
        let state = &snapshot.outputs.recording;
        for recording in self.recording.iter_mut().flatten() {
            let last = recording.last_caption_cue;
            let captions = &snapshot.captions;
            recording.last_caption_cue = captions
                .runtime
                .recent_cues
                .last()
                .map_or(last, |cue| cue.id);
            let format = if captions.config.enabled {
                captions.config.sidecar_export
            } else {
                openmix_core::CaptionSidecarFormat::None
            };
            let active = captions.config.enabled && !captions.runtime.active_lines.is_empty();
            let path = recording.sink.path().to_owned();
            if state.paused {
                continue;
            }
            let elapsed = recording
                .sidecars
                .on_tick(&path, state.elapsed_ms, format, active);
            let max_end_for = |start: u64| match captions.config.clear_after_ms {
                0 => u64::MAX,
                d => start.saturating_add(u64::from(d)),
            };
            let mut pushed = false;
            for cue in captions.runtime.recent_cues.iter().filter(|c| c.id > last) {
                let age_ms = snapshot.clock_us.saturating_sub(cue.clock_us) / 1000;
                let start = elapsed.saturating_sub(age_ms);
                recording.sidecars.push_cue(
                    &path,
                    state.elapsed_ms,
                    format,
                    start,
                    max_end_for(start),
                    cue.display_text().into_owned(),
                );
                pushed = true;
            }
            if pushed && !active {
                recording
                    .sidecars
                    .on_tick(&path, state.elapsed_ms, format, false);
            }
        }
    }

    fn report_caption_packets(&mut self, stopped: bool) {
        let count = self.streams.caption_packets()
            + self
                .recording
                .iter()
                .flatten()
                .filter_map(|rec| rec.caption_feed.as_ref())
                .map(|feed| feed.lock().take_packets())
                .sum::<u64>();
        self.caption_packets
            .update(count, stopped, Instant::now(), |cmd| {
                self.core.as_ref().is_some_and(|sender| {
                    sender
                        .try_send_core_in_session(self.session_revision, cmd)
                        .is_ok()
                })
            });
    }

    fn route_frames(&mut self, steps: u64, selected_isos: &[InputId]) {
        let mut frames = HashMap::<OutputRoutingSource, Option<CompositorOutputFrame>>::new();
        let output = self.output.as_ref();
        let sources = &self.sources;
        let last_routed = &mut self.last_routed;
        let rate = self.context.production.frame_rate;
        self.call_frame_phase += steps * u64::from(rate.den) * 30;
        let call_routes = if self.call_frame_phase >= u64::from(rate.num) {
            self.call_frame_phase %= u64::from(rate.num);
            self.call_encoders.routes()
        } else {
            HashSet::new()
        };
        let iso_frames: Vec<_> = selected_isos
            .iter()
            .filter(|id| self.iso.path(**id).is_some())
            .filter_map(|&id| Some((id, sources.get(&id)?.worker.frame.load_full()?)))
            .collect();
        for remaining in (1..=steps).rev() {
            frames.clear();
            // Pull each route once per CFR step, even when several sinks use it.
            let mut frame = |route| {
                frames
                    .entry(route)
                    .or_insert_with(|| {
                        let fresh = output.and_then(|tap| tap.try_recv_output(route)).or_else(
                            || match route {
                                OutputRoutingSource::Input(id) => sources
                                    .get(&id)?
                                    .worker
                                    .frame
                                    .load_full()
                                    .map(CompositorOutputFrame::Pooled),
                                _ => None,
                            },
                        );
                        if let Some(fresh) = fresh {
                            last_routed.insert(route, fresh.clone());
                            Some(fresh)
                        } else {
                            last_routed.get(&route).cloned()
                        }
                    })
                    .clone()
            };
            if remaining == 1 {
                for &route in &call_routes {
                    if let Some(frame) = frame(route) {
                        self.call_encoders.push(route, &frame);
                    }
                }
            }
            for (key, audio) in &mut self.stream_audio {
                if let Some(frame) = frame(key.video_source) {
                    let (samples, _) = audio.read(rate, audio.reserve_frames(rate, remaining));
                    let _ = self.streams.push(key, frame, samples);
                }
            }
            for recording in self.recording.iter_mut().flatten() {
                if let Some(frame) = frame(recording.route) {
                    let enqueued =
                        matches!(recording.sink.push_video_frame_checked(frame), Ok(true));
                    for (track, reader) in recording.audio.iter_mut().enumerate() {
                        let (samples, start) =
                            reader.read(rate, reader.reserve_frames(rate, remaining));
                        if enqueued {
                            let _ = recording.sink.push_track(track, samples, 48_000, start);
                        }
                    }
                }
            }
            if let Some(external) = &mut self.external
                && let Some(frame) = frame(external.route)
            {
                external.push(frame, rate, remaining);
            }
            Self::push_iso_tick(
                &mut self.iso,
                &mut self.iso_audio,
                &mut self.iso_buses,
                &iso_frames,
                rate,
                remaining,
            );
        }
    }

    fn push_iso_tick(
        iso: &mut IsoRecorderManager,
        input_tracks: &mut BTreeMap<InputId, IsoAudioTracks>,
        buses: &mut BTreeMap<AudioBusId, BusReader>,
        frames: &[(InputId, Arc<crate::VideoFrame>)],
        rate: FrameRate,
        remaining: u64,
    ) {
        if frames.is_empty() {
            return;
        }
        let phase = buses.values().next().map(|reader| reader.phase);
        for reader in buses.values_mut() {
            reader.read(rate, reader.reserve_frames(rate, remaining));
        }
        for (id, frame) in frames {
            let enqueued = matches!(iso.push_frame_checked(*id, frame.clone()), Ok(true));
            let Some(audio) = input_tracks.get_mut(id) else {
                continue;
            };
            if let Some(input) = &mut audio.input {
                if !audio.buses.is_empty() {
                    // Keep the pre-fader and mixed tracks sample-aligned at fractional frame rates.
                    input.phase = phase.unwrap_or(input.phase);
                }
                let (samples, start) = input.read(rate, input.reserve_frames(rate, remaining));
                if enqueued {
                    let _ = iso.push_audio(*id, 0, samples, start);
                }
            }
            if enqueued {
                let first_bus = usize::from(audio.input.is_some());
                for (track, bus) in audio.buses.iter().enumerate() {
                    let reader = &buses[bus];
                    let start = reader.offset - (reader.scratch.len() / 2) as u64;
                    let _ = iso.push_audio(*id, first_bus + track, &reader.scratch, start);
                }
            }
        }
    }

    fn publish(&mut self, shared: &EngineShared) {
        self.report_caption_packets(false);
        if self.external.is_none() && self.external_requested {
            self.flush_external_failure();
        }
        if let Some(output) = &self.external {
            self.report(CoreCommand::ReportExternalOutputStatus {
                backend: output.sink.name().to_owned(),
                frames_sent: output.frames_sent,
                last_error: output.last_error.clone(),
            });
        }
        self.telemetry.sources.clear();
        let core = self.core.as_ref();
        for (id, entry) in &mut self.sources {
            let status = entry.worker.status.load_full();
            let telemetry = &status.stats;
            report_source(core, self.session_revision, *id, entry, &status);
            self.telemetry.sources.insert(*id, telemetry.clone());
        }
        self.telemetry.pool_allocated_bytes = self.context.pool.allocated_bytes();
        self.telemetry.pool_in_use_buffers = self.context.pool.in_use_buffers();
        self.telemetry.streams = self.streams.stats();
        self.telemetry.recording_bytes_written = self
            .recording
            .iter()
            .flatten()
            .map(|r| r.sink.bytes_written())
            .sum();
        self.telemetry.iso_active_writers = self.iso.len();
        self.telemetry.dropped_encoder_total = self
            .telemetry
            .streams
            .iter()
            .map(|stats| stats.frames_dropped_encode + stats.frames_dropped_network)
            .sum();
        shared.telemetry.store(Arc::new(self.telemetry.clone()));
    }

    fn report(&self, command: CoreCommand) {
        if let Some(core) = &self.core {
            let _ = core.try_send_core(command);
        }
    }

    fn stop_recording(&mut self, timeout: Duration) {
        for recording in self.recording.iter_mut().flatten() {
            recording.sidecars.finish();
            recording.sink.begin_stop();
        }
        for recording in self.recording.iter_mut().flatten() {
            self.stop_failed |= recording.sink.finish_with_timeout(timeout).is_err();
        }
        self.report_caption_packets(true);
        self.recording = Default::default();
    }

    fn stop_iso(&mut self, timeout: Duration) {
        let expected = self.iso.len();
        let files_finalized = self.iso.stop_with_timeout(timeout);
        self.stop_failed |= files_finalized != expected;
        for &id in self.iso_audio.keys() {
            self.audio_relay
                .unregister_consumer(crate::iso_audio::AudioTapConsumer::Iso, id);
        }
        self.iso_audio.clear();
        self.iso_buses.clear();
        self.iso_config = None;
        self.iso_start_revision = 0;
        let _ = self
            .context
            .events
            .try_send(VideoEvent::IsoRecordingStopped { files_finalized });
    }

    fn stop_outputs(&mut self, timeout: Duration) {
        for record in self.recording.iter_mut().flatten() {
            record.sink.begin_stop();
        }
        self.iso.begin_stop();
        self.streams.begin_stop();
        self.stop_recording(timeout);
        self.stop_iso(timeout);
        self.record_requested = false;
        self.iso_requested = false;
        self.external_requested = false;
        self.external_start_revision = 0;
        self.pending_external_failure = None;
        self.stream_audio.clear();
        if let Some(mut external) = self.external.take() {
            self.stop_failed |= external.sink.finalize_and_stop().is_err();
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut calls) = self.calls.take() {
            calls.shutdown();
        }
        for entry in self.sources.values() {
            entry.worker.stop();
        }
        if let Some(job) = &self.device_job {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.stop_outputs(SHUTDOWN_DRAIN_TIMEOUT);
        self.last_routed.clear();
        for (id, _) in std::mem::take(&mut self.sources) {
            if let Some(compositor) = &self.compositor {
                compositor.clear_input(id);
            }
        }
        self.retired_sources.clear();
        if let Some(job) = self.plugin_scan.take() {
            let _ = job.join();
        }
        if let Some(job) = self.device_job.take()
            && (job.worker.is_finished()
                || job.done.recv_timeout(Duration::from_millis(250))
                    == Err(crossbeam_channel::RecvTimeoutError::Disconnected))
        {
            let _ = job.worker.join();
        }
    }
}

fn sync_title(
    entry: &mut SourceEntry,
    record: &InputRecord,
    snapshot: &StudioSnapshot,
    initial: bool,
) {
    if !matches!(record.source, InputSourceConfig::Title { .. }) {
        return;
    }
    let main = snapshot.mix(MixId::Main);
    let air = main.program == Some(record.id)
        || main
            .active_transition
            .as_ref()
            .is_some_and(|transition| transition.to == Some(record.id))
        || snapshot.overlays.iter().any(|overlay| {
            overlay.input == Some(record.id)
                && matches!(
                    overlay.state,
                    OverlayState::TransitionIn | OverlayState::OnAir
                )
        });
    let previous = &entry.desired.title_config;
    let config = &record.title_config;
    let changed = initial || previous != config;
    let manual = config.trigger_seq != if initial { 0 } else { previous.trigger_seq };
    // Deliver an explicit request last when an air edge and trigger share a revision.
    if changed && !manual {
        enqueue(entry, SourceControl::UpdateTitleConfig(config.clone()));
    }
    if air != entry.title_on_air {
        enqueue(entry, SourceControl::SetTitleOnAir(air));
        entry.title_on_air = air;
    }
    if manual {
        enqueue(entry, SourceControl::UpdateTitleConfig(config.clone()));
    }
}

fn sync_source(entry: &mut SourceEntry, record: &Arc<InputRecord>) {
    let previous = &entry.desired;
    let feedback = entry.playback_reports.iter().position(|report| {
        *report
            == (
                record.playback.state,
                record.playback.position_ms,
                record.playback.active_playlist_index,
            )
    });
    let mut controls = transport_changes(Some(previous), record);
    if let Some(index) = feedback {
        entry.playback_reports.drain(..=index);
        controls.retain(|control| {
            !matches!(
                control,
                SourceControl::Seek { .. }
                    | SourceControl::Play
                    | SourceControl::Pause
                    | SourceControl::SelectPlaylistIndex(_)
            )
        });
    }
    if previous.source != record.source
        && let InputSourceConfig::WebBrowser(config) = &record.source
    {
        controls.push(SourceControl::UpdateBrowser(config.clone()));
    }
    if previous.dynamic_fields != record.dynamic_fields {
        controls.push(SourceControl::UpdateDynamicFields(
            record.dynamic_fields.clone(),
        ));
    }
    for control in controls {
        enqueue(entry, control);
    }
    entry.desired = record.clone();
}

fn enqueue(entry: &mut SourceEntry, control: SourceControl) {
    if entry.pending.len() >= 32 {
        entry.pending.pop_front();
    }
    entry.pending.push_back(control);
}

fn report_source(
    core: Option<&Arc<dyn CoreCommandSender>>,
    session_revision: u64,
    id: InputId,
    entry: &mut SourceEntry,
    status: &WorkerStatus,
) {
    let Some(core) = core else {
        return;
    };
    let telemetry = &status.stats;
    if let Some(has_audio) = status.has_audio
        && entry.reported_audio != Some(has_audio)
        && core
            .try_send_core_in_session(
                session_revision,
                CoreCommand::ReportInputAudioCapability { id, has_audio },
            )
            .is_ok()
    {
        entry.reported_audio = Some(has_audio);
    }
    let health = entry
        .reported
        .as_ref()
        .is_none_or(|last| last.health != telemetry.health);
    let playback = entry.reported.as_ref().is_none_or(|last| {
        (
            last.state,
            last.position_ms,
            last.duration_ms,
            last.playlist_index,
        ) != (
            telemetry.state,
            telemetry.position_ms,
            telemetry.duration_ms,
            telemetry.playlist_index,
        )
    });
    if health
        && !matches!(entry.desired.source, InputSourceConfig::Call(_))
        && core
            .try_send_core_in_session(
                session_revision,
                CoreCommand::ReportSourceHealth {
                    id,
                    health: telemetry.health.clone(),
                },
            )
            .is_err()
    {
        return;
    }
    let transport = entry.desired.kind().is_time_based() && status.has_audio.is_some();
    if transport && playback {
        if core
            .try_send_core_in_session(
                session_revision,
                if let Some(index) = telemetry.playlist_index {
                    CoreCommand::ReportPlaylistPlayback {
                        id,
                        index,
                        state: telemetry.state,
                        position_ms: telemetry.position_ms,
                        duration_ms: telemetry.duration_ms,
                    }
                } else {
                    CoreCommand::ReportInputPlayback {
                        id,
                        state: telemetry.state,
                        position_ms: telemetry.position_ms,
                        duration_ms: telemetry.duration_ms,
                    }
                },
            )
            .is_err()
        {
            return;
        }
        if entry.playback_reports.len() == PLAYBACK_REPORT_HISTORY {
            entry.playback_reports.pop_front();
        }
        entry.playback_reports.push_back((
            telemetry.state,
            telemetry.position_ms,
            telemetry.playlist_index,
        ));
    }
    if health || playback {
        entry.reported = Some(telemetry.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioEncoderCodec, Colorimetry, PixelFormat, RecordingContainer};
    use parking_lot::Mutex;
    use std::sync::atomic::AtomicU64;

    #[derive(Debug)]
    struct FastAudioTap {
        produced: Arc<AtomicU64>,
        read: u64,
    }

    impl AudioBusTap for FastAudioTap {
        fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize {
            let frames = self.available_frames().min(dst.len() / 2);
            dst[..frames * 2].fill(0.25);
            self.read += frames as u64;
            frames
        }

        fn available_frames(&self) -> usize {
            usize::try_from(self.produced.load(Ordering::Relaxed) - self.read).unwrap()
        }

        fn bus(&self) -> AudioBusId {
            AudioBusId::Master
        }

        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn samples_read(&self) -> u64 {
            self.read
        }

        fn dropped_frames(&self) -> u64 {
            0
        }
    }

    #[test]
    fn bus_reader_bounds_backlog_under_audio_clock_overshoot() {
        let produced = Arc::new(AtomicU64::new(0));
        let mut reader = BusReader::new(AudioBusId::Master, None);
        reader.tap = Some(Box::new(FastAudioTap {
            produced: produced.clone(),
            read: 0,
        }));
        let rate = FrameRate::new(60, 1);
        let mut trims = 0;
        let mut previous_read = 0;
        for tick in 0..6_000 {
            // One extra stereo frame per 2,000 is a +500 ppm overshoot.
            produced.store((tick + 1) * 800 * 2_001 / 2_000, Ordering::Relaxed);
            let (samples, offset) = reader.read(rate, reader.reserve_frames(rate, 1));
            assert_eq!(offset, tick * 800);
            assert_eq!(samples.len(), 1_600);
            assert!(samples.iter().all(|&sample| sample > 0.0));
            let tap = reader.tap.as_ref().unwrap();
            assert!(tap.available_frames() <= 480);
            let read = tap.samples_read();
            if read - previous_read > 800 {
                assert_eq!(tap.available_frames(), 288);
                trims += 1;
            }
            previous_read = read;
        }
        assert!(trims >= 2);
    }

    #[test]
    fn bus_reader_keeps_buffered_audio_for_the_entire_burst() {
        let rate = FrameRate::new(60, 1);
        for excess in [0, 480, 481] {
            let mut reader = BusReader::new(AudioBusId::Master, None);
            reader.tap = Some(Box::new(FastAudioTap {
                produced: Arc::new(AtomicU64::new(41 * 800 + excess)),
                read: 0,
            }));
            for remaining in (1..=41).rev() {
                let (samples, offset) = reader.read(rate, reader.reserve_frames(rate, remaining));
                assert_eq!(offset, (41 - remaining) * 800);
                assert_eq!(samples.len(), 1_600);
                assert!(samples.iter().all(|&sample| sample > 0.0));
            }
            assert_eq!(
                reader.tap.unwrap().available_frames(),
                if excess > 480 {
                    288
                } else {
                    usize::try_from(excess).unwrap()
                }
            );
        }
    }

    #[test]
    fn replay_generation_survives_snapshot_cache_invalidation() {
        check_transport_reset(InputSourceConfig::Replay(
            openmix_core::ReplayInputConfig::default(),
        ));
        check_transport_reset(InputSourceConfig::VideoFile {
            path: "clip.mp4".into(),
        });
    }

    fn check_transport_reset(source: InputSourceConfig) {
        let mut core = openmix_core::StudioEngine::new(ProductionSettings::default());
        let id = InputId::new();
        core.apply(CoreCommand::AddInput {
            id: Some(id),
            title: "Replay".into(),
            short_title: None,
            category: openmix_core::InputCategory::None,
            source,
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new(),
            core.state(),
            OutputSinkConfig::default(),
            bounded(32).0,
            Arc::default(),
        );
        let mut clock = MasterClock::new(core.state().production.frame_rate, ClockMode::ManualStep);
        let snapshot = Arc::new(core.snapshot());
        coordinator.sync_snapshot(&snapshot, &mut clock);
        let original_hub = coordinator.replay.hub.clone();
        let original_frame = coordinator.sources[&id].worker.frame.clone();

        // A rescan invalidates the snapshot cache even without a session change.
        coordinator.active_snapshot = None;
        coordinator.sync_snapshot(&snapshot, &mut clock);
        assert!(Arc::ptr_eq(&original_hub, &coordinator.replay.hub));
        assert!(Arc::ptr_eq(
            &original_frame,
            &coordinator.sources[&id].worker.frame
        ));

        // Restore the exact same input ID and source after invalidation.
        let preset = core.export_preset("Recovered", "");
        core.restore_recovery(preset).unwrap();
        coordinator.active_snapshot = None;
        coordinator.sync_snapshot(&Arc::new(core.snapshot()), &mut clock);
        assert!(!Arc::ptr_eq(&original_hub, &coordinator.replay.hub));
        assert!(Arc::ptr_eq(
            &coordinator.context.replay,
            &coordinator.replay.hub
        ));
        assert!(!Arc::ptr_eq(
            &original_frame,
            &coordinator.sources[&id].worker.frame
        ));
        assert!(coordinator.sources[&id].worker.frame.load_full().is_none());
    }

    #[test]
    fn title_sync_uses_overlay_and_main_edges_and_prioritizes_manual_triggers() {
        use openmix_core::{
            InputCategory, OverlayChannel, StudioEngine, TitlePlaybackPhase, TransitionKind,
        };
        let mut core = StudioEngine::new(ProductionSettings {
            width: 320,
            height: 180,
            ..ProductionSettings::default()
        });
        let id = InputId::new();
        for (input, source) in [
            (InputId::new(), InputSourceConfig::Blank),
            (
                id,
                InputSourceConfig::Title {
                    template_path: "builtin://lower-third-clean".into(),
                },
            ),
        ] {
            core.apply(CoreCommand::AddInput {
                id: Some(input),
                title: "Test".into(),
                short_title: None,
                category: InputCategory::None,
                source,
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
        }
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new(),
            core.state(),
            OutputSinkConfig::default(),
            bounded(32).0,
            Arc::default(),
        );
        let mut sync = |core: &StudioEngine| {
            coordinator.sync_sources(core.state(), false);
            coordinator
                .sources
                .get_mut(&id)
                .unwrap()
                .pending
                .drain(..)
                .collect::<Vec<_>>()
        };
        assert!(matches!(
            &sync(&core)[..],
            [SourceControl::UpdateTitleConfig(_)]
        ));
        let channel = OverlayChannel::Channel1;
        core.apply(CoreCommand::OverlayPreview { channel, input: id })
            .unwrap();
        assert_eq!(sync(&core), []);
        core.apply(CoreCommand::OverlayIn { channel, input: id })
            .unwrap();
        assert_eq!(sync(&core), [SourceControl::SetTitleOnAir(true)]);
        core.tick(Duration::from_millis(500));
        assert_eq!(sync(&core), []);
        core.apply(CoreCommand::OverlayOut { channel }).unwrap();
        assert_eq!(sync(&core), [SourceControl::SetTitleOnAir(false)]);
        core.apply(CoreCommand::StartTransition {
            mix: MixId::Main,
            kind: TransitionKind::Fade,
            duration_ms: Some(300),
            target_input: Some(id),
        })
        .unwrap();
        core.apply(CoreCommand::TriggerTitleAnimation {
            id,
            phase: TitlePlaybackPhase::Hidden,
        })
        .unwrap();
        let commands = sync(&core);
        assert!(
            matches!(&commands[..],[SourceControl::SetTitleOnAir(true),SourceControl::UpdateTitleConfig(c)] if c.trigger_seq==1 && c.desired_phase==TitlePlaybackPhase::Hidden)
        );
        core.tick(Duration::from_millis(500));
        assert_eq!(core.state().mix(MixId::Main).program, Some(id));
        assert_eq!(sync(&core), []);
        core.apply(CoreCommand::Cut { mix: MixId::Main }).unwrap();
        assert_eq!(sync(&core), [SourceControl::SetTitleOnAir(false)]);
    }

    fn advance_missed_ticks(clock: &mut MasterClock, mut tick: ClockTick) -> ClockTick {
        let mut elapsed = tick.dt_us;
        for _ in 0..40 {
            tick = clock.advance_tick();
            elapsed += tick.dt_us;
        }
        tick.missed_ticks = 40;
        tick.dt_us = elapsed;
        tick
    }

    #[test]
    fn iso_catch_up_keeps_audio_in_lockstep_when_video_queue_fills() {
        let fixture = crate::tests::Fixture::new();
        let id = InputId::new();
        let production = ProductionSettings {
            width: 64,
            height: 64,
            frame_rate: FrameRate::new(60, 1),
            ..ProductionSettings::default()
        };
        let mut core = openmix_core::StudioEngine::new(production.clone());
        for command in [
            CoreCommand::AddInput {
                id: Some(id),
                title: "ISO".into(),
                short_title: None,
                category: openmix_core::InputCategory::default(),
                source: InputSourceConfig::Blank,
                insert_at: None,
                auto_assign_bus: true,
            },
            CoreCommand::SetIsoRecorderInputs { inputs: vec![id] },
            CoreCommand::SetIsoRecorder { active: true },
        ] {
            core.apply(command).unwrap();
        }
        let snapshot = core.snapshot();
        let config = OutputSinkConfig {
            iso_recorder: crate::IsoRecorderConfig {
                directory: fixture.path().into(),
                include_input_audio: true,
                include_master_audio_track: false,
                ..crate::IsoRecorderConfig::default()
            },
            ..OutputSinkConfig::default()
        };
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new().with_disk_space(crate::tests::mock_disk()),
            &snapshot,
            config,
            bounded(32).0,
            Arc::default(),
        );
        coordinator.sync_sources(&snapshot, false);
        coordinator.sync_outputs(&snapshot);
        let drain = coordinator.iso.hold_encoder_queues(id, 40);
        let mut clock = MasterClock::new(production.frame_rate, ClockMode::ManualStep);
        let mut source = SyntheticSource::blank(id, production, coordinator.context.pool.clone());
        let tick = clock.advance_tick();
        let frame = source.poll_frame(tick);
        coordinator.sources[&id].worker.frame.store(frame);

        coordinator.tick(advance_missed_ticks(&mut clock, tick), &snapshot);
        let (video, audio) = drain();
        assert_eq!(video, 40);
        assert!(audio.into_iter().eq((0..40).map(|step| (step * 800, 800))));
        assert_eq!(
            coordinator.iso_audio[&id].input.as_ref().unwrap().offset,
            41 * 800
        );

        coordinator.tick(clock.advance_tick(), &snapshot);
        assert_eq!(drain(), (1, vec![(40 * 800, 800)]));
    }

    #[derive(Debug, Default)]
    struct QueuedReadbacks(Mutex<VecDeque<CompositorOutputFrame>>);

    impl QueuedReadbacks {
        fn push(&self, tick_id: u64, bright: bool) {
            let y = if bright { 235 } else { 16 };
            let mut data = vec![128; 64 * 64 * 3 / 2];
            data[..64 * 64].fill(y);
            self.0
                .lock()
                .push_back(CompositorOutputFrame::TightReadback {
                    tick_id,
                    pts_ns: tick_id * 1_000_000_000 / 60,
                    frame_rate: FrameRate::default(),
                    width: 64,
                    height: 64,
                    format: PixelFormat::Nv12,
                    colorimetry: Colorimetry::HD_BT709_LIMITED,
                    data: data.into(),
                });
        }
    }

    impl CompositorOutputTap for QueuedReadbacks {
        fn try_recv_output(&self, source: OutputRoutingSource) -> Option<CompositorOutputFrame> {
            assert_eq!(source, OutputRoutingSource::Program);
            self.0.lock().pop_front()
        }
    }

    fn decode_recorded(backend: &FfmpegCliBackend, path: &Path, args: &[&str]) -> Vec<u8> {
        crate::ffmpeg::capture(
            backend
                .ffmpeg()
                .args(["-v", "error", "-i"])
                .arg(path)
                .args(args),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .expect("decode recorded MKV")
    }

    #[test]
    fn portrait_and_landscape_have_distinct_stream_encoders() {
        let Some(backend) = crate::tests::ffmpeg() else {
            return;
        };
        let mut streams =
            StreamSinkManager::new(backend, ProductionSettings::default(), None, None);
        for (channel, video_source) in [
            (1, OutputRoutingSource::Program),
            (2, OutputRoutingSource::VerticalProgram),
        ] {
            streams
                .start(crate::StreamOutputProfile {
                    channel,
                    video_source,
                    enabled: true,
                    url: "rtmp://127.0.0.1:1/live".into(),
                    stream_key: "test".into(),
                    ..Default::default()
                })
                .unwrap();
        }
        assert_eq!(streams.group_count(), 2);
        assert!(
            streams
                .group_keys()
                .any(|k| k.video_source == OutputRoutingSource::VerticalProgram)
        );
        streams.stop(1).unwrap();
        streams.stop(2).unwrap();
    }

    #[derive(Debug)]
    struct DualTap {
        wide: Arc<[u8]>,
        portrait: Arc<[u8]>,
        calls: Mutex<Vec<OutputRoutingSource>>,
    }

    impl CompositorOutputTap for DualTap {
        fn try_recv_output(&self, source: OutputRoutingSource) -> Option<CompositorOutputFrame> {
            let mut calls = self.calls.lock();
            let tick_id = calls.len() as u64 / 2;
            calls.push(source);
            let (width, height, format, colorimetry, data) = match source {
                OutputRoutingSource::Program => (
                    1920,
                    1080,
                    PixelFormat::Nv12,
                    Colorimetry::HD_BT709_LIMITED,
                    self.wide.clone(),
                ),
                OutputRoutingSource::VerticalProgram => (
                    1080,
                    1920,
                    PixelFormat::Rgba8,
                    Colorimetry::SRGB_FULL,
                    self.portrait.clone(),
                ),
                _ => panic!("unexpected route"),
            };
            Some(CompositorOutputFrame::TightReadback {
                tick_id,
                pts_ns: tick_id * 1_000_000_000 / 60,
                frame_rate: FrameRate::default(),
                width,
                height,
                format,
                colorimetry,
                data,
            })
        }
    }

    #[test]
    fn dual_mkv_and_external_share_one_poll_per_route_at_native_hd() {
        use OutputRoutingSource::{Program, VerticalProgram};
        let Some(backend) = crate::tests::ffmpeg() else {
            return;
        };
        let fixture = crate::tests::Fixture::new();
        let mut recording = crate::tests::record_config(&fixture, RecordingContainer::Mkv);
        recording.filename_template = "{mix}-{seq}".into();
        let mut portrait = recording.clone();
        portrait.video_source = VerticalProgram;
        let mut config = OutputSinkConfig {
            recording,
            dual_recording: Some(portrait),
            ..Default::default()
        };
        config.external.backend = ExternalOutputBackendKind::NullMemorySink;
        config.external.video_source = VerticalProgram;
        let mut snapshot = StudioSnapshot::new(ProductionSettings::default());
        snapshot.outputs.dual_canvas.enabled = true;
        snapshot.outputs.recording.active = true;
        snapshot.outputs.recording.dual_record = true;
        snapshot.outputs.external.active = true;
        snapshot.outputs.external.source = VerticalProgram;
        let tap = Arc::new(DualTap {
            wide: vec![128; 1920 * 1080 * 3 / 2].into(),
            portrait: vec![255; 1920 * 1080 * 4].into(),
            calls: Mutex::default(),
        });
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new().with_compositor_output_tap(tap.clone()),
            &snapshot,
            config,
            bounded(32).0,
            Arc::default(),
        );
        coordinator.context.backend = backend.clone();
        coordinator.sync_outputs(&snapshot);
        let paths = coordinator
            .recording
            .each_ref()
            .map(|r| r.as_ref().unwrap().sink.path().to_owned());
        coordinator.route_frames(6, &[]);
        assert_eq!(*tap.calls.lock(), [Program, VerticalProgram].repeat(6));
        assert_eq!(coordinator.external.as_ref().unwrap().frames_sent, 6);
        coordinator.stop_outputs(GRACEFUL_DRAIN_TIMEOUT);
        for (path, expected) in paths.into_iter().zip([(1920, 1080), (1080, 1920)]) {
            let meta = backend.probe_media(path.to_str().unwrap()).unwrap();
            assert_eq!((meta.width, meta.height), expected);
            assert!(
                backend
                    .ffmpeg()
                    .args(["-v", "error", "-xerror", "-i"])
                    .arg(path)
                    .args(["-f", "null", "-"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    #[test]
    fn external_route_keeps_the_open_audio_bus_when_profile_is_edited() {
        let mut snapshot = StudioSnapshot::new(ProductionSettings::default());
        snapshot.outputs.external.active = true;
        let mut config = OutputSinkConfig::default();
        let source = OutputRoutingSource::Input(InputId::new());
        config.external.backend = ExternalOutputBackendKind::NullMemorySink;
        config.external.video_source = source;
        config.external.audio_bus = AudioBusId::BusA;
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new(),
            &snapshot,
            config,
            bounded(32).0,
            Arc::default(),
        );
        let routes = ArcSwap::from_pointee(Vec::new());
        coordinator.sync_and_publish_routes(&snapshot, &routes);
        assert_eq!(routes.load()[0].1, source);
        coordinator.config.external.video_source = OutputRoutingSource::Preview;
        coordinator.config.external.audio_bus = AudioBusId::BusB;
        coordinator.sync_and_publish_routes(&snapshot, &routes);
        assert_eq!(
            routes.load()[0],
            (
                ProtectedRoute::External,
                OutputRoutingSource::Preview,
                vec![AudioBusId::BusA]
            )
        );
        snapshot.outputs.external.active = false;
        coordinator.sync_and_publish_routes(&snapshot, &routes);
        assert!(routes.load().is_empty());
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "Keep this end-to-end scenario and its ordered assertions together"
    )]
    fn recording_preserves_exact_cfr_and_pcm_through_readback_gaps_and_missed_ticks() {
        let Some(backend) = crate::tests::ffmpeg() else {
            return;
        };
        let fixture = crate::tests::Fixture::new();
        let mut recording = crate::tests::record_config(&fixture, RecordingContainer::Mkv);
        recording.audio_codec = AudioEncoderCodec::PcmS16Le;
        let config = OutputSinkConfig {
            recording,
            ..OutputSinkConfig::default()
        };
        let mut core = openmix_core::StudioEngine::new(ProductionSettings {
            width: 64,
            height: 64,
            ..ProductionSettings::default()
        });
        core.apply(CoreCommand::SetRecording { active: true })
            .unwrap();
        let snapshot = core.snapshot();
        let tap = Arc::new(QueuedReadbacks::default());
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new().with_compositor_output_tap(tap.clone()),
            &snapshot,
            config,
            bounded(32).0,
            Arc::default(),
        );
        coordinator.context.backend = backend.clone();
        let routes = ArcSwap::from_pointee(Vec::new());
        let original = coordinator.config.recording.video_source;
        let bus = coordinator.config.recording.primary_audio_bus;
        coordinator.sync_and_publish_routes(&snapshot, &routes);
        coordinator.config.recording.video_source = OutputRoutingSource::Input(InputId::new());
        coordinator.config.recording.primary_audio_bus = AudioBusId::BusB;
        coordinator.sync_and_publish_routes(&snapshot, &routes);
        assert_eq!(routes.load()[0].1, original);
        assert_eq!(coordinator.active_routes()[0].2[0], bus);
        let path = coordinator.recording[0]
            .as_ref()
            .unwrap()
            .sink
            .path()
            .to_owned();
        let mut clock = MasterClock::new(snapshot.production.frame_rate, ClockMode::ManualStep);
        coordinator.tick(clock.advance_tick(), &snapshot); // No frame to hold yet.
        let mut expected = Vec::new();
        let mut bright = false;
        for poll in 0..40 {
            let mut tick = clock.advance_tick();
            if poll == 20 {
                tap.push(tick.tick_index, true);
                tap.push(tick.tick_index + 1, false);
                tick = advance_missed_ticks(&mut clock, tick);
                expected.push(true);
                expected.extend(std::iter::repeat_n(false, 40));
                bright = false;
            } else {
                if poll % 7 != 4 {
                    bright = !bright;
                    tap.push(tick.tick_index, bright);
                }
                expected.push(bright);
            }
            coordinator.tick(tick, &snapshot);
        }
        assert_eq!(expected.len(), 80);
        assert_eq!(clock.current_tick() - 1, 80);
        assert_eq!(coordinator.telemetry.master_missed_ticks, 40);
        core.apply(CoreCommand::SetRecording { active: false })
            .unwrap();
        coordinator.sync_outputs(&core.snapshot());
        assert!(coordinator.last_routed.is_empty());
        tap.push(clock.current_tick() + 1, true);
        coordinator.tick(clock.advance_tick(), &core.snapshot());
        assert_eq!(tap.0.lock().len(), 1, "stopped route was still polled");

        let video = decode_recorded(
            &backend,
            &path,
            &[
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "gray",
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ],
        );
        assert_eq!(video.len(), expected.len() * 64 * 64);
        let actual = video
            .as_chunks::<{ 64 * 64 }>()
            .0
            .iter()
            .map(|frame| frame[32 * 64 + 32] > 128);
        assert!(
            actual.eq(expected.iter().copied()),
            "held frames changed order"
        );
        let pcm = decode_recorded(&backend, &path, &["-map", "0:a:0", "-f", "s16le", "pipe:1"]);
        assert_eq!(pcm.len(), expected.len() * 800 * 2 * size_of::<i16>());
    }

    #[derive(Debug)]
    struct Feedback(u64);

    impl CoreCommandSender for Feedback {
        fn try_send_core(&self, _: CoreCommand) -> Result<(), VideoError> {
            panic!("source feedback must carry its originating session")
        }

        fn try_send_core_in_session(&self, session: u64, _: CoreCommand) -> Result<(), VideoError> {
            assert_eq!(self.0, session);
            Ok(())
        }
    }

    #[test]
    fn lagged_playback_reports_do_not_restart_the_source() {
        let mut core = openmix_core::StudioEngine::new(ProductionSettings::default());
        let id = InputId::new();
        core.apply(CoreCommand::AddInput {
            id: Some(id),
            title: "Clip".into(),
            short_title: None,
            category: openmix_core::InputCategory::default(),
            source: InputSourceConfig::VideoFile {
                path: "clip.mp4".into(),
            },
            insert_at: None,
            auto_assign_bus: true,
        })
        .unwrap();
        let snapshot = core.snapshot();
        let mut record = snapshot.inputs[0].clone();
        Arc::make_mut(&mut record).playback.position_ms = 500;
        let mut entry = SourceEntry {
            worker: SourceWorker {
                tally: Arc::default(),
                cancel: Arc::default(),
                tick: bounded(1).0,
                controls: bounded(1).0,
                frame: Arc::new(ArcSwapOption::empty()),
                status: Arc::new(ArcSwap::from_pointee(WorkerStatus::default())),
                thread: None,
            },
            desired: record.clone(),
            title_on_air: false,
            pending: VecDeque::new(),
            reported: None,
            playback_reports: VecDeque::new(),
            reported_audio: None,
        };
        let feedback: Arc<dyn CoreCommandSender> = Arc::new(Feedback(snapshot.session_revision));
        for position_ms in [100, 200, 300] {
            report_source(
                Some(&feedback),
                snapshot.session_revision,
                id,
                &mut entry,
                &WorkerStatus {
                    stats: SourceTelemetry {
                        state: InputState::Running,
                        position_ms,
                        ..SourceTelemetry::default()
                    },
                    has_audio: Some(true),
                },
            );
        }
        for position_ms in [100, 200] {
            let playback = &mut Arc::make_mut(&mut record).playback;
            playback.state = InputState::Running;
            playback.position_ms = position_ms;
            sync_source(&mut entry, &record);
            assert!(entry.pending.is_empty());
        }
        assert_eq!(entry.playback_reports, [(InputState::Running, 300, None)]);
        let playback = &mut Arc::make_mut(&mut record).playback;
        playback.position_ms = 25;
        sync_source(&mut entry, &record);
        assert_eq!(
            entry.pending.pop_front(),
            Some(SourceControl::Seek {
                position_ms: 25,
                mode: SeekMode::Exact,
            })
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn trim_and_playlist_item_edits_sync_in_place_without_restarting_worker() {
        use openmix_core::{PlaylistEntry, SkipSegment};
        let mut core = openmix_core::StudioEngine::new(ProductionSettings::default());
        let file_id = InputId::new();
        let playlist_id = InputId::new();
        for (id, source) in [
            (
                file_id,
                InputSourceConfig::VideoFile {
                    path: "clip.mp4".into(),
                },
            ),
            (
                playlist_id,
                InputSourceConfig::Playlist {
                    items: vec![
                        PlaylistEntry::new("a.mp4", "A", 1_000),
                        PlaylistEntry::new("b.mp4", "B", 1_000),
                    ],
                    shuffle: false,
                },
            ),
        ] {
            core.apply(CoreCommand::AddInput {
                id: Some(id),
                title: "Media".into(),
                short_title: None,
                category: openmix_core::InputCategory::default(),
                source,
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
        }
        let mut coordinator = Coordinator::new(
            VideoEngineBuilder::new(),
            core.state(),
            OutputSinkConfig::default(),
            bounded(32).0,
            Arc::default(),
        );
        let initial = core.snapshot();
        coordinator.sync_sources(&initial, false);
        let file_frame = coordinator.sources[&file_id].worker.frame.clone();
        let playlist_frame = coordinator.sources[&playlist_id].worker.frame.clone();

        let mut updated = initial.clone();
        let skip = SkipSegment {
            start_ms: 200,
            end_ms: 400,
            label: Some("dead".into()),
        };
        for record in &mut updated.inputs {
            let record = Arc::make_mut(record);
            if record.id == file_id {
                record.playback.mark_in_ms = Some(100);
                record.playback.mark_out_ms = Some(900);
                record.playback.skip_segments = vec![skip.clone()];
            } else if record.id == playlist_id
                && let InputSourceConfig::Playlist { items, .. } = &mut record.source
            {
                items[0].mark_in_ms = Some(150);
                items[0].skip_segments = vec![skip.clone()];
            }
        }
        coordinator.sync_sources(&updated, false);
        assert!(Arc::ptr_eq(
            &file_frame,
            &coordinator.sources[&file_id].worker.frame
        ));
        assert!(Arc::ptr_eq(
            &playlist_frame,
            &coordinator.sources[&playlist_id].worker.frame
        ));
        assert!(matches!(
            coordinator.sources.get_mut(&file_id).unwrap().pending.pop_front(),
            Some(SourceControl::SetTrim {
                mark_in_ms: Some(100),
                mark_out_ms: Some(900),
                skip_segments,
            }) if skip_segments == [skip.clone()]
        ));
        assert!(matches!(
            coordinator.sources.get_mut(&playlist_id).unwrap().pending.pop_front(),
            Some(SourceControl::UpdatePlaylistItems(items))
                if items[0].mark_in_ms == Some(150) && items[0].skip_segments == [skip]
        ));

        // Relinking a playlist entry path recreates the worker cleanly.
        let mut relinked = updated;
        for record in &mut relinked.inputs {
            let record = Arc::make_mut(record);
            if record.id == playlist_id
                && let InputSourceConfig::Playlist { items, .. } = &mut record.source
            {
                items[0].path = "a-relinked.mp4".into();
            }
        }
        coordinator.sync_sources(&relinked, false);
        assert!(!Arc::ptr_eq(
            &playlist_frame,
            &coordinator.sources[&playlist_id].worker.frame
        ));
    }
}
