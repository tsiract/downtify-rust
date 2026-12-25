//! The Subsonic API transport (`/rest/<method>`, `API-31-01`).
//!
//! One catch-all answers every method at `/rest/<name>` (and `/rest/<name>.view`),
//! by GET or by a form POST; `/rest/` is the one prefix the auth rule table lets
//! through (`scopes.rs`), because an app signs in with Subsonic's **own**
//! credentials, not a Downtify session. This module owns that sign-in, the
//! request parameters, the response envelope and the method dispatch; the
//! catalogue, playlist and media handlers build on top of it in later steps of
//! `RG-STEP-09`.
//!
//! Reconstructed from `downtify/web/routes/subsonic.py`. What is ported here:
//! the transport (`_params`, `_answer`, `subsonic_endpoint`, `_respond`), the
//! three sign-in modes (`_sign_in`), and the methods that answer without the
//! library index — the system, user and "Downtify doesn't have this" families.
//! Every method that needs the index or the media pipeline is deferred to the
//! index / browse / playlist / media steps and currently answers the Subsonic
//! "not supported" error.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rand::seq::SliceRandom;
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use downtify_core::paths::guess_mime;
use downtify_core::scopes::Scope;
use downtify_db::DownloadJob;
use downtify_db::store::PublicUser;
use downtify_db::store::is_liked_playlist;
use downtify_db::store::subsonic::{SubsonicPrincipal, decode_password};
use downtify_download::progress::STATUS_QUEUED;
use downtify_download::queue::JobOutcome;
use downtify_library::catalog;
use downtify_sources::providers;
use downtify_sources::song::Song;
use downtify_sources::ytmusic_search::InnerTubeSearch;

use crate::activity_service;
use crate::auth::{self, Principal, PrincipalKind, ROLE_ADMIN};
use crate::error::ApiError;
use crate::library;
use crate::library_only;
use crate::quota::{QuotaContext, ensure_storage_quota};
use crate::routes::downloads;
use crate::routes::playlists;
use crate::state::AppState;
use crate::stream as stream_player;
use crate::subsonic::index::{self, Album, Artist, LibraryIndex, SyncRow};
use crate::subsonic::params::{self, Params};
use crate::subsonic::protocol::{self, SubsonicError};
use crate::subsonic::service::{self, FoundPlaylist};
use crate::subsonic::views::{self, Viewer};
use crate::transcode;

/// The setting that turns the Subsonic API on (`subsonic.py:ENABLED_SETTING`).
const SUBSONIC_ENABLED_SETTING: &str = "subsonic_enabled";
/// The one music folder: the whole library.
const MUSIC_FOLDER_ID: i64 = 1;
/// `Cache-Control` for a library stream (`subsonic.py:stream`).
const STREAM_CACHE: &str = "private, max-age=604800";
/// `Cache-Control` for a resolved cover image (`files.py:386-437`).
const COVER_CACHE: &str = "public, max-age=86400";
/// `Cache-Control` for a playlist's sidecar cover (`files.py:440-459`).
const PLAYLIST_COVER_CACHE: &str = "no-cache";
/// How many YouTube Music songs a search appends (`ONLINE_RESULTS`).
const ONLINE_RESULTS: usize = 10;

/// The `/rest/<method>` transport.
pub fn router() -> Router<AppState> {
    Router::new().route("/rest/{name}", get(endpoint).post(endpoint))
}

/// Whether the Subsonic API is on (`service.enabled()`).
fn subsonic_enabled(state: &AppState) -> bool {
    state.settings.flag(SUBSONIC_ENABLED_SETTING, true)
}

// ── The request and its answer ────────────────────────────────────────────

/// Answer every method at `/rest/<name>`: read the parameters, then dispatch.
async fn endpoint(
    State(state): State<AppState>,
    Path(name): Path<String>,
    request: Request,
) -> Response {
    let ip = auth::request_ip(&state, &request);
    let is_post = request.method() == Method::POST;
    let query = request.uri().query().unwrap_or("").to_string();
    let form_post = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|kind| {
            kind.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });

    // Split the request so the media methods get its headers back (a `Range`
    // request still seeks) once the body, if any, has been read.
    let (parts, body) = request.into_parts();
    let mut items = params::parse_urlencoded(&query);
    if is_post && form_post {
        match axum::body::to_bytes(body, params::MAX_BODY_BYTES).await {
            Ok(body) => items.extend(params::parse_urlencoded(&String::from_utf8_lossy(&body))),
            Err(_) => {
                let params = Params::new(items);
                let error = SubsonicError::new(protocol::GENERIC, "Request too large");
                return answer(&params, &protocol::envelope(None, Some(&error)));
            }
        }
    }
    let params = Params::new(items);
    let request = Request::from_parts(parts, Body::empty());
    respond(&state, &params, &name, &ip, request).await
}

/// The Subsonic method name without its optional `.view` suffix.
fn method_name(name: &str) -> &str {
    name.strip_suffix(".view").unwrap_or(name)
}

/// Sign in (unless the method is public), run it, and render the envelope.
async fn respond(
    state: &AppState,
    params: &Params,
    name: &str,
    ip: &str,
    request: Request,
) -> Response {
    let name = method_name(name);

    // `getOpenSubsonicExtensions` is the one method answered without signing in.
    if name == "getOpenSubsonicExtensions" {
        return marshal(state, params, &Principal::public(), name, ip, request).await;
    }
    if !subsonic_enabled(state) {
        let error = SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "The Subsonic API is turned off on this server",
        );
        return answer(params, &protocol::envelope(None, Some(&error)));
    }
    let principal = match sign_in(state, params, ip).await {
        Ok(principal) => principal,
        Err(error) => return answer(params, &protocol::envelope(None, Some(&error))),
    };
    marshal(state, params, &principal, name, ip, request).await
}

/// Run a method and render its answer (`_respond`).
async fn marshal(
    state: &AppState,
    params: &Params,
    principal: &Principal,
    name: &str,
    ip: &str,
    request: Request,
) -> Response {
    let headers = request.headers().clone();
    let call = Call {
        state,
        params,
        principal,
        ip,
        headers: &headers,
        name,
    };
    match dispatch(&call, name, request).await {
        Ok(Answer::Json(payload)) => answer(
            params,
            &protocol::envelope(payload.as_object().cloned(), None),
        ),
        // A media method builds its own response and returns it unchanged
        // (`isinstance(result, Response)`).
        Ok(Answer::Response(response)) => response,
        Err(error) => answer(params, &protocol::envelope(None, Some(&error))),
    }
}

/// Render a document in the caller's format and mean it (`_answer`): every
/// answer is HTTP 200 and never cached.
fn answer(params: &Params, document: &Value) -> Response {
    let (body, media) = protocol::render(document, params.get("f"), params.get("callback"));
    let mut response = Response::new(Body::from(body));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(media));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// ── Signing in ────────────────────────────────────────────────────────────

/// Who the app is, from `apiKey`, `u` + `p`, or `u` + `t` + `s` (`_sign_in`).
async fn sign_in(state: &AppState, params: &Params, ip: &str) -> Result<Principal, SubsonicError> {
    let api_key = params.get("apiKey");
    let user = params.get("u");
    let has_secret = params.has("p") || params.has("t") || params.has("s");

    if !api_key.is_empty() && (!user.is_empty() || has_secret) {
        return Err(SubsonicError::new(
            protocol::CONFLICTING_AUTH,
            "Send either apiKey or a username and password, not both",
        ));
    }
    // A request with no credential at all while sign-in is off becomes the open
    // principal, exactly as elsewhere.
    if api_key.is_empty()
        && user.is_empty()
        && state.auth_disabled
        && let Some(principal) = auth::open_principal(state).await
    {
        return Ok(principal);
    }
    if api_key.is_empty() && user.is_empty() {
        return Err(protocol::missing("u"));
    }
    if state.subsonic_limiter.retry_after(ip) > 0 {
        return Err(SubsonicError::new(
            protocol::WRONG_CREDENTIALS,
            "Too many failed sign-ins: try again in a few minutes",
        ));
    }

    if !api_key.is_empty() {
        return match state.stores.subsonic.check_api_key(api_key, ip).await {
            Ok(Some(found)) => Ok(with_principal(found)),
            _ => {
                state.subsonic_limiter.fail(ip);
                Err(SubsonicError::new(
                    protocol::INVALID_API_KEY,
                    "Invalid API key",
                ))
            }
        };
    }

    let found = if !params.get("t").is_empty() || !params.get("s").is_empty() {
        state
            .stores
            .subsonic
            .check_token(user, params.get("t"), params.get("s"), ip)
            .await
    } else if params.has("p") {
        state
            .stores
            .subsonic
            .check_password(user, &decode_password(params.get("p")), ip)
            .await
    } else {
        return Err(protocol::missing("p"));
    };

    match found {
        Ok(Some(found)) => {
            state.subsonic_limiter.reset(ip);
            Ok(with_principal(found))
        }
        _ => {
            if state.auth_disabled
                && let Some(principal) = auth::open_principal(state).await
            {
                return Ok(principal);
            }
            state.subsonic_limiter.fail(ip);
            Err(SubsonicError::new(
                protocol::WRONG_CREDENTIALS,
                "Wrong username or password. Use a Subsonic app password from \
                 Settings > Apps in Downtify, not your account password.",
            ))
        }
    }
}

/// The principal an app password stands for (`_principal`).
fn with_principal(found: SubsonicPrincipal) -> Principal {
    let admin = found.role == ROLE_ADMIN;
    Principal {
        kind: PrincipalKind::Device,
        scope: if admin { Scope::Admin } else { Scope::User },
        device_id: found.device_id,
        user_id: found.user_id,
        username: found.username,
        role: found.role,
    }
}

// ── The call ──────────────────────────────────────────────────────────────

/// One method call: the state, the parameters, who is asking and the method
/// name (a handler's answer differs by name, e.g. `getArtistInfo2`).
struct Call<'a> {
    state: &'a AppState,
    params: &'a Params,
    principal: &'a Principal,
    ip: &'a str,
    headers: &'a HeaderMap,
    name: &'a str,
}

impl Call<'_> {
    /// The account asking.
    fn user_id(&self) -> i64 {
        self.principal.user_id
    }

    /// The client name it sent (`c`), cut to 100 characters (`_client`).
    fn client(&self) -> String {
        let value = self.params.get("c");
        if value.is_empty() {
            return "Subsonic app".to_string();
        }
        value.chars().take(100).collect()
    }

    /// The library this account may browse (`Call.index`).
    async fn index(&self) -> Result<LibraryIndex, SubsonicError> {
        service::library_index(self.state, self.principal).await
    }

    /// The library with this account's likes, plays and notes (`Call.viewer`).
    async fn viewer(&self) -> Result<Viewer, SubsonicError> {
        let index = self.index().await?;
        service::viewer(self.state, self.principal, index).await
    }

    /// The library row for a song id, or the Subsonic `not_found`
    /// (`Call.song_row`).
    async fn song_row(&self, song_id: &str) -> Result<SyncRow, SubsonicError> {
        self.index()
            .await?
            .songs
            .get(song_id)
            .cloned()
            .ok_or_else(|| protocol::not_found("Song"))
    }
}

/// What a method produced (`_respond`): a JSON payload to envelope, or a
/// response the handler built itself.
enum Answer {
    /// A JSON payload the envelope wraps.
    Json(Value),
    /// A ready response, returned unchanged (`isinstance(result, Response)`).
    Response(Response),
}

/// Run a method by name; an unknown one is the Subsonic `GENERIC` error.
///
/// The media methods answer with a file, not JSON, so they are split out here
/// and the rest go through [`dispatch_json`].
async fn dispatch(call: &Call<'_>, name: &str, request: Request) -> Result<Answer, SubsonicError> {
    match name {
        // Media.
        "stream" => Ok(Answer::Response(stream(call, request).await?)),
        "download" => Ok(Answer::Response(download(call, request).await?)),
        "getCoverArt" => Ok(Answer::Response(get_cover_art(call).await?)),
        "getLyrics" => get_lyrics(call).await.map(Answer::Json),
        "getLyricsBySongId" => get_lyrics_by_song_id(call).await.map(Answer::Json),

        other => dispatch_json(call, other).await.map(Answer::Json),
    }
}

