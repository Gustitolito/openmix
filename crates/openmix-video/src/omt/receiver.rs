//! OMT receiver: one worker thread that connects, decodes and reconnects with bounded
//! exponential backoff. Polling only swaps buffers under a short lock and never waits on I/O.

use super::{
    discovery::OmtUrl,
    wire::{self, AudioHeader, Frame, Metadata, VideoHeader},
};
use openmix_core::SourceHealth;
use parking_lot::{Condvar, Mutex};
use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const MIN_BACKOFF: Duration = Duration::from_millis(200);
pub const MAX_BACKOFF: Duration = Duration::from_millis(5000);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const TALLY_WRITE_TIMEOUT: Duration = Duration::from_millis(200);
/// How often a blocked read wakes up to check for shutdown and the frame deadline.
const READ_POLL: Duration = Duration::from_millis(500);
/// No complete chunk for this long drops the connection (`timeout_ms` overrides it).
pub const DEFAULT_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// Two seconds of 48 kHz stereo.
const MAX_QUEUED_SAMPLES: usize = 48_000 * 2 * 2;

/// Receiver counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OmtReceiverStats {
    pub connects: u64,
    pub video_frames: u64,
    pub video_dropped: u64,
    pub audio_frames: u64,
    pub silent_audio_frames: u64,
    pub audio_unsupported: u64,
    pub metadata_rejected: u64,
    pub protocol_errors: u64,
}

#[derive(Debug)]
struct State {
    health: SourceHealth,
    video: Option<(VideoHeader, Vec<u8>)>,
    spare: Vec<u8>,
    audio: VecDeque<f32>,
    last_audio: Option<AudioHeader>,
    metadata: Metadata,
    stats: OmtReceiverStats,
}

#[derive(Debug)]
struct Shared {
    stop: AtomicBool,
    state: Mutex<State>,
    wake: Condvar,
    stream: Mutex<Option<TcpStream>>,
    tally: AtomicU8,
}

impl Shared {
    fn set_health(&self, health: SourceHealth) {
        self.state.lock().health = health;
    }

    fn send_tally(&self) {
        let bits = self.tally.load(Ordering::Relaxed);
        let mut chunk = Vec::with_capacity(64);
        let xml = wire::tally_xml(bits & 1 != 0, bits & 2 != 0);
        if wire::encode_metadata(&mut chunk, &xml).is_err() {
            return;
        }
        if let Some(stream) = self.stream.lock().as_mut()
            && stream.write_all(&chunk).is_err()
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// Sleeps for `delay` unless shutdown starts first.
    fn pause(&self, delay: Duration) {
        let mut state = self.state.lock();
        if !self.stop.load(Ordering::Relaxed) {
            self.wake.wait_for(&mut state, delay);
        }
    }
}

/// A live OMT subscription. Dropping it closes the socket and joins the worker.
#[derive(Debug)]
pub struct OmtReceiver {
    url: OmtUrl,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl OmtReceiver {
    /// Starts connecting in the background. Health stays `Connecting` until the sender accepts.
    pub fn connect(url: OmtUrl) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            state: Mutex::new(State {
                health: SourceHealth::Connecting,
                video: None,
                spare: Vec::new(),
                audio: VecDeque::new(),
                last_audio: None,
                metadata: Metadata::default(),
                stats: OmtReceiverStats::default(),
            }),
            wake: Condvar::new(),
            stream: Mutex::new(None),
            tally: AtomicU8::new(0),
        });
        let worker = {
            let (shared, url) = (shared.clone(), url.clone());
            thread::Builder::new()
                .name("openmix-omt-recv".into())
                .spawn(move || run(&shared, &url))?
        };
        Ok(Self {
            url,
            shared,
            worker: Some(worker),
        })
    }

    #[must_use]
    pub const fn url(&self) -> &OmtUrl {
        &self.url
    }

    #[must_use]
    pub fn health(&self) -> SourceHealth {
        self.shared.state.lock().health.clone()
    }

    #[must_use]
    pub fn stats(&self) -> OmtReceiverStats {
        self.shared.state.lock().stats
    }

    /// Latest `<OMTGroup>` / `<OMTWeb>` metadata from the sender.
    #[must_use]
    pub fn metadata(&self) -> Metadata {
        self.shared.state.lock().metadata.clone()
    }

    /// Format of the most recent audio chunk.
    #[must_use]
    pub fn last_audio(&self) -> Option<AudioHeader> {
        self.shared.state.lock().last_audio
    }

    /// Swaps the newest unread frame into `staging`. The previous `staging` buffer is recycled
    /// by the worker, so steady-state reception does not allocate.
    pub fn take_video(&self, staging: &mut Vec<u8>) -> Option<VideoHeader> {
        let mut state = self.shared.state.lock();
        let (header, mut pixels) = state.video.take()?;
        std::mem::swap(staging, &mut pixels);
        state.spare = pixels;
        Some(header)
    }

    /// Moves queued 48 kHz stereo samples into `out`.
    pub fn drain_audio(&self, out: &mut Vec<f32>) {
        out.clear();
        out.extend(self.shared.state.lock().audio.drain(..));
    }

    /// Sends `<OMTTally>` to the sender now and again after every reconnect.
    pub fn set_tally(&self, program: bool, preview: bool) {
        let bits = u8::from(program) | (u8::from(preview) << 1);
        if self.shared.tally.swap(bits, Ordering::Relaxed) != bits {
            self.shared.send_tally();
        }
    }
}

