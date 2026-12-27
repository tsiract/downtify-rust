//! The concrete download pipeline (`RG-STEP-05`, `RES-02` … `RES-06`).
//!
//! The [`JobRunner`] the queue calls to turn one queued song into a tagged,
//! filed audio file. It ports the single-song path of
//! `downtify/downloads/downloader.py` (`_download_impl` → `_fetch_and_tag` →
//! `_tag_file`) onto the pieces this workspace already owns: the match core
//! ([`downtify_sources::ytmusic::find_match`]), the yt-dlp driver
//! ([`downtify_download::driver`]) and the tagging crate
//! ([`downtify_tagging`]).
//!
//! One job runs, in order: skip when the song is already on disk and
//! overwriting is off; refuse a song past the duration cap; resolve the song to
//! a YouTube video id (a video id the song already carries is used as it is);
//! download it into the queue's staging folder; fetch the cover and the lyrics
//! while it downloads; embed the tags; deliver the file into the library; and
//! report the stored filename.
//!
//! Nothing here ever *gives up* on a song. A missing match, a refusal or a
//! failed download is reported as [`JobOutcome::Failed`] and the queue records
//! it, so the monitor's backoff (`RG-STEP-08`) can bring it back later.
//!
//! Deliberately not in this slice (each is its own capability): the slskd and
//! Deemix audio providers and the `audio_providers` ordering (`RG-STEP-10`),
//! ISRC writing (`RES-06`), ReplayGain measurement, `verify_downloaded_audio`
//! and `overwrite_keep_better`'s quality comparison.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use downtify_core::env::Paths;
use downtify_core::paths::ResolvedLibraryRoots;
use downtify_core::settings::Settings;
use downtify_db::DownloadJob;
use downtify_db::store::CompilationMarks;
use downtify_download::driver::{Acquire, AcquireRequest};
use downtify_download::progress::{ProgressBus, ProgressEvent, STATUS_DOWNLOADING};
use downtify_download::queue::{JobFuture, JobOutcome, JobRunner, QueueOptions};
use downtify_download::{DownloadError, Result};
use downtify_library::trash::LibraryTrash;
use downtify_monitor::{Attempt, DownloadPolicy, PolicyError, PolicySong};
use downtify_sources::http::HttpClient;
use downtify_sources::song::Song;
use downtify_sources::soundcloud::soundcloud_track_url;
use downtify_sources::ytmusic::{SongTarget, find_match};
use downtify_sources::ytmusic_search::{InnerTubeSearch, YtDlpSearch};
use downtify_tagging::lyrics::LrcSettings;
use downtify_tagging::naming::{self, Placement};
use downtify_tagging::{cover, lyrics, tags};
use serde_json::Value;

/// The longest a track may run and still be downloaded, when the setting is
/// absent (`MAX_TRACK_DURATION_SECONDS`).
const DEFAULT_MAX_TRACK_DURATION_SECONDS: i64 = 600;

/// The settings value that means "keep the source's own audio" instead of
/// converting it (the `keep_youtube_original` setting).
const ORIGINAL_FORMAT: &str = "original";

/// Audio providers a song may be resolved from, in the order the UI offers
/// them (`AUDIO_PROVIDERS`). `slskd` and `deemix` only count once enabled.
pub const AUDIO_PROVIDERS: [&str; 5] =
    ["youtube-music", "youtube", "soundcloud", "slskd", "deemix"];

/// The `artwork_sources`/`cover_largest` preference: ask every remote cover
/// source and keep the largest image that beats the file's own.
const COVER_PREFERENCE: &str = cover::PREFERENCE_HIGHEST;

/// Everything one job reads from the saved settings and the environment.
#[derive(Debug, Clone)]
struct JobConfig {
    /// Where the song lands and how it is named.
    placement: Placement,
    /// The container yt-dlp converts to, or `original`.
    audio_format: String,
    /// The conversion bitrate (empty for the format's default).
    audio_bitrate: String,
    /// Whether a remote cover is fetched and embedded.
    download_cover_art: bool,
    /// The smallest cover width worth keeping (the `cover_min_resolution`
    /// setting).
    cover_min_resolution: i64,
    /// The lyrics providers to try, in order (empty when lyrics are off).
    lyrics_providers: Vec<String>,
    /// Embed the time-synced LRC text, not the plain one.
    lyrics_synced_only: bool,
    /// Where the `.lrc` sidecar goes.
    lrc: LrcSettings,
    /// The `max_track_duration_seconds` cap (`0` disables it).
    max_track_duration_seconds: i64,
    /// Whether an existing file is overwritten rather than skipped.
    overwrite_existing_files: bool,
    /// The per-playlist folder this job files into, when it carries one.
    subdir: Option<String>,
}

