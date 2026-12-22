# Library catalog and tools (API-07, API-08)

**Purpose.** This document specifies the web routes that present the shared music
library and the maintenance tools that act on its files. The catalog half
(API-07) answers "what is in the library" — a home summary, album and artist
indexes, a reconcile against disk and external folders, per-song visibility, bulk
song lookup, and storage-usage reporting. The tools half (API-08) answers "change
what is on disk" — replace or upgrade a track's audio, shift synced-lyrics
offsets, stamp compilation tags, analyse loudness, inspect a song's details, and
run the long-lived upgrade/scan jobs. The rebuild team needs both halves because
the web UI depends on exactly these shapes, and because most mutations here are
queued as background jobs rather than done inline.

Half 1 describes the interfaces in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/library.py`,
`downtify/web/routes/library_tools.py`, `downtify/library/catalog.py`,
`downtify/library/usage.py`, `downtify/library/visibility.py`,
`downtify/library/song_details.py`, `downtify/upgrade/runner.py`.

## Scope

- **In scope:** every route registered by the two routers in
  `downtify/web/routes/library.py` and `downtify/web/routes/library_tools.py`
  (both declared `APIRouter(dependencies=[Depends(deps.library_only_guard)])`,
  evidence `downtify/web/routes/library.py:96`;
  `downtify/web/routes/library_tools.py:105`), plus the shared helpers in
  `downtify/library/catalog.py` and `downtify/library/visibility.py` that shape
  their responses.
- **Out of scope:** the library **listing** endpoints `/tracks` and `/playlists`
  (file routes), the mobile `/api/v1` library surface (`13-mobile-api.md`), the
  playlists family (`07-playlists.md`), and the batch download queue (`05-downloads-and-queue.md`).
- **Compatibility target:** the web app's unversioned `/api/...` contract; every
  route here sits behind the library-only guard. This document is behaviour, not
  code; no request/response type is invented.

---

## Half 1 — Capability layer

### Capability summary

API-07 (catalog) lets a caller:

1. **Reconcile** the catalog against disk and refresh like state.
2. **Sync external folders** — map an extra library folder into the catalog and
   unmap it again, as a background job.
3. **Read indexes** — the home summary, album index, artist index, and one
   album's full tracklist.
4. **Control visibility** — read and change which tracks/albums/artists a normal
   user may see (admins see all).
5. **Look songs up** in bulk (optionally with full rows).
6. **Report usage** — storage usage over a window, with an on-demand rescan.

API-08 (tools) lets a caller:

1. **Replace audio** — find replacement candidates, protect/forget a hand-made
   replacement, upload a replacement, or queue a replacement from a video id.
2. **Shift lyrics** — nudge a `.lrc` sidecar's timing.
3. **Stamp compilation** — set the compilation flag on a set of files.
4. **Run library upgrades** — status, job history, scan/start/pause/resume/cancel,
   and the music-video promotion list.
5. **Normalise loudness** — read a track's profile, and (admin) start/pause/resume
   the analysis.
6. **Inspect a song** — details (file, tags, ids, provider, watches, Navidrome)
   and a Navidrome presence check.

### Shared domain concepts

- **Visibility kinds.** A hidden item is a `track`, an `album`, or an `artist`;
  hidden rules are stored per kind and matched by folded keys. Admins see
  everything; a normal user sees what an admin did not hide. Evidence:
  `downtify/library/visibility.py:45-47,79,131,313-356`.
- **Async jobs.** Maintenance work (external sync, upgrade, loudness) runs on a
  registered job runner with a maintenance gate; callers poll for status.
  Evidence: `downtify/web/routes/library_tools.py:1259`.
- **Library-only guard.** In library-only mode every route below is refused;
  loudness status/control additionally require an admin.

---

## Half 2 — Technology record

**Framework.** Both routers are part of the same **FastAPI** (ASGI/Starlette)
application; responses are JSON and endpooints are ordinary async handlers.
Evidence: `downtify/web/routes/library.py:1-20`;
`downtify/web/routes/library_tools.py:1-105`.

**Route guard / scope.** Both routers declare
`APIRouter(dependencies=[Depends(deps.library_only_guard)])`, so every route
requires a normal (non-library-only) request. Admin-only routes additionally test
`deps.request_is_admin(request)` and raise `403 This needs an admin`. Body parsing
goes through `deps.json_object(request)`. Evidence:
`downtify/web/routes/library.py:96`; `downtify/web/routes/library_tools.py:105,1086,1128`.

**Conditional GET / caching.** `GET /api/library/summary`,
`GET /api/library/albums` and `GET /api/library/artists` are targeted by the
general `JsonETagMiddleware`. Evidence: `downtify/web/etag.py` (see
`13-mobile-api.md:93-97`).

**Job runner.** Long-lived work is registered on a maintenance job runner as
`JobSpec`s; `_register_kinds()` registers the kinds `upgrade_scan`, `upgrade_run`,
`loudness` and `replace_audio`. Evidence:
`downtify/web/routes/library_tools.py:1259`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-07-01 | `POST /api/library/reconcile` | library guard | no |
| API-07-02 | `POST /api/library/external/sync` | library guard | yes (job) |
| API-07-03 | `GET /api/library/external/sync` | library guard | no |
| API-07-04 | `POST /api/library/external/unmap` | library guard | no |
| API-07-05 | `GET /api/library/summary` | library guard | no |
| API-07-06 | `GET /api/library/albums` | library guard | no |
| API-07-07 | `GET /api/library/albums/complete` | library guard | no |
| API-07-08 | `GET /api/library/artists` | library guard | no |
| API-07-09 | `GET /api/library/visibility` | library guard | no |
| API-07-10 | `POST /api/library/visibility` | library guard | no |
| API-07-11 | `POST /api/library/lookup` | library guard | no |
| API-07-12 | `GET /api/library/usage` | library guard | no |
| API-07-13 | `GET /api/library/usage/scan` | library guard | no |
| API-08-01 | `GET /api/library/replace/candidates` | library guard | no |
| API-08-02 | `GET /api/library/replace/protected` | library guard | no |
| API-08-03 | `DELETE /api/library/replace/protected` | library guard | no |
| API-08-04 | `POST /api/library/replace/upload` | library guard | no |
| API-08-05 | `POST /api/library/replace` | library guard | yes (job) |
| API-08-06 | `POST /api/library/lyrics/offset` | library guard + user | no |
| API-08-07 | `POST /api/library/compilation` | library guard | no |
| API-08-08 | `GET /api/library/upgrade` | library guard | no |
| API-08-09 | `GET /api/library/upgrade/jobs` | library guard | no |
| API-08-10 | `POST /api/library/upgrade/scan` | library guard | yes (job) |
| API-08-11 | `POST /api/library/upgrade/start` | library guard | yes (job) |
| API-08-12 | `POST /api/library/upgrade/pause` | library guard | no |
| API-08-13 | `POST /api/library/upgrade/resume` | library guard | yes (job) |
| API-08-14 | `POST /api/library/upgrade/cancel` | library guard | no |
| API-08-15 | `GET /api/library/upgrade/music-videos` | library guard | no |
| API-08-16 | `POST /api/library/upgrade/music-videos/discard` | library guard | no |
| API-08-17 | `GET /api/library/loudness` | library guard + user | no |
| API-08-18 | `GET /api/library/loudness/status` | library guard + admin | no |
| API-08-19 | `POST /api/library/loudness/{action}` | library guard + admin | yes (job) |
| API-08-20 | `GET /api/library/song-details` | library guard | no |
| API-08-21 | `GET /api/library/song-details/navidrome` | library guard | no |

Evidence: `downtify/web/routes/library.py:99,156,216,223,257,274,285,315,420,427,
493,532,543`; `downtify/web/routes/library_tools.py:195,282,291,303,440,653,727,
843,850,905,929,945,952,974,1010,1034,1066,1086,1128,1313,1322`.

### Per-operation detail

#### API-07-01 — `POST /api/library/reconcile`

- **Behaviour:** forces a catalog reconcile against disk. Refused with `500`
  `Downloader not ready` while the downloader is not up.
- **Response shape:** the reconcile result object plus a `likes_updated` count.
  The reconcile result's own fields are `unknown, see downtify/library/reconcile.py`.
- **Status:** `200`; `500` (Downloader not ready).
- Evidence: `downtify/web/routes/library.py:99-153`.

#### API-07-02 — `POST /api/library/external/sync`

- **Body (optional):** `{folders: [...]}` — the subset of external folders to sync;
  omitted = all.
- **Behaviour:** starts a folder-sync background job. A second request while one is
  running is refused.
- **Response shape:** the started job's snapshot (`job.snapshot()`; shape
  `unknown, see downtify/library/external.py`).
- **Status:** `200`; `409` `A folder sync is already running`.
- Evidence: `downtify/web/routes/library.py:156-213`.

#### API-07-03 — `GET /api/library/external/sync`

- **Response shape:** the current folder-sync job snapshot (or idle state);
  shape `unknown, see downtify/library/external.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:216-220`.

#### API-07-04 — `POST /api/library/external/unmap`

- **Body:** `{folder}` — required.
- **Behaviour:** unmaps an external folder and returns the resulting folder list.
- **Response shape:** the unmap result plus `{folders: [...]}`.
- **Status:** `200`; `400` `folder is required`.
- Evidence: `downtify/web/routes/library.py:223-254`.

#### API-07-05 — `GET /api/library/summary`

- **Response shape:** the library home summary (built by
  `library_home_summary`): `{track_count, album_count, artist_count, size,
  music_video_count, music_video_songs, music_video_bytes, recent_albums}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:257-271`;
  `downtify/library/catalog.py:1040`.

#### API-07-06 — `GET /api/library/albums`

- **Response shape:** the album index (list of rows from `library_album_index`):
  `{title, artist, year, added, duration, size, track_count, cover_file,
  hidden_by?}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:274-282`;
  `downtify/library/catalog.py:930`.

#### API-07-07 — `GET /api/library/albums/complete`

- **Params:** `artist` and `album` (both required).
- **Behaviour:** resolves one album's complete tracklist, including files not
  individually present in the index.
- **Response shape:** the album-complete object; shape
  `unknown, see downtify/web/routes/library.py`.
- **Status:** `200`; `400` `artist and album are required`; `404` `This album is
  not in your library`; `502` when the lookup provider fails (`LookupFailed`).
- Evidence: `downtify/web/routes/library.py:285-312`.

#### API-07-08 — `GET /api/library/artists`

- **Response shape:** the artist index (list of rows from `library_artist_index`):
  `{name, added, duration, track_count, liked_count, album_count, cover_file,
  hidden_by?}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:315-417`;
  `downtify/library/catalog.py:978`.

#### API-07-09 — `GET /api/library/visibility`

- **Response shape:** `{tracks, albums, artists}` — the current hidden items per
  kind (as produced by `LibraryVisibility.items()`, evidence
  `downtify/library/visibility.py:313-356`).
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:420-424`.

