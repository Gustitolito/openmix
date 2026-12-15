//! Preset persistence: JSON/TOML round-trips, sparse TOML encodings,
//! determinism, `preset_dirty`, ephemeral reset on load, transactional fault
//! injection, and `ResetStudio`.

mod common;

use common::{add, add_color, add_video, apply, has_event, id, reject, slot, tick_ms};
use openmix_core::{
    AspectFitMode, AudioBusId, AudioBusRouting, AudioChannelMode, AudioControlDelta,
    AudioDspConfig, BorderConfig, ChannelMatrixEntry, ChromaKeyConfig, ColorCorrectionConfig,
    CommandOutcome, CoreCommand, CoreError, CropRect, DynamicSlot, FrameRate, HeadphonesState,
    InputCategory, InputId, InputSourceConfig, InputState, LayerConfig, LayerSlot, LumaKeyConfig,
    MixId, OutputRoutingSource, OverlayChannel, OverlayLayout, OverlayState, PlaylistEntry,
    PresetFormat, ProductionSettings, ScreenCaptureTarget, SoloMode, SourceHealth, StingerConfig,
    StingerSlot, StreamProtocol, StreamStatus, StudioEngine, StudioEventKind, StudioPreset,
    StudioSnapshot, StudioStore, TBarState, TestPatternKind, Transform2D3D, TransitionKind,
    TransitionSlotConfig, TransitionSlotIndex, deserialize_preset, serialize_preset,
};

const FORMATS: [PresetFormat; 2] = [PresetFormat::Json, PresetFormat::Toml];

