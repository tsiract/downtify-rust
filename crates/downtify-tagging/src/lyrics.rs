//! Lyrics providers and the `.lrc` sidecar (`RES-05`, `INT-05`).
//!
//! Three sources, all free and keyless, are walked in the order the user
//! configured: `lrclib` (<https://lrclib.net>), `netease` (NetEase Cloud
//! Music) and `kugou` (Kugou Music). [`fetch`] stops at the first provider
//! with something - with `synced_only`, at the first with time-synced
//! lyrics. The spotdl-era `genius`/`musixmatch`/`azlyrics` names are
//! accepted in saved settings but never fetched from.
//!
//! Ports `downtify/tagging/lyrics.py` and the `song_key` half of
//! `downtify/tagging/lyrics_cache.py`.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use downtify_core::paths::{ResolvedLibraryRoots, resolved};
use downtify_sources::song::Song;

use crate::tags;

/// LRCLIB's base URL.
pub const LRCLIB_BASE: &str = "https://lrclib.net/api";
/// NetEase Cloud Music's keyless API base.
pub const NETEASE_BASE: &str = "https://music.163.com/api";
/// Kugou Music's lyrics service base.
pub const KUGOU_BASE: &str = "https://lyrics.kugou.com";
/// The shared `User-Agent` every provider request carries.
pub const USER_AGENT: &str = "Downtify (https://github.com/henriquesebastiao/downtify)";
/// The per-request timeout, in seconds.
pub const TIMEOUT_SECS: u64 = 10;

/// Implemented providers, in the order they are offered by default.
pub const PROVIDER_ORDER: [&str; 3] = ["lrclib", "netease", "kugou"];
/// Accepted in saved settings, but nothing is fetched from them.
pub const LEGACY_PROVIDERS: [&str; 3] = ["genius", "musixmatch", "azlyrics"];

/// The lyrics tree used when sidecars are not kept beside the audio.
pub const DEFAULT_LYRICS_LRC_DIR: &str = "/data/lyrics";
/// Longest accepted `lyrics_lrc_dir` value.
pub const MAX_LYRICS_LRC_DIR_LEN: usize = 1024;
/// Largest timing shift accepted in one go, in milliseconds.
pub const MAX_LYRICS_SHIFT_MS: i64 = 60_000;

/// NetEase marks instrumentals with this instead of leaving lyrics empty.
const NETEASE_INSTRUMENTAL: &str = "纯音乐";

/// Whether `name` is a provider lyrics are actually fetched from.
pub fn is_supported_provider(name: &str) -> bool {
    PROVIDER_ORDER.contains(&name)
}

/// Lyrics found for a track: the plain words and, when the provider has
/// them, the same words with LRC timestamps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lyrics {
    /// The words without timestamps.
    pub plain: Option<String>,
    /// The LRC text with timestamps.
    pub synced: Option<String>,
}

impl Lyrics {
    /// Whether either form is present.
    pub fn has_any(&self) -> bool {
        self.plain.is_some() || self.synced.is_some()
    }

    /// Whether this is worth keeping: anything at all, or only time-synced
    /// lyrics when `synced_only`.
    pub fn usable(&self, synced_only: bool) -> bool {
        if synced_only {
            self.synced.is_some()
        } else {
            self.has_any()
        }
    }
}

/// Providers a download (and library sync) will try, in order.
///
/// Unknown names are dropped; a list left with nothing but the spotdl-era
/// placeholders falls back to the defaults, since those settings were never
/// asking for "no lyrics". An explicitly empty list, and lyrics being off,
/// both mean none.
pub fn providers_from_settings(download_lyrics: bool, raw: &[String]) -> Vec<String> {
    if !download_lyrics {
        return Vec::new();
    }
    let requested: Vec<String> = raw
        .iter()
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if requested.is_empty() {
        return Vec::new();
    }
    let mut providers: Vec<String> = Vec::new();
    for name in &requested {
        if is_supported_provider(name) && !providers.contains(name) {
            providers.push(name.clone());
        }
    }
    if providers.is_empty() {
        PROVIDER_ORDER
            .iter()
            .map(|name| (*name).to_string())
            .collect()
    } else {
        providers
    }
}

/// A boolean setting out of any saved JSON shape (`coerce_bool`).
///
/// `true`/`false` pass through; the strings Python's `{'1','true','yes','on'}`
/// and `{'0','false','no','off',''}` recognise are read; a number is its
/// truthiness; anything else (and an unrecognised string) takes `default`.
pub fn coerce_bool(value: Option<&Value>, default: bool) -> bool {
    match value {
        None | Some(Value::Null) => default,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => match text.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" | "" => false,
            _ => default,
        },
        Some(Value::Number(number)) => number
            .as_i64()
            .map(|whole| whole != 0)
            .unwrap_or_else(|| number.as_f64().map(|float| float != 0.0).unwrap_or(default)),
        Some(_) => default,
    }
}

/// Remembers, per song and provider, whether lyrics were found.
///
/// The Python cache is SQLite-backed; here it is a trait so the store lives
/// with the persistence layer and the provider walk stays testable.
pub trait LyricsCache: Send + Sync {
    /// True when this provider recently had nothing for this song.
    fn should_skip(&self, key: &str, provider: &str) -> bool;
    /// Record whether `provider` had lyrics for this song.
    fn record(&self, key: &str, provider: &str, found: bool);
}