/// Run a JSON method by name; an unknown one is the Subsonic `GENERIC` error.
async fn dispatch_json(call: &Call<'_>, name: &str) -> Result<Value, SubsonicError> {
    match name {
        // System.
        "ping" => Ok(json!({})),
        "getLicense" => Ok(json!({"license": {"valid": true}})),
        "getOpenSubsonicExtensions" => Ok(json!({
            "openSubsonicExtensions": [
                {"name": "apiKeyAuthentication", "versions": [1]},
                {"name": "formPost", "versions": [1]},
                {"name": "songLyrics", "versions": [1]},
                {"name": "playQueueByIndex", "versions": [1]},
                {"name": "playbackReport", "versions": [1]},
            ]
        })),
        "tokenInfo" => Ok(json!({"tokenInfo": {"username": call.principal.username}})),
        "getScanStatus" => scan_status(call, false).await,
        "startScan" => scan_status(call, true).await,

        // Browsing.
        "getMusicFolders" => Ok(json!({
            "musicFolders": {"musicFolder": [{"id": MUSIC_FOLDER_ID, "name": "Music"}]},
        })),
        "getIndexes" => get_indexes(call).await,
        "getArtists" => get_artists(call).await,
        "getMusicDirectory" => get_music_directory(call).await,
        "getArtist" => get_artist(call).await,
        "getAlbum" => get_album(call).await,
        "getSong" => get_song(call).await,
        "getGenres" => get_genres(call).await,
        "getArtistInfo" | "getArtistInfo2" => get_artist_info(call).await,
        "getAlbumInfo" | "getAlbumInfo2" => get_album_info(call).await,
        "getSimilarSongs" | "getSimilarSongs2" => get_similar_songs(call).await,
        "getTopSongs" => get_top_songs(call).await,

        // Lists.
        "getAlbumList" | "getAlbumList2" => get_album_list(call).await,
        "getRandomSongs" => get_random_songs(call).await,
        "getSongsByGenre" => get_songs_by_genre(call).await,
        "getNowPlaying" => get_now_playing(call).await,
        "getStarred" | "getStarred2" => get_starred(call).await,

        // Searching.
        "search" => search_legacy(call).await,
        "search2" | "search3" => search(call).await,

        // Annotation.
        "star" | "unstar" => star(call).await,
        "setRating" => set_rating(call).await,
        "scrobble" => scrobble(call).await,

        // Playlists.
        "getPlaylists" => get_playlists(call).await,
        "getPlaylist" => get_playlist(call).await,
        "createPlaylist" => create_playlist(call).await,
        "updatePlaylist" => update_playlist(call).await,
        "deletePlaylist" => delete_playlist(call).await,

        // Shares (`RG-SUB-03`: a Downtify share is a **public playlist**, so a
        // client's Shares screen reads the app's own sharing store).
        "getShares" => get_shares(call).await,
        "createShare" => create_share(call).await,
        "updateShare" => update_share(call).await,
        "deleteShare" => delete_share(call).await,

        // The play queue.
        "getPlayQueue" => get_play_queue(call).await,
        "savePlayQueue" => save_play_queue(call).await,
        // OpenSubsonic `playQueueByIndex`: the same queue, the playing track
        // named by its index (`RG-SUB-04`).
        "getPlayQueueByIndex" => get_play_queue_by_index(call).await,
        "savePlayQueueByIndex" => save_play_queue_by_index(call).await,
        // OpenSubsonic `playbackReport`: acknowledged; Downtify records plays
        // through `scrobble` and keeps resume state in the play queue.
        "reportPlayback" => Ok(json!({})),

        // Users.
        "getUser" => get_user(call).await,
        "getUsers" => get_users(call).await,
        "createUser" | "updateUser" | "deleteUser" | "changePassword" | "jukeboxControl" => {
            Err(SubsonicError::new(
                protocol::NOT_AUTHORIZED,
                "Manage accounts and passwords in the Downtify web app",
            ))
        }

        // Music videos. Downtify saves a music video beside its song
        // (`downtify/downloads/music_video.py`) but never exposes one through
        // Subsonic, so the legacy build answers an empty list
        // (`downtify/web/routes/subsonic.py:671`, `getVideos`). Mirror that.
        "getVideos" => Ok(json!({"videos": {}})),
        // Bookmarks.
        "getBookmarks" => Ok(json!({"bookmarks": {}})),
        // What Downtify does not have through Subsonic. These are empty on
        // purpose in the legacy build too (`downtify/web/routes/subsonic.py:1773`
        // `getPodcasts`, `:1778` `getNewestPodcasts`, `:1783`
        // `getInternetRadioStations`), because the podcast and internet-radio
        // features are never bridged to Subsonic. The empty answer is the
        // reference behavior, not an unfinished stub.
        "getPodcasts" => Ok(json!({"podcasts": {}})),
        "getNewestPodcasts" => Ok(json!({"newestPodcasts": {}})),
        "getInternetRadioStations" => Ok(json!({"internetRadioStations": {}})),
        "getChatMessages" => Ok(json!({"chatMessages": {}})),
        "getAvatar" => Err(protocol::not_found("Avatar")),

        other => Err(SubsonicError::new(
            protocol::GENERIC,
            format!("Not supported: {other}"),
        )),
    }
}

// ── Browsing ──────────────────────────────────────────────────────────────

/// The scan status; `startScan` forces a folder scan first (`_scan_status`).
async fn scan_status(call: &Call<'_>, force: bool) -> Result<Value, SubsonicError> {
    if force {
        service::refresh(call.state, true).await?;
    }
    let index = call.index().await?;
    Ok(json!({
        "scanStatus": {"scanning": false, "count": index.songs.len(), "folderCount": 1}
    }))
}

/// Fold artists into the letter groups a folder index is made of (`_letters`).
fn letters(artists: &[Artist], entry: impl Fn(&Artist) -> Value) -> Vec<Value> {
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for artist in artists {
        groups
            .entry(index::index_letter(&artist.name))
            .or_default()
            .push(entry(artist));
    }
    let mut keys: Vec<String> = groups.keys().cloned().collect();
    keys.sort_by_key(|key| (key == "#", key.clone()));
    keys.into_iter()
        .map(|letter| {
            json!({
                "name": letter,
                "artist": groups.remove(&letter).unwrap_or_default(),
            })
        })
        .collect()
}

async fn get_indexes(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let newest = index.songs.values().map(|row| row.added).max().unwrap_or(0);
    let last_modified = newest.saturating_mul(1000);
    let mut body = Map::new();
    body.insert(
        "ignoredArticles".to_string(),
        json!(index::IGNORED_ARTICLES.join(" ")),
    );
    body.insert("lastModified".to_string(), json!(last_modified));
    let since = call.params.int("ifModifiedSince", 0)?;
    if since == 0 || since < last_modified {
        body.insert(
            "index".to_string(),
            Value::Array(letters(&index.sorted_artists(), |artist| {
                viewer.artist_entry(artist)
            })),
        );
    }
    Ok(json!({"indexes": body}))
}

async fn get_artists(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    Ok(json!({
        "artists": {
            "ignoredArticles": index::IGNORED_ARTICLES.join(" "),
            "index": letters(&index.sorted_artists(), |artist| viewer.artist(artist, false)),
        }
    }))
}

async fn get_music_directory(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let item_id = call.params.required("id")?;
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    if item_id.starts_with(index::ARTIST_PREFIX) {
        let artist = index
            .artist(&item_id)
            .ok_or_else(|| protocol::not_found("Artist"))?;
        return Ok(json!({
            "directory": {
                "id": artist.id,
                "name": artist.name,
                "child": artist.albums.iter().map(|album| viewer.album_dir(album)).collect::<Vec<_>>(),
            }
        }));
    }
    let album = index
        .albums
        .get(&item_id)
        .ok_or_else(|| protocol::not_found("Directory"))?;
    let out = viewer.album_dir(album);
    let mut directory = Map::new();
    directory.insert("id".to_string(), json!(album.id));
    directory.insert("parent".to_string(), json!(album.artist_id));
    directory.insert("name".to_string(), json!(album.name));
    directory.insert(
        "playCount".to_string(),
        out.get("playCount").cloned().unwrap_or(json!(0)),
    );
    if let Some(starred) = out.get("starred") {
        directory.insert("starred".to_string(), starred.clone());
    }
    directory.insert(
        "child".to_string(),
        Value::Array(viewer.songs(&album.songs)),
    );
    Ok(json!({"directory": directory}))
}

async fn get_artist(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let id = call.params.required("id")?;
    let viewer = call.viewer().await?;
    let artist = viewer
        .index
        .artist(&id)
        .ok_or_else(|| protocol::not_found("Artist"))?;
    Ok(json!({"artist": viewer.artist(&artist, true)}))
}

async fn get_album(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let id = call.params.required("id")?;
    let viewer = call.viewer().await?;
    let album = viewer
        .index
        .albums
        .get(&id)
        .ok_or_else(|| protocol::not_found("Album"))?;
    Ok(json!({"album": viewer.album(album, true)}))
}

async fn get_song(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let song_id = call.params.required("id")?;
    if let Some(video_id) = song_id.strip_prefix(index::ONLINE_PREFIX) {
        let found = service::online_song(video_id);
        let child = found
            .as_ref()
            .and_then(|song| views::online_song(song, None))
            .ok_or_else(|| protocol::not_found("Song"))?;
        return Ok(json!({"song": child}));
    }
    let viewer = call.viewer().await?;
    let row = viewer
        .index
        .songs
        .get(&song_id)
        .ok_or_else(|| protocol::not_found("Song"))?;
    Ok(json!({"song": viewer.song(row)}))
}

async fn get_genres(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let index = call.index().await?;
    let genres: Vec<Value> = index
        .genres()
        .iter()
        .map(|genre| {
            json!({
                "value": genre.value,
                "songCount": genre.song_count,
                "albumCount": genre.album_count,
            })
        })
        .collect();
    Ok(json!({"genres": {"genre": genres}}))
}

/// Every genre of an artist's albums, case-folded (`_genres_of_artist`).
fn genres_of_artist(artist: &Artist) -> Vec<String> {
    artist
        .albums
        .iter()
        .flat_map(|album| album.genres())
        .map(|genre| genre.to_lowercase())
        .collect()
}

async fn get_artist_info(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let id = call.params.required("id")?;
    let viewer = call.viewer().await?;
    let artist = viewer
        .index
        .artist(&id)
        .ok_or_else(|| protocol::not_found("Artist"))?;
    let key = if call.name == "getArtistInfo2" {
        "artistInfo2"
    } else {
        "artistInfo"
    };
    let artist_genres: HashSet<String> = genres_of_artist(&artist).into_iter().collect();
    let mut related: Vec<Artist> = viewer
        .index
        .sorted_artists()
        .into_iter()
        .filter(|other| {
            other.id != artist.id
                && genres_of_artist(other)
                    .iter()
                    .any(|genre| artist_genres.contains(genre))
        })
        .collect();
    related.shuffle(&mut rand::thread_rng());
    let count = call.params.size("count", 20)? as usize;
    let similar: Vec<Value> = related
        .iter()
        .take(count)
        .map(|other| {
            if key == "artistInfo2" {
                viewer.artist(other, false)
            } else {
                viewer.artist_entry(other)
            }
        })
        .collect();
    Ok(json!({
        key: {"biography": "", "musicBrainzId": "", "similarArtist": similar}
    }))
}

async fn get_album_info(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let id = call.params.required("id")?;
    let index = call.index().await?;
    if !index.albums.contains_key(&id) {
        return Err(protocol::not_found("Album"));
    }
    Ok(json!({"albumInfo": {"notes": "", "musicBrainzId": ""}}))
}

