//! Only scrub the copy. Never serialize the original or log a decoder error.
use openmix_core::{
    DataSourceKind, InputSourceConfig as Source, PresetFormat, ReplayStorageMode, StudioPreset,
    StudioSnapshot, deserialize_preset, serialize_preset,
};

pub const MAX_BYTES: u64 = 16 * 1024 * 1024;

// Allow local media paths but not FFmpeg protocol handlers or network shares.
fn remote(value: &str) -> bool {
    let path = value.trim_start();
    let path = if path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && matches!(path.as_bytes().get(1..3), Some(b":/" | b":\\"))
    {
        &path[2..]
    } else {
        path
    };
    path.contains([':', '?']) || path.starts_with("//") || path.starts_with("\\\\")
}

fn sensitive(value: &str) -> bool {
    let text = value.to_ascii_lowercase();
    [
        "://",
        "authorization:",
        "bearer ",
        "passphrase=",
        "password=",
        "token=",
        "api_key=",
        "streamkey=",
        "stream_key=",
        "data:text/",
    ]
    .iter()
    .any(|part| text.contains(part))
}

fn scrub(value: &mut String) {
    if sensitive(value) {
        "Removed".clone_into(value);
    }
}

fn private_source(source: &Source) -> bool {
    match source {
        Source::NetworkStream { .. } | Source::WebBrowser(_) | Source::Call(_) => true,
        Source::VideoFile { path }
        | Source::Image { path }
        | Source::AudioFile { path }
        | Source::ImageSequence {
            directory: path, ..
        } => remote(path),
        Source::Title { template_path } => remote(
            template_path
                .strip_prefix("builtin://")
                .unwrap_or(template_path),
        ),
        Source::Playlist { items, .. } => items
            .iter()
            .any(|item| remote(&item.path) || sensitive(&item.title)),
        Source::AudioDevice { device_id, .. } | Source::CaptureDevice { device_id, .. } => {
            sensitive(device_id)
        }
        Source::ScreenCapture {
            target: openmix_core::ScreenCaptureTarget::Window { title_hint, .. },
            ..
        } => sensitive(title_hint),
        Source::Blank
        | Source::Color { .. }
        | Source::TestPattern { .. }
        | Source::ScreenCapture { .. }
        | Source::Virtual { .. }
        | Source::Mix { .. }
        | Source::Replay(_) => false,
    }
}

fn scrub_trim(skips: &mut [openmix_core::SkipSegment], cues: &mut [openmix_core::CuePoint]) {
    for skip in skips {
        if let Some(label) = &mut skip.label {
            scrub(label);
        }
    }
    for cue in cues {
        scrub(&mut cue.label);
    }
}

