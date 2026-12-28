//! Voice Auto-Switch panel and the toolbar `AUTO` status pill.
use std::time::Duration;

use egui::{Color32, ProgressBar, RichText, Ui};
use openmix_core::{
    AutoSwitchConfig, AutoSwitchRuntimeState, AutoSwitchSpeakerRule, AutoSwitchStatus, CoreCommand,
    InputId, ManualOverrideMode, MixId, StudioSnapshot, TransitionKind,
};
use openmix_i18n::Message;

use super::data::validation_message;
use super::input_name;
use crate::app::StudioApp;
use crate::backend::ActiveModal;
use crate::i18n::{decimal, format, tr};
use crate::palette::{METER_GREEN, METER_RED, METER_YELLOW, STATUS_WARN, TALLY_PREVIEW};

/// Unsaved edits of the configuration. Applying is explicit so a slider drag
/// never floods the undo history.
#[derive(Debug, Clone)]
pub(crate) struct AutoSwitchDraft {
    baseline: AutoSwitchConfig,
    config: AutoSwitchConfig,
}

/// Transitions offered to the director (stingers need media and are excluded).
const KINDS: [TransitionKind; 6] = [
    TransitionKind::Cut,
    TransitionKind::Fade,
    TransitionKind::Wipe,
    TransitionKind::Slide,
    TransitionKind::Zoom,
    TransitionKind::Merge,
];

fn status_message(status: AutoSwitchStatus) -> Message {
    match status {
        AutoSwitchStatus::Disabled => Message::AutoStatusDisabled,
        AutoSwitchStatus::Armed => Message::AutoStatusArmed,
        AutoSwitchStatus::Active => Message::AutoStatusActive,
        AutoSwitchStatus::ManualOverrideHold => Message::AutoStatusOverride,
        AutoSwitchStatus::PausedByFtb => Message::AutoStatusPausedFtb,
        AutoSwitchStatus::PausedByTransition => Message::AutoStatusPausedTransition,
    }
}

/// Pill text and color: gray = off, green = armed/active, amber = manual override.
pub(crate) fn pill(
    status: AutoSwitchStatus,
    runtime: &AutoSwitchRuntimeState,
) -> (String, Color32) {
    match status {
        AutoSwitchStatus::Disabled => (tr(Message::AutoPill).to_owned(), Color32::from_gray(0x55)),
        AutoSwitchStatus::ManualOverrideHold => {
            let label = if runtime.override_remaining_ms > 0 {
                let seconds = runtime.override_remaining_ms.div_ceil(1000);
                format(
                    Message::AutoPillOverride,
                    &[("seconds", &seconds.to_string())],
                )
            } else {
                tr(Message::AutoPillHold).to_owned()
            };
            (label, STATUS_WARN)
        }
        _ => (tr(Message::AutoPill).to_owned(), TALLY_PREVIEW),
    }
}

