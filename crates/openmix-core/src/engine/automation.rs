//! Engine command handlers for persisted macros, shortcuts, activators, and
//! MIDI/OSC transport settings.

use uuid::Uuid;

use crate::automation::{
    AutomationConfig, MAX_ACTIVATOR_RULES, MAX_MACROS, MAX_SHORTCUT_RULES, MacroDefinition,
    MidiOscSettings, PersistedActivatorRule, PersistedShortcutRule, PersistedTriggerSource,
};
use crate::command::CoreCommand;
use crate::error::CoreError;
use crate::event::StudioEventKind;

use super::tx::Tx;
use super::{Dispatch, StudioEngine};

impl StudioEngine {
    pub(super) fn dispatch_automation(
        &mut self,
        cmd: CoreCommand,
        tx: &mut Tx,
    ) -> Result<Dispatch, CoreError> {
        match cmd {
            CoreCommand::UpsertMacro { macro_def } => self.upsert_macro(macro_def, tx)?,
            CoreCommand::RemoveMacro { id } => self.remove_macro(id, tx),
            CoreCommand::UpsertAutomationShortcut { rule } => {
                self.upsert_automation_shortcut(rule, tx)?;
            }
            CoreCommand::RemoveAutomationShortcut { id } => {
                self.remove_automation_shortcut(id, tx);
            }
            CoreCommand::UpsertAutomationActivator { rule } => {
                self.upsert_automation_activator(rule, tx)?;
            }
            CoreCommand::RemoveAutomationActivator { id } => {
                self.remove_automation_activator(id, tx);
            }
            CoreCommand::SetMidiOscSettings { settings } => {
                self.set_midi_osc_settings(settings, tx)?;
            }
            CoreCommand::ReplaceAutomationConfig { config } => {
                self.replace_automation_config(config, tx)?;
            }
            other => return Ok(Dispatch::Unhandled(other)),
        }
        Ok(Dispatch::Handled)
    }

    fn upsert_macro(&mut self, macro_def: MacroDefinition, tx: &mut Tx) -> Result<(), CoreError> {
        macro_def.validate()?;
        if self
            .state
            .automation
            .shortcuts
            .iter()
            .any(|item| item.id == macro_def.id)
            || self
                .state
                .automation
                .activators
                .iter()
                .any(|item| item.id == macro_def.id)
        {
            return Err(CoreError::InvalidParameter {
                field: "automation.macros.id",
                detail: "duplicate automation id across macros/shortcuts/activators".into(),
            });
        }
        let macros = &mut self.state.automation.macros;
        if let Some(existing) = macros.iter_mut().find(|item| item.id == macro_def.id) {
            if *existing != macro_def {
                *existing = macro_def;
                tx.event(StudioEventKind::AutomationUpdated);
                tx.dirty();
            }
            return Ok(());
        }
        if macros.len() >= MAX_MACROS {
            return Err(CoreError::InvalidParameter {
                field: "automation.macros",
                detail: format!("at most {MAX_MACROS} macros"),
            });
        }
        macros.push(macro_def);
        tx.event(StudioEventKind::AutomationUpdated);
        tx.dirty();
        Ok(())
    }

    fn remove_macro(&mut self, id: Uuid, tx: &mut Tx) {
        let macros = &mut self.state.automation.macros;
        let old_len = macros.len();
        macros.retain(|item| item.id != id);
        if macros.len() != old_len {
            tx.event(StudioEventKind::AutomationUpdated);
            tx.dirty();
        }
    }

