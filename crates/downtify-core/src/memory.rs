//! Memory reading, pressure levels and a recommended limit.
//!
//! Ports `downtify/maintenance/memory.py`. Standard library only. Reads cgroup
//! v2, then cgroup v1, then the process's own numbers, all relative to a
//! `root` so tests can use fake files.
//!
//! Two halves live here: the `memory_budget_gb` validation
//! ([`parse_budget_gb`], used by the settings route) and the reading half
//! ([`read_memory`], [`MemoryLevel`], [`budget_bytes`], [`recommend_limit`])
//! the maintenance coordinator and the diagnostics report both read.

use std::path::Path;

use serde_json::Value;

/// Recommended-limit constants, from the note "Downtify - Memory measurement
/// 2026-12" (2026-12-05).
pub const BASE_MIB: u64 = 340; // measured
pub const PER_1K_SONGS_MIB: u64 = 12; // measured
pub const PER_DOWNLOAD_MIB: u64 = 60; // estimated
pub const HEADROOM_MIB: u64 = 840; // measured

/// cgroup v1's "no limit" sentinel (`2**60`): a limit at or above it means
/// the container has none.
const V1_NO_LIMIT: i64 = 1 << 60;

/// How long use must stay above a level's mark before the level counts (see
/// [`MemoryLevel`]): a few readings of the coordinator's loop.
pub const SUSTAIN_SECONDS: f64 = 10.0;

/// Where a [`MemoryReading`] came from. `'cgroup2' | 'cgroup1' | 'process' |
/// 'unknown'` in the Python original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Cgroup2,
    Cgroup1,
    Process,
    Unknown,
}

impl Source {
    /// The name Python's `MemoryReading.source` carries.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Cgroup2 => "cgroup2",
            Source::Cgroup1 => "cgroup1",
            Source::Process => "process",
            Source::Unknown => "unknown",
        }
    }
}

/// One memory reading (`MemoryReading`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryReading {
    pub used: Option<i64>,
    pub limit: Option<i64>,
    pub machine: Option<i64>,
    pub source: Source,
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
}

fn read_int(path: &Path) -> Option<i64> {
    read_text(path)?.parse::<i64>().ok()
}

/// The second field of the line whose first field is one of `keys`
/// (`_stat_value`); `0` when the file, the key or the number is missing.
fn stat_value(path: &Path, keys: &[&str]) -> i64 {
    let Some(text) = read_text(path) else {
        return 0;
    };
    if text.is_empty() {
        return 0;
    }
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 2 && keys.contains(&parts[0]) {
            return parts[1].parse::<i64>().unwrap_or(0);
        }
    }
    0
}

/// The value after `name:` on some line, in bytes (`_kb_field`): the stored
/// number is KiB, so it is multiplied by 1024.
fn kb_field(path: &Path, name: &str) -> Option<i64> {
    let text = read_text(path)?;
    if text.is_empty() {
        return None;
    }
    let prefix = format!("{name}:");
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let Some(first) = parts.first() {
                return first.parse::<i64>().ok().map(|kb| kb * 1024);
            }
        }
    }
    None
}

/// Read the container's/process's memory, cgroup v2 first (`read_memory`).
pub fn read_memory(root: &Path) -> MemoryReading {
    let machine = kb_field(&root.join("proc/meminfo"), "MemTotal");

    // cgroup v2
    let cg2 = root.join("sys/fs/cgroup");
    let raw = read_text(&cg2.join("memory.max"));
    let current = read_int(&cg2.join("memory.current"));
    if let Some(raw) = raw
        && let Some(current) = current
    {
        // Without a limit (`max`) the container's own count still covers
        // the programs Downtify starts (ffmpeg, yt-dlp, Deno), which the
        // process's resident memory leaves out.
        let limit: Option<i64> = if raw == "max" {
            None
        } else {
            raw.parse::<i64>().ok()
        };
        if raw == "max" || limit.is_some() {
            let inactive = stat_value(&cg2.join("memory.stat"), &["inactive_file"]);
            return MemoryReading {
                used: Some((current - inactive).max(0)),
                limit,
                machine,
                source: Source::Cgroup2,
            };
        }
    }

    // cgroup v1
    let cg1 = root.join("sys/fs/cgroup/memory");
    let limit = read_int(&cg1.join("memory.limit_in_bytes"));
    let usage = read_int(&cg1.join("memory.usage_in_bytes"));
    if let (Some(limit), Some(usage)) = (limit, usage) {
        let inactive = stat_value(
            &cg1.join("memory.stat"),
            &["total_inactive_file", "inactive_file"],
        );
        return MemoryReading {
            used: Some((usage - inactive).max(0)),
            limit: if limit < V1_NO_LIMIT {
                Some(limit)
            } else {
                None
            },
            machine,
            source: Source::Cgroup1,
        };
    }

    // the process's own resident memory
    if let Some(rss) = kb_field(&root.join("proc/self/status"), "VmRSS") {
        return MemoryReading {
            used: Some(rss),
            limit: None,
            machine,
            source: Source::Process,
        };
    }
    MemoryReading {
        used: None,
        limit: None,
        machine,
        source: Source::Unknown,
    }
}

