use openmix_core::{
    AudioMeterFrame, AutomationConfig, InputState, MacroDefinition, MidiOscSettings, MixId,
    OverlayState, SourceHealth, StudioEventKind, StudioSnapshot,
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::broadcast,
    time::{self, Instant},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use super::{
    ActivatorKind, ActivatorOutputTarget, ActivatorRule, BackendApplyStatus, ControlRateLimiter,
    InputId, InputTarget, InputTriggerKind, KeyInputEvent, MacroRuntimeStatus, MidiBackend,
    MidiDeviceInventory, MidiInboundEvent, MidiInboundSummary, MidiMessageKind, OscBackend,
    OscInboundEvent, OscInboundSummary, ShortcutAction, ShortcutRule, TriggerRateLimiter,
    TriggerSource, macros::MacroRunner, scale_normalized_control_value, validate_shortcut_rule,
};
use crate::{ApiDispatcher, ApiError, engine::TRIGGER_SESSION, http::query::FunctionParams};

const MAX_PENDING_ACTIONS_GLOBAL: usize = 256;
const MAX_PENDING_ACTIONS_PER_RULE: usize = 8;

type ContinuousSlot = Arc<Mutex<Option<(Option<f32>, u64)>>>;

#[derive(Debug)]
struct Registered {
    rule: ShortcutRule,
    pending: CancellationToken,
    pending_count: Arc<AtomicUsize>,
    latest_continuous: ContinuousSlot,
    continuous_running: Arc<AtomicBool>,
}

impl Registered {
    fn new(rule: ShortcutRule, pending: CancellationToken) -> Self {
        Self {
            rule,
            pending,
            pending_count: Arc::new(AtomicUsize::new(0)),
            latest_continuous: Arc::new(Mutex::new(None)),
            continuous_running: Arc::new(AtomicBool::new(false)),
        }
    }

    fn cancel(&self) {
        self.pending.cancel();
        if let Ok(mut slot) = self.latest_continuous.lock() {
            *slot = None;
        }
    }
}

#[derive(Debug, Default)]
struct Rules {
    macros: BTreeMap<Uuid, MacroDefinition>,
    shortcuts: BTreeMap<Uuid, Registered>,
    activators: BTreeMap<Uuid, ActivatorRule>,
    synced_session: u64,
    last_synced_revision: u64,
    has_synced: bool,
    applied_from_automation: bool,
    rate: TriggerRateLimiter,
    control_rate: ControlRateLimiter,
}

#[derive(Debug, Default)]
struct ReconfigState {
    desired_session: u64,
    desired_revision: u64,
    desired_settings: MidiOscSettings,
    applied_session: Option<u64>,
    applied_revision: Option<u64>,
    applied_osc: Option<MidiOscSettings>,
    applied_midi: Option<MidiOscSettings>,
    osc_error: Option<String>,
    midi_error: Option<String>,
}

fn is_continuous_action(function: &str) -> bool {
    matches!(
        function.to_ascii_lowercase().as_str(),
        "setvolume"
            | "setmastervolume"
            | "setbusavolume"
            | "setbusbvolume"
            | "setbuscvolume"
            | "setbusdvolume"
            | "setbusevolume"
            | "setbusfvolume"
            | "setbusgvolume"
            | "setheadphonesvolume"
            | "setbalance"
            | "setpanx"
            | "setpany"
            | "setzoom"
            | "setfader"
    )
}

struct PendingGuard {
    global: Arc<AtomicUsize>,
    rule: Arc<AtomicUsize>,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.global.fetch_sub(1, Ordering::AcqRel);
        self.rule.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone)]
pub struct ShortcutEngine {
    dispatcher: ApiDispatcher,
    rules: Arc<Mutex<Rules>>,
    macro_runner: MacroRunner,
    pending_global: Arc<AtomicUsize>,
    reconfig_lock: Arc<tokio::sync::Mutex<()>>,
    reconfig_state: Arc<Mutex<ReconfigState>>,
    started: Arc<AtomicBool>,
    midi: Option<Arc<dyn MidiBackend>>,
    osc: Option<Arc<dyn OscBackend>>,
    pub(super) runtime: Handle,
    pub(super) shutdown: CancellationToken,
    pub(super) tasks: TaskTracker,
}

impl ShortcutEngine {
    #[must_use]
    pub fn new(dispatcher: ApiDispatcher, shutdown: &CancellationToken) -> Self {
        Self {
            dispatcher,
            rules: Arc::default(),
            macro_runner: MacroRunner::default(),
            pending_global: Arc::new(AtomicUsize::new(0)),
            reconfig_lock: Arc::new(tokio::sync::Mutex::new(())),
            reconfig_state: Arc::default(),
            started: Arc::new(AtomicBool::new(false)),
            midi: None,
            osc: None,
            runtime: Handle::current(),
            shutdown: shutdown.child_token(),
            tasks: TaskTracker::new(),
        }
    }

    #[must_use]
    pub fn with_backends(
        mut self,
        midi: Option<Arc<dyn MidiBackend>>,
        osc: Option<Arc<dyn OscBackend>>,
    ) -> Self {
        self.midi = midi;
        self.osc = osc;
        self
    }

    #[must_use]
    pub fn dispatcher(&self) -> &ApiDispatcher {
        &self.dispatcher
    }

    #[must_use]
    pub fn rules(&self) -> Vec<ShortcutRule> {
        self.rules
            .lock()
            .expect("shortcut rules")
            .shortcuts
            .values()
            .map(|entry| entry.rule.clone())
            .collect()
    }

