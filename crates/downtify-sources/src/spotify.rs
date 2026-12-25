//! Resolve Spotify links without the official Spotify Web API (`RES-01`).
//!
//! Ports `downtify/metadata/spotify.py`. Reads the public
//! `open.spotify.com/embed` pages, which expose the same data Spotify's
//! embedded player consumes — no client credentials, no authentication and no
//! premium account are required. A playlist longer than the embed lists is
//! paginated through the web player's persisted-GraphQL endpoint using the
//! anonymous token the embed pages hand out; when that fails the embed data is
//! used instead.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use downtify_core::naming::{AlbumArtistFields, album_artist_fields, file_name_key};
use regex::Regex;
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::error::{Result, SourceError};
use crate::http::{HttpClient, headers};
use crate::song::Song;

/// Recognises a Spotify URL or URI, with the entity type and its id.
static SPOTIFY_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:https?://)?(?:open\.)?spotify\.com/(?:intl-[a-z]{2}/)?(?P<type>track|album|playlist|artist|episode|show)/(?P<id>[A-Za-z0-9]+)",
    )
    .expect("valid regex")
});

/// Minimal UA Spotify sends the static OG-rich document to (only used for the
/// canonical open pages).
const ALBUM_OPEN_PAGE_UA: &str = "Mozilla/5.0";

/// The track embed carries no album; the canonical open track page names it.
static TRACK_OPEN_PAGE_ALBUM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)<meta\s+name=["']music:album["']\s+content=["']https://open\.spotify\.com/album/([A-Za-z0-9]{22})"#,
    )
    .expect("valid regex")
});
static TRACK_OPEN_PAGE_ALBUM_TRACK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta\s+name=["']music:album:track["']\s+content=["'](\d+)["']"#)
        .expect("valid regex")
});
static ALBUM_OPEN_PAGE_META_RELEASE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta\s+name=["']music:release_date["']\s+content=["']([^"']+)["']"#)
        .expect("valid regex")
});
static ALBUM_OPEN_PAGE_DATE_PUBLISHED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""datePublished"\s*:\s*"([^"]+)""#).expect("valid regex"));

/// The Next.js server-state blob an embed page carries.
static NEXT_DATA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<script[^>]*id="__NEXT_DATA__"[^>]*>(.*?)</script>"#).expect("valid regex")
});

/// Spotify's image hosts: the older `i.scdn.co`, and the
/// `image-cdn-<region>.spotifycdn.com` ones its embeds now return.
static IMAGE_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https?://(?:i\.scdn\.co|image-cdn-[a-z0-9]+\.spotifycdn\.com)/image/")
        .expect("valid regex")
});

/// Artists in an embed row's joined `subtitle` are split on a comma + no-break
/// space, or a full-width comma.
static SUBTITLE_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*(?:,\u{a0}|，)\s*").expect("valid regex"));

/// 429 is waited out by the throttle; these are retried inline.
const EMBED_TRANSIENT_HTTP: [u16; 3] = [502, 503, 504];
const EMBED_FETCH_ATTEMPTS: usize = 3;

/// Spotify publishes an album cover at 640, 300 and 64 px under one image id,
/// the size picked by a fixed prefix.
const SMALL_COVER_PREFIXES: [&str; 2] = ["ab67616d00001e02", "ab67616d00004851"];
const LARGEST_COVER_PREFIX: &str = "ab67616d0000b273";

/// The web player's persisted-GraphQL endpoint and the `fetchPlaylist` hash.
const PARTNER_API: &str = "https://api-partner.spotify.com/pathfinder/v1/query";
const GRAPHQL_HASH: &str = "a65e12194ed5fc443a1cdebed5fabe33ca5b07b987185d63c72483867ad13cb4";
const GRAPHQL_PAGE_LIMIT: i64 = 100;

/// `searchSuggestions` hash (the search-as-you-type box).
const SEARCH_SUGGESTIONS_HASH: &str =
    "b50ebd72524415b132ddaca04158fd7aca529da28be322c9924643c0633df5bd";
/// Any public embed page carries an anonymous access token; this artist's is
/// only fetched to get one.
const TOKEN_SEED_ARTIST_ID: &str = "6XyY86QOPPrYVGvF9ch6wz";
const TOKEN_FALLBACK_TTL: f64 = 300.0;

/// The embed player's 30 s clips live on this host, as
/// `https://p.scdn.co/mp3-preview/<hash>`.
const PREVIEW_HOST: &str = "p.scdn.co";

/// The cover each playlist's embed page showed when its songs were last read.
const SEEN_COVER_SECONDS: f64 = 600.0;

/// What a resolved Spotify link points to.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    /// A single track.
    Track(Box<Song>),
    /// An album's or playlist's tracks.
    Songs(Vec<Song>),
}

/// `(type, id)` for a Spotify URL/URI, or `None` if it is not one.
pub fn parse_spotify_url(url: &str) -> Option<(String, String)> {
    if url.is_empty() {
        return None;
    }
    if url.starts_with("spotify:") {
        let mut parts = url.splitn(3, ':');
        let (_prefix, kind, sid) = (parts.next()?, parts.next()?, parts.next()?);
        return Some((kind.to_string(), sid.to_string()));
    }
    let captures = SPOTIFY_URL_RE.captures(url)?;
    Some((
        captures.name("type")?.as_str().to_string(),
        captures.name("id")?.as_str().to_string(),
    ))
}

/// A Spotify resolver bound to one [`HttpClient`].
#[derive(Clone)]
pub struct SpotifyClient {
    http: HttpClient,
}

impl Default for SpotifyClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SpotifyClient {
    /// A client with the default proxy policy.
    pub fn new() -> Self {
        Self {
            http: HttpClient::new(),
        }
    }

    /// A client over an explicit [`HttpClient`].
    pub fn with_http(http: HttpClient) -> Self {
        Self { http }
    }

    /// The underlying HTTP client.
    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// The raw embed entity for a Spotify URL of any `kind` (`show`/`episode`
    /// resolve to an `episode` entity).
    pub async fn fetch_embed_entity(&self, kind: &str, spotify_id: &str) -> Result<Value> {
        entity_from(&self.fetch_embed_json(kind, spotify_id).await?)
    }

    /// Fetch and parse an embed page's `__NEXT_DATA__` blob, retrying the
    /// transient statuses.
    async fn fetch_embed_json(&self, kind: &str, spotify_id: &str) -> Result<Value> {
        let url = format!("https://open.spotify.com/embed/{kind}/{spotify_id}");
        let request_headers = headers(&[("Accept-Language", "en-US,en;q=0.9")]);
        for attempt in 0..EMBED_FETCH_ATTEMPTS {
            let response = self
                .http
                .raw()
                .get(&url)
                .headers(request_headers.clone())
                .send()
                .await
                .map_err(|source| SourceError::http(&url, source))?;
            let status = response.status();
            if !status.is_success() {
                if EMBED_TRANSIENT_HTTP.contains(&status.as_u16())
                    && attempt < EMBED_FETCH_ATTEMPTS - 1
                {
                    debug!(
                        status = status.as_u16(),
                        kind,
                        spotify_id,
                        attempt = attempt + 1,
                        "Spotify embed transient HTTP, retrying"
                    );
                    tokio::time::sleep(Duration::from_secs_f64(1.0 * (attempt as f64 + 1.0))).await;
                    continue;
                }
                return Err(SourceError::shape(
                    "spotify",
                    format!("embed HTTP {status} for {kind}/{spotify_id}"),
                ));
            }
            let text = response
                .text()
                .await
                .map_err(|source| SourceError::http(&url, source))?;
            let blob = NEXT_DATA_RE
                .captures(&text)
                .and_then(|captures| captures.get(1))
                .map(|matched| matched.as_str())
                .ok_or_else(|| SourceError::shape("spotify", "embed payload not found"))?;
            return serde_json::from_str(blob)
                .map_err(|error| SourceError::shape("spotify", format!("embed JSON: {error}")));
        }
        Err(SourceError::shape("spotify", "embed fetch did not run"))
    }

    /// Whether the playlist embed is public; a 404 page is a
    /// [`SourceError::PlaylistNotPublic`].
    async fn playlist_embed_json(&self, playlist_id: &str) -> Result<Value> {
        let payload = self.fetch_embed_json("playlist", playlist_id).await?;
        let status = payload
            .get("props")
            .and_then(|props| props.get("pageProps"))
            .and_then(|props| props.get("status"))
            .and_then(Value::as_i64);
        if status == Some(404) {
            return Err(SourceError::PlaylistNotPublic {
                playlist_id: playlist_id.to_string(),
            });
        }
        Ok(payload)
    }

    /// Parse a release date from the public album HTML when the embed omits it.
    async fn album_release_date_from_open_page(&self, album_id: &str) -> String {
        if !is_simple_id(album_id) {
            return String::new();
        }
        let url = format!("https://open.spotify.com/album/{album_id}");
        let response = self
            .http
            .raw()
            .get(&url)
            .header("User-Agent", ALBUM_OPEN_PAGE_UA)
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
            .await;
        let Ok(response) = response else {
            debug!(album_id, "Spotify open album page fetch failed");
            return String::new();
        };
        let Ok(response) = response.error_for_status() else {
            return String::new();
        };
        let Ok(html) = response.text().await else {
            return String::new();
        };
        let raw = ALBUM_OPEN_PAGE_META_RELEASE_RE
            .captures(&html)
            .or_else(|| ALBUM_OPEN_PAGE_DATE_PUBLISHED_RE.captures(&html))
            .and_then(|captures| captures.get(1))
            .map(|matched| matched.as_str().to_string());
        let normalized = normalize_release_date_text(raw.as_deref());
        if !normalized.is_empty() {
            debug!(album_id, release_date = %normalized, "Spotify album release_date from open page");
        }
        normalized
    }

