//! Library-only mode: when it is on, a route that would resolve, fetch or
//! suggest external music answers `409` instead (`RG-STEP-08`).
//!
//! Ports the policy half of `downtify/library/library_only.py` — [`DETAIL`],
//! [`enabled`] and [`remote_route`] — plus the [`guard`] a router layers on. The
//! deterministic recommendation half of that module (`search`, `catalog`,
//! `similar`, `playlist_rows`) belongs to the search/discover slice and is not
//! ported here.
//!
//! Python applies [`remote_route`] through `deps.library_only_guard`, a
//! router-level dependency, so a route that serves a *local* answer for a
//! remote path ([`LOCAL_ROUTES`]) stays open. [`guard`] reproduces that: it
//! blocks a request only when the mode is on, the route is remote, and the path
//! is not one of those local answers.
//!
//! The Python `Policy`'s in-flight counter (`external`/`_active`) is not counted
//! here: Python's `Policy.set_enabled` refuses while its own `_active` counter
//! is non-zero, which has no Rust counterpart (there is no in-flight counter),
//! so that half is a documented deviation. `_set_library_only`'s other refusal
//! — while a download is queued or the library-upgrade runner is busy — is
//! [`validated_enable`]'s `queued`/`upgrading` check.

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use downtify_core::settings::Settings;

use crate::error::ApiError;
use crate::state::AppState;

/// What a blocked request is told (`library_only.DETAIL`).
pub const DETAIL: &str = "Library-only mode is enabled. Only library music is available.";

/// These endpoints have a local answer when the mode is on, so they stay open
/// (`library_only.LOCAL_ROUTES`).
pub const LOCAL_ROUTES: &[&str] = &[
    "/api/songs/search",
    "/api/albums/search",
    "/api/artists/search",
    "/api/finder/search",
    "/api/similar/tracks",
    "/api/discover/chart",
    "/api/discover",
    "/api/discover/collections",
    "/api/discover/collections/deezer",
    "/api/discover/collections/spotify",
];

/// Path prefixes that can resolve, fetch or suggest external music
/// (`library_only.REMOTE_PREFIXES`).
pub const REMOTE_PREFIXES: &[&str] = &[
    "/api/download/",
    "/api/stream",
    "/api/preview",
    "/api/url",
    "/api/song/url",
    "/api/finder/",
    "/api/artists/top_",
    "/api/artists/info",
    "/api/artists/similar",
    "/api/artists/photo-proxy",
    "/api/artists/art/search",
    "/api/artists/art/spotify_candidate",
    "/api/artists/art/from_url",
    "/api/artists/profile/ensure",
    "/api/artists/profile/bio/preview",
    // Searching for and fetching a version; uploading a file of your own
    // (`/api/library/replace/upload`) stays local.
    "/api/library/replace/candidates",
    "/api/playlists/incomplete",
    "/api/playlists/batches/",
    // Looking an album's editions up on Deezer / YouTube Music.
    "/api/library/albums/complete",
    // Music videos on the search page (searching, previewing, fetching).
    "/api/music-video/search",
    "/api/music-video/preview",
    "/api/music-video/song",
    "/api/music-video/download",
];

/// Exact paths that reach out when they are not a `DELETE`/`PUT`
/// (`library_only.REMOTE_ACTIONS`).
pub const REMOTE_ACTIONS: &[&str] = &[
    "/api/artists/profile/bio",
    "/api/podcasts/search",
    "/api/podcasts/resolve",
    "/api/podcasts/subscribe",
    "/api/library/upgrade/scan",
    "/api/library/upgrade/start",
    "/api/library/upgrade/resume",
    "/api/library/replace",
    // Searching Soulseek for a better copy, and fetching it.
    "/api/library/low-bitrate/search",
    "/api/library/low-bitrate/replace",
    "/api/deemix/test",
    "/api/slskd/test",
    "/api/navidrome/ratings/run",
    // The Doctor's Incomplete albums: looking every album up, and queueing what
    // they lack.
    "/api/doctor/albums/scan",
    "/api/doctor/albums/download",
];

