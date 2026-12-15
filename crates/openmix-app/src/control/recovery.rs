use std::sync::atomic::Ordering;

use openmix_api::{ApiDispatchError, CommandSink, DispatchResult};
use openmix_core::{CoreError, StudioPreset, StudioSnapshot};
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

fn protected(snapshot: &StudioSnapshot) -> bool {
    let outputs = &snapshot.outputs;
    outputs.recording.active
        || outputs.recording.paused
        || outputs
            .streaming
            .channels
            .iter()
            .any(|channel| channel.status.is_active())
        || outputs.iso_recorder.active
        || outputs.external.active
        || outputs.fullscreen.active
        || outputs.fullscreen.output_2_active
        || snapshot.replay.recording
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
        if self.recovery.offer.is_none() || self.recovery.discarding {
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
        if protected(self.engine.state())
            || self.gateway.camera.snapshot().active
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
        self.gateway.recovery_epoch.fetch_add(1, Ordering::AcqRel);
        self.recovery.revision = self.engine.preset_revision();
        self.recovery.worker.restored(self.gateway.snapshot());
        self.recovery.offer = None;
        self.ui
            .notice(UiNotice::RecoveryResolved { restored: true });
        Ok(outcome)
    }

    // Commands already queued against the prior session cannot authorize a
    // start, restore, save or other mutation against the new production.
    pub(super) fn reject_stale(&self, request: Request) {
        match request {
            Request::Core(_, Some(reply)) => {
                let _ = reply.send(Err(ApiDispatchError::Closed));
            }
            Request::VirtualCamera(_, reply) => {
                let _ = reply.send(Err(ApiDispatchError::Closed.into()));
            }
            Request::Open(_) | Request::Save(_, _) => self.ui.notice(UiNotice::DispatchFailed(
                openmix_ui::UiDispatchError::Disconnected,
            )),
            Request::RestoreRecovery(()) | Request::DiscardRecovery => self.recovery_failed(),
            Request::Core(_, None) | Request::Audio(_) | Request::Video(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use openmix_core::{CoreCommand, ProductionSettings, StudioSnapshot};

    use super::super::{AppConfig, Gateway, Request};
    use super::protected;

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
        assert_ne!(queue.try_recv().unwrap().0, current);
        assert_eq!(queue.try_recv().unwrap().0, current);
    }

    #[test]
    fn either_fullscreen_or_virtual_output_blocks_restore() {
        let mut state = StudioSnapshot::new(ProductionSettings::default());
        assert!(!protected(&state));
        state.outputs.external.active = true;
        assert!(protected(&state));
        state.outputs.external.active = false;
        state.outputs.fullscreen.output_2_active = true;
        assert!(protected(&state));
        state.outputs.fullscreen.output_2_active = false;
        state.outputs.fullscreen.active = true;
        assert!(protected(&state));
    }
}