#### API-07-10 — `POST /api/library/visibility`

- **Body:** `{action: 'hide'|'show', items: [...]}`.
- **Limits:** at most `MAX_VISIBILITY_ITEMS` (2000) items.
- **Behaviour:** hides or shows the named tracks/albums/artists; visibility is
  enforced for normal users, admins see everything.
- **Response shape:** `{changed, labels, ...store.items()}` — `changed` is the
  count changed, `labels` the human labels, plus the refreshed per-kind lists.
- **Status:** `200`; `400` `Needs an action and a list of items`; `413` `Too many
  items`; `400` `Unknown item kind`; `404` `No such track`; `400` `Album needs a
  title`; `400` `Artist needs a name`.
- Evidence: `downtify/web/routes/library.py:427-490,334`.

#### API-07-11 — `POST /api/library/lookup`

- **Body:** `{songs: [...], detailed: bool}`.
- **Limits:** at most `LOOKUP_SONG_MAX` (200) songs.
- **Behaviour:** resolves each requested song against the library. With `detailed`
  the response carries the full matched row per input.
- **Response shape:** `{matches: [{input_index, id?, match, row}]}` (`id`/`row`
  present in detailed mode).
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:493-529`;
  `downtify/library/catalog.py:112,884`.

#### API-07-12 — `GET /api/library/usage`

- **Params:** `days` (int, default `DEFAULT_DAYS`).
- **Response shape:** the storage-usage report over the window; shape
  `unknown, see downtify/library/usage.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:532-540`.

#### API-07-13 — `GET /api/library/usage/scan`

- **Params:** `refresh` (bool, default false).
- **Behaviour:** returns the usage scan, optionally forcing a rescan first.
- **Response shape:** `unknown, see downtify/library/usage.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library.py:543-549`.

#### API-08-01 — `GET /api/library/replace/candidates`

- **Params:** `file` (required), `query` (default `''`).
- **Behaviour:** searches replacement candidates for a library file.
- **Response shape:** `{track, query, candidates: [{video_id, title, artist,
  album, duration, duration_diff, thumbnail, source, url}]}`.
- **Status:** `200`; `404` `File not found`; `400` (a `ReplaceError` message).
- Evidence: `downtify/web/routes/library_tools.py:195-279`.

#### API-08-02 — `GET /api/library/replace/protected`

- **Params:** `file` (required).
- **Response shape:** `{file, hand_replaced: {source, replaced_at}|null}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library_tools.py:282-288`.

#### API-08-03 — `DELETE /api/library/replace/protected`

- **Params:** `file` (required).
- **Behaviour:** forgets a hand-made replacement marker so the file may be
  auto-replaced again.
- **Response shape:** `{file, forgotten}`.
- **Status:** `200`; `500` `Library not ready`.
- Evidence: `downtify/web/routes/library_tools.py:291-300`.

#### API-08-04 — `POST /api/library/replace/upload`

- **Params:** `file`, `name`. **Body:** raw upload bytes.
- **Behaviour:** replaces a track's audio with an uploaded file, running the same
  conversion/validation as a download.
- **Response shape:** `{file, duration_before, duration_after, converted,
  hand_replaced}`.
- **Status:** `200`; `400`; `413` `The file is too large`; `400` `The file is
  empty`; `409` `This track is already being replaced`.
- Evidence: `downtify/web/routes/library_tools.py:303-437`.

#### API-08-05 — `POST /api/library/replace`

- **Body:** `{file, video_id}` — `video_id` MUST match `^[A-Za-z0-9_-]{11}$`.
- **Behaviour:** queues a replacement download for the file.
- **Response shape:** `{job_id, file}`.
- **Status:** `200`; `400` `file is required`; `400` `Unknown video`; `500`
  `Downloader not ready`; `409` when a replacement for that file is already
  running.
- Evidence: `downtify/web/routes/library_tools.py:440-650,107`.

#### API-08-06 — `POST /api/library/lyrics/offset`

- **Auth:** requires a signed-in user; otherwise `401` `Sign in required`.
- **Body:** `{file, offset_ms}` (offset clamped to `MAX_LYRICS_SHIFT_MS`).
- **Behaviour:** shifts a `.lrc` sidecar's timestamps by the offset.
- **Response shape:** `{file, offset_ms, changed, synced}`.
- **Status:** `200`; `401` `Sign in required`; `400` (message naming the shift
  limit); `404` `File not found`; `409` `Could not rewrite the lyrics`; `404`
  `This song has no time-synced lyrics`.
- Evidence: `downtify/web/routes/library_tools.py:653-724`.

#### API-08-07 — `POST /api/library/compilation`

- **Body:** `{files: [...], compilation: bool}`.
- **Behaviour:** stamps (or clears) the compilation flag on the given files.
- **Response shape:** `{album, album_artist, compilation, changed, failed}`.
- **Status:** `200`; `500` `Library not ready`; `400` `files is required`; `400`
  `compilation must be true or false`; `404` `File not found: {file}`.
- Evidence: `downtify/web/routes/library_tools.py:727-840`.

#### API-08-08 — `GET /api/library/upgrade`

- **Response shape:** upgrade status plus `categories`, `artwork_sources`,
  `deemix_available`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library_tools.py:843-847`.

