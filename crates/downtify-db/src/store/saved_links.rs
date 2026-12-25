//! The saved-links store (DATA-01, API-09-10…12): the playlist and album links
//! an account keeps to stream, per account.
//!
//! This is the Rust home of `downtify/playlists/saved_links.py`. A saved link
//! is a bookmark and nothing more: nothing is downloaded, no M3U or Navidrome
//! playlist is written, and the playlist catalog never hears of it. Each
//! account has its own list, private like favourite playlists, and deleting the
//! account deletes it ([`SavedLinks::remove_user`]).
//!
//! A link is stored under its **canonical** URL, rebuilt from the service, the
//! kind and the id the link parsers read off it, so the same playlist pasted
//! with a `?si=` tracking parameter, a locale segment or another host is saved
//! once. The canonicalisation itself lives in the HTTP layer
//! (`downtify_server::routes::saved_links`), which owns the link parsers; this
//! store only keeps and returns the rows.
//!
//! Every table lives in the `library` store group (`downtify_library.db`).

use crate::backend::Backend;
use crate::conn::{AnyRow, Value};
use crate::dialect::insertion_order_col;
use crate::error::Result;
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// The service a saved link points at: Spotify.
pub const SOURCE_SPOTIFY: &str = "spotify";
/// The service a saved link points at: YouTube Music.
pub const SOURCE_YOUTUBE: &str = "youtube";
/// The service a saved link points at: Deezer.
pub const SOURCE_DEEZER: &str = "deezer";

/// Saved links one account may keep (`MAX_SAVED_LINKS`).
pub const MAX_SAVED_LINKS: i64 = 500;
/// Longest name kept; longer ones are cut, they come from the service.
pub const MAX_NAME_LENGTH: usize = 200;
/// Longest cover URL kept; a longer one is dropped.
pub const MAX_COVER_LENGTH: usize = 2048;
/// Longest link read at all.
pub const MAX_URL_LENGTH: usize = 2048;

/// SQLite schema for the saved-links table (library group).
pub const SQLITE_SAVED_LINKS_DDL: &str = "
CREATE TABLE IF NOT EXISTS saved_links (
    user_id INTEGER NOT NULL,
    url TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    cover TEXT NOT NULL DEFAULT '',
    saved_at TEXT NOT NULL,
    PRIMARY KEY (user_id, url)
);
";

/// One saved link, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedLinkRow {
    /// The canonical link the row is stored under.
    pub url: String,
    /// The service: `spotify`, `youtube` or `deezer`.
    pub source: String,
    /// `playlist` or `album`.
    pub kind: String,
    /// The name the service gave it (best-effort).
    pub name: String,
    /// The cover URL the page may show (`''` when there is none).
    pub cover: String,
    /// When it was saved (UTC ISO-8601).
    pub saved_at: String,
}

/// The account already keeps [`MAX_SAVED_LINKS`] links (`SavedLinksFull`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedLinksFull;

/// `name` on one line, cut to [`MAX_NAME_LENGTH`] characters (`clean_name`).
pub fn clean_name(name: &str) -> String {
    let joined = name.split_whitespace().collect::<Vec<_>>().join(" ");
    joined
        .chars()
        .take(MAX_NAME_LENGTH)
        .collect::<String>()
        .trim()
        .to_string()
}

/// `cover` when it is an `https` image URL the page may show, else `''`
/// (`clean_cover`): no other scheme (`javascript:`, `data:`, plain `http`) is
/// ever stored, so none is ever rendered.
pub fn clean_cover(cover: &str) -> String {
    let text = cover.trim();
    if text.is_empty() || text.chars().count() > MAX_COVER_LENGTH {
        return String::new();
    }
    if text
        .chars()
        .any(|ch| ch.is_whitespace() || (ch as u32) < 32)
    {
        return String::new();
    }
    // `urlsplit(text).scheme == 'https'` (case-insensitive) with a host.
    let Some(prefix) = text.get(..8) else {
        return String::new();
    };
    if !prefix.eq_ignore_ascii_case("https://") {
        return String::new();
    }
    let authority = &text[8..];
    let host_end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let authority = &authority[..host_end];
    // Drop any userinfo, then any port, then check a host is left.
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() {
        return String::new();
    }
    text.to_string()
}

