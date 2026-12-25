//! MusicBrainz: the release-type vocabulary, the artist lookup and the
//! catalogue (`RES-01`).
//!
//! Three parts of `downtify/metadata/musicbrainz.py` live here:
//!
//! * the pure vocabulary — a release's primary type (`album`, `single`, `ep`)
//!   and its secondary types, the *kinds* an artist watch lets in. The settings
//!   and the watch page speak the plain names a user picks (`mixtape`,
//!   `soundtrack`, …); MusicBrainz's own web service spells some of them
//!   differently (`mixtape/street`), so the two are kept side by side and
//!   translated by [`kinds_from_setting`] and [`kind_setting_name`];
//! * the artist lookup an artist watch starts from — [`parse_artist_url`],
//!   [`artist_name`] and [`artist_id_for_spotify`] (and the Deezer/YouTube
//!   page then name search behind [`artist_id_for`]) — over the web service,
//!   at most one request a second and naming Downtify in its user agent, as
//!   MusicBrainz's rules ask;
//! * the catalogue — [`release_groups`] lists an artist's whole discography as
//!   [`Group`]s (their own and the ones they are a guest on), [`wanted`] keeps
//!   the artist's own of the asked types, [`release_summary`] shapes one like
//!   the YouTube Music and Deezer discographies, and [`release_group_tracks`]
//!   picks a group's best official edition ([`edition_rank`]) and turns its
//!   tracks into [`Song`]s — the reader behind an artist watch's `mb:`
//!   releases. A cover comes from the Cover Art Archive when there is one.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use downtify_core::naming::{album_artist_fields, file_name_key};

use crate::error::{Result, SourceError};
use crate::http::HttpClient;
use crate::song::Song;

/// The primary types an artist watch downloads (its `release_types`).
pub const PRIMARY_TYPES: [&str; 3] = ["album", "single", "ep"];

/// The secondary types a user can let in, by setting name -> MusicBrainz's.
pub const KINDS: [(&str, &str); 7] = [
    ("mixtape", "mixtape/street"),
    ("soundtrack", "soundtrack"),
    ("live", "live"),
    ("compilation", "compilation"),
    ("remix", "remix"),
    ("dj-mix", "dj-mix"),
    ("demo", "demo"),
];

/// Let in by default: a mixtape or a soundtrack is the artist's own music;
/// live albums, compilations, remixes, DJ mixes and demos repeat it.
pub const DEFAULT_KINDS: [&str; 2] = ["mixtape", "soundtrack"];

/// MusicBrainz's secondary type for a setting name, else `None`.
pub fn kind_value(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    KINDS
        .iter()
        .find(|(setting, _)| *setting == lower)
        .map(|(_, value)| *value)
}

/// The setting name for a MusicBrainz secondary type, else `None`.
pub fn kind_setting_name(value: &str) -> Option<&'static str> {
    KINDS
        .iter()
        .find(|(_, mb)| *mb == value)
        .map(|(setting, _)| *setting)
}

/// The MusicBrainz secondary types a setting lets in (a JSON array of
/// [`KINDS`] names; anything else is [`DEFAULT_KINDS`]). Unknown names are
/// dropped, matching the Python `kinds_from_setting`.
pub fn kinds_from_setting(value: &Value) -> HashSet<String> {
    let items: Vec<String> = match value {
        Value::Array(rows) => rows
            .iter()
            .map(|row| match row {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => DEFAULT_KINDS.iter().map(|name| name.to_string()).collect(),
    };
    items
        .iter()
        .filter_map(|name| kind_value(name))
        .map(str::to_string)
        .collect()
}

// ── The web service ────────────────────────────────────────────────────

/// The web service root.
pub const BASE: &str = "https://musicbrainz.org/ws/2/";
/// The Cover Art Archive root (where a release's front cover lives).
pub const COVER_ART: &str = "https://coverartarchive.org/";
/// Seconds between two requests (MusicBrainz allows one a second).
const INTERVAL: f64 = 1.1;
/// Tries of a request MusicBrainz answers with "slow down".
const RETRIES: usize = 4;
/// The request timeout, in seconds.
const TIMEOUT_SECONDS: u64 = 20;

/// The shared request clock: one request a second, process-wide.
static LAST_REQUEST: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

/// The user agent every request names (MusicBrainz's rules: the app and a
/// contact).
fn user_agent() -> String {
    format!(
        "Downtify/{} ( https://github.com/henriquesebastiao/downtify )",
        downtify_core::config::app::VERSION
    )
}

/// How long to wait before the next request, given how long ago the previous
/// one was sent (the Python `_get`'s pacing).
fn wait_for(previous: Option<Duration>) -> Duration {
    match previous {
        Some(age) => {
            let wait = INTERVAL - age.as_secs_f64();
            if wait > 0.0 {
                Duration::from_secs_f64(wait)
            } else {
                Duration::ZERO
            }
        }
        None => Duration::ZERO,
    }
}

/// How long to sleep after MusicBrainz asked to slow down, on *attempt*
/// (the first is 0).
fn slow_down_wait(attempt: usize) -> Duration {
    Duration::from_secs_f64(INTERVAL * 2.0 * (attempt as f64 + 1.0))
}

/// Wait until MusicBrainz's one-request-a-second rule allows another call.
async fn wait_for_turn() {
    let mut last = LAST_REQUEST.lock().await;
    let wait = wait_for(last.map(|instant| instant.elapsed()));
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    *last = Some(Instant::now());
}

/// One raw web-service GET's outcome: the status code and, for a `2xx`, the
/// JSON body.
pub type AttemptFuture<'a> = Pin<Box<dyn Future<Output = Result<(u16, Value)>> + Send + 'a>>;

/// One raw `HEAD`'s outcome: the address the answer settled on (the Cover Art
/// Archive redirects a cover to its own file).
pub type HeadFuture<'a> = Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

/// The outside world the catalogue reads from — MusicBrainz's web service and
/// the Cover Art Archive — behind a trait so it can be exercised offline.
pub trait Transport: Send + Sync {
    /// GET *path* (relative to [`BASE`]) with *params*, answering the status
    /// code and the body when the request succeeded.
    fn get(&self, path: &str, params: Vec<(String, String)>) -> AttemptFuture<'_>;

    /// HEAD *url* following its redirects, answering the address the answer
    /// settled on (`""` when there is no cover there).
    fn head(&self, url: &str) -> HeadFuture<'_>;
}

/// The live MusicBrainz web service.
#[derive(Clone)]
pub struct HttpWeb {
    client: HttpClient,
}

impl HttpWeb {
    /// A client with the default outbound policy.
    pub fn new() -> Self {
        HttpWeb {
            client: HttpClient::new(),
        }
    }

    /// A client over an existing transport (tests, a shared policy).
    pub fn with_client(client: HttpClient) -> Self {
        HttpWeb { client }
    }
}

impl Default for HttpWeb {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for HttpWeb {
    fn get(&self, path: &str, params: Vec<(String, String)>) -> AttemptFuture<'_> {
        let path = path.to_string();
        Box::pin(async move {
            let url = format!("{BASE}{path}?{}", query_string(&params));
            let response = self
                .client
                .raw()
                .get(&url)
                .header("Accept", "application/json")
                .header("User-Agent", user_agent())
                .timeout(Duration::from_secs(TIMEOUT_SECONDS))
                .send()
                .await
                .map_err(|source| {
                    SourceError::Message(format!("Could not reach MusicBrainz: {source}"))
                })?;
            let status = response.status().as_u16();
            if !response.status().is_success() {
                return Ok((status, Value::Null));
            }
            let body = response.json::<Value>().await.unwrap_or(Value::Null);
            Ok((status, body))
        })
    }

    fn head(&self, url: &str) -> HeadFuture<'_> {
        let url = url.to_string();
        Box::pin(async move {
            let response = self
                .client
                .raw()
                .head(&url)
                .header("User-Agent", user_agent())
                .timeout(Duration::from_secs(TIMEOUT_SECONDS))
                .send()
                .await
                .map_err(|source| {
                    SourceError::Message(format!("Could not reach the Cover Art Archive: {source}"))
                })?;
            if response.status().as_u16() == 200 {
                // reqwest already followed the archive's redirect.
                Ok(response.url().to_string())
            } else {
                Ok(String::new())
            }
        })
    }
}

/// A URL-encoded query string for *params*.
fn query_string(params: &[(String, String)]) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    params
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                utf8_percent_encode(key, NON_ALPHANUMERIC),
                utf8_percent_encode(value, NON_ALPHANUMERIC),
            )
        })
        .collect::<Vec<String>>()
        .join("&")
}

