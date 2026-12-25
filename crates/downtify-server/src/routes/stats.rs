//! The Stats page's HTTP routes (`GET /api/stats`, `GET /api/stats/year`,
//! `POST`/`DELETE /api/stats/listens`).
//!
//! Ports `downtify/web/routes/stats.py`. Every route is the caller's own:
//! each account sees only its own stats, admins included. The numbers are
//! computed by the library crate
//! ([`downtify_library::account_stats::stats_report`] and
//! [`downtify_library::year_recap::recap`]); this module only parses the
//! request, reads the stores and shapes the answer.
//!
//! * `GET /api/stats` — `?days=` 7, 30, 90, 365 or `0` (all time; default
//!   30) and `?tz=` (the viewer's UTC offset in minutes); the account's
//!   listening and download stats. The downloads half reads the *un-narrowed*
//!   library listing, like Python's `_library_entries()`.
//! * `GET /api/stats/year` — `?year=` (2000 to next year; default the
//!   viewer's current one) and `?tz=`: **Your year in music**. Its covers
//!   come from the *narrowed* listing (what the caller may browse), like
//!   Python's `_browsable_entries`.
//! * `POST /api/stats/listens` — a streamed song that isn't in the library;
//!   only the play history keeps it.
//! * `DELETE /api/stats/listens` — clear the account's play history.
//!
//! The router reaches no external service, so it carries no `library_only`
//! guard.

use crate::routes::api_path;
use axum::extract::{Extension, Query, Request, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Datelike, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use downtify_core::naming::{file_name_key, title_key};
use downtify_db::store::play_history::{
    HOUR, PlayRow, TOP_LIMIT, clean_play_id, clean_seconds, clean_text, first_genre,
    parse_played_at,
};
use downtify_library::account_stats::{
    DEFAULT_PERIOD, clean_offset, clean_period, clean_year, owned_songs, period_for, stats_report,
};
use downtify_library::catalog::{Entry, song_key};
use downtify_library::library_context::{LibraryContext, listing_for_request};
use downtify_library::year_recap::{attach_covers, recap};

use crate::access::allowed_entry_keys;
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// The Stats routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(&api_path("/stats"), get(get_stats))
        .route(&api_path("/stats/year"), get(get_year))
        .route(
            &api_path("/stats/listens"),
            post(record_stream_listen).delete(clear_stats),
        )
}

/// The `GET /api/stats` query (`?days`, `?tz`).
#[derive(Debug, Deserialize)]
struct StatsQuery {
    /// The period in days (7, 30, 90, 365 or 0); default 30.
    days: Option<String>,
    /// The viewer's UTC offset in minutes; default 0.
    tz: Option<String>,
}

/// The `GET /api/stats/year` query (`?year`, `?tz`).
#[derive(Debug, Deserialize)]
struct YearQuery {
    /// The calendar year; default the viewer's current one.
    year: Option<String>,
    /// The viewer's UTC offset in minutes; default 0.
    tz: Option<String>,
}

// ── Shared helpers ──────────────────────────────────────────────────────

/// A store failure the API reports as `500`.
fn internal(err: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(err.to_string())
}

/// The signed-in account, or `401` (`_history`'s sign-in check).
fn require_user(principal: &Principal) -> ApiResult<i64> {
    if principal.user_id == 0 {
        return Err(ApiError::Unauthorized("Sign in required".into()));
    }
    Ok(principal.user_id)
}

/// The body of a request as an object (`{}` for anything else).
async fn read_json(request: Request) -> Value {
    let bytes = match axum::body::to_bytes(request.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => return json!({}),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

/// A required text field, cleaned, or the `400` `_text` raises
/// (`'{name} must be text and is required'`).
fn required_text(payload: &Value, name: &str) -> ApiResult<String> {
    let text = match payload.get(name).and_then(Value::as_str) {
        Some(value) => clean_text(value),
        None => String::new(),
    };
    if text.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "{name} must be text and is required"
        )));
    }
    Ok(text)
}

/// An optional text field, cleaned (`''` when missing or `null`), or the `400`
/// `_text` raises for a value of the wrong type (`'{name} must be text'`).
fn optional_text(payload: &Value, name: &str) -> ApiResult<String> {
    match payload.get(name) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(clean_text(text)),
        Some(_) => Err(ApiError::BadRequest(format!("{name} must be text"))),
    }
}

