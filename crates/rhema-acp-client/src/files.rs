//! Markdown image file resolution shared by the window, worker, and
//! remote broker.

use std::path::{Path, PathBuf};

/// Largest local markdown image accepted from a remote environment.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// Largest file a prompt embeds as base64 bytes, matching the composer's
/// image cap. Larger files only link their path, which a remote
/// environment cannot follow, so the composer refuses them there.
pub const MAX_FILE_BYTES: usize = 15 * 1024 * 1024;

/// A canonical path without Windows' verbatim prefix. `canonicalize`
/// returns `\\?\C:\...` on Windows, which many tools the agent runs
/// do not accept, so the ordinary spelling is restored.
pub fn normalize_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// The user's home directory: `$HOME`, or `$USERPROFILE` on Windows
/// where cmd and PowerShell do not set `HOME`.
fn home_dir() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|home| !home.is_empty()))
}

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
        Some(file_url_path(&percent_decode(rest)))
    } else if let Some(rest) = src.strip_prefix("file:") {
        Some(file_url_path(&percent_decode(rest)))
    } else if let Some(rest) = home_relative(src) {
        let home = home_dir()?;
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

/// The part after `~/` (and `~\` on Windows) in a home-relative path.
fn home_relative(src: &str) -> Option<&str> {
    src.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            src.strip_prefix("~\\")
        } else {
            None
        }
    })
}

/// A `file:` URL path as a local path. A `file:///C:/dir/file` URL has a
/// leading slash before the drive letter when parsed on Windows.
fn file_url_path(path: &str) -> String {
    #[cfg(windows)]
    {
        let bytes = path.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return path[1..].to_owned();
        }
    }
    path.to_owned()
}

/// A `file://` URI for a local path, with the characters a URI parser
/// would misread percent-encoded. Non-ASCII bytes ride as UTF-8. On
/// Windows the path becomes the canonical `file:///C:/dir/file` form.
pub fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut uri = String::with_capacity(text.len() + 10);
    uri.push_str("file://");
    #[cfg(windows)]
    {
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' {
            uri.push('/');
        }
    }
    for byte in text.as_bytes() {
        // A Windows separator becomes the slash a URI reader expects.
        #[cfg(windows)]
        if *byte == b'\\' {
            uri.push('/');
            continue;
        }
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b'@'
            | b':' => uri.push(*byte as char),
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

/// The MIME type a file's extension suggests, defaulting to the octet
/// stream agents save and re-open. The common document, media, data, and
/// code types cover what an attachment picker offers.
pub fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("yaml" | "yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("js" | "mjs" | "cjs") => "text/javascript",
        Some("ts" | "mts" | "cts") => "text/typescript",
        Some("css") => "text/css",
        Some("csv") => "text/csv",
        Some("html" | "htm") => "text/html",
        Some("md" | "markdown") => "text/markdown",
        Some("txt" | "log" | "rs" | "py" | "go" | "c" | "h" | "cpp" | "sh" | "rb" | "java") => {
            "text/plain"
        }
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("doc") => "application/msword",
        Some("xls") => "application/vnd.ms-excel",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("mp4" | "m4v" | "mov") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("avi") => "video/x-msvideo",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("flac") => "audio/flac",
        _ => "application/octet-stream",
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
    fn file_uri_encodes_the_characters_a_parser_misreads() {
        assert_eq!(
            crate::files::file_uri(Path::new("/tmp/report draft.pdf")),
            "file:///tmp/report%20draft.pdf"
        );
        assert_eq!(
            crate::files::file_uri(Path::new("/tmp/notes+v2.txt")),
            "file:///tmp/notes+v2.txt"
        );
    }

    #[test]
    fn mime_follows_the_extension() {
        use std::ffi::OsStr;
        let mime = |ext: &str| crate::files::mime_for_path(Path::new(&format!("a.{ext}")));
        assert_eq!(mime("pdf"), "application/pdf");
        assert_eq!(mime("mp4"), "video/mp4");
        assert_eq!(mime("CSV"), "text/csv");
        assert_eq!(
            mime("docx"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        );
        assert_eq!(
            mime(OsStr::new("unknownzz").to_str().unwrap()),
            "application/octet-stream"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_path_becomes_the_canonical_file_uri() {
        assert_eq!(
            crate::files::file_uri(Path::new(r"C:\Users\u\report.pdf")),
            "file:///C:/Users/u/report.pdf"
        );
    }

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

    #[test]
    fn file_url_path_drops_the_root_before_a_windows_drive() {
        assert_eq!(file_url_path("/tmp/shot.png"), "/tmp/shot.png");
        if cfg!(windows) {
            assert_eq!(
                file_url_path("/C:/Users/dev/shot.png"),
                "C:/Users/dev/shot.png"
            );
        }
    }

    #[test]
    fn normalize_path_strips_the_windows_verbatim_prefix() {
        assert_eq!(
            normalize_path(PathBuf::from("/work/project")),
            PathBuf::from("/work/project")
        );
        if cfg!(windows) {
            assert_eq!(
                normalize_path(PathBuf::from(r"\\?\C:\Users\dev\project")),
                PathBuf::from(r"C:\Users\dev\project")
            );
            assert_eq!(
                normalize_path(PathBuf::from(r"\\?\UNC\server\share\project")),
                PathBuf::from(r"\\server\share\project")
            );
        }
    }

    #[test]
    fn home_relative_reads_tilde_paths() {
        assert_eq!(home_relative("~/shot.png"), Some("shot.png"));
        assert_eq!(home_relative("~other/shot.png"), None);
    }
}
