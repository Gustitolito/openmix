//! 4-tab Automation & Control dialog: Macros, Shortcuts & Triggers (with
//! MIDI/OSC Learn), Activators, and MIDI/OSC Settings.

use egui::{Color32, RichText, Ui};
use openmix_core::{
    AudioBusId, CoreCommand, DynamicSlot, InputCategory, InputTarget, MacroDefinition, MacroStep,
    MacroStepKind, MidiOscSettings, MixId, OverlayChannel, PersistedActivatorKind,
    PersistedActivatorRule, PersistedActivatorTarget, PersistedInputTriggerKind,
    PersistedKeyModifiers, PersistedMidiMessageKind, PersistedShortcutAction,
    PersistedShortcutRule, PersistedTriggerSource, SlotNumber, StudioSnapshot,
};
use openmix_i18n::Message;
use uuid::Uuid;

use super::settings::{panel_choice, panel_input_choice, panel_input_name};
use crate::app::StudioApp;
use crate::backend::{MidiOscStatusView, UiKeyEvent};
use crate::i18n::{format as tr_format, tr};
use crate::palette::{METER_GREEN, STATUS_WARN};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AutomationTab {
    #[default]
    Macros,
    Shortcuts,
    Activators,
    MidiOsc,
}

#[derive(Debug, Default)]
pub(crate) struct AutomationDraft {
    pub(crate) session_revision: Option<u64>,
    pub(crate) tab: AutomationTab,
    pub(crate) macro_edit: Option<MacroDefinition>,
    pub(crate) macro_error: Option<String>,
    pub(crate) shortcut_query: String,
    pub(crate) shortcut_edit: Option<PersistedShortcutRule>,
    pub(crate) shortcut_error: Option<String>,
    pub(crate) function_filter: String,
    pub(crate) midi_learn: bool,
    pub(crate) osc_learn: bool,
    pub(crate) midi_learn_baseline_seq: Option<u64>,
    pub(crate) osc_learn_baseline_seq: Option<u64>,
    pub(crate) activator_edit: Option<PersistedActivatorRule>,
    pub(crate) activator_error: Option<String>,
    pub(crate) midi_osc_draft: Option<MidiOscSettings>,
    pub(crate) midi_osc_error: Option<String>,
}

impl AutomationDraft {
    /// Clears stale edit drafts whenever the studio session changes (NEW-M3).
    pub(crate) fn sync_session(&mut self, session_revision: u64) {
        if self.session_revision != Some(session_revision) {
            self.session_revision = Some(session_revision);
            self.macro_edit = None;
            self.macro_error = None;
            self.shortcut_edit = None;
            self.shortcut_error = None;
            self.midi_learn = false;
            self.osc_learn = false;
            self.midi_learn_baseline_seq = None;
            self.osc_learn_baseline_seq = None;
            self.activator_edit = None;
            self.activator_error = None;
            self.midi_osc_draft = None;
            self.midi_osc_error = None;
        }
    }

    pub(crate) fn capture_key(&mut self, key: UiKeyEvent) {
        if let Some(rule) = &mut self.shortcut_edit {
            rule.trigger = PersistedTriggerSource::Keyboard {
                key: key.key,
                modifiers: PersistedKeyModifiers {
                    ctrl: key.ctrl,
                    alt: key.alt,
                    shift: key.shift,
                    meta: key.meta,
                },
                global: false,
            };
        }
    }
}

fn category_color(category: InputCategory) -> Color32 {
    match category {
        InputCategory::Red => Color32::from_rgb(0xc7, 0x4b, 0x49),
        InputCategory::Green => Color32::from_rgb(0x54, 0x99, 0x58),
        InputCategory::Blue => Color32::from_rgb(0x4f, 0x86, 0xd6),
        InputCategory::Orange => Color32::from_rgb(0xd9, 0x8a, 0x32),
        InputCategory::Yellow => Color32::from_rgb(0xd9, 0xc3, 0x32),
        InputCategory::Purple => Color32::from_rgb(0x9b, 0x6b, 0xc7),
        InputCategory::Cyan => Color32::from_rgb(0x3d, 0xa8, 0xb8),
        InputCategory::Pink => Color32::from_rgb(0xcc, 0x5c, 0x9a),
        InputCategory::None => Color32::from_rgb(0x70, 0x76, 0x82),
    }
}

const ALL_CATEGORIES: [InputCategory; 9] = [
    InputCategory::None,
    InputCategory::Red,
    InputCategory::Orange,
    InputCategory::Yellow,
    InputCategory::Green,
    InputCategory::Cyan,
    InputCategory::Blue,
    InputCategory::Purple,
    InputCategory::Pink,
];

fn category_label(category: InputCategory) -> &'static str {
    tr(match category {
        InputCategory::None => Message::DesktopNone,
        InputCategory::Red => Message::DesktopRed,
        InputCategory::Orange => Message::DesktopOrange,
        InputCategory::Yellow => Message::DesktopYellow,
        InputCategory::Green => Message::DesktopGreen,
        InputCategory::Cyan => Message::DesktopCyan,
        InputCategory::Blue => Message::DesktopBlue,
        InputCategory::Purple => Message::DesktopPurple,
        InputCategory::Pink => Message::DesktopPink,
    })
}

const ALL_MIDI_KINDS: [PersistedMidiMessageKind; 4] = [
    PersistedMidiMessageKind::NoteOn,
    PersistedMidiMessageKind::NoteOff,
    PersistedMidiMessageKind::ControlChange,
    PersistedMidiMessageKind::PitchBend,
];

fn midi_kind_label(kind: PersistedMidiMessageKind) -> &'static str {
    tr(match kind {
        PersistedMidiMessageKind::NoteOn => Message::MacrosMidiNoteOn,
        PersistedMidiMessageKind::NoteOff => Message::MacrosMidiNoteOff,
        PersistedMidiMessageKind::ControlChange => Message::MacrosMidiCc,
        PersistedMidiMessageKind::PitchBend => Message::MacrosMidiPitchBend,
    })
}

fn input_trigger_label(kind: PersistedInputTriggerKind) -> &'static str {
    match kind {
        PersistedInputTriggerKind::OnTransitionIn => tr(Message::PanelShortcutsOnTransitionIn),
        PersistedInputTriggerKind::OnTransitionOut => tr(Message::PanelShortcutsOnTransitionOut),
        PersistedInputTriggerKind::OnOverlayIn => tr(Message::PanelShortcutsOnOverlayIn),
        PersistedInputTriggerKind::OnOverlayOut => tr(Message::PanelShortcutsOnOverlayOut),
        PersistedInputTriggerKind::OnCompletion => tr(Message::PanelShortcutsOnCompletion),
        PersistedInputTriggerKind::OnAudioThresholdDb { .. } => tr(Message::MacrosThresholdDb),
        PersistedInputTriggerKind::OnSourceConnected => tr(Message::MacrosOnSourceConnected),
        PersistedInputTriggerKind::OnSourceDisconnected => tr(Message::MacrosOnSourceDisconnected),
    }
}

