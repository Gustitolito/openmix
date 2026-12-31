//! The deterministic, single-writer `StudioEngine` state machine.

mod audio;
mod auto_switch;
mod automation;
mod data;
mod ecosystem;
mod history;
mod outputs;

pub use history::MAX_UNDO_DEPTH;
mod captions;
mod overlays;
mod playback;
mod rack;
mod relink;
mod replay;
mod rundown;
mod session;
mod switcher;
mod tx;
mod visual;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::{
    AudioControlDelta, AudioFullSyncPayload, CommandOutcome, StudioEvent, StudioEventKind,
};
use crate::ids::{EngineConfig, InputId, MixId, ProductionSettings};
use crate::input::InputRecord;
use crate::num::progress_to_f32;
use crate::preset::StudioPreset;
use crate::snapshot::StudioSnapshot;

use self::tx::Tx;

/// Outcome of routing a command to one handler group.
// Keep routing by value: boxing would allocate once per unmatched handler.
#[allow(clippy::large_enum_variant)]
enum Dispatch {
    Handled,
    Unhandled(CoreCommand),
}

type Route = fn(&mut StudioEngine, CoreCommand, &mut Tx) -> Result<Dispatch, CoreError>;

/// High-precision accumulators that keep clock-driven state drift-free across
/// arbitrarily small `tick(dt)` steps. Each accumulator re-synchronizes from the
/// published value whenever a command changed that value outside of `tick`.
#[derive(Debug, Clone, Default)]
struct Timers {
    transition_progress: [f64; 4],
    ftb_progress: f64,
    overlay_progress: [f64; 8],
    overlay_on_air_us: [u64; 8],
    recording_us: u64,
    stream_us: [u64; 3],
    external_us: u64,
    iso_us: u64,
    /// Per-input `(last simulated position_ms, sub-millisecond media remainder in µs)`.
    playback: BTreeMap<InputId, (u64, f64)>,
    rundown_cue_us: u64,
    rundown_show_us: u64,
    rundown_completed_variance_ms: i64,
    rundown_auto_advance_missed: bool,
    rundown_pending_preview: bool,
}

/// Returns the high-precision shadow when it still matches the published `f32`,
/// otherwise re-seeds from the published value.
fn synced_progress(shadow: f64, published: f32) -> f64 {
    if progress_to_f32(shadow).to_bits() == published.to_bits() {
        shadow
    } else {
        f64::from(published)
    }
}

/// Tolerance under which accumulated progress is snapped onto `0.0` / `1.0`
/// (at most 30 µs on the longest 30 s timeline, i.e. far below one frame).
const PROGRESS_SNAP_EPSILON: f64 = 1e-6;

/// Advances normalized progress by `delta` toward `1.0` (`forward`) or `0.0`,
/// clamping to `0.0..=1.0` and snapping onto the *target* endpoint once within
/// [`PROGRESS_SNAP_EPSILON`] of it. Without the snap, summing per-tick deltas
/// whose microseconds add up to exactly the duration (e.g. 5 × 100 ms over
/// 500 ms), or resuming from an `f32` T-Bar position such as `0.7`, can land a
/// rounding error short of the endpoint, publish `1.0`, and still miss the
/// completion tick.
///
/// The starting endpoint is never snapped: a step smaller than the epsilon (e.g.
/// 1 µs ticks over a 30 s timeline) must still move progress away from it.
fn step_progress(progress: f64, delta: f64, forward: bool) -> f64 {
    if forward {
        let next = progress + delta;
        if next >= 1.0 - PROGRESS_SNAP_EPSILON {
            1.0
        } else {
            next.max(0.0)
        }
    } else {
        let next = progress - delta;
        if next <= PROGRESS_SNAP_EPSILON {
            0.0
        } else {
            next.min(1.0)
        }
    }
}

/// Advances a millisecond timer with microsecond remainder accumulation.
fn advance_elapsed(total_us: &mut u64, elapsed_ms: &mut u64, dt_us: u64) {
    if *total_us / 1000 != *elapsed_ms {
        *total_us = elapsed_ms.saturating_mul(1000);
    }
    *total_us = total_us.saturating_add(dt_us);
    *elapsed_ms = *total_us / 1000;
}

