//! Transition opcode mapping, uniform construction, and the `Merge` layer-morph
//! record pairing / ordering algorithm (fixed capacity, allocation free).

use std::cmp::Ordering;
use std::f32::consts::{FRAC_PI_2, PI};

use openmix_core::{InputId, TransitionKind};

use crate::transform::{CAMERA_FOCAL_D, Placement};
use crate::uniforms::{GpuTransitionOpcode, TransitionEasing, TransitionParams};

/// Default `CrossZoom` zoom strength `k`.
pub const CROSS_ZOOM_K: f32 = 0.6;
/// Default `CubeZoom` camera pullback peak in world units.
pub const CUBE_Z_PEAK: f32 = 0.5;
/// Maximum `Merge` draw records per side (base + `L1..L10`).
pub const MERGE_SIDE_CAPACITY: usize = 11;

/// Maps a canonical transition kind to its GPU opcode.
#[must_use]
pub const fn opcode_for(kind: TransitionKind) -> GpuTransitionOpcode {
    match kind {
        TransitionKind::Cut => GpuTransitionOpcode::Cut,
        TransitionKind::Fade => GpuTransitionOpcode::Fade,
        TransitionKind::Wipe | TransitionKind::WipeReverse | TransitionKind::VerticalWipe => {
            GpuTransitionOpcode::Wipe
        }
        TransitionKind::Slide | TransitionKind::SlideReverse | TransitionKind::VerticalSlide => {
            GpuTransitionOpcode::Slide
        }
        TransitionKind::Zoom => GpuTransitionOpcode::Zoom,
        TransitionKind::CrossZoom => GpuTransitionOpcode::CrossZoom,
        TransitionKind::Fly => GpuTransitionOpcode::Fly,
        TransitionKind::FlyRotate => GpuTransitionOpcode::FlyRotate,
        TransitionKind::Cube => GpuTransitionOpcode::Cube,
        TransitionKind::CubeZoom => GpuTransitionOpcode::CubeZoom,
        TransitionKind::Merge => GpuTransitionOpcode::Merge,
        TransitionKind::Stinger1
        | TransitionKind::Stinger2
        | TransitionKind::Stinger3
        | TransitionKind::Stinger4
        | TransitionKind::Stinger5
        | TransitionKind::Stinger6
        | TransitionKind::Stinger7
        | TransitionKind::Stinger8 => GpuTransitionOpcode::Stinger,
    }
}

/// Wipe direction angle `theta` (radians) for wipe-family kinds.
#[must_use]
pub fn wipe_angle(kind: TransitionKind, spatial_reverse: bool) -> f32 {
    match (kind, spatial_reverse) {
        (TransitionKind::WipeReverse, false) | (TransitionKind::Wipe, true) => PI,
        (TransitionKind::VerticalWipe, false) => FRAC_PI_2,
        (TransitionKind::VerticalWipe, true) => -FRAC_PI_2,
        _ => 0.0,
    }
}

/// Motion vector `v` for slide-family kinds (and `Fly` / `FlyRotate`).
#[must_use]
pub fn slide_dir(kind: TransitionKind, spatial_reverse: bool) -> [f32; 2] {
    let v = match kind {
        TransitionKind::SlideReverse => [-1.0, 0.0],
        TransitionKind::VerticalSlide => [0.0, 1.0],
        _ => [1.0, 0.0],
    };
    if spatial_reverse { [-v[0], -v[1]] } else { v }
}

/// Per-transition parameters beyond kind and progress.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionOptions {
    pub easing: TransitionEasing,
    pub spatial_reverse: bool,
    pub slide_push: bool,
    pub wipe_softness: f32,
    /// Canvas aspect `C_x / C_y`.
    pub aspect: f32,
    pub stinger_cut_point: f32,
    pub stinger_cut_executed: bool,
}

