use egui::Ui;
use openmix_core::{
    AspectFitMode, AudioBusId, AudioChannelMode, AudioDspConfig, ChannelMatrixEntry, CoreCommand,
    CropRect, InputCategory, InputId, InputRecord, LayerConfig, LayerSlot, StudioSnapshot,
    Transform2D3D,
};
use openmix_i18n::Message;

use super::slider;
use crate::app::StudioApp;
use crate::backend::{ActiveModal, InputSettingsTab};
use crate::i18n::{format as tr_format, tr};
use crate::palette::CATEGORIES;

fn badge(ui: &mut Ui, text: &str) {
    ui.add(
        egui::Label::new(egui::RichText::new(text).small().strong())
            .wrap_mode(egui::TextWrapMode::Extend),
    );
}

fn protocol_badge(protocol: openmix_core::StreamProtocol) -> &'static str {
    use openmix_core::StreamProtocol as P;
    match protocol {
        P::Omt => "OMT",
        P::Sdi => "SDI",
        P::Ndi => "NDI",
        P::WebRtc => "WebRTC",
        P::Srt => "SRT",
        P::Rtmp => "RTMP",
        P::Rtsp => "RTSP",
        P::HttpHls => "HLS",
        P::Custom => tr(Message::DlgCustom),
    }
}

fn capability_names(capabilities: u32) -> impl Iterator<Item = Message> {
    use openmix_video::plugins::abi;
    [
        (abi::CAP_NETWORK_SOURCE, Message::PanelSettingsCapSource),
        (abi::CAP_NETWORK_SINK, Message::PanelSettingsCapSink),
        (
            abi::CAP_HARDWARE_SDI_SOURCE,
            Message::PanelSettingsCapSdiSource,
        ),
        (abi::CAP_HARDWARE_SDI_SINK, Message::PanelSettingsCapSdiSink),
        (abi::CAP_TALLY, Message::PanelSettingsCapTally),
    ]
    .into_iter()
    .filter(move |(flag, _)| capabilities & flag != 0)
    .map(|(_, name)| name)
}

impl StudioApp {
    pub(super) fn plugin_settings(&mut self, ui: &mut Ui) {
        ui.heading(tr(Message::PanelSettingsPluginSearchPaths));
        for path in openmix_video::plugins::search_paths() {
            ui.monospace(path.display().to_string());
        }
        if ui.button(tr(Message::PanelSettingsRescanPlugins)).clicked() {
            self.video(openmix_video::VideoCommand::RescanPlugins);
        }
        let status = self.backend.plugin_status();
        ui.weak(tr(Message::PanelSettingsReferencePluginsHint));
        ui.separator();
        ui.heading(tr(Message::PanelSettingsLoadedAbiPlugins));
        if status.loaded.is_empty() {
            ui.label(tr(Message::PanelSettingsNoPluginsLoaded));
        } else {
            egui::ScrollArea::horizontal()
                .id_salt("plugins table")
                .show(ui, |ui| {
                    egui::Grid::new("plugins").striped(true).show(ui, |ui| {
                        for heading in [
                            tr(Message::PanelSettingsPluginId),
                            tr(Message::PanelSettingsPluginName),
                            tr(Message::PanelSettingsPluginVersion),
                            tr(Message::PanelSettingsPluginOrigin),
                            tr(Message::PanelProtocol),
                            tr(Message::PanelSettingsPluginCapabilities),
                            tr(Message::PanelSettingsPluginSources),
                        ] {
                            ui.strong(heading);
                        }
                        ui.end_row();
                        for plugin in &status.loaded {
                            ui.label(plugin.id.as_str());
                            ui.label(plugin.display_name.as_str());
                            ui.label(plugin.version.as_str());
                            ui.label(tr(if plugin.builtin {
                                Message::PanelSettingsPluginBuiltin
                            } else {
                                Message::PanelSettingsPluginNative
                            }));
                            badge(ui, protocol_badge(plugin.protocol));
                            ui.horizontal_wrapped(|ui| {
                                for name in capability_names(plugin.capabilities) {
                                    badge(ui, tr(name));
                                }
                            })
                            .response
                            .on_hover_text(format!("{:#010x}", plugin.capabilities));
                            let count = status
                                .sources
                                .iter()
                                .filter(|s| s.protocol == plugin.protocol)
                                .count();
                            ui.label(tr_format(
                                Message::PanelSettingsPluginSourcesCount,
                                &[("count", &count.to_string())],
                            ));
                            ui.end_row();
                        }
                    });
                });
        }
        if !status.diagnostics.is_empty() {
            ui.separator();
            ui.heading(tr(Message::PanelSettingsLoadDiagnostics));
            for diagnostic in status.diagnostics {
                ui.label(tr_format(
                    Message::PanelSettingsPluginLoadFailed,
                    &[("details", &diagnostic.to_string())],
                ));
            }
        }
        ui.separator();
        ui.heading(tr(Message::PanelSettingsDiscoveredSources));
        if status.sources.is_empty() {
            ui.label(tr(Message::PanelSettingsNoPluginSourcesDiscovered));
        }
        for source in status.sources {
            ui.horizontal_wrapped(|ui| {
                badge(ui, protocol_badge(source.protocol));
                ui.label(format!(
                    "{} - {}",
                    source.name,
                    openmix_video::redact_media_url(&source.url)
                ));
            });
        }
    }

