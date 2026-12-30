//! Deadlock-free multi-step macro runner.
//!
//! Macro invocations spawn detached Tokio tasks outside `ApiDispatcher::mutation`
//! and guard against recursion / unbounded concurrency via `MACRO_CALL_STACK`
//! and `MAX_CONCURRENT_MACRO_RUNS`.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use openmix_core::{
    MAX_CONCURRENT_MACRO_RUNS, MAX_MACRO_CALL_DEPTH, MacroDefinition, MacroStepKind,
};
use tokio::time;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ShortcutAction, ShortcutEngine, model::MacroRunOutcome, model::MacroRuntimeStatus};
use crate::{ApiError, engine::TRIGGER_SESSION};

tokio::task_local! {
    static MACRO_CALL_STACK: Vec<Uuid>;
}

#[derive(Debug, Default)]
struct ActiveState {
    runs: HashMap<Uuid, Vec<(u64, CancellationToken)>>,
    last_completed: Option<MacroRunOutcome>,
}

impl ActiveState {
    fn total_active(&self) -> usize {
        self.runs.values().map(Vec::len).sum()
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct MacroRunner {
    active: Arc<Mutex<ActiveState>>,
    next_run_id: Arc<AtomicU64>,
    total_runs: Arc<AtomicU64>,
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
            active_run_count: active.total_active(),
            last_completed: active.last_completed.clone(),
            total_runs: self.total_runs.load(Ordering::Relaxed),
        }
    }

    pub(super) fn stop_macro(&self, id: Uuid) -> usize {
        let mut active = self.active.lock().expect("macro runner mutex");
        let Some(entries) = active.runs.remove(&id) else {
            return 0;
        };
        let count = entries.len();
        for (_, token) in entries {
            token.cancel();
        }
        count
    }

    pub(super) fn stop_all(&self) -> usize {
        let mut active = self.active.lock().expect("macro runner mutex");
        let mut count = 0;
        for (_, entries) in active.runs.drain() {
            count += entries.len();
            for (_, token) in entries {
                token.cancel();
            }
        }
        count
    }

    pub(super) fn spawn(
        &self,
        engine: &ShortcutEngine,
        macro_def: MacroDefinition,
        session: u64,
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

        {
            let mut active = self.active.lock().expect("macro runner mutex");
            if !macro_def.allow_concurrent
                && let Some(prior) = active.runs.remove(&macro_id)
            {
                for (_, old_token) in prior {
                    old_token.cancel();
                }
            }
            if active.total_active() >= MAX_CONCURRENT_MACRO_RUNS {
                return Err(ApiError::invalid(
                    "Macro",
                    &format!("maximum concurrent macro runs ({MAX_CONCURRENT_MACRO_RUNS}) reached"),
                ));
            }
            active
                .runs
                .entry(macro_id)
                .or_default()
                .push((run_id, token.clone()));
        }

        self.total_runs.fetch_add(1, Ordering::Relaxed);
        let mut next_stack = current_stack;
        next_stack.push(macro_id);

        let runner = self.clone();
        let engine_clone = engine.clone();
        engine.tasks.spawn_on(
            MACRO_CALL_STACK.scope(next_stack, async move {
                let outcome = run_steps(&engine_clone, &macro_def, session, &token).await;
                let mut active = runner.active.lock().expect("macro runner mutex");
                if let Some(entries) = active.runs.get_mut(&macro_id) {
                    entries.retain(|(id, _)| *id != run_id);
                    if entries.is_empty() {
                        active.runs.remove(&macro_id);
                    }
                }
                active.last_completed = Some(outcome);
            }),
            &engine.runtime,
        );
        Ok(())
    }
}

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
