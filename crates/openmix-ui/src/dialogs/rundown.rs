//! Live show rundown operator panel and cue editor.
//!
//! Renders from `StudioSnapshot::rundown` and dispatches all state mutations via
//! `StudioApp::core`. Local edit drafts reset on `session_revision` changes and
//! guard against concurrent external edits to avoid clobbering or stale deletes.

use std::fmt::Write as _;
use std::time::Duration;

use egui::{
    Button, Color32, ComboBox, DragValue, Frame, Key, Label, RichText, Stroke, TextEdit, Ui,
};
use openmix_core::rundown::validate_rundown_name;
use openmix_core::{
    CoreCommand, CueAdvanceMode, CueHealthIssue, CueId, CuePoint, DataSourceId, InputId, InputKind,
    InputRecord, InputSourceConfig, MAX_CUE_DURATION_MS, MAX_RUNDOWN_CUES, MAX_RUNDOWN_NAME_CHARS,
    MAX_RUNDOWN_NOTES_CHARS, MAX_RUNDOWN_TITLE_CHARS, OverlayChannel, PairedOverlayAction,
    RundownCue, RundownCueAction, RundownDataRowOperation, RundownFault, RundownMediaOperation,
    RundownOverlayOperation, RundownState, RundownStatus, RundownTransitionOverride,
    StudioSnapshot, TitlePlaybackPhase, TransitionKind,
};
use openmix_i18n::Message as M;

use crate::StudioApp;
use crate::deck::effect_name;
use crate::i18n::{format as tr_format, tr};
use crate::palette::{
    BG_CARD, BG_ELEVATED, BG_PANEL, BORDER_FOCUS, BORDER_SUBTLE, METER_GREEN, PLAY_LABEL,
    STATUS_WARN, TALLY_PREVIEW, TALLY_PROGRAM, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, icon,
    mono,
};

const MAX_TRANSITION_MS: u32 = 30_000;
const MAX_DURATION_MINS: u64 = MAX_CUE_DURATION_MS / 60_000;

/// Persistent UI state for the desktop Show Rundown modal.
#[derive(Debug, Default)]
pub(crate) struct Editor {
    session_revision: Option<u64>,
    name_draft: String,
    name_baseline: String,
    draft: Option<CueDraft>,
    confirm_delete: Option<CueId>,
}

#[derive(Debug, Clone)]
struct CueDraft {
    cue: RundownCue,
    notes: String,
    mode: DraftMode,
    insert_at: Option<usize>,
}

#[derive(Debug, Clone)]
enum DraftMode {
    New,
    Edit { baseline: RundownCue },
}

struct CueRowView<'a> {
    index: usize,
    total: usize,
    is_live: bool,
    is_next: bool,
    has_runtime_fault: bool,
    health: Option<&'a CueHealthIssue>,
}

enum ListAction {
    Edit(RundownCue),
    Removed(CueId),
}

impl CueDraft {
    fn new_cue(snapshot: &StudioSnapshot, insert_at: Option<usize>) -> Self {
        let action = if snapshot.inputs.is_empty() {
            RundownCueAction::SegmentMarker
        } else {
            ActionKind::SwitchProgram.build_default(snapshot, &RundownCueAction::SegmentMarker)
        };
        Self {
            cue: RundownCue::new(CueId::new(), String::new(), action),
            notes: String::new(),
            mode: DraftMode::New,
            insert_at,
        }
    }

    fn edit_cue(cue: &RundownCue) -> Self {
        Self {
            notes: cue.notes.clone().unwrap_or_default(),
            cue: cue.clone(),
            mode: DraftMode::Edit {
                baseline: cue.clone(),
            },
            insert_at: None,
        }
    }

    const fn editing_id(&self) -> Option<CueId> {
        match self.mode {
            DraftMode::New => None,
            DraftMode::Edit { .. } => Some(self.cue.id),
        }
    }
}

impl StudioApp {
    /// Renders the live show rundown controls, timers, cue editor, and ordered cue list.
    pub(crate) fn rundown_panel(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        if snapshot.rundown.is_active() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        self.rundown_editor.sync_session(snapshot);
        let mut commands = Vec::new();
        let close_draft = self.rundown_editor.draw(ui, snapshot, &mut commands);
        let mut all_ok = true;
        for cmd in commands {
            all_ok &= self.core(cmd);
        }
        if close_draft && all_ok {
            self.rundown_editor.draft = None;
        }
    }
}

impl Editor {
    fn sync_session(&mut self, snapshot: &StudioSnapshot) {
        let definition = &snapshot.rundown.definition;
        if self.session_revision != Some(snapshot.session_revision) {
            self.session_revision = Some(snapshot.session_revision);
            self.name_baseline.clone_from(&definition.name);
            self.name_draft.clone_from(&definition.name);
            self.draft = None;
            self.confirm_delete = None;
            return;
        }
        if self.name_baseline != definition.name {
            if self.name_draft == self.name_baseline {
                self.name_draft.clone_from(&definition.name);
            }
            self.name_baseline.clone_from(&definition.name);
        }
        if let Some(id) = self.confirm_delete
            && snapshot.rundown.cue_by_id(id).is_none()
        {
            self.confirm_delete = None;
        }
    }

    fn draw(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        commands: &mut Vec<CoreCommand>,
    ) -> bool {
        let rundown = &snapshot.rundown;
        self.draw_header(ui, snapshot, commands);
        if let Some(fault) = &rundown.fault {
            draw_fault_banner(ui, rundown, fault);
        }
        draw_transport(ui, rundown, commands);
        ui.separator();
        draw_timers(ui, rundown);
        let close_draft = self.draw_draft_editor(ui, snapshot, commands);
        ui.separator();
        self.draw_cue_list(ui, snapshot, commands);
        close_draft
    }

    fn draw_header(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        commands: &mut Vec<CoreCommand>,
    ) {
        let rundown = &snapshot.rundown;
        ui.horizontal_wrapped(|ui| {
            let (status_label, status_fill, status_text) = status_badge(rundown.status);
            badge(ui, status_label, status_fill, status_text, None);
            if rundown.has_fault() {
                badge(ui, tr(M::RunFault), STATUS_WARN, Color32::BLACK, None);
            }
            ui.label(tr(M::RunShow));
            let name_edit = ui.add(
                TextEdit::singleline(&mut self.name_draft)
                    .char_limit(MAX_RUNDOWN_NAME_CHARS)
                    .desired_width(ui.available_width().min(200.0)),
            );
            let name_changed = self.name_draft != rundown.definition.name;
            let name_valid = validate_rundown_name(&self.name_draft).is_ok();
            let submit_enter =
                name_edit.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            if name_changed {
                if (submit_enter && name_valid)
                    || ui
                        .add_enabled(name_valid, Button::new(tr(M::Apply)))
                        .clicked()
                {
                    commands.push(CoreCommand::RundownSetName {
                        name: self.name_draft.clone(),
                    });
                }
                if ui.small_button(tr(M::RunCancel)).clicked() {
                    self.name_draft.clone_from(&rundown.definition.name);
                }
            }
            if ui
                .add_enabled(
                    rundown.definition.cues.len() < MAX_RUNDOWN_CUES,
                    Button::new(tr(M::RunNew)),
                )
                .clicked()
            {
                self.confirm_delete = None;
                self.draft = Some(CueDraft::new_cue(snapshot, None));
            }
        });
    }

