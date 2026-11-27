//! Browser HTTP FastDL client (`sv_downloadurl`) implementing [`HttpFetcher`] with the page's
//! `fetch`.
//!
//! The native client downloads with a worker thread and a `TcpStream`; a browser has neither,
//! so each transfer is a `fetch` future spawned on the page's event loop that pushes its result
//! into a queue [`poll_completed`](HttpFetcher::poll_completed) drains. A failure of any kind
//! (network, CORS, mixed content, a non-2xx status, an oversized body) comes back as an `Err`
//! result, which makes the resource manager try the next mirror and finally fall back to
//! `dlfile`; a transfer therefore never stays pending forever.
//!
//! Only the `fetch` call itself is `wasm32`-only. The queue and the URL building are plain
//! Rust and tested natively.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cs_clientcore::{HttpFetchResult, HttpFetcher};

/// Largest body accepted (`MAX_NETCHAN_DECOMPRESSED_SIZE`, as the native client's cap).
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Answers a URL from memory instead of the network.
type Loader = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// How a started transfer is carried out.
#[derive(Clone)]
enum Transport {
    /// The page's `fetch` (`wasm32` only; refuses to start anywhere else).
    Browser,
    /// Answers from a function instead of the network.
    Loader(Loader),
}

/// Completed transfers, shared between the futures that finish them and the poller.
#[derive(Clone, Default)]
struct Queue {
    done: Arc<Mutex<VecDeque<HttpFetchResult>>>,
    pending: Arc<AtomicUsize>,
}

impl Queue {
    fn complete(&self, result: HttpFetchResult) {
        if let Ok(mut done) = self.done.lock() {
            done.push_back(result);
        }
        // After the push, so `has_pending() == false` implies the result is pollable.
        self.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `fetch`-based FastDL client.
pub struct WebHttpFetcher {
    transport: Transport,
    queue: Queue,
}

impl Default for WebHttpFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl WebHttpFetcher {
    /// A fetcher that uses the page's `fetch`.
    pub fn new() -> Self {
        Self {
            transport: Transport::Browser,
            queue: Queue::default(),
        }
    }

    /// A fetcher that answers each URL from `loader` instead of the network (tests, offline
    /// demos). The result is queued at once, as a very fast server would.
    pub fn with_loader(
        loader: impl Fn(&str) -> Result<Vec<u8>, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            transport: Transport::Loader(Arc::new(loader)),
            queue: Queue::default(),
        }
    }
}

impl HttpFetcher for WebHttpFetcher {
    fn start_fetch(&mut self, base_url: &str, rel_path: &str, is_bz2: bool) -> bool {
        let Some(url) = fastdl_url(base_url, rel_path, is_bz2) else {
            return false;
        };
        self.queue.pending.fetch_add(1, Ordering::AcqRel);
        let started = match &self.transport {
            Transport::Loader(loader) => {
                let data = loader(&url).and_then(check_size);
                self.queue.complete(HttpFetchResult {
                    path: rel_path.to_string(),
                    is_bz2,
                    data,
                });
                true
            }
            Transport::Browser => {
                spawn_browser_fetch(url, rel_path.to_string(), is_bz2, &self.queue)
            }
        };
        if !started {
            self.queue.pending.fetch_sub(1, Ordering::AcqRel);
        }
        started
    }

