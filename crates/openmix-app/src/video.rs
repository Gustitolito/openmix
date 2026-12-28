use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorConfig, CompositorContext,
    CompositorFrameView, CompositorPixelFormat, ReadbackFormat, ReadbackFrame, SharedTextureHandle,
    VideoPlaneRef,
    config::{UiTextureShare, deadline_ns},
};
use openmix_core::{InputId, MixId, OutputRoutingSource, StudioStore};
use openmix_ui::TelemetrySnapshot;
use openmix_video::{
    ColorSpace, Colorimetry, CompositorFrameSink, CompositorOutputFrame, CompositorOutputTap,
    PixelFormat, VideoFrame, VideoTelemetrySnapshot,
    captions::raster::{CaptionRasterizer, CaptionSurface},
};
use parking_lot::Mutex;

use crate::readback::RouteReadback;

const READBACK_QUEUE_CAPACITY: usize = 4;
const PRIMARY_ROUTE_IDLE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
pub(crate) struct VideoBridge {
    inputs: Mutex<HashMap<InputId, Option<Arc<VideoFrame>>>>,
    readback: Mutex<OutputReadbacks>,
    requested_routes: Mutex<HashMap<OutputRoutingSource, Instant>>,
    pub(crate) latest: ArcSwapOption<ReadbackFrame>,
    pub(crate) telemetry: ArcSwap<TelemetrySnapshot>,
    pub(crate) surfaces: ArcSwap<Arc<[SharedTextureHandle]>>,
}

#[derive(Debug, Default)]
struct OutputReadbacks {
    queues: HashMap<OutputRoutingSource, VecDeque<ReadbackFrame>>,
    active_primary_routes: HashMap<OutputRoutingSource, Instant>,
}

impl OutputReadbacks {
    fn expire_primary_routes(&mut self, now: Instant) {
        self.active_primary_routes.retain(|source, last_poll| {
            let active = now.duration_since(*last_poll) < PRIMARY_ROUTE_IDLE_TIMEOUT;
            if !active {
                self.queues.remove(source);
            }
            active
        });
    }

    fn queue_readback(&mut self, source: OutputRoutingSource, frame: ReadbackFrame) {
        let queue = self
            .queues
            .entry(source)
            .or_insert_with(|| VecDeque::with_capacity(READBACK_QUEUE_CAPACITY));
        if queue.len() == READBACK_QUEUE_CAPACITY {
            queue.pop_front();
        }
        queue.push_back(frame);
    }
}

impl VideoBridge {
    fn publish_primary_readback(&self, frame: ReadbackFrame) {
        self.latest.store(Some(Arc::new(frame.clone())));
        let mut readbacks = self.readback.lock();
        readbacks.expire_primary_routes(Instant::now());
        let main = OutputRoutingSource::Mix(MixId::Main);
        if frame.source != main && readbacks.active_primary_routes.contains_key(&main) {
            readbacks.queue_readback(main, frame.clone());
        }
        if readbacks.active_primary_routes.contains_key(&frame.source) {
            readbacks.queue_readback(frame.source, frame);
        }
    }
}

impl CompositorFrameSink for VideoBridge {
    fn submit_input_frame(&self, id: InputId, frame: Arc<VideoFrame>) {
        self.inputs.lock().insert(id, Some(frame));
    }

    fn clear_input(&self, id: InputId) {
        self.inputs.lock().insert(id, None);
    }
}

impl CompositorOutputTap for VideoBridge {
    fn try_recv_output(&self, source: OutputRoutingSource) -> Option<CompositorOutputFrame> {
        let mut readbacks = self.readback.lock();
        match source {
            OutputRoutingSource::Input(_) => return None, // VideoEngine already has the source frame.
            OutputRoutingSource::Program | OutputRoutingSource::Mix(MixId::Main) => {
                let now = Instant::now();
                readbacks.expire_primary_routes(now);
                readbacks.active_primary_routes.insert(source, now);
            }
            _ => {
                self.requested_routes.lock().insert(source, Instant::now());
            }
        }
        let frame = readbacks.queues.get_mut(&source)?.pop_front()?;
        drop(readbacks);
        let (format, colorimetry) = match frame.format {
            ReadbackFormat::Rgba8 => (PixelFormat::Rgba8, Colorimetry::SRGB_FULL),
            ReadbackFormat::Nv12 => (PixelFormat::Nv12, Colorimetry::HD_BT709_LIMITED),
        };
        Some(CompositorOutputFrame::TightReadback {
            tick_id: frame.tick_id,
            pts_ns: frame.pts_ns,
            frame_rate: frame.frame_rate,
            width: frame.width,
            height: frame.height,
            format,
            colorimetry,
            data: frame.data,
        })
    }
}

