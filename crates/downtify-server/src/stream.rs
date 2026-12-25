//! Online-audio caching with seeking (`API-11`, `RULE-22`).
//!
//! Ports `downtify/player/stream.py`: a track the library does not have yet
//! still plays in full in the built-in player, without a library download. The
//! frontend resolves it to a YouTube video id and plays `GET /api/stream/file`,
//! which downloads the audio **once** (through `yt-dlp`, the same anti-bot
//! posture a real download uses) into `<data>/stream_cache` and serves the
//! finished file with `Range` support, so seeking works.
//!
//! Two endpoints share the module: `GET /api/stream` hands out a fresh
//! direct-audio URL for third-party clients, `GET /api/stream/file` serves the
//! cached file to the web player, and `POST /api/stream/prefetch` warms the
//! next track up in the background. A second cache of the same kind holds music
//! video previews.
//!
//! The cache is bounded by size (least-recently-used files first) and keyed by
//! the video id, so the second play of a track never touches YouTube. Every
//! failure surfaces as a [`StreamError`] the routes map to `400`/`503`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use lofty::file::AudioFile;
use tokio::process::Command;
use tokio::sync::{Mutex, OnceCell, Semaphore};

/// A YouTube video id is exactly eleven `[A-Za-z0-9_-]` characters; anything
/// else is rejected without touching the network (`stream.py:50`).
const VIDEO_ID_LEN: usize = 11;

/// What a stream download fetches: the audio only.
pub const AUDIO_FORMAT: &str = "bestaudio[ext=m4a]/bestaudio/best";

/// What a music video preview fetches: one small file holding picture and
/// sound already (`PREVIEW_VIDEO_FORMAT`).
pub const PREVIEW_VIDEO_FORMAT: &str = "18/b[height<=480][ext=mp4]/b[height<=480]/w[ext=mp4]/w";

/// Default cap of the on-disk stream cache (`DEFAULT_STREAM_CACHE_MB`).
pub const DEFAULT_STREAM_CACHE_MB: u64 = 1024;
/// Default cap of the music video preview cache (`DEFAULT_VIDEO_PREVIEW_CACHE_MB`).
pub const DEFAULT_VIDEO_PREVIEW_CACHE_MB: u64 = 512;
/// How many stream downloads may run at once (`DEFAULT_STREAM_CONCURRENCY`).
pub const DEFAULT_STREAM_CONCURRENCY: usize = 2;

/// Longest a track may run and still be streamed (`MAX_TRACK_DURATION_SECONDS`).
pub const MAX_TRACK_DURATION_SECONDS: u64 = 600;

/// yt-dlp's socket timeout in seconds (`_TIMEOUT`).
const SOCKET_TIMEOUT: u64 = 30;

/// The player clients Downtify asks (`ytdlp/runtime.py: DEFAULT_PLAYER_CLIENTS`).
const DEFAULT_PLAYER_CLIENTS: [&str; 8] = [
    "tv_samsung",
    "visionos",
    "ios",
    "android",
    "web_embedded",
    "mweb",
    "web",
    "tv",
];

/// Detail for the `400` when a stream is refused for length (`STREAM_TOO_LONG_DETAIL`).
pub const STREAM_TOO_LONG_DETAIL: &str =
    "This track runs over 10 minutes; tracks over 10 minutes are not streamed";

/// The extension → media type a cached stream file is served with
/// (`_MEDIA_TYPES`). Distinct from a generic mime guess: `webm` is audio here.
fn media_type_for_extension(ext: &str, video: bool) -> &'static str {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    if video {
        match ext.as_str() {
            "mp4" => return "video/mp4",
            "webm" => return "video/webm",
            "mkv" => return "video/x-matroska",
            "3gp" => return "video/3gpp",
            _ => {}
        }
    }
    match ext.as_str() {
        "m4a" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "mp3" => "audio/mpeg",
        "webm" => "audio/webm",
        "opus" | "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// The `Content-Type` a cached stream file is served with (`media_type_for`).
pub fn media_type_for(path: &Path, video: bool) -> &'static str {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    media_type_for_extension(ext, video)
}

/// Every way a stream request can fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    /// The id is not a YouTube video id → `400`.
    BadId(String),
    /// The track is longer than the configured bound → `400`.
    TooLong(String),
    /// YouTube could not provide the audio → `503`.
    Unavailable(String),
}

