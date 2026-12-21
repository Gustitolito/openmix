use std::collections::HashMap;
use std::path::Path;

use egui::{Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    CoreCommand as Cmd, CoreError, InputCategory, InputId, InputKind, InputSourceConfig,
    MAX_BUFFER_SECONDS, MAX_REPLAY_BANKS, MAX_REPLAY_CAMERAS, MAX_REPLAY_SPEED, MIN_BUFFER_SECONDS,
    MIN_REPLAY_SPEED, MixId, ReplayAudioMode, ReplayCaptureProfile, ReplayChannel,
    ReplayChannelState, ReplayConfig, ReplayEvent, ReplayEventId, ReplayInputConfig,
    ReplayRuntimeStatus, ReplaySlowMoMode, ReplayState, ReplayStorageMode, StudioSnapshot,
    TransitionKind,
};
use openmix_i18n::Message;

use super::settings::{panel_input_name, panel_text};
use crate::app::StudioApp;
use crate::backend::{ActiveModal, FileDialogKind};
use crate::i18n::{format as tr_format, tr};
use crate::palette::{
    BG_ELEVATED, BG_PANEL, BORDER_FOCUS, BORDER_SUBTLE, STATUS_WARN, TALLY_PROGRAM, TEXT_MUTED,
    TEXT_PRIMARY, mono,
};
use crate::texture::paint_aspect_fitted;

const SPEEDS: [f32; 4] = [0.25, 0.50, 0.75, 1.00];

#[derive(Debug, Default)]
pub(crate) struct ReplayDraft {
    setup: Option<ReplayConfig>,
    names: HashMap<ReplayEventId, String>,
}

pub(super) fn channel_label(channel: ReplayChannel) -> &'static str {
    match channel {
        ReplayChannel::A => tr(Message::PanelReplayChannelA),
        ReplayChannel::B => tr(Message::PanelReplayChannelB),
    }
}

pub(super) const fn replay_title(channel: ReplayChannel) -> &'static str {
    // This is the default saved input title, independent of the operator language.
    match channel {
        ReplayChannel::A => "Replay A",
        ReplayChannel::B => "Replay B",
    }
}

pub(super) fn replay_input(snapshot: &StudioSnapshot, channel: ReplayChannel) -> Option<InputId> {
    snapshot.inputs.iter().find_map(|input| {
        matches!(input.source, InputSourceConfig::Replay(config) if config.channel == channel)
            .then_some(input.id)
    })
}

fn program_channel(snapshot: &StudioSnapshot) -> Option<ReplayChannel> {
    let input = snapshot.input_by_id(snapshot.mix(MixId::Main).program?)?;
    if let InputSourceConfig::Replay(config) = input.source {
        Some(config.channel)
    } else {
        None
    }
}

impl StudioApp {
    pub(crate) fn open_replay_channel(
        &mut self,
        snapshot: &StudioSnapshot,
        channel: ReplayChannel,
    ) {
        if snapshot.replay.selected_channel != channel {
            self.core(Cmd::SelectReplayChannel { channel });
        }
        self.state.open_modal = Some(ActiveModal::ReplayController);
    }

    pub(crate) fn replay_transport_status(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let on_air = program_channel(snapshot);
        let label = match on_air {
            Some(ReplayChannel::A) => tr(Message::PanelReplayAOnAir),
            Some(ReplayChannel::B) => tr(Message::PanelReplayBOnAir),
            None if snapshot.replay.recording => tr(Message::PanelReplayBufferRunning),
            None => return,
        };
        if self.replay_button(ui, label, true)
            && let Some(channel) = on_air
        {
            self.open_replay_channel(snapshot, channel);
        }
    }

    pub(crate) fn accept_replay_directory(&mut self, snapshot: &StudioSnapshot, path: &Path) {
        let mut config = snapshot.replay.config.clone();
        config.storage_directory = path.to_string_lossy().into_owned();
        if let Some(draft) = &mut self.replay.setup {
            draft
                .storage_directory
                .clone_from(&config.storage_directory);
        }
        if config != snapshot.replay.config {
            self.core(Cmd::SetReplayConfig { config });
        }
    }

    pub(crate) fn accept_replay_camera_directory(&mut self, camera: u8, path: &Path) {
        if let Some(config) = &mut self.replay.setup {
            config
                .camera_storage_directories
                .insert(camera.to_string(), path.to_string_lossy().into_owned());
        }
    }

    pub(super) fn replay_controller(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let replay = &snapshot.replay;
        let selected = replay.selected_channel;
        let channel = &replay.channels[selected.index()];
        let input = replay_input(snapshot, selected);
        self.replay_header(ui, replay, input);
        if let Some(config) = &mut self.replay.setup {
            let (browse, apply) = setup(ui, snapshot, config);
            let updated = apply.then(|| config.clone());
            if let Some(browse) = browse {
                self.request_dialog(browse);
            }
            if let Some(config) = updated {
                self.core(Cmd::SetReplayConfig { config });
            }
        }
        ui.separator();
        if channel.quad_view {
            self.replay_quad(ui, replay, channel);
        } else {
            self.replay_monitor(
                ui,
                channel,
                input,
                program_channel(snapshot) == Some(selected),
            );
        }
        if let Some(position_ms) = scrub(ui, replay, channel) {
            self.core(Cmd::ReplayChannelSeek {
                channel: selected,
                position_ms,
            });
        }
        if !channel.quad_view {
            self.replay_angles(ui, replay, channel);
        }
        ui.separator();
        self.replay_controls(ui, replay, channel, input.is_some());
        ui.separator();
        self.replay_banks(ui, replay, input.is_some());
    }

