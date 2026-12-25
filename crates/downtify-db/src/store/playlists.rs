//! The playlist store (DATA-01): Library playlists, their tracks, their
//! sharing/editors, each viewer's own opt-out and their favourites.
//!
//! This is the Rust home of the playlist half of `downtify/playlists/`: the
//! object the Library page, the mobile API and the Subsonic bridge all read.
//! Every table lives in the `library` store group (`downtify_library.db`).
//!
//! Two of the maintainers' logged deviations are settled **here**, once, so
//! both surfaces share the answer:
//!
//! * `DEV-15` — playlist names are **per user**, not global. The unique key is
//!   `(owner_id, name_key)`, so "my Chill" and "your Chill" coexist; a duplicate
//!   *for the same owner* is reported to the caller, never silently merged.
//! * `DEV-16` / `DEV-18` — `visibility` (`private` / `shared` / `public`) is the
//!   playlist's own, **authoritative** state. A viewer opting out of a `public`
//!   playlist is recorded per user in `playlist_leaves` and never rewrites the
//!   playlist's visibility, so a profile created later still sees it
//!   (`SEC-AUTH-10d`).
//!
//! `DEV-17`'s owner-only rule is enforced by the callers: the store exposes
//! [`Playlists::role_of`] and [`Playlists::owner_id`], and lists carry
//! `owner_id` / `mine` / `followed` / `shared_with_me` / `can_edit_tracks` so
//! both the native API and `getPlaylists` can tell a sharee from the owner.

use std::collections::{HashMap, HashSet};

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// SQLite schema for the playlist tables (library group).
pub const SQLITE_PLAYLIST_DDL: &str = "
CREATE TABLE IF NOT EXISTS playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    name_key TEXT NOT NULL,
    manual INTEGER NOT NULL DEFAULT 1,
    source_id TEXT NOT NULL DEFAULT '',
    visibility TEXT NOT NULL DEFAULT 'private',
    cover TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(owner_id, name_key)
);
CREATE TABLE IF NOT EXISTS playlist_tracks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id INTEGER NOT NULL,
    position INTEGER NOT NULL,
    file TEXT NOT NULL,
    content_key TEXT NOT NULL DEFAULT '',
    UNIQUE(playlist_id, position)
);
CREATE TABLE IF NOT EXISTS playlist_shares (
    playlist_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    role TEXT NOT NULL DEFAULT 'viewer',
    PRIMARY KEY (playlist_id, user_id)
);
CREATE TABLE IF NOT EXISTS playlist_leaves (
    playlist_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    left_at TEXT NOT NULL,
    PRIMARY KEY (playlist_id, user_id)
);
CREATE TABLE IF NOT EXISTS playlist_favorites (
    user_id INTEGER NOT NULL,
    playlist_id INTEGER NOT NULL,
    PRIMARY KEY (user_id, playlist_id)
);
";

/// The three visibility states a playlist may hold (`07-playlists.md`).
pub const VISIBILITIES: [&str; 3] = ["private", "shared", "public"];

/// A share role: may only see the playlist.
pub const ROLE_VIEWER: &str = "viewer";
/// A share role: may change the playlist's tracks and order.
pub const ROLE_EDITOR: &str = "editor";

/// Whether *visibility* is one of the three documented states.
pub fn valid_visibility(visibility: &str) -> bool {
    VISIBILITIES.contains(&visibility)
}

/// A playlist without any viewer-relative flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    /// The playlist id.
    pub id: i64,
    /// The account that owns it.
    pub owner_id: i64,
    /// Its display name.
    pub name: String,
    /// Its name, case/whitespace-folded — the per-owner uniqueness key.
    pub name_key: String,
    /// Whether it is a Library (editable) playlist (`#EXTDOWNTIFY:manual`).
    pub manual: bool,
    /// The imported source playlist id (empty for a Library playlist).
    pub source_id: String,
    /// `private`, `shared` or `public`.
    pub visibility: String,
    /// An explicit cover path, when one was set.
    pub cover: Option<String>,
    /// When it was created (UTC ISO-8601).
    pub created_at: String,
    /// When it was last changed (UTC ISO-8601).
    pub updated_at: String,
}