/// A web-service GET as JSON, at most one a second process-wide, retried while
/// MusicBrainz asks to slow down.
async fn get_json(web: &dyn Transport, path: &str, params: &[(String, String)]) -> Result<Value> {
    let mut params: Vec<(String, String)> = params.to_vec();
    params.push(("fmt".to_string(), "json".to_string()));
    for attempt in 0..RETRIES {
        wait_for_turn().await;
        let (status, body) = web.get(path, params.clone()).await?;
        if status == 429 || status == 503 {
            tracing::debug!("MusicBrainz asked to slow down ({path})");
            tokio::time::sleep(slow_down_wait(attempt)).await;
            continue;
        }
        if status == 404 {
            return Err(SourceError::not_found("MusicBrainz", "entity", path));
        }
        if status >= 400 {
            return Err(SourceError::Message(format!(
                "MusicBrainz refused the request ({status})"
            )));
        }
        if !body.is_object() {
            return Err(SourceError::Message(
                "MusicBrainz sent an unreadable answer".to_string(),
            ));
        }
        return Ok(body);
    }
    Err(SourceError::Message(
        "MusicBrainz is busy; try again later".to_string(),
    ))
}

// ── The artist ─────────────────────────────────────────────────────────

/// A MusicBrainz artist page (`musicbrainz.org/artist/<id>`, also on `beta.`
/// and with a trailing tab like `/releases`).
static ARTIST_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)^\s*(?:https?://)?(?:[a-z]+\.)?musicbrainz\.org/artist/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:[/?#].*)?\s*$"#,
    )
    .expect("a valid MusicBrainz artist page regex")
});

/// The artist id of a MusicBrainz artist link, else `None`.
pub fn parse_artist_url(url: &str) -> Option<String> {
    ARTIST_PAGE
        .captures(url)
        .map(|captures| captures[1].to_lowercase())
}