/// Only a saved JSON boolean enables the policy (`library_only.enabled`).
pub fn enabled(settings: &Settings) -> bool {
    settings.is_true("library_only")
}

/// Whether a web route can resolve, fetch or suggest external music
/// (`library_only.remote_route`).
pub fn remote_route(path: &str, method: &str) -> bool {
    let monitor_edit = path.starts_with("/api/monitor") && (method == "POST" || method == "PATCH");
    let podcast_download = path.starts_with("/api/podcasts/") && path.ends_with("/download");
    LOCAL_ROUTES.contains(&path)
        || REMOTE_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
        || (REMOTE_ACTIONS.contains(&path) && method != "DELETE" && method != "PUT")
        || monitor_edit
        || podcast_download
}

/// Whether a request to *path* with *method* is refused while the mode is on:
/// a remote route that has no local answer (`deps.library_only_guard`).
pub fn blocks(settings: &Settings, path: &str, method: &str) -> bool {
    enabled(settings) && remote_route(path, method) && !LOCAL_ROUTES.contains(&path)
}

/// Validate a requested `library_only` value before the settings route stores
/// it — Python's `_set_library_only` plus `Policy.set_enabled`'s type check.
///
/// * a value that is not a JSON boolean is refused with `400`
///   (`library_only must be a boolean`);
/// * turning the mode *on* while `queued` external work is running, or while
///   the library upgrade is running (`upgrading`), is refused with `409`
///   (`Wait for external music operations to finish before enabling
///   library-only mode.`) — `queued` is the route's
///   [`JobRegistry::any_running`](crate::downloads_service::JobRegistry::any_running),
///   `upgrading` is the upgrade runner's `busy`.
///
/// Returns the boolean to store; the caller writes it (Python writes
/// `settings['library_only']` twice — once in `set_enabled`, once in the
/// per-key loop — which is the same value both times).
pub fn validated_enable(
    settings: &Settings,
    value: &Value,
    queued: bool,
    upgrading: bool,
) -> Result<bool, ApiError> {
    let flag = match value {
        Value::Bool(flag) => *flag,
        _ => {
            return Err(ApiError::BadRequest(
                "library_only must be a boolean".into(),
            ));
        }
    };
    if flag && !enabled(settings) && (queued || upgrading) {
        return Err(ApiError::Conflict {
            detail:
                "Wait for external music operations to finish before enabling library-only mode."
                    .into(),
            code: None,
        });
    }
    Ok(flag)
}

