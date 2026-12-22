# Library Store

> **Purpose.** Specify the `DATA-01` store: the record of what exists on disk, who
> owns it, which playlists and queue reference it, and everything derived from it
> (metadata caches, gameplay history, upgrade state, podcasts, Subsonic annotations).
> Two halves: the **capability layer** (what the library store must hold and the rules
> that decide identity, ownership and lifecycle) and the **technology record** (one
> SQLite file — `downtify_library.db` — or its tables inside the single PostgreSQL
> schema, with every table and its evidence).

## Scope

- In scope: all tables in the **library group** (see
  `00-persistence-abstraction-and-backend-choice.md` §Groups) plus the one
  cross-referenced counter table (`traffic_counters`, documented in
  `03-auth-and-activity-stores.md`).
- Out of scope: the monitor store (`02-…`), auth/activity stores (`03-…`), settings
  and non-relational state (`04-…`). Key/cross-store invariants live in
  `05-cross-store-invariants-and-migration.md`.
- Classification: **observed** unless labelled otherwise.

## Body

### DATA-01 — Library store (the responsibility)

**Capability layer.** The library store MUST hold, with stable identity across file
moves:

1. the **catalogue** of files on disk and their cached metadata;
2. **playlist** definitions and membership, including shares, follows, editors,
   favourites, hidden songs and import batches;
3. the **download queue and log** (what is pending, what failed, the persisted queue
   state, how each download ended);
4. **ownership, visibility and quota** per user, and the recoverable **trash**;
5. **upgrade** runs/jobs and audio-replacement receipts;
6. **likes** and automatic/administrative marks;
7. **podcasts** and **play history**;
8. per-user **Subsonic** annotations (stars, ratings) and saved play queues.

**Technology record.** One SQLite file `downtify_library.db` (group `library`), or
the same tables in the single PostgreSQL schema. Schema modules
`downtify/core/db/migrations/schema/library_a.py` and `library_b.py` mirror the final
SQLite shape; each store creates its own SQLite tables in `_init_db` and relies on the
migration runner on PostgreSQL. Evidence: `downtify/core/db/config.py:22-29`,
`downtify/core/db/migrations/schema/library_a.py`, `library_b.py`.

### Table register

| Sub-id | Area | Tables | Evidence |
| --- | --- | --- | --- |
| `DATA-01-1` | Catalogue & identity | `library_tracks`, `navidrome_tracks`, `library_metadata`, `library_listing`, `file_providers`, `file_download_sources`, `rejected_sources`, `hand_replaced_files`, `loudness_measurements`, `loudness_jobs`, `album_editions`, `lyrics_lookups` | `schema/library_a.py:139-283`, `library_b.py:46`, `versions/0002_download_sources.py:12-27`, `versions/0011_album_editions.py` |
| `DATA-01-2` | Playlists & membership | `playlists`, `manual_playlist_owners`, `playlist_tracks`, `playlist_shares`, `playlist_share_users`, `playlist_follows`, `playlist_editors`, `playlist_display_names`, `playlist_favorites`, `playlist_hidden_songs`, `playlist_batches`, `external_playlist_imports`, `spotify_playlist_cache`, `spotify_playlist_tracks`, `spotify_track_cache`, `saved_links` | `schema/library_a.py:11-136`, `library_b.py:16-43`, `versions/0008_saved_links.py` |
| `DATA-01-3` | Download queue & log | `pending_downloads`, `failed_downloads`, `download_queue_state`, `download_log` | `schema/library_a.py:239-311` |
| `DATA-01-4` | Ownership, visibility, quota & trash | `track_owners`, `hidden_library_items`, `user_storage_quotas`, `user_folders`, `library_trash`, `library_trash_blocks`, `library_trash_meta` | `schema/library_b.py:71-212`, `versions/0005_storage_quotas.py:12`, `versions/0013_user_folders.py:12` |
| `DATA-01-5` | Upgrade & audio replacement | `library_upgrade_runs`, `library_upgrade_jobs`, `library_upgrade_checks`, `library_audio_replacements`, `library_audio_sync_aliases`, `youtube_upgrade_files`, `youtube_upgrade_state` | `schema/library_b.py:302-375`, `versions/0010_youtube_upgrade.py:12-29` |
| `DATA-01-6` | Likes & marks | `liked_tracks`, `album_compilation_marks` | `schema/library_b.py:54-119` |
| `DATA-01-7` | Podcasts & play history | `podcast_shows`, `podcast_episodes`, `podcast_playback`, `play_history` | `schema/library_b.py:120-169`, `versions/0009_play_history.py:14` |
| `DATA-01-8` | Discover cache | `discover_listens`, `discover_plays`, `discover_blocked`, `discover_search`, `discover_related`, `discover_deezer`, `discover_album_map` | `schema/library_b.py:243-301` |
| `DATA-01-9` | Music videos | `music_videos`, `music_video_finds` | `versions/0007_music_videos.py:12`, `versions/0017_music_video_finds.py:13` |
| `DATA-01-10` | Library sync, usage & source misses | `sync_tracks`, `sync_meta`, `library_usage_snapshots`, `slskd_misses` | `schema/library_b.py:213-242`, `schema/library_a.py:253-264`, `versions/0004_slskd_misses.py:13` |
| `DATA-01-11` | Subsonic annotations & queues | `subsonic_annotations`, `subsonic_play_queues` | `versions/0014_subsonic.py:28-45`, `downtify/subsonic/store.py:56-75` |
| `DATA-01-12` | Cross-referenced counter | `traffic_counters` (library group) | `downtify/auth/traffic.py:41-81` |

