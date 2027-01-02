use crate::i18n::{decimal, format, tr};
use egui::{Color32, Rect, Sense, Stroke, Ui, WidgetInfo, pos2, vec2};
use openmix_audio::{AudioCommand, AudioTarget};
use openmix_core::{
    AudioBusId, AudioBusRouting, CoreCommand, InputRecord, StereoMeterReading, fader_to_amplitude,
};
use openmix_i18n::Message;

use crate::app::{FrameData, StudioApp};
use crate::backend::{ActiveModal, InputSettingsTab, MixerFilter};
use crate::palette::{
    BG_CANVAS, BG_CARD, BG_ELEVATED, BG_PANEL, BORDER_FOCUS, BORDER_SUBTLE, METER_CLIP,
    METER_GREEN, METER_RED, METER_YELLOW, TALLY_PREVIEW, TALLY_PROGRAM, TEXT_PRIMARY,
    TEXT_SECONDARY, icon, mono,
};

const STRIP_CHROME_HEIGHT: f32 = 200.0;
const MIN_METER_HEIGHT: f32 = 32.0;

#[derive(Debug)]
struct Strip<'a> {
    target: AudioTarget,
    input: Option<&'a InputRecord>,
    title: &'a str,
    volume: f32,
    muted: bool,
    solo: bool,
    sends: AudioBusRouting,
    send_to_master: bool,
    meter: StereoMeterReading,
    tally: u8,
}

