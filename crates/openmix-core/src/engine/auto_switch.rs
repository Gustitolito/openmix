//! Engine integration of the voice-activity director: commands, the per-tick
//! `step_auto_switch`, and the atomic manual override.

use crate::auto_switch::{
    AutoSwitchDecision, AutoSwitchMeterSample, AutoSwitchRuntimeState, AutoSwitchStatus,
    ManualOverrideMode,
};
use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{CommandOutcome, StudioEventKind};
use crate::switcher::TransitionKind;

use super::tx::Tx;
use super::{Before, Dispatch, StudioEngine};

impl StudioEngine {
    /// Ephemeral, millisecond-granular director telemetry (levels, countdowns).
    /// Reading it never touches the snapshot revision.
    #[must_use]
    pub fn auto_switch_runtime(&self) -> &AutoSwitchRuntimeState {
        &self.auto_machine.rt
    }

    /// Advances the voice-activity director by `dt_us` using one consistent set of
    /// meter readings. Returns `None` (and leaves the revision untouched) unless
    /// the status changed or a camera switch fired.
    pub fn step_auto_switch(
        &mut self,
        samples: &[AutoSwitchMeterSample],
        dt_us: u64,
    ) -> Option<CommandOutcome> {
        let step = self.auto_machine.step(&self.state, samples, dt_us);
        if step.decision.is_none() && step.status == self.state.auto_switch.status {
            return None;
        }
        let before = Before::capture(&self.state);
        let mut tx = Tx::default();
        let mut status = step.status;
        let mut switched = false;
        if let Some(decision) = step.decision
            && self.execute_auto_switch(decision, &mut tx).is_ok()
        {
            switched = true;
            let mix = self.state.auto_switch.config.mix;
            let program = self.state.mix(mix).program;
            self.auto_machine.on_switched(decision, program);
            let auto = &mut self.state.auto_switch;
            auto.last_switch_reason = Some(decision.reason);
            auto.switches_performed = auto.switches_performed.saturating_add(1);
            status = self.auto_machine.guard_status(&self.state);
        }
        let changed = self.set_auto_status(status);
        if !switched && !changed {
            return None;
        }
        if changed {
            tx.event(StudioEventKind::AutoSwitchUpdated);
        }
        tx.touch();
        Some(self.commit(tx, &before))
    }

    /// Cuts or transitions the configured mix to the decided camera. Does not go
    /// through the manual-override hook and never dirties the preset.
    fn execute_auto_switch(
        &mut self,
        decision: AutoSwitchDecision,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let config = &self.state.auto_switch.config;
        let (mix, kind, duration) = (
            config.mix,
            config.transition_kind,
            config.transition_duration_ms,
        );
        self.require_input(decision.target)?;
        if self.state.mix(mix).active_transition.is_some() {
            return Err(CoreError::TransitionInProgress { mix });
        }
        let instant = kind == TransitionKind::Cut || duration == 0;
        self.dispatch_switcher(
            CoreCommand::StartTransition {
                mix,
                kind: if instant { TransitionKind::Cut } else { kind },
                duration_ms: (!instant).then_some(duration),
                target_input: Some(decision.target),
            },
            tx,
        )?;
        if !instant && self.state.mix(mix).active_transition.is_some() {
            self.auto_transition[mix.index()] = true;
        }
        tx.event(StudioEventKind::AutoSwitchSwitched {
            mix,
            target_input: decision.target,
            reason: decision.reason,
        });
        Ok(())
    }

    /// Mirrors a status into the snapshot and the runtime; true when it changed.
    fn set_auto_status(&mut self, status: AutoSwitchStatus) -> bool {
        self.auto_machine.rt.status = status;
        let slot = &mut self.state.auto_switch.status;
        let changed = *slot != status;
        *slot = status;
        changed
    }

