//! Loopback tests over real localhost TCP sockets.
use super::*;
use crate::{
    AlphaMode, ClockMode, Colorimetry, ExternalOutputBackendKind, MasterClock, PixelFormat,
    VideoFrame, plugins::PluginRegistry,
};
use openmix_core::FrameRate;
use parking_lot::Mutex;
use std::{
    io::{ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(15);

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn local_sender(name: &str, port: u16) -> OmtSender {
    let mut config = OmtSenderConfig::new(name);
    config.bind = IpAddr::V4(Ipv4Addr::LOCALHOST);
    config.port = Some(port);
    OmtSender::bind(&config, None).unwrap()
}

fn url_of(sender: &OmtSender) -> String {
    OmtUrl::new("127.0.0.1", sender.local_addr().port(), sender.name()).to_string()
}

#[derive(Debug, Clone, Default)]
struct Ingest(Arc<Mutex<Vec<f32>>>);
impl AudioIngestStream for Ingest {
    fn input_id(&self) -> InputId {
        InputId::default()
    }
    fn push_interleaved(&mut self, samples: &[f32]) -> usize {
        self.0.lock().extend_from_slice(samples);
        samples.len() / 2
    }
    fn capacity_frames(&self) -> usize {
        96_000
    }
    fn available_frames(&self) -> usize {
        96_000
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> u8 {
        2
    }
}

fn open(url: &str, ingest: Option<Ingest>) -> Box<dyn VideoSource> {
    OmtMediaPlugin::default()
        .open_source(
            InputId::new(),
            url,
            0,
            Arc::new(FrameBufferPool::default()),
            ingest.map(|i| Box::new(i) as Box<dyn AudioIngestStream>),
        )
        .unwrap()
}

fn next_frame(source: &mut dyn VideoSource, clock: &mut MasterClock) -> Arc<VideoFrame> {
    let mut frame = None;
    wait_until("an OMT frame", || {
        frame = source.poll_frame(clock.advance_tick());
        frame.is_some()
    });
    frame.unwrap()
}

fn pixels(frame: &VideoFrame) -> Vec<u8> {
    let mut out = Vec::new();
    frame.cpu_planes().unwrap().write_tight(&mut out).unwrap();
    out
}

fn clock() -> MasterClock {
    MasterClock::new(FrameRate::default(), ClockMode::ManualStep)
}

#[test]
fn plugin_metadata_matches_the_builtin_contract() {
    let plugin = OmtMediaPlugin::default();
    let meta = plugin.metadata().unwrap();
    assert_eq!(meta.id, PLUGIN_ID);
    assert_eq!(meta.license, "Apache-2.0");
    assert_eq!(meta.protocol, StreamProtocol::Omt);
    assert_eq!(
        meta.capabilities,
        abi::CAP_NETWORK_SOURCE | abi::CAP_NETWORK_SINK | abi::CAP_TALLY
    );
    assert!(meta.builtin);
    assert!(
        plugin
            .open_source(InputId::new(), "ndi://x", 0, Arc::default(), None)
            .is_err()
    );
}

#[test]
fn rgba_and_bgra_alpha_round_trip_bit_exact() {
    for codec in [Codec::Rgba, Codec::Bgra] {
        let mut sender = local_sender("Alpha", 0);
        let mut source = open(&url_of(&sender), None);
        // Fully transparent, half and opaque pixels with distinct colour channels.
        let sent: Vec<u8> = [0u8, 128, 255, 77]
            .iter()
            .zip(0u8..)
            .flat_map(|(&a, i)| [10 * i, 200 - i, 33 + i, a])
            .cycle()
            .take(4 * 4 * 2)
            .collect();
        sender.send_pixels(codec, 4, 2, 1_000, &sent).unwrap();
        let frame = next_frame(source.as_mut(), &mut clock());
        assert_eq!(frame.format, codec.pixel_format());
        assert_eq!(frame.alpha, AlphaMode::Straight);
        assert_eq!((frame.width, frame.height), (4, 2));
        assert_eq!(pixels(&frame), sent, "{codec:?}");
        source.shutdown();
    }
}

#[test]
fn stereo_audio_round_trips_and_silence_has_no_payload() {
    let mut sender = local_sender("Audio", 0);
    let ingest = Ingest::default();
    let mut source = open(&url_of(&sender), Some(ingest.clone()));
    wait_until("receiver connection", || sender.stats().clients == 1);
    let tone: Vec<f32> = (0..1600u16)
        .map(|i| (f32::from(i) * 0.013).sin() * 0.75)
        .collect();
    let silence = vec![0.0f32; 1600];
    sender.send_audio(&tone, 48_000, 2, 0).unwrap();
    sender.send_audio(&silence, 48_000, 2, 16_666_667).unwrap();
    // Below -120 dBFS also counts as silence.
    sender
        .send_audio(&[1.0e-7; 960], 48_000, 2, 33_333_333)
        .unwrap();
    let mut clock = clock();
    wait_until("audio delivery", || {
        source.poll_frame(clock.advance_tick());
        ingest.0.lock().len() >= 1600 + 1600 + 960
    });
    let received = ingest.0.lock().clone();
    assert_eq!(received.len(), 1600 + 1600 + 960);
    let bits = |s: &[f32]| s.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&received[..1600]), bits(&tone));
    assert!(received[1600..].iter().all(|&s| s.to_bits() == 0));
    let stats = sender.stats();
    assert_eq!(stats.audio_frames, 3);
    assert_eq!(stats.silent_audio_frames, 2);
    assert_eq!(stats.audio_payload_bytes, 1600 * 4);
    // On the wire a silent chunk is only its two headers.
    let mut chunk = Vec::new();
    assert!(wire::encode_audio(&mut chunk, 48_000, 2, 0, &silence).unwrap());
    assert_eq!(chunk.len(), wire::HEADER_LEN + wire::AUDIO_HEADER_LEN);
    let (len, kind) = wire::read_header(&mut chunk.as_slice()).unwrap();
    assert_eq!((len, kind), (wire::AUDIO_HEADER_LEN, wire::FRAME_AUDIO));
    let mut buffers = wire::Buffers::default();
    let wire::Frame::Audio(header) = wire::read_frame(&mut chunk.as_slice(), &mut buffers).unwrap()
    else {
        panic!("expected audio");
    };
    assert!(header.is_silent());
    assert_eq!(header.frame_samples, 800);
    assert_eq!(buffers.audio.len(), 1600);
    source.shutdown();
}

#[test]
fn tally_and_metadata_travel_both_ways_across_receivers() {
    let mut sender = local_sender("Tally", 0);
    let url = OmtUrl::parse(&url_of(&sender)).unwrap();
    let mut first = open(&url.to_string(), None);
    let mut second = open(&url.to_string(), None);
    let observer = OmtReceiver::connect(url).unwrap();
    wait_until("three receivers", || sender.stats().clients == 3);
    assert_eq!(sender.tally(), (false, false));
    first.set_tally(true, false);
    wait_until("program tally", || sender.tally() == (true, false));
    second.set_tally(false, true);
    wait_until("aggregated tally", || sender.tally() == (true, true));
    first.set_tally(false, false);
    wait_until("program released", || sender.tally() == (false, true));
    second.shutdown();
    drop(second);
    wait_until("preview released", || sender.tally() == (false, false));
    sender
        .send_metadata("<OMTGroup>Studio A</OMTGroup>")
        .unwrap();
    sender
        .send_metadata(r#"<OMTWeb Url="http://studio.local/control" />"#)
        .unwrap();
    wait_until("sender metadata", || {
        observer.metadata().web.is_some() && observer.metadata().group.is_some()
    });
    assert_eq!(observer.metadata().group.as_deref(), Some("Studio A"));
    assert_eq!(
        observer.metadata().web.as_deref(),
        Some("http://studio.local/control")
    );
    assert!(sender.send_metadata("<OMTTally Program=").is_err());
    first.shutdown();
}

#[test]
fn receiver_reconnects_after_the_sender_restarts_on_the_same_port() {
    let mut sender = local_sender("Restart", 0);
    let port = sender.local_addr().port();
    let mut source = open(&url_of(&sender), None);
    let mut clock = clock();
    sender.send_pixels(Codec::Bgra, 2, 2, 0, &[1; 16]).unwrap();
    assert_eq!(pixels(&next_frame(source.as_mut(), &mut clock)), [1; 16]);
    assert_eq!(source.telemetry().health, SourceHealth::Ready);
    drop(sender);
    wait_until("disconnect", || {
        source.poll_frame(clock.advance_tick());
        source.telemetry().health != SourceHealth::Ready
    });
    let end = Instant::now() + WAIT;
    let mut sender = loop {
        let mut config = OmtSenderConfig::new("Restart");
        config.bind = IpAddr::V4(Ipv4Addr::LOCALHOST);
        config.port = Some(port);
        match OmtSender::bind(&config, None) {
            Ok(sender) => break sender,
            Err(error) => {
                assert!(Instant::now() < end, "rebind failed: {error}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    wait_until("automatic reconnect", || sender.stats().clients == 1);
    sender.send_pixels(Codec::Bgra, 2, 2, 0, &[2; 16]).unwrap();
    assert_eq!(pixels(&next_frame(source.as_mut(), &mut clock)), [2; 16]);
    assert_eq!(source.telemetry().health, SourceHealth::Ready);
    source.shutdown();
}

#[test]
fn transfers_4k_uyvy_and_bgra_frames_with_bounded_memory() {
    let (width, height) = (3840, 2160);
    for codec in [Codec::Uyvy, Codec::Bgra] {
        let mut sender = local_sender("UHD", 0);
        let pool = Arc::new(FrameBufferPool::default());
        let mut source = OmtMediaPlugin::default()
            .open_source(InputId::new(), &url_of(&sender), 0, pool.clone(), None)
            .unwrap();
        wait_until("receiver connection", || sender.stats().clients == 1);
        let len = wire::VideoHeader::tight(codec, width, height).tight_len();
        let mut clock = clock();
        let started = Instant::now();
        for frame_index in 0..4u8 {
            let sent: Vec<u8> = (0..len)
                .map(|i: usize| {
                    i.to_le_bytes()[0]
                        .wrapping_mul(31)
                        .wrapping_add(frame_index)
                })
                .collect();
            sender
                .send_pixels(codec, width, height, u64::from(frame_index), &sent)
                .unwrap();
            let frame = next_frame(source.as_mut(), &mut clock);
            assert_eq!((frame.width, frame.height), (width, height));
            assert_eq!(frame.format, codec.pixel_format());
            let expected = if codec == Codec::Bgra {
                AlphaMode::Straight
            } else {
                AlphaMode::Opaque
            };
            assert_eq!(frame.alpha, expected);
            assert!(
                pixels(&frame) == sent,
                "{codec:?} frame {frame_index} corrupted"
            );
        }
        assert!(started.elapsed() < Duration::from_secs(60));
        // Recycled planes: a handful of frames, never one allocation per frame.
        assert!(pool.allocated_bytes() <= 4 * len + 64 * 1024 * 1024);
        source.shutdown();
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn malformed_chunks_are_rejected_without_panicking() {
    use wire::{Buffers, WireError, read_frame};
    let chunk = |len: u32, kind: u32, body: &[u8]| {
        let mut out = len.to_le_bytes().to_vec();
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(body);
        out
    };
    let mut buffers = Buffers::default();
    let mut read = |bytes: Vec<u8>| read_frame(&mut bytes.as_slice(), &mut buffers);
    assert!(matches!(
        read(chunk(u32::MAX, 1, &[])),
        Err(WireError::Oversized(_))
    ));
    assert!(matches!(
        read(chunk(70_000, 3, &[])),
        Err(WireError::Oversized(_))
    ));
    assert!(matches!(
        read(chunk(4, 9, &[0; 4])),
        Err(WireError::UnknownType(9))
    ));
    assert!(matches!(
        read(chunk(100, 1, &[0; 10])),
        Err(WireError::Io(_))
    ));
    assert!(matches!(
        read(chunk(10, 1, &[0; 10])),
        Err(WireError::Malformed(_))
    ));
    assert!(matches!(read(vec![1, 2, 3]), Err(WireError::Io(_))));
    let video = |codec: &[u8; 4], w: u32, h: u32, stride: u32, extra: usize| {
        let mut body = codec.to_vec();
        for v in [w, h, 30, 1, 1] {
            body.extend_from_slice(&v.to_le_bytes());
        }
        body.extend_from_slice(&0u64.to_le_bytes());
        body.extend_from_slice(&stride.to_le_bytes());
        body.resize(body.len() + extra, 0);
        chunk(u32::try_from(body.len()).unwrap(), 1, &body)
    };
    for bad in [
        video(b"BGRA", 0, 2, 0, 0),
        video(b"BGRA", 9000, 2, 36_000, 0),
        video(b"BGRA", 2, 2, 4, 16),
        video(b"BGRA", 2, 2, 8, 15),
        video(b"NV12", 3, 2, 3, 9),
        video(b"OMZ9", 2, 2, 8, 16),
        video(b"UYVY", 4096, 4096, 8192, 8),
    ] {
        assert!(matches!(read(bad), Err(WireError::Malformed(_))));
    }
    // A padded stride is repacked to tight rows.
    let mut padded = video(b"BGRA", 1, 2, 8, 16);
    let n = padded.len();
    padded[n - 16..].copy_from_slice(&[1, 2, 3, 4, 9, 9, 9, 9, 5, 6, 7, 8, 9, 9, 9, 9]);
    let mut buffers = Buffers::default();
    assert!(read_frame(&mut padded.as_slice(), &mut buffers).is_ok());
    assert_eq!(buffers.video, [1, 2, 3, 4, 5, 6, 7, 8]);
    let mut buffers = Buffers::default();
    let mut read = |bytes: Vec<u8>| read_frame(&mut bytes.as_slice(), &mut buffers);
    let audio = |rate: u32, channels: u16, flags: u16, frames: u32, extra: usize| {
        let mut body = rate.to_le_bytes().to_vec();
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&flags.to_le_bytes());
        body.extend_from_slice(&frames.to_le_bytes());
        body.extend_from_slice(&0u64.to_le_bytes());
        body.resize(body.len() + extra, 0);
        chunk(u32::try_from(body.len()).unwrap(), 2, &body)
    };
    for bad in [
        audio(48_000, 2, 1, 10, 4),
        audio(48_000, 0, 0, 10, 0),
        audio(1, 2, 0, 1, 8),
        audio(48_000, 2, 0, 10, 79),
        audio(48_000, 2, 0, 400_000, 0),
    ] {
        assert!(matches!(read(bad), Err(WireError::Malformed(_))));
    }
    assert!(matches!(
        read(chunk(2, 3, &[0xff, 0xfe])),
        Err(WireError::Malformed(_))
    ));
    for xml in [
        "<OMTTally Program=\"1\"",
        "<OMTTally Program=\"yes\" />",
        "<!DOCTYPE a [<!ENTITY x \"xxxxxxxx\">]><OMTGroup>&x;&x;</OMTGroup>",
        "",
    ] {
        assert!(wire::parse_metadata(xml).is_err(), "{xml}");
    }
    let tally = wire::parse_metadata(&wire::tally_xml(true, false)).unwrap();
    assert_eq!(tally.tally, Some((true, false)));
    // Deterministic fuzz of the chunk and mDNS decoders.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut buffers = Buffers::default();
    for round in 0..3000 {
        let len = (next() % 128) as usize;
        let mut bytes: Vec<u8> = (0..len).map(|_| next().to_le_bytes()[0]).collect();
        if round % 3 == 0 && bytes.len() >= 8 {
            let kind = 1 + (next() % 3) as u32;
            bytes[..4].copy_from_slice(&u32::try_from(len - 8).unwrap().to_le_bytes());
            bytes[4..8].copy_from_slice(&kind.to_le_bytes());
        }
        let _ = read_frame(&mut bytes.as_slice(), &mut buffers);
        let _ = discovery::parse(&bytes);
    }
    // A compression pointer loop is rejected.
    let mut looped = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    looped.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 120, 0, 0]);
    assert!(discovery::parse(&looped).is_none());
}

#[test]
fn hostile_peers_cannot_crash_sender_or_receiver() {
    // A fake sender announcing a 4 GiB chunk.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let evil = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.write_all(&[0xff, 0xff, 0xff, 0xff, 1, 0, 0, 0]);
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let receiver = OmtReceiver::connect(OmtUrl::new("127.0.0.1", port, "Evil")).unwrap();
    wait_until("protocol error", || receiver.stats().protocol_errors >= 2);
    let mut staging = Vec::new();
    assert!(receiver.take_video(&mut staging).is_none());
    evil.join().unwrap();
    drop(receiver);
    // A fake receiver that pushes video at a real sender is disconnected.
    let mut sender = local_sender("Guarded", 0);
    let mut stream = TcpStream::connect(sender.local_addr()).unwrap();
    wait_until("raw client", || sender.stats().clients == 1);
    let mut frame = Vec::new();
    wire::encode_video(
        &mut frame,
        &wire::VideoHeader::tight(Codec::Bgra, 1, 1),
        &[0; 4],
    )
    .unwrap();
    stream.write_all(&frame).unwrap();
    wait_until("hostile receiver dropped", || sender.stats().clients == 0);
    let mut sink = Vec::new();
    let _ = stream.read_to_end(&mut sink);
    sender.send_pixels(Codec::Bgra, 1, 1, 0, &[0; 4]).unwrap();
}

#[test]
fn urls_parse_strictly_and_round_trip() {
    let url = OmtUrl::parse(
        "omt://192.168.1.20:6400/Camera%201?alpha=0&quality=low&reconnect_ms=500&timeout_ms=2500",
    )
    .unwrap();
    assert_eq!(url.host, "192.168.1.20");
    assert_eq!(url.port, 6400);
    assert_eq!(url.name, "Camera 1");
    assert!(!url.alpha);
    assert_eq!(url.quality, Quality::Low);
    assert_eq!(url.reconnect_ms, Some(500));
    assert_eq!(url.timeout_ms, Some(2500));
    assert_eq!(OmtUrl::parse(&url.to_string()).unwrap(), url);
    let v6 = OmtUrl::parse("OMT://[::1]:6401/Program").unwrap();
    assert_eq!((v6.host.as_str(), v6.port), ("::1", 6401));
    assert_eq!(v6.to_string(), "omt://[::1]:6401/Program");
    assert_eq!(
        OmtUrl::new("studio-pc.local", 6600, "Out/Main").to_string(),
        "omt://studio-pc.local:6600/Out%2FMain"
    );
    for bad in [
        "ndi://host:1/a",
        "omt://host/a",
        "omt://host:0/a",
        "omt://host:70000/a",
        "omt://host:6400/",
        "omt://host:6400",
        "omt://host:6400/a/b",
        "omt://us:er@host:6400/a",
        "omt://ho st:6400/a",
        "omt://host:6400/a\n",
        "omt://host:6400/%ZZ",
        "omt://host:6400/%00",
        "omt://host:6400/a?alpha=2",
        "omt://host:6400/a?quality=ultra",
        "omt://host:6400/a?reconnect_ms=1",
        "omt://host:6400/a?timeout_ms=1",
        "omt://[fe80::1:6400/a",
    ] {
        assert!(OmtUrl::parse(bad).is_err(), "{bad}");
    }
    assert_eq!(OmtUrl::parse_bind("omt://127.0.0.1:0/Out").unwrap().port, 0);
}

#[test]
fn discovery_lists_local_senders_and_mdns_peers() {
    let plugin = OmtMediaPlugin::with_discovery(Discovery::with_multicast(false));
    let name = format!("Loopback {}", uuid::Uuid::new_v4());
    let sender = local_sender(&name, 0);
    let expected = url_of(&sender);
    let listed = plugin.discover_sources();
    assert!(
        listed
            .iter()
            .any(|s| s.protocol == StreamProtocol::Omt && s.name == name && s.url == expected),
        "{listed:?}"
    );
    drop(sender);
    assert!(!plugin.discover_sources().iter().any(|s| s.url == expected));
    // A LAN advertisement parsed from the DNS-SD wire format.
    let packet = discovery::encode_advertisement("Studio Cam", 6420, 120);
    let message = discovery::parse(&packet).unwrap();
    assert!(message.response);
    let kinds: Vec<_> = message
        .records
        .iter()
        .map(|r| match r.data {
            discovery::RData::Ptr(_) => discovery::TYPE_PTR,
            discovery::RData::Srv { .. } => discovery::TYPE_SRV,
            discovery::RData::Txt(_) => discovery::TYPE_TXT,
            discovery::RData::A(_) => discovery::TYPE_A,
            discovery::RData::Other => 0,
        })
        .collect();
    assert_eq!(
        kinds,
        [
            discovery::TYPE_PTR,
            discovery::TYPE_SRV,
            discovery::TYPE_TXT,
            discovery::TYPE_A
        ]
    );
    let txt = message
        .records
        .iter()
        .find_map(|r| match &r.data {
            discovery::RData::Txt(entries) => Some(entries.clone()),
            _ => None,
        })
        .unwrap();
    assert!(txt.contains(&"version=1".to_owned()) && txt.contains(&"alpha=1".to_owned()));
    let peer = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));
    assert!(discovery::ingest_for_test(
        plugin.discovery(),
        &packet,
        peer
    ));
    let advertised = discovery::local_ipv4();
    let found = plugin.discover_sources();
    let cam = found.iter().find(|s| s.name == "Studio Cam").unwrap();
    assert_eq!(cam.url, format!("omt://{advertised}:6420/Studio%20Cam"));
    let goodbye = discovery::encode_advertisement("Studio Cam", 6420, 0);
    assert!(discovery::ingest_for_test(
        plugin.discovery(),
        &goodbye,
        peer
    ));
    assert!(
        !plugin
            .discover_sources()
            .iter()
            .any(|s| s.name == "Studio Cam")
    );
    assert!(plugin.discovery().degraded().is_some());
}

#[test]
fn sink_publishes_routed_output_with_alpha_and_audio() {
    let plugin = OmtMediaPlugin::with_discovery(Discovery::with_multicast(false));
    let config = ExternalOutputConfig {
        backend: ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt),
        device_or_target_name: "omt://127.0.0.1:0/Program Out".into(),
        pixel_format: PixelFormat::Bgra8,
        ..ExternalOutputConfig::default()
    };
    let mut sink = plugin.open_sink(&config).unwrap();
    let url = sink.name().replace("0.0.0.0", "127.0.0.1");
    assert!(
        url.starts_with("omt://127.0.0.1:") && url.ends_with("/Program%20Out"),
        "{url}"
    );
    let ingest = Ingest::default();
    let mut source = open(&url, Some(ingest.clone()));
    let data: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(7)).collect();
    sink.push_video_frame(CompositorOutputFrame::TightReadback {
        tick_id: 1,
        pts_ns: 5,
        frame_rate: FrameRate::default(),
        width: 4,
        height: 4,
        format: PixelFormat::Bgra8,
        colorimetry: Colorimetry::SRGB_FULL,
        data: data.clone().into(),
    })
    .unwrap();
    let mut clock = clock();
    let frame = next_frame(source.as_mut(), &mut clock);
    assert_eq!(frame.alpha, AlphaMode::Straight);
    assert_eq!(pixels(&frame), data);
    sink.push_audio_interleaved(&[0.25, -0.25], 48_000, 0)
        .unwrap();
    wait_until("sink audio", || {
        source.poll_frame(clock.advance_tick());
        ingest.0.lock().len() == 2
    });
    let yuy2 = CompositorOutputFrame::TightReadback {
        tick_id: 2,
        pts_ns: 6,
        frame_rate: FrameRate::default(),
        width: 2,
        height: 2,
        format: PixelFormat::Yuy2,
        colorimetry: Colorimetry::HD_BT709_LIMITED,
        data: vec![0; 8].into(),
    };
    assert!(sink.push_video_frame(yuy2).is_err());
    sink.finalize_and_stop().unwrap();
    assert!(sink.push_audio_interleaved(&[0.0, 0.0], 48_000, 0).is_err());
    source.shutdown();
}

#[derive(Debug)]
struct FakeNativeOmt;
impl ExternalMediaPlugin for FakeNativeOmt {
    fn protocol(&self) -> StreamProtocol {
        StreamProtocol::Omt
    }
    fn discover_sources(&self) -> Vec<DiscoveredNetworkSource> {
        Vec::new()
    }
    fn open_source(
        &self,
        _: InputId,
        _: &str,
        _: u32,
        _: Arc<FrameBufferPool>,
        _: Option<Box<dyn AudioIngestStream>>,
    ) -> Result<Box<dyn VideoSource>, VideoError> {
        Err(failure("fake"))
    }
    fn open_sink(&self, _: &ExternalOutputConfig) -> Result<Box<dyn VideoSink>, VideoError> {
        Err(failure("fake"))
    }
}

#[test]
fn registry_orders_the_builtin_after_other_omt_plugins() {
    let registry = PluginRegistry::with_defaults(
        vec![],
        vec![Arc::new(FakeNativeOmt)],
        vec![Arc::new(OmtMediaPlugin::with_discovery(
            Discovery::with_multicast(false),
        ))],
    );
    let plugins = registry.plugins();
    assert_eq!(plugins.len(), 2);
    assert!(plugins[0].metadata().is_none());
    assert_eq!(plugins[1].metadata().unwrap().id, PLUGIN_ID);
    assert_eq!(registry.status().loaded.len(), 1);
}

fn connect_to(addr: std::net::SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
}

/// True once the peer closed the connection (end of stream or reset).
fn closed_by_peer(stream: &mut TcpStream) -> bool {
    let mut byte = [0u8; 1];
    match stream.read(&mut byte) {
        Ok(read) => read == 0,
        Err(error) => matches!(
            error.kind(),
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe
        ),
    }
}

fn accept_within(listener: &TcpListener) -> TcpStream {
    let end = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                return stream;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < end, "receiver never connected");
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("accept failed: {error}"),
        }
    }
}

