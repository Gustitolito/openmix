//! `wgpu` executor: device bootstrap, resource reconciliation, packet replay, output
//! publication, and readback scheduling.

mod pipelines;
mod readback;
mod resources;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use openmix_core::{AudioMeterFrame, InputId, MixId, StudioSnapshot};

use self::pipelines::{PipelineCache, UNIFORM_CLASSES, uniform_class, uniform_size};
pub use self::readback::OutputReadback;
use self::readback::ReadbackRing;
use self::resources::{GpuTexture, InputTexturePool, OutputRing};
use crate::config::{
    CompositorConfig, CompositorOutputs, OutputView, ReadbackFormat, ReadbackFrame,
    SharedTextureHandle, SurfaceTarget, TickOutcome, UiTextureShare, deadline_ns,
};
use crate::error::{AdapterSelector, CompositorError};
use crate::format::{
    CompositorFrameView, FrameColorInfo, pack_plane, padded_row_bytes, validate_frame,
};
use crate::multiview::{ATLAS_H, ATLAS_W, HUD_CAPACITY, MultiviewConfig, build_glyph_atlas};
use crate::plan::{
    CompositorPlan, InputResidency, OutputSlot, PlanConfig, ResidentSource, TargetRef, TexRef,
    fullscreen_inputs, norm_extent,
};
use crate::uniforms::{HudInstanceRecord, NormalizeUniforms, source_mode};

fn quad_requested(snapshot: &StudioSnapshot, id: InputId) -> bool {
    openmix_core::ReplayChannel::from_quad_surface_id(id)
        .is_some_and(|channel| snapshot.wants_replay_quad(channel) && !snapshot.contains_input(id))
}

// Newest frame with pts <= deadline. Latest arrival wins equal PTS.
fn newest_ready_frame(queue: &VecDeque<StagedFrame>, deadline: u64) -> Option<usize> {
    queue
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame.pts_ns <= deadline)
        .max_by_key(|(_, frame)| frame.pts_ns)
        .map(|(index, _)| index)
}

/// Queued frames retained per input.
const MAX_STAGED_FRAMES: usize = 8;
/// Bind-group cache bound before it is flushed.
const MAX_CACHED_BIND_GROUPS: usize = 8192;

/// Identity of the adapter backing a headless context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: wgpu::Backend,
    pub device_type: wgpu::DeviceType,
    pub vendor: u32,
    pub device: u32,
}

#[derive(Debug)]
struct StagedFrame {
    pts_ns: u64,
    width: u32,
    height: u32,
    color: FrameColorInfo,
    planes: [Vec<u8>; 3],
}

/// Every GPU-resident surface besides the input pool.
#[derive(Debug)]
struct ResourcePool {
    inputs: InputTexturePool,
    bus_program: [Option<GpuTexture>; 4],
    bus_preview: [Option<GpuTexture>; 4],
    vertical: Option<[GpuTexture; 4]>,
    open_captions: Option<GpuTexture>,
    vertical_open_captions: Option<GpuTexture>,
    multiview: GpuTexture,
    rings: [Option<OutputRing>; OutputSlot::COUNT],
    fullscreen: [Option<GpuTexture>; 2],
    nv12: Option<(GpuTexture, GpuTexture)>,
    transparent: GpuTexture,
    black: GpuTexture,
    atlas: GpuTexture,
    arena: UniformBuffers,
    arena_index: usize,
    hud_buffer: wgpu::Buffer,
}

#[derive(Debug)]
struct UniformBuffers {
    buffers: [wgpu::Buffer; 3],
    groups: [[wgpu::BindGroup; 5]; 3],
}

impl UniformBuffers {
    fn new(device: &wgpu::Device, pipelines: &PipelineCache, size: u64) -> Self {
        let buffers = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("openmix.uniform_arena"),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let groups = std::array::from_fn(|index| {
            UNIFORM_CLASSES.map(|kind| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("openmix.uniform_group"),
                    layout: &pipelines.uniform_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &buffers[index],
                            offset: 0,
                            size: wgpu::BufferSize::new(uniform_size(kind)),
                        }),
                    }],
                })
            })
        });
        Self { buffers, groups }
    }
}

impl ResourcePool {
    fn fullscreen(&self, index: u8) -> Option<&GpuTexture> {
        self.fullscreen
            .get(usize::from(index.checked_sub(1)?))?
            .as_ref()
    }

    fn tex(&self, r: TexRef) -> &GpuTexture {
        let entry_tex = |handle: u32, f: fn(&resources::PoolEntry) -> Option<&GpuTexture>| {
            self.inputs
                .entry(handle)
                .and_then(f)
                .unwrap_or(&self.transparent)
        };
        match r {
            TexRef::Transparent => &self.transparent,
            TexRef::OpaqueBlack => &self.black,
            TexRef::GlyphAtlas => &self.atlas,
            TexRef::Plane { handle, plane } => self
                .inputs
                .entry(handle)
                .and_then(|e| e.planes.as_ref())
                .and_then(|s| s.planes.get(usize::from(plane)))
                .unwrap_or(&self.transparent),
            TexRef::Norm(handle) => entry_tex(handle, |e| e.norm.as_ref()),
            TexRef::Canvas(handle) => entry_tex(handle, |e| Some(&e.canvas)),
            TexRef::BusProgram(mix) => self.bus_program[mix.index()]
                .as_ref()
                .unwrap_or(&self.black),
            TexRef::BusPreview(mix) => self.bus_preview[mix.index()]
                .as_ref()
                .unwrap_or(&self.black),
            TexRef::VerticalBus => self.vertical.as_ref().map_or(&self.black, |v| &v[3]),
            TexRef::VerticalLayer(i) => self.vertical.as_ref().map_or(&self.transparent, |v| &v[i]),
            TexRef::OpenCaptions => self.open_captions.as_ref().unwrap_or(&self.transparent),
            TexRef::VerticalOpenCaptions => self
                .vertical_open_captions
                .as_ref()
                .unwrap_or(&self.transparent),
            TexRef::Multiview => &self.multiview,
            TexRef::Output(slot) => self.rings[slot.index()]
                .as_ref()
                .and_then(OutputRing::write_texture)
                .unwrap_or(&self.black),
        }
    }

    fn target(&self, t: TargetRef) -> Option<&GpuTexture> {
        match t {
            TargetRef::Norm(handle) => self.inputs.entry(handle).and_then(|e| e.norm.as_ref()),
            TargetRef::Canvas(handle) => self.inputs.entry(handle).map(|e| &e.canvas),
            TargetRef::Thumb(handle) => self.inputs.entry(handle).map(|e| &e.thumb_work),
            TargetRef::BusProgram(mix) => self.bus_program[mix.index()].as_ref(),
            TargetRef::BusPreview(mix) => self.bus_preview[mix.index()].as_ref(),
            TargetRef::VerticalBus | TargetRef::VerticalOverlay => {
                self.vertical.as_ref().map(|v| &v[3])
            }
            TargetRef::VerticalLayer(i) => self.vertical.as_ref().map(|v| &v[i]),
            TargetRef::Multiview => Some(&self.multiview),
            TargetRef::Output(slot) => self.rings[slot.index()]
                .as_ref()
                .and_then(OutputRing::write_texture),
            TargetRef::Fullscreen(index) => self.fullscreen(index),
            TargetRef::Nv12Luma => self.nv12.as_ref().map(|n| &n.0),
            TargetRef::Nv12Chroma => self.nv12.as_ref().map(|n| &n.1),
        }
    }
}

