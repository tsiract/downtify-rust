# Playlists (API-09)

**Purpose.** This document specifies the web routes that create, edit and organise
playlists, and the "batch" routes that reconcile imported (Spotify/Deezer)
playlists against the library. A caller can build a Library playlist by hand, set
its cover, reorder it, rename/copy/detach it, share it (private/shared/public) with
editors, hide songs from an imported playlist, favourite it, keep saved links, and
export an M3U. The imported-playlist "batches" report how much of a source
playlist is present and let the caller link or download the missing tracks. The
rebuild team needs this because playlists are the primary organising object in the
UI and their ownership/sharing/visibility rules are non-trivial. Two playlist
families exist side by side: **Library** playlists (editable, marked on disk) and
**imported** playlists (read-only here, owned by the importer).

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/playlists.py`, `downtify/playlists/manual.py`,
`downtify/playlists/m3u.py`, `downtify/playlists/mosaic.py`,
`downtify/playlists/external.py`, `downtify/playlists/saved_links.py`,
`downtify/playlists/hidden.py`, `downtify/services/access.py`.

## Scope

- **In scope:** every route registered by `downtify/web/routes/playlists.py`
  (`APIRouter(dependencies=[Depends(deps.library_only_guard)])`, evidence
  `downtify/web/routes/playlists.py:152`), the manual-playlist writer, the M3U
  exporter, the mosaic cover, saved links and hidden songs.
- **Out of scope:** the likes playlist as a *likes* feature (`08-likes-and-streaming.md`);
  the mobile playlist surface (`13-mobile-api.md`); library listing routes; the
  download queue.
- **Compatibility target:** the web app's unversioned `/api/...` contract, behind
  the library-only guard. Behaviour, not code; no request/response type is
  invented.

---

## Half 1 — Capability layer

### Capability summary

A caller can:

1. **Build a Library playlist** — create it (empty), add/remove/reorder tracks
   (with duplicate handling), rename, copy, and detach it from its source.
2. **Set its cover** — upload or clear a mosaic/explicit cover.
3. **Share it** — set `private`/`shared`/`public`, choose who it is shared with,
   and nominate editors among them.
4. **Import & reconcile** — list importable external playlists, import selected
   ones, and inspect a batch's missing/duplicate counts.
5. **Hide songs** from an imported playlist without deleting the audio.
6. **Favorite** a playlist (an account-level preference).
7. **Saved links** — store up to `MAX_SAVED_LINKS` named links with a cover.
8. **Export M3U** — write an `.m3u` for a set of resolved tracks.
9. **Download missing tracks** for an incomplete imported playlist.

### Ownership and sharing (domain terms)

- A playlist has an **owner**; only the owner (or an editor) may change a
  Library playlist's tracks/order. Evidence:
  `downtify/web/routes/playlists.py:339,432`.
- `visibility` is `private`, `shared`, or `public`. Sharing is gated by an admin
  setting (*Allow users to share playlists*); editors MUST be a subset of the
  people the playlist is shared with, and only Library playlists may have editors.
  Evidence: `downtify/web/routes/playlists.py:679-788`.
- The liked-songs playlist is special: it cannot be renamed or shared, and deleting
  it unlikes everything. Evidence: `downtify/web/routes/playlists.py:472,679,1198`.

### Manual vs imported playlists (domain terms)

- **Manual (Library) playlists** live under `Playlists/` as M3U files carrying the
  `#EXTDOWNTIFY:manual` marker, so editing them never touches the audio and
  deleting them never removes files. Evidence:
  `downtify/playlists/m3u.py:36`; `downtify/playlists/manual.py:1-6`.
- **Imported playlists** are read-only here; their tracks are refreshed from the
  source, and "hidden songs" are the only per-track edit allowed. Evidence:
  `downtify/web/routes/playlists.py:1165,1174`.
- Duplicate occurrences are addressed by `(file, occurrence)` pairs (the
  *occurrence*-th copy from 0). Evidence: `downtify/playlists/manual.py:67-84`.

---

## Half 2 — Technology record

**Framework.** The router is part of the same **FastAPI** (ASGI/Starlette)
application; responses are JSON. Evidence:
`downtify/web/routes/playlists.py:1-152`.

**Route guard / scope.** `APIRouter(dependencies=[Depends(deps.library_only_guard)])`
guards every route; per-route ownership is enforced with
`access.require_playlist_visible(name, request, manage=...)` and the admin check
`deps.request_is_admin(request)`. Evidence:
`downtify/web/routes/playlists.py:152`; `downtify/services/access.py`.

