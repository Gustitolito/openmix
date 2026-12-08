//! 16-byte-lane `#[repr(C, align(16))]` uniform ABI shared bit-for-bit with the WGSL shaders.
//!
//! Every struct is composed exclusively of `[f32; 4]` / `[u32; 4]` lanes so Rust field
//! offsets match WGSL `uniform` address-space layout with zero implicit padding.

use std::mem::{offset_of, size_of};

use bytemuck::{Pod, Zeroable};
use openmix_core::{ChromaKeyConfig, ColorCorrectionConfig, LumaKeyConfig};

/// 128-byte uniform block for Phase 2 keying & color correction.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct GradeKeyUniforms {
    /// `[key_r_srgb, key_g_srgb, key_b_srgb, similarity]`
    pub key_color_sim: [f32; 4],
    /// `[chroma_smoothness, spill_suppression, edge_gain (default 1.0), 0.0]`
    pub chroma_edge: [f32; 4],
    /// `[threshold_min, threshold_max, luma_smoothness, 0.0]`
    pub luma_params: [f32; 4],
    /// `[lift_r, lift_g, lift_b, master_lift (default 0.0)]`
    pub lift: [f32; 4],
    /// `[gamma_r, gamma_g, gamma_b, master_gamma (default 1.0)]`
    pub gamma: [f32; 4],
    /// `[gain_r, gain_g, gain_b, master_gain (default 1.0)]`
    pub gain: [f32; 4],
    /// `[brightness, contrast, saturation, hue_radians]`
    pub adjust: [f32; 4],
    /// `[chroma_enabled, luma_enabled, luma_invert, color_cc_enabled]` (`0 | 1`)
    pub flags: [u32; 4],
}

impl GradeKeyUniforms {
    /// Maps the canonical `openmix-core` keying / grading configs 1:1.
    #[must_use]
    pub fn from_configs(
        chroma: &ChromaKeyConfig,
        luma: &LumaKeyConfig,
        cc: &ColorCorrectionConfig,
    ) -> Self {
        let key = chroma.key_color_rgb.map(|c| f32::from(c) / 255.0);
        Self {
            key_color_sim: [key[0], key[1], key[2], chroma.similarity],
            chroma_edge: [chroma.smoothness, chroma.spill_suppression, 1.0, 0.0],
            luma_params: [luma.threshold_min, luma.threshold_max, luma.smoothness, 0.0],
            lift: [cc.lift[0], cc.lift[1], cc.lift[2], 0.0],
            gamma: [cc.gamma[0], cc.gamma[1], cc.gamma[2], 1.0],
            gain: [cc.gain[0], cc.gain[1], cc.gain[2], 1.0],
            adjust: [
                cc.brightness,
                cc.contrast,
                cc.saturation,
                cc.hue_deg.to_radians(),
            ],
            flags: [
                u32::from(chroma.enabled),
                u32::from(luma.enabled),
                u32::from(luma.invert),
                u32::from(cc.enabled),
            ],
        }
    }

    /// Pass-through (no keying, neutral grade).
    #[must_use]
    pub fn neutral() -> Self {
        Self::from_configs(
            &ChromaKeyConfig::default(),
            &LumaKeyConfig::default(),
            &ColorCorrectionConfig::default(),
        )
    }
}

/// 112-byte uniform block for Phase 3 2D/3D DVE placement, crop & procedural border.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct PlacementUniforms {
    /// `[fitted_half_w, fitted_half_h, canvas_aspect (Cw/Ch), camera_focal_d]`
    pub geom: [f32; 4],
    /// `[pan_x, pan_y, zoom_x, zoom_y]`
    pub pose: [f32; 4],
    /// `[rot_x_rad, rot_y_rad, rot_z_rad, opacity]`
    pub angles_opacity: [f32; 4],
    /// `[crop_left, crop_top, crop_right, crop_bottom]`
    pub crop: [f32; 4],
    /// `[thickness_px, corner_radius_px, feather_px, border_enabled (0.0 | 1.0)]`
    pub border_geom: [f32; 4],
    /// Straight linear-light RGBA border color.
    pub border_color_lin: [f32; 4],
    /// `[fitted_width_px, fitted_height_px, 0.0, 0.0]`
    pub fitted_px: [f32; 4],
}

/// Easing curve applied to raw transition progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum TransitionEasing {
    #[default]
    Linear = 0,
    SmoothStep = 1,
    EaseInOutCubic = 2,
}

impl TransitionEasing {
    /// CPU mirror of the WGSL `eval_easing`.
    #[must_use]
    pub fn apply(self, r: f32) -> f32 {
        let r = r.clamp(0.0, 1.0);
        match self {
            Self::Linear => r,
            Self::SmoothStep => r * r * (3.0 - 2.0 * r),
            Self::EaseInOutCubic => {
                if r < 0.5 {
                    4.0 * r * r * r
                } else {
                    let u = 2.0 - 2.0 * r;
                    1.0 - 0.5 * u * u * u
                }
            }
        }
    }
}

/// Canonical GPU opcode mapping for all 19 `openmix_core::TransitionKind` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum GpuTransitionOpcode {
    Cut = 0,
    Fade = 1,
    /// `Wipe`, `WipeReverse`, `VerticalWipe` via `wipe_angle_rad`.
    Wipe = 2,
    /// `Slide`, `SlideReverse`, `VerticalSlide` via `fly_slide_dir`.
    Slide = 3,
    Zoom = 4,
    CrossZoom = 5,
    Fly = 6,
    FlyRotate = 7,
    Cube = 8,
    CubeZoom = 9,
    /// Multi-layer geometry interpolation (falls back to `Fade` in the full-screen shader).
    Merge = 10,
    /// `Stinger1..Stinger4` via `stinger_channel`.
    Stinger = 11,
}

