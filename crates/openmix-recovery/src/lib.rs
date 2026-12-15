//! Crash recovery is a single background writer and a one-slot snapshot mailbox.
//! The control thread never waits for disk access, serialization or a worker lock
//! held across I/O. The public event types intentionally exclude diagnostic text.
#![forbid(unsafe_code)]

mod sanitize;
mod storage;

use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use openmix_core::{StudioPreset, StudioSnapshot};
use parking_lot::{Condvar, Mutex};

pub const MAX_PRESET_BYTES: u64 = sanitize::MAX_BYTES;
const IDLE: Duration = Duration::from_millis(750);
const MAX_DELAY: Duration = Duration::from_secs(5);
const STALL: Duration = Duration::from_secs(10);

pub struct Offer {
    pub source: String,
    pub timestamp: String,
    pub fallback: bool,
    pub preset: StudioPreset,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offer")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum Event {
    Available(Box<Offer>),
    Discarded,
    DiscardFailed,
    StorageWarning,
}

struct Pending {
    first: Instant,
    last: Instant,
    snapshot: Arc<StudioSnapshot>,
}

impl Pending {
    fn due(&self) -> Instant {
        (self.first + MAX_DELAY).min(self.last + IDLE)
    }
}

#[derive(Default)]
struct Mailbox {
    epoch: u64,
    latest: Option<Pending>,
    adopt: Option<u64>,
    discard: bool,
    stop: bool,
    warning: bool,
    busy_since: Option<Instant>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<Mailbox>,
    ready: Condvar,
}

pub struct Recovery {
    shared: Arc<Shared>,
    events: mpsc::Receiver<Event>,
    finished: mpsc::Receiver<()>,
    failed: bool,
}

impl std::fmt::Debug for Recovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recovery").finish_non_exhaustive()
    }
}

impl Recovery {
    #[must_use]
    pub fn start(sandbox: Option<PathBuf>, offer_recovery: bool) -> Self {
        Self::spawn(
            move || storage::user_root(sandbox.as_deref()),
            offer_recovery,
        )
    }

    fn spawn(
        root: impl FnOnce() -> std::io::Result<PathBuf> + Send + 'static,
        offer: bool,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        shared.state.lock().busy_since = Some(Instant::now());
        let worker = shared.clone();
        let (send, events) = mpsc::sync_channel(4);
        let (done, finished) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("openmix-recovery".into())
            .spawn(move || {
                if let Ok(path) = root() {
                    run(&worker, &send, &path, offer);
                }
                let _ = done.send(());
            });
        Self {
            shared,
            events,
            finished,
            failed: false,
        }
    }

    pub fn edit(&self, snapshot: Arc<StudioSnapshot>) {
        let now = Instant::now();
        let mut state = self.shared.state.lock();
        let first = state.latest.as_ref().map_or(now, |pending| pending.first);
        state.latest = Some(Pending {
            first,
            last: now,
            snapshot,
        });
        self.shared.ready.notify_one();
    }

    /// Successful user save, reset or replacement. An unresolved startup offer
    /// belongs to a different lease and survives these boundaries.
    pub fn retire(&self) {
        let mut state = self.shared.state.lock();
        state.epoch += 1;
        state.latest = None;
        self.shared.ready.notify_one();
    }

    /// Called only after the authoritative engine commit. Continue the claimed
    /// file series as the safety copy of a new unsaved production. This keeps a
    /// known good copy even if the studio crashes during its very first autosave.
    pub fn restored(&self, snapshot: Arc<StudioSnapshot>) {
        let mut state = self.shared.state.lock();
        state.epoch += 1;
        state.adopt = Some(state.epoch);
        let now = Instant::now();
        state.latest = Some(Pending {
            first: now,
            last: now,
            snapshot,
        });
        self.shared.ready.notify_one();
    }

    /// Call only for an outstanding Available event, once per decision.
    pub fn discard(&self) {
        self.shared.state.lock().discard = true;
        self.shared.ready.notify_one();
    }

