//! Extract embedded cover art from audio files (`RES-05`).
//!
//! The embedded tag is read with `lofty` (any container it understands), and
//! when a file carries none, the usual `cover.jpg` / `folder.jpg` sitting next
//! to it is used instead. Ports `downtify/tagging/cover_art.py`.

use std::path::Path;

use lofty::file::TaggedFileExt;

/// The stems of the folder-level cover images Downtify recognises.
const FOLDER_COVER_STEMS: [&str; 6] = ["cover", "folder", "front", "album", "artwork", "albumart"];

/// The extensions a folder cover may use.
const FOLDER_COVER_EXTENSIONS: [&str; 4] = [".jpg", ".jpeg", ".png", ".webp"];

/// The `image/…` mime for a cover file, guessed from its extension.
fn mime_for_image(path: &Path) -> String {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
    .to_string()
}

/// Return `(image_bytes, mime)` for the embedded cover, or `(None, None)`.
///
/// Reads the file with `lofty` and takes the first picture of its primary (or
/// first) tag — any container `lofty` understands, which covers ID3, Vorbis,
/// FLAC and MP4 alike.
pub fn extract_embedded_cover(path: &Path) -> (Option<Vec<u8>>, Option<String>) {
    let Ok(tagged) = lofty::read_from_path(path) else {
        return (None, None);
    };
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return (None, None);
    };
    let Some(picture) = tag.pictures().first() else {
        return (None, None);
    };
    let data = picture.data();
    if data.is_empty() {
        return (None, None);
    }
    let mime = picture
        .mime_type()
        .map(|mime| mime.as_str().to_string())
        .unwrap_or_else(|| "image/jpeg".to_string());
    (Some(data.to_vec()), Some(mime))
}

/// Return cover image bytes from common filenames next to `path`.
pub fn extract_folder_cover(path: &Path) -> (Option<Vec<u8>>, Option<String>) {
    let Some(parent) = path.parent() else {
        return (None, None);
    };
    if !parent.is_dir() {
        return (None, None);
    }
    let Ok(entries) = std::fs::read_dir(parent) else {
        return (None, None);
    };
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let ext = entry_path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
            .unwrap_or_default();
        if !FOLDER_COVER_EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }
        let stem = entry_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default();
        if !FOLDER_COVER_STEMS.contains(&stem.as_str()) {
            continue;
        }
        if !entry_path.is_file() {
            continue;
        }
        candidates.push(entry_path);
    }
    candidates.sort_by_key(|item| {
        item.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    for entry in candidates {
        let Ok(data) = std::fs::read(&entry) else {
            continue;
        };
        if !data.is_empty() {
            return (Some(data), Some(mime_for_image(&entry)));
        }
    }
    (None, None)
}

/// Embedded tags first, then `cover.jpg` / `folder.jpg` in the same folder.
pub fn extract_cover_art(path: &Path) -> (Option<Vec<u8>>, Option<String>) {
    let (data, mime) = extract_embedded_cover(path);
    if data.is_some() {
        return (data, mime);
    }
    extract_folder_cover(path)
}

/// True when embedded or folder art exists (used by `/list`).
pub fn file_has_cover_art(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    if extract_folder_cover(path).0.is_some() {
        return true;
    }
    extract_embedded_cover(path).0.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-cover-art-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_folder_cover_is_found_case_insensitively() {
        let dir = temp_dir("folder");
        fs::write(dir.join("Cover.PNG"), b"\x89PNG\r\n\x1a\nrest").unwrap();
        let song = dir.join("song.mp3");
        fs::write(&song, b"not-audio").unwrap();
        let (data, mime) = extract_folder_cover(&song);
        assert!(data.is_some());
        assert_eq!(mime.as_deref(), Some("image/png"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unknown_stem_is_not_a_folder_cover() {
        let dir = temp_dir("stem");
        fs::write(dir.join("random.jpg"), b"jpeg").unwrap();
        let song = dir.join("song.mp3");
        fs::write(&song, b"not-audio").unwrap();
        assert_eq!(extract_folder_cover(&song).0, None);
        assert!(!file_has_cover_art(&song));
        let _ = fs::remove_dir_all(&dir);
    }
}
