# Acceptance Criteria — 03 · Download and library

> **Purpose.** This band states the observable acceptance for the product's reason to
> exist: turning a pasted link into a correctly tagged file, listing it, keeping one
> identity for it across moves, and retiring it safely — plus the failure paths
> (duplicate, no match, over quota, provider outage, disk full). A rebuild must
> reproduce the exact response shapes (including the bare-filename quirk), the tag
> frame set at the byte-parity level, and the "degrade, never lose" behaviour. Each
> scenario is source-free and cites the contract it verifies.

## Scope

**Covers**

- The download entry points and their response shapes (`API-05-01`…`API-05-04`,
  `API-06-06`/`-07`/`-08`) and their failure paths (`FAIL-101`…`FAIL-118`).
- Source/quality selection (`CAP-04`) and the tagging pipeline (`CAP-05`) — including
  the mandated hard-parity tag scenario (`AC-311`).
- Library identity, external folders, reconcile, ownership/visibility (`CAP-06`), the
  content key (`DATA-07-1`, `RG-VER-04`), staging, trash/restore and upgrades
  (`CAP-15`).

**Does not cover**

- Sign-in and quota enforcement mechanics (band `AC-2xx`); the `507` refusal itself is
  `AC-210`.
- Playback of the resulting file (band `AC-4xx`).

**Band.** This file owns `AC-301`–`AC-318`.

## Scenarios

### AC-301 — A successful URL download returns a bare filename

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `API-05-01`, `WF-01`
**GIVEN** an authenticated `client`-scoped caller and a resolvable track URL
**WHEN** it `POST`s the download request
**THEN** on success the response body is a **bare filename string** (not a typed JSON
resource); other outcomes are `400` (track too long), `404` (no match), `500`,
`507` (over quota), or `409` (library-only mode).

*Technology record.* This bare-string shape is a documented deviation a rebuild MUST
preserve rather than "clean up" into an object. Evidence:
`.ai-context/reconstruction/api-contracts.md:98-99`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:157-172`

### AC-302 — An already-owned track is skipped, not re-downloaded

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `API-05-01`
**GIVEN** a track already present in the library
**WHEN** the download request is made (with `skip_if_in_library`)
**THEN** the response is `{status:"already_in_library", filename, match}` and no
download is started.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:169`

### AC-303 — No acceptable audio match fails the track with a specific message

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `RULE-08`, `FAIL-108`
**GIVEN** a resolved track for which no candidate satisfies the title/artist/version
rules
**WHEN** the download runs
**THEN** the job fails with the message `Could not find a YouTube match` rather than
downloading a wrong or mismatched song.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:94-98`

### AC-304 — Batch, CSV and album entry points return the documented shapes

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `API-05-02`, `API-05-03`, `API-05-04`
**GIVEN** a batch list, a CSV upload, and an album URL
**WHEN** each is submitted
**THEN** the batch answers `{job_ids, count}`; the CSV path (user scope) answers
`{job_ids, count, playlist_name}` and rejects more than 5000 rows; the album path
answers `{album, album_artist, track_count, job_ids}` with `wait=false`, or a
`{song_id: filename}` map with `wait=true`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:106,185-199,214-215`

### AC-305 — The queue reports a fixed state shape and admins can pause/resume

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `API-06-06`, `API-06-07`, `API-06-08`
**GIVEN** an authenticated caller
**WHEN** it reads `GET /api/queue/state`
**THEN** the body contains `paused, focus, state, active, memory, monitors_paused,
global_pause_supported:true, can_control`; pausing and resuming (`admin`) toggles the
queue and reflects in `paused`. Jobs are keyed by `song_id` with statuses
`queued`/`downloading`/`done`/`failed`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:359`

### AC-306 — The download queue survives restart and ramps up staggered

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `RULE-09`, `RG-VER-05`, `RG-VER-10`
**GIVEN** a persistent queue with unfinished jobs
**WHEN** the process restarts
**THEN** unfinished jobs are re-queued with a staggered ramp-up rather than all at
once, bounded by the configured concurrency; maintenance downloads use separate
configurable slots.

**Source:** Evidence: `.ai-context/reconstruction/functional-capabilities.md:53-54`

### AC-307 — The quality ladder stops at the best available band

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `RULE-13`, `RULE-14`, `CAP-04`
**GIVEN** an ordered set of candidate sources
**WHEN** a download selects audio
**THEN** bands are tried `lossless > high > mid > low > poor > trash` and the step
order is `normal > last_resort > backup`, stopping at the best available; the default
source is YouTube Music with YouTube as fallback, and SoundCloud/slskd/Deemix are
opt-in.

**Source:** Evidence: `.ai-context/reconstruction/functional-capabilities.md:64-74`

### AC-308 — A lyrics provider failing falls to the next, without failing the download

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `FAIL-110`, `INT-05`
**GIVEN** the lyrics step of tagging
**WHEN** the first provider is unreachable
**THEN** the pipeline tries the next provider; if all fail, the file is written
**without** lyrics and the download still succeeds (never a failure). Legacy provider
ids are no-ops (`DEV-03`, `AC-509`).

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:114-121`

### AC-309 — A total cover miss leaves the file untagged, not failed

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `FAIL-111`, `INT-06`
**GIVEN** the cover-retrieval step querying several sources in parallel
**WHEN** every source misses
**THEN** the file is written without embedded cover art and the download succeeds.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:122-127`

### AC-310 — The disk guard pauses downloads and never fails them

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `FAIL-104`, `RULE-11`, `RG-VER-10`
**GIVEN** free disk space near the configured limit
**WHEN** the disk guard checks (every 30 s)
**THEN** downloads pause (they do not error), and resume automatically once free space
exceeds the limit by the resume margin (1 GB).

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:60-65`

