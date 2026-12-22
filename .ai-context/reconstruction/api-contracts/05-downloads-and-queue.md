# Downloads and the download queue

**Purpose.** This document specifies how music actually enters the library and how
the work is tracked: the endpoints that take a URL, a batch of songs, an album or an
imported CSV and turn them into download jobs, the music-video family that finds,
previews and saves a song's video, and the queue endpoints that report, pause,
resume and clear those jobs. The rebuild team needs this contract to reproduce the
job model (a queue keyed by song id, owned by users, visible per-account) and the
pause switch, because the frontend's Queue view, the download buttons and the
music-video picker all depend on these exact shapes.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology once, with evidence.

This document covers **two** parent groups: `API-05` (downloads) and `API-06` (the
download queue). Sub-ids use the group's own prefix.

Evidence base: `downtify/web/routes/downloads.py`, `downtify/web/routes/queue.py`,
`downtify/services/downloads.py`, `downtify/downloads/queue.py`,
`downtify/library/csv_import.py`, `downtify/library/library_only.py`,
`downtify/auth/core.py`.

## Scope

- **In scope:** the group `API-05` operations — `/api/download/url`, `/batch`,
  `/csv`, `/album` and the `/api/music-video*` family; the group `API-06`
  operations — `/api/queue`, `/api/queue/{missing,item,completed,state,pause,resume}`.
- **Out of scope:** search and URL resolution that precede a download (`API-04`);
  the library catalog and file serving; the playlist/watch families; the storage
  quota endpoints referenced by the guards here.
- **Compatibility target:** HTTP/JSON over one origin; both routers carry the shared
  library-only dependency. Where a response schema is not derivable it is marked
  `unknown, see <file>`.

---

## Half 1 — Capability layer

The download surface lets a caller:

1. **Download one song from a URL** — resolve a track URL (or a client-supplied
   resolved row), skip it if the library already has it, and either download it
   now (answering the filename) or fail with a typed error.
2. **Download a batch** — a list of songs, optionally backed by a playlist URL, a
   named playlist with a cover, generated as an M3U, saved as one album, or
   skipped when already owned; answers job ids to poll.
3. **Download an album** — every track of a YouTube Music album/browse URL from one
   shared tracklist, either waiting for the files or queueing jobs at once.
4. **Import a CSV** — a library-export file (Soundiiz, TuneMyMusic, Exportify…) sent
   as plain text, each row resolved like a free-text search.
5. **Work with music videos** — read the video saved for a song, stream it, list
   every saved video, take a poster, search a provider for a song's video, preview
   a video before saving it, get the song a video belongs to, and save a chosen
   video next to a song (admins to replace one).
6. **Watch and steer the queue (API-06)** — list jobs (own, or everyone's for an
   admin), list still-missing songs, clear the queue / completed jobs / one item,
   read the pause state, pause, and resume.

Domain model:

- A **download job** is keyed by `song_id` and carries a status
  (`queued` / `downloading` / `done` / `failed`) and a set of waiting users. An
  **admin sees every job**; a user sees their own and any shared job they are
  waiting on.
- **Async answers.** Long operations answer with `job_ids` (or the filename once
  done); progress is read back through `GET /api/queue`.
- **The pause switch** holds new downloads while running ones finish, and survives
  a restart; **Focus mode** separately holds only normal downloads.

---

## Half 2 — Technology record

**Framework.** FastAPI handlers on the app built by `build_app()`. Both routers
declare no prefix and add `dependencies=[Depends(deps.library_only_guard)]`.
Evidence: `downtify/web/routes/downloads.py:109`,
`downtify/web/routes/queue.py:42`.

**Job model.** Jobs live in an in-memory map keyed by `song_id`
(`state.download_jobs`); persistence of the pause switch and of failed jobs is
separate. Evidence: `downtify/web/routes/queue.py:57-83`;
`downtify/services/downloads.py:504-553`.

