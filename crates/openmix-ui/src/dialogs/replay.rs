use std::collections::HashMap;
use std::path::Path;

use egui::{Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use openmix_compositor::SurfaceTarget;
use openmix_core::{
    CoreCommand as Cmd, InputCategory, InputId, InputKind, InputSourceConfig, MAX_BUFFER_SECONDS,
    MAX_REPLAY_BANKS, MAX_REPLAY_CAMERAS, MAX_REPLAY_SPEED, MIN_BUFFER_SECONDS, MIN_REPLAY_SPEED,
    MixId, ReplayAudioMode, ReplayCaptureProfile, ReplayChannel, ReplayChannelState, ReplayConfig,
    ReplayEvent, ReplayEventId, ReplayInputConfig, ReplayRuntimeStatus, ReplaySlowMoMode,
    ReplayState, ReplayStorageMode, StudioSnapshot, TransitionKind,
};

use super::{input_name, text};
use crate::app::StudioApp;
use crate::backend::{ActiveModal, FileDialogKind};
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

pub(super) const fn channel_label(channel: ReplayChannel) -> &'static str {
    match channel {
        ReplayChannel::A => "Channel A",
        ReplayChannel::B => "Channel B",
    }
}

pub(super) const fn replay_title(channel: ReplayChannel) -> &'static str {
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
            Some(ReplayChannel::A) => "Replay A ON AIR",
            Some(ReplayChannel::B) => "Replay B ON AIR",
            None if snapshot.replay.recording => "Replay BUF",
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

    pub(super) fn replay_controller(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let replay = &snapshot.replay;
        let selected = replay.selected_channel;
        let channel = &replay.channels[selected.index()];
        let input = replay_input(snapshot, selected);
        self.replay_header(ui, replay, input);
        if let Some(config) = &mut self.replay.setup {
            let (browse, apply) = setup(ui, snapshot, config);
            let updated = apply.then(|| config.clone());
            if browse {
                self.request_dialog(FileDialogKind::SelectReplayDirectory);
            }
            if let Some(config) = updated {
                self.core(Cmd::SetReplayConfig { config });
            }
        }
        ui.separator();
        self.replay_monitor(
            ui,
            channel,
            input,
            program_channel(snapshot) == Some(selected),
        );
        if let Some(position_ms) = scrub(ui, replay, channel) {
            self.core(Cmd::ReplayChannelSeek {
                channel: selected,
                position_ms,
            });
        }
        self.replay_angles(ui, replay, channel);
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
                    "Stop Buffer"
                } else {
                    "Start Buffer"
                },
                Cmd::SetReplayRecording {
                    active: !replay.recording,
                },
            );
            let channel = replay.selected_channel;
            if input.is_none()
                && ui
                    .button(format!("Add {}", replay_title(channel)))
                    .clicked()
            {
                self.add(
                    replay_title(channel).into(),
                    InputCategory::None,
                    InputSourceConfig::Replay(ReplayInputConfig { channel }),
                );
            }
            let show_setup = self.replay.setup.is_some();
            if ui.selectable_label(show_setup, "Setup").clicked() {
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
                    ui.colored_label(STATUS_WARN, error);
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
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                if input.is_some() {
                    "Waiting for replay video"
                } else {
                    "Add a Replay input to preview"
                },
                FontId::proportional(14.0),
                TEXT_MUTED,
            );
        }
        let mode = if channel.live_follow {
            "LIVE"
        } else if channel.playing {
            "PLAY"
        } else {
            "PAUSE"
        };
        let mut anchor = rect.left_top() + vec2(8.0, 8.0);
        if on_air {
            anchor = hud_badge(ui, anchor, "ON AIR", TALLY_PROGRAM);
        }
        anchor = hud_badge(ui, anchor, mode, BG_PANEL);
        anchor = hud_badge(
            ui,
            anchor,
            &format!("CAM {}", channel.active_camera + 1),
            BG_PANEL,
        );
        anchor = hud_badge(ui, anchor, &format!("{:.2}x", channel.speed), BG_PANEL);
        hud_badge(ui, anchor, &replay_timecode(channel.position_ms), BG_PANEL);
    }

    fn replay_angles(&mut self, ui: &mut Ui, replay: &ReplayState, channel: &ReplayChannelState) {
        ui.horizontal(|ui| {
            let width = ((ui.available_width() - 3.0 * ui.spacing().item_spacing.x) / 4.0).max(1.0);
            for (camera, input) in (0_u8..).zip(replay.config.camera_inputs) {
                let label = format!("Cam {}", camera + 1);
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
                hud_badge(ui, rect.left_top() + vec2(4.0, 4.0), &label, BG_PANEL);
                let border = if active { BORDER_FOCUS } else { BORDER_SUBTLE };
                ui.painter()
                    .rect_stroke(rect, 3.0, Stroke::new(2.0, border), StrokeKind::Inside);
                if response.clicked() {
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

fn hud_badge(ui: &Ui, anchor: egui::Pos2, label: &str, fill: Color32) -> egui::Pos2 {
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(label.to_owned(), FontId::monospace(11.0), TEXT_PRIMARY);
    let padding = vec2(5.0, 3.0);
    let background = Rect::from_min_size(anchor, galley.size() + 2.0 * padding);
    painter.rect_filled(background, 3.0, fill);
    painter.galley(anchor + padding, galley, TEXT_PRIMARY);
    background.right_top() + vec2(4.0, 0.0)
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
        format!("{used_mb} MB")
    } else {
        format!("{used_mb} / {limit_mb} MB")
    };
    let dropped = runtime
        .dropped_frames
        .into_iter()
        .fold(0_u64, u64::saturating_add);
    let label = format!("{}.{}s / {seconds}s", elapsed / 1_000, elapsed / 100 % 10);
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::ProgressBar::new(timeline_fraction(elapsed, target))
                .desired_width(160.0)
                .text(label),
        );
        ui.label(mono(format!("{storage} | {dropped} dropped")));
    });
}

fn scrub(ui: &mut Ui, replay: &ReplayState, channel: &ReplayChannelState) -> Option<u64> {
    let (start, end) = replay.seek_bounds(channel);
    let span = end.saturating_sub(start);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag());
    let response = response.on_hover_text("Seek replay buffer");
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

fn setup(ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut ReplayConfig) -> (bool, bool) {
    ui.separator();
    let mut browse = false;
    ui.columns(2, |cols| {
        let [capture, playback] = cols else {
            unreachable!("two setup columns");
        };
        camera_setup(capture, snapshot, &mut config.camera_inputs);
        browse = storage_setup(capture, config);
        playback_setup(playback, config);
    });
    let validation = config.validate();
    if let Err(error) = &validation {
        ui.colored_label(STATUS_WARN, error.to_string());
    }
    (
        browse,
        ui.add_enabled(validation.is_ok(), egui::Button::new("Apply"))
            .clicked(),
    )
}

fn camera_setup(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    cameras: &mut [Option<InputId>; MAX_REPLAY_CAMERAS],
) {
    for index in 0..cameras.len() {
        let mut selected = cameras[index];
        egui::ComboBox::from_label(format!("Cam {}", index + 1))
            .selected_text(input_name(snapshot, selected))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, "None");
                for input in &snapshot.inputs {
                    let id = Some(input.id);
                    if input.kind() != InputKind::Replay
                        && (cameras[index] == id || !cameras.contains(&id))
                    {
                        ui.selectable_value(&mut selected, id, input_name(snapshot, id));
                    }
                }
            });
        cameras[index] = selected;
    }
}

