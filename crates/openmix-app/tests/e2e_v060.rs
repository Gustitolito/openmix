use std::{net::SocketAddr, time::Duration};

use openmix_api::{ApiAuthConfig, ApiConfig, AuthMode};
use openmix_app::{AppConfig, StudioRuntime};
use openmix_core::{
    CoreCommand, FrameRate, InputCategory, InputId, InputSourceConfig, ProductionSettings,
    WebBrowserConfig,
};
use openmix_ui::UiBackend;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::{sleep, timeout},
};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(25);
const TOKEN: &str = "openmix-wave-four-integration-test";
static HEADLESS_GPU_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn until(mut predicate: impl FnMut() -> bool) {
    timeout(WAIT, async {
        while !predicate() {
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("studio did not reach the expected state");
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
    auth: bool,
    expected: u16,
) -> (String, BufReader<TcpStream>) {
    timeout(WAIT, async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let body = body.map_or_else(String::new, |body| body.to_string());
        let credential = if auth { format!("Authorization: Bearer {TOKEN}\r\n") } else { String::new() };
        // HTTP/1.0 makes the multipart body close-delimited instead of chunked.
        stream.write_all(format!(
            "{method} {path} HTTP/1.0\r\nHost: {addr}\r\n{credential}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()
        ).as_bytes()).await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut headers = String::new();
        loop {
            let size = stream.read_line(&mut headers).await.unwrap();
            assert_ne!(size, 0, "{method} {path}: connection closed before headers");
            if size == 2 && headers.ends_with("\r\n\r\n") {
                break;
            }
        }
        assert_eq!(headers.split_whitespace().nth(1), Some(expected.to_string().as_str()), "{method} {path}: {headers}");
        (headers, stream)
    }).await.unwrap()
}

async fn json_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: u16,
) -> Value {
    let (_, mut stream) = request(addr, method, path, body, true, expected).await;
    let mut response = Vec::new();
    timeout(WAIT, stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_slice(&response).unwrap()
}

async fn jpeg(stream: &mut BufReader<TcpStream>) {
    timeout(WAIT, async {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line, "--openmixframe\r\n");
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line, "Content-Type: image/jpeg\r\n");
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        let size = line
            .trim()
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line, "\r\n");
        let mut frame = vec![0; size];
        stream.read_exact(&mut frame).await.unwrap();
        assert!(frame.starts_with(&[0xff, 0xd8]));
        assert!(frame.ends_with(&[0xff, 0xd9]));
    })
    .await
    .unwrap();
}

async fn virtual_camera(studio: &StudioRuntime, addr: SocketAddr) {
    const CAMERA: &str = "/api/v1/outputs/virtual-camera";
    const STREAM: &str = "/api/v1/outputs/virtual-camera/stream.mjpeg";
    let state = json_request(
        addr,
        "POST",
        CAMERA,
        Some(json!({
            "active": true, "source": "Preview", "name": "Wave 4 Camera", "pixel_format": "YUY2"
        })),
        200,
    )
    .await;
    assert_eq!(state["active"], true);
    assert_eq!(state["source"], "Preview");
    assert_eq!(state["name"], "Wave 4 Camera");
    until(|| studio.backend().virtual_camera().snapshot().frames_sent > 0).await;
    let state = json_request(addr, "GET", CAMERA, None, 200).await;
    assert!(state["frames_sent"].as_u64().unwrap() > 0);
    request(addr, "GET", STREAM, None, false, 401).await;
    let (headers, mut stream) = request(addr, "GET", STREAM, None, true, 200).await;
    assert!(headers.contains("multipart/x-mixed-replace; boundary=openmixframe"));
    jpeg(&mut stream).await;
    drop(stream);
    assert_eq!(
        json_request(addr, "POST", CAMERA, Some(json!({"active": false})), 200).await["active"],
        false
    );
    request(addr, "GET", STREAM, None, true, 409).await;
}

