# Authorization — Per-User Isolation and Quotas

> **Purpose.** This document states exactly what an independent rebuild must
> reproduce so that one account cannot read or mutate another's data, and how
> per-account disk and traffic usage is bounded. It covers the shared-vs-per-user
> library modes, visibility (hidden items), ownership, per-user folders, storage
> quotas, and traffic counters — and, importantly, the boundaries of each so a
> rebuild does not mistake a listing filter for an access-control boundary.

Stable ids here: `SEC-AUTH-10`, `-11` plus sub-ids `SEC-AUTH-10a/b/c/d`, `-11a/b`.
All `SEC-AUTH-*` ids are registered in `../authorization-model.md`.

## Scope

In scope: the library visibility/ownership model, user folders, storage quotas and
traffic counters, and the isolation guarantees. Out of scope: the scope ladder
(`02-roles-and-scope-model.md`) and the route table
(`03-route-authorization-table.md`).

## SEC-AUTH-10 — Per-user isolation and ownership

With the optional **per-user library** mode (`per_user_library` setting), each
account sees its own songs; the first run migrates existing files to a migration
user (`ownership.migrate_first_run_ownership`), and later downloads record their
real downloader. Every user-facing endpoint checks *whose* record it is, so a user
only ever touches their own — the rule-table comments say so explicitly. Playlist
visibility/sharing, saved links, monitor watches, queue jobs, stats and playback
sessions are all owner-scoped. Evidence: `downtify/auth/core.py:1024-1074`,
`downtify/services/ownership.py`, `downtify/web/app.py:680-690`.

### SEC-AUTH-10a — Shared vs. per-user library, and ownership

By default the library is **shared**: every account browses every downloaded track,
album and artist. With `per_user_library` on, a non-admin's listing is narrowed to
the files they downloaded (`track_owners`) and the files of the playlists they may
open, so a playlist someone shares still shows its songs. The check is applied by
`own_entry_test` to listings (`GET /tracks`) and path lists (`GET /list`). Evidence:
`downtify/services/access.py:98-150,499-526`.

First-run/upgrade backfill attributes every ownerless thing (files, likes,
playlists, batches, podcast shows and progress, monitor watches, discover history)
to a migration user: the `brillik` account if it exists, else the oldest admin, else
`0` (retried next start). Evidence: `downtify/services/ownership.py:299-408`.

**Obligation (MUST):** every user-facing endpoint that reads or mutates a record
MUST verify the record belongs to the caller (or the caller is admin), not rely on
the scope table alone. Evidence: `downtify/auth/core.py:1024-1074`.

### SEC-AUTH-10b — Visibility (what an admin hides)

The library being shared, an admin can hide tracks, albums or artists from
non-admins' *view* (`LibraryVisibility`, table `hidden_library_items`). Hiding takes
three forms — track (by content key **and** path), album (album-artist + title),
artist (album artist). Admins keep seeing everything, with rows marked `hidden_by`.
Evidence: `downtify/library/visibility.py:1-26,78-129`,
`downtify/services/access.py:438-486`.

**Obligation (MUST NOT):** hiding is explicitly **not** an access-control boundary:
it controls what is *listed* (Library, search "in library" marks, app sync), not who
can fetch a file whose address they know. A rebuild MUST NOT treat visibility as
authorization. Evidence: `downtify/library/visibility.py:23-25`,
`downtify/services/access.py:118-120`.

### SEC-AUTH-10c — Per-user folders

With the `user_folders` setting on, an account's downloads are saved under
`<music folder>/<its folder>/`. The folder is named after the username the first
time it is needed and then kept, even across renames; a name already taken by a
non-empty folder gets the account id appended (`alice-3`). A song another account
already has is hard-linked (or copied) into the new folder, so the two are two
files, one per folder, and deleting one leaves the other. Ownerless downloads keep
going to the music folder itself. Evidence:
`downtify/library/user_folders.py:1-24,47,121-211`,
`downtify/services/user_folders.py:24-62,99-146`.

A file in an account's own folder is that account's alone: a delete by another user
is refused (`foreign`), and the folder holder wins over the `track_owners` table for
delete decisions. Evidence: `downtify/services/ownership.py:72-106`.

### SEC-AUTH-10d — Owner-scoped records

Likes, playlists (and their sharing/editors/favorites), saved links, monitor
watches, queue jobs, stats/play history and playback sessions are owner-scoped: a
`user` sees their own, an `admin` sees everything. Playlist listings carry
`owner_id`, `mine`, `followed`, `shared_with_me` and `can_edit_tracks`; a playlist
shared with someone as view-only rejects a manage attempt with `403`, and a
playlist they may not open is `404` (as if unknown). Evidence:
`downtify/services/access.py:153-404,661-676`.

## SEC-AUTH-11 — Storage quotas

Per-user storage limits (a default plus per-user overrides) gate a user's writes.
Evidence: `downtify/web/routes/storage_quota.py`, `downtify/auth/storage_quota.py`,
`downtify/web/app.py:426-427`.

### SEC-AUTH-11a — Storage quota semantics

