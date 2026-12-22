# Doctor & Doctor AI API

**Purpose.** This document specifies, in rebuildable behaviour terms, the two
admin-only maintenance surfaces that find and repair leftover library state: the
**Doctor** (`/api/doctor`) and the **Doctor AI helper** (`/api/doctor/ai`). The
Doctor scans the library for problems an older version left behind (slskd
leftovers, duplicate playlists, Navidrome duplicates/orphans, duplicate songs,
same-song-new-Spotify-id repeats, files in unwanted formats, broken songs and
incomplete albums) and, where it can prove a repair is safe, runs it; the Doctor AI
helper exposes the Doctor's findings, comparisons and repair suggestions to an
external AI assistant over an MCP endpoint, and lets the admin apply a suggestion
from the page or (when switched on) from the assistant chat.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology and framework once, with evidence. This document is
behaviour, not code; no request/response type is invented, and every schema not
derivable from the sources is written `unknown, see <file>`.

All Doctor paths are relative to the prefix `/api/doctor`.

## Scope

- **In scope:** every route registered by `downtify/web/routes/doctor.py`, every
  route of `downtify/web/routes/doctor_ai.py` (the helper's page side plus the
  public MCP endpoint `/api/doctor/ai/mcp`), and the supporting logic in
  `downtify/doctor/*` (`core.py`, `audio.py`, `broken_songs.py`,
  `incomplete_albums.py`, `duplicate_merge.py`, `ai.py`, `ai_sections.py`,
  `ai_library.py`).
- **Out of scope:** the Maintenance coordinator that these routes queue onto
  (`/api/maintenance`, documented in `11-settings-and-integrations.md`), the Trash
  family (`14-trash-and-download-policy.md`), central auth/middleware
  (`api-contracts.md`), and the individual library/Navidrome/slskd integrations the
  Doctor calls.
- **Compatibility target:** the bundled web UI's Doctor page and any MCP client an
  admin connects. This document is behaviour, not code.

---

## Half 1 — Capability layer

The Doctor lets an admin:

1. **Run one job at a time.** A single Doctor job runs at a time in a thread; the
   page polls `GET /api/doctor` for progress. Every repair re-reads what it changed
   (files, Navidrome playlists) and reports what it found, rather than assuming
   success.
2. **Find and repair** — health check, slskd-leftover scan/cleanup, playlist
   merge/preview/decide, Navidrome repair, duplicate-song merge/keep, format
   conversion, broken-song redownload, broken-leftover cleanup, incomplete-album
   scan/ignore/download.
3. **Take its turn with other library jobs.** A Doctor job that cannot start now is
   queued on the Maintenance line and answers `202` instead of failing; a queued run
   is started later by its saved options and checks again first.
4. **Let an AI assistant help** — start/stop the helper, read its key, read/compare
   the Doctor's findings, record suggestions with a reason, apply or dismiss them,
   and (optionally) let the assistant apply what the user agreed to in the chat.

The AI helper is off until started, holds its state in memory only (a restart turns
it off and forgets its suggestions), and stops by itself after an idle period.

---

## Half 2 — Technology record

**Framework.** Both surfaces are part of the same **FastAPI** (ASGI/Starlette)
application. `doctor.py` declares `APIRouter(prefix='/api/doctor',
dependencies=[Depends(admin_user)])` (evidence `downtify/web/routes/doctor.py:148`);
`doctor_ai.py` declares `APIRouter(prefix='/api/doctor/ai',
dependencies=[Depends(admin_user)])` for the page side and a bare `mcp_router`
for the MCP endpoint (`downtify/web/routes/doctor_ai.py:24-28`).

**Guard.** The whole `/api/doctor` and `/api/doctor/ai` trees are admin-only
(`admin_user`, from `downtify/web/admin_access.py`). The MCP endpoint
`/api/doctor/ai/mcp` is registered in the auth middleware rule table as **public**
(`GET|POST|DELETE /api/doctor/ai/mcp`), because an assistant has no Downtify
account; it is guarded by the helper's own bearer key instead. Evidence:
`downtify/web/routes/doctor.py:148`; `downtify/web/routes/doctor_ai.py:24-28`;
`downtify/auth/core.py:1014-1016` (rule table entry, as cited in
`api-contracts.md`).

