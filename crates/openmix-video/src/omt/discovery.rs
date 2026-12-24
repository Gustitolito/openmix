//! OMT addressing and LAN discovery.
//!
//! Senders advertise `<name>._omt._tcp.local.` over mDNS / DNS-SD (`224.0.0.251:5353`) with
//! `PTR`, `SRV`, `TXT` and `A` records. Browsing keeps a bounded, TTL-expiring peer cache. A
//! process-wide registry also lists active local senders, so loopback discovery and direct
//! `omt://host:port/name` URLs keep working when multicast is unavailable (sandboxed CI,
//! firewalls or `OPENMIX_OMT_MDNS=0`).

use crate::DiscoveredNetworkSource;
use openmix_core::StreamProtocol;
use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, HashMap},
    fmt::{self, Write as _},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    ops::RangeInclusive,
    str::FromStr,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
/// `_omt._tcp.local.`
pub const SERVICE: [&str; 3] = ["_omt", "_tcp", "local"];
/// Ports tried in order when a sender does not request one.
pub const DEFAULT_PORTS: RangeInclusive<u16> = 6400..=6600;
const TTL_SECS: u32 = 120;
const MAX_PEERS: usize = 256;
const MAX_NAME_BYTES: usize = 255;
const MAX_LABEL: usize = 63;
const QUERY_INTERVAL: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);

/// Requested receive quality. Uncompressed transport ignores it, but plugins may honor it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    High,
    Medium,
    Low,
}

impl Quality {
    const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UrlError {
    #[error("OMT URLs start with omt://")]
    Scheme,
    #[error("control characters are not allowed")]
    Control,
    #[error("invalid host")]
    Host,
    #[error("invalid port")]
    Port,
    #[error("missing or invalid stream name")]
    Name,
    #[error("invalid option {0}")]
    Option(String),
}

/// `omt://<host>:<port>/<stream-name>[?alpha=1&quality=high|medium|low&reconnect_ms=500&timeout_ms=5000]`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmtUrl {
    pub host: String,
    pub port: u16,
    pub name: String,
    pub alpha: bool,
    pub quality: Quality,
    /// First reconnect delay; the receiver doubles it up to its ceiling.
    pub reconnect_ms: Option<u32>,
    /// Receive inactivity deadline: no complete chunk for this long drops the connection.
    pub timeout_ms: Option<u32>,
}

impl OmtUrl {
    #[must_use]
    pub fn new(host: impl Into<String>, port: u16, name: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port,
            name: name.into(),
            alpha: true,
            quality: Quality::High,
            reconnect_ms: None,
            timeout_ms: None,
        }
    }

    pub fn parse(text: &str) -> Result<Self, UrlError> {
        Self::parse_inner(text, false)
    }

    /// Parses a listen target for an output, where port `0` asks the OS for a free port.
    pub fn parse_bind(text: &str) -> Result<Self, UrlError> {
        Self::parse_inner(text, true)
    }

    fn parse_inner(text: &str, any_port: bool) -> Result<Self, UrlError> {
        if text.chars().any(char::is_control) {
            return Err(UrlError::Control);
        }
        let rest = text
            .get(..6)
            .filter(|scheme| scheme.eq_ignore_ascii_case("omt://"))
            .map(|_| &text[6..])
            .ok_or(UrlError::Scheme)?;
        let (authority, rest) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        if authority.contains('@') {
            return Err(UrlError::Host);
        }
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (host, port) = v6.split_once("]:").ok_or(UrlError::Port)?;
            host.parse::<std::net::Ipv6Addr>()
                .map_err(|_| UrlError::Host)?;
            (host, port)
        } else {
            let (host, port) = authority.rsplit_once(':').ok_or(UrlError::Port)?;
            let valid = !host.is_empty()
                && host.len() <= 253
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if !valid {
                return Err(UrlError::Host);
            }
            (host, port)
        };
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0 || any_port)
            .ok_or(UrlError::Port)?;
        let rest = rest.strip_prefix('/').ok_or(UrlError::Name)?;
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        if path.contains('/') {
            return Err(UrlError::Name);
        }
        let name = percent_decode(path).ok_or(UrlError::Name)?;
        if name.trim().is_empty()
            || name.len() > MAX_NAME_BYTES
            || name.chars().any(char::is_control)
        {
            return Err(UrlError::Name);
        }
        let mut url = Self::new(host, port, name);
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let bad = || UrlError::Option(key.to_owned());
            match key {
                "alpha" => {
                    url.alpha = match value {
                        "1" | "true" => true,
                        "0" | "false" => false,
                        _ => return Err(bad()),
                    };
                }
                "quality" => {
                    url.quality = match value {
                        "high" => Quality::High,
                        "medium" => Quality::Medium,
                        "low" => Quality::Low,
                        _ => return Err(bad()),
                    };
                }
                "reconnect_ms" => {
                    url.reconnect_ms = Some(
                        value
                            .parse()
                            .ok()
                            .filter(|ms| (50..=60_000).contains(ms))
                            .ok_or_else(bad)?,
                    );
                }
                "timeout_ms" => {
                    url.timeout_ms = Some(
                        value
                            .parse()
                            .ok()
                            .filter(|ms| (100..=120_000).contains(ms))
                            .ok_or_else(bad)?,
                    );
                }
                // Unknown options stay forward compatible.
                _ => {}
            }
        }
        Ok(url)
    }
}

