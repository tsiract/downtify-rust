//! Search, URL resolution and previews (`API-04`).
//!
//! Ports `downtify/web/routes/search.py`:
//!
//! * `GET  /api/songs/search` — songs for a query (`API-04-01`). In
//!   library-only mode the local tags answer; otherwise YouTube Music does,
//!   with the slskd free-text stub offered when it has nothing;
//! * `GET  /api/albums/search` — album summaries (`API-04-02`), gated by the
//!   `search_albums` preference;
//! * `GET  /api/finder/search` — the Finder's Deezer free-text search
//!   (`API-04-03`) as `{songs, albums, artists}`;
//! * `GET  /api/finder/artist` (`API-04-04`) and
//!   `GET  /api/finder/artist/songs` / `/albums` (`API-04-05`/`06`) — a Deezer
//!   artist's page, songs and discography;
//! * `GET  /api/finder/albums/track_counts` (`API-04-07`) and
//!   `GET  /api/finder/album` (`API-04-08`) — album counts and one album;
//! * `GET  /api/song/url` and its alias `GET /api/url` (`API-04-09`/`10`) —
//!   one resolver, returning the plain rows a pasted link points at;
//! * `GET  /api/url/resolve` (`API-04-11`) — the same links, always as
//!   `{kind, name, subtitle, cover_url, year, tracks, albums}`;
//! * `GET  /api/preview` (`API-04-12`) — a 30 s Deezer clip for a song with
//!   none of its own;
//! * `GET  /api/buy` (`API-04-13`) — where to buy a song, album or artist;
//! * `GET  /api/similar/tracks` (`API-04-14`) — tracks like a seed.
//!
//! The router carries the Python router's `library_only_guard`: a request to a
//! remote route answers `409` while that mode is on, except the four the guard
//! lets through ([`crate::library_only::LOCAL_ROUTES`]) — `/api/songs/search`,
//! `/api/albums/search`, `/api/finder/search` and `/api/similar/tracks` — which
//! answer from the library, while `/api/finder/*`, `/api/preview`, `/api/url`,
//! `/api/song/url` are refused.
//!
//! Deferred, and why (`api-contracts/04-search-url-and-preview.md`):
//!
//! * the yt-dlp metadata probes `providers.song_from_video_id` and
//!   `providers.soundcloud_track_from_url` — a YouTube or SoundCloud *track*
//!   link resolves to a bare row (the video id / canonical link standing in for
//!   the title), exactly like `routes/downloads.rs`'s `youtube_row`;
//! * the YouTube Music playlist / artist transports
//!   (`playlist_info_and_tracks_from_id`, `artist_albums_from_channel_id`,
//!   `artist_info_from_channel_id`) and Spotify's `artist_page_from_id` — the
//!   matching `/api/url/resolve` branches answer `503`;
//! * `providers.youtube_similar_tracks` (the YouTube Music radio mix) — the
//!   non-library branch of `/api/similar/tracks` answers `503`;
//! * `_artist_website` (the artist's saved profile) — `/api/buy` passes an
//!   empty website, so the "Official website" link is left out.

use crate::routes::api_path;
use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, State};
use axum::routing::get;
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_library::catalog::Entry;
use downtify_library::library_context::{LibraryContext, listing_for_request};
use downtify_library::library_only;
use downtify_sources::SourceError;
use downtify_sources::artist_profile;
use downtify_sources::buy_links;
use downtify_sources::deezer;
use downtify_sources::http::HttpClient;
use downtify_sources::providers;
use downtify_sources::song::Song;
use downtify_sources::soundcloud::parse_soundcloud_url;
use downtify_sources::spotify::{self, SpotifyClient};
use downtify_sources::urls::{self, YouTubeRef};
use downtify_sources::ytmusic::album_tracks_from_browse_id;
use downtify_sources::ytmusic_search::InnerTubeSearch;

use crate::access::allowed_entry_keys;
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::library_only as policy;
use crate::state::AppState;

/// The default page size Python asks of a browse search
/// (`providers.search_songs(query, limit=20)`).
const SONGS_LIMIT: usize = 20;

/// Why the YouTube Music playlist / artist resolve branches answer `503`.
const YOUTUBE_DETAILS_DEFERRED: &str =
    "YouTube Music playlist and artist links are not resolved yet";
