#![forbid(unsafe_code)]

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use mousiki::{Application, Channels, Decoder, Encoder};
use openmix_call_server::{Config, SignalMessage, TallyState, serve};
use openmix_core::{
    AudioBusId, CallConnectionState, CallReturnAudio, CallRuntimeStatus, CallSourceConfig,
    CallVideoPreset, CoreCommand, InputId, InputSourceConfig, OutputRoutingSource,
    ProductionSettings, StudioEngine, StudioSnapshot,
};
use openmix_video::{
    AudioBridgeFactory, AudioBusTap, AudioIngestStream, CallServerConfig, Colorimetry,
    CompositorFrameSink, CompositorOutputFrame, CompositorOutputTap, CoreCommandSender,
    FfmpegCliBackend, HwAccelProbe, OutputSinkConfig, PixelFormat, VideoCodec, VideoCommand,
    VideoEngine, VideoError, VideoFrame, frame_rates::FPS_60,
};
use parking_lot::Mutex;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
    time::{self, Instant},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use webrtc::{
    api::{
        APIBuilder, interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
    },
    ice_transport::ice_candidate::RTCIceCandidateInit,
    interceptor::registry::Registry,
    media::Sample,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        sdp::session_description::RTCSessionDescription,
    },
    rtp_transceiver::{
        RTCPFeedback,
        rtp_codec::{RTCRtpCodecCapability, RTPCodecType},
    },
    track::track_local::{
        TrackLocalWriter, track_local_static_rtp::TrackLocalStaticRTP,
        track_local_static_sample::TrackLocalStaticSample,
    },
};

const FIXTURE: &str = "local-loopback-fixture-studio-key";
const DEADLINE: Duration = Duration::from_secs(12);
const AUDIO_FRAME: Duration = Duration::from_millis(20);
type Pcm = Arc<Mutex<Vec<f32>>>;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Background(JoinHandle<()>);

impl Drop for Background {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn server() -> (String, Background) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config = Config::from_lookup(
        |key| match key {
            "CALL_PUBLIC_URL" => Some(url.clone()),
            "HOST_API_KEY" => Some(FIXTURE.to_owned()),
            "STUN_URLS" => Some(String::new()),
            _ => None,
        },
        false,
    )
    .unwrap();
    let task = Background(tokio::spawn(async move {
        serve(listener, config).await.unwrap();
    }));
    (url, task)
}

#[derive(Debug, Default)]
struct Feedback(Mutex<Vec<(InputId, CallRuntimeStatus)>>);

impl CoreCommandSender for Feedback {
    fn try_send_core(&self, cmd: CoreCommand) -> Result<(), VideoError> {
        if let CoreCommand::ReportCallStatus { id, status } = cmd {
            self.0.lock().push((id, status));
        }
        Ok(())
    }
}

