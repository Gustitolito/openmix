mod add;
pub(crate) mod audio_dsp;
pub(crate) mod auto_switch;
mod browser;
mod call;
mod captions;
mod data;
mod macros;
mod output;
pub(crate) mod preflight;
pub(crate) mod ptz;
mod replay;
pub(crate) mod rundown;
mod settings;
mod shortcuts;
mod title;
pub(crate) mod trim;

pub(crate) use add::AddInputDraft;
pub(crate) use auto_switch::AutoSwitchDraft;
pub(crate) use browser::BrowserDraft;
pub(crate) use data::DataDraft;
pub(crate) use macros::{AutomationDraft, AutomationTab};
pub(crate) use output::{route_choice, route_name};
pub(crate) use ptz::PtzDraft;
pub(crate) use replay::ReplayDraft;
pub(crate) use settings::{crop_fields, transform_fields};
pub(crate) use shortcuts::ShortcutDraft;
pub(crate) use title::TitleDraft;

use egui::{Context, Ui};
use openmix_core::{CoreCommand, InputId, StudioSnapshot};
use openmix_i18n::Message;

use crate::app::StudioApp;
use crate::backend::ActiveModal;
use crate::i18n::{format, tr};

impl StudioApp {
    pub(crate) fn modals(&mut self, ctx: &Context, snapshot: &StudioSnapshot) {
        let Some(modal) = self.state.open_modal else {
            return;
        };
        let title = match modal {
            ActiveModal::Captions => Message::CaptionsTitle,
            ActiveModal::Trim => Message::TrimTitle,
            ActiveModal::Rundown => Message::RunTitle,
            ActiveModal::AutoSwitch => Message::AutoTitle,
            ActiveModal::Preflight => Message::PreflightTitle,
            ActiveModal::AddInput => Message::DesktopAddInput,
            ActiveModal::Ptz { .. } => Message::DesktopPtzController,
            ActiveModal::Browser { .. } => Message::DesktopBrowserControls,
            ActiveModal::TitleEditor { .. } => Message::DesktopTitleEditor,
            ActiveModal::DataSources => Message::Sources,
            ActiveModal::ReplayController => Message::DesktopReplayController,
            ActiveModal::CallManager { .. } => Message::DesktopCallManager,
            ActiveModal::InputSettings { .. } => Message::DesktopInputSettings,
            ActiveModal::BusDsp { .. } => Message::DesktopBusDsp,
            ActiveModal::DuckingLoudness => Message::DspTitle,
            ActiveModal::OutputSettings(_) => Message::DesktopOutputSettings,
            ActiveModal::ShortcutsAndTriggers => Message::MacrosDialogTitle,
            ActiveModal::ConfirmDirtyPreset => Message::DesktopUnsavedPreset,
            ActiveModal::ConfirmRemoveOnAir { .. } => Message::DesktopRemoveLive,
            ActiveModal::About => Message::DesktopAbout,
            ActiveModal::ConfirmInterrupt | ActiveModal::ProtectedInput => Message::GuardTitle,
        };
        let mut open = true;
        egui::Window::new(tr(title))
            .id(egui::Id::unique(("studio modal", title.key())))
            .default_width(match modal {
                ActiveModal::TitleEditor { .. } | ActiveModal::Browser { .. } => 620.0,
                ActiveModal::DataSources => 680.0,
                ActiveModal::Trim
                | ActiveModal::Rundown
                | ActiveModal::ReplayController
                | ActiveModal::ShortcutsAndTriggers => 760.0,
                ActiveModal::AutoSwitch => 640.0,
                ActiveModal::DuckingLoudness
                | ActiveModal::BusDsp { .. }
                | ActiveModal::InputSettings {
                    tab: crate::backend::InputSettingsTab::AudioDsp,
                    ..
                }
                | ActiveModal::Preflight
                | ActiveModal::AddInput
                | ActiveModal::OutputSettings(_) => 720.0,
                _ => 540.0,
            })
            .default_height(
                match modal {
                    ActiveModal::TitleEditor { .. } => 920.0_f32,
                    ActiveModal::DataSources => 720.0,
                    ActiveModal::Trim | ActiveModal::Rundown | ActiveModal::ReplayController => {
                        840.0
                    }
                    ActiveModal::DuckingLoudness
                    | ActiveModal::BusDsp { .. }
                    | ActiveModal::InputSettings {
                        tab: crate::backend::InputSettingsTab::AudioDsp,
                        ..
                    } => 780.0,
                    ActiveModal::AddInput
                    | ActiveModal::AutoSwitch
                    | ActiveModal::Browser { .. }
                    | ActiveModal::OutputSettings(_)
                    | ActiveModal::ShortcutsAndTriggers => 640.0,
                    _ => 420.0,
                }
                .min((ctx.content_rect().height() - 24.0).max(120.0)),
            )
            .constrain(true)
            .open(&mut open)
            .show(ctx, |ui| {
                if matches!(
                    modal,
                    ActiveModal::TitleEditor { .. } | ActiveModal::AutoSwitch
                ) {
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
            if matches!(modal, ActiveModal::Captions) {
                self.caption_draft = None;
            }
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

    fn language_selector(&mut self, ui: &mut Ui) {
        use openmix_i18n::Locale;
        let mut preference = self.language.preference;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::Language));
            ui.selectable_value(&mut preference, None, tr(Message::DesktopSystemLanguage));
            // Endonyms remain recognizable even when the current locale is unfamiliar.
            for (lang, name) in [
                (Locale::En, Message::DesktopEnglish),
                (Locale::PtBr, Message::DesktopPortuguese),
                (Locale::Es, Message::DesktopSpanish),
            ] {
                ui.selectable_value(&mut preference, Some(lang), tr(name));
            }
        });
        if preference != self.language.preference {
            self.select_language(preference);
            ui.ctx().request_repaint();
        }
    }

