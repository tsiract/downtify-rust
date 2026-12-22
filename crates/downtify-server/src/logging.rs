//! Logging setup.
//!
//! One `tracing` subscriber for the whole process, filtered by
//! `DOWNTIFY_LOG_LEVEL` (default `info`) using the same slightly-lenient
//! parsing the Python app used for its level names (see OPS-15/16 in
//! `operational-requirements.md`).

use tracing_subscriber::EnvFilter;

/// Install the global subscriber. Safe to call once at startup.
pub fn init(level: &str) {
    let filter = EnvFilter::try_new(level)
        .or_else(|_| EnvFilter::try_new("info"))
        .unwrap_or_else(|_| EnvFilter::default());

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