    fn replay_header(&mut self, ui: &mut Ui, replay: &ReplayState, input: Option<InputId>) {
        ui.horizontal_wrapped(|ui| {
            for channel in ReplayChannel::ALL {
                if ui
                    .selectable_label(replay.selected_channel == channel, channel_label(channel))
                    .clicked()
                    && replay.selected_channel != channel
                {
                    self.core(Cmd::SelectReplayChannel { channel });
                }
            }
            self.replay_command(
                ui,
                true,
                if replay.recording {
                    tr(Message::PanelReplayStopBuffer)
                } else {
                    tr(Message::PanelReplayStartBuffer)
                },
                Cmd::SetReplayRecording {
                    active: !replay.recording,
                },
            );
            let channel = replay.selected_channel;
            let quad = replay.channels[channel.index()].quad_view;
            if ui
                .selectable_label(quad, tr(Message::PanelReplayQuadView))
                .clicked()
            {
                self.core(Cmd::ReplaySetQuadView {
                    channel,
                    enabled: !quad,
                });
            }
            if input.is_none()
                && ui
                    .button(tr(match channel {
                        ReplayChannel::A => Message::PanelReplayAddA,
                        ReplayChannel::B => Message::PanelReplayAddB,
                    }))
                    .clicked()
            {
                self.add(
                    replay_title(channel).into(),
                    InputCategory::None,
                    InputSourceConfig::Replay(ReplayInputConfig { channel }),
                );
            }
            let show_setup = self.replay.setup.is_some();
            if ui
                .selectable_label(show_setup, tr(Message::PanelSetup))
                .clicked()
            {
                self.replay.setup = (!show_setup).then(|| replay.config.clone());
            }
        });
        buffer_gauge(ui, &replay.runtime, replay.config.buffer_seconds);
        if let Some(error) = &replay.runtime.last_error {
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .stroke(Stroke::new(1.0, STATUS_WARN))
                .corner_radius(3.0)
                .inner_margin(6.0)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.colored_label(STATUS_WARN, tr(Message::PanelReplayRuntimeError));
                    ui.label(error);
                });
        }
    }

    fn replay_monitor(
        &self,
        ui: &mut Ui,
        channel: &ReplayChannelState,
        input: Option<InputId>,
        on_air: bool,
    ) {
        let width = ui.available_width();
        let (rect, _) =
            ui.allocate_exact_size(vec2(width, (width * 9.0 / 16.0).min(300.0)), Sense::hover());
        ui.painter().rect_filled(rect, 4.0, Color32::BLACK);
        let image = input.and_then(|id| {
            self.surfaces
                .get(SurfaceTarget::Input(id))
                .or_else(|| self.surfaces.get(SurfaceTarget::InputThumbnail(id)))
        });
        if let Some(surface) = image {
            paint_aspect_fitted(ui, rect, surface);
        } else {
            let message = if input.is_some() {
                Message::PanelReplayWaitingForReplayVideo
            } else {
                Message::PanelReplayNoPreviewInput
            };
            let painter = ui.painter_at(rect);
            let galley = painter.layout(
                tr(message).to_owned(),
                FontId::proportional(14.0),
                TEXT_MUTED,
                (rect.width() - 16.0).max(1.0),
            );
            let text = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size());
            painter.galley(text.min, galley, TEXT_MUTED);
        }
        let mode = if channel.live_follow {
            tr(Message::Live)
        } else if channel.playing {
            tr(Message::PanelReplayPlaying)
        } else {
            tr(Message::PanelReplayPaused)
        };
        let camera = tr_format(
            Message::PanelReplayHudCamera,
            &[("number", &(channel.active_camera + 1).to_string())],
        );
        let speed = replay_speed_label(channel.speed);
        let timecode = replay_timecode(channel.position_ms);
        let badges = [
            (tr(Message::Air), TALLY_PROGRAM),
            (mode, BG_PANEL),
            (camera.as_str(), BG_PANEL),
            (speed.as_str(), BG_PANEL),
            (timecode.as_str(), BG_PANEL),
        ];
        hud_badges(
            ui,
            rect.shrink(8.0),
            if on_air { &badges[..] } else { &badges[1..] },
        );
    }

    #[allow(clippy::cast_precision_loss)]
    fn replay_quad(&mut self, ui: &mut Ui, replay: &ReplayState, channel: &ReplayChannelState) {
        let width = ui.available_width().min(560.0);
        let (rect, _) = ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::hover());
        let buffered = replay
            .runtime
            .captured_frames
            .iter()
            .any(|&count| count > 0);
        let active = channel.active_event_id.is_some()
            || channel.playing
            || (!channel.live_follow && channel.transport_seq > 0);
        let quad = (buffered && active)
            .then(|| {
                self.surfaces
                    .get(SurfaceTarget::Input(channel.channel.quad_surface_id()))
            })
            .flatten();
        ui.painter().rect_filled(rect, 3.0, BG_ELEVATED);
        let picture = if let Some(surface) = quad {
            let size = vec2(surface.width as f32, surface.height as f32);
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            let picture = Rect::from_center_size(rect.center(), size * scale);
            paint_aspect_fitted(ui, picture, surface);
            picture
        } else {
            rect
        };
        let mut selected = None;
        for (camera, input) in (0_u8..).zip(replay.config.camera_inputs) {
            let size = picture.size() * 0.5;
            let offset = vec2(f32::from(camera % 2), f32::from(camera / 2));
            let tile = Rect::from_min_size(picture.min + size * offset, size);
            let response = ui.interact(
                tile,
                ui.scope_id().with(("replay quad", camera)),
                Sense::click(),
            );
            let label = camera_label(usize::from(camera) + 1);
            let selected_camera = channel.active_camera == camera;
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, selected_camera, &label)
            });
            if quad.is_none() {
                if let Some(surface) =
                    input.and_then(|id| self.surfaces.get(SurfaceTarget::InputThumbnail(id)))
                {
                    paint_aspect_fitted(ui, tile, surface);
                }
                let border = if selected_camera {
                    BORDER_FOCUS
                } else {
                    BORDER_SUBTLE
                };
                ui.painter()
                    .rect_stroke(tile, 0.0, Stroke::new(1.0, border), StrokeKind::Inside);
            }
            hud_badges(ui, tile.shrink(4.0), &[(label.as_str(), BG_PANEL)]);
            if response.on_hover_text(label).clicked() {
                selected = Some(camera);
            }
        }
        if let Some(camera) = selected {
            self.core(Cmd::ReplayChannelSelectCamera {
                channel: channel.channel,
                camera,
            });
        }
    }

    fn replay_angles(&mut self, ui: &mut Ui, replay: &ReplayState, channel: &ReplayChannelState) {
        ui.horizontal_wrapped(|ui| {
            let columns = if ui.available_width() >= 440.0 {
                4.0
            } else {
                2.0
            };
            let width = ((ui.available_width() - (columns - 1.0) * ui.spacing().item_spacing.x)
                / columns)
                .floor()
                .max(1.0);
            for (camera, input) in (0_u8..).zip(replay.config.camera_inputs) {
                let label = camera_label(usize::from(camera) + 1);
                let (rect, response) = ui.allocate_exact_size(
                    vec2(width, (width * 9.0 / 16.0).min(82.0)),
                    Sense::click(),
                );
                let active = camera == channel.active_camera;
                response.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::Button, true, active, &label)
                });
                ui.painter().rect_filled(rect, 3.0, BG_ELEVATED);
                if let Some(surface) =
                    input.and_then(|id| self.surfaces.get(SurfaceTarget::InputThumbnail(id)))
                {
                    paint_aspect_fitted(ui, rect, surface);
                }
                hud_badges(ui, rect.shrink(4.0), &[(label.as_str(), BG_PANEL)]);
                let border = if active { BORDER_FOCUS } else { BORDER_SUBTLE };
                ui.painter()
                    .rect_stroke(rect, 3.0, Stroke::new(2.0, border), StrokeKind::Inside);
                if response.on_hover_text(label).clicked() {
                    self.core(Cmd::ReplayChannelSelectCamera {
                        channel: channel.channel,
                        camera,
                    });
                }
            }
        });
    }

    fn replay_command(&mut self, ui: &mut Ui, enabled: bool, label: &str, command: Cmd) {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            self.core(command);
        }
    }
}