impl FromStr for OmtUrl {
    type Err = UrlError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl fmt::Display for OmtUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "omt://[{}]:{}/", self.host, self.port)?;
        } else {
            write!(f, "omt://{}:{}/", self.host, self.port)?;
        }
        f.write_str(&percent_encode(&self.name))?;
        let mut separator = '?';
        let mut option = |f: &mut fmt::Formatter<'_>, text: &str| {
            let result = write!(f, "{separator}{text}");
            separator = '&';
            result
        };
        if !self.alpha {
            option(f, "alpha=0")?;
        }
        if self.quality != Quality::High {
            option(f, &format!("quality={}", self.quality.as_str()))?;
        }
        if let Some(ms) = self.reconnect_ms {
            option(f, &format!("reconnect_ms={ms}"))?;
        }
        if let Some(ms) = self.timeout_ms {
            option(f, &format!("timeout_ms={ms}"))?;
        }
        Ok(())
    }
}

#[must_use]
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// One DNS label for `name`, truncated at a character boundary.
fn label(name: &str) -> &str {
    let mut end = name.len().min(MAX_LABEL);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

#[derive(Debug, Clone)]
struct LocalSender {
    name: String,
    port: u16,
    owner: u64,
}

static LOCAL: Mutex<BTreeMap<u64, LocalSender>> = Mutex::new(BTreeMap::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Keeps a local sender listed (and advertised by its owner) until dropped.
#[derive(Debug)]
pub struct Registration {
    id: u64,
    owner: Weak<Inner>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let removed = LOCAL.lock().remove(&self.id);
        if let (Some(sender), Some(owner)) = (removed, self.owner.upgrade()) {
            owner.state.lock().announce.push((sender, 0));
        }
    }
}

/// Lists a sender for loopback discovery without advertising it on the LAN.
#[must_use]
pub fn register_local(name: &str, port: u16) -> Registration {
    insert(name, port, 0, Weak::new())
}

fn insert(name: &str, port: u16, owner: u64, weak: Weak<Inner>) -> Registration {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    LOCAL.lock().insert(
        id,
        LocalSender {
            name: name.to_owned(),
            port,
            owner,
        },
    );
    Registration { id, owner: weak }
}

fn local_sources() -> Vec<LocalSender> {
    LOCAL.lock().values().cloned().collect()
}

/// Best-effort primary IPv4 address. No packet is sent.
#[must_use]
pub fn local_ipv4() -> Ipv4Addr {
    [
        SocketAddr::from((MDNS_GROUP, MDNS_PORT)),
        SocketAddr::from(([192, 0, 2, 1], 9)),
    ]
    .into_iter()
    .find_map(|target| {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect(target).ok()?;
        match socket.local_addr().ok()?.ip() {
            IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
            _ => None,
        }
    })
    .unwrap_or(Ipv4Addr::LOCALHOST)
}

fn host_label() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let host: String = host
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(40)
        .collect();
    if host.is_empty() {
        format!("openmix-{}", std::process::id())
    } else {
        format!("openmix-{}", host.to_ascii_lowercase())
    }
}

