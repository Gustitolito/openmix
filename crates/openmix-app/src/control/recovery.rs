use openmix_api::{ApiDispatchError, CommandSink, DispatchResult};
use openmix_core::{CoreError, StudioPreset};
use openmix_recovery::{Event, Offer, Recovery};
use openmix_ui::UiNotice;
use openmix_video::{OutputSinkConfig, VideoCommand};

use super::{Actor, AppConfig, Request};

pub(super) struct State {
    pub(super) worker: Recovery,
    revision: u64,
    offer: Option<Box<Offer>>,
    discarding: bool,
}

impl State {
    pub(super) fn new(config: &AppConfig, interactive: bool, revision: u64) -> Self {
        Self {
            worker: Recovery::start(config.api.preset_sandbox_dir.clone(), interactive),
            revision,
            offer: None,
            discarding: false,
        }
    }
}

impl Actor {
    pub(super) fn observe_edits(&mut self) {
        let revision = self.engine.preset_revision();
        if self.recovery.revision == revision {
            return;
        }
        self.recovery.revision = revision;
        if self.engine.state().preset_dirty {
            self.recovery.worker.edit(self.gateway.snapshot());
        } else {
            self.recovery.worker.retire();
        }
    }

    pub(super) fn poll_recovery(&mut self) {
        while let Some(event) = self.recovery.worker.poll() {
            let notice = match event {
                Event::Available(offer) => {
                    let notice = UiNotice::RecoveryAvailable {
                        timestamp: offer.timestamp.clone(),
                        source: offer.source.clone(),
                        fallback: offer.fallback,
                    };
                    self.recovery.offer = Some(offer);
                    notice
                }
                Event::StorageWarning => UiNotice::RecoveryWarning,
                Event::DiscardFailed => {
                    self.recovery.discarding = false;
                    UiNotice::RecoveryFailed
                }
                Event::Discarded => {
                    self.recovery.offer = None;
                    self.recovery.discarding = false;
                    UiNotice::RecoveryResolved { restored: false }
                }
            };
            self.ui.notice(notice);
        }
    }

    pub(super) fn discard_recovery(&mut self) {
        if self.recovery.offer.is_none() || self.recovery.discarding || self.session_busy() {
            self.recovery_failed();
            return;
        }
        self.recovery.discarding = true;
        self.recovery.worker.discard();
    }

    pub(super) fn recovery_failed(&self) {
        self.ui.notice(UiNotice::RecoveryFailed);
    }

    pub(super) fn recovery_preset(&self) -> Option<StudioPreset> {
        if self.recovery.discarding {
            return None;
        }
        self.recovery
            .offer
            .as_ref()
            .map(|offer| offer.preset.clone())
    }

    pub(super) fn apply_restored(&mut self, preset: StudioPreset) -> DispatchResult {
        if self.engine.state().has_protected_output()
            || self.gateway.session_guard().is_protected()
            || self.recovery.discarding
            || self.recovery.offer.is_none()
        {
            return Err(CoreError::Validation("Recovery unavailable".into()).into());
        }
        let mut engine = self.engine.clone();
        let outcome = engine.restore_recovery(preset)?;
        // A startup --stream-url or environment setting must not carry over.
        // Clear the runtime profiles before publishing the recovered snapshot.
        let mut config = (**self.gateway.outputs.load()).clone();
        config.streams = OutputSinkConfig::default().streams;
        self.dispatch_video(VideoCommand::UpdateOutputConfig { config })
            .map_err(|_| ApiDispatchError::Closed)?;
        self.ui.clear_pending_triggers();
        self.engine = engine;
        *self.gateway.preset_name.lock() = None;
        self.publish(&outcome);
        self.recovery.revision = self.engine.preset_revision();
        self.recovery.worker.restored(self.gateway.snapshot());
        self.recovery.offer = None;
        Ok(outcome)
    }

