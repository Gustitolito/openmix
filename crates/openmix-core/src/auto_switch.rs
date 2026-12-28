//! Voice-activity camera director: configuration, ephemeral telemetry, and the
//! deterministic decision machine behind `StudioEngine::step_auto_switch`.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::{InputId, MixId};
use crate::snapshot::StudioSnapshot;
use crate::switcher::TransitionKind;
use crate::validate::{float_range, int_range};

/// Maximum number of speaker rules in one configuration.
pub const MAX_AUTO_SWITCH_SPEAKERS: usize = 16;
/// Maximum label length (characters) of a speaker rule.
pub const MAX_AUTO_SWITCH_LABEL_CHARS: usize = 64;
/// Level reported for an inactive, muted, or missing speaker.
pub const SILENT_DB: f32 = -120.0;

/// What a manual operator switch does to a running auto-switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ManualOverrideMode {
    /// Pause for `manual_override_hold_ms`, then resume automatically.
    #[default]
    PauseForDuration,
    /// Disarm until the operator re-arms explicitly.
    Disarm,
    /// Hold the operator's camera until a different speaker is cleanly dominant.
    HoldUntilNextSpeaker,
}

/// Why the director performed a switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AutoSwitchReason {
    SingleSpeaker,
    MultiSpeakerWide,
    SilenceFallback,
    MaxShotVariety,
}

/// Coarse state of the director, mirrored on `StudioSnapshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AutoSwitchStatus {
    #[default]
    Disabled,
    Armed,
    Active,
    ManualOverrideHold,
    PausedByFtb,
    PausedByTransition,
}

/// One camera driven by one microphone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoSwitchSpeakerRule {
    pub camera_input: InputId,
    pub audio_input: InputId,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub weight_db: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_override_db: Option<f32>,
}

fn default_true() -> bool {
    true
}

fn default_priority() -> u8 {
    50
}

impl AutoSwitchSpeakerRule {
    fn validate(&self) -> Result<(), CoreError> {
        if self.label.chars().count() > MAX_AUTO_SWITCH_LABEL_CHARS {
            return Err(CoreError::InvalidParameter {
                field: "auto_switch.speakers.label",
                detail: format!("at most {MAX_AUTO_SWITCH_LABEL_CHARS} characters"),
            });
        }
        int_range("auto_switch.speakers.priority", self.priority, 0, 100)?;
        float_range(
            "auto_switch.speakers.weight_db",
            self.weight_db,
            -24.0,
            24.0,
        )?;
        if let Some(db) = self.threshold_override_db {
            float_range(
                "auto_switch.speakers.threshold_override_db",
                db,
                -70.0,
                -6.0,
            )?;
        }
        Ok(())
    }

    /// A rule with default weighting for `camera_input` driven by `audio_input`.
    #[must_use]
    pub fn new(camera_input: InputId, audio_input: InputId) -> Self {
        Self {
            camera_input,
            audio_input,
            label: String::new(),
            enabled: true,
            priority: 50,
            weight_db: 0.0,
            threshold_override_db: None,
        }
    }
}

/// Persisted director configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoSwitchConfig {
    pub enabled: bool,
    pub mix: MixId,
    pub transition_kind: TransitionKind,
    pub transition_duration_ms: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub speakers: Vec<AutoSwitchSpeakerRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wide_shot_input: Option<InputId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silence_fallback_input: Option<InputId>,
    pub use_post_fader_meters: bool,
    pub respect_input_mute: bool,
    pub activation_threshold_db: f32,
    pub release_hysteresis_db: f32,
    pub dominance_margin_db: f32,
    pub attack_hold_ms: u32,
    pub min_shot_duration_ms: u32,
    pub max_shot_duration_ms: u32,
    pub multi_speaker_window_ms: u32,
    pub silence_fallback_ms: u32,
    pub manual_override_mode: ManualOverrideMode,
    pub manual_override_hold_ms: u32,
    pub pause_during_ftb: bool,
    pub pause_during_transition: bool,
}

