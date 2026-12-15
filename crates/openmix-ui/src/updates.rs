//! Opt-in desktop notifications for stable OpenMix releases.

use std::future::Future;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use openmix_core::{CoreCommand, OutputEventKind, StudioEventKind};
use openmix_i18n::Message;
use semver::Version;
use serde::Deserialize;
use tokio::sync::oneshot;

use crate::UiBackend;
use crate::i18n::{format, tr};

const PREFERENCE: &str = "openmix.updateChecks";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/Gustitolito/openmix/releases/latest";
const RELEASE_PAGE: &str = "https://github.com/Gustitolito/openmix/releases/tag/";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const ACTIVITY_POLL: Duration = Duration::from_millis(50);
const OUTPUT_SETTLE: Duration = Duration::from_secs(2);
const NOTIFICATION_DURATION: Duration = Duration::from_secs(8);
const MAX_RELEASE_BYTES: usize = 512 * 1024;

#[derive(Debug, PartialEq, Eq)]
struct Release {
    version: Version,
    tag: String,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Available(Release),
    NoUpdate,
    Failed,
    Suppressed,
}

#[derive(Debug)]
struct Running {
    cancel: Option<oneshot::Sender<()>>,
    result: mpsc::Receiver<Outcome>,
}

#[derive(Debug)]
pub(crate) struct UpdateChecks {
    enabled: bool,
    next_check: Instant,
    quiet_until: Instant,
    running: Option<Running>,
    outcome: Option<Outcome>,
    notify_until: Option<Instant>,
}

impl UpdateChecks {
    pub(crate) fn new(storage: Option<&dyn eframe::Storage>) -> Self {
        let enabled = storage
            .and_then(|storage| storage.get_string(PREFERENCE))
            .as_deref()
            == Some("true");
        let now = Instant::now();
        Self {
            enabled,
            next_check: now,
            quiet_until: now + OUTPUT_SETTLE,
            running: None,
            outcome: None,
            notify_until: None,
        }
    }