    pub(super) fn input_settings(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        id: InputId,
        mut tab: InputSettingsTab,
    ) {
        let Some(input) = snapshot.input_by_id(id) else {
            self.state.open_modal = None;
            return;
        };
        ui.heading(format!("#{} {}", input.slot.get(), input.title));
        ui.horizontal_wrapped(|ui| {
            for (value, label) in [
                (InputSettingsTab::Vertical, tr(Message::VerticalFraming)),
                (InputSettingsTab::General, tr(Message::PanelSettingsGeneral)),
                (
                    InputSettingsTab::Layers,
                    tr(Message::PanelSettingsMultiview),
                ),
                (
                    InputSettingsTab::PositionCrop,
                    tr(Message::PanelSettingsPositionCrop),
                ),
                (
                    InputSettingsTab::ColorCorrection,
                    tr(Message::PanelSettingsColorCorrection),
                ),
                (InputSettingsTab::Keying, tr(Message::PanelSettingsKeying)),
                (
                    InputSettingsTab::AudioDsp,
                    tr(Message::PanelSettingsAudioDsp),
                ),
            ] {
                ui.selectable_value(&mut tab, value, label);
            }
        });
        self.state.open_modal = Some(ActiveModal::InputSettings { input_id: id, tab });
        ui.separator();
        ui.push_id((id, tab as u8), |ui| match tab {
            InputSettingsTab::Vertical => self.vertical_framing(ui, snapshot, id),
            InputSettingsTab::General => self.general(ui, input),
            InputSettingsTab::PositionCrop => self.position_crop(ui, input),
            InputSettingsTab::ColorCorrection => self.grading(ui, input),
            InputSettingsTab::Keying => self.keying(ui, input),
            InputSettingsTab::Layers => self.layers(ui, snapshot, input),
            InputSettingsTab::AudioDsp => self.input_dsp(ui, input),
        });
    }

    fn vertical_framing(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, input: InputId) {
        let mut framing = snapshot.outputs.dual_canvas.framing_for_input(input);
        let reset = ui.button(tr(Message::PanelSettingsReset)).clicked();
        let mut changed = fit_choice(ui, &mut framing.fit_mode);
        changed |= transform_fields(ui, &mut framing.transform, false);
        ui.separator();
        changed |= crop_fields(ui, &mut framing.crop);
        if reset {
            self.core(CoreCommand::ClearDualCanvasInputFraming { input });
        } else if changed {
            self.core(CoreCommand::SetDualCanvasInputFraming { input, framing });
        }
    }

