//! Non-blocking `K = 4` staging-buffer `ReadbackRing`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use openmix_core::{FrameRate, OutputRoutingSource};

use crate::config::{ReadbackFormat, ReadbackFrame};
use crate::format::{ColorMatrix, ColorRange, padded_row_bytes};

/// Number of staging slots.
pub const READBACK_SLOTS: usize = 4;

const IDLE: u8 = 0;
const MAP_PENDING: u8 = 1;
const MAPPED_READY: u8 = 2;
const MAP_FAILED: u8 = 3;
/// Copy encoded and submitted; `map_async` not yet registered.
const COPY_SUBMITTED: u8 = 4;

#[derive(Debug)]
struct ReadbackSlot {
    buffer: wgpu::Buffer,
    data: Arc<[u8]>,
    state: Arc<AtomicU8>,
    tick_id: u64,
    pts_ns: u64,
}

/// On-demand native RGBA readback for one additional routed output. The
/// compositor polls the shared device, so neither scheduling nor draining
/// waits for a submission. CPU frames remain leased until consumers release them.
#[derive(Debug)]
pub struct OutputReadback {
    ring: ReadbackRing,
    previous_tick: Option<u64>,
}

impl OutputReadback {
    #[must_use]
    pub fn new(
        device: &wgpu::Device,
        view: &crate::OutputView,
        rate: FrameRate,
        source: OutputRoutingSource,
    ) -> Self {
        Self {
            ring: ReadbackRing::new(
                device,
                ReadbackFormat::Rgba8,
                view.width,
                view.height,
                rate,
                source,
            ),
            previous_tick: None,
        }
    }

    pub fn schedule(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &crate::OutputView,
        tick: u64,
    ) {
        if self.previous_tick == Some(tick) {
            return;
        }
        if (self.ring.width, self.ring.height) != (view.width, view.height) {
            *self = Self::new(device, view, self.ring.frame_rate, self.ring.source);
        }
        let pts = crate::deadline_ns(tick, self.ring.frame_rate);
        let Some(slot) = self.ring.claim(tick, pts, true) else {
            return;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.ring
            .encode_copy(&mut encoder, slot, view.view.texture(), None);
        queue.submit([encoder.finish()]);
        self.ring.after_submit();
        self.previous_tick = Some(tick);
    }

    pub fn try_pop(&mut self) -> Option<ReadbackFrame> {
        self.ring.harvest();
        self.ring.pop()
    }
}

/// Staging ring harvested exclusively via non-blocking polls.
#[derive(Debug)]
pub struct ReadbackRing {
    slots: Vec<ReadbackSlot>,
    format: ReadbackFormat,
    width: u32,
    height: u32,
    frame_rate: FrameRate,
    source: OutputRoutingSource,
    ready: VecDeque<ReadbackFrame>,
}

impl ReadbackRing {
    pub fn new(
        device: &wgpu::Device,
        format: ReadbackFormat,
        width: u32,
        height: u32,
        frame_rate: FrameRate,
        source: OutputRoutingSource,
    ) -> Self {
        let size = Self::buffer_size(format, width, height);
        let pixels = width as usize * height as usize;
        let data_len = match format {
            ReadbackFormat::Rgba8 => pixels * 4,
            ReadbackFormat::Nv12 => pixels + pixels / 2,
        };
        let slots = (0..READBACK_SLOTS)
            .map(|_| ReadbackSlot {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("openmix.readback_staging"),
                    size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(IDLE)),
                data: Arc::from(vec![0; data_len]),
                tick_id: 0,
                pts_ns: 0,
            })
            .collect();
        Self {
            slots,
            format,
            width,
            height,
            frame_rate,
            source,
            ready: VecDeque::with_capacity(READBACK_SLOTS),
        }
    }

    /// Padded staging bytes for one frame.
    #[must_use]
    pub fn buffer_size(format: ReadbackFormat, width: u32, height: u32) -> u64 {
        match format {
            ReadbackFormat::Rgba8 => {
                (padded_row_bytes(4 * width as usize) * height as usize) as u64
            }
            ReadbackFormat::Nv12 => {
                let pitch = padded_row_bytes(width as usize) as u64;
                pitch * u64::from(height) + pitch * u64::from(height / 2)
            }
        }
    }

    /// Claims an idle slot for this tick, or `None` when the ring is saturated.
    pub fn claim(&mut self, tick_id: u64, pts_ns: u64, reuse_leased: bool) -> Option<usize> {
        let reusable = self.slots.iter().position(|s| {
            s.state.load(Ordering::Acquire) == IDLE && Arc::strong_count(&s.data) == 1
        });
        let index = if let Some(index) = reusable {
            index
        } else if reuse_leased {
            let index = self
                .slots
                .iter()
                .position(|s| s.state.load(Ordering::Acquire) == IDLE)?;
            let slot = &mut self.slots[index];
            slot.data = std::iter::repeat_n(0, slot.data.len()).collect();
            index
        } else {
            return None;
        };
        let slot = &mut self.slots[index];
        slot.tick_id = tick_id;
        slot.pts_ns = pts_ns;
        slot.state.store(COPY_SUBMITTED, Ordering::Release);
        Some(index)
    }