/// Stable key for a song: its track id, else artist and title.
///
/// Falls back to the text so tracks from YouTube Music, a CSV import or a
/// library pass are cached too. Ports `lyrics_cache.song_key`.
pub fn song_key(song: &Song) -> String {
    let track_id = song.song_id.trim();
    if !track_id.is_empty() {
        return format!("id:{track_id}");
    }
    let artist = cleaned(
        song.artists
            .first()
            .map(String::as_str)
            .unwrap_or(&song.artist),
    );
    let title = cleaned(&song.name);
    if title.is_empty() {
        return String::new();
    }
    format!("text:{artist}|{title}")
}

/// Try each provider in order; return the first successful match.
///
/// With `synced_only`, lyrics without timestamps count as nothing and the
/// next provider is asked. `cache`, when given, skips providers that
/// recently came back empty and records every answer.
pub async fn fetch(
    client: &reqwest::Client,
    song: &Song,
    providers: &[String],
    synced_only: bool,
    cache: Option<&dyn LyricsCache>,
) -> Option<Lyrics> {
    let key = cache.map(|_| song_key(song)).unwrap_or_default();
    for (index, name) in providers.iter().enumerate() {
        if !is_supported_provider(name) {
            continue;
        }
        if cache.is_some_and(|store| store.should_skip(&key, name)) {
            tracing::debug!(provider = %name, "Lyrics: skipping (nothing last time)");
            continue;
        }
        let result = match name.as_str() {
            "lrclib" => fetch_lrclib(client, song).await,
            "netease" => fetch_netease(client, song).await,
            "kugou" => fetch_kugou(client, song).await,
            _ => None,
        };
        let found = result
            .as_ref()
            .is_some_and(|lyrics| lyrics.usable(synced_only));
        if let Some(store) = cache {
            store.record(&key, name, found);
        }
        if found {
            if index != 0 {
                tracing::info!(title = %song.name, provider = %name, "Lyrics found away from the first provider");
            }
            return result;
        }
    }
    None
}

/// A search hit, normalized for [`netease_score`].
struct Candidate {
    name: String,
    artists: Vec<String>,
    /// The length in milliseconds.
    duration: f64,
}

/// How well a search hit matches the song (higher is better, `< 0` rejects).
///
/// Ports `_netease_score`, shared by the NetEase, LRCLIB-search and Kugou
/// walks.
fn netease_score(candidate: &Candidate, title: &str, artist: &str, duration: f64) -> f64 {
    let name = core_title(&candidate.name);
    let wanted_title = core_title(title);
    if name.is_empty() || wanted_title.is_empty() {
        return -1.0;
    }
    let mut score = if name == wanted_title {
        2.0
    } else if wanted_title.contains(&name) || name.contains(&wanted_title) {
        1.0
    } else {
        return -1.0;
    };

    let artists: Vec<String> = candidate.artists.iter().map(|a| normalize(a)).collect();
    let wanted_artist = normalize(artist);
    let artist_matched = !wanted_artist.is_empty()
        && artists.iter().any(|a| {
            *a == wanted_artist || a.contains(&wanted_artist) || wanted_artist.contains(a)
        });
    if artist_matched {
        score += if artists.contains(&wanted_artist) {
            2.0
        } else {
            1.0
        };
    }

    let mut delta = None;
    if duration != 0.0 {
        // The candidate reports milliseconds; `duration` is in seconds.
        let difference = (candidate.duration / 1000.0 - duration).abs();
        delta = Some(difference);
        if difference > 15.0 {
            return -1.0;
        }
        score += (1.0 - difference / 15.0).max(0.0);
    }

    // Services write artists differently, so a name that doesn't line up is
    // only accepted when the title and the length both do.
    if !artist_matched && delta.is_none_or(|difference| difference > 3.0) {
        return -1.0;
    }
    score
}

// ── LRCLIB ───────────────────────────────────────────────────────────

async fn fetch_lrclib(client: &reqwest::Client, song: &Song) -> Option<Lyrics> {
    let title = song.name.trim();
    if title.is_empty() || song.artists.is_empty() {
        return None;
    }
    let mut query: Vec<(&str, String)> = vec![
        ("track_name", title.to_string()),
        ("artist_name", song.artists[0].clone()),
    ];
    let album = song.album_name.trim();
    if !album.is_empty() {
        query.push(("album_name", album.to_string()));
    }
    if song.duration != 0 {
        query.push(("duration", song.duration.to_string()));
    }

    let data = fetch_json(
        client,
        &format!("{LRCLIB_BASE}/get"),
        &query,
        None,
        "lrclib",
    )
    .await?;
    let found = lrclib_lyrics(&data);
    if found.as_ref().is_some_and(|lyrics| lyrics.synced.is_some()) {
        return found;
    }
    // No exact match, or one without timestamps: LRCLIB's search finds the
    // same song filed under a slightly different album or length.
    search_lrclib(client, song).await.or(found)
}

/// The playable lyrics of an LRCLIB response body.
fn lrclib_lyrics(data: &Value) -> Option<Lyrics> {
    let object = data.as_object()?;
    let plain = text_field(object.get("plainLyrics"));
    let synced = text_field(object.get("syncedLyrics"));
    if plain.is_none() && synced.is_none() {
        return None;
    }
    Some(Lyrics { plain, synced })
}