    pub fn poll(&mut self) -> Option<Event> {
        match self.events.try_recv() {
            Ok(event) => return Some(event),
            Err(mpsc::TryRecvError::Disconnected) if !self.failed => {
                self.failed = true;
                return Some(Event::StorageWarning);
            }
            _ => {}
        }
        let mut state = self.shared.state.lock();
        if state.busy_since.is_some_and(|t| t.elapsed() > STALL) {
            state.busy_since = None;
            state.warning = true;
        }
        std::mem::take(&mut state.warning).then_some(Event::StorageWarning)
    }

    /// After the control loop exits, give the worker bounded time to retire a
    /// deliberate close. Unexpected termination never resolves a recovery.
    #[must_use]
    pub fn close(&self, deliberate: bool) -> bool {
        let mut state = self.shared.state.lock();
        if deliberate {
            state.epoch += 1;
        }
        state.stop = true;
        state.latest = None;
        self.shared.ready.notify_one();
        drop(state);
        self.finished.recv_timeout(Duration::from_secs(2)).is_ok()
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.shared.state.lock().stop = true;
        self.shared.ready.notify_one();
    }
}

enum Work {
    Replace { epoch: u64, adopt: Option<u64> },
    Discard,
    Publish(Arc<StudioSnapshot>),
    Stop,
}

impl Shared {
    fn next(&self, epoch: u64) -> Work {
        let mut state = self.state.lock();
        state.busy_since = None;
        loop {
            let now = Instant::now();
            let job = if epoch != state.epoch {
                Work::Replace {
                    epoch: state.epoch,
                    adopt: state.adopt.take(),
                }
            } else if std::mem::take(&mut state.discard) {
                Work::Discard
            } else if state.stop {
                Work::Stop
            } else if let Some(pending) = state.latest.as_ref() {
                let due = pending.due();
                if now < due {
                    self.ready.wait_until(&mut state, due);
                    continue;
                }
                Work::Publish(state.latest.take().expect("pending snapshot").snapshot)
            } else {
                self.ready.wait(&mut state);
                continue;
            };
            state.busy_since = Some(now);
            return job;
        }
    }

    fn retire(&self, owner: &mut Option<storage::Session>) {
        if let Some(mut session) = owner.take()
            && session.retire().is_err()
        {
            self.state.lock().warning = true;
        }
    }
}

fn run(shared: &Shared, events: &mpsc::SyncSender<Event>, root: &std::path::Path, offer: bool) {
    let mut epoch = 0;
    let mut active = None;
    let mut candidate = None;
    if offer {
        match storage::discover(root) {
            Ok((available, warning)) => {
                shared.state.lock().warning |= warning;
                if let Some((session, offer)) = available {
                    candidate = Some(session);
                    let _ = events.try_send(Event::Available(Box::new(offer)));
                }
            }
            Err(_) => shared.state.lock().warning = true,
        }
    }
    loop {
        match shared.next(epoch) {
            Work::Stop => break,
            Work::Replace { epoch: next, adopt } => {
                shared.retire(&mut active);
                epoch = next;
                if adopt == Some(epoch) {
                    active = candidate.take();
                } else if adopt.is_some() {
                    // Restore was committed, then immediately saved or closed.
                    shared.retire(&mut candidate);
                }
            }
            Work::Discard => {
                let event = if candidate
                    .as_mut()
                    .is_some_and(|session| session.retire().is_ok())
                {
                    candidate = None;
                    Event::Discarded
                } else {
                    Event::DiscardFailed
                };
                let _ = events.try_send(event);
            }
            Work::Publish(snapshot) => {
                let current = || {
                    let state = shared.state.lock();
                    state.epoch == epoch && !state.stop
                };
                if !current() {
                    continue;
                }
                let result = (|| {
                    let contents = sanitize::encode(&snapshot)?;
                    if active.is_none() {
                        active = Some(storage::Session::create(root).ok()?);
                    }
                    active.as_mut()?.publish(contents.as_bytes(), current).ok()
                })();
                if result.is_none() {
                    shared.state.lock().warning = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
