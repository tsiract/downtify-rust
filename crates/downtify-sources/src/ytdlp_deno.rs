//! A newer Deno for yt-dlp's YouTube challenge solver.
//!
//! Ports `downtify/sources/ytdlp/deno.py`. yt-dlp solves YouTube's JavaScript
//! challenges with Deno. The Docker image brings the Deno of its build day,
//! and newer yt-dlp versions ask for a newer one (`deno>=X` in their `deno`
//! extra). This module reads that wish from a yt-dlp wheel, tells which Deno
//! is in use, and installs a newer one from PyPI's `deno` package (the
//! official Python redistribution of Deno's binaries): its wheel is checked
//! against the SHA-256 PyPI lists, only the `deno` program is taken out, into
//! `<data>/deno/<version>/`, and it must answer `deno --version` with that
//! version before it is used.
//!
//! Deno's Linux build needs glibc. The Alpine-based Docker image brings glibc
//! in `/usr/local/lib/glibc` and points its own Deno there; a Deno from PyPI
//! doesn't know that folder, so there it runs as `deno-bin` behind a two-line
//! `deno` launcher that shows it the way.
//!
//! The download ([`HttpGet`]) and the subprocess ([`Runner`]) are the only two
//! things that leave the process, so each sits behind a trait: the live client
//! and the real `Command` are wired where the updater runs
//! ([`crate::ytdlp_update`]); the tests drive fakes. Everything else — parsing
//! the wish, checking the checksum, the glibc launcher — is pure.

use std::fmt;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

/// PyPI's JSON for the `deno` package.
pub const PYPI_URL: &str = "https://pypi.org/pypi/deno/json";
/// Folder under the data folder holding one sub-folder per version.
pub const DENO_DIR: &str = "deno";
/// Largest wheel accepted (Deno's is about 42 MB).
pub const MAX_WHEEL_BYTES: u64 = 120 * 1024 * 1024;
/// Timeout for the wheel download, in seconds.
pub const REQUEST_TIMEOUT: u64 = 300;
/// Where the Docker image keeps the glibc its Deno runs on.
pub const IMAGE_GLIBC: &str = "/usr/local/lib/glibc";

/// Installing a Deno failed; the message says why, in words (`DenoError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenoError {
    message: String,
}

impl DenoError {
    fn new(message: impl Into<String>) -> Self {
        DenoError {
            message: message.into(),
        }
    }
}

impl From<String> for DenoError {
    fn from(message: String) -> Self {
        DenoError { message }
    }
}

impl From<&str> for DenoError {
    fn from(message: &str) -> Self {
        DenoError {
            message: message.to_string(),
        }
    }
}

impl fmt::Display for DenoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DenoError {}

fn version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+\.\d+\.\d+$").expect("valid regex"))
}

fn wanted_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?m)^Requires-Dist:\s*deno\s*>=\s*([0-9.]+)\s*;.*extra\s*==\s*["']deno["']"#)
            .expect("valid regex")
    })
}

fn deno_version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^deno (\S+)").expect("valid regex"))
}

// ── one blocking GET, behind a seam ─────────────────────────────────────────

/// The body of one response: the parsed JSON when PyPI's metadata was asked
/// for, the raw bytes when a wheel was.
pub struct HttpResponse {
    pub payload: Option<Value>,
    pub content: Vec<u8>,
}

/// One blocking `GET`. The live client is wired where the updater runs; the
/// tests drive a fake. `Err` is Python's `raise_for_status()` failing.
pub trait HttpGet {
    fn get(&self, url: &str, timeout: u64) -> Result<HttpResponse, String>;
}

/// Run a program and hand back its stdout (`subprocess.run(capture_output…
/// check=False)`); `Err` when it can't run (Python's `OSError` /
/// `SubprocessError`).
pub trait Runner {
    fn run(&self, args: &[String]) -> Result<String, String>;
}

