//! Capability-gated (`permissions = ["http:<host>"]`) non-blocking HTTP/HTTPS POST JSON webhooks.
//!
//! - Enforces strict per-mod host allowlists (`is_host_allowed`), rejecting non-allowlisted
//!   domains, malformed URLs, ASCII whitespace, or control/header-injection characters before any
//!   socket opens.
//! - On native targets, supports both plain `http://` and pure-Rust `https://` via `rustls` +
//!   `webpki-roots` (zero OpenSSL / C dependencies), bounded HTTP/1.1 `Transfer-Encoding: chunked`
//!   and `Content-Length` response decoding, and post-DNS SSRF blocking of loopback, RFC1918
//!   private, link-local/metadata, CGNAT, multicast, unspecified, and IPv4-mapped IPv6 addresses
//!   unless explicitly allowlisted by server-admin configuration.
//! - Executes on a bounded background worker thread (`5s` timeout, `64 KiB` response cap) so the
//!   100 Hz server game tick incurs `0.00 ms` network blocking.
//! - On `wasm32-unknown-unknown`, validates URLs and allowlists synchronously and returns a
//!   structured error because browser WebAssembly sandboxes lack raw TCP/TLS sockets.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Hard per-request socket connect/read/write timeout (`5s`).
pub const WEBHOOK_TIMEOUT_SECS: u64 = 5;
/// Hard response body cap (`64 KiB`).
pub const WEBHOOK_MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Hard response header + chunk framing wire headroom (`16 KiB`).
#[cfg(not(target_arch = "wasm32"))]
const WEBHOOK_WIRE_OVERHEAD_BYTES: usize = 16 * 1024;
/// Hard request body cap (`64 KiB`).
pub const WEBHOOK_MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum queued outbound webhook requests before shedding load.
pub const WEBHOOK_QUEUE_CAPACITY: usize = 64;

/// Parsed and validated HTTP/HTTPS target URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// Validates and parses an outbound webhook URL (`http://host[:port]/path` or `https://...`).
///
/// Rejects ASCII spaces, tabs, DEL, all ASCII control characters (`0x00..=0x20`, `0x7F`), and any
/// Unicode whitespace anywhere in the URL/path/query to prevent HTTP/1.1 request-line smuggling.
pub fn parse_webhook_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    if raw.is_empty() {
        return Err("URL is empty".to_string());
    }
    if raw.bytes().any(|b| b <= 0x20 || b == 0x7F) || raw.chars().any(char::is_whitespace) {
        return Err("URL contains forbidden whitespace or control characters".to_string());
    }

    let (scheme, default_port, rest) = if let Some(r) = raw.strip_prefix("http://") {
        ("http", 80u16, r)
    } else if let Some(r) = raw.strip_prefix("https://") {
        ("https", 443u16, r)
    } else {
        return Err("URL must begin with http:// or https://".to_string());
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => match rest.find('?') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        },
    };
    let path_and_query = if path_and_query.starts_with('?') {
        format!("/{path_and_query}")
    } else {
        path_and_query.to_string()
    };
    if path_and_query.contains('#') {
        return Err("URL fragments (`#`) are not allowed in webhook URLs".to_string());
    }
    if authority.is_empty() || authority.contains('@') {
        return Err("URL authority is empty or contains userinfo".to_string());
    }

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        // Bracketed IPv6 literal: `[::1]` or `[::1]:8443`
        let Some(close_idx) = after_open.find(']') else {
            return Err(format!("unclosed IPv6 bracket in `{authority}`"));
        };
        let ipv6_raw = &after_open[..close_idx];
        let tail = &after_open[close_idx + 1..];
        let parsed_ip: Ipv6Addr = ipv6_raw
            .parse()
            .map_err(|_| format!("invalid IPv6 literal `[{ipv6_raw}]`"))?;
        let port = if tail.is_empty() {
            default_port
        } else if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("invalid port `{p}` in webhook URL"))?
        } else {
            return Err(format!("invalid authority suffix `{tail}`"));
        };
        (parsed_ip.to_string(), port)
    } else {
        let (host_raw, port) = match authority.rsplit_once(':') {
            Some((h, p)) => {
                let parsed_port = p
                    .parse::<u16>()
                    .map_err(|_| format!("invalid port `{p}` in webhook URL"))?;
                (h, parsed_port)
            }
            None => (authority, default_port),
        };
        let host = host_raw.to_ascii_lowercase();
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(format!("invalid hostname `{host_raw}`"));
        }
        (host, port)
    };

    if port == 0 {
        return Err("webhook port 0 is invalid".to_string());
    }

    Ok(ParsedHttpUrl {
        scheme: scheme.to_string(),
        host,
        port,
        path_and_query,
    })
}

