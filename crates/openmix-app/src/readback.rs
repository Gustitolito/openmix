use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use openmix_compositor::{
    ColorMatrix, ColorRange, OutputView, ReadbackFormat, ReadbackFrame, config::deadline_ns,
};
use openmix_core::{FrameRate, OutputRoutingSource};

/// One in-flight GPU copy for an output route other than the compositor's built-in Program tap.
#[derive(Debug)]
pub(super) struct RouteReadback {
    pub(super) requested: Instant,
    pending: Option<Pending>,
    buffer: Option<wgpu::Buffer>,
    previous_tick: Option<u64>,
    pub(super) ready: Option<ReadbackFrame>,
}

#[derive(Debug)]
struct Pending {
    status: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    buffer: wgpu::Buffer,
    tick_id: u64,
    width: u32,
    height: u32,
    pitch: u32,
    rate: FrameRate,
}

impl RouteReadback {
    pub(super) fn new(requested: Instant) -> Self {
        Self {
            requested,
            pending: None,
            buffer: None,
            previous_tick: None,
            ready: None,
        }
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.requested) >= Duration::from_secs(1)
    }

    pub(super) fn harvest(&mut self, source: OutputRoutingSource) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        let ready = match pending.status.try_recv() {
            Ok(status) => status.is_ok(),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => false,
        };
        let pending = self.pending.take().expect("checked pending copy");
        if ready && let Ok(mapped) = pending.buffer.get_mapped_range(..) {
            let row_bytes = pending.width as usize * 4;
            let data = mapped
                .chunks_exact(pending.pitch as usize)
                .take(pending.height as usize)
                .flat_map(|row| row[..row_bytes].iter().copied())
                .collect();
            self.ready = Some(ReadbackFrame {
                source,
                tick_id: pending.tick_id,
                pts_ns: deadline_ns(pending.tick_id, pending.rate),
                frame_rate: pending.rate,
                width: pending.width,
                height: pending.height,
                format: ReadbackFormat::Rgba8,
                matrix: ColorMatrix::SrgbIdentity,
                range: ColorRange::Full,
                data,
            });
        }
        pending.buffer.unmap();
        self.buffer = Some(pending.buffer);
    }

    pub(super) fn schedule(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &OutputView,
        tick_id: u64,
        rate: FrameRate,
    ) {
        if self.pending.is_some() || self.previous_tick == Some(tick_id) {
            return;
        }
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let pitch = (view.width * 4).div_ceil(alignment) * alignment;
        let size = u64::from(pitch) * u64::from(view.height);
        let buffer = self
            .buffer
            .take()
            .filter(|buffer| buffer.size() == size)
            .unwrap_or_else(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("OpenMix routed output readback"),
                    size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                })
            });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            view.view.texture().as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: Some(view.height),
                },
            },
            wgpu::Extent3d {
                width: view.width,
                height: view.height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let (done, status) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = done.send(result);
        });
        self.pending = Some(Pending {
            status,
            buffer,
            tick_id,
            width: view.width,
            height: view.height,
            pitch,
            rate,
        });
        self.previous_tick = Some(tick_id);
    }
}
