//! HTTP route groups.
//!
//! Three groups, merged in `build_router`: the system endpoints (`/api/version`,
//! `/api/health`, `/api/check_update`), the raw library file surface, and the
//! `/api/ws` live channel. The library file router is registered after the
//! system one so nothing shadows the historical file paths (see
//! `api-contracts/16-file-routes.md` §"Compatibility & deviations").

pub mod accounts;
pub mod auth;
pub mod downloads;
pub mod files;
pub mod library;
pub mod monitor;
pub mod music_video;
pub mod queue;
pub mod stream;
pub mod system;
pub mod ws;