impl Default for AutoSwitchConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mix: MixId::Main,
            transition_kind: TransitionKind::Cut,
            transition_duration_ms: 0,
            speakers: Vec::new(),
            wide_shot_input: None,
            silence_fallback_input: None,
            use_post_fader_meters: false,
            respect_input_mute: true,
            activation_threshold_db: -32.0,
            release_hysteresis_db: 6.0,
            dominance_margin_db: 4.0,
            attack_hold_ms: 350,
            min_shot_duration_ms: 2500,
            max_shot_duration_ms: 0,
            multi_speaker_window_ms: 600,
            silence_fallback_ms: 4000,
            manual_override_mode: ManualOverrideMode::PauseForDuration,
            manual_override_hold_ms: 8000,
            pause_during_ftb: true,
            pause_during_transition: true,
        }
    }
}

impl AutoSwitchConfig {
    /// True iff every field equals [`AutoSwitchConfig::default`].
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// Number of enabled speaker rules.
    #[must_use]
    pub fn enabled_rules(&self) -> usize {
        self.speakers.iter().filter(|rule| rule.enabled).count()
    }

    /// Fallback camera for extended silence.
    #[must_use]
    pub fn silence_target(&self) -> Option<InputId> {
        self.silence_fallback_input.or(self.wide_shot_input)
    }

    /// Validates ranges and (through `check`) every referenced input.
    pub fn validate(
        &self,
        mut check: impl FnMut(InputId) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if self.speakers.len() > MAX_AUTO_SWITCH_SPEAKERS {
            return Err(CoreError::InvalidParameter {
                field: "auto_switch.speakers",
                detail: format!("at most {MAX_AUTO_SWITCH_SPEAKERS} speaker rules"),
            });
        }
        for (index, rule) in self.speakers.iter().enumerate() {
            check(rule.camera_input)?;
            check(rule.audio_input)?;
            rule.validate()?;
            if self.speakers[..index].iter().any(|other| {
                other.camera_input == rule.camera_input && other.audio_input == rule.audio_input
            }) {
                return Err(CoreError::InvalidParameter {
                    field: "auto_switch.speakers",
                    detail: "duplicate (camera_input, audio_input) rule".into(),
                });
            }
        }
        for id in [self.wide_shot_input, self.silence_fallback_input]
            .into_iter()
            .flatten()
        {
            check(id)?;
        }
        self.validate_transition()?;
        self.validate_timing()
    }

    fn validate_transition(&self) -> Result<(), CoreError> {
        if self.transition_kind.stinger_slot().is_some() {
            return Err(CoreError::InvalidParameter {
                field: "auto_switch.transition_kind",
                detail: "stinger transitions are not supported by auto-switching".into(),
            });
        }
        int_range(
            "auto_switch.transition_duration_ms",
            self.transition_duration_ms,
            0,
            5_000,
        )?;
        if self.transition_kind != TransitionKind::Cut
            && (1..50).contains(&self.transition_duration_ms)
        {
            return Err(CoreError::InvalidParameter {
                field: "auto_switch.transition_duration_ms",
                detail: "expected 0 or 50..=5000 for a non-Cut transition".into(),
            });
        }
        Ok(())
    }

    fn validate_timing(&self) -> Result<(), CoreError> {
        float_range(
            "auto_switch.activation_threshold_db",
            self.activation_threshold_db,
            -70.0,
            -6.0,
        )?;
        float_range(
            "auto_switch.release_hysteresis_db",
            self.release_hysteresis_db,
            0.0,
            24.0,
        )?;
        float_range(
            "auto_switch.dominance_margin_db",
            self.dominance_margin_db,
            0.0,
            24.0,
        )?;
        int_range("auto_switch.attack_hold_ms", self.attack_hold_ms, 50, 5_000)?;
        int_range(
            "auto_switch.min_shot_duration_ms",
            self.min_shot_duration_ms,
            250,
            30_000,
        )?;
        int_range(
            "auto_switch.max_shot_duration_ms",
            self.max_shot_duration_ms,
            0,
            120_000,
        )?;
        int_range(
            "auto_switch.multi_speaker_window_ms",
            self.multi_speaker_window_ms,
            100,
            5_000,
        )?;
        int_range(
            "auto_switch.silence_fallback_ms",
            self.silence_fallback_ms,
            0,
            60_000,
        )?;
        int_range(
            "auto_switch.manual_override_hold_ms",
            self.manual_override_hold_ms,
            500,
            120_000,
        )
    }

    /// Removes every reference to `id`; returns whether anything changed.
    pub(crate) fn prune_input(&mut self, id: InputId) -> bool {
        let before = self.speakers.len();
        self.speakers
            .retain(|rule| rule.camera_input != id && rule.audio_input != id);
        let mut changed = self.speakers.len() != before;
        for slot in [&mut self.wide_shot_input, &mut self.silence_fallback_input] {
            if *slot == Some(id) {
                *slot = None;
                changed = true;
            }
        }
        changed
    }
}

