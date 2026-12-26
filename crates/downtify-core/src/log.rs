//! Where the server keeps its log file, and when this process started.
//!
//! Ports the storage half of `downtify/core/log.py`: the file's location under
//! the data folder and the rotation cap. The terminal/file sinks themselves are
//! installed by the server crate ([`downtify_server::logging`]), which owns the
//! `tracing` subscriber; this module only defines the path both sides agree on,
//! so Export diagnostics can read back what the server wrote.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

/// Folder under the data directory that holds the log (`LOG_DIRNAME`).
pub const LOG_DIRNAME: &str = "logs";
/// The log file's name (`LOG_FILENAME`).
pub const LOG_FILENAME: &str = "downtify.log";
/// The log file starts over past this size; one older file is kept, so the
/// logs take about 10 MB at most (`LOG_ROTATE_BYTES`).
pub const LOG_ROTATE_BYTES: u64 = 5_000_000;

/// The current log file in `data_dir` (it may not exist yet) (`log_file_path`).
pub fn log_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(LOG_DIRNAME).join(LOG_FILENAME)
}

/// When this process started (`STARTED_AT`), seeded at startup and read for the
/// report's `Running for` fact.
static STARTED_AT: OnceLock<Instant> = OnceLock::new();

/// The instant this process started. Seeded on the first call, which the
/// server's logging setup makes early at startup.
pub fn started_at() -> Instant {
    *STARTED_AT.get_or_init(Instant::now)
}

/// Seed [`started_at`] now, if it is not already set (startup marker).
pub fn mark_started() {
    let _ = STARTED_AT.get_or_init(Instant::now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_file_sits_under_a_logs_folder() {
        assert_eq!(
            log_file_path(Path::new("/data")),
            PathBuf::from("/data/logs/downtify.log")
        );
    }
}
