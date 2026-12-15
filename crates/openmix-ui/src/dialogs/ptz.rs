use std::time::Instant;

use egui::{PointerButton, Response, Sense, Ui};
use openmix_core::{
    CoreCommand, CoreError, InputId, InputKind, InputRecord, MAX_PTZ_PRESETS, PtzConfig,
    PtzProtocol, StudioSnapshot,
};
use openmix_i18n::Message;
use openmix_video::{PtzFocusCommand, VideoCommand};

use super::settings::{panel_input_name, panel_text};
use crate::app::StudioApp;
use crate::i18n::{format as tr_format, tr};

#[derive(Debug)]
pub(crate) struct PtzDraft {
    id: InputId,
    config: PtzConfig,
    speed: f32,
    save: bool,
    rename: Option<(u8, String)>,
    show_discovery: bool,
}

#[derive(Debug, Clone, Copy)]
enum PtzRelease {
    Move,
    Focus,
}

#[derive(Debug)]
pub(crate) struct PtzHoldState {
    pub(crate) id: InputId,
    release: PtzRelease,
    pub(crate) started_at: Instant,
    pub(crate) pointer_released: bool,
}

pub(crate) fn can_control(record: &InputRecord) -> bool {
    matches!(
        record.kind(),
        InputKind::CaptureDevice | InputKind::NetworkStream
    ) || record.ptz.is_some()
}

impl StudioApp {
    pub(crate) fn open_ptz(&mut self, input_id: Option<InputId>) {
        self.state.open_modal = Some(crate::backend::ActiveModal::Ptz { input_id });
    }

    pub(super) fn ptz_controller(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        requested: Option<InputId>,
    ) {
        let mut input = requested
            .filter(|id| snapshot.input_by_id(*id).is_some_and(can_control))
            .or_else(|| {
                snapshot
                    .inputs
                    .iter()
                    .find(|record| record.ptz.as_ref().is_some_and(|config| config.enabled))
                    .map(|record| record.id)
            })
            .or_else(|| {
                snapshot
                    .inputs
                    .iter()
                    .find(|record| can_control(record))
                    .map(|record| record.id)
            });
        egui::ComboBox::new("ptz camera", tr(Message::PtzCamera))
            .selected_text(panel_input_name(snapshot, input))
            .show_ui(ui, |ui| {
                for record in snapshot.inputs.iter().filter(|record| can_control(record)) {
                    ui.selectable_value(
                        &mut input,
                        Some(record.id),
                        panel_input_name(snapshot, Some(record.id)),
                    );
                }
            });
        let Some(record) = input.and_then(|id| snapshot.input_by_id(id)) else {
            ui.label(tr(Message::PanelPtzNoCameraInputs));
            return;
        };
        let id = record.id;
        self.open_ptz(Some(id));
        let mut draft = self
            .ptz
            .take()
            .filter(|draft| draft.id == id)
            .unwrap_or_else(|| {
                let config = record.ptz.clone().unwrap_or_default();
                PtzDraft {
                    id,
                    speed: config.default_speed.max(0.10),
                    config,
                    save: false,
                    rename: None,
                    show_discovery: false,
                }
            });
        let saved = record.ptz.as_ref();
        let status = &record.ptz_status;
        let connection = if let Some(error) = &status.last_error {
            tr_format(
                Message::PanelPtzStatusError,
                &[("details", &error.escape_default().to_string())],
            )
        } else if status.moving {
            tr(Message::PanelPtzMoving).into()
        } else if status.connected {
            tr(Message::PanelPtzConnected).into()
        } else {
            tr(Message::PanelPtzStandby).into()
        };
        let preset = status.active_preset.map_or_else(String::new, |slot| {
            tr_format(
                Message::PanelPtzStatusPreset,
                &[("slot", &slot.to_string())],
            )
        });
        ui.label(tr_format(
            Message::PanelPtzStatus,
            &[
                ("connection", &connection),
                ("pan", &format!("{:+.2}", status.pan)),
                ("tilt", &format!("{:+.2}", status.tilt)),
                ("zoom", &format!("{:.2}", status.zoom)),
                ("preset", &preset),
            ],
        ));
        ui.add_enabled_ui(saved.is_some_and(|config| config.enabled), |ui| {
            self.ptz_movement(ui, id, &mut draft.speed);
            self.ptz_presets(ui, &mut draft, saved);
        });
        egui::CollapsingHeader::new(tr(Message::PanelSetup))
            .id_salt("ptz setup")
            .show(ui, |ui| self.ptz_setup(ui, &mut draft, saved));
        self.ptz = Some(draft);
    }