fn raw_peer(reconnect_ms: u32, timeout_ms: u32) -> (TcpListener, OmtReceiver) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut url = OmtUrl::new("127.0.0.1", listener.local_addr().unwrap().port(), "Raw");
    url.reconnect_ms = Some(reconnect_ms);
    url.timeout_ms = Some(timeout_ms);
    (listener, OmtReceiver::connect(url).unwrap())
}

#[test]
fn sender_bounds_receivers_and_reaps_dead_ones() {
    let mut config = OmtSenderConfig::new("Capped");
    config.bind = IpAddr::V4(Ipv4Addr::LOCALHOST);
    config.port = Some(0);
    config.max_clients = 3;
    let sender = OmtSender::bind(&config, None).unwrap();
    let addr = sender.local_addr();
    let mut held: Vec<_> = (0..3).map(|_| connect_to(addr)).collect();
    wait_until("three receivers", || sender.stats().clients == 3);
    // Excess receivers are closed without ever being attached.
    let mut excess: Vec<_> = (0..2).map(|_| connect_to(addr)).collect();
    wait_until("rejections", || sender.stats().rejected_clients == 2);
    assert!(excess.iter_mut().all(closed_by_peer));
    assert_eq!(sender.stats().clients, 3);
    assert_eq!(sender.tracked_clients(), 3);
    // Dead receivers free their slots so a full table never wedges the listener.
    held.clear();
    wait_until("dead receivers", || sender.stats().clients == 0);
    let again: Vec<_> = (0..3).map(|_| connect_to(addr)).collect();
    wait_until("replacements", || sender.stats().clients == 3);
    assert_eq!(sender.stats().rejected_clients, 2);
    assert_eq!(sender.tracked_clients(), 3, "dead clients reaped");
    drop(again);
}

