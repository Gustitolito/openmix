use std::time::{Duration, Instant};

use openmix_compositor::{OutputReadback, OutputView, ReadbackFrame};
use openmix_core::{FrameRate, OutputRoutingSource};

/// Demand-driven four-slot readback. Dropping an idle route frees both its
/// staging buffers and the reusable CPU frames.
#[derive(Debug)]
pub(super) struct RouteReadback {
    pub(super) requested: Instant,
    source: OutputRoutingSource,
    ring: Option<OutputReadback>,
}

impl RouteReadback {
    pub(super) fn new(requested: Instant, source: OutputRoutingSource) -> Self {
        Self {
            requested,
            source,
            ring: None,
        }
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.requested) >= Duration::from_secs(1)
    }

    pub(super) fn harvest(&mut self) -> Option<ReadbackFrame> {
        self.ring.as_mut()?.try_pop()
    }

    pub(super) fn schedule(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &OutputView,
        tick_id: u64,
        rate: FrameRate,
    ) {
        self.ring
            .get_or_insert_with(|| OutputReadback::new(device, view, rate, self.source))
            .schedule(device, queue, view, tick_id);
    }
}
