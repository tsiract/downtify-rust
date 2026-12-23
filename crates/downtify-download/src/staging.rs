//! The yt-dlp staging folder: `in-progress/` → `completed/` (`INT-02`,
//! `FAIL-113`).
//!
//! Reproduces `downtify/sources/ytdlp/folder.py` (`YtdlpFolder`). Two folders
//! under the root (`YTDLP_DIR`, default `<data>/ytdlp`), deliberately outside
//! the music folder so Navidrome and the library scan never see a half-finished
//! file:
//!
//! * `in-progress/` — one folder per download, where the `.part` file, the
//!   upstream audio and the converted file live. The folder goes when the
//!   download ends, however it ends, so a failed or stopped download never
//!   leaves a half-done or untagged file in the library.
//! * `completed/` — a finished, tagged song on its way into the library, at the
//!   same relative path it gets there. A song left here by a restart is moved
//!   into the library at the next start ([`Staging::recover`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The in-progress folder name.
pub const IN_PROGRESS: &str = "in-progress";
/// The completed folder name.
pub const COMPLETED: &str = "completed";
/// Marks a copy on its way into the library from another disk; it is renamed
/// into place once complete.
pub const MOVING_SUFFIX: &str = ".downtify-moving";

/// Move `source` to `dest`, replacing it, without `dest` ever being a
/// half-written file: a rename on the same disk; from another disk, a copy
/// under a hidden name beside `dest`, renamed once complete.
pub fn move_into_place(source: &Path, dest: &Path) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(source, dest).is_ok() {
        return Ok(());
    }
    // Another disk (EXDEV) — copy instead.
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let partial = dest.with_file_name(format!(".{name}{MOVING_SUFFIX}"));
    let copied = (|| -> io::Result<()> {
        std::fs::copy(source, &partial)?;
        std::fs::File::open(&partial)?.sync_all()?;
        std::fs::rename(&partial, dest)?;
        Ok(())
    })();
    if let Err(err) = copied {
        let _ = std::fs::remove_file(&partial);
        return Err(err);
    }
    let _ = std::fs::remove_file(source);
    Ok(())
}

/// The `in-progress` / `completed` folders under a root.
#[derive(Debug, Clone)]
pub struct Staging {
    root: PathBuf,
}

impl Staging {
    /// Build the staging folders under `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Staging { root: root.into() }
    }

    /// The staging root (the yt-dlp folder).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The in-progress folder.
    pub fn in_progress(&self) -> PathBuf {
        self.root.join(IN_PROGRESS)
    }

    /// The completed folder.
    pub fn completed(&self) -> PathBuf {
        self.root.join(COMPLETED)
    }

    /// Create both folders.
    pub fn ensure(&self) -> io::Result<()> {
        std::fs::create_dir_all(self.in_progress())?;
        std::fs::create_dir_all(self.completed())?;
        Ok(())
    }

    /// Start a new, empty folder for one download; it is removed when the
    /// returned [`JobFolder`] is dropped.
    pub fn begin_job(&self) -> io::Result<JobFolder> {
        let path = self.in_progress().join(unique_id());
        std::fs::create_dir_all(&path)?;
        Ok(JobFolder { path })
    }

    /// Move the finished `source` to `dest` in the library, through
    /// `completed/` (at `dest`'s path under `library_root`) so a restart
    /// part-way still gets it there.
    pub fn deliver(
        &self,
        source: &Path,
        dest: &Path,
        library_root: Option<&Path>,
    ) -> io::Result<()> {
        let rel = library_root.and_then(|root| relative_under(dest, root));
        let staged = match &rel {
            Some(rel) => {
                let staged = self.completed().join(rel);
                move_into_place(source, &staged)?;
                staged
            }
            None => source.to_path_buf(),
        };
        move_into_place(&staged, dest)?;
        if let Some(rel) = rel
            && let Some(parent) = self.completed().join(rel).parent()
        {
            prune_empty(parent, &self.completed());
        }
        Ok(())
    }

    /// At start-up: drop what unfinished downloads left in `in-progress/` and
    /// move what `completed/` holds into the library.
    ///
    /// `(left-overs removed, songs moved in)`. A song the library already has a
    /// file for is not moved over it.
    pub fn recover(&self, library_root: &Path) -> io::Result<(usize, usize)> {
        let mut removed = 0;
        let in_progress = self.in_progress();
        if in_progress.is_dir() {
            for entry in std::fs::read_dir(&in_progress)? {
                let entry = entry?;
                removed += 1;
                let path = entry.path();
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }

        let mut moved = 0;
        let completed = self.completed();
        if completed.is_dir() {
            let mut files = Vec::new();
            collect_files(&completed, &mut files)?;
            files.sort();
            for path in files {
                let Ok(rel) = path.strip_prefix(&completed) else {
                    continue;
                };
                let dest = library_root.join(rel);
                if dest.exists() {
                    let _ = std::fs::remove_file(&path);
                } else if move_into_place(&path, &dest).is_ok() {
                    moved += 1;
                }
            }
            prune_empty_dirs(&completed);
        }
        Ok((removed, moved))
    }
}

