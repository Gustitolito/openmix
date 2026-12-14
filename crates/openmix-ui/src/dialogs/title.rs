//! Live title adjustments. Only the active editor owns a parsed template and edit buffers.
use std::{collections::BTreeMap, path::Path};

use egui::{Align2, Color32, FontId, Rect, Sense, Slider, Stroke, TextEdit, Ui, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    CoreCommand, DataBindingTargetKind as Target, DataFieldBinding, DataSourceId, InputId,
    InputRecord, InputSourceConfig, StudioSnapshot, TitleAnimationKind as Animation, TitleConfig,
    TitleEasing, TitlePlaybackPhase as Phase,
};
use openmix_video::{TitleTemplateSchema, inspect_title_template};

use super::add::rgba_editor;
use crate::{
    ActiveModal, FileDialogKind, StudioApp,
    palette::{BG_ELEVATED, BORDER_FOCUS, STATUS_WARN, mono},
};

#[derive(Debug, Default)]
pub(super) struct Template {
    pub path: String,
    pub schema: TitleTemplateSchema,
    pub error: Option<String>,
}

impl Template {
    pub fn load(path: &str) -> Self {
        let mut template = Self {
            path: path.into(),
            ..Self::default()
        };
        if !path.is_empty() {
            match inspect_title_template(path) {
                Ok(schema) => template.schema = schema,
                Err(err) => template.error = Some(err.to_string()),
            }
        }
        template
    }

    pub fn valid_for(&self, path: &str) -> bool {
        !path.trim().is_empty() && self.path == path && self.error.is_none()
    }
}

pub(super) fn template_name(path: &str) -> &'static str {
    match path {
        "builtin://lower-third-clean" => "Lower Third Clean",
        "builtin://lower-third-accent" => "Lower Third Accent",
        "builtin://scoreboard" => "Scoreboard",
        "builtin://breaking-ticker" => "Breaking Ticker",
        "builtin://corner-bug" => "Corner Bug",
        "builtin://full-slate" => "Full Slate",
        _ => "Custom SVG",
    }
}

fn picker<T: Copy + PartialEq>(ui: &mut Ui, label: &str, value: &mut T, options: &[(T, &str)]) {
    let selected = options
        .iter()
        .find(|(v, _)| v == value)
        .map_or("", |(_, s)| *s);
    egui::ComboBox::from_label(label)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for &(option, name) in options {
                ui.selectable_value(value, option, name);
            }
        });
}

pub(super) fn animation_picker(ui: &mut Ui, label: &str, value: &mut Animation) {
    picker(
        ui,
        label,
        value,
        &[
            (Animation::None, "None"),
            (Animation::Fade, "Fade"),
            (Animation::SlideLeft, "Slide Left"),
            (Animation::SlideRight, "Slide Right"),
            (Animation::SlideUp, "Slide Up"),
            (Animation::SlideDown, "Slide Down"),
            (Animation::ScalePop, "Scale Pop"),
            (Animation::WipeLeft, "Wipe Left"),
            (Animation::WipeRight, "Wipe Right"),
        ],
    );
}

#[derive(Debug)]
pub(crate) struct TitleDraft {
    pub(crate) id: InputId,
    template: Template,
    safe_margins: bool,
    motion: bool,
    fields: BTreeMap<(Target, String), FieldDraft>,
    image_request: Option<(u64, String)>,
    config: TitleConfig,
    observed: TitleConfig,
}

#[derive(Debug, Default)]
struct FieldDraft {
    value: String,
    observed: Option<DataFieldBinding>,
    source: Option<DataSourceId>,
    selector: String,
    format: String,
    fallback: String,
}

impl StudioApp {
    pub(crate) fn accept_title_image(&mut self, request: u64, path: &Path) {
        if let Some(draft) = &mut self.title_editor
            && let Some((pending, field_name)) = draft.image_request.take()
            && pending == request
            && self.state.open_modal == Some(ActiveModal::TitleEditor { input_id: draft.id })
        {
            let id = draft.id;
            self.core(CoreCommand::SetInputImageField {
                id,
                field_name,
                path: path.to_string_lossy().into_owned(),
            });
        }
    }

