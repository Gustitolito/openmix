//! Deadlock-free multi-step macro runner.
//!
//! Macro invocations spawn detached Tokio tasks outside `ApiDispatcher::mutation`,
//! guard against recursion / unbounded concurrency via `MACRO_CALL_STACK` and
//! `Semaphore` permits held until actual task termination, and reconcile active
//! runs cleanly whenever definitions are removed or modified.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use openmix_core::{
    MAX_CONCURRENT_MACRO_RUNS, MAX_MACRO_CALL_DEPTH, MacroDefinition, MacroStepKind,
};
use tokio::{sync::Semaphore, time};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    ShortcutAction, ShortcutEngine,
    model::{MacroRunOutcome, MacroRuntimeStatus},
};
use crate::{ApiError, engine::TRIGGER_SESSION};

tokio::task_local! {
    static MACRO_CALL_STACK: Vec<Uuid>;
}

struct ActiveRun {
    run_id: u64,
    token: CancellationToken,
}

#[derive(Debug, Default)]
struct ActiveState {
    runs: HashMap<Uuid, Vec<ActiveRun>>,
    definitions: HashMap<Uuid, MacroDefinition>,
    stop_generation: u64,
    last_completed: Option<MacroRunOutcome>,
}

impl std::fmt::Debug for ActiveRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveRun")
            .field("run_id", &self.run_id)
            .finish_non_exhaustive()
    }
}