    fn general(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let draft_id = ui.scope_id().with("input name draft");
        let mut draft = ui
            .data_mut(|data| data.get_temp::<(String, String)>(draft_id))
            .unwrap_or_else(|| (input.title.clone(), input.short_title.clone()));
        if panel_text(ui, Message::PanelSettingsTitle, &mut draft.0)
            | panel_text(ui, Message::PanelSettingsShortTitle, &mut draft.1)
        {
            ui.data_mut(|data| data.insert_temp(draft_id, draft.clone()));
        }
        if ui.button(tr(Message::PanelSettingsApplyTitles)).clicked()
            && self.core(CoreCommand::RenameInput {
                id,
                title: draft.0,
                short_title: Some(draft.1),
            })
        {
            ui.data_mut(|data| data.remove::<(String, String)>(draft_id));
        }
        let mut category = input.category;
        if panel_choice(
            ui,
            Message::PanelSettingsCategory,
            &mut category,
            std::iter::once(InputCategory::None).chain(CATEGORIES),
            |option| {
                tr(match option {
                    InputCategory::None => Message::PanelNone,
                    InputCategory::Red => Message::PanelSettingsRed,
                    InputCategory::Orange => Message::PanelSettingsOrange,
                    InputCategory::Yellow => Message::PanelSettingsYellow,
                    InputCategory::Green => Message::PanelSettingsGreen,
                    InputCategory::Cyan => Message::PanelSettingsCyan,
                    InputCategory::Blue => Message::PanelSettingsBlue,
                    InputCategory::Purple => Message::PanelSettingsPurple,
                    InputCategory::Pink => Message::PanelSettingsPink,
                })
            },
        ) {
            self.core(CoreCommand::SetInputCategory { id, category });
        }
        let mut fit_mode = input.fit_mode;
        if fit_choice(ui, &mut fit_mode) {
            self.core(CoreCommand::SetInputFitMode { id, fit_mode });
        }
        let playback = &input.playback;
        let (mut auto_play, mut auto_restart, mut auto_pause_out) = (
            playback.auto_play_on_transition,
            playback.auto_restart_on_transition,
            playback.auto_pause_on_transition_out,
        );
        let mut changed = ui
            .checkbox(&mut auto_play, tr(Message::PanelSettingsAutoPlay))
            .changed();
        changed |= ui
            .checkbox(&mut auto_restart, tr(Message::PanelSettingsAutoRestart))
            .changed();
        changed |= ui
            .checkbox(&mut auto_pause_out, tr(Message::PanelSettingsAutoPauseOut))
            .changed();
        if changed {
            self.core(CoreCommand::SetInputAutoPlayback {
                id,
                auto_play,
                auto_restart,
                auto_pause_out,
            });
        }
        let mut enabled = playback.loop_enabled;
        if ui.checkbox(&mut enabled, tr(Message::PanelLoop)).changed() {
            self.core(CoreCommand::SetInputLoop { id, enabled });
        }
    }

    fn position_crop(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let mut transform = input.transform;
        let mut crop = input.crop;
        ui.checkbox(&mut self.lock_aspect, tr(Message::PanelSettingsLockAspect));
        if transform_fields(ui, &mut transform, self.lock_aspect) {
            self.core(CoreCommand::SetInputTransform { id, transform });
        }
        ui.separator();
        if crop_fields(ui, &mut crop) {
            self.core(CoreCommand::SetInputCrop { id, crop });
        }
        if ui.button(tr(Message::PanelSettingsReset)).clicked() {
            self.core(CoreCommand::ResetInputTransform { id });
            self.core(CoreCommand::SetInputCrop {
                id,
                crop: CropRect::default(),
            });
        }
    }

    fn grading(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let mut config = input.color_correction;
        let mut changed = ui
            .checkbox(
                &mut config.enabled,
                tr(Message::PanelSettingsEnableColorCorrection),
            )
            .changed();
        for (label, channels, range) in [
            (Message::PanelSettingsLift, &mut config.lift, -1.0..=1.0),
            (Message::PanelSettingsGamma, &mut config.gamma, 0.1..=4.0),
            (Message::PanelSettingsGain, &mut config.gain, 0.0..=4.0),
        ] {
            ui.push_id(label, |ui| {
                ui.label(tr(label));
                for (channel, value) in [
                    tr(Message::PanelSettingsRed),
                    tr(Message::PanelSettingsGreen),
                    tr(Message::PanelSettingsBlue),
                ]
                .into_iter()
                .zip(channels)
                {
                    changed |= slider(ui, channel, value, range.clone());
                }
            });
        }
        changed |= slider(
            ui,
            tr(Message::PanelSettingsBrightness),
            &mut config.brightness,
            -1.0..=1.0,
        );
        changed |= slider(
            ui,
            tr(Message::PanelSettingsContrast),
            &mut config.contrast,
            0.0..=4.0,
        );
        changed |= slider(
            ui,
            tr(Message::PanelSettingsSaturation),
            &mut config.saturation,
            0.0..=4.0,
        );
        changed |= slider(
            ui,
            tr(Message::PanelSettingsHue),
            &mut config.hue_deg,
            -180.0..=180.0,
        );
        if ui.button(tr(Message::PanelSettingsReset)).clicked() {
            self.core(CoreCommand::ResetInputColorCorrection { id });
        } else if changed && config.validate().is_ok() {
            self.core(CoreCommand::SetInputColorCorrection { id, config });
        }
    }