- Status values used in routing: `queued`, `downloading`, `done` (completed
  removal), plus a `failed` state; a `saved_failed` marker (`SAVED_FAILED`) is
  stripped from queue rows. Evidence: `downtify/web/routes/queue.py:75-80,171`;
  `downtify/services/downloads.py:385,679`.
- Job ownership: `job_users(job)` returns the sorted waiter set. Evidence:
  `downtify/services/downloads.py:545-553`.

**Queue pause.** `QueuePause.status()` returns `{paused, focus, state, active,
memory}` where `state` ∈ `running|pausing|paused` and `active` counts running
downloads. Evidence: `downtify/downloads/queue.py:46-48,187-195`.
`global_queue_status()` overlays a busy library upgrade when paused. Evidence:
`downtify/services/downloads.py:1317-1327`. Pause/resume broadcast a
`queue_state` WebSocket frame. Evidence:
`downtify/services/downloads.py:1445-1453`.

**Typed download errors.** `NoAudioMatchError` (no source match),
`TrackTooLongError` (over the configured length), `QuotaExceededError`
(storage quota, with `QUOTA_STATUS_CODE`), and library-only `409`. Evidence:
`downtify/web/routes/downloads.py:85-88,499-508,737`;
`downtify/services/downloads.py:811-812`.

**CSV import.** `parse_library_csv` accepts header aliases, caps at
`MAX_CSV_ROWS = 5000`, and raises `LibraryCsvError` for too many rows, no
title+artist columns, or no rows; rows become song dicts numbered `csv:<n>`, which
the route re-scopes to `csv:<token>:<n>` to keep imports distinct. Evidence:
`downtify/library/csv_import.py:27,29-54,59,77-142`;
`downtify/web/routes/downloads.py:591-601,648`.

**Music videos.** Backed by a video store, a poster cache and a preview cache;
posters are JPEGs taken with ffmpeg and cached with
`Cache-Control: private, max-age=604800`. Evidence:
`downtify/web/routes/downloads.py:204-225`.

### Scope anchors

- `POST /api/download/(url|batch|album)` → `CLIENT`. Evidence:
  `downtify/auth/core.py:1147`.
- `POST /api/download/csv` → `USER`. Evidence: `core.py:1053`.
- `GET /api/music-video(/file|/poster)?` and `GET /api/music-videos` → `CLIENT`;
  `GET /api/music-video/(search|preview|song)` → `CLIENT`;
  `POST /api/music-video/download` → `CLIENT`. Evidence:
  `core.py:1139-1145`.
- `GET /api/queue(/state)?` → `CLIENT`; `DELETE /api/queue*` → `USER`;
  `GET /api/queue/missing` → `USER`. Evidence: `core.py:1048,1051,1148`.
- `POST /api/queue/(pause|resume)` → `ADMIN`. Evidence: `core.py:1202`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-05-01 | `POST /api/download/url` | client | partly |
| API-05-02 | `POST /api/download/batch` | client | yes (job ids) |
| API-05-03 | `POST /api/download/csv` | user | yes (job ids) |
| API-05-04 | `POST /api/download/album` | client | yes (job ids) or block |
| API-05-05 | `GET /api/music-video` | client | no |
| API-05-06 | `GET /api/music-video/file` | client | no |
| API-05-07 | `GET /api/music-videos` | client | no |
| API-05-08 | `GET /api/music-video/poster` | client | no |
| API-05-09 | `GET /api/music-video/search` | client | no |
| API-05-10 | `GET /api/music-video/preview` | client | no |
| API-05-11 | `GET /api/music-video/song` | client | no |
| API-05-12 | `POST /api/music-video/download` | client | no |
| API-06-01 | `GET /api/queue` | client | no |
| API-06-02 | `GET /api/queue/missing` | user | no |
| API-06-03 | `DELETE /api/queue` | user | no |
| API-06-04 | `DELETE /api/queue/completed` | user | no |
| API-06-05 | `DELETE /api/queue/item` | user | no |
| API-06-06 | `GET /api/queue/state` | client | no |
| API-06-07 | `POST /api/queue/pause` | admin | no |
| API-06-08 | `POST /api/queue/resume` | admin | no |

