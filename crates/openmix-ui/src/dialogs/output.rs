use std::path::PathBuf;

use egui::Ui;
use openmix_core::{
    AudioBusId, CoreCommand, InputRecord, MixId, MultiviewCellSource as CellSource,
    MultiviewLayout, OutputRoutingSource, ReplayChannel, StreamProtocol, StreamStatus,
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

enum ExternalApplyAction {
    None,
    LiveRouting {
        video_source: Option<OutputRoutingSource>,
        audio_bus: Option<AudioBusId>,
    },
    Full(Box<openmix_video::ExternalOutputConfig>),
}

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
        let multiview_settings = translate(
            Message::DesktopOutputConfig,
            &[("output", tr(Message::DlgMultiview))],
        );
        ui.horizontal_wrapped(|ui| {
            for (value, label) in [
                (OutputSettingsTab::Streaming, tr(Message::Stream)),
                (OutputSettingsTab::Recording, tr(Message::Record)),
                (OutputSettingsTab::IsoRecord, tr(Message::DlgIsoRecord)),
                (OutputSettingsTab::DualCanvas, tr(Message::DualCanvas)),
                (OutputSettingsTab::Multiview, multiview_settings.as_str()),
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
        if tab == OutputSettingsTab::DualCanvas {
            self.dual_canvas_settings(ui, snapshot);
            return;
        }
        if tab == OutputSettingsTab::Multiview {
            self.multiview_settings(ui, snapshot);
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
            OutputSettingsTab::DualCanvas
            | OutputSettingsTab::Plugins
            | OutputSettingsTab::Multiview => {
                unreachable!("this tab has separate settings")
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr(Message::DlgApplyOutputSettings)).clicked()
                && self.apply_output_settings(snapshot, &config)
            {
                self.state.open_modal = None;
            }
            if ui.button(tr(Message::DlgReload)).clicked() {
                config = self.output_settings_config(snapshot);
            }
        });
        self.output = Some(config);
    }

    fn output_settings_config(&mut self, snapshot: &StudioSnapshot) -> OutputSinkConfig {
        let mut config = self.backend.output_config().unwrap_or_default();
        config.external.video_source = snapshot.outputs.external.source;
        if config.external.backend == ExternalOutputBackendKind::VirtualCamera {
            config
                .external
                .device_or_target_name
                .clone_from(&snapshot.outputs.external.virtual_camera_name);
        }
        self.output_base = Some(config.clone());
        self.pending_vcam_start = None;
        self.dual_record_draft = None;
        config
    }

    fn prepare_external_apply(
        &mut self,
        snapshot: &StudioSnapshot,
        base: &openmix_video::ExternalOutputConfig,
        next: &openmix_video::ExternalOutputConfig,
    ) -> Result<ExternalApplyAction, ()> {
        if next == base {
            return Ok(ExternalApplyAction::None);
        }
        let routing_only = next.backend == base.backend
            && next.device_or_target_name == base.device_or_target_name
            && next.pixel_format == base.pixel_format;
        if routing_only || snapshot.outputs.external.active {
            if snapshot.outputs.external.active
                && let Some(current) = self.backend.output_config()
            {
                let live_target =
                    effective_external_target(&current.external, &snapshot.outputs.external);
                if external_config_disruptive(&current.external, live_target, next) {
                    self.push_toast(
                        crate::backend::ToastNotice::ExternalOutputConflict,
                        crate::backend::ToastSeverity::Warning,
                    );
                    return Err(());
                }
            }
            let video_source =
                (next.video_source != base.video_source).then_some(next.video_source);
            let audio_bus = (next.audio_bus != base.audio_bus).then_some(next.audio_bus);
            return Ok(if video_source.is_some() || audio_bus.is_some() {
                ExternalApplyAction::LiveRouting {
                    video_source,
                    audio_bus,
                }
            } else {
                ExternalApplyAction::None
            });
        }
        let mut next_external = next.clone();
        if next_external.backend == ExternalOutputBackendKind::VirtualCamera
            && !valid_camera_name(&next_external.device_or_target_name)
        {
            self.push_toast(
                crate::backend::ToastNotice::InvalidCameraName,
                crate::backend::ToastSeverity::Warning,
            );
            return Err(());
        }
        if next_external.backend == ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt) {
            let trimmed = next_external.device_or_target_name.trim().to_owned();
            next_external.device_or_target_name = trimmed;
            if let Err(reason) =
                openmix_video::omt::validate_sink_target(&next_external.device_or_target_name)
            {
                self.push_toast(
                    crate::backend::ToastNotice::InvalidOmtTarget(reason),
                    crate::backend::ToastSeverity::Warning,
                );
                return Err(());
            }
        }
        Ok(ExternalApplyAction::Full(Box::new(next_external)))
    }

    fn apply_output_settings(
        &mut self,
        snapshot: &StudioSnapshot,
        config: &OutputSinkConfig,
    ) -> bool {
        let base = self.output_base.clone().unwrap_or_default();
        let Ok(external_action) =
            self.prepare_external_apply(snapshot, &base.external, &config.external)
        else {
            return false;
        };
        match external_action {
            ExternalApplyAction::None => {}
            ExternalApplyAction::LiveRouting {
                video_source,
                audio_bus,
            } => {
                if let Err(error) = self
                    .backend
                    .update_external_output_live_routing(video_source, audio_bus)
                {
                    self.notice(crate::backend::UiNotice::DispatchFailed(error));
                    return false;
                }
            }
            ExternalApplyAction::Full(external) => {
                if !self.video(VideoCommand::UpdateExternalOutputConfig { config: *external }) {
                    return false;
                }
            }
        }
        for (index, (profile, initial)) in
            config.streams.iter().zip(base.streams.iter()).enumerate()
        {
            if profile != initial
                && !self.video(VideoCommand::UpdateStreamProfile {
                    channel: u8::try_from(index + 1).unwrap_or(1),
                    profile: profile.clone(),
                })
            {
                return false;
            }
        }
        if config.iso_recorder != base.iso_recorder
            && !self.video(VideoCommand::UpdateIsoRecorderConfig {
                config: config.iso_recorder.clone(),
            })
        {
            return false;
        }
        if config.dual_recording != base.dual_recording {
            if let Err(error) = self
                .backend
                .update_dual_recording(config.recording.clone(), config.dual_recording.clone())
            {
                self.notice(crate::backend::UiNotice::DispatchFailed(error));
                return false;
            }
        } else if config.recording != base.recording
            && !self.video(VideoCommand::UpdateRecordingConfig {
                config: config.recording.clone(),
            })
        {
            return false;
        }
        self.dual_record_draft
            .is_none_or(|enabled| self.core(CoreCommand::SetDualRecordingEnabled { enabled }))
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
                                    if !self.video(VideoCommand::UpdateStreamProfile {
                                        channel: channel.channel,
                                        profile: profile.clone(),
                                    }) {
                                        return;
                                    }
                                    if let Some(base) = &mut self.output_base
                                        && let Some(saved) = base.streams.get_mut(index)
                                    {
                                        saved.clone_from(profile);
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
        ui.separator();
        ui.add_enabled_ui(!snapshot.outputs.recording.active, |ui| {
            let mut enabled = self
                .dual_record_draft
                .unwrap_or(snapshot.outputs.recording.dual_record);
            if ui
                .checkbox(&mut enabled, tr(Message::DualRecording))
                .changed()
            {
                self.dual_record_draft = Some(enabled);
            }
            if enabled {
                let second = config
                    .dual_recording
                    .get_or_insert_with(|| recording.clone());
                ui.push_id("dual-recording", |ui| {
                    route_choice(
                        ui,
                        tr(Message::DlgVideoSource),
                        snapshot,
                        &mut second.video_source,
                    );
                    text(
                        ui,
                        tr(Message::DlgFilenameTemplate),
                        &mut second.filename_template,
                    );
                    encode_fields(ui, &mut second.video);
                });
            }
        });
        if let Some(bytes) = self.backend.free_record_bytes() {
            ui.label(mono(translate(
                Message::DlgFreeRecordingSpace,
                &[("space", &(bytes / (1024 * 1024)).to_string())],
            )));
        }
    }

    fn dual_canvas_settings(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        use super::settings::{fit_choice, panel_choice};
        use openmix_core::VerticalSafeAreaPreset as Guide;
        let mut config = snapshot.outputs.dual_canvas.clone();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut config.enabled, tr(Message::DlgEnabled));
            ui.checkbox(&mut self.show_vertical, tr(Message::VerticalPreview));
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::DlgResolution));
            for (w, h) in [(1080, 1920), (720, 1280), (1080, 1350), (1080, 1080)] {
                if ui
                    .selectable_label((config.width, config.height) == (w, h), format!("{w}×{h}"))
                    .clicked()
                {
                    (config.width, config.height) = (w, h);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::DlgCustom));
            for (label, value, max) in [
                (Message::DlgWidth, &mut config.width, 4320),
                (Message::DlgHeight, &mut config.height, 7680),
            ] {
                let label = ui.label(tr(label));
                ui.add(egui::DragValue::new(value).speed(2.).range(64..=max))
                    .labelled_by(label.id);
                *value &= !1;
            }
        });
        ui.separator();
        ui.checkbox(
            &mut config.follow_main_program,
            tr(Message::VerticalFollowMain),
        );
        let mut input = config.program_input;
        ui.add_enabled_ui(!config.follow_main_program, |ui| {
            super::settings::panel_input_choice(ui, Message::Program, snapshot, &mut input, None);
        });
        fit_choice(ui, &mut config.default_fit_mode);
        panel_choice(
            ui,
            Message::VerticalSafeArea,
            &mut config.safe_area,
            [
                Guide::None,
                Guide::Reels,
                Guide::TikTok,
                Guide::Shorts,
                Guide::Broadcast9x16,
            ],
            |g| {
                tr(match g {
                    Guide::None => Message::PanelNone,
                    Guide::Reels => Message::VerticalReels,
                    Guide::TikTok => Message::VerticalTikTok,
                    Guide::Shorts => Message::VerticalShorts,
                    Guide::Broadcast9x16 => Message::VerticalBroadcast,
                })
            },
        );
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for i in 0..8 {
                let mut on = config.overlay_mask & (1 << i) != 0;
                if ui
                    .checkbox(
                        &mut on,
                        translate(
                            Message::VerticalOverlay,
                            &[("number", &(i + 1).to_string())],
                        ),
                    )
                    .changed()
                {
                    config.overlay_mask ^= 1 << i;
                }
            }
        });
        if config != snapshot.outputs.dual_canvas {
            self.core(CoreCommand::SetDualCanvasConfig { config });
        }
        if input != snapshot.outputs.dual_canvas.program_input {
            self.core(CoreCommand::SetDualCanvasProgram { input });
        }
    }

    fn multiview_settings(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let mut config = snapshot.outputs.multiview.clone();
        choose(
            ui,
            Message::DlgMultiviewLayout,
            &mut config.layout,
            &MultiviewLayout::ALL,
            multiview_layout_name,
        );
        ui.horizontal_wrapped(|ui| {
            for (flag, label) in [
                (&mut config.show_labels, Message::DlgMultiviewLabels),
                (&mut config.show_audio_meters, Message::DlgMultiviewMeters),
                (&mut config.show_tally_borders, Message::DlgMultiviewTally),
                (
                    &mut config.show_safe_guides,
                    Message::DlgMultiviewSafeGuides,
                ),
                (&mut config.show_rundown, Message::DlgMultiviewRundown),
            ] {
                ui.checkbox(flag, tr(label));
            }
        });
        if config != snapshot.outputs.multiview {
            self.core(CoreCommand::SetMultiviewConfig {
                config: config.clone(),
            });
        }

        ui.collapsing(tr(Message::DlgMultiviewCellOverrides), |ui| {
            for (index, cell) in (1_u8..).enumerate().take(config.layout.cell_count()) {
                let current = config.cell_override(index);
                let mut source = current;
                let index = cell.to_string();
                ui.horizontal_wrapped(|ui| {
                    ui.label(translate(Message::DlgMultiviewCell, &[("cell", &index)]));
                    egui::ComboBox::from_id_salt(("multiview_cell", cell))
                        .width(190.0)
                        .selected_text(cell_source_name(snapshot, current))
                        .show_ui(ui, |ui| {
                            for choice in [
                                CellSource::Auto,
                                CellSource::Program,
                                CellSource::VerticalProgram,
                                CellSource::Preview,
                                CellSource::Blank,
                            ]
                            .into_iter()
                            .chain(
                                [MixId::Mix2, MixId::Mix3, MixId::Mix4]
                                    .into_iter()
                                    .flat_map(|mix| {
                                        [CellSource::MixProgram(mix), CellSource::MixPreview(mix)]
                                    }),
                            )
                            .chain(ReplayChannel::ALL.into_iter().flat_map(|channel| {
                                [
                                    CellSource::ReplayChannel(channel),
                                    CellSource::ReplayQuad(channel),
                                ]
                            }))
                            .chain(
                                snapshot
                                    .inputs
                                    .iter()
                                    .map(|input| CellSource::Input(input.id)),
                            ) {
                                ui.selectable_value(
                                    &mut source,
                                    choice,
                                    cell_source_name(snapshot, choice),
                                );
                            }
                        });
                });
                if source != current {
                    self.core(CoreCommand::SetMultiviewCellOverride { cell, source });
                }
            }
        });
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
        ui.add_enabled_ui(!snapshot.outputs.iso_recorder.active, |ui| {
            ui.checkbox(
                &mut iso.include_input_audio,
                tr(Message::DlgRecordInputAudio),
            );
            ui.add_enabled_ui(snapshot.outputs.iso_recorder.audio_buses.is_empty(), |ui| {
                ui.checkbox(
                    &mut iso.include_master_audio_track,
                    tr(Message::DlgRecordMasterReference),
                );
            });
        });
        encode_fields(ui, &mut iso.video);
        ui.separator();
        let mut inputs = snapshot.outputs.iso_recorder.selected_inputs.clone();
        let mut changed = false;
        for input in &snapshot.inputs {
            let mut selected = inputs.contains(&input.id);
            if ui.checkbox(&mut selected, input_label(input)).changed() {
                if selected {
                    inputs.push(input.id);
                } else {
                    inputs.retain(|id| *id != input.id);
                }
                changed = true;
            }
        }
        self.iso_audio_buses(ui, snapshot, &inputs, iso.include_master_audio_track);
        if changed {
            self.core(CoreCommand::SetIsoRecorderInputs { inputs });
        }
    }

    fn iso_audio_buses(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        inputs: &[openmix_core::InputId],
        legacy_master: bool,
    ) {
        let iso = &snapshot.outputs.iso_recorder;
        ui.collapsing(tr(Message::DlgIsoAudioBuses), |ui| {
            if iso.active {
                ui.label(tr(Message::DlgIsoAudioBusesActive));
            }
            ui.add_enabled_ui(!iso.active, |ui| {
                let mut audio_buses = iso.audio_buses.clone();
                let mut per_input_audio_buses = iso.per_input_audio_buses.clone();
                bus_checkboxes(ui, &mut audio_buses);
                ui.label(tr(Message::DlgIsoPerInputBuses));
                for input in &snapshot.inputs {
                    let key = input.id.to_string();
                    if !inputs.contains(&input.id) && !per_input_audio_buses.contains_key(&key) {
                        continue;
                    }
                    ui.push_id(input.id, |ui| {
                        let mut override_enabled = per_input_audio_buses.contains_key(&key);
                        if ui
                            .checkbox(&mut override_enabled, input_label(input))
                            .changed()
                        {
                            if override_enabled {
                                let inherited = if audio_buses.is_empty() && legacy_master {
                                    vec![AudioBusId::Master]
                                } else {
                                    audio_buses.clone()
                                };
                                per_input_audio_buses.insert(key.clone(), inherited);
                            } else {
                                per_input_audio_buses.remove(&key);
                            }
                        }
                        if let Some(buses) = per_input_audio_buses.get_mut(&key) {
                            bus_checkboxes(ui, buses);
                        }
                    });
                }
                if audio_buses != iso.audio_buses
                    || per_input_audio_buses != iso.per_input_audio_buses
                {
                    self.core(CoreCommand::SetIsoAudioBuses {
                        audio_buses,
                        per_input_audio_buses,
                    });
                }
            });
        });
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
        let live_locked = snapshot.outputs.external.active;
        ui.add_enabled_ui(!live_locked, |ui| {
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
        });
        if active {
            if ui.button(tr(Message::DlgStopVirtualCamera)).clicked() {
                self.core(CoreCommand::SetExternalOutput { active: false });
            }
        } else if ui
            .add_enabled(
                !live_locked && valid_camera_name(&external.device_or_target_name),
                egui::Button::new(tr(Message::DlgStartVirtualCamera)),
            )
            .clicked()
        {
            match self.backend.start_virtual_camera(external.clone()) {
                Ok(id) => self.pending_vcam_start = Some((id, external.clone())),
                Err(error) => self.notice(crate::backend::UiNotice::DispatchFailed(error)),
            }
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
        let live_locked = snapshot.outputs.external.active;
        if live_locked {
            ui.colored_label(
                crate::palette::STATUS_WARN,
                tr(Message::DlgExternalActiveGuard),
            );
        }
        ui.add_enabled_ui(!live_locked, |ui| {
            choose(
                ui,
                Message::DlgExternalSink,
                &mut external.backend,
                &[
                    ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt),
                    ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Ndi),
                    ExternalOutputBackendKind::VirtualCamera,
                    ExternalOutputBackendKind::HardwareSdiPlugin,
                    ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Custom),
                    ExternalOutputBackendKind::NullMemorySink,
                ],
                external_backend_name,
            );
        });
        if external.backend == ExternalOutputBackendKind::VirtualCamera {
            self.virtual_camera_panel(ui, snapshot, external);
        } else {
            self.external_plugin_panel(ui, snapshot, external, live_locked);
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

    fn external_plugin_panel(
        &self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        external: &mut openmix_video::ExternalOutputConfig,
        live_locked: bool,
    ) {
        let omt = external.backend == ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt);
        let state = &snapshot.outputs.external;
        let applied = self
            .backend
            .output_config()
            .is_some_and(|current| current.external.backend == external.backend);
        if applied && state.active && !state.active_backend.is_empty() {
            ui.label(translate(
                Message::DlgExternalRunning,
                &[("address", &state.active_backend)],
            ));
        }
        if let Some(error) = state
            .last_error
            .as_ref()
            .filter(|_| applied && state.active)
        {
            ui.label(translate(Message::DlgExternalError, &[("detail", error)]));
        }
        ui.add_enabled_ui(!live_locked, |ui| {
            text(
                ui,
                tr(Message::DlgDeviceOrTarget),
                &mut external.device_or_target_name,
            );
            if omt {
                ui.weak(tr(Message::DlgOmtTargetHint));
            }
        });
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
        ui.add_enabled_ui(!live_locked, |ui| {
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
            ui.weak(tr(Message::DlgPixelFormatAlphaHint));
        });
    }
}