    fn keying(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let mut chroma = input.chroma_key;
        let mut luma = input.luma_key;
        let mut chroma_changed = ui
            .checkbox(
                &mut chroma.enabled,
                tr(Message::PanelSettingsEnableChromaKey),
            )
            .changed();
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(Message::PanelSettingsKeyColor));
            chroma_changed |= ui
                .color_edit_button_srgb(&mut chroma.key_color_rgb)
                .changed();
            if ui
                .button(tr(Message::PanelSettingsPickFromPreview))
                .clicked()
            {
                self.backend.request_preview_color(id);
            }
        });
        chroma_changed |= slider(
            ui,
            tr(Message::PanelSettingsSimilarity),
            &mut chroma.similarity,
            0.0..=1.0,
        );
        chroma_changed |= slider(
            ui,
            tr(Message::PanelSettingsChromaSmoothness),
            &mut chroma.smoothness,
            0.0..=1.0,
        );
        chroma_changed |= slider(
            ui,
            tr(Message::PanelSettingsSpillSuppression),
            &mut chroma.spill_suppression,
            0.0..=1.0,
        );
        ui.separator();
        let mut luma_changed = ui
            .checkbox(&mut luma.enabled, tr(Message::PanelSettingsEnableLumaKey))
            .changed();
        luma_changed |= slider(
            ui,
            tr(Message::PanelSettingsMinimum),
            &mut luma.threshold_min,
            0.0..=luma.threshold_max,
        );
        luma_changed |= slider(
            ui,
            tr(Message::PanelSettingsMaximum),
            &mut luma.threshold_max,
            luma.threshold_min..=1.0,
        );
        luma_changed |= slider(
            ui,
            tr(Message::PanelSettingsLumaSmoothness),
            &mut luma.smoothness,
            0.0..=1.0,
        );
        luma_changed |= ui
            .checkbox(&mut luma.invert, tr(Message::PanelSettingsInvertLumaKey))
            .changed();
        if ui.button(tr(Message::PanelSettingsReset)).clicked() {
            chroma = openmix_core::ChromaKeyConfig::default();
            luma = openmix_core::LumaKeyConfig::default();
            chroma_changed = true;
            luma_changed = true;
        }
        if chroma_changed {
            self.core(CoreCommand::SetInputChromaKey { id, config: chroma });
        }
        if luma_changed {
            self.core(CoreCommand::SetInputLumaKey { id, config: luma });
        }
    }

    fn layers(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, input: &InputRecord) {
        ui.horizontal_wrapped(|ui| {
            for (layout, label) in [
                (LayerLayout::Pip, "PiP"),
                (
                    LayerLayout::SideBySide,
                    tr(Message::PanelSettingsSideBySide),
                ),
                (LayerLayout::Three, tr(Message::PanelSettingsThreeUp)),
                (LayerLayout::Quad, tr(Message::PanelSettingsQuad)),
            ] {
                if ui.button(label).clicked() {
                    self.layer_layout(snapshot, input, layout);
                }
            }
        });
        for slot in LayerSlot::ALL {
            ui.push_id(slot, |ui| {
                egui::CollapsingHeader::new(tr_format(
                    Message::PanelSettingsLayerNumber,
                    &[("number", &(slot.index() + 1).to_string())],
                ))
                .id_salt("layer settings")
                .show(ui, |ui| self.layer(ui, snapshot, input, slot));
            });
        }
    }

    fn layer(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        input: &InputRecord,
        layer_slot: LayerSlot,
    ) {
        let parent = input.id;
        let current = input.layers.get(layer_slot);
        let mut source = current.map(|layer| layer.source);
        if panel_input_choice(
            ui,
            Message::PanelSettingsSource,
            snapshot,
            &mut source,
            Some(parent),
        ) {
            let layer = source.map(|source| {
                current.map_or_else(
                    || LayerConfig::new(source),
                    |layer| LayerConfig {
                        source,
                        ..layer.clone()
                    },
                )
            });
            self.core(CoreCommand::SetLayer {
                parent,
                layer_slot,
                layer,
            });
            return;
        }
        let Some(mut layer) = current.cloned() else {
            return;
        };
        if ui
            .checkbox(&mut layer.visible, tr(Message::PanelVisible))
            .changed()
        {
            self.core(CoreCommand::SetLayerVisibility {
                parent,
                layer_slot,
                visible: layer.visible,
            });
        }
        if transform_fields(ui, &mut layer.transform, false) {
            self.core(CoreCommand::SetLayerTransform {
                parent,
                layer_slot,
                transform: layer.transform,
            });
        }
        if crop_fields(ui, &mut layer.crop) {
            self.core(CoreCommand::SetLayerCrop {
                parent,
                layer_slot,
                crop: layer.crop,
            });
        }
        let mut changed = slider(
            ui,
            tr(Message::PanelSettingsOpacity),
            &mut layer.opacity,
            0.0..=1.0,
        );
        changed |= ui
            .checkbox(&mut layer.border.enabled, tr(Message::PanelSettingsBorder))
            .changed();
        if layer.border.enabled {
            changed |= slider(
                ui,
                tr(Message::PanelSettingsThickness),
                &mut layer.border.thickness_px,
                0.0..=200.0,
            );
            changed |= slider(
                ui,
                tr(Message::PanelSettingsCornerRadius),
                &mut layer.border.corner_radius_px,
                0.0..=512.0,
            );
            changed |= super::add::rgba_editor(ui, &mut layer.border.color_rgba);
        }
        if changed && layer.validate().is_ok() {
            self.core(CoreCommand::SetLayer {
                parent,
                layer_slot,
                layer: Some(layer),
            });
        }
    }

    fn layer_layout(
        &mut self,
        snapshot: &StudioSnapshot,
        input: &InputRecord,
        layout: LayerLayout,
    ) {
        let placements: &[(f32, f32, f32)] = match layout {
            LayerLayout::Pip => &[(0.62, -0.62, 0.33)],
            LayerLayout::SideBySide => &[(-0.5, 0.0, 0.5), (0.5, 0.0, 0.5)],
            LayerLayout::Three => &[(0.0, 0.5, 0.5), (-0.5, -0.5, 0.5), (0.5, -0.5, 0.5)],
            LayerLayout::Quad => &[
                (-0.5, 0.5, 0.5),
                (0.5, 0.5, 0.5),
                (-0.5, -0.5, 0.5),
                (0.5, -0.5, 0.5),
            ],
        };
        let mut available = snapshot.inputs.iter().filter(|candidate| {
            candidate.id != input.id
                && !input
                    .layers
                    .iter()
                    .any(|(_, layer)| layer.source == candidate.id)
        });
        for (layer_slot, &(pan_x, pan_y, zoom)) in LayerSlot::ALL.into_iter().zip(placements) {
            let Some(mut layer) = input
                .layers
                .get(layer_slot)
                .cloned()
                .or_else(|| available.next().map(|source| LayerConfig::new(source.id)))
            else {
                break;
            };
            layer.visible = true;
            layer.transform = Transform2D3D {
                pan_x,
                pan_y,
                zoom_x: zoom,
                zoom_y: zoom,
                ..Default::default()
            };
            self.core(CoreCommand::SetLayer {
                parent: input.id,
                layer_slot,
                layer: Some(layer),
            });
        }
    }

    fn input_dsp(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let audio = &input.audio;
        let (mut gain_db, mut balance, mut delay_ms) =
            (audio.gain_db, audio.balance, audio.delay_ms);
        if slider(
            ui,
            tr(Message::PanelSettingsGainDb),
            &mut gain_db,
            -24.0..=24.0,
        ) {
            self.core(CoreCommand::SetInputGainDb { id, gain_db });
        }
        if slider(
            ui,
            tr(Message::PanelSettingsBalance),
            &mut balance,
            -1.0..=1.0,
        ) {
            self.core(CoreCommand::SetInputBalance { id, balance });
        }
        if ui
            .add(egui::Slider::new(&mut delay_ms, 0..=500).text(tr(Message::PanelSettingsDelayMs)))
            .changed()
        {
            self.core(CoreCommand::SetInputAudioDelay { id, delay_ms });
        }
        let mut mode = audio.channel_mode.clone();
        if channel_mode(ui, &mut mode) && mode.validate().is_ok() {
            self.core(CoreCommand::SetInputAudioChannelMode { id, mode });
        }
        let mut dsp = audio.dsp;
        if dsp_fields(ui, &mut dsp) {
            self.core(CoreCommand::SetInputAudioDsp { id, dsp });
        }
    }

    pub(super) fn bus_dsp(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot, bus: AudioBusId) {
        let state = snapshot.audio.bus(bus);
        ui.heading(&state.name);
        let mut dsp = state.dsp;
        let mut gain_db = state.gain_db;
        if slider(
            ui,
            tr(Message::PanelSettingsGainDb),
            &mut gain_db,
            -24.0..=24.0,
        ) {
            self.core(CoreCommand::SetBusGainDb { bus, gain_db });
        }
        if dsp_fields(ui, &mut dsp) {
            self.core(CoreCommand::SetBusDsp { bus, dsp });
        }
    }
}

