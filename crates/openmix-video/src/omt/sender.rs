//! OMT sender: a TCP unicast server that fans chunks out to every connected receiver.
//!
//! Each receiver owns a bounded queue and a writer thread. A slow or stalled receiver drops its
//! own frames instead of blocking the producer, and a receiver that stops reading for longer
//! than the write timeout is disconnected.

use super::{
    discovery::{self, Discovery, Registration},
    wire::{self, Codec, Frame, VideoHeader},
};
use crate::VideoError;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded};
use parking_lot::Mutex;
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_POLL: Duration = Duration::from_millis(10);
/// How often the tally reader wakes to notice a closed client; `shutdown` alone does not
/// reliably interrupt a blocked read on every platform.
const READ_POLL: Duration = Duration::from_millis(100);
/// Default cap on simultaneously connected receivers.
pub const MAX_CLIENTS: usize = 32;
const PROGRAM: u8 = 1;
const PREVIEW: u8 = 2;

fn failure(reason: impl Into<String>) -> VideoError {
    VideoError::BackendUnavailable {
        backend: "OMT sender",
        reason: reason.into(),
    }
}

#[derive(Debug, Clone)]
pub struct OmtSenderConfig {
    /// Stream name advertised to receivers.
    pub name: String,
    /// Listen address. `0.0.0.0` serves the LAN.
    pub bind: IpAddr,
    /// `None` tries `6400..=6600`; `Some(0)` lets the OS choose.
    pub port: Option<u16>,
    /// Chunks buffered per receiver before frames are dropped for it.
    pub queue_depth: usize,
    /// Receivers served at once. Further connections are closed before any thread is spawned.
    pub max_clients: usize,
}

impl OmtSenderConfig {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: None,
            queue_depth: 4,
            max_clients: MAX_CLIENTS,
        }
    }
}

/// Sender counters. Dropped counts are per receiver queue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OmtSenderStats {
    pub clients: usize,
    /// Connections closed because `max_clients` receivers were already attached.
    pub rejected_clients: u64,
    pub video_frames: u64,
    pub audio_frames: u64,
    pub silent_audio_frames: u64,
    /// Sample payload bytes sent for audio (excludes headers).
    pub audio_payload_bytes: u64,
    pub dropped: u64,
}

#[derive(Debug, Default)]
struct Counters {
    video: AtomicU64,
    audio: AtomicU64,
    silent: AtomicU64,
    audio_bytes: AtomicU64,
    dropped: AtomicU64,
    rejected: AtomicU64,
}

type Chunk = Arc<Vec<u8>>;

#[derive(Debug)]
struct Client {
    queue: Sender<Chunk>,
    stream: TcpStream,
    tally: Arc<AtomicU8>,
    alive: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Client {
    fn close(mut self) {
        self.alive.store(false, Ordering::Relaxed);
        let _ = self.stream.shutdown(Shutdown::Both);
        drop(self.queue);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, Default)]
struct Shared {
    stop: AtomicBool,
    clients: Mutex<Vec<Client>>,
    last_video: Mutex<Option<Chunk>>,
    counters: Counters,
}

impl Shared {
    fn reap(&self) {
        let dead: Vec<_> = {
            let mut clients = self.clients.lock();
            let (dead, alive) = clients
                .drain(..)
                .partition(|client| !client.alive.load(Ordering::Relaxed));
            *clients = alive;
            dead
        };
        dead.into_iter().for_each(Client::close);
    }

