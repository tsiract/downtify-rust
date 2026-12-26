//! The `navidrome_ratings` integration (`API-16`, `API-36`): the star scale and
//! the options a Deezer star-rating run takes, the repeat-schedule rule, and
//! the walk that rates the Navidrome library from Deezer.
//!
//! Ports `downtify/integrations/navidrome_ratings.py`. The star scale and the
//! options come from dztnr (https://github.com/scatolo/dztnr), itself a fork of
//! sptnr (https://github.com/krestaino/sptnr) — MIT, Copyright (c) 2024 Kevin
//! Restaino.
//!
//! The walk talks to Navidrome through the [`RatingClient`] seam and to Deezer
//! through [`DeezerLookup`], so the engine is pure and offline-testable.
//! [`crate::navidrome::NavidromeClient`] and [`DeezerClient`] are the real
//! clients; the HTTP route is the rest of the slice.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Map, Value, json};

use crate::integration_check::encode_query;
use crate::navidrome::SubsonicError;
use crate::settings_service::{truthy, value_str};

/// Subsonic error code for "not found" (a song or album removed mid-run).
pub const SUBSONIC_NOT_FOUND: i64 = 70;

/// Deezer error codes worth a retry: quota exceeded, service busy.
pub const DEEZER_RETRY_CODES: [i64; 2] = [4, 700];

/// Repeat choice -> days between runs (`REPEAT_DAYS`).
pub const REPEAT_DAYS: [(&str, i64); 4] =
    [("off", 0), ("daily", 1), ("weekly", 7), ("monthly", 30)];
/// How a song's Deezer rank is turned into stars (`GRADINGS`).
pub const GRADINGS: [&str; 3] = ["absolute", "artist", "album"];

/// Seconds to wait between Deezer calls.
pub const DEEZER_PAUSE: f64 = 0.2;
/// Seconds to wait before each retry of a failed Deezer call. A blip on a big
/// library used to end the whole run after one retry; now Deezer gets about
/// four minutes to answer again before the run gives up.
pub const RETRY_PAUSES: [f64; 5] = [5.0, 15.0, 30.0, 60.0, 120.0];
/// After this many Deezer calls, rest for [`BATCH_PAUSE`] seconds: long runs go
/// in small batches, well under Deezer's 50 calls per 5 seconds.
pub const BATCH_SIZE: i64 = 100;
/// See [`BATCH_SIZE`].
pub const BATCH_PAUSE: f64 = 10.0;
/// Longest single sleep, so Stop is noticed during a long wait.
const WAIT_STEP: f64 = 5.0;

/// A failed run is retried after this long, whatever the repeat is.
pub const RETRY_AFTER_FAILURE_HOURS: i64 = 6;

/// How many songs a preview lists.
pub const EXAMPLES: usize = 500;

const DEEZER_API: &str = "https://api.deezer.com";

/// A tiny request Deezer always answers. When one lookup keeps failing, this
/// tells "Deezer is down" (stop the run) from "Deezer can't answer this one"
/// (skip it and go on).
pub const DEEZER_PROBE_URL: &str = "https://api.deezer.com/genre/0";

/// Why a song was skipped: it already had stars (with "skip rated"), it is
/// starred (with "skip starred"), an earlier run that was cut off had already
/// done its album, or it left the library during the run.
pub const SKIP_REASONS: [&str; 4] = ["already_rated", "starred", "resumed", "removed"];

/// The options a rating run takes, with their defaults (`DEFAULTS`).
pub fn defaults() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("repeat".into(), json!("off"));
    map.insert("skip_rated".into(), json!(true));
    map.insert("skip_starred".into(), json!(false));
    map.insert("grading".into(), json!("absolute"));
    map
}

/// A string option kept only when it is one of `allowed`, else `default`.
fn known_text(data: &Map<String, Value>, key: &str, allowed: &[&str], default: &str) -> String {
    match data.get(key) {
        Some(Value::String(text)) if allowed.contains(&text.as_str()) => text.clone(),
        _ => default.to_string(),
    }
}

/// A flag that falls back to `default` when the key is missing
/// (`bool(data.get(key, default))`).
fn flag(data: &Map<String, Value>, key: &str, default: bool) -> bool {
    data.get(key).map(truthy).unwrap_or(default)
}

/// The known options as a map (`navidrome_ratings.effective_settings`): anything
/// missing or invalid falls back to its default.
fn effective_map(raw: &Value) -> Map<String, Value> {
    let data: Map<String, Value> = match raw {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    let mut out = Map::new();
    out.insert(
        "repeat".into(),
        json!(known_text(
            &data,
            "repeat",
            &REPEAT_DAYS.map(|(name, _)| name),
            "off"
        )),
    );
    out.insert("skip_rated".into(), json!(flag(&data, "skip_rated", true)));
    out.insert(
        "skip_starred".into(),
        json!(flag(&data, "skip_starred", false)),
    );
    out.insert(
        "grading".into(),
        json!(known_text(&data, "grading", &GRADINGS, "absolute")),
    );
    out
}

/// A fresh dict holding exactly the known options; anything missing or invalid
/// falls back to its default (`navidrome_ratings.effective_settings`).
pub fn effective_settings(raw: &Value) -> Value {
    Value::Object(effective_map(raw))
}

/// Stars for a Deezer rank (dztnr's `get_rating_from_rank`).
pub fn stars_from_rank(rank: i64) -> i64 {
    if rank < 10_000 {
        0
    } else if rank < 100_000 {
        1
    } else if rank < 300_000 {
        2
    } else if rank < 600_000 {
        3
    } else if rank < 850_000 {
        4
    } else {
        5
    }
}

/// Stars for a rank relative to the highest one (dztnr's
/// `get_rating_from_relative_rank`).
pub fn stars_from_relative_rank(rank: i64, top: Option<i64>) -> i64 {
    let Some(top) = top else {
        return 0;
    };
    if rank <= 0 || top <= 0 {
        return 0;
    }
    let ratio = rank as f64 / top as f64;
    if ratio >= 0.80 {
        5
    } else if ratio >= 0.60 {
        4
    } else if ratio >= 0.40 {
        3
    } else if ratio >= 0.20 {
        2
    } else {
        1
    }
}

/// The Unix epoch (1970-01-01T00:00:00Z): "due now".
fn epoch() -> DateTime<Utc> {
    DateTime::from_timestamp(0, 0).expect("the epoch is a valid instant")
}

/// The run's start instant from `last_rating_run['started_at']`, or `None`
/// (`_started_at`): a missing or unparsable value reads as "no last run". A
/// naive timestamp is taken as UTC; any offset is converted to UTC.
fn started_at(last_rating_run: &Value) -> Option<DateTime<Utc>> {
    let started = last_rating_run.get("started_at")?.as_str()?;
    if let Ok(parsed) = DateTime::parse_from_rfc3339(started) {
        return Some(parsed.with_timezone(&Utc));
    }
    // `datetime.fromisoformat` also accepts a naive timestamp; chrono's RFC 3339
    // parser does not, so a bare timestamp is read as UTC (Python's
    // `replace(tzinfo=utc)`).
    let with_zone = format!("{started}+00:00");
    DateTime::parse_from_rfc3339(&with_zone)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

/// When the next scheduled run is due, as an aware UTC datetime
/// (`next_run_at`). `None` when repeat is off. The Unix epoch (so, due now) when
/// there is no usable last run. A failed run is retried after
/// [`RETRY_AFTER_FAILURE_HOURS`], one a restart cut off right away, any other
/// after the repeat interval.
pub fn next_run_at(settings: &Value, last_rating_run: Option<&Value>) -> Option<DateTime<Utc>> {
    let repeat = settings.get("repeat").and_then(Value::as_str).unwrap_or("");
    let days = REPEAT_DAYS
        .iter()
        .find(|(name, _)| *name == repeat)
        .map(|(_, days)| *days)
        .unwrap_or(0);
    if days == 0 {
        return None;
    }
    let last = last_rating_run.unwrap_or(&Value::Null);
    let Some(started) = started_at(last) else {
        return Some(epoch());
    };
    match last.get("state").and_then(Value::as_str) {
        Some("failed") => Some(started + ChronoDuration::hours(RETRY_AFTER_FAILURE_HOURS)),
        // Cut off by a restart (a run still "running" is one that never got to
        // say how it ended): carry on now, from where it was.
        Some("running") | Some("interrupted") => Some(started),
        _ => Some(started + ChronoDuration::days(days)),
    }
}

/// *text* without what can't go in a URL (`sendable`). In Python this drops a
/// lone surrogate left by a broken emoji in a tag; a Rust `&str` is always
/// valid UTF-8, so nothing needs dropping and this is the identity — kept for
/// parity with the Python surface.
pub fn sendable(text: &str) -> &str {
    text
}

/// Deezer failed twice in a row; the run cannot go on (`DeezerUnavailable`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeezerUnavailable {
    pub message: String,
}

impl fmt::Display for DeezerUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DeezerUnavailable {}

/// How a Deezer lookup failed (`deezer.DeezerRefused` vs a plain `ValueError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeezerError {
    /// Deezer answered with an `error` object carrying its own code: the retry
    /// codes ([`DEEZER_RETRY_CODES`]) are tried again, any other code is final
    /// for that item.
    Refused { code: i64, message: String },
    /// Any other failure: a transport error, an unreadable body, etc.
    Failed { message: String },
}