**Playlist storage.** Library playlists are M3U files written under `Playlists/`
with `#EXTDOWNTIFY:manual`; imported playlists are tracked in the playlist
catalog. The writer serialises all M3U rewrites with a module lock so concurrent
edits cannot clobber each other. Evidence:
`downtify/playlists/manual.py:20-33`; `downtify/playlists/m3u.py:36,107,121`.

**Live updates.** Writes that change the playlist set call
`announce_playlists_changed()`, which broadcasts `{'type': 'playlists_changed'}`
over the WebSocket channel. Evidence:
`downtify/web/routes/playlists.py:554`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-09-01 | `POST /api/library/playlists` | library guard | no |
| API-09-02 | `PUT /api/library/playlists/cover` | library guard + owner | no |
| API-09-03 | `DELETE /api/library/playlists/cover` | library guard + owner | no |
| API-09-04 | `GET /api/library/playlists/external` | library guard + user | no |
| API-09-05 | `POST /api/library/playlists/external` | library guard + user | no |
| API-09-06 | `POST /api/library/playlists/tracks` | library guard + owner/editor | no |
| API-09-07 | `PUT /api/library/playlists/order` | library guard + owner/editor | no |
| API-09-08 | `POST /api/library/playlists/rename` | library guard + owner | no |
| API-09-09 | `PUT /api/library/playlists/favorite` | library guard + user | no |
| API-09-10 | `GET /api/library/saved-links` | library guard | no |
| API-09-11 | `PUT /api/library/saved-links` | library guard | no |
| API-09-12 | `DELETE /api/library/saved-links` | library guard | no |
| API-09-13 | `PUT /api/library/playlists/visibility` | library guard + owner | no |
| API-09-14 | `POST /api/library/playlists/copy` | library guard + user | no |
| API-09-15 | `POST /api/library/playlists/detach` | library guard + owner | no |
| API-09-16 | `GET /api/library/playlists/details` | library guard | no |
| API-09-17 | `GET /api/library/playlists/diagnostics` | library guard | no |
| API-09-18 | `GET /api/library/playlists/hidden` | library guard | no |
| API-09-19 | `POST /api/library/playlists/hidden` | library guard + user | no |
| API-09-20 | `DELETE /api/library/playlist` | library guard + owner | no |
| API-09-21 | `GET /api/playlists/batches` | library guard | no |
| API-09-22 | `GET /api/playlists/batches/{spotify_playlist_id}` | library guard | no |
| API-09-23 | `POST /api/playlists/batches/{spotify_playlist_id}/link-existing` | library guard | no |
| API-09-24 | `DELETE /api/playlists/batches/{spotify_playlist_id}` | library guard | no |
| API-09-25 | `GET /api/playlists/incomplete` | library guard | no |
| API-09-26 | `POST /api/playlists/incomplete/download-missing` | library guard | yes (download) |
| API-09-27 | `POST /api/playlist/m3u` | library guard | no |

Evidence: `downtify/web/routes/playlists.py:155,179,219,245,280,339,432,472,561,
615,634,657,679,791,878,1074,1095,1165,1174,1198,1367,1378,1401,1539,1604,1617,1726`.

### Per-operation detail

#### API-09-01 — `POST /api/library/playlists`

- **Body:** `{name}`.
- **Behaviour:** creates an empty Library (manual) playlist.
- **Response shape:** `{name, manual: true, files, count}`.
- **Status:** `200`; `400` (a `ManualPlaylistError`, e.g. bad name).
- Evidence: `downtify/web/routes/playlists.py:155-176`;
  `downtify/playlists/manual.py:260`.

#### API-09-02 — `PUT /api/library/playlists/cover`

- **Params:** `name`. **Body:** raw image bytes.
- **Limits:** cover bytes ≤ `MAX_PLAYLIST_COVER_BYTES` (10 MiB).
- **Behaviour:** sets an explicit cover on a Library playlist.
- **Response shape:** `{ok: true}`.
- **Status:** `200`; `403` `Only a Library playlist can change its cover`; `413`
  `Cover image is too large`.
- Evidence: `downtify/web/routes/playlists.py:179-216`;
  `downtify/playlists/mosaic.py:148,227`.

#### API-09-03 — `DELETE /api/library/playlists/cover`

- **Params:** `name`.
- **Behaviour:** clears the explicit cover (reverts to the mosaic).
- **Response shape:** `{ok: true}`.
- **Status:** `200`; `403` (only a Library playlist can change its cover).
- Evidence: `downtify/web/routes/playlists.py:219-242`.