/// A MusicBrainz score, whether the service sent a number or a string.
fn score_of(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

/// The one artist a page (`https://www.deezer.com/artist/…`) is linked to in
/// MusicBrainz, else `""`.
async fn artist_by_url(web: &dyn Transport, resource: &str) -> Result<String> {
    let params = vec![
        ("resource".to_string(), resource.to_string()),
        ("inc".to_string(), "artist-rels".to_string()),
    ];
    let data = match get_json(web, "url", &params).await {
        Ok(data) => data,
        Err(SourceError::NotFound { .. }) => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    let mut found: HashSet<String> = HashSet::new();
    for relation in rows(&data, "relations") {
        if let Some(id) = relation
            .get("artist")
            .and_then(|artist| artist.get("id"))
            .and_then(Value::as_str)
            && !id.is_empty()
        {
            found.insert(id.to_string());
        }
    }
    Ok(if found.len() == 1 {
        found.into_iter().next().unwrap_or_default()
    } else {
        String::new()
    })
}

/// The artist named exactly *name*, when only one such artist matches fully;
/// `""` otherwise (none, or an ambiguous name).
async fn artist_by_name(web: &dyn Transport, name: &str) -> Result<String> {
    let wanted = file_name_key(name);
    if wanted.is_empty() {
        return Ok(String::new());
    }
    let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
    let params = vec![
        ("query".to_string(), format!("artist:\"{quoted}\"")),
        ("limit".to_string(), "10".to_string()),
    ];
    let data = get_json(web, "artist", &params).await?;
    let mut exact: Vec<String> = Vec::new();
    for artist in rows(&data, "artists") {
        if score_of(artist.get("score")) != 100 {
            continue;
        }
        let found = artist.get("name").and_then(Value::as_str).unwrap_or("");
        if file_name_key(found) == wanted {
            exact.push(
                artist
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            );
        }
    }
    Ok(match exact.len() {
        1 if !exact[0].is_empty() => exact.remove(0),
        _ => String::new(),
    })
}

/// The name of MusicBrainz artist *artist_id*. A [`SourceError::NotFound`]
/// means MusicBrainz doesn't have it.
pub async fn artist_name(web: &dyn Transport, artist_id: &str) -> Result<String> {
    let data = get_json(web, &format!("artist/{artist_id}"), &[]).await?;
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        return Err(SourceError::not_found("MusicBrainz", "artist", artist_id));
    }
    Ok(name)
}

/// The one MusicBrainz artist linked to a Spotify artist page, else `""`
/// (MusicBrainz keeps streaming links on most artists).
pub async fn artist_id_for_spotify(web: &dyn Transport, spotify_artist_id: &str) -> Result<String> {
    if spotify_artist_id.is_empty() {
        return Ok(String::new());
    }
    artist_by_url(
        web,
        &format!("https://open.spotify.com/artist/{spotify_artist_id}"),
    )
    .await
}

/// The MusicBrainz artist of a watched artist: through their Deezer page, then
/// their YouTube Music channel, then by name. `""` when none of these settles
/// it.
pub async fn artist_id_for(
    web: &dyn Transport,
    name: &str,
    deezer_id: &str,
    channel_id: &str,
) -> Result<String> {
    let mut pages: Vec<String> = Vec::new();
    if !deezer_id.is_empty() {
        pages.push(format!("https://www.deezer.com/artist/{deezer_id}"));
    }
    if !channel_id.is_empty() {
        pages.push(format!("https://music.youtube.com/channel/{channel_id}"));
    }
    for page in pages {
        let found = artist_by_url(web, &page).await?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    artist_by_name(web, name).await
}

/// The array under *key*, or an empty slice when it is missing or not one.
fn rows<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// `str(value or '')`: the text of a JSON value, `""` for anything falsy.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(true)) => "True".to_string(),
        _ => String::new(),
    }
}

// ── Release groups ─────────────────────────────────────────────────────

/// An artist credit as `(artist id, name, joinphrase)`.
pub type Credit = (String, String, String);

/// An artist credit as `(artist id, name, joinphrase)` rows (`_credit`).
fn credit(credit_json: Option<&Value>) -> Vec<Credit> {
    let mut credit = Vec::new();
    for row in credit_json
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        if !row.is_object() {
            continue;
        }
        let artist = row.get("artist").filter(|artist| artist.is_object());
        let name = {
            let from_row = text_of(row.get("name"));
            if from_row.is_empty() {
                text_of(artist.and_then(|artist| artist.get("name")))
            } else {
                from_row
            }
        };
        credit.push((
            text_of(artist.and_then(|artist| artist.get("id"))),
            name.trim().to_string(),
            text_of(row.get("joinphrase")),
        ));
    }
    credit
}

/// The credit as it is printed: "PARTYNEXTDOOR & Drake" (`credit_text`).
pub fn credit_text(credit: &[Credit]) -> String {
    credit
        .iter()
        .map(|(_id, name, join)| format!("{name}{join}"))
        .collect::<String>()
        .trim()
        .to_string()
}

/// One release group: an album, single or EP with all of its editions
/// (`_group`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The release group's MusicBrainz id.
    pub id: String,
    /// The group's title.
    pub title: String,
    /// The primary type, lowercased (`album`, `single`, `ep`, …).
    pub primary: String,
    /// The secondary types, lowercased (`mixtape/street`, `live`, …).
    pub secondary: Vec<String>,
    /// The first release date (`YYYY`, `YYYY-MM` or `YYYY-MM-DD`).
    pub date: String,
    /// The artist credit, with guests marked by their joinphrase.
    pub credit: Vec<Credit>,
}

/// A release-group row as a [`Group`], `None` without an id or a title
/// (`_group`).
fn group(row: &Value) -> Option<Group> {
    if !row.is_object() {
        return None;
    }
    let id = text_of(row.get("id"));
    let title = text_of(row.get("title"));
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let secondary = row
        .get("secondary-types")
        .and_then(Value::as_array)
        .map(|kinds| {
            kinds
                .iter()
                .filter_map(|kind| {
                    let text = text_of(Some(kind)).trim().to_lowercase();
                    if text.is_empty() { None } else { Some(text) }
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Group {
        id,
        title: title.trim().to_string(),
        primary: text_of(row.get("primary-type")).trim().to_lowercase(),
        secondary,
        date: text_of(row.get("first-release-date")),
        credit: credit(row.get("artist-credit")),
    })
}

/// Every release group MusicBrainz credits *artist_id* on (their own and the
/// ones they are a guest on — see [`credited`]) — `release_groups`.
///
/// Groups made only of bootlegs are left out (`website-default`, the list
/// MusicBrainz's own artist page shows): a big rapper has dozens of fan-made
/// "street" compilations of songs he already released.
pub async fn release_groups(web: &dyn Transport, artist_id: &str) -> Result<Vec<Group>> {
    let mut groups = Vec::new();
    let mut offset = 0usize;
    loop {
        let params = vec![
            ("artist".to_string(), artist_id.to_string()),
            ("inc".to_string(), "artist-credits".to_string()),
            ("limit".to_string(), "100".to_string()),
            ("offset".to_string(), offset.to_string()),
            (
                "release-group-status".to_string(),
                "website-default".to_string(),
            ),
        ];
        let page = get_json(web, "release-group", &params).await?;
        let page_rows = rows(&page, "release-groups");
        groups.extend(page_rows.iter().filter_map(group));
        offset += page_rows.len();
        let count: usize = text_of(page.get("release-group-count"))
            .parse()
            .unwrap_or(0);
        if page_rows.is_empty() || offset >= count {
            return Ok(groups);
        }
    }
}

/// A `feat`/`ft`/`featuring`/`with` joinphrase opening a guest credit
/// (`_GUEST`).
static GUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:feat|ft|featuring|with)\b").expect("a valid guest-credit regex")
});

/// Whether a release group is the artist's own: credited to them, or jointly
/// ("PARTYNEXTDOOR & Drake"), not as a guest ("Rihanna feat. Drake")
/// (`credited`).
pub fn credited(group: &Group, artist_id: &str) -> bool {
    for (artist, _name, join) in &group.credit {
        if artist == artist_id {
            return true;
        }
        if GUEST.is_match(join) {
            return false;
        }
    }
    false
}

