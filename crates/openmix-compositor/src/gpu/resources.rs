//! GPU resource ownership: `InputTexturePool` slabs, bus canvases, 3-slot `OutputRing`s,
//! and stable UI display textures.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openmix_core::InputId;

use crate::format::{CompositorPixelFormat, PlaneTexFormat};
use crate::gpu::pipelines::{LINEAR_FORMAT, OUTPUT_FORMAT};
use crate::plan::{OutputSlot, ResidentSource};
use crate::uniforms::NormalizeUniforms;

static NEXT_TEXTURE_ID: AtomicU64 = AtomicU64::new(1);

/// A texture with a shareable view and a process-unique identity for bind-group caching.
#[derive(Debug)]
pub struct GpuTexture {
    pub texture: wgpu::Texture,
    pub view: Arc<wgpu::TextureView>,
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
}

impl GpuTexture {
    /// Allocates a 2D single-mip texture.
    pub fn new(
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
        Self {
            texture,
            view,
            id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed),
            width: width.max(1),
            height: height.max(1),
            format,
        }
    }

    /// Linear working surface (render target + sampled).
    pub fn linear(device: &wgpu::Device, label: &str, width: u32, height: u32) -> Self {
        Self::new(
            device,
            label,
            width,
            height,
            LINEAR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        )
    }

    /// sRGB-encoded output render target (copy source for stable views / readback).
    pub fn output(device: &wgpu::Device, label: &str, width: u32, height: u32) -> Self {
        Self::new(
            device,
            label,
            width,
            height,
            OUTPUT_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        )
    }

    /// Stable display texture: sampled + copy destination, never a render attachment.
    pub fn stable(device: &wgpu::Device, label: &str, width: u32, height: u32) -> Self {
        Self::new(
            device,
            label,
            width,
            height,
            OUTPUT_FORMAT,
            wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
        )
    }

    /// Full-texture copy extent.
    pub fn extent(&self) -> wgpu::Extent3d {
        wgpu::Extent3d {
            width: self.width,
            height: self.height,
            depth_or_array_layers: 1,
        }
    }
}

/// Uploaded producer planes keyed by `(format, width, height)`.
#[derive(Debug)]
pub struct PlaneSlab {
    pub key: (CompositorPixelFormat, u32, u32),
    pub planes: Vec<GpuTexture>,
}

impl PlaneSlab {
    pub fn new(
        device: &wgpu::Device,
        format: CompositorPixelFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let planes = (0..format.plane_count())
            .filter_map(|i| format.plane_layout(i, width, height))
            .map(|layout| {
                let tex_format = match layout.gpu_format {
                    PlaneTexFormat::R8 => wgpu::TextureFormat::R8Unorm,
                    other => other.wgpu(),
                };
                GpuTexture::new(
                    device,
                    "openmix.input_plane",
                    layout.tex_width,
                    layout.rows,
                    tex_format,
                    wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_DST
                        | wgpu::TextureUsages::COPY_SRC,
                )
            })
            .collect();
        Self {
            key: (format, width, height),
            planes,
        }
    }
}

/// Per-input GPU state.
#[derive(Debug)]
pub struct PoolEntry {
    pub id: InputId,
    pub planes: Option<PlaneSlab>,
    pub display_plane_id: Option<u64>,
    pub norm: Option<GpuTexture>,
    pub canvas: GpuTexture,
    pub thumb_work: GpuTexture,
    pub thumb_stable: GpuTexture,
    pub resident: ResidentSource,
    pub last_frame_pts: Option<u64>,
    pub generation: u64,
    /// Last encoded normalization parameters. A new upload or allocation invalidates them.
    pub normalized: Option<NormalizeUniforms>,
}

/// Canvas + thumbnail set retained for zero-clear recycling.
#[derive(Debug)]
struct CanvasSet {
    canvas: GpuTexture,
    thumb_work: GpuTexture,
    thumb_stable: Option<GpuTexture>,
}

/// `InputId` -> pooled slab map with free-list recycling.
#[derive(Debug, Default)]
pub struct InputTexturePool {
    entries: Vec<Option<PoolEntry>>,
    by_id: HashMap<InputId, u32>,
    free_handles: Vec<u32>,
    free_planes: Vec<(u64, PlaneSlab)>,
    free_norms: Vec<(u64, GpuTexture)>,
    free_canvases: Vec<(u64, CanvasSet)>,
    generation: u64,
    last_submission: u64,
    completed_submission: u64,
}