pub(super) fn panel_text(ui: &mut Ui, label: Message, value: &mut String) -> bool {
    let id = ui.make_persistent_id(label);
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(label));
        ui.add(egui::TextEdit::singleline(value).id(id)).changed()
    })
    .inner
}

pub(super) fn panel_input_name(snapshot: &StudioSnapshot, input: Option<InputId>) -> String {
    input.and_then(|id| snapshot.input_by_id(id)).map_or_else(
        || tr(Message::PanelNone).to_owned(),
        |input| format!("#{} {}", input.slot.get(), input.title),
    )
}

pub(super) fn panel_input_choice(
    ui: &mut Ui,
    label: Message,
    snapshot: &StudioSnapshot,
    input: &mut Option<InputId>,
    exclude: Option<InputId>,
) -> bool {
    panel_choice(
        ui,
        label,
        input,
        std::iter::once(None).chain(
            snapshot
                .inputs
                .iter()
                .map(|input| Some(input.id))
                .filter(|id| *id != exclude),
        ),
        |id| panel_input_name(snapshot, id),
    )
}

pub(super) fn panel_choice<T: Copy + PartialEq, Label: Into<egui::WidgetText>>(
    ui: &mut Ui,
    label: Message,
    value: &mut T,
    choices: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> Label,
) -> bool {
    let previous = *value;
    egui::ComboBox::new(label, tr(label))
        .selected_text(name(*value))
        .show_ui(ui, |ui| {
            for option in choices {
                ui.selectable_value(value, option, name(option));
            }
        });
    *value != previous
}