/// Returns `true` iff `(host, port)` is explicitly permitted by `allowed_hosts`
/// (exact lowercase host match, or exact `host:port` match; accepts optional `[ipv6]` brackets).
pub fn is_host_allowed(allowed_hosts: &[String], host: &str, port: u16) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let is_ipv6 = normalized.contains(':');
    let host_port = if is_ipv6 {
        format!("[{normalized}]:{port}")
    } else {
        format!("{normalized}:{port}")
    };
    allowed_hosts.iter().any(|allowed| {
        let a = allowed.trim();
        let unbracketed = a.trim_start_matches('[').trim_end_matches(']');
        a.eq_ignore_ascii_case(&normalized)
            || unbracketed.eq_ignore_ascii_case(&normalized)
            || a.eq_ignore_ascii_case(&host_port)
    })
}

/// Returns `true` if `ip` belongs to a non-global SSRF-sensitive range:
/// loopback (`127.0.0.0/8`, `::1`), RFC1918 private (`10/8`, `172.16/12`, `192.168/16`),
/// link-local/cloud metadata (`169.254/16`, `fe80::/10`), CGNAT (`100.64/10`),
/// multicast, unspecified (`0.0.0.0/8`, `::`), reserved/benchmarking ranges, IPv6 ULA (`fc00::/7`),
/// or IPv4-mapped / IPv4-compatible / NAT64 IPv6 equivalents (`::ffff:...`, `64:ff9b::/96`).
pub fn is_forbidden_ssrf_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ssrf_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ssrf_ipv6(v6),
    }
}

fn is_forbidden_ssrf_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    // 0.0.0.0/8 ("this network" / unspecified)
    if a == 0 {
        return true;
    }
    // 127.0.0.0/8 loopback, RFC1918 private, 169.254.0.0/16 link-local/metadata, multicast, broadcast
    if v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
        || v4.is_unspecified()
    {
        return true;
    }
    // 100.64.0.0/10 Shared Address Space (CGNAT, RFC 6598)
    if a == 100 && (b & 0xC0) == 64 {
        return true;
    }
    // 192.0.0.0/24 IETF protocol assignments
    if a == 192 && b == 0 && c == 0 {
        return true;
    }
    // 198.18.0.0/15 network interconnect device benchmark testing
    if a == 198 && (b & 0xFE) == 18 {
        return true;
    }
    // 240.0.0.0/4 reserved for future use
    if a >= 240 {
        return true;
    }
    false
}

fn is_forbidden_ssrf_ipv6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_forbidden_ssrf_ipv4(mapped);
    }
    let segs = v6.segments();
    // Deprecated IPv4-compatible IPv6 (::a.b.c.d)
    if segs[0..6] == [0; 6] {
        let compat = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xFF) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xFF) as u8,
        );
        return is_forbidden_ssrf_ipv4(compat);
    }
    // IPv4-translated IPv6 ::ffff:0:0:0/96 (RFC 2765 SIIT, non-globally reachable)
    if segs[0..4] == [0; 4] && segs[4] == 0xffff && segs[5] == 0 {
        return true;
    }
    // Deprecated 6to4 2002::/16 (RFC 3056 / RFC 7526)
    if segs[0] == 0x2002 {
        return true;
    }
    // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052) and local-use 64:ff9b:1::/48 (RFC 8215)
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0; 4] {
        let embedded = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xFF) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xFF) as u8,
        );
        return is_forbidden_ssrf_ipv4(embedded);
    }
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return true;
    }
    // fc00::/7 Unique Local Address (RFC 4193)
    if (segs[0] & 0xFE00) == 0xFC00 {
        return true;
    }
    // fe80::/10 Link-local unicast
    if (segs[0] & 0xFFC0) == 0xFE80 {
        return true;
    }
    // fec0::/10 Deprecated site-local
    if (segs[0] & 0xFFC0) == 0xFEC0 {
        return true;
    }
    // 100::/64 Discard-only address block (RFC 6666)
    if segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 {
        return true;
    }
    false
}

