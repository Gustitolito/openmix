//! Versioned, deterministic JSON & TOML preset persistence and transactional
//! preset validation.

mod migrate;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::audio::{
    AudioBusId, AudioBusRouting, AudioChannelMode, AudioControlState, AudioDspConfig,
    InputAudioState,
};
use crate::error::CoreError;
use crate::graph;
use crate::ids::{InputId, MixId, OverlayChannel, ProductionSettings, SlotNumber, StingerSlot};
use crate::input::{
    InputCategory, InputDynamicFields, InputRecord, InputSourceConfig, PlaybackState, SourceHealth,
};
use crate::num::canonical_zero;
use crate::outputs::{DynamicSlotsState, OutputRoutingSource, OutputsState};
use crate::overlay::{OverlayChannelState, OverlayLayout};
use crate::snapshot::StudioSnapshot;
use crate::switcher::{MixBusState, TransitionBankState, TransitionKind};
use crate::validate::{duration_ms, finite};
use crate::visual::{
    AspectFitMode, ChromaKeyConfig, ColorCorrectionConfig, CropRect, LayerStack, LumaKeyConfig,
    Transform2D3D,
};

/// Required value of `PresetMetadata::format`.
pub const PRESET_FORMAT_ID: &str = "openmix-preset";
/// Current (maximum supported) preset schema version.
pub const PRESET_SCHEMA_VERSION: u32 = 1;
/// Oldest preset schema accepted by the loader.
pub const MIN_SUPPORTED_PRESET_SCHEMA_VERSION: u32 = 1;

/// Schema changes performed while loading a preset, in application order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetMigrationReport {
    pub source_schema_version: u32,
    pub target_schema_version: u32,
    pub steps_applied: Vec<String>,
    pub normalized_legacy_fields: Vec<String>,
}

/// A validated, canonical preset and its migration report.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedPreset {
    pub preset: StudioPreset,
    pub report: PresetMigrationReport,
}

/// On-disk preset encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresetFormat {
    Json,
    Toml,
}

/// Preset header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetMetadata {
    /// Must equal `"openmix-preset"`.
    pub format: String,
    /// Currently `1`.
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    /// E.g. `"openmix-core 0.1.0"`.
    pub created_with: String,
}

/// Persisted playback preferences (excludes ephemeral playhead position & state).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackPreset {
    pub loop_enabled: bool,
    pub playback_rate: f32,
    pub mark_in_ms: Option<u64>,
    pub mark_out_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_segments: Vec<crate::trim::SkipSegment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<crate::trim::CuePoint>,
    pub auto_play_on_transition: bool,
    pub auto_restart_on_transition: bool,
    pub auto_pause_on_transition_out: bool,
}

/// Persisted per-input audio configuration (excludes derived `effective_on_air`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputAudioPreset {
    pub has_audio: bool,
    pub volume: f32,
    pub gain_db: f32,
    pub balance: f32,
    pub muted: bool,
    pub solo: bool,
    pub solo_pfl: bool,
    pub auto_mix: bool,
    pub buses: AudioBusRouting,
    pub delay_ms: u16,
    pub channel_mode: AudioChannelMode,
    pub dsp: AudioDspConfig,
}

/// Persisted input configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputPreset {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ptz: Option<crate::PtzConfig>,
    pub id: InputId,
    pub slot: SlotNumber,
    pub title: String,
    pub short_title: String,
    pub category: InputCategory,
    pub source: InputSourceConfig,
    pub playback: PlaybackPreset,
    pub transform: Transform2D3D,
    pub crop: CropRect,
    pub fit_mode: AspectFitMode,
    pub chroma_key: ChromaKeyConfig,
    pub luma_key: LumaKeyConfig,
    pub color_correction: ColorCorrectionConfig,
    pub layers: LayerStack,
    pub dynamic_fields: InputDynamicFields,
    #[serde(default)]
    pub title_config: crate::TitleConfig,
    pub audio: InputAudioPreset,
}

/// Persisted Program / Preview assignment of one mix bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MixBusPreset {
    pub id: MixId,
    pub program: Option<InputId>,
    pub preview: Option<InputId>,
}

/// Persisted switcher configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitcherPreset {
    pub mixes: [MixBusPreset; 4],
    pub ftb_duration_ms: u32,
    pub ftb_mute_master_audio: bool,
}

/// Persisted overlay channel configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayPreset {
    pub channel: OverlayChannel,
    pub effect: TransitionKind,
    pub duration_ms: u32,
    pub is_stinger: bool,
    pub stinger_slot: Option<StingerSlot>,
    pub layout: OverlayLayout,
    pub auto_off_ms: Option<u32>,
}

/// Persisted stream channel configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamChannelPreset {
    pub channel: u8,
    pub profile_name: String,
    pub destination_label: String,
}

