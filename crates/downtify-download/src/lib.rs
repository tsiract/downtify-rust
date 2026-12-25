//! The download pipeline (`RG-STEP-05`, `RES-02`, `RES-11`).
//!
//! The Rust home of the Python `downtify/downloads/` package and the
//! `downtify/maintenance/` slot/pause machinery (`TA-206`). It owns:
//!
//! * [`staging`] — the `in-progress/` → `completed/` folder that guarantees no
//!   half-finished file is ever inside the music folder (`FAIL-113`);
//! * [`pause`] — the three distinct holds: the queue pause (user), the focus
//!   lock (maintenance) and the memory guard (`RULE-11`);
//! * [`slots`] — the bounded-concurrency pool: "Parallel downloads" plus the
//!   separate maintenance slots (`RULE-10`, `FAIL-103`);
//! * [`disk_guard`] — pause (never fail) when free space drops below the
//!   configured limit, resume above it (`FAIL-104`, `OPS-06`);
//! * [`queue`] — the persistent, resumable queue restored at startup with a
//!   staggered ramp-up (`RULE-09`), and the bounded-concurrency worker;
//! * [`progress`] — the live progress events pushed to clients, never polled
//!   (`RULE-12`);
//! * [`driver`] — the acquisition half: the [`driver::Acquire`] boundary and
//!   the concrete yt-dlp driver (`RES-02`) with the yt-dlp health signal
//!   (`RES-11`).
//!
//! The crate depends only on `downtify-core`, `downtify-db` and
//! `downtify-sources`, so it stays independently testable.

pub mod disk_guard;
pub mod driver;
pub mod error;
pub mod pause;
pub mod progress;
pub mod queue;
pub mod slots;
pub mod staging;
pub mod still_missing;

pub use disk_guard::{
    Decision, DiskGuard, DiskWatch, Low, disk_usage, free_space, lowest, min_free_gb,
};
pub use driver::{Acquire, AcquireRequest, Acquired, VideoRequest, YtDlpDriver, YtdlpHealth};
pub use error::{DownloadError, Result};
pub use pause::{MemoryLevel, QueuePause, QueueState, QueueStatus};
pub use progress::{ProgressBus, ProgressEvent, ProgressSink};
pub use queue::{DownloadQueue, JobOutcome, QueueOptions, RestoreReport};
pub use slots::{Slot, SlotPool, clamp_maintenance_slots};
pub use staging::{COMPLETED, IN_PROGRESS, JobFolder, Staging, move_into_place};