/// Decodes an HTTP/1.1 `Transfer-Encoding: chunked` body with a strict upper bound of `max_bytes`.
pub fn decode_chunked_body(raw: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        if pos >= raw.len() {
            return Err("truncated chunked transfer-encoding response".to_string());
        }
        let rel_crlf = raw[pos..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "missing CRLF in chunk size line".to_string())?;
        let line_bytes = &raw[pos..pos + rel_crlf];
        pos += rel_crlf + 2;

        let line =
            std::str::from_utf8(line_bytes).map_err(|_| "non-UTF8 chunk size line".to_string())?;
        let size_hex = line.split(';').next().unwrap_or("").trim();
        if size_hex.is_empty() || size_hex.len() > 16 {
            return Err(format!("invalid chunk size `{size_hex}`"));
        }
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid hex chunk size `{size_hex}`"))?;

        if chunk_len == 0 {
            return Ok(out);
        }

        let end = pos
            .checked_add(chunk_len)
            .ok_or_else(|| "chunk length overflow".to_string())?;
        if end > raw.len() {
            // If we already hit the output byte cap we can stop cleanly; otherwise truncated.
            let avail = raw.len().saturating_sub(pos);
            let remaining_cap = max_bytes.saturating_sub(out.len());
            if remaining_cap > 0 && avail >= remaining_cap {
                out.extend_from_slice(&raw[pos..pos + remaining_cap]);
                return Ok(out);
            }
            return Err("truncated chunk payload".to_string());
        }

        let remaining_cap = max_bytes.saturating_sub(out.len());
        let copy_len = chunk_len.min(remaining_cap);
        out.extend_from_slice(&raw[pos..pos + copy_len]);
        pos = end;

        if pos + 2 > raw.len() || &raw[pos..pos + 2] != b"\r\n" {
            return Err("missing trailing CRLF after chunk payload".to_string());
        }
        pos += 2;

        if out.len() >= max_bytes {
            return Ok(out);
        }
    }
}