impl StudioApp {
    pub(crate) fn auto_switch_button(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let runtime = self.backend.auto_switch_runtime();
        let status = snapshot.auto_switch.status;
        let (label, fill) = pill(status, &runtime);
        if status == AutoSwitchStatus::ManualOverrideHold {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        let button =
            egui::Button::new(RichText::new(label).strong().color(Color32::WHITE)).fill(fill);
        let tooltip = format(
            Message::AutoPillTooltip,
            &[("status", tr(status_message(status)))],
        );
        if ui.add(button).on_hover_text(tooltip).clicked() {
            self.state.open_modal = Some(ActiveModal::AutoSwitch);
        }
    }

    pub(crate) fn auto_switch_panel(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let runtime = self.backend.auto_switch_runtime();
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        let saved = &snapshot.auto_switch.config;
        let mut draft = self
            .auto_switch_draft
            .take()
            .unwrap_or_else(|| AutoSwitchDraft {
                baseline: saved.clone(),
                config: saved.clone(),
            });
        if draft.baseline != *saved {
            if draft.config == draft.baseline {
                draft.config.clone_from(saved);
            }
            draft.baseline.clone_from(saved);
        }
        // Arming is applied immediately and is not part of the draft.
        draft.config.enabled = saved.enabled;
        draft.baseline.enabled = saved.enabled;

        self.auto_switch_header(ui, snapshot, &runtime);
        ui.separator();
        let mut commands = Vec::new();
        let body_max_height = (ui.available_height() - 64.0).max(140.0);
        egui::ScrollArea::vertical()
            .id_salt("auto switch body")
            .max_height(body_max_height)
            .show(ui, |ui| {
                auto_switch_presets(ui, saved, &mut draft.config, &mut commands);
                ui.separator();
                draw_routing(ui, &mut draft.config);
                ui.separator();
                draw_speakers(ui, snapshot, &mut draft.config, &runtime, saved);
                ui.separator();
                draw_fallbacks(ui, snapshot, &mut draft.config);
                ui.separator();
                draw_timing(ui, &mut draft.config);
            });
        ui.separator();
        let validation = draft.config.validate(|id| {
            snapshot
                .contains_input(id)
                .then_some(())
                .ok_or(openmix_core::CoreError::InputNotFound(id))
        });
        if let Err(error) = &validation {
            ui.colored_label(STATUS_WARN, validation_message(error));
        }
        let dirty = draft.config != *saved;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    dirty && validation.is_ok(),
                    egui::Button::new(tr(Message::Apply)),
                )
                .clicked()
            {
                commands.push(CoreCommand::SetAutoSwitchConfig {
                    config: draft.config.clone(),
                });
            }
            if ui
                .add_enabled(dirty, egui::Button::new(tr(Message::AutoRevert)))
                .clicked()
            {
                draft.config.clone_from(saved);
            }
        });
        for command in commands {
            let applied = self.core(command.clone());
            if applied && let CoreCommand::SetAutoSwitchConfig { config } = command {
                draft.baseline.clone_from(&config);
                if draft.config == *saved {
                    draft.config = config;
                }
            }
        }
        self.auto_switch_draft = Some(draft);
    }

    fn auto_switch_header(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        runtime: &AutoSwitchRuntimeState,
    ) {
        let auto = &snapshot.auto_switch;
        ui.horizontal_wrapped(|ui| {
            let armed = auto.config.enabled;
            let toggle = if armed {
                Message::AutoDisarm
            } else {
                Message::AutoArm
            };
            if ui.button(tr(toggle)).clicked() {
                self.core(CoreCommand::SetAutoSwitchEnabled { enabled: !armed });
            }
            let holding = auto.status == AutoSwitchStatus::ManualOverrideHold;
            if ui
                .add_enabled(holding, egui::Button::new(tr(Message::AutoResumeNow)))
                .clicked()
            {
                self.core(CoreCommand::ClearAutoSwitchOverride);
            }
            let (label, color) = pill(auto.status, runtime);
            ui.label(RichText::new(label).strong().color(color));
        });
        ui.label(format(
            Message::AutoStatusLine,
            &[("status", tr(status_message(auto.status)))],
        ));
        ui.label(format(
            Message::AutoSwitchCount,
            &[("count", &auto.switches_performed.to_string())],
        ));
    }
}

fn auto_switch_presets(
    ui: &mut Ui,
    saved: &AutoSwitchConfig,
    draft: &mut AutoSwitchConfig,
    commands: &mut Vec<CoreCommand>,
) {
    ui.label(tr(Message::AutoPresets));
    // (activation dB, hysteresis dB, dominance dB, attack, min shot, max shot, window, silence)
    let presets: [(Message, [f32; 3], [u32; 5]); 3] = [
        (
            Message::AutoPresetPodcast,
            [-34.0, 6.0, 4.0],
            [300, 2_500, 0, 800, 5_000],
        ),
        (
            Message::AutoPresetPanel,
            [-32.0, 6.0, 5.0],
            [400, 3_000, 25_000, 700, 4_000],
        ),
        (
            Message::AutoPresetDebate,
            [-30.0, 4.0, 3.0],
            [200, 1_500, 12_000, 500, 3_000],
        ),
    ];
    ui.horizontal_wrapped(|ui| {
        for (name, [activation, hysteresis, dominance], [attack, min, max, window, silence]) in
            presets
        {
            if ui.button(tr(name)).clicked() {
                // Apply timing preset onto saved config so unrelated unsaved draft edits
                // (e.g. half-edited speakers) are not silently committed.
                let mut next = saved.clone();
                for target in [&mut next, draft] {
                    target.activation_threshold_db = activation;
                    target.release_hysteresis_db = hysteresis;
                    target.dominance_margin_db = dominance;
                    target.attack_hold_ms = attack;
                    target.min_shot_duration_ms = min;
                    target.max_shot_duration_ms = max;
                    target.multi_speaker_window_ms = window;
                    target.silence_fallback_ms = silence;
                }
                if next.validate(|_| Ok(())).is_ok() {
                    commands.push(CoreCommand::SetAutoSwitchConfig { config: next });
                }
            }
        }
    });
}