/// The machine [`install`] picks a Deno build for (`_wheel_tag`, `IMAGE_GLIBC`
/// and `sys.platform`), read once per process by [`Platform::detect`].
#[derive(Debug, Clone)]
pub struct Platform {
    pub tag: Option<String>,
    pub image_glibc: PathBuf,
    pub windows: bool,
}

impl Platform {
    pub fn detect() -> Self {
        Platform {
            tag: wheel_tag(),
            image_glibc: PathBuf::from(IMAGE_GLIBC),
            windows: std::env::consts::OS == "windows",
        }
    }
}

// ── reading the wish and the running version ────────────────────────────────

/// The parts of a version as numbers; `()` (empty here) when it isn't one
/// (`version_tuple`).
pub fn version_tuple(value: Option<&str>) -> Vec<u64> {
    let Some(value) = value else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for part in value.split('.') {
        match part.parse::<u64>() {
            Ok(number) => parts.push(number),
            Err(_) => return Vec::new(),
        }
    }
    parts
}

/// The lowest Deno a yt-dlp's `METADATA` asks for, if it says
/// (`wanted_version`).
pub fn wanted_version(metadata: &str) -> Option<String> {
    wanted_re()
        .captures(metadata)
        .map(|captures| captures[1].to_string())
}

/// What `<path> --version` says, e.g. `'2.9.8'`; `None` when it can't run
/// (`program_version`).
pub fn program_version(path: Option<&str>, run: &impl Runner) -> Option<String> {
    let path = path?;
    let stdout = run.run(&[path.to_string(), "--version".to_string()]).ok()?;
    deno_version_re()
        .captures(&stdout)
        .map(|captures| captures[1].to_string())
}

/// The Deno on `PATH` (the image's) (`image_deno`).
pub fn image_deno() -> Option<String> {
    which("deno")
}

fn which(name: &str) -> Option<String> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

// ── PyPI's wheel ────────────────────────────────────────────────────────────

/// The wheel tag for this machine (`_wheel_tag`). `os` is Python's
/// `sys.platform` spelling (`linux`, `windows`, `macos`).
pub fn wheel_tag_from(os: &str, arch: &str) -> Option<String> {
    let machine = arch.to_ascii_lowercase();
    if os.starts_with("linux") {
        if matches!(machine.as_str(), "x86_64" | "amd64") {
            return Some("manylinux_2_27_x86_64".into());
        }
        if matches!(machine.as_str(), "aarch64" | "arm64") {
            return Some("manylinux_2_27_aarch64".into());
        }
        return None;
    }
    if os == "windows" && matches!(machine.as_str(), "amd64" | "x86_64") {
        return Some("win_amd64".into());
    }
    if os == "macos" {
        return Some(if machine == "arm64" {
            "macosx_11_0_arm64".into()
        } else {
            "macosx_10_12_x86_64".into()
        });
    }
    None
}

/// [`wheel_tag_from`] against the machine this build runs on.
pub fn wheel_tag() -> Option<String> {
    wheel_tag_from(std::env::consts::OS, std::env::consts::ARCH)
}

/// PyPI's entry for the newest Deno wheel for this machine.
#[derive(Debug, Clone)]
pub struct PickedWheel {
    pub version: String,
    pub url: Value,
    pub sha256: String,
}

/// Pick the wheel to install from a PyPI release, checked against `tag`
/// (`pick_wheel`).
pub fn pick_wheel(release: &Value, tag: Option<&str>) -> Result<PickedWheel, DenoError> {
    let version = as_text(release.get("info").and_then(|info| info.get("version")));
    if !version_re().is_match(&version) {
        return Err(DenoError::new(format!(
            "PyPI named an unexpected Deno version {version:?}"
        )));
    }
    let Some(tag) = tag else {
        return Err(DenoError::new(
            "There is no Deno build for this machine on PyPI",
        ));
    };
    let suffix = format!("-{tag}.whl");
    let entries = release.get("urls").and_then(Value::as_array);
    for entry in entries.into_iter().flatten() {
        let name = as_text(entry.get("filename"));
        let sha = entry
            .get("digests")
            .and_then(|digests| digests.get("sha256"));
        if entry.get("packagetype").and_then(Value::as_str) == Some("bdist_wheel")
            && name.ends_with(&suffix)
            && !entry
                .get("yanked")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            && let Some(sha) = sha.and_then(Value::as_str)
            && sha.len() == 64
        {
            return Ok(PickedWheel {
                version: version.clone(),
                url: entry.get("url").cloned().unwrap_or(Value::Null),
                sha256: sha.to_lowercase(),
            });
        }
    }
    Err(DenoError::new(format!(
        "PyPI has no Deno {version} build for this machine"
    )))
}

