//! Markdown image sources: local files, `file:` URLs, inline data
//! URLs and remote `http(s)` URLs, resolved against the workspace the
//! session runs in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use rune::{Image, ImageCache};

use crate::state::{Waker, wake};

/// Decoded bytes the cache may keep for markdown images before it
/// drops the oldest entries.
const MAX_DECODED_BYTES: usize = 48 * 1024 * 1024;
/// Most markdown images kept, including ones still decoding.
const MAX_ENTRIES: usize = 64;
/// Largest response body accepted for one remote image.
const MAX_REMOTE_BYTES: usize = 32 * 1024 * 1024;
/// Most remote image requests in flight at once.
const MAX_REMOTE_FETCHES: usize = 8;
/// Total time allowed for one remote image request.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(30);

/// One markdown image's source.
enum Source {
    /// A local file on this machine.
    File(PathBuf),
    /// Bytes carried inline by a `data:` URL.
    Data(Vec<u8>),
    /// An `http` or `https` URL fetched in the background.
    Remote(String),
}

/// Resolved markdown images for the window, keyed by their source.
/// Holds decoded pictures so a re-render does not re-read or re-hash
/// them, and re-reads a file when its modification time or size moves.
#[derive(Clone)]
pub struct MarkdownImages {
    entries: Arc<Mutex<Entries>>,
    waker: Waker,
}

impl Default for MarkdownImages {
    fn default() -> Self {
        Self::new(Waker::default())
    }
}

#[derive(Default)]
struct Entries {
    map: HashMap<String, Entry>,
    /// Insertion order, oldest first.
    order: Vec<String>,
    /// Remote URLs with a fetch in flight.
    loading: HashSet<String>,
    /// Remote URLs whose fetch failed; they stay broken instead of
    /// spawning a new request on every frame.
    failed: HashSet<String>,
    /// Bumped when a fetch completes or fails, so `poll` can tell the
    /// window to redraw.
    generation: u64,
    /// The generation `poll` last reported.
    seen_generation: u64,
}

struct Entry {
    /// The file stamp the picture was read at, `None` for data URLs.
    stamp: Option<Stamp>,
    image: Image,
    /// Whether the picture finished decoding or failed.
    settled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl MarkdownImages {
    /// Resolved markdown images that wake `waker` when a remote fetch
    /// finishes.
    pub fn new(waker: Waker) -> Self {
        Self {
            entries: Arc::default(),
            waker,
        }
    }

    /// The picture for a markdown image source, or `None` when the
    /// source names nothing this app can load or its remote fetch has
    /// not finished yet.
    pub fn image(&self, cache: &Arc<ImageCache>, workspace: &Path, src: &str) -> Option<Image> {
        match parse_source(workspace, src)? {
            Source::Data(bytes) => {
                let key = format!("data:{}", src.trim());
                let mut entries = self.entries.lock().unwrap();
                if let Some(entry) = entries.map.get(&key) {
                    return Some(entry.image.clone());
                }
                let image = cache.load(bytes);
                let settled = settled(&image);
                entries.insert(
                    key,
                    Entry {
                        stamp: None,
                        image: image.clone(),
                        settled,
                    },
                );
                Some(image)
            }
            Source::File(path) => {
                let meta = std::fs::metadata(&path).ok()?;
                if !meta.is_file() {
                    return None;
                }
                let stamp = Stamp {
                    modified: meta.modified().ok(),
                    len: meta.len(),
                };
                let key = path.to_string_lossy().into_owned();
                let mut entries = self.entries.lock().unwrap();
                if let Some(entry) = entries.map.get(&key)
                    && entry.stamp == Some(stamp)
                {
                    return Some(entry.image.clone());
                }
                let bytes = std::fs::read(&path).ok()?;
                let image = cache.load(bytes);
                let settled = settled(&image);
                entries.insert(
                    key,
                    Entry {
                        stamp: Some(stamp),
                        image: image.clone(),
                        settled,
                    },
                );
                Some(image)
            }
            Source::Remote(url) => self.remote(cache, url),
        }
    }

    /// True while a remote URL's first fetch is still in flight or its
    /// picture has not finished decoding.
    pub fn is_loading(&self, workspace: &Path, src: &str) -> bool {
        let Some(Source::Remote(url)) = parse_source(workspace, src) else {
            return false;
        };
        let entries = self.entries.lock().unwrap();
        entries.loading.contains(&url)
            || entries
                .map
                .get(&remote_key(&url))
                .is_some_and(|entry| !entry.settled)
    }

    /// True when a remote URL's fetch or decode failed and stays broken.
    pub fn is_failed(&self, workspace: &Path, src: &str) -> bool {
        let Some(Source::Remote(url)) = parse_source(workspace, src) else {
            return false;
        };
        let entries = self.entries.lock().unwrap();
        entries.failed.contains(&url)
            || entries
                .map
                .get(&remote_key(&url))
                .is_some_and(|entry| entry.image.error().is_some())
    }

    /// True when a fetch finished or a picture decoded since the last
    /// call, so the window should redraw.
    pub fn poll(&self) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let mut changed = entries.generation != entries.seen_generation;
        entries.seen_generation = entries.generation;
        for entry in entries.map.values_mut() {
            if !entry.settled && settled(&entry.image) {
                entry.settled = true;
                changed = true;
            }
        }
        changed
    }

