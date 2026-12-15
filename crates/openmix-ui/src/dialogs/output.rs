use std::path::PathBuf;

use egui::Ui;
use openmix_core::{
    AudioBusId, CoreCommand, InputRecord, MixId, OutputRoutingSource, StreamProtocol, StreamStatus,
    StudioSnapshot,
};
use openmix_i18n::Message;
use openmix_video::{
    EncoderPreference, ExternalOutputBackendKind, OutputSinkConfig, PixelFormat, RateControlMode,
    RecordingContainer, StreamEgressProtocol, VideoCodec, VideoCommand, VideoEncodeSettings,
};

use super::add::{choose, combo, protocol_name, text};
use crate::app::StudioApp;
use crate::backend::{ActiveModal, FileDialogKind, OutputSettingsTab};
use crate::i18n::{format as translate, tr};
use crate::palette::mono;

const CONTAINERS: [RecordingContainer; 3] = [
    RecordingContainer::FragmentedMp4,
    RecordingContainer::Mkv,
    RecordingContainer::Mov,
];

impl StudioApp {
    pub(super) fn output_settings(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        mut tab: OutputSettingsTab,
    ) {
        ui.horizontal_wrapped(|ui| {
            for (value, label) in [
                (OutputSettingsTab::Streaming, tr(Message::Stream)),
                (OutputSettingsTab::Recording, tr(Message::Record)),
                (OutputSettingsTab::IsoRecord, tr(Message::DlgIsoRecord)),
                (
                    OutputSettingsTab::ExternalFullscreen,
                    tr(Message::DlgExternalFullscreen),
                ),
                (OutputSettingsTab::Plugins, tr(Message::DlgPlugins)),
            ] {
                ui.selectable_value(&mut tab, value, label);
            }
        });
        self.state.open_modal = Some(ActiveModal::OutputSettings(tab));
        ui.separator();
        if tab == OutputSettingsTab::Plugins {
            self.plugin_settings(ui);
            return;
        }
        let mut config = self
            .output
            .take()
            .unwrap_or_else(|| self.output_settings_config(snapshot));
        match tab {
            OutputSettingsTab::Streaming => self.streaming(ui, snapshot, &mut config),
            OutputSettingsTab::Recording => self.recording(ui, snapshot, &mut config),
            OutputSettingsTab::IsoRecord => self.iso(ui, snapshot, &mut config),
            OutputSettingsTab::ExternalFullscreen => self.external(ui, snapshot, &mut config),
            OutputSettingsTab::Plugins => unreachable!("plugins have separate settings"),
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr(Message::DlgApplyOutputSettings)).clicked()
                && self.apply_output_settings(&config)
            {
                self.state.open_modal = None;
            }
            if ui.button(tr(Message::DlgReload)).clicked() {
                config = self.output_settings_config(snapshot);
            }
        });
        self.output = Some(config);
    }

    fn output_settings_config(&self, snapshot: &StudioSnapshot) -> OutputSinkConfig {
        let mut config = self.backend.output_config().unwrap_or_default();
        if config.external.backend == ExternalOutputBackendKind::VirtualCamera {
            config.external.video_source = snapshot.outputs.external.source;
            config
                .external
                .device_or_target_name
                .clone_from(&snapshot.outputs.external.virtual_camera_name);
        }
        config
    }

    fn apply_output_settings(&mut self, config: &OutputSinkConfig) -> bool {
        if config.external.backend == ExternalOutputBackendKind::VirtualCamera
            && !valid_camera_name(&config.external.device_or_target_name)
        {
            self.notice(crate::backend::UiNotice::FileIoError(
                tr(Message::DlgInvalidCameraName).into(),
            ));
            return false;
        }
        self.video(VideoCommand::UpdateOutputConfig {
            config: config.clone(),
        }) && (config.external.backend != ExternalOutputBackendKind::VirtualCamera
            || self.apply_camera_route(&config.external))
    }

    fn apply_camera_route(&mut self, external: &openmix_video::ExternalOutputConfig) -> bool {
        self.core(CoreCommand::SetExternalOutputSource {
            source: external.video_source,
        }) && self.core(CoreCommand::SetVirtualCameraName {
            name: external.device_or_target_name.clone(),
        })
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Keep the immediate-mode controls in the same order as the visible form"
    )]
    fn streaming(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        for channel in &snapshot.outputs.streaming.channels {
            let Some(index) = channel.channel.checked_sub(1).map(usize::from) else {
                continue;
            };
            let Some(profile) = config.streams.get_mut(index) else {
                continue;
            };
            ui.push_id(channel.channel, |ui| {
                let title = translate(
                    Message::DlgStreamChannelStatus,
                    &[
                        ("channel", &channel.channel.to_string()),
                        ("status", &stream_status_name(&channel.status)),
                    ],
                );
                egui::CollapsingHeader::new(title)
                    .id_salt("stream settings")
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut profile.enabled, tr(Message::DlgEnabled));
                            let active = channel.status.is_active();
                            if ui
                                .button(if active {
                                    tr(Message::PtzStop)
                                } else {
                                    tr(Message::DlgStart)
                                })
                                .clicked()
                            {
                                if !active {
                                    let mut config = self.output_config_for_start();
                                    let Some(current) = config.streams.get_mut(index) else {
                                        return;
                                    };
                                    current.clone_from(profile);
                                    if !self.video(VideoCommand::UpdateOutputConfig { config }) {
                                        return;
                                    }
                                }
                                self.core(CoreCommand::SetStreaming {
                                    channel: Some(channel.channel),
                                    active: !active,
                                });
                            }
                        });
                        text(ui, tr(Message::DlgName), &mut profile.label);
                        choose(
                            ui,
                            Message::DlgProtocol,
                            &mut profile.protocol,
                            &[
                                StreamEgressProtocol::Rtmp,
                                StreamEgressProtocol::Rtmps,
                                StreamEgressProtocol::SrtCaller,
                                StreamEgressProtocol::SrtListener,
                                StreamEgressProtocol::SrtRendezvous,
                            ],
                            stream_protocol_name,
                        );
                        text(ui, tr(Message::DlgUrl), &mut profile.url);
                        ui.horizontal_wrapped(|ui| {
                            let label = ui.label(tr(Message::DlgStreamKey));
                            ui.add(
                                egui::TextEdit::singleline(&mut profile.stream_key).password(true),
                            )
                            .labelled_by(label.id);
                        });
                        if matches!(
                            profile.protocol,
                            StreamEgressProtocol::SrtCaller
                                | StreamEgressProtocol::SrtListener
                                | StreamEgressProtocol::SrtRendezvous
                        ) {
                            ui.add(
                                egui::DragValue::new(&mut profile.srt_latency_ms)
                                    .range(20..=8000)
                                    .prefix(tr(Message::DlgSrtLatencyPrefix))
                                    .suffix(" ms"),
                            );
                            let mut passphrase = profile.srt_passphrase.clone().unwrap_or_default();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut passphrase)
                                        .password(true)
                                        .hint_text(tr(Message::DlgSrtPassphrase)),
                                )
                                .changed()
                            {
                                profile.srt_passphrase =
                                    (!passphrase.is_empty()).then_some(passphrase);
                            }
                        }
                        encode_fields(ui, &mut profile.video);
                        choose(
                            ui,
                            Message::DlgAudioBus,
                            &mut profile.audio_bus,
                            &AudioBusId::ALL,
                            audio_bus_name,
                        );
                        route_choice(
                            ui,
                            tr(Message::DlgVideoSource),
                            snapshot,
                            &mut profile.video_source,
                        );
                        if let Some(stats) = self.backend.output_stats(channel.channel) {
                            let rtt = stats.rtt_ms.map_or_else(
                                || "-".to_owned(),
                                |rtt| {
                                    translate(
                                        Message::DlgStreamRttMs,
                                        &[("rtt", &format!("{rtt:.1}"))],
                                    )
                                },
                            );
                            let dropped = stats
                                .frames_dropped_network
                                .saturating_add(stats.frames_dropped_encode);
                            ui.label(mono(translate(
                                Message::DlgStreamStats,
                                &[("rtt", &rtt), ("dropped", &dropped.to_string())],
                            )));
                        }
                    });
            });
        }
    }

    fn output_config_for_start(&self) -> OutputSinkConfig {
        self.backend.output_config().unwrap_or_default()
    }

    fn recording(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        let recording = &mut config.recording;
        if directory(ui, &mut recording.directory) {
            self.request_dialog(FileDialogKind::SelectRecordDirectory);
        }
        text(
            ui,
            tr(Message::DlgFilenameTemplate),
            &mut recording.filename_template,
        );
        choose(
            ui,
            Message::DlgContainer,
            &mut recording.container,
            &CONTAINERS,
            container_name,
        );
        encode_fields(ui, &mut recording.video);
        choose(
            ui,
            Message::DlgAudioBus,
            &mut recording.primary_audio_bus,
            &AudioBusId::ALL,
            audio_bus_name,
        );
        route_choice(
            ui,
            tr(Message::DlgVideoSource),
            snapshot,
            &mut recording.video_source,
        );
        if let Some(bytes) = self.backend.free_record_bytes() {
            ui.label(mono(translate(
                Message::DlgFreeRecordingSpace,
                &[("space", &(bytes / (1024 * 1024)).to_string())],
            )));
        }
    }

    fn iso(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        let iso = &mut config.iso_recorder;
        if directory(ui, &mut iso.directory) {
            self.request_dialog(FileDialogKind::SelectIsoDirectory);
        }
        choose(
            ui,
            Message::DlgContainer,
            &mut iso.container,
            &CONTAINERS,
            container_name,
        );
        ui.checkbox(
            &mut iso.prefer_stream_copy,
            tr(Message::DlgPreferStreamCopy),
        );
        ui.checkbox(
            &mut iso.include_input_audio,
            tr(Message::DlgRecordInputAudio),
        );
        ui.checkbox(
            &mut iso.include_master_audio_track,
            tr(Message::DlgRecordMasterReference),
        );
        encode_fields(ui, &mut iso.video);
        ui.separator();
        let mut inputs = snapshot.outputs.iso_recorder.selected_inputs.clone();
        let mut changed = false;
        for input in &snapshot.inputs {
            let mut selected = inputs.contains(&input.id);
            if ui
                .checkbox(
                    &mut selected,
                    translate(
                        Message::DlgInputSlotTitle,
                        &[
                            ("slot", &input.slot.get().to_string()),
                            ("title", &input.title),
                        ],
                    ),
                )
                .changed()
            {
                if selected {
                    inputs.push(input.id);
                } else {
                    inputs.retain(|id| *id != input.id);
                }
                changed = true;
            }
        }
        if changed {
            self.core(CoreCommand::SetIsoRecorderInputs { inputs });
        }
    }

    fn virtual_camera_panel(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        external: &mut openmix_video::ExternalOutputConfig,
    ) {
        ui.heading(tr(Message::DlgVirtualCamera));
        let enabled = self.backend.output_config().is_none_or(|current| {
            current.external.backend == ExternalOutputBackendKind::VirtualCamera
        });
        let state = &snapshot.outputs.external;
        let active = enabled && state.active;
        if active {
            let backend = if state.active_backend.is_empty() {
                tr(Message::DlgStarting)
            } else if cfg!(windows) {
                "windows-shm-dshow"
            } else {
                "linux-shm-v4l2"
            };
            ui.label(translate(
                Message::DlgVirtualCameraStatus,
                &[
                    ("frames", &state.frames_sent.to_string()),
                    ("backend", backend),
                ],
            ));
            if let Some(error) = &state.last_error {
                ui.label(translate(
                    Message::DlgVirtualCameraError,
                    &[("detail", error)],
                ));
            }
        } else {
            ui.label(tr(Message::DlgStatusStopped));
        }
        route_choice(
            ui,
            tr(Message::DlgSourceRoute),
            snapshot,
            &mut external.video_source,
        );
        text(
            ui,
            tr(Message::DlgFriendlyName),
            &mut external.device_or_target_name,
        );
        combo(Message::DlgCameraPixelFormat)
            .selected_text(camera_pixel_label(external.pixel_format))
            .show_ui(ui, |ui| {
                for format in [PixelFormat::Nv12, PixelFormat::Yuy2, PixelFormat::Bgra8] {
                    ui.selectable_value(
                        &mut external.pixel_format,
                        format,
                        camera_pixel_label(format),
                    );
                }
            });
        if active {
            if ui.button(tr(Message::DlgStopVirtualCamera)).clicked() {
                self.core(CoreCommand::SetExternalOutput { active: false });
            }
        } else if ui
            .add_enabled(
                valid_camera_name(&external.device_or_target_name),
                egui::Button::new(tr(Message::DlgStartVirtualCamera)),
            )
            .clicked()
            && self.video(VideoCommand::UpdateExternalOutputConfig {
                config: external.clone(),
            })
            && self.apply_camera_route(external)
        {
            self.core(CoreCommand::SetExternalOutput { active: true });
        }
        #[cfg(windows)]
        self.virtual_camera_driver(ui);
        ui.monospace("/api/v1/outputs/virtual-camera/stream.mjpeg");
    }

    #[cfg(windows)]
    fn virtual_camera_driver(&mut self, ui: &mut Ui) {
        let registered = self.backend.virtual_camera_registered();
        ui.horizontal_wrapped(|ui| {
            ui.label(if registered {
                tr(Message::DlgDriverRegistered)
            } else {
                tr(Message::DlgDriverNotRegistered)
            });
            if ui
                .button(if registered {
                    tr(Message::DlgUnregisterDriver)
                } else {
                    tr(Message::DlgRegisterDirectShowDriver)
                })
                .clicked()
            {
                let result = if registered {
                    self.backend.unregister_virtual_camera()
                } else {
                    self.backend.register_virtual_camera()
                };
                if let Err(error) = result {
                    self.notice(crate::backend::UiNotice::FileIoError(translate(
                        Message::DlgVirtualCameraDriverError,
                        &[("detail", &error)],
                    )));
                }
            }
        });
    }

    fn external(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        let external = &mut config.external;
        choose(
            ui,
            Message::DlgExternalSink,
            &mut external.backend,
            &[
                ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Ndi),
                ExternalOutputBackendKind::VirtualCamera,
                ExternalOutputBackendKind::HardwareSdiPlugin,
                ExternalOutputBackendKind::NullMemorySink,
            ],
            external_backend_name,
        );
        if external.backend == ExternalOutputBackendKind::VirtualCamera {
            self.virtual_camera_panel(ui, snapshot, external);
        } else {
            text(
                ui,
                tr(Message::DlgDeviceOrTarget),
                &mut external.device_or_target_name,
            );
            route_choice(
                ui,
                tr(Message::DlgExternalVideoSource),
                snapshot,
                &mut external.video_source,
            );
            choose(
                ui,
                Message::DlgExternalAudioBus,
                &mut external.audio_bus,
                &AudioBusId::ALL,
                audio_bus_name,
            );
            choose(
                ui,
                Message::DlgPixelFormat,
                &mut external.pixel_format,
                &[
                    PixelFormat::Nv12,
                    PixelFormat::Uyvy,
                    PixelFormat::Rgba8,
                    PixelFormat::Bgra8,
                ],
                |format| format!("{format:?}"),
            );
        }
        let fullscreen = &snapshot.outputs.fullscreen;
        for (output_index, active) in [(1, fullscreen.active), (2, fullscreen.output_2_active)] {
            ui.push_id(output_index, |ui| {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.heading(translate(
                        Message::DlgFullscreenDisplay,
                        &[("number", &output_index.to_string())],
                    ));
                    if ui
                        .button(if active {
                            tr(Message::DlgDeactivate)
                        } else {
                            tr(Message::DlgActivate)
                        })
                        .clicked()
                    {
                        self.core(CoreCommand::SetFullscreen {
                            output_index,
                            active: !active,
                        });
                    }
                });
                self.fullscreen_route_controls(ui, snapshot, output_index);
            });
        }
    }
}

