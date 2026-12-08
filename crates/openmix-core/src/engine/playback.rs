//! Input transport commands, playback automation hooks, telemetry reports, and
//! simulated playback.

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::StudioEventKind;
use crate::ids::InputId;
use crate::input::{InputRecord, InputSourceConfig, InputState, PlaybackState};
use crate::num::{floor_to_u64, u64_to_f64};

use super::tx::Tx;
use super::{Dispatch, StudioEngine};

/// Seeks within bounds; seeking a `Completed` input before its end pauses it.
pub(super) fn seek(playback: &mut PlaybackState, position_ms: u64) {
    let end = playback.effective_end_ms();
    let position = if end > 0 {
        position_ms.min(end)
    } else {
        position_ms
    };
    playback.position_ms = position;
    if playback.state == InputState::Completed && (end == 0 || position < end) {
        playback.state = InputState::Paused;
    }
}

/// Starts playback, restarting from the in-point when completed / at the end.
pub(super) fn play(playback: &mut PlaybackState) {
    if playback.state == InputState::Completed || playback.at_end() {
        seek(playback, playback.start_position_ms());
    }
    playback.state = InputState::Running;
}

fn pause(playback: &mut PlaybackState) {
    if playback.state == InputState::Running {
        playback.state = InputState::Paused;
    }
}

/// Simulated playhead result for one tick.
#[derive(Clone, Copy)]
enum Advance {
    Continue(u64),
    Wrapped {
        position_ms: u64,
        item: Option<(usize, u64)>,
    },
    Completed(u64),
}