#[test]
fn slow_receiver_drops_frames_without_blocking_the_producer() {
    let mut sender = local_sender("Slow", 0);
    let mut stalled = connect_to(sender.local_addr());
    wait_until("slow receiver", || sender.stats().clients == 1);
    let frame = vec![9u8; 1280 * 720 * 4];
    for pts in 0..40 {
        sender
            .send_pixels(Codec::Bgra, 1280, 720, pts, &frame)
            .unwrap();
    }
    let stats = sender.stats();
    assert_eq!(stats.video_frames, 40);
    assert!(stats.dropped > 0, "{stats:?}");
    // Stopping must not wait for a receiver that never reads.
    let started = Instant::now();
    drop(sender);
    assert!(started.elapsed() < Duration::from_secs(10));
    let mut sink = [0u8; 4096];
    while stalled.read(&mut sink).is_ok_and(|read| read > 0) {}
}

#[test]
fn receiver_drops_an_idle_peer_and_reconnects() {
    let (listener, receiver) = raw_peer(200, 300);
    let mut first = accept_within(&listener);
    wait_until("idle disconnect", || {
        receiver.health() == SourceHealth::Disconnected
    });
    assert!(closed_by_peer(&mut first));
    let _second = accept_within(&listener);
    wait_until("reconnect", || receiver.stats().connects == 2);
    assert_eq!(receiver.stats().video_frames, 0);
}

