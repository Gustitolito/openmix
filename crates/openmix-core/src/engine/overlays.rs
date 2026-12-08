//! Overlay channel (1–4) state machine.
//!
//! Every `(OverlayState, Trigger)` combination not listed in the specification's
//! transition table is a deterministic no-op: nothing is mutated, so the
//! revision does not bump and no events are emitted.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::StudioEventKind;
use crate::ids::{InputId, OverlayChannel};
use crate::num::progress_to_f32;
use crate::overlay::{OverlayChannelState, OverlayState};

use super::tx::Tx;
use super::{Dispatch, StudioEngine, advance_elapsed, step_progress, synced_progress};

impl StudioEngine {
    pub(super) fn dispatch_overlays(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::OverlayIn { channel, input } => {
                self.overlay_in(channel, input, false, tx)?;
            }
            CoreCommand::OverlayToggle { channel, input } => {
                self.overlay_in(channel, input, true, tx)?;
            }
            CoreCommand::OverlayPreview { channel, input } => {
                self.overlay_preview(channel, input, tx)?;
            }
            CoreCommand::OverlayOut { channel } => self.overlay_out(channel.index(), tx),
            CoreCommand::OverlayOff { channel } => self.overlay_off(channel.index(), tx),
            CoreCommand::OverlayAllOff { immediate } => {
                for index in 0..self.state.overlays.len() {
                    match self.state.overlays[index].state {
                        OverlayState::Off => {}
                        _ if immediate => self.overlay_off(index, tx),
                        OverlayState::TransitionOut => {
                            if self.state.overlays[index].pending_input.take().is_some() {
                                tx.touch();
                            }
                        }
                        _ => self.overlay_out(index, tx),
                    }
                }
            }
            CoreCommand::OverlayLast { channel } => {
                let overlay = self.state.overlay(channel);
                if overlay.state == OverlayState::Off {
                    let last = overlay
                        .last_input
                        .ok_or(CoreError::NoPreviousOverlayInput { channel })?;
                    self.require_input(last)?;
                    self.start_overlay_in(channel.index(), last, tx);
                }
            }
            CoreCommand::OverlayZoom { channel } => {
                let overlay = &mut self.state.overlays[channel.index()];
                if overlay.state == OverlayState::OnAir {
                    overlay.zoomed = !overlay.zoomed;
                    tx.touch();
                }
            }
            CoreCommand::ConfigureOverlay {
                channel,
                effect,
                duration_ms,
                is_stinger,
                stinger_slot,
                layout,
                auto_off_ms,
            } => {
                OverlayChannelState::validate_config(
                    duration_ms,
                    is_stinger,
                    stinger_slot,
                    &layout,
                )?;
                let overlay = &mut self.state.overlays[channel.index()];
                let unchanged = overlay.effect == effect
                    && overlay.duration_ms == duration_ms
                    && overlay.is_stinger == is_stinger
                    && overlay.stinger_slot == stinger_slot
                    && overlay.layout == layout
                    && overlay.auto_off_ms == auto_off_ms;
                if !unchanged {
                    overlay.effect = effect;
                    overlay.duration_ms = duration_ms;
                    overlay.is_stinger = is_stinger;
                    overlay.stinger_slot = stinger_slot;
                    overlay.layout = layout;
                    overlay.auto_off_ms = auto_off_ms;
                    tx.dirty();
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    pub(super) fn emit_overlay_state(&self, index: usize, tx: &mut Tx) {
        let overlay = &self.state.overlays[index];
        tx.event(StudioEventKind::OverlayStateChanged {
            channel: overlay.channel,
            state: overlay.state,
            input: overlay.input,
            progress: overlay.progress,
        });
    }

    /// `OverlayIn` (`toggle == false`) and `OverlayToggle` (`toggle == true`).
    fn overlay_in(
        &mut self,
        channel: OverlayChannel,
        input: InputId,
        toggle: bool,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        self.require_input(input)?;
        let index = channel.index();
        let overlay = &self.state.overlays[index];
        let same = overlay.input == Some(input);
        match overlay.state {
            OverlayState::Off | OverlayState::Previewing => self.start_overlay_in(index, input, tx),
            OverlayState::TransitionIn | OverlayState::OnAir => {
                if !same {
                    self.state.overlays[index].pending_input = Some(input);
                    self.begin_overlay_out(index, tx);
                } else if toggle {
                    self.overlay_out(index, tx);
                }
            }
            OverlayState::TransitionOut => {
                let overlay = &mut self.state.overlays[index];
                if same {
                    overlay.state = OverlayState::TransitionIn;
                    overlay.pending_input = None;
                    self.emit_overlay_state(index, tx);
                } else if overlay.pending_input != Some(input) {
                    overlay.pending_input = Some(input);
                    tx.touch();
                }
            }
        }
        Ok(())
    }

    fn overlay_preview(
        &mut self,
        channel: OverlayChannel,
        input: InputId,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        self.require_input(input)?;
        let index = channel.index();
        let overlay = &mut self.state.overlays[index];
        match overlay.state {
            OverlayState::Off => {
                overlay.state = OverlayState::Previewing;
                overlay.input = Some(input);
                overlay.progress = 0.0;
            }
            OverlayState::Previewing if overlay.input == Some(input) => {
                overlay.state = OverlayState::Off;
                overlay.input = None;
                overlay.progress = 0.0;
            }
            OverlayState::Previewing => overlay.input = Some(input),
            OverlayState::TransitionIn | OverlayState::OnAir | OverlayState::TransitionOut => {
                return Err(CoreError::OverlayChannelBusy { channel });
            }
        }
        self.emit_overlay_state(index, tx);
        Ok(())
    }

    /// `OverlayOut`: `Previewing -> Off`, `TransitionIn | OnAir -> TransitionOut`
    /// (clearing `pending_input`); no-op otherwise.
    fn overlay_out(&mut self, index: usize, tx: &mut Tx) {
        let overlay = &mut self.state.overlays[index];
        match overlay.state {
            OverlayState::Previewing => {
                overlay.state = OverlayState::Off;
                overlay.input = None;
                overlay.progress = 0.0;
                self.emit_overlay_state(index, tx);
            }
            OverlayState::TransitionIn | OverlayState::OnAir => {
                overlay.pending_input = None;
                self.begin_overlay_out(index, tx);
            }
            OverlayState::Off | OverlayState::TransitionOut => {}
        }
    }

    /// `OverlayOff`: immediate cut to `Off` from any state (no-op if already clean).
    fn overlay_off(&mut self, index: usize, tx: &mut Tx) {
        let overlay = &mut self.state.overlays[index];
        let already_clean = overlay.state == OverlayState::Off
            && overlay.input.is_none()
            && overlay.pending_input.is_none()
            && overlay.progress <= 0.0
            && overlay.elapsed_on_air_ms == 0
            && !overlay.zoomed;
        if already_clean {
            return;
        }
        let previous = overlay.input.take();
        let was_active = overlay.state.is_active();
        overlay.state = OverlayState::Off;
        overlay.pending_input = None;
        overlay.progress = 0.0;
        overlay.elapsed_on_air_ms = 0;
        overlay.zoomed = false;
        self.timers.overlay_on_air_us[index] = 0;
        self.emit_overlay_state(index, tx);
        if let Some(previous) = previous.filter(|_| was_active) {
            self.exit_hook(previous, tx);
        }
    }

    /// Puts `input` on the channel: `TransitionIn` (or `OnAir` for zero duration).
    fn start_overlay_in(&mut self, index: usize, input: InputId, tx: &mut Tx) {
        let overlay = &mut self.state.overlays[index];
        overlay.input = Some(input);
        overlay.last_input = Some(input);
        overlay.pending_input = None;
        overlay.elapsed_on_air_ms = 0;
        if overlay.duration_ms == 0 {
            overlay.state = OverlayState::OnAir;
            overlay.progress = 1.0;
        } else {
            overlay.state = OverlayState::TransitionIn;
            overlay.progress = 0.0;
        }
        self.timers.overlay_progress[index] = f64::from(overlay.progress);
        self.timers.overlay_on_air_us[index] = 0;
        self.emit_overlay_state(index, tx);
        self.enter_hook(input, tx);
    }

    /// Starts fading out the current input (or finishes immediately for zero duration).
    fn begin_overlay_out(&mut self, index: usize, tx: &mut Tx) {
        let overlay = &mut self.state.overlays[index];
        if overlay.duration_ms == 0 {
            overlay.progress = 0.0;
            self.finish_overlay_out(index, tx);
        } else {
            overlay.state = OverlayState::TransitionOut;
            self.emit_overlay_state(index, tx);
        }
    }

    /// Fade-out reached `0.0`: swap to `pending_input` or go `Off`.
    fn finish_overlay_out(&mut self, index: usize, tx: &mut Tx) {
        let overlay = &mut self.state.overlays[index];
        let previous = overlay.input.take();
        let pending = overlay
            .pending_input
            .take()
            .filter(|pending| self.state.contains_input(*pending));
        let overlay = &mut self.state.overlays[index];
        overlay.progress = 0.0;
        overlay.elapsed_on_air_ms = 0;
        overlay.zoomed = false;
        self.timers.overlay_on_air_us[index] = 0;
        if let Some(pending) = pending {
            self.start_overlay_in(index, pending, tx);
        } else {
            let overlay = &mut self.state.overlays[index];
            overlay.state = OverlayState::Off;
            self.emit_overlay_state(index, tx);
        }
        if let Some(previous) = previous.filter(|previous| Some(*previous) != pending) {
            self.exit_hook(previous, tx);
        }
    }

    /// Advances overlay fades and `auto_off_ms` timers.
    pub(super) fn tick_overlays(&mut self, dt_us: u64, tx: &mut Tx) {
        for index in 0..self.state.overlays.len() {
            let overlay = &mut self.state.overlays[index];
            let delta = if overlay.duration_ms == 0 {
                1.0
            } else {
                crate::num::u64_to_f64(dt_us) / (f64::from(overlay.duration_ms) * 1000.0)
            };
            match overlay.state {
                OverlayState::TransitionIn => {
                    let progress = step_progress(
                        synced_progress(self.timers.overlay_progress[index], overlay.progress),
                        delta,
                        true,
                    );
                    self.timers.overlay_progress[index] = progress;
                    overlay.progress = progress_to_f32(progress);
                    if progress >= 1.0 {
                        overlay.state = OverlayState::OnAir;
                        overlay.elapsed_on_air_ms = 0;
                        self.timers.overlay_on_air_us[index] = 0;
                        self.emit_overlay_state(index, tx);
                    }
                }
                OverlayState::OnAir => {
                    let on_air_us = &mut self.timers.overlay_on_air_us[index];
                    advance_elapsed(on_air_us, &mut overlay.elapsed_on_air_ms, dt_us);
                    let expired = overlay
                        .auto_off_ms
                        .is_some_and(|limit| *on_air_us >= u64::from(limit) * 1000);
                    if expired {
                        overlay.pending_input = None;
                        self.begin_overlay_out(index, tx);
                    }
                }
                OverlayState::TransitionOut => {
                    let progress = step_progress(
                        synced_progress(self.timers.overlay_progress[index], overlay.progress),
                        delta,
                        false,
                    );
                    self.timers.overlay_progress[index] = progress;
                    overlay.progress = progress_to_f32(progress);
                    if progress <= 0.0 {
                        self.finish_overlay_out(index, tx);
                    }
                }
                OverlayState::Off | OverlayState::Previewing => {}
            }
        }
    }
}
