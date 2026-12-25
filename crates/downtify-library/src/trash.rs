//! Persistent, reversible music trash (`API-21`, `CAP-06`).
//!
//! Filesystem work runs in a worker: inside the app (`embedded`, the default)
//! or as a separate process (`external`) for installs whose app only mounts the
//! music read-only. No playlist, favourite or ownership record is deleted by
//! this module. A confirmed operation reserves its original path until restored
//! or expired.
//!
//! Ports `downtify/library/trash.py::LibraryTrash`: the three journal tables
//! (`library_trash`, `library_trash_blocks`, `library_trash_meta`), the
//! preview → confirm → move/restore/purge state machine, the identity keys that
//! keep a trashed song out of new downloads, and the root checks that keep a
//! NAS mount from being trusted after it moved.
//!
//! **Deviations from the Python original** (recorded in `known-deviations.md`):
//!
//! * `rename_no_replace` also works on macOS (`renamex_np` with `RENAME_EXCL`),
//!   where the Python build refuses with `atomic_move_unsupported` off Linux;
//! * the store runs its filesystem steps inline in the async methods instead of
//!   on a worker thread (`asyncio.to_thread`), because it also awaits the
//!   journal; the single-process server makes the difference immaterial;
//! * `casefold` is `to_lowercase` (stemming from ⌀ lc), as in
//!   [`crate::visibility`].

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use unicode_normalization::UnicodeNormalization;

use downtify_db::crypto::{hex, random_bytes, random_token};
use downtify_db::{Backend, Db, StoreGroup, Value as SqlValue};

pub use downtify_core::paths::TRASH_DIR;

/// How long a trashed file is kept before it is purged.
pub const RETENTION_DAYS: i64 = 30;
/// [`RETENTION_DAYS`] in seconds.
pub const RETENTION_SECONDS: f64 = (RETENTION_DAYS * 86400) as f64;
/// How long a preview confirmation stays valid.
pub const PREVIEW_SECONDS: f64 = 600.0;
/// How long the hidden paths are trusted before the journal's revision is read
/// again (a separate worker process changes it behind our back).
pub const HIDDEN_RECHECK_SECONDS: f64 = 2.0;
/// The states that reserve an original path.
pub const BLOCKING_STATES: [&str; 8] = [
    "pending",
    "moving",
    "trashed",
    "restore_pending",
    "restoring",
    "purging",
    "purged",
    "error",
];

/// The operations a worker pass picks up (`?` is the current time).
const WORK: &str = "FROM library_trash WHERE state IN ('pending','moving',\
'restore_pending','restoring','purging') OR (state='trashed' AND expires<=?)";

/// SQLite schema for the trash journal (library group). PostgreSQL gets its
/// tables from the migrations.
pub const SQLITE_DDL: &str = "
CREATE TABLE IF NOT EXISTS library_trash (
    id TEXT PRIMARY KEY,
    batch TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    root_key TEXT NOT NULL,
    relative TEXT NOT NULL,
    stored TEXT NOT NULL,
    track_id TEXT NOT NULL DEFAULT '',
    row_json TEXT NOT NULL,
    manifest TEXT NOT NULL,
    state TEXT NOT NULL,
    action TEXT NOT NULL DEFAULT 'move',
    created REAL NOT NULL,
    moved REAL,
    expires REAL,
    error TEXT NOT NULL DEFAULT '',
    blocked INTEGER NOT NULL DEFAULT 1,
    requested_by INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_trash_batch ON library_trash(batch);
CREATE INDEX IF NOT EXISTS idx_trash_stored ON library_trash(stored,state);
CREATE TABLE IF NOT EXISTS library_trash_blocks (
    identity TEXT NOT NULL,
    item_id TEXT NOT NULL,
    PRIMARY KEY(identity, item_id)
);
CREATE TABLE IF NOT EXISTS library_trash_meta (
    key TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
";

/// Which process does the filesystem work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerMode {
    /// Inside the app.
    Embedded,
    /// A separate process.
    External,
}

impl WorkerMode {
    /// Parse a mode name (``embedded`` / ``external``).
    pub fn parse(value: &str) -> Option<WorkerMode> {
        match value {
            "embedded" => Some(WorkerMode::Embedded),
            "external" => Some(WorkerMode::External),
            _ => None,
        }
    }

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkerMode::Embedded => "embedded",
            WorkerMode::External => "external",
        }
    }
}

/// A stable, translatable failure code; never exposes private paths.
#[derive(Debug, Clone, thiserror::Error)]
pub enum TrashError {
    /// The configured root is gone or is a link.
    #[error("root_unavailable")]
    RootUnavailable,
    /// The NAS marker file is missing.
    #[error("nas_marker_missing")]
    NasMarkerMissing,
    /// The NAS marker file changed.
    #[error("nas_marker_changed")]
    NasMarkerChanged,
    /// A path that is not a confined, relative library path.
    #[error("invalid_path")]
    InvalidPath,
    /// A symlinked component where a real one is required.
    #[error("unsafe_symlink")]
    UnsafeSymlink,
    /// The target is not a regular file.
    #[error("not_regular_file")]
    NotRegularFile,
    /// The file changed since the operation was prepared.
    #[error("file_changed")]
    FileChanged,
    /// The platform (or filesystem) cannot promise a non-replacing rename.
    #[error("atomic_move_unsupported")]
    AtomicMoveUnsupported,
    /// A file already exists where a restore would land.
    #[error("restore_collision")]
    RestoreCollision,
    /// The configuration is not one this build supports.
    #[error("unsupported_configuration")]
    UnsupportedConfiguration,
    /// A configured root is missing or not absolute.
    #[error("invalid_root")]
    InvalidRoot,
    /// The chosen folder is not one the trash covers.
    #[error("unsupported_collection")]
    UnsupportedCollection,
    /// No files, or too many.
    #[error("invalid_selection")]
    InvalidSelection,
    /// A song cannot be told apart from another.
    #[error("identity_uncertain")]
    IdentityUncertain,
    /// The confirmation belongs to someone else, or does not exist.
    #[error("confirmation_invalid")]
    ConfirmationInvalid,
    /// The confirmation timed out.
    #[error("confirmation_expired")]
    ConfirmationExpired,
    /// Another operation on the same file is already pending.
    #[error("operation_already_pending")]
    OperationAlreadyPending,
    /// No such journal row.
    #[error("item_not_found")]
    ItemNotFound,
    /// The row is moving or restoring right now.
    #[error("operation_in_progress")]
    OperationInProgress,
    /// The row is not in a state this operation needs.
    #[error("operation_not_complete")]
    OperationNotComplete,
    /// The retention window has passed.
    #[error("retention_expired")]
    RetentionExpired,
    /// The retention window has not passed yet.
    #[error("retention_not_expired")]
    RetentionNotExpired,
    /// The requesting admin is no longer an admin.
    #[error("admin_access_revoked")]
    AdminAccessRevoked,
    /// The trash folder's permissions are unsafe.
    #[error("trash_permissions_unsafe")]
    TrashPermissionsUnsafe,
    /// The trash folder's `.ignore` marker is not empty.
    #[error("trash_ignore_invalid")]
    TrashIgnoreInvalid,
    /// The file in the trash changed after it was moved.
    #[error("trash_file_changed")]
    TrashFileChanged,
    /// The file is not where the thread expected it.
    #[error("trash_file_missing")]
    TrashFileMissing,
    /// The file vanished.
    #[error("file_missing")]
    FileMissing,
    /// The file changed while it was being moved.
    #[error("file_changed_during_move")]
    FileChangedDuringMove,
    /// A lyrics sidecar lives outside the roots the trash covers.
    #[error("unsupported_lyrics_location")]
    UnsupportedLyricsLocation,
    /// An operating-system failure (`OSError`); answered `503`.
    #[error("{0}")]
    Io(String),
    /// A journal failure; answered `500`.
    #[error("{0}")]
    Storage(String),
}

impl TrashError {
    /// The stable code for a refusal, or `None` for the io/storage failures
    /// Python answers separately.
    pub fn code(&self) -> Option<&'static str> {
        let code = match self {
            TrashError::RootUnavailable => "root_unavailable",
            TrashError::NasMarkerMissing => "nas_marker_missing",
            TrashError::NasMarkerChanged => "nas_marker_changed",
            TrashError::InvalidPath => "invalid_path",
            TrashError::UnsafeSymlink => "unsafe_symlink",
            TrashError::NotRegularFile => "not_regular_file",
            TrashError::FileChanged => "file_changed",
            TrashError::AtomicMoveUnsupported => "atomic_move_unsupported",
            TrashError::RestoreCollision => "restore_collision",
            TrashError::UnsupportedConfiguration => "unsupported_configuration",
            TrashError::InvalidRoot => "invalid_root",
            TrashError::UnsupportedCollection => "unsupported_collection",
            TrashError::InvalidSelection => "invalid_selection",
            TrashError::IdentityUncertain => "identity_uncertain",
            TrashError::ConfirmationInvalid => "confirmation_invalid",
            TrashError::ConfirmationExpired => "confirmation_expired",
            TrashError::OperationAlreadyPending => "operation_already_pending",
            TrashError::ItemNotFound => "item_not_found",
            TrashError::OperationInProgress => "operation_in_progress",
            TrashError::OperationNotComplete => "operation_not_complete",
            TrashError::RetentionExpired => "retention_expired",
            TrashError::RetentionNotExpired => "retention_not_expired",
            TrashError::AdminAccessRevoked => "admin_access_revoked",
            TrashError::TrashPermissionsUnsafe => "trash_permissions_unsafe",
            TrashError::TrashIgnoreInvalid => "trash_ignore_invalid",
            TrashError::TrashFileChanged => "trash_file_changed",
            TrashError::TrashFileMissing => "trash_file_missing",
            TrashError::FileMissing => "file_missing",
            TrashError::FileChangedDuringMove => "file_changed_during_move",
            TrashError::UnsupportedLyricsLocation => "unsupported_lyrics_location",
            TrashError::Io(_) | TrashError::Storage(_) => return None,
        };
        Some(code)
    }

    /// Whether this is an operating-system failure (`OSError`).
    pub fn is_io(&self) -> bool {
        matches!(self, TrashError::Io(_))
    }
}

impl From<std::io::Error> for TrashError {
    fn from(err: std::io::Error) -> Self {
        TrashError::Io(err.to_string())
    }
}

impl From<downtify_db::DbError> for TrashError {
    fn from(err: downtify_db::DbError) -> Self {
        TrashError::Storage(err.to_string())
    }
}

/// The result of a trash operation.
pub type TrashResult<T> = std::result::Result<T, TrashError>;

/// The clock the store reads (seconds since the epoch by default).
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

fn system_clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// One filesystem root the trash covers, plus an optional NAS marker.
#[derive(Debug, Clone)]
pub struct TrashRoot {
    /// The root folder.
    pub path: PathBuf,
    /// A file that must exist and hold [`marker_value`](Self::marker_value).
    pub marker: String,
    /// The marker file's expected contents.
    pub marker_value: String,
}

impl TrashRoot {
    /// A root with no NAS marker.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        TrashRoot {
            path: path.into(),
            marker: String::new(),
            marker_value: String::new(),
        }
    }

    /// Confirm the root (and marker) is usable, returning the resolved root.
    pub fn check(&self) -> TrashResult<PathBuf> {
        let root = absolute(&self.path);
        if root.is_symlink() || !root.is_dir() {
            return Err(TrashError::RootUnavailable);
        }
        if !self.marker.is_empty() {
            let marker = root.join(&self.marker);
            if marker.is_symlink() || !marker.is_file() {
                return Err(TrashError::NasMarkerMissing);
            }
            let text = std::fs::read_to_string(&marker)?;
            if text.trim() != self.marker_value {
                return Err(TrashError::NasMarkerChanged);
            }
        }
        // The root itself may not be a link, but a folder above it may be: start
        // from the real path so every later step is anchored to a live inode.
        Ok(resolved(&root))
    }
}

