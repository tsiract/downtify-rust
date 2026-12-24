//! Saving a song's music video by hand (`API-05-12`).
//!
//! Ports the hand-picked half of `downtify/downloads/music_video.py`:
//! [`MusicVideoSaver::save_chosen`] gives the song at a library path the picked
//! YouTube video, in place of the one it had.
//!
//! `fetch_chosen` downloads into a working copy (`<name>.downtify-new`) beside
//! the song first, so a failed download leaves the previous video as it was;
//! the old file is only removed once the new one is in. A video another song
//! already has is linked rather than downloaded again, when
//! `music_video_shared` says so, and its measured picture box carries over.
//! `save_chosen` runs one of these per `(song, video)` at a time, so asking for
//! the same one twice waits for the first.
//!
//! The automatic lookup path (`fetch_for_track` → `find_video` and its video
//! ranking, `save_found` for a song whose row carried `music_video_id`) belongs
//! with the download pipeline and is not part of this slice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use downtify_core::paths::library_stored_path;
use downtify_core::settings::Settings;
use downtify_db::store::MusicVideos;
use downtify_download::driver::{VideoRequest, YtDlpDriver};
use downtify_library::library_context::{LibraryContext, resolve_library_video};
use downtify_library::music_video::{
    self, clean_format, clean_quality, format_crop, links_shared, render_name, saved_video,
};
use downtify_sources::song::Song;
use tokio::sync::Mutex as AsyncMutex;

/// A hand-picked save that failed: the message the route answers with (`502`).
pub type SaveResult<T> = Result<T, String>;

/// A save in flight, shared by every caller that asked for the same
/// `(song, video)` while it runs.
#[derive(Default)]
struct ChosenSlot {
    /// The answer, once the save that owns the slot finished.
    result: Option<SaveResult<Option<String>>>,
}

/// The saves in flight, by `(song, video id)`.
type ChosenMap = HashMap<(String, String), Arc<AsyncMutex<ChosenSlot>>>;

/// Downloads and records a song's hand-picked music video.
#[derive(Clone)]
pub struct MusicVideoSaver {
    /// The `music_videos`/`music_video_finds` store.
    store: MusicVideos,
    /// The persisted settings (name template, format, quality, sharing).
    settings: Arc<Settings>,
    /// The yt-dlp transport a music video is downloaded with.
    driver: Arc<YtDlpDriver>,
    /// What is being saved right now, by `(song, video id)`.
    chosen: Arc<Mutex<ChosenMap>>,
}