#### API-09-04 — `GET /api/library/playlists/external`

- **Auth:** requires a signed-in user; otherwise `401` `Sign in required`.
- **Behaviour:** lists importable external playlists.
- **Response shape:** `{playlists: [{source_id, revision, name, folder, files,
  count, missing, duplicates, imported_name}], warnings, truncated}`.
- **Status:** `200`; `401` `Sign in required`; `503` `Starting up`.
- Evidence: `downtify/web/routes/playlists.py:245-277`;
  `downtify/playlists/external.py:123`.

#### API-09-05 — `POST /api/library/playlists/external`

- **Auth:** requires a signed-in user.
- **Body:** `{selected: [{source_id, revision}]}` — 1 to 50 entries.
- **Behaviour:** imports the selected external playlists.
- **Response shape:** `{results: [{source_id, status, detail}]}` — `status` is one
  of `changed`, `unavailable`, `error`, `added`, `already_present`.
- **Status:** `200`; `400` `Choose between 1 and 50 playlists`.
- Evidence: `downtify/web/routes/playlists.py:280-336`.

#### API-09-06 — `POST /api/library/playlists/tracks`

- **Auth:** only the owner (or an editor) may change the playlist.
- **Body:** `{name, add: [...], remove: [...], remove_entries: [{file, occurrence}],
  allow_duplicates, source_playlist_url}`.
- **Limits:** combined edits ≤ `MAX_TRACKS_PER_EDIT` (10 000);
  `MAX_PLAYLIST_NAME_LEN` = 120.
- **Response shape:** `{name, manual, files, count, added, removed, already}`.
- **Status:** `200`; `403` `Only the owner can change this playlist`; `400`
  `Invalid playlist source URL`; `400` `Track not in the library: {path}`.
- Evidence: `downtify/web/routes/playlists.py:339-429`;
  `downtify/playlists/manual.py:33,67,335`.

#### API-09-07 — `PUT /api/library/playlists/order`

- **Auth:** only the owner (or an editor) may reorder.
- **Body:** `{name, files: [...]}` — the full new order.
- **Response shape:** `{name, manual, files, count}`.
- **Status:** `200`; `403` (only the owner); `400` `Send the new order`.
- Evidence: `downtify/web/routes/playlists.py:432-469`;
  `downtify/playlists/manual.py:387`.

#### API-09-08 — `POST /api/library/playlists/rename`

- **Body:** `{name, new_name, reset_display_name}`.
- **Limits:** name ≤ 120 characters.
- **Response shape:** `{name, manual, files, count}`.
- **Status:** `200`; `403` `Liked songs cannot be renamed`; `400` `Enter a name of
  at most 120 characters`; `409` `That playlist name is reserved`; `409` `A
  playlist with that name already exists`; `503` `Starting up`.
- Evidence: `downtify/web/routes/playlists.py:472-558`;
  `downtify/playlists/manual.py:31,430`.

#### API-09-09 — `PUT /api/library/playlists/favorite`

- **Auth:** requires a signed-in user; otherwise `401`.
- **Body:** `{name, favorite: bool}`.
- **Response shape:** `{name, favorite}`.
- **Status:** `200`; `401`; `400` `favorite must be a boolean`; `400` `name is
  required`.
- Evidence: `downtify/web/routes/playlists.py:561-612`.

#### API-09-10 — `GET /api/library/saved-links`

