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
    pub(super) fn dispatch_session(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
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
            CoreCommand::MarkPresetSaved => {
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
        candidate.preset_dirty = false;
        self.state = candidate;
        self.timers = Timers::default();
        tx.clean = true;
        tx.full_sync = true;
        for mix in MixId::ALL {
            tx.tally(mix);
        }
    }
}