    /// Re-derives machine state after the configuration changed (command, undo,
    /// input removal). The manual-override hold survives only while armed.
    pub(super) fn reconcile_auto_switch(&mut self, prev: &crate::AutoSwitchConfig, tx: &mut Tx) {
        self.auto_machine
            .reconcile_config(prev, &self.state.auto_switch.config);
        let status = self.auto_machine.guard_status(&self.state);
        self.set_auto_status(status);
        tx.event(StudioEventKind::AutoSwitchUpdated);
    }

    /// Fresh machine for a replaced session (`LoadPreset`, `ResetStudio`, recovery).
    pub(super) fn reset_auto_switch_session(&mut self) {
        self.auto_machine = crate::auto_switch::AutoSwitchMachine::default();
        self.auto_transition = [false; 4];
        let status = self.auto_machine.guard_status(&self.state);
        self.set_auto_status(status);
        self.state.auto_switch.last_switch_reason = None;
        self.state.auto_switch.switches_performed = 0;
    }

    /// Operator switching commands that must pause or disarm the director.
    pub(super) fn is_manual_switch(&self, cmd: &CoreCommand) -> bool {
        use CoreCommand as C;
        let config = &self.state.auto_switch.config;
        if !config.enabled {
            return false;
        }
        let on_mix = |mix| mix == config.mix;
        match cmd {
            C::Cut { mix }
            | C::CutDirect { mix, .. }
            | C::StartTransition { mix, .. }
            | C::TriggerTransitionSlot { mix, .. }
            | C::QuickPlay { mix, .. }
            | C::SetTBar { mix, .. }
            | C::ReverseTransition { mix }
            | C::CancelTransition { mix } => on_mix(*mix),
            C::ToggleFadeToBlack
            | C::SetFadeToBlack { .. }
            | C::RundownGo
            | C::RundownJumpAndGo { .. }
            | C::ReplayTransitionToAir { .. }
            | C::ReplayReturnToLive { .. } => config.mix == crate::MixId::Main,
            _ => false,
        }
    }

    /// Applies the configured override mode inside the command's own transaction.
    pub(super) fn on_manual_override(&mut self, tx: &mut Tx) {
        let config = &self.state.auto_switch.config;
        let (mode, mix) = (config.manual_override_mode, config.mix);
        let status = if mode == ManualOverrideMode::Disarm {
            self.state.auto_switch.config.enabled = false;
            self.auto_machine.reset_all();
            tx.dirty();
            AutoSwitchStatus::Disabled
        } else {
            self.auto_machine
                .begin_override(&self.state.auto_switch.config);
            // Temporary operator overrides during PauseForDuration / HoldUntilNextSpeaker
            // must not dirty the preset when a timed transition finishes either.
            if self.state.mix(mix).active_transition.is_some() {
                self.auto_transition[mix.index()] = true;
            }
            AutoSwitchStatus::ManualOverrideHold
        };
        self.auto_machine.rt.active_camera = self.state.mix(mix).program;
        self.set_auto_status(status);
        tx.event(StudioEventKind::AutoSwitchUpdated);
    }

    pub(super) fn dispatch_auto_switch(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetAutoSwitchConfig { config } => {
                self.set_auto_switch_config(config, tx)?;
            }
            CoreCommand::SetAutoSwitchEnabled { enabled } => {
                let mut config = self.state.auto_switch.config.clone();
                config.enabled = enabled;
                self.set_auto_switch_config(config, tx)?;
            }
            CoreCommand::ClearAutoSwitchOverride => {
                if self.auto_machine.override_held() {
                    self.auto_machine.end_override();
                    let status = self.auto_machine.guard_status(&self.state);
                    self.set_auto_status(status);
                    tx.event(StudioEventKind::AutoSwitchUpdated);
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    fn set_auto_switch_config(
        &mut self,
        config: crate::AutoSwitchConfig,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        config.validate(|id| self.require_input(id).map(|_| ()))?;
        if config != self.state.auto_switch.config {
            let prev = std::mem::replace(&mut self.state.auto_switch.config, config);
            self.reconcile_auto_switch(&prev, tx);
            tx.dirty();
        }
        Ok(())
    }
}