#[test]
fn fullscreen_monitor_settings_round_trip_and_default_in_older_presets() {
    let mut studio = common::engine();
    for (output_index, monitor) in [(1, 2), (2, 0)] {
        apply(
            &mut studio,
            CoreCommand::SetFullscreenMonitor {
                output_index,
                monitor_index: Some(monitor),
            },
        );
    }
    let preset = studio.export_preset("Fullscreen", "");
    for format in FORMATS {
        let serialized = serialize_preset(&preset, format).unwrap();
        let round_trip = deserialize_preset(&serialized, format).unwrap();
        let mut loaded = common::engine();
        apply(
            &mut loaded,
            CoreCommand::LoadPreset {
                preset: Box::new(round_trip),
            },
        );
        let state = &loaded.state().outputs.fullscreen;
        assert_eq!((state.monitor_1, state.monitor_2), (Some(2), Some(0)));

        let older = match format {
            PresetFormat::Json => {
                let mut value: serde_json::Value = serde_json::from_str(&serialized).unwrap();
                let outputs = value["outputs_config"].as_object_mut().unwrap();
                outputs.remove("fullscreen_monitor_1");
                outputs.remove("fullscreen_monitor_2");
                value.to_string()
            }
            PresetFormat::Toml => serialized
                .lines()
                .filter(|line| !line.starts_with("fullscreen_monitor_"))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        let older = deserialize_preset(&older, format).unwrap();
        apply(
            &mut loaded,
            CoreCommand::LoadPreset {
                preset: Box::new(older),
            },
        );
        let state = &loaded.state().outputs.fullscreen;
        assert_eq!((state.monitor_1, state.monitor_2), (None, None));
    }
}

fn apply_all(engine: &mut StudioEngine, commands: Vec<CoreCommand>) {
    for cmd in commands {
        apply(engine, cmd);
    }
}

fn layer(parent: InputId, layer_slot: LayerSlot, layer: LayerConfig) -> CoreCommand {
    CoreCommand::SetLayer {
        parent,
        layer_slot,
        layer: Some(layer),
    }
}

/// Ids of the rich studio's inputs, in slot order.
const CAM: u128 = 1;
const CLIP: u128 = 2;
const MIC: u128 = 3;
const TITLE: u128 = 4;
const LIST: u128 = 5;
const BOARD: u128 = 8;
const STING: u128 = 9;
const NET: u128 = 10;

type SourceSpec = (u128, &'static str, InputSourceConfig);

fn device_and_media_sources() -> [SourceSpec; 5] {
    [
        (
            CAM,
            "Camera",
            InputSourceConfig::CaptureDevice {
                device_id: "cam0".to_owned(),
                width: Some(1920),
                height: Some(1080),
                fps: Some(FrameRate::new(60_000, 1001)),
                pixel_format: Some("NV12".to_owned()),
            },
        ),
        (CLIP, "Clip", common::video_source("clip.mp4")),
        (
            MIC,
            "Mic",
            InputSourceConfig::AudioDevice {
                device_id: "mic0".to_owned(),
                channels: 2,
                sample_rate_hz: Some(48_000),
                loopback: false,
                app_audio: None,
            },
        ),
        (
            TITLE,
            "Lower Third",
            InputSourceConfig::Title {
                template_path: "lower.gtzip".to_owned(),
            },
        ),
        (
            LIST,
            "Playlist",
            InputSourceConfig::Playlist {
                items: vec![
                    PlaylistEntry {
                        path: "a.mp4".to_owned(),
                        title: "A".to_owned(),
                        duration_ms: 4000,
                    },
                    PlaylistEntry {
                        path: "b.mp4".to_owned(),
                        title: "B".to_owned(),
                        duration_ms: 6000,
                    },
                ],
                shuffle: true,
            },
        ),
    ]
}

fn derived_and_live_sources() -> [SourceSpec; 8] {
    [
        (
            6,
            "Virtual Clip",
            InputSourceConfig::Virtual {
                source_input: id(CLIP),
            },
        ),
        (7, "Aux 2", InputSourceConfig::Mix { mix: MixId::Mix2 }),
        (
            BOARD,
            "Board",
            InputSourceConfig::Color {
                rgba: [12, 34, 56, 255],
            },
        ),
        (STING, "Stinger", common::video_source("stinger.mov")),
        (
            NET,
            "Remote",
            InputSourceConfig::NetworkStream {
                protocol: StreamProtocol::Srt,
                url: "srt://host:9000?mode=caller".to_owned(),
                latency_ms: 200,
            },
        ),
        (
            11,
            "Screen",
            InputSourceConfig::ScreenCapture {
                target: ScreenCaptureTarget::Window {
                    title_hint: "Slides".to_owned(),
                    handle_hint: None,
                },
                capture_cursor: true,
            },
        ),
        (
            12,
            "Bars",
            InputSourceConfig::TestPattern {
                pattern: TestPatternKind::SmpteBars,
                animated: true,
            },
        ),
        (
            13,
            "Sequence",
            InputSourceConfig::ImageSequence {
                directory: "seq".to_owned(),
                fps: FrameRate::new(25, 1),
            },
        ),
    ]
}

fn add_every_source_kind(engine: &mut StudioEngine) {
    let sources = device_and_media_sources()
        .into_iter()
        .chain(derived_and_live_sources());
    for (n, title, source) in sources {
        add(engine, id(n), title, source);
    }
}

fn configure_clip(engine: &mut StudioEngine) {
    let clip = id(CLIP);
    apply_all(
        engine,
        vec![
            CoreCommand::SetInputLoop {
                id: clip,
                enabled: true,
            },
            CoreCommand::SetInputPlaybackRate {
                id: clip,
                rate: 1.5,
            },
            CoreCommand::SetInputMarkPoints {
                id: clip,
                mark_in_ms: Some(100),
                mark_out_ms: Some(9000),
            },
            CoreCommand::SetInputAutoPlayback {
                id: clip,
                auto_play: false,
                auto_restart: true,
                auto_pause_out: false,
            },
            CoreCommand::SetInputTransform {
                id: clip,
                transform: Transform2D3D {
                    pan_x: 0.25,
                    pan_y: -0.5,
                    zoom_x: 0.5,
                    zoom_y: 0.75,
                    rotation_x_deg: 10.0,
                    rotation_y_deg: -20.0,
                    rotation_z_deg: 30.0,
                },
            },
            CoreCommand::SetInputCrop {
                id: clip,
                crop: CropRect {
                    left: 0.1,
                    top: 0.05,
                    right: 0.2,
                    bottom: 0.15,
                },
            },
            CoreCommand::SetInputFitMode {
                id: clip,
                fit_mode: AspectFitMode::Cover,
            },
            CoreCommand::SetInputChromaKey {
                id: clip,
                config: ChromaKeyConfig {
                    enabled: true,
                    key_color_rgb: [0, 255, 0],
                    similarity: 0.3,
                    smoothness: 0.2,
                    spill_suppression: 0.5,
                },
            },
            CoreCommand::SetInputLumaKey {
                id: clip,
                config: LumaKeyConfig {
                    enabled: true,
                    threshold_min: 0.05,
                    threshold_max: 0.3,
                    smoothness: 0.1,
                    invert: true,
                },
            },
            CoreCommand::SetInputColorCorrection {
                id: clip,
                config: ColorCorrectionConfig {
                    enabled: true,
                    lift: [0.1, -0.1, 0.0],
                    gamma: [1.1, 0.9, 1.0],
                    gain: [1.2, 1.0, 0.8],
                    brightness: 0.1,
                    contrast: 1.2,
                    saturation: 0.8,
                    hue_deg: 15.0,
                },
            },
        ],
    );
}

fn configure_audio_and_title(engine: &mut StudioEngine) {
    let clip = id(CLIP);
    apply_all(
        engine,
        vec![
            CoreCommand::SetInputVolume {
                id: clip,
                volume: 80.0,
            },
            CoreCommand::SetInputGainDb {
                id: clip,
                gain_db: -3.0,
            },
            CoreCommand::SetInputBalance {
                id: clip,
                balance: -0.25,
            },
            CoreCommand::SetInputAudioBuses {
                id: clip,
                buses: AudioBusRouting::MASTER | AudioBusRouting::BUS_A | AudioBusRouting::BUS_C,
            },
            CoreCommand::SetInputAudioDelay {
                id: clip,
                delay_ms: 40,
            },
            CoreCommand::SetInputAudioChannelMode {
                id: clip,
                mode: AudioChannelMode::CustomMatrix(vec![
                    ChannelMatrixEntry {
                        source_channel: 0,
                        dest_channel: 0,
                        gain: 1.0,
                    },
                    ChannelMatrixEntry {
                        source_channel: 3,
                        dest_channel: 1,
                        gain: 0.5,
                    },
                ]),
            },
            CoreCommand::SetInputAudioDsp {
                id: clip,
                dsp: AudioDspConfig {
                    hpf_enabled: true,
                    hpf_freq_hz: 100.0,
                    gate_enabled: true,
                    gate_threshold_db: -50.0,
                    ..AudioDspConfig::default()
                },
            },
            CoreCommand::SetInputSolo {
                id: clip,
                solo: true,
            },
            CoreCommand::SetInputSoloPfl {
                id: clip,
                pfl: false,
            },
            CoreCommand::SetInputMute {
                id: id(MIC),
                muted: true,
            },
            CoreCommand::SetInputCategory {
                id: id(TITLE),
                category: InputCategory::Red,
            },
            CoreCommand::SetInputTextField {
                id: id(TITLE),
                field_name: "Name".to_owned(),
                value: "Ada Lovelace".to_owned(),
            },
            CoreCommand::SetInputImageField {
                id: id(TITLE),
                field_name: "Logo".to_owned(),
                path: "logo.png".to_owned(),
            },
            CoreCommand::SetInputColorField {
                id: id(TITLE),
                field_name: "Accent".to_owned(),
                rgba: [200, 10, 10, 255],
            },
            CoreCommand::ReportInputAudioCapability {
                id: id(13),
                has_audio: true,
            },
        ],
    );
}

fn configure_layers_and_mixes(engine: &mut StudioEngine) {
    let board = id(BOARD);
    let bordered = LayerConfig {
        opacity: 0.75,
        transform: Transform2D3D {
            pan_x: 0.5,
            zoom_x: 0.4,
            zoom_y: 0.4,
            ..Transform2D3D::default()
        },
        crop: CropRect {
            left: 0.1,
            ..CropRect::default()
        },
        border: BorderConfig {
            enabled: true,
            thickness_px: 4.0,
            color_rgba: [255, 0, 0, 255],
            corner_radius_px: 8.0,
        },
        ..LayerConfig::new(id(TITLE))
    };
    apply_all(
        engine,
        vec![
            layer(board, LayerSlot::L1, LayerConfig::new(id(CAM))),
            layer(board, LayerSlot::L5, bordered),
            layer(
                board,
                LayerSlot::L10,
                LayerConfig {
                    visible: false,
                    ..LayerConfig::new(id(CLIP))
                },
            ),
            CoreCommand::CutDirect {
                mix: MixId::Mix2,
                input: id(TITLE),
            },
            CoreCommand::SetPreview {
                mix: MixId::Mix2,
                input: board,
            },
            CoreCommand::CutDirect {
                mix: MixId::Mix3,
                input: id(LIST),
            },
            CoreCommand::SetPreview {
                mix: MixId::Mix4,
                input: id(NET),
            },
            CoreCommand::SetFadeToBlack {
                active: false,
                duration_ms: Some(800),
            },
        ],
    );
}

fn configure_overlays_and_transitions(engine: &mut StudioEngine) {
    let pip = OverlayLayout {
        full_screen: false,
        transform: Transform2D3D {
            pan_x: 0.6,
            pan_y: -0.6,
            zoom_x: 0.3,
            zoom_y: 0.3,
            ..Transform2D3D::default()
        },
        crop: CropRect {
            right: 0.1,
            ..CropRect::default()
        },
    };
    apply_all(
        engine,
        vec![
            CoreCommand::ConfigureOverlay {
                channel: OverlayChannel::Channel1,
                effect: TransitionKind::Wipe,
                duration_ms: 300,
                is_stinger: false,
                stinger_slot: None,
                layout: pip,
                auto_off_ms: Some(5000),
            },
            CoreCommand::ConfigureOverlay {
                channel: OverlayChannel::Channel2,
                effect: TransitionKind::Stinger2,
                duration_ms: 1500,
                is_stinger: true,
                stinger_slot: Some(StingerSlot::Stinger2),
                layout: OverlayLayout::default(),
                auto_off_ms: None,
            },
            CoreCommand::ConfigureOverlay {
                channel: OverlayChannel::Channel3,
                effect: TransitionKind::Cut,
                duration_ms: 0,
                is_stinger: false,
                stinger_slot: None,
                layout: OverlayLayout::default(),
                auto_off_ms: Some(0),
            },
            CoreCommand::ConfigureTransitionSlot {
                config: TransitionSlotConfig {
                    slot: TransitionSlotIndex::Slot2,
                    effect: TransitionKind::Fly,
                    duration_ms: 750,
                },
            },
            CoreCommand::ConfigureStinger {
                config: StingerConfig {
                    slot: StingerSlot::Stinger2,
                    input_id: Some(id(STING)),
                    duration_ms: 1500,
                    cut_point: 0.4,
                },
            },
            CoreCommand::SetTBarEffect {
                kind: TransitionKind::Wipe,
            },
        ],
    );
}

fn configure_audio_and_outputs(engine: &mut StudioEngine) {
    apply_all(
        engine,
        vec![
            CoreCommand::SetBusVolume {
                bus: AudioBusId::BusA,
                volume: 70.0,
            },
            CoreCommand::SetBusMute {
                bus: AudioBusId::BusB,
                muted: true,
            },
            CoreCommand::SetBusSolo {
                bus: AudioBusId::BusC,
                solo: true,
            },
            CoreCommand::SetBusSendToMaster {
                bus: AudioBusId::BusD,
                enabled: false,
            },
            CoreCommand::SetBusDsp {
                bus: AudioBusId::BusE,
                dsp: AudioDspConfig {
                    limiter_enabled: true,
                    limiter_ceiling_db: -3.0,
                    ..AudioDspConfig::default()
                },
            },
            CoreCommand::SetBusGainDb {
                bus: AudioBusId::Master,
                gain_db: -2.0,
            },
            CoreCommand::SetHeadphones {
                headphones: HeadphonesState {
                    volume: 65.0,
                    muted: false,
                    solo_mode: SoloMode::Afl,
                    monitor_bus: AudioBusId::BusA,
                },
            },
            CoreCommand::SetDynamicInput {
                dynamic_slot: DynamicSlot::Slot2,
                input: Some(id(CAM)),
            },
            CoreCommand::SetDynamicInput {
                dynamic_slot: DynamicSlot::Slot4,
                input: Some(id(TITLE)),
            },
            CoreCommand::SetDynamicValue {
                dynamic_slot: DynamicSlot::Slot1,
                value: "Score 1-0".to_owned(),
            },
            CoreCommand::SetDynamicValue {
                dynamic_slot: DynamicSlot::Slot3,
                value: "Live".to_owned(),
            },
            CoreCommand::SetIsoRecorderInputs {
                inputs: vec![id(CAM), id(MIC)],
            },
            CoreCommand::SetFullscreenSource {
                output_index: 1,
                source: OutputRoutingSource::Input(id(CLIP)),
            },
            CoreCommand::SetFullscreenSource {
                output_index: 2,
                source: OutputRoutingSource::Mix(MixId::Mix3),
            },
        ],
    );
}

/// A richly populated studio covering every persisted field (fields without a
/// dedicated command are patched into the preset and loaded).
fn rich_engine() -> StudioEngine {
    let mut engine = common::engine();
    let settings = ProductionSettings {
        width: 1280,
        height: 720,
        frame_rate: FrameRate::new(30_000, 1001),
        sample_rate_hz: 44_100,
        tally_includes_layers: false,
    };
    apply(&mut engine, CoreCommand::SetProductionSettings(settings));
    add_every_source_kind(&mut engine);
    configure_clip(&mut engine);
    configure_audio_and_title(&mut engine);
    configure_layers_and_mixes(&mut engine);
    configure_overlays_and_transitions(&mut engine);
    configure_audio_and_outputs(&mut engine);

    let mut preset = engine.export_preset("Rich", "Every persisted field");
    let outputs = &mut preset.outputs_config;
    "ProRes 422".clone_into(&mut outputs.recording_profile);
    outputs.dual_record = true;
    "1080p60".clone_into(&mut outputs.stream_channels[0].profile_name);
    "Backup RTMP".clone_into(&mut outputs.stream_channels[2].destination_label);
    preset.transitions.quick_play_effect = TransitionKind::Zoom;
    preset.transitions.quick_play_duration_ms = 250;
    preset.switcher.ftb_mute_master_audio = false;
    "Stream Mix".clone_into(&mut preset.audio.buses[AudioBusId::BusA.index()].name);
    preset.audio.buses[AudioBusId::BusF.index()].enabled = false;
    apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    engine
}

/// `expected` with the engine-local counters of `actual` (persisted content must match).
fn assert_same_studio(actual: &StudioSnapshot, expected: &StudioSnapshot) {
    let mut expected = expected.clone();
    expected.revision = actual.revision;
    expected.session_revision = actual.session_revision;
    expected.clock_us = actual.clock_us;
    expected.preset_dirty = actual.preset_dirty;
    assert_eq!(actual, &expected);
}

fn assert_round_trip(format: PresetFormat) {
    let engine = rich_engine();
    let preset = engine.export_preset("Rich", "Every persisted field");
    assert_eq!(preset.inputs.len(), 13);
    assert_eq!(preset.outputs_config.recording_profile, "ProRes 422");
    assert!(!preset.audio.buses[AudioBusId::BusF.index()].enabled);

    let text = serialize_preset(&preset, format).expect("serializes");
    let parsed = deserialize_preset(&text, format).expect("parses");
    assert_eq!(parsed, preset, "{format:?} round-trip");
    parsed.validate().expect("parsed preset is valid");

    let mut fresh = common::engine();
    apply(
        &mut fresh,
        CoreCommand::LoadPreset {
            preset: Box::new(parsed),
        },
    );
    assert_eq!(fresh.export_preset("Rich", "Every persisted field"), preset);
    assert_same_studio(fresh.state(), engine.state());
    assert_eq!(
        serialize_preset(
            &fresh.export_preset("Rich", "Every persisted field"),
            format
        )
        .expect("serializes"),
        text
    );
}

#[test]
fn rich_studio_round_trips_through_json() {
    assert_round_trip(PresetFormat::Json);
}

#[test]
fn rich_studio_round_trips_through_toml() {
    assert_round_trip(PresetFormat::Toml);
}

#[test]
fn toml_round_trips_completely_empty_sparse_slots() {
    let mut engine = common::engine();
    add_color(&mut engine, 1, "A");
    add_color(&mut engine, 2, "B");
    let preset = engine.export_preset("Empty", "");
    let text = serialize_preset(&preset, PresetFormat::Toml).expect("no unsupported None value");
    assert!(!text.contains("L1"), "empty layer slots are omitted");
    let parsed = deserialize_preset(&text, PresetFormat::Toml).expect("parses");
    assert_eq!(parsed, preset);
    for input in &parsed.inputs {
        assert!(input.layers.slots.iter().all(Option::is_none));
    }
    assert_eq!(parsed.dynamic_slots.inputs, [None; 4]);
    let mut fresh = common::engine();
    apply(
        &mut fresh,
        CoreCommand::LoadPreset {
            preset: Box::new(parsed),
        },
    );
    assert_same_studio(fresh.state(), engine.state());
}

#[test]
fn toml_round_trips_partially_populated_sparse_slots() {
    let mut engine = common::engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let sources = [
        add_color(&mut engine, 2, "S1"),
        add_color(&mut engine, 3, "S5"),
        add_color(&mut engine, 4, "S10"),
    ];
    let slots = [LayerSlot::L1, LayerSlot::L5, LayerSlot::L10];
    for (layer_slot, source) in slots.into_iter().zip(sources) {
        apply(
            &mut engine,
            layer(parent, layer_slot, LayerConfig::new(source)),
        );
    }
    apply(
        &mut engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot2,
            input: Some(sources[0]),
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetDynamicInput {
            dynamic_slot: DynamicSlot::Slot4,
            input: Some(parent),
        },
    );

    for format in FORMATS {
        let preset = engine.export_preset("Partial", "");
        let text = serialize_preset(&preset, format).expect("serializes sparse slots");
        assert!(text.contains("L5") && text.contains("L10") && !text.contains("L2"));
        let parsed = deserialize_preset(&text, format).expect("parses");
        assert_eq!(parsed, preset);
        let stack = &parsed.inputs[0].layers;
        for (index, layer_slot) in LayerSlot::ALL.into_iter().enumerate() {
            let expected = slots
                .iter()
                .position(|s| *s == layer_slot)
                .map(|i| sources[i]);
            assert_eq!(
                stack.slots[index].as_ref().map(|l| l.source),
                expected,
                "{layer_slot}"
            );
        }
        assert_eq!(
            parsed.dynamic_slots.inputs,
            [None, Some(sources[0]), None, Some(parent)]
        );
        let mut fresh = common::engine();
        apply(
            &mut fresh,
            CoreCommand::LoadPreset {
                preset: Box::new(parsed),
            },
        );
        assert_same_studio(fresh.state(), engine.state());
    }
}

#[test]
fn from_snapshot_matches_export_preset() {
    let engine = rich_engine();
    let exported = engine.export_preset("Show", "Desc");
    assert_eq!(
        StudioPreset::from_snapshot(&engine.snapshot(), "Show", "Desc"),
        exported
    );
    let store = StudioStore::new(engine.snapshot());
    assert_eq!(
        StudioPreset::from_snapshot(&store.load_snapshot(), "Show", "Desc"),
        exported
    );
    assert_eq!(exported.metadata.format, openmix_core::PRESET_FORMAT_ID);
    assert_eq!(
        exported.metadata.schema_version,
        openmix_core::PRESET_SCHEMA_VERSION
    );
    assert_eq!(
        (
            exported.metadata.name.as_str(),
            exported.metadata.description.as_str()
        ),
        ("Show", "Desc")
    );
}

#[test]
fn serialization_is_byte_identical_and_canonicalizes_negative_zero() {
    let engine = rich_engine();
    let preset = engine.export_preset("Show", "");
    let mut positive = preset.clone();
    positive.inputs[1].transform.pan_x = 0.0;
    positive.inputs[1].audio.balance = 0.0;
    positive.audio.buses[2].gain_db = 0.0;
    let mut negative = positive.clone();
    negative.inputs[1].transform.pan_x = -0.0;
    negative.inputs[1].audio.balance = -0.0;
    negative.audio.buses[2].gain_db = -0.0;
    for format in FORMATS {
        let first = serialize_preset(&preset, format).expect("serializes");
        assert_eq!(
            first,
            serialize_preset(&preset, format).expect("serializes"),
            "{format:?} repeatable"
        );
        let reparsed = deserialize_preset(&first, format).expect("parses");
        assert_eq!(
            serialize_preset(&reparsed, format).expect("serializes"),
            first,
            "{format:?} stable"
        );

        let canonical = serialize_preset(&negative, format).expect("serializes");
        assert!(
            !canonical.contains("-0.0"),
            "{format:?} keeps a negative zero"
        );
        assert_eq!(
            canonical,
            serialize_preset(&positive, format).expect("serializes")
        );
    }
    let mut live = common::engine();
    let clip = add_video(&mut live, 1, "Clip");
    apply(
        &mut live,
        CoreCommand::SetInputBalance {
            id: clip,
            balance: -0.0,
        },
    );
    let text =
        serialize_preset(&live.export_preset("Live", ""), PresetFormat::Json).expect("serializes");
    assert!(!text.contains("-0.0"));
}

fn dirty_events(outcome: &CommandOutcome) -> Vec<bool> {
    outcome
        .events
        .iter()
        .filter_map(|event| match event.kind {
            StudioEventKind::PresetDirtyChanged { dirty } => Some(dirty),
            _ => None,
        })
        .collect()
}

/// Commands that only touch ephemeral runtime state (never dirty the preset).
fn ephemeral_commands(a: InputId) -> Vec<CoreCommand> {
    vec![
        CoreCommand::Tick { dt_us: 16_667 },
        CoreCommand::ReportInputPlayback {
            id: a,
            state: InputState::Running,
            position_ms: 10,
            duration_ms: 1000,
        },
        CoreCommand::ReportSourceHealth {
            id: a,
            health: SourceHealth::Buffering,
        },
        CoreCommand::ReportInputAudioCapability {
            id: a,
            has_audio: false,
        },
        CoreCommand::ReportStreamStatus {
            channel: 1,
            status: StreamStatus::Connecting,
        },
        CoreCommand::SetRecording { active: true },
        CoreCommand::SetRecordingPaused { paused: true },
        CoreCommand::SetStreaming {
            channel: Some(2),
            active: true,
        },
        CoreCommand::SetExternalOutput { active: true },
        CoreCommand::SetIsoRecorder { active: true },
        CoreCommand::SetFullscreen {
            output_index: 1,
            active: true,
        },
        CoreCommand::SetPlaylistActive {
            active: true,
            playlist_name: Some("Show".to_owned()),
        },
        CoreCommand::PauseInput { id: a },
        CoreCommand::OverlayIn {
            channel: OverlayChannel::Channel1,
            input: id(2),
        },
        CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 0.5,
        },
        CoreCommand::SetTBar {
            mix: MixId::Main,
            position: 0.0,
        },
    ]
}

#[test]
fn preset_dirty_tracks_persisted_edits_only() {
    let mut engine = common::engine();
    assert!(!engine.state().preset_dirty);
    let outcome = apply(
        &mut engine,
        common::add_cmd(id(1), "A", common::video_source("a.mp4")),
    );
    assert_eq!(dirty_events(&outcome), vec![true]);
    let outcome = apply(
        &mut engine,
        common::add_cmd(id(2), "B", common::video_source("b.mp4")),
    );
    assert!(dirty_events(&outcome).is_empty(), "already dirty");
    assert_eq!(
        dirty_events(&apply(&mut engine, CoreCommand::MarkPresetSaved)),
        vec![false]
    );
    common::assert_noop(&mut engine, CoreCommand::MarkPresetSaved);

    let a = id(1);
    let ephemeral = ephemeral_commands(a);
    for cmd in ephemeral {
        let description = format!("{cmd:?}");
        let outcome = apply(&mut engine, cmd);
        assert!(
            dirty_events(&outcome).is_empty(),
            "{description} dirtied the preset"
        );
        assert!(
            !engine.state().preset_dirty,
            "{description} dirtied the preset"
        );
    }

    let outcome = apply(
        &mut engine,
        CoreCommand::SetBusVolume {
            bus: AudioBusId::BusA,
            volume: 50.0,
        },
    );
    assert_eq!(dirty_events(&outcome), vec![true]);
    let preset = engine.export_preset("Saved", "");
    let stops = engine.state().output_stop_commands();
    apply_all(&mut engine, stops);
    let outcome = apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    assert_eq!(dirty_events(&outcome), vec![false]);
    assert!(!engine.state().preset_dirty);
    apply(
        &mut engine,
        CoreCommand::SetInputVolume {
            id: a,
            volume: 10.0,
        },
    );
    let outcome = apply(&mut engine, CoreCommand::ResetStudio);
    assert_eq!(dirty_events(&outcome), vec![false]);
    assert!(!engine.state().preset_dirty);
}

/// Drives a studio into a busy live state (transitions, T-Bar, FTB, overlays,
/// outputs, playback, health) and returns `[a, b, c]`.
fn busy_studio(engine: &mut StudioEngine) -> [InputId; 3] {
    let a = add_video(engine, 1, "A");
    let b = add_video(engine, 2, "B");
    let c = add_color(engine, 3, "C");
    let graphic = add_color(engine, 4, "Graphic");
    apply_all(
        engine,
        vec![
            CoreCommand::SetInputMarkPoints {
                id: a,
                mark_in_ms: Some(250),
                mark_out_ms: Some(5000),
            },
            CoreCommand::ReportInputPlayback {
                id: a,
                state: InputState::Running,
                position_ms: 3000,
                duration_ms: 8000,
            },
            CoreCommand::ReportSourceHealth {
                id: a,
                health: SourceHealth::Error("lost".to_owned()),
            },
            CoreCommand::SetTBar {
                mix: MixId::Main,
                position: 0.5,
            },
            CoreCommand::SetTBar {
                mix: MixId::Main,
                position: 1.0,
            },
            CoreCommand::StartTransition {
                mix: MixId::Main,
                kind: TransitionKind::Fade,
                duration_ms: Some(1000),
                target_input: None,
            },
            CoreCommand::CutDirect {
                mix: MixId::Mix2,
                input: c,
            },
            CoreCommand::SetPreview {
                mix: MixId::Mix2,
                input: a,
            },
            CoreCommand::StartTransition {
                mix: MixId::Mix2,
                kind: TransitionKind::Wipe,
                duration_ms: Some(1000),
                target_input: None,
            },
            CoreCommand::SetFadeToBlack {
                active: true,
                duration_ms: None,
            },
            CoreCommand::OverlayIn {
                channel: OverlayChannel::Channel1,
                input: graphic,
            },
            CoreCommand::OverlayPreview {
                channel: OverlayChannel::Channel2,
                input: c,
            },
            CoreCommand::SetRecording { active: true },
            CoreCommand::SetStreaming {
                channel: None,
                active: true,
            },
            CoreCommand::ReportStreamStatus {
                channel: 1,
                status: StreamStatus::Live,
            },
            CoreCommand::SetExternalOutput { active: true },
            CoreCommand::SetIsoRecorder { active: true },
            CoreCommand::SetFullscreen {
                output_index: 1,
                active: true,
            },
            CoreCommand::SetFullscreen {
                output_index: 2,
                active: true,
            },
            CoreCommand::SetPlaylistActive {
                active: true,
                playlist_name: Some("Show".to_owned()),
            },
        ],
    );
    tick_ms(engine, 300);
    [a, b, c]
}

#[test]
fn load_preset_resets_every_ephemeral_field() {
    let mut engine = common::engine();
    let [a, b, c] = busy_studio(&mut engine);
    assert!(engine.state().mix(MixId::Main).tbar.inverted);
    let preset = engine.export_preset("Snapshot", "");
    let stops = engine.state().output_stop_commands();
    apply_all(&mut engine, stops);
    let revision = engine.revision();
    assert!(
        engine.state().clock_us > 0,
        "the busy studio advanced the clock"
    );

    let outcome = apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    assert!(has_event(
        &outcome,
        &StudioEventKind::PresetLoaded {
            name: "Snapshot".to_owned()
        }
    ));
    assert!(matches!(
        outcome.audio_deltas[..],
        [AudioControlDelta::FullSync(_)]
    ));
    let state = engine.state();
    // §5.2: `clock_us` resets on load while `revision` stays monotonic.
    assert_eq!(
        (state.revision, state.clock_us, state.preset_dirty),
        (revision + 1, 0, false)
    );
    assert!(outcome.events.iter().all(|event| event.timestamp_us == 0));
    for mix in &state.mixes {
        assert!(mix.active_transition.is_none());
        assert_eq!(mix.tbar, TBarState::default());
        assert!(!mix.fade_to_black.active && !mix.fade_to_black.transitioning);
        assert!(mix.fade_to_black.progress.abs() < f32::EPSILON);
    }
    assert_eq!(
        (
            state.mix(MixId::Main).program,
            state.mix(MixId::Main).preview
        ),
        (Some(b), Some(a))
    );
    assert_eq!(state.mix(MixId::Mix2).program, Some(c));
    for overlay in &state.overlays {
        assert_eq!(
            (
                overlay.state,
                overlay.input,
                overlay.last_input,
                overlay.pending_input
            ),
            (OverlayState::Off, None, None, None)
        );
        assert_eq!((overlay.elapsed_on_air_ms, overlay.zoomed), (0, false));
    }
    for record in &state.inputs {
        assert_eq!(record.health, SourceHealth::Ready);
    }
    let playback = &state.input_by_id(a).expect("a").playback;
    assert_eq!(
        (playback.state, playback.position_ms, playback.duration_ms),
        (InputState::Paused, 250, 0)
    );
    let outputs = &state.outputs;
    assert_eq!(
        (outputs.recording.active, outputs.recording.elapsed_ms),
        (false, 0)
    );
    assert!(
        outputs
            .streaming
            .channels
            .iter()
            .all(|ch| ch.status == StreamStatus::Stopped && ch.elapsed_ms == 0)
    );
    assert!(!outputs.external.active && !outputs.iso_recorder.active && !outputs.playlist.active);
    assert!(!outputs.fullscreen.active && !outputs.fullscreen.output_2_active);
    let on_air = |input| {
        state
            .input_by_id(input)
            .expect("input")
            .audio
            .effective_on_air
    };
    assert_eq!(
        [on_air(a), on_air(b), on_air(c)],
        [false, true, false],
        "AFV recomputed for Program B"
    );
}

/// Base studio for fault injection: A video, B (layer -> A), C virtual of A, D stinger graphic.
fn fault_base(engine: &mut StudioEngine) -> StudioPreset {
    let a = add_video(engine, 1, "A");
    let b = add_color(engine, 2, "B");
    add(
        engine,
        id(3),
        "C",
        InputSourceConfig::Virtual { source_input: a },
    );
    let d = add_color(engine, 4, "D");
    apply_all(
        engine,
        vec![
            layer(b, LayerSlot::L1, LayerConfig::new(a)),
            CoreCommand::ConfigureStinger {
                config: StingerConfig {
                    input_id: Some(d),
                    ..StingerConfig::new(StingerSlot::Stinger1)
                },
            },
            CoreCommand::SetDynamicInput {
                dynamic_slot: DynamicSlot::Slot1,
                input: Some(b),
            },
            CoreCommand::SetIsoRecorderInputs { inputs: vec![a] },
            CoreCommand::SetFullscreenSource {
                output_index: 1,
                source: OutputRoutingSource::Input(b),
            },
            CoreCommand::OverlayIn {
                channel: OverlayChannel::Channel1,
                input: d,
            },
        ],
    );
    tick_ms(engine, 100);
    engine.export_preset("Base", "")
}

fn mutated(base: &StudioPreset, edit: impl FnOnce(&mut StudioPreset)) -> StudioPreset {
    let mut preset = base.clone();
    edit(&mut preset);
    preset
}

/// Header and dangling-reference faults with their exact expected errors.
fn reference_fault_cases(base: &StudioPreset) -> Vec<(StudioPreset, CoreError)> {
    let ghost = id(666);
    let missing = CoreError::InputNotFound(ghost);
    vec![
        (
            mutated(base, |p| p.metadata.schema_version = 99),
            CoreError::UnsupportedPresetVersion {
                found: 99,
                max_supported: 1,
            },
        ),
        (
            mutated(base, |p| p.inputs[1].id = p.inputs[0].id),
            CoreError::DuplicateInputId(id(1)),
        ),
        (
            mutated(base, |p| {
                p.inputs[3].source = InputSourceConfig::Mix { mix: MixId::Main }
            }),
            CoreError::FeedbackMixProhibited,
        ),
        (
            mutated(base, |p| p.switcher.mixes[0].program = Some(ghost)),
            missing.clone(),
        ),
        (
            mutated(base, |p| p.switcher.mixes[2].preview = Some(ghost)),
            missing.clone(),
        ),
        (
            mutated(base, |p| {
                p.inputs[3].layers.slots[2] = Some(LayerConfig::new(ghost));
            }),
            missing.clone(),
        ),
        (
            mutated(base, |p| {
                p.inputs[2].source = InputSourceConfig::Virtual {
                    source_input: ghost,
                }
            }),
            missing.clone(),
        ),
        (
            mutated(base, |p| p.transitions.stingers[1].input_id = Some(ghost)),
            missing.clone(),
        ),
        (
            mutated(base, |p| p.dynamic_slots.inputs[2] = Some(ghost)),
            missing.clone(),
        ),
        (
            mutated(base, |p| p.outputs_config.iso_recorder_inputs.push(ghost)),
            missing.clone(),
        ),
        (
            mutated(base, |p| {
                p.outputs_config.fullscreen_source_1 = OutputRoutingSource::Input(ghost);
            }),
            missing.clone(),
        ),
        (
            mutated(base, |p| {
                p.outputs_config.fullscreen_source_2 = OutputRoutingSource::Input(ghost);
            }),
            missing,
        ),
    ]
}

/// Out-of-bounds and non-finite value faults with their exact expected errors.
fn value_fault_cases(base: &StudioPreset) -> Vec<(StudioPreset, CoreError)> {
    vec![
        (
            mutated(base, |p| {
                p.inputs[0].crop = CropRect {
                    left: 0.7,
                    right: 0.5,
                    ..CropRect::default()
                }
            }),
            CoreError::InvalidCropRect,
        ),
        (
            mutated(base, |p| p.inputs[0].transform.pan_x = f32::NAN),
            CoreError::NonFiniteFloat { field: "pan_x" },
        ),
        (
            mutated(base, |p| p.audio.buses[3].volume = f32::INFINITY),
            CoreError::NonFiniteFloat { field: "volume" },
        ),
        (
            mutated(base, |p| {
                if let Some(layer) = p.inputs[1].layers.slots[0].as_mut() {
                    layer.opacity = f32::NAN;
                }
            }),
            CoreError::NonFiniteFloat { field: "opacity" },
        ),
        (
            mutated(base, |p| p.production.width = 10),
            CoreError::InvalidParameter {
                field: "width",
                detail: "10 is not in 64..=7680".to_owned(),
            },
        ),
    ]
}

#[test]
fn invalid_presets_are_rejected_with_exact_errors_and_zero_mutation() {
    let mut engine = common::engine();
    let base = fault_base(&mut engine);
    let cases = reference_fault_cases(&base)
        .into_iter()
        .chain(value_fault_cases(&base));
    for (index, (preset, expected)) in cases.enumerate() {
        assert_eq!(preset.validate(), Err(expected.clone()), "case {index}");
        let err = reject(
            &mut engine,
            CoreCommand::LoadPreset {
                preset: Box::new(preset),
            },
        );
        assert_eq!(err, expected, "case {index}");
    }
}

#[test]
fn structurally_invalid_presets_are_rejected_with_zero_mutation() {
    let mut engine = common::engine();
    let base = fault_base(&mut engine);
    let (a, c) = (id(1), id(3));
    let validation: Vec<StudioPreset> = vec![
        mutated(&base, |p| p.metadata.format = "other-preset".to_owned()),
        mutated(&base, |p| p.inputs[2].slot = slot(7)),
        mutated(&base, |p| p.inputs.swap(0, 1)),
        mutated(&base, |p| p.switcher.mixes.swap(0, 1)),
        mutated(&base, |p| p.overlays.swap(1, 2)),
        mutated(&base, |p| p.audio.buses[0].enabled = false),
        mutated(&base, |p| p.audio.buses[0].solo = true),
    ];
    for (index, preset) in validation.into_iter().enumerate() {
        let err = reject(
            &mut engine,
            CoreCommand::LoadPreset {
                preset: Box::new(preset),
            },
        );
        assert!(
            matches!(err, CoreError::PresetValidationError { .. }),
            "case {index}: {err:?}"
        );
    }
    let cycles = [
        mutated(&base, |p| {
            p.inputs[0].layers.slots[0] = Some(LayerConfig::new(id(2)));
        }),
        mutated(&base, |p| {
            p.inputs[0].layers.slots[9] = Some(LayerConfig {
                visible: false,
                ..LayerConfig::new(c)
            });
        }),
        mutated(&base, |p| {
            p.inputs[3].layers.slots[0] = Some(LayerConfig::new(id(4)));
        }),
    ];
    for preset in cycles {
        let err = reject(
            &mut engine,
            CoreCommand::LoadPreset {
                preset: Box::new(preset),
            },
        );
        assert!(
            matches!(err, CoreError::LayerCycleDetected { .. }),
            "{err:?}"
        );
    }

    for format in FORMATS {
        let text = serialize_preset(&base, format).expect("serializes");
        for raw in [
            "{ not a preset",
            "this is = = not toml",
            &text[..text.len() / 2],
            "",
        ] {
            let err = deserialize_preset(raw, format).expect_err("corrupt input must fail");
            assert!(
                matches!(err, CoreError::PresetParseError { format: f, .. } if f == format),
                "{err:?}"
            );
        }
    }
    let loaded = apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(base),
        },
    );
    assert!(has_event(
        &loaded,
        &StudioEventKind::PresetLoaded {
            name: "Base".to_owned()
        }
    ));
    assert_eq!(engine.state().input_by_id(a).map(|r| r.slot), Some(slot(1)));
}