impl Default for TransitionOptions {
    fn default() -> Self {
        Self {
            easing: TransitionEasing::Linear,
            spatial_reverse: false,
            slide_push: false,
            wipe_softness: 0.0,
            aspect: 16.0 / 9.0,
            stinger_cut_point: 0.5,
            stinger_cut_executed: false,
        }
    }
}

/// Builds the 80-byte transition uniform block.
#[must_use]
pub fn transition_params(
    kind: TransitionKind,
    progress: f32,
    options: &TransitionOptions,
) -> TransitionParams {
    let r = if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dir = slide_dir(kind, options.spatial_reverse);
    let stinger_channel = kind
        .stinger_slot()
        .map_or(0, |slot| u32::from(slot.number()));
    TransitionParams {
        mode: [
            opcode_for(kind) as u32,
            options.easing as u32,
            u32::from(options.spatial_reverse),
            u32::from(options.slide_push),
        ],
        time: [
            r,
            wipe_angle(kind, options.spatial_reverse),
            options.wipe_softness,
            CROSS_ZOOM_K,
        ],
        anchor: [0.5, 0.5, dir[0], dir[1]],
        camera: [
            options.aspect,
            CAMERA_FOCAL_D,
            CUBE_Z_PEAK,
            options.stinger_cut_point,
        ],
        media: [
            stinger_channel,
            u32::from(options.stinger_cut_executed),
            0,
            0,
        ],
    }
}

/// `FlyRotate` incoming-card placement at eased progress `t`.
#[must_use]
pub fn fly_rotate_placement(canvas: [f32; 2], t: f32, spatial_reverse: bool) -> Placement {
    let mut p = Placement::identity(canvas);
    let sign = if spatial_reverse { -1.0 } else { 1.0 };
    let v = slide_dir(TransitionKind::FlyRotate, spatial_reverse);
    let zoom = 0.75 + 0.25 * t;
    p.zoom = [zoom, zoom];
    p.pan = [-2.0 * (1.0 - t) * v[0], -2.0 * (1.0 - t) * v[1]];
    p.rot = [
        0.0,
        sign * (1.0 - t) * PI / 3.0,
        sign * (1.0 - t) * PI / 8.0,
    ];
    p
}

/// Opaque texture reference used by a `Merge` record (resolved by the planner).
pub type MergeSourceKey = u32;

/// One flattened draw record of a composition (rank `0` = base, `1..=10` = layers).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MergeRecord {
    pub id: InputId,
    pub rank: u8,
    pub placement: Placement,
    pub source: MergeSourceKey,
}

/// Pairing origin of a morph draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MergeOrigin {
    Matched = 0,
    AOnly = 1,
    BOnly = 2,
}

/// One interpolated `Merge` draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MergeDraw {
    pub z_rank: f32,
    pub origin: MergeOrigin,
    pub original_rank: u8,
    pub id: InputId,
    pub placement: Placement,
    pub source_a: MergeSourceKey,
    /// Second source sampled and mixed by `t` when distinct from `source_a`.
    pub source_b: Option<MergeSourceKey>,
    pub mix_t: f32,
}

