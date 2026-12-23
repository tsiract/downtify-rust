//! Deezer metadata + alternative source (`EXT-06`, `RES-01`, `RES-09`).
//!
//! Ports `downtify/metadata/deezer.py`: the keyless `api.deezer.com` artist
//! search and related-artists lookup, the global trending chart, pasted
//! track/album/playlist/artist link resolution and the Finder's Deezer-only
//! browsing, plus the internal web-player GraphQL `ArtistFull` query behind
//! the artist bio (fragile by nature — a change needs a fresh capture, not a
//! rewrite).

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use downtify_core::naming::{AlbumArtistFields, album_artist_fields, file_name_key, title_key};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::{Map, Value, json};
use tracing::debug;

use crate::error::{Result, SourceError};
use crate::http::{HttpClient, headers};
use crate::song::Song;

const SEARCH_URL: &str = "https://api.deezer.com/search/artist";
const RELATED_URL: &str = "https://api.deezer.com/artist/{artist_id}/related";
const TRACK_SEARCH_URL: &str = "https://api.deezer.com/search/track";
// Deezer's 30 s clips are served from here (`cdnt-preview.dzcdn.net`).
const PREVIEW_HOST_SUFFIX: &str = ".dzcdn.net";
const AUTH_URL: &str = "https://auth.deezer.com/login/anonymous";
const GRAPHQL_URL: &str = "https://pipe.deezer.com/api";
const CHART_URL: &str = "https://api.deezer.com/chart";
const BASE_URL: &str = "https://api.deezer.com";
const TIMEOUT: u64 = 10;
const GRAPHQL_TIMEOUT: u64 = 15;

/// Captured live from www.deezer.com's web player (DevTools network tab). Must
/// be sent verbatim - the server enforces this as a persisted/allowlisted
/// query, not just valid GraphQL. `me`/`isFavorite` come back as
/// UnloggedUserError for an anonymous token; that's expected and doesn't block
/// the rest of the response.
const ARTIST_FULL_QUERY: &str = r#"query ArtistFull($artistId: String!, $relatedArtistFirst: Int!, $liveEventsFirst: Int!) {
  artist(artistId: $artistId) {
    ...ArtistMasthead
    relatedArtists: relatedArtist(first: $relatedArtistFirst) {
      edges {
        cursor
        node {
          ...ArtistBase
          __typename
        }
        __typename
      }
      pageInfo {
        hasNextPage
        hasPreviousPage
        startCursor
        endCursor
        __typename
      }
      __typename
    }
    liveEvents(
      first: $liveEventsFirst
      types: [CONCERT, FESTIVAL]
      statuses: [PENDING]
    ) {
      edges {
        node {
          id
          __typename
        }
        __typename
      }
      pageInfo {
        endCursor
        hasNextPage
        __typename
      }
      __typename
    }
    __typename
  }
  me {
    userFavorites {
      byArtist(artistId: $artistId) {
        estimatedTracksCount
        __typename
      }
      __typename
    }
    __typename
  }
}

fragment ArtistMasthead on Artist {
  ...ArtistBase
  ...ArtistBio
  ...ArtistSocial
  onTour
  status
  __typename
}

fragment ArtistBase on Artist {
  id
  name
  fansCount
  hasSmartRadio
  isFavorite
  picture {
    ...PictureSmall
    ...PictureMedium
    ...PictureLarge
    __typename
  }
  __typename
}

fragment PictureSmall on Picture {
  id
  small: urls(pictureRequest: {height: 100, width: 100})
  explicitStatus
  __typename
}

fragment PictureMedium on Picture {
  id
  medium: urls(pictureRequest: {width: 264, height: 264})
  explicitStatus
  __typename
}

fragment PictureLarge on Picture {
  id
  large: urls(pictureRequest: {width: 500, height: 500})
  explicitStatus
  __typename
}

fragment ArtistBio on Artist {
  bio {
    full
    __typename
  }
  __typename
}

fragment ArtistSocial on Artist {
  social {
    twitter
    facebook
    website
    instagram
    __typename
  }
  __typename
}"#;

// Deezer has no "this artist has no photo" flag: an artist without one gets a
// picture whose CDN path carries the md5 of an empty string, which turns out
// as a generic grey placeholder (found live: the obscure "Survivor" that ranks
// above the real band). Recognising that hash is the only tell.
const NO_PICTURE_HASH: &str = "d41d8cd98f00b204e9800998ecf8427e";

/// The cover size Deezer's four fixed image sizes are picked against - the
/// "Cover size" setting read from `downtify.sources.providers.cover_resolution`
/// (its default, `DEFAULT_COVER_RESOLUTION`). A Deezer image can't be resized
/// by editing its URL the way a YouTube Music thumbnail can, so the smallest
/// size that still meets it is chosen instead.
const COVER_RESOLUTION: i64 = 1200;

// Deezer's four fixed image sizes, smallest first - unlike a YouTube Music
// thumbnail (any pixel size, by editing its URL), these are separately served
// images at exactly these dimensions and nothing in between.
const COVER_SIZES: [(&str, i64); 4] = [("small", 56), ("medium", 250), ("big", 500), ("xl", 1000)];

/// Deezer's own release-type classification (`record_type`), title-cased the
/// same way `downtify.metadata.spotify._RELEASE_TYPES` is.
const RECORD_TYPE_LABELS: [(&str, &str); 4] = [
    ("album", "Album"),
    ("single", "Single"),
    ("ep", "EP"),
    ("compile", "Compilation"),
];

static DEEZER_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)deezer\.com/(?:[a-z]{2}/)?(track|album|playlist|artist)/(\d+)")
        .expect("valid regex")
});

/// `quote_plus`-style encoding: everything but the unreserved set is
/// percent-encoded, and spaces become `+` (what `httpx` sends for query
/// params).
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

static NULL: Value = Value::Null;

// ── Python-shape accessors ─────────────────────────────────────────

/// Python truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `value` as Python `str(value)` (empty for `Null`).
fn str_of(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

/// Python `str(row.get(key) or '')`.
fn str_opt(value: Option<&Value>) -> String {
    value.map(str_of).unwrap_or_default()
}

/// Python truthiness of an optional value (`None` is falsy).
fn truthy_opt(value: Option<&Value>) -> bool {
    value.is_some_and(truthy)
}

/// Python `int(value or 0)`.
fn int_opt(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Bool(flag)) => {
            if *flag {
                1
            } else {
                0
            }
        }
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|f| f as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

/// `value.get(key) or []` as an owned list.
fn array(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `value` as a borrowed object map, when it is one.
fn obj_ref(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// A resource id as a string, `""` when absent or null.
fn id_str(value: Option<&Value>) -> String {
    match value {
        Some(value) if !value.is_null() => str_of(value),
        _ => String::new(),
    }
}

/// The first value that is Python-truthy, as a string.
fn first_truthy_string(values: &[Option<&Value>]) -> String {
    for value in values {
        if let Some(value) = value
            && truthy(value)
        {
            return str_of(value);
        }
    }
    String::new()
}

// ── URL helpers ────────────────────────────────────────────────────

/// Build `base` with `params` appended as a `quote_plus`-encoded query string
/// (`base` alone when there are no params).
fn build_url(base: &str, params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return base.to_string();
    }
    let query: Vec<String> = params
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect();
    format!("{base}?{}", query.join("&"))
}

/// The lowercase scheme and hostname of `url`, both `""` when it has no
/// scheme (Python `urlsplit(...).scheme`/`.hostname`).
fn url_scheme_and_host(url: &str) -> (String, String) {
    let Some(position) = url.find("://") else {
        return (String::new(), String::new());
    };
    let scheme = url[..position].to_ascii_lowercase();
    let after = &url[position + 3..];
    let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let mut authority = &after[..authority_end];
    if let Some(at) = authority.rfind('@') {
        authority = &authority[at + 1..];
    }
    let host = if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => &authority[..=end],
            None => authority,
        }
    } else {
        match authority.find(':') {
            Some(end) => &authority[..end],
            None => authority,
        }
    };
    (scheme, host.to_ascii_lowercase())
}

/// *url* when it's an https link to Deezer's clip CDN, else `""`.
fn preview_link(url: &Value) -> String {
    let Value::String(text) = url else {
        return String::new();
    };
    let (scheme, host) = url_scheme_and_host(text);
    if scheme == "https" && host.ends_with(PREVIEW_HOST_SUFFIX) {
        text.clone()
    } else {
        String::new()
    }
}

// ── HTTP ───────────────────────────────────────────────────────────

fn unreachable_error() -> SourceError {
    SourceError::Message("Could not reach Deezer".into())
}

/// A Deezer GET, parsed as JSON (transport/status/body failures are left for
/// the caller; only the raw value comes back).
async fn fetch_json(
    client: &HttpClient,
    url: &str,
    params: &[(&str, &str)],
    timeout_secs: u64,
) -> Result<Value> {
    let full = build_url(url, params);
    let response = client
        .raw()
        .get(&full)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
        .map_err(|source| SourceError::http(&full, source))?;
    let response = response
        .error_for_status()
        .map_err(|source| SourceError::http(&full, source))?;
    response
        .json::<Value>()
        .await
        .map_err(|source| SourceError::http(&full, source))
}