#### API-08-09 — `GET /api/library/upgrade/jobs`

- **Params:** `status` (string filter), `limit` (int, ≥1, ≤1000, default 100).
- **Response shape:** the upgrade job history list; shape
  `unknown, see downtify/upgrade/runner.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library_tools.py:850-902`.

#### API-08-10 — `POST /api/library/upgrade/scan`

- **Behaviour:** starts an upgrade scan job.
- **Status:** `200`; `409` `A library upgrade is already running`.
- Evidence: `downtify/web/routes/library_tools.py:905-926`.

#### API-08-11 — `POST /api/library/upgrade/start`

- **Body:** `{categories}`.
- **Behaviour:** starts an upgrade run job for the chosen categories.
- **Status:** `200`; `409` when a library upgrade is already running.
- Evidence: `downtify/web/routes/library_tools.py:929-942`.

#### API-08-12 — `POST /api/library/upgrade/pause`

- **Behaviour:** requests the running upgrade to pause.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library_tools.py:945-949`.

#### API-08-13 — `POST /api/library/upgrade/resume`

- **Behaviour:** resumes a paused upgrade.
- **Status:** `200`; `409` on a `RuntimeError` (cannot resume in this state).
- Evidence: `downtify/web/routes/library_tools.py:952-971`.

#### API-08-14 — `POST /api/library/upgrade/cancel`

- **Behaviour:** cancels the running upgrade.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library_tools.py:974-1007`.

