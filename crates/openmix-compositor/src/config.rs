//! Compositor configuration, tick outcome, readback descriptors, and the zero-copy
//! UI texture sharing contract.

use std::sync::Arc;

use openmix_core::{FrameRate, InputId, MixId, OutputRoutingSource};

use crate::error::AdapterSelector;
use crate::format::{ColorMatrix, ColorRange};
use crate::multiview::MultiviewConfig;

/// Static compositor configuration.
#[derive(Debug, Clone)]
pub struct CompositorConfig {
    pub dual_canvas: Option<(u32, u32)>,
    /// Default `1920` (`64..=7680`).
    pub width: u32,
    /// Default `1080` (`64..=4320`).
    pub height: u32,
    /// Default `60/1`.
    pub frame_rate: FrameRate,
    pub adapter_selector: AdapterSelector,
    /// Initial pre-sized input slab capacity (default `64`).
    pub max_inputs_capacity: usize,
    /// Optional VRAM cap checked against the estimated pool footprint.
    pub max_vram_bytes: Option<u64>,
    /// Default `320`.
    pub thumbnail_width: u32,
    /// Default `180`.
    pub thumbnail_height: u32,
    /// `Mix2..Mix4` rendering (default all enabled).
    pub enable_aux_mixes: [bool; 3],
    /// Source of the external / readback output.
    pub external_route: OutputRoutingSource,
    /// `None` disables the GPU -> CPU readback ring.
    pub readback_format: Option<ReadbackFormat>,
    /// Replace the CPU buffer of an idle readback slot if a consumer still holds it
    /// and all other slots are busy. Defaults to dropping the new copy in that case.
    pub readback_reuse_leased_slots: bool,
    pub multiview: MultiviewConfig,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            dual_canvas: None,
            width: 1920,
            height: 1080,
            frame_rate: FrameRate::default(),
            adapter_selector: AdapterSelector::Auto,
            max_inputs_capacity: 64,
            max_vram_bytes: None,
            thumbnail_width: 320,
            thumbnail_height: 180,
            enable_aux_mixes: [true; 3],
            external_route: OutputRoutingSource::Program,
            readback_format: None,
            readback_reuse_leased_slots: false,
            multiview: MultiviewConfig::default(),
        }
    }
}

impl CompositorConfig {
    /// Valid canvas width range.
    pub const WIDTH_RANGE: std::ops::RangeInclusive<u32> = 64..=7680;
    /// Valid canvas height range.
    pub const HEIGHT_RANGE: std::ops::RangeInclusive<u32> = 64..=4320;

    pub(crate) fn readback_extent(&self) -> Option<(u32, u32)> {
        if self.external_route == OutputRoutingSource::VerticalProgram {
            self.dual_canvas
        } else {
            Some((self.width, self.height))
        }
    }

    /// True when `mix` is rendered (`Main` always is).
    #[must_use]
    pub fn mix_enabled(&self, mix: MixId) -> bool {
        match mix {
            MixId::Main => true,
            other => self.enable_aux_mixes[other.index() - 1],
        }
    }
}

/// Production deadline timestamp `floor(n * den * 1e9 / num)` in integer nanoseconds.
#[must_use]
pub fn deadline_ns(tick_id: u64, frame_rate: FrameRate) -> u64 {
    if frame_rate.num == 0 {
        return 0;
    }
    let ns = u128::from(tick_id) * u128::from(frame_rate.den) * 1_000_000_000
        / u128::from(frame_rate.num);
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// Per-tick execution summary.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TickOutcome {
    pub tick_id: u64,
    pub deadline_pts_ns: u64,
    pub submitted: bool,
    pub uploaded_inputs: u32,
    pub readback_scheduled: bool,
    pub readback_harvested: u32,
    pub dropped_output_ring_full: u64,
    pub dropped_readback_ring_full: u64,
    pub cyclic_edges_suppressed: u32,
}

/// CPU readback pixel layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadbackFormat {
    /// 4 bytes/pixel tightly packed sRGB RGBA8.
    Rgba8,
    /// 1.5 bytes/pixel BT.709 limited-range NV12 (even rasters).
    Nv12,
}

/// Completed CPU video frame harvested from the readback ring.
#[derive(Debug, Clone)]
pub struct ReadbackFrame {
    pub source: OutputRoutingSource,
    pub tick_id: u64,
    pub pts_ns: u64,
    pub frame_rate: FrameRate,
    pub width: u32,
    pub height: u32,
    pub format: ReadbackFormat,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    /// Tightly packed bytes (`Rgba8`: `4 * W * H`; `Nv12`: Y plane then interleaved UV plane).
    pub data: Arc<[u8]>,
}

/// Canonical surface key consumed by `openmix-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceTarget {
    VerticalProgram,
    Program(MixId),
    Preview(MixId),
    Multiview,
    InputThumbnail(InputId),
    /// Native display-ready RGBA title or replay plane, before mixer transforms.
    Input(InputId),
    /// Full-canvas resolved input for fullscreen output 1 or 2.
    Fullscreen(u8),
}

/// Stable GPU display handle for zero-copy `egui_wgpu` sampling.
#[derive(Debug, Clone)]
pub struct SharedTextureHandle {
    pub target: SurfaceTarget,
    /// Increments only on texture creation / resize / device rebuild.
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub view: Arc<wgpu::TextureView>,
}

/// Ring-leased output descriptor for low-level GPU consumers. Holding a clone pins its
/// `OutputRing` slot against reuse.
#[derive(Debug, Clone)]
pub struct OutputView {
    pub view: Arc<wgpu::TextureView>,
    pub format: wgpu::TextureFormat,
    pub width: u32,
    pub height: u32,
    pub generation: u64,
}

/// Most recently published output bundle.
#[derive(Debug, Clone)]
pub struct CompositorOutputs {
    pub tick_id: u64,
    pub vertical_program_view: Option<OutputView>,
    pub program_view: OutputView,
    pub preview_view: OutputView,
    pub multiview_view: OutputView,
    /// `Mix2`, `Mix3`, `Mix4` Program outputs.
    pub aux_views: [Option<OutputView>; 3],
}

/// Zero-copy UI texture sharing contract.
pub trait UiTextureShare: Send + Sync + std::fmt::Debug {
    /// Stable display handles for all active monitors and input thumbnails.
    fn surface_handles(&self) -> Arc<[SharedTextureHandle]>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_are_drift_free() {
        let ntsc = FrameRate::new(30_000, 1001);
        assert_eq!(deadline_ns(0, ntsc), 0);
        assert_eq!(deadline_ns(30_000, ntsc), 1_001_000_000_000);
        assert_eq!(deadline_ns(1, FrameRate::new(60, 1)), 16_666_666);
        // Multi-day run: 60 fps for 7 days.
        let n = 60 * 86_400 * 7;
        assert_eq!(
            deadline_ns(n, FrameRate::new(60, 1)),
            7 * 86_400 * 1_000_000_000
        );
    }
}