/// Lightweight persisted-plus-status view carried on `StudioSnapshot`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoSwitchState {
    pub config: AutoSwitchConfig,
    pub status: AutoSwitchStatus,
    pub last_switch_reason: Option<AutoSwitchReason>,
    pub switches_performed: u64,
}

/// One input's pair of meter readings (linear `max(L, R)` RMS).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoSwitchMeterSample {
    pub input_id: InputId,
    pub pre_fader_rms: f32,
    pub post_fader_rms: f32,
}

/// Live per-rule level and gate state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoSwitchSpeakerTelemetry {
    pub camera_input: InputId,
    pub audio_input: InputId,
    pub effective_db: f32,
    pub is_speaking: bool,
    pub is_dominant: bool,
}

/// Ephemeral millisecond-granular runtime; never persisted, never bumps the
/// snapshot revision on its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutoSwitchRuntimeState {
    pub status: AutoSwitchStatus,
    pub active_camera: Option<InputId>,
    pub candidate_camera: Option<InputId>,
    pub candidate_hold_ms: u32,
    pub current_shot_elapsed_ms: u32,
    pub multi_speaker_elapsed_ms: u32,
    pub silence_elapsed_ms: u32,
    pub override_remaining_ms: u32,
    pub last_switch_reason: Option<AutoSwitchReason>,
    pub switches_performed: u64,
    pub speaker_levels: Vec<AutoSwitchSpeakerTelemetry>,
}

/// Converts a linear RMS into dBFS clamped to `[-120, 0]`.
#[must_use]
pub fn rms_to_db(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return SILENT_DB;
    }
    (20.0 * rms.max(1e-6).log10()).clamp(SILENT_DB, 0.0)
}

/// A switch decided by the machine, executed by the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AutoSwitchDecision {
    pub(crate) target: InputId,
    pub(crate) reason: AutoSwitchReason,
}

/// Result of one machine step.
#[derive(Debug, Default)]
pub(crate) struct AutoSwitchStep {
    pub(crate) status: AutoSwitchStatus,
    pub(crate) decision: Option<AutoSwitchDecision>,
}

/// Private engine-side director state (timers, gates, override flag).
#[derive(Debug, Clone, Default)]
pub(crate) struct AutoSwitchMachine {
    pub(crate) rt: AutoSwitchRuntimeState,
    gates: Vec<bool>,
    remainder_us: u64,
    override_hold: bool,
    has_spoken: bool,
}

#[derive(Clone, Copy)]
struct Level {
    index: usize,
    db: f32,
    priority: u8,
}

impl AutoSwitchMachine {
    pub(crate) fn override_held(&self) -> bool {
        self.override_hold
    }

    /// Clears all timers, gates, and any manual-override hold.
    pub(crate) fn reset_all(&mut self) {
        let (status, reason, count) = (
            self.rt.status,
            self.rt.last_switch_reason,
            self.rt.switches_performed,
        );
        let mut levels = std::mem::take(&mut self.rt.speaker_levels);
        levels.clear();
        self.rt = AutoSwitchRuntimeState {
            status,
            last_switch_reason: reason,
            switches_performed: count,
            speaker_levels: levels,
            ..AutoSwitchRuntimeState::default()
        };
        self.gates.clear();
        self.remainder_us = 0;
        self.has_spoken = false;
        self.override_hold = false;
    }