/// One song a preview selects, as the route hands it to the store.
#[derive(Debug, Clone, Default)]
pub struct TrashSelection {
    /// The stored library path.
    pub stored: String,
    /// The root key the file lives under.
    pub root_key: String,
    /// The path relative to that root.
    pub relative: String,
    /// The client sync id, when known.
    pub track_id: String,
    /// The metadata used to derive the identity keys.
    pub metadata: serde_json::Value,
    /// Lyrics sidecars that live outside the audio file's folder.
    pub extra_sidecars: Vec<SidecarRef>,
}

/// A lyrics sidecar that lives outside the audio file's folder.
#[derive(Debug, Clone, Default)]
pub struct SidecarRef {
    /// The root key the sidecar lives under.
    pub root_key: String,
    /// The path relative to that root.
    pub relative: String,
}

/// The fingerprint of a file: how the store knows it hasn't changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// The byte length.
    pub size: i64,
    /// The modified time in nanoseconds since the epoch.
    pub mtime_ns: i64,
    /// The device id.
    pub dev: u64,
    /// The inode.
    pub ino: u64,
    /// The hex SHA-256 of the contents.
    pub sha256: String,
}

/// One planned file move of an operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestFile {
    /// The path relative to the root.
    source: String,
    /// The path (relative to the root) under the trash folder.
    target: String,
    /// The root key this file lives under.
    root_key: String,
    /// The fingerprint at prepare time.
    fingerprint: Fingerprint,
    /// Set once a purge has begun, so a resumed purge tolerates a missing file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    purge_intent: Option<bool>,
}

/// One trashed item as the API shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrashItem {
    /// The journal item id.
    pub id: String,
    /// The stored library path.
    pub file: String,
    /// The client sync id, when known.
    pub track_id: String,
    /// The metadata stored at preview time.
    pub metadata: serde_json::Value,
    /// The current state.
    pub state: String,
    /// The total byte size of the files.
    pub size: i64,
    /// When the item expires, when known.
    pub expires_at: Option<f64>,
    /// The last error, when any.
    pub error: String,
}

/// The answer of a preview: a batch to confirm.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    /// The confirmation token.
    pub confirmation: String,
    /// When the confirmation expires.
    pub expires_at: f64,
    /// The planned items.
    pub items: Vec<TrashItem>,
}

/// The answer of a listing.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrashListing {
    /// The page of items.
    pub items: Vec<TrashItem>,
    /// The total number of matching items.
    pub total: usize,
    /// The total byte size of every matching item.
    pub size: i64,
}

/// One operation a worker pass took on.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcessOutcome {
    /// The journal item id.
    pub id: String,
    /// Whether it completed.
    pub ok: bool,
    /// The failure code, when it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The cached hidden paths, keyed on the journal's revision.
struct Hidden {
    revision: i64,
    files: HashSet<String>,
    resolved: HashSet<String>,
    checked: f64,
}

/// The trash journal, in `downtify_library.db`.
#[derive(Clone)]
pub struct LibraryTrash {
    db: Db,
    roots: Arc<HashMap<String, TrashRoot>>,
    clock: Clock,
    worker: WorkerMode,
    hidden: Arc<Mutex<Option<Hidden>>>,
}

impl LibraryTrash {
    /// Build the store over the persistence handle and the covered roots.
    pub fn new(db: Db, roots: HashMap<String, TrashRoot>, worker: WorkerMode) -> Self {
        LibraryTrash {
            db,
            roots: Arc::new(roots),
            clock: Arc::new(system_clock),
            worker,
            hidden: Arc::new(Mutex::new(None)),
        }
    }

    /// Use an explicit clock (tests).
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The worker mode.
    pub fn worker(&self) -> WorkerMode {
        self.worker
    }

