use egui::Ui;
use openmix_core::{MixId, StudioSnapshot};
use openmix_i18n::Message;

use super::settings::{panel_choice, panel_input_choice, panel_input_name, panel_text};
use crate::app::StudioApp;
use crate::backend::{ActivatorEvent, RuleTrigger, ShortcutEdit, ShortcutRule, UiKeyEvent};
use crate::i18n::{format as tr_format, tr};
use crate::palette::STATUS_WARN;

#[derive(Debug, Default)]
pub(crate) struct ShortcutDraft {
    activators: bool,
    query: String,
    rule: Option<ShortcutRule>,
}

impl ShortcutDraft {
    pub(crate) fn capture(&mut self, key: UiKeyEvent) {
        if let Some(rule) = &mut self.rule {
            rule.trigger = RuleTrigger::Keyboard(key);
        }
    }
}

impl StudioApp {
    pub(super) fn shortcut_settings(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        self.automation_dialog(ui, snapshot);
    }

    #[allow(dead_code)]
    fn legacy_shortcut_settings(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let rules = self.backend.shortcut_rules();
        ui.horizontal_wrapped(|ui| {
            for (view, label) in [
                (false, tr(Message::PanelShortcutsTab)),
                (true, tr(Message::PanelShortcutsActivators)),
            ] {
                if ui
                    .selectable_value(&mut self.shortcuts.activators, view, label)
                    .changed()
                {
                    self.shortcuts.rule = None;
                    self.state.modal_key_capture_active = false;
                }
            }
        });
        if self.shortcuts.rule.is_none() {
            self.shortcut_table(ui, snapshot, &rules);
        } else {
            let mut rule = self.shortcuts.rule.take().expect("rule exists");
            let action = edit_rule(
                ui,
                snapshot,
                &rules,
                &mut rule,
                &mut self.state.modal_key_capture_active,
            );
            self.shortcuts.rule = match action {
                EditAction::Keep => Some(rule),
                EditAction::Cancel => None,
                EditAction::Save => {
                    if let Err(notice) = self
                        .backend
                        .apply_shortcut_edit(ShortcutEdit::Upsert(rule.clone()))
                    {
                        self.notice(notice);
                        Some(rule)
                    } else {
                        None
                    }
                }
            };
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Keep the immediate-mode controls in the same order as the visible form"
    )]
    fn shortcut_table(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, rules: &[ShortcutRule]) {
        panel_text(ui, Message::PanelShortcutsFilter, &mut self.shortcuts.query);
        let query = self.shortcuts.query.trim().to_lowercase();
        let activators = self.shortcuts.activators;
        egui::ScrollArea::horizontal()
            .id_salt("shortcut table scroll")
            .show(ui, |ui| {
                egui::Grid::new("shortcut table")
                    .striped(true)
                    .show(ui, |ui| {
                        for heading in [
                            tr(Message::PanelShortcutsTrigger),
                            tr(Message::PanelShortcutsFunction),
                            tr(Message::PanelShortcutsInput),
                            tr(Message::PanelShortcutsValue),
                            tr(Message::PanelShortcutsTime),
                            tr(Message::PanelShortcutsMix),
                            "",
                        ] {
                            ui.strong(heading);
                        }
                        ui.end_row();
                        for rule in rules {
                            if activators != matches!(rule.trigger, RuleTrigger::Activator(_)) {
                                continue;
                            }
                            let trigger = trigger_text(&rule.trigger);
                            if !rule.function.to_lowercase().contains(&query)
                                && !trigger.to_lowercase().contains(&query)
                            {
                                continue;
                            }
                            ui.label(if rule.enabled {
                                trigger
                            } else {
                                tr_format(
                                    Message::PanelShortcutsDisabledTrigger,
                                    &[("trigger", &trigger)],
                                )
                            });
                            ui.label(&rule.function);
                            ui.label(panel_input_name(snapshot, rule.input));
                            ui.label(&rule.value);
                            let time = if activators {
                                rule.delay_ms
                            } else {
                                rule.duration_ms
                            };
                            ui.label(tr_format(
                                Message::PanelShortcutsTimeMs,
                                &[("time", &time.to_string())],
                            ));
                            ui.label(tr_format(
                                Message::PanelShortcutsMixNumber,
                                &[("number", &(rule.mix.index() + 1).to_string())],
                            ));
                            ui.horizontal(|ui| {
                                if ui.button(tr(Message::PanelShortcutsEdit)).clicked() {
                                    self.shortcuts.rule = Some(rule.clone());
                                }
                                if let Some(id) = rule.id
                                    && ui.button(tr(Message::PanelDelete)).clicked()
                                    && let Err(notice) =
                                        self.backend.apply_shortcut_edit(ShortcutEdit::Remove(id))
                                {
                                    self.notice(notice);
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
        if ui
            .button(if activators {
                tr(Message::PanelShortcutsAddTrigger)
            } else {
                tr(Message::PanelShortcutsAddShortcut)
            })
            .clicked()
        {
            self.shortcuts.rule = Some(ShortcutRule {
                id: None,
                enabled: true,
                trigger: if activators {
                    RuleTrigger::Activator(ActivatorEvent::OnTransitionIn)
                } else {
                    RuleTrigger::Keyboard(UiKeyEvent {
                        key: String::new(),
                        ctrl: false,
                        alt: false,
                        shift: false,
                        meta: false,
                    })
                },
                function: String::new(),
                input: None,
                value: String::new(),
                duration_ms: 0,
                delay_ms: 0,
                mix: MixId::Main,
            });
        }
    }
}

#[derive(Debug)]
enum EditAction {
    Keep,
    Cancel,
    Save,
}

fn edit_rule(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    rules: &[ShortcutRule],
    rule: &mut ShortcutRule,
    capture: &mut bool,
) -> EditAction {
    ui.checkbox(&mut rule.enabled, tr(Message::PanelEnabled));
    match &mut rule.trigger {
        RuleTrigger::Keyboard(key) => {
            let label = if *capture {
                tr(Message::PanelShortcutsPressKey).to_owned()
            } else if key.key.is_empty() {
                tr(Message::PanelShortcutsCaptureKey).to_owned()
            } else {
                tr_format(
                    Message::PanelShortcutsCaptureCurrentKey,
                    &[("key", &key_text(key))],
                )
            };
            if ui.button(label).clicked() {
                *capture = true;
            }
        }
        RuleTrigger::Activator(event) => {
            panel_choice(
                ui,
                Message::PanelShortcutsEvent,
                event,
                [
                    ActivatorEvent::OnTransitionIn,
                    ActivatorEvent::OnTransitionOut,
                    ActivatorEvent::OnCompletion,
                    ActivatorEvent::OnOverlayIn,
                    ActivatorEvent::OnOverlayOut,
                ],
                activator_label,
            );
        }
    }
    panel_text(ui, Message::PanelShortcutsFunction, &mut rule.function);
    panel_input_choice(
        ui,
        Message::PanelShortcutsInput,
        snapshot,
        &mut rule.input,
        None,
    );
    panel_text(ui, Message::PanelShortcutsValue, &mut rule.value);
    ui.add(
        egui::DragValue::new(&mut rule.duration_ms)
            .range(0..=30_000)
            .prefix(tr(Message::PanelShortcutsDurationPrefix))
            .suffix(" ms"),
    );
    if matches!(rule.trigger, RuleTrigger::Activator(_)) {
        ui.add(
            egui::DragValue::new(&mut rule.delay_ms)
                .prefix(tr(Message::PanelShortcutsDelayPrefix))
                .suffix(" ms"),
        );
    }
    panel_choice(
        ui,
        Message::PanelShortcutsMix,
        &mut rule.mix,
        MixId::ALL,
        |mix| {
            tr(match mix {
                MixId::Main => Message::PanelShortcutsMainMix,
                MixId::Mix2 => Message::PanelShortcutsMix2,
                MixId::Mix3 => Message::PanelShortcutsMix3,
                MixId::Mix4 => Message::PanelShortcutsMix4,
            })
        },
    );
    if rule.enabled
        && matches!(rule.trigger, RuleTrigger::Keyboard(_))
        && rules.iter().any(|existing| {
            existing.id != rule.id && existing.enabled && existing.trigger == rule.trigger
        })
    {
        ui.colored_label(STATUS_WARN, tr(Message::PanelShortcutsDuplicateKey));
    }
    let valid = !rule.function.trim().is_empty()
        && !matches!(&rule.trigger, RuleTrigger::Keyboard(key) if key.key.is_empty());
    ui.horizontal_wrapped(|ui| {
        if ui.button(tr(Message::Cancel)).clicked() {
            *capture = false;
            EditAction::Cancel
        } else if ui
            .add_enabled(
                valid && !*capture,
                egui::Button::new(tr(Message::PanelShortcutsSaveRule)),
            )
            .clicked()
        {
            EditAction::Save
        } else {
            EditAction::Keep
        }
    })
    .inner
}

fn trigger_text(trigger: &RuleTrigger) -> String {
    match trigger {
        RuleTrigger::Keyboard(key) => key_text(key),
        RuleTrigger::Activator(event) => activator_label(*event).to_owned(),
    }
}

fn activator_label(event: ActivatorEvent) -> &'static str {
    tr(match event {
        ActivatorEvent::OnTransitionIn => Message::PanelShortcutsOnTransitionIn,
        ActivatorEvent::OnTransitionOut => Message::PanelShortcutsOnTransitionOut,
        ActivatorEvent::OnCompletion => Message::PanelShortcutsOnCompletion,
        ActivatorEvent::OnOverlayIn => Message::PanelShortcutsOnOverlayIn,
        ActivatorEvent::OnOverlayOut => Message::PanelShortcutsOnOverlayOut,
    })
}

fn key_text(key: &UiKeyEvent) -> String {
    format!(
        "{}{}{}{}{}",
        if key.ctrl { "Ctrl+" } else { "" },
        if key.alt { "Alt+" } else { "" },
        if key.shift { "Shift+" } else { "" },
        if key.meta { "Meta+" } else { "" },
        key.key
    )
}