fn storage_setup(ui: &mut Ui, config: &mut ReplayConfig) -> bool {
    picker(
        ui,
        "Storage Mode",
        &mut config.storage_mode,
        &[
            (ReplayStorageMode::Ram, "RAM"),
            (ReplayStorageMode::Disk, "Disk"),
        ],
    );
    text(ui, "Directory", &mut config.storage_directory);
    let browse = ui.button("Browse").clicked();
    number(
        ui,
        "Buffer Duration",
        &mut config.buffer_seconds,
        MIN_BUFFER_SECONDS..=MAX_BUFFER_SECONDS,
        " s",
    );
    number(
        ui,
        "RAM Limit",
        &mut config.max_memory_mb,
        64..=8_192,
        " MB",
    );
    number(
        ui,
        "Min Free Disk",
        &mut config.min_free_disk_mb,
        256..=65_536,
        " MB",
    );
    picker(
        ui,
        "Capture Profile",
        &mut config.capture_profile,
        &[
            (ReplayCaptureProfile::Native, "Native"),
            (ReplayCaptureProfile::P720, "720p"),
            (ReplayCaptureProfile::P540, "540p"),
        ],
    );
    number(ui, "JPEG Quality", &mut config.jpeg_quality, 50..=95, "");
    browse
}

fn playback_setup(ui: &mut Ui, config: &mut ReplayConfig) {
    picker(
        ui,
        "Slow-Mo Mode",
        &mut config.slow_mo_mode,
        &[
            (ReplaySlowMoMode::Blend, "Blend"),
            (ReplaySlowMoMode::Nearest, "Nearest"),
        ],
    );
    picker(
        ui,
        "Audio Mode",
        &mut config.audio_mode,
        &[
            (ReplayAudioMode::MuteInSlowMo, "Mute in Slow-Mo"),
            (ReplayAudioMode::TimeScaled, "Time-Scaled"),
            (ReplayAudioMode::Muted, "Muted"),
        ],
    );
    transition_setup(
        ui,
        "Transition In",
        &mut config.transition_in,
        &mut config.transition_in_ms,
    );
    transition_setup(
        ui,
        "Transition Out",
        &mut config.transition_out,
        &mut config.transition_out_ms,
    );
    ui.checkbox(&mut config.auto_return_to_live, "Auto Return to Live");
    ui.add(speed_slider(&mut config.default_speed).text("Default Speed"));
    number(
        ui,
        "Quick Clip Seconds",
        &mut config.default_clip_seconds,
        2..=120,
        " s",
    );
    number(
        ui,
        "Playlist Crossfade",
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
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::DragValue::new(value).range(range).suffix(suffix));
    });
}