fn hud_badges(ui: &Ui, rect: Rect, badges: &[(&str, Color32)]) {
    let painter = ui.painter_at(rect);
    let font = FontId::monospace(11.0);
    let padding = vec2(5.0, 3.0);
    let mut anchor = rect.min;
    let mut row_height: f32 = 0.0;
    for &(label, fill) in badges {
        let galley = painter.layout(
            label.to_owned(),
            font.clone(),
            TEXT_PRIMARY,
            (rect.width() - 2.0 * padding.x).max(1.0),
        );
        let size = galley.size() + 2.0 * padding;
        if anchor.x > rect.left() && anchor.x + size.x > rect.right() {
            anchor = pos2(rect.left(), anchor.y + row_height + 4.0);
            row_height = 0.0;
        }
        painter.rect_filled(Rect::from_min_size(anchor, size), 3.0, fill);
        painter.galley(anchor + padding, galley, TEXT_PRIMARY);
        anchor.x += size.x + 4.0;
        row_height = row_height.max(size.y);
    }
}

fn camera_label(number: usize) -> String {
    tr_format(
        Message::PanelReplayCameraNumber,
        &[("number", &number.to_string())],
    )
}

fn replay_speed_label(speed: f32) -> String {
    tr_format(
        Message::PanelReplaySpeedMultiplier,
        &[("speed", &format!("{speed:.2}"))],
    )
}