### DATA-01-1 — Catalogue and identity

The catalogue maps a **content key** to a filename and caches per-file metadata and
provenance.

- `library_tracks` keys on `spotify_track_id` and stores `filename`, `content_key`,
  `registered_at`; a partial index on `content_key`. Evidence:
  `schema/library_a.py:137-150`, `downtify/library/track_index.py:86`.
- `library_metadata` keys on `content_key` and caches tags and file facts
  (`file_mtime_ns`, `file_size`, `meta_version`, …). Evidence:
  `schema/library_a.py:170-203`.
- `library_listing` caches a whole rendered listing keyed by a `cache_key` with a
  `fingerprint` and JSON blobs. Evidence: `schema/library_a.py:204-215`,
  `downtify/library/listing_store.py:37`.
- `file_providers` keys on `content_key` (which provider fetched the file);
  `file_download_sources` keys on `file` (per-file upload + track keys) and
  `rejected_sources` keys on `(track_key, source)`. Evidence:
  `schema/library_a.py:224-237`, `versions/0002_download_sources.py:12-27`,
  `downtify/downloads/file_providers.py`, `downtify/downloads/download_sources.py`.
- `navidrome_tracks` keys on `content_key` with a Navidrome song id and filename
  indexes. Evidence: `schema/library_a.py:151-169`.
- `hand_replaced_files` keys on `file` (admin replaced audio by hand). Evidence:
  `schema/library_a.py:216-223`, `downtify/upgrade/hand_replaced.py:51`.
- `loudness_measurements`/`loudness_jobs` key on `file`. Evidence:
  `schema/library_a.py:265-283`, `downtify/tagging/loudness.py:272`.
- `album_editions` keys on `album_key`, with `checked_at`/`expires_at` (kept for
  weeks). Evidence: `downtify/library/album_editions.py:122-137`,
  `versions/0011_album_editions.py`.
- `lyrics_lookups` keys on `(song_key, provider)` (which provider found lyrics).
  Evidence: `schema/library_b.py:44-53`, `downtify/tagging/lyrics_cache.py:85`.

**Identity note (load-bearing).** `library_tracks` is keyed by **content key**, not by
path. A path move MUST NOT create a duplicate row. Evidence:
`schema/library_a.py:145-150` (index on `content_key`), `RULE-INV-1..3`, `CAP-06`
(cross-link `../functional-capabilities.md`).

### DATA-01-2 — Playlists and membership

- `playlists` keys on `name` with `spotify_id`, `updated_at`, `user_id`;
  `playlist_tracks` keys on `(playlist_name, track_spotify_id)` and cascades on
  playlist delete, with a partial index on `content_key`. Evidence:
  `schema/library_a.py:11-42`.
- `manual_playlist_owners` (by `name_key`), `playlist_shares` (`name_key` →
  visibility), `playlist_share_users`, `playlist_follows`, `playlist_editors`,
  `playlist_favorites`, `playlist_display_names`. Evidence:
  `schema/library_a.py:19-84`, `downtify/playlists/shares.py:96-136`.
- `playlist_hidden_songs` keys on `(name_key, item_key)` with an identity `id` (order
  by `hidden_at DESC, rowid DESC`). Evidence: `schema/library_a.py:85-106`.
- `playlist_batches` tracks an import batch (`status`, counts, timestamps). Evidence:
  `schema/library_a.py:107-126`, `downtify/playlists/batches.py:58`.
- `external_playlist_imports` keys on `(user_id, source_id)` + revision. Evidence:
  `schema/library_a.py:127-136`, `downtify/playlists/external.py:174`.
- `spotify_playlist_cache`, `spotify_playlist_tracks`, `spotify_track_cache`: the
  Spotify metadata cache (JSON blobs). Evidence: `schema/library_b.py:16-43`.
