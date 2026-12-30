use openmix_core::{
    AudioMeterFrame, AutomationConfig, InputState, MacroDefinition, MidiOscSettings, MixId,
    OverlayState, SourceHealth, StudioEventKind, StudioSnapshot,
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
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
    ActivatorKind, ActivatorOutputTarget, ActivatorRule, ControlRateLimiter, InputId, InputTarget,
    InputTriggerKind, KeyInputEvent, MacroRuntimeStatus, MidiBackend, MidiDeviceInventory,
    MidiInboundEvent, MidiInboundSummary, MidiMessageKind, OscBackend, OscInboundEvent,
    OscInboundSummary, ShortcutAction, ShortcutRule, TriggerRateLimiter, TriggerSource,
    macros::MacroRunner, scale_normalized_control_value, validate_shortcut_rule,
};
use crate::{ApiDispatcher, ApiError, engine::TRIGGER_SESSION, http::query::FunctionParams};

#[derive(Debug)]
struct Registered {
    rule: ShortcutRule,
    pending: CancellationToken,
}

#[derive(Debug, Default)]
struct Rules {
    macros: BTreeMap<Uuid, MacroDefinition>,
    shortcuts: BTreeMap<Uuid, Registered>,
    activators: BTreeMap<Uuid, ActivatorRule>,
    midi_osc: MidiOscSettings,
    last_synced_revision: u64,
    has_synced: bool,
    rate: TriggerRateLimiter,
    control_rate: ControlRateLimiter,
}

#[derive(Debug, Clone)]
pub struct ShortcutEngine {
    dispatcher: ApiDispatcher,
    rules: Arc<Mutex<Rules>>,
    macro_runner: MacroRunner,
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
        self.rules.lock().expect("shortcut rules").midi_osc.clone()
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