/// Deterministic GPU compositor bound to one `wgpu` device & queue.
#[derive(Debug)]
pub struct CompositorContext {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    limits: wgpu::Limits,
    config: CompositorConfig,
    adapter: Option<AdapterSummary>,
    pipelines: PipelineCache,
    resources: ResourcePool,
    bind_groups: HashMap<[u64; 3], wgpu::BindGroup>,
    plan: CompositorPlan,
    staged: HashMap<InputId, VecDeque<StagedFrame>>,
    spare_buffers: Vec<Vec<u8>>,
    readback: Option<ReadbackRing>,
    last_tick: Option<u64>,
    generation: u64,
    surfaces: Arc<[SharedTextureHandle]>,
    surfaces_dirty: bool,
    submission: u64,
    completed_submission: Arc<AtomicU64>,
    retired_inputs: Vec<InputId>,
    device_lost: Arc<AtomicBool>,
    gpu_errors: Arc<Mutex<Vec<String>>>,
}

impl CompositorContext {
    /// Initializes the compositor sharing an existing `wgpu::Device` & `wgpu::Queue`.
    pub fn from_shared_device(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        config: CompositorConfig,
    ) -> Result<Self, CompositorError> {
        Self::build(device, queue, config, None)
    }

    /// Initializes a standalone headless instance, adapter, device, and resource pool.
    ///
    /// Adapters are ranked deterministically per [`AdapterSelector`]; when
    /// `SoftwareFallback` finds no CPU adapter, a `force_fallback_adapter` request is made
    /// (DX12 WARP / Vulkan Lavapipe) before hardware candidates are tried.
    pub fn new_headless(config: CompositorConfig) -> Result<Self, CompositorError> {
        validate_resolution(config.width, config.height)?;
        validate_readback(config.readback_format, config.width, config.height)?;
        check_vram(&config)?;
        let backends = if cfg!(windows) {
            wgpu::Backends::DX12 | wgpu::Backends::VULKAN
        } else if cfg!(target_vendor = "apple") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::VULKAN
        };
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc);
        let mut candidates = pollster::block_on(instance.enumerate_adapters(backends));
        candidates.retain(|adapter| adapter_matches(&config.adapter_selector, &adapter.get_info()));
        let software = config.adapter_selector == AdapterSelector::SoftwareFallback;
        candidates.sort_by_key(|adapter| {
            let info = adapter.get_info();
            (
                if software {
                    rank_device_type(info.device_type, true)
                } else {
                    backend_rank(info.backend)
                },
                if software {
                    backend_rank(info.backend)
                } else {
                    rank_device_type(info.device_type, false)
                },
                info.vendor,
                info.device,
                info.name,
            )
        });
        if software
            && !candidates
                .iter()
                .any(|a| a.get_info().device_type == wgpu::DeviceType::Cpu)
        {
            let options = wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::None,
                force_fallback_adapter: true,
                compatible_surface: None,
                apply_limit_buckets: false,
            };
            if let Ok(adapter) = pollster::block_on(instance.request_adapter(&options)) {
                candidates.insert(0, adapter);
            }
        }
        let mut last_error = None;
        for adapter in candidates {
            let info = adapter.get_info();
            let adapter_limits = adapter.limits();
            let needed = config
                .width
                .max(config.height)
                .max(config.thumbnail_width)
                .max(config.thumbnail_height)
                .max(config.dual_canvas.map_or(0, |(w, h)| w.max(h)));
            if adapter_limits.max_texture_dimension_2d < needed {
                last_error = Some(CompositorError::UnsupportedResolution {
                    width: config.width,
                    height: config.height,
                    max_dim: adapter_limits.max_texture_dimension_2d,
                });
                continue;
            }
            let mut required_limits = wgpu::Limits::default();
            required_limits.max_texture_dimension_2d =
                required_limits.max_texture_dimension_2d.max(needed);
            let descriptor = wgpu::DeviceDescriptor {
                label: Some("openmix.compositor"),
                required_features: wgpu::Features::empty(),
                required_limits,
                ..Default::default()
            };
            match pollster::block_on(adapter.request_device(&descriptor)) {
                Ok((device, queue)) => {
                    let summary = AdapterSummary {
                        name: info.name.clone(),
                        backend: info.backend,
                        device_type: info.device_type,
                        vendor: info.vendor,
                        device: info.device,
                    };
                    tracing::info!(adapter = %summary.name, backend = ?summary.backend, "openmix-compositor headless device ready");
                    return Self::build(Arc::new(device), Arc::new(queue), config, Some(summary));
                }
                Err(err) => {
                    last_error = Some(CompositorError::DeviceRequestFailed {
                        message: err.to_string(),
                    });
                }
            }
        }
        Err(last_error.unwrap_or(CompositorError::NoSuitableAdapter {
            selector: config.adapter_selector,
        }))
    }

    fn build(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        config: CompositorConfig,
        adapter: Option<AdapterSummary>,
    ) -> Result<Self, CompositorError> {
        validate_resolution(config.width, config.height)?;
        validate_readback(config.readback_format, config.width, config.height)?;
        let limits = device.limits();
        let max_dim = limits.max_texture_dimension_2d;
        if let Some((width, height)) = config.dual_canvas
            && width.max(height) > max_dim
        {
            return Err(CompositorError::UnsupportedResolution {
                width,
                height,
                max_dim,
            });
        }
        if config.width.max(config.height) > max_dim {
            return Err(CompositorError::UnsupportedResolution {
                width: config.width,
                height: config.height,
                max_dim,
            });
        }
        if config.thumbnail_width == 0
            || config.thumbnail_height == 0
            || config.thumbnail_width.max(config.thumbnail_height) > max_dim
        {
            return Err(CompositorError::UnsupportedResolution {
                width: config.thumbnail_width,
                height: config.thumbnail_height,
                max_dim,
            });
        }
        validate_input_capacity(config.max_inputs_capacity, &limits)?;
        check_vram(&config)?;
        let device_lost = Arc::new(AtomicBool::new(false));
        let gpu_errors = Arc::new(Mutex::new(Vec::new()));
        if adapter.is_some() {
            // Only own the error / loss hooks of devices this context created.
            let lost = Arc::clone(&device_lost);
            device.set_device_lost_callback(move |reason, message| {
                tracing::error!(?reason, %message, "wgpu device lost");
                lost.store(true, Ordering::Release);
            });
            let errors = Arc::clone(&gpu_errors);
            device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                tracing::error!(%error, "uncaptured wgpu error");
                if let Ok(mut list) = errors.lock()
                    && list.len() < 64
                {
                    list.push(error.to_string());
                }
            }));
        }
        let pipelines = PipelineCache::new(&device)?;
        let plan = CompositorPlan::new(PlanConfig::from_compositor(
            &config,
            limits.min_uniform_buffer_offset_alignment,
        ));
        let resources = Self::create_resources(&device, &queue, &pipelines, &config, &plan, 1);
        let readback = make_readback(&device, &config);
        let mut ctx = Self {
            device,
            queue,
            limits,
            adapter,
            pipelines,
            resources,
            bind_groups: HashMap::with_capacity(1024),
            plan,
            staged: HashMap::with_capacity(config.max_inputs_capacity),
            spare_buffers: Vec::new(),
            readback,
            last_tick: None,
            generation: 1,
            surfaces: Arc::from(Vec::new()),
            surfaces_dirty: true,
            submission: 0,
            completed_submission: Arc::new(AtomicU64::new(0)),
            retired_inputs: Vec::with_capacity(config.max_inputs_capacity),
            device_lost,
            gpu_errors,
            config,
        };
        ctx.rebuild_surfaces();
        Ok(ctx)
    }

    #[allow(clippy::too_many_lines)] // GPU resource descriptors.
    fn create_resources(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipelines: &PipelineCache,
        config: &CompositorConfig,
        plan: &CompositorPlan,
        generation: u64,
    ) -> ResourcePool {
        let (w, h) = (config.width, config.height);
        let small = |label, rgba: [u8; 4]| {
            let tex = GpuTexture::new(
                device,
                label,
                1,
                1,
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            );
            write_full(queue, &tex, &rgba, 4);
            tex
        };
        let transparent = small("openmix.transparent", [0, 0, 0, 0]);
        let black = small("openmix.black", [0, 0, 0, 255]);
        let atlas = GpuTexture::new(
            device,
            "openmix.glyph_atlas",
            ATLAS_W,
            ATLAS_H,
            wgpu::TextureFormat::R8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        write_full(queue, &atlas, &build_glyph_atlas(), ATLAS_W as usize);
        let bus = |enabled: bool, label| enabled.then(|| GpuTexture::linear(device, label, w, h));
        let enabled = |mix: MixId| config.mix_enabled(mix);
        let rings = std::array::from_fn(|i| {
            let slot = OutputSlot::from_index(i)?;
            let wanted = match slot {
                OutputSlot::External
                    if config.external_route
                        == openmix_core::OutputRoutingSource::VerticalProgram =>
                {
                    false
                }
                OutputSlot::VerticalProgram => {
                    return config
                        .dual_canvas
                        .map(|(w, h)| OutputRing::new(device, slot, w, h, generation));
                }
                OutputSlot::AuxProgram(a) | OutputSlot::AuxPreview(a) => {
                    config.enable_aux_mixes[usize::from(a)]
                }
                _ => true,
            };
            wanted.then(|| OutputRing::new(device, slot, w, h, generation))
        });
        let arena = UniformBuffers::new(device, pipelines, plan.uniform_capacity() as u64);
        let hud_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("openmix.hud_instances"),
            size: (HUD_CAPACITY * size_of::<HudInstanceRecord>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let nv12 = nv12_targets(device, config);
        ResourcePool {
            inputs: InputTexturePool::with_capacity(config.max_inputs_capacity),
            bus_program: MixId::ALL.map(|m| bus(enabled(m), "openmix.bus_program")),
            bus_preview: MixId::ALL.map(|m| bus(enabled(m), "openmix.bus_preview")),
            vertical: vertical_targets(device, config.dual_canvas),
            open_captions: None,
            vertical_open_captions: None,
            multiview: GpuTexture::linear(device, "openmix.multiview_canvas", w, h),
            rings,
            fullscreen: [None, None],
            nv12,
            transparent,
            black,
            atlas,
            arena,
            arena_index: 0,
            hud_buffer,
        }
    }

    /// Validates plane strides / bounds and stages a frame for upload on the next tick.
    pub fn submit_input_frame(
        &mut self,
        input_id: InputId,
        frame: CompositorFrameView<'_>,
    ) -> Result<(), CompositorError> {
        validate_frame(input_id, &frame, self.limits.max_texture_dimension_2d)?;
        let mut planes: [Vec<u8>; 3] = std::array::from_fn(|_| Vec::new());
        for (index, buffer) in planes
            .iter_mut()
            .enumerate()
            .take(frame.format.plane_count())
        {
            *buffer = self.spare_buffers.pop().unwrap_or_default();
            pack_plane(&frame, index, buffer);
        }
        let queue = self.staged.entry(input_id).or_default();
        if queue.len() >= MAX_STAGED_FRAMES
            && let Some(old) = queue.pop_front()
        {
            self.spare_buffers.extend(old.planes);
        }
        queue.push_back(StagedFrame {
            pts_ns: frame.pts_ns,
            width: frame.width,
            height: frame.height,
            color: FrameColorInfo {
                format: frame.format,
                matrix: frame.matrix,
                range: frame.range,
                alpha: frame.alpha,
                siting: frame.siting,
            },
            planes,
        });
        Ok(())
    }

    /// Uploads caption planes that have already been rasterized off the render thread.
    /// RGBA8 values must already be linear and premultiplied by the raster worker.
    pub fn set_open_captions(
        &mut self,
        primary: Option<&CompositorFrameView<'_>>,
        vertical: Option<&CompositorFrameView<'_>>,
    ) -> Result<(), CompositorError> {
        let primary = self.upload_caption_plane(primary, "openmix.open_captions")?;
        let vertical = self.upload_caption_plane(vertical, "openmix.vertical_open_captions")?;
        self.resources.open_captions = primary;
        self.resources.vertical_open_captions = vertical;
        self.plan.set_open_captions_residency(
            self.resources.open_captions.is_some(),
            self.resources.vertical_open_captions.is_some(),
        );
        self.bind_groups.clear();
        Ok(())
    }

    fn upload_caption_plane(
        &self,
        frame: Option<&CompositorFrameView<'_>>,
        label: &str,
    ) -> Result<Option<GpuTexture>, CompositorError> {
        let Some(frame) = frame else { return Ok(None) };
        let caption_id = InputId::new();
        validate_frame(caption_id, frame, self.limits.max_texture_dimension_2d)?;
        if frame.format != crate::CompositorPixelFormat::Rgba8 || frame.planes.len() != 1 {
            return Err(CompositorError::InvalidFrameLayout {
                input_id: caption_id,
                reason: "caption surface must be RGBA8",
            });
        }
        let plane = frame.planes[0];
        let tex = GpuTexture::new(
            &self.device,
            label,
            frame.width,
            frame.height,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        write_full(&self.queue, &tex, &plane.data[plane.offset..], plane.stride);
        Ok(Some(tex))
    }

    /// Retires an input's GPU textures for zero-clear recycling.
    pub fn remove_input(&mut self, input_id: InputId) {
        self.retire_input(input_id);
        if self.surfaces_dirty {
            self.rebuild_surfaces();
        }
    }

    fn retire_input(&mut self, input_id: InputId) {
        if let Some(queue) = self.staged.remove(&input_id) {
            for frame in queue {
                self.spare_buffers.extend(frame.planes);
            }
        }
        if self.resources.inputs.remove(input_id) {
            self.bind_groups.clear();
            self.surfaces_dirty = true;
        }
        self.plan.remove_residency(input_id);
    }

    /// Executes all 7 render-graph phases for `tick_id`.
    #[allow(clippy::too_many_lines)] // Ordered render and submission phases.
    pub fn render_tick(
        &mut self,
        tick_id: u64,
        snapshot: &StudioSnapshot,
        meters: &AudioMeterFrame,
    ) -> Result<TickOutcome, CompositorError> {
        if self.device_lost.load(Ordering::Acquire) {
            return Err(CompositorError::DeviceLost);
        }
        let deadline = deadline_ns(tick_id, self.config.frame_rate);
        let mut outcome = TickOutcome {
            tick_id,
            deadline_pts_ns: deadline,
            ..TickOutcome::default()
        };
        if self.last_tick.is_some_and(|last| tick_id <= last) {
            return Ok(outcome);
        }
        self.set_dual_canvas(snapshot.outputs.dual_canvas.extent())?;
        self.last_tick = Some(tick_id);

        // Phase 1: non-blocking harvest, reconcile, upload.
        let _ = self.device.poll(wgpu::PollType::Poll);
        outcome.readback_harvested = self.readback.as_mut().map_or(0, ReadbackRing::harvest);
        let completed = self.completed_submission.load(Ordering::Acquire);
        self.resources
            .inputs
            .update_submissions(self.submission, completed);
        self.grow_input_capacity(snapshot.inputs.len());
        self.retire_missing_inputs(snapshot);
        outcome.uploaded_inputs = self.upload_staged(deadline, snapshot);
        self.reconcile(snapshot);
        self.reconcile_fullscreen(snapshot);

        // Phases 2-6 are planned allocation-free.
        let stats = self.plan.prepare_tick(snapshot, meters);
        outcome.cyclic_edges_suppressed = stats.cyclic_edges_suppressed;

        for ring in self.resources.rings.iter_mut().flatten() {
            if ring.claim(completed).is_none() {
                outcome.dropped_output_ring_full += 1;
            }
        }
        // Publish the Program, Preview and Multiview views as one coherent bundle.
        let main = [
            OutputSlot::ProgramMain,
            OutputSlot::PreviewMain,
            OutputSlot::Multiview,
        ];
        if main.iter().any(|slot| {
            self.resources.rings[slot.index()]
                .as_ref()
                .is_some_and(|ring| ring.write.is_none())
        }) {
            for slot in main {
                if let Some(ring) = &mut self.resources.rings[slot.index()] {
                    outcome.dropped_output_ring_full += u64::from(ring.write.take().is_some());
                }
            }
        }
        self.ensure_bind_groups();

        let arena_index = self.resources.arena_index;
        self.resources.arena_index = (arena_index + 1) % 3;
        self.queue.write_buffer(
            &self.resources.arena.buffers[arena_index],
            0,
            self.plan.uniform_bytes(),
        );
        let instances = self.plan.hud_instances();
        if !instances.is_empty() {
            self.queue.write_buffer(
                &self.resources.hud_buffer,
                0,
                bytemuck::cast_slice(&instances[..instances.len().min(HUD_CAPACITY)]),
            );
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("openmix.tick"),
            });
        self.encode_passes(&mut encoder, arena_index);

        // Phase 7: stable UI copies, readback, submit, publish.
        for pass in self.plan.passes() {
            if let TargetRef::Thumb(handle) = pass.target
                && let Some(entry) = self.resources.inputs.entry(handle)
            {
                encoder.copy_texture_to_texture(
                    entry.thumb_work.texture.as_image_copy(),
                    entry.thumb_stable.texture.as_image_copy(),
                    entry.thumb_work.extent(),
                );
            }
        }
        for ring in self.resources.rings.iter().flatten() {
            if let Some(tex) = ring.write_texture() {
                encoder.copy_texture_to_texture(
                    tex.texture.as_image_copy(),
                    ring.stable.texture.as_image_copy(),
                    tex.extent(),
                );
            }
        }
        if let Some(readback) = self.readback.as_mut() {
            let slot = if self.config.external_route
                == openmix_core::OutputRoutingSource::VerticalProgram
            {
                OutputSlot::VerticalProgram
            } else {
                OutputSlot::External
            };
            let external = self.resources.rings[slot.index()]
                .as_ref()
                .and_then(OutputRing::write_texture);
            match (
                external,
                readback.claim(tick_id, deadline, self.config.readback_reuse_leased_slots),
            ) {
                (Some(tex), Some(slot)) => {
                    let nv12 = self
                        .resources
                        .nv12
                        .as_ref()
                        .map(|(l, c)| (&l.texture, &c.texture));
                    readback.encode_copy(&mut encoder, slot, &tex.texture, nv12);
                    outcome.readback_scheduled = true;
                }
                (None, Some(slot)) => readback.abandon(slot),
                (_, None) => outcome.dropped_readback_ring_full += 1,
            }
        }
        self.queue.submit(Some(encoder.finish()));
        outcome.submitted = true;
        if let Some(readback) = &self.readback {
            readback.after_submit();
        }
        self.submission += 1;
        let submitted = self.submission;
        self.resources
            .inputs
            .update_submissions(submitted, completed);
        let completed = Arc::clone(&self.completed_submission);
        self.queue.on_submitted_work_done(move || {
            completed.fetch_max(submitted, Ordering::Release);
        });
        for ring in self.resources.rings.iter_mut().flatten() {
            ring.publish(tick_id, submitted);
        }
        if self.surfaces_dirty {
            self.rebuild_surfaces();
        }
        if self.device_lost.load(Ordering::Acquire) {
            return Err(CompositorError::DeviceLost);
        }
        Ok(outcome)
    }

    fn grow_input_capacity(&mut self, requested: usize) {
        let current = self.config.max_inputs_capacity;
        if requested <= current {
            return;
        }
        let mut candidate = self.config.clone();
        let amortized = current.saturating_mul(2).max(requested);
        for capacity in [amortized, requested] {
            candidate.max_inputs_capacity = capacity;
            if validate_input_capacity(capacity, &self.limits).is_ok()
                && check_vram(&candidate).is_ok()
            {
                let old_arena_size = self.plan.uniform_capacity();
                self.plan.set_config(PlanConfig::from_compositor(
                    &candidate,
                    self.limits.min_uniform_buffer_offset_alignment,
                ));
                let new_arena_size = self.plan.uniform_capacity();
                if new_arena_size != old_arena_size {
                    self.resources.arena =
                        UniformBuffers::new(&self.device, &self.pipelines, new_arena_size as u64);
                }
                self.config = candidate;
                break;
            }
        }
    }

    fn retire_missing_inputs(&mut self, snapshot: &StudioSnapshot) {
        self.retired_inputs.extend(
            self.resources
                .inputs
                .entries()
                .filter(|(_, entry)| {
                    !quad_requested(snapshot, entry.id)
                        && !snapshot
                            .inputs
                            .iter()
                            .take(self.config.max_inputs_capacity)
                            .any(|record| record.id == entry.id)
                })
                .map(|(_, entry)| entry.id),
        );
        while let Some(id) = self.retired_inputs.pop() {
            self.retire_input(id);
        }
    }

    fn upload_staged(&mut self, deadline: u64, snapshot: &StudioSnapshot) -> u32 {
        let canvas = [self.config.width, self.config.height];
        let thumb = [self.config.thumbnail_width, self.config.thumbnail_height];
        let mut uploaded = 0;
        for (&id, queue) in &mut self.staged {
            let quad = quad_requested(snapshot, id);
            if !quad
                && !snapshot
                    .inputs
                    .iter()
                    .take(self.config.max_inputs_capacity)
                    .any(|record| record.id == id)
            {
                continue;
            }
            let Some(chosen) = newest_ready_frame(queue, deadline) else {
                continue;
            };
            let frame = queue.remove(chosen).expect("selected frame is queued");
            queue.retain_mut(|pending| {
                if pending.pts_ns > deadline {
                    return true;
                }
                self.spare_buffers
                    .extend(std::mem::take(&mut pending.planes));
                false
            });
            if self
                .resources
                .inputs
                .handle(id)
                .and_then(|handle| self.resources.inputs.entry(handle))
                .and_then(|entry| entry.last_frame_pts)
                .is_some_and(|pts| frame.pts_ns < pts)
            {
                self.spare_buffers.extend(frame.planes);
                continue;
            }
            // Quad frames use the uploaded plane for UI and a same-size normalization
            // target for MultiView. Their unused rack textures need only a single texel.
            let (canvas, thumb) = if quad {
                ([1, 1], [1, 1])
            } else {
                (canvas, thumb)
            };
            let (handle, created) = self
                .resources
                .inputs
                .ensure(&self.device, id, canvas, thumb);
            if created {
                self.surfaces_dirty = true;
            }
            self.resources.inputs.ensure_planes(
                &self.device,
                handle,
                frame.color.format,
                frame.width,
                frame.height,
            );
            if let Some(entry) = self.resources.inputs.entry_mut(handle)
                && let Some(slab) = &entry.planes
            {
                for (index, plane_tex) in slab.planes.iter().enumerate() {
                    let Some(layout) =
                        frame
                            .color
                            .format
                            .plane_layout(index, frame.width, frame.height)
                    else {
                        continue;
                    };
                    self.queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &plane_tex.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &frame.planes[index],
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(layout.padded_row_bytes() as u32),
                            rows_per_image: Some(layout.rows),
                        },
                        plane_tex.extent(),
                    );
                }
                entry.last_frame_pts = Some(frame.pts_ns);
                entry.normalized = None;
                entry.resident = ResidentSource::Frames {
                    width: frame.width,
                    height: frame.height,
                    color: frame.color,
                };
                uploaded += 1;
            }
            self.spare_buffers.extend(frame.planes);
        }
        self.spare_buffers.retain(|b| b.capacity() > 0);
        self.spare_buffers.truncate(64);
        uploaded
    }

    fn reconcile(&mut self, snapshot: &StudioSnapshot) {
        let canvas = [self.config.width, self.config.height];
        let thumb = [self.config.thumbnail_width, self.config.thumbnail_height];
        for record in snapshot.inputs.iter().take(self.config.max_inputs_capacity) {
            let (handle, created) =
                self.resources
                    .inputs
                    .ensure(&self.device, record.id, canvas, thumb);
            if created {
                self.surfaces_dirty = true;
            }
            let Some(entry) = self.resources.inputs.entry_mut(handle) else {
                continue;
            };
            let resident = entry.resident;
            // Title, replay and browser sources produce display-ready RGBA. Share the
            // native view without another resolve, allocation, or GPU readback.
            let plane = entry
                .planes
                .as_ref()
                .filter(|slab| {
                    matches!(
                        record.kind(),
                        openmix_core::InputKind::Title
                            | openmix_core::InputKind::Replay
                            | openmix_core::InputKind::WebBrowser
                    ) && slab.key.0 == crate::CompositorPixelFormat::Rgba8
                })
                .and_then(|slab| slab.planes.first())
                .map(|texture| texture.id);
            if entry.display_plane_id != plane {
                entry.display_plane_id = plane;
                self.surfaces_dirty = true;
            }
            self.resources.inputs.ensure_norm(
                &self.device,
                handle,
                norm_extent(&record.source, resident, canvas),
            );
        }
        for channel in openmix_core::ReplayChannel::ALL {
            let id = channel.quad_surface_id();
            if !quad_requested(snapshot, id) {
                continue;
            }
            if let Some(handle) = self.resources.inputs.handle(id)
                && let Some(entry) = self.resources.inputs.entry_mut(handle)
            {
                let display = entry
                    .planes
                    .as_ref()
                    .and_then(|slab| slab.planes.first())
                    .map(|plane| plane.id);
                if entry.display_plane_id != display {
                    entry.display_plane_id = display;
                    self.surfaces_dirty = true;
                }
                if let ResidentSource::Frames { width, height, .. } = entry.resident {
                    self.resources
                        .inputs
                        .ensure_norm(&self.device, handle, Some([width, height]));
                }
            }
        }
        for (handle, entry) in self.resources.inputs.entries() {
            self.plan.set_residency(
                entry.id,
                InputResidency {
                    handle,
                    source: entry.resident,
                },
            );
        }
    }

    fn ensure_bind_groups(&mut self) {
        if self.bind_groups.len() > MAX_CACHED_BIND_GROUPS {
            self.bind_groups.clear();
        }
        for draw in self.plan.draws() {
            let texs = draw.textures.map(|t| self.resources.tex(t));
            let key = texs.map(|t| t.id);
            self.bind_groups.entry(key).or_insert_with(|| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("openmix.texture_group"),
                    layout: &self.pipelines.texture_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&texs[0].view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&texs[1].view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::TextureView(&texs[2].view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::Sampler(
                                &self.pipelines.sampler_linear,
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: wgpu::BindingResource::Sampler(
                                &self.pipelines.sampler_nearest,
                            ),
                        },
                    ],
                })
            });
        }
    }

    fn encode_passes(&mut self, encoder: &mut wgpu::CommandEncoder, arena_index: usize) {
        let draws = self.plan.draws();
        for pass in self.plan.passes() {
            let pass_draws = &draws[pass.draws[0] as usize..pass.draws[1] as usize];
            if let TargetRef::Norm(handle) = pass.target
                && let [draw] = pass_draws
                && let Some(entry) = self.resources.inputs.entry_mut(handle)
            {
                let offset = draw.uniform_offset as usize;
                let data =
                    &self.plan.uniform_bytes()[offset..offset + size_of::<NormalizeUniforms>()];
                let params: NormalizeUniforms = bytemuck::pod_read_unaligned(data);
                // Re-entry depends on a texture produced during this tick.
                if params.mode[0] != source_mode::LINEAR_PREMUL && entry.normalized == Some(params)
                {
                    continue;
                }
                entry.normalized = Some(params);
            }
            let Some(target) = self.resources.target(pass.target) else {
                continue;
            };
            let mut rp = begin_pass(
                encoder,
                &target.view,
                pass.clear,
                pass.target == TargetRef::VerticalOverlay,
            );
            for draw in pass_draws {
                let key = draw.textures.map(|t| self.resources.tex(t).id);
                let Some(group) = self.bind_groups.get(&key) else {
                    continue;
                };
                rp.set_pipeline(self.pipelines.get(draw.pipeline));
                rp.set_bind_group(
                    0,
                    &self.resources.arena.groups[arena_index][uniform_class(draw.pipeline)],
                    &[draw.uniform_offset],
                );
                rp.set_bind_group(1, group, &[]);
                let (tw, th) = (target.width as f32, target.height as f32);
                match draw.viewport {
                    Some([x, y, w, h]) => {
                        let x0 = x.clamp(0.0, tw);
                        let y0 = y.clamp(0.0, th);
                        let w = w.min(tw - x0).max(0.0);
                        let h = h.min(th - y0).max(0.0);
                        if w < 1.0 || h < 1.0 {
                            continue;
                        }
                        rp.set_viewport(x0, y0, w, h, 0.0, 1.0);
                    }
                    None => rp.set_viewport(0.0, 0.0, tw, th, 0.0, 1.0),
                }
                match draw.scissor {
                    Some([x, y, w, h]) => {
                        let x = x.min(target.width);
                        let y = y.min(target.height);
                        let w = w.min(target.width - x);
                        let h = h.min(target.height - y);
                        if w == 0 || h == 0 {
                            continue;
                        }
                        rp.set_scissor_rect(x, y, w, h);
                    }
                    None => rp.set_scissor_rect(0, 0, target.width, target.height),
                }
                if draw.pipeline == crate::plan::PipelineKind::Hud {
                    let end = draw.instances[1].min(HUD_CAPACITY as u32);
                    if draw.instances[0] >= end {
                        continue;
                    }
                    rp.set_vertex_buffer(0, self.resources.hud_buffer.slice(..));
                    rp.draw(0..draw.vertex_count, draw.instances[0]..end);
                } else {
                    rp.draw(0..draw.vertex_count, 0..1);
                }
            }
        }
    }

    fn reconcile_fullscreen(&mut self, snapshot: &StudioSnapshot) {
        for (index, input) in fullscreen_inputs(&snapshot.outputs.fullscreen) {
            let surface = &mut self.resources.fullscreen[usize::from(index - 1)];
            if surface.is_some() != input.is_some() {
                *surface = input.map(|_| {
                    GpuTexture::output(
                        &self.device,
                        "openmix.fullscreen",
                        self.config.width,
                        self.config.height,
                    )
                });
                self.surfaces_dirty = true;
            }
        }
    }

    fn rebuild_surfaces(&mut self) {
        let mut handles = Vec::new();
        for mix in MixId::ALL {
            for (target, slot) in [
                (SurfaceTarget::Program(mix), OutputSlot::program(mix)),
                (SurfaceTarget::Preview(mix), OutputSlot::preview(mix)),
            ] {
                if let Some(ring) = &self.resources.rings[slot.index()] {
                    handles.push(stable_handle(target, ring.generation, &ring.stable));
                }
            }
        }
        if let Some(ring) = &self.resources.rings[OutputSlot::VerticalProgram.index()] {
            handles.push(stable_handle(
                SurfaceTarget::VerticalProgram,
                ring.generation,
                &ring.stable,
            ));
        }
        if let Some(ring) = &self.resources.rings[OutputSlot::Multiview.index()] {
            handles.push(stable_handle(
                SurfaceTarget::Multiview,
                ring.generation,
                &ring.stable,
            ));
        }
        for index in [1, 2] {
            if let Some(texture) = self.resources.fullscreen(index) {
                handles.push(stable_handle(
                    SurfaceTarget::Fullscreen(index),
                    texture.id,
                    texture,
                ));
            }
        }
        for (_, entry) in self.resources.inputs.entries() {
            handles.push(stable_handle(
                SurfaceTarget::InputThumbnail(entry.id),
                entry.generation,
                &entry.thumb_stable,
            ));
            if let Some(id) = entry.display_plane_id
                && let Some(plane) = entry.planes.as_ref().and_then(|p| p.planes.first())
            {
                handles.push(stable_handle(SurfaceTarget::Input(entry.id), id, plane));
            }
        }
        self.surfaces = Arc::from(handles);
        self.surfaces_dirty = false;
    }

    /// Most recently completed output bundle (`None` before the first completed tick).
    /// Holding the returned views pins their ring slots against reuse.
    #[must_use]
    pub fn outputs(&self) -> Option<CompositorOutputs> {
        let completed = self.completed_submission.load(Ordering::Acquire);
        let program = self.resources.rings[OutputSlot::ProgramMain.index()]
            .as_ref()?
            .completed(completed)
            .max_by_key(|slot| slot.tick_id)?;
        let tick_id = program.tick_id;
        let view = |slot: OutputSlot| -> Option<OutputView> {
            let ring = self.resources.rings[slot.index()].as_ref()?;
            let tex = &ring
                .completed(completed)
                .find(|slot| slot.tick_id == tick_id)?
                .tex;
            Some(OutputView {
                view: Arc::clone(&tex.view),
                format: tex.format,
                width: tex.width,
                height: tex.height,
                generation: ring.generation,
            })
        };
        Some(CompositorOutputs {
            tick_id,
            vertical_program_view: view(OutputSlot::VerticalProgram),
            program_view: view(OutputSlot::ProgramMain)?,
            preview_view: view(OutputSlot::PreviewMain)?,
            multiview_view: view(OutputSlot::Multiview)?,
            aux_views: [0_u8, 1, 2].map(|i| view(OutputSlot::AuxProgram(i))),
        })
    }

    /// Harvests the next completed readback frame (non-blocking `Poll`).
    pub fn try_pop_readback(&mut self) -> Option<ReadbackFrame> {
        let readback = self.readback.as_mut()?;
        if let Some(frame) = readback.pop() {
            return Some(frame);
        }
        let _ = self.device.poll(wgpu::PollType::Poll);
        readback.harvest();
        readback.pop()
    }

    /// Number of readback slots currently in flight.
    #[must_use]
    pub fn readback_in_flight(&self) -> usize {
        self.readback.as_ref().map_or(0, ReadbackRing::pending)
    }

    /// Reconfigures the production canvas, bumping every `SharedTextureHandle` generation.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), CompositorError> {
        validate_resolution(width, height)?;
        validate_readback(self.config.readback_format, width, height)?;
        let max_dim = self.limits.max_texture_dimension_2d;
        if width.max(height) > max_dim {
            return Err(CompositorError::UnsupportedResolution {
                width,
                height,
                max_dim,
            });
        }
        let mut config = self.config.clone();
        config.width = width;
        config.height = height;
        check_vram(&config)?;
        self.config = config;
        self.generation += 1;
        self.plan.set_config(PlanConfig::from_compositor(
            &self.config,
            self.limits.min_uniform_buffer_offset_alignment,
        ));
        let old_inputs = std::mem::take(&mut self.resources.inputs);
        self.resources = Self::create_resources(
            &self.device,
            &self.queue,
            &self.pipelines,
            &self.config,
            &self.plan,
            self.generation,
        );
        self.resources.inputs = old_inputs;
        self.resources
            .inputs
            .resize_canvases(&self.device, [width, height]);
        self.bind_groups.clear();
        self.readback = make_readback(&self.device, &self.config);
        self.surfaces_dirty = true;
        self.rebuild_surfaces();
        Ok(())
    }

    /// Replace only the vertical render targets, retaining primary rings and uploads.
    pub fn set_dual_canvas(&mut self, extent: Option<(u32, u32)>) -> Result<(), CompositorError> {
        if self.config.dual_canvas == extent {
            return Ok(());
        }
        let mut config = self.config.clone();
        config.dual_canvas = extent;
        check_vram(&config)?;
        if let Some((width, height)) = extent {
            let max_dim = self.limits.max_texture_dimension_2d;
            if width.max(height) > max_dim {
                return Err(CompositorError::UnsupportedResolution {
                    width,
                    height,
                    max_dim,
                });
            }
        }
        self.config = config;
        self.generation += 1;
        self.resources.vertical = vertical_targets(&self.device, extent);
        if self.config.external_route == openmix_core::OutputRoutingSource::VerticalProgram {
            self.resources.nv12 = nv12_targets(&self.device, &self.config);
            self.readback = make_readback(&self.device, &self.config);
        }
        let slot = OutputSlot::VerticalProgram;
        self.resources.rings[slot.index()] =
            extent.map(|(w, h)| OutputRing::new(&self.device, slot, w, h, self.generation));
        self.bind_groups.clear();
        self.surfaces_dirty = true;
        Ok(())
    }

    /// Updates multiview layout, routing overrides, and HUD flags.
    pub fn set_multiview_config(&mut self, multiview: MultiviewConfig) {
        self.config.multiview = multiview;
        self.plan.set_config(PlanConfig::from_compositor(
            &self.config,
            self.limits.min_uniform_buffer_offset_alignment,
        ));
    }

    #[must_use]
    pub fn device(&self) -> &Arc<wgpu::Device> {
        &self.device
    }

    #[must_use]
    pub fn queue(&self) -> &Arc<wgpu::Queue> {
        &self.queue
    }

    #[must_use]
    pub fn config(&self) -> &CompositorConfig {
        &self.config
    }

    /// Adapter identity for headless contexts.
    #[must_use]
    pub fn adapter(&self) -> Option<&AdapterSummary> {
        self.adapter.as_ref()
    }

    /// Planner of the last tick (diagnostics).
    #[must_use]
    pub fn plan(&self) -> &CompositorPlan {
        &self.plan
    }

    /// Drains uncaptured `wgpu` validation errors (headless contexts only).
    #[must_use]
    pub fn take_gpu_errors(&self) -> Vec<String> {
        self.gpu_errors
            .lock()
            .map_or_else(|_| Vec::new(), |mut list| std::mem::take(&mut *list))
    }

    /// Diagnostic blocking copy of a stable display surface as tightly packed sRGB RGBA8.
    ///
    /// Never used on the render path; intended for tests, snapshots, and tooling.
    #[must_use]
    pub fn read_surface_blocking(&self, target: SurfaceTarget) -> Option<Vec<u8>> {
        let tex = match target {
            SurfaceTarget::Program(mix) => {
                &self.resources.rings[OutputSlot::program(mix).index()]
                    .as_ref()?
                    .stable
            }
            SurfaceTarget::Preview(mix) => {
                &self.resources.rings[OutputSlot::preview(mix).index()]
                    .as_ref()?
                    .stable
            }
            SurfaceTarget::VerticalProgram => {
                &self.resources.rings[OutputSlot::VerticalProgram.index()]
                    .as_ref()?
                    .stable
            }
            SurfaceTarget::Multiview => {
                &self.resources.rings[OutputSlot::Multiview.index()]
                    .as_ref()?
                    .stable
            }
            SurfaceTarget::Fullscreen(index) => self.resources.fullscreen(index)?,
            SurfaceTarget::Input(id) => {
                let entry = self
                    .resources
                    .inputs
                    .entry(self.resources.inputs.handle(id)?)?;
                entry.display_plane_id?;
                entry.planes.as_ref()?.planes.first()?
            }
            SurfaceTarget::InputThumbnail(id) => {
                let entry = self
                    .resources
                    .inputs
                    .entry(self.resources.inputs.handle(id)?)?;
                &entry.thumb_stable
            }
        };
        let pitch = padded_row_bytes(4 * tex.width as usize);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("openmix.debug_readback"),
            size: (pitch * tex.height as usize) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("openmix.debug_readback"),
            });
        encoder.copy_texture_to_buffer(
            tex.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch as u32),
                    rows_per_image: Some(tex.height),
                },
            },
            tex.extent(),
        );
        self.queue.submit(Some(encoder.finish()));
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        buffer.map_async(wgpu::MapMode::Read, .., move |r| {
            flag.store(r.is_ok(), Ordering::Release);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .ok()?;
        if !done.load(Ordering::Acquire) {
            return None;
        }
        let view = buffer.get_mapped_range(..).ok()?;
        let row = 4 * tex.width as usize;
        let mut out = Vec::with_capacity(row * tex.height as usize);
        for y in 0..tex.height as usize {
            out.extend_from_slice(&view[y * pitch..y * pitch + row]);
        }
        drop(view);
        buffer.unmap();
        Some(out)
    }

    /// Blocks until all submitted GPU work completes (diagnostics / shutdown).
    pub fn wait_idle(&self) {
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
    }
}