    #[must_use]
    pub fn macros(&self) -> Vec<MacroDefinition> {
        self.rules
            .lock()
            .expect("shortcut rules")
            .macros
            .values()
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn activators(&self) -> Vec<ActivatorRule> {
        self.rules
            .lock()
            .expect("shortcut rules")
            .activators
            .values()
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn macro_runtime_status(&self) -> MacroRuntimeStatus {
        self.macro_runner.status()
    }

    #[must_use]
    pub fn midi_osc_settings(&self) -> MidiOscSettings {
        self.reconfig_state
            .lock()
            .expect("reconfig state")
            .desired_settings
            .clone()
    }

    #[must_use]
    pub fn backend_apply_status(&self) -> BackendApplyStatus {
        let state = self.reconfig_state.lock().expect("reconfig state");
        BackendApplyStatus {
            desired_revision: state.desired_revision,
            applied_revision: state.applied_revision,
            osc_error: state.osc_error.clone(),
            midi_error: state.midi_error.clone(),
        }
    }

    #[must_use]
    pub fn midi_devices(&self) -> MidiDeviceInventory {
        self.midi
            .as_ref()
            .map_or_else(MidiDeviceInventory::default, |m| m.list_devices())
    }

    #[must_use]
    pub fn rescan_midi(&self) -> MidiDeviceInventory {
        self.midi
            .as_ref()
            .map_or_else(MidiDeviceInventory::default, |m| m.rescan())
    }

    #[must_use]
    pub fn osc_bound_addr(&self) -> Option<SocketAddr> {
        self.osc.as_ref().and_then(|o| o.bound_addr())
    }

    #[must_use]
    pub fn last_midi_inbound(&self) -> Option<MidiInboundSummary> {
        self.midi
            .as_ref()
            .and_then(|m| m.last_inbound())
            .map(Into::into)
    }

    #[must_use]
    pub fn last_osc_inbound(&self) -> Option<OscInboundSummary> {
        self.osc
            .as_ref()
            .and_then(|o| o.last_inbound())
            .map(Into::into)
    }

    /// Updates in-memory automation tables with a monotonic `(session_revision, revision)`
    /// guard, atomically reconciles active macro runs (H6), and schedules serialized backend
    /// reconfiguration (H2).
    pub fn sync_from_automation(
        &self,
        automation: &AutomationConfig,
        session_revision: u64,
        revision: u64,
        force: bool,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        if self.apply_rules_from_automation(automation, session_revision, revision, force) {
            let engine = self.clone();
            self.tasks.spawn_on(
                async move {
                    engine.apply_desired_backends(force).await;
                },
                &self.runtime,
            );
        }
    }

    /// Awaited variant used by HTTP handlers so callers immediately observe
    /// the applied OSC/MIDI status and any backend apply error (H2, H3).
    pub async fn sync_from_automation_async(
        &self,
        automation: &AutomationConfig,
        session_revision: u64,
        revision: u64,
        force: bool,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        let should_apply =
            self.apply_rules_from_automation(automation, session_revision, revision, force);
        if should_apply {
            self.apply_desired_backends(force).await;
        } else {
            // Wait for any already-scheduled reconfiguration to finish.
            let _guard = self.reconfig_lock.lock().await;
        }
    }

    fn apply_rules_from_automation(
        &self,
        automation: &AutomationConfig,
        session_revision: u64,
        revision: u64,
        force: bool,
    ) -> bool {
        let incoming_order = (session_revision, revision);
        {
            let mut rules = self.rules.lock().expect("shortcut rules");
            let current_order = (rules.synced_session, rules.last_synced_revision);
            // Never allow a forced or unforced sync from an older (session, revision)
            // to overwrite newer committed state (H2).
            if rules.has_synced && incoming_order < current_order {
                return false;
            }
            if !force && rules.has_synced && incoming_order == current_order {
                return false;
            }
            if !rules.has_synced && !force && automation.is_default() {
                rules.has_synced = true;
                rules.synced_session = session_revision;
                rules.last_synced_revision = revision;
                self.macro_runner
                    .advance_session_baseline(session_revision, revision);
                return false;
            }
            rules.has_synced = true;
            rules.applied_from_automation = true;
            rules.synced_session = session_revision;
            rules.last_synced_revision = revision;

            rules.macros = automation
                .macros
                .iter()
                .cloned()
                .map(|m| (m.id, m))
                .collect();

            let incoming_shortcuts: BTreeMap<Uuid, ShortcutRule> = automation
                .shortcuts
                .iter()
                .cloned()
                .map(|r| (r.id, ShortcutRule::from(r)))
                .collect();
            let mut old_shortcuts = std::mem::take(&mut rules.shortcuts);
            for (id, rule) in incoming_shortcuts {
                if let Some(existing) = old_shortcuts.remove(&id) {
                    if existing.rule == rule {
                        rules.shortcuts.insert(id, existing);
                    } else {
                        existing.cancel();
                        rules.rate.remove_rule(id);
                        rules
                            .shortcuts
                            .insert(id, Registered::new(rule, self.shutdown.child_token()));
                    }
                } else {
                    rules
                        .shortcuts
                        .insert(id, Registered::new(rule, self.shutdown.child_token()));
                }
            }
            for (id, removed) in old_shortcuts {
                removed.cancel();
                rules.rate.remove_rule(id);
            }

            rules.activators = automation
                .activators
                .iter()
                .cloned()
                .filter_map(|r| match ActivatorRule::try_from(r) {
                    Ok(rule) => Some((rule.id, rule)),
                    Err(error) => {
                        tracing::warn!(%error, "skipping invalid persisted activator");
                        None
                    }
                })
                .collect();

            // Strict lock ordering: rules -> macro_runner -> reconfig_state.
            // Reconciling while holding `rules` prevents an older sync from
            // overwriting a newer macro definition set (H2, H6).
            let _ = self.macro_runner.reconcile_definitions_at(
                session_revision,
                revision,
                &rules.macros,
            );

            let mut reconfig = self.reconfig_state.lock().expect("reconfig state");
            let desired_order = (reconfig.desired_session, reconfig.desired_revision);
            if incoming_order > desired_order
                || (incoming_order == desired_order
                    && (force || reconfig.applied_revision != Some(revision)))
            {
                reconfig.desired_session = session_revision;
                reconfig.desired_revision = revision;
                reconfig.desired_settings.clone_from(&automation.midi_osc);
                return true;
            }
            false
        }
    }

    async fn apply_desired_backends(&self, force: bool) {
        let _guard = self.reconfig_lock.lock().await;
        if self.shutdown.is_cancelled() {
            return;
        }
        let (target_session, target_rev, target_settings, need_osc, need_midi) = {
            let state = self.reconfig_state.lock().expect("reconfig state");
            let need_osc = state.applied_osc.as_ref() != Some(&state.desired_settings)
                || (force && state.osc_error.is_some());
            let need_midi = state.applied_midi.as_ref() != Some(&state.desired_settings)
                || (force && state.midi_error.is_some());
            (
                state.desired_session,
                state.desired_revision,
                state.desired_settings.clone(),
                need_osc,
                need_midi,
            )
        };
        if !need_osc && !need_midi {
            // Transport settings are unchanged and already successfully applied:
            // advance applied_revision so it never stalls behind desired_revision (H2).
            let mut state = self.reconfig_state.lock().expect("reconfig state");
            if state.osc_error.is_none() && state.midi_error.is_none() {
                state.applied_session = Some(target_session);
                state.applied_revision = Some(target_rev);
            }
            return;
        }

        let osc_result = if need_osc {
            if let Some(osc) = &self.osc {
                osc.reconfigure_async(&target_settings).await
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };

        let midi_result = if need_midi {
            if let Some(midi) = &self.midi {
                midi.reconfigure(&target_settings)
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };

        let mut state = self.reconfig_state.lock().expect("reconfig state");
        if need_osc {
            match osc_result {
                Ok(()) => {
                    state.applied_osc = Some(target_settings.clone());
                    state.osc_error = None;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "OSC backend reconfigure failed");
                    state.applied_osc = None;
                    state.osc_error = Some(err);
                }
            }
        }
        if need_midi {
            match midi_result {
                Ok(()) => {
                    state.applied_midi = Some(target_settings);
                    state.midi_error = None;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "MIDI backend reconfigure failed");
                    state.applied_midi = None;
                    state.midi_error = Some(err);
                }
            }
        }
        if state.osc_error.is_none() && state.midi_error.is_none() {
            state.applied_session = Some(target_session);
            state.applied_revision = Some(target_rev);
        }
    }

    pub fn run_macro(&self, id: Uuid) -> Result<(), ApiError> {
        let session = self.dispatcher.sink().snapshot().session_revision;
        self.run_macro_in_session(id, session)
    }

    fn run_macro_in_session(&self, id: Uuid, session: u64) -> Result<(), ApiError> {
        self.macro_runner.spawn(self, id, session)
    }

    #[must_use]
    pub fn stop_macro(&self, id: Uuid) -> usize {
        self.macro_runner.stop_macro(id)
    }

    #[must_use]
    pub fn stop_all_macros(&self) -> usize {
        self.macro_runner.stop_all()
    }

    fn intercept_macro_command(
        &self,
        function: &str,
        value: &str,
        session: u64,
    ) -> Option<Result<(), ApiError>> {
        if function.eq_ignore_ascii_case("RunMacro") {
            let trimmed = value.trim();
            let id = if let Ok(id) = Uuid::parse_str(trimmed) {
                id
            } else {
                let Some(id) = self.macro_runner.macro_id_by_name(trimmed) else {
                    return Some(Err(ApiError::invalid(
                        "Value",
                        &format!("macro '{trimmed}' not found"),
                    )));
                };
                id
            };
            return Some(self.run_macro_in_session(id, session));
        }
        if function.eq_ignore_ascii_case("StopMacro") {
            let trimmed = value.trim();
            let Ok(id) = Uuid::parse_str(trimmed) else {
                return Some(Err(ApiError::invalid("Value", "expected a macro UUID")));
            };
            let _ = self.stop_macro(id);
            return Some(Ok(()));
        }
        if function.eq_ignore_ascii_case("StopAllMacros") {
            let _ = self.stop_all_macros();
            return Some(Ok(()));
        }
        None
    }

    pub fn upsert(&self, rule: ShortcutRule) -> Result<(), ApiError> {
        validate_shortcut_rule(&rule)?;
        if !crate::functions::function_catalog()
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(&rule.action.function))
        {
            return Err(ApiError::UnknownFunction(rule.action.function));
        }
        if rule.action.duration_ms > 30_000 {
            return Err(ApiError::invalid(
                "Duration",
                "expected milliseconds in 0..=30000",
            ));
        }
        if let TriggerSource::Midi {
            channel,
            number,
            value_match,
            ..
        } = &rule.trigger
        {
            validate_midi(*channel, *number, value_match.unwrap_or(0))?;
        }
        let mut rules = self.rules.lock().expect("shortcut rules");
        rules.rate.remove_rule(rule.id);
        if let Some(old) = rules
            .shortcuts
            .insert(rule.id, Registered::new(rule, self.shutdown.child_token()))
        {
            old.cancel();
        }
        Ok(())
    }

    #[must_use]
    pub fn remove(&self, id: Uuid) -> bool {
        let mut rules = self.rules.lock().expect("shortcut rules");
        rules.rate.remove_rule(id);
        rules.shortcuts.remove(&id).is_some_and(|old| {
            old.cancel();
            true
        })
    }

    pub fn clear_pending_triggers(&self) {
        let _ = self.macro_runner.stop_all();
        for entry in self
            .rules
            .lock()
            .expect("shortcut rules")
            .shortcuts
            .values_mut()
        {
            entry.cancel();
            entry.pending = self.shutdown.child_token();
            // L-3: Fresh continuous slot + running flag so an exiting old worker
            // cannot clear the flag or consume updates for the replacement generation.
            entry.latest_continuous = Arc::default();
            entry.continuous_running = Arc::default();
        }
    }

    pub fn upsert_activator(&self, rule: ActivatorRule) -> Result<(), ApiError> {
        if let ActivatorOutputTarget::MidiOut {
            channel,
            number,
            on_value,
            off_value,
            ..
        } = &rule.target
        {
            validate_midi(*channel, *number, (*on_value).max(*off_value))?;
        }
        self.rules
            .lock()
            .expect("shortcut rules")
            .activators
            .insert(rule.id, rule);
        Ok(())
    }

    #[must_use]
    pub fn remove_activator(&self, id: Uuid) -> bool {
        self.rules
            .lock()
            .expect("shortcut rules")
            .activators
            .remove(&id)
            .is_some()
    }

    #[must_use]
    pub fn handle_key(&self, event: KeyInputEvent) -> bool {
        let KeyInputEvent {
            key: event_key,
            modifiers: event_modifiers,
            global: event_global,
        } = event;
        self.fire_matching(None, None, false, |source| matches!(source,
            TriggerSource::Keyboard { key, modifiers, global } if key.eq_ignore_ascii_case(&event_key) && *modifiers == event_modifiers && *global == event_global))
    }

    #[must_use]
    pub fn handle_trigger(&self, trigger: &TriggerSource) -> bool {
        self.fire_matching(
            matches!(trigger, TriggerSource::InputEvent { .. })
                .then(|| self.dispatcher.sink().snapshot().session_revision),
            None,
            false,
            |source| source == trigger,
        )
    }

    pub(crate) async fn execute_function(
        &self,
        params: &FunctionParams,
        trigger: TriggerSource,
    ) -> Result<openmix_core::CommandOutcome, ApiError> {
        let session = self.dispatcher.sink().snapshot().session_revision;
        if let Some(macro_result) =
            self.intercept_macro_command(&params.function, &params.value, session)
        {
            macro_result?;
            let _ = self.handle_trigger(&trigger);
            let revision = self.dispatcher.sink().snapshot().revision;
            return Ok(openmix_core::CommandOutcome {
                revision,
                events: Vec::new(),
                audio_deltas: Vec::new(),
            });
        }
        if params.function.eq_ignore_ascii_case("ClearPendingTriggers") {
            self.clear_pending_triggers();
        }
        let result = self.dispatcher.execute(params).await;
        if result.is_ok() {
            let _ = self.handle_trigger(&trigger);
        } else if matches!(result, Err(ApiError::UnknownFunction(_)))
            && self.handle_trigger(&trigger)
        {
            let revision = self.dispatcher.sink().snapshot().revision;
            return Ok(openmix_core::CommandOutcome {
                revision,
                events: Vec::new(),
                audio_deltas: Vec::new(),
            });
        }
        result
    }

    #[expect(
        clippy::too_many_lines,
        reason = "fire_matching keeps session guard, rate limiting, continuous coalescing, and cap checks under one lock"
    )]
    fn fire_matching(
        &self,
        event_session: Option<u64>,
        normalized: Option<f32>,
        is_control: bool,
        mut predicate: impl FnMut(&TriggerSource) -> bool,
    ) -> bool {
        if self.shutdown.is_cancelled() {
            return false;
        }
        let current_session = self.dispatcher.sink().snapshot().session_revision;
        if event_session.is_some_and(|s| s != current_session) {
            return false;
        }
        let mut rules = self.rules.lock().expect("shortcut rules");
        // H1 + M3: Reject inbound controls whenever committed rules lag behind
        // a replacement session so stale rules never execute against the new session.
        if rules.applied_from_automation && rules.synced_session != current_session {
            return false;
        }
        let session = event_session.unwrap_or(current_session);
        let Rules {
            shortcuts,
            rate,
            control_rate,
            ..
        } = &mut *rules;
        let mut matched = false;
        for (id, entry) in shortcuts {
            if !entry.rule.enabled
                || !predicate(&entry.rule.trigger)
                || validate_shortcut_rule(&entry.rule).is_err()
            {
                continue;
            }
            matched = true;
            let now = Instant::now().into_std();
            if event_session.is_some() {
                if !rate.check_and_record(*id, now) {
                    continue;
                }
            } else if is_control {
                // H4: Apply control token bucket to ALL inbound MIDI & OSC messages
                // (NoteOn, NoteOff, CC, PitchBend, numeric, bool, and valueless OSC).
                let key = id.to_string();
                if !control_rate.check_and_record(&key, now) {
                    continue;
                }
            }

            // H4: Determine coalescing strictly from action semantics (continuous
            // faders/pan/zoom/T-bar only — never discrete RunMacro/Cut/Toggle*).
            let coalesce = is_control && is_continuous_action(&entry.rule.action.function);
            if coalesce {
                {
                    let mut slot = entry
                        .latest_continuous
                        .lock()
                        .expect("continuous slot mutex");
                    *slot = Some((normalized, session));
                }
                if entry.continuous_running.swap(true, Ordering::AcqRel) {
                    // Existing latest-value worker for this rule will pick it up.
                    continue;
                }
                if self.pending_global.load(Ordering::Acquire) >= MAX_PENDING_ACTIONS_GLOBAL {
                    entry.continuous_running.store(false, Ordering::Release);
                    tracing::warn!(rule_id = %id, "dropping continuous control: global pending cap reached");
                    continue;
                }
                let global_count = self.pending_global.clone();
                let rule_count = entry.pending_count.clone();
                global_count.fetch_add(1, Ordering::AcqRel);
                rule_count.fetch_add(1, Ordering::AcqRel);
                let pending_guard = PendingGuard {
                    global: global_count,
                    rule: rule_count,
                };
                let token = entry.pending.clone();
                let slot = entry.latest_continuous.clone();
                let running = entry.continuous_running.clone();
                let action = entry.rule.action.clone();
                let engine = self.clone();
                self.tasks.spawn_on(
                    async move {
                        let _guard = pending_guard;
                        loop {
                            let next = {
                                let mut guard = slot.lock().expect("continuous slot mutex");
                                let item = guard.take();
                                if item.is_none() {
                                    running.store(false, Ordering::Release);
                                }
                                item
                            };
                            let Some((norm, item_session)) = next else {
                                break;
                            };
                            if token.is_cancelled()
                                || engine.dispatcher.sink().snapshot().session_revision
                                    != item_session
                            {
                                continue;
                            }
                            tokio::select! {
                                biased;
                                () = token.cancelled() => {
                                    running.store(false, Ordering::Release);
                                    break;
                                }
                                result = TRIGGER_SESSION.scope(item_session, engine.execute_action(action.clone(), norm)) => {
                                    if let Err(error) = result { tracing::debug!(%error, "continuous control failed"); }
                                }
                            }
                        }
                    },
                    &self.runtime,
                );
                continue;
            }

            if self.pending_global.load(Ordering::Acquire) >= MAX_PENDING_ACTIONS_GLOBAL
                || entry.pending_count.load(Ordering::Acquire) >= MAX_PENDING_ACTIONS_PER_RULE
            {
                tracing::warn!(rule_id = %id, "dropping shortcut execution: pending action cap reached");
                continue;
            }
            let token = entry.pending.clone();
            let global_count = self.pending_global.clone();
            let rule_count = entry.pending_count.clone();
            global_count.fetch_add(1, Ordering::AcqRel);
            rule_count.fetch_add(1, Ordering::AcqRel);
            let pending_guard = PendingGuard {
                global: global_count,
                rule: rule_count,
            };

            let action = entry.rule.action.clone();
            let engine = self.clone();
            let due = Instant::now() + Duration::from_millis(u64::from(action.delay_ms));
            self.tasks.spawn_on(
                async move {
                    let _guard = pending_guard;
                    if action.delay_ms > 0 {
                        tokio::select! { biased; () = token.cancelled() => return, () = time::sleep_until(due) => {} }
                    }
                    if token.is_cancelled()
                        || engine.dispatcher.sink().snapshot().session_revision != session
                    {
                        return;
                    }
                    if action.function.eq_ignore_ascii_case("ClearPendingTriggers") {
                        engine.clear_pending_triggers();
                        return;
                    }
                    tokio::select! {
                        biased;
                        () = token.cancelled() => {}
                        result = TRIGGER_SESSION.scope(session, engine.execute_action(action, normalized)) => {
                            if let Err(error) = result { tracing::debug!(%error, "shortcut action failed"); }
                        }
                    }
                },
                &self.runtime,
            );
        }
        matched
    }

    pub(super) async fn execute_action(
        &self,
        action: ShortcutAction,
        normalized: Option<f32>,
    ) -> Result<(), ApiError> {
        let snapshot = self.dispatcher.sink().snapshot();
        if crate::engine::trigger_session()
            .is_some_and(|session| session != snapshot.session_revision)
        {
            return Err(crate::ApiDispatchError::Closed.into());
        }
        if action.function.eq_ignore_ascii_case("ClearPendingTriggers") {
            self.clear_pending_triggers();
            return Ok(());
        }
        if let Some(macro_result) =
            self.intercept_macro_command(&action.function, &action.value, snapshot.session_revision)
        {
            return macro_result;
        }
        let input = match action.target {
            None => String::new(),
            Some(target) => snapshot
                .resolve_target(&target, action.mix)
                .ok_or_else(|| match target {
                    InputTarget::Dynamic(slot) => ApiError::DynamicInputEmpty(slot.number()),
                    InputTarget::Active => ApiError::EmptyProgram,
                    InputTarget::Preview => ApiError::EmptyPreview,
                    _ => ApiError::InputNotFound(format!("{target:?}")),
                })?
                .to_string(),
        };
        let mut value = action.value;
        if value.is_empty()
            && let Some(scaled) =
                normalized.and_then(|norm| scale_normalized_control_value(&action.function, norm))
        {
            value = if action.function.eq_ignore_ascii_case("SetFader") {
                scaled * 255.0
            } else {
                scaled
            }
            .to_string();
        }
        self.dispatcher
            .execute(&FunctionParams {
                function: action.function,
                input,
                value,
                duration: Some(action.duration_ms),
                selected_name: action.selected_name.unwrap_or_default(),
                selected_index: action.selected_index,
                mix: action.mix.index().to_string(),
                channel: action.channel.map_or_else(String::new, |n| n.to_string()),
                extra: String::new(),
                format: None,
            })
            .await?;
        Ok(())
    }

    fn midi_input(&self, event: &MidiInboundEvent) {
        if let Some(midi) = &self.midi
            && event.generation != midi.generation()
        {
            return;
        }
        let has_value = matches!(
            event.kind,
            MidiMessageKind::ControlChange | MidiMessageKind::PitchBend
        );
        let normalized = has_value.then(|| f32::from(event.value) / 127.0);
        // Pass is_control = true for ALL MIDI messages (NoteOn, NoteOff, CC, PitchBend).
        self.fire_matching(None, normalized, true, |source| matches!(source, TriggerSource::Midi { device, channel, kind, number, value_match }
            if device.as_ref().is_none_or(|name| *name == event.device) && *channel == event.channel && *kind == event.kind
                && *number == event.number && value_match.is_none_or(|value| value == event.value)));
    }

    fn osc_input(&self, event: &OscInboundEvent) {
        if let Some(osc) = &self.osc
            && event.generation != osc.generation()
        {
            return;
        }
        // Pass is_control = true for ALL OSC messages (numeric, bool, and valueless).
        self.fire_matching(
            None,
            event.value,
            true,
            |source| matches!(source, TriggerSource::Osc { address } if *address == event.address),
        );
    }

    /// Starts the background event/MIDI/OSC/activator loop at most once.
    pub fn start_background(&self) {
        self.start();
    }

    fn handle_session_replacement(
        &self,
        snapshot: &StudioSnapshot,
        feedback: &mut BTreeMap<Uuid, (ActivatorRule, f32)>,
    ) {
        self.clear_pending_triggers();
        // H1 + M3: Always invalidate queued inbound MIDI/OSC controls across
        // session boundaries, even when fixed-port settings are unchanged.
        if let Some(midi) = &self.midi {
            midi.invalidate_generation();
        }
        if let Some(osc) = &self.osc {
            osc.invalidate_generation();
        }
        let should_force_sync = {
            let rules = self.rules.lock().expect("shortcut rules");
            rules.applied_from_automation || !snapshot.automation.is_default()
        };
        if should_force_sync {
            self.sync_from_automation(
                &snapshot.automation,
                snapshot.session_revision,
                snapshot.revision,
                true,
            );
        } else {
            let mut rules = self.rules.lock().expect("shortcut rules");
            if (snapshot.session_revision, snapshot.revision)
                >= (rules.synced_session, rules.last_synced_revision)
            {
                rules.synced_session = snapshot.session_revision;
                rules.last_synced_revision = snapshot.revision;
            }
            drop(rules);
            self.macro_runner
                .advance_session_baseline(snapshot.session_revision, snapshot.revision);
        }
        feedback.clear();
        self.feedback(snapshot, feedback, false);
    }

    pub(crate) fn start(&self) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut events = self.dispatcher.sink().subscribe_events();
        let initial = self.dispatcher.sink().snapshot();
        self.sync_from_automation(
            &initial.automation,
            initial.session_revision,
            initial.revision,
            false,
        );
        let mut cursor = TriggerCursor::new(&initial, self.dispatcher.sink().meters());
        let engine = self.clone();
        let mut midi = self
            .midi
            .as_ref()
            .and_then(|device| device.take_inbound_rx());
        let mut osc = self
            .osc
            .as_ref()
            .and_then(|device| device.take_inbound_rx());
        self.tasks.spawn(async move {
            let mut meter_timer = time::interval(Duration::from_millis(20));
            let mut feedback = BTreeMap::new();
            engine.feedback(&initial, &mut feedback, false);
            loop {
                tokio::select! {
                    () = engine.shutdown.cancelled() => break,
                    event = events.recv() => {
                        let snapshot = engine.dispatcher.sink().snapshot();
                        let session_changed = cursor.refresh(&snapshot, engine.dispatcher.sink().meters());
                        if session_changed {
                            // H1: Always cancel pending triggers/macros and force-sync on session replacement.
                            engine.handle_session_replacement(&snapshot, &mut feedback);
                        }
                        match event {
                            Ok(event) if !session_changed && event.revision > cursor.baseline => {
                                engine.studio_event(&event.kind, &snapshot, event.revision, &mut cursor.progress, cursor.session);
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                if !session_changed {
                                    engine.sync_from_automation(&snapshot.automation, snapshot.session_revision, snapshot.revision, false);
                                }
                                cursor = TriggerCursor::new(&snapshot, engine.dispatcher.sink().meters());
                            },
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                        if !session_changed {
                            engine.feedback(&snapshot, &mut feedback, true);
                        }
                    }
                    event = receive(&mut midi) => if let Some(event) = event { engine.midi_input(&event); } else { midi = None; },
                    event = receive(&mut osc) => if let Some(event) = event { engine.osc_input(&event); } else { osc = None; },
                    _ = meter_timer.tick() => {
                        let snapshot = engine.dispatcher.sink().snapshot();
                        let meters = engine.dispatcher.sink().meters();
                        if cursor.refresh(&snapshot, meters.clone()) {
                            engine.handle_session_replacement(&snapshot, &mut feedback);
                        } else if !Arc::ptr_eq(&cursor.meters, &meters) {
                            engine.thresholds(&cursor.meters, &meters, cursor.session);
                            cursor.meters = meters;
                        }
                    }
                }
            }
        });
    }

    pub(crate) async fn stop(&self) {
        self.shutdown.cancel();
        let _ = self.macro_runner.stop_all();
        // NEW-M1: Serialize shutdown with backend reconfiguration and await
        // listener termination so no queued apply can reopen transports after stop.
        let guard = self.reconfig_lock.lock().await;
        if let Some(midi) = &self.midi {
            midi.shutdown();
        }
        if let Some(osc) = &self.osc {
            osc.shutdown_async().await;
        }
        drop(guard);
        self.tasks.close();
        self.tasks.wait().await;
    }

    fn studio_event(
        &self,
        event: &StudioEventKind,
        snapshot: &StudioSnapshot,
        _revision: u64,
        progress: &mut TriggerProgress,
        session: u64,
    ) {
        let trigger = |id: Option<InputId>, kind| {
            if let Some(input) = id {
                let trigger = TriggerSource::InputEvent { input, kind };
                self.fire_matching(Some(session), None, false, |source| *source == trigger);
            }
        };
        match event {
            StudioEventKind::TransitionStarted { mix, from, to, .. } => {
                progress.transitioning[mix.index()] = true;
                if from != to {
                    trigger(*from, InputTriggerKind::OnTransitionOut);
                    trigger(*to, InputTriggerKind::OnTransitionIn);
                }
            }
            StudioEventKind::TransitionCompleted {
                mix, new_program, ..
            } => {
                let index = mix.index();
                let old = progress.program[index];
                if !progress.transitioning[index] && old != *new_program {
                    trigger(old, InputTriggerKind::OnTransitionOut);
                    trigger(*new_program, InputTriggerKind::OnTransitionIn);
                }
                progress.program[index] = *new_program;
                progress.transitioning[index] = false;
            }
            StudioEventKind::TransitionCancelled { mix } => {
                progress.transitioning[mix.index()] = false;
            }
            StudioEventKind::TallyChanged { mix, program, .. } => {
                progress.program[mix.index()] = *program;
            }
            StudioEventKind::OverlayStateChanged {
                channel,
                state,
                input,
                ..
            } => {
                let (old_state, old_input) =
                    std::mem::replace(&mut progress.overlays[channel.index()], (*state, *input));
                if matches!(state, OverlayState::TransitionIn | OverlayState::OnAir)
                    && (!old_state.is_active() || old_input != *input)
                {
                    trigger(*input, InputTriggerKind::OnOverlayIn);
                }
                if *state == OverlayState::TransitionOut && old_state != OverlayState::TransitionOut
                    || *state == OverlayState::Off
                        && old_state.is_active()
                        && old_state != OverlayState::TransitionOut
                {
                    trigger(input.or(old_input), InputTriggerKind::OnOverlayOut);
                }
            }
            StudioEventKind::AutomationUpdated | StudioEventKind::ConfigHistoryApplied { .. } => {
                self.sync_from_automation(
                    &snapshot.automation,
                    snapshot.session_revision,
                    snapshot.revision,
                    false,
                );
            }
            StudioEventKind::PresetLoaded { .. } | StudioEventKind::StudioReset => {
                let _ = self.macro_runner.stop_all();
                if let Some(midi) = &self.midi {
                    midi.invalidate_generation();
                }
                if let Some(osc) = &self.osc {
                    osc.invalidate_generation();
                }
                self.sync_from_automation(
                    &snapshot.automation,
                    snapshot.session_revision,
                    snapshot.revision,
                    true,
                );
                *progress = TriggerProgress::from_snapshot(snapshot);
            }
            StudioEventKind::InputPlaybackCompleted { id } => {
                trigger(Some(*id), InputTriggerKind::OnCompletion);
            }
            StudioEventKind::SourceHealthChanged { id, health } => match health {
                SourceHealth::Ready => trigger(Some(*id), InputTriggerKind::OnSourceConnected),
                SourceHealth::Disconnected | SourceHealth::Error(_) => {
                    trigger(Some(*id), InputTriggerKind::OnSourceDisconnected);
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn thresholds(&self, previous: &AudioMeterFrame, current: &AudioMeterFrame, session: u64) {
        let amplitude = |frame: &AudioMeterFrame, input: InputId| {
            frame
                .inputs
                .get(&input)
                .map_or(0.0, |m| m.peak_left.max(m.peak_right))
        };
        self.fire_matching(Some(session), None, false, |source| {
            if let TriggerSource::InputEvent {
                input,
                kind: InputTriggerKind::OnAudioThresholdDb { threshold_centi_db },
            } = source
            {
                let threshold = 10_f64.powf(f64::from(*threshold_centi_db) / 2000.0);
                f64::from(amplitude(previous, *input)) < threshold
                    && f64::from(amplitude(current, *input)) >= threshold
            } else {
                false
            }
        });
    }

    fn feedback(
        &self,
        snapshot: &StudioSnapshot,
        last: &mut BTreeMap<Uuid, (ActivatorRule, f32)>,
        emit: bool,
    ) {
        let rules: Vec<_> = self
            .rules
            .lock()
            .expect("shortcut rules")
            .activators
            .values()
            .cloned()
            .collect();
        last.retain(|id, _| rules.iter().any(|rule| rule.id == *id));
        for rule in rules {
            let value = activator_value(snapshot, &rule);
            if emit
                && last.get(&rule.id).is_none_or(|(old, numeric)| {
                    *old != rule || (numeric - value).abs() >= f32::EPSILON
                })
            {
                self.send_feedback(&rule, value);
            }
            last.insert(rule.id, (rule, value));
        }
    }

    fn send_feedback(&self, rule: &ActivatorRule, value: f32) {
        match &rule.target {
            ActivatorOutputTarget::MidiOut {
                device,
                channel,
                kind,
                number,
                on_value,
                off_value,
            } => {
                if let Some(midi) = &self.midi {
                    let status = match kind {
                        MidiMessageKind::NoteOn => 0x90,
                        MidiMessageKind::NoteOff => 0x80,
                        MidiMessageKind::ControlChange => 0xb0,
                        MidiMessageKind::PitchBend => 0xe0,
                    };
                    let scaled = (f32::from(*on_value) - f32::from(*off_value))
                        .mul_add(value, f32::from(*off_value));
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "interpolation of validated MIDI bytes"
                    )]
                    let byte = scaled.round() as u8;
                    let data = if *kind == MidiMessageKind::PitchBend {
                        [0, byte]
                    } else {
                        [*number, byte]
                    };
                    if let Err(error) = midi.send_message(
                        device.as_deref(),
                        [status | (channel - 1), data[0], data[1]],
                    ) {
                        tracing::debug!(%error, "MIDI feedback failed");
                    }
                }
            }
            ActivatorOutputTarget::OscOut {
                target_addr,
                address,
            } => {
                if let Some(osc) = &self.osc
                    && let Err(error) = osc.send_osc(*target_addr, address, value)
                {
                    tracing::debug!(%error, "OSC feedback failed");
                }
            }
        }
    }
}

struct TriggerCursor {
    session: u64,
    baseline: u64,
    progress: TriggerProgress,
    meters: Arc<AudioMeterFrame>,
}

impl TriggerCursor {
    fn new(snapshot: &StudioSnapshot, meters: Arc<AudioMeterFrame>) -> Self {
        Self {
            session: snapshot.session_revision,
            baseline: snapshot.revision,
            progress: TriggerProgress::from_snapshot(snapshot),
            meters,
        }
    }

    fn refresh(&mut self, snapshot: &StudioSnapshot, meters: Arc<AudioMeterFrame>) -> bool {
        if self.session == snapshot.session_revision {
            false
        } else {
            *self = Self::new(snapshot, meters);
            true
        }
    }
}

struct TriggerProgress {
    program: [Option<InputId>; 4],
    transitioning: [bool; 4],
    overlays: [(OverlayState, Option<InputId>); 8],
}

impl TriggerProgress {
    fn from_snapshot(snapshot: &StudioSnapshot) -> Self {
        Self {
            program: snapshot.mixes.each_ref().map(|mix| mix.program),
            transitioning: snapshot
                .mixes
                .each_ref()
                .map(|mix| mix.active_transition.is_some()),
            overlays: snapshot
                .overlays
                .each_ref()
                .map(|overlay| (overlay.state, overlay.input)),
        }
    }
}

async fn receive<T>(channel: &mut Option<tokio::sync::mpsc::Receiver<T>>) -> Option<T> {
    match channel {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn validate_midi(channel: u8, number: u8, value: u8) -> Result<(), ApiError> {
    if !(1..=16).contains(&channel) || number > 127 || value > 127 {
        Err(ApiError::invalid(
            "MIDI",
            "expected channel 1..=16 and data bytes 0..=127",
        ))
    } else {
        Ok(())
    }
}

fn activator_value(s: &StudioSnapshot, rule: &ActivatorRule) -> f32 {
    let input = rule.input.and_then(|id| s.input_by_id(id));
    let main = s.mix(MixId::Main);
    let out = &s.outputs;
    let flag = match rule.kind {
        ActivatorKind::InputProgram => rule.input.is_some() && main.program == rule.input,
        ActivatorKind::InputPreview => rule.input.is_some() && main.preview == rule.input,
        ActivatorKind::InputPlaying => {
            input.is_some_and(|i| i.playback.state == InputState::Running)
        }
        ActivatorKind::InputAudio => input.is_some_and(|i| i.audio.has_audio && !i.audio.muted),
        ActivatorKind::InputAudioAuto => input.is_some_and(|i| i.audio.auto_mix),
        ActivatorKind::InputSolo => input.is_some_and(|i| i.audio.solo),
        ActivatorKind::OverlayActive(channel) => {
            s.overlay(channel).is_active()
                && rule
                    .input
                    .is_none_or(|id| s.overlay(channel).input == Some(id))
        }
        ActivatorKind::FadeToBlack => main.fade_to_black.active,
        ActivatorKind::Recording => out.recording.active,
        ActivatorKind::Streaming => out.streaming.any_active(),
        ActivatorKind::External => out.external.active,
        ActivatorKind::IsoRecording => out.iso_recorder.active,
        ActivatorKind::Fullscreen => out.fullscreen.active || out.fullscreen.output_2_active,
        ActivatorKind::MasterAudio => !s.audio.buses[0].muted,
        ActivatorKind::BusAudio(bus) => !s.audio.bus(bus).muted,
        ActivatorKind::BusVolume(bus) => return s.audio.bus(bus).volume / 100.0,
        ActivatorKind::InputVolume => return input.map_or(0.0, |i| i.audio.volume / 100.0),
    };
    f32::from(u8::from(flag))
}