#### API-08-15 — `GET /api/library/upgrade/music-videos`

- **Response shape:** `{total, shared, found: [{file, song_title, song_artist,
  album, video_id, video_title, video_artist, seconds, official, kind,
  found_at}]}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/library_tools.py:1010-1031`.

#### API-08-16 — `POST /api/library/upgrade/music-videos/discard`

- **Body:** `{files: [...]}` or `{all: true}`.
- **Behaviour:** discards found music-video matches.
- **Response shape:** `{removed, total}`.
- **Status:** `200`; `400` `Name the songs in "files", or send "all": true`.
- Evidence: `downtify/web/routes/library_tools.py:1034-1063`.

#### API-08-17 — `GET /api/library/loudness`

- **Auth:** requires a signed-in user; otherwise `401` `Sign in required`.
- **Params:** `file` (required, min length 1).
- **Response shape:** the loudness profile, or `{state: 'unanalysed', gain_db:
  0.0}`, or `{state: 'unavailable', gain_db: 0.0}`.
- **Status:** `200`; `401` `Sign in required`; `404` `Track not found`.
- Evidence: `downtify/web/routes/library_tools.py:1066-1083`.

#### API-08-18 — `GET /api/library/loudness/status`

- **Auth:** admin only; otherwise `403` `This needs an admin`.
- **Behaviour:** reports the loudness analyser's status.
- **Status:** `200`; `403` `This needs an admin`; `503` `Starting up`.
- Evidence: `downtify/web/routes/library_tools.py:1086-1125`.

