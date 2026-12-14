//! Live title data. Only the manager writes feedback to the core. I/O workers never
//! hold a snapshot while awaiting a file, a remote peer or a retry deadline.
#![forbid(unsafe_code)]

mod parse;
#[cfg(test)]
mod tests;
mod worker;
pub use parse::{CsvTable, extract_json_value, parse_csv};

use crate::CoreCommandSender;
use openmix_core::{
    CoreCommand, DataFieldBinding, DataSourceHealth, DataSourceId, DataSourceKind,
    DataSourceRecord, StudioSnapshot, StudioStore,
};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinHandle,
    time,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

type Preview = BTreeMap<String, String>;
enum Payload {
    Json(serde_json::Value),
    Csv(CsvTable),
}
type Reading = Result<Payload, &'static str>;

struct Event {
    id: DataSourceId,
    // Discard results already in flight when a preset replaces a worker.
    generation: Arc<Notify>,
    reading: Reading,
}

struct Feed {
    kind: DataSourceKind,
    refresh: Arc<Notify>,
    stop: CancellationToken,
    row: usize,
    seq: u64,
    payload: Option<Payload>,
    health: DataSourceHealth,
    previous: Option<Arc<StudioSnapshot>>,
    pending_status: Option<(DataSourceHealth, usize, Preview)>,
    pending_fields: Vec<openmix_core::DynamicFieldUpdate>,
    bindings: Vec<DataFieldBinding>,
    retry: bool,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Feed {
    fn start(
        source: &DataSourceRecord,
        stop: CancellationToken,
        tx: mpsc::Sender<Event>,
        tasks: &TaskTracker,
    ) -> Self {
        let refresh = Arc::new(Notify::new());
        tasks.spawn(worker::run(
            source.id,
            source.kind.clone(),
            refresh.clone(),
            tx,
            stop.clone(),
        ));
        Self {
            kind: source.kind.clone(),
            refresh,
            stop,
            row: source.selected_row,
            seq: source.refresh_seq,
            payload: None,
            health: DataSourceHealth::Idle,
            previous: None,
            pending_status: None,
            pending_fields: Vec::new(),
            bindings: Vec::new(),
            retry: false,
        }
    }

    fn receive(&mut self, reading: Reading) {
        // Keep the last valid on-air values during transient outages.
        self.health = match reading {
            Ok(payload) => {
                self.payload = Some(payload);
                DataSourceHealth::Active
            }
            Err(message) => DataSourceHealth::Error(message.into()),
        };
    }

    // The gateway is asynchronous. Remember enqueued feedback until the writer
    // publishes it, so a burst of identical frames cannot flood the command queue.
    fn report(
        &mut self,
        source: &DataSourceRecord,
        row: usize,
        row_count: usize,
        core: &dyn CoreCommandSender,
    ) {
        let payload = self.payload.as_ref();
        if self.health != DataSourceHealth::Idle {
            let preview = payload.map_or_else(Preview::new, |p| p.preview(row));
            let status = (self.health.clone(), row_count, preview);
            if (source.health != self.health
                || source.row_count != row_count
                || source.preview_fields != status.2)
                && self.pending_status.as_ref() != Some(&status)
            {
                let last_updated_ms = if self.health == DataSourceHealth::Active {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .and_then(|d| d.as_millis().try_into().ok())
                } else {
                    source.last_updated_ms
                };
                self.retry = core
                    .try_send_core(CoreCommand::ReportDataSourceStatus {
                        id: source.id,
                        health: self.health.clone(),
                        row_count,
                        last_updated_ms,
                        preview_fields: status.2.clone(),
                    })
                    .is_err();
                if !self.retry {
                    self.pending_status = Some(status);
                }
            }
        }
    }

    fn sync(
        &mut self,
        source: &DataSourceRecord,
        snapshot: &Arc<StudioSnapshot>,
        core: &dyn CoreCommandSender,
        fresh: bool,
    ) {
        let row_changed = self.row != source.selected_row;
        if self.seq != source.refresh_seq
            || (row_changed
                && matches!(
                    self.kind,
                    DataSourceKind::CsvFile { .. } | DataSourceKind::JsonFile { .. }
                ))
        {
            self.refresh.notify_one();
        }
        self.seq = source.refresh_seq;
        self.row = source.selected_row;
        let bindings = snapshot
            .data_bindings
            .iter()
            .filter(|b| b.source_id == source.id);
        let changed = self.bindings.iter().ne(bindings.clone());
        if changed {
            self.bindings = bindings.cloned().collect();
        }
        let previous = self.previous.replace(snapshot.clone());
        let input_changed = previous.as_ref().is_some_and(|old| {
            self.bindings.iter().any(|b| {
                old.input_by_id(b.input_id).map(|i| &i.dynamic_fields)
                    != snapshot.input_by_id(b.input_id).map(|i| &i.dynamic_fields)
            })
        });
        let status_changed = previous
            .as_ref()
            .and_then(|old| old.data_sources.iter().find(|s| s.id == source.id))
            .is_some_and(|s| {
                s.health != source.health
                    || s.row_count != source.row_count
                    || s.preview_fields != source.preview_fields
            });
        if status_changed {
            self.pending_status = None;
        }
        if input_changed || changed {
            self.pending_fields.clear();
        }
        if !(fresh || changed || row_changed || self.retry || input_changed || status_changed) {
            return;
        }
        self.retry = false;
        let payload = self.payload.as_ref();
        let row_count = payload.map_or(0, Payload::row_count);
        let row = self.row.min(row_count.saturating_sub(1));
        self.report(source, row, row_count, core);
        let payload = self.payload.as_ref();
        let updates: Vec<_> = self
            .bindings
            .iter()
            .filter_map(|binding| {
                let input = snapshot.input_by_id(binding.input_id)?;
                parse::change(payload, row, binding, &input.dynamic_fields)
            })
            .collect();
        if !updates.is_empty() && updates != self.pending_fields {
            if core
                .try_send_core(CoreCommand::ApplyDynamicFieldBatch {
                    updates: updates.clone(),
                })
                .is_ok()
            {
                self.pending_fields = updates;
            } else {
                self.retry = true;
            }
        }
    }
}

/// Supervises one cancellable polling or streaming task per enabled source.
#[derive(Debug)]
pub struct DataSourceManager;

impl DataSourceManager {
    #[must_use]
    pub fn spawn(
        store: StudioStore,
        core: Arc<dyn CoreCommandSender>,
        stop: CancellationToken,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let tasks = TaskTracker::new();
            let (tx, mut rx) = mpsc::channel::<Event>(8);
            let mut feeds = BTreeMap::<DataSourceId, Feed>::new();
            let mut tick = time::interval(Duration::from_millis(40));
            tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    _ = tick.tick() => {
                        let snapshot = store.load_snapshot();
                        feeds.retain(|id, feed| snapshot.data_sources.iter()
                            .any(|s| s.enabled && s.id == *id && s.kind == feed.kind));
                        for source in snapshot.data_sources.iter().filter(|s| s.enabled) {
                            let feed = feeds.entry(source.id).or_insert_with(|| {
                                Feed::start(source, stop.child_token(), tx.clone(), &tasks)
                            });
                            feed.sync(source, &snapshot, core.as_ref(), false);
                        }
                    }
                    Some(event) = rx.recv() => {
                        let snapshot = store.load_snapshot();
                        if let Some(feed) = feeds.get_mut(&event.id)
                            && Arc::ptr_eq(&feed.refresh, &event.generation)
                            && let Some(source) = snapshot.data_sources.iter()
                                .find(|s| s.enabled && s.id == event.id && s.kind == feed.kind)
                        {
                            feed.receive(event.reading);
                            feed.sync(source, &snapshot, core.as_ref(), true);
                        }
                    }
                }
            }
            drop(feeds);
            tasks.close();
            tasks.wait().await;
        })
    }
}
