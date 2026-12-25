//! iTunes Search metadata (`EXT-07`, `RES-01`).
//!
//! Ports `downtify/metadata/itunes.py`: the keyless iTunes Search API lookup
//! behind the genre, cover-art, podcast-feed and store-link helpers, with the
//! same module-level caches, rate pacer, retry policy and name matching.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tracing::{debug, info};

use crate::error::{Result, SourceError};
use crate::http::HttpClient;

const ITUNES_SEARCH_URL: &str = "https://itunes.apple.com/search";
const TIMEOUT: u64 = 10; // seconds
const MIN_INTERVAL: f64 = 0.35; // seconds between API calls (rate-limit courtesy)
// A rate-limited request (HTTP 429, or the 403 Apple sometimes answers
// with instead) is tried again after these waits, in seconds.
const RETRY_STATUSES: [u16; 2] = [403, 429];
const RETRY_WAITS: [f64; 2] = [2.0, 5.0];

// ── In-memory cache ────────────────────────────────────────────────
// key = "normalized_artist|normalized_album" → genre string.
// Avoids repeated API calls when downloading a full album (all tracks
// share the same album and therefore the same genre).
static GENRE_CACHE: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Same idea for cover art, which a library upgrade asks about once per
// track: every track of an album shares one artwork URL.
static ARTWORK_CACHE: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Timestamp of the last outgoing request – used for rate pacing.
static LAST_REQUEST_TIME: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

/// `quote_plus`-style encoding: everything but the unreserved set is
/// percent-encoded, and spaces become `+`.
const QUOTE_PLUS_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn quote_plus(input: &str) -> String {
    utf8_percent_encode(input, QUOTE_PLUS_SET)
        .to_string()
        .replace("%20", "+")
}

/// A JSON string field as `&str`, empty for `null`/non-string — the shape of
/// the Python `str(row.get('x') or '')`/`.get('x', '')` accesses.
fn opt_str(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

// ── Text normalisation ────────────────────────────────────────────
static PARENTHETICAL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\(.*?\)").expect("valid regex"));
static BRACKETED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\[.*?\]").expect("valid regex"));
static FEAT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(feat\.?|ft\.?)\b.*").expect("valid regex"));
static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));

/// Whether `c` is a combining mark (Unicode `Mn`) the accent fold drops.
///
/// The Python original strips every `Mn`; this covers the diacritic blocks
/// that precomposed Latin text decomposes into.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

/// Fold a precomposed Latin-1 Supplement / Latin Extended-A letter to its
/// unaccented base, for the NFKD + strip-combining-marks step.
///
/// Letters with no canonical decomposition (`æ œ ø ð þ đ ħ ı ĸ ł ŋ ŧ`) are
/// left as-is, matching `unicodedata.normalize('NFKD', …)`; `ß` and the `Ĳ`/`ŉ`
/// ligatures are folded as `casefold()` would.
fn fold_latin(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{00C0}'..='\u{00C5}'
        | '\u{00E0}'..='\u{00E5}'
        | '\u{0100}'..='\u{0105}'
        | '\u{00AA}' => "a",
        '\u{00C7}' | '\u{00E7}' | '\u{0106}'..='\u{010D}' => "c",
        '\u{00C8}'..='\u{00CB}' | '\u{00E8}'..='\u{00EB}' | '\u{0112}'..='\u{011B}' => "e",
        '\u{00CC}'..='\u{00CF}' | '\u{00EC}'..='\u{00EF}' | '\u{0128}'..='\u{0130}' => "i",
        '\u{010E}'..='\u{010F}' => "d",
        '\u{011C}'..='\u{0123}' => "g",
        '\u{0124}'..='\u{0125}' => "h",
        '\u{0132}'..='\u{0133}' => "ij",
        '\u{0134}'..='\u{0135}' => "j",
        '\u{0136}'..='\u{0137}' => "k",
        '\u{0139}'..='\u{0140}' => "l",
        '\u{00D1}' | '\u{00F1}' | '\u{0143}'..='\u{0149}' => "n",
        '\u{00D2}'..='\u{00D6}'
        | '\u{00F2}'..='\u{00F6}'
        | '\u{014C}'..='\u{0151}'
        | '\u{00BA}' => "o",
        '\u{0154}'..='\u{0159}' => "r",
        '\u{015A}'..='\u{0161}' | '\u{017F}' => "s",
        '\u{00DF}' => "ss",
        '\u{0162}'..='\u{0165}' => "t",
        '\u{00D9}'..='\u{00DC}' | '\u{00F9}'..='\u{00FC}' | '\u{0168}'..='\u{0173}' => "u",
        '\u{0174}'..='\u{0175}' => "w",
        '\u{00DD}' | '\u{00FD}' | '\u{00FF}' | '\u{0176}'..='\u{0178}' => "y",
        '\u{0179}'..='\u{017E}' => "z",
        _ => return None,
    })
}

