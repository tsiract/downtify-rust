//! Downloads and watch checks follow the memory, and Downtify learns how much
//! memory each kind of work takes.
//!
//! Ports `downtify/maintenance/memory_guard.py`. The coordinator already reads
//! the memory every few seconds and turns it into a level
//! ([`downtify_core::memory::MemoryLevel`]); this hands the same level to the
//! download queue (`QueuePause::set_memory`): `careful` runs at most half the
//! Parallel downloads, `hold` starts nothing new (what runs goes on). Both lift
//! by themselves as memory comes back down; nothing is cancelled. It also keeps
//! what each kind of work used ([`UsageStats`]) so the Maintenance page can say
//! how much memory to give Downtify.
//!
//! `careful_cap` is the one the queue already knows and exports
//! ([`downtify_download::pause::careful_cap`]); re-exported here so the module's
//! surface matches the Python one. [`memory_guard_tick`] ports
//! `web/routes/maintenance.py:memory_guard_tick` — the route module is not
//! ported yet, so the loop lives here until it is.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use downtify_download::pause::MemoryLevel;
pub use downtify_download::pause::careful_cap;

/// One GiB (`GB = 1024**3`).
pub const GB: i64 = 1024 * 1024 * 1024;
/// The settings file's name (`FILE_NAME`).
pub const FILE_NAME: &str = "memory_usage.json";
/// Runs kept per kind of work (`RUNS_KEPT`).
pub const RUNS_KEPT: usize = 20;
/// A run seen in fewer readings than this is too short to count (`MIN_SAMPLES`).
pub const MIN_SAMPLES: i64 = 2;
/// The same advice is sent at most this often for the same work
/// (`NOTICE_SECONDS`).
pub const NOTICE_SECONDS: f64 = 24.0 * 3600.0;

/// The label of the idle kind (`IDLE`).
pub const IDLE: &str = "idle";
/// The label of the downloading kind (`DOWNLOADS`).
pub const DOWNLOADS: &str = "downloads";
/// The label of the full-downloading kind (`DOWNLOADS_FULL`).
pub const DOWNLOADS_FULL: &str = "downloads_full";
/// The label of the watch-check kind (`WATCH_CHECKS`).
pub const WATCH_CHECKS: &str = "watch_checks";
/// The prefix of a heavy-job label (`JOB_PREFIX`).
pub const JOB_PREFIX: &str = "job:";

/// The level mark a recommendation aims under: the usual highest use should stay
/// below `careful` (70% of the budget) (`_CAREFUL_SHARE`).
const CAREFUL_SHARE: f64 = 0.70;
/// With a container limit, the automatic budget is 85% of it
/// (`_AUTO_SHARE_OF_LIMIT`).
const AUTO_SHARE_OF_LIMIT: f64 = 0.85;
/// A recommendation above this share of the machine's memory can't be met by a
/// bigger limit alone (`_MACHINE_SHARE`).
const MACHINE_SHARE: f64 = 0.9;

/// What was running at one reading (`Activity`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    pub downloads: usize,
    pub slots: usize,
    pub checks: usize,
    pub jobs: Vec<String>,
}

impl Activity {
    /// The kinds of work in this reading (`Activity.labels`): idle when nothing
    /// is on.
    pub fn labels(&self) -> BTreeSet<String> {
        let mut labels = BTreeSet::new();
        if self.downloads > 0 {
            labels.insert(DOWNLOADS.to_string());
            if self.slots > 0 && self.downloads >= self.slots {
                labels.insert(DOWNLOADS_FULL.to_string());
            }
        }
        if self.checks > 0 {
            labels.insert(WATCH_CHECKS.to_string());
        }
        for kind in &self.jobs {
            labels.insert(format!("{JOB_PREFIX}{kind}"));
        }
        if labels.is_empty() {
            labels.insert(IDLE.to_string());
        }
        labels
    }
}

/// A container memory limit, in whole GB, that keeps *peak* below `careful`
/// with the automatic budget (`limit_for`).
pub fn limit_for(peak: i64) -> i64 {
    let value = (peak as f64 / (CAREFUL_SHARE * AUTO_SHARE_OF_LIMIT) / GB as f64).ceil();
    (value as i64).max(1)
}

/// A Memory budget, in whole GB, that keeps *peak* below `careful`
/// (`budget_for`).
pub fn budget_for(peak: i64) -> i64 {
    let value = (peak as f64 / CAREFUL_SHARE / GB as f64).ceil();
    (value as i64).max(1)
}

/// A size as `4.0 GB` / `512 MB`, or `?` when unknown (`gb_text`).
pub fn gb_text(size: Option<i64>) -> String {
    let Some(size) = size else {
        return "?".to_string();
    };
    if size >= GB {
        format!("{:.1} GB", size as f64 / GB as f64)
    } else {
        format!("{:.0} MB", size as f64 / (1024.0 * 1024.0))
    }
}

