//! Download slots kept for maintenance downloads (`RULE-10`, `FAIL-103`).
//!
//! Reproduces `downtify/maintenance/slots.py`. "Parallel downloads"
//! (`max_parallel_downloads`) bounds the songs being downloaded at once.
//! Maintenance downloads also download songs; with `maintenance_download_slots`
//! at 0 they share those slots with everything else, above 0 they get that many
//! slots of their own, so neither side waits for the other. While Focus is on,
//! the maintenance job (and "Replace audio") gets a pool of every slot, shared
//! and dedicated together.
//!
//! Waiting is a *wait*, never a failure: with every slot busy a job simply waits
//! its turn (`FAIL-103`).

use std::sync::{Arc, Mutex};

use downtify_core::settings::Settings;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::pause::QueuePause;

/// The setting's name.
pub const SETTING: &str = "maintenance_download_slots";
/// Most dedicated slots (the same ceiling slskd's own limit has).
pub const MAX_SLOTS: usize = 8;
/// Lowest "Parallel downloads".
pub const MIN_PARALLEL_DOWNLOADS: usize = 1;
/// Upper bound of the "Parallel downloads" setting.
pub const MAX_PARALLEL_DOWNLOADS: usize = 30;
/// The `max_parallel_downloads` default.
pub const DEFAULT_PARALLEL_DOWNLOADS: usize = 3;

/// The setting as a whole number from 0 (shared) to [`MAX_SLOTS`].
pub fn clamp_maintenance_slots(value: usize) -> usize {
    value.min(MAX_SLOTS)
}

/// Coerce and clamp a requested parallel-download count into
/// `[MIN_PARALLEL_DOWNLOADS, MAX_PARALLEL_DOWNLOADS]`, defaulting on a
/// non-number.
pub fn clamp_parallel_downloads(value: &Value) -> usize {
    let count = match value {
        Value::Number(number) => number.as_u64().map(|n| n as usize),
        Value::String(text) => text.trim().parse::<usize>().ok(),
        Value::Bool(flag) => Some(usize::from(*flag)),
        _ => None,
    };
    count
        .unwrap_or(DEFAULT_PARALLEL_DOWNLOADS)
        .clamp(MIN_PARALLEL_DOWNLOADS, MAX_PARALLEL_DOWNLOADS)
}

/// "Parallel downloads" from the settings.
pub fn parallel_downloads(settings: &Settings) -> usize {
    match settings.get("max_parallel_downloads") {
        Some(value) => clamp_parallel_downloads(&value),
        None => DEFAULT_PARALLEL_DOWNLOADS,
    }
}

/// How many slots maintenance downloads have to themselves (0: they share
/// "Parallel downloads").
pub fn dedicated(settings: &Settings) -> usize {
    let raw = settings.get(SETTING);
    let count = match raw {
        Some(Value::Number(number)) => number.as_u64().map(|n| n as usize),
        Some(Value::String(text)) => text.trim().parse::<usize>().ok(),
        Some(Value::Bool(flag)) => Some(usize::from(flag)),
        _ => None,
    };
    clamp_maintenance_slots(count.unwrap_or(0))
}

/// Every download slot: "Parallel downloads" and the dedicated ones.
pub fn total(settings: &Settings) -> usize {
    parallel_downloads(settings) + dedicated(settings)
}

/// The current pools; rebuilt whenever a slot setting changes.
#[derive(Debug)]
struct Pools {
    /// Bumped on every rebuild; a waiter that held a slot from an older epoch
    /// hands it back and re-picks.
    epoch: u64,
    /// The shared "Parallel downloads" slots.
    shared: Arc<Semaphore>,
    /// The dedicated maintenance slots, when the setting is on.
    maintenance_pool: Option<Arc<Semaphore>>,
    /// Every slot together, used for maintenance downloads while Focus is on.
    focus: Arc<Semaphore>,
}

#[derive(Debug)]
struct State {
    parallel: usize,
    maintenance: usize,
    epoch: u64,
    pools: Arc<Pools>,
}

/// The bounded-concurrency download pool.
pub struct SlotPool {
    settings: Arc<Settings>,
    pause: Arc<QueuePause>,
    state: Mutex<State>,
}

impl SlotPool {
    /// Build the pool over the shared settings and the queue switch.
    pub fn new(settings: Arc<Settings>, pause: Arc<QueuePause>) -> Self {
        let parallel = parallel_downloads(&settings);
        let maintenance = dedicated(&settings);
        let pools = Arc::new(build(0, parallel, maintenance));
        SlotPool {
            settings,
            pause,
            state: Mutex::new(State {
                parallel,
                maintenance,
                epoch: 0,
                pools,
            }),
        }
    }

    /// The "Parallel downloads" count right now.
    pub fn parallel(&self) -> usize {
        parallel_downloads(&self.settings)
    }

    /// The dedicated maintenance slots right now.
    pub fn maintenance(&self) -> usize {
        dedicated(&self.settings)
    }

    /// Every slot right now.
    pub fn total(&self) -> usize {
        self.parallel() + self.maintenance()
    }

    /// The pools for the current settings, rebuilding them when a slot setting
    /// changed.
    fn current(&self) -> Arc<Pools> {
        let parallel = parallel_downloads(&self.settings);
        let maintenance = dedicated(&self.settings);
        let mut state = self.state.lock().expect("slot pool lock");
        if state.parallel == parallel && state.maintenance == maintenance {
            return state.pools.clone();
        }
        let epoch = state.epoch + 1;
        let pools = Arc::new(build(epoch, parallel, maintenance));
        state.parallel = parallel;
        state.maintenance = maintenance;
        state.epoch = epoch;
        state.pools = pools.clone();
        pools
    }