#### API-08-19 — `POST /api/library/loudness/{action}`

- **Auth:** admin only.
- **Path param:** `action` — `start`, `resume`, or `pause`.
- **Behaviour:** controls the loudness analysis job.
- **Status:** `200`; `403` `This needs an admin`; `503` `Starting up`; `409` `An
  analysis is already running`; `404` `Unknown action`.
- Evidence: `downtify/web/routes/library_tools.py:1128-1256`.

#### API-08-20 — `GET /api/library/song-details`

- **Params:** `file` (default `''`).
- **Response shape:** `{file: {stored, path, exists, size, modified}, tags: {...},
  ids: {spotify, content_key}, provider, watches, navidrome: {enabled, saved_id?,
  saved_by?}}`.
- **Status:** `200`; `404` `Not a library file`.
- Evidence: `downtify/web/routes/library_tools.py:1313-1319`;
  `downtify/library/song_details.py:108-213`.

#### API-08-21 — `GET /api/library/song-details/navidrome`

- **Behaviour:** checks whether the file is present in Navidrome.
- **Response shape:** `{saved: {id, found, title, artist, path}|null, match}`.
- **Status:** `200`; `409` `navidrome_off`; `502` `navidrome_unreachable`.
- Evidence: `downtify/web/routes/library_tools.py:1322-1344`;
  `downtify/library/song_details.py:192`.

