use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha1::{Digest, Sha1};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[test]
fn visca_payloads() {
    use PtzFocusCommand as F;
    for (mode, cmd, value) in [
        (F::Auto, 56, 2),
        (F::Manual, 56, 3),
        (F::Near(1.), 8, 3),
        (F::Far(1.), 8, 2),
        (F::Stop, 8, 0),
    ] {
        assert_eq!(
            visca::packets(7, &Action::Focus(mode))[0],
            [0x87, 1, 4, cmd, value, 255]
        );
    }
    let p = PtzPresetSlot {
        slot: 16,
        ..Default::default()
    };
    assert_eq!(
        visca::packets(1, &Action::Save(p.clone()))[0],
        [129, 1, 4, 63, 1, 15, 255]
    );
    assert_eq!(
        visca::packets(1, &Action::Recall(p))[0],
        [129, 1, 4, 63, 2, 15, 255]
    );
    for (v, pt, z) in [
        ([1., 1., 1.], [24, 20, 2, 1], 39),
        ([-0.5, -0.5, -1.], [12, 10, 1, 2], 55),
        ([0.; 3], [1, 1, 3, 3], 0),
    ] {
        let packets = visca::packets(1, &Action::Move(v));
        assert_eq!(&packets[0][4..8], pt);
        assert_eq!(packets[1], [129, 1, 4, 7, z, 255]);
    }
}
fn config(port: u16, protocol: PtzProtocol) -> PtzConfig {
    PtzConfig {
        host: "127.0.0.1".into(),
        port,
        protocol,
        enabled: true,
        ..Default::default()
    }
}
#[tokio::test]
async fn udp_raw_and_framed() {
    for protocol in [PtzProtocol::ViscaRawUdp, PtzProtocol::ViscaOverIpUdp] {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let cfg = config(socket.local_addr().unwrap().port(), protocol);
        let mut transport = visca::Transport::default();
        transport
            .send(&cfg, &Action::Move([1., -1., 1.]))
            .await
            .unwrap();
        for expected in [
            vec![1, 0, 0, 9, 0, 0, 0, 0, 129, 1, 6, 1, 24, 20, 2, 2, 255],
            vec![1, 0, 0, 6, 0, 0, 0, 1, 129, 1, 4, 7, 39, 255],
        ] {
            let mut data = [0; 32];
            let n = tokio::time::timeout(Duration::from_secs(2), socket.recv(&mut data))
                .await
                .unwrap()
                .unwrap();
            let skip = if protocol == PtzProtocol::ViscaRawUdp {
                8
            } else {
                0
            };
            assert_eq!(data[..n], expected[skip..]);
        }
    }
}
#[tokio::test]
async fn tcp_ip_sequence() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = config(
        listener.local_addr().unwrap().port(),
        PtzProtocol::ViscaOverIpTcp,
    );
    let mut transport = visca::Transport::default();
    for _ in 0..2 {
        transport.send(&cfg, &Action::Home).await.unwrap();
    }
    let (mut stream, _) = listener.accept().await.unwrap();
    for seq in 0..2 {
        let mut buf = [0; 13];
        tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(buf, [1, 0, 0, 5, 0, 0, 0, seq, 129, 1, 6, 4, 255]);
    }
}
#[test]
fn discovery_parses_namespaced_scopes() {
    let xml = r#"<d:ProbeMatches xmlns:d="urn:discovery"><d:ProbeMatch><d:Scopes>onvif://www.onvif.org/name/Stage%20Left</d:Scopes><d:XAddrs>http://camera:8080/device http://other/</d:XAddrs></d:ProbeMatch></d:ProbeMatches>"#;
    let cameras = onvif::parse_matches(xml);
    assert_eq!(cameras[0].name, "Stage Left");
    assert_eq!(cameras[0].host, "camera");
    assert_eq!(cameras[0].port, 8080);
    assert_eq!(onvif::parse_matches("malformed"), vec![]);
}