    /// Reconciles live director state across a configuration edit, Undo/Redo, or
    /// input removal without dropping an active manual-override countdown or
    /// needlessly regressing `Active` to `Armed` on threshold/weight tweaks.
    pub(crate) fn reconcile_config(&mut self, prev: &AutoSwitchConfig, next: &AutoSwitchConfig) {
        if !prev.enabled || !next.enabled {
            self.reset_all();
            return;
        }
        if self.override_hold {
            self.rt.override_remaining_ms = match next.manual_override_mode {
                ManualOverrideMode::PauseForDuration => {
                    if prev.manual_override_mode == ManualOverrideMode::PauseForDuration {
                        self.rt
                            .override_remaining_ms
                            .min(next.manual_override_hold_ms)
                    } else {
                        next.manual_override_hold_ms
                    }
                }
                ManualOverrideMode::HoldUntilNextSpeaker | ManualOverrideMode::Disarm => 0,
            };
            if next.manual_override_mode == ManualOverrideMode::Disarm {
                self.override_hold = false;
            }
        }
        // Remap Schmitt gates to matching (camera, audio) rules; new rules start silent.
        let old_gates = std::mem::take(&mut self.gates);
        self.gates = next
            .speakers
            .iter()
            .map(|rule| {
                prev.speakers
                    .iter()
                    .position(|old| {
                        old.camera_input == rule.camera_input && old.audio_input == rule.audio_input
                    })
                    .and_then(|idx| old_gates.get(idx).copied())
                    .unwrap_or(false)
            })
            .collect();
        if prev.mix != next.mix {
            self.rt.active_camera = None;
            self.clear_timers();
        } else if prev.speakers != next.speakers {
            self.rt.candidate_camera = None;
            self.rt.candidate_hold_ms = 0;
            self.rt.multi_speaker_elapsed_ms = 0;
            self.rt.silence_elapsed_ms = 0;
            self.rt.speaker_levels.clear();
        }
    }

    /// Clears stale camera references when a rack input is removed.
    pub(crate) fn on_input_removed(&mut self, id: InputId) {
        if self.rt.active_camera == Some(id) {
            self.rt.active_camera = None;
            self.rt.current_shot_elapsed_ms = 0;
        }
        if self.rt.candidate_camera == Some(id) {
            self.rt.candidate_camera = None;
            self.rt.candidate_hold_ms = 0;
        }
    }

    pub(crate) fn clear_timers(&mut self) {
        let rt = &mut self.rt;
        rt.candidate_camera = None;
        rt.candidate_hold_ms = 0;
        rt.current_shot_elapsed_ms = 0;
        rt.multi_speaker_elapsed_ms = 0;
        rt.silence_elapsed_ms = 0;
    }

    pub(crate) fn begin_override(&mut self, config: &AutoSwitchConfig) {
        self.override_hold = true;
        self.rt.override_remaining_ms = match config.manual_override_mode {
            ManualOverrideMode::PauseForDuration => config.manual_override_hold_ms,
            _ => 0,
        };
        self.clear_timers();
    }

    /// Leaves the hold; the current shot keeps counting from the operator's cut.
    pub(crate) fn end_override(&mut self) {
        self.override_hold = false;
        // The operator engaged the show, so the director resumes as `Active`.
        self.has_spoken = true;
        self.rt.override_remaining_ms = 0;
        self.rt.candidate_camera = None;
        self.rt.candidate_hold_ms = 0;
        self.rt.multi_speaker_elapsed_ms = 0;
        self.rt.silence_elapsed_ms = 0;
    }

    /// Status implied by the guards (no decision timers involved).
    pub(crate) fn guard_status(&self, state: &StudioSnapshot) -> AutoSwitchStatus {
        let config = &state.auto_switch.config;
        if !config.enabled {
            return AutoSwitchStatus::Disabled;
        }
        let mix = state.mix(config.mix);
        if config.enabled_rules() == 0 {
            AutoSwitchStatus::Armed
        } else if config.pause_during_ftb && mix.fade_to_black.active {
            AutoSwitchStatus::PausedByFtb
        } else if config.pause_during_transition && mix.active_transition.is_some() {
            AutoSwitchStatus::PausedByTransition
        } else if self.override_hold {
            AutoSwitchStatus::ManualOverrideHold
        } else if self.has_spoken {
            AutoSwitchStatus::Active
        } else {
            AutoSwitchStatus::Armed
        }
    }

