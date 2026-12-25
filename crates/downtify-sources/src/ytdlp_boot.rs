//! Load the yt-dlp that Settings > YouTube installed, before anything runs it.
//!
//! Ports `downtify/sources/ytdlp/boot.py`. When "Update yt-dlp by itself" is
//! on and a tested version is saved under `<data>/yt-dlp/<version>/`, that
//! folder goes to the front of the search path, so the saved copy wins over
//! the one in the image.
//!
//! If the saved copy can't be loaded, or reports a different version than its
//! folder name, it is taken off the path again and the image's yt-dlp is used.
//! The reason is kept in the returned [`Boot`] so Settings can show it and the
//! updater can go back to the previous version.
//!
//! This file is deliberately pure: reading `yt-dlp`'s reported version needs
//! the runtime (a Python import, or the binary), so the one operation that
//! does it is behind [`VersionLoader`] — the real loader is wired where the
//! process is started; the tests drive a fake.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

/// The settings and state file, next to `settings.json`.
pub const STATE_FILE: &str = "ytdlp.json";
/// Folder holding one sub-folder per installed version.
pub const VERSIONS_DIR: &str = "yt-dlp";
/// Where the data folder lives when `DATABASE_DIR` says nothing.
const DEFAULT_DATA_DIR: &str = "/data";

fn version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\d{4}\.\d{1,2}\.\d{1,2}(?:\.\d+)?(?:\.dev\d+)?$").expect("valid regex")
    })
}

/// What happened at start: `source` is `image` or `saved`; `version` the
/// yt-dlp in use; `error` why a saved copy wasn't used (`BOOT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boot {
    pub source: String,
    pub version: Option<String>,
    pub path: Option<PathBuf>,
    pub error: Option<String>,
    pub wanted: Option<String>,
}

impl Default for Boot {
    fn default() -> Self {
        Boot {
            source: "image".into(),
            version: None,
            path: None,
            error: None,
            wanted: None,
        }
    }
}

/// Loads `yt_dlp.version.__version__`. With `folder` the folder's copy (first
/// on the search path); `None` the image's own. `Err` carries the failure's
/// message (`type(exc).__name__: exc` in Python) — a broken copy never stops
/// start.
pub trait VersionLoader {
    fn load(&mut self, folder: Option<&Path>) -> Result<String, String>;
}

/// `DATABASE_DIR` or `/data` (`data_dir`).
pub fn data_dir() -> PathBuf {
    match std::env::var("DATABASE_DIR") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(DEFAULT_DATA_DIR),
    }
}

/// Whether `value` is a release (`2026.12.6`) or a nightly
/// (`2026.12.6.3813.dev0`) (`valid_version`).
pub fn valid_version(value: &str) -> bool {
    version_re().is_match(value)
}