/// The `info.version` / `filename` / `url` text of a JSON value, `''` when the
/// field is missing (Python's `str(value or '')`).
fn as_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

// ── installing ──────────────────────────────────────────────────────────────

/// A Deno that is now in place under the data folder (`{'version', 'path'}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    pub path: PathBuf,
}

/// Install PyPI's newest Deno under `base`; [`Installed::version`] and
/// [`Installed::path`].
///
/// Blocking (it downloads about 42 MB). Nothing is kept unless the program
/// answers with the version it should be (`install`).
pub fn install(
    base: &Path,
    platform: &Platform,
    http: &impl HttpGet,
    run: &impl Runner,
) -> Result<Installed, DenoError> {
    let response = http.get(PYPI_URL, 30).map_err(DenoError::from)?;
    let release = response.payload.unwrap_or(Value::Null);
    let wheel = pick_wheel(&release, platform.tag.as_deref())?;
    let version = wheel.version.clone();
    let root = base.join(DENO_DIR);
    let final_dir = root.join(&version);
    let name = if platform.windows { "deno.exe" } else { "deno" };
    let final_path = final_dir.join(name);
    if program_version(final_path.to_str(), run).as_deref() == Some(version.as_str()) {
        return Ok(Installed {
            version,
            path: final_path,
        });
    }
    let url = wheel
        .url
        .as_str()
        .ok_or_else(|| DenoError::new("PyPI listed no Deno download"))?;
    let response = http.get(url, REQUEST_TIMEOUT).map_err(DenoError::from)?;
    let data = response.content;
    if data.len() as u64 > MAX_WHEEL_BYTES {
        return Err(DenoError::new(
            "The Deno download is far larger than expected",
        ));
    }
    if sha256_hex(&data) != wheel.sha256 {
        return Err(DenoError::new(
            "The Deno download did not match the checksum PyPI lists",
        ));
    }
    std::fs::create_dir_all(&root).map_err(|err| DenoError::new(err.to_string()))?;
    let staging = create_temp_dir(&root, &format!(".new-{version}-"))?;
    let result = unpack(&staging, &final_dir, name, &version, &data, platform, run);
    // The work folder goes either way (Python's `finally: rmtree`): on success
    // it was renamed away, so this is a no-op.
    let _ = std::fs::remove_dir_all(&staging);
    result
}

#[allow(clippy::too_many_arguments)]
fn unpack(
    staging: &Path,
    final_dir: &Path,
    name: &str,
    version: &str,
    data: &[u8],
    platform: &Platform,
    run: &impl Runner,
) -> Result<Installed, DenoError> {
    let program = staging.join(name);
    {
        let mut archive =
            ZipArchive::new(Cursor::new(data)).map_err(|err| DenoError::new(err.to_string()))?;
        let member = program_member(&mut archive, version)?;
        let mut source = archive
            .by_name(&member)
            .map_err(|err| DenoError::new(err.to_string()))?;
        let mut out =
            std::fs::File::create(&program).map_err(|err| DenoError::new(err.to_string()))?;
        std::io::copy(&mut source, &mut out).map_err(|err| DenoError::new(err.to_string()))?;
    }
    add_executable(&program);
    let mut answered = program_version(program.to_str(), run);
    if answered.as_deref() != Some(version) && use_image_glibc(&program, platform)? {
        answered = program_version(program.to_str(), run);
    }
    if answered.as_deref() != Some(version) {
        let extra = match &answered {
            Some(text) => format!(" (it says {text})"),
            None => String::new(),
        };
        return Err(DenoError::new(format!(
            "The new Deno {version} does not run here{extra}"
        )));
    }
    if final_dir.exists() {
        let _ = std::fs::remove_dir_all(final_dir);
    }
    std::fs::rename(staging, final_dir).map_err(|err| DenoError::new(err.to_string()))?;
    Ok(Installed {
        version: version.to_string(),
        path: final_dir.join(name),
    })
}