impl JobConfig {
    /// Read the settings for one job. `options` is the job's own options bag.
    fn from_settings(settings: &Settings, paths: &Paths, options: &Value) -> Self {
        let format = text(settings.get("format").as_ref()).unwrap_or_else(|| "mp3".to_string());
        let audio_format = if settings.is_true("keep_youtube_original") {
            ORIGINAL_FORMAT.to_string()
        } else {
            format.clone()
        };
        let output_template = text(settings.get("output").as_ref())
            .map(|template| template.replace(".{output-ext}", ""))
            .unwrap_or_else(|| naming::DEFAULT_OUTPUT_TEMPLATE.replace(".{output-ext}", ""));
        let placement = Placement {
            download_dir: paths.download_dir.clone(),
            output_template,
            audio_format: format,
            organize_by_artist: settings.flag("organize_by_artist", false),
            organize_by_album: settings.flag("organize_by_album", false),
            match_folder_case: settings.flag("match_folder_case", true),
        };
        let lyrics_lrc_dir = text(settings.get("lyrics_lrc_dir").as_ref())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(lyrics::DEFAULT_LYRICS_LRC_DIR));
        JobConfig {
            placement,
            audio_format,
            audio_bitrate: text(settings.get("bitrate").as_ref())
                .unwrap_or_else(|| "320".to_string()),
            download_cover_art: settings.flag("download_cover_art", true),
            cover_min_resolution: int(settings.get("cover_min_resolution").as_ref())
                .unwrap_or(0)
                .max(0),
            lyrics_providers: lyrics::providers_from_settings(
                settings.flag("download_lyrics", true),
                &string_list(settings.get("lyrics_providers").as_ref()),
            ),
            lyrics_synced_only: settings.flag("lyrics_synced_only", false),
            lrc: LrcSettings {
                beside: settings.flag("lyrics_lrc_beside", true),
                dir: lyrics_lrc_dir,
                roots: ResolvedLibraryRoots::from_dirs(&paths.download_dir, None, &[]),
            },
            max_track_duration_seconds: int(settings.get("max_track_duration_seconds").as_ref())
                .unwrap_or(DEFAULT_MAX_TRACK_DURATION_SECONDS),
            overwrite_existing_files: settings.flag("overwrite_existing_files", true),
            subdir: text(options.get("subdir")),
        }
    }
}

/// The concrete [`JobRunner`]: resolve, download, tag and deliver one song.
#[derive(Clone)]
pub struct DownloadRunner {
    client: Arc<HttpClient>,
    acquire: Arc<dyn Acquire>,
    settings: Arc<Settings>,
    paths: Paths,
    /// The automatic-download policy (`CAP-11`), when one is attached.
    policy: Option<DownloadPolicy>,
    /// The recoverable music trash (`API-21`), when one is configured: a song
    /// held back there is an exclusion, not a failed attempt.
    trash: Option<Arc<LibraryTrash>>,
    /// The albums an admin marked (or unmarked) as compilations by hand
    /// (`API-08`), when one is configured: a song of such an album is tagged
    /// with the album artist and caption the mark remembers.
    compilation_marks: Option<CompilationMarks>,
}

impl DownloadRunner {
    /// Build the runner over the outbound HTTP client, the acquisition
    /// transport (the yt-dlp driver in production) and the live state.
    pub fn new(
        client: Arc<HttpClient>,
        acquire: Arc<dyn Acquire>,
        settings: Arc<Settings>,
        paths: Paths,
    ) -> Self {
        DownloadRunner {
            client,
            acquire,
            settings,
            paths,
            policy: None,
            trash: None,
            compilation_marks: None,
        }
    }

    /// Attach the recoverable music trash (`API-21`): the runner then refuses a
    /// song an admin sent there, exactly as Python's `Downloader.trash_store`
    /// gate sits at the top of `_download_impl`.
    pub fn with_trash(mut self, trash: Option<Arc<LibraryTrash>>) -> Self {
        self.trash = trash;
        self
    }