    /// Advances levels, gates and timers by `dt_us` and returns the new status
    /// plus at most one switch decision.
    pub(crate) fn step(
        &mut self,
        state: &StudioSnapshot,
        samples: &[AutoSwitchMeterSample],
        dt_us: u64,
    ) -> AutoSwitchStep {
        let config = &state.auto_switch.config;
        self.remainder_us = self.remainder_us.saturating_add(dt_us);
        let tick_ms = u32::try_from(self.remainder_us / 1000).unwrap_or(u32::MAX);
        self.remainder_us %= 1000;

        let program = state.mix(config.mix).program;
        if self.rt.active_camera != program {
            // Any program change not made by the director starts a new shot.
            self.rt.active_camera = program;
            self.rt.current_shot_elapsed_ms = 0;
            self.rt.candidate_camera = None;
            self.rt.candidate_hold_ms = 0;
            self.rt.multi_speaker_elapsed_ms = 0;
            self.rt.silence_elapsed_ms = 0;
        }
        let levels = self.measure(state, samples);

        if !config.enabled {
            self.clear_timers();
            self.rt.override_remaining_ms = 0;
            self.has_spoken = false;
            self.mark_dominance(&[], false);
            return self.finish(state, None);
        }
        self.has_spoken |= self.rt.speaker_levels.iter().any(|s| s.is_speaking);

        // Evaluate higher-priority guards (FTB, active transition, no rules)
        // BEFORE decrementing PauseForDuration so override hold freezes cleanly.
        let mut status = self.guard_status(state);
        match status {
            AutoSwitchStatus::Disabled
            | AutoSwitchStatus::PausedByFtb
            | AutoSwitchStatus::PausedByTransition => {
                self.mark_dominance(&[], false);
                return self.finish(state, None);
            }
            AutoSwitchStatus::Armed if config.enabled_rules() == 0 => {
                self.mark_dominance(&[], false);
                return self.finish(state, None);
            }
            _ => {}
        }
        if status == AutoSwitchStatus::ManualOverrideHold
            && config.manual_override_mode == ManualOverrideMode::PauseForDuration
        {
            self.rt.override_remaining_ms = self.rt.override_remaining_ms.saturating_sub(tick_ms);
            if self.rt.override_remaining_ms == 0 {
                self.end_override();
                status = self.guard_status(state);
            }
        }
        self.rt.current_shot_elapsed_ms = self.rt.current_shot_elapsed_ms.saturating_add(tick_ms);
        let hold_only = status == AutoSwitchStatus::ManualOverrideHold;
        let decision =
            if hold_only && config.manual_override_mode == ManualOverrideMode::PauseForDuration {
                self.mark_dominance(&[], false);
                None
            } else {
                self.decide(config, program, &levels, tick_ms, hold_only)
            };
        self.finish(state, decision)
    }

    fn finish(
        &mut self,
        state: &StudioSnapshot,
        decision: Option<AutoSwitchDecision>,
    ) -> AutoSwitchStep {
        AutoSwitchStep {
            status: self.guard_status(state),
            decision,
        }
    }

    /// Recomputes the per-rule telemetry and Schmitt gates; returns the speaking set.
    fn measure(&mut self, state: &StudioSnapshot, samples: &[AutoSwitchMeterSample]) -> Vec<Level> {
        let config = &state.auto_switch.config;
        self.gates.resize(config.speakers.len(), false);
        self.rt.speaker_levels.clear();
        let mut speaking = Vec::new();
        for (index, rule) in config.speakers.iter().enumerate() {
            let input = state.input_by_id(rule.audio_input);
            let live = rule.enabled
                && input.is_some_and(|input| {
                    input.audio.has_audio && !(config.respect_input_mute && input.audio.muted)
                });
            let db = if live {
                samples
                    .iter()
                    .find(|sample| sample.input_id == rule.audio_input)
                    .map_or(SILENT_DB, |sample| {
                        let rms = if config.use_post_fader_meters {
                            sample.post_fader_rms
                        } else {
                            sample.pre_fader_rms
                        };
                        rms_to_db(rms) + rule.weight_db
                    })
            } else {
                SILENT_DB
            };
            let threshold = rule
                .threshold_override_db
                .unwrap_or(config.activation_threshold_db);
            let gate = &mut self.gates[index];
            *gate = live
                && if *gate {
                    db >= threshold - config.release_hysteresis_db
                } else {
                    db >= threshold
                };
            self.rt.speaker_levels.push(AutoSwitchSpeakerTelemetry {
                camera_input: rule.camera_input,
                audio_input: rule.audio_input,
                effective_db: db,
                is_speaking: *gate,
                is_dominant: false,
            });
            if *gate {
                speaking.push(Level {
                    index,
                    db,
                    priority: rule.priority,
                });
            }
        }
        speaking.sort_by(|a, b| {
            b.db.total_cmp(&a.db)
                .then(b.priority.cmp(&a.priority))
                .then(a.index.cmp(&b.index))
        });
        speaking
    }

    fn mark_dominance(&mut self, speaking: &[Level], dominant: bool) {
        for level in &mut self.rt.speaker_levels {
            level.is_dominant = false;
        }
        if dominant && let Some(top) = speaking.first() {
            self.rt.speaker_levels[top.index].is_dominant = true;
        }
    }