#[test]
fn receiver_drops_a_peer_stalled_inside_a_chunk() {
    let mut chunk = Vec::new();
    wire::encode_video(
        &mut chunk,
        &wire::VideoHeader::tight(Codec::Bgra, 2, 2),
        &[5; 16],
    )
    .unwrap();
    // Stalled mid chunk header, then stalled halfway through the pixel payload.
    for cut in [wire::HEADER_LEN - 3, chunk.len() - 8] {
        let (listener, receiver) = raw_peer(200, 300);
        let mut first = accept_within(&listener);
        first.write_all(&chunk[..cut]).unwrap();
        wait_until("stall disconnect", || {
            receiver.health() == SourceHealth::Disconnected
        });
        assert!(closed_by_peer(&mut first), "cut {cut}");
        let mut second = accept_within(&listener);
        // The reconnected session starts clean: a whole chunk decodes.
        second.write_all(&chunk).unwrap();
        wait_until("complete frame", || receiver.stats().video_frames == 1);
        assert_eq!(receiver.stats().connects, 2);
        let mut staging = Vec::new();
        assert!(receiver.take_video(&mut staging).is_some());
        assert_eq!(staging, [5; 16]);
    }
}

#[test]
fn backoff_grows_while_a_peer_accepts_and_hangs_up() {
    let (listener, receiver) = raw_peer(50, 300);
    let mut accepted = Vec::new();
    for _ in 0..5 {
        drop(accept_within(&listener));
        accepted.push(Instant::now());
    }
    let gaps: Vec<_> = accepted.windows(2).map(|pair| pair[1] - pair[0]).collect();
    // 50, 100, 200, 400 ms: a connect alone must not reset the delay.
    assert!(gaps[3] >= Duration::from_millis(300), "{gaps:?}");
    assert!(gaps[3] > gaps[1], "{gaps:?}");
    assert_eq!(receiver.stats().video_frames, 0);
}