    /// Attach the automatic-download policy (`CAP-11`): the runner then honours
    /// the reversible exclusions and the cumulative attempt-time budget, exactly
    /// as Python's `Downloader.download_policy` wraps `_download_inner`.
    pub fn with_policy(mut self, policy: DownloadPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Attach the hand-set compilation marks (`API-08`): a song whose album an
    /// admin marked or unmarked gets the same album artist and compilation flag
    /// as the album's already-downloaded tracks, exactly as Python wires
    /// `Downloader.album_override` to `compilation.CompilationMarks.override_for`.
    pub fn with_compilation_marks(mut self, marks: CompilationMarks) -> Self {
        self.compilation_marks = Some(marks);
        self
    }

    /// Begin a policy attempt for *song* (`CAP-11`), or `None` when there is no
    /// policy attached or the song cannot be identified at all (Python falls
    /// through to a plain download on `identity_uncertain`).
    async fn begin_attempt(
        &self,
        song: &PolicySong,
    ) -> std::result::Result<Option<Attempt>, String> {
        let Some(policy) = self.policy.as_ref() else {
            return Ok(None);
        };
        match policy.begin(song, self.retry_budget_seconds()).await {
            Ok(attempt) => Ok(Some(attempt)),
            Err(PolicyError::IdentityUncertain) => Ok(None),
            Err(error) => Err(policy_message(&error)),
        }
    }

    /// The cumulative attempt budget, in seconds: the
    /// `download_retry_budget_minutes` setting clamped to `0..=1440` minutes
    /// (`0` = no budget), exactly as Python's `download_policy_limit` clamps.
    fn retry_budget_seconds(&self) -> i64 {
        int(self.settings.get("download_retry_budget_minutes").as_ref())
            .unwrap_or(0)
            .clamp(0, 1440)
            * 60
    }

    /// The pipeline body, shared by the trait's boxed future.
    ///
    /// Wraps [`DownloadRunner::body`] in the automatic-download policy
    /// (`CAP-11`), mirroring Python's `Downloader.download` around
    /// `_download_inner`: `begin` refuses a song that is excluded (and a second
    /// run of one already going), `check` runs before the fetch, `body` checks
    /// again before it may publish, and `finish` records the outcome however
    /// the job ended.
    async fn run_job(
        &self,
        job: &DownloadJob,
        options: &QueueOptions,
        progress: &ProgressBus,
    ) -> Result<JobOutcome> {
        let value = job.song.clone();
        let song: Song = serde_json::from_value(value.clone())
            .map_err(|error| DownloadError::Message(format!("unreadable song payload: {error}")))?;
        let config = JobConfig::from_settings(&self.settings, &self.paths, &job.options);

        let mut attempt = match self.begin_attempt(&policy_song(&song)).await {
            Ok(attempt) => attempt,
            Err(message) => return Ok(JobOutcome::Failed { message }),
        };
        // A pending exclusion stops the job before it fetches anything. Python
        // keeps this inside the `try`, so the `finally` still ends the attempt.
        let precheck = match attempt.as_mut() {
            Some(attempt) => attempt.check(true).await,
            None => Ok(()),
        };
        let result = match precheck {
            Ok(()) => {
                self.body(&value, &song, &config, job, options, progress, &mut attempt)
                    .await
            }
            Err(error) => Ok(JobOutcome::Failed {
                message: policy_message(&error),
            }),
        };

        // Like Python's `finally`, the attempt always ends. A skip or a
        // completed download is a truthy result there, so both clear the
        // budget; a monitor-driven release never counts, so its budget keeps
        // accumulating (`_monitor_release`).
        if let Some(attempt) = attempt.as_ref() {
            let successful = matches!(
                &result,
                Ok(JobOutcome::Completed { .. }) | Ok(JobOutcome::Skipped { .. })
            ) && value.get("_monitor_release").is_none();
            if let Err(error) = attempt.finish(successful).await {
                tracing::warn!(%error, "could not record the download policy outcome");
            }
        }
        result
    }

    /// Apply a remembered compilation mark to *song* (`album_override`): the
    /// album artist and compilation flag an admin set for its album by hand.
    /// A store error is logged and the song keeps its source's values, exactly
    /// as Python's `_with_album_override` swallows a failing hook.
    async fn apply_album_override(&self, song: &mut Song) {
        let Some(marks) = self.compilation_marks.as_ref() else {
            return;
        };
        let album = song.album_name.as_str();
        let album_artist = song.album_artist.as_deref().unwrap_or("");
        let compilation = song.compilation.unwrap_or(false);
        match marks
            .override_for(album, album_artist, &song.artists, compilation)
            .await
        {
            Ok(Some(over)) => {
                song.album_artist = Some(over.album_artist);
                song.compilation = Some(over.compilation);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, name = %song.name, "the album override failed");
            }
        }
    }

