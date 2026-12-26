//! Downtify domain core.
//!
//! Technology-neutral building blocks shared by every binary crate: the
//! centralized configuration projected from `config/downtify.config.json`
//! (see [`generated`]), the runtime environment surface ([`env`]), the ranked
//! authorization scope model ([`scopes`]), library path confinement
//! ([`paths`]) and the shared error type ([`error`]).
//!
//! Nothing here depends on the web layer; it is the part of the rebuild that
//! must not drift from the documented contracts.

pub mod backup;
pub mod diagnostics;
pub mod env;
pub mod error;
pub mod fs_suggest;
pub mod log;
pub mod memory;
pub mod naming;
pub mod paths;
pub mod scopes;
pub mod settings;
pub mod telemetry;

/// Constants generated from `config/downtify.config.json` by
/// `scripts/gen-config.mjs`. Read them as `generated::server::DEFAULT_PORT`,
/// never hard-code the value anywhere else.
#[path = "generated/config.rs"]
pub mod generated;

/// Re-export of [`generated`] under the name the rest of the workspace uses.
pub use generated as config;