#[test]
fn backoff_resets_after_a_valid_chunk() {
    let (listener, receiver) = raw_peer(50, 5_000);
    // Grow the delay first.
    for _ in 0..4 {
        drop(accept_within(&listener));
    }
    let mut chunk = Vec::new();
    wire::encode_metadata(&mut chunk, "<OMTGroup>Studio A</OMTGroup>").unwrap();
    let mut good = accept_within(&listener);
    good.write_all(&chunk).unwrap();
    wait_until("valid chunk", || receiver.metadata().group.is_some());
    // A valid chunk was seen, so after hanging up the next attempt is quick again.
    drop(good);
    let hung_up = Instant::now();
    let _next = accept_within(&listener);
    assert!(hung_up.elapsed() < Duration::from_millis(400));
}

#[test]
fn premultiplied_flag_selects_premultiplied_alpha() {
    let mut sender = local_sender("Premultiplied", 0);
    let mut source = open(&url_of(&sender), None);
    let mut clock = clock();
    let header = wire::VideoHeader {
        flags: wire::FLAG_ALPHA | wire::FLAG_PREMULTIPLIED,
        ..wire::VideoHeader::tight(Codec::Rgba, 2, 2)
    };
    sender.send_video(&header, &[8; 16]).unwrap();
    assert_eq!(
        next_frame(source.as_mut(), &mut clock).alpha,
        AlphaMode::Premultiplied
    );
    sender.send_pixels(Codec::Rgba, 2, 2, 1, &[8; 16]).unwrap();
    wait_until("straight frame", || {
        source
            .poll_frame(clock.advance_tick())
            .is_some_and(|frame| frame.alpha == AlphaMode::Straight)
    });
    source.shutdown();
}