/// Bytes the app may use (`budget_bytes`). `Some(0)` means automatic.
///
/// A manual setting wins; otherwise a container limit at 85%, and failing
/// that half the machine's RAM. A limit set above the machine's own RAM is
/// never reached: the machine runs out first, so the smaller of the two
/// counts.
pub fn budget_bytes(setting_gb: f64, reading: &MemoryReading) -> Option<i64> {
    if setting_gb > 0.0 {
        return Some((setting_gb * 1024_f64.powi(3)) as i64);
    }
    // Python's truthiness: a `None` or `0` limit/machine does not count.
    if let Some(limit) = reading.limit.filter(|limit| *limit != 0) {
        let machine = reading
            .machine
            .filter(|machine| *machine != 0)
            .unwrap_or(limit);
        return Some(limit.min(machine) * 85 / 100);
    }
    if let Some(machine) = reading.machine.filter(|machine| *machine != 0) {
        return Some(machine / 2);
    }
    None
}

/// Not a number at all (`parse_budget_gb`).
const MUST_BE_NUMBER: &str = "Memory budget must be a number";
/// Outside the accepted range (`parse_budget_gb`).
const OUT_OF_RANGE: &str = "Memory budget must be between 0 and 1024 GB";

/// `memory_budget_gb`: a number from 0 (automatic) to 1024, kept to one
/// decimal. A whole result is stored as an integer, like Python's
/// `int(number) if number == int(number)`. Anything else is an error whose
/// message becomes the `400` detail (`memory.parse_budget_gb`).
pub fn parse_budget_gb(value: &Value) -> Result<Value, String> {
    if value.is_boolean() {
        return Err(MUST_BE_NUMBER.to_string());
    }
    let number = match value {
        Value::Number(number) => number.as_f64(),
        // `float(text)`: Python strips whitespace and accepts `inf`/`nan`.
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(number) = number else {
        return Err(MUST_BE_NUMBER.to_string());
    };
    // `inf`/`nan` fail this test too, exactly like Python.
    if !(0.0..=1024.0).contains(&number) {
        return Err(OUT_OF_RANGE.to_string());
    }
    let rounded = (number * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        Ok(Value::from(rounded as i64))
    } else {
        Ok(Value::from(rounded))
    }
}

/// The pressure level the coordinator tracks (`MemoryLevel.level`):
/// `'normal' | 'careful' | 'hold'` in the Python original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Normal,
    Careful,
    Hold,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Normal => "normal",
            Level::Careful => "careful",
            Level::Hold => "hold",
        }
    }
}

/// normal -> careful at 70%, -> hold at 85%.
///
/// careful is left below 65%. hold is left only below 60% and at least 30 s
/// after it began, and always lands on careful for that tick.
///
/// With `sustain_seconds`, a level is only entered once the use has stayed
/// at or above its mark that long, so a spike of a second or two that one
/// reading happens to catch is not taken for a climb. At [`Self::CRITICAL`]
/// (95%) hold comes at once: waiting there could be too late. Getting it
/// wrong costs little either way, since a level only holds back what would
/// start next.
#[derive(Debug, Clone)]
pub struct MemoryLevel {
    pub level: Level,
    pub sustain_seconds: f64,
    hold_since: f64,
    careful_from: Option<f64>,
    hold_from: Option<f64>,
}

impl Default for MemoryLevel {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl MemoryLevel {
    pub const CAREFUL_ON: f64 = 0.70;
    pub const CAREFUL_OFF: f64 = 0.65;
    pub const HOLD_ON: f64 = 0.85;
    pub const HOLD_OFF: f64 = 0.60;
    pub const HOLD_MIN_SECONDS: f64 = 30.0;
    pub const CRITICAL: f64 = 0.95;