/// A run of one kind going on now (`UsageStats._open`).
#[derive(Debug, Clone)]
struct OpenRun {
    peak: i64,
    total: i64,
    samples: i64,
    started: f64,
}

/// A finished run of one kind (`UsageStats._runs`).
#[derive(Debug, Clone)]
struct FinishedRun {
    peak: i64,
    mean: i64,
    seconds: i64,
    ended_at: f64,
}

/// The mutable half of [`UsageStats`] behind its lock.
#[derive(Debug, Default)]
struct StatsInner {
    path: Option<PathBuf>,
    /// Finished runs per kind, oldest first.
    runs: BTreeMap<String, Vec<FinishedRun>>,
    /// The run of each kind going on now.
    open: BTreeMap<String, OpenRun>,
    /// When each piece of advice was last sent (wall clock).
    notices: BTreeMap<String, f64>,
}

/// Memory per kind of work, as runs: a run of a kind lasts while it is seen at
/// every reading, and keeps its highest and its average use (`UsageStats`).
/// Saved to a small JSON file next to the databases; safe from any thread.
pub struct UsageStats {
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    inner: Mutex<StatsInner>,
}

impl Default for UsageStats {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageStats {
    /// Build with the wall clock (`UsageStats.__init__`).
    pub fn new() -> Self {
        Self::with_clock(Arc::new(wall_seconds))
    }

