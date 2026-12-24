//! The acquisition half: the [`Acquire`] boundary and the concrete yt-dlp
//! driver (`RES-02`) with the yt-dlp health signal (`RES-11`, `FAIL-109`).
//!
//! Ports `Downloader.fetch_audio` / `_ydl_options` /
//! `_translate_download_error`'s decision structure and
//! `downtify/sources/ytdlp/health.py` (`YoutubeHealth`). The audio half of a
//! job is: turn a matched `video_id` (or a SoundCloud track URL) into an
//! untagged audio file in a staging folder, reporting progress as it goes.
//!
//! The boundary is a trait so the pipeline stays free of any one tool: a future
//! slskd/Deemix transport can implement [`Acquire`] too and the queue never
//! changes. The concrete [`YtDlpDriver`] shells out to the `yt-dlp` binary —
//! Python drives yt-dlp's in-process API with `progress_hooks`, so the Rust
//! driver asks the binary for the same progress on stdout (`--newline`) and
//! parses the `[download] NN.N%` lines instead.
//!
//! Every failed YouTube download is reported to [`YtdlpHealth`], which counts
//! the streak and marks YouTube *failing* once enough real (not per-song, not
//! network) failures line up — the signal the self-repair (`RG-STEP-10`) watches
//! (`FAIL-109`).

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use downtify_sources::soundcloud::parse_soundcloud_url;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::error::{DownloadError, Result};

/// The yt-dlp executable name on `PATH`.
const YTDLP_BINARY: &str = "yt-dlp";

/// yt-dlp's own audio extensions, in the order a leftover download is looked
/// for (`downtify/library/name_index.py: AUDIO_EXTENSIONS`).
const AUDIO_EXTENSIONS: [&str; 5] = ["mp3", "flac", "ogg", "opus", "m4a"];

/// The containers a music video is saved in, in the order a leftover is looked
/// for (`music_video.py: VIDEO_EXTENSIONS`).
const VIDEO_EXTENSIONS: [&str; 3] = ["mp4", "mkv", "webm"];

/// YouTube has H.264, which every browser and media server plays, up to this
/// height; a taller picture is VP9 or AV1 (`music_video.py: _H264_HEIGHT`).
const H264_HEIGHT: i64 = 1080;

/// The everyday format spec: best audio, any container (`_ydl_options`).
const DEFAULT_FORMAT: &str = "bestaudio/best";

/// SoundCloud Go+ tracks only stream a 30-second preview without a
/// subscription: fail rather than file the preview as the song.
const SOUNDCLOUD_FORMAT: &str = "bestaudio[format_id!*=preview]/best[format_id!*=preview]";

/// The `format` value that means "keep the source's own audio".
const ORIGINAL_FORMAT: &str = "original";

/// The default player-client list Downtify asks (`ytdlp/runtime.py`). Order
/// matters: yt-dlp asks each and downloads the best format any offers.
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

/// YouTube intermittently answers "The page needs to be reloaded"; yt-dlp treats
/// it as final, so the download is retried (`_PAGE_RELOAD_RETRIES`).
const PAGE_RELOAD_RETRIES: u32 = 4;
/// Seconds of backoff per reload retry, multiplied by the attempt number.
const PAGE_RELOAD_BACKOFF_SECONDS: f64 = 5.0;

/// The `(percent, message)` progress report `fetch_audio` takes.
pub type Report<'a> = &'a (dyn Fn(f64, &str) + Send + Sync);

/// The boxed future an [`Acquire`] returns (so the trait stays object-safe).
pub type AcquireFuture<'a> = Pin<Box<dyn Future<Output = Result<Acquired>> + Send + 'a>>;

/// The untagged audio file a download left, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acquired {
    /// The file yt-dlp wrote (inside the caller's staging folder).
    pub path: PathBuf,
}

/// One audio download to ask for.
#[derive(Debug, Clone)]
pub struct AcquireRequest {
    /// The matched YouTube video id — or a SoundCloud track URL.
    pub video_id: String,
    /// The folder yt-dlp writes into (the job's staging folder).
    pub target_dir: PathBuf,
    /// The file's basename, without an extension.
    pub basename: String,
    /// The audio format to convert to (`mp3`, `opus`, …), or `original` to keep
    /// the source's own audio.
    pub format: String,
    /// The conversion bitrate (e.g. `320`), or empty for the format's default.
    pub bitrate: String,
}

impl AcquireRequest {
    /// A request to download `video_id` as `<target_dir>/<basename>.<format>`,
    /// converting to `mp3` by default.
    pub fn new(
        video_id: impl Into<String>,
        target_dir: impl Into<PathBuf>,
        basename: impl Into<String>,
    ) -> Self {
        AcquireRequest {
            video_id: video_id.into(),
            target_dir: target_dir.into(),
            basename: basename.into(),
            format: "mp3".to_string(),
            bitrate: String::new(),
        }
    }

    /// Convert to `format` (`original` keeps the source's own audio).
    pub fn with_format(mut self, format: impl Into<String>) -> Self {
        self.format = format.into();
        self
    }

    /// Ask the conversion for `bitrate` kbps.
    pub fn with_bitrate(mut self, bitrate: impl Into<String>) -> Self {
        self.bitrate = bitrate.into();
        self
    }
}

/// One music-video download to ask for (`_download` + `ydl_video_options`).
#[derive(Debug, Clone)]
pub struct VideoRequest {
    /// The YouTube video id to download.
    pub video_id: String,
    /// The folder yt-dlp writes into (the song's own folder).
    pub target_dir: PathBuf,
    /// The file's basename, without an extension.
    pub basename: String,
    /// The container the streams are merged into (`mp4` / `mkv`).
    pub container: String,
    /// How tall the picture may be: a height in pixels, or `best`
    /// (`clean_quality`).
    pub quality: String,
}

