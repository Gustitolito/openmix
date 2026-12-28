mod common;
use common::{add_color, apply, engine};
use openmix_core::{
    CaptionAudioSource, CaptionConfig, CaptionSttStatus, CoreCommand as C, StudioEventKind,
    StudioPreset, wrap_caption_lines,
};
use std::time::Duration;

fn cue(text: &str, is_final: bool) -> C {
    C::PushCaptionText {
        text: text.into(),
        is_final,
        speaker: Some(" Ana ".into()),
    }
}

#[test]
fn interim_rollup_clear_and_expiry() {
    assert_eq!(wrap_caption_lines("a\0  bc\nññññé", 3, 2), ["ñññ", "ñé"]);
    let mut e = engine();
    apply(&mut e, C::SetCaptionsEnabled { enabled: true });
    apply(&mut e, C::MarkPresetSaved);
    apply(&mut e, cue("hello", true));
    apply(&mut e, cue("draft", false));
    apply(&mut e, cue("final", true));
    let r = e.snapshot().captions.runtime;
    assert_eq!(r.active_lines, ["Ana: hello Ana: final"]);
    assert_eq!(r.recent_cues.len(), 2);
    assert_eq!(r.interim_text, "");
    e.tick(Duration::from_millis(5999));
    assert_eq!(e.snapshot().captions.runtime.active_lines, r.active_lines);
    e.tick(Duration::from_millis(1));
    assert_eq!(e.snapshot().captions.runtime.active_lines.len(), 0);
    apply(&mut e, cue("again", true));
    assert_eq!(e.snapshot().captions.runtime.active_lines, ["Ana: again"]);
    apply(&mut e, C::ClearCaptions);
    for _ in 0..35 {
        apply(&mut e, cue(&"á".repeat(300), true));
    }
    let r = e.snapshot().captions.runtime;
    assert_eq!(r.recent_cues.len(), 32);
    assert_eq!(r.recent_cues[0].text.len(), 512);
    assert!(r.recent_cues.windows(2).all(|p| p[0].id < p[1].id));
    apply(
        &mut e,
        C::ReportCaptionRuntimeStatus {
            stt_status: CaptionSttStatus::Error("http://secret@host".into()),
            cea608_packets_emitted: Some(9),
        },
    );
    assert!(!e.snapshot().preset_dirty);
    assert!(
        !serde_json::to_string(&e.snapshot())
            .unwrap()
            .contains("secret")
    );
}
#[test]
fn history_rack_and_persistence() {
    let mut e = engine();
    let input = add_color(&mut e, 1, "Audio");
    let config = CaptionConfig {
        enabled: true,
        audio_source: CaptionAudioSource::Input(input),
        clear_after_ms: 0,
        ..Default::default()
    };
    apply(
        &mut e,
        C::SetCaptionConfig {
            config: config.clone(),
        },
    );
    apply(&mut e, cue("live", true));
    let out = e.apply(C::Undo).unwrap();
    assert!(
        out.events
            .iter()
            .any(|event| matches!(event.kind, StudioEventKind::CaptionsUpdated))
    );
    assert!(e.snapshot().captions.config.is_default());
    apply(&mut e, C::Redo);
    assert_eq!(e.snapshot().captions.config, config);
    let preset = StudioPreset::from_snapshot(&e.snapshot(), "captions", "");
    for format in [
        openmix_core::PresetFormat::Json,
        openmix_core::PresetFormat::Toml,
    ] {
        let encoded = openmix_core::serialize_preset(&preset, format).unwrap();
        let loaded = openmix_core::deserialize_preset(&encoded, format).unwrap();
        assert_eq!(loaded, preset);
        apply(
            &mut e,
            C::LoadPreset {
                preset: Box::new(loaded),
            },
        );
        assert_eq!(e.snapshot().captions.runtime.recent_cues.len(), 0);
    }
    apply(&mut e, C::RemoveInput { id: input });
    assert_eq!(
        e.snapshot().captions.config.audio_source,
        CaptionAudioSource::Master
    );
    assert!(e.apply(C::SetCaptionConfig { config }).is_err());
}
#[test]
fn endpoint_policy_and_bounds() {
    let mut c = CaptionConfig::default();
    for url in ["http://127.0.0.1:80", "https://[::1]/", "http://localhost"] {
        c.stt_endpoint_url = url.into();
        assert!(c.endpoint().is_some());
    }
    for url in [
        "http://localhost.example",
        "http://localhost@remote.example",
        "file:///tmp/a",
        "http://192.168.1.1",
    ] {
        c.stt_endpoint_url = url.into();
        assert!(c.validate(|_| Ok(())).is_err());
    }
    c.allow_remote_stt = true;
    c.stt_endpoint_url = "https://user:secret@example.com/inference?key=secret#secret".into();
    assert_eq!(
        c.redacted().stt_endpoint_url,
        "https://example.com/inference"
    );
    c.style.background_opacity = f32::NAN;
    assert!(c.validate(|_| Ok(())).is_err());
}
