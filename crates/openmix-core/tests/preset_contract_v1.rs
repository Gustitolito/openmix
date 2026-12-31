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
        assert!(
            !serialize_preset(&expected, PresetFormat::Json)
                .unwrap()
                .contains("\"automation\"")
        );
        assert!(!canonical_toml.contains("[automation]"));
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
    assert!(
        serde_json::to_value(&preset)
            .unwrap()
            .get("automation")
            .is_none(),
        "a default automation is omitted"
    );
    preset.automation.midi_osc.osc_listen_port = 9001;
    let serialized = serde_json::to_value(preset).unwrap();
    assert_eq!(serialized["rundown"]["name"], "Studio A");
    assert_eq!(serialized["auto_switch"]["enabled"], true);
    assert_eq!(
        serialized["automation"]["midi_osc"]["osc_listen_port"],
        9001
    );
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
    // Validate the populated Track A Broadcast Audio preset against Draft 2020-12 JSON Schema.
    let mut schemas = boon::Schemas::new();
    let mut compiler = boon::Compiler::new();
    compiler
        .add_resource("preset-v1.schema.json", schema)
        .unwrap();
    let sch_index = compiler
        .compile("preset-v1.schema.json", &mut schemas)
        .unwrap();
    schemas
        .validate(&serialized, sch_index)
        .expect("populated Track A preset must satisfy Draft 2020-12 JSON Schema");
}

