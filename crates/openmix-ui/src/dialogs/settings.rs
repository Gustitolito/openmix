use egui::Ui;
use openmix_core::{
    AspectFitMode, AudioBusId, AudioChannelMode, AudioDspConfig, ChannelMatrixEntry, CoreCommand,
    CropRect, InputCategory, InputId, InputRecord, LayerConfig, LayerSlot, StudioSnapshot,
    Transform2D3D,
};

use super::{input_choice, slider, text};
use crate::app::StudioApp;
use crate::backend::{ActiveModal, InputSettingsTab};
use crate::deck::choose;
use crate::palette::CATEGORIES;

impl StudioApp {
    pub(super) fn plugin_settings(&mut self, ui: &mut Ui) {
        ui.heading("Plugin Search Paths");
        for path in openmix_video::plugins::search_paths() {
            ui.monospace(path.display().to_string());
        }
        if ui.button("Rescan Plugins").clicked() {
            self.video(openmix_video::VideoCommand::RescanPlugins);
        }
        let status = self.backend.plugin_status();
        ui.separator();
        ui.heading("Loaded ABI v1 Plugins");
        if status.loaded.is_empty() {
            ui.label("No plugins loaded");
        } else {
            egui::Grid::new("plugins").striped(true).show(ui, |ui| {
                for heading in ["ID", "Name", "Version", "Protocol", "Capabilities"] {
                    ui.strong(heading);
                }
                ui.end_row();
                for plugin in status.loaded {
                    ui.label(plugin.id);
                    ui.label(plugin.display_name);
                    ui.label(plugin.version);
                    ui.label(format!("{:?}", plugin.protocol));
                    ui.monospace(format!("{:#010x}", plugin.capabilities));
                    ui.end_row();
                }
            });
        }
        if !status.diagnostics.is_empty() {
            ui.separator();
            ui.heading("Load Diagnostics");
            for diagnostic in status.diagnostics {
                ui.label(diagnostic.to_string());
            }
        }
        ui.separator();
        ui.heading("Discovered Sources");
        if status.sources.is_empty() {
            ui.label("No plugin sources discovered");
        }
        for source in status.sources {
            ui.label(format!(
                "{} ({:?}) - {}",
                source.name,
                source.protocol,
                openmix_video::redact_media_url(&source.url)
            ));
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
                (InputSettingsTab::General, "General"),
                (InputSettingsTab::Layers, "MultiView"),
                (InputSettingsTab::PositionCrop, "Position / Crop"),
                (InputSettingsTab::ColorCorrection, "Color Correction"),
                (InputSettingsTab::Keying, "Keying"),
                (InputSettingsTab::AudioDsp, "Audio DSP"),
            ] {
                ui.selectable_value(&mut tab, value, label);
            }
        });
        self.state.open_modal = Some(ActiveModal::InputSettings { input_id: id, tab });
        ui.separator();
        ui.push_id((id, tab as u8), |ui| match tab {
            InputSettingsTab::General => self.general(ui, input),
            InputSettingsTab::PositionCrop => self.position_crop(ui, input),
            InputSettingsTab::ColorCorrection => self.grading(ui, input),
            InputSettingsTab::Keying => self.keying(ui, input),
            InputSettingsTab::Layers => self.layers(ui, snapshot, input),
            InputSettingsTab::AudioDsp => self.input_dsp(ui, input),
        });
    }

    fn general(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let draft_id = ui.scope_id().with("input name draft");
        let mut draft = ui
            .data_mut(|data| data.get_temp::<(String, String)>(draft_id))
            .unwrap_or_else(|| (input.title.clone(), input.short_title.clone()));
        if text(ui, "Title", &mut draft.0) | text(ui, "Short title", &mut draft.1) {
            ui.data_mut(|data| data.insert_temp(draft_id, draft.clone()));
        }
        if ui.button("Apply titles").clicked()
            && self.core(CoreCommand::RenameInput {
                id,
                title: draft.0,
                short_title: Some(draft.1),
            })
        {
            ui.data_mut(|data| data.remove::<(String, String)>(draft_id));
        }
        let mut category = input.category;
        let categories = std::iter::once(InputCategory::None)
            .chain(CATEGORIES)
            .collect::<Vec<_>>();
        if choose(ui, "Category", &mut category, &categories) {
            self.core(CoreCommand::SetInputCategory { id, category });
        }
        let mut fit_mode = input.fit_mode;
        if choose(
            ui,
            "Aspect fit",
            &mut fit_mode,
            &[
                AspectFitMode::Letterbox,
                AspectFitMode::Cover,
                AspectFitMode::Stretch,
                AspectFitMode::PixelExact,
            ],
        ) {
            self.core(CoreCommand::SetInputFitMode { id, fit_mode });
        }
        let playback = &input.playback;
        let (mut auto_play, mut auto_restart, mut auto_pause_out) = (
            playback.auto_play_on_transition,
            playback.auto_restart_on_transition,
            playback.auto_pause_on_transition_out,
        );
        let mut changed = ui
            .checkbox(&mut auto_play, "Auto-play on transition")
            .changed();
        changed |= ui
            .checkbox(&mut auto_restart, "Auto-restart on transition")
            .changed();
        changed |= ui
            .checkbox(&mut auto_pause_out, "Auto-pause on transition out")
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
        if ui.checkbox(&mut enabled, "Loop").changed() {
            self.core(CoreCommand::SetInputLoop { id, enabled });
        }
    }

    fn position_crop(&mut self, ui: &mut Ui, input: &InputRecord) {
        let id = input.id;
        let mut transform = input.transform;
        let mut crop = input.crop;
        ui.checkbox(&mut self.lock_aspect, "Lock aspect");
        if transform_fields(ui, &mut transform, self.lock_aspect) {
            self.core(CoreCommand::SetInputTransform { id, transform });
        }
        ui.separator();
        if crop_fields(ui, &mut crop) {
            self.core(CoreCommand::SetInputCrop { id, crop });
        }
        if ui.button("Reset").clicked() {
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
            .checkbox(&mut config.enabled, "Enable color correction")
            .changed();
        for (label, channels, range) in [
            ("Lift", &mut config.lift, -1.0..=1.0),
            ("Gamma", &mut config.gamma, 0.1..=4.0),
            ("Gain", &mut config.gain, 0.0..=4.0),
        ] {
            ui.push_id(label, |ui| {
                ui.label(label);
                for (channel, value) in ["Red", "Green", "Blue"].into_iter().zip(channels) {
                    changed |= slider(ui, channel, value, range.clone());
                }
            });
        }
        changed |= slider(ui, "Brightness", &mut config.brightness, -1.0..=1.0);
        changed |= slider(ui, "Contrast", &mut config.contrast, 0.0..=4.0);
        changed |= slider(ui, "Saturation", &mut config.saturation, 0.0..=4.0);
        changed |= slider(ui, "Hue", &mut config.hue_deg, -180.0..=180.0);
        if ui.button("Reset").clicked() {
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
            .checkbox(&mut chroma.enabled, "Enable Chroma Key")
            .changed();
        ui.horizontal(|ui| {
            ui.label("Key color");
            chroma_changed |= ui
                .color_edit_button_srgb(&mut chroma.key_color_rgb)
                .changed();
            if ui.button("Pick from Preview").clicked() {
                self.backend.request_preview_color(id);
            }
        });
        chroma_changed |= slider(ui, "Similarity", &mut chroma.similarity, 0.0..=1.0);
        chroma_changed |= slider(ui, "Chroma smoothness", &mut chroma.smoothness, 0.0..=1.0);
        chroma_changed |= slider(
            ui,
            "Spill suppression",
            &mut chroma.spill_suppression,
            0.0..=1.0,
        );
        ui.separator();
        let mut luma_changed = ui.checkbox(&mut luma.enabled, "Enable Luma Key").changed();
        luma_changed |= slider(
            ui,
            "Minimum",
            &mut luma.threshold_min,
            0.0..=luma.threshold_max,
        );
        luma_changed |= slider(
            ui,
            "Maximum",
            &mut luma.threshold_max,
            luma.threshold_min..=1.0,
        );
        luma_changed |= slider(ui, "Luma smoothness", &mut luma.smoothness, 0.0..=1.0);
        luma_changed |= ui.checkbox(&mut luma.invert, "Invert Luma Key").changed();
        if ui.button("Reset").clicked() {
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
                (LayerLayout::SideBySide, "Side-by-Side"),
                (LayerLayout::Three, "3-Up"),
                (LayerLayout::Quad, "Quad"),
            ] {
                if ui.button(label).clicked() {
                    self.layer_layout(snapshot, input, layout);
                }
            }
        });
        for slot in LayerSlot::ALL {
            ui.push_id(slot, |ui| {
                ui.collapsing(format!("Layer {}", slot.index() + 1), |ui| {
                    self.layer(ui, snapshot, input, slot);
                });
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
        if input_choice(ui, "Source", snapshot, &mut source, Some(parent)) {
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
        if ui.checkbox(&mut layer.visible, "Visible").changed() {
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
        let mut changed = slider(ui, "Opacity", &mut layer.opacity, 0.0..=1.0);
        changed |= ui.checkbox(&mut layer.border.enabled, "Border").changed();
        if layer.border.enabled {
            changed |= slider(ui, "Thickness", &mut layer.border.thickness_px, 0.0..=200.0);
            changed |= slider(
                ui,
                "Corner radius",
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
        if slider(ui, "Gain (dB)", &mut gain_db, -24.0..=24.0) {
            self.core(CoreCommand::SetInputGainDb { id, gain_db });
        }
        if slider(ui, "Balance", &mut balance, -1.0..=1.0) {
            self.core(CoreCommand::SetInputBalance { id, balance });
        }
        if ui
            .add(egui::Slider::new(&mut delay_ms, 0..=500).text("Delay (ms)"))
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
        if slider(ui, "Gain (dB)", &mut gain_db, -24.0..=24.0) {
            self.core(CoreCommand::SetBusGainDb { bus, gain_db });
        }
        if dsp_fields(ui, &mut dsp) {
            self.core(CoreCommand::SetBusDsp { bus, dsp });
        }
    }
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
    let mut changed = slider(ui, "Pan X", &mut transform.pan_x, -4.0..=4.0);
    changed |= slider(ui, "Pan Y", &mut transform.pan_y, -4.0..=4.0);
    let previous_x = transform.zoom_x;
    if slider(ui, "Zoom X", &mut transform.zoom_x, 0.0..=10.0) {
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
        changed |= slider(ui, "Zoom Y", &mut transform.zoom_y, 0.0..=10.0);
    }
    changed |= slider(
        ui,
        "Rotation X",
        &mut transform.rotation_x_deg,
        -360.0..=360.0,
    );
    changed |= slider(
        ui,
        "Rotation Y",
        &mut transform.rotation_y_deg,
        -360.0..=360.0,
    );
    changed |= slider(
        ui,
        "Rotation Z",
        &mut transform.rotation_z_deg,
        -360.0..=360.0,
    );
    changed
}

pub(crate) fn crop_fields(ui: &mut Ui, crop: &mut CropRect) -> bool {
    let edge = CropRect::MAX_EDGE;
    let mut changed = slider(
        ui,
        "Crop left",
        &mut crop.left,
        0.0..=(edge - crop.right).max(0.0),
    );
    changed |= slider(
        ui,
        "Crop right",
        &mut crop.right,
        0.0..=(edge - crop.left).max(0.0),
    );
    changed |= slider(
        ui,
        "Crop top",
        &mut crop.top,
        0.0..=(edge - crop.bottom).max(0.0),
    );
    changed |= slider(
        ui,
        "Crop bottom",
        &mut crop.bottom,
        0.0..=(edge - crop.top).max(0.0),
    );
    changed
}

fn channel_mode(ui: &mut Ui, mode: &mut AudioChannelMode) -> bool {
    let variants = [
        "Stereo",
        "Mono sum",
        "Left only",
        "Right only",
        "Swap L/R",
        "Custom matrix",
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
    egui::ComboBox::from_label("Channel mode")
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
        ui.label("Source");
        ui.label("Destination");
        ui.label("Gain");
        ui.end_row();
        for (index, route) in matrix.iter_mut().enumerate() {
            let mut source = route.source_channel + 1;
            let mut dest = route.dest_channel + 1;
            if ui
                .add(
                    egui::DragValue::new(&mut source)
                        .range(1..=16)
                        .prefix("Ch "),
                )
                .changed()
            {
                route.source_channel = source - 1;
                changed = true;
            }
            if ui
                .add(egui::DragValue::new(&mut dest).range(1..=16).prefix("Ch "))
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
            if ui.button("Remove").clicked() {
                remove = Some(index);
            }
            ui.end_row();
        }
    });
    if let Some(index) = remove {
        matrix.remove(index);
        changed = true;
    }
    if ui.button("Add route").clicked()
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
        .checkbox(&mut dsp.hpf_enabled, "High-pass filter")
        .changed();
    changed |= slider(ui, "HPF frequency (Hz)", &mut dsp.hpf_freq_hz, 20.0..=500.0);
    changed |= ui.checkbox(&mut dsp.eq_enabled, "Equalizer").changed();
    changed |= slider(ui, "Low (dB)", &mut dsp.eq_low_gain_db, -18.0..=18.0);
    changed |= slider(ui, "Mid (dB)", &mut dsp.eq_mid_gain_db, -18.0..=18.0);
    changed |= slider(ui, "High (dB)", &mut dsp.eq_high_gain_db, -18.0..=18.0);
    changed |= ui.checkbox(&mut dsp.gate_enabled, "Gate").changed();
    changed |= slider(
        ui,
        "Gate threshold (dB)",
        &mut dsp.gate_threshold_db,
        -80.0..=0.0,
    );
    changed |= ui.checkbox(&mut dsp.comp_enabled, "Compressor").changed();
    changed |= slider(
        ui,
        "Compressor threshold (dB)",
        &mut dsp.comp_threshold_db,
        -60.0..=0.0,
    );
    changed |= slider(ui, "Compressor ratio", &mut dsp.comp_ratio, 1.0..=20.0);
    changed |= ui.checkbox(&mut dsp.limiter_enabled, "Limiter").changed();
    changed |= slider(
        ui,
        "Limiter ceiling (dB)",
        &mut dsp.limiter_ceiling_db,
        -12.0..=0.0,
    );
    if ui.button("Reset DSP").clicked() {
        *dsp = AudioDspConfig::default();
        changed = true;
    }
    changed && dsp.validate().is_ok()
}