    // Commands already queued against the prior session cannot authorize a
    // start, restore, save or other mutation against the new production.
    pub(super) fn reject_stale(&self, request: Request) {
        match request {
            Request::Core(_, Some(reply)) => {
                let _ = reply.send(Err(ApiDispatchError::Closed));
            }
            Request::VirtualCamera(_, Some(reply), _) | Request::ExternalOutput(_, Some(reply)) => {
                let _ = reply.send(Err(ApiDispatchError::Closed.into()));
            }
            Request::Session(_, _) | Request::Save(_, _, _) => self
                .ui
                .notice(UiNotice::GuardFailed(openmix_ui::GuardFailure::Changed)),
            Request::RestoreRecovery(_) | Request::DiscardRecovery => self.recovery_failed(),
            Request::Relink { deadline, .. } => self
                .gateway
                .preflight
                .finish_relink(deadline, Err(openmix_core::preflight::RelinkError::Stale)),
            Request::VirtualCamera(_, None, Some(id)) => {
                self.ui.record_vcam_start_outcome(id, None);
            }
            Request::VirtualCamera(_, None, None)
            | Request::ExternalOutput(_, None)
            | Request::RefreshPreflight
            | Request::Core(_, None)
            | Request::Audio(_)
            | Request::Video(_)
            | Request::UpdateDualRecording(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use openmix_core::{CoreCommand, ProductionSettings, StudioSnapshot};

    use super::super::{AppConfig, Gateway, Request};

    #[test]
    fn an_already_queued_start_cannot_cross_the_restore_epoch() {
        let (gateway, mut queue) = Gateway::new(
            StudioSnapshot::new(ProductionSettings::default()),
            None,
            &AppConfig::default(),
            true,
        );
        let start = || Request::Core(Box::new(CoreCommand::SetRecording { active: true }), None);
        gateway.send(start()).unwrap();
        gateway.recovery_epoch.fetch_add(1, Ordering::AcqRel);
        gateway.send(start()).unwrap();
        let current = gateway.recovery_epoch.load(Ordering::Acquire);
        let (old, stale, _) = queue.try_recv().unwrap();
        assert_ne!(old, current);
        gateway.finish_output_request(stale.output_flags());
        assert!(gateway.session_guard().is_protected());
        let (epoch, fresh, _) = queue.try_recv().unwrap();
        assert_eq!(epoch, current);
        gateway.finish_output_request(fresh.output_flags());
        assert!(!gateway.session_guard().is_protected());
    }

    #[test]
    fn a_late_completion_cannot_trigger_recording_for_a_restored_clip_with_the_same_id() {
        use openmix_core::{
            InputCategory, InputId, InputSourceConfig, InputState, StudioEngine, StudioEventKind,
        };
        use openmix_video::CoreCommandSender;
        use std::sync::Arc;

        let mut engine = StudioEngine::new(ProductionSettings::default());
        let id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: "Clip".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::VideoFile {
                    path: "clip.mp4".into(),
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        let old = engine.state().session_revision;
        let (gateway, mut queue) =
            Gateway::new(engine.snapshot(), None, &AppConfig::default(), true);
        let completed = || CoreCommand::ReportInputPlayback {
            id,
            state: InputState::Completed,
            position_ms: 100,
            duration_ms: 100,
        };
        gateway.try_send_core_in_session(old, completed()).unwrap();
        let preset = engine.export_preset("Recovered", "");
        engine.restore_recovery(preset).unwrap();
        assert!(engine.state().contains_input(id));
        gateway.store.publish_snapshot(Arc::new(engine.snapshot()));

        // The original reader may finish either side of publication. The
        // command already queued must fail even without an epoch increment.
        let (epoch, _, session) = queue.try_recv().unwrap();
        assert_eq!(session, Some(old));
        assert!(!gateway.is_current(epoch, session, engine.state()));
        assert!(gateway.try_send_core_in_session(old, completed()).is_err());
        assert!(queue.try_recv().is_err());
        assert!(!engine.state().has_protected_output());
        assert_ne!(
            engine.state().input_by_id(id).unwrap().playback.state,
            InputState::Completed
        );

        // A completion from the new reader can still produce the trigger event.
        gateway
            .try_send_core_in_session(engine.state().session_revision, completed())
            .unwrap();
        let (epoch, Request::Core(command, _), session) = queue.try_recv().unwrap() else {
            panic!("expected playback feedback")
        };
        assert!(gateway.is_current(epoch, session, engine.state()));
        assert!(
            engine
                .apply(*command)
                .unwrap()
                .events
                .iter()
                .any(|event| event.kind == StudioEventKind::InputPlaybackCompleted { id })
        );
    }

    #[test]
    fn either_fullscreen_or_virtual_output_blocks_restore() {
        let mut state = StudioSnapshot::new(ProductionSettings::default());
        assert!(!state.has_protected_output());
        state.outputs.external.active = true;
        assert!(state.has_protected_output());
        state.outputs.external.active = false;
        state.outputs.fullscreen.output_2_active = true;
        assert!(state.has_protected_output());
        state.outputs.fullscreen.output_2_active = false;
        state.outputs.fullscreen.active = true;
        assert!(state.has_protected_output());
    }
}