#[derive(Debug, Clone, Copy)]
enum LayerLayout {
    Pip,
    SideBySide,
    Three,
    Quad,
}

pub(crate) fn transform_fields(
    ui: &mut Ui,
    transform: &mut Transform2D3D,
    lock_aspect: bool,
) -> bool {
    let mut changed = slider(
        ui,
        tr(Message::PanelSettingsPanX),
        &mut transform.pan_x,
        -4.0..=4.0,
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsPanY),
        &mut transform.pan_y,
        -4.0..=4.0,
    );
    let previous_x = transform.zoom_x;
    if slider(
        ui,
        tr(Message::PanelSettingsZoomX),
        &mut transform.zoom_x,
        0.0..=10.0,
    ) {
        if lock_aspect {
            transform.zoom_y = if previous_x > 0.0 {
                (transform.zoom_y * transform.zoom_x / previous_x).clamp(0.0, 10.0)
            } else {
                transform.zoom_x
            };
        }
        changed = true;
    }
    if !lock_aspect {
        changed |= slider(
            ui,
            tr(Message::PanelSettingsZoomY),
            &mut transform.zoom_y,
            0.0..=10.0,
        );
    }
    changed |= slider(
        ui,
        tr(Message::PanelSettingsRotationX),
        &mut transform.rotation_x_deg,
        -360.0..=360.0,
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsRotationY),
        &mut transform.rotation_y_deg,
        -360.0..=360.0,
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsRotationZ),
        &mut transform.rotation_z_deg,
        -360.0..=360.0,
    );
    changed
}