    /// One job's whole work, from the on-disk skip to delivery. `attempt` is
    /// the policy attempt the caller began; it is checked again here right
    /// before the download may publish.
    #[allow(clippy::too_many_arguments)]
    async fn body(
        &self,
        value: &Value,
        song: &Song,
        config: &JobConfig,
        job: &DownloadJob,
        options: &QueueOptions,
        progress: &ProgressBus,
        attempt: &mut Option<Attempt>,
    ) -> Result<JobOutcome> {
        // 0. A song sent to the music trash stays out until an admin restores
        //    it or allows it again — an exclusion, not a failed attempt.
        if let Some(trash) = self.trash.as_ref()
            && trash.blocked(value).await.unwrap_or(false)
        {
            return Ok(JobOutcome::Failed {
                message: "library_trash_excluded".to_string(),
            });
        }

        // 0b. What an admin set for this album by hand wins over the source
        //     (`album_override`), applied before the skip check so both the
        //     destination path and the tags use it — Python's
        //     `_with_album_override` after enrichment.
        let mut overridden = song.clone();
        self.apply_album_override(&mut overridden).await;
        let song = &overridden;

        // 1. Already in the library and overwriting is off: skip (RULE-14).
        if !config.overwrite_existing_files
            && let Some(filename) =
                naming::existing_filename_for(song, &config.placement, config.subdir.as_deref(), "")
        {
            return Ok(JobOutcome::Skipped {
                bytes: file_bytes(&config.placement.download_dir.join(&filename)),
                filename,
                provider: String::new(),
            });
        }

        // 2. The duration cap.
        if let Some(message) = over_duration(song, config.max_track_duration_seconds) {
            return Ok(JobOutcome::Failed { message });
        }

        // 3. Resolve the song to something yt-dlp can fetch.
        let (video_id, provider) = match self.resolve(value, song).await {
            Some(resolved) => resolved,
            None => {
                return Ok(JobOutcome::Failed {
                    message: format!("Could not find a YouTube match for \"{}\"", song.name),
                });
            }
        };

        // 4. Download it into the job's private staging folder.
        let folder = options.staging.begin_job().map_err(|error| {
            DownloadError::Message(format!("could not start a staging folder: {error}"))
        })?;
        let (target_dir, prefix, basename) =
            naming::expected_location(song, &config.placement, config.subdir.as_deref(), "");
        let request = acquire_request(config, &video_id, folder.path(), basename);
        let report = |percent: f64, message: &str| {
            progress.publish(
                ProgressEvent::new(job.song_id.clone(), job.song.clone(), STATUS_DOWNLOADING)
                    .with_progress(percent)
                    .with_message(message),
            );
        };
        let acquired = self
            .acquire
            .acquire(&request, Some(&report))
            .await
            .map_err(|error| DownloadError::Message(error.to_string()))?;

        // 5. Cover, tags and lyrics; the sidecar is addressed at the file's
        //    final location, like the Python `lyrics_sidecar=final_path`.
        let Some(final_name) = acquired.path.file_name().map(PathBuf::from) else {
            return Ok(JobOutcome::Failed {
                message: "the download produced no file".to_string(),
            });
        };
        let dest = target_dir.join(&final_name);
        let cover = self.cover_for(song, &acquired.path, config).await;
        let fields = tag_fields(song, cover);
        tags::embed_metadata(&acquired.path, &fields).map_err(|error| {
            DownloadError::Message(format!("could not tag the download: {error}"))
        })?;
        if let Some(album_artist) = naming::album_artist_for_tags(song).as_deref() {
            let _ = tags::write_album_artist_tags(
                &acquired.path,
                album_artist,
                song.compilation.unwrap_or(false),
            );
        }
        self.embed_lyrics(song, &acquired.path, &dest, config).await;

        // 6. The policy is checked once more before the file may publish, so an
        //    exclusion added while the download ran still stops it short of the
        //    library (Python's `cancel_check` on the progress tick).
        if let Some(attempt) = attempt.as_mut()
            && let Err(error) = attempt.check(false).await
        {
            return Ok(JobOutcome::Failed {
                message: policy_message(&error),
            });
        }

        // 7. Deliver the finished file into the library.
        options
            .staging
            .deliver(&acquired.path, &dest, options.library_root.as_deref())
            .map_err(|error| {
                DownloadError::Message(format!("could not file the download: {error}"))
            })?;
        drop(folder);

        Ok(JobOutcome::Completed {
            filename: format!("{prefix}{}", final_name.to_string_lossy()),
            provider: provider.to_string(),
            bytes: file_bytes(&dest),
        })
    }

    /// `(video id or SoundCloud URL, provider)`, or `None` when nothing
    /// qualifies (`find_match` never downloads the wrong song).
    async fn resolve(&self, value: &Value, _song: &Song) -> Option<(String, &'static str)> {
        if let Some(url) = soundcloud_track_url(value) {
            return Some((url, "soundcloud"));
        }
        let known = known_video_id(value);
        if let Some(video_id) = known {
            let provider = if is_youtube_source(value) {
                "youtube"
            } else {
                "youtube-music"
            };
            return Some((video_id, provider));
        }
        let target = SongTarget::from_song(value);
        let (video_id, matched) = find_match(
            &InnerTubeSearch::new(),
            Some(&YtDlpSearch::new()),
            &target,
            &HashSet::new(),
        )
        .await;
        let provider = if matched.is_some() {
            "youtube-music"
        } else {
            "youtube"
        };
        video_id.map(|video_id| (video_id, provider))
    }

    /// The cover worth embedding for `song`, or `None` when cover art is off
    /// or nothing beats what the file already carries.
    async fn cover_for(&self, song: &Song, path: &Path, config: &JobConfig) -> Option<Vec<u8>> {
        if !config.download_cover_art {
            return None;
        }
        let current = cover::current_cover(path);
        cover::best_cover(
            &self.client,
            song,
            current.as_ref(),
            COVER_PREFERENCE,
            config.cover_min_resolution,
        )
        .await
        .map(|candidate| candidate.data)
    }

    /// Fetch the lyrics and write them (and a `.lrc` sidecar) into the
    /// staging file, addressed at `dest`.
    async fn embed_lyrics(&self, song: &Song, path: &Path, dest: &Path, config: &JobConfig) {
        if config.lyrics_providers.is_empty() {
            return;
        }
        let found = lyrics::fetch(
            self.client.raw(),
            song,
            &config.lyrics_providers,
            config.lyrics_synced_only,
            None,
        )
        .await;
        let Some(found) = found else {
            return;
        };
        let sidecar = lyrics::lrc_path_for(dest, &config.lrc, None);
        if let Err(error) = lyrics::write_to_file(
            path,
            &found,
            &config.lrc,
            Some(&sidecar),
            config.lyrics_synced_only,
        ) {
            tracing::warn!(path = %path.display(), %error, "Could not write the lyrics");
        }
    }
}

impl JobRunner for DownloadRunner {
    fn run<'a>(
        &'a self,
        job: &'a DownloadJob,
        options: &'a QueueOptions,
        progress: &'a ProgressBus,
    ) -> JobFuture<'a> {
        Box::pin(self.run_job(job, options, progress))
    }
}