impl VideoRequest {
    /// A request to download `video_id` as `<target_dir>/<basename>.<container>`,
    /// merging into `mp4` at best quality by default.
    pub fn new(
        video_id: impl Into<String>,
        target_dir: impl Into<PathBuf>,
        basename: impl Into<String>,
    ) -> Self {
        VideoRequest {
            video_id: video_id.into(),
            target_dir: target_dir.into(),
            basename: basename.into(),
            container: "mp4".to_string(),
            quality: "best".to_string(),
        }
    }

    /// Merge the streams into `container` (`mp4` / `mkv`).
    pub fn with_container(mut self, container: impl Into<String>) -> Self {
        self.container = container.into();
        self
    }

    /// Cap the picture height at `quality` pixels, or `best` for the tallest.
    pub fn with_quality(mut self, quality: impl Into<String>) -> Self {
        self.quality = quality.into();
        self
    }
}

/// The acquisition boundary: turn a matched track into an untagged audio file.
pub trait Acquire: Send + Sync {
    /// Download `request`, reporting `(percent, message)` through `report` while
    /// it runs. Failures carry a stable reason the queue records (`FAIL-101`).
    fn acquire<'a>(
        &'a self,
        request: &'a AcquireRequest,
        report: Option<Report<'a>>,
    ) -> AcquireFuture<'a>;
}

/// Why a YouTube download failed, from its message (`health.classify`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The error is about one song (removed, private, region-locked …).
    Song,
    /// The error is the network (no DNS, timed out …).
    Network,
    /// YouTube's bot check asked for a sign-in.
    Bot,
    /// Anything left over: this says something about yt-dlp.
    Ytdlp,
}

impl FailureKind {
    /// The stable label the health counts are kept under.
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::Song => "song",
            FailureKind::Network => "network",
            FailureKind::Bot => "bot",
            FailureKind::Ytdlp => "ytdlp",
        }
    }
}

/// Songs the error is about, not yt-dlp (`health._SONG_FRAGMENTS`).
const SONG_FRAGMENTS: [&str; 19] = [
    "video unavailable",
    "private video",
    "has been removed",
    "been terminated",
    "no longer available",
    "not available in your country",
    "not made this video available",
    "blocked it in your country",
    "copyright",
    "members-only",
    "join this channel",
    "premieres in",
    "live event will begin",
    "this live event",
    "sign in to confirm your age",
    "age-restricted",
    "inappropriate for some users",
    "only streams a 30-second preview",
    "is not a valid url",
];

/// Network errors, not yt-dlp (`health._NETWORK_FRAGMENTS`).
const NETWORK_FRAGMENTS: [&str; 10] = [
    "timed out",
    "temporary failure in name resolution",
    "name or service not known",
    "nodename nor servname",
    "network is unreachable",
    "connection refused",
    "connection reset",
    "no route to host",
    "eai_again",
    "getaddrinfo failed",
];

/// YouTube's bot check, in either apostrophe (`health._BOT_FRAGMENTS`).
const BOT_FRAGMENTS: [&str; 2] = [
    "confirm you're not a bot",
    "confirm you\u{2019}re not a bot",
];

/// Failures in a row (no success between) that mark YouTube as failing.
const BROKEN_AFTER: usize = 10;
/// …spread over at least this many different videos.
const MIN_SONGS: usize = 3;

/// `song`, `network`, `bot` or `ytdlp` for a failure message.
pub fn classify(message: &str) -> FailureKind {
    let text = message.to_lowercase();
    if BOT_FRAGMENTS.iter().any(|fragment| text.contains(fragment)) {
        return FailureKind::Bot;
    }
    if SONG_FRAGMENTS
        .iter()
        .any(|fragment| text.contains(fragment))
    {
        return FailureKind::Song;
    }
    if NETWORK_FRAGMENTS
        .iter()
        .any(|fragment| text.contains(fragment))
    {
        return FailureKind::Network;
    }
    FailureKind::Ytdlp
}

/// The health signal, as the `ytdlp/status` endpoint reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthStatus {
    /// Whether the streak has crossed the threshold.
    pub failing: bool,
    /// Failures in a row right now.
    pub streak: usize,
    /// The last counted error, shortened.
    pub last_error: Option<String>,
}

/// What to tell the operator when YouTube is first marked failing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthAlert {
    /// Whether the failures are mostly the bot check (point at the cookies).
    pub bot: bool,
    /// The streak that broke the threshold.
    pub streak: usize,
    /// The last counted error, shortened.
    pub last_error: String,
}

#[derive(Debug, Default)]
struct HealthInner {
    streak: usize,
    videos: HashSet<String>,
    kinds: HashMap<&'static str, usize>,
    last_error: String,
    broken: bool,
}

/// The streak of failed YouTube downloads this process has seen
/// (`health.YoutubeHealth`).
#[derive(Debug, Default)]
pub struct YtdlpHealth {
    inner: Mutex<HealthInner>,
}

impl YtdlpHealth {
    /// A fresh monitor, nothing counted.
    pub fn new() -> Self {
        YtdlpHealth::default()
    }

    /// The health signal right now.
    pub fn status(&self) -> HealthStatus {
        let inner = self.inner.lock().expect("health lock");
        HealthStatus {
            failing: inner.broken,
            streak: inner.streak,
            last_error: non_empty(&inner.last_error),
        }
    }

    /// Whether YouTube is currently marked failing.
    pub fn broken(&self) -> bool {
        self.inner.lock().expect("health lock").broken
    }

