# Trash & Download Policy

**Purpose.** This document specifies two administrator-only API families that share
the `/api/v1` prefix: the **Trash** (a persistent, reversible "delete music"
workflow with a preview/confirm handshake and a 30-day retention window) and the
**Download policy** (per-track/album exclusions that stop automatic re-downloads).
Trash is an asynchronous, journal-backed operation: requests enqueue work, a worker
performs the filesystem moves, and clients poll. Download policy is a small
synchronous CRUD surface over a monitor database.

Half 1 describes the interface in domain terms; Half 2 names the concrete
technology once, with evidence.

Evidence base: `downtify/web/routes/trash.py`,
`downtify/web/routes/download_policy.py`, `downtify/library/trash.py`,
`downtify/trash_worker.py`, `downtify/web/admin_access.py`.

## Scope

- **In scope:** API-21 (Trash, prefix `/api/v1/library/trash`) and API-28 (Download
  policy, prefix `/api/v1/download-policy`), the trash lifecycle and states, the
  asynchronous job pattern, the error codes, and the worker.
- **Out of scope:** the file-delete surface (`DELETE /delete`, `DELETE
  /delete/batch`) that coexists when Trash is **not** configured — that is
  documented in `16-file-routes.md`. The Trash router and the file-delete routes
  are two different answers to "delete a track".
- **Compatibility:** both families are internal (browser + paired app); no
  third-party compatibility target.

---

## Half 1 — Capability layer

### Trash (reversible delete)

Deleting a song can be undone. The flow is a two-step handshake so nobody destroys
music by accident:

1. **Preview** — an admin selects tracks (by file path and/or track id). The system
   verifies each one, captures a fingerprint, and returns a **confirmation token**
   plus what would be moved. The confirmation expires (10 minutes).
2. **Confirm** — the admin sends the token back. The work is enqueued; the songs
   are kept out of the library at once (from every listing) while a worker moves
   the files into a hidden trash folder.
3. **Browse / restore / purge** — for **30 days** the operator can list the trash,
   restore items, or let them expire. Restoring puts a file back where it was.
   When the retention window passes, the worker purges the file from disk.
4. **Exclusions / allow-download** — a purged item can be marked so automatic
   downloads do not fetch it again; `allow-download` reverses that, marking it
   downloadable again.

No playlist, favourite or ownership record is deleted by this module — only files
move. A confirmed operation **reserves its original path** until the file is
restored or expires, so a re-download cannot silently overwrite the trash entry.

A file is never trashed while it is **playing**, and operations are held back
entirely while a library-wide upgrade is rewriting files. A separate worker process
(`python -m downtify.library.trash_worker`) is supported for installs whose app
mounts the music read-only.

### Download policy (exclusions)

Automatic downloads (watched playlists/artists) can be told to leave a specific
release alone. The operator stores an **identity** for a track; the monitor will
not download it again while the exclusion is present, and `resume` removes the
exclusion. Removing one whose download attempt is still stopping is refused, so the
operator retries after it stops.

---

## Half 2 — Technology record

**Framework.** Both families are **FastAPI** routers included from the ordered
router tuple (`downtify/web/routers.py:84,92`). JSON in, JSON out. Evidence:
`downtify/web/routes/trash.py:9-24`, `downtify/web/routes/download_policy.py:5-11`.

**Route guard.** All `/api/v1/...` routes need at least the `client` scope
(`(_ALL, r'^/api/v1/', CLIENT)`, evidence `downtify/auth/core.py:1118`). On top of
that, **every** Trash and Download-policy handler calls `admin_user(request)`,
which requires the request to act as an administrator via a session, a paired
device, or while sign-in is disabled — never a signed URL or WS ticket — and
re-validates the account's role. Failure is `403 {code: 'admin_required'}`.
Evidence: `downtify/web/admin_access.py:12-35`;
`downtify/web/routes/trash.py:217-261`; `downtify/web/routes/download_policy.py:30-52`.

**Trash backend and configuration.** The journal is a `library_trash` table (SQLite
in `downtify_library.db`, or PostgreSQL). Trash is **off** unless the operator turns
it on: `DOWNTIFY_TRASH_CONFIG` (a JSON file naming each folder and where the worker
runs) wins over `DOWNTIFY_TRASH=true` (download folder only, embedded worker). When
off, the store is absent and every Trash route that needs it answers
`503 {code: 'trash_not_configured'}`. Evidence:
`downtify/library/trash.py:37-44,1041-1084`;
`downtify/web/routes/trash.py:92-96`.

