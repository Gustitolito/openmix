//! Lock-free read-side store for snapshots and audio meter frames.

use std::sync::Arc;

use arc_swap::{ArcSwap, Guard};

use crate::audio::AudioMeterFrame;
use crate::snapshot::StudioSnapshot;

/// Lock-free reader handle backed by `arc_swap::ArcSwap`.
/// Cloning `StudioStore` is an O(1) `Arc` refcount increment.
#[derive(Debug, Clone)]
pub struct StudioStore {
    snapshot: Arc<ArcSwap<StudioSnapshot>>,
    meters: Arc<ArcSwap<AudioMeterFrame>>,
}

impl StudioStore {
    /// Creates a store publishing `initial_snapshot` and an empty meter frame.
    #[must_use]
    pub fn new(initial_snapshot: StudioSnapshot) -> Self {
        Self {
            snapshot: Arc::new(ArcSwap::from_pointee(initial_snapshot)),
            meters: Arc::new(ArcSwap::from_pointee(AudioMeterFrame::default())),
        }
    }

    /// Wait-free load of the latest published snapshot.
    #[must_use]
    pub fn load_snapshot(&self) -> Arc<StudioSnapshot> {
        self.snapshot.load_full()
    }

    /// Guarded zero-refcount-overhead read for ultra-hot paths (compositor render pass).
    #[must_use]
    pub fn snapshot_guard(&self) -> Guard<Arc<StudioSnapshot>> {
        self.snapshot.load()
    }

    /// Publishes a new snapshot (single writer).
    pub fn publish_snapshot(&self, snapshot: Arc<StudioSnapshot>) {
        self.snapshot.store(snapshot);
    }

    /// Wait-free load of the latest published meter frame.
    #[must_use]
    pub fn load_meters(&self) -> Arc<AudioMeterFrame> {
        self.meters.load_full()
    }

    /// Publishes a new meter frame (audio helper thread).
    pub fn publish_meters(&self, frame: Arc<AudioMeterFrame>) {
        self.meters.store(frame);
    }
}