fn sanitize(preset: &mut StudioPreset) {
    preset.captions.enabled = false;
    preset.captions.allow_remote_stt = false;
    preset.captions.stt_endpoint_url.clear();
    preset.captions.stt_command_path.clear();
    preset.captions.stt_model_path.clear();
    // Profiles and labels may contain entire private endpoints.
    "Recovered".clone_into(&mut preset.metadata.name);
    preset.metadata.description.clear();
    preset.metadata.created_with.clear();
    for channel in &mut preset.outputs_config.stream_channels {
        channel.destination_label.clear();
        channel.profile_name.clear();
    }
    preset.outputs_config.recording_profile.clear();
    scrub(&mut preset.outputs_config.virtual_camera_name);
    scrub(&mut preset.rundown.name);
    for cue in &mut preset.rundown.cues {
        scrub(&mut cue.title);
        if let Some(notes) = &mut cue.notes {
            scrub(notes);
        }
    }
    for bus in &mut preset.audio.buses {
        scrub(&mut bus.name);
    }
    // Untyped command arguments can be bare keys.
    preset.dynamic_slots.values = Default::default();
    if remote(&preset.replay.config.storage_directory) {
        preset.replay.config.storage_directory.clear();
        preset.replay.config.storage_mode = ReplayStorageMode::Ram;
    }

    for input in &mut preset.inputs {
        input.ptz = None;
        if private_source(&input.source) {
            // Keep IDs, graph references, mixer settings and transforms.
            input.source = Source::Blank;
            input.playback.skip_segments.clear();
            input.playback.cues.clear();
            input.title = format!("Offline {}", input.slot.index() + 1);
            input.short_title.clone_from(&input.title);
            input.dynamic_fields = openmix_core::InputDynamicFields::default();
        }
        scrub_trim(&mut input.playback.skip_segments, &mut input.playback.cues);
        if let Source::Playlist { items, .. } = &mut input.source {
            for item in items {
                scrub_trim(&mut item.skip_segments, &mut item.cues);
            }
        }
        scrub(&mut input.title);
        scrub(&mut input.short_title);
        scrub(&mut input.title_config.typography.font_family);
        let fields = &mut input.dynamic_fields;
        fields
            .image
            .retain(|key, path| !sensitive(key) && !remote(path));
        fields
            .text
            .retain(|key, value| !sensitive(key) && !sensitive(value));
        fields.color.retain(|key, _| !sensitive(key));
        fields.hidden_fields.retain(|key| !sensitive(key));
    }
    for source in &mut preset.data_sources {
        scrub(&mut source.name);
        source.enabled = false;
        match &mut source.kind {
            DataSourceKind::HttpJson { url, headers, .. } => {
                // Validation requires a URL with a host even if disabled.
                "https://removed.invalid/".clone_into(url);
                headers.clear();
            }
            DataSourceKind::WebSocketJson { url } => "wss://removed.invalid/".clone_into(url),
            DataSourceKind::JsonFile { path, .. } | DataSourceKind::CsvFile { path, .. } => {
                if remote(path) {
                    "removed".clone_into(path);
                }
            }
        }
    }
    // Feed responses can contain private values.
    for binding in &mut preset.data_bindings {
        if let Some(input) = preset
            .inputs
            .iter_mut()
            .find(|input| input.id == binding.input_id)
        {
            input.dynamic_fields.text.remove(&binding.field_name);
            input.dynamic_fields.image.remove(&binding.field_name);
        }
        scrub(&mut binding.format_template);
        scrub(&mut binding.fallback);
    }
    preset
        .data_bindings
        .retain(|b| !sensitive(&b.field_name) && !sensitive(&b.selector));
    preset.audio.ducking.enabled = false;
    for rule in &mut preset.audio.ducking.rules {
        scrub(&mut rule.name);
    }
    sanitize_auto_switch(preset);
    sanitize_automation(preset);
}

fn target_is_sensitive(target: Option<&openmix_core::InputTarget>) -> bool {
    matches!(target, Some(openmix_core::InputTarget::Title(title)) if sensitive(title))
}