/// A playlist together with what *one* viewer may do with it
/// (`SEC-AUTH-10d`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRow {
    /// The playlist itself.
    pub playlist: Playlist,
    /// How many tracks it holds.
    pub track_count: i64,
    /// The viewer owns it.
    pub mine: bool,
    /// The viewer follows it: it is theirs, shared with them, or `public` and
    /// they have not opted out.
    pub followed: bool,
    /// It is shared with the viewer by name.
    pub shared_with_me: bool,
    /// The viewer may change its tracks (owner, or an editor).
    pub can_edit_tracks: bool,
}

/// One track occurrence in a playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistTrack {
    /// The stored file path.
    pub file: String,
    /// The content key, when it was recorded.
    pub content_key: String,
}

/// One `playlist_tracks` row together with its playlist's name — the catalog
/// view the library reconcile reads (`playlists/catalog.py:all_track_rows`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTrackRow {
    /// The playlist the row belongs to.
    pub playlist_id: i64,
    /// That playlist's display name.
    pub playlist_name: String,
    /// The stored file path (forward slashes).
    pub file: String,
    /// The content key, when it was recorded.
    pub content_key: String,
}

/// The stored path the way the catalog compares it: trimmed, forward slashes.
fn normalize_catalog_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

/// The playlist store, over the [`StoreGroup::Library`] database.
#[derive(Clone)]
pub struct Playlists {
    db: Db,
}

