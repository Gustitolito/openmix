//! Pure-Rust OSC 1.0 packet codec and loopback-safe UDP backend (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use openmix_core::{
    MidiOscSettings, validate_osc_address, validate_osc_listen_host, validate_osc_target_addr,
};
use tokio::{net::UdpSocket, runtime::Handle, sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::model::{OscBackend, OscInboundEvent};

pub const MAX_OSC_PACKET_BYTES: usize = 4096;
pub const MAX_OSC_BUNDLE_DEPTH: usize = 4;

const BUNDLE_HEADER: &[u8] = b"#bundle\0";

#[derive(Debug, Clone, PartialEq)]
pub enum OscArg {
    Float(f32),
    Int(i32),
    String(String),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct OscMessage {
    pub address: String,
    pub args: Vec<OscArg>,
}

fn pad4(len: usize) -> usize {
    (len + 3) & !3
}

fn push_osc_string(out: &mut Vec<u8>, s: &str) -> Result<(), String> {
    if s.as_bytes().contains(&0) {
        return Err("OSC string must not contain embedded NUL bytes".into());
    }
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    Ok(())
}

/// Encodes an OSC 1.0 message into a 4-byte-aligned byte buffer.
pub fn encode_osc_message(address: &str, args: &[OscArg]) -> Result<Vec<u8>, String> {
    validate_osc_address(address).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(64);
    push_osc_string(&mut out, address)?;

    let mut tags = String::with_capacity(1 + args.len());
    tags.push(',');
    for arg in args {
        match arg {
            OscArg::Float(v) => {
                if !v.is_finite() {
                    return Err("OSC float argument must be finite".into());
                }
                tags.push('f');
            }
            OscArg::Int(_) => tags.push('i'),
            OscArg::String(s) => {
                if s.as_bytes().contains(&0) {
                    return Err("OSC string must not contain embedded NUL bytes".into());
                }
                tags.push('s');
            }
            OscArg::Bool(true) => tags.push('T'),
            OscArg::Bool(false) => tags.push('F'),
        }
    }
    push_osc_string(&mut out, &tags)?;

    for arg in args {
        match arg {
            OscArg::Float(v) => out.extend_from_slice(&v.to_be_bytes()),
            OscArg::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
            OscArg::String(s) => push_osc_string(&mut out, s)?,
            OscArg::Bool(_) => {}
        }
    }
    if out.len() > MAX_OSC_PACKET_BYTES {
        return Err(format!("OSC packet exceeds {MAX_OSC_PACKET_BYTES} bytes"));
    }
    Ok(out)
}

/// Encodes an OSC 1.0 `#bundle` with the immediate timetag (`1`).
pub fn encode_osc_bundle(elements: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(BUNDLE_HEADER);
    out.extend_from_slice(&1_u64.to_be_bytes());
    for elem in elements {
        if !elem.len().is_multiple_of(4) {
            return Err("OSC bundle element must be 4-byte aligned".into());
        }
        let len = i32::try_from(elem.len()).map_err(|_| "OSC bundle element too large")?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(elem);
    }
    if out.len() > MAX_OSC_PACKET_BYTES {
        return Err(format!("OSC bundle exceeds {MAX_OSC_PACKET_BYTES} bytes"));
    }
    Ok(out)
}

fn read_osc_string<'a>(bytes: &'a [u8], cursor: &mut usize) -> Result<&'a str, String> {
    let slice = bytes
        .get(*cursor..)
        .ok_or_else(|| "truncated OSC string".to_owned())?;
    let nul = slice
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "unterminated OSC string".to_owned())?;
    let text = std::str::from_utf8(&slice[..nul]).map_err(|_| "invalid UTF-8 in OSC string")?;
    let padded = pad4(nul + 1);
    if padded > slice.len() {
        return Err("misaligned OSC string padding".into());
    }
    if slice[nul + 1..padded].iter().any(|&b| b != 0) {
        return Err("non-zero OSC string padding byte".into());
    }
    *cursor += padded;
    Ok(text)
}