/// Persisted output configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputsConfigPreset {
    #[serde(default, skip_serializing_if = "crate::DualCanvasConfig::is_default")]
    pub dual_canvas: crate::DualCanvasConfig,
    #[serde(default)]
    pub external_source: OutputRoutingSource,
    #[serde(default = "crate::outputs::camera_name")]
    pub virtual_camera_name: String,
    pub recording_profile: String,
    pub dual_record: bool,
    pub stream_channels: [StreamChannelPreset; 3],
    pub iso_recorder_inputs: Vec<InputId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_buses: Vec<AudioBusId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub per_input_audio_buses: BTreeMap<String, Vec<AudioBusId>>,
    #[serde(default, skip_serializing_if = "crate::MultiviewConfig::is_default")]
    pub multiview: crate::MultiviewConfig,
    pub fullscreen_source_1: OutputRoutingSource,
    pub fullscreen_source_2: OutputRoutingSource,
    #[serde(default)]
    pub fullscreen_monitor_1: Option<usize>,
    #[serde(default)]
    pub fullscreen_monitor_2: Option<usize>,
}

/// Persistent replay preferences. Rolling media and marks belong to a single session.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayPreset {
    pub config: crate::ReplayConfig,
    pub selected_channel: crate::ReplayChannel,
    pub selected_bank: u8,
}

/// Complete persisted studio production.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudioPreset {
    #[serde(default, skip_serializing_if = "crate::CaptionConfig::is_default")]
    pub captions: crate::CaptionConfig,
    #[serde(default)]
    pub replay: ReplayPreset,
    pub metadata: PresetMetadata,
    pub production: ProductionSettings,
    /// Strictly ordered by `SlotNumber` `1..=N`.
    pub inputs: Vec<InputPreset>,
    #[serde(default)]
    pub data_sources: Vec<crate::DataSourcePreset>,
    #[serde(default)]
    pub data_bindings: Vec<crate::DataFieldBinding>,
    pub switcher: SwitcherPreset,
    pub overlays: [OverlayPreset; 4],
    /// Configured channels 5 through 8, keyed by channel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extended_overlays: Vec<OverlayPreset>,
    pub transitions: TransitionBankState,
    pub audio: AudioControlState,
    pub dynamic_slots: DynamicSlotsState,
    pub outputs_config: OutputsConfigPreset,
    #[serde(
        default,
        skip_serializing_if = "crate::rundown::RundownDefinition::is_default"
    )]
    pub rundown: crate::RundownDefinition,
    #[serde(
        default,
        skip_serializing_if = "crate::auto_switch::AutoSwitchConfig::is_default"
    )]
    pub auto_switch: crate::AutoSwitchConfig,
    #[serde(default, skip_serializing_if = "crate::AutomationConfig::is_default")]
    pub automation: crate::AutomationConfig,
}

impl StudioPreset {
    fn canonicalize_extensions(&mut self) {
        for input in &mut self.inputs {
            input.audio.dsp.normalize_eq_sync(None);
        }
        for bus in &mut self.audio.buses {
            bus.dsp.normalize_eq_sync(None);
        }

        self.extended_overlays
            .retain(|overlay| !overlay_is_default(overlay));
        self.extended_overlays
            .sort_by_key(|overlay| overlay.channel.index());
        self.transitions.canonicalize_extended_stingers();
    }

    /// Pure snapshot-to-preset conversion usable by lock-free readers (`openmix-ui`,
    /// `openmix-api`) holding only `Arc<StudioSnapshot>`, without locking `StudioEngine`.
    #[must_use]
    pub fn from_snapshot(
        snapshot: &StudioSnapshot,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        let main_ftb = &snapshot.mix(MixId::Main).fade_to_black;
        let outputs = &snapshot.outputs;
        Self {
            metadata: PresetMetadata {
                format: PRESET_FORMAT_ID.to_owned(),
                schema_version: PRESET_SCHEMA_VERSION,
                name: name.into(),
                description: description.into(),
                created_with: format!("openmix-core {}", env!("CARGO_PKG_VERSION")),
            },
            production: snapshot.production.clone(),
            replay: ReplayPreset {
                config: snapshot.replay.config.clone(),
                selected_channel: snapshot.replay.selected_channel,
                selected_bank: snapshot.replay.selected_bank,
            },
            data_sources: snapshot
                .data_sources
                .iter()
                .map(crate::DataSourcePreset::from)
                .collect(),
            data_bindings: snapshot.data_bindings.clone(),
            inputs: snapshot
                .inputs
                .iter()
                .map(|record| input_to_preset(record))
                .collect(),
            switcher: SwitcherPreset {
                mixes: snapshot.mixes.clone().map(|mix| MixBusPreset {
                    id: mix.id,
                    program: mix.program,
                    preview: mix.preview,
                }),
                ftb_duration_ms: main_ftb.duration_ms,
                ftb_mute_master_audio: main_ftb.mute_master_audio,
            },
            overlays: std::array::from_fn(|index| overlay_preset(&snapshot.overlays[index])),
            extended_overlays: snapshot.overlays[4..]
                .iter()
                .map(overlay_preset)
                .filter(|overlay| !overlay_is_default(overlay))
                .collect(),
            transitions: {
                let mut transitions = snapshot.transitions.clone();
                transitions.canonicalize_extended_stingers();
                transitions
            },
            audio: snapshot.audio.clone(),
            dynamic_slots: snapshot.dynamic_slots.clone(),
            outputs_config: OutputsConfigPreset {
                external_source: outputs.external.source,
                virtual_camera_name: outputs.external.virtual_camera_name.clone(),
                recording_profile: outputs.recording.profile_name.clone(),
                dual_record: outputs.recording.dual_record,
                stream_channels: outputs.streaming.channels.clone().map(|channel| {
                    StreamChannelPreset {
                        channel: channel.channel,
                        profile_name: channel.profile_name,
                        destination_label: channel.destination_label,
                    }
                }),
                iso_recorder_inputs: outputs.iso_recorder.selected_inputs.clone(),
                audio_buses: outputs.iso_recorder.audio_buses.clone(),
                per_input_audio_buses: outputs.iso_recorder.per_input_audio_buses.clone(),
                multiview: outputs.multiview.clone(),
                dual_canvas: outputs.dual_canvas.clone(),
                fullscreen_source_1: outputs.fullscreen.source_1,
                fullscreen_source_2: outputs.fullscreen.source_2,
                fullscreen_monitor_1: outputs.fullscreen.monitor_1,
                fullscreen_monitor_2: outputs.fullscreen.monitor_2,
            },
            captions: snapshot.captions.config.clone(),
            rundown: (*snapshot.rundown.definition).clone(),
            auto_switch: snapshot.auto_switch.config.clone(),
            automation: snapshot.automation.clone(),
        }
    }