/// The `AcquireRequest` for one job: the matched video id (or SoundCloud URL),
/// the staging folder, the library basename and the conversion settings.
fn acquire_request(
    config: &JobConfig,
    video_id: &str,
    work_dir: &Path,
    basename: String,
) -> AcquireRequest {
    let request = AcquireRequest::new(video_id.to_string(), work_dir, basename)
        .with_format(config.audio_format.clone());
    if config.audio_bitrate.is_empty() {
        request
    } else {
        request.with_bitrate(config.audio_bitrate.clone())
    }
}

/// The [`tags::TagFields`] for a song, with the fetched cover attached.
fn tag_fields(song: &Song, cover: Option<Vec<u8>>) -> tags::TagFields {
    tags::TagFields::from_song(song, cover)
}

/// The video id the song already carries: an explicit `youtube_id`, or, for a
/// row resolved from a YouTube link, its `song_id`.
///
/// A track marked `_match_by_metadata` never trusts a carried id: it got one
/// only because an album listed the same video for several tracks and the
/// search could not give it a recording of its own (issue #662), so it must be
/// matched by name/artist like Python's `_resolve_source` does.
fn known_video_id(song: &Value) -> Option<String> {
    if song
        .get("_match_by_metadata")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    if let Some(video_id) = text(song.get("youtube_id")) {
        return Some(video_id);
    }
    if is_youtube_source(song) {
        return text(song.get("song_id"));
    }
    None
}

/// Whether the row says it came from a YouTube link (`source == "youtube"`).
fn is_youtube_source(song: &Value) -> bool {
    song.get("source").and_then(Value::as_str) == Some("youtube")
}

/// Why a song is refused, or `None` when it is short enough (an unknown or
/// `0` duration passes, and so does everything when the cap is `0`).
fn over_duration(song: &Song, limit: i64) -> Option<String> {
    if limit <= 0 || song.duration <= 0 || song.duration <= limit {
        return None;
    }
    let name = if song.name.is_empty() {
        "This track".to_string()
    } else {
        song.name.clone()
    };
    Some(format!(
        "\"{name}\" is {} long; tracks over {} are not downloaded",
        describe_duration(song.duration as f64),
        describe_duration(limit as f64)
    ))
}

/// `90` → `"2 minutes"`, `40` → `"40 seconds"`.
fn describe_duration(seconds: f64) -> String {
    if seconds >= 90.0 {
        format!("{:.0} minutes", seconds / 60.0)
    } else {
        format!("{:.0} seconds", seconds)
    }
}

/// A non-empty string value.
fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// An integer value, accepting the string form too.
fn int(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// The string entries of a JSON array.
fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| text(Some(item))).collect())
        .unwrap_or_default()
}

/// The size of a file, `0` when it cannot be read.
fn file_bytes(path: &Path) -> i64 {
    std::fs::metadata(path)
        .map(|meta| meta.len() as i64)
        .unwrap_or(0)
}

/// The policy's view of a song: the fields Python reads off its `song` dict
/// (`song_id`, `name`, `artists`/`artist`, `album_name`, `duration`).
fn policy_song(song: &Song) -> PolicySong {
    PolicySong {
        song_id: Some(song.song_id.clone()),
        name: Some(song.name.clone()),
        artist: Some(song.artist.clone()),
        artists: song.artists.clone(),
        album_name: Some(song.album_name.clone()),
        duration: Some(song.duration as f64),
        ..PolicySong::default()
    }
}

