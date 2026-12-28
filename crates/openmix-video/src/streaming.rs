use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;
use openmix_core::{CoreCommand, ProductionSettings, StreamStatus};
use parking_lot::Mutex;

use crate::{
    CompositorOutputFrame, CoreCommandSender, EncodedPacket, EncoderGroupKey, FfmpegCliBackend,
    OutputRouter, PacketQueue, Rational, RationalTimestamp, StreamEgressProtocol,
    StreamOutputProfile, StreamStats, VideoError, VideoEvent,
    ffmpeg::kill_child,
    recording::{
        ENCODER_VIDEO_QUEUE_CAPACITY, EncodeTarget, EncoderOptions, EncoderWorker, TransportReader,
    },
};

const REDACTED: &str = "<REDACTED>";

#[must_use]
pub fn redact_media_url(raw: &str) -> String {
    let (raw, fragment) = raw
        .split_once('#')
        .map_or((raw, false), |(address, _)| (address, true));
    let (address, query) = raw
        .split_once('?')
        .map_or((raw, None), |(address, query)| (address, Some(query)));
    let mut output = if let Some((scheme, rest)) = address.split_once("://") {
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        let authority = authority.rsplit_once('@').map_or_else(
            || authority.to_owned(),
            |(_, host)| format!("{REDACTED}@{host}"),
        );
        let prefix = format!("{scheme}://{authority}");
        if scheme.eq_ignore_ascii_case("rtmp") || scheme.eq_ignore_ascii_case("rtmps") {
            if let Some((app, _)) = path.split_once('/') {
                format!("{prefix}/{app}/{REDACTED}")
            } else if !path.is_empty() {
                format!("{prefix}/{REDACTED}")
            } else {
                prefix
            }
        } else if path.is_empty() {
            prefix
        } else {
            format!("{prefix}/{path}")
        }
    } else {
        address.to_owned()
    };
    if let Some(query) = query {
        output.push('?');
        for (index, field) in query.split('&').enumerate() {
            if index > 0 {
                output.push('&');
            }
            let key = field.split_once('=').map_or(field, |(key, _)| key);
            let secret = url::form_urlencoded::parse(field.as_bytes())
                .next()
                .is_some_and(|(key, _)| {
                    let key = key.to_ascii_lowercase();
                    matches!(
                        key.as_str(),
                        "passphrase"
                            | "password"
                            | "passwd"
                            | "key"
                            | "token"
                            | "streamid"
                            | "stream_key"
                            | "auth"
                            | "signature"
                            | "sig"
                            | "access_token"
                            | "secret"
                    ) || key.ends_with("_token")
                        || key.ends_with("_key")
                        || key.starts_with("x-amz-")
                        || key.starts_with("x-goog-")
                });
            if secret {
                output.push_str(key);
                output.push('=');
                output.push_str(REDACTED);
            } else {
                output.push_str(field);
            }
        }
    }
    if fragment {
        output.push('#');
        output.push_str(REDACTED);
    }
    output
}

#[test]
fn url_redaction_covers_entire_fragment() {
    assert_eq!(
        redact_media_url("srt://host?latency=200&token=query-secret#fragment&raw-secret"),
        "srt://host?latency=200&token=<REDACTED>#<REDACTED>"
    );
    assert_eq!(
        redact_media_url("srt://host#private?field=fragment&raw-secret"),
        "srt://host#<REDACTED>"
    );
}

