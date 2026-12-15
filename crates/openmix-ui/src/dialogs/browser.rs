use egui::{Rect, Sense, Ui, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    BrowserKeyEvent, BrowserMouseButton, BrowserMouseEvent, CoreCommand, InputId,
    InputSourceConfig, StudioSnapshot, WebBrowserConfig,
};
use openmix_i18n::Message;
use openmix_video::VideoCommand;

use super::data::validation_message;
use crate::{app::StudioApp, backend::UiNotice, i18n::tr};

#[derive(Debug)]
pub(crate) struct BrowserDraft {
    id: InputId,
    config: WebBrowserConfig,
    text: String,
}

impl StudioApp {
    pub(super) fn browser_controls(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, id: InputId) {
        let Some(InputSourceConfig::WebBrowser(saved)) =
            snapshot.input_by_id(id).map(|record| &record.source)
        else {
            ui.label(tr(Message::DlgBrowserUnavailable));
            return;
        };
        let mut draft = self
            .browser
            .take()
            .filter(|draft| draft.id == id)
            .unwrap_or_else(|| BrowserDraft {
                id,
                config: saved.clone(),
                text: String::new(),
            });
        ui.horizontal_wrapped(|ui| {
            let label = ui.label(tr(Message::DlgUrl));
            let address = ui
                .add(
                    egui::TextEdit::singleline(&mut draft.config.url)
                        .desired_width(ui.available_width().min(380.0)),
                )
                .labelled_by(label.id);
            if ui.button(tr(Message::DlgBrowserGo)).clicked()
                || (address.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            {
                self.apply_browser(
                    id,
                    WebBrowserConfig {
                        url: draft.config.url.clone(),
                        ..saved.clone()
                    },
                );
            }
            if ui.button(tr(Message::DlgReload)).clicked() {
                self.video(VideoCommand::BrowserReload { id });
            }
        });
        self.browser_preview(ui, id);
        ui.horizontal_wrapped(|ui| {
            let field = ui.text_edit_singleline(&mut draft.text);
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if (ui.button(tr(Message::DlgSendText)).clicked() || enter)
                && !draft.text.is_empty()
                && self.video(VideoCommand::BrowserKey {
                    id,
                    event: BrowserKeyEvent::Text {
                        text: draft.text.clone(),
                    },
                })
            {
                draft.text.clear();
                field.request_focus();
            }
        });
        browser_options(ui, &mut draft.config);
        if ui.button(tr(Message::Apply)).clicked() {
            self.apply_browser(id, draft.config.clone());
        }
        self.browser = Some(draft);
    }

    fn apply_browser(&mut self, id: InputId, config: WebBrowserConfig) {
        match config.validate() {
            Ok(()) => {
                self.core(CoreCommand::UpdateWebBrowserConfig { id, config });
            }
            Err(error) => self.notice(UiNotice::FileIoError(validation_message(&error))),
        }
    }

    fn browser_preview(&mut self, ui: &mut Ui, id: InputId) {
        let target = SurfaceTarget::Input(id);
        let Some(surface) = self.surfaces.get(target) else {
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 180.), Sense::hover());
            self.paint_surface(ui, rect, target, tr(Message::DlgNoBrowserPreview));
            return;
        };
        let width = f32::from(u16::try_from(surface.width).unwrap_or(u16::MAX));
        let height = f32::from(u16::try_from(surface.height).unwrap_or(u16::MAX));
        let scale = (ui.available_width() / width).min(360. / height);
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), height * scale), Sense::hover());
        let image = Rect::from_center_size(rect.center(), vec2(width, height) * scale);
        let response = ui.interact(
            image,
            ui.scope_id().with(("browser-preview", id)),
            Sense::click(),
        );
        self.paint_surface(ui, image, target, tr(Message::DlgNoBrowserPreview));
        let Some(pos) = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|pos| image.contains(*pos))
        else {
            return;
        };
        if !response.contains_pointer() {
            return;
        }
        let x = ((pos.x - image.left()) / image.width() * width).clamp(0., width - 1.);
        let y = ((pos.y - image.top()) / image.height() * height).clamp(0., height - 1.);
        for (pointer, button) in [
            (egui::PointerButton::Primary, BrowserMouseButton::Left),
            (egui::PointerButton::Secondary, BrowserMouseButton::Right),
            (egui::PointerButton::Middle, BrowserMouseButton::Middle),
        ] {
            if response.clicked_by(pointer) {
                let click_count = if response.double_clicked_by(pointer) {
                    2
                } else {
                    1
                };
                for event in [
                    BrowserMouseEvent::Down {
                        x,
                        y,
                        button,
                        click_count,
                    },
                    BrowserMouseEvent::Up {
                        x,
                        y,
                        button,
                        click_count,
                    },
                ] {
                    self.video(VideoCommand::BrowserMouse { id, event });
                }
            }
        }
        let scroll = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta));
        if scroll != egui::Vec2::ZERO {
            self.video(VideoCommand::BrowserMouse {
                id,
                event: BrowserMouseEvent::Wheel {
                    x,
                    y,
                    delta_x: -scroll.x,
                    delta_y: -scroll.y,
                },
            });
        }
    }
}

pub(super) fn browser_options(ui: &mut Ui, config: &mut WebBrowserConfig) {
    ui.add(egui::Slider::new(&mut config.fps, 1..=60).text("FPS"));
    ui.checkbox(
        &mut config.transparent_background,
        tr(Message::DlgTransparentAlpha),
    );
    ui.checkbox(
        &mut config.refresh_on_program,
        tr(Message::DlgRefreshOnProgram),
    );
    ui.checkbox(
        &mut config.shutdown_when_not_visible,
        tr(Message::DlgShutdownWhenHidden),
    );
    let label = ui.label(tr(Message::DlgCustomCss));
    ui.add(
        egui::TextEdit::multiline(&mut config.custom_css)
            .desired_rows(4)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);
}
