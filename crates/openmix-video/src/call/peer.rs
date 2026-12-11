//! Studio-side WebRTC negotiation, media tasks and transport statistics.
#![forbid(unsafe_code)]

use std::{sync::Arc, time::Duration};

use openmix_core::{CallReturnAudio, CallRuntimeStatus, CallSourceConfig, InputId};
use parking_lot::Mutex;
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{Instant, timeout},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use webrtc::{
    Error,
    api::{
        APIBuilder,
        interceptor_registry::register_default_interceptors,
        media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine},
    },
    ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer},
    interceptor::registry::Registry,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
    rtcp::payload_feedbacks::{
        full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
    },
    rtp::header::Header,
    rtp_transceiver::{
        RTCPFeedback, RTCRtpTransceiverInit,
        rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType},
        rtp_sender::RTCRtpSender,
        rtp_transceiver_direction::RTCRtpTransceiverDirection,
    },
    stats::StatsReportType,
    track::track_local::track_local_static_sample::TrackLocalStaticSample,
};

use super::{
    MediaContext,
    decode::GuestDecoder,
    opus,
    return_video::{self, ReturnKey},
    source::GuestVideo,
};

pub(super) const NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) struct Event {
    pub(super) id: InputId,
    pub(super) generation: u64,
    pub(super) kind: EventKind,
}

pub(super) enum EventKind {
    Candidate(RTCIceCandidateInit),
    State(RTCPeerConnectionState),
}

struct Events {
    id: InputId,
    generation: u64,
    send: mpsc::Sender<Event>,
}

impl Events {
    async fn emit(&self, kind: EventKind) {
        let _ = self
            .send
            .send(Event {
                id: self.id,
                generation: self.generation,
                kind,
            })
            .await;
    }
}

pub(super) struct Peer {
    pc: Arc<RTCPeerConnection>,
    stop: CancellationToken,
    tasks: TaskTracker,
    runtime_tasks: TaskTracker,
    closed: bool,
    audio: watch::Sender<CallReturnAudio>,
    video: watch::Sender<ReturnKey>,
    pending_ice: Vec<RTCIceCandidateInit>,
    pub(super) generation: u64,
    pub(super) created: Instant,
    pub(super) frames: Arc<GuestVideo>,
    audio_timing: Arc<Mutex<PacketTiming>>,
    video_timing: Arc<Mutex<PacketTiming>>,
    previous_bytes: Option<(Instant, u64, u64)>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.cancel();
        if !self.closed {
            let pc = self.pc.clone();
            let tasks = self.tasks.clone();
            self.runtime_tasks.spawn(async move {
                close_connection(&pc, &tasks).await;
            });
        }
    }
}