fn program_member(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    version: &str,
) -> Result<String, DenoError> {
    for name in [
        format!("deno-{version}.data/scripts/deno"),
        format!("deno-{version}.data/scripts/deno.exe"),
    ] {
        if archive.by_name(&name).is_ok() {
            return Ok(name);
        }
    }
    Err(DenoError::new("The Deno download holds no deno program"))
}

/// Put `program` behind a launcher that finds the image's glibc; `false` when
/// there is no such glibc here (`_use_image_glibc`).
fn use_image_glibc(program: &Path, platform: &Platform) -> Result<bool, DenoError> {
    if platform.windows || !platform.image_glibc.is_dir() {
        return Ok(false);
    }
    std::fs::rename(program, program.with_file_name("deno-bin"))
        .map_err(|err| DenoError::new(err.to_string()))?;
    std::fs::write(program, launcher(&platform.image_glibc))
        .map_err(|err| DenoError::new(err.to_string()))?;
    set_mode(program, 0o755);
    Ok(true)
}

/// The two-line `deno` launcher that shows PyPI's Deno the image's glibc
/// (`_LAUNCHER`).
fn launcher(glibc: &Path) -> String {
    format!(
        "#!/bin/sh\n\
         # Deno from PyPI, run on the glibc the Docker image brings.\n\
         export LD_LIBRARY_PATH={}\n\
         exec \"$(dirname \"$0\")/deno-bin\" \"$@\"\n",
        glibc.display()
    )
}