    /// The cached picture for a remote URL, starting a background fetch
    /// the first time the URL is seen.
    fn remote(&self, cache: &Arc<ImageCache>, url: String) -> Option<Image> {
        let key = remote_key(&url);
        let mut state = self.entries.lock().unwrap();
        if let Some(entry) = state.map.get(&key) {
            return Some(entry.image.clone());
        }
        if state.failed.contains(&url)
            || state.loading.contains(&url)
            || state.loading.len() >= MAX_REMOTE_FETCHES
        {
            return None;
        }
        state.loading.insert(url.clone());
        let Some(runtime) = http_runtime() else {
            state.loading.remove(&url);
            state.failed.insert(url);
            state.generation += 1;
            drop(state);
            wake(&self.waker);
            return None;
        };
        let entries = self.entries.clone();
        let cache = cache.clone();
        let waker = self.waker.clone();
        let fetch_url = url.clone();
        runtime.spawn(async move {
            let result = fetch_remote(&fetch_url).await;
            let image = result.map(|bytes| cache.load(bytes));
            let mut state = entries.lock().unwrap();
            state.loading.remove(&fetch_url);
            match image {
                Ok(image) => {
                    let settled = settled(&image);
                    state.insert(
                        remote_key(&fetch_url),
                        Entry {
                            stamp: None,
                            image,
                            settled,
                        },
                    );
                    state.generation += 1;
                }
                Err(_) => {
                    state.failed.insert(fetch_url);
                    state.generation += 1;
                }
            }
            drop(state);
            wake(&waker);
        });
        None
    }
}

/// The shared runtime for remote image fetches, started on first use.
fn http_runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("rhema-image-http")
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
}