impl StudioApp {
    #[allow(
        clippy::too_many_lines,
        reason = "Keep the immediate-mode controls in the same order as the visible form"
    )]
    pub(crate) fn mixer(&mut self, ui: &mut Ui, frame: &FrameData) -> bool {
        ui.painter().rect_filled(ui.max_rect(), 4.0, BG_PANEL);
        let mut collapse = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.heading(tr(Message::Audio));
            ui.label(
                mono(format(
                    Message::DesktopLoudness,
                    &[(
                        "value",
                        &decimal(frame.meters.master_loudness.short_term_lufs, 1),
                    )],
                ))
                .color(crate::dialogs::audio_dsp::lufs_color(
                    frame.meters.master_loudness.short_term_lufs,
                    frame.snapshot.audio.loudness_target,
                )),
            )
            .on_hover_text(format(
                Message::DesktopMomentary,
                &[(
                    "value",
                    &decimal(frame.meters.master_loudness.momentary_lufs, 1),
                )],
            ));
            if ui.max_rect().width() >= 360.0 {
                let peak = frame.meters.master_loudness.true_peak_dbtp;
                let peak_text = std::format!("{} {}", decimal(peak, 1), tr(Message::DspDbtp));
                ui.label(
                    mono(peak_text).color(crate::dialogs::audio_dsp::true_peak_color(
                        peak,
                        frame.snapshot.audio.loudness_target,
                    )),
                )
                .on_hover_text(tr(Message::DspPeak));
            }
            // Narrow mixers expose Reset in the DUCK / LUFS dialog so the
            // header stays on one row and leaves room for AFV below the fader.
            if ui.max_rect().width() >= 450.0
                && icon(
                    ui,
                    tr(Message::DesktopResetShort),
                    tr(Message::DesktopResetLoudness),
                )
                .clicked()
            {
                self.audio(AudioCommand::ResetLoudness);
            }
            if ui.small_button(tr(Message::DspDuckButton)).clicked() {
                self.state.open_modal = Some(ActiveModal::DuckingLoudness);
            }
            collapse = icon(ui, ">", tr(Message::DesktopCollapseMixer)).clicked();
        });
        ui.horizontal_wrapped(|ui| {
            for (filter, label) in [
                (MixerFilter::All, tr(Message::DesktopAll)),
                (MixerFilter::ActiveOnly, tr(Message::Active)),
                (MixerFilter::BusesOnly, tr(Message::DesktopBuses)),
            ] {
                ui.selectable_value(&mut self.state.mixer_filter, filter, label);
            }
            ui.checkbox(
                &mut self.state.show_unused_buses,
                tr(Message::DesktopUnusedBuses),
            );
        });
        // Account for translated compact controls without changing the fader's drag range.
        let controls = [
            Message::DesktopMuteShort,
            Message::DesktopSoloShort,
            Message::DesktopConfigShort,
        ];
        let width = controls
            .iter()
            .map(|&key| {
                ui.painter()
                    .layout_no_wrap(
                        tr(key).into(),
                        egui::TextStyle::Button.resolve(ui.style()),
                        TEXT_PRIMARY,
                    )
                    .size()
                    .x
                    + 2.0 * ui.spacing().button_padding.x
            })
            .sum::<f32>();
        let strip_width = (width + 18.0).max(88.0);

        let tallies = frame.snapshot.tally_string().into_bytes();
        let meter_height =
            (ui.available_height() - STRIP_CHROME_HEIGHT).clamp(MIN_METER_HEIGHT, 170.0);
        egui::ScrollArea::both()
            .id_salt("mixer strips")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for bus in &frame.snapshot.audio.buses {
                        let used = frame.snapshot.inputs.iter().any(|input| {
                            input.audio.has_audio && input.audio.buses.routes_to(bus.id)
                        });
                        if bus.id != AudioBusId::Master && !(self.state.show_unused_buses || used) {
                            continue;
                        }
                        if self.state.mixer_filter == MixerFilter::ActiveOnly
                            && bus.id != AudioBusId::Master
                            && !used
                        {
                            continue;
                        }
                        let title = if bus.name == bus.id.default_name() {
                            bus_name(bus.id)
                        } else {
                            bus.name.clone()
                        };
                        self.strip(
                            ui,
                            meter_height,
                            strip_width,
                            &Strip {
                                target: AudioTarget::Bus(bus.id),
                                input: None,
                                title: &title,
                                volume: bus.volume,
                                muted: bus.muted,
                                solo: bus.solo,
                                sends: AudioBusRouting::empty(),
                                send_to_master: bus.send_to_master,
                                meter: frame.meters.buses[bus.id.index()],
                                tally: b'0',
                            },
                        );
                    }
                    if self.state.mixer_filter != MixerFilter::BusesOnly {
                        for input in &frame.snapshot.inputs {
                            if !input.audio.has_audio
                                || (self.state.mixer_filter == MixerFilter::ActiveOnly
                                    && !input.audio.effective_on_air)
                            {
                                continue;
                            }
                            self.strip(
                                ui,
                                meter_height,
                                strip_width,
                                &Strip {
                                    target: AudioTarget::Input(input.id),
                                    input: Some(input),
                                    title: &input.short_title,
                                    volume: input.audio.volume,
                                    muted: input.audio.muted,
                                    solo: input.audio.solo,
                                    sends: input.audio.buses,
                                    send_to_master: false,
                                    meter: frame
                                        .meters
                                        .inputs
                                        .get(&input.id)
                                        .copied()
                                        .unwrap_or_default(),
                                    tally: tallies.get(input.slot.index()).copied().unwrap_or(b'0'),
                                },
                            );
                        }
                    }
                });
            });
        collapse
    }

    fn strip(&mut self, ui: &mut Ui, meter_height: f32, strip_width: f32, strip: &Strip<'_>) {
        let target = strip.target;
        self.track_clip(target, strip.meter.clip);
        let (_, rect) = ui.allocate_space(vec2(strip_width, meter_height + STRIP_CHROME_HEIGHT));
        if !ui.is_rect_visible(rect) {
            return;
        }
        let mut column = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(target)
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        egui::Frame::new()
            .fill(BG_CARD)
            .corner_radius(4)
            .inner_margin(4)
            .show(&mut column, |ui| {
                // Keep the controls visible when the fader reaches its minimum height.
                if meter_height <= MIN_METER_HEIGHT {
                    ui.spacing_mut().item_spacing.y = 2.0;
                }
                ui.set_width(strip_width - 8.0);
                let title = match target {
                    AudioTarget::Bus(bus) => format(
                        Message::DesktopBusTitle,
                        &[("token", bus.wire_token()), ("title", strip.title)],
                    ),
                    AudioTarget::Input(_) => format(
                        Message::DesktopInputName,
                        &[
                            (
                                "slot",
                                &strip.input.map_or(0, |input| input.slot.get()).to_string(),
                            ),
                            ("title", strip.title),
                        ],
                    ),
                    AudioTarget::Headphones => strip.title.to_owned(),
                };
                let text = match strip.tally {
                    b'1' => format(
                        Message::DesktopTallyTitle,
                        &[("tally", tr(Message::DesktopPgm)), ("title", &title)],
                    ),
                    b'2' => format(
                        Message::DesktopTallyTitle,
                        &[("tally", tr(Message::Prv)), ("title", &title)],
                    ),
                    _ => title.clone(),
                };
                ui.add(
                    egui::Label::new(mono(text).color(match strip.tally {
                        b'1' => TALLY_PROGRAM,
                        b'2' => TALLY_PREVIEW,
                        _ => TEXT_PRIMARY,
                    }))
                    .truncate(),
                )
                .on_hover_text(title);
                self.routing(ui, strip);
                self.clip(ui, strip);
                ui.horizontal(|ui| {
                    self.fader(ui, strip, meter_height);
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(36.0, meter_height), Sense::hover());
                    draw_meter(ui, rect, strip.meter, true);
                    let mut y = rect.top();
                    for (label, db) in [
                        (Message::DspGr, strip.meter.gain_reduction_db),
                        (Message::DspDuck, strip.meter.duck_reduction_db),
                    ] {
                        if db < -0.5 {
                            let badge =
                                Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), 14.0));
                            ui.painter().rect_filled(badge, 2.0, BG_CANVAS);
                            ui.painter().text(
                                badge.center(),
                                egui::Align2::CENTER_CENTER,
                                tr(label),
                                egui::FontId::monospace(10.0),
                                METER_YELLOW,
                            );
                            y += 15.0;
                        }
                    }
                });
                ui.label(mono(format(
                    Message::DesktopDecibels,
                    &[(
                        "value",
                        &decimal(20.0 * fader_to_amplitude(strip.volume).log10(), 1),
                    )],
                )));
                self.strip_controls(ui, strip);
            });
    }

    fn routing(&mut self, ui: &mut Ui, strip: &Strip<'_>) {
        ui.spacing_mut().item_spacing.x = 3.0;
        if let Some(input) = strip.input {
            for row in AudioBusId::ALL.chunks(4) {
                ui.horizontal(|ui| {
                    for &bus in row {
                        let token = bus.wire_token();
                        if ui
                            .add(egui::Button::new(token).selected(strip.sends.routes_to(bus)))
                            .on_hover_text(format(
                                Message::DesktopRouteAudio,
                                &[("input", strip.title), ("bus", &bus_name(bus))],
                            ))
                            .clicked()
                        {
                            self.core(CoreCommand::ToggleInputAudioBus { id: input.id, bus });
                        }
                    }
                });
            }
        } else {
            if let AudioTarget::Bus(bus) = strip.target
                && bus != AudioBusId::Master
            {
                if ui
                    .selectable_label(strip.send_to_master, tr(Message::DesktopSendMasterShort))
                    .on_hover_text(tr(Message::DesktopSendMaster))
                    .clicked()
                {
                    self.core(CoreCommand::SetBusSendToMaster {
                        bus,
                        enabled: !strip.send_to_master,
                    });
                }
            } else {
                ui.add_space(22.0);
            }
            ui.add_space(22.0);
        }
    }

    fn track_clip(&mut self, target: AudioTarget, clipped: bool) {
        if clipped {
            if !self.clip_clear_pending.contains(&target) {
                self.state.local_clip_latched.insert(target, true);
            }
        } else {
            self.clip_clear_pending.remove(&target);
        }
    }

    fn clip(&mut self, ui: &mut Ui, strip: &Strip<'_>) {
        let target = strip.target;
        let latched = self
            .state
            .local_clip_latched
            .get(&target)
            .copied()
            .unwrap_or(false);
        let button = egui::Button::new(if latched {
            tr(Message::DesktopClipActive)
        } else {
            tr(Message::DesktopClip)
        })
        .fill(if latched { METER_CLIP } else { BG_ELEVATED });
        if ui
            .add_sized([68.0, 22.0], button)
            .on_hover_text(tr(Message::DesktopClearPeak))
            .clicked()
            && self.audio(AudioCommand::ClearClip {
                target: Some(target),
            })
        {
            self.state.local_clip_latched.remove(&target);
            if strip.meter.clip {
                self.clip_clear_pending.insert(target);
            }
        }
    }

    fn fader(&mut self, ui: &mut Ui, strip: &Strip<'_>, height: f32) {
        let (rect, response) = ui.allocate_exact_size(vec2(26.0, height), Sense::click_and_drag());
        let track = rect.shrink2(vec2(0.0, 5.0));
        let y = egui::lerp(track.y_range(), 1.0 - strip.volume / 100.0);
        let x = rect.center().x;
        ui.painter().line_segment(
            [pos2(x, track.top()), pos2(x, track.bottom())],
            Stroke::new(4.0, BORDER_SUBTLE),
        );
        ui.painter().rect_filled(
            Rect::from_center_size(pos2(x, y), vec2(24.0, 8.0)),
            2.0,
            BORDER_FOCUS,
        );
        response.widget_info(|| {
            WidgetInfo::slider(
                true,
                f64::from(strip.volume),
                format(Message::DesktopChannelVolume, &[("channel", strip.title)]),
            )
        });
        let response = response.on_hover_text(tr(Message::DesktopVolumeHint));
        let volume = if response.double_clicked() {
            Some(100.0)
        } else if response.dragged() {
            let delta = ui.input(|i| i.pointer.delta().y);
            let fine = ui.input(|i| i.modifiers.shift);
            let value = if fine {
                let previous = if response.drag_started() {
                    strip.volume
                } else {
                    ui.data_mut(|data| data.get_temp::<f32>(response.id))
                        .unwrap_or(strip.volume)
                };
                previous - delta * 25.0 / track.height()
            } else {
                response.interact_pointer_pos().map_or(strip.volume, |pos| {
                    100.0 * (track.bottom() - pos.y) / track.height()
                })
            };
            let value = value.clamp(0.0, 100.0);
            ui.data_mut(|data| data.insert_temp(response.id, value));
            Some(value)
        } else {
            None
        };
        if let Some(volume) = volume {
            match strip.target {
                AudioTarget::Bus(bus) => {
                    self.core(CoreCommand::SetBusVolume { bus, volume });
                }
                AudioTarget::Input(id) => {
                    self.core(CoreCommand::SetInputVolume { id, volume });
                }
                AudioTarget::Headphones => {}
            }
        }
    }

    fn strip_controls(&mut self, ui: &mut Ui, strip: &Strip<'_>) {
        ui.horizontal(|ui| {
            let mute = ui
                .selectable_label(strip.muted, tr(Message::DesktopMuteShort))
                .on_hover_text(tr(Message::DesktopMuteChannel))
                .clicked();
            let solo = ui
                .selectable_label(strip.solo, tr(Message::DesktopSoloShort))
                .on_hover_text(tr(Message::DesktopHeadphoneSolo))
                .clicked();
            let settings = icon(
                ui,
                tr(Message::DesktopConfigShort),
                tr(Message::DesktopDspSettings),
            )
            .clicked();
            match strip.target {
                AudioTarget::Bus(bus) => {
                    if mute {
                        self.core(CoreCommand::ToggleBusMute { bus });
                    }
                    if solo {
                        self.core(CoreCommand::SetBusSolo {
                            bus,
                            solo: !strip.solo,
                        });
                    }
                    if settings {
                        self.state.open_modal = Some(ActiveModal::BusDsp { bus });
                    }
                }
                AudioTarget::Input(id) => {
                    if mute {
                        self.core(CoreCommand::ToggleInputMute { id });
                    }
                    if solo {
                        self.core(CoreCommand::SetInputSolo {
                            id,
                            solo: !strip.solo,
                        });
                    }
                    if settings {
                        self.settings(id, InputSettingsTab::AudioDsp);
                    }
                }
                AudioTarget::Headphones => {}
            }
        });
        if let Some(input) = strip.input
            && ui
                .selectable_label(input.audio.auto_mix, tr(Message::DesktopAfvShort))
                .on_hover_text(tr(Message::Afv))
                .clicked()
        {
            self.core(CoreCommand::SetInputAutoMix {
                id: input.id,
                enabled: !input.audio.auto_mix,
            });
        }
    }
}

