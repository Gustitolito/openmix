use std::{collections::HashMap, sync::Arc, time::Instant};

use arc_swap::{ArcSwap, ArcSwapOption};
use openmix_compositor::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorConfig, CompositorContext,
    CompositorFrameView, CompositorPixelFormat, ReadbackFormat, ReadbackFrame, SharedTextureHandle,
    VideoPlaneRef, config::UiTextureShare,
};
use openmix_core::{InputId, MixId, OutputRoutingSource, StudioStore};
use openmix_ui::TelemetrySnapshot;
use openmix_video::{
    ColorSpace, Colorimetry, CompositorFrameSink, CompositorOutputFrame, CompositorOutputTap,
    PixelFormat, VideoFrame, VideoTelemetrySnapshot,
};
use parking_lot::Mutex;

use crate::readback::RouteReadback;

#[derive(Debug, Default)]
pub(crate) struct VideoBridge {
    inputs: Mutex<HashMap<InputId, Option<Arc<VideoFrame>>>>,
    readback: Mutex<HashMap<OutputRoutingSource, ReadbackFrame>>,
    requested_routes: Mutex<HashMap<OutputRoutingSource, Instant>>,
    pub(crate) latest: ArcSwapOption<ReadbackFrame>,
    pub(crate) telemetry: ArcSwap<TelemetrySnapshot>,
    pub(crate) surfaces: ArcSwap<Arc<[SharedTextureHandle]>>,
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
        match source {
            OutputRoutingSource::Input(_) => return None, // VideoEngine already has the source frame.
            OutputRoutingSource::Program | OutputRoutingSource::Mix(MixId::Main) => {}
            _ => {
                self.requested_routes.lock().insert(source, Instant::now());
            }
        }
        let frame = self.readback.lock().remove(&source)?;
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
        let snapshot = store.load_snapshot();
        let production = &snapshot.production;
        let config = self.context.config();
        self.frames
            .retain(|id, _| snapshot.input_by_id(*id).is_some());
        if config.frame_rate != production.frame_rate
            || snapshot.inputs.len() > config.max_inputs_capacity
        {
            let mut context = CompositorContext::from_shared_device(
                self.context.device().clone(),
                self.context.queue().clone(),
                CompositorConfig {
                    width: production.width,
                    height: production.height,
                    frame_rate: production.frame_rate,
                    max_inputs_capacity: snapshot.inputs.len().max(config.max_inputs_capacity),
                    ..config.clone()
                },
            )?;
            for (&id, frame) in &self.frames {
                submit(&mut context, id, frame)?;
            }
            self.context = context;
            self.routes.clear();
            self.bridge.readback.lock().clear();
        } else if (config.width, config.height) != (production.width, production.height) {
            self.context.resize(production.width, production.height)?;
            self.routes.clear();
            self.bridge.readback.lock().clear();
        }
        std::mem::swap(&mut self.received, &mut self.bridge.inputs.lock());
        for (id, frame) in self.received.drain() {
            if snapshot.input_by_id(id).is_none() || frame.is_none() {
                self.context.remove_input(id);
                self.frames.remove(&id);
            } else if let Some(frame) = frame
                && self
                    .frames
                    .get(&id)
                    .is_none_or(|old| !Arc::ptr_eq(old, &frame))
            {
                match submit(&mut self.context, id, &frame) {
                    Ok(()) => {
                        self.frames.insert(id, frame);
                    }
                    Err(error) => tracing::warn!(%id, %error, "Could not stage input frame"),
                }
            }
        }
        let rate = production.frame_rate;
        // MasterClock reports integral microseconds, so round back to its frame index.
        let interval = u128::from(rate.den) * 1_000_000;
        let tick = (u128::from(media_us) * u128::from(rate.num) + interval / 2) / interval;
        let result = self.context.render_tick(
            u64::try_from(tick).unwrap_or(u64::MAX),
            &snapshot,
            &store.load_meters(),
        )?;
        self.publish_surfaces();
        while let Some(readback) = self.context.try_pop_readback() {
            self.bridge.latest.store(Some(Arc::new(readback.clone())));
            let mut queued = self.bridge.readback.lock();
            queued.insert(OutputRoutingSource::Mix(MixId::Main), readback.clone());
            queued.insert(readback.source, readback);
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
                .or_insert_with(|| RouteReadback::new(requested))
                .requested = requested;
        }
        let now = Instant::now();
        self.routes.retain(|source, copy| {
            let expired = copy.expired(now);
            if expired {
                self.bridge.readback.lock().remove(source);
            }
            !expired
        });
        if self.routes.is_empty() {
            return;
        }
        let outputs = self.context.outputs();
        for (&source, copy) in &mut self.routes {
            copy.harvest(source);
            if let Some(frame) = copy.ready.take() {
                self.bridge.readback.lock().insert(source, frame);
            }
            if let Some(outputs) = &outputs {
                let view = match source {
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

fn submit(
    context: &mut CompositorContext,
    id: InputId,
    frame: &VideoFrame,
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
            pts_ns: u64::try_from(frame.pts.to_nanos()).unwrap_or_default(),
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
            let mut planes = pool.acquire(64, 64, PixelFormat::Rgba8).unwrap();
            for pixel in planes.plane_bytes_mut(0).unwrap().as_chunks_mut::<4>().0 {
                *pixel = color;
            }
            let frame = FrameInfo {
                source_id: Some(id),
                sequence: 0,
                pts: RationalTimestamp::from_micros(0),
                duration: Rational::frame_period(production.frame_rate),
                width: 64,
                height: 64,
                format: PixelFormat::Rgba8,
                colorimetry: Colorimetry::SRGB_FULL,
                alpha: openmix_video::AlphaMode::Opaque,
            }
            .with_planes(planes);
            bridge.submit_input_frame(id, Arc::new(frame));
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