#[derive(Debug, Default)]
struct Peers {
    instances: HashMap<String, (String, Instant)>,
    srv: HashMap<String, (u16, String, IpAddr, Instant)>,
    txt: HashMap<String, (String, Instant)>,
    hosts: HashMap<String, (Ipv4Addr, Instant)>,
}

fn upsert<V>(map: &mut HashMap<String, V>, key: String, value: V, ttl: u32) {
    if ttl == 0 {
        map.remove(&key);
    } else if map.len() < MAX_PEERS || map.contains_key(&key) {
        map.insert(key, value);
    }
}

fn join(labels: &[String]) -> String {
    labels.join(".").to_ascii_lowercase()
}

fn is_service(labels: &[String]) -> bool {
    labels.len() == SERVICE.len()
        && labels
            .iter()
            .zip(SERVICE)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Instance label of `<instance>._omt._tcp.local`.
fn instance(labels: &[String]) -> Option<&str> {
    match labels {
        [first, rest @ ..] if is_service(rest) => Some(first),
        _ => None,
    }
}

impl Peers {
    fn ingest(&mut self, message: &Message, from: IpAddr, now: Instant) {
        for record in &message.records {
            let expiry = now + Duration::from_secs(u64::from(record.ttl.min(4 * TTL_SECS)));
            match &record.data {
                RData::Ptr(target) if is_service(&record.name) => {
                    if let Some(name) = instance(target) {
                        let value = (name.to_owned(), expiry);
                        upsert(&mut self.instances, join(target), value, record.ttl);
                    }
                }
                RData::Srv { port, target } if instance(&record.name).is_some() => {
                    let value = (*port, join(target), from, expiry);
                    upsert(&mut self.srv, join(&record.name), value, record.ttl);
                }
                RData::Txt(entries) if instance(&record.name).is_some() => {
                    if let Some(sender) = entries.iter().find_map(|e| e.strip_prefix("sender=")) {
                        let value = (sender.to_owned(), expiry);
                        upsert(&mut self.txt, join(&record.name), value, record.ttl);
                    }
                }
                RData::A(ip) => {
                    upsert(
                        &mut self.hosts,
                        join(&record.name),
                        (*ip, expiry),
                        record.ttl,
                    );
                }
                _ => {}
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        self.instances.retain(|_, v| v.1 > now);
        self.srv.retain(|_, v| v.3 > now);
        self.txt.retain(|_, v| v.1 > now);
        self.hosts.retain(|_, v| v.1 > now);
    }

    fn sources(&self) -> Vec<(String, IpAddr, u16)> {
        self.instances
            .iter()
            .filter_map(|(key, (label, _))| {
                let (port, target, from, _) = self.srv.get(key)?;
                let ip = self
                    .hosts
                    .get(target)
                    .map_or(*from, |(ip, _)| IpAddr::V4(*ip));
                let name = self.txt.get(key).map_or(label, |(name, _)| name);
                Some((name.clone(), ip, *port))
            })
            .collect()
    }
}

#[derive(Debug)]
struct State {
    started: bool,
    multicast: Option<Arc<UdpSocket>>,
    unicast: Option<Arc<UdpSocket>>,
    degraded: Option<String>,
    peers: Peers,
    last_query: Option<Instant>,
    /// Pending announcements: sender and TTL (0 says goodbye).
    announce: Vec<(LocalSender, u32)>,
}

#[derive(Debug)]
pub(crate) struct Inner {
    id: u64,
    enabled: bool,
    host: String,
    state: Mutex<State>,
}

/// Shared mDNS advertiser and browser. The worker thread starts on first use and exits after
/// the last clone is dropped.
#[derive(Debug, Clone)]
pub struct Discovery(Arc<Inner>);

impl Default for Discovery {
    fn default() -> Self {
        // Unit tests keep multicast off so parallel engines never touch the LAN.
        let enabled = !cfg!(test)
            && std::env::var("OPENMIX_OMT_MDNS").map_or(true, |v| v != "0" && v != "off");
        Self::with_multicast(enabled)
    }
}

impl Discovery {
    #[must_use]
    pub fn with_multicast(enabled: bool) -> Self {
        Self(Arc::new(Inner {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            enabled,
            host: host_label(),
            state: Mutex::new(State {
                started: false,
                multicast: None,
                unicast: None,
                degraded: (!enabled).then(|| "multicast discovery disabled".to_owned()),
                peers: Peers::default(),
                last_query: None,
                announce: Vec::new(),
            }),
        }))
    }

    /// Lists and advertises a local sender until the registration is dropped.
    #[must_use]
    pub fn register(&self, name: &str, port: u16) -> Registration {
        let registration = insert(name, port, self.0.id, Arc::downgrade(&self.0));
        if self.0.enabled {
            let sender = LocalSender {
                name: name.to_owned(),
                port,
                owner: self.0.id,
            };
            self.0.state.lock().announce.push((sender, TTL_SECS));
            self.ensure_started();
        }
        registration
    }

    /// Why LAN discovery is unavailable, if it is.
    #[must_use]
    pub fn degraded(&self) -> Option<String> {
        self.0.state.lock().degraded.clone()
    }

    /// Local senders plus LAN peers. Never blocks longer than a short query window.
    #[must_use]
    pub fn sources(&self) -> Vec<DiscoveredNetworkSource> {
        if self.0.enabled && self.ensure_started() {
            let socket = {
                let mut state = self.0.state.lock();
                let due = state
                    .last_query
                    .is_none_or(|at| at.elapsed() > Duration::from_secs(2));
                if due {
                    state.last_query = Some(Instant::now());
                }
                due.then(|| state.multicast.clone().or_else(|| state.unicast.clone()))
                    .flatten()
            };
            if let Some(socket) = socket {
                send_query(&socket);
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let local = local_sources();
        let mut sources: Vec<_> = local
            .iter()
            .map(|sender| source(&sender.name, IpAddr::V4(Ipv4Addr::LOCALHOST), sender.port))
            .collect();
        let peers = {
            let mut state = self.0.state.lock();
            state.peers.expire(Instant::now());
            state.peers.sources()
        };
        for (name, ip, port) in peers {
            let own = local
                .iter()
                .any(|s| label(&s.name) == label(&name) && s.port == port);
            if !own {
                sources.push(source(&name, ip, port));
            }
        }
        sources.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.url.cmp(&b.url)));
        sources.dedup_by(|a, b| a.url == b.url);
        sources
    }

    /// Starts the worker once. Returns whether it was already running.
    fn ensure_started(&self) -> bool {
        let mut state = self.0.state.lock();
        if std::mem::replace(&mut state.started, true) {
            return true;
        }
        match bind_multicast() {
            Ok(socket) => state.multicast = Some(Arc::new(socket)),
            Err(error) => {
                tracing::debug!(%error, "OMT mDNS multicast unavailable; using direct and loopback discovery");
                state.degraded = Some(error.to_string());
            }
        }
        state.unicast = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .ok()
            .map(Arc::new);
        if let Some(socket) = &state.unicast {
            let _ = socket.set_nonblocking(state.multicast.is_some());
            let _ = socket.set_read_timeout(Some(POLL));
        }
        state.last_query = Some(Instant::now());
        let sockets = (state.multicast.clone(), state.unicast.clone());
        drop(state);
        let weak = Arc::downgrade(&self.0);
        let spawned = std::thread::Builder::new()
            .name("openmix-omt-mdns".into())
            .spawn(move || worker(&weak, sockets.0.as_deref(), sockets.1.as_deref()));
        if let Err(error) = spawned {
            self.0.state.lock().degraded = Some(error.to_string());
        }
        false
    }
}

fn source(name: &str, ip: IpAddr, port: u16) -> DiscoveredNetworkSource {
    DiscoveredNetworkSource {
        protocol: StreamProtocol::Omt,
        name: name.to_owned(),
        url: OmtUrl::new(ip.to_string(), port, name).to_string(),
    }
}

fn bind_multicast() -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT).into())?;
    let socket: UdpSocket = socket.into();
    socket.join_multicast_v4(&MDNS_GROUP, &Ipv4Addr::UNSPECIFIED)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_read_timeout(Some(POLL))?;
    Ok(socket)
}

