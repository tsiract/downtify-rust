//! What an admin hides from the other users' view of the library (`CAP-06`,
//! `RULE-20`).
//!
//! The library is shared: every account sees every song anyone downloaded. An
//! admin can take songs, albums or artists *out of the view of users who
//! aren't admins* — and put them back. Nothing is deleted, and admins keep
//! seeing everything. With nothing hidden, which is how it starts, there is
//! nothing to evaluate.
//!
//! Three kinds of rule, each matching the way the library groups things:
//!
//! * **track** — one file, remembered by its content key (name + size, which
//!   survives a folder move) *and* its library path (which survives the file
//!   being rewritten in place), so neither a move nor a rewrite quietly shows
//!   a hidden song again.
//! * **album** — every track of an album, by album artist + title (the
//!   album-artist tag as it is, so a ``Various Artists`` compilation is one
//!   album).
//! * **artist** — every track filed under an artist.
//!
//! Hiding controls what is *listed* to a user — the library, search's
//! "in library" marks, the apps' sync — not who can fetch a file whose address
//! they know; it is not an access-control boundary.
//!
//! Ports `downtify/library/visibility.py`. The rules are kept in memory until
//! something changes, so no request re-reads the table.

use std::collections::BTreeSet;
use std::sync::Arc;

use downtify_db::dialect;
use downtify_db::{Backend, Db, StoreGroup, Value, time};
use tokio::sync::Mutex;

use crate::catalog::{Entry, album_artist_of, album_owner_of, entry_content_key};
use crate::error::Result;

/// A hidden single track.
pub const KIND_TRACK: &str = "track";
/// A hidden album.
pub const KIND_ALBUM: &str = "album";
/// A hidden artist.
pub const KIND_ARTIST: &str = "artist";
/// Every kind a rule can be.
pub const KINDS: [&str; 3] = [KIND_TRACK, KIND_ALBUM, KIND_ARTIST];

/// Joins an album's artist and title in one stored key.
const SEP: char = '\u{1f}';

/// SQLite schema for the hidden-items table.
pub const SQLITE_DDL: &str = "
CREATE TABLE IF NOT EXISTS hidden_library_items (
    kind TEXT NOT NULL,
    item_key TEXT NOT NULL,
    item_path TEXT NOT NULL DEFAULT '',
    label TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT '',
    hidden_at TEXT NOT NULL,
    PRIMARY KEY (kind, item_key)
);
CREATE INDEX IF NOT EXISTS idx_hidden_library_path ON hidden_library_items (item_path);
";

/// The stored key of an artist: their name, case-insensitively.
pub fn artist_key(name: &str) -> String {
    fold(name)
}

/// The stored key of an album: its artist and title, case-insensitively.
pub fn album_key(artist: &str, title: &str) -> String {
    format!("{}{}{}", fold(artist), SEP, fold(title))
}

/// Python's `str(value or '').strip().casefold()`.
fn fold(value: &str) -> String {
    value.trim().to_lowercase()
}

/// Python's `str(path or '').strip().replace('\\', '/')`.
fn norm_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// Everything currently hidden, ready to test library rows against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HiddenRules {
    /// Hidden tracks, by content key.
    pub track_keys: BTreeSet<String>,
    /// Hidden tracks, by library path.
    pub track_paths: BTreeSet<String>,
    /// Hidden albums, by `album_key`.
    pub albums: BTreeSet<String>,
    /// Hidden artists, by `artist_key`.
    pub artists: BTreeSet<String>,
}

impl HiddenRules {
    /// Whether anything is hidden at all.
    pub fn is_empty(&self) -> bool {
        self.track_keys.is_empty()
            && self.track_paths.is_empty()
            && self.albums.is_empty()
            && self.artists.is_empty()
    }

