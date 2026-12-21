//! Markdown image sources: local files, `file:` URLs and inline data
//! URLs, resolved against the workspace the session runs in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use rune::{Image, ImageCache};

/// Decoded bytes the cache may keep for markdown images before it
/// drops the oldest entries.
const MAX_DECODED_BYTES: usize = 48 * 1024 * 1024;
/// Most markdown images kept, including ones still decoding.
const MAX_ENTRIES: usize = 64;

/// One markdown image's source.
enum Source {
    /// A local file on this machine.
    File(PathBuf),
    /// Bytes carried inline by a `data:` URL.
    Data(Vec<u8>),
}

/// Resolved markdown images for the window, keyed by their source.
/// Holds decoded pictures so a re-render does not re-read or re-hash
/// them, and re-reads a file when its modification time or size moves.
#[derive(Clone, Default)]
pub struct MarkdownImages {
    entries: Arc<Mutex<Entries>>,
}

#[derive(Default)]
struct Entries {
    map: HashMap<String, Entry>,
    /// Insertion order, oldest first.
    order: Vec<String>,
}

struct Entry {
    /// The file stamp the picture was read at, `None` for data URLs.
    stamp: Option<Stamp>,
    image: Image,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl MarkdownImages {
    /// The picture for a markdown image source, or `None` when the
    /// source names nothing this app can load.
    pub fn image(&self, cache: &ImageCache, workspace: &Path, src: &str) -> Option<Image> {
        match parse_source(workspace, src)? {
            Source::Data(bytes) => {
                let key = format!("data:{}", src.trim());
                let mut entries = self.entries.lock().unwrap();
                if let Some(entry) = entries.map.get(&key) {
                    return Some(entry.image.clone());
                }
                let image = cache.load(bytes);
                entries.insert(
                    key,
                    Entry {
                        stamp: None,
                        image: image.clone(),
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
                entries.insert(
                    key,
                    Entry {
                        stamp: Some(stamp),
                        image: image.clone(),
                    },
                );
                Some(image)
            }
        }
    }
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
        Source::Data(_) => None,
    }
}

/// Parses a markdown image source into a file or inline bytes. Remote
/// URLs return `None`: this window has no HTTP client.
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
    if is_remote(src) {
        return None;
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

fn is_remote(src: &str) -> bool {
    let lower = src.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("//")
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
    fn remote_urls_are_left_alone() {
        let workspace = Path::new("/work/project");
        assert!(local_path(workspace, "https://example.com/diagram.png").is_none());
        assert!(local_path(workspace, "http://example.com/diagram.png").is_none());
    }

    #[test]
    fn a_workspace_relative_file_decodes_to_a_picture() {
        let cache = ImageCache::new(Arc::new(|| {}));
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
        let cache = ImageCache::new(Arc::new(|| {}));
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
        let cache = ImageCache::new(Arc::new(|| {}));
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
