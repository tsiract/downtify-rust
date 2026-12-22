# Monitor and Doctor Stores

> **Purpose.** Specify the `DATA-02` monitor store (what each watch already processed,
> the artist release catalogue, the download policy, and per-event/failure history) and
> the `DATA-05` Doctor caches (audio fingerprints and admin-decided "keep apart" pairs).
> Two halves per store: the **capability layer** (the role the data plays — driving the
> watch loop and making repairs idempotent) and the **technology record** (a SQLite
> file per store, or the same tables in the single PostgreSQL schema, with evidence).

## Scope

- In scope: the **monitor group** (`downtify_monitor.db`) and the two **doctor groups**
  (`doctor/audio_hashes.db`, `doctor/duplicates.db`). See
  `00-persistence-abstraction-and-backend-choice.md` §Groups.
- Out of scope: the library store (`01-…`), auth/activity stores (`03-…`). Shared
  invariants live in `05-cross-store-invariants-and-migration.md`.
- Classification: **observed** unless labelled otherwise.

## Body

### DATA-02 — Monitor store (the responsibility)

**Capability layer.** The monitor store MUST hold, for the playlist monitor:

- the **watches** (a playlist or an artist, its cadence, enablement and options);
- **what each watch already processed** (downloaded tracks, seen albums) so a sweep is
  idempotent and does not re-download;
- the **artist release catalogue** it discovered (releases and their tracks);
- the **download policy** (per-target exclusions and the fallback key it matched);
- the **history** of watch events and failures, so backoff and the UI can work.

**Technology record.** One SQLite file `downtify_monitor.db` (group `monitor`), or the
same tables in the single PostgreSQL schema (module
`downtify/core/db/migrations/schema/monitor.py`). Evidence:
`downtify/core/db/config.py:22-29`, `downtify/core/paths.py`,
`downtify/core/db/migrations/schema/monitor.py`, `downtify/monitor/core.py:569`,
`downtify/monitor/artist_catalogue.py`, `downtify/monitor/artist_release_store.py`,
`downtify/monitor/watch_history.py`, `downtify/monitor/discovery_rotation.py`,
`tests/pg/test_monitor_db_pg.py`.

### Table register

| Sub-id | Area | Tables | Evidence |
| --- | --- | --- | --- |
| `DATA-02-1` | Watches | `monitored_playlists` | `schema/monitor.py:13-34`, `monitor/core.py:597` |
| `DATA-02-2` | Processed state | `downloaded_tracks`, `seen_albums` | `schema/monitor.py:36-60`, `monitor/core.py:610-625` |
| `DATA-02-3` | Artist catalogue | `artist_catalogue`, `artist_catalogue_tracks`, `artist_release_tracks` | `schema/monitor.py:62-109`, `monitor/artist_catalogue.py:105-155`, `monitor/artist_release_store.py:24` |
| `DATA-02-4` | Download policy | `download_policy` | `schema/monitor.py:110-136`, `downtify/downloads/policy.py` |
| `DATA-02-5` | History & failures | `watch_events`, `watch_failures` | `schema/monitor.py:137-178`, `monitor/watch_history.py:46-79` |
| `DATA-02-6` | Discovery rotation | `discovery_options`, `discovery_left` | `monitor/discovery_rotation.py:60-80` |

### DATA-02-1 — Watches

`monitored_playlists` (identity `id`) holds one row per watch: `spotify_id`, `name`,
`url`, `interval_minutes`, `enabled`, `last_checked`, `last_track_count`,
`release_types`, `new_only`, `baseline_pending`, `kind` (`playlist`/`artist`),
`deezer_id`, `musicbrainz_id`/`musicbrainz_kinds`, and a per-user uniqueness on
`(spotify_id, user_id)`. Evidence: `schema/monitor.py:13-34`,
`downtify/monitor/core.py:597-608`.

### DATA-02-2 — Processed state (idempotency)

- `downloaded_tracks` (unique `(playlist_id, track_spotify_id)`, cascade on watch
  delete) records what a watch already downloaded. Evidence: `schema/monitor.py:36-47`,
  `monitor/core.py:610-617`.
- `seen_albums` (unique `(playlist_id, album_id)`, `skipped`, `last_attempt`) records
  albums a watch already considered. Evidence: `schema/monitor.py:48-60`,
  `monitor/core.py:619-625`.

These two tables are what make a sweep **idempotent**: a re-run MUST NOT re-download a
track or re-process an album already recorded. Evidence: `schema/monitor.py:36-60`.

### DATA-02-3 — Artist catalogue

- `artist_catalogue` keys on `(playlist_id, album_id)` (a release found for a watched
  artist: type, kinds, year, source, cover, url, position, track totals, choice,
  dates). Evidence: `schema/monitor.py:74-95`, `monitor/artist_catalogue.py:105`.
- `artist_catalogue_tracks` keys on `(playlist_id, album_id, position)`. Evidence:
  `schema/monitor.py:97-108`, `monitor/artist_catalogue.py:141`.
- `artist_release_tracks` keys on `(playlist_id, album_id, position)` with `track_id`
  and `filename` (the release-store view). Evidence: `schema/monitor.py:62-72`,
  `monitor/artist_release_store.py:24`. (`unknown`: the exact reason both catalogue-track
  tables coexist; `artist_release_tracks` appears to be a release-oriented projection.)

### DATA-02-4 — Download policy