async fn request(stream: &mut tokio::net::TcpStream) -> String {
    let mut data = vec![];
    loop {
        let mut b = [0; 4096];
        let n = stream.read(&mut b).await.unwrap();
        assert_ne!(n, 0);
        data.extend(&b[..n]);
        let Some(split) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&data[..split])
            .unwrap()
            .to_ascii_lowercase();
        assert!(headers.contains("application/soap+xml"));
        let size: usize = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        if data.len() >= split + 4 + size {
            return String::from_utf8(data[split + 4..].to_vec()).unwrap();
        }
    }
}
fn verify(xml: &str, op: &str) {
    let doc = roxmltree::Document::parse(xml).unwrap();
    assert_eq!(
        doc.root_element().tag_name().namespace(),
        Some("http://www.w3.org/2003/05/soap-envelope")
    );
    let value = |key: &str| {
        doc.descendants()
            .find(|n| n.has_tag_name(key))
            .unwrap()
            .text()
            .unwrap()
    };
    assert_eq!(value("Username"), "a&b");
    assert!(!xml.contains("secret"));
    let nonce = STANDARD.decode(value("Nonce")).unwrap();
    let input = [nonce.as_slice(), value("Created").as_bytes(), b"secret"].concat();
    assert_eq!(value("Password"), STANDARD.encode(Sha1::digest(input)));
    assert!(doc.descendants().any(|n| n.has_tag_name(op)));
    if !matches!(op, "GetCapabilities" | "GetProfiles") {
        assert_eq!(value("ProfileToken"), "main");
    }
    match op {
        "ContinuousMove" => {
            assert!(xml.contains(r#"<tt:PanTilt x="1" y="-0.5"/><tt:Zoom x="0.25"/>"#));
        }
        "SetPreset" => assert_eq!(value("PresetName"), "A & B"),
        "GotoPreset" => assert_eq!(value("PresetToken"), "p1"),
        "Stop" => {
            assert_eq!(value("PanTilt"), "true");
            assert_eq!(value("Zoom"), "true");
        }
        _ => {}
    }
}
#[tokio::test]
async fn http_camera_resolves_services_and_authenticates_each_action() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config(server.local_addr().unwrap().port(), PtzProtocol::Onvif);
    cfg.username = "a&b".into();
    cfg.password = "secret".into();
    let mock = tokio::spawn(async move {
        for op in [
            "GetCapabilities",
            "GetProfiles",
            "GetPresets",
            "ContinuousMove",
            "Stop",
            "SetPreset",
            "GotoPreset",
            "GotoHomePosition",
        ] {
            let (mut stream, _) = server.accept().await.unwrap();
            let xml = request(&mut stream).await;
            verify(&xml, op);
            let body = match op {
                "GetCapabilities" => {
                    "<PTZ><XAddr>/ptz</XAddr></PTZ><Media><XAddr>/media</XAddr></Media>"
                }
                "GetProfiles" => r#"<Profiles token="main"/>"#,
                "GetPresets" => r#"<Preset token="p1"><Name>Wide</Name></Preset>"#,
                "SetPreset" => "<PresetToken>p1</PresetToken>",
                _ => "",
            };
            let reply =
                format!("<Envelope><Body><{op}Response>{body}</{op}Response></Body></Envelope>");
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                        reply.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let client = onvif::Client::connect(&cfg).await.unwrap();
    assert_eq!(
        client.get_presets().await.unwrap(),
        [("p1".into(), "Wide".into())]
    );
    for v in [[1., -0.5, 0.25], [0.; 3]] {
        client.send(&Action::Move(v)).await.unwrap();
    }
    let mut p = PtzPresetSlot {
        name: "A & B".into(),
        ..Default::default()
    };
    p.remote_token = client.send(&Action::Save(p.clone())).await.unwrap();
    assert_eq!(p.remote_token.as_deref(), Some("p1"));
    client.send(&Action::Recall(p)).await.unwrap();
    client.send(&Action::Home).await.unwrap();
    mock.await.unwrap();
}

#[derive(Debug)]
struct Feedback(parking_lot::Mutex<openmix_core::StudioEngine>);
impl CoreCommandSender for Feedback {
    fn try_send_core(&self, cmd: CoreCommand) -> Result<(), crate::VideoError> {
        self.0.lock().apply(cmd).unwrap();
        Ok(())
    }
}
#[test]
fn virtual_velocity_inversion_save_and_interpolated_recall() {
    let mut studio = openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default());
    let id = InputId::new();
    studio
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: "virtual".into(),
            short_title: None,
            category: openmix_core::InputCategory::None,
            source: openmix_core::InputSourceConfig::Blank,
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
    studio
        .apply(CoreCommand::SetInputPtzConfig {
            id,
            config: Some(PtzConfig {
                enabled: true,
                invert_pan: true,
                protocol: PtzProtocol::Virtual,
                ..Default::default()
            }),
        })
        .unwrap();
    let core = Arc::new(Feedback(parking_lot::Mutex::new(studio)));
    let snapshot = || core.0.lock().snapshot();
    let status = || snapshot().inputs[0].ptz_status.clone();
    let mut controller = PtzController::new(Some(core.clone()));
    controller.command(
        V::PtzMove {
            id,
            pan: 1.,
            tilt: 0.5,
            zoom: 0.5,
        },
        &snapshot(),
    );
    controller.tick(Duration::from_secs(1));
    controller.command(V::PtzStop { id }, &snapshot());
    let saved = status();
    assert!((saved.pan + 1.).abs() < f32::EPSILON);
    controller.command(
        V::PtzSavePreset {
            id,
            slot: 4,
            name: Some("Test".into()),
        },
        &snapshot(),
    );
    controller.command(V::PtzHome { id }, &snapshot());
    controller.tick(Duration::from_secs(2));
    controller.command(V::PtzRecallPreset { id, slot: 4 }, &snapshot());
    controller.tick(Duration::from_secs(1));
    assert!(status().moving && (status().pan + 0.5).abs() < f32::EPSILON);
    controller.tick(Duration::from_secs(1));
    assert_eq!(
        status(),
        PtzRuntimeStatus {
            active_preset: Some(4),
            ..saved
        }
    );
}

#[tokio::test]
async fn delayed_camera_keeps_latest_velocity_between_discrete_commands() {
    let pending = Pending::default();
    pending.push(Action::Move([1.; 3]));
    pending.push(Action::Move([0.; 3]));
    pending.push(Action::Home);
    pending.push(Action::Move([-1.; 3]));
    assert!(matches!(pending.next().await,Action::Move(v) if v.iter().all(|x|*x==0.)));
    assert!(matches!(pending.next().await, Action::Home));
    assert!(matches!(pending.next().await,Action::Move(v) if v.iter().all(|x|*x<0.)));
}
