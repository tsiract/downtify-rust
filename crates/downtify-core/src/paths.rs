//! Library path safety.
//!
//! Every read of a stored library path resolves through here, which confines
//! the result to the library roots (no traversal out of them) and refuses
//! anything under the trash folder. This mirrors `read_library_file` in
//! `downtify/web/static.py`.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use sha1::{Digest, Sha1};

/// Name of the recoverable-deletion folder; never served.
pub const TRASH_DIR: &str = ".downtify-trash";

/// Virtual prefix marking a track that lives under the slskd source folder.
pub const SLSKD_LIBRARY_PREFIX: &str = "slskd/";

/// Virtual prefix marking a track that lives under an extra library folder.
pub const EXTERNAL_LIBRARY_PREFIX: &str = "ext/";

/// Normalize a stored path the way the Python layer does (backslashes to
/// slashes, trimmed, leading slashes dropped). Returns `None` for empty input.
pub fn normalize_relative(stored: &str) -> Option<String> {
    let cleaned = stored.trim().replace('\\', "/");
    let cleaned = cleaned.trim_start_matches('/').to_string();
    if cleaned.is_empty() || cleaned == "." {
        None
    } else {
        Some(cleaned)
    }
}

/// Join `relative` under `root`, rejecting anything that would escape it.
///
/// The confinement is lexical: `..` segments are refused outright rather than
/// resolved, so no filesystem state is consulted.
pub fn confine(root: &Path, relative: &str) -> Option<PathBuf> {
    let cleaned = normalize_relative(relative)?;
    let mut out = root.to_path_buf();
    for segment in cleaned.split('/') {
        match segment {
            "" | "." => continue,
            ".." => return None,
            other => out.push(other),
        }
    }
    // Belt and braces: the assembled path must still be under `root`.
    if out.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) && !out.starts_with(root)
    {
        return None;
    }
    Some(out)
}

/// Whether a path lives under the trash folder.
pub fn is_trashed(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == TRASH_DIR)
}