/// Decodes an OSC 1.0 message or `#bundle` packet safely without panicking.
pub fn decode_osc_packet(bytes: &[u8]) -> Result<Vec<OscMessage>, String> {
    if bytes.is_empty() {
        return Err("empty OSC packet".into());
    }
    if bytes.len() > MAX_OSC_PACKET_BYTES {
        return Err(format!("OSC packet exceeds {MAX_OSC_PACKET_BYTES} bytes"));
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("OSC packet length must be a multiple of 4".into());
    }
    let mut messages = Vec::new();
    decode_inner(bytes, 0, &mut messages)?;
    Ok(messages)
}

fn decode_inner(bytes: &[u8], depth: usize, out: &mut Vec<OscMessage>) -> Result<(), String> {
    if bytes.starts_with(BUNDLE_HEADER) {
        if depth >= MAX_OSC_BUNDLE_DEPTH {
            return Err(format!(
                "OSC bundle nesting exceeds depth {MAX_OSC_BUNDLE_DEPTH}"
            ));
        }
        if bytes.len() < 16 {
            return Err("truncated OSC bundle header".into());
        }
        let mut cursor = 16_usize;
        while cursor < bytes.len() {
            let len_bytes = bytes
                .get(cursor..cursor + 4)
                .ok_or_else(|| "truncated OSC bundle element size".to_owned())?;
            let size = i32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]);
            let size =
                usize::try_from(size).map_err(|_| "negative OSC bundle element size".to_owned())?;
            if size == 0 || !size.is_multiple_of(4) {
                return Err("OSC bundle element size must be positive and 4-byte aligned".into());
            }
            cursor = cursor
                .checked_add(4)
                .ok_or_else(|| "OSC bundle cursor overflow".to_owned())?;
            let end = cursor
                .checked_add(size)
                .ok_or_else(|| "OSC bundle element overflow".to_owned())?;
            let elem = bytes
                .get(cursor..end)
                .ok_or_else(|| "truncated OSC bundle element".to_owned())?;
            decode_inner(elem, depth + 1, out)?;
            cursor = end;
        }
        return Ok(());
    }

    let mut cursor = 0_usize;
    let address = read_osc_string(bytes, &mut cursor)?;
    validate_osc_address(address).map_err(|e| e.to_string())?;
    if cursor == bytes.len() {
        out.push(OscMessage {
            address: address.to_owned(),
            args: Vec::new(),
        });
        return Ok(());
    }
    let tags = read_osc_string(bytes, &mut cursor)?;
    let Some(type_chars) = tags.strip_prefix(',') else {
        return Err("OSC type tag string must start with ','".into());
    };
    let mut args = Vec::with_capacity(type_chars.len());
    for tag in type_chars.chars() {
        match tag {
            'f' => {
                let raw = bytes
                    .get(cursor..cursor + 4)
                    .ok_or_else(|| "truncated OSC float".to_owned())?;
                let val = f32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
                if !val.is_finite() {
                    return Err("non-finite OSC float rejected".into());
                }
                cursor += 4;
                args.push(OscArg::Float(val));
            }
            'i' => {
                let raw = bytes
                    .get(cursor..cursor + 4)
                    .ok_or_else(|| "truncated OSC int".to_owned())?;
                let val = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
                cursor += 4;
                args.push(OscArg::Int(val));
            }
            's' => {
                let s = read_osc_string(bytes, &mut cursor)?;
                args.push(OscArg::String(s.to_owned()));
            }
            'T' => args.push(OscArg::Bool(true)),
            'F' => args.push(OscArg::Bool(false)),
            other => return Err(format!("unsupported OSC type tag '{other}'")),
        }
    }
    if cursor != bytes.len() {
        return Err("trailing bytes after declared OSC arguments".into());
    }
    out.push(OscMessage {
        address: address.to_owned(),
        args,
    });
    Ok(())
}

#[derive(Debug, Default)]
struct OscRuntime {
    enabled: bool,
    allow_remote: bool,
    effective_bind: Option<(IpAddr, u16, bool)>,
    bound_addr: Option<SocketAddr>,
    listener_cancel: Option<CancellationToken>,
    listener_task: Option<JoinHandle<()>>,
    send_v4: Option<std::net::UdpSocket>,
    send_v6: Option<std::net::UdpSocket>,
    last_inbound: Option<OscInboundEvent>,
}

