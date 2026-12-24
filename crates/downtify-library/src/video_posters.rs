//! Posters of the saved music videos, for the Library's Videos tab
//! (`API-05-06`).
//!
//! Each video gets one picture taken from the video itself, so it works
//! offline and shows what was saved rather than YouTube's thumbnail: `ffmpeg`
//! looks at a stretch of frames a third of the way in and keeps the most
//! typical one (its `thumbnail` filter, which skips black and blurry frames),
//! with black bars burnt into the picture cropped away when they were measured
//! ([`crate::music_video::detect_crop`]). The length and size are kept beside
//! it, so the Videos tab shows how long a video is without opening it.
//!
//! Posters live under `<data>/video_posters`, named after the video's resolved
//! path, size and modification time, so a replaced video gets a new one. Ports
//! `downtify/library/video_posters.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;

use crate::music_video::{Crop, probe, run_capture};

/// Poster width (px); the height follows the picture.
pub const POSTER_WIDTH: i64 = 960;
/// Where in the video the poster is looked for (share of its length).
const POSTER_AT: f64 = 0.33;
/// Frames `ffmpeg`'s `thumbnail` filter picks the poster from.
const FRAMES: i64 = 60;
/// How many posters may be taken at once.
const DEFAULT_MAX_CONCURRENT: usize = 2;

/// The name `video`'s poster is kept under: its resolved path, size and
/// modification time (`None` when the file is gone).
pub fn poster_key(video: &Path) -> Option<String> {
    let stat = std::fs::metadata(video).ok()?;
    let resolved = std::fs::canonicalize(video).unwrap_or_else(|_| video.to_path_buf());
    let mtime_ns = stat
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let text = format!("{}|{}|{}", resolved.to_string_lossy(), stat.len(), mtime_ns);
    let mut hasher = Sha1::new();
    hasher.update(text.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    Some(hex.chars().take(24).collect())
}

/// Poster pictures (and length) of saved videos, made on first ask.
pub struct VideoPosters {
    dir: PathBuf,
    slots: Arc<Semaphore>,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    warming: Mutex<Option<JoinHandle<()>>>,
}

impl VideoPosters {
    /// A poster cache writing under `dir`, taking up to two posters at once.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        VideoPosters {
            dir: dir.into(),
            slots: Arc::new(Semaphore::new(DEFAULT_MAX_CONCURRENT.max(1))),
            locks: Mutex::new(HashMap::new()),
            warming: Mutex::new(None),
        }
    }

    /// The per-key lock that keeps two callers from taking the same poster
    /// twice.
    fn key_lock(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().unwrap();
        Arc::clone(
            locks
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    /// `{duration, width, height}` of `video` once its poster was made, else
    /// `None` (never runs `ffmpeg`).
    pub fn info(&self, video: &Path) -> Option<Value> {
        let key = poster_key(video)?;
        let text = std::fs::read_to_string(self.dir.join(format!("{key}.json"))).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        value.is_object().then_some(value)
    }

    /// `video`'s poster (a JPEG), made now if needed; `None` when `ffmpeg`
    /// couldn't take one. `crop` is the picture's box inside the frame
    /// (`GET /api/music-video`'s `crop`).
    pub async fn poster(&self, video: &Path, crop: Option<&Crop>) -> Option<PathBuf> {
        let key = poster_key(video)?;
        let target = self.dir.join(format!("{key}.jpg"));
        if target.is_file() {
            return Some(target);
        }
        let lock = self.key_lock(&key);
        let _guard = lock.lock().await;
        let _permit = self.slots.acquire().await.ok()?;
        if target.is_file() {
            return Some(target);
        }
        let _ = std::fs::create_dir_all(&self.dir);
        let (duration, width, height) = probe(video).await;
        if !take_frame(video, &target, duration, crop).await {
            return None;
        }
        let body = json!({
            "duration": (duration != 0.0).then(|| (duration * 100.0).round() / 100.0),
            "width": (width != 0).then_some(width),
            "height": (height != 0).then_some(height),
        });
        let _ = std::fs::write(self.dir.join(format!("{key}.json")), body.to_string());
        Some(target)
    }

    /// Make the posters the `(path, crop)` videos still lack, on one background
    /// task, so the Videos tab knows every length on its next visit. Whether it
    /// started (one warm-up at a time).
    pub fn warm(self: &Arc<Self>, videos: Vec<(PathBuf, Option<Crop>)>) -> bool {
        let missing: Vec<(PathBuf, Option<Crop>)> = videos
            .into_iter()
            .filter(|(video, _)| self.info(video).is_none())
            .collect();
        if missing.is_empty() {
            return false;
        }
        let mut warming = self.warming.lock().unwrap();
        if warming.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return false;
        }
        let posters = Arc::clone(self);
        *warming = Some(tokio::spawn(async move { posters.run_warm(missing).await }));
        true
    }

    /// Take every missing poster in turn, swallowing failures
    /// (`VideoPosters._warm`).
    async fn run_warm(self: Arc<Self>, videos: Vec<(PathBuf, Option<Crop>)>) {
        for (video, crop) in videos {
            let _ = self.poster(&video, crop.as_ref()).await;
        }
    }
}