fn replay_timecode(ms: u64) -> String {
    format!(
        "{:02}:{:02}.{}",
        ms / 60_000,
        ms / 1_000 % 60,
        ms / 100 % 10
    )
}

fn buffer_gauge(ui: &mut Ui, runtime: &ReplayRuntimeStatus, seconds: u32) {
    let elapsed = runtime.rolling_duration_ms();
    let target = u64::from(seconds) * 1_000;
    let used_mb = runtime.storage_used_bytes / (1024 * 1024);
    let limit_mb = runtime.storage_limit_bytes / (1024 * 1024);
    let storage = if limit_mb == 0 {
        tr_format(
            Message::PanelReplayStorageUsed,
            &[("used", &used_mb.to_string())],
        )
    } else {
        tr_format(
            Message::PanelReplayStorageLimited,
            &[
                ("used", &used_mb.to_string()),
                ("limit", &limit_mb.to_string()),
            ],
        )
    };
    let dropped = runtime
        .dropped_frames
        .into_iter()
        .fold(0_u64, u64::saturating_add);
    let label = tr_format(
        Message::PanelReplayBufferTime,
        &[
            (
                "elapsed",
                &format!("{}.{}", elapsed / 1_000, elapsed / 100 % 10),
            ),
            ("target", &seconds.to_string()),
        ],
    );
    ui.horizontal_wrapped(|ui| {
        let label_width = ui
            .painter()
            .layout_no_wrap(
                label.clone(),
                egui::TextStyle::Body.resolve(ui.style()),
                TEXT_PRIMARY,
            )
            .size()
            .x;
        let fits = label_width + 16.0 <= ui.available_width();
        let width = (label_width + 16.0).max(160.0).min(ui.available_width());
        ui.add(
            egui::ProgressBar::new(timeline_fraction(elapsed, target))
                .desired_width(width)
                .text(if fits { label.as_str() } else { "" }),
        );
        if !fits {
            ui.label(label);
        }
        ui.label(mono(tr_format(
            Message::PanelReplayBufferStorage,
            &[("storage", &storage), ("dropped", &dropped.to_string())],
        )));
    });
}

fn scrub(ui: &mut Ui, replay: &ReplayState, channel: &ReplayChannelState) -> Option<u64> {
    let (start, end) = replay.seek_bounds(channel);
    let span = end.saturating_sub(start);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag());
    let label = tr(Message::PanelReplaySeekBuffer);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, span != 0, label));
    let response = response.on_hover_text(label);
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, BG_ELEVATED);
    if span == 0 {
        return None;
    }
    let x = |time: u64| {
        rect.left() + rect.width() * timeline_fraction(time.saturating_sub(start), span)
    };
    if let Some(event) = replay
        .events
        .iter()
        .find(|event| Some(event.id) == channel.active_event_id)
    {
        painter.rect_filled(
            Rect::from_x_y_ranges(x(event.mark_in_ms)..=x(event.mark_out_ms), rect.y_range()),
            2.0,
            BORDER_FOCUS.gamma_multiply(0.35),
        );
    }
    if let Some(mark) = replay.pending_mark_in_ms {
        painter.vline(x(mark), rect.y_range(), Stroke::new(2.0, STATUS_WARN));
    }
    let playhead = x(channel.position_ms);
    painter.vline(playhead, rect.y_range(), Stroke::new(2.0, TEXT_PRIMARY));
    painter.circle_filled(pos2(playhead, rect.center().y), 3.5, TEXT_PRIMARY);
    let cursor = response.interact_pointer_pos()?;
    if response.clicked() || (response.dragged() && response.drag_delta() != egui::Vec2::ZERO) {
        let fraction = ((cursor.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        // Only the relative buffer span is converted, preserving the master clock offset.
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let offset = (f64::from(fraction) * span as f64).round() as u64;
        Some(start.saturating_add(offset).min(end))
    } else {
        None
    }
}

#[allow(clippy::cast_precision_loss)]
fn timeline_fraction(offset: u64, span: u64) -> f32 {
    offset.min(span) as f32 / span.max(1) as f32
}

fn setup(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    config: &mut ReplayConfig,
) -> (Option<FileDialogKind>, bool) {
    ui.separator();
    let capture = |ui: &mut Ui, config: &mut ReplayConfig| {
        camera_setup(ui, snapshot, &mut config.camera_inputs);
        storage_setup(ui, config)
    };
    let browse = if ui.available_width() >= 680.0 {
        let mut browse = None;
        ui.columns(2, |cols| {
            let [capture_ui, playback_ui] = cols else {
                unreachable!("two setup columns");
            };
            browse = capture(capture_ui, config);
            playback_setup(playback_ui, config);
        });
        browse
    } else {
        let browse = capture(ui, config);
        ui.separator();
        playback_setup(ui, config);
        browse
    };
    let validation = config.validate();
    if let Err(error) = &validation {
        ui.colored_label(STATUS_WARN, replay_validation(error))
            .on_hover_text(error.to_string());
    }
    (
        browse,
        ui.add_enabled(validation.is_ok(), egui::Button::new(tr(Message::Apply)))
            .clicked(),
    )
}

fn replay_validation(error: &CoreError) -> String {
    let CoreError::Validation(detail) = error else {
        return tr(Message::PanelReplayInvalidConfig).to_owned();
    };
    let setting = match detail.as_str() {
        "duplicate replay camera" => return tr(Message::PanelReplayDuplicateCamera).to_owned(),
        "invalid replay buffer_seconds" => Message::PanelReplayBufferDuration,
        "invalid replay max_memory_mb" => Message::PanelReplayRamLimit,
        "invalid replay min_free_disk_mb" => Message::PanelReplayMinFreeDisk,
        "invalid replay jpeg_quality" => Message::PanelReplayJpegQuality,
        "invalid replay default_speed" => Message::PanelReplayDefaultSpeed,
        "invalid replay default_clip_seconds" => Message::PanelReplayQuickClipSeconds,
        "invalid replay transition_in_ms" => Message::PanelReplayTransitionIn,
        "invalid replay transition_out_ms" => Message::PanelReplayTransitionOut,
        "invalid replay playlist_crossfade_ms" => Message::PanelReplayPlaylistCrossfade,
        _ => return tr(Message::PanelReplayInvalidConfig).to_owned(),
    };
    tr_format(
        Message::PanelReplayInvalidSetting,
        &[("setting", tr(setting))],
    )
}

fn camera_setup(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    cameras: &mut [Option<InputId>; MAX_REPLAY_CAMERAS],
) {
    for index in 0..cameras.len() {
        let mut selected = cameras[index];
        egui::ComboBox::new(("replay setup camera", index), camera_label(index + 1))
            .selected_text(panel_input_name(snapshot, selected))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, tr(Message::PanelNone));
                for input in &snapshot.inputs {
                    let id = Some(input.id);
                    if input.kind() != InputKind::Replay
                        && (cameras[index] == id || !cameras.contains(&id))
                    {
                        ui.selectable_value(&mut selected, id, panel_input_name(snapshot, id));
                    }
                }
            });
        cameras[index] = selected;
    }
}

