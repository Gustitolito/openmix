use super::{
    ActiveModal, FileDialogKind, PendingPresetAction, StudioApp, StudioSnapshot, Ui, UiNotice,
};
use crate::{
    GuardStamp, SessionAction,
    i18n::{format, tr},
};
use openmix_core::ProtectedOutputs as P;
use openmix_i18n::Message as M;
use std::path::PathBuf;

#[derive(Default, Debug)]
pub(super) struct SessionGuard {
    pub(super) preset: u64,
    pub(super) save_target: u64,
    pub(super) in_flight: bool,
    selected: Option<(SessionAction, GuardStamp)>,
    picker_preset: Option<u64>,
    focus_cancel: bool,
}

fn output_names(outputs: P) -> Vec<String> {
    let mut names = Vec::new();
    for (flag, key) in [
        (P::RECORDING, M::GuardRecording),
        (P::ISO, M::GuardIso),
        (P::REPLAY, M::GuardReplay),
        (P::EXTERNAL, M::GuardExternal),
        (P::VIRTUAL_CAMERA, M::GuardCamera),
    ] {
        if outputs.contains(flag) {
            names.push(tr(key).to_owned());
        }
    }
    for (flag, key, channel) in [
        (P::STREAM_1, M::GuardStream, "1"),
        (P::STREAM_2, M::GuardStream, "2"),
        (P::STREAM_3, M::GuardStream, "3"),
        (P::FULLSCREEN_1, M::GuardFullscreen, "1"),
        (P::FULLSCREEN_2, M::GuardFullscreen, "2"),
    ] {
        if outputs.contains(flag) {
            names.push(format(key, &[("channel", channel)]));
        }
    }
    names
}

impl StudioApp {
    pub(crate) fn cancel_guard(&mut self) {
        self.state.pending_preset_action = None;
        self.guard.selected = None;
        self.guard.picker_preset = None;
        if matches!(
            self.state.open_modal,
            Some(ActiveModal::ConfirmDirtyPreset | ActiveModal::ConfirmInterrupt)
        ) {
            self.state.open_modal = None;
        }
    }

    pub(crate) fn guard_preset(&mut self, snapshot: &StudioSnapshot, action: PendingPresetAction) {
        if self.state.pending_preset_action.is_some()
            || self.guard.selected.is_some()
            || self.guard.in_flight
            || self.saving_path.is_some()
            || self.dialogs.values().any(|kind| {
                matches!(
                    kind,
                    FileDialogKind::SavePresetAs | FileDialogKind::OpenPreset
                )
            })
        {
            return;
        }
        self.guard.preset = self.backend.session_guard().preset;
        if snapshot.preset_dirty || self.backend.snapshot().preset_dirty {
            self.state.pending_preset_action = Some(action);
            self.state.open_modal = Some(ActiveModal::ConfirmDirtyPreset);
        } else {
            self.perform_preset(action);
        }
    }

    pub(crate) fn perform_preset(&mut self, action: PendingPresetAction) {
        match action {
            PendingPresetAction::NewPreset => self.check_live(SessionAction::New),
            PendingPresetAction::OpenPreset => {
                if self.start_dialog(FileDialogKind::OpenPreset).is_some() {
                    self.guard.picker_preset = Some(self.guard.preset);
                }
            }
            PendingPresetAction::CloseApp => self.check_live(SessionAction::Close),
            PendingPresetAction::Restore => self.check_live(SessionAction::Restore),
        }
    }

    pub(super) fn open_selected(&mut self, path: PathBuf) {
        if let Some(preset) = self.guard.picker_preset.take() {
            self.guard.preset = preset;
            self.check_live(SessionAction::Open(path));
        }
    }

    fn check_live(&mut self, action: SessionAction) {
        let guard = self.backend.session_guard();
        if guard.preset != self.guard.preset {
            self.notice(UiNotice::SessionFailed(tr(M::GuardChanged).into()));
        } else if guard.is_protected() {
            self.guard.selected = Some((action, guard));
            self.guard.focus_cancel = true;
            self.state.open_modal = Some(ActiveModal::ConfirmInterrupt);
        } else {
            self.submit_session(action, guard);
        }
    }

    fn submit_session(&mut self, action: SessionAction, guard: GuardStamp) {
        if guard != self.backend.session_guard() {
            self.notice(UiNotice::SessionFailed(tr(M::GuardChanged).into()));
            return;
        }
        let restore = action == SessionAction::Restore;
        match self.backend.submit_session(action, guard) {
            Ok(()) => {
                self.guard.in_flight = true;
                self.recovery_pending = restore;
            }
            Err(notice) => self.notice(notice),
        }
    }

    pub(crate) fn interrupt_dialog(&mut self, ui: &mut Ui, modal: ActiveModal) {
        if modal == ActiveModal::ProtectedInput {
            ui.label(tr(M::GuardRemove));
            if ui.button(tr(M::GuardCancel)).clicked() {
                self.state.open_modal = None;
            }
            return;
        }
        let Some((action, guard)) = &self.guard.selected else {
            self.cancel_guard();
            return;
        };
        let description = match action {
            SessionAction::New => tr(M::GuardNew).to_owned(),
            SessionAction::Open(path) => {
                format(M::GuardOpen, &[("path", path.to_string_lossy().as_ref())])
            }
            SessionAction::Close => tr(M::GuardClose).to_owned(),
            SessionAction::Restore => tr(M::GuardRestore).to_owned(),
        };
        ui.strong(description);
        ui.label(tr(M::GuardWarning));
        for name in output_names(guard.outputs) {
            ui.label(name);
        }
        let current = *guard == self.backend.session_guard();
        if !current {
            ui.label(tr(M::GuardChanged));
        }
        ui.horizontal_wrapped(|ui| {
            let cancel = ui.button(tr(M::GuardCancel));
            let first = std::mem::take(&mut self.guard.focus_cancel);
            if first {
                cancel.request_focus();
            }
            let proceed = ui.add_enabled(current, egui::Button::new(tr(M::GuardProceed)));
            let blocked = ui.input(|input| {
                input.key_pressed(egui::Key::Escape)
                    || input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Key { repeat: true, .. }))
            });
            if cancel.clicked() {
                self.cancel_guard();
            } else if !first
                && !blocked
                && proceed.clicked()
                && let Some((action, guard)) = self.guard.selected.take()
            {
                self.cancel_guard();
                self.submit_session(action, guard);
            }
        });
    }
}
