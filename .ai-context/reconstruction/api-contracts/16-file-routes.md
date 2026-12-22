# Library file routes (outside `/api`)

**Purpose.** This document specifies the raw file/listing surface the web player and
the first-party apps rely on: enumerate the library, read its metadata, serve audio,
covers and lyrics, delete files, and hand a multi-track selection to the browser as
a streamed ZIP. Most of these routes live **outside `/api`**, at the paths the web
app has served from the start, so a rebuilt implementation MUST keep those paths;
the two archive routes live under `/api/library/archive`. This surface serves bytes
and listings, not a typed JSON resource model.

Half 1 describes the interface in domain terms; Half 2 names the concrete
technology once, with evidence.

Evidence base: `downtify/web/routes/files.py`, `downtify/web/static.py`,
`downtify/library/archive.py`, `downtify/web/routers.py`, `downtify/auth/core.py`.

## Scope

- **In scope:** API-32 — `GET /list`, `GET /playlists`, `GET /tracks`,
  `GET /media/{file_path:path}`, `POST /api/library/archive`,
  `GET /api/library/archive/{token}`, `DELETE /delete`, `DELETE /delete/batch`,
  `GET /lyrics`, `GET /cover`, `GET /playlist-cover`; plus the `/downloads` static
  mount and SPA fallback that share the same file lookup.
- **Out of scope:** the typed JSON library API under `/api/...`, the mobile
  `/api/v1` surface, and the Trash family (when Trash is configured it intercepts
  `DELETE /delete*`; see `14-trash-and-download-policy.md`).
- **Compatibility:** these paths are part of the public web surface; their
  method+path MUST NOT change.

---

## Half 1 — Capability layer

The file surface lets a client:

1. **Enumerate** the library — a flat list of playable file paths, and a metadata
   listing with filters (playlist, artist, album, free-text, limit).
2. **Read a file** by its library path (covers the folders the `/downloads` static
   mount cannot).
3. **Download a selection** — prepare a ZIP of many tracks, then navigate to a
   single-use ticket that streams the archive.
4. **Delete** one track or many; the file leaves disk for an admin/last owner, or
   leaves the user's own library when others still own it.