pub(crate) fn crop_fields(ui: &mut Ui, crop: &mut CropRect) -> bool {
    let edge = CropRect::MAX_EDGE;
    let mut changed = slider(
        ui,
        tr(Message::PanelSettingsCropLeft),
        &mut crop.left,
        0.0..=(edge - crop.right).max(0.0),
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsCropRight),
        &mut crop.right,
        0.0..=(edge - crop.left).max(0.0),
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsCropTop),
        &mut crop.top,
        0.0..=(edge - crop.bottom).max(0.0),
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsCropBottom),
        &mut crop.bottom,
        0.0..=(edge - crop.top).max(0.0),
    );
    changed
}

fn channel_mode(ui: &mut Ui, mode: &mut AudioChannelMode) -> bool {
    let variants = [
        tr(Message::PanelSettingsStereo),
        tr(Message::PanelSettingsMonoSum),
        tr(Message::PanelSettingsLeftOnly),
        tr(Message::PanelSettingsRightOnly),
        tr(Message::PanelSettingsSwapLeftRight),
        tr(Message::PanelSettingsCustomMatrix),
    ];
    let current = match mode {
        AudioChannelMode::Stereo => 0,
        AudioChannelMode::MonoSum => 1,
        AudioChannelMode::LeftOnly => 2,
        AudioChannelMode::RightOnly => 3,
        AudioChannelMode::SwapLR => 4,
        AudioChannelMode::CustomMatrix(_) => 5,
    };
    let mut selected = current;
    egui::ComboBox::new(
        Message::PanelSettingsChannelMode,
        tr(Message::PanelSettingsChannelMode),
    )
    .selected_text(variants[current])
    .show_ui(ui, |ui| {
        for (index, label) in variants.into_iter().enumerate() {
            ui.selectable_value(&mut selected, index, label);
        }
    });
    let mut changed = selected != current;
    if changed {
        *mode = match selected {
            0 => AudioChannelMode::Stereo,
            1 => AudioChannelMode::MonoSum,
            2 => AudioChannelMode::LeftOnly,
            3 => AudioChannelMode::RightOnly,
            4 => AudioChannelMode::SwapLR,
            _ => AudioChannelMode::CustomMatrix(vec![
                ChannelMatrixEntry {
                    source_channel: 0,
                    dest_channel: 0,
                    gain: 1.0,
                },
                ChannelMatrixEntry {
                    source_channel: 1,
                    dest_channel: 1,
                    gain: 1.0,
                },
            ]),
        };
    }
    if let AudioChannelMode::CustomMatrix(matrix) = mode {
        changed |= matrix_fields(ui, matrix);
    }
    changed
}