fn draw_routing(ui: &mut Ui, config: &mut AutoSwitchConfig) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(Message::AutoMix));
        for mix in MixId::ALL {
            ui.selectable_value(
                &mut config.mix,
                mix,
                format(
                    Message::DesktopMixShort,
                    &[("number", &(mix.index() + 1).to_string())],
                ),
            );
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(Message::AutoTransition));
        egui::ComboBox::from_id_salt("auto switch transition")
            .selected_text(format!("{:?}", config.transition_kind))
            .show_ui(ui, |ui| {
                for kind in KINDS {
                    ui.selectable_value(&mut config.transition_kind, kind, format!("{kind:?}"));
                }
            });
        if config.transition_kind != TransitionKind::Cut {
            ui.label(tr(Message::AutoDuration));
            ui.add(egui::DragValue::new(&mut config.transition_duration_ms).range(0..=5_000));
        }
    });
}

fn input_combo(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    snapshot: &StudioSnapshot,
    value: &mut Option<InputId>,
    allow_none: bool,
) {
    egui::ComboBox::from_id_salt(salt)
        .selected_text(input_name(snapshot, *value))
        .width(150.0)
        .show_ui(ui, |ui| {
            if allow_none {
                ui.selectable_value(value, None, tr(Message::DesktopNone));
            }
            for record in &snapshot.inputs {
                ui.selectable_value(
                    value,
                    Some(record.id),
                    input_name(snapshot, Some(record.id)),
                );
            }
        });
}

fn level_color(db: f32, threshold: f32) -> Color32 {
    if db >= threshold {
        METER_GREEN
    } else if db >= threshold - 12.0 {
        METER_YELLOW
    } else {
        METER_RED
    }
}

fn draw_speakers(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    config: &mut AutoSwitchConfig,
    runtime: &AutoSwitchRuntimeState,
    saved: &AutoSwitchConfig,
) {
    ui.strong(tr(Message::AutoSpeakers));
    if config.speakers.is_empty() {
        ui.weak(tr(Message::AutoNoSpeakers));
    }
    let mut remove = None;
    let threshold = config.activation_threshold_db;
    for (index, rule) in config.speakers.iter_mut().enumerate() {
        // Live levels belong to the saved rule at the same position.
        let telemetry = saved
            .speakers
            .get(index)
            .filter(|saved| {
                saved.camera_input == rule.camera_input && saved.audio_input == rule.audio_input
            })
            .and_then(|_| runtime.speaker_levels.get(index));
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut rule.enabled, tr(Message::AutoRuleEnabled));
                ui.label(tr(Message::AutoCamera));
                let mut camera = Some(rule.camera_input);
                input_combo(ui, ("auto camera", index), snapshot, &mut camera, false);
                rule.camera_input = camera.unwrap_or(rule.camera_input);
                ui.label(tr(Message::AutoMic));
                let mut mic = Some(rule.audio_input);
                input_combo(ui, ("auto mic", index), snapshot, &mut mic, false);
                rule.audio_input = mic.unwrap_or(rule.audio_input);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(tr(Message::AutoLabel));
                ui.add(
                    egui::TextEdit::singleline(&mut rule.label)
                        .char_limit(64)
                        .desired_width(120.0),
                );
                ui.label(tr(Message::AutoPriority));
                ui.add(egui::DragValue::new(&mut rule.priority).range(0..=100));
                ui.label(tr(Message::AutoWeight));
                ui.add(
                    egui::DragValue::new(&mut rule.weight_db)
                        .range(-24.0..=24.0)
                        .speed(0.1),
                );
            });
            ui.horizontal_wrapped(|ui| {
                let mut custom = rule.threshold_override_db.is_some();
                if ui
                    .checkbox(&mut custom, tr(Message::AutoThresholdOverride))
                    .changed()
                {
                    rule.threshold_override_db = custom.then_some(threshold);
                }
                if let Some(db) = &mut rule.threshold_override_db {
                    ui.add(egui::DragValue::new(db).range(-70.0..=-6.0).speed(0.1));
                }
            });
            ui.horizontal_wrapped(|ui| {
                let (db, speaking, dominant) = telemetry.map_or((-120.0, false, false), |t| {
                    (t.effective_db, t.is_speaking, t.is_dominant)
                });
                let limit = rule.threshold_override_db.unwrap_or(threshold);
                ui.add(
                    ProgressBar::new(((db + 60.0) / 60.0).clamp(0.0, 1.0))
                        .desired_width(140.0)
                        .fill(level_color(db, limit))
                        .text(format(Message::AutoLevel, &[("db", &decimal(db, 0))])),
                );
                if speaking {
                    badge(ui, tr(Message::AutoBadgeSpeaking), METER_GREEN);
                }
                if dominant {
                    badge(ui, tr(Message::AutoBadgeDominant), STATUS_WARN);
                }
                if ui.button(tr(Message::AutoRemoveSpeaker)).clicked() {
                    remove = Some(index);
                }
            });
        });
    }
    if let Some(index) = remove {
        config.speakers.remove(index);
    }
    let can_add = config.speakers.len() < openmix_core::MAX_AUTO_SWITCH_SPEAKERS
        && !snapshot.inputs.is_empty();
    if ui
        .add_enabled(can_add, egui::Button::new(tr(Message::AutoAddSpeaker)))
        .clicked()
        && let Some(next) = next_free_input(snapshot, config)
    {
        config.speakers.push(AutoSwitchSpeakerRule::new(next, next));
    }
}

