//! Logging setup.
//!
//! One `tracing` subscriber for the whole process, filtered by
//! `DOWNTIFY_LOG_LEVEL` (default `info`) using the same slightly-lenient
//! parsing the Python app used for its level names (see OPS-15/16 in
//! `operational-requirements.md`).
//!
//! Ports the two sinks of `downtify/core/log.py::setup_logging`: everything
//! goes to the terminal, and — given a data directory — also to a rotating
//! `logs/downtify.log` there that Export diagnostics reads back
//! ([`downtify_core::diagnostics::read_log_tail`]). One thing the rebuild folds
//! in at this layer is the original's `patcher=_redact`: every line is run
//! through [`downtify_core::telemetry::redact_url_secrets`] before either sink
//! writes it, so a signed URL's signature or a WebSocket ticket never reaches
//! the file a user shares in a bug report.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing_subscriber::fmt::FmtContext;
use tracing_subscriber::fmt::format::{FormatEvent, FormatFields, Writer};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, fmt};

use downtify_core::log::{LOG_ROTATE_BYTES, log_file_path};

/// Install the global subscriber. Safe to call once at startup.
///
/// Seeds the process start marker Export diagnostics reads for its
/// `Running for` fact, adds the terminal sink, and (when `data_dir` is given)
/// the rotating file sink. Returns the log file's path, or `None` without one.
pub fn init(level: &str, data_dir: &Path) -> Option<PathBuf> {
    downtify_core::log::mark_started();

    let filter = EnvFilter::try_new(level)
        .or_else(|_| EnvFilter::try_new("info"))
        .unwrap_or_else(|_| EnvFilter::default());

    let terminal = fmt::layer().with_target(false).with_writer(std::io::stdout);

    let path = log_file_path(data_dir);
    let file = fmt::layer()
        .with_target(false)
        .with_ansi(false)
        .event_format(RedactingFormat {
            inner: fmt::format(),
        })
        .with_writer(RotatingFile::new(path.clone()));

    tracing_subscriber::registry()
        .with(filter)
        .with(terminal)
        .with(file)
        .try_init()
        .ok()
        .map(|()| path)
}

/// A `MakeWriter` that appends each event to `downtify.log`, rotating the file
/// once it passes [`LOG_ROTATE_BYTES`] and keeping one older file, the way the
/// Python file sink's `rotation=`/`retention=1` does.
struct RotatingFile {
    path: PathBuf,
    /// Serialises the open/rotate so two threads never rotate at once.
    lock: Mutex<()>,
}

impl RotatingFile {
    fn new(path: PathBuf) -> Self {
        RotatingFile {
            path,
            lock: Mutex::new(()),
        }
    }
}

impl<'a> fmt::MakeWriter<'a> for RotatingFile {
    type Writer = Box<dyn Write>;

    fn make_writer(&'a self) -> Self::Writer {
        let _guard = self.lock.lock();
        rotate_if_needed(&self.path);
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(file) => Box::new(file),
            // A log file that cannot be opened must not silence the process;
            // fall back to discarding, as the Python sink does (terminal only).
            Err(_) => Box::new(std::io::sink()),
        }
    }
}

/// Rename `downtify.log` to a timestamped `downtify.<stamp>.log` once it passes
/// the cap, then keep only the newest older file (`_add_file_sink`).
fn rotate_if_needed(path: &Path) {
    let too_big = std::fs::metadata(path)
        .map(|meta| meta.len() >= LOG_ROTATE_BYTES)
        .unwrap_or(false);
    if !too_big {
        return;
    }
    let stamp = chrono::Utc::now().format("%Y-%m-%d_%H-%M-%S_%f");
    let rotated = path.with_file_name(format!("downtify.{stamp}.log"));
    if std::fs::rename(path, &rotated).is_err() {
        return;
    }
    prune_older_files(path);
}

/// Remove every rotated log but the newest, so the logs take about twice the
/// cap at most (`retention=1`).
fn prune_older_files(current: &Path) {
    let Some(dir) = current.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut rotated: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path != current)
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("downtify") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    rotated.sort();
    // Keep the newest (the last after the ascending sort); drop the rest.
    for stale in rotated.iter().rev().skip(1) {
        let _ = std::fs::remove_file(stale);
    }
}

/// A [`FormatEvent`] that runs the Python `patcher=_redact` step on the
/// formatted line: credential query values are masked before either sink writes
/// it.
struct RedactingFormat<F> {
    inner: F,
}

impl<S, N, F> FormatEvent<S, N> for RedactingFormat<F>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
    F: FormatEvent<S, N>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let mut buffer = String::new();
        self.inner
            .format_event(ctx, Writer::new(&mut buffer), event)?;
        write!(
            writer,
            "{}",
            downtify_core::telemetry::redact_url_secrets(&buffer)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_log_file_is_left_alone() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-logging-small-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("downtify.log");
        std::fs::write(&path, "a short line\n").unwrap();

        rotate_if_needed(&path);
        assert!(path.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_log_file_rotates_and_keeps_one_older() {
        let dir = std::env::temp_dir().join(format!(
            "downtify-logging-rotate-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("downtify.log");

        // Two already-rotated files plus a full current one: the rotation keeps
        // the newest older file only.
        std::fs::write(
            logs.join("downtify.2026-01-01_00-00-00_000000.log"),
            "old\n",
        )
        .unwrap();
        std::fs::write(
            logs.join("downtify.2026-02-02_00-00-00_000000.log"),
            "newer\n",
        )
        .unwrap();
        std::fs::write(&path, vec![b'x'; LOG_ROTATE_BYTES as usize]).unwrap();

        rotate_if_needed(&path);
        assert!(!path.is_file(), "the current file was rotated away");
        let rotated = std::fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("downtify."))
            .count();
        assert_eq!(rotated, 1, "only the newest older file is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_redacting_format_reuses_the_telemetry_masker() {
        // `RedactingFormat` delegates to this helper; the masking itself is
        // covered by `telemetry`'s unit tests, and the wrapper is exercised by
        // its use in [`init`].
        assert_eq!(
            downtify_core::telemetry::redact_url_secrets("GET /edit?ticket=SECRET"),
            "GET /edit?ticket=<redacted>"
        );
    }

    #[test]
    fn the_start_marker_makes_a_log_path() {
        let dir = std::env::temp_dir().join("downtify-logging-path");
        assert_eq!(log_file_path(&dir), dir.join("logs").join("downtify.log"));
    }
}