    fn draw_draft_editor(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        commands: &mut Vec<CoreCommand>,
    ) -> bool {
        let Some(draft) = self.draft.as_mut() else {
            return false;
        };
        let mut cancel = false;
        let mut submit = false;
        let mut reload_from: Option<RundownCue> = None;

        ui.add_space(4.0);
        Frame::new()
            .fill(BG_PANEL)
            .stroke(Stroke::new(1.0, BORDER_FOCUS))
            .corner_radius(4)
            .inner_margin(8)
            .show(ui, |ui| {
                let heading = match draft.mode {
                    DraftMode::New => tr(M::RunNew),
                    DraftMode::Edit { .. } => tr(M::RunEdit),
                };
                ui.strong(heading);

                let stale_conflict = sync_edit_baseline(draft, &snapshot.rundown);
                if stale_conflict {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(STATUS_WARN, tr(M::TrimChanged));
                        if let Some(live) = snapshot.rundown.cue_by_id(draft.cue.id)
                            && ui.small_button(tr(M::TrimReload)).clicked()
                        {
                            reload_from = Some(live.clone());
                        }
                        if ui.small_button(tr(M::RunCancel)).clicked() {
                            cancel = true;
                        }
                    });
                }

                draw_draft_metadata(ui, draft, snapshot);
                draw_draft_action(ui, &mut draft.cue, snapshot);

                let valid = draft.cue.validate().is_ok();
                if !valid {
                    ui.add(
                        Label::new(RichText::new(validation_hint(&draft.cue)).color(STATUS_WARN))
                            .wrap(),
                    );
                } else if let Some(issue) = RundownState::evaluate_cue_health(snapshot, &draft.cue)
                {
                    ui.add(
                        Label::new(
                            RichText::new(health_detail(snapshot, &issue)).color(STATUS_WARN),
                        )
                        .wrap(),
                    );
                }

                ui.horizontal_wrapped(|ui| {
                    let can_save = valid && !stale_conflict;
                    if ui
                        .add_enabled(can_save, Button::new(tr(M::RunSave)))
                        .clicked()
                    {
                        match draft.mode {
                            DraftMode::New => commands.push(CoreCommand::RundownAddCue {
                                cue: draft.cue.clone(),
                                insert_at: draft.insert_at,
                            }),
                            DraftMode::Edit { .. } => {
                                commands.push(CoreCommand::RundownUpdateCue {
                                    cue: draft.cue.clone(),
                                });
                            }
                        }
                        submit = true;
                    }
                    if ui.button(tr(M::RunCancel)).clicked() {
                        cancel = true;
                    }
                });
            });

        if let Some(fresh) = reload_from {
            self.draft = Some(CueDraft::edit_cue(&fresh));
            return false;
        }
        if cancel {
            self.draft = None;
            return false;
        }
        submit
    }

    fn draw_cue_list(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        commands: &mut Vec<CoreCommand>,
    ) {
        let rundown = &snapshot.rundown;
        let cues = &rundown.definition.cues;
        if cues.is_empty() {
            ui.weak(tr(M::RunEmpty));
            return;
        }
        let total = cues.len();
        let effective_next = rundown.effective_next_cue_id();
        let editing_id = self.draft.as_ref().and_then(CueDraft::editing_id);
        let mut action: Option<ListAction> = None;

        for (index, cue) in cues.iter().enumerate() {
            let row = CueRowView {
                index,
                total,
                is_live: rundown.active_cue_id == Some(cue.id),
                is_next: effective_next == Some(cue.id),
                has_runtime_fault: rundown.fault.as_ref().and_then(|fault| fault.cue_id)
                    == Some(cue.id),
                health: rundown.cue_health(cue.id),
            };
            let stroke = cue_card_stroke(&row, editing_id == Some(cue.id));

            ui.push_id(cue.id, |ui| {
                Frame::new()
                    .fill(if row.is_live { BG_PANEL } else { BG_CARD })
                    .stroke(stroke)
                    .corner_radius(4)
                    .inner_margin(6)
                    .show(ui, |ui| {
                        draw_cue_summary_line(ui, snapshot, cue, &row);
                        if let Some(issue) = row.health {
                            ui.add(
                                Label::new(
                                    RichText::new(health_detail(snapshot, issue))
                                        .small()
                                        .color(STATUS_WARN),
                                )
                                .wrap(),
                            );
                        }
                        if let Some(notes) = &cue.notes
                            && !notes.trim().is_empty()
                        {
                            ui.add(
                                Label::new(RichText::new(notes).small().color(TEXT_SECONDARY))
                                    .wrap(),
                            );
                        }
                        self.draw_cue_controls_line(ui, rundown, cue, &row, commands, &mut action);
                    });
            });
            ui.add_space(2.0);
        }

        match action {
            Some(ListAction::Edit(cue)) => {
                self.confirm_delete = None;
                self.draft = Some(CueDraft::edit_cue(&cue));
            }
            Some(ListAction::Removed(id))
                if self.draft.as_ref().and_then(CueDraft::editing_id) == Some(id) =>
            {
                self.draft = None;
            }
            _ => {}
        }
    }

    fn draw_cue_controls_line(
        &mut self,
        ui: &mut Ui,
        rundown: &RundownState,
        cue: &RundownCue,
        row: &CueRowView<'_>,
        commands: &mut Vec<CoreCommand>,
        action: &mut Option<ListAction>,
    ) {
        ui.horizontal_wrapped(|ui| {
            let can_arm = !cue.skipped && rundown.next_cue_id != Some(cue.id);
            if ui
                .add_enabled(can_arm, Button::new(tr(M::RunArm)))
                .clicked()
            {
                commands.push(CoreCommand::RundownSelectNext { cue_id: cue.id });
            }
            ui.scope(|ui| {
                if cue.skipped {
                    ui.disable();
                }
                if icon(ui, PLAY_LABEL, tr(M::RunGo)).clicked() {
                    commands.push(CoreCommand::RundownJumpAndGo { cue_id: cue.id });
                }
            });
            if cue.skipped {
                if ui.small_button(tr(M::RunUnskip)).clicked() {
                    commands.push(CoreCommand::RundownSetCueSkipped {
                        cue_id: cue.id,
                        skipped: false,
                    });
                }
            } else if ui
                .add_enabled(!row.is_live, Button::new(tr(M::RunSkip)))
                .clicked()
            {
                commands.push(CoreCommand::RundownSetCueSkipped {
                    cue_id: cue.id,
                    skipped: true,
                });
            }
            if ui
                .add_enabled(row.index > 0, Button::new(tr(M::RunUp)))
                .clicked()
            {
                commands.push(CoreCommand::RundownReorderCue {
                    cue_id: cue.id,
                    new_index: row.index - 1,
                });
            }
            if ui
                .add_enabled(row.index + 1 < row.total, Button::new(tr(M::RunDown)))
                .clicked()
            {
                commands.push(CoreCommand::RundownReorderCue {
                    cue_id: cue.id,
                    new_index: row.index + 1,
                });
            }
            if ui.small_button(tr(M::RunEdit)).clicked() {
                *action = Some(ListAction::Edit(cue.clone()));
            }
            if self.confirm_delete == Some(cue.id) {
                if ui
                    .add(
                        Button::new(RichText::new(tr(M::RunDelete)).color(TEXT_PRIMARY))
                            .fill(TALLY_PROGRAM),
                    )
                    .clicked()
                {
                    commands.push(CoreCommand::RundownRemoveCue { cue_id: cue.id });
                    self.confirm_delete = None;
                    *action = Some(ListAction::Removed(cue.id));
                }
                if ui.small_button(tr(M::RunCancel)).clicked() {
                    self.confirm_delete = None;
                }
            } else if ui.small_button(tr(M::RunDelete)).clicked() {
                if row.is_live {
                    self.confirm_delete = Some(cue.id);
                } else {
                    commands.push(CoreCommand::RundownRemoveCue { cue_id: cue.id });
                    *action = Some(ListAction::Removed(cue.id));
                }
            }
        });
    }
}

