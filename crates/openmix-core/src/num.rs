//! Deterministic numeric conversions used by the clock-driven engine.

/// Exact `u64 -> f64` widening for values up to 2^53 (monotonic beyond).
pub(crate) fn u64_to_f64(value: u64) -> f64 {
    let high = u32::try_from(value >> 32).unwrap_or(u32::MAX);
    let low = u32::try_from(value & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    f64::from(high).mul_add(4_294_967_296.0, f64::from(low))
}

/// Narrows the `f64` intermediate used for drift-free progress math into the
/// `f32` progress fields published in snapshots.
#[expect(
    clippy::cast_possible_truncation,
    reason = "progress values are clamped to 0.0..=1.0 before narrowing, so the cast only rounds"
)]
pub(crate) fn progress_to_f32(value: f64) -> f32 {
    value.clamp(0.0, 1.0) as f32
}

/// Floors a non-negative finite `f64` into a `u64`, saturating at the bounds.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "input is floored and clamped to 0.0..=u64::MAX first, so the cast is exact"
)]
pub(crate) fn floor_to_u64(value: f64) -> u64 {
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= 18_446_744_073_709_551_615.0 {
        u64::MAX
    } else {
        value.floor() as u64
    }
}

/// Normalizes negative zero to positive zero (canonical float serialization).
pub(crate) fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}