- `saved_links` keys on `(user_id, url)` (a saved playlist/album link to stream).
  Evidence: `versions/0008_saved_links.py:13-24`, `downtify/playlists/saved_links.py`.

### DATA-01-3 — Download queue and log

- `pending_downloads` (identity `seq`; unique `song_id`; `options`/`user_ids` JSON),
  `failed_downloads` (added by migration 0006; same shape plus `message`,
  `failed_at`), and `download_queue_state` (a key/value row holding the pause switch
  etc.). Evidence: `schema/library_a.py:284-311`,
  `versions/0006_failed_downloads.py:12`.
- `download_log` (identity `id`; `at`, `outcome`, `provider`, `bytes`, `filename`).
  Evidence: `schema/library_a.py:238-252`, `downtify/downloads/log.py`.

**Bounded size.** The queue restores unfinished jobs (up to a bounded count) on the
next start; the restore order is part of startup resumability (cross-link
`../deployment-architecture.md` §Startup). Evidence: `../deployment-architecture.md:332-336`.

### DATA-01-4 — Ownership, visibility, quota and trash

- `track_owners` keys on `(content_key, user_id)` with an identity `id` (order by
  `added_at, rowid`) and indexes on `user_id`/`stored_path`. Evidence:
  `schema/library_b.py:70-88`, `downtify/library/track_owners.py:109`.
- `hidden_library_items` keys on `(kind, item_key)` with an identity `id`. Evidence:
  `schema/library_b.py:89-106`, `downtify/library/visibility.py:153`.
- `user_storage_quotas` keys on `user_id` → `quota_bytes`. Evidence:
  `versions/0005_storage_quotas.py:12`, `downtify/auth/storage_quota.py:176-182`.
- `user_folders` keys on `user_id` → unique `folder` (per-account download folder).
  Evidence: `versions/0013_user_folders.py:12`, `downtify/library/user_folders.py:138-143`.
- `library_trash` (recoverable deletion, keyed by `id`), `library_trash_blocks`,
  `library_trash_meta`. Evidence: `schema/library_b.py:170-212`,
  `downtify/library/trash.py:435-455`.
- `album_compilation_marks` keys on `(artist_key, album_key)` (admin compilation flag).
  Evidence: `schema/library_b.py:107-119`, `downtify/tagging/compilation.py:108`.

### DATA-01-5 — Library upgrade and audio replacement

- `library_upgrade_runs` (a scan/replace run), `library_upgrade_jobs` keys on
  `(run_id, stored_path)`, `library_upgrade_checks` keys on
  `(stored_path, category)`. Evidence: `schema/library_b.py:302-346`,
  `downtify/upgrade/store.py:106-160`.
- `library_audio_replacements` keys on `old_file` (a receipt: old/new file, keys,
  SHA values, new metadata, catalog, state); `library_audio_sync_aliases` keys on
  `track_id`. Evidence: `schema/library_b.py:347-375`,
  `downtify/upgrade/deemix_store.py:67-90`.
- `youtube_upgrade_files` keys on `file` (status, reason, real kbps, replacement file,
  the rules that produced it); `youtube_upgrade_state` is a single-row running/
  nightly state. Evidence: `downtify/upgrade/youtube_store.py:97-138`,
  `versions/0010_youtube_upgrade.py:12-29`.

### DATA-01-6 — Likes and marks

- `liked_tracks` keys on `(user_id, stored_path)` with `content_key`, `liked_at` and
  an identity `id`. Evidence: `schema/library_b.py:54-68`,
  `downtify/playlists/likes.py`.
- `album_compilation_marks` (see `DATA-01-4`).

### DATA-01-7 — Podcasts and play history

- `podcast_shows` (unique `(feed_url, user_id)`), `podcast_episodes` (cascade on show
  delete; unique `(show_id, guid)`), `podcast_playback` (per-user position; keys on
  `(episode_id, user_id)`). Evidence: `schema/library_b.py:120-169`,
  `downtify/player/podcasts.py:825-870`.
- `play_history` keys on `(user_id, play_id)` with genre/keys columns and an index on
  `(user_id, played_at)`. Evidence: `versions/0009_play_history.py:14`,
  `downtify/player/play_history.py:188-208`.

### DATA-01-8 — Discover cache

`discover_listens`, `discover_plays`, `discover_blocked`, `discover_search`,
`discover_related`, `discover_deezer`, `discover_album_map`: per-artist play counts,
play ids, blocked artists, cached search/related/Deezer/album-map results (JSON).
Evidence: `schema/library_b.py:243-301`, `downtify/discovery/discover.py:262-267`.

### DATA-01-9 — Music videos

- `music_videos` keys on `file` → `video`, `video_id`, `added_at`, `crop`.
  Evidence: `versions/0007_music_videos.py:12-19`.
