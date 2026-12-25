//! Pause downloads before the disk is full (`FAIL-104`, `OPS-06`).
//!
//! Reproduces `downtify/downloads/disk_guard.py`. The folders Downtify writes
//! to (the download folder and the data folder) are looked at every
//! [`CHECK_SECONDS`]; when one has less than `min_free_space_gb` (Settings >
//! Downloads & files; `0` turns it off) the download queue is paused — running
//! downloads finish — and once every folder has [`RESUME_MARGIN_GB`] more than
//! the limit again the queue resumes by itself.
//!
//! Pausing or resuming by hand takes over: the guard won't pause again until
//! free space has gone back above the limit and dropped once more. Nothing here
//! ever *fails* a download; the disk guard only ever whispers a
//! [`Decision`] the caller acts on.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use downtify_core::settings::Settings;
use serde_json::Value;

/// The default for `min_free_space_gb`.
pub const DEFAULT_MIN_FREE_GB: i64 = 5;
/// Largest limit Settings accepts.
pub const MAX_MIN_FREE_GB: i64 = 10_000;
/// Seconds between two looks at the disks.
pub const CHECK_SECONDS: u64 = 30;
/// Free space above the limit needed before resuming, so the queue doesn't
/// flip between paused and running around the limit.
pub const RESUME_MARGIN_GB: i64 = 1;

/// Bytes in a gigabyte, the unit the setting and the thresholds use.
pub const GB: u64 = 1024 * 1024 * 1024;

/// The folder with the least free space, when below the limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Low {
    /// The folder.
    pub path: String,
    /// The bytes free there.
    pub free: u64,
}

/// What to do about the current reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to do.
    Nothing,
    /// Pause the queue and say so.
    Pause,
    /// Pause it again, quietly (something other than an admin resumed it while
    /// space is still low).
    Repause,
    /// Space is low but the queue is paused already (by an admin, or for slskd):
    /// say so, leave the pause alone.
    Warn,
    /// Space is back: resume what this paused, and say so.
    Resume,
}

/// `min_free_space_gb` as a whole number of GB, `0` = off
/// (`DEFAULT_MIN_FREE_GB` for a missing or unreadable value).
pub fn min_free_gb(settings: &Settings) -> i64 {
    min_free_gb_of(settings.get("min_free_space_gb").as_ref())
}

/// [`min_free_gb`] off a one-key settings mapping, the shape the settings
/// update clamp reads (`disk_guard.min_free_gb({key: value})`).
pub fn min_free_gb_value(settings: &Value) -> i64 {
    min_free_gb_of(settings.get("min_free_space_gb"))
}

fn min_free_gb_of(value: Option<&Value>) -> i64 {
    let value = match value {
        None => return DEFAULT_MIN_FREE_GB,
        Some(Value::String(text)) if text.trim().is_empty() => return DEFAULT_MIN_FREE_GB,
        Some(raw) => to_f64(raw),
    };
    let Some(number) = value else {
        return DEFAULT_MIN_FREE_GB;
    };
    if number.is_nan() {
        return DEFAULT_MIN_FREE_GB;
    }
    // `f64 as i64` saturates like Python's int() raising for inf once clamped
    // back into range.
    (number as i64).clamp(0, MAX_MIN_FREE_GB)
}

/// `12.3 GB` / `850 MB`.
pub fn human(size: u64) -> String {
    if size >= GB {
        format!("{:.1} GB", size as f64 / GB as f64)
    } else {
        format!("{:.0} MB", size as f64 / (1024.0 * 1024.0))
    }
}

/// Free bytes on the filesystem holding `path`, or `None` when it cannot be
/// read (`shutil.disk_usage(path).free`).
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    let cpath = std::ffi::CString::new(bytes).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stats) };
    if rc != 0 {
        return None;
    }
    Some(stats.f_bavail as u64 * stats.f_frsize as u64)
}

