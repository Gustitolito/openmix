//! Production settings, transactional preset load, reset, and save tracking.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::StudioEventKind;
use crate::ids::{MixId, ProductionSettings};
use crate::preset::build_state;
use crate::snapshot::StudioSnapshot;

use super::tx::Tx;
use super::{Dispatch, StudioEngine, Timers};

impl StudioEngine {
    /// Install a validated recovery as an unsaved production in one commit.
    /// This local operation deliberately has no serialized command variant.
    pub fn restore_recovery(
        &mut self,
        preset: crate::StudioPreset,
    ) -> Result<crate::CommandOutcome, CoreError> {
        let candidate = build_state(preset)?;
        if self.state.has_protected_output() {
            return Err(CoreError::ProtectedOutput);
        }
        let before = super::Before::capture(&self.state);
        let mut tx = Tx::default();
        self.replace_state(candidate, &mut tx);
        self.recovered = true;
        self.history.clear_saved_checkpoint();
        tx.clean = false;
        tx.dirty();
        tx.event(StudioEventKind::PresetLoaded {
            name: "Recovered".into(),
        });
        Ok(self.commit(tx, &before))
    }

    pub(super) fn stale_recovery_report(&self, cmd: &CoreCommand) -> bool {
        match cmd {
            // A failure report is kept after a failed open has switched the output off.
            CoreCommand::ReportExternalOutputStatus { last_error, .. } => {
                !self.state.outputs.external.active && last_error.is_none()
            }
            CoreCommand::ReportReplayRuntime { .. } => {
                !self.state.replay.recording
                    && self.state.replay.events.is_empty()
                    && !self
                        .state
                        .replay
                        .channels
                        .iter()
                        .any(|channel| channel.playing)
            }
            _ => false,
        }
    }

    pub(super) fn dispatch_session(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::Undo => self.apply_config_history(true, tx)?,
            CoreCommand::Redo => self.apply_config_history(false, tx)?,
            CoreCommand::SetProductionSettings(settings) => {
                settings.validate()?;
                if self.state.production != settings {
                    let resample = self.state.production.sample_rate_hz != settings.sample_rate_hz;
                    self.state.production = settings;
                    tx.event(StudioEventKind::ProductionSettingsChanged);
                    tx.full_sync |= resample;
                    tx.dirty();
                }
            }
            CoreCommand::LoadPreset { preset } => {
                let name = preset.metadata.name.clone();
                let mut candidate = build_state(*preset)?;
                if self.state.has_protected_output() {
                    return Err(CoreError::ProtectedOutput);
                }
                // Spec §5.2: loading a preset rewinds the ephemeral clock.
                candidate.clock_us = 0;
                self.replace_state(candidate, tx);
                tx.event(StudioEventKind::PresetLoaded { name });
            }
            CoreCommand::ResetStudio => {
                if self.state.has_protected_output() {
                    return Err(CoreError::ProtectedOutput);
                }
                let mut candidate = StudioSnapshot::new(ProductionSettings::default());
                // Reset keeps `clock_us` so timestamps stay monotonic.
                candidate.clock_us = self.state.clock_us;
                self.replace_state(candidate, tx);
                tx.event(StudioEventKind::StudioReset);
            }
            // Snapshot revisions are monotonic across session replacements. A
            // delayed write can span ticks, but never another persistent edit.
            CoreCommand::MarkPresetSavedAt { revision }
                if revision < self.preset_revision || revision > self.state.revision => {}
            CoreCommand::MarkPresetSaved | CoreCommand::MarkPresetSavedAt { .. } => {
                if self.state.preset_dirty {
                    tx.clean = true;
                    tx.touch();
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    /// Atomically swaps in a validated clean state. The revision counter stays
    /// monotonic (the commit bumps it); `clock_us` is taken from the candidate,
    /// which each caller sets explicitly.
    fn replace_state(&mut self, mut candidate: StudioSnapshot, tx: &mut Tx) {
        candidate.revision = self.state.revision;
        candidate.session_revision = self.state.revision.saturating_add(1);
        candidate.preset_dirty = false;
        candidate.rundown.reset_runtime();
        self.history = super::history::History::new(&candidate);
        self.state = candidate;
        self.recovered = false;
        self.timers = Timers::default();
        tx.clean = true;
        tx.full_sync = true;
        for mix in MixId::ALL {
            tx.tally(mix);
        }
    }
}