#[test]
#[allow(clippy::too_many_lines)]
fn v160_automation_round_trips_in_both_formats_and_validates_bounds() {
    use openmix_core::{
        InputCategory, MacroDefinition, MacroStep, MacroStepKind, MixId, PersistedActivatorKind,
        PersistedActivatorRule, PersistedActivatorTarget, PersistedInputTriggerKind,
        PersistedKeyModifiers, PersistedMidiMessageKind, PersistedShortcutAction,
        PersistedShortcutRule, PersistedTriggerSource,
    };

    let mut preset = StudioPreset::from_json(MINIMAL_JSON).unwrap();
    let id = preset.inputs[0].id;
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        assert!(
            !serialize_preset(&preset, format)
                .unwrap()
                .contains("automation")
        );
    }

    preset.automation.macros.push(MacroDefinition {
        id: uuid::Uuid::new_v4(),
        name: "Go Live".into(),
        description: "Cut then wait".into(),
        category: InputCategory::Red,
        allow_concurrent: false,
        steps: vec![
            MacroStep {
                enabled: true,
                label: "Cut".into(),
                continue_on_error: false,
                kind: MacroStepKind::Function {
                    function: "Cut".into(),
                    target: None,
                    value: String::new(),
                    duration_ms: 0,
                    selected_name: None,
                    selected_index: None,
                    mix: MixId::Main,
                    channel: None,
                },
            },
            MacroStep {
                enabled: true,
                label: "Pause".into(),
                continue_on_error: true,
                kind: MacroStepKind::Wait { duration_ms: 250 },
            },
        ],
    });
    preset.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "Space Cut".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Keyboard {
            key: "Space".into(),
            modifiers: PersistedKeyModifiers::default(),
            global: false,
        },
        action: PersistedShortcutAction {
            function: "RunMacro".into(),
            target: None,
            value: preset.automation.macros[0].id.to_string(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 100,
        },
    });
    preset.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "On Air Tally".into(),
        enabled: true,
        trigger: PersistedTriggerSource::InputEvent {
            input: id,
            kind: PersistedInputTriggerKind::OnTransitionIn,
        },
        action: PersistedShortcutAction {
            function: "OverlayInput1In".into(),
            target: Some(openmix_core::InputTarget::Id(id)),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    });
    preset.automation.activators.push(PersistedActivatorRule {
        id: uuid::Uuid::new_v4(),
        kind: PersistedActivatorKind::InputProgram,
        input: Some(id),
        target: PersistedActivatorTarget::OscOut {
            target_addr: "127.0.0.1:9005".into(),
            address: "/tally/cam1".into(),
        },
    });
    preset.automation.activators.push(PersistedActivatorRule {
        id: uuid::Uuid::new_v4(),
        kind: PersistedActivatorKind::Recording,
        input: None,
        target: PersistedActivatorTarget::MidiOut {
            device: None,
            channel: 1,
            kind: PersistedMidiMessageKind::NoteOn,
            number: 60,
            on_value: 127,
            off_value: 0,
        },
    });
    preset.automation.midi_osc.osc_enabled = true;
    preset.automation.midi_osc.osc_listen_port = 9001;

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

    // Non-loopback host rejected without allow_remote_osc.
    let mut bad = preset.clone();
    bad.automation.midi_osc.osc_listen_host = "0.0.0.0".into();
    assert!(bad.validate().is_err());

    // Dangling InputEvent and Activator input refs rejected.
    let mut bad = preset.clone();
    bad.automation.activators[0].input = Some(openmix_core::InputId::new());
    assert!(bad.validate().is_err());

    // Removing the referenced input prunes dangling InputEvent & Activator rules.
    let mut engine = common::engine();
    common::apply(
        &mut engine,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    let outcome = common::apply(&mut engine, CoreCommand::RemoveInput { id });
    assert!(
        outcome
            .events
            .iter()
            .any(|e| matches!(e.kind, openmix_core::StudioEventKind::AutomationUpdated))
    );
    assert_eq!(engine.snapshot().automation.shortcuts.len(), 1);
    assert_eq!(engine.snapshot().automation.activators.len(), 1);

    // Cross-collection UUID collision rejected in both validate() and incremental upserts (M10).
    let shared_id = uuid::Uuid::new_v4();
    let mut engine = common::engine();
    common::apply(
        &mut engine,
        CoreCommand::UpsertMacro {
            macro_def: MacroDefinition {
                id: shared_id,
                name: "M1".into(),
                description: String::new(),
                category: InputCategory::None,
                allow_concurrent: false,
                steps: Vec::new(),
            },
        },
    );
    assert!(
        engine
            .apply(CoreCommand::UpsertAutomationShortcut {
                rule: PersistedShortcutRule {
                    id: shared_id,
                    title: "Dup".into(),
                    enabled: true,
                    trigger: PersistedTriggerSource::Osc {
                        address: "/dup".into()
                    },
                    action: PersistedShortcutAction {
                        function: "Cut".into(),
                        target: None,
                        value: String::new(),
                        duration_ms: 0,
                        selected_name: None,
                        selected_index: None,
                        mix: MixId::Main,
                        channel: None,
                        delay_ms: 0,
                    },
                },
            })
            .is_err()
    );
    assert!(
        engine
            .apply(CoreCommand::UpsertAutomationActivator {
                rule: PersistedActivatorRule {
                    id: shared_id,
                    kind: PersistedActivatorKind::Recording,
                    input: None,
                    target: PersistedActivatorTarget::OscOut {
                        target_addr: "127.0.0.1:9005".into(),
                        address: "/dup".into(),
                    },
                },
            })
            .is_err()
    );

    // Undo / Redo restores automation and emits AutomationUpdated.
    let undo_out = common::apply(&mut engine, CoreCommand::Undo);
    assert_eq!(engine.snapshot().automation.macros, []);
    assert!(
        undo_out
            .events
            .iter()
            .any(|e| matches!(e.kind, openmix_core::StudioEventKind::AutomationUpdated))
    );
    let redo_out = common::apply(&mut engine, CoreCommand::Redo);
    assert_eq!(engine.snapshot().automation.macros.len(), 1);
    assert!(
        redo_out
            .events
            .iter()
            .any(|e| matches!(e.kind, openmix_core::StudioEventKind::AutomationUpdated))
    );

    // Default keyboard modifiers and global=false are omitted (L1).
    let kb_json = serde_json::to_string(&PersistedTriggerSource::Keyboard {
        key: "Space".into(),
        modifiers: PersistedKeyModifiers::default(),
        global: false,
    })
    .unwrap();
    assert!(!kb_json.contains("modifiers"));
    assert!(!kb_json.contains("global"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "validates all 5 golden fixtures, a fully populated Track B preset, and negative schema cases"
)]
fn golden_and_track_b_presets_validate_against_draft_2020_12_json_schema() {
    use openmix_core::{
        InputCategory, InputSourceConfig, InputTarget, MacroDefinition, MacroStep, MacroStepKind,
        MixId, PersistedActivatorKind, PersistedActivatorRule, PersistedActivatorTarget,
        PersistedKeyModifiers, PersistedMidiMessageKind, PersistedShortcutAction,
        PersistedShortcutRule, PersistedTriggerSource, SlotNumber,
    };

    let schema_json: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/preset-v1.schema.json"
    ))
    .expect("preset schema must be valid JSON");
    let schema_id = "https://openmix.studio/schemas/preset-v1.schema.json";
    let mut schemas = boon::Schemas::new();
    let mut compiler = boon::Compiler::new();
    compiler
        .add_resource(schema_id, schema_json)
        .expect("register preset schema");
    let sch_index = compiler
        .compile(schema_id, &mut schemas)
        .expect("compile Draft 2020-12 preset schema");

    // 1. All 5 golden legacy fixtures pass the Draft 2020-12 schema.
    for (idx, (json_fixture, _)) in GOLDENS.iter().enumerate() {
        let doc: Value = serde_json::from_str(json_fixture).unwrap();
        let res = schemas.validate(&doc, sch_index);
        assert!(res.is_ok(), "golden fixture #{idx} failed schema: {res:?}");
    }

    // 2. Populated Track B preset including root "/", Slot(1000), IPv4-mapped & scoped IPv6.
    let mut engine = common::engine();
    let cam = openmix_core::InputId::new();
    common::apply(
        &mut engine,
        CoreCommand::AddInput {
            id: Some(cam),
            title: "Cam 1".into(),
            short_title: None,
            category: InputCategory::Yellow,
            source: InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus: true,
        },
    );
    let mut preset = StudioPreset::from_snapshot(&engine.snapshot(), "Track B Full", "");
    preset.automation.macros.push(MacroDefinition {
        id: uuid::Uuid::new_v4(),
        name: "Schema Macro".into(),
        description: "Full step coverage".into(),
        category: InputCategory::Yellow,
        allow_concurrent: true,
        steps: vec![
            MacroStep {
                enabled: true,
                label: "Cut".into(),
                continue_on_error: true,
                kind: MacroStepKind::Function {
                    function: "CutDirect".into(),
                    target: Some(InputTarget::Slot(SlotNumber::new(1000).unwrap())),
                    value: String::new(),
                    duration_ms: 0,
                    selected_name: None,
                    selected_index: None,
                    mix: MixId::Main,
                    channel: None,
                },
            },
            MacroStep {
                enabled: true,
                label: "Pause".into(),
                continue_on_error: false,
                kind: MacroStepKind::Wait { duration_ms: 250 },
            },
        ],
    });
    preset.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "Root OSC".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/".into(),
        },
        action: PersistedShortcutAction {
            function: "Cut".into(),
            target: None,
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    });
    preset.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "MIDI Rule".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Midi {
            device: None,
            channel: 1,
            kind: PersistedMidiMessageKind::NoteOn,
            number: 60,
            value_match: Some(127),
        },
        action: PersistedShortcutAction {
            function: "Cut".into(),
            target: Some(InputTarget::Title("Cam 1".into())),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    });
    preset.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "KB Default".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Keyboard {
            key: "Space".into(),
            modifiers: PersistedKeyModifiers::default(),
            global: false,
        },
        action: PersistedShortcutAction {
            function: "Cut".into(),
            target: None,
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    });
    for target_addr in [
        "127.0.0.1:9005",
        "[::ffff:127.0.0.1]:9005",
        "[fe80::1%2]:9005",
    ] {
        preset.automation.activators.push(PersistedActivatorRule {
            id: uuid::Uuid::new_v4(),
            kind: PersistedActivatorKind::Recording,
            input: None,
            target: PersistedActivatorTarget::OscOut {
                target_addr: target_addr.into(),
                address: "/tally".into(),
            },
        });
    }
    preset.automation.midi_osc.osc_enabled = true;
    preset.automation.midi_osc.midi_enabled = true;
    preset.automation.midi_osc.osc_listen_port = 9001;
    let doc: Value =
        serde_json::from_str(&serialize_preset(&preset, PresetFormat::Json).unwrap()).unwrap();
    let res = schemas.validate(&doc, sch_index);
    assert!(res.is_ok(), "Track B preset failed schema: {res:?}");

    // 3. Invalid schema cases are rejected.
    let mut bad_port = doc.clone();
    bad_port["automation"]["midi_osc"]["osc_listen_port"] = serde_json::json!(80);
    assert!(schemas.validate(&bad_port, sch_index).is_err());

    let mut bad_addr = doc.clone();
    bad_addr["automation"]["shortcuts"][0]["trigger"]["Osc"]["address"] =
        serde_json::json!("no-slash");
    assert!(schemas.validate(&bad_addr, sch_index).is_err());

    let mut bad_slot_zero = doc.clone();
    bad_slot_zero["automation"]["macros"][0]["steps"][0]["kind"]["Function"]["target"]["Slot"] =
        serde_json::json!(0);
    assert!(schemas.validate(&bad_slot_zero, sch_index).is_err());

    let mut bad_slot_overflow = doc;
    bad_slot_overflow["automation"]["macros"][0]["steps"][0]["kind"]["Function"]["target"]["Slot"] =
        serde_json::json!(4_294_967_296_u64);
    assert!(schemas.validate(&bad_slot_overflow, sch_index).is_err());
}
