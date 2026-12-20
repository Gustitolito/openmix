mod common;

use openmix_core::{
    CoreCommand, CoreError, LoadedPreset, MIN_SUPPORTED_PRESET_SCHEMA_VERSION, PRESET_FORMAT_ID,
    PRESET_SCHEMA_VERSION, PresetFormat, StudioPreset, serialize_preset,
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
    preset
}

#[test]
fn shipped_eras_round_trip_through_a_live_engine() {
    assert_eq!(MIN_SUPPORTED_PRESET_SCHEMA_VERSION, 1);
    assert_eq!(PRESET_SCHEMA_VERSION, 1);
    for (json, toml) in GOLDENS {
        let expected = load_and_round_trip(StudioPreset::load_json_migrated(json).unwrap());
        if let Some(toml) = toml {
            assert_eq!(
                load_and_round_trip(StudioPreset::load_toml_migrated(toml).unwrap()),
                expected
            );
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
    preset.rundown.name = "Studio A".into();
    let serialized = serde_json::to_value(preset).unwrap();
    assert_eq!(serialized["rundown"]["name"], "Studio A");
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