impl fmt::Display for DeezerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeezerError::Refused { message, .. } | DeezerError::Failed { message } => {
                f.write_str(message)
            }
        }
    }
}

/// The Navidrome client the run walks (`NavidromeClient`): the Subsonic calls
/// the rating walk makes. A `SubsonicError` is returned unchanged.
pub trait RatingClient {
    /// Every artist (`artists`): rows with `id` and `name`.
    fn artists(&self) -> Result<Vec<Value>, SubsonicError>;
    /// An artist's albums (`artist_albums`): rows with `id`, `name`,
    /// `song_count`.
    fn artist_albums(&self, artist_id: &str) -> Result<Vec<Value>, SubsonicError>;
    /// One album with its songs (`album`): `id`, `name`, `artist`, `songs`.
    fn album(&self, album_id: &str) -> Result<Value, SubsonicError>;
    /// Star a song (`set_rating`).
    fn set_rating(&self, song_id: &str, rating: i64) -> Result<(), SubsonicError>;
}

/// The Deezer lookups the run makes (`deezer._get_json`).
pub trait DeezerLookup {
    /// A Deezer GET, or the reason it failed.
    fn get_json(&self, url: &str, params: &Map<String, Value>) -> Result<Value, DeezerError>;
}

/// What a transport failure becomes (`ValueError('Could not reach Deezer')`).
const COULD_NOT_REACH_DEEZER: &str = "Could not reach Deezer";
/// How long one Deezer call may take (`_TIMEOUT`).
const DEEZER_TIMEOUT: u64 = 10;

/// The real Deezer lookup (`metadata/deezer.py::_get_json`): a blocking GET
/// whose `200` body may still be an `error` object rather than data.
///
/// Python creates a fresh `httpx` client per request; here one blocking
/// `reqwest` client is built on first use and reused. The run happens inside
/// `tokio::task::spawn_blocking`, so the blocking client never runs on the
/// runtime's own threads.
pub struct DeezerClient {
    http: OnceLock<reqwest::blocking::Client>,
}

impl DeezerClient {
    /// A lookup with its own blocking client, built on first use.
    pub fn new() -> Self {
        DeezerClient {
            http: OnceLock::new(),
        }
    }

    /// The blocking HTTP client, built on first use.
    fn http(&self) -> &reqwest::blocking::Client {
        self.http.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(DEEZER_TIMEOUT))
                .build()
                .unwrap_or_else(|_| reqwest::blocking::Client::new())
        })
    }
}

impl Default for DeezerClient {
    fn default() -> Self {
        Self::new()
    }
}

impl DeezerLookup for DeezerClient {
    /// A Deezer REST GET, or the reason it failed.
    ///
    /// Anything that stops the request from completing, or any body that is not
    /// an object, is [`DeezerError::Failed`]; a `200` carrying an `error` object
    /// is [`DeezerError::Refused`] with Deezer's own code, the shape the retry
    /// logic reads (codes [`DEEZER_RETRY_CODES`] are tried again).
    fn get_json(&self, url: &str, params: &Map<String, Value>) -> Result<Value, DeezerError> {
        let target = if params.is_empty() {
            url.to_string()
        } else {
            let query: Vec<(String, String)> = params
                .iter()
                .map(|(key, value)| (key.clone(), value_str(value)))
                .collect();
            format!("{url}?{}", encode_query(&query))
        };
        let unreachable = || DeezerError::Failed {
            message: COULD_NOT_REACH_DEEZER.to_string(),
        };
        let response = self.http().get(&target).send().map_err(|_| unreachable())?;
        if !response.status().is_success() {
            return Err(unreachable());
        }
        let data: Value = response.json().map_err(|_| unreachable())?;
        let Value::Object(map) = &data else {
            return Err(DeezerError::Failed {
                message: "Deezer sent an unexpected answer".to_string(),
            });
        };
        if map.get("error").map(truthy).unwrap_or(false) {
            let code = match map.get("error") {
                Some(Value::Object(error)) => {
                    error.get("code").and_then(Value::as_i64).unwrap_or(0)
                }
                _ => 0,
            };
            return Err(DeezerError::Refused {
                code,
                message: "Deezer refused the request".to_string(),
            });
        }
        Ok(data)
    }
}

/// A rating pass failed in a way the caller must see (`RatingRun.run`).
#[derive(Debug)]
pub enum RatError {
    /// A Navidrome error that is not "not found" (Python lets it propagate).
    Navidrome(SubsonicError),
    /// Deezer stopped answering ([`DeezerUnavailable`]).
    Deezer(DeezerUnavailable),
}

