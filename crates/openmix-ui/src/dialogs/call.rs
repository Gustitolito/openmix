use std::time::Duration;

use egui::{Button, Sense, TextEdit, Ui, vec2};
use openmix_core::{
    AudioBusId, CallConnectionState, CallReturnAudio, CallRuntimeStatus, CallSourceConfig,
    CallVideoPreset, CoreCommand, InputId, InputSourceConfig, MixId, OutputRoutingSource,
    StudioSnapshot,
};
use openmix_i18n::Message;
use openmix_video::{CallServerConfig, VideoCommand};

use super::add::{combo, text};
use super::output::mix_name;
use crate::{
    app::StudioApp,
    backend::ActiveModal,
    i18n::{format as translate, tr},
    palette::{BORDER_FOCUS, METER_GREEN, STATUS_WARN, TALLY_PROGRAM, TEXT_MUTED, mono},
};

impl StudioApp {
    pub(crate) fn call_card(
        &mut self,
        ui: &mut Ui,
        id: InputId,
        config: &CallSourceConfig,
        status: Option<&CallRuntimeStatus>,
    ) {
        let idle = CallRuntimeStatus::default();
        let status = status.unwrap_or(&idle);
        call_status(ui, status);
        ui.horizontal_wrapped(|ui| {
            self.copy_call_link(ui, id, status.join_url.as_ref());
            if ui.button(tr(Message::DlgCall)).clicked() {
                self.call_server_draft = self.call_server.clone();
                if self.call_server_draft.server_url.is_empty() {
                    self.call_server_draft
                        .server_url
                        .clone_from(&config.server_url);
                }
                self.call_cue.clear();
                self.state.open_modal = Some(ActiveModal::CallManager { input_id: id });
            }
        });
    }

    pub(super) fn call_manager(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, id: InputId) {
        let Some(input) = snapshot.input_by_id(id) else {
            self.state.open_modal = None;
            return;
        };
        let InputSourceConfig::Call(config) = &input.source else {
            self.state.open_modal = None;
            return;
        };
        let idle = CallRuntimeStatus::default();
        let status = snapshot.calls.get(&id).unwrap_or(&idle);
        ui.heading(&input.title);
        call_status(ui, status);
        ui.horizontal_wrapped(|ui| {
            self.copy_call_link(ui, id, status.join_url.as_ref());
            if ui
                .add_enabled(
                    status.join_url.is_some(),
                    Button::new(tr(Message::DlgRotateLink)),
                )
                .clicked()
            {
                self.video(VideoCommand::RotateCallInvite { id });
            }
            if ui
                .add_enabled(
                    status.guest_display_name.is_some(),
                    Button::new(tr(Message::DlgKickGuest)),
                )
                .clicked()
            {
                self.video(VideoCommand::KickCallGuest { id });
            }
        });
        text(ui, tr(Message::DlgDirectorCue), &mut self.call_cue);
        let can_send = status.guest_display_name.is_some()
            && !self.call_cue.trim().is_empty()
            && self.call_cue.chars().count() <= 240;
        if ui
            .add_enabled(can_send, Button::new(tr(Message::DlgSendCue)))
            .clicked()
            && self.video(VideoCommand::SendCallCue {
                id,
                text: self.call_cue.clone(),
            })
        {
            self.call_cue.clear();
        }

        ui.separator();
        let mut updated = config.clone();
        return_fields(ui, &mut updated);
        if updated.return_video != config.return_video {
            self.core(CoreCommand::SetCallReturnVideo {
                id,
                source: updated.return_video,
            });
        }
        if updated.return_audio != config.return_audio {
            self.core(CoreCommand::SetCallReturnAudio {
                id,
                audio: updated.return_audio,
            });
        }
        if updated.return_video_preset != config.return_video_preset {
            self.core(CoreCommand::SetCallVideoPreset {
                id,
                preset: updated.return_video_preset,
            });
        }
        if updated.relay_only != config.relay_only {
            self.core(CoreCommand::SetCallRelayOnly {
                id,
                relay_only: updated.relay_only,
            });
        }

        ui.separator();
        let draft = &mut self.call_server_draft;
        text(ui, tr(Message::DlgCallServerUrl), &mut draft.server_url);
        draft.server_url.trim().clone_into(&mut updated.server_url);
        let update = ui
            .horizontal_wrapped(|ui| {
                host_key_field(ui, &mut draft.host_api_key);
                let valid = updated.validate().is_ok() && !draft.host_api_key.trim().is_empty();
                ui.add_enabled(valid, Button::new(tr(Message::DlgUpdateCallServer)))
                    .clicked()
            })
            .inner;
        if update {
            self.update_call_server();
        }
    }