    pub fn new(sustain_seconds: f64) -> Self {
        Self {
            level: Level::Normal,
            sustain_seconds,
            hold_since: 0.0,
            careful_from: None,
            hold_from: None,
        }
    }

    fn lasted(since: Option<f64>, now: f64, sustain_seconds: f64) -> bool {
        since.is_some_and(|since| now - since >= sustain_seconds)
    }

    /// Move the level for one reading (`MemoryLevel.update`).
    pub fn update(&mut self, used: Option<i64>, budget: Option<i64>, now: f64) -> Level {
        let Some(budget) = budget.filter(|budget| *budget != 0) else {
            self.level = Level::Normal;
            self.careful_from = None;
            self.hold_from = None;
            return self.level;
        };
        let Some(used) = used else {
            self.level = Level::Normal;
            self.careful_from = None;
            self.hold_from = None;
            return self.level;
        };
        let ratio = used as f64 / budget as f64;
        if ratio >= Self::CAREFUL_ON {
            if self.careful_from.is_none() {
                self.careful_from = Some(now);
            }
        } else {
            self.careful_from = None;
        }
        if ratio >= Self::HOLD_ON {
            if self.hold_from.is_none() {
                self.hold_from = Some(now);
            }
        } else {
            self.hold_from = None;
        }
        if self.level == Level::Hold {
            if ratio < Self::HOLD_OFF && now - self.hold_since >= Self::HOLD_MIN_SECONDS {
                self.level = Level::Careful;
            }
        } else if ratio >= Self::CRITICAL || Self::lasted(self.hold_from, now, self.sustain_seconds)
        {
            self.level = Level::Hold;
            self.hold_since = now;
        } else if self.level == Level::Careful {
            if ratio < Self::CAREFUL_OFF {
                self.level = Level::Normal;
            }
        } else if Self::lasted(self.careful_from, now, self.sustain_seconds) {
            self.level = Level::Careful;
        }
        self.level
    }
}

/// How many heavy jobs may run at once: one, or none while memory is held
/// (`slots`). `used` and `budget` are kept for callers; they no longer
/// matter.
pub fn slots(level: Level, _used: Option<i64>, _budget: Option<i64>) -> usize {
    if level == Level::Hold { 0 } else { 1 }
}

/// The pieces of a recommended limit, so the answer can be shown (`parts`
/// in Python's `Recommendation`): a name and its MiB.
pub struct Recommendation {
    pub gb: i64,
    pub parts: Vec<(&'static str, i64)>,
}

/// A deliberately conservative recommended limit: a plain sum, rounded up
/// to whole GB (`recommend_limit`).
pub fn recommend_limit(songs: i64, parallel_downloads: i64) -> Recommendation {
    let library = (songs.max(0) as f64 / 1000.0 * PER_1K_SONGS_MIB as f64).ceil() as i64;
    let parts = vec![
        ("base", BASE_MIB as i64),
        ("library", library),
        (
            "downloads",
            parallel_downloads.max(0) * PER_DOWNLOAD_MIB as i64,
        ),
        ("headroom", HEADROOM_MIB as i64),
    ];
    let total: i64 = parts.iter().map(|(_key, mib)| *mib).sum();
    let gb = (((total as f64) / 1024.0).ceil() as i64).max(1);
    Recommendation { gb, parts }
}

/// Free memory back to the OS where possible (`trim`). `gc.collect()` has no
/// direct Rust equivalent, so this only asks glibc to return free arena
/// memory; off glibc it is a no-op. Never raises.
pub fn trim() {
    // SAFETY: `malloc_trim` is a libc function taking one int and returning
    // one int; calling it with 0 is the documented "release free memory"
    // request. On a libc without it the symbol is absent and the call is
    // skipped.
    #[cfg(all(target_env = "gnu", target_os = "linux"))]
    unsafe {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_whole_budget_is_stored_as_an_integer() {
        assert_eq!(parse_budget_gb(&json!(0)), Ok(json!(0)));
        assert_eq!(parse_budget_gb(&json!(1024)), Ok(json!(1024)));
        assert_eq!(parse_budget_gb(&json!(4.0)), Ok(json!(4)));
        assert_eq!(parse_budget_gb(&json!("8")), Ok(json!(8)));
    }

    #[test]
    fn a_fractional_budget_is_rounded_to_one_decimal() {
        assert_eq!(parse_budget_gb(&json!(4.5)), Ok(json!(4.5)));
        assert_eq!(parse_budget_gb(&json!(4.56)), Ok(json!(4.6)));
        assert_eq!(parse_budget_gb(&json!(4.44)), Ok(json!(4.4)));
    }

    #[test]
    fn out_of_range_or_unparseable_is_rejected() {
        assert_eq!(parse_budget_gb(&json!(-1)), Err(OUT_OF_RANGE.to_string()));
        assert_eq!(parse_budget_gb(&json!(2000)), Err(OUT_OF_RANGE.to_string()));
        assert_eq!(
            parse_budget_gb(&json!(true)),
            Err(MUST_BE_NUMBER.to_string())
        );
        assert_eq!(
            parse_budget_gb(&json!("lots")),
            Err(MUST_BE_NUMBER.to_string())
        );
        assert_eq!(
            parse_budget_gb(&json!(null)),
            Err(MUST_BE_NUMBER.to_string())
        );
        assert_eq!(
            parse_budget_gb(&json!([1])),
            Err(MUST_BE_NUMBER.to_string())
        );
    }

    /// A fresh, empty directory for one test, like pytest's `tmp_path`.
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-memory-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The fake `/proc` tree `_write_proc` builds.
    fn write_proc(root: &Path, rss_kb: i64, total_kb: i64) {
        let proc = root.join("proc");
        std::fs::create_dir_all(proc.join("self")).unwrap();
        std::fs::write(
            proc.join("self/status"),
            format!("Name:\tpython\nVmRSS:\t  {rss_kb} kB\n"),
        )
        .unwrap();
        std::fs::write(
            proc.join("meminfo"),
            format!("MemTotal:       {total_kb} kB\n"),
        )
        .unwrap();
    }

    #[test]
    fn cgroup2_working_set_subtracts_inactive_file() {
        let root = temp_dir("cg2");
        let cg = root.join("sys/fs/cgroup");
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::write(cg.join("memory.max"), "4294967296\n").unwrap();
        std::fs::write(cg.join("memory.current"), "3000000000\n").unwrap();
        std::fs::write(cg.join("memory.stat"), "anon 1\ninactive_file 1000000000\n").unwrap();
        let r = read_memory(&root);
        assert_eq!(r.source, Source::Cgroup2);
        assert_eq!(r.used, Some(2000000000));
        assert_eq!(r.limit, Some(4294967296));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cgroup2_max_means_no_limit_uses_process() {
        let root = temp_dir("cg2-max");
        let cg = root.join("sys/fs/cgroup");
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::write(cg.join("memory.max"), "max\n").unwrap();
        write_proc(&root, 512000, 16000000);
        let r = read_memory(&root);
        assert_eq!(r.source, Source::Process);
        assert_eq!(r.used, Some(512000 * 1024));
        assert_eq!(r.limit, None);
        assert_eq!(r.machine, Some(16000000 * 1024));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cgroup1_working_set() {
        let root = temp_dir("cg1");
        let cg = root.join("sys/fs/cgroup/memory");
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::write(cg.join("memory.limit_in_bytes"), "2147483648\n").unwrap();
        std::fs::write(cg.join("memory.usage_in_bytes"), "1500000000\n").unwrap();
        std::fs::write(
            cg.join("memory.stat"),
            "cache 1\ntotal_inactive_file 500000000\n",
        )
        .unwrap();
        let r = read_memory(&root);
        assert_eq!(r.source, Source::Cgroup1);
        assert_eq!(r.used, Some(1000000000));
        assert_eq!(r.limit, Some(2147483648));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cgroup1_huge_limit_means_no_limit() {
        let root = temp_dir("cg1-huge");
        let cg = root.join("sys/fs/cgroup/memory");
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::write(cg.join("memory.limit_in_bytes"), "9223372036854771712\n").unwrap();
        std::fs::write(cg.join("memory.usage_in_bytes"), "1500000000\n").unwrap();
        write_proc(&root, 512000, 16000000);
        let r = read_memory(&root);
        // No limit, but the container's count (child programs included).
        assert_eq!(r.source, Source::Cgroup1);
        assert_eq!(r.used, Some(1500000000));
        assert_eq!(r.limit, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_when_nothing_readable() {
        let root = temp_dir("nothing");
        assert_eq!(read_memory(&root).source, Source::Unknown);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn budget_auto_and_manual() {
        assert_eq!(
            budget_bytes(
                0.0,
                &MemoryReading {
                    used: Some(1),
                    limit: Some(4_000_000_000),
                    machine: None,
                    source: Source::Cgroup2,
                }
            ),
            Some(3_400_000_000)
        );
        assert_eq!(
            budget_bytes(
                0.0,
                &MemoryReading {
                    used: Some(1),
                    limit: None,
                    machine: Some(16_000_000_000),
                    source: Source::Process,
                }
            ),
            Some(8_000_000_000)
        );
        assert_eq!(
            budget_bytes(
                3.0,
                &MemoryReading {
                    used: Some(1),
                    limit: None,
                    machine: None,
                    source: Source::Unknown,
                }
            ),
            Some(3 * 1024_i64.pow(3))
        );
        assert_eq!(
            budget_bytes(
                0.0,
                &MemoryReading {
                    used: None,
                    limit: None,
                    machine: None,
                    source: Source::Unknown,
                }
            ),
            None
        );
    }

    #[test]
    fn budget_never_counts_a_limit_above_the_machine() {
        // A 16 GB limit on an 8 GB machine: the machine runs out first.
        let machine = 8_000_000_000;
        let reading = MemoryReading {
            used: Some(1),
            limit: Some(16_000_000_000),
            machine: Some(machine),
            source: Source::Cgroup2,
        };
        assert_eq!(budget_bytes(0.0, &reading), Some(machine * 85 / 100));
        // A limit below the machine stays as it is.
        let reading = MemoryReading {
            used: Some(1),
            limit: Some(4_000_000_000),
            machine: Some(machine),
            source: Source::Cgroup2,
        };
        assert_eq!(budget_bytes(0.0, &reading), Some(3_400_000_000));
    }

    #[test]
    fn hold_has_gap_and_minimum_time() {
        let mut lv = MemoryLevel::default();
        let budget = Some(1000);
        assert_eq!(lv.update(Some(700), budget, 0.0), Level::Careful);
        assert_eq!(lv.update(Some(850), budget, 1.0), Level::Hold);
        // below 60% but < 30 s
        assert_eq!(lv.update(Some(590), budget, 20.0), Level::Hold);
        // 84% does not release
        assert_eq!(lv.update(Some(840), budget, 25.0), Level::Hold);
        // below 60%, 31 s later
        assert_eq!(lv.update(Some(590), budget, 32.0), Level::Careful);
        assert_eq!(lv.level, Level::Careful);
        // below 65% leaves careful
        assert_eq!(lv.update(Some(640), budget, 33.0), Level::Normal);
    }

    #[test]
    fn unknown_memory_is_normal() {
        let mut lv = MemoryLevel::default();
        assert_eq!(lv.update(None, None, 0.0), Level::Normal);
        assert_eq!(lv.update(Some(500), None, 1.0), Level::Normal);
    }

    #[test]
    fn slots_returns() {
        assert_eq!(slots(Level::Hold, Some(900), Some(1000)), 0);
        assert_eq!(slots(Level::Careful, Some(700), Some(1000)), 1);
        assert_eq!(slots(Level::Normal, Some(500), Some(1000)), 1);
        assert_eq!(slots(Level::Normal, Some(300), Some(1000)), 1);
        assert_eq!(slots(Level::Normal, None, None), 1);
    }

    #[test]
    fn slots_never_more_than_one() {
        assert_eq!(slots(Level::Normal, Some(1), Some(100)), 1);
        assert_eq!(slots(Level::Normal, Some(399), Some(1000)), 1);
        assert_eq!(slots(Level::Hold, Some(1), Some(100)), 0);
    }

    #[test]
    fn recommend_limit_rounds_up_and_explains() {
        let r = recommend_limit(70_000, 8);
        let total: i64 = r.parts.iter().map(|(_key, mib)| *mib).sum();
        assert!(r.gb * 1024 >= total);
        let keys: Vec<&str> = r.parts.iter().map(|(key, _mib)| *key).collect();
        assert_eq!(keys, ["base", "library", "downloads", "headroom"]);
        assert!(recommend_limit(0, 1).gb >= 1);
    }

    #[test]
    fn trim_never_raises() {
        trim();
    }
}