fn matrix_fields(ui: &mut Ui, matrix: &mut Vec<ChannelMatrixEntry>) -> bool {
    let mut changed = false;
    let mut remove = None;
    egui::Grid::new("audio matrix").show(ui, |ui| {
        ui.label(tr(Message::PanelSettingsSource));
        ui.label(tr(Message::PanelSettingsDestination));
        ui.label(tr(Message::PanelSettingsGain));
        ui.end_row();
        for (index, route) in matrix.iter_mut().enumerate() {
            let mut source = route.source_channel + 1;
            let mut dest = route.dest_channel + 1;
            if ui
                .add(
                    egui::DragValue::new(&mut source)
                        .range(1..=16)
                        .prefix(tr(Message::PanelSettingsChannelPrefix)),
                )
                .changed()
            {
                route.source_channel = source - 1;
                changed = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut dest)
                        .range(1..=16)
                        .prefix(tr(Message::PanelSettingsChannelPrefix)),
                )
                .changed()
            {
                route.dest_channel = dest - 1;
                changed = true;
            }
            changed |= ui
                .add(
                    egui::DragValue::new(&mut route.gain)
                        .range(0.0..=2.0)
                        .speed(0.01),
                )
                .changed();
            if ui.button(tr(Message::PanelSettingsRemove)).clicked() {
                remove = Some(index);
            }
            ui.end_row();
        }
    });
    if let Some(index) = remove {
        matrix.remove(index);
        changed = true;
    }
    if ui.button(tr(Message::PanelSettingsAddRoute)).clicked()
        && let Some((source_channel, dest_channel)) = (0..16)
            .flat_map(|src| (0..16).map(move |dst| (src, dst)))
            .find(|&(src, dst)| {
                !matrix
                    .iter()
                    .any(|r| r.source_channel == src && r.dest_channel == dst)
            })
    {
        matrix.push(ChannelMatrixEntry {
            source_channel,
            dest_channel,
            gain: 1.0,
        });
        changed = true;
    }
    changed
}

fn dsp_fields(ui: &mut Ui, dsp: &mut AudioDspConfig) -> bool {
    ui.separator();
    let mut changed = ui
        .checkbox(
            &mut dsp.hpf_enabled,
            tr(Message::PanelSettingsHighPassFilter),
        )
        .changed();
    changed |= slider(
        ui,
        tr(Message::PanelSettingsHpfFrequency),
        &mut dsp.hpf_freq_hz,
        20.0..=500.0,
    );
    changed |= ui
        .checkbox(&mut dsp.eq_enabled, tr(Message::PanelSettingsEqualizer))
        .changed();
    changed |= slider(
        ui,
        tr(Message::PanelSettingsEqLow),
        &mut dsp.eq_low_gain_db,
        -18.0..=18.0,
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsEqMid),
        &mut dsp.eq_mid_gain_db,
        -18.0..=18.0,
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsEqHigh),
        &mut dsp.eq_high_gain_db,
        -18.0..=18.0,
    );
    changed |= ui
        .checkbox(&mut dsp.gate_enabled, tr(Message::PanelSettingsGate))
        .changed();
    changed |= slider(
        ui,
        tr(Message::PanelSettingsGateThreshold),
        &mut dsp.gate_threshold_db,
        -80.0..=0.0,
    );
    changed |= ui
        .checkbox(&mut dsp.comp_enabled, tr(Message::PanelSettingsCompressor))
        .changed();
    changed |= slider(
        ui,
        tr(Message::PanelSettingsCompressorThreshold),
        &mut dsp.comp_threshold_db,
        -60.0..=0.0,
    );
    changed |= slider(
        ui,
        tr(Message::PanelSettingsCompressorRatio),
        &mut dsp.comp_ratio,
        1.0..=20.0,
    );
    changed |= ui
        .checkbox(&mut dsp.limiter_enabled, tr(Message::PanelSettingsLimiter))
        .changed();
    changed |= slider(
        ui,
        tr(Message::PanelSettingsLimiterCeiling),
        &mut dsp.limiter_ceiling_db,
        -12.0..=0.0,
    );
    if ui.button(tr(Message::PanelSettingsResetDsp)).clicked() {
        *dsp = AudioDspConfig::default();
        changed = true;
    }
    changed && dsp.validate().is_ok()
}

pub(super) fn fit_choice(ui: &mut Ui, fit_mode: &mut AspectFitMode) -> bool {
    panel_choice(
        ui,
        Message::PanelSettingsAspectFit,
        fit_mode,
        [
            AspectFitMode::Letterbox,
            AspectFitMode::Cover,
            AspectFitMode::Stretch,
            AspectFitMode::PixelExact,
        ],
        |option| {
            tr(match option {
                AspectFitMode::Letterbox => Message::PanelSettingsLetterbox,
                AspectFitMode::Cover => Message::PanelSettingsCover,
                AspectFitMode::Stretch => Message::PanelSettingsStretch,
                AspectFitMode::PixelExact => Message::PanelSettingsPixelExact,
            })
        },
    )
}