fn cue_card_stroke(row: &CueRowView<'_>, is_editing: bool) -> Stroke {
    if row.is_live {
        Stroke::new(2.0, TALLY_PROGRAM)
    } else if is_editing {
        Stroke::new(1.5, BORDER_FOCUS)
    } else if row.is_next {
        Stroke::new(1.5, TALLY_PREVIEW)
    } else if row.health.is_some() || row.has_runtime_fault {
        Stroke::new(1.0, STATUS_WARN)
    } else {
        Stroke::new(1.0, BORDER_SUBTLE)
    }
}

fn sync_edit_baseline(draft: &mut CueDraft, rundown: &RundownState) -> bool {
    let DraftMode::Edit { baseline } = &mut draft.mode else {
        return false;
    };
    let Some(live) = rundown.cue_by_id(draft.cue.id) else {
        return true;
    };
    if live == baseline {
        return false;
    }
    if draft.cue == *live || draft.cue == *baseline {
        draft.cue = live.clone();
        draft.notes = live.notes.clone().unwrap_or_default();
        *baseline = live.clone();
        return false;
    }
    true
}

fn validation_hint(cue: &RundownCue) -> String {
    if cue.title.trim().is_empty() {
        return format!("{}: {}", tr(M::RunName), tr(M::DlgParameterBlank));
    }
    if matches!(
        cue.action,
        RundownCueAction::OverlayControl {
            operation: RundownOverlayOperation::In | RundownOverlayOperation::Toggle,
            input_id: None,
            ..
        }
    ) {
        return format!("{}: {}", tr(M::RunInput), tr(M::ErrInputNotFound));
    }
    tr(M::ErrInvalidParameter).to_owned()
}

fn draw_fault_banner(ui: &mut Ui, rundown: &RundownState, fault: &RundownFault) {
    ui.add_space(2.0);
    Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0, STATUS_WARN))
        .corner_radius(4)
        .inner_margin(6)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                badge(ui, tr(M::RunFault), STATUS_WARN, Color32::BLACK, None);
                if let Some(cue_id) = fault.cue_id
                    && let Some(idx) = rundown.cue_index(cue_id)
                    && let Some(cue) = rundown.cue_by_id(cue_id)
                {
                    ui.strong(format!("#{} {}", idx + 1, cue.title));
                }
                ui.add(Label::new(RichText::new(&fault.detail).color(STATUS_WARN)).wrap());
            });
        });
}

fn draw_transport(ui: &mut Ui, rundown: &RundownState, commands: &mut Vec<CoreCommand>) {
    let effective_next = rundown.effective_next_cue_id();
    let next_faulty = effective_next.is_some_and(|id| rundown.cue_health(id).is_some());
    ui.horizontal_wrapped(|ui| {
        let go_fill = if next_faulty {
            STATUS_WARN
        } else {
            TALLY_PREVIEW
        };
        let go_text = if next_faulty {
            Color32::BLACK
        } else {
            TEXT_PRIMARY
        };
        if ui
            .add_enabled(
                effective_next.is_some(),
                Button::new(RichText::new(tr(M::RunGo)).strong().color(go_text)).fill(go_fill),
            )
            .clicked()
        {
            commands.push(CoreCommand::RundownGo);
        }

        let is_held = rundown.is_held();
        let hold_label = if is_held {
            tr(M::RunResume)
        } else {
            tr(M::RunHold)
        };
        let hold_button = if is_held {
            Button::new(RichText::new(hold_label).strong().color(Color32::BLACK)).fill(STATUS_WARN)
        } else {
            Button::new(hold_label)
        };
        if ui.add_enabled(rundown.is_active(), hold_button).clicked() {
            commands.push(CoreCommand::RundownSetHold { held: !is_held });
        }

        if ui
            .add_enabled(effective_next.is_some(), Button::new(tr(M::RunSkip)))
            .clicked()
        {
            commands.push(CoreCommand::RundownSkip { cue_id: None });
        }

        let can_stop =
            rundown.is_active() || rundown.next_cue_id.is_some() || rundown.fault.is_some();
        if ui
            .add_enabled(can_stop, Button::new(tr(M::RunStop)))
            .clicked()
        {
            commands.push(CoreCommand::RundownStop);
        }

        let mut auto_advance = rundown.definition.auto_advance_enabled;
        if ui.checkbox(&mut auto_advance, tr(M::RunAuto)).changed() {
            commands.push(CoreCommand::RundownSetAutoAdvance {
                enabled: auto_advance,
            });
        }

        let mut auto_preview = rundown.definition.auto_preview_next;
        if ui
            .checkbox(&mut auto_preview, tr(M::RunAutoPreview))
            .changed()
        {
            commands.push(CoreCommand::RundownSetAutoPreviewNext {
                enabled: auto_preview,
            });
        }
    });
}

fn draw_timers(ui: &mut Ui, rundown: &RundownState) {
    Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(4)
        .inner_margin(6)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                badge(ui, tr(M::RunLive), TALLY_PROGRAM, TEXT_PRIMARY, None);
                if let (Some(num), Some(cue)) = (rundown.active_cue_number(), rundown.active_cue())
                {
                    ui.strong(format!("#{num} {}", cue.title));
                } else {
                    ui.weak(tr(M::RunIdle));
                }
                ui.separator();
                timer_metric(
                    ui,
                    tr(M::RunPlanned),
                    &optional_duration(rundown.cue_planned_ms),
                    TEXT_SECONDARY,
                );
                timer_metric(
                    ui,
                    tr(M::RunElapsed),
                    &format_duration(rundown.cue_elapsed_ms),
                    TEXT_PRIMARY,
                );
                let (rem_label, rem_value, rem_color) = match rundown.cue_remaining_ms {
                    Some(rem) if rem < 0 => (
                        tr(M::RunOvertime),
                        format!("+{}", format_duration(rem.unsigned_abs())),
                        TALLY_PROGRAM,
                    ),
                    Some(rem) => (
                        tr(M::RunRemaining),
                        format_duration(rem.unsigned_abs()),
                        TEXT_PRIMARY,
                    ),
                    None => (tr(M::RunRemaining), "--:--".to_owned(), TEXT_MUTED),
                };
                timer_metric(ui, rem_label, &rem_value, rem_color);
            });

            ui.horizontal_wrapped(|ui| {
                badge(ui, tr(M::RunNext), TALLY_PREVIEW, TEXT_PRIMARY, None);
                if let (Some(num), Some(cue)) = (
                    rundown.effective_next_cue_number(),
                    rundown.effective_next_cue(),
                ) {
                    ui.strong(format!("#{num} {}", cue.title));
                    if rundown.cue_health(cue.id).is_some() {
                        badge(ui, tr(M::RunFault), STATUS_WARN, Color32::BLACK, None);
                    }
                } else {
                    ui.weak(tr(M::DesktopNone));
                }
                ui.separator();
                ui.weak(tr(M::RunShow));
                timer_metric(
                    ui,
                    tr(M::RunPlanned),
                    &format_duration(rundown.show_planned_total_ms),
                    TEXT_SECONDARY,
                );
                timer_metric(
                    ui,
                    tr(M::RunElapsed),
                    &format_duration(rundown.show_elapsed_ms),
                    TEXT_PRIMARY,
                );
                let variance_color = match rundown.show_variance_ms.cmp(&0) {
                    std::cmp::Ordering::Greater => TALLY_PROGRAM,
                    std::cmp::Ordering::Less => METER_GREEN,
                    std::cmp::Ordering::Equal => TEXT_SECONDARY,
                };
                timer_metric(
                    ui,
                    tr(M::RunVariance),
                    &format_signed_variance(rundown.show_variance_ms),
                    variance_color,
                );
            });
        });
}

