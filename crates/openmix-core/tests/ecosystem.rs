mod common;
use common::{add, apply, engine, id};
use openmix_core::*;

fn device(app_audio: Option<AppAudioTarget>, channels: u8) -> InputSourceConfig {
    InputSourceConfig::AudioDevice {
        device_id: "default".into(),
        sample_rate_hz: None,
        channels,
        loopback: true,
        app_audio,
    }
}
fn camera() -> PtzConfig {
    PtzConfig {
        enabled: true,
        protocol: PtzProtocol::Onvif,
        host: "localhost".into(),
        port: 80,
        camera_address: 2,
        username: "operator".into(),
        password: "private-password".into(),
        profile_token: "main".into(),
        default_speed: 0.8,
        invert_pan: true,
        invert_tilt: true,
        presets: vec![PtzPresetSlot {
            slot: 16,
            name: "wide".into(),
            remote_token: Some("remote".into()),
            pan: -0.2,
            tilt: 0.3,
            zoom: 0.5,
            recall_speed: 0.9,
        }],
    }
}
#[test]
fn browser_policy_and_ranges() {
    let k = InputKind::WebBrowser;
    assert!(!k.is_time_based() && !k.default_has_audio() && k.default_auto_mix());
    let mut b = WebBrowserConfig::default();
    b.validate().unwrap();
    for url in [
        "https://host/path",
        "HTTP://example.org",
        "data:text/html,<b>hi</b>",
        "data:text/html;charset=utf-8,ok",
        "about:blank",
    ] {
        b.url = url.into();
        b.validate().unwrap();
    }
    for url in [
        "",
        "http://",
        "https:bad",
        "about:config",
        "file:///c:/secret",
        "javascript:alert(1)",
        " chrome://settings",
        "edge://a",
        "https://host\n",
        "https://a\u{7f}",
        "data:text/htmlfoo,bad",
        "data:text/plain,hi",
        "data:text/html",
    ] {
        b.url = url.into();
        assert!(b.validate().is_err(), "{url}");
    }
    b.url = format!("https://host/{}", "x".repeat(8192));
    assert!(b.validate().is_err());
    for invalid in [
        WebBrowserConfig {
            width: 63,
            ..Default::default()
        },
        WebBrowserConfig {
            height: 2161,
            ..Default::default()
        },
        WebBrowserConfig {
            fps: 61,
            ..Default::default()
        },
        WebBrowserConfig {
            custom_css: "a".repeat(65537),
            ..Default::default()
        },
    ] {
        assert!(invalid.validate().is_err());
    }
}
#[test]
fn invalid_targets_and_cameras() {
    for name in [String::new(), " ".into(), "x".repeat(261), "x\n".into()] {
        assert!(
            device(
                Some(AppAudioTarget {
                    process_name: name,
                    ..Default::default()
                }),
                2
            )
            .validate()
            .is_err()
        );
    }
    let target = Some(AppAudioTarget {
        pid: Some(42),
        ..Default::default()
    });
    device(target.clone(), 1).validate().unwrap();
    assert!(device(target, 3).validate().is_err());
    for slot in [0, 17, 255] {
        assert!(
            PtzPresetSlot {
                slot,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
    let mut cfg = camera();
    cfg.presets.push(cfg.presets[0].clone());
    assert!(cfg.validate().is_err());
    for invalid in [
        PtzConfig {
            host: String::new(),
            ..camera()
        },
        PtzConfig {
            port: 0,
            ..camera()
        },
        PtzConfig {
            camera_address: 8,
            ..camera()
        },
        PtzConfig {
            default_speed: f32::NAN,
            ..camera()
        },
    ] {
        assert!(invalid.validate().is_err());
    }
}
#[test]
fn credentials_and_runtime_have_separate_lifetimes() {
    let mut studio = engine();
    let id = add(&mut studio, id(1), "test", InputSourceConfig::Blank);
    let cfg = camera();
    assert_eq!(cfg.redacted().password, "***");
    assert!(!format!("{cfg:?}").contains(&cfg.password));
    assert!(format!("{cfg:?}").contains("***"));
    assert_eq!(PtzConfig::default().redacted().password, "");
    apply(
        &mut studio,
        CoreCommand::SetInputPtzConfig {
            id,
            config: Some(cfg),
        },
    );
    apply(&mut studio, CoreCommand::MarkPresetSaved);
    apply(
        &mut studio,
        CoreCommand::ReportPtzStatus {
            id,
            status: PtzRuntimeStatus {
                connected: true,
                ..Default::default()
            },
        },
    );
    apply(
        &mut studio,
        CoreCommand::ReportExternalOutputStatus {
            backend: "mock".into(),
            frames_sent: 99,
            last_error: Some("lost".into()),
        },
    );
    assert!(!studio.state().preset_dirty);
    let public = serde_json::to_string(studio.state()).unwrap();
    assert!(!public.contains("private-password") && public.contains("***"));
    let preset = studio.export_preset("test", "");
    apply(
        &mut studio,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    assert_eq!(
        studio.state().inputs[0].ptz_status,
        PtzRuntimeStatus::default()
    );
    assert_eq!(
        studio.state().outputs.external,
        ExternalOutputState::default()
    );
}
#[test]
fn both_formats_preserve_configuration_and_reset_removed_route() {
    let mut studio = engine();
    let input = add(
        &mut studio,
        id(1),
        "browser",
        InputSourceConfig::WebBrowser(WebBrowserConfig::default()),
    );
    let config = WebBrowserConfig {
        url: "data:text/html,Hello".into(),
        width: 320,
        height: 180,
        fps: 15,
        transparent_background: false,
        custom_css: "body { color: red }".into(),
        mute_audio: false,
        shutdown_when_not_visible: true,
        refresh_on_program: true,
    };
    apply(
        &mut studio,
        CoreCommand::UpdateWebBrowserConfig { id: input, config },
    );
    add(
        &mut studio,
        id(2),
        "audio",
        device(
            Some(AppAudioTarget {
                process_name: "player".into(),
                pid: Some(123),
                window_title: Some("Music".into()),
                exclude_target: true,
            }),
            2,
        ),
    );
    apply(
        &mut studio,
        CoreCommand::SetInputPtzConfig {
            id: input,
            config: Some(camera()),
        },
    );
    apply(
        &mut studio,
        CoreCommand::SetExternalOutputSource {
            source: OutputRoutingSource::Input(input),
        },
    );
    apply(
        &mut studio,
        CoreCommand::SetVirtualCameraName {
            name: "Stage".into(),
        },
    );
    let preset = studio.export_preset("test", "");
    for format in [PresetFormat::Json, PresetFormat::Toml] {
        let parsed =
            deserialize_preset(&serialize_preset(&preset, format).unwrap(), format).unwrap();
        assert_eq!(parsed, preset);
        apply(
            &mut studio,
            CoreCommand::LoadPreset {
                preset: Box::new(parsed),
            },
        );
        assert_eq!(studio.export_preset("test", ""), preset);
    }
    apply(&mut studio, CoreCommand::RemoveInput { id: input });
    assert_eq!(
        studio.state().outputs.external.source,
        OutputRoutingSource::Program
    );
}
#[test]
fn schema_one_legacy_fields_default_in_json_and_toml() {
    assert_eq!(PRESET_SCHEMA_VERSION, 1);
    let mut studio = engine();
    add(&mut studio, id(1), "legacy", device(None, 2));
    for minor in 1..=5 {
        let mut old = serde_json::to_value(studio.export_preset("legacy", "")).unwrap();
        old["metadata"]["created_with"] = format!("openmix-core 0.{minor}.0").into();
        let outputs = old["outputs_config"].as_object_mut().unwrap();
        outputs.remove("external_source");
        outputs.remove("virtual_camera_name");
        if minor < 5 {
            old.as_object_mut().unwrap().remove("replay");
        }
        if minor < 4 {
            old.as_object_mut().unwrap().remove("data_sources");
            old.as_object_mut().unwrap().remove("data_bindings");
            old["inputs"][0]
                .as_object_mut()
                .unwrap()
                .remove("title_config");
        }
        let parsed = deserialize_preset(&old.to_string(), PresetFormat::Json).unwrap();
        let mut tree = toml::Value::try_from(&parsed).unwrap();
        let outputs = tree["outputs_config"].as_table_mut().unwrap();
        outputs.remove("external_source");
        outputs.remove("virtual_camera_name");
        if minor < 5 {
            tree.as_table_mut().unwrap().remove("replay");
        }
        if minor < 4 {
            tree.as_table_mut().unwrap().remove("data_sources");
            tree.as_table_mut().unwrap().remove("data_bindings");
            tree["inputs"][0]
                .as_table_mut()
                .unwrap()
                .remove("title_config");
        }
        let parsed_toml =
            deserialize_preset(&toml::to_string(&tree).unwrap(), PresetFormat::Toml).unwrap();
        assert_eq!(parsed, parsed_toml);
        for preset in [parsed, parsed_toml] {
            apply(
                &mut studio,
                CoreCommand::LoadPreset {
                    preset: Box::new(preset),
                },
            );
            assert_eq!(
                studio.state().outputs.external,
                ExternalOutputState::default()
            );
            assert!(studio.state().inputs[0].ptz.is_none());
            assert_eq!(studio.state().inputs[0].source, device(None, 2));
        }
    }
}
#[test]
fn slot_edits_are_sorted_and_transactional() {
    let mut studio = engine();
    let id = add(&mut studio, id(1), "ptz", InputSourceConfig::Blank);
    apply(
        &mut studio,
        CoreCommand::SetInputPtzConfig {
            id,
            config: Some(camera()),
        },
    );
    let save = |slot, zoom| CoreCommand::PtzSavePreset {
        id,
        slot,
        name: Some("close".into()),
        remote_token: None,
        pan: None,
        tilt: None,
        zoom: Some(zoom),
        recall_speed: None,
    };
    apply(&mut studio, save(3, 0.8));
    let before = studio.snapshot();
    for cmd in [save(0, 0.5), save(17, 0.5), save(3, 1.1)] {
        assert!(studio.apply(cmd).is_err());
        assert_eq!(studio.state(), &before);
    }
    assert_eq!(before.inputs[0].ptz.as_ref().unwrap().presets[0].slot, 3);
    apply(&mut studio, CoreCommand::PtzRemovePreset { id, slot: 3 });
    assert_eq!(studio.state().inputs[0].ptz, Some(camera()));
}