    /// The covered roots by key.
    pub fn roots(&self) -> &HashMap<String, TrashRoot> {
        &self.roots
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn is_postgres(&self) -> bool {
        self.db.backend() == Backend::Postgres
    }

    /// Create the schema on the file backend (PostgreSQL gets it from the
    /// migrations) and seed the revision row on both.
    pub async fn ensure_schema(&self) -> TrashResult<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_DDL).await?;
        }
        conn.execute(
            "INSERT INTO library_trash_meta (key,value) VALUES ('revision',0) \
             ON CONFLICT (key) DO NOTHING",
            &[],
        )
        .await?;
        if conn.backend() == Backend::Sqlite {
            self.migrate_sqlite(&conn).await?;
        }
        Ok(())
    }

    /// Bring a development SQLite journal up to the current shape.
    async fn migrate_sqlite(&self, conn: &downtify_db::Conn) -> TrashResult<()> {
        let blocks = conn
            .fetch_all("PRAGMA table_info(library_trash_blocks)", &[])
            .await?;
        let has_item_id = blocks.iter().any(|row| {
            row.text("name").map(|n| n == "item_id").unwrap_or(false)
                && row.i64("notnull").map(|n| n != 0).unwrap_or(false)
        });
        if !has_item_id {
            conn.execute_script(
                "CREATE TABLE library_trash_blocks_v2 (identity TEXT NOT NULL, \
                 item_id TEXT NOT NULL, PRIMARY KEY(identity,item_id));\
                 INSERT OR IGNORE INTO library_trash_blocks_v2 \
                 SELECT identity,item_id FROM library_trash_blocks;\
                 DROP TABLE library_trash_blocks;\
                 ALTER TABLE library_trash_blocks_v2 RENAME TO library_trash_blocks;",
            )
            .await?;
        }
        let columns: HashSet<String> = conn
            .fetch_all("PRAGMA table_info(library_trash)", &[])
            .await?
            .iter()
            .filter_map(|row| row.text("name").ok())
            .collect();
        if !columns.contains("blocked") {
            conn.execute(
                "ALTER TABLE library_trash ADD COLUMN blocked INTEGER NOT NULL DEFAULT 1",
                &[],
            )
            .await?;
        }
        if !columns.contains("requested_by") {
            conn.execute(
                "ALTER TABLE library_trash ADD COLUMN requested_by INTEGER NOT NULL DEFAULT 0",
                &[],
            )
            .await?;
        }
        Ok(())
    }

    /// The resolved root for a key.
    fn root(&self, key: &str) -> TrashResult<PathBuf> {
        let root = self
            .roots
            .get(key)
            .ok_or(TrashError::UnsupportedCollection)?;
        root.check()
    }

    /// Plan a batch of files for deletion (no files are touched).
    pub async fn preview(&self, user_id: i64, tracks: &[TrashSelection]) -> TrashResult<Preview> {
        if user_id <= 0 || tracks.is_empty() || tracks.len() > 200 {
            return Err(TrashError::InvalidSelection);
        }
        let batch = random_token(32);
        let mut rows: Vec<NewRow> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for track in tracks {
            let stored = track.stored.clone();
            if !seen.insert(stored.clone()) {
                continue;
            }
            let root = self.root(&track.root_key)?;
            let relative = relative_path(&track.relative, false)?;
            let audio = safe_path(&root, &relative, false)?;
            let item_id = hex(&random_bytes(16));
            if identity_keys(&track.metadata).is_empty() {
                return Err(TrashError::IdentityUncertain);
            }
            let mut manifest: Vec<ManifestFile> = Vec::new();
            let mut sources: Vec<(String, PathBuf, PathBuf)> =
                vec![(track.root_key.clone(), root.clone(), audio.clone())];
            let shared_sidecar = has_shared_sidecar(&audio);
            for suffix in [".lrc", ".txt", ".srt"] {
                let sidecar = audio.with_extension(&suffix[1..]);
                if sidecar.exists() || sidecar.is_symlink() {
                    if shared_sidecar {
                        continue;
                    }
                    sources.push((track.root_key.clone(), root.clone(), sidecar));
                }
            }
            if !shared_sidecar {
                for sidecar in &track.extra_sidecars {
                    let side_root = self.root(&sidecar.root_key)?;
                    let side_rel = relative_path(&sidecar.relative, false)?;
                    let source = safe_path(&side_root, &side_rel, false)?;
                    if ext_lower(&source) != ".lrc" {
                        return Err(TrashError::InvalidPath);
                    }
                    if source.exists() && !sources.iter().any(|(_, _, s)| s == &source) {
                        sources.push((sidecar.root_key.clone(), side_root, source));
                    }
                }
            }
            for (index, (source_key, source_root, source)) in sources.iter().enumerate() {
                let rel = rel_to(source, source_root)?;
                safe_path(source_root, &rel, false)?;
                manifest.push(ManifestFile {
                    source: rel,
                    target: format!("{TRASH_DIR}/{item_id}/{index}{}", ext_lower(source)),
                    root_key: source_key.clone(),
                    fingerprint: fingerprint(source)?,
                    purge_intent: None,
                });
            }
            rows.push(NewRow {
                id: item_id,
                batch: batch.clone(),
                user_id,
                root_key: track.root_key.clone(),
                relative,
                stored,
                track_id: track.track_id.clone(),
                row_json: serde_json::to_string(&track.metadata)
                    .unwrap_or_else(|_| "{}".to_string()),
                manifest: serde_json::to_string(&manifest).map_err(storage)?,
                state: "preview".to_string(),
                created: self.now(),
            });
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        for row in &rows {
            conn.execute(
                "INSERT INTO library_trash \
                 (id,batch,user_id,root_key,relative,stored,track_id,row_json,manifest,state,created) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                &[
                    SqlValue::text(&row.id),
                    SqlValue::text(&row.batch),
                    SqlValue::from(row.user_id),
                    SqlValue::text(&row.root_key),
                    SqlValue::text(&row.relative),
                    SqlValue::text(&row.stored),
                    SqlValue::text(&row.track_id),
                    SqlValue::text(&row.row_json),
                    SqlValue::text(&row.manifest),
                    SqlValue::text(&row.state),
                    SqlValue::float(row.created),
                ],
            )
            .await?;
        }
        let items = rows
            .iter()
            .map(|row| row.public())
            .collect::<TrashResult<_>>()?;
        Ok(Preview {
            confirmation: batch,
            expires_at: self.now() + PREVIEW_SECONDS,
            items,
        })
    }

    /// Confirm a batch, reserving every original path.
    pub async fn confirm(&self, user_id: i64, batch: &str) -> TrashResult<Vec<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = self.rows_for_batch(&conn, batch, user_id, true).await?;
        if rows.is_empty() {
            return Err(TrashError::ConfirmationInvalid);
        }
        if rows.iter().all(|row| row.state != "preview") {
            return Ok(rows.iter().map(|row| row.id.clone()).collect());
        }
        if rows
            .iter()
            .any(|row| row.state != "preview" || self.now() - row.created > PREVIEW_SECONDS)
        {
            return Err(TrashError::ConfirmationExpired);
        }
        for row in &rows {
            let pending = conn
                .fetch_optional(
                    "SELECT 1 FROM library_trash WHERE stored=? AND state NOT IN \
                     ('preview','restored','purged')",
                    &[SqlValue::text(&row.stored)],
                )
                .await?;
            if pending.is_some() {
                return Err(TrashError::OperationAlreadyPending);
            }
            for file in parse_manifest(&row.manifest)? {
                let key = manifest_key(&file, &row.root_key);
                let root = self.root(&key)?;
                if !matches_path(
                    &safe_path(&root, &file.source, false)?,
                    &file.fingerprint,
                    true,
                )? {
                    return Err(TrashError::FileChanged);
                }
            }
        }
        conn.execute(
            "UPDATE library_trash SET state='pending' WHERE batch=?",
            &[SqlValue::text(batch)],
        )
        .await?;
        conn.execute(
            "UPDATE library_trash_meta SET value=value+1 WHERE key='revision'",
            &[],
        )
        .await?;
        for row in &rows {
            let metadata: serde_json::Value =
                serde_json::from_str(&row.row_json).unwrap_or(serde_json::Value::Null);
            for key in identity_keys(&metadata) {
                conn.execute(
                    "INSERT INTO library_trash_blocks(identity,item_id) VALUES (?,?) \
                     ON CONFLICT (identity,item_id) DO NOTHING",
                    &[SqlValue::text(key), SqlValue::text(&row.id)],
                )
                .await?;
            }
        }
        *self.hidden.lock().await = None;
        Ok(rows.iter().map(|row| row.id.clone()).collect())
    }

    /// The stored paths a confirmation covers.
    pub async fn confirmation_files(&self, user_id: i64, batch: &str) -> TrashResult<Vec<String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT stored FROM library_trash WHERE batch=? AND user_id=?",
                &[SqlValue::text(batch), SqlValue::from(user_id)],
            )
            .await?;
        rows.iter().map(|row| Ok(row.text("stored")?)).collect()
    }

    async fn rows_for_batch(
        &self,
        conn: &downtify_db::Conn,
        batch: &str,
        user_id: i64,
        lock: bool,
    ) -> TrashResult<Vec<TrashRow>> {
        let lock = if lock && self.is_postgres() {
            " FOR UPDATE"
        } else {
            ""
        };
        let sql = format!("SELECT * FROM library_trash WHERE batch=? AND user_id=?{lock}");
        let rows = conn
            .fetch_all(&sql, &[SqlValue::text(batch), SqlValue::from(user_id)])
            .await?;
        rows.iter().map(TrashRow::from_row).collect()
    }

    /// The trash listing, newest first, optionally filtered by `search`.
    pub async fn list(
        &self,
        offset: usize,
        limit: usize,
        search: &str,
    ) -> TrashResult<TrashListing> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT * FROM library_trash WHERE state NOT IN \
                 ('preview','restored','purged') ORDER BY created DESC",
                &[],
            )
            .await?;
        let needle = search.to_lowercase();
        let mut matching: Vec<TrashRow> = Vec::new();
        for row in &rows {
            let row = TrashRow::from_row(row)?;
            if needle.is_empty()
                || format!("{}{}", row.stored, row.row_json)
                    .to_lowercase()
                    .contains(&needle)
            {
                matching.push(row);
            }
        }
        let page_end = offset + limit.min(100);
        let page = matching
            .iter()
            .skip(offset)
            .take(page_end.saturating_sub(offset))
            .map(TrashRow::public)
            .collect::<TrashResult<Vec<_>>>()?;
        let mut size = 0i64;
        for row in &matching {
            size += row.public()?.size;
        }
        Ok(TrashListing {
            items: page,
            total: matching.len(),
            size,
        })
    }

    /// Ask for a set of items to be restored.
    pub async fn request_restore(&self, ids: &[String], user_id: i64) -> TrashResult<()> {
        if ids.is_empty() || ids.len() > 200 {
            return Err(TrashError::InvalidSelection);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let unique: Vec<String> = {
            let mut seen = HashSet::new();
            ids.iter()
                .filter(|id| seen.insert((*id).clone()))
                .cloned()
                .collect()
        };
        for item in &unique {
            let row = self.row_by_id(&conn, item).await?;
            let row = match row {
                Some(row) if row.state != "preview" => row,
                _ => return Err(TrashError::ItemNotFound),
            };
            if row.state == "restored" {
                continue;
            }
            if row.state == "moving" || row.state == "restoring" {
                return Err(TrashError::OperationInProgress);
            }
            if row.state == "purging"
                || row.state == "purged"
                || row.expires.is_some_and(|expires| self.now() >= expires)
            {
                return Err(TrashError::RetentionExpired);
            }
            conn.execute(
                "UPDATE library_trash SET state='restore_pending', \
                 action='restore', requested_by=?, error='' WHERE id=?",
                &[
                    SqlValue::from(if user_id != 0 { user_id } else { row.user_id }),
                    SqlValue::text(item),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// The paths kept out of every listing, as stored and as resolved on disk.
    pub async fn hidden(&self) -> TrashResult<(HashSet<String>, HashSet<String>)> {
        let now = self.now();
        {
            let guard = self.hidden.lock().await;
            if let Some(cached) = guard.as_ref()
                && now - cached.checked < HIDDEN_RECHECK_SECONDS
            {
                return Ok((cached.files.clone(), cached.resolved.clone()));
            }
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let revision = self.revision_with(&conn).await?;
        {
            let mut guard = self.hidden.lock().await;
            if let Some(cached) = guard.as_mut()
                && cached.revision == revision
            {
                cached.checked = now;
                return Ok((cached.files.clone(), cached.resolved.clone()));
            }
        }
        let rows = conn
            .fetch_all(
                "SELECT stored,root_key,relative FROM library_trash WHERE \
                 state NOT IN ('preview','restored') AND blocked=1",
                &[],
            )
            .await?;
        let mut bases: HashMap<String, PathBuf> = HashMap::new();
        for (key, root) in self.roots.iter() {
            let Ok(path) = std::fs::canonicalize(absolute(&root.path)) else {
                continue;
            };
            bases.insert(key.clone(), path);
        }
        let mut files: HashSet<String> = HashSet::new();
        let mut resolved: HashSet<String> = HashSet::new();
        for row in &rows {
            let stored = row.text("stored")?;
            let root_key = row.text("root_key")?;
            files.insert(stored);
            if let Some(base) = bases.get(&root_key) {
                let relative = row.text("relative")?;
                resolved.insert(base.join(relative).to_string_lossy().to_string());
            }
        }
        let mut guard = self.hidden.lock().await;
        *guard = Some(Hidden {
            revision,
            files: files.clone(),
            resolved: resolved.clone(),
            checked: now,
        });
        Ok((files, resolved))
    }

    /// The stored paths kept out of every listing.
    pub async fn hidden_paths(&self) -> TrashResult<HashSet<String>> {
        Ok(self.hidden().await?.0)
    }

    /// The resolved paths kept out of every listing.
    pub async fn hidden_resolved(&self) -> TrashResult<HashSet<String>> {
        Ok(self.hidden().await?.1)
    }

    /// The journal's revision.
    pub async fn revision(&self) -> TrashResult<i64> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        self.revision_with(&conn).await
    }

    async fn revision_with(&self, conn: &downtify_db::Conn) -> TrashResult<i64> {
        let row = conn
            .fetch_optional(
                "SELECT value FROM library_trash_meta WHERE key='revision'",
                &[],
            )
            .await?;
        match row {
            Some(row) => Ok(row.i64("value")?),
            None => Ok(0),
        }
    }

    /// Run one bounded worker pass.
    pub async fn process(
        &self,
        limit: usize,
        authorized: &(dyn Fn(i64) -> bool + Send + Sync),
        skip_ids: &HashSet<String>,
    ) -> TrashResult<Vec<ProcessOutcome>> {
        if self.is_postgres() {
            return self.process_inner(limit, authorized, skip_ids).await;
        }
        let lock_path = StoreGroup::Library
            .sqlite_path(self.db.data_dir())
            .with_extension("trash-worker.lock");
        let Some(_guard) = WorkerLock::acquire(&lock_path)? else {
            return Ok(Vec::new());
        };
        self.process_inner(limit, authorized, skip_ids).await
    }

    async fn process_inner(
        &self,
        limit: usize,
        authorized: &(dyn Fn(i64) -> bool + Send + Sync),
        skip_ids: &HashSet<String>,
    ) -> TrashResult<Vec<ProcessOutcome>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let claim = if self.is_postgres() {
            " FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let sql = format!("SELECT * {WORK} ORDER BY created LIMIT ?{claim}");
        let rows = conn
            .fetch_all(
                &sql,
                &[
                    SqlValue::float(self.now()),
                    SqlValue::from((limit + skip_ids.len()) as i64),
                ],
            )
            .await?;
        let mut result: Vec<ProcessOutcome> = Vec::new();
        for row in &rows {
            let row = TrashRow::from_row(row)?;
            if skip_ids.contains(&row.id) {
                continue;
            }
            if result.len() >= limit {
                break;
            }
            match self.process_item(&row, authorized).await {
                Ok(true) => result.push(ProcessOutcome {
                    id: row.id.clone(),
                    ok: true,
                    error: None,
                }),
                Ok(false) => {}
                Err(TrashError::Storage(message)) => {
                    return Err(TrashError::Storage(message));
                }
                Err(err) => {
                    let error = err.code().unwrap_or("filesystem_unavailable").to_string();
                    self.update(
                        &row.id,
                        &[
                            ("state", SqlValue::text("error")),
                            ("error", SqlValue::text(&error)),
                        ],
                        false,
                    )
                    .await?;
                    result.push(ProcessOutcome {
                        id: row.id.clone(),
                        ok: false,
                        error: Some(error),
                    });
                }
            }
        }
        Ok(result)
    }

    async fn process_item(
        &self,
        row: &TrashRow,
        authorized: &(dyn Fn(i64) -> bool + Send + Sync),
    ) -> TrashResult<bool> {
        let mut action = row.action.clone();
        if row.state == "trashed" || row.state == "purging" {
            if row.expires.is_none() || self.now() < row.expires.unwrap_or(0.0) {
                return Err(TrashError::RetentionNotExpired);
            }
            action = "purge".to_string();
        }
        let next_state = match action.as_str() {
            "move" => "moving",
            "restore" => "restoring",
            _ => "purging",
        };
        let conn = self.db.conn(StoreGroup::Library).await?;
        let claimed = conn
            .execute(
                "UPDATE library_trash SET state=?,action=? WHERE id=? AND state=? AND action=?",
                &[
                    SqlValue::text(next_state),
                    SqlValue::text(&action),
                    SqlValue::text(&row.id),
                    SqlValue::text(&row.state),
                    SqlValue::text(&row.action),
                ],
            )
            .await?;
        if claimed == 0 {
            return Ok(false);
        }
        if (action == "move" || action == "restore")
            && !authorized(if row.requested_by != 0 {
                row.requested_by
            } else {
                row.user_id
            })
        {
            return Err(TrashError::AdminAccessRevoked);
        }
        let mut files = parse_manifest(&row.manifest)?;
        let mut roots: HashMap<String, PathBuf> = HashMap::new();
        for file in &files {
            let key = manifest_key(file, &row.root_key);
            if !roots.contains_key(&key) {
                roots.insert(key.clone(), self.root(&key)?);
            }
        }
        if action == "move" {
            let unique: HashSet<&PathBuf> = roots.values().collect();
            for root in unique {
                let trash = safe_path(root, TRASH_DIR, true)?;
                mkdir_beneath(root, TRASH_DIR)?;
                if !cfg!(windows) && mode_bits(&trash)? & 0o077 != 0 {
                    return Err(TrashError::TrashPermissionsUnsafe);
                }
                let ignore = trash.join(".ignore");
                if ignore.is_symlink() {
                    return Err(TrashError::UnsafeSymlink);
                }
                if !ignore.exists() {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&ignore)?;
                    fsync_dir(&trash)?;
                }
                if std::fs::metadata(&ignore)?.len() != 0 {
                    return Err(TrashError::TrashIgnoreInvalid);
                }
                let item_dir = format!("{TRASH_DIR}/{}", row.id);
                safe_path(root, &item_dir, true)?;
                mkdir_beneath(root, &item_dir)?;
            }
        }
        // Validate the whole operation before the first move/unlink.
        for file in &files {
            let key = manifest_key(file, &row.root_key);
            let root = roots.get(&key).ok_or(TrashError::UnsupportedCollection)?;
            let source = safe_path(root, &file.source, false)?;
            let target = safe_path(root, &file.target, true)?;
            let (current, other) = if action == "move" {
                (&source, &target)
            } else {
                (&target, &source)
            };
            if action == "purge" {
                if target.exists() {
                    if !matches_path(&target, &file.fingerprint, false)? {
                        return Err(TrashError::TrashFileChanged);
                    }
                } else if file.purge_intent != Some(true) {
                    return Err(TrashError::TrashFileMissing);
                }
            } else if current.exists() {
                if other.exists() {
                    return Err(TrashError::RestoreCollision);
                }
                if !matches_path(current, &file.fingerprint, action == "move")? {
                    return Err(TrashError::FileChanged);
                }
            } else if action == "restore" && other.exists() {
                // Never moved: the file is still where it was. Restoring only
                // shows it again.
                continue;
            } else if !other.exists() || !matches_path(other, &file.fingerprint, false)? {
                return Err(TrashError::FileMissing);
            }
        }
        for index in 0..files.len() {
            let key = manifest_key(&files[index], &row.root_key);
            let root = roots.get(&key).ok_or(TrashError::UnsupportedCollection)?;
            let source = safe_path(root, &files[index].source, false)?;
            let target = safe_path(root, &files[index].target, true)?;
            if action == "purge" {
                if target.exists() {
                    if !matches_path(&target, &files[index].fingerprint, false)? {
                        return Err(TrashError::TrashFileChanged);
                    }
                    files[index].purge_intent = Some(true);
                    let manifest = serde_json::to_string(&files).map_err(storage)?;
                    self.update(&row.id, &[("manifest", SqlValue::text(manifest))], false)
                        .await?;
                    unlink_verified(&target, &files[index].fingerprint)?;
                }
            } else if action == "move" && source.exists() {
                if !matches_path(&source, &files[index].fingerprint, true)? {
                    return Err(TrashError::FileChanged);
                }
                rename_no_replace(&source, &target)?;
                if !matches_path(&target, &files[index].fingerprint, false)? {
                    return Err(TrashError::FileChangedDuringMove);
                }
            } else if action == "restore" && target.exists() {
                let parent = rel_to(source.parent().unwrap_or(root), root)?;
                if parent != "." {
                    mkdir_beneath(root, &parent)?;
                }
                safe_path(root, &files[index].source, false)?;
                if !matches_path(&target, &files[index].fingerprint, false)? {
                    return Err(TrashError::TrashFileChanged);
                }
                rename_no_replace(&target, &source)?;
            }
        }
        match action.as_str() {
            "move" => {
                let moved = self.now();
                self.update(
                    &row.id,
                    &[
                        ("state", SqlValue::text("trashed")),
                        ("moved", SqlValue::float(moved)),
                        ("expires", SqlValue::float(moved + RETENTION_SECONDS)),
                        ("error", SqlValue::text("")),
                    ],
                    false,
                )
                .await?;
            }
            "restore" => {
                self.update(
                    &row.id,
                    &[
                        ("state", SqlValue::text("restored")),
                        ("blocked", SqlValue::int(0)),
                        ("error", SqlValue::text("")),
                    ],
                    true,
                )
                .await?;
            }
            _ => {
                self.update(
                    &row.id,
                    &[
                        ("state", SqlValue::text("purged")),
                        ("error", SqlValue::text("")),
                    ],
                    false,
                )
                .await?;
            }
        }
        Ok(true)
    }

    async fn update(
        &self,
        item: &str,
        sets: &[(&str, SqlValue)],
        bump_revision: bool,
    ) -> TrashResult<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let assignments = sets
            .iter()
            .map(|(key, _)| format!("{key}=?"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("UPDATE library_trash SET {assignments} WHERE id=?");
        let mut args: Vec<SqlValue> = sets.iter().map(|(_, value)| value.clone()).collect();
        args.push(SqlValue::text(item));
        conn.execute(&sql, &args).await?;
        if bump_revision {
            conn.execute(
                "UPDATE library_trash_meta SET value=value+1 WHERE key='revision'",
                &[],
            )
            .await?;
        }
        *self.hidden.lock().await = None;
        Ok(())
    }

    /// Whether any identity of `song` is currently held back from downloads.
    pub async fn blocked(&self, song: &serde_json::Value) -> TrashResult<bool> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        for key in identity_keys(song) {
            let row = conn
                .fetch_optional(
                    "SELECT 1 FROM library_trash_blocks b JOIN library_trash t \
                     ON t.id=b.item_id WHERE b.identity=? AND t.blocked=1 AND \
                     t.state NOT IN ('preview','restored')",
                    &[SqlValue::text(key)],
                )
                .await?;
            if row.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Allow new downloads of the identified songs again.
    pub async fn allow_download(&self, ids: &[String]) -> TrashResult<()> {
        if ids.is_empty() || ids.len() > 200 {
            return Err(TrashError::InvalidSelection);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        for item in ids {
            let row = conn
                .fetch_optional(
                    "SELECT state FROM library_trash WHERE id=?",
                    &[SqlValue::text(item)],
                )
                .await?;
            let state = row.map(|row| row.text("state")).transpose()?;
            let ok = matches!(
                state.as_deref(),
                Some("trashed") | Some("purged") | Some("restored")
            );
            if !ok {
                return Err(TrashError::OperationNotComplete);
            }
            conn.execute(
                "UPDATE library_trash SET blocked=0 WHERE id=?",
                &[SqlValue::text(item)],
            )
            .await?;
        }
        conn.execute(
            "UPDATE library_trash_meta SET value=value+1 WHERE key='revision'",
            &[],
        )
        .await?;
        *self.hidden.lock().await = None;
        Ok(())
    }

    /// Re-queue failed operations.
    pub async fn retry(&self, ids: &[String], user_id: i64) -> TrashResult<()> {
        if ids.is_empty() || ids.len() > 200 {
            return Err(TrashError::InvalidSelection);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        for item in ids {
            let row = self.row_by_id(&conn, item).await?;
            let Some(row) = row else {
                return Err(TrashError::OperationNotComplete);
            };
            if row.state != "error" {
                return Err(TrashError::OperationNotComplete);
            }
            let state = match row.action.as_str() {
                "move" => "pending",
                "restore" => "restore_pending",
                _ => "purging",
            };
            conn.execute(
                "UPDATE library_trash SET state=?,requested_by=?,error='' WHERE id=?",
                &[
                    SqlValue::text(state),
                    SqlValue::from(user_id),
                    SqlValue::text(item),
                ],
            )
            .await?;
        }
        Ok(())
    }

    /// Whether a worker pass would do anything.
    pub async fn has_work(&self) -> TrashResult<bool> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let row = conn
            .fetch_optional(
                &format!("SELECT 1 {WORK} LIMIT 1"),
                &[SqlValue::float(self.now())],
            )
            .await?;
        Ok(row.is_some())
    }

    /// `{operation id: library path}` of the work waiting, so the embedded
    /// worker can hold back a song that is playing.
    pub async fn work_files(&self) -> TrashResult<HashMap<String, String>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                &format!("SELECT id,stored {WORK}"),
                &[SqlValue::float(self.now())],
            )
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(row.text("id")?, row.text("stored")?);
        }
        Ok(out)
    }

    /// The purged items whose identity is still held back from downloads.
    pub async fn exclusions(&self) -> TrashResult<Vec<TrashItem>> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT * FROM library_trash WHERE blocked=1 AND state='purged' \
                 ORDER BY created DESC",
                &[],
            )
            .await?;
        rows.iter()
            .map(TrashRow::from_row)
            .map(|row| row?.public())
            .collect()
    }

    async fn row_by_id(&self, conn: &downtify_db::Conn, id: &str) -> TrashResult<Option<TrashRow>> {
        let lock = if self.is_postgres() {
            " FOR UPDATE"
        } else {
            ""
        };
        let sql = format!("SELECT * FROM library_trash WHERE id=?{lock}");
        let row = conn.fetch_optional(&sql, &[SqlValue::text(id)]).await?;
        row.as_ref().map(TrashRow::from_row).transpose()
    }
}

/// The columns `preview` writes, before the row is read back.
struct NewRow {
    id: String,
    batch: String,
    user_id: i64,
    root_key: String,
    relative: String,
    stored: String,
    track_id: String,
    row_json: String,
    manifest: String,
    state: String,
    created: f64,
}

impl NewRow {
    fn public(&self) -> TrashResult<TrashItem> {
        public_item(
            &self.id,
            &self.stored,
            &self.track_id,
            &self.row_json,
            &self.state,
            &self.manifest,
            None,
            "",
        )
    }
}

/// One journal row.
struct TrashRow {
    id: String,
    user_id: i64,
    root_key: String,
    stored: String,
    track_id: String,
    row_json: String,
    manifest: String,
    state: String,
    action: String,
    created: f64,
    expires: Option<f64>,
    error: String,
    requested_by: i64,
}

impl TrashRow {
    fn from_row(row: &downtify_db::AnyRow) -> TrashResult<TrashRow> {
        Ok(TrashRow {
            id: row.text("id")?,
            user_id: row.i64("user_id")?,
            root_key: row.text("root_key")?,
            stored: row.text("stored")?,
            track_id: row.opt_text("track_id")?.unwrap_or_default(),
            row_json: row.text("row_json")?,
            manifest: row.text("manifest")?,
            state: row.text("state")?,
            action: row
                .opt_text("action")?
                .unwrap_or_else(|| "move".to_string()),
            created: row.f64("created")?,
            expires: row.opt_f64("expires")?,
            error: row.opt_text("error")?.unwrap_or_default(),
            requested_by: row.opt_i64("requested_by")?.unwrap_or(0),
        })
    }

    fn public(&self) -> TrashResult<TrashItem> {
        public_item(
            &self.id,
            &self.stored,
            &self.track_id,
            &self.row_json,
            &self.state,
            &self.manifest,
            self.expires,
            &self.error,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn public_item(
    id: &str,
    stored: &str,
    track_id: &str,
    row_json: &str,
    state: &str,
    manifest: &str,
    expires: Option<f64>,
    error: &str,
) -> TrashResult<TrashItem> {
    let manifest = parse_manifest(manifest)?;
    let size = manifest.iter().map(|file| file.fingerprint.size).sum();
    let metadata = serde_json::from_str(row_json).unwrap_or(serde_json::Value::Null);
    Ok(TrashItem {
        id: id.to_string(),
        file: stored.to_string(),
        track_id: track_id.to_string(),
        metadata,
        state: state.to_string(),
        size,
        expires_at: expires,
        error: error.to_string(),
    })
}

fn parse_manifest(json: &str) -> TrashResult<Vec<ManifestFile>> {
    serde_json::from_str(json).map_err(storage)
}

fn storage(err: serde_json::Error) -> TrashError {
    TrashError::Storage(err.to_string())
}

fn manifest_key(file: &ManifestFile, row_key: &str) -> String {
    if file.root_key.is_empty() {
        row_key.to_string()
    } else {
        file.root_key.clone()
    }
}

/// The provider ids and release identity of a song.
pub fn identity_keys(song: &serde_json::Value) -> HashSet<String> {
    let mut keys: HashSet<String> = HashSet::new();
    for field in ["spotify_id", "deezer_id", "youtube_id", "isrc"] {
        let value = song.get(field);
        if let Some(text) = value.and_then(value_str_opt) {
            let text = text.trim();
            if !text.is_empty() {
                if field == "isrc" {
                    keys.insert(format!("{field}:{}", text.to_uppercase()));
                } else {
                    keys.insert(format!("{field}:{text}"));
                }
            }
        }
    }
    let song_id = python_str(song.get("song_id"));
    let source = song.get("source").and_then(value_str_opt);
    let source = source.as_deref();
    if is_spotify_id(&song_id) && !matches!(source, Some("deezer") | Some("youtube")) {
        keys.insert(format!("spotify_id:{song_id}"));
    }
    if source == Some("youtube") && !song_id.is_empty() {
        keys.insert(format!("youtube_id:{song_id}"));
    }
    let title = normal(&python_str_opt(
        song.get("title").or_else(|| song.get("name")),
    ));
    let album = normal(&python_str_opt(
        song.get("album").or_else(|| song.get("album_name")),
    ));
    let mut artists: Vec<String> = match song.get("artists") {
        Some(serde_json::Value::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|item| normal(&python_str_opt(Some(item))))
            .filter(|name| !name.is_empty())
            .collect(),
        _ => python_str_opt(song.get("artist"))
            .split(';')
            .map(normal)
            .filter(|name| !name.is_empty())
            .collect(),
    };
    artists.sort();
    let artist = if artists.is_empty() {
        String::new()
    } else {
        py_json_list(&artists)
    };
    if !title.is_empty() && !artist.is_empty() && !album.is_empty() {
        let payload = py_json_list(&[title, artist, album]);
        let digest = Sha256::digest(payload.as_bytes());
        keys.insert(format!("release:{}", hex(&digest)));
    }
    keys
}

/// `str(value)` for a JSON value, the way Python prints it.
fn python_str(value: Option<&serde_json::Value>) -> String {
    match value {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::Bool(true)) => "True".to_string(),
        Some(serde_json::Value::Bool(false)) => "False".to_string(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// `str(value or '')` — the Python truthiness rule for the identity inputs.
fn python_str_opt(value: Option<&serde_json::Value>) -> String {
    match value {
        None => String::new(),
        Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::Bool(false)) => String::new(),
        Some(serde_json::Value::Number(number)) if number.as_f64() == Some(0.0) => String::new(),
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(items)) if items.is_empty() => String::new(),
        Some(serde_json::Value::Object(map)) if map.is_empty() => String::new(),
        Some(other) => python_str(Some(other)),
    }
}

/// `str(value)` for a present value (`None` when it is JSON null/absent).
fn value_str_opt(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn is_spotify_id(text: &str) -> bool {
    text.len() == 22 && text.chars().all(|c| c.is_ascii_alphanumeric())
}

/// `' '.join(NFKC(value).casefold().split())`.
fn normal(value: &str) -> String {
    value
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `json.dumps(list_of_strings)` with Python's default separators and ASCII
/// escaping, so the release hash matches.
fn py_json_list(items: &[String]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&py_json_string(item));
    }
    out.push(']');
    out
}

fn py_json_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) < 0x80 => out.push(c),
            c => {
                let cp = c as u32;
                if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    let value = cp - 0x10000;
                    let high = 0xD800 + (value >> 10);
                    let low = 0xDC00 + (value & 0x3FF);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// Whether a folder holds another audio file that shares this file's stem (a
/// shared sidecar must stay put).
fn has_shared_sidecar(audio: &Path) -> bool {
    let Some(parent) = audio.parent() else {
        return false;
    };
    let stem = audio.file_stem();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == audio {
            continue;
        }
        if AUDIO_EXTENSIONS.contains(&ext_lower(&path).as_str()) && path.file_stem() == stem {
            return true;
        }
    }
    false
}

/// The audio extensions whose presence marks a shared folder.
const AUDIO_EXTENSIONS: [&str; 7] = [".mp3", ".flac", ".m4a", ".ogg", ".opus", ".wav", ".aac"];

/// The lower-cased extension of a path (with the dot), or `""`.
fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default()
}

/// `to` relative to `from` (posix), both already under a common root.
fn rel_to(path: &Path, base: &Path) -> TrashResult<String> {
    let rel = path
        .strip_prefix(base)
        .map_err(|_| TrashError::InvalidPath)?;
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        Ok(".".to_string())
    } else {
        Ok(text)
    }
}

// ── Path safety ─────────────────────────────────────────────────────────

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical(path))
}

