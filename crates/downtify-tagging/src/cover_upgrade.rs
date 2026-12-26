//! Playlist and album pictures at the best size there is.
//!
//! A watched playlist's picture is saved beside its M3U, and an album's as
//! `cover.jpg` in its folder. Older downloads kept whatever size was asked
//! for then: Spotify's 300 px picture, or 320 px for a mix whose page only
//! listed that one. Two things bring them up to date:
//!
//! * **By itself.** Every watch check saves the playlist's picture at the
//!   biggest size its service has ([`save_watch_cover`], with
//!   [`cover_variants`](crate::cover_variants) asking for the sizes the page
//!   doesn't list), and an album's `cover.jpg` follows a bigger song cover
//!   (`downtify-library`'s `album_covers`).
//! * **On request.** The **Check covers** / **Upgrade covers** runner
//!   (`downtify-library`'s `cover_check`) goes through every watched playlist
//!   and every album folder at once: **Check covers** only lists what could be
//!   bigger, **Upgrade covers** also replaces those pictures.
//!
//! A saved picture is never swapped for a smaller copy of the same picture (a
//! bigger size that didn't answer this time); a new picture on the service
//! replaces the old one whatever its size. Ports
//! `downtify/playlists/cover_upgrade.py`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use serde_json::{Map, Value, json};

use downtify_sources::http::HttpClient;

use crate::cover;
use crate::cover_variants;
use crate::image_size;

/// Where the saved pictures' records are kept, beside the database
/// (`DATA_DIR` in Python).
pub const RECORD_FILE: &str = "playlist_covers.json";
/// Items listed in a check's result; the counts cover them all.
pub const ITEMS_MAX: usize = 500;
/// Pause between two playlists, so a check of hundreds of watches never sends
/// Spotify a burst of page requests.
pub const LOOKUP_PAUSE_SECONDS: f64 = 1.0;

/// Replace the saved picture with the newly fetched one.
pub const REPLACE: &str = "replace";
/// Keep the saved picture.
pub const KEEP: &str = "keep";

/// A picture the check replaced with a bigger one.
pub const ITEM_UPGRADED: &str = "upgraded";
/// A picture the check found could be bigger (look-only).
pub const ITEM_CAN_UPGRADE: &str = "can_upgrade";
/// A picture the check could neither fetch nor write.
pub const ITEM_FAILED: &str = "failed";

/// The counts a check starts from (Python `_blank_counts`).
pub fn blank_counts() -> Map<String, Value> {
    let mut counts = Map::new();
    for key in ["upgraded", "can_upgrade", "best", "none", "failed"] {
        counts.insert(key.to_string(), Value::from(0));
    }
    counts
}

/// The HTTP client for a cover fetch (Python reaches the downloader's).
static HTTP: LazyLock<HttpClient> = LazyLock::new(HttpClient::new);

/// Whether a newly fetched playlist picture replaces the saved one.
///
/// * Nothing saved, or the new one is bigger: replace.
/// * The same picture as recorded, not bigger: keep (a bigger size that
///   failed this time must not make the picture smaller).
/// * Another picture than recorded: replace, whatever its size — the
///   playlist got a new picture on its service.
/// * No record (saved before this was kept): a smaller one is kept, so a
///   picture is never made smaller on a guess; the same size replaces it,
///   as before.
pub fn decide(
    saved_px: i64,
    record_picture: Option<&str>,
    picture: &str,
    new_px: i64,
) -> &'static str {
    if saved_px <= 0 || new_px > saved_px {
        return REPLACE;
    }
    match record_picture {
        Some(recorded) => {
            if recorded == picture {
                KEEP
            } else {
                REPLACE
            }
        }
        None => {
            if new_px < saved_px {
                KEEP
            } else {
                REPLACE
            }
        }
    }
}

/// Which picture (its address without the size) and what size each saved
/// playlist picture is, keyed by the picture file's path. Kept in the data
/// folder: after a restart a check still knows that a smaller answer is the
/// same picture.
#[derive(Debug, Default)]
pub struct CoverRecords {
    inner: Mutex<CoverRecordsInner>,
}