fn timer_metric(ui: &mut Ui, label: &str, value: &str, value_color: Color32) {
    ui.weak(label);
    ui.label(mono(value).strong().color(value_color));
}

fn draw_cue_summary_line(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    cue: &RundownCue,
    row: &CueRowView<'_>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(mono(format!("#{}", row.index + 1)).color(TEXT_SECONDARY));
        if row.is_live {
            badge(ui, tr(M::RunLive), TALLY_PROGRAM, TEXT_PRIMARY, None);
            if snapshot.rundown.is_held() {
                badge(ui, tr(M::RunHeld), STATUS_WARN, Color32::BLACK, None);
            }
        }
        if row.is_next {
            badge(ui, tr(M::RunNext), TALLY_PREVIEW, TEXT_PRIMARY, None);
        }
        if cue.skipped {
            badge(ui, tr(M::RunSkipped), BG_ELEVATED, TEXT_MUTED, None);
        }
        if row.health.is_some() || row.has_runtime_fault {
            let tip = row.health.map(|issue| health_detail(snapshot, issue));
            badge(
                ui,
                tr(M::RunFault),
                STATUS_WARN,
                Color32::BLACK,
                tip.as_deref(),
            );
        }

        let title = if cue.skipped {
            RichText::new(&cue.title).strikethrough().color(TEXT_MUTED)
        } else if row.is_live {
            RichText::new(&cue.title).strong().color(TEXT_PRIMARY)
        } else {
            RichText::new(&cue.title).color(TEXT_PRIMARY)
        };
        ui.add(Label::new(title).wrap());

        ui.weak(action_summary(snapshot, cue));
        ui.label(mono(optional_duration(cue.planned_duration_ms)).color(TEXT_SECONDARY));
        ui.weak(advance_mode_label(cue.advance_mode));
    });
}

fn draw_draft_metadata(ui: &mut Ui, draft: &mut CueDraft, snapshot: &StudioSnapshot) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunName));
        ui.add(
            TextEdit::singleline(&mut draft.cue.title)
                .char_limit(MAX_RUNDOWN_TITLE_CHARS)
                .desired_width(ui.available_width().min(280.0)),
        );
    });

    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunNotes));
        if ui
            .add(
                TextEdit::multiline(&mut draft.notes)
                    .char_limit(MAX_RUNDOWN_NOTES_CHARS)
                    .desired_rows(2)
                    .desired_width(ui.available_width().min(420.0)),
            )
            .changed()
        {
            if draft.notes.contains('\r') {
                draft.notes = draft.notes.replace("\r\n", "\n").replace('\r', "");
            }
            draft.cue.notes = if draft.notes.is_empty() {
                None
            } else {
                Some(draft.notes.clone())
            };
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunDuration));
        edit_duration_ms(ui, &mut draft.cue.planned_duration_ms);
        if draft.cue.planned_duration_ms > 0 && ui.small_button(tr(M::TrimClear)).clicked() {
            draft.cue.planned_duration_ms = 0;
        }
        if let Some(media_ms) = draft.cue.effective_media_duration_ms(snapshot)
            && media_ms > 0
            && media_ms != draft.cue.planned_duration_ms
            && ui
                .small_button(format!(
                    "{} ({})",
                    tr(M::TrimLength),
                    format_duration(media_ms)
                ))
                .clicked()
        {
            draft.cue.planned_duration_ms = media_ms.min(MAX_CUE_DURATION_MS);
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunAdvance));
        let media_capable = draft.cue.action.media_completion_target().is_some();
        if !media_capable && draft.cue.advance_mode == CueAdvanceMode::AutoOnMediaComplete {
            draft.cue.advance_mode = CueAdvanceMode::Manual;
        }
        ComboBox::from_id_salt("rundown advance mode")
            .width(ui.available_width().min(240.0))
            .selected_text(advance_mode_label(draft.cue.advance_mode))
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut draft.cue.advance_mode,
                    CueAdvanceMode::Manual,
                    advance_mode_label(CueAdvanceMode::Manual),
                );
                ui.selectable_value(
                    &mut draft.cue.advance_mode,
                    CueAdvanceMode::AutoOnDuration,
                    advance_mode_label(CueAdvanceMode::AutoOnDuration),
                );
                ui.scope(|ui| {
                    if !media_capable {
                        ui.disable();
                    }
                    ui.selectable_value(
                        &mut draft.cue.advance_mode,
                        CueAdvanceMode::AutoOnMediaComplete,
                        advance_mode_label(CueAdvanceMode::AutoOnMediaComplete),
                    );
                });
            });
    });
}

fn edit_duration_ms(ui: &mut Ui, duration_ms: &mut u64) {
    let mut mins = *duration_ms / 60_000;
    let mut secs = (*duration_ms / 1_000) % 60;
    let mut ms = *duration_ms % 1_000;
    let mut changed = false;
    changed |= ui
        .add(
            DragValue::new(&mut mins)
                .range(0..=MAX_DURATION_MINS)
                .suffix(" m"),
        )
        .changed();
    changed |= ui
        .add(DragValue::new(&mut secs).range(0..=59).suffix(" s"))
        .changed();
    changed |= ui
        .add(
            DragValue::new(&mut ms)
                .range(0..=999)
                .suffix(tr(M::DesktopMillisecondsSuffix)),
        )
        .changed();
    if changed {
        *duration_ms = mins
            .saturating_mul(60_000)
            .saturating_add(secs.saturating_mul(1_000))
            .saturating_add(ms)
            .min(MAX_CUE_DURATION_MS);
    }
}