impl UiTextureShare for CompositorContext {
    fn surface_handles(&self) -> Arc<[SharedTextureHandle]> {
        Arc::clone(&self.surfaces)
    }
}

fn stable_handle(target: SurfaceTarget, generation: u64, tex: &GpuTexture) -> SharedTextureHandle {
    SharedTextureHandle {
        target,
        generation,
        width: tex.width,
        height: tex.height,
        view: Arc::clone(&tex.view),
    }
}

fn begin_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear: [f32; 4],
    load: bool,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("openmix.pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: if load {
                    wgpu::LoadOp::Load
                } else {
                    wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(clear[0]),
                        g: f64::from(clear[1]),
                        b: f64::from(clear[2]),
                        a: f64::from(clear[3]),
                    })
                },
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn write_full(queue: &wgpu::Queue, tex: &GpuTexture, data: &[u8], row_bytes: usize) {
    let pitch = padded_row_bytes(row_bytes);
    let mut padded = vec![0_u8; pitch * tex.height as usize];
    for (y, chunk) in data.chunks(row_bytes).enumerate().take(tex.height as usize) {
        padded[y * pitch..y * pitch + chunk.len()].copy_from_slice(chunk);
    }
    queue.write_texture(
        tex.texture.as_image_copy(),
        &padded,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(pitch as u32),
            rows_per_image: Some(tex.height),
        },
        tex.extent(),
    );
}