async fn omt_output(studio: &StudioRuntime, addr: SocketAddr) {
    use openmix_video::omt::{Codec, OmtReceiver, OmtUrl};
    const EXTERNAL: &str = "/api/v1/outputs/external";
    let status = json_request(
        addr,
        "POST",
        EXTERNAL,
        Some(json!({
            "backend": "omt", "target_name": "omt://127.0.0.1:0/Wave Program",
            "video_source": "Program", "audio_bus": "Master", "pixel_format": "BGRA8", "active": true
        })),
        200,
    )
    .await;
    assert_eq!(status["backend"], "omt");
    assert_eq!(status["pixel_format"], "BGRA8");
    assert_eq!(status["active"], true);
    let url = timeout(WAIT, async {
        loop {
            let status = json_request(addr, "GET", EXTERNAL, None, 200).await;
            if let Some(url) = status["active_backend"]
                .as_str()
                .filter(|url| url.starts_with("omt://127.0.0.1:"))
            {
                break url.to_owned();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("OMT output did not start");
    assert!(url.ends_with("/Wave%20Program"), "{url}");
    let receiver = OmtReceiver::connect(OmtUrl::parse(&url).unwrap()).unwrap();
    let mut staging = Vec::new();
    let header = timeout(WAIT, async {
        loop {
            if let Some(header) = receiver.take_video(&mut staging) {
                break header;
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("no OMT program frame");
    // The sink forwards the routed readback format (NV12 for even rasters).
    assert!(matches!(
        header.codec,
        Codec::Nv12 | Codec::Bgra | Codec::Rgba
    ));
    assert_eq!((header.width, header.height), (160, 90));
    assert_eq!(staging.len(), header.tight_len());
    let plugins = json_request(addr, "POST", "/api/v1/plugins/rescan", None, 200).await;
    assert!(
        plugins["loaded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "openmix.omt.builtin" && p["protocol"] == "Omt")
    );
    assert!(
        plugins["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["url"] == url.as_str() && s["protocol"] == "Omt"),
        "{plugins}"
    );
    for bad in [
        json!({"backend": "hologram"}),
        json!({"target_name": "  "}),
        json!({"unknown": true}),
        // A malformed bind URL is rejected up front, before any state changes.
        json!({"target_name": "omt://bad"}),
        json!({"target_name": "omt://127.0.0.1:0"}),
    ] {
        json_request(addr, "POST", EXTERNAL, Some(bad), 400).await;
    }
    omt_live_reconfiguration(studio, addr, &url, &receiver).await;
    let stopped = json_request(addr, "POST", EXTERNAL, Some(json!({"active": false})), 200).await;
    assert_eq!(stopped["active"], false);
    drop(receiver);
}

/// A rejected or conflicting request must leave the running OMT output and its frames intact.
async fn omt_live_reconfiguration(
    studio: &StudioRuntime,
    addr: SocketAddr,
    url: &str,
    receiver: &openmix_video::omt::OmtReceiver,
) {
    use openmix_video::omt::OmtReceiver;
    const EXTERNAL: &str = "/api/v1/outputs/external";
    let mut staging = Vec::new();
    let flowing = async |receiver: &OmtReceiver, staging: &mut Vec<u8>| {
        timeout(WAIT, async {
            loop {
                if receiver.take_video(staging).is_some() {
                    break;
                }
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("OMT frames stopped");
    };
    // Disruptive changes under a live output are conflicts that leave it untouched.
    for change in [
        json!({"backend": "ndi"}),
        json!({"target_name": "omt://127.0.0.1:0/Other"}),
        json!({"pixel_format": "NV12"}),
        json!({"backend": "sdi", "active": true}),
    ] {
        let error = json_request(addr, "POST", EXTERNAL, Some(change), 409).await;
        assert_eq!(error["code"], "CoreConflict", "{error}");
    }
    // The camera endpoint cannot hijack a live OMT output either.
    for camera in [json!({"active": true}), json!({"name": "Hijack"})] {
        let error = json_request(
            addr,
            "POST",
            "/api/v1/outputs/virtual-camera",
            Some(camera),
            409,
        )
        .await;
        assert_eq!(error["code"], "CoreConflict", "{error}");
    }
    omt_desktop_live_guard(studio).await;

    let status = json_request(addr, "GET", EXTERNAL, None, 200).await;
    assert_eq!(status["active"], true, "{status}");
    assert_eq!(status["backend"], "omt");
    assert_eq!(status["active_backend"], url);
    assert!(status["last_error"].is_null(), "{status}");
    flowing(receiver, &mut staging).await;
    // Repeating the current profile and non-disruptive routing changes stay allowed.
    json_request(
        addr,
        "POST",
        EXTERNAL,
        Some(json!({"backend": "omt", "video_source": "Program", "audio_bus": "Master"})),
        200,
    )
    .await;
    flowing(receiver, &mut staging).await;
}

async fn omt_desktop_live_guard(studio: &StudioRuntime) {
    use openmix_core::{AudioBusId, OutputRoutingSource};
    use openmix_video::{ExternalOutputBackendKind, PixelFormat, VideoCommand};
    let backend = studio.backend();
    let _ = backend.take_external_output_conflict();
    let base_output = backend.output_config().expect("output config");
    let mut bad_port = base_output.clone();
    bad_port.external.device_or_target_name = "omt://127.0.0.1:0/HijackPort".into();
    let mut bad_backend = base_output.external.clone();
    bad_backend.backend = ExternalOutputBackendKind::VirtualCamera;
    let mut bad_format = base_output.external.clone();
    bad_format.pixel_format = PixelFormat::Nv12;
    for cmd in [
        VideoCommand::UpdateOutputConfig { config: bad_port },
        VideoCommand::UpdateExternalOutputConfig {
            config: bad_backend,
        },
        VideoCommand::UpdateExternalOutputConfig { config: bad_format },
    ] {
        backend.dispatch_video(cmd).expect("queue video command");
        until(|| backend.take_external_output_conflict()).await;
    }
    let mut vc_start = base_output.external.clone();
    vc_start.backend = ExternalOutputBackendKind::VirtualCamera;
    vc_start.device_or_target_name = "Hijack VC".into();
    backend
        .start_virtual_camera(vc_start)
        .expect("queue start_virtual_camera");
    until(|| backend.take_external_output_conflict()).await;

    // A stale full external config arriving while active must conflict rather than overwrite live routing.
    let mut stale_full = base_output.external.clone();
    stale_full.video_source = OutputRoutingSource::Preview;
    backend
        .dispatch_video(VideoCommand::UpdateExternalOutputConfig { config: stale_full })
        .expect("queue stale full config");
    until(|| backend.take_external_output_conflict()).await;

    // Field-granular live routing updates succeed atomically and never overwrite untouched fields.
    backend
        .update_external_output_live_routing(Some(OutputRoutingSource::Preview), None)
        .expect("queue video-only live route");
    until(|| {
        studio.store().load_snapshot().outputs.external.source == OutputRoutingSource::Preview
    })
    .await;
    assert_eq!(
        backend
            .output_config()
            .unwrap()
            .external
            .device_or_target_name,
        base_output.external.device_or_target_name,
    );
    backend
        .update_external_output_live_routing(None, Some(AudioBusId::BusA))
        .expect("queue audio-only live route");
    until(|| backend.output_config().unwrap().external.audio_bus == AudioBusId::BusA).await;
    assert_eq!(
        studio.store().load_snapshot().outputs.external.source,
        OutputRoutingSource::Preview
    );
    omt_preserves_authoritative_core_route(studio).await;
}

async fn omt_preserves_authoritative_core_route(studio: &StudioRuntime) {
    use openmix_core::{AudioBusId, OutputRoutingSource};
    let backend = studio.backend();
    backend
        .dispatch_core(CoreCommand::SetExternalOutputSource {
            source: OutputRoutingSource::Program,
        })
        .expect("queue core route change");
    until(|| {
        studio.store().load_snapshot().outputs.external.source == OutputRoutingSource::Program
    })
    .await;
    backend
        .update_external_output_live_routing(None, Some(AudioBusId::BusB))
        .expect("queue audio-only after core route change");
    until(|| backend.output_config().unwrap().external.audio_bus == AudioBusId::BusB).await;
    assert_eq!(
        studio.store().load_snapshot().outputs.external.source,
        OutputRoutingSource::Program
    );
    assert_eq!(
        backend.output_config().unwrap().external.video_source,
        OutputRoutingSource::Program
    );

    // Editing dual recording after a core-only route change must also preserve the live route.
    backend
        .dispatch_core(CoreCommand::SetExternalOutputSource {
            source: OutputRoutingSource::Preview,
        })
        .expect("queue second core route change");
    until(|| {
        studio.store().load_snapshot().outputs.external.source == OutputRoutingSource::Preview
    })
    .await;
    let primary_rec = backend.output_config().unwrap().recording;
    let mut dual_rec = primary_rec.clone();
    dual_rec.video_source = OutputRoutingSource::VerticalProgram;
    backend
        .update_dual_recording(primary_rec, Some(dual_rec.clone()))
        .expect("queue dual recording update");
    until(|| backend.output_config().unwrap().dual_recording.as_ref() == Some(&dual_rec)).await;
    assert_eq!(
        studio.store().load_snapshot().outputs.external.source,
        OutputRoutingSource::Preview
    );
    assert_eq!(
        backend.output_config().unwrap().external.video_source,
        OutputRoutingSource::Preview
    );

    // A full UpdateOutputConfig whose external section matches the stale gateway copy after a
    // core-only route change must likewise preserve the authoritative core route.
    let mut stale_full_cfg = backend.output_config().unwrap();
    backend
        .dispatch_core(CoreCommand::SetExternalOutputSource {
            source: OutputRoutingSource::Program,
        })
        .expect("queue third core route change");
    until(|| {
        studio.store().load_snapshot().outputs.external.source == OutputRoutingSource::Program
    })
    .await;
    stale_full_cfg.recording.filename_template = "preserve-core-route".into();
    backend
        .dispatch_video(openmix_video::VideoCommand::UpdateOutputConfig {
            config: stale_full_cfg,
        })
        .expect("queue full config with untouched stale external");
    until(|| backend.output_config().unwrap().recording.filename_template == "preserve-core-route")
        .await;
    assert_eq!(
        studio.store().load_snapshot().outputs.external.source,
        OutputRoutingSource::Program
    );
    assert_eq!(
        backend.output_config().unwrap().external.video_source,
        OutputRoutingSource::Program
    );
}

async fn ptz(studio: &StudioRuntime, addr: SocketAddr) {
    let camera = studio.store().load_snapshot().inputs[0].id;
    let control = format!("/api/v1/ptz/{camera}");
    let post = async |path: &str, body, status| {
        json_request(addr, "POST", &format!("{control}/{path}"), body, status).await
    };
    post(
        "config",
        Some(json!({"enabled": true, "protocol": "virtual", "password": "camera-secret"})),
        200,
    )
    .await;
    let public = json_request(addr, "GET", &control, None, 200).await;
    assert_eq!(public["config"]["password"], "***");
    assert!(!public.to_string().contains("camera-secret"));
    for password in ["***", ""] {
        post(
            "config",
            Some(json!({"enabled": true, "protocol": "virtual", "password": password})),
            200,
        )
        .await;
        let snapshot = studio.store().load_snapshot();
        assert_eq!(
            snapshot
                .input_by_id(camera)
                .unwrap()
                .ptz
                .as_ref()
                .unwrap()
                .password,
            "camera-secret"
        );
    }
    let state = || studio.store().load_snapshot();
    let status = || state().input_by_id(camera).unwrap().ptz_status.clone();
    post("move", Some(json!({"pan": 1.1, "tilt": 0, "zoom": 0})), 400).await;
    post(
        "move",
        Some(json!({"pan": 0.8, "tilt": -0.3, "zoom": 0.5})),
        200,
    )
    .await;
    until(|| status().pan > 0.12).await;
    post("stop", None, 200).await;
    until(|| !status().moving).await;
    post("focus", Some(json!({"mode": "auto"})), 200).await;
    post("presets/1/save", Some(json!({"name": "Desk"})), 200).await;
    until(|| {
        !state()
            .input_by_id(camera)
            .unwrap()
            .ptz
            .as_ref()
            .unwrap()
            .presets
            .is_empty()
    })
    .await;
    let saved = state()
        .input_by_id(camera)
        .unwrap()
        .ptz
        .as_ref()
        .unwrap()
        .presets[0]
        .clone();
    assert_eq!(saved.name, "Desk");
    post("home", None, 200).await;
    until(|| status().pan == 0. && !status().moving).await;
    post("presets/1/recall", None, 200).await;
    until(|| status().active_preset == Some(1) && !status().moving).await;
    assert!((status().pan - saved.pan).abs() < 0.001);
    json_request(
        addr,
        "POST",
        "/api/v1/command",
        Some(json!({
            "kind": "function", "function": "PTZHome", "input": camera
        })),
        200,
    )
    .await;
    until(|| status().pan == 0. && status().active_preset.is_none() && !status().moving).await;
    json_request(addr, "DELETE", &format!("{control}/presets/1"), None, 200).await;
    post("config", Some(json!({"enabled": true, "protocol": "virtual", "password": "***", "clear_password": true})), 200).await;
    assert_eq!(
        json_request(addr, "GET", &control, None, 200).await["config"]["password"],
        ""
    );
}

async fn browser(studio: &StudioRuntime, addr: SocketAddr) {
    let id = InputId::new();
    studio
        .backend()
        .dispatch_core(CoreCommand::AddInput {
            id: Some(id),
            title: "Browser fixture".into(),
            short_title: None,
            category: InputCategory::None,
            source: InputSourceConfig::WebBrowser(WebBrowserConfig {
                width: 160,
                height: 90,
                ..Default::default()
            }),
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
    until(|| studio.store().load_snapshot().input_by_id(id).is_some()).await;
    let post = async |path: &str, body, status| {
        json_request(
            addr,
            "POST",
            &format!("/api/v1/browser/{id}/{path}"),
            body,
            status,
        )
        .await
    };
    post("navigate", Some(json!({"url": "file:///etc/passwd"})), 400).await;
    let url = "data:text/html,<button>Wave 4</button>";
    post("navigate", Some(json!({"url": url})), 200).await;
    post("reload", None, 200).await;
    post("css", Some(json!({"css": "a".repeat(65537)})), 400).await;
    let css = "button { color: red }";
    post("css", Some(json!({"css": css})), 200).await;
    post(
        "interact",
        Some(json!({"kind": "move", "x": 5, "y": 7})),
        200,
    )
    .await;
    post(
        "interact",
        Some(json!({"kind": "text", "text": "Wave 4"})),
        200,
    )
    .await;
    let snapshot = studio.store().load_snapshot();
    let InputSourceConfig::WebBrowser(config) = &snapshot.input_by_id(id).unwrap().source else {
        panic!("expected browser source");
    };
    assert_eq!(config.url, url);
    assert_eq!(config.custom_css, css);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wave_four_controls_run_through_the_headless_studio() {
    let _gpu = HEADLESS_GPU_LOCK.lock().await;
    let loopback = "127.0.0.1:0".parse().unwrap();
    let studio = StudioRuntime::headless(AppConfig {
        api: ApiConfig {
            http_bind: loopback,
            tcp_bind: loopback,
            auth: ApiAuthConfig {
                mode: AuthMode::BearerToken {
                    token: TOKEN.into(),
                },
                ..ApiAuthConfig::default()
            },
            ..ApiConfig::default()
        },
        production: ProductionSettings {
            width: 160,
            height: 90,
            frame_rate: FrameRate::new(24, 1),
            ..ProductionSettings::default()
        },
        virtual_camera_namespace: Some(Uuid::new_v4().simple().to_string()),
        audio_null: true,
        ..AppConfig::default()
    })
    .await
    .unwrap();
    let addr = studio.http_addr().unwrap();
    virtual_camera(&studio, addr).await;
    omt_output(&studio, addr).await;
    ptz(&studio, addr).await;
    assert!(
        json_request(addr, "POST", "/api/v1/ptz/discover", None, 200)
            .await
            .is_array()
    );
    browser(&studio, addr).await;
    for (method, path) in [
        ("GET", "/api/v1/plugins"),
        ("POST", "/api/v1/plugins/rescan"),
    ] {
        let status = json_request(addr, method, path, None, 200).await;
        assert!(
            status["loaded"].is_array()
                && status["diagnostics"].is_array()
                && status["sources"].is_array()
        );
    }
    assert!(
        json_request(addr, "GET", "/api/v1/audio/applications", None, 200)
            .await
            .is_array()
    );
    let (headers, mut shell) = request(addr, "GET", "/controller", None, false, 200).await;
    let policy = headers
        .lines()
        .find(|line| line.starts_with("content-security-policy:"))
        .unwrap();
    assert_eq!(policy.matches("'sha256-").count(), 2);
    assert!(!policy.contains("unsafe-inline"));
    let mut html = String::new();
    timeout(WAIT, shell.read_to_string(&mut html))
        .await
        .unwrap()
        .unwrap();
    for label in [
        "data-view=\"ptz\"",
        r#"<option value="en" lang="en">English</option>"#,
        r#"<option value="pt-BR" lang="pt-BR">Português (Brasil)</option>"#,
        r#"<option value="es" lang="es">Español</option>"#,
        "Salvar posições",
        "Guardar posiciones",
        "Cámara virtual",
        "Save Mode",
        "Virtual Cam",
        "Câmera virtual",
        "pointercancel",
    ] {
        assert!(html.contains(label), "missing {label}");
    }
    studio.shutdown().await.unwrap();
}