impl InputTexturePool {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            by_id: HashMap::with_capacity(capacity * 2),
            ..Self::default()
        }
    }

    /// Resource reuse follows the same queue-completion watermark as output slots.
    pub fn update_submissions(&mut self, last: u64, completed: u64) {
        self.last_submission = last;
        self.completed_submission = completed;
    }

    pub fn handle(&self, id: InputId) -> Option<u32> {
        self.by_id.get(&id).copied()
    }

    pub fn entry(&self, handle: u32) -> Option<&PoolEntry> {
        self.entries.get(handle as usize).and_then(Option::as_ref)
    }

    pub fn entry_mut(&mut self, handle: u32) -> Option<&mut PoolEntry> {
        self.entries
            .get_mut(handle as usize)
            .and_then(Option::as_mut)
    }

    pub fn entries(&self) -> impl Iterator<Item = (u32, &PoolEntry)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.as_ref().map(|e| (i as u32, e)))
    }

    pub fn resize_canvases(&mut self, device: &wgpu::Device, [width, height]: [u32; 2]) {
        self.free_canvases.clear();
        for entry in self.entries.iter_mut().flatten() {
            entry.canvas = GpuTexture::linear(device, "openmix.input_canvas", width, height);
            self.generation += 1;
            entry.generation = self.generation;
            entry.thumb_stable = GpuTexture::stable(
                device,
                "openmix.thumb_stable",
                entry.thumb_work.width,
                entry.thumb_work.height,
            );
        }
    }

    /// Returns the entry handle for `id`, creating (or recycling) its canvas set.
    pub fn ensure(
        &mut self,
        device: &wgpu::Device,
        id: InputId,
        canvas: [u32; 2],
        thumb: [u32; 2],
    ) -> (u32, bool) {
        if let Some(handle) = self.handle(id) {
            return (handle, false);
        }
        let set = self
            .free_canvases
            .iter()
            .position(|(serial, s)| {
                *serial <= self.completed_submission
                    && s.canvas.width == canvas[0]
                    && s.canvas.height == canvas[1]
                    && s.thumb_work.width == thumb[0]
                    && s.thumb_work.height == thumb[1]
            })
            .map_or_else(
                || CanvasSet {
                    canvas: GpuTexture::linear(
                        device,
                        "openmix.input_canvas",
                        canvas[0],
                        canvas[1],
                    ),
                    thumb_work: GpuTexture::output(
                        device,
                        "openmix.thumb_work",
                        thumb[0],
                        thumb[1],
                    ),
                    thumb_stable: None,
                },
                |i| self.free_canvases.swap_remove(i).1,
            );
        self.generation += 1;
        let entry = PoolEntry {
            id,
            planes: None,
            display_plane_id: None,
            norm: None,
            canvas: set.canvas,
            thumb_work: set.thumb_work,
            thumb_stable: set.thumb_stable.unwrap_or_else(|| {
                GpuTexture::stable(device, "openmix.thumb_stable", thumb[0], thumb[1])
            }),
            resident: ResidentSource::Empty,
            last_frame_pts: None,
            generation: self.generation,
            normalized: None,
        };
        let handle = if let Some(handle) = self.free_handles.pop() {
            self.entries[handle as usize] = Some(entry);
            handle
        } else {
            self.entries.push(Some(entry));
            (self.entries.len() - 1) as u32
        };
        self.by_id.insert(id, handle);
        (handle, true)
    }

    /// Ensures the entry's norm surface matches `extent` (or is dropped for `None`).
    pub fn ensure_norm(&mut self, device: &wgpu::Device, handle: u32, extent: Option<[u32; 2]>) {
        let Some(entry) = self
            .entries
            .get_mut(handle as usize)
            .and_then(Option::as_mut)
        else {
            return;
        };
        let current = entry.norm.as_ref().map(|n| [n.width, n.height]);
        if current == extent {
            return;
        }
        entry.normalized = None;
        if let Some(old) = entry.norm.take() {
            self.free_norms.push((self.last_submission, old));
        }
        if let Some([w, h]) = extent {
            let recycled = self
                .free_norms
                .iter()
                .position(|(serial, n)| {
                    *serial <= self.completed_submission && n.width == w && n.height == h
                })
                .map(|i| self.free_norms.swap_remove(i).1);
            entry.norm = Some(
                recycled.unwrap_or_else(|| GpuTexture::linear(device, "openmix.input_norm", w, h)),
            );
        }
        while self.free_norms.len() > 16 {
            self.free_norms.remove(0);
        }
    }

    /// Ensures the entry's plane slab matches the frame geometry.
    pub fn ensure_planes(
        &mut self,
        device: &wgpu::Device,
        handle: u32,
        format: CompositorPixelFormat,
        width: u32,
        height: u32,
    ) {
        let Some(entry) = self
            .entries
            .get_mut(handle as usize)
            .and_then(Option::as_mut)
        else {
            return;
        };
        let key = (format, width, height);
        if entry.planes.as_ref().is_some_and(|s| s.key == key) {
            return;
        }
        if let Some(old) = entry.planes.take() {
            self.free_planes.push((self.last_submission, old));
        }
        let slab = self
            .free_planes
            .iter()
            .position(|(serial, slab)| {
                // An editor may still be sampling a retired title plane.
                *serial <= self.completed_submission
                    && slab.key == key
                    && slab.planes.iter().all(|p| Arc::strong_count(&p.view) == 1)
            })
            .map_or_else(
                || PlaneSlab::new(device, format, width, height),
                |i| self.free_planes.swap_remove(i).1,
            );
        entry.planes = Some(slab);
        while self.free_planes.len() > 16 {
            self.free_planes.remove(0);
        }
    }

    /// Retires an input: its textures return to the free lists and are cleared on reuse.
    pub fn remove(&mut self, id: InputId) -> bool {
        let Some(handle) = self.by_id.remove(&id) else {
            return false;
        };
        if let Some(entry) = self.entries[handle as usize].take() {
            if let Some(planes) = entry.planes {
                self.free_planes.push((self.last_submission, planes));
            }
            if let Some(norm) = entry.norm {
                self.free_norms.push((self.last_submission, norm));
            }
            self.free_canvases.push((
                self.last_submission,
                CanvasSet {
                    canvas: entry.canvas,
                    thumb_work: entry.thumb_work,
                    thumb_stable: (Arc::strong_count(&entry.thumb_stable.view) == 1)
                        .then_some(entry.thumb_stable),
                },
            ));
            if self.free_norms.len() > 16 {
                self.free_norms.swap_remove(0);
            }
            if self.free_planes.len() > 16 {
                self.free_planes.swap_remove(0);
            }
        }
        self.free_handles.push(handle);
        true
    }
}