/// A song's length from the report's `duration` field (`0` when missing or
/// `null`); `None` for anything that isn't a finite, non-negative number.
fn json_seconds(value: Option<&Value>) -> Option<i64> {
    match value {
        None | Some(Value::Null) => clean_seconds(0.0),
        Some(Value::Bool(_)) => None,
        Some(Value::Number(number)) => number.as_f64().and_then(clean_seconds),
        Some(_) => None,
    }
}

/// The columns of one streamed play (`play_row`), the keys the web app groups
/// by: [`song_key`] for the track, [`file_name_key`]/[`title_key`] for its
/// artist and album.
fn play_row(artist: &str, title: &str, album: &str, genre: &str, seconds: i64) -> PlayRow {
    let artist_text = clean_text(artist);
    let title_text = clean_text(title);
    let album_text = clean_text(album);
    let track_key = if title_text.is_empty() {
        String::new()
    } else {
        let key = song_key(&artist_text, &title_text);
        if key.starts_with('|') {
            String::new()
        } else {
            key
        }
    };
    let album_key = if album_text.is_empty() {
        String::new()
    } else {
        format!("{}|{}", file_name_key(&artist_text), title_key(&album_text))
    };
    PlayRow {
        title: title_text,
        artist: artist_text.clone(),
        album: album_text,
        genre: first_genre(genre),
        seconds,
        track_key,
        artist_key: file_name_key(&artist_text),
        album_key,
    }
}

/// Every song the library lists (the cached snapshot, un-narrowed) — the
/// downloads half of the page still shows when it can't be read.
async fn library_entries(state: &AppState) -> Vec<Entry> {
    let ctx = LibraryContext::new(state.paths.download_dir.clone());
    listing_for_request(&ctx, None).await
}

// ── The routes ──────────────────────────────────────────────────────────

/// `GET /api/stats` — the signed-in account's own stats for the period.
async fn get_stats(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<StatsQuery>,
) -> ApiResult<Json<Value>> {
    let user_id = require_user(&principal)?;
    let days = query.days.unwrap_or_else(|| DEFAULT_PERIOD.to_string());
    let days = clean_period(&Value::String(days)).map_err(ApiError::BadRequest)?;
    let offset = query.tz.unwrap_or_else(|| "0".to_string());
    let offset = clean_offset(&Value::String(offset)).map_err(ApiError::BadRequest)?;

    let now = Utc::now();
    let period = period_for(days, offset, Some(now));
    let listening = state
        .stores
        .play_history
        .summary(user_id, period.since().as_deref(), TOP_LIMIT, None, HOUR)
        .await
        .map_err(internal)?;
    let owned = state
        .stores
        .track_owners
        .owned_rows(user_id)
        .await
        .map_err(internal)?;
    let entries = if owned.is_empty() {
        Vec::new()
    } else {
        library_entries(&state).await
    };
    let songs = owned_songs(&owned, &entries, &period);
    let first_played = state
        .stores
        .play_history
        .first_played(user_id)
        .await
        .map_err(internal)?;
    let years = state
        .stores
        .play_history
        .play_years(user_id, offset)
        .await
        .map_err(internal)?;
    Ok(Json(stats_report(
        &period,
        &listening,
        &songs,
        first_played.as_deref(),
        &years,
    )))
}

/// `GET /api/stats/year` — the signed-in account's own **Your year in music**
/// for *year* (default: the viewer's current year).
async fn get_year(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<YearQuery>,
) -> ApiResult<Json<Value>> {
    let user_id = require_user(&principal)?;
    let offset = query.tz.unwrap_or_else(|| "0".to_string());
    let offset = clean_offset(&Value::String(offset)).map_err(ApiError::BadRequest)?;

    let now = Utc::now();
    let year = query.year.unwrap_or_default();
    let wanted = if year.trim().is_empty() {
        period_for(0, offset, Some(now)).today.year()
    } else {
        clean_year(&Value::String(year), Some(now)).map_err(ApiError::BadRequest)?
    };

    let mut report = recap(
        &state.stores.play_history,
        user_id,
        wanted,
        offset,
        Some(now),
    )
    .await
    .map_err(internal)?;
    let played = report
        .pointer("/totals/plays")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let entries = if played != 0 {
        let ctx = LibraryContext::new(state.paths.download_dir.clone());
        let allowed = allowed_entry_keys(&state, &ctx, &principal).await;
        listing_for_request(&ctx, allowed.as_ref()).await
    } else {
        Vec::new()
    };
    attach_covers(&mut report, &entries);
    Ok(Json(report))
}