/// One download's private folder under `in-progress/`, removed on drop
/// whatever the outcome (`FAIL-113`).
#[derive(Debug)]
pub struct JobFolder {
    path: PathBuf,
}

impl JobFolder {
    /// The folder yt-dlp writes into.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for JobFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// `dest`'s path relative to `root`, lexically, or `None` when it is not under
/// it.
fn relative_under(dest: &Path, root: &Path) -> Option<PathBuf> {
    dest.strip_prefix(root).ok().map(Path::to_path_buf)
}

/// Every file under `dir`, recursively.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            collect_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// Remove empty folders under `dir`, deepest first.
fn prune_empty_dirs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    children.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for child in children {
        if child.is_dir() {
            prune_empty_dirs(&child);
            let _ = std::fs::remove_dir(&child);
        }
    }
}

/// Remove `folder` and its parents up to (not including) `stop` while they are
/// empty.
fn prune_empty(folder: &Path, stop: &Path) {
    let mut current = folder.to_path_buf();
    while current != stop && current.starts_with(stop) {
        if std::fs::remove_dir(&current).is_err() {
            return;
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => return,
        }
    }
}

/// A short, unique folder name (process id, wall-clock nanoseconds, a counter).
fn unique_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}{:x}", std::process::id(), nanos, counter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-staging-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_job_folder_is_removed_on_drop() {
        let root = temp("job");
        let staging = Staging::new(&root);
        staging.ensure().unwrap();
        let path = {
            let job = staging.begin_job().unwrap();
            std::fs::write(job.path().join("song.part"), b"x").unwrap();
            assert!(job.path().is_dir());
            job.path().to_path_buf()
        };
        // Dropped: nothing half-done is left behind.
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deliver_goes_through_completed_and_into_the_library() {
        let root = temp("deliver");
        let library = temp("deliver-lib");
        let staging = Staging::new(&root);
        staging.ensure().unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let job = staging.begin_job().unwrap();
        let source = job.path().join("song.mp3");
        std::fs::write(&source, b"audio").unwrap();
        let dest = library.join("Artist/Album/song.mp3");
        staging.deliver(&source, &dest, Some(&library)).unwrap();

        assert!(dest.is_file());
        assert_eq!(std::fs::read(&dest).unwrap(), b"audio");
        // The completed folder's empty folders are pruned back.
        assert!(!staging.completed().join("Artist/Album").exists());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn deliver_without_a_root_moves_straight_to_the_destination() {
        let root = temp("deliver-plain");
        let staging = Staging::new(&root);
        staging.ensure().unwrap();
        let job = staging.begin_job().unwrap();
        let source = job.path().join("song.mp3");
        std::fs::write(&source, b"audio").unwrap();
        let dest = root.join("out/song.mp3");
        staging.deliver(&source, &dest, None).unwrap();
        assert!(dest.is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_clears_leftovers_and_moves_finished_songs_in() {
        let root = temp("recover");
        let library = temp("recover-lib");
        let staging = Staging::new(&root);
        staging.ensure().unwrap();
        std::fs::create_dir_all(&library).unwrap();

        // An unfinished download left a .part behind.
        let leftover = staging.in_progress().join("abc");
        std::fs::create_dir_all(&leftover).unwrap();
        std::fs::write(leftover.join("song.part"), b"partial").unwrap();
        // A finished song was left in completed/ by a restart.
        let finished = staging.completed().join("Artist/Album/song.mp3");
        std::fs::create_dir_all(finished.parent().unwrap()).unwrap();
        std::fs::write(&finished, b"audio").unwrap();
        // A song the library already has is not moved over it.
        let already = staging.completed().join("Keep/keep.mp3");
        std::fs::create_dir_all(already.parent().unwrap()).unwrap();
        std::fs::write(&already, b"old").unwrap();
        let existing = library.join("Keep/keep.mp3");
        std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
        std::fs::write(&existing, b"newer").unwrap();

        let (removed, moved) = staging.recover(&library).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(moved, 1);
        assert!(!leftover.exists());
        assert_eq!(
            std::fs::read(library.join("Artist/Album/song.mp3")).unwrap(),
            b"audio"
        );
        // The library's own newer file wins; the stale copy is dropped.
        assert_eq!(std::fs::read(&existing).unwrap(), b"newer");
        assert!(!already.exists());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&library);
    }
}
