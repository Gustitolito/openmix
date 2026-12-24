//! GPU-accelerated compositor, transitions, overlays, and multiview renderer for `OpenMix`.
//!
//! Every tick, [`CompositorContext::render_tick`] consumes an immutable
//! [`openmix_core::StudioSnapshot`] plus [`openmix_core::AudioMeterFrame`] and executes a
//! deterministic 7-phase render graph on `wgpu` (`Features::empty()` portable baseline):
//!
//! 1. reconcile & upload staged input planes,
//! 2. normalize every input to linear-light premultiplied `Rgba16Float` (YUV -> RGB,
//!    chroma / luma keying, 3-way color grade),
//! 3. compose each input's 10-slot `LayerStack` with 2D/3D DVE placement,
//! 4. compose `Mix2..Mix4` then Main Preview / Program (or the active transition),
//! 5. apply downstream overlays `Channel1..Channel8` and Fade-To-Black,
//! 6. render the multiview monitor wall with its procedural HUD,
//! 7. resolve sRGB outputs, publish stable UI textures, and schedule async readback.
//!
//! Render-graph scheduling lives in the allocation-free [`plan::CompositorPlan`]; the
//! GPU executor merely replays its fixed-capacity draw packets.

#![forbid(unsafe_code)]
// Pixel-space arithmetic converts freely between integer raster sizes and `f32`
// shader coordinates; every such value is far below 2^24.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

pub mod color;
pub mod config;
pub mod error;
pub mod format;
mod gpu;
pub mod multiview;
pub mod plan;
pub mod shaders;
pub mod transform;
pub mod transition;
pub mod uniforms;

pub use crate::config::{
    CompositorConfig, CompositorOutputs, OutputView, ReadbackFormat, ReadbackFrame,
    SharedTextureHandle, SurfaceTarget, TickOutcome, UiTextureShare, deadline_ns,
};
pub use crate::error::{AdapterSelector, CompositorError};
pub use crate::format::{
    AlphaMode, ChromaSiting, ColorMatrix, ColorRange, CompositorFrameView, CompositorPixelFormat,
    VideoPlaneRef,
};
pub use crate::gpu::{AdapterSummary, CompositorContext, OutputReadback};
pub use crate::multiview::{MultiviewCellSource, MultiviewConfig, MultiviewLayout};
pub use crate::plan::CompositorPlan;
pub use crate::uniforms::{
    GpuTransitionOpcode, GradeKeyUniforms, PlacementUniforms, TransitionEasing, TransitionParams,
};