/// Lowercase, strip accents, collapse whitespace.
fn normalise(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    // Decompose → strip combining marks → recompose
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        if is_combining_mark(c) {
            continue;
        }
        match fold_latin(c) {
            Some(replacement) => folded.push_str(replacement),
            None => folded.push(c),
        }
    }
    let folded = folded.to_lowercase();
    // Remove common noise: feat., ft., parenthetical extras
    let folded = PARENTHETICAL_RE.replace_all(&folded, "");
    let folded = BRACKETED_RE.replace_all(&folded, "");
    let folded = FEAT_RE.replace_all(&folded, "");
    WHITESPACE_RE.replace_all(&folded, " ").trim().to_string()
}

/// Fuzzy comparison after normalisation.
fn names_match(a: &str, b: &str) -> bool {
    let na = normalise(a);
    let nb = normalise(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    // One contains the other (handles "The Night Owls" vs
    // "The Night Owls & …" or "Do I Still Recall?" vs
    // "Do I Still Recall? - Single Version").
    na.contains(&nb) || nb.contains(&na)
}

// ── iTunes API call ───────────────────────────────────────────────
/// GET a URL as JSON with a per-request timeout, mapping failures to
/// [`SourceError`] (the original's `httpx.get(url, timeout=…)` +
/// `raise_for_status()` + `.json()`).
async fn get_json_with_timeout(
    client: &HttpClient,
    url: &str,
    headers: HeaderMap,
    timeout_secs: u64,
) -> Result<Value> {
    let response = client
        .raw()
        .get(url)
        .headers(headers)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
        .map_err(|source| SourceError::http(url, source))?;
    let response = response
        .error_for_status()
        .map_err(|source| SourceError::http(url, source))?;
    response
        .json::<Value>()
        .await
        .map_err(|source| SourceError::http(url, source))
}

/// The HTTP status a failed request carried, `0` when none (Python's
/// `getattr(getattr(exc, 'response', None), 'status_code', 0)`).
fn http_status(error: &SourceError) -> u16 {
    match error {
        SourceError::Http { source, .. } => source.status().map(|s| s.as_u16()).unwrap_or(0),
        _ => 0,
    }
}

/// The wait before retrying a rate-limited request, or `None` when the status
/// isn't a retryable one (or the retries are exhausted).
fn retry_wait(status: u16, attempt: usize) -> Option<f64> {
    if RETRY_STATUSES.contains(&status) && attempt < RETRY_WAITS.len() {
        Some(RETRY_WAITS[attempt])
    } else {
        None
    }
}

/// Block until at least [`MIN_INTERVAL`] seconds have elapsed since the last
/// request.
async fn rate_wait() {
    let wait = {
        let last = LAST_REQUEST_TIME.lock().unwrap();
        match *last {
            Some(previous) => Duration::from_secs_f64(MIN_INTERVAL)
                .checked_sub(previous.elapsed())
                .unwrap_or(Duration::ZERO),
            None => Duration::ZERO,
        }
    };
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    *LAST_REQUEST_TIME.lock().unwrap() = Some(Instant::now());
}

/// Call the iTunes Search API and return the `results` list, or `None` when
/// the request failed (rate limit, network) rather than found nothing.
///
/// *country* picks the store (two letters; Apple's default, `US`, when empty)
/// - its prices, currency and links.
async fn search_or_none(
    client: &HttpClient,
    query: &str,
    limit: usize,
    entity: &str,
    country: &str,
) -> Result<Option<Vec<Value>>> {
    rate_wait().await;
    let mut params = format!("term={}&entity={entity}&limit={limit}", quote_plus(query));
    if !country.is_empty() {
        params.push_str(&format!("&country={country}"));
    }
    let url = format!("{ITUNES_SEARCH_URL}?{params}");
    debug!("iTunes lookup: {url}");
    let data: Value = {
        let mut attempt = 0usize;
        loop {
            match get_json_with_timeout(client, &url, HeaderMap::new(), TIMEOUT).await {
                Ok(value) => break value,
                Err(error) => {
                    let status = http_status(&error);
                    if let Some(wait) = retry_wait(status, attempt) {
                        // Apple's limit is per minute: a short wait usually clears it.
                        tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                        attempt += 1;
                        continue;
                    }
                    debug!("iTunes Search API failed");
                    return Ok(None);
                }
            }
        }
    };
    if !data.is_object() {
        return Ok(None);
    }
    let results = data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let preview: String = query.chars().take(100).collect();
    debug!(
        "iTunes Search returned {} result(s) for q={preview:?}",
        results.len()
    );
    Ok(Some(results))
}

/// [`search_or_none`] read as an empty list when the request failed.
async fn search_itunes(
    client: &HttpClient,
    query: &str,
    limit: usize,
    entity: &str,
    country: &str,
) -> Result<Vec<Value>> {
    Ok(search_or_none(client, query, limit, entity, country)
        .await?
        .unwrap_or_default())
}

// ── Best-match selection ──────────────────────────────────────────
/// Return the result whose artist + track name best match.
fn pick_best(results: &[Value], artist: &str, title: &str) -> Option<Value> {
    for r in results {
        if opt_str(r.get("wrapperType")) != "track" {
            continue;
        }
        if opt_str(r.get("kind")) != "song" {
            continue;
        }
        let r_artist = opt_str(r.get("artistName"));
        let r_title = opt_str(r.get("trackName"));
        if names_match(r_artist, artist) && names_match(r_title, title) {
            return Some(r.clone());
        }
    }
    // Fallback: accept any result whose title matches (artist may
    // differ due to "feat." / collaboration discrepancies).
    for r in results {
        if opt_str(r.get("wrapperType")) != "track" || opt_str(r.get("kind")) != "song" {
            continue;
        }
        if names_match(opt_str(r.get("trackName")), title) {
            return Some(r.clone());
        }
    }
    None
}

// ── Public API ────────────────────────────────────────────────────
/// Return the genre string for *song*, or `""` if unavailable.
///
/// *song* is the standard Downtify track dict with at least `name`, `artists`
/// (list[str]) and optionally `album_name`.
pub async fn fetch_genre(client: &HttpClient, song: &Value) -> Result<String> {
    let artists: Vec<String> = song
        .get("artists")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let artist = artists
        .first()
        .cloned()
        .unwrap_or_else(|| opt_str(song.get("artist")).to_string());
    let title = opt_str(song.get("name")).to_string();
    let album = opt_str(song.get("album_name")).to_string();

    if artist.is_empty() && title.is_empty() {
        return Ok(String::new());
    }

    // ── Check album-level cache first ─────────────────────────────
    let cache_key = if album.is_empty() {
        String::new()
    } else {
        format!("{}|{}", normalise(&artist), normalise(&album))
    };
    if !cache_key.is_empty() {
        let cached = GENRE_CACHE.lock().unwrap().get(&cache_key).cloned();
        if let Some(cached) = cached {
            debug!("iTunes genre cache hit: {cache_key} → {cached:?}");
            return Ok(cached);
        }
    }

    // ── Search iTunes ─────────────────────────────────────────────
    let query = format!("{artist} {title}");
    let results = search_itunes(client, query.trim(), 5, "song", "").await?;
    let mut best = pick_best(&results, &artist, &title);

    if best.is_none() && !album.is_empty() {
        // Retry with album name in query for disambiguation.
        let query_alt = format!("{artist} {title} {album}");
        let results_alt = search_itunes(client, query_alt.trim(), 5, "song", "").await?;
        best = pick_best(&results_alt, &artist, &title);
    }

    let genre = if let Some(matched) = best.as_ref() {
        let genre = opt_str(matched.get("primaryGenreName")).trim().to_string();
        info!("iTunes genre resolved: {title:?} by {artist:?} → {genre:?}");
        genre
    } else {
        info!("iTunes genre: no match for {title:?} by {artist:?}");
        String::new()
    };

    // ── Populate album cache ──────────────────────────────────────
    if !cache_key.is_empty() {
        let mut cache = GENRE_CACHE.lock().unwrap();
        if genre.is_empty() {
            // Negative cache: avoid retrying the same album repeatedly.
            cache.entry(cache_key).or_default();
        } else {
            cache.insert(cache_key, genre.clone());
        }
    }

    Ok(genre)
}

// ── Cover art ─────────────────────────────────────────────────────
//: Every artwork URL iTunes returns ends in `<size>x<size>bb.<ext>`;
//: asking for a larger size returns a genuinely larger image, up to the
//: original master (commonly 1400px, sometimes 3000px).
static ARTWORK_SIZE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/\d+x\d+bb\.(jpg|png)$").expect("valid regex"));

/// Rewrite an iTunes artwork URL to ask for a `size`-pixel square.
pub fn artwork_url_at(url: &str, size: u32) -> String {
    if url.is_empty() {
        return String::new();
    }
    ARTWORK_SIZE_SUFFIX
        .replace_all(url, |caps: &regex::Captures| {
            format!("/{size}x{size}bb.{}", &caps[1])
        })
        .into_owned()
}

/// Whether a lookup's outcome is worth remembering: a genuine no-match
/// (`failed` false, empty `base`) is, but a failed request is not - that would
/// leave the whole album without iTunes art.
fn cache_artwork_result(base: &str, failed: bool) -> bool {
    !base.is_empty() || !failed
}

/// Search the iTunes podcast directory for *query*.
///
/// Keyless, like the song search above. Each result carries a `feedUrl` - the
/// show's public RSS feed - when one is on file; Spotify-exclusive shows and
/// other feed-less listings come back without it, which callers must treat as
/// "can't be downloaded" rather than retrying or guessing a feed.
pub async fn search_podcasts(client: &HttpClient, query: &str, limit: usize) -> Result<Vec<Value>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    rate_wait().await;
    let params = format!(
        "term={}&entity=podcast&limit={}",
        quote_plus(query),
        limit.max(1)
    );
    let url = format!("{ITUNES_SEARCH_URL}?{params}");
    let results = match get_json_with_timeout(client, &url, HeaderMap::new(), TIMEOUT).await {
        Ok(data) => data
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Err(_) => {
            debug!("iTunes podcast search failed");
            return Ok(Vec::new());
        }
    };
    Ok(results
        .into_iter()
        .filter(|r| {
            r.get("feedUrl")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
        .collect())
}

/// The best iTunes match for a show name, or `None`.
///
/// Used to turn a Spotify show/episode link - which only ever gives a name,
/// never a feed - into an RSS feed URL. Matching is the same "does the name
/// line up" heuristic as songs; a podcast can't be disambiguated by album the
/// way a song can, so a false-positive match here means the wrong show's
/// episodes.
pub async fn resolve_podcast_feed(client: &HttpClient, show_name: &str) -> Result<Option<Value>> {
    let name = show_name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    for r in search_podcasts(client, name, 10).await? {
        if names_match(opt_str(r.get("collectionName")), name) {
            return Ok(Some(json!({
                "name": r.get("collectionName").and_then(Value::as_str).unwrap_or(name),
                "author": opt_str(r.get("artistName")),
                "feed_url": opt_str(r.get("feedUrl")),
                "artwork_url": opt_str(r.get("artworkUrl600")),
            })));
        }
    }
    info!("iTunes podcast: no feed match for {name:?}");
    Ok(None)
}

/// Return an iTunes cover URL for *song* at *size* px, or `""`.
///
/// Same matching as [`fetch_genre`]: artist and title must line up, with a
/// title-only fallback for differing "feat." credits.
pub async fn fetch_artwork_url(client: &HttpClient, song: &Value, size: u32) -> Result<String> {
    let artists: Vec<String> = song
        .get("artists")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let artist = artists
        .first()
        .cloned()
        .unwrap_or_else(|| opt_str(song.get("artist")).to_string());
    let title = {
        let name = opt_str(song.get("name"));
        if name.is_empty() {
            opt_str(song.get("title")).to_string()
        } else {
            name.to_string()
        }
    };
    let album = {
        let album_name = opt_str(song.get("album_name"));
        if album_name.is_empty() {
            opt_str(song.get("album")).to_string()
        } else {
            album_name.to_string()
        }
    };

    if title.is_empty() {
        return Ok(String::new());
    }

    let cache_key = if album.is_empty() {
        String::new()
    } else {
        format!("{}|{}", normalise(&artist), normalise(&album))
    };
    if !cache_key.is_empty() {
        let cached = ARTWORK_CACHE.lock().unwrap().get(&cache_key).cloned();
        if let Some(cached) = cached {
            return Ok(if cached.is_empty() {
                String::new()
            } else {
                artwork_url_at(&cached, size)
            });
        }
    }

    let query = format!("{artist} {title}");
    let rows = search_or_none(client, query.trim(), 5, "song", "").await?;
    let mut failed = rows.is_none();
    let mut best = pick_best(rows.as_deref().unwrap_or(&[]), &artist, &title);
    if best.is_none() && !album.is_empty() {
        let query_alt = format!("{artist} {title} {album}");
        let rows_alt = search_or_none(client, query_alt.trim(), 5, "song", "").await?;
        failed = failed || rows_alt.is_none();
        best = pick_best(rows_alt.as_deref().unwrap_or(&[]), &artist, &title);
    }

    let base = best
        .as_ref()
        .map(|m| opt_str(m.get("artworkUrl100")).trim().to_string())
        .unwrap_or_default();
    // A failed request (rate limit, network) isn't "iTunes has no cover":
    // remembering it would leave the whole album without iTunes art.
    if !cache_key.is_empty() && cache_artwork_result(&base, failed) {
        ARTWORK_CACHE
            .lock()
            .unwrap()
            .entry(cache_key)
            .or_insert_with(|| base.clone());
    }
    if base.is_empty() {
        debug!("iTunes artwork: no match for {title:?} by {artist:?}");
        return Ok(String::new());
    }
    Ok(artwork_url_at(&base, size))
}

// ── Store links ───────────────────────────────────────────────────
/// What [`store_match`] asks iTunes for, per kind of item.
fn store_entity(kind: &str) -> Option<&'static str> {
    match kind {
        "track" => Some("song"),
        "album" => Some("album"),
        "artist" => Some("musicArtist"),
        _ => None,
    }
}

/// Answers kept, negative ones included (the same song is asked about by
/// every page that shows it); cleared whole once this many pile up.
const STORE_CACHE_MAX: usize = 2000;
static STORE_CACHE: LazyLock<Mutex<HashMap<String, Option<Value>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `price` as a float, or `None` when it can't be one (Python's `float(price)`
/// guarded by `try/except`).
fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// *row* as `{url, price, currency}` when it is the item asked for: the artist
/// and the title (album, for an album) must both line up - a buy link to
/// someone else's cover is worse than none.
fn store_item(kind: &str, row: &Value, artist: &str, title: &str, album: &str) -> Option<Value> {
    if !names_match(opt_str(row.get("artistName")), artist) {
        return None;
    }
    let (url, price) = if kind == "track" {
        if opt_str(row.get("kind")) != "song" || !names_match(opt_str(row.get("trackName")), title)
        {
            return None;
        }
        (row.get("trackViewUrl"), row.get("trackPrice"))
    } else if kind == "album" {
        if opt_str(row.get("wrapperType")) != "collection"
            || !names_match(opt_str(row.get("collectionName")), album)
        {
            return None;
        }
        (row.get("collectionViewUrl"), row.get("collectionPrice"))
    } else {
        if opt_str(row.get("wrapperType")) != "artist" {
            return None;
        }
        (row.get("artistLinkUrl"), None)
    };
    let url = opt_str(url).trim().to_string();
    if !url.starts_with("https://") {
        return None;
    }
    // -1 (or nothing) when the item isn't sold on its own ("album only").
    let amount = price.and_then(json_number).unwrap_or(0.0);
    let currency = if amount > 0.0 {
        opt_str(row.get("currency")).to_string()
    } else {
        String::new()
    };
    Some(json!({
        "url": url,
        "price": if amount > 0.0 { json!(amount) } else { Value::Null },
        "currency": currency,
    }))
}

/// The iTunes Store page of a song (`kind` `track`), an album or an artist in
/// *country*'s store, as `{url, price, currency}` - `price` is `None` for an
/// artist and for something not sold on its own. `None` when nothing in the
/// store clearly is it.
pub async fn store_match(
    client: &HttpClient,
    kind: &str,
    artist: &str,
    title: &str,
    album: &str,
    country: &str,
) -> Result<Option<Value>> {
    let Some(entity) = store_entity(kind) else {
        return Ok(None);
    };
    if artist.is_empty() {
        return Ok(None);
    }
    let name = match kind {
        "track" => title,
        "album" => album,
        _ => "",
    };
    if kind != "artist" && name.is_empty() {
        return Ok(None);
    }
    let key = format!(
        "{kind}|{country}|{}|{}|{}",
        normalise(artist),
        normalise(title),
        normalise(album)
    );
    {
        let cache = STORE_CACHE.lock().unwrap();
        if let Some(found) = cache.get(&key) {
            return Ok(found.clone());
        }
    }
    let query = format!("{artist} {name}");
    let rows = search_itunes(client, query.trim(), 10, entity, country).await?;
    if rows.is_empty() {
        // Nothing, or the request failed: worth asking again later.
        return Ok(None);
    }
    let mut found = None;
    for row in &rows {
        found = store_item(kind, row, artist, title, album);
        if found.is_some() {
            break;
        }
    }
    {
        let mut cache = STORE_CACHE.lock().unwrap();
        if cache.len() >= STORE_CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, found.clone());
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalise_folds_accents_and_case() {
        assert_eq!(normalise("Beyoncé"), "beyonce");
        assert_eq!(normalise("Björk"), "bjork");
        assert_eq!(normalise("AC/DC"), "ac/dc");
        assert_eq!(normalise("Café"), "cafe");
        assert_eq!(normalise("Œuvre"), "œuvre");
    }

    #[test]
    fn normalise_strips_noise() {
        assert_eq!(normalise("Song (Remastered 2011)"), "song");
        assert_eq!(normalise("Song [Live]"), "song");
        assert_eq!(normalise("Artist feat. Guest"), "artist");
        assert_eq!(normalise("Artist ft. Guest"), "artist");
        assert_eq!(normalise("  Hello   World  "), "hello world");
        assert_eq!(normalise(""), "");
    }

    #[test]
    fn names_match_handles_containment_and_case() {
        assert!(names_match("Beyonce", "Beyoncé"));
        assert!(names_match("The Night Owls & Co", "The Night Owls"));
        assert!(names_match(
            "Do I Still Recall?",
            "Do I Still Recall? - Single Version"
        ));
        assert!(!names_match("", "x"));
        assert!(!names_match("A", "B"));
    }

    #[test]
    fn artwork_url_rewrites_size() {
        assert_eq!(
            artwork_url_at("https://x/100x100bb.jpg", 1200),
            "https://x/1200x1200bb.jpg"
        );
        assert_eq!(
            artwork_url_at("https://x/60x60bb.png", 3000),
            "https://x/3000x3000bb.png"
        );
        assert_eq!(
            artwork_url_at("https://x/cover.jpg", 1200),
            "https://x/cover.jpg"
        );
        assert_eq!(artwork_url_at("", 1200), "");
    }

    #[test]
    fn pick_best_prefers_artist_and_title_match() {
        let results = vec![
            json!({"wrapperType": "track", "kind": "song", "artistName": "Other", "trackName": "T"}),
            json!({"wrapperType": "track", "kind": "song", "artistName": "Right", "trackName": "Song"}),
        ];
        let best = pick_best(&results, "Right", "Song").unwrap();
        assert_eq!(best["artistName"], "Right");
    }

    #[test]
    fn pick_best_falls_back_to_title() {
        let results = vec![
            json!({"wrapperType": "track", "kind": "song", "artistName": "Someone", "trackName": "Song"}),
        ];
        assert!(pick_best(&results, "Different", "Song").is_some());
        assert!(pick_best(&results, "Different", "Nope").is_none());
    }

    #[test]
    fn store_item_track_returns_link() {
        let row = json!({
            "artistName": "Radiohead",
            "kind": "song",
            "trackName": "Creep",
            "trackViewUrl": "https://music.apple.com/us/song/creep/123",
            "trackPrice": 1.29,
            "currency": "USD"
        });
        let item = store_item("track", &row, "Radiohead", "Creep", "").unwrap();
        assert_eq!(item["url"], "https://music.apple.com/us/song/creep/123");
        assert_eq!(item["price"], json!(1.29));
        assert_eq!(item["currency"], "USD");
    }

    #[test]
    fn store_item_rejects_mismatch_and_non_https() {
        let wrong_artist = json!({
            "artistName": "Other",
            "kind": "song",
            "trackName": "Creep",
            "trackViewUrl": "https://x"
        });
        assert!(store_item("track", &wrong_artist, "Radiohead", "Creep", "").is_none());

        let insecure = json!({
            "artistName": "Radiohead",
            "kind": "song",
            "trackName": "Creep",
            "trackViewUrl": "http://x",
            "trackPrice": 1.0,
            "currency": "USD"
        });
        assert!(store_item("track", &insecure, "Radiohead", "Creep", "").is_none());
    }

    #[test]
    fn store_item_album_only_has_no_price() {
        let row = json!({
            "artistName": "Radiohead",
            "wrapperType": "collection",
            "collectionName": "Kid A",
            "collectionViewUrl": "https://music.apple.com/us/album/kid-a/1",
            "collectionPrice": -1.0,
            "currency": "USD"
        });
        let item = store_item("album", &row, "Radiohead", "", "Kid A").unwrap();
        assert!(item["price"].is_null());
        assert_eq!(item["currency"], "");
    }

    #[test]
    fn store_item_artist_has_no_price() {
        let row = json!({
            "artistName": "Radiohead",
            "wrapperType": "artist",
            "artistLinkUrl": "https://music.apple.com/us/artist/radiohead/657515"
        });
        let item = store_item("artist", &row, "Radiohead", "", "").unwrap();
        assert_eq!(
            item["url"],
            "https://music.apple.com/us/artist/radiohead/657515"
        );
        assert!(item["price"].is_null());
    }

    // ---- `tests/test_itunes_artwork_retry.py` (mirror) ----

    /// Mirrors `test_rate_limited_lookup_is_tried_again`: a 429 (or Apple's
    /// 403) is waited out and retried, twice, before the request is given up.
    #[test]
    fn rate_limited_lookup_is_tried_again() {
        for status in [429, 403] {
            assert_eq!(retry_wait(status, 0), Some(RETRY_WAITS[0]));
            assert_eq!(retry_wait(status, 1), Some(RETRY_WAITS[1]));
            // Both retries spent → give up.
            assert_eq!(retry_wait(status, RETRY_WAITS.len()), None);
        }
        // Other failures aren't rate limits.
        assert_eq!(retry_wait(500, 0), None);
        assert_eq!(retry_wait(0, 0), None);
    }

    /// Mirrors `test_no_match_is_still_remembered`: a genuine no-match is
    /// cached, but a failed request is not.
    #[test]
    fn no_match_is_still_remembered() {
        assert!(cache_artwork_result("", false));
        assert!(cache_artwork_result("https://x/100x100bb.jpg", false));
        assert!(cache_artwork_result("https://x/100x100bb.jpg", true));
        assert!(!cache_artwork_result("", true));
    }
}