---

## Compatibility & deviations

- **Library-only guard.** Every route here MUST be refused in library-only mode;
  loudness status/control MUST additionally require an admin. Evidence:
  `downtify/web/routes/library.py:96`; `downtify/web/routes/library_tools.py:105,1086,1128`.
- **Async maintenance.** External sync, upgrade and loudness work MUST run as
  registered jobs polled by the client, not inline. Evidence:
  `downtify/web/routes/library_tools.py:1259`.
- **Conditional GET.** `summary`, `albums` and `artists` MUST be served through
  the JSON ETag middleware. Evidence: `downtify/web/etag.py` (see
  `13-mobile-api.md:93-97`).
- **Error details.** The exact detail strings quoted above are part of the
  observed contract and SHOULD be preserved.
- **Compatibility target.** All paths are unversioned `/api/...`; there is no
  `/api/v1` equivalent for these tools.

## Open questions

- `Q-1` — The reconcile result shape (API-07-01) beyond `likes_updated` is not
  enumerated: `unknown, see downtify/library/reconcile.py`.
- `Q-2` — The external folder-sync job snapshot shape (API-07-02/03) is not
  captured: `unknown, see downtify/library/external.py`.
- `Q-3` — The album-complete response shape (API-07-07) is not captured:
  `unknown, see downtify/web/routes/library.py`.
- `Q-4` — The usage report shape (API-07-12/13) is not captured: `unknown, see
  downtify/library/usage.py`.
- `Q-5` — The upgrade status/`categories`/`artwork_sources`/`deemix_available`
  value space and the upgrade job-history row shape (API-08-08/09) are not
  captured: `unknown, see downtify/upgrade/runner.py`.
- `Q-6` — The `tags`/`ids`/`provider`/`watches` field set in song details
  (API-08-20) is summarised, not exhaustively enumerated: `unknown, see
  downtify/library/song_details.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/library.py` | 96, 99-153, 156-220, 223-254, 257-282, 285-312, 315-424, 427-490, 493-549 |
| `downtify/web/routes/library_tools.py` | 105, 107, 119, 195-300, 303-437, 440-650, 653-724, 727-840, 843-1007, 1010-1063, 1066-1125, 1128-1256, 1259, 1313-1344 |
| `downtify/library/catalog.py` | 112, 213, 404, 464, 552, 643, 884, 930, 978, 1040 |
| `downtify/library/visibility.py` | 45-47, 79, 131, 313-356 |
| `downtify/library/song_details.py` | 108-213 |
| `downtify/library/usage.py` | — |
| `downtify/upgrade/runner.py` | — |
| `downtify/web/etag.py` | see 13-mobile-api.md:93-97 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
