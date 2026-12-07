//! Desktop broadcast studio interface for OpenMix.

/// High-level studio layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudioLayout {
    #[default]
    Standard,
    Multiview,
    AudioFocus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_is_standard() {
        assert_eq!(StudioLayout::default(), StudioLayout::Standard);
    }
}
