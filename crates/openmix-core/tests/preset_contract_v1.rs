mod common;

use openmix_core::{
    CoreCommand, CoreError, LoadedPreset, MIN_SUPPORTED_PRESET_SCHEMA_VERSION, OverlayChannel,
    PRESET_FORMAT_ID, PRESET_SCHEMA_VERSION, PresetFormat, StingerConfig, StingerSlot,
    StudioPreset, TransitionKind, serialize_preset,
};
use serde_json::Value;

const MINIMAL_JSON: &str = include_str!("fixtures/presets/v0_1_minimal.json");
const MINIMAL_TOML: &str = include_str!("fixtures/presets/v0_1_minimal.toml");
const GOLDENS: [(&str, Option<&str>); 5] = [
    (MINIMAL_JSON, Some(MINIMAL_TOML)),
    (
        include_str!("fixtures/presets/v0_3_fullscreen_call.json"),
        None,
    ),
    (include_str!("fixtures/presets/v0_4_titles_data.json"), None),
    (
        include_str!("fixtures/presets/v0_5_replay.json"),
        Some(include_str!("fixtures/presets/v0_5_replay.toml")),
    ),
    (
        include_str!("fixtures/presets/v0_6_ecosystem.json"),
        Some(include_str!("fixtures/presets/v0_6_ecosystem.toml")),
    ),
];

fn load_and_round_trip(loaded: LoadedPreset) -> StudioPreset {
    assert_eq!(loaded.report.source_schema_version, 1);
    assert_eq!(loaded.report.target_schema_version, 1);
    assert_eq!(loaded.report.steps_applied, Vec::<String>::new());
    assert_eq!(loaded.report.normalized_legacy_fields, Vec::<String>::new());
    let preset = loaded.preset;
    let mut engine = common::engine();
    common::apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset.clone()),
        },
    );
    let mut exported = StudioPreset::from_snapshot(
        &engine.snapshot(),
        &preset.metadata.name,
        &preset.metadata.description,
    );
    assert_eq!(exported.metadata.format, PRESET_FORMAT_ID);
    assert_eq!(exported.metadata.schema_version, 1);
    exported
        .metadata
        .created_with
        .clone_from(&preset.metadata.created_with);
    assert_eq!(exported, preset);
    let json = serialize_preset(&exported, PresetFormat::Json).unwrap();
    let toml = serialize_preset(&exported, PresetFormat::Toml).unwrap();
    assert_eq!(StudioPreset::from_json(&json).unwrap(), exported);
    assert_eq!(StudioPreset::from_toml(&toml).unwrap(), exported);
    assert_eq!(json, serialize_preset(&preset, PresetFormat::Json).unwrap());
    assert_eq!(toml, serialize_preset(&preset, PresetFormat::Toml).unwrap());
    preset
}

#[test]
fn shipped_eras_round_trip_through_a_live_engine() {
    assert_eq!(MIN_SUPPORTED_PRESET_SCHEMA_VERSION, 1);
    assert_eq!(PRESET_SCHEMA_VERSION, 1);
    for (json, toml) in GOLDENS {
        let expected = load_and_round_trip(StudioPreset::load_json_migrated(json).unwrap());
        let canonical_toml = serialize_preset(&expected, PresetFormat::Toml).unwrap();
        assert!(!canonical_toml.contains("dual_canvas"));
        assert!(
            !serialize_preset(&expected, PresetFormat::Json)
                .unwrap()
                .contains("dual_canvas")
        );
        assert_eq!(
            load_and_round_trip(
                StudioPreset::load_toml_migrated(toml.unwrap_or(&canonical_toml)).unwrap()
            ),
            expected
        );
        for format in [PresetFormat::Json, PresetFormat::Toml] {
            let text = serialize_preset(&expected, format).unwrap();
            for field in ["ducking", "loudness_target", "eq_bands", "pro =", "\"pro\""] {
                assert!(!text.contains(field));
            }
            assert!(!text.contains("extended_overlays"));
            assert!(!text.contains("extended_stingers"));
            assert!(!text.contains("multiview"));
            assert!(!text.contains("audio_buses"));
        }
    }
}