impl Playlists {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        Playlists { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_PLAYLIST_DDL).await?;
        }
        Ok(())
    }

    /// A playlist name's per-owner uniqueness key.
    pub fn name_key(name: &str) -> String {
        downtify_core::naming::file_name_key(name)
    }

    /// The playlist with *id*, if any.
    pub async fn get(&self, id: i64) -> Result<Option<Playlist>> {
        let row = self
            .conn()
            .await?
            .fetch_optional("SELECT * FROM playlists WHERE id = ?", &[Value::int(id)])
            .await?;
        row.as_ref().map(row_to_playlist).transpose()
    }

    /// *owner_id*'s playlist called *name*, if any.
    pub async fn get_by_name(&self, owner_id: i64, name: &str) -> Result<Option<Playlist>> {
        let key = Self::name_key(name);
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT * FROM playlists WHERE owner_id = ? AND name_key = ?",
                &[Value::int(owner_id), Value::text(key)],
            )
            .await?;
        row.as_ref().map(row_to_playlist).transpose()
    }

    /// The account that owns *id*, if the playlist exists.
    pub async fn owner_id(&self, id: i64) -> Result<Option<i64>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT owner_id FROM playlists WHERE id = ?",
                &[Value::int(id)],
            )
            .await?;
        row.as_ref().map(|row| row.i64("owner_id")).transpose()
    }

    /// Create an empty playlist for *owner_id*.
    ///
    /// `Ok(None)` means the owner already holds that name — the caller turns it
    /// into the documented refusal, so a client never reads a silent success
    /// (`DEV-15`, `RG-SUB-09`).
    pub async fn create(
        &self,
        owner_id: i64,
        name: &str,
        manual: bool,
        source_id: &str,
    ) -> Result<Option<Playlist>> {
        let key = Self::name_key(name);
        if self.get_by_name(owner_id, name).await?.is_some() {
            return Ok(None);
        }
        let now = time::now_iso();
        let id = self
            .conn()
            .await?
            .insert_returning_id(
                "INSERT INTO playlists \
                 (owner_id, name, name_key, manual, source_id, visibility, \
                  created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, 'private', ?, ?)",
                &[
                    Value::int(owner_id),
                    Value::text(name),
                    Value::text(key),
                    Value::from(manual),
                    Value::text(source_id),
                    Value::text(now.clone()),
                    Value::text(now),
                ],
            )
            .await?;
        self.get(id).await
    }

    /// Rename *id*; `Ok(None)` means the owner already holds *new_name*.
    pub async fn rename(&self, id: i64, new_name: &str) -> Result<Option<Playlist>> {
        let Some(playlist) = self.get(id).await? else {
            return Ok(None);
        };
        let existing = self.get_by_name(playlist.owner_id, new_name).await?;
        if existing.as_ref().is_some_and(|other| other.id != id) {
            return Ok(None);
        }
        self.conn()
            .await?
            .execute(
                "UPDATE playlists SET name = ?, name_key = ?, updated_at = ? WHERE id = ?",
                &[
                    Value::text(new_name),
                    Value::text(Self::name_key(new_name)),
                    Value::text(time::now_iso()),
                    Value::int(id),
                ],
            )
            .await?;
        self.get(id).await
    }

    /// Set a playlist's visibility, its named shares and its editors.
    ///
    /// The playlist's state is the **authoritative** one both surfaces read
    /// (`DEV-16`). Re-sharing clears the named users' earlier opt-outs, so a
    /// leave is never a blacklist (`DEV-17`).
    pub async fn set_visibility(
        &self,
        id: i64,
        visibility: &str,
        shared_with: &[i64],
        editors: &[i64],
    ) -> Result<Option<Playlist>> {
        if !valid_visibility(visibility) {
            return Ok(None);
        }
        let conn = self.conn().await?;
        conn.execute(
            "UPDATE playlists SET visibility = ?, updated_at = ? WHERE id = ?",
            &[
                Value::text(visibility),
                Value::text(time::now_iso()),
                Value::int(id),
            ],
        )
        .await?;
        conn.execute(
            "DELETE FROM playlist_shares WHERE playlist_id = ?",
            &[Value::int(id)],
        )
        .await?;
        let editors: HashSet<i64> = editors.iter().copied().collect();
        for &user_id in shared_with {
            let role = if editors.contains(&user_id) {
                ROLE_EDITOR
            } else {
                ROLE_VIEWER
            };
            conn.execute(
                "INSERT INTO playlist_shares (playlist_id, user_id, role) VALUES (?, ?, ?)",
                &[Value::int(id), Value::int(user_id), Value::text(role)],
            )
            .await?;
            conn.execute(
                "DELETE FROM playlist_leaves WHERE playlist_id = ? AND user_id = ?",
                &[Value::int(id), Value::int(user_id)],
            )
            .await?;
        }
        self.get(id).await
    }

    /// The role *user_id* holds on *id*: `"owner"`, `"editor"`, `"viewer"`, or
    /// `None` when the playlist is not shared with them.
    pub async fn role_of(&self, id: i64, user_id: i64) -> Result<Option<String>> {
        let Some(owner) = self.owner_id(id).await? else {
            return Ok(None);
        };
        if owner == user_id {
            return Ok(Some("owner".to_string()));
        }
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT role FROM playlist_shares WHERE playlist_id = ? AND user_id = ?",
                &[Value::int(id), Value::int(user_id)],
            )
            .await?;
        row.as_ref().map(|row| row.text("role")).transpose()
    }

    /// *id*'s named users and its editors, as `(shared_with, editors)` user
    /// ids — the two lists an owner's listing carries (`API-09-13`, `DEV-17`).
    ///
    /// An editor is one of the named users too (they may only edit *and* see
    /// it, `shares.py`): every user on the list is returned here, and the
    /// editor subset is repeated in the second list, so a caller reads
    /// `editors ⊆ shared_with` exactly as the Python tables do.
    pub async fn shares(&self, id: i64) -> Result<(Vec<i64>, Vec<i64>)> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT user_id, role FROM playlist_shares WHERE playlist_id = ? \
                 ORDER BY user_id",
                &[Value::int(id)],
            )
            .await?;
        let mut shared_with = Vec::new();
        let mut editors = Vec::new();
        for row in rows {
            let user_id = row.i64("user_id")?;
            shared_with.push(user_id);
            if row.text("role")? == ROLE_EDITOR {
                editors.push(user_id);
            }
        }
        Ok((shared_with, editors))
    }

    /// Record *user_id*'s own opt-out of *id* (`DEV-17` refinement, `DEV-18`).
    ///
    /// This is a **leave**, never a delete: the playlist and every other
    /// viewer's copy are untouched, and — crucially — the playlist's
    /// `visibility` is not changed. The caller records the attributable
    /// activity entry that names the leaver.
    pub async fn leave(&self, id: i64, user_id: i64) -> Result<bool> {
        let conn = self.conn().await?;
        conn.execute(
            "DELETE FROM playlist_leaves WHERE playlist_id = ? AND user_id = ?",
            &[Value::int(id), Value::int(user_id)],
        )
        .await?;
        let inserted = conn
            .execute(
                "INSERT INTO playlist_leaves (playlist_id, user_id, left_at) VALUES (?, ?, ?)",
                &[
                    Value::int(id),
                    Value::int(user_id),
                    Value::text(time::now_iso()),
                ],
            )
            .await?;
        Ok(inserted > 0)
    }

    /// Undo *user_id*'s own opt-out of *id* (the `API-20-13` **follow**): drop
    /// the leave row so a `public`/`shared` playlist shows for them again. It
    /// never touches the playlist's own `visibility` (`DEV-18`).
    pub async fn follow(&self, id: i64, user_id: i64) -> Result<()> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM playlist_leaves WHERE playlist_id = ? AND user_id = ?",
                &[Value::int(id), Value::int(user_id)],
            )
            .await?;
        Ok(())
    }

    /// The favourite flag *user_id* keeps for *id*.
    pub async fn is_favorite(&self, user_id: i64, id: i64) -> Result<bool> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT 1 FROM playlist_favorites WHERE user_id = ? AND playlist_id = ?",
                &[Value::int(user_id), Value::int(id)],
            )
            .await?;
        Ok(row.is_some())
    }

    /// Set or clear *user_id*'s favourite flag on *id*.
    pub async fn set_favorite(&self, user_id: i64, id: i64, favorite: bool) -> Result<()> {
        let conn = self.conn().await?;
        conn.execute(
            "DELETE FROM playlist_favorites WHERE user_id = ? AND playlist_id = ?",
            &[Value::int(user_id), Value::int(id)],
        )
        .await?;
        if favorite {
            conn.execute(
                "INSERT INTO playlist_favorites (user_id, playlist_id) VALUES (?, ?)",
                &[Value::int(user_id), Value::int(id)],
            )
            .await?;
        }
        Ok(())
    }

    /// Delete *id* and everything that hangs off it. The audio is never
    /// touched — playlists are organising objects, not the files.
    pub async fn delete(&self, id: i64) -> Result<bool> {
        let conn = self.conn().await?;
        for table in [
            "playlist_tracks",
            "playlist_shares",
            "playlist_leaves",
            "playlist_favorites",
        ] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE playlist_id = ?"),
                &[Value::int(id)],
            )
            .await?;
        }
        let affected = conn
            .execute("DELETE FROM playlists WHERE id = ?", &[Value::int(id)])
            .await?;
        Ok(affected > 0)
    }

    /// Every playlist *viewer_id* may see, newest first, with the viewer's
    /// flags (`SEC-AUTH-10d`).
    ///
    /// An **admin** sees every playlist. An ordinary viewer sees their own, the
    /// ones shared with them by name, and every `public` playlist — minus the
    /// ones they have opted out of, because a leave overrides both a named share
    /// and `public` while leaving the playlist's own `visibility` alone
    /// (`DEV-17`, `DEV-18`).
    pub async fn list_for(&self, viewer_id: i64, is_admin: bool) -> Result<Vec<PlaylistRow>> {
        let conn = self.conn().await?;
        let rows = if is_admin {
            conn.fetch_all("SELECT * FROM playlists ORDER BY updated_at DESC", &[])
                .await?
        } else {
            conn.fetch_all(
                "SELECT p.* FROM playlists p \
                 WHERE p.owner_id = ? \
                    OR (NOT EXISTS (SELECT 1 FROM playlist_leaves l \
                                    WHERE l.playlist_id = p.id AND l.user_id = ?) \
                        AND (EXISTS (SELECT 1 FROM playlist_shares s \
                                     WHERE s.playlist_id = p.id AND s.user_id = ?) \
                             OR p.visibility = 'public')) \
                 ORDER BY p.updated_at DESC",
                &[
                    Value::int(viewer_id),
                    Value::int(viewer_id),
                    Value::int(viewer_id),
                ],
            )
            .await?
        };

        let mut roles: HashMap<i64, String> = HashMap::new();
        for row in conn
            .fetch_all(
                "SELECT playlist_id, role FROM playlist_shares WHERE user_id = ?",
                &[Value::int(viewer_id)],
            )
            .await?
        {
            roles.insert(row.i64("playlist_id")?, row.text("role")?);
        }

        let mut rows_out = Vec::with_capacity(rows.len());
        for row in &rows {
            let playlist = row_to_playlist(row)?;
            let role = if playlist.owner_id == viewer_id {
                Some("owner".to_string())
            } else {
                roles.get(&playlist.id).cloned()
            };
            let shared_with_me = role.is_some() && playlist.owner_id != viewer_id;
            let mine = playlist.owner_id == viewer_id;
            let followed = mine || shared_with_me || playlist.visibility == "public";
            let can_edit_tracks = mine || role.as_deref() == Some(ROLE_EDITOR);
            let track_count = self.track_count(playlist.id).await?;
            rows_out.push(PlaylistRow {
                playlist,
                track_count,
                mine,
                followed,
                shared_with_me,
                can_edit_tracks,
            });
        }
        Ok(rows_out)
    }

    /// How many tracks the playlist holds.
    pub async fn track_count(&self, id: i64) -> Result<i64> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT COUNT(*) AS n FROM playlist_tracks WHERE playlist_id = ?",
                &[Value::int(id)],
            )
            .await?;
        Ok(row.map(|row| row.i64("n")).transpose()?.unwrap_or(0))
    }

    /// The playlist's tracks in order.
    pub async fn tracks(&self, id: i64) -> Result<Vec<PlaylistTrack>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT file, content_key FROM playlist_tracks \
                 WHERE playlist_id = ? ORDER BY position",
                &[Value::int(id)],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(PlaylistTrack {
                    file: row.text("file")?,
                    content_key: row.text("content_key")?,
                })
            })
            .collect()
    }

    /// Replace the playlist's tracks with *tracks*, in order.
    pub async fn set_tracks(&self, id: i64, tracks: &[PlaylistTrack]) -> Result<()> {
        let conn = self.conn().await?;
        conn.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?",
            &[Value::int(id)],
        )
        .await?;
        for (position, track) in tracks.iter().enumerate() {
            conn.execute(
                "INSERT INTO playlist_tracks \
                 (playlist_id, position, file, content_key) VALUES (?, ?, ?, ?)",
                &[
                    Value::int(id),
                    Value::int(position as i64),
                    Value::text(track.file.clone()),
                    Value::text(track.content_key.clone()),
                ],
            )
            .await?;
        }
        conn.execute(
            "UPDATE playlists SET updated_at = ? WHERE id = ?",
            &[Value::text(time::now_iso()), Value::int(id)],
        )
        .await?;
        Ok(())
    }

    /// Every playlist track with its playlist's name, in stable order — the
    /// catalog view the library reconcile walks
    /// (`playlists/catalog.py:all_track_rows`).
    pub async fn all_track_rows(&self) -> Result<Vec<CatalogTrackRow>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT pt.playlist_id AS playlist_id, p.name AS playlist_name, \
                        pt.file AS file, pt.content_key AS content_key \
                 FROM playlist_tracks pt JOIN playlists p ON p.id = pt.playlist_id \
                 ORDER BY pt.playlist_id, pt.position",
                &[],
            )
            .await?;
        read_catalog_rows(&rows)
    }

    /// Every track of the playlists called *name* (across owners), in order —
    /// what a playlist refresh reads to rewrite its M3U.
    pub async fn tracks_for_name(&self, name: &str) -> Result<Vec<CatalogTrackRow>> {
        let rows = self
            .conn()
            .await?
            .fetch_all(
                "SELECT pt.playlist_id AS playlist_id, p.name AS playlist_name, \
                        pt.file AS file, pt.content_key AS content_key \
                 FROM playlist_tracks pt JOIN playlists p ON p.id = pt.playlist_id \
                 WHERE p.name_key = ? ORDER BY pt.playlist_id, pt.position",
                &[Value::text(Self::name_key(name))],
            )
            .await?;
        read_catalog_rows(&rows)
    }

    /// Point every playlist row holding *content_key* at *new_file*; the names
    /// of the playlists that changed (`catalog.py:update_filename_by_content_key`).
    pub async fn update_filename_by_content_key(
        &self,
        content_key: &str,
        new_file: &str,
    ) -> Result<Vec<String>> {
        let ck = content_key.trim();
        let name = normalize_catalog_path(new_file);
        if ck.is_empty() || name.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn().await?;
        let rows = conn
            .fetch_all(
                "SELECT DISTINCT p.name AS name FROM playlist_tracks pt \
                 JOIN playlists p ON p.id = pt.playlist_id \
                 WHERE pt.content_key = ? AND pt.file != ?",
                &[Value::text(ck), Value::text(&name)],
            )
            .await?;
        let mut names = Vec::with_capacity(rows.len());
        for row in &rows {
            names.push(row.text("name")?);
        }
        if names.is_empty() {
            return Ok(names);
        }
        conn.execute(
            "UPDATE playlist_tracks SET file = ? WHERE content_key = ? AND file != ?",
            &[Value::text(&name), Value::text(ck), Value::text(&name)],
        )
        .await?;
        Ok(names)
    }

    /// Give a playlist row its content key when it has none; whether one
    /// changed (`catalog.py:set_content_key`).
    pub async fn set_content_key(
        &self,
        playlist_id: i64,
        file: &str,
        content_key: &str,
    ) -> Result<bool> {
        let name = normalize_catalog_path(file);
        let ck = content_key.trim();
        if name.is_empty() || ck.is_empty() {
            return Ok(false);
        }
        let affected = self
            .conn()
            .await?
            .execute(
                "UPDATE playlist_tracks SET content_key = ? \
                 WHERE playlist_id = ? AND file = ? AND COALESCE(content_key, '') = ''",
                &[Value::text(ck), Value::int(playlist_id), Value::text(&name)],
            )
            .await?;
        Ok(affected > 0)
    }

    /// Drop a playlist's row for *file*; whether one did
    /// (`catalog.py:remove_track`).
    pub async fn remove_track(&self, playlist_id: i64, file: &str) -> Result<bool> {
        let name = normalize_catalog_path(file);
        if name.is_empty() {
            return Ok(false);
        }
        let affected = self
            .conn()
            .await?
            .execute(
                "DELETE FROM playlist_tracks WHERE playlist_id = ? AND file = ?",
                &[Value::int(playlist_id), Value::text(&name)],
            )
            .await?;
        Ok(affected > 0)
    }
}