fn storage_setup(ui: &mut Ui, config: &mut ReplayConfig) -> Option<FileDialogKind> {
    picker(
        ui,
        Message::PanelReplayStorageMode,
        &mut config.storage_mode,
        &[
            (ReplayStorageMode::Ram, "RAM"),
            (ReplayStorageMode::Disk, tr(Message::PanelReplayDisk)),
        ],
    );
    panel_text(ui, Message::PanelDirectory, &mut config.storage_directory);
    let mut browse = ui
        .button(tr(Message::PanelBrowse))
        .clicked()
        .then_some(FileDialogKind::SelectReplayDirectory);
    if config.storage_mode == ReplayStorageMode::Disk {
        for camera in 1_u8..=4 {
            let key = camera.to_string();
            let mut path = config
                .camera_storage_directories
                .get(&key)
                .cloned()
                .unwrap_or_default();
            let camera_name = camera_label(usize::from(camera));
            ui.push_id(camera, |ui| {
                ui.label(tr_format(
                    Message::PanelReplayCameraDirectory,
                    &[("camera", &camera_name)],
                ));
                ui.text_edit_singleline(&mut path);
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr(Message::PanelBrowse)).clicked() {
                        browse = Some(FileDialogKind::SelectReplayCameraDirectory { camera });
                    }
                    if ui
                        .add_enabled(
                            !path.is_empty(),
                            egui::Button::new(tr(Message::PanelReplayUseDefault)),
                        )
                        .clicked()
                    {
                        path.clear();
                    }
                });
            });
            if path.trim().is_empty() {
                config.camera_storage_directories.remove(&key);
            } else {
                config.camera_storage_directories.insert(key, path);
            }
        }
    }
    number(
        ui,
        tr(Message::PanelReplayBufferDuration),
        &mut config.buffer_seconds,
        MIN_BUFFER_SECONDS..=MAX_BUFFER_SECONDS,
        " s",
    );
    number(
        ui,
        tr(Message::PanelReplayRamLimit),
        &mut config.max_memory_mb,
        64..=8_192,
        " MB",
    );
    number(
        ui,
        tr(Message::PanelReplayMinFreeDisk),
        &mut config.min_free_disk_mb,
        256..=65_536,
        " MB",
    );
    picker(
        ui,
        Message::PanelReplayCaptureProfile,
        &mut config.capture_profile,
        &[
            (ReplayCaptureProfile::Native, tr(Message::PanelReplayNative)),
            (ReplayCaptureProfile::P720, "720p"),
            (ReplayCaptureProfile::P540, "540p"),
        ],
    );
    number(
        ui,
        tr(Message::PanelReplayJpegQuality),
        &mut config.jpeg_quality,
        50..=95,
        "",
    );
    browse
}