    /// Runs every header, structural, bound, referential, and acyclicity check that
    /// `CoreCommand::LoadPreset` performs, without touching any engine.
    pub fn validate(&self) -> Result<(), CoreError> {
        build_state(self.clone()).map(|_| ())
    }

    /// Validates every `f32` is finite and normalizes `-0.0` to `+0.0` in place.
    pub fn canonicalize_floats(&mut self) -> Result<(), CoreError> {
        visit_floats(self, &mut |field, value| {
            finite(field, *value)?;
            *value = canonical_zero(*value);
            Ok(())
        })
    }
}

fn input_to_preset(record: &InputRecord) -> InputPreset {
    let playback = &record.playback;
    let audio = &record.audio;
    InputPreset {
        id: record.id,
        slot: record.slot,
        title: record.title.clone(),
        short_title: record.short_title.clone(),
        category: record.category,
        ptz: record.ptz.clone(),
        source: record.source.clone(),
        playback: PlaybackPreset {
            loop_enabled: playback.loop_enabled,
            playback_rate: playback.playback_rate,
            mark_in_ms: playback.mark_in_ms,
            mark_out_ms: playback.mark_out_ms,
            skip_segments: playback.skip_segments.clone(),
            cues: playback.cues.clone(),
            auto_play_on_transition: playback.auto_play_on_transition,
            auto_restart_on_transition: playback.auto_restart_on_transition,
            auto_pause_on_transition_out: playback.auto_pause_on_transition_out,
        },
        transform: record.transform,
        crop: record.crop,
        fit_mode: record.fit_mode,
        chroma_key: record.chroma_key,
        luma_key: record.luma_key,
        color_correction: record.color_correction,
        layers: record.layers.clone(),
        dynamic_fields: record.dynamic_fields.clone(),
        title_config: record.title_config.clone(),
        audio: InputAudioPreset {
            has_audio: audio.has_audio,
            volume: audio.volume,
            gain_db: audio.gain_db,
            balance: audio.balance,
            muted: audio.muted,
            solo: audio.solo,
            solo_pfl: audio.solo_pfl,
            auto_mix: audio.auto_mix,
            buses: audio.buses,
            delay_ms: audio.delay_ms,
            channel_mode: audio.channel_mode.clone(),
            dsp: audio.dsp,
        },
    }
}

pub(crate) fn preset_to_input(preset: InputPreset) -> InputRecord {
    let mut playback = PlaybackState::for_source(&preset.source);
    playback.loop_enabled = preset.playback.loop_enabled;
    playback.playback_rate = preset.playback.playback_rate;
    playback.mark_in_ms = preset.playback.mark_in_ms;
    playback.mark_out_ms = preset.playback.mark_out_ms;
    playback.skip_segments = preset.playback.skip_segments;
    playback.cues = preset.playback.cues;
    playback.auto_play_on_transition = preset.playback.auto_play_on_transition;
    playback.auto_restart_on_transition = preset.playback.auto_restart_on_transition;
    playback.auto_pause_on_transition_out = preset.playback.auto_pause_on_transition_out;
    playback.reset_ephemeral(&preset.source);
    InputRecord {
        id: preset.id,
        slot: preset.slot,
        title: preset.title,
        short_title: preset.short_title,
        category: preset.category,
        ptz: preset.ptz,
        ptz_status: crate::PtzRuntimeStatus::default(),
        source: preset.source,
        playback,
        health: SourceHealth::Ready,
        transform: preset.transform,
        crop: preset.crop,
        fit_mode: preset.fit_mode,
        chroma_key: preset.chroma_key,
        luma_key: preset.luma_key,
        color_correction: preset.color_correction,
        layers: preset.layers,
        dynamic_fields: preset.dynamic_fields,
        title_config: preset.title_config,
        audio: InputAudioState::from(preset.audio),
    }
}

