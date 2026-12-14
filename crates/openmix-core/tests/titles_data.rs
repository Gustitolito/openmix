mod common;
use common::{add, apply, engine, id, reject};
use openmix_core::{
    CoreCommand as C, DataBindingTargetKind, DataFieldBinding, DataSourceHealth, DataSourceId,
    DataSourceKind, DataSourcePreset, DynamicFieldUpdate, InputSourceConfig, PresetFormat,
    StudioEngine, StudioPreset, TitleConfig, TitlePlaybackPhase, deserialize_preset,
    serialize_preset,
};

fn studio() -> StudioEngine {
    let mut e = engine();
    add(
        &mut e,
        id(1),
        "Scores",
        InputSourceConfig::Title {
            template_path: "builtin://scoreboard".into(),
        },
    );
    e
}

fn feed() -> DataSourcePreset {
    DataSourcePreset {
        id: DataSourceId::new(),
        name: "League".into(),
        enabled: true,
        selected_row: 0,
        kind: DataSourceKind::HttpJson {
            url: "https://example.org".into(),
            poll_interval_ms: 2000,
            headers: [
                "AUTHorization",
                "X-Token",
                "X-Api-Key",
                "Secret",
                "Set-Cookie",
                "Accept",
            ]
            .into_iter()
            .map(|k| {
                (
                    k.into(),
                    if k == "Accept" {
                        "application/json"
                    } else {
                        "private-credential"
                    }
                    .into(),
                )
            })
            .collect(),
        },
    }
}

fn binding(source_id: DataSourceId) -> DataFieldBinding {
    DataFieldBinding {
        source_id,
        input_id: id(1),
        field_name: "home_score".into(),
        target_kind: DataBindingTargetKind::Text,
        selector: "home.score".into(),
        format_template: "{value}".into(),
        fallback: "0".into(),
    }
}

#[test]
fn local_roundtrip_and_public_redaction() {
    let mut e = studio();
    let source = feed();
    let b = binding(source.id);
    apply(&mut e, C::UpsertDataSource { source });
    apply(&mut e, C::UpsertDataBinding { binding: b });
    apply(
        &mut e,
        C::SetInputFieldVisibility {
            id: id(1),
            field_name: "clock".into(),
            visible: false,
        },
    );
    let mut config = TitleConfig::default();
    config.typography.offset_x = 0.25;
    apply(&mut e, C::SetTitleConfig { id: id(1), config });
    apply(
        &mut e,
        C::TriggerTitleAnimation {
            id: id(1),
            phase: TitlePlaybackPhase::Intro,
        },
    );
    let preset = e.export_preset("Match", "");
    assert!(!format!("{preset:?} {e:?}").contains("private-credential"));
    assert!(
        !serde_json::to_string(e.state())
            .unwrap()
            .contains("private-credential")
    );
    let snapshot = e.snapshot();
    assert_eq!(snapshot.data_sources, e.state().data_sources);
    // SavePreset builds the local preset from a reader's snapshot.
    let saved = StudioPreset::from_snapshot(&snapshot, "Match", "");
    assert_eq!(saved, preset);
    let debug = format!("{snapshot:?}");
    assert!(!debug.contains("private-credential"));
    assert!(debug.contains("[REDACTED]"));
    let public = serde_json::to_string(&snapshot).unwrap();
    assert!(!public.contains("private-credential"));
    assert_eq!(public.matches("[REDACTED]").count(), 5);
    assert!(public.contains("application/json"));
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let raw = serialize_preset(&saved, format).unwrap();
        assert!(raw.contains("private-credential"));
        let restored = deserialize_preset(&raw, format).unwrap();
        let mut copy = engine();
        apply(
            &mut copy,
            C::LoadPreset {
                preset: Box::new(restored),
            },
        );
        assert_eq!(copy.export_preset("Match", ""), preset);
    }
}

#[test]
fn upsert_preserves_masked_headers_and_applies_explicit_edits() {
    let mut e = studio();
    apply(&mut e, C::UpsertDataSource { source: feed() });
    let mut source = DataSourcePreset::from(&e.snapshot().data_sources[0].redacted_for_api());
    let revision = e.revision();
    apply(
        &mut e,
        C::UpsertDataSource {
            source: source.clone(),
        },
    );
    assert_eq!(e.revision(), revision);
    let DataSourceKind::HttpJson { headers, .. } = &mut source.kind else {
        unreachable!()
    };
    assert_eq!(headers["AUTHorization"], "[REDACTED]");
    headers.insert("X-Token".into(), "replacement".into());
    headers.remove("Secret");
    apply(&mut e, C::UpsertDataSource { source });
    let DataSourceKind::HttpJson { headers, .. } = &e.state().data_sources[0].kind else {
        unreachable!()
    };
    assert_eq!(headers["AUTHorization"], "private-credential");
    assert_eq!(headers["X-Token"], "replacement");
    assert!(!headers.contains_key("Secret"));
}