**Job model.** One Doctor job runs at a time in a thread; the page polls
`GET /api/doctor`. A job started through the maintenance gate returns a job dict,
or a `202` with `{waiting, position, run_id}` when it queues. `_heavy()` calls
`refuse_if_running()` and then `maintenance_gate.run(kind, options=...)`. Evidence:
`downtify/web/routes/doctor.py:219-345`.

**Concrete constants.**

- `DRAIN_TIMEOUT = 30 * 60` (seconds) — how long the download queue may wait for
  running downloads before the slskd scan. Evidence: `doctor.py:151`.
- `PAUSE_EXPIRY = 60 * 60` — a slskd scan nobody acts on gives the queue back after
  this. Evidence: `doctor.py:153`.
- `EXAMPLES = 50`, `REVIEW_GROUPS = 500`, `MERGE_MAX = 20`, `MERGE_MANY_MAX =
  5000`. Evidence: `doctor.py:155-161`.
- `CONVERT_MAX = 50_000` (files one conversion run may take), `BROKEN_MAX = 50_000`.
  Evidence: `doctor.py:1864,2188`.
- Doctor sections and their check/repair impact (which findings each repair
  invalidates): `SECTIONS`, `HEALTH_SECTIONS`, `CHECKS`, `REPAIR_IMPACT`. Evidence:
  `downtify/doctor/core.py:69-131`.
- Duplicate/audio thresholds: `RECENT_SECONDS = 15*60`, `DURATION_TOLERANCE =
  2.0`, `MAX_CANDIDATES = 8`, `MIN_OVERLAP = 0.8`. Evidence:
  `downtify/doctor/core.py:56-64`.
- slskd copy statuses: `verified, different, unmatched, unreadable, recent,
  missing`. Evidence: `downtify/doctor/core.py:156-161`.
- Duplicate merge receipts live under `run_id` `MERGE_RUN = 0`; kept-apart playlist
  pairs use prefix `PLAYLIST_PREFIX = 'm3u:'`. Evidence:
  `downtify/doctor/duplicate_merge.py:47,76`.
- Incomplete albums: `SCAN_WORKERS = 3`, `FAIL_STREAK = 5`, `LIST_MAX = 500`,
  `FAILED_EXAMPLES = 50`, `MIN_SONGS = (1,2,3)`. Evidence:
  `downtify/doctor/incomplete_albums.py:63-71`.
- Broken songs: reasons `REASON_EMPTY/REASON_UNREADABLE/REASON_DAMAGED`; leftover
  suffixes `.part`, `.ytdl`, `.webm`, `.downtify-moving`, etc.; `RECENT_SECONDS =
  15*60`. Evidence: `downtify/doctor/broken_songs.py:54-66`.