/// The message a policy refusal carries (Python's exception `str`), which the
/// monitor broadcasts as the failed job's reason.
fn policy_message(error: &PolicyError) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    use downtify_library::trash::{TrashRoot, TrashSelection, WorkerMode};

    use downtify_db::{DatabaseSettings, Db};
    use downtify_download::driver::{AcquireFuture, Acquired, Report};
    use serde_json::json;

    #[test]
    fn durations_are_described_like_the_python_helper() {
        assert_eq!(describe_duration(40.0), "40 seconds");
        assert_eq!(describe_duration(90.0), "2 minutes");
        assert_eq!(describe_duration(600.0), "10 minutes");
    }

    #[test]
    fn a_song_past_the_cap_is_refused() {
        let song = Song {
            name: "Long Song".to_string(),
            duration: 3600,
            ..Song::default()
        };
        assert_eq!(over_duration(&song, 0), None, "no limit");
        assert_eq!(over_duration(&song, 6000), None, "under the cap");
        assert_eq!(
            over_duration(&song, 600).as_deref(),
            Some("\"Long Song\" is 60 minutes long; tracks over 10 minutes are not downloaded")
        );
        // Unknown durations pass.
        let unknown = Song {
            name: "Unknown".to_string(),
            duration: 0,
            ..Song::default()
        };
        assert_eq!(over_duration(&unknown, 600), None);
    }

    #[test]
    fn the_settings_become_the_placement_and_the_conversion() {
        let dir = temp("config");
        let paths = paths_under(&dir);
        let settings = Settings::load(&dir);
        let config = JobConfig::from_settings(&settings, &paths, &Value::Null);
        assert_eq!(config.placement.audio_format, "mp3");
        assert_eq!(config.placement.output_template, "{artists} - {title}");
        assert_eq!(config.audio_format, "mp3");
        assert_eq!(config.audio_bitrate, "320");
        assert!(config.download_cover_art);
        assert!(config.overwrite_existing_files);
        assert_eq!(config.max_track_duration_seconds, 600);
        assert!(
            config.lyrics_providers.is_empty(),
            "no providers by default"
        );
        assert_eq!(config.subdir, None);
    }

    #[test]
    fn keeping_the_source_audio_switches_the_format() {
        let dir = temp("original");
        let paths = paths_under(&dir);
        let settings = Settings::load(&dir);
        settings.set("format", Value::from("opus"));
        settings.set("keep_youtube_original", Value::from(true));
        let config = JobConfig::from_settings(&settings, &paths, &json!({"subdir": "Mix"}));
        assert_eq!(config.audio_format, ORIGINAL_FORMAT);
        assert_eq!(config.placement.audio_format, "opus");
        assert_eq!(config.subdir.as_deref(), Some("Mix"));
    }

    #[test]
    fn a_known_video_id_is_used_as_it_is() {
        let youtube = json!({"source": "youtube", "song_id": "abcdefghijk"});
        assert_eq!(known_video_id(&youtube).as_deref(), Some("abcdefghijk"));
        assert!(is_youtube_source(&youtube));
        let explicit = json!({"source": "spotify", "youtube_id": "zzzzzzzzzzz"});
        assert_eq!(known_video_id(&explicit).as_deref(), Some("zzzzzzzzzzz"));
        assert!(!is_youtube_source(&explicit));
        assert_eq!(known_video_id(&json!({"source": "spotify"})), None);
    }

    #[test]
    fn a_match_by_metadata_song_never_trusts_a_carried_video_id() {
        // Issue #662: an album listed one video for several tracks; the extras
        // are stamped `_match_by_metadata` and must be searched by name, never
        // downloaded from the carried id.
        let youtube = json!({
            "source": "youtube",
            "song_id": "sharedvid11",
            "_match_by_metadata": true,
        });
        assert_eq!(known_video_id(&youtube), None);
        let explicit = json!({
            "source": "spotify",
            "youtube_id": "sharedvid11",
            "_match_by_metadata": true,
        });
        assert_eq!(known_video_id(&explicit), None);
    }

    #[tokio::test]
    async fn a_song_with_a_soundcloud_link_is_resolved_without_searching() {
        let dir = temp("soundcloud");
        let paths = paths_under(&dir);
        let settings = Settings::load(&dir);
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            Arc::new(UnusedAcquire),
            Arc::new(settings),
            paths,
        );
        let value = json!({
            "source": "soundcloud",
            "url": "https://soundcloud.com/artist/track",
            "song_id": "1",
        });
        let song = Song::default();
        let resolved = runner.resolve(&value, &song).await;
        assert_eq!(
            resolved,
            Some((
                "https://soundcloud.com/artist/track".to_string(),
                "soundcloud"
            ))
        );
    }

    #[tokio::test]
    async fn an_existing_file_is_skipped_when_overwriting_is_off() {
        let dir = temp("skip");
        let paths = paths_under(&dir);
        let settings = Settings::load(&dir);
        settings.set("overwrite_existing_files", Value::from(false));
        let download_dir = paths.download_dir.clone();
        let song = Song {
            name: "Fix You".to_string(),
            artist: "Coldplay".to_string(),
            artists: vec!["Coldplay".to_string()],
            album_name: "X&Y".to_string(),
            ..Song::default()
        };
        let song_value = serde_json::to_value(&song).unwrap();
        // Lay down the file the existing-name lookup should find.
        let config = JobConfig::from_settings(&settings, &paths, &Value::Null);
        let (target_dir, _, basename) =
            naming::expected_location(&song, &config.placement, None, "");
        std::fs::create_dir_all(&target_dir).unwrap();
        let path = target_dir.join(format!("{basename}.mp3"));
        std::fs::write(&path, b"audio").unwrap();

        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            Arc::new(UnusedAcquire),
            Arc::new(settings),
            paths.clone(),
        );
        let job = DownloadJob::new("fix-you", song_value);
        let options = QueueOptions {
            library_root: Some(download_dir),
            staging: downtify_download::staging::Staging::new(paths.ytdlp_dir.clone()),
            after_resume: 0.0,
        };
        let outcome = runner
            .run_job(&job, &options, &ProgressBus::new())
            .await
            .unwrap();
        match outcome {
            JobOutcome::Skipped {
                filename, bytes, ..
            } => {
                assert_eq!(filename, "Coldplay - Fix You.mp3");
                assert_eq!(bytes, 5);
            }
            other => panic!("expected a skip, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_excluded_song_is_refused_before_the_transport() {
        // Mirror of `test_download_policy_integration_unittest.py::
        // test_manual_block_prevents_source_fetch_and_is_reversible`: a manual
        // exclusion stops the job before it touches the source, and turning it
        // back on lets the wrapper begin an attempt again.
        let dir = temp("policy-blocked");
        let paths = paths_under(&dir);
        let settings = Arc::new(Settings::load(&dir));
        let policy = policy_under(&dir).await;
        let song = policy_track();
        let summary = policy.suppress(&policy_song(&song), 1).await.unwrap();

        let acquire = Arc::new(CountingAcquire::default());
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            acquire.clone(),
            settings,
            paths.clone(),
        )
        .with_policy(policy.clone());

        let job = DownloadJob::new("song", serde_json::to_value(&song).unwrap());
        let outcome = runner
            .run_job(&job, &queue_options(&paths), &ProgressBus::new())
            .await
            .unwrap();
        match outcome {
            JobOutcome::Failed { message } => assert_eq!(message, "download_excluded"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            acquire.calls.load(Ordering::Relaxed),
            0,
            "the transport was never reached"
        );

        // Reversible: resuming lets an attempt begin for the same song again.
        policy.resume(&summary.id).await.unwrap();
        let attempt = runner
            .begin_attempt(&policy_song(&song))
            .await
            .unwrap()
            .expect("an attempt after the exclusion was lifted");
        attempt.finish(false).await.unwrap();
    }

    #[tokio::test]
    async fn a_trashed_song_is_an_exclusion_not_a_failed_attempt() {
        // Mirror of `test_trash_embedded.py::
        // test_trashed_song_is_an_exclusion_not_a_failed_attempt`: a song sent
        // to the music trash is refused as an exclusion (`library_trash_excluded`)
        // before the transport is reached, and allowing it again lifts the gate.
        let dir = temp("trash-gate");
        let paths = paths_under(&dir);
        let settings = Arc::new(Settings::load(&dir));
        // The trash resolves its root, so mirror that (`/var` -> `/private/var`).
        std::fs::create_dir_all(&paths.download_dir).unwrap();
        let root = std::fs::canonicalize(&paths.download_dir).unwrap();
        std::fs::write(root.join("track.flac"), b"original audio").unwrap();
        let trash = trash_under(&dir, &root).await;

        let song = policy_track();
        let value = serde_json::to_value(&song).unwrap();
        let preview = trash
            .preview(1, &[trash_selection("track.flac", &value)])
            .await
            .unwrap();
        let ids = trash.confirm(1, &preview.confirmation).await.unwrap();
        assert!(trash.blocked(&value).await.unwrap());

        let acquire = Arc::new(CountingAcquire::default());
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            acquire.clone(),
            settings,
            paths.clone(),
        )
        .with_trash(Some(Arc::new(trash.clone())));

        let job = DownloadJob::new("song", value.clone());
        let outcome = runner
            .run_job(&job, &queue_options(&paths), &ProgressBus::new())
            .await
            .unwrap();
        match outcome {
            JobOutcome::Failed { message } => assert_eq!(message, "library_trash_excluded"),
            other => panic!("expected an exclusion, got {other:?}"),
        }
        assert_eq!(
            acquire.calls.load(Ordering::Relaxed),
            0,
            "the transport was never reached"
        );

        // Run the worker once so the file actually moves (`trashed`), then allow
        // it again: the exclusion lifts.
        let done = trash.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        trash.allow_download(&ids).await.unwrap();
        assert!(!trash.blocked(&value).await.unwrap());
    }

    #[tokio::test]
    async fn an_unnamable_song_falls_through_the_policy() {
        // Python's `begin` raises `identity_uncertain`, and `download` falls
        // through to a plain download. The runner must do the same rather than
        // refuse a song it simply cannot name.
        let dir = temp("policy-uncertain");
        let paths = paths_under(&dir);
        let settings = Arc::new(Settings::load(&dir));
        let policy = policy_under(&dir).await;
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            Arc::new(UnusedAcquire),
            settings,
            paths,
        )
        .with_policy(policy);
        let begun = runner.begin_attempt(&PolicySong::default()).await.unwrap();
        assert!(begun.is_none(), "an unnamed song downloads unrestricted");
    }

    #[test]
    fn the_retry_budget_is_the_clamped_setting_in_seconds() {
        // Python's `download_policy_limit` reads
        // `download_retry_budget_minutes`, clamps it to `0..=1440` and the
        // runner multiplies by 60.
        let dir = temp("policy-budget");
        let paths = paths_under(&dir);
        let settings = Arc::new(Settings::load(&dir));
        settings.set("download_retry_budget_minutes", Value::from(60));
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            Arc::new(UnusedAcquire),
            settings.clone(),
            paths,
        );
        assert_eq!(runner.retry_budget_seconds(), 3600, "60 minutes");
        // A negative value clamps to no budget; an oversized one to a day.
        settings.set("download_retry_budget_minutes", Value::from(-5));
        assert_eq!(runner.retry_budget_seconds(), 0);
        settings.set("download_retry_budget_minutes", Value::from(5000));
        assert_eq!(runner.retry_budget_seconds(), 1440 * 60);
    }

    /// A partial `Path` tree pointing every volume at `dir`.
    fn paths_under(dir: &Path) -> Paths {
        Paths {
            download_dir: dir.join("downloads"),
            database_dir: dir.join("data"),
            ytdlp_dir: dir.join("data").join("ytdlp"),
            web_gui_location: dir.join("web"),
        }
    }

    /// The queue options the runner is driven with in these tests.
    fn queue_options(paths: &Paths) -> QueueOptions {
        QueueOptions {
            library_root: Some(paths.download_dir.clone()),
            staging: downtify_download::staging::Staging::new(paths.ytdlp_dir.clone()),
            after_resume: 0.0,
        }
    }

    /// A policy over its own scratch monitor database.
    async fn policy_under(dir: &Path) -> DownloadPolicy {
        let db = Db::new(DatabaseSettings::resolve(dir.join("monitor"), |_| None).unwrap());
        let policy = DownloadPolicy::new(db);
        policy.ensure_schema().await.unwrap();
        policy
    }

    /// The song the Python integration test starts from, field for field.
    fn policy_track() -> Song {
        Song {
            song_id: "track-123".to_string(),
            name: "Song".to_string(),
            artist: "Artist".to_string(),
            artists: vec!["Artist".to_string()],
            album_name: "Album".to_string(),
            duration: 120,
            ..Song::default()
        }
    }

    /// A trash store over *root*, with its journal in its own scratch database.
    async fn trash_under(dir: &Path, root: &Path) -> LibraryTrash {
        let db = Db::new(DatabaseSettings::resolve(dir.join("trash"), |_| None).unwrap());
        let mut roots = std::collections::HashMap::new();
        roots.insert("music".to_string(), TrashRoot::new(root));
        let store = LibraryTrash::new(db, roots, WorkerMode::Embedded);
        store.ensure_schema().await.unwrap();
        store
    }

    /// A trash selection whose metadata is the song being trashed.
    fn trash_selection(stored: &str, metadata: &Value) -> TrashSelection {
        TrashSelection {
            stored: stored.to_string(),
            root_key: "music".to_string(),
            relative: stored.to_string(),
            track_id: String::new(),
            metadata: metadata.clone(),
            extra_sidecars: Vec::new(),
        }
    }

    /// An acquisition transport that counts its calls and produces nothing.
    #[derive(Default)]
    struct CountingAcquire {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Acquire for CountingAcquire {
        fn acquire<'a>(
            &'a self,
            _request: &'a AcquireRequest,
            _report: Option<Report<'a>>,
        ) -> AcquireFuture<'a> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                Ok(Acquired {
                    path: PathBuf::new(),
                })
            })
        }
    }

    /// A fresh, uniquely named scratch directory.
    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-downloader-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An acquisition transport that must never be called.
    struct UnusedAcquire;

    impl Acquire for UnusedAcquire {
        fn acquire<'a>(
            &'a self,
            _request: &'a AcquireRequest,
            _report: Option<Report<'a>>,
        ) -> AcquireFuture<'a> {
            Box::pin(async {
                Ok(Acquired {
                    path: PathBuf::new(),
                })
            })
        }
    }

    /// A compilation-marks store over its own scratch database.
    async fn marks_under(dir: &Path) -> CompilationMarks {
        let db = Db::new(DatabaseSettings::resolve(dir.join("marks"), |_| None).unwrap());
        let marks = CompilationMarks::new(db);
        marks.ensure_schema().await.unwrap();
        marks
    }

    #[tokio::test]
    async fn an_album_mark_is_applied_to_the_song() {
        // Mirror of `test_compilation.py::
        // test_downloader_applies_the_album_override`: a song of an album an
        // admin marked gets the album artist and compilation flag the mark
        // remembers, from the store, before its path and tags are worked out.
        let dir = temp("album-override");
        let paths = paths_under(&dir);
        let settings = Arc::new(Settings::load(&dir));
        let marks = marks_under(&dir).await;
        marks
            .set(
                "Novelist",
                "Southpaw",
                true,
                downtify_core::naming::VARIOUS_ARTISTS,
            )
            .await
            .unwrap();
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            Arc::new(UnusedAcquire),
            settings,
            paths,
        )
        .with_compilation_marks(marks);

        let mut song = Song {
            name: "Track".to_string(),
            artist: "Novelist".to_string(),
            artists: vec!["Novelist".to_string()],
            album_name: "Southpaw".to_string(),
            album_artist: Some("Novelist".to_string()),
            ..Song::default()
        };
        runner.apply_album_override(&mut song).await;
        assert_eq!(
            song.album_artist.as_deref(),
            Some(downtify_core::naming::VARIOUS_ARTISTS)
        );
        assert_eq!(song.compilation, Some(true));

        // A song of an album with no mark keeps its source's values.
        let mut other = Song {
            name: "Other".to_string(),
            artist: "Novelist".to_string(),
            artists: vec!["Novelist".to_string()],
            album_name: "Elsewhere".to_string(),
            album_artist: Some("Novelist".to_string()),
            ..Song::default()
        };
        runner.apply_album_override(&mut other).await;
        assert_eq!(other.album_artist.as_deref(), Some("Novelist"));
        assert_eq!(other.compilation, None);
    }

    #[tokio::test]
    async fn a_runner_without_marks_leaves_the_song_alone() {
        // Python's `album_override` hook being unset (`None`): the song is
        // returned exactly as it came.
        let dir = temp("album-override-off");
        let paths = paths_under(&dir);
        let settings = Arc::new(Settings::load(&dir));
        let runner = DownloadRunner::new(
            Arc::new(HttpClient::new()),
            Arc::new(UnusedAcquire),
            settings,
            paths,
        );
        let mut song = Song {
            name: "Track".to_string(),
            album_name: "Southpaw".to_string(),
            album_artist: Some("Novelist".to_string()),
            ..Song::default()
        };
        runner.apply_album_override(&mut song).await;
        assert_eq!(song.album_artist.as_deref(), Some("Novelist"));
        assert_eq!(song.compilation, None);
    }
}