type FloatVisitor<'a> = dyn FnMut(&'static str, &mut f32) -> Result<(), CoreError> + 'a;

fn visit_transform(t: &mut Transform2D3D, f: &mut FloatVisitor<'_>) -> Result<(), CoreError> {
    f("pan_x", &mut t.pan_x)?;
    f("pan_y", &mut t.pan_y)?;
    f("zoom_x", &mut t.zoom_x)?;
    f("zoom_y", &mut t.zoom_y)?;
    f("rotation_x_deg", &mut t.rotation_x_deg)?;
    f("rotation_y_deg", &mut t.rotation_y_deg)?;
    f("rotation_z_deg", &mut t.rotation_z_deg)
}

fn visit_crop(c: &mut CropRect, f: &mut FloatVisitor<'_>) -> Result<(), CoreError> {
    f("crop.left", &mut c.left)?;
    f("crop.top", &mut c.top)?;
    f("crop.right", &mut c.right)?;
    f("crop.bottom", &mut c.bottom)
}

fn visit_dsp(d: &mut AudioDspConfig, f: &mut FloatVisitor<'_>) -> Result<(), CoreError> {
    f("hpf_freq_hz", &mut d.hpf_freq_hz)?;
    f("eq_low_gain_db", &mut d.eq_low_gain_db)?;
    f("eq_mid_gain_db", &mut d.eq_mid_gain_db)?;
    f("eq_high_gain_db", &mut d.eq_high_gain_db)?;
    f("gate_threshold_db", &mut d.gate_threshold_db)?;
    f("comp_threshold_db", &mut d.comp_threshold_db)?;
    f("comp_ratio", &mut d.comp_ratio)?;
    f("limiter_ceiling_db", &mut d.limiter_ceiling_db)?;
    for b in &mut d.pro.eq_bands {
        f("eq.freq_hz", &mut b.freq_hz)?;
        f("eq.q", &mut b.q)?;
        f("eq.gain_db", &mut b.gain_db)?;
    }
    f("gate_hysteresis_db", &mut d.pro.gate_hysteresis_db)?;
    f("gate_attack_ms", &mut d.pro.gate_attack_ms)?;
    f("gate_hold_ms", &mut d.pro.gate_hold_ms)?;
    f("gate_release_ms", &mut d.pro.gate_release_ms)?;
    f("gate_range_db", &mut d.pro.gate_range_db)?;
    f("comp_knee_db", &mut d.pro.comp_knee_db)?;
    f("comp_attack_ms", &mut d.pro.comp_attack_ms)?;
    f("comp_release_ms", &mut d.pro.comp_release_ms)?;
    f("comp_makeup_db", &mut d.pro.comp_makeup_db)?;
    f("limiter_lookahead_ms", &mut d.pro.limiter_lookahead_ms)?;
    f("limiter_release_ms", &mut d.pro.limiter_release_ms)?;
    f("freq_hz", &mut d.pro.deesser.freq_hz)?;
    f("q", &mut d.pro.deesser.q)?;
    f("threshold_db", &mut d.pro.deesser.threshold_db)?;
    f("max_reduction_db", &mut d.pro.deesser.max_reduction_db)?;
    f("attack_ms", &mut d.pro.deesser.attack_ms)?;
    f("release_ms", &mut d.pro.deesser.release_ms)?;
    Ok(())
}