fn send_query(socket: &UdpSocket) {
    let mut packet = Vec::with_capacity(64);
    // A query from an ephemeral port asks for a unicast (legacy) response.
    let unicast = socket.local_addr().is_ok_and(|a| a.port() != MDNS_PORT);
    encode_query(&mut packet, unicast);
    let _ = socket.send_to(&packet, (MDNS_GROUP, MDNS_PORT));
}

fn recv(socket: &UdpSocket, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    socket.recv_from(buf).ok()
}

fn worker(weak: &Weak<Inner>, multicast: Option<&UdpSocket>, unicast: Option<&UdpSocket>) {
    let mut buf = vec![0; 9000];
    let mut next_query = Instant::now();
    let mut pending: Vec<(LocalSender, u32, u8, Instant)> = Vec::new();
    loop {
        let mut packets = Vec::new();
        // Block on the primary socket for at most `POLL`, so shutdown is prompt.
        for socket in [multicast, unicast].into_iter().flatten() {
            if let Some((len, from)) = recv(socket, &mut buf) {
                packets.push((buf[..len].to_vec(), from));
            }
        }
        if multicast.is_none() && unicast.is_none() {
            std::thread::sleep(POLL);
        }
        let Some(inner) = weak.upgrade() else {
            break;
        };
        let now = Instant::now();
        let responder = multicast.or(unicast);
        for (packet, from) in &packets {
            let Some(message) = parse(packet) else {
                continue;
            };
            if message.response {
                let mut state = inner.state.lock();
                state.peers.ingest(&message, from.ip(), now);
            } else if let Some(socket) = multicast {
                answer(&inner, socket, &message, *from);
            }
        }
        {
            let mut state = inner.state.lock();
            for (sender, ttl) in state.announce.drain(..) {
                // RFC 6762 asks for at least two announcements, one second apart.
                pending.push((sender, ttl, 2, now));
            }
            if now >= next_query {
                next_query = now + QUERY_INTERVAL;
                state.last_query = Some(now);
                drop(state);
                if let Some(socket) = responder {
                    send_query(socket);
                }
            }
        }
        if let Some(socket) = multicast {
            for (sender, ttl, left, at) in &mut pending {
                if *at <= now {
                    let mut packet = Vec::new();
                    encode_response(
                        &mut packet,
                        0,
                        &[],
                        &inner.host,
                        std::slice::from_ref(sender),
                        *ttl,
                    );
                    let _ = socket.send_to(&packet, (MDNS_GROUP, MDNS_PORT));
                    *left -= 1;
                    *at = now + Duration::from_secs(1);
                }
            }
        }
        pending.retain(|(_, _, left, _)| *left > 0 && multicast.is_some());
    }
}