- **Params:** `url` (optional).
- **Response shape:** `{links, limit}` — `limit` is `MAX_SAVED_LINKS` (500).
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:615-631`;
  `downtify/playlists/saved_links.py:48`.

#### API-09-11 — `PUT /api/library/saved-links`

- **Body:** `{url, name, cover}`.
- **Limits:** `MAX_NAME_LENGTH` 200, `MAX_COVER_LENGTH` 2048, `MAX_URL_LENGTH`
  2048; at most `MAX_SAVED_LINKS` (500) links.
- **Status:** `200`; `400` `name and cover must be text`; `409` (a
  `SavedLinksFull` error when the cap is reached).
- Evidence: `downtify/web/routes/playlists.py:634-654`;
  `downtify/playlists/saved_links.py:48,68,73,94`.

#### API-09-12 — `DELETE /api/library/saved-links`

- **Params:** `url`.
- **Response shape:** `{url, removed}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:657-676`.

#### API-09-13 — `PUT /api/library/playlists/visibility`

- **Auth:** only the owner; sharing is gated by the admin setting.
- **Body:** `{name, visibility, shared_with, editors}`.
- **Response shape:** `{name, visibility, shared_with: [usernames], editors:
  [usernames]}`.
- **Status:** `200`; `400` `Unknown visibility`; `400` `Liked songs cannot be
  shared`; `403` `Sharing playlists is turned off`; `400` `This playlist has no
  owner to share it`; `400` `Unknown user {raw}`; `400` `Choose who to share the
  playlist with`; `400` `editors must be a list`; `400` `Only playlists made in
  the Library can have editors`; `400` `Editors must be among the people it is
  shared with`.
- Evidence: `downtify/web/routes/playlists.py:679-788`.

#### API-09-14 — `POST /api/library/playlists/copy`

- **Auth:** requires a signed-in user.
- **Body:** `{name, new_name?}`.
- **Behaviour:** copies a playlist the caller can see into a new Library playlist.
- **Response shape:** `unknown, see downtify/web/routes/playlists.py`.
- **Status:** `200`; `400`; `403`; `404` (`unknown`).
- Evidence: `downtify/web/routes/playlists.py:791-875`.

#### API-09-15 — `POST /api/library/playlists/detach`

- **Body:** `{name}`.
- **Behaviour:** detaches an imported playlist copy so it becomes editable.
- **Status:** `200`; `409` `This playlist can already be edited`.
- Evidence: `downtify/web/routes/playlists.py:878-1071`.

#### API-09-16 — `GET /api/library/playlists/details`

- **Params:** `name`.
- **Response shape:** `{name, providers: {file: provider}, navidrome: {enabled,
  unmatched}}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:1074-1092`.

#### API-09-17 — `GET /api/library/playlists/diagnostics`

- **Params:** `name`.
- **Response shape:** `unknown, see downtify/web/routes/playlists.py`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:1095-1162`.

#### API-09-18 — `GET /api/library/playlists/hidden`

- **Params:** `name`.
- **Response shape:** `{name, songs: [{key, label, file, present, hidden_at}]}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:1165-1171`.

#### API-09-19 — `POST /api/library/playlists/hidden`

- **Auth:** requires a signed-in user.
- **Body:** `{name, hide: [...], show: [...]}`.
- **Limits:** `MAX_SONGS_PER_EDIT` = 500.
- **Response shape:** `{name, hidden, keys, shown, restored, files, count}`.
- **Status:** `200`; `400` `Nothing to hide or show`; `409` `Songs are removed
  from a Library playlist, not hidden`.
- Evidence: `downtify/web/routes/playlists.py:1174-1195`;
  `downtify/playlists/hidden.py:52,111,359`.

#### API-09-20 — `DELETE /api/library/playlist`

- **Params:** `playlist_name`.
- **Behaviour:** deletes a Library playlist (keeping the audio). For the liked
  playlist it unlikes everything. Response reports affected playlists.
- **Response shape:** `{ok, playlist, files, deleted_count, released_count,
  failed_count, failed, playlists_affected, playlists_refresh_scheduled}`.
- **Status:** `200`; `403`; `404`.
- Evidence: `downtify/web/routes/playlists.py:1198-1364`.

#### API-09-21 — `GET /api/playlists/batches`

- **Response shape:** `{playlists, count}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:1367-1375`.

#### API-09-22 — `GET /api/playlists/batches/{spotify_playlist_id}`

- **Params:** `tracks` (bool, default false), `refresh` (bool, default false).
- **Response shape:** the batch detail (optionally with its tracks); shape
  `unknown, see downtify/playlists/batches.py`.
- **Status:** `200`; `404` `Playlist not found`.
- Evidence: `downtify/web/routes/playlists.py:1378-1398`.

#### API-09-23 — `POST /api/playlists/batches/{spotify_playlist_id}/link-existing`

- **Behaviour:** links already-downloaded library files to the batch's tracks.
- **Response shape:** `{linked, missing_count, playlist_name}`.
- **Status:** `200`; `500` `Downloader not ready`; `404` (playlist not found).
- Evidence: `downtify/web/routes/playlists.py:1401-1536`.

#### API-09-24 — `DELETE /api/playlists/batches/{spotify_playlist_id}`

- **Behaviour:** removes a batch (does not delete audio).
- **Status:** `200`; `400` `spotify_playlist_id required`; `500`; `404`.
- Evidence: `downtify/web/routes/playlists.py:1539-1601`.

#### API-09-25 — `GET /api/playlists/incomplete`