/// Pure-Rust native OSC 1.0 UDP backend preserving a single persistent inbound
/// channel across live `reconfigure()` calls.
#[derive(Debug)]
pub struct UdpOscBackend {
    handle: Handle,
    shutdown: CancellationToken,
    inbound_tx: mpsc::Sender<OscInboundEvent>,
    inbound_rx: Mutex<Option<mpsc::Receiver<OscInboundEvent>>>,
    runtime: Arc<Mutex<OscRuntime>>,
    listener_gen: Arc<AtomicU64>,
    generation: Arc<AtomicU64>,
    seq: Arc<AtomicU64>,
    reconfig_lock: tokio::sync::Mutex<()>,
}

impl UdpOscBackend {
    #[must_use]
    pub fn new(handle: Handle, shutdown: CancellationToken) -> Self {
        let (inbound_tx, inbound_rx) = mpsc::channel(256);
        Self {
            handle,
            shutdown,
            inbound_tx,
            inbound_rx: Mutex::new(Some(inbound_rx)),
            runtime: Arc::default(),
            listener_gen: Arc::new(AtomicU64::new(0)),
            generation: Arc::new(AtomicU64::new(0)),
            seq: Arc::new(AtomicU64::new(0)),
            reconfig_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn send_socket_for(
        rt: &mut OscRuntime,
        target: SocketAddr,
    ) -> Result<&std::net::UdpSocket, String> {
        match target {
            SocketAddr::V4(_) => {
                if rt.send_v4.is_none() {
                    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
                    let sock = std::net::UdpSocket::bind(bind)
                        .map_err(|e| format!("failed to bind OSC IPv4 sender: {e}"))?;
                    sock.set_nonblocking(true)
                        .map_err(|e| format!("failed to set OSC sender nonblocking: {e}"))?;
                    rt.send_v4 = Some(sock);
                }
                Ok(rt.send_v4.as_ref().expect("send_v4 initialized"))
            }
            SocketAddr::V6(_) => {
                if rt.send_v6.is_none() {
                    let bind = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
                    let sock = std::net::UdpSocket::bind(bind)
                        .map_err(|e| format!("failed to bind OSC IPv6 sender: {e}"))?;
                    sock.set_nonblocking(true)
                        .map_err(|e| format!("failed to set OSC sender nonblocking: {e}"))?;
                    rt.send_v6 = Some(sock);
                }
                Ok(rt.send_v6.as_ref().expect("send_v6 initialized"))
            }
        }
    }

    fn prepare_bind(settings: &MidiOscSettings) -> Result<(IpAddr, u16), String> {
        settings.validate().map_err(|e| e.to_string())?;
        let ip = validate_osc_listen_host(&settings.osc_listen_host, settings.allow_remote_osc)
            .map_err(|e| e.to_string())?;
        Ok((ip, settings.osc_listen_port))
    }

    fn bind_and_spawn(
        &self,
        ip: IpAddr,
        port: u16,
        allow_remote: bool,
        expected_listener_gen: u64,
    ) -> Result<(), String> {
        let bind_addr = SocketAddr::new(ip, port);
        let std_sock = std::net::UdpSocket::bind(bind_addr)
            .map_err(|e| format!("failed to bind OSC UDP listener on {bind_addr}: {e}"))?;
        std_sock
            .set_nonblocking(true)
            .map_err(|e| format!("failed to configure OSC UDP listener: {e}"))?;
        let bound_addr = std_sock
            .local_addr()
            .map_err(|e| format!("failed to read OSC local address: {e}"))?;

        let _guard = self.handle.enter();
        let socket = UdpSocket::from_std(std_sock)
            .map_err(|e| format!("failed to register OSC UDP socket: {e}"))?;
        let cancel = self.shutdown.child_token();
        let task_cancel = cancel.clone();
        let tx = self.inbound_tx.clone();
        let runtime = self.runtime.clone();
        let seq = self.seq.clone();
        let listener_gen = self.listener_gen.clone();
        let generation = self.generation.clone();
        let join = self.handle.spawn(async move {
            let mut buf = vec![0_u8; MAX_OSC_PACKET_BYTES + 1];
            loop {
                tokio::select! {
                    biased;
                    () = task_cancel.cancelled() => break,
                    res = socket.recv_from(&mut buf) => match res {
                        Ok((len, source)) => {
                            if len == 0 || len > MAX_OSC_PACKET_BYTES {
                                continue;
                            }
                            if listener_gen.load(Ordering::Acquire) != expected_listener_gen {
                                continue;
                            }
                            let packet_gen = generation.load(Ordering::Acquire);
                            let Ok(messages) = decode_osc_packet(&buf[..len]) else {
                                continue;
                            };
                            for msg in messages {
                                let value = msg.args.first().and_then(|arg| match arg {
                                    OscArg::Float(f) => Some(*f),
                                    #[expect(clippy::cast_precision_loss, reason = "OSC integer normalized preview")]
                                    OscArg::Int(i) => Some(*i as f32),
                                    OscArg::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
                                    OscArg::String(_) => None,
                                });
                                let event_seq = seq.fetch_add(1, Ordering::Relaxed) + 1;
                                let event = OscInboundEvent {
                                    source,
                                    address: msg.address,
                                    value,
                                    seq: event_seq,
                                    generation: packet_gen,
                                };
                                runtime.lock().expect("osc runtime mutex").last_inbound = Some(event.clone());
                                let _ = tx.try_send(event);
                            }
                        }
                        Err(err) => {
                            tracing::debug!(%err, "OSC UDP recv error");
                        }
                    }
                }
            }
        });
        let mut rt = self.runtime.lock().expect("osc runtime mutex");
        rt.enabled = true;
        rt.allow_remote = allow_remote;
        rt.effective_bind = Some((ip, port, allow_remote));
        rt.bound_addr = Some(bound_addr);
        rt.listener_cancel = Some(cancel);
        rt.listener_task = Some(join);
        Ok(())
    }

    fn take_listener(&self) -> Option<(CancellationToken, Option<JoinHandle<()>>)> {
        let mut rt = self.runtime.lock().expect("osc runtime mutex");
        rt.enabled = false;
        rt.effective_bind = None;
        rt.bound_addr = None;
        let cancel = rt.listener_cancel.take();
        let task = rt.listener_task.take();
        cancel.map(|c| (c, task))
    }

    fn effective_matches(&self, ip: IpAddr, port: u16, allow_remote: bool) -> bool {
        let rt = self.runtime.lock().expect("osc runtime mutex");
        // Match the configured (ip, port, allow_remote) — including ephemeral port 0 —
        // so unrelated MIDI-only edits never replace an active OSC listener (H3).
        rt.enabled
            && rt.effective_bind == Some((ip, port, allow_remote))
            && rt.listener_task.as_ref().is_some_and(|t| !t.is_finished())
    }
}

fn is_self_loop(bound: SocketAddr, target: SocketAddr) -> bool {
    if bound.port() != target.port() {
        return false;
    }
    let bound_ip = bound.ip().to_canonical();
    let target_ip = target.ip().to_canonical();
    // For wildcard binds (0.0.0.0 / ::), conservatively block any same-port send
    // because the listener owns that port on every local interface (M5).
    bound_ip == target_ip || bound_ip.is_unspecified()
}

impl OscBackend for UdpOscBackend {
    fn send_osc(&self, addr: SocketAddr, path: &str, arg: f32) -> Result<(), String> {
        let mut rt = self.runtime.lock().expect("osc runtime mutex");
        if !rt.enabled {
            return Err("OSC transport is disabled".into());
        }
        let canonical = validate_osc_target_addr(&addr.to_string(), rt.allow_remote)
            .map_err(|e| e.to_string())?;
        if let Some(bound) = rt.bound_addr
            && is_self_loop(bound, canonical)
        {
            return Err("refusing OSC send to own listen address (self-loop guard)".into());
        }
        let packet = encode_osc_message(path, &[OscArg::Float(arg)])?;
        let sock = Self::send_socket_for(&mut rt, canonical)?;
        sock.send_to(&packet, canonical)
            .map_err(|e| format!("OSC UDP send failed: {e}"))?;
        Ok(())
    }

    fn take_inbound_rx(&self) -> Option<mpsc::Receiver<OscInboundEvent>> {
        self.inbound_rx.lock().expect("osc inbound rx mutex").take()
    }

    fn reconfigure(&self, settings: &MidiOscSettings) -> Result<(), String> {
        if self.shutdown.is_cancelled() {
            return Err("OSC backend is shutting down".into());
        }
        match Handle::try_current() {
            Ok(curr) if curr.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| self.handle.block_on(self.reconfigure_async(settings)))
            }
            Ok(_) => Err(
                "synchronous OSC reconfigure cannot block on a current-thread Tokio runtime; use reconfigure_async"
                    .into(),
            ),
            Err(_) => self.handle.block_on(self.reconfigure_async(settings)),
        }
    }