/// The best time-synced hit of LRCLIB's search for the song.
async fn search_lrclib(client: &reqwest::Client, song: &Song) -> Option<Lyrics> {
    let title = song.name.trim();
    let artist = song
        .artists
        .first()
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let data = fetch_json(
        client,
        &format!("{LRCLIB_BASE}/search"),
        &[
            ("track_name", title.to_string()),
            ("artist_name", artist.to_string()),
        ],
        None,
        "lrclib",
    )
    .await?;
    let duration = song.duration as f64;
    let mut best: Option<&Value> = None;
    let mut best_score = 0.0;
    for hit in data.as_array().into_iter().flatten() {
        let Some(synced) = hit.get("syncedLyrics").and_then(Value::as_str) else {
            continue;
        };
        if synced.trim().is_empty() {
            continue;
        }
        let candidate = Candidate {
            name: hit
                .get("trackName")
                .or_else(|| hit.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            artists: vec![
                hit.get("artistName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ],
            duration: hit.get("duration").and_then(Value::as_f64).unwrap_or(0.0) * 1000.0,
        };
        let score = netease_score(&candidate, title, artist, duration);
        if score > best_score {
            best = Some(hit);
            best_score = score;
        }
    }
    best.and_then(lrclib_lyrics)
}

// ── NetEase Cloud Music ──────────────────────────────────────────────

async fn fetch_netease(client: &reqwest::Client, song: &Song) -> Option<Lyrics> {
    let title = song.name.trim();
    let artist = song
        .artists
        .first()
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return None;
    }
    let data = fetch_json(
        client,
        &format!("{NETEASE_BASE}/search/get"),
        &[
            ("s", format!("{artist} {title}").trim().to_string()),
            ("type", "1".to_string()),
            ("limit", "8".to_string()),
            ("offset", "0".to_string()),
        ],
        Some("https://music.163.com/"),
        "netease",
    )
    .await;
    let duration = song.duration as f64;
    let mut best: Option<&Value> = None;
    let mut best_score = 0.0;
    let songs = data
        .as_ref()
        .and_then(|body| body.get("result"))
        .and_then(|result| result.get("songs"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for candidate in &songs {
        let Some(entry) = netease_candidate(candidate) else {
            continue;
        };
        let score = netease_score(&entry, title, artist, duration);
        if score > best_score {
            best = Some(candidate);
            best_score = score;
        }
    }
    let best = best?;

    let lyric_id = best.get("id")?.to_string();
    let lyric = fetch_json(
        client,
        &format!("{NETEASE_BASE}/song/lyric"),
        &[
            ("id", lyric_id.trim_matches('"').to_string()),
            ("lv", "1".to_string()),
            ("kv", "1".to_string()),
            ("tv", "-1".to_string()),
        ],
        Some("https://music.163.com/"),
        "netease",
    )
    .await?;
    if lyric
        .get("nolyric")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || lyric
            .get("uncollected")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return None;
    }
    let text = lyric
        .get("lrc")
        .and_then(|lrc| lrc.get("lyric"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if text.is_empty() || text.contains(NETEASE_INSTRUMENTAL) {
        return None;
    }
    let result = parse_lrc(text);
    result.has_any().then_some(result)
}

/// A NetEase search hit as a scoring [`Candidate`].
fn netease_candidate(value: &Value) -> Option<Candidate> {
    let object = value.as_object()?;
    let artists = object
        .get("artists")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|artist| {
            artist
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    Some(Candidate {
        name: object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        artists,
        duration: object
            .get("duration")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    })
}

// ── Kugou ────────────────────────────────────────────────────────────

async fn fetch_kugou(client: &reqwest::Client, song: &Song) -> Option<Lyrics> {
    let title = song.name.trim();
    let artist = song
        .artists
        .first()
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return None;
    }
    let duration = song.duration as f64;
    let keyword = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} - {title}")
    };
    let data = fetch_json(
        client,
        &format!("{KUGOU_BASE}/search"),
        &[
            ("ver", "1".to_string()),
            ("man", "yes".to_string()),
            ("client", "pc".to_string()),
            ("keyword", keyword),
            (
                "duration",
                if duration != 0.0 {
                    (duration as i64 * 1000).to_string()
                } else {
                    String::new()
                },
            ),
            ("hash", String::new()),
        ],
        None,
        "kugou",
    )
    .await;
    let mut best: Option<&Value> = None;
    let mut best_score = 0.0;
    for hit in data
        .as_ref()
        .and_then(|body| body.get("candidates"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if hit.get("id").is_none() {
            continue;
        }
        let singer = hit.get("singer").and_then(Value::as_str).unwrap_or("");
        let artists = singer
            .split(['、', ',', '&', '/'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        let candidate = Candidate {
            name: hit
                .get("song")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            artists,
            duration: hit.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
        };
        let score = netease_score(&candidate, title, artist, duration);
        if score > best_score {
            best = Some(hit);
            best_score = score;
        }
    }
    let best = best?;
    let id = best.get("id")?;

    let payload = fetch_json(
        client,
        &format!("{KUGOU_BASE}/download"),
        &[
            ("ver", "1".to_string()),
            ("client", "pc".to_string()),
            ("id", id.to_string().trim_matches('"').to_string()),
            (
                "accesskey",
                best.get("accesskey")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
            ("fmt", "lrc".to_string()),
            ("charset", "utf8".to_string()),
        ],
        None,
        "kugou",
    )
    .await?;
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let bytes = decode_base64(content)?;
    let lrc = String::from_utf8_lossy(&bytes);

    // Kugou opens with the song's own "Title - Artist" line.
    let song_name = best.get("song").and_then(Value::as_str).unwrap_or("");
    let singer = best.get("singer").and_then(Value::as_str).unwrap_or("");
    let heading = [
        normalize(&format!("{song_name} - {singer}")),
        normalize(&format!("{singer} - {song_name}")),
    ];
    let kept: Vec<&str> = lrc
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !LRC_TAG.is_match(trimmed)
                && !heading.contains(&normalize(&LRC_LINE.replace(trimmed, "${2}")))
        })
        .collect();
    let result = parse_lrc(&kept.join("\n"));
    result.has_any().then_some(result)
}

/// Decode standard-base64 (accepting the URL-safe alphabet too), or `None`.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(text))
        .ok()
}

// ── LRC text ─────────────────────────────────────────────────────────

/// LRC text to timed lines (synced) and their words (plain).
fn parse_lrc(text: &str) -> Lyrics {
    let mut synced: Vec<String> = Vec::new();
    let mut plain: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (tags, words) = match LRC_LINE.captures(line) {
            Some(captures) => (
                Some(
                    captures
                        .get(1)
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default(),
                ),
                captures
                    .get(2)
                    .map(|m| m.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            ),
            None => (None, line.to_string()),
        };
        if NETEASE_CREDIT.is_match(&words) {
            continue;
        }
        if let Some(tags) = tags {
            synced.push(format!("{tags}{words}"));
        }
        if !words.is_empty() {
            plain.push(words);
        }
    }
    Lyrics {
        plain: non_empty(joined_lines(&plain)),
        synced: non_empty(joined_lines(&synced)),
    }
}

/// True when `text` already carries LRC timestamps.
pub fn looks_like_lrc(text: &str) -> bool {
    !text.is_empty() && LRC_STAMP.is_match(text)
}

/// `synced` with its time tags and header lines removed.
pub fn strip_lrc_timestamps(synced: &str) -> String {
    let cleaned = STRIP_TIMESTAMP.replace_all(synced, "");
    cleaned
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !LRC_TAG.is_match(line))
        .collect::<Vec<_>>()
        .join("\n")
}

// ── Timing adjustment ────────────────────────────────────────────────

/// `text` (LRC) with every line's time moved `offset_ms` later (earlier when
/// negative), stopping at `00:00.00`.
///
/// An `[offset:N]` header is folded into the times and dropped: many players
/// ignore it, so lyrics that rely on it are out of sync there. Ports
/// `shift_lrc`.
pub fn shift_lrc(text: &str, offset_ms: i64) -> String {
    let mut header = 0i64;
    let mut kept: Vec<&str> = Vec::new();
    for line in text.lines() {
        if let Some(captures) = LRC_OFFSET.captures(line) {
            header += captures
                .get(1)
                .and_then(|m| m.as_str().parse::<i64>().ok())
                .unwrap_or(0);
        } else {
            kept.push(line);
        }
    }
    let shift = offset_ms - header;
    kept.iter()
        .map(|line| shift_line(line, shift))
        .collect::<Vec<_>>()
        .join("\n")
}

fn shift_line(line: &str, shift: i64) -> String {
    if shift == 0 {
        return line.to_string();
    }
    let Some(found) = LRC_LEADING_TAGS.captures(line) else {
        return line.to_string();
    };
    let tags = found.get(1).expect("group 1 is required");
    let moved = LRC_TIME.replace_all(tags.as_str(), |caps: &regex::Captures| {
        shift_time_tag(caps, shift)
    });
    format!("{}{}{}", &line[..tags.start()], moved, &line[tags.end()..])
}

fn shift_time_tag(captures: &regex::Captures, shift_ms: i64) -> String {
    let minutes = captures
        .get(1)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .unwrap_or(0);
    let seconds = captures
        .get(2)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .unwrap_or(0);
    let fraction = captures.get(3).map(|m| m.as_str()).unwrap_or("");
    let mut ms = (minutes * 60 + seconds) * 1000;
    if !fraction.is_empty() {
        let padded = format!("{fraction:0<3}");
        ms += padded.parse::<i64>().unwrap_or(0);
    }
    lrc_time(ms + shift_ms, fraction.len() == 3)
}

fn lrc_time(ms: i64, millis: bool) -> String {
    let total = ms.max(0);
    let minutes = total / 60_000;
    let rest = total % 60_000;
    let seconds = rest / 1000;
    let fraction = rest % 1000;
    if millis {
        format!("[{minutes:02}:{seconds:02}.{fraction:03}]")
    } else {
        format!("[{minutes:02}:{seconds:02}.{:02}]", fraction / 10)
    }
}

// ── Sidecar placement ────────────────────────────────────────────────

/// Where a track's `.lrc` sidecar goes and how its path is derived.
#[derive(Debug, Clone)]
pub struct LrcSettings {
    /// Keep the sidecar beside the audio file (`lyrics_lrc_beside`).
    pub beside: bool,
    /// The dedicated lyrics tree used when it isn't beside (`lyrics_lrc_dir`).
    pub dir: PathBuf,
    /// The library roots the sidecar's relative path is derived from.
    pub roots: ResolvedLibraryRoots,
}

/// Where the `.lrc` for `audio` should live given `settings`.
pub fn lrc_sidecar_path(audio: &Path, settings: &LrcSettings) -> PathBuf {
    if settings.beside {
        return audio.with_extension("lrc");
    }
    let stored = settings.roots.stored_for(&resolved(audio));
    settings.dir.join(stored).with_extension("lrc")
}

/// The sidecar path for `audio`: an explicit one when given, else the
/// configured location.
pub fn lrc_path_for(audio: &Path, settings: &LrcSettings, sidecar: Option<&Path>) -> PathBuf {
    match sidecar {
        Some(path) => path.to_path_buf(),
        None => lrc_sidecar_path(audio, settings),
    }
}

/// Possible sidecar locations: the configured destination and beside the file.
pub fn lrc_candidates(audio: &Path, settings: &LrcSettings) -> Vec<PathBuf> {
    let dest = lrc_sidecar_path(audio, settings);
    let beside = audio.with_extension("lrc");
    let mut found = vec![dest.clone()];
    if beside != dest {
        found.push(beside);
    }
    found
}

/// False when `path` (or its folder) cannot be rewritten in place.
///
/// Extra folders mounted read-only still yield tags and a dedicated `.lrc`;
/// they must not be tagged or have leftover sidecars deleted.
pub fn can_mutate_audio(path: &Path) -> bool {
    match path.parent() {
        Some(parent) if !is_writable(parent) => return false,
        None => return false,
        _ => {}
    }
    !path.exists() || is_writable(path)
}

#[cfg(unix)]
fn is_writable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o200 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_writable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| !meta.permissions().readonly())
        .unwrap_or(false)
}

/// Normalise a `lyrics_lrc_dir` setting: an absolute tree that is not inside
/// a music folder, else the default. Ports `sanitize_lyrics_lrc_dir`.
pub fn sanitize_lyrics_lrc_dir(
    raw: &str,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> String {
    let text = raw.trim();
    if text.is_empty() || text.len() > MAX_LYRICS_LRC_DIR_LEN {
        return DEFAULT_LYRICS_LRC_DIR.to_string();
    }
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return DEFAULT_LYRICS_LRC_DIR.to_string();
    }
    let resolved_dir = resolved(&path);
    if resolved_dir.parent().is_none() || resolved_dir.components().count() < 2 {
        return DEFAULT_LYRICS_LRC_DIR.to_string();
    }
    let mut forbidden: Vec<PathBuf> = vec![download_dir.to_path_buf()];
    if let Some(slskd) = slskd_dir {
        forbidden.push(slskd.to_path_buf());
    }
    forbidden.extend(extra_dirs.iter().cloned());
    for root in forbidden {
        if resolved_dir.starts_with(resolved(&root)) {
            return DEFAULT_LYRICS_LRC_DIR.to_string();
        }
    }
    text.to_string()
}

/// Put the sidecar at the configured location.
///
/// Returns `present` (already there), `copied` (moved from the other place)
/// or `missing` (nothing to copy). Ports `relocate_lrc_sidecar`.
pub fn relocate_lrc_sidecar(audio: &Path, settings: &LrcSettings) -> &'static str {
    let dest = lrc_sidecar_path(audio, settings);
    if dest.is_file() && dest.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        unlink_other_lrc(audio, settings, &dest);
        return "present";
    }
    for candidate in lrc_candidates(audio, settings) {
        if candidate == dest || !candidate.is_file() {
            continue;
        }
        let Some(text) = std::fs::read_to_string(&candidate)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        if let Some(parent) = dest.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(path = %dest.display(), %error, "Could not create the lyrics folder");
            continue;
        }
        if let Err(error) = std::fs::write(&dest, text) {
            tracing::warn!(path = %dest.display(), %error, "Could not write LRC sidecar");
            continue;
        }
        unlink_other_lrc(audio, settings, &dest);
        return "copied";
    }
    "missing"
}