fn visit_input(input: &mut InputPreset, f: &mut FloatVisitor<'_>) -> Result<(), CoreError> {
    if let Some(ptz) = &mut input.ptz {
        f("ptz.default_speed", &mut ptz.default_speed)?;
        for preset in &mut ptz.presets {
            f("ptz.preset.pan", &mut preset.pan)?;
            f("ptz.preset.tilt", &mut preset.tilt)?;
            f("ptz.preset.zoom", &mut preset.zoom)?;
            f("ptz.preset.recall_speed", &mut preset.recall_speed)?;
        }
    }
    f("playback_rate", &mut input.playback.playback_rate)?;
    visit_transform(&mut input.transform, f)?;
    visit_crop(&mut input.crop, f)?;
    let style = &mut input.title_config.typography;
    f("font_scale", &mut style.font_scale)?;
    f("offset_x", &mut style.offset_x)?;
    f("offset_y", &mut style.offset_y)?;
    f(
        "ticker_speed_px_per_sec",
        &mut input.title_config.animation.ticker_speed_px_per_sec,
    )?;
    let chroma = &mut input.chroma_key;
    f("chroma_key.similarity", &mut chroma.similarity)?;
    f("chroma_key.smoothness", &mut chroma.smoothness)?;
    f(
        "chroma_key.spill_suppression",
        &mut chroma.spill_suppression,
    )?;
    let luma = &mut input.luma_key;
    f("luma_key.threshold_min", &mut luma.threshold_min)?;
    f("luma_key.threshold_max", &mut luma.threshold_max)?;
    f("luma_key.smoothness", &mut luma.smoothness)?;
    let cc = &mut input.color_correction;
    for value in &mut cc.lift {
        f("color_correction.lift", value)?;
    }
    for value in &mut cc.gamma {
        f("color_correction.gamma", value)?;
    }
    for value in &mut cc.gain {
        f("color_correction.gain", value)?;
    }
    f("color_correction.brightness", &mut cc.brightness)?;
    f("color_correction.contrast", &mut cc.contrast)?;
    f("color_correction.saturation", &mut cc.saturation)?;
    f("color_correction.hue_deg", &mut cc.hue_deg)?;
    for layer in input.layers.slots.iter_mut().flatten() {
        f("opacity", &mut layer.opacity)?;
        visit_transform(&mut layer.transform, f)?;
        visit_crop(&mut layer.crop, f)?;
        f("border.thickness_px", &mut layer.border.thickness_px)?;
        f(
            "border.corner_radius_px",
            &mut layer.border.corner_radius_px,
        )?;
    }
    let audio = &mut input.audio;
    f("volume", &mut audio.volume)?;
    f("gain_db", &mut audio.gain_db)?;
    f("balance", &mut audio.balance)?;
    if let AudioChannelMode::CustomMatrix(entries) = &mut audio.channel_mode {
        for entry in entries {
            f("matrix_gain", &mut entry.gain)?;
        }
    }
    visit_dsp(&mut audio.dsp, f)
}

pub(crate) fn overlay_preset(overlay: &OverlayChannelState) -> OverlayPreset {
    OverlayPreset {
        channel: overlay.channel,
        effect: overlay.effect,
        duration_ms: overlay.duration_ms,
        is_stinger: overlay.is_stinger,
        stinger_slot: overlay.stinger_slot,
        layout: overlay.layout,
        auto_off_ms: overlay.auto_off_ms,
    }
}

fn overlay_is_default(overlay: &OverlayPreset) -> bool {
    *overlay == overlay_preset(&OverlayChannelState::new(overlay.channel))
}

fn visit_floats(preset: &mut StudioPreset, f: &mut FloatVisitor<'_>) -> Result<(), CoreError> {
    f(
        "captions.vad_threshold_db",
        &mut preset.captions.vad_threshold_db,
    )?;
    f(
        "captions.style.background_opacity",
        &mut preset.captions.style.background_opacity,
    )?;
    f(
        "captions.style.custom_y_pct",
        &mut preset.captions.style.custom_y_pct,
    )?;
    f(
        "captions.style.safe_margin_pct",
        &mut preset.captions.style.safe_margin_pct,
    )?;
    for framing in preset
        .outputs_config
        .dual_canvas
        .input_framings
        .values_mut()
    {
        visit_transform(&mut framing.transform, f)?;
        visit_crop(&mut framing.crop, f)?;
    }
    f("default_speed", &mut preset.replay.config.default_speed)?;
    for input in &mut preset.inputs {
        visit_input(input, f)?;
    }
    for overlay in preset
        .overlays
        .iter_mut()
        .chain(&mut preset.extended_overlays)
    {
        visit_transform(&mut overlay.layout.transform, f)?;
        visit_crop(&mut overlay.layout.crop, f)?;
    }
    for stinger in preset.transitions.stored_stingers_mut() {
        f("cut_point", &mut stinger.cut_point)?;
    }
    for bus in &mut preset.audio.buses {
        f("volume", &mut bus.volume)?;
        f("gain_db", &mut bus.gain_db)?;
        visit_dsp(&mut bus.dsp, f)?;
    }
    let auto = &mut preset.auto_switch;
    f(
        "auto_switch.activation_threshold_db",
        &mut auto.activation_threshold_db,
    )?;
    f(
        "auto_switch.release_hysteresis_db",
        &mut auto.release_hysteresis_db,
    )?;
    f(
        "auto_switch.dominance_margin_db",
        &mut auto.dominance_margin_db,
    )?;
    for rule in &mut auto.speakers {
        f("auto_switch.speakers.weight_db", &mut rule.weight_db)?;
        if let Some(db) = &mut rule.threshold_override_db {
            f("auto_switch.speakers.threshold_override_db", db)?;
        }
    }
    for rule in &mut preset.audio.ducking.rules {
        f("threshold_db", &mut rule.threshold_db)?;
        f("duck_amount_db", &mut rule.duck_amount_db)?;
        f("attack_ms", &mut rule.attack_ms)?;
        f("hold_ms", &mut rule.hold_ms)?;
        f("release_ms", &mut rule.release_ms)?;
    }
    f("target_lufs", &mut preset.audio.loudness_target.target_lufs)?;
    f(
        "true_peak_ceiling_dbtp",
        &mut preset.audio.loudness_target.true_peak_ceiling_dbtp,
    )?;
    f(
        "tolerance_lu",
        &mut preset.audio.loudness_target.tolerance_lu,
    )?;
    f("headphones.volume", &mut preset.audio.headphones.volume)
}

