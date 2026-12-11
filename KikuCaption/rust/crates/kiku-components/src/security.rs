//! URL, digest and path checks shared by the downloader. Logs never keep a query string.

use std::path::{Component, Path};

/// Absolute HTTPS, or plain HTTP only when the caller opted in. `file:`, `ftp:` and relative URLs are rejected.
pub fn is_allowed_url(url: &str, allow_insecure_http: bool) -> bool {
    let Ok(url) = url::Url::parse(url.trim()) else { return false };
    if url.scheme() == "https" {
        return true;
    }
    allow_insecure_http && url.scheme() == "http"
}

/// A SHA-256 digest is exactly 64 hex characters.
pub fn is_valid_sha256(hex: &str) -> bool {
    let hex = hex.trim();
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A component install directory must be a relative path with no `.` / `..` segment and no drive prefix.
pub fn is_safe_relative_install_path(path: &str) -> bool {
    let path = path.trim();
    if path.is_empty() || path.contains(':') {
        return false;
    }
    let p = Path::new(path);
    if p.is_absolute() || p.has_root() {
        return false;
    }
    let mut any = false;
    for segment in path.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        any = true;
    }
    any
}

/// `candidate` is `root` or a path inside it. Comparison is case-insensitive and does not treat
/// `rootEvil` as inside `root`.
pub fn is_contained_within(root: &Path, candidate: &Path) -> bool {
    let root = normalize_full(root);
    let candidate = normalize_full(candidate);
    let root_text = root.to_string_lossy().to_lowercase();
    let candidate_text = candidate.to_string_lossy().to_lowercase();
    let sep = std::path::MAIN_SEPARATOR;
    let root_prefix = if root_text.ends_with(sep) { root_text.clone() } else { format!("{root_text}{sep}") };
    candidate_text == root_text || candidate_text.starts_with(&root_prefix)
}

fn normalize_full(path: &Path) -> std::path::PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf()).join(path)
    };
    let mut out = std::path::PathBuf::new();
    for component in abs.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `scheme://host[:port]/path`, with user-info, query and fragment removed.
pub fn sanitize_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return "(none)".into();
    }
    let Ok(url) = url::Url::parse(trimmed) else { return "(redacted)".into() };
    let Some(host) = url.host() else { return "(redacted)".into() };
    let host = match host {
        url::Host::Ipv6(ip) => format!("[{ip}]"),
        other => other.to_string(),
    };
    match url.port() {
        Some(port) => format!("{}://{host}:{port}{}", url.scheme(), url.path()),
        None => format!("{}://{host}{}", url.scheme(), url.path()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_digests() {
        assert!(is_allowed_url("https://example.com/a", false));
        assert!(!is_allowed_url("http://example.com/a", false));
        assert!(is_allowed_url("http://example.com/a", true));
        assert!(!is_allowed_url("file:///c:/a.bin", true));
        assert!(!is_allowed_url("/relative", true));
        assert!(is_valid_sha256(&"ab".repeat(32)));
        assert!(!is_valid_sha256(&"ab".repeat(31)));
        assert!(!is_valid_sha256("not-a-hash"));
    }

    #[test]
    fn relative_paths_cannot_escape() {
        assert!(is_safe_relative_install_path("models/whisper"));
        assert!(!is_safe_relative_install_path(""));
        assert!(!is_safe_relative_install_path("../models"));
        assert!(!is_safe_relative_install_path("models/../x"));
        assert!(!is_safe_relative_install_path("/models"));
        assert!(!is_safe_relative_install_path("C:models"));
        assert!(!is_safe_relative_install_path(r"C:\models"));
    }

    #[test]
    fn containment_rejects_a_prefix_sibling() {
        let root = std::env::temp_dir().join("kiku-root");
        assert!(is_contained_within(&root, &root));
        assert!(is_contained_within(&root, &root.join("a").join("b")));
        assert!(!is_contained_within(&root, &std::env::temp_dir().join("kiku-rootEvil")));
        assert!(!is_contained_within(&root, &root.join("..")));
    }

    #[test]
    fn sanitizer_drops_query_and_userinfo() {
        assert_eq!(sanitize_url(""), "(none)");
        assert_eq!(sanitize_url("not a url"), "(redacted)");
        assert_eq!(
            sanitize_url("https://user:secret@example.com:8443/models/a.bin?sig=token#x"),
            "https://example.com:8443/models/a.bin"
        );
        assert_eq!(sanitize_url("https://example.com/a.bin"), "https://example.com/a.bin");
    }
}
