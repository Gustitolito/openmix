use egui::{Color32, Rect, RichText, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    AudioBusId, CoreCommand, InputKind, InputRecord, MixId, OverlayChannel, OverlayState,
    StudioSnapshot, TBarState, TransitionKind, TransitionSlotIndex,
};

use crate::app::{FrameData, StudioApp, timecode};
use crate::backend::{ActiveModal, InputSettingsTab, OutputSettingsTab};
use crate::mixer::amplitude_dbfs;
use crate::palette::{
    BG_CANVAS, BG_CARD, BG_ELEVATED, BG_PANEL, BORDER_FOCUS, BORDER_SUBTLE, MENU_LABEL, OVERLAY_4,
    SETTINGS_LABEL, STATUS_FTB, STATUS_WARN, TALLY_PREVIEW, TALLY_PROGRAM, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, icon, mono, overlay_color,
};

impl StudioApp {
    pub(crate) fn deck(&mut self, ui: &mut Ui, frame: &FrameData) {
        let rect = ui.max_rect();
        let deck_width: f32 = if self.breakpoint == crate::Breakpoint::Wide {
            236.0
        } else {
            204.0
        };
        let middle = Rect::from_center_size(
            rect.center(),
            vec2(deck_width.min(rect.width() * 0.45), rect.height()),
        );
        let preview = Rect::from_min_max(
            rect.min,
            pos2((middle.left() - 8.0).max(rect.left()), rect.bottom()),
        );
        let program = Rect::from_min_max(
            pos2((middle.right() + 8.0).min(rect.right()), rect.top()),
            rect.max,
        );
        for (area, on_air) in [(preview, false), (program, true)] {
            ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                self.monitor(ui, frame, on_air);
            });
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(middle), |ui| {
            self.transitions(ui, &frame.snapshot);
        });
    }

    fn monitor(&mut self, ui: &mut Ui, frame: &FrameData, on_air: bool) {
        let snapshot = &frame.snapshot;
        let mix = snapshot.mix(self.state.active_mix);
        let id = if on_air { mix.program } else { mix.preview };
        let input = id.and_then(|id| snapshot.input_by_id(id));
        let area = ui.max_rect();
        ui.set_clip_rect(area.intersect(ui.clip_rect()));
        ui.painter().rect_filled(area, 4.0, BG_PANEL);
        self.monitor_header(ui, frame, on_air, mix.id, input);
        let space = ui.available_rect_before_wrap().intersect(area).shrink(3.0);
        let width = space
            .width()
            .max(0.0)
            .min(space.height().max(0.0) * 16.0 / 9.0);
        let fitted = Rect::from_center_size(space.center(), vec2(width, width * 9.0 / 16.0));
        self.monitor_rects[usize::from(on_air)] = fitted;
        let target = if on_air {
            SurfaceTarget::Program(mix.id)
        } else {
            SurfaceTarget::Preview(mix.id)
        };
        self.paint_surface(
            ui,
            fitted,
            target,
            if on_air { "Program" } else { "Preview" },
        );
        let stroke = if on_air {
            Stroke::new(3.0, TALLY_PROGRAM)
        } else if input.is_some_and(|input| input.kind() != InputKind::Blank) {
            Stroke::new(3.0, TALLY_PREVIEW)
        } else {
            Stroke::new(1.0, BORDER_SUBTLE)
        };
        ui.painter()
            .rect_stroke(fitted, 2.0, stroke, StrokeKind::Inside);
        if self.state.show_safe_guides {
            let stroke = Stroke::new(1.0, TEXT_SECONDARY);
            for ratio in [0.8, 0.9] {
                ui.painter().rect_stroke(
                    Rect::from_center_size(fitted.center(), fitted.size() * ratio),
                    0.0,
                    stroke,
                    StrokeKind::Inside,
                );
            }
            let center = fitted.center();
            ui.painter()
                .line_segment([center - vec2(6.0, 0.0), center + vec2(6.0, 0.0)], stroke);
            ui.painter()
                .line_segment([center - vec2(0.0, 6.0), center + vec2(0.0, 6.0)], stroke);
        }
        if on_air && mix.id == MixId::Main && mix.fade_to_black.active {
            ui.painter()
                .rect_filled(fitted.shrink(3.0), 0.0, Color32::from_black_alpha(70));
            ui.painter().text(
                fitted.center(),
                egui::Align2::CENTER_CENTER,
                "FTB",
                egui::FontId::proportional(24.0),
                TEXT_PRIMARY,
            );
        }
    }

    fn monitor_header(
        &mut self,
        ui: &mut Ui,
        frame: &FrameData,
        on_air: bool,
        mix: MixId,
        input: Option<&InputRecord>,
    ) {
        let snapshot = &frame.snapshot;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(if on_air { "PGM · ON AIR" } else { "PRV" })
                    .strong()
                    .background_color(if on_air { TALLY_PROGRAM } else { TALLY_PREVIEW }),
            );
            if mix != MixId::Main {
                ui.label(mono(format!("MIX {}", mix.index() + 1)));
            }
            if let Some(input) = input {
                ui.label(mono(format!("#{}", input.slot.get())));
                ui.add(egui::Label::new(&input.title).truncate())
                    .on_hover_text(&input.title);
            } else {
                ui.label("Unassigned");
            }
            if icon(ui, "+", "Toggle monitor safe guides").clicked() {
                self.state.show_safe_guides = !self.state.show_safe_guides;
            }
            if on_air {
                let elapsed = output_elapsed(snapshot);
                if elapsed > 0
                    || snapshot.outputs.streaming.any_active()
                    || snapshot.outputs.recording.active
                {
                    ui.label(mono(timecode(elapsed)));
                }
                let meter = frame.meters.buses[AudioBusId::Master.index()];
                ui.label(mono(format!(
                    "M {:.1} dBFS",
                    amplitude_dbfs(meter.peak_left).max(amplitude_dbfs(meter.peak_right))
                )));
            } else {
                if let Some(input) = input {
                    let id = input.id;
                    let active = input.audio.solo && input.audio.solo_pfl;
                    if ui
                        .add_sized([36.0, 22.0], egui::Button::new("PFL").selected(active))
                        .on_hover_text("Cue preview input to headphones")
                        .clicked()
                        && (active || self.core(CoreCommand::SetInputSoloPfl { id, pfl: true }))
                    {
                        self.core(CoreCommand::SetInputSolo { id, solo: !active });
                    }
                    if icon(ui, SETTINGS_LABEL, "Preview input settings").clicked() {
                        self.settings(input.id, InputSettingsTab::General);
                    }
                }
                ui.label(mono(format!(
                    "{}×{} · {:.2}",
                    snapshot.production.width,
                    snapshot.production.height,
                    snapshot.production.frame_rate.as_f64()
                )));
            }
        });
    }

    pub(crate) fn paint_surface(&self, ui: &Ui, rect: Rect, target: SurfaceTarget, label: &str) {
        if let Some(surface) = self.surfaces.get(target) {
            let [width, height] = [surface.width, surface.height];
            #[allow(clippy::cast_precision_loss)]
            let aspect = width.max(1) as f32 / height.max(1) as f32;
            let width = rect.width().min(rect.height() * aspect);
            let image = Rect::from_center_size(rect.center(), vec2(width, width / aspect));
            ui.painter().rect_filled(rect, 2.0, BG_CANVAS);
            ui.painter().image(
                surface.texture_id,
                image,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().rect_filled(rect, 2.0, BG_CANVAS);
            let stroke = Stroke::new(1.0, BORDER_SUBTLE);
            ui.painter()
                .line_segment([rect.left_top(), rect.right_bottom()], stroke);
            ui.painter()
                .line_segment([rect.right_top(), rect.left_bottom()], stroke);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(12.0),
                TEXT_SECONDARY,
            );
        }
    }

    fn transitions(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        ui.painter().rect_filled(ui.max_rect(), 4.0, BG_PANEL);
        let mix = self.state.active_mix;
        ui.horizontal(|ui| {
            if ui
                .add_sized([60.0, 32.0], egui::Button::new("CUT"))
                .on_hover_text("Space")
                .clicked()
            {
                self.core(CoreCommand::Cut { mix });
            }
            let preview = snapshot.mix(mix).preview;
            if ui
                .add_enabled(
                    preview.is_some(),
                    egui::Button::new("QUICK PLAY").min_size(vec2(96.0, 32.0)),
                )
                .clicked()
                && let Some(input) = preview
            {
                self.core(CoreCommand::QuickPlay { mix, input });
            }
        });
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 53.0).max(94.0));
                for slot in TransitionSlotIndex::ALL {
                    self.transition_row(ui, snapshot, slot);
                }
            });
            self.tbar(ui, snapshot.mix(mix).tbar);
        });
        ui.horizontal(|ui| {
            let ftb = &snapshot.mix(MixId::Main).fade_to_black;
            let pulse = ui.input(|i| (i.time * 2.0).fract() < 0.5);
            let color = if !ftb.active {
                BG_ELEVATED
            } else if pulse {
                STATUS_FTB
            } else {
                TALLY_PROGRAM
            };
            if ui
                .add(
                    egui::Button::new("MAIN FTB")
                        .fill(color)
                        .min_size(vec2(0.0, 32.0)),
                )
                .on_hover_text("Fade Main to black (F9)")
                .clicked()
            {
                self.core(CoreCommand::ToggleFadeToBlack);
            }
            for channel in OverlayChannel::ALL {
                self.overlay_button(ui, snapshot, channel);
            }
        });
    }

    fn transition_row(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        slot: TransitionSlotIndex,
    ) {
        let mix = self.state.active_mix;
        let mut config = *snapshot.transitions.slot(slot);
        ui.push_id(slot, |ui| {
            ui.horizontal(|ui| {
                let number = slot.index() + 1;
                let label = format!("T{number} · {:?} {}ms", config.effect, config.duration_ms);
                let width = (ui.available_width() - 29.0).max(60.0);
                let response = ui
                    .add_sized([width, 32.0], egui::Button::new(label).truncate())
                    .on_hover_text(format!("Trigger transition (F{number})"));
                if let Some((trigger_mix, trigger_slot, revision)) = self.transition_slot
                    && trigger_mix == mix
                    && trigger_slot == slot
                    && snapshot.revision > revision
                    && let Some(active) = &snapshot.mix(mix).active_transition
                    && active.kind == config.effect
                {
                    let rect = Rect::from_min_size(
                        response.rect.left_bottom() - vec2(0.0, 3.0),
                        vec2(response.rect.width() * active.progress.clamp(0.0, 1.0), 3.0),
                    );
                    ui.painter().rect_filled(rect, 1.0, BORDER_FOCUS);
                }
                if response.clicked() {
                    self.trigger_slot(slot, snapshot);
                }
                ui.menu_button(MENU_LABEL, |ui| {
                    let changed = choose(ui, "Effect", &mut config.effect, &TransitionKind::ALL);
                    if ui
                        .add(
                            egui::DragValue::new(&mut config.duration_ms)
                                .range(0..=30_000)
                                .suffix(" ms"),
                        )
                        .changed()
                        || changed
                    {
                        self.core(CoreCommand::ConfigureTransitionSlot { config });
                    }
                })
                .response
                .on_hover_text("Configure transition");
            })
        });
    }

    fn overlay_button(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, channel: OverlayChannel) {
        let overlay = snapshot.overlay(channel);
        let number = channel.index() + 1;
        let color = overlay_color(channel);
        let response = status_pill(
            ui,
            &number.to_string(),
            overlay.state,
            overlay.progress,
            color,
        );
        let name = overlay
            .input
            .and_then(|id| snapshot.input_by_id(id))
            .map_or("Unassigned", |input| &input.title);
        let label = format!(
            "Overlay {number} · {:?} · {name} · Shift+{number}",
            overlay.state
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
        let response = response.on_hover_text(label);
        let preview = snapshot.mix(MixId::Main).preview;
        if response.clicked() {
            if ui.input(|input| input.modifiers.shift) {
                if let Some(input) = preview {
                    self.core(CoreCommand::OverlayPreview { channel, input });
                }
            } else if let Some(input) = overlay.input.or(overlay.last_input).or(preview) {
                self.core(CoreCommand::OverlayToggle { channel, input });
            }
        }
        response.context_menu(|ui| {
            let mut effect = overlay.effect;
            let mut duration_ms = overlay.duration_ms;
            let mut layout = overlay.layout;
            let mut auto_off = overlay.auto_off_ms.unwrap_or(0);
            let mut changed = choose(ui, "Overlay effect", &mut effect, &TransitionKind::ALL);
            changed |= ui
                .add(
                    egui::DragValue::new(&mut duration_ms)
                        .range(0..=30_000)
                        .suffix(" ms"),
                )
                .changed();
            changed |= ui
                .checkbox(&mut layout.full_screen, "Fullscreen overlay")
                .changed();
            if !layout.full_screen {
                changed |= crate::dialogs::transform_fields(ui, &mut layout.transform, false);
                changed |= crate::dialogs::crop_fields(ui, &mut layout.crop);
            }
            changed |= ui
                .add(
                    egui::DragValue::new(&mut auto_off)
                        .prefix("Auto-off ")
                        .suffix(" ms")
                        .range(0..=u32::MAX),
                )
                .changed();
            if changed {
                self.core(CoreCommand::ConfigureOverlay {
                    channel,
                    effect,
                    duration_ms,
                    is_stinger: effect.stinger_slot().is_some(),
                    stinger_slot: effect.stinger_slot(),
                    layout,
                    auto_off_ms: (auto_off > 0).then_some(auto_off),
                });
            }
        });
    }

    pub(crate) fn tbar(&mut self, ui: &mut Ui, tbar: TBarState) {
        ui.vertical(|ui| {
            let (rect, response) =
                ui.allocate_exact_size(vec2(41.0, 125.0), Sense::click_and_drag());
            let travel = rect.shrink2(vec2(0.0, 7.0));
            response.widget_info(|| WidgetInfo::slider(true, f64::from(tbar.position), "T-Bar"));
            let response = response.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            let raw = tbar.raw_to_logical(tbar.position);
            let y = egui::lerp(travel.y_range(), raw);
            ui.painter().line_segment(
                [
                    pos2(rect.center().x, travel.top()),
                    pos2(rect.center().x, travel.bottom()),
                ],
                Stroke::new(5.0, BORDER_SUBTLE),
            );
            ui.painter().rect_filled(
                Rect::from_center_size(pos2(rect.center().x, y), vec2(33.0, 12.0)),
                3.0,
                BORDER_FOCUS,
            );
            let pointer = response
                .interact_pointer_pos()
                .or_else(|| ui.input(|i| i.pointer.latest_pos()));
            let mix = self.state.active_mix;
            if response.double_clicked() {
                self.core(CoreCommand::SetTBar {
                    mix,
                    position: if tbar.position >= 0.5 { 1.0 } else { 0.0 },
                });
            } else if (response.clicked() || response.dragged() || response.drag_stopped())
                && let Some(pointer) = pointer
            {
                let raw = ((pointer.y - travel.top()) / travel.height()).clamp(0.0, 1.0);
                if response.drag_started() {
                    self.state.tbar_drag_start_y = pointer.y;
                    self.state.tbar_drag_start_raw = raw;
                }
                let release = response.clicked() || response.drag_stopped();
                self.apply_tbar(tbar, raw, release);
            } else if self.state.tbar_dragging
                && !ui.input(|i| i.pointer.primary_down())
                && let Some(raw) = self.tbar_last_raw
            {
                self.apply_tbar(tbar, raw, true);
            }
            ui.label(mono(format!("{:.0}%", tbar.position * 100.0)));
        });
    }

    fn apply_tbar(&mut self, tbar: TBarState, raw: f32, release: bool) {
        let logical = tbar.raw_to_logical(raw);
        let position = if release {
            if logical <= 0.03 {
                0.0
            } else if logical >= 0.97 {
                1.0
            } else {
                logical
            }
        } else {
            // Endpoints commit in core, so keep them available for the release gesture.
            logical.clamp(f32::EPSILON, 1.0 - f32::EPSILON)
        };
        if release || self.tbar_last_raw != Some(raw) {
            self.core(CoreCommand::SetTBar {
                mix: self.state.active_mix,
                position,
            });
        }
        self.state.tbar_dragging = !release;
        self.tbar_last_raw = (!release).then_some(raw);
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn transport(&mut self, ui: &mut Ui, frame: &FrameData) {
        let output = &frame.snapshot.outputs;
        ui.painter().rect_filled(ui.max_rect(), 4.0, BG_PANEL);
        ui.horizontal_wrapped(|ui| {
            self.quick_add(ui);
            let streaming = output.streaming.any_active();
            let stream_elapsed = output
                .streaming
                .channels
                .iter()
                .map(|channel| channel.elapsed_ms)
                .max()
                .unwrap_or(0);
            let live = output
                .streaming
                .channels
                .iter()
                .any(|channel| channel.status == openmix_core::StreamStatus::Live);
            for (title, active, elapsed, color, tab, cmd) in [
                (
                    "REC",
                    output.recording.active,
                    Some(output.recording.elapsed_ms),
                    TALLY_PROGRAM,
                    OutputSettingsTab::Recording,
                    CoreCommand::SetRecording {
                        active: !output.recording.active,
                    },
                ),
                (
                    "STREAM",
                    streaming,
                    Some(stream_elapsed),
                    if live { TALLY_PROGRAM } else { STATUS_WARN },
                    OutputSettingsTab::Streaming,
                    CoreCommand::SetStreaming {
                        channel: None,
                        active: !streaming,
                    },
                ),
                (
                    "ISO",
                    output.iso_recorder.active,
                    Some(output.iso_recorder.elapsed_ms),
                    TALLY_PROGRAM,
                    OutputSettingsTab::IsoRecord,
                    CoreCommand::SetIsoRecorder {
                        active: !output.iso_recorder.active,
                    },
                ),
                (
                    "EXT",
                    output.external.active,
                    Some(output.external.elapsed_ms),
                    TALLY_PROGRAM,
                    OutputSettingsTab::ExternalFullscreen,
                    CoreCommand::SetExternalOutput {
                        active: !output.external.active,
                    },
                ),
                (
                    "FS",
                    output.fullscreen.active,
                    None,
                    TALLY_PROGRAM,
                    OutputSettingsTab::ExternalFullscreen,
                    CoreCommand::SetFullscreen {
                        output_index: 1,
                        active: !output.fullscreen.active,
                    },
                ),
                (
                    "PLAYLIST",
                    output.playlist.active,
                    None,
                    TALLY_PROGRAM,
                    OutputSettingsTab::ExternalFullscreen,
                    CoreCommand::SetPlaylistActive {
                        active: !output.playlist.active,
                        playlist_name: None,
                    },
                ),
            ] {
                ui.horizontal(|ui| {
                    let text = if active {
                        elapsed.map_or_else(
                            || format!("{title} ON"),
                            |ms| format!("{title} {}", timecode(ms)),
                        )
                    } else {
                        title.into()
                    };
                    let button = egui::Button::new(mono(text)).fill(if active {
                        color
                    } else {
                        BG_ELEVATED
                    });
                    let response = ui.add(button);
                    if response.clicked() {
                        self.core(cmd);
                    }
                    if title == "STREAM" {
                        stream_health(ui, &response, &output.streaming);
                    }
                    if icon(ui, SETTINGS_LABEL, &format!("{title} settings")).clicked() {
                        self.state.open_modal = Some(ActiveModal::OutputSettings(tab));
                    }
                });
            }
            ui.separator();
            telemetry(ui, frame);
        });
    }

    fn quick_add(&mut self, ui: &mut Ui) {
        if ui.button("+ Add Input").on_hover_text("Ctrl+I").clicked() {
            self.open_add();
        }
        ui.menu_button(MENU_LABEL, |ui| {
            for (title, source) in [
                ("Blank", openmix_core::InputSourceConfig::Blank),
                (
                    "Color",
                    openmix_core::InputSourceConfig::Color {
                        rgba: [0, 0, 0, 255],
                    },
                ),
                (
                    "Test Pattern",
                    openmix_core::InputSourceConfig::TestPattern {
                        pattern: openmix_core::TestPatternKind::SmpteBars,
                        animated: false,
                    },
                ),
            ] {
                if ui.button(title).clicked()
                    && self.add(title.into(), openmix_core::InputCategory::None, source)
                {
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text("Quick add input");
    }
}

fn stream_health(ui: &mut Ui, response: &egui::Response, streaming: &openmix_core::StreamingState) {
    let health = streaming
        .channels
        .iter()
        .map(|channel| format!("{} {:?}", channel.channel, channel.status))
        .collect::<Vec<_>>()
        .join("\n");
    response.clone().on_hover_text(health);
    for channel in &streaming.channels {
        use openmix_core::StreamStatus;
        let (rect, response) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
        let center = rect.center();
        let painter = ui.painter();
        match channel.status {
            StreamStatus::Live => {
                painter.circle_filled(center, 3.5, TALLY_PROGRAM);
            }
            StreamStatus::Connecting | StreamStatus::Reconnecting { .. } => {
                painter.circle_filled(center, 3.5, STATUS_WARN);
            }
            StreamStatus::Error(_) => {
                let stroke = Stroke::new(1.5, TALLY_PROGRAM);
                for diagonal in [vec2(3.0, 3.0), vec2(3.0, -3.0)] {
                    painter.line_segment([center - diagonal, center + diagonal], stroke);
                }
            }
            StreamStatus::Stopped => {
                painter.circle_stroke(center, 3.5, Stroke::new(1.2, TEXT_MUTED));
            }
        }
        response.on_hover_text(format!("Stream {} · {:?}", channel.channel, channel.status));
    }
}

fn output_elapsed(snapshot: &StudioSnapshot) -> u64 {
    let outputs = &snapshot.outputs;
    outputs
        .streaming
        .channels
        .iter()
        .filter(|channel| channel.status.is_active())
        .map(|channel| channel.elapsed_ms)
        .chain(
            outputs
                .recording
                .active
                .then_some(outputs.recording.elapsed_ms),
        )
        .max()
        .unwrap_or(0)
}

pub(crate) fn status_pill(
    ui: &mut Ui,
    label: &str,
    state: OverlayState,
    progress: f32,
    color: Color32,
) -> egui::Response {
    let fill = if state == OverlayState::OnAir {
        color
    } else {
        BG_CARD
    };
    let text = if state == OverlayState::OnAir && color != OVERLAY_4 {
        Color32::BLACK
    } else {
        TEXT_PRIMARY
    };
    let response = ui.add_sized(
        [22.0, 22.0],
        egui::Button::new(RichText::new(label).color(text)).fill(fill),
    );
    if state == OverlayState::Previewing {
        let rect = response.rect.shrink(1.0);
        for (start, end) in [
            (rect.left_top(), rect.right_top()),
            (rect.right_top(), rect.right_bottom()),
            (rect.right_bottom(), rect.left_bottom()),
            (rect.left_bottom(), rect.left_top()),
        ] {
            ui.painter().add(egui::Shape::dashed_line(
                &[start, end],
                Stroke::new(2.0, color),
                3.0,
                2.0,
            ));
        }
    } else if matches!(
        state,
        OverlayState::TransitionIn | OverlayState::TransitionOut
    ) {
        ui.painter().rect_filled(
            Rect::from_min_size(
                response.rect.left_bottom() - vec2(0.0, 3.0),
                vec2(progress.clamp(0.0, 1.0) * response.rect.width(), 3.0),
            ),
            1.0,
            color,
        );
    }
    response
}

pub(crate) fn choose<T: Copy + PartialEq + std::fmt::Debug>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    options: &[T],
) -> bool {
    let previous = *value;
    egui::ComboBox::from_label(label)
        .selected_text(format!("{value:?}"))
        .show_ui(ui, |ui| {
            for &option in options {
                ui.selectable_value(value, option, format!("{option:?}"));
            }
        });
    *value != previous
}

pub(crate) fn telemetry(ui: &mut Ui, frame: &FrameData) {
    let values = frame.telemetry;
    let fps_ratio = if values.fps_target > 0.0 {
        values.fps_actual / values.fps_target
    } else {
        1.0
    };
    let dropped = values
        .dropped_compositor
        .saturating_add(values.dropped_encoder);
    for (text, color) in [
        (
            format!("{:.2}/{:.0} FPS", values.fps_actual, values.fps_target),
            if fps_ratio < 0.85 {
                TALLY_PROGRAM
            } else if fps_ratio < 0.95 {
                STATUS_WARN
            } else {
                TEXT_SECONDARY
            },
        ),
        (
            format!("{:.1} ms", values.render_ms),
            if values.render_ms > 16.6 {
                TALLY_PROGRAM
            } else if values.render_ms > 12.0 {
                STATUS_WARN
            } else {
                TEXT_SECONDARY
            },
        ),
        (
            format!("CPU {:.0}% · GPU {:.0}%", values.cpu_pct, values.gpu_pct),
            TEXT_SECONDARY,
        ),
        (
            format!("DROP {dropped}"),
            if dropped > 0 {
                STATUS_WARN
            } else {
                TEXT_SECONDARY
            },
        ),
        (
            format!("{:.1} LUFS", frame.meters.master_loudness.short_term_lufs),
            TEXT_SECONDARY,
        ),
    ] {
        ui.label(mono(text).color(color));
    }
}