async fn get_similar_songs(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let item_id = call.params.required("id")?;
    let count = call.params.size("count", 50)? as usize;
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let seeds: Vec<SyncRow> = if let Some(row) = index.songs.get(&item_id) {
        vec![row.clone()]
    } else if let Some(album) = index.albums.get(&item_id) {
        album.songs.clone()
    } else if item_id.starts_with(index::ARTIST_PREFIX) {
        index.songs_of_artist(&item_id)
    } else {
        return Err(protocol::not_found("Song"));
    };
    if seeds.is_empty() {
        return Err(protocol::not_found("Song"));
    }
    let seed_ids: HashSet<&str> = seeds.iter().map(|row| row.id.as_str()).collect();
    let artists: HashSet<&str> = seeds
        .iter()
        .filter_map(|row| index.album_of.get(&row.id))
        .filter_map(|album_id| index.albums.get(album_id))
        .map(|album| album.artist_id.as_str())
        .collect();
    let genres: HashSet<String> = seeds
        .iter()
        .flat_map(|row| index::genres_of(&row.genre))
        .map(|genre| genre.to_lowercase())
        .collect();

    let mut near: Vec<SyncRow> = Vec::new();
    let mut far: Vec<SyncRow> = Vec::new();
    for row in index.songs.values() {
        if seed_ids.contains(row.id.as_str()) {
            continue;
        }
        let artist = index
            .album_of
            .get(&row.id)
            .and_then(|album_id| index.albums.get(album_id))
            .map(|album| album.artist_id.as_str())
            .unwrap_or("");
        let row_genres: HashSet<String> = index::genres_of(&row.genre)
            .into_iter()
            .map(|genre| genre.to_lowercase())
            .collect();
        if artists.contains(artist) {
            near.push(row.clone());
        } else if row_genres.iter().any(|genre| genres.contains(genre)) {
            far.push(row.clone());
        }
    }
    near.shuffle(&mut rand::thread_rng());
    far.shuffle(&mut rand::thread_rng());
    let mut picked: Vec<SyncRow> = near.iter().take(count / 2).cloned().collect();
    picked.extend(far.iter().cloned());
    picked.truncate(count);
    if picked.len() < count {
        for row in near.iter().skip(count / 2) {
            if picked.len() >= count {
                break;
            }
            picked.push(row.clone());
        }
    }
    picked.shuffle(&mut rand::thread_rng());
    let key = if call.name == "getSimilarSongs2" {
        "similarSongs2"
    } else {
        "similarSongs"
    };
    Ok(json!({key: {"song": viewer.songs(&picked)}}))
}

async fn get_top_songs(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let name = call
        .params
        .required("artist")?
        .to_lowercase()
        .trim()
        .to_string();
    let count = call.params.size("count", 50)? as usize;
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let artist_ids: Vec<&str> = index
        .artist_names
        .iter()
        .filter(|(_, artist_name)| artist_name.to_lowercase().trim() == name)
        .map(|(artist_id, _)| artist_id.as_str())
        .collect();
    let mut rows: BTreeMap<String, SyncRow> = BTreeMap::new();
    for artist_id in artist_ids {
        for row in index.songs_of_artist(artist_id) {
            rows.insert(row.id.clone(), row);
        }
    }
    let mut ranked: Vec<SyncRow> = rows.into_values().collect();
    ranked.sort_by(|a, b| {
        let a_plays = viewer.song_plays(a).0;
        let b_plays = viewer.song_plays(b).0;
        b_plays
            .cmp(&a_plays)
            .then_with(|| index::sort_name(&a.title).cmp(&index::sort_name(&b.title)))
    });
    ranked.truncate(count);
    Ok(json!({"topSongs": {"song": viewer.songs(&ranked)}}))
}

// ── Lists ─────────────────────────────────────────────────────────────────

/// The albums one list type asks for (`_album_list`).
fn album_list(
    params: &Params,
    index: &LibraryIndex,
    viewer: &Viewer,
) -> Result<Vec<Album>, SubsonicError> {
    let kind = params.required("type")?;
    let mut albums: Vec<Album> = index.albums.values().cloned().collect();
    match kind.as_str() {
        "random" => albums.shuffle(&mut rand::thread_rng()),
        "newest" => albums.sort_by_key(|a| std::cmp::Reverse(a.created())),
        "alphabeticalByName" => {
            albums.sort_by_key(|album| index::sort_name(&album.name));
        }
        "alphabeticalByArtist" => albums.sort_by_key(|album| {
            (
                index::sort_name(&album.artist),
                album.year(),
                index::sort_name(&album.name),
            )
        }),
        "frequent" | "recent" => {
            let mut scored: Vec<(Album, (i64, String))> = albums
                .into_iter()
                .map(|album| {
                    let plays = viewer.album_plays(&album);
                    (album, plays)
                })
                .filter(|(_, plays)| plays.0 != 0)
                .collect();
            if kind == "frequent" {
                scored.sort_by_key(|a| std::cmp::Reverse(a.1.0));
            } else {
                scored.sort_by(|a, b| b.1.1.cmp(&a.1.1));
            }
            albums = scored.into_iter().map(|(album, _)| album).collect();
        }
        "starred" => {
            albums.retain(|album| album_starred(viewer, &album.id));
            albums.sort_by_key(|album| index::sort_name(&album.name));
        }
        "highest" => {
            let mut scored: Vec<(Album, i64)> = albums
                .into_iter()
                .map(|album| {
                    let rating = album_rating(viewer, &album.id);
                    (album, rating)
                })
                .filter(|(_, rating)| *rating != 0)
                .collect();
            scored.sort_by_key(|a| std::cmp::Reverse(a.1));
            albums = scored.into_iter().map(|(album, _)| album).collect();
        }
        "byYear" => {
            let start = params.int("fromYear", 0)?;
            let end = params.int("toYear", 9999)?;
            let (low, high) = (start.min(end), start.max(end));
            albums.retain(|album| album.year() != 0 && album.year() >= low && album.year() <= high);
            albums.sort_by_key(|album| album.year());
            if start > end {
                albums.reverse();
            }
        }
        "byGenre" => {
            let genre = params.required("genre")?.to_lowercase();
            albums.retain(|album| {
                album
                    .genres()
                    .iter()
                    .any(|candidate| candidate.to_lowercase() == genre)
            });
            albums.sort_by_key(|album| index::sort_name(&album.name));
        }
        other => {
            return Err(SubsonicError::new(
                protocol::GENERIC,
                format!("Unknown list type: {other}"),
            ));
        }
    }
    let size = params.size("size", 10)?.max(0) as usize;
    let offset = params.int("offset", 0)?.max(0) as usize;
    Ok(albums.into_iter().skip(offset).take(size).collect())
}

/// Whether an album carries a star for this viewer.
fn album_starred(viewer: &Viewer, album_id: &str) -> bool {
    viewer
        .notes
        .get(&("album".to_string(), album_id.to_string()))
        .is_some_and(|note| !note.starred.is_empty())
}

/// An album's rating for this viewer, or `0`.
fn album_rating(viewer: &Viewer, album_id: &str) -> i64 {
    viewer
        .notes
        .get(&("album".to_string(), album_id.to_string()))
        .map(|note| note.rating)
        .unwrap_or(0)
}

async fn get_album_list(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let albums = album_list(call.params, &viewer.index, &viewer)?;
    if call.name == "getAlbumList2" {
        let list: Vec<Value> = albums
            .iter()
            .map(|album| viewer.album(album, false))
            .collect();
        Ok(json!({"albumList2": {"album": list}}))
    } else {
        let list: Vec<Value> = albums.iter().map(|album| viewer.album_dir(album)).collect();
        Ok(json!({"albumList": {"album": list}}))
    }
}

async fn get_random_songs(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let mut rows: Vec<SyncRow> = viewer.index.songs.values().cloned().collect();
    let genre = call.params.get("genre").to_lowercase();
    if !genre.is_empty() {
        rows.retain(|row| {
            index::genres_of(&row.genre)
                .iter()
                .any(|candidate| candidate.to_lowercase() == genre)
        });
    }
    let start = call.params.int("fromYear", 0)?;
    let end = call.params.int("toYear", 0)?;
    if start != 0 || end != 0 {
        rows.retain(|row| {
            let year = index::year_of(row);
            year != 0 && year >= start && year <= end.max(9999)
        });
    }
    let size = call.params.size("size", 10)?.max(0) as usize;
    rows.shuffle(&mut rand::thread_rng());
    rows.truncate(size);
    Ok(json!({"randomSongs": {"song": viewer.songs(&rows)}}))
}

async fn get_songs_by_genre(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let genre = call.params.required("genre")?;
    let viewer = call.viewer().await?;
    let mut rows = viewer.index.songs_in_genre(&genre);
    rows.sort_by(|a, b| {
        index::sort_name(&a.artist)
            .cmp(&index::sort_name(&b.artist))
            .then_with(|| a.album.cmp(&b.album))
            .then_with(|| a.track_number.cmp(&b.track_number))
    });
    let count = call.params.size("count", 10)?.max(0) as usize;
    let offset = call.params.int("offset", 0)?.max(0) as usize;
    let page: Vec<SyncRow> = rows.into_iter().skip(offset).take(count).collect();
    Ok(json!({"songsByGenre": {"song": viewer.songs(&page)}}))
}

async fn get_now_playing(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let now = Utc::now().timestamp() as f64;
    let mut entries: Vec<Value> = Vec::new();
    for item in service::now_playing() {
        let Some(row) = viewer.index.songs.get(&item.song_id) else {
            continue;
        };
        let mut song = viewer.song(row);
        if let Value::Object(map) = &mut song {
            map.insert("username".to_string(), json!(item.username));
            map.insert(
                "minutesAgo".to_string(),
                json!(((now - item.since) / 60.0).floor() as i64),
            );
            map.insert("playerId".to_string(), json!(player_id(&item.client)));
            map.insert("playerName".to_string(), json!(item.client));
        }
        entries.push(song);
    }
    Ok(json!({"nowPlaying": {"entry": entries}}))
}

/// A stable stand-in for Python's `abs(hash(client)) % 100000` (`_playerId`).
fn player_id(client: &str) -> i64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    client.hash(&mut hasher);
    (hasher.finish() % 100_000) as i64
}

async fn get_starred(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let mut songs: Vec<SyncRow> = index
        .songs
        .values()
        .filter(|row| viewer.liked.contains_key(&row.file))
        .cloned()
        .collect();
    songs.sort_by(|a, b| viewer.liked[&b.file].cmp(&viewer.liked[&a.file]));
    let albums: Vec<Album> = index
        .albums
        .values()
        .filter(|album| album_starred(&viewer, &album.id))
        .cloned()
        .collect();
    let artists: Vec<Artist> = index
        .sorted_artists()
        .into_iter()
        .filter(|artist| {
            viewer
                .notes
                .get(&("artist".to_string(), artist.id.clone()))
                .is_some_and(|note| !note.starred.is_empty())
        })
        .collect();

    if call.name == "getStarred2" {
        Ok(json!({
            "starred2": {
                "artist": artists.iter().map(|artist| viewer.artist(artist, false)).collect::<Vec<_>>(),
                "album": albums.iter().map(|album| viewer.album(album, false)).collect::<Vec<_>>(),
                "song": viewer.songs(&songs),
            }
        }))
    } else {
        Ok(json!({
            "starred": {
                "artist": artists.iter().map(|artist| viewer.artist_entry(artist)).collect::<Vec<_>>(),
                "album": albums.iter().map(|album| viewer.album_dir(album)).collect::<Vec<_>>(),
                "song": viewer.songs(&songs),
            }
        }))
    }
}

// ── Searching ─────────────────────────────────────────────────────────────

/// Up to `count` YouTube Music songs for `query` (`_search_online`), an empty
/// list when the search fails. The hits are remembered so `stream`/`download`
/// can resolve their `yt-` ids (`service.remember_online`).
async fn search_online(query: &str, count: usize) -> Vec<Song> {
    let songs = providers::search_songs(&InnerTubeSearch::new(), query, count.max(10)).await;
    service::remember_online(&songs);
    songs
}

