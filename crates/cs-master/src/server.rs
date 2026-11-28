//! Non-blocking UDP + optional HTTP/1.1 GoldSrc Master Server.

use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use crate::lobbies::{LobbyError, LobbyRegistry};
use crate::protocol::{MASTER_QUERY_OPCODE, MasterError, encode_query_reply, parse_query_request};
use crate::registry::{
    DEFAULT_MAX_CHALLENGES, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_PER_PAGE, DEFAULT_TTL_SECS,
    MasterFilter, MasterRegistry,
};

const MAX_UDP_DATAGRAMS_PER_STEP: usize = 256;
const MAX_HTTP_DISPATCH_PER_STEP: usize = 32;
const MAX_HTTP_WORKERS: usize = 16;
const MAX_HTTP_QUEUE: usize = 64;
const MAX_HTTP_REQUEST_BYTES: usize = 4096;
const MAX_HTTP_BODY_BYTES: usize = 8192;
/// Absolute per-connection HTTP deadline (`SEC-17`) covering header read, body read, in-memory
/// dispatch wait, AND response write (`<= 250ms` total on an isolated worker thread, never on the
/// UDP `step()` thread).
const HTTP_CONNECTION_DEADLINE: Duration = Duration::from_millis(250);
/// Uniform maximum server entries returned per unverified `0x31` UDP query regardless of cursor
/// (`SEC-16`), preventing 1-byte `0.0.0.1:0` cursor bypass amplification (`<= 84 B` reply).
const UNVERIFIED_MAX_PER_PAGE: usize = 12;
const UDP_LIMITER_MAX_IPS: usize = 4096;

struct HttpWorkerPermit {
    active: Arc<AtomicUsize>,
}