    /// `(album_id, track_number)` from the public track page's `music:album`
    /// meta tags.
    async fn album_ref_from_open_track_page(&self, track_id: &str) -> (String, Option<i64>) {
        if !is_22_id(track_id) {
            return (String::new(), None);
        }
        let url = format!("https://open.spotify.com/track/{track_id}");
        let response = self
            .http
            .raw()
            .get(&url)
            .header("User-Agent", ALBUM_OPEN_PAGE_UA)
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
            .await;
        let Ok(response) = response else {
            debug!(track_id, "Spotify open track page fetch failed");
            return (String::new(), None);
        };
        let Ok(response) = response.error_for_status() else {
            return (String::new(), None);
        };
        let Ok(html) = response.text().await else {
            return (String::new(), None);
        };
        let Some(album) = TRACK_OPEN_PAGE_ALBUM_RE
            .captures(&html)
            .and_then(|captures| captures.get(1))
        else {
            return (String::new(), None);
        };
        let number = TRACK_OPEN_PAGE_ALBUM_TRACK_RE
            .captures(&html)
            .and_then(|captures| captures.get(1))
            .and_then(|matched| matched.as_str().parse::<i64>().ok())
            .filter(|value| *value != 0);
        (album.as_str().to_string(), number)
    }

    /// Fill `song`'s album fields from the album the public track page names.
    async fn fill_album_from_open_page(&self, song: &mut Song, track_id: &str) {
        let (album_id, track_number) = self.album_ref_from_open_track_page(track_id).await;
        if album_id.is_empty() {
            return;
        }
        let entity = match self.fetch_embed_json("album", &album_id).await {
            Ok(payload) => match entity_from(&payload) {
                Ok(entity) => entity,
                Err(_) => return,
            },
            Err(_) => {
                debug!(album_id, "Spotify album embed lookup failed");
                return;
            }
        };
        let name = first_string(&entity, &["name", "title"]).trim().to_string();
        if name.is_empty() {
            return;
        }
        song.album_name = name;
        if song.album_artist.as_deref().unwrap_or("").is_empty() {
            let fields = album_artist_from_subtitle(entity.get("subtitle"));
            song.set_album_artist_fields(&fields);
        }
        if let Some(number) = track_number
            && song.track_number.is_none()
        {
            song.track_number = Some(number);
        }
        let track_items = track_items_of(&entity);
        if !track_items.is_empty() && song.album_track_total.is_none() {
            song.album_track_total = Some(track_items.len() as i64);
        }
    }

    /// A Spotify track as a [`Song`], from its embed page.
    pub async fn track_from_id(&self, track_id: &str, with_album: bool) -> Result<Song> {
        let payload = self.fetch_embed_json("track", track_id).await?;
        let entity = entity_from(&payload)?;
        let mut song = track_dict(&entity, track_id, "", "", "");
        if with_album && song.album_name.is_empty() {
            self.fill_album_from_open_page(&mut song, track_id).await;
        }
        Ok(song)
    }