impl StreamError {
    /// The `detail` the route answers with.
    pub fn detail(&self) -> &str {
        match self {
            StreamError::BadId(message)
            | StreamError::TooLong(message)
            | StreamError::Unavailable(message) => message,
        }
    }

    /// The HTTP status this error maps to.
    pub fn status(&self) -> u16 {
        match self {
            StreamError::BadId(_) | StreamError::TooLong(_) => 400,
            StreamError::Unavailable(_) => 503,
        }
    }
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.detail())
    }
}

/// `clean_video_id`: the id when it is shaped like a YouTube video id.
pub fn clean_video_id(value: &str) -> Result<String, StreamError> {
    let candidate = value.trim();
    let ok = candidate.len() == VIDEO_ID_LEN
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(candidate.to_string())
    } else {
        let shown: String = candidate.chars().take(32).collect();
        Err(StreamError::BadId(format!(
            "Not a YouTube video id: {shown:?}"
        )))
    }
}

/// `too_long_detail`: the refusal for the configured bound.
pub fn too_long_detail(max_seconds: u64) -> String {
    if max_seconds == MAX_TRACK_DURATION_SECONDS {
        return STREAM_TOO_LONG_DETAIL.to_string();
    }
    let bound = describe_duration(max_seconds);
    format!("This track runs over {bound}; tracks over {bound} are not streamed")
}