#[test]
fn feed_urls_and_headers_reject_line_breaks_and_blank_names() {
    for (scheme, websocket) in [
        ("Http", false),
        ("HTTPS", false),
        ("Ws", true),
        ("WSS", true),
    ] {
        for suffix in ["", "\rpath", "\npath"] {
            let url = format!("{scheme}://example.org/{suffix}");
            let kind = if websocket {
                DataSourceKind::WebSocketJson { url }
            } else {
                DataSourceKind::HttpJson {
                    url,
                    poll_interval_ms: 500,
                    headers: std::collections::BTreeMap::new(),
                }
            };
            let source = DataSourcePreset { kind, ..feed() };
            assert_eq!(source.validate().is_ok(), suffix.is_empty());
        }
    }
    for (name, value) in [
        ("", "a"),
        (" \t", "a"),
        ("X\rName", "a"),
        ("X\nName", "a"),
        ("X", "a\rb"),
        ("X", "a\nb"),
    ] {
        let mut source = feed();
        let DataSourceKind::HttpJson { headers, .. } = &mut source.kind else {
            unreachable!()
        };
        headers.insert(name.into(), value.into());
        assert!(source.validate().is_err());
    }
}

#[test]
fn schema_one_without_wave_one_fields() {
    let preset = studio().export_preset("Match", "");
    let mut json = serde_json::to_value(&preset).unwrap();
    for key in ["data_sources", "data_bindings"] {
        json.as_object_mut().unwrap().remove(key);
    }
    let input = json["inputs"][0].as_object_mut().unwrap();
    input.remove("title_config");
    input["dynamic_fields"]
        .as_object_mut()
        .unwrap()
        .remove("hidden_fields");
    let mut legacy = toml::Value::try_from(&preset).unwrap();
    for key in ["data_sources", "data_bindings"] {
        legacy.as_table_mut().unwrap().remove(key);
    }
    let input = legacy["inputs"][0].as_table_mut().unwrap();
    input.remove("title_config");
    input["dynamic_fields"]
        .as_table_mut()
        .unwrap()
        .remove("hidden_fields");
    for (raw, format) in [
        (json.to_string(), PresetFormat::Json),
        (toml::to_string(&legacy).unwrap(), PresetFormat::Toml),
    ] {
        let restored = deserialize_preset(&raw, format).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored, preset);
    }
}

#[test]
fn title_controls_and_atomic_batch() {
    let mut e = studio();
    let input_id = id(1);
    let mut config = TitleConfig::default();
    config.typography.offset_y = f32::NAN;
    reject(
        &mut e,
        C::SetTitleConfig {
            id: input_id,
            config,
        },
    );
    for visible in [false, true] {
        apply(
            &mut e,
            C::SetInputFieldVisibility {
                id: input_id,
                field_name: "score".into(),
                visible,
            },
        );
        assert_eq!(
            e.state().inputs[0]
                .dynamic_fields
                .hidden_fields
                .contains("score"),
            !visible
        );
        apply(
            &mut e,
            C::TriggerTitleAnimation {
                id: input_id,
                phase: TitlePlaybackPhase::Outro,
            },
        );
    }
    apply(
        &mut e,
        C::SetTitleRenderPaused {
            id: input_id,
            paused: true,
        },
    );
    let config = &e.state().inputs[0].title_config;
    assert_eq!(config.trigger_seq, 2);
    assert_eq!(config.desired_phase, TitlePlaybackPhase::Outro);
    assert!(config.animation.render_paused);
    let text = DynamicFieldUpdate::Text {
        input_id,
        field_name: "score".into(),
        value: "4".into(),
    };
    reject(
        &mut e,
        C::ApplyDynamicFieldBatch {
            updates: vec![
                text.clone(),
                DynamicFieldUpdate::Image {
                    input_id: id(2),
                    field_name: "logo".into(),
                    path: "x".into(),
                },
            ],
        },
    );
    let before = e.revision();
    apply(
        &mut e,
        C::ApplyDynamicFieldBatch {
            updates: vec![
                text,
                DynamicFieldUpdate::Image {
                    input_id,
                    field_name: "logo".into(),
                    path: "x".into(),
                },
                DynamicFieldUpdate::Color {
                    input_id,
                    field_name: "accent".into(),
                    rgba: [128; 4],
                },
            ],
        },
    );
    assert_eq!(e.revision(), before + 1);
    let fields = &e.state().inputs[0].dynamic_fields;
    assert_eq!(fields.text["score"], "4");
    assert_eq!(fields.image["logo"], "x");
    assert_eq!(fields.color["accent"], [128; 4]);
}