fn answer(inner: &Inner, socket: &UdpSocket, query: &Message, from: SocketAddr) {
    let owned: Vec<_> = local_sources()
        .into_iter()
        .filter(|s| s.owner == inner.id)
        .collect();
    let wanted = |q: &Question| {
        matches!(q.qtype, TYPE_PTR | TYPE_ANY) && is_service(&q.name)
            || matches!(q.qtype, TYPE_SRV | TYPE_TXT | TYPE_ANY)
                && instance(&q.name)
                    .is_some_and(|i| owned.iter().any(|s| label(&s.name).eq_ignore_ascii_case(i)))
    };
    let questions: Vec<_> = query
        .questions
        .iter()
        .filter(|q| wanted(q))
        .cloned()
        .collect();
    if owned.is_empty() || questions.is_empty() {
        return;
    }
    let legacy = from.port() != MDNS_PORT;
    let mut packet = Vec::new();
    // Legacy unicast replies echo the query ID and questions with short TTLs (RFC 6762 §6.7).
    let (id, echoed, ttl) = if legacy {
        (query.id, questions.as_slice(), 10)
    } else {
        (0, &[][..], TTL_SECS)
    };
    encode_response(&mut packet, id, echoed, &inner.host, &owned, ttl);
    let target = if legacy || questions.iter().any(|q| q.unicast) {
        from
    } else {
        SocketAddr::from((MDNS_GROUP, MDNS_PORT))
    };
    let _ = socket.send_to(&packet, target);
}