/// Read catalog rows out of their `playlist_tracks`-joined shape.
fn read_catalog_rows(rows: &[AnyRow]) -> Result<Vec<CatalogTrackRow>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(CatalogTrackRow {
            playlist_id: row.i64("playlist_id")?,
            playlist_name: row.text("playlist_name")?,
            file: normalize_catalog_path(&row.text("file")?),
            content_key: row.text("content_key")?,
        });
    }
    Ok(out)
}

/// Read a `playlists` row.
fn row_to_playlist(row: &AnyRow) -> Result<Playlist> {
    Ok(Playlist {
        id: row.i64("id")?,
        owner_id: row.i64("owner_id")?,
        name: row.text("name")?,
        name_key: row.text("name_key")?,
        manual: row.i64("manual")? != 0,
        source_id: row.text("source_id")?,
        visibility: row.text("visibility")?,
        cover: row.opt_text("cover")?,
        created_at: row.text("created_at")?,
        updated_at: row.text("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;
    use std::path::Path;

    async fn store(tag: &str) -> (Playlists, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("downtify-playlists-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = Playlists::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn names_are_namespaced_per_owner() {
        let (store, dir) = store("names").await;
        let alice = store.create(1, "Chill", true, "").await.unwrap().unwrap();
        // The same name for the same owner is refused, never merged.
        assert!(store.create(1, "chill", true, "").await.unwrap().is_none());
        // A different owner may hold it: per-user namespacing (`DEV-15`).
        let bob = store.create(2, "Chill", true, "").await.unwrap().unwrap();
        assert_ne!(alice.id, bob.id);
        assert_eq!(
            store.get_by_name(2, "Chill").await.unwrap().unwrap().id,
            bob.id
        );

        // An admin sees both; each owner sees only their own.
        assert_eq!(store.list_for(1, true).await.unwrap().len(), 2);
        assert_eq!(store.list_for(1, false).await.unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }

    #[tokio::test]
    async fn public_is_visible_to_others_and_survives_a_leave() {
        let (store, dir) = store("public").await;
        let list = store.create(1, "Hits", true, "").await.unwrap().unwrap();
        store
            .set_visibility(list.id, "public", &[], &[])
            .await
            .unwrap();

        // A stranger sees the public playlist, as `followed`.
        let seen = store.list_for(2, false).await.unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].followed && !seen[0].mine && !seen[0].can_edit_tracks);

        // Their opt-out hides it for them only and leaves `public` intact
        // (`DEV-18`).
        store.leave(list.id, 2).await.unwrap();
        assert!(store.list_for(2, false).await.unwrap().is_empty());
        assert_eq!(
            store.get(list.id).await.unwrap().unwrap().visibility,
            "public"
        );
        assert_eq!(store.list_for(1, false).await.unwrap().len(), 1);

        // A profile created afterwards still sees it — the state was never
        // rewritten into an enumerated share list.
        assert_eq!(store.list_for(3, false).await.unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }

    #[tokio::test]
    async fn sharing_grants_a_role_and_respects_the_owner() {
        let (store, dir) = store("share").await;
        let list = store.create(1, "Mix", true, "").await.unwrap().unwrap();
        store
            .set_visibility(list.id, "shared", &[2, 3], &[3])
            .await
            .unwrap();

        assert_eq!(
            store.role_of(list.id, 1).await.unwrap().as_deref(),
            Some("owner")
        );
        assert_eq!(
            store.role_of(list.id, 2).await.unwrap().as_deref(),
            Some("viewer")
        );
        assert_eq!(
            store.role_of(list.id, 3).await.unwrap().as_deref(),
            Some("editor")
        );
        assert!(store.role_of(list.id, 9).await.unwrap().is_none());
        // The owner's listing reads both lists back (`API-09-13`).
        assert_eq!(store.shares(list.id).await.unwrap(), (vec![2, 3], vec![3]));

        let editor = store
            .list_for(3, false)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.playlist.id == list.id)
            .unwrap();
        assert!(editor.shared_with_me && editor.can_edit_tracks && !editor.mine);

        let viewer = store
            .list_for(2, false)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.playlist.id == list.id)
            .unwrap();
        assert!(viewer.shared_with_me && !viewer.can_edit_tracks);

        // Re-sharing clears an earlier leave, so a leave is not a blacklist.
        store.leave(list.id, 2).await.unwrap();
        assert!(
            store
                .list_for(2, false)
                .await
                .unwrap()
                .iter()
                .all(|r| r.playlist.id != list.id)
        );
        store
            .set_visibility(list.id, "shared", &[2], &[])
            .await
            .unwrap();
        assert!(
            store
                .list_for(2, false)
                .await
                .unwrap()
                .iter()
                .any(|r| r.playlist.id == list.id)
        );
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }

    #[tokio::test]
    async fn tracks_round_trip_and_delete_removes_no_audio() {
        let (store, dir) = store("tracks").await;
        let list = store.create(1, "Order", true, "").await.unwrap().unwrap();
        let tracks = vec![
            PlaylistTrack {
                file: "a.mp3".into(),
                content_key: "ka".into(),
            },
            PlaylistTrack {
                file: "b.mp3".into(),
                content_key: "kb".into(),
            },
        ];
        store.set_tracks(list.id, &tracks).await.unwrap();
        assert_eq!(store.track_count(list.id).await.unwrap(), 2);
        assert_eq!(store.tracks(list.id).await.unwrap(), tracks);

        assert!(store.delete(list.id).await.unwrap());
        assert!(store.get(list.id).await.unwrap().is_none());
        assert_eq!(store.track_count(list.id).await.unwrap(), 0);
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }

    #[tokio::test]
    async fn favorites_are_per_viewer() {
        let (store, dir) = store("fav").await;
        let list = store.create(1, "Fav", true, "").await.unwrap().unwrap();
        assert!(!store.is_favorite(2, list.id).await.unwrap());
        store.set_favorite(2, list.id, true).await.unwrap();
        assert!(store.is_favorite(2, list.id).await.unwrap());
        assert!(!store.is_favorite(3, list.id).await.unwrap());
        store.set_favorite(2, list.id, false).await.unwrap();
        assert!(!store.is_favorite(2, list.id).await.unwrap());
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }

    #[tokio::test]
    async fn the_catalog_follows_a_content_key_move() {
        let (store, dir) = store("catalog-move").await;
        let list = store.create(1, "My List", true, "").await.unwrap().unwrap();
        store
            .set_tracks(
                list.id,
                &[PlaylistTrack {
                    file: "Playlist/Artist - Song.mp3".into(),
                    content_key: "ck-song".into(),
                }],
            )
            .await
            .unwrap();

        // Every catalog row carries its playlist's name.
        let rows = store.all_track_rows().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].playlist_name, "My List");
        assert_eq!(rows[0].file, "Playlist/Artist - Song.mp3");
        assert_eq!(rows[0].content_key, "ck-song");

        // The file moves (same content key): the row follows and names the
        // playlist that changed.
        let names = store
            .update_filename_by_content_key("ck-song", "Artist/Artist - Song.mp3")
            .await
            .unwrap();
        assert_eq!(names, vec!["My List".to_string()]);
        assert_eq!(
            store.tracks(list.id).await.unwrap()[0].file,
            "Artist/Artist - Song.mp3"
        );
        // A second pass is a no-op (nothing differs any more).
        assert!(
            store
                .update_filename_by_content_key("ck-song", "Artist/Artist - Song.mp3")
                .await
                .unwrap()
                .is_empty()
        );
        // A backslash path normalizes to forward slashes, like the reader.
        assert_eq!(
            store.tracks_for_name("My List").await.unwrap()[0].file,
            "Artist/Artist - Song.mp3"
        );
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }

    #[tokio::test]
    async fn a_stale_catalog_row_is_pruned_and_a_missing_key_backfilled() {
        let (store, dir) = store("catalog-prune").await;
        let list = store.create(1, "List", true, "").await.unwrap().unwrap();
        store
            .set_tracks(
                list.id,
                &[PlaylistTrack {
                    file: "gone.mp3".into(),
                    content_key: "ck-gone".into(),
                }],
            )
            .await
            .unwrap();

        assert!(store.remove_track(list.id, "gone.mp3").await.unwrap());
        assert!(!store.remove_track(list.id, "gone.mp3").await.unwrap());
        assert!(store.tracks(list.id).await.unwrap().is_empty());

        // Setting a key only fills a blank one, never rewrites a set one.
        store
            .set_tracks(
                list.id,
                &[PlaylistTrack {
                    file: "kept.mp3".into(),
                    content_key: String::new(),
                }],
            )
            .await
            .unwrap();
        assert!(
            store
                .set_content_key(list.id, "kept.mp3", "ck-1")
                .await
                .unwrap()
        );
        assert!(
            !store
                .set_content_key(list.id, "kept.mp3", "ck-2")
                .await
                .unwrap()
        );
        assert_eq!(store.tracks(list.id).await.unwrap()[0].content_key, "ck-1");
        let _ = std::fs::remove_dir_all(Path::new(&dir));
    }
}