#[derive(Debug, Default)]
struct CoverRecordsInner {
    path: Option<PathBuf>,
    rows: Option<Map<String, Value>>,
}

/// One picture's stored row: its address without the size, and that size (px).
fn key_of(cover_path: &Path) -> String {
    cover_path.to_string_lossy().into_owned()
}

impl CoverRecordsInner {
    /// The rows, read from the file once (a bad file reads as empty).
    fn load(&mut self) -> &mut Map<String, Value> {
        if self.rows.is_none() {
            let mut rows = Map::new();
            if let Some(path) = self.path.as_ref()
                && let Ok(text) = std::fs::read_to_string(path)
                && let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text)
            {
                for (key, value) in raw {
                    if value.is_object() {
                        rows.insert(key, value);
                    }
                }
            }
            self.rows = Some(rows);
        }
        self.rows.as_mut().expect("rows are set just above")
    }
}

impl CoverRecords {
    /// An unconfigured store (kept in memory until [`CoverRecords::configure`]).
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new(CoverRecordsInner {
                path: None,
                rows: None,
            }),
        }
    }

    /// Point the store at `path` (or `None` for memory only) and drop the
    /// cached rows, so the next read comes from the file.
    pub fn configure(&self, path: Option<PathBuf>) {
        let mut inner = self.lock();
        inner.path = path;
        inner.rows = None;
    }

    /// The stored row for `cover_path`, or `None`.
    pub fn get(&self, cover_path: &Path) -> Option<Value> {
        let mut inner = self.lock();
        inner.load().get(&key_of(cover_path)).cloned()
    }

    /// Remember `picture` and `px` for `cover_path`, writing the file when the
    /// row changed.
    pub fn put(&self, cover_path: &Path, picture: &str, px: i64) {
        let mut inner = self.lock();
        let key = key_of(cover_path);
        let row = json!({ "picture": picture, "px": px });
        {
            let rows = inner.load();
            if rows.get(&key) == Some(&row) {
                return;
            }
            rows.insert(key, row);
        }
        let Some(path) = inner.path.clone() else {
            return;
        };
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let Some(text) = inner
            .rows
            .as_ref()
            .and_then(|rows| serde_json::to_string(rows).ok())
        else {
            return;
        };
        let temporary = path.with_extension("tmp");
        if std::fs::write(&temporary, text)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .is_err()
        {
            tracing::warn!(path = %path.display(), "could not save the playlist cover records");
        }
    }

    fn lock(&self) -> MutexGuard<'_, CoverRecordsInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The process-wide records store (Python's module `records`).
static RECORDS: LazyLock<CoverRecords> = LazyLock::new(CoverRecords::new);

/// The process-wide records store.
pub fn records() -> &'static CoverRecords {
    &RECORDS
}

/// Keep the records in `data_dir` (at startup).
pub fn configure(data_dir: &Path) {
    RECORDS.configure(Some(data_dir.join(RECORD_FILE)));
}

/// What saving a playlist picture did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedCover {
    /// Where the picture was saved (`None` when nothing could be fetched or
    /// written).
    pub path: Option<PathBuf>,
    /// Whether the saved file was replaced.
    pub changed: bool,
    /// The size before, in px.
    pub before: i64,
    /// The size after, in px.
    pub after: i64,
    /// The saved picture is bigger than what was fetched and was kept: worth
    /// asking again on the next check.
    pub kept_bigger: bool,
}

/// The picture at `url` at the biggest size its service has, and that size
/// (short side, px) — `(None, 0)` when nothing could be fetched.
pub async fn fetch_best(url: &str) -> (Option<Vec<u8>>, i64) {
    match cover::download_cover(&HTTP, url).await {
        Some(data) if !data.is_empty() => {
            let px = i64::from(image_size::image_short_side(&data));
            (Some(data), px)
        }
        _ => (None, 0),
    }
}