    /// Encodes the texture-to-buffer copies for a claimed slot.
    pub fn encode_copy(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        index: usize,
        rgba: &wgpu::Texture,
        nv12: Option<(&wgpu::Texture, &wgpu::Texture)>,
    ) {
        let buffer = &self.slots[index].buffer;
        let copy = |encoder: &mut wgpu::CommandEncoder,
                    texture: &wgpu::Texture,
                    offset: u64,
                    bpr: usize,
                    w: u32,
                    h: u32| {
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(padded_row_bytes(bpr) as u32),
                        rows_per_image: Some(h),
                    },
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        };
        match (self.format, nv12) {
            (ReadbackFormat::Nv12, Some((luma, chroma))) => {
                let pitch = padded_row_bytes(self.width as usize) as u64;
                copy(
                    encoder,
                    luma,
                    0,
                    self.width as usize,
                    self.width,
                    self.height,
                );
                let cw = self.width / 2;
                let ch = self.height / 2;
                if cw > 0 && ch > 0 {
                    copy(
                        encoder,
                        chroma,
                        pitch * u64::from(self.height),
                        2 * cw as usize,
                        cw,
                        ch,
                    );
                }
            }
            _ => copy(
                encoder,
                rgba,
                0,
                4 * self.width as usize,
                self.width,
                self.height,
            ),
        }
    }

    /// Registers `map_async` for slots whose copy was submitted.
    pub fn after_submit(&self) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Acquire) == COPY_SUBMITTED {
                slot.state.store(MAP_PENDING, Ordering::Release);
                let state = Arc::clone(&slot.state);
                slot.buffer
                    .map_async(wgpu::MapMode::Read, .., move |result| {
                        state.store(
                            if result.is_ok() {
                                MAPPED_READY
                            } else {
                                MAP_FAILED
                            },
                            Ordering::Release,
                        );
                    });
            }
        }
    }

    /// Returns a slot whose copy was abandoned (no submit) to `Idle`.
    pub fn abandon(&self, index: usize) {
        self.slots[index].state.store(IDLE, Ordering::Release);
    }

    /// Strips padding from every `MappedReady` slot (monotonic `tick_id` order). Returns
    /// the number of harvested frames.
    pub fn harvest(&mut self) -> u32 {
        let mut harvested = 0;
        loop {
            let next = self
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.state.load(Ordering::Acquire) != IDLE)
                .min_by_key(|(_, s)| s.tick_id)
                .map(|(i, _)| i);
            let Some(index) = next else { break };
            let slot = &mut self.slots[index];
            let state = slot.state.load(Ordering::Acquire);
            if state != MAPPED_READY && state != MAP_FAILED {
                break;
            }
            if state == MAPPED_READY {
                let copied = if let (Ok(view), Some(data)) = (
                    slot.buffer.get_mapped_range(..),
                    Arc::get_mut(&mut slot.data),
                ) {
                    let width = self.width as usize;
                    let height = self.height as usize;
                    let (row, rows) = match self.format {
                        ReadbackFormat::Rgba8 => (4 * width, height),
                        ReadbackFormat::Nv12 => (width, height + height / 2),
                    };
                    for (src, dst) in view
                        .chunks_exact(padded_row_bytes(row))
                        .take(rows)
                        .zip(data.chunks_exact_mut(row))
                    {
                        dst.copy_from_slice(&src[..row]);
                    }
                    true
                } else {
                    false
                };
                slot.buffer.unmap();
                if !copied {
                    slot.state.store(IDLE, Ordering::Release);
                    continue;
                }
                self.ready.push_back(ReadbackFrame {
                    source: self.source,
                    tick_id: slot.tick_id,
                    pts_ns: slot.pts_ns,
                    frame_rate: self.frame_rate,
                    width: self.width,
                    height: self.height,
                    format: self.format,
                    matrix: match self.format {
                        ReadbackFormat::Rgba8 => ColorMatrix::SrgbIdentity,
                        ReadbackFormat::Nv12 => ColorMatrix::Bt709,
                    },
                    range: match self.format {
                        ReadbackFormat::Rgba8 => ColorRange::Full,
                        ReadbackFormat::Nv12 => ColorRange::Limited,
                    },
                    data: Arc::clone(&slot.data),
                });
                harvested += 1;
            }
            slot.state.store(IDLE, Ordering::Release);
        }
        harvested
    }

    pub fn pop(&mut self) -> Option<ReadbackFrame> {
        self.ready.pop_front()
    }

    pub fn pending(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| s.state.load(Ordering::Acquire) != IDLE)
            .count()
    }
}
