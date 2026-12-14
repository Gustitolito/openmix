use std::path::Path;

use egui::Ui;
use openmix_core::{
    CallReturnAudio, CallSourceConfig, CallVideoPreset, CoreCommand, FrameRate, InputCategory,
    InputId, InputSourceConfig, MixId, OutputRoutingSource, PlaylistEntry, ReplayChannel,
    ReplayInputConfig, ScreenCaptureTarget, StreamProtocol, StudioSnapshot, TestPatternKind,
    TitleAnimationKind, TitleConfig, title::BUILTIN_TITLE_TEMPLATE_CATALOG,
};
use openmix_video::{CallServerConfig, TitleTemplateSchema, VideoCommand};

use super::call::{return_fields, server_fields};
use super::replay::{channel_label, replay_input, replay_title};
use super::title::{Template, animation_picker, template_name};
use super::{input_choice, text};
use crate::app::StudioApp;
use crate::backend::{CaptureDeviceOption, FileDialogKind};
use crate::deck::choose;
use crate::palette::CATEGORIES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceGroup {
    Pattern,
    Media,
    Image,
    Audio,
    Capture,
    Screen,
    Network,
    Call,
    Replay,
    Title,
    Virtual,
}

impl SourceGroup {
    const ALL: [(Self, &'static str); 11] = [
        (Self::Pattern, "Color / Test Pattern"),
        (Self::Media, "Video / Media File"),
        (Self::Image, "Image / Sequence"),
        (Self::Audio, "Audio"),
        (Self::Capture, "Capture Device"),
        (Self::Screen, "Screen / Window"),
        (Self::Network, "Network Stream"),
        (Self::Call, "OpenMix Call"),
        (Self::Replay, "Replay"),
        (Self::Title, "Title / Graphic"),
        (Self::Virtual, "Virtual / Mix"),
    ];
    const fn modes(self) -> &'static [SourceMode] {
        use SourceMode::{
            AudioDevice, AudioFile, Blank, Call, Capture, Color, Image, Mix, Network, Pattern,
            Playlist, Replay, Screen, Sequence, Title, Video, Virtual,
        };
        match self {
            Self::Pattern => &[Color, Pattern, Blank],
            Self::Media => &[Video, Playlist],
            Self::Image => &[Image, Sequence],
            Self::Audio => &[AudioFile, AudioDevice],
            Self::Capture => &[Capture],
            Self::Screen => &[Screen],
            Self::Network => &[Network],
            Self::Call => &[Call],
            Self::Replay => &[Replay],
            Self::Title => &[Title],
            Self::Virtual => &[Virtual, Mix],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceMode {
    Color,
    Pattern,
    Blank,
    Video,
    Playlist,
    Image,
    Sequence,
    AudioFile,
    AudioDevice,
    Capture,
    Screen,
    Network,
    Call,
    Replay,
    Title,
    Virtual,
    Mix,
}

#[derive(Debug)]
pub(crate) struct AddInputDraft {
    group: SourceGroup,
    mode: SourceMode,
    title: String,
    category: InputCategory,
    source: InputSourceConfig,
    virtual_input: Option<InputId>,
    loop_enabled: bool,
    auto_play: bool,
    pub(crate) template_request: Option<u64>,
    template: Template,
    initial: TitleTemplateSchema,
    intro: TitleAnimationKind,
}

impl Default for AddInputDraft {
    fn default() -> Self {
        Self {
            group: SourceGroup::Pattern,
            mode: SourceMode::Color,
            category: InputCategory::None,
            source: default_source(SourceMode::Color),
            title: String::new(),
            virtual_input: None,
            loop_enabled: false,
            auto_play: true,
            template_request: None,
            template: Template::default(),
            initial: TitleTemplateSchema::default(),
            intro: TitleAnimationKind::default(),
        }
    }
}

impl AddInputDraft {
    pub(crate) fn accept_file(&mut self, kind: FileDialogKind, path: &Path) {
        let value = path.to_string_lossy().into_owned();
        match (&mut self.source, kind) {
            (InputSourceConfig::VideoFile { path }, FileDialogKind::SelectMediaFile)
            | (InputSourceConfig::Image { path }, FileDialogKind::SelectImageOrFolder)
            | (
                InputSourceConfig::Title {
                    template_path: path,
                },
                FileDialogKind::SelectTitleTemplate,
            )
            | (
                InputSourceConfig::ImageSequence {
                    directory: path, ..
                },
                FileDialogKind::SelectImageFolder,
            )
            | (InputSourceConfig::AudioFile { path }, FileDialogKind::SelectAudioFile) => {
                *path = value;
            }
            (InputSourceConfig::Playlist { items, .. }, FileDialogKind::SelectMediaFile) => {
                items.push(PlaylistEntry {
                    path: value,
                    title: path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    duration_ms: 0,
                });
            }
            _ => {}
        }
    }

    fn title_overrides(&self, id: InputId) -> Vec<CoreCommand> {
        let mut changes = Vec::new();
        for (name, value) in &self.initial.text_fields {
            if self.template.schema.text_fields.get(name) != Some(value) {
                changes.push(CoreCommand::SetInputTextField {
                    id,
                    field_name: name.clone(),
                    value: value.clone(),
                });
            }
        }
        for (name, &rgba) in &self.initial.color_fields {
            if self.template.schema.color_fields.get(name) != Some(&rgba) {
                changes.push(CoreCommand::SetInputColorField {
                    id,
                    field_name: name.clone(),
                    rgba,
                });
            }
        }
        if self.intro != TitleAnimationKind::default() {
            let mut config = TitleConfig::default();
            config.animation.intro_kind = self.intro;
            changes.push(CoreCommand::SetTitleConfig { id, config });
        }
        changes
    }

    fn change_mode(&mut self, mode: SourceMode) {
        self.template_request = None;
        self.mode = mode;
        self.source = default_source(mode);
    }

    fn source(&self, call_server: &CallServerConfig) -> Option<InputSourceConfig> {
        if let InputSourceConfig::Call(call) = &self.source {
            let mut config = call.clone();
            call.label.trim().clone_into(&mut config.label);
            call_server
                .server_url
                .trim()
                .trim_end_matches('/')
                .clone_into(&mut config.server_url);
            return (!config.label.is_empty() && config.validate().is_ok())
                .then_some(InputSourceConfig::Call(config));
        }
        if self.mode == SourceMode::Virtual {
            return self
                .virtual_input
                .map(|source_input| InputSourceConfig::Virtual { source_input });
        }
        let filled = match &self.source {
            InputSourceConfig::Title { template_path } => self.template.valid_for(template_path),
            InputSourceConfig::VideoFile { path }
            | InputSourceConfig::Image { path }
            | InputSourceConfig::AudioFile { path } => !path.trim().is_empty(),
            InputSourceConfig::AudioDevice { device_id, .. }
            | InputSourceConfig::CaptureDevice { device_id, .. } => !device_id.trim().is_empty(),
            InputSourceConfig::ImageSequence { directory, .. } => !directory.trim().is_empty(),
            InputSourceConfig::NetworkStream { url, .. } => !url.trim().is_empty(),
            InputSourceConfig::Playlist { items, .. } => {
                !items.is_empty() && items.iter().all(|item| !item.path.trim().is_empty())
            }
            _ => true,
        };
        (filled && self.source.validate().is_ok()).then(|| self.source.clone())
    }
}

impl StudioApp {
    pub(super) fn add_modal(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let mut picker = None;
        let mut refresh = false;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(174.0);
                for (group, label) in SourceGroup::ALL {
                    if ui
                        .selectable_label(self.added.group == group, label)
                        .clicked()
                        && self.added.group != group
                    {
                        self.added.group = group;
                        self.added.change_mode(group.modes()[0]);
                        refresh = matches!(
                            group,
                            SourceGroup::Audio | SourceGroup::Capture | SourceGroup::Screen
                        );
                    }
                }
            });
            ui.add_space(8.0);
            ui.vertical(|ui| {
                let mut mode = self.added.mode;
                if self.added.group.modes().len() > 1
                    && choose(ui, "Source type", &mut mode, self.added.group.modes())
                {
                    self.added.change_mode(mode);
                }
                if let InputSourceConfig::Replay(config) = &mut self.added.source {
                    replay_source_form(ui, snapshot, config, &mut self.added.title);
                } else {
                    text(ui, "Title", &mut self.added.title);
                }
                let categories = [InputCategory::None]
                    .into_iter()
                    .chain(CATEGORIES)
                    .collect::<Vec<_>>();
                choose(ui, "Category color", &mut self.added.category, &categories);
                let devices = if matches!(
                    self.added.mode,
                    SourceMode::Capture | SourceMode::AudioDevice
                ) {
                    Some(self.backend.capture_device_list())
                } else {
                    None
                };
                let (browse, enumerate) =
                    if let InputSourceConfig::Call(call) = &mut self.added.source {
                        server_fields(ui, &mut self.call_server_draft);
                        text(ui, "Guest Label", &mut call.label);
                        return_fields(ui, call);
                        (None, false)
                    } else {
                        source_form(
                            ui,
                            &mut self.added,
                            snapshot,
                            devices.as_deref().map_or(&[], Vec::as_slice),
                            &self.backend.screen_sources(),
                        )
                    };
                picker = browse;
                refresh |= enumerate;
            });
        });
        if refresh {
            self.video(VideoCommand::RefreshDevices);
        }
        if let Some(kind) = picker {
            if kind == FileDialogKind::SelectTitleTemplate {
                if let Some(request) = self.start_dialog(kind) {
                    self.added.template_request = Some(request);
                }
            } else {
                self.request_dialog(kind);
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                self.state.open_modal = None;
            }
            let source = self.added.source(&self.call_server_draft).filter(|source| {
                !matches!(
                    source,
                    InputSourceConfig::Replay(config)
                        if replay_input(snapshot, config.channel).is_some()
                )
            });
            if ui
                .add_enabled(source.is_some(), egui::Button::new("Add Input"))
                .clicked()
                && let Some(source) = source
                && self.submit_add(source)
            {
                self.state.open_modal = None;
            }
        });
    }

    fn submit_add(&mut self, source: InputSourceConfig) -> bool {
        if let InputSourceConfig::Call(call) = source {
            self.call_server_draft
                .server_url
                .clone_from(&call.server_url);
            if self.call_server_draft.host_api_key.is_empty() {
                self.call_server = self.call_server_draft.clone();
            } else if !self.update_call_server() {
                return false;
            }
            let title = self.added.title.trim();
            let title = if title.is_empty() {
                call.label.clone()
            } else {
                title.to_owned()
            };
            return self.add(title, self.added.category, InputSourceConfig::Call(call));
        }
        let title = if self.added.title.trim().is_empty() {
            match &source {
                InputSourceConfig::Replay(config) => replay_title(config.channel).to_owned(),
                _ => format!("{:?}", source.kind()),
            }
        } else {
            self.added.title.trim().to_owned()
        };
        let category = self.added.category;
        let playback = source.kind().is_time_based()
            && !matches!(source, InputSourceConfig::Replay(_))
            && (self.added.loop_enabled || !self.added.auto_play);
        let is_title = matches!(source, InputSourceConfig::Title { .. });
        if !playback && !is_title {
            return self.add(title, category, source);
        }
        // Preassign an ID so ordered follow-up commands always address this exact input.
        let id = InputId::new();
        if !self.core(CoreCommand::AddInput {
            id: Some(id),
            title,
            short_title: None,
            category,
            source,
            insert_at: None,
            auto_assign_bus: true,
        }) {
            return false;
        }
        if playback {
            self.core(CoreCommand::SetInputLoop {
                id,
                enabled: self.added.loop_enabled,
            });
            self.core(CoreCommand::SetInputAutoPlayback {
                id,
                auto_play: self.added.auto_play,
                auto_restart: false,
                auto_pause_out: false,
            });
        }
        if is_title {
            for command in self.added.title_overrides(id) {
                self.core(command);
            }
        }
        true
    }
}

