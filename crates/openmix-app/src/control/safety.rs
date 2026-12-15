//! Session replacement belongs to the control actor. The UI confirms a specific
//! target and current output set. Neither the consent nor the local requests are wire types.
use super::{Actor, Gateway, Request, load_preset, save_preset};
use openmix_api::{ApiDispatchError, CommandSink};
use openmix_core::{
    CoreCommand as C, CoreError, InputId, ProtectedOutputs as P, StudioPreset, StudioSnapshot,
};
use openmix_ui::{GuardFailure as Failure, GuardStamp, UiNotice};
use openmix_video::{ExternalOutputBackendKind, OutputSinkConfig};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
pub(super) struct OutputGuard {
    pub(super) stamp: GuardStamp,
    queued: [u16; 10],
    draining: P,
    through: u64,
    fullscreen_stops: [u64; 2],
    first_stop: u64,
    last_routes: [Option<Arc<StudioSnapshot>>; 10],
    pub(super) closing: bool,
    replacing: bool,
}

impl Request {
    pub(super) fn output_flags(&self) -> P {
        match self {
            Self::VirtualCamera(config, _) if config.active.is_some() => P::VIRTUAL_CAMERA,
            Self::Core(command, _) => match command.as_ref() {
                C::SetStreaming {
                    channel: Some(channel @ 1..=3),
                    ..
                } => P::STREAMS[usize::from(*channel - 1)],
                C::SetStreaming { channel: None, .. } => P::STREAM_1 | P::STREAM_2 | P::STREAM_3,
                C::SetRecording { .. } => P::RECORDING,
                C::SetExternalOutput { .. } => P::EXTERNAL,
                C::SetIsoRecorder { .. } => P::ISO,
                C::SetReplayRecording { .. } => P::REPLAY,
                C::SetFullscreen {
                    output_index: 1, ..
                } => P::FULLSCREEN_1,
                C::SetFullscreen {
                    output_index: 2, ..
                } => P::FULLSCREEN_2,
                _ => P::empty(),
            },
            _ => P::empty(),
        }
    }
}

impl OutputGuard {
    pub(super) fn new(snapshot: &StudioSnapshot) -> Self {
        Self {
            stamp: GuardStamp {
                outputs: snapshot.protected_outputs(),
                ..GuardStamp::default()
            },
            ..Self::default()
        }
    }

    fn pending(&self) -> P {
        let mut pending = P::empty();
        for (flag, count) in P::all().iter().zip(self.queued) {
            pending.set(flag, count > 0);
        }
        pending
    }

    pub(super) fn enqueue(&mut self, flags: P) -> Result<(), ApiDispatchError> {
        if self.closing || self.replacing {
            return Err(ApiDispatchError::Closed);
        }
        if flags.is_empty() {
            return Ok(());
        }
        self.stamp.activity = self.stamp.activity.wrapping_add(1);
        for (flag, count) in P::all().iter().zip(&mut self.queued) {
            if flags.contains(flag) {
                *count += 1;
            }
        }
        Ok(())
    }

    pub(super) fn publish(
        &mut self,
        state: &StudioSnapshot,
        preset: u64,
        previous: Arc<StudioSnapshot>,
    ) {
        let active = state.protected_outputs();
        let stopped = self.stamp.outputs - active;
        if !stopped.is_empty() {
            if self.draining.is_empty() {
                self.first_stop = state.revision;
            }
            self.draining |= stopped;
            self.through = state.revision;
            for (slot, flag) in [P::FULLSCREEN_1, P::FULLSCREEN_2].into_iter().enumerate() {
                if stopped.contains(flag) { self.fullscreen_stops[slot] = state.revision; }
            }
            for (flag, routes) in P::all().iter().zip(&mut self.last_routes) {
                if stopped.contains(flag) {
                    *routes = Some(previous.clone());
                }
            }
        }
        if self.stamp.outputs != active {
            self.stamp.activity = self.stamp.activity.wrapping_add(1);
        }
        self.stamp.outputs = active;
        self.stamp.preset = preset;
    }

    fn acknowledge(&mut self, applied: u64, failed: u64, closed: [u64;2]) -> bool {
        if self.fullscreen_stops.into_iter().zip(closed).any(|(stop,ack)| stop > ack) {return false;}
        if self.draining.is_empty() || applied < self.through {
            return false;
        }
        self.draining = P::empty();
        self.last_routes.fill(None);
        failed >= self.first_stop
    }
}