/// A Deezer REST GET, or raise (the Python `_get_json`): a transport failure
/// reads as "Could not reach Deezer"; a non-object body as "Deezer sent an
/// unexpected answer"; an `error` object inside a 200 as "Deezer refused the
/// request".
async fn get_json(client: &HttpClient, url: &str, params: &[(&str, &str)]) -> Result<Value> {
    let data = fetch_json(client, url, params, TIMEOUT)
        .await
        .map_err(|error| {
            debug!(%error, "Deezer request failed: {url}");
            unreachable_error()
        })?;
    if !data.is_object() {
        return Err(SourceError::Message(
            "Deezer sent an unexpected answer".into(),
        ));
    }
    if truthy_opt(data.get("error")) {
        return Err(SourceError::Message("Deezer refused the request".into()));
    }
    Ok(data)
}

// ── Artist search / photos ─────────────────────────────────────────

/// Whether a search row's artist has an actual photo, not Deezer's placeholder
/// (see [`NO_PICTURE_HASH`]).
fn has_real_picture(row: &Value) -> bool {
    for key in [
        "picture_xl",
        "picture_big",
        "picture_medium",
        "picture_small",
    ] {
        let url = str_opt(row.get(key));
        if !url.is_empty() {
            return !url.contains(NO_PICTURE_HASH);
        }
    }
    false
}

/// Of the rows whose name is *name* - the same name on disk, so `AC/DC`
/// matches `ACDC` - the one with the most fans, or `None`.
fn most_popular_exact_match(rows: &[Value], name: &str) -> Option<Value> {
    let wanted = file_name_key(name);
    if wanted.is_empty() {
        return None;
    }
    let mut best: Option<&Value> = None;
    let mut best_fans = i64::MIN;
    for row in rows {
        if !row.is_object() {
            continue;
        }
        if file_name_key(&str_opt(row.get("name"))) != wanted {
            continue;
        }
        let fans = int_opt(row.get("nb_fan"));
        if best.is_none() || fans > best_fans {
            best = Some(row);
            best_fans = fans;
        }
    }
    best.cloned()
}

/// The rows of Deezer's artist search for *text*, or raise whenever Deezer did
/// not really answer.
async fn search_rows(client: &HttpClient, text: &str, limit: usize) -> Result<Vec<Value>> {
    let limit_text = limit.to_string();
    let data = get_json(client, SEARCH_URL, &[("q", text), ("limit", &limit_text)]).await?;
    Ok(array(data.get("data")))
}

/// Artist photo candidates for *query*, largest Deezer offers each.
pub async fn search_artist(client: &HttpClient, query: &str, limit: usize) -> Result<Vec<Value>> {
    let text = query.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let rows = match search_rows(client, text, limit.max(1)).await {
        Ok(rows) => rows,
        Err(_) => return Ok(Vec::new()),
    };

    let mut results = Vec::new();
    for row in &rows {
        if !row.is_object() {
            continue;
        }
        let name = str_opt(row.get("name")).trim().to_string();
        let image = first_truthy_string(&[
            row.get("picture_xl"),
            row.get("picture_big"),
            row.get("picture_medium"),
        ]);
        if name.is_empty() || image.is_empty() || !has_real_picture(row) {
            continue;
        }
        results.push(json!({
            "source": "deezer",
            "name": name,
            "image_url": image,
            "url": str_opt(row.get("link")),
        }));
    }
    Ok(results)
}

/// Deezer's numeric artist id for an exact name match, or `None`.
pub async fn lookup_artist_id(client: &HttpClient, name: &str) -> Result<Option<String>> {
    let text = name.trim();
    if file_name_key(text).is_empty() {
        return Ok(None);
    }
    let match_ = most_popular_exact_match(&search_rows(client, text, 25).await?, text);
    Ok(match_.and_then(|row| row.get("id").filter(|value| !value.is_null()).map(str_of)))
}

/// [`lookup_artist_id`], with a failed lookup reading as `None`.
pub async fn resolve_artist_id(client: &HttpClient, name: &str) -> Result<Option<String>> {
    match lookup_artist_id(client, name).await {
        Ok(value) => Ok(value),
        Err(_) => Ok(None),
    }
}

/// Deezer's medium-size profile photo URL for an exact artist name match, or
/// `None`.
pub async fn exact_artist_picture(client: &HttpClient, name: &str) -> Result<Option<String>> {
    let text = name.trim();
    if file_name_key(text).is_empty() {
        return Ok(None);
    }
    let Some(match_) = most_popular_exact_match(&search_rows(client, text, 25).await?, text) else {
        return Ok(None);
    };
    if !has_real_picture(&match_) {
        return Ok(None);
    }
    Ok(match_
        .get("picture_medium")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(String::from))
}

/// A row's largest real photo, or `""` for Deezer's placeholder.
fn picture(row: &Value) -> String {
    if !has_real_picture(row) {
        return String::new();
    }
    first_truthy_string(&[
        row.get("picture_big"),
        row.get("picture_xl"),
        row.get("picture_medium"),
    ])
}

/// Deezer's "similar artists" for a Deezer artist id, best match first.
pub async fn related_artists(
    client: &HttpClient,
    artist_id: &str,
    limit: usize,
) -> Result<Vec<Value>> {
    let url = RELATED_URL.replace("{artist_id}", artist_id);
    let limit_text = limit.max(1).to_string();
    let data = get_json(client, &url, &[("limit", &limit_text)]).await?;

    let mut related = Vec::new();
    for row in array(data.get("data")) {
        if !row.is_object() {
            continue;
        }
        let name = str_opt(row.get("name")).trim().to_string();
        if name.is_empty() || row.get("id").is_none_or(Value::is_null) {
            continue;
        }
        related.push(json!({
            "deezer_id": id_str(row.get("id")),
            "name": name,
            "picture_url": picture(&row),
            "fans": int_opt(row.get("nb_fan")),
        }));
    }
    Ok(related)
}

// ── Preview / cover search ─────────────────────────────────────────