fn lexical(path: &Path) -> PathBuf {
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

/// A confined, relative library path, or a refusal.
fn relative_path(value: &str, internal: bool) -> TrashResult<String> {
    if value.is_empty() || value.contains('\\') || value.contains('\0') {
        return Err(TrashError::InvalidPath);
    }
    if value.starts_with('/') {
        return Err(TrashError::InvalidPath);
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in value.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return Err(TrashError::InvalidPath);
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(TrashError::InvalidPath);
    }
    if !internal && parts.contains(&TRASH_DIR) {
        return Err(TrashError::InvalidPath);
    }
    Ok(parts.join("/"))
}

/// The path `relative` under `root`, refusing symlinked components.
fn safe_path(root: &Path, relative: &str, internal: bool) -> TrashResult<PathBuf> {
    let relative = relative_path(relative, internal)?;
    let mut full = root.to_path_buf();
    for component in relative.split('/') {
        full.push(component);
        if full.is_symlink() {
            return Err(TrashError::UnsafeSymlink);
        }
    }
    if !resolved(&full).starts_with(resolved(root)) {
        return Err(TrashError::InvalidPath);
    }
    Ok(full)
}

/// The permission bits of a path.
fn mode_bits(path: &Path) -> TrashResult<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(std::fs::symlink_metadata(path)?.permissions().mode())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(0)
    }
}

