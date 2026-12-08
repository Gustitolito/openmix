//! Shared parameter validation helpers (finite check first, then range check).

use crate::error::CoreError;

/// Rejects `NaN` / `±Inf` with [`CoreError::NonFiniteFloat`].
pub(crate) fn finite(field: &'static str, value: f32) -> Result<(), CoreError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(CoreError::NonFiniteFloat { field })
    }
}

/// Checks `value` is finite and inside `min..=max`.
pub(crate) fn float_range(
    field: &'static str,
    value: f32,
    min: f32,
    max: f32,
) -> Result<(), CoreError> {
    finite(field, value)?;
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(CoreError::InvalidParameter {
            field,
            detail: format!("{value} is not in {min}..={max}"),
        })
    }
}

/// Checks every component of an RGB triple.
pub(crate) fn float3_range(
    field: &'static str,
    values: [f32; 3],
    min: f32,
    max: f32,
) -> Result<(), CoreError> {
    for value in values {
        finite(field, value)?;
    }
    for value in values {
        float_range(field, value, min, max)?;
    }
    Ok(())
}

/// Checks an integer is inside `min..=max`.
pub(crate) fn int_range<T>(field: &'static str, value: T, min: T, max: T) -> Result<(), CoreError>
where
    T: PartialOrd + std::fmt::Display + Copy,
{
    if value >= min && value <= max {
        Ok(())
    } else {
        Err(CoreError::InvalidParameter {
            field,
            detail: format!("{value} is not in {min}..={max}"),
        })
    }
}

/// Maximum duration accepted for transitions, overlays, and Fade-to-Black.
pub(crate) const MAX_DURATION_MS: u32 = 30_000;

/// Checks a transition-style duration is in `0..=30_000` ms.
pub(crate) fn duration_ms(field: &'static str, value: u32) -> Result<(), CoreError> {
    int_range(field, value, 0, MAX_DURATION_MS)
}