    /// Why `entry` is hidden — `artist`, `album` or `track` (the widest rule
    /// first) — or `None` when it is shown.
    pub fn reason(&self, entry: &Entry) -> Option<&'static str> {
        if self.is_empty() {
            return None;
        }
        let artist = album_artist_of(entry);
        if !artist.is_empty() && self.artists.contains(&artist_key(&artist)) {
            return Some(KIND_ARTIST);
        }
        let album = entry.album.trim();
        if !album.is_empty()
            && (self
                .albums
                .contains(&album_key(&album_owner_of(entry), album))
                || self.albums.contains(&album_key(&artist, album)))
        {
            return Some(KIND_ALBUM);
        }
        let path = norm_path(&entry.file);
        let key = entry_content_key(entry);
        if (!path.is_empty() && self.track_paths.contains(&path))
            || (!key.is_empty() && self.track_keys.contains(&key))
        {
            return Some(KIND_TRACK);
        }
        None
    }

    /// Whether `entry` is hidden.
    pub fn hides(&self, entry: &Entry) -> bool {
        self.reason(entry).is_some()
    }

    /// `artist` or `album` when that whole album is hidden by a rule on it (or
    /// its artist), else `None`.
    pub fn album_reason(&self, artist: &str, title: &str) -> Option<&'static str> {
        if self.artists.contains(&artist_key(artist)) {
            return Some(KIND_ARTIST);
        }
        if self.albums.contains(&album_key(artist, title)) {
            return Some(KIND_ALBUM);
        }
        None
    }

    /// Whether an artist's every track is hidden.
    pub fn artist_hidden(&self, name: &str) -> bool {
        self.artists.contains(&artist_key(name))
    }
}

/// One hidden item as the admin's list shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HiddenTrack {
    /// The label stored when it was hidden.
    pub label: String,
    /// The detail stored when it was hidden.
    pub detail: String,
    /// When it was hidden.
    pub hidden_at: String,
    /// The stored library path.
    pub file: String,
    /// The content key.
    pub key: String,
}

/// One hidden album as the admin's list shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HiddenAlbum {
    /// The label stored when it was hidden.
    pub label: String,
    /// The detail stored when it was hidden.
    pub detail: String,
    /// When it was hidden.
    pub hidden_at: String,
    /// The album title.
    pub title: String,
    /// The album artist.
    pub artist: String,
    /// The stored key.
    pub key: String,
    /// The key split back into `[artist, title]`.
    pub folded: [String; 2],
}

/// One hidden artist as the admin's list shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HiddenArtist {
    /// The label stored when it was hidden.
    pub label: String,
    /// The detail stored when it was hidden.
    pub detail: String,
    /// When it was hidden.
    pub hidden_at: String,
    /// The artist name.
    pub name: String,
    /// The stored key.
    pub key: String,
}

/// Every hidden item, split by kind, for the admin's list.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct HiddenItems {
    /// Hidden tracks, newest first.
    pub tracks: Vec<HiddenTrack>,
    /// Hidden albums, newest first.
    pub albums: Vec<HiddenAlbum>,
    /// Hidden artists, newest first.
    pub artists: Vec<HiddenArtist>,
}

/// The hidden items, in `downtify_library.db`.
#[derive(Clone)]
pub struct LibraryVisibility {
    db: Db,
    rules: Arc<Mutex<Option<HiddenRules>>>,
}