fn picker<T: Copy + PartialEq>(ui: &mut Ui, label: &str, value: &mut T, choices: &[(T, &str)]) {
    let selected = choices
        .iter()
        .find(|(option, _)| option == value)
        .map_or("", |(_, name)| *name);
    egui::ComboBox::from_label(label)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for &(option, name) in choices {
                ui.selectable_value(value, option, name);
            }
        });
}

fn transition_setup(ui: &mut Ui, label: &str, kind: &mut TransitionKind, duration: &mut u32) {
    use TransitionKind as T;

    const PRIMARY: [T; 8] = [
        T::Cut,
        T::Fade,
        T::Wipe,
        T::Slide,
        T::Stinger1,
        T::Stinger2,
        T::Stinger3,
        T::Stinger4,
    ];
    ui.push_id(label, |ui| {
        egui::ComboBox::from_label(label)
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
            number(ui, "Duration", duration, 0..=10_000, " ms");
        });
    });
}

const fn transition_label(kind: TransitionKind) -> &'static str {
    use TransitionKind as T;
    match kind {
        T::Cut => "Cut",
        T::Fade => "Fade",
        T::Zoom => "Zoom",
        T::Wipe => "Wipe",
        T::Slide => "Slide",
        T::Fly => "Fly",
        T::CrossZoom => "Cross Zoom",
        T::FlyRotate => "Fly Rotate",
        T::Cube => "Cube",
        T::CubeZoom => "Cube Zoom",
        T::VerticalWipe => "Vertical Wipe",
        T::VerticalSlide => "Vertical Slide",
        T::Merge => "Merge",
        T::WipeReverse => "Wipe Reverse",
        T::SlideReverse => "Slide Reverse",
        T::Stinger1 => "Stinger 1",
        T::Stinger2 => "Stinger 2",
        T::Stinger3 => "Stinger 3",
        T::Stinger4 => "Stinger 4",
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
            for (label, command) in [
                (
                    "-1f",
                    Cmd::ReplayChannelStepFrames {
                        channel,
                        delta_frames: -1,
                    },
                ),
                (
                    if state.playing { "Pause" } else { "Play" },
                    Cmd::ReplayChannelTogglePlayPause { channel },
                ),
                (
                    "+1f",
                    Cmd::ReplayChannelStepFrames {
                        channel,
                        delta_frames: 1,
                    },
                ),
                ("Live", Cmd::ReplayChannelGoLive { channel }),
            ] {
                self.replay_command(ui, true, label, command);
            }
            if ui.selectable_label(state.looping, "Loop").clicked() {
                self.core(Cmd::ReplayChannelSetLoop {
                    channel,
                    enabled: !state.looping,
                });
            }
            self.replay_command(
                ui,
                has_input,
                "Replay -> AIR",
                Cmd::ReplayTransitionToAir { channel },
            );
            self.replay_command(
                ui,
                has_input,
                "Return Live",
                Cmd::ReplayReturnToLive { channel },
            );
        });
        ui.horizontal_wrapped(|ui| {
            let mut speed = state.speed;
            for preset in SPEEDS {
                if ui
                    .selectable_label((speed - preset).abs() < 0.001, format!("{preset:.2}x"))
                    .clicked()
                {
                    speed = preset;
                }
            }
            ui.add(speed_slider(&mut speed).text("Speed"));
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
                "Mark In",
                Cmd::ReplayMarkIn { at_ms },
            );
            self.replay_command(
                ui,
                in_buffer
                    && replay.pending_mark_in_ms.is_some_and(|mark| {
                        mark >= replay.runtime.rolling_window_start_ms() && mark < position
                    }),
                "Mark Out",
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
                "Cancel",
                Cmd::ReplayMarkCancel,
            );
            for (seconds, label) in [(5, "-5s"), (10, "-10s"), (20, "-20s")] {
                self.replay_command(
                    ui,
                    ready,
                    label,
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
                    .selectable_label(bank == index, format!("B{} ({count})", index + 1))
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
                "Play Bank -> AIR",
                Cmd::ReplayPlayBank {
                    channel,
                    bank,
                    to_air: true,
                },
            );
            self.replay_command(ui, nonempty, "Clear Bank", Cmd::ClearReplayBank { bank });
            if replay.runtime.export_in_progress {
                ui.label("Exporting...");
            }
        });
        if counts[usize::from(bank)] == 0 {
            ui.weak("No events in this bank");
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
            ui.label(mono(format!("C{}", event.default_camera + 1)));
            let mut speed = event.speed;
            let speed = ui.add(speed_slider(&mut speed)).changed().then_some(speed);
            let favorite = ui
                .selectable_label(event.favorite, "Favorite")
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
                "In",
                event.mark_in_ms,
                event
                    .mark_in_ms
                    .min(replay.runtime.rolling_window_start_ms())
                    ..=event.mark_out_ms - 1,
            );
            let out_ms = trim(
                ui,
                "Out",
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
            for (label, to_air) in [("Play", false), ("AIR", true)] {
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
                    egui::Button::new("Export"),
                )
                .clicked()
            {
                self.request_dialog(FileDialogKind::ExportReplayClip {
                    event_id: id,
                    camera: event.default_camera,
                    speed: event.speed,
                });
            }
            self.replay_command(ui, true, "Delete", Cmd::RemoveReplayEvent { id });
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
                .desired_width(130.0)
                .hint_text("Event name"),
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
    ui.horizontal(|ui| {
        ui.label(label);
        let mut changed = None;
        for (delta, title) in [(-500, "-0.5s"), (500, "+0.5s")] {
            let next = value
                .checked_add_signed(delta)
                .filter(|next| bounds.contains(next));
            if ui
                .add_enabled(next.is_some(), egui::Button::new(title))
                .clicked()
            {
                changed = next;
            }
        }
        changed
    })
    .inner
}