/// Up to [`ONLINE_RESULTS`] YouTube Music songs for `query` that the library
/// doesn't already have, matched by artist and title (`_online_children`).
async fn online_children(
    index: &LibraryIndex,
    library_songs: &[SyncRow],
    query: &str,
) -> Vec<Value> {
    let known: HashSet<String> = library_songs
        .iter()
        .map(|row| catalog::song_key(&row.artist, &row.title))
        .collect();
    let artist_ids: HashSet<String> = index.artists.keys().cloned().collect();
    let mut children: Vec<Value> = Vec::new();
    for song in search_online(query, ONLINE_RESULTS).await {
        let Some(child) = views::online_song(&song, Some(&artist_ids)) else {
            continue;
        };
        let first_artist = song.artists.first().map(String::as_str).unwrap_or("");
        if known.contains(&catalog::song_key(first_artist, &song.name)) {
            continue;
        }
        children.push(child);
        if children.len() >= ONLINE_RESULTS {
            break;
        }
    }
    children
}

async fn search(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let query = call.params.get("query");
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let (artists, albums, songs) = index.search(query);

    let artist_count = call.params.size("artistCount", 20)?.max(0) as usize;
    let artist_offset = call.params.int("artistOffset", 0)?.max(0) as usize;
    let album_count = call.params.size("albumCount", 20)?.max(0) as usize;
    let album_offset = call.params.int("albumOffset", 0)?.max(0) as usize;
    let song_count = call.params.size("songCount", 20)?.max(0) as usize;
    let song_offset = call.params.int("songOffset", 0)?.max(0) as usize;

    let artist_page: Vec<Artist> = artists
        .into_iter()
        .skip(artist_offset)
        .take(artist_count)
        .collect();
    let album_page: Vec<Album> = albums
        .into_iter()
        .skip(album_offset)
        .take(album_count)
        .collect();
    let song_page: Vec<SyncRow> = songs
        .iter()
        .skip(song_offset)
        .take(song_count)
        .cloned()
        .collect();
    let mut songs_out = viewer.songs(&song_page);
    // On the first page of a typed query, append the songs YouTube Music has
    // that the library doesn't, after the library's own matches (`_search`).
    let text = query.trim().trim_matches('"').trim();
    if !text.is_empty() && song_offset == 0 && song_count > 0 && online_allowed(call.state) {
        songs_out.extend(online_children(index, &songs, text).await);
    }

    if call.name == "search3" {
        Ok(json!({
            "searchResult3": {
                "artist": artist_page.iter().map(|artist| viewer.artist(artist, false)).collect::<Vec<_>>(),
                "album": album_page.iter().map(|album| viewer.album(album, false)).collect::<Vec<_>>(),
                "song": songs_out,
            }
        }))
    } else {
        Ok(json!({
            "searchResult2": {
                "artist": artist_page.iter().map(|artist| viewer.artist_entry(artist)).collect::<Vec<_>>(),
                "album": album_page.iter().map(|album| viewer.album_dir(album)).collect::<Vec<_>>(),
                "song": songs_out,
            }
        }))
    }
}

async fn search_legacy(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let mut words: Vec<String> = Vec::new();
    for name in ["any", "title", "artist", "album"] {
        let value = call.params.get(name);
        if !value.is_empty() {
            words.push(value.to_string());
        }
    }
    let query = words.join(" ");
    let viewer = call.viewer().await?;
    let (_artists, _albums, songs) = viewer.index.search(&query);
    let count = call.params.size("count", 20)?.max(0) as usize;
    let offset = call.params.int("offset", 0)?.max(0) as usize;
    let page: Vec<SyncRow> = songs.iter().skip(offset).take(count).cloned().collect();
    Ok(json!({
        "searchResult": {
            "offset": offset,
            "totalHits": songs.len(),
            "match": viewer.songs(&page),
        }
    }))
}

// ── Annotation ────────────────────────────────────────────────────────────

/// Like or unlike a library file for the asking account (`apply_like`).
///
/// The heart is the same one the web app's Library page shows: this delegates
/// to the shared route, so starring a song also rewrites the liked playlist and
/// tells the pages (`_sync_liked_playlist`, `announce_likes`).
async fn apply_like(
    state: &AppState,
    user_id: i64,
    stored: &str,
    liked: bool,
) -> Result<(), SubsonicError> {
    crate::routes::likes::apply_like(state, stored, liked, user_id)
        .await
        .map(|_| ())
        .map_err(|err| match err {
            ApiError::NotFound(_) => protocol::not_found("File"),
            other => SubsonicError::new(protocol::GENERIC, other.to_string()),
        })
}

/// Star or unstar an album or an artist (`_note_star`).
async fn note_star(
    call: &Call<'_>,
    kind: &str,
    item_id: &str,
    starred: bool,
) -> Result<(), SubsonicError> {
    let store = &call.state.stores.subsonic_annotations;
    let user_id = call.user_id();
    if starred {
        store.star(user_id, kind, item_id).await
    } else {
        store.unstar(user_id, kind, item_id).await
    }
    .map_err(store_error)
}

/// Queue a remembered YouTube Music track for download and like it for the
/// asking account once it is stored (`_download_online`).
///
/// The download runs in the background — the star call answers at once — and
/// the file is liked when it lands, mirroring the app: starring a song found
/// online is how it gets into the library. An account out of space is refused
/// before anything is resolved (`quota.ensure_storage_quota`); the `507` reaches
/// the app as the Subsonic `GENERIC` error, like `_respond`'s `HTTPException`
/// mapping.
async fn download_online(call: &Call<'_>, video_id: &str) -> Result<(), SubsonicError> {
    if !online_allowed(call.state) {
        return Err(protocol::not_found("Song"));
    }
    let video_id =
        stream_player::clean_video_id(video_id).map_err(|_| protocol::not_found("Song"))?;
    ensure_storage_quota(&QuotaContext::from_state(call.state), call.principal)
        .await
        .map_err(|err| SubsonicError::new(protocol::GENERIC, err.to_string()))?;
    let url = format!("https://music.youtube.com/watch?v={video_id}");
    let hints = service::online_song(&video_id)
        .map(|song| {
            json!({
                "name": song.name,
                "artists": song.artists,
                "album_name": song.album_name,
                "cover_url": song.cover_url,
                "duration": song.duration,
            })
        })
        .unwrap_or(Value::Null);
    let mut song = downloads::resolve_song(&url, &hints)
        .await
        .map_err(|err| SubsonicError::new(protocol::GENERIC, err.to_string()))?;
    downloads::mark_queued_by(&mut song, "app", "", "");
    let user_id = call.user_id();
    let job_id = call.state.downloads.register(&song, STATUS_QUEUED, user_id);
    let mut job = DownloadJob::new(job_id, song.clone());
    if user_id != 0 {
        job.user_ids = vec![user_id];
    }
    let summary = downloads::song_label(&song).unwrap_or_else(|| url.clone());
    activity_service::log_activity(
        &call.state.stores,
        call.headers,
        Some(call.principal),
        call.ip,
        "download",
        &summary,
        Some(json!({ "url": url, "via": "subsonic" })),
    )
    .await;

    let state = call.state.clone();
    tokio::spawn(async move {
        if let Ok(JobOutcome::Completed { filename, .. } | JobOutcome::Skipped { filename, .. }) =
            state.queue.run_now(job, false).await
        {
            let _ = apply_like(&state, user_id, &filename, true).await;
        }
    });
    Ok(())
}

async fn star(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let starred = call.name == "star";
    let index = call.index().await?;
    for song_id in call.params.all("id") {
        if let Some(video_id) = song_id.strip_prefix(index::ONLINE_PREFIX) {
            // Starring a song found online queues it for download (`_star`).
            if starred {
                download_online(call, video_id).await?;
            }
            continue;
        }
        if song_id.starts_with(index::ALBUM_PREFIX) && index.albums.contains_key(&song_id) {
            note_star(call, "album", &song_id, starred).await?;
        } else if song_id.starts_with(index::ARTIST_PREFIX) {
            note_star(call, "artist", &song_id, starred).await?;
        } else {
            let row = index
                .songs
                .get(&song_id)
                .ok_or_else(|| protocol::not_found("Song"))?;
            apply_like(call.state, call.user_id(), &row.file, starred).await?;
        }
    }
    for album_id in call.params.all("albumId") {
        note_star(call, "album", &album_id, starred).await?;
    }
    for artist_id in call.params.all("artistId") {
        note_star(call, "artist", &artist_id, starred).await?;
    }
    Ok(json!({}))
}

async fn set_rating(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let item_id = call.params.required("id")?;
    let rating = call.params.int("rating", -1)?;
    if !(0..=5).contains(&rating) {
        return Err(SubsonicError::new(
            protocol::GENERIC,
            "rating must be 0 to 5",
        ));
    }
    let index = call.index().await?;
    let kind = if index.songs.contains_key(&item_id) {
        "song"
    } else if index.albums.contains_key(&item_id) {
        "album"
    } else if item_id.starts_with(index::ARTIST_PREFIX) {
        "artist"
    } else {
        return Err(protocol::not_found("Item"));
    };
    call.state
        .stores
        .subsonic_annotations
        .set_rating(call.user_id(), kind, &item_id, rating)
        .await
        .map_err(store_error)?;
    Ok(json!({}))
}

/// An epoch-millisecond string as a moment, or `None` (`scrobble`).
fn when_from_ms(text: &str) -> Option<DateTime<Utc>> {
    let millis: i64 = text.trim().parse().ok()?;
    DateTime::from_timestamp(
        millis.div_euclid(1000),
        (millis.rem_euclid(1000) * 1_000_000) as u32,
    )
}

async fn scrobble(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let ids = call.params.all("id");
    if ids.is_empty() {
        return Err(protocol::missing("id"));
    }
    let times = call.params.all("time");
    let submission = call.params.bool("submission", true);
    let index = call.index().await?;
    for (position, song_id) in ids.iter().enumerate() {
        let row = index.songs.get(song_id);
        let online = if row.is_none() {
            song_id
                .strip_prefix(index::ONLINE_PREFIX)
                .and_then(service::online_song)
        } else {
            None
        };
        if row.is_none() && online.is_none() {
            continue;
        }
        let duration = match row {
            Some(row) => row.duration,
            None => online
                .as_ref()
                .map(|song| song.duration as f64)
                .unwrap_or(0.0),
        };
        if !submission {
            service::note_now_playing(
                call.user_id(),
                &call.principal.username,
                song_id,
                &call.client(),
                duration,
            );
            continue;
        }
        let when = times.get(position).and_then(|text| when_from_ms(text));
        let played = when.unwrap_or_else(Utc::now);
        let play_id = format!("subsonic:{}:{}", song_id, played.timestamp());
        let artist = match row {
            Some(_) => index
                .album_of
                .get(song_id)
                .and_then(|album_id| index.albums.get(album_id))
                .map(|album| album.artist.clone())
                .unwrap_or_default(),
            None => online
                .as_ref()
                .and_then(|song| song.artists.first().cloned())
                .unwrap_or_default(),
        };
        let play = match row {
            Some(row) => service::PlayRequest {
                title: &row.title,
                artist: &artist,
                album: &row.album,
                genre: &row.genre,
                duration,
                when,
                play_id: &play_id,
            },
            None => {
                let song = online.as_ref().expect("checked above");
                service::PlayRequest {
                    title: &song.name,
                    artist: &artist,
                    album: &song.album_name,
                    genre: "",
                    duration,
                    when,
                    play_id: &play_id,
                }
            }
        };
        service::record_play(call.state, call.user_id(), play).await?;
    }
    Ok(json!({}))
}

// ── Playlists ─────────────────────────────────────────────────────────────

/// The playlists the account may open (`getPlaylists`).
async fn get_playlists(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let wanted = call.params.get("username");
    if !wanted.is_empty()
        && !wanted.eq_ignore_ascii_case(&call.principal.username)
        && !call.principal.is_admin()
    {
        return Err(SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "Only your own playlists",
        ));
    }
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let found = service::playlists(call.state, call.principal, index).await?;
    let list: Vec<Value> = found
        .iter()
        .map(|playlist| playlist_value(playlist, index, &viewer, false))
        .collect();
    Ok(json!({ "playlists": { "playlist": list } }))
}