Rules:
- An admin sets a **default quota** that every `user` follows; an admin can give a
  user **their own** quota or make them **unlimited** (`UNLIMITED = -1`). Admins are
  never limited. `effective_quota(is_admin, own, default)` returns
  `(limit, source)` where `source ∈ {admin, user, default}`. Evidence:
  `downtify/auth/storage_quota.py:39-52,98-111`.
- What counts is the on-disk size of the library files an account downloaded, as
  measured from the library listing (after conversion/tagging). A file two accounts
  downloaded counts for both. Deleting one's own downloads frees space; an admin can
  *reset* an account's usage without deleting files. Evidence:
  `downtify/auth/storage_quota.py:1-26`.
- A quota is enforced **when a download is asked for and again when it starts**; a
  download that started with space left still finishes, so usage can exceed the
  quota by up to one song per parallel download. A refusal is HTTP
  `507` (`QUOTA_STATUS_CODE`). Evidence: `downtify/auth/storage_quota.py:16-21,52`,
  `downtify/services/quota.py:86-134`.

Storage: `user_storage_quotas` in the library database — one row per account with
its own quota, plus the default under reserved user id `DEFAULT_ROW = 0`. Quota
**set** routes are admin-only; `GET /api/me/storage` is available to the signed-in
account itself (`client` scope). Evidence:
`downtify/auth/storage_quota.py:22-25,160-269`,
`downtify/web/routes/storage_quota.py:3-12,71-82`.

**Obligation (MUST):** a quota hiccup MUST never block downloads (fail open here),
and an admin MUST never be limited. Evidence: `downtify/services/quota.py:112-115`.

### SEC-AUTH-11b — Traffic counters

Per-user traffic is counted in two directions (`in`, `out`), as **counters** (one
row per `(user_id, direction)`), not events:
- `in` — bytes fetched from upstream (finished library downloads, stream-cache
  fetches). A dedup hit fetches nothing and counts nothing.
- `out` — bytes served to clients, summed by an ASGI middleware per signed-in user
  (audio, covers, archives, API answers; WebSocket frames never pass through it).

Adding only touches memory; a background loop flushes every
`FLUSH_INTERVAL_SECONDS = 30`, and `totals()` includes unsaved bytes. Deleting an
account drops its rows. This is the accounting behind **storage/traffic visibility**
in the Users summary. Evidence: `downtify/auth/traffic.py:1-20,35-39,53-219`,
`downtify/services/ownership.py:133-165`.

**Obligation (MUST):** traffic accounting MUST run inside (after) the auth
middleware so it can read the resolved principal, and MUST NOT be able to fail the
response it is counting. Evidence: `downtify/auth/traffic.py:170-219`,
`downtify/web/app.py:892-896`.

## Isolation guarantees (summary)

- A `user` MUST NOT read or mutate another account's songs, playlists, watches,
  queue jobs, stats or sessions; where a route serves "everyone's" data it is
  `admin`-gated (`03-route-authorization-table.md`). Evidence:
  `downtify/auth/core.py:1024-1074`; `SEC-15` in `../security-requirements.md`.
- Visibility and per-user-library filtering narrow **listings** only; they are not
  fetch authorization. Evidence: `downtify/library/visibility.py:23-25`,
  `downtify/services/access.py:118-120`.
- Per-user folders make a copy of a shared song a separate file owned by the folder
  holder. Evidence: `downtify/library/user_folders.py:16-20`.

## Compatibility and deviations

- The library is shared by default; per-user isolation is opt-in
  (`per_user_library`), and user folders are opt-in (`user_folders`). Evidence:
  `downtify/services/access.py:98-101`,
  `downtify/library/user_folders.py:46-47,57-60`.
- Deleting a song you downloaded but that others also have **releases** only your
  ownership (the file stays) unless you are the last owner (then it is deleted).
  Evidence: `downtify/services/ownership.py:72-106`.
- `user_storage_quotas` and `traffic_counters` are library-database tables
  (`DATA-01`); the auth tables (`users`, `auth_devices`, …) are the auth database
  (`DATA-03`). See `../data-contracts.md`.

## Open questions

- **Q-01** Whether every write path enforces ownership versus relying solely on the
  scope table was not exhaustively verified (carried from the original
  `authorization-model.md`). Marked `unknown`.
- **Q-02** The exact per-user-library setting key was read as `per_user_library`
  (`access.per_user_library`); the Settings write path for it was not traced.
  `unknown`.
- **Q-03** `auth/activity.py` device-label derivation was read only at header level
  (carried). `unknown`.

## Evidence index

- `downtify/services/access.py` — per-user listing filters, playlist visibility.
- `downtify/library/visibility.py` — hidden items.
- `downtify/library/user_folders.py`, `downtify/services/user_folders.py` — own
  folders.
- `downtify/services/ownership.py` — ownership, migration, delete semantics,
  traffic recording.
- `downtify/auth/storage_quota.py`, `downtify/services/quota.py`,
  `downtify/web/routes/storage_quota.py` — storage quotas.
- `downtify/auth/traffic.py` — traffic counters.
- `../data-contracts.md` `DATA-01`/`DATA-03` — tables.
- Classification: observed, except the `unknown` items.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