/// The shared HTTP client for remote images. It uses the same bounded
/// DNS and connect settings as the provider clients.
fn http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            rhema_provider::http::client_builder()
                .user_agent(concat!("rhema-desktop/", env!("CARGO_PKG_VERSION")))
                .timeout(REMOTE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(5))
                .build()
                .map_err(|err| format!("cannot build the image HTTP client: {err}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Fetches one remote image, refusing bodies over `MAX_REMOTE_BYTES`.
async fn fetch_remote(url: &str) -> Result<Vec<u8>, String> {
    let client = http_client()?;
    let mut response = client
        .get(url)
        .header("Accept", "image/*,*/*;q=0.8")
        .send()
        .await
        .map_err(|err| err.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    if let Some(length) = response.content_length()
        && length > MAX_REMOTE_BYTES as u64
    {
        return Err(format!(
            "image is {length} bytes, over the {MAX_REMOTE_BYTES} byte limit"
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        if bytes.len().saturating_add(chunk.len()) > MAX_REMOTE_BYTES {
            return Err(format!("image is over the {MAX_REMOTE_BYTES} byte limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Whether the picture finished decoding or failed.
fn settled(image: &Image) -> bool {
    image.is_ready() || image.error().is_some()
}

fn remote_key(url: &str) -> String {
    format!("url:{url}")
}

impl Entries {
    fn insert(&mut self, key: String, entry: Entry) {
        if self.map.contains_key(&key) {
            self.order.retain(|existing| existing != &key);
        }
        self.order.push(key.clone());
        self.map.insert(key, entry);
        while self.order.len() > MAX_ENTRIES {
            self.evict_oldest();
        }
        while self.order.len() > 1 {
            let total: usize = self
                .order
                .iter()
                .filter_map(|key| self.map.get(key))
                .map(|entry| entry.image.decoded_bytes())
                .sum();
            if total <= MAX_DECODED_BYTES {
                break;
            }
            self.evict_oldest();
        }
    }

    fn evict_oldest(&mut self) {
        if !self.order.is_empty() {
            let oldest = self.order.remove(0);
            self.map.remove(&oldest);
        }
    }
}

/// The local file a markdown image source names, when it names one.
pub fn local_path(workspace: &Path, src: &str) -> Option<PathBuf> {
    match parse_source(workspace, src)? {
        Source::File(path) => Some(path),
        Source::Data(_) | Source::Remote(_) => None,
    }
}

/// Parses a markdown image source into a local file, inline bytes or a
/// remote URL.
fn parse_source(workspace: &Path, src: &str) -> Option<Source> {
    let src = src.trim();
    let src = src
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(src)
        .trim();
    if src.is_empty() {
        return None;
    }
    if let Some(rest) = src.strip_prefix("data:") {
        return decode_data_url(rest).map(Source::Data);
    }
    if let Some(url) = remote_url(src) {
        return Some(Source::Remote(url));
    }
    let decoded = if let Some(rest) = src.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        Some(percent_decode(rest))
    } else if let Some(rest) = src.strip_prefix("file:") {
        Some(percent_decode(rest))
    } else if let Some(rest) = src.strip_prefix("~/") {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(rest)
                .to_string_lossy()
                .into_owned()
        })
    } else {
        None
    };
    let text = decoded.clone().unwrap_or_else(|| src.to_owned());
    let path = resolve(workspace, &text);
    if path.exists() {
        return Some(Source::File(path));
    }
    // A plain link may percent-encode spaces or non-ASCII bytes.
    if decoded.is_none() {
        let decoded = percent_decode(src);
        if decoded != text {
            let candidate = resolve(workspace, &decoded);
            if candidate.exists() {
                return Some(Source::File(candidate));
            }
        }
    }
    Some(Source::File(path))
}

fn resolve(workspace: &Path, text: &str) -> PathBuf {
    let path = PathBuf::from(text);
    if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    }
}

/// The remote URL a markdown source names, if it names one. A
/// protocol-relative `//host/path` link uses HTTPS.
fn remote_url(src: &str) -> Option<String> {
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(src.to_owned())
    } else if src.starts_with("//") {
        Some(format!("https:{src}"))
    } else {
        None
    }
}

fn decode_data_url(rest: &str) -> Option<Vec<u8>> {
    let (meta, data) = rest.split_once(',')?;
    if meta
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"))
    {
        use base64::Engine as _;
        let clean: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(clean.as_bytes())
            .ok()
    } else {
        Some(percent_decode_bytes(data))
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = percent_decode_bytes(text);
    String::from_utf8(bytes).unwrap_or_else(|_| text.to_owned())
}

fn percent_decode_bytes(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    out
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_sources_join_the_workspace() {
        let workspace = Path::new("/work/project");
        assert_eq!(
            local_path(workspace, ".rhema/workspace-picker.png"),
            Some(PathBuf::from("/work/project/.rhema/workspace-picker.png"))
        );
        assert_eq!(
            local_path(workspace, "assets/demo screenshot.png"),
            Some(PathBuf::from("/work/project/assets/demo screenshot.png"))
        );
    }

    #[test]
    fn absolute_and_file_url_sources_keep_their_path() {
        let workspace = Path::new("/work/project");
        assert_eq!(
            local_path(workspace, "/tmp/shot.png"),
            Some(PathBuf::from("/tmp/shot.png"))
        );
        assert_eq!(
            local_path(workspace, "file:///tmp/shot.png"),
            Some(PathBuf::from("/tmp/shot.png"))
        );
        assert_eq!(
            local_path(workspace, "file://localhost/tmp/my%20shot.png"),
            Some(PathBuf::from("/tmp/my shot.png"))
        );
        assert_eq!(
            local_path(workspace, "<assets/shot.png>"),
            Some(PathBuf::from("/work/project/assets/shot.png"))
        );
    }

    #[test]
    fn percent_encoded_links_decode_to_the_existing_file() {
        let workspace = std::env::temp_dir().join(format!("rhema-md-image-{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        let file = workspace.join("my shot.png");
        std::fs::write(&file, b"placeholder").unwrap();
        assert_eq!(local_path(&workspace, "my%20shot.png"), Some(file));
        std::fs::remove_dir_all(&workspace).ok();
    }

    #[test]
    fn remote_urls_have_no_local_path() {
        let workspace = Path::new("/work/project");
        assert!(local_path(workspace, "https://example.com/diagram.png").is_none());
        assert!(local_path(workspace, "http://example.com/diagram.png").is_none());
    }

    #[test]
    fn http_and_protocol_relative_sources_become_remote_urls() {
        let workspace = Path::new("/work/project");
        assert!(matches!(
            parse_source(workspace, "https://example.com/diagram.png"),
            Some(Source::Remote(url)) if url == "https://example.com/diagram.png"
        ));
        assert!(matches!(
            parse_source(workspace, "http://example.com/diagram.png"),
            Some(Source::Remote(url)) if url == "http://example.com/diagram.png"
        ));
        assert!(matches!(
            parse_source(workspace, "//cdn.example.com/diagram.png"),
            Some(Source::Remote(url)) if url == "https://cdn.example.com/diagram.png"
        ));
    }

    /// Serves one HTTP response on a loopback port and returns its URL.
    fn serve_once(
        status: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_owned();
        let content_type = content_type.to_owned();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        });
        (format!("http://{addr}/image.png"), server)
    }

    #[test]
    fn a_remote_http_image_loads_and_wakes_the_window() {
        let png = include_bytes!("../assets/logo.png").to_vec();
        let (url, server) = serve_once("200 OK", "image/png", png);
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (tx, rx) = std::sync::mpsc::channel();
        let waker = crate::state::Waker::default();
        waker.set(move || {
            let _ = tx.send(());
        });
        let images = MarkdownImages::new(waker);
        assert!(
            images.image(&cache, Path::new("/"), &url).is_none(),
            "the first call starts the fetch"
        );
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the fetch wakes the window");
        assert!(images.poll(), "the finished fetch asks for a redraw");
        let image = images
            .image(&cache, Path::new("/"), &url)
            .expect("the fetched image is cached");
        assert!(image.wait().is_ok(), "the fetched png decodes");
        let _ = images.poll();
        assert!(!images.poll(), "nothing changes once the image settles");
        server.join().unwrap();
    }

    #[test]
    fn a_failed_remote_image_is_not_fetched_again() {
        let (url, server) = serve_once("404 Not Found", "text/plain", b"missing".to_vec());
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (tx, rx) = std::sync::mpsc::channel();
        let waker = crate::state::Waker::default();
        waker.set(move || {
            let _ = tx.send(());
        });
        let images = MarkdownImages::new(waker);
        assert!(images.image(&cache, Path::new("/"), &url).is_none());
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the failure wakes the window");
        assert!(images.image(&cache, Path::new("/"), &url).is_none());
        let state = images.entries.lock().unwrap();
        assert!(state.failed.contains(&url));
        assert!(!state.loading.contains(&url));
        drop(state);
        server.join().unwrap();
    }

    #[test]
    fn a_remote_image_over_the_size_limit_fails() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_REMOTE_BYTES + 1
            );
            let _ = stream.write_all(head.as_bytes());
        });
        let url = format!("http://{addr}/huge.png");
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (tx, rx) = std::sync::mpsc::channel();
        let waker = crate::state::Waker::default();
        waker.set(move || {
            let _ = tx.send(());
        });
        let images = MarkdownImages::new(waker);
        assert!(images.image(&cache, Path::new("/"), &url).is_none());
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the rejected fetch wakes the window");
        assert!(images.image(&cache, Path::new("/"), &url).is_none());
        assert!(images.entries.lock().unwrap().failed.contains(&url));
        server.join().unwrap();
    }

    #[test]
    fn a_workspace_relative_file_decodes_to_a_picture() {
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
        let images = MarkdownImages::default();
        let image = images
            .image(&cache, workspace, "assets/logo.png")
            .expect("the logo is a local image");
        assert!(image.wait().is_ok(), "the logo decodes");
        let again = images
            .image(&cache, workspace, "assets/logo.png")
            .expect("the cached image is returned");
        assert_eq!(image.id(), again.id());
    }

    #[test]
    fn a_data_url_image_decodes() {
        use base64::Engine as _;
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let bytes = include_bytes!("../assets/logo.png");
        let src = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        let image = MarkdownImages::default()
            .image(&cache, Path::new("/"), &src)
            .expect("a data url loads");
        assert!(image.wait().is_ok(), "the inline png decodes");
    }

    #[test]
    fn a_missing_file_and_empty_source_yield_nothing() {
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let workspace = Path::new("/work/project");
        let images = MarkdownImages::default();
        assert!(images.image(&cache, workspace, "").is_none());
        assert!(images.image(&cache, workspace, "   ").is_none());
        assert!(
            images
                .image(&cache, workspace, "assets/does-not-exist.png")
                .is_none()
        );
    }
}
