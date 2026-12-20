//! Deterministic live show rundown state machine, timers, actions, and fault handling.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::StudioEventKind;
use crate::ids::{InputId, MixId};
use crate::input::{InputSourceConfig, InputState};
use crate::rundown::{
    CueAdvanceMode, CueHealthIssue, MAX_RUNDOWN_CUES, PairedOverlayAction, RundownCue,
    RundownCueAction, RundownDataRowOperation, RundownDefinition, RundownFault, RundownFaultKind,
    RundownMediaOperation, RundownOverlayOperation, RundownState, RundownStatus,
    validate_rundown_name,
};
use crate::switcher::{TransitionDriver, TransitionKind};
use crate::trim::CueId;

use super::tx::Tx;
use super::{Dispatch, StudioEngine, advance_elapsed};

fn saturating_u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn first_eligible_from(cues: &[RundownCue], start: usize) -> Option<CueId> {
    cues.get(start..)?
        .iter()
        .find(|cue| !cue.skipped)
        .map(|cue| cue.id)
}

fn next_eligible_after(cues: &[RundownCue], cue_id: CueId) -> Option<CueId> {
    let idx = cues.iter().position(|cue| cue.id == cue_id)?;
    first_eligible_from(cues, idx + 1)
}

impl StudioEngine {
    pub(super) fn dispatch_rundown(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::RundownGo => self.rundown_go(tx)?,
            CoreCommand::RundownSetHold { held } => self.rundown_set_hold(held, tx),
            CoreCommand::RundownToggleHold => {
                let held = self.state.rundown.status != RundownStatus::Held;
                self.rundown_set_hold(held, tx);
            }
            CoreCommand::RundownSkip { cue_id } => self.rundown_skip(cue_id, tx)?,
            CoreCommand::RundownSetCueSkipped { cue_id, skipped } => {
                self.rundown_set_cue_skipped(cue_id, skipped, tx)?;
            }
            CoreCommand::RundownSelectNext { cue_id } => self.rundown_select_next(cue_id, tx)?,
            CoreCommand::RundownJumpAndGo { cue_id } => self.rundown_jump_and_go(cue_id, tx)?,
            CoreCommand::RundownStop => self.rundown_stop(tx),
            CoreCommand::RundownSetAutoAdvance { enabled } => {
                self.rundown_set_auto_advance(enabled, tx);
            }
            CoreCommand::RundownToggleAutoAdvance => {
                let next = !self.state.rundown.definition.auto_advance_enabled;
                self.rundown_set_auto_advance(next, tx);
            }
            CoreCommand::RundownSetAutoPreviewNext { enabled } => {
                if self.state.rundown.definition.auto_preview_next != enabled {
                    std::sync::Arc::make_mut(&mut self.state.rundown.definition)
                        .auto_preview_next = enabled;
                    tx.event(StudioEventKind::RundownUpdated);
                    tx.dirty();
                }
            }
            CoreCommand::RundownSetName { name } => {
                validate_rundown_name(&name)?;
                if self.state.rundown.definition.name != name {
                    std::sync::Arc::make_mut(&mut self.state.rundown.definition).name = name;
                    tx.event(StudioEventKind::RundownUpdated);
                    tx.dirty();
                }
            }
            CoreCommand::RundownAddCue { cue, insert_at } => {
                self.rundown_add_cue(cue, insert_at, tx)?;
            }
            CoreCommand::RundownUpdateCue { cue } => self.rundown_update_cue(cue, tx)?,
            CoreCommand::RundownRemoveCue { cue_id } => self.rundown_remove_cue(cue_id, tx)?,
            CoreCommand::RundownReorderCue { cue_id, new_index } => {
                self.rundown_reorder_cue(cue_id, new_index, tx)?;
            }
            CoreCommand::RundownReplace { definition } => self.rundown_replace(definition, tx)?,
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    /// Advances rundown timers on `tick(dt_us)` and evaluates deterministic auto-advance.
    pub(super) fn tick_rundown(&mut self, dt_us: u64, tx: &mut Tx) {
        if self.timers.rundown_pending_preview
            && self.state.mix(MixId::Main).active_transition.is_none()
        {
            self.timers.rundown_pending_preview = false;
            self.apply_auto_preview_next(tx);
        }

        if !self.state.rundown.is_active() {
            return;
        }

        let was_overtime = self.state.rundown.is_overtime();
        advance_elapsed(
            &mut self.timers.rundown_cue_us,
            &mut self.state.rundown.cue_elapsed_ms,
            dt_us,
        );
        advance_elapsed(
            &mut self.timers.rundown_show_us,
            &mut self.state.rundown.show_elapsed_ms,
            dt_us,
        );
        self.recompute_rundown_timing();
        // Wake event-driven TCP subscribers only on the timer edge.
        if !was_overtime && self.state.rundown.is_overtime() {
            tx.event(StudioEventKind::RundownUpdated);
        }

        let Some(active) = self.state.rundown.active_cue() else {
            return;
        };
        let duration_triggered = active.advance_mode == CueAdvanceMode::AutoOnDuration
            && active.planned_duration_ms > 0
            && self.state.rundown.cue_elapsed_ms >= active.planned_duration_ms;
        let media_triggered = self.media_completed_for_cue(active, &tx.events);

        if self.state.rundown.status == RundownStatus::Held {
            if duration_triggered || media_triggered {
                self.timers.rundown_auto_advance_missed = true;
            }
            return;
        }

        if !self.state.rundown.definition.auto_advance_enabled {
            return;
        }

        let should_advance =
            (duration_triggered && !self.timers.rundown_auto_advance_missed) || media_triggered;
        if should_advance {
            self.try_auto_advance(tx);
        }
    }

    /// Post-dispatch hook called from `StudioEngine::apply` after any mutating command.
    ///
    /// Keeps per-cue target health synchronized (for example after `RemoveInput`,
    /// `RemoveDataSource`, or trim edits), completes deferred `auto_preview_next`, and
    /// handles non-simulated `ReportInputPlayback` completion triggers.
    pub(super) fn after_dispatch_rundown(&mut self, tx: &mut Tx) {
        if self.timers.rundown_pending_preview
            && self.state.mix(MixId::Main).active_transition.is_none()
        {
            self.timers.rundown_pending_preview = false;
            self.apply_auto_preview_next(tx);
        }

        if !self.state.rundown.definition.cues.is_empty()
            && (tx.dirty
                || tx
                    .events
                    .iter()
                    .any(|event| matches!(event, StudioEventKind::InputUpdated { .. })))
        {
            RundownState::refresh_health(&mut self.state);
        }

        if !self.state.rundown.is_active() {
            return;
        }

        let Some(active) = self.state.rundown.active_cue() else {
            return;
        };
        if !self.media_completed_for_cue(active, &tx.events) {
            return;
        }
        if self.state.rundown.status == RundownStatus::Held {
            self.timers.rundown_auto_advance_missed = true;
            return;
        }
        if self.state.rundown.definition.auto_advance_enabled {
            self.try_auto_advance(tx);
        }
    }

    // --- Operator controls ----------------------------------------------------

    fn rundown_go(&mut self, tx: &mut Tx) -> Result<(), CoreError> {
        let Some(cue_id) = self.state.rundown.effective_next_cue_id() else {
            return Err(CoreError::InvalidOperation(
                "no eligible rundown cue armed to execute".into(),
            ));
        };
        let cue = self
            .state
            .rundown
            .cue_by_id(cue_id)
            .cloned()
            .ok_or_else(|| CoreError::InvalidOperation("armed next cue no longer exists".into()))?;
        if cue.skipped {
            return Err(CoreError::InvalidOperation(
                "armed next cue is skipped".into(),
            ));
        }
        self.execute_cue(&cue, false, tx)
    }

    fn rundown_jump_and_go(&mut self, cue_id: CueId, tx: &mut Tx) -> Result<(), CoreError> {
        let cue = self.require_cue(cue_id)?.clone();
        if cue.skipped {
            return Err(CoreError::InvalidOperation(
                "cannot execute a skipped rundown cue; unskip it first".into(),
            ));
        }
        self.execute_cue(&cue, false, tx)
    }

    fn rundown_set_hold(&mut self, held: bool, tx: &mut Tx) {
        let status = self.state.rundown.status;
        match (status, held) {
            (RundownStatus::Idle, _)
            | (RundownStatus::Held, true)
            | (RundownStatus::Running, false) => {}
            (RundownStatus::Running, true) => {
                self.state.rundown.status = RundownStatus::Held;
                self.emit_rundown_state_changed(tx);
            }
            (RundownStatus::Held, false) => {
                if let Some(active) = self.state.rundown.active_cue()
                    && active.advance_mode == CueAdvanceMode::AutoOnDuration
                    && active.planned_duration_ms > 0
                    && self.state.rundown.cue_elapsed_ms >= active.planned_duration_ms
                {
                    // Releasing HOLD past deadline must not surprise-fire immediately.
                    self.timers.rundown_auto_advance_missed = true;
                }
                self.state.rundown.status = RundownStatus::Running;
                self.state.rundown.fault = None;
                self.emit_rundown_state_changed(tx);
            }
        }
    }

    fn rundown_skip(&mut self, cue_id: Option<CueId>, tx: &mut Tx) -> Result<(), CoreError> {
        let Some(target) = cue_id.or_else(|| self.state.rundown.effective_next_cue_id()) else {
            return Ok(());
        };
        self.rundown_set_cue_skipped(target, true, tx)
    }

    fn rundown_set_cue_skipped(
        &mut self,
        cue_id: CueId,
        skipped: bool,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let idx = self.require_cue_index(cue_id)?;
        if skipped && self.state.rundown.active_cue_id == Some(cue_id) {
            return Err(CoreError::InvalidOperation(
                "cannot skip the currently active rundown cue".into(),
            ));
        }
        if self.state.rundown.definition.cues[idx].skipped == skipped {
            return Ok(());
        }
        std::sync::Arc::make_mut(&mut self.state.rundown.definition).cues[idx].skipped = skipped;
        let previous_next = self.state.rundown.next_cue_id;
        if skipped {
            if self.state.rundown.next_cue_id == Some(cue_id) {
                self.state.rundown.next_cue_id =
                    first_eligible_from(&self.state.rundown.definition.cues, idx + 1);
            }
        } else {
            self.restore_next_on_unskip(idx, cue_id);
        }
        self.state.rundown.show_planned_total_ms = self.state.rundown.definition.planned_total_ms();
        tx.event(StudioEventKind::RundownUpdated);
        if self.state.rundown.next_cue_id != previous_next {
            self.emit_rundown_state_changed(tx);
            if self.state.rundown.is_active()
                && self.state.rundown.definition.auto_preview_next
                && self.state.mix(MixId::Main).active_transition.is_none()
            {
                self.apply_auto_preview_next(tx);
            }
        }
        tx.dirty();
        Ok(())
    }

    fn rundown_select_next(&mut self, cue_id: CueId, tx: &mut Tx) -> Result<(), CoreError> {
        let cue = self.require_cue(cue_id)?;
        if cue.skipped {
            return Err(CoreError::InvalidOperation(
                "cannot arm a skipped rundown cue as next".into(),
            ));
        }
        if self.state.rundown.next_cue_id == Some(cue_id) {
            return Ok(());
        }
        self.state.rundown.next_cue_id = Some(cue_id);
        self.emit_rundown_state_changed(tx);
        if self.state.rundown.is_active()
            && self.state.rundown.definition.auto_preview_next
            && self.state.mix(MixId::Main).active_transition.is_none()
        {
            self.apply_auto_preview_next(tx);
        }
        Ok(())
    }

    fn rundown_stop(&mut self, tx: &mut Tx) {
        let r = &self.state.rundown;
        let already_clean = r.status == RundownStatus::Idle
            && r.active_cue_id.is_none()
            && r.next_cue_id.is_none()
            && r.cue_elapsed_ms == 0
            && r.show_elapsed_ms == 0
            && r.show_variance_ms == 0
            && r.fault.is_none();
        if already_clean {
            return;
        }
        self.disarm_rundown();
        self.emit_rundown_state_changed(tx);
    }

    fn rundown_set_auto_advance(&mut self, enabled: bool, tx: &mut Tx) {
        if self.state.rundown.definition.auto_advance_enabled == enabled {
            return;
        }
        std::sync::Arc::make_mut(&mut self.state.rundown.definition).auto_advance_enabled = enabled;
        if enabled
            && self.state.rundown.is_active()
            && let Some(active) = self.state.rundown.active_cue()
            && active.advance_mode == CueAdvanceMode::AutoOnDuration
            && active.planned_duration_ms > 0
            && self.state.rundown.cue_elapsed_ms >= active.planned_duration_ms
        {
            self.timers.rundown_auto_advance_missed = true;
        }
        tx.event(StudioEventKind::RundownUpdated);
        self.emit_rundown_state_changed(tx);
        tx.dirty();
    }

    // --- Live editing CRUD ----------------------------------------------------

    fn rundown_add_cue(
        &mut self,
        cue: RundownCue,
        insert_at: Option<usize>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        cue.validate()?;
        let cues = &self.state.rundown.definition.cues;
        if cues.len() >= MAX_RUNDOWN_CUES {
            return Err(CoreError::InvalidParameter {
                field: "cues",
                detail: format!("rundown exceeds maximum of {MAX_RUNDOWN_CUES} cues"),
            });
        }
        if cues.iter().any(|existing| existing.id == cue.id) {
            return Err(CoreError::InvalidParameter {
                field: "id",
                detail: format!("duplicate rundown cue id {}", cue.id),
            });
        }
        let index = match insert_at {
            Some(pos) if pos <= cues.len() => pos,
            Some(pos) => {
                return Err(CoreError::InvalidParameter {
                    field: "insert_at",
                    detail: format!("{pos} out of bounds for {} cues", cues.len()),
                });
            }
            None => cues.len(),
        };
        let cue_id = cue.id;
        let skipped = cue.skipped;
        std::sync::Arc::make_mut(&mut self.state.rundown.definition)
            .cues
            .insert(index, cue);

        let previous_next = self.state.rundown.next_cue_id;
        if !skipped
            && self.state.rundown.is_active()
            && self.state.rundown.next_cue_id.is_none()
            && let Some(active_id) = self.state.rundown.active_cue_id
            && let Some(active_idx) = self.state.rundown.cue_index(active_id)
            && index > active_idx
        {
            self.state.rundown.next_cue_id = Some(cue_id);
        }

        self.state.rundown.show_planned_total_ms = self.state.rundown.definition.planned_total_ms();
        RundownState::refresh_health(&mut self.state);
        tx.event(StudioEventKind::RundownUpdated);
        if self.state.rundown.next_cue_id != previous_next {
            self.emit_rundown_state_changed(tx);
        }
        tx.dirty();
        Ok(())
    }

    fn rundown_update_cue(&mut self, cue: RundownCue, tx: &mut Tx) -> Result<(), CoreError> {
        cue.validate()?;
        let idx = self.require_cue_index(cue.id)?;
        if self.state.rundown.definition.cues[idx] == cue {
            return Ok(());
        }
        if cue.skipped && self.state.rundown.active_cue_id == Some(cue.id) {
            return Err(CoreError::InvalidOperation(
                "cannot skip the currently active rundown cue".into(),
            ));
        }

        let cue_id = cue.id;
        let was_skipped = self.state.rundown.definition.cues[idx].skipped;
        let now_skipped = cue.skipped;
        let new_planned = cue.planned_duration_ms;
        let new_mode = cue.advance_mode;
        std::sync::Arc::make_mut(&mut self.state.rundown.definition).cues[idx] = cue;

        let previous_next = self.state.rundown.next_cue_id;
        if self.state.rundown.active_cue_id == Some(cue_id) {
            // Preserve `cue_elapsed_ms`; recalculate remaining/overrun and variance immediately.
            self.state.rundown.cue_planned_ms = new_planned;
            if new_mode == CueAdvanceMode::AutoOnDuration
                && new_planned > self.state.rundown.cue_elapsed_ms
            {
                self.timers.rundown_auto_advance_missed = false;
            }
            self.recompute_rundown_timing();
        }
        if !was_skipped && now_skipped && self.state.rundown.next_cue_id == Some(cue_id) {
            self.state.rundown.next_cue_id =
                first_eligible_from(&self.state.rundown.definition.cues, idx + 1);
        } else if was_skipped && !now_skipped {
            self.restore_next_on_unskip(idx, cue_id);
        }

        self.state.rundown.show_planned_total_ms = self.state.rundown.definition.planned_total_ms();
        RundownState::refresh_health(&mut self.state);
        tx.event(StudioEventKind::RundownUpdated);
        if self.state.rundown.next_cue_id != previous_next {
            self.emit_rundown_state_changed(tx);
            if self.state.rundown.is_active()
                && self.state.rundown.definition.auto_preview_next
                && self.state.mix(MixId::Main).active_transition.is_none()
            {
                self.apply_auto_preview_next(tx);
            }
        }
        tx.dirty();
        Ok(())
    }

    fn rundown_remove_cue(&mut self, cue_id: CueId, tx: &mut Tx) -> Result<(), CoreError> {
        let idx = self.require_cue_index(cue_id)?;
        std::sync::Arc::make_mut(&mut self.state.rundown.definition)
            .cues
            .remove(idx);

        let mut state_changed = false;
        if self.state.rundown.active_cue_id == Some(cue_id) {
            // Deleting the active cue disarms to Idle cleanly without cutting Program.
            self.disarm_rundown();
            state_changed = true;
        } else if self.state.rundown.next_cue_id == Some(cue_id) {
            // Deleting the armed next cue advances to the next eligible cue.
            self.state.rundown.next_cue_id =
                first_eligible_from(&self.state.rundown.definition.cues, idx);
            state_changed = true;
            if self.state.rundown.is_active()
                && self.state.rundown.definition.auto_preview_next
                && self.state.mix(MixId::Main).active_transition.is_none()
            {
                self.apply_auto_preview_next(tx);
            }
        }
        if self
            .state
            .rundown
            .fault
            .as_ref()
            .and_then(|fault| fault.cue_id)
            == Some(cue_id)
        {
            self.state.rundown.fault = None;
            state_changed = true;
        }

        self.state.rundown.show_planned_total_ms = self.state.rundown.definition.planned_total_ms();
        RundownState::refresh_health(&mut self.state);
        tx.event(StudioEventKind::RundownUpdated);
        if state_changed {
            self.emit_rundown_state_changed(tx);
        }
        tx.dirty();
        Ok(())
    }

    fn rundown_reorder_cue(
        &mut self,
        cue_id: CueId,
        new_index: usize,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let from = self.require_cue_index(cue_id)?;
        let len = self.state.rundown.definition.cues.len();
        if new_index >= len {
            return Err(CoreError::InvalidParameter {
                field: "new_index",
                detail: format!("{new_index} out of bounds for {len} cues"),
            });
        }
        if from == new_index {
            return Ok(());
        }
        let cue = std::sync::Arc::make_mut(&mut self.state.rundown.definition)
            .cues
            .remove(from);
        std::sync::Arc::make_mut(&mut self.state.rundown.definition)
            .cues
            .insert(new_index, cue);
        tx.event(StudioEventKind::RundownUpdated);
        tx.dirty();
        Ok(())
    }

    fn rundown_replace(
        &mut self,
        definition: RundownDefinition,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        definition.validate()?;
        let was_active = self.state.rundown.is_active()
            || self.state.rundown.next_cue_id.is_some()
            || self.state.rundown.fault.is_some();
        if *self.state.rundown.definition == definition && !was_active {
            return Ok(());
        }
        self.state.rundown = RundownState::from_definition(definition);
        self.reset_rundown_timers();
        RundownState::refresh_health(&mut self.state);
        tx.event(StudioEventKind::RundownUpdated);
        self.emit_rundown_state_changed(tx);
        tx.dirty();
        Ok(())
    }

    // --- Execution, auto-advance, and timing internals ------------------------

    fn try_auto_advance(&mut self, tx: &mut Tx) {
        let Some(next_id) = self.state.rundown.next_cue_id else {
            // End of show: keep the final cue running cleanly without raising a fault.
            self.timers.rundown_auto_advance_missed = true;
            return;
        };
        let Some(next_cue) = self.state.rundown.cue_by_id(next_id).cloned() else {
            self.halt_with_fault(
                Some(next_id),
                RundownFaultKind::InvalidTarget,
                format!("armed next cue {next_id} no longer exists"),
                tx,
            );
            return;
        };
        if next_cue.skipped {
            self.halt_with_fault(
                Some(next_id),
                RundownFaultKind::InvalidTarget,
                format!("armed next cue {next_id} is skipped"),
                tx,
            );
            return;
        }
        if let Err(err) = self.validate_cue_for_execution(&next_cue) {
            let kind = if matches!(err, CoreError::TransitionInProgress { .. }) {
                RundownFaultKind::ExecutionFailed
            } else {
                RundownFaultKind::InvalidTarget
            };
            self.halt_with_fault(Some(next_id), kind, err.to_string(), tx);
            return;
        }
        let first_cue_event = tx.events.len();
        if let Err(err) = self.execute_cue(&next_cue, true, tx) {
            self.halt_with_fault(
                Some(next_id),
                RundownFaultKind::ExecutionFailed,
                err.to_string(),
                tx,
            );
            return;
        }

        // Zero-duration / single-tick multi-step chain guard: at most one auto-advance
        // step may execute per tick. If the newly entered cue would immediately chain
        // again in the same tick, halt into Held with a visible fault instead of looping.
        let chains_zero_duration = next_cue.advance_mode == CueAdvanceMode::AutoOnDuration
            && next_cue.planned_duration_ms == 0;
        let chains_same_tick_media =
            self.media_completed_for_cue(&next_cue, &tx.events[first_cue_event..]);
        if chains_zero_duration || chains_same_tick_media {
            self.halt_with_fault(
                Some(next_cue.id),
                RundownFaultKind::ZeroDurationChain,
                "auto-advance halted to prevent multi-step zero-duration chaining in a single tick"
                    .into(),
                tx,
            );
        }
    }

    fn halt_with_fault(
        &mut self,
        cue_id: Option<CueId>,
        kind: RundownFaultKind,
        detail: String,
        tx: &mut Tx,
    ) {
        self.state.rundown.status = RundownStatus::Held;
        self.state.rundown.fault = Some(RundownFault {
            cue_id,
            kind,
            detail,
        });
        self.timers.rundown_auto_advance_missed = true;
        tx.event(StudioEventKind::RundownFaultRaised {
            cue_id,
            fault: kind,
        });
        self.emit_rundown_state_changed(tx);
    }

    fn execute_cue(
        &mut self,
        cue: &RundownCue,
        auto_advanced: bool,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        // Atomic validation first: any error returns before mutating studio or rundown state.
        self.validate_cue_for_execution(cue)?;

        // A cue can seek, switch and then change overlays. Publish those changes
        // together, including on automatic advances sharing a tick transaction.
        if !matches!(cue.action, RundownCueAction::SegmentMarker) {
            let mut staged = self.clone();
            let mut effects = tx.clone();
            staged.execute_cue_action(cue, &mut effects)?;
            *self = staged;
            *tx = effects;
        }

        // Accumulate completed cue variance before switching to the new active cue.
        if self.state.rundown.is_active() && self.state.rundown.cue_planned_ms > 0 {
            let delta = saturating_u64_to_i64(self.state.rundown.cue_elapsed_ms)
                .saturating_sub(saturating_u64_to_i64(self.state.rundown.cue_planned_ms));
            self.timers.rundown_completed_variance_ms = self
                .timers
                .rundown_completed_variance_ms
                .saturating_add(delta);
        }

        // Update rundown runtime state.
        self.state.rundown.status = RundownStatus::Running;
        self.state.rundown.active_cue_id = Some(cue.id);
        self.state.rundown.next_cue_id =
            next_eligible_after(&self.state.rundown.definition.cues, cue.id);
        self.state.rundown.cue_planned_ms = cue.planned_duration_ms;
        self.state.rundown.cue_elapsed_ms = 0;
        self.state.rundown.fault = None;
        self.timers.rundown_cue_us = 0;
        self.timers.rundown_auto_advance_missed = false;
        self.recompute_rundown_timing();

        if self.state.rundown.definition.auto_preview_next {
            if self.state.mix(MixId::Main).active_transition.is_none() {
                self.timers.rundown_pending_preview = false;
                self.apply_auto_preview_next(tx);
            } else {
                self.timers.rundown_pending_preview = true;
            }
        } else {
            self.timers.rundown_pending_preview = false;
        }

        tx.event(StudioEventKind::RundownCueExecuted {
            cue_id: cue.id,
            auto_advanced,
        });
        self.emit_rundown_state_changed(tx);
        Ok(())
    }

    fn validate_cue_for_execution(&self, cue: &RundownCue) -> Result<(), CoreError> {
        cue.validate()?;
        if let Some(issue) = RundownState::evaluate_cue_health(&self.state, cue) {
            return Err(health_issue_to_error(issue));
        }
        if let RundownCueAction::SwitchProgram { input_id, .. } = &cue.action
            && cue.transition.is_some()
        {
            let main = self.state.mix(MixId::Main);
            if let Some(active) = &main.active_transition
                && (active.driver == TransitionDriver::Auto || Some(*input_id) != active.to)
            {
                return Err(CoreError::TransitionInProgress { mix: MixId::Main });
            }
        }
        Ok(())
    }

    fn execute_cue_action(&mut self, cue: &RundownCue, tx: &mut Tx) -> Result<(), CoreError> {
        match &cue.action {
            RundownCueAction::SwitchProgram {
                input_id,
                playlist_index,
                cue_point_id,
                overlay_action,
            } => self.execute_switch_program(
                *input_id,
                *playlist_index,
                *cue_point_id,
                cue.transition,
                overlay_action.as_ref(),
                tx,
            ),
            RundownCueAction::OverlayControl {
                channel,
                operation,
                input_id,
            } => self.execute_overlay_control(*channel, *operation, *input_id, tx),
            RundownCueAction::MediaPlayback {
                input_id,
                operation,
                playlist_index,
                cue_point_id,
            } => self.execute_media_playback(
                *input_id,
                *operation,
                *playlist_index,
                *cue_point_id,
                tx,
            ),
            RundownCueAction::TitleAnimation { input_id, phase } => {
                self.dispatch_visual(
                    CoreCommand::TriggerTitleAnimation {
                        id: *input_id,
                        phase: *phase,
                    },
                    tx,
                )?;
                Ok(())
            }
            RundownCueAction::DataSourceRow {
                source_id,
                operation,
            } => self.execute_data_row(*source_id, *operation, tx),
            RundownCueAction::SegmentMarker => Ok(()),
        }
    }

    fn execute_switch_program(
        &mut self,
        input_id: InputId,
        playlist_index: Option<usize>,
        cue_point_id: Option<CueId>,
        transition: Option<crate::rundown::RundownTransitionOverride>,
        overlay_action: Option<&PairedOverlayAction>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        if let Some(index) = playlist_index {
            self.dispatch_playback(
                CoreCommand::SelectPlaylistItem {
                    id: input_id,
                    index,
                },
                tx,
            )?;
        }
        if let Some(transition) = transition {
            let duration = if transition.kind == TransitionKind::Cut {
                Some(0)
            } else {
                transition.duration_ms
            };
            self.dispatch_switcher(
                CoreCommand::StartTransition {
                    mix: MixId::Main,
                    kind: transition.kind,
                    duration_ms: duration,
                    target_input: Some(input_id),
                },
                tx,
            )?;
        } else {
            self.dispatch_switcher(
                CoreCommand::CutDirect {
                    mix: MixId::Main,
                    input: input_id,
                },
                tx,
            )?;
        }
        if let Some(cp_id) = cue_point_id {
            self.dispatch_playback(
                CoreCommand::JumpToCue {
                    input: input_id,
                    cue: cp_id,
                },
                tx,
            )?;
        }
        if let Some(overlay) = overlay_action {
            self.execute_paired_overlay(overlay, tx)?;
        }
        Ok(())
    }

    fn execute_overlay_control(
        &mut self,
        channel: crate::ids::OverlayChannel,
        operation: RundownOverlayOperation,
        input_id: Option<InputId>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let cmd = match operation {
            RundownOverlayOperation::In => {
                let input = input_id.ok_or_else(|| CoreError::InvalidParameter {
                    field: "input_id",
                    detail: "overlay In action requires input_id".into(),
                })?;
                CoreCommand::OverlayIn { channel, input }
            }
            RundownOverlayOperation::Out => CoreCommand::OverlayOut { channel },
            RundownOverlayOperation::Toggle => {
                let input = input_id.ok_or_else(|| CoreError::InvalidParameter {
                    field: "input_id",
                    detail: "overlay Toggle action requires input_id".into(),
                })?;
                CoreCommand::OverlayToggle { channel, input }
            }
            RundownOverlayOperation::Off => CoreCommand::OverlayOff { channel },
        };
        self.dispatch_overlays(cmd, tx)?;
        Ok(())
    }

    fn execute_media_playback(
        &mut self,
        input_id: InputId,
        operation: RundownMediaOperation,
        playlist_index: Option<usize>,
        cue_point_id: Option<CueId>,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        if let Some(index) = playlist_index {
            self.dispatch_playback(
                CoreCommand::SelectPlaylistItem {
                    id: input_id,
                    index,
                },
                tx,
            )?;
        }
        match operation {
            RundownMediaOperation::Play => {
                if let Some(cp_id) = cue_point_id {
                    self.dispatch_playback(
                        CoreCommand::JumpToCue {
                            input: input_id,
                            cue: cp_id,
                        },
                        tx,
                    )?;
                }
                self.dispatch_playback(CoreCommand::PlayInput { id: input_id }, tx)?;
            }
            RundownMediaOperation::Restart => {
                if let Some(cp_id) = cue_point_id {
                    self.dispatch_playback(
                        CoreCommand::JumpToCue {
                            input: input_id,
                            cue: cp_id,
                        },
                        tx,
                    )?;
                } else {
                    self.dispatch_playback(CoreCommand::RestartInput { id: input_id }, tx)?;
                }
                self.dispatch_playback(CoreCommand::PlayInput { id: input_id }, tx)?;
            }
            RundownMediaOperation::Pause => {
                if let Some(cp_id) = cue_point_id {
                    self.dispatch_playback(
                        CoreCommand::JumpToCue {
                            input: input_id,
                            cue: cp_id,
                        },
                        tx,
                    )?;
                }
                self.dispatch_playback(CoreCommand::PauseInput { id: input_id }, tx)?;
            }
        }
        Ok(())
    }

    fn execute_data_row(
        &mut self,
        source_id: crate::data::DataSourceId,
        operation: RundownDataRowOperation,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        match operation {
            RundownDataRowOperation::Select { row } => {
                self.dispatch_data(CoreCommand::SetDataSourceRow { id: source_id, row }, tx)?;
            }
            RundownDataRowOperation::Step { delta } => {
                let step = isize::try_from(delta).unwrap_or(if delta < 0 {
                    isize::MIN
                } else {
                    isize::MAX
                });
                self.dispatch_data(
                    CoreCommand::StepDataSourceRow {
                        id: source_id,
                        delta: step,
                    },
                    tx,
                )?;
            }
        }
        Ok(())
    }

    fn execute_paired_overlay(
        &mut self,
        action: &PairedOverlayAction,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let cmd = match *action {
            PairedOverlayAction::OverlayIn { channel, input_id } => CoreCommand::OverlayIn {
                channel,
                input: input_id,
            },
            PairedOverlayAction::OverlayOut { channel } => CoreCommand::OverlayOut { channel },
            PairedOverlayAction::OverlayToggle { channel, input_id } => {
                CoreCommand::OverlayToggle {
                    channel,
                    input: input_id,
                }
            }
            PairedOverlayAction::OverlayOff { channel } => CoreCommand::OverlayOff { channel },
            PairedOverlayAction::ClearAll { immediate } => CoreCommand::OverlayAllOff { immediate },
        };
        self.dispatch_overlays(cmd, tx)?;
        Ok(())
    }

    fn apply_auto_preview_next(&mut self, tx: &mut Tx) {
        let Some(next_id) = self.state.rundown.next_cue_id else {
            return;
        };
        let Some(start_idx) = self.state.rundown.cue_index(next_id) else {
            return;
        };
        let next_input = self.state.rundown.definition.cues[start_idx..]
            .iter()
            .filter(|cue| !cue.skipped)
            .find_map(|cue| {
                cue.action
                    .switch_program_input()
                    .filter(|id| self.state.contains_input(*id))
            });
        if let Some(input) = next_input
            && self.state.mix(MixId::Main).preview != Some(input)
        {
            self.mix_mut(MixId::Main).preview = Some(input);
            tx.tally(MixId::Main);
        }
    }

    fn media_completed_for_cue(&self, cue: &RundownCue, events: &[StudioEventKind]) -> bool {
        if cue.advance_mode != CueAdvanceMode::AutoOnMediaComplete {
            return false;
        }
        let Some((target_id, playlist_index)) = cue.action.media_completion_target() else {
            return false;
        };
        if let Some(expected) = playlist_index && events.iter().any(|e| {
            matches!(e, StudioEventKind::PlaylistEntryCompleted {id,index} if *id == target_id && *index == expected)
        }) {
            return true;
        }
        let completed_this_tx = events.iter().any(|event| {
            matches!(event, StudioEventKind::InputPlaybackCompleted { id } if *id == target_id)
        });
        if !completed_this_tx {
            return false;
        }
        let Some(record) = self.state.input_by_id(target_id) else {
            return false;
        };
        if record.playback.state != InputState::Completed {
            return false;
        }
        if let Some(expected_index) = playlist_index
            && matches!(record.source, InputSourceConfig::Playlist { .. })
        {
            return record.playback.active_playlist_index == Some(expected_index);
        }
        true
    }

    fn restore_next_on_unskip(&mut self, unskipped_idx: usize, cue_id: CueId) {
        let Some(active_id) = self.state.rundown.active_cue_id else {
            // While Idle, only update an explicitly armed next_cue_id if the unskipped cue
            // precedes it in list order.
            if let Some(current_next) = self.state.rundown.next_cue_id
                && let Some(next_idx) = self.state.rundown.cue_index(current_next)
                && unskipped_idx < next_idx
            {
                self.state.rundown.next_cue_id = Some(cue_id);
            }
            return;
        };
        let Some(active_idx) = self.state.rundown.cue_index(active_id) else {
            return;
        };
        if unskipped_idx <= active_idx {
            return;
        }
        let should_arm = self
            .state
            .rundown
            .next_cue_id
            .and_then(|id| self.state.rundown.cue_index(id))
            .is_none_or(|next_idx| unskipped_idx < next_idx);
        if should_arm {
            self.state.rundown.next_cue_id = Some(cue_id);
        }
    }

    fn recompute_rundown_timing(&mut self) {
        let r = &mut self.state.rundown;
        if !r.is_active() {
            r.cue_planned_ms = 0;
            r.cue_remaining_ms = None;
            r.show_variance_ms = 0;
            return;
        }
        let planned = r.cue_planned_ms;
        let elapsed = r.cue_elapsed_ms;
        r.cue_remaining_ms = if planned > 0 {
            Some(saturating_u64_to_i64(planned).saturating_sub(saturating_u64_to_i64(elapsed)))
        } else {
            None
        };
        let active_overrun = if planned > 0 && elapsed > planned {
            saturating_u64_to_i64(elapsed - planned)
        } else {
            0
        };
        r.show_variance_ms = self
            .timers
            .rundown_completed_variance_ms
            .saturating_add(active_overrun);
    }

    fn disarm_rundown(&mut self) {
        self.state.rundown.reset_runtime();
        self.reset_rundown_timers();
    }

    fn reset_rundown_timers(&mut self) {
        self.timers.rundown_cue_us = 0;
        self.timers.rundown_show_us = 0;
        self.timers.rundown_completed_variance_ms = 0;
        self.timers.rundown_auto_advance_missed = false;
        self.timers.rundown_pending_preview = false;
    }

    fn emit_rundown_state_changed(&self, tx: &mut Tx) {
        let r = &self.state.rundown;
        tx.event(StudioEventKind::RundownStateChanged {
            status: r.status,
            active_cue_id: r.active_cue_id,
            next_cue_id: r.next_cue_id,
            auto_advance_enabled: r.definition.auto_advance_enabled,
        });
    }

    fn require_cue_index(&self, cue_id: CueId) -> Result<usize, CoreError> {
        self.state
            .rundown
            .cue_index(cue_id)
            .ok_or_else(|| CoreError::InvalidParameter {
                field: "cue_id",
                detail: format!("unknown rundown cue {cue_id}"),
            })
    }

    fn require_cue(&self, cue_id: CueId) -> Result<&RundownCue, CoreError> {
        let idx = self.require_cue_index(cue_id)?;
        Ok(&self.state.rundown.definition.cues[idx])
    }
}

fn health_issue_to_error(issue: CueHealthIssue) -> CoreError {
    match issue {
        CueHealthIssue::MissingInput { input_id } => CoreError::InputNotFound(input_id),
        CueHealthIssue::MissingDataSource { source_id } => CoreError::InvalidParameter {
            field: "source_id",
            detail: format!("unknown data source {source_id}"),
        },
        CueHealthIssue::NotAPlaylistInput { input_id } => CoreError::NotAPlaylistInput(input_id),
        CueHealthIssue::PlaylistIndexOutOfRange {
            input_id,
            index,
            len,
        } => CoreError::InvalidParameter {
            field: "playlist_index",
            detail: format!("{index} is out of bounds for {len} playlist items on {input_id}"),
        },
        CueHealthIssue::MissingCuePoint {
            input_id,
            cue_point_id,
        } => CoreError::InvalidParameter {
            field: "cue_point_id",
            detail: format!("cue point {cue_point_id} not found on input {input_id}"),
        },
        CueHealthIssue::NotATitleInput { input_id } => {
            CoreError::InvalidOperation(format!("input {input_id} is not a Title input"))
        }
        CueHealthIssue::NotAMediaInput { input_id } => {
            CoreError::InvalidOperation(format!("input {input_id} is not a time-based media input"))
        }
        CueHealthIssue::StingerNotConfigured { slot } => CoreError::StingerNotConfigured { slot },
    }
}