fn unlink_other_lrc(audio: &Path, settings: &LrcSettings, dest: &Path) {
    for leftover in lrc_candidates(audio, settings) {
        if leftover == dest || !leftover.exists() {
            continue;
        }
        if !can_mutate_audio(&leftover) {
            tracing::debug!(path = %leftover.display(), "Leaving LRC on a read-only tree");
            continue;
        }
        if let Err(error) = std::fs::remove_file(&leftover) {
            tracing::debug!(path = %leftover.display(), %error, "Could not remove an old LRC sidecar");
        }
    }
}

/// The `.lrc` text at `sidecar`, trimmed, or empty.
pub fn read_sidecar(sidecar: &Path) -> String {
    if !sidecar.is_file() {
        return String::new();
    }
    match std::fs::read_to_string(sidecar) {
        Ok(text) => text.trim().to_string(),
        Err(error) => {
            tracing::warn!(path = %sidecar.display(), %error, "Could not read an LRC sidecar");
            String::new()
        }
    }
}

/// Embed plain lyrics and write a `.lrc` sidecar when they are synced.
///
/// With `embed_synced` (the `lyrics_synced_only` setting), the tag gets the
/// time-synced LRC text instead, so players that only read the file's own
/// tags show synced lyrics too. Ports `write_to_file`.
pub fn write_to_file(
    path: &Path,
    lyrics: &Lyrics,
    settings: &LrcSettings,
    sidecar: Option<&Path>,
    embed_synced: bool,
) -> crate::Result<()> {
    if !path.exists() || !lyrics.has_any() {
        return Ok(());
    }

    if let Some(synced) = lyrics.synced.as_deref() {
        let dest = lrc_path_for(path, settings, sidecar);
        let written = dest
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|()| std::fs::write(&dest, synced));
        match written {
            Ok(()) => unlink_other_lrc(path, settings, &dest),
            Err(error) => {
                tracing::warn!(path = %dest.display(), %error, "Could not write LRC sidecar");
            }
        }
    }

    let text = if embed_synced {
        lyrics.synced.clone()
    } else {
        lyrics
            .plain
            .clone()
            .or_else(|| lyrics.synced.as_deref().map(strip_lrc_timestamps))
    };
    let Some(text) = non_empty(text.unwrap_or_default()) else {
        return Ok(());
    };
    if !can_mutate_audio(path) {
        tracing::debug!(path = %path.display(), "Skipping lyrics embed in a read-only file");
        return Ok(());
    }
    tags::embed_lyrics_text(path, &text)
}