/// Parses raw HTTP/1.1 response bytes into `(status_code, body_string)`, decoding
/// `Transfer-Encoding: chunked` or honoring `Content-Length` with a hard `max_body_bytes` cap.
pub fn parse_http_response(raw: &[u8], max_body_bytes: usize) -> Result<(u16, String), String> {
    let Some(split_idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("malformed HTTP response: missing header terminator".to_string());
    };
    let head_bytes = &raw[..split_idx];
    let body_bytes = &raw[split_idx + 4..];

    let head = String::from_utf8_lossy(head_bytes);
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "malformed HTTP response: empty status line".to_string())?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line `{status_line}`"))?;

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let k = name.trim();
            let v = val.trim();
            if k.eq_ignore_ascii_case("transfer-encoding") {
                if v.split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
                {
                    is_chunked = true;
                }
            } else if k.eq_ignore_ascii_case("content-length")
                && let Ok(n) = v.parse::<usize>()
            {
                content_length = Some(n);
            }
        }
    }

    let decoded: Vec<u8> = if is_chunked {
        decode_chunked_body(body_bytes, max_body_bytes)?
    } else {
        let take_len = content_length
            .map_or(body_bytes.len(), |cl| cl.min(body_bytes.len()))
            .min(max_body_bytes);
        body_bytes[..take_len].to_vec()
    };

    let mut body_out = String::from_utf8_lossy(&decoded).into_owned();
    if body_out.len() > max_body_bytes {
        let mut end = max_body_bytes;
        while end > 0 && !body_out.is_char_boundary(end) {
            end -= 1;
        }
        body_out.truncate(end);
    }
    Ok((status_code, body_out))
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::io::{ErrorKind, Read, Write};
    use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
    use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
    use std::sync::{Arc, OnceLock};
    use std::thread;
    use std::time::Duration;

    use cs_mod_api::{HttpPostJsonSpec, HttpWebhookResult};

    use super::{
        ParsedHttpUrl, WEBHOOK_MAX_REQUEST_BYTES, WEBHOOK_MAX_RESPONSE_BYTES,
        WEBHOOK_QUEUE_CAPACITY, WEBHOOK_TIMEOUT_SECS, WEBHOOK_WIRE_OVERHEAD_BYTES,
        is_forbidden_ssrf_ip, is_host_allowed, parse_http_response, parse_webhook_url,
    };

    struct WorkItem {
        mod_id: String,
        callback_id: i32,
        parsed: ParsedHttpUrl,
        body: String,
        allow_private_target: bool,
        tls_config: Option<Arc<rustls::ClientConfig>>,
    }

    enum WebhookStream {
        Plain(TcpStream),
        Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
    }

    impl Read for WebhookStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self {
                Self::Plain(s) => s.read(buf),
                Self::Tls(s) => s.read(buf),
            }
        }
    }

    impl Write for WebhookStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            match self {
                Self::Plain(s) => s.write(buf),
                Self::Tls(s) => s.write(buf),
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            match self {
                Self::Plain(s) => s.flush(),
                Self::Tls(s) => s.flush(),
            }
        }
    }

    fn default_tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
        static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
        CONFIG
            .get_or_init(|| {
                let roots = rustls::RootCertStore {
                    roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                };
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                rustls::ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .map_err(|e| format!("TLS configuration failed: {e}"))
                    .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
            })
            .clone()
    }

    /// Non-blocking outbound HTTP/HTTPS POST JSON client backed by a single daemon worker thread.
    pub struct WebhookClient {
        tx: Option<SyncSender<WorkItem>>,
        rx: Receiver<HttpWebhookResult>,
        next_request_id: u64,
        /// Server-admin allowlist of hostnames/IPs explicitly permitted to resolve to private,
        /// loopback, or link-local addresses (EMPTY by default to enforce SSRF protection).
        private_host_allowlist: Vec<String>,
        /// Optional custom rustls configuration (e.g., for synthetic local TLS tests).
        custom_tls_config: Option<Arc<rustls::ClientConfig>>,
    }

    impl Default for WebhookClient {
        fn default() -> Self {
            Self::new()
        }
    }

    impl WebhookClient {
        pub fn new() -> Self {
            let (work_tx, work_rx) = mpsc::sync_channel::<WorkItem>(WEBHOOK_QUEUE_CAPACITY);
            let (res_tx, res_rx) = mpsc::channel::<HttpWebhookResult>();
            let _ = thread::Builder::new()
                .name("cs16-mod-webhook".to_string())
                .spawn(move || {
                    while let Ok(item) = work_rx.recv() {
                        let result = execute_http_post(&item);
                        if res_tx.send(result).is_err() {
                            break;
                        }
                    }
                });
            Self {
                tx: Some(work_tx),
                rx: res_rx,
                next_request_id: 1,
                private_host_allowlist: Vec::new(),
                custom_tls_config: None,
            }
        }

        /// Explicitly allows outbound webhooks to resolve to private/loopback/link-local IPs for
        /// `host` (`"127.0.0.1"`, `"localhost"`, `"127.0.0.1:8080"`, etc.) per server-admin config.
        pub fn allow_private_host(&mut self, host: impl Into<String>) {
            let h = host.into();
            if !h.trim().is_empty()
                && !self
                    .private_host_allowlist
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(h.trim()))
            {
                self.private_host_allowlist.push(h.trim().to_string());
            }
        }

        /// Replaces the server-admin private/loopback webhook host allowlist.
        pub fn set_private_host_allowlist(&mut self, hosts: Vec<String>) {
            self.private_host_allowlist = hosts
                .into_iter()
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
                .collect();
        }

        /// Returns the configured server-admin private/loopback webhook host allowlist.
        pub fn private_host_allowlist(&self) -> &[String] {
            &self.private_host_allowlist
        }

        /// Sets a custom `rustls::ClientConfig` (e.g. private CA roots or test certificates).
        pub fn set_tls_config(&mut self, config: Option<Arc<rustls::ClientConfig>>) {
            self.custom_tls_config = config;
        }

        /// Validates allowlist + URL and enqueues an asynchronous HTTP/HTTPS POST JSON call.
        /// Never blocks the game tick. Returns the assigned request ID (`Err` if rejected).
        pub fn enqueue(
            &mut self,
            mod_id: &str,
            allowed_hosts: &[String],
            spec: HttpPostJsonSpec,
        ) -> Result<u64, String> {
            if spec.body.len() > WEBHOOK_MAX_REQUEST_BYTES {
                return Err(format!(
                    "webhook JSON body exceeds {WEBHOOK_MAX_REQUEST_BYTES} bytes"
                ));
            }
            let parsed = parse_webhook_url(&spec.url)?;
            if !is_host_allowed(allowed_hosts, &parsed.host, parsed.port) {
                return Err(format!(
                    "host `{}` is not in mod `{mod_id}` http:<host> allowlist",
                    parsed.host
                ));
            }
            let allow_private_target =
                is_host_allowed(&self.private_host_allowlist, &parsed.host, parsed.port);
            let req_id = self.next_request_id;
            self.next_request_id = self.next_request_id.wrapping_add(1).max(1);

            let item = WorkItem {
                mod_id: mod_id.to_string(),
                callback_id: spec.callback_id,
                parsed,
                body: spec.body,
                allow_private_target,
                tls_config: self.custom_tls_config.clone(),
            };
            let Some(ref tx) = self.tx else {
                return Err("webhook worker shut down".to_string());
            };
            match tx.try_send(item) {
                Ok(()) => Ok(req_id),
                Err(TrySendError::Full(_)) => Err("webhook outbound queue is full".to_string()),
                Err(TrySendError::Disconnected(_)) => {
                    Err("webhook worker disconnected".to_string())
                }
            }
        }

        /// Drains all completed webhook results without blocking.
        pub fn poll_results(&mut self) -> Vec<HttpWebhookResult> {
            let mut out = Vec::new();
            while let Ok(item) = self.rx.try_recv() {
                out.push(item);
            }
            out
        }
    }

    impl Drop for WebhookClient {
        fn drop(&mut self) {
            self.tx.take();
        }
    }

    fn err_result(item: &WorkItem, msg: String) -> HttpWebhookResult {
        HttpWebhookResult {
            mod_id: item.mod_id.clone(),
            callback_id: item.callback_id,
            status_code: 0,
            body: String::new(),
            error: Some(msg),
        }
    }

    fn format_host_header(parsed: &ParsedHttpUrl) -> String {
        let host_disp = if parsed.host.contains(':') {
            format!("[{}]", parsed.host)
        } else {
            parsed.host.clone()
        };
        let is_default_port = (parsed.scheme == "http" && parsed.port == 80)
            || (parsed.scheme == "https" && parsed.port == 443);
        if is_default_port {
            host_disp
        } else {
            format!("{host_disp}:{}", parsed.port)
        }
    }

    fn resolve_and_validate_addrs(
        parsed: &ParsedHttpUrl,
        allow_private_target: bool,
    ) -> Result<Vec<SocketAddr>, String> {
        let addrs: Vec<SocketAddr> = (parsed.host.as_str(), parsed.port)
            .to_socket_addrs()
            .map_err(|err| {
                format!(
                    "DNS resolution failed for `{}:{}`: {err}",
                    parsed.host, parsed.port
                )
            })?
            .collect();
        if addrs.is_empty() {
            return Err(format!(
                "no socket address resolved for `{}:{}`",
                parsed.host, parsed.port
            ));
        }
        if !allow_private_target {
            for addr in &addrs {
                if is_forbidden_ssrf_ip(addr.ip()) {
                    return Err(format!(
                        "SSRF blocked: host `{}` resolved to non-public address `{}` (requires explicit server-admin private webhook allowlist)",
                        parsed.host,
                        addr.ip()
                    ));
                }
            }
        }
        Ok(addrs)
    }

    fn execute_http_post(item: &WorkItem) -> HttpWebhookResult {
        let timeout = Duration::from_secs(WEBHOOK_TIMEOUT_SECS);
        let addrs = match resolve_and_validate_addrs(&item.parsed, item.allow_private_target) {
            Ok(a) => a,
            Err(msg) => return err_result(item, msg),
        };

        let mut last_err = String::from("connect failed");
        let mut tcp_opt = None;
        for sock_addr in &addrs {
            match TcpStream::connect_timeout(sock_addr, timeout) {
                Ok(s) => {
                    tcp_opt = Some(s);
                    break;
                }
                Err(err) => {
                    last_err = format!("connect {sock_addr} failed: {err}");
                }
            }
        }
        let Some(tcp) = tcp_opt else {
            return err_result(item, last_err);
        };
        let _ = tcp.set_read_timeout(Some(timeout));
        let _ = tcp.set_write_timeout(Some(timeout));

        let mut stream = if item.parsed.scheme == "https" {
            let tls_cfg = match item.tls_config.as_ref() {
                Some(cfg) => Arc::clone(cfg),
                None => match default_tls_config() {
                    Ok(cfg) => cfg,
                    Err(msg) => return err_result(item, msg),
                },
            };
            let server_name =
                match rustls::pki_types::ServerName::try_from(item.parsed.host.clone()) {
                    Ok(n) => n,
                    Err(err) => {
                        return err_result(
                            item,
                            format!("invalid TLS server name `{}`: {err}", item.parsed.host),
                        );
                    }
                };
            let conn = match rustls::ClientConnection::new(tls_cfg, server_name) {
                Ok(c) => c,
                Err(err) => {
                    return err_result(
                        item,
                        format!("TLS session init failed for `{}`: {err}", item.parsed.host),
                    );
                }
            };
            WebhookStream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
        } else {
            WebhookStream::Plain(tcp)
        };

        let host_header = format_host_header(&item.parsed);
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: cs16-rs-mod-host/2.0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n{}",
            item.parsed.path_and_query,
            host_header,
            item.body.len(),
            item.body,
        );

        if let Err(err) = stream
            .write_all(req.as_bytes())
            .and_then(|()| stream.flush())
        {
            return err_result(item, format!("write failed: {err}"));
        }

        let wire_cap = WEBHOOK_MAX_RESPONSE_BYTES + WEBHOOK_WIRE_OVERHEAD_BYTES;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if raw.len() >= wire_cap {
                break;
            }
            let remaining = wire_cap - raw.len();
            let to_read = buf.len().min(remaining);
            match stream.read(&mut buf[..to_read]) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == ErrorKind::UnexpectedEof && !raw.is_empty() => break,
                Err(err) => {
                    if raw.is_empty() {
                        return err_result(item, format!("read failed: {err}"));
                    }
                    break;
                }
            }
        }

        match parse_http_response(&raw, WEBHOOK_MAX_RESPONSE_BYTES) {
            Ok((status_code, body_out)) => HttpWebhookResult {
                mod_id: item.mod_id.clone(),
                callback_id: item.callback_id,
                status_code,
                body: body_out,
                error: None,
            },
            Err(msg) => err_result(item, msg),
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use cs_mod_api::{HttpPostJsonSpec, HttpWebhookResult};

    use super::{WEBHOOK_MAX_REQUEST_BYTES, is_host_allowed, parse_webhook_url};

    /// `wasm32`-clean stub for outbound webhooks (validates URL/allowlist synchronously and
    /// returns a structured error because browser WebAssembly sandboxes cannot open raw TCP/TLS
    /// sockets directly).
    #[derive(Default)]
    pub struct WebhookClient {
        results: Vec<HttpWebhookResult>,
        next_request_id: u64,
        private_host_allowlist: Vec<String>,
    }

    impl WebhookClient {
        pub fn new() -> Self {
            Self {
                results: Vec::new(),
                next_request_id: 1,
                private_host_allowlist: Vec::new(),
            }
        }

        pub fn allow_private_host(&mut self, host: impl Into<String>) {
            let h = host.into();
            if !h.trim().is_empty()
                && !self
                    .private_host_allowlist
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(h.trim()))
            {
                self.private_host_allowlist.push(h.trim().to_string());
            }
        }

        pub fn set_private_host_allowlist(&mut self, hosts: Vec<String>) {
            self.private_host_allowlist = hosts
                .into_iter()
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
                .collect();
        }

        pub fn private_host_allowlist(&self) -> &[String] {
            &self.private_host_allowlist
        }

        pub fn enqueue(
            &mut self,
            mod_id: &str,
            allowed_hosts: &[String],
            spec: HttpPostJsonSpec,
        ) -> Result<u64, String> {
            if spec.body.len() > WEBHOOK_MAX_REQUEST_BYTES {
                return Err(format!(
                    "webhook JSON body exceeds {WEBHOOK_MAX_REQUEST_BYTES} bytes"
                ));
            }
            let parsed = parse_webhook_url(&spec.url)?;
            if !is_host_allowed(allowed_hosts, &parsed.host, parsed.port) {
                return Err(format!(
                    "host `{}` is not in mod `{mod_id}` http:<host> allowlist",
                    parsed.host
                ));
            }
            let req_id = self.next_request_id;
            self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
            self.results.push(HttpWebhookResult {
                mod_id: mod_id.to_string(),
                callback_id: spec.callback_id,
                status_code: 0,
                body: String::new(),
                error: Some("outbound HTTP/HTTPS webhooks are unavailable on wasm32".to_string()),
            });
            Ok(req_id)
        }

        pub fn poll_results(&mut self) -> Vec<HttpWebhookResult> {
            std::mem::take(&mut self.results)
        }
    }
}