    pub(crate) fn save(&self, storage: &mut dyn eframe::Storage) {
        storage.set_string(PREFERENCE, self.enabled.to_string());
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.suppress();
        }
    }

    fn suppress(&mut self) {
        if let Some(running) = &mut self.running {
            running.cancel.take();
        }
        self.outcome = None;
        self.notify_until = None;
    }

    fn output_changed(&mut self, now: Instant) {
        self.quiet_until = now + OUTPUT_SETTLE;
        self.suppress();
    }

    pub(crate) fn observe_command(&mut self, command: &CoreCommand) {
        if matches!(
            command,
            CoreCommand::SetRecording { .. }
                | CoreCommand::SetStreaming { .. }
                | CoreCommand::SetIsoRecorder { .. }
                | CoreCommand::SetExternalOutput { .. }
                | CoreCommand::SetFullscreen { .. }
                | CoreCommand::SetReplayRecording { .. }
        ) {
            self.output_changed(Instant::now());
        }
    }

    pub(crate) fn observe_event(&mut self, event: &StudioEventKind) {
        // ReplayStateChanged also covers non-capture changes. Treat it conservatively
        // so a remote capture start and stop between frames invalidates a result.
        if matches!(event, StudioEventKind::ReplayStateChanged)
            || matches!(event, StudioEventKind::OutputStateChanged { output }
                if !matches!(output, OutputEventKind::Playlist { .. }))
        {
            self.output_changed(Instant::now());
        }
    }

    fn poll_result(&mut self, allowed: bool, now: Instant) {
        if !allowed {
            self.suppress();
        }
        let Some(running) = &self.running else {
            return;
        };
        let outcome = match running.result.try_recv() {
            Ok(outcome) => outcome,
            Err(mpsc::TryRecvError::Disconnected) => Outcome::Failed,
            Err(mpsc::TryRecvError::Empty) => return,
        };
        let was_cancelled = running.cancel.is_none();
        self.running = None;
        if allowed && !was_cancelled && outcome != Outcome::Suppressed {
            self.notify_until =
                matches!(outcome, Outcome::Available(_)).then_some(now + NOTIFICATION_DURATION);
            self.outcome = Some(outcome);
        }
    }

    pub(crate) fn tick(
        &mut self,
        ctx: &egui::Context,
        backend: &Arc<dyn UiBackend>,
        closing: bool,
    ) {
        let now = Instant::now();
        let allowed = self.enabled && !closing && self.idle(backend.as_ref(), now);
        self.poll_result(allowed, now);
        if !self.enabled || closing || self.running.is_some() {
            return;
        }
        let due = self.next_check.max(self.quiet_until);
        if now < due {
            ctx.request_repaint_after(due - now);
        } else if allowed {
            self.next_check = now + CHECK_INTERVAL;
            self.running = start_check(ctx.clone(), backend.clone());
            if self.running.is_none() {
                self.outcome = Some(Outcome::Failed);
            }
            ctx.request_repaint();
        }
    }

    fn idle(&self, backend: &dyn UiBackend, now: Instant) -> bool {
        now >= self.quiet_until && !output_busy(backend)
    }

    pub(crate) fn show_settings(&mut self, ui: &mut egui::Ui, backend: &dyn UiBackend) {
        let mut enabled = self.enabled;
        if ui
            .checkbox(&mut enabled, tr(Message::UpdateOptIn))
            .changed()
        {
            self.set_enabled(enabled);
        }
        if self.enabled && self.idle(backend, Instant::now()) {
            match &self.outcome {
                Some(Outcome::Available(release)) => show_release(ui, release, backend),
                Some(Outcome::NoUpdate) => {
                    ui.label(tr(Message::UpdateNoStableRelease));
                }
                Some(Outcome::Failed) => {
                    ui.label(tr(Message::UpdateCheckFailed));
                }
                _ if self
                    .running
                    .as_ref()
                    .is_some_and(|check| check.cancel.is_some()) =>
                {
                    ui.label(tr(Message::UpdateChecking));
                }
                _ => {}
            }
        }
    }

    pub(crate) fn notification_visible(&self, backend: &dyn UiBackend) -> bool {
        let now = Instant::now();
        self.enabled
            && self.notify_until.is_some_and(|until| now < until)
            && self.idle(backend, now)
    }

    pub(crate) fn show_notification(&self, ui: &mut egui::Ui, backend: &dyn UiBackend) {
        if self.notification_visible(backend)
            && let Some(Outcome::Available(release)) = &self.outcome
        {
            egui::Frame::popup(ui.style()).show(ui, |ui| show_release(ui, release, backend));
        }
    }
}

fn show_release(ui: &mut egui::Ui, release: &Release, backend: &dyn UiBackend) {
    if output_busy(backend) {
        return;
    }
    ui.label(format(
        Message::UpdateAvailable,
        &[("version", &release.version.to_string())],
    ));
    if ui.button(tr(Message::UpdateViewRelease)).clicked() && !output_busy(backend) {
        ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
            "{RELEASE_PAGE}{}",
            release.tag
        )));
    }
}

fn output_busy(backend: &dyn UiBackend) -> bool {
    backend.snapshot().has_protected_output()
        || backend.update_output_busy()
        || (1..=3).any(|channel| {
            backend
                .output_stats(channel)
                .is_some_and(|stats| stats.status.is_active())
        })
}

