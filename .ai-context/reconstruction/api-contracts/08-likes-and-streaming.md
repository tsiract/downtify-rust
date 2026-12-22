# Likes and streaming (API-10, API-11)

**Purpose.** This document specifies two small but load-bearing web surfaces: the
**likes/stars** routes (API-10) that list and toggle a user's liked tracks — a like
is realised on disk as a "liked" M3U playlist — and the **YouTube-audio streaming**
routes (API-11) that let the player play a video by its video id before (or
without) a library file existing. It also records the shared **transcode** engine
that other surfaces (mobile, Subsonic) use to serve library tracks in a chosen
format/bitrate. The rebuild team needs this because likes couple the database and
the filesystem and broadcast live updates, and because there are two distinct
streaming paths — YouTube passthrough by video id here, and library-file
transcoding elsewhere — that must not be conflated.

Half 1 describes the interfaces in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence.

Evidence base: `downtify/web/routes/likes.py`, `downtify/services/likes.py`,
`downtify/web/routes/stream.py`, `downtify/player/stream.py`,
`downtify/player/transcode.py`, `downtify/playlists/likes.py`,
`downtify/web/routes/mobile.py`.

## Scope

- **In scope:** the routes registered by `downtify/web/routes/likes.py` and
  `downtify/web/routes/stream.py` (both behind the library-only guard), the
  liked-playlist sync, and the shared transcode engine in `downtify/player/transcode.py`.
- **Out of scope:** the likes feature as exposed on mobile (`13-mobile-api.md`
  API-20-18/19), the library **transcode** stream surface
  (`GET|HEAD /api/v1/tracks/{id}/stream`, documented in `13-mobile-api.md`
  API-20-20; the Subsonic equivalent in `15-subsonic.md`), and general file routes
  (`16-file-routes.md`).
- **Compatibility target:** the web app's unversioned `/api/...` contract. The
  transcode engine is a shared internal contract; its observable output is the
  `X-Downtify-Transcoded` header emitted by the consuming routes.

---

## Half 1 — Capability layer

### Capability summary

API-10 (likes) lets a caller:

1. **List likes** — the liked files, a count, and the liked playlist name.
2. **Toggle a like** — like or unlike one file.
3. **Clear likes** — remove every like.

API-11 (streaming) lets a caller:

1. **Resolve a stream URL** for a YouTube video id.
2. **Fetch the audio** for that id (proxied, cached on disk).
3. **Prefetch** so the next play is instant.

### Domain concepts

- **A like is a playlist entry.** Liking a file records it in the database and
  re-syncs the special "liked" M3U playlist; the playlist name is the sanitized
  constant `Downtify Liked Songs`. Evidence:
  `downtify/playlists/likes.py:41,330`; `downtify/web/routes/likes.py:39-53`.
- **Live updates.** A change to likes broadcasts `{'type': 'likes', 'count': ...}`.
  Evidence: `downtify/services/likes.py:65`.
- **Two streaming paths.**
  - API-11 addresses audio by **YouTube video id** and proxies it through a disk
    stream cache; it is not the library player.
  - Library tracks are streamed (optionally transcoded) by other surfaces:
    `GET|HEAD /api/v1/tracks/{track_id}/stream` (`13-mobile-api.md` API-20-20) and
    Subsonic (`15-subsonic.md`). Transcoding here yields a converted copy and the
    response says so via `X-Downtify-Transcoded: {fmt}/{kbps}` or
    `X-Downtify-Transcoded: no`. Evidence:
    `downtify/web/routes/mobile.py:741-794`.

---

## Half 2 — Technology record

**Framework.** Both routers are part of the same **FastAPI** (ASGI/Starlette)
application; responses are JSON except the media response of
`GET /api/stream/file`, which is a `FileResponse`. Evidence:
`downtify/web/routes/likes.py:36`; `downtify/web/routes/stream.py:43`.

**Route guard / scope.** Both routers declare
`APIRouter(dependencies=[Depends(deps.library_only_guard)])`. Likes scope is
resolved by `likes_scope(request)` (admin = all users). Evidence:
`downtify/web/routes/likes.py:36`; `downtify/services/likes.py:88`.

