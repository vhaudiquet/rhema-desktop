//! Markdown image sources: files on the active environment, `file:`
//! URLs, inline data URLs and remote `http(s)` URLs, resolved against
//! the workspace the session runs in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use rune::{Image, ImageCache};

use crate::state::{Cmd, Waker, wake};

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
    /// A local file on the remote environment's broker.
    RemoteFile(String),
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
    /// Remote URLs and file keys with a fetch in flight.
    loading: HashSet<String>,
    /// Remote URLs and file keys whose fetch failed; they stay broken
    /// instead of spawning a new request on every frame.
    failed: HashSet<String>,
    /// The reference token each failed remote file failed under, so a new
    /// message mentioning the same file retries it once.
    failed_reference: HashMap<String, String>,
    /// Bumped when a fetch completes or fails, so `poll` can tell the
    /// window to redraw.
    generation: u64,
    /// The generation `poll` last reported.
    seen_generation: u64,
    /// The render epoch, advanced by `poll` once a render has queried an image.
    epoch: u64,
    /// Whether an image was queried since the last `poll`, so the next poll
    /// starts a new render epoch.
    rendered: bool,
    /// The active remote environment, or `None` for a local session.
    scope: Option<String>,
    /// The worker command channel used for remote file reads.
    cmds: Option<std::sync::mpsc::Sender<Cmd>>,
    /// Next worker request id for a remote file.
    next_request: u64,
    /// Remote file requests in flight, keyed by request id.
    pending: HashMap<u64, PendingFile>,
}

struct Entry {
    /// The render epoch that last asked for the picture, so eviction keeps
    /// images the current view still draws instead of re-reading them every
    /// frame.
    used: u64,
    /// The file stamp the picture was read at, `None` for data URLs.
    stamp: Option<Stamp>,
    /// The rendered reference (session and message row) that last asked the broker for a remote file.
    /// A different reference means a later message mentions the same path,
    /// so its contents may have been rewritten and are read again.
    reference: Option<String>,
    image: Image,
    /// Whether the picture finished decoding or failed.
    settled: bool,
}

/// One remote file read in flight.
struct PendingFile {
    key: String,
    reference: String,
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

    /// Adds the worker command channel used for remote file reads.
    pub fn with_commands(self, cmds: std::sync::mpsc::Sender<Cmd>) -> Self {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cmds = Some(cmds);
        self
    }