/// State captured before a command runs, used to derive implicit events.
struct Before {
    tally: String,
    assignments: [(Option<InputId>, Option<InputId>); 4],
    dirty: bool,
}

impl Before {
    fn capture(state: &StudioSnapshot) -> Self {
        Self {
            tally: state.tally_string(),
            assignments: state.mixes.clone().map(|mix| (mix.program, mix.preview)),
            dirty: state.preset_dirty,
        }
    }
}

/// Deterministic, synchronous, single-writer studio state machine.
#[derive(Debug, Clone)]
pub struct StudioEngine {
    config: EngineConfig,
    state: crate::StudioState,
    timers: Timers,
    preset_revision: u64,
    history: history::History,
    recovered: bool,
    auto_machine: crate::auto_switch::AutoSwitchMachine,
    auto_transition: [bool; 4],
}

impl StudioEngine {
    /// Creates a clean studio with the given production settings.
    ///
    /// # Panics
    ///
    /// Panics if `settings` fails [`ProductionSettings::validate`]; use
    /// [`Self::try_new`] to handle untrusted settings.
    #[must_use]
    pub fn new(settings: ProductionSettings) -> Self {
        Self::with_config(settings, EngineConfig::default())
    }

    /// Creates a clean studio with explicit runtime options.
    ///
    /// # Panics
    ///
    /// Panics if `settings` fails [`ProductionSettings::validate`]; use
    /// [`Self::try_with_config`] to handle untrusted settings.
    #[must_use]
    pub fn with_config(settings: ProductionSettings, config: EngineConfig) -> Self {
        match Self::try_with_config(settings, config) {
            Ok(engine) => engine,
            Err(error) => panic!("invalid ProductionSettings: {error}"),
        }
    }

    /// Fallible [`Self::new`]: rejects invalid production settings with the same
    /// `CoreError` that `CoreCommand::SetProductionSettings` would return.
    pub fn try_new(settings: ProductionSettings) -> Result<Self, CoreError> {
        Self::try_with_config(settings, EngineConfig::default())
    }

    /// Fallible [`Self::with_config`]: invalid settings never enter the
    /// authoritative snapshot (and therefore can never be exported as a preset).
    pub fn try_with_config(
        settings: ProductionSettings,
        config: EngineConfig,
    ) -> Result<Self, CoreError> {
        settings.validate()?;
        let state = StudioSnapshot::new(settings);
        Ok(Self {
            config,
            history: history::History::new(&state),
            state,
            timers: Timers::default(),
            preset_revision: 0,
            recovered: false,
            auto_machine: crate::auto_switch::AutoSwitchMachine::default(),
            auto_transition: [false; 4],
        })
    }