fn draw_draft_action(ui: &mut Ui, cue: &mut RundownCue, snapshot: &StudioSnapshot) {
    let mut kind = ActionKind::from_action(&cue.action);
    let previous = kind;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunAction));
        ComboBox::from_id_salt("rundown action kind")
            .width(ui.available_width().min(240.0))
            .selected_text(kind.label())
            .show_ui(ui, |ui| {
                for option in ActionKind::ALL {
                    ui.selectable_value(&mut kind, option, option.label());
                }
            });
    });
    if kind != previous {
        cue.action = kind.build_default(snapshot, &cue.action);
        if kind != ActionKind::SwitchProgram {
            cue.transition = None;
        }
        if cue.action.media_completion_target().is_none()
            && cue.advance_mode == CueAdvanceMode::AutoOnMediaComplete
        {
            cue.advance_mode = CueAdvanceMode::Manual;
        }
    }

    match &mut cue.action {
        RundownCueAction::SwitchProgram {
            input_id,
            playlist_index,
            cue_point_id,
            overlay_action,
        } => {
            draw_switch_fields(
                ui,
                snapshot,
                input_id,
                playlist_index,
                cue_point_id,
                &mut cue.transition,
                overlay_action,
            );
        }
        RundownCueAction::OverlayControl {
            channel,
            operation,
            input_id,
        } => draw_overlay_fields(ui, snapshot, channel, operation, input_id),
        RundownCueAction::MediaPlayback {
            input_id,
            operation,
            playlist_index,
            cue_point_id,
        } => draw_media_fields(
            ui,
            snapshot,
            input_id,
            operation,
            playlist_index,
            cue_point_id,
        ),
        RundownCueAction::TitleAnimation { input_id, phase } => {
            draw_title_fields(ui, snapshot, input_id, phase);
        }
        RundownCueAction::DataSourceRow {
            source_id,
            operation,
        } => draw_data_fields(ui, snapshot, source_id, operation),
        RundownCueAction::SegmentMarker => {}
    }
}

fn draw_switch_fields(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    input_id: &mut InputId,
    playlist_index: &mut Option<usize>,
    cue_point_id: &mut Option<CueId>,
    transition: &mut Option<RundownTransitionOverride>,
    overlay_action: &mut Option<PairedOverlayAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunInput));
        if input_picker(ui, "rundown switch input", snapshot, input_id, |_| true) {
            *playlist_index = None;
            *cue_point_id = None;
        }
    });
    draw_playlist_and_cue_pickers(
        ui,
        "rundown switch",
        snapshot,
        *input_id,
        playlist_index,
        cue_point_id,
    );
    draw_transition_override(ui, transition);
    draw_paired_overlay(ui, snapshot, overlay_action);
}

fn draw_transition_override(ui: &mut Ui, transition: &mut Option<RundownTransitionOverride>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::DesktopEffect));
        let mut selected = transition.map(|t| t.kind);
        let text = selected.map_or_else(|| tr(M::DesktopNone).to_owned(), effect_name);
        ComboBox::from_id_salt("rundown transition kind")
            .width(ui.available_width().min(200.0))
            .selected_text(text)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, tr(M::DesktopNone));
                for kind in TransitionKind::ALL {
                    ui.selectable_value(&mut selected, Some(kind), effect_name(kind));
                }
            });
        match (selected, *transition) {
            (None, _) => *transition = None,
            (Some(kind), Some(existing)) if existing.kind == kind => {}
            (Some(kind), existing) => {
                *transition = Some(RundownTransitionOverride {
                    kind,
                    duration_ms: if kind == TransitionKind::Cut {
                        None
                    } else {
                        existing.and_then(|e| e.duration_ms)
                    },
                });
            }
        }

        if let Some(tr_override) = transition
            && tr_override.kind != TransitionKind::Cut
        {
            ui.label(tr(M::RunDuration));
            let mut ms = tr_override.duration_ms.unwrap_or(0);
            if ui
                .add(
                    DragValue::new(&mut ms)
                        .range(0..=MAX_TRANSITION_MS)
                        .suffix(tr(M::DesktopMillisecondsSuffix)),
                )
                .changed()
            {
                tr_override.duration_ms = (ms > 0).then_some(ms);
            }
            if tr_override.duration_ms.is_some() && ui.small_button(tr(M::TrimClear)).clicked() {
                tr_override.duration_ms = None;
            }
        }
    });
}

fn draw_paired_overlay(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    overlay_action: &mut Option<PairedOverlayAction>,
) {
    let mut kind = PairedOverlayKind::from_option(overlay_action.as_ref());
    let previous = kind;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunOverlay));
        ComboBox::from_id_salt("rundown paired overlay kind")
            .width(ui.available_width().min(200.0))
            .selected_text(kind.label())
            .show_ui(ui, |ui| {
                for option in PairedOverlayKind::ALL {
                    ui.selectable_value(&mut kind, option, option.label());
                }
            });
        if kind != previous {
            *overlay_action = kind.build_default(snapshot, overlay_action.as_ref());
        }
        match overlay_action {
            Some(
                PairedOverlayAction::OverlayIn { channel, input_id }
                | PairedOverlayAction::OverlayToggle { channel, input_id },
            ) => {
                overlay_channel_picker(ui, "rundown paired overlay channel", channel);
                input_picker(
                    ui,
                    "rundown paired overlay input",
                    snapshot,
                    input_id,
                    |_| true,
                );
            }
            Some(
                PairedOverlayAction::OverlayOut { channel }
                | PairedOverlayAction::OverlayOff { channel },
            ) => {
                overlay_channel_picker(ui, "rundown paired overlay channel", channel);
            }
            Some(PairedOverlayAction::ClearAll { immediate }) => {
                ui.checkbox(immediate, tr(M::Cut));
            }
            None => {}
        }
    });
}

fn draw_overlay_fields(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    channel: &mut OverlayChannel,
    operation: &mut RundownOverlayOperation,
    input_id: &mut Option<InputId>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunOverlay));
        overlay_channel_picker(ui, "rundown overlay channel", channel);
        let prev_op = *operation;
        ComboBox::from_id_salt("rundown overlay op")
            .width(ui.available_width().min(160.0))
            .selected_text(overlay_op_label(*operation))
            .show_ui(ui, |ui| {
                for op in [
                    RundownOverlayOperation::In,
                    RundownOverlayOperation::Out,
                    RundownOverlayOperation::Toggle,
                    RundownOverlayOperation::Off,
                ] {
                    ui.selectable_value(operation, op, overlay_op_label(op));
                }
            });
        if *operation != prev_op {
            match *operation {
                RundownOverlayOperation::In | RundownOverlayOperation::Toggle => {
                    if input_id.is_none() {
                        *input_id = snapshot.inputs.first().map(|r| r.id);
                    }
                }
                RundownOverlayOperation::Out | RundownOverlayOperation::Off => {
                    *input_id = None;
                }
            }
        }
        if matches!(
            *operation,
            RundownOverlayOperation::In | RundownOverlayOperation::Toggle
        ) {
            ui.label(tr(M::RunInput));
            optional_input_picker(ui, "rundown overlay input", snapshot, input_id);
        }
    });
}

