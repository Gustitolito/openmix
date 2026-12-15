mod add;
mod browser;
mod call;
mod data;
mod output;
pub(crate) mod ptz;
mod replay;
mod settings;
mod shortcuts;
mod title;

pub(crate) use add::AddInputDraft;
pub(crate) use browser::BrowserDraft;
pub(crate) use data::DataDraft;
pub(crate) use output::{route_choice, route_name};
pub(crate) use ptz::PtzDraft;
pub(crate) use replay::ReplayDraft;
pub(crate) use settings::{crop_fields, transform_fields};
pub(crate) use shortcuts::ShortcutDraft;
pub(crate) use title::TitleDraft;

use egui::{Context, Ui};
use openmix_core::{CoreCommand, InputId, StudioSnapshot};

use crate::app::StudioApp;
use crate::backend::ActiveModal;

impl StudioApp {
    pub(crate) fn modals(&mut self, ctx: &Context, snapshot: &StudioSnapshot) {
        let Some(modal) = self.state.open_modal else {
            return;
        };
        let title = match modal {
            ActiveModal::AddInput => "Add Input",
            ActiveModal::Ptz { .. } => "PTZ Controller",
            ActiveModal::Browser { .. } => "Web Browser Controls",
            ActiveModal::TitleEditor { .. } => "Title Editor",
            ActiveModal::DataSources => "Data Sources",
            ActiveModal::ReplayController => "Replay Controller",
            ActiveModal::CallManager { .. } => "Call Manager",
            ActiveModal::InputSettings { .. } => "Input Settings",
            ActiveModal::BusDsp { .. } => "Bus DSP",
            ActiveModal::OutputSettings(_) => "Output Settings",
            ActiveModal::ShortcutsAndTriggers => "Shortcuts & Triggers",
            ActiveModal::ConfirmDirtyPreset => "Unsaved Preset",
            ActiveModal::ConfirmInterrupt | ActiveModal::ProtectedInput => {
                crate::i18n::tr(openmix_i18n::Message::GuardTitle)
            }
            ActiveModal::ConfirmRemoveOnAir { .. } => "Remove Live Input",
            ActiveModal::About => "About OpenMix",
        };
        let mut open = true;
        egui::Window::new(title)
            .id(egui::Id::unique(("studio modal", title)))
            .default_width(match modal {
                ActiveModal::TitleEditor { .. } | ActiveModal::Browser { .. } => 620.0,
                ActiveModal::DataSources => 680.0,
                ActiveModal::ReplayController => 760.0,
                _ => 540.0,
            })
            .default_height(
                match modal {
                    ActiveModal::TitleEditor { .. } => 920.0_f32,
                    ActiveModal::DataSources => 720.0,
                    ActiveModal::ReplayController => 840.0,
                    ActiveModal::AddInput
                    | ActiveModal::Browser { .. }
                    | ActiveModal::OutputSettings(
                        crate::backend::OutputSettingsTab::ExternalFullscreen,
                    ) => 640.0,
                    _ => 420.0,
                }
                .min((ctx.content_rect().height() - 24.0).max(120.0)),
            )
            .constrain(true)
            .open(&mut open)
            .show(ctx, |ui| {
                if matches!(modal, ActiveModal::TitleEditor { .. }) {
                    self.modal_body(ui, snapshot, modal);
                    return;
                }
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 95.0).max(120.0))
                    .show(ui, |ui| {
                        self.modal_body(ui, snapshot, modal);
                    });
            });
        if !open {
            self.state.open_modal = None;
            self.state.modal_key_capture_active = false;
            if matches!(
                modal,
                ActiveModal::ConfirmDirtyPreset | ActiveModal::ConfirmInterrupt
            ) {
                self.cancel_guard();
            }
        }
    }

    fn modal_body(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, modal: ActiveModal) {
        match modal {
            ActiveModal::ConfirmInterrupt | ActiveModal::ProtectedInput => {
                self.interrupt_dialog(ui, modal)
            }
            ActiveModal::AddInput => self.add_modal(ui, snapshot),
            ActiveModal::Ptz { input_id } => self.ptz_controller(ui, snapshot, input_id),
            ActiveModal::Browser { input_id } => self.browser_controls(ui, snapshot, input_id),
            ActiveModal::TitleEditor { input_id } => self.title_editor(ui, snapshot, input_id),
            ActiveModal::DataSources => self.data_sources(ui, snapshot),
            ActiveModal::ReplayController => self.replay_controller(ui, snapshot),
            ActiveModal::CallManager { input_id } => self.call_manager(ui, snapshot, input_id),
            ActiveModal::InputSettings { input_id, tab } => {
                self.input_settings(ui, snapshot, input_id, tab);
            }
            ActiveModal::BusDsp { bus } => self.bus_dsp(ui, snapshot, bus),
            ActiveModal::OutputSettings(tab) => self.output_settings(ui, snapshot, tab),
            ActiveModal::ShortcutsAndTriggers => self.shortcut_settings(ui, snapshot),
            ActiveModal::ConfirmDirtyPreset => {
                ui.label("Save changes to the current preset?");
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        self.state.open_modal = None;
                        self.save(false);
                    }
                    if ui.button("Don't Save").clicked() {
                        self.state.open_modal = None;
                        if let Some(action) = self.state.pending_preset_action.take() {
                            self.perform_preset(action);
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        self.state.open_modal = None;
                        self.cancel_guard();
                    }
                });
            }
            ActiveModal::ConfirmRemoveOnAir { input_id } => {
                ui.label(format!(
                    "Remove {} from the rack and all outputs?",
                    input_name(snapshot, Some(input_id))
                ));
                ui.horizontal(|ui| {
                    if ui.button("Remove Input").clicked()
                        && self.core(CoreCommand::RemoveInput { id: input_id })
                    {
                        self.state.open_modal = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.state.open_modal = None;
                    }
                });
            }
            ActiveModal::About => {
                ui.heading("OpenMix");
                ui.label("Live video production studio | Apache-2.0");
                ui.add(
                    egui::Slider::new(&mut self.state.ui_scale, 0.85..=1.50)
                        .text("Interface scale"),
                );
                ui.checkbox(
                    &mut self.state.double_click_cuts,
                    "Double-click card to cut",
                );
            }
        }
    }
}

fn input_name(snapshot: &StudioSnapshot, value: Option<InputId>) -> String {
    value.and_then(|id| snapshot.input_by_id(id)).map_or_else(
        || "None".to_owned(),
        |input| format!("#{} {}", input.slot.get(), input.title),
    )
}

fn input_choice(
    ui: &mut Ui,
    label: &str,
    snapshot: &StudioSnapshot,
    input: &mut Option<InputId>,
    exclude: Option<InputId>,
) -> bool {
    let previous = *input;
    egui::ComboBox::from_label(label)
        .selected_text(input_name(snapshot, *input))
        .show_ui(ui, |ui| {
            ui.selectable_value(input, None, "None");
            for available in &snapshot.inputs {
                if Some(available.id) != exclude {
                    ui.selectable_value(
                        input,
                        Some(available.id),
                        input_name(snapshot, Some(available.id)),
                    );
                }
            }
        });
    *input != previous
}

fn text(ui: &mut Ui, label: &str, value: &mut String) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.text_edit_singleline(value).changed()
    })
    .inner
}

fn slider(ui: &mut Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>) -> bool {
    ui.add(egui::Slider::new(value, range).text(label))
        .changed()
}