- `music_video_finds` keys on `file` (a video a library-upgrade lookup found, waiting
  to be picked). Evidence: `versions/0017_music_video_finds.py:13-25`.

### DATA-01-10 — Library sync, usage and source misses

- `sync_tracks` keys on `track_id` with `row_json`/`row_hash`/`seq`/`deleted_at` and a
  unique partial index on `path`; `sync_meta` is a key/value store; a sequence
  `library_sync_seq` drives the mobile sync cursor. Evidence:
  `schema/library_b.py:213-242`, `downtify/library/sync.py:250-280`.
- `library_usage_snapshots` keys on `day` with byte/file counts and a JSON detail.
  Evidence: `schema/library_a.py:253-264`, `downtify/library/usage.py:756`.
- `slskd_misses` (identity `id`) records why slskd was not used. Evidence:
  `versions/0004_slskd_misses.py:13`, `downtify/sources/slskd_misses.py:47`.

### DATA-01-11 — Subsonic annotations and queues

- `subsonic_annotations` keys on `(user_id, kind, item_id)` (star timestamp + 0–5
  rating; a song's star is its like). Evidence: `versions/0014_subsonic.py:28-36`,
  `downtify/subsonic/store.py:56-65`.
- `subsonic_play_queues` keys on `user_id` (entries JSON, current, position).
  Evidence: `versions/0014_subsonic.py:38-45`, `downtify/subsonic/store.py:66-75`.

### DATA-01-12 — Cross-referenced counter

`traffic_counters` lives in the **library** group (`downtify_library.db`), not the
activity file, even though it is grouped with `activity` in the activity DDL module.
See `03-auth-and-activity-stores.md` `DATA-04-2`. Evidence:
`downtify/auth/traffic.py:53-81`, `schema/activity.py:4-8`.

## Compatibility & deviations

- **`traffic_counters` placement.** Defined in the activity schema module but written
  by `TrafficCounters` into the **library** database. A rebuild MUST keep the counters
  queryable where the rest of the per-user usage lives, or migrate them explicitly.
  Evidence: `downtify/auth/traffic.py:57`, `schema/activity.py:4-8`.
- **Identity-column additions.** Several PostgreSQL tables carry a synthetic
  `id` (`GENERATED BY DEFAULT AS IDENTITY`) purely to mirror SQLite's implicit
  `rowid`, used for insertion-order `ORDER BY`. Comments in the DDL flag each one;
  a rebuild MUST preserve insertion-order semantics where the SQLite store ordered by
  `rowid`. Evidence: `schema/library_a.py:85-102,107-122`,
  `schema/library_b.py:54-68,70-80,89-102`.
- **`library_upgrade_checks`** (`app_version`, artwork facts) is present in the store
  and library_b DDL and is not listed in the older summary; treat it as part of
  `DATA-01-5`. Evidence: `schema/library_b.py:337-346`, `downtify/upgrade/store.py:143`.
- **`failed_downloads`** was added by migration 0006 and is also created for new
  SQLite installs; `youtube_upgrade_state` likewise mirrors migration 0010. Evidence:
  `versions/0006_failed_downloads.py:12`, `versions/0010_youtube_upgrade.py:29`.

## Open questions

- **`Q-DATA01-1`** — Which tables are retention-bounded (trash, download log, watch
  events, usage snapshots)? Several have a `checked_at`/`expires` shape but the exact
  bound per table was not traced here.
- **`Q-DATA01-2`** — Is `library_sync_seq` monotonic across restarts and migrations,
  and must the rebuild carry the cursor exactly for mobile sync parity?
- **`Q-DATA01-3`** — Do `spotify_*` caches have a TTL or are they refreshed wholesale?

## Evidence index

| Ref | Evidence |
| --- | --- |
| Group mapping | `downtify/core/db/config.py:22-29` |
| Schema (A) | `downtify/core/db/migrations/schema/library_a.py:11-311` |
| Schema (B) | `downtify/core/db/migrations/schema/library_b.py:16-375` |
| Versioned tables | `downtify/core/db/migrations/versions/0002,0004,0005,0006,0007,0008,0009,0010,0011,0013,0014,0017` |
| Stores | `downtify/library/*`, `downtify/downloads/*`, `downtify/playlists/*`, `downtify/upgrade/*`, `downtify/player/*`, `downtify/subsonic/store.py`, `downtify/discovery/discover.py`, `downtify/sources/slskd_misses.py`, `downtify/tagging/*`, `downtify/auth/traffic.py`, `downtify/auth/storage_quota.py` |
| Docs | `docs/database.md:20-31` |
| Cross-links | `../functional-capabilities.md` (`RULE-INV-*`, `CAP-06`), `../deployment-architecture.md` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
