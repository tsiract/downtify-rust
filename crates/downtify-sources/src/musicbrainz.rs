//! MusicBrainz: the release-type vocabulary and the artist lookup
//! (`RES-01`).
//!
//! Two halves of `downtify/metadata/musicbrainz.py` live here:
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
//!   MusicBrainz's rules ask.
//!
//! The catalogue half (release groups and an edition's tracks) is not ported
//! yet: nothing reads an artist's discography from here so far.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

use downtify_core::naming::file_name_key;

use crate::error::{Result, SourceError};
use crate::http::HttpClient;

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

/// The web service's raw transport, behind a trait so the artist lookup can be
/// exercised offline.
pub trait Transport: Send + Sync {
    /// GET *path* (relative to [`BASE`]) with *params*, answering the status
    /// code and the body when the request succeeded.
    fn get(&self, path: &str, params: Vec<(String, String)>) -> AttemptFuture<'_>;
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

    /// A MusicBrainz web service answering from scripted routes, recording the
    /// `(path, params)` of every call. A route with one answer repeats it; a
    /// route with several serves them in order (the Python suite's lists).
    #[derive(Default)]
    struct FakeWeb {
        routes: StdMutex<HashMap<String, Vec<Answer>>>,
        calls: StdMutex<Vec<RecordedCall>>,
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
}