    fn poll_completed(&mut self) -> Vec<HttpFetchResult> {
        match self.queue.done.lock() {
            Ok(mut done) => done.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn has_pending(&self) -> bool {
        self.queue.pending.load(Ordering::Acquire) > 0
    }
}

fn check_size(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if bytes.len() > MAX_BODY_BYTES {
        Err(format!(
            "body of {} bytes exceeds the 64 MiB cap",
            bytes.len()
        ))
    } else {
        Ok(bytes)
    }
}

/// The URL of `rel_path` under the FastDL base `base_url` (`<base>/<path>`, plus `.bz2` when
/// `is_bz2` and the name does not end in it). Only `http://` and `https://` bases are used
/// (`fetch` refuses anything else, and an `https://` page may not load `http://` at all, which
/// shows up as an `Err` result of the transfer). Each path segment is percent-encoded, so a
/// space or `#` in a file name cannot change which resource the URL names.
pub fn fastdl_url(base_url: &str, rel_path: &str, is_bz2: bool) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    let lower = base.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let host_and_path = base.split_once("://").map(|(_, rest)| rest)?;
    if host_and_path.is_empty() || host_and_path.starts_with('/') || host_and_path.contains('@') {
        return None;
    }
    let rel = rel_path.trim_start_matches('/');
    if rel.is_empty() || rel.split('/').any(|seg| seg == "..") {
        return None;
    }
    let mut url = String::with_capacity(base.len() + rel.len() + 8);
    url.push_str(base);
    for seg in rel.split('/') {
        url.push('/');
        percent_encode_segment(seg, &mut url);
    }
    if is_bz2 && !rel.to_ascii_lowercase().ends_with(".bz2") {
        url.push_str(".bz2");
    }
    Some(url)
}

/// Appends `segment` with every byte outside the URL "unreserved" set (`A-Z a-z 0-9 - . _ ~`)
/// as `%XX`.
fn percent_encode_segment(segment: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in segment.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 15)]));
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn spawn_browser_fetch(url: String, path: String, is_bz2: bool, queue: &Queue) -> bool {
    let queue = queue.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let data = browser_fetch(&url).await.and_then(check_size);
        queue.complete(HttpFetchResult { path, is_bz2, data });
    });
    true
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_browser_fetch(_url: String, _path: String, _is_bz2: bool, _queue: &Queue) -> bool {
    // There is no browser to `fetch` with; the native client has its own downloader.
    false
}