#[test]
fn sink_targets_are_trimmed_and_validated_before_binding() {
    for good in [
        "",
        "Program",
        "  Program  ",
        "omt://127.0.0.1:0/Test",
        "  omt://127.0.0.1:0/Test  ",
    ] {
        assert_eq!(validate_sink_target(good), Ok(()), "{good:?}");
    }
    for bad in [
        "omt://bad",
        "omt://127.0.0.1:0",
        "  omt://example.com:6400/Name",
        "omt://127.0.0.1:0/a/b",
        "bad\nname",
    ] {
        assert!(validate_sink_target(bad).is_err(), "{bad:?}");
    }
    // A padded bind URL must still bind exactly where it says, never to 0.0.0.0.
    let config = parse_sink_target("  omt://127.0.0.1:0/Test").unwrap();
    assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(config.port, Some(0));
    assert_eq!(config.name, "Test");
    let plugin = OmtMediaPlugin::with_discovery(Discovery::with_multicast(false));
    let sink = plugin
        .open_sink(&ExternalOutputConfig {
            backend: ExternalOutputBackendKind::NetworkPlugin(StreamProtocol::Omt),
            device_or_target_name: "  omt://127.0.0.1:0/Test".into(),
            pixel_format: PixelFormat::Bgra8,
            ..ExternalOutputConfig::default()
        })
        .unwrap();
    assert!(
        sink.name().starts_with("omt://127.0.0.1:"),
        "{}",
        sink.name()
    );
}