    /// A YouTube download worked: clear the streak. `true` when this is the
    /// first success after the signal was raised (so the caller sends "working
    /// again").
    pub fn success(&self) -> bool {
        let mut inner = self.inner.lock().expect("health lock");
        let was_broken = inner.broken;
        inner.streak = 0;
        inner.videos.clear();
        inner.kinds.clear();
        inner.broken = false;
        was_broken
    }

    /// Count a failed YouTube download. `None` when it does not say anything
    /// about yt-dlp (a per-song or network error), or when the threshold was
    /// already crossed; otherwise the alert to surface.
    pub fn failure(&self, video_id: &str, message: &str) -> Option<HealthAlert> {
        let kind = classify(message);
        if matches!(kind, FailureKind::Song | FailureKind::Network) {
            return None;
        }
        let mut inner = self.inner.lock().expect("health lock");
        inner.streak += 1;
        inner.videos.insert(video_id.to_string());
        *inner.kinds.entry(kind.as_str()).or_insert(0) += 1;
        inner.last_error = shorten(message);
        let newly =
            !inner.broken && inner.streak >= BROKEN_AFTER && inner.videos.len() >= MIN_SONGS;
        if newly {
            inner.broken = true;
        }
        if !newly {
            return None;
        }
        let bot_failures = inner.kinds.get("bot").copied().unwrap_or(0);
        let bot = bot_failures * 2 >= inner.streak;
        Some(HealthAlert {
            bot,
            streak: inner.streak,
            last_error: inner.last_error.clone(),
        })
    }
}

