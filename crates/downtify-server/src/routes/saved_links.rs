//! The saved-links API (`API-09-10`…`12`): the playlist and album links an
//! account keeps to stream, over the [`SavedLinks`] store.
//!
//! This is the Rust home of the saved-links half of
//! `downtify/web/routes/playlists.py` (`/api/library/saved-links`). Pasting a
//! Spotify, Deezer or YouTube Music playlist or album link opens the link page:
//! songs already in the library play from it, the rest stream through the
//! server. Saving the link keeps that page one click away, in its own section
//! of Library > Playlists. It is a bookmark and nothing more: nothing is
//! downloaded, no M3U or Navidrome playlist is written, and the playlist catalog
//! never hears of it.
//!
//! A link is stored under its **canonical** URL, rebuilt from the service, the
//! kind and the id the app's own link parsers read off it
//! ([`saved_link_target`]) — so the same playlist pasted with a `?si=`
//! tracking parameter, a locale segment or another host is saved once, and
//! nothing but those three URL shapes is ever stored or rendered.
//!
//! Shared library / access: each account has its own list, private like
//! favourite playlists. **Deleting the account deletes it** — the account
//! delete flow calls [`SavedLinks::remove_user`].

use crate::routes::api_path;
use axum::extract::{Extension, Query, Request, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_db::store::{
    MAX_SAVED_LINKS, MAX_URL_LENGTH, SOURCE_DEEZER, SOURCE_SPOTIFY, SOURCE_YOUTUBE, SavedLinkRow,
    SavedLinks,
};
use downtify_sources::deezer::parse_deezer_url;
use downtify_sources::spotify::parse_spotify_url;
use downtify_sources::urls::parse_youtube_url;

use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// What can be saved: the link kinds whose page lists songs to stream.
const KINDS: [&str; 2] = ["playlist", "album"];

/// The saved-links routes (`API-09-10`…`12`).
pub fn router() -> Router<AppState> {
    Router::new().route(
        &api_path("/library/saved-links"),
        get(list).put(save).delete(remove),
    )
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The body of a request as an object (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return json!({}),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

/// The signed-in user id, or `401` (`_saved_links_for`).
fn require_user(principal: &Principal) -> Result<i64, ApiError> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    Ok(principal.user_id)
}

/// The saved-links store.
fn store(state: &AppState) -> &SavedLinks {
    &state.stores.saved_links
}

/// `400` for a link that is not a savable playlist or album (`_saved_link_target`).
fn bad_target() -> ApiError {
    ApiError::BadRequest(
        "Only Spotify, Deezer and YouTube Music playlist and album links can be saved".into(),
    )
}

/// `400` for a `name`/`cover` that is not text (`save_link_endpoint`).
fn bad_text() -> ApiError {
    ApiError::BadRequest("name and cover must be text".into())
}

/// One saved link, as the SPA reads it (`_link`).
fn link_value(row: &SavedLinkRow) -> Value {
    json!({
        "url": row.url,
        "source": row.source,
        "kind": row.kind,
        "name": row.name,
        "cover": row.cover,
        "saved_at": row.saved_at,
    })
}

// ── The link target ─────────────────────────────────────────────────────

/// What a saved link points at, and the URL it is stored under (`LinkTarget`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkTarget {
    /// The service (`spotify`, `youtube` or `deezer`).
    source: &'static str,
    /// `playlist` or `album`.
    kind: String,
    /// The service id.
    id: String,
    /// The canonical URL the link is stored and rendered under.
    url: String,
}

/// The playlist or album *url* points at, or `None` when it isn't a Spotify,
/// Deezer or YouTube Music playlist or album link (`saved_link_target`).
///
/// Reads the link with the same parsers, in the same order, as
/// `GET /api/url/resolve` (what the link page shows).
fn saved_link_target(url: &str) -> Option<LinkTarget> {
    let text = url.trim();
    if text.is_empty() || text.chars().count() > MAX_URL_LENGTH {
        return None;
    }
    let (source, kind, id) = if let Some((kind, id)) = parse_spotify_url(text) {
        (SOURCE_SPOTIFY, kind, id)
    } else if let Some(reference) = parse_youtube_url(text) {
        (
            SOURCE_YOUTUBE,
            reference.kind().to_string(),
            reference.id().to_string(),
        )
    } else if let Some((kind, id)) = parse_deezer_url(text) {
        (SOURCE_DEEZER, kind, id)
    } else {
        return None;
    };
    if !KINDS.contains(&kind.as_str()) || !id_valid(&id) {
        return None;
    }
    let url = canonical_url(source, &kind, &id);
    Some(LinkTarget {
        source,
        kind,
        id,
        url,
    })
}

/// Ids as the services write them (`_ID`); also keeps a `spotify:` URI, whose
/// id the Spotify parser doesn't check, from smuggling anything in.
fn id_valid(id: &str) -> bool {
    let count = id.chars().count();
    if count == 0 || count > 128 {
        return false;
    }
    id.chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// The canonical URL a link is stored under (`_canonical_url`).
fn canonical_url(source: &str, kind: &str, id: &str) -> String {
    match source {
        SOURCE_SPOTIFY => format!("https://open.spotify.com/{kind}/{id}"),
        SOURCE_DEEZER => format!("https://www.deezer.com/{kind}/{id}"),
        // YouTube Music: an album is either a browse id or the audio playlist
        // (`OLAK5uy_`) behind it; both open the album page.
        _ if kind == "album" && id.starts_with("MPREb_") => {
            format!("https://music.youtube.com/browse/{id}")
        }
        _ => format!("https://music.youtube.com/playlist?list={id}"),
    }
}

// ── The routes ──────────────────────────────────────────────────────────

/// The `?url=` the list and remove routes take.
#[derive(Debug, Deserialize)]
struct UrlQuery {
    #[serde(default)]
    url: String,
}

/// `GET /api/library/saved-links` — the account's saved links, newest first;
/// with `?url=`, only the saved link that is that playlist or album (none when
/// it isn't saved).
async fn list(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<UrlQuery>,
) -> ApiResult<Json<Value>> {
    let user = require_user(&principal)?;
    let links: Vec<Value> = if query.url.is_empty() {
        store(&state)
            .list(user)
            .await
            .map_err(internal)?
            .iter()
            .map(link_value)
            .collect()
    } else {
        let target = saved_link_target(&query.url).ok_or_else(bad_target)?;
        match store(&state)
            .get(user, &target.url)
            .await
            .map_err(internal)?
        {
            Some(row) => vec![link_value(&row)],
            None => Vec::new(),
        }
    };
    Ok(Json(json!({ "links": links, "limit": MAX_SAVED_LINKS })))
}

/// `PUT /api/library/saved-links` — save a playlist or album link for the
/// account only. Saving it again refreshes its name and cover. Nothing is
/// downloaded.
async fn save(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user = require_user(&principal)?;
    let body = read_json(request).await;
    let raw_url = body.get("url").and_then(Value::as_str).unwrap_or_default();
    let target = saved_link_target(raw_url).ok_or_else(bad_target)?;
    let name = match body.get("name") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(bad_text()),
    };
    let cover = match body.get("cover") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(bad_text()),
    };
    let saved = store(&state)
        .save(
            user,
            &target.url,
            target.source,
            &target.kind,
            &name,
            &cover,
        )
        .await
        .map_err(internal)?;
    match saved {
        Some(row) => Ok(Json(link_value(&row))),
        None => Err(ApiError::Conflict {
            detail: format!("You can keep up to {MAX_SAVED_LINKS} saved links. Remove one first."),
            code: None,
        }),
    }
}