/// One playlist, its songs included (`getPlaylist`).
async fn get_playlist(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let id = call.params.required("id")?;
    let found = service::find_playlist(call.state, call.principal, index, &id).await?;
    Ok(json!({ "playlist": playlist_value(&found, index, &viewer, true) }))
}

/// A playlist as a Subsonic `Playlist` (`_playlist`).
fn playlist_value(
    found: &FoundPlaylist,
    index: &LibraryIndex,
    viewer: &Viewer,
    entries: bool,
) -> Value {
    let entry = &found.entry;
    let rows: Vec<SyncRow> = found
        .song_ids
        .iter()
        .filter_map(|id| index.songs.get(id))
        .cloned()
        .collect();
    let added: Vec<i64> = rows
        .iter()
        .filter(|row| row.added != 0)
        .map(|row| row.added)
        .collect();
    let mine = entry.get("mine").and_then(Value::as_bool).unwrap_or(true);
    let can_edit = entry
        .get("can_edit_tracks")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let editable = entry
        .get("manual")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && (mine || can_edit);
    let display = entry
        .get("display_name")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .or_else(|| entry.get("name").and_then(Value::as_str))
        .unwrap_or("");
    let duration: i64 = rows.iter().map(|row| row.duration).sum::<f64>() as i64;
    let has_cover = entry
        .get("cover")
        .and_then(Value::as_str)
        .is_some_and(|cover| !cover.is_empty())
        || rows.iter().any(|row| row.has_cover);
    let mut out = json!({
        "id": found.id,
        "name": display,
        "comment": "",
        "owner": entry.get("owner").and_then(Value::as_str).unwrap_or(""),
        "public": entry.get("visibility").and_then(Value::as_str) == Some("public"),
        "songCount": rows.len(),
        "duration": duration,
        "created": views::iso_from_epoch(added.iter().min().copied().unwrap_or(0)),
        "changed": views::iso_from_epoch(added.iter().max().copied().unwrap_or(0)),
        "readonly": !editable,
    });
    if has_cover {
        out["coverArt"] = json!(found.id);
    }
    if entries {
        out["entry"] = json!(viewer.songs(&rows));
    }
    out
}

/// A new Library playlist (`name`), or — with `playlistId` — an existing one's
/// songs replaced by `songId` (`createPlaylist`).
async fn create_playlist(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let index = call.index().await?;
    let files = files_for(&index, &call.params.all("songId"))?;
    let playlist_id = call.params.get("playlistId");
    let name: String;
    let visibility: String;
    if !playlist_id.is_empty() {
        let found = service::find_playlist(call.state, call.principal, &index, playlist_id).await?;
        editable(&found, false)?;
        let entry_name = entry_name(&found.entry);
        visibility = entry_visibility(&found.entry);
        let current: Vec<String> = found
            .song_ids
            .iter()
            .filter_map(|id| index.songs.get(id))
            .map(|row| row.file.clone())
            .collect();
        if !current.is_empty() {
            let unique = dedup_preserving(current);
            edit_playlist(call, &entry_name, &[], &unique, &[]).await?;
        }
        if !files.is_empty() {
            edit_playlist(call, &entry_name, &files, &[], &[]).await?;
        }
        name = entry_name;
    } else {
        let raw = call.params.required("name")?;
        let created = playlists::create_named(call.state, call.principal, raw.trim())
            .await
            .map_err(api_error)?;
        name = created
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(raw.trim())
            .to_string();
        visibility = "private".to_string();
        if !files.is_empty() {
            edit_playlist(call, &name, &files, &[], &[]).await?;
        }
    }
    after_playlist_change(call.state, &visibility).await?;
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let id = index::playlist_id_for(&name);
    let found = service::find_playlist(call.state, call.principal, index, &id).await?;
    Ok(json!({ "playlist": playlist_value(&found, index, &viewer, true) }))
}

/// Rename, add and take songs off a Library playlist, and set its
/// Public/Private state (`updatePlaylist`).
async fn update_playlist(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let index = call.index().await?;
    let id = call.params.required("playlistId")?;
    let found = service::find_playlist(call.state, call.principal, &index, &id).await?;
    let new_name = call.params.get("name").trim().to_string();
    editable(&found, !new_name.is_empty())?;
    let entry_name = entry_name(&found.entry);
    let mut visibility = entry_visibility(&found.entry);
    // `RG-SUB-01`: the client's Public/Private toggle sends `public` here and
    // the original ignored it, so a "make public" never reached another user.
    // Write the *same authoritative* visibility the native
    // `PUT /api/library/playlists/visibility` writes (`DEV-16`); owner-only.
    if call.params.has("public") {
        let public = call.params.bool("public", false);
        playlists::set_public(call.state, call.principal, &entry_name, public)
            .await
            .map_err(api_error)?;
        visibility = if public { "public" } else { "private" }.to_string();
    }
    let to_add = files_for(&index, &call.params.all("songIdToAdd"))?;
    let visible: Vec<String> = found
        .song_ids
        .iter()
        .filter_map(|song| index.songs.get(song))
        .map(|row| row.file.clone())
        .collect();
    let mut refs: Vec<(String, usize)> = Vec::new();
    for raw in call.params.all("songIndexToRemove") {
        let Ok(position) = raw.parse::<usize>() else {
            continue;
        };
        if position >= visible.len() {
            continue;
        }
        let file = visible[position].clone();
        let occurrence = visible[..position]
            .iter()
            .filter(|other| other.as_str() == file.as_str())
            .count();
        refs.push((file, occurrence));
    }
    if !refs.is_empty() {
        edit_playlist(call, &entry_name, &[], &[], &refs).await?;
    }
    if !to_add.is_empty() {
        edit_playlist(call, &entry_name, &to_add, &[], &[]).await?;
    }
    if !new_name.is_empty() && new_name != entry_name {
        playlists::rename_named(call.state, call.principal, &entry_name, &new_name)
            .await
            .map_err(api_error)?;
    }
    after_playlist_change(call.state, &visibility).await?;
    Ok(json!({}))
}

/// Remove a Library playlist, the audio kept (`deletePlaylist`).
///
/// Owner-only (`DEV-17`): a **non-owner's** delete is downgraded to a **leave**
/// — the playlist drops from their list only, attributed through an activity
/// entry, never touching the owner's copy or its visibility (`RG-SUB-10`,
/// `RG-SUB-11`), because a client that sees a shared playlist offers the same
/// delete action a sharee must not really have.
async fn delete_playlist(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let index = call.index().await?;
    let id = call.params.required("id")?;
    let found = service::find_playlist(call.state, call.principal, &index, &id).await?;
    let name = entry_name(&found.entry);
    let manual = found
        .entry
        .get("manual")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !manual || is_liked_playlist(&name) {
        return Err(SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "Only a playlist made in the Library can be changed",
        ));
    }
    let mine = found
        .entry
        .get("mine")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if mine {
        playlists::delete_named(call.state, call.principal, &name)
            .await
            .map_err(api_error)?;
    } else {
        playlists::leave_named(call.state, call.principal, &name, call.headers, call.ip)
            .await
            .map_err(api_error)?;
    }
    service::refresh(call.state, true).await?;
    Ok(json!({}))
}

// ── Shares ────────────────────────────────────────────────────────────────

/// The caller's shares (`getShares`).
///
/// Downtify has no anonymous share-link page, so a Subsonic **share** is mapped
/// onto the app's own sharing store (`DEV-16`): a share is a playlist the caller
/// **owns** and has made **public**. The `url` is the app's playlist page, so a
/// Downtify user who opens a copied link lands on the playlist.
async fn get_shares(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let found = service::playlists(call.state, call.principal, index).await?;
    let base = request_base(call);
    let list: Vec<Value> = found
        .iter()
        .filter(|playlist| is_owned_public(&playlist.entry))
        .map(|playlist| share_value(playlist, index, &viewer, &base))
        .collect();
    Ok(json!({ "shares": { "share": list } }))
}

/// Make the caller's playlist(s) public and return them as shares
/// (`createShare`).
///
/// `id` may repeat. Only a Library playlist the caller owns can be shared here
/// (a bare song has no Downtify "share"); the visibility write goes through the
/// **authoritative** store (`DEV-16`), so a share made from a client is exactly
/// what the web surface and every other client read. `description`/`expires` are
/// accepted for wire compatibility but carry no state (a Downtify share is the
/// playlist itself).
async fn create_share(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let ids = call.params.all("id");
    if ids.is_empty() {
        return Err(protocol::missing("id"));
    }
    let index = call.index().await?;
    let mut names: Vec<String> = Vec::new();
    for id in &ids {
        let found = service::find_playlist(call.state, call.principal, &index, id).await?;
        let name = entry_name(&found.entry);
        let manual = found
            .entry
            .get("manual")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !manual {
            return Err(SubsonicError::new(
                protocol::NOT_AUTHORIZED,
                "Only a playlist made in the Library can be shared",
            ));
        }
        playlists::set_public(call.state, call.principal, &name, true)
            .await
            .map_err(api_error)?;
        names.push(name);
    }
    service::refresh(call.state, true).await?;
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let base = request_base(call);
    let found = service::playlists(call.state, call.principal, index).await?;
    let list: Vec<Value> = found
        .iter()
        .filter(|playlist| names.contains(&entry_name(&playlist.entry)))
        .map(|playlist| share_value(playlist, index, &viewer, &base))
        .collect();
    Ok(json!({ "shares": { "share": list } }))
}

/// Acknowledge an edit (`updateShare`).
///
/// A Downtify share carries no `description`/`expires` of its own — it *is* a
/// public playlist — so there is nothing to store; the call succeeds when `id`
/// names a share the caller owns and is a clear error otherwise.
async fn update_share(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let id = call.params.required("id")?;
    ensure_share(call, &id).await?;
    Ok(json!({}))
}

/// Stop sharing a playlist (`deleteShare`).
///
/// The share's `id` is the playlist's Subsonic id, so this is the owner making
/// the playlist **private** again through the authoritative store (`DEV-16`).
async fn delete_share(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let index = call.index().await?;
    let id = call.params.required("id")?;
    let found = service::find_playlist(call.state, call.principal, &index, &id).await?;
    let name = entry_name(&found.entry);
    playlists::set_public(call.state, call.principal, &name, false)
        .await
        .map_err(api_error)?;
    service::refresh(call.state, true).await?;
    Ok(json!({}))
}

/// Refuse an `id` that is not one of the caller's shares (`updateShare`).
async fn ensure_share(call: &Call<'_>, id: &str) -> Result<(), SubsonicError> {
    let viewer = call.viewer().await?;
    let found = service::playlists(call.state, call.principal, &viewer.index).await?;
    found
        .iter()
        .any(|playlist| playlist.id == id && is_owned_public(&playlist.entry))
        .then_some(())
        .ok_or_else(|| protocol::not_found("Share"))
}

/// A public playlist as a Subsonic `Share` (`_share`).
fn share_value(found: &FoundPlaylist, index: &LibraryIndex, viewer: &Viewer, base: &str) -> Value {
    let entry = &found.entry;
    let rows: Vec<SyncRow> = found
        .song_ids
        .iter()
        .filter_map(|id| index.songs.get(id))
        .cloned()
        .collect();
    let name = entry
        .get("display_name")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .or_else(|| entry.get("name").and_then(Value::as_str))
        .unwrap_or("");
    let added: Vec<i64> = rows
        .iter()
        .filter(|row| row.added != 0)
        .map(|row| row.added)
        .collect();
    let created = views::iso_from_epoch(added.iter().min().copied().unwrap_or(0));
    let url = format!(
        "{base}/library/playlist?name={}",
        utf8_percent_encode(name, NON_ALPHANUMERIC)
    );
    json!({
        "id": found.id,
        "url": url,
        "description": name,
        "username": entry.get("owner").and_then(Value::as_str).unwrap_or(""),
        "created": created,
        "visitCount": 0,
        "entry": viewer.songs(&rows),
    })
}