impl StudioEngine {
    pub(super) fn dispatch_playback(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::PlayInput { id } => {
                self.update_transport(id, tx, |r| play(&mut r.playback))?;
            }
            CoreCommand::PauseInput { id } => {
                self.update_transport(id, tx, |r| pause(&mut r.playback))?;
            }
            CoreCommand::PlayPauseInput { id } => {
                self.update_transport(id, tx, |r| {
                    if r.playback.state == InputState::Running {
                        pause(&mut r.playback);
                    } else {
                        play(&mut r.playback);
                    }
                })?;
            }
            CoreCommand::RestartInput { id } => {
                self.update_transport(id, tx, |r| {
                    let start = r.playback.start_position_ms();
                    seek(&mut r.playback, start);
                })?;
            }
            CoreCommand::SeekInput { id, position_ms } => {
                self.update_transport(id, tx, |r| seek(&mut r.playback, position_ms))?;
            }
            CoreCommand::SetInputLoop { id, enabled } => {
                self.update_input_config(id, tx, |r| r.playback.loop_enabled = enabled)?;
            }
            CoreCommand::SetInputPlaybackRate { id, rate } => {
                self.require_input(id)?;
                PlaybackState::validate_rate(rate)?;
                self.update_input_config(id, tx, |r| r.playback.playback_rate = rate)?;
            }
            CoreCommand::SetInputMarkPoints {
                id,
                mark_in_ms,
                mark_out_ms,
            } => {
                self.require_input(id)?;
                PlaybackState::validate_marks(mark_in_ms, mark_out_ms)?;
                self.update_input_config(id, tx, |r| {
                    r.playback.mark_in_ms = mark_in_ms;
                    r.playback.mark_out_ms = mark_out_ms;
                })?;
            }
            CoreCommand::SetInputAutoPlayback {
                id,
                auto_play,
                auto_restart,
                auto_pause_out,
            } => {
                self.update_input_config(id, tx, |r| {
                    r.playback.auto_play_on_transition = auto_play;
                    r.playback.auto_restart_on_transition = auto_restart;
                    r.playback.auto_pause_on_transition_out = auto_pause_out;
                })?;
            }
            other => return self.dispatch_telemetry(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_telemetry(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::ReportInputPlayback {
                id,
                state,
                position_ms,
                duration_ms,
            } => {
                self.update_transport(id, tx, |r| {
                    r.playback.state = state;
                    r.playback.position_ms = position_ms;
                    r.playback.duration_ms = duration_ms;
                })?;
            }
            CoreCommand::ReportSourceHealth { id, health } => {
                if self
                    .modify_input(id, |r| r.health = health.clone())?
                    .is_some()
                {
                    tx.event(StudioEventKind::SourceHealthChanged { id, health });
                }
            }
            CoreCommand::ReportInputAudioCapability { id, has_audio } => {
                if self
                    .modify_input(id, |r| r.audio.has_audio = has_audio)?
                    .is_some()
                {
                    tx.input_audio(id);
                }
            }
            CoreCommand::SelectPlaylistItem { id, index } => {
                let record = &self.state.inputs[self.require_input(id)?];
                let InputSourceConfig::Playlist { items, .. } = &record.source else {
                    return Err(CoreError::NotAPlaylistInput(id));
                };
                let Some(item) = items.get(index) else {
                    return Err(CoreError::InvalidParameter {
                        field: "index",
                        detail: format!(
                            "{index} is out of bounds for {} playlist items",
                            items.len()
                        ),
                    });
                };
                let duration_ms = item.duration_ms;
                self.update_transport(id, tx, |r| {
                    r.playback.active_playlist_index = Some(index);
                    r.playback.duration_ms = duration_ms;
                    let start = r.playback.start_position_ms();
                    seek(&mut r.playback, start);
                })?;
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    /// Ephemeral transport edit (never dirties the preset).
    fn update_transport<F>(&mut self, id: InputId, tx: &mut Tx, f: F) -> Result<(), CoreError>
    where
        F: FnOnce(&mut InputRecord),
    {
        if let Some(previous) = self.modify_input(id, f)? {
            self.emit_transport_events(&previous, tx);
        }
        Ok(())
    }

    pub(super) fn emit_transport_events(&self, previous: &InputRecord, tx: &mut Tx) {
        tx.touch();
        let Some(current) = self.state.input_by_id(previous.id) else {
            return;
        };
        let (before, after) = (&previous.playback, &current.playback);
        if before.duration_ms != after.duration_ms
            || before.active_playlist_index != after.active_playlist_index
        {
            tx.event(StudioEventKind::InputUpdated { id: current.id });
        }
        if before.state != after.state || before.position_ms != after.position_ms {
            tx.event(StudioEventKind::InputPlaybackStateChanged {
                id: current.id,
                state: after.state,
                position_ms: after.position_ms,
            });
        }
        if after.state == InputState::Completed && before.state != InputState::Completed {
            tx.event(StudioEventKind::InputPlaybackCompleted { id: current.id });
        }
    }

    /// Playback automation when `id` enters Program or an overlay:
    /// `auto_restart_on_transition` then `auto_play_on_transition`.
    pub(super) fn enter_hook(&mut self, id: InputId, tx: &mut Tx) {
        let Some(index) = self.state.input_index(id) else {
            return;
        };
        let record = &self.state.inputs[index];
        if !record.kind().is_time_based() {
            return;
        }
        let restart = record.playback.auto_restart_on_transition;
        let autoplay = record.playback.auto_play_on_transition;
        if !restart && !autoplay {
            return;
        }
        let changed = self.modify_input_at(index, |r| {
            if restart {
                let start = r.playback.start_position_ms();
                seek(&mut r.playback, start);
            }
            if autoplay {
                play(&mut r.playback);
            }
        });
        if let Some(previous) = changed {
            self.emit_transport_events(&previous, tx);
        }
    }

    /// Playback automation when `id` leaves Program or an overlay: pauses it when
    /// `auto_pause_on_transition_out` is set and it is no longer visible on any output.
    ///
    /// Visibility covers Main Program, an active Main transition, active overlays
    /// (`TransitionIn | OnAir | TransitionOut`), the Program / active transition of
    /// Mix 2..4, and visible layers of any of those, so cutting away on one bus never
    /// freezes media still on air on another bus.
    pub(super) fn exit_hook(&mut self, id: InputId, tx: &mut Tx) {
        let Some(index) = self.state.input_index(id) else {
            return;
        };
        let record = &self.state.inputs[index];
        if !record.kind().is_time_based()
            || !record.playback.auto_pause_on_transition_out
            || record.playback.state != InputState::Running
            || self.state.is_visible_on_any_output(id)
        {
            return;
        }
        if let Some(previous) = self.modify_input_at(index, |r| pause(&mut r.playback)) {
            self.emit_transport_events(&previous, tx);
        }
    }

    /// Advances `position_ms` of every `Running` time-based input with a known duration.
    pub(super) fn tick_playback(&mut self, dt_us: u64, tx: &mut Tx) {
        for index in 0..self.state.inputs.len() {
            let record = &self.state.inputs[index];
            let playback = &record.playback;
            if !record.kind().is_time_based()
                || playback.state != InputState::Running
                || playback.duration_ms == 0
            {
                continue;
            }
            let id = record.id;
            let (last_position, remainder) = self
                .timers
                .playback
                .get(&id)
                .copied()
                .unwrap_or((playback.position_ms, 0.0));
            let remainder = if last_position == playback.position_ms {
                remainder
            } else {
                0.0
            };
            let media_us = u64_to_f64(dt_us).mul_add(f64::from(playback.playback_rate), remainder);
            let whole_ms = floor_to_u64(media_us / 1000.0);
            let mut remainder = u64_to_f64(whole_ms).mul_add(-1000.0, media_us).max(0.0);
            let advance = Self::advance_playhead(record, whole_ms);
            if !matches!(advance, Advance::Continue(_)) {
                remainder = 0.0;
            }
            let position = self.apply_advance(index, advance, tx);
            self.timers.playback.insert(id, (position, remainder));
        }
    }

    fn advance_playhead(record: &InputRecord, whole_ms: u64) -> Advance {
        let playback = &record.playback;
        let position = playback.position_ms.saturating_add(whole_ms);
        let end = playback.effective_end_ms();
        if end == 0 || position < end {
            return Advance::Continue(position);
        }
        let items = match &record.source {
            InputSourceConfig::Playlist { items, .. } => items.as_slice(),
            _ => &[],
        };
        let current = playback.active_playlist_index.unwrap_or(0);
        if let Some(next) = items.get(current + 1) {
            return Advance::Wrapped {
                position_ms: 0,
                item: Some((current + 1, next.duration_ms)),
            };
        }
        if playback.loop_enabled {
            return Advance::Wrapped {
                position_ms: playback.start_position_ms(),
                item: items.first().map(|first| (0, first.duration_ms)),
            };
        }
        Advance::Completed(end)
    }

    /// Applies a simulated advance and emits events for discontinuities only
    /// (continuous position advancement is published via the snapshot).
    fn apply_advance(&mut self, index: usize, advance: Advance, tx: &mut Tx) -> u64 {
        let id = self.state.inputs[index].id;
        match advance {
            Advance::Continue(position_ms) => {
                self.modify_input_at(index, |r| r.playback.position_ms = position_ms);
                position_ms
            }
            Advance::Wrapped { position_ms, item } => {
                self.modify_input_at(index, |r| {
                    r.playback.position_ms = position_ms;
                    if let Some((item_index, duration_ms)) = item {
                        r.playback.active_playlist_index = Some(item_index);
                        r.playback.duration_ms = duration_ms;
                    }
                });
                if item.is_some() {
                    tx.event(StudioEventKind::InputUpdated { id });
                }
                tx.event(StudioEventKind::InputPlaybackStateChanged {
                    id,
                    state: InputState::Running,
                    position_ms,
                });
                position_ms
            }
            Advance::Completed(end) => {
                self.modify_input_at(index, |r| {
                    r.playback.position_ms = end;
                    r.playback.state = InputState::Completed;
                });
                tx.event(StudioEventKind::InputPlaybackStateChanged {
                    id,
                    state: InputState::Completed,
                    position_ms: end,
                });
                tx.event(StudioEventKind::InputPlaybackCompleted { id });
                end
            }
        }
    }
}