// ── Filesystem primitives ───────────────────────────────────────────────

/// The fingerprint of a file, refusing a non-regular file or a moving target.
pub fn fingerprint(path: &Path) -> TrashResult<Fingerprint> {
    let parent = path.parent().ok_or(TrashError::InvalidPath)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(TrashError::InvalidPath)?;
    let dir = open_dir_nofollow(parent)?;
    let file = open_file_nofollow(&dir, name)?;
    let before = file.metadata()?;
    if !before.file_type().is_file() {
        return Err(TrashError::NotRegularFile);
    }
    let mut hasher = Sha256::new();
    let mut reader = &file;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let after = file.metadata()?;
    if metadata_key(&before) != metadata_key(&after) {
        return Err(TrashError::FileChanged);
    }
    Ok(Fingerprint {
        size: after.len() as i64,
        mtime_ns: mtime_ns(&after),
        dev: dev(&after),
        ino: ino(&after),
        sha256: hex(&hasher.finalize()),
    })
}

#[cfg(unix)]
fn metadata_key(meta: &std::fs::Metadata) -> [u64; 5] {
    use std::os::unix::fs::MetadataExt;
    [
        meta.dev(),
        meta.ino(),
        meta.len(),
        mtime_ns(meta) as u64,
        ctime_ns(meta) as u64,
    ]
}

#[cfg(unix)]
fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.mtime_nsec()
}

#[cfg(unix)]
fn ctime_ns(meta: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.ctime_nsec()
}

#[cfg(unix)]
fn dev(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.dev()
}

#[cfg(unix)]
fn ino(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

/// Whether `path` still matches `expected` (`original` also checks mtime and
/// inode).
fn matches_path(path: &Path, expected: &Fingerprint, original: bool) -> TrashResult<bool> {
    let actual = fingerprint(path)?;
    if actual.size != expected.size || actual.sha256 != expected.sha256 {
        return Ok(false);
    }
    if original
        && (actual.mtime_ns != expected.mtime_ns
            || actual.dev != expected.dev
            || actual.ino != expected.ino)
    {
        return Ok(false);
    }
    Ok(true)
}

/// Open every directory component without ever following a symlink.
fn open_dir_nofollow(path: &Path) -> TrashResult<OwnedFd> {
    let abs = absolute(path);
    let mut components = abs.components();
    let first = components.next();
    let mut fd = match first {
        Some(Component::RootDir) => {
            let root = CString::new("/").unwrap();
            let fd = unsafe {
                libc::open(
                    root.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(TrashError::Io(std::io::Error::last_os_error().to_string()));
            }
            fd
        }
        _ => return Err(TrashError::InvalidPath),
    };
    for component in components {
        let name = match component {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            _ => {
                unsafe { libc::close(fd) };
                return Err(TrashError::InvalidPath);
            }
        };
        let Some(name) = name.to_str() else {
            unsafe { libc::close(fd) };
            return Err(TrashError::InvalidPath);
        };
        let cname = CString::new(name).map_err(|_| TrashError::InvalidPath)?;
        let next = unsafe {
            libc::openat(
                fd,
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next < 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(TrashError::Io(err.to_string()));
        }
        unsafe { libc::close(fd) };
        fd = next;
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_file_nofollow(dir: &OwnedFd, name: &str) -> TrashResult<File> {
    let cname = CString::new(name).map_err(|_| TrashError::InvalidPath)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(TrashError::Io(std::io::Error::last_os_error().to_string()));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// `mkdir -p` for `relative` under `root`, without following symlinks.
fn mkdir_beneath(root: &Path, relative: &str) -> TrashResult<()> {
    let relative = relative_path(relative, true)?;
    let mut fd = open_dir_nofollow(root)?;
    for part in relative.split('/') {
        let cname = CString::new(part).map_err(|_| TrashError::InvalidPath)?;
        let rc = unsafe { libc::mkdirat(fd.as_raw_fd(), cname.as_ptr(), 0o700) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EEXIST) {
                return Err(TrashError::Io(err.to_string()));
            }
        } else {
            unsafe { libc::fsync(fd.as_raw_fd()) };
        }
        let next = unsafe {
            libc::openat(
                fd.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next < 0 {
            return Err(TrashError::Io(std::io::Error::last_os_error().to_string()));
        }
        fd = unsafe { OwnedFd::from_raw_fd(next) };
    }
    Ok(())
}

fn fsync_dir(path: &Path) -> TrashResult<()> {
    let fd = open_dir_nofollow(path)?;
    let rc = unsafe { libc::fsync(fd.as_raw_fd()) };
    if rc != 0 {
        return Err(TrashError::Io(std::io::Error::last_os_error().to_string()));
    }
    Ok(())
}

/// Delete `path` only if it still matches `expected`, then fsync its folder.
fn unlink_verified(path: &Path, expected: &Fingerprint) -> TrashResult<()> {
    let actual = fingerprint(path)?;
    if actual.size != expected.size || actual.sha256 != expected.sha256 {
        return Err(TrashError::TrashFileChanged);
    }
    let parent = path.parent().ok_or(TrashError::InvalidPath)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(TrashError::InvalidPath)?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file()
        || dev(&meta) != actual.dev
        || ino(&meta) != actual.ino
        || meta.len() != actual.size as u64
        || mtime_ns(&meta) != actual.mtime_ns
    {
        return Err(TrashError::TrashFileChanged);
    }
    let dir = open_dir_nofollow(parent)?;
    let cname = CString::new(name).map_err(|_| TrashError::InvalidPath)?;
    let rc = unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) };
    if rc != 0 {
        return Err(TrashError::Io(std::io::Error::last_os_error().to_string()));
    }
    unsafe { libc::fsync(dir.as_raw_fd()) };
    Ok(())
}

/// Same-mount atomic rename which never replaces a concurrent file.
fn rename_no_replace(source: &Path, target: &Path) -> TrashResult<()> {
    rename_no_replace_impl(source, target)?;
    fsync_dir(source.parent().ok_or(TrashError::InvalidPath)?)?;
    fsync_dir(target.parent().ok_or(TrashError::InvalidPath)?)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn rename_no_replace_impl(source: &Path, target: &Path) -> TrashResult<()> {
    use std::os::unix::ffi::OsStrExt;
    let src = CString::new(source.as_os_str().as_bytes()).map_err(|_| TrashError::InvalidPath)?;
    let dst = CString::new(target.as_os_str().as_bytes()).map_err(|_| TrashError::InvalidPath)?;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            1u32,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EEXIST) => Err(TrashError::RestoreCollision),
        Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => {
            Err(TrashError::AtomicMoveUnsupported)
        }
        _ => Err(TrashError::Io(err.to_string())),
    }
}

#[cfg(target_os = "macos")]
fn rename_no_replace_impl(source: &Path, target: &Path) -> TrashResult<()> {
    use std::os::unix::ffi::OsStrExt;
    let src = CString::new(source.as_os_str().as_bytes()).map_err(|_| TrashError::InvalidPath)?;
    let dst = CString::new(target.as_os_str().as_bytes()).map_err(|_| TrashError::InvalidPath)?;
    let rc = unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EEXIST) => Err(TrashError::RestoreCollision),
        Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::ENOTSUP) => {
            Err(TrashError::AtomicMoveUnsupported)
        }
        _ => Err(TrashError::Io(err.to_string())),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn rename_no_replace_impl(_source: &Path, _target: &Path) -> TrashResult<()> {
    Err(TrashError::AtomicMoveUnsupported)
}

/// A process-lifetime lock so a second worker never races the first.
struct WorkerLock {
    file: File,
}

impl WorkerLock {
    fn acquire(path: &Path) -> TrashResult<Option<WorkerLock>> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                return Ok(None);
            }
            return Err(TrashError::Io(err.to_string()));
        }
        Ok(Some(WorkerLock { file }))
    }
}

