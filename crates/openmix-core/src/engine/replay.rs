//! Replay rack, highlight banks and switcher integration.
use super::{Dispatch, StudioEngine, Tx};
use crate::{
    CoreCommand as C, CoreError, InputKind, InputSourceConfig, MixId, ReplayEventId,
    StudioEventKind as E, TransitionKind,
    replay::{
        MAX_REPLAY_BANKS, MAX_REPLAY_CAMERAS, MAX_REPLAY_EVENTS, MAX_REPLAY_SPEED,
        MIN_REPLAY_SPEED, ReplayChannel, ReplayChannelState, ReplayConfig, ReplayEvent,
        ReplayState, ReplayStorageMode,
    },
};

fn invalid(message: &str) -> CoreError {
    CoreError::Validation(message.into())
}
fn bank_index(bank: u8) -> Result<u8, CoreError> {
    if usize::from(bank) >= MAX_REPLAY_BANKS {
        return Err(invalid("invalid replay bank"));
    }
    Ok(bank)
}
fn speed_value(speed: f32) -> Result<f32, CoreError> {
    if !(MIN_REPLAY_SPEED..=MAX_REPLAY_SPEED).contains(&speed) {
        return Err(invalid("invalid replay speed"));
    }
    Ok(speed)
}
fn camera_index(camera: u8) -> Result<u8, CoreError> {
    if usize::from(camera) >= MAX_REPLAY_CAMERAS {
        return Err(invalid("invalid replay camera"));
    }
    Ok(camera)
}
impl ReplayChannelState {
    fn seek(&mut self, ms: u64, step: i32) {
        self.live_follow = false;
        self.position_ms = ms;
        self.transport_seq = self.transport_seq.wrapping_add(1);
        self.pending_step_frames = step;
    }
    fn load(&mut self, e: &ReplayEvent, playlist: Option<u8>, index: usize) {
        self.seek(e.mark_in_ms, 0);
        self.playing = true;
        self.active_camera = e.default_camera;
        self.speed = e.speed;
        self.active_event_id = Some(e.id);
        self.active_playlist_bank = playlist;
        self.active_playlist_index = index;
    }
    fn unload(&mut self) {
        self.active_event_id = None;
        self.active_playlist_bank = None;
        self.active_playlist_index = 0;
        self.playing = false;
        self.auto_return_armed = false;
        self.pending_step_frames = 0;
    }
}
impl ReplayState {
    fn event_index(&self, id: ReplayEventId) -> Result<usize, CoreError> {
        self.events
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| invalid("unknown replay event"))
    }
    fn validate_event(&self, e: &ReplayEvent) -> Result<(), CoreError> {
        bank_index(e.bank)?;
        speed_value(e.speed)?;
        camera_index(e.default_camera)?;
        if !e.enabled_cameras[usize::from(e.default_camera)] {
            return Err(invalid("camera unavailable for replay event"));
        }
        if e.mark_out_ms <= e.mark_in_ms
            // A saved mark can fall between frames. Once older frames expire,
            // the first retained sample may be just after the original In.
            || e.mark_out_ms < self.runtime.buffer_start_ms
            || e.mark_out_ms > self.runtime.buffer_end_ms
        {
            return Err(invalid("invalid replay event window"));
        }
        Ok(())
    }
    fn mark(
        &mut self,
        range: std::ops::Range<u64>,
        name: Option<String>,
        bank: Option<u8>,
        camera: Option<u8>,
        speed: Option<f32>,
    ) -> Result<E, CoreError> {
        if range.start < self.runtime.rolling_window_start_ms() {
            return Err(invalid("mark outside replay buffer"));
        }
        if self.events.len() >= MAX_REPLAY_EVENTS {
            return Err(invalid("replay event limit reached"));
        }
        let enabled_cameras = std::array::from_fn(|i| self.runtime.captured_frames[i] > 0);
        let first = enabled_cameras
            .iter()
            .position(|v| *v)
            .and_then(|i| u8::try_from(i).ok())
            .ok_or_else(|| invalid("empty replay buffer"))?;
        let id = ReplayEventId::new();
        let bank = bank.unwrap_or(self.selected_bank);
        let e = ReplayEvent {
            id,
            name: name.unwrap_or_else(|| format!("Replay {}", self.events.len() + 1)),
            bank,
            mark_in_ms: range.start,
            mark_out_ms: range.end,
            default_camera: camera.unwrap_or(first),
            enabled_cameras,
            speed: speed.unwrap_or(self.config.default_speed),
            favorite: false,
            created_ms: self.runtime.buffer_end_ms,
        };
        self.validate_event(&e)?;
        self.events.push(e);
        Ok(E::ReplayEventMarked { event_id: id, bank })
    }
    fn refresh_playlists(&mut self) {
        for c in &mut self.channels {
            if let Some(id) = c.active_event_id {
                if !self.events.iter().any(|e| e.id == id) {
                    c.unload();
                } else if let Some(bank) = c.active_playlist_bank {
                    if let Some(i) = self
                        .events
                        .iter()
                        .filter(|e| e.bank == bank)
                        .position(|e| e.id == id)
                    {
                        c.active_playlist_index = i;
                    } else {
                        c.active_playlist_bank = None;
                    }
                }
            }
        }
    }
}
fn check_recording(config: &ReplayConfig) -> Result<(), CoreError> {
    if config.camera_inputs == [None; 4] {
        return Err(invalid("assign a replay camera first"));
    }
    if config.storage_mode == ReplayStorageMode::Disk
        && (1_u8..=4).zip(config.camera_inputs).any(|(camera, input)| {
            input.is_some()
                && config
                    .storage_directory_for_camera(camera)
                    .trim()
                    .is_empty()
        })
    {
        return Err(invalid("missing replay storage directory"));
    }
    Ok(())
}
impl StudioEngine {
    pub(super) fn dispatch_replay(&mut self, cmd: C, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        let r = &mut self.state.replay;
        let end = r.runtime.buffer_end_ms;
        match cmd {
            C::SetReplayConfig { config } => {
                config.validate()?;
                for id in config.camera_inputs.iter().flatten() {
                    let input = self
                        .state
                        .inputs
                        .iter()
                        .find(|i| i.id == *id)
                        .ok_or(CoreError::InputNotFound(*id))?;
                    if input.kind() == InputKind::Replay {
                        return Err(invalid("cannot capture replay input"));
                    }
                }
                if r.recording {
                    check_recording(&config)?;
                }
                if r.config == config {
                    return Ok(Dispatch::Handled);
                }
                r.config = config;
                tx.dirty();
            }
            C::SetReplayRecording { active } => {
                if active {
                    check_recording(&r.config)?;
                    r.runtime.last_error = None;
                }
                r.recording = active;
            }
            C::SelectReplayChannel { channel } => {
                r.selected_channel = channel;
                tx.dirty();
            }
            C::SelectReplayBank { bank } => {
                r.selected_bank = bank_index(bank)?;
                tx.dirty();
            }
            C::ReplayMarkIn { at_ms } => {
                let t = at_ms.unwrap_or(end);
                if !(r.runtime.rolling_window_start_ms()..=end).contains(&t) {
                    return Err(invalid("mark outside replay buffer"));
                }
                r.pending_mark_in_ms = Some(t);
            }
            C::ReplayMarkCancel => r.pending_mark_in_ms = None,
            C::ReplayMarkOut {
                at_ms,
                name,
                bank,
                camera,
                speed,
            } => {
                let start = r
                    .pending_mark_in_ms
                    .ok_or_else(|| invalid("missing mark in"))?;
                tx.event(r.mark(start..at_ms.unwrap_or(end), name, bank, camera, speed)?);
                r.pending_mark_in_ms = None;
            }
            C::ReplayMarkLastSeconds {
                seconds,
                name,
                bank,
                camera,
                speed,
            } => {
                let start = end
                    .saturating_sub(u64::from(seconds) * 1000)
                    .max(r.runtime.rolling_window_start_ms());
                tx.event(r.mark(start..end, name, bank, camera, speed)?);
            }
            other => return self.edit_replay(other, tx),
        }
        tx.event(E::ReplayStateChanged);
        Ok(Dispatch::Handled)
    }
    fn edit_replay(&mut self, cmd: C, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        let r = &mut self.state.replay;
        match cmd {
            C::UpdateReplayEvent {
                id,
                name,
                bank,
                mark_in_ms,
                mark_out_ms,
                default_camera,
                speed,
                favorite,
            } => {
                let i = r.event_index(id)?;
                let mut e = r.events[i].clone();
                if let Some(name) = name {
                    e.name = name;
                }
                e.bank = bank.unwrap_or(e.bank);
                let rolling = r.runtime.rolling_window_start_ms();
                if mark_in_ms.is_some_and(|ms| ms < e.mark_in_ms.min(rolling))
                    || (e.mark_out_ms < rolling && mark_out_ms.is_some_and(|ms| ms > e.mark_out_ms))
                {
                    return Err(invalid("trim outside retained replay interval"));
                }
                e.mark_in_ms = mark_in_ms.unwrap_or(e.mark_in_ms);
                e.mark_out_ms = mark_out_ms.unwrap_or(e.mark_out_ms);
                e.default_camera = default_camera.unwrap_or(e.default_camera);
                e.speed = speed.unwrap_or(e.speed);
                e.favorite = favorite.unwrap_or(e.favorite);
                r.validate_event(&e)?;
                r.events[i] = e;
            }
            C::ClearReplayBank { bank } => {
                bank_index(bank)?;
                r.events.retain(|e| e.bank != bank);
            }
            C::RemoveReplayEvent { id } => {
                let i = r.event_index(id)?;
                r.events.remove(i);
            }
            C::ReorderReplayEvent {
                id,
                target_index_in_bank,
            } => {
                let i = r.event_index(id)?;
                let bank = r.events[i].bank;
                let (j, _) = r
                    .events
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.bank == bank)
                    .nth(target_index_in_bank)
                    .ok_or_else(|| invalid("invalid replay event index"))?;
                let e = r.events.remove(i);
                r.events.insert(j, e);
            }
            other => return self.replay_transport(other, tx),
        }
        r.refresh_playlists();
        tx.event(E::ReplayStateChanged);
        Ok(Dispatch::Handled)
    }
    fn replay_transport(&mut self, cmd: C, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        let r = &mut self.state.replay;
        let start = r.runtime.rolling_window_start_ms();
        let end = r.runtime.buffer_end_ms;
        let channels = &mut r.channels;
        match cmd {
            C::ReplayChannelPlay { channel }
            | C::ReplayChannelPause { channel }
            | C::ReplayChannelTogglePlayPause { channel } => {
                let c = &mut channels[channel.index()];
                c.playing = match cmd {
                    C::ReplayChannelPlay { .. } => true,
                    C::ReplayChannelPause { .. } => false,
                    _ => !c.playing,
                };
                c.live_follow = false;
                if c.playing {
                    c.seek(c.position_ms, 0);
                }
            }
            C::ReplayChannelStop {
                channel,
                return_to_live,
            } => {
                let c = &mut channels[channel.index()];
                c.unload();
                c.seek(if return_to_live { end } else { start }, 0);
                c.live_follow = return_to_live;
            }
            C::ReplayChannelGoLive { channel } => {
                let c = &mut channels[channel.index()];
                c.unload();
                c.seek(end, 0);
                c.live_follow = true;
                c.speed = 1.0;
            }
            C::ReplaySetQuadView { channel, enabled } => {
                if channels[channel.index()].quad_view != enabled {
                    channels[channel.index()].quad_view = enabled;
                    tx.event(E::ReplayUpdated);
                }
                return Ok(Dispatch::Handled);
            }
            C::ReplayChannelSetLoop { channel, enabled } => {
                channels[channel.index()].looping = enabled;
            }
            C::ReplayChannelSetSpeed { channel, speed } => {
                channels[channel.index()].speed = speed_value(speed)?;
            }
            C::ReplayChannelSelectCamera { channel, camera } => {
                channels[channel.index()].active_camera = camera_index(camera)?;
            }
            C::ReplayChannelSeek {
                channel,
                position_ms,
            } => {
                let (lo, hi) = r.seek_bounds(&r.channels[channel.index()]);
                r.channels[channel.index()].seek(position_ms.clamp(lo, hi), 0);
            }
            C::ReplayChannelJumpRelative { channel, delta_ms } => {
                let (lo, hi) = r.seek_bounds(&r.channels[channel.index()]);
                let c = &mut r.channels[channel.index()];
                c.seek(
                    c.position_ms.saturating_add_signed(delta_ms).clamp(lo, hi),
                    0,
                );
            }
            C::ReplayChannelStepFrames {
                channel,
                delta_frames,
            } => {
                let c = &mut channels[channel.index()];
                c.playing = false;
                c.seek(c.position_ms, delta_frames);
            }
            other => return self.replay_playback(other, tx),
        }
        tx.event(E::ReplayStateChanged);
        Ok(Dispatch::Handled)
    }
    fn replay_playback(&mut self, cmd: C, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        let r = &mut self.state.replay;
        match cmd {
            C::ReplayPlayEvent {
                channel,
                event_id,
                camera,
                speed,
                to_air,
            } => {
                let e = r.events[r.event_index(event_id)?].clone();
                self.play_replay(channel, e, (camera, speed), None, to_air, tx)?;
            }
            C::ReplayPlayLastEvent {
                channel,
                camera,
                speed,
                to_air,
            } => {
                let e = r
                    .events
                    .iter()
                    .max_by_key(|e| e.created_ms)
                    .ok_or_else(|| invalid("no replay events"))?
                    .clone();
                self.play_replay(channel, e, (camera, speed), None, to_air, tx)?;
            }
            C::ReplayPlayBank {
                channel,
                bank,
                to_air,
            } => {
                bank_index(bank)?;
                let e = r
                    .events
                    .iter()
                    .find(|e| e.bank == bank)
                    .ok_or_else(|| invalid("empty replay bank"))?
                    .clone();
                self.play_replay(channel, e, (None, None), Some(bank), to_air, tx)?;
            }
            C::ReplayTransitionToAir { channel } => self.replay_air(channel, tx)?,
            C::ReplayReturnToLive { channel } => self.replay_finish(channel, true, tx)?,
            C::ReportReplayRuntime {
                status,
                channel_positions_ms,
                channel_completed,
            } => {
                if status.buffer_start_ms > status.buffer_end_ms {
                    return Err(invalid("invalid replay buffer bounds"));
                }
                r.runtime = status;
                for channel in ReplayChannel::ALL {
                    let i = channel.index();
                    self.state.replay.channels[i].position_ms = channel_positions_ms[i];
                    if channel_completed[i]
                        && self.state.replay.channels[i].playing
                        && let Err(error) = self.replay_finish(channel, false, tx)
                    {
                        self.state.replay.runtime.last_error = Some(error.to_string());
                        self.state.replay.channels[i].playing = false;
                    }
                }
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        tx.event(E::ReplayStateChanged);
        Ok(Dispatch::Handled)
    }
    fn play_replay(
        &mut self,
        channel: ReplayChannel,
        mut e: ReplayEvent,
        overrides: (Option<u8>, Option<f32>),
        bank: Option<u8>,
        air: bool,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        e.default_camera = overrides.0.unwrap_or(e.default_camera);
        e.speed = overrides.1.unwrap_or(e.speed);
        self.state.replay.validate_event(&e)?;
        if air {
            self.replay_air(channel, tx)?;
        }
        let r = &mut self.state.replay;
        let c = &mut r.channels[channel.index()];
        c.load(&e, bank, 0);
        c.auto_return_armed = air && r.config.auto_return_to_live;
        Ok(())
    }
    fn replay_switch(
        &mut self,
        input: crate::InputId,
        kind: TransitionKind,
        ms: u32,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let duration_ms = (!(kind.stinger_slot().is_some() && ms == 0)).then_some(ms);
        self.dispatch_switcher(
            C::StartTransition {
                mix: MixId::Main,
                kind,
                duration_ms,
                target_input: Some(input),
            },
            tx,
        )?;
        Ok(())
    }
    fn replay_air(&mut self, channel: ReplayChannel, tx: &mut Tx) -> Result<(), CoreError> {
        let target = self
            .state
            .inputs
            .iter()
            .find(|i| matches!(i.source,InputSourceConfig::Replay(cfg) if cfg.channel==channel))
            .ok_or_else(|| invalid("no replay input configured for channel"))?
            .id;
        let live = self.state.mix(MixId::Main).program.filter(|id| {
            self.state
                .input_by_id(*id)
                .is_some_and(|i| i.kind() != InputKind::Replay)
        });
        let cfg = &self.state.replay.config;
        self.replay_switch(target, cfg.transition_in, cfg.transition_in_ms, tx)?;
        let r = &mut self.state.replay;
        if live.is_some() {
            r.return_input_id = live;
        }
        let c = &mut r.channels[channel.index()];
        c.auto_return_armed = r.config.auto_return_to_live && c.active_event_id.is_some();
        Ok(())
    }
    fn replay_finish(
        &mut self,
        channel: ReplayChannel,
        explicit: bool,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        let r = &mut self.state.replay;
        let c = &mut r.channels[channel.index()];
        if let Some(bank) = c.active_playlist_bank
            && let Some(next) = r
                .events
                .iter()
                .filter(|e| e.bank == bank)
                .nth(c.active_playlist_index + 1)
        {
            c.load(next, Some(bank), c.active_playlist_index + 1);
            return Ok(());
        }
        let armed = explicit || c.auto_return_armed;
        let main = self.state.mix(MixId::Main);
        let r = &self.state.replay;
        if armed
            && let Some(live) = r.return_input_id
            && self.state.contains_input(live)
            && main
                .program
                .and_then(|id| self.state.input_by_id(id))
                .is_some_and(
                    |i| matches!(i.source,InputSourceConfig::Replay(cfg) if cfg.channel==channel),
                )
        {
            self.replay_switch(
                live,
                r.config.transition_out,
                r.config.transition_out_ms,
                tx,
            )?;
        }
        let c = &mut self.state.replay.channels[channel.index()];
        c.playing = false;
        c.active_playlist_bank = None;
        c.auto_return_armed = false;
        Ok(())
    }
}