/// Serializes a preset deterministically (byte-identical for logically equal presets).
/// Every `f32` must be finite; `-0.0` is normalized to `+0.0`.
pub fn serialize_preset(preset: &StudioPreset, format: PresetFormat) -> Result<String, CoreError> {
    let mut canonical = preset.clone();
    canonical.canonicalize_floats()?;
    check_overlay_configs(&canonical)?;
    canonical.transitions.validate()?;
    canonical.canonicalize_extensions();
    let result = match format {
        PresetFormat::Json => serde_json::to_string_pretty(&canonical).map_err(|e| e.to_string()),
        PresetFormat::Toml => toml::to_string_pretty(&canonical).map_err(|e| e.to_string()),
    };
    result.map_err(|message| CoreError::PresetValidationError {
        reason: format!("failed to serialize {format:?} preset: {message}"),
    })
}

/// Loads, canonicalizes and validates a preset through the migration pipeline.
pub fn deserialize_preset(raw: &str, format: PresetFormat) -> Result<StudioPreset, CoreError> {
    match format {
        PresetFormat::Json => StudioPreset::from_json(raw),
        PresetFormat::Toml => StudioPreset::from_toml(raw),
    }
}

fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::PresetValidationError {
        reason: reason.into(),
    }
}

fn check_header(format: &str, version: u32) -> Result<(), CoreError> {
    if format != PRESET_FORMAT_ID {
        return Err(invalid(format!(
            "metadata.format is '{format}', expected '{PRESET_FORMAT_ID}'"
        )));
    }
    if !(MIN_SUPPORTED_PRESET_SCHEMA_VERSION..=PRESET_SCHEMA_VERSION).contains(&version) {
        return Err(CoreError::UnsupportedPresetVersion {
            found: version,
            max_supported: PRESET_SCHEMA_VERSION,
        });
    }
    Ok(())
}

fn check_input(input: &InputPreset, index: usize) -> Result<(), CoreError> {
    if input.slot.index() != index {
        return Err(invalid(format!(
            "input {} has slot {} but slots must be contiguous 1..=N (expected {})",
            input.id,
            input.slot,
            index + 1
        )));
    }
    input.source.validate()?;
    if let Some(ptz) = &input.ptz {
        ptz.validate()?;
    }
    input.title_config.validate()?;
    for key in &input.dynamic_fields.hidden_fields {
        crate::data::nonempty("field_name", key)?;
    }
    PlaybackState::validate_rate(input.playback.playback_rate)?;
    PlaybackState::validate_marks(input.playback.mark_in_ms, input.playback.mark_out_ms)?;
    let playback = &input.playback;
    let trim = crate::trim::TrimView {
        mark_in_ms: playback.mark_in_ms,
        mark_out_ms: playback.mark_out_ms,
        skip_segments: &playback.skip_segments,
        cues: &playback.cues,
    };
    trim.validate(0)?;
    if let InputSourceConfig::Playlist { items, .. } = &input.source {
        for item in items {
            item.trim_view(playback.mark_in_ms, playback.mark_out_ms)
                .validate(0)?;
        }
    }
    if !matches!(
        input.source,
        InputSourceConfig::VideoFile { .. }
            | InputSourceConfig::AudioFile { .. }
            | InputSourceConfig::ImageSequence { .. }
    ) && (!playback.skip_segments.is_empty() || !playback.cues.is_empty())
    {
        return Err(invalid(
            "input-level skip segments and cues apply to single-file inputs only",
        ));
    }
    input.transform.validate()?;
    input.crop.validate()?;
    input.chroma_key.validate()?;
    input.luma_key.validate()?;
    input.color_correction.validate()?;
    for (_, layer) in input.layers.iter() {
        layer.validate()?;
    }
    Ok(())
}

fn check_ref(ids: &BTreeSet<InputId>, id: InputId) -> Result<(), CoreError> {
    if ids.contains(&id) {
        Ok(())
    } else {
        Err(CoreError::InputNotFound(id))
    }
}