    /// Sets the active remote environment. Changing it drops cached
    /// pictures so one environment's files never appear in another.
    pub fn set_scope(&self, scope: Option<String>) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries.scope == scope {
            return;
        }
        entries.scope = scope;
        entries.map.clear();
        entries.order.clear();
        entries.loading.clear();
        entries.failed.clear();
        entries.failed_reference.clear();
        entries.pending.clear();
        entries.rendered = false;
        entries.generation += 1;
    }

    fn is_remote(&self) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .scope
            .is_some()
    }

    /// The picture for a markdown image source, or `None` when the
    /// source names nothing this app can load or its fetch has not
    /// finished yet.
    #[cfg(test)]
    pub fn image(&self, cache: &Arc<ImageCache>, workspace: &Path, src: &str) -> Option<Image> {
        self.image_for(cache, workspace, src, "")
    }

    /// The picture for a markdown image source as seen from one rendered
    /// reference (a message row's stable content key). A remote file keeps
    /// its cached picture while it is read again whenever a new reference
    /// mentions it, so a rewritten file shows its updated picture.
    pub fn image_for(
        &self,
        cache: &Arc<ImageCache>,
        workspace: &Path,
        src: &str,
        reference: &str,
    ) -> Option<Image> {
        let remote = self.is_remote();
        match parse_source_in(workspace, src, remote)? {
            Source::Data(bytes) => {
                let key = format!("data:{}", src.trim());
                let mut entries = self
                    .entries
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                entries.rendered = true;
                let epoch = entries.epoch;
                if let Some(entry) = entries.map.get_mut(&key) {
                    entry.used = epoch;
                    return Some(entry.image.clone());
                }
                let image = cache.load(bytes);
                let settled = settled(&image);
                entries.insert(
                    key,
                    Entry {
                        used: 0,
                        stamp: None,
                        reference: None,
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
                let mut entries = self
                    .entries
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                entries.rendered = true;
                let epoch = entries.epoch;
                if let Some(entry) = entries.map.get_mut(&key)
                    && entry.stamp == Some(stamp)
                {
                    entry.used = epoch;
                    return Some(entry.image.clone());
                }
                let bytes = std::fs::read(&path).ok()?;
                let image = cache.load(bytes);
                let settled = settled(&image);
                entries.insert(
                    key,
                    Entry {
                        used: 0,
                        stamp: Some(stamp),
                        reference: None,
                        image: image.clone(),
                        settled,
                    },
                );
                Some(image)
            }
            Source::RemoteFile(raw) => self.remote_file(workspace, raw, reference),
            Source::Remote(url) => self.remote(cache, url),
        }
    }

    /// True while a remote source's first fetch is still in flight or
    /// its picture has not finished decoding.
    pub fn is_loading(&self, workspace: &Path, src: &str) -> bool {
        let remote = self.is_remote();
        let Some(source) = parse_source_in(workspace, src, remote) else {
            return false;
        };
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match source {
            Source::Remote(url) => {
                entries.loading.contains(&url)
                    || entries
                        .map
                        .get(&remote_key(&url))
                        .is_some_and(|entry| !entry.settled)
            }
            Source::RemoteFile(raw) => {
                let key = remote_file_key(workspace, &raw);
                entries.loading.contains(&key)
                    || entries.map.get(&key).is_some_and(|entry| !entry.settled)
            }
            Source::File(_) | Source::Data(_) => false,
        }
    }

    /// True when a remote source's fetch or decode failed and stays
    /// broken.
    pub fn is_failed(&self, workspace: &Path, src: &str) -> bool {
        let remote = self.is_remote();
        let Some(source) = parse_source_in(workspace, src, remote) else {
            return false;
        };
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match source {
            Source::Remote(url) => {
                entries.failed.contains(&url)
                    || entries
                        .map
                        .get(&remote_key(&url))
                        .is_some_and(|entry| entry.image.error().is_some())
            }
            Source::RemoteFile(raw) => {
                let key = remote_file_key(workspace, &raw);
                entries.failed.contains(&key)
                    || entries
                        .map
                        .get(&key)
                        .is_some_and(|entry| entry.image.error().is_some())
            }
            Source::File(_) | Source::Data(_) => false,
        }
    }

    /// Records the worker's answer for one remote file request.
    pub fn complete(
        &self,
        cache: &Arc<ImageCache>,
        request: u64,
        data: Option<String>,
        error: Option<String>,
    ) {
        let mut state = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(PendingFile { key, reference }) = state.pending.remove(&request) else {
            return;
        };
        state.loading.remove(&key);
        state.failed.remove(&key);
        state.failed_reference.remove(&key);
        let decoded = if error.is_none() {
            data.and_then(|b64| {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD
                    .decode(b64.as_bytes())
                    .ok()
            })
        } else {
            None
        };
        match decoded {
            Some(bytes) => {
                let image = cache.load(bytes);
                let settled = settled(&image);
                state.insert(
                    key,
                    Entry {
                        used: 0,
                        stamp: None,
                        reference: Some(reference),
                        image,
                        settled,
                    },
                );
            }
            None => {
                // A refresh that fails replaces the stale picture with the
                // same unavailable state a deleted local file renders as.
                state.map.remove(&key);
                state.order.retain(|entry| entry != &key);
                state.failed.insert(key.clone());
                state.failed_reference.insert(key, reference);
            }
        }
        state.generation += 1;
    }

    /// Requests one local file from the remote broker. The response
    /// arrives later as `UiEvent::ImageData`. A new `reference` (a later
    /// message mentioning the same path) reads the file again while the
    /// cached picture stays on screen; the same reference reuses it.
    fn remote_file(&self, workspace: &Path, src: String, reference: &str) -> Option<Image> {
        let key = remote_file_key(workspace, &src);
        let mut state = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.rendered = true;
        let epoch = state.epoch;
        let cached = state
            .map
            .get_mut(&key)
            .filter(|entry| entry.reference.as_deref() == Some(reference))
            .map(|entry| {
                entry.used = epoch;
                entry.image.clone()
            });
        if cached.is_some() {
            return cached;
        }
        if state.loading.contains(&key) || state.loading.len() >= MAX_REMOTE_FETCHES {
            return state.map.get_mut(&key).map(|entry| {
                entry.used = epoch;
                entry.image.clone()
            });
        }
        if state.failed.contains(&key) {
            if state.failed_reference.get(&key).map(String::as_str) == Some(reference) {
                return None;
            }
            state.failed.remove(&key);
            state.failed_reference.remove(&key);
        }
        let Some(cmds) = state.cmds.clone() else {
            state.failed.insert(key.clone());
            state.failed_reference.insert(key, reference.to_owned());
            state.generation += 1;
            drop(state);
            wake(&self.waker);
            return None;
        };
        state.next_request = state.next_request.wrapping_add(1).max(1);
        let request = state.next_request;
        state.loading.insert(key.clone());
        state.pending.insert(
            request,
            PendingFile {
                key: key.clone(),
                reference: reference.to_owned(),
            },
        );
        let previous = state.map.get_mut(&key).map(|entry| {
            entry.used = epoch;
            entry.image.clone()
        });
        drop(state);
        let sent = cmds.send(Cmd::ReadImage {
            request,
            workspace: workspace.to_path_buf(),
            src,
        });
        if sent.is_err() {
            let mut state = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.loading.remove(&key);
            state.pending.remove(&request);
            state.failed.insert(key.clone());
            state.failed_reference.insert(key, reference.to_owned());
            state.generation += 1;
            drop(state);
            wake(&self.waker);
        }
        previous
    }

    /// True when a fetch finished or a picture decoded since the last
    /// call, so the window should redraw.
    pub fn poll(&self) -> bool {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries.rendered {
            entries.rendered = false;
            entries.epoch = entries.epoch.saturating_add(1);
            entries.trim();
        }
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
        let mut state = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.rendered = true;
        let epoch = state.epoch;
        if let Some(entry) = state.map.get_mut(&key) {
            entry.used = epoch;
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
            let mut state = entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.loading.remove(&fetch_url);
            match image {
                Ok(image) => {
                    let settled = settled(&image);
                    state.insert(
                        remote_key(&fetch_url),
                        Entry {
                            used: 0,
                            stamp: None,
                            reference: None,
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

fn remote_file_key(workspace: &Path, src: &str) -> String {
    format!("remote-file:{}:{src}", workspace.to_string_lossy())
}

impl Entries {
    fn insert(&mut self, key: String, mut entry: Entry) {
        entry.used = self.epoch;
        if self.map.contains_key(&key) {
            self.order.retain(|existing| existing != &key);
        }
        self.order.push(key.clone());
        self.map.insert(key, entry);
        self.trim();
    }

    /// Drops the least recently rendered entries over the count or decoded
    /// byte budget. Entries the last render still asked for are pinned: a
    /// gallery of images larger than the budget must stay cached instead of
    /// evicting and re-reading its own pictures every frame.
    fn trim(&mut self) {
        while self.order.len() > MAX_ENTRIES {
            if !self.evict_oldest() {
                break;
            }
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
            if !self.evict_oldest() {
                break;
            }
        }
    }

    /// Evicts the oldest entry not touched by the current or previous
    /// render. Returns whether an entry was removed.
    fn evict_oldest(&mut self) -> bool {
        let Some(position) = self.order.iter().position(|key| {
            self.map
                .get(key)
                .is_some_and(|entry| entry.used.saturating_add(1) < self.epoch)
        }) else {
            return false;
        };
        let key = self.order.remove(position);
        self.map.remove(&key);
        true
    }
}

/// The local file a markdown image source names, when it names one.
pub fn local_path(workspace: &Path, src: &str) -> Option<PathBuf> {
    rhema_desktop_backend::files::resolve_markdown_file(workspace, src)
}

fn clean_source(src: &str) -> &str {
    let src = src.trim();
    src.strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(src)
        .trim()
}

/// Parses a markdown image source into a local file, inline bytes or a
/// remote URL. On a remote environment local files stay raw sources
/// for the broker to resolve on its own filesystem.
fn parse_source_in(workspace: &Path, src: &str, remote: bool) -> Option<Source> {
    let src = clean_source(src);
    if src.is_empty() {
        return None;
    }
    if let Some(rest) = src.strip_prefix("data:") {
        return decode_data_url(rest).map(Source::Data);
    }
    if let Some(url) = remote_url(src) {
        return Some(Source::Remote(url));
    }
    if remote {
        return Some(Source::RemoteFile(src.to_owned()));
    }
    let path = rhema_desktop_backend::files::resolve_markdown_file(workspace, src)?;
    Some(Source::File(path))
}

#[cfg(test)]
fn parse_source(workspace: &Path, src: &str) -> Option<Source> {
    parse_source_in(workspace, src, false)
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
    fn a_local_image_is_reloaded_after_the_file_changes() {
        let workspace =
            std::env::temp_dir().join(format!("rhema-md-reload-{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        let file = workspace.join("shot.png");
        std::fs::write(&file, include_bytes!("../assets/logo.png")).unwrap();
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let images = MarkdownImages::default();
        let first = images
            .image(&cache, &workspace, "shot.png")
            .expect("the first image loads");
        assert!(first.wait().is_ok());
        std::fs::write(&file, include_bytes!("../assets/demo-screenshot.png")).unwrap();
        let second = images
            .image(&cache, &workspace, "shot.png")
            .expect("the changed image loads");
        assert!(second.wait().is_ok());
        assert_ne!(
            first.id(),
            second.id(),
            "the updated file replaces the cached picture"
        );
        std::fs::remove_dir_all(&workspace).ok();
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

    #[test]
    fn a_remote_file_is_read_through_the_worker() {
        use base64::Engine as _;

        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (cmds, rx) = std::sync::mpsc::channel();
        let images = MarkdownImages::default().with_commands(cmds);
        images.set_scope(Some("box".to_owned()));
        let workspace = Path::new("/remote/project");
        assert!(
            images.image(&cache, workspace, ".rhema/shot.png").is_none(),
            "the first call requests the file"
        );
        let Ok(Cmd::ReadImage {
            request,
            workspace: requested,
            src,
        }) = rx.recv_timeout(Duration::from_secs(1))
        else {
            panic!("the remote image request reaches the worker");
        };
        assert_eq!(requested, workspace);
        assert_eq!(src, ".rhema/shot.png");
        assert!(images.is_loading(workspace, ".rhema/shot.png"));
        let b64 =
            base64::engine::general_purpose::STANDARD.encode(include_bytes!("../assets/logo.png"));
        images.complete(&cache, request, Some(b64), None);
        assert!(images.poll());
        let image = images
            .image(&cache, workspace, ".rhema/shot.png")
            .expect("the fetched file is cached");
        assert!(image.wait().is_ok(), "the fetched png decodes");
        let _ = images.poll();
        assert!(!images.is_loading(workspace, ".rhema/shot.png"));
        assert!(!images.is_failed(workspace, ".rhema/shot.png"));
    }

    #[test]
    fn a_remote_file_is_read_again_when_a_new_message_mentions_it() {
        use base64::Engine as _;

        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (cmds, rx) = std::sync::mpsc::channel();
        let images = MarkdownImages::default().with_commands(cmds);
        images.set_scope(Some("box".to_owned()));
        let workspace = Path::new("/remote/project");
        assert!(
            images
                .image_for(
                    &cache,
                    workspace,
                    ".rhema/shot.png",
                    "s:assistant-0-content"
                )
                .is_none(),
            "the first message requests the file"
        );
        let Ok(Cmd::ReadImage { request, .. }) = rx.recv_timeout(Duration::from_secs(1)) else {
            panic!("the remote image request reaches the worker");
        };
        let logo =
            base64::engine::general_purpose::STANDARD.encode(include_bytes!("../assets/logo.png"));
        images.complete(&cache, request, Some(logo), None);
        let _ = images.poll();
        let first = images
            .image_for(
                &cache,
                workspace,
                ".rhema/shot.png",
                "s:assistant-0-content",
            )
            .expect("the fetched file is cached");
        assert!(first.wait().is_ok());
        assert!(
            images
                .image_for(
                    &cache,
                    workspace,
                    ".rhema/shot.png",
                    "s:assistant-0-content"
                )
                .is_some()
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "the same message reference reuses the cached picture"
        );

        // A later message references the same path after the file changed.
        let shown = images
            .image_for(
                &cache,
                workspace,
                ".rhema/shot.png",
                "s:assistant-2-content",
            )
            .expect("the previous picture stays on screen while re-reading");
        assert_eq!(shown.id(), first.id());
        let Ok(Cmd::ReadImage { request, .. }) = rx.recv_timeout(Duration::from_secs(1)) else {
            panic!("a new message reference reads the remote file again");
        };
        let updated = base64::engine::general_purpose::STANDARD
            .encode(include_bytes!("../assets/demo-screenshot.png"));
        images.complete(&cache, request, Some(updated), None);
        assert!(images.poll(), "the refreshed picture asks for a redraw");
        let second = images
            .image_for(
                &cache,
                workspace,
                ".rhema/shot.png",
                "s:assistant-2-content",
            )
            .expect("the refreshed picture is cached");
        assert!(second.wait().is_ok());
        assert_ne!(
            first.id(),
            second.id(),
            "the updated file replaces the cached picture"
        );
    }

    #[test]
    fn a_failed_remote_file_is_retried_by_a_new_message() {
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (cmds, rx) = std::sync::mpsc::channel();
        let images = MarkdownImages::default().with_commands(cmds);
        images.set_scope(Some("box".to_owned()));
        let workspace = Path::new("/remote/project");
        assert!(
            images
                .image_for(
                    &cache,
                    workspace,
                    ".rhema/shot.png",
                    "s:assistant-0-content"
                )
                .is_none()
        );
        let Ok(Cmd::ReadImage { request, .. }) = rx.recv_timeout(Duration::from_secs(1)) else {
            panic!("the remote image request reaches the worker");
        };
        images.complete(&cache, request, None, Some("missing".to_owned()));
        assert!(
            images
                .image_for(
                    &cache,
                    workspace,
                    ".rhema/shot.png",
                    "s:assistant-0-content"
                )
                .is_none()
        );
        assert!(
            images
                .image_for(
                    &cache,
                    workspace,
                    ".rhema/shot.png",
                    "s:assistant-2-content"
                )
                .is_none(),
            "a new message retries the missing file once"
        );
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(1)),
                Ok(Cmd::ReadImage { .. })
            ),
            "the new message's reference requests the file again"
        );
    }

    #[test]
    fn a_failed_remote_file_stays_broken() {
        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (cmds, rx) = std::sync::mpsc::channel();
        let images = MarkdownImages::default().with_commands(cmds);
        images.set_scope(Some("box".to_owned()));
        let workspace = Path::new("/remote/project");
        assert!(
            images
                .image(&cache, workspace, ".rhema/missing.png")
                .is_none()
        );
        let Ok(Cmd::ReadImage { request, .. }) = rx.recv_timeout(Duration::from_secs(1)) else {
            panic!("the remote image request reaches the worker");
        };
        images.complete(
            &cache,
            request,
            None,
            Some("cannot read the file".to_owned()),
        );
        assert!(images.is_failed(workspace, ".rhema/missing.png"));
        assert!(
            images
                .image(&cache, workspace, ".rhema/missing.png")
                .is_none()
        );
    }

    #[test]
    fn a_large_remote_gallery_stays_cached_between_renders() {
        use base64::Engine as _;

        let cache = Arc::new(ImageCache::new(Arc::new(|| {})));
        let (cmds, rx) = std::sync::mpsc::channel();
        let images = MarkdownImages::default().with_commands(cmds);
        images.set_scope(Some("box".to_owned()));
        let workspace = Path::new("/remote/project");
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000"><rect width="1000" height="1000" fill="#123456"/></svg>"##;
        let b64 = base64::engine::general_purpose::STANDARD.encode(svg);
        let sources: Vec<String> = (0..5).map(|n| format!("shot{n}.png")).collect();
        let mut ready = [false; 5];
        let mut requests = 0;
        // Decoding happens on worker threads. Poll until they settle with
        // a real deadline rather than a fixed loop count that can expire
        // first on a loaded machine.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            // Each render asks the gallery for every item, as `gallery::view` does.
            for (n, src) in sources.iter().enumerate() {
                if let Some(image) = images.image_for(&cache, workspace, src, "ref")
                    && image.is_ready()
                {
                    ready[n] = true;
                }
            }
            while let Ok(Cmd::ReadImage { request, .. }) = rx.try_recv() {
                requests += 1;
                images.complete(&cache, request, Some(b64.clone()), None);
            }
            images.poll();
            if ready.iter().all(|&done| done) || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ready.iter().all(|&done| done), "all five pictures decode");
        assert_eq!(requests, 5, "five images need five broker reads");
        for _ in 0..5 {
            for src in &sources {
                assert!(
                    images.image_for(&cache, workspace, src, "ref").is_some(),
                    "a visible image stays cached instead of being evicted"
                );
            }
            images.poll();
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "rendering the gallery again does not re-read its images"
        );
    }
}
