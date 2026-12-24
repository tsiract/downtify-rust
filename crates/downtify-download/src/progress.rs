//! Live progress, pushed not polled (`RULE-12`).
//!
//! Reproduces the `progress` callback in `downtify/services/downloads.py`: the
//! downloader reports `(progress, message, provider)` and every report is pushed
//! to the accounts waiting on the job (and the admins) as a `downloading` event
//! over `/api/ws` (`API-30`). Nothing here polls.
//!
//! The bus carries a pluggable [`ProgressSink`] so the pipeline stays free of
//! the web layer: the server installs a sink that writes to
//! [`crate::ProgressBus`]'s connections.

use std::sync::{Arc, RwLock};

use serde::Serialize;
use serde_json::Value;

/// The job is waiting for a slot.
pub const STATUS_QUEUED: &str = "queued";
/// The job is downloading.
pub const STATUS_DOWNLOADING: &str = "downloading";
/// The job finished (or was skipped).
pub const STATUS_DONE: &str = "done";
/// The job failed (`services/downloads.py`'s `status='error'`).
pub const STATUS_ERROR: &str = "error";

/// One progress report for one job, in the shape the client expects.
#[derive(Debug, Clone, Serialize)]
pub struct ProgressEvent {
    /// The job's stable song identity, so a client can key on it.
    pub song_id: String,
    /// The song's metadata (only its waiters and the admins see it).
    pub song: Value,
    /// The accounts waiting on the job (`user_ids`); empty means broadcast.
    pub user_ids: Vec<i64>,
    /// How far along, 0–100.
    pub progress: f64,
    /// A human note (the provider chosen, a skip reason …).
    pub message: String,
    /// The provider that fetched the audio, once known.
    pub provider: String,
    /// The stored library path, once the job produced (or found) a file.
    pub filename: String,
    /// `queued`, `downloading`, `done` or `error`.
    pub status: String,
}

impl ProgressEvent {
    /// A report with empty message/provider/filename, for a status change.
    pub fn new(song_id: impl Into<String>, song: Value, status: impl Into<String>) -> Self {
        ProgressEvent {
            song_id: song_id.into(),
            song,
            user_ids: Vec::new(),
            progress: 0.0,
            message: String::new(),
            provider: String::new(),
            filename: String::new(),
            status: status.into(),
        }
    }

    /// Set the progress fraction.
    pub fn with_progress(mut self, progress: f64) -> Self {
        self.progress = progress;
        self
    }

    /// Set the note.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    /// Set the provider.
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = provider.into();
        self
    }

    /// Set the stored library path.
    pub fn with_filename(mut self, filename: impl Into<String>) -> Self {
        self.filename = filename.into();
        self
    }

    /// Set the waiting accounts.
    pub fn with_users(mut self, user_ids: Vec<i64>) -> Self {
        self.user_ids = user_ids;
        self
    }
}

/// Where progress reports go. The server installs one that writes to the
/// `/api/ws` connections of the job's waiters and the admins.
pub trait ProgressSink: Send + Sync {
    /// Push one report.
    fn publish(&self, event: ProgressEvent);
}

/// A sink that drops everything (the pipeline's default when no server is
/// attached).
#[derive(Debug, Default)]
pub struct NoopSink;

impl ProgressSink for NoopSink {
    fn publish(&self, _event: ProgressEvent) {}
}

/// The shared progress fan-out: every job reports through here and the installed
/// sink delivers the reports.
#[derive(Clone)]
pub struct ProgressBus {
    sink: Arc<RwLock<Arc<dyn ProgressSink>>>,
}

impl Default for ProgressBus {
    fn default() -> Self {
        ProgressBus::new()
    }
}

impl ProgressBus {
    /// A bus that drops every report.
    pub fn new() -> Self {
        ProgressBus {
            sink: Arc::new(RwLock::new(Arc::new(NoopSink))),
        }
    }

    /// A bus that hands every report to `sink`.
    pub fn with_sink(sink: Arc<dyn ProgressSink>) -> Self {
        ProgressBus {
            sink: Arc::new(RwLock::new(sink)),
        }
    }

    /// Replace the sink.
    pub fn set_sink(&self, sink: Arc<dyn ProgressSink>) {
        *self.sink.write().expect("progress lock") = sink;
    }

    /// Push one report through the installed sink.
    pub fn publish(&self, event: ProgressEvent) {
        let sink = self.sink.read().expect("progress lock").clone();
        sink.publish(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<ProgressEvent>>,
    }

    impl ProgressSink for Recorder {
        fn publish(&self, event: ProgressEvent) {
            self.seen.lock().unwrap().push(event);
        }
    }

    #[test]
    fn a_bus_without_a_sink_drops_reports() {
        let bus = ProgressBus::new();
        // Nothing to assert but that it does not panic.
        bus.publish(ProgressEvent::new(
            "a",
            serde_json::json!({}),
            STATUS_QUEUED,
        ));
    }

    #[test]
    fn reports_reach_the_installed_sink() {
        let recorder = Arc::new(Recorder::default());
        let bus = ProgressBus::with_sink(recorder.clone());
        bus.publish(
            ProgressEvent::new(
                "song-1",
                serde_json::json!({ "name": "A" }),
                STATUS_DOWNLOADING,
            )
            .with_progress(42.5)
            .with_message("youtube")
            .with_provider("youtube")
            .with_users(vec![7]),
        );
        let seen = recorder.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].song_id, "song-1");
        assert_eq!(seen[0].progress, 42.5);
        assert_eq!(seen[0].provider, "youtube");
        assert_eq!(seen[0].user_ids, vec![7]);
        assert_eq!(seen[0].status, STATUS_DOWNLOADING);
    }

    #[test]
    fn the_sink_can_be_replaced() {
        let first = Arc::new(Recorder::default());
        let second = Arc::new(Recorder::default());
        let bus = ProgressBus::with_sink(first.clone());
        bus.set_sink(second.clone());
        bus.publish(ProgressEvent::new(
            "a",
            serde_json::json!({}),
            STATUS_QUEUED,
        ));
        assert!(first.seen.lock().unwrap().is_empty());
        assert_eq!(second.seen.lock().unwrap().len(), 1);
    }
}