pub(crate) struct Renderer {
    context: CompositorContext,
    bridge: Arc<VideoBridge>,
    frames: HashMap<InputId, Arc<VideoFrame>>,
    received: HashMap<InputId, Option<Arc<VideoFrame>>>,
    surfaces: Option<Arc<[SharedTextureHandle]>>,
    next_generation: u64,
    routes: HashMap<OutputRoutingSource, RouteReadback>,
    dropped: u64,
    captions: CaptionWorker,
}

impl Renderer {
    pub(crate) fn new(context: CompositorContext, bridge: Arc<VideoBridge>) -> Self {
        Self {
            context,
            bridge,
            frames: HashMap::new(),
            received: HashMap::new(),
            surfaces: None,
            next_generation: 0,
            routes: HashMap::new(),
            dropped: 0,
            captions: CaptionWorker::new(),
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn render(
        &mut self,
        media_us: u64,
        store: &StudioStore,
        video: &VideoTelemetrySnapshot,
    ) -> Result<(), openmix_compositor::CompositorError> {
        let start = Instant::now();
        self.bridge.readback.lock().expire_primary_routes(start);
        let snapshot = store.load_snapshot();
        let production = &snapshot.production;
        let rate = production.frame_rate;
        // MasterClock reports integral microseconds, so round back to its frame index.
        let interval = u128::from(rate.den) * 1_000_000;
        let tick = (u128::from(media_us) * u128::from(rate.num) + interval / 2) / interval;
        let tick = u64::try_from(tick).unwrap_or(u64::MAX);
        // Source timestamps can jump on loops and seeks. GPU scheduling uses studio time.
        let pts_ns = deadline_ns(tick, rate);
        let config = self.context.config();
        let readback_format = config
            .readback_format
            .map(|_| crate::readback_format(production));
        self.frames.retain(|id, _| has_frame_target(&snapshot, *id));
        if config.frame_rate != production.frame_rate
            || config.readback_format != readback_format
            || snapshot.inputs.len() > config.max_inputs_capacity
        {
            let mut context = CompositorContext::from_shared_device(
                self.context.device().clone(),
                self.context.queue().clone(),
                CompositorConfig {
                    width: production.width,
                    height: production.height,
                    frame_rate: production.frame_rate,
                    readback_format,
                    max_inputs_capacity: snapshot.inputs.len().max(config.max_inputs_capacity),
                    ..config.clone()
                },
            )?;
            for (&id, frame) in &self.frames {
                submit(&mut context, id, frame, pts_ns)?;
            }
            self.context = context;
            self.captions.requested = None;
            self.routes.clear();
            self.bridge.readback.lock().queues.clear();
        } else if (config.width, config.height) != (production.width, production.height) {
            self.context.resize(production.width, production.height)?;
            self.captions.requested = None;
            self.routes.clear();
            self.bridge.readback.lock().queues.clear();
        }
        let extent = snapshot.outputs.dual_canvas.extent();
        if self.context.config().dual_canvas != extent {
            self.context.set_dual_canvas(extent)?;
            self.captions.requested = None;
            self.routes.remove(&OutputRoutingSource::VerticalProgram);
            self.bridge
                .readback
                .lock()
                .queues
                .remove(&OutputRoutingSource::VerticalProgram);
        }
        if self.context.config().multiview != snapshot.outputs.multiview {
            self.context
                .set_multiview_config(snapshot.outputs.multiview.clone());
        }
        self.captions.update(&snapshot, &mut self.context)?;
        std::mem::swap(&mut self.received, &mut self.bridge.inputs.lock());
        for (id, frame) in self.received.drain() {
            if !has_frame_target(&snapshot, id) || frame.is_none() {
                self.context.remove_input(id);
                self.frames.remove(&id);
            } else if let Some(frame) = frame
                && self
                    .frames
                    .get(&id)
                    .is_none_or(|old| !Arc::ptr_eq(old, &frame))
            {
                match submit(&mut self.context, id, &frame, pts_ns) {
                    Ok(()) => {
                        self.frames.insert(id, frame);
                    }
                    Err(error) => tracing::warn!(%id, %error, "Could not stage input frame"),
                }
            }
        }
        let result = self
            .context
            .render_tick(tick, &snapshot, &store.load_meters())?;
        self.publish_surfaces();
        while let Some(readback) = self.context.try_pop_readback() {
            self.bridge.publish_primary_readback(readback);
        }
        self.harvest_routes();
        self.dropped += result.dropped_output_ring_full + result.dropped_readback_ring_full;
        self.bridge.telemetry.store(Arc::new(TelemetrySnapshot {
            fps_actual: video.master_fps_actual,
            fps_target: rate.as_f64() as f32,
            render_ms: start.elapsed().as_secs_f32() * 1000.0,
            dropped_compositor: self.dropped + video.master_missed_ticks,
            dropped_encoder: video.dropped_encoder_total,
            ..TelemetrySnapshot::default()
        }));
        Ok(())
    }

    fn publish_surfaces(&mut self) {
        let surfaces = self.context.surface_handles();
        if self
            .surfaces
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &surfaces))
        {
            let previous = self.bridge.surfaces.load();
            let published = surfaces
                .iter()
                .cloned()
                .map(|mut handle| {
                    handle.generation = previous
                        .iter()
                        .find(|old| {
                            old.target == handle.target && Arc::ptr_eq(&old.view, &handle.view)
                        })
                        .map_or_else(
                            || {
                                self.next_generation += 1;
                                self.next_generation
                            },
                            |old| old.generation,
                        );
                    handle
                })
                .collect();
            self.bridge.surfaces.store(Arc::new(published));
            self.surfaces = Some(surfaces);
        }
    }

