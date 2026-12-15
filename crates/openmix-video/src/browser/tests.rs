use super::*;
use openmix_core::BrowserMouseButton;
use serde_json::json;

fn source(config: WebBrowserConfig, backend: Arc<dyn BrowserBackend>) -> BrowserSource {
    BrowserSource::new(InputId::new(), config, Arc::default(), backend)
}
fn tick() -> ClockTick {
    ClockTick {
        tick_index: 0,
        pts: crate::RationalTimestamp {
            ticks: 0,
            timebase: Rational::MICROSECOND_TB,
        },
        dt_us: 33_333,
        missed_ticks: 0,
    }
}
fn pixel(frame: &VideoFrame, x: usize, y: usize) -> [u8; 4] {
    let planes = frame.cpu_planes().unwrap();
    let offset = y * planes.plane_layout(0).unwrap().stride_bytes + x * 4;
    planes.plane_bytes(0).unwrap()[offset..offset + 4]
        .try_into()
        .unwrap()
}

fn wait_pixel(browser: &mut BrowserSource, expected: [u8; 4]) -> Arc<VideoFrame> {
    let start = Instant::now();
    let mut last = None;
    loop {
        if let Some(frame) = browser.poll_frame(tick()) {
            let p = pixel(&frame, 20, 20);
            if p.into_iter().zip(expected).all(|(a, b)| a.abs_diff(b) < 30) && p[3] == expected[3] {
                return frame;
            }
            last = Some(p);
        }
        if let SourceHealth::Error(e) = browser.telemetry().health {
            panic!("{e}");
        }
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "expected {expected:?}, got {last:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn real_browser_transparent_alpha_css_reload_and_cleanup() {
    let Some(binary) = discover_browser_binary() else {
        eprintln!("Skipping live CDP test: no browser installed");
        return;
    };
    eprintln!("Testing live CDP with {}", binary.path.display());
    let config = WebBrowserConfig {
        width: 512,
        height: 384,
        url: concat!(
            "data:text/html,<body style='margin:0;background:transparent'>",
            r#"<div onclick='this.style.display="none"' "#,
            "style='width:100px;height:100px;background:#ff0000'></div></body>"
        )
        .into(),
        ..Default::default()
    };
    let backend = Arc::new(CdpBrowserBackend::default());
    let mut browser = source(config, backend.clone());
    let frame = wait_pixel(&mut browser, [255, 0, 0, 255]);
    let [r, g, b, a] = pixel(&frame, 20, 20);
    assert!(r > 220 && g < 30 && b < 30 && a == 255);
    assert_eq!(frame.format, PixelFormat::Rgba8);
    assert_eq!(frame.alpha, AlphaMode::Straight);
    assert_eq!(frame.colorimetry, Colorimetry::SRGB_FULL);
    assert_eq!(pixel(&frame, 300, 300)[3], 0);
    browser
        .command(BrowserCommand::SetCustomCss(
            "div { background: lime !important }".into(),
        ))
        .unwrap();
    wait_pixel(&mut browser, [0, 255, 0, 255]);
    for event in [
        BrowserMouseEvent::Down {
            x: 20.,
            y: 20.,
            button: BrowserMouseButton::Left,
            click_count: 1,
        },
        BrowserMouseEvent::Up {
            x: 20.,
            y: 20.,
            button: BrowserMouseButton::Left,
            click_count: 1,
        },
    ] {
        browser.command(BrowserCommand::Mouse(event)).unwrap();
    }
    wait_pixel(&mut browser, [0, 0, 0, 0]);
    browser.command(BrowserCommand::Reload).unwrap();
    wait_pixel(&mut browser, [0, 255, 0, 255]);
    browser
        .command(BrowserCommand::Navigate(
            "data:text/html,<body style='margin:0'><span style='display:block;width:100px;height:100px;background:#0000ff'></span></body>".into(),
        ))
        .unwrap();
    let frame = wait_pixel(&mut browser, [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 300, 300)[3], 0);
    let (path, _) = backend.process.lock().clone().unwrap();
    assert!(path.is_dir());
    drop(browser);
    assert!(
        backend.process.lock().as_ref().unwrap().1,
        "child did not exit successfully"
    );
    assert!(!path.exists(), "profile leaked");
}

#[test]
fn validation_blocks_unsafe_navigation_and_oversized_styles() {
    let mock = Arc::new(MockBrowserBackend::default());
    let mut browser = source(WebBrowserConfig::default(), mock.clone());
    for bad in [
        "file:///local",
        "javascript:alert(1)",
        "data:text/plain,no",
        "https:///",
    ] {
        assert!(
            browser
                .command(BrowserCommand::Navigate(bad.into()))
                .is_err()
        );
    }
    assert!(
        browser
            .command(BrowserCommand::SetCustomCss("x".repeat(65537)))
            .is_err()
    );
    assert_eq!(mock.events().len(), 1);
}
#[test]
fn navigation_url_escapes_raw_hashes_only_in_html_payloads() {
    assert_eq!(
        cdp::navigation_url(
            " \tDaTa:TeXt/HtMl;charset=utf-8,<div style='background:#e11d48;color:#fff'>%23</div>\n"
        ),
        "DaTa:TeXt/HtMl;charset=utf-8,<div style='background:%23e11d48;color:%23fff'>%23</div>"
    );
    for url in [
        "http://example.test/#anchor",
        "https://example.test/#anchor,with-comma",
        "about:blank",
        "data:text/html;BaSe64,PGgxPkhlbGxvPC9oMT4=#anchor",
        "data:text/html,<style>%23id{color:%23fff}</style>",
        "data:text/html#missing-comma",
        "data:text/plain,#text",
    ] {
        assert_eq!(cdp::navigation_url(url), url);
    }
}

#[test]
fn cdp_parameters_and_css_are_encoded_as_data() {
    assert_eq!(
        cdp::request(
            3,
            Some("target"),
            "Emulation.setDefaultBackgroundColorOverride",
            cdp::background()
        ),
        json!({"id":3,"sessionId":"target","method":"Emulation.setDefaultBackgroundColorOverride",
            "params":{"color":{"r":0,"g":0,"b":0,"a":0}}})
    );
    assert_eq!(
        cdp::mouse(BrowserMouseEvent::Down {
            x: 1.,
            y: 2.,
            button: BrowserMouseButton::Left,
            click_count: 2
        }),
        json!({"type":"mousePressed","x":1.0,"y":2.0,"button":"left","clickCount":2})
    );
    assert_eq!(
        cdp::mouse(BrowserMouseEvent::Wheel {
            x: 0.,
            y: 0.,
            delta_x: 1.,
            delta_y: -2.
        })["deltaY"],
        -2.0
    );
    assert_eq!(
        cdp::key(&BrowserKeyEvent::KeyUp {
            key: "a".into(),
            code: "KeyA".into(),
            modifiers: 2
        }),
        json!({"type":"keyUp","key":"a","code":"KeyA","modifiers":2})
    );
    assert_eq!(
        cdp::key(&BrowserKeyEvent::Text { text: "a".into() })["type"],
        "char"
    );
    let css = "\";alert(1); //\n\\</style>";
    let script = cdp::css_script(css);
    assert!(!script.contains(css));
    assert!(script.contains(&format!("style.textContent = {};", json!(css))));
}

#[test]
fn visibility_edges_restart_with_updated_settings() {
    use MockBrowserEvent::{Close, Command, Open};
    let mock = Arc::new(MockBrowserBackend::default());
    let mut config = WebBrowserConfig {
        width: 65,
        height: 64,
        refresh_on_program: true,
        shutdown_when_not_visible: true,
        ..Default::default()
    };
    let mut browser = source(config.clone(), mock.clone());
    assert_eq!(browser.telemetry().health, SourceHealth::Connecting);
    browser.poll_frame(tick()).unwrap();
    assert_eq!(browser.telemetry().health, SourceHealth::Ready);
    browser.set_tally(true, false);
    browser.set_tally(true, true);
    browser.set_tally(false, false);
    browser.poll_frame(tick());
    assert_eq!(
        mock.events(),
        [Open(config.clone()), Command(BrowserCommand::Reload)]
    );
    browser.hidden_since = Instant::now().checked_sub(Duration::from_secs(4));
    browser.poll_frame(tick());
    assert_eq!(mock.events().last(), Some(&Close));
    config.width = 128;
    config.height = 256;
    config.fps = 15;
    config.transparent_background = false;
    config.mute_audio = false;
    browser
        .control(SourceControl::UpdateBrowser(config.clone()))
        .unwrap();
    browser.set_tally(false, true);
    assert_eq!(mock.events().last(), Some(&Open(config)));
    browser.set_tally(true, false);
    assert_eq!(mock.events().last(), Some(&Command(BrowserCommand::Reload)));
}

#[test]
fn video_commands_reach_only_the_selected_browser() {
    use crate::{VideoCommand, VideoEngine};
    use openmix_core::{CoreCommand, InputCategory, InputSourceConfig, StudioEngine};
    let mut studio = StudioEngine::new(openmix_core::ProductionSettings::default());
    let id = InputId::new();
    studio
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: "Browser".into(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::WebBrowser(WebBrowserConfig {
                width: 64,
                height: 64,
                ..Default::default()
            }),
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
    let mock = Arc::new(MockBrowserBackend::default());
    let video = VideoEngine::builder()
        .with_browser_backend(mock.clone())
        .build(
            Arc::new(studio.snapshot()),
            crate::OutputSinkConfig::default(),
        )
        .unwrap();
    let mouse = BrowserMouseEvent::Move { x: 10., y: 20. };
    let key = BrowserKeyEvent::Text {
        text: "hello".into(),
    };
    for cmd in [
        VideoCommand::BrowserReload { id: InputId::new() },
        VideoCommand::BrowserReload { id },
        VideoCommand::BrowserNavigate {
            id,
            url: "https://example.org".into(),
        },
        VideoCommand::BrowserSetCustomCss {
            id,
            css: "body{}".into(),
        },
        VideoCommand::BrowserMouse { id, event: mouse },
        VideoCommand::BrowserKey {
            id,
            event: key.clone(),
        },
    ] {
        video.dispatch(cmd).unwrap();
    }
    let start = Instant::now();
    while mock.events().len() < 6 {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        mock.events()[1..],
        [
            BrowserCommand::Reload,
            BrowserCommand::Navigate("https://example.org".into()),
            BrowserCommand::SetCustomCss("body{}".into()),
            BrowserCommand::Mouse(mouse),
            BrowserCommand::Key(key),
        ]
        .map(MockBrowserEvent::Command)
    );
}