/// Move the time-synced lyrics saved with `path` by `offset_ms`.
///
/// Rewrites the `.lrc` sidecar the player reads and, when the file's tags
/// hold time-synced lyrics too (LRC text), those - unless the audio is
/// read-only. Returns what changed (`"sidecar"`, `"tags"`). Ports
/// `shift_track_lyrics`.
pub fn shift_track_lyrics(
    path: &Path,
    settings: &LrcSettings,
    offset_ms: i64,
) -> crate::Result<Vec<&'static str>> {
    let mut changed: Vec<&'static str> = Vec::new();
    for sidecar in lrc_candidates(path, settings) {
        let text = read_sidecar(&sidecar);
        if text.is_empty() {
            continue;
        }
        std::fs::write(&sidecar, shift_lrc(&text, offset_ms))
            .map_err(|error| crate::TaggingError::io(&sidecar, error))?;
        changed.push("sidecar");
        break;
    }

    if !can_mutate_audio(path) {
        return Ok(changed);
    }
    let embedded = embedded_lyrics(path);
    if looks_like_lrc(&embedded) {
        tags::embed_lyrics_text(path, &shift_lrc(&embedded, offset_ms))?;
        changed.push("tags");
    }
    Ok(changed)
}

/// The plain lyrics embedded in the file's own tags (USLT / `©lyr` / the
/// Vorbis `LYRICS` comment), or empty.
pub fn embedded_lyrics(path: &Path) -> String {
    use lofty::file::TaggedFileExt;
    use lofty::tag::ItemKey;
    match lofty::read_from_path(path) {
        Ok(tagged) => tagged
            .tags()
            .iter()
            .find_map(|tag| tag.get_string(&ItemKey::Lyrics).map(str::to_string))
            .unwrap_or_default(),
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "Could not read embedded lyrics");
            String::new()
        }
    }
}

