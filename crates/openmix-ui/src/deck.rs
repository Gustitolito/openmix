use crate::i18n::{decimal, format, shortcut_hint, tr};
use egui::{Color32, Rect, RichText, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    AudioBusId, CoreCommand, InputKind, InputRecord, MixId, OverlayChannel, OverlayState,
    StudioSnapshot, TBarState, TransitionKind, TransitionSlotIndex,
};
use openmix_i18n::Message;

use crate::app::{FrameData, StudioApp, timecode};
use crate::backend::{ActiveModal, InputSettingsTab, OutputSettingsTab};
use crate::mixer::amplitude_dbfs;
use crate::palette::{
    BG_CANVAS, BG_CARD, BG_ELEVATED, BG_PANEL, BORDER_FOCUS, BORDER_SUBTLE, MENU_LABEL, OVERLAY_4,
    STATUS_FTB, STATUS_WARN, TALLY_PREVIEW, TALLY_PROGRAM, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, icon, mono, overlay_color,
};
use crate::texture::paint_aspect_fitted;

impl StudioApp {
    pub(crate) fn deck(&mut self, ui: &mut Ui, frame: &FrameData) {
        let mut rect = ui.max_rect();
        let vertical = &frame.snapshot.outputs.dual_canvas;
        if vertical.enabled && self.show_vertical {
            let aspect = f32::from(u16::try_from(vertical.width).unwrap_or(1080))
                / f32::from(u16::try_from(vertical.height).unwrap_or(1920));
            let width = (rect.height() * aspect).min(rect.width() * 0.18);
            let area = Rect::from_min_max(pos2(rect.right() - width, rect.top()), rect.max);
            rect.max.x = area.left() - 8.;
            self.vertical_monitor(ui, area, aspect, vertical);
        }
        let deck_width: f32 = if self.breakpoint == crate::Breakpoint::Wide {
            236.0
        } else {
            204.0
        };
        // Reserve both action rows before splitting the remaining space between monitors.
        let button_width = |key| {
            ui.painter()
                .layout_no_wrap(
                    tr(key).into(),
                    egui::TextStyle::Button.resolve(ui.style()),
                    TEXT_PRIMARY,
                )
                .size()
                .x
                + 2.0 * ui.spacing().button_padding.x
                + 2.0
        };
        let gap = ui.spacing().item_spacing.x;
        let deck_width = deck_width
            .max(
                button_width(Message::Cut).max(60.0)
                    + gap
                    + button_width(Message::DesktopQuickPlay).max(96.0),
            )
            .max(
                button_width(Message::DesktopMainFtb).max(button_width(Message::EffectStinger))
                    + 4.0 * (22.0 + gap),
            );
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
            ui.set_clip_rect(middle.intersect(ui.clip_rect()));
            self.transitions(ui, &frame.snapshot);
        });
    }

    fn vertical_monitor(
        &self,
        ui: &Ui,
        area: Rect,
        aspect: f32,
        config: &openmix_core::DualCanvasConfig,
    ) {
        let width = area.width().min(area.height() * aspect);
        let picture = Rect::from_center_size(area.center(), vec2(width, width / aspect));
        ui.painter().rect_filled(area, 4., BG_PANEL);
        self.paint_surface(ui, picture, SurfaceTarget::VerticalProgram, "9:16");
        for &[l, t, r, b] in config.safe_area.guides() {
            let guide = Rect::from_min_max(
                picture.min + picture.size() * vec2(l, t),
                picture.max - picture.size() * vec2(r, b),
            );
            ui.painter().rect_stroke(
                guide,
                0.,
                Stroke::new(2., Color32::BLACK),
                StrokeKind::Outside,
            );
            ui.painter().rect_stroke(
                guide,
                0.,
                Stroke::new(1., Color32::WHITE),
                StrokeKind::Inside,
            );
        }
        ui.interact(area, ui.scope_id().with("vertical-monitor"), Sense::hover())
            .on_hover_text(tr(Message::VerticalProgram));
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
            if on_air {
                tr(Message::Program)
            } else {
                tr(Message::Preview)
            },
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
                tr(Message::DesktopFtb),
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
                RichText::new(if on_air {
                    tr(Message::DesktopOnAir)
                } else {
                    tr(Message::Prv)
                })
                .strong()
                .background_color(if on_air {
                    TALLY_PROGRAM
                } else {
                    TALLY_PREVIEW
                }),
            );
            if mix != MixId::Main {
                ui.label(mono(format(
                    Message::DesktopMixNumber,
                    &[("number", &(mix.index() + 1).to_string())],
                )));
            }
            if let Some(input) = input {
                ui.label(mono(format(
                    Message::DesktopSlot,
                    &[("slot", &input.slot.get().to_string())],
                )));
                ui.add(egui::Label::new(&input.title).truncate())
                    .on_hover_text(&input.title);
            } else {
                ui.label(tr(Message::DesktopUnassigned));
            }
            if icon(ui, "+", tr(Message::DesktopSafeGuides)).clicked() {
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
                ui.label(mono(format(
                    Message::DesktopMasterLevel,
                    &[(
                        "level",
                        &decimal(
                            amplitude_dbfs(meter.peak_left).max(amplitude_dbfs(meter.peak_right)),
                            1,
                        ),
                    )],
                )));
            } else {
                if let Some(input) = input {
                    let id = input.id;
                    let active = input.audio.solo && input.audio.solo_pfl;
                    if ui
                        .add(
                            egui::Button::new(tr(Message::DesktopPfl))
                                .min_size(vec2(36.0, 22.0))
                                .selected(active),
                        )
                        .on_hover_text(tr(Message::DesktopCuePreview))
                        .clicked()
                        && (active || self.core(CoreCommand::SetInputSoloPfl { id, pfl: true }))
                    {
                        self.core(CoreCommand::SetInputSolo { id, solo: !active });
                    }
                    if icon(
                        ui,
                        tr(Message::DesktopConfigShort),
                        tr(Message::DesktopPreviewSettings),
                    )
                    .clicked()
                    {
                        self.settings(input.id, InputSettingsTab::General);
                    }
                }
                ui.label(mono(format(
                    Message::DesktopProduction,
                    &[
                        ("width", &snapshot.production.width.to_string()),
                        ("height", &snapshot.production.height.to_string()),
                        ("fps", &decimal(snapshot.production.frame_rate.as_f64(), 2)),
                    ],
                )));
            }
        });
    }

    pub(crate) fn paint_surface(&self, ui: &Ui, rect: Rect, target: SurfaceTarget, label: &str) {
        if let Some(surface) = self.surfaces.get(target) {
            ui.painter().rect_filled(rect, 2.0, BG_CANVAS);
            paint_aspect_fitted(ui, rect, surface);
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
        ui.spacing_mut().item_spacing.y = 1.0;
        let mix = self.state.active_mix;
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(tr(Message::Cut)).min_size(vec2(60.0, 32.0)))
                .on_hover_text(tr(Message::DesktopSpace))
                .clicked()
            {
                self.core(CoreCommand::Cut { mix });
            }
            let preview = snapshot.mix(mix).preview;
            if ui
                .add_enabled(
                    preview.is_some(),
                    egui::Button::new(tr(Message::DesktopQuickPlay)).min_size(vec2(96.0, 32.0)),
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
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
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
                        egui::Button::new(tr(Message::DesktopMainFtb))
                            .fill(color)
                            .min_size(vec2(0.0, 32.0)),
                    )
                    .on_hover_text(tr(Message::DesktopFadeMain))
                    .clicked()
                {
                    self.core(CoreCommand::ToggleFadeToBlack);
                }
                self.stinger_menu(ui, snapshot);
            });
            ui.vertical(|ui| {
                for bank in OverlayChannel::ALL.chunks(4) {
                    ui.horizontal(|ui| {
                        for &channel in bank {
                            self.overlay_button(ui, snapshot, channel);
                        }
                    });
                }
            });
        });
    }

    fn stinger_menu(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        ui.menu_button(tr(Message::EffectStinger), |ui| {
            for stored in snapshot.transitions.all_stingers() {
                let mut config = stored.clone();
                let kind = TransitionKind::from_stinger_slot(config.slot);
                ui.menu_button(effect_name(kind), |ui| {
                    let mix = self.state.active_mix;
                    let bus = snapshot.mix(mix);
                    if ui
                        .add_enabled(
                            stored.input_id.is_some()
                                && bus.preview.is_some()
                                && bus.active_transition.is_none(),
                            egui::Button::new(tr(Message::DesktopRunStinger)),
                        )
                        .clicked()
                    {
                        self.core(CoreCommand::StartTransition {
                            mix,
                            kind,
                            duration_ms: None,
                            target_input: None,
                        });
                        ui.close();
                    }
                    let input_name = config
                        .input_id
                        .and_then(|id| snapshot.input_by_id(id))
                        .map_or(tr(Message::DesktopUnassigned), |input| &input.title);
                    ui.menu_button(input_name, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(200.0)
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        config.input_id.is_none(),
                                        tr(Message::DesktopUnassigned),
                                    )
                                    .clicked()
                                {
                                    config.input_id = None;
                                }
                                for input in &snapshot.inputs {
                                    if ui
                                        .selectable_label(
                                            config.input_id == Some(input.id),
                                            &input.title,
                                        )
                                        .clicked()
                                    {
                                        config.input_id = Some(input.id);
                                    }
                                }
                            });
                    });
                    ui.label(tr(Message::PanelDuration));
                    ui.add(
                        egui::DragValue::new(&mut config.duration_ms)
                            .range(1..=30_000)
                            .suffix(tr(Message::DesktopMillisecondsSuffix)),
                    );
                    ui.add(
                        egui::Slider::new(&mut config.cut_point, 0.0..=1.0)
                            .text(tr(Message::DesktopStingerCutPoint)),
                    );
                    if config != *stored {
                        self.core(CoreCommand::ConfigureStinger { config });
                    }
                });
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
                let label = format(
                    Message::DesktopTransition,
                    &[
                        ("number", &number.to_string()),
                        ("effect", &effect_name(config.effect)),
                        ("duration", &config.duration_ms.to_string()),
                    ],
                );
                let width = (ui.available_width() - 29.0).max(60.0);
                let response = ui
                    .add_sized([width, 32.0], egui::Button::new(label.as_str()).truncate())
                    .on_hover_text(format(
                        Message::TransitionShortcut,
                        &[("transition", &label), ("shortcut", &format!("F{number}"))],
                    ));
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
                    let changed = choose(
                        ui,
                        tr(Message::DesktopEffect),
                        &mut config.effect,
                        &TransitionKind::ALL,
                    );
                    if ui
                        .add(
                            egui::DragValue::new(&mut config.duration_ms)
                                .range(0..=30_000)
                                .suffix(tr(Message::DesktopMillisecondsSuffix)),
                        )
                        .changed()
                        || changed
                    {
                        self.core(CoreCommand::ConfigureTransitionSlot { config });
                    }
                })
                .response
                .on_hover_text(tr(Message::DesktopConfigureTransition));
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
            .map_or(tr(Message::DesktopUnassigned), |input| &input.title);
        let label = format(
            Message::DesktopOverlayStatus,
            &[
                ("number", &number.to_string()),
                ("state", overlay_state(overlay.state)),
                ("name", name),
            ],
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
            let mut changed = choose(
                ui,
                tr(Message::DesktopOverlayEffect),
                &mut effect,
                &TransitionKind::ALL,
            );
            changed |= ui
                .add(
                    egui::DragValue::new(&mut duration_ms)
                        .range(0..=30_000)
                        .suffix(tr(Message::DesktopMillisecondsSuffix)),
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut layout.full_screen,
                    tr(Message::DesktopFullscreenOverlay),
                )
                .changed();
            if !layout.full_screen {
                changed |= crate::dialogs::transform_fields(ui, &mut layout.transform, false);
                changed |= crate::dialogs::crop_fields(ui, &mut layout.crop);
            }
            changed |= ui
                .add(
                    egui::DragValue::new(&mut auto_off)
                        .prefix(tr(Message::DesktopAutoOff))
                        .suffix(tr(Message::DesktopMillisecondsSuffix))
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
        // Leave room below the lever for its readout and both rows of controls.
        let rail_height = (ui.available_height() - 90.0).clamp(100.0, 125.0);
        ui.vertical(|ui| {
            let (rect, response) =
                ui.allocate_exact_size(vec2(41.0, rail_height), Sense::click_and_drag());
            let travel = rect.shrink2(vec2(0.0, 7.0));
            response.widget_info(|| {
                WidgetInfo::slider(true, f64::from(tbar.position), tr(Message::DesktopTbar))
            });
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
            ui.label(mono(format(
                Message::DesktopPercent,
                &[("value", &decimal(tbar.position * 100.0, 0))],
            )));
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
            for (action, active, elapsed, color, tab, cmd) in [
                (
                    Message::DesktopRecordShort,
                    output.recording.active,
                    Some(output.recording.elapsed_ms),
                    TALLY_PROGRAM,
                    OutputSettingsTab::Recording,
                    CoreCommand::SetRecording {
                        active: !output.recording.active,
                    },
                ),
                (
                    Message::DesktopStreamShort,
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
                    Message::DesktopIsoShort,
                    output.iso_recorder.active,
                    Some(output.iso_recorder.elapsed_ms),
                    TALLY_PROGRAM,
                    OutputSettingsTab::IsoRecord,
                    CoreCommand::SetIsoRecorder {
                        active: !output.iso_recorder.active,
                    },
                ),
                (
                    Message::DesktopExternalShort,
                    output.external.active,
                    Some(output.external.elapsed_ms),
                    TALLY_PROGRAM,
                    OutputSettingsTab::ExternalFullscreen,
                    CoreCommand::SetExternalOutput {
                        active: !output.external.active,
                    },
                ),
                (
                    Message::DesktopFullscreenShort,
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
                    Message::DesktopPlaylistShort,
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
                    let title = tr(action);
                    let text = if active {
                        elapsed.map_or_else(
                            || format(Message::DesktopOutputOn, &[("output", title)]),
                            |ms| {
                                format(
                                    Message::DesktopOutputTime,
                                    &[("output", title), ("time", &timecode(ms))],
                                )
                            },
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
                    if action == Message::DesktopStreamShort {
                        stream_health(ui, &response, &output.streaming);
                    }
                    if action == Message::DesktopFullscreenShort {
                        response
                            .on_hover_text(self.fullscreen_tooltip(&frame.snapshot))
                            .context_menu(|ui| {
                                self.fullscreen_route_controls(ui, &frame.snapshot, 1);
                            });
                    }
                    if icon(
                        ui,
                        tr(Message::DesktopConfigShort),
                        &format(Message::DesktopOutputConfig, &[("output", title)]),
                    )
                    .clicked()
                    {
                        self.state.open_modal = Some(ActiveModal::OutputSettings(tab));
                    }
                });
            }
            self.replay_transport_status(ui, &frame.snapshot);
            ui.separator();
            telemetry(ui, frame);
        });
    }

    fn quick_add(&mut self, ui: &mut Ui) {
        if ui
            .button(tr(Message::DesktopAddButton))
            .on_hover_text(shortcut_hint(Message::DesktopAddInput, "Ctrl+I"))
            .clicked()
        {
            self.open_add();
        }
        ui.menu_button(MENU_LABEL, |ui| {
            for (message, source) in [
                (
                    Message::DesktopBlank,
                    openmix_core::InputSourceConfig::Blank,
                ),
                (
                    Message::DesktopColor,
                    openmix_core::InputSourceConfig::Color {
                        rgba: [0, 0, 0, 255],
                    },
                ),
                (
                    Message::DesktopTestPattern,
                    openmix_core::InputSourceConfig::TestPattern {
                        pattern: openmix_core::TestPatternKind::SmpteBars,
                        animated: false,
                    },
                ),
            ] {
                if ui.button(tr(message)).clicked()
                    && self.add(
                        openmix_i18n::Locale::En.text(message).into(),
                        openmix_core::InputCategory::None,
                        source,
                    )
                {
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text(tr(Message::DesktopQuickAdd));
    }
}

fn stream_health(ui: &mut Ui, response: &egui::Response, streaming: &openmix_core::StreamingState) {
    let health = streaming
        .channels
        .iter()
        .map(stream_label)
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
        response.on_hover_text(stream_label(channel));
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

fn stream_label(channel: &openmix_core::StreamChannelState) -> String {
    use openmix_core::StreamStatus;
    let status = match &channel.status {
        StreamStatus::Stopped => tr(Message::DesktopStopped).to_owned(),
        StreamStatus::Connecting => tr(Message::DesktopConnecting).to_owned(),
        StreamStatus::Live => tr(Message::Live).to_owned(),
        StreamStatus::Reconnecting { attempt } => format(
            Message::DesktopReconnecting,
            &[("attempt", &attempt.to_string())],
        ),
        StreamStatus::Error(reason) => format(Message::DesktopErrorDetail, &[("reason", reason)]),
    };
    format(
        Message::DesktopStreamLabel,
        &[
            ("channel", &channel.channel.to_string()),
            ("status", &status),
        ],
    )
}

fn overlay_state(state: OverlayState) -> &'static str {
    tr(match state {
        OverlayState::Off => Message::Off,
        OverlayState::Previewing => Message::Preview,
        OverlayState::OnAir => Message::Air,
        OverlayState::TransitionIn => Message::DesktopTransitionIn,
        OverlayState::TransitionOut => Message::DesktopTransitionOut,
    })
}

pub(crate) fn effect_name(effect: TransitionKind) -> String {
    use TransitionKind as T;
    let message = match effect {
        T::Cut => Message::Cut,
        T::Fade => Message::EffectFade,
        T::Zoom => Message::EffectZoom,
        T::Wipe => Message::EffectWipe,
        T::Slide => Message::EffectSlide,
        T::Fly => Message::EffectFly,
        T::CrossZoom => Message::EffectCrossZoom,
        T::FlyRotate => Message::EffectFlyRotate,
        T::Cube => Message::EffectCube,
        T::CubeZoom => Message::EffectCubeZoom,
        T::VerticalWipe => Message::EffectVerticalWipe,
        T::VerticalSlide => Message::EffectVerticalSlide,
        T::Merge => Message::EffectMerge,
        T::WipeReverse => Message::EffectWipeReverse,
        T::SlideReverse => Message::EffectSlideReverse,
        T::Stinger1
        | T::Stinger2
        | T::Stinger3
        | T::Stinger4
        | T::Stinger5
        | T::Stinger6
        | T::Stinger7
        | T::Stinger8 => {
            let slot = effect.stinger_slot().expect("stinger variant");
            return format(
                Message::DesktopStinger,
                &[
                    ("effect", tr(Message::EffectStinger)),
                    ("number", &slot.number().to_string()),
                ],
            );
        }
    };
    tr(message).to_owned()
}

#[track_caller]
pub(crate) fn choose<T: Copy + PartialEq + std::fmt::Debug + 'static>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    options: &[T],
) -> bool {
    let previous = *value;
    // The calling field and parent scope identify this control across locale changes.
    egui::ComboBox::new(std::panic::Location::caller(), label)
        .selected_text(choice_name(*value))
        .show_ui(ui, |ui| {
            for &option in options {
                ui.selectable_value(value, option, choice_name(option));
            }
        });
    *value != previous
}

// This picker is also used by the dialog modules. Keep technical identifiers intact.
fn choice_name<T: std::fmt::Debug + 'static>(value: T) -> String {
    use crate::ActivatorEvent;
    use openmix_core::{AspectFitMode, InputCategory, StreamProtocol, TestPatternKind};
    use openmix_video::{
        EncoderPreference, ExternalOutputBackendKind, RecordingContainer, StreamEgressProtocol,
    };
    let option = &value as &dyn std::any::Any;
    if let Some(&effect) = option.downcast_ref::<TransitionKind>() {
        return effect_name(effect);
    }
    if let Some(&category) = option.downcast_ref::<InputCategory>() {
        return crate::palette::category_name(category).into();
    }
    if let Some(&bus) = option.downcast_ref::<AudioBusId>() {
        return crate::mixer::bus_name(bus);
    }
    if let Some(&mix) = option.downcast_ref::<MixId>() {
        return if mix == MixId::Main {
            tr(Message::DesktopMainMix).into()
        } else {
            format(
                Message::DesktopMixOption,
                &[("number", &(mix.index() + 1).to_string())],
            )
        };
    }
    if let Some(&choice) = option.downcast_ref::<TestPatternKind>() {
        return tr(match choice {
            TestPatternKind::SmpteBars => Message::DesktopSmpteBars,
            TestPatternKind::ColorBars75 => Message::DesktopColorBars75,
            TestPatternKind::Checkerboard => Message::DesktopCheckerboard,
            TestPatternKind::MovingSweep => Message::DesktopMovingSweep,
            TestPatternKind::Grid => Message::DesktopGrid,
        })
        .into();
    }
    if let Some(&choice) = option.downcast_ref::<AspectFitMode>() {
        return tr(match choice {
            AspectFitMode::Letterbox => Message::DesktopLetterbox,
            AspectFitMode::Cover => Message::DesktopCover,
            AspectFitMode::Stretch => Message::DesktopStretch,
            AspectFitMode::PixelExact => Message::DesktopPixelExact,
        })
        .into();
    }
    if let Some(&choice) = option.downcast_ref::<ActivatorEvent>() {
        return tr(match choice {
            ActivatorEvent::OnTransitionIn => Message::DesktopTransitionIn,
            ActivatorEvent::OnTransitionOut => Message::DesktopTransitionOut,
            ActivatorEvent::OnCompletion => Message::DesktopOnCompletion,
            ActivatorEvent::OnOverlayIn => Message::DesktopOnOverlayIn,
            ActivatorEvent::OnOverlayOut => Message::DesktopOnOverlayOut,
        })
        .into();
    }
    if let Some(choice) = option.downcast_ref::<ExternalOutputBackendKind>() {
        return match choice {
            ExternalOutputBackendKind::NetworkPlugin(protocol) => format(
                Message::DesktopNetworkPlugin,
                &[("protocol", &choice_name(*protocol))],
            ),
            ExternalOutputBackendKind::VirtualCamera => tr(Message::VirtualCam).into(),
            ExternalOutputBackendKind::HardwareSdiPlugin => {
                tr(Message::DesktopHardwareSdiPlugin).into()
            }
            ExternalOutputBackendKind::NullMemorySink => tr(Message::DesktopNullMemorySink).into(),
        };
    }
    if let Some(choice) = option.downcast_ref::<StreamEgressProtocol>() {
        return match choice {
            StreamEgressProtocol::SrtCaller => tr(Message::DesktopSrtCaller).into(),
            StreamEgressProtocol::SrtListener => tr(Message::DesktopSrtListener).into(),
            StreamEgressProtocol::SrtRendezvous => tr(Message::DesktopSrtRendezvous).into(),
            StreamEgressProtocol::Rtmp | StreamEgressProtocol::Rtmps => format!("{choice:?}"),
        };
    }
    if let Some(choice) = option.downcast_ref::<EncoderPreference>() {
        return match choice {
            EncoderPreference::AutoHw => tr(Message::DesktopAutoHw).into(),
            EncoderPreference::Software => tr(Message::DesktopSoftware).into(),
            _ => format!("{choice:?}"),
        };
    }
    if option.downcast_ref::<StreamProtocol>() == Some(&StreamProtocol::Custom) {
        return tr(Message::DesktopCustom).into();
    }
    if option.downcast_ref::<RecordingContainer>() == Some(&RecordingContainer::FragmentedMp4) {
        return tr(Message::DesktopFragmentedMp4).into();
    }
    source_or_token(format!("{value:?}"))
}

// SourceMode is private to the add dialog. Its fieldless variants have fixed names.
fn source_or_token(token: String) -> String {
    let message = match token.as_str() {
        "Color" => Message::DesktopColor,
        "Pattern" => Message::DesktopTestPattern,
        "Blank" => Message::DesktopBlank,
        "Video" => Message::DesktopVideo,
        "Playlist" => Message::DesktopPlaylist,
        "Image" => Message::DesktopImage,
        "Sequence" => Message::DesktopSequence,
        "AudioFile" => Message::DesktopAudioFile,
        "AudioDevice" => Message::DesktopAudioDevice,
        "AppAudio" => Message::DesktopAppAudio,
        "Browser" => Message::DesktopBrowser,
        "Capture" => Message::DesktopCapture,
        "Screen" => Message::DesktopScreen,
        "Network" => Message::DesktopNetwork,
        "Call" => Message::DesktopCall,
        "Replay" => Message::Replay,
        "Title" => Message::DesktopTitle,
        "Virtual" => Message::DesktopVirtual,
        "Mix" => Message::DesktopMix,
        _ => return token,
    };
    tr(message).into()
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
            format(
                Message::DesktopFps,
                &[
                    ("actual", &decimal(values.fps_actual, 2)),
                    ("target", &decimal(values.fps_target, 0)),
                ],
            ),
            if fps_ratio < 0.85 {
                TALLY_PROGRAM
            } else if fps_ratio < 0.95 {
                STATUS_WARN
            } else {
                TEXT_SECONDARY
            },
        ),
        (
            format(
                Message::DesktopRenderTime,
                &[("value", &decimal(values.render_ms, 1))],
            ),
            if values.render_ms > 16.6 {
                TALLY_PROGRAM
            } else if values.render_ms > 12.0 {
                STATUS_WARN
            } else {
                TEXT_SECONDARY
            },
        ),
        (
            format(
                Message::DesktopLoad,
                &[
                    ("cpu", &decimal(values.cpu_pct, 0)),
                    ("gpu", &decimal(values.gpu_pct, 0)),
                ],
            ),
            TEXT_SECONDARY,
        ),
        (
            format(Message::DesktopDropped, &[("count", &dropped.to_string())]),
            if dropped > 0 {
                STATUS_WARN
            } else {
                TEXT_SECONDARY
            },
        ),
        (
            format(
                Message::DesktopLoudness,
                &[(
                    "value",
                    &decimal(frame.meters.master_loudness.short_term_lufs, 1),
                )],
            ),
            TEXT_SECONDARY,
        ),
    ] {
        ui.label(mono(text).color(color));
    }
}