/// Pairs `a` and `b` records by `InputId` in ascending occurrence order and writes the
/// interpolated draws into `out` (back-to-front). Returns the number of matched pairs.
pub fn plan_merge(a: &[MergeRecord], b: &[MergeRecord], t: f32, out: &mut Vec<MergeDraw>) -> usize {
    out.clear();
    let mut b_used = [false; MERGE_SIDE_CAPACITY];
    let mut matched = 0;
    for rec_a in a.iter().take(MERGE_SIDE_CAPACITY) {
        let pair = b
            .iter()
            .take(MERGE_SIDE_CAPACITY)
            .enumerate()
            .find(|(j, rec_b)| !b_used[*j] && rec_b.id == rec_a.id);
        if let Some((j, rec_b)) = pair {
            b_used[j] = true;
            matched += 1;
            let distinct = rec_a.source != rec_b.source;
            out.push(MergeDraw {
                z_rank: (1.0 - t) * f32::from(rec_a.rank) + t * f32::from(rec_b.rank),
                origin: MergeOrigin::Matched,
                original_rank: rec_a.rank,
                id: rec_a.id,
                placement: Placement::lerp(&rec_a.placement, &rec_b.placement, t),
                source_a: rec_a.source,
                source_b: distinct.then_some(rec_b.source),
                mix_t: t,
            });
        } else {
            out.push(MergeDraw {
                z_rank: f32::from(rec_a.rank),
                origin: MergeOrigin::AOnly,
                original_rank: rec_a.rank,
                id: rec_a.id,
                placement: rec_a
                    .placement
                    .with_opacity(rec_a.placement.opacity * (1.0 - t)),
                source_a: rec_a.source,
                source_b: None,
                mix_t: 0.0,
            });
        }
    }
    for (j, rec_b) in b.iter().take(MERGE_SIDE_CAPACITY).enumerate() {
        if !b_used[j] {
            out.push(MergeDraw {
                z_rank: f32::from(rec_b.rank),
                origin: MergeOrigin::BOnly,
                original_rank: rec_b.rank,
                id: rec_b.id,
                placement: rec_b.placement.with_opacity(rec_b.placement.opacity * t),
                source_a: rec_b.source,
                source_b: None,
                mix_t: 0.0,
            });
        }
    }
    // Allocation-free stable insertion sort (n <= 22).
    for i in 1..out.len() {
        let mut j = i;
        while j > 0 && merge_order(&out[j - 1], &out[j]) == Ordering::Greater {
            out.swap(j - 1, j);
            j -= 1;
        }
    }
    matched
}

fn merge_order(x: &MergeDraw, y: &MergeDraw) -> Ordering {
    x.z_rank
        .total_cmp(&y.z_rank)
        .then(x.origin.cmp(&y.origin))
        .then(x.original_rank.cmp(&y.original_rank))
        .then(x.id.cmp(&y.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: InputId, rank: u8, pan_x: f32) -> MergeRecord {
        let mut placement = Placement::identity([64.0, 64.0]);
        placement.pan[0] = pan_x;
        MergeRecord {
            id,
            rank,
            placement,
            source: u32::from(rank),
        }
    }

    #[test]
    fn every_kind_has_an_opcode() {
        for kind in TransitionKind::ALL {
            let p = transition_params(kind, 0.5, &TransitionOptions::default());
            assert_eq!(p.mode[0], opcode_for(kind) as u32);
        }
        let p = transition_params(TransitionKind::Stinger3, 0.5, &TransitionOptions::default());
        assert_eq!(p.media[0], 3);
    }

    #[test]
    fn merge_interpolates_shared_inputs_and_fades_unmatched() {
        let shared = InputId::new();
        let a_only = InputId::new();
        let b_only = InputId::new();
        let a = [
            rec(InputId::new(), 0, 0.0),
            rec(shared, 1, -0.5),
            rec(a_only, 2, 0.0),
        ];
        let b = [
            rec(InputId::new(), 0, 0.0),
            rec(b_only, 1, 0.0),
            rec(shared, 2, 0.5),
        ];
        let mut out = Vec::with_capacity(22);
        let matched = plan_merge(&a, &b, 0.5, &mut out);
        assert_eq!(matched, 1);
        let m = out.iter().find(|d| d.id == shared).unwrap();
        assert!((m.placement.pan[0]).abs() < 1e-6);
        assert!((m.z_rank - 1.5).abs() < 1e-6);
        let ao = out.iter().find(|d| d.id == a_only).unwrap();
        assert!((ao.placement.opacity - 0.5).abs() < 1e-6);
        let bo = out.iter().find(|d| d.id == b_only).unwrap();
        assert!((bo.placement.opacity - 0.5).abs() < 1e-6);
        assert!(out.windows(2).all(|w| w[0].z_rank <= w[1].z_rank));
    }
}