fn draw_media_fields(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    input_id: &mut InputId,
    operation: &mut RundownMediaOperation,
    playlist_index: &mut Option<usize>,
    cue_point_id: &mut Option<CueId>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunInput));
        if input_picker(ui, "rundown media input", snapshot, input_id, |r| {
            r.kind().is_time_based()
        }) {
            *playlist_index = None;
            *cue_point_id = None;
        }
        ComboBox::from_id_salt("rundown media op")
            .width(ui.available_width().min(140.0))
            .selected_text(media_op_label(*operation))
            .show_ui(ui, |ui| {
                for op in [
                    RundownMediaOperation::Play,
                    RundownMediaOperation::Restart,
                    RundownMediaOperation::Pause,
                ] {
                    ui.selectable_value(operation, op, media_op_label(op));
                }
            });
    });
    draw_playlist_and_cue_pickers(
        ui,
        "rundown media",
        snapshot,
        *input_id,
        playlist_index,
        cue_point_id,
    );
}

fn draw_title_fields(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    input_id: &mut InputId,
    phase: &mut TitlePlaybackPhase,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::RunInput));
        input_picker(ui, "rundown title input", snapshot, input_id, |r| {
            r.kind() == InputKind::Title
        });
        ComboBox::from_id_salt("rundown title phase")
            .width(ui.available_width().min(140.0))
            .selected_text(title_phase_label(*phase))
            .show_ui(ui, |ui| {
                for option in [
                    TitlePlaybackPhase::Intro,
                    TitlePlaybackPhase::Hold,
                    TitlePlaybackPhase::Outro,
                    TitlePlaybackPhase::Hidden,
                ] {
                    ui.selectable_value(phase, option, title_phase_label(option));
                }
            });
    });
}

fn draw_data_fields(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    source_id: &mut DataSourceId,
    operation: &mut RundownDataRowOperation,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(M::DesktopSource));
        let selected_name = snapshot
            .data_sources
            .iter()
            .find(|s| s.id == *source_id)
            .map_or_else(|| tr(M::RunFault).to_owned(), |s| s.name.clone());
        ComboBox::from_id_salt("rundown data source")
            .width(ui.available_width().min(220.0))
            .selected_text(selected_name)
            .show_ui(ui, |ui| {
                for source in &snapshot.data_sources {
                    ui.selectable_value(source_id, source.id, &source.name);
                }
            });

        let mut is_step = matches!(*operation, RundownDataRowOperation::Step { .. });
        let prev_step = is_step;
        let step_label = format!("{} / {}", tr(M::Prev), tr(M::Next));
        ComboBox::from_id_salt("rundown data op")
            .width(ui.available_width().min(140.0))
            .selected_text(if is_step {
                step_label.as_str()
            } else {
                tr(M::Row)
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut is_step, false, tr(M::Row));
                ui.selectable_value(&mut is_step, true, &step_label);
            });
        if is_step != prev_step {
            *operation = if is_step {
                RundownDataRowOperation::Step { delta: 1 }
            } else {
                RundownDataRowOperation::Select { row: 0 }
            };
        }
        match operation {
            RundownDataRowOperation::Select { row } => {
                ui.add(DragValue::new(row).range(0..=100_000));
            }
            RundownDataRowOperation::Step { delta } => {
                ui.add(DragValue::new(delta).range(-1_000..=1_000));
            }
        }
    });
}

fn draw_playlist_and_cue_pickers(
    ui: &mut Ui,
    salt: &str,
    snapshot: &StudioSnapshot,
    input_id: InputId,
    playlist_index: &mut Option<usize>,
    cue_point_id: &mut Option<CueId>,
) {
    let record = snapshot.input_by_id(input_id);
    let playlist_items = record.and_then(|r| match &r.source {
        InputSourceConfig::Playlist { items, .. } => Some(items.as_slice()),
        _ => None,
    });
    if playlist_items.is_some() || playlist_index.is_some() {
        let prev_index = *playlist_index;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(M::TrimEntry));
            let selected = match *playlist_index {
                None => tr(M::DesktopNone).to_owned(),
                Some(idx) => playlist_items.and_then(|items| items.get(idx)).map_or_else(
                    || format!("#{}", idx + 1),
                    |entry| format!("#{} {}", idx + 1, entry.title),
                ),
            };
            ComboBox::from_id_salt((salt, "entry"))
                .width(ui.available_width().min(260.0))
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    ui.selectable_value(playlist_index, None, tr(M::DesktopNone));
                    for (idx, entry) in playlist_items.unwrap_or(&[]).iter().enumerate() {
                        ui.selectable_value(
                            playlist_index,
                            Some(idx),
                            format!("#{} {}", idx + 1, entry.title),
                        );
                    }
                });
        });
        if *playlist_index != prev_index {
            let valid = cue_point_id.is_some_and(|cp| {
                available_cue_points(record, *playlist_index)
                    .iter()
                    .any(|c| c.id == cp)
            });
            if !valid {
                *cue_point_id = None;
            }
        }
    }

    let cues = available_cue_points(record, *playlist_index);
    if !cues.is_empty() || cue_point_id.is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(M::TrimCue));
            let selected = match *cue_point_id {
                None => tr(M::DesktopNone).to_owned(),
                Some(cp_id) => cues.iter().find(|c| c.id == cp_id).map_or_else(
                    || tr(M::RunFault).to_owned(),
                    |cp| format!("{} ({})", cp.label, format_duration(cp.position_ms)),
                ),
            };
            ComboBox::from_id_salt((salt, "cue"))
                .width(ui.available_width().min(260.0))
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    ui.selectable_value(cue_point_id, None, tr(M::DesktopNone));
                    for cp in cues {
                        ui.selectable_value(
                            cue_point_id,
                            Some(cp.id),
                            format!("{} ({})", cp.label, format_duration(cp.position_ms)),
                        );
                    }
                });
        });
    }
}

fn available_cue_points(
    record: Option<&InputRecord>,
    playlist_index: Option<usize>,
) -> &[CuePoint] {
    let Some(record) = record else {
        return &[];
    };
    if let Some(index) = playlist_index {
        if let InputSourceConfig::Playlist { items, .. } = &record.source {
            return items.get(index).map_or(&[], |entry| entry.cues.as_slice());
        }
        return &[];
    }
    record.active_trim_view().cues
}

fn input_picker(
    ui: &mut Ui,
    salt: &str,
    snapshot: &StudioSnapshot,
    selected: &mut InputId,
    filter: impl Fn(&InputRecord) -> bool,
) -> bool {
    let previous = *selected;
    ComboBox::from_id_salt(salt)
        .width(ui.available_width().min(240.0))
        .selected_text(input_label(snapshot, *selected))
        .show_ui(ui, |ui| {
            for input in &snapshot.inputs {
                if filter(input) {
                    ui.selectable_value(selected, input.id, format_input_record(input));
                }
            }
        });
    *selected != previous
}

fn optional_input_picker(
    ui: &mut Ui,
    salt: &str,
    snapshot: &StudioSnapshot,
    selected: &mut Option<InputId>,
) {
    let text = selected.map_or_else(
        || tr(M::DesktopNone).to_owned(),
        |id| input_label(snapshot, id),
    );
    ComboBox::from_id_salt(salt)
        .width(ui.available_width().min(220.0))
        .selected_text(text)
        .show_ui(ui, |ui| {
            for input in &snapshot.inputs {
                ui.selectable_value(selected, Some(input.id), format_input_record(input));
            }
        });
}

fn overlay_channel_picker(ui: &mut Ui, salt: &str, channel: &mut OverlayChannel) {
    ComboBox::from_id_salt(salt)
        .width(ui.available_width().min(120.0))
        .height(200.0)
        .selected_text(channel_label(*channel))
        .show_ui(ui, |ui| {
            for option in OverlayChannel::ALL {
                ui.selectable_value(channel, option, channel_label(option));
            }
        });
}

