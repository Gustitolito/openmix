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