    pub(super) fn title_editor(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, id: InputId) {
        let Some(input) = snapshot.input_by_id(id) else {
            self.state.open_modal = None;
            return;
        };
        let InputSourceConfig::Title { template_path } = &input.source else {
            self.state.open_modal = None;
            return;
        };
        let mut draft = self
            .title_editor
            .take()
            .filter(|d| d.id == id && d.template.path == *template_path)
            .unwrap_or_else(|| TitleDraft {
                id,
                template: Template::load(template_path),
                safe_margins: true,
                motion: false,
                fields: BTreeMap::new(),
                image_request: None,
                config: input.title_config.clone(),
                observed: input.title_config.clone(),
            });
        ui.push_id(id, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading(format!("#{} {}", input.slot.get(), input.title));
                ui.weak(template_name(template_path));
                if ui.button("Manage Data Sources...").clicked() {
                    self.state.open_modal = Some(ActiveModal::DataSources);
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut draft.safe_margins, "Safe Margins");
                ui.add(egui::Label::new(mono(template_path).small()).truncate())
                    .on_hover_text(template_path);
            });
            let width = ui
                .available_width()
                .min((ui.ctx().content_rect().height() * 0.54).clamp(310.0, 560.0));
            ui.vertical_centered(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::hover());
                self.paint_surface(ui, rect, SurfaceTarget::Input(id), "No preview");
                if draft.safe_margins {
                    safe_margins(ui, rect);
                }
            });
            self.title_transport(ui, input);
            ui.separator();
            ui.horizontal(|ui| {
                ui.selectable_value(&mut draft.motion, false, "Fields & Data");
                ui.selectable_value(&mut draft.motion, true, "Typography & Motion");
            });
            ui.separator();
            // Keep preview and transport in view while scrolling long schemas.
            egui::ScrollArea::vertical()
                .id_salt(("title tab", draft.motion))
                .show(ui, |ui| {
                    if draft.motion {
                        draft.motion_controls(ui, self, &input.title_config);
                    } else {
                        draft.fields(ui, self, input, snapshot);
                    }
                });
        });
        self.title_editor = Some(draft);
    }

    fn title_transport(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let config = &input.title_config;
        let paused = config.animation.render_paused;
        ui.horizontal_wrapped(|ui| {
            for (label, phase) in [
                ("Play Intro", Phase::Intro),
                ("Play Outro", Phase::Outro),
                ("Hold", Phase::Hold),
                ("Hide", Phase::Hidden),
            ] {
                if ui.button(label).clicked() {
                    self.core(CoreCommand::TriggerTitleAnimation { id, phase });
                }
            }
            if ui.button(if paused { "Resume" } else { "Pause" }).clicked() {
                self.core(CoreCommand::SetTitleRenderPaused {
                    id,
                    paused: !paused,
                });
            }
            let status = if paused {
                "PAUSED".into()
            } else {
                format!("{:?}", config.desired_phase).to_ascii_uppercase()
            };
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .corner_radius(9)
                .inner_margin(4)
                .show(ui, |ui| {
                    ui.label(mono(status).small().color(if paused {
                        STATUS_WARN
                    } else {
                        BORDER_FOCUS
                    }));
                });
        });
    }
}

fn safe_margins(ui: &Ui, rect: Rect) {
    let painter = ui.painter_at(rect);
    for (scale, color, label) in [
        (0.90, STATUS_WARN, "90% Action"),
        (0.80, Color32::from_rgb(54, 211, 235), "80% Title"),
    ] {
        let r = Rect::from_center_size(rect.center(), rect.size() * scale);
        painter.add(egui::Shape::dashed_line(
            &[
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
                r.left_top(),
            ],
            Stroke::new(1.0, color.gamma_multiply(0.78)),
            5.0,
            4.0,
        ));
        let pos = r.center_top() + vec2(0.0, 2.0);
        let galley = painter.layout_no_wrap(label.to_owned(), FontId::proportional(9.0), color);
        let text_rect = Align2::CENTER_TOP.anchor_size(pos, galley.size());
        let pill = text_rect.expand2(vec2(3.0, 1.0));
        painter.rect_filled(pill, pill.height() / 2.0, Color32::from_black_alpha(200));
        painter.galley(text_rect.min, galley, color);
    }
}

fn field_names<'a, T>(
    kind: Target,
    defaults: &'a BTreeMap<String, T>,
    live: &'a BTreeMap<String, T>,
) -> impl Iterator<Item = (Target, &'a String)> {
    defaults
        .keys()
        .chain(live.keys().filter(move |key| !defaults.contains_key(*key)))
        .filter(|key| !key.trim().is_empty())
        .map(move |key| (kind, key))
}