/// `(total, used, free)` bytes of the filesystem holding `path`, or `None` when
/// it cannot be read (`shutil.disk_usage`: `used` is what is not free to root,
/// `free` what is free to this user).
pub fn disk_usage(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    let cpath = std::ffi::CString::new(bytes).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stats) };
    if rc != 0 {
        return None;
    }
    let frsize = stats.f_frsize as u64;
    let total = stats.f_blocks as u64 * frsize;
    let free = stats.f_bavail as u64 * frsize;
    let used = (stats.f_blocks as u64 - stats.f_bfree as u64) * frsize;
    Some((total, used, free))
}

/// The folder of `paths` with the least free space (folders that can't be read
/// are skipped).
pub fn lowest(paths: impl IntoIterator<Item = PathBuf>) -> Option<Low> {
    lowest_with(paths, free_space)
}

/// [`lowest`] with the free-space reading injected (the Python `free=`
/// parameter, used by the tests).
pub fn lowest_with<F>(paths: impl IntoIterator<Item = PathBuf>, free: F) -> Option<Low>
where
    F: Fn(&Path) -> Option<u64>,
{
    let mut worst: Option<Low> = None;
    for path in paths {
        let Some(space) = free(&path) else { continue };
        if worst.as_ref().is_none_or(|low| space < low.free) {
            worst = Some(Low {
                path: path.to_string_lossy().to_string(),
                free: space,
            });
        }
    }
    worst
}

fn to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// The guard's mutable memory, behind one lock.
#[derive(Debug, Default)]
struct Memory {
    /// The queue is paused because of free space (not by an admin).
    paused_by_disk: bool,
    /// An admin paused or resumed while space was low: leave the queue to them
    /// until space went back above the limit.
    held_off: bool,
    /// Space is low while the queue was already paused: said once.
    warned: bool,
    /// The most recent reading.
    last: Option<Low>,
}

/// Decides when to pause and resume; the caller does it
/// (`downtify/downloads/disk_guard.py`).
#[derive(Debug, Default)]
pub struct DiskGuard {
    memory: Mutex<Memory>,
}

impl DiskGuard {
    /// A fresh guard.
    pub fn new() -> Self {
        DiskGuard::default()
    }

    /// Space is low: this paused the queue, only warned because it was paused
    /// already, or stands back because an admin decided.
    pub fn holding(&self) -> bool {
        let memory = self.memory.lock().expect("disk guard lock");
        memory.paused_by_disk || memory.warned || memory.held_off
    }

    /// An admin paused or resumed by hand while space was low.
    pub fn admin_took_over(&self) {
        let mut memory = self.memory.lock().expect("disk guard lock");
        if memory.last.is_some() && (memory.paused_by_disk || memory.warned) {
            memory.held_off = true;
        }
        memory.paused_by_disk = false;
    }

    /// The most recent reading, if any.
    pub fn last(&self) -> Option<Low> {
        self.memory.lock().expect("disk guard lock").last.clone()
    }

    /// Whether space currently reads as below the limit (`holding` plus a live
    /// reading), for a caller that wants to know without deciding.
    pub fn low(&self, limit_gb: i64) -> bool {
        let memory = self.memory.lock().expect("disk guard lock");
        is_low(memory.last.as_ref(), limit_gb)
    }