fn default_source(mode: SourceMode) -> InputSourceConfig {
    match mode {
        SourceMode::Blank | SourceMode::Virtual => InputSourceConfig::Blank,
        SourceMode::Color => InputSourceConfig::Color {
            rgba: [0, 0, 0, 255],
        },
        SourceMode::Pattern => InputSourceConfig::TestPattern {
            pattern: TestPatternKind::SmpteBars,
            animated: false,
        },
        SourceMode::Video => InputSourceConfig::VideoFile {
            path: String::new(),
        },
        SourceMode::Playlist => InputSourceConfig::Playlist {
            items: Vec::new(),
            shuffle: false,
        },
        SourceMode::Image => InputSourceConfig::Image {
            path: String::new(),
        },
        SourceMode::Sequence => InputSourceConfig::ImageSequence {
            directory: String::new(),
            fps: FrameRate::new(30, 1),
        },
        SourceMode::AudioFile => InputSourceConfig::AudioFile {
            path: String::new(),
        },
        SourceMode::AudioDevice => InputSourceConfig::AudioDevice {
            device_id: String::new(),
            channels: 2,
            sample_rate_hz: None,
            loopback: false,
            app_audio: None,
        },
        SourceMode::Capture => InputSourceConfig::CaptureDevice {
            device_id: String::new(),
            width: None,
            height: None,
            fps: None,
            pixel_format: None,
        },
        SourceMode::Screen => InputSourceConfig::ScreenCapture {
            target: ScreenCaptureTarget::Display(0),
            capture_cursor: true,
        },
        SourceMode::Network => InputSourceConfig::NetworkStream {
            protocol: StreamProtocol::Srt,
            url: String::new(),
            latency_ms: 120,
        },
        SourceMode::Call => InputSourceConfig::Call(CallSourceConfig {
            server_url: String::new(),
            room_id: String::new(),
            slot_id: String::new(),
            label: "Guest 1".into(),
            return_video: OutputRoutingSource::Program,
            return_audio: CallReturnAudio::default(),
            return_video_preset: CallVideoPreset::default(),
            relay_only: false,
        }),
        SourceMode::Title => InputSourceConfig::Title {
            template_path: BUILTIN_TITLE_TEMPLATE_CATALOG[0].id.to_owned(),
        },
        SourceMode::Replay => InputSourceConfig::Replay(ReplayInputConfig::default()),
        SourceMode::Mix => InputSourceConfig::Mix { mix: MixId::Mix2 },
    }
}