**AI helper.** In `downtify/doctor/ai.py`: `IDLE_STOP = 2*60*60`,
`PROTOCOL_VERSIONS = ('2025-11-25','2025-06-18','2025-03-26','2024-11-05')`,
`MAX_SUGGESTIONS = 500`, `MAX_REASON = 2000`, `PAGE = 200`; JSON-RPC codes
`PARSE_ERROR=-32700`, `INVALID_REQUEST=-32600`, `METHOD_NOT_FOUND=-32601`,
`INVALID_PARAMS=-32602`; apply line constants `WAIT_IDLE = 30*60`, `POLL_SECONDS =
1.0`, `_RUN = 'run:'`. The key is `dtai_` + `secrets.token_urlsafe(32)`, in memory
only. The MCP transport is the "Streamable HTTP" transport in its simplest form:
one `POST` per JSON-RPC message, answered with plain JSON (no event stream, no
sessions); `GET`/`DELETE` on the same path answer `405 Allow: POST`. Evidence:
`downtify/doctor/ai.py:44-52,985-991,1293-1337`; `doctor_ai.py:135-180`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-22-01 | `GET /api/doctor` | admin | no |
| API-22-02 | `POST /api/doctor/cancel` | admin | no |
| API-22-03 | `POST /api/doctor/scan` | admin | yes (202) |
| API-22-04 | `POST /api/doctor/slskd/scan` | admin | yes (202) |
| API-22-05 | `GET /api/doctor/slskd/files` | admin | no |
| API-22-06 | `POST /api/doctor/slskd/clean` | admin | yes (202) |
| API-22-07 | `POST /api/doctor/slskd/release` | admin | no |
| API-22-08 | `POST /api/doctor/playlists/preview` | admin | no |
| API-22-09 | `POST /api/doctor/playlists/merge` | admin | yes (202) |
| API-22-10 | `POST /api/doctor/playlists/apply` | admin | yes (202) |
| API-22-11 | `POST /api/doctor/playlists/apart/reset` | admin | no |
| API-22-12 | `POST /api/doctor/navidrome/repair` | admin | yes (202) |
| API-22-13 | `POST /api/doctor/duplicates/keep` | admin | no |
| API-22-14 | `POST /api/doctor/duplicates/keep/reset` | admin | no |
| API-22-15 | `POST /api/doctor/duplicates/merge` | admin | yes (202) |
| API-22-16 | `POST /api/doctor/duplicates/merge-many` | admin | yes (202) |
| API-22-17 | `POST /api/doctor/formats/scan` | admin | yes (202) |
| API-22-18 | `POST /api/doctor/formats/convert` | admin | yes (202) |
| API-22-19 | `POST /api/doctor/broken/scan` | admin | yes (202) |
| API-22-20 | `POST /api/doctor/broken/redownload` | admin | yes (202) |
| API-22-21 | `POST /api/doctor/broken/leftovers/clean` | admin | yes (202) |
| API-22-22 | `POST /api/doctor/albums/scan` | admin + library-only | yes (202) |
| API-22-23 | `POST /api/doctor/albums/ignore` | admin | no |
| API-22-24 | `POST /api/doctor/albums/ignore/reset` | admin | no |
| API-22-25 | `POST /api/doctor/albums/download` | admin + library-only | no |
| API-23-01 | `GET /api/doctor/ai` | admin | no |
| API-23-02 | `POST /api/doctor/ai/start` | admin | no |
| API-23-03 | `POST /api/doctor/ai/stop` | admin | no |
| API-23-04 | `PUT /api/doctor/ai/settings` | admin | no |
| API-23-05 | `POST /api/doctor/ai/apply` | admin | no |
| API-23-06 | `POST /api/doctor/ai/dismiss` | admin | no |
| API-23-07 | `POST /api/doctor/ai/clear` | admin | no |
| API-23-08 | `POST /api/doctor/ai/mcp` | public (own key) | no |
| API-23-09 | `GET\|DELETE /api/doctor/ai/mcp` | public (own key) | no |

### Per-operation detail

#### API-22 — Doctor (`doctor.py`)

A queued (turn-waiting) start answers `202` with a body carrying `waiting`,
`position` and `run_id`; a started job answers the job dict
`{id, kind, state, started_at, progress: {done, total, step}, ...}` with `state`
one of `running`/`done`/`failed` (and `result`/`error`/`finished_at` as they
apply). Evidence: `doctor.py:219-331`.

- **API-22-01 `GET ''`** — Response `{job, last, queue, holding_queue, stale}`.
  `job` is the running/last public job or `null`; `last` is the last result per
  kind; `queue` is the global queue status; `holding_queue` is whether the Doctor
  holds the queue; `stale` is the sorted list of out-of-date sections. Evidence:
  `doctor.py:334-345`.
- **API-22-02 `POST /cancel`** — sets the job's `cancel` flag; response the public
  job. Evidence: `doctor.py:357-360`.
- **API-22-03 `POST /scan`** — the health check; changes nothing. Runs
  `_heavy('doctor_health')`. Response the job dict or `202`. Evidence:
  `doctor.py:483-487,490-537`.