    /// What to do about the current reading.
    ///
    /// * `worst` — the folder with the least free space, or `None` when nothing
    ///   could be read;
    /// * `limit_gb` — the `min_free_space_gb` limit;
    /// * `queue_paused` — whether the queue is paused right now.
    pub fn decide(&self, worst: Option<&Low>, limit_gb: i64, queue_paused: bool) -> Decision {
        let mut memory = self.memory.lock().expect("disk guard lock");
        memory.last = worst.cloned();

        if is_low(worst, limit_gb) {
            if memory.held_off {
                return Decision::Nothing;
            }
            if memory.paused_by_disk {
                return if queue_paused {
                    Decision::Nothing
                } else {
                    Decision::Repause
                };
            }
            if queue_paused {
                if memory.warned {
                    return Decision::Nothing;
                }
                memory.warned = true;
                return Decision::Warn;
            }
            memory.paused_by_disk = true;
            return Decision::Pause;
        }

        let recovered = limit_gb <= 0
            || worst.is_none()
            || worst.is_some_and(|low| low.free >= (limit_gb + RESUME_MARGIN_GB) as u64 * GB);
        if !recovered {
            return Decision::Nothing;
        }
        memory.held_off = false;
        memory.warned = false;
        if memory.paused_by_disk {
            memory.paused_by_disk = false;
            return Decision::Resume;
        }
        Decision::Nothing
    }
}

fn is_low(worst: Option<&Low>, limit_gb: i64) -> bool {
    limit_gb > 0 && worst.is_some_and(|low| low.free < limit_gb as u64 * GB)
}

/// The periodic watch: reads the folders every [`CHECK_SECONDS`] and turns each
/// reading into a [`Decision`] the caller acts on. Reproduces the loop in
/// `downtify/web/app.py` that drives the Python guard.
pub struct DiskWatch {
    /// The guard that carries the state between readings.
    guard: Arc<DiskGuard>,
    /// The folders watched (the download folder and the data folder).
    paths: Vec<PathBuf>,
    /// Where `min_free_space_gb` is read from.
    settings: Arc<Settings>,
}

impl DiskWatch {
    /// A watch over `paths`, reading the limit from `settings`.
    pub fn new(paths: Vec<PathBuf>, settings: Arc<Settings>) -> Self {
        DiskWatch {
            guard: Arc::new(DiskGuard::new()),
            paths,
            settings,
        }
    }

    /// The shared guard, for a caller that wants [`DiskGuard::holding`] or
    /// [`DiskGuard::admin_took_over`].
    pub fn guard(&self) -> &Arc<DiskGuard> {
        &self.guard
    }

