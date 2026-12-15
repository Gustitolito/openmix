use std::path::PathBuf;

use egui::Ui;
use openmix_core::{
    AudioBusId, CoreCommand, InputRecord, MixId, OutputRoutingSource, StreamProtocol,
    StudioSnapshot,
};
use openmix_video::{
    EncoderPreference, ExternalOutputBackendKind, OutputSinkConfig, PixelFormat, RateControlMode,
    RecordingContainer, StreamEgressProtocol, VideoCodec, VideoCommand, VideoEncodeSettings,
};

use super::text;
use crate::app::StudioApp;
use crate::backend::{ActiveModal, FileDialogKind, OutputSettingsTab};
use crate::deck::choose;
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
                (OutputSettingsTab::Streaming, "Streaming"),
                (OutputSettingsTab::Recording, "Recording"),
                (OutputSettingsTab::IsoRecord, "ISO Record"),
                (
                    OutputSettingsTab::ExternalFullscreen,
                    "External / Fullscreen",
                ),
                (OutputSettingsTab::Plugins, "Plugins"),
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
        ui.horizontal(|ui| {
            if ui.button("Apply Output Settings").clicked() && self.apply_output_settings(&config) {
                self.state.open_modal = None;
            }
            if ui.button("Reload").clicked() {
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
                "Invalid virtual camera name".into(),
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

    fn streaming(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        for channel in &snapshot.outputs.streaming.channels {
            let Some(index) = channel.channel.checked_sub(1).map(usize::from) else {
                continue;
            };
            let Some(profile) = config.streams.get_mut(index) else {
                continue;
            };
            ui.push_id(channel.channel, |ui| {
                ui.collapsing(
                    format!("Stream {} | {:?}", channel.channel, channel.status),
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut profile.enabled, "Enabled");
                            let active = channel.status.is_active();
                            if ui.button(if active { "Stop" } else { "Start" }).clicked() {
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
                        text(ui, "Name", &mut profile.label);
                        choose(
                            ui,
                            "Protocol",
                            &mut profile.protocol,
                            &[
                                StreamEgressProtocol::Rtmp,
                                StreamEgressProtocol::Rtmps,
                                StreamEgressProtocol::SrtCaller,
                                StreamEgressProtocol::SrtListener,
                                StreamEgressProtocol::SrtRendezvous,
                            ],
                        );
                        text(ui, "URL", &mut profile.url);
                        ui.horizontal(|ui| {
                            ui.label("Stream key");
                            ui.add(
                                egui::TextEdit::singleline(&mut profile.stream_key).password(true),
                            );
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
                                    .prefix("SRT latency ")
                                    .suffix(" ms"),
                            );
                            let mut passphrase = profile.srt_passphrase.clone().unwrap_or_default();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut passphrase)
                                        .password(true)
                                        .hint_text("SRT passphrase"),
                                )
                                .changed()
                            {
                                profile.srt_passphrase =
                                    (!passphrase.is_empty()).then_some(passphrase);
                            }
                        }
                        encode_fields(ui, &mut profile.video);
                        choose(ui, "Audio bus", &mut profile.audio_bus, &AudioBusId::ALL);
                        route_choice(ui, "Video source", snapshot, &mut profile.video_source);
                        if let Some(stats) = self.backend.output_stats(channel.channel) {
                            ui.label(mono(format!(
                                "RTT {} | DROP {}",
                                stats
                                    .rtt_ms
                                    .map_or("-".into(), |rtt| format!("{rtt:.1} ms")),
                                stats
                                    .frames_dropped_network
                                    .saturating_add(stats.frames_dropped_encode)
                            )));
                        }
                    },
                );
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
        text(ui, "Filename template", &mut recording.filename_template);
        choose(ui, "Container", &mut recording.container, &CONTAINERS);
        encode_fields(ui, &mut recording.video);
        choose(
            ui,
            "Audio bus",
            &mut recording.primary_audio_bus,
            &AudioBusId::ALL,
        );
        route_choice(ui, "Video source", snapshot, &mut recording.video_source);
        if let Some(bytes) = self.backend.free_record_bytes() {
            ui.label(mono(format!("{} MiB free", bytes / (1024 * 1024))));
        }
    }

    fn iso(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        let iso = &mut config.iso_recorder;
        if directory(ui, &mut iso.directory) {
            self.request_dialog(FileDialogKind::SelectIsoDirectory);
        }
        choose(ui, "Container", &mut iso.container, &CONTAINERS);
        ui.checkbox(&mut iso.prefer_stream_copy, "Prefer stream copy");
        ui.checkbox(&mut iso.include_input_audio, "Record input audio");
        ui.checkbox(
            &mut iso.include_master_audio_track,
            "Record Master reference track",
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
                    format!("#{} {}", input.slot.get(), input.title),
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
        ui.heading("Virtual Camera");
        let enabled = self.backend.output_config().is_none_or(|current| {
            current.external.backend == ExternalOutputBackendKind::VirtualCamera
        });
        let state = &snapshot.outputs.external;
        let active = enabled && state.active;
        if active {
            let backend = if state.active_backend.is_empty() {
                "Starting"
            } else if cfg!(windows) {
                "windows-shm-dshow"
            } else {
                "linux-shm-v4l2"
            };
            ui.label(format!("ACTIVE | {} frames | {backend}", state.frames_sent));
            if let Some(error) = &state.last_error {
                ui.label(error);
            }
        } else {
            ui.label("STOPPED");
        }
        route_choice(ui, "Source Route", snapshot, &mut external.video_source);
        text(ui, "Friendly Name", &mut external.device_or_target_name);
        egui::ComboBox::from_label("Pixel Format")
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
            if ui.button("Stop Virtual Camera").clicked() {
                self.core(CoreCommand::SetExternalOutput { active: false });
            }
        } else if ui
            .add_enabled(
                valid_camera_name(&external.device_or_target_name),
                egui::Button::new("Start Virtual Camera"),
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
        ui.horizontal(|ui| {
            ui.label(if registered {
                "Driver: Registered (HKCU)"
            } else {
                "Driver: Not registered"
            });
            if ui
                .button(if registered {
                    "Unregister Driver"
                } else {
                    "Register DirectShow Driver"
                })
                .clicked()
            {
                let result = if registered {
                    self.backend.unregister_virtual_camera()
                } else {
                    self.backend.register_virtual_camera()
                };
                if let Err(error) = result {
                    self.notice(crate::backend::UiNotice::FileIoError(error));
                }
            }
        });
    }

    fn external(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, config: &mut OutputSinkConfig) {
        let external = &mut config.external;
        choose(
            ui,
            "External sink",
            &mut external.backend,
            &[
                ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Ndi),
                ExternalOutputBackendKind::VirtualCamera,
                ExternalOutputBackendKind::HardwareSdiPlugin,
                ExternalOutputBackendKind::NullMemorySink,
            ],
        );
        if external.backend == ExternalOutputBackendKind::VirtualCamera {
            self.virtual_camera_panel(ui, snapshot, external);
        } else {
            text(ui, "Device or target", &mut external.device_or_target_name);
            route_choice(
                ui,
                "External video source",
                snapshot,
                &mut external.video_source,
            );
            choose(
                ui,
                "External audio bus",
                &mut external.audio_bus,
                &AudioBusId::ALL,
            );
            choose(
                ui,
                "Pixel format",
                &mut external.pixel_format,
                &[
                    PixelFormat::Nv12,
                    PixelFormat::Uyvy,
                    PixelFormat::Rgba8,
                    PixelFormat::Bgra8,
                ],
            );
        }
        let fullscreen = &snapshot.outputs.fullscreen;
        for (output_index, active) in [(1, fullscreen.active), (2, fullscreen.output_2_active)] {
            ui.push_id(output_index, |ui| {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.heading(format!("Fullscreen Display {output_index}"));
                    if ui
                        .button(if active { "Deactivate" } else { "Activate" })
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
        _ => "Select Pixel Format",
    }
}

fn directory(ui: &mut Ui, directory: &mut PathBuf) -> bool {
    let mut value = directory.to_string_lossy().into_owned();
    if text(ui, "Directory", &mut value) {
        *directory = value.into();
    }
    ui.button("Browse directory...").clicked()
}

fn encode_fields(ui: &mut Ui, video: &mut VideoEncodeSettings) {
    choose(
        ui,
        "Encoder",
        &mut video.encoder,
        &[
            EncoderPreference::AutoHw,
            EncoderPreference::Nvenc,
            EncoderPreference::Qsv,
            EncoderPreference::Amf,
            EncoderPreference::Vaapi,
            EncoderPreference::Software,
        ],
    );
    choose(
        ui,
        "Codec",
        &mut video.codec,
        &[
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Av1,
            VideoCodec::ProRes422,
        ],
    );
    ui.add(
        egui::DragValue::new(&mut video.bitrate_kbps)
            .range(200..=250_000)
            .prefix("Bitrate ")
            .suffix(" kbps"),
    );
    let mut quality = matches!(video.rate_control, RateControlMode::Crf { .. });
    if ui.checkbox(&mut quality, "Constant quality").changed() {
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
    egui::ComboBox::from_label(label)
        .selected_text(route_name(snapshot, *source))
        .show_ui(ui, |ui| {
            for (route, name) in [
                (OutputRoutingSource::Program, "Program"),
                (OutputRoutingSource::Preview, "Preview"),
                (OutputRoutingSource::Multiview, "Multiview"),
                (OutputRoutingSource::Mix(MixId::Mix2), "Mix 2"),
                (OutputRoutingSource::Mix(MixId::Mix3), "Mix 3"),
                (OutputRoutingSource::Mix(MixId::Mix4), "Mix 4"),
            ] {
                ui.selectable_value(source, route, name);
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
            .map_or_else(|| "None".into(), input_route_name),
        OutputRoutingSource::Mix(mix) => format!("Mix {}", mix.index() + 1),
        _ => format!("{source:?}"),
    }
}

fn input_route_name(input: &InputRecord) -> String {
    format!("Input #{} {}", input.slot.get(), input.title)
}