impl LibraryVisibility {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        LibraryVisibility {
            db,
            rules: Arc::new(Mutex::new(None)),
        }
    }

    /// Create the schema on the file backend (PostgreSQL gets it from the
    /// migrations).
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_DDL).await?;
        }
        Ok(())
    }

    /// The current rules (kept in memory until something changes).
    pub async fn rules(&self) -> Result<HiddenRules> {
        let mut guard = self.rules.lock().await;
        if let Some(rules) = guard.as_ref() {
            return Ok(rules.clone());
        }
        let loaded = self.load().await?;
        *guard = Some(loaded.clone());
        Ok(loaded)
    }

    /// Reload the rules after an atomic audio-reference transaction.
    pub async fn invalidate(&self) {
        *self.rules.lock().await = None;
    }

    async fn load(&self) -> Result<HiddenRules> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let rows = conn
            .fetch_all(
                "SELECT kind, item_key, item_path FROM hidden_library_items",
                &[],
            )
            .await?;
        let mut rules = HiddenRules::default();
        for row in &rows {
            let kind = row.text("kind")?;
            let key = row.text("item_key")?;
            match kind.as_str() {
                KIND_TRACK => {
                    rules.track_keys.insert(key);
                    let path = row.text("item_path")?;
                    if !path.is_empty() {
                        rules.track_paths.insert(path);
                    }
                }
                KIND_ALBUM => {
                    rules.albums.insert(key);
                }
                KIND_ARTIST => {
                    rules.artists.insert(key);
                }
                _ => {}
            }
        }
        Ok(rules)
    }

    /// Hide one item. `true` when it wasn't hidden already.
    pub async fn hide(
        &self,
        kind: &str,
        key: &str,
        label: &str,
        detail: &str,
        path: &str,
    ) -> Result<bool> {
        if !KINDS.contains(&kind) || key.is_empty() {
            return Ok(false);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let affected = conn
            .execute(
                "INSERT INTO hidden_library_items \
                 (kind, item_key, item_path, label, detail, hidden_at) \
                 VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(kind, item_key) DO NOTHING",
                &[
                    Value::text(kind),
                    Value::text(key),
                    Value::text(norm_path(path)),
                    Value::text(label),
                    Value::text(detail),
                    Value::text(time::now_iso()),
                ],
            )
            .await?;
        let added = affected > 0;
        if added {
            self.invalidate().await;
        }
        Ok(added)
    }

    /// Show one item again. `true` when it was hidden.
    pub async fn show(&self, kind: &str, key: &str) -> Result<bool> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let removed = conn
            .execute(
                "DELETE FROM hidden_library_items WHERE kind = ? AND item_key = ?",
                &[Value::text(kind), Value::text(key)],
            )
            .await?
            > 0;
        if removed {
            self.invalidate().await;
        }
        Ok(removed)
    }

    /// Show the hidden track(s) stored at `path` (a file whose content key
    /// changed since it was hidden). How many.
    pub async fn show_track_by_path(&self, path: &str) -> Result<u64> {
        let normal = norm_path(path);
        if normal.is_empty() {
            return Ok(0);
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let removed = conn
            .execute(
                "DELETE FROM hidden_library_items WHERE kind = ? AND item_path = ?",
                &[Value::text(KIND_TRACK), Value::text(normal)],
            )
            .await?;
        if removed > 0 {
            self.invalidate().await;
        }
        Ok(removed)
    }

    /// Point a hidden track at its rewritten file (upgrade, replace).
    pub async fn rekey_track(
        &self,
        old_key: &str,
        new_key: &str,
        stored_path: &str,
    ) -> Result<u64> {
        let old = old_key.trim();
        let new = new_key.trim();
        if old.is_empty() || new.is_empty() || old == new {
            return Ok(0);
        }
        let path = norm_path(stored_path);
        let conn = self.db.conn(StoreGroup::Library).await?;
        // Skip the move when the new key is already hidden (what SQLite's
        // UPDATE OR IGNORE did); the old row is dropped below.
        let moved = conn
            .execute(
                "UPDATE hidden_library_items SET item_key = ?, \
                 item_path = COALESCE(NULLIF(?, ''), item_path) \
                 WHERE kind = ? AND item_key = ? AND NOT EXISTS (\
                   SELECT 1 FROM hidden_library_items AS other \
                   WHERE other.kind = ? AND other.item_key = ?)",
                &[
                    Value::text(new),
                    Value::text(path),
                    Value::text(KIND_TRACK),
                    Value::text(old),
                    Value::text(KIND_TRACK),
                    Value::text(new),
                ],
            )
            .await?;
        conn.execute(
            "DELETE FROM hidden_library_items WHERE kind = ? AND item_key = ?",
            &[Value::text(KIND_TRACK), Value::text(old)],
        )
        .await?;
        if moved > 0 {
            self.invalidate().await;
        }
        Ok(moved)
    }

    /// Forget a hidden track whose file is gone.
    pub async fn drop_track(&self, content_key: &str) -> Result<()> {
        let key = content_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.db.conn(StoreGroup::Library).await?;
        let removed = conn
            .execute(
                "DELETE FROM hidden_library_items WHERE kind = ? AND item_key = ?",
                &[Value::text(KIND_TRACK), Value::text(key)],
            )
            .await?;
        if removed > 0 {
            self.invalidate().await;
        }
        Ok(())
    }

    /// Every hidden item for the admin's list, newest first.
    pub async fn items(&self) -> Result<HiddenItems> {
        let conn = self.db.conn(StoreGroup::Library).await?;
        let order = dialect::insertion_order_col(conn.backend());
        let sql = format!(
            "SELECT kind, item_key, item_path, label, detail, hidden_at \
             FROM hidden_library_items ORDER BY hidden_at DESC, {order} DESC"
        );
        let rows = conn.fetch_all(&sql, &[]).await?;
        let mut out = HiddenItems::default();
        for row in &rows {
            let kind = row.text("kind")?;
            let key = row.text("item_key")?;
            let label = row.text("label")?;
            let detail = row.text("detail")?;
            let hidden_at = row.text("hidden_at")?;
            match kind.as_str() {
                KIND_TRACK => out.tracks.push(HiddenTrack {
                    label,
                    detail,
                    hidden_at,
                    file: row.text("item_path")?,
                    key,
                }),
                KIND_ALBUM => {
                    let (artist, title) = split_album_key(&key);
                    out.albums.push(HiddenAlbum {
                        title: label.clone(),
                        artist: detail.clone(),
                        label,
                        detail,
                        hidden_at,
                        key,
                        folded: [artist, title],
                    });
                }
                KIND_ARTIST => out.artists.push(HiddenArtist {
                    name: label.clone(),
                    label,
                    detail,
                    hidden_at,
                    key,
                }),
                _ => {}
            }
        }
        Ok(out)
    }
}