fn valid_camera_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control)
}

fn camera_pixel_label(format: PixelFormat) -> &'static str {
    match format {
        PixelFormat::Nv12 => "NV12",
        PixelFormat::Yuy2 => "YUY2",
        PixelFormat::Bgra8 => "BGRA8",
        _ => tr(Message::DlgSelectPixelFormat),
    }
}

fn directory(ui: &mut Ui, directory: &mut PathBuf) -> bool {
    let mut value = directory.to_string_lossy().into_owned();
    if text(ui, tr(Message::DlgDirectory), &mut value) {
        *directory = value.into();
    }
    ui.button(tr(Message::DlgBrowseDirectory)).clicked()
}

fn encode_fields(ui: &mut Ui, video: &mut VideoEncodeSettings) {
    choose(
        ui,
        Message::DlgEncoder,
        &mut video.encoder,
        &[
            EncoderPreference::AutoHw,
            EncoderPreference::Nvenc,
            EncoderPreference::Qsv,
            EncoderPreference::Amf,
            EncoderPreference::Vaapi,
            EncoderPreference::Software,
        ],
        encoder_name,
    );
    choose(
        ui,
        Message::DlgCodec,
        &mut video.codec,
        &[
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Av1,
            VideoCodec::ProRes422,
        ],
        |codec| format!("{codec:?}"),
    );
    ui.add(
        egui::DragValue::new(&mut video.bitrate_kbps)
            .range(200..=250_000)
            .prefix(tr(Message::DlgBitratePrefix))
            .suffix(" kbps"),
    );
    let mut quality = matches!(video.rate_control, RateControlMode::Crf { .. });
    if ui
        .checkbox(&mut quality, tr(Message::DlgConstantQuality))
        .changed()
    {
        video.rate_control = if quality {
            RateControlMode::Crf { crf: 23 }
        } else {
            RateControlMode::Cbr
        };
    }
    if let RateControlMode::Crf { crf } = &mut video.rate_control {
        ui.add(egui::DragValue::new(crf).range(0..=51).prefix("CRF "));
    }
}

