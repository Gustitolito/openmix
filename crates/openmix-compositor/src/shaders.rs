//! Embedded clean-room WGSL shader sources.

macro_rules! shader {
    ($file:literal) => {
        concat!(
            include_str!("shaders/common.wgsl"),
            "\n",
            include_str!(concat!("shaders/", $file))
        )
    };
}

/// Phase 2 normalize (`fs_normalize`).
pub const NORMALIZE: &str = shader!("normalize.wgsl");
/// Phase 3 placement (`vs_place` / `fs_place`).
pub const PLACE: &str = shader!("place.wgsl");
/// Phase 4 transitions (`fs_transition`).
pub const TRANSITION: &str = shader!("transition.wgsl");
/// Blit, resolve, and NV12 conversion (`fs_blit`, `fs_resolve`, `fs_nv12_luma`, `fs_nv12_chroma`).
pub const BLIT: &str = shader!("blit.wgsl");
/// Multiview HUD (`vs_hud` / `fs_hud`).
pub const HUD: &str = shader!("hud.wgsl");

/// Every shader module as `(label, source)`.
pub const ALL: [(&str, &str); 5] = [
    ("normalize", NORMALIZE),
    ("place", PLACE),
    ("transition", TRANSITION),
    ("blit", BLIT),
    ("hud", HUD),
];