    pub(crate) fn stop_ptz(&mut self) {
        if let Some(&PtzHoldState { id, release, .. }) = self.ptz_held.as_ref() {
            let command = match release {
                PtzRelease::Move => VideoCommand::PtzStop { id },
                PtzRelease::Focus => VideoCommand::PtzFocus {
                    id,
                    mode: PtzFocusCommand::Stop,
                },
            };
            if self.backend.dispatch_video(command).is_ok() {
                self.ptz_held = None;
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Keep the immediate-mode controls in the same order as the visible form"
    )]
    fn ptz_movement(&mut self, ui: &mut Ui, id: InputId, speed: &mut f32) {
        ui.add(egui::Slider::new(speed, 0.10..=1.0).text(tr(Message::PtzSpeed)));
        egui::Grid::new("ptz directions").show(ui, |ui| {
            for row in [
                [
                    (
                        Message::PanelPtzDirectionUpperLeft,
                        Message::PanelPtzUpperLeft,
                        -1.,
                        1.,
                    ),
                    (Message::PanelPtzDirectionUp, Message::PtzUp, 0., 1.),
                    (
                        Message::PanelPtzDirectionUpperRight,
                        Message::PanelPtzUpperRight,
                        1.,
                        1.,
                    ),
                ],
                [
                    (Message::PanelPtzDirectionLeft, Message::PtzLeft, -1., 0.),
                    (Message::PanelPtzDirectionStop, Message::PtzStop, 0., 0.),
                    (Message::PanelPtzDirectionRight, Message::PtzRight, 1., 0.),
                ],
                [
                    (
                        Message::PanelPtzDirectionLowerLeft,
                        Message::PanelPtzLowerLeft,
                        -1.,
                        -1.,
                    ),
                    (Message::PanelPtzDirectionDown, Message::PtzDown, 0., -1.),
                    (
                        Message::PanelPtzDirectionLowerRight,
                        Message::PanelPtzLowerRight,
                        1.,
                        -1.,
                    ),
                ],
            ] {
                for (label, hint, pan, tilt) in row {
                    let stop = pan == 0. && tilt == 0.;
                    let sense = if stop {
                        Sense::click()
                    } else {
                        Sense::click_and_drag()
                    };
                    let hint = tr(hint);
                    let response = ui
                        .add_sized([52., 32.], egui::Button::new(tr(label)).sense(sense))
                        .on_hover_text(hint);
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), hint)
                    });
                    if stop {
                        if response.clicked() {
                            self.video(VideoCommand::PtzStop { id });
                        }
                    } else {
                        self.ptz_hold(
                            &response,
                            VideoCommand::PtzMove {
                                id,
                                pan: pan * *speed,
                                tilt: tilt * *speed,
                                zoom: 0.,
                            },
                            id,
                        );
                    }
                }
                ui.end_row();
            }
        });
        ui.horizontal_wrapped(|ui| {
            for (label, zoom) in [
                (tr(Message::ZoomOut), -*speed),
                (tr(Message::ZoomIn), *speed),
            ] {
                let response = ui.add(egui::Button::new(label).sense(Sense::click_and_drag()));
                self.ptz_hold(
                    &response,
                    VideoCommand::PtzMove {
                        id,
                        pan: 0.,
                        tilt: 0.,
                        zoom,
                    },
                    id,
                );
            }
            for (label, mode) in [
                (
                    tr(Message::PanelPtzFocusNear),
                    PtzFocusCommand::Near(*speed),
                ),
                (tr(Message::PanelPtzFocusFar), PtzFocusCommand::Far(*speed)),
            ] {
                let response = ui.add(egui::Button::new(label).sense(Sense::click_and_drag()));
                self.ptz_hold(&response, VideoCommand::PtzFocus { id, mode }, id);
            }
            if ui.button(tr(Message::PanelPtzFocusAuto)).clicked() {
                self.video(VideoCommand::PtzFocus {
                    id,
                    mode: PtzFocusCommand::Auto,
                });
            }
            if ui.button(tr(Message::PtzHome)).clicked() {
                self.video(VideoCommand::PtzHome { id });
            }
        });
    }

    fn ptz_hold(&mut self, response: &Response, command: VideoCommand, id: InputId) {
        let release = if matches!(command, VideoCommand::PtzFocus { .. }) {
            PtzRelease::Focus
        } else {
            PtzRelease::Move
        };
        if self.ptz_held.is_none()
            && (response.is_pointer_button_down_on()
                || response.drag_started_by(PointerButton::Primary)
                || response.clicked_by(PointerButton::Primary))
            && self.video(command)
        {
            self.ptz_held = Some(PtzHoldState {
                id,
                release,
                started_at: Instant::now(),
                pointer_released: false,
            });
        }
    }

    fn ptz_presets(&mut self, ui: &mut Ui, draft: &mut PtzDraft, config: Option<&PtzConfig>) {
        ui.separator();
        ui.checkbox(&mut draft.save, tr(Message::PanelPtzSaveMode));
        let id = draft.id;
        egui::Grid::new("ptz presets").show(ui, |ui| {
            for slot in 1..=MAX_PTZ_PRESETS {
                let preset = config
                    .and_then(|config| config.presets.iter().find(|preset| preset.slot == slot));
                let response = ui.add_sized(
                    [46., 27.],
                    egui::Button::new(format!("{slot}")).selected(preset.is_some()),
                );
                let response = if let Some(preset) = preset {
                    response.on_hover_text(&preset.name)
                } else {
                    response
                };
                if response.clicked() {
                    if draft.save {
                        self.video(VideoCommand::PtzSavePreset {
                            id,
                            slot,
                            name: None,
                        });
                    } else if preset.is_some() {
                        self.video(VideoCommand::PtzRecallPreset { id, slot });
                    }
                }
                if let Some(preset) = preset {
                    response.context_menu(|ui| {
                        if ui.button(tr(Message::PanelPtzEditPreset)).clicked() {
                            draft.rename = Some((slot, preset.name.clone()));
                            ui.close();
                        }
                    });
                }
                if slot % 4 == 0 {
                    ui.end_row();
                }
            }
        });
        if let Some((slot, name)) = &mut draft.rename {
            let slot = *slot;
            ui.horizontal_wrapped(|ui| {
                ui.label(tr_format(
                    Message::PanelPtzPresetName,
                    &[("slot", &slot.to_string())],
                ));
                ui.add(egui::TextEdit::singleline(name).id_salt(("ptz preset name", slot)));
            });
            let (apply, delete) = ui
                .horizontal_wrapped(|ui| {
                    (
                        ui.button(tr(Message::PanelPtzApplyName)).clicked(),
                        ui.button(tr(Message::PanelPtzDeletePreset)).clicked(),
                    )
                })
                .inner;
            if delete && self.core(CoreCommand::PtzRemovePreset { id, slot })
                || apply
                    && self.core(CoreCommand::PtzSavePreset {
                        id,
                        slot,
                        name: Some(name.clone()),
                        remote_token: None,
                        pan: None,
                        tilt: None,
                        zoom: None,
                        recall_speed: None,
                    })
            {
                draft.rename = None;
            }
        }
    }

    fn ptz_setup(&mut self, ui: &mut Ui, draft: &mut PtzDraft, saved: Option<&PtzConfig>) {
        let config = &mut draft.config;
        ui.checkbox(&mut config.enabled, tr(Message::PanelEnabled));
        egui::ComboBox::new("ptz protocol", tr(Message::PanelProtocol))
            .selected_text(protocol_name(config.protocol))
            .show_ui(ui, |ui| {
                for protocol in [
                    PtzProtocol::ViscaOverIpUdp,
                    PtzProtocol::ViscaOverIpTcp,
                    PtzProtocol::ViscaRawUdp,
                    PtzProtocol::Onvif,
                    PtzProtocol::Virtual,
                ] {
                    if ui
                        .selectable_value(&mut config.protocol, protocol, protocol_name(protocol))
                        .changed()
                    {
                        config.port = match protocol {
                            PtzProtocol::Onvif => openmix_core::DEFAULT_ONVIF_PORT,
                            PtzProtocol::ViscaOverIpTcp => openmix_core::DEFAULT_VISCA_TCP_PORT,
                            _ => openmix_core::DEFAULT_VISCA_UDP_PORT,
                        };
                    }
                }
            });
        panel_text(ui, Message::PanelPtzHost, &mut config.host);
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::PanelPtzPort));
            ui.add(egui::DragValue::new(&mut config.port).range(1..=u16::MAX));
            ui.label(tr(Message::PanelPtzCameraAddress));
            ui.add(egui::DragValue::new(&mut config.camera_address).range(1..=7));
        });
        panel_text(ui, Message::User, &mut config.username);
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::Password));
            ui.add(
                egui::TextEdit::singleline(&mut config.password)
                    .id_salt("ptz password")
                    .password(true),
            );
        });
        ui.checkbox(&mut config.invert_pan, tr(Message::PanelPtzInvertPan));
        ui.checkbox(&mut config.invert_tilt, tr(Message::PanelPtzInvertTilt));
        if ui.button(tr(Message::PanelPtzApplyConfig)).clicked() {
            config.presets = saved.map_or_else(Vec::new, |saved| saved.presets.clone());
            config.default_speed = draft.speed;
            match config.validate() {
                Ok(()) => {
                    self.core(CoreCommand::SetInputPtzConfig {
                        id: draft.id,
                        config: Some(config.clone()),
                    });
                }
                Err(error) => {
                    let message = match &error {
                        CoreError::InvalidParameter { field: "host", .. } => {
                            Message::PanelPtzInvalidHost
                        }
                        _ => Message::PanelPtzInvalidConfig,
                    };
                    self.notice(crate::backend::UiNotice::FileIoError(tr_format(
                        message,
                        &[("details", &error.to_string())],
                    )));
                }
            }
        }
        if ui.button(tr(Message::PanelPtzDiscoverLan)).clicked() {
            draft.show_discovery = self.video(VideoCommand::DiscoverPtzCameras);
        }
        if draft.show_discovery {
            let cameras = self.backend.discovered_ptz_cameras();
            if cameras.is_empty() {
                ui.label(tr(Message::PanelPtzNoDiscoveredCameras));
            }
            for camera in cameras {
                if ui
                    .button(format!("{} [{}:{}]", camera.name, camera.host, camera.port))
                    .clicked()
                {
                    config.protocol = camera.protocol;
                    config.host = camera.host;
                    config.port = camera.port;
                }
            }
        }
    }
}

fn protocol_name(protocol: PtzProtocol) -> &'static str {
    match protocol {
        PtzProtocol::ViscaOverIpUdp => "VISCA UDP",
        PtzProtocol::ViscaOverIpTcp => "VISCA TCP",
        PtzProtocol::ViscaRawUdp => "VISCA Raw",
        PtzProtocol::Onvif => "ONVIF",
        PtzProtocol::Virtual => tr(Message::PanelPtzVirtual),
    }
}