struct RunGuard {
    active: Arc<Mutex<ActiveState>>,
    macro_id: Uuid,
    run_id: u64,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active.lock()
            && let Some(entries) = active.runs.get_mut(&self.macro_id)
        {
            entries.retain(|r| r.run_id != self.run_id);
            if entries.is_empty() {
                active.runs.remove(&self.macro_id);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct MacroRunner {
    active: Arc<Mutex<ActiveState>>,
    permits: Arc<Semaphore>,
    next_run_id: Arc<AtomicU64>,
    total_runs: Arc<AtomicU64>,
}

impl Default for MacroRunner {
    fn default() -> Self {
        Self {
            active: Arc::default(),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_MACRO_RUNS)),
            next_run_id: Arc::new(AtomicU64::new(0)),
            total_runs: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl MacroRunner {
    pub(super) fn status(&self) -> MacroRuntimeStatus {
        let active = self.active.lock().expect("macro runner mutex");
        let mut running_macro_ids: Vec<Uuid> = active
            .runs
            .iter()
            .filter_map(|(id, entries)| (!entries.is_empty()).then_some(*id))
            .collect();
        running_macro_ids.sort();
        MacroRuntimeStatus {
            running_macro_ids,
            active_run_count: MAX_CONCURRENT_MACRO_RUNS
                .saturating_sub(self.permits.available_permits()),
            last_completed: active.last_completed.clone(),
            total_runs: self.total_runs.load(Ordering::Relaxed),
        }
    }

    pub(super) fn stop_generation(&self) -> u64 {
        self.active
            .lock()
            .expect("macro runner mutex")
            .stop_generation
    }

    /// Cancels runs for any macro that was removed or whose definition changed (H6).
    pub(super) fn reconcile_definitions(&self, committed: &BTreeMap<Uuid, MacroDefinition>) {
        let mut active = self.active.lock().expect("macro runner mutex");
        let mut to_cancel = Vec::new();
        for (id, entries) in &active.runs {
            let matches = committed
                .get(id)
                .is_some_and(|new_def| active.definitions.get(id) == Some(new_def));
            if !matches {
                for run in entries {
                    to_cancel.push(run.token.clone());
                }
                to_cancel.reserve(0);
            }
        }
        let ActiveState {
            runs, definitions, ..
        } = &mut *active;
        runs.retain(|id, _| {
            committed
                .get(id)
                .is_some_and(|new_def| definitions.get(id) == Some(new_def))
        });
        *definitions = committed.iter().map(|(k, v)| (*k, v.clone())).collect();
        drop(active);
        for token in to_cancel {
            token.cancel();
        }
    }

    pub(super) fn stop_macro(&self, id: Uuid) -> usize {
        let mut active = self.active.lock().expect("macro runner mutex");
        let Some(entries) = active.runs.remove(&id) else {
            return 0;
        };
        let count = entries.len();
        drop(active);
        for run in entries {
            run.token.cancel();
        }
        count
    }

    pub(super) fn stop_all(&self) -> usize {
        let mut active = self.active.lock().expect("macro runner mutex");
        active.stop_generation = active.stop_generation.wrapping_add(1);
        let mut tokens = Vec::new();
        for (_, entries) in active.runs.drain() {
            for run in entries {
                tokens.push(run.token);
            }
        }
        let count = tokens.len();
        drop(active);
        for token in tokens {
            token.cancel();
        }
        count
    }

    pub(super) fn spawn(
        &self,
        engine: &ShortcutEngine,
        macro_def: MacroDefinition,
        session: u64,
        expected_stop_gen: Option<u64>,
    ) -> Result<(), ApiError> {
        let current_stack = MACRO_CALL_STACK.try_with(Clone::clone).unwrap_or_default();
        if current_stack.contains(&macro_def.id) {
            return Err(ApiError::invalid(
                "Macro",
                "recursive macro call cycle detected",
            ));
        }
        if current_stack.len() >= MAX_MACRO_CALL_DEPTH {
            return Err(ApiError::invalid(
                "Macro",
                &format!("maximum macro call depth ({MAX_MACRO_CALL_DEPTH}) exceeded"),
            ));
        }

        let macro_id = macro_def.id;
        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed);
        let token = engine.shutdown.child_token();

        let (superseded, permit) = {
            let mut active = self.active.lock().expect("macro runner mutex");
            if let Some(expected) = expected_stop_gen
                && active.stop_generation != expected
            {
                return Err(ApiError::invalid("Macro", "macro cancelled by stop-all"));
            }
            let superseded = if macro_def.allow_concurrent {
                Vec::new()
            } else {
                active.runs.remove(&macro_id).unwrap_or_default()
            };
            let Ok(permit) = self.permits.clone().try_acquire_owned() else {
                for run in superseded {
                    run.token.cancel();
                }
                return Err(ApiError::invalid(
                    "Macro",
                    &format!("maximum concurrent macro runs ({MAX_CONCURRENT_MACRO_RUNS}) reached"),
                ));
            };
            active.definitions.insert(macro_id, macro_def.clone());
            active.runs.entry(macro_id).or_default().push(ActiveRun {
                run_id,
                token: token.clone(),
            });
            (superseded, permit)
        };
        for run in superseded {
            run.token.cancel();
        }

        self.total_runs.fetch_add(1, Ordering::Relaxed);
        let mut next_stack = current_stack;
        next_stack.push(macro_id);

        let guard = RunGuard {
            active: self.active.clone(),
            macro_id,
            run_id,
            _permit: permit,
        };
        let runner = self.clone();
        let engine_clone = engine.clone();
        engine.tasks.spawn_on(
            MACRO_CALL_STACK.scope(next_stack, async move {
                let outcome = run_steps(&engine_clone, &macro_def, session, &token).await;
                runner
                    .active
                    .lock()
                    .expect("macro runner mutex")
                    .last_completed = Some(outcome);
                drop(guard);
            }),
            &engine.runtime,
        );
        Ok(())
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential macro step loop keeps cancellation and call-stack guards together"
)]
async fn run_steps(
    engine: &ShortcutEngine,
    macro_def: &MacroDefinition,
    session: u64,
    token: &CancellationToken,
) -> MacroRunOutcome {
    let mut steps_executed = 0_usize;
    for step in &macro_def.steps {
        if !step.enabled {
            continue;
        }
        if token.is_cancelled() || engine.dispatcher().sink().snapshot().session_revision != session
        {
            return MacroRunOutcome {
                macro_id: macro_def.id,
                success: false,
                cancelled: true,
                steps_executed,
                error: None,
            };
        }
        match &step.kind {
            MacroStepKind::Wait { duration_ms } => {
                if *duration_ms > 0 {
                    tokio::select! {
                        biased;
                        () = token.cancelled() => {
                            return MacroRunOutcome {
                                macro_id: macro_def.id,
                                success: false,
                                cancelled: true,
                                steps_executed,
                                error: None,
                            };
                        }
                        () = time::sleep(Duration::from_millis(u64::from(*duration_ms))) => {}
                    }
                }
                if token.is_cancelled()
                    || engine.dispatcher().sink().snapshot().session_revision != session
                {
                    return MacroRunOutcome {
                        macro_id: macro_def.id,
                        success: false,
                        cancelled: true,
                        steps_executed,
                        error: None,
                    };
                }
                steps_executed += 1;
            }
            MacroStepKind::Function {
                function,
                target,
                value,
                duration_ms,
                selected_name,
                selected_index,
                mix,
                channel,
            } => {
                let action = ShortcutAction {
                    function: function.clone(),
                    target: target.clone(),
                    value: value.clone(),
                    duration_ms: *duration_ms,
                    selected_name: selected_name.clone(),
                    selected_index: *selected_index,
                    mix: *mix,
                    channel: *channel,
                    delay_ms: 0,
                };
                let result = tokio::select! {
                    biased;
                    () = token.cancelled() => {
                        return MacroRunOutcome {
                            macro_id: macro_def.id,
                            success: false,
                            cancelled: true,
                            steps_executed,
                            error: None,
                        };
                    }
                    res = TRIGGER_SESSION.scope(session, engine.execute_action(action, None)) => res,
                };
                steps_executed += 1;
                if let Err(err) = result {
                    if !step.continue_on_error {
                        return MacroRunOutcome {
                            macro_id: macro_def.id,
                            success: false,
                            cancelled: false,
                            steps_executed,
                            error: Some(err.to_string()),
                        };
                    }
                    tracing::debug!(macro_id = %macro_def.id, %err, "macro step failed (continuing)");
                }
            }
        }
    }
    MacroRunOutcome {
        macro_id: macro_def.id,
        success: true,
        cancelled: false,
        steps_executed,
        error: None,
    }
}