/// The 30 s preview clip Deezer has for a song, or `""`.
pub async fn find_track_preview(
    client: &HttpClient,
    artist: &str,
    title: &str,
    duration: Option<f64>,
) -> Result<String> {
    let wanted_artist = file_name_key(artist);
    let wanted_title = title_key(title);
    if wanted_artist.is_empty() || wanted_title.is_empty() {
        return Ok(String::new());
    }
    let query = format!("{artist} {title}");
    let data = get_json(client, TRACK_SEARCH_URL, &[("q", &query), ("limit", "25")]).await?;

    let mut matches: Vec<(Value, String)> = Vec::new();
    for row in array(data.get("data")) {
        if !row.is_object() {
            continue;
        }
        let preview = preview_link(row.get("preview").unwrap_or(&NULL));
        let row_artist = str_opt(obj_ref(row.get("artist")).and_then(|a| a.get("name")));
        if preview.is_empty() || file_name_key(&row_artist) != wanted_artist {
            continue;
        }
        let titles = [
            title_key(&str_of(row.get("title").unwrap_or(&NULL))),
            title_key(&str_of(row.get("title_short").unwrap_or(&NULL))),
        ];
        if !titles.contains(&wanted_title) {
            continue;
        }
        matches.push((row, preview));
    }
    if matches.is_empty() {
        return Ok(String::new());
    }
    if let Some(duration) = duration
        && duration != 0.0
    {
        matches.sort_by(|a, b| {
            let da = (int_opt(a.0.get("duration")) as f64 - duration).abs();
            let db = (int_opt(b.0.get("duration")) as f64 - duration).abs();
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    Ok(matches.into_iter().next().map(|m| m.1).unwrap_or_default())
}

/// The cover of the release Deezer has *artist*'s *title* on, at the smallest
/// of Deezer's sizes that reaches *px* (its largest when none does), or `""`.
pub async fn find_track_cover(
    client: &HttpClient,
    artist: &str,
    title: &str,
    px: i64,
) -> Result<String> {
    let wanted_artist = file_name_key(artist);
    let wanted_title = title_key(title);
    if wanted_artist.is_empty() || wanted_title.is_empty() {
        return Ok(String::new());
    }
    let query = format!("{artist} {title}");
    let data = fetch_json(
        client,
        TRACK_SEARCH_URL,
        &[("q", &query), ("limit", "25")],
        TIMEOUT,
    )
    .await
    .map_err(|error| {
        debug!(%error, "Deezer track search failed");
        unreachable_error()
    })?;
    if !data.is_object() || truthy_opt(data.get("error")) {
        return Err(SourceError::Message("Deezer refused the request".into()));
    }

    for row in array(data.get("data")) {
        if !row.is_object() {
            continue;
        }
        let row_artist = str_opt(obj_ref(row.get("artist")).and_then(|a| a.get("name")));
        if file_name_key(&row_artist) != wanted_artist {
            continue;
        }
        let titles = [
            title_key(&str_of(row.get("title").unwrap_or(&NULL))),
            title_key(&str_of(row.get("title_short").unwrap_or(&NULL))),
        ];
        if !titles.contains(&wanted_title) {
            continue;
        }
        let album = obj_ref(row.get("album"));
        if album.is_none() {
            continue;
        }
        let album = album.unwrap();
        let mut largest = String::new();
        for (suffix, pixels) in COVER_SIZES {
            let url = str_opt(album.get(format!("cover_{suffix}").as_str()));
            if url.is_empty() {
                continue;
            }
            largest = url.clone();
            if pixels >= px {
                return Ok(url);
            }
        }
        if !largest.is_empty() {
            return Ok(largest);
        }
    }
    Ok(String::new())
}

// ── Artist bio/social (internal GraphQL) ───────────────────────────

/// Bio, social links and related-artist names for a Deezer artist id.
pub async fn fetch_artist_full(client: &HttpClient, artist_id: &str, lang: &str) -> Result<Value> {
    let accepted_lang = if lang.is_empty() { "en" } else { lang };

    let fetch_failed = || SourceError::Message("Could not fetch artist info from Deezer".into());

    let auth = fetch_json(
        client,
        AUTH_URL,
        &[("jo", "p"), ("rto", "c"), ("i", "c")],
        TIMEOUT,
    )
    .await
    .map_err(|error| {
        debug!(%error, "Deezer artist bio fetch failed for {artist_id}");
        fetch_failed()
    })?;
    let token = auth.get("jwt").and_then(Value::as_str).unwrap_or_default();
    if token.is_empty() {
        return Err(fetch_failed());
    }

    let body = json!({
        "operationName": "ArtistFull",
        "variables": {
            "artistId": artist_id,
            "relatedArtistFirst": 10,
            "liveEventsFirst": 1,
        },
        "query": ARTIST_FULL_QUERY,
    });
    let authorization = format!("Bearer {token}");
    let response = client
        .raw()
        .post(GRAPHQL_URL)
        .headers(headers(&[
            ("Authorization", authorization.as_str()),
            ("Accept-Language", accepted_lang),
            ("Referer", "https://www.deezer.com/"),
            ("Content-Type", "application/json"),
        ]))
        .json(&body)
        .timeout(Duration::from_secs(GRAPHQL_TIMEOUT))
        .send()
        .await
        .map_err(|error| {
            debug!(%error, "Deezer artist bio fetch failed for {artist_id}");
            fetch_failed()
        })?;
    let response = response.error_for_status().map_err(|error| {
        debug!(%error, "Deezer artist bio fetch failed for {artist_id}");
        fetch_failed()
    })?;
    let payload: Value = response.json().await.map_err(|error| {
        debug!(%error, "Deezer artist bio fetch failed for {artist_id}");
        fetch_failed()
    })?;

    let artist = obj_ref(payload.get("data").and_then(|data| data.get("artist")));
    let social = obj_ref(artist.and_then(|a| a.get("social")));
    let edges =
        array(obj_ref(artist.and_then(|a| a.get("relatedArtists"))).and_then(|r| r.get("edges")));
    let mut related_names = Vec::new();
    for edge in &edges {
        let node = obj_ref(edge.get("node"));
        if let Some(node) = node
            && truthy_opt(node.get("name"))
        {
            related_names.push(str_of(node.get("name").unwrap_or(&NULL)).trim().to_string());
        }
    }

    Ok(json!({
        "bio_html": str_opt(obj_ref(artist.and_then(|a| a.get("bio"))).and_then(|b| b.get("full"))),
        "social": {
            "twitter": str_opt(social.and_then(|s| s.get("twitter"))),
            "facebook": str_opt(social.and_then(|s| s.get("facebook"))),
            "website": str_opt(social.and_then(|s| s.get("website"))),
            "instagram": str_opt(social.and_then(|s| s.get("instagram"))),
        },
        "related_artist_names": related_names,
    }))
}

// ── Global chart ───────────────────────────────────────────────────

/// The raw `GET /chart` response (no genre id - Deezer's own overall "what's
/// trending" chart).
async fn chart_payload(client: &HttpClient, limit: usize) -> Result<Value> {
    let limit_text = limit.to_string();
    get_json(client, CHART_URL, &[("limit", &limit_text)]).await
}

/// A chart track row as a Downtify song (`source: 'deezer'`), or `None`.
fn chart_track_song(row: &Value) -> Option<Value> {
    let name = {
        let raw = if truthy_opt(row.get("title")) {
            str_of(row.get("title").unwrap_or(&NULL))
        } else if truthy_opt(row.get("title_short")) {
            str_of(row.get("title_short").unwrap_or(&NULL))
        } else {
            String::new()
        };
        raw.trim().to_string()
    };
    if !truthy_opt(row.get("id")) || name.is_empty() {
        return None;
    }
    let album = obj_ref(row.get("album"));
    let artists = artists_from_track_row(row);
    if artists.is_empty() {
        return None;
    }
    let preview = str_opt(row.get("preview"));
    // A 30s MP3 clip Deezer's own player streams for unauthenticated users.
    Some(json!({
        "song_id": format!("deezer-{}", id_str(row.get("id"))),
        "name": name,
        "artists": artists,
        "album_name": str_opt(album.and_then(|a| a.get("title"))).trim(),
        "cover_url": cover_from_images(row.get("album").unwrap_or(&NULL), "cover"),
        "duration": int_opt(row.get("duration")),
        "url": str_opt(row.get("link")),
        "preview_url": if preview.starts_with("https://") { preview } else { String::new() },
        "explicit": truthy_opt(row.get("explicit_lyrics")),
        "year": "",
        "release_date": "",
        "source": "deezer",
    }))
}

/// A chart album row as a read-only release summary, or `None`.
fn chart_album_release(row: &Value) -> Option<Value> {
    let name = str_opt(row.get("title")).trim().to_string();
    if !truthy_opt(row.get("id")) || name.is_empty() {
        return None;
    }
    let artist = obj_ref(row.get("artist"));
    Some(json!({
        "album_id": id_str(row.get("id")),
        "name": name,
        "artist": str_opt(artist.and_then(|a| a.get("name"))).trim(),
        "cover_url": cover_from_images(row, "cover"),
        "url": str_opt(row.get("link")),
        "source": "deezer",
    }))
}

/// A chart artist row as a read-only release summary, or `None`.
fn chart_artist_release(row: &Value) -> Option<Value> {
    let name = str_opt(row.get("name")).trim().to_string();
    if !truthy_opt(row.get("id")) || name.is_empty() {
        return None;
    }
    let cover = if has_real_picture(row) {
        cover_from_images(row, "picture")
    } else {
        String::new()
    };
    Some(json!({
        "artist_id": id_str(row.get("id")),
        "name": name,
        "cover_url": cover,
        "url": str_opt(row.get("link")),
        "source": "deezer",
    }))
}

/// A chart playlist row as a read-only release summary, or `None`.
fn chart_playlist_release(row: &Value) -> Option<Value> {
    let name = str_opt(row.get("title")).trim().to_string();
    if !truthy_opt(row.get("id")) || name.is_empty() {
        return None;
    }
    let user = obj_ref(row.get("user"));
    Some(json!({
        "playlist_id": id_str(row.get("id")),
        "name": name,
        "owner": str_opt(user.and_then(|u| u.get("name"))).trim(),
        "cover_url": cover_from_images(row, "picture"),
        "url": str_opt(row.get("link")),
        "source": "deezer",
    }))
}

fn chart_section(data: &Value, key: &str, mapper: impl Fn(&Value) -> Option<Value>) -> Vec<Value> {
    let section = data.get(key).filter(|value| value.is_object());
    map_rows(&array(section.and_then(|value| value.get("data"))), mapper)
}

/// Deezer's global "what's trending" chart:
/// `{tracks, albums, artists, playlists}`.
pub async fn fetch_chart(client: &HttpClient, limit: usize) -> Result<Value> {
    let data = chart_payload(client, limit.clamp(1, 50)).await?;
    Ok(json!({
        "tracks": chart_section(&data, "tracks", chart_track_song),
        "albums": chart_section(&data, "albums", chart_album_release),
        "artists": chart_section(&data, "artists", chart_artist_release),
        "playlists": chart_section(&data, "playlists", chart_playlist_release),
    }))
}

// ── Pasted-link resolution (track/album/playlist/artist) ───────────

/// `(kind, id)` for a Deezer track/album/playlist/artist URL, or `None`.
pub fn parse_deezer_url(url: &str) -> Option<(String, String)> {
    let captures = DEEZER_URL_RE.captures(url)?;
    Some((
        captures.get(1)?.as_str().to_lowercase(),
        captures.get(2)?.as_str().to_string(),
    ))
}

/// Lead artist first, then any featured contributors - deduplicated.
fn artists_from_track_row(row: &Value) -> Vec<String> {
    let mut artists: Vec<String> = Vec::new();
    let lead = str_opt(obj_ref(row.get("artist")).and_then(|a| a.get("name")))
        .trim()
        .to_string();
    if !lead.is_empty() {
        artists.push(lead);
    }
    for contributor in array(row.get("contributors")) {
        if !contributor.is_object() {
            continue;
        }
        let name = str_opt(contributor.get("name")).trim().to_string();
        if !name.is_empty() && !artists.contains(&name) {
            artists.push(name);
        }
    }
    artists
}

/// The smallest of Deezer's four image sizes that still meets the configured
/// cover size, or the largest present when none does. `prefix` is `cover` for
/// a track/album/playlist, `picture` for an artist.
fn cover_from_images(d: &Value, prefix: &str) -> String {
    cover_from_images_at(d, prefix, COVER_RESOLUTION)
}

fn cover_from_images_at(d: &Value, prefix: &str, wanted: i64) -> String {
    let mut largest_seen = String::new();
    for (suffix, pixels) in COVER_SIZES {
        let key = format!("{prefix}_{suffix}");
        let url = str_opt(d.get(key.as_str()));
        if url.is_empty() {
            continue;
        }
        largest_seen = url.clone();
        if pixels >= wanted {
            return url;
        }
    }
    largest_seen
}

fn year_from_str(text: &str) -> String {
    let text = text.trim();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() >= 4 && chars[..4].iter().all(char::is_ascii_digit) {
        chars[..4].iter().collect()
    } else {
        String::new()
    }
}

fn year_from_release_date(value: &Value) -> String {
    year_from_str(&str_of(value))
}

/// A full Deezer track resource (or an album/playlist tracklist row) as a
/// downloadable Downtify song, or `None`.
fn song_from_full_track(
    row: &Value,
    track_number: i64,
    album_track_total: i64,
    release_date: &str,
) -> Option<Song> {
    let track_id = row.get("id");
    let name = {
        let raw = if truthy_opt(row.get("title")) {
            str_of(row.get("title").unwrap_or(&NULL))
        } else if truthy_opt(row.get("title_short")) {
            str_of(row.get("title_short").unwrap_or(&NULL))
        } else {
            String::new()
        };
        raw.trim().to_string()
    };
    if !truthy_opt(track_id) || name.is_empty() {
        return None;
    }
    let artists = artists_from_track_row(row);
    if artists.is_empty() {
        return None;
    }
    let album = obj_ref(row.get("album"));
    let preview = str_opt(row.get("preview"));
    let row_release_date = str_opt(row.get("release_date")).trim().to_string();
    let album_release_date = str_opt(album.and_then(|a| a.get("release_date")))
        .trim()
        .to_string();
    let rd = if !release_date.is_empty() {
        release_date.to_string()
    } else if !row_release_date.is_empty() {
        row_release_date
    } else {
        album_release_date
    };

    let mut song = Song {
        song_id: format!("deezer-{}", id_str(track_id)),
        name,
        album_name: str_opt(album.and_then(|a| a.get("title")))
            .trim()
            .to_string(),
        cover_url: cover_from_images(row.get("album").unwrap_or(&NULL), "cover"),
        duration: int_opt(row.get("duration")),
        url: str_opt(row.get("link")),
        preview_url: if preview.starts_with("https://") {
            Some(preview)
        } else {
            None
        },
        explicit: truthy_opt(row.get("explicit_lyrics")),
        year: year_from_str(&rd),
        release_date: rd,
        source: "deezer".to_string(),
        ..Default::default()
    };
    song.set_artists(artists);
    if row.get("contributors").is_none() {
        // An album/playlist tracklist row names only the lead artist; the
        // guests are read from the track itself before it's downloaded.
        song.artists_unverified = Some(true);
    }
    if track_number != 0 {
        song.track_number = Some(track_number);
    }
    if album_track_total != 0 {
        song.album_track_total = Some(album_track_total);
    }
    Some(song)
}

/// *song* with every credited artist, for a Deezer album or playlist row that
/// only named its lead artist; anything else is returned as it is.
pub async fn enrich_track_from_deezer_if_sparse(client: &HttpClient, song: &Song) -> Song {
    if song.source != "deezer" || song.artists_unverified != Some(true) {
        return song.clone();
    }
    let track_id = song
        .song_id
        .strip_prefix("deezer-")
        .unwrap_or(&song.song_id);
    if track_id.is_empty() || !track_id.chars().all(|c| c.is_ascii_digit()) {
        return song.clone();
    }
    let row = match get_json(client, &format!("{BASE_URL}/track/{track_id}"), &[]).await {
        Ok(row) => row,
        Err(_) => {
            debug!("Deezer artists lookup failed for {track_id}");
            return song.clone();
        }
    };
    let artists = artists_from_track_row(&row);
    if artists.is_empty() {
        return song.clone();
    }
    let mut enriched = song.clone();
    enriched.set_artists(artists);
    enriched.artists_unverified = None;
    enriched
}

/// A single Deezer track, as a downloadable Downtify song.
pub async fn track_from_id(client: &HttpClient, track_id: &str) -> Result<Song> {
    let row = get_json(client, &format!("{BASE_URL}/track/{track_id}"), &[]).await?;
    let mut song = song_from_full_track(&row, int_opt(row.get("track_position")), 0, "")
        .ok_or_else(|| SourceError::Message("Deezer track has no title or artist".into()))?;
    if let Some(fields) = album_artist_of_track(client, &row).await {
        song.set_album_artist_fields(&fields);
    }
    Ok(song)
}

/// The Deezer track named exactly *title* by *artist*, as a downloadable song,
/// or `None`.
pub async fn find_track(client: &HttpClient, title: &str, artist: &str) -> Result<Option<Song>> {
    let want_title = file_name_key(title);
    let want_artist = file_name_key(artist);
    if want_title.is_empty() || want_artist.is_empty() {
        return Ok(None);
    }
    let query = format!("artist:\"{artist}\" track:\"{title}\"");
    let data = match get_json(
        client,
        &format!("{BASE_URL}/search/track"),
        &[("q", &query), ("limit", "10")],
    )
    .await
    {
        Ok(data) => data,
        Err(_) => return Ok(None),
    };
    for row in array(data.get("data")) {
        if !row.is_object() {
            continue;
        }
        let name = str_of(row.get("title").unwrap_or(&NULL));
        let by = str_opt(obj_ref(row.get("artist")).and_then(|a| a.get("name")));
        if file_name_key(&name) == want_title
            && file_name_key(&by) == want_artist
            && truthy_opt(row.get("id"))
        {
            return match track_from_id(client, &id_str(row.get("id"))).await {
                Ok(song) => Ok(Some(song)),
                Err(_) => Ok(None),
            };
        }
    }
    Ok(None)
}

/// `album_artist` (and `compilation`) fields from a Deezer album resource's
/// `artist` - matched by id, since Deezer localizes the "Various Artists" name.
fn album_artist_fields_of(album: &Value) -> AlbumArtistFields {
    let artist = obj_ref(album.get("artist"));
    let name = str_opt(artist.and_then(|a| a.get("name")));
    let artist_id = str_opt(artist.and_then(|a| a.get("id")));
    album_artist_fields(&name, &artist_id)
}

/// The album artist of a track resource's album, which the track resource
/// itself doesn't carry; `None` (so the track's first artist is used) when it
/// fails.
async fn album_artist_of_track(client: &HttpClient, row: &Value) -> Option<AlbumArtistFields> {
    let album_id = obj_ref(row.get("album")).and_then(|a| a.get("id"));
    if !truthy_opt(album_id) {
        return None;
    }
    let album_id = id_str(album_id);
    match get_json(client, &format!("{BASE_URL}/album/{album_id}"), &[]).await {
        Ok(payload) => Some(album_artist_fields_of(&payload)),
        Err(error) => {
            debug!(%error, "Deezer album lookup failed for {album_id}");
            None
        }
    }
}

/// Every row of a Deezer tracklist, following `next` until Deezer stops
/// offering one.
async fn paginate_tracks(client: &HttpClient, first_page: &Value) -> Result<Vec<Value>> {
    let mut rows = array(first_page.get("data"));
    let mut next_url = next_page_url(first_page);
    while let Some(url) = next_url {
        let page = get_json(client, &url, &[]).await?;
        rows.extend(array(page.get("data")));
        next_url = next_page_url(&page);
    }
    Ok(rows)
}

fn next_page_url(page: &Value) -> Option<String> {
    page.get("next")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(String::from)
}

// Rows asked for at once when a tracklist is read past what its album's or
// playlist's own answer holds - as many as Deezer puts in a playlist answer.
const TRACKLIST_PAGE: usize = 400;

/// Every tracklist row of an already-fetched `GET /album/{id}` or
/// `GET /playlist/{id}` response (*kind*).
async fn every_track(client: &HttpClient, payload: &Value, kind: &str) -> Result<Vec<Value>> {
    let tracks = payload.get("tracks").filter(|value| value.is_object());
    let mut rows = paginate_tracks(client, tracks.unwrap_or(&NULL)).await?;
    let resource_id = payload.get("id");
    if !truthy_opt(resource_id) || int_opt(payload.get("nb_tracks")) <= rows.len() as i64 {
        return Ok(rows);
    }
    throttle().await;
    let rest = get_json(
        client,
        &format!("{BASE_URL}/{kind}/{}/tracks", id_str(resource_id)),
        &[
            ("index", &rows.len().to_string()),
            ("limit", &TRACKLIST_PAGE.to_string()),
        ],
    )
    .await?;
    rows.extend(paginate_tracks(client, &rest).await?);
    Ok(rows)
}

/// Every track of an already-fetched `GET /album/{id}` response.
async fn album_songs(client: &HttpClient, payload: &Value) -> Result<Vec<Song>> {
    let rows = every_track(client, payload, "album").await?;
    let release_date = str_opt(payload.get("release_date")).trim().to_string();
    let album_fields = album_artist_fields_of(payload);
    let total = rows.len() as i64;
    let mut songs = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if !row.is_object() {
            continue;
        }
        // A row read from the tracklist doesn't name its album.
        let effective = if row.get("album").is_some() {
            row.clone()
        } else {
            let mut clone = row.clone();
            if let Some(map) = clone.as_object_mut() {
                map.insert("album".into(), payload.clone());
            }
            clone
        };
        if let Some(mut song) =
            song_from_full_track(&effective, index as i64 + 1, total, &release_date)
        {
            song.set_album_artist_fields(&album_fields);
            songs.push(song);
        }
    }
    Ok(songs)
}

/// Every track of a Deezer album/single/EP, in tracklist order.
pub async fn album_from_id(client: &HttpClient, album_id: &str) -> Result<Vec<Song>> {
    album_songs(
        client,
        &get_json(client, &format!("{BASE_URL}/album/{album_id}"), &[]).await?,
    )
    .await
}

/// `(album_artist, main_artists, songs)` for a Deezer album.
pub async fn album_credits_from_id(
    client: &HttpClient,
    album_id: &str,
) -> Result<(String, Vec<String>, Vec<Song>)> {
    let payload = get_json(client, &format!("{BASE_URL}/album/{album_id}"), &[]).await?;
    let artist = obj_ref(payload.get("artist"));
    let main: Vec<String> = array(payload.get("contributors"))
        .into_iter()
        .filter(|row| row.is_object() && row.get("role").and_then(Value::as_str) == Some("Main"))
        .map(|row| str_opt(row.get("name")).trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let songs = album_songs(client, &payload).await?;
    Ok((
        str_opt(artist.and_then(|a| a.get("name")))
            .trim()
            .to_string(),
        main,
        songs,
    ))
}

/// `(name, tracks)` for a Deezer playlist.
pub async fn playlist_info_and_tracks(
    client: &HttpClient,
    playlist_id: &str,
) -> Result<(String, Vec<Song>)> {
    let (name, _cover, songs) = playlist_page_from_id(client, playlist_id).await?;
    Ok((name, songs))
}

/// Name, official image and tracks from one playlist response.
pub async fn playlist_page_from_id(
    client: &HttpClient,
    playlist_id: &str,
) -> Result<(String, String, Vec<Song>)> {
    let payload = get_json(client, &format!("{BASE_URL}/playlist/{playlist_id}"), &[]).await?;
    let name = {
        let title = str_opt(payload.get("title")).trim().to_string();
        if title.is_empty() {
            playlist_id.to_string()
        } else {
            title
        }
    };
    let rows = every_track(client, &payload, "playlist").await?;
    let mut songs = Vec::new();
    for row in &rows {
        if !row.is_object() {
            continue;
        }
        if let Some(song) = song_from_full_track(row, 0, 0, "") {
            songs.push(song);
        }
    }
    Ok((name, cover_from_images(&payload, "picture"), songs))
}

/// Largest cover art of a Deezer playlist, for saving alongside its M3U file.
pub async fn playlist_cover_url_from_id(client: &HttpClient, playlist_id: &str) -> Result<String> {
    let payload = get_json(client, &format!("{BASE_URL}/playlist/{playlist_id}"), &[]).await?;
    Ok(cover_from_images(&payload, "picture"))
}

/// One row of a Deezer artist's discography as a release summary.
fn artist_release_row(row: &Value, artist_name: &str) -> Option<Value> {
    let name = str_opt(row.get("title")).trim().to_string();
    if !truthy_opt(row.get("id")) || name.is_empty() {
        return None;
    }
    Some(json!({
        "album_id": id_str(row.get("id")),
        "name": name,
        "artist": artist_name,
        "cover_url": cover_from_images(row, "cover"),
        "year": year_from_release_date(row.get("release_date").unwrap_or(&NULL)),
        // Its day: one in the future is announced, not out yet.
        "release_date": str_opt(row.get("release_date")).trim(),
        "explicit": truthy_opt(row.get("explicit_lyrics")),
        "url": str_opt(row.get("link")),
        "source": "deezer",
        "release_type": release_type_label(row.get("record_type").unwrap_or(&NULL)),
    }))
}

/// Deezer's `record_type` as a label, `Album` when it has none.
fn release_type_label(record_type: &Value) -> String {
    let text = str_of(record_type).trim().to_lowercase();
    if let Some((_, label)) = RECORD_TYPE_LABELS.iter().find(|(key, _)| *key == text) {
        return (*label).to_string();
    }
    let title = python_title(&text);
    if title.is_empty() {
        "Album".to_string()
    } else {
        title
    }
}

/// Python `str.title()`: uppercase the first letter of each word.
fn python_title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_is_alpha = false;
    for c in text.chars() {
        if c.is_alphabetic() {
            if previous_is_alpha {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
            previous_is_alpha = true;
        } else {
            out.push(c);
            previous_is_alpha = false;
        }
    }
    out
}

/// `(name, cover_url, releases)` for a Deezer artist - their full discography.
pub async fn artist_page_from_id(
    client: &HttpClient,
    artist_id: &str,
) -> Result<(String, String, Vec<Value>)> {
    let info = get_json(client, &format!("{BASE_URL}/artist/{artist_id}"), &[]).await?;
    let name = {
        let name = str_opt(info.get("name")).trim().to_string();
        if name.is_empty() {
            artist_id.to_string()
        } else {
            name
        }
    };
    let cover = cover_from_images(&info, "picture");
    let first_page = get_json(
        client,
        &format!("{BASE_URL}/artist/{artist_id}/albums"),
        &[("limit", "100")],
    )
    .await?;
    let rows = paginate_tracks(client, &first_page).await?;
    let mut releases = Vec::new();
    for row in &rows {
        if !row.is_object() {
            continue;
        }
        if let Some(release) = artist_release_row(row, &name) {
            releases.push(release);
        }
    }
    Ok((name, cover, releases))
}

/// The Deezer equivalent of `downtify.web.routes.artists.YOUTUBE_TOP_SONGS_LIMIT`.
pub const TOP_SONGS_LIMIT: usize = 50;

/// `(name, cover_url, songs)` for a Deezer artist's own "top" ranking.
pub async fn artist_top_songs_from_id(
    client: &HttpClient,
    artist_id: &str,
) -> Result<(String, String, Vec<Song>)> {
    let info = get_json(client, &format!("{BASE_URL}/artist/{artist_id}"), &[]).await?;
    let name = {
        let name = str_opt(info.get("name")).trim().to_string();
        if name.is_empty() {
            artist_id.to_string()
        } else {
            name
        }
    };
    let cover = cover_from_images(&info, "picture");
    let top = get_json(
        client,
        &format!("{BASE_URL}/artist/{artist_id}/top"),
        &[("limit", &TOP_SONGS_LIMIT.to_string())],
    )
    .await?;
    let mut songs = Vec::new();
    for row in array(top.get("data")) {
        if !row.is_object() {
            continue;
        }
        if let Some(song) = song_from_full_track(&row, 0, 0, "") {
            songs.push(song);
        }
    }
    Ok((name, cover, songs))
}

// ── Finder: free-text search, then artist → albums → tracks ────────

const FINDER_SEARCH_URL: &str = "https://api.deezer.com/search";

/// How many album ids one `album_track_counts` call looks up at most.
pub const TRACK_COUNTS_MAX_IDS: usize = 50;

// Deezer allows 50 requests per 5 seconds per IP; staying under 40 leaves room
// for everything else running meanwhile.
const THROTTLE_WINDOW: f64 = 5.0;
const THROTTLE_MAX: usize = 40;
static THROTTLE_TIMES: LazyLock<Mutex<VecDeque<Instant>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

// Album id -> track count. A released album's count doesn't change, so it is
// kept for the life of the process (bounded, just in case).
static ALBUM_TRACK_COUNTS: LazyLock<Mutex<HashMap<String, i64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const ALBUM_TRACK_COUNTS_MAX: usize = 5000;

/// Wait until another request fits under [`THROTTLE_MAX`] per
/// [`THROTTLE_WINDOW`] seconds, then claim it.
async fn throttle() {
    loop {
        let wait = {
            let mut times = THROTTLE_TIMES.lock().unwrap();
            let now = Instant::now();
            while let Some(front) = times.front() {
                if now.duration_since(*front).as_secs_f64() >= THROTTLE_WINDOW {
                    times.pop_front();
                } else {
                    break;
                }
            }
            if times.len() < THROTTLE_MAX {
                times.push_back(now);
                return;
            }
            let front = times.front().copied().unwrap_or(now);
            THROTTLE_WINDOW - now.duration_since(front).as_secs_f64()
        };
        tokio::time::sleep(Duration::from_secs_f64(wait.max(0.05))).await;
    }
}

fn remember_track_count(album_id: &str, count: i64) {
    let mut counts = ALBUM_TRACK_COUNTS.lock().unwrap();
    if counts.len() >= ALBUM_TRACK_COUNTS_MAX {
        counts.clear();
    }
    counts.insert(album_id.to_string(), count);
}

fn cached_track_count(album_id: &str) -> Option<i64> {
    ALBUM_TRACK_COUNTS.lock().unwrap().get(album_id).copied()
}

/// The `data` rows of a Deezer list endpoint, or `[]` when it fails.
async fn rows_or_empty(client: &HttpClient, url: &str, params: &[(&str, &str)]) -> Vec<Value> {
    match get_json(client, url, params).await {
        Ok(data) => array(data.get("data")),
        Err(_) => Vec::new(),
    }
}

fn map_rows(rows: &[Value], mapper: impl Fn(&Value) -> Option<Value>) -> Vec<Value> {
    let mut mapped_rows = Vec::new();
    for row in rows {
        if !row.is_object() {
            continue;
        }
        if let Some(mapped) = mapper(row) {
            mapped_rows.push(mapped);
        }
    }
    mapped_rows
}

/// A search/top track row as a downloadable song, plus the Deezer ids of its
/// artist and album.
fn finder_song(row: &Value) -> Option<Value> {
    let song = song_from_full_track(row, 0, 0, "")?;
    let mut value = serde_json::to_value(&song).ok()?;
    let artist_id = id_str(obj_ref(row.get("artist")).and_then(|a| a.get("id")));
    let album_id = id_str(obj_ref(row.get("album")).and_then(|a| a.get("id")));
    if let Some(map) = value.as_object_mut() {
        map.insert("deezer_artist_id".into(), json!(artist_id));
        map.insert("deezer_album_id".into(), json!(album_id));
    }
    Some(value)
}

/// A search/related artist row: [`chart_artist_release`] plus its fan and
/// album counts.
fn finder_artist_row(row: &Value) -> Option<Value> {
    let mut release = chart_artist_release(row)?;
    if let Some(map) = release.as_object_mut() {
        map.insert("fans".into(), json!(int_opt(row.get("nb_fan"))));
        map.insert("album_count".into(), json!(int_opt(row.get("nb_album"))));
    }
    Some(release)
}

/// An album search row or a row of an artist's albums listing.
fn finder_album_row(row: &Value, artist_id: &str) -> Option<Value> {
    let artist = obj_ref(row.get("artist"));
    let mut release = artist_release_row(row, str_opt(artist.and_then(|a| a.get("name"))).trim())?;
    let album_id = str_opt(release.get("album_id"));
    let count = match row.get("nb_tracks") {
        Some(value) if !value.is_null() => {
            let count = int_opt(Some(value));
            remember_track_count(&album_id, count);
            Some(count)
        }
        _ => cached_track_count(&album_id),
    };
    let artist_id_value = match artist.and_then(|a| a.get("id")) {
        Some(value) if truthy(value) => str_of(value),
        _ => artist_id.to_string(),
    };
    if let Some(map) = release.as_object_mut() {
        map.insert("artist_id".into(), json!(artist_id_value));
        map.insert(
            "release_date".into(),
            json!(str_opt(row.get("release_date")).trim()),
        );
        map.insert(
            "track_count".into(),
            match count {
                Some(count) => json!(count),
                None => Value::Null,
            },
        );
        map.insert("fans".into(), json!(int_opt(row.get("fans"))));
    }
    Some(release)
}

/// `{songs, albums, artists}` matching *query* on Deezer.
pub async fn finder_search(client: &HttpClient, query: &str, limit: usize) -> Result<Value> {
    let text = query.trim();
    if text.is_empty() {
        return Ok(json!({"songs": [], "albums": [], "artists": []}));
    }
    let size = limit.clamp(1, 50).to_string();
    let songs = get_json(client, FINDER_SEARCH_URL, &[("q", text), ("limit", &size)]).await?;
    let albums = rows_or_empty(
        client,
        &format!("{FINDER_SEARCH_URL}/album"),
        &[("q", text), ("limit", &size)],
    )
    .await;
    let artists = rows_or_empty(
        client,
        &format!("{FINDER_SEARCH_URL}/artist"),
        &[("q", text), ("limit", &size)],
    )
    .await;
    let song_rows = array(songs.get("data"));
    Ok(json!({
        "songs": map_rows(&song_rows, finder_song),
        "albums": map_rows(&albums, |row| finder_album_row(row, "")),
        "artists": map_rows(&artists, finder_artist_row),
    }))
}

/// How many pages of a name search `finder_artist_songs` reads at most, 100
/// rows each.
pub const ARTIST_SONGS_MAX_PAGES: usize = 3;

/// An artist's songs for the Finder: a plain search for *name*, keeping only
/// the rows whose main artist is *artist_id*.
pub async fn finder_artist_songs(
    client: &HttpClient,
    artist_id: &str,
    name: &str,
) -> Result<Vec<Value>> {
    let wanted = artist_id.trim();
    let text = name.trim();
    if wanted.is_empty() || text.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows: Vec<Value> = Vec::new();
    let mut params: Vec<(String, String)> =
        vec![("q".into(), text.into()), ("limit".into(), "100".into())];
    let mut url: Option<String> = Some(FINDER_SEARCH_URL.to_string());
    for _ in 0..ARTIST_SONGS_MAX_PAGES {
        let Some(current_url) = url else {
            break;
        };
        throttle().await;
        let param_refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let page = get_json(client, &current_url, &param_refs).await?;
        rows.extend(array(page.get("data")));
        // Deezer's own "next" already carries the query and the offset.
        url = next_page_url(&page);
        params.clear();
    }
    let matching: Vec<Value> = rows
        .into_iter()
        .filter(|row| {
            row.is_object()
                && id_str(obj_ref(row.get("artist")).and_then(|a| a.get("id"))) == wanted
        })
        .collect();
    Ok(map_rows(&matching, finder_song))
}

async fn artist_full_or_none(client: &HttpClient, artist_id: &str, lang: &str) -> Option<Value> {
    fetch_artist_full(client, artist_id, lang).await.ok()
}

/// Everything the Finder's first column shows about a Deezer artist.
pub async fn finder_artist(client: &HttpClient, artist_id: &str, lang: &str) -> Result<Value> {
    let base = format!("{BASE_URL}/artist/{artist_id}");
    let info = get_json(client, &base, &[]).await?;
    let related = rows_or_empty(client, &format!("{base}/related"), &[("limit", "20")]).await;
    let top = rows_or_empty(client, &format!("{base}/top"), &[("limit", "10")]).await;
    let extra = artist_full_or_none(client, artist_id, lang)
        .await
        .unwrap_or_else(|| json!({}));
    let name = {
        let name = str_opt(info.get("name")).trim().to_string();
        if name.is_empty() {
            artist_id.to_string()
        } else {
            name
        }
    };
    let cover = if has_real_picture(&info) {
        cover_from_images(&info, "picture")
    } else {
        String::new()
    };
    let social = extra
        .get("social")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    Ok(json!({
        "artist_id": artist_id,
        "name": name,
        "cover_url": cover,
        "fans": int_opt(info.get("nb_fan")),
        "album_count": int_opt(info.get("nb_album")),
        "url": str_opt(info.get("link")),
        "source": "deezer",
        "bio_html": str_opt(extra.get("bio_html")),
        "social": social,
        "related": map_rows(&related, finder_artist_row),
        "top_songs": map_rows(&top, finder_song),
    }))
}

/// A Deezer artist's whole discography, most recent first.
pub async fn finder_artist_albums(client: &HttpClient, artist_id: &str) -> Result<Vec<Value>> {
    let first_page = get_json(
        client,
        &format!("{BASE_URL}/artist/{artist_id}/albums"),
        &[("limit", "100")],
    )
    .await?;
    Ok(map_rows(
        &paginate_tracks(client, &first_page).await?,
        |row| finder_album_row(row, artist_id),
    ))
}

/// One album's track count - remembered, else the `total` of a one-row page of
/// its tracklist - or `None` when Deezer didn't answer.
async fn album_track_count(client: &HttpClient, album_id: &str) -> Option<i64> {
    if let Some(cached) = cached_track_count(album_id) {
        return Some(cached);
    }
    throttle().await;
    let page = match get_json(
        client,
        &format!("{BASE_URL}/album/{album_id}/tracks"),
        &[("limit", "1")],
    )
    .await
    {
        Ok(page) => page,
        Err(_) => return None,
    };
    let total = page.get("total").filter(|value| !value.is_null())?;
    let count = int_opt(Some(total));
    remember_track_count(album_id, count);
    Some(count)
}

/// `{album_id: track_count}` for up to [`TRACK_COUNTS_MAX_IDS`] album ids.
pub async fn album_track_counts(client: &HttpClient, album_ids: &[String]) -> Result<Value> {
    let mut ids: Vec<String> = Vec::new();
    for raw in album_ids {
        let id = raw.trim();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if !ids.iter().any(|kept| kept == id) {
            ids.push(id.to_string());
        }
    }
    ids.truncate(TRACK_COUNTS_MAX_IDS);
    if ids.is_empty() {
        return Ok(json!({}));
    }
    let mut counts = Map::new();
    for id in &ids {
        if let Some(count) = album_track_count(client, id).await {
            counts.insert(id.clone(), json!(count));
        }
    }
    Ok(Value::Object(counts))
}

/// A Deezer album with every detail its own resource carries, and its
/// tracklist as downloadable songs.
pub async fn finder_album(client: &HttpClient, album_id: &str) -> Result<Value> {
    let payload = get_json(client, &format!("{BASE_URL}/album/{album_id}"), &[]).await?;
    let name = {
        let name = str_opt(payload.get("title")).trim().to_string();
        if name.is_empty() {
            album_id.to_string()
        } else {
            name
        }
    };
    let artist = obj_ref(payload.get("artist"));
    let cover = cover_from_images(&payload, "cover");
    let mut songs = album_songs(client, &payload).await?;
    for song in &mut songs {
        if song.cover_url.is_empty() {
            song.cover_url = cover.clone();
        }
        if song.album_name.is_empty() {
            song.album_name = name.clone();
        }
    }
    let count = if truthy_opt(payload.get("nb_tracks")) {
        int_opt(payload.get("nb_tracks"))
    } else {
        songs.len() as i64
    };
    remember_track_count(album_id, count);
    let release_date = str_opt(payload.get("release_date")).trim().to_string();
    let genres: Vec<String> = array(obj_ref(payload.get("genres")).and_then(|g| g.get("data")))
        .into_iter()
        .filter(|genre| genre.is_object() && truthy_opt(genre.get("name")))
        .map(|genre| {
            str_of(genre.get("name").unwrap_or(&NULL))
                .trim()
                .to_string()
        })
        .collect();
    let contributors: Vec<Value> = array(payload.get("contributors"))
        .into_iter()
        .filter(|person| person.is_object() && truthy_opt(person.get("name")))
        .map(|person| {
            json!({
                "artist_id": id_str(person.get("id")),
                "name": str_opt(person.get("name")).trim(),
                "role": str_opt(person.get("role")).trim(),
            })
        })
        .collect();
    let tracks = serde_json::to_value(&songs).unwrap_or_else(|_| json!([]));
    Ok(json!({
        "album_id": album_id,
        "name": name,
        "artist": str_opt(artist.and_then(|a| a.get("name"))).trim(),
        "artist_id": id_str(artist.and_then(|a| a.get("id"))),
        "cover_url": cover,
        "release_date": release_date,
        "year": year_from_release_date(payload.get("release_date").unwrap_or(&NULL)),
        "label": str_opt(payload.get("label")).trim(),
        "genres": genres,
        "duration": int_opt(payload.get("duration")),
        "track_count": count,
        "fans": int_opt(payload.get("fans")),
        "release_type": release_type_label(payload.get("record_type").unwrap_or(&NULL)),
        "explicit": truthy_opt(payload.get("explicit_lyrics")),
        "upc": str_opt(payload.get("upc")).trim(),
        "url": str_opt(payload.get("link")),
        "contributors": contributors,
        "source": "deezer",
        "tracks": tracks,
    }))
}

/// [`finder_album`], through [`throttle`].
pub async fn album_release(client: &HttpClient, album_id: &str) -> Result<Value> {
    throttle().await;
    finder_album(client, album_id).await
}

// ── Discover: albums, editorial playlists and matching Spotify albums ──

/// Deezer's own editors publish a "100% <artist>" playlist under this account
/// name (verified live for a range of artists).
pub const EDITORIAL_OWNER: &str = "Deezer Artist Editor";
const EDITORIAL_PREFIX: &str = "100%";

/// Every release of a Deezer artist, as [`finder_artist_albums`] rows, each
/// page throttled.
pub async fn artist_discography(client: &HttpClient, artist_id: &str) -> Result<Vec<Value>> {
    throttle().await;
    let mut page = get_json(
        client,
        &format!("{BASE_URL}/artist/{artist_id}/albums"),
        &[("limit", "100")],
    )
    .await?;
    let mut rows = array(page.get("data"));
    while next_page_url(&page).is_some() {
        let url = next_page_url(&page).unwrap();
        throttle().await;
        page = get_json(client, &url, &[]).await?;
        rows.extend(array(page.get("data")));
    }
    Ok(map_rows(&rows, |row| finder_album_row(row, artist_id)))
}

/// Deezer's editorial "100% <name>" playlist, or `None`.
pub async fn editorial_playlist(client: &HttpClient, name: &str) -> Result<Option<Value>> {
    let wanted = file_name_key(name);
    if wanted.is_empty() {
        return Ok(None);
    }
    throttle().await;
    let query = format!("{EDITORIAL_PREFIX} {name}");
    let rows = array(
        get_json(
            client,
            &format!("{FINDER_SEARCH_URL}/playlist"),
            &[("q", &query), ("limit", "10")],
        )
        .await?
        .get("data"),
    );
    for row in rows {
        if !row.is_object() {
            continue;
        }
        let user = obj_ref(row.get("user"));
        if str_opt(user.and_then(|u| u.get("name"))) != EDITORIAL_OWNER {
            continue;
        }
        let title = str_opt(row.get("title")).trim().to_string();
        if !title.starts_with(EDITORIAL_PREFIX) {
            continue;
        }
        if file_name_key(&title[EDITORIAL_PREFIX.len()..]) != wanted {
            continue;
        }
        if !truthy_opt(row.get("id")) {
            continue;
        }
        let playlist_id = id_str(row.get("id"));
        let url = {
            let link = str_opt(row.get("link"));
            if link.is_empty() {
                format!("https://www.deezer.com/playlist/{playlist_id}")
            } else {
                link
            }
        };
        return Ok(Some(json!({
            "playlist_id": playlist_id,
            "name": title,
            "owner": EDITORIAL_OWNER,
            "cover_url": cover_from_images(&row, "picture"),
            "url": url,
        })));
    }
    Ok(None)
}

/// Deezer albums that may be *artist*'s *title*, as [`finder_album_row`] rows,
/// best match first.
pub async fn search_albums_by(
    client: &HttpClient,
    artist: &str,
    title: &str,
) -> Result<Vec<Value>> {
    let wanted = file_name_key(artist);
    let queries = [
        format!("artist:\"{artist}\" album:\"{title}\""),
        format!("{artist} {title}"),
    ];
    let mut found = Vec::new();
    for query in queries {
        throttle().await;
        let rows = array(
            get_json(
                client,
                &format!("{FINDER_SEARCH_URL}/album"),
                &[("q", &query), ("limit", "10")],
            )
            .await?
            .get("data"),
        );
        found = map_rows(&rows, |row| finder_album_row(row, ""));
        if found
            .iter()
            .any(|row| file_name_key(&str_of(row.get("artist").unwrap_or(&NULL))) == wanted)
        {
            break;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_deezer_url_recognises_kinds_and_locales() {
        assert_eq!(
            parse_deezer_url("https://www.deezer.com/track/123"),
            Some(("track".to_string(), "123".to_string()))
        );
        assert_eq!(
            parse_deezer_url("https://deezer.com/br/album/45?utm_source=share"),
            Some(("album".to_string(), "45".to_string()))
        );
        assert_eq!(
            parse_deezer_url("https://www.deezer.com/en/playlist/6"),
            Some(("playlist".to_string(), "6".to_string()))
        );
        assert_eq!(
            parse_deezer_url("deezer.com/artist/7"),
            Some(("artist".to_string(), "7".to_string()))
        );
        assert_eq!(
            parse_deezer_url("DEEZER.COM/TRACK/9"),
            Some(("track".to_string(), "9".to_string()))
        );
        assert_eq!(parse_deezer_url("https://example.com/track/1"), None);
        assert_eq!(parse_deezer_url("https://deezer.page.link/abc"), None);
    }

    #[test]
    fn artists_from_track_row_dedupes_lead_and_contributors() {
        let row = json!({
            "artist": {"name": "Lead"},
            "contributors": [
                {"name": "Lead"},
                {"name": "Guest"},
                {"name": "  "},
                "not-a-dict",
                {"name": "Guest"}
            ]
        });
        assert_eq!(
            artists_from_track_row(&row),
            vec!["Lead".to_string(), "Guest".to_string()]
        );
        assert!(artists_from_track_row(&json!({})).is_empty());
    }

    #[test]
    fn year_from_release_date_keeps_leading_four_digits() {
        assert_eq!(year_from_release_date(&json!("2011-05-03")), "2011");
        assert_eq!(year_from_release_date(&json!("2011")), "2011");
        assert_eq!(year_from_release_date(&json!("1999ab")), "1999");
        assert_eq!(year_from_release_date(&json!("abc1")), "");
        assert_eq!(year_from_release_date(&json!("20")), "");
        assert_eq!(year_from_release_date(&json!("")), "");
        assert_eq!(year_from_release_date(&json!(null)), "");
    }

    #[test]
    fn cover_from_images_picks_by_resolution_and_falls_back() {
        let all = json!({
            "cover_small": "s",
            "cover_medium": "m",
            "cover_big": "b",
            "cover_xl": "xl"
        });
        // Default resolution is 1200 (> Deezer's largest), so the largest wins.
        assert_eq!(cover_from_images(&all, "cover"), "xl");
        assert_eq!(cover_from_images_at(&all, "cover", 120), "m");
        assert_eq!(cover_from_images_at(&all, "cover", 56), "s");
        assert_eq!(cover_from_images_at(&all, "cover", 9999), "xl");

        let partial = json!({"cover_small": "s", "cover_medium": "m"});
        assert_eq!(cover_from_images(&partial, "cover"), "m");
        assert_eq!(cover_from_images(&json!({}), "cover"), "");
    }

    #[test]
    fn preview_link_only_accepts_https_clip_hosts() {
        assert_eq!(
            preview_link(&json!("https://cdnt-preview.dzcdn.net/abc")),
            "https://cdnt-preview.dzcdn.net/abc"
        );
        assert_eq!(
            preview_link(&json!("https://CDNT-PREVIEW.DZCDN.NET/abc")),
            "https://CDNT-PREVIEW.DZCDN.NET/abc"
        );
        assert_eq!(
            preview_link(&json!("http://cdnt-preview.dzcdn.net/abc")),
            ""
        );
        assert_eq!(preview_link(&json!("https://evil.com/abc")), "");
        assert_eq!(preview_link(&json!(123)), "");
    }

    #[test]
    fn has_real_picture_detects_placeholder_hash() {
        assert!(!has_real_picture(&json!({})));
        assert!(!has_real_picture(&json!({
            "picture_medium": "https://x/d41d8cd98f00b204e9800998ecf8427e-56x56.jpg"
        })));
        assert!(has_real_picture(&json!({
            "picture_medium": "https://x/real.jpg"
        })));
        // A placeholder small is skipped for a real xl.
        assert!(has_real_picture(&json!({
            "picture_small": "https://x/d41d8cd98f00b204e9800998ecf8427e-56x56.jpg",
            "picture_xl": "https://x/real.jpg"
        })));
    }

    #[test]
    fn release_type_label_maps_known_and_title_cases_rest() {
        assert_eq!(release_type_label(&json!("album")), "Album");
        assert_eq!(release_type_label(&json!("SINGLE")), "Single");
        assert_eq!(release_type_label(&json!("ep")), "EP");
        assert_eq!(release_type_label(&json!("compile")), "Compilation");
        assert_eq!(release_type_label(&json!("other")), "Other");
        assert_eq!(release_type_label(&json!("hip hop")), "Hip Hop");
        assert_eq!(release_type_label(&json!(null)), "Album");
        assert_eq!(release_type_label(&json!("")), "Album");
    }

    #[test]
    fn most_popular_exact_match_picks_most_fans() {
        let rows = vec![
            json!({"name": "Survivor", "nb_fan": 34, "id": 1}),
            json!({"name": "Survivor", "nb_fan": 261000, "id": 2}),
            json!({"name": "Other", "nb_fan": 9, "id": 3}),
        ];
        let best = most_popular_exact_match(&rows, "Survivor").unwrap();
        assert_eq!(best["id"], 2);
        assert!(most_popular_exact_match(&rows, "AC/DC").is_none());
        assert!(most_popular_exact_match(&rows, "???").is_none());
    }

    #[test]
    fn song_from_full_track_shapes_song_and_flags_unverified() {
        let row = json!({
            "id": 3135556,
            "title": "Harder, Better, Faster, Stronger",
            "duration": 224,
            "link": "https://www.deezer.com/track/3135556",
            "preview": "https://cdnt-preview.dzcdn.net/clip",
            "explicit_lyrics": false,
            "release_date": "2001-03-07",
            "artist": {"name": "Daft Punk"},
            "album": {"title": "Discovery", "cover_xl": "https://x/1000.jpg"},
            "contributors": [{"name": "Daft Punk"}]
        });
        let song = song_from_full_track(&row, 4, 14, "").unwrap();
        assert_eq!(song.song_id, "deezer-3135556");
        assert_eq!(song.name, "Harder, Better, Faster, Stronger");
        assert_eq!(song.artists, vec!["Daft Punk".to_string()]);
        assert_eq!(song.artist, "Daft Punk");
        assert_eq!(song.album_name, "Discovery");
        assert_eq!(song.cover_url, "https://x/1000.jpg");
        assert_eq!(song.duration, 224);
        assert_eq!(
            song.preview_url.as_deref(),
            Some("https://cdnt-preview.dzcdn.net/clip")
        );
        assert_eq!(song.release_date, "2001-03-07");
        assert_eq!(song.year, "2001");
        assert_eq!(song.track_number, Some(4));
        assert_eq!(song.album_track_total, Some(14));
        assert_eq!(song.source, "deezer");
        // A track resource carries contributors, so no unverified flag.
        assert_eq!(song.artists_unverified, None);

        // Without contributors, the artists are treated as unverified.
        let sparse = json!({
            "id": 1,
            "title": "Track",
            "artist": {"name": "Lead"}
        });
        let sparse_song = song_from_full_track(&sparse, 0, 0, "").unwrap();
        assert_eq!(sparse_song.artists_unverified, Some(true));

        assert!(
            song_from_full_track(&json!({"id": 1, "artist": {"name": "X"}}), 0, 0, "").is_none()
        );
    }

    #[test]
    fn chart_mappings_build_expected_shapes() {
        let track = chart_track_song(&json!({
            "id": 5,
            "title": "Song",
            "duration": 100,
            "link": "https://www.deezer.com/track/5",
            "preview": "http://insecure/clip",
            "explicit_lyrics": true,
            "artist": {"name": "Artist"},
            "album": {"title": "Album", "cover_medium": "https://x/250.jpg"}
        }))
        .unwrap();
        assert_eq!(track["song_id"], "deezer-5");
        assert_eq!(track["artists"], json!(["Artist"]));
        assert_eq!(track["cover_url"], "https://x/250.jpg");
        assert_eq!(track["preview_url"], "");
        assert_eq!(track["explicit"], true);
        assert_eq!(track["source"], "deezer");
        assert!(chart_track_song(&json!({"id": 5})).is_none());

        let album = chart_album_release(&json!({
            "id": 7,
            "title": "Album",
            "link": "https://www.deezer.com/album/7",
            "artist": {"name": "Artist"},
            "cover_big": "https://x/500.jpg"
        }))
        .unwrap();
        assert_eq!(album["album_id"], "7");
        assert_eq!(album["artist"], "Artist");
        assert_eq!(album["cover_url"], "https://x/500.jpg");

        let placeholder = chart_artist_release(&json!({
            "id": 9,
            "name": "Artist",
            "picture_medium": "https://x/d41d8cd98f00b204e9800998ecf8427e-250x250.jpg"
        }))
        .unwrap();
        assert_eq!(placeholder["cover_url"], "");
        let real = chart_artist_release(&json!({
            "id": 9,
            "name": "Artist",
            "picture_medium": "https://x/250.jpg"
        }))
        .unwrap();
        assert_eq!(real["cover_url"], "https://x/250.jpg");

        let playlist = chart_playlist_release(&json!({
            "id": 11,
            "title": "Playlist",
            "link": "https://www.deezer.com/playlist/11",
            "user": {"name": "Editor"},
            "picture_medium": "https://x/250.jpg"
        }))
        .unwrap();
        assert_eq!(playlist["playlist_id"], "11");
        assert_eq!(playlist["owner"], "Editor");
        assert_eq!(playlist["cover_url"], "https://x/250.jpg");
    }

    #[test]
    fn album_artist_mapping_uses_ids_and_names() {
        // Deezer's "Various Artists" id wins regardless of the localized name.
        let various = album_artist_fields_of(&json!({
            "artist": {"id": 5080, "name": "Vários intérpretes"}
        }));
        assert_eq!(various.album_artist, "Various Artists");
        assert!(various.compilation);

        let plain = album_artist_fields_of(&json!({
            "artist": {"id": 13, "name": "Daft Punk"}
        }));
        assert_eq!(plain.album_artist, "Daft Punk");
        assert!(!plain.compilation);

        let blank = album_artist_fields_of(&json!({}));
        assert!(blank.is_empty());
    }

    #[test]
    fn finder_album_row_fills_ids_and_counts() {
        let row = json!({
            "id": 42,
            "title": "Discovery",
            "release_date": "2001-03-07",
            "record_type": "album",
            "link": "https://www.deezer.com/album/42",
            "cover_xl": "https://x/1000.jpg",
            "artist": {"id": 13, "name": "Daft Punk"},
            "nb_tracks": 14,
            "fans": 3
        });
        let release = finder_album_row(&row, "").unwrap();
        assert_eq!(release["album_id"], "42");
        assert_eq!(release["artist"], "Daft Punk");
        assert_eq!(release["artist_id"], "13");
        assert_eq!(release["track_count"], 14);
        assert_eq!(release["release_type"], "Album");
        assert_eq!(release["year"], "2001");
        assert_eq!(release["fans"], 3);
    }
}