/// A human duration ("10 minutes", "1 hour") for the refusal message.
fn describe_duration(seconds: u64) -> String {
    if seconds.is_multiple_of(3600) && seconds >= 3600 {
        let hours = seconds / 3600;
        return format!("{hours} hour{}", plural(hours));
    }
    if seconds.is_multiple_of(60) {
        let minutes = seconds / 60;
        return format!("{minutes} minute{}", plural(minutes));
    }
    format!("{seconds} second{}", plural(seconds))
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The audio length of a file in seconds, `0` when unknown (`_probed_seconds`).
///
/// Read off the downloaded file itself (no extra YouTube request). Fail-open:
/// an unreadable file is served rather than breaking playback.
fn probed_seconds(path: &Path) -> f64 {
    match lofty::read_from_path(path) {
        Ok(tagged) => tagged.properties().duration().as_secs_f64(),
        Err(_) => 0.0,
    }
}

/// One in-flight download, shared by every caller that wants the same track.
type StreamJob = Arc<OnceCell<Result<PathBuf, StreamError>>>;

/// A bounded, LRU on-disk cache of streamed audio (`StreamCache`).
pub struct StreamCache {
    dir: PathBuf,
    max_bytes: u64,
    format: String,
    merge_format: String,
    binary: PathBuf,
    video: bool,
    semaphore: Semaphore,
    jobs: Mutex<HashMap<String, StreamJob>>,
    running: std::sync::atomic::AtomicU64,
}

impl StreamCache {
    /// A cache under `cache_dir` with the given cap and concurrency.
    pub fn new(cache_dir: PathBuf, max_bytes: u64, max_concurrent: usize) -> Self {
        StreamCache {
            dir: cache_dir,
            max_bytes,
            format: AUDIO_FORMAT.to_string(),
            merge_format: String::new(),
            binary: PathBuf::from("yt-dlp"),
            video: false,
            semaphore: Semaphore::new(max_concurrent.max(1)),
            jobs: Mutex::new(HashMap::new()),
            running: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The music video preview cache: one small, already-muxed MP4, one
    /// download at a time.
    pub fn video_preview(cache_dir: PathBuf, max_bytes: u64) -> Self {
        StreamCache {
            format: PREVIEW_VIDEO_FORMAT.to_string(),
            merge_format: "mp4".to_string(),
            video: true,
            ..Self::new(cache_dir, max_bytes, 1)
        }
    }

    /// Point at a specific `yt-dlp` executable (tests).
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// The cache directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many downloads are running right now.
    pub fn running(&self) -> u64 {
        self.running.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The finished cached file for `video_id`, if one is stored
    /// (`cached_path`). Touches the access time so LRU pruning sees the use.
    pub fn cached_path(&self, video_id: &str) -> Option<PathBuf> {
        let vid = clean_video_id(video_id).ok()?;
        let entries = std::fs::read_dir(&self.dir).ok()?;
        let mut found: Option<PathBuf> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            // Only the finished file: never a `.part`, nor the picture or sound
            // of a merge still under way (`<id>.f134.mp4`).
            if path.file_stem().and_then(|s| s.to_str()) != Some(vid.as_str()) || !path.is_file() {
                continue;
            }
            let Ok(stat) = entry.metadata() else {
                continue;
            };
            if stat.len() == 0 {
                continue;
            }
            touch_atime(&path);
            found = Some(path);
        }
        found
    }

    /// The finished cached file for `video_id`, enforcing the cap
    /// (`streamable_path`). A cached file past the bound is deleted and
    /// `TooLong` is returned instead of being served.
    pub fn streamable_path(
        &self,
        video_id: &str,
        max_seconds: Option<u64>,
    ) -> Result<Option<PathBuf>, StreamError> {
        let limit = max_seconds.unwrap_or(MAX_TRACK_DURATION_SECONDS);
        let Some(path) = self.cached_path(video_id) else {
            return Ok(None);
        };
        if limit > 0 && probed_seconds(&path) > limit as f64 {
            let _ = std::fs::remove_file(&path);
            tracing::warn!("stream cache refused an overlong file for videoId={video_id}");
            return Err(StreamError::TooLong(too_long_detail(limit)));
        }
        Ok(Some(path))
    }

    /// The audio's media type for serving, honouring the preview mode.
    pub fn media_type(&self, path: &Path) -> &'static str {
        media_type_for(path, self.video)
    }

    /// The cached audio file for `video_id`, downloading it first
    /// (`StreamCache.get`). Concurrent callers share one download.
    pub async fn get(
        &self,
        video_id: &str,
        cookies_file: &str,
        max_seconds: Option<u64>,
    ) -> Result<PathBuf, StreamError> {
        let vid = clean_video_id(video_id)?;
        if let Some(path) = self.streamable_path(&vid, max_seconds)? {
            return Ok(path);
        }

        let cell = {
            let mut jobs = self.jobs.lock().await;
            jobs.entry(vid.clone())
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        };
        let result = cell
            .get_or_init(|| async { self.run(&vid, cookies_file, max_seconds).await })
            .await
            .clone();

        // Drop the finished job so a later play checks the cache afresh.
        let mut jobs = self.jobs.lock().await;
        if let Some(existing) = jobs.get(&vid)
            && Arc::ptr_eq(existing, &cell)
        {
            jobs.remove(&vid);
        }
        result
    }

    /// One cache download, bounded by the concurrency semaphore and re-checking
    /// the cache once it has a slot (`_run`).
    async fn run(
        &self,
        video_id: &str,
        cookies_file: &str,
        max_seconds: Option<u64>,
    ) -> Result<PathBuf, StreamError> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| StreamError::Unavailable("Streaming is shutting down".into()))?;
        if let Some(path) = self.streamable_path(video_id, max_seconds)? {
            return Ok(path);
        }
        if let Err(err) = std::fs::create_dir_all(&self.dir) {
            return Err(StreamError::Unavailable(format!(
                "Could not create the stream cache: {err}"
            )));
        }
        self.running
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fetched = self.fetch(video_id, cookies_file).await;
        self.running
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        fetched?;

        match self.streamable_path(video_id, max_seconds)? {
            Some(path) => {
                self.prune();
                Ok(path)
            }
            None => Err(StreamError::Unavailable(
                "YouTube gave nothing to stream for this track".into(),
            )),
        }
    }

    /// Download the audio into the cache dir (`_fetch`).
    async fn fetch(&self, video_id: &str, cookies_file: &str) -> Result<(), StreamError> {
        let template = self.dir.join(format!("{video_id}.%(ext)s"));
        let url = format!("https://www.youtube.com/watch?v={video_id}");
        let args = ytdlp_args(
            &self.binary,
            &self.format,
            &self.merge_format,
            &template,
            cookies_file,
            &url,
        );
        let output = Command::new(&self.binary)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|err| StreamError::Unavailable(format!("YouTube did not answer: {err}")))?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            if is_age_restricted(message.as_ref()) {
                return Err(StreamError::Unavailable(
                    "This track is age-restricted on YouTube: upload a YouTube \
                     cookies.txt in Settings > YouTube cookies to stream it."
                        .into(),
                ));
            }
            return Err(StreamError::Unavailable(format!(
                "YouTube did not answer: exit {}",
                output.status.code().unwrap_or(-1)
            )));
        }
        tracing::info!("Stream cached for videoId={video_id}");
        Ok(())
    }

    /// Delete the least-recently-used copies until the cache is under its size
    /// limit (`prune`). Returns how many were deleted.
    pub fn prune(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut stats: Vec<(u128, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|e| e.to_str()) == Some("part") {
                continue;
            }
            let Ok(stat) = entry.metadata() else {
                continue;
            };
            if stat.len() == 0 {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            stats.push((atime_ns(&stat), stat.len(), path));
        }
        let mut total: u64 = stats.iter().map(|(_, size, _)| *size).sum();
        stats.sort_by_key(|(atime, _, _)| *atime);
        let mut removed = 0;
        for (_, size, path) in stats {
            if total <= self.max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= size;
                removed += 1;
            }
        }
        removed
    }
}

