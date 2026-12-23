//! Stable cache keys for library files (`DATA-01`).
//!
//! The catalog is keyed by a **content key** — a hash of the file's basename
//! and size — not by its path, so a move or a folder rename never creates a
//! duplicate row. Ports `downtify/library/cache_keys.py`.

use std::path::Path;

use sha2::{Digest, Sha256};

/// The lower-cased basename Python's `Path(...).name.casefold()` produces.
///
/// Backslashes are treated as separators first, so a Windows-style name stored
/// on any host yields the same basename.
fn basename(name: &str) -> String {
    let normalized = name.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("");
    base.to_lowercase()
}

/// `sha256("<basename>:<size>")`, lower-case hex.
fn key_for(base: &str, size: i64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{base}:{size}").as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Hash of basename + file size — the same identity after a folder move.
///
/// `None` when `full_path` is not a readable file, or has no basename.
pub fn file_content_key(full_path: &Path) -> Option<String> {
    if !full_path.is_file() {
        return None;
    }
    let size = full_path.metadata().ok()?.len() as i64;
    let base = basename(&full_path.file_name()?.to_string_lossy());
    if base.is_empty() {
        return None;
    }
    Some(key_for(&base, size))
}

/// Rebuild the content key when only basename and size are known.
pub fn file_content_key_from_name_and_size(name: &str, file_size: i64) -> Option<String> {
    let base = basename(name);
    if base.is_empty() || file_size < 0 {
        return None;
    }
    Some(key_for(&base, file_size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn same_name_and_size_key_the_same_across_folders() {
        let dir = std::env::temp_dir().join(format!("downtify-ck-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let a = dir.join("one");
        let b = dir.join("two");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("Song.mp3"), b"abcdef").unwrap();
        fs::write(b.join("Song.mp3"), b"abcdef").unwrap();
        let key_a = file_content_key(&a.join("Song.mp3")).unwrap();
        let key_b = file_content_key(&b.join("Song.mp3")).unwrap();
        assert_eq!(key_a, key_b);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_has_no_content_key() {
        assert_eq!(file_content_key(Path::new("/no/such/file.mp3")), None);
    }

    #[test]
    fn name_and_size_round_trip_case_insensitively() {
        let key = file_content_key_from_name_and_size("C:\\Music\\Song.MP3", 42).unwrap();
        let other = file_content_key_from_name_and_size("song.mp3", 42).unwrap();
        assert_eq!(key, other);
        assert_eq!(file_content_key_from_name_and_size("song.mp3", -1), None);
        assert_eq!(file_content_key_from_name_and_size("", 1), None);
    }
}