fn mix_label(mix: MixId) -> &'static str {
    tr(match mix {
        MixId::Main => Message::PanelShortcutsMainMix,
        MixId::Mix2 => Message::PanelShortcutsMix2,
        MixId::Mix3 => Message::PanelShortcutsMix3,
        MixId::Mix4 => Message::PanelShortcutsMix4,
    })
}

fn bus_short_label(bus: AudioBusId) -> &'static str {
    match bus {
        AudioBusId::Master => "M",
        AudioBusId::BusA => "A",
        AudioBusId::BusB => "B",
        AudioBusId::BusC => "C",
        AudioBusId::BusD => "D",
        AudioBusId::BusE => "E",
        AudioBusId::BusF => "F",
        AudioBusId::BusG => "G",
    }
}

fn trigger_summary(trigger: &PersistedTriggerSource) -> String {
    match trigger {
        PersistedTriggerSource::Keyboard { key, modifiers, .. } => format!(
            "{}{}{}{}{}",
            if modifiers.ctrl { "Ctrl+" } else { "" },
            if modifiers.alt { "Alt+" } else { "" },
            if modifiers.shift { "Shift+" } else { "" },
            if modifiers.meta { "Meta+" } else { "" },
            key
        ),
        PersistedTriggerSource::Http { endpoint_tag } => format!("HTTP:{endpoint_tag}"),
        PersistedTriggerSource::Tcp { command_tag } => format!("TCP:{command_tag}"),
        PersistedTriggerSource::WebSocket { client_tag } => format!("WS:{client_tag}"),
        PersistedTriggerSource::Midi {
            channel,
            kind,
            number,
            value_match,
            ..
        } => {
            let ch_prefix = tr(Message::MacrosMidiChPrefix);
            let num_prefix = tr(Message::MacrosMidiNumPrefix);
            match value_match {
                Some(val) => format!(
                    "MIDI {ch_prefix}{channel} {} {num_prefix}{number}={val}",
                    midi_kind_label(*kind)
                ),
                None => format!(
                    "MIDI {ch_prefix}{channel} {} {num_prefix}{number}",
                    midi_kind_label(*kind)
                ),
            }
        }
        PersistedTriggerSource::Osc { address } => format!("OSC {address}"),
        PersistedTriggerSource::InputEvent { kind, .. } => input_trigger_label(*kind).to_owned(),
    }
}

fn activator_kind_label(kind: &PersistedActivatorKind) -> String {
    match kind {
        PersistedActivatorKind::InputProgram => tr(Message::MacrosActInputProgram).to_owned(),
        PersistedActivatorKind::InputPreview => tr(Message::MacrosActInputPreview).to_owned(),
        PersistedActivatorKind::InputPlaying => tr(Message::MacrosActInputPlaying).to_owned(),
        PersistedActivatorKind::InputAudio => tr(Message::MacrosActInputAudio).to_owned(),
        PersistedActivatorKind::InputAudioAuto => tr(Message::MacrosActInputAudioAuto).to_owned(),
        PersistedActivatorKind::InputSolo => tr(Message::MacrosActInputSolo).to_owned(),
        PersistedActivatorKind::OverlayActive(ch) => tr_format(
            Message::MacrosActOverlay,
            &[("channel", &ch.number().to_string())],
        ),
        PersistedActivatorKind::FadeToBlack => tr(Message::MacrosActFadeToBlack).to_owned(),
        PersistedActivatorKind::Recording => tr(Message::MacrosActRecording).to_owned(),
        PersistedActivatorKind::Streaming => tr(Message::MacrosActStreaming).to_owned(),
        PersistedActivatorKind::External => tr(Message::MacrosActExternal).to_owned(),
        PersistedActivatorKind::IsoRecording => tr(Message::MacrosActIsoRecording).to_owned(),
        PersistedActivatorKind::Fullscreen => tr(Message::MacrosActFullscreen).to_owned(),
        PersistedActivatorKind::MasterAudio => tr(Message::MacrosActMasterAudio).to_owned(),
        PersistedActivatorKind::BusAudio(bus) => tr_format(
            Message::MacrosActBusAudio,
            &[("bus", bus_short_label(*bus))],
        ),
        PersistedActivatorKind::BusVolume(bus) => tr_format(
            Message::MacrosActBusVolume,
            &[("bus", bus_short_label(*bus))],
        ),
        PersistedActivatorKind::InputVolume => tr(Message::MacrosActInputVolume).to_owned(),
    }
}

fn activator_kind_matches_base(a: &PersistedActivatorKind, b: &PersistedActivatorKind) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn input_target_kind_label(target: Option<&InputTarget>) -> &'static str {
    tr(match target {
        None => Message::MacrosTargetNone,
        Some(InputTarget::Id(_)) => Message::MacrosTargetInput,
        Some(InputTarget::Slot(_)) => Message::MacrosTargetSlot,
        Some(InputTarget::Active) => Message::MacrosTargetActive,
        Some(InputTarget::Preview) => Message::MacrosTargetPreview,
        Some(InputTarget::Title(_)) => Message::MacrosTargetTitle,
        Some(InputTarget::Dynamic(_)) => Message::MacrosTargetDynamic,
    })
}

