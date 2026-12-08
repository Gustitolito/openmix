use egui::Ui;
use openmix_core::{MixId, StudioSnapshot};

use super::{input_choice, input_name, text};
use crate::app::StudioApp;
use crate::backend::{ActivatorEvent, RuleTrigger, ShortcutEdit, ShortcutRule, UiKeyEvent};
use crate::deck::choose;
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
        let rules = self.backend.shortcut_rules();
        ui.horizontal(|ui| {
            for (view, label) in [(false, "Shortcuts"), (true, "Triggers / Activators")] {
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

    fn shortcut_table(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, rules: &[ShortcutRule]) {
        text(ui, "Filter", &mut self.shortcuts.query);
        let query = self.shortcuts.query.trim().to_lowercase();
        let activators = self.shortcuts.activators;
        egui::Grid::new("shortcut table")
            .striped(true)
            .show(ui, |ui| {
                for heading in ["Trigger", "Function", "Input", "Value", "Time", "Mix", ""] {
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
                        format!("{trigger} (disabled)")
                    });
                    ui.label(&rule.function);
                    ui.label(input_name(snapshot, rule.input));
                    ui.label(&rule.value);
                    ui.label(format!(
                        "{} ms",
                        if activators {
                            rule.delay_ms
                        } else {
                            rule.duration_ms
                        }
                    ));
                    ui.label(format!("M{}", rule.mix.index() + 1));
                    ui.horizontal(|ui| {
                        if ui.button("Edit").clicked() {
                            self.shortcuts.rule = Some(rule.clone());
                        }
                        if let Some(id) = rule.id
                            && ui.button("Delete").clicked()
                            && let Err(notice) =
                                self.backend.apply_shortcut_edit(ShortcutEdit::Remove(id))
                        {
                            self.notice(notice);
                        }
                    });
                    ui.end_row();
                }
            });
        if ui
            .button(if activators {
                "Add Trigger"
            } else {
                "Add Shortcut"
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
    ui.checkbox(&mut rule.enabled, "Enabled");
    match &mut rule.trigger {
        RuleTrigger::Keyboard(key) => {
            let label = if *capture {
                "Press a key · Escape cancels".to_owned()
            } else if key.key.is_empty() {
                "Capture Key".to_owned()
            } else {
                format!("Capture Key · {}", key_text(key))
            };
            if ui.button(label).clicked() {
                *capture = true;
            }
        }
        RuleTrigger::Activator(event) => {
            choose(
                ui,
                "Event",
                event,
                &[
                    ActivatorEvent::OnTransitionIn,
                    ActivatorEvent::OnTransitionOut,
                    ActivatorEvent::OnCompletion,
                    ActivatorEvent::OnOverlayIn,
                    ActivatorEvent::OnOverlayOut,
                ],
            );
        }
    }
    text(ui, "Function", &mut rule.function);
    input_choice(ui, "Input", snapshot, &mut rule.input, None);
    text(ui, "Value", &mut rule.value);
    ui.add(
        egui::DragValue::new(&mut rule.duration_ms)
            .range(0..=30_000)
            .prefix("Duration ")
            .suffix(" ms"),
    );
    if matches!(rule.trigger, RuleTrigger::Activator(_)) {
        ui.add(
            egui::DragValue::new(&mut rule.delay_ms)
                .prefix("Delay ")
                .suffix(" ms"),
        );
    }
    choose(ui, "Mix", &mut rule.mix, &MixId::ALL);
    if rule.enabled
        && matches!(rule.trigger, RuleTrigger::Keyboard(_))
        && rules.iter().any(|existing| {
            existing.id != rule.id && existing.enabled && existing.trigger == rule.trigger
        })
    {
        ui.colored_label(STATUS_WARN, "An enabled rule already uses this key");
    }
    let valid = !rule.function.trim().is_empty()
        && !matches!(&rule.trigger, RuleTrigger::Keyboard(key) if key.key.is_empty());
    ui.horizontal(|ui| {
        if ui.button("Cancel").clicked() {
            *capture = false;
            EditAction::Cancel
        } else if ui
            .add_enabled(valid && !*capture, egui::Button::new("Save Rule"))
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
        RuleTrigger::Activator(event) => format!("{event:?}"),
    }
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