/// The saved-links store, over the [`StoreGroup::Library`] database.
#[derive(Clone)]
pub struct SavedLinks {
    db: Db,
}

impl SavedLinks {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        SavedLinks { db }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<crate::conn::Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend.
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_SAVED_LINKS_DDL).await?;
        }
        Ok(())
    }

    /// *user_id*'s saved links, the most recently saved first.
    pub async fn list(&self, user_id: i64) -> Result<Vec<SavedLinkRow>> {
        let order = insertion_order_col(self.db.backend());
        let sql = format!(
            "SELECT url, source, kind, name, cover, saved_at \
             FROM saved_links WHERE user_id = ? ORDER BY saved_at DESC, {order} DESC"
        );
        let rows = self
            .conn()
            .await?
            .fetch_all(&sql, &[Value::int(user_id)])
            .await?;
        rows.iter().map(row_to_link).collect()
    }

    /// The saved link stored under the canonical *url*, if any.
    pub async fn get(&self, user_id: i64, url: &str) -> Result<Option<SavedLinkRow>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT url, source, kind, name, cover, saved_at \
                 FROM saved_links WHERE user_id = ? AND url = ?",
                &[Value::int(user_id), Value::text(url)],
            )
            .await?;
        row.as_ref().map(row_to_link).transpose()
    }

    /// Save a link for *user_id*, or refresh the name and cover of the link
    /// already saved (it keeps its place in the list, so a second tap never
    /// moves it). Answers `None` for a **new** link once the account keeps
    /// [`MAX_SAVED_LINKS`] (`SavedLinksFull`).
    pub async fn save(
        &self,
        user_id: i64,
        url: &str,
        source: &str,
        kind: &str,
        name: &str,
        cover: &str,
    ) -> Result<Option<SavedLinkRow>> {
        let conn = self.conn().await?;
        let have = conn
            .fetch_optional(
                "SELECT 1 FROM saved_links WHERE user_id = ? AND url = ?",
                &[Value::int(user_id), Value::text(url)],
            )
            .await?;
        if have.is_none() {
            let count = conn
                .fetch_optional(
                    "SELECT COUNT(*) AS n FROM saved_links WHERE user_id = ?",
                    &[Value::int(user_id)],
                )
                .await?
                .map(|row| row.i64("n"))
                .transpose()?
                .unwrap_or(0);
            if count >= MAX_SAVED_LINKS {
                return Ok(None);
            }
        }
        conn.execute(
            "INSERT INTO saved_links \
             (user_id, url, source, kind, name, cover, saved_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (user_id, url) DO UPDATE SET \
             name = excluded.name, cover = excluded.cover",
            &[
                Value::int(user_id),
                Value::text(url),
                Value::text(source),
                Value::text(kind),
                Value::text(clean_name(name)),
                Value::text(clean_cover(cover)),
                Value::text(time::now_iso()),
            ],
        )
        .await?;
        self.get(user_id, url).await
    }

    /// Forget *user_id*'s link saved under *url*; whether there was one.
    pub async fn remove(&self, user_id: i64, url: &str) -> Result<bool> {
        let affected = self
            .conn()
            .await?
            .execute(
                "DELETE FROM saved_links WHERE user_id = ? AND url = ?",
                &[Value::int(user_id), Value::text(url)],
            )
            .await?;
        Ok(affected > 0)
    }

    /// A deleted account's saved links; how many went.
    pub async fn remove_user(&self, user_id: i64) -> Result<u64> {
        self.conn()
            .await?
            .execute(
                "DELETE FROM saved_links WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await
    }

    /// How many links *user_id* keeps.
    pub async fn count(&self, user_id: i64) -> Result<i64> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT COUNT(*) AS n FROM saved_links WHERE user_id = ?",
                &[Value::int(user_id)],
            )
            .await?;
        Ok(row.map(|row| row.i64("n")).transpose()?.unwrap_or(0))
    }
}