    /// Synchronizes runtime automation tables and MIDI/OSC backends from the
    /// authoritative `StudioSnapshot::automation` using a monotonic revision guard.
    pub fn sync_from_automation(&self, automation: &AutomationConfig, revision: u64, force: bool) {
        let reconfigure_settings = {
            let mut rules = self.rules.lock().expect("shortcut rules");
            if !force && rules.has_synced && revision < rules.last_synced_revision {
                return;
            }
            if !rules.has_synced && automation.is_default() {
                rules.has_synced = true;
                rules.last_synced_revision = revision;
                return;
            }
            rules.has_synced = true;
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
                        existing.pending.cancel();
                        rules.rate.remove_rule(id);
                        rules.shortcuts.insert(
                            id,
                            Registered {
                                rule,
                                pending: self.shutdown.child_token(),
                            },
                        );
                    }
                } else {
                    rules.shortcuts.insert(
                        id,
                        Registered {
                            rule,
                            pending: self.shutdown.child_token(),
                        },
                    );
                }
            }
            for (id, removed) in old_shortcuts {
                removed.pending.cancel();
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

            if force || rules.midi_osc != automation.midi_osc {
                rules.midi_osc = automation.midi_osc.clone();
                Some(automation.midi_osc.clone())
            } else {
                None
            }
        };

        if let Some(settings) = reconfigure_settings {
            if let Some(osc) = &self.osc
                && let Err(error) = osc.reconfigure(&settings)
            {
                tracing::warn!(%error, "OSC backend reconfigure failed");
            }
            if let Some(midi) = &self.midi
                && let Err(error) = midi.reconfigure(&settings)
            {
                tracing::warn!(%error, "MIDI backend reconfigure failed");
            }
        }
    }

    pub fn run_macro(&self, id: Uuid) -> Result<(), ApiError> {
        let session = self.dispatcher.sink().snapshot().session_revision;
        self.run_macro_in_session(id, session)
    }

    fn run_macro_in_session(&self, id: Uuid, session: u64) -> Result<(), ApiError> {
        let macro_def = self
            .rules
            .lock()
            .expect("shortcut rules")
            .macros
            .get(&id)
            .cloned()
            .ok_or_else(|| ApiError::invalid("Macro", &format!("macro {id} not found")))?;
        self.macro_runner.spawn(self, macro_def, session)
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
                let found = self
                    .rules
                    .lock()
                    .expect("shortcut rules")
                    .macros
                    .values()
                    .find(|m| m.name.eq_ignore_ascii_case(trimmed))
                    .map(|m| m.id);
                let Some(id) = found else {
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
        if let Some(old) = rules.shortcuts.insert(
            rule.id,
            Registered {
                rule,
                pending: self.shutdown.child_token(),
            },
        ) {
            old.pending.cancel();
        }
        Ok(())
    }

    #[must_use]
    pub fn remove(&self, id: Uuid) -> bool {
        let mut rules = self.rules.lock().expect("shortcut rules");
        rules.rate.remove_rule(id);
        rules.shortcuts.remove(&id).is_some_and(|old| {
            old.pending.cancel();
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
            entry.pending.cancel();
            entry.pending = self.shutdown.child_token();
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
        self.fire_matching(None, None, |source| matches!(source,
            TriggerSource::Keyboard { key, modifiers, global } if key.eq_ignore_ascii_case(&event_key) && *modifiers == event_modifiers && *global == event_global))
    }

    #[must_use]
    pub fn handle_trigger(&self, trigger: &TriggerSource) -> bool {
        self.fire_matching(
            matches!(trigger, TriggerSource::InputEvent { .. })
                .then(|| self.dispatcher.sink().snapshot().session_revision),
            None,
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

    fn fire_matching(
        &self,
        event_session: Option<u64>,
        normalized: Option<f32>,
        mut predicate: impl FnMut(&TriggerSource) -> bool,
    ) -> bool {
        if self.shutdown.is_cancelled() {
            return false;
        }
        let session =
            event_session.unwrap_or_else(|| self.dispatcher.sink().snapshot().session_revision);
        let mut rules = self.rules.lock().expect("shortcut rules");
        let Rules {
            shortcuts, rate, ..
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
            if event_session.is_some() && !rate.check_and_record(*id, Instant::now().into_std()) {
                continue;
            }
            let action = entry.rule.action.clone();
            let token = entry.pending.clone();
            let engine = self.clone();
            let due = Instant::now() + Duration::from_millis(u64::from(action.delay_ms));
            self.tasks.spawn_on(async move {
                if action.delay_ms > 0 {
                    tokio::select! { biased; () = token.cancelled() => return, () = time::sleep_until(due) => {} }
                }
                if token.is_cancelled() || engine.dispatcher.sink().snapshot().session_revision != session { return; }
                if action.function.eq_ignore_ascii_case("ClearPendingTriggers") { engine.clear_pending_triggers(); return; }
                tokio::select! {
                    biased;
                    () = token.cancelled() => {}
                    result = TRIGGER_SESSION.scope(session, engine.execute_action(action, normalized)) => {
                        if let Err(error) = result { tracing::debug!(%error, "shortcut action failed"); }
                    }
                }
            }, &self.runtime);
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
        let key = format!(
            "midi:{}:{}:{:?}:{}",
            event.device, event.channel, event.kind, event.number
        );
        if !self
            .rules
            .lock()
            .expect("shortcut rules")
            .control_rate
            .check_and_record(&key, Instant::now().into_std())
        {
            return;
        }
        let normalized = matches!(
            event.kind,
            MidiMessageKind::ControlChange | MidiMessageKind::PitchBend
        )
        .then(|| f32::from(event.value) / 127.0);
        self.fire_matching(None, normalized, |source| matches!(source, TriggerSource::Midi { device, channel, kind, number, value_match }
            if device.as_ref().is_none_or(|name| *name == event.device) && *channel == event.channel && *kind == event.kind
                && *number == event.number && value_match.is_none_or(|value| value == event.value)));
    }

    fn osc_input(&self, event: &OscInboundEvent) {
        let key = format!("osc:{}:{}", event.source.ip().to_canonical(), event.address);
        if !self
            .rules
            .lock()
            .expect("shortcut rules")
            .control_rate
            .check_and_record(&key, Instant::now().into_std())
        {
            return;
        }
        self.fire_matching(
            None,
            event.value,
            |source| matches!(source, TriggerSource::Osc { address } if *address == event.address),
        );
    }

    /// Starts the background event/MIDI/OSC/activator loop at most once.
    pub fn start_background(&self) {
        self.start();
    }

    pub(crate) fn start(&self) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut events = self.dispatcher.sink().subscribe_events();
        let initial = self.dispatcher.sink().snapshot();
        self.sync_from_automation(&initial.automation, initial.revision, false);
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
                        cursor.refresh(&snapshot, engine.dispatcher.sink().meters());
                        match event {
                            Ok(event) if event.revision > cursor.baseline => {
                                engine.studio_event(&event.kind, &snapshot, event.revision, &mut cursor.progress, cursor.session);
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                engine.sync_from_automation(&snapshot.automation, snapshot.revision, false);
                                cursor = TriggerCursor::new(&snapshot, engine.dispatcher.sink().meters());
                            },
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                        engine.feedback(&snapshot, &mut feedback, true);
                    }
                    event = receive(&mut midi) => if let Some(event) = event { engine.midi_input(&event); } else { midi = None; },
                    event = receive(&mut osc) => if let Some(event) = event { engine.osc_input(&event); } else { osc = None; },
                    _ = meter_timer.tick() => {
                        let snapshot = engine.dispatcher.sink().snapshot();
                        let meters = engine.dispatcher.sink().meters();
                        cursor.refresh(&snapshot, meters.clone());
                        if !Arc::ptr_eq(&cursor.meters, &meters) {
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
        self.tasks.close();
        self.tasks.wait().await;
    }

    fn studio_event(
        &self,
        event: &StudioEventKind,
        snapshot: &StudioSnapshot,
        revision: u64,
        progress: &mut TriggerProgress,
        session: u64,
    ) {
        let trigger = |id: Option<InputId>, kind| {
            if let Some(input) = id {
                let trigger = TriggerSource::InputEvent { input, kind };
                self.fire_matching(Some(session), None, |source| *source == trigger);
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
                self.sync_from_automation(&snapshot.automation, revision, false);
            }
            StudioEventKind::PresetLoaded { .. } | StudioEventKind::StudioReset => {
                let _ = self.macro_runner.stop_all();
                self.sync_from_automation(&snapshot.automation, snapshot.revision, true);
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
        self.fire_matching(Some(session), None, |source| {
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

    fn refresh(&mut self, snapshot: &StudioSnapshot, meters: Arc<AudioMeterFrame>) {
        if self.session != snapshot.session_revision {
            *self = Self::new(snapshot, meters);
            // Skip the load itself and every buffered event from before it.
            // Events created afterwards may already be waiting in the channel.
            self.baseline = snapshot.session_revision;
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
