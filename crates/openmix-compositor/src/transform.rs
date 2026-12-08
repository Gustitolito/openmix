//! Aspect fitting, 2D/3D DVE placement parameters, and a scalar mirror of the
//! WGSL perspective projection (used for `Merge` interpolation and test oracles).

use openmix_core::{AspectFitMode, BorderConfig, CropRect, Transform2D3D};

use crate::color::rgba8_to_linear;
use crate::uniforms::PlacementUniforms;

/// Camera focal distance `d = cot(FOV_y / 2)` for a 45 degree vertical field of view.
pub const CAMERA_FOCAL_D: f32 = 2.414_213_5;

/// Fitted size `F` of a `src` raster placed on a `canvas` raster.
#[must_use]
pub fn fitted_size(mode: AspectFitMode, src: [f32; 2], canvas: [f32; 2]) -> [f32; 2] {
    if src[0] <= 0.0 || src[1] <= 0.0 {
        return [0.0, 0.0];
    }
    let sx = canvas[0] / src[0];
    let sy = canvas[1] / src[1];
    match mode {
        AspectFitMode::Letterbox => {
            let s = sx.min(sy);
            [src[0] * s, src[1] * s]
        }
        AspectFitMode::Cover => {
            let s = sx.max(sy);
            [src[0] * s, src[1] * s]
        }
        AspectFitMode::Stretch => canvas,
        AspectFitMode::PixelExact => src,
    }
}

/// Fully resolved placement of one textured quad (CPU form of [`PlacementUniforms`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Fitted world half extents `(F_x / C_y, F_y / C_y)`.
    pub half: [f32; 2],
    /// Canvas aspect `C_x / C_y`.
    pub aspect: f32,
    pub pan: [f32; 2],
    pub zoom: [f32; 2],
    /// Euler angles in radians (`X -> Y -> Z`).
    pub rot: [f32; 3],
    pub opacity: f32,
    /// `[left, top, right, bottom]`.
    pub crop: [f32; 4],
    pub border_thickness_px: f32,
    pub border_radius_px: f32,
    pub border_feather_px: f32,
    pub border_enabled: bool,
    /// Straight linear RGBA.
    pub border_color: [f32; 4],
    /// Fitted size in canvas pixels.
    pub fitted_px: [f32; 2],
}

impl Placement {
    /// Placement of a `src`-sized raster on `canvas` with an operator transform.
    #[must_use]
    pub fn new(
        transform: &Transform2D3D,
        crop: &CropRect,
        fit: AspectFitMode,
        src: [f32; 2],
        canvas: [f32; 2],
    ) -> Self {
        let fitted = fitted_size(fit, src, canvas);
        let ch = canvas[1].max(1.0);
        Self {
            half: [fitted[0] / ch, fitted[1] / ch],
            aspect: canvas[0] / ch,
            pan: [transform.pan_x, transform.pan_y],
            zoom: [transform.zoom_x, transform.zoom_y],
            rot: [
                transform.rotation_x_deg.to_radians(),
                transform.rotation_y_deg.to_radians(),
                transform.rotation_z_deg.to_radians(),
            ],
            opacity: 1.0,
            crop: [crop.left, crop.top, crop.right, crop.bottom],
            border_thickness_px: 0.0,
            border_radius_px: 0.0,
            border_feather_px: 0.0,
            border_enabled: false,
            border_color: [0.0; 4],
            fitted_px: fitted,
        }
    }

    /// Identity full-canvas placement.
    #[must_use]
    pub fn identity(canvas: [f32; 2]) -> Self {
        Self::new(
            &Transform2D3D::default(),
            &CropRect::default(),
            AspectFitMode::Stretch,
            canvas,
            canvas,
        )
    }

    /// Applies an `openmix-core` border configuration.
    #[must_use]
    pub fn with_border(mut self, border: &BorderConfig) -> Self {
        self.border_enabled = border.enabled;
        self.border_thickness_px = border.thickness_px;
        self.border_radius_px = border.corner_radius_px;
        self.border_color = rgba8_to_linear(border.color_rgba);
        self
    }