fn start_check(ctx: egui::Context, backend: Arc<dyn UiBackend>) -> Option<Running> {
    let (cancel, cancellation) = oneshot::channel();
    let (reply, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("openmix-update".into())
        .spawn(move || {
            let outcome = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_or(Outcome::Failed, |runtime| {
                    let outcome = runtime.block_on(guarded_check(
                        cancellation,
                        || output_busy(backend.as_ref()),
                        fetch_release(),
                    ));
                    // A cancelled DNS lookup may still be running on Tokio's blocking pool.
                    runtime.shutdown_background();
                    outcome
                });
            let _ = reply.try_send(outcome);
            ctx.request_repaint();
        })
        .ok()?;
    Some(Running {
        cancel: Some(cancel),
        result,
    })
}

async fn guarded_check(
    cancellation: oneshot::Receiver<()>,
    busy: impl Fn() -> bool,
    request: impl Future<Output = Result<Option<Release>, ()>>,
) -> Outcome {
    if busy() {
        return Outcome::Suppressed;
    }
    tokio::select! {
        biased;
        _ = cancellation => Outcome::Suppressed,
        () = wait_until_busy(&busy) => Outcome::Suppressed,
        result = tokio::time::timeout(CHECK_TIMEOUT, request) => {
            if busy() {
                return Outcome::Suppressed;
            }
            match result {
                Ok(Ok(Some(release))) => Outcome::Available(release),
                Ok(Ok(None)) => Outcome::NoUpdate,
                Ok(Err(())) | Err(_) => Outcome::Failed,
            }
        }
    }
}

async fn wait_until_busy(busy: impl Fn() -> bool) {
    while !busy() {
        tokio::time::sleep(ACTIVITY_POLL).await;
    }
}

async fn fetch_release() -> Result<Option<Release>, ()> {
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| ())?;
    let client = reqwest::Client::builder()
        .user_agent(concat!("OpenMix/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(CHECK_TIMEOUT)
        .build()
        .map_err(|_| ())?;
    let mut response = client
        .get(LATEST_RELEASE_API)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| ())?;
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|bytes| bytes > MAX_RELEASE_BYTES as u64)
    {
        return Err(());
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        append_body(&mut body, &chunk)?;
    }
    newer_release(&body, &current)
}

fn append_body(body: &mut Vec<u8>, chunk: &[u8]) -> Result<(), ()> {
    if chunk.len() > MAX_RELEASE_BYTES - body.len() {
        return Err(());
    }
    body.extend_from_slice(chunk);
    Ok(())
}