    /// An album's tracks.
    pub async fn album_tracks_from_id(&self, album_id: &str) -> Result<Vec<Song>> {
        let payload = self.fetch_embed_json("album", album_id).await?;
        let entity = entity_from(&payload)?;
        let album_name = first_string(&entity, &["name"]);
        let cover = cover_url(&entity);
        let track_items = track_items_of(&entity);
        let album_track_total = track_items.len() as i64;
        let mut album_release_date = release_date_str(&entity);
        if album_release_date.is_empty() {
            album_release_date = self.album_release_date_from_open_page(album_id).await;
        }
        let album_fields = album_artist_from_subtitle(entity.get("subtitle"));
        let mut songs = Vec::new();
        for (slot, item) in track_items.iter().enumerate() {
            let Some(mut track) = embed_row_track(item) else {
                continue;
            };
            let track_id = track
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| id_from_uri(&str_of(track.get("uri"))));
            if track_id.is_empty() {
                continue;
            }
            if !has_artists(&track) && !has_subtitle(&track) {
                let artists = if entity.get("artists").is_some_and(has_artists) {
                    entity.get("artists").cloned().unwrap_or(Value::Null)
                } else {
                    Value::Array(
                        artists_from_subtitle(entity.get("subtitle"))
                            .into_iter()
                            .map(Value::String)
                            .collect(),
                    )
                };
                if let Value::Object(map) = &mut track {
                    map.insert("artists".to_string(), artists);
                }
            }
            let mut row = track_dict(&track, &track_id, &album_name, &cover, &album_release_date);
            row.track_number = Some(slot as i64 + 1);
            row.album_track_total = Some(album_track_total);
            row.preview_url = Some(track_preview_url(&track));
            row.set_album_artist_fields(&album_fields);
            songs.push(row);
        }
        Ok(songs)
    }

    /// A playlist's tracks, paginated through the web player's GraphQL when a
    /// token is available, else the embed's own list.
    pub async fn playlist_tracks_from_id(&self, playlist_id: &str) -> Result<Vec<Song>> {
        let (_name, tracks) = self.playlist_info_and_tracks(playlist_id).await?;
        Ok(tracks)
    }

    /// `(playlist_name, tracks)`.
    pub async fn playlist_info_and_tracks(&self, playlist_id: &str) -> Result<(String, Vec<Song>)> {
        let payload = self.playlist_embed_json(playlist_id).await?;
        let entity = entity_from(&payload)?;
        note_playlist_cover(playlist_id, &entity);
        let embed_name = {
            let name = first_string(&entity, &["name", "title"]);
            if name.is_empty() {
                playlist_id.to_string()
            } else {
                name
            }
        };
        if let Some(token) = token_from_embed_payload(&payload) {
            match self.graphql_all_tracks(playlist_id, &token).await {
                Ok((name, mut tracks)) => {
                    with_embed_previews(&mut tracks, &entity);
                    return Ok((name.unwrap_or(embed_name), tracks));
                }
                Err(error) => {
                    warn!(playlist_id, %error, "Spotify GraphQL pagination failed; using embed data");
                }
            }
        }
        Ok((embed_name, parse_playlist_tracks(&entity)))
    }

    /// A playlist's name from its public embed page.
    pub async fn playlist_name_from_id(&self, playlist_id: &str) -> Result<String> {
        let entity = entity_from(&self.playlist_embed_json(playlist_id).await?)?;
        let name = first_string(&entity, &["name", "title"]);
        Ok(if name.is_empty() {
            playlist_id.to_string()
        } else {
            name
        })
    }

    /// Largest cover art Spotify's public playlist embed page offers.
    pub async fn playlist_cover_url_from_id(&self, playlist_id: &str) -> Result<String> {
        let entity = entity_from(&self.playlist_embed_json(playlist_id).await?)?;
        Ok(cover_url(&entity))
    }

    /// An artist's display name from their embed page.
    pub async fn artist_name_from_id(&self, artist_id: &str) -> Result<String> {
        let entity = entity_from(&self.fetch_embed_json("artist", artist_id).await?)?;
        let name = first_string(&entity, &["name", "title"]).trim().to_string();
        if name.is_empty() {
            return Err(SourceError::shape(
                "spotify",
                format!("Could not read artist name for {artist_id}"),
            ));
        }
        Ok(name)
    }

    /// Largest square photo an artist's embed page offers.
    pub async fn artist_image_url_from_id(&self, artist_id: &str) -> Result<String> {
        let entity = entity_from(&self.fetch_embed_json("artist", artist_id).await?)?;
        Ok(cover_url(&entity))
    }

    /// Fill missing Spotify tagging fields from the per-track embed.
    pub async fn enrich_track_if_sparse(&self, song: &Song, with_album: bool) -> Song {
        if song.source != "spotify" || !is_22_id(&song.song_id) {
            return song.clone();
        }
        let has_date = !song.release_date.trim().is_empty() || !song.year.trim().is_empty();
        let has_track = song.track_number.is_some();
        let need_album = with_album && song.album_name.trim().is_empty();
        let unverified = song.artists_unverified == Some(true);
        if has_date && has_track && !need_album && !unverified {
            return song.clone();
        }
        let full = match self.track_from_id(&song.song_id, need_album).await {
            Ok(full) => full,
            Err(error) => {
                debug!(track_id = %song.song_id, %error, "Per-track Spotify enrich failed");
                return song.clone();
            }
        };
        merge_full_track_metadata(song, &full)
    }

    /// Spotify id of `track_id`'s first credited artist.
    pub async fn primary_artist_id_from_track_id(&self, track_id: &str) -> Result<Option<String>> {
        let entity = entity_from(&self.fetch_embed_json("track", track_id).await?)?;
        let Some(Value::Array(raw)) = entity.get("artists") else {
            return Ok(None);
        };
        let Some(Value::Object(first)) = raw.first() else {
            return Ok(None);
        };
        let id = id_from_uri(&str_of(first.get("uri")));
        Ok(if id.is_empty() { None } else { Some(id) })
    }

    /// Spotify id of the artist `name` among those credited on `track_id`.
    pub async fn credited_artist_id_from_track_id(
        &self,
        track_id: &str,
        name: &str,
    ) -> Result<Option<String>> {
        let wanted = file_name_key(name);
        if wanted.is_empty() {
            return Ok(None);
        }
        let entity = entity_from(&self.fetch_embed_json("track", track_id).await?)?;
        if let Some(Value::Array(items)) = entity.get("artists") {
            for item in items {
                let Value::Object(map) = item else {
                    continue;
                };
                if file_name_key(&str_of(map.get("name"))) == wanted {
                    let id = id_from_uri(&str_of(map.get("uri")));
                    return Ok(if id.is_empty() { None } else { Some(id) });
                }
            }
        }
        Ok(None)
    }

    /// Spotify search suggestions bucketed into artists/albums/playlists.
    pub async fn search(&self, text: &str) -> Result<SearchResults> {
        let items = self.search_suggestion_items(text.trim()).await?;
        Ok(search_results(&items))
    }

    /// The Spotify artist whose name matches `name` exactly.
    pub async fn search_artist_by_name(&self, name: &str) -> Result<Option<ArtistRef>> {
        let wanted = file_name_key(name.trim());
        if wanted.is_empty() {
            return Ok(None);
        }
        let items = match self.search_suggestion_items(name.trim()).await {
            Ok(items) => items,
            Err(_) => return Ok(None),
        };
        Ok(pick_artist_by_name(search_results(&items).artists, &wanted))
    }

    /// The top results of the web player's search-as-you-type box.
    async fn search_suggestion_items(&self, text: &str) -> Result<Vec<Value>> {
        let token = self
            .anonymous_token()
            .await
            .ok_or_else(|| SourceError::shape("spotify", "No anonymous Spotify token"))?;
        let variables = json!({
            "query": text,
            "limit": 20,
            "numberOfTopResults": 20,
            "offset": 0,
            "includeAuthors": false,
        });
        let data = self
            .persisted_query(
                "searchSuggestions",
                &variables,
                SEARCH_SUGGESTIONS_HASH,
                &token,
            )
            .await?;
        Ok(data
            .get("data")
            .and_then(|data| data.get("searchV2"))
            .and_then(|search| search.get("topResultsV2"))
            .and_then(|top| top.get("itemsV2"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Resolve any Spotify URL to a single song or a list of songs.
    pub async fn resolve(&self, url: &str) -> Result<Resolved> {
        let (kind, id) = parse_spotify_url(url).ok_or_else(|| SourceError::NotAUrl {
            provider: "spotify",
            input: url.to_string(),
        })?;
        match kind.as_str() {
            "track" => Ok(Resolved::Track(Box::new(
                self.track_from_id(&id, true).await?,
            ))),
            "album" => Ok(Resolved::Songs(self.album_tracks_from_id(&id).await?)),
            "playlist" => Ok(Resolved::Songs(self.playlist_tracks_from_id(&id).await?)),
            other => Err(SourceError::shape(
                "spotify",
                format!("Unsupported Spotify entity type: {other}"),
            )),
        }
    }

    // --- GraphQL (anonymous web-player token) ---

    /// The JSON answer of one persisted query against the player's GraphQL.
    async fn persisted_query(
        &self,
        operation: &str,
        variables: &Value,
        sha256_hash: &str,
        token: &str,
    ) -> Result<Value> {
        let extensions = json!({
            "persistedQuery": { "version": 1, "sha256Hash": sha256_hash }
        });
        let response = self
            .http
            .raw()
            .get(PARTNER_API)
            .query(&[
                ("operationName", operation.to_string()),
                ("variables", variables.to_string()),
                ("extensions", extensions.to_string()),
            ])
            .bearer_auth(token)
            .header("app-platform", "WebPlayer")
            .send()
            .await
            .map_err(|source| SourceError::http(PARTNER_API, source))?;
        let response = response
            .error_for_status()
            .map_err(|source| SourceError::http(PARTNER_API, source))?;
        response
            .json::<Value>()
            .await
            .map_err(|source| SourceError::http(PARTNER_API, source))
    }

    async fn graphql_fetch_page(
        &self,
        playlist_id: &str,
        token: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Value> {
        let variables = json!({
            "uri": format!("spotify:playlist:{playlist_id}"),
            "offset": offset,
            "limit": limit,
            "enableWatchFeedEntrypoint": false,
            "includeEpisodeContentRatingsV2": false,
        });
        let data = self
            .persisted_query("fetchPlaylist", &variables, GRAPHQL_HASH, token)
            .await?;
        if let Some(errors) = data.get("errors") {
            return Err(SourceError::shape(
                "spotify",
                format!("GraphQL errors: {errors}"),
            ));
        }
        data.get("data")
            .and_then(|data| data.get("playlistV2"))
            .cloned()
            .ok_or_else(|| SourceError::shape("spotify", "GraphQL playlistV2 missing"))
    }

    async fn graphql_all_tracks(
        &self,
        playlist_id: &str,
        token: &str,
    ) -> Result<(Option<String>, Vec<Song>)> {
        let mut items: Vec<Value> = Vec::new();
        let mut offset = 0i64;
        let mut name: Option<String> = None;
        loop {
            let pv2 = self
                .graphql_fetch_page(playlist_id, token, offset, GRAPHQL_PAGE_LIMIT)
                .await?;
            if name.is_none() {
                name = pv2
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
            }
            let (page, total) = graphql_page_items(&pv2);
            let page_len = page.len() as i64;
            items.extend(page);
            offset += page_len;
            if page_len == 0 || offset >= total {
                break;
            }
        }
        let songs = songs_from_graphql_items(&Value::Array(items));
        Ok((name, songs))
    }

    /// An anonymous web-player access token, cached until it expires.
    async fn anonymous_token(&self) -> Option<String> {
        static CACHE_TOKEN: LazyLock<Mutex<Option<(String, Instant)>>> =
            LazyLock::new(|| Mutex::new(None));
        if let Ok(guard) = CACHE_TOKEN.lock()
            && let Some((token, expiry)) = guard.as_ref()
            && Instant::now() < *expiry
        {
            return Some(token.clone());
        }
        let payload = self
            .fetch_embed_json("artist", TOKEN_SEED_ARTIST_ID)
            .await
            .ok()?;
        let token = token_from_embed_payload(&payload)?;
        let expires = token_expiry_instant(&payload);
        if let Ok(mut guard) = CACHE_TOKEN.lock() {
            *guard = Some((token.clone(), expires));
        }
        Some(token)
    }
}

// --- Pure helpers ---

/// The embed entity, from the Next.js server state.
fn entity_from(payload: &Value) -> Result<Value> {
    let page_props = payload
        .get("props")
        .and_then(|props| props.get("pageProps"));
    let state_entity = page_props
        .and_then(|props| props.get("state"))
        .and_then(|state| state.get("data"))
        .and_then(|data| data.get("entity"));
    let direct = page_props.and_then(|props| props.get("entity"));
    let data_entity = page_props
        .and_then(|props| props.get("data"))
        .and_then(|data| data.get("entity"));
    for candidate in [state_entity, direct, data_entity] {
        if let Some(value) = candidate
            && value.is_object()
        {
            return Ok(value.clone());
        }
    }
    Err(SourceError::shape(
        "spotify",
        "entity not found in embed payload",
    ))
}

/// A Spotify album cover at the largest size Spotify publishes.
pub fn largest_cover_url(url: &str) -> String {
    if url.is_empty() || !IMAGE_URL_RE.is_match(url) {
        return url.to_string();
    }
    for prefix in SMALL_COVER_PREFIXES {
        if url.contains(prefix) {
            return url.replace(prefix, LARGEST_COVER_PREFIX);
        }
    }
    url.to_string()
}

/// The largest of `sources`, an album cover always at its 640 px size.
fn largest_image(sources: Option<&Value>) -> String {
    let Some(Value::Array(items)) = sources else {
        return String::new();
    };
    let mut sized: Vec<&Value> = items
        .iter()
        .filter(|item| matches!(item.get("url"), Some(Value::String(url)) if !url.is_empty()))
        .collect();
    if sized.is_empty() {
        return String::new();
    }
    sized.sort_by_key(|item| {
        let width = int_or_zero(item.get("width"));
        let key = if width != 0 {
            width
        } else {
            int_or_zero(item.get("maxWidth"))
        };
        std::cmp::Reverse(key)
    });
    largest_cover_url(&str_of(sized[0].get("url")))
}

/// The best cover URL an entity carries.
fn cover_url(entity: &Value) -> String {
    let mut candidates: Vec<Value> = Vec::new();
    if let Some(Value::Array(items)) = entity
        .get("coverArt")
        .and_then(|cover| cover.get("sources"))
    {
        candidates.extend(items.iter().cloned());
    }
    if let Some(Value::Array(items)) = entity
        .get("visualIdentity")
        .and_then(|visual| visual.get("image"))
    {
        candidates.extend(items.iter().cloned());
    }
    if let Some(album) = entity.get("album").filter(|album| album.is_object()) {
        if let Some(Value::Array(items)) =
            album.get("coverArt").and_then(|cover| cover.get("sources"))
        {
            candidates.extend(items.iter().cloned());
        }
        if let Some(Value::Array(items)) = album.get("images") {
            candidates.extend(items.iter().cloned());
        }
    }
    largest_image(Some(&Value::Array(candidates)))
}

/// The artists named by an entity, structured first, then from its subtitle.
fn artist_names(entity: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(Value::Array(raw)) = entity.get("artists") {
        for item in raw {
            match item {
                Value::String(text) => {
                    if !text.trim().is_empty() {
                        names.push(text.trim().to_string());
                    }
                }
                Value::Object(map) => {
                    if let Some(Value::String(name)) = map.get("name")
                        && !name.is_empty()
                    {
                        names.push(name.clone());
                    }
                }
                _ => {}
            }
        }
    }
    if !names.is_empty() {
        return names;
    }
    artists_from_subtitle(entity.get("subtitle"))
}

/// Whether an entity's artists had to be read from an ambiguous subtitle.
fn artists_unverified(entity: &Value) -> bool {
    if entity.get("artists").is_some_and(has_artists) {
        return false;
    }
    ambiguous_subtitle(entity.get("subtitle"))
}

/// The artists in an embed row's joined `subtitle`.
fn artists_from_subtitle(subtitle: Option<&Value>) -> Vec<String> {
    let Some(Value::String(text)) = subtitle else {
        return Vec::new();
    };
    if text.is_empty() {
        return Vec::new();
    }
    SUBTITLE_SPLIT_RE
        .split(text)
        .map(|name| {
            name.replace('\u{a0}', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|name| !name.trim().is_empty())
        .collect()
}

/// Whether a name read from `subtitle` still holds a comma.
fn ambiguous_subtitle(subtitle: Option<&Value>) -> bool {
    artists_from_subtitle(subtitle)
        .iter()
        .any(|name| name.contains(','))
}

/// Whether a value is a non-empty `artists` list.
fn has_artists(value: &Value) -> bool {
    matches!(value, Value::Array(items) if items.iter().any(|item| match item {
        Value::String(text) => !text.trim().is_empty(),
        Value::Object(map) => map.get("name").and_then(Value::as_str).is_some_and(|n| !n.is_empty()),
        _ => false,
    }))
}

/// Whether an entity carries a usable subtitle.
fn has_subtitle(entity: &Value) -> bool {
    matches!(entity.get("subtitle"), Some(Value::String(text)) if !text.trim().is_empty())
}

/// Normalize Spotify `isoString` (or similar) to `YYYY-MM-DD` or year.
fn normalize_release_date_text(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    let mut text = raw.trim().to_string();
    if text.is_empty() {
        return String::new();
    }
    if let Some((head, _)) = text.split_once('T') {
        text = head.trim().to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    if len >= 10
        && chars[4] == '-'
        && chars[7] == '-'
        && chars[0..4].iter().all(char::is_ascii_digit)
        && chars[5..7].iter().all(char::is_ascii_digit)
        && chars[8..10].iter().all(char::is_ascii_digit)
    {
        return chars[..10].iter().collect();
    }
    if len >= 7
        && chars[4] == '-'
        && chars[0..4].iter().all(char::is_ascii_digit)
        && chars[5..7].iter().all(char::is_ascii_digit)
    {
        return format!(
            "{}-{}-01",
            chars[..4].iter().collect::<String>(),
            chars[5..7].iter().collect::<String>()
        );
    }
    if len >= 4 && chars[0..4].iter().all(char::is_ascii_digit) {
        return chars[..4].iter().collect();
    }
    text
}

/// Coerce an embed/GraphQL month or day int (reject bool).
fn calendar_component(raw: Option<&Value>) -> Option<i64> {
    match raw? {
        Value::Bool(_) | Value::Null => None,
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|f| f.fract() == 0.0)
                .map(|f| f as i64)
        }),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// A four-digit year from a value, or `None`.
fn coerce_four_digit_year(raw: Option<&Value>) -> Option<i64> {
    let year = match raw? {
        Value::Bool(_) | Value::Null => return None,
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|f| f.fract() == 0.0)
                .map(|f| f as i64)
        })?,
        Value::String(text) => {
            let text = text.trim();
            if text.len() != 4 {
                return None;
            }
            text.parse::<i64>().ok()?
        }
        _ => return None,
    };
    (1000..=9999).contains(&year).then_some(year)
}

/// Extract a tagging-friendly date string from embed/GraphQL fields.
fn release_date_raw_from_field(release: Option<&Value>) -> String {
    release_date_raw_at_depth(release, 0)
}

fn release_date_raw_at_depth(release: Option<&Value>, depth: usize) -> String {
    if depth > 6 {
        return String::new();
    }
    match release {
        Some(Value::Object(map)) => {
            if let Some(Value::String(iso)) = map.get("isoString") {
                let out = normalize_release_date_text(Some(iso.trim()));
                if !out.is_empty() {
                    return out;
                }
            }
            if let Some(nested) = map.get("date")
                && !nested.is_null()
            {
                let out = release_date_raw_at_depth(Some(nested), depth + 1);
                if !out.is_empty() {
                    return out;
                }
            }
            let year = coerce_four_digit_year(map.get("year"));
            let ys = year.map(|y| y.to_string()).unwrap_or_default();
            let mi = calendar_component(map.get("month"));
            let di = calendar_component(map.get("day"));
            let precision = map
                .get("precision")
                .and_then(Value::as_str)
                .map(str::to_lowercase)
                .unwrap_or_default();
            if precision == "year" && !ys.is_empty() {
                return ys;
            }
            if !ys.is_empty()
                && let Some(mi) = mi.filter(|mi| (1..=12).contains(mi))
            {
                let mm = format!("{mi:02}");
                if let Some(di) = di.filter(|di| (1..=31).contains(di)) {
                    return format!("{ys}-{mm}-{di:02}");
                }
                if precision == "month" || precision == "day" {
                    return format!("{ys}-{mm}-01");
                }
            }
            if !ys.is_empty() {
                return ys;
            }
            String::new()
        }
        Some(Value::String(text)) => normalize_release_date_text(Some(text)),
        _ => String::new(),
    }
}

/// The release date string of an entity, prefering a full calendar date.
fn release_date_str(entity: &Value) -> String {
    let direct = release_date_raw_from_field(entity.get("releaseDate"));
    if !direct.is_empty() {
        return direct;
    }
    if let Some(album) = entity.get("album").filter(|album| album.is_object()) {
        for key in ["releaseDate", "date"] {
            let date = release_date_raw_from_field(album.get(key));
            if !date.is_empty() {
                return date;
            }
        }
    }
    String::new()
}

/// The four-digit year at the head of a release date string.
fn year_from_release_date(release_date: &str) -> String {
    let chars: Vec<char> = release_date.chars().collect();
    if chars.len() >= 4 && chars[0..4].iter().all(char::is_ascii_digit) {
        return chars[..4].iter().collect();
    }
    String::new()
}

/// The album-owner fields from an album embed's `subtitle`.
fn album_artist_from_subtitle(subtitle: Option<&Value>) -> AlbumArtistFields {
    let names = artists_from_subtitle(subtitle);
    album_artist_fields(names.first().map(String::as_str).unwrap_or(""), "")
}

/// A track dict for a playlist/album embed row.
fn embed_row_track(item: &Value) -> Option<Value> {
    let Some(inner) = item.get("track").filter(|inner| inner.is_object()) else {
        return item.is_object().then(|| item.clone());
    };
    let subtitle = item.get("subtitle");
    let inner_has_subtitle =
        matches!(inner.get("subtitle"), Some(Value::String(s)) if !s.is_empty());
    if let Some(Value::String(text)) = subtitle
        && !text.trim().is_empty()
        && !inner_has_subtitle
    {
        let mut clone = inner.clone();
        if let Value::Object(map) = &mut clone {
            map.insert("subtitle".to_string(), Value::String(text.clone()));
        }
        return Some(clone);
    }
    Some(inner.clone())
}

/// The track list of an album/artist entity (`trackList`, else `tracks.items`).
fn track_items_of(entity: &Value) -> Vec<Value> {
    if let Some(Value::Array(items)) = entity.get("trackList")
        && !items.is_empty()
    {
        return items.clone();
    }
    if let Some(Value::Array(items)) = entity.get("tracks").and_then(|tracks| tracks.get("items")) {
        return items.clone();
    }
    Vec::new()
}

/// A Spotify track as a [`Song`], from an embed entity.
fn track_dict(
    entity: &Value,
    track_id: &str,
    fallback_album: &str,
    fallback_cover: &str,
    fallback_release_date: &str,
) -> Song {
    let duration_ms = int_or_zero(entity.get("duration"))
        .max(0)
        .max(int_or_zero(entity.get("duration_ms")));
    let album_name = entity
        .get("album")
        .filter(|album| album.is_object())
        .map(|album| str_of(album.get("name")))
        .unwrap_or_default();
    let cover = {
        let cover = cover_url(entity);
        if cover.is_empty() {
            fallback_cover.to_string()
        } else {
            cover
        }
    };
    let names = artist_names(entity);
    let mut release_date = release_date_str(entity);
    if release_date.is_empty() {
        release_date = fallback_release_date.trim().to_string();
    }
    let year = year_from_release_date(&release_date);
    let explicit = is_truthy(entity.get("isExplicit")) || is_truthy(entity.get("explicit"));
    let mut song = Song {
        song_id: track_id.to_string(),
        name: first_string(entity, &["name", "title"]),
        artists: names.clone(),
        artist: names.join(", "),
        album_name: if album_name.is_empty() {
            fallback_album.to_string()
        } else {
            album_name
        },
        cover_url: cover,
        duration: if duration_ms != 0 {
            duration_ms / 1000
        } else {
            0
        },
        url: if track_id.is_empty() {
            String::new()
        } else {
            format!("https://open.spotify.com/track/{track_id}")
        },
        explicit,
        release_date,
        year,
        source: "spotify".to_string(),
        ..Default::default()
    };
    if artists_unverified(entity) {
        song.artists_unverified = Some(true);
    }
    let raw_track_number = entity
        .get("trackNumber")
        .or_else(|| entity.get("track_number"));
    if let Some(number) = to_int(raw_track_number)
        && number > 0
    {
        song.track_number = Some(number);
    }
    if let Some(album) = entity.get("album").filter(|album| album.is_object()) {
        let raw_total = album
            .get("trackCount")
            .or_else(|| album.get("tracks").and_then(|tracks| tracks.get("total")));
        if let Some(total) = to_int(raw_total)
            && total > 0
        {
            song.album_track_total = Some(total);
        }
    }
    song
}

/// Apply per-track embed fields onto a sparse playlist/browse row.
fn merge_full_track_metadata(song: &Song, full: &Song) -> Song {
    let mut merged = song.clone();
    if !full.cover_url.is_empty() {
        merged.cover_url = full.cover_url.clone();
    }
    if !full.year.is_empty() {
        merged.year = full.year.clone();
    }
    if !full.release_date.is_empty() {
        merged.release_date = full.release_date.clone();
    }
    if !full.album_name.is_empty() {
        merged.album_name = full.album_name.clone();
    }
    if (merged.artists.is_empty() || merged.artists_unverified == Some(true))
        && !full.artists.is_empty()
    {
        merged.artists = full.artists.clone();
        merged.artist = if full.artist.is_empty() {
            full.artists.join(", ")
        } else {
            full.artist.clone()
        };
        if full.artists_unverified != Some(true) {
            merged.artists_unverified = None;
        }
    }
    if !full.artist.is_empty() {
        merged.artist = full.artist.clone();
    }
    if merged.track_number.is_none()
        && let Some(number) = full.track_number
        && number > 0
    {
        merged.track_number = Some(number);
    }
    if merged.album_track_total.is_none()
        && let Some(total) = full.album_track_total
        && total > 0
    {
        merged.album_track_total = Some(total);
    }
    if merged
        .album_artist
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
        && let Some(album_artist) = &full.album_artist
        && !album_artist.is_empty()
    {
        merged.album_artist = Some(album_artist.clone());
        if full.compilation == Some(true) {
            merged.compilation = Some(true);
        }
    }
    merged
}

/// The tracks of a playlist embed's `trackList`.
fn parse_playlist_tracks(entity: &Value) -> Vec<Song> {
    let fallback_cover = cover_url(entity);
    let Some(Value::Array(track_items)) = entity.get("trackList") else {
        return Vec::new();
    };
    let mut songs = Vec::new();
    for item in track_items {
        let Some(track) = embed_row_track(item) else {
            continue;
        };
        let track_id = track
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| id_from_uri(&str_of(track.get("uri"))));
        if track_id.is_empty() {
            continue;
        }
        let mut song = track_dict(&track, &track_id, "", &fallback_cover, "");
        song.preview_url = Some(track_preview_url(&track));
        songs.push(song);
    }
    songs
}

/// Attach the embed's own 30 s preview clips to GraphQL-derived songs.
fn with_embed_previews(songs: &mut [Song], entity: &Value) {
    let previews: HashMap<String, String> = parse_playlist_tracks(entity)
        .into_iter()
        .filter_map(|song| song.preview_url.map(|preview| (song.song_id, preview)))
        .filter(|(_, preview)| !preview.is_empty())
        .collect();
    for song in songs.iter_mut() {
        if song.preview_url.as_deref().unwrap_or("").is_empty() {
            song.preview_url = Some(previews.get(&song.song_id).cloned().unwrap_or_default());
        }
    }
}

/// The 30 s preview clip of an embed row, or `""`.
fn track_preview_url(row: &Value) -> String {
    let url = row
        .get("audioPreview")
        .filter(|preview| preview.is_object())
        .and_then(|preview| preview.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match split_url(url) {
        Some((scheme, host, _)) if scheme == "https" && host == PREVIEW_HOST => url.to_string(),
        _ => String::new(),
    }
}

/// `(scheme, host, path)` of a URL, for the preview-host check.
fn split_url(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    Some((scheme.to_lowercase(), host.to_lowercase(), path.to_string()))
}

/// The id at the tail of a `spotify:<kind>:<id>` uri (or the uri itself).
fn id_from_uri(uri: &str) -> String {
    if uri.is_empty() {
        return String::new();
    }
    uri.split(':').next_back().unwrap_or("").to_string()
}

/// The anonymous access token baked into the NEXT_DATA server state.
fn token_from_embed_payload(payload: &Value) -> Option<String> {
    payload
        .get("props")
        .and_then(|props| props.get("pageProps"))
        .and_then(|props| props.get("state"))
        .and_then(|state| state.get("settings"))
        .and_then(|settings| settings.get("session"))
        .and_then(|session| session.get("accessToken"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The instant a payload's anonymous token expires.
fn token_expiry_instant(payload: &Value) -> Instant {
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0);
    let expires_epoch = payload
        .get("props")
        .and_then(|props| props.get("pageProps"))
        .and_then(|props| props.get("state"))
        .and_then(|state| state.get("settings"))
        .and_then(|settings| settings.get("session"))
        .and_then(|session| session.get("accessTokenExpirationTimestampMs"))
        .and_then(|value| to_int(Some(value)))
        .map(|ms| ms as f64 / 1000.0 - 60.0);
    let ttl = expires_epoch
        .map(|expires| expires - now_epoch)
        .filter(|ttl| *ttl > 0.0)
        .unwrap_or(TOKEN_FALLBACK_TTL);
    Instant::now() + Duration::from_secs_f64(ttl)
}

/// `(items, totalCount)` of a GraphQL playlist page.
fn graphql_page_items(pv2: &Value) -> (Vec<Value>, i64) {
    let content = pv2.get("content");
    let items = content
        .and_then(|content| content.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total = content
        .and_then(|content| content.get("totalCount"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    (items, total)
}

/// Songs from `fetchPlaylist` items.
pub fn songs_from_graphql_items(items: &Value) -> Vec<Song> {
    let Value::Array(items) = items else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(track_dict_from_graphql_item)
        .collect()
}

/// One song from a `fetchPlaylist` item, or `None`.
fn track_dict_from_graphql_item(item: &Value) -> Option<Song> {
    let iv2 = item.get("itemV2")?;
    if iv2.get("__typename").and_then(Value::as_str) != Some("TrackResponseWrapper") {
        return None;
    }
    let track = iv2.get("data")?;
    if !track.is_object() {
        return None;
    }
    let track_id = id_from_uri(&str_of(track.get("uri")));
    if track_id.is_empty() {
        return None;
    }
    let artists: Vec<String> = track
        .get("artists")
        .and_then(|artists| artists.get("items"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("profile")
                        .and_then(|profile| profile.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    let album = track.get("albumOfTrack");
    let album_name = album
        .map(|album| str_of(album.get("name")))
        .unwrap_or_default();
    let cover_url = largest_image(
        album
            .and_then(|album| album.get("coverArt"))
            .and_then(|cover| cover.get("sources")),
    );
    let duration_ms = track
        .get("trackDuration")
        .and_then(|duration| duration.get("totalMilliseconds"))
        .map(|value| int_or_zero(Some(value)))
        .unwrap_or(0);
    let label = track
        .get("contentRating")
        .and_then(|rating| rating.get("label"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut gql_release = String::new();
    if let Some(album) = album {
        for key in ["date", "releaseDate"] {
            gql_release = release_date_raw_from_field(album.get(key));
            if !gql_release.is_empty() {
                break;
            }
        }
    }
    let mut song = Song {
        song_id: track_id.clone(),
        name: str_of(track.get("name")),
        artists: artists.clone(),
        artist: artists.join(", "),
        album_name,
        cover_url,
        duration: if duration_ms != 0 {
            duration_ms / 1000
        } else {
            0
        },
        url: format!("https://open.spotify.com/track/{track_id}"),
        explicit: label.to_uppercase() == "EXPLICIT",
        release_date: gql_release.clone(),
        year: year_from_release_date(&gql_release),
        source: "spotify".to_string(),
        ..Default::default()
    };
    if let Some(album) = album {
        song.set_album_artist_fields(&graphql_album_artist(Some(album)));
    }
    Some(song)
}

/// The album-owner fields from a GraphQL `albumOfTrack`.
fn graphql_album_artist(album: Option<&Value>) -> AlbumArtistFields {
    let Some(album) = album.filter(|album| album.is_object()) else {
        return AlbumArtistFields::default();
    };
    if let Some(Value::Array(items)) = album
        .get("artists")
        .and_then(|artists| artists.get("items"))
    {
        for item in items {
            let name = item
                .get("profile")
                .and_then(|profile| profile.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !name.is_empty() {
                let artist_id = id_from_uri(&str_of(item.get("uri")));
                return album_artist_fields(name, &artist_id);
            }
        }
    }
    AlbumArtistFields::default()
}

/// A Spotify artist search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRef {
    pub id: String,
    pub name: String,
    pub image_url: String,
}

/// A Spotify album search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRef {
    pub id: String,
    pub name: String,
    pub artists: Vec<String>,
    pub year: String,
    pub cover_url: String,
    pub kind: String,
}

/// A Spotify playlist search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRef {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub cover_url: String,
}

/// Spotify search results bucketed by entity type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub artists: Vec<ArtistRef>,
    pub albums: Vec<AlbumRef>,
    pub playlists: Vec<PlaylistRef>,
}

/// The first search artist whose name matches `wanted` (a [`file_name_key`]),
/// or `None`. An exact-match-only rule: a near match (a tribute band) is never
/// returned, so a wrong artist's profile can't be attached to the request.
fn pick_artist_by_name(artists: Vec<ArtistRef>, wanted: &str) -> Option<ArtistRef> {
    artists
        .into_iter()
        .find(|artist| file_name_key(&artist.name) == wanted)
}

/// Sort search-suggestion items into artists/albums/playlists, in order.
pub fn search_results(items: &[Value]) -> SearchResults {
    let mut out = SearchResults::default();
    for entry in items {
        let Some(item) = entry.get("item").filter(|item| item.is_object()) else {
            continue;
        };
        let Some(data) = item.get("data").filter(|data| data.is_object()) else {
            continue;
        };
        let kind = item.get("__typename").and_then(Value::as_str);
        let item_id = id_from_uri(&str_of(data.get("uri")));
        match kind {
            Some("ArtistResponseWrapper") => {
                let name = data
                    .get("profile")
                    .and_then(|profile| profile.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let sources = data
                    .get("visuals")
                    .and_then(|visuals| visuals.get("avatarImage"))
                    .and_then(|avatar| avatar.get("sources"));
                if !item_id.is_empty() && !name.is_empty() {
                    out.artists.push(ArtistRef {
                        id: item_id,
                        name,
                        image_url: largest_image(sources),
                    });
                }
            }
            Some("AlbumResponseWrapper") => {
                let name = str_of(data.get("name")).trim().to_string();
                let artists: Vec<String> = data
                    .get("artists")
                    .and_then(|artists| artists.get("items"))
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                item.get("profile")
                                    .and_then(|profile| profile.get("name"))
                                    .and_then(Value::as_str)
                                    .map(|name| name.trim().to_string())
                                    .filter(|name| !name.is_empty())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let year = data
                    .get("date")
                    .and_then(|date| date.get("year"))
                    .and_then(Value::as_i64);
                if !item_id.is_empty() && !name.is_empty() {
                    out.albums.push(AlbumRef {
                        id: item_id,
                        name,
                        artists,
                        year: year.map(|year| year.to_string()).unwrap_or_default(),
                        cover_url: largest_image(
                            data.get("coverArt").and_then(|cover| cover.get("sources")),
                        ),
                        kind: str_of(data.get("type")),
                    });
                }
            }
            Some("PlaylistResponseWrapper") => {
                let name = str_of(data.get("name")).trim().to_string();
                let owner = data
                    .get("ownerV2")
                    .and_then(|owner| owner.get("data"))
                    .and_then(|data| data.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let cover = data
                    .get("images")
                    .and_then(|images| images.get("items"))
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
                    .and_then(|first| first.get("sources"))
                    .map(|sources| largest_image(Some(sources)))
                    .unwrap_or_default();
                if !item_id.is_empty() && !name.is_empty() {
                    out.playlists.push(PlaylistRef {
                        id: item_id,
                        name,
                        owner,
                        cover_url: cover,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// Record the cover a playlist's embed page showed.
fn note_playlist_cover(playlist_id: &str, entity: &Value) {
    static SEEN: LazyLock<Mutex<HashMap<String, (Instant, String)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let url = cover_url(entity);
    if !url.is_empty()
        && let Ok(mut guard) = SEEN.lock()
    {
        guard.insert(playlist_id.to_string(), (Instant::now(), url));
    }
}

/// The cover a playlist's embed page showed in the last few minutes, else `""`.
pub fn seen_playlist_cover(playlist_id: &str) -> String {
    static SEEN: LazyLock<Mutex<HashMap<String, (Instant, String)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let hit = SEEN
        .lock()
        .ok()
        .and_then(|mut guard| guard.remove(playlist_id));
    match hit {
        Some((when, url)) if when.elapsed().as_secs_f64() <= SEEN_COVER_SECONDS => url,
        _ => String::new(),
    }
}

// --- small value helpers ---

/// `str(value or '')` for a JSON string field.
fn str_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// The first non-empty string among `keys`.
fn first_string(entity: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(text)) = entity.get(*key)
            && !text.is_empty()
        {
            return text.clone();
        }
    }
    String::new()
}

/// Whether a JSON value is Python-truthy among the flags used here.
fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// `int(value or 0)`-style coercion to `i64` (0 when unusable).
fn int_or_zero(value: Option<&Value>) -> i64 {
    to_int(value).unwrap_or(0)
}

/// A JSON number/`digit` string as `i64`.
fn to_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Bool(flag) => Some(if *flag { 1 } else { 0 }),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Whether `value` is an all-alphanumeric id.
fn is_simple_id(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_alphanumeric())
}

/// Whether `value` is exactly 22 base62 characters (a Spotify id).
fn is_22_id(value: &str) -> bool {
    value.len() == 22 && value.chars().all(|ch| ch.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_spotify_urls_and_uris() {
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/track/abc123"),
            Some(("track".to_string(), "abc123".to_string()))
        );
        assert_eq!(
            parse_spotify_url("open.spotify.com/intl-de/album/XYZ"),
            Some(("album".to_string(), "XYZ".to_string()))
        );
        assert_eq!(
            parse_spotify_url("spotify:playlist:37i9dQZF1DXcBWIGoYBM5M"),
            Some(("playlist".to_string(), "37i9dQZF1DXcBWIGoYBM5M".to_string()))
        );
        assert_eq!(parse_spotify_url("https://example.com/track/x"), None);
        assert_eq!(parse_spotify_url(""), None);
    }

    // ---- `tests/test_spotify_url.py` (mirror) ----

    /// Mirrors `tests/test_spotify_url.py`: the pure parser's every case —
    /// valid URLs, the localized `/intl-xx/` segment, no scheme, `http`, the
    /// `spotify:` URI form, the malformed URI, and what is not a Spotify link.
    #[test]
    fn parse_spotify_url_covers_the_python_suite() {
        let pair = |kind: &str, id: &str| Some((kind.to_string(), id.to_string()));
        // ── valid URLs (track, album, playlist) ──
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"),
            pair("track", "4cOdK2wGLETKBW3PvgPWqT")
        );
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3"),
            pair("album", "1DFixLWuPkv3KT3TnV35m3")
        );
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M"),
            pair("playlist", "37i9dQZF1DXcBWIGoYBM5M")
        );
        // ── localized `/intl-xx/` segment ──
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/intl-pt/track/4cOdK2wGLETKBW3PvgPWqT"),
            pair("track", "4cOdK2wGLETKBW3PvgPWqT")
        );
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/intl-es/album/1DFixLWuPkv3KT3TnV35m3"),
            pair("album", "1DFixLWuPkv3KT3TnV35m3")
        );
        // ── no scheme, and an `http` scheme ──
        assert_eq!(
            parse_spotify_url("open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"),
            pair("track", "4cOdK2wGLETKBW3PvgPWqT")
        );
        assert_eq!(
            parse_spotify_url("http://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"),
            pair("track", "4cOdK2wGLETKBW3PvgPWqT")
        );
        // ── the `spotify:` URI form ──
        assert_eq!(
            parse_spotify_url("spotify:track:4cOdK2wGLETKBW3PvgPWqT"),
            pair("track", "4cOdK2wGLETKBW3PvgPWqT")
        );
        assert_eq!(
            parse_spotify_url("spotify:playlist:37i9dQZF1DXcBWIGoYBM5M"),
            pair("playlist", "37i9dQZF1DXcBWIGoYBM5M")
        );
        assert_eq!(
            parse_spotify_url("spotify:album:1DFixLWuPkv3KT3TnV35m3"),
            pair("album", "1DFixLWuPkv3KT3TnV35m3")
        );
        assert_eq!(parse_spotify_url("spotify:onlyone"), None);
        // ── nothing to parse, a non-Spotify link, random text ──
        assert_eq!(parse_spotify_url(""), None);
        assert_eq!(
            parse_spotify_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(parse_spotify_url("not a url at all"), None);
        // ── every parse is a `(type, id)` pair with an alphanumeric id ──
        for url in [
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            "https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3",
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
        ] {
            let (kind, id) = parse_spotify_url(url).expect(url);
            assert!(!kind.is_empty(), "{url}");
            assert!(id.chars().all(|c| c.is_ascii_alphanumeric()), "{url}");
        }
    }

    // ---- `tests/test_spotify_embed.py` (mirror) ----

    /// The alias names `tests/test_spotify_embed.py` reuses for its fixtures.
    const AL1: &str = "AliasNorth";
    const AL2: &str = "AliasSouth";
    const AL3: &str = "AliasEast";
    const AL4: &str = "AliasWest";
    const AL5: &str = "AliasSolo";
    const AL6: &str = "AliasGuest";

    #[test]
    fn embed_row_track_merges_wrapper_subtitle_onto_nested_track() {
        // Mirrors `test_embed_row_track_merges_wrapper_subtitle_onto_nested_
        // track`: a row nested under `track` copies the wrapper's sibling
        // `subtitle` onto the inner track.
        let subtitle = format!("{AL1},\u{a0}{AL2}");
        let item = json!({
            "track": {
                "uri": "spotify:track:abc123",
                "id": "abc123",
                "title": "Test track title",
            },
            "subtitle": subtitle.clone(),
        });
        let merged = embed_row_track(&item).unwrap();
        assert_eq!(merged["subtitle"], json!(subtitle));
        assert_eq!(merged["id"], "abc123");
    }

    #[test]
    fn embed_row_track_does_not_override_inner_subtitle() {
        // Mirrors `test_embed_row_track_does_not_override_inner_subtitle`: an
        // inner `subtitle` always wins over the wrapper's.
        let item = json!({
            "track": { "id": "x", "uri": "spotify:track:x", "subtitle": "InnerSubtitle" },
            "subtitle": "WrapperSubtitle",
        });
        let merged = embed_row_track(&item).unwrap();
        assert_eq!(merged["subtitle"], "InnerSubtitle");
    }

    #[test]
    fn embed_row_track_flat_row_returns_the_row() {
        // Mirrors `test_embed_row_track_flat_row_returns_same_dict`: a flat row
        // (no nested `track`) comes back as itself.
        let subtitle = format!("{AL1}, {AL2}");
        let flat = json!({
            "id": "z",
            "uri": "spotify:track:z",
            "subtitle": subtitle.clone(),
        });
        let merged = embed_row_track(&flat).unwrap();
        assert_eq!(merged["id"], "z");
        assert_eq!(merged["subtitle"], json!(subtitle));
    }

    #[test]
    fn artists_from_subtitle_splits_the_way_python_does() {
        // Mirrors `test_artists_from_subtitle_splits`: only a comma + NO-BREAK
        // space or a full-width comma separate artists, so `Earth, Wind & Fire`
        // with a plain comma stays one; a plain-comma artist followed by a
        // comma+nbsp guest still splits at the nbsp.
        let plain = "AliasCoast, Hill & Vale";
        assert_eq!(
            artists_from_subtitle(Some(&json!(plain))),
            vec![plain.to_string()]
        );
        assert_eq!(
            artists_from_subtitle(Some(&json!(format!("{AL1},\u{a0}{AL2}")))),
            vec![AL1.to_string(), AL2.to_string()]
        );
        assert_eq!(
            artists_from_subtitle(Some(&json!(format!("{plain},\u{a0}{AL6}")))),
            vec![plain.to_string(), AL6.to_string()]
        );
        assert_eq!(
            artists_from_subtitle(Some(&json!(format!("{AL3}\u{ff0c}{AL4}")))),
            vec![AL3.to_string(), AL4.to_string()]
        );
    }

    #[test]
    fn artist_names_prefers_structured_artists() {
        // Mirrors `test_artist_names_prefers_structured_artists`: a structured
        // `artists` list wins over `subtitle`.
        let entity = json!({
            "artists": [ { "name": AL1 }, { "name": AL2 } ],
            "subtitle": "SubtitleIgnored",
        });
        assert_eq!(
            artist_names(&entity),
            vec![AL1.to_string(), AL2.to_string()]
        );
    }

    #[test]
    fn artist_names_string_entries_in_artists_list() {
        // Mirrors `test_artist_names_string_entries_in_artists_list`: string
        // entries are trimmed.
        let entity = json!({ "artists": [format!("  {AL5}  "), AL6.to_string()] });
        assert_eq!(
            artist_names(&entity),
            vec![AL5.to_string(), AL6.to_string()]
        );
    }

    #[test]
    fn artist_names_falls_back_to_subtitle() {
        // Mirrors `test_artist_names_falls_back_to_subtitle`: no `artists` list
        // reads the joined `subtitle`.
        let entity = json!({
            "uri": "spotify:track:t",
            "title": "T",
            "subtitle": format!("{AL3},\u{a0}{AL4}"),
        });
        assert_eq!(
            artist_names(&entity),
            vec![AL3.to_string(), AL4.to_string()]
        );
    }

    #[test]
    fn track_dict_parses_an_iso_release_date() {
        // Mirrors `test_track_dict_parses_iso_release_date`: the per-track
        // embed's `releaseDate.isoString` becomes `release_date` and `year`.
        let track = embed_row_track(&json!({
            "track": {
                "id": "tid",
                "uri": "spotify:track:tid",
                "title": "TestSong",
                "releaseDate": { "isoString": "2024-06-15T00:00:00.000Z" },
            },
            "subtitle": format!("{AL1}, {AL2}"),
        }))
        .unwrap();
        let song = track_dict(&track, "tid", "TestAlbum", "", "");
        assert_eq!(song.release_date, "2024-06-15");
        assert_eq!(song.year, "2024");
    }

    #[test]
    fn track_dict_reads_a_year_only_release_date() {
        // Mirrors `test_track_dict_year_only_release_date_object`: a
        // YEAR-precision row with no `isoString` stamps the year.
        let entity = json!({
            "id": "tid",
            "uri": "spotify:track:tid",
            "title": "TestSong",
            "releaseDate": { "year": 1994, "precision": "YEAR" },
            "artists": [ { "name": AL1 } ],
        });
        let song = track_dict(&entity, "tid", "TestAlbum", "", "");
        assert_eq!(song.release_date, "1994");
        assert_eq!(song.year, "1994");
    }

    #[test]
    fn track_dict_reads_track_number_from_the_embed() {
        // Mirrors `test_track_dict_reads_track_number_from_embed`.
        let entity = json!({
            "id": "tid",
            "uri": "spotify:track:tid",
            "title": "TestSong",
            "trackNumber": 4,
            "album": { "name": "TestAlbum", "trackCount": 12 },
            "artists": [ { "name": AL1 } ],
        });
        let song = track_dict(&entity, "tid", "", "", "");
        assert_eq!(song.track_number, Some(4));
        assert_eq!(song.album_track_total, Some(12));
    }

    #[test]
    fn track_dict_uses_the_subtitle_when_artists_are_empty() {
        // Mirrors `test_track_dict_uses_subtitle_when_artists_empty`.
        let track = embed_row_track(&json!({
            "track": { "id": "tid", "uri": "spotify:track:tid", "title": "TestSong" },
            "subtitle": format!("{AL1},\u{a0}{AL2}"),
        }))
        .unwrap();
        let song = track_dict(&track, "tid", "TestAlbum", "", "");
        assert_eq!(song.artists, vec![AL1.to_string(), AL2.to_string()]);
        assert_eq!(song.artist, format!("{AL1}, {AL2}"));
        assert_eq!(song.album_name, "TestAlbum");
        assert_eq!(song.name, "TestSong");
    }

    #[test]
    fn normalize_month_precision_middle_string() {
        // Mirrors `test_normalize_month_precision_middle_string`.
        assert_eq!(normalize_release_date_text(Some("2024-06")), "2024-06-01");
    }

    #[test]
    fn largest_image_sorts_by_max_width() {
        // Mirrors `test_largest_image_sorts_by_max_width`: artist
        // `visualIdentity.image` entries carry `maxWidth`.
        let sources = json!([
            { "url": "https://example.com/small.jpg", "maxWidth": 160 },
            { "url": "https://example.com/large.jpg", "maxWidth": 640 },
            { "url": "https://example.com/medium.jpg", "maxWidth": 320 },
        ]);
        assert_eq!(
            largest_image(Some(&sources)),
            "https://example.com/large.jpg"
        );
    }

    #[test]
    fn largest_image_sorts_by_width_when_present() {
        // Mirrors `test_largest_image_sorts_by_width_when_present`.
        let sources = json!([
            { "url": "https://example.com/small.jpg", "width": 300 },
            { "url": "https://example.com/large.jpg", "width": 1200 },
        ]);
        assert_eq!(
            largest_image(Some(&sources)),
            "https://example.com/large.jpg"
        );
    }

    #[test]
    fn track_dict_flags_a_plain_comma_subtitle_for_checking() {
        // Mirrors `test_track_dict_flags_a_plain_comma_subtitle_for_checking`:
        // a plain-comma subtitle is one artist, flagged for a later re-read.
        let entity = json!({
            "id": "tid",
            "title": "T",
            "subtitle": "AliasCoast, Hill & Vale",
        });
        let song = track_dict(&entity, "tid", "", "", "");
        assert_eq!(song.artists, vec!["AliasCoast, Hill & Vale".to_string()]);
        assert_eq!(song.artists_unverified, Some(true));
    }

    #[test]
    fn track_dict_trusts_a_no_break_space_subtitle() {
        // Mirrors `test_track_dict_trusts_a_no_break_space_subtitle`.
        let entity = json!({
            "id": "tid",
            "title": "T",
            "subtitle": format!("{AL1},\u{a0}{AL2}"),
        });
        let song = track_dict(&entity, "tid", "", "", "");
        assert_eq!(song.artists, vec![AL1.to_string(), AL2.to_string()]);
        assert_eq!(song.artists_unverified, None);
    }

    #[test]
    fn track_dict_trusts_structured_artists() {
        // Mirrors `test_track_dict_trusts_structured_artists`.
        let entity = json!({
            "id": "tid",
            "title": "T",
            "artists": [ { "name": "AliasCoast, Hill & Vale" } ],
            "subtitle": "AliasCoast, Hill & Vale",
        });
        let song = track_dict(&entity, "tid", "", "", "");
        assert_eq!(song.artists_unverified, None);
    }

    /// The `_graphql_item` fixture of `test_spotify_embed.py`.
    fn graphql_track_item(album_artist: &str, album_artist_uri: &str) -> Value {
        json!({
            "itemV2": {
                "__typename": "TrackResponseWrapper",
                "data": {
                    "uri": format!("spotify:track:{}", "e".repeat(22)),
                    "name": "T",
                    "artists": { "items": [ { "profile": { "name": AL1 } } ] },
                    "albumOfTrack": {
                        "name": "TestAlbum",
                        "artists": {
                            "items": [ {
                                "profile": { "name": album_artist },
                                "uri": album_artist_uri,
                            } ],
                        },
                    },
                },
            },
        })
    }

    #[test]
    fn graphql_playlist_rows_carry_the_album_artist() {
        // Mirrors `test_graphql_playlist_rows_carry_the_album_artist`: an
        // ordinary album artist passes through; Spotify's own "Various
        // Artists" id (whatever the localized name) becomes "Various Artists"
        // plus the compilation flag.
        let solo =
            track_dict_from_graphql_item(&graphql_track_item(AL5, "spotify:artist:abc")).unwrap();
        assert_eq!(solo.album_artist.as_deref(), Some(AL5));
        assert_eq!(solo.compilation, None);

        for name in ["Various Artists", "Localized Placeholder"] {
            let row = track_dict_from_graphql_item(&graphql_track_item(
                name,
                "spotify:artist:0LyfQWJT6nXafLPZqxe9Of",
            ))
            .unwrap();
            assert_eq!(
                row.album_artist.as_deref(),
                Some("Various Artists"),
                "{name}"
            );
            assert_eq!(row.compilation, Some(true), "{name}");
        }
    }

    // ---- `tests/test_spotify_cover_size.py` (mirror) ----

    /// The image id and hosts of `test_spotify_cover_size.py`.
    const COVER_IMAGE_ID: &str = "322b8ded39dc108536090089";
    const COVER_HOSTS: [&str; 3] = [
        "https://i.scdn.co/image/",
        "https://image-cdn-fa.spotifycdn.com/image/",
        "https://image-cdn-ak.spotifycdn.com/image/",
    ];
    const COVER_SMALL_PREFIXES: [&str; 2] = ["ab67616d00001e02", "ab67616d00004851"];

    /// Mirrors `test_small_cover_on_any_spotify_host_is_pointed_at_640`: a small
    /// cover on either host, under either small prefix, becomes the 640 px one.
    #[test]
    fn small_cover_on_any_spotify_host_is_pointed_at_640() {
        for host in COVER_HOSTS {
            for prefix in COVER_SMALL_PREFIXES {
                let small = format!("{host}{prefix}{COVER_IMAGE_ID}");
                let largest = format!("{host}ab67616d0000b273{COVER_IMAGE_ID}");
                assert_eq!(largest_cover_url(&small), largest, "{small}");
            }
        }
    }

    /// Mirrors `test_other_images_are_left_alone`: an already-640 cover, an
    /// artist photo, a non-Spotify host and an empty string are untouched.
    #[test]
    fn other_images_are_left_alone() {
        for url in [
            format!("https://i.scdn.co/image/ab67616d0000b273{COVER_IMAGE_ID}"),
            "https://image-cdn-fa.spotifycdn.com/image/ab6761610000e5eb1234".to_string(),
            "https://example.com/image/ab67616d00001e02abc".to_string(),
            "https://yt3.googleusercontent.com/x=w1000-h1000-l90-rj".to_string(),
            String::new(),
        ] {
            assert_eq!(largest_cover_url(&url), url, "{url}");
        }
    }

    /// Mirrors `test_embed_listing_only_small_covers_still_gives_640`: an embed
    /// that lists only the 300 px and 64 px variants still yields 640.
    #[test]
    fn embed_listing_only_small_covers_still_gives_640() {
        let entity = json!({
            "visualIdentity": {
                "image": [
                    {
                        "url": format!("{}ab67616d00001e02{COVER_IMAGE_ID}", COVER_HOSTS[1]),
                        "maxWidth": 300,
                    },
                    {
                        "url": format!("{}ab67616d00004851{COVER_IMAGE_ID}", COVER_HOSTS[1]),
                        "maxWidth": 64,
                    },
                ],
            },
        });
        assert_eq!(
            cover_url(&entity),
            format!("{}ab67616d0000b273{COVER_IMAGE_ID}", COVER_HOSTS[1])
        );
    }

    #[test]
    fn cover_urls_upgrade_small_prefixes() {
        let small = "https://i.scdn.co/image/ab67616d00001e02deadbeef";
        assert_eq!(
            largest_cover_url(small),
            "https://i.scdn.co/image/ab67616d0000b273deadbeef"
        );
        assert_eq!(
            largest_cover_url("https://example.com/image/x"),
            "https://example.com/image/x"
        );
    }

    #[test]
    fn largest_image_picks_by_width_then_maxwidth() {
        let sources = json!([
            { "url": "https://i.scdn.co/image/ab67616d00001e02a", "width": 300 },
            { "url": "https://i.scdn.co/image/ab67616d00001e02b", "width": 640 },
        ]);
        assert_eq!(
            largest_image(Some(&sources)),
            "https://i.scdn.co/image/ab67616d0000b273b"
        );
        let artist =
            json!([{ "url": "https://i.scdn.co/image/ab67616d00001e02c", "maxWidth": 500 }]);
        assert_eq!(
            largest_image(Some(&artist)),
            "https://i.scdn.co/image/ab67616d0000b273c"
        );
        assert_eq!(largest_image(None), "");
    }

    #[test]
    fn entity_from_reads_nested_candidates() {
        let payload = json!({
            "props": { "pageProps": { "state": { "data": { "entity": { "name": "A" } } } } }
        });
        assert_eq!(entity_from(&payload).unwrap()["name"], "A");
        let direct = json!({ "props": { "pageProps": { "entity": { "name": "B" } } } });
        assert_eq!(entity_from(&direct).unwrap()["name"], "B");
        assert!(entity_from(&json!({})).is_err());
    }

    #[test]
    fn normalized_release_dates() {
        assert_eq!(
            normalize_release_date_text(Some("2024-06-13T00:00:00Z")),
            "2024-06-13"
        );
        assert_eq!(normalize_release_date_text(Some("2024-06")), "2024-06-01");
        assert_eq!(normalize_release_date_text(Some("2024")), "2024");
        assert_eq!(normalize_release_date_text(Some("")), "");
    }

    #[test]
    fn release_dates_from_fields() {
        let iso = json!({ "isoString": "2011-10-24T00:00:00Z" });
        assert_eq!(release_date_raw_from_field(Some(&iso)), "2011-10-24");
        let parts = json!({ "year": 1997, "month": 5, "day": 21, "precision": "day" });
        assert_eq!(release_date_raw_from_field(Some(&parts)), "1997-05-21");
        let year_only = json!({ "year": 2000, "precision": "year" });
        assert_eq!(release_date_raw_from_field(Some(&year_only)), "2000");
        let month_only = json!({ "year": 2000, "month": 3, "precision": "month" });
        assert_eq!(release_date_raw_from_field(Some(&month_only)), "2000-03-01");
    }

    #[test]
    fn subtitles_split_on_special_separators() {
        assert_eq!(
            artists_from_subtitle(Some(&json!("Earth, Wind & Fire,\u{a0}The Emotions"))),
            vec!["Earth, Wind & Fire".to_string(), "The Emotions".to_string()]
        );
        assert_eq!(
            artists_from_subtitle(Some(&json!("AC/DC"))),
            vec!["AC/DC".to_string()]
        );
        assert!(ambiguous_subtitle(Some(&json!(
            "Earth, Wind & Fire,\u{a0}The Emotions"
        ))));
        assert!(!ambiguous_subtitle(Some(&json!("AC/DC"))));
    }

    #[test]
    fn track_dict_reads_a_track_embed() {
        let entity = json!({
            "name": "Yellow",
            "artists": [ { "name": "Coldplay", "uri": "spotify:artist:xyz" } ],
            "duration": 266000,
            "isExplicit": false,
            "trackNumber": 5,
            "album": { "name": "Parachutes", "trackCount": 10 },
            "releaseDate": { "isoString": "2000-07-10T00:00:00Z" },
        });
        let song = track_dict(&entity, "trackid", "", "", "");
        assert_eq!(song.name, "Yellow");
        assert_eq!(song.artist, "Coldplay");
        assert_eq!(song.duration, 266);
        assert_eq!(song.year, "2000");
        assert_eq!(song.track_number, Some(5));
        assert_eq!(song.album_track_total, Some(10));
        assert_eq!(song.source, "spotify");
    }

    #[test]
    fn embed_row_track_copies_wrapper_subtitle() {
        let wrapper = json!({
            "track": { "id": "t1", "name": "Song" },
            "subtitle": "Coldplay",
        });
        let track = embed_row_track(&wrapper).unwrap();
        assert_eq!(track["subtitle"], "Coldplay");
        let flat = json!({ "id": "t2", "name": "Flat" });
        assert_eq!(embed_row_track(&flat).unwrap()["id"], "t2");
    }

    #[test]
    fn preview_urls_must_be_on_the_preview_host() {
        assert_eq!(
            track_preview_url(&json!({
                "audioPreview": { "url": "https://p.scdn.co/mp3-preview/abc" }
            })),
            "https://p.scdn.co/mp3-preview/abc"
        );
        assert_eq!(
            track_preview_url(&json!({ "audioPreview": { "url": "https://evil.example/x" } })),
            ""
        );
        assert_eq!(track_preview_url(&json!({})), "");
    }

    #[test]
    fn graphql_track_items_map_to_songs() {
        let items = json!([{
            "itemV2": {
                "__typename": "TrackResponseWrapper",
                "data": {
                    "uri": "spotify:track:abc",
                    "name": "Yellow",
                    "trackDuration": { "totalMilliseconds": 266000 },
                    "contentRating": { "label": "EXPLICIT" },
                    "artists": { "items": [ { "profile": { "name": "Coldplay" }, "uri": "spotify:artist:c" } ] },
                    "albumOfTrack": {
                        "name": "Parachutes",
                        "date": { "year": 2000, "month": 7, "day": 10, "precision": "day" },
                        "artists": { "items": [ { "profile": { "name": "Coldplay" }, "uri": "spotify:artist:c" } ] },
                    },
                },
            },
        }]);
        let songs = songs_from_graphql_items(&items);
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].song_id, "abc");
        assert_eq!(songs[0].album_name, "Parachutes");
        assert_eq!(songs[0].year, "2000");
        assert!(songs[0].explicit);
        assert_eq!(songs[0].album_artist.as_deref(), Some("Coldplay"));
    }

    #[test]
    fn search_results_bucket_by_typename() {
        let items = json!([
            { "item": { "__typename": "ArtistResponseWrapper", "data": { "uri": "spotify:artist:a1", "profile": { "name": "Coldplay" } } } },
            { "item": { "__typename": "AlbumResponseWrapper", "data": { "uri": "spotify:album:b1", "name": "Parachutes", "date": { "year": 2000 } } } },
            { "item": { "__typename": "PlaylistResponseWrapper", "data": { "uri": "spotify:playlist:p1", "name": "Hits", "ownerV2": { "data": { "name": "Spotify" } } } } },
        ]);
        let results = search_results(items.as_array().unwrap());
        assert_eq!(results.artists.len(), 1);
        assert_eq!(results.artists[0].id, "a1");
        assert_eq!(results.albums[0].year, "2000");
        assert_eq!(results.playlists[0].owner, "Spotify");
    }

    // ---- `tests/test_spotify_artist_search.py` (mirror) ----
    //
    // The suite's network half - the persisted `searchSuggestions` query and
    // its wide result window, the token cache and its expiry, an HTTP failure
    // or a GraphQL error payload reading as `None`, the URL-safe query string
    // - can't be mirrored: `downtify-sources` has no HTTP seam (see
    // `http.rs`), the same class as `test_spotify_embed`'s network half. These
    // cover the pure exact-name-matching rule `pick_artist_by_name` applies
    // and the blank-name guard `search_artist_by_name` checks before a request.

    fn artist(id: &str, name: &str) -> ArtistRef {
        ArtistRef {
            id: id.to_string(),
            name: name.to_string(),
            image_url: String::new(),
        }
    }

    /// Mirrors `test_finds_the_exact_name_match_and_returns_its_id`: the exact
    /// name wins over a near match earlier in the list.
    #[test]
    fn finds_the_exact_name_match_and_returns_its_id() {
        let artists = vec![
            artist("wrong", "Linkin Park Tribute"),
            artist("6XyY86QOPPrYVGvF9ch6wz", "Linkin Park"),
        ];
        let picked = pick_artist_by_name(artists, &file_name_key(" linkin park ")).unwrap();
        assert_eq!(picked.id, "6XyY86QOPPrYVGvF9ch6wz");
        assert_eq!(picked.name, "Linkin Park");
    }

    /// Mirrors `test_never_returns_a_near_match`: a tribute band is never
    /// returned, so a wrong artist's profile can't be attached.
    #[test]
    fn never_returns_a_near_match() {
        let artists = vec![artist("wrong", "Linkin Park Tribute")];
        assert!(pick_artist_by_name(artists, &file_name_key("Linkin Park")).is_none());
    }

    /// Mirrors `test_non_artist_rows_with_the_same_name_are_ignored`: album
    /// and track rows never yield an artist, so with no artist row the lookup
    /// is `None`.
    #[test]
    fn non_artist_rows_with_the_same_name_are_ignored() {
        let items = json!([
            { "item": { "__typename": "AlbumResponseWrapper", "data": { "uri": "spotify:album:a", "name": "Linkin Park" } } },
            { "item": { "__typename": "TrackResponseWrapper", "data": { "uri": "spotify:track:t", "name": "Linkin Park" } } },
        ]);
        let results = search_results(items.as_array().unwrap());
        assert!(results.artists.is_empty());
        assert!(pick_artist_by_name(results.artists, &file_name_key("Linkin Park")).is_none());
    }

    /// Mirrors `test_first_exact_match_wins_for_a_namesake`.
    #[test]
    fn first_exact_match_wins_for_a_namesake() {
        let artists = vec![artist("first", "Nobody"), artist("second", "Nobody")];
        let picked = pick_artist_by_name(artists, &file_name_key("Nobody")).unwrap();
        assert_eq!(picked.id, "first");
    }

    /// Mirrors `test_blank_name_makes_no_request`: a blank name folds to an
    /// empty key, which `search_artist_by_name` checks before any request.
    #[test]
    fn blank_name_makes_no_request() {
        assert!(file_name_key("   ").is_empty());
    }

    /// Mirrors `test_a_name_the_disk_shortened_still_finds_the_artist`: the
    /// disk dropped the `/` from `AC/DC`, and the exact row is still found.
    #[test]
    fn a_name_the_disk_shortened_still_finds_the_artist() {
        let artists = vec![artist("711MCceyCBcFnzjGY4Q7Un", "AC/DC")];
        let picked = pick_artist_by_name(artists, &file_name_key("ACDC")).unwrap();
        assert_eq!(picked.id, "711MCceyCBcFnzjGY4Q7Un");
    }

    /// Mirrors `test_the_spotify_spelling_finds_a_shortened_row`: the other
    /// direction - the Spotify row's `AC/DC` matches the disk's `ACDC`.
    #[test]
    fn the_spotify_spelling_finds_a_shortened_row() {
        let artists = vec![artist("x", "ACDC")];
        let picked = pick_artist_by_name(artists, &file_name_key("AC/DC")).unwrap();
        assert_eq!(picked.id, "x");
    }

    /// Mirrors `test_a_different_artist_is_still_not_matched`.
    #[test]
    fn a_different_artist_is_still_not_matched() {
        let artists = vec![artist("wrong", "AC/DC Tribute")];
        assert!(pick_artist_by_name(artists, &file_name_key("ACDC")).is_none());
    }

    /// Mirrors `test_a_name_with_nothing_left_makes_no_request`: a name of
    /// only stripped characters folds to an empty key (no request).
    #[test]
    fn a_name_with_nothing_left_makes_no_request() {
        for name in ["???", "///", "..."] {
            assert!(file_name_key(name).is_empty(), "{name:?} should fold empty");
        }
    }

    #[test]
    fn uri_tail_and_id_shapes() {
        assert_eq!(id_from_uri("spotify:album:abc"), "abc");
        assert_eq!(id_from_uri("abc"), "abc");
        assert_eq!(id_from_uri(""), "");
        assert!(is_22_id("6XyY86QOPPrYVGvF9ch6wz"));
        assert!(!is_22_id("short"));
        assert!(is_simple_id("abc123"));
        assert!(!is_simple_id("ab-c"));
    }
}