**Trash constants.** `TRASH_DIR='.downtify-trash'`, `RETENTION_DAYS=30`,
`RETENTION_SECONDS=30*86400`, `PREVIEW_SECONDS=600`, `WORKER_MODES=('embedded',
'external')`. The route layer adds `_PREVIEW_JOB_TTL=3600`, `_WATCH_SECONDS=2.0`,
`_WORKER_BATCH=10`. Evidence: `downtify/library/trash.py:37-44`;
`downtify/web/routes/trash.py:42-48`.

**Trash states.** `pending`, `moving`, `trashed`, `restore_pending`, `restoring`,
`purging`, `purged`, `error`. (A pre-confirm row is `preview`; a finished restore is
`restored`.) Evidence: `downtify/library/trash.py:47-61`.

**Async job pattern.** `POST /preview`, `POST /confirm`, `POST /restore` and
`POST /retry` answer **`202`** with a state; preview additionally returns a poll id.
The filesystem work is done by the embedded watcher (`watch_trash`, spawned at
startup when Trash is configured) or by the external worker. Evidence:
`downtify/web/routes/trash.py:233-256,273-284,305-329,407-429`;
inclusion note `downtify/web/routes/trash.py:357-362`.

**Error model (shared `call()`).** A `TrashError` becomes `409 {code: <code>}`; an
`OSError` becomes `503 {code: 'filesystem_unavailable'}`. A missing store becomes
`503 {code: 'trash_not_configured'}`. Evidence:
`downtify/web/routes/trash.py:99-107,92-96`.

### Operation index

**Trash — `API-21` (prefix `/api/v1/library/trash`)**

| Sub-id | Method + path | Async? |
| --- | --- | --- |
| API-21-01 | `GET /capabilities` | no |
| API-21-02 | `POST /preview` | yes (202) |
| API-21-03 | `GET /preview/{job_id}` | no (poll) |
| API-21-04 | `POST /confirm` | yes (202) |
| API-21-05 | `GET ''` (listing) | no |
| API-21-06 | `GET /exclusions` | no |
| API-21-07 | `POST /restore` | yes (202) |
| API-21-08 | `POST /allow-download` | no |
| API-21-09 | `POST /retry` | yes (202) |

**Download policy — `API-28` (prefix `/api/v1/download-policy`)**

| Sub-id | Method + path | Async? |
| --- | --- | --- |
| API-28-01 | `GET /exclusions` | no |
| API-28-02 | `POST /exclusions` | no |
| API-28-03 | `DELETE /exclusions/{ident}` | no |

Evidence: `downtify/web/routes/trash.py:24,217-329`;
`downtify/web/routes/download_policy.py:11,30-58`.

### Per-operation detail — Trash

Request bodies use three Pydantic models:
`Selection{files ≤ 200, track_ids ≤ 200}`,
`Confirmation{confirmation: 20–100 chars}`,
`Items{ids: 1–200}`. Evidence: `downtify/web/routes/trash.py:27-37`.

#### API-21-01 — `GET /capabilities`

- **Response:** `{can_manage, enabled, retention_days}`. `enabled` = whether a
  Trash store exists; `can_manage` = `enabled and admin`; `retention_days` = the
  constant (30).
- **Status:** `200`. (Never raises for a non-admin; it reports `can_manage: false`.)
- Evidence: `downtify/web/routes/trash.py:217-230`.

#### API-21-02 — `POST /preview`

- **Body:** `Selection` (`files`, `track_ids`).
- **Behaviour:** queues a preview job; answers immediately. An empty selection is
  refused; a second preview for the same admin while one is preparing is refused;
  more than 4 concurrent previews are rate-limited.
- **Response:** `{request_id, state: 'preparing'}`.
- **Status:** `202`; `409 {code: 'invalid_selection'}` (empty selection);
  `409 {code: 'preview_busy'}` (this admin already has one preparing);
  `429 {code: 'preview_busy'}` (≥ 4 preparing server-wide);
  `403 admin_required`; `503 Trash-not-configured`.
- Evidence: `downtify/web/routes/trash.py:233-256`.

#### API-21-03 — `GET /preview/{job_id}`

- **Response:** `{state: 'ready', preview}` when done, or `{state: 'preparing'}`.
  `preview` is `{confirmation, expires_at, items: [..._public rows...]}`.