    fn reconfigure_async<'a>(
        &'a self,
        settings: &'a MidiOscSettings,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let _guard = self.reconfig_lock.lock().await;
            if self.shutdown.is_cancelled() {
                return Err("OSC backend is shutting down".into());
            }
            let (ip, port) = Self::prepare_bind(settings)?;
            if !settings.osc_enabled {
                self.listener_gen.fetch_add(1, Ordering::AcqRel);
                self.generation.fetch_add(1, Ordering::AcqRel);
                if let Some((cancel, task)) = self.take_listener() {
                    cancel.cancel();
                    if let Some(handle) = task {
                        let _ = handle.await;
                    }
                }
                self.runtime.lock().expect("osc runtime mutex").allow_remote =
                    settings.allow_remote_osc;
                return Ok(());
            }
            if self.effective_matches(ip, port, settings.allow_remote_osc) {
                return Ok(());
            }
            let expected_listener_gen = self.listener_gen.fetch_add(1, Ordering::AcqRel) + 1;
            self.generation.fetch_add(1, Ordering::AcqRel);
            if let Some((cancel, task)) = self.take_listener() {
                cancel.cancel();
                if let Some(handle) = task {
                    let _ = handle.await;
                }
            }
            self.bind_and_spawn(ip, port, settings.allow_remote_osc, expected_listener_gen)
        })
    }

    fn bound_addr(&self) -> Option<SocketAddr> {
        self.runtime.lock().expect("osc runtime mutex").bound_addr
    }

    fn last_inbound(&self) -> Option<OscInboundEvent> {
        self.runtime
            .lock()
            .expect("osc runtime mutex")
            .last_inbound
            .clone()
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn invalidate_generation(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut rt) = self.runtime.lock() {
            rt.last_inbound = None;
        }
    }

    fn shutdown(&self) {
        self.shutdown.cancel();
        match Handle::try_current() {
            Ok(curr) if curr.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| self.handle.block_on(self.shutdown_async()));
            }
            Ok(_) => {
                // On a current-thread runtime, avoid block_in_place panic; still
                // cancel immediately and spawn async teardown if lock is contended.
                self.listener_gen.fetch_add(1, Ordering::AcqRel);
                self.generation.fetch_add(1, Ordering::AcqRel);
                if let Some((cancel, task)) = self.take_listener() {
                    cancel.cancel();
                    if let Some(handle) = task {
                        drop(self.handle.spawn(async move {
                            let _ = handle.await;
                        }));
                    }
                }
            }
            Err(_) => {
                self.handle.block_on(self.shutdown_async());
            }
        }
    }

    fn shutdown_async<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.shutdown.cancel();
            let _guard = self.reconfig_lock.lock().await;
            self.listener_gen.fetch_add(1, Ordering::AcqRel);
            self.generation.fetch_add(1, Ordering::AcqRel);
            if let Some((cancel, task)) = self.take_listener() {
                cancel.cancel();
                if let Some(handle) = task {
                    let _ = handle.await;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_round_trips_messages_and_bundles() {
        let m1 = encode_osc_message(
            "/openmix/fader",
            &[
                OscArg::Float(0.75),
                OscArg::Int(3),
                OscArg::String("cam".into()),
            ],
        )
        .unwrap();
        let m2 = encode_osc_message("/openmix/flag", &[OscArg::Bool(true), OscArg::Bool(false)])
            .unwrap();
        let bundle = encode_osc_bundle(&[m1, m2]).unwrap();
        let decoded = decode_osc_packet(&bundle).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].address, "/openmix/fader");
        assert_eq!(
            decoded[0].args,
            vec![
                OscArg::Float(0.75),
                OscArg::Int(3),
                OscArg::String("cam".into())
            ]
        );
        assert_eq!(
            decoded[1].args,
            vec![OscArg::Bool(true), OscArg::Bool(false)]
        );
    }

    #[test]
    fn codec_rejects_malformed_padded_trailing_and_oversized_packets() {
        // Oversized
        assert!(decode_osc_packet(&vec![0; MAX_OSC_PACKET_BYTES + 4]).is_err());
        // Unaligned
        assert!(decode_osc_packet(b"/a\0").is_err());
        // Non-zero padding (L2)
        assert!(decode_osc_packet(b"/a\0\x01").is_err());
        // Trailing bytes after declared arguments (L2)
        let mut trailing = encode_osc_message("/a", &[OscArg::Int(1)]).unwrap();
        trailing.extend_from_slice(&[0, 0, 0, 0]);
        assert!(decode_osc_packet(&trailing).is_err());
        // Embedded NUL in string argument (L2)
        assert!(encode_osc_message("/a", &[OscArg::String("x\0y".into())]).is_err());
        // Non-finite floats: NaN, +Inf, -Inf
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut bad_float = b"/a\0\0,f\0\0".to_vec();
            bad_float.extend_from_slice(&bad.to_be_bytes());
            assert!(decode_osc_packet(&bad_float).is_err());
        }
        // Invalid UTF-8 string argument
        let mut bad_utf8 = b"/a\0\0,s\0\0".to_vec();
        bad_utf8.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x00]);
        assert!(decode_osc_packet(&bad_utf8).is_err());
        // Overflowing bundle element length
        let mut bad_bundle = b"#bundle\0".to_vec();
        bad_bundle.extend_from_slice(&1_u64.to_be_bytes());
        bad_bundle.extend_from_slice(&i32::MAX.to_be_bytes());
        bad_bundle.extend_from_slice(b"/a\0\0");
        assert!(decode_osc_packet(&bad_bundle).is_err());
        // Root "/" address is accepted (matches Rust validator & schema M10)
        let root = encode_osc_message("/", &[]).unwrap();
        assert_eq!(decode_osc_packet(&root).unwrap()[0].address, "/");
        // Bundle depth > 4
        let mut deep = encode_osc_message("/a", &[]).unwrap();
        for _ in 0..=MAX_OSC_BUNDLE_DEPTH {
            deep = encode_osc_bundle(&[deep]).unwrap();
        }
        assert!(decode_osc_packet(&deep).is_err());
    }

    #[test]
    fn loopback_and_wildcard_self_loop_guards_work() {
        let bound: SocketAddr = "127.0.0.1:9000".parse().unwrap();
        assert!(is_self_loop(bound, "127.0.0.1:9000".parse().unwrap()));
        assert!(is_self_loop(
            bound,
            "[::ffff:127.0.0.1]:9000".parse().unwrap()
        ));
        assert!(!is_self_loop(bound, "127.0.0.1:9001".parse().unwrap()));
        // Wildcard bind blocks same-port sends to LAN addresses too (M5).
        let wildcard: SocketAddr = "0.0.0.0:9000".parse().unwrap();
        assert!(is_self_loop(wildcard, "127.0.0.1:9000".parse().unwrap()));
        assert!(is_self_loop(wildcard, "192.0.2.15:9000".parse().unwrap()));
        assert!(!is_self_loop(wildcard, "192.0.2.15:9001".parse().unwrap()));
        assert!(validate_osc_listen_host("0.0.0.0", false).is_err());
        assert!(validate_osc_listen_host("::", false).is_err());
        assert!(validate_osc_listen_host("::ffff:192.0.2.1", false).is_err());
        assert!(validate_osc_listen_host("127.0.0.1", false).is_ok());
        assert!(validate_osc_listen_host("::1", false).is_ok());
    }
}