    /// Sets the layer opacity.
    #[must_use]
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// True when the quad emits zero coverage (degenerate crop or zoom).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.zoom[0] <= 0.0
            || self.zoom[1] <= 0.0
            || 1.0 - self.crop[2] <= self.crop[0]
            || 1.0 - self.crop[3] <= self.crop[1]
            || self.opacity <= 0.0
    }

    /// GPU uniform form.
    #[must_use]
    pub fn to_uniforms(&self) -> PlacementUniforms {
        PlacementUniforms {
            geom: [self.half[0], self.half[1], self.aspect, CAMERA_FOCAL_D],
            pose: [self.pan[0], self.pan[1], self.zoom[0], self.zoom[1]],
            angles_opacity: [self.rot[0], self.rot[1], self.rot[2], self.opacity],
            crop: self.crop,
            border_geom: [
                self.border_thickness_px,
                self.border_radius_px,
                self.border_feather_px,
                if self.border_enabled { 1.0 } else { 0.0 },
            ],
            border_color_lin: self.border_color,
            fitted_px: [self.fitted_px[0], self.fitted_px[1], 0.0, 0.0],
        }
    }

    /// Linear interpolation between two placements (Euler angles along the shortest arc).
    #[must_use]
    pub fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        let mix = |x: f32, y: f32| x + (y - x) * t;
        let mix2 = |x: [f32; 2], y: [f32; 2]| [mix(x[0], y[0]), mix(x[1], y[1])];
        let angle = |x: f32, y: f32| x + shortest_angle_delta(x, y) * t;
        // A disabled border behaves as zero thickness / zero alpha while inheriting
        // the enabled side's RGB so borders grow without dark halos.
        let (ta, ca) = border_terms(a, b);
        let (tb, cb) = border_terms(b, a);
        let color = [
            mix(ca[0], cb[0]),
            mix(ca[1], cb[1]),
            mix(ca[2], cb[2]),
            mix(ca[3], cb[3]),
        ];
        Self {
            half: mix2(a.half, b.half),
            aspect: mix(a.aspect, b.aspect),
            pan: mix2(a.pan, b.pan),
            zoom: mix2(a.zoom, b.zoom),
            rot: [
                angle(a.rot[0], b.rot[0]),
                angle(a.rot[1], b.rot[1]),
                angle(a.rot[2], b.rot[2]),
            ],
            opacity: mix(a.opacity, b.opacity),
            crop: [
                mix(a.crop[0], b.crop[0]),
                mix(a.crop[1], b.crop[1]),
                mix(a.crop[2], b.crop[2]),
                mix(a.crop[3], b.crop[3]),
            ],
            border_thickness_px: mix(ta, tb),
            border_radius_px: mix(a.border_radius_px, b.border_radius_px),
            border_feather_px: mix(a.border_feather_px, b.border_feather_px),
            border_enabled: a.border_enabled || b.border_enabled,
            border_color: color,
            fitted_px: mix2(a.fitted_px, b.fitted_px),
        }
    }

    /// Scalar mirror of WGSL `project_quad_vertex`: maps a quad UV to canvas pixel
    /// coordinates, or `None` when the point lies behind the near plane.
    #[must_use]
    pub fn project_uv(&self, uv: [f64; 2], canvas: [f64; 2]) -> Option<[f64; 2]> {
        let u = self.to_uniforms();
        let geom = u.geom.map(f64::from);
        let pose = u.pose.map(f64::from);
        let ang = u.angles_opacity.map(f64::from);
        let local_x = (2.0 * uv[0] - 1.0) * geom[0] * pose[2];
        let local_y = (1.0 - 2.0 * uv[1]) * geom[1] * pose[3];
        let yz = rotate2d([local_y, 0.0], ang[0]);
        let zx = rotate2d([yz[1], local_x], ang[1]);
        let xy0 = rotate2d([zx[1], yz[0]], ang[2]);
        let xy = [xy0[0] + pose[0] * geom[2], xy0[1] - pose[1]];
        let d = geom[3];
        let w = d - zx[0];
        if w <= 0.01 {
            return None;
        }
        let ndc = [d * xy[0] / geom[2] / w, d * xy[1] / w];
        Some([
            f64::midpoint(ndc[0], 1.0) * canvas[0],
            (1.0 - ndc[1]) * 0.5 * canvas[1],
        ])
    }
}

fn border_terms(this: &Placement, other: &Placement) -> (f32, [f32; 4]) {
    if this.border_enabled {
        (this.border_thickness_px, this.border_color)
    } else if other.border_enabled {
        let c = other.border_color;
        (0.0, [c[0], c[1], c[2], 0.0])
    } else {
        (0.0, [0.0; 4])
    }
}

fn rotate2d(v: [f64; 2], angle: f64) -> [f64; 2] {
    let (s, c) = angle.sin_cos();
    [c * v[0] - s * v[1], s * v[0] + c * v[1]]
}

/// Shortest signed angular delta `b - a` wrapped into `(-pi, +pi]`.
#[must_use]
pub fn shortest_angle_delta(a: f32, b: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let mut d = (b - a) % TAU;
    if d <= -PI {
        d += TAU;
    } else if d > PI {
        d -= TAU;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_modes_match_definitions() {
        let src = [32.0, 16.0];
        let canvas = [64.0, 64.0];
        assert_eq!(
            fitted_size(AspectFitMode::Letterbox, src, canvas),
            [64.0, 32.0]
        );
        assert_eq!(
            fitted_size(AspectFitMode::Cover, src, canvas),
            [128.0, 64.0]
        );
        assert_eq!(
            fitted_size(AspectFitMode::Stretch, src, canvas),
            [64.0, 64.0]
        );
        assert_eq!(
            fitted_size(AspectFitMode::PixelExact, src, canvas),
            [32.0, 16.0]
        );
    }

    #[test]
    fn identity_projects_to_canvas_corners() {
        let p = Placement::identity([64.0, 32.0]);
        let tl = p.project_uv([0.0, 0.0], [64.0, 32.0]).unwrap();
        let br = p.project_uv([1.0, 1.0], [64.0, 32.0]).unwrap();
        assert!(tl[0].abs() < 1e-4 && tl[1].abs() < 1e-4);
        assert!((br[0] - 64.0).abs() < 1e-4 && (br[1] - 32.0).abs() < 1e-4);
    }

    #[test]
    fn pan_shifts_by_half_canvas() {
        let t = Transform2D3D {
            pan_x: 0.5,
            ..Transform2D3D::default()
        };
        let p = Placement::new(
            &t,
            &CropRect::default(),
            AspectFitMode::Stretch,
            [64.0, 64.0],
            [64.0, 64.0],
        );
        let c = p.project_uv([0.5, 0.5], [64.0, 64.0]).unwrap();
        assert!((c[0] - 48.0).abs() < 1e-4);
    }

    #[test]
    fn shortest_delta_breaks_pi_ties_positive() {
        use std::f32::consts::PI;
        assert!((shortest_angle_delta(0.0, PI) - PI).abs() < 1e-6);
        assert!((shortest_angle_delta(0.0, -PI) - PI).abs() < 1e-6);
        assert!((shortest_angle_delta(0.1, 2.0 * PI) + 0.1).abs() < 1e-5);
    }
}