pub(crate) fn route_choice(
    ui: &mut Ui,
    label: &str,
    snapshot: &StudioSnapshot,
    source: &mut OutputRoutingSource,
) -> bool {
    let original = *source;
    egui::ComboBox::new(("output route", ui.next_auto_id()), label)
        .selected_text(route_name(snapshot, *source))
        .show_ui(ui, |ui| {
            for route in [
                OutputRoutingSource::Program,
                OutputRoutingSource::Preview,
                OutputRoutingSource::Multiview,
                OutputRoutingSource::Mix(MixId::Mix2),
                OutputRoutingSource::Mix(MixId::Mix3),
                OutputRoutingSource::Mix(MixId::Mix4),
            ] {
                ui.selectable_value(source, route, route_name(snapshot, route));
            }
            for input in &snapshot.inputs {
                ui.selectable_value(
                    source,
                    OutputRoutingSource::Input(input.id),
                    input_route_name(input),
                );
            }
        });
    original != *source
}

pub(crate) fn route_name(snapshot: &StudioSnapshot, source: OutputRoutingSource) -> String {
    match source {
        OutputRoutingSource::Input(id) => snapshot
            .input_by_id(id)
            .map_or_else(|| tr(Message::DlgNone).into(), input_route_name),
        OutputRoutingSource::Mix(mix) => mix_name(mix),
        OutputRoutingSource::Program => tr(Message::Program).to_owned(),
        OutputRoutingSource::Preview => tr(Message::Preview).to_owned(),
        OutputRoutingSource::Multiview => tr(Message::DlgMultiview).to_owned(),
    }
}