fn replay_source_form(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    config: &mut ReplayInputConfig,
    title: &mut String,
) {
    ui.horizontal(|ui| {
        for channel in ReplayChannel::ALL {
            let assigned = replay_input(snapshot, channel).is_some();
            let label = if assigned {
                format!("{} (Assigned)", channel_label(channel))
            } else {
                channel_label(channel).to_owned()
            };
            ui.selectable_value(&mut config.channel, channel, label);
        }
    });
    ui.horizontal(|ui| {
        ui.label("Title");
        ui.add(egui::TextEdit::singleline(title).hint_text(replay_title(config.channel)));
    });
}

#[allow(clippy::too_many_lines)]
fn source_form(
    ui: &mut Ui,
    draft: &mut AddInputDraft,
    snapshot: &StudioSnapshot,
    devices: &[CaptureDeviceOption],
    screens: &crate::ScreenSources,
) -> (Option<FileDialogKind>, bool) {
    let mut browse = None;
    let mut refresh = false;
    if draft.mode == SourceMode::Virtual {
        input_choice(ui, "Source input", snapshot, &mut draft.virtual_input, None);
        return (None, false);
    }
    match &mut draft.source {
        InputSourceConfig::WebBrowser(_)
        | InputSourceConfig::Blank
        | InputSourceConfig::Virtual { .. }
        | InputSourceConfig::Replay(_)
        | InputSourceConfig::Call(_) => {}
        InputSourceConfig::Color { rgba } => {
            ui.label("Solid color");
            rgba_editor(ui, rgba);
        }
        InputSourceConfig::TestPattern { pattern, animated } => {
            choose(
                ui,
                "Pattern",
                pattern,
                &[
                    TestPatternKind::SmpteBars,
                    TestPatternKind::ColorBars75,
                    TestPatternKind::Checkerboard,
                    TestPatternKind::MovingSweep,
                    TestPatternKind::Grid,
                ],
            );
            ui.checkbox(animated, "Animated");
        }
        InputSourceConfig::VideoFile { path } => {
            browse = path_field(ui, "Media file", path, FileDialogKind::SelectMediaFile);
        }
        InputSourceConfig::Image { path } => {
            browse = path_field(ui, "Image file", path, FileDialogKind::SelectImageOrFolder);
        }
        InputSourceConfig::ImageSequence { directory, fps } => {
            browse = path_field(
                ui,
                "Sequence folder",
                directory,
                FileDialogKind::SelectImageFolder,
            );
            frame_rate(ui, fps);
        }
        InputSourceConfig::AudioFile { path } => {
            browse = path_field(ui, "Audio file", path, FileDialogKind::SelectAudioFile);
        }
        InputSourceConfig::AudioDevice {
            device_id,
            channels,
            sample_rate_hz,
            loopback,
            ..
        } => {
            refresh = device_field(ui, devices, device_id, true);
            ui.add(egui::Slider::new(channels, 1..=16).text("Channels"));
            optional_number(ui, "Sample rate (Hz)", sample_rate_hz, 8_000..=192_000);
            ui.checkbox(loopback, "Loopback");
        }
        InputSourceConfig::CaptureDevice {
            device_id,
            width,
            height,
            fps,
            pixel_format,
        } => {
            let previous_device = device_id.clone();
            refresh = device_field(ui, devices, device_id, false);
            if *device_id != previous_device {
                (*width, *height, *fps, *pixel_format) = (None, None, None, None);
            }
            if let Some(device) = devices
                .iter()
                .find(|d| d.id == *device_id && !d.formats.is_empty())
            {
                let selected = device.formats.iter().position(|f| {
                    *width == Some(f.width)
                        && *height == Some(f.height)
                        && *fps == Some(f.fps)
                        && pixel_format.as_ref() == Some(&f.wire_encoding)
                });
                let label = |f: &openmix_video::CaptureFormatDescriptor| {
                    format!(
                        "{} × {} @ {}/{} fps ({})",
                        f.width, f.height, f.fps.num, f.fps.den, f.wire_encoding
                    )
                };
                let auto =
                    width.is_none() && height.is_none() && fps.is_none() && pixel_format.is_none();
                egui::ComboBox::from_label("Format")
                    .selected_text(selected.map_or_else(
                        || if auto { "Auto" } else { "Custom" }.into(),
                        |i| label(&device.formats[i]),
                    ))
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(auto, "Auto").clicked() {
                            (*width, *height, *fps, *pixel_format) = (None, None, None, None);
                        }
                        for (i, mode) in device.formats.iter().enumerate() {
                            if ui
                                .selectable_label(selected == Some(i), label(mode))
                                .clicked()
                            {
                                (*width, *height, *fps, *pixel_format) = (
                                    Some(mode.width),
                                    Some(mode.height),
                                    Some(mode.fps),
                                    Some(mode.wire_encoding.clone()),
                                );
                            }
                        }
                    });
            }
            optional_number(ui, "Width", width, 1..=7680);
            optional_number(ui, "Height", height, 1..=4320);
            let mut custom = fps.is_some();
            if ui.checkbox(&mut custom, "Custom frame rate").changed() {
                *fps = custom.then(|| FrameRate::new(30, 1));
            }
            if let Some(fps) = fps {
                frame_rate(ui, fps);
            }
            let mut format = pixel_format.clone().unwrap_or_default();
            if text(ui, "Pixel format", &mut format) {
                *pixel_format = (!format.is_empty()).then_some(format);
            }
        }
        InputSourceConfig::ScreenCapture {
            target,
            capture_cursor,
        } => {
            let mut window = matches!(target, ScreenCaptureTarget::Window { .. });
            if ui.checkbox(&mut window, "Capture window").changed() {
                *target = if window {
                    ScreenCaptureTarget::Window {
                        title_hint: String::new(),
                        handle_hint: None,
                    }
                } else {
                    ScreenCaptureTarget::Display(0)
                };
            }
            match target {
                ScreenCaptureTarget::Display(index) => {
                    if !screens.displays.is_empty() {
                        egui::ComboBox::from_label("Display source")
                            .selected_text(
                                screens
                                    .displays
                                    .iter()
                                    .find(|d| d.index == *index)
                                    .map_or("Select display", |d| d.name.as_str()),
                            )
                            .show_ui(ui, |ui| {
                                for d in &screens.displays {
                                    ui.selectable_value(
                                        index,
                                        d.index,
                                        format!(
                                            "{} · {}×{}{}",
                                            d.name,
                                            d.width,
                                            d.height,
                                            if d.is_primary { " (Primary)" } else { "" }
                                        ),
                                    );
                                }
                            });
                    }
                    ui.add(egui::DragValue::new(index).prefix("Display "));
                }
                ScreenCaptureTarget::Window {
                    title_hint,
                    handle_hint,
                } => {
                    if !screens.windows.is_empty() {
                        egui::ComboBox::from_label("Window source")
                            .selected_text(if title_hint.is_empty() {
                                "Select window"
                            } else {
                                title_hint.as_str()
                            })
                            .show_ui(ui, |ui| {
                                for w in &screens.windows {
                                    if ui
                                        .selectable_label(*handle_hint == Some(w.handle), &w.title)
                                        .clicked()
                                    {
                                        title_hint.clone_from(&w.title);
                                        *handle_hint = Some(w.handle);
                                    }
                                }
                            });
                    }
                    if text(ui, "Window title", title_hint) {
                        *handle_hint = None;
                    }
                }
            }
            refresh = ui.button("Refresh sources").clicked();
            ui.checkbox(capture_cursor, "Capture cursor");
        }
        InputSourceConfig::NetworkStream {
            protocol,
            url,
            latency_ms,
        } => {
            choose(
                ui,
                "Protocol",
                protocol,
                &[
                    StreamProtocol::Srt,
                    StreamProtocol::Rtmp,
                    StreamProtocol::Rtsp,
                    StreamProtocol::HttpHls,
                    StreamProtocol::Ndi,
                    StreamProtocol::WebRtc,
                ],
            );
            text(ui, "URL and port", url);
            ui.add(
                egui::DragValue::new(latency_ms)
                    .range(0..=30_000)
                    .prefix("Latency ")
                    .suffix(" ms"),
            );
        }
        InputSourceConfig::Title { template_path } => {
            browse = title_form(
                ui,
                template_path,
                &mut draft.template,
                &mut draft.initial,
                &mut draft.intro,
            );
        }
        InputSourceConfig::Playlist { items, shuffle } => {
            let mut remove = None;
            for (index, entry) in items.iter_mut().enumerate() {
                ui.push_id(index, |ui| {
                    text(ui, "Path", &mut entry.path);
                    text(ui, "Title", &mut entry.title);
                    ui.add(
                        egui::DragValue::new(&mut entry.duration_ms)
                            .prefix("Duration ")
                            .suffix(" ms"),
                    );
                    if ui.button("Remove item").clicked() {
                        remove = Some(index);
                    }
                });
            }
            if let Some(index) = remove {
                items.remove(index);
            }
            if ui.button("Browse for playlist item…").clicked() {
                browse = Some(FileDialogKind::SelectMediaFile);
            }
            if ui.button("Add playlist item").clicked() {
                items.push(PlaylistEntry {
                    path: String::new(),
                    title: String::new(),
                    duration_ms: 0,
                });
            }
            ui.checkbox(shuffle, "Shuffle");
        }
        InputSourceConfig::Mix { mix } => {
            choose(ui, "Auxiliary mix", mix, &MixId::ALL[1..]);
        }
    }
    if draft.source.kind().is_time_based() && draft.mode != SourceMode::Replay {
        ui.checkbox(&mut draft.loop_enabled, "Loop");
        ui.checkbox(&mut draft.auto_play, "Auto-play on transition");
    }
    (browse, refresh)
}

