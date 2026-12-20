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

use crate::{TrimPosition, TrimView};

fn position(view: TrimView<'_>, target: u64, duration: u64) -> u64 {
    match view.resolve(target, duration) {
        TrimPosition::At(p) => p,
        TrimPosition::End => view.bounds(duration).1,
    }
}

fn seek(record: &mut InputRecord, target: u64) {
    let duration = record.playback.duration_ms;
    let view = record.active_trim_view();
    let end = view.bounds(duration).1;
    let next = position(view, target, duration);
    record.playback.position_ms = next;
    if record.playback.state == InputState::Completed && (end == 0 || next < end) {
        record.playback.state = InputState::Paused;
    }
}

pub(super) fn play(record: &mut InputRecord) {
    let p = &record.playback;
    let start = if p.state == InputState::Completed
        || record
            .active_trim_view()
            .resolve(p.position_ms, p.duration_ms)
            == TrimPosition::End
    {
        0
    } else {
        p.position_ms
    };
    seek(record, start);
    record.playback.state = InputState::Running;
}

fn invalid_trim(detail: &str) -> CoreError {
    CoreError::InvalidParameter {
        field: "trim",
        detail: detail.into(),
    }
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
                self.update_transport(id, tx, play)?;
            }
            CoreCommand::PauseInput { id } => {
                self.update_transport(id, tx, |r| pause(&mut r.playback))?;
            }
            CoreCommand::PlayPauseInput { id } => {
                self.update_transport(id, tx, |r| {
                    if r.playback.state == InputState::Running {
                        pause(&mut r.playback);
                    } else {
                        play(r);
                    }
                })?;
            }
            CoreCommand::RestartInput { id } => {
                self.update_transport(id, tx, |r| {
                    seek(r, 0);
                })?;
            }
            CoreCommand::SeekInput { id, position_ms } => {
                self.update_transport(id, tx, |r| {
                    // v1 supports inspecting pre-roll while paused on a single source.
                    if r.playback.state == InputState::Paused
                        && r.playback.skip_segments.is_empty()
                        && !matches!(r.source, InputSourceConfig::Playlist { .. })
                        && position_ms < r.playback.start_position_ms()
                    {
                        r.playback.position_ms = position_ms;
                    } else {
                        seek(r, position_ms);
                    }
                })?;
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
                let index = self.require_input(id)?;
                PlaybackState::validate_marks(mark_in_ms, mark_out_ms)?;
                let record = &self.state.inputs[index];
                let playback = &record.playback;
                let duration = if let InputSourceConfig::Playlist { items, .. } = &record.source {
                    for item in items {
                        item.trim_view(mark_in_ms, mark_out_ms).validate(0)?;
                    }
                    0
                } else {
                    playback.duration_ms
                };
                crate::trim::TrimView {
                    mark_in_ms,
                    mark_out_ms,
                    skip_segments: &playback.skip_segments,
                    cues: &playback.cues,
                }
                .validate(duration)?;
                self.update_input_config(id, tx, |r| {
                    r.playback.mark_in_ms = mark_in_ms;
                    r.playback.mark_out_ms = mark_out_ms;
                    if r.playback.state == InputState::Running {
                        seek(r, r.playback.position_ms);
                    }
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
            other => return self.dispatch_trim(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_trim(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::SetInputTrim {
                input,
                entry,
                mark_in_ms,
                mark_out_ms,
                skip_segments,
                cues,
            } => {
                let r = &self.state.inputs[self.require_input(input)?];
                let p = &r.playback;
                let mut view = TrimView {
                    mark_in_ms,
                    mark_out_ms,
                    skip_segments: &skip_segments,
                    cues: &cues,
                };
                let active = entry.is_none() || entry == Some(p.active_playlist_index.unwrap_or(0));
                let duration = match (&r.source, entry) {
                    (InputSourceConfig::Playlist { items, .. }, Some(index)) => {
                        let item = items
                            .get(index)
                            .ok_or_else(|| invalid_trim("unknown playlist entry"))?;
                        view.mark_in_ms = mark_in_ms.or(p.mark_in_ms);
                        view.mark_out_ms = mark_out_ms.or(p.mark_out_ms);
                        if active && p.duration_ms > 0 {
                            p.duration_ms
                        } else {
                            item.duration_ms
                        }
                    }
                    (
                        InputSourceConfig::VideoFile { .. }
                        | InputSourceConfig::AudioFile { .. }
                        | InputSourceConfig::ImageSequence { .. },
                        None,
                    ) => p.duration_ms,
                    _ => return Err(invalid_trim("expected a file or playlist entry")),
                };
                view.validate(duration)?;
                self.update_input_config(input, tx, move |r| {
                    if let (InputSourceConfig::Playlist { items, .. }, Some(index)) =
                        (&mut r.source, entry)
                    {
                        let item = &mut items[index];
                        item.mark_in_ms = mark_in_ms;
                        item.mark_out_ms = mark_out_ms;
                        item.skip_segments = skip_segments;
                        item.cues = cues;
                    } else {
                        r.playback.mark_in_ms = mark_in_ms;
                        r.playback.mark_out_ms = mark_out_ms;
                        r.playback.skip_segments = skip_segments;
                        r.playback.cues = cues;
                    }
                    if active {
                        seek(r, r.playback.position_ms);
                    }
                })?;
            }
            CoreCommand::JumpToCue { input, .. }
            | CoreCommand::NextCue { input }
            | CoreCommand::PreviousCue { input } => {
                let r = &self.state.inputs[self.require_input(input)?];
                let cues = r.active_trim_view().cues;
                let current = r.playback.position_ms;
                let target = match cmd {
                    CoreCommand::JumpToCue { cue, .. } => cues.iter().find(|c| c.id == cue),
                    CoreCommand::NextCue { .. } => cues.iter().find(|c| c.position_ms > current),
                    _ => cues.iter().rev().find(|c| c.position_ms < current),
                }
                .ok_or_else(|| invalid_trim("no matching cue point"))?
                .position_ms;
                self.update_transport(input, tx, |r| seek(r, target))?;
            }
            other => return self.dispatch_telemetry(other, tx),
        }
        Ok(Dispatch::Handled)
    }

    fn dispatch_telemetry(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::ReportPlaylistPlayback {
                id,
                index,
                state,
                position_ms,
                duration_ms,
            } => {
                let r = &self.state.inputs[self.require_input(id)?];
                let InputSourceConfig::Playlist { items, .. } = &r.source else {
                    return Err(CoreError::NotAPlaylistInput(id));
                };
                if index >= items.len() {
                    return Err(invalid_trim("unknown playlist entry"));
                }
                if let Some(previous) = r.playback.active_playlist_index
                    && previous != index
                    && r.playback.state == InputState::Running
                {
                    tx.event(StudioEventKind::PlaylistEntryCompleted {
                        id,
                        index: previous,
                    });
                }
                self.update_transport(id, tx, |r| {
                    r.playback.active_playlist_index = Some(index);
                    r.playback.state = state;
                    r.playback.position_ms = position_ms;
                    r.playback.duration_ms = duration_ms;
                })?;
            }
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
                    seek(r, 0);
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
                seek(r, 0);
            }
            if autoplay {
                play(r);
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
        let view = record.active_trim_view();
        if let TrimPosition::At(pos) =
            view.advance(playback.position_ms, whole_ms, playback.duration_ms)
        {
            return Advance::Continue(pos);
        }
        let end = view.bounds(playback.duration_ms).1;
        let items = match &record.source {
            InputSourceConfig::Playlist { items, .. } => items.as_slice(),
            _ => &[],
        };
        let current = playback.active_playlist_index.unwrap_or(0);
        if let Some(next) = items.get(current + 1) {
            return Advance::Wrapped {
                position_ms: position(
                    next.trim_view(playback.mark_in_ms, playback.mark_out_ms),
                    0,
                    next.duration_ms,
                ),
                item: Some((current + 1, next.duration_ms)),
            };
        }
        if playback.loop_enabled {
            return Advance::Wrapped {
                position_ms: items.first().map_or_else(
                    || position(view, 0, playback.duration_ms),
                    |first| {
                        position(
                            first.trim_view(playback.mark_in_ms, playback.mark_out_ms),
                            0,
                            first.duration_ms,
                        )
                    },
                ),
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
                if item.is_some()
                    && let Some(previous) = self.state.inputs[index].playback.active_playlist_index
                {
                    tx.event(StudioEventKind::PlaylistEntryCompleted {
                        id,
                        index: previous,
                    });
                }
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