/// `None` for an empty string.
fn non_empty(text: &str) -> Option<String> {
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Collapse whitespace, drop a leading `Error: `, and cap at 160 chars
/// (`health._short`).
fn shorten(message: &str) -> String {
    const LIMIT: usize = 160;
    let mut line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.to_lowercase().starts_with("error: ") {
        line = line[7..].to_string();
    }
    if line.chars().count() <= LIMIT {
        line
    } else {
        let kept: String = line.chars().take(LIMIT - 1).collect();
        format!("{kept}…")
    }
}

/// The concrete yt-dlp acquisition driver.
#[derive(Debug, Clone)]
pub struct YtDlpDriver {
    binary: PathBuf,
    cookies: Option<PathBuf>,
    cookies_from_browser: Option<(String, Option<String>)>,
    force_ipv4: bool,
    player_clients: Vec<String>,
    deno: Option<PathBuf>,
    health: Arc<YtdlpHealth>,
}

impl Default for YtDlpDriver {
    fn default() -> Self {
        YtDlpDriver {
            binary: PathBuf::from(YTDLP_BINARY),
            cookies: None,
            cookies_from_browser: None,
            force_ipv4: false,
            player_clients: DEFAULT_PLAYER_CLIENTS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            deno: None,
            health: Arc::new(YtdlpHealth::new()),
        }
    }
}

impl YtDlpDriver {
    /// Use the `yt-dlp` on `PATH`, with Downtify's own player clients.
    pub fn new() -> Self {
        Self::default()
    }

    /// Point at a specific `yt-dlp` executable.
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// Sign every request in with a Netscape `cookies.txt`.
    pub fn with_cookies(mut self, cookies: impl Into<PathBuf>) -> Self {
        self.cookies = Some(cookies.into());
        self
    }

    /// Read the cookies out of a browser's profile
    /// (`DOWNTIFY_COOKIES_FROM_BROWSER`).
    pub fn with_cookies_from_browser(
        mut self,
        browser: impl Into<String>,
        profile: Option<String>,
    ) -> Self {
        self.cookies_from_browser = Some((browser.into(), profile));
        self
    }

    /// Force IPv4 (`DOWNTIFY_FORCE_IPV4`).
    pub fn with_force_ipv4(mut self, force: bool) -> Self {
        self.force_ipv4 = force;
        self
    }

    /// Ask a specific player-client list.
    pub fn with_player_clients<I, S>(mut self, clients: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.player_clients = clients.into_iter().map(Into::into).collect();
        self
    }

    /// Leave the player clients to yt-dlp (`player_clients: 'ytdlp'`).
    pub fn without_player_clients(mut self) -> Self {
        self.player_clients.clear();
        self
    }

    /// Point the challenge solver at a specific Deno (`ytdlp/runtime.py`).
    pub fn with_deno(mut self, deno: impl Into<PathBuf>) -> Self {
        self.deno = Some(deno.into());
        self
    }

    /// Share a health monitor (so the `ytdlp/status` endpoint sees the streak).
    pub fn with_health(mut self, health: Arc<YtdlpHealth>) -> Self {
        self.health = health;
        self
    }

    /// The health monitor this driver reports to.
    pub fn health(&self) -> &Arc<YtdlpHealth> {
        &self.health
    }

    /// The `yt-dlp` arguments for one audio download (`_ydl_options` plus the
    /// extraction step).
    ///
    /// Python drives the in-process API with `progress_hooks`; the CLI cannot,
    /// so `--quiet`/`--noprogress` are replaced by `--newline --progress` and
    /// the caller parses the progress lines off stdout.
    pub fn download_args(&self, request: &AcquireRequest) -> Vec<OsString> {
        let soundcloud = parse_soundcloud_url(&request.video_id).map(|(_, url)| url);
        let url = soundcloud
            .clone()
            .unwrap_or_else(|| format!("https://music.youtube.com/watch?v={}", request.video_id));

        let mut args: Vec<OsString> = [
            "--newline",
            "--progress",
            "--no-warnings",
            "--no-playlist",
            "--no-check-certificate",
            "--force-overwrites",
        ]
        .iter()
        .map(OsString::from)
        .collect();

        if soundcloud.is_some() {
            pair(&mut args, "--format", SOUNDCLOUD_FORMAT);
        } else {
            pair(&mut args, "--format", DEFAULT_FORMAT);
        }
        let template = request
            .target_dir
            .join(format!("{}.%(ext)s", request.basename));
        pair(&mut args, "--output", template.as_os_str());

        // A caller's own `original` keeps the source's audio; every other format
        // is converted to it at the chosen bitrate.
        if request.format != ORIGINAL_FORMAT {
            args.push(OsString::from("--extract-audio"));
            pair(&mut args, "--audio-format", request.format.as_str());
            if let Some(quality) = audio_quality(&request.bitrate) {
                pair(&mut args, "--audio-quality", quality);
            }
        }

        // Resilience against flaky DNS/network in containers: googlevideo CDN
        // hosts are short-lived and a single transient EAI_AGAIN used to abort.
        pair(&mut args, "--retries", "10");
        pair(&mut args, "--fragment-retries", "10");
        pair(&mut args, "--extractor-retries", "3");
        pair(&mut args, "--socket-timeout", "30");
        // Light pacing so back-to-back downloads don't trip a 429.
        pair(&mut args, "--sleep-requests", "1");
        // `web`/`web_embedded` need the challenge solver, fetched on demand.
        pair(&mut args, "--remote-components", "ejs:github");
        if !self.player_clients.is_empty() {
            pair(
                &mut args,
                "--extractor-args",
                format!("youtube:player_client={}", self.player_clients.join(",")),
            );
        }
        if let Some(deno) = &self.deno {
            pair(
                &mut args,
                "--js-runtimes",
                format!("deno:{}", deno.display()),
            );
        }
        if self.force_ipv4 {
            pair(&mut args, "--source-address", "0.0.0.0");
        }
        if let Some(cookies) = &self.cookies {
            pair(&mut args, "--cookies", cookies.as_os_str());
        }
        if let Some((browser, profile)) = &self.cookies_from_browser {
            let spec = match profile {
                Some(profile) => format!("{browser}:{profile}"),
                None => browser.clone(),
            };
            pair(&mut args, "--cookies-from-browser", spec);
        }

        args.push(OsString::from(url));
        args
    }

    /// The `yt-dlp` arguments one music video of `request` needs
    /// (`ydl_video_options`): the best picture up to the requested height,
    /// preferring the H.264/m4a pair every player handles.
    pub fn video_download_args(&self, request: &VideoRequest) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            "--newline",
            "--progress",
            "--no-warnings",
            "--no-playlist",
            "--no-check-certificate",
            "--force-overwrites",
        ]
        .iter()
        .map(OsString::from)
        .collect();

        let quality = request.quality.trim();
        let tallest = if quality.is_empty() || quality == "best" {
            None
        } else {
            quality.trim_end_matches('p').parse::<i64>().ok()
        };
        let height = match tallest {
            Some(height) => format!("[height<={height}]"),
            None => String::new(),
        };
        if tallest.is_some_and(|tallest| tallest <= H264_HEIGHT) {
            // Up to 1080p YouTube really has H.264, which every player, browser
            // and media server opens without transcoding.
            let ladder = format!(
                "bv*{height}[vcodec^=avc1]+ba[ext=m4a]/b{height}[ext=mp4]/bv*{height}+ba/b{height}/b"
            );
            pair(&mut args, "--format", ladder);
        } else {
            let mut steps = vec![
                format!("bv*{height}+ba[ext=m4a]"),
                format!("bv*{height}+ba"),
            ];
            if !height.is_empty() {
                steps.push(format!("b{height}"));
            }
            steps.push("b".to_string());
            pair(&mut args, "--format", steps.join("/"));
            pair(&mut args, "--format-sort", "res,fps,hdr:SDR,vcodec:h264");
        }
        pair(
            &mut args,
            "--merge-output-format",
            request.container.as_str(),
        );
        let template = request
            .target_dir
            .join(format!("{}.%(ext)s", request.basename));
        pair(&mut args, "--output", template.as_os_str());
        self.connection_args(&mut args);

        args.push(OsString::from(format!(
            "https://www.youtube.com/watch?v={}",
            request.video_id
        )));
        args
    }

    /// The flags every download shares: resilience, the anti-bot knobs and the
    /// cookie sources.
    fn connection_args(&self, args: &mut Vec<OsString>) {
        // Resilience against flaky DNS/network in containers: googlevideo CDN
        // hosts are short-lived and a single transient EAI_AGAIN used to abort.
        pair(args, "--retries", "10");
        pair(args, "--fragment-retries", "10");
        pair(args, "--extractor-retries", "3");
        pair(args, "--socket-timeout", "30");
        // Light pacing so back-to-back downloads don't trip a 429.
        pair(args, "--sleep-requests", "1");
        // `web`/`web_embedded` need the challenge solver, fetched on demand.
        pair(args, "--remote-components", "ejs:github");
        if !self.player_clients.is_empty() {
            pair(
                args,
                "--extractor-args",
                format!("youtube:player_client={}", self.player_clients.join(",")),
            );
        }
        if let Some(deno) = &self.deno {
            pair(args, "--js-runtimes", format!("deno:{}", deno.display()));
        }
        if self.force_ipv4 {
            pair(args, "--source-address", "0.0.0.0");
        }
        if let Some(cookies) = &self.cookies {
            pair(args, "--cookies", cookies.as_os_str());
        }
        if let Some((browser, profile)) = &self.cookies_from_browser {
            let spec = match profile {
                Some(profile) => format!("{browser}:{profile}"),
                None => browser.clone(),
            };
            pair(args, "--cookies-from-browser", spec);
        }
    }

    /// Run yt-dlp once, retrying YouTube's transient "page needs to be
    /// reloaded", and reporting the health signal either way.
    async fn run(&self, request: &AcquireRequest, report: Option<Report<'_>>) -> Result<Acquired> {
        let soundcloud = parse_soundcloud_url(&request.video_id).is_some();
        let mut reloads = 0;
        loop {
            match self.run_once(request, report).await {
                Ok(acquired) => {
                    if !soundcloud {
                        self.health.success();
                    }
                    return Ok(acquired);
                }
                Err(error) => {
                    let text = error.to_string();
                    if is_page_reload_error(&text) && reloads < PAGE_RELOAD_RETRIES {
                        reloads += 1;
                        tracing::warn!(video_id = %request.video_id, reloads, "yt-dlp: YouTube asked to reload");
                        tokio::time::sleep(Duration::from_secs_f64(
                            PAGE_RELOAD_BACKOFF_SECONDS * f64::from(reloads),
                        ))
                        .await;
                        continue;
                    }
                    if !soundcloud {
                        self.health.failure(&request.video_id, &text);
                    }
                    return Err(error);
                }
            }
        }
    }

    /// One yt-dlp run: spawn, stream progress, and return the file it wrote.
    async fn run_once(
        &self,
        request: &AcquireRequest,
        report: Option<Report<'_>>,
    ) -> Result<Acquired> {
        let args = self.download_args(request);
        let mut child = Command::new(&self.binary)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                DownloadError::Message(format!(
                    "yt-dlp could not be run ({}): {error}",
                    self.binary.display()
                ))
            })?;

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        // Drain stderr while we read stdout, so a full stderr pipe cannot wedge
        // the child.
        let stderr_task = tokio::spawn(async move {
            let mut buffer = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut buffer).await;
            buffer
        });

        let mut written: Option<PathBuf> = None;
        let mut last_whole: i64 = -1;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.map_err(|error| {
            DownloadError::Message(format!("yt-dlp output could not be read: {error}"))
        })? {
            if let Some(path) = destination_of(&line) {
                written = Some(path);
            }
            if let Some(callback) = report
                && let Some((percent, message)) = progress_from_line(&line)
            {
                let whole = percent as i64;
                if whole != last_whole {
                    last_whole = whole;
                    callback(percent, message);
                }
            }
        }

        let status = child.wait().await.map_err(|error| {
            DownloadError::Message(format!("yt-dlp could not be waited on: {error}"))
        })?;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if !status.success() {
            let trimmed = stderr_text.trim();
            let detail = if trimmed.is_empty() {
                format!("yt-dlp exited with {status}")
            } else {
                format!("yt-dlp exited with {status}: {trimmed}")
            };
            return Err(DownloadError::Driver {
                tool: "yt-dlp",
                detail,
            });
        }

        let path = downloaded_audio(
            &request.target_dir,
            &request.basename,
            &request.format,
            written.as_deref(),
        );
        if !path.is_file() {
            return Err(DownloadError::Driver {
                tool: "yt-dlp",
                detail: format!(
                    "yt-dlp reported success but left no audio for {}",
                    request.video_id
                ),
            });
        }
        Ok(Acquired { path })
    }

    /// Download a music video (`_download`): the same transient-reload retry and
    /// health signal as an audio download, verifying the merged file.
    pub async fn download_video(&self, request: &VideoRequest) -> Result<Acquired> {
        let mut reloads = 0;
        loop {
            match self.run_once_video(request).await {
                Ok(acquired) => {
                    self.health.success();
                    return Ok(acquired);
                }
                Err(error) => {
                    let text = error.to_string();
                    if is_page_reload_error(&text) && reloads < PAGE_RELOAD_RETRIES {
                        reloads += 1;
                        tracing::warn!(video_id = %request.video_id, reloads, "yt-dlp: YouTube asked to reload");
                        tokio::time::sleep(Duration::from_secs_f64(
                            PAGE_RELOAD_BACKOFF_SECONDS * f64::from(reloads),
                        ))
                        .await;
                        continue;
                    }
                    self.health.failure(&request.video_id, &text);
                    return Err(error);
                }
            }
        }
    }

    /// One yt-dlp run for a music video: spawn, drain its output, and return the
    /// merged file it left.
    async fn run_once_video(&self, request: &VideoRequest) -> Result<Acquired> {
        let args = self.video_download_args(request);
        let mut child = Command::new(&self.binary)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                DownloadError::Message(format!(
                    "yt-dlp could not be run ({}): {error}",
                    self.binary.display()
                ))
            })?;

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        // Drain stderr while we read stdout, so a full stderr pipe cannot wedge
        // the child.
        let stderr_task = tokio::spawn(async move {
            let mut buffer = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut buffer).await;
            buffer
        });

        let mut written: Option<PathBuf> = None;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.map_err(|error| {
            DownloadError::Message(format!("yt-dlp output could not be read: {error}"))
        })? {
            if let Some(path) = destination_of(&line) {
                written = Some(path);
            }
        }

        let status = child.wait().await.map_err(|error| {
            DownloadError::Message(format!("yt-dlp could not be waited on: {error}"))
        })?;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if !status.success() {
            let trimmed = stderr_text.trim();
            let detail = if trimmed.is_empty() {
                format!("yt-dlp exited with {status}")
            } else {
                format!("yt-dlp exited with {status}: {trimmed}")
            };
            return Err(DownloadError::Driver {
                tool: "yt-dlp",
                detail,
            });
        }

        let path = downloaded_video(&request.target_dir, &request.basename, written.as_deref());
        if !path.is_file() {
            return Err(DownloadError::Driver {
                tool: "yt-dlp",
                detail: format!(
                    "yt-dlp reported success but left no video for {}",
                    request.video_id
                ),
            });
        }
        Ok(Acquired { path })
    }
}