fn title_form(
    ui: &mut Ui,
    path: &mut String,
    template: &mut Template,
    initial: &mut TitleTemplateSchema,
    intro: &mut TitleAnimationKind,
) -> Option<FileDialogKind> {
    egui::ComboBox::from_label("Template")
        .selected_text(template_name(path))
        .show_ui(ui, |ui| {
            for item in BUILTIN_TITLE_TEMPLATE_CATALOG {
                ui.selectable_value(path, item.id.to_owned(), template_name(item.id))
                    .on_hover_text(item.description);
            }
            if ui
                .selectable_label(!path.starts_with("builtin://"), "Custom SVG")
                .clicked()
            {
                path.clear();
            }
        });
    let mut browse = None;
    let mut typing = false;
    ui.horizontal(|ui| {
        typing = ui
            .add(
                egui::TextEdit::singleline(path)
                    .hint_text("Local .svg path")
                    .desired_width(220.0),
            )
            .has_focus();
        if ui.button("Browse").clicked() {
            browse = Some(FileDialogKind::SelectTitleTemplate);
        }
    });
    if !typing && template.path != *path {
        *template = Template::load(path);
        initial.clone_from(&template.schema);
    }
    if !template.valid_for(path) {
        if !typing && let Some(error) = &template.error {
            ui.colored_label(crate::palette::STATUS_WARN, error);
        }
        return browse;
    }
    animation_picker(ui, "Intro Animation", intro);
    ui.separator();
    egui::Grid::new("initial title fields").show(ui, |ui| {
        for (name, value) in &mut initial.text_fields {
            ui.label(name);
            ui.add(egui::TextEdit::singleline(value).desired_width(200.0));
            ui.end_row();
        }
        for (name, value) in &mut initial.color_fields {
            ui.label(name);
            let mut color = *value;
            if rgba_editor(ui, &mut color) {
                *value = color;
            }
            ui.end_row();
        }
    });
    browse
}