### Per-operation detail — API-05 (downloads)

#### API-05-01 — `POST /api/download/url`
- **Needs:** `client`.
- **Query:** `url` (string, **required**), `client_id` (string, default `''`).
- **Body (optional):** a JSON object (`client_hints`) — a resolved Spotify row so
  `track_number`/`album_track_total` survive re-fetch, or `{"source": "deezer"}`;
  may carry `skip_if_in_library: true` and playlist context used to place the file.
- **Behaviour:** `skip_if_in_library` checks the library first and, when the song is
  owned, returns early without downloading. Otherwise it checks the storage quota,
  resolves the song off the event loop, registers a job (`queued`), logs the
  activity, and runs the download (marking the job's origin as a playlist or a
  song).
- **Response:** the downloaded **filename string** on success; or
  `{status: "already_in_library", filename, match}` when skipped as owned.
- **Status:** `200`; `400` when the track is too long; `404` when no audio match;
  `500` (`Downloader not ready`) or a generic download failure; the quota status
  code (`QUOTA_STATUS_CODE = 507`) when over quota; `409` in library-only mode.
- Evidence: `downtify/web/routes/downloads.py:424-509`;
  `downtify/auth/storage_quota.py:52`;
  `downtify/services/downloads.py:381-418,504-553`.

#### API-05-02 — `POST /api/download/batch`
- **Needs:** `client`.
- **Body:** `{songs, playlist_url, generate_m3u, playlist_name, cover_url,
  as_album, skip_if_in_library}`. `songs` must be a non-empty list.