fn playback_setup(ui: &mut Ui, config: &mut ReplayConfig) {
    picker(
        ui,
        Message::PanelReplaySlowMotionMode,
        &mut config.slow_mo_mode,
        &[
            (ReplaySlowMoMode::Blend, tr(Message::PanelReplayBlend)),
            (ReplaySlowMoMode::Nearest, tr(Message::PanelReplayNearest)),
        ],
    );
    picker(
        ui,
        Message::PanelReplayAudioMode,
        &mut config.audio_mode,
        &[
            (
                ReplayAudioMode::MuteInSlowMo,
                tr(Message::PanelReplayMuteInSlowMotion),
            ),
            (
                ReplayAudioMode::TimeScaled,
                tr(Message::PanelReplayTimeScaled),
            ),
            (ReplayAudioMode::Muted, tr(Message::PanelReplayMuted)),
        ],
    );
    transition_setup(
        ui,
        Message::PanelReplayTransitionIn,
        &mut config.transition_in,
        &mut config.transition_in_ms,
    );
    transition_setup(
        ui,
        Message::PanelReplayTransitionOut,
        &mut config.transition_out,
        &mut config.transition_out_ms,
    );
    ui.checkbox(
        &mut config.auto_return_to_live,
        tr(Message::PanelReplayAutoReturnToLive),
    );
    ui.add(speed_slider(&mut config.default_speed).text(tr(Message::PanelReplayDefaultSpeed)));
    number(
        ui,
        tr(Message::PanelReplayQuickClipSeconds),
        &mut config.default_clip_seconds,
        2..=120,
        " s",
    );
    number(
        ui,
        tr(Message::PanelReplayPlaylistCrossfade),
        &mut config.playlist_crossfade_ms,
        0..=2_000,
        " ms",
    );
}

fn number<T: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
    suffix: &str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        ui.add(egui::DragValue::new(value).range(range).suffix(suffix));
    });
}

fn picker<T: Copy + PartialEq>(ui: &mut Ui, label: Message, value: &mut T, choices: &[(T, &str)]) {
    let selected = choices
        .iter()
        .find(|(option, _)| option == value)
        .map_or("", |(_, name)| *name);
    egui::ComboBox::new(label, tr(label))
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for &(option, name) in choices {
                ui.selectable_value(value, option, name);
            }
        });
}

fn transition_setup(ui: &mut Ui, label: Message, kind: &mut TransitionKind, duration: &mut u32) {
    use TransitionKind as T;

    const PRIMARY: [T; 12] = [
        T::Cut,
        T::Fade,
        T::Wipe,
        T::Slide,
        T::Stinger1,
        T::Stinger2,
        T::Stinger3,
        T::Stinger4,
        T::Stinger5,
        T::Stinger6,
        T::Stinger7,
        T::Stinger8,
    ];
    ui.push_id(label, |ui| {
        egui::ComboBox::new(label, tr(label))
            .selected_text(transition_label(*kind))
            .height(400.0)
            .show_ui(ui, |ui| {
                for option in PRIMARY.into_iter().chain(
                    T::ALL
                        .into_iter()
                        .filter(|option| !PRIMARY.contains(option)),
                ) {
                    ui.selectable_value(kind, option, transition_label(option));
                }
            });
        ui.add_enabled_ui(*kind != TransitionKind::Cut, |ui| {
            number(ui, tr(Message::PanelDuration), duration, 0..=10_000, " ms");
        });
    });
}

fn transition_label(kind: TransitionKind) -> &'static str {
    use TransitionKind as T;
    match kind {
        T::Cut => tr(Message::PanelReplayCut),
        T::Fade => tr(Message::EffectFade),
        T::Zoom => tr(Message::EffectZoom),
        T::Wipe => tr(Message::EffectWipe),
        T::Slide => tr(Message::EffectSlide),
        T::Fly => tr(Message::EffectFly),
        T::CrossZoom => tr(Message::EffectCrossZoom),
        T::FlyRotate => tr(Message::EffectFlyRotate),
        T::Cube => tr(Message::EffectCube),
        T::CubeZoom => tr(Message::EffectCubeZoom),
        T::VerticalWipe => tr(Message::EffectVerticalWipe),
        T::VerticalSlide => tr(Message::EffectVerticalSlide),
        T::Merge => tr(Message::EffectMerge),
        T::WipeReverse => tr(Message::PanelReplayWipeReverse),
        T::SlideReverse => tr(Message::PanelReplaySlideReverse),
        T::Stinger1 => tr(Message::PanelReplayStinger1),
        T::Stinger2 => tr(Message::PanelReplayStinger2),
        T::Stinger3 => tr(Message::PanelReplayStinger3),
        T::Stinger4 => tr(Message::PanelReplayStinger4),
        T::Stinger5 => tr(Message::PanelReplayStinger5),
        T::Stinger6 => tr(Message::PanelReplayStinger6),
        T::Stinger7 => tr(Message::PanelReplayStinger7),
        T::Stinger8 => tr(Message::PanelReplayStinger8),
    }
}

fn speed_slider(speed: &mut f32) -> egui::Slider<'_> {
    egui::Slider::new(speed, MIN_REPLAY_SPEED..=MAX_REPLAY_SPEED)
        .fixed_decimals(2)
        .step_by(0.01)
        .suffix("x")
}

