//! Check and upgrade playlist and album pictures (`RES-05`).
//!
//! One pass over every watched playlist's saved picture and every album
//! folder's `cover.jpg`: **Check covers** only lists what could be bigger,
//! **Upgrade covers** also replaces those pictures. It is started from
//! Settings, the Doctor or the Maintenance page, through
//! `downtify-server`'s `covers` route. Ports
//! `downtify/playlists/cover_upgrade.py`'s `CoverCheck`.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};

use downtify_tagging::cover_upgrade::{
    self, AlbumTarget, ITEM_CAN_UPGRADE, ITEM_FAILED, ITEM_UPGRADED, ITEMS_MAX,
    LOOKUP_PAUSE_SECONDS, PlaylistTarget,
};
use downtify_tagging::image_size::image_short_side;

use crate::album_covers::{self, CoverReader};

/// Lists what a check looks at (Python `_prepare`); runs in the check's task,
/// since listing a big library takes a while.
pub type Prepare = Arc<
    dyn Fn() -> Pin<
            Box<
                dyn Future<Output = Result<(Vec<PlaylistTarget>, Vec<AlbumTarget>), String>> + Send,
            >,
        > + Send
        + Sync,
>;

/// Fetches a picture at the biggest size its service has, and that size (px)
/// — the seam a check runs without the network.
pub type Fetcher = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = (Option<Vec<u8>>, i64)> + Send>> + Send + Sync,
>;

/// Waits `seconds` between two playlists.
pub type Sleeper = Arc<dyn Fn(f64) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Called once with a finished check's status.
pub type OnFinish = Arc<dyn Fn(Value) + Send + Sync>;

/// The production [`Fetcher`] ([`cover_upgrade::fetch_best`]).
fn default_fetcher() -> Fetcher {
    Arc::new(|url: String| Box::pin(async move { cover_upgrade::fetch_best(&url).await }))
}

/// The production [`Sleeper`] (`time.sleep`).
fn default_sleeper() -> Sleeper {
    Arc::new(|seconds: f64| Box::pin(tokio::time::sleep(Duration::from_secs_f64(seconds))))
}

/// `datetime.now(timezone.utc).isoformat(timespec='seconds')`.
fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// One check of every watched playlist's and album folder's picture, running
/// in a background task. `look_only` lists what could be bigger and writes
/// nothing.
pub struct CoverCheck {
    status: Mutex<Value>,
    stop: AtomicBool,
    fetch: Fetcher,
    reader: CoverReader,
    on_finish: Mutex<Option<OnFinish>>,
}

impl Default for CoverCheck {
    fn default() -> Self {
        Self::with(default_fetcher(), album_covers::embedded_cover)
    }
}