**YouTube fetch.** `downtify/player/stream.py` shells out to **yt-dlp** with the
format selector `bestaudio[ext=m4a]/bestaudio/best`, validates the 11-character
video id (`^[A-Za-z0-9_-]{11}$`), and caches downloads under
`<data_dir>/stream_cache`. Evidence: `downtify/player/stream.py:50,147,482`.

**Transcode engine.** `downtify/player/transcode.py` converts a library file with
**ffmpeg** into one of `FORMATS` (`opus`/`audio/ogg` `.opus`, `aac`/`audio/mp4`
`.m4a`, `mp3`/`audio/mpeg` `.mp3`) at one of `BITRATES` (96, 128, 160, 192, 256,
320 kbps), caching results under `<data>/transcode_cache`. It serves the original
unchanged (`serve_original`) when the source is already lossy and no larger than
the target. Evidence: `downtify/player/transcode.py:47,56,68,109,189`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-10-01 | `GET /api/likes` | library guard | no |
| API-10-02 | `PUT /api/likes` | library guard | no |
| API-10-03 | `POST /api/likes/clear` | library guard | no |
| API-11-01 | `GET /api/stream` | library guard | no |
| API-11-02 | `GET /api/stream/file` | library guard | no |
| API-11-03 | `POST /api/stream/prefetch` | library guard | yes (queued) |

Evidence: `downtify/web/routes/likes.py:39,56,114`;
`downtify/web/routes/stream.py:46,77,146`.

### Per-operation detail

#### API-10-01 — `GET /api/likes`

- **Response shape:** `{files, count, playlist}` — `playlist` is the sanitized
  liked-playlist name (`Downtify Liked Songs`).
- **Status:** `200`.
- Evidence: `downtify/web/routes/likes.py:39-53`;
  `downtify/playlists/likes.py:41`; `downtify/playlists/m3u.py:121`.

#### API-10-02 — `PUT /api/likes`

- **Body:** `{file, liked}` — `file` required; `liked` defaults to `true`.
- **Behaviour:** liking resolves the file in the library (or `404 File not found`),
  reads its metadata, records the like, re-syncs the liked playlist, and broadcasts
  the change. Idempotent.
- **Response shape:** `{file, liked, count}`.
- **Status:** `200`; `400` `file is required`; `404` `File not found`.
- Evidence: `downtify/web/routes/likes.py:56-111`;
  `downtify/services/likes.py:47,65`.

#### API-10-03 — `POST /api/likes/clear`

- **Behaviour:** clears every like for the caller's scope; the count returns to 0.
- **Response shape:** `{cleared, count: 0}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/likes.py:114-125`;
  `downtify/services/likes.py:80`.

#### API-11-01 — `GET /api/stream`

- **Params:** `video_id` (required, 1–64 chars).
- **Behaviour:** resolves a playable YouTube audio URL for the id.
- **Response shape:** `{url}`.
- **Status:** `200`; `400` (malformed video id); `503` (YouTube unreachable).
- Evidence: `downtify/web/routes/stream.py:46-74`.

#### API-11-02 — `GET /api/stream/file`

- **Params:** `video_id` (required), `duration` (float, ≥0, default 0).
- **Behaviour:** streams the (cached or freshly downloaded) audio file for the id
  through the disk stream cache. Records stream-fetch traffic for ownership
  accounting. Media type is chosen by `media_type_for(path)`.
- **Response shape:** the audio file (`FileResponse`), filename `{vid}{suffix}`.
- **Status:** `200`; `400` (malformed or too-long video id); `503` `Streaming is
  not ready yet`.
- Evidence: `downtify/web/routes/stream.py:77-143`;
  `downtify/player/stream.py:160,181,194,199`.

#### API-11-03 — `POST /api/stream/prefetch`