impl Acquire for YtDlpDriver {
    fn acquire<'a>(
        &'a self,
        request: &'a AcquireRequest,
        report: Option<Report<'a>>,
    ) -> AcquireFuture<'a> {
        Box::pin(async move { self.run(request, report).await })
    }
}

/// Push `--name value` onto an argument list.
fn pair(args: &mut Vec<OsString>, name: &str, value: impl AsRef<OsStr>) {
    args.push(OsString::from(name));
    args.push(OsString::from(value.as_ref()));
}

/// yt-dlp's `--audio-quality` value: a bare number is a bitrate in kbps, so it
/// gains its `K` (`320` → `320K`); anything else (a VBR number, `128K`) is
/// passed through.
fn audio_quality(bitrate: &str) -> Option<String> {
    let bitrate = bitrate.trim();
    if bitrate.is_empty() {
        return None;
    }
    if bitrate.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{bitrate}K"))
    } else {
        Some(bitrate.to_string())
    }
}

/// Whether a failure message is YouTube's transient "page needs to be
/// reloaded" answer, worth retrying.
fn is_page_reload_error(message: &str) -> bool {
    message.to_lowercase().contains("page needs to be reloaded")
}

/// The audio file a download left: the one the extraction step reported, else
/// `<basename>.<format>`, else the audio file named *basename* — with
/// `original` the extension is the source codec's (`downloader._downloaded_audio`).
fn downloaded_audio(
    target_dir: &Path,
    basename: &str,
    format: &str,
    written: Option<&Path>,
) -> PathBuf {
    if let Some(path) = written
        && path.is_file()
    {
        return path.to_path_buf();
    }
    let expected = target_dir.join(format!("{basename}.{format}"));
    if expected.is_file() {
        return expected;
    }
    for ext in AUDIO_EXTENSIONS {
        let candidate = target_dir.join(format!("{basename}.{ext}"));
        if candidate.is_file() {
            return candidate;
        }
    }
    expected
}