/// First input that does not yet drive a rule; falls back to the first input.
fn next_free_input(snapshot: &StudioSnapshot, config: &AutoSwitchConfig) -> Option<InputId> {
    snapshot
        .inputs
        .iter()
        .map(|record| record.id)
        .find(|id| !config.speakers.iter().any(|rule| rule.camera_input == *id))
        .or_else(|| snapshot.inputs.first().map(|record| record.id))
}

fn badge(ui: &mut Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(Color32::BLACK));
        });
}

fn draw_fallbacks(ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut AutoSwitchConfig) {
    ui.strong(tr(Message::AutoFallback));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(Message::AutoWideShot));
        input_combo(ui, "auto wide", snapshot, &mut config.wide_shot_input, true);
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(Message::AutoSilenceCamera));
        input_combo(
            ui,
            "auto silence",
            snapshot,
            &mut config.silence_fallback_input,
            true,
        );
    });
}

fn drag_f32(ui: &mut Ui, label: Message, value: &mut f32, range: std::ops::RangeInclusive<f32>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(label));
        ui.add(egui::DragValue::new(value).range(range).speed(0.1));
    });
}

fn drag_u32(ui: &mut Ui, label: Message, value: &mut u32, range: std::ops::RangeInclusive<u32>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(label));
        ui.add(egui::DragValue::new(value).range(range));
    });
}

fn draw_timing(ui: &mut Ui, config: &mut AutoSwitchConfig) {
    ui.strong(tr(Message::AutoTiming));
    drag_f32(
        ui,
        Message::AutoActivation,
        &mut config.activation_threshold_db,
        -70.0..=-6.0,
    );
    drag_f32(
        ui,
        Message::AutoHysteresis,
        &mut config.release_hysteresis_db,
        0.0..=24.0,
    );
    drag_f32(
        ui,
        Message::AutoDominance,
        &mut config.dominance_margin_db,
        0.0..=24.0,
    );
    drag_u32(
        ui,
        Message::AutoAttack,
        &mut config.attack_hold_ms,
        50..=5_000,
    );
    drag_u32(
        ui,
        Message::AutoMinShot,
        &mut config.min_shot_duration_ms,
        250..=30_000,
    );
    drag_u32(
        ui,
        Message::AutoMaxShot,
        &mut config.max_shot_duration_ms,
        0..=120_000,
    );
    drag_u32(
        ui,
        Message::AutoMultiWindow,
        &mut config.multi_speaker_window_ms,
        100..=5_000,
    );
    drag_u32(
        ui,
        Message::AutoSilenceMs,
        &mut config.silence_fallback_ms,
        0..=60_000,
    );
    ui.checkbox(
        &mut config.use_post_fader_meters,
        tr(Message::AutoPostFader),
    );
    ui.checkbox(&mut config.respect_input_mute, tr(Message::AutoRespectMute));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(Message::AutoOverrideMode));
        for (mode, label) in [
            (
                ManualOverrideMode::PauseForDuration,
                Message::AutoOverridePause,
            ),
            (ManualOverrideMode::Disarm, Message::AutoDisarm),
            (
                ManualOverrideMode::HoldUntilNextSpeaker,
                Message::AutoOverrideHold,
            ),
        ] {
            ui.selectable_value(&mut config.manual_override_mode, mode, tr(label));
        }
    });
    if config.manual_override_mode == ManualOverrideMode::PauseForDuration {
        drag_u32(
            ui,
            Message::AutoOverrideMs,
            &mut config.manual_override_hold_ms,
            500..=120_000,
        );
    }
    ui.checkbox(&mut config.pause_during_ftb, tr(Message::AutoPauseFtb));
    ui.checkbox(
        &mut config.pause_during_transition,
        tr(Message::AutoPauseTransition),
    );
}