// A recovered studio must never expose remote network listeners, transmit to
// external hosts, or fire MIDI/OSC hardware without explicit operator action.
fn sanitize_automation(preset: &mut StudioPreset) {
    let automation = &mut preset.automation;
    automation.midi_osc.osc_enabled = false;
    automation.midi_osc.midi_enabled = false;
    automation.midi_osc.allow_remote_osc = false;
    openmix_core::DEFAULT_OSC_LISTEN_HOST.clone_into(&mut automation.midi_osc.osc_listen_host);
    automation.midi_osc.midi_input_device = None;
    automation.midi_osc.midi_output_device = None;

    for macro_def in &mut automation.macros {
        scrub(&mut macro_def.name);
        scrub(&mut macro_def.description);
        for step in &mut macro_def.steps {
            scrub(&mut step.label);
            if let openmix_core::MacroStepKind::Function {
                function,
                target,
                value,
                selected_name,
                ..
            } = &mut step.kind
            {
                // Clearing a sensitive Title target to None would redirect
                // functions like CutDirect onto Preview; disable the step too.
                if target_is_sensitive(target.as_ref()) {
                    *target = None;
                    step.enabled = false;
                }
                scrub(function);
                scrub(value);
                if let Some(name) = selected_name {
                    scrub(name);
                }
            }
        }
    }

    // Drop any trigger rule whose semantic trigger identifier contains secrets,
    // or whose OSC address is sensitive (avoiding collapsing unrelated rules to /removed).
    automation.shortcuts.retain(|rule| match &rule.trigger {
        openmix_core::PersistedTriggerSource::Keyboard { key, .. } => !sensitive(key),
        openmix_core::PersistedTriggerSource::Http { endpoint_tag } => !sensitive(endpoint_tag),
        openmix_core::PersistedTriggerSource::Tcp { command_tag } => !sensitive(command_tag),
        openmix_core::PersistedTriggerSource::WebSocket { client_tag } => !sensitive(client_tag),
        openmix_core::PersistedTriggerSource::Osc { address } => !sensitive(address),
        _ => true,
    });
    for rule in &mut automation.shortcuts {
        scrub(&mut rule.title);
        scrub(&mut rule.action.function);
        // Disable rather than letting a cleared Title target redirect to Preview.
        if target_is_sensitive(rule.action.target.as_ref()) {
            rule.action.target = None;
            rule.enabled = false;
        }
        scrub(&mut rule.action.value);
        if let Some(name) = &mut rule.action.selected_name {
            scrub(name);
        }
        if let openmix_core::PersistedTriggerSource::Midi {
            device: Some(name), ..
        } = &mut rule.trigger
        {
            scrub(name);
        }
    }

    automation.activators.retain(|rule| match &rule.target {
        openmix_core::PersistedActivatorTarget::OscOut { target_addr, .. } => {
            openmix_core::validate_osc_target_addr(target_addr, false).is_ok()
        }
        openmix_core::PersistedActivatorTarget::MidiOut { .. } => true,
    });
    for rule in &mut automation.activators {
        match &mut rule.target {
            openmix_core::PersistedActivatorTarget::MidiOut {
                device: Some(name), ..
            } => scrub(name),
            openmix_core::PersistedActivatorTarget::OscOut { address, .. }
                if sensitive(address) =>
            {
                "/removed".clone_into(address);
            }
            _ => {}
        }
    }
}

// A recovered studio must never cut cameras without explicit operator action.
fn sanitize_auto_switch(preset: &mut StudioPreset) {
    preset.auto_switch.enabled = false;
    for rule in &mut preset.auto_switch.speakers {
        scrub(&mut rule.label);
    }
}

pub fn encode(snapshot: &StudioSnapshot) -> Option<String> {
    let mut preset = StudioPreset::from_snapshot(snapshot, "Recovered", "");
    sanitize(&mut preset);
    let bytes = serialize_preset(&preset, PresetFormat::Json).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    // Never rotate out a previous generation for an unreadable replacement.
    decode(&bytes)?;
    Some(bytes)
}

pub fn decode(text: &str) -> Option<StudioPreset> {
    let mut preset = deserialize_preset(text, PresetFormat::Json).ok()?;
    // Valid v1 data may have been produced by an earlier version.
    sanitize(&mut preset);
    preset.validate().ok()?;
    Some(preset)
}

#[test]
fn recovered_captions_are_disarmed_and_private() {
    let mut snapshot =
        openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
    snapshot.captions.config = openmix_core::CaptionConfig {
        enabled: true,
        allow_remote_stt: true,
        stt_endpoint_url: "https://secret@example.org/".into(),
        stt_command_path: "secret-cli".into(),
        stt_model_path: "secret-model".into(),
        ..Default::default()
    };
    let text = encode(&snapshot).unwrap();
    assert!(!text.contains("secret"));
    let config = decode(&text).unwrap().captions;
    assert!(!config.enabled && !config.allow_remote_stt);
    assert!(
        config.stt_endpoint_url.is_empty()
            && config.stt_command_path.is_empty()
            && config.stt_model_path.is_empty()
    );
}

#[test]
fn recovery_disarms_and_scrubs_ducking() {
    let mut snapshot =
        openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
    snapshot.audio.ducking.enabled = true;
    snapshot
        .audio
        .ducking
        .rules
        .push(openmix_core::AutoDuckRule {
            name: "https://secret@example.org/".into(),
            ..Default::default()
        });
    let text = encode(&snapshot).unwrap();
    assert!(!text.contains("secret"));
    let preset = decode(&text).unwrap();
    assert!(!preset.audio.ducking.enabled);
    assert_eq!(preset.audio.ducking.rules.len(), 1);
    preset.validate().unwrap();
}