/// Why the Spotify artist resolve branch answers `503`.
const SPOTIFY_ARTIST_DEFERRED: &str = "Spotify artist links are not resolved yet";
/// Why the non-library similar-tracks branch answers `503`.
const SIMILAR_DEFERRED: &str = "Similar-track radio from YouTube Music is not available yet";

/// Search, URL resolution and preview routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/songs/search"), get(songs_search))
        .route(&api_path("/albums/search"), get(albums_search))
        .route(&api_path("/finder/search"), get(finder_search))
        .route(&api_path("/finder/artist"), get(finder_artist))
        .route(&api_path("/finder/artist/songs"), get(finder_artist_songs))
        .route(
            &api_path("/finder/artist/albums"),
            get(finder_artist_albums),
        )
        .route(
            &api_path("/finder/albums/track_counts"),
            get(finder_album_track_counts),
        )
        .route(&api_path("/finder/album"), get(finder_album))
        .route(&api_path("/song/url"), get(song_url))
        .route(&api_path("/url"), get(url_plain))
        .route(&api_path("/url/resolve"), get(url_resolve))
        .route(&api_path("/preview"), get(preview))
        .route(&api_path("/buy"), get(buy))
        .route(&api_path("/similar/tracks"), get(similar_tracks))
}

/// A serialization failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The client's default HTTP client.
fn http() -> HttpClient {
    HttpClient::new()
}

/// The request's library context (just the download root, like every other
/// server route).
fn context(state: &AppState) -> LibraryContext {
    LibraryContext::new(state.paths.download_dir.clone())
}

/// The listing a library-only branch answers from, narrowed to what the caller
/// may see.
async fn local_entries(state: &AppState, principal: &Principal) -> Vec<Entry> {
    let ctx = context(state);
    let allowed = allowed_entry_keys(state, &ctx, principal).await;
    listing_for_request(&ctx, allowed.as_ref()).await
}

/// A provider failure the Finder reports as `502` (Python's
/// `except ValueError: raise HTTPException(502)`).
fn finder_error(error: SourceError) -> ApiError {
    ApiError::BadGateway(error.to_string())
}

/// A provider failure `_resolve_url` reports as `404` when it is the provider's
/// own "not found"/shape error, `502` otherwise (Python's
/// `except ValueError: 404` / `except Exception: 502`).
fn resolve_error(error: SourceError) -> ApiError {
    let detail = error.to_string();
    match error {
        SourceError::Message(_) | SourceError::NotFound { .. } | SourceError::NotAUrl { .. } => {
            ApiError::NotFound(detail)
        }
        other => ApiError::BadGateway(other.to_string()),
    }
}

/// `Unsupported entity type: {kind}` (`_resolve_url`'s tail).
fn unsupported_entity(kind: &str) -> ApiError {
    ApiError::BadRequest(format!("Unsupported entity type: {kind}"))
}

/// A resolved row as JSON (`500` when it cannot serialize).
fn to_json<T: serde::Serialize>(value: T) -> ApiResult<Value> {
    serde_json::to_value(value).map_err(internal)
}

/// `Some(text)` when `text` is present (the `Query(...)` half of a required
/// parameter, missing means `422`).
fn required_param(value: Option<&str>, field: &str) -> ApiResult<String> {
    value
        .map(str::to_string)
        .ok_or_else(|| ApiError::Unprocessable(format!("{field} is required")))
}

/// `Some(text)` when `text` is present and not empty (`Query(..., min_length=1)`
/// — a missing *or* empty value is `422`).
fn required_text(value: Option<&str>, field: &str) -> ApiResult<String> {
    match value {
        Some(text) if !text.is_empty() => Ok(text.to_string()),
        _ => Err(ApiError::Unprocessable(format!("{field} is required"))),
    }
}

/// A numeric Deezer id (`Query(..., pattern=r'^\d+$')`); anything else is `422`.
fn deezer_id(value: Option<&str>, field: &str) -> ApiResult<String> {
    let id = value.unwrap_or("").trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(ApiError::Unprocessable(format!(
            "{field} must be a numeric Deezer id"
        )));
    }
    Ok(id.to_string())
}

/// A search page size: `25` by default, clamped to `1..=50` (the Python
/// `Query(25, ge=1, le=50)`).
fn search_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(25).clamp(1, 50)
}

/// Whether library-only mode is on (`library_only.enabled`).
fn library_only_enabled(state: &AppState) -> bool {
    policy::enabled(&state.settings)
}