impl fmt::Display for RatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RatError::Navidrome(err) => write!(f, "{}", err.message),
            RatError::Deezer(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RatError {}

impl From<SubsonicError> for RatError {
    fn from(err: SubsonicError) -> Self {
        RatError::Navidrome(err)
    }
}

impl From<DeezerUnavailable> for RatError {
    fn from(err: DeezerUnavailable) -> Self {
        RatError::Deezer(err)
    }
}

/// A field of a JSON row as a string, as Python's `row[key]` would render it.
fn field_str(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// An integer field, or `None` when missing or not a number (`int(value)`).
fn field_int(row: &Value, key: &str) -> Option<i64> {
    match row.get(key) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        Some(Value::Bool(flag)) => Some(i64::from(*flag)),
        Some(Value::String(text)) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// A value rendered as Python's f-string would in a URL: a number without a
/// decimal point, everything else as-is.
fn py_str(value: &Value) -> String {
    match value {
        Value::Number(number) => number
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| number.to_string()),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `data['data']` as a list of objects (`_rows`).
fn rows(data: &Value) -> Vec<Value> {
    match data.get("data") {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|row| row.is_object())
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

type CancelFn = Arc<dyn Fn() -> bool + Send + Sync>;
type ProgressFn = Arc<dyn Fn(i64, i64, &str) + Send + Sync>;
type SleepFn = Arc<dyn Fn(f64) + Send + Sync>;
type AlbumDoneFn = Arc<dyn Fn(&str) + Send + Sync>;

/// One pass over the Navidrome library, rating songs from Deezer
/// (`RatingRun`).
///
/// A port of dztnr's walk. Navidrome errors are not caught: they reach the
/// caller. With `preview` nothing is written.
pub struct RatingRun {
    client: Box<dyn RatingClient + Send + Sync>,
    deezer: Box<dyn DeezerLookup + Send + Sync>,
    options: Map<String, Value>,
    preview: bool,
    cancelled: CancelFn,
    progress: ProgressFn,
    sleep: SleepFn,
    /// Albums a previous run finished before it stopped: skipped, so an
    /// interrupted run carries on where it was.
    done_albums: HashSet<String>,
    album_done: AlbumDoneFn,
    calls: i64,
    stopped: bool,
    total: i64,
    done: i64,
    rated: i64,
    skipped: i64,
    skip_reasons: HashMap<&'static str, i64>,
    not_found: i64,
    changes: Vec<Value>,
    unmatched: Vec<String>,
    /// Reference ranks, kept even when `None` so they are not retried.
    artist_tops: HashMap<String, Option<i64>>,
    album_tops: HashMap<String, Option<i64>>,
}

impl RatingRun {
    pub fn new(
        client: Box<dyn RatingClient + Send + Sync>,
        deezer: Box<dyn DeezerLookup + Send + Sync>,
        options: &Value,
    ) -> Self {
        RatingRun {
            client,
            deezer,
            options: effective_map(options),
            preview: false,
            cancelled: Arc::new(|| false),
            progress: Arc::new(|_done, _total, _step| {}),
            sleep: Arc::new(|_seconds| {}),
            done_albums: HashSet::new(),
            album_done: Arc::new(|_album_id| {}),
            calls: 0,
            stopped: false,
            total: 0,
            done: 0,
            rated: 0,
            skipped: 0,
            skip_reasons: SKIP_REASONS.iter().map(|reason| (*reason, 0)).collect(),
            not_found: 0,
            changes: Vec::new(),
            unmatched: Vec::new(),
            artist_tops: HashMap::new(),
            album_tops: HashMap::new(),
        }
    }

    pub fn preview(mut self, yes: bool) -> Self {
        self.preview = yes;
        self
    }

    pub fn cancelled(mut self, f: CancelFn) -> Self {
        self.cancelled = f;
        self
    }

    pub fn progress(mut self, f: ProgressFn) -> Self {
        self.progress = f;
        self
    }

    pub fn sleep(mut self, f: SleepFn) -> Self {
        self.sleep = f;
        self
    }

    pub fn done_albums(mut self, ids: HashSet<String>) -> Self {
        self.done_albums = ids;
        self
    }

    pub fn album_done(mut self, f: AlbumDoneFn) -> Self {
        self.album_done = f;
        self
    }

    /// Walk the library and rate it; return the summary (`run`).
    pub fn run(&mut self) -> Result<Value, RatError> {
        let albums = self.library()?;
        for (artist_name, album_id, song_count) in albums {
            if self.stopped {
                break;
            }
            if self.done_albums.contains(&album_id) {
                self.skip("resumed", song_count);
                self.done += song_count;
                self.report_progress("rating");
                continue;
            }
            let album = match self.client.album(&album_id) {
                Ok(album) => album,
                Err(err) if err.code == SUBSONIC_NOT_FOUND => {
                    // Removed since the library pass: skip its songs.
                    self.skip("removed", song_count);
                    self.done += song_count;
                    self.report_progress("rating");
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            self.rate_album(&artist_name, &album)?;
            if !self.stopped {
                (self.album_done)(&album_id);
            }
        }
        Ok(self.summary())
    }

    // -- the library pass ---------------------------------------------

    /// Every unique album as `(navidrome artist name, album id, listed song
    /// count)` (`_library`).
    fn library(&mut self) -> Result<Vec<(String, String, i64)>, RatError> {
        let artists = self.client.artists()?;
        let mut seen: HashSet<String> = HashSet::new();
        let mut albums: Vec<(String, String, i64)> = Vec::new();
        let count = artists.len();
        for (index, artist) in artists.iter().enumerate() {
            if self.is_cancelled() {
                self.stopped = true;
                break;
            }
            let artist_id = field_str(artist, "id");
            let artist_name = field_str(artist, "name");
            for album in self.client.artist_albums(&artist_id)? {
                let album_id = field_str(&album, "id");
                if seen.contains(&album_id) {
                    continue;
                }
                seen.insert(album_id.clone());
                let song_count = field_int(&album, "song_count").unwrap_or(0);
                albums.push((artist_name.clone(), album_id, song_count));
                self.total += song_count;
            }
            (self.progress)((index + 1) as i64, count as i64, "library");
        }
        Ok(albums)
    }

    // -- the rating pass ----------------------------------------------

    fn rate_album(&mut self, artist_name: &str, album: &Value) -> Result<(), RatError> {
        let songs = album.get("songs").and_then(Value::as_array).cloned();
        for song in songs.unwrap_or_default() {
            if self.is_cancelled() {
                self.stopped = true;
                return Ok(());
            }
            self.rate_song(artist_name, album, &song)?;
            self.done += 1;
            self.report_progress("rating");
        }
        Ok(())
    }

    fn skip(&mut self, reason: &'static str, count: i64) {
        self.skipped += count;
        *self.skip_reasons.entry(reason).or_insert(0) += count;
    }

    fn skip_reason(&self, song: &Value) -> Option<&'static str> {
        if flag(&self.options, "skip_starred", false)
            && song.get("starred").map(truthy).unwrap_or(false)
        {
            return Some("starred");
        }
        if flag(&self.options, "skip_rated", true) && field_int(song, "rating").unwrap_or(0) > 0 {
            return Some("already_rated");
        }
        None
    }

    fn rate_song(
        &mut self,
        artist_name: &str,
        album: &Value,
        song: &Value,
    ) -> Result<(), RatError> {
        if let Some(reason) = self.skip_reason(song) {
            self.skip(reason, 1);
            return Ok(());
        }
        let top = self.reference(artist_name, album);
        let query = format!(
            "{} {}",
            field_str(album, "artist"),
            field_str(song, "title")
        );
        let Some(rank) = self.song_rank(&query)? else {
            self.not_found += 1;
            if self.unmatched.len() < EXAMPLES {
                self.unmatched.push(format!(
                    "{} – {} – {}",
                    field_str(album, "artist"),
                    field_str(album, "name"),
                    field_str(song, "title")
                ));
            }
            return Ok(());
        };
        let stars = match top {
            Some(top) if top != 0 => stars_from_relative_rank(rank, Some(top)),
            _ => stars_from_rank(rank),
        };
        let was = field_int(song, "rating").unwrap_or(0);
        let song_id = field_str(song, "id");
        if !self.preview && stars != was {
            match self.client.set_rating(&song_id, stars) {
                Ok(()) => {}
                Err(err) if err.code == SUBSONIC_NOT_FOUND => {
                    // Removed since the album was read.
                    self.skip("removed", 1);
                    return Ok(());
                }
                Err(err) => return Err(err.into()),
            }
        }
        self.rated += 1;
        if self.changes.len() < EXAMPLES {
            self.changes.push(json!({
                "artist": field_str(album, "artist"),
                "album": field_str(album, "name"),
                "title": field_str(song, "title"),
                "rank": rank,
                "stars": stars,
                "was": was,
            }));
        }
        Ok(())
    }

    // -- Deezer -------------------------------------------------------

    /// Sleep *seconds* in steps, noticing Stop between them (`_wait`).
    fn wait(&mut self, mut seconds: f64) {
        while seconds > 0.0 && !self.is_cancelled() {
            let step = seconds.min(WAIT_STEP);
            (self.sleep)(step);
            seconds -= step;
        }
    }

    /// A Deezer GET, paced, in batches (`_call`).
    fn call(&mut self, url: &str, params: Map<String, Value>) -> Result<Value, RatError> {
        self.calls += 1;
        if self.calls > 1 && (self.calls - 1) % BATCH_SIZE == 0 {
            self.wait(BATCH_PAUSE);
        }
        let params: Map<String, Value> = params
            .into_iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::String(text) => Value::String(sendable(&text).to_string()),
                    other => other,
                };
                (key, value)
            })
            .collect();
        let mut data = json!({});
        let mut failure: Option<DeezerError> = None;
        let mut pauses: Vec<Option<f64>> = RETRY_PAUSES.iter().map(|pause| Some(*pause)).collect();
        pauses.push(None);
        for (attempt, pause) in pauses.iter().enumerate() {
            match self.deezer.get_json(url, &params) {
                Ok(value) => {
                    data = value;
                    failure = None;
                    break;
                }
                Err(err) => {
                    let retry = match &err {
                        DeezerError::Refused { code, .. } => DEEZER_RETRY_CODES.contains(code),
                        DeezerError::Failed { .. } => true,
                    };
                    if !retry {
                        data = json!({});
                        failure = None;
                        break;
                    }
                    failure = Some(err);
                }
            }
            if attempt >= 1 && self.deezer_answers() {
                tracing::warn!("ratings: Deezer answers, but not for {url}; skipped");
                return Ok(json!({}));
            }
            let Some(pause) = *pause else {
                break;
            };
            if self.is_cancelled() {
                break;
            }
            self.wait(pause);
        }
        if let Some(err) = failure {
            if self.is_cancelled() {
                // Stopped during the retries: no failure, just a stop.
                self.stopped = true;
                return Ok(json!({}));
            }
            tracing::warn!("ratings: Deezer is not answering ({err})");
            return Err(DeezerUnavailable {
                message: "Deezer is not answering".into(),
            }
            .into());
        }
        (self.sleep)(DEEZER_PAUSE);
        Ok(data)
    }

    /// Whether Deezer answers a request it always can (`_deezer_answers`).
    fn deezer_answers(&self) -> bool {
        self.deezer.get_json(DEEZER_PROBE_URL, &Map::new()).is_ok()
    }

    fn song_rank(&mut self, query: &str) -> Result<Option<i64>, RatError> {
        let mut params = Map::new();
        params.insert("q".into(), json!(query));
        let data = self.call(&format!("{DEEZER_API}/search"), params)?;
        Ok(rows(&data).first().and_then(|row| field_int(row, "rank")))
    }

    fn top_rank(&mut self, url: &str, params: Map<String, Value>) -> Result<Option<i64>, RatError> {
        let data = self.call(url, params)?;
        let ranks: Vec<i64> = rows(&data)
            .iter()
            .filter_map(|row| field_int(row, "rank"))
            .collect();
        Ok(ranks.into_iter().max())
    }

    /// The rank relative grading compares to, or `None` (absolute)
    /// (`_reference`).
    fn reference(&mut self, artist_name: &str, album: &Value) -> Option<i64> {
        match self.options.get("grading").and_then(Value::as_str) {
            Some("artist") => {
                if !self.artist_tops.contains_key(artist_name) {
                    let top = self.artist_top(artist_name).unwrap_or(None);
                    self.artist_tops.insert(artist_name.to_string(), top);
                }
                self.artist_tops.get(artist_name).copied().flatten()
            }
            Some("album") => {
                let album_id = field_str(album, "id");
                if !self.album_tops.contains_key(&album_id) {
                    let top = self.album_top(album).unwrap_or(None);
                    self.album_tops.insert(album_id.clone(), top);
                }
                self.album_tops.get(&album_id).copied().flatten()
            }
            _ => None,
        }
    }

    fn artist_top(&mut self, artist_name: &str) -> Result<Option<i64>, RatError> {
        // Deezer's first hit is often a namesake with a handful of fans: take
        // the exact name with the most fans instead.
        let mut params = Map::new();
        params.insert("q".into(), json!(artist_name));
        params.insert("limit".into(), json!(25));
        let data = self.call(&format!("{DEEZER_API}/search/artist"), params)?;
        let found = downtify_sources::deezer::most_popular_exact_match(&rows(&data), artist_name)
            .and_then(|row| row.get("id").cloned());
        let Some(found) = found else {
            return Ok(None);
        };
        let mut params = Map::new();
        params.insert("limit".into(), json!(100));
        self.top_rank(
            &format!("{DEEZER_API}/artist/{}/top", py_str(&found)),
            params,
        )
    }

    fn album_top(&mut self, album: &Value) -> Result<Option<i64>, RatError> {
        // The album artist on Deezer is often the composer, so only the title
        // has to match exactly (a single or mashup ranks first).
        let mut params = Map::new();
        params.insert(
            "q".into(),
            json!(format!(
                "{} {}",
                field_str(album, "artist"),
                field_str(album, "name")
            )),
        );
        params.insert("limit".into(), json!(25));
        let data = self.call(&format!("{DEEZER_API}/search/album"), params)?;
        let wanted = downtify_core::naming::file_name_key(&field_str(album, "name"));
        let found = rows(&data)
            .iter()
            .find(|row| {
                !wanted.is_empty()
                    && downtify_core::naming::file_name_key(&field_str(row, "title")) == wanted
            })
            .and_then(|row| row.get("id").cloned());
        let Some(found) = found else {
            return Ok(None);
        };
        self.top_rank(
            &format!("{DEEZER_API}/album/{}/tracks", py_str(&found)),
            Map::new(),
        )
    }

    fn summary(&self) -> Value {
        let mut skipped_by = Map::new();
        for reason in SKIP_REASONS {
            skipped_by.insert(
                reason.to_string(),
                json!(self.skip_reasons.get(reason).copied().unwrap_or(0)),
            );
        }
        json!({
            "state": if self.stopped { "stopped" } else { "done" },
            "preview": self.preview,
            "total": self.total,
            "rated": self.rated,
            "skipped": self.skipped,
            // The skipped songs by reason; they add up to `skipped`.
            "skipped_by": Value::Object(skipped_by),
            "not_found": self.not_found,
            "changes": self.changes,
            "unmatched": self.unmatched,
        })
    }

    // -- helpers ------------------------------------------------------

    fn is_cancelled(&self) -> bool {
        (self.cancelled)()
    }

    fn report_progress(&self, step: &str) {
        (self.progress)(self.done, self.total.max(self.done), step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const SEARCH: &str = "https://api.deezer.com/search";
    const ARTIST_SEARCH: &str = "https://api.deezer.com/search/artist";
    const ALBUM_SEARCH: &str = "https://api.deezer.com/search/album";
    const PROBE_Q: Option<&str> = None;

    // -- pure tables --------------------------------------------------

    #[test]
    fn absolute_stars_match_dztnr() {
        for (rank, stars) in [
            (0, 0),
            (9_999, 0),
            (10_000, 1),
            (99_999, 1),
            (100_000, 2),
            (299_999, 2),
            (300_000, 3),
            (599_999, 3),
            (600_000, 4),
            (849_999, 4),
            (850_000, 5),
            (1_000_000, 5),
        ] {
            assert_eq!(stars_from_rank(rank), stars, "rank {rank}");
        }
    }

    #[test]
    fn relative_stars_match_dztnr() {
        for (rank, top, stars) in [
            (800, Some(1000), 5),
            (799, Some(1000), 4),
            (600, Some(1000), 4),
            (400, Some(1000), 3),
            (200, Some(1000), 2),
            (199, Some(1000), 1),
            (1, Some(1000), 1),
            (0, Some(1000), 0),
            (500, None, 0),
            (500, Some(0), 0),
        ] {
            assert_eq!(
                stars_from_relative_rank(rank, top),
                stars,
                "rank {rank} top {top:?}"
            );
        }
    }

    #[test]
    fn effective_settings_defaults_and_bad_values() {
        assert_eq!(
            effective_settings(&Value::Null),
            json!({
                "repeat": "off",
                "skip_rated": true,
                "skip_starred": false,
                "grading": "absolute",
            })
        );
        assert_eq!(
            effective_settings(&json!({
                "repeat": "hourly",
                "grading": "x",
                "skip_rated": 0,
            })),
            json!({
                "repeat": "off",
                "skip_rated": false,
                "skip_starred": false,
                "grading": "absolute",
            })
        );
    }

    #[test]
    fn effective_settings_keeps_valid_values_and_drops_unknown_keys() {
        assert_eq!(
            effective_settings(&json!({
                "repeat": "monthly",
                "grading": "album",
                "skip_starred": 1,
                "other": "x",
            })),
            json!({
                "repeat": "monthly",
                "skip_rated": true,
                "skip_starred": true,
                "grading": "album",
            })
        );
        assert_eq!(
            effective_settings(&json!("nope")),
            effective_settings(&Value::Null)
        );
    }

    #[test]
    fn effective_settings_returns_a_fresh_dict() {
        let mut first = effective_settings(&Value::Null);
        first["repeat"] = json!("daily");
        assert_eq!(effective_settings(&Value::Null)["repeat"], json!("off"));
        assert_eq!(defaults()["repeat"], json!("off"));
    }

    #[test]
    fn unhashable_repeat_is_treated_as_off() {
        for repeat in [json!([]), json!({}), json!(["daily"])] {
            let settings = json!({ "repeat": repeat });
            assert_eq!(effective_settings(&settings)["repeat"], json!("off"));
            assert_eq!(next_run_at(&settings, None), None);
        }
    }

    #[test]
    fn next_run_at_matches_the_schedule_rule() {
        let weekly = json!({ "repeat": "weekly" });
        let done = json!({ "started_at": "2026-11-01T04:00:00+00:00", "state": "done" });
        let failed = json!({ "started_at": "2026-11-01T04:00:00+00:00", "state": "failed" });
        assert_eq!(next_run_at(&json!({ "repeat": "off" }), Some(&done)), None);
        assert_eq!(next_run_at(&weekly, None), Some(epoch()));
        assert_eq!(next_run_at(&weekly, Some(&done)), datetime(2026, 11, 8, 4));
        assert_eq!(
            next_run_at(&weekly, Some(&failed)),
            datetime(2026, 11, 1, 10)
        );
    }

    #[test]
    fn next_run_at_without_a_usable_last_run_is_due_now() {
        for last in [
            json!({}),
            json!({ "started_at": null }),
            json!({ "started_at": "not a date" }),
        ] {
            assert_eq!(
                next_run_at(&json!({ "repeat": "daily" }), Some(&last)),
                Some(epoch())
            );
        }
    }

    #[test]
    fn next_run_at_treats_naive_timestamps_as_utc() {
        let last = json!({ "started_at": "2026-11-01T04:00:00", "state": "done" });
        assert_eq!(
            next_run_at(&json!({ "repeat": "daily" }), Some(&last)),
            datetime(2026, 11, 2, 4)
        );
    }

    #[test]
    fn next_run_at_converts_offsets_to_utc() {
        let last = json!({ "started_at": "2026-11-01T06:00:00+02:00", "state": "done" });
        assert_eq!(
            next_run_at(&json!({ "repeat": "daily" }), Some(&last)),
            datetime(2026, 11, 2, 4)
        );
    }

    #[test]
    fn a_run_a_restart_cut_off_is_due_again_at_once() {
        for state in ["running", "interrupted"] {
            let last = json!({
                "started_at": "2026-03-01T12:00:00+00:00",
                "state": state,
            });
            assert_eq!(
                next_run_at(&json!({ "repeat": "monthly" }), Some(&last)),
                datetime(2026, 3, 1, 12)
            );
        }
    }

    #[test]
    fn sendable_keeps_valid_text() {
        assert_eq!(sendable("Beyoncé 🔥"), "Beyoncé 🔥");
        assert_eq!(sendable("Drake A"), "Drake A");
    }

    // -- the rating run -----------------------------------------------

    fn datetime(year: i32, month: u32, day: u32, hour: u32) -> Option<DateTime<Utc>> {
        Some(
            DateTime::parse_from_rfc3339(&format!(
                "{year:04}-{month:02}-{day:02}T{hour:02}:00:00Z"
            ))
            .expect("valid instant")
            .with_timezone(&Utc),
        )
    }

    /// `FakeClient`'s library: an artist name with its
    /// `(album_id, album_name, album_artist, songs)` albums.
    type FakeLibrary = Vec<(String, Vec<(String, String, String, Vec<Value>)>)>;

    /// A Navidrome stand-in (`FakeClient`): `library` maps an artist name to a
    /// list of `(album_id, album_name, album_artist, songs)`.
    #[derive(Clone, Default)]
    struct FakeClient {
        library: FakeLibrary,
        set_calls: Arc<Mutex<Vec<(String, i64)>>>,
        missing_albums: Arc<Mutex<HashSet<String>>>,
        missing_songs: Arc<Mutex<HashSet<String>>>,
    }

    impl FakeClient {
        fn new(library: Value) -> Self {
            let mut entries = Vec::new();
            for (artist, albums) in library.as_object().cloned().unwrap_or_default() {
                let mut rows = Vec::new();
                for album in albums.as_array().cloned().unwrap_or_default() {
                    let album = album.as_array().cloned().unwrap_or_default();
                    let get = |index: usize| album.get(index).cloned().unwrap_or(Value::Null);
                    let songs = album
                        .get(3)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    rows.push((
                        get(0).as_str().unwrap_or_default().to_string(),
                        get(1).as_str().unwrap_or_default().to_string(),
                        get(2).as_str().unwrap_or_default().to_string(),
                        songs,
                    ));
                }
                entries.push((artist, rows));
            }
            FakeClient {
                library: entries,
                ..FakeClient::default()
            }
        }

        fn one_album(songs: &[Value], artist: &str) -> Self {
            let album = json!(["al1", "Views", artist, songs]);
            FakeClient::new(json!({ artist: [album] }))
        }

        fn set_calls(&self) -> Vec<(String, i64)> {
            self.set_calls.lock().unwrap().clone()
        }

        fn albums(&self) -> HashMap<String, (String, String, Vec<Value>)> {
            let mut seen = HashMap::new();
            for (_artist, albums) in &self.library {
                for (album_id, name, artist, songs) in albums {
                    seen.insert(
                        album_id.clone(),
                        (name.clone(), artist.clone(), songs.clone()),
                    );
                }
            }
            seen
        }
    }

    impl RatingClient for FakeClient {
        fn artists(&self) -> Result<Vec<Value>, SubsonicError> {
            Ok(self
                .library
                .iter()
                .map(|(name, _)| json!({ "id": format!("ar-{name}"), "name": name }))
                .collect())
        }

        fn artist_albums(&self, artist_id: &str) -> Result<Vec<Value>, SubsonicError> {
            let name = artist_id.strip_prefix("ar-").unwrap_or(artist_id);
            let albums = self
                .library
                .iter()
                .find(|(artist, _)| artist == name)
                .map(|(_, albums)| albums.clone())
                .unwrap_or_default();
            Ok(albums
                .iter()
                .map(|(album_id, album, _artist, songs)| {
                    json!({ "id": album_id, "name": album, "song_count": songs.len() })
                })
                .collect())
        }

        fn album(&self, album_id: &str) -> Result<Value, SubsonicError> {
            if self.missing_albums.lock().unwrap().contains(album_id) {
                return Err(SubsonicError::new("Data not found", SUBSONIC_NOT_FOUND));
            }
            let albums = self.albums();
            let (name, artist, songs) = albums
                .get(album_id)
                .cloned()
                .unwrap_or_else(|| (String::new(), String::new(), Vec::new()));
            Ok(json!({ "id": album_id, "name": name, "artist": artist, "songs": songs }))
        }

        fn set_rating(&self, song_id: &str, rating: i64) -> Result<(), SubsonicError> {
            if self.missing_songs.lock().unwrap().contains(song_id) {
                return Err(SubsonicError::new("Data not found", SUBSONIC_NOT_FOUND));
            }
            self.set_calls
                .lock()
                .unwrap()
                .push((song_id.to_string(), rating));
            Ok(())
        }
    }

    /// `song(song_id, title, starred=False, rating=0)`.
    fn song(song_id: &str, title: &str) -> Value {
        json!({ "id": song_id, "title": title, "starred": false, "rating": 0 })
    }

    fn rated_song(song_id: &str, title: &str, rating: i64) -> Value {
        json!({ "id": song_id, "title": title, "starred": false, "rating": rating })
    }

    fn starred_song(song_id: &str, title: &str) -> Value {
        json!({ "id": song_id, "title": title, "starred": true, "rating": 0 })
    }

    /// `hit(rank)`.
    fn hit(rank: i64) -> Value {
        json!({ "data": [{ "rank": rank }] })
    }

    /// One answer of a route: a payload, or a failure.
    #[derive(Clone)]
    enum Answer {
        Data(Value),
        Fail(DeezerError),
    }

    /// A `FakeDeezer` script: each entry is a `(url, q)` key with the answers
    /// served in turn.
    type RouteSpec = Vec<((&'static str, Option<&'static str>), Vec<Answer>)>;

    /// The `FakeDeezer` route table keyed by `(url, q)`.
    type RouteMap = HashMap<(String, Option<String>), Vec<Answer>>;

    /// `FakeDeezer`: `routes` maps `(url, q)` to answers answered in turn (the
    /// last one repeats); a missing route is `{"data": []}`.
    #[derive(Clone, Default)]
    struct FakeDeezer {
        inner: Arc<FakeDeezerInner>,
    }

    #[derive(Default)]
    struct FakeDeezerInner {
        routes: Mutex<RouteMap>,
        calls: Mutex<Vec<(String, Map<String, Value>)>>,
    }

    impl FakeDeezer {
        fn new(routes: RouteSpec) -> Self {
            let mut map = HashMap::new();
            for ((url, q), answers) in routes {
                map.insert((url.to_string(), q.map(str::to_string)), answers);
            }
            FakeDeezer {
                inner: Arc::new(FakeDeezerInner {
                    routes: Mutex::new(map),
                    calls: Mutex::new(Vec::new()),
                }),
            }
        }

        fn calls(&self) -> Vec<(String, Map<String, Value>)> {
            self.inner.calls.lock().unwrap().clone()
        }

        fn queries(&self) -> Vec<String> {
            self.calls()
                .into_iter()
                .filter_map(|(_url, params)| {
                    params
                        .get("q")
                        .map(|value| value.as_str().unwrap_or("").to_string())
                })
                .collect()
        }
    }

    impl DeezerLookup for FakeDeezer {
        fn get_json(&self, url: &str, params: &Map<String, Value>) -> Result<Value, DeezerError> {
            self.inner
                .calls
                .lock()
                .unwrap()
                .push((url.to_string(), params.clone()));
            let key = (
                url.to_string(),
                params
                    .get("q")
                    .map(|value| value.as_str().unwrap_or("").to_string()),
            );
            let answer = {
                let mut routes = self.inner.routes.lock().unwrap();
                match routes.get_mut(&key) {
                    Some(list) if !list.is_empty() => {
                        if list.len() > 1 {
                            list.remove(0)
                        } else {
                            list[0].clone()
                        }
                    }
                    _ => Answer::Data(json!({ "data": [] })),
                }
            };
            match answer {
                Answer::Data(value) => Ok(value),
                Answer::Fail(err) => Err(err),
            }
        }
    }

    fn fail(message: &str) -> Answer {
        Answer::Fail(DeezerError::Failed {
            message: message.to_string(),
        })
    }

    fn refused(code: i64) -> Answer {
        Answer::Fail(DeezerError::Refused {
            message: "Deezer refused the request".into(),
            code,
        })
    }

    /// `deezer_down(routes)`: add the known-good request failing too.
    fn deezer_down(mut routes: RouteSpec) -> RouteSpec {
        routes.push(((DEEZER_PROBE_URL, PROBE_Q), vec![fail("down")]));
        routes
    }

    /// `options({**DEFAULTS, **overrides})`.
    fn options(overrides: &[(&str, Value)]) -> Value {
        let mut map = defaults();
        for (key, value) in overrides {
            map.insert((*key).to_string(), value.clone());
        }
        Value::Object(map)
    }

    /// A sleeps recorder: the log and the closure a run is given.
    fn recorder() -> (Arc<Mutex<Vec<f64>>>, SleepFn) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        let sleep: SleepFn = Arc::new(move |seconds| sink.lock().unwrap().push(seconds));
        (log, sleep)
    }

    #[test]
    fn rates_every_song_with_absolute_stars() {
        let client = FakeClient::one_album(&[song("s1", "Hit"), song("s2", "Deep")], "Drake");
        let deezer = FakeDeezer::new(vec![
            (
                (SEARCH, Some("Drake Hit")),
                vec![Answer::Data(hit(900_000))],
            ),
            (
                (SEARCH, Some("Drake Deep")),
                vec![Answer::Data(hit(50_000))],
            ),
        ]);
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5), ("s2".into(), 1)]);
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(summary["rated"], json!(2));
        assert_eq!(summary["total"], json!(2));
        assert_eq!(*sleeps.lock().unwrap(), vec![0.2, 0.2]);
    }

    #[test]
    fn skips_rated_and_starred_by_option() {
        let songs = [
            rated_song("s1", "Rated", 3),
            starred_song("s2", "Starred"),
            song("s3", "Plain"),
        ];
        let deezer = FakeDeezer::new(vec![
            (
                (SEARCH, Some("Drake Starred")),
                vec![Answer::Data(hit(900_000))],
            ),
            (
                (SEARCH, Some("Drake Plain")),
                vec![Answer::Data(hit(900_000))],
            ),
        ]);
        let (_, sleep) = recorder();
        let client = FakeClient::one_album(&songs, "Drake");
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[]),
        )
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["skipped"], json!(1));
        assert_eq!(summary["skipped_by"]["already_rated"], json!(1));
        assert_eq!(summary["skipped_by"]["starred"], json!(0));
        assert_eq!(summary["skipped_by"]["resumed"], json!(0));
        assert_eq!(summary["skipped_by"]["removed"], json!(0));
        assert_eq!(deezer.queries(), vec!["Drake Starred", "Drake Plain"]);

        let (_, sleep) = recorder();
        let client = FakeClient::one_album(&songs, "Drake");
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("skip_starred", json!(true))]),
        )
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["skipped"], json!(2));
        assert_eq!(summary["skipped_by"]["already_rated"], json!(1));
        assert_eq!(summary["skipped_by"]["starred"], json!(1));
        assert_eq!(
            deezer.queries(),
            vec!["Drake Starred", "Drake Plain", "Drake Plain"]
        );
        assert_eq!(client.set_calls(), vec![("s3".into(), 5)]);
    }

    #[test]
    fn not_found_leaves_stars_alone() {
        let client = FakeClient::one_album(&[song("s1", "Nope")], "Drake");
        let deezer = FakeDeezer::new(vec![]);
        let (_, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(client.set_calls(), Vec::<(String, i64)>::new());
        assert_eq!(summary["not_found"], json!(1));
        assert_eq!(summary["rated"], json!(0));
        assert_eq!(summary["unmatched"], json!(["Drake – Views – Nope"]));
    }

    #[test]
    fn low_rank_clears_stars() {
        let client = FakeClient::one_album(&[rated_song("s1", "Quiet", 3)], "Drake");
        let deezer = FakeDeezer::new(vec![(
            (SEARCH, Some("Drake Quiet")),
            vec![Answer::Data(hit(5_000))],
        )]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer),
            &options(&[("skip_rated", json!(false))]),
        )
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 0)]);
        assert_eq!(summary["rated"], json!(1));
    }

    #[test]
    fn unchanged_stars_are_not_written_again() {
        let songs = [rated_song("s1", "Same", 5), song("s2", "Zero")];
        let client = FakeClient::one_album(&songs, "Drake");
        let deezer = FakeDeezer::new(vec![
            (
                (SEARCH, Some("Drake Same")),
                vec![Answer::Data(hit(900_000))],
            ),
            ((SEARCH, Some("Drake Zero")), vec![Answer::Data(hit(5_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer),
            &options(&[("skip_rated", json!(false))]),
        )
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(client.set_calls(), Vec::<(String, i64)>::new());
        assert_eq!(summary["rated"], json!(2));
        let stars: Vec<i64> = summary["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["stars"].as_i64().unwrap())
            .collect();
        assert_eq!(stars, vec![5, 0]);
    }

    #[test]
    fn empty_library_is_done_with_zero_counts() {
        let client = FakeClient::new(json!({}));
        let deezer = FakeDeezer::new(vec![]);
        let (_, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        for key in ["total", "rated", "skipped", "not_found"] {
            assert_eq!(summary[key], json!(0), "{key}");
        }
        assert_eq!(summary["changes"], json!([]));
        assert_eq!(summary["unmatched"], json!([]));
    }

    #[test]
    fn reference_top_of_zero_falls_back_to_absolute() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let top = "https://api.deezer.com/artist/77/top";
        let deezer = FakeDeezer::new(vec![
            (
                (ARTIST_SEARCH, Some("Drake")),
                vec![Answer::Data(
                    json!({ "data": [{ "id": 77, "name": "Drake" }] }),
                )],
            ),
            (
                (top, PROBE_Q),
                vec![Answer::Data(json!({ "data": [{ "rank": 0 }] }))],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer),
            &options(&[("grading", json!("artist"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
    }

    #[test]
    fn preview_sets_nothing() {
        let client = FakeClient::one_album(&[rated_song("s1", "Hit", 2)], "Drake");
        let deezer = FakeDeezer::new(vec![(
            (SEARCH, Some("Drake Hit")),
            vec![Answer::Data(hit(900_000))],
        )]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer),
            &options(&[("skip_rated", json!(false))]),
        )
        .preview(true)
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(client.set_calls(), Vec::<(String, i64)>::new());
        assert_eq!(summary["preview"], json!(true));
        assert_eq!(summary["rated"], json!(1));
        assert_eq!(
            summary["changes"],
            json!([{
                "artist": "Drake",
                "album": "Views",
                "title": "Hit",
                "rank": 900_000,
                "stars": 5,
                "was": 2,
            }])
        );
    }

    #[test]
    fn artist_grading_uses_the_top_track() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let top = "https://api.deezer.com/artist/77/top";
        let deezer = FakeDeezer::new(vec![
            (
                (ARTIST_SEARCH, Some("Drake")),
                vec![Answer::Data(
                    json!({ "data": [{ "id": 77, "name": "Drake" }] }),
                )],
            ),
            (
                (top, PROBE_Q),
                vec![Answer::Data(
                    json!({ "data": [{ "rank": 1000 }, { "rank": 500 }] }),
                )],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(450))]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(1000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("artist"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 3), ("s2".into(), 5)]);
        let calls = deezer.calls();
        assert_eq!(
            calls.iter().filter(|(url, _)| url == ARTIST_SEARCH).count(),
            1
        );
        let params = calls
            .iter()
            .find(|(url, _)| url == top)
            .map(|(_, params)| params.clone())
            .unwrap();
        assert_eq!(
            params,
            json!({ "limit": 100 }).as_object().cloned().unwrap()
        );
    }

    #[test]
    fn artist_grading_without_reference_is_absolute_once() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(50_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("artist"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5), ("s2".into(), 1)]);
        let calls = deezer.calls();
        assert_eq!(
            calls.iter().filter(|(url, _)| url == ARTIST_SEARCH).count(),
            1
        );
    }

    #[test]
    fn album_grading_uses_the_album_tracks() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let tracks = "https://api.deezer.com/album/9/tracks";
        let deezer = FakeDeezer::new(vec![
            (
                (ALBUM_SEARCH, Some("Drake Views")),
                vec![Answer::Data(
                    json!({ "data": [{ "id": 9, "title": "Views" }] }),
                )],
            ),
            (
                (tracks, PROBE_Q),
                vec![Answer::Data(
                    json!({ "data": [{ "rank": 200 }, { "rank": 1000 }] }),
                )],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(500))]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(100))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("album"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 3), ("s2".into(), 1)]);
        let calls = deezer.calls();
        assert_eq!(
            calls.iter().filter(|(url, _)| url == ALBUM_SEARCH).count(),
            1
        );
    }

    #[test]
    fn artist_reference_skips_a_namesake_with_few_fans() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let top = "https://api.deezer.com/artist/77/top";
        let deezer = FakeDeezer::new(vec![
            (
                (ARTIST_SEARCH, Some("Drake")),
                vec![Answer::Data(json!({ "data": [
                    { "id": 5, "name": "Drake", "nb_fan": 201 },
                    { "id": 6, "name": "Drake Bell", "nb_fan": 900_000 },
                    { "id": 77, "name": "Drake", "nb_fan": 14_000_000 },
                ] }))],
            ),
            (
                (top, PROBE_Q),
                vec![Answer::Data(json!({ "data": [{ "rank": 1000 }] }))],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(500))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("artist"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        let urls: Vec<String> = deezer.calls().into_iter().map(|(url, _)| url).collect();
        assert!(urls.contains(&top.to_string()));
        assert!(!urls.contains(&"https://api.deezer.com/artist/5/top".to_string()));
        assert_eq!(client.set_calls(), vec![("s1".into(), 3)]);
        let params = deezer
            .calls()
            .into_iter()
            .find(|(url, _)| url == ARTIST_SEARCH)
            .map(|(_, params)| params)
            .unwrap();
        assert_eq!(Value::Object(params), json!({ "q": "Drake", "limit": 25 }));
    }

    #[test]
    fn artist_without_an_exact_name_is_absolute() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let deezer = FakeDeezer::new(vec![
            (
                (ARTIST_SEARCH, Some("Drake")),
                vec![Answer::Data(json!({ "data": [
                    { "id": 6, "name": "Drake Bell", "nb_fan": 900_000 },
                ] }))],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("artist"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        assert!(!deezer.calls().iter().any(|(url, _)| url.ends_with("/top")));
    }

    #[test]
    fn album_reference_skips_a_single_with_another_title() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let mashup = "https://api.deezer.com/album/1/tracks";
        let tracks = "https://api.deezer.com/album/9/tracks";
        let deezer = FakeDeezer::new(vec![
            (
                (ALBUM_SEARCH, Some("Drake Views")),
                vec![Answer::Data(json!({ "data": [
                    { "id": 1, "title": "Views Mashup" },
                    { "id": 9, "title": "Views" },
                ] }))],
            ),
            (
                (tracks, PROBE_Q),
                vec![Answer::Data(json!({ "data": [{ "rank": 1000 }] }))],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(500))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("album"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        let urls: Vec<String> = deezer.calls().into_iter().map(|(url, _)| url).collect();
        assert!(urls.contains(&tracks.to_string()));
        assert!(!urls.contains(&mashup.to_string()));
        assert_eq!(client.set_calls(), vec![("s1".into(), 3)]);
        let params = deezer
            .calls()
            .iter()
            .find(|(url, _)| url == ALBUM_SEARCH)
            .map(|(_, params)| params.clone())
            .unwrap();
        assert_eq!(
            Value::Object(params),
            json!({ "q": "Drake Views", "limit": 25 })
        );
    }

    #[test]
    fn album_without_an_exact_title_is_absolute() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let deezer = FakeDeezer::new(vec![
            (
                (ALBUM_SEARCH, Some("Drake Views")),
                vec![Answer::Data(
                    json!({ "data": [{ "id": 1, "title": "Views Mashup" }] }),
                )],
            ),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[("grading", json!("album"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        assert!(
            !deezer
                .calls()
                .iter()
                .any(|(url, _)| url.contains("/album/"))
        );
    }

    #[test]
    fn album_under_two_artists_is_rated_once() {
        let shared = json!([song("s1", "A")]);
        let library = json!({
            "Drake": [["al1", "Views", "Drake", shared]],
            "Future": [["al1", "Views", "Drake", shared]],
        });
        let client = FakeClient::new(library);
        let deezer = FakeDeezer::new(vec![(
            (SEARCH, Some("Drake A")),
            vec![Answer::Data(hit(900_000))],
        )]);
        let (_, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        assert_eq!(summary["total"], json!(1));
    }

    #[test]
    fn deezer_failing_after_every_retry_stops_the_run() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(deezer_down(vec![
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ((SEARCH, Some("Drake B")), vec![fail("down"), fail("down")]),
        ]));
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        assert!(run.run().is_err());
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        let logged = sleeps.lock().unwrap();
        let waited: f64 = logged.iter().filter(|s| **s != DEEZER_PAUSE).sum();
        let expected: f64 = RETRY_PAUSES.iter().sum();
        assert_eq!(waited, expected);
        assert!(logged.iter().all(|s| *s <= 5.0));
    }

    #[test]
    fn one_failure_is_retried() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let deezer = FakeDeezer::new(vec![(
            (SEARCH, Some("Drake A")),
            vec![fail("blip"), Answer::Data(hit(900_000))],
        )]);
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        assert_eq!(*sleeps.lock().unwrap(), vec![5.0, 0.2]);
    }

    #[test]
    fn cancel_returns_stopped_with_counts() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let flags = Arc::new(Mutex::new(vec![false, false, true].into_iter()));
        let cancel: CancelFn = {
            let flags = flags.clone();
            Arc::new(move || flags.lock().unwrap().next().unwrap_or(true))
        };
        let mut run = RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[]))
            .cancelled(cancel)
            .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("stopped"));
        assert_eq!(summary["rated"], json!(1));
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
    }

    #[test]
    fn progress_reports_library_then_songs() {
        let library = json!({
            "Drake": [["al1", "Views", "Drake", [song("s1", "A")]]],
            "Future": [["al2", "Hndrxx", "Future", [song("s2", "B")]]],
        });
        let client = FakeClient::new(library);
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ((SEARCH, Some("Future B")), vec![Answer::Data(hit(900_000))]),
        ]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let progress: ProgressFn = {
            let calls = calls.clone();
            Arc::new(move |done, total, step| {
                calls.lock().unwrap().push((done, total, step.to_string()))
            })
        };
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(Box::new(client), Box::new(deezer), &options(&[]))
            .progress(progress)
            .sleep(sleep);
        run.run().unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls[..2],
            [(1, 2, "library".to_string()), (2, 2, "library".to_string())]
        );
        assert_eq!(calls.last(), Some(&(2, 2, "rating".to_string())));
    }

    #[test]
    fn reference_refused_with_no_data_is_absolute() {
        for grading in ["artist", "album"] {
            let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
            let deezer = FakeDeezer::new(vec![
                ((ARTIST_SEARCH, Some("Drake")), vec![refused(800)]),
                ((ALBUM_SEARCH, Some("Drake Views")), vec![refused(800)]),
                ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ]);
            let (sleeps, sleep) = recorder();
            let mut run = RatingRun::new(
                Box::new(client.clone()),
                Box::new(deezer),
                &options(&[("grading", json!(grading))]),
            )
            .sleep(sleep);
            let summary = run.run().unwrap();
            assert_eq!(summary["state"], json!("done"));
            assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
            assert!(!sleeps.lock().unwrap().contains(&5.0));
        }
    }

    #[test]
    fn reference_top_refused_is_absolute() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let top = "https://api.deezer.com/album/9/tracks";
        let deezer = FakeDeezer::new(vec![
            (
                (ALBUM_SEARCH, Some("Drake Views")),
                vec![Answer::Data(
                    json!({ "data": [{ "id": 9, "title": "Views" }] }),
                )],
            ),
            ((top, PROBE_Q), vec![refused(800)]),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer),
            &options(&[("grading", json!("album"))]),
        )
        .sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
    }

    #[test]
    fn song_search_refused_counts_as_not_found() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![refused(800)]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(summary["not_found"], json!(1));
        assert_eq!(client.set_calls(), vec![("s2".into(), 5)]);
        assert_eq!(*sleeps.lock().unwrap(), vec![0.2, 0.2]);
    }

    #[test]
    fn quota_or_busy_every_time_is_unavailable() {
        for code in [4, 700] {
            let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
            let deezer = FakeDeezer::new(deezer_down(vec![(
                (SEARCH, Some("Drake A")),
                vec![refused(code)],
            )]));
            let (sleeps, sleep) = recorder();
            let mut run = RatingRun::new(Box::new(client), Box::new(deezer.clone()), &options(&[]))
                .sleep(sleep);
            assert!(run.run().is_err());
            let searches = deezer
                .calls()
                .iter()
                .filter(|(url, _)| url == SEARCH)
                .count();
            assert_eq!(searches, RETRY_PAUSES.len() + 1);
            let total: f64 = sleeps.lock().unwrap().iter().sum();
            let expected: f64 = RETRY_PAUSES.iter().sum();
            assert_eq!(total, expected);
        }
    }

    #[test]
    fn a_few_failures_in_a_row_are_waited_out() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let deezer = FakeDeezer::new(vec![
            (
                (SEARCH, Some("Drake A")),
                vec![
                    fail("down"),
                    refused(4),
                    fail("down"),
                    Answer::Data(hit(900_000)),
                ],
            ),
            (
                (DEEZER_PROBE_URL, PROBE_Q),
                vec![fail("down"), fail("down"), Answer::Data(json!({ "id": 0 }))],
            ),
        ]);
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        let total: f64 = sleeps.lock().unwrap().iter().sum();
        assert!((total - 50.2).abs() < 1e-9, "total {total}");
    }

    #[test]
    fn stop_during_a_retry_wait_stops_without_failing() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(vec![((SEARCH, Some("Drake A")), vec![fail("down")])]);
        let stop = Arc::new(Mutex::new(false));
        let cancel: CancelFn = {
            let stop = stop.clone();
            Arc::new(move || *stop.lock().unwrap())
        };
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let sleep: SleepFn = {
            let sleeps = sleeps.clone();
            let stop = stop.clone();
            Arc::new(move |seconds| {
                sleeps.lock().unwrap().push(seconds);
                *stop.lock().unwrap() = true; // the user presses Stop during the wait
            })
        };
        let mut run = RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[]))
            .cancelled(cancel)
            .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("stopped"));
        assert_eq!(client.set_calls(), Vec::<(String, i64)>::new());
        assert_eq!(sleeps.lock().unwrap().len(), 1);
    }

    #[test]
    fn long_runs_rest_between_batches() {
        let songs: Vec<Value> = (0..250)
            .map(|n| song(&format!("s{n}"), &format!("T{n}")))
            .collect();
        let client = FakeClient::one_album(&songs, "Drake");
        let deezer = FakeDeezer::new(vec![]);
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client), Box::new(deezer.clone()), &options(&[])).sleep(sleep);
        run.run().unwrap();
        assert_eq!(deezer.calls().len(), 250);
        let logged = sleeps.lock().unwrap();
        let rests: f64 = logged.iter().sum::<f64>() - 250.0 * DEEZER_PAUSE;
        assert!((rests - 2.0 * BATCH_PAUSE).abs() < 1e-9, "rests {rests}");
    }

    #[test]
    fn albums_a_previous_run_finished_are_skipped() {
        let library = json!({
            "Drake": [["al1", "Views", "Drake", [song("s1", "A")]]],
            "Future": [["al2", "Hndrxx", "Future", [song("s2", "B")]]],
        });
        let client = FakeClient::new(library);
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ((SEARCH, Some("Future B")), vec![Answer::Data(hit(900_000))]),
        ]);
        let finished = Arc::new(Mutex::new(Vec::new()));
        let album_done: AlbumDoneFn = {
            let finished = finished.clone();
            Arc::new(move |album_id: &str| finished.lock().unwrap().push(album_id.to_string()))
        };
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[]),
        )
        .done_albums(HashSet::from(["al1".to_string()]))
        .album_done(album_done)
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(deezer.queries(), vec!["Future B"]);
        assert_eq!(client.set_calls(), vec![("s2".into(), 5)]);
        assert_eq!(summary["skipped"], json!(1));
        assert_eq!(summary["skipped_by"]["resumed"], json!(1));
        assert_eq!(*finished.lock().unwrap(), vec!["al2".to_string()]);
    }

    #[test]
    fn an_album_cut_short_is_not_counted_as_finished() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(deezer_down(vec![(
            (SEARCH, Some("Drake B")),
            vec![fail("down")],
        )]));
        let finished = Arc::new(Mutex::new(Vec::new()));
        let album_done: AlbumDoneFn = {
            let finished = finished.clone();
            Arc::new(move |album_id: &str| finished.lock().unwrap().push(album_id.to_string()))
        };
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(Box::new(client), Box::new(deezer), &options(&[]))
            .album_done(album_done)
            .sleep(sleep);
        assert!(run.run().is_err());
        assert_eq!(*finished.lock().unwrap(), Vec::<String>::new());
    }

    #[test]
    fn quota_once_is_retried() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let deezer = FakeDeezer::new(vec![(
            (SEARCH, Some("Drake A")),
            vec![refused(4), Answer::Data(hit(900_000))],
        )]);
        let (sleeps, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        run.run().unwrap();
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
        assert_eq!(*sleeps.lock().unwrap(), vec![5.0, 0.2]);
    }

    #[test]
    fn album_removed_during_the_run_is_skipped() {
        let library = json!({
            "Drake": [
                ["al1", "Views", "Drake", [song("s1", "A"), song("s2", "B")]],
                ["al2", "Care", "Drake", [song("s3", "C")]],
            ],
        });
        let client = FakeClient::new(library);
        client.missing_albums.lock().unwrap().insert("al1".into());
        let deezer = FakeDeezer::new(vec![(
            (SEARCH, Some("Drake C")),
            vec![Answer::Data(hit(900_000))],
        )]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let progress: ProgressFn = {
            let calls = calls.clone();
            Arc::new(move |done, total, step| {
                calls.lock().unwrap().push((done, total, step.to_string()))
            })
        };
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[]))
            .progress(progress)
            .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(summary["total"], json!(3));
        assert_eq!(summary["skipped"], json!(2));
        assert_eq!(summary["skipped_by"]["removed"], json!(2));
        assert_eq!(summary["rated"], json!(1));
        assert_eq!(client.set_calls(), vec![("s3".into(), 5)]);
        assert_eq!(
            calls.lock().unwrap().last(),
            Some(&(3, 3, "rating".to_string()))
        );
    }

    #[test]
    fn song_removed_during_the_run_counts_as_skipped() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        client.missing_songs.lock().unwrap().insert("s1".into());
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(client.clone()), Box::new(deezer), &options(&[])).sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(summary["skipped"], json!(1));
        assert_eq!(summary["skipped_by"]["removed"], json!(1));
        assert_eq!(summary["rated"], json!(1));
        let titles: Vec<String> = summary["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["title"].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(titles, vec!["B"]);
        assert_eq!(client.set_calls(), vec![("s2".into(), 5)]);
    }

    #[test]
    fn one_song_that_always_fails_is_skipped_while_deezer_answers() {
        let client = FakeClient::one_album(&[song("s1", "A"), song("s2", "B")], "Drake");
        let deezer = FakeDeezer::new(vec![
            ((SEARCH, Some("Drake A")), vec![fail("bad request")]),
            ((SEARCH, Some("Drake B")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (sleeps, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer.clone()),
            &options(&[]),
        )
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(summary["not_found"], json!(1));
        assert_eq!(client.set_calls(), vec![("s2".into(), 5)]);
        assert_eq!(
            deezer.queries().iter().filter(|q| *q == "Drake A").count(),
            2
        );
        let probe_calls = deezer
            .calls()
            .iter()
            .filter(|(url, params)| url == DEEZER_PROBE_URL && params.is_empty())
            .count();
        assert_eq!(probe_calls, 1);
        let waited: f64 = sleeps
            .lock()
            .unwrap()
            .iter()
            .filter(|s| **s != DEEZER_PAUSE)
            .sum();
        assert_eq!(waited, 5.0);
    }

    #[test]
    fn a_reference_that_always_fails_is_absolute_while_deezer_answers() {
        let client = FakeClient::one_album(&[song("s1", "A")], "Drake");
        let deezer = FakeDeezer::new(vec![
            ((ARTIST_SEARCH, Some("Drake")), vec![fail("bad request")]),
            ((SEARCH, Some("Drake A")), vec![Answer::Data(hit(900_000))]),
        ]);
        let (_, sleep) = recorder();
        let mut run = RatingRun::new(
            Box::new(client.clone()),
            Box::new(deezer),
            &options(&[("grading", json!("artist"))]),
        )
        .sleep(sleep);
        let summary = run.run().unwrap();
        assert_eq!(summary["state"], json!("done"));
        assert_eq!(client.set_calls(), vec![("s1".into(), 5)]);
    }

    #[test]
    fn other_navidrome_errors_still_propagate() {
        struct BoomClient;
        impl RatingClient for BoomClient {
            fn artists(&self) -> Result<Vec<Value>, SubsonicError> {
                Ok(vec![json!({ "id": "ar-Drake", "name": "Drake" })])
            }
            fn artist_albums(&self, _artist_id: &str) -> Result<Vec<Value>, SubsonicError> {
                Ok(vec![
                    json!({ "id": "al1", "name": "Views", "song_count": 1 }),
                ])
            }
            fn album(&self, _album_id: &str) -> Result<Value, SubsonicError> {
                Err(SubsonicError::new("Wrong username or password", 40))
            }
            fn set_rating(&self, _song_id: &str, _rating: i64) -> Result<(), SubsonicError> {
                Ok(())
            }
        }
        let deezer = FakeDeezer::new(vec![]);
        let (_, sleep) = recorder();
        let mut run =
            RatingRun::new(Box::new(BoomClient), Box::new(deezer), &options(&[])).sleep(sleep);
        assert!(matches!(run.run(), Err(RatError::Navidrome(_))));
    }
}