/// Whether a listing row is a playlist the caller owns and has made public
/// (`private`/`shared`/`public`, `DEV-16`).
fn is_owned_public(entry: &Value) -> bool {
    let mine = entry.get("mine").and_then(Value::as_bool).unwrap_or(true);
    mine && entry.get("visibility").and_then(Value::as_str) == Some("public")
}

/// The server's origin (`scheme://host`) as this request reached it, for the
/// share `url` — `Host`, upgraded by `X-Forwarded-Proto` behind a proxy.
fn request_base(call: &Call<'_>) -> String {
    let proto = call
        .headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("http");
    let host = call
        .headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or("localhost");
    format!("{proto}://{host}")
}

/// Refuse a playlist that cannot be changed (`_editable`).
fn editable(found: &FoundPlaylist, manage: bool) -> Result<(), SubsonicError> {
    let entry = &found.entry;
    let manual = entry
        .get("manual")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !manual || is_liked_playlist(&entry_name(entry)) {
        return Err(SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "Only a playlist made in the Library can be changed",
        ));
    }
    let mine = entry.get("mine").and_then(Value::as_bool).unwrap_or(true);
    if manage && !mine {
        return Err(SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "Only its owner can do that",
        ));
    }
    let can_edit = entry
        .get("can_edit_tracks")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !mine && !can_edit {
        return Err(SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "Only an editor can change this playlist",
        ));
    }
    Ok(())
}

/// Add and remove songs on a Library playlist by name, repeats allowed
/// (`_edit`).
async fn edit_playlist(
    call: &Call<'_>,
    name: &str,
    add: &[String],
    remove: &[String],
    remove_entries: &[(String, usize)],
) -> Result<(), SubsonicError> {
    playlists::edit_named(
        call.state,
        call.principal,
        name,
        add,
        remove,
        remove_entries,
        true,
    )
    .await
    .map_err(api_error)?;
    Ok(())
}

/// Re-scan the folder after a playlist change and tell the pages when it is
/// shared (`_after_playlist_change`).
async fn after_playlist_change(state: &AppState, visibility: &str) -> Result<(), SubsonicError> {
    service::refresh(state, true).await?;
    if visibility != "private" {
        state.hub.send_all(&crate::ws::playlists_changed_frame());
    }
    Ok(())
}

/// The stored files of *song_ids*, every one of which must be in the index
/// (`_files_for`).
fn files_for(index: &LibraryIndex, song_ids: &[String]) -> Result<Vec<String>, SubsonicError> {
    let mut files = Vec::new();
    for song_id in song_ids {
        let Some(row) = index.songs.get(song_id) else {
            return Err(protocol::not_found(&format!("Song {song_id}")));
        };
        files.push(row.file.clone());
    }
    Ok(files)
}

/// A listing row's `name`.
fn entry_name(entry: &Value) -> String {
    entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// A listing row's `visibility` (`private` when it doesn't say).
fn entry_visibility(entry: &Value) -> String {
    entry
        .get("visibility")
        .and_then(Value::as_str)
        .unwrap_or("private")
        .to_string()
}

/// *items* with repeats dropped, first occurrence kept
/// (`list(dict.fromkeys(...))`).
fn dedup_preserving(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

/// An API failure as the Subsonic error an app expects (`_edit`).
fn api_error(error: ApiError) -> SubsonicError {
    match error {
        ApiError::NotFound(message) => SubsonicError::new(protocol::NOT_FOUND, message),
        ApiError::Forbidden(message) => SubsonicError::new(protocol::NOT_AUTHORIZED, message),
        other => SubsonicError::new(protocol::GENERIC, other.to_string()),
    }
}

// ── The play queue ────────────────────────────────────────────────────────

async fn get_play_queue(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let saved = call
        .state
        .stores
        .subsonic_annotations
        .queue(call.user_id())
        .await
        .map_err(store_error)?;
    let Some(saved) = saved else {
        return Ok(json!({}));
    };
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let rows: Vec<SyncRow> = saved
        .ids
        .iter()
        .filter_map(|id| index.songs.get(id))
        .cloned()
        .collect();
    if rows.is_empty() {
        return Ok(json!({}));
    }
    let current = if index.songs.contains_key(&saved.current) {
        saved.current.clone()
    } else {
        rows[0].id.clone()
    };
    Ok(json!({
        "playQueue": {
            "current": current,
            "position": saved.position_ms,
            "username": call.principal.username,
            "changed": views::iso(&saved.changed_at),
            "changedBy": saved.changed_by,
            "entry": viewer.songs(&rows),
        }
    }))
}

async fn save_play_queue(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let ids: Vec<String> = call
        .params
        .all("id")
        .into_iter()
        .filter(|id| !id.starts_with(index::ONLINE_PREFIX))
        .collect();
    let position = call.params.int("position", 0)?.max(0);
    call.state
        .stores
        .subsonic_annotations
        .save_queue(
            call.user_id(),
            &ids,
            call.params.get("current"),
            position,
            &call.client(),
        )
        .await
        .map_err(store_error)?;
    Ok(json!({}))
}

/// `getPlayQueueByIndex`: the saved play queue with the playing track named by
/// its **index** into the entry list (`currentIndex`), the OpenSubsonic
/// `playQueueByIndex` shape (`RG-SUB-04`).
async fn get_play_queue_by_index(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let saved = call
        .state
        .stores
        .subsonic_annotations
        .queue(call.user_id())
        .await
        .map_err(store_error)?;
    let Some(saved) = saved else {
        return Ok(json!({}));
    };
    let viewer = call.viewer().await?;
    let index = &viewer.index;
    let rows: Vec<SyncRow> = saved
        .ids
        .iter()
        .filter_map(|id| index.songs.get(id))
        .cloned()
        .collect();
    if rows.is_empty() {
        return Ok(json!({}));
    }
    let current = if index.songs.contains_key(&saved.current) {
        saved.current.clone()
    } else {
        rows[0].id.clone()
    };
    let current_index = rows.iter().position(|row| row.id == current).unwrap_or(0);
    Ok(json!({
        "playQueueByIndex": {
            "currentIndex": current_index,
            "position": saved.position_ms,
            "username": call.principal.username,
            "changed": views::iso(&saved.changed_at),
            "changedBy": saved.changed_by,
            "entry": viewer.songs(&rows),
        }
    }))
}

/// `savePlayQueueByIndex`: save the play queue with the playing track named by
/// `currentIndex`, the OpenSubsonic `playQueueByIndex` shape (`RG-SUB-04`).
async fn save_play_queue_by_index(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let raw = call.params.all("id");
    // The index is into the client's own queue (online ids included), so resolve
    // it before the online ids are dropped from what is stored.
    let index = call.params.int("currentIndex", 0)?.max(0) as usize;
    let current = raw.get(index).cloned().unwrap_or_default();
    let ids: Vec<String> = raw
        .into_iter()
        .filter(|id| !id.starts_with(index::ONLINE_PREFIX))
        .collect();
    let position = call.params.int("position", 0)?.max(0);
    call.state
        .stores
        .subsonic_annotations
        .save_queue(call.user_id(), &ids, &current, position, &call.client())
        .await
        .map_err(store_error)?;
    Ok(json!({}))
}

// ── Users ─────────────────────────────────────────────────────────────────

/// A Subsonic user view (`_user`). The `false` roles are the values the legacy
/// build reports (`downtify/web/routes/subsonic.py:1672` `podcastRole`, `:1676`
/// `videoConversionRole`, plus `commentRole`/`jukeboxRole`/`shareRole`):
/// Downtify has no Subsonic podcast, music-video, comment, jukebox or share
/// surface, so they are parity values rather than unfinished stubs.
fn user_view(user: &PublicUser) -> Value {
    let admin = user.role == ROLE_ADMIN;
    json!({
        "username": user.username,
        "email": "",
        "scrobblingEnabled": true,
        "adminRole": admin,
        "settingsRole": admin,
        "downloadRole": true,
        "uploadRole": false,
        "playlistRole": true,
        "coverArtRole": admin,
        "commentRole": false,
        "podcastRole": false,
        "streamRole": true,
        "jukeboxRole": false,
        "shareRole": false,
        "videoConversionRole": false,
        "folder": [MUSIC_FOLDER_ID],
    })
}

async fn get_user(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let asked = call.params.get("username");
    let wanted = if asked.is_empty() {
        call.principal.username.clone()
    } else {
        asked.to_string()
    };
    if !wanted.eq_ignore_ascii_case(&call.principal.username) && !call.principal.is_admin() {
        return Err(SubsonicError::new(
            protocol::NOT_AUTHORIZED,
            "Only your own account",
        ));
    }
    match call.state.stores.auth.by_username(&wanted).await {
        Ok(Some(user)) => Ok(json!({"user": user_view(&user)})),
        Ok(None) => Err(protocol::not_found("User")),
        Err(error) => Err(store_error(error)),
    }
}

async fn get_users(call: &Call<'_>) -> Result<Value, SubsonicError> {
    if !call.principal.is_admin() {
        return Err(SubsonicError::new(protocol::NOT_AUTHORIZED, "Admins only"));
    }
    match call.state.stores.auth.list().await {
        Ok(users) => {
            let views: Vec<Value> = users.iter().map(user_view).collect();
            Ok(json!({"users": {"user": views}}))
        }
        Err(error) => Err(store_error(error)),
    }
}

/// A store failure is logged and answered as the Subsonic `GENERIC` error.
fn store_error(error: impl std::fmt::Display) -> SubsonicError {
    tracing::error!(error = %error, "subsonic store call failed");
    SubsonicError::new(protocol::GENERIC, "Server error")
}

// ── Media ─────────────────────────────────────────────────────────────────

/// The configured stream duration bound (`0` streams everything).
fn max_track_duration_seconds(state: &AppState) -> u64 {
    state
        .settings
        .get("max_track_duration_seconds")
        .and_then(|value| value.as_u64())
        .unwrap_or(stream_player::MAX_TRACK_DURATION_SECONDS)
}

/// Whether an online (YouTube Music) fetch is allowed (`_online_allowed`).
fn online_allowed(state: &AppState) -> bool {
    service::online_search_enabled(state) && !library_only::enabled(&state.settings)
}

/// The stored path's extension, lower case, dot included (`.mp3`).
fn suffix_of(file: &str) -> String {
    std::path::Path::new(file)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{}", ext.to_lowercase()))
        .unwrap_or_default()
}

/// The format and bitrate to transcode to, or `None` for the file as it is
/// (`_transcode_target`).
fn transcode_target(
    params: &Params,
    row: &SyncRow,
) -> Result<Option<(String, u64)>, SubsonicError> {
    let mut fmt = params.get("format").trim().to_lowercase();
    let max_kbps = params.int("maxBitRate", 0)?.max(0);
    if fmt == "raw" {
        return Ok(None);
    }
    if fmt == "m4a" {
        fmt = "aac".to_string();
    }
    if !fmt.is_empty() && transcode::format(&fmt).is_none() {
        return Ok(None);
    }
    if fmt.is_empty() && max_kbps == 0 {
        return Ok(None);
    }
    let kbps = match transcode::normalize_bitrate(max_kbps) {
        0 => 192,
        value => value,
    };
    if transcode::serve_original(&row.codec, row.bitrate, kbps) {
        let same = transcode::format(&fmt).is_some_and(|f| f.extension == suffix_of(&row.file));
        if fmt.is_empty() || same {
            return Ok(None);
        }
    }
    let target = if fmt.is_empty() {
        "mp3".to_string()
    } else {
        fmt
    };
    Ok(Some((target, kbps)))
}

/// `stream`: the audio file, transcoded when asked for.
async fn stream(call: &Call<'_>, request: Request) -> Result<Response, SubsonicError> {
    let song_id = call.params.required("id")?;
    if let Some(video_id) = song_id.strip_prefix(index::ONLINE_PREFIX) {
        return stream_online(call, video_id, request).await;
    }
    let row = call.song_row(&song_id).await?;
    let full = service::song_file(call.state, &row)?;
    let target = transcode_target(call.params, &row)?;
    if let Some((fmt, kbps)) = target
        && let Some(transcoder) = call.state.transcoder.as_ref()
        && transcoder.available()
    {
        let path = transcoder
            .get(&full, &fmt, kbps)
            .await
            .map_err(|err| SubsonicError::new(protocol::GENERIC, err.detail()))?;
        let media = transcode::format(&fmt)
            .map(|f| f.media_type)
            .unwrap_or("application/octet-stream");
        return file_response(path, media, Some(STREAM_CACHE), None, request).await;
    }
    let media = views::content_type(&suffix_of(&row.file));
    file_response(full, &media, Some(STREAM_CACHE), None, request).await
}

/// `_stream_online`: play a remembered YouTube Music track by its video id.
async fn stream_online(
    call: &Call<'_>,
    video_id: &str,
    request: Request,
) -> Result<Response, SubsonicError> {
    if !online_allowed(call.state) {
        return Err(protocol::not_found("Song"));
    }
    let video_id =
        stream_player::clean_video_id(video_id).map_err(|_| protocol::not_found("Song"))?;
    let cache = call
        .state
        .stream_cache
        .as_ref()
        .ok_or_else(|| SubsonicError::new(protocol::GENERIC, "Streaming is not ready yet"))?;
    let limit = max_track_duration_seconds(call.state);
    // The uploaded cookies store (or `DOWNTIFY_COOKIES_FILE`) is what stream
    // fetches sign in with (`stream::resolve_cookies_file`); the per-account
    // stream-fetch traffic record is not modelled.
    let cookies = stream_player::resolve_cookies_file();
    let path = cache
        .get(&video_id, &cookies, Some(limit))
        .await
        .map_err(|err| match err {
            stream_player::StreamError::BadId(_) | stream_player::StreamError::TooLong(_) => {
                protocol::not_found("Song")
            }
            stream_player::StreamError::Unavailable(message) => SubsonicError::new(
                protocol::GENERIC,
                format!("YouTube could not provide the audio: {message}"),
            ),
        })?;
    let media = cache.media_type(&path);
    file_response(path, media, None, None, request).await
}

/// `download`: the file as it is, with a download filename.
async fn download(call: &Call<'_>, request: Request) -> Result<Response, SubsonicError> {
    let row = call.song_row(&call.params.required("id")?).await?;
    let full = service::song_file(call.state, &row)?;
    let media = views::content_type(&suffix_of(&row.file));
    let filename = full
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    file_response(full, &media, None, filename, request).await
}

/// Serve one library file, keeping `Range` support and setting the media type,
/// the cache header and, for a download, the filename (`FileResponse`).
async fn file_response(
    path: PathBuf,
    media: &str,
    cache: Option<&'static str>,
    filename: Option<String>,
    request: Request,
) -> Result<Response, SubsonicError> {
    match ServeFile::new(&path).oneshot(request).await {
        Ok(response) => {
            let mut response = response.into_response();
            if let Ok(value) = HeaderValue::from_str(media) {
                response.headers_mut().insert(header::CONTENT_TYPE, value);
            }
            if let Some(cache) = cache {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
            }
            if let Some(filename) = filename
                && let Ok(value) =
                    HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            {
                response
                    .headers_mut()
                    .insert(header::CONTENT_DISPOSITION, value);
            }
            Ok(response)
        }
        Err(_) => Err(SubsonicError::new(
            protocol::GENERIC,
            "could not serve file",
        )),
    }
}

/// `getCoverArt`: the cover of a song, album, artist, playlist or online song.
async fn get_cover_art(call: &Call<'_>) -> Result<Response, SubsonicError> {
    let item_id = call.params.required("id")?;
    if let Some(video_id) = item_id.strip_prefix(index::ONLINE_PREFIX) {
        return online_cover(video_id);
    }
    let index = call.index().await?;
    if let Some(row) = index.songs.get(&item_id) {
        return cover_of_song(call, row);
    }
    if item_id.starts_with(index::ALBUM_PREFIX) {
        let album = index
            .albums
            .get(&item_id)
            .ok_or_else(|| protocol::not_found("Cover"))?;
        let song = album
            .cover_song()
            .ok_or_else(|| protocol::not_found("Cover"))?;
        return cover_of_song(call, song);
    }
    if item_id.starts_with(index::ARTIST_PREFIX) {
        if let Some(artist) = index.artist(&item_id) {
            for album in &artist.albums {
                if let Some(song) = album.cover_song() {
                    return cover_of_song(call, song);
                }
            }
        }
        return Err(protocol::not_found("Cover"));
    }
    if item_id.starts_with(index::PLAYLIST_PREFIX) {
        let found = service::find_playlist(call.state, call.principal, &index, &item_id).await?;
        let cover = found
            .entry
            .get("cover")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !cover.is_empty() {
            return playlist_cover(call, cover).await;
        }
        for song_id in &found.song_ids {
            if let Some(row) = index.songs.get(song_id)
                && row.has_cover
            {
                return cover_of_song(call, row);
            }
        }
    }
    Err(protocol::not_found("Cover"))
}

/// The embedded cover of one row, or `not_found` (`_cover_of_song`).
fn cover_of_song(call: &Call<'_>, row: &SyncRow) -> Result<Response, SubsonicError> {
    let full = service::song_file(call.state, row)?;
    match library::read_cover(&full) {
        Some((bytes, mime)) => Ok(image_response(
            bytes,
            &mime,
            COVER_CACHE,
            etag_seconds(&full),
        )),
        None => Err(protocol::not_found("Cover")),
    }
}

/// A playlist's sidecar cover, or `not_found` (`get_playlist_cover`).
async fn playlist_cover(call: &Call<'_>, stored: &str) -> Result<Response, SubsonicError> {
    let full = library::resolve_playlist_cover(&call.state.paths.download_dir, stored)
        .ok_or_else(|| protocol::not_found("Cover"))?;
    match tokio::fs::read(&full).await {
        Ok(bytes) => {
            let mime = guess_mime(&full);
            Ok(image_response(
                bytes,
                &mime,
                PLAYLIST_COVER_CACHE,
                etag_nanos(&full),
            ))
        }
        Err(_) => Err(protocol::not_found("Cover")),
    }
}

/// The cover of a remembered online song (`_online_cover`).
///
/// The remote artist-photo fetch has no port in this crate and online search is
/// not wired up yet, so a `yt-` cover answers not found for now.
fn online_cover(_video_id: &str) -> Result<Response, SubsonicError> {
    Err(protocol::not_found("Cover"))
}

/// A cover image response with a cache header and validator (`files.py:cover`).
fn image_response(
    bytes: Vec<u8>,
    mime: &str,
    cache: &'static str,
    etag: Option<String>,
) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(mime)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        )
        .header(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Some(etag) = etag
        && let Ok(value) = HeaderValue::from_str(&etag)
    {
        builder = builder.header(header::ETAG, value);
    }
    builder
        .body(Body::from(bytes))
        .expect("image response builds")
}

/// `ETag: "<mtime seconds>"` (`files.py:386-437`).
fn etag_seconds(path: &std::path::Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format!("\"{secs}\""))
}

