# Mobile API (`/api/v1`)

**Purpose.** This document specifies the versioned JSON API that the first-party
mobile apps call: a compact, track-id-addressed surface for listing the library,
reading and editing playlists, liking songs, streaming and covering audio, editing
tags, and signing short-lived URLs for players that cannot send a token. It exists
so the apps have their own stable contract (`api_version` in `GET /api/server/info`)
separate from the web app's `/api/...` routes, which the bundled web UI depends on
and which therefore do not change. Everything here is addressed by **track id**,
never by file path.

Half 1 describes the interface in domain terms (the capability layer); Half 2 names
the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/mobile.py`,
`downtify/library/mobile_track_ids.py`, `downtify/web/etag.py`,
`downtify/web/routers.py`, `downtify/auth/core.py`.

## Scope

- **In scope:** every route registered by the mobile router (`APIRouter(prefix=
  '/api/v1')`, evidence `downtify/web/routes/mobile.py:57`), the track-id scheme,
  the caching/ETag behaviour, the signed-URL scheme, and the shared error model.
- **Out of scope:** sign-in/pairing/discovery (`POST /api/auth/*`,
  `GET /api/server/info`), the WebSocket live channel (`/api/ws`), and the
  Trash and Download-policy families that also live under `/api/v1/` — those are
  documented in `14-trash-and-download-policy.md`.
- **Compatibility target:** API version **1** for the first-party apps. This
  document is behaviour, not code; no request/response type is invented.

---

## Half 1 — Capability layer

### Capability summary

The mobile API lets a signed-in app:

1. **Sync the library** — pull tracks added/changed since a cursor, plus the ids of
   removed tracks, in one resumable call.
2. **Read a track** — its metadata row, its lyrics (synced `.lrc` and embedded),
   its loudness profile.
3. **Work with playlists** — list them (with ownership/sharing/visibility state),
   create, delete, rename, add/remove/reorder tracks, mark favourite, follow and
   unfollow public ones, clear the "new" marker, and hide/show songs of imported
   playlists.
4. **Like songs** and list likes.
5. **Stream and download** audio (with optional transcode) and fetch **covers**.
6. **Sign URLs** so a player that cannot send a device token (e.g. a Cast
   receiver) can still fetch audio and covers for a bounded time.
7. **Edit tags** on one track or a batch of tracks, reporting per-track results.

Every read and write needs at least a paired-app (`client`) identity; write
operations additionally require a signed-in **user** (a device or session that
resolves to a user id).

### The track-id scheme (domain terms)

- A **track id** is an opaque string, stable across file moves and renames, minted
  and kept by the library sync feed (`downtify.library.sync`). The mobile surface
  never exposes file paths.
- Resolving a batch of incoming ids to files must preserve the **input order and
  duplicates** (the same id may legitimately appear twice in a playlist edit).
- A batch of incoming references has a hard cap (see `MAX_TRACKS_PER_EDIT` / 10 000).
- A reference that does not resolve, or resolves to a file the caller may not see,
  is reported as not found, without leaking whether the track exists for someone
  else.

---

## Half 2 — Technology record

**Framework.** The mobile surface is part of the same **FastAPI** (ASGI/Starlette)
application as the rest of the HTTP API, built by `build_app()`; the mobile router
is included from the ordered router tuple (`downtify/web/routers.py:83`). Responses
are JSON. Evidence: `downtify/web/routes/mobile.py:20-57`.

**Route guard / scope.** The router declares no dependency of its own; access is
decided by the global ranked-scope rule table `RULES` in the auth middleware. The
single rule `(_ALL, r'^/api/v1/', CLIENT)` requires at least the `client` scope for
every `/api/v1/...` route (all methods). The ranked scopes are `public < client <
user < admin`, and access is `held >= needed`. Write handlers then re-check that a
real user is behind the request (`deps.request_user_id`) and answer `401` when
none is. Evidence: `downtify/auth/core.py:84-99,1118`;
`downtify/web/routes/mobile.py:232-236,935-941`.

**Caching.** Media responses (audio, cover) carry `_PRIVATE_CACHE =
'private, max-age=604800'` (7 days). Evidence:
`downtify/web/routes/mobile.py:60,760,812`.

**Conditional GET.** `GET /api/v1/library` computes its own strong `ETag`
`"lib-{cursor}-{since}-{scope}"` and answers `304 Not Modified` when the client's
`If-None-Match` matches; it sets `Cache-Control: private, no-cache`. The general
`JsonETagMiddleware` (blake2b digest of the body) targets the web endpoints
(`/tracks`, `/playlists`, `/api/library/albums`, `/api/library/artists`,
`/api/library/summary`) and **not** the `/api/v1` tree. Evidence:
`downtify/web/routes/mobile.py:143-155`; `downtify/web/etag.py:18-80`.

**Media types.** Audio is served with a registered mime map (`_AUDIO_TYPES`) rather
than the system table, because players expect `audio/mpeg` etc. Evidence:
`downtify/web/routes/mobile.py:702-718`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-20-01 | `GET /library` | client | no |
| API-20-02 | `GET /tracks/{track_id}` | client | no |
| API-20-03 | `GET /tracks/{track_id}/lyrics` | client | no |
| API-20-04 | `GET /playlists` | client | no |
| API-20-05 | `POST /playlists` | client + user | no |
| API-20-06 | `DELETE /playlists` | client + user | no |
| API-20-07 | `POST /playlists/rename` | client + user | no |
| API-20-08 | `POST /playlists/tracks` | client + user | no |
| API-20-09 | `PUT /playlists/order` | client + user | no |
| API-20-10 | `GET /usernames` | client | no |
| API-20-11 | `GET /tracks/{track_id}/loudness` | client | no |
| API-20-12 | `PUT /playlists/favorite` | client | no |
| API-20-13 | `POST /playlists/follow` | client + user | no |
| API-20-14 | `DELETE /playlists/follow` | client + user | no |
| API-20-15 | `POST /playlists/seen` | client + user | no |
| API-20-16 | `GET /playlists/hidden` | client | no |
| API-20-17 | `POST /playlists/hidden` | client | no |
| API-20-18 | `GET /likes` | client | no |
| API-20-19 | `PUT /likes` | client | no |
| API-20-20 | `GET\|HEAD /tracks/{track_id}/stream` | client | no (transcode inline) |
| API-20-21 | `GET\|HEAD /tracks/{track_id}/cover` | client | no |
| API-20-22 | `POST /sign` | client (paired device) | no |
| API-20-23 | `PATCH /tracks/{track_id}/metadata` | client + user | no |
| API-20-24 | `PATCH /tracks/metadata/batch` | client + user | no |

All paths are relative to the `/api/v1` prefix. Evidence:
`downtify/web/routes/mobile.py:57,122,158,164,172,266,279,301,327,429,492,507,515,
541,560,573,585,614,660,674,741,797,829,880,902`.

### Per-operation detail

#### API-20-01 — `GET /library`

- **Params:** `since` (int, ≥0, default 0); `refresh` (bool, default false).
- **Behaviour:** `refresh=true` rescans the folder now (pull-to-refresh) before
  answering; otherwise the cached scan is used. The response reports tracks added
  or changed since `since` and the ids of tracks removed.
- **Response shape:** `{cursor, full, tracks, deleted}`. `full: true` means `tracks`
  is the whole library (first sync, or a cursor too old to answer) — the client
  MUST replace everything it has. `tracks` is a list of library sync rows (shape
  `unknown, see downtify/library/sync.py`; a row carries at least `file`, `title`,
  `artist`, `artists`, `album`, `album_artist`, `compilation`, `track_number`,
  `year`, `duration`, `codec`, `bitrate`, `sample_rate`, `channels`, `explicit`,
  `has_cover`, `added`, `size`, `playlists`, `hidden_by`). Visibility is applied:
  an admin sees everything, a normal user sees what an admin did not hide.
- **Headers:** `ETag: "lib-{cursor}-{since}-{scope}"`; `Cache-Control: private,
  no-cache`. If `If-None-Match` equals the ETag the server answers `304` with the
  same ETag.
- **Status:** `200`, `304`.
- Evidence: `downtify/web/routes/mobile.py:122-155`; row fields observed at
  `downtify/web/routes/files.py:104-113`.

#### API-20-02 — `GET /tracks/{track_id}`

- **Response:** the track's library sync row (same shape as a `tracks` entry above).
- **Status:** `200`; `404` when the id is unknown, the file is gone, or the caller
  may not see it. `503` while the library sync is still starting up.
- Evidence: `downtify/web/routes/mobile.py:75-116,158-161`.

#### API-20-03 — `GET /tracks/{track_id}/lyrics`

- **Response:** `{synced, plain}` — the `.lrc` sidecar and the embedded lyrics;
  either may be empty.
- **Status:** `200`; `404` (unknown/unreadable track as above).
- Evidence: `downtify/web/routes/mobile.py:164-169`.

#### API-20-04 — `GET /playlists`

- **Response:** a list of objects, one per visible playlist, each with:
  `name`, `display_name`, `liked`, `manual`, `count`, `cover`, `track_ids`,
  `owner`, `visibility`, `mine`, `followed`, `can_edit_tracks`, `favorite`,
  `shared_with_me`, `new`, `hidden_count`; and, only for the caller's own
  playlists, `shared_with` and `editors`. `cover` is a path for
  `GET /playlist-cover?file=` or `''`. `visibility` is `private`, `shared` or
  `public`.
- **Visibility:** a user sees their own playlists (and their own likes as the liked
  one), playlists shared with them (`shared_with_me`; `new` until opened) and
  public ones (followed, plus — unless *Show public playlists* is off — the rest).
- **Status:** `200`.
- Evidence: `downtify/web/routes/mobile.py:172-229`.

#### API-20-05 — `POST /playlists`

- **Body:** `{name}` — required, non-empty.
- **Response:** `{name, manual, count, track_ids}` (plus `added`/`removed`/`already`
  when present).
- **Status:** `200`; `400` when `name` is missing/blank; `401` when no signed-in
  user.
- Evidence: `downtify/web/routes/mobile.py:232-276`.

#### API-20-06 — `DELETE /playlists`

- **Params/body:** `name` (query `?name=` or JSON `{name}`).
- **Behaviour:** deletes a **Library** playlist only; its songs stay in the
  library. An imported playlist and the liked one are refused.
- **Response:** `{name, deleted: true}`.
- **Status:** `200`; `400` (no name); `401`; `403` (only a Library playlist can be
  deleted).
- Evidence: `downtify/web/routes/mobile.py:279-298,521-532`.

#### API-20-07 — `POST /playlists/rename`

- **Body:** `{name, new_name}` — both required, non-empty.
- **Response:** `{name, manual, count, track_ids, previous}`.
- **Status:** `200`; `400`; `401`; `403` (only a Library playlist can be renamed).
- Evidence: `downtify/web/routes/mobile.py:301-324`.

#### API-20-08 — `POST /playlists/tracks`

- **Body fields:** `name` (required); `add` (list of track ids); `remove` (list of
  track ids); `remove_entries` (list of `{track_id, occurrence}` with
  `occurrence` ≥ 0); `allow_duplicates` (bool).
- **Limits:** the combined count (`|add| + |remove| + |remove_entries|`) MUST NOT
  exceed `MAX_TRACKS_PER_EDIT` (10 000). Every id MUST be a non-empty string.
- **Response:** `{name, manual, count, track_ids}` (plus `added`/`removed`/
  `already` when present, as id lists).
- **Status:** `200`; `400` (`name` missing, a field of the wrong type, too many
  references, or an id that is not a string); `401`; `403` (only a Library
  playlist can be edited / only an editor may change it); `404` (a referenced
  track is unknown or invisible).
- Evidence: `downtify/web/routes/mobile.py:327-426`;
  `downtify/playlists/manual.py:33`.

#### API-20-09 — `PUT /playlists/order`

- **Body:** `{name, track_ids}` — `track_ids` is the new full order.
- **Limits:** `len(track_ids)` ≤ `MAX_TRACKS_PER_EDIT`; every id a non-empty
  string.
- **Response:** `{name, manual, count, track_ids}`.
- **Status:** `200`; `400`; `401`; `403`; `404`.
- Evidence: `downtify/web/routes/mobile.py:429-489`.

#### API-20-10 — `GET /usernames`

- **Response:** `{enabled, usernames}` — `usernames` lists everyone but the caller
  (names only; users cannot list accounts). `enabled` reflects the admin's *Allow
  users to share playlists* setting; when off, `usernames` is `[]`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/mobile.py:492-504`.

#### API-20-11 — `GET /tracks/{track_id}/loudness`

- **Response:** the track's playback loudness profile (shape
  `unknown, see downtify/tagging/loudness.py`).
- **Status:** `200`; `404` (unknown/unreadable track).
- Evidence: `downtify/web/routes/mobile.py:507-512`.

#### API-20-12 — `PUT /playlists/favorite`

- **Behaviour:** sets the same account preference as the web player (which playlist
  is favourited).
- **Response:** delegated to the playlists route (shape `unknown, see
  downtify/web/routes/playlists.py`).
- Evidence: `downtify/web/routes/mobile.py:515-518`.

#### API-20-13 — `POST /playlists/follow`

- **Body/params:** `{name}` (or `?name=`).
- **Behaviour:** follows a public playlist that is not the caller's own; it then
  tracks the owner's changes until the owner makes it private.
- **Response:** `{name, followed: true}`.
- **Status:** `200`; `400` (only public playlists can be followed); `401`.
- Evidence: `downtify/web/routes/mobile.py:541-557`.

#### API-20-14 — `DELETE /playlists/follow`

- **Params:** `?name=` (or body `{name}`). Idempotent.
- **Response:** `{name, followed: false}`.
- **Status:** `200`; `401`.
- Evidence: `downtify/web/routes/mobile.py:560-570`.

#### API-20-15 — `POST /playlists/seen`

- **Body/params:** `{name}`.
- **Behaviour:** clears the *new* marker of a playlist shared with the caller.
- **Response:** `{name, new: false}`.
- **Status:** `200`; `401`.
- Evidence: `downtify/web/routes/mobile.py:573-582`.

#### API-20-16 — `GET /playlists/hidden`

- **Params:** `?name=` (or body `{name}`).
- **Response:** `{name, songs: [{key, label, track_id, hidden_at}]}`, most recently
  hidden first. `track_id` is `''` once the song's file left the library; `key` is
  what a later `show` takes.
- **Status:** `200`; `400` (no name).
- Evidence: `downtify/web/routes/mobile.py:585-611`.

#### API-20-17 — `POST /playlists/hidden`

- **Body:** `{name, hide: [track_ids], show: [keys]}`.
- **Behaviour:** hide tracks from (or show again) an imported playlist of the
  caller's; a hidden song leaves the playlist and stays out on the next watch/link
  sync, but the track stays in the library.
- **Response:** `{name, hidden, keys, shown, restored, count, track_ids}` — `keys`
  undo the hide (pass them as `show`); `track_ids` is the playlist after the change.
- **Status:** `200`; `400` (no name); `404` (a hidden track id is unknown).
- Evidence: `downtify/web/routes/mobile.py:614-657`.

#### API-20-18 — `GET /likes`

- **Response:** `{track_ids}` — the liked tracks, most recently liked first.
- **Status:** `200`; `503` while starting up.
- Evidence: `downtify/web/routes/mobile.py:660-671`.

#### API-20-19 — `PUT /likes`

- **Body:** `{track_id, liked}` (`liked` defaults to true). Idempotent.
- **Response:** `{track_id, liked}` (the resulting state).
- **Status:** `200`; `400` (`track_id` missing); `404` (unknown track).
- Evidence: `downtify/web/routes/mobile.py:674-695`.

#### API-20-20 — `GET|HEAD /tracks/{track_id}/stream`

- **Params:** `format` (alias `fmt`; default `original`) — one of `opus`, `aac`,
  `mp3`, or `original`; `bitrate` (int kbps, default 0); `download` (bool).
- **Behaviour:** `original` serves the file as-is. A transcode format with a
  `bitrate` produces a converted copy — unless the original is already lossy and no
  bigger than the target, in which case the original is returned and the response
  says `X-Downtify-Transcoded: no` (otherwise `X-Downtify-Transcoded: {fmt}/{kbps}`).
  `download=true` adds a `Content-Disposition` attachment. Supports HTTP Range.
- **Headers:** `Cache-Control: private, max-age=604800`; `Cache-Control` set even on
  the transcoded path.
- **Status:** `200`; `400` (Unknown format); `501` when transcoding is not
  available; `500` on a transcode error; `499` when the client disconnects during a
  transcode (the transcode job is cancelled); `404` (unknown/unreadable track).
- Evidence: `downtify/web/routes/mobile.py:741-794`.

#### API-20-21 — `GET|HEAD /tracks/{track_id}/cover`

- **Params:** `size` (`'150' | '300' | '600'`, longest side in px; empty = full
  size).
- **Headers:** `ETag` (from the cover-thumb cache), `Cache-Control: private,
  max-age=604800`; `304` when `If-None-Match` matches.
- **Status:** `200`; `304`; `404` (No cover); `503` while starting up.
- Evidence: `downtify/web/routes/mobile.py:797-815`.

#### API-20-22 — `POST /sign`

- **Preconditions:** the caller MUST be a **paired app** (principal has a
  `device_id`); otherwise `400`.
- **Body:** `{items: [{path, params}], ttl}`. `items` MUST be a non-empty list of ≤
  500 entries. Each `path` MUST start with one of the signable prefixes
  (`/api/v1/tracks/`, `/downloads/`, `/media/`, `/cover`, `/playlist-cover`) and
  MUST NOT contain `..`; `params` MUST be an object. `ttl` is seconds, clamped to
  `[60, SIGNED_URL_MAX_TTL]` (24 h); default `SIGNED_URL_DEFAULT_TTL` (1 h).
- **Response:** `{urls: [...], expires_at}` (`expires_at` in epoch seconds = now +
  ttl).
- **Status:** `200`; `400` (not a paired app / bad items / unsignable path / bad
  params); `503` while starting up.
- Evidence: `downtify/web/routes/mobile.py:820-877`;
  `downtify/auth/core.py:119-120`.

#### API-20-23 — `PATCH /tracks/{track_id}/metadata`

- **Body:** an object with `changes` (validated tag changes) and optional
  `revision` (optimistic-concurrency guard).
- **Response:** `{id, ok: true}` on success; otherwise the per-track failure object
  (see API-20-24).
- **Status:** `422` (body not an object / invalid changes); `401` (no signed-in
  user); `409` (`Track changed; reload and try again` when `revision` mismatches);
  `404`.
- Evidence: `downtify/web/routes/mobile.py:880-899,932-996`.

#### API-20-24 — `PATCH /tracks/metadata/batch`

- **Body:** `{track_ids: [...], changes, revisions}` — `track_ids` MUST be 1–500
  **unique** non-empty strings; `revisions` an object mapping id → revision.
- **Behaviour:** applies the common `changes` to each id, reporting success or
  failure **per track** (one bad track does not fail the batch).
- **Response:** `{results: [{id, ok, status?, error?}]}`; a failure carries the HTTP
  status it would have had (`404`, `409`, `422`) and a message.
- **Status:** `200`; `422` (`track_ids` not a list / not 1–500 unique ids /
  `revisions` not an object / invalid changes); `401`.
- Evidence: `downtify/web/routes/mobile.py:902-996`.

### Track-id resolution (shared)

`POST /playlists/tracks`, `PUT /playlists/order` and the batch metadata endpoints
resolve ids through one helper: it validates the count (≤ 10 000) and type, looks
the ids up in chunks of 400, refreshes once if any id is missing (then gives up
with `404 Track not found`), applies visibility, and returns the file paths **in
input order, preserving duplicates**. Evidence:
`downtify/library/mobile_track_ids.py:14-70`.

Error detail strings raised by the helper: `Too many track references` (400),
`track_ids must be strings` (400), `Track not found` (404). Evidence:
`downtify/library/mobile_track_ids.py:30-40,61-62`.

---

## Compatibility & deviations

- **Versioned prefix.** `/api/v1` is deliberately separate from the web app's
  `/api/...`; `api_version` in `GET /api/server/info` tells an app which one a
  server speaks. Evidence: `downtify/web/routes/mobile.py:1-9`.
- **Track ids, not paths.** The surface MUST address tracks by id; a rebuilt
  implementation MUST keep ids stable across moves/renames. Evidence:
  `downtify/web/routes/mobile.py:6-8`.
- **Caching.** Audio and covers MUST carry `private, max-age=604800`; the library
  listing MUST use `private, no-cache` plus its own ETag/304. Evidence:
  `downtify/web/routes/mobile.py:60,148-155,812`.
- **Async stream cancellation.** A client disconnect during transcode is reported as
  `499` and cancels the transcode job. Evidence:
  `downtify/web/routes/mobile.py:726-780`.
- **Scope.** The whole `/api/v1` tree needs `client` scope or higher; several write
  handlers additionally require a resolved user (`401`). Evidence:
  `downtify/auth/core.py:1118`; `downtify/web/routes/mobile.py:232-236`.

## Open questions

- `Q-1` — The complete field set of the library sync row (used by `GET /library`
  and `GET /tracks/{id}`) is not enumerated here: `unknown, see
  downtify/library/sync.py`.
- `Q-2` — The loudness profile shape (API-20-11) is not captured: `unknown, see
  downtify/tagging/loudness.py`.
- `Q-3` — The exact `changes`/`revision` schema accepted by the metadata endpoints
  is validated by `downtify/tagging/metadata_edit.py`; the field list is not
  restated here. Evidence: `downtify/web/routes/mobile.py:943`.
- `Q-4` — The response shape of `PUT /playlists/favorite` is delegated to
  `downtify/web/routes/playlists.py` and is not restated: `unknown, see
  downtify/web/routes/playlists.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/mobile.py` | 57, 60, 75-116, 122-155, 158-169, 172-229, 232-426, 429-504, 507-518, 541-611, 614-657, 660-695, 702-718, 726-815, 820-877, 880-996 |
| `downtify/library/mobile_track_ids.py` | 14-70 |
| `downtify/web/etag.py` | 18-80 |
| `downtify/web/routers.py` | 83 |
| `downtify/auth/core.py` | 84-99, 119-120, 1118 |
| `downtify/playlists/manual.py` | 33 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