fn validate_resolution(width: u32, height: u32) -> Result<(), CompositorError> {
    if CompositorConfig::WIDTH_RANGE.contains(&width)
        && CompositorConfig::HEIGHT_RANGE.contains(&height)
    {
        Ok(())
    } else {
        Err(CompositorError::UnsupportedResolution {
            width,
            height,
            max_dim: (*CompositorConfig::WIDTH_RANGE.end())
                .max(*CompositorConfig::HEIGHT_RANGE.end()),
        })
    }
}

fn validate_input_capacity(capacity: usize, limits: &wgpu::Limits) -> Result<(), CompositorError> {
    let bytes = CompositorPlan::required_uniform_capacity(
        capacity,
        limits.min_uniform_buffer_offset_alignment,
    );
    if capacity > usize::from(u16::MAX) - 3
        || bytes as u64 > limits.max_buffer_size.min(u64::from(u32::MAX))
    {
        return Err(CompositorError::UnsupportedInputCapacity { capacity });
    }
    Ok(())
}

fn validate_readback(
    format: Option<ReadbackFormat>,
    width: u32,
    height: u32,
) -> Result<(), CompositorError> {
    if format == Some(ReadbackFormat::Nv12)
        && (!width.is_multiple_of(2) || !height.is_multiple_of(2))
    {
        return Err(CompositorError::OddNv12Resolution { width, height });
    }
    Ok(())
}

