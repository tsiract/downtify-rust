//! The editions found for each library album, kept between Doctor checks.
//!
//! The Rust home of `downtify/library/album_editions.py`. **Incomplete albums**
//! in the Doctor (issue #724) looks every library album up on Deezer or YouTube
//! Music (`downtify::library::album_completion::find_editions`); one-song albums
//! from imported playlists can make that thousands of lookups. What a lookup
//! found — each edition with its track list — is kept here per album (by its
//! album artist and title, see `kept_key` in the engine), so the next check only
//! looks up albums that are new or whose answer has expired:
//!
//! * an album a catalogue lists for [`FOUND_DAYS`], since a released album's
//!   track list rarely changes;
//! * "no catalogue lists it" for [`NOT_FOUND_DAYS`], so it is asked again
//!   sooner (catalogues grow);
//! * an answer that came back incomplete (Deezer unreachable, an edition that
//!   couldn't be read) is never kept;
//! * an answer kept before a Deezer album was read past the 25 tracks its own
//!   answer embeds ([`READING`] 2) is looked up again when it holds a Deezer
//!   edition of exactly 25 tracks: as likely the start of a longer album as a
//!   whole one.
//!
//! Each row also says how many of the matching editions were read
//! (`candidates`) and whether there were more (`more`): a check reads fewer
//! editions than **Complete album** does, and the dialog looks the album up
//! again rather than show fewer editions than it would.
//!
//! At most [`MAX_ALBUMS`] albums are kept, the oldest answers going first; the
//! editions are stored as compressed JSON without the songs' expiring preview
//! links (base64 + zlib, the same encoding the legacy build wrote).
//!
//! On PostgreSQL migration `0007` created the same table; on SQLite
//! [`AlbumEditions::ensure_schema`] creates it.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde_json::{Value as Json, json};

use crate::backend::Backend;
use crate::conn::{Conn, Value};
use crate::error::{DbError, Result};
use crate::group::StoreGroup;
use crate::pool::Db;
use crate::time;

/// How long the editions of an album a catalogue lists are kept.
pub const FOUND_DAYS: i64 = 30;
/// How long "no catalogue lists this album" is kept.
pub const NOT_FOUND_DAYS: i64 = 7;
/// Most albums kept; the oldest answers go first.
pub const MAX_ALBUMS: i64 = 20_000;
/// Song fields not worth keeping: Deezer's preview links expire.
const DROPPED_FIELDS: [&str; 1] = ["preview_url"];
/// Albums saved between two checks of the size bound.
const PRUNE_EVERY: i64 = 200;
/// Which reading of the catalogues an edition was kept by, stamped on it
/// (`reading`; none on the first). 2 reads a Deezer album past the tracks its
/// own answer embeds.
pub const READING: i64 = 2;
/// The first reading that kept every Deezer album whole, and how many tracks
/// the ones before it kept at most.
const WHOLE_DEEZER_ALBUMS: i64 = 2;
const DEEZER_EMBEDDED_TRACKS: usize = 25;

/// Seconds in a day.
const DAY: i64 = 86_400;