    fn modal_body(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, modal: ActiveModal) {
        match modal {
            ActiveModal::Trim => self.trim_panel(ui, snapshot),
            ActiveModal::Captions => self.captions_panel(ui, snapshot),
            ActiveModal::Rundown => self.rundown_panel(ui, snapshot),
            ActiveModal::AutoSwitch => self.auto_switch_panel(ui, snapshot),
            ActiveModal::Preflight => self.preflight_panel(ui, snapshot),
            ActiveModal::ConfirmInterrupt | ActiveModal::ProtectedInput => {
                self.interrupt_dialog(ui, modal);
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
            ActiveModal::DuckingLoudness => self.ducking_panel(ui, snapshot),
            ActiveModal::OutputSettings(tab) => {
                self.language_selector(ui);
                ui.separator();
                self.output_settings(ui, snapshot, tab);
            }
            ActiveModal::ShortcutsAndTriggers => self.shortcut_settings(ui, snapshot),
            ActiveModal::ConfirmDirtyPreset => {
                ui.label(tr(Message::DesktopSaveChanges));
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr(Message::DesktopSave)).clicked() {
                        self.state.open_modal = None;
                        self.save(false);
                    }
                    if ui.button(tr(Message::DesktopDontSave)).clicked() {
                        self.state.open_modal = None;
                        if let Some(action) = self.state.pending_preset_action.take() {
                            self.perform_preset(action);
                        }
                    }
                    if ui.button(tr(Message::Cancel)).clicked() {
                        self.state.open_modal = None;
                        self.cancel_guard();
                    }
                });
            }
            ActiveModal::ConfirmRemoveOnAir { input_id } => {
                ui.label(format(
                    Message::DesktopConfirmRemoval,
                    &[("input", &input_name(snapshot, Some(input_id)))],
                ));
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr(Message::DesktopRemoveInput)).clicked()
                        && self.core(CoreCommand::RemoveInput { id: input_id })
                    {
                        self.state.open_modal = None;
                    }
                    if ui.button(tr(Message::Cancel)).clicked() {
                        self.state.open_modal = None;
                    }
                });
            }
            ActiveModal::About => {
                ui.heading("OpenMix");
                ui.label(tr(Message::DesktopStudioDescription));
                ui.add(
                    egui::Slider::new(&mut self.state.ui_scale, 0.85..=1.50)
                        .text(tr(Message::DesktopScale)),
                );
                #[cfg(feature = "desktop")]
                if let Some(updates) = &mut self.updates {
                    updates.show_settings(ui, self.backend.as_ref());
                }
                ui.checkbox(
                    &mut self.state.double_click_cuts,
                    tr(Message::DesktopDoubleClick),
                );
            }
        }
    }
}

fn input_name(snapshot: &StudioSnapshot, value: Option<InputId>) -> String {
    value.and_then(|id| snapshot.input_by_id(id)).map_or_else(
        || tr(Message::DesktopNone).to_owned(),
        |input| {
            format(
                Message::DesktopInputName,
                &[
                    ("slot", &input.slot.get().to_string()),
                    ("title", &input.title),
                ],
            )
        },
    )
}

fn slider(ui: &mut Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>) -> bool {
    ui.add(egui::Slider::new(value, range).text(label))
        .changed()
}