fn effective_external_target<'a>(
    config: &'a openmix_video::ExternalOutputConfig,
    state: &'a openmix_core::ExternalOutputState,
) -> &'a str {
    if config.backend == ExternalOutputBackendKind::VirtualCamera {
        &state.virtual_camera_name
    } else {
        &config.device_or_target_name
    }
}

fn external_config_disruptive(
    current: &openmix_video::ExternalOutputConfig,
    live_target: &str,
    next: &openmix_video::ExternalOutputConfig,
) -> bool {
    current.backend != next.backend
        || live_target.trim() != next.device_or_target_name.trim()
        || current.pixel_format != next.pixel_format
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

fn bus_checkboxes(ui: &mut Ui, buses: &mut Vec<AudioBusId>) {
    ui.horizontal_wrapped(|ui| {
        for bus in AudioBusId::ALL {
            let mut selected = buses.contains(&bus);
            if ui
                .checkbox(&mut selected, crate::mixer::bus_name(bus))
                .changed()
            {
                if selected {
                    buses.push(bus);
                } else {
                    buses.retain(|&value| value != bus);
                }
            }
        }
    });
}

fn input_label(input: &InputRecord) -> String {
    translate(
        Message::DlgInputSlotTitle,
        &[
            ("slot", &input.slot.get().to_string()),
            ("title", &input.title),
        ],
    )
}

fn multiview_layout_name(layout: MultiviewLayout) -> String {
    use MultiviewLayout as L;
    match layout {
        L::TopPreviewProgram8
        | L::TopPreviewProgram10
        | L::TopPreviewProgram16
        | L::TopPreviewProgram24 => translate(
            Message::DlgMultiviewTop,
            &[("count", &(layout.cell_count() - 2).to_string())],
        ),
        L::Grid2x2 | L::Grid3x3 | L::Grid4x4 | L::Grid6x4 => {
            let (columns, rows) = match layout {
                L::Grid2x2 => ("2", "2"),
                L::Grid3x3 => ("3", "3"),
                L::Grid4x4 => ("4", "4"),
                _ => ("6", "4"),
            };
            translate(
                Message::DlgMultiviewGrid,
                &[
                    ("columns", columns),
                    ("rows", rows),
                    ("count", &layout.cell_count().to_string()),
                ],
            )
        }
        L::PreviewProgramSplit => tr(Message::DlgMultiviewSplit).into(),
        L::ProgramOnly => tr(Message::DlgMultiviewProgramOnly).into(),
    }
}

fn cell_source_name(snapshot: &StudioSnapshot, source: CellSource) -> String {
    match source {
        CellSource::Auto => tr(Message::DlgMultiviewAuto).into(),
        CellSource::Blank => tr(Message::DlgMultiviewBlank).into(),
        CellSource::VerticalProgram => tr(Message::VerticalProgram).into(),
        CellSource::Program => tr(Message::DlgMultiviewProgram).into(),
        CellSource::Preview => tr(Message::DlgMultiviewPreview).into(),
        CellSource::Input(id) => snapshot
            .input_by_id(id)
            .map_or_else(String::new, input_label),
        CellSource::MixProgram(mix) => {
            translate(Message::DlgMultiviewMixProgram, &[("mix", &mix_name(mix))])
        }
        CellSource::MixPreview(mix) => {
            translate(Message::DlgMultiviewMixPreview, &[("mix", &mix_name(mix))])
        }
        CellSource::ReplayChannel(channel) => {
            translate(Message::DlgMultiviewReplay, &[("channel", channel.label())])
        }
        CellSource::ReplayQuad(channel) => translate(
            Message::DlgMultiviewReplayQuad,
            &[("channel", channel.label())],
        ),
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
                OutputRoutingSource::VerticalProgram,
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
        OutputRoutingSource::VerticalProgram => tr(Message::VerticalProgram).into(),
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
        ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt) => {
            tr(Message::DlgOmtOutputBackend).to_owned()
        }
        ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Custom) => {
            tr(Message::DlgCustomPluginBackend).to_owned()
        }
        ExternalOutputBackendKind::NetworkPlugin(protocol) => translate(
            Message::DlgNetworkPluginBackend,
            &[("protocol", protocol_name(protocol))],
        ),
        ExternalOutputBackendKind::NullMemorySink => tr(Message::DlgNullMemorySink).to_owned(),
    }
}