/// A group Artist Watch downloads (`wanted`): the artist's own, of one of the
/// watch's *primary* types, and with only secondary types in *kinds* (a
/// remixed mixtape is out unless remixes are let in).
pub fn wanted(group: &Group, artist_id: &str, primary: &[&str], kinds: &HashSet<String>) -> bool {
    primary.contains(&group.primary.as_str())
        && group.secondary.iter().all(|kind| kinds.contains(kind))
        && credited(group, artist_id)
}

/// Python `str.title()` for the plain primary-type words (`album` → `Album`).
fn title_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
        None => String::new(),
    }
}

/// The first four characters of a date (`date[:4]`, the release year).
fn year_of(date: &str) -> String {
    date.chars().take(4).collect()
}

/// A release group as Artist Watch's release summary, the shape the YouTube
/// Music and Deezer discographies have (`release_summary`).
pub fn release_summary(group: &Group) -> Value {
    let release_type = if group.primary == "ep" {
        "EP".to_string()
    } else {
        title_case(&group.primary)
    };
    json!({
        "album_id": &group.id,
        "name": &group.title,
        "artist": credit_text(&group.credit),
        "year": year_of(&group.date),
        "release_date": &group.date,
        "release_type": release_type,
        "kinds": &group.secondary,
        "cover_url": format!("{COVER_ART}release-group/{}/front-250", group.id),
        "url": format!("https://musicbrainz.org/release-group/{}", group.id),
        "source": "musicbrainz",
    })
}

// ── One edition's tracks ───────────────────────────────────────────────

/// The tracks a release holds across its media (`_track_count`).
fn track_count(release: &Value) -> i64 {
    rows(release, "media")
        .iter()
        .filter(|medium| medium.is_object())
        .map(|medium| rows(medium, "tracks").len() as i64)
        .sum()
}

/// How good an official edition of a group is to download (`_edition_rank`):
/// not a clean (edited) version, the most tracks (a deluxe edition holds the
/// standard one), digital, then the earliest. Compared as a tuple, the last
/// field negated so an earlier date sorts higher.
fn edition_rank(release: &Value) -> (bool, i64, bool, i64) {
    let note = text_of(release.get("disambiguation")).to_lowercase();
    let digits: String = text_of(release.get("date"))
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let date_rank = if digits.is_empty() {
        -99_999_999
    } else {
        let mut padded = digits;
        while padded.len() < 8 {
            padded.push('0');
        }
        -padded[..8].parse::<i64>().unwrap_or(0)
    };
    (
        !["clean", "edited", "censored"]
            .iter()
            .any(|word| note.contains(word)),
        track_count(release),
        rows(release, "media")
            .iter()
            .any(|medium| medium.is_object() && text_of(medium.get("format")) == "Digital Media"),
        date_rank,
    )
}

/// The release's front cover on the Cover Art Archive (500 px), as the image's
/// own address — the archive redirects, and the cover download doesn't follow
/// redirects (`_cover_url`). `""` without one.
async fn cover_url(web: &dyn Transport, release_id: &str) -> String {
    let url = format!("{COVER_ART}release/{release_id}/front-500");
    match web.head(&url).await {
        Ok(url) => url,
        Err(error) => {
            tracing::debug!("Cover Art Archive unreachable: {error}");
            String::new()
        }
    }
}

/// A track length in milliseconds, `None` for zero so a missing medium falls
/// back to the recording's own.
fn length_ms(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64).filter(|millis| *millis != 0)
}

/// `round(millis / 1000)` with Python's round-half-to-even, so a `2500` ms
/// track is 2 s, not 3.
fn round_seconds(millis: i64) -> i64 {
    let whole = millis.div_euclid(1000);
    let remainder = millis.rem_euclid(1000);
    match (remainder * 2).cmp(&1000) {
        std::cmp::Ordering::Greater => whole + 1,
        std::cmp::Ordering::Less => whole,
        std::cmp::Ordering::Equal => {
            if whole % 2 == 0 {
                whole
            } else {
                whole + 1
            }
        }
    }
}