#[cfg(target_arch = "wasm32")]
async fn browser_fetch(url: &str) -> Result<Vec<u8>, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let describe = |what: &str, e: wasm_bindgen::JsValue| {
        format!(
            "{what}: {}",
            e.as_string().unwrap_or_else(|| format!("{e:?}"))
        )
    };
    let window = web_sys::window().ok_or_else(|| "no window".to_string())?;
    let response = JsFuture::from(window.fetch_with_str(url))
        .await
        .map_err(|e| describe("fetch failed (network, CORS or mixed content)", e))?;
    let response: web_sys::Response = response
        .dyn_into()
        .map_err(|_| "fetch did not return a Response".to_string())?;
    if !response.ok() {
        return Err(format!("HTTP status {}", response.status()));
    }
    // Refuse by the announced length before the body is buffered, and again by the real
    // length before it is copied out of the JS heap into wasm memory.
    let announced = response
        .headers()
        .get("content-length")
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<usize>().ok());
    if announced.is_some_and(|len| len > MAX_BODY_BYTES) {
        return Err(format!(
            "Content-Length {} exceeds the 64 MiB cap",
            announced.unwrap_or(0)
        ));
    }
    let buffer = response
        .array_buffer()
        .map_err(|e| describe("reading the body", e))?;
    let buffer = JsFuture::from(buffer)
        .await
        .map_err(|e| describe("reading the body", e))?;
    let bytes = js_sys::Uint8Array::new(&buffer);
    if bytes.length() as usize > MAX_BODY_BYTES {
        return Err(format!(
            "body of {} bytes exceeds the 64 MiB cap",
            bytes.length()
        ));
    }
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_243_fastdl_url_joins_encodes_segments_and_refuses_odd_bases() {
        assert_eq!(
            fastdl_url("http://cdn.example/cstrike/", "models/a b#c.mdl", false).as_deref(),
            Some("http://cdn.example/cstrike/models/a%20b%23c.mdl")
        );
        assert_eq!(
            fastdl_url("HTTPS://cdn.example:8443/x", "/sound/boom.wav", true).as_deref(),
            Some("HTTPS://cdn.example:8443/x/sound/boom.wav.bz2")
        );
        // `.bz2` is not doubled.
        assert_eq!(
            fastdl_url("http://h", "maps/a.bsp.bz2", true).as_deref(),
            Some("http://h/maps/a.bsp.bz2")
        );
        // `?` and `%` in a name stay data.
        assert_eq!(
            fastdl_url("http://h", "a?b=c/100%.wav", false).as_deref(),
            Some("http://h/a%3Fb%3Dc/100%25.wav")
        );
        // Non-ASCII is UTF-8 percent-encoded.
        assert_eq!(
            fastdl_url("http://h", "models/\u{e9}.mdl", false).as_deref(),
            Some("http://h/models/%C3%A9.mdl")
        );
        for bad in [
            "ftp://h/x",
            "h/x",
            "file:///x",
            "http://",
            "http:///x",
            "http://u@h/x",
            "",
        ] {
            assert_eq!(fastdl_url(bad, "models/a.mdl", false), None, "{bad:?}");
        }
        assert_eq!(fastdl_url("http://h", "../etc/passwd", false), None);
        assert_eq!(fastdl_url("http://h", "", false), None);
    }

    #[test]
    fn gap_243_results_are_queued_polled_once_and_never_leave_pending_stuck() {
        let mut fetcher = WebHttpFetcher::with_loader(|url| match url {
            "http://h/x/models/ok.mdl" => Ok(b"IDST".to_vec()),
            _ => Err("HTTP status 404".to_string()),
        });
        assert!(!fetcher.has_pending());
        assert!(fetcher.start_fetch("http://h/x", "models/ok.mdl", false));
        assert!(fetcher.start_fetch("http://h/x", "models/missing.mdl", true));
        // A base the browser could not use is refused outright, with nothing left pending.
        assert!(!fetcher.start_fetch("gopher://h", "models/ok.mdl", false));
        assert!(
            !fetcher.has_pending(),
            "every started transfer has completed"
        );
        let mut results = fetcher.poll_completed();
        results.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].path, "models/missing.mdl");
        assert!(results[0].is_bz2 && results[0].data.is_err());
        assert_eq!(results[1].data.as_deref(), Ok(b"IDST".as_slice()));
        assert!(fetcher.poll_completed().is_empty());
    }

    #[test]
    fn gap_243_without_a_browser_the_real_transport_declines_to_start() {
        let mut fetcher = WebHttpFetcher::new();
        assert!(!fetcher.start_fetch("http://h", "models/a.mdl", false));
        assert!(!fetcher.has_pending());
    }

    #[test]
    fn gap_243_an_oversized_body_is_a_failed_transfer() {
        let mut fetcher = WebHttpFetcher::with_loader(|_| Ok(vec![0u8; MAX_BODY_BYTES + 1]));
        assert!(fetcher.start_fetch("http://h", "maps/huge.bsp", false));
        let results = fetcher.poll_completed();
        assert_eq!(results.len(), 1);
        assert!(results[0].data.is_err());
    }

    /// The whole download path of a web session: a missing resource is fetched, the bytes are
    /// stored through the same `ResourceFiles` the connection uses, and a clone of the `Vfs`
    /// (the renderer's) then finds the file.
    #[test]
    fn gap_243_http_download_lands_in_the_shared_vfs() {
        use cs_client::resource_files::VfsResourceFiles;
        use cs_clientcore::{ResourceFiles, ResourceManager, res_type};
        use cs_proto48::messages::ResourceEntry;

        let vfs = cs_vfs::Vfs::from_memory([("models/have.mdl".to_string(), b"HAVE".to_vec())]);
        let renderer = vfs.clone();
        let mut files = VfsResourceFiles::new(vfs);

        let entry = |name: &str, index: u16| ResourceEntry {
            res_type: res_type::MODEL,
            filename: name.to_string(),
            index,
            download_size: 4,
            flags: 0,
            md5: None,
            reserved: None,
        };
        let list = [entry("models/new.mdl", 2), entry("models/have.mdl", 3)];
        let mut manager = ResourceManager::default();
        manager
            .add_download_locations("http://cdn.example/cstrike")
            .unwrap();
        manager.begin(&list, &[], 1).unwrap();
        manager.estimate_missing(&files);

        // The mirror has the raw file but not a `.bz2` of it.
        let mut fetcher = WebHttpFetcher::with_loader(|url| match url {
            "http://cdn.example/cstrike/models/new.mdl" => Ok(b"IDST".to_vec()),
            _ => Err("HTTP status 404".to_string()),
        });
        let out = manager.batch_request_with_http(true, true, Some(&mut fetcher));
        assert!(!out.done && out.dlfiles.is_empty());
        let (downloaded, activity) = manager.poll_http(&mut fetcher, &mut files);
        assert!(activity);
        assert!(
            downloaded.is_empty(),
            "the .bz2 failed: the raw file is tried next"
        );
        let (downloaded, _) = manager.poll_http(&mut fetcher, &mut files);
        assert_eq!(downloaded, vec!["models/new.mdl".to_string()]);
        assert!(files.exists("models/new.mdl"));
        assert_eq!(renderer.read_bytes("models/new.mdl").unwrap(), b"IDST");
        // The file it already had was not touched.
        assert_eq!(renderer.read_bytes("models/have.mdl").unwrap(), b"HAVE");
    }
}