- **Response shape:** `{playlists, count}` — the batches that are not complete.
- **Status:** `200`.
- Evidence: `downtify/web/routes/playlists.py:1604-1614`.

#### API-09-26 — `POST /api/playlists/incomplete/download-missing`

- **Body:** `{spotify_playlist_id, playlist_url, generate_m3u}`.
- **Behaviour:** queues the missing tracks for download. If the batch is already
  complete it returns a no-op result.
- **Response shape:** complete → `{count: 0, message: 'Playlist already
  complete', catalog_linked, linked_from_library, playlist_refresh}`;
  otherwise plus `missing_count`, `playlist_name`, `linked_from_library`.
- **Status:** `200`; `500` `Downloader not ready`; `400` `spotify_playlist_id or
  playlist_url required`.
- Evidence: `downtify/web/routes/playlists.py:1617-1723`.

#### API-09-27 — `POST /api/playlist/m3u`

- **Body:** `{playlist_url, tracks}`.
- **Behaviour:** resolves the given tracks to files on disk and writes an `.m3u`;
  the manual marker is applied for Library playlists. Evidence
  `downtify/playlists/m3u.py:36`.
- **Response shape:** `{path, count}`.
- **Status:** `200`; `500`; `400` (one of `Invalid JSON`, `Invalid payload`,
  `Missing playlist_url`, `Not a Spotify, Deezer or YouTube Music playlist URL`,
  `tracks must be a list`, `No tracks resolved to a file on disk`); `502`.
- Evidence: `downtify/web/routes/playlists.py:1726-1792`.

---

## Compatibility & deviations

- **Two playlist families.** Manual/Library playlists (`#EXTDOWNTIFY:manual`) are
  editable and deleting them never deletes files; imported playlists are
  read-only and only support hidden songs. A rebuild MUST preserve this split.
  Evidence: `downtify/playlists/m3u.py:36`;
  `downtify/web/routes/playlists.py:1165,1174`.
- **Ownership.** Track/order edits MUST be limited to owner/editor; the liked
  playlist MUST reject rename and sharing. Evidence:
  `downtify/web/routes/playlists.py:339,432,472,679`.
- **Limits.** `MAX_SAVED_LINKS` 500, `MAX_TRACKS_PER_EDIT` 10 000,
  `MAX_PLAYLIST_NAME_LEN` 120, `MAX_SONGS_PER_EDIT` 500,
  `MAX_PLAYLIST_COVER_BYTES` 10 MiB. Evidence:
  `downtify/playlists/saved_links.py:48`; `downtify/playlists/manual.py:31,33`;
  `downtify/playlists/hidden.py:52`; `downtify/playlists/mosaic.py:148`.
- **Live updates.** Writes that change the playlist set MUST broadcast
  `playlists_changed`. Evidence: `downtify/web/routes/playlists.py:554`.
- **Concurrency.** All M3U rewrites MUST be serialised (a stale edit must not
  overwrite a newer one). Evidence: `downtify/playlists/manual.py:20-33`.

## Open questions

- `Q-1` — The copy (API-09-14) response shape is not captured: `unknown, see
  downtify/web/routes/playlists.py`.
- `Q-2` — The diagnostics (API-09-17) response shape is not captured: `unknown,
  see downtify/web/routes/playlists.py`.
- `Q-3` — The batch detail shape (API-09-22) is not captured: `unknown, see
  downtify/playlists/batches.py`.
- `Q-4` — The detach (API-09-15) response shape is not captured: `unknown, see
  downtify/web/routes/playlists.py`.
- `Q-5` — The exact `SavedLinksFull` error payload (API-09-11) is not captured:
  `unknown, see downtify/playlists/saved_links.py:68`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/playlists.py` | 152, 155-176, 179-242, 245-336, 339-469, 472-558, 554, 561-676, 679-788, 791-875, 878-1071, 1074-1092, 1095-1195, 1198-1364, 1367-1723, 1726-1792 |
| `downtify/playlists/manual.py` | 20-33, 67-84, 260, 335, 387, 430 |
| `downtify/playlists/m3u.py` | 36, 107, 121 |
| `downtify/playlists/mosaic.py` | 25, 148, 227 |
| `downtify/playlists/external.py` | 27, 123 |
| `downtify/playlists/saved_links.py` | 48, 68, 73, 94 |
| `downtify/playlists/hidden.py` | 52, 111, 359 |
| `downtify/playlists/batches.py` | — |
| `downtify/services/access.py` | — |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
