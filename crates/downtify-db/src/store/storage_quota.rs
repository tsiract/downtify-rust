//! How much each account may download: per-user storage quotas (`API-18`).
//!
//! The Rust home of `downtify/auth/storage_quota.py`. On a shared server one
//! account can otherwise fill the disk. An admin sets a **default quota** that
//! every `user`-role account follows, and can give a user **their own** quota or
//! make them **unlimited**; admins are never limited.
//!
//! What counts against a quota is the size on disk of the library files an
//! account downloaded ([`TrackOwners`](super::TrackOwners)), measured from the
//! library listing. A file two accounts downloaded counts for both; deleting
//! one's own downloads frees space, and an admin can *reset* an account's usage,
//! which forgets what it downloaded without deleting any file.
//!
//! Stored in `downtify_library.db` (`user_storage_quotas`): one row per account
//! with a quota of its own ([`UNLIMITED`] for none), plus the default under the
//! reserved user id [`DEFAULT_ROW`] (no row = no default, everyone unlimited).
//!
//! The module also carries the store-independent rules (how a value is cleaned,
//! which quota wins, what the status object looks like) so the routes and the
//! deferred enforcement share one definition.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde_json::{Value, json};

use crate::backend::Backend;
use crate::conn::{AnyRow, Conn, Value as SqlValue};
use crate::error::DbError;
use crate::group::StoreGroup;
use crate::pool::Db;

/// A stored quota meaning "no limit".
pub const UNLIMITED: i64 = -1;
/// The row holding the default quota (no account has id 0).
pub const DEFAULT_ROW: i64 = 0;
/// Largest quota accepted (1 PiB); anything bigger is a typo.
pub const MAX_QUOTA: i64 = 1024 * 1024 * 1024 * 1024 * 1024;

/// Where an account's quota comes from.
pub const SOURCE_ADMIN: &str = "admin";
/// The account has a quota of its own.
pub const SOURCE_USER: &str = "user";
/// The account follows the default.
pub const SOURCE_DEFAULT: &str = "default";

/// HTTP status of a download refused for lack of space.
pub const QUOTA_STATUS_CODE: u16 = 507;

/// The binary size units, smallest first.
const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];

/// A quota value that can't be stored, or a persistence failure.
#[derive(Debug)]
pub enum QuotaError {
    /// A quota value that can't be stored; the message says why.
    Invalid(String),
    /// The store could not be read or written.
    Db(DbError),
}

impl fmt::Display for QuotaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuotaError::Invalid(message) => f.write_str(message),
            QuotaError::Db(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for QuotaError {}

impl From<DbError> for QuotaError {
    fn from(err: DbError) -> Self {
        QuotaError::Db(err)
    }
}

/// `1.5 GB` — the same binary units the web app shows.
pub fn format_bytes(value: i64) -> String {
    let mut size = value.max(0) as f64;
    let mut unit = 0usize;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    let digits = if unit == 0 || size >= 100.0 { 0 } else { 1 };
    format!("{size:.digits$} {}", UNITS[unit])
}

/// Turn a cleaned number into the stored quota, or [`QuotaError`].
fn validate(number: i64) -> Result<Option<i64>, QuotaError> {
    if number == UNLIMITED {
        return Ok(Some(UNLIMITED));
    }
    if number <= 0 {
        return Err(QuotaError::Invalid(
            "A quota must be more than 0 bytes".into(),
        ));
    }
    if number > MAX_QUOTA {
        return Err(QuotaError::Invalid("That quota is too large".into()));
    }
    Ok(Some(number))
}

/// `*value*` as a stored quota: `None` (none set), [`UNLIMITED`] or a positive
/// number of bytes — or [`QuotaError`]. Mirrors Python's `clean_quota`, which
/// reads an int, a blank string, a numeric string or a float, and refuses a
/// bool, an object or anything non-numeric.
pub fn clean_quota(value: &Value) -> Result<Option<i64>, QuotaError> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            match trimmed.parse::<i64>() {
                Ok(number) => validate(number),
                Err(_) => Err(QuotaError::Invalid("A quota is a number of bytes".into())),
            }
        }
        Value::Bool(_) => Err(QuotaError::Invalid("A quota is a number of bytes".into())),
        Value::Number(number) => {
            if let Some(whole) = number.as_i64() {
                validate(whole)
            } else if let Some(float) = number.as_f64()
                && float.is_finite()
            {
                // Python `int(float)` truncates toward zero.
                validate(float.trunc() as i64)
            } else {
                Err(QuotaError::Invalid("A quota is a number of bytes".into()))
            }
        }
        _ => Err(QuotaError::Invalid("A quota is a number of bytes".into())),
    }
}

