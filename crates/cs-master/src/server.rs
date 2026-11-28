//! Non-blocking UDP + optional HTTP/1.1 GoldSrc Master Server.

use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use crate::lobbies::{LobbyError, LobbyRegistry};
use crate::protocol::{MASTER_QUERY_OPCODE, MasterError, encode_query_reply, parse_query_request};
use crate::registry::{
    DEFAULT_MAX_CHALLENGES, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_PER_PAGE, DEFAULT_TTL_SECS,
    MasterFilter, MasterRegistry,
};

const MAX_UDP_DATAGRAMS_PER_STEP: usize = 256;
const MAX_HTTP_ACCEPTS_PER_STEP: usize = 16;
const MAX_HTTP_REQUEST_BYTES: usize = 4096;
const MAX_HTTP_BODY_BYTES: usize = 8192;
/// Absolute per-connection HTTP deadline (`SEC-17`): prevents Slowloris 1-byte trickling from
/// blocking the single-threaded master loop.
const HTTP_CONNECTION_DEADLINE: Duration = Duration::from_millis(250);
/// Maximum cumulative time spent in `poll_http` per `step()` so UDP handling is never starved.
const HTTP_STEP_BUDGET: Duration = Duration::from_millis(300);
/// Maximum server entries returned on an unverified first-page (`0.0.0.0:0` cursor) `0x31` query
/// (`SEC-16`), bounding reflection amplification; subsequent cursor pages use `max_per_page`.
const FIRST_PAGE_MAX_ENTRIES: usize = 16;
const UDP_LIMITER_MAX_IPS: usize = 4096;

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
        }
    }
}

/// GoldSrc Master Server handling `0x31` queries, heartbeats, and an optional HTTP JSON endpoint.
pub struct MasterServer {
    udp: UdpSocket,
    udp_addr: SocketAddr,
    http: Option<TcpListener>,
    http_addr: Option<SocketAddr>,
    registry: MasterRegistry,
    lobbies: LobbyRegistry,
    max_per_page: usize,
    query_limiter: UdpRateLimiter,
    heartbeat_limiter: UdpRateLimiter,
}