/// Estimated device-local footprint for a configuration (full input capacity).
#[must_use]
pub fn estimate_vram_bytes(config: &CompositorConfig) -> u64 {
    let px = u64::from(config.width) * u64::from(config.height);
    let thumb = u64::from(config.thumbnail_width) * u64::from(config.thumbnail_height);
    // Per input: linear canvas + linear norm (8 B/px each) + plane upper bound (4 B/px)
    // + thumbnail work/stable (4 B/px each).
    let per_input = (px * (8 + 8 + 4)).saturating_add(thumb.saturating_mul(8));
    let aux = config.enable_aux_mixes.iter().filter(|&&e| e).count() as u64;
    let buses = (1 + aux) * 2 * px * 8 + px * 8;
    // Rings (3 slots + stable) for program/preview/multiview/external and aux pairs.
    let rings = (4 + 2 * aux) * 4 * px * 4;
    let readback = config.readback_format.map_or(0, |format| {
        let Some((w, h)) = config.readback_extent() else {
            return 0;
        };
        let px = u64::from(w) * u64::from(h);
        ReadbackRing::buffer_size(format, w, h) * 4
            + if format == ReadbackFormat::Nv12 {
                px + px / 2
            } else {
                0
            }
    });
    per_input
        .saturating_mul(config.max_inputs_capacity as u64)
        .saturating_add(buses + rings + readback)
        .saturating_add(
            config
                .dual_canvas
                .map_or(0, |(w, h)| u64::from(w) * u64::from(h) * 48),
        )
}