/// `(limit, source)` for one account: `limit` is `None` when it is unlimited;
/// `source` is [`SOURCE_ADMIN`], [`SOURCE_USER`] (its own) or
/// [`SOURCE_DEFAULT`].
pub fn effective_quota(
    is_admin: bool,
    own: Option<i64>,
    default: Option<i64>,
) -> (Option<i64>, &'static str) {
    if is_admin {
        return (None, SOURCE_ADMIN);
    }
    if let Some(own) = own {
        return (if own == UNLIMITED { None } else { Some(own) }, SOURCE_USER);
    }
    match default {
        Some(value) if value != UNLIMITED => (Some(value), SOURCE_DEFAULT),
        _ => (None, SOURCE_DEFAULT),
    }
}

/// Size of the files in `owned` (content keys) still in the library (`sizes`:
/// content key -> bytes).
pub fn used_bytes(owned: &HashSet<String>, sizes: &HashMap<String, i64>) -> i64 {
    owned.iter().filter_map(|key| sizes.get(key)).sum()
}

/// What `GET /api/me/storage` answers for one account.
///
/// `{used, limit, remaining, unlimited, exceeded, source, own}` — `limit` /
/// `remaining` are `None` when unlimited, `own` is the account's own setting
/// (`None` = follows the default, `-1` = unlimited).
pub fn quota_status(used: i64, limit: Option<i64>, source: &str, own: Option<i64>) -> Value {
    let used = used.max(0);
    let unlimited = limit.is_none();
    let remaining = limit.map(|limit| (limit - used).max(0));
    let exceeded = limit.is_some_and(|limit| used >= limit);
    json!({
        "used": used,
        "limit": limit,
        "remaining": remaining,
        "unlimited": unlimited,
        "exceeded": exceeded,
        "source": source,
        "own": own,
    })
}

/// Why a download was refused, with the space used and left.
pub fn exceeded_message(status: &Value) -> String {
    let used = status.get("used").and_then(Value::as_i64).unwrap_or(0);
    let limit = status.get("limit").and_then(Value::as_i64).unwrap_or(0);
    let remaining = status.get("remaining").and_then(Value::as_i64).unwrap_or(0);
    format!(
        "Storage quota reached: {} of {} used, {} left. \
         Delete some of your downloads or ask an admin for more space.",
        format_bytes(used),
        format_bytes(limit),
        format_bytes(remaining),
    )
}

/// SQLite schema for the per-user storage quotas (library group).
pub const SQLITE_STORAGE_QUOTAS_DDL: &str = "
CREATE TABLE IF NOT EXISTS user_storage_quotas (
    user_id INTEGER PRIMARY KEY,
    quota_bytes INTEGER NOT NULL
);
";

/// `user_storage_quotas` rows: each account's own quota and the default
/// ([`DEFAULT_ROW`]).
#[derive(Clone)]
pub struct StorageQuotas {
    db: Db,
}