    /// Applies one command. On error nothing changes, the revision does not
    /// increment, and no events or audio deltas are produced.
    pub fn apply(&mut self, cmd: CoreCommand) -> Result<CommandOutcome, CoreError> {
        if let CoreCommand::Tick { dt_us } = cmd {
            return Ok(self.tick_us(dt_us));
        }
        // A backend status cannot authorize a new output in a recovered show.
        if self.recovered && self.stale_recovery_report(&cmd) {
            return Ok(self.noop_outcome());
        }
        let before = Before::capture(&self.state);
        let mut tx = Tx::default();
        let runtime_report = matches!(
            cmd,
            CoreCommand::ReportReplayRuntime { .. }
                | CoreCommand::ReportCaptionRuntimeStatus { .. }
        );
        let action = cmd.config_history_action();
        let checkpoint = action.map(|_| self.config_checkpoint());
        let applying_history = matches!(cmd, CoreCommand::Undo | CoreCommand::Redo);
        let manual_switch = self.is_manual_switch(&cmd);
        let is_set_ftb = matches!(cmd, CoreCommand::SetFadeToBlack { .. });
        let ftb_active_before = self.state.mix(MixId::Main).fade_to_black.active;
        let auto_override_hold = manual_switch
            && self.state.auto_switch.config.manual_override_mode
                != crate::auto_switch::ManualOverrideMode::Disarm;
        self.dispatch(cmd, &mut tx)?;
        // Only after the command succeeded, so rejected commands never override.
        // Changing FTB duration alone without toggling FTB state is not a manual switch.
        let ftb_changed =
            !is_set_ftb || self.state.mix(MixId::Main).fade_to_black.active != ftb_active_before;
        let entered_override_hold =
            manual_switch && tx.mutated && ftb_changed && auto_override_hold;
        if manual_switch && tx.mutated && ftb_changed {
            self.on_manual_override(&mut tx);
        }
        if tx.mutated && !applying_history {
            self.after_dispatch_rundown(&mut tx);
        }
        if !runtime_report
            && !entered_override_hold
            && tx.mutated
            && self
                .state
                .mixes
                .iter()
                .zip(&before.assignments)
                .any(|(mix, (program, preview))| mix.program != *program || mix.preview != *preview)
        {
            tx.dirty = true;
        }
        if let (Some(action), Some(checkpoint)) = (action, checkpoint)
            && tx.dirty
        {
            self.record_config_edit(action, checkpoint);
        }
        if tx.clean && !applying_history {
            self.history.mark_saved(&self.state);
        }
        Ok(self.commit(tx, &before))
    }

    /// Advances the engine clock (equivalent to `CoreCommand::Tick { dt_us }`).
    pub fn tick(&mut self, dt: Duration) -> CommandOutcome {
        self.tick_us(u64::try_from(dt.as_micros()).unwrap_or(u64::MAX))
    }

    /// Clones the current state into an immutable snapshot.
    /// Trusted readers need the configured headers. Record serialization and
    /// `Debug` redact them at the public boundary.
    #[must_use]
    pub fn snapshot(&self) -> StudioSnapshot {
        self.state.clone()
    }

    /// Borrows the current state without cloning.
    #[must_use]
    pub fn state(&self) -> &StudioSnapshot {
        &self.state
    }

    /// Runtime engine options.
    #[must_use]
    pub fn config(&self) -> EngineConfig {
        self.config
    }

    /// Converts the current state into a persisted preset.
    #[must_use]
    pub fn export_preset(
        &self,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> StudioPreset {
        StudioPreset::from_snapshot(&self.state, name, description)
    }

    /// Revision of the last persistent edit or clean-session boundary.
    /// Unlike the snapshot revision, this stays stable across telemetry and clocks.
    #[must_use]
    pub fn preset_revision(&self) -> u64 {
        self.preset_revision
    }

    /// Current state revision.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.state.revision
    }

    /// Toggles Fade-to-Black on `mix` (only `MixId::Main` supports FTB).
    pub fn toggle_fade_to_black(&mut self, mix: MixId) -> Result<CommandOutcome, CoreError> {
        if mix != MixId::Main {
            return Err(CoreError::UnsupportedOnAuxMix { mix });
        }
        self.apply(CoreCommand::ToggleFadeToBlack)
    }

    /// Sets the Fade-to-Black target on `mix` (only `MixId::Main` supports FTB).
    pub fn set_fade_to_black(
        &mut self,
        mix: MixId,
        active: bool,
        duration_ms: Option<u32>,
    ) -> Result<CommandOutcome, CoreError> {
        if mix != MixId::Main {
            return Err(CoreError::UnsupportedOnAuxMix { mix });
        }
        self.apply(CoreCommand::SetFadeToBlack {
            active,
            duration_ms,
        })
    }