    /// Wait for one download slot: a maintenance download takes a dedicated
    /// slot when the setting is on (or the shared slots for a *hand_fix*, such
    /// as "Replace audio"), and while Focus is on any download takes a slot of
    /// the every-slot pool.
    pub async fn acquire(&self, maintenance: bool, hand_fix: bool) -> Slot {
        loop {
            let pools = self.current();
            let focused = self.pause.focused();
            let semaphore = if focused {
                pools.focus.clone()
            } else if maintenance && !hand_fix {
                pools
                    .maintenance_pool
                    .clone()
                    .unwrap_or_else(|| pools.shared.clone())
            } else {
                pools.shared.clone()
            };
            let permit = semaphore
                .acquire_owned()
                .await
                .expect("download semaphore is never closed");
            // Another pool became the right one meanwhile: hand the slot back.
            let current = self.current();
            if current.epoch == pools.epoch && self.pause.focused() == focused {
                return Slot { _permit: permit };
            }
            drop(permit);
        }
    }
}

fn build(epoch: u64, parallel: usize, maintenance: usize) -> Pools {
    let parallel = parallel.max(MIN_PARALLEL_DOWNLOADS);
    Pools {
        epoch,
        shared: Arc::new(Semaphore::new(parallel)),
        maintenance_pool: (maintenance > 0).then(|| Arc::new(Semaphore::new(maintenance))),
        focus: Arc::new(Semaphore::new(parallel + maintenance)),
    }
}

/// One held download slot; the slot goes back to its pool when dropped.
#[derive(Debug)]
pub struct Slot {
    _permit: OwnedSemaphorePermit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn settings(parallel: Option<i64>, maintenance: Option<i64>) -> (Arc<Settings>, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-slots-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings::load(&dir);
        if let Some(value) = parallel {
            settings.set("max_parallel_downloads", Value::from(value));
        }
        if let Some(value) = maintenance {
            settings.set(SETTING, Value::from(value));
        }
        (Arc::new(settings), dir)
    }

    #[test]
    fn clamps_match_the_python_helpers() {
        assert_eq!(clamp_maintenance_slots(0), 0);
        assert_eq!(clamp_maintenance_slots(3), 3);
        assert_eq!(clamp_maintenance_slots(99), MAX_SLOTS);
        assert_eq!(clamp_parallel_downloads(&Value::from(0)), 1);
        assert_eq!(clamp_parallel_downloads(&Value::from(8)), 8);
        assert_eq!(
            clamp_parallel_downloads(&Value::from(100)),
            MAX_PARALLEL_DOWNLOADS
        );
        assert_eq!(
            clamp_parallel_downloads(&Value::from("abc")),
            DEFAULT_PARALLEL_DOWNLOADS
        );
    }

    #[tokio::test]
    async fn concurrency_is_bounded_by_the_setting() {
        let (settings, dir) = settings(Some(2), None);
        let pool = Arc::new(SlotPool::new(settings, Arc::new(QueuePause::new())));
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..6 {
            let pool = pool.clone();
            let running = running.clone();
            let peak = peak.clone();
            handles.push(tokio::spawn(async move {
                let _slot = pool.acquire(false, false).await;
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                running.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn maintenance_slots_are_separate() {
        let (settings, dir) = settings(Some(1), Some(1));
        let pool = Arc::new(SlotPool::new(settings, Arc::new(QueuePause::new())));
        assert_eq!(pool.parallel(), 1);
        assert_eq!(pool.maintenance(), 1);
        assert_eq!(pool.total(), 2);

        // A normal download holds the only shared slot.
        let hold = pool.acquire(false, false).await;
        // A maintenance download still goes, on its own slot.
        let maintenance = pool.acquire(true, false).await;
        drop(hold);
        drop(maintenance);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_dedicated_slots_maintenance_shares() {
        let (settings, dir) = settings(Some(2), Some(0));
        let pool = Arc::new(SlotPool::new(settings, Arc::new(QueuePause::new())));
        assert_eq!(pool.maintenance(), 0);
        // Two shared slots; the first normal and the maintenance one both go.
        let a = pool.acquire(false, false).await;
        let b = pool.acquire(true, false).await;
        drop(a);
        drop(b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn focus_opens_every_slot_to_maintenance() {
        let (settings, dir) = settings(Some(1), Some(1));
        let pause = Arc::new(QueuePause::new());
        let pool = Arc::new(SlotPool::new(settings, pause.clone()));
        pause.focus_on();
        // The focus pool is parallel + maintenance = 2, so two maintenance
        // downloads run together even though one dedicated slot exists.
        let a = pool.acquire(true, false).await;
        let b = pool.acquire(true, false).await;
        drop(a);
        drop(b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn changing_the_setting_rebuilds_the_pool() {
        let (settings, dir) = settings(Some(1), None);
        let pool = Arc::new(SlotPool::new(settings.clone(), Arc::new(QueuePause::new())));
        assert_eq!(pool.parallel(), 1);
        settings.set("max_parallel_downloads", Value::from(4));
        assert_eq!(pool.parallel(), 4);
        // Four now go at once.
        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(pool.acquire(false, false).await);
        }
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