fn make_readback(device: &wgpu::Device, config: &CompositorConfig) -> Option<ReadbackRing> {
    let (width, height) = config.readback_extent()?;
    Some(ReadbackRing::new(
        device,
        config.readback_format?,
        width,
        height,
        config.frame_rate,
        config.external_route,
    ))
}

fn nv12_targets(
    device: &wgpu::Device,
    config: &CompositorConfig,
) -> Option<(GpuTexture, GpuTexture)> {
    let (w, h) = config.readback_extent()?;
    (config.readback_format == Some(ReadbackFormat::Nv12)).then(|| {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
        (
            GpuTexture::new(
                device,
                "openmix.nv12_luma",
                w,
                h,
                wgpu::TextureFormat::R8Unorm,
                usage,
            ),
            GpuTexture::new(
                device,
                "openmix.nv12_chroma",
                (w / 2).max(1),
                (h / 2).max(1),
                wgpu::TextureFormat::Rg8Unorm,
                usage,
            ),
        )
    })
}

fn vertical_targets(device: &wgpu::Device, extent: Option<(u32, u32)>) -> Option<[GpuTexture; 4]> {
    extent
        .map(|(w, h)| std::array::from_fn(|_| GpuTexture::linear(device, "openmix.vertical", w, h)))
}

fn check_vram(config: &CompositorConfig) -> Result<(), CompositorError> {
    if let Some((width, height)) = config.dual_canvas {
        validate_resolution(height, width)?;
        validate_readback(Some(ReadbackFormat::Nv12), width, height)?;
    }
    if let Some(cap) = config.max_vram_bytes {
        let required = estimate_vram_bytes(config);
        if required > cap {
            return Err(CompositorError::VramBudgetExceeded {
                required_bytes: required,
                cap_bytes: cap,
            });
        }
    }
    Ok(())
}

fn adapter_matches(selector: &AdapterSelector, info: &wgpu::AdapterInfo) -> bool {
    match selector {
        AdapterSelector::Auto | AdapterSelector::SoftwareFallback => true,
        AdapterSelector::SubstringName(needle) => {
            info.name.to_lowercase().contains(&needle.to_lowercase())
        }
        AdapterSelector::VendorDevice {
            vendor_id,
            device_id,
        } => info.vendor == *vendor_id && info.device == *device_id,
    }
}

fn rank_device_type(device_type: wgpu::DeviceType, software: bool) -> u8 {
    let rank = match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        wgpu::DeviceType::Other => 4,
    };
    if software && rank <= 3 {
        3 - rank
    } else {
        rank
    }
}

fn backend_rank(backend: wgpu::Backend) -> u8 {
    match backend {
        wgpu::Backend::Dx12 | wgpu::Backend::Metal => 0,
        wgpu::Backend::Vulkan => 1,
        _ => 2,
    }
}
