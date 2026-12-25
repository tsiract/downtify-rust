//! Directory-name suggestions for Settings path fields.
//!
//! Ports `downtify/core/fs_suggest.py`: given what the operator has typed into
//! a path field, return the absolute directories that complete it. An empty
//! prefix offers the well-known roots that exist; otherwise the parent folder
//! is scanned (bounded) and its directories whose name starts with the typed
//! segment are returned, sorted.

use std::path::{Component, Path, PathBuf};

/// Most suggestions ever returned (`fs_suggest.MAX_SUGGESTIONS`).
pub const MAX_SUGGESTIONS: usize = 32;

/// How many folder entries are looked at before the scan gives up
/// (`fs_suggest._SCAN_CAP`).
const SCAN_CAP: usize = 500;

/// Pseudo-filesystems never offered, whatever the prefix
/// (`fs_suggest._SKIP_AT_ROOT`).
const SKIP_AT_ROOT: &[&str] = &["proc", "sys", "dev"];

/// Well-known roots offered for an empty prefix (`fs_suggest._EMPTY_HINTS`).
const EMPTY_HINTS: &[&str] = &["/data", "/downloads", "/music", "/home"];

/// Absolute directory paths that complete `prefix` as the user types
/// (`fs_suggest.suggest_directories`).
pub fn suggest_directories(prefix: &str) -> Vec<String> {
    suggest_directories_limited(prefix, MAX_SUGGESTIONS)
}

/// [`suggest_directories`] with an explicit (capped) limit.
pub fn suggest_directories_limited(prefix: &str, limit: usize) -> Vec<String> {
    let cap = limit.clamp(1, MAX_SUGGESTIONS);
    let text = prefix.trim();
    if text.is_empty() {
        let mut out: Vec<String> = Vec::new();
        for hint in EMPTY_HINTS {
            let path = Path::new(hint);
            if path.is_dir() && !blocked(path) {
                out.push(path.to_string_lossy().into_owned());
            }
            if out.len() >= cap {
                break;
            }
        }
        return out;
    }

    // Normalise to an absolute path.
    let text = if text.starts_with('/') {
        text.to_string()
    } else {
        format!("/{}", text.trim_start_matches('/'))
    };

    let trailing = text.ends_with('/');
    let raw = Path::new(&text);
    let (parent, name_prefix): (PathBuf, String) = if trailing {
        (raw.to_path_buf(), String::new())
    } else {
        let parent = match raw.parent() {
            Some(parent) if parent.as_os_str() != "." => parent.to_path_buf(),
            _ => PathBuf::from("/"),
        };
        let name = raw
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        (parent, name)
    };

    if blocked(&parent) || !parent.is_dir() {
        return Vec::new();
    }

    let mut matches: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    let entries = match std::fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    for entry in entries {
        scanned += 1;
        if scanned > SCAN_CAP {
            break;
        }
        let Ok(entry) = entry else { continue };
        // `entry.file_type()` is an `lstat`, so a symlink is not a directory
        // (`follow_symlinks=False`).
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if parent == Path::new("/") && SKIP_AT_ROOT.contains(&name.as_str()) {
            continue;
        }
        if !name_prefix.is_empty() && !name.to_lowercase().starts_with(&name_prefix) {
            continue;
        }
        let child = entry.path();
        if blocked(&child) {
            continue;
        }
        matches.push(child.to_string_lossy().into_owned());
        if matches.len() >= cap {
            break;
        }
    }
    matches.sort();
    matches.truncate(cap);
    matches
}

/// Whether `path` sits under one of [`SKIP_AT_ROOT`] (`fs_suggest._blocked`).
fn blocked(path: &Path) -> bool {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut components = resolved.components();
    components.next(); // the leading component (`/`, or the first of a relative path)
    if let Some(Component::Normal(name)) = components.next()
        && let Some(name) = name.to_str()
    {
        return SKIP_AT_ROOT.contains(&name);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-fs-suggest-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn suggest_matches_prefix() {
        let dir = scratch("match");
        std::fs::create_dir_all(dir.join("music")).unwrap();
        std::fs::create_dir_all(dir.join("misc")).unwrap();
        std::fs::create_dir_all(dir.join("music/collection")).unwrap();
        let hits = suggest_directories(&format!("{}/mu", dir.display()));
        assert!(hits.contains(&dir.join("music").to_string_lossy().into_owned()));
        assert!(!hits.contains(&dir.join("misc").to_string_lossy().into_owned()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggest_trailing_slash_lists_children() {
        let dir = scratch("trailing");
        std::fs::create_dir_all(dir.join("music/collection")).unwrap();
        std::fs::create_dir_all(dir.join("music/other")).unwrap();
        let hits = suggest_directories(&format!("{}/music/", dir.display()));
        assert!(hits.contains(&dir.join("music/collection").to_string_lossy().into_owned()));
        assert!(hits.contains(&dir.join("music/other").to_string_lossy().into_owned()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggest_does_not_list_files() {
        let dir = scratch("files");
        std::fs::create_dir_all(dir.join("music")).unwrap();
        std::fs::write(dir.join("readme.txt"), "x").unwrap();
        let hits = suggest_directories(&format!("{}/r", dir.display()));
        assert!(!hits.contains(&dir.join("readme.txt").to_string_lossy().into_owned()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_prefix_offers_only_the_hints_that_exist() {
        // `/data` and `/downloads` exist in the CI image's temp roots only by
        // chance; the contract is that every returned hint exists.
        for hint in suggest_directories("") {
            assert!(Path::new(&hint).is_dir(), "{hint} does not exist");
        }
    }
}