5. **Read lyrics** (synced `.lrc` and embedded) and **covers** (embedded art, a
   playlist's own sidecar art), with thumbnails.
6. **Play audio** through the `/downloads` static mount, whose old URLs keep
   working after a verified audio replacement.

Visibility is applied everywhere: an admin sees everything, a normal user sees what
an admin did not hide, and trashed/relocated files are never served.

---

## Half 2 — Technology record

**Framework.** Part of the same **FastAPI** application; the file router is included
**last** in the ordered tuple, "as they were in `build_app`", and it is the only one
without a prefix. Evidence: `downtify/web/routes/files.py:1-51`;
`downtify/web/routers.py:104-106`.

**Route guard (scope).** Access comes from the global rule table `RULES`:

| Route | Method | Needs |
| --- | --- | --- |
| `/list`, `/tracks`, `/playlists`, `/lyrics`, `/cover`, `/playlist-cover` | GET | `client` |
| `/media/...`, `/downloads/...` | GET | `client` |
| `DELETE /delete`, `DELETE /delete/batch` | DELETE | `user` |
| `POST /api/library/archive` | POST | `user` |
| `GET /api/library/archive/{token}` | GET | `user` |

Evidence: `downtify/auth/core.py:1037,1044-1045,1115,1122-1125`;
`downtify/auth/core.py:1216-1232` (the protected-path prefixes).

**File lookup and safety.** All reads resolve through one helper (`read_library_file`)
that confines paths to the library roots (no traversal), and **rejects** anything
under the trash folder (`.downtify-trash`) or in the hidden set — a trashed or
relocated file is never served. Evidence: `downtify/web/static.py:25-35`;
`downtify/web/routes/files.py:145-160,386-395`.

### Operation index

| Sub-id | Method + path | Needs | Notes |
| --- | --- | --- | --- |
| API-32-01 | `GET /list` | client | flat path list; `?refresh=true` rescans |
| API-32-02 | `GET /playlists` | client | playlist listings |
| API-32-03 | `GET /tracks` | client | metadata rows with filters |
| API-32-04 | `GET /media/{file_path:path}` | client | serve a file by library path |
| API-32-05 | `POST /api/library/archive` | user | prepare a ZIP ticket |
| API-32-06 | `GET /api/library/archive/{token}` | user | stream the ZIP (single-use) |
| API-32-07 | `DELETE /delete` | user | delete one track |
| API-32-08 | `DELETE /delete/batch` | user | delete many |
| API-32-09 | `GET /lyrics` | client | `{synced, plain}` |
| API-32-10 | `GET /cover` | client | embedded cover, optional thumbnail |
| API-32-11 | `GET /playlist-cover` | client | a playlist's sidecar image |

Evidence: `downtify/web/routes/files.py:58,75,86,145,163,235,256,293,372,386,440`.

### Per-operation detail

#### API-32-01 — `GET /list`

- **Params:** `refresh` (bool, default false) — forces a rescan when true; otherwise
  the (briefly cached) directory scan is used.
- **Response:** a JSON array of **relative library paths** (strings). The set covers
  the downloads folder (recursively), slskd downloads left in place (`slskd/...`),
  configured extra folders (`ext/<id>/...`) and files known to the track index.
  Visibility is applied (admin-hidden files removed).
- **Status:** `200`.
- Evidence: `downtify/web/routes/files.py:58-72`.

#### API-32-02 — `GET /playlists`

- **Response:** a JSON array of playlist objects (shape `unknown, see
  downtify/playlists/listing.py`). A user sees their own playlists (and their own
  likes as the liked one) only; the tracks inside omit hidden songs.
- **Status:** `200`.
- Evidence: `downtify/web/routes/files.py:75-83`.

#### API-32-03 — `GET /tracks`

- **Params:** `playlist`, `artist`, `album`, `q` (free text), `limit`
  (0–`TRACK_QUERY_LIMIT_MAX` = 200; 0 = no cap).
- **Behaviour:** with `playlist` the tracks of that (visible) playlist; otherwise the
  whole visible library. `artist` matches every track that artist is credited on;
  `album` matches that album (of the given artist); `q` matches metadata; `limit`
  caps the subset.
- **Response:** a JSON array of rows, each with `file`, `title`, `artist`, `artists`,
  `album`, `album_artist`, `compilation`, `track_number`, `year`, `duration`,
  `codec`, `bitrate`, `sample_rate`, `channels`, `explicit`, `has_cover`, `added`,
  `size`, `playlists`, `hidden_by`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/files.py:86-142`; `downtify/library/catalog.py:111`.

#### API-32-04 — `GET /media/{file_path:path}`

- **Path:** `file_path` — a library path.
- **Behaviour:** serves the file's bytes; covers what the `/downloads` static mount
  cannot (slskd files under `slskd/...`, extra folders under `ext/<id>/...`).
- **Status:** `200`; `404` (File not found — unknown path, or under trash/hidden).
- **Evidence:** `downtify/web/routes/files.py:145-160`.

#### API-32-05 — `POST /api/library/archive`

- **Body:** `{files: [<library paths>]}` (embedded body, so the field is `files`).
- **Limits:** MUST be non-empty; MUST NOT exceed `MAX_ARCHIVE_FILES = 2000`.
- **Behaviour:** for a non-admin, files the user may not see are dropped (a selection
  that becomes empty is `404`). Entries are resolved and confined to the library
  roots. Returns a **single-use ticket** the browser then navigates to.
- **Response:** `{token, count, filename}`; `filename` =
  `downtify-library-YYYYMMDD-HHMMSS.zip`.
- **Status:** `200`; `400` (No files selected); `413` (too many files); `404`
  (No files found after resolution/filtering).
- Evidence: `downtify/web/routes/files.py:163-232`;
  `downtify/library/archive.py:36,83-87`.

#### API-32-06 — `GET /api/library/archive/{token}`

- **Behaviour:** claims the ticket (single use; `None` if unknown, already used or
  expired → `404`), then **streams** the ZIP (entries `ZIP_STORED`, ZIP64 allowed,
  chunked as built; unreadable files are skipped).
- **Response:** `application/zip` with `Content-Disposition: attachment;
  filename="<name>"` and `Cache-Control: no-store`; no `Content-Length`.
- **Status:** `200`; `404` (Archive expired or already downloaded).
- **Ticket TTL:** `TICKET_TTL_SECONDS = 300`.
- Evidence: `downtify/web/routes/files.py:235-253`;
  `downtify/library/archive.py:41-44,113-174`.

#### API-32-07 — `DELETE /delete`

- **Params:** `file` (query string, required).
- **Behaviour:** when a Trash store is configured this refuses with `409
  {code: 'trash_confirmation_required'}` (the operator must use the Trash family).
  Otherwise the ownership decision is applied: `foreign` → not yours; `release` →
  leave the user's own library while others keep it; else the file is deleted from
  disk. The action is logged, then the library is reconciled.
- **Response:** the ownership result (shape `unknown, see
  downtify/services/ownership.py`; at least `{deleted, error?, released?}`).
- **Status:** `200`; `409 {code: 'trash_confirmation_required'}`; `404`.
- Evidence: `downtify/web/routes/files.py:256-290`.

#### API-32-08 — `DELETE /delete/batch`

- **Body:** `{files: [...]}`.
- **Limits:** deduplicated (order-preserving); MUST NOT exceed `MAX_BATCH_DELETE =
  2000`.
- **Behaviour:** each file is deleted/released independently; one bad path does not
  stop the rest. Refused with `409` when Trash is configured.
- **Response:** `{deleted_count, released_count, failed_count, results}`.
- **Status:** `200`; `409 {code: 'trash_confirmation_required'}`; `413` (too many
  files).
- Evidence: `downtify/web/routes/files.py:293-369`; `downtify/library/delete.py:855`.

#### API-32-09 — `GET /lyrics`

- **Params:** `file` (query string, required).
- **Response:** `{synced, plain}` — the `.lrc` sidecar text and the embedded lyrics;
  either may be empty.
- **Status:** `200`; `404` (File not found).
- Evidence: `downtify/web/routes/files.py:372-383`.

#### API-32-10 — `GET /cover`

- **Params:** `file` (required); `size` (`'150' | '300' | '600'` → a cached scaled
  copy; empty/omitted → the full image).
- **Behaviour:** a requested size serves a thumbnail from the thumb cache; otherwise
  the embedded cover (via the cover cache, then extraction). A thumbnail is only
  produced when its source is known; a cover known only to the cache falls through
  to the full image.
- **Headers:** full image — `Cache-Control: public, max-age=86400`,
  `ETag: "<mtime seconds>"`; thumbnail — the thumb cache's `ETag` and
  `Cache-Control: public, max-age=86400`.
- **Status:** `200`; `404` (File not found / No embedded cover).
- Evidence: `downtify/web/routes/files.py:386-437`.

#### API-32-11 — `GET /playlist-cover`

- **Params:** `file` (required) — the path `GET /playlists` reports as `cover`.
- **Behaviour:** resolves and confines to the library folders; serves the sidecar
  image next to a playlist's M3U (unlike `/cover`, which reads an audio file's tags).
- **Headers:** `Cache-Control: no-cache`, `ETag: "<mtime_ns>"`.
- **Status:** `200`; `404` (File not found).
- Evidence: `downtify/web/routes/files.py:440-459`.

### Static mounts

- **`/downloads`** — `LibraryAudioFiles(StaticFiles)` serves library audio. An old
  playback URL keeps working after a verified audio replacement; a request for a
  hidden or trashed path is `404`, and on a `404` for a `GET`/`HEAD` the mount falls
  back to the shared file lookup and serves it if found. Evidence:
  `downtify/web/static.py:38-61`.
- **`/`** — `SPAStaticFiles(StaticFiles, html=True)` serves the compiled web GUI,
  falling back to `index.html` for unknown paths so SPA routing works. Files under
  `assets/` are content-hashed and served `Cache-Control: public, max-age=31536000,
  immutable` (`IMMUTABLE_ASSET`); HTML is `Cache-Control: no-cache` so an upgrade
  reaches the browser without a forced reload. Evidence:
  `downtify/web/static.py:21-22,64-84`.

### ZIP streaming internals

The archive is built **as it streams**: `zipfile.ZipFile` writes to a buffer with no
`seek`, so it emits data descriptors instead of rewinding (which is what a streamed
archive needs); each `_CHUNK_SIZE = 256*1024` chunk is yielded as it exists, so even
a multi-gigabyte selection never lands in memory or a temp file. Entries preserve
the library path, so per-playlist and artist/album folders survive the round trip.
Evidence: `downtify/library/archive.py:5-17,47-143`.

---

## Compatibility & deviations

- **Stable paths.** These routes are the historical web surface and MUST keep their
  exact method+path; the router is included last so nothing shadows them. Evidence:
  `downtify/web/routes/files.py:1-4`; `downtify/web/routers.py:104-106`.
- **Trash interception.** With Trash configured, both delete routes return `409
  {code: 'trash_confirmation_required'}`; a rebuild MUST preserve this hand-off.
  Evidence: `downtify/web/routes/files.py:261-264,307-310`.
- **Never serve trashed files.** The shared lookup rejects `.downtify-trash` and
  hidden paths; both the static mount and `/media`, `/cover`, `/lyrics` rely on it.
  Evidence: `downtify/web/static.py:25-35,41-61`.
- **Single-use archive tickets.** A ticket is claimed once and expires after 300 s;
  a rebuild MUST NOT allow reuse. Evidence:
  `downtify/library/archive.py:146-174`.

## Open questions

- `Q-1` — The playlist object shape returned by `GET /playlists` is not restated:
  `unknown, see downtify/playlists/listing.py`.
- `Q-2` — The ownership result shape returned by `DELETE /delete` (single) and the
  per-file entries in `DELETE /delete/batch` come from
  `downtify/services/ownership.py`; the field list beyond
  `{deleted, released, error}` is not enumerated here.
- `Q-3` — The full thumbnail-size rule (`normalize_size`) and the cover-thumb cache
  layout are in `downtify/tagging/cover_thumbs.py`; the accepted `size` values are
  `150`, `300`, `600` (others normalized). Evidence:
  `downtify/web/routes/files.py:42-44,398`.
- `Q-4` — `read_library_file` consults `state.audio_replacements` for old→new audio
  aliases; the alias store is outside this document's scope. Evidence:
  `downtify/web/static.py:28-29`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/files.py` | 1-56, 58-160, 163-253, 256-369, 372-459 |
| `downtify/web/static.py` | 21-35, 38-90 |
| `downtify/library/archive.py` | 5-44, 47-174 |
| `downtify/web/routers.py` | 104-106 |
| `downtify/auth/core.py` | 1037, 1044-1045, 1115, 1122-1125, 1216-1232 |
| `downtify/library/catalog.py` | 111 |
| `downtify/library/delete.py` | 855 |
| `downtify/tagging/cover_thumbs.py` | (size normalization) |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