`download_policy` keys on `id` with a `track_id`, descriptive fields, normalised keys
(`title_key`, `artist_key`, `album_key`, `fallback_key`), `blocked`, `reason`,
`requested_by`, `updated`, plus indexes on `track_id` and `(title_key, artist_key)`.
It records per-target exclusions and the fallback key a download matched. Evidence:
`schema/monitor.py:110-136`, `downtify/downloads/policy.py`.

### DATA-02-5 — History and failures

- `watch_events` (identity `id`) records each watch outcome (`outcome`, `provider`,
  `initial`, `happened_at`) with indexes on watch, track and file. Evidence:
  `schema/monitor.py:137-159`, `monitor/watch_history.py:46-64`.
- `watch_failures` keys on `(playlist_id, track_id)` with `attempts`, `first_failed_at`,
  `last_failed_at` (drives retry/backoff). Evidence: `schema/monitor.py:164-178`,
  `monitor/watch_history.py:65-79`.

### DATA-02-6 — Discovery rotation

`discovery_options` keys on `playlist_id` (`mode`, `weeks`) and `discovery_left` keys
on `(playlist_id, track_id)` (when a song left a ListenBrainz discovery watch and its
disposition), both with foreign keys to `monitored_playlists(id)` cascading on delete,
so they live in the same database as the watches. Evidence:
`monitor/discovery_rotation.py:60-80`.

### DATA-05 — Doctor stores (the responsibility)

**Capability layer.** The Doctor caches that make repairs **idempotent**: a per-file
audio fingerprint (so an unchanged file is not re-analysed) and the set of duplicate
pairs an admin decided to **keep apart** (so a merge is not offered again).

**Technology record.** Two SQLite files: `doctor/audio_hashes.db` (`audio_hashes`) and
`doctor/duplicates.db` (`kept_apart`) — groups `doctor_hashes`/`doctor_dupes` — or the
same tables in the single PostgreSQL schema (module
`downtify/core/db/migrations/schema/doctor.py`). Evidence:
`downtify/core/db/config.py:22-29`, `docs/database.md:28-29`,
`downtify/core/db/migrations/schema/doctor.py`, `downtify/doctor/audio.py`,
`downtify/doctor/duplicate_merge.py`.

### Table register (Doctor)

| Sub-id | Area | Table(s) | Evidence |
| --- | --- | --- | --- |
| `DATA-05-1` | Audio fingerprint cache | `audio_hashes` | `schema/doctor.py:10-17`, `downtify/doctor/audio.py` |
| `DATA-05-2` | Keep-apart decisions | `kept_apart` | `schema/doctor.py:18-25`, `downtify/doctor/duplicate_merge.py` |

- `audio_hashes` keys on `path` with `size`, `mtime_ns`, `digest`: a file unchanged
  (same size and mtime) is skipped by the fingerprint step. Evidence:
  `schema/doctor.py:10-17`.
- `kept_apart` keys on `(a, b)` with `kept_at`: a pair an admin chose not to merge.
  Evidence: `schema/doctor.py:18-25`.

**Idempotency role (load-bearing).** Because the fingerprints and keep-apart pairs are
persisted, repeated Doctor runs are idempotent and cheap: the first run computes, later
runs reuse. A rebuild MUST persist both to keep repairs idempotent. Evidence:
`schema/doctor.py:10-25`, `downtify/doctor/audio.py`, `downtify/doctor/duplicate_merge.py`.

## Compatibility & deviations

- **Doctor databases are outside the store abstraction's file set.** They are small,
  cache-like, and may be deleted safely (a rebuild may regenerate them). Implementations
  in `downtify/doctor/{audio,duplicate_merge,incomplete_albums}.py` create their own
  SQLite tables; the PostgreSQL migration made the same two tables. Evidence:
  `schema/doctor.py:1-25`, `docs/database.md:28-29`.
- **`artist_release_tracks` vs `artist_catalogue_tracks`.** Two position-keyed tables
  both reference `monitored_playlists`; their division of labour is `unknown` beyond the
  above. Evidence: `schema/monitor.py:62-108`.
- All monitor tables cascade on watch delete; a rebuild MUST keep that cascading
  delete behaviour (deleting a watch removes its processed state, catalogue and
  failures). Evidence: `schema/monitor.py:36-60,62-108,164-178`.

## Open questions

- **`Q-DATA02-1`** — Is `discovery_options`/`discovery_left` reachable only when a
  discovery watch exists, and are they retained after a watch is deleted (the cascade
  says no)? Confirm intent.
- **`Q-DATA02-2`** — What bounds `watch_events` growth (no visible pruning)?
- **`Q-DATA05-1`** — Is `digest` a content hash or a fast fingerprint, and does its
  algorithm need to be reproduced for cross-run parity, or only its stability?
- **`Q-DATA05-2`** — Are `kept_apart` pairs ordered (a < b) so lookup is symmetric, and
  must the rebuild normalise order?

## Evidence index

| Ref | Evidence |
| --- | --- |
| Monitor schema | `downtify/core/db/migrations/schema/monitor.py:13-178` |
| Monitor stores | `downtify/monitor/core.py:569-625`, `monitor/artist_catalogue.py`, `monitor/artist_release_store.py`, `monitor/watch_history.py`, `monitor/discovery_rotation.py:60-80` |
| Monitor tests | `tests/pg/test_monitor_db_pg.py` |
| Doctor schema | `downtify/core/db/migrations/schema/doctor.py:10-25` |
| Doctor stores | `downtify/doctor/audio.py`, `downtify/doctor/duplicate_merge.py`, `downtify/doctor/incomplete_albums.py` |
| Docs | `docs/database.md:25-31` |
| Cross-links | `../operational-requirements.md` (monitor/reconcile loops), `../failure-behavior.md` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