    fn harvest_routes(&mut self) {
        for (source, requested) in self.bridge.requested_routes.lock().drain() {
            self.routes
                .entry(source)
                .or_insert_with(|| RouteReadback::new(requested, source))
                .requested = requested;
        }
        let now = Instant::now();
        self.routes.retain(|source, copy| {
            let expired = copy.expired(now);
            if expired {
                self.bridge.readback.lock().queues.remove(source);
            }
            !expired
        });
        if self.routes.is_empty() {
            return;
        }
        let outputs = self.context.outputs();
        for (&source, copy) in &mut self.routes {
            while let Some(frame) = copy.harvest() {
                self.bridge.readback.lock().queue_readback(source, frame);
            }
            if let Some(outputs) = &outputs {
                let view = match source {
                    OutputRoutingSource::VerticalProgram => outputs.vertical_program_view.as_ref(),
                    OutputRoutingSource::Preview => Some(&outputs.preview_view),
                    OutputRoutingSource::Multiview => Some(&outputs.multiview_view),
                    OutputRoutingSource::Mix(mix) if mix != MixId::Main => {
                        outputs.aux_views[mix.index() - 1].as_ref()
                    }
                    _ => None,
                };
                if let Some(view) = view {
                    copy.schedule(
                        self.context.device(),
                        self.context.queue(),
                        view,
                        outputs.tick_id,
                        self.context.config().frame_rate,
                    );
                }
            }
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct CaptionKey {
    session: u64,
    revision: u64,
    dimensions: (u32, u32),
    vertical: Option<(u32, u32)>,
    safe: openmix_core::VerticalSafeAreaPreset,
}
struct CaptionResult {
    key: CaptionKey,
    primary: Option<Arc<CaptionSurface>>,
    vertical: Option<Arc<CaptionSurface>>,
}
/// One pending snapshot and one completed result bound memory during bursts.
/// Clears take effect immediately, including while an old cue is still rendering.
struct CaptionWorker {
    requests: Option<std::sync::mpsc::SyncSender<(CaptionKey, Arc<openmix_core::StudioSnapshot>)>>,
    thread: Option<std::thread::JoinHandle<()>>,
    finished: Arc<ArcSwapOption<CaptionResult>>,
    requested: Option<CaptionKey>,
    resident: bool,
}
impl Drop for CaptionWorker {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn raster_thread_releases_output_before_drop_returns() {
    let worker = CaptionWorker::new();
    let output = Arc::downgrade(&worker.finished);
    drop(worker);
    assert!(output.upgrade().is_none());
}

impl CaptionWorker {
    fn new() -> Self {
        let (requests, rx) =
            std::sync::mpsc::sync_channel::<(CaptionKey, Arc<openmix_core::StudioSnapshot>)>(1);
        let finished = Arc::new(ArcSwapOption::empty());
        let output = finished.clone();
        let thread = std::thread::Builder::new()
            .name("caption-raster".into())
            .spawn(move || {
                let mut main = CaptionRasterizer::default();
                let mut portrait = CaptionRasterizer::default();
                let mut session = None;
                while let Ok((key, snapshot)) = rx.recv() {
                    if session != Some(key.session) {
                        main.clear();
                        portrait.clear();
                        session = Some(key.session);
                    }
                    let state = &snapshot.captions;
                    let (w, h) = key.dimensions;
                    let primary = main
                        .rasterize(&state.config, &state.runtime, w, h)
                        .unwrap_or_else(|error| {
                            tracing::warn!(%error,"Caption rasterization failed");
                            None
                        });
                    let vertical = key.vertical.and_then(|(w, h)| {
                        portrait
                            .rasterize_vertical(&state.config, &state.runtime, w, h, key.safe)
                            .unwrap_or_else(|error| {
                                tracing::warn!(%error,"Vertical caption rasterization failed");
                                None
                            })
                    });
                    output.store(Some(Arc::new(CaptionResult {
                        key,
                        primary,
                        vertical,
                    })));
                }
            })
            .expect("caption raster thread");
        Self {
            requests: Some(requests),
            thread: Some(thread),
            finished,
            requested: None,
            resident: false,
        }
    }
    fn update(
        &mut self,
        s: &Arc<openmix_core::StudioSnapshot>,
        context: &mut CompositorContext,
    ) -> Result<(), openmix_compositor::CompositorError> {
        let c = &s.captions.config;
        let r = &s.captions.runtime;
        let dual = &s.outputs.dual_canvas;
        let key = CaptionKey {
            session: s.session_revision,
            revision: r.revision,
            dimensions: (s.production.width, s.production.height),
            vertical: dual.extent().filter(|_| c.open_captions_vertical),
            safe: dual.safe_area,
        };
        let active = c.enabled && c.open_captions_enabled && !r.active_lines.is_empty();
        if self.resident
            && (!active
                || self.requested.is_none_or(|old| {
                    old.session != key.session
                        || old.vertical != key.vertical
                        || old.safe != key.safe
                }))
        {
            context.set_open_captions(None, None)?;
            self.resident = false;
        }
        if !active {
            self.requested = None;
            return Ok(());
        }
        if self.requested != Some(key)
            && self
                .requests
                .as_ref()
                .is_some_and(|requests| requests.try_send((key, s.clone())).is_ok())
        {
            self.requested = Some(key);
        }
        if self.finished.load().is_some()
            && let Some(result) = self.finished.swap(None)
            && result.key == key
        {
            upload_captions(
                context,
                result.primary.as_deref(),
                result.vertical.as_deref(),
            )?;
            self.resident = result.primary.is_some() || result.vertical.is_some();
        }
        Ok(())
    }
}
fn upload_captions(
    context: &mut CompositorContext,
    primary: Option<&CaptionSurface>,
    vertical: Option<&CaptionSurface>,
) -> Result<(), openmix_compositor::CompositorError> {
    let primary_planes = primary.map(|s| {
        [VideoPlaneRef {
            data: &s.pixels,
            offset: 0,
            stride: s.width as usize * 4,
        }]
    });
    let vertical_planes = vertical.map(|s| {
        [VideoPlaneRef {
            data: &s.pixels,
            offset: 0,
            stride: s.width as usize * 4,
        }]
    });
    let primary_view =
        primary
            .zip(primary_planes.as_ref())
            .map(|(s, planes)| CompositorFrameView {
                width: s.width,
                height: s.height,
                pts_ns: 0,
                format: CompositorPixelFormat::Rgba8,
                matrix: ColorMatrix::SrgbIdentity,
                range: ColorRange::Full,
                alpha: AlphaMode::Premultiplied,
                siting: ChromaSiting::Centered,
                planes,
            });
    let vertical_view =
        vertical
            .zip(vertical_planes.as_ref())
            .map(|(s, planes)| CompositorFrameView {
                width: s.width,
                height: s.height,
                pts_ns: 0,
                format: CompositorPixelFormat::Rgba8,
                matrix: ColorMatrix::SrgbIdentity,
                range: ColorRange::Full,
                alpha: AlphaMode::Premultiplied,
                siting: ChromaSiting::Centered,
                planes,
            });
    context.set_open_captions(primary_view.as_ref(), vertical_view.as_ref())
}

fn has_frame_target(snapshot: &openmix_core::StudioSnapshot, id: InputId) -> bool {
    snapshot.contains_input(id)
        || openmix_core::ReplayChannel::from_quad_surface_id(id)
            .is_some_and(|channel| snapshot.wants_replay_quad(channel))
}

fn submit(
    context: &mut CompositorContext,
    id: InputId,
    frame: &VideoFrame,
    pts_ns: u64,
) -> Result<(), openmix_compositor::CompositorError> {
    let Some(source) = frame.cpu_planes() else {
        return Ok(());
    };
    let format = match frame.format {
        PixelFormat::Rgba8 => CompositorPixelFormat::Rgba8,
        PixelFormat::Bgra8 => CompositorPixelFormat::Bgra8,
        PixelFormat::Nv12 => CompositorPixelFormat::Nv12,
        PixelFormat::Yuv420p => CompositorPixelFormat::Yuv420p,
        PixelFormat::Uyvy => CompositorPixelFormat::Uyvy,
        PixelFormat::Yuy2 => CompositorPixelFormat::Yuy2,
        PixelFormat::P010Le => CompositorPixelFormat::P010Le,
    };
    let planes = std::array::from_fn::<_, 3, _>(|i| {
        let layout = source.plane_layout(i).unwrap_or_default();
        VideoPlaneRef {
            data: source.slab_bytes(),
            offset: layout.offset_bytes,
            stride: layout.stride_bytes,
        }
    });
    context.submit_input_frame(
        id,
        CompositorFrameView {
            width: frame.width,
            height: frame.height,
            pts_ns,
            format,
            matrix: match frame.colorimetry.space {
                ColorSpace::Bt601 => ColorMatrix::Bt601,
                ColorSpace::Bt709 => ColorMatrix::Bt709,
                ColorSpace::Bt2020 => ColorMatrix::Bt2020,
                ColorSpace::Srgb => ColorMatrix::SrgbIdentity,
            },
            range: match frame.colorimetry.range {
                openmix_video::ColorRange::Limited => ColorRange::Limited,
                openmix_video::ColorRange::Full => ColorRange::Full,
            },
            alpha: match frame.alpha {
                openmix_video::AlphaMode::Opaque => AlphaMode::Opaque,
                openmix_video::AlphaMode::Straight => AlphaMode::Straight,
                openmix_video::AlphaMode::Premultiplied => AlphaMode::Premultiplied,
            },
            siting: match frame.colorimetry.chroma_location {
                openmix_video::ChromaLocation::Left => ChromaSiting::CositedLeft,
                openmix_video::ChromaLocation::Center => ChromaSiting::Centered,
            },
            planes: &planes[..format.plane_count()],
        },
    )
}

#[cfg(test)]
mod tests {
    use openmix_compositor::SurfaceTarget;
    use openmix_core::{
        CoreCommand, InputCategory, InputSourceConfig, ProductionSettings, StudioEngine,
        TestPatternKind,
    };
    use openmix_video::{FrameBufferPool, FrameInfo, Rational, RationalTimestamp};

    use super::*;

    fn wait_for_browser(mock: &openmix_video::MockBrowserBackend, ready: &dyn Fn() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{:?}",
                mock.events()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn browser_overlay_blends_straight_alpha_and_refreshes_on_air() {
        use openmix_core::{OverlayChannel, WebBrowserConfig};
        use openmix_video::{
            MockBrowserBackend, VideoEngine,
            browser::{BrowserCommand, MockBrowserEvent},
        };
        let production = ProductionSettings {
            width: 64,
            height: 64,
            ..Default::default()
        };
        let context =
            crate::open_headless_device(crate::compositor_config(&production, 2)).unwrap();
        let bridge = Arc::new(VideoBridge::default());
        let mut renderer = Renderer::new(context, bridge.clone());
        let mut studio = StudioEngine::new(production);
        let bg = InputId::new();
        let id = InputId::new();
        let config = WebBrowserConfig {
            width: 64,
            height: 64,
            refresh_on_program: true,
            ..Default::default()
        };
        for (input, source) in [
            (
                bg,
                InputSourceConfig::Color {
                    rgba: [0, 0, 255, 255],
                },
            ),
            (id, InputSourceConfig::WebBrowser(config.clone())),
        ] {
            studio
                .apply(CoreCommand::AddInput {
                    id: Some(input),
                    title: input.to_string(),
                    short_title: None,
                    category: InputCategory::None,
                    source,
                    insert_at: None,
                    auto_assign_bus: false,
                })
                .unwrap();
        }
        studio
            .apply(CoreCommand::CutDirect {
                mix: MixId::Main,
                input: bg,
            })
            .unwrap();
        let mock = Arc::new(MockBrowserBackend::default());
        let video = VideoEngine::builder()
            .with_browser_backend(mock.clone())
            .with_compositor_sink(bridge.clone())
            .build(
                Arc::new(studio.snapshot()),
                openmix_video::OutputSinkConfig::default(),
            )
            .unwrap();
        wait_for_browser(&mock, &|| {
            bridge.inputs.lock().get(&id).is_some_and(Option::is_some)
        });
        assert_eq!(mock.events(), [MockBrowserEvent::Open(config.clone())]);
        studio
            .apply(CoreCommand::OverlayIn {
                channel: OverlayChannel::Channel1,
                input: id,
            })
            .unwrap();
        studio.tick(Duration::from_secs(1));
        video.notify_snapshot(Arc::new(studio.snapshot())).unwrap();
        wait_for_browser(&mock, &|| {
            mock.events()
                .contains(&MockBrowserEvent::Command(BrowserCommand::Reload))
        });
        renderer
            .render(
                1_000_000,
                &StudioStore::new(studio.snapshot()),
                &video.telemetry(),
            )
            .unwrap();
        let pixels = renderer
            .context
            .read_surface_blocking(SurfaceTarget::Program(MixId::Main))
            .unwrap();
        let center = &pixels[(32 * 64 + 32) * 4..][..4];
        // Half red over opaque blue in linear light, encoded back to sRGB.
        assert!(
            center[0].abs_diff(188) <= 2
                && center[1] == 0
                && center[2].abs_diff(187) <= 2
                && center[3] == 255,
            "{center:?}"
        );
        assert!(bridge.surfaces.load().iter().any(|surface| {
            surface.target == SurfaceTarget::Input(id)
                && (surface.width, surface.height) == (64, 64)
        }));
        check_browser_config_update(&mut studio, &video, &mock, id, &config);
    }

    fn check_browser_config_update(
        studio: &mut StudioEngine,
        video: &openmix_video::VideoEngine,
        mock: &openmix_video::MockBrowserBackend,
        id: InputId,
        config: &openmix_core::WebBrowserConfig,
    ) {
        use openmix_core::WebBrowserConfig;
        use openmix_video::browser::{BrowserCommand, MockBrowserEvent};
        let updated = WebBrowserConfig {
            url: "data:text/html,updated".into(),
            custom_css: "div{color:red}".into(),
            ..*config
        };
        studio
            .apply(CoreCommand::UpdateWebBrowserConfig {
                id,
                config: updated.clone(),
            })
            .unwrap();
        video.notify_snapshot(Arc::new(studio.snapshot())).unwrap();
        wait_for_browser(mock, &|| {
            mock.events()
                .contains(&MockBrowserEvent::Command(BrowserCommand::Navigate(
                    updated.url.clone(),
                )))
        });
        assert!(
            mock.events()
                .contains(&MockBrowserEvent::Command(BrowserCommand::SetCustomCss(
                    updated.custom_css
                )))
        );
    }

    fn program_readback(tick_id: u64) -> ReadbackFrame {
        ReadbackFrame {
            source: OutputRoutingSource::Program,
            tick_id,
            pts_ns: 0,
            frame_rate: openmix_core::FrameRate::default(),
            width: 1,
            height: 1,
            format: ReadbackFormat::Rgba8,
            matrix: ColorMatrix::SrgbIdentity,
            range: ColorRange::Full,
            data: Arc::from([0, 0, 0, 255]),
        }
    }

    #[test]
    fn unrequested_primary_routes_do_not_buffer_readbacks() {
        let bridge = VideoBridge::default();
        for tick in 0..5 {
            bridge.publish_primary_readback(program_readback(tick));
        }
        assert_eq!(bridge.latest.load().as_ref().unwrap().tick_id, 4);
        assert!(bridge.readback.lock().queues.is_empty());
        assert!(
            bridge
                .try_recv_output(OutputRoutingSource::Program)
                .is_none()
        );
        assert!(
            bridge
                .try_recv_output(OutputRoutingSource::Mix(MixId::Main))
                .is_none()
        );
    }

    #[test]
    fn requested_primary_routes_keep_four_readbacks_in_fifo_order_and_expire() {
        let program = OutputRoutingSource::Program;
        let main = OutputRoutingSource::Mix(MixId::Main);
        for (source, unread) in [(program, main), (main, program)] {
            let bridge = VideoBridge::default();
            assert!(bridge.try_recv_output(source).is_none());
            for tick in 1..=5 {
                bridge.publish_primary_readback(program_readback(tick));
            }
            assert!(!bridge.readback.lock().queues.contains_key(&unread));
            for expected_tick in 2..=5 {
                assert!(matches!(
                    bridge.try_recv_output(source),
                    Some(CompositorOutputFrame::TightReadback { tick_id, .. }) if tick_id == expected_tick
                ));
            }
            assert!(bridge.try_recv_output(source).is_none());

            let frame = program_readback(6);
            let data = Arc::downgrade(&frame.data);
            bridge.publish_primary_readback(frame);
            bridge.publish_primary_readback(program_readback(7));
            assert!(data.upgrade().is_some());
            {
                let mut readbacks = bridge.readback.lock();
                let last_poll = readbacks.active_primary_routes[&source];
                readbacks.expire_primary_routes(last_poll + PRIMARY_ROUTE_IDLE_TIMEOUT);
                assert!(!readbacks.active_primary_routes.contains_key(&source));
                assert!(!readbacks.queues.contains_key(&source));
            }
            assert!(data.upgrade().is_none());
            bridge.publish_primary_readback(program_readback(8));
            assert!(bridge.try_recv_output(source).is_none());
        }
    }

    fn solid_frame(
        pool: &FrameBufferPool,
        production: &ProductionSettings,
        id: InputId,
        pts_ms: i64,
        color: [u8; 4],
    ) -> Arc<VideoFrame> {
        let mut planes = pool.acquire(64, 64, PixelFormat::Rgba8).unwrap();
        for pixel in planes.plane_bytes_mut(0).unwrap().as_chunks_mut::<4>().0 {
            *pixel = color;
        }
        Arc::new(
            FrameInfo {
                source_id: Some(id),
                sequence: 0,
                pts: RationalTimestamp::from_micros(pts_ms * 1000),
                duration: Rational::frame_period(production.frame_rate),
                width: 64,
                height: 64,
                format: PixelFormat::Rgba8,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: openmix_video::AlphaMode::Opaque,
            }
            .with_planes(planes),
        )
    }

    #[test]
    fn compositor_uses_studio_deadlines_through_media_loops_and_seeks() {
        let mut production = ProductionSettings {
            width: 64,
            height: 64,
            ..ProductionSettings::default()
        };
        let context =
            crate::open_headless_device(crate::compositor_config(&production, 1)).unwrap();
        let bridge = Arc::new(VideoBridge::default());
        let mut renderer = Renderer::new(context, bridge.clone());
        let mut engine = StudioEngine::new(production.clone());
        let id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: "Looping MP4".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::VideoFile {
                    path: "loop.mp4".into(),
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        engine
            .apply(CoreCommand::CutDirect {
                mix: MixId::Main,
                input: id,
            })
            .unwrap();
        let store = StudioStore::new(engine.snapshot());
        let pool = FrameBufferPool::default();
        let stats = VideoTelemetrySnapshot::default();
        let target = SurfaceTarget::Program(MixId::Main);
        let seek_color = [0, 255, 255, 255];
        for (tick, (pts_ms, color)) in (1800..).zip([
            (29_967, [255, 0, 0, 255]),
            (0, [0, 255, 0, 255]),
            (33, [0, 0, 255, 255]),
            (66, [255, 255, 0, 255]),
            (0, [255, 0, 255, 255]),
            (40_000, seek_color),
        ]) {
            bridge.submit_input_frame(id, solid_frame(&pool, &production, id, pts_ms, color));
            renderer
                .render(tick * 1_000_000 / 60, &store, &stats)
                .unwrap();
            let pixels = renderer.context.read_surface_blocking(target).unwrap();
            assert_eq!(
                &pixels[(32 * 64 + 32) * 4..][..4],
                &color,
                "media PTS {pts_ms} ms"
            );
        }
        // The latest readback keeps advancing while neither primary route is being polled.
        assert!(bridge.readback.lock().queues.is_empty());
        assert!(
            bridge
                .latest
                .load()
                .as_ref()
                .is_some_and(|frame| frame.tick_id >= 1804)
        );

        production.frame_rate.num = 30;
        engine
            .apply(CoreCommand::SetProductionSettings(production))
            .unwrap();
        store.publish_snapshot(Arc::new(engine.snapshot()));
        renderer.render(30_100_000, &store, &stats).unwrap();
        let pixels = renderer.context.read_surface_blocking(target).unwrap();
        assert_eq!(&pixels[(32 * 64 + 32) * 4..][..4], &seek_color);
    }

    #[test]
    fn growing_to_six_inputs_composites_new_sources_and_preserves_still_frames() {
        let production = ProductionSettings {
            width: 64,
            height: 64,
            ..ProductionSettings::default()
        };
        let config = crate::compositor_config(&production, 4);
        assert_eq!(
            config.max_inputs_capacity,
            CompositorConfig::default().max_inputs_capacity
        );
        let context = crate::open_headless_device(CompositorConfig {
            max_inputs_capacity: 4,
            ..config
        })
        .unwrap();
        let bridge = Arc::new(VideoBridge::default());
        let mut renderer = Renderer::new(context, bridge.clone());
        let mut engine = StudioEngine::new(production.clone());
        let store = StudioStore::new(engine.snapshot());
        let pool = FrameBufferPool::default();
        let stats = VideoTelemetrySnapshot::default();
        let colors = [
            [255, 0, 0, 255],
            [255, 255, 255, 255],
            [255, 255, 0, 255],
            [0, 255, 255, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        let ids = colors.map(|_| InputId::new());
        for (index, (id, color)) in ids.into_iter().zip(colors).enumerate() {
            engine
                .apply(CoreCommand::AddInput {
                    id: Some(id),
                    title: format!("Test input {}", index + 1),
                    short_title: None,
                    category: InputCategory::None,
                    source: InputSourceConfig::TestPattern {
                        pattern: TestPatternKind::SmpteBars,
                        animated: false,
                    },
                    insert_at: None,
                    auto_assign_bus: false,
                })
                .unwrap();
            bridge.submit_input_frame(id, solid_frame(&pool, &production, id, 0, color));
            if index == 3 {
                store.publish_snapshot(Arc::new(engine.snapshot()));
                renderer.render(0, &store, &stats).unwrap();
            }
        }
        for command in [
            CoreCommand::CutDirect {
                mix: MixId::Main,
                input: ids[4],
            },
            CoreCommand::SetPreview {
                mix: MixId::Main,
                input: ids[5],
            },
        ] {
            engine.apply(command).unwrap();
        }
        store.publish_snapshot(Arc::new(engine.snapshot()));
        renderer.render(100_000, &store, &stats).unwrap();

        assert_eq!(renderer.context.config().max_inputs_capacity, 6);
        for (target, color) in [
            (SurfaceTarget::InputThumbnail(ids[0]), colors[0]),
            (SurfaceTarget::InputThumbnail(ids[4]), colors[4]),
            (SurfaceTarget::InputThumbnail(ids[5]), colors[5]),
            (SurfaceTarget::Program(MixId::Main), colors[4]),
            (SurfaceTarget::Preview(MixId::Main), colors[5]),
        ] {
            assert!(
                bridge
                    .surfaces
                    .load()
                    .iter()
                    .any(|handle| handle.target == target)
            );
            let pixels = renderer.context.read_surface_blocking(target).unwrap();
            assert_eq!(&pixels[(32 * 64 + 32) * 4..][..4], &color, "{target:?}");
        }
    }
}