impl TitleDraft {
    fn fields(
        &mut self,
        ui: &mut Ui,
        app: &mut StudioApp,
        input: &InputRecord,
        snapshot: &StudioSnapshot,
    ) {
        if let Some(error) = &self.template.error {
            ui.colored_label(STATUS_WARN, error);
        }
        let schema = &self.template.schema;
        let live = &input.dynamic_fields;
        let fields = field_names(Target::Text, &schema.text_fields, &live.text)
            .chain(field_names(
                Target::Color,
                &schema.color_fields,
                &live.color,
            ))
            .chain(field_names(
                Target::Image,
                &schema.image_fields,
                &live.image,
            ));
        for (kind, name) in fields {
            let field = self.fields.entry((kind, name.clone())).or_default();
            ui.push_id((kind as u8, name), |ui| {
                let id = input.id;
                let mut visible = !live.hidden_fields.contains(name);
                let mut current = std::borrow::Cow::Borrowed("");
                ui.horizontal_wrapped(|ui| {
                    ui.label(mono(name).strong());
                    if kind == Target::Color {
                        let mut rgba = live
                            .color
                            .get(name)
                            .or_else(|| schema.color_fields.get(name))
                            .copied()
                            .unwrap_or_default();
                        if rgba_editor(ui, &mut rgba) {
                            app.core(CoreCommand::SetInputColorField {
                                id,
                                field_name: name.clone(),
                                rgba,
                            });
                        }
                        current =
                            std::borrow::Cow::Owned(format!("#{:08X}", u32::from_be_bytes(rgba)));
                        ui.weak(current.as_ref());
                    } else {
                        let image = kind == Target::Image;
                        let value = if image {
                            live.image
                                .get(name)
                                .or_else(|| schema.image_fields.get(name))
                        } else {
                            live.text.get(name).or_else(|| schema.text_fields.get(name))
                        };
                        let Some(value) = value else { return };
                        current = std::borrow::Cow::Borrowed(value.as_str());
                        let widget = ui.scope_id().with("value");
                        // The control queue can be several snapshots behind the caret.
                        if !ui.memory(|m| m.has_focus(widget)) {
                            field.value.clone_from(value);
                        }
                        if ui
                            .add(
                                TextEdit::singleline(&mut field.value)
                                    .id(widget)
                                    .desired_width(260.0),
                            )
                            .changed()
                        {
                            app.core(if image {
                                CoreCommand::SetInputImageField {
                                    id,
                                    field_name: name.clone(),
                                    path: field.value.clone(),
                                }
                            } else {
                                CoreCommand::SetInputTextField {
                                    id,
                                    field_name: name.clone(),
                                    value: field.value.clone(),
                                }
                            });
                        }
                        if image
                            && ui.button("Browse").clicked()
                            && let Some(request) =
                                app.start_dialog(FileDialogKind::SelectTitleImage)
                        {
                            self.image_request = Some((request, name.clone()));
                        }
                    }
                    if ui.checkbox(&mut visible, "Visible").changed() {
                        app.core(CoreCommand::SetInputFieldVisibility {
                            id,
                            field_name: name.clone(),
                            visible,
                        });
                    }
                });
                field.binding(ui, app, snapshot, (id, name, kind), &current);
                ui.separator();
            });
        }
    }
}

impl FieldDraft {
    fn binding(
        &mut self,
        ui: &mut Ui,
        app: &mut StudioApp,
        snapshot: &StudioSnapshot,
        (input_id, name, target_kind): (InputId, &str, Target),
        current: &str,
    ) {
        let bound = snapshot.data_bindings.iter().find(|b| {
            b.input_id == input_id && b.target_kind == target_kind && b.field_name == name
        });
        if self.observed.as_ref() != bound {
            self.observed = bound.cloned();
            self.source = bound.map(|b| b.source_id);
            self.selector = bound.map_or_else(String::new, |b| b.selector.clone());
            self.format = bound.map_or_else(String::new, |b| b.format_template.clone());
            self.fallback = bound.map_or_else(String::new, |b| b.fallback.clone());
        }
        let sources = &snapshot.data_sources;
        let selected = sources.iter().find(|s| Some(s.id) == self.source);
        if selected.is_none() {
            self.source = None;
        }
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("binding")
                .width(115.0)
                .selected_text(selected.map_or("Unbound", |s| s.name.as_str()))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.source, None, "Unbound");
                    for s in sources {
                        ui.selectable_value(&mut self.source, Some(s.id), &s.name);
                    }
                });
            if let Some(source_id) = self.source {
                ui.add(
                    TextEdit::singleline(&mut self.selector)
                        .hint_text("home.score")
                        .desired_width(118.0),
                )
                .on_hover_text("JSON selector or CSV column");
                ui.add(
                    TextEdit::singleline(&mut self.format)
                        .hint_text("{value}")
                        .desired_width(92.0),
                )
                .on_hover_text("Optional format");
                ui.add(
                    TextEdit::singleline(&mut self.fallback)
                        .hint_text("Fallback")
                        .desired_width(80.0),
                );
                if ui
                    .add_enabled(!self.selector.trim().is_empty(), egui::Button::new("Bind"))
                    .clicked()
                {
                    app.core(CoreCommand::UpsertDataBinding {
                        binding: DataFieldBinding {
                            input_id,
                            field_name: name.into(),
                            source_id,
                            target_kind,
                            selector: self.selector.clone(),
                            format_template: self.format.clone(),
                            fallback: self.fallback.clone(),
                        },
                    });
                }
            }
            if bound.is_some() && ui.button("Unbind").clicked() {
                app.core(CoreCommand::RemoveDataBinding {
                    input_id,
                    field_name: name.into(),
                    target_kind,
                });
            }
        });
        if let Some(binding) = bound {
            // The engine has already resolved selectors, fallback, and formatting.
            ui.add(
                egui::Label::new(
                    mono(format!(
                        "Live   {}",
                        current.chars().take(256).collect::<String>()
                    ))
                    .small()
                    .background_color(BG_ELEVATED),
                )
                .truncate(),
            )
            .on_hover_text(&binding.selector);
        }
    }
}