- **API-22-04 `POST /slskd/scan`** — pause the queue, wait for running downloads
  (bounded by `DRAIN_TIMEOUT`), then check every slskd leftover against the library;
  deletes nothing. If the queue is busy past the deadline or the job is cancelled
  it raises `409` `queue_busy`. Response the job dict or `202`; the result carries
  `{summary, checked, paused_by_doctor, expires_in}`. Evidence:
  `doctor.py:678-703,723-755`.
- **API-22-05 `GET /slskd/files`** — the last slskd check, a page at a time,
  biggest first. Query `status` (one of the copy statuses, or empty), `offset`
  (`>= 0`), `limit` (`1-500`, default `100`). Response `{total, files}` where each
  file is `r.as_dict()`. Evidence: `doctor.py:758-772`.
- **API-22-06 `POST /slskd/clean`** — delete verified leftovers from the last scan
  (all of them, or the listed ones), resume the queue, and have Navidrome rescan.
  Body `Cleanup{files: list[str] (<= 200000)}`. `409` `scan_first` when no scan
  result; the start refuses now (as it always did). Response the job dict or `202`.
  Evidence: `doctor.py:804-840`.
- **API-22-07 `POST /slskd/release`** — leave the leftovers alone and give the
  queue back. Response `{queue}`. Evidence: `doctor.py:843-850`.
- **API-22-08 `POST /playlists/preview`** — what merging these M3U files would do;
  changes nothing. Body `Merge{paths: (2..20)}`. `404` `m3u_not_found`; `400`
  `m3u_manual`; `400` `need_two`. Response `group.as_dict()`. Evidence:
  `doctor.py:946-955,976-996`.
- **API-22-09 `POST /playlists/merge`** — merge M3U files of one playlist, then
  tidy Navidrome. Body `Merge`. `400` `playlists_differ` (overlap < 0.8); `409`
  `rescan_first` when the playlists section is stale. Response the job dict or
  `202`. Evidence: `doctor.py:1030-1036`.
- **API-22-10 `POST /playlists/apply`** — keep the `apart` groups apart (they stop
  being listed) and merge every `merge` group in one job; each merges as
  `/playlists/merge`, then Navidrome is tidied and rescanned once. Body
  `PlaylistDecisions{merge: (<=500), apart: (<=500)}`. `400` `m3u_twice`; plus the
  preview refusals. When the merge waits its turn the answer is `202` with
  `{..., job: null, apart}`; otherwise `{job, apart}` (and `{job: null, apart,
  pairs}` when nothing to merge). Evidence: `doctor.py:1039-1125`.
- **API-22-11 `POST /playlists/apart/reset`** — list every playlist group kept apart
  again (next health check). Response `{forgotten}`. Evidence:
  `doctor.py:1128-1136`.
- **API-22-12 `POST /navidrome/repair`** — delete playlists the last health check
  flagged (duplicates and orphans only), optionally switch on M3U import, rescan,
  re-check. Body `NavidromeRepair{delete: (<=500), enable_m3u_import: bool,
  full_scan: bool}`. `400` `not_flagged` (ids not flagged); `409` `navidrome_off`;
  `409` `rescan_first` when stale. Response the job dict or `202`. Evidence:
  `doctor.py:1313-1345,1348-1389`.
- **API-22-13 `POST /duplicates/keep`** — the files are different songs; the Doctor
  stops listing them until another look-alike turns up. Body `DuplicateFiles{files:
  (2..MERGE_MAX+1)}`. Refusals: `409` `rescan_first` when stale; `409`
  `dedupe_rescan` when the files were not grouped together by the last check.
  Response `{pairs}`. Evidence: `doctor.py:1408,1424-1435,1467-1476`.
- **API-22-14 `POST /duplicates/keep/reset`** — list every group kept apart again
  (next health check). Response `{forgotten}`. Evidence: `doctor.py:1479-1483`.
- **API-22-15 `POST /duplicates/merge`** — keep `keep`, move every reference to the
  copies in `remove` onto it, then remove them (to the music trash when on). Body
  `DuplicateMerge{keep: (1..4096), remove: (1..MERGE_MAX)}`. Refusals (checked now
  and again when the job starts): `409` `dedupe_rescan`; merge-time `409` codes from
  `MergeError` (`dedupe_invalid`, `dedupe_missing`, `dedupe_replacement_pending`,
  `dedupe_trash`, `dedupe_remove`). Response the job dict or `202`; result
  `{kept, removed, failed, playlists, trash, leftovers}`. Evidence:
  `doctor.py:1397-1406,1486-1541,1698-1753`.
