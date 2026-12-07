//! GPU-accelerated compositor, transitions, overlays, and multiview renderer.

/// Supported transition types between Preview and Program buses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionKind {
    Cut,
    Fade,
    Wipe,
    Slide,
    Stinger,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_kinds_exist() {
        assert_ne!(TransitionKind::Cut, TransitionKind::Fade);
    }
}