/// Read a `saved_links` row (`_link`).
fn row_to_link(row: &AnyRow) -> Result<SavedLinkRow> {
    Ok(SavedLinkRow {
        url: row.text("url")?,
        source: row.text("source")?,
        kind: row.text("kind")?,
        name: row.text("name")?,
        cover: row.text("cover")?,
        saved_at: row.text("saved_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;

    async fn store(tag: &str) -> (SavedLinks, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("downtify-links-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let store = SavedLinks::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn saving_is_idempotent_and_per_account() {
        let (store, dir) = store("save").await;
        let first = store
            .save(
                1,
                "https://open.spotify.com/playlist/abc",
                "spotify",
                "playlist",
                "Chill",
                "",
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.name, "Chill");
        assert_eq!(first.kind, "playlist");

        // Saving again refreshes the name, not a new row.
        let again = store
            .save(
                1,
                "https://open.spotify.com/playlist/abc",
                "spotify",
                "playlist",
                "Chill Vibes",
                "https://i.scdn.co/cover.jpg",
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.name, "Chill Vibes");
        assert_eq!(again.cover, "https://i.scdn.co/cover.jpg");
        assert_eq!(store.count(1).await.unwrap(), 1);

        // Another account's list is separate.
        store
            .save(
                2,
                "https://open.spotify.com/playlist/abc",
                "spotify",
                "playlist",
                "Mine",
                "",
            )
            .await
            .unwrap();
        assert_eq!(store.count(1).await.unwrap(), 1);
        assert_eq!(store.count(2).await.unwrap(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_link_can_be_fetched_and_removed() {
        let (store, dir) = store("get").await;
        let url = "https://open.spotify.com/album/xyz";
        assert!(store.get(1, url).await.unwrap().is_none());
        store
            .save(1, url, "spotify", "album", "Album", "")
            .await
            .unwrap();
        assert!(store.get(1, url).await.unwrap().is_some());
        assert!(store.remove(1, url).await.unwrap());
        assert!(!store.remove(1, url).await.unwrap());
        assert!(store.get(1, url).await.unwrap().is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_cap_refuses_a_new_link_but_refreshes_an_existing_one() {
        let (store, dir) = store("full").await;
        for index in 0..MAX_SAVED_LINKS {
            let url = format!("https://open.spotify.com/playlist/p{index}");
            assert!(
                store
                    .save(1, &url, "spotify", "playlist", "n", "")
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        // A brand new link is refused at the cap...
        assert!(
            store
                .save(
                    1,
                    "https://open.spotify.com/playlist/one-too-many",
                    "spotify",
                    "playlist",
                    "n",
                    "",
                )
                .await
                .unwrap()
                .is_none()
        );
        // ...but refreshing one already saved still works.
        assert!(
            store
                .save(
                    1,
                    "https://open.spotify.com/playlist/p0",
                    "spotify",
                    "playlist",
                    "renamed",
                    ""
                )
                .await
                .unwrap()
                .is_some()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_name_is_flattened_and_cut() {
        assert_eq!(clean_name("  Chill\n  Vibes  "), "Chill Vibes");
        assert_eq!(
            clean_name(&"x".repeat(300)).chars().count(),
            MAX_NAME_LENGTH
        );
    }

    #[test]
    fn a_cover_must_be_https_with_a_host() {
        assert_eq!(
            clean_cover("https://i.scdn.co/x.jpg"),
            "https://i.scdn.co/x.jpg"
        );
        assert_eq!(clean_cover("http://i.scdn.co/x.jpg"), "");
        assert_eq!(clean_cover("javascript:alert(1)"), "");
        assert_eq!(clean_cover("data:image/png;base64,AAAA"), "");
        assert_eq!(clean_cover("https://"), "");
        assert_eq!(clean_cover(""), "");
    }
}