    /// Build with an injected clock (Python's `clock=`).
    pub fn with_clock(clock: Arc<dyn Fn() -> f64 + Send + Sync>) -> Self {
        UsageStats {
            clock,
            inner: Mutex::new(StatsInner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StatsInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Load what was saved at *path* (a missing or broken file just starts
    /// empty) and save there from now on (`configure`).
    pub fn configure(&self, path: &Path) {
        let mut inner = self.lock();
        inner.path = Some(path.to_path_buf());
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(raw) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let Some(obj) = raw.as_object() else {
            return;
        };
        if let Some(Value::Object(runs)) = obj.get("runs") {
            for (key, rows) in runs {
                let Some(rows) = rows.as_array() else {
                    continue;
                };
                let kept: Vec<FinishedRun> = rows.iter().filter_map(valid_run).collect();
                if kept.is_empty() {
                    continue;
                }
                let start = kept.len().saturating_sub(RUNS_KEPT);
                inner.runs.insert(key.clone(), kept[start..].to_vec());
            }
        }
        if let Some(Value::Object(notices)) = obj.get("notices") {
            inner.notices = notices
                .iter()
                .filter_map(|(key, value)| value.as_f64().map(|n| (key.clone(), n)))
                .collect();
        }
    }

    /// Write the file (never raises) (`save`).
    pub fn save(&self) {
        let (path, text) = {
            let inner = self.lock();
            let Some(path) = inner.path.clone() else {
                return;
            };
            let runs: serde_json::Map<String, Value> = inner
                .runs
                .iter()
                .map(|(key, rows)| {
                    (
                        key.clone(),
                        Value::Array(rows.iter().map(finished_value).collect()),
                    )
                })
                .collect();
            let notices: serde_json::Map<String, Value> = inner
                .notices
                .iter()
                .map(|(key, value)| (key.clone(), json!(value)))
                .collect();
            let mut obj = serde_json::Map::new();
            obj.insert("runs".to_string(), Value::Object(runs));
            obj.insert("notices".to_string(), Value::Object(notices));
            (path, Value::Object(obj).to_string())
        };
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// Add one reading for the kinds of work in *labels*; whether a run ended
    /// (and so whether to save) (`sample`).
    pub fn sample(&self, used: Option<i64>, labels: &BTreeSet<String>) -> bool {
        let Some(used) = used else {
            return false;
        };
        let now = (self.clock)();
        let mut inner = self.lock();
        for label in labels {
            match inner.open.get_mut(label) {
                None => {
                    inner.open.insert(
                        label.clone(),
                        OpenRun {
                            peak: used,
                            total: used,
                            samples: 1,
                            started: now,
                        },
                    );
                }
                Some(run) => {
                    run.peak = run.peak.max(used);
                    run.total += used;
                    run.samples += 1;
                }
            }
        }
        let stale: Vec<String> = inner
            .open
            .keys()
            .filter(|label| !labels.contains(*label))
            .cloned()
            .collect();
        let mut ended = false;
        for label in stale {
            let Some(run) = inner.open.remove(&label) else {
                continue;
            };
            if run.samples < MIN_SAMPLES {
                continue;
            }
            let rows = inner.runs.entry(label).or_default();
            rows.push(FinishedRun {
                peak: run.peak,
                mean: run.total / run.samples,
                seconds: (now - run.started).round() as i64,
                ended_at: now,
            });
            let len = rows.len();
            if len > RUNS_KEPT {
                rows.drain(..len - RUNS_KEPT);
            }
            ended = true;
        }
        ended
    }

    /// The highest use seen in any kept run, or the run going on (`highest`).
    pub fn highest(&self) -> Option<i64> {
        let inner = self.lock();
        let peaks = inner
            .runs
            .values()
            .flatten()
            .map(|run| run.peak)
            .chain(inner.open.values().map(|run| run.peak));
        peaks.max()
    }

    /// One row per kind of work seen (`summary`): `key`, `runs`, `average`,
    /// `peak`, `highest`, `running` and the `now` peak of a run going on. Idle
    /// first, then downloads, watch checks and the jobs.
    pub fn summary(&self) -> Vec<Value> {
        let inner = self.lock();
        let keys: BTreeSet<&String> = inner.runs.keys().chain(inner.open.keys()).collect();
        let mut rows = Vec::new();
        for key in keys {
            let runs = inner.runs.get(key).map(Vec::as_slice).unwrap_or(&[]);
            let live = inner.open.get(key);
            let peaks: Vec<i64> = runs.iter().map(|run| run.peak).collect();
            let average = if runs.is_empty() {
                None
            } else {
                Some(runs.iter().map(|run| run.mean).sum::<i64>() / runs.len() as i64)
            };
            let peak = if peaks.is_empty() {
                None
            } else {
                Some(peaks.iter().sum::<i64>() / peaks.len() as i64)
            };
            let highest = peaks
                .iter()
                .copied()
                .chain(live.map(|run| run.peak))
                .max()
                .unwrap_or(0);
            rows.push(json!({
                "key": key,
                "runs": runs.len(),
                "average": average,
                "peak": peak,
                "highest": highest,
                "running": live.is_some(),
                "now": live.map(|run| run.peak),
            }));
        }
        rows.sort_by_key(|row| {
            let key = row.get("key").and_then(Value::as_str).unwrap_or("");
            (label_order(key), key.to_string())
        });
        rows
    }

    /// The average of the idle runs' averages (`idle_average`).
    pub fn idle_average(&self) -> Option<i64> {
        let inner = self.lock();
        let runs = inner.runs.get(IDLE)?;
        if runs.is_empty() {
            return None;
        }
        Some(runs.iter().map(|run| run.mean).sum::<i64>() / runs.len() as i64)
    }

    /// Whether advice *key* may be sent now; if so it counts as sent
    /// (`notice_due`).
    pub fn notice_due(&self, key: &str) -> bool {
        let now = (self.clock)();
        let mut inner = self.lock();
        if let Some(last) = inner.notices.get(key)
            && now - last < NOTICE_SECONDS
        {
            return false;
        }
        inner.notices.insert(key.to_string(), now);
        true
    }
}

/// The order `summary` sorts kinds in (`order = {IDLE: 0, …}`).
fn label_order(key: &str) -> usize {
    match key {
        IDLE => 0,
        DOWNLOADS => 1,
        DOWNLOADS_FULL => 2,
        WATCH_CHECKS => 3,
        _ => 4,
    }
}

fn finished_value(run: &FinishedRun) -> Value {
    json!({
        "peak": run.peak,
        "mean": run.mean,
        "seconds": run.seconds,
        "ended_at": run.ended_at,
    })
}

/// Whether a saved row holds the two numbers a finished run needs
/// (`_valid_run`).
fn valid_run(row: &Value) -> Option<FinishedRun> {
    let obj = row.as_object()?;
    let peak = obj.get("peak")?.as_i64()?;
    let mean = obj.get("mean")?.as_i64()?;
    Some(FinishedRun {
        peak,
        mean,
        seconds: obj.get("seconds").and_then(Value::as_i64).unwrap_or(0),
        ended_at: obj.get("ended_at").and_then(Value::as_f64).unwrap_or(0.0),
    })
}

/// What to do about memory that reached `hold`: how much memory to give
/// Downtify, worked out from the highest use seen (`advice`).
pub fn advice(memory: &Value, highest: Option<i64>, manual_budget: bool, slots: usize) -> String {
    let used = memory.get("used").and_then(Value::as_i64).unwrap_or(0);
    let peak = used.max(highest.unwrap_or(0));
    let limit = memory
        .get("limit")
        .and_then(Value::as_i64)
        .filter(|l| *l != 0);
    let machine = memory
        .get("machine")
        .and_then(Value::as_i64)
        .filter(|m| *m != 0);
    let budget = memory.get("budget").and_then(Value::as_i64);
    let (mut text, need) = if manual_budget {
        let target = budget_for(peak);
        (
            format!(
                "Raise Memory budget on the Maintenance page from {} to {target} GB.",
                gb_text(budget)
            ),
            target * GB,
        )
    } else if let Some(limit) = limit {
        let target = limit_for(peak);
        let more = (target - limit / GB).max(1);
        (
            format!(
                "Raise the container's memory limit from {} to {target} GB (about {more} GB more).",
                gb_text(Some(limit))
            ),
            target * GB,
        )
    } else {
        let target = limit_for(peak);
        (
            format!(
                "Downtify has no container memory limit, so it keeps under half of this computer's memory ({}). Give its container a memory limit of {target} GB, or set Memory budget on the Maintenance page to {} GB.",
                gb_text(machine),
                budget_for(peak)
            ),
            target * GB,
        )
    };
    if let Some(machine) = machine
        && need as f64 > machine as f64 * MACHINE_SHARE
    {
        text.push_str(&format!(
            " This computer has {} in all, so lower Parallel downloads (now {slots}) instead.",
            gb_text(Some(machine))
        ));
    }
    text
}

/// The sink advice is sent through (event, title, text).
pub type Emit = Box<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Turns the coordinator's level into the queue's memory switch, feeds
/// [`UsageStats`], and sends the advice on `hold` (`MemoryGuard`).
pub struct MemoryGuard {
    stats: Arc<UsageStats>,
    emit: Emit,
    level: Mutex<String>,
}

impl MemoryGuard {
    /// Build over the stats to feed and the sink to send advice through
    /// (`MemoryGuard.__init__`).
    pub fn new(stats: Arc<UsageStats>, emit: Emit) -> Self {
        MemoryGuard {
            stats,
            emit,
            level: Mutex::new("normal".to_string()),
        }
    }

    /// The stats this guard feeds.
    pub fn stats(&self) -> Arc<UsageStats> {
        Arc::clone(&self.stats)
    }

    /// One reading: the queue's `(level, cap)` and whether the stats should be
    /// saved. Sends the advice when `hold` begins (`step`).
    pub fn step(
        &self,
        memory: &Value,
        activity: &Activity,
        titles: &BTreeMap<String, String>,
        manual_budget: bool,
    ) -> (String, usize, bool) {
        let level = memory
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or("normal")
            .to_string();
        let labels = activity.labels();
        let mut changed = self
            .stats
            .sample(memory.get("used").and_then(Value::as_i64), &labels);
        let began_hold = {
            let mut current = self.level.lock().unwrap_or_else(PoisonError::into_inner);
            let began = level == "hold" && *current != "hold";
            *current = level.clone();
            began
        };
        if began_hold {
            changed = self.advise(memory, activity, &labels, titles, manual_budget) || changed;
        }
        let cap = if level == "careful" {
            careful_cap(activity.slots)
        } else {
            0
        };
        (level, cap, changed)
    }

    /// Send the advice for the kinds of work in *labels*, at most once a day
    /// each (`_advise`).
    fn advise(
        &self,
        memory: &Value,
        activity: &Activity,
        labels: &BTreeSet<String>,
        titles: &BTreeMap<String, String>,
        manual_budget: bool,
    ) -> bool {
        let key: String = labels.iter().cloned().collect::<Vec<_>>().join(",");
        let work = describe(activity, titles);
        let used = memory.get("used").and_then(Value::as_i64);
        let budget = memory.get("budget").and_then(Value::as_i64);
        tracing::warn!(
            "Memory nearly full ({} of {}) while {}: new downloads and checks wait until it drops",
            gb_text(used),
            gb_text(budget),
            work
        );
        if !self.stats.notice_due(&key) {
            return false;
        }
        let text = format!(
            "Downtify used {} of the {} it keeps under, while {work}. New downloads and checks wait until it drops; nothing was stopped. {}",
            gb_text(used),
            gb_text(budget),
            advice(memory, self.stats.highest(), manual_budget, activity.slots)
        );
        (self.emit)("memory", "Memory nearly full", &text);
        true
    }
}

/// `downloading (all 6 slots busy) and running Doctor` (`describe`).
pub fn describe(activity: &Activity, titles: &BTreeMap<String, String>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if activity.downloads > 0 {
        if activity.slots > 0 && activity.downloads >= activity.slots {
            parts.push(format!("downloading (all {} slots busy)", activity.slots));
        } else {
            parts.push(format!("downloading ({} at once)", activity.downloads));
        }
    }
    if activity.checks > 0 {
        if activity.checks == 1 {
            parts.push("checking a watch".to_string());
        } else {
            parts.push(format!("checking {} watches", activity.checks));
        }
    }
    for kind in &activity.jobs {
        let title = titles.get(kind).cloned().unwrap_or_else(|| kind.clone());
        parts.push(format!("running {title}"));
    }
    if parts.is_empty() {
        return "nothing else was running".to_string();
    }
    if parts.len() == 1 {
        return parts.pop().unwrap_or_default();
    }
    let last = parts.pop().unwrap_or_default();
    format!("{} and {last}", parts.join(", "))
}

/// The process-wide stats (`memory_guard.stats`).
static STATS: LazyLock<Arc<UsageStats>> = LazyLock::new(|| Arc::new(UsageStats::new()));
/// The process-wide guard (`memory_guard.guard`), `None` until configured.
static GUARD: Mutex<Option<Arc<MemoryGuard>>> = Mutex::new(None);

/// The process-wide stats singleton (`memory_guard.stats`).
pub fn stats() -> Arc<UsageStats> {
    Arc::clone(&STATS)
}

/// The process-wide guard, `None` until configured (`memory_guard.guard`).
pub fn guard() -> Option<Arc<MemoryGuard>> {
    GUARD.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Set the process-wide guard (`memory_guard.guard = …`).
pub fn set_guard(guard: Option<Arc<MemoryGuard>>) {
    *GUARD.lock().unwrap_or_else(PoisonError::into_inner) = guard;
}

/// `memory_guard_tick`: hand the memory level to the download queue and the
/// watch checks, and note what each kind of work uses.
///
/// Ports `web/routes/maintenance.py:memory_guard_tick`. The route module is not
/// ported yet, so the loop lives here until it is.
pub async fn memory_guard_tick(coord: &super::coordinator::Coordinator, state: &crate::AppState) {
    let Some(guard) = guard() else {
        return;
    };
    let settings = &state.settings;
    let activity = Activity {
        downloads: state.queue_pause.running_total(),
        slots: downtify_download::slots::parallel_downloads(settings),
        checks: crate::monitor_engine::checks_active(),
        jobs: coord.running_kinds(),
    };
    let titles: BTreeMap<String, String> = super::jobs::all_specs()
        .into_iter()
        .map(|(kind, spec)| (kind, spec.title))
        .collect();
    let (level, cap, save) = guard.step(
        &coord.memory_now(),
        &activity,
        &titles,
        truthy(settings.get("memory_budget_gb").as_ref()),
    );
    let before = state.queue_pause.memory_level();
    state
        .queue_pause
        .set_memory(MemoryLevel::parse(&level), cap);
    if state.queue_pause.memory_level() != before {
        tracing::info!("Memory guard: {} -> {}", before.as_str(), level);
        crate::announce_queue_state(state);
    }
    if save {
        let stats = guard.stats();
        let _ = tokio::task::spawn_blocking(move || stats.save()).await;
    }
}

/// Python `bool(value)` for the guard's `manual_budget` check.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Seconds since the Unix epoch (`time.time`).
fn wall_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

/// Serializes the tests that touch the process-wide `stats`/`guard`
/// (`monkeypatch` isolates the Python tests; a static needs a lock).
#[cfg(test)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    //! Mirrors `tests/test_memory_guard.py`.
    //!
    //! The `MemoryLevel` spikes, the cgroup reading and the `QueuePause`
    //! hold/careful/wake tests live with their own modules; the ones here cover
    //! the guard itself: what each kind of work uses, the advice, `describe`,
    //! and the loop that hands the level to the queue. The two watch-check
    //! tests drive `monitor_engine`'s memory-check room.

    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use downtify_core::env::Paths;
    use downtify_core::memory::{MemoryReading, Source as MemorySource};
    use downtify_db::{DatabaseSettings, Db};

    use crate::maintenance::coordinator::Coordinator;
    use crate::monitor_engine::{checks_active, memory_check_room};
    use downtify_download::pause::QueuePause;
    use tokio::sync::oneshot;

    /// A unique temporary directory under the system temp dir (no `tempfile`
    /// crate in the workspace, like `memory.rs` and `coordinator.rs`).
    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "downtify-memory-guard-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Drive an async future on a private runtime without holding a lock across
    /// an `.await` in an async fn (avoids `clippy::await_holding_lock`).
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// The Python tests build `set(labels)` inline; the same, from `&str`s.
    fn labels(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// `summary()` keyed by `key`.
    fn rows(stats: &UsageStats) -> BTreeMap<String, Value> {
        stats
            .summary()
            .iter()
            .map(|row| (row["key"].as_str().unwrap().to_string(), row.clone()))
            .collect()
    }

    /// Poll a condition until it holds (used to order the watch-check tasks).
    async fn wait_until<F: Fn() -> bool>(cond: F) {
        for _ in 0..400 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("condition never became true");
    }

    /// An `AppState` over a fresh temp volume pair, every schema created.
    async fn build_state(tag: &str) -> crate::AppState {
        let dir = temp_dir(tag);
        let download_dir = dir.join("downloads");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let paths = Paths {
            download_dir,
            database_dir: data_dir.clone(),
            ytdlp_dir: data_dir.join("ytdlp"),
            web_gui_location: data_dir.join("dist"),
        };
        let db = Db::new(DatabaseSettings::sqlite_default(data_dir));
        let state = crate::AppState::new(paths, db);
        state.stores.ensure_schemas().await.unwrap();
        state
    }

    // -- what each kind of work uses ---------------------------------------

    #[test]
    fn activity_labels() {
        assert_eq!(Activity::default().labels(), labels(&[IDLE]));
        assert_eq!(
            Activity {
                downloads: 2,
                slots: 3,
                ..Default::default()
            }
            .labels(),
            labels(&[DOWNLOADS])
        );
        assert_eq!(
            Activity {
                downloads: 3,
                slots: 3,
                ..Default::default()
            }
            .labels(),
            labels(&[DOWNLOADS, DOWNLOADS_FULL])
        );
        assert_eq!(
            Activity {
                checks: 1,
                jobs: vec!["doctor_scan".to_string()],
                ..Default::default()
            }
            .labels(),
            labels(&[WATCH_CHECKS, "job:doctor_scan"])
        );
    }

    #[test]
    fn runs_are_kept_per_kind_of_work() {
        let dir = temp_dir("runs");
        let now = Arc::new(Mutex::new(0.0_f64));
        let stats = {
            let now = now.clone();
            UsageStats::with_clock(Arc::new(move || *now.lock().unwrap()))
        };
        stats.configure(&dir.join("usage.json"));

        let reading = |used: i64, names: &[&str]| {
            *now.lock().unwrap() += 3.0;
            stats.sample(Some(used), &labels(names))
        };

        assert!(!reading(400, &[IDLE]));
        assert!(!reading(420, &[IDLE]));
        assert!(reading(900, &[DOWNLOADS])); // idle ended: a run of two readings
        assert!(!reading(1100, &[DOWNLOADS, DOWNLOADS_FULL]));
        assert!(!reading(1300, &[DOWNLOADS, DOWNLOADS_FULL]));
        assert!(reading(380, &[IDLE]));

        let rows = rows(&stats);
        assert_eq!(rows[IDLE]["runs"], json!(1));
        assert_eq!(rows[IDLE]["average"], json!(410));
        assert_eq!(rows[IDLE]["running"], json!(true));
        assert_eq!(rows[IDLE]["now"], json!(380));
        assert_eq!(rows[DOWNLOADS]["peak"], json!(1300));
        assert_eq!(rows[DOWNLOADS]["average"], json!(1100));
        assert_eq!(rows[DOWNLOADS_FULL]["highest"], json!(1300));
        assert_eq!(stats.highest(), Some(1300));
        let order: Vec<String> = stats
            .summary()
            .iter()
            .map(|row| row["key"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            order,
            vec![
                IDLE.to_string(),
                DOWNLOADS.to_string(),
                DOWNLOADS_FULL.to_string()
            ]
        );
    }

    #[test]
    fn a_single_reading_is_too_short_to_count() {
        let stats = UsageStats::new();
        stats.sample(Some(5000), &labels(&["job:doctor_scan"]));
        assert!(!stats.sample(Some(400), &labels(&[IDLE])));
        let keys: BTreeSet<String> = stats
            .summary()
            .iter()
            .map(|row| row["key"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(keys, labels(&[IDLE]));
    }

    #[test]
    fn runs_survive_a_restart_and_only_the_last_are_kept() {
        let dir = temp_dir("restart");
        let path = dir.join("usage.json");
        let stats = UsageStats::new();
        stats.configure(&path);
        for i in 0..(RUNS_KEPT + 5) {
            let used = 100 + i as i64;
            stats.sample(Some(used), &labels(&[IDLE]));
            stats.sample(Some(used), &labels(&[IDLE]));
            stats.sample(Some(900), &labels(&[DOWNLOADS]));
            stats.sample(Some(900), &labels(&[DOWNLOADS]));
            stats.sample(Some(100), &labels(&[IDLE])); // downloads ended
        }
        stats.save();
        let again = UsageStats::new();
        again.configure(&path);
        assert_eq!(rows(&again)[DOWNLOADS]["runs"], json!(RUNS_KEPT));
    }

    #[test]
    fn a_broken_file_starts_empty() {
        let dir = temp_dir("broken");
        let path = dir.join("usage.json");
        std::fs::write(&path, "{not json").unwrap();
        let stats = UsageStats::new();
        stats.configure(&path);
        assert!(stats.summary().is_empty());
        std::fs::write(
            &path,
            json!({"runs": {"idle": [{"peak": "x"}]}}).to_string(),
        )
        .unwrap();
        stats.configure(&path);
        assert!(stats.summary().is_empty());
    }

    // -- advice ------------------------------------------------------------

    #[test]
    fn limit_keeps_the_highest_below_careful() {
        // 3 GB / (0.70 * 0.85) = 5.04 GB -> 6 GB
        assert_eq!(limit_for(3 * GB), 6);
        assert_eq!(limit_for(1), 1);
    }

    #[test]
    fn advice_with_a_container_limit() {
        let text = advice(
            &json!({"used": 3 * GB, "limit": 4 * GB, "machine": 32 * GB}),
            None,
            false,
            6,
        );
        assert!(text.contains("Raise the container's memory limit from 4.0 GB to 6 GB"));
        assert!(text.contains("about 2 GB more"));
    }

    #[test]
    fn advice_without_a_limit_names_one() {
        let text = advice(
            &json!({"used": 3 * GB, "limit": null, "machine": 16 * GB}),
            Some(4 * GB), // a higher run seen before counts
            false,
            6,
        );
        assert!(text.contains("no container memory limit"));
        assert!(text.contains("memory limit of 7 GB"));
        assert!(text.contains("Memory budget on the Maintenance page to 6 GB"));
    }

    #[test]
    fn advice_with_a_budget_set_by_hand() {
        let text = advice(
            &json!({"used": 3 * GB, "budget": 3.5 * GB as f64, "limit": null}),
            None,
            true,
            6,
        );
        assert!(text.contains("Raise Memory budget on the Maintenance page"));
        assert!(text.contains("to 5 GB"));
    }

    #[test]
    fn advice_when_the_computer_is_too_small() {
        let text = advice(
            &json!({"used": 7 * GB, "limit": 8 * GB, "machine": 8 * GB}),
            None,
            false,
            10,
        );
        assert!(text.contains("lower Parallel downloads (now 10)"));
    }

    #[test]
    fn describe_names_the_work() {
        let titles = BTreeMap::from([("doctor_scan".to_string(), "Doctor".to_string())]);
        assert_eq!(
            describe(&Activity::default(), &titles),
            "nothing else was running"
        );
        let activity = Activity {
            downloads: 6,
            slots: 6,
            checks: 2,
            jobs: vec!["doctor_scan".to_string()],
        };
        assert_eq!(
            describe(&activity, &titles),
            "downloading (all 6 slots busy), checking 2 watches and running Doctor"
        );
    }

    #[test]
    fn hold_sends_the_advice_once_a_day_per_kind_of_work() {
        let sent: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let guard = {
            let sent = sent.clone();
            MemoryGuard::new(
                Arc::new(UsageStats::new()),
                Box::new(move |event: &str, title: &str, text: &str| {
                    sent.lock().unwrap().push((
                        event.to_string(),
                        title.to_string(),
                        text.to_string(),
                    ));
                }),
            )
        };
        let busy = Activity {
            downloads: 6,
            slots: 6,
            ..Default::default()
        };
        let high = json!({"level": "hold", "used": 3 * GB, "budget": 3.4 * GB as f64});
        let calm = json!({"level": "normal", "used": GB, "budget": 3.4 * GB as f64});
        let titles = BTreeMap::new();

        let (level, cap, _) = guard.step(&high, &busy, &titles, false);
        assert_eq!((level.as_str(), cap), ("hold", 0));
        assert_eq!(sent.lock().unwrap().len(), 1);
        let (event, title, text) = sent.lock().unwrap()[0].clone();
        assert_eq!(
            (event.as_str(), title.as_str()),
            ("memory", "Memory nearly full")
        );
        assert!(text.contains("all 6 slots busy"));
        assert!(text.contains("nothing was stopped"));
        guard.step(&high, &busy, &titles, false); // still the same hold
        guard.step(&calm, &busy, &titles, false);
        guard.step(&high, &busy, &titles, false); // a new hold, same work, same day
        assert_eq!(sent.lock().unwrap().len(), 1);
        let job = Activity {
            jobs: vec!["doctor_scan".to_string()],
            ..Default::default()
        };
        guard.step(&calm, &job, &titles, false);
        guard.step(&high, &job, &titles, false);
        assert_eq!(sent.lock().unwrap().len(), 2); // other work: its own advice
    }

    #[test]
    fn careful_hands_the_queue_its_cap() {
        let guard = MemoryGuard::new(
            Arc::new(UsageStats::new()),
            Box::new(|_: &str, _: &str, _: &str| {}),
        );
        let (level, cap, _) = guard.step(
            &json!({"level": "careful", "used": GB, "budget": 2 * GB}),
            &Activity {
                downloads: 1,
                slots: 6,
                ..Default::default()
            },
            &BTreeMap::new(),
            false,
        );
        assert_eq!((level.as_str(), cap), ("careful", 3));
    }

    #[test]
    fn careful_cap_is_half_the_slots() {
        let got: Vec<usize> = [0usize, 1, 2, 3, 6, 30]
            .iter()
            .map(|n| careful_cap(*n))
            .collect();
        assert_eq!(got, vec![1, 1, 1, 1, 3, 15]);
    }

    // -- the watch checks --------------------------------------------------

    #[test]
    fn watch_checks_take_turns_one_at_a_time_while_careful() {
        let _lock = test_lock();
        let pause = Arc::new(QueuePause::new());
        let inside = Arc::new(Mutex::new(Vec::<String>::new()));
        block_on({
            let pause = pause.clone();
            let inside = inside.clone();
            async move {
                pause.set_memory(MemoryLevel::Careful, 1);
                let (tx_a, rx_a) = oneshot::channel::<()>();
                let (tx_b, rx_b) = oneshot::channel::<()>();

                let a = {
                    let pause = pause.clone();
                    let inside = inside.clone();
                    tokio::spawn(async move {
                        let _room = memory_check_room(&pause, 0.01).await;
                        inside.lock().unwrap().push("a".to_string());
                        let _ = rx_a.await;
                    })
                };
                // Wait for `a` to be inside before starting `b`, so the order is
                // fixed (Python relies on `create_task` order).
                wait_until(|| checks_active() == 1).await;

                let b = {
                    let pause = pause.clone();
                    let inside = inside.clone();
                    tokio::spawn(async move {
                        let _room = memory_check_room(&pause, 0.01).await;
                        inside.lock().unwrap().push("b".to_string());
                        let _ = rx_b.await;
                    })
                };
                tokio::time::sleep(Duration::from_millis(30)).await;
                assert_eq!(*inside.lock().unwrap(), vec!["a".to_string()]);
                assert_eq!(checks_active(), 1);

                let _ = tx_a.send(());
                a.await.unwrap();
                wait_until(|| checks_active() == 1 && inside.lock().unwrap().len() == 2).await;
                assert_eq!(
                    *inside.lock().unwrap(),
                    vec!["a".to_string(), "b".to_string()]
                );

                let _ = tx_b.send(());
                b.await.unwrap();
                assert_eq!(checks_active(), 0);
            }
        });
    }

    #[test]
    fn watch_checks_run_side_by_side_when_memory_is_fine() {
        let _lock = test_lock();
        let pause = Arc::new(QueuePause::new());
        pause.set_memory(MemoryLevel::Normal, 0);
        let inside = Arc::new(Mutex::new(Vec::<String>::new()));
        block_on({
            let pause = pause.clone();
            let inside = inside.clone();
            async move {
                let (tx_a, rx_a) = oneshot::channel::<()>();
                let (tx_b, rx_b) = oneshot::channel::<()>();
                let spawn = |name: &str, rx: oneshot::Receiver<()>| {
                    let name = name.to_string();
                    let pause = pause.clone();
                    let inside = inside.clone();
                    tokio::spawn(async move {
                        let _room = memory_check_room(&pause, 0.01).await;
                        inside.lock().unwrap().push(name);
                        let _ = rx.await;
                    })
                };
                let a = spawn("a", rx_a);
                let b = spawn("b", rx_b);
                wait_until(|| inside.lock().unwrap().len() == 2).await;
                assert_eq!(checks_active(), 2);
                let mut sorted = inside.lock().unwrap().clone();
                sorted.sort();
                assert_eq!(sorted, vec!["a".to_string(), "b".to_string()]);

                let _ = tx_a.send(());
                let _ = tx_b.send(());
                a.await.unwrap();
                b.await.unwrap();
                assert_eq!(checks_active(), 0);
            }
        });
    }

    // -- the loop ----------------------------------------------------------

    #[test]
    fn the_loop_hands_the_level_to_the_queue() {
        let _lock = test_lock();
        block_on(async {
            // "Parallel downloads" 4, so careful's cap is 2.
            let state = build_state("loop").await;
            state.settings.set("max_parallel_downloads", Value::from(4));

            let used = Arc::new(Mutex::new(Some((0.75 * GB as f64) as i64)));
            let coord = Coordinator::new(
                Arc::new(crate::notifications::TaskList::default),
                Arc::new(|| json!({"memory_budget_gb": 1})),
            )
            .with_read({
                let used = used.clone();
                Arc::new(move || MemoryReading {
                    used: *used.lock().unwrap(),
                    limit: None,
                    machine: None,
                    source: MemorySource::Unknown,
                })
            })
            .with_clock(Arc::new(|| 1000.0))
            .with_emit(Arc::new(|_: &str, _: &str, _: &str| {}));
            coord.tick(); // read the memory and decide "careful"

            set_guard(Some(Arc::new(MemoryGuard::new(
                Arc::new(UsageStats::new()),
                Box::new(|_: &str, _: &str, _: &str| {}),
            ))));

            memory_guard_tick(&coord, &state).await;
            assert_eq!(state.queue_pause.memory_level(), MemoryLevel::Careful);

            // Nothing changed: nothing told, still careful.
            memory_guard_tick(&coord, &state).await;
            assert_eq!(state.queue_pause.memory_level(), MemoryLevel::Careful);

            // Memory comes back down: the queue is released.
            *used.lock().unwrap() = None;
            coord.tick();
            memory_guard_tick(&coord, &state).await;
            assert_eq!(state.queue_pause.memory_level(), MemoryLevel::Normal);

            set_guard(None);
        });
    }
}