impl TitleDraft {
    fn layout_controls(&mut self, ui: &mut Ui) {
        let style = &mut self.config.typography;
        let font_id = ui.scope_id().with("font");
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_label("Font family")
                .selected_text(if style.font_family.is_empty() {
                    "Default"
                } else {
                    &style.font_family
                })
                .show_ui(ui, |ui| {
                    for font in [
                        "",
                        "Sans-Serif",
                        "Serif",
                        "Monospace",
                        "Segoe UI",
                        "Arial",
                        "DejaVu Sans",
                    ] {
                        ui.selectable_value(
                            &mut style.font_family,
                            font.to_owned(),
                            if font.is_empty() { "Default" } else { font },
                        );
                    }
                });
            ui.add(
                TextEdit::singleline(&mut style.font_family)
                    .id(font_id)
                    .hint_text("Custom font")
                    .desired_width(165.0),
            );
            if ui.button("Reset Layout").clicked() {
                *style = openmix_core::TitleTypographyConfig::default();
            }
        });
        ui.add(
            Slider::new(&mut style.font_scale, 0.5..=2.0)
                .fixed_decimals(2)
                .text("Font Scale"),
        );
        ui.add(
            Slider::new(&mut style.offset_x, -0.5..=0.5)
                .fixed_decimals(2)
                .text("Offset X"),
        );
        ui.add(
            Slider::new(&mut style.offset_y, -0.5..=0.5)
                .fixed_decimals(2)
                .text("Offset Y"),
        );
    }

    fn motion_controls(&mut self, ui: &mut Ui, app: &mut StudioApp, live: &TitleConfig) {
        if &self.observed != live {
            if self.observed.typography != live.typography
                && !ui.memory(|m| m.has_focus(ui.scope_id().with("font")))
            {
                self.config.typography.clone_from(&live.typography);
            }
            if self.observed.animation != live.animation {
                self.config.animation.clone_from(&live.animation);
            }
            self.observed.clone_from(live);
        }
        let before = self.config.clone();
        self.layout_controls(ui);
        ui.separator();
        let motion = &mut self.config.animation;
        ui.horizontal_wrapped(|ui| {
            animation_picker(ui, "Intro Animation", &mut motion.intro_kind);
            animation_picker(ui, "Outro Animation", &mut motion.outro_kind);
        });
        picker(
            ui,
            "Easing",
            &mut motion.easing,
            &[
                (TitleEasing::Linear, "Linear"),
                (TitleEasing::EaseOutCubic, "Ease Out Cubic"),
                (TitleEasing::EaseInOutCubic, "Ease In Out Cubic"),
                (TitleEasing::BackOut, "Back Out"),
            ],
        );
        // Retain valid longer durations loaded from presets until the slider is edited.
        for (label, ms) in [
            ("Intro Duration (ms)", &mut motion.intro_ms),
            ("Outro Duration (ms)", &mut motion.outro_ms),
        ] {
            ui.add(
                Slider::new(ms, 0..=2000)
                    .clamping(egui::SliderClamping::Edits)
                    .text(label),
            );
        }
        ui.checkbox(&mut motion.auto_animate_on_air, "Auto-animate on air");
        if self.template.schema.has_ticker {
            ui.add(
                Slider::new(&mut motion.ticker_speed_px_per_sec, 0.0..=600.0)
                    .text("Ticker Speed (px/s)"),
            );
        }
        if let Err(error) = self.config.validate() {
            ui.colored_label(STATUS_WARN, error.to_string());
        } else if before != self.config {
            app.core(CoreCommand::SetTitleConfig {
                id: self.id,
                config: self.config.clone(),
            });
        }
    }
}