impl MasterServer {
    /// Bind the UDP socket and optional HTTP/1.1 TCP listener in non-blocking mode.
    pub fn bind(config: MasterConfig) -> Result<Self, MasterError> {
        let udp = UdpSocket::bind(config.udp_addr)?;
        udp.set_nonblocking(true)?;
        let udp_addr = udp.local_addr()?;

        let (http, http_addr) = match config.http_addr {
            Some(addr) => {
                let listener = TcpListener::bind(addr)?;
                listener.set_nonblocking(true)?;
                let local = listener.local_addr()?;
                (Some(listener), Some(local))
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
            query_limiter: UdpRateLimiter::new(32.0, 8.0, 200.0, 100.0),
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
            match parse_query_request(data).and_then(|req| {
                Ok((
                    req.cursor,
                    req.is_start_cursor(),
                    MasterFilter::parse(req.region, &req.filter)?,
                ))
            }) {
                Ok((cursor, is_first_page, filter)) => {
                    // SEC-16: cap unverified first-page (`0.0.0.0:0`) query size to limit
                    // amplification; paginated continuation queries use `self.max_per_page`.
                    let page_limit = if is_first_page {
                        self.max_per_page.min(FIRST_PAGE_MAX_ENTRIES)
                    } else {
                        self.max_per_page
                    };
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
        let Some(listener) = self.http.as_ref() else {
            return Ok(0);
        };

        let step_start = Instant::now();
        let mut accepted = Vec::new();
        for _ in 0..MAX_HTTP_ACCEPTS_PER_STEP {
            match listener.accept() {
                Ok((stream, peer)) => accepted.push((stream, peer)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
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
                Err(e) => return Err(MasterError::Io(e)),
            }
        }
        let mut count = 0usize;
        for (stream, peer) in accepted {
            if step_start.elapsed() >= HTTP_STEP_BUDGET {
                // Drop remaining accepted sockets instead of starving UDP processing.
                break;
            }
            count += 1;
            self.handle_http_connection(stream, peer.ip(), now_secs);
        }
        Ok(count)
    }

    fn handle_http_connection(&mut self, mut stream: TcpStream, peer_ip: IpAddr, now_secs: f64) {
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
                write_http_response(
                    &mut stream,
                    "413 Payload Too Large",
                    "text/plain; charset=utf-8",
                    None,
                    "Request headers too large\n",
                );
            } else {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    None,
                    "Incomplete HTTP request\n",
                );
            }
            return;
        };

        let Ok(raw_req) = std::str::from_utf8(&buf[..head_end]) else {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                None,
                "Invalid UTF-8 request\n",
            );
            return;
        };

        let mut lines = raw_req.lines();
        let Some(request_line) = lines.next() else {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                None,
                "Empty request\n",
            );
            return;
        };

        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(target), Some(version)) =
            (parts.next(), parts.next(), parts.next())
        else {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                None,
                "Malformed request line\n",
            );
            return;
        };

        if !version.starts_with("HTTP/1.") {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                None,
                "Unsupported HTTP version\n",
            );
            return;
        }

        let mut content_len: Option<usize> = None;
        let mut header_token: Option<String> = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("transfer-encoding") {
                    write_http_response(
                        &mut stream,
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
                        write_http_response(
                            &mut stream,
                            "400 Bad Request",
                            "text/plain; charset=utf-8",
                            None,
                            "Duplicate Content-Length\n",
                        );
                        return;
                    }
                    let Ok(parsed) = val.parse::<usize>() else {
                        write_http_response(
                            &mut stream,
                            "400 Bad Request",
                            "text/plain; charset=utf-8",
                            None,
                            "Invalid Content-Length\n",
                        );
                        return;
                    };
                    if parsed > MAX_HTTP_BODY_BYTES {
                        write_http_response(
                            &mut stream,
                            "413 Payload Too Large",
                            "text/plain; charset=utf-8",
                            None,
                            "Request body too large\n",
                        );
                        return;
                    }
                    content_len = Some(parsed);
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
                    write_http_response(
                        &mut stream,
                        "408 Request Timeout",
                        "text/plain; charset=utf-8",
                        None,
                        "Request body timeout\n",
                    );
                    return;
                };
                if remaining.is_zero() {
                    write_http_response(
                        &mut stream,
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
                        write_http_response(
                            &mut stream,
                            "400 Bad Request",
                            "text/plain; charset=utf-8",
                            None,
                            "Truncated request body\n",
                        );
                        return;
                    }
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(_) => {
                        write_http_response(
                            &mut stream,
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

        if let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            let _ = stream.set_write_timeout(Some(rem.max(Duration::from_millis(20))));
        }

        if method == "OPTIONS" {
            write_http_response(
                &mut stream,
                "204 No Content",
                "text/plain; charset=utf-8",
                Some(
                    "Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization, X-Lobby-Token\r\n",
                ),
                "",
            );
            return;
        }

        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (target, None),
        };
        if path == "/servers" {
            if method == "GET" {
                let json = self.registry.to_json(now_secs);
                write_http_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    None,
                    &json,
                );
            } else {
                write_http_response(
                    &mut stream,
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    Some("Allow: GET\r\n"),
                    "Method Not Allowed\n",
                );
            }
        } else if path == "/lobbies" || path.starts_with("/lobbies/") {
            self.handle_lobby_http(
                &mut stream,
                method,
                path,
                query,
                header_token.as_deref(),
                peer_ip,
                &body,
                now_secs,
            );
        } else {
            write_http_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                None,
                "Not Found\n",
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_lobby_http(
        &mut self,
        stream: &mut TcpStream,
        method: &str,
        path: &str,
        query: Option<&str>,
        header_token: Option<&str>,
        peer_ip: IpAddr,
        body: &[u8],
        now_secs: f64,
    ) {
        if path == "/lobbies" {
            match method {
                "GET" => {
                    let json = self.lobbies.list_json(now_secs);
                    write_http_response(
                        stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        &json,
                    );
                }
                "POST" => match self.lobbies.upsert_from_json_with_ip(
                    body,
                    header_token,
                    Some(peer_ip),
                    now_secs,
                ) {
                    Ok(info) => write_http_response(
                        stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        &info.to_json(),
                    ),
                    Err(LobbyError::Forbidden) => write_http_response(
                        stream,
                        "403 Forbidden",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby owner token missing or wrong\"}",
                    ),
                    Err(LobbyError::TooManyForIp) => write_http_response(
                        stream,
                        "429 Too Many Requests",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"too many lobby rooms from this IP\"}",
                    ),
                    Err(LobbyError::CapacityReached) => write_http_response(
                        stream,
                        "503 Service Unavailable",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby capacity reached\"}",
                    ),
                    Err(err) => write_http_response(
                        stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        None,
                        &format!("{{\"error\":\"{err}\"}}"),
                    ),
                },
                _ => write_http_response(
                    stream,
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    Some("Allow: GET, POST\r\n"),
                    "Method Not Allowed\n",
                ),
            }
            return;
        }

        let rest = path.strip_prefix("/lobbies/").unwrap_or("");
        if let Some(room) = rest.strip_suffix("/signal") {
            let query_token = query
                .map(crate::lobbies::token_from_query)
                .filter(|t| !t.is_empty());
            let effective_token = header_token.or(query_token);
            match method {
                "POST" => match self.lobbies.push_signal_from_json_with_token(
                    room,
                    body,
                    effective_token,
                    now_secs,
                ) {
                    Ok(sig) => write_http_response(
                        stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        &sig.to_json(),
                    ),
                    Err(LobbyError::Forbidden) => write_http_response(
                        stream,
                        "403 Forbidden",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby signal token missing or wrong\"}",
                    ),
                    Err(LobbyError::NotFound) => write_http_response(
                        stream,
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby room not found\"}",
                    ),
                    Err(err) => write_http_response(
                        stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        None,
                        &format!("{{\"error\":\"{err}\"}}"),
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
                        Ok(sigs) => write_http_response(
                            stream,
                            "200 OK",
                            "application/json; charset=utf-8",
                            None,
                            &LobbyRegistry::signals_to_json(&sigs),
                        ),
                        Err(LobbyError::Forbidden) => write_http_response(
                            stream,
                            "403 Forbidden",
                            "application/json; charset=utf-8",
                            None,
                            "{\"error\":\"lobby signal token missing or wrong\"}",
                        ),
                        Err(LobbyError::NotFound) => write_http_response(
                            stream,
                            "404 Not Found",
                            "application/json; charset=utf-8",
                            None,
                            "{\"error\":\"lobby room not found\"}",
                        ),
                        Err(err) => write_http_response(
                            stream,
                            "400 Bad Request",
                            "application/json; charset=utf-8",
                            None,
                            &format!("{{\"error\":\"{err}\"}}"),
                        ),
                    }
                }
                _ => write_http_response(
                    stream,
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    Some("Allow: GET, POST\r\n"),
                    "Method Not Allowed\n",
                ),
            }
            return;
        }

        match method {
            "GET" => match self.lobbies.get(rest, now_secs) {
                Some(info) => write_http_response(
                    stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    None,
                    &info.to_json(),
                ),
                None => write_http_response(
                    stream,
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
                    Ok(()) => write_http_response(
                        stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        None,
                        "{\"deleted\":true}",
                    ),
                    Err(LobbyError::Forbidden) => write_http_response(
                        stream,
                        "403 Forbidden",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby owner token missing or wrong\"}",
                    ),
                    Err(_) => write_http_response(
                        stream,
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        None,
                        "{\"error\":\"lobby room not found\"}",
                    ),
                }
            }
            _ => write_http_response(
                stream,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                Some("Allow: GET, DELETE\r\n"),
                "Method Not Allowed\n",
            ),
        }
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

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: Option<&str>,
    body: &str,
) {
    let extra = extra_headers.unwrap_or("");
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

        // GET /servers returns HTTP 200 JSON with CORS header.
        let resp = http_get(
            http_addr,
            "GET /servers HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
        assert!(resp.contains("Access-Control-Allow-Origin: *\r\n"));
        assert!(resp.contains("Content-Type: application/json; charset=utf-8\r\n"));
        let (_, body) = resp.split_once("\r\n\r\n").unwrap();
        assert!(body.contains(&addr1.to_string()));
        assert!(body.contains(&addr4.to_string()));
        assert!(body.contains("\"gamedir\":\"cstrike\""));
        assert!(body.contains("\"gamedir\":\"czero\""));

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

        // /lobbies registration, listing, signaling, and deletion.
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

        let list_lobbies = http_get(
            http_addr,
            "GET /lobbies HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(list_lobbies.contains("\"room\":\"alpha\""));

        let sig_body = r#"{"from":"host","to":"guest","kind":"offer","payload":"sdp-offer"}"#;
        let push_sig = http_get(
            http_addr,
            &format!(
                "POST /lobbies/alpha/signal HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
                sig_body.len(),
                sig_body
            ),
        );
        assert!(push_sig.starts_with("HTTP/1.1 200 OK\r\n"), "{push_sig}");

        let poll_sig = http_get(
            http_addr,
            "GET /lobbies/alpha/signal?since=0&to=guest HTTP/1.1\r\nHost: localhost\r\n\r\n",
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
    fn sec_16_17_19_udp_rate_limits_slowloris_deadline_duplicate_cl_and_header_tokens() {
        let config = MasterConfig {
            udp_addr: "127.0.0.1:0".parse().unwrap(),
            http_addr: Some("127.0.0.1:0".parse().unwrap()),
            ttl_secs: 300.0,
            max_entries: 128,
            max_challenges: 128,
            max_per_page: 200,
        };
        let mut server = MasterServer::bind(config).unwrap();
        let udp_addr = server.udp_addr();
        let http_addr = server.http_addr().unwrap();

        // Populate 30 servers from distinct IPs directly in the registry.
        for i in 1..=30u8 {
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

        // SEC-16: empty-cursor 4-byte amplification packet is ignored; first-page query is capped
        // to FIRST_PAGE_MAX_ENTRIES; and flooding 0x31 is rate-limited.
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

        let valid_q = crate::protocol::encode_query_request(REGION_ALL, "0.0.0.0:0", "");
        let mut replies = 0usize;
        for _ in 0..50 {
            sock.send_to(&valid_q, udp_addr).unwrap();
            server.step(10.0).unwrap();
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                replies += 1;
                let (addrs, has_more) = crate::protocol::parse_query_reply(&buf[..n]).unwrap();
                assert_eq!(addrs.len(), FIRST_PAGE_MAX_ENTRIES);
                assert!(has_more);
            }
        }
        assert!(
            replies <= 32,
            "0x31 query burst must be rate-limited, got {replies}"
        );

        // SEC-19: duplicate Content-Length is rejected with 400 Bad Request, and header token
        // works for DELETE /lobbies/<room> and protected signaling.
        let dup_thread = std::thread::spawn(move || {
            let r1 = http_get(
                http_addr,
                "POST /lobbies HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            );
            let body = r#"{"room":"secroom","host":"127.0.0.1","port":27016,"owner_token":"owner-secret-token-1234","signal_token":"signal-secret-token-5678"}"#;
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
            let r4 = http_get(
                http_addr,
                "GET /lobbies/secroom/signal?since=0 HTTP/1.1\r\nHost: localhost\r\nX-Lobby-Token: signal-secret-token-5678\r\n\r\n",
            );
            let r5 = http_get(
                http_addr,
                "DELETE /lobbies/secroom HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer owner-secret-token-1234\r\n\r\n",
            );
            (r1, r2, r3, r4, r5)
        });
        for _ in 0..50 {
            server.step(20.0).unwrap();
            if dup_thread.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (r1, r2, r3, r4, r5) = dup_thread.join().unwrap();
        assert!(r1.starts_with("HTTP/1.1 400 Bad Request"), "{r1}");
        assert!(r2.starts_with("HTTP/1.1 200 OK"), "{r2}");
        assert!(r3.starts_with("HTTP/1.1 403 Forbidden"), "{r3}");
        assert!(r4.starts_with("HTTP/1.1 200 OK"), "{r4}");
        assert!(r5.contains("\"deleted\":true"), "{r5}");

        // SEC-17: Slowloris 1-byte trickle is terminated by the absolute connection deadline.
        let slow = std::thread::spawn(move || {
            let mut s = TcpStream::connect(http_addr).unwrap();
            for _ in 0..8 {
                if s.write_all(b"G").is_err() {
                    break;
                }
                let _ = s.flush();
                std::thread::sleep(Duration::from_millis(60));
            }
        });
        std::thread::sleep(Duration::from_millis(30));
        let t0 = Instant::now();
        server.step(25.0).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(700),
            "Slowloris connection must abort at absolute deadline, took {elapsed:?}"
        );
        let _ = slow.join();
    }
}