fn check_input_refs(preset: &StudioPreset, ids: &BTreeSet<InputId>) -> Result<(), CoreError> {
    preset.audio.ducking.check_refs(|id| check_ref(ids, id))?;
    preset.captions.validate(|id| check_ref(ids, id))?;
    preset.replay.config.validate()?;
    if usize::from(preset.replay.selected_bank) >= crate::MAX_REPLAY_BANKS {
        return Err(invalid("invalid replay bank"));
    }
    let mut channels = BTreeSet::new();
    for input in &preset.inputs {
        if let InputSourceConfig::Replay(cfg) = input.source {
            if !channels.insert(cfg.channel) {
                return Err(invalid("duplicate replay channel"));
            }
            if preset.replay.config.camera_inputs.contains(&Some(input.id)) {
                return Err(invalid("replay cannot capture itself"));
            }
        }
    }
    for id in preset.replay.config.camera_inputs.iter().flatten() {
        check_ref(ids, *id)?;
    }

    for input in &preset.inputs {
        for (_, layer) in input.layers.iter() {
            check_ref(ids, layer.source)?;
        }
        if let Some(source) = input.source.virtual_source() {
            check_ref(ids, source)?;
        }
        if let InputSourceConfig::Call(config) = &input.source
            && let OutputRoutingSource::Input(id) = config.return_video
        {
            check_ref(ids, id)?;
        }
    }
    for (index, mix) in preset.switcher.mixes.iter().enumerate() {
        if mix.id.index() != index {
            return Err(invalid(format!(
                "switcher mix at index {index} is {:?}",
                mix.id
            )));
        }
        for id in mix.program.into_iter().chain(mix.preview) {
            check_ref(ids, id)?;
        }
    }
    for stinger in preset
        .transitions
        .stingers
        .iter()
        .chain(&preset.transitions.extended_stingers)
    {
        if let Some(id) = stinger.input_id {
            check_ref(ids, id)?;
        }
    }
    for id in preset.dynamic_slots.inputs.iter().flatten() {
        check_ref(ids, *id)?;
    }
    let outputs = &preset.outputs_config;
    outputs.dual_canvas.validate(|id| check_ref(ids, id))?;
    outputs.multiview.validate(|id| check_ref(ids, id))?;
    preset.auto_switch.validate(|id| check_ref(ids, id))?;
    preset
        .automation
        .validate_input_refs(|id| check_ref(ids, id))?;
    for id in crate::validate_iso_audio_buses(&outputs.audio_buses, &outputs.per_input_audio_buses)?
    {
        check_ref(ids, id)?;
    }
    for id in &outputs.iso_recorder_inputs {
        check_ref(ids, *id)?;
    }
    for source in [
        outputs.external_source,
        outputs.fullscreen_source_1,
        outputs.fullscreen_source_2,
    ] {
        if let OutputRoutingSource::Input(id) = source {
            check_ref(ids, id)?;
        }
    }
    Ok(())
}

fn check_data(preset: &StudioPreset, ids: &BTreeSet<InputId>) -> Result<(), CoreError> {
    let mut sources = BTreeSet::new();
    for source in &preset.data_sources {
        source.validate()?;
        if !sources.insert(source.id) {
            return Err(invalid("duplicate data source"));
        }
    }
    let mut targets = BTreeSet::new();
    for binding in &preset.data_bindings {
        binding.validate()?;
        check_ref(ids, binding.input_id)?;
        if !sources.contains(&binding.source_id) {
            return Err(invalid("unknown data source"));
        }
        if !targets.insert(binding.target()) {
            return Err(invalid("duplicate data binding target"));
        }
    }
    Ok(())
}

fn check_overlay_configs(preset: &StudioPreset) -> Result<(), CoreError> {
    for (index, overlay) in preset.overlays.iter().enumerate() {
        if overlay.channel.index() != index {
            return Err(invalid(format!(
                "overlay at index {index} is {:?}",
                overlay.channel
            )));
        }
    }
    let mut seen = 0_u8;
    for overlay in &preset.extended_overlays {
        let bit = 1 << overlay.channel.index();
        if overlay.channel.index() < preset.overlays.len() || seen & bit != 0 {
            return Err(invalid(format!(
                "invalid or duplicate extended overlay {:?}",
                overlay.channel
            )));
        }
        seen |= bit;
    }
    for overlay in preset.overlays.iter().chain(&preset.extended_overlays) {
        OverlayChannelState::validate_config(
            overlay.duration_ms,
            overlay.is_stinger,
            overlay.stinger_slot,
            &overlay.layout,
        )?;
    }
    Ok(())
}

fn check_globals(preset: &StudioPreset) -> Result<(), CoreError> {
    duration_ms("ftb_duration_ms", preset.switcher.ftb_duration_ms)?;
    check_overlay_configs(preset)?;
    preset.transitions.validate()?;
    for (index, bus) in preset.audio.buses.iter().enumerate() {
        if bus.id.index() != index {
            return Err(invalid(format!(
                "audio bus at index {index} is {:?}",
                bus.id
            )));
        }
        bus.validate()?;
    }
    // Master bus invariants enforced by the runtime commands: Master is always
    // enabled and never soloed (solo is only applicable to buses A..G).
    let master = &preset.audio.buses[AudioBusId::Master.index()];
    if !master.enabled {
        return Err(invalid("audio Master bus must always be enabled"));
    }
    if master.solo {
        return Err(invalid(
            "audio Master bus cannot be soloed (solo applies to buses A..G)",
        ));
    }
    preset.audio.headphones.validate()?;
    preset.audio.ducking.validate()?;
    preset.audio.loudness_target.validate()?;
    preset.automation.validate()?;
    for (index, channel) in preset.outputs_config.stream_channels.iter().enumerate() {
        if usize::from(channel.channel) != index + 1 {
            return Err(invalid(format!(
                "stream channel at index {index} is {}",
                channel.channel
            )));
        }
    }
    Ok(())
}