fn input_route_name(input: &InputRecord) -> String {
    translate(
        Message::DlgInputRoute,
        &[
            ("slot", &input.slot.get().to_string()),
            ("title", &input.title),
        ],
    )
}

pub(super) fn mix_name(mix: MixId) -> String {
    translate(
        Message::DlgMixNumber,
        &[("number", &(mix.index() + 1).to_string())],
    )
}

fn stream_status_name(status: &StreamStatus) -> String {
    match status {
        StreamStatus::Stopped => tr(Message::DlgStreamStopped).to_owned(),
        StreamStatus::Connecting => tr(Message::DlgStreamConnecting).to_owned(),
        StreamStatus::Live => tr(Message::ReplayLive).to_owned(),
        StreamStatus::Reconnecting { attempt } => translate(
            Message::DlgStreamReconnecting,
            &[("attempt", &attempt.to_string())],
        ),
        StreamStatus::Error(detail) => translate(Message::DlgStreamError, &[("detail", detail)]),
    }
}

fn stream_protocol_name(protocol: StreamEgressProtocol) -> &'static str {
    match protocol {
        StreamEgressProtocol::Rtmp => "Rtmp",
        StreamEgressProtocol::Rtmps => "Rtmps",
        StreamEgressProtocol::SrtCaller => tr(Message::DlgSrtCaller),
        StreamEgressProtocol::SrtListener => tr(Message::DlgSrtListener),
        StreamEgressProtocol::SrtRendezvous => tr(Message::DlgSrtRendezvous),
    }
}