    fn upsert_automation_shortcut(
        &mut self,
        rule: PersistedShortcutRule,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        rule.validate()?;
        if let PersistedTriggerSource::InputEvent { input, .. } = rule.trigger {
            self.require_input(input)?;
        }
        if self
            .state
            .automation
            .macros
            .iter()
            .any(|item| item.id == rule.id)
            || self
                .state
                .automation
                .activators
                .iter()
                .any(|item| item.id == rule.id)
        {
            return Err(CoreError::InvalidParameter {
                field: "automation.shortcuts.id",
                detail: "duplicate automation id across macros/shortcuts/activators".into(),
            });
        }
        let shortcuts = &mut self.state.automation.shortcuts;
        if let Some(existing) = shortcuts.iter_mut().find(|item| item.id == rule.id) {
            if *existing != rule {
                *existing = rule;
                tx.event(StudioEventKind::AutomationUpdated);
                tx.dirty();
            }
            return Ok(());
        }
        if shortcuts.len() >= MAX_SHORTCUT_RULES {
            return Err(CoreError::InvalidParameter {
                field: "automation.shortcuts",
                detail: format!("at most {MAX_SHORTCUT_RULES} shortcuts"),
            });
        }
        shortcuts.push(rule);
        tx.event(StudioEventKind::AutomationUpdated);
        tx.dirty();
        Ok(())
    }

    fn remove_automation_shortcut(&mut self, id: Uuid, tx: &mut Tx) {
        let shortcuts = &mut self.state.automation.shortcuts;
        let old_len = shortcuts.len();
        shortcuts.retain(|item| item.id != id);
        if shortcuts.len() != old_len {
            tx.event(StudioEventKind::AutomationUpdated);
            tx.dirty();
        }
    }

    fn upsert_automation_activator(
        &mut self,
        rule: PersistedActivatorRule,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        rule.validate(self.state.automation.midi_osc.allow_remote_osc)?;
        if let Some(input) = rule.input {
            self.require_input(input)?;
        }
        if self
            .state
            .automation
            .macros
            .iter()
            .any(|item| item.id == rule.id)
            || self
                .state
                .automation
                .shortcuts
                .iter()
                .any(|item| item.id == rule.id)
        {
            return Err(CoreError::InvalidParameter {
                field: "automation.activators.id",
                detail: "duplicate automation id across macros/shortcuts/activators".into(),
            });
        }
        let activators = &mut self.state.automation.activators;
        if let Some(existing) = activators.iter_mut().find(|item| item.id == rule.id) {
            if *existing != rule {
                *existing = rule;
                tx.event(StudioEventKind::AutomationUpdated);
                tx.dirty();
            }
            return Ok(());
        }
        if activators.len() >= MAX_ACTIVATOR_RULES {
            return Err(CoreError::InvalidParameter {
                field: "automation.activators",
                detail: format!("at most {MAX_ACTIVATOR_RULES} activators"),
            });
        }
        activators.push(rule);
        tx.event(StudioEventKind::AutomationUpdated);
        tx.dirty();
        Ok(())
    }

    fn remove_automation_activator(&mut self, id: Uuid, tx: &mut Tx) {
        let activators = &mut self.state.automation.activators;
        let old_len = activators.len();
        activators.retain(|item| item.id != id);
        if activators.len() != old_len {
            tx.event(StudioEventKind::AutomationUpdated);
            tx.dirty();
        }
    }

    fn set_midi_osc_settings(
        &mut self,
        settings: MidiOscSettings,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        settings.validate()?;
        if !settings.allow_remote_osc {
            for rule in &self.state.automation.activators {
                rule.validate(false)?;
            }
        }
        if self.state.automation.midi_osc != settings {
            self.state.automation.midi_osc = settings;
            tx.event(StudioEventKind::AutomationUpdated);
            tx.dirty();
        }
        Ok(())
    }

    fn replace_automation_config(
        &mut self,
        config: AutomationConfig,
        tx: &mut Tx,
    ) -> Result<(), CoreError> {
        config.validate()?;
        config.validate_input_refs(|id| self.require_input(id).map(|_| ()))?;
        if self.state.automation != config {
            self.state.automation = config;
            tx.event(StudioEventKind::AutomationUpdated);
            tx.dirty();
        }
        Ok(())
    }
}