/// Save the playlist picture at `url` beside `m3u_path`, biggest size first,
/// by the [`decide`] rule, against the process-wide [`records`].
pub async fn save_watch_cover(
    url: &str,
    m3u_path: &Path,
    fetched: Option<(Option<Vec<u8>>, i64)>,
) -> SavedCover {
    save_watch_cover_with(&RECORDS, url, m3u_path, fetched).await
}

/// [`save_watch_cover`] against a given records store (so a test keeps its own
/// file).
pub(crate) async fn save_watch_cover_with(
    records: &CoverRecords,
    url: &str,
    m3u_path: &Path,
    fetched: Option<(Option<Vec<u8>>, i64)>,
) -> SavedCover {
    let cover_path = m3u_path.with_extension("jpg");
    let (data, new_px) = match fetched {
        Some(fetched) => fetched,
        None => fetch_best(url).await,
    };
    let Some(data) = data.filter(|data| !data.is_empty()) else {
        return SavedCover::default();
    };
    let picture = cover_variants::picture_id(url);
    let old = std::fs::read(&cover_path).unwrap_or_default();
    let saved_px = if old.is_empty() {
        0
    } else {
        i64::from(image_size::image_short_side(&old))
    };
    if old == data {
        records.put(&cover_path, &picture, new_px);
        return SavedCover {
            path: Some(cover_path),
            changed: false,
            before: saved_px,
            after: saved_px,
            kept_bigger: false,
        };
    }
    let record = records.get(&cover_path);
    let recorded = record
        .as_ref()
        .and_then(|row| row.get("picture"))
        .and_then(Value::as_str);
    if decide(saved_px, recorded, &picture, new_px) == KEEP {
        return SavedCover {
            path: Some(cover_path),
            changed: false,
            before: saved_px,
            after: saved_px,
            kept_bigger: new_px < saved_px,
        };
    }
    // The cover can land before the first track, so the playlist's folder may
    // not exist yet.
    let name = cover_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = cover_path.with_file_name(format!(".{name}.downtify-new"));
    let write = || -> std::io::Result<()> {
        if let Some(parent) = cover_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&temporary, &data)?;
        std::fs::rename(&temporary, &cover_path)
    };
    if let Err(error) = write() {
        tracing::warn!(path = %cover_path.display(), %error, "could not write the playlist cover");
        let _ = std::fs::remove_file(&temporary);
        return SavedCover::default();
    }
    records.put(&cover_path, &picture, new_px);
    SavedCover {
        path: Some(cover_path),
        changed: true,
        before: saved_px,
        after: new_px,
        kept_bigger: false,
    }
}

/// A future that yields a playlist's picture address, `""` when the service
/// has none (Python's blocking `Callable[[], str]`).
pub type Lookup = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = String> + Send>> + Send + Sync>;

/// A watched playlist whose picture the check looks at.
#[derive(Clone)]
pub struct PlaylistTarget {
    pub name: String,
    pub m3u_path: PathBuf,
    /// Asks the service for the picture's address (`""` when there is none).
    pub lookup: Lookup,
}