impl MusicVideoSaver {
    /// Build the saver over the store, the settings and the download transport.
    pub fn new(store: MusicVideos, settings: Arc<Settings>, driver: Arc<YtDlpDriver>) -> Self {
        MusicVideoSaver {
            store,
            settings,
            driver,
            chosen: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Give the song `stored` (its file at `full`) the video `video_id`, in
    /// place of the one it had (`fetch_chosen` + `submit_chosen`).
    ///
    /// The video's library path, or `None` when YouTube gave no file. Runs one
    /// save per `(stored, video_id)` at a time: a second caller asking for the
    /// same one while it runs waits for it and gets the same answer.
    pub async fn save_chosen(
        &self,
        stored: &str,
        video_id: &str,
        song: &Song,
        full: &Path,
        ctx: &LibraryContext,
    ) -> SaveResult<Option<String>> {
        let key = (key_of(stored), video_id.trim().to_string());
        let slot = {
            let mut map = self.chosen.lock().expect("chosen lock");
            Arc::clone(
                map.entry(key.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(ChosenSlot::default()))),
            )
        };
        let mut guard = slot.lock().await;
        if let Some(result) = &guard.result {
            // Another caller ran the same save while we waited.
            return result.clone();
        }
        let result = self.fetch_chosen(ctx, stored, &key.1, song, full).await;
        guard.result = Some(result.clone());
        drop(guard);
        self.chosen.lock().expect("chosen lock").remove(&key);
        result
    }

    /// `fetch_chosen`: save `video_id` as the song's video, replacing the one it
    /// had. The video's library path, or `None` when YouTube gave no file.
    async fn fetch_chosen(
        &self,
        ctx: &LibraryContext,
        stored: &str,
        video_id: &str,
        song: &Song,
        full: &Path,
    ) -> SaveResult<Option<String>> {
        // Picking the video the song already has changes nothing.
        if self
            .store
            .video_id(stored)
            .await
            .map_err(|err| err.to_string())?
            .as_deref()
            == Some(video_id)
            && let Some(previous) = self
                .store
                .get(stored)
                .await
                .map_err(|err| err.to_string())?
            && resolve_library_video(&previous, ctx).is_some()
        {
            return Ok(Some(previous));
        }

        let name_setting = setting_str(&self.settings, "music_video_name");
        let name = render_name(&name_setting, full, song);
        let format_setting = setting_str(&self.settings, "music_video_format");
        let quality_setting = setting_str(&self.settings, "music_video_quality");
        let shared_setting = setting_str(&self.settings, "music_video_shared");
        let container = clean_format(Some(format_setting.as_str()));
        let parent = full.parent().unwrap_or_else(|| Path::new("."));
        let working = format!("{name}{}", music_video::WORKING_SUFFIX);

        // Clear a leftover working copy from an interrupted save.
        while let Some(leftover) = saved_video(parent, &working) {
            let _ = std::fs::remove_file(leftover);
        }

        let mut crop = String::new();
        let copy = if links_shared(Some(shared_setting.as_str())) {
            saved_copy(&self.store, video_id, ctx, stored).await?
        } else {
            None
        };
        let fresh = match copy {
            Some((_other, source, copy_crop)) => {
                crop = copy_crop;
                let target = parent.join(format!("{working}{}", suffix_of(&source)));
                music_video::link_copy(&source, &target).map_err(|err| err.to_string())?;
                Some(target)
            }
            None => {
                let quality = clean_quality(Some(quality_setting.as_str()));
                download(
                    &self.driver,
                    video_id,
                    parent,
                    &working,
                    &container,
                    &quality,
                )
                .await
            }
        };
        let Some(fresh) = fresh else {
            tracing::warn!("Music video {video_id} left no file for {stored}");
            return Ok(None);
        };

        // The old video goes only now the new one is in hand.
        let previous = self
            .store
            .get(stored)
            .await
            .map_err(|err| err.to_string())?;
        let mut old_files: Vec<PathBuf> = Vec::new();
        if let Some(previous) = &previous
            && let Some(path) = resolve_library_video(previous, ctx)
        {
            old_files.push(path);
        }
        if let Some(path) = saved_video(parent, &name) {
            old_files.push(path);
        }
        for path in old_files {
            let _ = std::fs::remove_file(path);
        }

        // A new name for the same file: another song's link to it stays.
        let final_path = fresh.with_file_name(format!("{name}{}", suffix_of(&fresh)));
        std::fs::rename(&fresh, &final_path).map_err(|err| err.to_string())?;
        let video = record(&self.store, stored, &final_path, video_id, ctx, &crop).await?;
        Ok(Some(video))
    }
}

/// Note `saved` as `stored`'s video, with its picture box: `crop` when it is
/// known already (another song's copy), else measured (`_record`).
async fn record(
    store: &MusicVideos,
    stored: &str,
    saved: &Path,
    video_id: &str,
    ctx: &LibraryContext,
    crop: &str,
) -> SaveResult<String> {
    let video = stored_of(saved, ctx);
    store
        .set(stored, &video, video_id)
        .await
        .map_err(|err| err.to_string())?;
    let value = if crop.is_empty() {
        format_crop(music_video::detect_crop(saved).await)
    } else {
        crop.to_string()
    };
    store
        .set_crop(stored, &value)
        .await
        .map_err(|err| err.to_string())?;
    tracing::info!("Music video saved: {video} ({video_id})");
    Ok(video)
}

/// The video `video_id` as another song has it saved: `(that song, its video
/// file, the picture box measured)`, `None` when no song other than
/// `other_than` has it, or its file is gone (`saved_copy`).
async fn saved_copy(
    store: &MusicVideos,
    video_id: &str,
    ctx: &LibraryContext,
    other_than: &str,
) -> SaveResult<Option<(String, PathBuf, String)>> {
    let other = key_of(other_than);
    for row in store
        .saved_as(video_id)
        .await
        .map_err(|err| err.to_string())?
    {
        if row.file == other {
            continue;
        }
        if let Some(path) = resolve_library_video(&row.video, ctx) {
            return Ok(Some((row.file, path, row.crop)));
        }
    }
    Ok(None)
}

/// Download `video_id` as `folder/name` (the song's own yt-dlp options); the
/// file saved, if any (`_download`).
async fn download(
    driver: &YtDlpDriver,
    video_id: &str,
    folder: &Path,
    name: &str,
    container: &str,
    quality: &str,
) -> Option<PathBuf> {
    let request = VideoRequest::new(video_id, folder, name)
        .with_container(container)
        .with_quality(quality);
    match driver.download_video(&request).await {
        Ok(_) => saved_video(folder, name),
        Err(err) => {
            tracing::warn!("Music video {video_id} could not be downloaded: {err}");
            None
        }
    }
}

/// A stored path's key: trimmed, with `\` normalised to `/` (`MusicVideos._key`).
fn key_of(file: &str) -> String {
    file.trim().replace('\\', "/")
}

/// The library path of the file at `path` for the context's roots.
fn stored_of(path: &Path, ctx: &LibraryContext) -> String {
    library_stored_path(
        path,
        &ctx.download_dir,
        ctx.slskd_dir.as_deref(),
        &ctx.extra_dirs,
    )
}

/// A path's extension with its dot (`.mp4`), or `""`.
fn suffix_of(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default()
}

/// A string setting, `""` for anything else (`settings.get(key) or ''`).
fn setting_str(settings: &Settings, key: &str) -> String {
    settings
        .get(key)
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_suffixes_match_the_store() {
        assert_eq!(key_of("  Album\\Song.mp3 "), "Album/Song.mp3");
        assert_eq!(key_of("Album/Song.mp3"), "Album/Song.mp3");
        assert_eq!(suffix_of(Path::new("Song-video.mp4")), ".mp4");
        assert_eq!(suffix_of(Path::new("Song-video")), "");
    }

    #[test]
    fn an_absent_setting_falls_back_to_the_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-video-save-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings::load(&dir);
        assert_eq!(setting_str(&settings, "music_video_name"), "");
        assert_eq!(clean_format(Some("")), "mp4");
        assert_eq!(clean_quality(Some("")), "1080");
        assert!(links_shared(Some("")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