- **Status:** `200`; `404 {code: 'preview_unavailable'}` (unknown/expired/another
  admin's job); `409 {code: <failure code>}` if the job failed.
- **Preview job TTL:** finished jobs are dropped after `_PREVIEW_JOB_TTL` (3600 s).
- Evidence: `downtify/web/routes/trash.py:259-270,52-59,591-595`.

#### API-21-04 — `POST /confirm`

- **Body:** `Confirmation{confirmation}` — the token from the preview.
- **Behaviour:** validates the token, checks nothing selected is playing, flips the
  rows to `pending`, blocks re-download of the same identity, wakes the worker.
- **Response:** `{ids, state: 'pending'}`.
- **Status:** `202`; `409 {code: ...}` for the trash error codes raised by
  `confirm()` — at least `confirmation_invalid`, `confirmation_expired`,
  `operation_already_pending`, `file_changed`, `admin_access_revoked`,
  `track_is_playing`, `library_task_active`; `503 filesystem_unavailable` /
  `trash_not_configured`.
- Evidence: `downtify/web/routes/trash.py:273-284`;
  `downtify/library/trash.py:613-659,198-214`.

#### API-21-05 — `GET ''` (listing)

- **Params:** `offset` (≥0, default 0); `limit` (1–100, default 50);
  `search` (≤200 chars; case-insensitive substring over the stored path + metadata).
- **Response:** `{items: [..._public rows...], total, size}`. Each `_public` row is
  `{id, file, track_id, metadata, state, size, expires_at, error}`. Listing excludes
  `preview`, `restored` and `purged` rows.
- **Status:** `200`; `503 filesystem_unavailable` / `trash_not_configured`.
- Evidence: `downtify/web/routes/trash.py:287-296`;
  `downtify/library/trash.py:597-611,671-690`.

#### API-21-06 — `GET /exclusions`

- **Response:** `{items: [..._public rows...]}` — the **purged** rows still blocked
  from re-download (`blocked=1 AND state='purged'`).
- **Status:** `200`; `503`.
- Evidence: `downtify/web/routes/trash.py:299-302`;
  `downtify/library/trash.py:883-890`.

#### API-21-07 — `POST /restore`

- **Body:** `Items{ids}` (1–200).
- **Behaviour:** enqueues a restore of each id to its original path. Idempotent for
  a row already `restored`.
- **Response:** `{state: 'restore_pending'}`.
- **Status:** `202`; `409 {code: ...}` — at least `invalid_selection`,
  `item_not_found`, `operation_in_progress`, `retention_expired`; `503`.
- Evidence: `downtify/web/routes/trash.py:305-313`;
  `downtify/library/trash.py:692-716`.

#### API-21-08 — `POST /allow-download`

- **Body:** `Items{ids}` (1–200).
- **Behaviour:** clears the re-download block on a completed (`trashed`, `purged` or
  `restored`) item, so automatic downloads may fetch it again.
- **Response:** `{ok: true}`.
- **Status:** `200`; `409 {code: 'invalid_selection' | 'operation_not_complete'}`;
  `503`.
- Evidence: `downtify/web/routes/trash.py:316-321`;
  `downtify/library/trash.py:813-835`.

#### API-21-09 — `POST /retry`

- **Body:** `Items{ids}` (1–200).
- **Behaviour:** re-queues an item stuck in `error`, returning its action to
  `pending`/`restore_pending`/`purging`.
- **Response:** `{state: 'pending'}`.
- **Status:** `202`; `409 {code: 'invalid_selection' | 'operation_not_complete'}`;
  `503`.
- Evidence: `downtify/web/routes/trash.py:324-329`;
  `downtify/library/trash.py:837-857`.

#### Trash error codes (representative)

Raised as `TrashError`, surfaced as `409 {code}`. Observed set includes:
`invalid_selection`, `identity_uncertain`, `item_not_found`, `unsupported_collection`,
`unsupported_lyrics_location`, `confirmation_invalid`, `confirmation_expired`,
`operation_already_pending`, `operation_in_progress`, `operation_not_complete`,
`admin_access_revoked`, `file_changed`, `file_changed_during_move`, `file_missing`,
`trash_file_changed`, `trash_file_missing`, `restore_collision`,
`retention_expired`, `retention_not_expired`, `track_is_playing`,
`library_task_active`, `root_unavailable`, `nas_marker_missing`,
`nas_marker_changed`, `invalid_path`, `invalid_root`, `unsafe_symlink`,
`not_regular_file`, `atomic_move_unsupported`, `trash_permissions_unsafe`,
`trash_ignore_invalid`, `unsupported_configuration`. Evidence:
`downtify/library/trash.py:167-205,220-326,380-396,513-529,613-659,692-716,813-857,927-1038`.

### Per-operation detail — Download policy

The request model is `Track{song_id ≤100, name 1–500 (required), artist ≤300,
artists ≤20 entries, album_name ≤500, duration 0–86400}`. Evidence:
`downtify/web/routes/download_policy.py:14-20`.

#### API-28-01 — `GET /exclusions`

- **Response:** `{items}` — the current download exclusions (shape
  `unknown, see the monitor database's download_policy`).
- **Status:** `200`; `503 {code: 'monitor_unavailable'}`;
  `403 admin_required`.
- Evidence: `downtify/web/routes/download_policy.py:23-33`.

#### API-28-02 — `POST /exclusions`

- **Body:** a `Track`.
- **Behaviour:** suppresses automatic downloads of the track for the calling admin.
- **Response:** the stored exclusion (shape `unknown, see the monitor database`).
- **Status:** `200`; `422 {code: 'identity_uncertain'}` when the track cannot be
  confidently identified; `503 monitor_unavailable`; `403 admin_required`.
- Evidence: `downtify/web/routes/download_policy.py:36-46`.

#### API-28-03 — `DELETE /exclusions/{ident}`

- **Path:** `ident` — the exclusion identity.
- **Response:** `{ok: true}`.
- **Status:** `200`; `409 {code: 'attempt_still_stopping'}` (a download attempt has
  not stopped yet); `404 {code: 'item_not_found'}`; `503 monitor_unavailable`;
  `403 admin_required`.
- Evidence: `downtify/web/routes/download_policy.py:49-58`.

---

## Compatibility & deviations

- **Two delete paths.** When Trash is configured, `DELETE /delete` and `DELETE
  /delete/batch` (see `16-file-routes.md`) answer `409 {code:
  'trash_confirmation_required'}` and the operator must use this family instead.
  Evidence: `downtify/web/routes/files.py:261-264,307-310`.
- **IO fleet.** Trash is the only family that reserves an original path on confirm;
  a rebuilt system MUST reproduce that reservation and the 30-day retention, or the
  "recoverable delete" contract is broken. Evidence:
  `downtify/library/trash.py:5-7,613-659,1025-1038`.
- **Admin-only.** Despite living under the `client`-scoped `/api/v1` tree, every
  handler re-checks admin (`403 admin_required`). Evidence:
  `downtify/web/admin_access.py:12-35`.
- **Deprecated shim.** `downtify/trash_worker.py` is a shim; the real worker entry
  point is `downtify.library.trash_worker`. Evidence: `downtify/trash_worker.py`.

## Open questions

- `Q-1` — The full set of trash failure codes is large; the list above is the
  observed set at the cited lines, not a guaranteed closure. `unknown, see
  downtify/library/trash.py`.
- `Q-2` — The `preview` payload's item shape beyond the `_public` row is not
  restated: `unknown, see downtify/library/trash.py:597-611`.
- `Q-3` — The download-policy and monitor `download_policy` storage shapes are not
  enumerated: `unknown, see the monitor database module` (`downtify/services/state.py`
  wires `state.monitor_db`).
- `Q-4` — The `TrashError('identity_uncertain')` path also exists in the store's
  preview; download policy raises a separate `422 identity_uncertain` — the two are
  distinct surfaces. Evidence: `downtify/library/trash.py:528-529`;
  `downtify/web/routes/download_policy.py:43-46`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/trash.py` | 9-59, 92-107, 217-429 |
| `downtify/web/routes/download_policy.py` | 5-58 |
| `downtify/library/trash.py` | 37-61, 167-205, 220-326, 380-396, 409-428, 513-716, 813-890, 927-1038, 1041-1084 |
| `downtify/web/admin_access.py` | 12-35 |
| `downtify/web/routers.py` | 84, 92 |
| `downtify/auth/core.py` | 1118 |
| `downtify/web/routes/files.py` | 261-264, 307-310 |
| `downtify/trash_worker.py` | 1-21 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
