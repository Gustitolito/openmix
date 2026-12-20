//! Per-command transaction accumulator.

use std::collections::BTreeSet;

use crate::event::{AudioControlDelta, StudioEventKind};
use crate::ids::{InputId, MixId};

/// Collects the side effects of one `apply()` / `tick()` call. Nothing collected
/// here is visible until `StudioEngine::commit` stamps it with the new revision.
#[derive(Debug, Default, Clone)]
pub(super) struct Tx {
    pub(super) events: Vec<StudioEventKind>,
    pub(super) audio: Vec<AudioControlDelta>,
    /// Any state changed (revision must bump).
    pub(super) mutated: bool,
    /// Persisted configuration changed (`preset_dirty = true`).
    pub(super) dirty: bool,
    /// Command resets `preset_dirty = false` (`LoadPreset`, `ResetStudio`, `MarkPresetSaved`).
    pub(super) clean: bool,
    /// Emit a single `AudioControlDelta::FullSync` instead of per-input deltas.
    pub(super) full_sync: bool,
    /// Mixes that must emit `TallyChanged`.
    pub(super) tally: [bool; 4],
    /// Inputs whose audio state changed (emit `InputUpdated` + `InputAudioChanged`).
    pub(super) audio_inputs: BTreeSet<InputId>,
    /// Inputs added by this command (emit `AudioControlDelta::InputAdded`).
    pub(super) added_inputs: Vec<InputId>,
}

impl Tx {
    pub(super) fn touch(&mut self) {
        self.mutated = true;
    }

    pub(super) fn dirty(&mut self) {
        self.mutated = true;
        self.dirty = true;
    }

    pub(super) fn event(&mut self, kind: StudioEventKind) {
        self.mutated = true;
        self.events.push(kind);
    }

    pub(super) fn audio(&mut self, delta: AudioControlDelta) {
        self.mutated = true;
        self.audio.push(delta);
    }

    pub(super) fn tally(&mut self, mix: MixId) {
        self.mutated = true;
        self.tally[mix.index()] = true;
    }

    pub(super) fn input_audio(&mut self, id: InputId) {
        self.mutated = true;
        self.audio_inputs.insert(id);
    }
}