fn record_packet(rdata: &[u8], rdlen: u16, kind: u16) -> Vec<u8> {
    let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    packet.extend_from_slice(&[3, b'f', b'o', b'o', 0]);
    packet.extend_from_slice(&kind.to_be_bytes());
    packet.extend_from_slice(&[0, 1, 0, 0, 0, 120]);
    packet.extend_from_slice(&rdlen.to_be_bytes());
    packet.extend_from_slice(rdata);
    packet
}

#[test]
fn mdns_names_cannot_escape_their_rdata() {
    let name = [5, b'a', b'b', b'c', b'd', b'e', 0];
    let ptr = 12;
    assert!(discovery::parse(&record_packet(&name, 7, ptr)).is_some());
    // The declared length ends inside the label, so the name overruns its record.
    assert!(discovery::parse(&record_packet(&name, 2, ptr)).is_none());
    assert!(discovery::parse(&record_packet(&name, 6, ptr)).is_none());
    // Backward compression pointers may leave the RDATA.
    assert!(discovery::parse(&record_packet(&[0xC0, 12], 2, ptr)).is_some());
    // A pointer that straddles the end of the RDATA is still out of bounds.
    assert!(discovery::parse(&record_packet(&[0xC0, 12], 1, ptr)).is_none());
    let mut srv = vec![0, 0, 0, 0, 0x19, 0x00];
    srv.extend_from_slice(&name);
    assert!(discovery::parse(&record_packet(&srv, 13, 33)).is_some());
    assert!(discovery::parse(&record_packet(&srv, 10, 33)).is_none());
}

