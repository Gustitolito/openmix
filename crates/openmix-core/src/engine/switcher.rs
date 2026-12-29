//! Switcher buses, transition engine, T-Bar, stingers, and Fade-to-Black.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{AudioControlDelta, StudioEventKind};
use crate::ids::{InputId, MixId};
use crate::num::{progress_to_f32, u64_to_f64};
use crate::switcher::{
    ActiveTransition, DEFAULT_TRANSITION_DURATION_MS, TransitionDirection, TransitionDriver,
    TransitionKind,
};
use crate::validate::{duration_ms, float_range};

use super::playback::play;
use super::tx::Tx;
use super::{Dispatch, StudioEngine, step_progress, synced_progress};

/// Validated plan for a `StartTransition`-style request.
#[derive(Clone, Copy)]
enum TransitionPlan {
    /// Auto takeover of a running manual T-Bar transition.
    Takeover { duration_ms: u32 },
    /// Synchronous swap (`Cut` or zero duration).
    Instant,
    /// New auto transition.
    Start { duration_ms: u32 },
}

/// Fraction of a `duration_ms` timeline covered by `dt_us` (`f64` to avoid drift).
fn progress_delta(dt_us: u64, duration_ms: u32) -> f64 {
    if duration_ms == 0 {
        1.0
    } else {
        u64_to_f64(dt_us) / (f64::from(duration_ms) * 1000.0)
    }
}

