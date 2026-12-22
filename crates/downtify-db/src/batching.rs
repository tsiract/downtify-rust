//! Bounded write batching (DATA-00-8).
//!
//! A start-up pass over tens of thousands of rows must not pay an
//! open/commit per row. The layer holds one connection open around a run of
//! writes and commits every [`BATCH_ROWS`] rows or [`BATCH_SECS`] seconds,
//! whichever comes first. A failure rolls back only the current batch; earlier
//! batches are already committed.

use std::time::Instant;

/// Commit after this many rows, whichever comes first.
pub const BATCH_ROWS: usize = 500;
/// Commit after this many seconds, whichever comes first.
pub const BATCH_SECS: f64 = 0.5;

/// Tracks rows and elapsed time between commits.
#[derive(Debug)]
pub struct BatchClock {
    started: Instant,
    rows: usize,
}

impl Default for BatchClock {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchClock {
    /// A clock anchored at the current instant with zero rows.
    pub fn new() -> Self {
        BatchClock {
            started: Instant::now(),
            rows: 0,
        }
    }

    /// Record one more written row and report whether the current batch should
    /// be committed. Resets the window when it returns `true`.
    pub fn tick(&mut self) -> bool {
        self.rows += 1;
        if self.rows >= BATCH_ROWS || self.started.elapsed().as_secs_f64() >= BATCH_SECS {
            self.reset();
            return true;
        }
        false
    }

    /// Commit unconditionally and reset the window (end of a run).
    pub fn flush(&mut self) -> bool {
        let pending = self.rows > 0;
        self.reset();
        pending
    }

    fn reset(&mut self) {
        self.started = Instant::now();
        self.rows = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_every_batch_rows() {
        let mut clock = BatchClock::new();
        for i in 1..BATCH_ROWS {
            assert!(!clock.tick(), "row {i} should not commit");
        }
        assert!(clock.tick(), "the {BATCH_ROWS}th row commits");
    }

    #[test]
    fn flush_reports_pending_rows() {
        let mut clock = BatchClock::new();
        assert!(!clock.flush(), "nothing pending on a fresh clock");
        clock.tick();
        assert!(clock.flush(), "one pending row flushes");
        assert!(!clock.flush(), "the window resets after flushing");
    }
}
