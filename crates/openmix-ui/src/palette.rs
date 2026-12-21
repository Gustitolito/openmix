use crate::i18n::tr;
use egui::{Color32, RichText, Role, Ui, WidgetInfo};
use openmix_core::{InputCategory, OverlayChannel};
use openmix_i18n::Message;

pub const BG_CANVAS: Color32 = Color32::from_rgb(0x12, 0x13, 0x16);
pub const BG_PANEL: Color32 = Color32::from_rgb(0x1a, 0x1c, 0x20);
pub const BG_CARD: Color32 = Color32::from_rgb(0x22, 0x25, 0x2b);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(0x2a, 0x2e, 0x36);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x32, 0x37, 0x41);
pub const BORDER_FOCUS: Color32 = Color32::from_rgb(0x5c, 0x9c, 0xe6);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xf1, 0xf3, 0xf5);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xa6, 0xad, 0xb8);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x6e, 0x76, 0x84);
pub const TALLY_PROGRAM: Color32 = Color32::from_rgb(0xe5, 0x39, 0x35);
pub const TALLY_PREVIEW: Color32 = Color32::from_rgb(0x2e, 0x7d, 0x32);
pub const TALLY_OVERLAY_PRV: Color32 = Color32::from_rgb(0xff, 0xb3, 0x00);
pub const OVERLAY_1: Color32 = Color32::from_rgb(0xfb, 0x8c, 0x00);
pub const OVERLAY_2: Color32 = Color32::from_rgb(0x1e, 0x88, 0xe5);
pub const OVERLAY_3: Color32 = Color32::from_rgb(0x00, 0xac, 0xc1);
pub const OVERLAY_4: Color32 = Color32::from_rgb(0x8e, 0x24, 0xaa);
pub const STATUS_WARN: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
pub const STATUS_FTB: Color32 = Color32::from_rgb(0xd8, 0x43, 0x15);
pub const METER_GREEN: Color32 = Color32::from_rgb(0x43, 0xa0, 0x47);
pub const METER_YELLOW: Color32 = Color32::from_rgb(0xfd, 0xd8, 0x35);
pub const METER_RED: Color32 = TALLY_PROGRAM;
pub const METER_CLIP: Color32 = Color32::from_rgb(0xff, 0x17, 0x44);

#[cfg(test)]
pub(crate) const SETTINGS_LABEL: &str = openmix_i18n::Locale::En.text(Message::DesktopConfigShort);
pub(crate) const MENU_LABEL: &str = "v";
pub(crate) const PLAY_LABEL: &str = ">";
pub(crate) const PAUSE_LABEL: &str = "||";
#[cfg(test)]
pub(crate) const LOOP_LABEL: &str = openmix_i18n::Locale::En.text(Message::DesktopLoop);
#[cfg(test)]
pub(crate) const RESET_LABEL: &str = openmix_i18n::Locale::En.text(Message::DesktopResetShort);
#[cfg(test)]
pub(crate) const SEND_TO_MASTER_LABEL: &str =
    openmix_i18n::Locale::En.text(Message::DesktopSendMasterShort);
#[cfg(test)]
pub(crate) const AUDIO_LABEL: &str = openmix_i18n::Locale::En.text(Message::DesktopAudio);

pub(crate) const CATEGORIES: [InputCategory; 8] = [
    InputCategory::Red,
    InputCategory::Orange,
    InputCategory::Yellow,
    InputCategory::Green,
    InputCategory::Cyan,
    InputCategory::Blue,
    InputCategory::Purple,
    InputCategory::Pink,
];

pub(crate) fn category_name(category: InputCategory) -> &'static str {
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

pub(crate) fn category_color(category: InputCategory) -> Color32 {
    match category {
        InputCategory::None => TEXT_MUTED,
        InputCategory::Red => TALLY_PROGRAM,
        InputCategory::Orange => OVERLAY_1,
        InputCategory::Yellow => METER_YELLOW,
        InputCategory::Green => METER_GREEN,
        InputCategory::Cyan => OVERLAY_3,
        InputCategory::Blue => OVERLAY_2,
        InputCategory::Purple => OVERLAY_4,
        InputCategory::Pink => Color32::from_rgb(0xec, 0x40, 0x7a),
    }
}

pub(crate) fn overlay_color(channel: OverlayChannel) -> Color32 {
    [
        OVERLAY_1,
        OVERLAY_2,
        OVERLAY_3,
        OVERLAY_4,
        Color32::from_rgb(0xa8, 0xc6, 0x42),
        Color32::from_rgb(0xe4, 0x76, 0xa6),
        Color32::from_rgb(0xda, 0xb9, 0x4f),
        Color32::from_rgb(0x7b, 0x93, 0xe8),
    ][channel.index()]
}

pub(crate) fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text).monospace()
}

pub(crate) fn icon(ui: &mut Ui, glyph: &str, label: &str) -> egui::Response {
    let response = ui.add(egui::Button::new(glyph).min_size(egui::vec2(22.0, 22.0)));
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    response.on_hover_text(label)
}

pub(crate) fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // Keep existing control metrics. Resolve missing Latin characters before emoji.
    for (family, name, bytes) in [
        (
            egui::FontFamily::Proportional,
            "Source Sans 3",
            include_bytes!("../fonts/SourceSans3-Regular.ttf").as_slice(),
        ),
        (
            egui::FontFamily::Monospace,
            "Source Code Pro",
            include_bytes!("../fonts/SourceCodePro-Regular.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), egui::FontData::from_static(bytes).into());
        let chain = fonts.families.entry(family).or_default();
        chain.insert(chain.len().min(1), name.to_owned());
    }
    ctx.set_fonts(fonts);
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_CARD;
    visuals.window_stroke = egui::Stroke::new(1.0, BORDER_SUBTLE);
    visuals.window_corner_radius = 6.into();
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.weak_text_color = Some(TEXT_SECONDARY);
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, BORDER_FOCUS);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(2.0, BORDER_FOCUS);
    ctx.set_visuals(visuals);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.spacing.item_spacing = egui::vec2(6.0, 5.0);
        style.spacing.interact_size.y = 22.0;
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(12.5));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(14.0));
    });
}