pub(crate) const TYPE_A: u16 = 1;
pub(crate) const TYPE_PTR: u16 = 12;
pub(crate) const TYPE_TXT: u16 = 16;
pub(crate) const TYPE_SRV: u16 = 33;
pub(crate) const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
const CACHE_FLUSH: u16 = 0x8000;
const MAX_RECORDS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Question {
    pub(crate) name: Vec<String>,
    pub(crate) qtype: u16,
    pub(crate) unicast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RData {
    A(Ipv4Addr),
    Ptr(Vec<String>),
    Srv { port: u16, target: Vec<String> },
    Txt(Vec<String>),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub(crate) name: Vec<String>,
    pub(crate) ttl: u32,
    pub(crate) data: RData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) id: u16,
    pub(crate) response: bool,
    pub(crate) questions: Vec<Question>,
    pub(crate) records: Vec<Record>,
}

fn put_name(out: &mut Vec<u8>, labels: &[&str]) {
    for part in labels {
        let part = label(part);
        out.push(u8::try_from(part.len()).unwrap_or(0));
        out.extend_from_slice(part.as_bytes());
    }
    out.push(0);
}

fn put_record(out: &mut Vec<u8>, name: &[&str], kind: u16, flush: bool, ttl: u32, data: &[u8]) {
    put_name(out, name);
    out.extend_from_slice(&kind.to_be_bytes());
    let class = if flush {
        CLASS_IN | CACHE_FLUSH
    } else {
        CLASS_IN
    };
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&u16::try_from(data.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(data);
}

fn put_header(out: &mut Vec<u8>, id: u16, flags: u16, counts: [usize; 4]) {
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    for count in counts {
        out.extend_from_slice(&u16::try_from(count).unwrap_or(u16::MAX).to_be_bytes());
    }
}

pub(crate) fn encode_query(out: &mut Vec<u8>, unicast: bool) {
    put_header(out, 0, 0, [1, 0, 0, 0]);
    put_name(out, &SERVICE);
    out.extend_from_slice(&TYPE_PTR.to_be_bytes());
    let class = if unicast { CLASS_IN | 0x8000 } else { CLASS_IN };
    out.extend_from_slice(&class.to_be_bytes());
}

fn encode_response(
    out: &mut Vec<u8>,
    id: u16,
    questions: &[Question],
    host: &str,
    senders: &[LocalSender],
    ttl: u32,
) {
    put_header(out, id, 0x8400, [questions.len(), senders.len() * 4, 0, 0]);
    for question in questions {
        let labels: Vec<&str> = question.name.iter().map(String::as_str).collect();
        put_name(out, &labels);
        out.extend_from_slice(&question.qtype.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
    }
    let ip = local_ipv4();
    let host_name = [host, "local"];
    for sender in senders {
        let inst = label(&sender.name);
        let full = [inst, SERVICE[0], SERVICE[1], SERVICE[2]];
        let mut data = Vec::new();
        put_name(&mut data, &full);
        put_record(out, &SERVICE, TYPE_PTR, false, ttl, &data);
        data.clear();
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&sender.port.to_be_bytes());
        put_name(&mut data, &host_name);
        put_record(out, &full, TYPE_SRV, true, ttl, &data);
        data.clear();
        let sender_entry = format!("sender={}", label(&sender.name));
        for entry in [
            "version=1",
            "protocol=omt",
            "alpha=1",
            sender_entry.as_str(),
        ] {
            data.push(u8::try_from(entry.len()).unwrap_or(0));
            data.extend_from_slice(entry.as_bytes());
        }
        put_record(out, &full, TYPE_TXT, true, ttl, &data);
        put_record(out, &host_name, TYPE_A, true, ttl, &ip.octets());
    }
}

/// Encodes an advertisement for `name` on `port`. Exposed for codec tests.
#[cfg(test)]
pub(crate) fn encode_advertisement(name: &str, port: u16, ttl: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let sender = LocalSender {
        name: name.to_owned(),
        port,
        owner: 0,
    };
    encode_response(&mut out, 0, &[], "openmix-test", &[sender], ttl);
    out
}

fn read_u16(packet: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]))
}

