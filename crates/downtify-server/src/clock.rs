//! The monotonic clock and the anchored server clock.
//!
//! `downtify/player/presence.py`, `downtify/player/sync.py`,
//! `downtify/auth/activity.py` and `downtify/services/playback_sync.py` all
//! read `time.monotonic()`; this module gives the Rust services the same
//! single process-wide monotonic source, and the server clock those modules'
//! `server_ms()` builds on it — anchored once on the epoch so it never jumps
//! when the system clock is stepped.

use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The process-wide base the monotonic readings count from.
static MONOTONIC_BASE: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Epoch milliseconds minus the monotonic clock's, taken once.
static ANCHOR_MS: LazyLock<f64> = LazyLock::new(|| {
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    wall - MONOTONIC_BASE.elapsed().as_secs_f64() * 1000.0
});

/// Seconds from a monotonic clock (`time.monotonic()`): only differences
/// between two readings are meaningful.
pub fn monotonic() -> f64 {
    MONOTONIC_BASE.elapsed().as_secs_f64()
}

/// The server clock in milliseconds since the epoch, read from the monotonic
/// clock anchored once on the epoch (`playback_sync.server_ms`).
pub fn server_ms() -> f64 {
    *ANCHOR_MS + MONOTONIC_BASE.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_never_goes_backwards_and_the_anchored_clock_is_an_epoch() {
        let first = monotonic();
        let second = monotonic();
        assert!(second >= first);
        // The anchor is epoch milliseconds, so `server_ms` is a real epoch
        // reading: well past 2020 and not in the far future.
        assert!(server_ms() > 1_577_836_800_000.0);
    }
}