/// `DELETE /api/library/saved-links` — forget one of the account's saved links.
async fn remove(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<UrlQuery>,
) -> ApiResult<Json<Value>> {
    let user = require_user(&principal)?;
    let target = saved_link_target(&query.url).ok_or_else(bad_target)?;
    let removed = store(&state)
        .remove(user, &target.url)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "url": target.url, "removed": removed })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spotify_playlist_is_canonicalised() {
        let target = saved_link_target(
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc&pt=xyz",
        )
        .unwrap();
        assert_eq!(target.source, "spotify");
        assert_eq!(target.kind, "playlist");
        assert_eq!(
            target.url,
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M"
        );
    }

    #[test]
    fn a_youtube_album_opens_the_browse_page() {
        let target = saved_link_target("https://music.youtube.com/browse/MPREb_xyz").unwrap();
        assert_eq!(target.source, "youtube");
        assert_eq!(target.kind, "album");
        assert_eq!(target.url, "https://music.youtube.com/browse/MPREb_xyz");

        let audio =
            saved_link_target("https://www.youtube.com/playlist?list=OLAK5uy_kAbC").unwrap();
        assert_eq!(
            audio.url,
            "https://music.youtube.com/playlist?list=OLAK5uy_kAbC"
        );
    }

    #[test]
    fn a_deezer_album_stays_an_album() {
        let target = saved_link_target("https://www.deezer.com/en/album/123456").unwrap();
        assert_eq!(target.source, "deezer");
        assert_eq!(target.kind, "album");
        assert_eq!(target.url, "https://www.deezer.com/album/123456");
    }

    #[test]
    fn only_playlists_and_albums_can_be_saved() {
        // A track link is not savable.
        assert!(saved_link_target("https://open.spotify.com/track/abc").is_none());
        // A YouTube video (not a playlist/album) is not savable.
        assert!(saved_link_target("https://youtu.be/abc123").is_none());
        // A random URL is not savable.
        assert!(saved_link_target("https://example.com/playlist/abc").is_none());
        assert!(saved_link_target("").is_none());
    }

    #[test]
    fn an_id_must_be_the_services_shape() {
        assert!(id_valid("37i9dQZF1DXcBWIGoYBM5M"));
        assert!(id_valid("MPREb_xyz-1"));
        assert!(!id_valid(""));
        assert!(!id_valid("has space"));
        assert!(!id_valid("../../etc"));
        assert!(!id_valid(&"x".repeat(129)));
    }
}