pub(crate) fn srt_url(
    raw: &str,
    mode: Option<&str>,
    streamid: Option<&str>,
    passphrase: Option<&str>,
    latency_ms: u32,
) -> Result<String, VideoError> {
    let error = |reason: &str| VideoError::MediaProbeFailed {
        redacted_target: redact_media_url(raw),
        reason: reason.into(),
    };
    let mut url = url::Url::parse(raw).map_err(|_| error("invalid SRT URL"))?;
    if url.scheme() != "srt" || url.host_str().is_none() || url.port().is_none() {
        return Err(error("SRT requires a host and port"));
    }
    let mut pairs: Vec<_> = url.query_pairs().into_owned().collect();
    if let Some(mode) = mode {
        pairs.retain(|(key, _)| key != "mode");
        pairs.push(("mode".into(), mode.into()));
    } else if let Some((_, mode)) = pairs.iter().find(|(key, _)| key == "mode") {
        if !matches!(mode.as_str(), "caller" | "listener" | "rendezvous") {
            return Err(error("invalid SRT mode"));
        }
    } else {
        pairs.push(("mode".into(), "caller".into()));
    }
    if !pairs.iter().any(|(key, _)| key == "latency") {
        pairs.push((
            "latency".into(),
            (latency_ms.clamp(20, 8_000) * 1_000).to_string(),
        ));
    }
    for (name, value) in [("streamid", streamid), ("passphrase", passphrase)] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            pairs.retain(|(key, _)| key != name);
            pairs.push((name.into(), value.into()));
        }
    }
    if let Some((_, phrase)) = pairs.iter().find(|(key, _)| key == "passphrase") {
        if !(10..=79).contains(&phrase.len()) {
            return Err(error("invalid SRT passphrase length"));
        }
        if !pairs.iter().any(|(key, _)| key == "pbkeylen") {
            pairs.push(("pbkeylen".into(), "16".into()));
        }
    }
    url.query_pairs_mut().clear().extend_pairs(&pairs);
    Ok(url.into())
}

impl StreamOutputProfile {
    pub(crate) fn destination(&self) -> Result<String, VideoError> {
        match self.protocol {
            StreamEgressProtocol::Rtmp | StreamEgressProtocol::Rtmps => {
                let mut base = url::Url::parse(&self.url)
                    .map_err(|_| stream_error("invalid RTMP destination"))?;
                let scheme = if self.protocol == StreamEgressProtocol::Rtmp {
                    "rtmp"
                } else {
                    "rtmps"
                };
                if base.scheme() != scheme || base.host_str().is_none() {
                    return Err(stream_error("invalid RTMP destination"));
                }
                if !self.stream_key.is_empty() {
                    base.path_segments_mut()
                        .map_err(|()| stream_error("invalid RTMP path"))?
                        .pop_if_empty()
                        .push(&self.stream_key);
                }
                Ok(base.into())
            }
            protocol => srt_url(
                &self.url,
                Some(match protocol {
                    StreamEgressProtocol::SrtCaller => "caller",
                    StreamEgressProtocol::SrtListener => "listener",
                    StreamEgressProtocol::SrtRendezvous => "rendezvous",
                    _ => unreachable!(),
                }),
                Some(&self.stream_key),
                self.srt_passphrase.as_deref(),
                self.srt_latency_ms,
            ),
        }
    }
}

fn stream_error(reason: &str) -> VideoError {
    VideoError::MediaProbeFailed {
        redacted_target: REDACTED.to_owned(),
        reason: reason.into(),
    }
}

pub(crate) fn jitter_ms(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (x ^ (x >> 27)) % 251
}

#[must_use]
pub fn reconnect_delay(attempt: u32, seed: u64) -> Duration {
    Duration::from_millis(
        (1_000u64 << attempt.saturating_sub(1).min(5)).min(30_000) + jitter_ms(seed),
    )
}

pub(crate) fn channel_index(channel: u8) -> Result<usize, VideoError> {
    if (1..=3).contains(&channel) {
        Ok(usize::from(channel - 1))
    } else {
        Err(VideoError::StreamChannelOutOfRange { channel })
    }
}

#[derive(Debug)]
struct PacketPublisher {
    key: EncoderGroupKey,
    router: Arc<Mutex<OutputRouter>>,
    captions: Option<crate::captions::ts_inject::CaptionFeed>,
}