/// Time-synced lyrics in the file's own tags, as LRC text: lyrics text with
/// LRC timestamps (as files shared over Soulseek or tagged by other apps
/// often carry). Empty when the tags hold only plain lyrics.
pub fn embedded_synced_text(path: &Path, embedded: Option<&str>) -> String {
    let text = match embedded {
        Some(text) => text.to_string(),
        None => embedded_lyrics(path),
    };
    if looks_like_lrc(&text) {
        text
    } else {
        String::new()
    }
}

/// Whether a track already has time-synced lyrics: a `.lrc` sidecar (beside
/// it or in the lyrics folder) or synced lyrics in its tags.
pub fn has_synced_lyrics(path: &Path, settings: &LrcSettings) -> bool {
    if lrc_candidates(path, settings)
        .iter()
        .any(|sidecar| !read_sidecar(sidecar).is_empty())
    {
        return true;
    }
    !embedded_synced_text(path, None).is_empty()
}

/// The lyrics saved with a downloaded track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackLyrics {
    /// The LRC text of the sidecar, or the synced lyrics in the tags.
    pub synced: String,
    /// The text embedded in the file's tags, timestamps removed.
    pub plain: String,
}

/// Lyrics saved with a downloaded track (`GET /lyrics`).
///
/// With `raw`, `synced` is the sidecar only and `plain` the tag's text
/// exactly as stored. Ports `read_track_lyrics`.
pub fn read_track_lyrics(path: &Path, settings: &LrcSettings, raw: bool) -> TrackLyrics {
    let mut synced = String::new();
    for sidecar in lrc_candidates(path, settings) {
        synced = read_sidecar(&sidecar);
        if !synced.is_empty() {
            break;
        }
    }
    let plain = embedded_lyrics(path);
    if raw {
        return TrackLyrics { synced, plain };
    }
    if synced.is_empty() {
        synced = embedded_synced_text(path, Some(&plain));
    }
    let plain = if looks_like_lrc(&plain) {
        let stripped = strip_lrc_timestamps(&plain);
        if stripped.is_empty() { plain } else { stripped }
    } else {
        plain
    };
    TrackLyrics { synced, plain }
}

// ── Shared helpers ───────────────────────────────────────────────────

async fn fetch_json(
    client: &reqwest::Client,
    url: &str,
    query: &[(&str, String)],
    referer: Option<&str>,
    provider: &str,
) -> Option<Value> {
    let mut request = client
        .get(url)
        .query(query)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(Duration::from_secs(TIMEOUT_SECS));
    if let Some(referer) = referer {
        request = request.header(reqwest::header::REFERER, referer);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, provider, "Lyrics request failed");
            return None;
        }
    };
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return None;
    }
    if !status.is_success() {
        tracing::warn!(%status, provider, "Lyrics provider returned a non-200 response");
        return None;
    }
    response.json::<Value>().await.ok()
}