impl Drop for OmtReceiver {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(stream) = self.shared.stream.lock().as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        {
            let _state = self.shared.state.lock();
            self.shared.wake.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Reads with a bounded poll interval. A timed-out read is retried in place, so a partially
/// received header or payload is never lost, until shutdown starts or no chunk has completed
/// within `timeout` (an idle peer, a stalled header, a half-sent payload or a peer trickling
/// bytes). The deadline is checked before every read, and each read is clamped to what is left
/// of it, so steady partial reads cannot extend it.
struct DeadlineReader<'a> {
    stream: TcpStream,
    stop: &'a AtomicBool,
    last_frame_at: Instant,
    timeout: Duration,
    /// The socket read timeout currently installed, to skip redundant syscalls.
    polling: Duration,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            let remaining = self.timeout.saturating_sub(self.last_frame_at.elapsed());
            if remaining.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            let poll = remaining.min(READ_POLL);
            if poll != self.polling {
                let _ = self.stream.set_read_timeout(Some(poll));
                self.polling = poll;
            }
            match self.stream.read(buf) {
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) => {}
                other => return other,
            }
        }
    }
}

fn resolve(url: &OmtUrl) -> Option<SocketAddr> {
    (url.host.as_str(), url.port).to_socket_addrs().ok()?.next()
}

fn run(shared: &Shared, url: &OmtUrl) {
    let min = url
        .reconnect_ms
        .map_or(MIN_BACKOFF, |ms| Duration::from_millis(u64::from(ms)))
        .min(MAX_BACKOFF);
    let timeout = url.timeout_ms.map_or(DEFAULT_FRAME_TIMEOUT, |ms| {
        Duration::from_millis(u64::from(ms))
    });
    let mut backoff = min;
    let mut buffers = wire::Buffers::default();
    while !shared.stop.load(Ordering::Relaxed) {
        let stream =
            resolve(url).and_then(|addr| TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok());
        if let Some(stream) = stream {
            let received = session(shared, stream, timeout, &mut buffers);
            // A bare TCP accept proves nothing: only a valid chunk restarts the backoff.
            if received {
                backoff = min;
            }
            if shared.stop.load(Ordering::Relaxed) {
                break;
            }
            shared.set_health(SourceHealth::Disconnected);
        }
        shared.pause(backoff);
        backoff = (backoff * 2).min(MAX_BACKOFF);
        if !shared.stop.load(Ordering::Relaxed) {
            shared.set_health(SourceHealth::Connecting);
        }
    }
}