#[test]
#[allow(clippy::too_many_lines)]
fn recovered_automation_is_disarmed_loopback_only_and_scrubbed() {
    use openmix_core::{
        MacroDefinition, MacroStep, MacroStepKind, MidiOscSettings, PersistedActivatorKind,
        PersistedActivatorRule, PersistedActivatorTarget, PersistedMidiMessageKind,
        PersistedShortcutAction, PersistedShortcutRule, PersistedTriggerSource,
    };
    let mut snapshot =
        openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
    snapshot.automation.midi_osc = MidiOscSettings {
        osc_enabled: true,
        osc_listen_host: "0.0.0.0".into(),
        osc_listen_port: 9001,
        allow_remote_osc: true,
        midi_enabled: true,
        midi_input_device: Some("Secret MIDI In".into()),
        midi_output_device: Some("Secret MIDI Out".into()),
    };
    snapshot.automation.macros.push(MacroDefinition {
        id: uuid::Uuid::new_v4(),
        name: "https://user:pass@secret/macro".into(),
        description: "token=supersecret".into(),
        category: openmix_core::InputCategory::None,
        allow_concurrent: false,
        steps: vec![MacroStep {
            enabled: true,
            label: "password=123".into(),
            continue_on_error: false,
            kind: MacroStepKind::Function {
                function: "SetText".into(),
                target: None,
                value: "bearer secret".into(),
                duration_ms: 0,
                selected_name: Some("api_key=abc".into()),
                selected_index: None,
                mix: openmix_core::MixId::Main,
                channel: None,
            },
        }],
    });
    snapshot.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "token=shh".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/hook/token=secret".into(),
        },
        action: PersistedShortcutAction {
            function: "Cut".into(),
            target: None,
            value: "password=xyz".into(),
            duration_ms: 0,
            selected_name: Some("stream_key=999".into()),
            selected_index: None,
            mix: openmix_core::MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    });
    snapshot.automation.activators.push(PersistedActivatorRule {
        id: uuid::Uuid::new_v4(),
        kind: PersistedActivatorKind::Recording,
        input: None,
        target: PersistedActivatorTarget::OscOut {
            target_addr: "192.0.2.10:9000".into(),
            address: "/remote/tally".into(),
        },
    });
    snapshot.automation.activators.push(PersistedActivatorRule {
        id: uuid::Uuid::new_v4(),
        kind: PersistedActivatorKind::Recording,
        input: None,
        target: PersistedActivatorTarget::OscOut {
            target_addr: "127.0.0.1:9002".into(),
            address: "/local/token=secret".into(),
        },
    });
    snapshot.automation.activators.push(PersistedActivatorRule {
        id: uuid::Uuid::new_v4(),
        kind: PersistedActivatorKind::FadeToBlack,
        input: None,
        target: PersistedActivatorTarget::MidiOut {
            device: Some("token=midisecret".into()),
            channel: 1,
            kind: PersistedMidiMessageKind::NoteOn,
            number: 60,
            on_value: 127,
            off_value: 0,
        },
    });

    let text = encode(&snapshot).expect("recovery encode must succeed");
    assert!(!text.contains("secret"));
    assert!(!text.contains("192.0.2.10"));
    assert!(!text.contains("Secret MIDI"));
    let recovered = decode(&text).expect("recovery decode must validate");
    let mo = &recovered.automation.midi_osc;
    assert!(!mo.osc_enabled && !mo.midi_enabled && !mo.allow_remote_osc);
    assert_eq!(mo.osc_listen_host, "127.0.0.1");
    assert_eq!(mo.osc_listen_port, 9001);
    assert!(mo.midi_input_device.is_none() && mo.midi_output_device.is_none());
    assert_eq!(recovered.automation.activators.len(), 2);
    assert!(
        recovered.automation.shortcuts.is_empty(),
        "sensitive OSC trigger rule must be removed rather than collapsed to /removed"
    );
    assert!(matches!(
        &recovered.automation.activators[0].target,
        PersistedActivatorTarget::OscOut { address, .. } if address == "/removed"
    ));
    assert!(matches!(
        &recovered.automation.activators[1].target,
        PersistedActivatorTarget::MidiOut { device: Some(d), .. } if d == "Removed"
    ));

    // Verify exhaustive scrubbing across every remaining string-bearing variant (H5).
    let mut s2 =
        openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
    s2.automation.macros.push(MacroDefinition {
        id: uuid::Uuid::new_v4(),
        name: "M".into(),
        description: String::new(),
        category: openmix_core::InputCategory::None,
        allow_concurrent: false,
        steps: vec![MacroStep {
            enabled: true,
            label: String::new(),
            continue_on_error: false,
            kind: MacroStepKind::Function {
                function: "token=M_FN_SECRET".into(),
                target: Some(openmix_core::InputTarget::Title(
                    "password=M_TITLE_SECRET".into(),
                )),
                value: "api_key=M_VAL_SECRET".into(),
                duration_ms: 0,
                selected_name: Some("stream_key=M_SEL_SECRET".into()),
                selected_index: None,
                mix: openmix_core::MixId::Main,
                channel: None,
            },
        }],
    });
    for trig in [
        PersistedTriggerSource::Keyboard {
            key: "token=KB_SECRET".into(),
            modifiers: openmix_core::PersistedKeyModifiers::default(),
            global: false,
        },
        PersistedTriggerSource::Http {
            endpoint_tag: "token=HTTP_SECRET".into(),
        },
        PersistedTriggerSource::Tcp {
            command_tag: "token=TCP_SECRET".into(),
        },
        PersistedTriggerSource::WebSocket {
            client_tag: "token=WS_SECRET".into(),
        },
    ] {
        s2.automation.shortcuts.push(PersistedShortcutRule {
            id: uuid::Uuid::new_v4(),
            title: "T".into(),
            enabled: true,
            trigger: trig,
            action: PersistedShortcutAction {
                function: "token=ACT_FN_SECRET".into(),
                target: Some(openmix_core::InputTarget::Title(
                    "token=ACT_TITLE_SECRET".into(),
                )),
                value: String::new(),
                duration_ms: 0,
                selected_name: None,
                selected_index: None,
                mix: openmix_core::MixId::Main,
                channel: None,
                delay_ms: 0,
            },
        });
    }
    s2.automation.shortcuts.push(PersistedShortcutRule {
        id: uuid::Uuid::new_v4(),
        title: "Keep".into(),
        enabled: true,
        trigger: PersistedTriggerSource::Osc {
            address: "/ok".into(),
        },
        action: PersistedShortcutAction {
            function: "bearer SC_FN_SECRET".into(),
            target: Some(openmix_core::InputTarget::Title(
                "bearer SC_TITLE_SECRET".into(),
            )),
            value: String::new(),
            duration_ms: 0,
            selected_name: None,
            selected_index: None,
            mix: openmix_core::MixId::Main,
            channel: None,
            delay_ms: 0,
        },
    });
    let text2 = encode(&s2).expect("exhaustive recovery encode must succeed");
    for marker in [
        "M_FN_SECRET",
        "M_TITLE_SECRET",
        "M_VAL_SECRET",
        "M_SEL_SECRET",
        "KB_SECRET",
        "HTTP_SECRET",
        "TCP_SECRET",
        "WS_SECRET",
        "ACT_FN_SECRET",
        "ACT_TITLE_SECRET",
        "SC_FN_SECRET",
        "SC_TITLE_SECRET",
    ] {
        assert!(!text2.contains(marker), "leaked secret marker: {marker}");
    }
    let dec2 = decode(&text2).expect("exhaustive recovery decode must validate");
    assert_eq!(dec2.automation.shortcuts.len(), 1);
    assert!(
        !dec2.automation.shortcuts[0].enabled,
        "shortcut whose Title target was sensitive must be disabled, not redirected to Preview"
    );
    assert_eq!(dec2.automation.macros[0].steps.len(), 1);
    assert!(
        !dec2.automation.macros[0].steps[0].enabled,
        "macro step whose Title target was sensitive must be disabled, not redirected to Preview"
    );
}