    fn broadcast(&self, chunk: &Chunk) {
        for client in self.clients.lock().iter() {
            if !client.alive.load(Ordering::Relaxed) {
                continue;
            }
            match client.queue.try_send(chunk.clone()) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.counters.dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {
                    client.alive.store(false, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Recycles encoded chunks once every receiver has written them.
#[derive(Debug, Default)]
struct Recycler(Vec<Chunk>);

impl Recycler {
    const CAPACITY: usize = 12;

    fn take(&mut self) -> Vec<u8> {
        let reusable = self
            .0
            .iter()
            .position(|chunk| Arc::strong_count(chunk) == 1);
        let mut buffer = reusable
            .map(|index| self.0.swap_remove(index))
            .and_then(|chunk| Arc::try_unwrap(chunk).ok())
            .unwrap_or_default();
        buffer.clear();
        buffer
    }

    fn keep(&mut self, buffer: Vec<u8>) -> Chunk {
        let chunk = Arc::new(buffer);
        if self.0.len() < Self::CAPACITY {
            self.0.push(chunk.clone());
        }
        chunk
    }
}

/// A live OMT stream. Dropping it disconnects receivers and joins every worker thread.
#[derive(Debug)]
pub struct OmtSender {
    name: String,
    addr: SocketAddr,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
    video: Recycler,
    audio: Recycler,
    _registration: Registration,
}

fn bind(config: &OmtSenderConfig) -> std::io::Result<TcpListener> {
    if let Some(port) = config.port {
        return TcpListener::bind((config.bind, port));
    }
    let mut last = None;
    for port in discovery::DEFAULT_PORTS {
        match TcpListener::bind((config.bind, port)) {
            Ok(listener) => return Ok(listener),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| ErrorKind::AddrInUse.into()))
}

impl OmtSender {
    /// Binds the listener and starts accepting receivers. With `discovery`, the stream is also
    /// advertised over mDNS. It is always listed for loopback discovery.
    pub fn bind(
        config: &OmtSenderConfig,
        discovery: Option<&Discovery>,
    ) -> Result<Self, VideoError> {
        if config.name.trim().is_empty() || config.name.chars().any(char::is_control) {
            return Err(failure("invalid OMT stream name"));
        }
        let listener = bind(config).map_err(|e| failure(e.to_string()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| failure(e.to_string()))?;
        let addr = listener.local_addr().map_err(|e| failure(e.to_string()))?;
        let shared = Arc::new(Shared::default());
        let depth = config.queue_depth.max(1);
        let max_clients = config.max_clients.max(1);
        let worker = shared.clone();
        let accept = thread::Builder::new()
            .name("openmix-omt-accept".into())
            .spawn(move || accept_loop(&listener, &worker, depth, max_clients))
            .map_err(|e| failure(e.to_string()))?;
        let registration = discovery.map_or_else(
            || discovery::register_local(&config.name, addr.port()),
            |d| d.register(&config.name, addr.port()),
        );
        Ok(Self {
            name: config.name.clone(),
            addr,
            shared,
            accept: Some(accept),
            video: Recycler::default(),
            audio: Recycler::default(),
            _registration: registration,
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Program and Preview tally aggregated over every connected receiver.
    #[must_use]
    pub fn tally(&self) -> (bool, bool) {
        let bits = self
            .shared
            .clients
            .lock()
            .iter()
            .filter(|c| c.alive.load(Ordering::Relaxed))
            .fold(0, |bits, c| bits | c.tally.load(Ordering::Relaxed));
        (bits & PROGRAM != 0, bits & PREVIEW != 0)
    }

    /// Receivers still held by the sender, live or not yet reaped.
    #[cfg(test)]
    pub(crate) fn tracked_clients(&self) -> usize {
        self.shared.clients.lock().len()
    }

    #[must_use]
    pub fn stats(&self) -> OmtSenderStats {
        let c = &self.shared.counters;
        OmtSenderStats {
            clients: self
                .shared
                .clients
                .lock()
                .iter()
                .filter(|c| c.alive.load(Ordering::Relaxed))
                .count(),
            rejected_clients: c.rejected.load(Ordering::Relaxed),
            video_frames: c.video.load(Ordering::Relaxed),
            audio_frames: c.audio.load(Ordering::Relaxed),
            silent_audio_frames: c.silent.load(Ordering::Relaxed),
            audio_payload_bytes: c.audio_bytes.load(Ordering::Relaxed),
            dropped: c.dropped.load(Ordering::Relaxed),
        }
    }

    /// Sends one tightly packed frame. Never blocks on receivers.
    pub fn send_video(&mut self, header: &VideoHeader, pixels: &[u8]) -> Result<(), VideoError> {
        let mut buffer = self.video.take();
        wire::encode_video(&mut buffer, header, pixels).map_err(|e| failure(e.to_string()))?;
        let chunk = self.video.keep(buffer);
        self.shared.counters.video.fetch_add(1, Ordering::Relaxed);
        self.shared.broadcast(&chunk);
        // Late joiners start from the most recent picture.
        *self.shared.last_video.lock() = Some(chunk);
        Ok(())
    }

    /// Convenience wrapper for tight frames in a supported codec.
    pub fn send_pixels(
        &mut self,
        codec: Codec,
        width: u32,
        height: u32,
        pts_ns: u64,
        pixels: &[u8],
    ) -> Result<(), VideoError> {
        let header = VideoHeader {
            pts_ns,
            ..VideoHeader::tight(codec, width, height)
        };
        self.send_video(&header, pixels)
    }

    /// Sends interleaved `f32` audio. Silence travels without a sample payload.
    pub fn send_audio(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
        pts_ns: u64,
    ) -> Result<(), VideoError> {
        let mut buffer = self.audio.take();
        let silent = wire::encode_audio(&mut buffer, sample_rate, channels, pts_ns, samples)
            .map_err(|e| failure(e.to_string()))?;
        let counters = &self.shared.counters;
        counters.audio.fetch_add(1, Ordering::Relaxed);
        if silent {
            counters.silent.fetch_add(1, Ordering::Relaxed);
        } else {
            counters
                .audio_bytes
                .fetch_add(samples.len() as u64 * 4, Ordering::Relaxed);
        }
        let chunk = self.audio.keep(buffer);
        self.shared.broadcast(&chunk);
        Ok(())
    }

    /// Sends an XML metadata document (for example `<OMTGroup>` or `<OMTWeb>`) to receivers.
    pub fn send_metadata(&mut self, xml: &str) -> Result<(), VideoError> {
        wire::parse_metadata(xml).map_err(|e| failure(e.to_string()))?;
        let mut buffer = Vec::with_capacity(wire::HEADER_LEN + xml.len());
        wire::encode_metadata(&mut buffer, xml).map_err(|e| failure(e.to_string()))?;
        self.shared.broadcast(&Arc::new(buffer));
        Ok(())
    }
}

impl Drop for OmtSender {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let clients = std::mem::take(&mut *self.shared.clients.lock());
        clients.into_iter().for_each(Client::close);
    }
}

/// Reaps dead receivers, then attaches `stream` unless `max` receivers are already live.
fn admit(shared: &Arc<Shared>, stream: TcpStream, depth: usize, max: usize) {
    shared.reap();
    if shared.clients.lock().len() >= max {
        shared.counters.rejected.fetch_add(1, Ordering::Relaxed);
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    if let Some(client) = start_client(stream, shared, depth) {
        shared.clients.lock().push(client);
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>, depth: usize, max_clients: usize) {
    while !shared.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => admit(shared, stream, depth, max_clients),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                shared.reap();
                thread::sleep(ACCEPT_POLL);
            }
            Err(_) => thread::sleep(ACCEPT_POLL),
        }
    }
}

fn start_client(stream: TcpStream, shared: &Arc<Shared>, depth: usize) -> Option<Client> {
    // Accepted sockets may inherit the listener's non-blocking mode.
    stream.set_nonblocking(false).ok()?;
    stream.set_nodelay(true).ok()?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok()?;
    stream.set_read_timeout(Some(READ_POLL)).ok()?;
    let (writer_stream, reader_stream) = (stream.try_clone().ok()?, stream.try_clone().ok()?);
    let (queue, chunks) = bounded::<Chunk>(depth);
    if let Some(last) = shared.last_video.lock().clone() {
        let _ = queue.try_send(last);
    }
    let alive = Arc::new(AtomicBool::new(true));
    let tally = Arc::new(AtomicU8::new(0));
    let writer = {
        let (alive, shared) = (alive.clone(), shared.clone());
        thread::Builder::new()
            .name("openmix-omt-send".into())
            .spawn(move || write_loop(writer_stream, &chunks, &alive, &shared))
            .ok()?
    };
    let reader = {
        let (alive, tally) = (alive.clone(), tally.clone());
        thread::Builder::new()
            .name("openmix-omt-tally".into())
            .spawn(move || read_loop(reader_stream, &alive, &tally))
    };
    let Ok(reader) = reader else {
        // Unwind the writer so a failed spawn leaks neither a thread nor a socket.
        alive.store(false, Ordering::Relaxed);
        let _ = stream.shutdown(Shutdown::Both);
        drop(queue);
        let _ = writer.join();
        return None;
    };
    Some(Client {
        queue,
        stream,
        tally,
        alive,
        threads: vec![writer, reader],
    })
}

fn write_loop(
    mut stream: TcpStream,
    chunks: &Receiver<Chunk>,
    alive: &AtomicBool,
    shared: &Shared,
) {
    while alive.load(Ordering::Relaxed) && !shared.stop.load(Ordering::Relaxed) {
        match chunks.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    alive.store(false, Ordering::Relaxed);
    let _ = stream.shutdown(Shutdown::Both);
}

/// Retries timed-out reads in place, so a partly received chunk is never lost, until the
/// client is closed.
struct PollingReader<'a> {
    stream: &'a mut TcpStream,
    alive: &'a AtomicBool,
}

impl Read for PollingReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.stream.read(buf) {
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
                {
                    if !self.alive.load(Ordering::Relaxed) {
                        return Err(ErrorKind::ConnectionAborted.into());
                    }
                }
                other => return other,
            }
        }
    }
}

/// Receivers may only send metadata. Anything else closes the connection.
fn read_loop(mut socket: TcpStream, alive: &AtomicBool, tally: &AtomicU8) {
    let mut buffers = wire::Buffers::default();
    let mut stream = PollingReader {
        stream: &mut socket,
        alive,
    };
    while alive.load(Ordering::Relaxed) {
        let Ok((len, kind)) = wire::read_header(&mut stream) else {
            break;
        };
        if kind != wire::FRAME_METADATA {
            break;
        }
        match wire::read_body(&mut stream, len, kind, &mut buffers) {
            Ok(Frame::Metadata(xml)) => {
                if let Ok(wire::Metadata {
                    tally: Some((program, preview)),
                    ..
                }) = wire::parse_metadata(&xml)
                {
                    let bits =
                        if program { PROGRAM } else { 0 } | if preview { PREVIEW } else { 0 };
                    tally.store(bits, Ordering::Relaxed);
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    alive.store(false, Ordering::Relaxed);
    let _ = socket.shutdown(Shutdown::Both);
}