impl HttpWorkerPermit {
    fn try_acquire(active: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let mut cur = active.load(Ordering::Acquire);
        loop {
            if cur >= max {
                return None;
            }
            match active.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    return Some(Self {
                        active: Arc::clone(active),
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for HttpWorkerPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

struct HttpWorkItem {
    method: String,
    path: String,
    query: Option<String>,
    header_token: Option<String>,
    peer_ip: IpAddr,
    body: Vec<u8>,
    reply_tx: mpsc::SyncSender<HttpReply>,
}

struct HttpReply {
    status: &'static str,
    content_type: &'static str,
    extra_headers: Option<&'static str>,
    body: String,
}

impl HttpReply {
    fn new(
        status: &'static str,
        content_type: &'static str,
        extra_headers: Option<&'static str>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            status,
            content_type,
            extra_headers,
            body: body.into(),
        }
    }
}

struct HttpBridge {
    running: Arc<AtomicBool>,
    req_rx: mpsc::Receiver<HttpWorkItem>,
    acceptor: Option<JoinHandle<()>>,
}

impl Drop for HttpBridge {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.acceptor.take() {
            let _ = h.join();
        }
    }
}

#[derive(Debug, Clone)]
struct UdpRateLimiter {
    per_ip: HashMap<Ipv4Addr, (f64, f64, u64)>,
    by_touch: BTreeMap<u64, Ipv4Addr>,
    next_touch: u64,
    global_tokens: f64,
    global_last: f64,
    ip_burst: f64,
    ip_rate: f64,
    global_burst: f64,
    global_rate: f64,
}

impl UdpRateLimiter {
    fn new(ip_burst: f64, ip_rate: f64, global_burst: f64, global_rate: f64) -> Self {
        Self {
            per_ip: HashMap::new(),
            by_touch: BTreeMap::new(),
            next_touch: 0,
            global_tokens: global_burst,
            global_last: f64::NEG_INFINITY,
            ip_burst,
            ip_rate,
            global_burst,
            global_rate,
        }
    }

    fn allow(&mut self, ip: Ipv4Addr, now: f64) -> bool {
        if !now.is_finite() {
            return false;
        }
        if self.global_last.is_finite() && now > self.global_last {
            self.global_tokens = (self.global_tokens + (now - self.global_last) * self.global_rate)
                .min(self.global_burst);
        }
        if !self.global_last.is_finite() || now > self.global_last {
            self.global_last = now;
        }
        if self.global_tokens < 1.0 {
            return false;
        }

        let touch = self.next_touch;
        self.next_touch = self.next_touch.wrapping_add(1);
        if !self.per_ip.contains_key(&ip)
            && self.per_ip.len() >= UDP_LIMITER_MAX_IPS
            && let Some((_, oldest)) = self.by_touch.pop_first()
        {
            self.per_ip.remove(&oldest);
        }
        let entry = self.per_ip.entry(ip).or_insert((self.ip_burst, now, touch));
        self.by_touch.remove(&entry.2);
        entry.2 = touch;
        self.by_touch.insert(touch, ip);
        if now > entry.1 {
            entry.0 = (entry.0 + (now - entry.1) * self.ip_rate).min(self.ip_burst);
            entry.1 = now;
        }
        if entry.0 < 1.0 {
            return false;
        }
        entry.0 -= 1.0;
        self.global_tokens -= 1.0;
        true
    }
}

/// Configuration for [`MasterServer`].
#[derive(Debug, Clone)]
pub struct MasterConfig {
    pub udp_addr: SocketAddr,
    pub http_addr: Option<SocketAddr>,
    pub ttl_secs: f64,
    pub max_entries: usize,
    pub max_challenges: usize,
    pub max_per_page: usize,
    /// Explicit CORS `Origin` allowlist for the HTTP API (`SEC-19`). Empty by default
    /// (strict same-origin; never emits hardcoded `Access-Control-Allow-Origin: *`).
    pub allowed_origins: Vec<String>,
}

impl Default for MasterConfig {
    fn default() -> Self {
        Self {
            udp_addr: "0.0.0.0:27010".parse().expect("valid default UDP addr"),
            http_addr: None,
            ttl_secs: DEFAULT_TTL_SECS,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_challenges: DEFAULT_MAX_CHALLENGES,
            max_per_page: DEFAULT_MAX_PER_PAGE,
            allowed_origins: Vec::new(),
        }
    }
}

/// GoldSrc Master Server handling `0x31` queries, heartbeats, and an optional HTTP JSON endpoint.
pub struct MasterServer {
    udp: UdpSocket,
    udp_addr: SocketAddr,
    http: Option<HttpBridge>,
    http_addr: Option<SocketAddr>,
    registry: MasterRegistry,
    lobbies: LobbyRegistry,
    max_per_page: usize,
    query_limiter: UdpRateLimiter,
    heartbeat_limiter: UdpRateLimiter,
}

impl MasterServer {
    /// Bind the UDP socket and optional HTTP/1.1 TCP listener in non-blocking mode.
    ///
    /// When `http_addr` is enabled, HTTP connection I/O runs on a bounded background worker pool
    /// (`SEC-17`) so Slowloris or stalled TCP readers can never block [`Self::step`] / UDP.
    pub fn bind(config: MasterConfig) -> Result<Self, MasterError> {
        let udp = UdpSocket::bind(config.udp_addr)?;
        udp.set_nonblocking(true)?;
        let udp_addr = udp.local_addr()?;

        let allowed_origins = Arc::new(config.allowed_origins);
        let (http, http_addr) = match config.http_addr {
            Some(addr) => {
                let listener = TcpListener::bind(addr)?;
                listener.set_nonblocking(true)?;
                let local = listener.local_addr()?;
                let running = Arc::new(AtomicBool::new(true));
                let active_workers = Arc::new(AtomicUsize::new(0));
                let (req_tx, req_rx) = mpsc::sync_channel::<HttpWorkItem>(MAX_HTTP_QUEUE);
                let run_bg = Arc::clone(&running);
                let origins_bg = Arc::clone(&allowed_origins);
                let acceptor = std::thread::Builder::new()
                    .name("cs-master-http".to_string())
                    .spawn(move || {
                        while run_bg.load(Ordering::Relaxed) {
                            match listener.accept() {
                                Ok((mut stream, peer)) => {
                                    let Some(permit) = HttpWorkerPermit::try_acquire(
                                        &active_workers,
                                        MAX_HTTP_WORKERS,
                                    ) else {
                                        let deadline = Instant::now() + Duration::from_millis(50);
                                        let _ = stream.set_nonblocking(false);
                                        write_http_response_with_deadline(
                                            &mut stream,
                                            deadline,
                                            None,
                                            "503 Service Unavailable",
                                            "text/plain; charset=utf-8",
                                            None,
                                            "HTTP worker pool busy\n",
                                        );
                                        continue;
                                    };
                                    let tx = req_tx.clone();
                                    let origins = Arc::clone(&origins_bg);
                                    let _ = std::thread::Builder::new()
                                        .name("cs-master-http-conn".to_string())
                                        .spawn(move || {
                                            let _permit = permit;
                                            run_http_worker(stream, peer.ip(), &tx, &origins);
                                        });
                                }
                                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        ErrorKind::Interrupted
                                            | ErrorKind::ConnectionAborted
                                            | ErrorKind::ConnectionReset
                                    ) =>
                                {
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                    })?;
                (
                    Some(HttpBridge {
                        running,
                        req_rx,
                        acceptor: Some(acceptor),
                    }),
                    Some(local),
                )
            }
            None => (None, None),
        };

        Ok(Self {
            udp,
            udp_addr,
            http,
            http_addr,
            registry: MasterRegistry::new(
                config.ttl_secs,
                config.max_entries,
                config.max_challenges,
            ),
            lobbies: LobbyRegistry::default(),
            max_per_page: config.max_per_page.max(1),
            query_limiter: UdpRateLimiter::new(16.0, 8.0, 128.0, 64.0),
            heartbeat_limiter: UdpRateLimiter::new(32.0, 8.0, 400.0, 200.0),
        })
    }

    /// Local bound UDP address.
    pub fn udp_addr(&self) -> SocketAddr {
        self.udp_addr
    }

    /// Local bound HTTP address, if enabled.
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.http_addr
    }

    /// Read-only view of the underlying [`MasterRegistry`].
    pub fn registry(&self) -> &MasterRegistry {
        &self.registry
    }

    /// Mutable access to the underlying [`MasterRegistry`].
    pub fn registry_mut(&mut self) -> &mut MasterRegistry {
        &mut self.registry
    }

    /// Read-only view of the underlying [`LobbyRegistry`].
    pub fn lobbies(&self) -> &LobbyRegistry {
        &self.lobbies
    }

    /// Mutable access to the underlying [`LobbyRegistry`].
    pub fn lobbies_mut(&mut self) -> &mut LobbyRegistry {
        &mut self.lobbies
    }

    /// Advance expiration and process pending UDP datagrams and HTTP connections without blocking.
    ///
    /// Returns the number of UDP packets and HTTP connections handled during this step.
    pub fn step(&mut self, now_secs: f64) -> Result<usize, MasterError> {
        self.registry.expire_stale(now_secs);
        self.lobbies.expire_stale(now_secs);

        let mut handled = 0usize;
        handled += self.poll_udp(now_secs)?;
        handled += self.poll_http(now_secs)?;
        Ok(handled)
    }

    /// Run [`Self::step`] in a loop until `should_stop()` returns `true`.
    pub fn run_until(
        &mut self,
        mut should_stop: impl FnMut() -> bool,
        mut now_fn: impl FnMut() -> f64,
        tick_sleep: Duration,
    ) -> Result<(), MasterError> {
        while !should_stop() {
            let handled = self.step(now_fn())?;
            if handled == 0 && !tick_sleep.is_zero() {
                std::thread::sleep(tick_sleep);
            }
        }
        Ok(())
    }

    fn poll_udp(&mut self, now_secs: f64) -> Result<usize, MasterError> {
        let mut buf = [0u8; 4096];
        let mut count = 0usize;

        for _ in 0..MAX_UDP_DATAGRAMS_PER_STEP {
            match self.udp.recv_from(&mut buf) {
                Ok((len, SocketAddr::V4(peer))) => {
                    count += 1;
                    self.handle_udp_datagram(peer, &buf[..len], now_secs);
                }
                Ok((_len, SocketAddr::V6(peer))) => {
                    count += 1;
                    debug!(%peer, "ignoring IPv6 master UDP packet");
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(MasterError::Io(e)),
            }
        }

        Ok(count)
    }

    fn handle_udp_datagram(&mut self, peer: std::net::SocketAddrV4, data: &[u8], now_secs: f64) {
        if data.first() == Some(&MASTER_QUERY_OPCODE) {
            // SEC-16: enforce per-IP and global rate limits on `0x31` UDP queries.
            if !self.query_limiter.allow(*peer.ip(), now_secs) {
                debug!(%peer, "rate-limited 0x31 master query");
                return;
            }
            match parse_query_request(data)
                .and_then(|req| Ok((req.cursor, MasterFilter::parse(req.region, &req.filter)?)))
            {
                Ok((cursor, filter)) => {
                    // SEC-16: cap ALL unverified `0x31` UDP replies uniformly regardless of cursor
                    // (defeats `0.0.0.1:0` cursor bypass amplification; `<= 84 B` reply).
                    let page_limit = self.max_per_page.min(UNVERIFIED_MAX_PER_PAGE);
                    let (addrs, has_more) =
                        self.registry
                            .query(&filter, Some(cursor), page_limit, now_secs);
                    let reply = encode_query_reply(&addrs, has_more);
                    if let Err(err) = self.udp.send_to(&reply, SocketAddr::V4(peer)) {
                        warn!(%peer, %err, "failed to send master query reply");
                    }
                }
                Err(err) => {
                    debug!(%peer, %err, "ignoring invalid master query packet");
                }
            }
            return;
        }

        // SEC-16: rate-limit heartbeat challenge (`q`) requests per-IP and globally.
        let is_challenge_req = data.first() == Some(&b'q')
            || (data.starts_with(&[0xFF; 4]) && data.get(4) == Some(&b'q'));
        if is_challenge_req && !self.heartbeat_limiter.allow(*peer.ip(), now_secs) {
            debug!(%peer, "rate-limited heartbeat challenge request");
            return;
        }

        match self.registry.handle_heartbeat(peer, data, now_secs) {
            Ok(Some(reply)) => {
                if let Err(err) = self.udp.send_to(&reply, SocketAddr::V4(peer)) {
                    warn!(%peer, %err, "failed to send heartbeat challenge");
                }
            }
            Ok(None) => {}
            Err(err) => {
                debug!(%peer, %err, "ignoring invalid heartbeat packet");
            }
        }
    }

    fn poll_http(&mut self, now_secs: f64) -> Result<usize, MasterError> {
        let mut ready = Vec::new();
        {
            let Some(bridge) = self.http.as_ref() else {
                return Ok(0);
            };
            for _ in 0..MAX_HTTP_DISPATCH_PER_STEP {
                match bridge.req_rx.try_recv() {
                    Ok(item) => ready.push(item),
                    Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }
        let count = ready.len();
        for item in ready {
            let reply = self.dispatch_http_request(&item, now_secs);
            let _ = item.reply_tx.try_send(reply);
        }
        Ok(count)
    }

    fn dispatch_http_request(&mut self, item: &HttpWorkItem, now_secs: f64) -> HttpReply {
        let method = item.method.as_str();
        let path = item.path.as_str();
        let query = item.query.as_deref();
        if path == "/servers" {
            return if method == "GET" {
                HttpReply::new(
                    "200 OK",
                    "application/json; charset=utf-8",
                    None,
                    self.registry.to_json(now_secs),
                )
            } else {
                HttpReply::new(
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    Some("Allow: GET\r\n"),
                    "Method Not Allowed\n",
                )
            };
        }
        if path == "/lobbies" || path.starts_with("/lobbies/") {
            return self.handle_lobby_http(
                method,
                path,
                query,
                item.header_token.as_deref(),
                item.peer_ip,
                &item.body,
                now_secs,
            );
        }
        HttpReply::new(
            "404 Not Found",
            "text/plain; charset=utf-8",
            None,
            "Not Found\n",
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_lobby_http(
        &mut self,
        method: &str,
        path: &str,
        query: Option<&str>,
        header_token: Option<&str>,
        peer_ip: IpAddr,
        body: &[u8],
        now_secs: f64,
    ) -> HttpReply {
        if path == "/lobbies" {
            return match method {
                "GET" => HttpReply::new(
                    "200 OK",
                    "application/json; charset=utf-8",
                    None,
                    self.lobbies.list_json(now_secs),
                ),
                "POST" => match self.lobbies.upsert_from_json_with_ip_and_signal_token(
                    body,
                    header_token,
                    Some(peer_ip),
                    now_secs,
                ) {
                    Ok((info, sig_tok)) => HttpReply::new(
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        info.to_json_with_signal_token(&sig_tok),
                    ),
                    Err(LobbyError::Forbidden) => HttpReply::new(
                        "403 Forbidden",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby owner token missing or wrong\"}",
                    ),
                    Err(LobbyError::TooManyForIp) => HttpReply::new(
                        "429 Too Many Requests",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"too many lobby rooms from this IP\"}",
                    ),
                    Err(LobbyError::CapacityReached) => HttpReply::new(
                        "503 Service Unavailable",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby capacity reached\"}",
                    ),
                    Err(err) => HttpReply::new(
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        None,
                        format!("{{\"error\":\"{err}\"}}"),
                    ),
                },
                _ => HttpReply::new(
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    Some("Allow: GET, POST\r\n"),
                    "Method Not Allowed\n",
                ),
            };
        }

        let rest = path.strip_prefix("/lobbies/").unwrap_or("");
        if let Some(room) = rest.strip_suffix("/signal") {
            let query_token = query
                .map(crate::lobbies::token_from_query)
                .filter(|t| !t.is_empty());
            let effective_token = header_token.or(query_token);
            return match method {
                "POST" => match self.lobbies.push_signal_from_json_with_token(
                    room,
                    body,
                    effective_token,
                    now_secs,
                ) {
                    Ok(sig) => HttpReply::new(
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        sig.to_json(),
                    ),
                    Err(LobbyError::Forbidden) => HttpReply::new(
                        "403 Forbidden",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby signal token missing or wrong\"}",
                    ),
                    Err(LobbyError::NotFound) => HttpReply::new(
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby room not found\"}",
                    ),
                    Err(err) => HttpReply::new(
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        None,
                        format!("{{\"error\":\"{err}\"}}"),
                    ),
                },
                "GET" => {
                    let (since_id, target) = parse_signal_query(query.unwrap_or(""));
                    match self.lobbies.poll_signals_with_token(
                        room,
                        since_id,
                        target.as_deref(),
                        effective_token,
                        now_secs,
                    ) {
                        Ok(sigs) => HttpReply::new(
                            "200 OK",
                            "application/json; charset=utf-8",
                            None,
                            LobbyRegistry::signals_to_json(&sigs),
                        ),
                        Err(LobbyError::Forbidden) => HttpReply::new(
                            "403 Forbidden",
                            "application/json; charset=utf-8",
                            None,
                            "{\"error\":\"lobby signal token missing or wrong\"}",
                        ),
                        Err(LobbyError::NotFound) => HttpReply::new(
                            "404 Not Found",
                            "application/json; charset=utf-8",
                            None,
                            "{\"error\":\"lobby room not found\"}",
                        ),
                        Err(err) => HttpReply::new(
                            "400 Bad Request",
                            "application/json; charset=utf-8",
                            None,
                            format!("{{\"error\":\"{err}\"}}"),
                        ),
                    }
                }
                _ => HttpReply::new(
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    Some("Allow: GET, POST\r\n"),
                    "Method Not Allowed\n",
                ),
            };
        }

        match method {
            "GET" => match self.lobbies.get(rest, now_secs) {
                Some(info) => HttpReply::new(
                    "200 OK",
                    "application/json; charset=utf-8",
                    None,
                    info.to_json(),
                ),
                None => HttpReply::new(
                    "404 Not Found",
                    "application/json; charset=utf-8",
                    None,
                    "{\"error\":\"lobby room not found\"}",
                ),
            },
            "DELETE" => {
                // SEC-19: prefer `X-Lobby-Token` / `Authorization: Bearer` header over URL `?token=`.
                let token = header_token
                    .unwrap_or_else(|| crate::lobbies::token_from_query(query.unwrap_or("")));
                match self.lobbies.remove(rest, token) {
                    Ok(()) => HttpReply::new(
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        "{\"deleted\":true}",
                    ),
                    Err(LobbyError::Forbidden) => HttpReply::new(
                        "403 Forbidden",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby owner token missing or wrong\"}",
                    ),
                    Err(_) => HttpReply::new(
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby room not found\"}",
                    ),
                }
            }
            _ => HttpReply::new(
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                Some("Allow: GET, DELETE\r\n"),
                "Method Not Allowed\n",
            ),
        }
    }
}

fn resolve_cors_header(origin: Option<&str>, allowed_origins: &[String]) -> Option<String> {
    let orig = origin?.trim();
    if orig.is_empty() || orig.contains('\r') || orig.contains('\n') {
        return None;
    }
    if allowed_origins.iter().any(|allowed| allowed == orig) {
        Some(format!(
            "Access-Control-Allow-Origin: {orig}\r\nVary: Origin\r\n"
        ))
    } else {
        None
    }
}

fn run_http_worker(
    mut stream: TcpStream,
    peer_ip: IpAddr,
    req_tx: &mpsc::SyncSender<HttpWorkItem>,
    allowed_origins: &[String],
) {
    let deadline = Instant::now() + HTTP_CONNECTION_DEADLINE;
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(HTTP_CONNECTION_DEADLINE));
    let _ = stream.set_write_timeout(Some(HTTP_CONNECTION_DEADLINE));

    let mut buf = [0u8; MAX_HTTP_REQUEST_BYTES];
    let mut total = 0usize;
    let mut header_end = None;

    while total < MAX_HTTP_REQUEST_BYTES {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if let Some(pos) = find_http_header_end(&buf[..total]) {
                    header_end = Some(pos);
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                break;
            }
            Err(_) => return,
        }
    }

    let Some(head_end) = header_end else {
        if total == MAX_HTTP_REQUEST_BYTES {
            write_http_response_with_deadline(
                &mut stream,
                deadline,
                None,
                "413 Payload Too Large",
                "text/plain; charset=utf-8",
                None,
                "Request headers too large\n",
            );
        } else {
            write_http_response_with_deadline(
                &mut stream,
                deadline,
                None,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                None,
                "Incomplete HTTP request\n",
            );
        }
        return;
    };

    let Ok(raw_req) = std::str::from_utf8(&buf[..head_end]) else {
        write_http_response_with_deadline(
            &mut stream,
            deadline,
            None,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            None,
            "Invalid UTF-8 request\n",
        );
        return;
    };

    let mut lines = raw_req.lines();
    let Some(request_line) = lines.next() else {
        write_http_response_with_deadline(
            &mut stream,
            deadline,
            None,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            None,
            "Empty request\n",
        );
        return;
    };

    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        write_http_response_with_deadline(
            &mut stream,
            deadline,
            None,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            None,
            "Malformed request line\n",
        );
        return;
    };

    if !version.starts_with("HTTP/1.") {
        write_http_response_with_deadline(
            &mut stream,
            deadline,
            None,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            None,
            "Unsupported HTTP version\n",
        );
        return;
    }

    let mut content_len: Option<usize> = None;
    let mut header_token: Option<String> = None;
    let mut req_origin: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("transfer-encoding") {
                write_http_response_with_deadline(
                    &mut stream,
                    deadline,
                    None,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    None,
                    "Transfer-Encoding not supported\n",
                );
                return;
            }
            if key.eq_ignore_ascii_case("content-length") {
                // SEC-19: reject duplicate Content-Length headers.
                if content_len.is_some() {
                    write_http_response_with_deadline(
                        &mut stream,
                        deadline,
                        None,
                        "400 Bad Request",
                        "text/plain; charset=utf-8",
                        None,
                        "Duplicate Content-Length\n",
                    );
                    return;
                }
                let Ok(parsed) = val.parse::<usize>() else {
                    write_http_response_with_deadline(
                        &mut stream,
                        deadline,
                        None,
                        "400 Bad Request",
                        "text/plain; charset=utf-8",
                        None,
                        "Invalid Content-Length\n",
                    );
                    return;
                };
                if parsed > MAX_HTTP_BODY_BYTES {
                    write_http_response_with_deadline(
                        &mut stream,
                        deadline,
                        None,
                        "413 Payload Too Large",
                        "text/plain; charset=utf-8",
                        None,
                        "Request body too large\n",
                    );
                    return;
                }
                content_len = Some(parsed);
            } else if key.eq_ignore_ascii_case("origin") && !val.is_empty() {
                req_origin = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("x-lobby-token") && !val.is_empty() {
                header_token = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("authorization")
                && header_token.is_none()
                && let Some(bearer) = val
                    .strip_prefix("Bearer ")
                    .or_else(|| val.strip_prefix("bearer "))
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
            {
                header_token = Some(bearer.to_string());
            }
        }
    }
    let cors_hdr = resolve_cors_header(req_origin.as_deref(), allowed_origins);
    let content_len = content_len.unwrap_or(0);

    let mut body = Vec::with_capacity(content_len);
    let leftover = &buf[head_end..total];
    if leftover.len() >= content_len {
        body.extend_from_slice(&leftover[..content_len]);
    } else {
        body.extend_from_slice(leftover);
        let mut chunk = [0u8; 1024];
        while body.len() < content_len {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                write_http_response_with_deadline(
                    &mut stream,
                    deadline,
                    cors_hdr.as_deref(),
                    "408 Request Timeout",
                    "text/plain; charset=utf-8",
                    None,
                    "Request body timeout\n",
                );
                return;
            };
            if remaining.is_zero() {
                write_http_response_with_deadline(
                    &mut stream,
                    deadline,
                    cors_hdr.as_deref(),
                    "408 Request Timeout",
                    "text/plain; charset=utf-8",
                    None,
                    "Request body timeout\n",
                );
                return;
            }
            let _ = stream.set_read_timeout(Some(remaining));
            let want = (content_len - body.len()).min(chunk.len());
            match stream.read(&mut chunk[..want]) {
                Ok(0) => {
                    write_http_response_with_deadline(
                        &mut stream,
                        deadline,
                        cors_hdr.as_deref(),
                        "400 Bad Request",
                        "text/plain; charset=utf-8",
                        None,
                        "Truncated request body\n",
                    );
                    return;
                }
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(_) => {
                    write_http_response_with_deadline(
                        &mut stream,
                        deadline,
                        cors_hdr.as_deref(),
                        "408 Request Timeout",
                        "text/plain; charset=utf-8",
                        None,
                        "Truncated request body\n",
                    );
                    return;
                }
            }
        }
    }

    if method == "OPTIONS" {
        let extra = cors_hdr.as_ref().map(|_| {
            "Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization, X-Lobby-Token\r\n"
        });
        write_http_response_with_deadline(
            &mut stream,
            deadline,
            cors_hdr.as_deref(),
            "204 No Content",
            "text/plain; charset=utf-8",
            extra,
            "",
        );
        return;
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (target.to_string(), None),
    };
    let (reply_tx, reply_rx) = mpsc::sync_channel::<HttpReply>(1);
    let item = HttpWorkItem {
        method: method.to_string(),
        path,
        query,
        header_token,
        peer_ip,
        body,
        reply_tx,
    };
    if req_tx.try_send(item).is_err() {
        write_http_response_with_deadline(
            &mut stream,
            deadline,
            cors_hdr.as_deref(),
            "503 Service Unavailable",
            "text/plain; charset=utf-8",
            None,
            "HTTP request queue full\n",
        );
        return;
    }
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return;
    };
    if remaining.is_zero() {
        return;
    }
    match reply_rx.recv_timeout(remaining) {
        Ok(reply) => write_http_response_with_deadline(
            &mut stream,
            deadline,
            cors_hdr.as_deref(),
            reply.status,
            reply.content_type,
            reply.extra_headers,
            &reply.body,
        ),
        Err(_) => write_http_response_with_deadline(
            &mut stream,
            deadline,
            cors_hdr.as_deref(),
            "503 Service Unavailable",
            "text/plain; charset=utf-8",
            None,
            "Request dispatch timeout\n",
        ),
    }
}

fn parse_signal_query(query: &str) -> (u64, Option<String>) {
    let mut since = 0u64;
    let mut target = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "since"
                && let Ok(parsed) = v.parse::<u64>()
            {
                since = parsed;
            } else if k == "to" && !v.is_empty() {
                target = Some(v.to_string());
            }
        }
    }
    (since, target)
}

fn find_http_header_end(buf: &[u8]) -> Option<usize> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos + 4);
    }
    buf.windows(2).position(|w| w == b"\n\n").map(|pos| pos + 2)
}