    pub(super) fn update_call_server(&mut self) -> bool {
        let config = CallServerConfig {
            server_url: self
                .call_server_draft
                .server_url
                .trim()
                .trim_end_matches('/')
                .to_owned(),
            host_api_key: self.call_server_draft.host_api_key.clone(),
        };
        if !self.video(VideoCommand::UpdateCallServerConfig {
            config: config.clone(),
        }) {
            return false;
        }
        self.call_server = config;
        true
    }

    fn copy_call_link(&mut self, ui: &mut Ui, id: InputId, url: Option<&String>) {
        let time = ui.input(|input| input.time);
        let remaining = self
            .call_copied
            .filter(|(last, _)| *last == id)
            .map_or(0.0, |(_, until)| until - time);
        let label = if remaining > 0.0 {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(remaining));
            tr(Message::DlgCopied)
        } else {
            tr(Message::DlgCopyLink)
        };
        if ui.add_enabled(url.is_some(), Button::new(label)).clicked()
            && let Some(url) = url
        {
            ui.ctx().copy_text(url.clone());
            self.call_copied = Some((id, time + 2.0));
            ui.ctx().request_repaint();
        }
    }
}

fn call_status(ui: &mut Ui, status: &CallRuntimeStatus) {
    let (label, color) = match &status.state {
        CallConnectionState::Idle => (tr(Message::DlgStatusIdle), TEXT_MUTED),
        CallConnectionState::ConnectingSignaling => (tr(Message::DlgCallSignalling), BORDER_FOCUS),
        CallConnectionState::WaitingForGuest => (tr(Message::DlgCallWaiting), BORDER_FOCUS),
        CallConnectionState::Negotiating => (tr(Message::DlgCallNegotiating), STATUS_WARN),
        CallConnectionState::Connected => (tr(Message::Live), METER_GREEN),
        CallConnectionState::Reconnecting { .. } => (tr(Message::DlgCallReconnect), STATUS_WARN),
        CallConnectionState::Error(_) => (tr(Message::DlgStatusError), TALLY_PROGRAM),
    };
    ui.horizontal_wrapped(|ui| {
        let (dot, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.0, color);
        ui.label(mono(label).strong());
    });
    if let Some(name) = &status.guest_display_name {
        ui.add(egui::Label::new(name).truncate())
            .on_hover_text(name);
    }
    let mut telemetry = Vec::new();
    if let Some(rtt) = status.rtt_ms {
        telemetry.push(translate(
            Message::DlgCallRtt,
            &[("rtt", &format!("{rtt:.0}"))],
        ));
    }
    if let Some(loss) = status.packet_loss_pct {
        telemetry.push(translate(
            Message::DlgCallLoss,
            &[("loss", &format!("{loss:.1}"))],
        ));
    }
    if let Some(bitrate) = status.rx_bitrate_kbps {
        telemetry.push(translate(
            Message::DlgCallBitrate,
            &[("bitrate", &format!("{:.1}", f64::from(bitrate) / 1000.0))],
        ));
    }
    if !telemetry.is_empty() {
        ui.label(mono(telemetry.join(" | ")));
    }
    if status.guest_audio_muted || status.guest_video_muted {
        ui.horizontal_wrapped(|ui| {
            if status.guest_audio_muted {
                ui.label(tr(Message::DlgMicOff));
            }
            if status.guest_video_muted {
                ui.label(tr(Message::DlgCamOff));
            }
        });
    }
}