/// The `yt-dlp` argument list for one stream download (`_ydl_options` +
/// `_fetch`). The same anti-bot posture as a real download: the TV/mobile
/// player clients, the EJS challenge solver, a socket timeout, the cookies.
fn ytdlp_args(
    _binary: &Path,
    format: &str,
    merge_format: &str,
    template: &Path,
    cookies_file: &str,
    url: &str,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "--no-warnings".into(),
        "--no-playlist".into(),
        "--no-check-certificate".into(),
        "--format".into(),
        format.into(),
    ];
    if !merge_format.is_empty() {
        args.push("--merge-output-format".into());
        args.push(merge_format.into());
    }
    args.push("--output".into());
    args.push(template.as_os_str().to_os_string());
    args.push("--retries".into());
    args.push("10".into());
    args.push("--extractor-retries".into());
    args.push("3".into());
    args.push("--socket-timeout".into());
    args.push(SOCKET_TIMEOUT.to_string().into());
    args.push("--remote-components".into());
    args.push("ejs:github".into());
    args.push("--extractor-args".into());
    args.push(format!("youtube:player_client={}", DEFAULT_PLAYER_CLIENTS.join(",")).into());
    if force_ipv4() {
        args.push("--source-address".into());
        args.push("0.0.0.0".into());
    }
    let resolved = cookies_file.trim();
    if !resolved.is_empty() {
        args.push("--cookies".into());
        args.push(resolved.into());
    }
    if let Some(spec) = cookies_from_browser() {
        args.push("--cookies-from-browser".into());
        args.push(spec.into());
    }
    args.push(url.into());
    args
}

/// The direct-audio URL of a YouTube video (`stream_url_for_video`).
///
/// Returns `(url, ext)`; the URL is short-lived and bound to this server's
/// network, so it is fetched on demand and never cached or persisted.
pub async fn stream_url_for_video(
    video_id: &str,
    cookies_file: &str,
) -> Result<(String, String), StreamError> {
    let vid = clean_video_id(video_id)?;
    let url = format!("https://www.youtube.com/watch?v={vid}");
    let mut args: Vec<std::ffi::OsString> = [
        "--no-warnings",
        "--no-playlist",
        "--no-check-certificate",
        "--dump-single-json",
        "--skip-download",
        "--format",
        AUDIO_FORMAT,
        "--socket-timeout",
    ]
    .iter()
    .map(std::ffi::OsString::from)
    .collect();
    args.push(std::ffi::OsString::from(SOCKET_TIMEOUT.to_string()));
    args.push("--remote-components".into());
    args.push("ejs:github".into());
    args.push("--extractor-args".into());
    args.push(format!("youtube:player_client={}", DEFAULT_PLAYER_CLIENTS.join(",")).into());
    let resolved = cookies_file.trim();
    if !resolved.is_empty() {
        args.push("--cookies".into());
        args.push(resolved.into());
    }
    args.push(url.into());

    let output = Command::new("yt-dlp")
        .args(&args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|err| StreamError::Unavailable(format!("YouTube did not answer: {err}")))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        if is_age_restricted(message.as_ref()) {
            return Err(StreamError::Unavailable(
                "This track is age-restricted on YouTube: upload a YouTube \
                 cookies.txt in Settings > YouTube cookies to stream it."
                    .into(),
            ));
        }
        return Err(StreamError::Unavailable(format!(
            "YouTube did not answer: exit {}",
            output.status.code().unwrap_or(-1)
        )));
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        StreamError::Unavailable("YouTube answered with an unreadable reply".into())
    })?;
    let direct = info
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            StreamError::Unavailable("YouTube answered with an unreadable reply".into())
        })?;
    let ext = info.get("ext").and_then(|v| v.as_str()).unwrap_or_default();
    tracing::info!("Stream URL resolved for videoId={vid} ext={ext:?}");
    Ok((direct.to_string(), ext.to_string()))
}

