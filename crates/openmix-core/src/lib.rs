//! Core production state model, switching bus, and event abstractions for OpenMix.

/// Unique identifier for a media input inside an OpenMix production.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputId(pub u32);

/// Minimal bootstrap state for the switcher engine.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SwitcherState {
    /// Active input on the Program (live) bus.
    pub program: Option<InputId>,
    /// Staged input on the Preview bus.
    pub preview: Option<InputId>,
}

impl SwitcherState {
    /// Performs an instant cut by swapping Preview into Program.
    pub fn cut(&mut self) {
        std::mem::swap(&mut self.program, &mut self.preview);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_swaps_preview_and_program() {
        let mut state = SwitcherState {
            program: Some(InputId(1)),
            preview: Some(InputId(2)),
        };
        state.cut();
        assert_eq!(state.program, Some(InputId(2)));
        assert_eq!(state.preview, Some(InputId(1)));
    }
}