pub use imp::WebhookClient;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_207_parse_url_rejects_smuggling_spaces_tabs_and_controls() {
        assert!(parse_webhook_url("https://discord.com/api/webhooks/1/tok").is_ok());
        assert!(parse_webhook_url("http://127.0.0.1:8080/hook?a=1&b=2").is_ok());
        assert!(parse_webhook_url("https://[::1]:8443/hook").is_ok());

        // Space, tab, CR, LF, NUL, DEL, and fragments must all be rejected.
        for bad in [
            "https://discord.com/hook HTTP/1.1",
            "https://discord.com/a b",
            "https://discord.com/a\tb",
            "https://discord.com/a\r\nX-Injected: 1",
            "https://discord.com/a\nb",
            "https://discord.com/a\0b",
            "https://discord.com/a\x7fb",
            "https://discord.com/hook#frag",
            "ftp://discord.com/hook",
            "https://user:pass@discord.com/hook",
        ] {
            assert!(
                parse_webhook_url(bad).is_err(),
                "expected URL `{bad:?}` to be rejected"
            );
        }
    }

    #[test]
    fn gap_207_ssrf_ip_classifier_blocks_private_loopback_metadata_cgnat_and_v4_mapped_v6() {
        let blocked = [
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "0.0.0.0",
            "0.1.2.3",
            "224.0.0.1",
            "255.255.255.255",
            "240.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:169.254.169.254",
            "::ffff:100.64.1.2",
            "64:ff9b::127.0.0.1",
        ];
        for s in blocked {
            let ip: IpAddr = s.parse().unwrap();
            assert!(
                is_forbidden_ssrf_ip(ip),
                "expected `{s}` to be blocked as non-public SSRF target"
            );
        }

        let public = [
            "1.1.1.1",
            "8.8.8.8",
            "162.159.135.232",
            "2606:4700:4700::1111",
            "::ffff:1.1.1.1",
        ];
        for s in public {
            let ip: IpAddr = s.parse().unwrap();
            assert!(
                !is_forbidden_ssrf_ip(ip),
                "expected public address `{s}` to be allowed"
            );
        }
    }

    #[test]
    fn gap_207_decode_chunked_body_bounded_and_malformed() {
        let raw = b"4\r\nWiki\r\n5;ext=1\r\npedia\r\nE\r\n in\r\n\r\nchunks.\r\n0\r\n\r\n";
        let decoded = decode_chunked_body(raw, 1024).unwrap();
        assert_eq!(decoded, b"Wikipedia in\r\n\r\nchunks.");

        // Bound enforcement stops at cap without panicking or OOMing.
        let capped = decode_chunked_body(raw, 9).unwrap();
        assert_eq!(capped, b"Wikipedia");

        // Malformed chunked bodies fail cleanly.
        assert!(decode_chunked_body(b"ZZZ\r\nabc\r\n0\r\n\r\n", 1024).is_err());
        assert!(decode_chunked_body(b"10\r\nshort", 1024).is_err());

        // Full HTTP response parsing with Transfer-Encoding: chunked.
        let http = b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n7\r\n{\"ok\":1\r\n1\r\n}\r\n0\r\n\r\n";
        let (code, body) = parse_http_response(http, 1024).unwrap();
        assert_eq!(code, 201);
        assert_eq!(body, "{\"ok\":1}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gap_207_ssrf_blocks_loopback_by_default_and_allows_admin_opt_in() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        use cs_mod_api::HttpPostJsonSpec;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/hook");
        let mod_allowed = vec!["127.0.0.1".to_string()];

        // 1. Default client MUST block 127.0.0.1 post-DNS even when the mod manifest lists http:127.0.0.1.
        let mut blocked_client = WebhookClient::new();
        blocked_client
            .enqueue(
                "untrusted_mod",
                &mod_allowed,
                HttpPostJsonSpec {
                    url: url.clone(),
                    body: "{\"k\":1}".to_string(),
                    callback_id: 7,
                },
            )
            .expect("enqueue passes syntax/mod-allowlist");

        let deadline = Instant::now() + Duration::from_secs(3);
        let res = loop {
            let mut batch = blocked_client.poll_results();
            if let Some(r) = batch.pop() {
                break r;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for SSRF rejection"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(res.status_code, 0);
        let err = res.error.expect("SSRF must produce an error");
        assert!(
            err.contains("SSRF blocked") && err.contains("127.0.0.1"),
            "unexpected error: {err}"
        );

        // 2. With explicit server-admin opt-in, loopback POST succeeds (with chunked reply).
        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
            req
        });

        let mut allowed_client = WebhookClient::new();
        allowed_client.allow_private_host("127.0.0.1");
        allowed_client
            .enqueue(
                "trusted_relay",
                &mod_allowed,
                HttpPostJsonSpec {
                    url,
                    body: "{\"ok\":true}".to_string(),
                    callback_id: 8,
                },
            )
            .expect("enqueue with admin private allowlist");

        let deadline = Instant::now() + Duration::from_secs(3);
        let ok_res = loop {
            let mut batch = allowed_client.poll_results();
            if let Some(r) = batch.pop() {
                break r;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for loopback response"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        let req = server_thread.join().expect("server thread");
        assert!(req.starts_with("POST /hook HTTP/1.1"), "req={req}");
        assert!(ok_res.error.is_none(), "err={:?}", ok_res.error);
        assert_eq!(ok_res.status_code, 200);
        assert_eq!(ok_res.body, "hello world");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gap_207_https_rustls_chunked_webhook_roundtrip() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use cs_mod_api::HttpPostJsonSpec;
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("generate self-signed test cert");
        let cert_der = cert.cert.der().clone();
        let key_der =
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
                .with_safe_default_protocol_versions()
                .expect("tls versions")
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .expect("server cert"),
        );

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).expect("add test root");
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("tls versions")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tls listener");
        let port = listener.local_addr().unwrap().port();

        let server_thread = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().expect("accept tls");
            let _ = tcp.set_read_timeout(Some(Duration::from_secs(3)));
            let conn = rustls::ServerConnection::new(server_cfg).expect("server conn");
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            let mut buf = [0u8; 2048];
            let n = tls.read(&mut buf).expect("read tls req");
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = "HTTP/1.1 204 No Content\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\nB\r\n{\"tls\":true\r\n1\r\n}\r\n0\r\n\r\n";
            tls.write_all(resp.as_bytes()).expect("write tls resp");
            tls.flush().expect("flush tls");
            req
        });

        let mut client = WebhookClient::new();
        client.allow_private_host("localhost");
        client.set_tls_config(Some(client_cfg));
        let url = format!("https://localhost:{port}/api/webhooks/report");
        client
            .enqueue(
                "discord_report",
                &["localhost".to_string()],
                HttpPostJsonSpec {
                    url,
                    body: "{\"content\":\"cheater reported\"}".to_string(),
                    callback_id: 99,
                },
            )
            .expect("enqueue https");

        let deadline = Instant::now() + Duration::from_secs(5);
        let res = loop {
            let mut batch = client.poll_results();
            if let Some(r) = batch.pop() {
                break r;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for HTTPS reply"
            );
            std::thread::sleep(Duration::from_millis(5));
        };

        let req = server_thread.join().expect("tls server thread");
        assert!(
            req.starts_with("POST /api/webhooks/report HTTP/1.1"),
            "req={req}"
        );
        assert!(req.contains("cheater reported"), "req={req}");
        assert!(res.error.is_none(), "https error={:?}", res.error);
        assert_eq!(res.callback_id, 99);
        assert_eq!(res.status_code, 204);
        assert_eq!(res.body, "{\"tls\":true}");
    }

    #[test]
    fn sec_webhook_blocks_6to4_and_ipv4_translated_and_avoids_ipv6_port_collision() {
        // Deprecated 6to4 (2002::/16) wrapping loopback / metadata / private IPs
        assert!(is_forbidden_ssrf_ip("2002:7f00:0001::1".parse().unwrap()));
        assert!(is_forbidden_ssrf_ip("2002:a9fe:a9fe::1".parse().unwrap()));
        assert!(is_forbidden_ssrf_ip("2002:0a00:0001::1".parse().unwrap()));

        // IPv4-translated SIIT (::ffff:0:0:0/96)
        assert!(is_forbidden_ssrf_ip("::ffff:0:127.0.0.1".parse().unwrap()));
        assert!(is_forbidden_ssrf_ip(
            "::ffff:0:169.254.169.254".parse().unwrap()
        ));
        assert!(is_forbidden_ssrf_ip("::ffff:0:8.8.8.8".parse().unwrap()));

        // Normal global IPv6 still allowed
        assert!(!is_forbidden_ssrf_ip(
            "2606:4700:4700::1111".parse().unwrap()
        ));

        // IPv6 host allowlist must NOT match an unbracketed IPv6 address that happens to end in `:<port>`.
        assert!(!is_host_allowed(
            &["2001:db8::443".to_string()],
            "2001:db8:",
            443
        ));
        assert!(is_host_allowed(
            &["[2001:db8::1]:443".to_string()],
            "2001:db8::1",
            443
        ));
        assert!(!is_host_allowed(
            &["[2001:db8::1]:8443".to_string()],
            "2001:db8::1",
            443
        ));
        assert!(is_host_allowed(
            &["example.com:8443".to_string()],
            "example.com",
            8443
        ));
    }
}