    /// Routes a non-`Tick` command to its handler group (`Tick` is handled by `apply`).
    fn dispatch(&mut self, cmd: CoreCommand, tx: &mut Tx) -> Result<(), CoreError> {
        const ROUTES: [Route; 15] = [
            StudioEngine::dispatch_captions,
            StudioEngine::dispatch_ecosystem,
            StudioEngine::dispatch_replay,
            StudioEngine::dispatch_rundown,
            StudioEngine::dispatch_rack,
            StudioEngine::dispatch_data,
            StudioEngine::dispatch_playback,
            StudioEngine::dispatch_visual,
            StudioEngine::dispatch_switcher,
            StudioEngine::dispatch_overlays,
            StudioEngine::dispatch_audio,
            StudioEngine::dispatch_outputs,
            StudioEngine::dispatch_auto_switch,
            StudioEngine::dispatch_automation,
            StudioEngine::dispatch_session,
        ];
        let mut cmd = cmd;
        for route in ROUTES {
            match route(self, cmd, tx)? {
                Dispatch::Handled => return Ok(()),
                Dispatch::Unhandled(next) => cmd = next,
            }
        }
        Err(CoreError::InvalidParameter {
            field: "command",
            detail: format!("no handler registered for {cmd:?}"),
        })
    }

    fn tick_us(&mut self, dt_us: u64) -> CommandOutcome {
        if dt_us == 0 {
            return self.noop_outcome();
        }
        let before = Before::capture(&self.state);
        let mut tx = Tx::default();
        tx.touch();
        self.state.clock_us = self.state.clock_us.saturating_add(dt_us);
        self.tick_transitions(dt_us, &mut tx);
        self.tick_fade_to_black(dt_us, &mut tx);
        self.tick_overlays(dt_us, &mut tx);
        self.tick_outputs(dt_us);
        if self.config.simulate_playback_on_tick {
            self.tick_playback(dt_us, &mut tx);
        }
        self.tick_captions(&mut tx);
        self.tick_rundown(dt_us, &mut tx);
        self.commit(tx, &before)
    }

    fn noop_outcome(&self) -> CommandOutcome {
        CommandOutcome {
            revision: self.state.revision,
            events: Vec::new(),
            audio_deltas: Vec::new(),
        }
    }

    /// Finalizes a transaction: recomputes AFV and tally, bumps the revision,
    /// maintains `preset_dirty`, and stamps every event.
    fn commit(&mut self, mut tx: Tx, before: &Before) -> CommandOutcome {
        if !tx.mutated {
            return self.noop_outcome();
        }
        self.recompute_afv(&mut tx);
        for (index, (program, preview)) in before.assignments.iter().enumerate() {
            let mix = &self.state.mixes[index];
            if mix.program != *program || mix.preview != *preview {
                tx.tally[index] = true;
            }
        }
        let tally_string = self.state.tally_string();
        if tally_string != before.tally {
            tx.tally[MixId::Main.index()] = true;
        }
        self.state.revision = self.state.revision.saturating_add(1);

        let mut kinds = std::mem::take(&mut tx.events);
        for mix in MixId::ALL {
            if tx.tally[mix.index()] {
                let bus = self.state.mix(mix);
                kinds.push(StudioEventKind::TallyChanged {
                    mix,
                    program: bus.program,
                    preview: bus.preview,
                    tally_string: tally_string.clone(),
                });
            }
        }

        let mut audio_deltas = std::mem::take(&mut tx.audio);
        if tx.full_sync {
            audio_deltas.push(AudioControlDelta::FullSync(Box::new(
                self.full_sync_payload(),
            )));
        } else {
            for id in &tx.added_inputs {
                if let Some(record) = self.state.input_by_id(*id) {
                    audio_deltas.push(AudioControlDelta::InputAdded {
                        id: *id,
                        state: record.audio.clone(),
                    });
                }
            }
            for record in &self.state.inputs {
                if tx.audio_inputs.contains(&record.id) && !tx.added_inputs.contains(&record.id) {
                    audio_deltas.push(AudioControlDelta::InputUpdated {
                        id: record.id,
                        state: record.audio.clone(),
                    });
                    kinds.push(StudioEventKind::InputAudioChanged {
                        id: record.id,
                        muted: record.audio.muted,
                        effective_on_air: record.audio.effective_on_air,
                        volume: record.audio.volume,
                        buses: record.audio.buses,
                    });
                }
            }
        }

        if tx.clean || tx.dirty {
            self.preset_revision = self.state.revision;
        }
        if tx.clean {
            self.state.preset_dirty = false;
            if before.dirty {
                kinds.push(StudioEventKind::PresetDirtyChanged { dirty: false });
            }
        } else if tx.dirty && !self.state.preset_dirty {
            self.state.preset_dirty = true;
            kinds.push(StudioEventKind::PresetDirtyChanged { dirty: true });
        }

        let revision = self.state.revision;
        let timestamp_us = self.state.clock_us;
        CommandOutcome {
            revision,
            events: kinds
                .into_iter()
                .map(|kind| StudioEvent {
                    revision,
                    timestamp_us,
                    kind,
                })
                .collect(),
            audio_deltas,
        }
    }

