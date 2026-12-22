# Domain Model

Concepts, identifiers, relationships and invariants. Vendor-free where a responsibility
name suffices; the concrete carrier is named only as evidence.

## Core concepts

| Concept | Definition | Identity | Evidence |
| --- | --- | --- | --- |
| Song (track) | A single piece of audio the user wants. | `song_id` (provider-qualified id, e.g. Spotify track id) | `downtify/sources/providers.py`, `downtify/library/track_index.py` |
| Library track | A Song that exists on disk and is indexed. | content key (key over title/artist/album/duration, not the raw path) | `downtify/library/track_index.py`, `downtify/library/metadata_cache.py` |
| Album | A collection of songs with an album artist and year. | album key (artist + album) | `downtify/library/album_editions.py` |
| Artist | A credited performer; also a watchable entity with a discography. | artist key (normalized name) | `downtify/monitor/artist_catalogue.py` |
| Playlist | An ordered list of songs; may be imported (managed by a source) or manual (editable) or external (M3U on disk). | playlist name (unique key) + optional provider id | `downtify/playlists/catalog.py`, `downtify/playlists/manual.py`, `downtify/playlists/external.py` |
| Download job | A queued attempt to obtain one song. | sequence number | `downtify/downloads/queue.py` |
| Watch | A scheduled monitor over a playlist or artist. | watch id | `downtify/monitor/core.py` |
| Provider / source | Where audio bytes come from (YT Music, YouTube, SoundCloud, slskd, Deemix) | provider name | `downtify/sources/providers.py`, `quality_ladder.py` |
| Device | A paired client holding a token. | device id | `downtify/auth/core.py` |
| User | A person with an account, role and preferences. | user id / username | `downtify/auth/users.py` |
| Quality band | A coarse quality tier used to choose among sources. | one of `lossless/high/mid/low/poor/trash` | `downtify/sources/quality_ladder.py` |

## Relationships

- A **User** owns zero or more **Playlists**, **Likes**, **Watchhes**, **SavedLinks**, **Podcasts**, **PlayHistory** and (optionally) a **UserFolder**; ownership is recorded by `user_id` columns. Evidence: `downtify/auth/users.py`, `downtify/services/access.py`.
- A **Playlist** contains **Library tracks** through a membership table; imported playlists also cache their source list. Evidence: `downtify/playlists/catalog.py`, `downtify/playlists/spotify_cache.py`.
- A **Library track** is owned by at least one **User** (track owners) and has one **file** on disk; the same content key can have one owning file. Evidence: `downtify/library/track_owners.py`.
- A **Song** is resolved to a **Provider item** (a concrete downloadable id) by matching; the chosen provider id is remembered per file (`file_providers`). Evidence: `downtify/downloads/file_providers.py`.
- A **Watch** tracks a set of already-downloaded items and a set of **release records** for artists. Evidence: `downtify/monitor/artist_release_store.py`.

## Invariants (observed)

- `RULE-INV-1` — Timestamps are stored as ISO-8601 **UTC text**; all writers convert. Evidence: `downtify/core/db/*`.
- `RULE-INV-2` — Unstructured metadata is stored as JSON text in `*_json` columns. Evidence: auth `prefs_json`, playlist `entries_json`.
- `RULE-INV-3` — SQLite enforces nothing (no FK enforcement); the same data under PostgreSQL is migrated with explicit keys/identity columns. Evidence: `docs/database.md`, `downtify/core/db/migrations/schema/*`.
- `RULE-INV-4` — A "library-only" mode restricts external network access; it is a server-level policy, not per-user. Evidence: `downtify/library/library_only.py`, `downtify/web/deps.py`.

## Disputed / ambiguous terms

- **"library"** means both the on-disk music folder(s) and the logical catalog. The rebuild must keep these distinct: files vs catalog rows.
- **"track" vs "song"** — code uses both; treat *song* as a wanted item and *track* as an indexed file.
- **"playlist"** has three flavours (imported / manual / external M3U); they behave differently for editability and monitoring (`RULE-26`).

## Feature ownership boundaries (who owns which data)

| Domain | Owns | Evidence |
| --- | --- | --- |
| Library | catalog, metadata cache, visibility, trash, usage, quotas | `downtify/library/*` |
| Downloads | queue, download log, sources, providers, music videos | `downtify/downloads/*` |
| Playlists | catalog, shares, hidden, batches, M3U, likes, saved links | `downtify/playlists/*` |
| Monitor | watches, releases, watch history, policy | `downtify/monitor/*` |
| Auth | users, sessions, devices, oidc identities, subsonic passwords, traffic | `downtify/auth/*` |
| Doctor | audio hashes, kept-apart duplicates, incomplete albums | `downtify/doctor/*` |
| Upgrade | upgrade runs/jobs, replacements, hand-replaced files | `downtify/upgrade/*` |
