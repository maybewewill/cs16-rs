//! Pure-Rust HTTP/1.1 and HTTPS FastDL client (`sv_downloadurl`) implementing [`HttpFetcher`].
//!
//! Runs requests on a single background worker thread using blocking `std::net::TcpStream`
//! (wrapped in a rustls session for `https://` URLs, trusted roots from `webpki-roots`) with strict
//! header (`16 KiB`), body (`64 MiB`), redirect (`3`), and timeout caps.
//!
//! Retail `hw.dll` goes through the Steam HTTP API and has no `http_*` tuning cvars (only the
//! `httpstop` command), so none are read here; `httpstop` maps to [`HttpFetcher::stop_all`].

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use cs_clientcore::{HttpFetchResult, HttpFetcher};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const STOPPED: &str = "HTTP download stopped (httpstop)";

struct FetchJob {
    base_url: String,
    rel_path: String,
    is_bz2: bool,
    /// `stop_gen` value when the job was queued; a later `httpstop` makes it differ.
    gen_at_start: u64,
}

/// `httpstop` token: a transfer is cancelled once the shared counter moved past its start value.
#[derive(Clone)]
struct Cancel {
    counter: Arc<AtomicU64>,
    gen_at_start: u64,
}

impl Cancel {
    fn stopped(&self) -> bool {
        self.counter.load(Ordering::Relaxed) != self.gen_at_start
    }

    fn check(&self) -> Result<(), String> {
        if self.stopped() {
            Err(STOPPED.to_string())
        } else {
            Ok(())
        }
    }
}

/// Asynchronous background HTTP/1.1 FastDL fetcher backed by a dedicated worker thread.
pub struct NativeHttpFetcher {
    tx: Sender<FetchJob>,
    rx: Receiver<HttpFetchResult>,
    pending: Arc<AtomicUsize>,
    stop_gen: Arc<AtomicU64>,
}