impl StudioApp {
    fn replay_controls(
        &mut self,
        ui: &mut Ui,
        replay: &ReplayState,
        state: &ReplayChannelState,
        has_input: bool,
    ) {
        self.replay_marks(ui, replay, state);
        let channel = state.channel;
        ui.horizontal_wrapped(|ui| {
            let step_back = tr_format(Message::PanelReplayStepFrames, &[("frames", "-1")]);
            let step_forward = tr_format(Message::PanelReplayStepFrames, &[("frames", "+1")]);
            for (label, command) in [
                (
                    step_back.as_str(),
                    Cmd::ReplayChannelStepFrames {
                        channel,
                        delta_frames: -1,
                    },
                ),
                (
                    if state.playing {
                        tr(Message::PanelPause)
                    } else {
                        tr(Message::ReplayPlay)
                    },
                    Cmd::ReplayChannelTogglePlayPause { channel },
                ),
                (
                    step_forward.as_str(),
                    Cmd::ReplayChannelStepFrames {
                        channel,
                        delta_frames: 1,
                    },
                ),
                (
                    tr(Message::ReplayLive),
                    Cmd::ReplayChannelGoLive { channel },
                ),
            ] {
                self.replay_command(ui, true, label, command);
            }
            if ui
                .selectable_label(state.looping, tr(Message::PanelLoop))
                .clicked()
            {
                self.core(Cmd::ReplayChannelSetLoop {
                    channel,
                    enabled: !state.looping,
                });
            }
            self.replay_command(
                ui,
                has_input,
                tr(Message::PanelReplayToAir),
                Cmd::ReplayTransitionToAir { channel },
            );
            self.replay_command(
                ui,
                has_input,
                tr(Message::ReturnLive),
                Cmd::ReplayReturnToLive { channel },
            );
        });
        ui.horizontal_wrapped(|ui| {
            let mut speed = state.speed;
            for preset in SPEEDS {
                if ui
                    .selectable_label((speed - preset).abs() < 0.001, replay_speed_label(preset))
                    .clicked()
                {
                    speed = preset;
                }
            }
            ui.add(speed_slider(&mut speed).text(tr(Message::ReplaySpeeds)));
            if (speed - state.speed).abs() >= 0.001 {
                self.core(Cmd::ReplayChannelSetSpeed { channel, speed });
            }
        });
    }

    fn replay_marks(&mut self, ui: &mut Ui, replay: &ReplayState, channel: &ReplayChannelState) {
        let ready = replay.runtime.rolling_duration_ms() > 0;
        let at_ms = (!channel.live_follow).then_some(channel.position_ms);
        let position = at_ms.unwrap_or(replay.runtime.buffer_end_ms);
        let in_buffer = (replay.runtime.rolling_window_start_ms()..=replay.runtime.buffer_end_ms)
            .contains(&position);
        let camera = Some(channel.active_camera).filter(|&camera| {
            replay
                .runtime
                .captured_frames
                .get(usize::from(camera))
                .is_some_and(|&frames| frames > 0)
        });
        ui.horizontal_wrapped(|ui| {
            self.replay_command(
                ui,
                ready && in_buffer,
                tr(Message::MarkIn),
                Cmd::ReplayMarkIn { at_ms },
            );
            self.replay_command(
                ui,
                in_buffer
                    && replay.pending_mark_in_ms.is_some_and(|mark| {
                        mark >= replay.runtime.rolling_window_start_ms() && mark < position
                    }),
                tr(Message::MarkOut),
                Cmd::ReplayMarkOut {
                    at_ms,
                    name: None,
                    bank: None,
                    camera,
                    speed: None,
                },
            );
            self.replay_command(
                ui,
                replay.pending_mark_in_ms.is_some(),
                tr(Message::Cancel),
                Cmd::ReplayMarkCancel,
            );
            for seconds in [5, 10, 20] {
                let label = tr_format(
                    Message::PanelReplaySeconds,
                    &[("seconds", &format!("-{seconds}"))],
                );
                self.replay_command(
                    ui,
                    ready,
                    &label,
                    Cmd::ReplayMarkLastSeconds {
                        seconds,
                        name: None,
                        bank: None,
                        camera,
                        speed: None,
                    },
                );
            }
        });
    }