/// A unique `.new-<version>-…` work folder under `root`
/// (`tempfile.mkdtemp(prefix=…, dir=…)`).
fn create_temp_dir(root: &Path, prefix: &str) -> Result<PathBuf, DenoError> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tick = COUNTER.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|delta| delta.as_nanos())
        .unwrap_or(0);
    let dir = root.join(format!("{prefix}{}-{tick}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|err| DenoError::new(err.to_string()))?;
    Ok(dir)
}

/// `chmod +x` (`S_IXUSR | S_IXGRP | S_IXOTH`).
fn add_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode() | 0o111;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

// ── cleaning up ─────────────────────────────────────────────────────────────

/// Remove saved Deno versions not in `keep` and left-over work folders
/// (`prune`).
pub fn prune(base: &Path, keep: &std::collections::HashSet<String>) {
    let root = base.join(DENO_DIR);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if keep.contains(&name) {
            continue;
        }
        if version_re().is_match(&name) || name.starts_with(".new-") {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Remove every saved Deno (`remove_all`).
pub fn remove_all(base: &Path) {
    let _ = std::fs::remove_dir_all(base.join(DENO_DIR));
}

#[cfg(test)]
mod tests {
    //! Mirrors the Deno cases of `tests/test_ytdlp_repair.py`
    //! (`test_deno_wish_and_version_reading`, `test_deno_from_pypi_is_checked_
    //! and_must_run`, `test_deno_from_pypi_finds_the_images_glibc`). The
    //! downloads and the subprocess are driven through [`HttpGet`] /
    //! [`Runner`] fakes; the platform (the wheel tag and the image's glibc
    //! folder) is injected through [`Platform`].

    use std::collections::HashSet;
    use std::io::Write as _;

    use serde_json::json;

    use super::*;

    const PROGRAM: &[u8] = b"#!/bin/sh\necho deno 3.0.0\n";

    fn base(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-ytdlp-deno-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A wheel with the given members (STORED, like Python's `zipfile`).
    fn wheel(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, data) in members {
                zip.start_file(*name, options).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn release(version: &str, filename: &str, sha256: &str) -> Value {
        json!({
            "info": {"version": version},
            "urls": [{
                "packagetype": "bdist_wheel",
                "filename": filename,
                "url": "https://files.example/deno.whl",
                "digests": {"sha256": sha256},
            }],
        })
    }

    /// PyPI's metadata and the wheel bytes, like the Python `get` double.
    struct FakeHttp {
        payload: Value,
        content: Vec<u8>,
    }

    impl HttpGet for FakeHttp {
        fn get(&self, url: &str, _timeout: u64) -> Result<HttpResponse, String> {
            if url == PYPI_URL {
                Ok(HttpResponse {
                    payload: Some(self.payload.clone()),
                    content: Vec::new(),
                })
            } else {
                Ok(HttpResponse {
                    payload: None,
                    content: self.content.clone(),
                })
            }
        }
    }

    /// Answers `deno 3.0.0` only when `args[0]` holds exactly `program`
    /// (Python's `run` double of `test_deno_from_pypi_is_checked_and_must_run`).
    struct ExactRunner {
        program: Vec<u8>,
    }

    impl Runner for ExactRunner {
        fn run(&self, args: &[String]) -> Result<String, String> {
            let data = std::fs::read(&args[0]).map_err(|err| err.to_string())?;
            Ok(if data == self.program {
                "deno 3.0.0\n".into()
            } else {
                String::new()
            })
        }
    }

    /// Answers `deno 3.0.0` only when `args[0]` is the glibc launcher over a
    /// `deno-bin` holding `program` (the `run` double of
    /// `test_deno_from_pypi_finds_the_images_glibc`).
    struct LauncherRunner {
        glibc: PathBuf,
        program: Vec<u8>,
    }

    impl Runner for LauncherRunner {
        fn run(&self, args: &[String]) -> Result<String, String> {
            let path = PathBuf::from(&args[0]);
            let launcher =
                String::from_utf8_lossy(&std::fs::read(&path).map_err(|e| e.to_string())?)
                    .to_string();
            let bin = std::fs::read(path.with_file_name("deno-bin"))
                .map(|data| data == self.program)
                .unwrap_or(false);
            let ok = launcher.contains(&format!("LD_LIBRARY_PATH={}", self.glibc.display())) && bin;
            Ok(if ok {
                "deno 3.0.0\n".into()
            } else {
                String::new()
            })
        }
    }

    fn platform(tag: &str, dir: &Path) -> Platform {
        Platform {
            tag: Some(tag.into()),
            image_glibc: dir.join("no-such-glibc"),
            windows: false,
        }
    }

    // ── the wish and the running version ────────────────────────────────

    #[test]
    fn deno_wish_and_version_reading() {
        let ejs_pin = "Requires-Dist: yt-dlp-ejs==0.9.0; extra == 'default'";
        let deno_wish = "Requires-Dist: deno>=2.9.8; extra == 'deno'";
        let meta = format!("Name: yt-dlp\n{ejs_pin}\n{deno_wish}\n");
        assert_eq!(wanted_version(&meta).as_deref(), Some("2.9.8"));
        assert_eq!(wanted_version("Name: yt-dlp\n"), None);

        struct RunOk;
        impl Runner for RunOk {
            fn run(&self, _args: &[String]) -> Result<String, String> {
                Ok("deno 2.9.8 (stable, release)\nv8\n".into())
            }
        }

        assert_eq!(
            program_version(Some("/bin/deno"), &RunOk).as_deref(),
            Some("2.9.8")
        );
        assert_eq!(program_version(None, &RunOk), None);
    }

    // ── a Deno from PyPI ────────────────────────────────────────────────

    #[test]
    fn deno_from_pypi_is_checked_and_must_run() {
        let dir = base("pypi");
        let data = wheel(&[
            ("deno-3.0.0.data/scripts/deno", PROGRAM),
            ("deno/__init__.py", b""),
        ]);
        let tag = "manylinux_x";
        let http = FakeHttp {
            payload: release(
                "3.0.0",
                "deno-3.0.0-py3-none-manylinux_x.whl",
                &sha256_hex(&data),
            ),
            content: data.clone(),
        };
        let run = ExactRunner {
            program: PROGRAM.to_vec(),
        };
        let platform = platform(tag, &dir);

        let installed = install(&dir, &platform, &http, &run).unwrap();

        assert_eq!(installed.version, "3.0.0");
        assert_eq!(std::fs::read(&installed.path).unwrap(), PROGRAM);
        assert_eq!(
            installed.path,
            dir.join(DENO_DIR).join("3.0.0").join("deno")
        );
        let names: Vec<String> = std::fs::read_dir(dir.join(DENO_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["3.0.0"]);

        // A mismatching checksum installs nothing.
        let http = FakeHttp {
            payload: release(
                "3.0.0",
                "deno-3.0.0-py3-none-manylinux_x.whl",
                &"b".repeat(64),
            ),
            content: data,
        };
        std::fs::remove_file(&installed.path).unwrap();
        let error = install(&dir, &platform, &http, &run).unwrap_err();
        assert!(error.to_string().contains("checksum"));
    }

    #[test]
    fn deno_from_pypi_finds_the_images_glibc() {
        let dir = base("glibc");
        let program = b"\x7fELF stock deno".to_vec();
        let data = wheel(&[("deno-3.0.0.data/scripts/deno", program.as_slice())]);
        let glibc = dir.join("glibc");
        let http = FakeHttp {
            payload: release(
                "3.0.0",
                "deno-3.0.0-py3-none-manylinux_x.whl",
                &sha256_hex(&data),
            ),
            content: data.clone(),
        };
        let run = LauncherRunner {
            glibc: glibc.clone(),
            program: program.clone(),
        };
        let platform = Platform {
            tag: Some("manylinux_x".into()),
            image_glibc: glibc.clone(),
            windows: false,
        };
        let data_dir = dir.join("data");

        let error = install(&data_dir, &platform, &http, &run).unwrap_err();
        assert!(error.to_string().contains("does not run here"));

        std::fs::create_dir_all(&glibc).unwrap();
        let installed = install(&data_dir, &platform, &http, &run).unwrap();

        let folder = installed.path.parent().unwrap();
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["deno", "deno-bin"]);
        let launcher = std::fs::read_to_string(&installed.path).unwrap();
        assert!(launcher.starts_with("#!/bin/sh\n"));
    }

    // ── the picker and the cleanup ──────────────────────────────────────

    #[test]
    fn pick_wheel_refuses_odd_versions_and_yanked_files() {
        assert!(
            pick_wheel(
                &json!({"info": {"version": "../evil"}, "urls": []}),
                Some("t")
            )
            .is_err()
        );
        let mut yanked = release("3.0.0", "deno-3.0.0-py3-none-t.whl", &"a".repeat(64));
        yanked["urls"][0]["yanked"] = json!(true);
        assert!(pick_wheel(&yanked, Some("t")).is_err());
        // No build for this machine.
        assert!(
            pick_wheel(
                &release("3.0.0", "deno-3.0.0-py3-none-other.whl", &"a".repeat(64)),
                Some("t")
            )
            .is_err()
        );
    }

    #[test]
    fn prune_keeps_the_wanted_versions_and_the_work_folders() {
        let dir = base("prune");
        let root = dir.join(DENO_DIR);
        for name in ["3.0.0", "3.0.1", ".new-3.0.2-abc", "notes.txt"] {
            let path = root.join(name);
            if name.ends_with(".txt") {
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(&path, b"x").unwrap();
            } else {
                std::fs::create_dir_all(&path).unwrap();
            }
        }
        let keep = HashSet::from(["3.0.0".to_string()]);

        prune(&dir, &keep);

        let mut left: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left, vec!["3.0.0".to_string(), "notes.txt".to_string()]);
    }
}
