use crate::{
    XmlRootMode,
    shortcuts::*,
    xml::{
        format_xml_bool, format_xml_float,
        xpath::{XPathError, evaluate_xpath},
    },
};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[test]
fn xml_scalar_formatting() {
    assert_eq!(
        [format_xml_bool(true), format_xml_bool(false)],
        ["True", "False"]
    );
    for (v, s) in [
        (100.0, "100"),
        (0.412, "0.412"),
        (-0.5, "-0.5"),
        (-0.0, "0"),
        (-0.00001, "0"),
        (0.23567, "0.2357"),
        (f32::INFINITY, "0"),
        (f32::NAN, "0"),
    ] {
        assert_eq!(format_xml_float(v), s);
    }
}

#[test]
fn xpath_normalizes_roots_and_extracts_direct_text() {
    for mode in [
        XmlRootMode::OpenMix,
        XmlRootMode::CompatAlias("studio".into()),
    ] {
        let tag = mode.effective_root_tag().unwrap();
        let xml = format!(
            r#"<{tag} id="root"><inputs><input number="1">First</input><input number="2" key="a&amp;b">LowerThird
            <text name="Head/line">&lt;Breaking&gt; &amp; &quot;News&quot; &apos;!</text>
            </input></inputs><overlay number="1"/><recording>True</recording><input2></input2></{tag}>"#
        );
        let run = |s: &str| evaluate_xpath(&xml, s, &mode);
        assert_eq!(run("@id").unwrap(), "root");
        for prefix in ["openmix", tag] {
            for (tail, expected) in [
                ("inputs/input[1]", "First"),
                ("inputs/input[2]", "LowerThird"),
                ("inputs/input[@number='2']/@key", "a&b"),
                (
                    "inputs/input[@key='a&b']/text[@name=\"Head/line\"]",
                    "<Breaking> & \"News\" '!",
                ),
                ("overlay", ""),
                ("input2", ""),
                ("recording", "True"),
            ] {
                assert_eq!(run(&format!("/{prefix}/{tail}")).unwrap(), expected);
                assert_eq!(run(&format!("{prefix}/{tail}")).unwrap(), expected);
            }
        }
        for path in [
            "other/active",
            "openmix/inputs/input[3]",
            "openmix/@missing",
            "openmix/inputs/input[@key='other']",
        ] {
            assert_eq!(run(path), Err(XPathError::PathNotFound));
        }
        for path in [
            "",
            "/",
            "openmix/",
            "openmix//recording",
            "openmix/@id/foo",
            "openmix/input[0]",
            "openmix/input[-1]",
            "openmix/input[abc]",
            "openmix/input[",
            "openmix/input[@x=a]",
            "openmix/input[@x='a]",
            "openmix/input[1][2]",
        ] {
            assert!(
                matches!(run(path), Err(XPathError::InvalidXPath(_))),
                "{path}"
            );
        }
    }
}

fn rule() -> ShortcutRule {
    ShortcutRule {
        id: Uuid::nil(),
        title: "Auto".into(),
        enabled: true,
        trigger: TriggerSource::InputEvent {
            input: InputId(Uuid::nil()),
            kind: InputTriggerKind::OnTransitionIn,
        },
        action: ShortcutAction {
            function: "Cut".into(),
            target: Some(InputTarget::Dynamic(DynamicSlot::Slot2)),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    }
}

#[test]
fn shortcut_wire_model_and_recursion_guard() {
    let mut r = rule();
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(
        json["trigger"]["InputEvent"]["input"],
        Uuid::nil().to_string()
    );
    assert_eq!(json["action"]["target"]["Dynamic"], "Slot2");
    assert_eq!(serde_json::from_value::<ShortcutRule>(json).unwrap(), r);
    for kind in [
        InputTriggerKind::OnTransitionIn,
        InputTriggerKind::OnTransitionOut,
    ] {
        r.trigger = TriggerSource::InputEvent {
            input: InputId(Uuid::nil()),
            kind,
        };
        for f in [
            "cUT",
            "Fade",
            "SetFader",
            "SlideReverse",
            "Transition4",
            "Stinger2",
            "Stinger8",
            "CancelTransition",
        ] {
            r.action.function = f.into();
            r.action.mix = MixId::Main;
            assert!(validate_shortcut_rule(&r).is_err());
            r.action.mix = MixId::Mix2;
            validate_shortcut_rule(&r).unwrap();
        }
        r.action.mix = MixId::Main;
        r.action.function = "AudioOn".into();
        validate_shortcut_rule(&r).unwrap();
    }
    r.trigger = TriggerSource::Keyboard {
        key: "Space".into(),
        global: false,
        modifiers: KeyModifiers::default(),
    };
    r.action.function = "Cut".into();
    validate_shortcut_rule(&r).unwrap();
}

#[test]
fn independent_sliding_windows_release_each_accepted_slot() {
    let mut limiter = TriggerRateLimiter::default();
    let now = Instant::now();
    let id = Uuid::nil();
    for i in 0..8 {
        assert_eq!(
            limiter.check_and_record(id, now + Duration::from_millis(200 * i)),
            i < 5
        );
    }
    assert!(limiter.check_and_record(Uuid::new_v4(), now + Duration::from_secs(2)));
    assert!(!limiter.check_and_record(id, now + Duration::from_millis(9999)));
    assert!(limiter.check_and_record(id, now + Duration::from_secs(10)));
    assert!(!limiter.check_and_record(id, now + Duration::from_secs(10)));
    assert!(limiter.check_and_record(id, now + Duration::from_millis(10200)));
}

#[test]
fn faders_and_mock_devices() {
    for (f, n, v) in [
        ("SetBusGVolume", 0.75, 75.0),
        ("setbalance", 0.0, -1.0),
        ("SetFader", 1.1, 1.0),
        ("SetZoom", 0.5, 5.0),
        ("SetPanX", 0.25, -2.0),
    ] {
        assert_eq!(scale_normalized_control_value(f, n), Some(v));
    }
    assert_eq!(scale_normalized_control_value("Cut", 1.0), None);
    assert_eq!(scale_normalized_control_value("SetFader", f32::NAN), None);
    let midi = MockMidiBackend::default();
    let event = MidiInboundEvent {
        device: "test".into(),
        channel: 1,
        kind: MidiMessageKind::ControlChange,
        number: 7,
        value: 64,
        seq: 1,
        generation: 0,
    };
    let mut rx = midi.take_inbound_rx().unwrap();
    assert!(midi.take_inbound_rx().is_none());
    midi.inbound_sender().try_send(event.clone()).unwrap();
    assert_eq!(rx.try_recv().unwrap(), event);
    midi.send_message(None, [0x90, 60, 127]).unwrap();
    midi.send_message(Some("test"), [0x80, 60, 0]).unwrap();
    assert_eq!(
        midi.take_sent(),
        [
            (None, [0x90, 60, 127]),
            (Some("test".into()), [0x80, 60, 0])
        ]
    );
    assert_eq!(midi.take_sent(), []);
    let osc = MockOscBackend::default();
    let addr = "127.0.0.1:9000".parse().unwrap();
    let event = OscInboundEvent {
        source: addr,
        address: "/fader".into(),
        value: Some(0.5),
        seq: 1,
        generation: 0,
    };
    osc.inbound_sender().try_send(event.clone()).unwrap();
    assert_eq!(osc.take_inbound_rx().unwrap().try_recv().unwrap(), event);
    assert!(osc.take_inbound_rx().is_none());
    osc.send_osc(addr, "/level", 0.5).unwrap();
    assert_eq!(osc.take_sent(), [(addr, "/level".into(), 0.5)]);
}