/// The video file a music-video download left: the one yt-dlp named, else the
/// first `<basename>.<ext>` found among the video containers
/// (`music_video.saved_video`).
fn downloaded_video(target_dir: &Path, basename: &str, written: Option<&Path>) -> PathBuf {
    if let Some(path) = written
        && path.is_file()
    {
        return path.to_path_buf();
    }
    for ext in VIDEO_EXTENSIONS {
        let candidate = target_dir.join(format!("{basename}.{ext}"));
        if candidate.is_file() {
            return candidate;
        }
    }
    target_dir.join(format!("{basename}.{}", VIDEO_EXTENSIONS[0]))
}

/// The file a yt-dlp `Destination:` line names (the converted one preferred).
fn destination_of(line: &str) -> Option<PathBuf> {
    let line = line.trim();
    for marker in ["[ExtractAudio] Destination: ", "[download] Destination: "] {
        if let Some(rest) = line.strip_prefix(marker) {
            let path = rest.trim();
            if !path.is_empty() {
                return Some(PathBuf::from(path));
            }
        }
    }
    None
}

/// `(percent, message)` for a yt-dlp `[download]` progress line, else `None`.
///
/// Mirrors `_progress_hook`: the raw download fraction is scaled onto the 0–95
/// band (tagging still follows), and the completed line means the conversion is
/// next.
fn progress_from_line(line: &str) -> Option<(f64, &'static str)> {
    let trimmed = line.trim();
    if !trimmed.starts_with("[download]") {
        return None;
    }
    let percent = percent_of(trimmed)?;
    if percent >= 100.0 {
        Some((96.0, "Converting"))
    } else {
        Some(((percent * 0.95).min(95.0), "Downloading"))
    }
}