/// A trimmed non-empty string field, or `None`.
fn text_field(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn non_empty(text: String) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Join lines with `\n`, trimming the result.
fn joined_lines(lines: &[String]) -> String {
    lines.join("\n").trim().to_string()
}

/// NFKC-normalised, case-folded, trimmed text (the cache key's cleaner).
fn cleaned(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    text.nfkc().collect::<String>().trim().to_lowercase()
}

/// NFKC-normalised, case-folded text with non-word runs replaced by spaces
/// (the matcher's cleaner). Ports `_normalize`.
fn normalize(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let folded: String = text.nfkc().collect::<String>().to_lowercase();
    let replaced: String = folded
        .chars()
        .map(|c| {
            if c == '_' || c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    replaced.trim().to_string()
}

/// Title without the bracketed extras services add or drop. Ports
/// `_core_title`.
fn core_title(text: &str) -> String {
    let normalized = normalize(text);
    let stripped = BRACKETED.replace_all(&normalized, " ");
    WHITESPACE.replace_all(&stripped, " ").trim().to_string()
}

static LRC_STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\d{1,2}:\d{2}").unwrap());
static STRIP_TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\d{1,2}:\d{2}(?:\.\d{1,3})?\]").unwrap());
static LRC_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^((?:\[\d{1,3}:\d{2}(?:[.:]\d{1,3})?\])+)(.*)$").unwrap());
static LRC_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\[[a-z#]+:[^\]]*\]$").unwrap());
static NETEASE_CREDIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(作词|作曲|编曲|制作人|录音|混音|母带|监制|出品|发行|词|曲|lyricist|composer|arranger|producer|mixing|mastering|written by|lyrics by|music by|composed by|produced by)\s*[:：]",
    )
    .unwrap()
});
static LRC_LEADING_TAGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*((?:\[\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?\])+)").unwrap());
static LRC_TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]").unwrap());
static LRC_OFFSET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*\[offset:\s*([+-]?\d+)\s*\]\s*$").unwrap());
static BRACKETED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(\[][^)\]]*[)\]]").unwrap());
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artist: &str, seconds: i64) -> Song {
        Song {
            name: title.to_string(),
            artists: vec![artist.to_string()],
            duration: seconds,
            ..Song::default()
        }
    }

    #[test]
    fn providers_from_settings_walks_to_the_defaults_for_legacy_only() {
        // Lyrics off, and an empty list, both mean none.
        assert!(providers_from_settings(false, &["lrclib".to_string()]).is_empty());
        assert!(providers_from_settings(true, &[]).is_empty());
        // Only legacy placeholders fall back to the defaults.
        let legacy = ["genius".to_string(), "musixmatch".to_string()];
        assert_eq!(
            providers_from_settings(true, &legacy),
            vec!["lrclib", "netease", "kugou"]
        );
        // Unknown names are dropped, duplicates collapse, order is kept.
        let mixed = [
            "kugou".to_string(),
            "spotify".to_string(),
            "lrclib".to_string(),
            "kugou".to_string(),
        ];
        assert_eq!(
            providers_from_settings(true, &mixed),
            vec!["kugou", "lrclib"]
        );
    }

    #[test]
    fn song_key_prefers_the_id_then_falls_back_to_text() {
        let mut with_id = song("The Wind", "Renata", 0);
        with_id.song_id = "abc123".to_string();
        assert_eq!(song_key(&with_id), "id:abc123");
        assert_eq!(
            song_key(&song("The Wind", "Renata", 0)),
            "text:renata|the wind"
        );
        assert_eq!(song_key(&Song::default()), "");
    }

    #[test]
    fn netease_score_rewards_a_matching_artist_and_length() {
        let candidate = Candidate {
            name: "The Wind".to_string(),
            artists: vec!["Renata".to_string()],
            duration: 185_000.0,
        };
        let score = netease_score(&candidate, "The Wind", "Renata", 185.0);
        assert!(score >= 4.0, "expected a strong score, got {score}");
        // A different title is rejected outright.
        assert!(netease_score(&candidate, "Something Else", "Renata", 185.0) < 0.0);
        // A wrong artist is only accepted when the length also lines up.
        assert!(netease_score(&candidate, "The Wind", "Other", 185.0) > 0.0);
        assert!(netease_score(&candidate, "The Wind", "Other", 260.0) < 0.0);
    }

    #[test]
    fn core_title_folds_width_case_and_whitespace() {
        // NFKC folds the full-width brackets to spaces before the title is
        // read, so the width is lost but the words stay.
        assert_eq!(core_title("起风了（The Wind）"), "起风了 the wind");
        assert_eq!(core_title("  Song   (Remastered) "), "song remastered");
    }

    #[test]
    fn parse_lrc_splits_timed_lines_from_their_words() {
        let text = "[00:12.34]First line\n[00:20.00]Second line\n";
        let lyrics = parse_lrc(text);
        assert_eq!(
            lyrics.synced.as_deref(),
            Some("[00:12.34]First line\n[00:20.00]Second line")
        );
        assert_eq!(lyrics.plain.as_deref(), Some("First line\nSecond line"));
    }

    #[test]
    fn parse_lrc_drops_the_netease_credit_lines() {
        let lyrics = parse_lrc("作词 : Someone\n[00:01.00]Real words");
        assert_eq!(lyrics.plain.as_deref(), Some("Real words"));
    }

    #[test]
    fn looks_like_lrc_and_strip_remove_the_time_tags() {
        assert!(looks_like_lrc("[00:01.00]Words"));
        assert!(!looks_like_lrc("just words"));
        assert_eq!(
            strip_lrc_timestamps("[ti:Title]\n[00:01.00]Words\n[00:02.00]More"),
            "Words\nMore"
        );
    }

    #[test]
    fn shift_lrc_moves_the_times_and_folds_the_offset_header() {
        let shifted = shift_lrc("[00:10.00]Words", 5_000);
        assert_eq!(shifted, "[00:15.00]Words");
        // An [offset:N] header is baked into the times (as a subtraction, the
        // direction players apply it) and dropped.
        let folded = shift_lrc("[offset:500]\n[00:10.00]Words", 0);
        assert_eq!(folded, "[00:09.50]Words");
        // Shifts clamp at zero rather than going negative.
        assert_eq!(shift_lrc("[00:01.00]Words", -60_000), "[00:00.00]Words");
        // Millisecond precision is preserved when the source had it.
        assert_eq!(shift_lrc("[00:10.500]Words", 1_000), "[00:11.500]Words");
    }

    #[test]
    fn shift_lrc_leaves_a_zero_shift_untouched() {
        let text = "[00:10.00]Words";
        assert_eq!(shift_lrc(text, 0), text);
    }

    // ---- `tests/test_lyrics_offset.py` (mirror) ----

    #[test]
    fn moves_every_line_later_and_keeps_the_header() {
        // Mirrors `test_moves_every_line_later`: the `[ti:…]` header is left
        // alone while every timed line moves.
        let lrc = "[ti:Harbor Lights]\n[00:12.00]The harbor lights are blinking out\n[00:15.50]One by one";
        assert_eq!(
            shift_lrc(lrc, 1500),
            "[ti:Harbor Lights]\n[00:13.50]The harbor lights are blinking out\n[00:17.00]One by one"
        );
    }

    #[test]
    fn moves_lines_sooner_and_stops_at_zero() {
        // Mirrors `test_moves_lines_sooner_and_stops_at_zero`.
        assert_eq!(
            shift_lrc("[00:00.40]Intro\n[01:00.00]Verse", -500),
            "[00:00.00]Intro\n[00:59.50]Verse"
        );
    }

    #[test]
    fn crosses_minutes_and_keeps_millisecond_precision() {
        // Mirrors `test_crosses_minutes_and_keeps_millisecond_precision`.
        assert_eq!(shift_lrc("[00:59.950]Chorus", 100), "[01:00.050]Chorus");
    }

    #[test]
    fn shifts_only_the_leading_tags_of_a_repeated_line() {
        // Mirrors `test_shifts_every_tag_of_a_repeated_line_only`: the two
        // leading timestamps move; the one mid-line does not.
        assert_eq!(
            shift_lrc("[00:10.00][00:40.00]Chorus at [00:10.00] sharp", 1000),
            "[00:11.00][00:41.00]Chorus at [00:10.00] sharp"
        );
    }

    #[test]
    fn folds_the_offset_header_into_the_times() {
        // Mirrors `test_folds_the_offset_header_into_the_times`.
        assert_eq!(
            shift_lrc("[offset:+500]\n[00:10.00]Line", 0),
            "[00:09.50]Line"
        );
        assert_eq!(
            shift_lrc("[offset:+500]\n[00:10.00]Line", 200),
            "[00:09.70]Line"
        );
    }

    #[test]
    fn short_timestamps_are_read() {
        // Mirrors `test_short_timestamps_are_read`: `[1:05]` gains the
        // centiseconds the shift introduces.
        assert_eq!(shift_lrc("[1:05]Line", 250), "[01:05.25]Line");
    }

    #[test]
    fn lrc_sidecar_path_honours_beside_and_the_lyrics_tree() {
        let roots = ResolvedLibraryRoots::from_dirs(Path::new("/music"), None, &[]);
        let beside = LrcSettings {
            beside: true,
            dir: PathBuf::from("/data/lyrics"),
            roots: roots.clone(),
        };
        let audio = Path::new("/music/Artist/Album/Song.mp3");
        assert_eq!(
            lrc_sidecar_path(audio, &beside),
            Path::new("/music/Artist/Album/Song.lrc")
        );

        let tree = LrcSettings {
            beside: false,
            dir: PathBuf::from("/data/lyrics"),
            roots,
        };
        assert_eq!(
            lrc_sidecar_path(audio, &tree),
            Path::new("/data/lyrics/Artist/Album/Song.lrc")
        );
    }

    #[test]
    fn sanitize_lyrics_lrc_dir_rejects_music_folders() {
        // Mirrors `test_sanitize_rejects_dir_inside_downloads` and
        // `test_sanitize_keeps_dir_outside_music_trees`.
        let download = Path::new("/music");
        let extra = PathBuf::from("/collection");
        // A relative path, and one inside the music folder, both reset.
        assert_eq!(
            sanitize_lyrics_lrc_dir("relative/dir", download, None, &[]),
            DEFAULT_LYRICS_LRC_DIR
        );
        assert_eq!(
            sanitize_lyrics_lrc_dir("/music/lyrics", download, None, &[]),
            DEFAULT_LYRICS_LRC_DIR
        );
        // A separate absolute tree is kept, extra library folders and all.
        assert_eq!(
            sanitize_lyrics_lrc_dir("/data/lyrics", download, None, std::slice::from_ref(&extra)),
            "/data/lyrics"
        );
        // One inside an extra library folder is refused like the main tree.
        assert_eq!(
            sanitize_lyrics_lrc_dir("/collection/lyrics", download, None, &[extra]),
            DEFAULT_LYRICS_LRC_DIR
        );
    }

    #[test]
    fn lrc_sidecar_path_uses_the_external_folder_prefix() {
        // Mirrors `test_sidecar_path_extra_folder`: a track under an extra
        // library folder keys as `ext/<id>/…`, not a `..`-relative path.
        let extra = PathBuf::from("/collection");
        let roots = ResolvedLibraryRoots::from_dirs(
            Path::new("/downloads"),
            None,
            std::slice::from_ref(&extra),
        );
        let settings = LrcSettings {
            beside: false,
            dir: PathBuf::from("/data/lyrics"),
            roots,
        };
        let expected = PathBuf::from(format!(
            "/data/lyrics/ext/{}/Song.lrc",
            downtify_core::paths::extra_dir_id(&extra)
        ));
        assert_eq!(
            lrc_sidecar_path(Path::new("/collection/Song.mp3"), &settings),
            expected
        );
    }
}