#[test]
fn source_telemetry_selection_and_cascades() {
    let mut e = studio();
    let mut source = feed();
    let sid = source.id;
    let mut b = binding(sid);
    reject(&mut e, C::UpsertDataBinding { binding: b.clone() });
    apply(
        &mut e,
        C::UpsertDataSource {
            source: source.clone(),
        },
    );
    source.name = "Updated".into();
    apply(
        &mut e,
        C::UpsertDataSource {
            source: source.clone(),
        },
    );
    assert_eq!(e.state().data_sources.len(), 1);
    apply(&mut e, C::MarkPresetSaved);
    apply(&mut e, C::RequestDataSourceRefresh { id: sid });
    apply(
        &mut e,
        C::ReportDataSourceStatus {
            id: sid,
            health: DataSourceHealth::Active,
            row_count: 4,
            last_updated_ms: Some(10),
            preview_fields: (0..99).map(|i| (i.to_string(), "é".repeat(300))).collect(),
        },
    );
    assert!(!e.state().preset_dirty);
    let record = &e.state().data_sources[0];
    assert_eq!(record.preview_fields.len(), 64);
    assert_eq!(record.preview_fields["0"].chars().count(), 256);
    assert_eq!(record.refresh_seq, 1);
    assert_eq!(e.export_preset("", "").data_sources, [source.clone()]);
    apply(&mut e, C::SetDataSourceRow { id: sid, row: 2 });
    for (delta, expected) in [(isize::MAX, 3), (isize::MIN, 0), (1, 1)] {
        apply(&mut e, C::StepDataSourceRow { id: sid, delta });
        assert_eq!(e.state().data_sources[0].selected_row, expected);
    }
    apply(&mut e, C::UpsertDataBinding { binding: b.clone() });
    b.selector = "away.score".into();
    apply(&mut e, C::UpsertDataBinding { binding: b.clone() });
    assert_eq!(e.state().data_bindings, [b.clone()]);
    let mut invalid = e.export_preset("", "");
    invalid.data_sources.clear();
    reject(
        &mut e,
        C::LoadPreset {
            preset: Box::new(invalid),
        },
    );
    apply(
        &mut e,
        C::RemoveDataBinding {
            input_id: b.input_id,
            field_name: b.field_name.clone(),
            target_kind: b.target_kind,
        },
    );
    assert_eq!(e.state().data_bindings, []);
    apply(&mut e, C::UpsertDataBinding { binding: b.clone() });
    apply(&mut e, C::RemoveDataSource { id: sid });
    assert_eq!(e.state().data_bindings, []);
    apply(&mut e, C::UpsertDataSource { source });
    apply(&mut e, C::UpsertDataBinding { binding: b });
    apply(&mut e, C::RemoveInput { id: id(1) });
    assert_eq!(e.state().data_bindings, []);
}

#[test]
fn rejects_bad_feeds() {
    let mut e = studio();
    for kind in [
        DataSourceKind::JsonFile {
            path: " ".into(),
            poll_interval_ms: 500,
        },
        DataSourceKind::CsvFile {
            path: "x".into(),
            poll_interval_ms: 99,
            delimiter: ',',
            has_header: true,
        },
        DataSourceKind::WebSocketJson {
            url: "https://example.org".into(),
        },
        DataSourceKind::HttpJson {
            url: "file:///x".into(),
            poll_interval_ms: 500,
            headers: std::collections::BTreeMap::new(),
        },
        DataSourceKind::HttpJson {
            url: "http://example.org".into(),
            poll_interval_ms: 249,
            headers: std::collections::BTreeMap::new(),
        },
    ] {
        reject(
            &mut e,
            C::UpsertDataSource {
                source: DataSourcePreset { kind, ..feed() },
            },
        );
    }
}
