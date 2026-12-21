//! Markdown image file resolution shared by the window, worker, and
//! remote broker.

use std::path::{Path, PathBuf};

/// Largest local markdown image accepted from a remote environment.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// The local file a markdown image source names, when it names one.
/// Data URLs and `http(s)` sources return `None`; the window handles
/// those itself.
pub fn resolve_markdown_file(workspace: &Path, src: &str) -> Option<PathBuf> {
    let src = clean_source(src);
    if src.is_empty() || src.starts_with("data:") || remote_url(src).is_some() {
        return None;
    }
    let decoded = if let Some(rest) = src.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        Some(percent_decode(rest))
    } else if let Some(rest) = src.strip_prefix("file:") {
        Some(percent_decode(rest))
    } else if let Some(rest) = src.strip_prefix("~/") {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join(rest)
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };
    let text = decoded.clone().unwrap_or_else(|| src.to_owned());
    let path = resolve(workspace, &text);
    if path.is_file() {
        return Some(path);
    }
    // A plain link may percent-encode spaces or non-ASCII bytes.
    if decoded.is_none() {
        let decoded = percent_decode(src);
        if decoded != text {
            let candidate = resolve(workspace, &decoded);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    Some(path)
}

/// Reads one markdown image source from this machine's filesystem.
pub fn read_markdown_image(workspace: &Path, src: &str) -> Result<Vec<u8>, String> {
    let path = resolve_markdown_file(workspace, src)
        .ok_or_else(|| "not a local image source".to_owned())?;
    let metadata =
        std::fs::metadata(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > MAX_IMAGE_BYTES as u64 {
        return Err(format!(
            "image is {} bytes, over the {MAX_IMAGE_BYTES} byte limit",
            metadata.len()
        ));
    }
    let bytes =
        std::fs::read(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("image is over the {MAX_IMAGE_BYTES} byte limit"));
    }
    Ok(bytes)
}

/// The event the worker or broker returns for one image read request.
pub fn read_image_event(request: u64, workspace: &Path, src: &str) -> crate::state::UiEvent {
    match read_markdown_image(workspace, src) {
        Ok(bytes) => {
            use base64::Engine as _;
            crate::state::UiEvent::ImageData {
                request,
                data: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                error: None,
            }
        }
        Err(error) => crate::state::UiEvent::ImageData {
            request,
            data: None,
            error: Some(error),
        },
    }
}

fn clean_source(src: &str) -> &str {
    let src = src.trim();
    src.strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(src)
        .trim()
}

fn resolve(workspace: &Path, text: &str) -> PathBuf {
    let path = PathBuf::from(text);
    if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    }
}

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

fn percent_decode(text: &str) -> String {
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
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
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
    fn relative_and_absolute_sources_resolve() {
        let workspace = Path::new("/work/project");
        assert_eq!(
            resolve_markdown_file(workspace, ".rhema/workspace-picker.png"),
            Some(PathBuf::from("/work/project/.rhema/workspace-picker.png"))
        );
        assert_eq!(
            resolve_markdown_file(workspace, "/tmp/shot.png"),
            Some(PathBuf::from("/tmp/shot.png"))
        );
        assert_eq!(
            resolve_markdown_file(workspace, "file:///tmp/shot.png"),
            Some(PathBuf::from("/tmp/shot.png"))
        );
        assert_eq!(
            resolve_markdown_file(workspace, "<assets/shot.png>"),
            Some(PathBuf::from("/work/project/assets/shot.png"))
        );
    }

    #[test]
    fn data_and_remote_sources_have_no_local_file() {
        let workspace = Path::new("/work/project");
        assert!(resolve_markdown_file(workspace, "https://example.com/a.png").is_none());
        assert!(resolve_markdown_file(workspace, "http://example.com/a.png").is_none());
        assert!(resolve_markdown_file(workspace, "//cdn.example.com/a.png").is_none());
        assert!(resolve_markdown_file(workspace, "data:image/png;base64,aGVsbG8=").is_none());
    }

    #[test]
    fn percent_encoded_links_decode_to_the_existing_file() {
        let workspace = std::env::temp_dir().join(format!("rhema-files-{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        let file = workspace.join("my shot.png");
        std::fs::write(&file, b"placeholder").unwrap();
        assert_eq!(
            resolve_markdown_file(&workspace, "my%20shot.png"),
            Some(file)
        );
        std::fs::remove_dir_all(&workspace).ok();
    }

    #[test]
    fn read_returns_file_bytes_and_reports_missing_files() {
        let workspace = std::env::temp_dir().join(format!("rhema-read-{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        let file = workspace.join("shot.png");
        std::fs::write(&file, b"png bytes").unwrap();
        assert_eq!(
            read_markdown_image(&workspace, "shot.png").unwrap(),
            b"png bytes"
        );
        assert!(read_markdown_image(&workspace, "missing.png").is_err());
        std::fs::remove_dir_all(&workspace).ok();
    }
}