impl Gateway {
    pub(crate) fn session_guard(&self) -> GuardStamp {
        let guard = self.guard.lock();
        let mut stamp = guard.stamp;
        stamp.outputs |= guard.pending() | guard.draining;
        if self.camera.snapshot().active
            || (stamp.outputs.contains(P::EXTERNAL)
                && self.outputs.load().external.backend == ExternalOutputBackendKind::VirtualCamera)
        {
            stamp.outputs.insert(P::VIRTUAL_CAMERA);
        }
        stamp
    }

    pub(super) fn finish_output_request(&self, flags: P) {
        if flags.is_empty() {
            return;
        }
        let mut guard = self.guard.lock();
        for (flag, count) in P::all().iter().zip(&mut guard.queued) {
            if flags.contains(flag) {
                *count -= 1;
            }
        }
    }
}

fn routed(state: &StudioSnapshot, config: &OutputSinkConfig, outputs: P, id: InputId) -> bool {
    let feeds = |route| state.input_feeds_route(id, route);
    let feeds_input = |input: &InputId| feeds(openmix_core::OutputRoutingSource::Input(*input));
    state.input_feeds_output(id)
        || (outputs.contains(P::ISO)
            && state
                .outputs
                .iso_recorder
                .selected_inputs
                .iter()
                .any(feeds_input))
        || (outputs.contains(P::REPLAY)
            && state
                .replay
                .config
                .camera_inputs
                .iter()
                .flatten()
                .any(feeds_input))
        || (outputs.contains(P::FULLSCREEN_1) && feeds(state.outputs.fullscreen.source_1))
        || (outputs.contains(P::FULLSCREEN_2) && feeds(state.outputs.fullscreen.source_2))
        || (outputs.intersects(P::EXTERNAL | P::VIRTUAL_CAMERA)
            && (feeds(config.external.video_source) || feeds(state.outputs.external.source)))
        || (outputs.contains(P::RECORDING)
            && (feeds(config.recording.video_source)
                || config
                    .dual_recording
                    .as_ref()
                    .is_some_and(|record| feeds(record.video_source))))
        || P::STREAMS
            .into_iter()
            .zip(&config.streams)
            .any(|(flag, profile)| outputs.contains(flag) && feeds(profile.video_source))
}

#[derive(Debug)]
pub(super) enum Replacement {
    New,
    Close,
    Open(PathBuf, Box<StudioPreset>),
    Restore(Box<StudioPreset>),
}

enum FileResult {
    Open(Box<Replacement>, GuardStamp),
    Saved(PathBuf, String, u64),
}