/// One spelling for one yt-dlp version (`normalized`).
///
/// yt-dlp calls itself `2026.12.06` while PyPI names the same release
/// `2026.12.6`: every release with a one-digit month or day differs by a
/// leading zero. A nightly calls itself `2026.12.06.003813` and is
/// `2026.12.6.3813.dev0` on PyPI.
pub fn normalized(value: &str) -> String {
    let parts: Vec<&str> = value
        .split('.')
        .filter(|part| !part.starts_with("dev"))
        .collect();
    let all_digits = parts
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    if !all_digits {
        return value.to_string();
    }
    parts
        .iter()
        .map(|part| {
            let trimmed = part.trim_start_matches('0');
            if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether `a` and `b` name the same yt-dlp (see [`normalized`])
/// (`same_version`).
pub fn same_version(a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if a.is_empty() || b.is_empty() {
        return false;
    }
    normalized(a) == normalized(b)
}

/// `<base>/yt-dlp/<version>` (`version_dir`).
pub fn version_dir(base: &Path, version: &str) -> PathBuf {
    base.join(VERSIONS_DIR).join(version)
}

/// The saved state as a JSON object; `{}` when it is missing or unreadable
/// (`read_state`).
pub fn read_state(base: &Path) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(base.join(STATE_FILE)) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Whether "Update yt-dlp by itself" is on in a saved `state` (`updating_on`).
///
/// It is on unless someone switched it off (`enabled_set`): saved files from
/// before it was on by default carry `enabled: false` without anyone having
/// chosen it.
pub fn updating_on(state: &Map<String, Value>) -> bool {
    if state.get("enabled_set") == Some(&Value::Bool(true)) {
        return state.get("enabled") == Some(&Value::Bool(true));
    }
    true
}

/// Put the saved yt-dlp first on the search path when it is switched on and
/// loads; otherwise leave the image's (`activate`).
pub fn activate(base: Option<&Path>, loader: &mut impl VersionLoader) -> Boot {
    let base = base.map(Path::to_path_buf).unwrap_or_else(data_dir);
    let state = read_state(&base);
    let wanted = state
        .get("active")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut boot = Boot::default();
    let wanted_version = wanted.as_deref().filter(|value| valid_version(value));
    if updating_on(&state)
        && let Some(wanted) = wanted_version
    {
        boot.wanted = Some(wanted.to_string());
        let folder = version_dir(&base, wanted);
        if folder.join("yt_dlp").join("__init__.py").is_file() {
            match loader.load(Some(&folder)) {
                Ok(loaded) => {
                    if same_version(Some(&loaded), Some(wanted)) {
                        boot.source = "saved".into();
                        boot.version = Some(loaded);
                        boot.path = Some(folder);
                        return boot;
                    }
                    boot.error = Some(format!("the folder holds yt-dlp {loaded}"));
                }
                Err(message) => {
                    boot.error = Some(clip(&message, 300));
                }
            }
        } else {
            boot.error = Some("the saved copy is missing".into());
        }
    }
    boot.version = loader.load(None).ok();
    boot
}

/// The first `max` characters of `text` (`text[:max]`).
fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    //! Mirrors the version-helper and boot cases of
    //! `tests/test_ytdlp_update.py`. The Python boot cases run a real
    //! `yt_dlp` import in a subprocess; here the same decisions are driven
    //! through [`VersionLoader`] with a fake (the real loader is wired at
    //! process start).

    use super::*;

    const NEW: &str = "2099.1.2";
    const PADDED: &str = "2099.01.02"; // what NEW (2099.1.2) reports
    const IMAGE: &str = "2024.04.09"; // the image's yt-dlp, never NEW

    fn base(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-ytdlp-boot-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A saved copy as `_saved_copy` writes it.
    fn saved_copy(base: &Path, version: &str, init: &str) {
        let pkg = version_dir(base, version).join("yt_dlp");
        std::fs::create_dir_all(&pkg).unwrap();
        let init = if init.is_empty() {
            "from . import version\n"
        } else {
            init
        };
        std::fs::write(pkg.join("__init__.py"), init).unwrap();
        std::fs::write(
            pkg.join("version.py"),
            format!("__version__ = '{version}'\n"),
        )
        .unwrap();
    }

    fn write_state(base: &Path, state: Value) {
        std::fs::write(base.join(STATE_FILE), state.to_string()).unwrap();
    }

    /// Answers like Python's import: the folder's `yt_dlp.version.__version__`
    /// (or the failure its `__init__.py` raises), else the image's.
    struct FakeLoader {
        image: String,
    }

    impl VersionLoader for FakeLoader {
        fn load(&mut self, folder: Option<&Path>) -> Result<String, String> {
            let Some(folder) = folder else {
                return Ok(self.image.clone());
            };
            let pkg = folder.join("yt_dlp");
            let init = std::fs::read_to_string(pkg.join("__init__.py")).unwrap_or_default();
            if init.contains("raise RuntimeError(") {
                let message = init.split('"').nth(1).unwrap_or("error");
                return Err(format!("RuntimeError: {message}"));
            }
            let version_py = std::fs::read_to_string(pkg.join("version.py")).unwrap_or_default();
            Ok(version_py
                .split('\'')
                .nth(1)
                .unwrap_or_default()
                .to_string())
        }
    }

    fn load(base: &Path) -> Boot {
        let mut loader = FakeLoader {
            image: IMAGE.into(),
        };
        activate(Some(base), &mut loader)
    }

    // ── version spellings ───────────────────────────────────────────────

    #[test]
    fn version_spellings_with_a_leading_zero_are_the_same() {
        assert!(same_version(Some("2026.12.06"), Some("2026.12.6")));
        assert!(same_version(Some("2026.1.2"), Some("2026.01.02")));
        assert!(!same_version(Some("2026.12.6"), Some("2026.12.7")));
        assert!(!same_version(None, Some("2026.12.6")));
        assert_eq!(normalized("2026.12.06"), "2026.12.6");
    }

    #[test]
    fn valid_version_accepts_releases_and_nightlies() {
        assert!(valid_version("2026.12.6"));
        assert!(valid_version("2026.1.2"));
        assert!(valid_version("2026.12.6.3813.dev0"));
        assert!(!valid_version("../evil"));
        assert!(!valid_version("2026.12"));
    }

    // ── on by default ───────────────────────────────────────────────────

    #[test]
    fn updating_is_on_by_default_and_an_unchosen_off_counts_as_on() {
        assert!(updating_on(&Map::new()));
        // Files saved while it was off by default say `enabled: false`
        // without anyone having switched it off.
        let mut state = Map::new();
        state.insert("enabled".into(), Value::Bool(false));
        assert!(updating_on(&state));
        // A chosen off stays off.
        state.insert("enabled_set".into(), Value::Bool(true));
        assert!(!updating_on(&state));
    }

    // ── boot ────────────────────────────────────────────────────────────

    #[test]
    fn boot_loads_the_saved_copy_when_switched_on() {
        let base = base("on");
        saved_copy(&base, NEW, "");
        write_state(&base, serde_json::json!({"enabled": true, "active": NEW}));

        let boot = load(&base);

        assert_eq!(boot.source, "saved");
        assert_eq!(boot.version.as_deref(), Some(NEW));
        assert_eq!(boot.path, Some(version_dir(&base, NEW)));
    }

    #[test]
    fn boot_ignores_the_saved_copy_when_switched_off() {
        let base = base("off");
        saved_copy(&base, NEW, "");
        write_state(
            &base,
            serde_json::json!({"enabled": false, "enabled_set": true, "active": NEW}),
        );

        let boot = load(&base);

        assert_eq!(boot.source, "image");
        assert_ne!(boot.version.as_deref(), Some(NEW));
        assert_eq!(boot.version.as_deref(), Some(IMAGE));
    }

    #[test]
    fn boot_falls_back_when_the_saved_copy_is_broken() {
        let base = base("broken");
        saved_copy(&base, NEW, "raise RuntimeError(\"broken copy\")\n");
        write_state(&base, serde_json::json!({"enabled": true, "active": NEW}));

        let boot = load(&base);

        assert_eq!(boot.source, "image");
        assert!(
            boot.error
                .as_deref()
                .is_some_and(|e| e.contains("broken copy"))
        );
        assert_ne!(boot.version.as_deref(), Some(NEW));
    }

    #[test]
    fn boot_falls_back_when_the_copy_is_another_version() {
        let base = base("other");
        saved_copy(&base, NEW, "");
        let version_py = version_dir(&base, NEW).join("yt_dlp").join("version.py");
        std::fs::write(&version_py, "__version__ = '2000.1.1'\n").unwrap();
        write_state(&base, serde_json::json!({"enabled": true, "active": NEW}));

        let boot = load(&base);

        assert_eq!(boot.source, "image");
        assert!(
            boot.error
                .as_deref()
                .is_some_and(|e| e.contains("2000.1.1"))
        );
    }

    #[test]
    fn boot_loads_a_saved_copy_that_reports_a_leading_zero() {
        let base = base("padded");
        saved_copy(&base, NEW, "");
        let version_py = version_dir(&base, NEW).join("yt_dlp").join("version.py");
        std::fs::write(&version_py, format!("__version__ = '{PADDED}'\n")).unwrap();
        write_state(&base, serde_json::json!({"enabled": true, "active": NEW}));

        let boot = load(&base);

        assert_eq!(boot.source, "saved");
        assert_eq!(boot.version.as_deref(), Some(PADDED));
        assert_eq!(boot.error, None);
    }

    #[test]
    fn boot_without_a_saved_copy_uses_the_image() {
        let base = base("none");
        write_state(&base, serde_json::json!({"enabled": true, "active": NEW}));

        let boot = load(&base);

        assert_eq!(boot.source, "image");
        assert_eq!(boot.error.as_deref(), Some("the saved copy is missing"));
        assert_eq!(boot.version.as_deref(), Some(IMAGE));
    }
}