/// Whether a yt-dlp failure is YouTube's age gate (`is_age_restricted_error`).
fn is_age_restricted(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("sign in to confirm your age")
        || lowered.contains("age-restricted")
        || lowered.contains("age restricted")
}

fn force_ipv4() -> bool {
    matches!(
        std::env::var("DOWNTIFY_FORCE_IPV4")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

/// `DOWNTIFY_COOKIES_FROM_BROWSER` (`browser` or `browser:profile`).
fn cookies_from_browser() -> Option<String> {
    let raw = std::env::var("DOWNTIFY_COOKIES_FROM_BROWSER").unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// The cookies.txt streaming should use (`resolve_cookies_file`): the UI upload
/// wins, the environment next.
pub fn resolve_cookies_file() -> String {
    downtify_sources::cookies::active_cookies_file()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn touch_atime(path: &Path) {
    // Track cache use without changing the HTTP file validator: poke the access
    // time, keep the modification time.
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let Ok(modified) = metadata.modified() else {
        return;
    };
    let _ = filetime_touch(path, SystemTime::now(), modified);
}

/// Set the access time of `path` to `atime`, keeping its modification time
/// (best effort). A failure is ignored.
fn filetime_touch(path: &Path, atime: SystemTime, mtime: SystemTime) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.set_times(
        std::fs::FileTimes::new()
            .set_accessed(atime)
            .set_modified(mtime),
    )
}

fn atime_ns(metadata: &std::fs::Metadata) -> u128 {
    metadata
        .accessed()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// A [`StreamCache`] under `<data_dir>/stream_cache` with the environment's
/// limits (`stream_cache_from_env`).
pub fn stream_cache_from_env(data_dir: &Path) -> StreamCache {
    StreamCache::new(
        data_dir.join("stream_cache"),
        env_int("DOWNTIFY_STREAM_CACHE_MB", DEFAULT_STREAM_CACHE_MB) * 1024 * 1024,
        env_int(
            "DOWNTIFY_STREAM_CONCURRENCY",
            DEFAULT_STREAM_CONCURRENCY as u64,
        ) as usize,
    )
}

/// The music video preview cache under `<data_dir>/video_preview_cache`
/// (`video_preview_cache_from_env`).
pub fn video_preview_cache_from_env(data_dir: &Path) -> StreamCache {
    StreamCache::video_preview(
        data_dir.join("video_preview_cache"),
        env_int(
            "DOWNTIFY_VIDEO_PREVIEW_CACHE_MB",
            DEFAULT_VIDEO_PREVIEW_CACHE_MB,
        ) * 1024
            * 1024,
    )
}

fn env_int(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_ids_are_validated() {
        assert_eq!(clean_video_id(" dQw4w9WgXcQ ").unwrap(), "dQw4w9WgXcQ");
        assert!(matches!(
            clean_video_id("short"),
            Err(StreamError::BadId(_))
        ));
        assert!(matches!(
            clean_video_id("dQw4w9WgXc!"),
            Err(StreamError::BadId(_))
        ));
    }

    #[test]
    fn media_types_follow_the_documented_map() {
        assert_eq!(media_type_for(Path::new("a.m4a"), false), "audio/mp4");
        assert_eq!(media_type_for(Path::new("a.webm"), false), "audio/webm");
        assert_eq!(media_type_for(Path::new("a.webm"), true), "video/webm");
        assert_eq!(
            media_type_for(Path::new("a.xyz"), false),
            "application/octet-stream"
        );
    }

    #[test]
    fn duration_refusals_are_described() {
        assert_eq!(too_long_detail(600), STREAM_TOO_LONG_DETAIL);
        assert!(too_long_detail(120).contains("2 minutes"));
    }

    #[test]
    fn pruning_keeps_the_cache_under_its_limit() {
        let dir = std::env::temp_dir().join(format!("downtify-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.m4a"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.join("b.m4a"), vec![0u8; 100]).unwrap();
        let cache = StreamCache::new(dir.clone(), 150, 2);
        let removed = cache.prune();
        assert_eq!(removed, 1);
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