### AC-311 — Tag output is byte-parity equivalent at the frame level — HARD PARITY

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `RG-VER-08`, `CAP-05`, `INT-04`, `RULE-15`, `SEC-AUTH-02` (parity gate)
**GIVEN** a downloaded and converted audio file of any supported container
**WHEN** the tagging step writes metadata
**THEN** the file carries, at the frame level: title; **all** credited artists; album
artist; compilation flag; album; year; track number; a JPEG cover; plain **and**
synced lyrics; the explicit mark; and optional ReplayGain. Lyrics attach per
container (`SYLT`/`USLT` for MP3, `LYRICS` for FLAC/Vorbis/Opus, `©lyr` for M4A);
ISRC is written as `TSRC`/`ISRC`; and **no MusicBrainz IDs** are written. A different
tag library (e.g. a non-`mutagen` writer) MUST be verified against these rules,
because a different writer can silently rename or drop a frame. This is one of the
two hard parity gates (`RG-VER-07`/`RG-VER-08`).

**Source:** Evidence: `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:152-162`, `.ai-context/reconstruction/integration-contracts/02-metadata-and-audio-sources.md:99-111`

### AC-312 — Conversion failure never leaves a partial file in the library

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `FAIL-113`, `INT-04`, `CAP-05`
**GIVEN** an ffmpeg conversion step
**WHEN** the conversion fails
**THEN** the track's job fails and **no partial file** is placed in the library — the
`in-progress/` → `completed/` staging guarantees only a completed file becomes
visible.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:135-141`

### AC-313 — A restart mid-upgrade resumes rather than corrupting

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `FAIL-115`, `CAP-15`, `RG-VER-05`
**GIVEN** a library upgrade (bigger covers / missing lyrics / tags / audio
replacement) in progress
**WHEN** the process restarts
**THEN** the upgrade resumes; a hand-replaced protected file is **never** overwritten
(`FAIL-116`); and the staging rule still holds.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:148-160`

### AC-314 — The content key, not the path, is the file↔catalog join key

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `DATA-07-1`, `RG-VER-04`
**GIVEN** a catalogued track whose file is moved or renamed on disk
**WHEN** the catalog is reconciled
**THEN** the track is matched by its content key and **no duplicate row** is created;
paths are refreshed rather than the identity being re-keyed by path.

**Source:** Evidence: `.ai-context/reconstruction/data-contracts.md:29,47`, `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:104-110`

### AC-315 — Trash and restore are safe; irreversible deletion is fail-closed

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `FAIL-116`, `OPS-28`, `DATA-*` (trash)
**GIVEN** a delete operation
**WHEN** the operation would irreversibly destroy data
**THEN** it is refused fail-closed with a stable private code (e.g.
`root_unavailable`, `nas_marker_missing`/`nas_marker_changed`, `unsafe_symlink`,
`file_changed`, `restore_collision`, `trash_file_changed`,
`atomic_move_unsupported`); a trash/restore that can be recovered proceeds and a
changed file is not blindly overwritten.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:154-160,181-194`

### AC-316 — External folders are scanned in place and de-duplicated

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `RULE-19`, `CAP-06`, `WF-09`
**GIVEN** an admin adds external music folders
**WHEN** they are scanned
**THEN** files are indexed where they already sit (not copied), the scan is bounded in
count, and index entries are de-duplicated against the existing library.

**Source:** Evidence: `.ai-context/reconstruction/functional-capabilities.md:102`

### AC-317 — Reconcile rescans disk and refreshes dependent artifacts

**Provenance:** derived-from-observation · **Band:** 03
**Verifies:** `RULE-21`, `CAP-06`
**GIVEN** a reconcile run
**WHEN** it completes
**THEN** the catalog is refreshed from disk, playlist paths are refreshed, Navidrome
is synced, and M3U files are regenerated.

**Source:** Evidence: `.ai-context/reconstruction/functional-capabilities.md:104`

### AC-318 — The interactive no-match fail-closed path is only partly traced

**Provenance:** PROPOSED-test · **Band:** 03
**Verifies:** `FAIL-108`
**GIVEN** an interactive (non-monitor) download with no acceptable match
**WHEN** the request completes
**THEN** the outcome is the RULE-08 failure message (`AC-303`); however whether the
interactive surface is *always* fail-closed (never a substitution) versus the monitor
path is **unknown** — the source documents record the monitor behaviour, not every
interactive branch.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:94-98,205-209`

## Compatibility & deviations

- **The bare-filename download response** (`AC-301`) and the **`507` quota code**
  (`AC-210`) are documented deviations that a "clean" rebuild tends to normalise by
  mistake. Evidence: `.ai-context/reconstruction/api-contracts.md:92-99`.
- **Staging is a contract, not an implementation detail** (`AC-312`): only
  `in-progress/` → `completed/` satisfies the never-partial guarantee. Evidence:
  `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:194`.
- **Temp/leftover cleanup after a crash** is `unknown` (`Q-8`).

## Open questions

- `Q-8` (`cleanup`) — Whether `in-progress/` leftovers are cleaned on crash was not
  confirmed. Evidence:
  `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:209`.
- `Q-3` (`schema`) — Some aggregate/job response field sets are only visible as a
  builder function (see [index](../acceptance-criteria.md)).

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md` | 106, 157-215, 359 |
| `.ai-context/reconstruction/api-contracts.md` | 92-99 |
| `.ai-context/reconstruction/functional-capabilities.md` | 48-104 |
| `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md` | 60-65, 94-98, 114-141, 148-160, 181-194 |
| `.ai-context/reconstruction/integration-contracts/02-metadata-and-audio-sources.md` | 52, 99-111 |
| `.ai-context/reconstruction/data-contracts.md` | 29, 47 |
| `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md` | 104-110, 152-162 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