fn badge(ui: &mut Ui, text: &str, fill: Color32, text_color: Color32, hover: Option<&str>) {
    Frame::new()
        .fill(fill)
        .corner_radius(3)
        .inner_margin(2)
        .show(ui, |ui| {
            let response = ui.label(RichText::new(text).small().strong().color(text_color));
            if let Some(tip) = hover {
                response.on_hover_text(tip);
            }
        });
}

fn status_badge(status: RundownStatus) -> (&'static str, Color32, Color32) {
    match status {
        RundownStatus::Idle => (tr(M::RunIdle), BG_ELEVATED, TEXT_SECONDARY),
        RundownStatus::Running => (tr(M::RunRunning), TALLY_PROGRAM, TEXT_PRIMARY),
        RundownStatus::Held => (tr(M::RunHeld), STATUS_WARN, Color32::BLACK),
    }
}

fn advance_mode_label(mode: CueAdvanceMode) -> &'static str {
    match mode {
        CueAdvanceMode::Manual => tr(M::RunManual),
        CueAdvanceMode::AutoOnDuration => tr(M::RunAtTime),
        CueAdvanceMode::AutoOnMediaComplete => tr(M::RunAtEnd),
    }
}

fn overlay_op_label(op: RundownOverlayOperation) -> String {
    match op {
        RundownOverlayOperation::In => tr(M::PanelReplayTrimIn).to_owned(),
        RundownOverlayOperation::Out => tr(M::PanelReplayTrimOut).to_owned(),
        RundownOverlayOperation::Toggle => format!("{}/{}", tr(M::CameraOn), tr(M::CameraOff)),
        RundownOverlayOperation::Off => tr(M::Off).to_owned(),
    }
}

fn media_op_label(op: RundownMediaOperation) -> &'static str {
    match op {
        RundownMediaOperation::Play => tr(M::ReplayPlay),
        RundownMediaOperation::Restart => tr(M::DlgReload),
        RundownMediaOperation::Pause => tr(M::PanelPause),
    }
}

fn title_phase_label(phase: TitlePlaybackPhase) -> &'static str {
    match phase {
        TitlePlaybackPhase::Intro => tr(M::Intro),
        TitlePlaybackPhase::Hold => tr(M::PanelTitleHold),
        TitlePlaybackPhase::Outro => tr(M::Outro),
        TitlePlaybackPhase::Hidden => tr(M::PanelTitleHide),
    }
}

fn channel_label(channel: OverlayChannel) -> String {
    tr_format(
        M::DlgReplayChannel,
        &[("channel", &channel.number().to_string())],
    )
}

fn format_input_record(input: &InputRecord) -> String {
    tr_format(
        M::DesktopInputName,
        &[
            ("slot", &input.slot.get().to_string()),
            ("title", &input.title),
        ],
    )
}

fn input_label(snapshot: &StudioSnapshot, input_id: InputId) -> String {
    snapshot
        .input_by_id(input_id)
        .map_or_else(|| tr(M::RunFault).to_owned(), format_input_record)
}

fn action_summary(snapshot: &StudioSnapshot, cue: &RundownCue) -> String {
    match &cue.action {
        RundownCueAction::SwitchProgram {
            input_id,
            playlist_index,
            overlay_action,
            ..
        } => {
            let mut summary = format!(
                "{} · {}",
                tr(M::RunSwitch),
                input_label(snapshot, *input_id)
            );
            if let Some(idx) = playlist_index {
                let _ = write!(summary, " #{}", idx + 1);
            }
            if let Some(tr_override) = cue.transition {
                summary.push_str(" · ");
                summary.push_str(&effect_name(tr_override.kind));
            }
            if overlay_action.is_some() {
                summary.push_str(" + ");
                summary.push_str(tr(M::RunOverlay));
            }
            summary
        }
        RundownCueAction::OverlayControl {
            channel,
            operation,
            input_id,
        } => {
            let mut summary = format!(
                "{} · {} · {}",
                tr(M::RunOverlay),
                channel_label(*channel),
                overlay_op_label(*operation),
            );
            if let Some(id) = input_id {
                summary.push_str(" · ");
                summary.push_str(&input_label(snapshot, *id));
            }
            summary
        }
        RundownCueAction::MediaPlayback {
            input_id,
            operation,
            playlist_index,
            ..
        } => {
            let mut summary = format!(
                "{} · {} · {}",
                tr(M::RunMedia),
                media_op_label(*operation),
                input_label(snapshot, *input_id),
            );
            if let Some(idx) = playlist_index {
                let _ = write!(summary, " #{}", idx + 1);
            }
            summary
        }
        RundownCueAction::TitleAnimation { input_id, phase } => format!(
            "{} · {} · {}",
            tr(M::DesktopTitle),
            input_label(snapshot, *input_id),
            title_phase_label(*phase),
        ),
        RundownCueAction::DataSourceRow {
            source_id,
            operation,
        } => {
            let source = snapshot
                .data_sources
                .iter()
                .find(|s| s.id == *source_id)
                .map_or(tr(M::RunFault), |s| s.name.as_str());
            let detail = match operation {
                RundownDataRowOperation::Select { row } => format!("{} {row}", tr(M::Row)),
                RundownDataRowOperation::Step { delta } => format!("{delta:+}"),
            };
            format!("{} · {source} · {detail}", tr(M::Sources))
        }
        RundownCueAction::SegmentMarker => tr(M::RunMarker).to_owned(),
    }
}

fn health_detail(snapshot: &StudioSnapshot, issue: &CueHealthIssue) -> String {
    match issue {
        CueHealthIssue::MissingInput { .. } => {
            format!("{} · {}", tr(M::RunFault), tr(M::ErrInputNotFound))
        }
        CueHealthIssue::MissingDataSource { .. } => {
            format!("{} · {}", tr(M::RunFault), tr(M::Sources))
        }
        CueHealthIssue::NotAPlaylistInput { input_id } => format!(
            "{} · {} ({})",
            tr(M::RunFault),
            tr(M::TrimEntry),
            input_label(snapshot, *input_id),
        ),
        CueHealthIssue::PlaylistIndexOutOfRange {
            input_id,
            index,
            len,
        } => format!(
            "{} · {} #{} / {len} ({})",
            tr(M::RunFault),
            tr(M::TrimEntry),
            index + 1,
            input_label(snapshot, *input_id),
        ),
        CueHealthIssue::MissingCuePoint { input_id, .. } => format!(
            "{} · {} ({})",
            tr(M::RunFault),
            tr(M::TrimCue),
            input_label(snapshot, *input_id),
        ),
        CueHealthIssue::NotATitleInput { input_id } => format!(
            "{} · {} ({})",
            tr(M::RunFault),
            tr(M::DesktopTitle),
            input_label(snapshot, *input_id),
        ),
        CueHealthIssue::NotAMediaInput { input_id } => format!(
            "{} · {} ({})",
            tr(M::RunFault),
            tr(M::RunMedia),
            input_label(snapshot, *input_id),
        ),
        CueHealthIssue::StingerNotConfigured { slot } => format!(
            "{} · {}",
            tr(M::RunFault),
            tr_format(
                M::DesktopStinger,
                &[
                    ("effect", tr(M::EffectStinger)),
                    ("number", &slot.number().to_string()),
                ],
            ),
        ),
    }
}

