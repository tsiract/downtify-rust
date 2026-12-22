//! Library path safety.
//!
//! Every read of a stored library path resolves through here, which confines
//! the result to the library roots (no traversal out of them) and refuses
//! anything under the trash folder. This mirrors `read_library_file` in
//! `downtify/web/static.py`.

use std::path::{Component, Path, PathBuf};

/// Name of the recoverable-deletion folder; never served.
pub const TRASH_DIR: &str = ".downtify-trash";

/// Normalize a stored path the way the Python layer does (backslashes to
/// slashes, trimmed, leading slashes dropped). Returns `None` for empty input.
pub fn normalize_relative(stored: &str) -> Option<String> {
    let cleaned = stored.trim().replace('\\', "/");
    let cleaned = cleaned.trim_start_matches('/').to_string();
    if cleaned.is_empty() || cleaned == "." {
        None
    } else {
        Some(cleaned)
    }
}

/// Join `relative` under `root`, rejecting anything that would escape it.
///
/// The confinement is lexical: `..` segments are refused outright rather than
/// resolved, so no filesystem state is consulted.
pub fn confine(root: &Path, relative: &str) -> Option<PathBuf> {
    let cleaned = normalize_relative(relative)?;
    let mut out = root.to_path_buf();
    for segment in cleaned.split('/') {
        match segment {
            "" | "." => continue,
            ".." => return None,
            other => out.push(other),
        }
    }
    // Belt and braces: the assembled path must still be under `root`.
    if out.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) && !out.starts_with(root)
    {
        return None;
    }
    Some(out)
}

/// Whether a path lives under the trash folder.
pub fn is_trashed(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == TRASH_DIR)
}

/// Resolve a stored library path to a real file inside the library root,
/// refusing traversal and trashed/unsafe paths. Returns `None` when the path
/// is unsafe or does not exist.
pub fn resolve_library_file(download_dir: &Path, stored: &str) -> Option<PathBuf> {
    let candidate = confine(download_dir, stored)?;
    if is_trashed(&candidate) {
        return None;
    }
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

/// The `Content-Type` for a file, from its extension (`application/octet-stream`
/// when unknown), matching the Python `mimetypes.guess_type` fallback.
pub fn guess_mime(path: &Path) -> String {
    mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal() {
        let root = Path::new("/downloads");
        assert!(confine(root, "../etc/passwd").is_none());
        assert!(confine(root, "a/../../b").is_none());
    }

    #[test]
    fn confines_plain_relative_paths() {
        let root = Path::new("/downloads");
        assert_eq!(
            confine(root, "artist/album/song.mp3").unwrap(),
            PathBuf::from("/downloads/artist/album/song.mp3")
        );
        assert_eq!(
            confine(root, "/leading/slash.mp3").unwrap(),
            PathBuf::from("/downloads/leading/slash.mp3")
        );
    }

    #[test]
    fn trashed_paths_are_never_resolved() {
        let root = Path::new("/downloads");
        let p = confine(root, ".downtify-trash/x.mp3").unwrap();
        assert!(is_trashed(&p));
    }
}