/// The `ffmpeg` filter chain that makes a poster: the most typical of
/// [`FRAMES`] frames, the black bars cropped off, scaled down.
pub fn poster_filter(crop: Option<&Crop>) -> String {
    let mut steps = vec![format!("thumbnail={FRAMES}")];
    if let Some(crop) = crop
        && crop.width > 0
        && crop.height > 0
    {
        steps.push(format!(
            "crop={}:{}:{}:{}",
            crop.width, crop.height, crop.x, crop.y
        ));
    }
    steps.push(format!("scale='min({POSTER_WIDTH},iw)':-2"));
    steps.join(",")
}

/// Take one frame from `video` into `target`, cropped and scaled
/// (`_take_frame`); whether a poster was written.
async fn take_frame(video: &Path, target: &Path, duration: f64, crop: Option<&Crop>) -> bool {
    let working = target.with_extension("part.jpg");
    let start = if duration != 0.0 {
        format!("{:.2}", (duration * POSTER_AT).max(0.0))
    } else {
        "0".to_string()
    };
    let args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
        "-ss".to_string(),
        start,
        "-i".to_string(),
        video.to_string_lossy().into_owned(),
        "-vf".to_string(),
        poster_filter(crop),
        "-frames:v".to_string(),
        "1".to_string(),
        "-q:v".to_string(),
        "4".to_string(),
        "-y".to_string(),
        working.to_string_lossy().into_owned(),
    ];
    if run_capture("ffmpeg", &args, 60).await.is_none() {
        let _ = std::fs::remove_file(&working);
        return false;
    }
    if !std::fs::metadata(&working).is_ok_and(|stat| stat.len() > 0) {
        let _ = std::fs::remove_file(&working);
        return false;
    }
    std::fs::rename(&working, target).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poster_key_is_stable_and_short() {
        let dir = std::env::temp_dir().join(format!("downtify-poster-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Song.mp4");
        std::fs::write(&video, b"video-bytes").unwrap();
        let key = poster_key(&video).unwrap();
        assert_eq!(key.len(), 24);
        assert_eq!(poster_key(&video).unwrap(), key);
        assert!(poster_key(&dir.join("Missing.mp4")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_poster_filter_crops_only_a_real_box() {
        assert_eq!(poster_filter(None), "thumbnail=60,scale='min(960,iw)':-2");
        let crop = Crop {
            width: 1280,
            height: 480,
            x: 0,
            y: 120,
            video_width: 1280,
            video_height: 720,
        };
        assert_eq!(
            poster_filter(Some(&crop)),
            "thumbnail=60,crop=1280:480:0:120,scale='min(960,iw)':-2"
        );
        // A zero-sized box is ignored (no real crop was measured).
        let empty = Crop {
            width: 0,
            height: 0,
            ..crop
        };
        assert_eq!(
            poster_filter(Some(&empty)),
            "thumbnail=60,scale='min(960,iw)':-2"
        );
    }

    #[test]
    fn info_reads_back_a_written_sidecar() {
        let dir = std::env::temp_dir().join(format!("downtify-posterinfo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Song.mp4");
        std::fs::write(&video, b"video-bytes").unwrap();
        let posters = VideoPosters::new(&dir);
        assert!(posters.info(&video).is_none());
        let key = poster_key(&video).unwrap();
        std::fs::write(
            dir.join(format!("{key}.json")),
            json!({"duration": 12.0, "width": 1920, "height": 1080}).to_string(),
        )
        .unwrap();
        let info = posters.info(&video).unwrap();
        assert_eq!(info["height"], json!(1080));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