- **API-22-16 `POST /duplicates/merge-many`** — merge several groups in one job,
  each as `/duplicates/merge` would; the library, playlists and apps are updated
  once at the end; `/cancel` stops between groups. Body
  `DuplicateMerges{merges: (1..MERGE_MANY_MAX)}`. `400` `dedupe_invalid` /
  `dedupe_twice`; `409` `dedupe_rescan`. Response the job dict or `202`; result
  `{merged, failed_groups, failed, playlists, trash, leftovers, cancelled, left}`.
  Evidence: `doctor.py:1402-1406,1543-1635`.
- **API-22-17 `POST /formats/scan`** — list library files in `formats` (FLAC, WAV,
  …) with their size and their size as MP3s; changes nothing. Body
  `FormatScan{formats: (<=20)}`. `400` `formats_none` when none chosen and none
  saved in `avoid_formats`. Response the job dict or `202`; result carries
  `scanned_at, formats, bitrate, ffmpeg, trash, count, bytes, estimated, files,
  leftovers, leftover_bytes`. Evidence:
  `doctor.py:1867-1899,1902-1932`.
- **API-22-18 `POST /formats/convert`** — convert `files` (from the last format
  scan) to MP3 at the Downloads quality; each new MP3 takes over the old file's
  playlists/likes/watches, and the old file goes to the music trash when on. Body
  `FormatConvert{files: (1..CONVERT_MAX)}`. `409` `rescan_first` (a file not in the
  last scan); `503` `convert_no_ffmpeg`. Response the job dict or `202`. Evidence:
  `doctor.py:1871-1872,1935-1966,1985-2035`.
- **API-22-19 `POST /broken/scan`** — list songs in the downloads folder that don't
  play (empty, or unreadable as audio) and leftover pieces of unfinished downloads.
  Body `BrokenScan{thorough: bool}` (optional). `503` `broken_no_ffmpeg` when
  `thorough` is asked and ffmpeg is missing. Response the job dict or `202`; result
  `{scanned_at, cancelled, thorough, count, files, leftovers, leftover_bytes,
  trash}` where each file is `{file, size, reason, detail, known}`. Evidence:
  `doctor.py:2205-2234,2237-2282`.
- **API-22-20 `POST /broken/redownload`** — download `files` (from the last broken
  scan) again; each new file takes over the broken one's playlists/likes/watches,
  and the broken one goes (to the trash when on). Body `BrokenFiles{files:
  (1..BROKEN_MAX)}`. `409` `rescan_first` (a file not in the last scan); `500`
  `doctor_no_downloader`. Response the job dict or `202`. Evidence:
  `doctor.py:2305-2318`.
- **API-22-21 `POST /broken/leftovers/clean`** — remove leftover pieces of
  unfinished downloads from the last scan for good. Body `BrokenFiles`. `409`
  `rescan_first`; `500` `doctor_no_downloader`. Response the job dict or `202`;
  result `{removed, bytes}`. Evidence: `doctor.py:2460-2467`.
- **API-22-22 `POST /albums/scan`** — look every library album in scope up (Deezer,
  else YouTube Music) and list those missing songs; changes nothing. Route depends
  on `deps.library_only_guard`. Body `AlbumsScan{min_songs: (1..3), compilations:
  bool}` (optional). A `502` `albums_unreachable` when the catalogues cannot be
  reached. Response the job dict or `202`; result `{scanned_at, scope, albums,
  counts, failed, lookups, cancelled}`. Evidence:
  `doctor.py:2509-2549,2570-2602`.
- **API-22-23 `POST /albums/ignore`** — "Not interested": the albums leave the list
  and later checks skip them. Body `AlbumsIgnore{albums: [{artist, album}]
  (1..LIST_MAX)}`. Response `{ignored}`. Evidence: `doctor.py:2624-2632`.