fn optional_duration(ms: u64) -> String {
    if ms == 0 {
        "--:--".to_owned()
    } else {
        format_duration(ms)
    }
}

fn format_duration(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let hours = total_secs / 3_600;
    let mins = (total_secs / 60) % 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

fn format_signed_variance(ms: i64) -> String {
    let sign = if ms < 0 { '-' } else { '+' };
    format!("{sign}{}", format_duration(ms.unsigned_abs()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionKind {
    SwitchProgram,
    OverlayControl,
    MediaPlayback,
    TitleAnimation,
    DataSourceRow,
    SegmentMarker,
}

impl ActionKind {
    const ALL: [Self; 6] = [
        Self::SwitchProgram,
        Self::OverlayControl,
        Self::MediaPlayback,
        Self::TitleAnimation,
        Self::DataSourceRow,
        Self::SegmentMarker,
    ];

    const fn from_action(action: &RundownCueAction) -> Self {
        match action {
            RundownCueAction::SwitchProgram { .. } => Self::SwitchProgram,
            RundownCueAction::OverlayControl { .. } => Self::OverlayControl,
            RundownCueAction::MediaPlayback { .. } => Self::MediaPlayback,
            RundownCueAction::TitleAnimation { .. } => Self::TitleAnimation,
            RundownCueAction::DataSourceRow { .. } => Self::DataSourceRow,
            RundownCueAction::SegmentMarker => Self::SegmentMarker,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::SwitchProgram => tr(M::RunSwitch),
            Self::OverlayControl => tr(M::RunOverlay),
            Self::MediaPlayback => tr(M::RunMedia),
            Self::TitleAnimation => tr(M::DesktopTitle),
            Self::DataSourceRow => tr(M::Sources),
            Self::SegmentMarker => tr(M::RunMarker),
        }
    }

    fn build_default(
        self,
        snapshot: &StudioSnapshot,
        current: &RundownCueAction,
    ) -> RundownCueAction {
        let reuse_any = current
            .target_input_id()
            .filter(|id| snapshot.contains_input(*id));
        match self {
            Self::SwitchProgram => RundownCueAction::SwitchProgram {
                input_id: reuse_any
                    .or_else(|| snapshot.inputs.first().map(|r| r.id))
                    .unwrap_or_default(),
                playlist_index: None,
                cue_point_id: None,
                overlay_action: None,
            },
            Self::OverlayControl => RundownCueAction::OverlayControl {
                channel: OverlayChannel::Channel1,
                operation: RundownOverlayOperation::In,
                input_id: reuse_any.or_else(|| snapshot.inputs.first().map(|r| r.id)),
            },
            Self::MediaPlayback => RundownCueAction::MediaPlayback {
                input_id: reuse_any
                    .filter(|id| {
                        snapshot
                            .input_by_id(*id)
                            .is_some_and(|r| r.kind().is_time_based())
                    })
                    .or_else(|| {
                        snapshot
                            .inputs
                            .iter()
                            .find(|r| r.kind().is_time_based())
                            .map(|r| r.id)
                    })
                    .unwrap_or_default(),
                operation: RundownMediaOperation::Play,
                playlist_index: None,
                cue_point_id: None,
            },
            Self::TitleAnimation => RundownCueAction::TitleAnimation {
                input_id: reuse_any
                    .filter(|id| {
                        snapshot
                            .input_by_id(*id)
                            .is_some_and(|r| r.kind() == InputKind::Title)
                    })
                    .or_else(|| {
                        snapshot
                            .inputs
                            .iter()
                            .find(|r| r.kind() == InputKind::Title)
                            .map(|r| r.id)
                    })
                    .unwrap_or_default(),
                phase: TitlePlaybackPhase::Intro,
            },
            Self::DataSourceRow => RundownCueAction::DataSourceRow {
                source_id: snapshot
                    .data_sources
                    .first()
                    .map_or_else(DataSourceId::new, |s| s.id),
                operation: RundownDataRowOperation::Step { delta: 1 },
            },
            Self::SegmentMarker => RundownCueAction::SegmentMarker,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairedOverlayKind {
    None,
    OverlayIn,
    OverlayOut,
    OverlayToggle,
    OverlayOff,
    ClearAll,
}

impl PairedOverlayKind {
    const ALL: [Self; 6] = [
        Self::None,
        Self::OverlayIn,
        Self::OverlayOut,
        Self::OverlayToggle,
        Self::OverlayOff,
        Self::ClearAll,
    ];

    const fn from_option(action: Option<&PairedOverlayAction>) -> Self {
        match action {
            None => Self::None,
            Some(PairedOverlayAction::OverlayIn { .. }) => Self::OverlayIn,
            Some(PairedOverlayAction::OverlayOut { .. }) => Self::OverlayOut,
            Some(PairedOverlayAction::OverlayToggle { .. }) => Self::OverlayToggle,
            Some(PairedOverlayAction::OverlayOff { .. }) => Self::OverlayOff,
            Some(PairedOverlayAction::ClearAll { .. }) => Self::ClearAll,
        }
    }

    fn label(self) -> String {
        match self {
            Self::None => tr(M::DesktopNone).to_owned(),
            Self::OverlayIn => tr(M::DesktopOnOverlayIn).to_owned(),
            Self::OverlayOut => tr(M::DesktopOnOverlayOut).to_owned(),
            Self::OverlayToggle => format!(
                "{} ({}/{})",
                tr(M::RunOverlay),
                tr(M::CameraOn),
                tr(M::CameraOff),
            ),
            Self::OverlayOff => format!("{} {}", tr(M::RunOverlay), tr(M::Off)),
            Self::ClearAll => format!("{} {}", tr(M::TrimClear), tr(M::DesktopAll)),
        }
    }

    fn build_default(
        self,
        snapshot: &StudioSnapshot,
        current: Option<&PairedOverlayAction>,
    ) -> Option<PairedOverlayAction> {
        let channel = match current {
            Some(
                PairedOverlayAction::OverlayIn { channel, .. }
                | PairedOverlayAction::OverlayOut { channel }
                | PairedOverlayAction::OverlayToggle { channel, .. }
                | PairedOverlayAction::OverlayOff { channel },
            ) => *channel,
            _ => OverlayChannel::Channel1,
        };
        let input_id = match current {
            Some(
                PairedOverlayAction::OverlayIn { input_id, .. }
                | PairedOverlayAction::OverlayToggle { input_id, .. },
            ) => *input_id,
            _ => snapshot.inputs.first().map_or_else(InputId::new, |r| r.id),
        };
        match self {
            Self::None => None,
            Self::OverlayIn => Some(PairedOverlayAction::OverlayIn { channel, input_id }),
            Self::OverlayOut => Some(PairedOverlayAction::OverlayOut { channel }),
            Self::OverlayToggle => Some(PairedOverlayAction::OverlayToggle { channel, input_id }),
            Self::OverlayOff => Some(PairedOverlayAction::OverlayOff { channel }),
            Self::ClearAll => Some(PairedOverlayAction::ClearAll { immediate: false }),
        }
    }
}