pub(super) fn server_fields(ui: &mut Ui, config: &mut CallServerConfig) {
    text(ui, tr(Message::DlgCallServerUrl), &mut config.server_url);
    ui.horizontal_wrapped(|ui| host_key_field(ui, &mut config.host_api_key));
}

fn host_key_field(ui: &mut Ui, key: &mut String) {
    let label = ui.label(tr(Message::DlgHostApiKey));
    ui.add(
        TextEdit::singleline(key)
            .password(true)
            .desired_width(180.0),
    )
    .labelled_by(label.id);
}

pub(super) fn return_fields(ui: &mut Ui, call: &mut CallSourceConfig) {
    use OutputRoutingSource::{Mix, Preview, Program};
    let routes = [
        Program,
        Preview,
        Mix(MixId::Mix2),
        Mix(MixId::Mix3),
        Mix(MixId::Mix4),
    ];
    combo(Message::DlgReturnVideo)
        .selected_text(video_label(call.return_video))
        .show_ui(ui, |ui| {
            for route in routes {
                ui.selectable_value(&mut call.return_video, route, video_label(route));
            }
        });
    combo(Message::DlgReturnAudio)
        .selected_text(audio_label(call.return_audio))
        .show_ui(ui, |ui| {
            for audio in AudioBusId::ALL
                .map(|bus| CallReturnAudio::MixMinus { bus })
                .into_iter()
                .chain(AudioBusId::ALL.map(|bus| CallReturnAudio::Bus { bus }))
                .chain([CallReturnAudio::Muted])
            {
                ui.selectable_value(&mut call.return_audio, audio, audio_label(audio));
            }
        });
    combo(Message::DlgReturnQuality)
        .selected_text(quality_label(call.return_video_preset))
        .show_ui(ui, |ui| {
            for preset in [
                CallVideoPreset::Low360p30,
                CallVideoPreset::Standard540p30,
                CallVideoPreset::High720p30,
            ] {
                ui.selectable_value(&mut call.return_video_preset, preset, quality_label(preset));
            }
        });
    ui.checkbox(&mut call.relay_only, tr(Message::DlgForceTurnRelay));
}

fn video_label(route: OutputRoutingSource) -> String {
    match route {
        OutputRoutingSource::Program | OutputRoutingSource::Mix(MixId::Main) => {
            tr(Message::Program)
        }
        OutputRoutingSource::Preview => tr(Message::Preview),
        OutputRoutingSource::Mix(mix) => return mix_name(mix),
        OutputRoutingSource::VerticalProgram => tr(Message::VerticalProgram),
        OutputRoutingSource::Multiview => tr(Message::DlgMultiview),
        OutputRoutingSource::Input(_) => tr(Message::DlgInput),
    }
    .to_owned()
}

fn audio_label(audio: CallReturnAudio) -> String {
    match audio {
        CallReturnAudio::MixMinus {
            bus: AudioBusId::Master,
        } => tr(Message::DlgCallMixMinusMaster).to_owned(),
        CallReturnAudio::Bus {
            bus: AudioBusId::Master,
        } => tr(Message::DlgCallMasterBus).to_owned(),
        CallReturnAudio::MixMinus { bus } => {
            translate(Message::DlgCallMixMinusBus, &[("bus", bus.wire_token())])
        }
        CallReturnAudio::Bus { bus } => {
            translate(Message::DlgCallBus, &[("bus", bus.wire_token())])
        }
        CallReturnAudio::Muted => tr(Message::DlgMuted).to_owned(),
    }
}

const fn quality_label(preset: CallVideoPreset) -> &'static str {
    match preset {
        CallVideoPreset::Low360p30 => "360p @ 30",
        CallVideoPreset::Standard540p30 => "540p @ 30",
        CallVideoPreset::High720p30 => "720p @ 30",
    }
}