/// The first `NN.N` immediately before a `%` in `line`.
fn percent_of(line: &str) -> Option<f64> {
    let percent_index = line.find('%')?;
    let prefix = &line[..percent_index];
    let start = prefix
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|index| index + 1)
        .unwrap_or(0);
    prefix[start..].parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn driver() -> YtDlpDriver {
        YtDlpDriver::new()
    }

    fn args_for(request: &AcquireRequest) -> Vec<String> {
        driver()
            .download_args(request)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let index = args.iter().position(|arg| arg == flag)?;
        args.get(index + 1).map(String::as_str)
    }

    #[test]
    fn youtube_requests_use_the_documented_options() {
        let request =
            AcquireRequest::new("vid12345678", "/tmp/in-progress/job", "Coldplay - Yellow")
                .with_format("mp3")
                .with_bitrate("320");
        let args = args_for(&request);

        assert_eq!(value_after(&args, "--format"), Some(DEFAULT_FORMAT));
        assert_eq!(value_after(&args, "--retries"), Some("10"));
        assert_eq!(value_after(&args, "--fragment-retries"), Some("10"));
        assert_eq!(value_after(&args, "--extractor-retries"), Some("3"));
        assert_eq!(value_after(&args, "--socket-timeout"), Some("30"));
        assert_eq!(value_after(&args, "--sleep-requests"), Some("1"));
        assert_eq!(
            value_after(&args, "--remote-components"),
            Some("ejs:github")
        );
        assert_eq!(value_after(&args, "--audio-format"), Some("mp3"));
        assert_eq!(value_after(&args, "--audio-quality"), Some("320K"));
        assert!(args.contains(&"--extract-audio".to_string()));
        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.contains(&"--no-check-certificate".to_string()));
        assert!(args.contains(&"--force-overwrites".to_string()));
        // Progress is streamed off stdout (the CLI's stand-in for hooks).
        assert!(args.contains(&"--newline".to_string()));
        assert!(args.contains(&"--progress".to_string()));
        assert!(!args.contains(&"--quiet".to_string()));
        // The output template carries the basename and yt-dlp's own ext slot.
        assert_eq!(
            value_after(&args, "--output"),
            Some("/tmp/in-progress/job/Coldplay - Yellow.%(ext)s")
        );
        // The players are listed, and the URL closes the argument list.
        assert_eq!(
            value_after(&args, "--extractor-args"),
            Some("youtube:player_client=tv_samsung,visionos,ios,android,web_embedded,mweb,web,tv")
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://music.youtube.com/watch?v=vid12345678")
        );
    }

    #[test]
    fn original_format_skips_the_conversion() {
        let request = AcquireRequest::new("v", "/tmp/x", "song").with_format("original");
        let args = args_for(&request);
        assert_eq!(value_after(&args, "--format"), Some(DEFAULT_FORMAT));
        assert!(!args.contains(&"--extract-audio".to_string()));
        assert!(value_after(&args, "--audio-format").is_none());
    }

    #[test]
    fn soundcloud_links_keep_their_own_rules() {
        let request = AcquireRequest::new("https://soundcloud.com/artist/track", "/tmp/x", "song")
            .with_format("mp3");
        let args = args_for(&request);
        assert_eq!(value_after(&args, "--format"), Some(SOUNDCLOUD_FORMAT));
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://soundcloud.com/artist/track")
        );
    }

    #[test]
    fn cookies_and_ipv4_are_passed_through() {
        let driver = YtDlpDriver::new()
            .with_force_ipv4(true)
            .with_cookies("/data/cookies.txt")
            .with_cookies_from_browser("chrome", Some("Default".to_string()));
        let request = AcquireRequest::new("v", "/tmp/x", "song");
        let args: Vec<String> = driver
            .download_args(&request)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(value_after(&args, "--source-address"), Some("0.0.0.0"));
        assert_eq!(value_after(&args, "--cookies"), Some("/data/cookies.txt"));
        assert_eq!(
            value_after(&args, "--cookies-from-browser"),
            Some("chrome:Default")
        );
    }

    #[test]
    fn without_player_clients_yt_dlp_chooses() {
        let driver = YtDlpDriver::new().without_player_clients();
        let request = AcquireRequest::new("v", "/tmp/x", "song");
        let args: Vec<String> = driver
            .download_args(&request)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(value_after(&args, "--extractor-args").is_none());
    }

    #[test]
    fn audio_quality_carries_its_unit_only_for_a_bare_number() {
        assert_eq!(audio_quality(""), None);
        assert_eq!(audio_quality("320"), Some("320K".to_string()));
        assert_eq!(audio_quality("128K"), Some("128K".to_string()));
    }

    #[test]
    fn progress_lines_map_onto_the_zero_to_ninety_five_band() {
        assert_eq!(
            progress_from_line("[download]   0.0% of 3.83MiB"),
            Some((0.0, "Downloading"))
        );
        assert_eq!(
            progress_from_line("[download]  50.0% of 3.83MiB at 1.20MiB/s"),
            Some((47.5, "Downloading"))
        );
        // A finished download means the post-processor converts next.
        assert_eq!(
            progress_from_line("[download] 100% of 3.83MiB"),
            Some((96.0, "Converting"))
        );
        assert_eq!(
            progress_from_line("[ExtractAudio] Destination: /tmp/x/song.mp3"),
            None
        );
        assert_eq!(progress_from_line("no percent here"), None);
    }

    #[test]
    fn destination_lines_name_the_written_file() {
        assert_eq!(
            destination_of("[ExtractAudio] Destination: /tmp/job/song.mp3"),
            Some(PathBuf::from("/tmp/job/song.mp3"))
        );
        assert_eq!(
            destination_of("[download] Destination: /tmp/job/song.webm"),
            Some(PathBuf::from("/tmp/job/song.webm"))
        );
        assert_eq!(destination_of("[download] 100% of 3.83MiB"), None);
    }

    #[test]
    fn written_file_is_found_by_the_extraction_report_then_by_name() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-driver-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Nothing yet: the expected name is returned even when absent.
        assert_eq!(
            downloaded_audio(&dir, "song", "mp3", None),
            dir.join("song.mp3")
        );

        // The extraction step's report wins.
        let reported = dir.join("song.mp3");
        std::fs::write(&reported, b"audio").unwrap();
        assert_eq!(
            downloaded_audio(&dir, "song", "mp3", Some(&reported)),
            reported
        );

        // Without a report, the format's own extension is used; with `original`
        // the audio-extension scan finds whatever codec came down.
        assert_eq!(downloaded_audio(&dir, "song", "mp3", None), reported);
        let opus = dir.join("other.opus");
        std::fs::write(&opus, b"audio").unwrap();
        assert_eq!(downloaded_audio(&dir, "other", "original", None), opus);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn video_args_for(request: &VideoRequest) -> Vec<String> {
        driver()
            .video_download_args(request)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_1080p_music_video_asks_for_h264_and_mp4() {
        let request = VideoRequest::new("vid12345678", "/library/Coldplay", "Coldplay - Yellow")
            .with_container("mp4")
            .with_quality("1080");
        let args = video_args_for(&request);

        assert_eq!(
            value_after(&args, "--format"),
            Some(
                "bv*[height<=1080][vcodec^=avc1]+ba[ext=m4a]/b[height<=1080][ext=mp4]/bv*[height<=1080]+ba/b[height<=1080]/b"
            )
        );
        assert!(value_after(&args, "--format-sort").is_none());
        assert_eq!(value_after(&args, "--merge-output-format"), Some("mp4"));
        assert_eq!(
            value_after(&args, "--output"),
            Some("/library/Coldplay/Coldplay - Yellow.%(ext)s")
        );
        // The music video is asked of YouTube itself, not YouTube Music.
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://www.youtube.com/watch?v=vid12345678")
        );
        // The shared resilience knobs are there too.
        assert_eq!(value_after(&args, "--retries"), Some("10"));
        assert!(args.contains(&"--no-playlist".to_string()));
    }

    #[test]
    fn a_taller_music_video_falls_back_to_the_format_sort() {
        let request = VideoRequest::new("vid12345678", "/library", "song")
            .with_container("mkv")
            .with_quality("2160");
        let args = video_args_for(&request);

        assert_eq!(
            value_after(&args, "--format"),
            Some("bv*[height<=2160]+ba[ext=m4a]/bv*[height<=2160]+ba/b[height<=2160]/b")
        );
        assert_eq!(
            value_after(&args, "--format-sort"),
            Some("res,fps,hdr:SDR,vcodec:h264")
        );
        assert_eq!(value_after(&args, "--merge-output-format"), Some("mkv"));
    }

    #[test]
    fn a_best_music_video_has_no_height_cap() {
        let request = VideoRequest::new("vid12345678", "/library", "song").with_quality("best");
        let args = video_args_for(&request);

        assert_eq!(
            value_after(&args, "--format"),
            Some("bv*+ba[ext=m4a]/bv*+ba/b")
        );
        assert_eq!(
            value_after(&args, "--format-sort"),
            Some("res,fps,hdr:SDR,vcodec:h264")
        );
    }

    #[test]
    fn written_video_is_found_by_name_among_the_containers() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-driver-video-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Nothing yet: the first container is named even when absent.
        assert_eq!(
            downloaded_video(&dir, "song-video", None),
            dir.join("song-video.mp4")
        );

        // A merged mkv is found by scanning the containers.
        let merged = dir.join("song-video.mkv");
        std::fs::write(&merged, b"video").unwrap();
        assert_eq!(downloaded_video(&dir, "song-video", None), merged);

        // The file yt-dlp named wins when it is still on disk.
        let named = dir.join("song-video.webm");
        std::fs::write(&named, b"video").unwrap();
        assert_eq!(downloaded_video(&dir, "song-video", Some(&named)), named);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failures_are_classified_by_message() {
        assert_eq!(classify("ERROR: Video unavailable"), FailureKind::Song);
        assert_eq!(classify("age-restricted content"), FailureKind::Song);
        assert_eq!(classify("Getaddrinfo failed"), FailureKind::Network);
        assert_eq!(
            classify("Sign in to confirm you're not a bot"),
            FailureKind::Bot
        );
        assert_eq!(
            classify("Some unexpected yt-dlp breakage"),
            FailureKind::Ytdlp
        );
    }

    #[test]
    fn song_and_network_failures_do_not_move_the_signal() {
        let health = YtdlpHealth::new();
        for _ in 0..20 {
            assert!(health.failure("v", "Video unavailable").is_none());
            assert!(health.failure("v", "timed out").is_none());
        }
        assert_eq!(health.status().streak, 0);
        assert!(!health.broken());
    }

    #[test]
    fn enough_real_failures_over_enough_songs_mark_youtube_failing() {
        let health = YtdlpHealth::new();
        // Three different videos, but only nine failures: not yet.
        for video in ["a", "b", "c"] {
            for _ in 0..3 {
                assert!(health.failure(video, "yt-dlp broke").is_none());
            }
        }
        assert!(!health.broken(), "nine failures is below the threshold");

        // The tenth breaks it.
        let alert = health
            .failure("c", "yt-dlp broke again")
            .expect("the tenth failure raises the signal");
        assert!(!alert.bot);
        assert_eq!(alert.streak, 10);
        assert_eq!(alert.last_error, "yt-dlp broke again");
        assert!(health.broken());

        // Further failures do not re-raise it.
        assert!(health.failure("d", "yt-dlp broke").is_none());
    }

    #[test]
    fn one_song_is_not_enough_even_with_many_failures() {
        let health = YtdlpHealth::new();
        for _ in 0..12 {
            assert!(health.failure("only", "yt-dlp broke").is_none());
        }
        assert!(
            !health.broken(),
            "one video cannot mark the whole provider broken"
        );
    }

    #[test]
    fn a_bot_check_streak_points_at_the_cookies() {
        let health = YtdlpHealth::new();
        let mut alert = None;
        for index in 0..10 {
            alert = health.failure(&format!("v{index}"), "Sign in to confirm you're not a bot");
        }
        let alert = alert.expect("the bot streak raises the signal");
        assert!(alert.bot);
    }

    #[test]
    fn the_first_success_clears_the_signal() {
        let health = YtdlpHealth::new();
        for index in 0..10 {
            health.failure(&format!("v{index}"), "yt-dlp broke");
        }
        assert!(health.broken());
        assert!(health.success(), "the first success reports the recovery");
        assert!(!health.broken());
        assert_eq!(health.status().streak, 0);
        // A second success is no longer a recovery.
        assert!(!health.success());
    }

    #[test]
    fn shorten_collapses_and_trims_the_error() {
        assert_eq!(shorten("Error:  Video   unavailable"), "Video unavailable");
        let long = "x".repeat(400);
        let short = shorten(&long);
        assert_eq!(short.chars().count(), 160);
        assert!(short.ends_with('…'));
    }
}