/// Decodes a name starting at `at`. Bytes read before the first compression pointer must stay
/// below `limit` (the end of the enclosing RDATA); pointers may only jump backwards.
fn read_name(packet: &[u8], mut at: usize, limit: usize) -> Option<(Vec<String>, usize)> {
    let mut labels = Vec::new();
    let mut total = 0;
    let mut end = None;
    for _ in 0..128 {
        let inline = end.is_none();
        if inline && at >= limit {
            return None;
        }
        let len = *packet.get(at)?;
        match len {
            0 => return Some((labels, end.unwrap_or(at + 1))),
            0xC0..=0xFF => {
                if inline && at + 2 > limit {
                    return None;
                }
                let target = usize::from(read_u16(packet, at)? & 0x3FFF);
                // Pointers only move backwards, which rules out loops.
                if target >= at {
                    return None;
                }
                end.get_or_insert(at + 2);
                at = target;
            }
            1..=63 => {
                if inline && at + 1 + usize::from(len) > limit {
                    return None;
                }
                let bytes = packet.get(at + 1..at + 1 + usize::from(len))?;
                total += bytes.len() + 1;
                if total > MAX_NAME_BYTES {
                    return None;
                }
                labels.push(String::from_utf8_lossy(bytes).into_owned());
                at += 1 + usize::from(len);
            }
            _ => return None,
        }
    }
    None
}

/// Parses an mDNS packet, returning `None` for anything malformed or oversized.
pub(crate) fn parse(packet: &[u8]) -> Option<Message> {
    let id = read_u16(packet, 0)?;
    let flags = read_u16(packet, 2)?;
    let counts: Vec<usize> = (0..4)
        .map(|i| read_u16(packet, 4 + i * 2).map(usize::from))
        .collect::<Option<_>>()?;
    if counts.iter().sum::<usize>() > MAX_RECORDS {
        return None;
    }
    let mut at = 12;
    let mut questions = Vec::new();
    for _ in 0..counts[0] {
        let (name, next) = read_name(packet, at, packet.len())?;
        let qtype = read_u16(packet, next)?;
        let class = read_u16(packet, next + 2)?;
        questions.push(Question {
            name,
            qtype,
            unicast: class & 0x8000 != 0,
        });
        at = next + 4;
    }
    let mut records = Vec::new();
    for _ in 0..counts[1] + counts[2] + counts[3] {
        let (name, next) = read_name(packet, at, packet.len())?;
        let kind = read_u16(packet, next)?;
        let ttl =
            u32::from(read_u16(packet, next + 4)?) << 16 | u32::from(read_u16(packet, next + 6)?);
        let len = usize::from(read_u16(packet, next + 8)?);
        let start = next + 10;
        let rdata = packet.get(start..start + len)?;
        let data = match kind {
            TYPE_A if len == 4 => RData::A(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])),
            TYPE_PTR => RData::Ptr(read_name(packet, start, start + len)?.0),
            TYPE_SRV if len >= 7 => RData::Srv {
                port: read_u16(packet, start + 4)?,
                target: read_name(packet, start + 6, start + len)?.0,
            },
            TYPE_TXT => {
                let mut entries = Vec::new();
                let mut i = 0;
                while i < rdata.len() {
                    let n = usize::from(rdata[i]);
                    let entry = rdata.get(i + 1..i + 1 + n)?;
                    entries.push(String::from_utf8_lossy(entry).into_owned());
                    i += 1 + n;
                }
                RData::Txt(entries)
            }
            _ => RData::Other,
        };
        records.push(Record { name, ttl, data });
        at = start + len;
    }
    Some(Message {
        id,
        response: flags & 0x8000 != 0,
        questions,
        records,
    })
}

#[cfg(test)]
pub(crate) fn ingest_for_test(discovery: &Discovery, packet: &[u8], from: IpAddr) -> bool {
    let Some(message) = parse(packet) else {
        return false;
    };
    discovery
        .0
        .state
        .lock()
        .peers
        .ingest(&message, from, Instant::now());
    true
}