/// Whether the slskd provider is on. The full `effective_audio_providers` list
/// is not ported, so this reads the saved `slskd.enabled` flag directly
/// (default off, like `effective_slskd_settings`).
fn slskd_enabled(state: &AppState) -> bool {
    state
        .settings
        .get("slskd")
        .and_then(|value| value.get("enabled").cloned())
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// A scalar as Python's `str(...)` would read it, `None` for `null` and
/// containers.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A row's string field (`str(song.get(key) or '')`).
fn field_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// A song's joined credited names, or its `artist` (`_artists_label`).
fn artists_label(song: &Value) -> String {
    if let Some(artists) = song.get("artists").and_then(Value::as_array)
        && !artists.is_empty()
    {
        let names: Vec<String> = artists
            .iter()
            .filter_map(scalar_text)
            .filter(|name| !name.is_empty())
            .collect();
        return names.join(", ");
    }
    field_text(song, "artist")
}

/// `_collection_details`: an album or playlist's identity from its first track.
fn collection_details(kind: &str, tracks: Value, name: &str) -> Value {
    let list = tracks.as_array().cloned().unwrap_or_default();
    let first = list.first().cloned().unwrap_or_else(|| json!({}));
    let is_album = kind == "album";
    let resolved_name = if name.is_empty() {
        field_text(&first, "album_name")
    } else {
        name.to_string()
    };
    json!({
        "kind": kind,
        "name": resolved_name,
        "subtitle": if is_album { artists_label(&first) } else { String::new() },
        "cover_url": if is_album { field_text(&first, "cover_url") } else { String::new() },
        "year": if is_album { field_text(&first, "year") } else { String::new() },
        "tracks": list,
        "albums": [],
    })
}

/// `_track_details`: one song as a resolved link's details.
fn track_details(song: &Value) -> Value {
    json!({
        "kind": "track",
        "name": field_text(song, "name"),
        "subtitle": artists_label(song),
        "cover_url": field_text(song, "cover_url"),
        "year": field_text(song, "year"),
        "tracks": [song],
        "albums": [],
    })
}

/// A bare YouTube row from a video id, without the yt-dlp probe
/// `providers.song_from_video_id` runs (the same deferral as
/// `routes/downloads.rs`'s `youtube_row`); the video id stands in for the
/// title.
fn youtube_stub_row(video_id: &str) -> Value {
    to_json(Song {
        song_id: video_id.to_string(),
        name: video_id.to_string(),
        url: format!("https://music.youtube.com/watch?v={video_id}"),
        source: "youtube".to_string(),
        ..Default::default()
    })
    .unwrap_or(Value::Null)
}

/// A bare SoundCloud row from the canonical track link, without the yt-dlp
/// probe `providers.soundcloud_track_from_url` runs (the same deferral as
/// `routes/downloads.rs`'s `soundcloud_row`).
fn soundcloud_stub_row(url: &str) -> Value {
    let canonical = parse_soundcloud_url(url)
        .map(|(_kind, canonical)| canonical)
        .unwrap_or_else(|| url.to_string());
    to_json(Song {
        song_id: format!("soundcloud:{canonical}"),
        name: canonical.clone(),
        url: canonical,
        source: "soundcloud".to_string(),
        ..Default::default()
    })
    .unwrap_or(Value::Null)
}

/// A provider song row with the client's `download_by_metadata` mark.
fn search_row(song: &Song) -> ApiResult<Value> {
    let mut row = to_json(song)?;
    if let Value::Object(map) = &mut row {
        map.insert("download_by_metadata".to_string(), Value::Bool(true));
    }
    Ok(row)
}

/// `GET /api/songs/search` — songs for a query (`API-04-01`).
async fn songs_search(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<QueryOnly>,
) -> ApiResult<Json<Value>> {
    if library_only_enabled(&state) {
        let entries = local_entries(&state, &principal).await;
        return Ok(Json(Value::Array(library_only::search(
            &entries,
            &query.query,
            SONGS_LIMIT,
        ))));
    }
    let songs = providers::search_songs(&InnerTubeSearch::new(), &query.query, SONGS_LIMIT).await;
    if !songs.is_empty() {
        let rows: ApiResult<Vec<Value>> = songs.iter().map(search_row).collect();
        return Ok(Json(Value::Array(rows?)));
    }
    let text = query.query.trim();
    if text.is_empty() || !slskd_enabled(&state) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    // With slskd enabled, a search YouTube Music has nothing for can still be
    // downloaded from Soulseek: offer the query itself as a track.
    let rows = providers::song_stub_from_text_query(text)
        .map(|stub| vec![stub])
        .unwrap_or_default();
    Ok(Json(Value::Array(rows)))
}

/// `GET /api/albums/search` — album summaries (`API-04-02`).
async fn albums_search(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let limit = search_limit(query.limit);
    if !search_albums_wanted(&state, &principal).await {
        return Ok(Json(Value::Array(Vec::new())));
    }
    if library_only_enabled(&state) {
        let entries = local_entries(&state, &principal).await;
        let catalog = library_only::catalog(&entries, &query.query, limit);
        let albums = catalog.get("albums").cloned().unwrap_or_else(|| json!([]));
        return Ok(Json(albums));
    }
    let rows = providers::search_albums(&InnerTubeSearch::new(), &query.query, limit).await;
    Ok(Json(Value::Array(rows)))
}

/// The `search_albums` preference: the user's own choice (Settings > General)
/// wins over the server's, whose default is on.
async fn search_albums_wanted(state: &AppState, principal: &Principal) -> bool {
    if let Ok(prefs) = state.stores.auth.preferences(principal.user_id).await
        && let Some(value) = prefs.get("search_albums").and_then(Value::as_bool)
    {
        return value;
    }
    state.settings.flag("search_albums", true)
}

/// `GET /api/finder/search` — the Finder's Deezer free-text search
/// (`API-04-03`).
async fn finder_search(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let limit = search_limit(query.limit);
    if library_only_enabled(&state) {
        let entries = local_entries(&state, &principal).await;
        let rows = library_only::catalog(&entries, &query.query, limit);
        return Ok(Json(json!({
            "songs": rows.get("tracks").cloned().unwrap_or_else(|| json!([])),
            "albums": rows.get("albums").cloned().unwrap_or_else(|| json!([])),
            "artists": rows.get("artists").cloned().unwrap_or_else(|| json!([])),
        })));
    }
    let artist = deezer::finder_search(&http(), &query.query, limit)
        .await
        .map_err(finder_error)?;
    Ok(Json(artist))
}

/// `GET /api/finder/artist` — one Deezer artist's page (`API-04-04`).
async fn finder_artist(Query(query): Query<ArtistQuery>) -> ApiResult<Json<Value>> {
    let artist_id = deezer_id(query.artist_id.as_deref(), "artist_id")?;
    if query.lang.chars().count() > 16 {
        return Err(ApiError::Unprocessable(
            "lang must be at most 16 characters".to_string(),
        ));
    }
    let mut artist = deezer::finder_artist(&http(), &artist_id, &query.lang)
        .await
        .map_err(finder_error)?;
    // Plain text, paragraphs split by a blank line — the page never renders
    // Deezer's HTML.
    let bio = artist_profile::format_bio_text(&field_text(&artist, "bio_html"));
    if let Value::Object(map) = &mut artist {
        map.remove("bio_html");
        map.insert("bio".to_string(), Value::String(bio));
    }
    Ok(Json(artist))
}

/// `GET /api/finder/artist/songs` — an artist's songs (`API-04-05`).
async fn finder_artist_songs(Query(query): Query<ArtistSongsQuery>) -> ApiResult<Json<Value>> {
    let artist_id = deezer_id(query.artist_id.as_deref(), "artist_id")?;
    let name = required_text(query.name.as_deref(), "name")?;
    let songs = deezer::finder_artist_songs(&http(), &artist_id, &name)
        .await
        .map_err(finder_error)?;
    Ok(Json(json!({ "songs": songs, "albums": [], "artists": [] })))
}

/// `GET /api/finder/artist/albums` — an artist's discography (`API-04-06`).
async fn finder_artist_albums(Query(query): Query<ArtistIdQuery>) -> ApiResult<Json<Value>> {
    let artist_id = deezer_id(query.artist_id.as_deref(), "artist_id")?;
    let rows = deezer::finder_artist_albums(&http(), &artist_id)
        .await
        .map_err(finder_error)?;
    Ok(Json(Value::Array(rows)))
}

/// `GET /api/finder/albums/track_counts` — `{album_id: track_count}`
/// (`API-04-07`).
async fn finder_album_track_counts(Query(query): Query<IdsQuery>) -> ApiResult<Json<Value>> {
    let ids: Vec<String> = query.ids.split(',').map(str::to_string).collect();
    let counts = deezer::album_track_counts(&http(), &ids)
        .await
        .map_err(internal)?;
    Ok(Json(counts))
}

/// `GET /api/finder/album` — one Deezer album with its tracks (`API-04-08`).
async fn finder_album(Query(query): Query<AlbumIdQuery>) -> ApiResult<Json<Value>> {
    let album_id = deezer_id(query.album_id.as_deref(), "album_id")?;
    let album = deezer::finder_album(&http(), &album_id)
        .await
        .map_err(finder_error)?;
    Ok(Json(album))
}

/// `GET /api/song/url` — the rows a pasted link points at (`API-04-09`).
async fn song_url(Query(query): Query<UrlQuery>) -> ApiResult<Json<Value>> {
    let url = required_param(query.url.as_deref(), "url")?;
    Ok(Json(resolve_rows(&url).await?))
}

/// `GET /api/url` — the alias of `/api/song/url` (`API-04-10`).
async fn url_plain(Query(query): Query<UrlQuery>) -> ApiResult<Json<Value>> {
    let url = required_param(query.url.as_deref(), "url")?;
    Ok(Json(resolve_rows(&url).await?))
}

/// `GET /api/url/resolve` — a pasted link with its details (`API-04-11`).
async fn url_resolve(Query(query): Query<UrlQuery>) -> ApiResult<Json<Value>> {
    let url = required_param(query.url.as_deref(), "url")?;
    Ok(Json(resolve_details(&url).await?))
}

/// `_resolve_url`: what a link points at, as the plain rows the download flow
/// consumes. One resolver, Spotify → YouTube → Deezer → SoundCloud, stopping at
/// the first match.
async fn resolve_rows(url: &str) -> ApiResult<Value> {
    if let Some((kind, id)) = spotify::parse_spotify_url(url) {
        return spotify_rows(&kind, &id).await;
    }
    if let Some(reference) = urls::parse_youtube_url(url) {
        return youtube_rows(reference).await;
    }
    if let Some((kind, id)) = deezer::parse_deezer_url(url) {
        return deezer_rows(&kind, &id).await;
    }
    if parse_soundcloud_url(url).is_some() {
        return Ok(soundcloud_stub_row(url));
    }
    Err(ApiError::BadRequest("Invalid URL".to_string()))
}

/// `_resolve_url`'s Spotify branch: a track is one row, an album or playlist
/// its tracks.
async fn spotify_rows(kind: &str, id: &str) -> ApiResult<Value> {
    let client = SpotifyClient::with_http(http());
    match kind {
        "track" => {
            let song = client
                .track_from_id(id, true)
                .await
                .map_err(|error| ApiError::BadGateway(error.to_string()))?;
            to_json(song)
        }
        "album" => {
            let songs = client
                .album_tracks_from_id(id)
                .await
                .map_err(|error| ApiError::BadGateway(error.to_string()))?;
            to_json(songs)
        }
        "playlist" => {
            let songs = client
                .playlist_tracks_from_id(id)
                .await
                .map_err(|error| ApiError::BadGateway(error.to_string()))?;
            to_json(songs)
        }
        other => Err(unsupported_entity(other)),
    }
}

/// `_resolve_url`'s YouTube branch.
async fn youtube_rows(reference: YouTubeRef) -> ApiResult<Value> {
    match reference {
        YouTubeRef::Album(browse_id) => {
            let songs = album_tracks_from_browse_id(&InnerTubeSearch::new(), &browse_id).await;
            to_json(songs)
        }
        YouTubeRef::Track(video_id) => Ok(youtube_stub_row(&video_id)),
        YouTubeRef::Playlist(_) | YouTubeRef::Artist(_) => Err(ApiError::ServiceUnavailable(
            YOUTUBE_DETAILS_DEFERRED.to_string(),
        )),
    }
}

/// `_resolve_url`'s Deezer branch.
async fn deezer_rows(kind: &str, id: &str) -> ApiResult<Value> {
    let client = http();
    match kind {
        "track" => {
            let song = deezer::track_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            to_json(song)
        }
        "album" => {
            let songs = deezer::album_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            to_json(songs)
        }
        "playlist" => {
            let (_name, songs) = deezer::playlist_info_and_tracks(&client, id)
                .await
                .map_err(resolve_error)?;
            to_json(songs)
        }
        "artist" => {
            let (_name, _cover, releases) = deezer::artist_page_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            Ok(Value::Array(releases))
        }
        other => Err(unsupported_entity(other)),
    }
}

/// `url_resolve_endpoint`: the same links, always as
/// `{kind, name, subtitle, cover_url, year, tracks, albums}`.
async fn resolve_details(url: &str) -> ApiResult<Value> {
    if let Some((kind, id)) = spotify::parse_spotify_url(url) {
        return spotify_details(&kind, &id).await;
    }
    if let Some(reference) = urls::parse_youtube_url(url) {
        return youtube_details(reference).await;
    }
    if let Some((kind, id)) = deezer::parse_deezer_url(url) {
        return deezer_details(&kind, &id).await;
    }
    if parse_soundcloud_url(url).is_some() {
        return Ok(track_details(&soundcloud_stub_row(url)));
    }
    Err(ApiError::BadRequest("Invalid URL".to_string()))
}

/// `_spotify_details`: a Spotify link with its details.
async fn spotify_details(kind: &str, id: &str) -> ApiResult<Value> {
    let client = SpotifyClient::with_http(http());
    match kind {
        "track" => {
            let song = client
                .track_from_id(id, true)
                .await
                .map_err(resolve_error)?;
            Ok(track_details(&to_json(song)?))
        }
        "album" => {
            let songs = client
                .album_tracks_from_id(id)
                .await
                .map_err(resolve_error)?;
            Ok(collection_details("album", to_json(songs)?, ""))
        }
        "playlist" => {
            let (name, songs) = client
                .playlist_info_and_tracks(id)
                .await
                .map_err(resolve_error)?;
            Ok(collection_details("playlist", to_json(songs)?, &name))
        }
        "artist" => Err(ApiError::ServiceUnavailable(
            SPOTIFY_ARTIST_DEFERRED.to_string(),
        )),
        other => Err(unsupported_entity(other)),
    }
}

/// `_youtube_details`: a YouTube link with its details.
async fn youtube_details(reference: YouTubeRef) -> ApiResult<Value> {
    match reference {
        YouTubeRef::Album(browse_id) => {
            let songs = album_tracks_from_browse_id(&InnerTubeSearch::new(), &browse_id).await;
            Ok(collection_details("album", to_json(songs)?, ""))
        }
        YouTubeRef::Track(video_id) => Ok(track_details(&youtube_stub_row(&video_id))),
        YouTubeRef::Playlist(_) | YouTubeRef::Artist(_) => Err(ApiError::ServiceUnavailable(
            YOUTUBE_DETAILS_DEFERRED.to_string(),
        )),
    }
}

/// `_deezer_details`: a Deezer link with its details.
async fn deezer_details(kind: &str, id: &str) -> ApiResult<Value> {
    let client = http();
    match kind {
        "track" => {
            let song = deezer::track_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            Ok(track_details(&to_json(song)?))
        }
        "album" => {
            let songs = deezer::album_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            Ok(collection_details("album", to_json(songs)?, ""))
        }
        "playlist" => {
            let (name, cover, songs) = deezer::playlist_page_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            let mut details = collection_details("playlist", to_json(songs)?, &name);
            if let Value::Object(map) = &mut details {
                map.insert("cover_url".to_string(), Value::String(cover));
            }
            Ok(details)
        }
        "artist" => {
            let (name, cover_url, releases) = deezer::artist_page_from_id(&client, id)
                .await
                .map_err(resolve_error)?;
            Ok(json!({
                "kind": "artist",
                "name": name,
                "subtitle": "",
                "cover_url": cover_url,
                "year": "",
                "tracks": [],
                "albums": releases,
            }))
        }
        other => Err(unsupported_entity(other)),
    }
}

/// `GET /api/preview` — a song's 30 s Deezer clip (`API-04-12`). `""` when
/// Deezer has no matching song; `503` when Deezer couldn't be asked.
async fn preview(Query(query): Query<PreviewQuery>) -> ApiResult<Json<Value>> {
    let artist = required_param(query.artist.as_deref(), "artist")?;
    let title = required_param(query.title.as_deref(), "title")?;
    let url = deezer::find_track_preview(&http(), &artist, &title, query.duration)
        .await
        .map_err(|error| ApiError::ServiceUnavailable(error.to_string()))?;
    Ok(Json(json!({ "preview_url": url })))
}

/// `GET /api/buy` — where to buy a song, album or artist (`API-04-13`).
async fn buy(Query(query): Query<BuyQuery>) -> ApiResult<Json<Value>> {
    let artist = query.artist.trim().to_string();
    if artist.is_empty() {
        return Err(ApiError::BadRequest("artist is required".to_string()));
    }
    // `_artist_website` reads the artist's saved profile; the profile store is
    // not ported, so the website link is left out.
    let links = buy_links::buy_links(
        &http(),
        &artist,
        &query.title,
        &query.album,
        &query.country,
        "",
    )
    .await;
    Ok(Json(links))
}

/// `GET /api/similar/tracks` — tracks like a seed (`API-04-14`). In
/// library-only mode the local tags are ranked; otherwise the YouTube Music
/// radio mix answers, which is not ported yet.
async fn similar_tracks(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<SimilarQuery>,
) -> ApiResult<Json<Value>> {
    let limit = search_limit(query.limit);
    if library_only_enabled(&state) {
        let entries = local_entries(&state, &principal).await;
        return Ok(Json(library_only::similar(
            &entries,
            &query.artist,
            &query.track,
            limit,
        )));
    }
    Err(ApiError::ServiceUnavailable(SIMILAR_DEFERRED.to_string()))
}

/// `?query=` only (a route with no page size, like `/api/songs/search`).
#[derive(Debug, Deserialize)]
struct QueryOnly {
    #[serde(default)]
    query: String,
}

/// `?query=&limit=`.
#[derive(Debug, Deserialize)]
struct SearchQuery {
    #[serde(default)]
    query: String,
    limit: Option<usize>,
}

/// `?artist_id=&lang=`.
#[derive(Debug, Deserialize)]
struct ArtistQuery {
    artist_id: Option<String>,
    #[serde(default = "default_lang")]
    lang: String,
}

/// The `lang` default (`Query('en')`).
fn default_lang() -> String {
    "en".to_string()
}

/// `?artist_id=&name=`.
#[derive(Debug, Deserialize)]
struct ArtistSongsQuery {
    artist_id: Option<String>,
    name: Option<String>,
}

/// `?artist_id=`.
#[derive(Debug, Deserialize)]
struct ArtistIdQuery {
    artist_id: Option<String>,
}

/// `?album_id=`.
#[derive(Debug, Deserialize)]
struct AlbumIdQuery {
    album_id: Option<String>,
}

/// `?ids=`.
#[derive(Debug, Deserialize)]
struct IdsQuery {
    #[serde(default)]
    ids: String,
}

/// `?url=`.
#[derive(Debug, Deserialize)]
struct UrlQuery {
    url: Option<String>,
}

/// `?artist=&title=&duration=`.
#[derive(Debug, Deserialize)]
struct PreviewQuery {
    artist: Option<String>,
    title: Option<String>,
    duration: Option<f64>,
}

/// `?artist=&title=&album=&country=`.
#[derive(Debug, Deserialize)]
struct BuyQuery {
    #[serde(default)]
    artist: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    country: String,
}

/// `?artist=&track=&limit=`.
#[derive(Debug, Deserialize)]
struct SimilarQuery {
    #[serde(default)]
    artist: String,
    #[serde(default)]
    track: String,
    limit: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_song_row_marks_download_by_metadata() {
        let song = Song {
            song_id: "abc".into(),
            name: "Yellow".into(),
            source: "youtube".into(),
            ..Default::default()
        };
        let row = search_row(&song).unwrap();
        assert_eq!(row["download_by_metadata"], json!(true));
        assert_eq!(row["name"], json!("Yellow"));
    }

    #[test]
    fn the_artists_label_joins_or_falls_back() {
        assert_eq!(
            artists_label(&json!({"artists": ["A", "B"], "artist": "A, B"})),
            "A, B"
        );
        // A blank or missing list falls back to `artist`.
        assert_eq!(artists_label(&json!({"artists": [], "artist": "A"})), "A");
        assert_eq!(artists_label(&json!({"artist": "A"})), "A");
        // Falsy names are dropped.
        assert_eq!(
            artists_label(&json!({"artists": ["A", "", null], "artist": "x"})),
            "A"
        );
    }

    #[test]
    fn track_details_wrap_the_song() {
        let details = track_details(&json!({
            "name": "Yellow",
            "artists": ["Coldplay"],
            "cover_url": "/c.jpg",
            "year": "2000",
        }));
        assert_eq!(details["kind"], json!("track"));
        assert_eq!(details["name"], json!("Yellow"));
        assert_eq!(details["subtitle"], json!("Coldplay"));
        assert_eq!(details["cover_url"], json!("/c.jpg"));
        assert_eq!(details["tracks"].as_array().unwrap().len(), 1);
        assert!(details["albums"].as_array().unwrap().is_empty());
    }

    #[test]
    fn collection_details_read_the_first_track() {
        let tracks = json!([
            {"album_name": "Parachutes", "artists": ["Coldplay"], "cover_url": "/a.jpg", "year": "2000"}
        ]);
        let album = collection_details("album", tracks.clone(), "");
        assert_eq!(album["kind"], json!("album"));
        assert_eq!(album["name"], json!("Parachutes"));
        assert_eq!(album["subtitle"], json!("Coldplay"));
        assert_eq!(album["cover_url"], json!("/a.jpg"));
        assert_eq!(album["year"], json!("2000"));
        // A playlist keeps its name and drops the album-only fields.
        let playlist = collection_details("playlist", tracks, "My mix");
        assert_eq!(playlist["name"], json!("My mix"));
        assert_eq!(playlist["subtitle"], json!(""));
        assert_eq!(playlist["cover_url"], json!(""));
        assert_eq!(playlist["year"], json!(""));
    }

    #[test]
    fn the_search_limit_defaults_and_clamps() {
        assert_eq!(search_limit(None), 25);
        assert_eq!(search_limit(Some(10)), 10);
        assert_eq!(search_limit(Some(0)), 1);
        assert_eq!(search_limit(Some(999)), 50);
    }

    #[test]
    fn a_deezer_id_must_be_numeric() {
        assert_eq!(deezer_id(Some("12345"), "artist_id").unwrap(), "12345");
        assert!(matches!(
            deezer_id(Some("abc"), "artist_id"),
            Err(ApiError::Unprocessable(_))
        ));
        assert!(matches!(
            deezer_id(None, "artist_id"),
            Err(ApiError::Unprocessable(_))
        ));
    }

    #[test]
    fn a_required_parameter_is_a_422_when_missing() {
        assert_eq!(required_param(Some("x"), "url").unwrap(), "x");
        // An empty value is allowed (Python's `Query(...)` allows it).
        assert_eq!(required_param(Some(""), "url").unwrap(), "");
        assert!(matches!(
            required_param(None, "url"),
            Err(ApiError::Unprocessable(_))
        ));
        // `min_length=1` rejects the empty value too.
        assert_eq!(required_text(Some("x"), "name").unwrap(), "x");
        assert!(matches!(
            required_text(Some(""), "name"),
            Err(ApiError::Unprocessable(_))
        ));
    }

    #[test]
    fn an_unknown_kind_is_a_400() {
        assert!(matches!(
            unsupported_entity("show"),
            ApiError::BadRequest(message) if message == "Unsupported entity type: show"
        ));
    }

    #[test]
    fn a_bare_youtube_row_carries_the_video_id() {
        let row = youtube_stub_row("dQw4w9WgXcQ");
        assert_eq!(row["song_id"], json!("dQw4w9WgXcQ"));
        assert_eq!(row["source"], json!("youtube"));
        assert_eq!(
            row["url"],
            json!("https://music.youtube.com/watch?v=dQw4w9WgXcQ")
        );
    }

    #[test]
    fn a_bare_soundcloud_row_uses_the_canonical_link() {
        let row = soundcloud_stub_row("https://soundcloud.com/artist/track?si=x");
        assert_eq!(
            row["song_id"],
            json!("soundcloud:https://soundcloud.com/artist/track")
        );
        assert_eq!(row["source"], json!("soundcloud"));
    }

    #[test]
    fn the_plain_resolver_rejects_an_unknown_link() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let error = runtime
            .block_on(resolve_rows("https://example.com/x"))
            .unwrap_err();
        assert!(matches!(error, ApiError::BadRequest(_)));
    }
}