fn container_name(container: RecordingContainer) -> String {
    match container {
        RecordingContainer::FragmentedMp4 => tr(Message::DlgFragmentedMp4).to_owned(),
        _ => format!("{container:?}"),
    }
}

fn encoder_name(encoder: EncoderPreference) -> String {
    match encoder {
        EncoderPreference::AutoHw => tr(Message::DlgAutoHardwareEncoder).to_owned(),
        EncoderPreference::Software => tr(Message::DlgSoftwareEncoder).to_owned(),
        _ => format!("{encoder:?}"),
    }
}

fn audio_bus_name(bus: AudioBusId) -> String {
    match bus {
        AudioBusId::Master => tr(Message::DlgMasterBus).to_owned(),
        _ => translate(Message::DlgAudioBusChoice, &[("bus", bus.wire_token())]),
    }
}

fn external_backend_name(backend: ExternalOutputBackendKind) -> String {
    match backend {
        ExternalOutputBackendKind::VirtualCamera => tr(Message::DlgVirtualCameraBackend).to_owned(),
        ExternalOutputBackendKind::HardwareSdiPlugin => {
            tr(Message::DlgHardwareSdiBackend).to_owned()
        }
        ExternalOutputBackendKind::NetworkPlugin(protocol) => translate(
            Message::DlgNetworkPluginBackend,
            &[("protocol", protocol_name(protocol))],
        ),
        ExternalOutputBackendKind::NullMemorySink => tr(Message::DlgNullMemorySink).to_owned(),
    }
}
