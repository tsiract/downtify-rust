//! Bundle selected library files into one streamed ZIP download.
//!
//! Reproduces `downtify/library/archive.py` (see
//! `api-contracts/16-file-routes.md` §"ZIP streaming internals"): entries are
//! **stored**, not deflated (audio doesn't compress), and the archive is written
//! as it streams — the writer runs on a dedicated blocking thread and its bytes
//! are handed to the response through a bounded channel, so a multi-gigabyte
//! selection never lands in memory or a temp file. The size is not known up
//! front, so there is no `Content-Length`; the writer emits data descriptors.
//!
//! Selections are handed out as short-lived, single-use tickets: the file list
//! arrives in a POST body and the browser then navigates to the ticket.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::Response;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::auth::random_token;

/// Hard cap on one archive request, mirroring the batch-delete cap (an
/// accidental "select everything" on a huge library shouldn't build a ZIP
/// nobody can use).
pub const MAX_ARCHIVE_FILES: usize = 2000;

/// How long a prepared selection stays downloadable.
pub const TICKET_TTL_SECONDS: u64 = 300;

/// Bytes buffered before a chunk is handed to the response.
const CHUNK_SIZE: usize = 256 * 1024;

/// How many chunks may be in flight between the writer and the response.
const CHANNEL_DEPTH: usize = 8;

/// Short-lived, single-use tickets for prepared archive selections.
#[derive(Debug)]
pub struct ArchiveStore {
    ttl: u64,
    tickets: HashMap<String, (u64, Vec<(String, PathBuf)>)>,
}

impl Default for ArchiveStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ArchiveStore {
    /// A store with the documented TTL.
    pub fn new() -> Self {
        ArchiveStore {
            ttl: TICKET_TTL_SECONDS,
            tickets: HashMap::new(),
        }
    }

    /// Register a selection and return its ticket.
    pub fn create(&mut self, entries: Vec<(String, PathBuf)>) -> String {
        self.prune();
        let token = random_token(16);
        self.tickets.insert(token.clone(), (now_unix(), entries));
        token
    }

    /// Claim a ticket. `None` when unknown, already used or expired.
    pub fn pop(&mut self, token: &str) -> Option<Vec<(String, PathBuf)>> {
        self.prune();
        self.tickets.remove(token).map(|(_, entries)| entries)
    }

    fn prune(&mut self) {
        let cutoff = now_unix().saturating_sub(self.ttl);
        self.tickets.retain(|_, (created, _)| *created >= cutoff);
    }
}

/// Name for the downloaded ZIP, stamped so repeats don't collide
/// (`downtify-library-YYYYMMDD-HHMMSS.zip`). Stamped in UTC for a deterministic
/// name.
pub fn archive_filename() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day, hour, minute, second) = utc_breakdown(now as i64);
    format!("downtify-library-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}.zip")
}

/// Stream a ZIP of `entries` (`name` inside the archive → source file) as the
/// HTTP response described by API-32-06.
pub fn zip_response(entries: Vec<(String, PathBuf)>, filename: String) -> Response {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(CHANNEL_DEPTH);

    std::thread::spawn(move || {
        let writer = ChannelWriter { tx };
        let mut zip = zip::ZipWriter::new_stream(writer);
        let mut written = 0usize;

        for (name, path) in entries {
            // Open the source before the entry so an unreadable file never
            // leaves a stray header behind; skip rather than fail the whole
            // download, which is already in progress.
            let mut file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(err) => {
                    tracing::warn!("library archive: skipping {}: {err}", path.display());
                    continue;
                }
            };
            let size = file.metadata().map(|m| m.len()).unwrap_or(0);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(size >= u32::MAX as u64);
            if let Err(err) = zip.start_file(&name, options) {
                tracing::warn!("library archive: entry {name} failed: {err}");
                continue;
            }
            if let Err(err) = std::io::copy(&mut file, &mut zip) {
                tracing::warn!("library archive: copying {name} failed: {err}");
                continue;
            }
            written += 1;
        }

        if let Err(err) = zip.finish() {
            tracing::warn!("library archive: finishing failed: {err}");
        }
        tracing::info!("library archive: streamed {written} file(s)");
    });

    let body = Body::from_stream(ReceiverStream::new(rx));
    Response::builder()
        .status(200)
        .header(CONTENT_TYPE, "application/zip")
        .header(
            CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(CACHE_CONTROL, "no-store")
        .body(body)
        .expect("archive response builds")
}

/// A `Write` sink that forwards bytes to the response channel.
struct ChannelWriter {
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let chunk = Bytes::copy_from_slice(buf);
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client gone"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The buffered-chunk size, exposed so a caller can reason about memory.
pub const fn chunk_size() -> usize {
    CHUNK_SIZE
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Break a Unix timestamp into UTC `(year, month, day, hour, minute, second)`.
/// Howard Hinnant's civil-from-days algorithm.
fn utc_breakdown(unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let hour = (secs / 3600) as u32;
    let minute = ((secs % 3600) / 60) as u32;
    let second = (secs % 60) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day, hour, minute, second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_formats_as_1970() {
        assert_eq!(utc_breakdown(0), (1970, 1, 1, 0, 0, 0));
    }

    #[test]
    fn known_timestamp() {
        // 2021-01-01T00:00:00Z
        assert_eq!(utc_breakdown(1_609_459_200), (2021, 1, 1, 0, 0, 0));
    }

    #[test]
    fn tickets_are_single_use() {
        let mut store = ArchiveStore::new();
        let token = store.create(vec![("a.mp3".into(), PathBuf::from("/tmp/a.mp3"))]);
        assert!(store.pop(&token).is_some());
        assert!(store.pop(&token).is_none());
    }
}
