//! On-the-fly transcoding for size-limited clients (`CAP-07`, `FAIL-321`).
//!
//! Ports `downtify/player/transcode.py`: a phone on mobile data asks for a
//! smaller copy of a track (e.g. Opus at 160 kbps) instead of the original
//! FLAC. Downtify transcodes to a **cached file** and serves that file, rather
//! than streaming ffmpeg's output: the request waits for ffmpeg (a few seconds
//! for a song — ffmpeg runs 50–100× faster than real time), and from then on it
//! is an ordinary file with an exact `Content-Length`, full `Range` support,
//! and an instant second play.
//!
//! The cache lives in `<data>/transcode_cache`, is bounded by size
//! (least-recently-used first) and keyed by the source file's path, size and
//! modification time plus the format and bitrate, so a re-tagged or replaced
//! file is never served stale. At most [`DEFAULT_MAX_CONCURRENT`] ffmpeg
//! processes run at once and two requests for the same copy share one run.
//!
//! A track is never transcoded when the original already fits what was asked
//! for — a lossy file at or below the requested bitrate is served as is
//! ([`serve_original`]), the same rule the downloader follows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::sync::{Mutex, OnceCell, Semaphore};

/// Bitrates (kbps) a client may ask for (`BITRATES`).
pub const BITRATES: [u64; 6] = [96, 128, 160, 192, 256, 320];
/// ffmpeg processes allowed at once, by default (`DEFAULT_MAX_CONCURRENT`).
pub const DEFAULT_MAX_CONCURRENT: usize = 2;
/// Size the cache is kept under, by default (`DEFAULT_CACHE_BYTES`).
pub const DEFAULT_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Longest a single transcode may take (`TRANSCODE_TIMEOUT`).
pub const TRANSCODE_TIMEOUT: Duration = Duration::from_secs(300);

/// Codecs that are already lossy: served as is when small enough (`_LOSSY`).
const LOSSY: [&str; 4] = ["mp3", "aac", "opus", "vorbis"];

/// One target codec (`Format`).
#[derive(Debug, Clone, Copy)]
pub struct Format {
    /// The client-facing name (`opus`, `aac`, `mp3`).
    pub name: &'static str,
    /// The codec this produces.
    pub codec: &'static str,
    /// The cached file's extension.
    pub extension: &'static str,
    /// The media type the copy is served with.
    pub media_type: &'static str,
    /// The ffmpeg codec/container arguments.
    pub args: &'static [&'static str],
}

/// Look up a target format by name (`FORMATS`).
pub fn format(name: &str) -> Option<Format> {
    Some(match name {
        "opus" => Format {
            name: "opus",
            codec: "opus",
            extension: ".opus",
            media_type: "audio/ogg",
            args: &["-c:a", "libopus", "-vbr", "on", "-f", "ogg"],
        },
        "aac" => Format {
            name: "aac",
            codec: "aac",
            extension: ".m4a",
            media_type: "audio/mp4",
            args: &["-c:a", "aac", "-movflags", "+faststart", "-f", "mp4"],
        },
        "mp3" => Format {
            name: "mp3",
            codec: "mp3",
            extension: ".mp3",
            media_type: "audio/mpeg",
            args: &["-c:a", "libmp3lame", "-f", "mp3"],
        },
        _ => return None,
    })
}

/// The format names, sorted (`sorted(FORMATS)`).
pub fn format_names() -> Vec<&'static str> {
    vec!["aac", "mp3", "opus"]
}

/// The nearest allowed bitrate at or above `value` (kbps); the highest one for
/// anything above it; `0` for something unreadable (`normalize_bitrate`).
pub fn normalize_bitrate(value: i64) -> u64 {
    if value <= 0 {
        return 0;
    }
    let wanted = value as u64;
    for bitrate in BITRATES {
        if bitrate >= wanted {
            return bitrate;
        }
    }
    BITRATES[BITRATES.len() - 1]
}

/// Whether a file already fits a request for `bitrate_kbps`: it is lossy and no
/// bigger than asked for (a small margin allows for VBR). Lossless and unknown
/// files are always transcoded (`serve_original`).
pub fn serve_original(codec: &str, bitrate_bps: i64, bitrate_kbps: u64) -> bool {
    if !LOSSY.contains(&codec) || bitrate_bps <= 0 {
        return false;
    }
    (bitrate_bps as f64) <= (bitrate_kbps as f64) * 1000.0 * 1.1
}