impl Peer {
    pub(super) async fn open(
        id: InputId,
        generation: u64,
        config: &CallSourceConfig,
        ice_servers: Vec<RTCIceServer>,
        events: mpsc::Sender<Event>,
        media: &MediaContext,
    ) -> Result<(Self, String), Error> {
        let mut engine = MediaEngine::default();
        let audio_codec = codec(RTPCodecType::Audio);
        let video_codec = codec(RTPCodecType::Video);
        let baseline_video = RTCRtpCodecCapability {
            sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f"
                .into(),
            ..video_codec.clone()
        };
        for (kind, codec, payload_type) in [
            (RTPCodecType::Audio, &audio_codec, 111),
            (RTPCodecType::Video, &video_codec, 102),
            (RTPCodecType::Video, &baseline_video, 104),
        ] {
            engine.register_codec(
                RTCRtpCodecParameters {
                    capability: codec.clone(),
                    payload_type,
                    ..Default::default()
                },
                kind,
            )?;
        }
        let registry = register_default_interceptors(Registry::new(), &mut engine)?;
        let api = APIBuilder::new()
            .with_media_engine(engine)
            .with_interceptor_registry(registry)
            .build();
        let pc = Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers,
                ice_transport_policy: if config.relay_only {
                    RTCIceTransportPolicy::Relay
                } else {
                    RTCIceTransportPolicy::All
                },
                ..RTCConfiguration::default()
            })
            .await?,
        );
        let (audio, audio_route) = watch::channel(config.return_audio);
        let (video, video_route) =
            watch::channel((config.return_video, config.return_video_preset));
        let peer = Self {
            pc,
            audio,
            video,
            generation,
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
            runtime_tasks: media.tasks.clone(),
            closed: false,
            pending_ice: Vec::new(),
            created: Instant::now(),
            frames: Arc::default(),
            audio_timing: Arc::default(),
            video_timing: Arc::default(),
            previous_bytes: None,
        };
        let result = peer
            .setup(
                Events {
                    id,
                    generation,
                    send: events,
                },
                media,
                audio_codec,
                video_codec,
                audio_route,
                video_route,
            )
            .await;
        match result {
            Ok(offer) => Ok((peer, offer)),
            Err(error) => {
                peer.close().await;
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn setup(
        &self,
        events: Events,
        media: &MediaContext,
        audio_codec: RTCRtpCodecCapability,
        video_codec: RTCRtpCodecCapability,
        audio_route: watch::Receiver<CallReturnAudio>,
        video_route: watch::Receiver<ReturnKey>,
    ) -> Result<String, Error> {
        let id = events.id;
        let events = Arc::new(events);
        let ice_events = events.clone();
        let stop = self.stop.clone();
        self.pc.on_ice_candidate(Box::new(move |candidate| {
            let events = ice_events.clone();
            let stop = stop.clone();
            Box::pin(async move {
                if let Some(candidate) = candidate
                    && let Ok(candidate) = candidate.to_json()
                {
                    tokio::select! {
                        () = stop.cancelled() => {}
                        () = events.emit(EventKind::Candidate(candidate)) => {}
                    }
                }
            })
        }));
        let (connected, ready) = watch::channel(false);
        let stop = self.stop.clone();
        self.pc
            .on_peer_connection_state_change(Box::new(move |state| {
                if state == RTCPeerConnectionState::Connected {
                    connected.send_replace(true);
                }
                let events = events.clone();
                let stop = stop.clone();
                Box::pin(async move {
                    tokio::select! {
                        () = stop.cancelled() => {}
                        () = events.emit(EventKind::State(state)) => {}
                    }
                })
            }));
        self.receive_tracks(id, media);
        let (audio, audio_rtcp) = self.add_track(audio_codec, "audio").await?;
        let (video, video_rtcp) = self.add_track(video_codec, "video").await?;
        let feedback = Arc::new(Notify::new());
        self.tasks
            .spawn(cancel(self.stop.clone(), read_rtcp(audio_rtcp, None)));
        self.tasks.spawn(cancel(
            self.stop.clone(),
            read_rtcp(video_rtcp, Some(feedback.clone())),
        ));
        self.tasks.spawn(cancel(
            self.stop.clone(),
            when_connected(
                ready.clone(),
                opus::send(audio, media.audio.clone(), id, audio_route),
            ),
        ));
        self.tasks.spawn(cancel(
            self.stop.clone(),
            when_connected(
                ready,
                return_video::send(
                    video,
                    video_route,
                    media.encoders.clone(),
                    media.ffmpeg.clone(),
                    media.tasks.clone(),
                    feedback,
                ),
            ),
        ));
        let offer = self.pc.create_offer(None).await?;
        let sdp = offer.sdp.clone();
        self.pc.set_local_description(offer).await?;
        Ok(sdp)
    }

    fn receive_tracks(&self, id: InputId, media: &MediaContext) {
        let media = media.clone();
        let stop = self.stop.clone();
        let frames = self.frames.clone();
        let tasks = self.tasks.clone();
        let audio_timing = self.audio_timing.clone();
        let video_timing = self.video_timing.clone();
        let connection = Arc::downgrade(&self.pc);
        self.pc.on_track(Box::new(move |track, _, _| {
            match track.kind() {
                RTPCodecType::Audio => {
                    if let Some(audio) = media.audio.clone() {
                        let timing = audio_timing.clone();
                        tasks.spawn(cancel(stop.clone(), async move {
                            opus::receive(&track, audio.as_ref(), id, &timing).await;
                        }));
                    }
                }
                RTPCodecType::Video => {
                    tasks.spawn(
                        GuestDecoder {
                            id,
                            ffmpeg: media.ffmpeg.clone(),
                            pool: media.pool.clone(),
                            video: frames.clone(),
                            timing: video_timing.clone(),
                            connection: connection.clone(),
                        }
                        .receive(track, stop.clone()),
                    );
                }
                RTPCodecType::Unspecified => {}
            }
            Box::pin(async {})
        }));
    }

    async fn add_track(
        &self,
        codec: RTCRtpCodecCapability,
        name: &str,
    ) -> Result<(Arc<TrackLocalStaticSample>, Arc<RTCRtpSender>), Error> {
        let track = Arc::new(TrackLocalStaticSample::new(
            codec,
            name.into(),
            "openmix-return".into(),
        ));
        let transceiver = self
            .pc
            .add_transceiver_from_track(
                track.clone(),
                Some(RTCRtpTransceiverInit {
                    direction: RTCRtpTransceiverDirection::Sendrecv,
                    send_encodings: Vec::new(),
                }),
            )
            .await?;
        Ok((track, transceiver.sender().await))
    }

    pub(super) fn update(&self, config: &CallSourceConfig) {
        self.audio
            .send_if_modified(|value| replace_changed(value, config.return_audio));
        self.video.send_if_modified(|value| {
            replace_changed(value, (config.return_video, config.return_video_preset))
        });
    }

    pub(super) async fn answer(&mut self, sdp: String) -> Result<(), Error> {
        self.pc
            .set_remote_description(RTCSessionDescription::answer(sdp)?)
            .await?;
        for candidate in self.pending_ice.drain(..) {
            let _ = self.pc.add_ice_candidate(candidate).await;
        }
        Ok(())
    }

    pub(super) async fn candidate(&mut self, candidate: RTCIceCandidateInit) {
        if self.pc.remote_description().await.is_some() {
            let _ = self.pc.add_ice_candidate(candidate).await;
        } else if self.pending_ice.len() < 128 {
            self.pending_ice.push(candidate);
        }
    }

    pub(super) async fn close(mut self) {
        self.stop.cancel();
        close_connection(&self.pc, &self.tasks).await;
        self.closed = true;
    }

    #[allow(clippy::cast_possible_truncation)] // W3C stats are f64; core telemetry uses f32.
    pub(super) async fn stats(&mut self, call: &mut CallRuntimeStatus) {
        let stats = self.pc.get_stats().await;
        let (mut rx, mut tx) = (0_u64, 0_u64);
        let mut ice_rtt = None;
        let (mut rtt, mut loss) = (None, None);
        for report in stats.reports.values() {
            match report {
                StatsReportType::InboundRTP(stats) => rx += stats.bytes_received,
                StatsReportType::OutboundRTP(stats) => tx += stats.bytes_sent,
                StatsReportType::RemoteInboundRTP(stats) => {
                    if let Some(seconds) = stats
                        .round_trip_time
                        .filter(|value| value.is_finite() && *value > 0.0)
                    {
                        rtt = Some(seconds as f32 * 1_000.0);
                    }
                    if stats.fraction_lost.is_finite() {
                        let percent = (stats.fraction_lost as f32 * 100.0).clamp(0.0, 100.0);
                        loss = Some(loss.map_or(percent, |last: f32| last.max(percent)));
                    }
                }
                StatsReportType::CandidatePair(stats)
                    if stats.nominated && stats.current_round_trip_time > 0.0 =>
                {
                    ice_rtt = Some(stats.current_round_trip_time as f32 * 1_000.0);
                }
                _ => {}
            }
        }
        call.rtt_ms = rtt.or(ice_rtt);
        let audio = self.audio_timing.lock();
        let video = self.video_timing.lock();
        call.jitter_ms = audio.jitter_ms().or_else(|| video.jitter_ms());
        call.packet_loss_pct = [loss, audio.loss_pct(), video.loss_pct()]
            .into_iter()
            .flatten()
            .reduce(f32::max);
        let now = Instant::now();
        if let Some((previous, rx_prev, tx_prev)) = self.previous_bytes.replace((now, rx, tx)) {
            let millis = now.duration_since(previous).as_millis().max(1);
            let bitrate =
                |bytes: u64| u32::try_from(u128::from(bytes) * 8 / millis).unwrap_or(u32::MAX);
            call.rx_bitrate_kbps = Some(bitrate(rx.saturating_sub(rx_prev)));
            call.tx_bitrate_kbps = Some(bitrate(tx.saturating_sub(tx_prev)));
        }
    }
}

async fn close_connection(pc: &RTCPeerConnection, tasks: &TaskTracker) {
    let _ = timeout(Duration::from_secs(1), pc.close()).await;
    tasks.close();
    let _ = timeout(Duration::from_secs(1), tasks.wait()).await;
}

fn replace_changed<T: PartialEq>(value: &mut T, next: T) -> bool {
    if *value == next {
        return false;
    }
    *value = next;
    true
}

async fn when_connected(mut ready: watch::Receiver<bool>, run: impl Future<Output = ()>) {
    if ready.wait_for(|connected| *connected).await.is_ok() {
        run.await;
    }
}

async fn cancel(stop: CancellationToken, run: impl Future<Output = ()>) {
    tokio::select! {
        biased;
        () = stop.cancelled() => {}
        () = run => {}
    }
}

async fn read_rtcp(sender: Arc<RTCRtpSender>, feedback: Option<Arc<Notify>>) {
    while let Ok((packets, _)) = sender.read_rtcp().await {
        if let Some(feedback) = &feedback
            && packets.iter().any(|packet| {
                packet.as_any().is::<PictureLossIndication>()
                    || packet.as_any().is::<FullIntraRequest>()
            })
        {
            feedback.notify_one();
        }
    }
}

fn codec(kind: RTPCodecType) -> RTCRtpCodecCapability {
    if kind == RTPCodecType::Audio {
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.into(),
            clock_rate: 48_000,
            channels: 2,
            sdp_fmtp_line: opus::fmtp().into(),
            ..Default::default()
        }
    } else {
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.into(),
            clock_rate: 90_000,
            sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                .into(),
            rtcp_feedback: vec![
                RTCPFeedback {
                    typ: "nack".into(),
                    parameter: "pli".into(),
                },
                RTCPFeedback {
                    typ: "ccm".into(),
                    parameter: "fir".into(),
                },
            ],
            ..Default::default()
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct PacketTiming {
    previous: Option<(Instant, u32, u16)>,
    jitter: f64,
    received: u32,
    lost: u32,
}

impl PacketTiming {
    pub(super) fn add(&mut self, header: &Header, clock_hz: f64) {
        let now = Instant::now();
        if let Some((arrival, timestamp, sequence)) = self.previous {
            let advance = header.sequence_number.wrapping_sub(sequence);
            if advance == 0 || advance > u16::MAX / 2 {
                return;
            }
            self.lost = self.lost.saturating_add(u32::from(advance - 1));
            let elapsed = now.duration_since(arrival).as_secs_f64() * 1_000.0;
            let ticks = i32::from_ne_bytes(header.timestamp.wrapping_sub(timestamp).to_ne_bytes());
            let sent = f64::from(ticks) * 1_000.0 / clock_hz;
            self.jitter += ((elapsed - sent).abs() - self.jitter) / 16.0;
        }
        self.previous = Some((now, header.timestamp, header.sequence_number));
        self.received = self.received.saturating_add(1);
    }

    #[allow(clippy::cast_possible_truncation)]
    fn jitter_ms(&self) -> Option<f32> {
        (self.received > 1).then_some(self.jitter as f32)
    }

    #[allow(clippy::cast_possible_truncation)]
    fn loss_pct(&self) -> Option<f32> {
        (self.received > 1).then(|| {
            let lost = f64::from(self.lost);
            (100.0 * lost / (f64::from(self.received) + lost)) as f32
        })
    }
}