#[test]
fn mdns_inline_name_bytes_before_a_pointer_stay_inside_their_rdata() {
    // `[2 a b] -> pointer` fits in 5 bytes; shorter declared lengths cut the inline prefix,
    // the label bytes or the pointer, and must not be rescued by following the pointer.
    let compressed = [2, b'a', b'b', 0xC0, 12];
    assert!(discovery::parse(&record_packet(&compressed, 5, 12)).is_some());
    for len in [1, 2, 3, 4] {
        assert!(
            discovery::parse(&record_packet(&compressed, len, 12)).is_none(),
            "PTR len {len}"
        );
    }
    // The label length claims more bytes than the record holds, though the packet has them.
    let overrun = [5, b'a', b'b', b'c', b'd', b'e', 0];
    assert!(discovery::parse(&record_packet(&overrun, 3, 12)).is_none());
    let mut srv = vec![0, 0, 0, 0, 0x19, 0x00];
    srv.extend_from_slice(&compressed);
    assert!(discovery::parse(&record_packet(&srv, 11, 33)).is_some());
    for len in [7, 8, 9, 10] {
        assert!(
            discovery::parse(&record_packet(&srv, len, 33)).is_none(),
            "SRV len {len}"
        );
    }
}

#[test]
fn trickled_bytes_cannot_outlive_the_frame_deadline() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let (listener, receiver) = raw_peer(200, 400);
    let mut peer = accept_within(&listener);
    // Keep sending a 1 KiB video chunk one byte every 40 ms (>40 s total) while
    // asserting the receiver disconnects within 2.5 s while traffic is still flowing.
    let mut chunk = Vec::new();
    wire::encode_video(
        &mut chunk,
        &wire::VideoHeader::tight(Codec::Bgra, 16, 16),
        &vec![5u8; 16 * 16 * 4],
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let started = Instant::now();
    let trickle = std::thread::spawn(move || {
        for &byte in &chunk {
            if stop_flag.load(Ordering::Relaxed) || peer.write_all(&[byte]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        peer
    });
    let deadline = Instant::now() + Duration::from_millis(2_500);
    while receiver.health() != SourceHealth::Disconnected && receiver.stats().connects < 2 {
        assert!(
            Instant::now() < deadline,
            "receiver did not disconnect within 2.5 s under continuous trickle (elapsed {:?})",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    stop.store(true, Ordering::Relaxed);
    let _peer = trickle.join().unwrap();
    assert_eq!(receiver.stats().video_frames, 0);
}

#[test]
fn malformed_metadata_does_not_reset_the_backoff() {
    let (listener, receiver) = raw_peer(100, 5_000);
    for _ in 0..4 {
        drop(accept_within(&listener));
    }
    let mut chunk = Vec::new();
    wire::encode_metadata(&mut chunk, "<OMTGroup>unterminated").unwrap();
    let mut bad = accept_within(&listener);
    bad.write_all(&chunk).unwrap();
    wait_until("rejected metadata", || {
        receiver.stats().metadata_rejected == 1
    });
    drop(bad);
    // The delay had grown to 800 ms and the junk chunk must not have restarted it.
    let hung_up = Instant::now();
    let _next = accept_within(&listener);
    assert!(
        hung_up.elapsed() >= Duration::from_millis(600),
        "{:?}",
        hung_up.elapsed()
    );
}

#[test]
fn leading_unicode_whitespace_cannot_route_a_pinned_target_to_a_native_plugin() {
    let builtin = OmtMediaPlugin::with_discovery(Discovery::with_multicast(false));
    for target in [
        "omt://127.0.0.1:0/Test",
        "\u{00A0}omt://127.0.0.1:0/Test",
        " \tOMT://127.0.0.1:0/Test",
    ] {
        assert!(is_explicit_bind_target(target), "{target:?}");
        assert!(!can_open_sink(&FakeNativeOmt, target), "{target:?}");
        assert!(can_open_sink(&builtin, target), "{target:?}");
        // The built-in transport still binds loopback only.
        let config = parse_sink_target(target).unwrap();
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::LOCALHOST), "{target:?}");
    }
    // Plain stream names remain open to native plugins.
    assert!(!is_explicit_bind_target("Program"));
    assert!(can_open_sink(&FakeNativeOmt, "Program"));
}