fn newer_release(body: &[u8], current: &Version) -> Result<Option<Release>, ()> {
    let release: GitHubRelease = serde_json::from_slice(body).map_err(|_| ())?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let tag = release.tag_name;
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(&tag)).map_err(|_| ())?;
    Ok(
        (version.pre.is_empty() && version.cmp_precedence(current).is_gt())
            .then_some(Release { version, tag }),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::future::{pending, ready};
    use std::sync::atomic::Ordering;

    use openmix_core::{StreamStatus, StudioSnapshot};

    use super::*;
    use crate::test_backend::MockUiBackend;
    use eframe::Storage as _;

    #[derive(Default)]
    struct MemoryStorage(HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "html_url": "https://example.invalid/untrusted",
        }))
        .unwrap()
    }

    fn newer() -> Release {
        Release {
            version: Version::new(1, 10, 0),
            tag: "v1.10.0".to_owned(),
        }
    }

    fn mock_in_flight(
        updates: &mut UpdateChecks,
    ) -> (oneshot::Receiver<()>, mpsc::Sender<Outcome>) {
        let (cancel, cancellation) = oneshot::channel();
        let (send, result) = mpsc::channel();
        updates.running = Some(Running {
            cancel: Some(cancel),
            result,
        });
        (cancellation, send)
    }

    #[test]
    fn preference_defaults_off_and_round_trips_per_user() {
        let mut storage = MemoryStorage::default();
        let mut updates = UpdateChecks::new(Some(&storage));
        assert!(!updates.enabled);
        updates.set_enabled(true);
        updates.save(&mut storage);
        assert!(UpdateChecks::new(Some(&storage)).enabled);
        assert!(!UpdateChecks::new(None).enabled);
        updates.set_enabled(false);
        updates.save(&mut storage);
        assert!(!UpdateChecks::new(Some(&storage)).enabled);
        storage.set_string(PREFERENCE, "enabled".to_owned());
        assert!(!UpdateChecks::new(Some(&storage)).enabled);
    }

    #[test]
    fn stable_release_selection_uses_semver_precedence() {
        let current = Version::new(1, 9, 11);
        assert_eq!(
            newer_release(&release("v1.10.0", false, false), &current),
            Ok(Some(newer()))
        );
        assert!(
            newer_release(&release("1.10.0", false, false), &current)
                .unwrap()
                .is_some()
        );
        for tag in ["v1.8.99", "1.9.11", "1.9.11+new-build", "2.0.0-rc.1"] {
            assert_eq!(
                newer_release(&release(tag, false, false), &current),
                Ok(None),
                "{tag}"
            );
        }
        for (draft, prerelease) in [(true, false), (false, true)] {
            assert_eq!(
                newer_release(&release("v2.0.0", draft, prerelease), &current),
                Ok(None)
            );
        }
        let rc = Version::parse("1.10.0-rc.1").unwrap();
        assert_eq!(
            newer_release(&release("v1.10.0", false, false), &rc),
            Ok(Some(newer()))
        );
    }

    #[test]
    fn malformed_and_oversized_replies_fail_closed() {
        let current = Version::new(1, 0, 0);
        assert!(newer_release(b"not JSON", &current).is_err());
        assert!(newer_release(br#"{"tag_name":"v2.0.0"}"#, &current).is_err());
        for tag in ["latest", "v01.2.3", "v2.0.0/../../", "v2.0.0?open"] {
            assert!(
                newer_release(&release(tag, false, false), &current).is_err(),
                "{tag}"
            );
        }
        let mut body = vec![0; MAX_RELEASE_BYTES - 1];
        append_body(&mut body, &[0]).unwrap();
        assert!(append_body(&mut body, &[1]).is_err());
        assert_eq!(body.len(), MAX_RELEASE_BYTES);
    }

    #[test]
    fn preflight_suppression_does_not_poll_transport() {
        runtime().block_on(async {
            let (cancel, cancellation) = oneshot::channel();
            let request = async { panic!("active output started a check") };
            assert_eq!(
                guarded_check(cancellation, || true, request).await,
                Outcome::Suppressed
            );
            drop(cancel);

            let (cancel, cancellation) = oneshot::channel();
            drop(cancel);
            let request = async { panic!("cancelled consent started a check") };
            assert_eq!(
                guarded_check(cancellation, || false, request).await,
                Outcome::Suppressed
            );
        });
    }

    #[test]
    fn a_show_start_drops_an_in_flight_request() {
        struct DropFlag<'a>(&'a Cell<bool>);
        impl Drop for DropFlag<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        runtime().block_on(async {
            let (cancel, cancellation) = oneshot::channel();
            let busy = Cell::new(false);
            let dropped = Cell::new(false);
            let request = async {
                let _flag = DropFlag(&dropped);
                busy.set(true);
                pending().await
            };
            assert_eq!(
                guarded_check(cancellation, || busy.get(), request).await,
                Outcome::Suppressed
            );
            assert!(dropped.get());
            drop(cancel);
        });
    }

    #[test]
    fn worker_rechecks_activity_after_response_and_handles_offline() {
        runtime().block_on(async {
            let (cancel, cancellation) = oneshot::channel();
            let busy = Cell::new(false);
            let request = async {
                busy.set(true);
                Ok(Some(newer()))
            };
            assert_eq!(
                guarded_check(cancellation, || busy.get(), request).await,
                Outcome::Suppressed
            );
            drop(cancel);

            let (cancel, cancellation) = oneshot::channel();
            assert_eq!(
                guarded_check(cancellation, || false, ready(Err(()))).await,
                Outcome::Failed
            );
            drop(cancel);
        });
    }

    #[test]
    fn revoking_consent_interrupts_an_in_flight_request() {
        runtime().block_on(async {
            let (cancel, cancellation) = oneshot::channel();
            let request = async {
                drop(cancel);
                pending().await
            };
            assert_eq!(
                guarded_check(cancellation, || false, request).await,
                Outcome::Suppressed
            );
        });
    }

    #[test]
    fn opt_out_and_queued_output_changes_discard_late_replies() {
        let mut updates = UpdateChecks::new(None);
        let backend = MockUiBackend::new(0);
        updates.set_enabled(true);
        let (mut cancellation, reply) = mock_in_flight(&mut updates);
        updates.set_enabled(false);
        assert!(matches!(
            cancellation.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        updates.set_enabled(true);
        reply.send(Outcome::Available(newer())).unwrap();
        updates.poll_result(true, Instant::now());
        assert!(updates.outcome.is_none());

        let (mut cancellation, reply) = mock_in_flight(&mut updates);
        updates.observe_command(&CoreCommand::SetRecording { active: true });
        assert!(matches!(
            cancellation.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(!updates.idle(&backend, Instant::now()));
        reply.send(Outcome::Available(newer())).unwrap();
        updates.poll_result(true, Instant::now());
        assert!(updates.outcome.is_none());
    }

    #[test]
    fn a_remote_output_start_and_stop_between_frames_invalidates_a_ready_reply() {
        let mut updates = UpdateChecks::new(None);
        updates.set_enabled(true);
        let (_cancel, reply) = mock_in_flight(&mut updates);
        reply.send(Outcome::Available(newer())).unwrap();
        for active in [true, false] {
            updates.observe_event(&StudioEventKind::OutputStateChanged {
                output: OutputEventKind::External { active },
            });
        }
        updates.poll_result(true, Instant::now());
        assert!(updates.outcome.is_none());
        assert!(updates.notify_until.is_none());
    }

    #[test]
    fn publication_checks_fresh_snapshot_and_backend_runtime() {
        let backend = MockUiBackend::new(0);
        let mut updates = UpdateChecks::new(None);
        updates.set_enabled(true);
        let now = updates.quiet_until;
        let (_cancel, reply) = mock_in_flight(&mut updates);
        reply.send(Outcome::Available(newer())).unwrap();
        backend.update_output_busy.store(true, Ordering::Relaxed);
        updates.poll_result(updates.idle(&backend, now), now);
        assert!(updates.outcome.is_none());
        backend.update_output_busy.store(false, Ordering::Relaxed);

        let (_cancel, reply) = mock_in_flight(&mut updates);
        reply.send(Outcome::Available(newer())).unwrap();
        updates.poll_result(updates.idle(&backend, now), now);
        assert_eq!(updates.outcome, Some(Outcome::Available(newer())));
        assert!(updates.notify_until.is_some());
        backend.snapshot.lock().unwrap().replay.recording = true;
        updates.poll_result(updates.idle(&backend, now), now);
        assert!(updates.outcome.is_none());
        assert!(updates.notify_until.is_none());
    }

    #[test]
    fn every_protected_snapshot_output_blocks_checks_independently() {
        let backend = MockUiBackend::new(0);
        let clean = backend.snapshot();
        let start_outputs: [fn(&mut StudioSnapshot); 9] = [
            |s| s.outputs.streaming.channels[0].status = StreamStatus::Connecting,
            |s| s.outputs.streaming.channels[1].status = StreamStatus::Live,
            |s| s.outputs.streaming.channels[2].status = StreamStatus::Reconnecting { attempt: 1 },
            |s| {
                s.outputs.recording.active = true;
                s.outputs.recording.paused = true;
            },
            |s| s.outputs.iso_recorder.active = true,
            |s| s.outputs.external.active = true,
            |s| s.outputs.fullscreen.active = true,
            |s| s.outputs.fullscreen.output_2_active = true,
            |s| s.replay.recording = true,
        ];
        assert!(!output_busy(&backend));
        for start in start_outputs {
            let mut snapshot = clean.as_ref().clone();
            start(&mut snapshot);
            *backend.snapshot.lock().unwrap() = snapshot;
            assert!(output_busy(&backend));
        }
    }
}