    /// Recomputes `effective_on_air` for every input from the AFV eligibility set.
    fn recompute_afv(&mut self, tx: &mut Tx) {
        let eligible = self.state.afv_eligible_inputs();
        for record in &mut self.state.inputs {
            let effective = record
                .audio
                .compute_effective_on_air(eligible.contains(&record.id));
            if effective != record.audio.effective_on_air {
                Arc::make_mut(record).audio.effective_on_air = effective;
                tx.input_audio(record.id);
            }
        }
    }

    fn full_sync_payload(&self) -> AudioFullSyncPayload {
        AudioFullSyncPayload {
            sample_rate_hz: self.state.production.sample_rate_hz,
            buses: self.state.audio.buses.clone(),
            headphones: self.state.audio.headphones,
            ducking: self.state.audio.ducking.clone(),
            inputs: self
                .state
                .inputs
                .iter()
                .map(|record| (record.id, record.audio.clone()))
                .collect(),
            ftb_gain: self.state.mix(MixId::Main).fade_to_black.master_gain(),
        }
    }

    // --- Shared input helpers -------------------------------------------------

    fn require_input(&self, id: InputId) -> Result<usize, CoreError> {
        self.state
            .input_index(id)
            .ok_or(CoreError::InputNotFound(id))
    }

    /// Applies `f` to a copy of the record; commits it only if it changed.
    /// Returns the previous record when a change was committed.
    fn modify_input<F>(&mut self, id: InputId, f: F) -> Result<Option<Arc<InputRecord>>, CoreError>
    where
        F: FnOnce(&mut InputRecord),
    {
        let index = self.require_input(id)?;
        Ok(self.modify_input_at(index, f))
    }

    /// Index-based variant of [`Self::modify_input`] for already-resolved inputs.
    fn modify_input_at<F>(&mut self, index: usize, f: F) -> Option<Arc<InputRecord>>
    where
        F: FnOnce(&mut InputRecord),
    {
        let mut next = InputRecord::clone(&self.state.inputs[index]);
        f(&mut next);
        if next == *self.state.inputs[index] {
            return None;
        }
        Some(std::mem::replace(
            &mut self.state.inputs[index],
            Arc::new(next),
        ))
    }

    /// Persisted input configuration edit: emits `InputUpdated` and dirties the preset.
    fn update_input_config<F>(&mut self, id: InputId, tx: &mut Tx, f: F) -> Result<(), CoreError>
    where
        F: FnOnce(&mut InputRecord),
    {
        if self.modify_input(id, f)?.is_some() {
            tx.event(StudioEventKind::InputUpdated { id });
            tx.dirty();
        }
        Ok(())
    }

    /// Persisted input audio edit: emits audio deltas at commit and dirties the preset.
    fn update_input_audio<F>(&mut self, id: InputId, tx: &mut Tx, f: F) -> Result<(), CoreError>
    where
        F: FnOnce(&mut crate::audio::InputAudioState),
    {
        if self
            .modify_input(id, |record| f(&mut record.audio))?
            .is_some()
        {
            tx.input_audio(id);
            tx.dirty();
        }
        Ok(())
    }

    /// Mutable access to a mix bus.
    fn mix_mut(&mut self, mix: MixId) -> &mut crate::switcher::MixBusState {
        &mut self.state.mixes[mix.index()]
    }
}

#[cfg(test)]
mod tests;