fn input_target_summary(snapshot: &StudioSnapshot, target: Option<&InputTarget>) -> String {
    match target {
        None => tr(Message::MacrosTargetNone).to_owned(),
        Some(InputTarget::Id(id)) => panel_input_name(snapshot, Some(*id)),
        Some(InputTarget::Slot(slot)) => tr_format(
            Message::MacrosTargetSlotLabel,
            &[("slot", &slot.0.to_string())],
        ),
        Some(InputTarget::Active) => tr(Message::MacrosTargetActive).to_owned(),
        Some(InputTarget::Preview) => tr(Message::MacrosTargetPreview).to_owned(),
        Some(InputTarget::Title(title)) => title.clone(),
        Some(InputTarget::Dynamic(slot)) => tr_format(
            Message::MacrosTargetDynamicLabel,
            &[("slot", &slot.number().to_string())],
        ),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKindChoice {
    None,
    Id,
    Slot,
    Active,
    Preview,
    Title,
    Dynamic,
}

impl TargetKindChoice {
    const ALL: [Self; 7] = [
        Self::None,
        Self::Id,
        Self::Slot,
        Self::Active,
        Self::Preview,
        Self::Title,
        Self::Dynamic,
    ];

    fn of(target: Option<&InputTarget>) -> Self {
        match target {
            None => Self::None,
            Some(InputTarget::Id(_)) => Self::Id,
            Some(InputTarget::Slot(_)) => Self::Slot,
            Some(InputTarget::Active) => Self::Active,
            Some(InputTarget::Preview) => Self::Preview,
            Some(InputTarget::Title(_)) => Self::Title,
            Some(InputTarget::Dynamic(_)) => Self::Dynamic,
        }
    }

    fn label(self) -> &'static str {
        tr(match self {
            Self::None => Message::MacrosTargetNone,
            Self::Id => Message::MacrosTargetInput,
            Self::Slot => Message::MacrosTargetSlot,
            Self::Active => Message::MacrosTargetActive,
            Self::Preview => Message::MacrosTargetPreview,
            Self::Title => Message::MacrosTargetTitle,
            Self::Dynamic => Message::MacrosTargetDynamic,
        })
    }
}

fn input_target_picker(
    ui: &mut Ui,
    id: &str,
    snapshot: &StudioSnapshot,
    target: &mut Option<InputTarget>,
) {
    let mut choice = TargetKindChoice::of(target.as_ref());
    let prev = choice;
    ui.label(tr(Message::MacrosTargetKind));
    egui::ComboBox::from_id_salt(id)
        .selected_text(input_target_kind_label(target.as_ref()))
        .show_ui(ui, |ui| {
            for candidate in TargetKindChoice::ALL {
                ui.selectable_value(&mut choice, candidate, candidate.label());
            }
        });
    if choice != prev {
        *target = match choice {
            TargetKindChoice::None => None,
            TargetKindChoice::Id => snapshot.inputs.first().map(|i| InputTarget::Id(i.id)),
            TargetKindChoice::Slot => Some(InputTarget::Slot(SlotNumber::FIRST)),
            TargetKindChoice::Active => Some(InputTarget::Active),
            TargetKindChoice::Preview => Some(InputTarget::Preview),
            TargetKindChoice::Title => Some(InputTarget::Title(String::new())),
            TargetKindChoice::Dynamic => Some(InputTarget::Dynamic(DynamicSlot::Slot1)),
        };
    }
    match target {
        Some(InputTarget::Id(selected_id)) => {
            let mut input_id = Some(*selected_id);
            panel_input_choice(
                ui,
                Message::PanelShortcutsInput,
                snapshot,
                &mut input_id,
                None,
            );
            if let Some(new_id) = input_id {
                *selected_id = new_id;
            }
        }
        Some(InputTarget::Slot(slot)) => {
            let mut n = slot.0.get();
            if ui
                .add(egui::DragValue::new(&mut n).range(1..=u32::MAX))
                .changed()
                && let Some(valid) = SlotNumber::new(n)
            {
                *slot = valid;
            }
        }
        Some(InputTarget::Title(title)) => {
            ui.add(
                egui::TextEdit::singleline(title)
                    .hint_text(tr(Message::MacrosTargetTitle))
                    .desired_width(110.0),
            );
        }
        Some(InputTarget::Dynamic(dyn_slot)) => {
            egui::ComboBox::from_id_salt(format!("{id}_dyn"))
                .selected_text(tr_format(
                    Message::MacrosTargetDynamicLabel,
                    &[("slot", &dyn_slot.number().to_string())],
                ))
                .show_ui(ui, |ui| {
                    for slot in DynamicSlot::ALL {
                        let label = tr_format(
                            Message::MacrosTargetDynamicLabel,
                            &[("slot", &slot.number().to_string())],
                        );
                        ui.selectable_value(dyn_slot, slot, label);
                    }
                });
        }
        None | Some(InputTarget::Active | InputTarget::Preview) => {}
    }
}

fn format_validation_error(err: &str) -> String {
    tr_format(Message::MacrosValidationError, &[("error", err)])
}

impl StudioApp {
    pub(super) fn automation_dialog(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        self.automation.sync_session(snapshot.session_revision);
        let status = self.backend.midi_osc_status();
        let runtime = self.backend.macro_runtime();

        // Poll MIDI Learn / OSC Learn using monotonic event sequence numbers so
        // pressing the exact same button twice still registers as a new event.
        if self.automation.midi_learn
            && let Some(ev) = &status.last_midi
            && self.automation.midi_learn_baseline_seq != Some(ev.seq)
        {
            if let Some(rule) = &mut self.automation.shortcut_edit {
                rule.trigger = PersistedTriggerSource::Midi {
                    device: Some(ev.device.clone()),
                    channel: ev.channel,
                    kind: ev.kind,
                    number: ev.number,
                    value_match: matches!(
                        ev.kind,
                        PersistedMidiMessageKind::NoteOn | PersistedMidiMessageKind::NoteOff
                    )
                    .then_some(ev.value),
                };
            }
            self.automation.midi_learn = false;
            self.automation.midi_learn_baseline_seq = None;
        }
        if self.automation.osc_learn
            && let Some(ev) = &status.last_osc
            && self.automation.osc_learn_baseline_seq != Some(ev.seq)
        {
            if let Some(rule) = &mut self.automation.shortcut_edit {
                rule.trigger = PersistedTriggerSource::Osc {
                    address: ev.address.clone(),
                };
            }
            self.automation.osc_learn = false;
            self.automation.osc_learn_baseline_seq = None;
        }

        ui.horizontal_wrapped(|ui| {
            for (tab, msg) in [
                (AutomationTab::Macros, Message::MacrosTabTitle),
                (AutomationTab::Shortcuts, Message::MacrosTabShortcuts),
                (AutomationTab::Activators, Message::MacrosTabActivators),
                (AutomationTab::MidiOsc, Message::MacrosTabMidiOsc),
            ] {
                if ui
                    .selectable_value(&mut self.automation.tab, tab, tr(msg))
                    .changed()
                {
                    self.state.modal_key_capture_active = false;
                    self.automation.midi_learn = false;
                    self.automation.osc_learn = false;
                }
            }
        });
        ui.separator();

        match self.automation.tab {
            AutomationTab::Macros => self.macros_tab(ui, snapshot, &runtime.running_macro_ids),
            AutomationTab::Shortcuts => self.shortcuts_tab(ui, snapshot, &status),
            AutomationTab::Activators => self.activators_tab(ui, snapshot, &status),
            AutomationTab::MidiOsc => self.midi_osc_tab(ui, snapshot, &status),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single macro builder form keeps step ordering and save validation colocated"
    )]
    fn macros_tab(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, running_ids: &[Uuid]) {
        if let Some(mut macro_def) = self.automation.macro_edit.take() {
            let functions = self.backend.function_names();
            ui.horizontal(|ui| {
                ui.label(tr(Message::MacrosName));
                ui.text_edit_singleline(&mut macro_def.name);
            });
            ui.horizontal(|ui| {
                ui.label(tr(Message::MacrosDescription));
                ui.text_edit_singleline(&mut macro_def.description);
            });
            ui.horizontal_wrapped(|ui| {
                panel_choice(
                    ui,
                    Message::MacrosCategory,
                    &mut macro_def.category,
                    ALL_CATEGORIES,
                    category_label,
                );
                ui.checkbox(
                    &mut macro_def.allow_concurrent,
                    tr(Message::MacrosAllowConcurrent),
                );
            });
            ui.separator();
            ui.strong(tr(Message::MacrosSteps));
            let mut move_up = None;
            let mut move_down = None;
            let mut remove_idx = None;
            let step_len = macro_def.steps.len();
            for (idx, step) in macro_def.steps.iter_mut().enumerate() {
                ui.group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut step.enabled, format!("#{}", idx + 1));
                        ui.add(
                            egui::TextEdit::singleline(&mut step.label)
                                .hint_text(tr(Message::MacrosStepLabel))
                                .desired_width(120.0),
                        );
                        ui.checkbox(
                            &mut step.continue_on_error,
                            tr(Message::MacrosStepContinueOnError),
                        );
                        if ui
                            .add_enabled(idx > 0, egui::Button::new(tr(Message::MacrosStepUp)))
                            .clicked()
                        {
                            move_up = Some(idx);
                        }
                        if ui
                            .add_enabled(
                                idx + 1 < step_len,
                                egui::Button::new(tr(Message::MacrosStepDown)),
                            )
                            .clicked()
                        {
                            move_down = Some(idx);
                        }
                        if ui.button(tr(Message::PanelDelete)).clicked() {
                            remove_idx = Some(idx);
                        }
                    });
                    match &mut step.kind {
                        MacroStepKind::Wait { duration_ms } => {
                            ui.add(
                                egui::DragValue::new(duration_ms)
                                    .range(0..=openmix_core::MAX_MACRO_WAIT_MS)
                                    .prefix(format!("{}: ", tr(Message::MacrosStepWaitMs)))
                                    .suffix(" ms"),
                            );
                        }
                        MacroStepKind::Function {
                            function,
                            target,
                            value,
                            duration_ms,
                            mix,
                            ..
                        } => {
                            ui.horizontal_wrapped(|ui| {
                                function_picker(
                                    ui,
                                    &format!("macro_step_fn_{idx}"),
                                    function,
                                    &functions,
                                    &mut self.automation.function_filter,
                                );
                                if function.eq_ignore_ascii_case("RunMacro")
                                    || function.eq_ignore_ascii_case("StopMacro")
                                {
                                    macro_value_picker(
                                        ui,
                                        &format!("macro_step_target_macro_{idx}"),
                                        value,
                                        &snapshot.automation.macros,
                                    );
                                } else {
                                    input_target_picker(
                                        ui,
                                        &format!("macro_step_target_{idx}"),
                                        snapshot,
                                        target,
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(value)
                                            .hint_text(tr(Message::MacrosStepValue))
                                            .desired_width(110.0),
                                    );
                                }
                                ui.add(
                                    egui::DragValue::new(duration_ms)
                                        .range(0..=30_000)
                                        .prefix(format!("{}: ", tr(Message::MacrosStepDurationMs)))
                                        .suffix(" ms"),
                                );
                                panel_choice(
                                    ui,
                                    Message::PanelShortcutsMix,
                                    mix,
                                    MixId::ALL,
                                    mix_label,
                                );
                            });
                        }
                    }
                });
            }
            if let Some(i) = move_up {
                macro_def.steps.swap(i, i - 1);
            }
            if let Some(i) = move_down {
                macro_def.steps.swap(i, i + 1);
            }
            if let Some(i) = remove_idx {
                macro_def.steps.remove(i);
            }
            let can_add_step = macro_def.steps.len() < openmix_core::MAX_MACRO_STEPS;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        can_add_step,
                        egui::Button::new(tr(Message::MacrosAddFunctionStep)),
                    )
                    .clicked()
                {
                    macro_def.steps.push(MacroStep {
                        enabled: true,
                        label: String::new(),
                        continue_on_error: false,
                        kind: MacroStepKind::Function {
                            function: "Cut".into(),
                            target: None,
                            value: String::new(),
                            duration_ms: 0,
                            selected_name: None,
                            selected_index: None,
                            mix: MixId::Main,
                            channel: None,
                        },
                    });
                }
                if ui
                    .add_enabled(
                        can_add_step,
                        egui::Button::new(tr(Message::MacrosAddWaitStep)),
                    )
                    .clicked()
                {
                    macro_def.steps.push(MacroStep {
                        enabled: true,
                        label: String::new(),
                        continue_on_error: false,
                        kind: MacroStepKind::Wait { duration_ms: 250 },
                    });
                }
                if !can_add_step {
                    ui.colored_label(
                        STATUS_WARN,
                        tr_format(
                            Message::MacrosStepsLimitReached,
                            &[("max", &openmix_core::MAX_MACRO_STEPS.to_string())],
                        ),
                    );
                }
            });
            ui.separator();
            let validation = macro_def.validate();
            if let Err(err) = &validation {
                ui.colored_label(STATUS_WARN, format_validation_error(&err.to_string()));
            } else if let Some(err) = &self.automation.macro_error {
                ui.colored_label(STATUS_WARN, err);
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr(Message::Cancel)).clicked() {
                    self.automation.macro_edit = None;
                    self.automation.macro_error = None;
                } else if ui
                    .add_enabled(
                        validation.is_ok(),
                        egui::Button::new(tr(Message::MacrosSave)),
                    )
                    .clicked()
                {
                    match self
                        .backend
                        .apply_automation_command(CoreCommand::UpsertMacro {
                            macro_def: macro_def.clone(),
                        }) {
                        Ok(()) => {
                            self.automation.macro_edit = None;
                            self.automation.macro_error = None;
                        }
                        Err(err) => {
                            self.automation.macro_error =
                                Some(format_validation_error(&format!("{err:?}")));
                            self.automation.macro_edit = Some(macro_def);
                        }
                    }
                } else {
                    self.automation.macro_edit = Some(macro_def);
                }
            });
            return;
        }

        ui.horizontal_wrapped(|ui| {
            if ui.button(tr(Message::MacrosAdd)).clicked() {
                self.automation.macro_error = None;
                self.automation.macro_edit = Some(MacroDefinition {
                    id: Uuid::new_v4(),
                    name: String::new(),
                    description: String::new(),
                    category: InputCategory::None,
                    allow_concurrent: false,
                    steps: Vec::new(),
                });
            }
            if !running_ids.is_empty() && ui.button(tr(Message::MacrosStopAll)).clicked() {
                self.backend.stop_all_macros();
            }
        });
        if snapshot.automation.macros.is_empty() {
            ui.label(tr(Message::MacrosEmpty));
            return;
        }
        for macro_def in &snapshot.automation.macros {
            let is_running = running_ids.contains(&macro_def.id);
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(category_color(macro_def.category), "●");
                    ui.strong(&macro_def.name);
                    ui.label(tr_format(
                        Message::MacrosStepCount,
                        &[("count", &macro_def.steps.len().to_string())],
                    ));
                    if is_running {
                        ui.label(
                            RichText::new(tr(Message::MacrosRunning))
                                .color(METER_GREEN)
                                .strong(),
                        );
                    }
                    if is_running {
                        if ui.button(tr(Message::MacrosStop)).clicked() {
                            self.backend.stop_macro(macro_def.id);
                        }
                    } else if ui.button(tr(Message::MacrosRun)).clicked()
                        && let Err(notice) = self.backend.run_macro(macro_def.id)
                    {
                        self.notice(notice);
                    }
                    if ui.button(tr(Message::PanelShortcutsEdit)).clicked() {
                        self.automation.macro_error = None;
                        self.automation.macro_edit = Some(macro_def.clone());
                    }
                    if ui.button(tr(Message::PanelDelete)).clicked()
                        && let Err(notice) = self
                            .backend
                            .apply_automation_command(CoreCommand::RemoveMacro { id: macro_def.id })
                    {
                        self.notice(notice);
                    }
                });
                if !macro_def.description.is_empty() {
                    ui.small(&macro_def.description);
                }
            });
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "shortcut editor combines trigger learn, typed target picker, and validation"
    )]
    fn shortcuts_tab(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        status: &MidiOscStatusView,
    ) {
        if let Some(mut rule) = self.automation.shortcut_edit.take() {
            let functions = self.backend.function_names();
            ui.checkbox(&mut rule.enabled, tr(Message::PanelEnabled));
            ui.horizontal(|ui| {
                ui.label(tr(Message::MacrosName));
                ui.text_edit_singleline(&mut rule.title);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(tr(Message::MacrosTriggerKind));
                let is_kb = matches!(rule.trigger, PersistedTriggerSource::Keyboard { .. });
                let is_midi = matches!(rule.trigger, PersistedTriggerSource::Midi { .. });
                let is_osc = matches!(rule.trigger, PersistedTriggerSource::Osc { .. });
                let is_ev = matches!(rule.trigger, PersistedTriggerSource::InputEvent { .. });
                if ui
                    .selectable_label(is_kb, tr(Message::MacrosTriggerKeyboard))
                    .clicked()
                    && !is_kb
                {
                    rule.trigger = PersistedTriggerSource::Keyboard {
                        key: String::new(),
                        modifiers: PersistedKeyModifiers::default(),
                        global: false,
                    };
                    self.automation.midi_learn = false;
                    self.automation.osc_learn = false;
                }
                if ui
                    .selectable_label(is_midi, tr(Message::MacrosTriggerMidi))
                    .clicked()
                    && !is_midi
                {
                    rule.trigger = PersistedTriggerSource::Midi {
                        device: None,
                        channel: 1,
                        kind: PersistedMidiMessageKind::NoteOn,
                        number: 60,
                        value_match: None,
                    };
                    self.state.modal_key_capture_active = false;
                    self.automation.osc_learn = false;
                }
                if ui
                    .selectable_label(is_osc, tr(Message::MacrosTriggerOsc))
                    .clicked()
                    && !is_osc
                {
                    rule.trigger = PersistedTriggerSource::Osc {
                        address: "/openmix/cut".into(),
                    };
                    self.state.modal_key_capture_active = false;
                    self.automation.midi_learn = false;
                }
                if ui
                    .selectable_label(is_ev, tr(Message::MacrosTriggerInputEvent))
                    .clicked()
                    && !is_ev
                {
                    if let Some(first) = snapshot.inputs.first() {
                        rule.trigger = PersistedTriggerSource::InputEvent {
                            input: first.id,
                            kind: PersistedInputTriggerKind::OnTransitionIn,
                        };
                    }
                    self.state.modal_key_capture_active = false;
                    self.automation.midi_learn = false;
                    self.automation.osc_learn = false;
                }
            });

            match &mut rule.trigger {
                PersistedTriggerSource::Keyboard { key, .. } => {
                    let label = if self.state.modal_key_capture_active {
                        tr(Message::PanelShortcutsPressKey).to_owned()
                    } else if key.is_empty() {
                        tr(Message::PanelShortcutsCaptureKey).to_owned()
                    } else {
                        tr_format(
                            Message::PanelShortcutsCaptureCurrentKey,
                            &[("key", &trigger_summary(&rule.trigger))],
                        )
                    };
                    if ui.button(label).clicked() {
                        self.state.modal_key_capture_active = true;
                    }
                }
                PersistedTriggerSource::Midi {
                    device,
                    channel,
                    kind,
                    number,
                    value_match,
                } => {
                    ui.horizontal_wrapped(|ui| {
                        let learn_label = if self.automation.midi_learn {
                            tr(Message::MacrosMidiLearning)
                        } else {
                            tr(Message::MacrosMidiLearn)
                        };
                        if ui.button(learn_label).clicked() {
                            self.automation.midi_learn = !self.automation.midi_learn;
                            self.automation.midi_learn_baseline_seq =
                                status.last_midi.as_ref().map(|ev| ev.seq);
                        }
                        device_selector(
                            ui,
                            "shortcut_midi_device",
                            Message::MacrosMidiDevice,
                            device,
                            &status.midi_devices.inputs,
                        );
                        ui.add(
                            egui::DragValue::new(channel)
                                .range(1..=16)
                                .prefix(format!("{}: ", tr(Message::MacrosMidiChannel))),
                        );
                        panel_choice(
                            ui,
                            Message::MacrosMidiKind,
                            kind,
                            ALL_MIDI_KINDS,
                            midi_kind_label,
                        );
                        ui.add(
                            egui::DragValue::new(number)
                                .range(0..=127)
                                .prefix(format!("{}: ", tr(Message::MacrosMidiNumber))),
                        );
                        let mut match_on = value_match.is_some();
                        if ui
                            .checkbox(&mut match_on, tr(Message::MacrosMidiValueMatch))
                            .changed()
                        {
                            *value_match = match_on.then_some(127);
                        }
                        if let Some(val) = value_match {
                            ui.add(egui::DragValue::new(val).range(0..=127));
                        }
                    });
                }
                PersistedTriggerSource::Osc { address } => {
                    ui.horizontal_wrapped(|ui| {
                        let learn_label = if self.automation.osc_learn {
                            tr(Message::MacrosOscLearning)
                        } else {
                            tr(Message::MacrosOscLearn)
                        };
                        if ui.button(learn_label).clicked() {
                            self.automation.osc_learn = !self.automation.osc_learn;
                            self.automation.osc_learn_baseline_seq =
                                status.last_osc.as_ref().map(|ev| ev.seq);
                        }
                        ui.label(tr(Message::MacrosOscAddress));
                        ui.text_edit_singleline(address);
                    });
                }
                PersistedTriggerSource::InputEvent { input, kind } => {
                    let mut selected = Some(*input);
                    panel_input_choice(
                        ui,
                        Message::PanelShortcutsInput,
                        snapshot,
                        &mut selected,
                        None,
                    );
                    if let Some(id) = selected {
                        *input = id;
                    }
                    let choices = [
                        PersistedInputTriggerKind::OnTransitionIn,
                        PersistedInputTriggerKind::OnTransitionOut,
                        PersistedInputTriggerKind::OnOverlayIn,
                        PersistedInputTriggerKind::OnOverlayOut,
                        PersistedInputTriggerKind::OnCompletion,
                        PersistedInputTriggerKind::OnAudioThresholdDb {
                            threshold_centi_db: -1800,
                        },
                        PersistedInputTriggerKind::OnSourceConnected,
                        PersistedInputTriggerKind::OnSourceDisconnected,
                    ];
                    panel_choice(
                        ui,
                        Message::PanelShortcutsEvent,
                        kind,
                        choices,
                        input_trigger_label,
                    );
                    if let PersistedInputTriggerKind::OnAudioThresholdDb { threshold_centi_db } =
                        kind
                    {
                        #[expect(
                            clippy::cast_precision_loss,
                            reason = "audio threshold dB UI precision"
                        )]
                        let mut db = *threshold_centi_db as f32 / 100.0;
                        if ui
                            .add(
                                egui::DragValue::new(&mut db)
                                    .range(-90.0..=0.0)
                                    .speed(0.5)
                                    .suffix(" dB"),
                            )
                            .changed()
                        {
                            #[expect(
                                clippy::cast_possible_truncation,
                                reason = "clamped -9000..=0"
                            )]
                            {
                                *threshold_centi_db = (db * 100.0).round() as i32;
                            }
                        }
                    }
                }
                _ => {
                    ui.label(trigger_summary(&rule.trigger));
                }
            }

            ui.separator();
            function_picker(
                ui,
                "shortcut_fn_picker",
                &mut rule.action.function,
                &functions,
                &mut self.automation.function_filter,
            );
            if rule.action.function.eq_ignore_ascii_case("RunMacro")
                || rule.action.function.eq_ignore_ascii_case("StopMacro")
            {
                macro_value_picker(
                    ui,
                    "shortcut_target_macro",
                    &mut rule.action.value,
                    &snapshot.automation.macros,
                );
            } else {
                input_target_picker(
                    ui,
                    "shortcut_target_picker",
                    snapshot,
                    &mut rule.action.target,
                );
                ui.horizontal(|ui| {
                    ui.label(tr(Message::PanelShortcutsValue));
                    ui.text_edit_singleline(&mut rule.action.value);
                });
            }
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::DragValue::new(&mut rule.action.duration_ms)
                        .range(0..=30_000)
                        .prefix(tr(Message::PanelShortcutsDurationPrefix))
                        .suffix(" ms"),
                );
                ui.add(
                    egui::DragValue::new(&mut rule.action.delay_ms)
                        .range(0..=openmix_core::MAX_ACTION_DELAY_MS)
                        .prefix(tr(Message::PanelShortcutsDelayPrefix))
                        .suffix(" ms"),
                );
                panel_choice(
                    ui,
                    Message::PanelShortcutsMix,
                    &mut rule.action.mix,
                    MixId::ALL,
                    mix_label,
                );
            });
            let validation = rule.validate();
            if let Err(err) = &validation {
                ui.colored_label(STATUS_WARN, format_validation_error(&err.to_string()));
            } else if let Some(err) = &self.automation.shortcut_error {
                ui.colored_label(STATUS_WARN, err);
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr(Message::Cancel)).clicked() {
                    self.state.modal_key_capture_active = false;
                    self.automation.midi_learn = false;
                    self.automation.osc_learn = false;
                    self.automation.shortcut_edit = None;
                    self.automation.shortcut_error = None;
                } else if ui
                    .add_enabled(
                        validation.is_ok() && !self.state.modal_key_capture_active,
                        egui::Button::new(tr(Message::PanelShortcutsSaveRule)),
                    )
                    .clicked()
                {
                    if rule.title.trim().is_empty() {
                        rule.title.clone_from(&rule.action.function);
                    }
                    match self.backend.apply_automation_command(
                        CoreCommand::UpsertAutomationShortcut { rule: rule.clone() },
                    ) {
                        Ok(()) => {
                            self.automation.midi_learn = false;
                            self.automation.osc_learn = false;
                            self.automation.shortcut_edit = None;
                            self.automation.shortcut_error = None;
                        }
                        Err(err) => {
                            self.automation.shortcut_error =
                                Some(format_validation_error(&format!("{err:?}")));
                            self.automation.shortcut_edit = Some(rule);
                        }
                    }
                } else {
                    self.automation.shortcut_edit = Some(rule);
                }
            });
            return;
        }

        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.automation.shortcut_query)
                    .hint_text(tr(Message::PanelShortcutsFilter))
                    .desired_width(200.0),
            );
            if ui.button(tr(Message::PanelShortcutsAddShortcut)).clicked() {
                self.automation.shortcut_error = None;
                self.automation.shortcut_edit = Some(PersistedShortcutRule {
                    id: Uuid::new_v4(),
                    title: String::new(),
                    enabled: true,
                    trigger: PersistedTriggerSource::Keyboard {
                        key: String::new(),
                        modifiers: PersistedKeyModifiers::default(),
                        global: false,
                    },
                    action: PersistedShortcutAction {
                        function: "Cut".into(),
                        target: None,
                        value: String::new(),
                        duration_ms: 0,
                        selected_name: None,
                        selected_index: None,
                        mix: MixId::Main,
                        channel: None,
                        delay_ms: 0,
                    },
                });
            }
        });
        let query = self.automation.shortcut_query.trim().to_lowercase();
        egui::ScrollArea::horizontal()
            .id_salt("automation shortcut table scroll")
            .show(ui, |ui| {
                egui::Grid::new("automation shortcut table")
                    .striped(true)
                    .show(ui, |ui| {
                        for h in [
                            tr(Message::PanelShortcutsTrigger),
                            tr(Message::PanelShortcutsFunction),
                            tr(Message::PanelShortcutsInput),
                            tr(Message::PanelShortcutsValue),
                            tr(Message::PanelShortcutsMix),
                            "",
                        ] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for rule in &snapshot.automation.shortcuts {
                            let trig = trigger_summary(&rule.trigger);
                            if !query.is_empty()
                                && !trig.to_lowercase().contains(&query)
                                && !rule.action.function.to_lowercase().contains(&query)
                            {
                                continue;
                            }
                            ui.label(if rule.enabled {
                                trig
                            } else {
                                tr_format(
                                    Message::PanelShortcutsDisabledTrigger,
                                    &[("trigger", &trig)],
                                )
                            });
                            ui.label(&rule.action.function);
                            ui.label(input_target_summary(snapshot, rule.action.target.as_ref()));
                            ui.label(&rule.action.value);
                            ui.label(mix_label(rule.action.mix));
                            ui.horizontal(|ui| {
                                if ui.button(tr(Message::PanelShortcutsEdit)).clicked() {
                                    self.automation.shortcut_error = None;
                                    self.automation.shortcut_edit = Some(rule.clone());
                                }
                                if ui.button(tr(Message::PanelDelete)).clicked()
                                    && let Err(notice) = self.backend.apply_automation_command(
                                        CoreCommand::RemoveAutomationShortcut { id: rule.id },
                                    )
                                {
                                    self.notice(notice);
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "activator editor covers all 17 source kinds, overlay/bus sub-selectors, and MIDI/OSC targets"
    )]
    fn activators_tab(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        status: &MidiOscStatusView,
    ) {
        if let Some(mut rule) = self.automation.activator_edit.take() {
            let kinds = [
                PersistedActivatorKind::InputProgram,
                PersistedActivatorKind::InputPreview,
                PersistedActivatorKind::InputPlaying,
                PersistedActivatorKind::InputAudio,
                PersistedActivatorKind::InputAudioAuto,
                PersistedActivatorKind::InputSolo,
                PersistedActivatorKind::InputVolume,
                PersistedActivatorKind::OverlayActive(OverlayChannel::Channel1),
                PersistedActivatorKind::FadeToBlack,
                PersistedActivatorKind::Recording,
                PersistedActivatorKind::Streaming,
                PersistedActivatorKind::External,
                PersistedActivatorKind::IsoRecording,
                PersistedActivatorKind::Fullscreen,
                PersistedActivatorKind::MasterAudio,
                PersistedActivatorKind::BusAudio(AudioBusId::BusA),
                PersistedActivatorKind::BusVolume(AudioBusId::BusA),
            ];
            ui.horizontal_wrapped(|ui| {
                ui.label(tr(Message::MacrosActivatorSource));
                egui::ComboBox::from_id_salt("activator_kind")
                    .selected_text(activator_kind_label(&rule.kind))
                    .show_ui(ui, |ui| {
                        for k in kinds {
                            let label = activator_kind_label(&k);
                            let selected = activator_kind_matches_base(&rule.kind, &k);
                            if ui.selectable_label(selected, label).clicked() && !selected {
                                rule.kind = k;
                            }
                        }
                    });
                match &mut rule.kind {
                    PersistedActivatorKind::OverlayActive(ch) => {
                        ui.label(tr(Message::MacrosOverlayChannel));
                        egui::ComboBox::from_id_salt("activator_overlay_channel")
                            .selected_text(tr_format(
                                Message::MacrosActOverlay,
                                &[("channel", &ch.number().to_string())],
                            ))
                            .show_ui(ui, |ui| {
                                for candidate in OverlayChannel::ALL {
                                    let label = tr_format(
                                        Message::MacrosActOverlay,
                                        &[("channel", &candidate.number().to_string())],
                                    );
                                    ui.selectable_value(ch, candidate, label);
                                }
                            });
                    }
                    PersistedActivatorKind::BusAudio(bus)
                    | PersistedActivatorKind::BusVolume(bus) => {
                        ui.label(tr(Message::MacrosAudioBus));
                        egui::ComboBox::from_id_salt("activator_audio_bus")
                            .selected_text(bus_short_label(*bus))
                            .show_ui(ui, |ui| {
                                for candidate in AudioBusId::ALL {
                                    ui.selectable_value(bus, candidate, bus_short_label(candidate));
                                }
                            });
                    }
                    _ => {}
                }
                panel_input_choice(
                    ui,
                    Message::PanelShortcutsInput,
                    snapshot,
                    &mut rule.input,
                    None,
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(tr(Message::MacrosActivatorTarget));
                let is_osc = matches!(rule.target, PersistedActivatorTarget::OscOut { .. });
                if ui
                    .selectable_label(!is_osc, tr(Message::MacrosActivatorMidiOut))
                    .clicked()
                    && is_osc
                {
                    rule.target = PersistedActivatorTarget::MidiOut {
                        device: None,
                        channel: 1,
                        kind: PersistedMidiMessageKind::NoteOn,
                        number: 60,
                        on_value: 127,
                        off_value: 0,
                    };
                }
                if ui
                    .selectable_label(is_osc, tr(Message::MacrosActivatorOscOut))
                    .clicked()
                    && !is_osc
                {
                    rule.target = PersistedActivatorTarget::OscOut {
                        target_addr: "127.0.0.1:9001".into(),
                        address: "/openmix/tally".into(),
                    };
                }
            });
            match &mut rule.target {
                PersistedActivatorTarget::MidiOut {
                    device,
                    channel,
                    kind,
                    number,
                    on_value,
                    off_value,
                } => {
                    ui.horizontal_wrapped(|ui| {
                        device_selector(
                            ui,
                            "activator_midi_device",
                            Message::MacrosMidiDevice,
                            device,
                            &status.midi_devices.outputs,
                        );
                        ui.add(
                            egui::DragValue::new(channel)
                                .range(1..=16)
                                .prefix(format!("{}: ", tr(Message::MacrosMidiChPrefix))),
                        );
                        panel_choice(
                            ui,
                            Message::MacrosMidiKind,
                            kind,
                            ALL_MIDI_KINDS,
                            midi_kind_label,
                        );
                        ui.add(
                            egui::DragValue::new(number)
                                .range(0..=127)
                                .prefix(format!("{}: ", tr(Message::MacrosMidiNumPrefix))),
                        );
                        ui.add(
                            egui::DragValue::new(on_value)
                                .range(0..=127)
                                .prefix(format!("{}: ", tr(Message::MacrosActivatorOnVal))),
                        );
                        ui.add(
                            egui::DragValue::new(off_value)
                                .range(0..=127)
                                .prefix(format!("{}: ", tr(Message::MacrosActivatorOffVal))),
                        );
                    });
                }
                PersistedActivatorTarget::OscOut {
                    target_addr,
                    address,
                } => {
                    ui.horizontal(|ui| {
                        ui.label(tr(Message::MacrosActivatorTargetAddr));
                        ui.text_edit_singleline(target_addr);
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr(Message::MacrosOscAddress));
                        ui.text_edit_singleline(address);
                    });
                }
            }
            let validation = rule.validate(snapshot.automation.midi_osc.allow_remote_osc);
            if let Err(err) = &validation {
                ui.colored_label(STATUS_WARN, format_validation_error(&err.to_string()));
            } else if let Some(err) = &self.automation.activator_error {
                ui.colored_label(STATUS_WARN, err);
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr(Message::Cancel)).clicked() {
                    self.automation.activator_edit = None;
                    self.automation.activator_error = None;
                } else if ui
                    .add_enabled(
                        validation.is_ok(),
                        egui::Button::new(tr(Message::PanelShortcutsSaveRule)),
                    )
                    .clicked()
                {
                    match self.backend.apply_automation_command(
                        CoreCommand::UpsertAutomationActivator { rule: rule.clone() },
                    ) {
                        Ok(()) => {
                            self.automation.activator_edit = None;
                            self.automation.activator_error = None;
                        }
                        Err(err) => {
                            self.automation.activator_error =
                                Some(format_validation_error(&format!("{err:?}")));
                            self.automation.activator_edit = Some(rule);
                        }
                    }
                } else {
                    self.automation.activator_edit = Some(rule);
                }
            });
            return;
        }

        if ui.button(tr(Message::MacrosAddActivator)).clicked() {
            self.automation.activator_error = None;
            self.automation.activator_edit = Some(PersistedActivatorRule {
                id: Uuid::new_v4(),
                kind: PersistedActivatorKind::Recording,
                input: None,
                target: PersistedActivatorTarget::OscOut {
                    target_addr: "127.0.0.1:9001".into(),
                    address: "/openmix/recording".into(),
                },
            });
        }
        if snapshot.automation.activators.is_empty() {
            ui.label(tr(Message::MacrosActivatorsEmpty));
            return;
        }
        let ch_prefix = tr(Message::MacrosMidiChPrefix);
        let num_prefix = tr(Message::MacrosMidiNumPrefix);
        for rule in &snapshot.automation.activators {
            ui.horizontal_wrapped(|ui| {
                ui.strong(activator_kind_label(&rule.kind));
                if let Some(id) = rule.input {
                    ui.label(panel_input_name(snapshot, Some(id)));
                }
                let target_desc = match &rule.target {
                    PersistedActivatorTarget::MidiOut {
                        channel,
                        kind,
                        number,
                        ..
                    } => format!(
                        "MIDI {ch_prefix}{channel} {} {num_prefix}{number}",
                        midi_kind_label(*kind)
                    ),
                    PersistedActivatorTarget::OscOut {
                        target_addr,
                        address,
                    } => format!("OSC {target_addr}{address}"),
                };
                ui.label(target_desc);
                if ui.button(tr(Message::PanelShortcutsEdit)).clicked() {
                    self.automation.activator_error = None;
                    self.automation.activator_edit = Some(rule.clone());
                }
                if ui.button(tr(Message::PanelDelete)).clicked()
                    && let Err(notice) = self.backend.apply_automation_command(
                        CoreCommand::RemoveAutomationActivator { id: rule.id },
                    )
                {
                    self.notice(notice);
                }
            });
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "MIDI/OSC settings tab keeps bind status, errors, device pickers, and monitor together"
    )]
    fn midi_osc_tab(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, status: &MidiOscStatusView) {
        let draft = self
            .automation
            .midi_osc_draft
            .get_or_insert_with(|| snapshot.automation.midi_osc.clone());
        ui.checkbox(&mut draft.osc_enabled, tr(Message::MacrosOscEnabled));
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::MacrosOscHost));
            ui.add(egui::TextEdit::singleline(&mut draft.osc_listen_host).desired_width(140.0));
            ui.label(tr(Message::MacrosOscPort));
            ui.add(egui::DragValue::new(&mut draft.osc_listen_port).range(0..=65535));
        });
        ui.checkbox(
            &mut draft.allow_remote_osc,
            tr(Message::MacrosOscAllowRemote),
        );
        if draft.allow_remote_osc {
            ui.colored_label(STATUS_WARN, tr(Message::MacrosOscRemoteWarning));
        }
        ui.label(format!(
            "{}: {}",
            tr(Message::MacrosOscBoundAddr),
            status
                .osc_bound_addr
                .as_deref()
                .unwrap_or_else(|| tr(Message::MacrosOscInactive))
        ));
        if let Some(err) = &status.osc_error {
            ui.colored_label(
                STATUS_WARN,
                tr_format(Message::MacrosBackendErrorOsc, &[("error", err)]),
            );
        }

        ui.separator();
        ui.checkbox(&mut draft.midi_enabled, tr(Message::MacrosMidiEnabled));
        if !status.midi_devices.available {
            ui.colored_label(STATUS_WARN, tr(Message::MacrosMidiUnavailable));
        }
        if let Some(err) = &status.midi_error {
            ui.colored_label(
                STATUS_WARN,
                tr_format(Message::MacrosBackendErrorMidi, &[("error", err)]),
            );
        }
        ui.horizontal_wrapped(|ui| {
            device_selector(
                ui,
                "midi_in_device",
                Message::MacrosMidiInput,
                &mut draft.midi_input_device,
                &status.midi_devices.inputs,
            );
            device_selector(
                ui,
                "midi_out_device",
                Message::MacrosMidiOutput,
                &mut draft.midi_output_device,
                &status.midi_devices.outputs,
            );
            if ui.button(tr(Message::MacrosMidiRescan)).clicked() {
                let _ = self.backend.rescan_midi();
            }
        });

        let validation = draft.validate();
        if let Err(err) = &validation {
            ui.colored_label(STATUS_WARN, format_validation_error(&err.to_string()));
        } else if let Some(err) = &self.automation.midi_osc_error {
            ui.colored_label(STATUS_WARN, err);
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    validation.is_ok(),
                    egui::Button::new(tr(Message::MacrosApplySettings)),
                )
                .clicked()
            {
                let settings = draft.clone();
                match self
                    .backend
                    .apply_automation_command(CoreCommand::SetMidiOscSettings { settings })
                {
                    Ok(()) => self.automation.midi_osc_error = None,
                    Err(err) => {
                        self.automation.midi_osc_error =
                            Some(format_validation_error(&format!("{err:?}")));
                    }
                }
            }
        });

        ui.separator();
        ui.strong(tr(Message::MacrosActivityMonitor));
        let ch_prefix = tr(Message::MacrosMidiChPrefix);
        let num_prefix = tr(Message::MacrosMidiNumPrefix);
        let val_prefix = tr(Message::MacrosMidiValPrefix);
        let last_midi = status.last_midi.as_ref().map_or_else(
            || tr(Message::MacrosActivityNone).to_owned(),
            |m| {
                format!(
                    "{} {ch_prefix}{} {} {num_prefix}{} {val_prefix}={}",
                    m.device,
                    m.channel,
                    midi_kind_label(m.kind),
                    m.number,
                    m.value
                )
            },
        );
        let last_osc = status.last_osc.as_ref().map_or_else(
            || tr(Message::MacrosActivityNone).to_owned(),
            |o| {
                format!(
                    "{} {} {}",
                    o.source,
                    o.address,
                    o.value_display.as_deref().unwrap_or("")
                )
            },
        );
        ui.label(format!("{}: {last_midi}", tr(Message::MacrosLastMidi)));
        ui.label(format!("{}: {last_osc}", tr(Message::MacrosLastOsc)));
    }
}