#[test]
fn floats_are_canonicalized_and_non_finite_values_are_rejected() {
    let mut json: Value = serde_json::from_str(MINIMAL_JSON).unwrap();
    let mut toml: toml::Value = toml::from_str(MINIMAL_TOML).unwrap();
    json["inputs"][0]["transform"]["pan_x"] = serde_json::json!(-0.0);
    toml["inputs"][0]["transform"]["pan_x"] = toml::Value::Float(-0.0);
    let json = StudioPreset::load_json_migrated(&json.to_string())
        .unwrap()
        .preset;
    let from_toml =
        |tree: &toml::Value| StudioPreset::load_toml_migrated(&toml::to_string(tree).unwrap());
    let from_toml_zero = from_toml(&toml).unwrap().preset;
    for preset in [&json, &from_toml_zero] {
        assert_eq!(preset.inputs[0].transform.pan_x.to_bits(), 0);
        for format in [PresetFormat::Json, PresetFormat::Toml] {
            let original = StudioPreset::from_json(MINIMAL_JSON).unwrap();
            assert_eq!(
                serialize_preset(preset, format).unwrap(),
                serialize_preset(&original, format).unwrap()
            );
        }
    }
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        toml["inputs"][0]["transform"]["pan_x"] = toml::Value::Float(value);
        assert!(from_toml(&toml).is_err());
    }
    assert!(
        StudioPreset::from_json(&MINIMAL_JSON.replace("\"pan_x\": 0.0", "\"pan_x\": 1e100"))
            .is_err()
    );
}

#[test]
fn unsupported_headers_are_reported_before_preset_body_validation() {
    for version in [0, 2] {
        let json =
            format!(r#"{{"metadata":{{"format":"openmix-preset","schema_version":{version}}}}}"#);
        let toml = format!("[metadata]\nformat = \"openmix-preset\"\nschema_version = {version}\n");
        for result in [
            StudioPreset::load_json_migrated(&json),
            StudioPreset::load_toml_migrated(&toml),
        ] {
            assert!(matches!(
                result,
                Err(CoreError::UnsupportedPresetVersion { found, max_supported: 1 }) if found == version
            ));
        }
    }
}

#[test]
fn ptz_preset_positions_are_canonicalized() {
    let mut json: Value = serde_json::from_str(GOLDENS[4].0).unwrap();
    json["inputs"][0]["ptz"]["presets"] = serde_json::json!([
        {"slot": 1, "name": "Wide", "pan": -0.0, "tilt": -0.0, "zoom": -0.0}
    ]);
    let loaded = StudioPreset::from_json(&json.to_string()).unwrap();
    let position = &loaded.inputs[0].ptz.as_ref().unwrap().presets[0];
    for value in [position.pan, position.tilt, position.zoom] {
        assert_eq!(value.to_bits(), 0);
    }
}

#[test]
fn schema_declares_the_serialized_top_level_fields_and_legacy_defaults() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/preset-v1.schema.json"
    ))
    .unwrap();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    let baseline: Value = serde_json::from_str(MINIMAL_JSON).unwrap();
    let mut preset = StudioPreset::from_json(MINIMAL_JSON).unwrap();
    assert!(
        serde_json::to_value(&preset)
            .unwrap()
            .get("rundown")
            .is_none()
    );
    preset.extended_overlays.push(openmix_core::OverlayPreset {
        channel: OverlayChannel::Channel5,
        ..preset.overlays[0].clone()
    });
    preset.captions.enabled = true;
    preset.rundown.name = "Studio A".into();
    assert!(
        serde_json::to_value(&preset)
            .unwrap()
            .get("auto_switch")
            .is_none(),
        "a default auto_switch is omitted"
    );
    preset.auto_switch.enabled = true;
    let serialized = serde_json::to_value(preset).unwrap();
    assert_eq!(serialized["rundown"]["name"], "Studio A");
    assert_eq!(serialized["auto_switch"]["enabled"], true);
    let expected_properties: Vec<_> = serialized.as_object().unwrap().keys().collect();
    let properties: Vec<_> = schema["properties"].as_object().unwrap().keys().collect();
    assert_eq!(properties, expected_properties);
    let mut required: Vec<_> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap())
        .collect();
    required.sort_unstable();
    let expected_required: Vec<_> = baseline
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(required, expected_required);
}