/// Validates a preset and builds the corresponding clean studio state
/// (revision/clock zeroed, every ephemeral field reset). Never touches an engine.
pub(crate) fn build_state(mut preset: StudioPreset) -> Result<StudioSnapshot, CoreError> {
    check_header(&preset.metadata.format, preset.metadata.schema_version)?;
    preset.canonicalize_floats()?;
    preset.production.validate()?;

    let mut ids = BTreeSet::new();
    for (index, input) in preset.inputs.iter().enumerate() {
        if !ids.insert(input.id) {
            return Err(CoreError::DuplicateInputId(input.id));
        }
        check_input(input, index)?;
    }
    for input in &preset.inputs {
        InputAudioState::from(input.audio.clone()).validate()?;
    }
    check_input_refs(&preset, &ids)?;
    check_globals(&preset)?;
    check_data(&preset, &ids)?;
    preset.rundown.validate()?;
    preset.canonicalize_extensions();

    let inputs: Vec<Arc<InputRecord>> = preset
        .inputs
        .into_iter()
        .map(|input| Arc::new(preset_to_input(input)))
        .collect();
    if let Some((parent, target)) = graph::find_cycle(&inputs) {
        return Err(CoreError::LayerCycleDetected { parent, target });
    }

    let mut state = StudioSnapshot::new(preset.production);
    state.inputs = inputs;
    state.replay.config = preset.replay.config;
    state.replay.selected_bank = preset.replay.selected_bank;
    state.replay.selected_channel = preset.replay.selected_channel;
    state.data_sources = preset.data_sources.into_iter().map(Into::into).collect();
    state.data_bindings = preset.data_bindings;
    state.mixes = preset.switcher.mixes.map(|mix| {
        let mut bus = MixBusState::new(mix.id);
        bus.program = mix.program;
        bus.preview = mix.preview;
        bus
    });
    let ftb = &mut state.mixes[MixId::Main.index()].fade_to_black;
    ftb.duration_ms = preset.switcher.ftb_duration_ms;
    ftb.mute_master_audio = preset.switcher.ftb_mute_master_audio;
    for config in preset.overlays.into_iter().chain(preset.extended_overlays) {
        let overlay = &mut state.overlays[config.channel.index()];
        overlay.effect = config.effect;
        overlay.duration_ms = config.duration_ms;
        overlay.is_stinger = config.is_stinger;
        overlay.stinger_slot = config.stinger_slot;
        overlay.layout = config.layout;
        overlay.auto_off_ms = config.auto_off_ms;
    }
    state.transitions = preset.transitions;
    state.audio = preset.audio;
    state.dynamic_slots = preset.dynamic_slots;
    let config = preset.outputs_config;
    let mut outputs = OutputsState::default();
    outputs.external.source = config.external_source;
    outputs.external.virtual_camera_name = config.virtual_camera_name;
    outputs.recording.profile_name = config.recording_profile;
    outputs.recording.dual_record = config.dual_record;
    for (channel, stream) in outputs
        .streaming
        .channels
        .iter_mut()
        .zip(config.stream_channels)
    {
        channel.profile_name = stream.profile_name;
        channel.destination_label = stream.destination_label;
    }
    outputs.iso_recorder.selected_inputs = config.iso_recorder_inputs;
    outputs.iso_recorder.audio_buses = config.audio_buses;
    outputs.iso_recorder.per_input_audio_buses = config.per_input_audio_buses;
    outputs.multiview = config.multiview;
    outputs.dual_canvas = config.dual_canvas;
    outputs.fullscreen.source_1 = config.fullscreen_source_1;
    outputs.fullscreen.source_2 = config.fullscreen_source_2;
    outputs.fullscreen.monitor_1 = config.fullscreen_monitor_1;
    outputs.fullscreen.monitor_2 = config.fullscreen_monitor_2;
    state.outputs = outputs;
    state.captions.config = preset.captions;
    state.auto_switch.config = preset.auto_switch;
    state.automation = preset.automation;
    state.rundown = crate::RundownState::from_definition(preset.rundown);
    crate::RundownState::refresh_health(&mut state);
    Ok(state)
}

impl From<InputAudioPreset> for InputAudioState {
    fn from(audio: InputAudioPreset) -> Self {
        Self {
            has_audio: audio.has_audio,
            volume: audio.volume,
            gain_db: audio.gain_db,
            balance: audio.balance,
            muted: audio.muted,
            solo: audio.solo,
            solo_pfl: audio.solo_pfl,
            auto_mix: audio.auto_mix,
            buses: audio.buses,
            delay_ms: audio.delay_ms,
            channel_mode: audio.channel_mode,
            dsp: audio.dsp,
            effective_on_air: false,
        }
    }
}