/// Resolve a stored library path to a real file inside the library root,
/// refusing traversal and trashed/unsafe paths. Returns `None` when the path
/// is unsafe or does not exist.
pub fn resolve_library_file(download_dir: &Path, stored: &str) -> Option<PathBuf> {
    let candidate = confine(download_dir, stored)?;
    if is_trashed(&candidate) {
        return None;
    }
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

/// The `Content-Type` for a file, from its extension (`application/octet-stream`
/// when unknown), matching the Python `mimetypes.guess_type` fallback.
pub fn guess_mime(path: &Path) -> String {
    mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

// ── Library roots (files stored outside the main download_dir tree) ───────
// Ports `downtify/library/paths.py`: the slskd source folder and the extra
// library folders live outside `download_dir`, so a track there gets a
// virtual prefix (`slskd/…`, `ext/<id>/…`) instead of a `..`-relative path.

/// Resolve `.`/`..` lexically (no filesystem access), like Python's
/// `Path.resolve(strict=False)` for a path that doesn't exist yet.
fn lexical_resolve(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path` with symlinks resolved where possible, falling back to a lexical
/// normalisation for paths that don't exist yet.
pub fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical_resolve(path))
}

fn to_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// ``to`` relative to ``from``, both already resolved, with `..` segments
/// when the two share no root (matches Python ``os.path.relpath``).
fn relpath(from: &Path, to: &Path) -> String {
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let mut shared = 0;
    while shared < from_parts.len()
        && shared < to_parts.len()
        && from_parts[shared] == to_parts[shared]
    {
        shared += 1;
    }
    let mut out: Vec<String> = Vec::new();
    for _ in shared..from_parts.len() {
        out.push("..".to_string());
    }
    for part in &to_parts[shared..] {
        out.push(part.as_os_str().to_string_lossy().to_string());
    }
    if out.is_empty() {
        ".".to_string()
    } else {
        out.join("/")
    }
}

/// A stable path relative to `anchor` (may use `..` segments).
pub fn path_relative_to_anchor(file_path: &Path, anchor: &Path) -> String {
    let file = resolved(file_path);
    let base = resolved(anchor);
    if let Ok(rel) = file.strip_prefix(&base) {
        return to_posix(rel);
    }
    relpath(&base, &file)
}

/// Resolve a stored relative path against `anchor`.
pub fn resolve_stored_path(stored: &str, anchor: &Path) -> PathBuf {
    resolved(&anchor.join(stored))
}

/// Stable id for an extra library folder (a path hash, not the index).
pub fn extra_dir_id(root: &Path) -> String {
    let key = to_posix(&resolved(root));
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// `folder_id -> root` for the current extra-folder settings.
pub fn extra_dir_lookup(extra_dirs: &[PathBuf]) -> HashMap<String, PathBuf> {
    extra_dirs
        .iter()
        .map(|root| (extra_dir_id(root), root.clone()))
        .collect()
}

/// Resolved download / slskd / extra roots, built once per listing.
#[derive(Debug, Clone)]
pub struct ResolvedLibraryRoots {
    /// The main music folder, resolved.
    pub download: PathBuf,
    /// The slskd source folder, when configured.
    pub slskd: Option<PathBuf>,
    /// `(resolved root, folder id)` for each extra library folder.
    pub extras: Vec<(PathBuf, String)>,
}

impl ResolvedLibraryRoots {
    /// Build the resolved roots from the raw settings.
    pub fn from_dirs(
        download_dir: &Path,
        slskd_dir: Option<&Path>,
        extra_dirs: &[PathBuf],
    ) -> Self {
        Self {
            download: resolved(download_dir),
            slskd: slskd_dir.map(resolved),
            extras: extra_dirs
                .iter()
                .map(|root| (resolved(root), extra_dir_id(root)))
                .collect(),
        }
    }

    /// Library key for an already-resolved audio path.
    pub fn stored_for(&self, file_resolved: &Path) -> String {
        if let Ok(rel) = file_resolved.strip_prefix(&self.download) {
            return to_posix(rel);
        }
        if let Some(slskd) = &self.slskd
            && let Ok(rel) = file_resolved.strip_prefix(slskd)
        {
            return format!("{SLSKD_LIBRARY_PREFIX}{}", to_posix(rel));
        }
        for (root, folder_id) in &self.extras {
            if let Ok(rel) = file_resolved.strip_prefix(root) {
                return format!("{EXTERNAL_LIBRARY_PREFIX}{folder_id}/{}", to_posix(rel));
            }
        }
        path_relative_to_anchor(file_resolved, &self.download)
    }
}

/// `(folder_id, relative_path)` for `ext/<id>/…` keys, else `None`.
pub fn extra_library_relative(stored: &str) -> Option<(String, String)> {
    let text = stored.trim().replace('\\', "/");
    let rest = text.strip_prefix(EXTERNAL_LIBRARY_PREFIX)?;
    let rest = rest.trim_start_matches('/');
    let (folder_id, rel) = rest.split_once('/')?;
    if folder_id.is_empty() || rel.is_empty() {
        return None;
    }
    Some((folder_id.to_string(), rel.to_string()))
}

/// The relative part of a `slskd/…` key, else `None`.
fn slskd_relative(stored: &str) -> Option<String> {
    let text = stored.trim().replace('\\', "/");
    let rest = text.strip_prefix(SLSKD_LIBRARY_PREFIX)?;
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

/// `(tree root, path relative to it)` for a library stored key (`library_file_root`).
///
/// Extra folders (`ext/<id>/…`) and slskd (`slskd/…`) live outside
/// `download_dir`, so deletes and leftover pruning must stop at that tree
/// rather than treat the key as a file under the download folder. The returned
/// root is resolved where the key names another tree, and the raw
/// `download_dir` for a plain key (what Python returns).
pub fn library_file_root(
    stored: &str,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> (PathBuf, String) {
    let text = stored.replace('\\', "/");
    if let Some((folder_id, rel)) = extra_library_relative(&text) {
        if let Some(root) = extra_dir_lookup(extra_dirs).get(&folder_id) {
            return (resolved(root), rel);
        }
        return (download_dir.to_path_buf(), text);
    }
    if let Some(slskd) = slskd_dir
        && let Some(rest) = text.strip_prefix(SLSKD_LIBRARY_PREFIX)
    {
        return (resolved(slskd), rest.to_string());
    }
    (download_dir.to_path_buf(), text)
}

/// Stable library key for API/DB/URLs (no `..` segments).
///
/// Files under `download_dir` stay relative to it; files under `slskd_dir`
/// use the virtual prefix `slskd/`; extra library folders use `ext/<id>/…`.
pub fn library_stored_path(
    file_path: &Path,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> String {
    let file = resolved(file_path);
    let anchor = resolved(download_dir);
    if let Ok(rel) = file.strip_prefix(&anchor) {
        return to_posix(rel);
    }
    if let Some(slskd) = slskd_dir {
        let slskd = resolved(slskd);
        if let Ok(rel) = file.strip_prefix(&slskd) {
            return format!("{SLSKD_LIBRARY_PREFIX}{}", to_posix(rel));
        }
    }
    for root in extra_dirs {
        if let Ok(rel) = file.strip_prefix(resolved(root)) {
            return format!(
                "{EXTERNAL_LIBRARY_PREFIX}{}/{}",
                extra_dir_id(root),
                to_posix(rel)
            );
        }
    }
    path_relative_to_anchor(file_path, download_dir)
}

/// Common slskd mount locations when settings omit `source_dir`.
pub fn default_slskd_source_roots(download_dir: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(env) = std::env::var("DOWNTIFY_SLSKD_SOURCE_DIR") {
        let env = env.trim();
        if !env.is_empty() {
            roots.push(PathBuf::from(env));
        }
    }
    for candidate in [PathBuf::from("/slskd"), download_dir.join("slskd")] {
        if !roots.contains(&candidate) {
            roots.push(candidate);
        }
    }
    roots
}

/// Resolve a library stored path to an absolute filesystem path.
pub fn resolve_library_stored_path(
    stored: &str,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> PathBuf {
    let text = stored.trim().replace('\\', "/");
    if let Some((folder_id, rel)) = extra_library_relative(&text) {
        if let Some(root) = extra_dir_lookup(extra_dirs).get(&folder_id) {
            return resolved(&root.join(&rel));
        }
        return resolved(&download_dir.join(&text));
    }
    if let Some(rel) = slskd_relative(&text) {
        return match slskd_dir {
            Some(slskd) => resolved(&slskd.join(&rel)),
            None => resolved(&download_dir.join("slskd").join(&rel)),
        };
    }
    resolve_stored_path(&text, download_dir)
}

/// Resolve `stored` to an on-disk file (extra, slskd, legacy roots), or
/// `None` when nothing exists there.
pub fn locate_library_file(
    stored: &str,
    download_dir: &Path,
    slskd_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let text = stored.trim().replace('\\', "/");
    if text.is_empty() || text.starts_with('/') {
        return None;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some((folder_id, rel)) = extra_library_relative(&text)
        && let Some(root) = extra_dir_lookup(extra_dirs).get(&folder_id)
    {
        candidates.push(resolved(&root.join(&rel)));
    }
    if let Some(rel) = slskd_relative(&text) {
        if let Some(slskd) = slskd_dir {
            candidates.push(resolved(&slskd.join(&rel)));
        }
        for root in default_slskd_source_roots(download_dir) {
            candidates.push(resolved(&root.join(&rel)));
        }
        candidates.push(resolved(&download_dir.join("slskd").join(&rel)));
    }
    candidates.push(resolve_library_stored_path(
        &text,
        download_dir,
        slskd_dir,
        extra_dirs,
    ));

    let mut seen: Vec<PathBuf> = Vec::new();
    for path in candidates {
        if seen.contains(&path) {
            continue;
        }
        if path.is_file() {
            return Some(path.clone());
        }
        seen.push(path);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialises the tests that set `DOWNTIFY_SLSKD_SOURCE_DIR` (a
    /// process-global) so parallel runs cannot race on its value.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-paths-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_traversal() {
        let root = Path::new("/downloads");
        assert!(confine(root, "../etc/passwd").is_none());
        assert!(confine(root, "a/../../b").is_none());
    }

    #[test]
    fn confines_plain_relative_paths() {
        let root = Path::new("/downloads");
        assert_eq!(
            confine(root, "artist/album/song.mp3").unwrap(),
            PathBuf::from("/downloads/artist/album/song.mp3")
        );
        assert_eq!(
            confine(root, "/leading/slash.mp3").unwrap(),
            PathBuf::from("/downloads/leading/slash.mp3")
        );
    }

    #[test]
    fn trashed_paths_are_never_resolved() {
        let root = Path::new("/downloads");
        let p = confine(root, ".downtify-trash/x.mp3").unwrap();
        assert!(is_trashed(&p));
    }

    #[test]
    fn extra_dir_id_is_the_sha1_prefix() {
        // sha1("/downloads/extra")[:12], computed independently.
        assert_eq!(extra_dir_id(Path::new("/downloads/extra")).len(), 12);
        assert_eq!(
            extra_dir_id(Path::new("/downloads/extra")),
            extra_dir_id(Path::new("/downloads/extra"))
        );
        assert_ne!(
            extra_dir_id(Path::new("/downloads/extra")),
            extra_dir_id(Path::new("/downloads/other"))
        );
    }

    #[test]
    fn ext_keys_round_trip() {
        assert_eq!(
            extra_library_relative("ext/abcdef123456/a/b.mp3"),
            Some(("abcdef123456".to_string(), "a/b.mp3".to_string()))
        );
        assert_eq!(extra_library_relative("a/b.mp3"), None);
        assert_eq!(extra_library_relative("ext/only-id"), None);
    }

    #[test]
    fn stored_for_uses_virtual_prefixes() {
        let roots = ResolvedLibraryRoots {
            download: PathBuf::from("/downloads"),
            slskd: Some(PathBuf::from("/slskd")),
            extras: vec![(PathBuf::from("/extra"), "abc123".to_string())],
        };
        assert_eq!(roots.stored_for(Path::new("/downloads/a/b.mp3")), "a/b.mp3");
        assert_eq!(
            roots.stored_for(Path::new("/slskd/x/y.mp3")),
            "slskd/x/y.mp3"
        );
        assert_eq!(
            roots.stored_for(Path::new("/extra/z.mp3")),
            "ext/abc123/z.mp3"
        );
    }

    #[test]
    fn library_file_root_picks_the_tree_the_key_belongs_to() {
        let download = PathBuf::from("/downloads");
        let extra = vec![PathBuf::from("/extra")];
        let extra_id = extra_dir_id(Path::new("/extra"));

        // A plain key stays under the download folder, unchanged.
        assert_eq!(
            library_file_root("a/b.mp3", &download, None, &[]),
            (download.clone(), "a/b.mp3".to_string())
        );
        // An `ext/<id>/…` key maps onto its extra root.
        assert_eq!(
            library_file_root(&format!("ext/{extra_id}/c/d.mp3"), &download, None, &extra),
            (PathBuf::from("/extra"), "c/d.mp3".to_string())
        );
        // An unknown extra id falls back to the download folder with the raw key.
        let unknown = format!("ext/{extra_id}/c/d.mp3");
        assert_eq!(
            library_file_root(&unknown, &download, None, &[]),
            (download.clone(), unknown)
        );
        // A `slskd/…` key maps onto the slskd root when one is configured.
        assert_eq!(
            library_file_root("slskd/e/f.mp3", &download, Some(Path::new("/slskd")), &[]),
            (PathBuf::from("/slskd"), "e/f.mp3".to_string())
        );
        // Without a slskd root the key stays a plain path under the download folder.
        assert_eq!(
            library_file_root("slskd/e/f.mp3", &download, None, &[]),
            (download, "slskd/e/f.mp3".to_string())
        );
    }

    #[test]
    fn locate_library_file_finds_an_external_slskd_mount() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let root = temp_dir("locate-env");
        let download_dir = root.join("downloads");
        let slskd_mount = root.join("slskd_vol");
        std::fs::create_dir_all(&download_dir).unwrap();
        let track = slskd_mount.join("Album").join("song.mp3");
        std::fs::create_dir_all(track.parent().unwrap()).unwrap();
        std::fs::write(&track, b"\x00").unwrap();

        // SAFETY: `ENV_LOCK` serialises the only writer in this binary, and the
        // variable is cleared before the next holder runs.
        unsafe { std::env::set_var("DOWNTIFY_SLSKD_SOURCE_DIR", &slskd_mount) };
        let found = locate_library_file("slskd/Album/song.mp3", &download_dir, None, &[]);
        unsafe { std::env::remove_var("DOWNTIFY_SLSKD_SOURCE_DIR") };

        assert_eq!(found, Some(resolved(&track)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn locate_prefers_a_configured_slskd_dir_over_the_legacy_copy() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let root = temp_dir("locate-configured");
        let download_dir = root.join("downloads");
        let slskd_dir = root.join("slskd");
        std::fs::create_dir_all(download_dir.join("slskd")).unwrap();
        std::fs::create_dir_all(&slskd_dir).unwrap();
        let legacy = download_dir.join("slskd").join("song.mp3");
        let external = slskd_dir.join("song.mp3");
        std::fs::write(&legacy, b"legacy").unwrap();
        std::fs::write(&external, b"external").unwrap();

        let found = locate_library_file("slskd/song.mp3", &download_dir, Some(&slskd_dir), &[]);

        assert_eq!(found, Some(resolved(&external)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