impl Drop for WorkerLock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

// ── Construction from configuration ─────────────────────────────────────

/// Build the trash from a JSON config file naming each root.
pub fn trash_from_config(path: &Path, db: Db) -> TrashResult<LibraryTrash> {
    let text = std::fs::read_to_string(path)?;
    let config: serde_json::Value = serde_json::from_str(&text).map_err(storage)?;
    if config.get("version").and_then(serde_json::Value::as_i64) != Some(1) {
        return Err(TrashError::UnsupportedConfiguration);
    }
    let mut roots: HashMap<String, TrashRoot> = HashMap::new();
    let empty = serde_json::Map::new();
    let configured = config
        .get("roots")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(&empty);
    for (key, value) in configured {
        let root_path = value
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let path = PathBuf::from(root_path);
        if !path.is_absolute() {
            return Err(TrashError::InvalidRoot);
        }
        let marker = value
            .get("marker")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        if !marker.is_empty() {
            relative_path(&marker, false)?;
        }
        let marker_value = value
            .get("marker_value")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        roots.insert(
            key.clone(),
            TrashRoot {
                path,
                marker,
                marker_value,
            },
        );
    }
    if roots.is_empty() {
        return Err(TrashError::InvalidRoot);
    }
    let worker = config
        .get("worker")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("embedded");
    let worker = WorkerMode::parse(worker).ok_or(TrashError::UnsupportedConfiguration)?;
    Ok(LibraryTrash::new(db, roots, worker))
}

/// The trash the operator turned on, or `None`.
///
/// `DOWNTIFY_TRASH_CONFIG` (a JSON file naming each folder, and where the
/// worker runs) wins; otherwise `DOWNTIFY_TRASH=true` keeps it to the download
/// folder, with the worker inside the app.
pub fn trash_from_env<F: Fn(&str) -> Option<String>>(
    download_dir: &Path,
    db: Db,
    env: F,
) -> TrashResult<Option<LibraryTrash>> {
    let config = env("DOWNTIFY_TRASH_CONFIG")
        .unwrap_or_default()
        .trim()
        .to_string();
    if !config.is_empty() {
        return trash_from_config(Path::new(&config), db).map(Some);
    }
    let truthy = env("DOWNTIFY_TRASH")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if matches!(truthy.as_str(), "1" | "true" | "yes" | "on") {
        let mut roots = HashMap::new();
        roots.insert(
            "downloads".to_string(),
            TrashRoot::new(absolute(download_dir)),
        );
        return Ok(Some(LibraryTrash::new(db, roots, WorkerMode::Embedded)));
    }
    Ok(None)
}