- **Behaviour:** with `skip_if_in_library`, songs already in the library are
  removed and reported. A named playlist/cover may stand in for a real playlist id
  (e.g. an artist's top songs). `as_album: true` saves the playlist as one album.
  A Spotify `playlist_url` is tracked as a resumable batch job.
- **Response:** `{job_ids, count}`; with `skip_if_in_library`, also
  `already_in_library` (each `{input_index, song_id, filename, match}`).
- **Status:** `200`; `400 Invalid JSON` or `songs must be a non-empty list`;
  `500 Downloader not ready`; quota status code; `409` in library-only mode.
- Evidence: `downtify/web/routes/downloads.py:512-588,817-841`.

#### API-05-03 — `POST /api/download/csv`
- **Needs:** `user`.
- **Body:** `{csv, playlist_name, generate_m3u}` — `csv` is the raw file text, not a
  multipart upload; `playlist_name` defaults to `Imported Library`;
  `generate_m3u` defaults to `true`.
- **Behaviour:** parses the CSV (max 5000 rows, needs title+artist columns),
  re-scopes row ids, marks each row as queued by the import, registers a job per
  row, broadcasts `queue_reload`, and processes the batch in the background.
- **Response:** `{job_ids, count, playlist_name}`.
- **Status:** `200`; `400 Invalid JSON`/`Invalid payload`, `csv must be a non-empty
  string`, or a `LibraryCsvError` message; `500 Downloader not ready`; quota status
  code; `409` in library-only mode.
- Evidence: `downtify/web/routes/downloads.py:603-688`;
  `downtify/library/csv_import.py:27,59,77-142`.

#### API-05-04 — `POST /api/download/album`
- **Needs:** `client`.
- **Query:** `url` (string, **required**; a YouTube Music album/browse URL),
  `wait` (bool, default `true`), `skip_if_in_library` (bool, default `false`).
- **Behaviour:** resolves the album's whole tracklist once and downloads each track
  from that shared metadata. With `wait=false` it registers a job per track and
  answers at once; otherwise it downloads the tracks concurrently and returns their
  filenames (failed tracks are omitted, not raised).
- **Response:** `wait=false` → `{album, album_artist, track_count, job_ids}` (plus
  `already_in_library` when skipping); `wait=true` → a map
  `{song_id: filename}` for each successful track (owned tracks map to their
  existing file).
- **Status:** `200`; `400` for a non-YouTube-album URL; `404 Album not found or has
  no tracks`; `500 Downloader not ready`; quota status code; `409` in
  library-only mode.
- Evidence: `downtify/web/routes/downloads.py:691-814`.

#### API-05-05 — `GET /api/music-video`
- **Needs:** `client`.
- **Query:** `file` (string, **required**) — a library song.
- **Behaviour:** the music video saved for that song; a video saved before its
  black bars were measured is measured now.
- **Response:** `{video, url, crop, video_id}` (`url` streams it; `crop` is the
  picture's box or `null`).
- **Status:** `200`; `404 No music video`.
- Evidence: `downtify/web/routes/downloads.py:112-138`.

#### API-05-06 — `GET /api/music-video/file`
- **Needs:** `client`.
- **Query:** `file` (string, **required**).
- **Behaviour:** serves the song's video file, seekable, with a guessed video
  MIME type.
- **Response:** the video file (`FileResponse`).
- **Status:** `200`; `404 No music video`.
- Evidence: `downtify/web/routes/downloads.py:141-154`.

#### API-05-07 — `GET /api/music-videos`
- **Needs:** `client`.
- **Behaviour:** every saved music video whose song the caller may see, most
  recently added first (the Library's Videos tab); poster metadata is warmed.
- **Response:** `{videos: [{file, video, video_id, added_at, url, poster, duration,
  width, height, crop, song}]}` — `duration`/`width`/`height` are `null` until the
  poster was made; `song` is the song's library row.
- **Status:** `200`.
- Evidence: `downtify/web/routes/downloads.py:157-201`.

#### API-05-08 — `GET /api/music-video/poster`
- **Needs:** `client`.
- **Query:** `file` (string, **required**), `v` (string, default `''` — a cache
  version token).
- **Behaviour:** a JPEG taken from the song's video, made on first ask; when `v` is
  present the response carries `Cache-Control: private, max-age=604800`.
- **Response:** a JPEG (`FileResponse`).
- **Status:** `200`; `404 No music video` or `No poster`.
- Evidence: `downtify/web/routes/downloads.py:204-225`.

#### API-05-09 — `GET /api/music-video/search`
- **Needs:** `client`.
- **Query:** `query` (string, default `''`), `limit` (int, 1–30, default 12).
- **Behaviour:** the provider's music videos for the query, each matched to the
  library song it belongs to. An empty query returns `[]`.
- **Response:** a list of `{video_id, title, song_title, artists, song_artists,
  duration, duration_seconds, thumbnail_url, official, views, url, library}` —
  `library` is `null` or `{file, title, artist, has_video, saved}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/downloads.py:228-283`.

#### API-05-10 — `GET /api/music-video/preview`
- **Needs:** `client`.
- **Query:** `video_id` (string, **required**, 1–64 chars), `duration` (float ≥ 0,
  default 0).
- **Behaviour:** a small MP4 of that video, fetched once into the preview cache and
  served seekable; the fetch counts as streamed traffic for the caller.
- **Response:** the MP4 (`FileResponse`).
- **Status:** `200`; `400 Not a YouTube video id` or a too-long video;
  `503 Video previews are not ready yet` or the provider refused.
- Evidence: `downtify/web/routes/downloads.py:286-327`.

#### API-05-11 — `GET /api/music-video/song`
- **Needs:** `client`.
- **Query:** `title` (string, **required**, 1–300), `artist` (repeatable string,
  default `[]`, taken up to 5), `duration` (float ≥ 0, default 0), `video_id`
  (string, default `''`).
- **Behaviour:** the song a video belongs to, as a row `POST /api/download/url`
  accepts; with `video_id`, the row carries it as `music_video_id`, so the video is
  saved next to the song once the song is downloaded.
- **Response:** a song row with `download_by_metadata: true` (and `music_video_id`
  when given).
- **Status:** `200`; `404 No song matches this music video`.
- Evidence: `downtify/web/routes/downloads.py:330-354`.

#### API-05-12 — `POST /api/music-video/download`
- **Needs:** `client`; replacing an existing video needs `admin`.
- **Body:** `{video_id, file}`.
- **Behaviour:** saves the video as the music video of the library song `file`,
  replacing the one it had (only an admin may replace); checks the song is visible
  to the caller and the storage quota; logs the activity; answers once saved.
- **Response:** `{file, video, video_id}`.
- **Status:** `200`; `400 Not a YouTube video id`; `403 Only an admin can replace a
  song's music video`; `404 Song not found`; `502 YouTube gave no file`; `503
  Downloader not ready`; quota status code.
- Evidence: `downtify/web/routes/downloads.py:357-421`.

### Per-operation detail — API-06 (queue)

#### API-06-01 — `GET /api/queue`
- **Needs:** `client`.
- **Behaviour:** the download queue — everyone's jobs for an admin, the caller's own
  (plus shared jobs they wait on) otherwise. Each job row is copied, the
  `saved_failed` marker removed, and augmented with `position` (the 1-based place
  among still-waiting jobs, `null` once finished) and `user_ids` (the sorted waiter
  list).
- **Response:** a list of job rows (`{...job, position, user_ids}`; the base job
  field set is `unknown, see downtify/services/downloads.py`).
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:45-83`.

#### API-06-02 — `GET /api/queue/missing`
- **Needs:** `user`.
- **Behaviour:** every song that failed to download and has not come in since —
  failing watch songs and saved failed queue jobs merged; the caller's own (all for
  an admin). Saved, so it survives a reload.
- **Response:** `{songs, total}` (each song's field set
  `unknown, see downtify/downloads/still_missing.py`).
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:86-140`.

#### API-06-03 — `DELETE /api/queue`
- **Needs:** `user`.
- **Behaviour:** clears the queue — for an admin, every job (and the pending/failed
  stores); for a user, only their visible jobs. A job that has not started never
  starts; running downloads finish.
- **Response:** `{cleared: true}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:143-162`.

#### API-06-04 — `DELETE /api/queue/completed`
- **Needs:** `user`.
- **Behaviour:** removes finished (`done`) jobs the caller can see, so a new
  playlist queue is easier to read.
- **Response:** `{removed: <int>}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:165-175`.

#### API-06-05 — `DELETE /api/queue/item`
- **Needs:** `user`.
- **Query:** `song_id` (string, **required**).
- **Behaviour:** removes one visible job (and its pending/failed entries).
- **Response:** `{removed: true}` when it existed and was visible, else
  `{removed: false}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:178-186`.

#### API-06-06 — `GET /api/queue/state`
- **Needs:** `client`.
- **Behaviour:** the pause switch's status. `paused` is true while normal downloads
  wait for any reason; `focus` says Focus holds them; `state` is
  `running|pausing|paused`; `active` counts downloads running right now, everyone's.
  `can_control` is true only for an admin browser (not a paired app).
- **Response:** `{paused, focus, state, active, memory, monitors_paused,
  global_pause_supported: true, can_control}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:189-210`;
  `downtify/downloads/queue.py:187-195`.

#### API-06-07 — `POST /api/queue/pause`
- **Needs:** `admin`.
- **Behaviour:** starts no new download until resumed; running ones finish; Focus
  stays on and downloads stay paused after it. Pausing also pauses a running
  library upgrade. The user's pause takes ownership from any feature that paused
  the queue.
- **Response:** the queue status object (`{paused, focus, state, active, memory}`
  from `global_queue_status()`).
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:213-220`;
  `downtify/services/downloads.py:1427-1442`.

#### API-06-08 — `POST /api/queue/resume`
- **Needs:** `admin`.
- **Behaviour:** carries on with the waiting jobs using current settings; also turns
  Focus off, so it holds nothing afterwards.
- **Response:** the queue status object.
- **Status:** `200`.
- Evidence: `downtify/web/routes/queue.py:223-232`.

---

## Compatibility & deviations

- **Queue key is the song id and ownership is per-user.** The rebuild MUST key jobs
  by `song_id`, track a waiter set per job, show an admin every job and a user only
  their own (plus shared jobs), and compute `position` from the visible slice.
  Evidence: `downtify/web/routes/queue.py:45-83`.
- **`/api/download/url` answers a bare string.** On success it MUST return the
  filename as a JSON string (not an object), and only the skip case returns an
  object. Evidence: `downtify/web/routes/downloads.py:448-453,509`.
- **Async conventions.** `/batch`, `/csv` and `/album?wait=false` MUST answer with
  `job_ids` for polling `GET /api/queue`; `/album?wait=true` MUST block and return a
  `{song_id: filename}` map. Evidence: `downtify/web/routes/downloads.py:576-588,
  684-688,757-778,805-814`.
- **CSV is plain text, not multipart.** The import MUST accept the raw CSV text in a
  JSON body and re-scope parser ids so a second import cannot overwrite the first.
  Evidence: `downtify/web/routes/downloads.py:603-688,591-601`.
- **Music-video replacement is admin-only.** Saving the same video is allowed to
  anyone who can see the song; replacing a different saved video MUST be refused
  `403` for a non-admin. Evidence: `downtify/web/routes/downloads.py:389-398`.
- **Pause vs Focus.** `paused` (and the pause/resume controls) MUST be the ordinary
  pause; Focus only holds normal downloads and MUST be cleared by `resume`.
  Evidence: `downtify/downloads/queue.py:65-82,166-195`;
  `downtify/web/routes/queue.py:223-232`.
- **Scope asymmetry.** `POST /api/download/csv`, the `DELETE /api/queue*` family and
  `GET /api/queue/missing` MUST be `user`, while the other download POSTs and the
  queue reads/pause-resume split between `client` and `admin` as tabled above; the
  rule order (first match wins) is what makes `DELETE /api/queue` a user route
  rather than the later admin rule. Evidence: `downtify/auth/core.py:1048,1051,1053,
  1147-1148,1198,1201-1202`.

## Open questions

- `Q-1` — The base download-job row field set (`register_job`) is not enumerated:
  `unknown, see downtify/services/downloads.py`.
- `Q-2` — The quota guard's exact semantics (how the quota is computed and when it
  is enforced) are not restated; the status code is `QUOTA_STATUS_CODE = 507`.
  Evidence: `downtify/auth/storage_quota.py:52`; behaviour
  `unknown, see downtify/auth/storage_quota.py`.
- `Q-3` — The `songs` entries of `GET /api/queue/missing` (from
  `still_missing(...)`) are not enumerated: `unknown, see
  downtify/downloads/still_missing.py`.
- `Q-4` — The exact `music_video.search_videos` card field set and the video
  file format/extensions are summarised from the docstring, not enumerated:
  `unknown, see downtify/downloads/music_video.py`.
- `Q-5` — The `queue_state` WebSocket frame's field set (broadcast on
  pause/resume) is not restated: `unknown, see downtify/services/downloads.py`
  (`_broadcast_queue_state`).

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/downloads.py` | 109, 112-201, 204-283, 286-421, 424-509, 512-601, 603-688, 691-841 |
| `downtify/web/routes/queue.py` | 42, 45-83, 86-140, 143-186, 189-210, 213-232 |
| `downtify/services/downloads.py` | 381-418, 504-553, 811-812, 1317-1327, 1427-1453 |
| `downtify/downloads/queue.py` | 46-48, 65-82, 166-195 |
| `downtify/library/csv_import.py` | 27, 29-54, 59, 77-142 |
| `downtify/library/library_only.py` | 16, 19-31, 60-79, 106-115 |
| `downtify/auth/storage_quota.py` | 52 |
| `downtify/auth/core.py` | 1048, 1051, 1053, 1139-1148, 1198, 1201-1202 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