pub(super) fn rgba_editor(ui: &mut Ui, rgba: &mut [u8; 4]) -> bool {
    ui.color_edit_button_srgba_unmultiplied(rgba).changed()
}

fn path_field(
    ui: &mut Ui,
    label: &str,
    path: &mut String,
    kind: FileDialogKind,
) -> Option<FileDialogKind> {
    text(ui, label, path);
    ui.button("Browse…").clicked().then_some(kind)
}

fn device_field(
    ui: &mut Ui,
    devices: &[CaptureDeviceOption],
    id: &mut String,
    audio: bool,
) -> bool {
    let selected = devices
        .iter()
        .find(|device| device.audio == audio && device.id == *id)
        .map_or("Select device", |device| &device.label);
    egui::ComboBox::from_label("Devices")
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for device in devices.iter().filter(|device| device.audio == audio) {
                ui.selectable_value(id, device.id.clone(), &device.label);
            }
        });
    text(ui, "Device ID", id);
    ui.button("Refresh devices").clicked()
}

fn frame_rate(ui: &mut Ui, fps: &mut FrameRate) {
    ui.horizontal(|ui| {
        ui.label("Frame rate");
        ui.add(egui::DragValue::new(&mut fps.num).range(1..=u32::MAX));
        ui.label("/");
        ui.add(egui::DragValue::new(&mut fps.den).range(1..=u32::MAX));
    });
}

fn optional_number(
    ui: &mut Ui,
    label: &str,
    value: &mut Option<u32>,
    range: std::ops::RangeInclusive<u32>,
) {
    let mut number = value.unwrap_or(0);
    if ui
        .add(
            egui::DragValue::new(&mut number)
                .range(0..=*range.end())
                .prefix(format!("{label} ")),
        )
        .on_hover_text("0 uses the device default")
        .changed()
    {
        *value = (number != 0).then(|| number.max(*range.start()));
    }
}