/// How long a worker pass waits between polls, matching the route watcher.
pub const WATCH_SECONDS: f64 = 2.0;
/// Operations one embedded worker pass handles before the library is refreshed.
pub const WORKER_BATCH: usize = 10;
/// How long a preview job stays in the route's memory.
pub const PREVIEW_JOB_TTL: Duration = Duration::from_secs(3600);

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::DatabaseSettings;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-trash-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The store always resolves a root before it touches it (a NAS mount
        // may sit under a symlink); mirror that so the no-follow opens never
        // trip over `/var` -> `/private/var` on macOS.
        std::fs::canonicalize(&dir).unwrap()
    }

    fn open(root: &Path) -> LibraryTrash {
        open_with_clock(root, None)
    }

    fn open_with_clock(root: &Path, clock: Option<Clock>) -> LibraryTrash {
        let db = Db::new(DatabaseSettings::resolve(root.to_path_buf(), |_| None).unwrap());
        let store = LibraryTrash::new(
            db,
            {
                let mut roots = HashMap::new();
                roots.insert("music".to_string(), TrashRoot::new(root));
                roots
            },
            WorkerMode::Embedded,
        );
        match clock {
            Some(clock) => store.with_clock(clock),
            None => store,
        }
    }

    async fn schema(store: &LibraryTrash) {
        store.ensure_schema().await.unwrap();
    }

    /// A clock the test drives, plus a handle to move it forward.
    fn ticking_clock(start: f64) -> (Arc<AtomicU64>, Clock) {
        let now = Arc::new(AtomicU64::new(start.to_bits()));
        let clock = {
            let now = Arc::clone(&now);
            Arc::new(move || f64::from_bits(now.load(Ordering::Relaxed))) as Clock
        };
        (now, clock)
    }

    /// A store over `data_dir` covering the given roots.
    fn open_roots(
        data_dir: &Path,
        roots: Vec<(&str, TrashRoot)>,
        clock: Option<Clock>,
    ) -> LibraryTrash {
        let db = Db::new(DatabaseSettings::resolve(data_dir.to_path_buf(), |_| None).unwrap());
        let mut map = HashMap::new();
        for (key, root) in roots {
            map.insert(key.to_string(), root);
        }
        let store = LibraryTrash::new(db, map, WorkerMode::Embedded);
        match clock {
            Some(clock) => store.with_clock(clock),
            None => store,
        }
    }

    /// The first file with a given extension anywhere under the root's trash.
    fn first_trash_audio(root: &Path, ext: &str) -> PathBuf {
        let mut stack = vec![root.join(TRASH_DIR)];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some(ext) {
                    return path;
                }
            }
        }
        panic!("no .{ext} in the trash");
    }

    fn song() -> serde_json::Value {
        serde_json::json!({
            "spotify_id": "abc",
            "title": "Yellow",
            "artist": "Coldplay",
            "album": "Parachutes",
        })
    }

    fn selection(stored: &str, relative: &str) -> TrashSelection {
        TrashSelection {
            stored: stored.to_string(),
            root_key: "music".to_string(),
            relative: relative.to_string(),
            track_id: String::new(),
            metadata: song(),
            extra_sidecars: Vec::new(),
        }
    }

    #[test]
    fn identity_keys_cover_providers_and_release() {
        let keys = identity_keys(&song());
        assert!(keys.contains("spotify_id:abc"));
        assert!(keys.iter().any(|k| k.starts_with("release:")));
        // A 22-char song id becomes a spotify id unless the source is youtube.
        let youtube = serde_json::json!({
            "song_id": "abcdefghijklmnopqrstuv",
            "source": "youtube",
            "title": "T",
            "artist": "A",
            "album": "B",
        });
        let keys = identity_keys(&youtube);
        assert!(keys.contains("youtube_id:abcdefghijklmnopqrstuv"));
        assert!(!keys.contains("spotify_id:abcdefghijklmnopqrstuv"));
        // ISRC is upper-cased.
        let keys = identity_keys(&serde_json::json!({"isrc": "gb-abc"}));
        assert!(keys.contains("isrc:GB-ABC"));
    }

    #[test]
    fn a_plain_relative_path_is_confined() {
        assert_eq!(relative_path("a/b.mp3", false).unwrap(), "a/b.mp3");
        assert_eq!(relative_path("a//b.mp3", false).unwrap(), "a/b.mp3");
        for bad in [
            "../track.flac",
            "/etc/passwd",
            "C:/track.flac",
            ".downtify-trash/x",
        ] {
            assert!(
                relative_path(bad, false).is_err(),
                "{bad} should be refused"
            );
        }
        // The trash folder is allowed for internal paths.
        assert!(relative_path(".downtify-trash/x", true).is_ok());
    }

    #[test]
    fn fingerprints_detect_a_change() {
        let dir = temp("fingerprint");
        let file = dir.join("a.bin");
        std::fs::write(&file, b"hello").unwrap();
        let first = fingerprint(&file).unwrap();
        assert_eq!(first.size, 5);
        assert!(matches_path(&file, &first, false).unwrap());
        std::fs::write(&file, b"hello world").unwrap();
        assert_ne!(fingerprint(&file).unwrap().sha256, first.sha256);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn preview_confirm_move_and_restore_round_trip() {
        let dir = temp("roundtrip");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("Artist/track.flac");
        std::fs::create_dir_all(audio.parent().unwrap()).unwrap();
        std::fs::write(&audio, b"original audio").unwrap();

        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].state, "preview");
        // Nothing moved yet.
        assert!(audio.exists());

        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        assert_eq!(ids.len(), 1);
        // The hidden paths now hold it back.
        assert!(
            store
                .hidden_paths()
                .await
                .unwrap()
                .contains("Artist/track.flac")
        );

        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert_eq!(done.len(), 1);
        assert!(done[0].ok);
        assert!(!audio.exists());
        assert!(dir.join(TRASH_DIR).join(&ids[0]).join("0.flac").exists());

        store.request_restore(&ids, 1).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert_eq!(done.len(), 1);
        assert!(done[0].ok);
        assert_eq!(std::fs::read(&audio).unwrap(), b"original audio");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_uncertain_identity_is_refused() {
        let dir = temp("uncertain");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"x").unwrap();
        let mut track = selection("track.flac", "track.flac");
        track.metadata = serde_json::json!({});
        let err = store.preview(1, &[track]).await.unwrap_err();
        assert_eq!(err.code(), Some("identity_uncertain"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_collision_refuses_a_restore_without_overwriting() {
        let dir = temp("collision");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        // A new file takes the original name.
        std::fs::write(&audio, b"replacement").unwrap();
        store.request_restore(&ids, 1).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(!done[0].ok);
        assert_eq!(done[0].error.as_deref(), Some("restore_collision"));
        assert_eq!(std::fs::read(&audio).unwrap(), b"replacement");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_retention_window_gates_the_purge() {
        let dir = temp("retention");
        let (now, clock) = ticking_clock(1000.0);
        let store = open_with_clock(&dir, Some(clock));
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(!audio.exists());

        // Not yet expired: nothing to do.
        assert!(!store.has_work().await.unwrap());
        now.store(
            (1000.0 + RETENTION_SECONDS - 1.0).to_bits(),
            Ordering::Relaxed,
        );
        assert!(!store.has_work().await.unwrap());
        now.store(
            (1000.0 + RETENTION_SECONDS + 1.0).to_bits(),
            Ordering::Relaxed,
        );
        assert!(store.has_work().await.unwrap());
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        assert!(!dir.join(TRASH_DIR).join(&ids[0]).join("0.flac").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_trashed_song_is_excluded_until_explicitly_allowed() {
        let dir = temp("exclusion");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(store.blocked(&song()).await.unwrap());
        assert_eq!(store.exclusions().await.unwrap().len(), 0);

        store.allow_download(&ids).await.unwrap();
        assert!(!store.blocked(&song()).await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn trash_from_env_honours_the_switch_and_config() {
        // Mirror of `test_trash_embedded.py::test_nothing_set_leaves_the_trash_
        // off`, `::test_switch_covers_the_download_folder_with_the_embedded_
        // worker`, `::test_configuration_file_wins_and_names_the_worker` and
        // `::test_root_path_is_absolute_in_the_simple_switch`.
        let dir = temp("env");
        let db = Db::new(DatabaseSettings::resolve(dir.to_path_buf(), |_| None).unwrap());
        let off = trash_from_env(&dir, db.clone(), |_| None).unwrap();
        assert!(off.is_none());

        // An explicit "no" is off too, not just an absent value.
        let explicit_no = trash_from_env(&dir, db.clone(), |key| {
            (key == "DOWNTIFY_TRASH").then(|| "no".to_string())
        })
        .unwrap();
        assert!(explicit_no.is_none());

        let on = trash_from_env(&dir, db.clone(), |key| {
            (key == "DOWNTIFY_TRASH").then(|| "true".to_string())
        })
        .unwrap()
        .unwrap();
        assert_eq!(on.worker(), WorkerMode::Embedded);
        assert_eq!(
            on.roots().keys().collect::<Vec<_>>(),
            vec![&"downloads".to_string()]
        );
        // The simple switch always stores an absolute root (a relative
        // `DOWNTIFY_DOWNLOAD_DIR` is resolved against the cwd).
        assert!(on.roots()["downloads"].path.is_absolute());

        let config = dir.join("trash.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "version": 1,
                "worker": "external",
                "roots": {"music": {"path": dir.to_str().unwrap()}},
            })
            .to_string(),
        )
        .unwrap();
        // The configuration file wins over the plain switch, and names the
        // worker and the roots.
        let from_config = trash_from_env(&dir, db, |key| {
            (key == "DOWNTIFY_TRASH_CONFIG").then(|| config.to_str().unwrap().to_string())
        })
        .unwrap()
        .unwrap();
        assert_eq!(from_config.worker(), WorkerMode::External);
        assert_eq!(
            from_config.roots().keys().collect::<Vec<_>>(),
            vec![&"music".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unsupported_config_is_refused() {
        // Mirror of `test_trash_embedded.py::test_unusable_configuration_is_
        // refused` and `::test_unknown_worker_mode_is_refused`: an unknown
        // worker, no roots, a relative root and an unknown version are all
        // refused.
        let dir = temp("badconfig");
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let config = dir.join("trash.json");
        for bad in [
            serde_json::json!({"version": 1, "worker": "cron", "roots": {"m": {"path": "/m"}}}),
            serde_json::json!({"version": 1, "roots": {}}),
            serde_json::json!({"version": 1, "roots": {"m": {"path": "relative"}}}),
            serde_json::json!({"version": 2, "roots": {"m": {"path": "/m"}}}),
        ] {
            std::fs::write(&config, bad.to_string()).unwrap();
            assert!(
                matches!(
                    trash_from_config(&config, db.clone()),
                    Err(TrashError::InvalidRoot) | Err(TrashError::UnsupportedConfiguration)
                ),
                "an unusable configuration was accepted: {bad}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Mirrors of `tests/test_library_trash_unittest.py` ───────────────

    #[tokio::test]
    async fn preview_is_not_a_deletion() {
        let dir = temp("preview-noop");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        assert!(audio.exists());
        assert!(store.hidden_paths().await.unwrap().is_empty());
        assert_eq!(store.list(0, 50, "").await.unwrap().total, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_confirmation_belongs_to_the_admin_who_made_it() {
        let dir = temp("confirm-owner");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let err = store.confirm(2, &preview.confirmation).await.unwrap_err();
        assert_eq!(err.code(), Some("confirmation_invalid"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_confirmation_expires() {
        let dir = temp("confirm-expiry");
        let (now, clock) = ticking_clock(1000.0);
        let store = open_with_clock(&dir, Some(clock));
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        now.store(
            (1000.0 + PREVIEW_SECONDS + 1.0).to_bits(),
            Ordering::Relaxed,
        );
        let err = store.confirm(1, &preview.confirmation).await.unwrap_err();
        assert_eq!(err.code(), Some("confirmation_expired"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn changed_audio_is_rejected_before_confirmation() {
        let dir = temp("changed-preconfirm");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        std::fs::write(&audio, b"new audio").unwrap();
        let err = store.confirm(1, &preview.confirmation).await.unwrap_err();
        assert_eq!(err.code(), Some("file_changed"));
        assert!(store.hidden_paths().await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn changed_audio_is_rejected_by_the_worker() {
        let dir = temp("changed-worker");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        std::fs::write(&audio, b"changed after confirmation").unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(!done[0].ok);
        assert_eq!(done[0].error.as_deref(), Some("file_changed"));
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_move_and_restore_survive_a_worker_restart() {
        let dir = temp("restart");
        let (_, clock) = ticking_clock(1000.0);
        let store = open_with_clock(&dir, Some(Arc::clone(&clock)));
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        assert!(!audio.exists());
        let current = store.list(0, 50, "").await.unwrap().items.remove(0);
        assert_eq!(current.state, "trashed");
        assert_eq!(current.expires_at, Some(1000.0 + RETENTION_SECONDS));

        // A fresh store over the same journal (the worker restarted).
        let store = open_with_clock(&dir, Some(clock));
        store.request_restore(&ids, 1).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        assert_eq!(std::fs::read(&audio).unwrap(), b"original");
        assert!(store.hidden_paths().await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_revision_changes_only_when_visibility_changes() {
        let dir = temp("revision");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let before = store.revision().await.unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        let hidden = store.revision().await.unwrap();
        assert_eq!(hidden, before + 1);
        // A move does not change what is hidden.
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert_eq!(store.revision().await.unwrap(), hidden);
        // Neither does an accepted restore request.
        store.request_restore(&ids, 1).await.unwrap();
        assert_eq!(store.revision().await.unwrap(), hidden);
        // Only the restore itself does.
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert_eq!(store.revision().await.unwrap(), hidden + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_expiration_starts_when_the_move_finishes() {
        let dir = temp("expiry-start");
        let (now, clock) = ticking_clock(1000.0);
        let store = open_with_clock(&dir, Some(clock));
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        now.store(4600.0f64.to_bits(), Ordering::Relaxed);
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        let listed = store.list(0, 50, "").await.unwrap();
        assert_eq!(listed.items[0].expires_at, Some(4600.0 + RETENTION_SECONDS));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_modified_trash_file_is_never_purged() {
        let dir = temp("modified-trash");
        let (now, clock) = ticking_clock(1000.0);
        let store = open_with_clock(&dir, Some(clock));
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        let trashed = first_trash_audio(&dir, "flac");
        std::fs::write(&trashed, b"changed trash").unwrap();
        now.store((1000.0 + RETENTION_SECONDS).to_bits(), Ordering::Relaxed);
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(!done[0].ok);
        assert_eq!(done[0].error.as_deref(), Some("trash_file_changed"));
        assert!(trashed.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_lost_nas_marker_keeps_the_source() {
        let dir = temp("nas");
        std::fs::write(dir.join(".nas"), "expected").unwrap();
        let store = open_roots(
            &dir,
            vec![(
                "music",
                TrashRoot {
                    path: dir.clone(),
                    marker: ".nas".to_string(),
                    marker_value: "expected".to_string(),
                },
            )],
            None,
        );
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        std::fs::remove_file(dir.join(".nas")).unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(!done[0].ok);
        assert_eq!(done[0].error.as_deref(), Some("nas_marker_missing"));
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_revoked_admin_stops_the_move() {
        let dir = temp("revoked");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        let done = store
            .process(10, &|_| false, &HashSet::new())
            .await
            .unwrap();
        assert_eq!(done[0].error.as_deref(), Some("admin_access_revoked"));
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn only_the_selected_audio_and_its_own_sidecar_move() {
        let dir = temp("selected-audio");
        let store = open(&dir);
        schema(&store).await;
        let artist = dir.join("Artist");
        std::fs::create_dir_all(&artist).unwrap();
        let audio = artist.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        // A sibling with the same stem makes the lyrics sidecar shared.
        let other = artist.join("track.mp3");
        std::fs::write(&other, b"other format").unwrap();
        let lrc = artist.join("track.lrc");
        std::fs::write(&lrc, b"[00:01]shared lyrics").unwrap();
        let cover = artist.join("cover.jpg");
        std::fs::write(&cover, b"cover").unwrap();
        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(other.exists());
        assert!(lrc.exists());
        assert!(cover.exists());
        assert!(!audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_own_sidecar_moves_and_restores() {
        let dir = temp("own-sidecar");
        let store = open(&dir);
        schema(&store).await;
        let artist = dir.join("Artist");
        std::fs::create_dir_all(&artist).unwrap();
        let audio = artist.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let lrc = artist.join("track.lrc");
        std::fs::write(&lrc, b"[00:01]lyrics").unwrap();
        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(!lrc.exists());
        store.request_restore(&ids, 1).await.unwrap();
        store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert_eq!(std::fs::read(&lrc).unwrap(), b"[00:01]lyrics");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_sidecar_on_a_separate_volume_moves_and_restores() {
        let dir = temp("separate-lyrics");
        let music = dir.join("music");
        let lyrics = dir.join("lyrics");
        std::fs::create_dir_all(music.join("Artist")).unwrap();
        std::fs::create_dir_all(lyrics.join("Artist")).unwrap();
        let store = open_roots(
            &dir,
            vec![
                ("music", TrashRoot::new(music.clone())),
                ("lyrics", TrashRoot::new(lyrics.clone())),
            ],
            None,
        );
        schema(&store).await;
        let audio = music.join("Artist/track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let lrc = lyrics.join("Artist/track.lrc");
        std::fs::write(&lrc, b"[00:01]lyrics").unwrap();
        let mut track = selection("Artist/track.flac", "Artist/track.flac");
        track.extra_sidecars = vec![SidecarRef {
            root_key: "lyrics".to_string(),
            relative: "Artist/track.lrc".to_string(),
        }];
        let preview = store.preview(1, &[track]).await.unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        assert!(!lrc.exists());
        assert!(first_trash_audio(&lyrics, "lrc").exists());
        store.request_restore(&ids, 1).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        assert_eq!(std::fs::read(&lrc).unwrap(), b"[00:01]lyrics");
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_confirm_is_idempotent() {
        let dir = temp("idempotent");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let first = store.confirm(1, &preview.confirmation).await.unwrap();
        assert_eq!(
            first,
            store.confirm(1, &preview.confirmation).await.unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_native_download_song_shape_is_excluded() {
        let dir = temp("native-shape");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let mut track = selection("track.flac", "track.flac");
        track.metadata = serde_json::json!({
            "title": "Song",
            "artist": "Artist",
            "album": "Album",
        });
        let preview = store.preview(1, &[track]).await.unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        assert!(
            store
                .blocked(&serde_json::json!({
                    "name": "Song",
                    "artists": ["Artist"],
                    "album_name": "Album",
                }))
                .await
                .unwrap()
        );
        assert!(
            !store
                .blocked(&serde_json::json!({
                    "name": "Song (Live)",
                    "artists": ["Artist"],
                    "album_name": "Album",
                }))
                .await
                .unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restoring_one_copy_leaves_another_trashed_copy_blocked() {
        let dir = temp("one-copy");
        let store = open(&dir);
        schema(&store).await;
        std::fs::create_dir_all(dir.join("Artist")).unwrap();
        let audio = dir.join("Artist/track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let metadata = serde_json::json!({
            "title": "Song",
            "artist": "Artist",
            "album": "Album",
        });
        let mut first_track = selection("Artist/track.flac", "Artist/track.flac");
        first_track.metadata = metadata.clone();
        let preview = store.preview(1, &[first_track]).await.unwrap();
        let first = store.confirm(1, &preview.confirmation).await.unwrap();
        assert!(store.process(10, &|_| true, &HashSet::new()).await.unwrap()[0].ok);

        let other = dir.join("Artist/other.mp3");
        std::fs::write(&other, b"another format").unwrap();
        let mut second_track = selection("Artist/other.mp3", "Artist/other.mp3");
        second_track.metadata = metadata;
        let preview = store.preview(1, &[second_track]).await.unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        assert!(store.process(10, &|_| true, &HashSet::new()).await.unwrap()[0].ok);

        store.request_restore(&first, 1).await.unwrap();
        assert!(store.process(10, &|_| true, &HashSet::new()).await.unwrap()[0].ok);
        // The second copy is still trashed, so the song stays blocked.
        assert!(
            store
                .blocked(&serde_json::json!({
                    "name": "Song",
                    "artists": ["Artist"],
                    "album_name": "Album",
                }))
                .await
                .unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn spotify_provider_ids_are_case_sensitive() {
        let dir = temp("case-sensitive");
        let store = open(&dir);
        schema(&store).await;
        let provider_id = "aBcDef1234567890123456";
        assert_eq!(provider_id.len(), 22);
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let mut track = selection("track.flac", "track.flac");
        track.metadata = serde_json::json!({ "spotify_id": provider_id });
        let preview = store.preview(1, &[track]).await.unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        assert!(
            store
                .blocked(&serde_json::json!({ "song_id": provider_id }))
                .await
                .unwrap()
        );
        assert!(
            !store
                .blocked(&serde_json::json!({ "song_id": provider_id.to_uppercase() }))
                .await
                .unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn concurrent_workers_do_not_share_operations() {
        let dir = temp("worker-lock");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();
        let lock_path = StoreGroup::Library
            .sqlite_path(store.db.data_dir())
            .with_extension("trash-worker.lock");
        let guard = WorkerLock::acquire(&lock_path).unwrap();
        assert!(guard.is_some());
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done.is_empty());
        assert!(audio.exists());
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_worker_skips_the_active_track_without_starving_the_rest() {
        let dir = temp("skip-active");
        let store = open(&dir);
        schema(&store).await;
        std::fs::create_dir_all(dir.join("Artist")).unwrap();
        let audio = dir.join("Artist/track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        let first = store.confirm(1, &preview.confirmation).await.unwrap();

        let other = dir.join("Artist/another.flac");
        std::fs::write(&other, b"other song").unwrap();
        let mut second = selection("Artist/another.flac", "Artist/another.flac");
        second.metadata = serde_json::json!({
            "title": "Another",
            "artist": "Artist",
            "album": "Album",
        });
        let preview = store.preview(1, &[second]).await.unwrap();
        store.confirm(1, &preview.confirmation).await.unwrap();

        let skip: HashSet<String> = first.iter().cloned().collect();
        let done = store.process(1, &|_| true, &skip).await.unwrap();
        assert_eq!(done.len(), 1);
        assert!(audio.exists());
        assert!(!other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_partial_move_resumes_without_losing_the_source() {
        let dir = temp("partial-move");
        let store = open(&dir);
        schema(&store).await;
        std::fs::create_dir_all(dir.join("Artist")).unwrap();
        let audio = dir.join("Artist/track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let lrc = dir.join("Artist/track.lrc");
        std::fs::write(&lrc, b"lyrics").unwrap();
        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();

        // Simulate a crash halfway: move the first manifest file into the
        // trash, leave the journal claiming the move is under way.
        let conn = store.db.conn(StoreGroup::Library).await.unwrap();
        let row = conn
            .fetch_optional(
                "SELECT manifest FROM library_trash WHERE id=?",
                &[SqlValue::text(&ids[0])],
            )
            .await
            .unwrap()
            .unwrap();
        let manifest = parse_manifest(&row.text("manifest").unwrap()).unwrap();
        let root = store.root("music").unwrap();
        // Create the trash folders the way a real move does, so their
        // permissions stay private (`mkdir_beneath` uses 0o700).
        mkdir_beneath(&root, TRASH_DIR).unwrap();
        mkdir_beneath(&root, &format!("{TRASH_DIR}/{}", ids[0])).unwrap();
        let target = safe_path(&root, &manifest[0].target, true).unwrap();
        std::fs::rename(
            safe_path(&root, &manifest[0].source, false).unwrap(),
            &target,
        )
        .unwrap();
        store
            .update(&ids[0], &[("state", SqlValue::text("moving"))], false)
            .await
            .unwrap();

        // A fresh worker picks the operation back up and finishes it.
        let store = open(&dir);
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok, "{done:?}");
        assert_eq!(
            store.list(0, 50, "").await.unwrap().items[0].state,
            "trashed"
        );
        assert!(!audio.exists());
        assert!(!lrc.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_stale_worker_snapshot_does_not_override_a_cancelled_move() {
        let dir = temp("stale-snapshot");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        let conn = store.db.conn(StoreGroup::Library).await.unwrap();
        let stale = store.row_by_id(&conn, &ids[0]).await.unwrap().unwrap();
        store.request_restore(&ids, 1).await.unwrap();
        // The stale snapshot no longer matches the row, so it acts on nothing.
        assert!(!store.process_item(&stale, &|_| true).await.unwrap());
        assert!(audio.exists());
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok);
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_restore_is_not_accepted_during_an_active_move() {
        let dir = temp("restore-in-progress");
        let store = open(&dir);
        schema(&store).await;
        let audio = dir.join("track.flac");
        std::fs::write(&audio, b"original").unwrap();
        let preview = store
            .preview(1, &[selection("track.flac", "track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        store
            .update(&ids[0], &[("state", SqlValue::text("moving"))], false)
            .await
            .unwrap();
        let err = store.request_restore(&ids, 1).await.unwrap_err();
        assert_eq!(err.code(), Some("operation_in_progress"));
        assert!(audio.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Mirrors of `tests/test_trash_embedded.py` (the simple switch and
    //    recovery) ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_move_stopped_before_anything_moved_can_be_restored() {
        let dir = temp("stopped-move");
        let store = open(&dir);
        schema(&store).await;
        std::fs::create_dir_all(dir.join("Artist")).unwrap();
        let audio = dir.join("Artist/track.flac");
        std::fs::write(&audio, b"original audio").unwrap();
        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        // Retagged between the confirmation and the worker: the move stops.
        std::fs::write(&audio, b"retagged audio").unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert_eq!(done.len(), 1);
        assert!(!done[0].ok);
        assert_eq!(done[0].error.as_deref(), Some("file_changed"));
        assert!(
            store
                .hidden_paths()
                .await
                .unwrap()
                .contains("Artist/track.flac")
        );

        store.request_restore(&ids, 1).await.unwrap();
        let done = store.process(10, &|_| true, &HashSet::new()).await.unwrap();
        assert!(done[0].ok, "{done:?}");
        assert_eq!(std::fs::read(&audio).unwrap(), b"retagged audio");
        assert!(store.hidden_paths().await.unwrap().is_empty());
        assert!(!store.blocked(&song()).await.unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_root_below_a_linked_folder_moves_and_restores() {
        let base = temp("linked-root");
        let music = base.join("music");
        std::fs::create_dir_all(music.join("Artist")).unwrap();
        let audio = music.join("Artist/track.flac");
        std::fs::write(&audio, b"original audio").unwrap();
        // A symlink beside the root, pointing back at its parent: the root
        // resolves through it, as a NAS mount under a symlink does.
        let link = base.join("linked");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        let store = open_roots(
            &base,
            vec![("music", TrashRoot::new(link.join("music")))],
            None,
        );
        schema(&store).await;
        let preview = store
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        let ids = store.confirm(1, &preview.confirmation).await.unwrap();
        let resolved = store.hidden_resolved().await.unwrap();
        assert!(
            resolved.contains(
                &std::fs::canonicalize(&audio)
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            )
        );

        assert!(store.process(10, &|_| true, &HashSet::new()).await.unwrap()[0].ok);
        assert!(!audio.exists());
        assert!(
            std::fs::read_dir(music.join(TRASH_DIR).join(&ids[0]))
                .unwrap()
                .next()
                .is_some()
        );

        store.request_restore(&ids, 1).await.unwrap();
        assert!(store.process(10, &|_| true, &HashSet::new()).await.unwrap()[0].ok);
        assert_eq!(std::fs::read(&audio).unwrap(), b"original audio");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn hidden_paths_follow_a_separate_worker() {
        let dir = temp("separate-worker");
        let (now, clock) = ticking_clock(1000.0);
        let roots = || vec![("music", TrashRoot::new(&dir))];
        let app = open_roots(&dir, roots(), Some(Arc::clone(&clock)));
        let worker = open_roots(&dir, roots(), Some(Arc::clone(&clock)));
        schema(&app).await;
        std::fs::create_dir_all(dir.join("Artist")).unwrap();
        let audio = dir.join("Artist/track.flac");
        std::fs::write(&audio, b"original audio").unwrap();
        let preview = app
            .preview(1, &[selection("Artist/track.flac", "Artist/track.flac")])
            .await
            .unwrap();
        let ids = app.confirm(1, &preview.confirmation).await.unwrap();
        assert!(
            app.hidden_paths()
                .await
                .unwrap()
                .contains("Artist/track.flac")
        );

        // The other worker (the app checked a moment ago) moves and restores.
        assert!(
            worker
                .process(10, &|_| true, &HashSet::new())
                .await
                .unwrap()[0]
                .ok
        );
        worker.request_restore(&ids, 1).await.unwrap();
        assert!(
            worker
                .process(10, &|_| true, &HashSet::new())
                .await
                .unwrap()[0]
                .ok
        );

        // Trusted for a moment, then read again once the cache window lapses.
        assert!(
            app.hidden_paths()
                .await
                .unwrap()
                .contains("Artist/track.flac")
        );
        now.store(
            (1000.0 + HIDDEN_RECHECK_SECONDS + 1.0).to_bits(),
            Ordering::Relaxed,
        );
        assert!(app.hidden_paths().await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