/// Runs one connection. Returns whether at least one valid chunk arrived.
fn session(
    shared: &Shared,
    stream: TcpStream,
    timeout: Duration,
    buffers: &mut wire::Buffers,
) -> bool {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(TALLY_WRITE_TIMEOUT));
    let _ = stream.set_read_timeout(Some(READ_POLL.min(timeout)));
    let Ok(writer) = stream.try_clone() else {
        return false;
    };
    *shared.stream.lock() = Some(writer);
    // Shutdown may have raced with connect; it cannot see this socket before the store.
    if shared.stop.load(Ordering::Relaxed) {
        let _ = stream.shutdown(Shutdown::Both);
    }
    {
        let mut state = shared.state.lock();
        state.health = SourceHealth::Ready;
        state.stats.connects += 1;
    }
    if shared.tally.load(Ordering::Relaxed) != 0 {
        shared.send_tally();
    }
    let mut received = false;
    let mut reader = DeadlineReader {
        stream,
        stop: &shared.stop,
        last_frame_at: Instant::now(),
        timeout,
        polling: READ_POLL.min(timeout),
    };
    while !shared.stop.load(Ordering::Relaxed) {
        let frame = wire::read_frame(&mut reader, buffers);
        // Only a fully parsed and validated chunk counts as progress. Metadata is validated
        // below, so malformed XML neither restarts the backoff nor extends the deadline.
        if frame.is_ok() && !matches!(frame, Ok(Frame::Metadata(_))) {
            received = true;
            reader.last_frame_at = Instant::now();
        }
        match frame {
            Ok(Frame::Video(header)) => {
                let mut state = shared.state.lock();
                let pixels = std::mem::take(&mut buffers.video);
                state.stats.video_frames += 1;
                buffers.video = match state.video.replace((header, pixels)) {
                    Some((_, unread)) => {
                        state.stats.video_dropped += 1;
                        unread
                    }
                    None => std::mem::take(&mut state.spare),
                };
            }
            Ok(Frame::Audio(header)) => {
                let mut state = shared.state.lock();
                state.stats.audio_frames += 1;
                state.stats.silent_audio_frames += u64::from(header.is_silent());
                state.last_audio = Some(header);
                if header.sample_rate != 48_000 || header.channels != 2 {
                    state.stats.audio_unsupported += 1;
                    continue;
                }
                // Keep only the newest samples so the queue never exceeds its cap.
                let incoming =
                    &buffers.audio[buffers.audio.len().saturating_sub(MAX_QUEUED_SAMPLES)..];
                let queued = state.audio.len();
                let overflow = (queued + incoming.len()).saturating_sub(MAX_QUEUED_SAMPLES);
                state.audio.drain(..overflow.min(queued));
                state.audio.extend(incoming.iter().copied());
            }
            Ok(Frame::Metadata(xml)) => {
                let parsed = wire::parse_metadata(&xml);
                let mut state = shared.state.lock();
                match parsed {
                    Ok(metadata) => {
                        received = true;
                        reader.last_frame_at = Instant::now();
                        if metadata.group.is_some() {
                            state.metadata.group = metadata.group;
                        }
                        if metadata.web.is_some() {
                            state.metadata.web = metadata.web;
                        }
                    }
                    Err(_) => state.stats.metadata_rejected += 1,
                }
            }
            Err(wire::WireError::Io(_)) => break,
            Err(_) => {
                // A framing error leaves the stream unsynchronized: reconnect.
                shared.state.lock().stats.protocol_errors += 1;
                break;
            }
        }
    }
    let _ = reader.stream.shutdown(Shutdown::Both);
    *shared.stream.lock() = None;
    received
}