impl TransportReader for PacketPublisher {
    fn read(&self, input: &mut dyn Read) {
        let mut parser = TsFramer::default();
        let mut packet = [0u8; 188];
        let mut publish = |reader: &mut dyn Read| {
            while reader.read_exact(&mut packet).is_ok() {
                if let Some(frame) = parser.push(&packet) {
                    self.router.lock().fan_out(&self.key, &Arc::new(frame));
                }
            }
        };
        if let Some(feed) = &self.captions {
            let mut injected =
                crate::captions::ts_inject::TsCaptionInjector::new(input, feed.clone());
            publish(&mut injected);
        } else {
            publish(input);
        }

        if let Some(frame) = parser.take() {
            self.router.lock().fan_out(&self.key, &Arc::new(frame));
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct TsFramer {
    data: Vec<u8>,
    tables: [Option<[u8; 188]>; 2],
    pmt_pid: Option<u16>,
    keyframe: bool,
    pts: i64,
    dts: i64,
    video: bool,
}

impl TsFramer {
    pub(crate) fn push(&mut self, packet: &[u8; 188]) -> Option<EncodedPacket> {
        if packet[0] != 0x47 {
            return None;
        }
        let pid = (u16::from(packet[1] & 31) << 8) | u16::from(packet[2]);
        let start = packet[1] & 0x40 != 0;
        let adaptation = packet[3] & 0x20 != 0;
        let random = adaptation && packet[4] > 0 && packet[5] & 0x40 != 0;
        let offset = if adaptation {
            5 + usize::from(packet[4])
        } else {
            4
        };
        let payload = packet
            .get(offset..)
            .filter(|_| packet[3] & 0x10 != 0)
            .unwrap_or_default();
        if pid == 0 {
            self.tables[0] = Some(*packet);
            if start
                && let Some(table) = payload
                    .first()
                    .and_then(|pointer| payload.get(1 + usize::from(*pointer)..))
            {
                self.pmt_pid = table
                    .get(10..12)
                    .map(|p| (u16::from(p[0] & 31) << 8) | u16::from(p[1]));
            }
        } else if Some(pid) == self.pmt_pid {
            self.tables[1] = Some(*packet);
        }

        let video_start = start
            && payload.starts_with(&[0, 0, 1])
            && payload.get(3).is_some_and(|id| id & 0xf0 == 0xe0);
        let finished = if video_start || self.data.len() >= 2 * 1024 * 1024 {
            self.take()
        } else {
            None
        };
        if video_start {
            self.video = true;
            self.keyframe = random;
            if let Some(pts) = payload
                .get(9..14)
                .filter(|_| payload.get(7).is_some_and(|flags| flags & 0x80 != 0))
            {
                self.pts = read_ts_pts(pts);
                self.dts = payload
                    .get(14..19)
                    .filter(|_| payload[7] & 0x40 != 0)
                    .map_or(self.pts, read_ts_pts);
            }
            if random {
                for table in self.tables.iter().flatten() {
                    self.data.extend_from_slice(table);
                }
            }
        }
        self.data.extend_from_slice(packet);
        finished
    }

    pub(crate) fn take(&mut self) -> Option<EncodedPacket> {
        if self.data.is_empty() {
            return None;
        }
        let packet = EncodedPacket {
            is_video: self.video,
            is_keyframe: self.keyframe,
            pts: RationalTimestamp {
                ticks: self.pts,
                timebase: Rational::MPEG_TS_TB,
            },
            dts: RationalTimestamp {
                ticks: self.dts,
                timebase: Rational::MPEG_TS_TB,
            },
            data: std::mem::take(&mut self.data).into(),
        };
        self.video = false;
        self.keyframe = false;
        Some(packet)
    }
}

fn read_ts_pts(b: &[u8]) -> i64 {
    (i64::from(b[0] & 0x0e) << 29)
        | (i64::from(b[1]) << 22)
        | (i64::from(b[2] & 0xfe) << 14)
        | (i64::from(b[3]) << 7)
        | i64::from(b[4] >> 1)
}

#[derive(Debug)]
struct StreamWorker {
    start_revision: u64,
    key: EncoderGroupKey,
    queue: Arc<PacketQueue>,
    stats: Arc<Mutex<StreamStats>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl StreamWorker {
    fn start(
        profile: StreamOutputProfile,
        start_revision: u64,
        key: EncoderGroupKey,
        queue: Arc<PacketQueue>,
        backend: FfmpegCliBackend,
        core: Option<Arc<dyn CoreCommandSender>>,
    ) -> Self {
        let stats = Arc::new(Mutex::new(StreamStats {
            channel: profile.channel,
            target_bitrate_kbps: profile.video.bitrate_kbps,
            ..StreamStats::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let job = StreamJob {
            start_revision,
            profile,
            queue: queue.clone(),
            backend,
            stats: stats.clone(),
            stop: stop.clone(),
            core,
        };
        let thread = thread::spawn(move || job.run());
        Self {
            start_revision,
            key,
            queue,
            stats,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for StreamWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Remuxes the encoder transport stream from stdin to the network destination.
pub(crate) fn egress_command(
    backend: &FfmpegCliBackend,
    protocol: StreamEgressProtocol,
    destination: &str,
) -> std::process::Command {
    let mut cmd = backend.ffmpeg();
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-stats_period",
        "0.15",
        "-progress",
        "pipe:1",
        // A 1080p/4K keyframe alone can exceed a small probe, so AAC would have
        // no sample rate and the header write fails. The probe ends as soon as
        // every stream is known; these bounds only cap a missing optional track.
        "-probesize",
        "2097152",
        "-analyzeduration",
        "1000000",
        "-f",
        "mpegts",
        "-i",
        "pipe:0",
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
        "-c",
        "copy",
        "-rw_timeout",
        "5000000",
        "-flush_packets",
        "1",
    ]);
    if matches!(
        protocol,
        StreamEgressProtocol::Rtmp | StreamEgressProtocol::Rtmps
    ) {
        cmd.args(["-f", "flv"]);
    } else {
        cmd.args([
            "-f",
            "mpegts",
            "-mpegts_flags",
            "+resend_headers",
            "-pcr_period",
            "20",
            "-muxdelay",
            "0",
        ]);
    }
    cmd.arg(destination);
    cmd
}

#[derive(Debug)]
struct StreamJob {
    start_revision: u64,
    profile: StreamOutputProfile,
    queue: Arc<PacketQueue>,
    backend: FfmpegCliBackend,
    stats: Arc<Mutex<StreamStats>>,
    stop: Arc<AtomicBool>,
    core: Option<Arc<dyn CoreCommandSender>>,
}

impl StreamJob {
    fn status(&self, status: StreamStatus) {
        self.stats.lock().status = status.clone();
        if let Some(core) = &self.core {
            let channel = self.profile.channel;
            let command = if self.start_revision == 0 {
                CoreCommand::ReportStreamStatus { channel, status }
            } else {
                CoreCommand::ReportStreamStatusAt {
                    channel,
                    start_revision: self.start_revision,
                    status,
                }
            };
            let _ = core.try_send_core(command);
        }
    }

    fn run(&self) {
        let destination = match self.profile.destination() {
            Ok(destination) => destination,
            Err(error) => {
                self.status(StreamStatus::Error(error.to_string()));
                return;
            }
        };
        let seed = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        )
        .unwrap_or(0);
        self.reconnect_loop(
            seed,
            || self.connect(&destination),
            |delay| {
                let until = Instant::now() + delay;
                while Instant::now() < until && !self.stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(8));
                }
            },
        );
    }

    fn reconnect_loop(
        &self,
        seed: u64,
        mut connect: impl FnMut() -> (bool, bool),
        mut wait: impl FnMut(Duration),
    ) {
        let mut attempt = 0u32;
        while !self.stop.load(Ordering::Relaxed) {
            self.status(StreamStatus::Connecting);
            let (live, auth) = connect();
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if auth {
                self.status(StreamStatus::Error(
                    "stream authentication rejected (<REDACTED>)".into(),
                ));
                return;
            }
            attempt = if live { 1 } else { attempt.saturating_add(1) };
            self.stats.lock().reconnect_count += 1;
            self.queue.reset();
            self.status(StreamStatus::Reconnecting { attempt });
            wait(reconnect_delay(
                attempt,
                seed.wrapping_add(u64::from(attempt)),
            ));
            self.queue.reset();
        }
        self.status(StreamStatus::Stopped);
    }

    /// Encoder warm-up is startup, not transport inactivity. Open the
    /// destination only once a decodable packet is queued. False when stopped.
    fn wait_for_media(&self) -> bool {
        while self.queue.is_empty() {
            if self.stop.load(Ordering::Relaxed) {
                return false;
            }
            thread::sleep(Duration::from_millis(8));
        }
        !self.stop.load(Ordering::Relaxed)
    }

    fn connect(&self, destination: &str) -> (bool, bool) {
        if !self.wait_for_media() {
            return (false, false);
        }
        let Ok(mut child) = egress_command(&self.backend, self.profile.protocol, destination)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return (false, false);
        };
        let stdin = child.stdin.take().expect("piped transport");
        let stdout = child.stdout.take().expect("piped progress");
        let stderr = child.stderr.take().expect("piped diagnostics");
        let done = AtomicBool::new(false);
        let live = AtomicBool::new(false);
        let auth = AtomicBool::new(false);
        let bytes = AtomicU64::new(0);
        let last = Mutex::new(Instant::now());
        thread::scope(|scope| {
            scope.spawn(|| self.write_packets(stdin, &done, &last));
            scope.spawn(|| {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(value) = line
                        .strip_prefix("total_size=")
                        .and_then(|value| value.parse::<u64>().ok())
                    {
                        bytes.store(value, Ordering::Relaxed);
                    }
                    if line
                        .strip_prefix("frame=")
                        .and_then(|value| value.trim().parse::<u64>().ok())
                        .is_some_and(|frame| frame > 0)
                        && !live.swap(true, Ordering::Relaxed)
                    {
                        self.status(StreamStatus::Live);
                    }
                }
            });
            scope.spawn(|| {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if line.contains("401 Unauthorized")
                        || line.contains("403 Forbidden")
                        || line.contains("Authentication failed")
                    {
                        auth.store(true, Ordering::Relaxed);
                    }
                }
            });
            let start = Instant::now();
            while !done.load(Ordering::Relaxed)
                && !self.stop.load(Ordering::Relaxed)
                && last.lock().elapsed() < Duration::from_secs(5)
                && matches!(child.try_wait(), Ok(None))
            {
                if live.load(Ordering::Relaxed) {
                    let mut stats = self.stats.lock();
                    stats.uptime_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(0);
                    stats.bytes_sent = bytes.load(Ordering::Relaxed);
                    stats.measured_bitrate_kbps =
                        u32::try_from(stats.bytes_sent.saturating_mul(8) / stats.uptime_ms.max(1))
                            .unwrap_or(u32::MAX);
                }
                thread::sleep(Duration::from_millis(8));
            }
            done.store(true, Ordering::Relaxed);
            kill_child(&mut child);
        });
        (live.load(Ordering::Relaxed), auth.load(Ordering::Relaxed))
    }

    fn write_packets(&self, mut pipe: impl Write, done: &AtomicBool, last: &Mutex<Instant>) {
        while !done.load(Ordering::Relaxed) && !self.stop.load(Ordering::Relaxed) {
            if let Some(packet) = self.queue.pop() {
                if pipe.write_all(&packet.data).is_err() {
                    break;
                }
                *last.lock() = Instant::now();
            } else {
                thread::sleep(Duration::from_millis(4));
            }
        }
        done.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct StreamGroup {
    encoder: EncoderWorker,
    reset: bool,
    audio_at: u64,
}

#[derive(Debug)]
pub struct StreamSinkManager {
    backend: FfmpegCliBackend,
    production: ProductionSettings,
    core: Option<Arc<dyn CoreCommandSender>>,
    events: Option<Sender<VideoEvent>>,
    router: Arc<Mutex<OutputRouter>>,
    groups: HashMap<EncoderGroupKey, StreamGroup>,
    channels: [Option<StreamWorker>; 3],
    caption_config: Option<crate::captions::ts_inject::CaptionFeedConfig>,
    caption_feeds: Vec<(EncoderGroupKey, crate::captions::ts_inject::CaptionFeed)>,
    retired_packets: u64,
}

impl StreamSinkManager {
    #[must_use]
    pub fn new(
        backend: FfmpegCliBackend,
        production: ProductionSettings,
        core: Option<Arc<dyn CoreCommandSender>>,
        events: Option<Sender<VideoEvent>>,
    ) -> Self {
        Self {
            backend,
            production,
            core,
            events,
            router: Arc::new(Mutex::new(OutputRouter::default())),
            groups: HashMap::new(),
            channels: [None, None, None],
            caption_config: None,
            caption_feeds: Vec::new(),
            retired_packets: 0,
        }
    }

    pub(crate) fn set_caption_config(
        &mut self,
        config: Option<crate::captions::ts_inject::CaptionFeedConfig>,
    ) {
        if let Some(next) = config.filter(|_| self.caption_config != config) {
            for (_, feed) in &self.caption_feeds {
                feed.lock().configure(next);
            }
        }
        self.caption_config = config;
    }

    fn retire_feed(&mut self, key: &EncoderGroupKey) {
        if let Some(index) = self.caption_feeds.iter().position(|(old, _)| old == key) {
            let (_, feed) = self.caption_feeds.swap_remove(index);
            self.retired_packets = self
                .retired_packets
                .saturating_add(feed.lock().take_packets());
        }
    }

    pub(crate) fn caption_packets(&mut self) -> u64 {
        std::mem::take(&mut self.retired_packets).saturating_add(
            self.caption_feeds
                .iter()
                .map(|(_, feed)| feed.lock().take_packets())
                .sum(),
        )
    }
    pub(crate) fn push_caption_cue(&mut self, text: &str) {
        for (_, feed) in &self.caption_feeds {
            feed.lock().push_cue(text);
        }
    }

    pub(crate) fn clear_caption_cues(&mut self) {
        for (_, feed) in &self.caption_feeds {
            feed.lock().clear();
        }
    }

    pub fn start(&mut self, profile: StreamOutputProfile) -> Result<(), VideoError> {
        self.start_at(profile, 0)
    }

    pub(crate) fn start_revision(&self, channel: u8) -> Option<u64> {
        self.channels[channel_index(channel).ok()?]
            .as_ref()
            .map(|worker| worker.start_revision)
    }

    pub(crate) fn start_at(
        &mut self,
        profile: StreamOutputProfile,
        start_revision: u64,
    ) -> Result<(), VideoError> {
        let index = channel_index(profile.channel)?;
        profile.destination()?;
        if self.channels[index].is_some() {
            return Ok(());
        }
        let key = EncoderGroupKey::from(&profile);
        let queue = Arc::new(PacketQueue::new(120, true));
        self.router
            .lock()
            .attach(key.clone(), u64::from(profile.channel), queue.clone());
        self.channels[index] = Some(StreamWorker::start(
            profile,
            start_revision,
            key.clone(),
            queue,
            self.backend.clone(),
            self.core.clone(),
        ));
        if !self.groups.contains_key(&key) {
            let encoder = self.make_encoder(&key);
            self.groups.insert(
                key,
                StreamGroup {
                    encoder,
                    reset: false,
                    audio_at: 0,
                },
            );
        }
        Ok(())
    }

    fn make_encoder(&mut self, key: &EncoderGroupKey) -> EncoderWorker {
        let options = EncoderOptions {
            video: key.video.clone(),
            fps: self.production.frame_rate,
            audio_tracks: 1,
            audio_titles: Vec::new(),
            audio_codec: key.audio_codec,
            audio_bitrate: key.audio_bitrate_kbps,
            events: self.events.clone(),
        };
        self.retire_feed(key);
        let captions = self
            .caption_config
            .filter(|_| {
                matches!(
                    key.video.codec,
                    crate::VideoCodec::H264 | crate::VideoCodec::Hevc
                )
            })
            .map(crate::captions::ts_inject::CaptionFeedConfig::feed);
        if let Some(feed) = &captions {
            self.caption_feeds.push((key.clone(), feed.clone()));
        }
        let publisher = PacketPublisher {
            key: key.clone(),
            router: self.router.clone(),
            captions,
        };
        EncoderWorker::start(
            self.backend.clone(),
            options,
            EncodeTarget::Transport(Arc::new(publisher)),
            ENCODER_VIDEO_QUEUE_CAPACITY,
        )
    }

    pub fn stop(&mut self, channel: u8) -> Result<(), VideoError> {
        let index = channel_index(channel)?;
        let Some(worker) = self.channels[index].take() else {
            return Ok(());
        };
        self.router.lock().detach(&worker.key, u64::from(channel));
        if !self
            .channels
            .iter()
            .flatten()
            .any(|other| other.key == worker.key)
            && let Some(mut group) = self.groups.remove(&worker.key)
        {
            group.encoder.abort();
            drop(group);
            self.retire_feed(&worker.key);
        }
        Ok(())
    }

    #[must_use]
    pub fn is_active(&self, channel: u8) -> bool {
        channel_index(channel).is_ok_and(|index| self.channels[index].is_some())
    }

    #[must_use]
    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    pub fn force_keyframe(&mut self, channel: Option<u8>) -> Result<(), VideoError> {
        if let Some(channel) = channel {
            if let Some(worker) = &self.channels[channel_index(channel)?]
                && let Some(group) = self.groups.get_mut(&worker.key)
            {
                group.reset = true;
            }
        } else {
            for group in self.groups.values_mut() {
                group.reset = true;
            }
        }
        Ok(())
    }

    pub fn push(
        &mut self,
        key: &EncoderGroupKey,
        frame: CompositorOutputFrame,
        samples: &[f32],
    ) -> Result<(), VideoError> {
        if self
            .groups
            .get(key)
            .is_some_and(|group| group.reset || group.encoder.finished())
        {
            let mut old = self.groups.remove(key).expect("group exists");
            old.encoder.abort();
            drop(old);
            let encoder = self.make_encoder(key);
            self.groups.insert(
                key.clone(),
                StreamGroup {
                    encoder,
                    reset: false,
                    audio_at: 0,
                },
            );
        }
        let Some(group) = self.groups.get_mut(key) else {
            return Ok(());
        };
        if !group.encoder.push(frame)? {
            return Ok(());
        }
        let synth;
        let samples = if samples.is_empty() {
            let rate = self.production.frame_rate;
            let count = u64::from(rate.den) * 48_000 / u64::from(rate.num.max(1));
            synth = vec![0.0; usize::try_from(count.min(48_000)).unwrap_or(0) * 2];
            &synth
        } else {
            samples
        };
        group.encoder.push_audio(0, samples, group.audio_at)?;
        group.audio_at += (samples.len() / 2) as u64;
        Ok(())
    }

    pub fn group_keys(&self) -> impl Iterator<Item = &EncoderGroupKey> {
        self.groups.keys()
    }

    #[must_use]
    pub fn stats(&self) -> [StreamStats; 3] {
        [1, 2, 3].map(|channel| {
            let Some(worker) = &self.channels[usize::from(channel - 1)] else {
                return StreamStats {
                    channel,
                    ..StreamStats::default()
                };
            };
            let mut stats = worker.stats.lock().clone();
            stats.frames_dropped_network = worker.queue.dropped_video();
            if let Some(encoder) = self.groups.get(&worker.key).map(|group| &group.encoder) {
                stats.frames_encoded = encoder.encoded.load(Ordering::Relaxed);
                stats.active_encoder = *encoder.active.lock();
                stats.frames_dropped_encode = encoder.dropped;
            }
            stats
        })
    }

    pub(crate) fn begin_stop(&mut self) {
        for worker in self.channels.iter().flatten() {
            worker.stop.store(true, Ordering::Relaxed);
        }
        for group in self.groups.values_mut() {
            group.encoder.abort();
        }
    }
}

impl Drop for StreamSinkManager {
    fn drop(&mut self) {
        self.begin_stop();
    }
}

#[cfg(test)]
pub(crate) fn simulate_reconnect(profile: StreamOutputProfile, core: Arc<dyn CoreCommandSender>) {
    let job = StreamJob {
        start_revision: 0,
        profile,
        queue: Arc::new(PacketQueue::new(120, true)),
        backend: FfmpegCliBackend::new(crate::FfmpegPaths::default()),
        stats: Arc::new(Mutex::new(StreamStats::default())),
        stop: Arc::new(AtomicBool::new(false)),
        core: Some(core),
    };
    let mut calls = 0;
    job.reconnect_loop(
        42,
        || {
            calls += 1;
            job.status(StreamStatus::Live);
            if calls == 2 {
                job.stop.store(true, Ordering::Relaxed);
            }
            (true, false)
        },
        |duration| assert!((1_000..=1_250).contains(&duration.as_millis())),
    );
}