/// SQLite schema for the `album_editions` table (library group).
pub const SQLITE_ALBUM_EDITIONS_DDL: &str = "
CREATE TABLE IF NOT EXISTS album_editions (
    album_key TEXT PRIMARY KEY,
    artist TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    checked_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    candidates INTEGER NOT NULL,
    more INTEGER NOT NULL,
    editions TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_album_editions_checked
    ON album_editions (checked_at);
";

/// The `album_editions` table of `downtify_library.db`.
///
/// The editions are a JSON array of edition objects (`source`, `id`, `url`,
/// `title`, `artist`, `year`, `cover_url`, `release_type`, `track_count`,
/// `tracks`), packed as base64 + zlib JSON with each edition stamped
/// `reading: 2` and every track's expiring `preview_url` dropped.
#[derive(Clone)]
pub struct AlbumEditions {
    db: Db,
    max_albums: i64,
    /// How many saves since the last prune of the size bound.
    saved: Arc<AtomicI64>,
}

impl AlbumEditions {
    /// Build the store over the shared persistence handle.
    pub fn new(db: Db) -> Self {
        AlbumEditions {
            db,
            max_albums: MAX_ALBUMS,
            saved: Arc::new(AtomicI64::new(0)),
        }
    }

    /// The `library` group connection.
    async fn conn(&self) -> Result<Conn> {
        self.db.conn(StoreGroup::Library).await
    }

    /// Create the schema on the file backend (PostgreSQL gets it from the
    /// migration runner).
    pub async fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn().await?;
        if conn.backend() == Backend::Sqlite {
            conn.execute_script(SQLITE_ALBUM_EDITIONS_DDL).await?;
        }
        Ok(())
    }

    /// The editions kept for album `key` (`[]`: no catalogue lists it), or
    /// `None` when there is no answer still good for a lookup that reads
    /// `candidates` editions (`album_editions.AlbumEditions.get`).
    ///
    /// A read or decode failure logs and answers `None`, like the legacy build
    /// (a corrupt row must never break a lookup).
    pub async fn get(&self, key: &str, candidates: i64) -> Result<Option<Vec<Json>>> {
        if key.is_empty() {
            return Ok(None);
        }
        let result = self.read(key, candidates).await;
        match result {
            Ok(value) => Ok(value),
            Err(err) => {
                tracing::warn!(%err, key, "album editions: reading the kept answer failed");
                Ok(None)
            }
        }
    }

    /// [`get`](Self::get) without the swallow: the caller sees the failure.
    async fn read(&self, key: &str, candidates: i64) -> Result<Option<Vec<Json>>> {
        let row = self
            .conn()
            .await?
            .fetch_optional(
                "SELECT expires_at, candidates, more, editions \
                 FROM album_editions WHERE album_key = ?",
                &[Value::text(key)],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if row.i64("expires_at")? <= time::now_unix() {
            return Ok(None);
        }
        if row.i64("more")? != 0 && row.i64("candidates")? < candidates {
            // Fewer editions read than this lookup would.
            return Ok(None);
        }
        let editions = unpack(&row.text("editions")?)?;
        if editions.iter().any(cut_short) {
            return Ok(None);
        }
        Ok(Some(
            editions
                .into_iter()
                .map(|edition| match edition {
                    Json::Object(mut map) => {
                        map.remove("reading");
                        Json::Object(map)
                    }
                    other => other,
                })
                .collect(),
        ))
    }

    /// Keep the complete answer of a lookup of album `key`
    /// (`album_editions.AlbumEditions.put`).
    ///
    /// A save failure logs and is otherwise ignored, like the legacy build.
    pub async fn put(
        &self,
        key: &str,
        editions: &[Json],
        candidates: i64,
        more: bool,
        artist: &str,
        title: &str,
    ) -> Result<()> {
        if key.is_empty() {
            return Ok(());
        }
        let result = self
            .write(key, editions, candidates, more, artist, title)
            .await;
        match result {
            Ok(()) => Ok(()),
            Err(err) => {
                tracing::warn!(%err, key, "album editions: saving the answer failed");
                Ok(())
            }
        }
    }

    /// [`put`](Self::put) without the swallow; also the prune of the size bound.
    async fn write(
        &self,
        key: &str,
        editions: &[Json],
        candidates: i64,
        more: bool,
        artist: &str,
        title: &str,
    ) -> Result<()> {
        let now = time::now_unix();
        let days = if editions.is_empty() {
            NOT_FOUND_DAYS
        } else {
            FOUND_DAYS
        };
        self.conn()
            .await?
            .execute(
                "INSERT INTO album_editions (album_key, artist, title, checked_at, \
                 expires_at, candidates, more, editions) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(album_key) DO UPDATE SET \
                 artist = excluded.artist, title = excluded.title, \
                 checked_at = excluded.checked_at, \
                 expires_at = excluded.expires_at, \
                 candidates = excluded.candidates, \
                 more = excluded.more, editions = excluded.editions",
                &[
                    Value::text(key),
                    Value::text(truncate(artist, 500)),
                    Value::text(truncate(title, 500)),
                    Value::int(now),
                    Value::int(now + days * DAY),
                    Value::int(candidates),
                    Value::int(if more { 1 } else { 0 }),
                    Value::text(pack(editions)?),
                ],
            )
            .await?;
        let saved = self.saved.fetch_add(1, Ordering::Relaxed) + 1;
        if saved % PRUNE_EVERY == 0 {
            self.prune().await?;
        }
        Ok(())
    }

    /// Drop expired answers, then the oldest beyond [`Self::max_albums`];
    /// returns how many went (`album_editions.AlbumEditions.prune`).
    pub async fn prune(&self) -> Result<i64> {
        let conn = self.conn().await?;
        let mut gone = conn
            .execute(
                "DELETE FROM album_editions WHERE expires_at <= ?",
                &[Value::int(time::now_unix())],
            )
            .await? as i64;
        let count = conn
            .fetch_optional("SELECT COUNT(*) AS n FROM album_editions", &[])
            .await?
            .map(|row| row.i64("n"))
            .transpose()?
            .unwrap_or(0);
        let extra = count - self.max_albums;
        if extra > 0 {
            gone += conn
                .execute(
                    "DELETE FROM album_editions WHERE album_key IN \
                     (SELECT album_key FROM album_editions \
                     ORDER BY checked_at, album_key LIMIT ?)",
                    &[Value::int(extra)],
                )
                .await? as i64;
        }
        Ok(gone.max(0))
    }

    /// How many answers are kept (`album_editions.AlbumEditions.count`).
    pub async fn count(&self) -> Result<i64> {
        Ok(self
            .conn()
            .await?
            .fetch_optional("SELECT COUNT(*) AS n FROM album_editions", &[])
            .await?
            .map(|row| row.i64("n"))
            .transpose()?
            .unwrap_or(0))
    }

    /// Forget album `key`'s answer, or every answer when `key` is empty;
    /// returns how many went (`album_editions.AlbumEditions.forget`).
    pub async fn forget(&self, key: &str) -> Result<i64> {
        let conn = self.conn().await?;
        let affected = if key.is_empty() {
            conn.execute("DELETE FROM album_editions", &[]).await?
        } else {
            conn.execute(
                "DELETE FROM album_editions WHERE album_key = ?",
                &[Value::text(key)],
            )
            .await?
        };
        Ok(affected as i64)
    }
}

/// Whether *edition* may be the first tracks of a longer album: a Deezer one of
/// exactly as many as its answer embeds, kept before Downtify read on from
/// there (`album_editions._cut_short`).
fn cut_short(edition: &Json) -> bool {
    let reading = edition.get("reading").and_then(Json::as_i64).unwrap_or(1);
    let source = edition.get("source").and_then(Json::as_str).unwrap_or("");
    let tracks = edition
        .get("tracks")
        .and_then(Json::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    reading < WHOLE_DEEZER_ALBUMS && source == "deezer" && tracks == DEEZER_EMBEDDED_TRACKS
}

/// Python `str(value)[:limit]`, by **characters** (not bytes).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Compress the editions for storage: each stamped `reading: 2`, every track's
/// `preview_url` dropped, the whole as base64 of zlib-compressed compact JSON
/// (`album_editions._pack`).
fn pack(editions: &[Json]) -> Result<String> {
    let slim: Vec<Json> = editions
        .iter()
        .map(|edition| {
            let mut map = edition.as_object().cloned().unwrap_or_default();
            map.insert("reading".to_string(), json!(READING));
            let tracks: Vec<Json> = map
                .get("tracks")
                .and_then(Json::as_array)
                .map(|tracks| {
                    tracks
                        .iter()
                        .filter(|track| track.is_object())
                        .map(|track| {
                            let mut track = track.as_object().cloned().unwrap_or_default();
                            for field in DROPPED_FIELDS {
                                track.remove(field);
                            }
                            Json::Object(track)
                        })
                        .collect()
                })
                .unwrap_or_default();
            map.insert("tracks".to_string(), Json::Array(tracks));
            Json::Object(map)
        })
        .collect();
    let raw = serde_json::to_string(&Json::Array(slim))
        .map_err(|err| DbError::message(format!("album editions: encoding failed: {err}")))?;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    std::io::Write::write_all(&mut encoder, raw.as_bytes())
        .map_err(|err| DbError::message(format!("album editions: packing failed: {err}")))?;
    let compressed = encoder
        .finish()
        .map_err(|err| DbError::message(format!("album editions: packing failed: {err}")))?;
    Ok(BASE64.encode(compressed))
}

/// Read back what [`pack`] wrote (`album_editions._unpack`).
fn unpack(text: &str) -> Result<Vec<Json>> {
    let compressed = BASE64
        .decode(text)
        .map_err(|err| DbError::message(format!("album editions: bad base64: {err}")))?;
    let mut raw = String::new();
    std::io::Read::read_to_string(&mut ZlibDecoder::new(&compressed[..]), &mut raw)
        .map_err(|err| DbError::message(format!("album editions: unpacking failed: {err}")))?;
    let value: Json = serde_json::from_str(&raw)
        .map_err(|err| DbError::message(format!("album editions: bad JSON: {err}")))?;
    Ok(match value {
        Json::Array(items) => items.into_iter().filter(|item| item.is_object()).collect(),
        _ => Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DatabaseSettings;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-album-editions-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn store(tag: &str) -> (AlbumEditions, PathBuf) {
        let dir = temp_dir(tag);
        let db = Db::new(DatabaseSettings::sqlite_default(dir.clone()));
        let store = AlbumEditions::new(db);
        store.ensure_schema().await.unwrap();
        (store, dir)
    }

    fn edition(tracks: usize) -> Json {
        let list: Vec<Json> = (0..tracks)
            .map(|n| json!({"name": format!("T{n}"), "artists": ["A"]}))
            .collect();
        json!({
            "source": "deezer",
            "id": "1",
            "url": "u",
            "title": "Album",
            "artist": "A",
            "year": "2020",
            "cover_url": "c",
            "release_type": "Album",
            "track_count": tracks,
            "tracks": list,
        })
    }

    #[test]
    fn pack_stamps_the_reading_and_drops_preview_links() {
        let editions = vec![json!({
            "source": "deezer",
            "id": "1",
            "title": "Album",
            "tracks": [{"name": "T", "preview_url": "http://x", "album_name": "Album"}],
        })];
        let text = pack(&editions).unwrap();
        let back = unpack(&text).unwrap();
        assert_eq!(back[0]["reading"], json!(READING));
        assert_eq!(back[0]["tracks"][0].get("preview_url"), None);
        assert_eq!(back[0]["tracks"][0]["album_name"], json!("Album"));
    }

    #[tokio::test]
    async fn a_saved_answer_round_trips_without_the_reading_stamp() {
        let (store, dir) = store("round-trip").await;
        store
            .put("k", &[edition(3)], 5, false, "A", "Album")
            .await
            .unwrap();
        let kept = store.get("k", 5).await.unwrap().expect("an answer");
        assert_eq!(kept[0]["track_count"], json!(3));
        assert_eq!(kept[0].get("reading"), None);
        assert_eq!(store.count().await.unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_fewer_read_answer_is_refused_for_a_wider_lookup() {
        let (store, dir) = store("fewer").await;
        // The scan read 3 and there were more; the dialog reads 5.
        store
            .put("k", &[edition(3)], 3, true, "A", "Album")
            .await
            .unwrap();
        assert!(store.get("k", 5).await.unwrap().is_none());
        assert!(store.get("k", 3).await.unwrap().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_cut_short_deezer_edition_is_refused() {
        // A 25-track Deezer edition with no `reading` stamp (kept before the
        // stamp existed) may be the first tracks of a longer album: refused.
        let mut old = edition(25);
        assert!(cut_short(&old));
        // A 25-track Deezer edition kept by the current reading is whole.
        old["reading"] = json!(READING);
        assert!(!cut_short(&old));
        // A non-Deezer 25-track edition is never cut short.
        let mut youtube = edition(25);
        youtube["source"] = json!("youtube");
        assert!(!cut_short(&youtube));
        // A saved answer is stamped, so it round-trips as whole.
        let (store, dir) = store("cut-short").await;
        store
            .put("k", &[edition(25)], 5, false, "A", "Album")
            .await
            .unwrap();
        assert!(store.get("k", 5).await.unwrap().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_empty_answer_is_kept_for_the_not_found_window() {
        let (store, dir) = store("empty").await;
        store.put("k", &[], 5, false, "A", "Album").await.unwrap();
        let kept = store.get("k", 5).await.unwrap().expect("an answer");
        assert!(kept.is_empty());
        assert_eq!(store.forget("k").await.unwrap(), 1);
        assert_eq!(store.count().await.unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
