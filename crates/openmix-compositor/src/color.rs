//! Scalar color-science helpers (IEC 61966-2-1 sRGB transfer, ITU-R `Y'CbCr`) shared by
//! uniform builders, the procedural HUD, and diagnostics.

/// sRGB EOTF (`c` in `[0, 1]` encoded -> linear light).
#[must_use]
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// sRGB inverse EOTF (linear light -> encoded `[0, 1]`).
#[must_use]
pub fn linear_to_srgb(l: f32) -> f32 {
    let l = l.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts an 8-bit sRGB `#RRGGBB` hex value to straight linear RGBA with `alpha`.
#[must_use]
pub fn hex_to_linear(hex: u32, alpha: f32) -> [f32; 4] {
    let channel = |shift: u32| srgb_to_linear(f32::from(((hex >> shift) & 0xFF) as u8) / 255.0);
    [channel(16), channel(8), channel(0), alpha]
}

/// Straight linear RGBA -> premultiplied linear RGBA.
#[must_use]
pub fn premultiply(c: [f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

/// Converts an 8-bit straight sRGB RGBA quadruple to straight linear RGBA.
#[must_use]
pub fn rgba8_to_linear(rgba: [u8; 4]) -> [f32; 4] {
    [
        srgb_to_linear(f32::from(rgba[0]) / 255.0),
        srgb_to_linear(f32::from(rgba[1]) / 255.0),
        srgb_to_linear(f32::from(rgba[2]) / 255.0),
        f32::from(rgba[3]) / 255.0,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_round_trips() {
        for i in 0..=255_u8 {
            let c = f32::from(i) / 255.0;
            assert!((linear_to_srgb(srgb_to_linear(c)) - c).abs() < 1e-5);
        }
    }

    #[test]
    fn hex_white_is_unity() {
        assert_eq!(hex_to_linear(0x00FF_FFFF, 0.6), [1.0, 1.0, 1.0, 0.6]);
    }
}
