//! HTTP route groups.
//!
//! Three groups, merged in `build_router`: the system endpoints (`/api/version`,
//! `/api/health`, `/api/check_update`), the raw library file surface, and the
//! `/api/ws` live channel. The library file router is registered after the
//! system one so nothing shadows the historical file paths (see
//! `api-contracts/16-file-routes.md` §"Compatibility & deviations").

pub mod accounts;
pub mod acoustid;
pub mod auth;
pub mod backups;
pub mod covers;
pub mod diagnostics;
pub mod download_policy;
pub mod downloads;
pub mod files;
pub mod library;
pub mod library_tools;
pub mod likes;
pub mod maintenance;
pub mod monitor;
pub mod music_video;
pub mod navidrome_ratings;
pub mod notifications;
pub mod playlists;
pub mod queue;
pub mod radio;
pub mod saved_links;
pub mod search;
pub mod settings;
pub mod stats;
pub mod storage_quota;
pub mod stream;
pub mod subsonic;
pub mod system;
pub mod trash;
pub mod ws;

use downtify_core::config::server::API_PREFIX;

/// Prefix an API route path with the configured `server.apiPrefix`
/// (`RG-STEP-11`).
///
/// The prefix is projected from `config/downtify.config.json` into
/// `config::server::API_PREFIX` by `scripts/gen-config.mjs`, the same value the
/// Vue app hydrates from `src/generated/app-config.ts`, so one edit to the JSON
/// moves the backend's mount points and the frontend's calls together. Route
/// modules pass their **relative** path (a leading `/`), not the prefix.
pub fn api_path(path: &str) -> String {
    format!("{API_PREFIX}{path}")
}

#[cfg(test)]
mod tests {
    use downtify_core::config::server;

    use super::*;

    /// `RG-STEP-11`: the API prefix comes from the generated shared config, not
    /// a hand-coded literal, so a value set in `config/downtify.config.json`
    /// moves the backend and the frontend together.
    #[test]
    fn api_path_prefixes_the_configured_prefix() {
        assert!(API_PREFIX.starts_with('/'), "the prefix must be path-like");
        assert_eq!(api_path("/health"), format!("{API_PREFIX}/health"));
    }

    /// `RG-STEP-11`: every generated path constant is the configured prefix plus
    /// its relative path, so none drifts from the JSON source.
    #[test]
    fn generated_paths_share_the_api_prefix() {
        assert_eq!(server::HEALTH_PATH, api_path("/health"));
        assert_eq!(server::VERSION_PATH, api_path("/version"));
        assert_eq!(server::CHECK_UPDATE_PATH, api_path("/check_update"));
        assert_eq!(server::WS_PATH, api_path("/ws"));
    }
}