#[test]
fn v130_extended_overlays_and_stingers_round_trip_in_both_formats() {
    let mut engine = common::engine();
    let graphic = common::add_color(&mut engine, 1, "Stinger media");
    for (&channel, &slot) in OverlayChannel::ALL[4..]
        .iter()
        .zip(&StingerSlot::ALL[4..])
        .rev()
    {
        common::apply(
            &mut engine,
            CoreCommand::ConfigureStinger {
                config: StingerConfig {
                    input_id: Some(graphic),
                    duration_ms: 400 + u32::from(slot.number()),
                    ..StingerConfig::new(slot)
                },
            },
        );
        common::apply(
            &mut engine,
            CoreCommand::ConfigureOverlay {
                channel,
                effect: TransitionKind::from_stinger_slot(slot),
                duration_ms: 450,
                is_stinger: true,
                stinger_slot: Some(slot),
                layout: openmix_core::OverlayLayout::default(),
                auto_off_ms: Some(500),
            },
        );
    }
    let preset = engine.export_preset("Extended production", "");
    assert_eq!(preset.overlays.len(), 4);
    assert_eq!(preset.transitions.stingers.len(), 4);
    assert_eq!(preset.extended_overlays.len(), 4);
    assert_eq!(preset.transitions.extended_stingers.len(), 4);
    let mut unordered = preset.clone();
    unordered.extended_overlays.reverse();
    unordered.transitions.extended_stingers.reverse();
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let canonical = serialize_preset(&preset, format).unwrap();
        let raw_unordered = match format {
            PresetFormat::Json => serde_json::to_string_pretty(&unordered).unwrap(),
            PresetFormat::Toml => toml::to_string_pretty(&unordered).unwrap(),
        };
        for raw in [&canonical, &raw_unordered] {
            let loaded = match format {
                PresetFormat::Json => StudioPreset::load_json_migrated(raw),
                PresetFormat::Toml => StudioPreset::load_toml_migrated(raw),
            }
            .unwrap();
            assert_eq!(load_and_round_trip(loaded), preset);
        }
        assert_eq!(serialize_preset(&unordered, format).unwrap(), canonical);
    }

    let mut invalid = preset.clone();
    invalid.extended_overlays[0].channel = OverlayChannel::Channel1;
    assert!(invalid.validate().is_err());
    invalid.extended_overlays[0].channel = OverlayChannel::Channel6;
    assert!(invalid.validate().is_err());

    let mut invalid = preset.clone();
    invalid.transitions.extended_stingers[0].slot = StingerSlot::Stinger1;
    assert!(invalid.validate().is_err());
    invalid.transitions.extended_stingers[0].slot = StingerSlot::Stinger6;
    assert!(invalid.validate().is_err());
    invalid.transitions.extended_stingers[0].slot = StingerSlot::Stinger5;
    invalid.transitions.extended_stingers[0].input_id = Some(openmix_core::InputId::new());
    assert!(invalid.validate().is_err());
}

#[test]
fn multiview_and_iso_bus_overrides_round_trip_without_a_schema_migration() {
    use openmix_core::{
        AudioBusId as Bus, MultiviewCellSource as Source, MultiviewLayout, ReplayChannel,
    };

    let mut preset = StudioPreset::from_json(MINIMAL_JSON).unwrap();
    let id = preset.inputs[0].id;
    let output = &mut preset.outputs_config;
    output.dual_canvas.enabled = true;
    output.dual_canvas.program_input = Some(id);
    output
        .dual_canvas
        .input_framings
        .insert(id.to_string(), openmix_core::VerticalFraming::default());
    output.fullscreen_source_1 = openmix_core::OutputRoutingSource::VerticalProgram;
    output.multiview.layout = MultiviewLayout::TopPreviewProgram24;
    output.multiview.show_labels = false;
    output.multiview.cell_overrides = [
        ("1".into(), Source::VerticalProgram),
        ("12".into(), Source::ReplayQuad(ReplayChannel::B)),
        ("26".into(), Source::Input(id)),
    ]
    .into();
    output.audio_buses = vec![Bus::BusG, Bus::Master];
    output.per_input_audio_buses = [(id.to_string(), vec![Bus::BusB, Bus::BusA])].into();
    let json = serialize_preset(&preset, PresetFormat::Json).unwrap();
    let toml = serialize_preset(&preset, PresetFormat::Toml).unwrap();
    for loaded in [
        StudioPreset::load_json_migrated(&json).unwrap(),
        StudioPreset::load_toml_migrated(&toml).unwrap(),
    ] {
        assert_eq!(load_and_round_trip(loaded), preset);
    }
}

