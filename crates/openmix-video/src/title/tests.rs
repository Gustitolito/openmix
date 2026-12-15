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
use std::{fs, path::Path, time::Instant};

fn bind(svg: &str, fields: &InputDynamicFields, dir: Option<&Path>) -> Result<String, VideoError> {
    binding::bind_svg(
        svg,
        fields,
        dir,
        &openmix_core::TitleTypographyConfig::default(),
    )
}

#[cfg(windows)]
#[test]
fn only_local_drive_prefixes_are_allowed() {
    for path in [
        r"\\server\share\image.png",
        r"\\?\UNC\server\share\image.png",
        r"\\.\pipe\image",
        r"\\?\GLOBALROOT\Device\image",
        "//server/share/image.png",
    ] {
        assert!(
            template::check_local_path(Path::new(path)).is_err(),
            "{path}"
        );
    }
    for path in [r"C:\image.png", r"\\?\C:\image.png", "image.png"] {
        template::check_local_path(Path::new(path)).unwrap();
    }
}

#[test]
fn bare_template_has_a_directory_but_builtins_do_not() {
    let filename = format!("title-{}.svg", InputId::new());
    fs::write(&filename, "<svg/>").unwrap();
    let loaded = template::load(&filename);
    fs::remove_file(&filename).unwrap();
    assert_eq!(loaded.unwrap().1.as_deref(), Some(Path::new(".")));
    let (_, dir) = template::load("builtin://scoreboard").unwrap();
    assert!(dir.is_none());
    let result = bind(
        r#"<svg><image href="logo.png"/></svg>"#,
        &InputDynamicFields::default(),
        dir.as_deref(),
    );
    assert!(
        matches!(result, Err(VideoError::TitleRenderError { reason }) if reason.contains("template directory"))
    );
}