pub(crate) fn bus_name(bus: AudioBusId) -> String {
    if bus == AudioBusId::Master {
        tr(Message::DesktopMaster).into()
    } else {
        format(Message::DesktopBus, &[("bus", bus.wire_token())])
    }
}

pub(crate) fn amplitude_dbfs(amplitude: f32) -> f32 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * amplitude.log10()
    }
}

pub(crate) fn draw_meter(ui: &Ui, rect: Rect, meter: StereoMeterReading, vertical: bool) {
    let normalized_db = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let level = |amplitude| normalized_db(amplitude_dbfs(amplitude));
    for (channel, rms, peak) in [
        (0.0, meter.rms_left, meter.peak_left),
        (1.0, meter.rms_right, meter.peak_right),
    ] {
        let bar = if vertical {
            Rect::from_min_size(
                rect.min + vec2(channel * 8.0, 0.0),
                vec2(6.0, rect.height()),
            )
        } else {
            Rect::from_min_size(
                rect.min + vec2(0.0, channel * rect.height() * 0.5),
                vec2(rect.width(), rect.height() * 0.5 - 1.0),
            )
        };
        let section = |start, end| {
            if vertical {
                Rect::from_min_max(
                    pos2(bar.left(), egui::lerp(bar.y_range(), 1.0 - end)),
                    pos2(bar.right(), egui::lerp(bar.y_range(), 1.0 - start)),
                )
            } else {
                Rect::from_min_max(
                    pos2(egui::lerp(bar.x_range(), start), bar.top()),
                    pos2(egui::lerp(bar.x_range(), end), bar.bottom()),
                )
            }
        };
        ui.painter().rect_filled(bar, 1.0, BG_CANVAS);
        let rms = level(rms);
        for (start, end, color) in [
            (0.0, normalized_db(-18.0), METER_GREEN),
            (normalized_db(-18.0), normalized_db(-6.0), METER_YELLOW),
            (normalized_db(-6.0), 1.0, METER_RED),
        ] {
            let end = end.min(rms);
            if end > start {
                ui.painter().rect_filled(section(start, end), 0.0, color);
            }
        }
        let peak = level(peak);
        if peak > 0.0 {
            ui.painter()
                .rect_filled(section((peak - 0.015).max(0.0), peak), 0.0, Color32::WHITE);
        }
    }
    if vertical {
        for db in [0.0, -6.0, -12.0, -24.0, -48.0] {
            let y = egui::lerp(rect.y_range(), 1.0 - normalized_db(db));
            ui.painter().text(
                pos2(rect.left() + 17.0, y),
                egui::Align2::LEFT_CENTER,
                format!("{db:.0}"),
                egui::FontId::monospace(7.0),
                TEXT_SECONDARY,
            );
        }
    }
}