/// `ETag: "<mtime_ns>"` (`files.py:440-459`).
fn etag_nanos(path: &std::path::Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("\"{nanos}\""))
}

/// The `[offset:…]` line as milliseconds, when the line is one (`_LRC_OFFSET`).
fn lrc_offset(line: &str) -> Option<i64> {
    let lowered = line.to_ascii_lowercase();
    lowered
        .strip_prefix("[offset:")?
        .strip_suffix(']')?
        .trim()
        .parse::<i64>()
        .ok()
}

/// One `[mm:ss]` / `[mm:ss.fff]` stamp at the start of `text`: its milliseconds
/// and its length in bytes (`_LRC_TIME`).
fn parse_lrc_stamp(text: &str) -> Option<(i64, usize)> {
    let rest = text.strip_prefix('[')?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    let minutes_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() && i - minutes_start < 3 {
        i += 1;
    }
    if i == minutes_start || bytes.get(i) != Some(&b':') {
        return None;
    }
    let minutes: i64 = rest[minutes_start..i].parse().ok()?;
    i += 1;
    let seconds_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() && i - seconds_start < 2 {
        i += 1;
    }
    if i == seconds_start {
        return None;
    }
    let seconds: i64 = rest[seconds_start..i].parse().ok()?;
    let mut fraction = String::from("0");
    if bytes.get(i) == Some(&b'.') || bytes.get(i) == Some(&b':') {
        i += 1;
        let fraction_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() && i - fraction_start < 3 {
            i += 1;
        }
        if i == fraction_start {
            return None;
        }
        fraction = rest[fraction_start..i].to_string();
    }
    if bytes.get(i) != Some(&b']') {
        return None;
    }
    i += 1;
    while fraction.len() < 3 {
        fraction.push('0');
    }
    fraction.truncate(3);
    let millis = (minutes * 60 + seconds) * 1000 + fraction.parse::<i64>().ok()?;
    Some((millis, i + 1))
}

/// The timestamps of one line and the line with them taken out (`_LRC_TIME`).
fn lrc_times(line: &str) -> (Vec<i64>, String) {
    let mut stamps = Vec::new();
    let mut words = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        if let Some((millis, len)) = parse_lrc_stamp(rest) {
            stamps.push(millis);
            rest = &rest[len..];
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        words.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    (stamps, words.trim().to_string())
}

/// The `[{start, value}]` lines of an LRC text, offset folded in, sorted
/// (`_lrc_lines`).
fn lrc_lines(text: &str) -> Vec<Value> {
    let mut offset: i64 = 0;
    let mut lines: Vec<(i64, String)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(value) = lrc_offset(line) {
            offset = value;
            continue;
        }
        let (stamps, words) = lrc_times(line);
        for stamp in stamps {
            lines.push(((stamp - offset).max(0), words.clone()));
        }
    }
    lines.sort_by_key(|(start, _)| *start);
    lines
        .into_iter()
        .map(|(start, value)| json!({"start": start, "value": value}))
        .collect()
}

/// A track's synced (`.lrc`) and plain lyrics (`_lyrics_of`).
fn lyrics_of(
    call: &Call<'_>,
    row: &SyncRow,
) -> Result<(Option<String>, Option<String>), SubsonicError> {
    let full = service::song_file(call.state, row)?;
    Ok(library::read_lyrics(&full))
}

