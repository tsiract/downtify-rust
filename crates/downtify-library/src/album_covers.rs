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
//! [`check_folder`] is the same rule for a whole folder — which of its songs'
//! covers is the biggest — for the cover check (`crate::cover_check`); with
//! [`upgrade_folder`] it writes that cover. Ports
//! `downtify/library/album_covers.py`.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use downtify_tagging::cover_art;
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

/// Reads a song's embedded cover `(bytes, mime)`. A seam so [`check_folder`] /
/// [`upgrade_folder`] can be exercised without a real tagged file — Python's
/// suite monkeypatches `extract_embedded_cover` for the same reason.
pub type CoverReader = fn(&Path) -> (Option<Vec<u8>>, Option<String>);

/// The production [`CoverReader`] (`downtify.tagging.cover_art`).
pub fn embedded_cover(path: &Path) -> (Option<Vec<u8>>, Option<String>) {
    cover_art::extract_embedded_cover(path)
}

/// What [`check_folder`] found for one album folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderCheck {
    /// The album folder.
    pub folder: PathBuf,
    /// The saved `cover.jpg`'s size, in px.
    pub before: i64,
    /// The biggest song cover's size, in px (or `before` when none is bigger).
    pub after: i64,
    /// The song whose cover is the biggest, when it is bigger.
    pub song: Option<PathBuf>,
}

impl FolderCheck {
    /// Whether a bigger song cover was found to write.
    pub fn can_upgrade(&self) -> bool {
        self.song.is_some() && self.after > self.before
    }
}

/// How the folder's `cover.jpg` compares with its songs' covers.
///
/// `songs` are the folder's audio files with each one's cover size as the
/// library listing knows it (`0` = unknown, then the file is read). `None`
/// when the folder has no `cover.jpg`.
pub fn check_folder(folder: &Path, songs: &[(PathBuf, i64)]) -> Option<FolderCheck> {
    check_folder_with(folder, songs, embedded_cover)
}

/// [`check_folder`] with the embedded-cover read supplied.
pub fn check_folder_with(
    folder: &Path,
    songs: &[(PathBuf, i64)],
    read: CoverReader,
) -> Option<FolderCheck> {
    if !folder.join(ALBUM_COVER_FILENAME).is_file() {
        return None;
    }
    let before = i64::from(saved_size(folder));
    let mut best_px = 0i64;
    let mut best_song: Option<PathBuf> = None;
    for (song, listed) in songs {
        let px = if *listed != 0 {
            *listed
        } else {
            let data = read(song).0;
            data.as_deref()
                .map_or(0, |data| i64::from(image_short_side(data)))
        };
        if px > best_px {
            best_px = px;
            best_song = Some(song.clone());
        }
    }
    let song = best_song.filter(|_| best_px > before);
    let after = if song.is_some() { best_px } else { before };
    Some(FolderCheck {
        folder: folder.to_path_buf(),
        before,
        after,
        song,
    })
}

/// Write the biggest song cover [`check_folder`] found. Whether the file was
/// replaced.
pub fn upgrade_folder(check: &FolderCheck) -> bool {
    upgrade_folder_with(check, embedded_cover)
}

/// [`upgrade_folder`] with the embedded-cover read supplied.
pub fn upgrade_folder_with(check: &FolderCheck, read: CoverReader) -> bool {
    if !check.can_upgrade() {
        return false;
    }
    let Some(song) = check.song.as_deref() else {
        return false;
    };
    let (data, _) = read(song);
    follow_song_cover(&check.folder, data.as_deref())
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

    #[test]
    fn the_folder_check_picks_the_biggest_listed_song_cover() {
        let temp = TempDir::new("check");
        std::fs::write(temp.0.join(ALBUM_COVER_FILENAME), png(300)).unwrap();
        let song = temp.0.join("01 - Song.mp3");
        std::fs::write(&song, b"").unwrap();

        // A folder without a cover.jpg is not a target.
        assert!(check_folder(&temp.0.join("none"), &[]).is_none());

        // A listed size bigger than the saved cover can be upgraded.
        let found = check_folder(&temp.0, &[(song.clone(), 1200)]).unwrap();
        assert_eq!(found.before, 300);
        assert_eq!(found.after, 1200);
        assert!(found.can_upgrade());
        assert_eq!(found.song.as_deref(), Some(song.as_path()));

        // A listed size no bigger than the saved cover: nothing to do.
        let same = check_folder(&temp.0, &[(song, 300)]).unwrap();
        assert!(!same.can_upgrade());
        assert_eq!(same.after, 300);
        assert!(same.song.is_none());
    }

    #[test]
    fn an_unknown_song_size_is_read_from_the_file() {
        let temp = TempDir::new("read");
        std::fs::write(temp.0.join(ALBUM_COVER_FILENAME), png(300)).unwrap();
        let song = temp.0.join("01 - Song.mp3");
        std::fs::write(&song, b"").unwrap();

        // `0` means "read the file": the fake reader supplies a 1200 px cover.
        fn reader(_path: &Path) -> (Option<Vec<u8>>, Option<String>) {
            (Some(png(1200)), Some("image/png".to_string()))
        }
        let found = check_folder_with(&temp.0, &[(song.clone(), 0)], reader).unwrap();
        assert_eq!(found.after, 1200);
        assert!(found.can_upgrade());

        // No embedded cover: nothing found.
        fn empty(_path: &Path) -> (Option<Vec<u8>>, Option<String>) {
            (None, None)
        }
        let none = check_folder_with(&temp.0, &[(song, 0)], empty).unwrap();
        assert!(!none.can_upgrade());
        assert_eq!(none.after, 300);
    }

    #[test]
    fn the_folder_upgrade_writes_the_biggest_song_cover() {
        let temp = TempDir::new("folder-upgrade");
        std::fs::write(temp.0.join(ALBUM_COVER_FILENAME), png(300)).unwrap();
        let song = temp.0.join("01 - Song.mp3");
        std::fs::write(&song, b"").unwrap();

        fn reader(_path: &Path) -> (Option<Vec<u8>>, Option<String>) {
            (Some(png(1200)), Some("image/png".to_string()))
        }
        let found = check_folder_with(&temp.0, &[(song, 1200)], reader).unwrap();
        assert!(upgrade_folder_with(&found, reader));
        assert_eq!(saved_size(&temp.0), 1200);

        // A check with nothing to do writes nothing.
        let nothing = FolderCheck {
            folder: temp.0.clone(),
            before: 1200,
            after: 1200,
            song: None,
        };
        assert!(!upgrade_folder_with(&nothing, reader));
    }
}