    /// One reading: the folders' lowest free space and what to do about it.
    pub fn check(&self, queue_paused: bool) -> (Decision, Option<Low>) {
        let worst = lowest(self.paths.iter().cloned());
        let limit = min_free_gb(&self.settings);
        let decision = self.guard.decide(worst.as_ref(), limit, queue_paused);
        (decision, worst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_with(value: Option<Value>) -> (Settings, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-diskguard-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings::load(&dir);
        if let Some(value) = value {
            settings.set("min_free_space_gb", value);
        }
        (settings, dir)
    }

    #[test]
    fn min_free_reads_defaults_and_clamps() {
        let (settings, dir) = settings_with(None);
        assert_eq!(min_free_gb(&settings), DEFAULT_MIN_FREE_GB);

        settings.set("min_free_space_gb", Value::from(0));
        assert_eq!(min_free_gb(&settings), 0);

        settings.set("min_free_space_gb", Value::from("12"));
        assert_eq!(min_free_gb(&settings), 12);

        // Garbage falls back to the default; an empty string too.
        settings.set("min_free_space_gb", Value::from("abc"));
        assert_eq!(min_free_gb(&settings), DEFAULT_MIN_FREE_GB);
        settings.set("min_free_space_gb", Value::from("  "));
        assert_eq!(min_free_gb(&settings), DEFAULT_MIN_FREE_GB);

        // Over the ceiling is clamped; below zero reads as off.
        settings.set("min_free_space_gb", Value::from(MAX_MIN_FREE_GB + 50));
        assert_eq!(min_free_gb(&settings), MAX_MIN_FREE_GB);
        settings.set("min_free_space_gb", Value::from(-3));
        assert_eq!(min_free_gb(&settings), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn human_reads_gb_and_mb() {
        assert_eq!(human(2 * GB), "2.0 GB");
        assert_eq!(human(512 * 1024 * 1024), "512 MB");
    }

    #[test]
    fn lowest_picks_the_tightest_folder() {
        let paths = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        let reading = |path: &Path| match path.to_str() {
            Some("/a") => Some(10),
            Some("/b") => Some(3),
            Some("/c") => None,
            _ => None,
        };
        let worst = lowest_with(paths, reading).unwrap();
        assert_eq!(worst.path, "/b");
        assert_eq!(worst.free, 3);
    }

    #[test]
    fn free_space_reads_the_real_filesystem() {
        let space = free_space(&std::env::temp_dir());
        assert!(space.is_some(), "temp dir should be readable");
    }

    #[test]
    fn the_guard_pauses_then_resumes_around_the_limit() {
        let guard = DiskGuard::new();
        let limit = 10;
        let low = Low {
            path: "/downloads".into(),
            free: 2 * GB,
        };
        let plenty = Low {
            path: "/downloads".into(),
            free: 20 * GB,
        };

        // Space low, queue running: pause.
        assert_eq!(guard.decide(Some(&low), limit, false), Decision::Pause);
        assert!(guard.holding());
        // Still low and already paused by the disk: nothing.
        assert_eq!(guard.decide(Some(&low), limit, true), Decision::Nothing);
        // Something else resumed it while still low: repause quietly.
        assert_eq!(guard.decide(Some(&low), limit, false), Decision::Repause);
        // Space back above the limit plus the margin: resume.
        assert_eq!(guard.decide(Some(&plenty), limit, true), Decision::Resume);
        assert!(!guard.holding());
    }

    #[test]
    fn low_space_while_paused_by_an_admin_warns_once() {
        let guard = DiskGuard::new();
        let low = Low {
            path: "/downloads".into(),
            free: GB,
        };
        // The user paused the queue by hand first.
        assert_eq!(guard.decide(Some(&low), 10, true), Decision::Warn);
        // Warned only once.
        assert_eq!(guard.decide(Some(&low), 10, true), Decision::Nothing);

        // Back above the limit: the warning clears.
        let plenty = Low {
            path: "/downloads".into(),
            free: 50 * GB,
        };
        assert_eq!(guard.decide(Some(&plenty), 10, true), Decision::Nothing);

        // Now a real pause is allowed again.
        assert_eq!(guard.decide(Some(&low), 10, false), Decision::Pause);
    }

    #[test]
    fn zero_means_the_guard_is_off() {
        let guard = DiskGuard::new();
        let low = Low {
            path: "/downloads".into(),
            free: 0,
        };
        assert_eq!(guard.decide(Some(&low), 0, false), Decision::Nothing);
        assert!(!guard.holding());
    }

    #[test]
    fn an_admin_pause_takes_over_until_recovery() {
        let guard = DiskGuard::new();
        let low = Low {
            path: "/downloads".into(),
            free: GB,
        };
        assert_eq!(guard.decide(Some(&low), 10, false), Decision::Pause);
        // The admin resumes by hand while still low.
        guard.admin_took_over();
        // Held off: no decision until space recovers.
        assert_eq!(guard.decide(Some(&low), 10, false), Decision::Nothing);
        let plenty = Low {
            path: "/downloads".into(),
            free: 50 * GB,
        };
        assert_eq!(guard.decide(Some(&plenty), 10, false), Decision::Nothing);
        // Recovered, then low again: a fresh pause is allowed.
        assert_eq!(guard.decide(Some(&low), 10, false), Decision::Pause);
    }

    #[test]
    fn watch_reads_the_limit_and_the_folders() {
        let (settings, dir) = settings_with(Some(Value::from(0)));
        let watch = DiskWatch::new(vec![dir.clone()], Arc::new(settings));
        // The limit is off, so a reading never pauses.
        let (decision, worst) = watch.check(false);
        assert_eq!(decision, Decision::Nothing);
        assert!(worst.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