/// The ffmpeg command line for one transcode: audio only (cover art and other
/// streams dropped), tags kept, stereo at most (`ffmpeg_args`).
pub fn ffmpeg_args(
    source: &Path,
    target: &Path,
    fmt: Format,
    bitrate_kbps: u64,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        source.as_os_str().to_os_string(),
        "-map".into(),
        "0:a:0".into(),
        "-map_metadata".into(),
        "0".into(),
        "-vn".into(),
        "-ac".into(),
        "2".into(),
    ];
    for arg in fmt.args {
        args.push((*arg).into());
    }
    args.push("-b:a".into());
    args.push(format!("{bitrate_kbps}k").into());
    args.push(target.as_os_str().to_os_string());
    args
}

/// The cache key for a source/format/bitrate (`cache_key`): the source's
/// resolved path, size and nanosecond mtime plus the target.
fn cache_key(source: &Path, fmt: &str, bitrate_kbps: u64) -> Option<String> {
    let meta = std::fs::metadata(source).ok()?;
    let resolved = std::fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let raw = format!(
        "{}\n{}\n{}\n{}\n{}",
        resolved.display(),
        meta.len(),
        mtime,
        fmt,
        bitrate_kbps
    );
    Some(hex(&Sha256::digest(raw.as_bytes())))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Every way a transcode request can fail (`TranscodeError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscodeError {
    /// ffmpeg is not on this machine → `501`.
    Unavailable,
    /// The requested format or bitrate is not one we offer → `400`.
    UnknownFormat,
    /// ffmpeg ran and failed → `500`.
    Failed(String),
}

impl TranscodeError {
    /// The `detail` a consuming route answers with.
    pub fn detail(&self) -> String {
        match self {
            TranscodeError::Unavailable => "Transcoding is not available".to_string(),
            TranscodeError::UnknownFormat => "Unknown format".to_string(),
            TranscodeError::Failed(message) => message.clone(),
        }
    }

    /// The status a consuming route answers with (`FAIL-321`).
    pub fn status(&self) -> u16 {
        match self {
            TranscodeError::UnknownFormat => 400,
            TranscodeError::Unavailable => 501,
            TranscodeError::Failed(_) => 500,
        }
    }
}

impl std::fmt::Display for TranscodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail())
    }
}

/// One in-flight transcode, shared by every request waiting for its output.
type TranscodeJob = Arc<OnceCell<Result<PathBuf, TranscodeError>>>;

/// Cached, bounded transcoding (see the module docstring).
pub struct Transcoder {
    dir: PathBuf,
    max_bytes: u64,
    ffmpeg: Option<PathBuf>,
    semaphore: Semaphore,
    jobs: Mutex<HashMap<String, TranscodeJob>>,
    running: AtomicU64,
}

impl Transcoder {
    /// A transcoder caching under `cache_dir`. `ffmpeg` is the executable to
    /// run; `None` (or a name that is not found) makes it unavailable.
    pub fn new(
        cache_dir: PathBuf,
        max_bytes: u64,
        max_concurrent: usize,
        ffmpeg: Option<PathBuf>,
    ) -> Self {
        Transcoder {
            dir: cache_dir,
            max_bytes,
            ffmpeg,
            semaphore: Semaphore::new(max_concurrent.max(1)),
            jobs: Mutex::new(HashMap::new()),
            running: AtomicU64::new(0),
        }
    }

    /// Whether ffmpeg is available (`available`).
    pub fn available(&self) -> bool {
        self.ffmpeg.is_some()
    }

    /// How many ffmpeg runs are in flight right now.
    pub fn running(&self) -> u64 {
        self.running.load(Ordering::Relaxed)
    }

    /// What `GET /api/server/info` reports under `transcoding` (`capability`).
    pub fn capability(&self) -> Value {
        if self.available() {
            json!({
                "available": true,
                "formats": format_names(),
                "bitrates": BITRATES,
            })
        } else {
            json!({ "available": false, "formats": [], "bitrates": [] })
        }
    }

    /// The target path of one copy; `None` when the source cannot be read.
    fn target(&self, source: &Path, fmt: &str, bitrate_kbps: u64) -> Option<PathBuf> {
        let key = cache_key(source, fmt, bitrate_kbps)?;
        let extension = format(fmt).map(|f| f.extension).unwrap_or("");
        Some(self.dir.join(format!("{key}{extension}")))
    }

    /// The finished copy when it is in the cache (and mark it used)
    /// (`cached_path`).
    pub fn cached_path(&self, source: &Path, fmt: &str, bitrate_kbps: u64) -> Option<PathBuf> {
        let target = self.target(source, fmt, bitrate_kbps)?;
        if !target.is_file() {
            return None;
        }
        // Keep mtime stable: the file server uses it to generate the ETag for
        // conditional range requests. Access time tracks cache recency instead.
        touch_atime(&target);
        Some(target)
    }

    /// The transcoded copy of `source`, made now if it is not cached (`get`).
    pub async fn get(
        &self,
        source: &Path,
        fmt: &str,
        bitrate_kbps: u64,
    ) -> Result<PathBuf, TranscodeError> {
        let format = format(fmt).filter(|_| BITRATES.contains(&bitrate_kbps));
        let Some(format) = format else {
            return Err(TranscodeError::UnknownFormat);
        };
        if !self.available() {
            return Err(TranscodeError::Unavailable);
        }
        if let Some(path) = self.cached_path(source, fmt, bitrate_kbps) {
            return Ok(path);
        }
        let Some(target) = self.target(source, fmt, bitrate_kbps) else {
            return Err(TranscodeError::Failed("Source is unreadable".into()));
        };
        let key = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let cell = {
            let mut jobs = self.jobs.lock().await;
            jobs.entry(key.clone())
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        };
        let result = cell
            .get_or_init(|| async { self.run(source, &target, format, bitrate_kbps).await })
            .await
            .clone();

        // Drop the finished job so a later request re-checks the cache.
        let mut jobs = self.jobs.lock().await;
        if let Some(existing) = jobs.get(&key)
            && Arc::ptr_eq(existing, &cell)
        {
            jobs.remove(&key);
        }
        result
    }

    /// One ffmpeg run, bounded by the concurrency semaphore and re-checking the
    /// cache once it has a slot (`_run`).
    async fn run(
        &self,
        source: &Path,
        target: &Path,
        fmt: Format,
        bitrate_kbps: u64,
    ) -> Result<PathBuf, TranscodeError> {
        if let Err(err) = std::fs::create_dir_all(&self.dir) {
            return Err(TranscodeError::Failed(format!(
                "Could not create the transcode cache: {err}"
            )));
        }
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| TranscodeError::Failed("Transcoding is shutting down".into()))?;
        if target.is_file() {
            return Ok(target.to_path_buf());
        }
        let partial = target.with_file_name(format!(
            "{}.part",
            target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
        ));
        let Some(ffmpeg) = self.ffmpeg.as_ref() else {
            return Err(TranscodeError::Unavailable);
        };
        let args = ffmpeg_args(source, &partial, fmt, bitrate_kbps);

        self.running.fetch_add(1, Ordering::Relaxed);
        let outcome = run_ffmpeg(ffmpeg, &args).await;
        self.running.fetch_sub(1, Ordering::Relaxed);

        match outcome {
            Ok(()) if partial.is_file() => {
                if let Err(err) = std::fs::rename(&partial, target) {
                    let _ = std::fs::remove_file(&partial);
                    return Err(TranscodeError::Failed(format!("Transcoding failed: {err}")));
                }
            }
            Ok(()) => {
                let _ = std::fs::remove_file(&partial);
                return Err(TranscodeError::Failed("Transcoding failed".into()));
            }
            Err(message) => {
                let _ = std::fs::remove_file(&partial);
                tracing::warn!("Transcode failed: {}", truncate(&message));
                return Err(TranscodeError::Failed("Transcoding failed".into()));
            }
        }
        tracing::info!("Transcoded to {} {} kbps", fmt.name, bitrate_kbps);
        self.prune();
        Ok(target.to_path_buf())
    }

    /// Delete the least-recently-used copies until the cache is under its size
    /// limit; returns how many were deleted (`prune`).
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

/// Run one ffmpeg, bounded by [`TRANSCODE_TIMEOUT`]; `Err` carries stderr.
async fn run_ffmpeg(ffmpeg: &Path, args: &[std::ffi::OsString]) -> Result<(), String> {
    let child = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match tokio::time::timeout(TRANSCODE_TIMEOUT, child).await {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => Err(String::from_utf8_lossy(&output.stderr).to_string()),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err("ffmpeg timed out".into()),
    }
}

fn truncate(message: &str) -> String {
    let count = message.chars().count();
    if count <= 300 {
        return message.to_string();
    }
    message.chars().skip(count - 300).collect()
}

fn touch_atime(path: &Path) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let Ok(modified) = metadata.modified() else {
        return;
    };
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        return;
    };
    let _ = file.set_times(
        std::fs::FileTimes::new()
            .set_accessed(SystemTime::now())
            .set_modified(modified),
    );
}

fn atime_ns(metadata: &std::fs::Metadata) -> u128 {
    metadata
        .accessed()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

/// A [`Transcoder`] with the limits from the environment
/// (`transcoder_from_env`): `DOWNTIFY_TRANSCODE_CACHE_MB` and
/// `DOWNTIFY_TRANSCODE_CONCURRENCY`.
pub fn transcoder_from_env(data_dir: &Path) -> Transcoder {
    Transcoder::new(
        data_dir.join("transcode_cache"),
        env_int(
            "DOWNTIFY_TRANSCODE_CACHE_MB",
            DEFAULT_CACHE_BYTES / (1024 * 1024),
        ) * 1024
            * 1024,
        env_int(
            "DOWNTIFY_TRANSCODE_CONCURRENCY",
            DEFAULT_MAX_CONCURRENT as u64,
        ) as usize,
        find_ffmpeg(),
    )
}

/// The `ffmpeg` on `PATH` (`shutil.which('ffmpeg')`).
fn find_ffmpeg() -> Option<PathBuf> {
    which("ffmpeg")
}

/// Find `name` on `PATH`.
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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
    fn bitrates_normalize_up_to_the_ladder() {
        assert_eq!(normalize_bitrate(0), 0);
        assert_eq!(normalize_bitrate(-5), 0);
        assert_eq!(normalize_bitrate(100), 128);
        assert_eq!(normalize_bitrate(160), 160);
        assert_eq!(normalize_bitrate(999), 320);
    }

    #[test]
    fn originals_are_served_when_small_enough() {
        assert!(serve_original("mp3", 128_000, 160));
        assert!(!serve_original("mp3", 256_000, 160));
        assert!(!serve_original("flac", 900_000, 160));
        assert!(!serve_original("mp3", 0, 160));
    }

    #[test]
    fn capability_reports_formats_only_when_available() {
        let dir = std::env::temp_dir().join(format!("downtify-tc-{}", std::process::id()));
        let off = Transcoder::new(dir.clone(), 1000, 1, None);
        assert_eq!(
            off.capability(),
            json!({ "available": false, "formats": [], "bitrates": [] })
        );
        let on = Transcoder::new(dir, 1000, 1, Some(PathBuf::from("/usr/bin/ffmpeg")));
        assert_eq!(on.capability()["available"], json!(true));
        assert_eq!(on.capability()["formats"], json!(["aac", "mp3", "opus"]));
    }

    #[test]
    fn pruning_keeps_the_cache_under_its_limit() {
        let dir = std::env::temp_dir().join(format!("downtify-tp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.opus"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.join("b.opus"), vec![0u8; 100]).unwrap();
        let transcoder = Transcoder::new(dir.clone(), 150, 1, Some(PathBuf::from("ffmpeg")));
        assert_eq!(transcoder.prune(), 1);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_formats_are_refused() {
        let dir = std::env::temp_dir().join(format!("downtify-tu-{}", std::process::id()));
        let transcoder = Transcoder::new(dir, 1000, 1, Some(PathBuf::from("ffmpeg")));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = runtime
            .block_on(transcoder.get(Path::new("/tmp/nope.flac"), "wav", 160))
            .unwrap_err();
        assert_eq!(err, TranscodeError::UnknownFormat);
    }
}