#[test]
fn only_raster_image_data_uris_are_bound() {
    let mut fields = InputDynamicFields::default();
    let svg = r#"<svg><image data-openmix-image="logo"/></svg>"#;
    for mime in [
        "png", "JPEG", "WebP", "svg+xml", "SVG+XML", "gif", "png-fake",
    ] {
        let uri = format!("data:image/{mime};base64,AAAA");
        fields.image.insert("logo".into(), uri.clone());
        let allowed = matches!(mime, "png" | "JPEG" | "WebP");
        assert_eq!(bind(svg, &fields, None).is_ok(), allowed);
        let literal = format!(r#"<svg><image href="{uri}"/></svg>"#);
        assert_eq!(bind(&literal, &fields, None).is_ok(), allowed);
    }
}

#[test]
fn static_images_stay_local_and_only_image_fields_allow_absolute_paths() {
    let dir = Fixture::new();
    let image = dir.path().join("image.png");
    image::RgbaImage::new(1, 1).save(&image).unwrap();
    let absolute = image.to_str().unwrap();
    let path = dir.path().join("custom.svg");
    fs::write(
        &path,
        format!(
            r#"<svg><image data-openmix-image="logo" href="{}"/></svg>"#,
            absolute.replace('&', "&amp;")
        ),
    )
    .unwrap();
    let (svg, directory) = template::load(path.to_str().unwrap()).unwrap();
    let root = directory.as_deref();
    let mut fields = InputDynamicFields::default();
    assert!(bind(&svg, &fields, root).is_err());
    let token = r#"<svg><image href="{{logo}}"/></svg>"#;
    fields.text.insert("logo".into(), absolute.into());
    assert!(bind(token, &fields, root).is_err());
    fields.image.insert("logo".into(), absolute.into());
    for source in [&svg[..], token, r#"<svg><image href="image.png"/></svg>"#] {
        assert!(
            bind(source, &fields, root)
                .unwrap()
                .contains("data:image/png;")
        );
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&image)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(matches!(
        bind(&svg, &fields, root),
        Err(VideoError::TitleRenderError { .. })
    ));
    fields.image.insert("logo".into(), ".".into());
    assert!(bind(&svg, &fields, root).is_err());
}

#[test]
fn both_href_attributes_receive_the_approved_image() {
    let mut fields = InputDynamicFields::default();
    let uri = "data:image/png;base64,AAAA";
    fields.image.insert("logo".into(), uri.into());
    for attrs in [
        r#"href="old" xlink:href="other""#,
        r#"xlink:href="other" href="old""#,
    ] {
        let svg = format!(
            r#"<svg xmlns:xlink="http://www.w3.org/1999/xlink"><image data-openmix-image="logo" {attrs}/></svg>"#
        );
        let bound = bind(&svg, &fields, None).unwrap();
        let doc = template::parse(&bound).unwrap();
        let image = doc.root_element().first_element_child().unwrap();
        assert_eq!(image.attribute("href"), Some(uri));
        assert_eq!(
            image.attribute(("http://www.w3.org/1999/xlink", "href")),
            Some(uri)
        );
    }
}

#[test]
fn empty_cdata_and_quoted_tag_delimiters_survive_binding() {
    let svg = r#"<svg><text a='x > y' b="z /> w" data-openmix-text="line"><![CDATA[]]></text><text/></svg>"#;
    let mut fields = InputDynamicFields::default();
    fields.text.insert("line".into(), "Hello & goodbye".into());
    let bound = bind(svg, &fields, None).unwrap();
    let doc = template::parse(&bound).unwrap();
    let text = doc.root_element().first_element_child().unwrap();
    assert_eq!(text.attribute("a"), Some("x > y"));
    assert_eq!(text.attribute("b"), Some("z /> w"));
    assert_eq!(text.text(), Some("Hello & goodbye"));
    assert!(text.next_sibling_element().is_some());
}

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
    let catalog = openmix_core::title::BUILTIN_TITLE_TEMPLATE_CATALOG;
    assert_eq!(catalog.len(), BUILTIN_TITLE_TEMPLATES.len());
    for (item, info) in BUILTIN_TITLE_TEMPLATES.iter().zip(catalog) {
        let schema = inspect_title_template(item.id).unwrap();
        assert_eq!(
            (item.id, item.name, item.description),
            (info.id, info.name, info.description)
        );
        assert_eq!(schema.has_ticker, info.has_ticker);
        for (fields, keys) in [
            (
                info.text_fields,
                schema.text_fields.keys().collect::<Vec<_>>(),
            ),
            (info.color_fields, schema.color_fields.keys().collect()),
            (info.image_fields, schema.image_fields.keys().collect()),
        ] {
            assert_eq!(fields.len(), keys.len());
            assert!(keys.iter().all(|k| fields.contains(&k.as_str())));
        }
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
fn motion_skips_descriptive_subtrees_and_treats_text_as_one_target() {
    let metadata = r#"<metadata xmlns:rdf="urn:rdf"><rdf:RDF data-openmix-delay-ms="900" data-openmix-ticker="ignored"/></metadata>"#;
    let text = r#"<text><tspan data-openmix-delay-ms="800">Live</tspan></text>"#;
    let svg = format!("<svg>{metadata}{text}</svg>");
    let layout = Layout::new(&svg).unwrap();
    assert!(!layout.has_ticker());
    let motion = Motion {
        kind: Kind::Fade,
        easing: TitleEasing::Linear,
        elapsed_ms: 500.0,
        duration_ms: 1000.0,
        outro: false,
    };
    let rendered = layout.render(&svg, Some(motion), 0.0).unwrap();
    assert!(rendered.contains(metadata));
    assert!(rendered.contains(text));
    let doc = template::parse(&rendered).unwrap();
    let group = doc.root_element().last_element_child().unwrap();
    assert_eq!(group.tag_name().name(), "g");
    assert_eq!(group.attribute("opacity"), Some("0.5"));
}

fn alpha_bounds(frame: &VideoFrame) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let planes = frame.cpu_planes().unwrap();
    let stride = planes.plane_layout(0).unwrap().stride_bytes;
    let (mut left, mut top) = (usize::MAX, usize::MAX);
    let (mut right, mut bottom) = (0, 0);
    for (y, row) in pixels(frame).chunks_exact(stride).enumerate() {
        for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] != 0 {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
    }
    assert!(left < right && top < bottom, "expected visible scoreboard");
    (left..right, top..bottom)
}

#[test]
fn scoreboard_spatial_motion_keeps_staggered_text_aligned() {
    let mut source = open("builtin://scoreboard", 1280, 720);
    let mut fields = InputDynamicFields::default();
    fields.text.extend(
        [
            ("home_team", "BRA"),
            ("away_team", "ARG"),
            ("home_score", "3"),
            ("away_score", "2"),
        ]
        .map(|(key, value)| (key.into(), value.into())),
    );
    source
        .control(SourceControl::UpdateDynamicFields(fields))
        .unwrap();
    let mut config = source.config.clone();
    config.typography.font_scale = 1.45;
    config.animation.intro_kind = Kind::SlideUp;
    config.animation.easing = TitleEasing::Linear;
    config.animation.intro_ms = 2000;
    source
        .control(SourceControl::UpdateTitleConfig(config.clone()))
        .unwrap();

    let held = step(&mut source, 0);
    let (hold_x, hold_y) = alpha_bounds(&held);
    trigger(&mut source, Phase::Intro);
    for shift in [540, 360, 180] {
        let (x, y) = alpha_bounds(&step(&mut source, 500));
        assert!(
            x.start >= hold_x.start
                && x.end <= hold_x.end
                && y.start >= hold_y.start + shift
                && y.end <= hold_y.end + shift,
            "SlideUp shifted by {shift}px escaped the Hold bounds: {x:?}, {y:?}"
        );
    }
    assert_eq!(pixels(&step(&mut source, 500)), pixels(&held));
    assert_eq!(source.phase(), Phase::Hold);

    let scene = &source.scene;
    let mut animation = config.animation;
    for kind in [
        Kind::SlideUp,
        Kind::SlideDown,
        Kind::SlideLeft,
        Kind::SlideRight,
        Kind::ScalePop,
    ] {
        animation.intro_kind = kind;
        let mut previous_text_opacity = 0.0;
        for (elapsed_ms, distance) in [(500_u32, 0.75), (1000, 0.5), (1500, 0.25)] {
            let transform = match kind {
                Kind::SlideUp => format!("translate(0 {})", 720.0 * distance),
                Kind::SlideDown => format!("translate(0 {})", -720.0 * distance),
                Kind::SlideLeft => format!("translate({} 0)", 1280.0 * distance),
                Kind::SlideRight => format!("translate({} 0)", -1280.0 * distance),
                Kind::ScalePop => format!(
                    "translate(640 360) scale({}) translate(-640 -360)",
                    0.82 + 0.18 * (1.0 - distance)
                ),
                _ => unreachable!(),
            };
            let motion = Motion::new(&animation, Phase::Intro, u64::from(elapsed_ms) * 1000);
            let svg = scene.layout.render(&scene.svg, motion, 0.0).unwrap();
            let doc = template::parse(&svg).unwrap();
            let mut text_opacity = None;
            let mut box_opacity = None;
            for node in doc.descendants().filter(|n| {
                matches!(n.tag_name().name(), "rect" | "path")
                    || n.attribute("data-openmix-text") == Some("home_team")
            }) {
                let mut transforms = node.ancestors().filter_map(|n| n.attribute("transform"));
                assert_eq!(transforms.next(), Some(transform.as_str()), "{kind:?}");
                assert_eq!(transforms.next(), None, "{kind:?}");
                if node.attribute("data-openmix-text") == Some("home_team") {
                    text_opacity = Some(effective_opacity(node));
                } else {
                    box_opacity = Some(effective_opacity(node));
                }
            }
            let text_opacity = text_opacity.unwrap();
            let expected = (f64::from(elapsed_ms) - 70.0) / 1885.0;
            assert!((text_opacity - expected).abs() < f64::EPSILON);
            assert!(text_opacity > previous_text_opacity && text_opacity < box_opacity.unwrap());
            previous_text_opacity = text_opacity;
        }
    }
}

fn effective_opacity(node: roxmltree::Node<'_, '_>) -> f64 {
    node.ancestors()
        .filter_map(|n| n.attribute("opacity"))
        .map(|value| value.parse::<f64>().unwrap())
        .product()
}

#[test]
fn wipes_share_a_reveal_edge_and_fade_staggers_in_both_directions() {
    let svg = r#"<svg viewBox="0 0 100 60"><rect id="box"/><text id="label" data-openmix-delay-ms="100">Live</text></svg>"#;
    let layout = Layout::new(svg).unwrap();
    for kind in [Kind::WipeLeft, Kind::WipeRight, Kind::Fade] {
        for outro in [false, true] {
            let motion = Motion {
                kind,
                easing: TitleEasing::Linear,
                elapsed_ms: 250.0,
                duration_ms: 1000.0,
                outro,
            };
            let rendered = layout.render(svg, Some(motion), 0.0).unwrap();
            let doc = template::parse(&rendered).unwrap();
            let by_id = |id| {
                doc.descendants()
                    .find(|n| n.attribute("id") == Some(id))
                    .unwrap()
            };
            let (background, foreground) = (by_id("box"), by_id("label"));
            let delayed = if outro { 650.0 } else { 150.0 } / 900.0;
            assert!((effective_opacity(foreground) - delayed).abs() < f64::EPSILON);
            if kind == Kind::Fade {
                let expected = if outro { 750.0 } else { 250.0 } / 900.0;
                assert!((effective_opacity(background) - expected).abs() < f64::EPSILON);
            } else {
                let (width, remainder) = if outro { ("75", "25") } else { ("25", "75") };
                let x = if (kind == Kind::WipeLeft) ^ outro {
                    remainder
                } else {
                    "0"
                };
                for node in [background, foreground] {
                    let clip = node
                        .ancestors()
                        .find_map(|n| n.attribute("clip-path"))
                        .unwrap();
                    let id = clip
                        .strip_prefix("url(#")
                        .unwrap()
                        .strip_suffix(')')
                        .unwrap();
                    let rect = by_id(id).first_element_child().unwrap();
                    assert_eq!(rect.attribute("x"), Some(x));
                    assert_eq!(rect.attribute("width"), Some(width));
                }
            }
        }
    }
}

#[test]
fn invalid_dimensions_and_opacity_use_finite_defaults() {
    for size in ["NaN", "inf", "-2", "0"] {
        let svg = format!(r#"<svg width="{size}" height="{size}px"/>"#);
        let view = Layout::new(&svg).unwrap().view;
        assert!((view.w - 1280.0).abs() < f64::EPSILON);
        assert!((view.h - 720.0).abs() < f64::EPSILON);
    }
    let dir = Fixture::new();
    let path = dir.path().join("opacity.svg");
    fs::write(
        &path,
        r#"<svg><rect data-openmix-fill="bar" fill-opacity="NaN"/></svg>"#,
    )
    .unwrap();
    let schema = inspect_title_template(path.to_str().unwrap()).unwrap();
    assert_eq!(schema.color_fields["bar"][3], 255);
}

#[test]
fn centered_ticker_uses_vector_rendering() {
    let dir = Fixture::new();
    let path = dir.path().join("ticker.svg");
    fs::write(&path, r#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180">
        <text x="120" y="90" font-family="sans-serif" font-size="24" text-anchor="middle" data-openmix-ticker="line">News today</text>
    </svg>"#).unwrap();
    let mut source = open(path.to_str().unwrap(), 320, 180);
    assert!(matches!(source.scene.ticker.get(), Some(None)));
    let frame = step(&mut source, 0);
    assert!(pixels(&frame).iter().any(|b| *b != 0));
    assert!(pixels(&frame) != pixels(&step(&mut source, 100)));
}

#[test]
fn hold_refreshes_only_for_supported_clock_and_date_patterns() {
    let dir = Fixture::new();
    let path = dir.path().join("clock.svg");
    fs::write(&path, r#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180"><text y="90">{{free}}</text></svg>"#).unwrap();
    let mut source = open(path.to_str().unwrap(), 320, 180);
    for (value, live) in [
        ("{{clock:HH:MM:SS}}", true),
        ("{{clock:HH:MM}}", true),
        ("{{date:YYYY-MM-DD}}", true),
        ("{{clock:unsupported}} {{date:unknown}}", false),
        ("{{clock:HH:MM", false),
    ] {
        let mut fields = InputDynamicFields::default();
        fields.text.insert("free".into(), value.into());
        source
            .control(SourceControl::UpdateDynamicFields(fields))
            .unwrap();
        let frame = step(&mut source, 0);
        assert_eq!(source.scene.live, live);
        source.second = -1;
        assert_eq!(!Arc::ptr_eq(&frame, &step(&mut source, 1000)), live);
    }
}

#[test]
fn every_motion_and_easing_reaches_endpoints() {
    let mut source = open("builtin://full-slate", 128, 72);
    let held = step(&mut source, 0);
    for kind in [
        Kind::None,
        Kind::Fade,
        Kind::SlideLeft,
        Kind::SlideRight,
        Kind::SlideUp,
        Kind::SlideDown,
        Kind::ScalePop,
        Kind::WipeLeft,
        Kind::WipeRight,
    ] {
        for easing in [
            TitleEasing::Linear,
            TitleEasing::EaseOutCubic,
            TitleEasing::EaseInOutCubic,
            TitleEasing::BackOut,
        ] {
            let mut config = source.config.clone();
            config.animation.intro_kind = kind;
            config.animation.outro_kind = kind;
            config.animation.easing = easing;
            source
                .control(SourceControl::UpdateTitleConfig(config))
                .unwrap();
            trigger(&mut source, Phase::Intro);
            let early = step(&mut source, 60);
            if kind != Kind::None {
                assert!(pixels(&early) != pixels(&held), "{kind:?} {easing:?}");
                assert_eq!(source.phase(), Phase::Intro);
            }
            assert_eq!(
                pixels(&held),
                pixels(&step(&mut source, 390)),
                "{kind:?} {easing:?}"
            );
            assert_eq!(source.phase(), Phase::Hold);
            trigger(&mut source, Phase::Outro);
            assert!(pixels(&step(&mut source, 350)).iter().all(|p| *p == 0));
            assert_eq!(source.phase(), Phase::Hidden);
        }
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

#[test]
fn inspection_resolves_text_tokens_and_uses_only_bound_images() {
    let temp = Fixture::new();
    let path = temp.path().join("title.svg");
    fs::write(&path, r#"<svg><image href="icons/{{team}}.png"/><image href="{{icon}}"/><image data-openmix-image="logo" href="{{icon}}"/></svg>"#).unwrap();
    let mut fields = InputDynamicFields::default();
    fields.text.insert("team".into(), "away".into());
    fields.image.insert("icon".into(), "small.png".into());
    fields.image.insert("logo".into(), "large.png".into());
    fields.image.insert("unused".into(), "missing.png".into());
    assert_eq!(
        inspect_bound_title_images(&path, &fields).unwrap(),
        vec![
            (None, "icons/away.png".into()),
            (Some("icon".into()), "small.png".into()),
            (Some("logo".into()), "large.png".into()),
        ]
    );
}