/// One `OutputRing` slot.
#[derive(Debug)]
pub struct RingSlot {
    pub tex: GpuTexture,
    pub tick_id: u64,
    pub submission: Option<u64>,
}

impl RingSlot {
    /// Pinned while any consumer holds a clone of the slot view.
    pub fn pinned(&self) -> bool {
        Arc::strong_count(&self.tex.view) > 1
    }
}

/// 3-slot output ring with a stable display copy.
#[derive(Debug)]
pub struct OutputRing {
    pub slots: [RingSlot; 3],
    pub published: Option<usize>,
    pub write: Option<usize>,
    pub stable: GpuTexture,
    pub generation: u64,
}

impl OutputRing {
    pub fn new(
        device: &wgpu::Device,
        slot: OutputSlot,
        width: u32,
        height: u32,
        generation: u64,
    ) -> Self {
        let label = match slot {
            OutputSlot::VerticalProgram => "openmix.ring.vertical",
            OutputSlot::ProgramMain => "openmix.ring.program",
            OutputSlot::PreviewMain => "openmix.ring.preview",
            OutputSlot::Multiview => "openmix.ring.multiview",
            OutputSlot::External => "openmix.ring.external",
            OutputSlot::AuxProgram(_) => "openmix.ring.aux_program",
            OutputSlot::AuxPreview(_) => "openmix.ring.aux_preview",
        };
        let make = || RingSlot {
            tex: GpuTexture::output(device, label, width, height),
            tick_id: 0,
            submission: None,
        };
        Self {
            slots: [make(), make(), make()],
            published: None,
            write: None,
            stable: GpuTexture::stable(device, "openmix.stable", width, height),
            generation,
        }
    }

    /// Claims a write slot: never the published slot, never a pinned slot.
    pub fn claim(&mut self, completed: u64) -> Option<usize> {
        let published = self.published;
        // Keep a completed view available while a newer submission is in flight.
        let latest_completed = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| slot.submission.map(|serial| (serial, index)))
            .filter(|&(serial, _)| serial <= completed)
            .max()
            .map(|(_, index)| index);
        let start = published.map_or(0, |p| (p + 1) % 3);
        let found = (0..3).map(|k| (start + k) % 3).find(|&i| {
            let slot = &self.slots[i];
            Some(i) != published
                && Some(i) != latest_completed
                && !slot.pinned()
                && slot.submission.is_none_or(|serial| serial <= completed)
        });
        self.write = found;
        found
    }

    /// Publishes the current write slot.
    pub fn publish(&mut self, tick_id: u64, submission: u64) {
        if let Some(w) = self.write.take() {
            self.slots[w].tick_id = tick_id;
            self.slots[w].submission = Some(submission);
            self.published = Some(w);
        }
    }

    pub fn write_texture(&self) -> Option<&GpuTexture> {
        self.write.map(|w| &self.slots[w].tex)
    }

    pub fn completed(&self, completed: u64) -> impl Iterator<Item = &RingSlot> {
        self.slots
            .iter()
            .filter(move |slot| slot.submission.is_some_and(|serial| serial <= completed))
    }
}
