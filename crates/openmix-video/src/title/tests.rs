use super::*;
#[test]
fn binds_missing_attributes_on_prefixed_svg_elements() {
    let template = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:svg="http://www.w3.org/2000/svg"><svg:rect data-openmix-fill="accent"/></svg>"#;
    let mut fields = InputDynamicFields::default();
    fields.color.insert("accent".into(), [1, 2, 3, 255]);
    let bound = binding::bind_svg(
        template,
        &fields,
        None,
        &openmix_core::TitleTypographyConfig::default(),
    )
    .unwrap();
    let document = roxmltree::Document::parse(&bound).unwrap();
    let rect = document.root_element().first_element_child().unwrap();
    assert_eq!(rect.tag_name().name(), "rect");
    assert_eq!(
        rect.tag_name().namespace(),
        Some("http://www.w3.org/2000/svg")
    );
    assert_eq!(rect.attribute("fill"), Some("#010203"));
    assert_eq!(rect.attribute("fill-opacity"), Some("1"));
}

use crate::{ClockMode, MasterClock, frame_rates::FPS_60, tests::Fixture};
use openmix_core::{TitleAnimationKind as Kind, TitleEasing};
use std::{fs, time::Instant};

fn open(path: &str, w: u32, h: u32) -> TitleSource {
    TitleSource::open(
        InputId::new(),
        path,
        ProductionSettings {
            width: w,
            height: h,
            frame_rate: FPS_60,
            ..ProductionSettings::default()
        },
        Arc::new(FrameBufferPool::default()),
        InputDynamicFields::default(),
    )
    .unwrap()
}

fn pixels(frame: &VideoFrame) -> &[u8] {
    frame.cpu_planes().unwrap().plane_bytes(0).unwrap()
}

fn step(source: &mut TitleSource, ms: u64) -> Arc<VideoFrame> {
    let mut tick = MasterClock::new(FPS_60, ClockMode::ManualStep).advance_tick();
    tick.dt_us = ms * 1000;
    source.poll_frame(tick).unwrap()
}

fn trigger(source: &mut TitleSource, phase: Phase) {
    let mut config = source.config.clone();
    config.desired_phase = phase;
    config.trigger_seq += 1;
    source
        .control(SourceControl::UpdateTitleConfig(config))
        .unwrap();
}

#[test]
fn catalog_schemas_and_premultiplied_frames() {
    assert_eq!(BUILTIN_TITLE_TEMPLATES.len(), 6);
    for item in BUILTIN_TITLE_TEMPLATES {
        let schema = inspect_title_template(item.id).unwrap();
        assert!(schema.color_fields.contains_key("accent"));
        assert!(schema.text_fields.len() >= 2);
        assert_eq!(schema.has_ticker, item.id == "builtin://breaking-ticker");
        let mut source = open(item.id, 320, 180);
        let frame = step(&mut source, 16);
        assert_eq!(frame.alpha, AlphaMode::Premultiplied);
        assert!(pixels(&frame).as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        assert!(
            pixels(&frame)
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3]))
        );
    }
}

#[test]
fn static_hold_hidden_pause_and_explicit_restart() {
    let mut source = open("builtin://lower-third-clean", 320, 180);
    let held = step(&mut source, 0);
    for _ in 0..100 {
        assert!(Arc::ptr_eq(&held, &step(&mut source, 16)));
    }
    assert_eq!(source.rasterizations(), 1);
    source.control(SourceControl::SetTitleOnAir(true)).unwrap();
    let mid = step(&mut source, 180);
    assert_eq!(source.phase(), Phase::Intro);
    assert_ne!(pixels(&held), pixels(&mid));
    assert!(pixels(&mid).iter().any(|b| *b != 0));
    let mut config = source.config.clone();
    config.animation.render_paused = true;
    source
        .control(SourceControl::UpdateTitleConfig(config.clone()))
        .unwrap();
    assert!(Arc::ptr_eq(&mid, &step(&mut source, 5000)));
    config.animation.render_paused = false;
    source
        .control(SourceControl::UpdateTitleConfig(config))
        .unwrap();
    assert_eq!(pixels(&mid), pixels(&step(&mut source, 0)));
    assert_eq!(pixels(&held), pixels(&step(&mut source, 270)));
    assert_eq!(source.phase(), Phase::Hold);
    source.control(SourceControl::SetTitleOnAir(false)).unwrap();
    let outro = step(&mut source, 60);
    assert_eq!(source.phase(), Phase::Outro);
    assert_ne!(pixels(&held), pixels(&outro));
    assert!(pixels(&outro).iter().any(|b| *b != 0));
    let hidden = step(&mut source, 290);
    assert_eq!(source.phase(), Phase::Hidden);
    assert!(pixels(&hidden).iter().all(|p| *p == 0));
    assert!(Arc::ptr_eq(&hidden, &step(&mut source, 100)));
    trigger(&mut source, Phase::Intro);
    assert_eq!(pixels(&mid), pixels(&step(&mut source, 180)));
    trigger(&mut source, Phase::Hidden);
    assert!(Arc::ptr_eq(&hidden, &step(&mut source, 16)));
}