impl Feedback {
    async fn wait(
        &self,
        id: InputId,
        predicate: impl Fn(&CallRuntimeStatus) -> bool,
    ) -> CallRuntimeStatus {
        time::timeout(DEADLINE, async {
            loop {
                if let Some(status) = self.0.lock().iter().rev().find_map(|(entry, status)| {
                    (*entry == id && predicate(status)).then(|| status.clone())
                }) {
                    return status;
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("Call status timed out. Reports: {:?}", *self.0.lock()))
    }
}

#[derive(Debug)]
struct Ingest {
    id: InputId,
    samples: Pcm,
}

impl AudioIngestStream for Ingest {
    fn push_interleaved(&mut self, samples: &[f32]) -> usize {
        let mut captured = self.samples.lock();
        if captured.len() < 48_000 * 4 {
            captured.extend_from_slice(samples);
        }
        samples.len() / 2
    }
    fn available_frames(&self) -> usize {
        self.samples.lock().len() / 2
    }
    fn capacity_frames(&self) -> usize {
        96_000
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> u8 {
        2
    }
    fn input_id(&self) -> InputId {
        self.id
    }
}

#[derive(Debug)]
struct Tone {
    bus: AudioBusId,
    frequency: f32,
    phase: f32,
    frames: u64,
}

impl Tone {
    fn new(bus: AudioBusId, frequency: f32) -> Self {
        Self {
            bus,
            frequency,
            phase: 0.0,
            frames: 0,
        }
    }
}

impl AudioBusTap for Tone {
    fn pop_stereo_interleaved(&mut self, dst: &mut [f32]) -> usize {
        let step = std::f32::consts::TAU * self.frequency / 48_000.0;
        for pair in dst.as_chunks_mut::<2>().0 {
            pair.fill(self.phase.sin() * 0.35);
            self.phase = (self.phase + step) % std::f32::consts::TAU;
        }
        let count = dst.len() / 2;
        self.frames += count as u64;
        count
    }
    fn available_frames(&self) -> usize {
        960
    }
    fn bus(&self) -> AudioBusId {
        self.bus
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn samples_read(&self) -> u64 {
        self.frames
    }
    fn dropped_frames(&self) -> u64 {
        0
    }
}

#[derive(Debug)]
struct Audio {
    id: InputId,
    incoming: Pcm,
}

impl AudioBridgeFactory for Audio {
    fn attach_input_ingest(
        &self,
        input_id: InputId,
        sample_rate: u32,
        channels: u8,
    ) -> Option<Box<dyn AudioIngestStream>> {
        assert_eq!((self.id, 48_000, 2), (input_id, sample_rate, channels));
        Some(Box::new(Ingest {
            id: input_id,
            samples: self.incoming.clone(),
        }))
    }

    fn attach_bus_tap(&self, bus: AudioBusId) -> Option<Box<dyn AudioBusTap>> {
        Some(Box::new(Tone::new(bus, 600.0)))
    }

    fn attach_mix_minus_tap(
        &self,
        bus: AudioBusId,
        exclude_input: InputId,
    ) -> Option<Box<dyn AudioBusTap>> {
        assert_eq!((self.id, AudioBusId::Master), (exclude_input, bus));
        Some(Box::new(Tone::new(bus, 1000.0)))
    }
}

#[derive(Debug)]
struct Video {
    pixels: Arc<[u8]>,
    incoming: Mutex<Option<Arc<VideoFrame>>>,
}

impl Video {
    fn new() -> Self {
        Self {
            pixels: [180, 60, 40, 255].repeat(160 * 90).into(),
            incoming: Mutex::new(None),
        }
    }

    fn received_guest_frame(&self) -> bool {
        self.incoming.lock().as_ref().is_some_and(|frame| {
            (frame.width, frame.height) == (640, 360)
                && frame
                    .cpu_planes()
                    .and_then(|planes| planes.plane_bytes(0))
                    .is_some_and(|pixels| pixels[0] > 140 && pixels[1] < 100 && pixels[3] == 255)
        })
    }
}

impl CompositorOutputTap for Video {
    fn try_recv_output(&self, route: OutputRoutingSource) -> Option<CompositorOutputFrame> {
        (route == OutputRoutingSource::Program).then(|| CompositorOutputFrame::TightReadback {
            tick_id: 0,
            pts_ns: 0,
            frame_rate: FPS_60,
            width: 160,
            height: 90,
            format: PixelFormat::Rgba8,
            colorimetry: Colorimetry::SRGB_FULL,
            data: self.pixels.clone(),
        })
    }
}

impl CompositorFrameSink for Video {
    fn submit_input_frame(&self, _id: InputId, frame: Arc<VideoFrame>) {
        *self.incoming.lock() = Some(frame);
    }
    fn clear_input(&self, _id: InputId) {
        *self.incoming.lock() = None;
    }
}

enum Notice {
    Signal(SignalMessage),
    Close(u16),
}

struct Guest {
    pc: Arc<RTCPeerConnection>,
    audio: Arc<TrackLocalStaticSample>,
    incoming: Pcm,
    notices: mpsc::UnboundedReceiver<Notice>,
    _socket: Background,
}

impl Guest {
    async fn join(url: &str, token: String) -> Self {
        let mut engine = MediaEngine::default();
        engine.register_default_codecs().unwrap();
        let registry = register_default_interceptors(Registry::new(), &mut engine).unwrap();
        let pc = Arc::new(
            APIBuilder::new()
                .with_media_engine(engine)
                .with_interceptor_registry(registry)
                .build()
                .new_peer_connection(RTCConfiguration::default())
                .await
                .unwrap(),
        );
        let audio = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: "audio/opus".into(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1".into(),
                ..RTCRtpCodecCapability::default()
            },
            "guest-audio".into(),
            "guest".into(),
        ));
        let video = Arc::new(TrackLocalStaticRTP::new(
            RTCRtpCodecCapability {
                mime_type: "video/H264".into(),
                clock_rate: 90_000,
                sdp_fmtp_line:
                    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(),
                rtcp_feedback: vec![RTCPFeedback {
                    typ: "nack".into(),
                    parameter: "pli".into(),
                }],
                ..RTCRtpCodecCapability::default()
            },
            "guest-video".into(),
            "guest".into(),
        ));
        let audio_sender = pc.add_track(audio.clone()).await.unwrap();
        let video_sender = pc.add_track(video.clone()).await.unwrap();
        tokio::spawn(async move { while audio_sender.read_rtcp().await.is_ok() {} });
        tokio::spawn(async move { while video_sender.read_rtcp().await.is_ok() {} });

        let incoming = Pcm::default();
        let capture = incoming.clone();
        pc.on_track(Box::new(move |track, _, _| {
            let capture = capture.clone();
            let video = video.clone();
            Box::pin(async move {
                tokio::spawn(async move {
                    let mut decoder = Decoder::new(48_000, Channels::Stereo).unwrap();
                    let mut pcm = vec![0.0; 5760 * 2];
                    while let Ok((packet, _)) = track.read_rtp().await {
                        if track.kind() == RTPCodecType::Video {
                            // Send the encoded return stream back through the separate guest SSRC.
                            video.write_rtp(&packet).await.unwrap();
                        } else if let Ok(frames) =
                            decoder.decode_float(&packet.payload, &mut pcm, false)
                        {
                            let mut captured = capture.lock();
                            if captured.len() < 48_000 * 4 {
                                captured.extend_from_slice(&pcm[..frames * 2]);
                            }
                        }
                    }
                });
            })
        }));

        let (mut ws, _) = connect_async(format!("{}/ws/guest", url.replacen("http", "ws", 1)))
            .await
            .unwrap();
        send(
            &mut ws,
            SignalMessage::GuestAuth {
                token,
                display_name: "Loopback guest".into(),
            },
        )
        .await;
        let (ice, candidates) = mpsc::unbounded_channel();
        pc.on_ice_candidate(Box::new(move |candidate| {
            if let Some(candidate) = candidate {
                let _ = ice.send(candidate.to_json().unwrap());
            }
            Box::pin(async {})
        }));
        let (report, notices) = mpsc::unbounded_channel();
        let task = Background(tokio::spawn(guest_signaling(
            ws,
            pc.clone(),
            candidates,
            report,
        )));
        Self {
            pc,
            audio,
            incoming,
            notices,
            _socket: task,
        }
    }

    fn send_tone(&self) -> Background {
        let track = self.audio.clone();
        Background(tokio::spawn(async move {
            let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Voip).unwrap();
            let mut pcm = [0.0; 1920];
            let mut packet = [0; 1275];
            let mut tone = Tone::new(AudioBusId::Master, 440.0);
            let mut tick = time::interval(AUDIO_FRAME);
            tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                tone.pop_stereo_interleaved(&mut pcm);
                let bytes = encoder.encode_float(&pcm, &mut packet).unwrap();
                if track
                    .write_sample(&Sample {
                        data: Bytes::copy_from_slice(&packet[..bytes]),
                        duration: AUDIO_FRAME,
                        ..Sample::default()
                    })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }))
    }

    async fn tally(&mut self, expected: TallyState) {
        time::timeout(DEADLINE, async {
            loop {
                if let Notice::Signal(SignalMessage::Tally { state, .. }) =
                    self.notices.recv().await.unwrap()
                    && state == expected
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }

    async fn closed(&mut self) -> u16 {
        time::timeout(DEADLINE, async {
            loop {
                if let Notice::Close(code) = self.notices.recv().await.unwrap() {
                    break code;
                }
            }
        })
        .await
        .unwrap()
    }
}

async fn send(ws: &mut Socket, signal: SignalMessage) {
    ws.send(Message::Text(
        serde_json::to_string(&signal).unwrap().into(),
    ))
    .await
    .unwrap();
}

async fn guest_signaling(
    mut ws: Socket,
    pc: Arc<RTCPeerConnection>,
    mut candidates: mpsc::UnboundedReceiver<RTCIceCandidateInit>,
    report: mpsc::UnboundedSender<Notice>,
) {
    let mut slot = None;
    loop {
        tokio::select! {
            message = ws.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let signal = serde_json::from_str::<SignalMessage>(&text).unwrap();
                    match signal {
                        SignalMessage::AuthOk { slot_id, .. } => slot = slot_id,
                        SignalMessage::Offer { slot_id, sdp } => {
                            pc.set_remote_description(RTCSessionDescription::offer(sdp).unwrap()).await.unwrap();
                            let answer = pc.create_answer(None).await.unwrap();
                            let sdp = answer.sdp.clone();
                            pc.set_local_description(answer).await.unwrap();
                            send(&mut ws, SignalMessage::Answer { slot_id, sdp }).await;
                        }
                        SignalMessage::IceCandidate { candidate, sdp_mid, sdp_mline_index, .. } => {
                            pc.add_ice_candidate(RTCIceCandidateInit {
                                candidate, sdp_mid, sdp_mline_index, username_fragment: None,
                            }).await.unwrap();
                        }
                        signal => { let _ = report.send(Notice::Signal(signal)); }
                    }
                }
                Some(Ok(Message::Close(Some(frame)))) => {
                    let _ = report.send(Notice::Close(frame.code.into()));
                    break;
                }
                Some(Ok(_)) => {}
                _ => break,
            },
            ice = candidates.recv() => {
                let (Some(slot_id), Some(ice)) = (slot.clone(), ice) else { break };
                send(&mut ws, SignalMessage::IceCandidate {
                    slot_id, candidate: ice.candidate, sdp_mid: ice.sdp_mid,
                    sdp_mline_index: ice.sdp_mline_index,
                }).await;
            }
        }
    }
}

async fn wait_for(mut predicate: impl FnMut() -> bool, label: &str) {
    time::timeout(DEADLINE, async {
        while !predicate() {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Timed out waiting for {label}"));
}

fn has_tone(pcm: &Pcm, frequency: f32) -> bool {
    let samples = pcm.lock();
    let Some(window) = samples
        .get(samples.len().saturating_sub(9600)..)
        .filter(|window| window.len() == 9600)
    else {
        return false;
    };
    let step = std::f32::consts::TAU * frequency / 48_000.0;
    let (re, im) =
        (0..4800_i16)
            .zip(window.iter().step_by(2))
            .fold((0.0, 0.0), |(re, im), (i, sample)| {
                let (sin, cos) = (step * f32::from(i)).sin_cos();
                (re + sample * cos, im + sample * sin)
            });
    re.hypot(im) / 2400.0 > 0.08
}

fn add_call(core: &mut StudioEngine, id: InputId, url: &str) {
    core.apply(CoreCommand::AddInput {
        id: Some(id),
        title: "Guest".into(),
        short_title: None,
        category: openmix_core::InputCategory::default(),
        source: InputSourceConfig::Call(CallSourceConfig {
            server_url: url.to_owned(),
            room_id: String::new(),
            slot_id: String::new(),
            label: "Guest".into(),
            return_video: OutputRoutingSource::Program,
            return_audio: CallReturnAudio::default(),
            return_video_preset: CallVideoPreset::Low360p30,
            relay_only: false,
        }),
        insert_at: None,
        auto_assign_bus: true,
    })
    .unwrap();
}

fn start_studio(
    snapshot: StudioSnapshot,
    id: InputId,
    incoming: &Pcm,
    feedback: &Arc<Feedback>,
) -> (VideoEngine, Option<Arc<Video>>) {
    let video = FfmpegCliBackend::probe()
        .is_ok_and(|backend| {
            HwAccelProbe::new(backend)
                .probe()
                .available_encoders
                .iter()
                .any(|&(_, codec)| codec == VideoCodec::H264)
        })
        .then(|| Arc::new(Video::new()));
    let mut builder = VideoEngine::builder()
        .with_audio_bridge(Arc::new(Audio {
            id,
            incoming: incoming.clone(),
        }))
        .with_core_sender(feedback.clone());
    if let Some(video) = &video {
        builder = builder
            .with_compositor_sink(video.clone())
            .with_compositor_output_tap(video.clone());
    }
    let engine = builder
        .build(Arc::new(snapshot), OutputSinkConfig::default())
        .unwrap();
    (engine, video)
}

async fn configure_call(
    engine: &VideoEngine,
    id: InputId,
    feedback: &Feedback,
) -> CallRuntimeStatus {
    feedback.wait(id, |call| matches!(&call.state, CallConnectionState::Error(reason) if reason == "Call server API key not configured")).await;
    engine
        .dispatch(VideoCommand::UpdateCallServerConfig {
            config: CallServerConfig {
                server_url: String::new(),
                host_api_key: FIXTURE.to_owned(),
            },
        })
        .unwrap();

    feedback
        .wait(id, |call| {
            call.state == CallConnectionState::WaitingForGuest && call.join_url.is_some()
        })
        .await
}

async fn shutdown(mut engine: VideoEngine) {
    let started = Instant::now();
    time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || engine.shutdown()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_call_loopback() {
    let (url, _server) = server().await;
    let mut core = StudioEngine::new(ProductionSettings {
        width: 160,
        height: 90,
        ..ProductionSettings::default()
    });
    let id = InputId::new();
    let incoming = Pcm::default();
    let feedback = Arc::new(Feedback::default());
    let (engine, video) = start_studio(core.snapshot(), id, &incoming, &feedback);
    add_call(&mut core, id, &url);
    let mut snapshot = core.snapshot();
    snapshot.mixes[0].program = None;
    snapshot.mixes[0].preview = None;
    engine.notify_snapshot(Arc::new(snapshot.clone())).unwrap();
    let waiting = configure_call(&engine, id, &feedback).await;
    let invite = waiting.join_url.unwrap();
    let token = invite.rsplit('/').next().unwrap().to_owned();
    let mut guest = time::timeout(DEADLINE, Guest::join(&url, token))
        .await
        .unwrap();
    feedback
        .wait(id, |call| call.state == CallConnectionState::Connected)
        .await;
    let guest_tone = guest.send_tone();
    wait_for(
        || has_tone(&incoming, 440.0),
        "440 Hz guest audio on Studio ingest",
    )
    .await;
    wait_for(
        || has_tone(&guest.incoming, 1000.0),
        "1000 Hz Studio Mix-Minus on guest",
    )
    .await;
    if let Some(video) = video {
        wait_for(
            || video.received_guest_frame(),
            "640x360 H.264 return video echoed through the guest decoder",
        )
        .await;
    }
    guest.tally(TallyState::Off).await;
    snapshot.mixes[0].preview = Some(id);
    engine.notify_snapshot(Arc::new(snapshot.clone())).unwrap();
    guest.tally(TallyState::Preview).await;
    snapshot.mixes[0].preview = None;
    snapshot.mixes[0].program = Some(id);
    engine.notify_snapshot(Arc::new(snapshot.clone())).unwrap();
    guest.tally(TallyState::Program).await;

    feedback
        .wait(id, |call| {
            call.rx_bitrate_kbps.is_some_and(|rate| rate > 0)
                && call.tx_bitrate_kbps.is_some_and(|rate| rate > 0)
                && call.jitter_ms.is_some()
        })
        .await;

    let InputSourceConfig::Call(config) = &mut Arc::make_mut(&mut snapshot.inputs[0]).source else {
        unreachable!()
    };
    config.return_audio = CallReturnAudio::Bus {
        bus: AudioBusId::Master,
    };
    guest.incoming.lock().clear();
    engine.notify_snapshot(Arc::new(snapshot)).unwrap();
    wait_for(
        || has_tone(&guest.incoming, 600.0),
        "live studio audio route change",
    )
    .await;

    engine
        .dispatch(VideoCommand::RotateCallInvite { id })
        .unwrap();
    let rotated = feedback
        .wait(id, |call| {
            call.state == CallConnectionState::WaitingForGuest
                && call.join_url.as_ref().is_some_and(|link| *link != invite)
        })
        .await;
    assert_eq!(waiting.slot_id, rotated.slot_id);
    assert_eq!(guest.closed().await, 4003);
    drop(guest_tone);
    time::timeout(DEADLINE, guest.pc.close())
        .await
        .unwrap()
        .unwrap();
    shutdown(engine).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_call_reuses_explicit_slot_and_deletes_it_on_removal() {
    let (url, _server) = server().await;
    let mut core = StudioEngine::new(ProductionSettings {
        width: 160,
        height: 90,
        ..ProductionSettings::default()
    });
    let first = InputId::new();
    add_call(&mut core, first, &url);
    let feedback = Arc::new(Feedback::default());
    let engine = VideoEngine::builder()
        .with_call_server_config(CallServerConfig {
            server_url: url.clone(),
            host_api_key: FIXTURE.to_owned(),
        })
        .with_core_sender(feedback.clone())
        .build(Arc::new(core.snapshot()), OutputSinkConfig::default())
        .unwrap();
    let first_slot = feedback
        .wait(first, |call| {
            call.state == CallConnectionState::WaitingForGuest
        })
        .await;
    let room_id = first_slot.room_id.unwrap();
    let room_url = format!("{url}/api/v1/rooms/{room_id}");
    let client = reqwest::Client::new();
    let existing: serde_json::Value = client
        .post(format!("{room_url}/slots"))
        .bearer_auth(FIXTURE)
        .json(&serde_json::json!({"label": "Preallocated guest"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let slot_id = existing["slot_id"].as_str().unwrap();
    let second = InputId::new();
    add_call(&mut core, second, &url);
    let mut desired = core.snapshot();
    let input = desired
        .inputs
        .iter_mut()
        .find(|input| input.id == second)
        .unwrap();
    let InputSourceConfig::Call(config) = &mut Arc::make_mut(input).source else {
        unreachable!()
    };
    config.room_id.clone_from(&room_id);
    config.slot_id = slot_id.to_owned();
    engine.notify_snapshot(Arc::new(desired.clone())).unwrap();
    let status = feedback
        .wait(second, |call| {
            call.state == CallConnectionState::WaitingForGuest
        })
        .await;
    assert_eq!(status.room_id.as_deref(), Some(room_id.as_str()));
    assert_eq!(status.slot_id.as_deref(), Some(slot_id));
    let kept_invite = status.join_url.as_deref() == existing["join_url"].as_str();
    assert!(kept_invite, "the preallocated slot invite changed");

    desired.inputs.retain(|input| input.id != second);
    engine.notify_snapshot(Arc::new(desired)).unwrap();
    time::timeout(DEADLINE, async {
        loop {
            let current: serde_json::Value = client
                .get(&room_url)
                .bearer_auth(FIXTURE)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let slots = current["slots"].as_array().unwrap();
            if slots
                .iter()
                .all(|slot| slot["slot_id"].as_str() != Some(slot_id))
            {
                assert_eq!(slots.len(), 1);
                assert_eq!(slots[0]["slot_id"].as_str(), first_slot.slot_id.as_deref());
                break;
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    shutdown(engine).await;
}