    fn decide(
        &mut self,
        config: &AutoSwitchConfig,
        program: Option<InputId>,
        speaking: &[Level],
        dt_ms: u32,
        hold_only: bool,
    ) -> Option<AutoSwitchDecision> {
        let camera = |level: &Level| config.speakers[level.index].camera_input;
        let wide = config.wide_shot_input;
        let shot = self.rt.current_shot_elapsed_ms;
        let top = speaking.first().copied();
        if speaking.len() >= 2 {
            let (top1, top2) = (speaking[0], speaking[1]);
            if top1.db - top2.db < config.dominance_margin_db {
                // Cross-talk at comparable level.
                self.mark_dominance(speaking, false);
                if hold_only {
                    return None;
                }
                self.rt.multi_speaker_elapsed_ms =
                    self.rt.multi_speaker_elapsed_ms.saturating_add(dt_ms);
                self.rt.silence_elapsed_ms = 0;
                self.rt.candidate_camera = None;
                self.rt.candidate_hold_ms = 0;
                return wide
                    .filter(|wide| {
                        program != Some(*wide)
                            && shot >= config.min_shot_duration_ms
                            && self.rt.multi_speaker_elapsed_ms >= config.multi_speaker_window_ms
                    })
                    .map(|target| AutoSwitchDecision {
                        target,
                        reason: AutoSwitchReason::MultiSpeakerWide,
                    });
            }
        }
        let Some(top1) = top else {
            // Case C: everyone is silent.
            self.mark_dominance(speaking, false);
            self.rt.multi_speaker_elapsed_ms = 0;
            self.rt.candidate_camera = None;
            self.rt.candidate_hold_ms = 0;
            if hold_only || !self.has_spoken || config.silence_fallback_ms == 0 {
                return None;
            }
            self.rt.silence_elapsed_ms = self.rt.silence_elapsed_ms.saturating_add(dt_ms);
            return config
                .silence_target()
                .filter(|fallback| {
                    program != Some(*fallback)
                        && shot >= config.min_shot_duration_ms
                        && self.rt.silence_elapsed_ms >= config.silence_fallback_ms
                })
                .map(|target| AutoSwitchDecision {
                    target,
                    reason: AutoSwitchReason::SilenceFallback,
                });
        };
        // Case B: a single (or clearly dominant) speaker.
        self.mark_dominance(speaking, true);
        self.rt.multi_speaker_elapsed_ms = 0;
        self.rt.silence_elapsed_ms = 0;
        let target = camera(&top1);
        if program == Some(target) {
            self.rt.candidate_camera = None;
            self.rt.candidate_hold_ms = 0;
            if hold_only {
                return None;
            }
            return wide
                .filter(|wide| {
                    config.max_shot_duration_ms > 0
                        && shot >= config.min_shot_duration_ms
                        && shot >= config.max_shot_duration_ms
                        && *wide != target
                })
                .map(|target| AutoSwitchDecision {
                    target,
                    reason: AutoSwitchReason::MaxShotVariety,
                });
        }
        let incumbent = speaking.iter().find(|level| Some(camera(level)) == program);
        if incumbent.is_some_and(|curr| top1.db < curr.db + config.dominance_margin_db) {
            self.rt.candidate_camera = None;
            self.rt.candidate_hold_ms = 0;
            return None;
        }
        if self.rt.candidate_camera == Some(target) {
            self.rt.candidate_hold_ms = self.rt.candidate_hold_ms.saturating_add(dt_ms);
        } else {
            self.rt.candidate_camera = Some(target);
            self.rt.candidate_hold_ms = dt_ms;
        }
        (self.rt.candidate_hold_ms >= config.attack_hold_ms && shot >= config.min_shot_duration_ms)
            .then_some(AutoSwitchDecision {
                target,
                reason: AutoSwitchReason::SingleSpeaker,
            })
    }

    /// Bookkeeping after the engine executed `decision`.
    pub(crate) fn on_switched(&mut self, decision: AutoSwitchDecision, program: Option<InputId>) {
        self.end_override();
        self.clear_timers();
        self.rt.active_camera = program;
        self.rt.last_switch_reason = Some(decision.reason);
        self.rt.switches_performed = self.rt.switches_performed.saturating_add(1);
    }
}