/// One edition's tracks as Downtify songs, in order (`_songs`).
fn songs(release: &Value, cover: &str) -> Vec<Song> {
    let album_credit = credit(release.get("artist-credit"));
    let album = text_of(release.get("title")).trim().to_string();
    let date = text_of(release.get("date"));
    let total = track_count(release);
    let fields = album_artist_fields(
        &credit_text(&album_credit),
        album_credit.first().map(|row| row.0.as_str()).unwrap_or(""),
    );
    let mut songs = Vec::new();
    let mut number = 0i64;
    for medium in rows(release, "media") {
        if !medium.is_object() {
            continue;
        }
        for track in rows(medium, "tracks") {
            if !track.is_object() {
                continue;
            }
            number += 1;
            let recording = track.get("recording").filter(|row| row.is_object());
            let credit_rows = {
                let from_track = credit(track.get("artist-credit"));
                if from_track.is_empty() {
                    credit(recording.and_then(|row| row.get("artist-credit")))
                } else {
                    from_track
                }
            };
            let credit_rows = if credit_rows.is_empty() {
                album_credit.clone()
            } else {
                credit_rows
            };
            let title = {
                let from_track = text_of(track.get("title"));
                if from_track.is_empty() {
                    text_of(recording.and_then(|row| row.get("title")))
                } else {
                    from_track
                }
            };
            let recording_id = recording
                .and_then(|row| row.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if recording_id.is_empty() || title.trim().is_empty() || credit_rows.is_empty() {
                continue;
            }
            let millis = length_ms(track.get("length"))
                .or_else(|| length_ms(recording.and_then(|row| row.get("length"))));
            let mut song = Song {
                song_id: format!("mb-{recording_id}"),
                name: title.trim().to_string(),
                album_name: album.clone(),
                cover_url: cover.to_string(),
                duration: millis.map(round_seconds).unwrap_or(0),
                url: format!("https://musicbrainz.org/recording/{recording_id}"),
                year: year_of(&date),
                release_date: date.clone(),
                track_number: Some(number),
                album_track_total: Some(total),
                source: "musicbrainz".to_string(),
                ..Song::default()
            };
            song.set_artists(
                credit_rows
                    .iter()
                    .map(|row| row.1.clone())
                    .filter(|name| !name.is_empty())
                    .collect(),
            );
            song.set_album_artist_fields(&fields);
            songs.push(song);
        }
    }
    songs
}

/// The ISRC strings MusicBrainz lists for recording *recording_id*, raw and
/// unnormalized; `{}` when MusicBrainz can't answer (`_recording_isrcs`).
///
/// AcoustID's `identify` uses this to read the one ISRC a confirmed file's
/// agreeing recordings share; the caller normalizes the codes (that belongs
/// with the tagging crate's ISRC reader).
pub async fn recording_isrcs(web: &dyn Transport, recording_id: &str) -> Vec<String> {
    let params = vec![("inc".to_string(), "isrcs".to_string())];
    let data = match get_json(web, &format!("recording/{recording_id}"), &params).await {
        Ok(data) => data,
        Err(error) => {
            tracing::debug!("MusicBrainz has no ISRCs for {recording_id}: {error}");
            return Vec::new();
        }
    };
    rows(&data, "isrcs")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// `(edition, songs)` for a release group: its best official edition
/// ([`edition_rank`]) and that edition's tracks as Downtify songs, in order.
/// `({}, [])` for a group with no official edition — bootlegs, promos and fan
/// uploads aren't downloaded (`release_group_tracks`).
pub async fn release_group_tracks(
    web: &dyn Transport,
    group_id: &str,
) -> Result<(Value, Vec<Song>)> {
    let params = vec![
        ("release-group".to_string(), group_id.to_string()),
        (
            "inc".to_string(),
            "recordings+artist-credits+isrcs+media".to_string(),
        ),
        ("limit".to_string(), "100".to_string()),
    ];
    let data = get_json(web, "release", &params).await?;
    let releases: Vec<&Value> = rows(&data, "releases")
        .iter()
        .filter(|release| {
            release.is_object() && release.get("status").and_then(Value::as_str) == Some("Official")
        })
        .collect();
    let Some(edition) = releases.iter().copied().reduce(|best, candidate| {
        if edition_rank(candidate) > edition_rank(best) {
            candidate
        } else {
            best
        }
    }) else {
        return Ok((json!({}), Vec::new()));
    };
    let cover = cover_url(web, &text_of(edition.get("id"))).await;
    let songs = songs(edition, &cover);
    Ok((edition.clone(), songs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    /// One scripted answer: a status code, or a `2xx` JSON body.
    #[derive(Clone)]
    enum Answer {
        Status(u16),
        Body(Value),
    }

    /// The params of a request.
    type Params = Vec<(String, String)>;

    /// A recorded call: the path and the params it carried.
    type RecordedCall = (String, Params);

    /// A MusicBrainz web service (and Cover Art Archive) answering from
    /// scripted routes, recording the `(path, params)` of every call. A route
    /// with one answer repeats it; a route with several serves them in order
    /// (the Python suite's lists).
    #[derive(Default)]
    struct FakeWeb {
        routes: StdMutex<HashMap<String, Vec<Answer>>>,
        calls: StdMutex<Vec<RecordedCall>>,
        heads: StdMutex<HashMap<String, String>>,
        head_calls: StdMutex<Vec<String>>,
    }

    impl FakeWeb {
        fn route(&self, path: &str, answers: Vec<Answer>) {
            self.routes
                .lock()
                .unwrap()
                .insert(path.to_string(), answers);
        }

        fn calls(&self) -> Vec<RecordedCall> {
            self.calls.lock().unwrap().clone()
        }

        /// Script the address a `HEAD` of *url* settles on (`""` = no cover).
        fn head_url(&self, url: &str, settled: &str) {
            self.heads
                .lock()
                .unwrap()
                .insert(url.to_string(), settled.to_string());
        }

        fn head_calls(&self) -> Vec<String> {
            self.head_calls.lock().unwrap().clone()
        }
    }

    impl Transport for FakeWeb {
        fn get(&self, path: &str, params: Vec<(String, String)>) -> AttemptFuture<'_> {
            self.calls.lock().unwrap().push((path.to_string(), params));
            let mut routes = self.routes.lock().unwrap();
            let mut answers = routes.remove(path).unwrap_or_default();
            let answer = if answers.is_empty() {
                Answer::Status(404)
            } else if answers.len() == 1 {
                answers[0].clone()
            } else {
                answers.remove(0)
            };
            routes.insert(path.to_string(), answers);
            drop(routes);
            Box::pin(async move {
                Ok(match answer {
                    Answer::Status(code) => (code, Value::Null),
                    Answer::Body(value) => (200, value),
                })
            })
        }

        fn head(&self, url: &str) -> HeadFuture<'_> {
            self.head_calls.lock().unwrap().push(url.to_string());
            let settled = self
                .heads
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .unwrap_or_default();
            Box::pin(async move { Ok(settled) })
        }
    }

    #[test]
    fn a_setting_list_keeps_only_the_known_kinds() {
        let found = kinds_from_setting(&json!(["mixtape", "live", "nonsense"]));
        assert!(found.contains("mixtape/street"));
        assert!(found.contains("live"));
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn names_are_matched_case_insensitively() {
        let found = kinds_from_setting(&json!(["Mixtape", "DEMO"]));
        assert!(found.contains("mixtape/street"));
        assert!(found.contains("demo"));
    }

    #[test]
    fn anything_that_is_not_a_list_falls_back_to_the_defaults() {
        for value in [json!(null), json!("live"), json!(42), json!({"a": 1})] {
            let found = kinds_from_setting(&value);
            assert_eq!(found.len(), DEFAULT_KINDS.len());
            assert!(found.contains("mixtape/street"));
            assert!(found.contains("soundtrack"));
        }
    }

    #[test]
    fn the_two_spellings_translate_both_ways() {
        assert_eq!(kind_value("Mixtape"), Some("mixtape/street"));
        assert_eq!(kind_value("dj-mix"), Some("dj-mix"));
        assert_eq!(kind_value("unknown"), None);
        assert_eq!(kind_setting_name("mixtape/street"), Some("mixtape"));
        assert_eq!(kind_setting_name("live"), Some("live"));
        assert_eq!(kind_setting_name("nope"), None);
    }

    const DRAKE: &str = "9fff2f8a-21e6-47de-a2b8-7f449929d43f";

    #[test]
    fn the_user_agent_names_downtify_and_its_home() {
        let agent = user_agent();
        assert!(agent.starts_with("Downtify/"));
        assert!(agent.contains("github.com/henriquesebastiao/downtify"));
    }

    #[test]
    fn the_request_pace_keeps_a_second_between_calls() {
        assert_eq!(wait_for(None), Duration::ZERO);
        assert_eq!(wait_for(Some(Duration::from_secs(5))), Duration::ZERO);
        let wait = wait_for(Some(Duration::from_millis(200)));
        assert!(wait > Duration::from_millis(850), "{wait:?}");
        assert!(wait < Duration::from_millis(950), "{wait:?}");
    }

    #[tokio::test]
    async fn every_request_asks_for_json() {
        let web = FakeWeb::default();
        web.route("url", vec![Answer::Body(json!({"relations": []}))]);
        assert_eq!(
            artist_by_url(&web, "https://example.com").await.unwrap(),
            ""
        );
        let calls = web.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "url");
        assert!(
            calls[0]
                .1
                .iter()
                .any(|(key, value)| key == "fmt" && value == "json")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_down_is_retried_and_a_busy_service_gives_up() {
        let web = FakeWeb::default();
        web.route(
            "artist",
            vec![
                Answer::Status(503),
                Answer::Status(503),
                Answer::Body(json!({"artists": []})),
            ],
        );
        assert_eq!(artist_by_name(&web, "Drake").await.unwrap(), "");
        assert_eq!(web.calls().len(), 3);

        let busy = FakeWeb::default();
        busy.route("artist", vec![Answer::Status(503); RETRIES]);
        let error = artist_by_name(&busy, "Drake").await.unwrap_err();
        assert!(error.to_string().contains("busy"), "{error}");

        let missing = FakeWeb::default();
        missing.route("url", vec![Answer::Status(404)]);
        assert_eq!(
            artist_by_url(&missing, "https://example.com")
                .await
                .unwrap(),
            ""
        );
    }

    #[tokio::test]
    async fn the_artist_comes_from_their_deezer_page_first() {
        let web = FakeWeb::default();
        web.route(
            "url",
            vec![Answer::Body(
                json!({"relations": [{"artist": {"id": DRAKE, "name": "Drake"}}]}),
            )],
        );
        assert_eq!(
            artist_id_for(&web, "Drake", "1", "UC1").await.unwrap(),
            DRAKE
        );
        let calls = web.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].1.iter().any(|(_, value)| value.contains("deezer")));
    }

    #[tokio::test]
    async fn the_channel_is_asked_when_the_deezer_page_does_not_answer() {
        let web = FakeWeb::default();
        web.route(
            "url",
            vec![
                Answer::Status(404),
                Answer::Body(json!({"relations": [{"artist": {"id": DRAKE}}]})),
            ],
        );
        assert_eq!(
            artist_id_for(&web, "Drake", "1", "UC1").await.unwrap(),
            DRAKE
        );
        let calls = web.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].1.iter().any(|(_, value)| value.contains("deezer")));
        assert!(
            calls[1]
                .1
                .iter()
                .any(|(_, value)| value.contains("youtube"))
        );
    }

    #[tokio::test]
    async fn the_name_search_is_the_last_resort() {
        let web = FakeWeb::default();
        web.route(
            "artist",
            vec![Answer::Body(
                json!({"artists": [{"id": DRAKE, "name": "Drake", "score": 100}]}),
            )],
        );
        assert_eq!(artist_id_for(&web, "Drake", "", "").await.unwrap(), DRAKE);
        let calls = web.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "artist");
        assert!(
            calls[0]
                .1
                .iter()
                .any(|(_, value)| value == "artist:\"Drake\"")
        );
    }

    #[tokio::test]
    async fn a_page_linked_to_two_artists_settles_nothing() {
        let web = FakeWeb::default();
        web.route(
            "url",
            vec![Answer::Body(
                json!({"relations": [{"artist": {"id": "a"}}, {"artist": {"id": "b"}}]}),
            )],
        );
        assert_eq!(
            artist_by_url(&web, "https://example.com").await.unwrap(),
            ""
        );

        let one = FakeWeb::default();
        one.route(
            "url",
            vec![Answer::Body(
                json!({"relations": [{"artist": {"id": "a"}}, {"artist": {"id": "a"}}]}),
            )],
        );
        assert_eq!(
            artist_by_url(&one, "https://example.com").await.unwrap(),
            "a"
        );
    }

    #[tokio::test]
    async fn two_artists_with_the_same_name_settle_nothing() {
        let web = FakeWeb::default();
        web.route(
            "artist",
            vec![Answer::Body(json!({"artists": [
                {"id": "a", "name": "Portishead", "score": 100},
                {"id": "b", "name": "Portishead", "score": 100},
            ]}))],
        );
        assert_eq!(artist_by_name(&web, "Portishead").await.unwrap(), "");
    }

    #[tokio::test]
    async fn only_a_full_score_with_the_same_name_counts() {
        let web = FakeWeb::default();
        web.route(
            "artist",
            vec![Answer::Body(json!({"artists": [
                {"id": "a", "name": "Portishead", "score": 100},
                {"id": "b", "name": "Portishead Tribute", "score": 90},
            ]}))],
        );
        assert_eq!(artist_by_name(&web, "Portishead").await.unwrap(), "a");
    }

    #[tokio::test]
    async fn a_spotify_artist_link_looks_for_its_musicbrainz_page() {
        let web = FakeWeb::default();
        web.route("url", vec![Answer::Status(404)]);
        assert_eq!(artist_id_for_spotify(&web, "abc").await.unwrap(), "");
        assert!(
            web.calls()[0]
                .1
                .iter()
                .any(|(_, value)| value.contains("open.spotify.com/artist/abc"))
        );

        let none = FakeWeb::default();
        assert_eq!(artist_id_for_spotify(&none, "").await.unwrap(), "");
        assert!(none.calls().is_empty());
    }

    #[tokio::test]
    async fn an_artist_name_is_read_from_their_page() {
        let web = FakeWeb::default();
        web.route(
            &format!("artist/{DRAKE}"),
            vec![Answer::Body(json!({"name": "  Drake  "}))],
        );
        assert_eq!(artist_name(&web, DRAKE).await.unwrap(), "Drake");
        assert_eq!(web.calls()[0].0, format!("artist/{DRAKE}"));

        let empty = FakeWeb::default();
        empty.route(&format!("artist/{DRAKE}"), vec![Answer::Body(json!({}))]);
        assert!(matches!(
            artist_name(&empty, DRAKE).await,
            Err(SourceError::NotFound { .. })
        ));
    }

    #[test]
    fn an_artist_page_url_gives_up_its_id() {
        for url in [
            format!("https://musicbrainz.org/artist/{DRAKE}"),
            format!("musicbrainz.org/artist/{DRAKE}"),
            format!("https://beta.musicbrainz.org/artist/{DRAKE}/releases"),
            format!(" https://musicbrainz.org/artist/{DRAKE}#x "),
        ] {
            assert_eq!(parse_artist_url(&url).as_deref(), Some(DRAKE), "{url}");
        }
        assert_eq!(
            parse_artist_url("https://musicbrainz.org/release/abc"),
            None
        );
        assert_eq!(parse_artist_url("https://open.spotify.com/artist/x"), None);
    }

    #[test]
    fn a_credit_prints_as_one_string() {
        let credit = vec![
            (
                "id-a".to_string(),
                "PARTYNEXTDOOR".to_string(),
                " & ".to_string(),
            ),
            ("id-b".to_string(), "Drake".to_string(), String::new()),
        ];
        assert_eq!(credit_text(&credit), "PARTYNEXTDOOR & Drake");
        assert_eq!(credit_text(&[]), "");
    }

    #[test]
    fn only_the_artists_own_groups_are_wanted() {
        let kinds: HashSet<String> = ["mixtape/street".to_string(), "soundtrack".to_string()]
            .into_iter()
            .collect();
        let own = group(&json!({
            "id": "g1",
            "title": "Views",
            "primary-type": "Album",
            "secondary-types": [],
            "first-release-date": "2016-04-29",
            "artist-credit": [{"artist": {"id": DRAKE, "name": "Drake"}}],
        }))
        .unwrap();
        assert!(credited(&own, DRAKE));
        assert!(wanted(&own, DRAKE, &PRIMARY_TYPES, &kinds));

        // A joint credit ("PARTYNEXTDOOR & Drake") is still the artist's own.
        let joint = group(&json!({
            "id": "g2",
            "title": "Loyal",
            "primary-type": "single",
            "artist-credit": [
                {"artist": {"id": "id-other", "name": "PARTYNEXTDOOR"}, "joinphrase": " & "},
                {"artist": {"id": DRAKE, "name": "Drake"}},
            ],
        }))
        .unwrap();
        assert!(credited(&joint, DRAKE));

        // A guest spot is not: the artist is credited after a "feat".
        let guest = group(&json!({
            "id": "g3",
            "title": "Work",
            "primary-type": "single",
            "artist-credit": [
                {"artist": {"id": "rihanna", "name": "Rihanna"}, "joinphrase": " feat. "},
                {"artist": {"id": DRAKE, "name": "Drake"}},
            ],
        }))
        .unwrap();
        assert!(!credited(&guest, DRAKE));
        assert!(!wanted(&guest, DRAKE, &PRIMARY_TYPES, &kinds));

        // A kind the watch doesn't let in keeps the group out.
        let live = group(&json!({
            "id": "g4",
            "title": "Live",
            "primary-type": "album",
            "secondary-types": ["Live"],
            "artist-credit": [{"artist": {"id": DRAKE, "name": "Drake"}}],
        }))
        .unwrap();
        assert!(!wanted(&live, DRAKE, &PRIMARY_TYPES, &kinds));
    }

    #[test]
    fn the_release_summary_matches_the_other_catalogues() {
        let album = release_summary(
            &group(&json!({
                "id": "g1",
                "title": "Take Care",
                "primary-type": "Album",
                "secondary-types": [],
                "first-release-date": "2011-11-15",
                "artist-credit": [{"artist": {"id": DRAKE, "name": "Drake"}}],
            }))
            .unwrap(),
        );
        assert_eq!(album["album_id"], "g1");
        assert_eq!(album["name"], "Take Care");
        assert_eq!(album["artist"], "Drake");
        assert_eq!(album["year"], "2011");
        assert_eq!(album["release_date"], "2011-11-15");
        assert_eq!(album["release_type"], "Album");
        assert_eq!(album["kinds"], json!([]));
        assert_eq!(
            album["cover_url"],
            "https://coverartarchive.org/release-group/g1/front-250"
        );
        assert_eq!(album["url"], "https://musicbrainz.org/release-group/g1");
        assert_eq!(album["source"], "musicbrainz");

        let ep = release_summary(
            &group(&json!({
                "id": "g2",
                "title": "So Far Gone",
                "primary-type": "EP",
                "artist-credit": [{"artist": {"id": DRAKE}}],
            }))
            .unwrap(),
        );
        assert_eq!(ep["release_type"], "EP");
    }

    #[test]
    fn a_track_length_rounds_to_the_nearest_second() {
        assert_eq!(round_seconds(180_000), 180);
        assert_eq!(round_seconds(1_400), 1);
        assert_eq!(round_seconds(1_500), 2); // .5 with an odd whole rounds up
        assert_eq!(round_seconds(2_500), 2); // .5 with an even whole stays
        assert_eq!(round_seconds(3_500), 4);
    }

    /// *n* tracks, each carrying its own recording (`prefix` numbers them).
    fn tracks(n: usize, prefix: &str) -> Vec<Value> {
        (1..=n)
            .map(|index| {
                json!({
                    "title": format!("{prefix} {index}"),
                    "length": 180_000,
                    "recording": {"id": format!("rec-{prefix}-{index}")},
                })
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_discography_is_paged() {
        let web = FakeWeb::default();
        let first: Vec<Value> = (0..100)
            .map(|index| json!({"id": format!("g{index}"), "title": format!("Release {index}")}))
            .collect();
        let second: Vec<Value> = (100..150)
            .map(|index| json!({"id": format!("g{index}"), "title": format!("Release {index}")}))
            .collect();
        web.route(
            "release-group",
            vec![
                Answer::Body(json!({"release-groups": first, "release-group-count": 150})),
                Answer::Body(json!({"release-groups": second, "release-group-count": 150})),
            ],
        );
        let groups = release_groups(&web, DRAKE).await.unwrap();
        assert_eq!(groups.len(), 150);
        let calls = web.calls();
        assert_eq!(calls.len(), 2);
        let offsets: Vec<&str> = calls
            .iter()
            .map(|(_path, params)| {
                params
                    .iter()
                    .find(|(key, _)| key == "offset")
                    .map(|(_, value)| value.as_str())
                    .unwrap_or("")
            })
            .collect();
        assert_eq!(offsets, vec!["0", "100"]);
        assert!(calls.iter().all(|(_path, params)| {
            params
                .iter()
                .any(|(key, value)| key == "release-group-status" && value == "website-default")
        }));
    }

    #[tokio::test(start_paused = true)]
    async fn the_explicit_official_edition_with_the_most_tracks_wins() {
        let web = FakeWeb::default();
        // A clean 12-track CD, an explicit 14-track digital deluxe (two
        // discs), and a bootleg that is out on its status alone.
        web.route(
            "release",
            vec![Answer::Body(json!({
                "releases": [
                    {
                        "id": "clean",
                        "status": "Official",
                        "disambiguation": "clean version",
                        "date": "2016-04-29",
                        "artist-credit": [{"artist": {"id": DRAKE, "name": "Drake"}}],
                        "title": "Views",
                        "media": [{"format": "CD", "tracks": tracks(12, "clean")}],
                    },
                    {
                        "id": "deluxe",
                        "status": "Official",
                        "date": "2016-04-29",
                        "artist-credit": [{"artist": {"id": DRAKE, "name": "Drake"}}],
                        "title": "Views",
                        "media": [
                            {"format": "Digital Media", "tracks": tracks(8, "one")},
                            {"format": "Digital Media", "tracks": tracks(6, "two")},
                        ],
                    },
                    {
                        "id": "bootleg",
                        "status": "Bootleg",
                        "date": "2016-01-01",
                        "media": [{"format": "CD", "tracks": tracks(20, "boot")}],
                    },
                ],
            }))],
        );
        web.head_url(
            "https://coverartarchive.org/release/deluxe/front-500",
            "https://archive.org/cover/deluxe.jpg",
        );
        let (edition, songs) = release_group_tracks(&web, "g1").await.unwrap();
        assert_eq!(edition["id"], "deluxe");
        assert_eq!(songs.len(), 14);
        assert_eq!(songs[0].track_number, Some(1));
        assert_eq!(songs[7].track_number, Some(8));
        assert_eq!(songs[8].track_number, Some(9)); // numbered through both discs
        assert_eq!(songs[13].track_number, Some(14));
        assert!(songs.iter().all(|song| song.album_track_total == Some(14)));
        assert_eq!(songs[0].cover_url, "https://archive.org/cover/deluxe.jpg");
        assert_eq!(songs[0].source, "musicbrainz");
        assert_eq!(songs[0].album_name, "Views");
        assert_eq!(songs[0].album_artist.as_deref(), Some("Drake"));
        assert_eq!(songs[0].artists, vec!["Drake".to_string()]);
        assert_eq!(songs[0].song_id, "mb-rec-one-1");
        assert_eq!(songs[0].year, "2016");
        assert_eq!(songs[0].duration, 180);
        assert!(
            web.head_calls()
                .iter()
                .any(|url| url == "https://coverartarchive.org/release/deluxe/front-500")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_group_without_an_official_edition_reads_nothing() {
        let web = FakeWeb::default();
        web.route(
            "release",
            vec![Answer::Body(json!({
                "releases": [{"id": "b", "status": "Bootleg", "media": []}],
            }))],
        );
        let (edition, songs) = release_group_tracks(&web, "g1").await.unwrap();
        assert!(edition.as_object().is_some_and(|map| map.is_empty()));
        assert!(songs.is_empty());
        assert!(web.head_calls().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_track_without_a_recording_is_skipped() {
        let web = FakeWeb::default();
        web.route(
            "release",
            vec![Answer::Body(json!({
                "releases": [{
                    "id": "r1",
                    "status": "Official",
                    "date": "2020",
                    "artist-credit": [{"artist": {"id": DRAKE, "name": "Drake"}}],
                    "title": "Album",
                    "media": [{"tracks": [
                        {"title": "Kept", "recording": {"id": "rec-1"}},
                        {"title": "No recording"},
                    ]}],
                }],
            }))],
        );
        let (_edition, songs) = release_group_tracks(&web, "g1").await.unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].name, "Kept");
        assert_eq!(songs[0].track_number, Some(1));
        assert_eq!(songs[0].album_track_total, Some(2)); // both rows count
        assert_eq!(songs[0].cover_url, ""); // no cover scripted
        assert_eq!(songs[0].year, "2020");
    }

    #[tokio::test]
    async fn a_recording_lists_its_own_isrcs() {
        let web = FakeWeb::default();
        web.route(
            "recording/mbid-1",
            vec![Answer::Body(
                json!({"id": "mbid-1", "isrcs": ["US-CM5-16-00061", "USCM51600062"]}),
            )],
        );
        let codes = recording_isrcs(&web, "mbid-1").await;
        assert_eq!(codes, vec!["US-CM5-16-00061", "USCM51600062"]);
        // It asks for the isrcs include only.
        let calls = web.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "recording/mbid-1");
        assert!(
            calls[0]
                .1
                .iter()
                .any(|(key, value)| key == "inc" && value == "isrcs")
        );
    }

    #[tokio::test]
    async fn a_recording_musicbrainz_cannot_answer_gives_no_isrcs() {
        let web = FakeWeb::default();
        web.route("recording/missing", vec![Answer::Status(404)]);
        assert!(recording_isrcs(&web, "missing").await.is_empty());
    }
}