/// Writes an HTTP response bounded strictly by the connection's remaining `deadline` (`SEC-17`).
/// If the deadline has already elapsed, drops without writing so no connection can overshoot
/// `HTTP_CONNECTION_DEADLINE`.
fn write_http_response_with_deadline(
    stream: &mut TcpStream,
    deadline: Instant,
    cors_header: Option<&str>,
    status: &str,
    content_type: &str,
    extra_headers: Option<&str>,
    body: &str,
) {
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return;
    };
    if remaining.is_zero() {
        return;
    }
    let _ = stream.set_write_timeout(Some(remaining));
    let cors = cors_header.unwrap_or("");
    let extra = extra_headers.unwrap_or("");
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{cors}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddrV4;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use crate::client::query_master_servers;
    use crate::protocol::{
        REGION_ALL, encode_heartbeat_challenge_request, encode_heartbeat_shutdown,
        encode_heartbeat_update, parse_heartbeat_challenge,
    };

    fn http_get(addr: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut out = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                Err(e)
                    if !out.is_empty()
                        && matches!(
                            e.kind(),
                            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                        ) =>
                {
                    break;
                }
                Err(e) => panic!("http_get read failed: {e}"),
            }
        }
        String::from_utf8(out).unwrap()
    }

    fn register_udp_server(
        master: SocketAddr,
        gamedir: &str,
        map: &str,
        players: &str,
        extra: &[(&str, &str)],
    ) -> (UdpSocket, SocketAddrV4, u32) {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let local_v4 = match sock.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };

        sock.send_to(&encode_heartbeat_challenge_request(), master)
            .unwrap();
        let mut buf = [0u8; 128];
        let (n, _) = sock.recv_from(&mut buf).unwrap();
        let ch = parse_heartbeat_challenge(&buf[..n]).unwrap();
        let ch_str = ch.to_string();

        let mut fields = vec![
            ("protocol", "48"),
            ("challenge", ch_str.as_str()),
            ("gamedir", gamedir),
            ("map", map),
            ("players", players),
            ("max", "32"),
            ("bots", "0"),
            ("type", "d"),
            ("password", "0"),
            ("os", "l"),
            ("secure", "1"),
            ("region", "3"),
        ];
        fields.extend_from_slice(extra);
        let pkt = encode_heartbeat_update(&fields);
        sock.send_to(&pkt, master).unwrap();

        (sock, local_v4, ch)
    }

    fn wait_until(mut pred: impl FnMut() -> bool) {
        for _ in 0..200 {
            if pred() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition not satisfied within timeout");
    }

    #[test]
    fn end_to_end_heartbeat_paginated_query_http_shutdown_and_ttl() {
        let config = MasterConfig {
            udp_addr: "127.0.0.1:0".parse().unwrap(),
            http_addr: Some("127.0.0.1:0".parse().unwrap()),
            ttl_secs: 300.0,
            max_entries: 128,
            max_challenges: 128,
            max_per_page: 2,
            allowed_origins: vec!["https://play.example".to_string()],
        };
        let mut server = MasterServer::bind(config).unwrap();
        let udp_addr = server.udp_addr();
        let http_addr = server.http_addr().unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let sim_now = Arc::new(AtomicU64::new(100.0_f64.to_bits()));
        let stop_bg = Arc::clone(&stop);
        let now_bg = Arc::clone(&sim_now);

        let handle = std::thread::spawn(move || {
            server
                .run_until(
                    || stop_bg.load(Ordering::Acquire),
                    || f64::from_bits(now_bg.load(Ordering::Acquire)),
                    Duration::from_millis(2),
                )
                .unwrap();
        });

        // Register 3 cstrike/de_dust2 servers (will span 2 pages with max_per_page = 2)
        // plus 1 czero server.
        let (sock1, addr1, _) = register_udp_server(udp_addr, "cstrike", "de_dust2", "10", &[]);
        let (_sock2, addr2, _) = register_udp_server(udp_addr, "cstrike", "de_dust2", "5", &[]);
        let (_sock3, addr3, _) = register_udp_server(udp_addr, "cstrike", "de_dust2", "1", &[]);
        let (_sock4, addr4, _) = register_udp_server(udp_addr, "czero", "de_inferno", "2", &[]);

        wait_until(|| {
            query_master_servers(udp_addr, REGION_ALL, "", Duration::from_secs(1))
                .map(|v| v.len() == 4)
                .unwrap_or(false)
        });

        // Filtered + paginated 0x31 query through client::query_master_servers.
        let mut expected_cstrike = vec![addr1, addr2, addr3];
        expected_cstrike.sort();
        let got_cstrike = query_master_servers(
            udp_addr,
            3,
            "\\gamedir\\cstrike\\map\\de_dust2\\empty\\1\\full\\1",
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(got_cstrike, expected_cstrike);

        // GET /servers returns HTTP 200 JSON with configured Origin echoed (never wildcard `*`).
        let resp = http_get(
            http_addr,
            "GET /servers HTTP/1.1\r\nHost: localhost\r\nOrigin: https://play.example\r\nConnection: close\r\n\r\n",
        );
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
        assert!(resp.contains("Access-Control-Allow-Origin: https://play.example\r\n"));
        assert!(resp.contains("Vary: Origin\r\n"));
        assert!(!resp.contains("Access-Control-Allow-Origin: *"));
        assert!(resp.contains("Content-Type: application/json; charset=utf-8\r\n"));
        let (_, body) = resp.split_once("\r\n\r\n").unwrap();
        assert!(body.contains(&addr1.to_string()));
        assert!(body.contains(&addr4.to_string()));
        assert!(body.contains("\"gamedir\":\"cstrike\""));
        assert!(body.contains("\"gamedir\":\"czero\""));

        // Unlisted Origin receives NO Access-Control-Allow-Origin header.
        let evil_resp = http_get(
            http_addr,
            "GET /servers HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n",
        );
        assert!(evil_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{evil_resp}");
        assert!(!evil_resp.contains("Access-Control-Allow-Origin"));

        // 405 Method Not Allowed on POST /servers, 404 on unknown route, 413 on oversized header.
        let resp_405 = http_get(
            http_addr,
            "POST /servers HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(resp_405.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));

        let resp_404 = http_get(
            http_addr,
            "GET /unknown HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(resp_404.starts_with("HTTP/1.1 404 Not Found\r\n"));

        let huge_req = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(5000));
        let resp_413 = http_get(http_addr, &huge_req);
        assert!(resp_413.starts_with("HTTP/1.1 413 Payload Too Large\r\n"));

        // GAP-045: `b\n` from a stranger's address is ignored.
        let stranger = UdpSocket::bind("127.0.0.1:0").unwrap();
        stranger
            .send_to(&encode_heartbeat_shutdown(), udp_addr)
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            query_master_servers(udp_addr, REGION_ALL, "", Duration::from_secs(1))
                .unwrap()
                .contains(&addr1),
            "a shutdown from another address must not remove the server"
        );
        // Shutdown server 1 via `b\n` from its own address.
        sock1
            .send_to(&encode_heartbeat_shutdown(), udp_addr)
            .unwrap();
        wait_until(|| {
            query_master_servers(udp_addr, REGION_ALL, "", Duration::from_secs(1))
                .map(|v| v.len() == 3 && !v.contains(&addr1))
                .unwrap_or(false)
        });

        // Advance simulated clock past 300.0s TTL -> all remaining entries expire.
        sim_now.store(405.0_f64.to_bits(), Ordering::Release);
        wait_until(|| {
            query_master_servers(udp_addr, REGION_ALL, "", Duration::from_secs(1))
                .map(|v| v.is_empty())
                .unwrap_or(false)
        });

        let empty_http = http_get(
            http_addr,
            "GET /servers HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, empty_body) = empty_http.split_once("\r\n\r\n").unwrap();
        assert_eq!(empty_body, "[]");

        // /lobbies registration, listing, capability-protected signaling, and deletion.
        let lobby_body = r#"{"room":"alpha","host":"127.0.0.1","port":27016,"map":"de_dust2","players":2,"max_players":16,"mode":"ws","owner_token":"alpha-owner-secret-0001"}"#;
        let create_lobby = http_get(
            http_addr,
            &format!(
                "POST /lobbies HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
                lobby_body.len(),
                lobby_body
            ),
        );
        assert!(
            create_lobby.starts_with("HTTP/1.1 200 OK\r\n"),
            "{create_lobby}"
        );
        assert!(create_lobby.contains("?join=127.0.0.1:27016&room=alpha"));
        let sig_prefix = "\"signal_token\":\"";
        let tok_start = create_lobby
            .find(sig_prefix)
            .expect("POST /lobbies must return auto-generated signal_token")
            + sig_prefix.len();
        let tok_end = create_lobby[tok_start..].find('"').unwrap() + tok_start;
        let auto_sig_tok = &create_lobby[tok_start..tok_end];
        assert!(auto_sig_tok.len() >= 16);

        let list_lobbies = http_get(
            http_addr,
            "GET /lobbies HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(list_lobbies.contains("\"room\":\"alpha\""));
        assert!(
            !list_lobbies.contains(auto_sig_tok),
            "GET /lobbies must never leak signal_token"
        );

        let sig_body = r#"{"from":"host","to":"guest","kind":"offer","payload":"sdp-offer"}"#;
        let unauth_push = http_get(
            http_addr,
            &format!(
                "POST /lobbies/alpha/signal HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
                sig_body.len(),
                sig_body
            ),
        );
        assert!(
            unauth_push.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "unauthenticated signaling must fail: {unauth_push}"
        );
        let push_sig = http_get(
            http_addr,
            &format!(
                "POST /lobbies/alpha/signal HTTP/1.1\r\nHost: localhost\r\nX-Lobby-Token: {auto_sig_tok}\r\nContent-Length: {}\r\n\r\n{}",
                sig_body.len(),
                sig_body
            ),
        );
        assert!(push_sig.starts_with("HTTP/1.1 200 OK\r\n"), "{push_sig}");

        let poll_sig = http_get(
            http_addr,
            &format!(
                "GET /lobbies/alpha/signal?since=0&to=guest HTTP/1.1\r\nHost: localhost\r\nX-Lobby-Token: {auto_sig_tok}\r\n\r\n"
            ),
        );
        assert!(poll_sig.contains("sdp-offer"));

        // GAP-045: another party can neither overwrite nor delete the room.
        let steal_body =
            r#"{"room":"alpha","host":"6.6.6.6","port":1,"owner_token":"someone-else-secret-99"}"#;
        let steal = http_get(
            http_addr,
            &format!(
                "POST /lobbies HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
                steal_body.len(),
                steal_body
            ),
        );
        assert!(steal.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{steal}");
        let del_anon = http_get(
            http_addr,
            "DELETE /lobbies/alpha HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(
            del_anon.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{del_anon}"
        );
        let del_lobby = http_get(
            http_addr,
            "DELETE /lobbies/alpha?token=alpha-owner-secret-0001 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(del_lobby.contains("\"deleted\":true"));

        stop.store(true, Ordering::Release);
        handle.join().unwrap();
    }

    #[test]
    fn sec_16_17_19_udp_cursor_cap_nonblocking_slowloris_strict_cors_and_tokens() {
        let config = MasterConfig {
            udp_addr: "127.0.0.1:0".parse().unwrap(),
            http_addr: Some("127.0.0.1:0".parse().unwrap()),
            ttl_secs: 300.0,
            max_entries: 128,
            max_challenges: 128,
            max_per_page: 200,
            allowed_origins: Vec::new(),
        };
        let mut server = MasterServer::bind(config).unwrap();
        let udp_addr = server.udp_addr();
        let http_addr = server.http_addr().unwrap();

        // Populate 50 servers from distinct IPs directly in the registry.
        for i in 1..=50u8 {
            let s = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, i), 27015);
            let ch = server.registry_mut().issue_challenge(s, 10.0);
            let upd = encode_heartbeat_update(&[
                ("protocol", "48"),
                ("challenge", &ch.to_string()),
                ("gamedir", "cstrike"),
                ("map", "de_dust2"),
            ]);
            server
                .registry_mut()
                .handle_heartbeat(s, &upd, 10.0)
                .unwrap();
        }

        // SEC-16: empty-cursor 4-byte amplification packet is ignored; BOTH `0.0.0.0:0` AND
        // spoofed non-zero cursor `0.0.0.1:0` are uniformly capped to UNVERIFIED_MAX_PER_PAGE
        // (no 1-byte `0.0.0.1:0` bypass); and flooding 0x31 is rate-limited.
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(80)))
            .unwrap();
        sock.send_to(&[MASTER_QUERY_OPCODE, REGION_ALL, 0, 0], udp_addr)
            .unwrap();
        server.step(10.0).unwrap();
        let mut buf = [0u8; 2048];
        assert!(
            sock.recv_from(&mut buf).is_err(),
            "empty cursor 0x31 must be rejected"
        );

        let bypass_q = crate::protocol::encode_query_request(REGION_ALL, "0.0.0.1:0", "");
        sock.send_to(&bypass_q, udp_addr).unwrap();
        server.step(10.0).unwrap();
        let (n, _) = sock.recv_from(&mut buf).unwrap();
        let (addrs, has_more) = crate::protocol::parse_query_reply(&buf[..n]).unwrap();
        assert_eq!(
            addrs.len(),
            UNVERIFIED_MAX_PER_PAGE,
            "0.0.0.1:0 cursor must NOT bypass unverified page cap"
        );
        assert!(has_more);
        assert!(n <= 90, "reply must stay compact (<= 90 B), got {n}");

        let valid_q = crate::protocol::encode_query_request(REGION_ALL, "0.0.0.0:0", "");
        let mut replies = 1usize; // already consumed 1 token above
        for _ in 0..30 {
            sock.send_to(&valid_q, udp_addr).unwrap();
            server.step(10.0).unwrap();
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                replies += 1;
                let (addrs, _) = crate::protocol::parse_query_reply(&buf[..n]).unwrap();
                assert_eq!(addrs.len(), UNVERIFIED_MAX_PER_PAGE);
            }
        }
        assert!(
            replies <= 16,
            "0x31 query burst must be rate-limited to <= 16, got {replies}"
        );

        // SEC-19: strict default CORS omits Access-Control-Allow-Origin, duplicate Content-Length
        // is rejected with 400, auto-generated signal_token is required, and header auth works.
        let dup_thread = std::thread::spawn(move || {
            let r0 = http_get(
                http_addr,
                "GET /servers HTTP/1.1\r\nHost: localhost\r\nOrigin: https://any.example\r\n\r\n",
            );
            let r1 = http_get(
                http_addr,
                "POST /lobbies HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            );
            let body = r#"{"room":"secroom","host":"127.0.0.1","port":27016,"owner_token":"owner-secret-token-1234"}"#;
            let r2 = http_get(
                http_addr,
                &format!(
                    "POST /lobbies HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                ),
            );
            let r3 = http_get(
                http_addr,
                "GET /lobbies/secroom/signal?since=0 HTTP/1.1\r\nHost: localhost\r\n\r\n",
            );
            let prefix = "\"signal_token\":\"";
            let start = r2.find(prefix).unwrap() + prefix.len();
            let end = r2[start..].find('"').unwrap() + start;
            let sig_tok = &r2[start..end];
            let r4 = http_get(
                http_addr,
                &format!(
                    "GET /lobbies/secroom/signal?since=0 HTTP/1.1\r\nHost: localhost\r\nX-Lobby-Token: {sig_tok}\r\n\r\n"
                ),
            );
            let r5 = http_get(
                http_addr,
                "DELETE /lobbies/secroom HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer owner-secret-token-1234\r\n\r\n",
            );
            (r0, r1, r2, r3, r4, r5)
        });
        for _ in 0..100 {
            server.step(20.0).unwrap();
            if dup_thread.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (r0, r1, r2, r3, r4, r5) = dup_thread.join().unwrap();
        assert!(!r0.contains("Access-Control-Allow-Origin"), "{r0}");
        assert!(r1.starts_with("HTTP/1.1 400 Bad Request"), "{r1}");
        assert!(r2.starts_with("HTTP/1.1 200 OK"), "{r2}");
        assert!(r3.starts_with("HTTP/1.1 403 Forbidden"), "{r3}");
        assert!(r4.starts_with("HTTP/1.1 200 OK"), "{r4}");
        assert!(r5.contains("\"deleted\":true"), "{r5}");

        // SEC-17: Multiple Slowloris HTTP trickle connections NEVER block MasterServer::step() or
        // UDP 0x31 query serving because HTTP runs on isolated worker threads.
        let mut slow_threads = Vec::new();
        for _ in 0..4 {
            slow_threads.push(std::thread::spawn(move || {
                let mut s = TcpStream::connect(http_addr).unwrap();
                for _ in 0..8 {
                    if s.write_all(b"G").is_err() {
                        break;
                    }
                    let _ = s.flush();
                    std::thread::sleep(Duration::from_millis(60));
                }
            }));
        }
        std::thread::sleep(Duration::from_millis(30));
        // Send a UDP query while 4 Slowloris HTTP sockets are actively trickling!
        sock.send_to(&valid_q, udp_addr).unwrap();
        let t0 = Instant::now();
        server.step(30.0).unwrap();
        let step_elapsed = t0.elapsed();
        assert!(
            step_elapsed < Duration::from_millis(50),
            "Slowloris HTTP clients must NEVER stall UDP step(), took {step_elapsed:?}"
        );
        let (n, _) = sock
            .recv_from(&mut buf)
            .expect("UDP query must be answered immediately despite active Slowloris HTTP");
        assert!(n > 6);
        for t in slow_threads {
            let _ = t.join();
        }
    }
}