impl StorageQuotas {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        StorageQuotas { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> crate::error::Result<Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> crate::error::Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_STORAGE_QUOTAS_DDL).await?;
        }
        Ok(())
    }

    /// The raw stored quota of `user_id` (`None` when there is no row).
    async fn read(&self, user_id: i64) -> crate::error::Result<Option<i64>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT quota_bytes FROM user_storage_quotas WHERE user_id = ?",
                &[SqlValue::int(user_id)],
            )
            .await?;
        row.map(|row: AnyRow| row.i64("quota_bytes")).transpose()
    }

    /// Store (or clear) `user_id`'s quota; returns what is stored.
    async fn write(&self, user_id: i64, value: &Value) -> Result<Option<i64>, QuotaError> {
        let quota = clean_quota(value)?;
        let conn = self.conn().await?;
        match quota {
            None => {
                conn.execute(
                    "DELETE FROM user_storage_quotas WHERE user_id = ?",
                    &[SqlValue::int(user_id)],
                )
                .await?;
            }
            Some(quota) => {
                conn.execute(
                    "INSERT INTO user_storage_quotas (user_id, quota_bytes) VALUES (?, ?) \
                     ON CONFLICT (user_id) DO UPDATE SET quota_bytes = excluded.quota_bytes",
                    &[SqlValue::int(user_id), SqlValue::int(quota)],
                )
                .await?;
            }
        }
        Ok(quota)
    }

    /// The default quota in bytes; `None` when there is none.
    pub async fn default(&self) -> crate::error::Result<Option<i64>> {
        let value = self.read(DEFAULT_ROW).await?;
        Ok(match value {
            None | Some(UNLIMITED) => None,
            Some(value) => Some(value),
        })
    }

    /// Set (bytes) or clear (`None` / [`UNLIMITED`]) the default; returns what
    /// is stored.
    pub async fn set_default(&self, value: &Value) -> Result<Option<i64>, QuotaError> {
        let quota = clean_quota(value)?;
        let normalized = match quota {
            Some(value) if value != UNLIMITED => json!(value),
            _ => Value::Null,
        };
        self.write(DEFAULT_ROW, &normalized).await
    }

    /// `user_id`'s own quota: bytes, [`UNLIMITED`], or `None` when they follow
    /// the default.
    pub async fn get(&self, user_id: i64) -> crate::error::Result<Option<i64>> {
        if user_id == 0 {
            return Ok(None);
        }
        self.read(user_id).await
    }

    /// Give `user_id` a quota of their own (bytes or [`UNLIMITED`]), or `None`
    /// to follow the default again.
    pub async fn set(&self, user_id: i64, value: &Value) -> Result<Option<i64>, QuotaError> {
        if user_id == 0 || user_id == DEFAULT_ROW {
            return Err(QuotaError::Invalid("Unknown account".into()));
        }
        self.write(user_id, value).await
    }

    /// Whether any account can be limited at all: a default, or a quota of
    /// someone's own (an unlimited one doesn't count).
    pub async fn any_set(&self) -> crate::error::Result<bool> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT 1 AS one FROM user_storage_quotas WHERE quota_bytes > 0 LIMIT 1",
                &[],
            )
            .await?;
        Ok(row.is_some())
    }

    /// Every account's own quota (the default row left out).
    pub async fn all(&self) -> crate::error::Result<HashMap<i64, i64>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT user_id, quota_bytes FROM user_storage_quotas WHERE user_id != ?",
                &[SqlValue::int(DEFAULT_ROW)],
            )
            .await?;
        let mut out = HashMap::new();
        for row in &rows {
            out.insert(row.i64("user_id")?, row.i64("quota_bytes")?);
        }
        Ok(out)
    }

    /// Forget a deleted account's quota.
    pub async fn remove_user(&self, user_id: i64) -> crate::error::Result<()> {
        if user_id == 0 {
            return Ok(());
        }
        self.conn()
            .await?
            .execute(
                "DELETE FROM user_storage_quotas WHERE user_id = ?",
                &[SqlValue::int(user_id)],
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    const GB: i64 = 1024 * 1024 * 1024;
    const MB: i64 = 1024 * 1024;

    async fn store(tag: &str) -> (StorageQuotas, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-quota-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = StorageQuotas::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    // ── Rules ──────────────────────────────────────────────────────────

    #[test]
    fn a_quota_is_none_blank_unlimited_or_a_positive_number() {
        for value in [Value::Null, json!(""), json!("  ")] {
            assert_eq!(clean_quota(&value).unwrap(), None, "{value}");
        }
        assert_eq!(clean_quota(&json!(-1)).unwrap(), Some(UNLIMITED));
        assert_eq!(clean_quota(&json!("-1")).unwrap(), Some(UNLIMITED));
        assert_eq!(clean_quota(&json!(GB)).unwrap(), Some(GB));
        assert_eq!(
            clean_quota(&json!((2 * GB).to_string())).unwrap(),
            Some(2 * GB)
        );
        // A float is truncated toward zero, like Python's `int()`.
        assert_eq!(clean_quota(&json!(1536.9)).unwrap(), Some(1536));
    }

    #[test]
    fn nonsense_quotas_are_refused() {
        for value in [
            json!(0),
            json!(-5),
            json!("abc"),
            json!(true),
            json!(1024_i64.pow(6)),
            json!([1]),
        ] {
            assert!(clean_quota(&value).is_err(), "{value}");
        }
    }

    #[test]
    fn the_effective_quota_says_where_it_comes_from() {
        assert_eq!(
            effective_quota(true, Some(GB), Some(GB)),
            (None, SOURCE_ADMIN)
        );
        assert_eq!(
            effective_quota(false, Some(GB), Some(5 * GB)),
            (Some(GB), SOURCE_USER)
        );
        assert_eq!(
            effective_quota(false, Some(UNLIMITED), Some(GB)),
            (None, SOURCE_USER)
        );
        assert_eq!(
            effective_quota(false, None, Some(2 * GB)),
            (Some(2 * GB), SOURCE_DEFAULT)
        );
        assert_eq!(effective_quota(false, None, None), (None, SOURCE_DEFAULT));
        assert_eq!(
            effective_quota(false, None, Some(UNLIMITED)),
            (None, SOURCE_DEFAULT)
        );
    }

    #[test]
    fn used_bytes_counts_only_files_still_there() {
        let owned: HashSet<String> = ["a", "b", "gone"].iter().map(|s| s.to_string()).collect();
        let sizes: HashMap<String, i64> = [("a".to_string(), 10), ("b".to_string(), 20)]
            .into_iter()
            .collect();
        assert_eq!(used_bytes(&owned, &sizes), 30);
        assert_eq!(used_bytes(&HashSet::new(), &sizes), 0);
    }

    #[test]
    fn the_status_and_the_refusal_message() {
        let status = quota_status(GB + GB / 2, Some(2 * GB), SOURCE_DEFAULT, None);
        assert_eq!(status["remaining"], json!(GB / 2));
        assert_eq!(status["exceeded"], json!(false));
        assert_eq!(status["unlimited"], json!(false));

        let full = quota_status(3 * GB, Some(2 * GB), SOURCE_USER, Some(2 * GB));
        assert_eq!(full["remaining"], json!(0));
        assert_eq!(full["exceeded"], json!(true));
        assert_eq!(full["own"], json!(2 * GB));
        let message = exceeded_message(&full);
        assert!(message.contains("3.0 GB of 2.0 GB used"), "{message}");
        assert!(message.contains("0 B left"), "{message}");

        let free = quota_status(5, None, SOURCE_ADMIN, None);
        assert!(free["limit"].is_null());
        assert!(free["remaining"].is_null());
        assert_eq!(free["unlimited"], json!(true));
        assert_eq!(free["exceeded"], json!(false));
    }

    #[test]
    fn bytes_match_the_web_app() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(200 * MB), "200 MB");
    }

    // ── Store ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn the_store_keeps_own_quotas_and_the_default() {
        let (store, dir) = store("roundtrip").await;
        assert_eq!(store.default().await.unwrap(), None);
        assert!(!store.any_set().await.unwrap());
        assert_eq!(store.get(5).await.unwrap(), None);

        assert_eq!(
            store.set_default(&json!(2 * GB)).await.unwrap(),
            Some(2 * GB)
        );
        assert_eq!(store.default().await.unwrap(), Some(2 * GB));
        assert_eq!(store.set(5, &json!(GB)).await.unwrap(), Some(GB));
        assert_eq!(
            store.set(7, &json!(UNLIMITED)).await.unwrap(),
            Some(UNLIMITED)
        );
        assert!(store.any_set().await.unwrap());
        let all = store.all().await.unwrap();
        assert_eq!(all.get(&5), Some(&GB));
        assert_eq!(all.get(&7), Some(&UNLIMITED));

        // Back to the default; the default cleared with `-1` or `None`.
        assert_eq!(store.set(5, &Value::Null).await.unwrap(), None);
        assert_eq!(store.get(5).await.unwrap(), None);
        store.set_default(&json!(UNLIMITED)).await.unwrap();
        assert_eq!(store.default().await.unwrap(), None);

        store.remove_user(7).await.unwrap();
        assert!(store.all().await.unwrap().is_empty());

        // The reserved default row is never a valid account.
        assert!(matches!(
            store.set(0, &json!(GB)).await.unwrap_err(),
            QuotaError::Invalid(_)
        ));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_deleted_accounts_quota_is_forgotten() {
        let (store, dir) = store("rmuser").await;
        store.set(5, &json!(GB)).await.unwrap();
        store.remove_user(5).await.unwrap();
        assert_eq!(store.get(5).await.unwrap(), None);
        // A reset of the reserved row is a no-op.
        store.remove_user(0).await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