    fn replay_banks(&mut self, ui: &mut Ui, replay: &ReplayState, has_input: bool) {
        let channel = replay.selected_channel;
        let bank = replay.selected_bank;
        let mut counts = [0_usize; MAX_REPLAY_BANKS];
        for event in &replay.events {
            counts[usize::from(event.bank)] += 1;
        }
        ui.horizontal_wrapped(|ui| {
            for (index, count) in (0_u8..).zip(counts) {
                if ui
                    .selectable_label(
                        bank == index,
                        tr_format(
                            Message::PanelReplayBankCount,
                            &[
                                ("number", &(index + 1).to_string()),
                                ("count", &count.to_string()),
                            ],
                        ),
                    )
                    .clicked()
                    && index != bank
                {
                    self.core(Cmd::SelectReplayBank { bank: index });
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let nonempty = counts[usize::from(bank)] > 0;
            self.replay_command(
                ui,
                has_input && nonempty,
                tr(Message::PanelReplayPlayBankToAir),
                Cmd::ReplayPlayBank {
                    channel,
                    bank,
                    to_air: true,
                },
            );
            self.replay_command(
                ui,
                nonempty,
                tr(Message::PanelReplayClearBank),
                Cmd::ClearReplayBank { bank },
            );
            if replay.runtime.export_in_progress {
                ui.label(tr(Message::PanelReplayExporting));
            }
        });
        if counts[usize::from(bank)] == 0 {
            ui.weak(tr(Message::NoReplayEvents));
        }
        self.replay.names.retain(|id, _| {
            replay
                .events
                .iter()
                .any(|event| event.id == *id && event.bank == bank)
        });
        for event in replay.events.iter().filter(|event| event.bank == bank) {
            ui.push_id(event.id, |ui| {
                ui.separator();
                self.replay_event(ui, replay, event, has_input);
            });
        }
    }

    fn replay_event(
        &mut self,
        ui: &mut Ui,
        replay: &ReplayState,
        event: &ReplayEvent,
        has_input: bool,
    ) {
        let id = event.id;
        ui.horizontal_wrapped(|ui| {
            let name = self.replay_event_name(ui, event);
            ui.label(mono(replay_timecode(event.mark_out_ms - event.mark_in_ms)));
            ui.label(mono(tr_format(
                Message::PanelReplayEventCamera,
                &[("number", &(event.default_camera + 1).to_string())],
            )));
            let mut speed = event.speed;
            let speed = ui.add(speed_slider(&mut speed)).changed().then_some(speed);
            let favorite = ui
                .selectable_label(event.favorite, tr(Message::PanelReplayFavorite))
                .clicked()
                .then_some(!event.favorite);
            if name.is_some() || speed.is_some() || favorite.is_some() {
                self.core(Cmd::UpdateReplayEvent {
                    id,
                    name,
                    bank: None,
                    mark_in_ms: None,
                    mark_out_ms: None,
                    default_camera: None,
                    speed,
                    favorite,
                });
            }
        });
        ui.horizontal_wrapped(|ui| {
            let in_ms = trim(
                ui,
                tr(Message::PanelReplayTrimIn),
                event.mark_in_ms,
                event
                    .mark_in_ms
                    .min(replay.runtime.rolling_window_start_ms())
                    ..=event.mark_out_ms - 1,
            );
            let out_ms = trim(
                ui,
                tr(Message::PanelReplayTrimOut),
                event.mark_out_ms,
                event.mark_in_ms + 1
                    ..=if event.mark_out_ms < replay.runtime.rolling_window_start_ms() {
                        event.mark_out_ms
                    } else {
                        replay.runtime.buffer_end_ms
                    },
            );
            if in_ms.is_some() || out_ms.is_some() {
                self.core(Cmd::UpdateReplayEvent {
                    id,
                    name: None,
                    bank: None,
                    mark_in_ms: in_ms,
                    mark_out_ms: out_ms,
                    default_camera: None,
                    speed: None,
                    favorite: None,
                });
            }
            for (label, to_air) in [
                (tr(Message::ReplayPlay), false),
                (tr(Message::ReplayAir), true),
            ] {
                self.replay_command(
                    ui,
                    !to_air || has_input,
                    label,
                    Cmd::ReplayPlayEvent {
                        channel: replay.selected_channel,
                        event_id: id,
                        camera: None,
                        speed: None,
                        to_air,
                    },
                );
            }
            if ui
                .add_enabled(
                    !replay.runtime.export_in_progress,
                    egui::Button::new(tr(Message::PanelReplayExport)),
                )
                .clicked()
            {
                self.request_dialog(FileDialogKind::ExportReplayClip {
                    event_id: id,
                    camera: event.default_camera,
                    speed: event.speed,
                });
            }
            self.replay_command(
                ui,
                true,
                tr(Message::PanelDelete),
                Cmd::RemoveReplayEvent { id },
            );
        });
    }

    fn replay_event_name(&mut self, ui: &mut Ui, event: &ReplayEvent) -> Option<String> {
        let mut name = self
            .replay
            .names
            .remove(&event.id)
            .unwrap_or_else(|| event.name.clone());
        let response = ui.add(
            egui::TextEdit::singleline(&mut name)
                .id_salt(("replay event name", event.id))
                .desired_width(130.0)
                .hint_text(tr(Message::PanelReplayEventName)),
        );
        if response.has_focus() {
            self.replay.names.insert(event.id, name);
            None
        } else if response.lost_focus() && !name.trim().is_empty() && name != event.name {
            Some(name.trim().to_owned())
        } else {
            None
        }
    }
}

fn trim(
    ui: &mut Ui,
    label: &str,
    value: u64,
    bounds: std::ops::RangeInclusive<u64>,
) -> Option<u64> {
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        let mut changed = None;
        for (delta, seconds) in [(-500, "-0.5"), (500, "+0.5")] {
            let next = value
                .checked_add_signed(delta)
                .filter(|next| bounds.contains(next));
            if ui
                .add_enabled(
                    next.is_some(),
                    egui::Button::new(tr_format(
                        Message::PanelReplaySeconds,
                        &[("seconds", seconds)],
                    )),
                )
                .clicked()
            {
                changed = next;
            }
        }
        changed
    })
    .inner
}