#[test]
fn every_motion_and_easing_reaches_endpoints() {
    let mut source = open("builtin://full-slate", 128, 72);
    let held = step(&mut source, 0);
    for (index, kind) in [
        Kind::None,
        Kind::Fade,
        Kind::SlideLeft,
        Kind::SlideRight,
        Kind::SlideUp,
        Kind::SlideDown,
        Kind::ScalePop,
        Kind::WipeLeft,
        Kind::WipeRight,
    ]
    .into_iter()
    .enumerate()
    {
        let mut config = source.config.clone();
        config.animation.intro_kind = kind;
        config.animation.outro_kind = kind;
        config.animation.easing = [
            TitleEasing::Linear,
            TitleEasing::EaseOutCubic,
            TitleEasing::EaseInOutCubic,
            TitleEasing::BackOut,
        ][index % 4];
        source
            .control(SourceControl::UpdateTitleConfig(config))
            .unwrap();
        trigger(&mut source, Phase::Intro);
        let early = step(&mut source, 60);
        if kind != Kind::None {
            assert!(pixels(&early) != pixels(&held), "{kind:?}");
            assert_eq!(source.phase(), Phase::Intro);
        }
        assert_eq!(pixels(&held), pixels(&step(&mut source, 390)));
        trigger(&mut source, Phase::Outro);
        assert!(pixels(&step(&mut source, 350)).iter().all(|p| *p == 0));
    }
}

#[test]
fn ticker_moves_only_in_window_and_pauses() {
    let mut source = open("builtin://breaking-ticker", 640, 360);
    let a = step(&mut source, 0);
    let b = step(&mut source, 240);
    assert!(pixels(&a) != pixels(&b));
    for (left, right) in pixels(&a)
        .as_chunks::<{ 640 * 4 }>()
        .0
        .iter()
        .zip(pixels(&b).as_chunks::<{ 640 * 4 }>().0.iter())
    {
        assert_eq!(&left[..140 * 4], &right[..140 * 4]);
    }
    let mut config = source.config.clone();
    config.animation.render_paused = true;
    source
        .control(SourceControl::UpdateTitleConfig(config))
        .unwrap();
    assert!(Arc::ptr_eq(&b, &step(&mut source, 1000)));
}

#[test]
fn custom_inspection_xml_binding_and_hidden_fields() {
    let dir = Fixture::new();
    let path = dir.path().join("test.svg");
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 60">
      <text font-size="10px" data-openmix-text="line">Default</text>
      <text>{{free}} {{clock:HH:MM:SS}} {{date:YYYY-MM-DD}}</text>
      <rect data-openmix-fill="accent" fill="#102030" fill-opacity="0.5"/>
      <image data-openmix-image="logo" href="{{file}}"/>
      <g data-openmix-field="group"/>
    </svg>"##;
    fs::write(&path, svg).unwrap();
    let schema = inspect_title_template(path.to_str().unwrap()).unwrap();
    assert_eq!(schema.text_fields["line"], "Default");
    assert_eq!(schema.text_fields["free"], "");
    assert_eq!(schema.text_fields.len(), 2);
    assert_eq!(schema.color_fields["accent"], [16, 32, 48, 128]);
    assert!(schema.image_fields.contains_key("file"));
    assert!(schema.image_fields.contains_key("logo"));
    let mut fields = InputDynamicFields::default();
    fields
        .text
        .insert("line".into(), "<News> & 'sports' {{free}}".into());
    fields.text.insert("free".into(), "A".into());
    fields
        .hidden_fields
        .extend(["line", "accent", "logo", "group"].map(str::to_owned));
    let style = openmix_core::TitleTypographyConfig {
        font_family: "DejaVu Sans".into(),
        font_scale: 1.5,
        ..openmix_core::TitleTypographyConfig::default()
    };
    let bound = binding::bind_svg(svg, &fields, None, &style).unwrap();
    let doc = template::parse(&bound).unwrap();
    let text = doc.root_element().first_element_child().unwrap();
    assert_eq!(text.text(), Some("<News> & 'sports' A"));
    assert_eq!(text.attribute("font-size"), Some("15"));
    assert_eq!(text.attribute("font-family"), Some("DejaVu Sans"));
    assert_eq!(
        doc.descendants()
            .filter(|n| n.attribute("display") == Some("none"))
            .count(),
        4
    );
}