impl StudioEngine {
    pub(super) fn dispatch_switcher(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetPreview { mix, input } => {
                self.require_input(input)?;
                if self.state.mix(mix).active_transition.is_some() {
                    return Err(CoreError::TransitionInProgress { mix });
                }
                self.mix_mut(mix).preview = Some(input);
                tx.tally(mix);
            }
            CoreCommand::Cut { mix } => self.cut(mix, tx)?,
            CoreCommand::CutDirect { mix, input } => self.cut_direct(mix, input, tx)?,
            CoreCommand::StartTransition {
                mix,
                kind,
                duration_ms,
                target_input,
            } => {
                let plan = self.plan_transition(mix, kind, duration_ms, target_input)?;
                self.execute_transition(mix, kind, plan, target_input, tx);
            }
            CoreCommand::TriggerTransitionSlot {
                mix,
                transition_slot,
                target_input,
            } => {
                let config = *self.state.transitions.slot(transition_slot);
                let plan = self.plan_transition(
                    mix,
                    config.effect,
                    Some(config.duration_ms),
                    target_input,
                )?;
                self.execute_transition(mix, config.effect, plan, target_input, tx);
            }
            CoreCommand::QuickPlay { mix, input } => self.quick_play(mix, input, tx)?,
            CoreCommand::SetTBar { mix, position } => self.set_tbar(mix, position, tx)?,
            CoreCommand::ReverseTransition { mix } => {
                let transition = self
                    .mix_mut(mix)
                    .active_transition
                    .as_mut()
                    .ok_or(CoreError::NoActiveTransition { mix })?;
                transition.direction = match transition.direction {
                    TransitionDirection::Forward => TransitionDirection::Reverse,
                    TransitionDirection::Reverse => TransitionDirection::Forward,
                };
                transition.driver = TransitionDriver::Auto;
                let progress = transition.progress;
                tx.event(StudioEventKind::TransitionProgress { mix, progress });
            }
            CoreCommand::CancelTransition { mix } => {
                if self.state.mix(mix).active_transition.is_none() {
                    return Err(CoreError::NoActiveTransition { mix });
                }
                self.cancel_active_transition(mix, tx);
            }
            other => return self.dispatch_transition_config(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_transition_config(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::ConfigureTransitionSlot { config } => {
                config.validate()?;
                let slot = &mut self.state.transitions.slots[config.slot.index()];
                if *slot != config {
                    *slot = config;
                    tx.dirty();
                }
            }
            CoreCommand::ConfigureStinger { config } => {
                config.validate()?;
                if let Some(id) = config.input_id {
                    self.require_input(id)?;
                }
                let slot = config.slot;
                if *self.state.transitions.stinger(slot) != config {
                    *self.state.transitions.stinger_mut(slot) = config;
                    self.state.transitions.canonicalize_extended_stingers();
                    tx.dirty();
                }
            }
            CoreCommand::SetTBarEffect { kind } => {
                if self.state.transitions.tbar_effect != kind {
                    self.state.transitions.tbar_effect = kind;
                    tx.dirty();
                }
            }
            CoreCommand::ToggleFadeToBlack => {
                let target = !self.state.mix(MixId::Main).fade_to_black.active;
                self.set_ftb_target(target, tx);
            }
            CoreCommand::SetFadeToBlack {
                active,
                duration_ms: duration,
            } => {
                if let Some(duration) = duration {
                    duration_ms("duration_ms", duration)?;
                    let ftb = &mut self.mix_mut(MixId::Main).fade_to_black;
                    if ftb.duration_ms != duration {
                        ftb.duration_ms = duration;
                        tx.dirty();
                    }
                }
                let ftb = &self.state.mix(MixId::Main).fade_to_black;
                // A zero duration while a fade is still running snaps to the
                // (possibly unchanged) target now instead of on the next tick.
                if ftb.active != active || (ftb.duration_ms == 0 && ftb.transitioning) {
                    self.set_ftb_target(active, tx);
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    // --- Cuts -----------------------------------------------------------------

    fn cut(&mut self, mix: MixId, tx: &mut Tx) -> Result<(), CoreError> {
        if self.state.mix(mix).active_transition.is_some() {
            self.finish_active_transition(mix, false, tx);
            return Ok(());
        }
        if self.state.mix(mix).preview.is_none() {
            return Err(CoreError::EmptyPreview { mix });
        }
        self.instant_cut(mix, TransitionKind::Cut, false, tx);
        Ok(())
    }

    fn cut_direct(&mut self, mix: MixId, input: InputId, tx: &mut Tx) -> Result<(), CoreError> {
        self.require_input(input)?;
        if self.state.mix(mix).active_transition.is_some() {
            self.cancel_active_transition(mix, tx);
        }
        let previous = self.mix_mut(mix).program.replace(input);
        self.enter_hook(input, tx);
        if let Some(previous) = previous.filter(|previous| *previous != input) {
            self.exit_hook(previous, tx);
        }
        tx.tally(mix);
        Ok(())
    }

    /// Synchronous Program/Preview swap (no `ActiveTransition`).
    ///
    /// When `program == preview` the swap is a no-op on the bus, but the entering
    /// input still runs its `auto_restart_on_transition` / `auto_play_on_transition`
    /// hooks and the cut still commits (`TransitionCompleted` + `TallyChanged`).
    fn instant_cut(&mut self, mix: MixId, kind: TransitionKind, flip_tbar: bool, tx: &mut Tx) {
        self.auto_transition[mix.index()] = false;
        let bus = self.mix_mut(mix);
        let old_program = bus.program;
        let new_program = bus.preview;
        bus.program = new_program;
        bus.preview = old_program;
        bus.active_transition = None;
        bus.tbar.position = 0.0;
        if flip_tbar {
            bus.tbar.inverted = !bus.tbar.inverted;
        }
        if let Some(id) = new_program {
            self.enter_hook(id, tx);
        }
        if let Some(id) = old_program.filter(|id| Some(*id) != new_program) {
            self.exit_hook(id, tx);
        }
        tx.event(StudioEventKind::TransitionCompleted {
            mix,
            kind,
            new_program,
        });
        tx.tally(mix);
    }

    /// Completes the active transition: `program = to`, `preview = from`.
    pub(super) fn finish_active_transition(&mut self, mix: MixId, flip_tbar: bool, tx: &mut Tx) {
        let auto_origin = std::mem::take(&mut self.auto_transition[mix.index()]);
        let suppress_dirty = auto_origin
            || (self.state.auto_switch.config.enabled
                && self.state.auto_switch.config.mix == mix
                && self.state.auto_switch.config.manual_override_mode
                    != crate::auto_switch::ManualOverrideMode::Disarm);
        let bus = self.mix_mut(mix);
        let Some(transition) = bus.active_transition.take() else {
            return;
        };
        // A timed transition can finish during tick() or a T-Bar takeover/cut.
        // Voice auto-switched transitions and temporary auto-switch manual
        // overrides (`PauseForDuration` / `HoldUntilNextSpeaker`) never mark
        // the preset dirty.
        if !suppress_dirty && (bus.program != transition.to || bus.preview != transition.from) {
            tx.dirty();
        }
        bus.program = transition.to;
        bus.preview = transition.from;
        bus.tbar.position = 0.0;
        if flip_tbar {
            bus.tbar.inverted = !bus.tbar.inverted;
        }
        if let Some(from) = transition.from.filter(|from| Some(*from) != transition.to) {
            self.exit_hook(from, tx);
        }
        if mix == MixId::Main {
            tx.audio(AudioControlDelta::TransitionAudioCrossfade {
                from: transition.from,
                to: transition.to,
                progress: 1.0,
            });
        }
        tx.event(StudioEventKind::TransitionCompleted {
            mix,
            kind: transition.kind,
            new_program: transition.to,
        });
        tx.tally(mix);
    }

    /// Cancels the active transition without swapping Program/Preview.
    pub(super) fn cancel_active_transition(&mut self, mix: MixId, tx: &mut Tx) {
        self.auto_transition[mix.index()] = false;
        let bus = self.mix_mut(mix);
        let Some(transition) = bus.active_transition.take() else {
            return;
        };
        bus.tbar.position = 0.0;
        if let Some(to) = transition.to.filter(|to| Some(*to) != transition.from) {
            self.exit_hook(to, tx);
        }
        if mix == MixId::Main {
            tx.audio(AudioControlDelta::TransitionAudioCrossfade {
                from: transition.from,
                to: transition.to,
                progress: 0.0,
            });
        }
        tx.event(StudioEventKind::TransitionCancelled { mix });
        tx.tally(mix);
    }

    // --- Auto transitions -----------------------------------------------------

    /// Resolves `duration_ms: Option<u32>` per kind, validating stinger configuration.
    fn resolve_duration(
        &self,
        kind: TransitionKind,
        requested: Option<u32>,
    ) -> Result<u32, CoreError> {
        if kind == TransitionKind::Cut {
            return Ok(0);
        }
        if let Some(duration) = requested {
            duration_ms("duration_ms", duration)?;
        }
        if let Some(slot) = kind.stinger_slot() {
            let stinger = self.state.transitions.stinger(slot);
            match stinger.input_id {
                Some(id) if self.state.contains_input(id) => {}
                _ => return Err(CoreError::StingerNotConfigured { slot }),
            }
            return Ok(requested.unwrap_or(stinger.duration_ms));
        }
        Ok(requested.unwrap_or(DEFAULT_TRANSITION_DURATION_MS))
    }

    /// Validates a transition request without mutating anything.
    fn plan_transition(
        &self,
        mix: MixId,
        kind: TransitionKind,
        requested: Option<u32>,
        target: Option<InputId>,
    ) -> Result<TransitionPlan, CoreError> {
        if let Some(target) = target {
            self.require_input(target)?;
        }
        let bus = self.state.mix(mix);
        if let Some(active) = &bus.active_transition {
            if active.driver == TransitionDriver::Auto
                || target.is_some_and(|target| Some(target) != active.to)
            {
                return Err(CoreError::TransitionInProgress { mix });
            }
            // The running transition keeps its effect; only an explicit duration
            // changes the remaining timeline.
            let duration_ms = match requested {
                Some(duration) => {
                    duration_ms("duration_ms", duration)?;
                    duration
                }
                None => active.duration_ms,
            };
            return Ok(TransitionPlan::Takeover { duration_ms });
        }
        if target.or(bus.preview).is_none() {
            return Err(CoreError::EmptyPreview { mix });
        }
        let duration_ms = self.resolve_duration(kind, requested)?;
        if kind == TransitionKind::Cut || duration_ms == 0 {
            Ok(TransitionPlan::Instant)
        } else {
            Ok(TransitionPlan::Start { duration_ms })
        }
    }

    fn execute_transition(
        &mut self,
        mix: MixId,
        kind: TransitionKind,
        plan: TransitionPlan,
        target: Option<InputId>,
        tx: &mut Tx,
    ) {
        match plan {
            TransitionPlan::Takeover { duration_ms } => {
                self.auto_transition[mix.index()] = false;
                let Some(transition) = self.mix_mut(mix).active_transition.as_mut() else {
                    return;
                };
                transition.driver = TransitionDriver::Auto;
                transition.direction = TransitionDirection::Forward;
                transition.duration_ms = duration_ms;
                let progress = transition.progress;
                if duration_ms == 0 {
                    self.finish_active_transition(mix, false, tx);
                } else {
                    tx.event(StudioEventKind::TransitionProgress { mix, progress });
                }
            }
            TransitionPlan::Instant => {
                if let Some(target) = target {
                    self.mix_mut(mix).preview = Some(target);
                }
                self.instant_cut(mix, kind, false, tx);
            }
            TransitionPlan::Start { duration_ms } => {
                if let Some(target) = target {
                    self.mix_mut(mix).preview = Some(target);
                }
                self.begin_transition(mix, kind, duration_ms, 0.0, TransitionDriver::Auto, tx);
            }
        }
    }

    /// Creates an `ActiveTransition` from Program to Preview.
    fn begin_transition(
        &mut self,
        mix: MixId,
        kind: TransitionKind,
        duration_ms: u32,
        progress: f32,
        driver: TransitionDriver,
        tx: &mut Tx,
    ) {
        let bus = self.mix_mut(mix);
        let (from, to) = (bus.program, bus.preview);
        self.auto_transition[mix.index()] = false;
        let bus = self.mix_mut(mix);
        bus.active_transition = Some(ActiveTransition {
            from,
            to,
            kind,
            duration_ms,
            progress,
            direction: TransitionDirection::Forward,
            driver,
            stinger_cut_executed: false,
        });
        bus.tbar.position = if driver == TransitionDriver::ManualTBar {
            progress
        } else {
            0.0
        };
        self.timers.transition_progress[mix.index()] = f64::from(progress);
        if let Some(to) = to {
            self.enter_hook(to, tx);
        }
        tx.event(StudioEventKind::TransitionStarted {
            mix,
            kind,
            from,
            to,
            duration_ms,
        });
        tx.tally(mix);
        self.evaluate_stinger(mix, tx);
        if mix == MixId::Main {
            tx.audio(AudioControlDelta::TransitionAudioCrossfade { from, to, progress });
        }
    }

    fn quick_play(&mut self, mix: MixId, input: InputId, tx: &mut Tx) -> Result<(), CoreError> {
        let kind = self.state.transitions.quick_play_effect;
        let duration = self.state.transitions.quick_play_duration_ms;
        let plan = self.plan_transition(mix, kind, Some(duration), Some(input))?;
        let index = self.require_input(input)?;
        if self.state.inputs[index].kind().is_time_based() {
            let changed = self.modify_input_at(index, play);
            if let Some(previous) = changed {
                self.emit_transport_events(&previous, tx);
            }
        }
        self.execute_transition(mix, kind, plan, Some(input), tx);
        Ok(())
    }

    // --- T-Bar ----------------------------------------------------------------

    fn set_tbar(&mut self, mix: MixId, position: f32, tx: &mut Tx) -> Result<(), CoreError> {
        float_range("position", position, 0.0, 1.0)?;
        let Some(active) = self.state.mix(mix).active_transition.clone() else {
            return self.set_tbar_idle(mix, position, tx);
        };
        if position <= 0.0 {
            self.cancel_active_transition(mix, tx);
        } else if position >= 1.0 {
            // Evaluate the stinger cut point at the terminal position first so a
            // direct drag from below the cut point still fires it.
            if let Some(transition) = self.mix_mut(mix).active_transition.as_mut() {
                transition.direction = TransitionDirection::Forward;
                transition.progress = 1.0;
            }
            self.evaluate_stinger(mix, tx);
            self.finish_active_transition(mix, true, tx);
        } else {
            let bus = self.mix_mut(mix);
            bus.tbar.position = position;
            if let Some(transition) = bus.active_transition.as_mut() {
                transition.driver = TransitionDriver::ManualTBar;
                transition.direction = if position >= active.progress {
                    TransitionDirection::Forward
                } else {
                    TransitionDirection::Reverse
                };
                transition.progress = position;
            }
            self.timers.transition_progress[mix.index()] = f64::from(position);
            self.evaluate_stinger(mix, tx);
            tx.event(StudioEventKind::TransitionProgress {
                mix,
                progress: position,
            });
            if mix == MixId::Main {
                tx.audio(AudioControlDelta::TransitionAudioCrossfade {
                    from: active.from,
                    to: active.to,
                    progress: position,
                });
            }
        }
        Ok(())
    }

    fn set_tbar_idle(&mut self, mix: MixId, position: f32, tx: &mut Tx) -> Result<(), CoreError> {
        if position <= 0.0 {
            let tbar = &mut self.mix_mut(mix).tbar;
            if tbar.position > 0.0 {
                tbar.position = 0.0;
                tx.touch();
            }
            return Ok(());
        }
        if self.state.mix(mix).preview.is_none() {
            return Err(CoreError::EmptyPreview { mix });
        }
        if position >= 1.0 {
            self.instant_cut(mix, TransitionKind::Cut, true, tx);
            return Ok(());
        }
        let kind = self.state.transitions.tbar_effect;
        let duration_ms = self.resolve_duration(kind, None)?;
        self.begin_transition(
            mix,
            kind,
            duration_ms,
            position,
            TransitionDriver::ManualTBar,
            tx,
        );
        Ok(())
    }

    /// Fires / resets the stinger cut point for the active transition on `mix`.
    fn evaluate_stinger(&mut self, mix: MixId, tx: &mut Tx) {
        let Some(slot) = self
            .state
            .mix(mix)
            .active_transition
            .as_ref()
            .and_then(|transition| transition.kind.stinger_slot())
        else {
            return;
        };
        let cut_point = self.state.transitions.stinger(slot).cut_point;
        let Some(transition) = self.mix_mut(mix).active_transition.as_mut() else {
            return;
        };
        if transition.direction == TransitionDirection::Forward
            && transition.progress >= cut_point
            && !transition.stinger_cut_executed
        {
            transition.stinger_cut_executed = true;
            tx.event(StudioEventKind::StingerCutPointReached { mix, slot });
        } else if transition.progress < cut_point && transition.stinger_cut_executed {
            transition.stinger_cut_executed = false;
            tx.touch();
        }
    }

    /// Advances every auto-driven transition.
    pub(super) fn tick_transitions(&mut self, dt_us: u64, tx: &mut Tx) {
        for mix in MixId::ALL {
            let index = mix.index();
            let Some(transition) = self.state.mixes[index].active_transition.as_ref() else {
                continue;
            };
            if transition.driver != TransitionDriver::Auto {
                continue;
            }
            let direction = transition.direction;
            let (from, to) = (transition.from, transition.to);
            let delta = progress_delta(dt_us, transition.duration_ms);
            let mut progress =
                synced_progress(self.timers.transition_progress[index], transition.progress);
            progress = step_progress(progress, delta, direction == TransitionDirection::Forward);
            self.timers.transition_progress[index] = progress;
            let published = progress_to_f32(progress);
            if let Some(transition) = self.state.mixes[index].active_transition.as_mut() {
                transition.progress = published;
            }
            self.evaluate_stinger(mix, tx);
            match direction {
                TransitionDirection::Forward if progress >= 1.0 => {
                    self.finish_active_transition(mix, false, tx);
                }
                TransitionDirection::Reverse if progress <= 0.0 => {
                    self.cancel_active_transition(mix, tx);
                }
                _ => {
                    tx.event(StudioEventKind::TransitionProgress {
                        mix,
                        progress: published,
                    });
                    if mix == MixId::Main {
                        tx.audio(AudioControlDelta::TransitionAudioCrossfade {
                            from,
                            to,
                            progress: published,
                        });
                    }
                }
            }
        }
    }

    // --- Fade-to-Black --------------------------------------------------------

    fn set_ftb_target(&mut self, active: bool, tx: &mut Tx) {
        let ftb = &mut self.mix_mut(MixId::Main).fade_to_black;
        let previous_progress = ftb.progress;
        ftb.active = active;
        let target = if active { 1.0 } else { 0.0 };
        if ftb.duration_ms == 0 {
            ftb.progress = target;
            ftb.transitioning = false;
        } else {
            ftb.transitioning = ftb.progress.to_bits() != target.to_bits();
        }
        let ftb = ftb.clone();
        tx.event(StudioEventKind::FadeToBlackChanged {
            active: ftb.active,
            progress: ftb.progress,
            transitioning: ftb.transitioning,
        });
        if ftb.mute_master_audio && previous_progress.to_bits() != ftb.progress.to_bits() {
            tx.audio(AudioControlDelta::FadeToBlackGain {
                gain: ftb.master_gain(),
            });
        }
    }

    /// Animates Main Fade-to-Black toward its target.
    pub(super) fn tick_fade_to_black(&mut self, dt_us: u64, tx: &mut Tx) {
        let shadow = self.timers.ftb_progress;
        let ftb = &mut self.mix_mut(MixId::Main).fade_to_black;
        if !ftb.transitioning {
            return;
        }
        let delta = progress_delta(dt_us, ftb.duration_ms);
        let mut progress = synced_progress(shadow, ftb.progress);
        progress = step_progress(progress, delta, ftb.active);
        let finished = if ftb.active {
            progress >= 1.0
        } else {
            progress <= 0.0
        };
        ftb.progress = progress_to_f32(progress);
        ftb.transitioning = !finished;
        let ftb = ftb.clone();
        self.timers.ftb_progress = progress;
        if ftb.mute_master_audio {
            tx.audio(AudioControlDelta::FadeToBlackGain {
                gain: ftb.master_gain(),
            });
        }
        if finished {
            tx.event(StudioEventKind::FadeToBlackChanged {
                active: ftb.active,
                progress: ftb.progress,
                transitioning: false,
            });
        }
    }
}