/// `POST /api/stats/listens` — add a streamed song to the account's play
/// history: `{recorded}`, `false` for a `play_id` already reported.
async fn record_stream_listen(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let user_id = require_user(&principal)?;
    let payload = read_json(request).await;
    let artist = required_text(&payload, "artist")?;
    let title = required_text(&payload, "title")?;
    let album = optional_text(&payload, "album")?;
    let genre = optional_text(&payload, "genre")?;
    let seconds = json_seconds(payload.get("duration"))
        .ok_or_else(|| ApiError::BadRequest("duration must be a number of seconds".into()))?;
    if let Some(value) = payload.get("play_id")
        && !value.is_null()
        && !value.is_string()
    {
        return Err(ApiError::BadRequest("play_id must be text".into()));
    }
    let row = play_row(&artist, &title, &album, &genre, seconds);
    if row.artist_key.is_empty() {
        return Err(ApiError::BadRequest("artist is required".into()));
    }
    let played_at = payload.get("played_at").and_then(Value::as_str);
    let play_id = payload
        .get("play_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let play_id = clean_play_id(play_id);
    let recorded = state
        .stores
        .play_history
        .record(user_id, &row, parse_played_at(played_at), &play_id)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "recorded": recorded })))
}

/// `DELETE /api/stats/listens` — forget the account's play history (only its
/// own, admins too).
async fn clear_stats(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    let user_id = require_user(&principal)?;
    let cleared = state
        .stores
        .play_history
        .clear(user_id)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "cleared": cleared })))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::body::Body;
    use axum::http::{Method, Request as HttpRequest};
    use downtify_core::env::Paths;
    use downtify_core::scopes::Scope;
    use downtify_db::{DatabaseSettings, Db};

    use crate::auth::PrincipalKind;

    /// A state over a fresh temp volume pair, with every schema created.
    async fn state(tag: &str) -> AppState {
        let dir = std::env::temp_dir().join(format!(
            "downtify-stats-{tag}-{}-{:?}",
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

    /// A signed-in, non-admin account.
    fn user(id: i64) -> Principal {
        Principal {
            kind: PrincipalKind::Session,
            scope: Scope::User,
            device_id: String::new(),
            user_id: id,
            username: "ana".into(),
            role: "user".into(),
        }
    }

    /// A `POST` request carrying a JSON body.
    fn json_request(body: Value) -> Request {
        HttpRequest::builder()
            .method(Method::POST)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// `GET /api/stats` for *id*, with the given raw query strings.
    async fn stats(
        state: &AppState,
        id: i64,
        days: Option<&str>,
        tz: Option<&str>,
    ) -> ApiResult<Json<Value>> {
        get_stats(
            State(state.clone()),
            Extension(user(id)),
            Query(StatsQuery {
                days: days.map(str::to_string),
                tz: tz.map(str::to_string),
            }),
        )
        .await
    }

    /// `POST /api/stats/listens` for *id* with *body*.
    async fn stream(state: &AppState, id: i64, body: Value) -> ApiResult<Json<Value>> {
        record_stream_listen(
            State(state.clone()),
            Extension(user(id)),
            json_request(body),
        )
        .await
    }

    #[test]
    fn a_required_field_must_be_present_text() {
        assert_eq!(
            required_text(&json!({ "artist": "  A  B " }), "artist").unwrap(),
            "A B"
        );
        // Missing, `null` and empty all read as "must be text and is required".
        for payload in [
            json!({}),
            json!({ "artist": null }),
            json!({ "artist": "" }),
        ] {
            let err = required_text(&payload, "artist").unwrap_err();
            assert_eq!(err.to_string(), "artist must be text and is required");
        }
        // A number is not text.
        let err = required_text(&json!({ "artist": 7 }), "artist").unwrap_err();
        assert_eq!(err.to_string(), "artist must be text and is required");
    }

    #[test]
    fn an_optional_field_is_blank_when_missing_and_a_number_is_refused() {
        assert_eq!(optional_text(&json!({}), "album").unwrap(), "");
        assert_eq!(
            optional_text(&json!({ "album": null }), "album").unwrap(),
            ""
        );
        assert_eq!(
            optional_text(&json!({ "album": " X " }), "album").unwrap(),
            "X"
        );
        let err = optional_text(&json!({ "album": 3 }), "album").unwrap_err();
        assert_eq!(err.to_string(), "album must be text");
    }

    #[test]
    fn a_duration_is_a_finite_non_negative_number() {
        assert_eq!(json_seconds(None), Some(0));
        assert_eq!(json_seconds(Some(&json!(null))), Some(0));
        assert_eq!(json_seconds(Some(&json!(200.4))), Some(200));
        assert_eq!(json_seconds(Some(&json!(true))), None);
        assert_eq!(json_seconds(Some(&json!("200"))), None);
        assert_eq!(json_seconds(Some(&json!(-1))), None);
    }

    #[test]
    fn a_play_row_carries_the_discover_keys() {
        let row = play_row("Artist", "Title", "Album", "Rock; Pop", 200);
        assert_eq!(row.artist, "Artist");
        assert_eq!(row.title, "Title");
        assert_eq!(row.album, "Album");
        assert_eq!(row.genre, "Rock");
        assert_eq!(row.artist_key, file_name_key("Artist"));
        assert_eq!(
            row.album_key,
            format!("{}|{}", file_name_key("Artist"), title_key("Album"))
        );
        assert!(!row.track_key.starts_with('|'));
        assert!(!row.track_key.is_empty());

        // No album, no title: those keys are left blank.
        let row = play_row("Artist", "", "", "", 0);
        assert_eq!(row.track_key, "");
        assert_eq!(row.album_key, "");
    }

    // ── Through the handlers ───────────────────────────────────────────

    #[tokio::test]
    async fn stats_need_an_account_and_a_known_period() {
        let state = state("account").await;

        // Nobody signed in: all three routes refuse with `401` (`_history`).
        assert!(matches!(
            stats(&state, 0, None, None).await.unwrap_err(),
            ApiError::Unauthorized(_)
        ));
        assert!(matches!(
            stream(&state, 0, json!({ "artist": "A", "title": "B" }))
                .await
                .unwrap_err(),
            ApiError::Unauthorized(_)
        ));
        assert!(matches!(
            clear_stats(State(state.clone()), Extension(Principal::public()))
                .await
                .unwrap_err(),
            ApiError::Unauthorized(_)
        ));

        // A signed-in account only asks for an offered period / offset.
        assert!(matches!(
            stats(&state, 1, Some("14"), None).await.unwrap_err(),
            ApiError::BadRequest(_)
        ));
        assert!(matches!(
            stats(&state, 1, Some("all"), None).await.unwrap_err(),
            ApiError::BadRequest(_)
        ));
        assert!(matches!(
            stats(&state, 1, None, Some("9999")).await.unwrap_err(),
            ApiError::BadRequest(_)
        ));
    }

    #[tokio::test]
    async fn a_streamed_song_report_is_checked() {
        let state = state("checked").await;
        let bodies = [
            json!({ "title": "Teardrop" }),
            json!({ "artist": "Massive Attack" }),
            json!({ "artist": "Massive Attack", "title": "  " }),
            json!({ "artist": 7, "title": "Teardrop" }),
            json!({ "artist": "MA", "title": "Teardrop", "album": ["x"] }),
            json!({ "artist": "MA", "title": "Teardrop", "duration": "330" }),
            json!({ "artist": "MA", "title": "Teardrop", "duration": -1 }),
            json!({ "artist": "MA", "title": "Teardrop", "play_id": { "a": 1 } }),
            json!({ "artist": "???", "title": "Teardrop" }),
        ];
        for body in bodies {
            assert!(
                matches!(
                    stream(&state, 2, body.clone()).await.unwrap_err(),
                    ApiError::BadRequest(_)
                ),
                "expected 400 for {body}"
            );
        }
        let summary = state
            .stores
            .play_history
            .summary(2, None, TOP_LIMIT, None, HOUR)
            .await
            .unwrap();
        assert_eq!(summary.plays, 0);
    }

    #[tokio::test]
    async fn a_streamed_song_goes_to_the_play_history_only() {
        let state = state("stream").await;
        let played_at = "2026-12-01T12:00:00+00:00";

        let first = stream(
            &state,
            2,
            json!({
                "artist": "Massive Attack",
                "title": "Teardrop",
                "album": "Mezzanine",
                "duration": 330.4,
                "played_at": played_at,
                "play_id": "s1",
            }),
        )
        .await
        .unwrap();
        assert_eq!(first.0, json!({ "recorded": true }));

        // The same `play_id` again is kept once.
        let again = stream(
            &state,
            2,
            json!({
                "artist": "Massive Attack",
                "title": "Teardrop",
                "album": "Mezzanine",
                "play_id": "s1",
            }),
        )
        .await
        .unwrap();
        assert_eq!(again.0, json!({ "recorded": false }));

        let history = &state.stores.play_history;
        let summary = history
            .summary(2, None, TOP_LIMIT, None, HOUR)
            .await
            .unwrap();
        assert_eq!(summary.plays, 1);
        assert_eq!(summary.seconds, 330);
        assert_eq!(summary.top_albums[0]["name"], "Mezzanine");
        assert_eq!(
            history.first_played(2).await.unwrap(),
            Some(played_at.to_string())
        );
    }

    #[tokio::test]
    async fn clearing_statistics_forgets_only_their_own_plays() {
        let state = state("clear").await;
        for (id, play_id) in [(2, "a1"), (3, "b1")] {
            let _ = stream(
                &state,
                id,
                json!({ "artist": "Air", "title": "Playground Love", "play_id": play_id }),
            )
            .await
            .unwrap();
        }

        let cleared = clear_stats(State(state.clone()), Extension(user(2)))
            .await
            .unwrap();
        assert_eq!(cleared.0, json!({ "cleared": 1 }));

        let history = &state.stores.play_history;
        assert_eq!(
            history
                .summary(2, None, TOP_LIMIT, None, HOUR)
                .await
                .unwrap()
                .plays,
            0
        );
        assert_eq!(
            history
                .summary(3, None, TOP_LIMIT, None, HOUR)
                .await
                .unwrap()
                .plays,
            1
        );
    }

    #[tokio::test]
    async fn the_stats_of_an_account() {
        let state = state("report").await;

        // Nothing played, nothing downloaded: the report still has every key.
        let report = stats(&state, 2, Some("7"), Some("0")).await.unwrap().0;

        let keys: std::collections::BTreeSet<&str> = report
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            std::collections::BTreeSet::from([
                "days",
                "from",
                "to",
                "unit",
                "tracked_since",
                "years",
                "listening",
                "downloads",
                "series",
            ])
        );
        assert_eq!(report["days"], 7);
        assert_eq!(report["listening"]["plays"], 0);
        assert_eq!(report["downloads"]["songs"], 0);
        assert_eq!(report["series"].as_array().unwrap().len(), 7);
        assert!(report["tracked_since"].is_null());

        // All time is `days: 0`.
        assert_eq!(
            stats(&state, 2, Some("0"), None).await.unwrap().0["days"],
            0
        );
    }

    /// Two accounts never see each other's numbers.
    #[tokio::test]
    async fn another_accounts_plays_never_show() {
        let state = state("private").await;
        let _ = stream(
            &state,
            2,
            json!({ "artist": "Air", "title": "Playground Love", "play_id": "p1" }),
        )
        .await
        .unwrap();

        let mine = stats(&state, 2, None, None).await.unwrap().0;
        assert_eq!(mine["listening"]["plays"], 1);
        assert_eq!(mine["listening"]["top_artists"][0]["name"], "Air");

        let theirs = stats(&state, 3, None, None).await.unwrap().0;
        assert_eq!(theirs["listening"]["plays"], 0);
        assert_eq!(
            theirs["listening"]["top_artists"].as_array().unwrap().len(),
            0
        );
        assert!(theirs["tracked_since"].is_null());
    }
}