/// Split a stored album key back into its artist and title.
fn split_album_key(key: &str) -> (String, String) {
    match key.split_once(SEP) {
        Some((artist, title)) => (artist.to_string(), title.to_string()),
        None => (key.to_string(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::DatabaseSettings;

    async fn store() -> (LibraryVisibility, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "downtify-visibility-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = LibraryVisibility::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    fn entry(album_artist: &str, artists: &[&str], album: &str, file: &str) -> Entry {
        Entry {
            album_artist: album_artist.into(),
            artists: artists.iter().map(|s| s.to_string()).collect(),
            album: album.into(),
            file: file.into(),
            size: 100,
            ..Default::default()
        }
    }

    #[test]
    fn the_widest_rule_wins_and_keys_are_case_folded() {
        let mut rules = HiddenRules::default();
        rules.artists.insert(artist_key("Coldplay"));
        let e = entry(
            "Coldplay",
            &["Coldplay"],
            "Parachutes",
            "Coldplay/Parachutes/Yellow.mp3",
        );
        assert_eq!(rules.reason(&e), Some(KIND_ARTIST));
        assert!(rules.hides(&e));
        assert!(!rules.is_empty());

        // Album beats track.
        let mut rules = HiddenRules::default();
        rules.albums.insert(album_key("Coldplay", "Parachutes"));
        rules.track_keys.insert(entry_content_key(&e));
        assert_eq!(rules.reason(&e), Some(KIND_ALBUM));
    }

    #[tokio::test]
    async fn hiding_and_showing_round_trip() {
        let (store, dir) = store().await;
        assert!(store.rules().await.unwrap().is_empty());

        assert!(
            store
                .hide(KIND_ARTIST, "coldplay", "Coldplay", "", "")
                .await
                .unwrap()
        );
        // A second hide of the same key is a no-op.
        assert!(
            !store
                .hide(KIND_ARTIST, "coldplay", "Coldplay", "", "")
                .await
                .unwrap()
        );

        let rules = store.rules().await.unwrap();
        assert!(rules.artist_hidden("Coldplay"));
        assert!(rules.artist_hidden("COLDPLAY"));

        assert!(store.show(KIND_ARTIST, "coldplay").await.unwrap());
        assert!(!store.show(KIND_ARTIST, "coldplay").await.unwrap());
        assert!(store.rules().await.unwrap().is_empty());

        // Junk keys are refused.
        assert!(!store.hide("bogus", "x", "", "", "").await.unwrap());
        assert!(!store.hide(KIND_TRACK, "", "", "", "").await.unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_hidden_track_survives_a_move_and_a_rewrite() {
        let (store, dir) = store().await;
        // Hidden by path (the file was rewritten in place).
        let original = entry(
            "Coldplay",
            &["Coldplay"],
            "Parachutes",
            "Coldplay/Yellow.mp3",
        );
        let key = entry_content_key(&original);
        store
            .hide(
                KIND_TRACK,
                &key,
                "Yellow",
                "Coldplay",
                "Coldplay/Yellow.mp3",
            )
            .await
            .unwrap();

        // A folder move keeps name + size, so the content key still matches.
        let mut moved = original.clone();
        moved.file = "Compilations/Sub/Yellow.mp3".into();
        assert_eq!(
            store.rules().await.unwrap().reason(&moved),
            Some(KIND_TRACK)
        );

        // A rewrite changes the size (and so the content key); the rule
        // re-points to the new key.
        let mut rewritten = original.clone();
        rewritten.file = "Coldplay/Elsewhere/Yellow.mp3".into();
        rewritten.size = 999;
        let new_key = entry_content_key(&rewritten);
        assert_eq!(
            store
                .rekey_track(&key, &new_key, "Coldplay/Elsewhere/Yellow.mp3")
                .await
                .unwrap(),
            1
        );
        let rules = store.rules().await.unwrap();
        assert_eq!(rules.reason(&rewritten), Some(KIND_TRACK));
        // The old identity is gone.
        assert_eq!(rules.reason(&original), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_admin_list_groups_newest_first_by_kind() {
        let (store, dir) = store().await;
        store
            .hide(
                KIND_TRACK,
                "k1",
                "Yellow",
                "Coldplay",
                "Coldplay/Yellow.mp3",
            )
            .await
            .unwrap();
        store
            .hide(
                KIND_ALBUM,
                &album_key("Coldplay", "Parachutes"),
                "Parachutes",
                "Coldplay",
                "",
            )
            .await
            .unwrap();
        store
            .hide(KIND_ARTIST, "coldplay", "Coldplay", "", "")
            .await
            .unwrap();

        let items = store.items().await.unwrap();
        assert_eq!(items.tracks.len(), 1);
        assert_eq!(items.tracks[0].file, "Coldplay/Yellow.mp3");
        assert_eq!(items.albums.len(), 1);
        assert_eq!(items.albums[0].title, "Parachutes");
        assert_eq!(items.albums[0].artist, "Coldplay");
        assert_eq!(items.albums[0].folded, ["coldplay", "parachutes"]);
        assert_eq!(items.artists.len(), 1);
        assert_eq!(items.artists[0].name, "Coldplay");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dropping_a_track_forgets_it() {
        let (store, dir) = store().await;
        store
            .hide(KIND_TRACK, "k1", "", "", "a/b.mp3")
            .await
            .unwrap();
        store.drop_track("k1").await.unwrap();
        assert!(store.rules().await.unwrap().track_keys.is_empty());
        // Showing a hidden track by path removes the path rule.
        store
            .hide(KIND_TRACK, "k2", "", "", "a/c.mp3")
            .await
            .unwrap();
        assert_eq!(store.show_track_by_path("a\\c.mp3").await.unwrap(), 1);
        assert!(store.rules().await.unwrap().track_paths.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