struct Drain {
    action: Replacement,
    stamp: GuardStamp,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct SessionWork {
    file: Option<tokio::task::JoinHandle<Result<FileResult, String>>>,
    file_deadline: Option<Instant>,
    drain: Option<Drain>,
}

impl Actor {
    pub(super) fn check_protected_command(&self, command: &C) -> Result<(), CoreError> {
        if !matches!(
            command,
            C::ResetStudio | C::LoadPreset { .. } | C::RemoveInput { .. }
        ) {
            return Ok(());
        }
        let outputs = self.gateway.session_guard().outputs;
        if outputs.is_empty() && self.session.drain.is_none() {
            return Ok(());
        }
        match command {
            C::LoadPreset { preset } => {
                preset.validate()?;
                Err(CoreError::ProtectedOutput)
            }
            C::ResetStudio => Err(CoreError::ProtectedOutput),
            C::RemoveInput { id } => {
                if !self.engine.state().contains_input(*id) {
                    return Err(CoreError::InputNotFound(*id));
                }
                let config = self.gateway.outputs.load();
                let guard = self.gateway.guard.lock();
                if routed(self.engine.state(), &config, outputs, *id)
                    || guard
                        .last_routes
                        .iter()
                        .flatten()
                        .any(|state| routed(state, &config, outputs, *id))
                {
                    return Err(CoreError::ProtectedInput);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(super) fn session_busy(&self) -> bool {
        self.session.file.is_some()
            || self.session.drain.is_some()
            || self.gateway.guard.lock().closing
    }

    pub(super) fn read_candidate(&mut self, path: PathBuf, guard: GuardStamp) {
        if self.session_busy() {
            return self.ui.notice(UiNotice::GuardFailed(Failure::Busy));
        }
        if guard != self.gateway.session_guard() {
            return self.ui.notice(UiNotice::GuardFailed(Failure::Changed));
        }
        self.session.file_deadline = Some(Instant::now() + Duration::from_secs(30));
        self.session.file = Some(tokio::task::spawn_blocking(move || {
            let preset = load_preset(&path).map_err(|e| e.to_string())?;
            let action = Replacement::Open(path, Box::new(preset));
            Ok(FileResult::Open(Box::new(action), guard))
        }));
    }

    pub(super) fn save_session(&mut self, path: PathBuf, name: String, preset: u64) {
        if self.session_busy() {
            return self.ui.notice(UiNotice::GuardFailed(Failure::Busy));
        }
        if self.engine.preset_revision() != preset {
            return self.ui.notice(UiNotice::GuardFailed(Failure::SaveChanged));
        }
        let snapshot = self.gateway.snapshot();
        self.session.file_deadline = Some(Instant::now() + Duration::from_secs(30));
        self.session.file = Some(tokio::task::spawn_blocking(move || {
            let candidate = StudioPreset::from_snapshot(&snapshot, &name, "");
            save_preset(&path, &candidate).map_err(|e| e.to_string())?;
            Ok(FileResult::Saved(path, name, preset))
        }));
    }

    pub(super) fn begin_replacement(&mut self, action: Replacement, guard: GuardStamp) {
        if self.session_busy() {
            return self.ui.notice(UiNotice::GuardFailed(Failure::Busy));
        }
        // The candidate has already passed the bounded v1 loader. Review the
        // exact same (owned) candidate through the entire shutdown sequence.
        if guard != self.gateway.session_guard() {
            return self.ui.notice(UiNotice::GuardFailed(Failure::Changed));
        }
        if let Replacement::Restore(candidate) = &action
            && candidate.validate().is_err()
        {
            return self.recovery_failed();
        }
        // Consume consent even on a failed attempt, including a clean quit.
        let consumed = {
            let mut state = self.gateway.guard.lock();
            if !state.pending().is_empty()
                || guard.activity != state.stamp.activity
                || guard.preset != state.stamp.preset
            {
                return self.ui.notice(UiNotice::GuardFailed(Failure::Changed));
            }
            state.stamp.activity = state.stamp.activity.wrapping_add(1);
            state.stamp
        };
        if !guard.is_protected() {
            return self.finish_replacement(action, consumed);
        }
        for stop in self.engine.state().output_stop_commands() {
            if self.apply(stop).is_err() {
                return self.ui.notice(UiNotice::GuardFailed(Failure::Shutdown));
            }
        }
        self.session.drain = Some(Drain {
            action,
            stamp: self.gateway.session_guard(),
            deadline: Instant::now() + Duration::from_secs(35),
        });
    }

    pub(super) async fn poll_session(&mut self) {
        let (applied, failed) = self.video.output_revisions();
        let closed = self.gateway.fullscreen_closed.each_ref().map(|ack| ack.load(std::sync::atomic::Ordering::Acquire));
        let error = self.gateway.guard.lock().acknowledge(applied, failed, closed);
        if error {
            self.session.drain = None;
            self.ui.notice(UiNotice::GuardFailed(Failure::Shutdown));
        }
        if let Some(drain) = self.session.drain.take() {
            let current = self.gateway.session_guard();
            if Instant::now() >= drain.deadline {
                self.ui.notice(UiNotice::GuardFailed(Failure::Shutdown));
            } else if current.activity != drain.stamp.activity
                || current.preset != drain.stamp.preset
                || !drain.stamp.outputs.contains(current.outputs)
            {
                self.ui.notice(UiNotice::GuardFailed(Failure::Changed));
            } else if current.is_protected() {
                self.session.drain = Some(drain);
            } else {
                self.finish_replacement(drain.action, drain.stamp);
            }
        }
        if self
            .session
            .file_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            // An OS operation already running cannot be cancelled portably. Retain
            // its only slot until it returns, but never use its late result.
            self.session.file_deadline = None;
            if let Some(job) = &self.session.file {
                job.abort();
            }
            self.ui.notice(UiNotice::SessionFailed(
                std::io::Error::from(std::io::ErrorKind::TimedOut).to_string(),
            ));
        }
        if self
            .session
            .file
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
            && let Some(job) = self.session.file.take()
        {
            if self.session.file_deadline.take().is_none() {
                return;
            }
            match job.await {
                Ok(Ok(FileResult::Open(action, guard))) => self.begin_replacement(*action, guard),
                Ok(Ok(FileResult::Saved(path, name, preset))) => {
                    if self.engine.preset_revision() != preset {
                        return self.ui.notice(UiNotice::GuardFailed(Failure::SaveChanged));
                    }
                    *self.gateway.preset_name.lock() = Some(name);
                    let _ = self.apply(C::MarkPresetSaved);
                    self.ui.notice(UiNotice::PresetSaved { path });
                }
                Ok(Err(error)) => self.ui.notice(UiNotice::SessionFailed(error)),
                Err(error) => self.ui.notice(UiNotice::SessionFailed(error.to_string())),
            }
        }
    }

    fn finish_replacement(&mut self, action: Replacement, consent: GuardStamp) {
        // Close admission under the same lock used for queued output starts. Do not
        // hold it across engine, audio, video or repaint callbacks.
        {
            let mut state = self.gateway.guard.lock();
            if state.stamp.activity != consent.activity
                || state.stamp.preset != consent.preset
                || !state.pending().is_empty()
                || !state.draining.is_empty()
                || state.stamp.is_protected()
                || self.gateway.camera.snapshot().active
            {
                return self.ui.notice(UiNotice::GuardFailed(Failure::Changed));
            }
            state.replacing = true;
        }
        let result = match action {
            Replacement::Close => Ok(UiNotice::SessionClosed),
            Replacement::New => self.apply(C::ResetStudio).map(|_| UiNotice::SessionReset),
            Replacement::Open(path, preset) => self
                .apply(C::LoadPreset { preset })
                .map(|_| UiNotice::SessionOpened(path)),
            Replacement::Restore(preset) => self
                .apply_restored(*preset)
                .map(|_| UiNotice::RecoveryResolved { restored: true }),
        };
        {
            let mut state = self.gateway.guard.lock();
            if result.is_ok() {
                state.closing = matches!(result, Ok(UiNotice::SessionClosed));
                self.gateway
                    .recovery_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            state.replacing = false;
        }
        self.ui
            .notice(result.unwrap_or_else(|error| UiNotice::SessionFailed(error.to_string())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_is_closed_for_outputs_and_edits_during_replacement_or_exit() {
        let mut guard = OutputGuard::default();
        for closing in [false, true] {
            guard.closing = closing;
            guard.replacing = !closing;
            for flags in [P::empty(), P::VIRTUAL_CAMERA, P::STREAM_1] {
                assert_eq!(guard.enqueue(flags), Err(ApiDispatchError::Closed));
            }
            assert!(guard.pending().is_empty());
        }
    }

    #[test]
    fn fullscreen_stop_waits_for_the_matching_native_window() {
        let mut state = StudioSnapshot::new(openmix_core::ProductionSettings::default());
        state.outputs.fullscreen.output_2_active = true;
        let mut guard = OutputGuard::new(&state);
        let previous = Arc::new(state.clone());
        state.outputs.fullscreen.output_2_active = false;
        state.revision=7;
        guard.publish(&state,0,previous);
        assert!(!guard.acknowledge(8,0,[8,6]));
        assert_eq!(guard.draining,P::FULLSCREEN_2);
        assert!(!guard.acknowledge(8,0,[8,7]));
        assert!(guard.draining.is_empty());
    }

    #[test]
    fn queued_activities_and_concurrent_stops_hold_until_the_last_ack() {
        let mut snapshot = StudioSnapshot::new(openmix_core::ProductionSettings::default());
        let mut guard = OutputGuard::new(&snapshot);
        let inactive = guard.stamp;
        guard.enqueue(P::STREAM_1 | P::RECORDING).unwrap();
        assert_eq!(guard.pending(), P::STREAM_1 | P::RECORDING);
        assert_ne!(guard.stamp.activity, inactive.activity);
        snapshot.outputs.recording.active = true;
        snapshot.outputs.iso_recorder.active = true;
        guard.publish(&snapshot, 3, Arc::new(snapshot.clone()));
        let old = Arc::new(snapshot.clone());
        snapshot.outputs.recording.active = false;
        snapshot.revision = 12;
        guard.publish(&snapshot, 3, old);
        let old = Arc::new(snapshot.clone());
        snapshot.outputs.iso_recorder.active = false;
        snapshot.revision = 13;
        guard.publish(&snapshot, 3, old);
        assert!(!guard.acknowledge(12, 12,[0;2]));
        assert_eq!(guard.draining, P::RECORDING | P::ISO);
        assert!(guard.acknowledge(13, 12,[0;2]), "first finalizer failed");
        assert!(guard.draining.is_empty());
    }
}