#[test]
fn v150_auto_switch_round_trips_in_both_formats_and_matches_the_schema() {
    use openmix_core::{AutoSwitchSpeakerRule, ManualOverrideMode};

    let mut preset = StudioPreset::from_json(MINIMAL_JSON).unwrap();
    let id = preset.inputs[0].id;
    // Defaults stay out of both representations (golden fixtures never grow keys).
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        assert!(
            !serialize_preset(&preset, format)
                .unwrap()
                .contains("auto_switch")
        );
    }
    let auto = &mut preset.auto_switch;
    auto.enabled = true;
    auto.transition_kind = TransitionKind::Fade;
    auto.transition_duration_ms = 300;
    auto.wide_shot_input = Some(id);
    auto.silence_fallback_input = None;
    auto.activation_threshold_db = -40.5;
    auto.manual_override_mode = ManualOverrideMode::HoldUntilNextSpeaker;
    let mut rule = AutoSwitchSpeakerRule::new(id, id);
    rule.label = "Host".into();
    rule.weight_db = -0.0;
    auto.speakers.push(rule.clone());
    rule.threshold_override_db = Some(-45.0);
    rule.camera_input = id;
    rule.audio_input = id;
    rule.label = "Guest".into();
    auto.speakers.push(AutoSwitchSpeakerRule {
        audio_input: id,
        ..rule
    });
    // Duplicate (camera, audio) pairs are rejected, so make the second distinct.
    assert!(preset.validate().is_err());
    preset.auto_switch.speakers.pop();
    preset.auto_switch.speakers[0].weight_db = 1.5;
    preset.auto_switch.speakers[0].threshold_override_db = Some(-45.0);

    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/preset-v1.schema.json"
    ))
    .unwrap();
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let raw = serialize_preset(&preset, format).unwrap();
        let loaded = match format {
            PresetFormat::Json => StudioPreset::load_json_migrated(&raw),
            PresetFormat::Toml => StudioPreset::load_toml_migrated(&raw),
        }
        .unwrap();
        assert_eq!(loaded.report.steps_applied.len(), 0);
        assert_eq!(load_and_round_trip(loaded), preset);
    }
    let serialized = serde_json::to_value(&preset).unwrap();
    for (def, value) in [
        ("AutoSwitchConfig", &serialized["auto_switch"]),
        (
            "AutoSwitchSpeakerRule",
            &serialized["auto_switch"]["speakers"][0],
        ),
    ] {
        let declared = schema["$defs"][def]["properties"].as_object().unwrap();
        for key in value.as_object().unwrap().keys() {
            assert!(declared.contains_key(key), "{def} does not declare {key}");
        }
    }
    let defaults = serde_json::to_value(openmix_core::AutoSwitchConfig::default()).unwrap();
    let declared = schema["$defs"]["AutoSwitchConfig"]["properties"]
        .as_object()
        .unwrap();
    for key in defaults.as_object().unwrap().keys() {
        assert!(
            declared.contains_key(key),
            "AutoSwitchConfig does not declare {key}"
        );
    }
    // A rule without a threshold override omits the key entirely.
    let mut bare = preset.clone();
    bare.auto_switch.speakers[0].threshold_override_db = None;
    let json = serialize_preset(&bare, PresetFormat::Json).unwrap();
    assert!(!json.contains("threshold_override_db"));
    let toml = serialize_preset(&bare, PresetFormat::Toml).unwrap();
    assert!(!toml.contains("threshold_override_db"));

    // Out-of-range and unknown-input configs fail validation.
    let mut invalid = preset.clone();
    invalid.auto_switch.release_hysteresis_db = 99.0;
    assert!(invalid.validate().is_err());
    let mut invalid = preset.clone();
    invalid.auto_switch.wide_shot_input = Some(openmix_core::InputId::new());
    assert!(invalid.validate().is_err());
    let mut invalid = preset;
    invalid.auto_switch.activation_threshold_db = f32::NAN;
    assert!(invalid.canonicalize_floats().is_err());
}

#[test]
fn broadcast_audio_round_trip() {
    use openmix_core::{
        AudioDspPresetKind, AudioDuckEndpoint, AutoDuckRule, LoudnessStandard, LoudnessTargetConfig,
    };
    let mut p = StudioPreset::from_json(MINIMAL_JSON).unwrap();
    p.inputs[0].audio.dsp = AudioDspPresetKind::PodcastVocal.to_dsp_config();
    p.audio.buses[0].dsp = AudioDspPresetKind::BroadcastVoice.to_dsp_config();
    p.audio.ducking.enabled = true;
    p.audio.ducking.rules.push(AutoDuckRule {
        source: AudioDuckEndpoint::Input(p.inputs[0].id),
        name: "Host".into(),
        ..Default::default()
    });
    p.audio.loudness_target = LoudnessTargetConfig::for_standard(LoudnessStandard::EbuR128);
    let json = serialize_preset(&p, PresetFormat::Json).unwrap();
    let toml = serialize_preset(&p, PresetFormat::Toml).unwrap();
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/preset-v1.schema.json"
    ))
    .unwrap();
    let serialized = serde_json::to_value(&p).unwrap();
    let audio = &serialized["audio"];
    let pro = &audio["buses"][0]["dsp"]["pro"];
    for (def, value) in [
        ("AudioControlState", audio),
        ("AudioDspConfig", &audio["buses"][0]["dsp"]),
        ("AudioDspProConfig", pro),
        ("DeEsserConfig", &pro["deesser"]),
        ("AutoDuckConfig", &audio["ducking"]),
        ("AutoDuckRule", &audio["ducking"]["rules"][0]),
        ("LoudnessTargetConfig", &audio["loudness_target"]),
    ] {
        let properties = schema["$defs"][def]["properties"].as_object().unwrap();
        for key in value.as_object().unwrap().keys() {
            assert!(properties.contains_key(key), "{def} missing {key}");
        }
    }
    assert_eq!(
        load_and_round_trip(StudioPreset::load_json_migrated(&json).unwrap()),
        p
    );
    assert_eq!(
        load_and_round_trip(StudioPreset::load_toml_migrated(&toml).unwrap()),
        p
    );
}