/// Router middleware: block a remote route with `409` while library-only mode
/// is on, leaving its local answers alone (`deps.library_only_guard`).
pub async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if blocks(
        &state.settings,
        request.uri().path(),
        request.method().as_str(),
    ) {
        return ApiError::Conflict {
            detail: DETAIL.into(),
            code: None,
        }
        .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_answer_stays_open() {
        // Every remote-route local answer is open in either direction.
        for path in LOCAL_ROUTES {
            assert!(remote_route(path, "GET"), "{path}");
        }
    }

    #[test]
    fn monitor_reads_pass_but_edits_are_remote() {
        assert!(!remote_route("/api/monitor/playlists", "GET"));
        assert!(!remote_route("/api/monitor/progress", "GET"));
        assert!(remote_route("/api/monitor/playlists", "POST"));
        assert!(remote_route("/api/monitor/playlists/1", "PATCH"));
        // A delete is local: it never reaches out.
        assert!(!remote_route("/api/monitor/playlists/1", "DELETE"));
    }

    #[test]
    fn a_remote_prefix_matches_any_method() {
        assert!(remote_route("/api/download/url", "POST"));
        assert!(remote_route("/api/stream", "GET"));
        assert!(remote_route("/api/stream/abc", "GET"));
        assert!(remote_route("/api/artists/top_tracks", "GET"));
        assert!(remote_route("/api/music-video/download", "POST"));
    }

    #[test]
    fn a_remote_action_skips_delete_and_put() {
        assert!(remote_route("/api/deemix/test", "POST"));
        assert!(remote_route("/api/navidrome/ratings/run", "POST"));
        assert!(!remote_route("/api/deemix/test", "DELETE"));
        assert!(!remote_route("/api/navidrome/ratings/run", "PUT"));
    }

    #[test]
    fn a_podcast_download_is_remote_but_a_subscribe_name_is_not_a_prefix() {
        assert!(remote_route("/api/podcasts/feed/download", "GET"));
        // A prefix rule on `/api/podcasts/` alone would wrongly catch this.
        assert!(!remote_route("/api/podcasts/downloads", "GET"));
    }

    #[test]
    fn an_ordinary_route_is_never_remote() {
        assert!(!remote_route("/api/tracks", "GET"));
        assert!(!remote_route("/api/health", "GET"));
        assert!(!remote_route("/api/library/trash", "GET"));
    }

    #[test]
    fn only_a_stored_true_enables_the_mode() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-library-only-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let settings = Settings::load(&dir);
        assert!(!enabled(&settings));
        settings.set("library_only", serde_json::Value::Bool(true));
        assert!(enabled(&settings));
        // Anything that is not exactly `true` leaves it off.
        settings.set("library_only", serde_json::Value::from(1));
        assert!(!enabled(&settings));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A scratch settings file; `*dir` guards its cleanup.
    fn scratch(tag: &str, library_only: bool) -> (std::path::PathBuf, Settings) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-library-only-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings::load(&dir);
        if library_only {
            settings.set("library_only", serde_json::Value::Bool(true));
        }
        (dir, settings)
    }

    #[test]
    fn with_the_mode_on_a_remote_edit_is_blocked_but_its_read_is_not() {
        let (dir, settings) = scratch("blocks", true);
        assert!(blocks(&settings, "/api/monitor/playlists", "POST"));
        assert!(blocks(&settings, "/api/monitor/playlists/1", "PATCH"));
        assert!(blocks(&settings, "/api/download/url", "POST"));
        assert!(!blocks(&settings, "/api/monitor/playlists", "GET"));
        assert!(!blocks(&settings, "/api/tracks", "GET"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_the_mode_on_a_local_answer_stays_open() {
        let (dir, settings) = scratch("local", true);
        for path in LOCAL_ROUTES {
            assert!(!blocks(&settings, path, "GET"), "{path}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_the_mode_off_nothing_is_blocked() {
        let (dir, settings) = scratch("off", false);
        assert!(!blocks(&settings, "/api/monitor/playlists", "POST"));
        assert!(!blocks(&settings, "/api/download/url", "POST"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabling_is_refused_on_a_busy_queue_but_never_when_already_on() {
        let (dir, settings) = scratch("enable", false);
        // A non-boolean is a `400`, whatever the queue is doing.
        let err = validated_enable(&settings, &Value::from(1), false, false).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m == "library_only must be a boolean")
        );

        // Turning it on while downloads run is a `409` …
        let err = validated_enable(&settings, &Value::Bool(true), true, false).unwrap_err();
        assert!(matches!(err, ApiError::Conflict { ref detail, .. }
            if detail == "Wait for external music operations to finish before enabling library-only mode."));
        // … the same while the library upgrade is busy …
        let err = validated_enable(&settings, &Value::Bool(true), false, true).unwrap_err();
        assert!(matches!(err, ApiError::Conflict { .. }));
        // … but turning it *off* is always allowed.
        assert!(!validated_enable(&settings, &Value::Bool(false), true, true).unwrap());

        // Once it is on, a busy queue no longer refuses (it is already on).
        settings.set("library_only", Value::Bool(true));
        assert!(validated_enable(&settings, &Value::Bool(true), true, true).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