#[test]
fn custom_image_sandbox() {
    let dir = Fixture::new();
    let folder = dir.path().join("templates");
    fs::create_dir(&folder).unwrap();
    let outside = dir.path().join("logo.png");
    image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 10, 0, 255]))
        .save(&outside)
        .unwrap();
    fs::copy(&outside, folder.join("logo.png")).unwrap();
    let path = folder.join("test.svg");
    fs::write(&path,r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image data-openmix-image="logo" width="32" height="32"/></svg>"#).unwrap();
    let mut source = open(path.to_str().unwrap(), 32, 32);
    let update = |value: &str| {
        let mut fields = InputDynamicFields::default();
        fields.image.insert("logo".into(), value.into());
        SourceControl::UpdateDynamicFields(fields)
    };
    assert!(source.control(update("../logo.png")).is_err());
    for value in ["logo.png", outside.to_str().unwrap()] {
        source.control(update(value)).unwrap();
        let frame = step(&mut source, 0);
        assert_eq!(&pixels(&frame)[..4], &[255, 10, 0, 255]);
    }
    let doc = template::parse(&source.scene.svg).unwrap();
    let uri = template::href(doc.root_element().first_element_child().unwrap())
        .unwrap()
        .to_string();
    assert!(uri.starts_with("data:image/png;"));
    source.control(update(&uri)).unwrap();
    assert_eq!(&pixels(&step(&mut source, 0))[..4], &[255, 10, 0, 255]);
}

#[test]
fn sustained_60fps() {
    // Exercise 60 consecutive production ticks. Enforce the wall-clock budget on optimized builds.
    for (w, h) in [(1280, 720), (1920, 1080)] {
        let mut source = open("builtin://breaking-ticker", w, h);
        assert!(matches!(source.scene.ticker.get(), Some(Some(_))));
        let mut clock = MasterClock::new(FPS_60, ClockMode::ManualStep);
        let start = Instant::now();
        for _ in 0..60 {
            source.poll_frame(clock.advance_tick()).unwrap();
        }
        let elapsed = start.elapsed();
        assert_eq!(source.rasterizations(), 61);
        eprintln!("{w}x{h}: 60 ticker frames in {elapsed:?}");
        if !cfg!(debug_assertions) {
            assert!(elapsed < Duration::from_secs(1));
        }
    }
}

#[test]
fn macros_offsets_and_disabled_auto_animation() {
    let mut value = "{{date:YYYY-MM-DD}} {{clock:HH:MM}} {{clock:HH:MM:SS}}".to_owned();
    expand_time(&mut value, 3661);
    assert_eq!(value, "1970-01-01 01:01 01:01:01");
    let mut source = open("builtin://lower-third-clean", 320, 180);
    let original = step(&mut source, 0);
    let mut config = source.config.clone();
    config.animation.auto_animate_on_air = false;
    config.typography.offset_y = -0.5;
    source
        .control(SourceControl::UpdateTitleConfig(config.clone()))
        .unwrap();
    source.control(SourceControl::SetTitleOnAir(true)).unwrap();
    let shifted = step(&mut source, 10);
    assert_eq!(source.phase(), Phase::Hold);
    assert_eq!(
        &pixels(&shifted)[..90 * 320 * 4],
        &pixels(&original)[90 * 320 * 4..]
    );
    config.typography.font_family = "bad&font".into();
    assert!(
        source
            .control(SourceControl::UpdateTitleConfig(config))
            .is_err()
    );
    assert!(Arc::ptr_eq(&shifted, &step(&mut source, 10)));
}