impl Default for NativeHttpFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeHttpFetcher {
    pub fn new() -> Self {
        let (job_tx, job_rx) = mpsc::channel::<FetchJob>();
        let (res_tx, res_rx) = mpsc::channel::<HttpFetchResult>();
        let pending = Arc::new(AtomicUsize::new(0));
        let stop_gen = Arc::new(AtomicU64::new(0));
        let worker_pending = Arc::clone(&pending);
        let worker_stop = Arc::clone(&stop_gen);
        let _ = std::thread::Builder::new()
            .name("cs-fastdl-http".to_string())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let cancel = Cancel {
                        counter: Arc::clone(&worker_stop),
                        gen_at_start: job.gen_at_start,
                    };
                    let url = join_fastdl_url(&job.base_url, &job.rel_path, job.is_bz2);
                    let data = cancel
                        .check()
                        .and_then(|()| fetch_http_url(&url, MAX_REDIRECTS, &cancel));
                    worker_pending.fetch_sub(1, Ordering::Relaxed);
                    if res_tx
                        .send(HttpFetchResult {
                            path: job.rel_path,
                            is_bz2: job.is_bz2,
                            data,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        Self {
            tx: job_tx,
            rx: res_rx,
            pending,
            stop_gen,
        }
    }
}

/// Whether `url` names a scheme this fetcher can request (`http://`, or `https://` on native).
fn is_supported_base_url(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || (lower.starts_with("https://") && tls_available())
}

impl HttpFetcher for NativeHttpFetcher {
    fn start_fetch(&mut self, base_url: &str, rel_path: &str, is_bz2: bool) -> bool {
        if !is_supported_base_url(base_url) {
            return false;
        }
        self.pending.fetch_add(1, Ordering::Relaxed);
        if self
            .tx
            .send(FetchJob {
                base_url: base_url.to_string(),
                rel_path: rel_path.to_string(),
                is_bz2,
                gen_at_start: self.stop_gen.load(Ordering::Relaxed),
            })
            .is_err()
        {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    fn poll_completed(&mut self) -> Vec<HttpFetchResult> {
        let mut out = Vec::new();
        while let Ok(item) = self.rx.try_recv() {
            out.push(item);
        }
        out
    }

    fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Relaxed) > 0
    }

    /// `httpstop`: queued and running transfers finish with an error so the resource manager falls
    /// back to the next mirror / the server's own download.
    fn stop_all(&mut self) {
        self.stop_gen.fetch_add(1, Ordering::Relaxed);
    }
}

/// Percent-encodes every byte of a relative asset path except RFC 3986 unreserved characters and
/// the `/` separators (`maps/my map.bsp` -> `maps/my%20map.bsp`).
fn percent_encode_rel_path(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len());
    for &b in rel.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Escapes only what can never appear in a URL (space, control bytes, non-ASCII) in the
/// operator-supplied `sv_downloadurl`, leaving existing `%XX` escapes and reserved characters.
fn percent_encode_base(base: &str) -> String {
    let mut out = String::with_capacity(base.len());
    for &b in base.as_bytes() {
        if b.is_ascii_graphic()
            && !matches!(
                b,
                b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
            )
        {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn join_fastdl_url(base: &str, rel: &str, is_bz2: bool) -> String {
    let base = percent_encode_base(base.trim().trim_end_matches('/'));
    let rel = rel.trim_start_matches('/');
    let rel = if is_bz2 && !rel.to_ascii_lowercase().ends_with(".bz2") {
        format!("{rel}.bz2")
    } else {
        rel.to_string()
    };
    format!("{base}/{}", percent_encode_rel_path(&rel))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path: String,
    /// Value for the `Host` header (authority as written, port included when explicit).
    host_header: String,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let lower = url.to_ascii_lowercase();
    let (https, rest) = if lower.starts_with("https://") {
        (true, &url["https://".len()..])
    } else if lower.starts_with("http://") {
        (false, &url["http://".len()..])
    } else {
        return Err("FastDL URLs must start with http:// or https://".to_string());
    };
    let default_port = if https { 443 } else { 80 };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid HTTP URL authority".to_string());
    }
    let (host, port) = if let Some(h) = authority.strip_prefix('[') {
        let end = h.find(']').ok_or_else(|| "invalid IPv6 host".to_string())?;
        let ip = &h[..end];
        let after = &h[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| "invalid port".to_string())?
        } else if after.is_empty() {
            default_port
        } else {
            return Err("invalid host suffix".to_string());
        };
        (ip.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| "invalid port".to_string())?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    let safe_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    Ok(ParsedUrl {
        https,
        host,
        port,
        path: safe_path,
        host_header: authority.to_string(),
    })
}

/// A connected FastDL stream: plain TCP or TLS over TCP.
enum Conn {
    Plain(TcpStream),
    #[cfg(not(target_arch = "wasm32"))]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Conn::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Conn::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            #[cfg(not(target_arch = "wasm32"))]
            Conn::Tls(s) => s.flush(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn tls_available() -> bool {
    true
}

#[cfg(target_arch = "wasm32")]
fn tls_available() -> bool {
    false
}

/// TLS client configuration trusting the Mozilla roots shipped by `webpki-roots` (no OpenSSL).
#[cfg(not(target_arch = "wasm32"))]
fn default_tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    static CONFIG: std::sync::OnceLock<Result<Arc<rustls::ClientConfig>, String>> =
        std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("TLS configuration: {e}"))
                .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
        })
        .clone()
}

fn connect(parsed: &ParsedUrl, tls: Option<&Arc<TlsConfigHandle>>) -> Result<Conn, String> {
    let host = parsed.host.as_str();
    // Try every resolved address (`localhost` is often `::1` first and `127.0.0.1` second).
    let mut last_err = format!("no address resolved for {host}");
    let mut stream = None;
    for addr in (host, parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS error for {host}: {e}"))?
    {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = format!("connect {addr}: {e}"),
        }
    }
    let stream = stream.ok_or(last_err)?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    if !parsed.https {
        return Ok(Conn::Plain(stream));
    }
    connect_tls(parsed, stream, tls)
}

#[cfg(not(target_arch = "wasm32"))]
type TlsConfigHandle = rustls::ClientConfig;
#[cfg(target_arch = "wasm32")]
type TlsConfigHandle = ();

#[cfg(not(target_arch = "wasm32"))]
fn connect_tls(
    parsed: &ParsedUrl,
    stream: TcpStream,
    tls: Option<&Arc<TlsConfigHandle>>,
) -> Result<Conn, String> {
    let config = match tls {
        Some(c) => Arc::clone(c),
        None => default_tls_config()?,
    };
    let name = rustls::pki_types::ServerName::try_from(parsed.host.clone())
        .map_err(|e| format!("invalid TLS server name {}: {e}", parsed.host))?;
    let session = rustls::ClientConnection::new(config, name)
        .map_err(|e| format!("TLS session for {}: {e}", parsed.host))?;
    Ok(Conn::Tls(Box::new(rustls::StreamOwned::new(
        session, stream,
    ))))
}

#[cfg(target_arch = "wasm32")]
fn connect_tls(
    _parsed: &ParsedUrl,
    _stream: TcpStream,
    _tls: Option<&Arc<TlsConfigHandle>>,
) -> Result<Conn, String> {
    Err("https:// FastDL is only available in native builds".to_string())
}

fn fetch_http_url(url: &str, redirects_left: usize, cancel: &Cancel) -> Result<Vec<u8>, String> {
    fetch_with_tls(url, redirects_left, cancel, None)
}

/// Same as [`fetch_http_url`] with an explicit TLS configuration (tests inject a trust root).
fn fetch_with_tls(
    url: &str,
    redirects_left: usize,
    cancel: &Cancel,
    tls: Option<&Arc<TlsConfigHandle>>,
) -> Result<Vec<u8>, String> {
    cancel.check()?;
    let parsed = parse_http_url(url)?;
    let mut conn = connect(&parsed, tls)?;

    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Half-Life\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        parsed.path, parsed.host_header
    );
    conn.write_all(req.as_bytes())
        .and_then(|()| conn.flush())
        .map_err(|e| format!("send HTTP request: {e}"))?;

    let mut reader = BufReader::new(conn);
    let mut header_bytes = 0usize;
    let mut status_line = String::new();
    loop {
        let n = reader
            .read_line(&mut status_line)
            .map_err(|e| format!("read status line: {e}"))?;
        if n == 0 {
            return Err("empty HTTP response".to_string());
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return Err("HTTP response headers exceed 16 KiB limit".to_string());
        }
        if status_line != "\r\n" && status_line != "\n" {
            break;
        }
        status_line.clear();
    }
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {}", status_line.trim()))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut location: Option<String> = None;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read header: {e}"))?;
        if n == 0 {
            return Err("truncated HTTP headers".to_string());
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return Err("HTTP response headers exceed 16 KiB limit".to_string());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                let len = val
                    .parse::<usize>()
                    .map_err(|_| "invalid Content-Length header".to_string())?;
                if len > MAX_BODY_BYTES {
                    return Err(format!("Content-Length {len} exceeds 64 MiB cap"));
                }
                content_length = Some(len);
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            } else if key.eq_ignore_ascii_case("location") {
                location = Some(val.to_string());
            }
        }
    }

    if matches!(code, 301 | 302 | 303 | 307 | 308) {
        if redirects_left == 0 {
            return Err("too many HTTP redirects".to_string());
        }
        let target = location.ok_or_else(|| "redirect without Location header".to_string())?;
        let scheme = if parsed.https { "https" } else { "http" };
        let default_port = if parsed.https { 443 } else { 80 };
        let host = if parsed.host.contains(':') {
            format!("[{}]", parsed.host)
        } else {
            parsed.host.clone()
        };
        let next_url = if target.starts_with('/') {
            if parsed.port == default_port {
                format!("{scheme}://{host}{target}")
            } else {
                format!("{scheme}://{host}:{}{target}", parsed.port)
            }
        } else {
            target
        };
        return fetch_with_tls(&next_url, redirects_left - 1, cancel, tls);
    }

    if code != 200 {
        return Err(format!("HTTP status {code}"));
    }

    if chunked {
        read_chunked_body(&mut reader, cancel)
    } else if let Some(len) = content_length {
        read_exact_cancellable(&mut reader, len, cancel)
    } else {
        read_until_eof(&mut reader, cancel)
    }
}

