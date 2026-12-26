//! An album folder's `cover.jpg` keeps up with its songs' covers (`RES-05`).
//!
//! With "Organize by album" on, the first song downloaded into an album's
//! folder also saves its cover there as `cover.jpg`, and the file was never
//! written again. A library started years ago therefore kept 300 px album
//! pictures even after a later song (or **Upgrade library**) put a 1200 px
//! cover into every song of the album.
//!
//! [`follow_song_cover`] replaces a saved `cover.jpg` with a song's cover when
//! that one is bigger. It is called when a download lands in the folder and
//! when the library upgrade writes a bigger cover into a song. Only a bigger
//! picture is written, never a smaller or an equal one, so running it twice
//! changes nothing.
//!
//! Ports `downtify/library/album_covers.py`'s `saved_size`/`_write`/
//! `follow_song_cover`; the same-folder [`check_folder`]/[`upgrade_folder`]
//! rule lives with the playlist cover check
//! (`downtify-tagging::cover_upgrade`).

use std::path::Path;
use std::sync::{LazyLock, Mutex};

use downtify_tagging::image_size::image_short_side;

use crate::storage_scan::ALBUM_COVER_FILENAME;

/// Serializes writes to a folder's `cover.jpg` (Python's module `_write_lock`):
/// the downloader and the upgrade runner can both touch one album folder.
static WRITE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// The short side of the folder's `cover.jpg`; `0` when there is none or it
/// can't be read.
pub fn saved_size(folder: &Path) -> u32 {
    match std::fs::read(folder.join(ALBUM_COVER_FILENAME)) {
        Ok(data) => image_short_side(&data),
        Err(_) => 0,
    }
}

/// Write `data` to `path` through a copy beside it, so a reader never sees
/// half a picture. Whether it was written (Python `_write`).
fn write_cover(path: &Path, data: &[u8]) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.downtify-new"));
    if let Err(error) =
        std::fs::write(&temporary, data).and_then(|()| std::fs::rename(&temporary, path))
    {
        tracing::warn!(path = %path.display(), %error, "library upgrade: could not write album cover");
        let _ = std::fs::remove_file(&temporary);
        return false;
    }
    true
}

/// Replace the folder's `cover.jpg` with `data` (a song's cover) when that is
/// bigger. Only a folder that already has a `cover.jpg` is touched: whether to
/// have one at all is the "Organize by album" download's decision. Whether the
/// file was replaced (Python `follow_song_cover`).
pub fn follow_song_cover(folder: &Path, data: Option<&[u8]>) -> bool {
    let Some(data) = data.filter(|data| !data.is_empty()) else {
        return false;
    };
    let new = image_short_side(data);
    if new == 0 {
        return false;
    }
    let path = folder.join(ALBUM_COVER_FILENAME);
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !path.is_file() {
        return false;
    }
    let old = saved_size(folder);
    if new <= old {
        return false;
    }
    if !write_cover(&path, data) {
        return false;
    }
    tracing::info!(path = %path.display(), old, new, "album cover upgraded");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-album-covers-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A minimal PNG header carrying `size` x `size` (all `image_size` reads).
    fn png(size: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes
    }

    #[test]
    fn a_bigger_song_cover_replaces_the_folder_cover() {
        let temp = TempDir::new("bigger");
        let cover = temp.0.join(ALBUM_COVER_FILENAME);
        std::fs::write(&cover, png(300)).unwrap();

        assert!(follow_song_cover(&temp.0, Some(&png(1200))));
        assert_eq!(saved_size(&temp.0), 1200);
        // No leftover temporary beside the new cover.
        assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn a_smaller_or_equal_cover_is_left_alone() {
        let temp = TempDir::new("smaller");
        let cover = temp.0.join(ALBUM_COVER_FILENAME);
        let original = png(1200);
        std::fs::write(&cover, &original).unwrap();

        assert!(!follow_song_cover(&temp.0, Some(&png(300))));
        assert!(!follow_song_cover(&temp.0, Some(&png(1200))));
        assert_eq!(std::fs::read(&cover).unwrap(), original);
    }

    #[test]
    fn a_folder_without_a_cover_is_not_given_one() {
        let temp = TempDir::new("absent");
        assert!(!follow_song_cover(&temp.0, Some(&png(1200))));
        assert!(!temp.0.join(ALBUM_COVER_FILENAME).exists());
    }

    #[test]
    fn empty_or_unreadable_data_changes_nothing() {
        let temp = TempDir::new("bad-data");
        let cover = temp.0.join(ALBUM_COVER_FILENAME);
        std::fs::write(&cover, png(300)).unwrap();

        assert!(!follow_song_cover(&temp.0, None));
        assert!(!follow_song_cover(&temp.0, Some(&[])));
        // Not an image: no measurable size, so nothing is written.
        assert!(!follow_song_cover(
            &temp.0,
            Some(b"not an image".as_slice())
        ));
        assert_eq!(saved_size(&temp.0), 300);
        // A folder with no cover reports no size.
        assert_eq!(saved_size(&temp.0.join("nope")), 0);
    }
}