/// 80-byte uniform block bound to the transition render pass.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct TransitionParams {
    /// `[opcode, easing (0..2), spatial_reverse (0|1), slide_push (0|1)]`
    pub mode: [u32; 4],
    /// `[raw_progress (0.0..=1.0), wipe_angle_rad, wipe_softness, cross_zoom_k]`
    pub time: [f32; 4],
    /// `[center_x, center_y, fly_slide_dir_x, fly_slide_dir_y]`
    pub anchor: [f32; 4],
    /// `[canvas_aspect, camera_focal_d, cube_z_peak, stinger_cut_point]`
    pub camera: [f32; 4],
    /// `[stinger_channel (0..=4), stinger_cut_executed (0|1), luma_matte_flag (0|1), 0]`
    pub media: [u32; 4],
}

/// Internal Phase 2 normalize record: grade/key block plus source decoding parameters.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct NormalizeUniforms {
    pub grade: GradeKeyUniforms,
    /// `[source_mode, matrix_id, range_limited, alpha_mode]`
    pub mode: [u32; 4],
    /// `[chroma_centered, pattern_kind, pattern_animated, 0]`
    pub mode2: [u32; 4],
    /// Straight sRGB RGBA for `Color` sources.
    pub color: [f32; 4],
    /// `[clock_seconds, source_width, source_height, 0]`
    pub params: [f32; 4],
}

/// Normalize `source_mode` ids.
pub mod source_mode {
    pub const RGBA: u32 = 0;
    pub const NV12: u32 = 1;
    pub const I420: u32 = 2;
    pub const UYVY: u32 = 3;
    pub const YUY2: u32 = 4;
    pub const COLOR: u32 = 5;
    pub const PATTERN: u32 = 6;
    pub const LINEAR_PREMUL: u32 = 7;
}

/// Internal Phase 3 / overlay / merge placement record.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct PlaceDrawUniforms {
    pub place: PlacementUniforms,
    /// `[wipe_angle_rad, wipe_progress, wipe_enabled, mix_b_t]`
    pub fx: [f32; 4],
    /// `[has_second_source, canvas_w, canvas_h, 0]`
    pub fx2: [f32; 4],
}

/// Internal blit / resolve / NV12 record.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct BlitUniforms {
    /// `[fade_to_black, box_taps, flatten_over_black, opacity]`
    pub params: [f32; 4],
    /// Source UV rectangle `[u0, v0, u1, v1]` mapped onto the destination viewport.
    pub src_rect: [f32; 4],
    /// `[kr, kb, range_limited, 0]` for the NV12 readback conversion.
    pub matrix: [f32; 4],
    /// `[src_w, src_h, dst_w, dst_h]`
    pub size: [f32; 4],
}

/// Internal HUD pass record.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct HudUniforms {
    /// `[target_w, target_h, atlas_w, atlas_h]`
    pub target: [f32; 4],
}

/// One batched HUD quad (vertex-buffer instance, 64 bytes).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct HudInstanceRecord {
    /// Pixel rectangle `[x0, y0, x1, y1]` in the target.
    pub rect: [f32; 4],
    /// Premultiplied linear RGBA.
    pub color: [f32; 4],
    /// Glyph atlas texel rectangle `[x0, y0, x1, y1]`; `x1 <= x0` draws a solid quad.
    pub glyph: [f32; 4],
    pub reserved: [f32; 4],
}

const _: () = {
    assert!(align_of::<GradeKeyUniforms>() == 16);
    assert!(size_of::<GradeKeyUniforms>() == 128);
    assert!(offset_of!(GradeKeyUniforms, flags) == 112);
    assert!(align_of::<PlacementUniforms>() == 16);
    assert!(size_of::<PlacementUniforms>() == 112);
    assert!(offset_of!(PlacementUniforms, fitted_px) == 96);
    assert!(align_of::<TransitionParams>() == 16);
    assert!(size_of::<TransitionParams>() == 80);
    assert!(offset_of!(TransitionParams, time) == 16);
    assert!(offset_of!(TransitionParams, anchor) == 32);
    assert!(offset_of!(TransitionParams, camera) == 48);
    assert!(offset_of!(TransitionParams, media) == 64);
    assert!(size_of::<NormalizeUniforms>() == 192);
    assert!(size_of::<PlaceDrawUniforms>() == 144);
    assert!(size_of::<BlitUniforms>() == 64);
    assert!(size_of::<HudUniforms>() == 16);
    assert!(size_of::<HudInstanceRecord>() == 64);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_grade_flags_are_off() {
        let u = GradeKeyUniforms::neutral();
        assert_eq!(u.flags, [0, 0, 0, 0]);
        assert_eq!(u.gamma, [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(u.chroma_edge[2], 1.0);
    }

    #[test]
    fn easing_endpoints_are_exact() {
        for easing in [
            TransitionEasing::Linear,
            TransitionEasing::SmoothStep,
            TransitionEasing::EaseInOutCubic,
        ] {
            assert_eq!(easing.apply(0.0), 0.0);
            assert_eq!(easing.apply(1.0), 1.0);
            assert!((easing.apply(0.5) - 0.5).abs() < 1e-6);
        }
    }
}