/// An album folder whose picture the check looks at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumTarget {
    pub folder: PathBuf,
    pub name: String,
    /// The folder's songs, each with its cover size as listed (0 = read).
    pub songs: Vec<(PathBuf, i64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    /// A Spotify "pickasso" mix picture, at the size `{size}` names.
    const MADE: &str = "https://pickasso.spotifycdn.com/image/ab67c0de0000{size}\
/dt/v1/img/topic/chill/06HL4z0CvFAxyc27GXpf02/en";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-cover-upgrade-{tag}-{}-{:?}",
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

    /// A JPEG header carrying `px` x `px` (enough for `image_short_side`),
    /// mirroring the Python suite's `_jpeg`.
    fn jpeg(px: u32) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        bytes.extend_from_slice(b"JFIF\x00");
        bytes.extend_from_slice(&[0u8; 9]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&(px as u16).to_be_bytes());
        bytes.extend_from_slice(&(px as u16).to_be_bytes());
        bytes.extend_from_slice(&[0x03u8; 10]);
        bytes.extend_from_slice(&[0xFF, 0xDA]);
        bytes.extend_from_slice(&[0u8; 32]);
        bytes
    }

    #[test]
    fn a_smaller_answer_of_a_recorded_picture_is_kept() {
        // Mirrors `test_decide` (`tests/test_cover_upgrade.py`): the saved
        // size, the recorded picture (if any), the new size and the call.
        let cases: [(i64, Option<&str>, i64, &str); 7] = [
            (0, None, 300, REPLACE),         // nothing saved yet
            (320, None, 1280, REPLACE),      // bigger
            (1280, Some("a"), 640, KEEP),    // same picture, smaller
            (1280, Some("a"), 1280, KEEP),   // same picture, same size
            (1280, Some("b"), 640, REPLACE), // a new picture
            (1280, None, 640, KEEP),         // unknown: never smaller on a guess
            (640, None, 640, REPLACE),       // unknown, same size: as before
        ];
        for (saved, record, new, expected) in cases {
            assert_eq!(
                decide(saved, record, "a", new),
                expected,
                "saved={saved} new={new}"
            );
        }
    }

    #[tokio::test]
    async fn a_smaller_answer_never_replaces_the_saved_picture() {
        let temp = TempDir::new("smaller");
        let m3u = temp.0.join("Mix.m3u");
        let big = MADE.replace("{size}", "bada");
        let small = MADE.replace("{size}", "deef");
        let records = CoverRecords::new();
        records.configure(Some(temp.0.join("data").join(RECORD_FILE)));

        let first =
            save_watch_cover_with(&records, &big, &m3u, Some((Some(jpeg(1280)), 1280))).await;
        assert!(first.changed);
        assert_eq!(first.after, 1280);

        // The 1280 px size didn't answer this time: the 320 px one is kept out.
        let again =
            save_watch_cover_with(&records, &small, &m3u, Some((Some(jpeg(320)), 320))).await;
        assert!(!again.changed);
        assert!(again.kept_bigger);
        assert_eq!(
            image_size::image_short_side(&std::fs::read(m3u.with_extension("jpg")).unwrap()),
            1280
        );
    }

    #[tokio::test]
    async fn a_new_picture_replaces_the_old_one_whatever_its_size() {
        let temp = TempDir::new("new");
        let m3u = temp.0.join("Mix.m3u");
        let old = "https://i.scdn.co/image/ab67706f00000004old";
        let new = "https://i.scdn.co/image/ab67706f00000003new";
        let records = CoverRecords::new();

        save_watch_cover_with(&records, old, &m3u, Some((Some(jpeg(1280)), 1280))).await;
        let saved = save_watch_cover_with(&records, new, &m3u, Some((Some(jpeg(640)), 640))).await;

        assert!(saved.changed);
        assert_eq!(
            image_size::image_short_side(&std::fs::read(m3u.with_extension("jpg")).unwrap()),
            640
        );
    }

    #[tokio::test]
    async fn the_records_survive_a_restart() {
        let temp = TempDir::new("restart");
        let data = temp.0.join("data");
        let m3u = temp.0.join("music").join("Mix.m3u");
        let big = MADE.replace("{size}", "bada");
        let records = CoverRecords::new();
        records.configure(Some(data.join(RECORD_FILE)));
        save_watch_cover_with(&records, &big, &m3u, Some((Some(jpeg(1280)), 1280))).await;

        let raw = std::fs::read_to_string(data.join(RECORD_FILE)).unwrap();
        let saved: Value = serde_json::from_str(&raw).unwrap();
        let cover = m3u.with_extension("jpg");
        assert_eq!(saved[key_of(&cover).as_str()]["px"], json!(1280));

        // As after a restart: a fresh store reads the file back.
        let reloaded = CoverRecords::new();
        reloaded.configure(Some(data.join(RECORD_FILE)));
        assert_eq!(reloaded.get(&cover).unwrap()["px"], json!(1280));
    }
}