- **API-22-24 `POST /albums/ignore/reset`** — list every album again (next check).
  Response `{forgotten}`. Evidence: `doctor.py:2635-2639`.
- **API-22-25 `POST /albums/download`** — queue the songs each album (from the last
  check's list) still lacks, from its kept editions, tagged to join the album, as
  the admin. Route depends on `deps.library_only_guard`. Body `AlbumsDownload{albums:
  [{artist, album, edition?}] (1..LIST_MAX)}`. `500` `doctor_no_downloader`; `409`
  `rescan_first` (`section: 'albums'`) when no list. Response `{queued,
  skipped_owned, albums, album_songs, failed, job_ids}`. Evidence:
  `doctor.py:2543-2691`.

The Doctor registers its jobs on the maintenance line at import time
(`_register_kinds()`): the four the line already knew gain a `build`
(`doctor_health`, `doctor_formats`, `doctor_convert`, `doctor_broken`) and the rest
are added with titles and per-kind spec fields (e.g. `doctor_slskd_clean` and
`doctor_navidrome` `unique: false`; `doctor_redownload` and
`doctor_leftovers_clean` `after=('doctor_broken',)`, `unique: false`;
`doctor_merge`/`doctor_playlists` `hand_fix: true`). Evidence:
`doctor.py:2913-2999`.

#### API-23 — Doctor AI (`doctor_ai.py`)

Page side (`/api/doctor/ai`, admin-only) and the MCP endpoint
(`/api/doctor/ai/mcp`, public by its own key). A run of suggestions is applied one
Doctor section at a time; a repair puts other sections out of date until the next
health check.

- **API-23-01 `GET ''`** — whether the helper runs, its key and its suggestions.
  Response `_status()` = `{running, key, started_at, last_used_at, client,
  stops_in, can_apply, suggestions, mcp_path}`. Evidence:
  `doctor_ai.py:31-39`; `downtify/doctor/ai.py:150-167`.
- **API-23-02 `POST /start`** — start the helper with a new key (a running one gets
  a new key). The admin who starts it owns what it does (`helper.start(user_id)`).
  Response the status. Evidence: `doctor_ai.py:43-48`.
- **API-23-03 `POST /stop`** — stop the helper (throws the key away). Response the
  status. Evidence: `doctor_ai.py:51-54`.
- **API-23-04 `PUT /settings`** — the "may apply what you agreed to in the chat"
  switch. Body `AiSettings{can_apply: bool}`. `409` `ai_not_running` when the
  helper is off. Response the status. Evidence: `doctor_ai.py:57-68`.
- **API-23-05 `POST /apply`** — apply waiting suggestions as one Doctor job. Body
  `SuggestionIds{ids: (1..500)}`. `409` `{code: 'ai_apply_failed', message}` when
  the apply is refused. Response `{...status, applied}` where `applied` is
  `{applied, section, merging, kept_apart, jobs, job, waiting, note}`. Evidence:
  `doctor_ai.py:71-87`; `downtify/doctor/ai.py:1135-1199`.
- **API-23-06 `POST /dismiss`** — drop waiting suggestions. Body `SuggestionIds`.
  Response the status. Evidence: `doctor_ai.py:90-93`.
- **API-23-07 `POST /clear`** — forget applied and failed suggestions. Response the
  status. Evidence: `doctor_ai.py:96-101`.
- **API-23-08 `POST /api/doctor/ai/mcp`** — the MCP endpoint (assistants connect
  here). `503` when the helper is off; `401` `{error}` with header
  `WWW-Authenticate: Bearer` on a wrong/old key. Body: one JSON-RPC message or a
  batch. A parse error answers `400` with a JSON-RPC `PARSE_ERROR` object. A batch
  with no answers (all notifications) answers `202`; a single notification answers
  `202`; otherwise a JSON-RPC response object. Evidence:
  `doctor_ai.py:109-169`.
- **API-23-09 `GET|DELETE /api/doctor/ai/mcp`** — no event stream and no sessions:
  every answer comes with its `POST`. Same guard as API-23-08; on success answers
  `405` with header `Allow: POST`. Evidence: `doctor_ai.py:172-180`.

**MCP protocol behaviour** (`downtify/doctor/ai.py`). `initialize` echoes an
accepted `protocolVersion` (an unknown one gets the newest, `2025-11-25`) and
returns `{protocolVersion, capabilities: {'tools': {'listChanged': false}},
serverInfo: {name: 'downtify', title: 'Downtify', version: <app version>},
instructions}`; `ping` returns `{}`; `tools/list` returns the tool schemas; a
`tools/call` runs the tool (a `ToolError` is returned as an `isError` text result;
an unknown tool is `INVALID_PARAMS`). A message that is not JSON-RPC 2.0 is
`INVALID_REQUEST`, an unknown method is `METHOD_NOT_FOUND`. Evidence:
`downtify/doctor/ai.py:1293-1337`.

**The instruction text and tool set.** On `initialize` the server sends a long
system `INSTRUCTIONS` string describing the Doctor sections and how the assistant
should work (check first, explain findings, record decisions as suggestions, apply
only when `ai_can_apply` and the user agreed). The base tool set (`doctor/ai.py`)
is `get_overview, run_health_check, get_job, list_duplicate_playlists,
list_playlists, get_playlist, compare_playlists, suggest_merge, suggest_different,
list_suggestions, withdraw_suggestion, apply_suggestions`. `doctor/ai_sections.py`
registers further Doctor-section tools: `list_duplicate_songs, search_library,
song_details, compare_audio, lookup_musicbrainz, suggest_keep_song,
suggest_different_songs, list_new_spotify_id_repeats, get_slskd_leftovers,
run_slskd_check, resume_downloads, suggest_slskd_clean, get_navidrome_issues,
suggest_navidrome_cleanup`. `doctor/ai_library.py` registers the "rest of the
library" tools (e.g. `get_tasks, get_download_queue, get_failed_downloads,
get_library_summary, get_storage, list_watches, get_wanted,
list_incomplete_playlists, get_low_bitrate, get_task_status, list_trash,
search_online, look_up_link, find_formats_to_convert, find_broken_songs,
find_incomplete_albums, scan_library_upgrade, find_better_copies, check_wanted,
stop_task, resume_download_queue, download, download_playlist_missing,
download_wanted, watch, check_watch_now, redownload_broken, complete_albums,
upgrade_library, upgrade_youtube_downloads, replace_low_bitrate, analyze_loudness,
sync_ratings, restore_from_trash, create_playlist, edit_playlist,
rename_playlist`). Evidence: `downtify/doctor/ai.py:237-957`;
`downtify/doctor/ai_sections.py:884-1096,1098-1103`;
`downtify/doctor/ai_library.py:1096-1454`.

**Applying.** `APPLIERS` maps each section to a step builder; the page's `playlists`
applier plus `songs`, `slskd`, `navidrome` (from `ai_sections`). The first job
starts now so a refusal returns at once; further jobs follow in the background,
one Doctor job at a time. A step whose job waits its turn on the maintenance line
is followed by its `run_id` (prefixed `run:`). Evidence:
`downtify/doctor/ai.py:982-1010,1092-1199`;
`downtify/doctor/ai_sections.py:1099-1103`.

**AI provider abstraction — not present / unknown.** No code in `downtify/`
references an AI model provider or endpoint (no `anthropic`, `openai`,
`chat.completions`, model-name literals, or provider setting). The server **is**
the MCP server: an external assistant (Claude Code, Claude Desktop, any MCP
client) connects to `/api/doctor/ai/mcp`; Downtify does not call a model itself.
The concrete model/endpoint is therefore `unknown` (there is none in-repo). The
only "provider" surface is the assistant's `clientInfo` echoed in the helper
status (`client`) and sent nowhere. Evidence: `downtify/doctor/ai.py:1-22,143-148`;
absence of any provider reference across `downtify/`.

---

## Compatibility & deviations

- **Admin-only, except MCP.** Every `/api/doctor` and `/api/doctor/ai` route is
  admin-only; `/api/doctor/ai/mcp` MUST be public in the middleware rule table and
  MUST be guarded by the helper's own bearer key (`Authorization: Bearer dtai_…`).
  Evidence: `doctor.py:148`; `doctor_ai.py:24-28,118-133`;
  `downtify/auth/core.py:1014-1016`.
- **One job at a time.** A rebuilt system MUST run one Doctor job at a time and
  MUST make every heavy route either start it now or answer `202` and queue it on
  the Maintenance line; it MUST NOT run two Doctor jobs at once. Evidence:
  `doctor.py:219-301`.
- **Constants.** `DRAIN_TIMEOUT = 30*60` and `PAUSE_EXPIRY = 60*60` bound the slskd
  scan's queue hold; `MERGE_MAX = 20` and `MERGE_MANY_MAX = 5000` bound merges;
  `MIN_OVERLAP = 0.8` gates playlist merges. Evidence: `doctor.py:151-161`;
  `downtify/doctor/core.py:64`.
- **Repairs act only on what the last check found.** A repair whose section is stale
  MUST be refused with `409` `rescan_first`; a merge/keep MUST act only on files the
  last check grouped (`409` `dedupe_rescan`). Evidence: `doctor.py:348-354,
  1424-1435`.
- **slskd cleanup is the only audio-deleting step, gated three times.** Evidence:
  `doctor.py:1-16,806-920`.
- **MCP transport.** Only `initialize`, `ping`, `tools/list`, `tools/call` are
  answered; one POST per message, plain JSON, no sessions/event stream, and
  `GET`/`DELETE` answer `405 Allow: POST`. Evidence: `downtify/doctor/ai.py:1-17,
  1293-1337`; `doctor_ai.py:172-180`.
- **In-memory helper.** The helper MUST hold its state in memory only and stop
  after `IDLE_STOP` (`2*60*60`) of inactivity; each start makes a new key. Evidence:
  `downtify/doctor/ai.py:44,96-141`.

## Open questions

- `Q-1` — The exact per-finding object shapes of the health-check result (e.g. each
  duplicate group, Navidrome finding) are produced in `downtify/doctor/core.py` and
  not restated field-by-field here: `unknown, see downtify/doctor/core.py`.
- `Q-2` — `CopyResult.as_dict()` (the slskd file rows in API-22-05) is not
  enumerated: `unknown, see downtify/doctor/core.py`.
- `Q-3` — The incomplete-album per-album object shape
  (`{key, artist, title, year, songs, cover_file, owned, total, missing, editions,
  edition, missing_at}`) is taken from the module docstring; full field list lives
  in `downtify/doctor/incomplete_albums.py`: `unknown, see that file`.
- `Q-4` — The AI provider/model: no provider abstraction exists in the repository;
  Downtify is the MCP server, not a model client. Concrete model/endpoint is
  `unknown` (not present in-repo).
- `Q-5` — The full "rest of the library" AI tool schemas are registered in
  `downtify/doctor/ai_library.py`; only the tool names are listed here: `unknown,
  see that file`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/doctor.py` | 1-16, 148-161, 219-345, 357-360, 476-537, 678-772, 804-850, 946-955, 1017-1036, 1039-1136, 1313-1389, 1397-1635, 1864-1966, 1985-2035, 2188-2318, 2460-2467, 2509-2691, 2913-2999 |
| `downtify/web/routes/doctor_ai.py` | 24-28, 31-101, 109-180 |
| `downtify/doctor/ai.py` | 1-52, 95-167, 237-957, 982-1010, 1092-1199, 1293-1344 |
| `downtify/doctor/ai_sections.py` | 1-20, 52-54, 742-770, 884-1103 |
| `downtify/doctor/ai_library.py` | 1096-1454 |
| `downtify/doctor/core.py` | 56-64, 69-131, 156-161 |
| `downtify/doctor/duplicate_merge.py` | 47, 53-59, 76, 79-175 |
| `downtify/doctor/incomplete_albums.py` | 63-71 |
| `downtify/doctor/broken_songs.py` | 54-66 |
| `downtify/auth/core.py` | 1014-1016 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