fn read_exact_cancellable(
    reader: &mut impl Read,
    len: usize,
    cancel: &Cancel,
) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        cancel.check()?;
        let end = (filled + 64 * 1024).min(len);
        reader
            .read_exact(&mut out[filled..end])
            .map_err(|e| format!("read HTTP body: {e}"))?;
        filled = end;
    }
    Ok(out)
}

fn read_until_eof(reader: &mut impl Read, cancel: &Cancel) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        cancel.check()?;
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("read body: {e}"))?;
        if n == 0 {
            break;
        }
        if out.len() + n > MAX_BODY_BYTES {
            return Err("HTTP response body exceeds 64 MiB cap".to_string());
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn read_chunked_body(reader: &mut impl BufRead, cancel: &Cancel) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        cancel.check()?;
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .map_err(|e| format!("read chunk size: {e}"))?;
        if n == 0 {
            return Err("truncated chunked body".to_string());
        }
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len =
            usize::from_str_radix(hex, 16).map_err(|_| "invalid chunked length".to_string())?;
        if chunk_len == 0 {
            break;
        }
        if out.len() + chunk_len > MAX_BODY_BYTES {
            return Err("chunked HTTP body exceeds 64 MiB cap".to_string());
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|e| format!("read chunk bytes: {e}"))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|e| format!("read chunk terminator: {e}"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn serve_once(routes: HashMap<String, Vec<u8>>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                let Ok(mut s) = stream else {
                    break;
                };
                let mut reader = BufReader::new(&mut s);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                if let Some(resp) = routes.get(&path) {
                    let _ = s.write_all(resp);
                } else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                }
            }
        });
        (format!("http://127.0.0.1:{port}/cstrike"), handle)
    }

    fn wait_for(fetcher: &mut NativeHttpFetcher, n: usize) -> Vec<HttpFetchResult> {
        let mut results = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while results.len() < n && std::time::Instant::now() < deadline {
            results.extend(fetcher.poll_completed());
            thread::sleep(Duration::from_millis(10));
        }
        results
    }

    #[test]
    fn fastdl_fetches_raw_and_chunked_and_rejects_oversized_content_length() {
        let mut routes = HashMap::new();
        routes.insert(
            "/cstrike/models/test.mdl".to_string(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nIDST".to_vec(),
        );
        routes.insert(
            "/cstrike/sound/hit.wav".to_string(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nRIFF\r\n0\r\n\r\n".to_vec(),
        );
        routes.insert(
            "/cstrike/maps/huge.bsp".to_string(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\n".to_vec(),
        );

        let (base, handle) = serve_once(routes);
        let mut fetcher = NativeHttpFetcher::new();
        assert!(fetcher.start_fetch(&base, "models/test.mdl", false));
        assert!(fetcher.start_fetch(&base, "sound/hit.wav", false));
        assert!(fetcher.start_fetch(&base, "maps/huge.bsp", false));

        let results = wait_for(&mut fetcher, 3);
        assert_eq!(results.len(), 3);
        let by_path: HashMap<String, Result<Vec<u8>, String>> =
            results.into_iter().map(|r| (r.path, r.data)).collect();
        assert_eq!(
            by_path["models/test.mdl"].as_deref(),
            Ok(b"IDST".as_slice())
        );
        assert_eq!(by_path["sound/hit.wav"].as_deref(), Ok(b"RIFF".as_slice()));
        assert!(by_path["maps/huge.bsp"].is_err());
        let _ = handle.join();
    }

    #[test]
    fn gap_159_asset_urls_are_percent_encoded() {
        assert_eq!(
            join_fastdl_url(
                "http://cdn.example/fastdl/cstrike/",
                "maps/my map #1.bsp",
                false
            ),
            "http://cdn.example/fastdl/cstrike/maps/my%20map%20%231.bsp"
        );
        assert_eq!(
            join_fastdl_url("http://cdn.example/dl", "sound/a%b.wav", true),
            "http://cdn.example/dl/sound/a%25b.wav.bz2"
        );
        // Non-ASCII file names go out as UTF-8 escapes; unreserved characters stay readable.
        assert_eq!(
            percent_encode_rel_path("models/caf\u{e9}-1_a.mdl"),
            "models/caf%C3%A9-1_a.mdl"
        );
        // An operator URL keeps its own escapes and gains escapes for stray spaces only.
        assert_eq!(
            join_fastdl_url("http://h/my%20dir/x y", "a.wav", false),
            "http://h/my%20dir/x%20y/a.wav"
        );
    }

    #[test]
    fn gap_159_server_receives_the_encoded_request_path() {
        let mut routes = HashMap::new();
        routes.insert(
            "/cstrike/maps/de%20dust2.bsp".to_string(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nBSP!".to_vec(),
        );
        let (base, handle) = serve_once(routes);
        let mut fetcher = NativeHttpFetcher::new();
        assert!(fetcher.start_fetch(&base, "maps/de dust2.bsp", false));
        let results = wait_for(&mut fetcher, 1);
        assert_eq!(results[0].data.as_deref(), Ok(b"BSP!".as_slice()));
        drop(handle);
    }

    #[test]
    fn gap_159_parse_url_handles_https_default_ports_and_rejects_other_schemes() {
        let u = parse_http_url("HTTPS://dl.example.com/cstrike/a.wav").unwrap();
        assert!(u.https);
        assert_eq!((u.host.as_str(), u.port), ("dl.example.com", 443));
        assert_eq!(u.path, "/cstrike/a.wav");
        let u = parse_http_url("http://[::1]:8080/x").unwrap();
        assert!(!u.https);
        assert_eq!((u.host.as_str(), u.port), ("::1", 8080));
        let u = parse_http_url("https://host:8443").unwrap();
        assert_eq!((u.port, u.path.as_str()), (8443, "/"));
        assert!(parse_http_url("ftp://host/x").is_err());
        assert!(parse_http_url("https://user@host/x").is_err());
        let mut fetcher = NativeHttpFetcher::new();
        assert!(fetcher.start_fetch("https://dl.example.com/cstrike", "a.wav", false));
        assert!(!fetcher.start_fetch("ftp://dl.example.com", "a.wav", false));
    }

    #[test]
    fn gap_159_httpstop_cancels_queued_and_running_transfers() {
        // A server that accepts the connection and then stalls forever.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (held_tx, held_rx) = mpsc::channel::<TcpStream>();
        thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let _ = held_tx.send(s);
            }
        });
        let base = format!("http://127.0.0.1:{port}/cstrike");
        let mut fetcher = NativeHttpFetcher::new();
        assert!(fetcher.start_fetch(&base, "a.wav", false));
        assert!(fetcher.start_fetch(&base, "b.wav", false));
        // The first request is in flight (connection accepted, no response).
        let _stalled = held_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(fetcher.has_pending());
        fetcher.stop_all();
        // The queued job fails immediately; the running one is bounded by the socket timeout only
        // for the header wait, so also close the stalled connection to let it observe the stop.
        drop(_stalled);
        let results = wait_for(&mut fetcher, 2);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.data.is_err()));
        assert!(
            results
                .iter()
                .any(|r| r.data.as_ref().is_err_and(|e| e.contains("httpstop"))),
            "{results:?}"
        );
        assert!(!fetcher.has_pending());
        // New transfers after the stop work again.
        let mut routes = HashMap::new();
        routes.insert(
            "/cstrike/c.wav".to_string(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        );
        let (base2, h2) = serve_once(routes);
        assert!(fetcher.start_fetch(&base2, "c.wav", false));
        let again = wait_for(&mut fetcher, 1);
        assert_eq!(again[0].data.as_deref(), Ok(b"ok".as_slice()));
        drop(h2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gap_159_https_fastdl_over_tls_with_redirect_and_certificate_validation() {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let cert_der = cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for stream in listener.incoming().take(3).flatten() {
                let conn = rustls::ServerConnection::new(Arc::clone(&server_cfg)).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut reader = BufReader::new(&mut tls);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                drop(reader);
                let resp: &[u8] = match path.as_str() {
                    "/old/a%20b.wav" => {
                        b"HTTP/1.1 302 Found\r\nLocation: /new/a%20b.wav\r\nContent-Length: 0\r\n\r\n"
                    }
                    "/new/a%20b.wav" => b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nRIFF",
                    _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                };
                let _ = tls.write_all(resp);
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });

        // A client that trusts the test certificate: https://, redirect over TLS, encoded path.
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let cancel = Cancel {
            counter: Arc::new(AtomicU64::new(0)),
            gen_at_start: 0,
        };
        let url = join_fastdl_url(&format!("https://localhost:{port}/old"), "a b.wav", false);
        let body = fetch_with_tls(&url, MAX_REDIRECTS, &cancel, Some(&client_cfg)).unwrap();
        assert_eq!(body, b"RIFF");

        // The default client (webpki roots only) must reject the self-signed server.
        let rejected = fetch_http_url(&url, MAX_REDIRECTS, &cancel);
        assert!(rejected.is_err(), "self-signed cert must not be trusted");
        drop(handle);
    }

    #[test]
    fn gap_159_fastdl_download_is_stored_in_the_cstrike_downloads_layer() {
        let root = std::env::temp_dir().join(format!("cs16-gap159-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cstrike/sound")).unwrap();
        std::fs::create_dir_all(root.join("valve")).unwrap();
        std::fs::write(root.join("cstrike/sound/own.wav"), b"GAME").unwrap();
        let vfs = cs_vfs::Vfs::open(&root, cs_vfs::VfsConfig::default()).unwrap();

        let mut routes = HashMap::new();
        routes.insert(
            "/cstrike/sound/fast%20dl.wav".to_string(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nRIFF".to_vec(),
        );
        let (base, handle) = serve_once(routes);
        let mut fetcher = NativeHttpFetcher::new();
        assert!(fetcher.start_fetch(&base, "sound/fast dl.wav", false));
        let done = wait_for(&mut fetcher, 1);
        let bytes = done[0].data.clone().unwrap();
        // What the resource manager does with a finished transfer.
        assert!(vfs.store_download(&done[0].path, &bytes));
        assert_eq!(
            std::fs::read(root.join("cstrike_downloads/sound/fast dl.wav")).unwrap(),
            b"RIFF"
        );
        assert_eq!(vfs.read_bytes("sound/fast dl.wav").unwrap(), b"RIFF");
        // The downloads layer never shadows a game file.
        assert!(!vfs.store_download("sound/own.wav", b"EVIL"));
        assert_eq!(vfs.read_bytes("sound/own.wav").unwrap(), b"GAME");
        let _ = std::fs::remove_dir_all(&root);
        drop(handle);
    }
}