#[test]
fn reset_studio_restores_clean_defaults() {
    let mut engine = rich_engine();
    apply(
        &mut engine,
        CoreCommand::SetBusVolume {
            bus: AudioBusId::BusA,
            volume: 10.0,
        },
    );
    tick_ms(&mut engine, 40);
    let revision = engine.revision();
    let clock_us = engine.state().clock_us;
    assert!(clock_us > 0);
    let outcome = apply(&mut engine, CoreCommand::ResetStudio);
    assert!(has_event(&outcome, &StudioEventKind::StudioReset));
    assert!(has_event(
        &outcome,
        &StudioEventKind::PresetDirtyChanged { dirty: false }
    ));
    assert!(matches!(
        outcome.audio_deltas[..],
        [AudioControlDelta::FullSync(_)]
    ));

    let mut expected = StudioSnapshot::new(ProductionSettings::default());
    expected.revision = revision + 1;
    expected.session_revision = revision + 1;
    // ResetStudio preserves `clock_us` so timestamps stay monotonic; only
    // LoadPreset rewinds it (§5.2).
    expected.clock_us = clock_us;
    assert_eq!(engine.state().clock_us, clock_us);
    assert_eq!(engine.snapshot(), expected);
    assert_eq!(
        engine.state().transitions,
        openmix_core::TransitionBankState::default()
    );
    assert_eq!(
        engine.state().inputs,
        [] as [std::sync::Arc<openmix_core::InputRecord>; 0]
    );
}