impl CoverCheck {
    /// A check with the given picture fetch and embedded-cover read (the seams
    /// a test supplies).
    fn with(fetch: Fetcher, reader: CoverReader) -> Self {
        Self {
            status: Mutex::new(json!({ "state": "idle" })),
            stop: AtomicBool::new(false),
            fetch,
            reader,
            on_finish: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Value> {
        self.status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether a check runs now (`state == 'running'`).
    pub fn active(&self) -> bool {
        self.lock().get("state").and_then(Value::as_str) == Some("running")
    }

    /// The running or last check, with `counts` and `items` always present.
    pub fn status(&self) -> Value {
        let mut out = self.lock().clone();
        if let Some(object) = out.as_object_mut() {
            if !object.get("counts").is_some_and(Value::is_object) {
                object.insert("counts".to_string(), json!({}));
            }
            if !object.get("items").is_some_and(Value::is_array) {
                object.insert("items".to_string(), json!([]));
            }
        }
        out
    }

    /// Ask the run in hand to stop after the item it is on.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// The handler a finished check is passed to.
    pub fn set_on_finish(&self, handler: Option<OnFinish>) {
        *self
            .on_finish
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = handler;
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Set the running status, or refuse when one already runs (Python raises
    /// `ValueError('A cover check is already running')`).
    fn begin(&self, look_only: bool) -> Result<(), String> {
        let mut status = self.lock();
        if status.get("state").and_then(Value::as_str) == Some("running") {
            return Err("A cover check is already running".to_string());
        }
        self.stop.store(false, Ordering::SeqCst);
        *status = json!({
            "state": "running",
            "look_only": look_only,
            "phase": "listing",
            "done": 0,
            "total": 0,
            "playlists": 0,
            "albums": 0,
            "counts": cover_upgrade::blank_counts(),
            "items": [],
            "started_at": now_iso(),
            "finished_at": null,
            "error": null,
        });
        Ok(())
    }

    /// Begin a check in a background task and return its starting status.
    /// `Err` when a check already runs.
    pub fn start(self: &Arc<Self>, prepare: Prepare, look_only: bool) -> Result<Value, String> {
        self.begin(look_only)?;
        let this = Arc::clone(self);
        let sleep = default_sleeper();
        tokio::runtime::Handle::current().spawn(async move {
            this.run(prepare, look_only, sleep).await;
        });
        Ok(self.status())
    }

    /// The run (Python `_run`).
    async fn run(self: &Arc<Self>, prepare: Prepare, look_only: bool, sleep: Sleeper) {
        let mut state: &'static str = "done";
        let mut error: Option<String> = None;
        if let Err(message) = self.walk(&prepare, look_only, &sleep, &mut state).await {
            state = "failed";
            error = Some(message.chars().take(200).collect());
        }
        let final_status = {
            let mut status = self.lock();
            status["state"] = Value::from(state);
            status["error"] = error.map_or(Value::Null, Value::from);
            status["finished_at"] = Value::from(now_iso());
            // Biggest gains first.
            if let Some(items) = status.get_mut("items").and_then(Value::as_array_mut) {
                items.sort_by_key(|item| {
                    let failed = item.get("state").and_then(Value::as_str) == Some(ITEM_FAILED);
                    let gain = item.get("gain").and_then(Value::as_i64).unwrap_or(0);
                    (failed, -gain)
                });
            }
            status.clone()
        };
        let counts = final_status.get("counts").cloned().unwrap_or_default();
        let count = |key: &str| counts.get(key).and_then(Value::as_i64).unwrap_or(0);
        tracing::info!(
            state,
            look_only,
            upgraded = count("upgraded"),
            can_upgrade = count("can_upgrade"),
            best = count("best"),
            none = count("none"),
            failed = count("failed"),
            "cover check finished"
        );
        let handler = self
            .on_finish
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(handler) = handler {
            handler(final_status);
        }
    }

    /// List the targets, then walk the playlists and the albums.
    async fn walk(
        &self,
        prepare: &Prepare,
        look_only: bool,
        sleep: &Sleeper,
        state: &mut &'static str,
    ) -> Result<(), String> {
        let (playlists, albums) = (**prepare)().await?;
        {
            let mut status = self.lock();
            status["phase"] = Value::from("playlists");
            status["total"] = Value::from((playlists.len() + albums.len()) as i64);
            status["playlists"] = Value::from(playlists.len() as i64);
            status["albums"] = Value::from(albums.len() as i64);
        }
        for (index, target) in playlists.iter().enumerate() {
            if index != 0 {
                (**sleep)(LOOKUP_PAUSE_SECONDS).await;
            }
            if self.stopped() {
                *state = "stopped";
                break;
            }
            self.playlist(target, look_only).await;
        }
        if *state != "stopped" {
            self.lock()["phase"] = Value::from("albums");
            for target in albums.iter() {
                if self.stopped() {
                    *state = "stopped";
                    break;
                }
                self.album(target, look_only);
            }
        }
        Ok(())
    }

    /// One item's result row (Python `_item`).
    fn item(kind: &str, name: &str, before: i64, after: i64, state: &str) -> Value {
        json!({
            "kind": kind,
            "name": name,
            "before": before,
            "after": after,
            "gain": (after - before).max(0),
            "state": state,
        })
    }

    /// Count one outcome and list it (up to [`ITEMS_MAX`]).
    fn count(&self, key: &str, item: Option<Value>) {
        let mut status = self.lock();
        if let Some(done) = status.get_mut("done") {
            *done = Value::from(done.as_i64().unwrap_or(0) + 1);
        }
        if let Some(counts) = status.get_mut("counts").and_then(Value::as_object_mut) {
            let seen = counts.get(key).and_then(Value::as_i64).unwrap_or(0);
            counts.insert(key.to_string(), Value::from(seen + 1));
        }
        if let Some(item) = item
            && let Some(items) = status.get_mut("items").and_then(Value::as_array_mut)
            && items.len() < ITEMS_MAX
        {
            items.push(item);
        }
    }

    /// Look at one watched playlist's picture (Python `_playlist`).
    async fn playlist(&self, target: &PlaylistTarget, look_only: bool) {
        let cover_path = target.m3u_path.with_extension("jpg");
        let url = (target.lookup)().await;
        if url.is_empty() {
            self.count("none", None);
            return;
        }
        let (data, new_px) = (self.fetch)(url.clone()).await;
        let Some(data) = data else {
            self.count(
                "failed",
                Some(Self::item("playlist", &target.name, 0, 0, ITEM_FAILED)),
            );
            return;
        };
        let saved_px = std::fs::read(&cover_path)
            .map(|bytes| i64::from(image_short_side(&bytes)))
            .unwrap_or(0);
        if new_px <= saved_px {
            self.count("best", None);
            return;
        }
        if look_only {
            self.count(
                "can_upgrade",
                Some(Self::item(
                    "playlist",
                    &target.name,
                    saved_px,
                    new_px,
                    ITEM_CAN_UPGRADE,
                )),
            );
            return;
        }
        let saved =
            cover_upgrade::save_watch_cover(&url, &target.m3u_path, Some((Some(data), new_px)))
                .await;
        if saved.path.is_none() || !saved.changed {
            self.count(
                "failed",
                Some(Self::item(
                    "playlist",
                    &target.name,
                    saved_px,
                    saved_px,
                    ITEM_FAILED,
                )),
            );
            return;
        }
        self.count(
            "upgraded",
            Some(Self::item(
                "playlist",
                &target.name,
                saved.before,
                saved.after,
                ITEM_UPGRADED,
            )),
        );
    }

    /// Look at one album folder (Python `_album`).
    fn album(&self, target: &AlbumTarget, look_only: bool) {
        let Some(found) =
            album_covers::check_folder_with(&target.folder, &target.songs, self.reader)
        else {
            self.count("none", None);
            return;
        };
        if !found.can_upgrade() {
            self.count("best", None);
            return;
        }
        if look_only {
            self.count(
                "can_upgrade",
                Some(Self::item(
                    "album",
                    &target.name,
                    found.before,
                    found.after,
                    ITEM_CAN_UPGRADE,
                )),
            );
            return;
        }
        if album_covers::upgrade_folder_with(&found, self.reader) {
            self.count(
                "upgraded",
                Some(Self::item(
                    "album",
                    &target.name,
                    found.before,
                    found.after,
                    ITEM_UPGRADED,
                )),
            );
        } else {
            self.count(
                "failed",
                Some(Self::item(
                    "album",
                    &target.name,
                    found.before,
                    found.before,
                    ITEM_FAILED,
                )),
            );
        }
    }
}

/// The process-wide check (Python's module `check`).
static CHECK: LazyLock<Arc<CoverCheck>> = LazyLock::new(|| Arc::new(CoverCheck::default()));

/// The process-wide check.
pub fn check() -> &'static Arc<CoverCheck> {
    &CHECK
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::{Path, PathBuf};

    use crate::storage_scan::ALBUM_COVER_FILENAME;

    /// What a [`Fetcher`] yields (named to satisfy `clippy::type_complexity`).
    type Fetched = Pin<Box<dyn Future<Output = (Option<Vec<u8>>, i64)> + Send>>;

    /// A Spotify "pickasso" mix picture, at the size `{size}` names.
    const MADE: &str = "https://pickasso.spotifycdn.com/image/ab67c0de0000{size}\
/dt/v1/img/topic/chill/06HL4z0CvFAxyc27GXpf02/en";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "downtify-cover-check-{tag}-{}-{:?}",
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

    /// The offline "download": every playlist picture comes back at 1280 px
    /// (Python's `_serve` swapping `downloader._download_cover`).
    fn fake_fetch(_url: String) -> Fetched {
        Box::pin(async { (Some(jpeg(1280)), 1280) })
    }

    /// Every song's embedded cover reads as 1200 px (Python's monkeypatched
    /// `album_covers.extract_embedded_cover`).
    fn fake_reader(_path: &Path) -> (Option<Vec<u8>>, Option<String>) {
        (Some(jpeg(1200)), Some("image/jpeg".to_string()))
    }

    fn no_sleep() -> Sleeper {
        Arc::new(|_seconds: f64| Box::pin(async {}))
    }

    /// One album folder with a `cover.jpg` and one song of a listed size
    /// (Python's `_album`).
    fn album(root: &Path, folder: &str, cover_px: u32, song_px: i64) -> AlbumTarget {
        let path = root.join(folder);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(ALBUM_COVER_FILENAME), jpeg(cover_px)).unwrap();
        let song = path.join("01 - Song.mp3");
        std::fs::write(&song, b"").unwrap();
        AlbumTarget {
            folder: path,
            name: folder.rsplit('/').next().unwrap().to_string(),
            songs: vec![(song, song_px)],
        }
    }

    /// Two playlists (one with a picture, one without) and two albums (one
    /// behind, one already the best) — Python's `_targets`.
    fn targets(root: &Path) -> (Vec<PlaylistTarget>, Vec<AlbumTarget>) {
        let small = MADE.replace("{size}", "deef");
        let playlist_dir = root.join("Soft Mix");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        std::fs::write(playlist_dir.join("Soft Mix.jpg"), jpeg(320)).unwrap();
        let playlists = vec![
            PlaylistTarget {
                name: "Soft Mix".to_string(),
                m3u_path: playlist_dir.join("Soft Mix.m3u"),
                lookup: Arc::new(move || -> Pin<Box<dyn Future<Output = String> + Send>> {
                    let url = small.clone();
                    Box::pin(async move { url })
                }),
            },
            PlaylistTarget {
                name: "Gone".to_string(),
                m3u_path: playlist_dir.join("Gone.m3u"),
                lookup: Arc::new(|| -> Pin<Box<dyn Future<Output = String> + Send>> {
                    Box::pin(async { String::new() })
                }),
            },
        ];
        let albums = vec![
            album(root, "Artist/Old", 300, 1200),
            album(root, "Artist/New", 1200, 1200),
        ];
        (playlists, albums)
    }

    /// Begin and run a check to completion, returning its status.
    async fn run_now(
        run: &Arc<CoverCheck>,
        playlists: Vec<PlaylistTarget>,
        albums: Vec<AlbumTarget>,
        look_only: bool,
        sleep: Sleeper,
    ) -> Value {
        run.begin(look_only).unwrap();
        let prepare: Prepare = Arc::new(move || {
            let playlists = playlists.clone();
            let albums = albums.clone();
            Box::pin(async move { Ok((playlists, albums)) })
        });
        run.run(prepare, look_only, sleep).await;
        run.status()
    }

    fn new_run() -> Arc<CoverCheck> {
        Arc::new(CoverCheck::with(Arc::new(fake_fetch), fake_reader))
    }

    #[tokio::test]
    async fn a_check_lists_what_could_be_bigger_and_writes_nothing() {
        let temp = TempDir::new("look-only");
        let (playlists, albums) = targets(&temp.0);
        let out = run_now(&new_run(), playlists, albums, true, no_sleep()).await;

        assert_eq!(out["state"], json!("done"));
        assert_eq!(
            out["counts"],
            json!({
                "upgraded": 0,
                "can_upgrade": 2,
                "best": 1,
                "none": 1,
                "failed": 0,
            })
        );
        let items: Vec<(String, i64, i64)> = out["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["name"].as_str().unwrap().to_string(),
                    item["before"].as_i64().unwrap(),
                    item["after"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            items,
            vec![
                ("Soft Mix".to_string(), 320, 1280),
                ("Old".to_string(), 300, 1200),
            ]
        );
        let jpg = temp.0.join("Soft Mix").join("Soft Mix.jpg");
        assert_eq!(image_short_side(&std::fs::read(&jpg).unwrap()), 320);
        assert_eq!(
            album_covers::saved_size(&temp.0.join("Artist").join("Old")),
            300
        );
    }

    #[tokio::test]
    async fn an_upgrade_run_replaces_the_small_pictures() {
        let temp = TempDir::new("upgrade");
        let (playlists, albums) = targets(&temp.0);
        let run = new_run();
        let finished = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sink = Arc::clone(&finished);
        run.set_on_finish(Some(Arc::new(move |value| {
            sink.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(value);
        })));

        let out = run_now(&run, playlists, albums, false, no_sleep()).await;

        assert_eq!(out["counts"]["upgraded"], json!(2));
        let jpg = temp.0.join("Soft Mix").join("Soft Mix.jpg");
        assert_eq!(image_short_side(&std::fs::read(&jpg).unwrap()), 1280);
        assert_eq!(
            album_covers::saved_size(&temp.0.join("Artist").join("Old")),
            1200
        );
        let finished = finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["state"], json!("done"));
    }

    #[test]
    fn a_second_check_is_refused_while_one_runs() {
        let run = new_run();
        *run.lock() = json!({ "state": "running" });
        let error = run.begin(true).unwrap_err();
        assert!(error.contains("already running"), "{error}");
    }

    #[tokio::test]
    async fn a_stop_ends_the_check_between_items() {
        let temp = TempDir::new("stop");
        let (playlists, albums) = targets(&temp.0);
        let run = new_run();
        let stopper = Arc::clone(&run);
        let sleep: Sleeper = Arc::new(move |_seconds: f64| {
            stopper.stop();
            Box::pin(async {})
        });

        let out = run_now(&run, playlists, albums, true, sleep).await;

        assert_eq!(out["state"], json!("stopped"));
        assert_eq!(out["done"], json!(1));
    }
}