/// `getLyrics`: the lyrics of the first song an artist and title match.
async fn get_lyrics(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let artist = call.params.get("artist").trim().to_lowercase();
    let title = call.params.get("title").trim().to_lowercase();
    let index = call.index().await?;
    for row in index.songs.values() {
        if !title.is_empty() && row.title.trim().to_lowercase() != title {
            continue;
        }
        if !artist.is_empty() && !row.artist.to_lowercase().contains(&artist) {
            continue;
        }
        let (synced, plain) = lyrics_of(call, row)?;
        let text = match plain {
            Some(text) if !text.is_empty() => text,
            _ => lrc_lines(synced.as_deref().unwrap_or(""))
                .iter()
                .filter_map(|line| line.get("value").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        if !text.is_empty() {
            return Ok(json!({
                "lyrics": {
                    "artist": row.artist,
                    "title": row.title,
                    "value": text,
                }
            }));
        }
    }
    Ok(json!({"lyrics": {}}))
}

/// `getLyricsBySongId`: a song's lyrics as OpenSubsonic structured lines.
async fn get_lyrics_by_song_id(call: &Call<'_>) -> Result<Value, SubsonicError> {
    let row = call.song_row(&call.params.required("id")?).await?;
    let (synced, plain) = lyrics_of(call, &row)?;
    let base = |synced: bool, lines: Value| {
        json!({
            "displayArtist": row.artist,
            "displayTitle": row.title,
            "lang": "und",
            "offset": 0,
            "synced": synced,
            "line": lines,
        })
    };
    let mut found: Vec<Value> = Vec::new();
    let synced_lines = lrc_lines(synced.as_deref().unwrap_or(""));
    if !synced_lines.is_empty() {
        found.push(base(true, Value::Array(synced_lines)));
    }
    let plain = plain.unwrap_or_default();
    if !plain.trim().is_empty() {
        let lines: Vec<Value> = plain.lines().map(|line| json!({"value": line})).collect();
        found.push(base(false, Value::Array(lines)));
    }
    Ok(json!({"lyricsList": {"structuredLyrics": found}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: i64, username: &str, role: &str) -> PublicUser {
        PublicUser {
            id,
            username: username.to_string(),
            role: role.to_string(),
            default_password: false,
            created_at: String::new(),
            last_login_at: None,
            last_login_ip: String::new(),
        }
    }

    #[test]
    fn the_view_suffix_is_optional() {
        assert_eq!(method_name("getArtists"), "getArtists");
        assert_eq!(method_name("getArtists.view"), "getArtists");
        assert_eq!(method_name("ping.view"), "ping");
    }

    #[test]
    fn a_user_view_marks_admins() {
        let view = user_view(&account(1, "admin", "admin"));
        assert_eq!(view["adminRole"], true);
        assert_eq!(view["settingsRole"], true);
        assert_eq!(view["downloadRole"], true);
        assert_eq!(view["shareRole"], false);
        assert_eq!(view["folder"], json!([MUSIC_FOLDER_ID]));

        assert_eq!(user_view(&account(2, "bob", "user"))["adminRole"], false);
    }

    fn sync_row(codec: &str, bitrate: i64, file: &str) -> SyncRow {
        SyncRow {
            codec: codec.to_string(),
            bitrate,
            file: file.to_string(),
            ..SyncRow::default()
        }
    }

    fn target(query: &str, row: &SyncRow) -> Option<(String, u64)> {
        transcode_target(&Params::new(params::parse_urlencoded(query)), row).unwrap()
    }

    #[test]
    fn lrc_lines_fold_the_offset_and_sort() {
        let text = "[offset:500]\n[00:02.50]Hello\n[00:01.00][00:03.000]World\nplain\n[ar:X]";
        assert_eq!(
            lrc_lines(text),
            vec![
                json!({"start": 500, "value": "World"}),
                json!({"start": 2000, "value": "Hello"}),
                json!({"start": 2500, "value": "World"}),
            ]
        );
    }

    #[test]
    fn a_negative_offset_never_makes_a_negative_start() {
        assert_eq!(lrc_offset("[OFFSET: -100 ]"), Some(-100));
        assert_eq!(lrc_lines("[offset:1000]\n[00:00.50]Early")[0]["start"], 0);
        assert!(lrc_offset("[ar:X]").is_none());
    }

    #[test]
    fn the_extension_is_lower_case_with_its_dot() {
        assert_eq!(suffix_of("a/b/Song.FLAC"), ".flac");
        assert_eq!(suffix_of("noext"), "");
    }

    #[test]
    fn the_transcode_target_matches_the_python() {
        let flac = sync_row("flac", 900_000, "a/Song.flac");
        let mp3 = sync_row("mp3", 128_000, "a/Song.mp3");

        // Nothing asked for, or `raw`, is the file as it is.
        assert_eq!(target("", &flac), None);
        assert_eq!(target("format=raw&maxBitRate=64", &flac), None);
        // An unknown format is the file as it is.
        assert_eq!(target("format=flac", &flac), None);
        // Lossless is always transcoded.
        assert_eq!(target("format=mp3", &flac), Some(("mp3".to_string(), 192)));
        // `m4a` is `aac`.
        assert_eq!(target("format=m4a", &flac), Some(("aac".to_string(), 192)));
        // A lossy file already small enough, same format, is served as is.
        assert_eq!(target("format=mp3&maxBitRate=192", &mp3), None);
        // A lossy file bigger than asked for is transcoded.
        assert_eq!(target("maxBitRate=96", &mp3), Some(("mp3".to_string(), 96)));
    }

    // ---- `RG-SUB-01`: `updatePlaylist`'s `public` writes the authoritative
    // visibility the web surface reads (`DEV-16`) ----

    use downtify_core::env::Paths;
    use downtify_db::{DatabaseSettings, Db};

    /// A state over a fresh temp volume pair, every schema created.
    async fn route_state(tag: &str) -> AppState {
        let dir = std::env::temp_dir().join(format!(
            "downtify-subsonic-route-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir,
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let state = AppState::new(paths, db);
        state.stores.ensure_schemas().await.unwrap();
        state
    }

    /// A signed-in owner.
    fn owner(id: i64) -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: id,
            username: "ana".into(),
            role: "user".into(),
        }
    }

    /// The client's Public/Private toggle sends `public` on `updatePlaylist`;
    /// it must reach the same store the native `PUT /visibility` writes, so a
    /// "make public" from a Subsonic app is observable to peers (`RG-SUB-01`,
    /// `DEV-16`).
    #[tokio::test]
    async fn update_playlist_public_writes_the_authoritative_visibility() {
        let state = route_state("rgsub01").await;
        let list = state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();
        let principal = owner(1);
        let id = index::playlist_id_for("Chill");
        let headers = HeaderMap::new();

        let params = Params::new(params::parse_urlencoded(&format!(
            "playlistId={id}&public=true"
        )));
        let call = Call {
            state: &state,
            params: &params,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "updatePlaylist",
        };
        update_playlist(&call).await.unwrap();
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "public"
        );

        // The "make private" side of the toggle comes back.
        let params = Params::new(params::parse_urlencoded(&format!(
            "playlistId={id}&public=false"
        )));
        let call = Call {
            state: &state,
            params: &params,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "updatePlaylist",
        };
        update_playlist(&call).await.unwrap();
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "private"
        );

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }

    /// `RG-SUB-02`: a `public` playlist owned by another user **is** listed for
    /// a peer, since `service::playlists` reads the one authoritative listing
    /// (`DEV-16`). `RG-SUB-10`/`RG-SUB-11`: that peer's `deletePlaylist` is a
    /// **leave** — the owner's playlist and its visibility are untouched, and
    /// the leaver no longer sees it.
    #[tokio::test]
    async fn delete_playlist_by_a_non_owner_leaves_not_deletes() {
        let state = route_state("rgsub10").await;
        let list = state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();
        // Public and shared with user 2: both surfaces read one store.
        state
            .stores
            .playlists
            .set_visibility(list.id, "public", &[2], &[])
            .await
            .unwrap();

        let principal = owner(2);
        // The peer sees the shared playlist (their `getPlaylists` lists it).
        let before = crate::routes::playlists::listing_rows(&state, &principal)
            .await
            .unwrap();
        assert!(
            before.iter().any(|row| row["name"] == "Chill"),
            "a public playlist must list for a peer"
        );

        let id = index::playlist_id_for("Chill");
        let headers = HeaderMap::new();
        let params = Params::new(params::parse_urlencoded(&format!("id={id}")));
        let call = Call {
            state: &state,
            params: &params,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "deletePlaylist",
        };
        delete_playlist(&call).await.unwrap();

        // The owner's playlist is intact and still `public` (`DEV-18`): a leave
        // never rewrites visibility nor enumerates members.
        let after = state.stores.playlists.get(list.id).await.unwrap().unwrap();
        assert_eq!(
            after.visibility, "public",
            "a leave must not change the owner's visibility"
        );

        // The leaver no longer lists it (a per-user opt-out, not a delete).
        let rows = crate::routes::playlists::listing_rows(&state, &principal)
            .await
            .unwrap();
        assert!(
            rows.iter().all(|row| row["name"] != "Chill"),
            "the leaver must not list the playlist they left"
        );

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }

    /// `RG-SUB-04`: the OpenSubsonic `playQueueByIndex` round-trips the queue,
    /// naming the playing track by its index rather than its id.
    #[tokio::test]
    async fn play_queue_by_index_round_trips() {
        let state = route_state("rgsub04").await;
        let dir = state.paths.download_dir.clone();
        std::fs::write(dir.join("A - One.mp3"), b"not really audio").unwrap();
        std::fs::write(dir.join("B - Two.mp3"), b"not really audio").unwrap();
        service::refresh(&state, true).await.unwrap();

        let principal = owner(1);
        let mut ids: Vec<String> = service::library_index(&state, &principal)
            .await
            .unwrap()
            .songs
            .keys()
            .cloned()
            .collect();
        ids.sort();
        assert_eq!(ids.len(), 2);

        let headers = HeaderMap::new();
        let save = Params::new(params::parse_urlencoded(&format!(
            "id={}&id={}&currentIndex=1&position=5000&c=Test",
            ids[0], ids[1]
        )));
        let call = Call {
            state: &state,
            params: &save,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "savePlayQueueByIndex",
        };
        save_play_queue_by_index(&call).await.unwrap();

        let read = Params::default();
        let call = Call {
            state: &state,
            params: &read,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "getPlayQueueByIndex",
        };
        let answer = get_play_queue_by_index(&call).await.unwrap();
        let queue = &answer["playQueueByIndex"];
        assert_eq!(queue["currentIndex"], 1);
        assert_eq!(queue["position"], 5000);
        assert_eq!(queue["entry"].as_array().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }

    /// `RG-SUB-03`: a Subsonic **share** is a Downtify **public playlist**.
    /// `createShare` makes the caller's playlist public through the authoritative
    /// store (`DEV-16`), `getShares` lists it, `deleteShare` makes it private
    /// again, and an `id` that is not one of the caller's shares is a clear error.
    #[tokio::test]
    async fn a_share_is_a_public_playlist() {
        let state = route_state("rgsub03").await;
        let list = state
            .stores
            .playlists
            .create(1, "Chill", true, "")
            .await
            .unwrap()
            .unwrap();
        let principal = owner(1);
        let id = index::playlist_id_for("Chill");
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("nas.local:8000"));

        // A fresh playlist is `private`, so it is not a share yet.
        let empty = Params::default();
        let call = Call {
            state: &state,
            params: &empty,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "getShares",
        };
        let before = get_shares(&call).await.unwrap();
        assert!(before["shares"]["share"].as_array().unwrap().is_empty());

        // `createShare` makes it public and returns the share itself.
        let create = Params::new(params::parse_urlencoded(&format!(
            "id={id}&description=Hi&c=Test"
        )));
        let call = Call {
            state: &state,
            params: &create,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "createShare",
        };
        let answer = create_share(&call).await.unwrap();
        let shares = answer["shares"]["share"].as_array().unwrap();
        assert_eq!(shares.len(), 1);
        assert_eq!(shares[0]["id"], id);
        assert_eq!(shares[0]["description"], "Chill");
        assert_eq!(
            shares[0]["url"],
            "http://nas.local:8000/library/playlist?name=Chill"
        );
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "public"
        );

        // `getShares` now lists it, and `updateShare` accepts it.
        let empty = Params::default();
        let call = Call {
            state: &state,
            params: &empty,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "getShares",
        };
        assert_eq!(
            get_shares(&call).await.unwrap()["shares"]["share"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let edit = Params::new(params::parse_urlencoded(&format!("id={id}")));
        let call = Call {
            state: &state,
            params: &edit,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "updateShare",
        };
        update_share(&call).await.unwrap();

        // `deleteShare` makes it private again and it leaves `getShares`.
        let remove = Params::new(params::parse_urlencoded(&format!("id={id}")));
        let call = Call {
            state: &state,
            params: &remove,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "deleteShare",
        };
        delete_share(&call).await.unwrap();
        assert_eq!(
            state
                .stores
                .playlists
                .get(list.id)
                .await
                .unwrap()
                .unwrap()
                .visibility,
            "private"
        );

        // It is no longer a share, so editing it is a clear `not_found`.
        let call = Call {
            state: &state,
            params: &edit,
            principal: &principal,
            ip: "127.0.0.1",
            headers: &headers,
            name: "updateShare",
        };
        let error = update_share(&call).await.unwrap_err();
        assert_eq!(error.code, protocol::NOT_FOUND);

        let _ = std::fs::remove_dir_all(state.paths.database_dir.parent().unwrap());
    }
}
