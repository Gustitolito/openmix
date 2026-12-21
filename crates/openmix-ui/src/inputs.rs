use crate::i18n::{format, tr};
use egui::{RichText, Role, Sense, Stroke, Ui, WidgetInfo, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    ChromaKeyConfig, CoreCommand, CropRect, InputId, InputKind, InputRecord, InputState,
    LumaKeyConfig, MixId, OverlayChannel, OverlayState, SlotNumber, StudioSnapshot,
};
use openmix_i18n::Message;

use crate::app::{FrameData, StudioApp};
use crate::backend::{ActiveModal, CardDensity, InputSettingsTab, RackViewMode};
use crate::deck::status_pill;
use crate::mixer::draw_meter;
use crate::palette::{
    BG_CARD, BG_ELEVATED, BG_PANEL, BORDER_FOCUS, BORDER_SUBTLE, CATEGORIES, PAUSE_LABEL,
    PLAY_LABEL, TALLY_OVERLAY_PRV, TALLY_PREVIEW, TALLY_PROGRAM, TEXT_PRIMARY, category_color,
    category_name, icon, mono, overlay_color,
};

impl StudioApp {
    pub(crate) fn rack(&mut self, ui: &mut Ui, frame: &FrameData) {
        ui.painter().rect_filled(ui.max_rect(), 4.0, BG_PANEL);
        self.rack_toolbar(ui);

        let snapshot = &frame.snapshot;
        let needle = self.state.search_query.trim().to_lowercase();
        let visible = snapshot
            .inputs
            .iter()
            .filter(|input| {
                self.state
                    .active_category
                    .is_none_or(|category| category == input.category)
                    && (needle.is_empty()
                        || input.title.to_lowercase().contains(&needle)
                        || input.short_title.to_lowercase().contains(&needle)
                        || input.slot.get().to_string().contains(&needle))
            })
            .collect::<Vec<_>>();
        let tallies = snapshot.tally_string().into_bytes();
        egui::ScrollArea::vertical()
            .id_salt("input rack")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let available = ui.available_width().max(1.0);
                let target = match self.state.card_density {
                    CardDensity::Compact => 142.0,
                    CardDensity::Standard => match self.breakpoint {
                        crate::Breakpoint::Compact => 285.0,
                        crate::Breakpoint::Standard => 190.0,
                        crate::Breakpoint::Wide => 208.0,
                    },
                    CardDensity::Large => 236.0,
                };
                let gap = ui.spacing().item_spacing.x;
                #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                let columns = if self.state.view_mode == RackViewMode::List {
                    1
                } else {
                    ((available + gap) / (target + gap)).floor().max(1.0) as usize
                };
                #[allow(clippy::cast_precision_loss)]
                let columns_f32 = columns as f32;
                let width = ((available + gap) / columns_f32 - gap).max(1.0);
                for row in visible.chunks(columns) {
                    ui.horizontal_top(|ui| {
                        for &input in row {
                            ui.push_id(input.id, |ui| {
                                ui.vertical(|ui| {
                                    self.card(
                                        ui,
                                        input,
                                        frame,
                                        width,
                                        tallies.get(input.slot.index()).copied().unwrap_or(b'0'),
                                    );
                                });
                            });
                        }
                    });
                }
            });
        if let Some(id) = egui::DragAndDrop::payload::<InputId>(ui.ctx())
            && let Some(input) = snapshot.input_by_id(*id)
            && let Some(pointer) = ui.input(|input| input.pointer.latest_pos())
        {
            let painter = ui.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Tooltip,
                egui::Id::unique("input drag label"),
            ));
            let label = format(
                Message::DesktopInputName,
                &[
                    ("slot", &input.slot.get().to_string()),
                    ("title", &input.short_title),
                ],
            );
            let galley = painter.layout_no_wrap(label, egui::FontId::monospace(12.0), TEXT_PRIMARY);
            let rect = egui::Rect::from_min_size(
                pointer + vec2(12.0, 10.0),
                galley.size() + vec2(12.0, 8.0),
            );
            painter.rect_filled(rect, 4.0, BG_ELEVATED);
            painter.galley(rect.min + vec2(6.0, 4.0), galley, TEXT_PRIMARY);
        }
    }

    fn card(&mut self, ui: &mut Ui, input: &InputRecord, frame: &FrameData, width: f32, tally: u8) {
        let snapshot = &frame.snapshot;
        let id = input.id;
        let mix = self.state.active_mix;
        let (badge, color) = match tally {
            b'1' => (tr(Message::DesktopPgm), TALLY_PROGRAM),
            b'2' if snapshot.mix(MixId::Main).preview == Some(id) => {
                (tr(Message::Prv), TALLY_PREVIEW)
            }
            b'2' => (tr(Message::DesktopOverlayPreview), TALLY_OVERLAY_PRV),
            _ => ("", BORDER_SUBTLE),
        };
        let card = egui::Frame::new()
            .fill(BG_CARD)
            .corner_radius(4)
            .inner_margin(4)
            .show(ui, |ui| {
                let inner = (width - 8.0).max(1.0);
                ui.set_width(inner);
                let (band, _) = ui.allocate_exact_size(vec2(inner, 3.0), Sense::hover());
                if color == TALLY_OVERLAY_PRV {
                    ui.painter().add(egui::Shape::dashed_line(
                        &[band.left_center(), band.right_center()],
                        Stroke::new(3.0, color),
                        5.0,
                        3.0,
                    ));
                } else {
                    ui.painter().rect_filled(band, 0.0, color);
                }
                let (header, response) =
                    ui.allocate_exact_size(vec2(inner, 22.0), Sense::click_and_drag());
                let header_text = format(
                    Message::DesktopInputHeader,
                    &[
                        ("slot", &input.slot.get().to_string()),
                        ("badge", badge),
                        ("title", &input.short_title),
                    ],
                );
                let painter = ui.painter().with_clip_rect(header);
                painter.circle_filled(
                    header.right_center() - vec2(6.0, 0.0),
                    3.0,
                    category_color(input.category),
                );
                painter.text(
                    header.left_center(),
                    egui::Align2::LEFT_CENTER,
                    &header_text,
                    egui::FontId::monospace(11.0),
                    TEXT_PRIMARY,
                );
                response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &header_text));
                let response = response.on_hover_text(format(
                    Message::DesktopInputCategory,
                    &[
                        ("title", &input.title),
                        ("category", category_name(input.category)),
                    ],
                ));
                response.dnd_set_drag_payload(id);
                response.context_menu(|ui| self.card_menu(ui, input, snapshot, tally == b'1'));
                if response.clicked() {
                    self.core(CoreCommand::SetPreview { mix, input: id });
                }
                self.thumbnail(ui, input, snapshot, inner, tally == b'1');
                source_health_badge(ui, &input.health);
                if input.playback.duration_ms > 0 && input.kind().is_time_based() {
                    self.scrubber(ui, input);
                }
                let (rect, _) = ui.allocate_exact_size(vec2(inner, 9.0), Sense::hover());
                let meter = frame.meters.inputs.get(&id).copied().unwrap_or_default();
                draw_meter(ui, rect, meter, false);
                self.card_controls(ui, input, snapshot);
                if let openmix_core::InputSourceConfig::Call(config) = &input.source {
                    self.call_card(ui, id, config, snapshot.calls.get(&id));
                }
            })
            .response;
        // Resolve the drop against the visible card, using its canonical rack slot.
        let drop = ui.interact(card.rect, ui.scope_id().with("card drop"), Sense::hover());
        if let Some(payload) = drop.dnd_hover_payload::<InputId>()
            && *payload != id
        {
            ui.painter().vline(
                card.rect.left(),
                card.rect.y_range(),
                Stroke::new(3.0, BORDER_FOCUS),
            );
        }
        if let Some(payload) = drop.dnd_release_payload::<InputId>()
            && *payload != id
        {
            self.core(CoreCommand::ReorderInput {
                id: *payload,
                new_slot: input.slot,
            });
        }
    }

    fn rack_toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                &mut self.state.active_category,
                None,
                tr(Message::DesktopAll),
            );
            for category in CATEGORIES {
                ui.selectable_value(
                    &mut self.state.active_category,
                    Some(category),
                    RichText::new(category_name(category)).color(category_color(category)),
                );
            }
            let search = ui
                .add(
                    egui::TextEdit::singleline(&mut self.state.search_query)
                        .id_salt("rack search")
                        .hint_text(tr(Message::DesktopSearch))
                        .return_key(None)
                        .desired_width(116.0),
                )
                .on_hover_text(tr(Message::DesktopSearchHint));
            if std::mem::take(&mut self.state.search_focus_requested) {
                search.request_focus();
            }
            if !self.state.search_query.is_empty()
                && icon(ui, "x", tr(Message::DesktopClearSearch)).clicked()
            {
                self.state.search_query.clear();
            }
            if ui
                .button(tr(match self.state.card_density {
                    CardDensity::Compact => Message::DesktopCompact,
                    CardDensity::Standard => Message::DesktopStandard,
                    CardDensity::Large => Message::DesktopLarge,
                }))
                .on_hover_text(tr(Message::DesktopCardSize))
                .clicked()
            {
                self.state.card_density = match self.state.card_density {
                    CardDensity::Compact => CardDensity::Standard,
                    CardDensity::Standard => CardDensity::Large,
                    CardDensity::Large => CardDensity::Compact,
                };
            }
            if ui
                .button(tr(match self.state.view_mode {
                    RackViewMode::Grid => Message::DesktopGrid,
                    RackViewMode::List => Message::DesktopList,
                }))
                .on_hover_text(tr(Message::DesktopRackMode))
                .clicked()
            {
                self.state.view_mode = match self.state.view_mode {
                    RackViewMode::Grid => RackViewMode::List,
                    RackViewMode::List => RackViewMode::Grid,
                };
            }
        });
    }

    fn thumbnail(
        &mut self,
        ui: &mut Ui,
        input: &InputRecord,
        snapshot: &StudioSnapshot,
        inner: f32,
        on_air: bool,
    ) {
        let id = input.id;
        let mix = self.state.active_mix;
        let thumb_width = if self.state.view_mode == RackViewMode::List {
            inner.min(156.0)
        } else {
            inner
        };
        let (thumbnail, response) =
            ui.allocate_exact_size(vec2(thumb_width, thumb_width * 9.0 / 16.0), Sense::click());
        let audio_only = matches!(input.kind(), InputKind::AudioFile | InputKind::AudioDevice);
        self.paint_surface(
            ui,
            thumbnail,
            SurfaceTarget::InputThumbnail(id),
            if audio_only {
                tr(Message::DesktopAudio)
            } else {
                tr(Message::DesktopNoPreview)
            },
        );
        response.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                true,
                format(Message::DesktopPreviewInput, &[("input", &input.title)]),
            )
        });
        if response.double_clicked() {
            if self.state.double_click_cuts {
                if self.core(CoreCommand::SetPreview { mix, input: id }) {
                    self.core(CoreCommand::Cut { mix });
                }
            } else {
                self.core(CoreCommand::QuickPlay { mix, input: id });
            }
        } else if response.clicked() {
            self.core(CoreCommand::SetPreview { mix, input: id });
        }
        response.context_menu(|ui| self.card_menu(ui, input, snapshot, on_air));
    }

    fn scrubber(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let playback = &input.playback;
        ui.horizontal(|ui| {
            let running = playback.state == InputState::Running;
            if icon(
                ui,
                if running { PAUSE_LABEL } else { PLAY_LABEL },
                if running {
                    tr(Message::DesktopPauseInput)
                } else {
                    tr(Message::DesktopPlayInput)
                },
            )
            .clicked()
            {
                self.core(CoreCommand::PlayPauseInput { id });
            }
            let mut position_ms = playback.position_ms.min(playback.duration_ms);
            let loop_width = ui
                .painter()
                .layout_no_wrap(
                    tr(Message::DesktopLoop).into(),
                    egui::TextStyle::Button.resolve(ui.style()),
                    TEXT_PRIMARY,
                )
                .size()
                .x;
            ui.spacing_mut().slider_width = (ui.available_width()
                - loop_width
                - 2.0 * ui.spacing().button_padding.x
                - ui.spacing().item_spacing.x)
                .max(20.0);
            if ui
                .add(
                    egui::Slider::new(&mut position_ms, 0..=playback.duration_ms).show_value(false),
                )
                .on_hover_text(tr(Message::DesktopSeek))
                .changed()
            {
                self.core(CoreCommand::SeekInput { id, position_ms });
            }
            if ui
                .selectable_label(playback.loop_enabled, tr(Message::DesktopLoop))
                .on_hover_text(tr(Message::DesktopLoopPlayback))
                .clicked()
            {
                self.core(CoreCommand::SetInputLoop {
                    id,
                    enabled: !playback.loop_enabled,
                });
            }
        });
        let remaining = playback.duration_ms.saturating_sub(playback.position_ms) / 1000;
        ui.label(mono(format!(
            "-{:02}:{:02}",
            remaining / 60,
            remaining % 60
        )));
    }

    fn card_controls(&mut self, ui: &mut Ui, input: &InputRecord, snapshot: &StudioSnapshot) {
        let id = input.id;
        let mix = self.state.active_mix;
        let mask = snapshot.overlay_mask_for_input(id);
        for bank in OverlayChannel::ALL.chunks(4) {
            ui.horizontal_wrapped(|ui| {
                for &channel in bank {
                    let overlay = snapshot.overlay(channel);
                    let active = mask.bits() & (1 << channel.index()) != 0;
                    let label = (channel.index() + 1).to_string();
                    let response = status_pill(
                        ui,
                        &label,
                        if active {
                            overlay.state
                        } else {
                            OverlayState::Off
                        },
                        overlay.progress,
                        overlay_color(channel),
                    );
                    let label = format(
                        Message::DesktopOverlayInput,
                        &[("number", &label), ("input", &input.title)],
                    );
                    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
                    if response.on_hover_text(label).clicked() {
                        let command = if ui.input(|i| i.modifiers.shift) {
                            CoreCommand::OverlayPreview { channel, input: id }
                        } else {
                            CoreCommand::OverlayToggle { channel, input: id }
                        };
                        self.core(command);
                    }
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            if input.kind() == InputKind::WebBrowser
                && ui.button(tr(Message::DesktopBrowser)).clicked()
            {
                self.state.open_modal = Some(ActiveModal::Browser { input_id: id });
            }
            if crate::dialogs::ptz::can_control(input) && ui.button(tr(Message::Ptz)).clicked() {
                self.open_ptz(Some(id));
            }
            if input.kind() == InputKind::Title && ui.button(tr(Message::DesktopTitle)).clicked() {
                self.state.open_modal = Some(ActiveModal::TitleEditor { input_id: id });
            }
            if let openmix_core::InputSourceConfig::Replay(config) = &input.source
                && ui.button(tr(Message::Replay)).clicked()
            {
                self.open_replay_channel(snapshot, config.channel);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(input.audio.muted, tr(Message::DesktopMuteShort))
                .on_hover_text(tr(Message::DesktopMuteInput))
                .clicked()
            {
                self.core(CoreCommand::ToggleInputMute { id });
            }
            if ui
                .selectable_label(input.audio.auto_mix, tr(Message::DesktopAfvShort))
                .on_hover_text(tr(Message::Afv))
                .clicked()
            {
                self.core(CoreCommand::SetInputAutoMix {
                    id,
                    enabled: !input.audio.auto_mix,
                });
            }
            if icon(ui, PLAY_LABEL, tr(Message::DesktopQuickPlayInput)).clicked() {
                self.core(CoreCommand::QuickPlay { mix, input: id });
            }
            if icon(
                ui,
                tr(Message::DesktopConfigShort),
                tr(Message::DesktopInputSettings),
            )
            .clicked()
            {
                self.settings(id, InputSettingsTab::General);
            }
        });
    }

    fn card_menu(
        &mut self,
        ui: &mut Ui,
        input: &InputRecord,
        snapshot: &StudioSnapshot,
        on_air: bool,
    ) {
        let id = input.id;
        let mix = self.state.active_mix;
        for (label, cmd) in [
            (
                tr(Message::DesktopSendPreview),
                CoreCommand::SetPreview { mix, input: id },
            ),
            (
                tr(Message::DesktopCutProgram),
                CoreCommand::CutDirect { mix, input: id },
            ),
            (
                tr(Message::DesktopQuickPlayMenu),
                CoreCommand::QuickPlay { mix, input: id },
            ),
            (
                tr(Message::DesktopDuplicate),
                CoreCommand::DuplicateInput {
                    source: id,
                    new_id: None,
                    title: None,
                },
            ),
        ] {
            if ui.button(label).clicked() {
                self.core(cmd);
                ui.close();
            }
        }
        if input.kind() == InputKind::Title && ui.button(tr(Message::DesktopEditTitle)).clicked() {
            self.state.open_modal = Some(ActiveModal::TitleEditor { input_id: id });
            ui.close();
        }
        if ui.button(tr(Message::DesktopResetInput)).clicked() {
            for cmd in [
                CoreCommand::ResetInputTransform { id },
                CoreCommand::SetInputCrop {
                    id,
                    crop: CropRect::default(),
                },
                CoreCommand::ResetInputColorCorrection { id },
                CoreCommand::SetInputChromaKey {
                    id,
                    config: ChromaKeyConfig::default(),
                },
                CoreCommand::SetInputLumaKey {
                    id,
                    config: LumaKeyConfig::default(),
                },
            ] {
                self.core(cmd);
            }
            ui.close();
        }
        ui.menu_button(tr(Message::DesktopCategoryColor), |ui| {
            for category in std::iter::once(openmix_core::InputCategory::None).chain(CATEGORIES) {
                if ui
                    .selectable_label(input.category == category, category_name(category))
                    .clicked()
                {
                    self.core(CoreCommand::SetInputCategory { id, category });
                    ui.close();
                }
            }
        });
        ui.menu_button(tr(Message::DesktopMoveSlot), |ui| {
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    for index in 0..snapshot.inputs.len() {
                        if let Some(new_slot) = SlotNumber::from_index(index)
                            && ui
                                .selectable_label(
                                    input.slot == new_slot,
                                    new_slot.get().to_string(),
                                )
                                .clicked()
                        {
                            self.core(CoreCommand::ReorderInput { id, new_slot });
                            ui.close();
                        }
                    }
                });
        });
        if ui.button(tr(Message::DesktopRemoveInput)).clicked() {
            if self.backend.session_guard().is_protected() && snapshot.input_feeds_output(id) {
                self.state.open_modal = Some(ActiveModal::ProtectedInput);
            } else if on_air || snapshot.is_visible_on_any_output(id) {
                self.state.open_modal = Some(ActiveModal::ConfirmRemoveOnAir { input_id: id });
            } else {
                self.core(CoreCommand::RemoveInput { id });
            }
            ui.close();
        }
    }
}

fn source_health_badge(ui: &mut Ui, status: &openmix_core::SourceHealth) {
    use openmix_core::SourceHealth;
    let health = match status {
        SourceHealth::Connecting => Some(tr(Message::DesktopConnecting)),
        SourceHealth::Buffering => Some(tr(Message::DesktopBuffering)),
        SourceHealth::Disconnected => Some(tr(Message::Retry)),
        SourceHealth::Error(_) => Some(tr(Message::Error)),
        SourceHealth::Ready => None,
    };
    if let Some(label) = health {
        let badge = ui.small(label);
        if let SourceHealth::Error(reason) = status {
            badge.on_hover_text(format(Message::DesktopErrorDetail, &[("reason", reason)]));
        } else {
            badge.on_hover_text(label);
        }
    }
}