- **Body:** `{video_id}`.
- **Behaviour:** queues a background prefetch of the id so the next play is cached.
- **Response shape:** `{queued: true}`.
- **Status:** `200`; `400` (malformed video id); `503` (`Streaming is not ready
  yet`).
- Evidence: `downtify/web/routes/stream.py:146-173`.

### Transcode engine (shared, consumed by other surfaces)

The engine is not a route of its own but a shared capability:

- **Capability probe.** `Transcoder.capability()` reports `{available,
  formats: sorted(FORMATS), bitrates: list(BITRATES)}`; a consuming route answers
  `501 Transcoding is not available` when unavailable. Evidence:
  `downtify/player/transcode.py:189`; `downtify/web/routes/mobile.py:768`.
- **Bitrate/format validation.** An unknown format is rejected with
  `400 Unknown format`; `bitrate` is normalised via `normalize_bitrate`.
  Evidence: `downtify/web/routes/mobile.py:765`;
  `downtify/player/transcode.py:93`.
- **Original passthrough.** A lossy source no larger than the target is served
  unchanged and the response marks `X-Downtify-Transcoded: no`; otherwise
  `X-Downtify-Transcoded: {fmt}/{kbps}`. Evidence:
  `downtify/web/routes/mobile.py:781,789`; `downtify/player/transcode.py:109`.
- **Bounds.** Default concurrency 2, cache size 2 GiB, timeout 300 s. Evidence:
  `downtify/player/transcode.py:49,51,53`.
- **Caching.** Media responses carry `Cache-Control: private, max-age=604800`.
  Evidence: `downtify/web/routes/mobile.py:60`.

---

## Compatibility & deviations

- **A like is persisted two ways.** Liking MUST record the like *and* re-sync the
  liked M3U playlist; the playlist name is fixed (`Downtify Liked Songs`).
  Evidence: `downtify/playlists/likes.py:41,330`;
  `downtify/web/routes/likes.py:81-111`.
- **Live updates.** A like change MUST broadcast `{'type': 'likes', 'count': ...}`.
  Evidence: `downtify/services/likes.py:65`.
- **Two streaming paths MUST stay distinct.** API-11 is YouTube-audio-by-video-id;
  library-track transcoding lives on the mobile/Subsonic surfaces. Evidence:
  `downtify/web/routes/stream.py:46-143`; `downtify/web/routes/mobile.py:741-794`.
- **Transcode headers.** A transcoding surface MUST emit `X-Downtify-Transcoded`
  (format/bitrate, or `no` on passthrough). Evidence:
  `downtify/web/routes/mobile.py:781,789`.
- **Stream cache location.** The stream cache lives at `<data_dir>/stream_cache`;
  size and concurrency come from `DOWNTIFY_STREAM_CACHE_MB` /
  `DOWNTIFY_STREAM_CONCURRENCY`. Evidence: `downtify/player/stream.py:482`.

## Open questions

- `Q-1` — Whether `POST /api/stream/prefetch` has a bounded return beyond
  `{queued: true}` is not captured: `unknown, see downtify/web/routes/stream.py:146-173`.
- `Q-2` — The exact stream-fetch traffic accounting call
  (`ownership.record_stream_fetch_traffic`) return value is not documented here:
  `unknown, see downtify/web/routes/stream.py:77-143`.
- `Q-3` — The likes scope semantics for admin callers (all users vs admin scope)
  are summarised from `likes_scope`/`admin_like_scope`; the full resolution is not
  restated: `unknown, see downtify/services/likes.py:31,88`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/likes.py` | 36, 39-53, 56-111, 114-125 |
| `downtify/services/likes.py` | 31, 47, 65, 80, 88 |
| `downtify/playlists/likes.py` | 41, 330 |
| `downtify/playlists/m3u.py` | 121 |
| `downtify/web/routes/stream.py` | 46-74, 77-143, 146-173 |
| `downtify/player/stream.py` | 50, 147, 160, 181, 194, 199, 482 |
| `downtify/player/transcode.py` | 47, 49, 51, 53, 56, 68, 93, 109, 189 |
| `downtify/web/routes/mobile.py` | 60, 741-794 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
