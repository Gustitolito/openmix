use std::time::Instant;

use egui::{PointerButton, Response, Sense, Ui};
use openmix_core::{
    CoreCommand, InputId, InputKind, InputRecord, MAX_PTZ_PRESETS, PtzConfig, PtzProtocol,
    StudioSnapshot,
};
use openmix_video::{PtzFocusCommand, VideoCommand};

use super::{input_name, text};
use crate::app::StudioApp;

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
        egui::ComboBox::from_label("Camera")
            .selected_text(input_name(snapshot, input))
            .show_ui(ui, |ui| {
                for record in snapshot.inputs.iter().filter(|record| can_control(record)) {
                    ui.selectable_value(
                        &mut input,
                        Some(record.id),
                        input_name(snapshot, Some(record.id)),
                    );
                }
            });
        let Some(record) = input.and_then(|id| snapshot.input_by_id(id)) else {
            ui.label("No camera inputs");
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
            format!("Error: {}", error.escape_default())
        } else if status.moving {
            "Moving".into()
        } else if status.connected {
            "Connected".into()
        } else {
            "Standby".into()
        };
        let preset = status
            .active_preset
            .map_or_else(String::new, |slot| format!(" | Preset: {slot}"));
        ui.label(format!(
            "Status: {connection} | Pan: {:+.2} | Tilt: {:+.2} | Zoom: {:.2}{preset}",
            status.pan, status.tilt, status.zoom
        ));
        ui.add_enabled_ui(saved.is_some_and(|config| config.enabled), |ui| {
            self.ptz_movement(ui, id, &mut draft.speed);
            self.ptz_presets(ui, &mut draft, saved);
        });
        ui.collapsing("Setup", |ui| self.ptz_setup(ui, &mut draft, saved));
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

    fn ptz_movement(&mut self, ui: &mut Ui, id: InputId, speed: &mut f32) {
        ui.add(egui::Slider::new(speed, 0.10..=1.0).text("Speed"));
        egui::Grid::new("ptz directions").show(ui, |ui| {
            for row in [
                [("UL", -1., 1.), ("UP", 0., 1.), ("UR", 1., 1.)],
                [("L", -1., 0.), ("STOP", 0., 0.), ("R", 1., 0.)],
                [("DL", -1., -1.), ("DN", 0., -1.), ("DR", 1., -1.)],
            ] {
                for (label, pan, tilt) in row {
                    let button = egui::Button::new(label);
                    if label == "STOP" {
                        if ui.add_sized([52., 32.], button).clicked() {
                            self.video(VideoCommand::PtzStop { id });
                        }
                    } else {
                        let response =
                            ui.add_sized([52., 32.], button.sense(Sense::click_and_drag()));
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
            for (label, zoom) in [("Zoom -", -*speed), ("Zoom +", *speed)] {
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
                ("Near", PtzFocusCommand::Near(*speed)),
                ("Far", PtzFocusCommand::Far(*speed)),
            ] {
                let response = ui.add(egui::Button::new(label).sense(Sense::click_and_drag()));
                self.ptz_hold(&response, VideoCommand::PtzFocus { id, mode }, id);
            }
            if ui.button("Focus Auto").clicked() {
                self.video(VideoCommand::PtzFocus {
                    id,
                    mode: PtzFocusCommand::Auto,
                });
            }
            if ui.button("Home").clicked() {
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
        ui.checkbox(&mut draft.save, "Save mode");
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
                        if ui.button("Edit Preset").clicked() {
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
            let label = format!("Preset {slot} name");
            text(ui, &label, name);
            let (apply, delete) = ui
                .horizontal(|ui| {
                    (
                        ui.button("Apply Name").clicked(),
                        ui.button("Delete Preset").clicked(),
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
        ui.checkbox(&mut config.enabled, "Enabled");
        egui::ComboBox::from_label("Protocol")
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
        text(ui, "Host", &mut config.host);
        ui.horizontal(|ui| {
            ui.label("Port");
            ui.add(egui::DragValue::new(&mut config.port).range(1..=u16::MAX));
            ui.label("Camera Addr");
            ui.add(egui::DragValue::new(&mut config.camera_address).range(1..=7));
        });
        text(ui, "Username", &mut config.username);
        ui.horizontal(|ui| {
            ui.label("Password");
            ui.add(egui::TextEdit::singleline(&mut config.password).password(true));
        });
        ui.checkbox(&mut config.invert_pan, "Invert Pan");
        ui.checkbox(&mut config.invert_tilt, "Invert Tilt");
        if ui.button("Apply PTZ Config").clicked() {
            config.presets = saved.map_or_else(Vec::new, |saved| saved.presets.clone());
            config.default_speed = draft.speed;
            match config.validate() {
                Ok(()) => {
                    self.core(CoreCommand::SetInputPtzConfig {
                        id: draft.id,
                        config: Some(config.clone()),
                    });
                }
                Err(error) => self.notice(crate::backend::UiNotice::FileIoError(error.to_string())),
            }
        }
        if ui.button("Discover LAN").clicked() {
            draft.show_discovery = self.video(VideoCommand::DiscoverPtzCameras);
        }
        if draft.show_discovery {
            let cameras = self.backend.discovered_ptz_cameras();
            if cameras.is_empty() {
                ui.label("No discovered ONVIF cameras");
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
        PtzProtocol::Virtual => "Virtual",
    }
}