fn device_selector(
    ui: &mut Ui,
    id: &str,
    label: Message,
    selected: &mut Option<String>,
    devices: &[String],
) {
    ui.label(tr(label));
    let current = selected
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| tr(Message::MacrosMidiAny));
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .show_ui(ui, |ui| {
            ui.selectable_value(selected, None, tr(Message::MacrosMidiAny));
            for dev in devices {
                ui.selectable_value(selected, Some(dev.clone()), dev);
            }
        });
}

fn function_picker(
    ui: &mut Ui,
    id: &str,
    selected: &mut String,
    functions: &[String],
    filter: &mut String,
) {
    ui.label(tr(Message::MacrosStepFunction));
    egui::ComboBox::from_id_salt(id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .selected_text(if selected.is_empty() {
            "Cut"
        } else {
            selected.as_str()
        })
        .show_ui(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(filter)
                    .hint_text(tr(Message::MacrosFunctionSearch))
                    .desired_width(160.0),
            );
            let q = filter.trim().to_lowercase();
            if functions.is_empty() {
                ui.text_edit_singleline(selected);
                return;
            }
            for name in functions {
                if (q.is_empty() || name.to_lowercase().contains(&q))
                    && ui.selectable_value(selected, name.clone(), name).clicked()
                {
                    ui.close();
                }
            }
        });
}

fn macro_value_picker(ui: &mut Ui, id: &str, value: &mut String, macros: &[MacroDefinition]) {
    let selected_name = Uuid::parse_str(value.trim())
        .ok()
        .and_then(|uid| macros.iter().find(|m| m.id == uid))
        .map_or(value.as_str(), |m| m.name.as_str());
    ui.label(tr(Message::MacrosMacroSelect));
    egui::ComboBox::from_id_salt(id)
        .selected_text(if selected_name.is_empty() {
            "—"
        } else {
            selected_name
        })
        .show_ui(ui, |ui| {
            for m in macros {
                ui.selectable_value(value, m.id.to_string(), &m.name);
            }
        });
}
