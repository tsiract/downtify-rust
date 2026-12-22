# Resource and Capacity

> **Purpose.** The resource budgets a rebuild must reproduce so the service stays
> within its memory and disk envelope: the memory budget and its pressure levels,
> the single heavy-job line, the download-slot bounds, the database connection-pool
> bounds, the disk guard, the streaming/transcoding size and concurrency caps, the
> API listing bounds, and the buffered per-user traffic counters. Each constant is
> reproduced with its **provenance** (a code constant, an env default, a setting,
> or a labelled estimated/measured value).
>
> **Capability layer:** bounded concurrency and bounded sizes — at most one heavy
> job, a configured number of downloads, a pool of database connections, caches
> that evict by size, and listings that are paged/capped. **Technology record:**
> the concrete constants (`MemoryLevel`, `slots`, `careful_cap`, the coordinator
> line, `asyncio.Semaphore` pools, the pool settings, `StreamCache`/`Transcoder`
> caps, the activity page bound).
>
> Parent: `../non-functional-requirements.md`. Cross-links:
> `../operational-requirements.md` (`OPS-05` heavy-job line, `OPS-06` disk guard,
> `OPS-07` traffic flush), `../deployment-architecture.md` (`DEP-20`/`DEP-24`/`DEP-27`),
> `../failure-behavior.md` (`FAIL-*`). Evidence: `downtify/maintenance/`,
> `downtify/player/stream.py`, `downtify/player/transcode.py`,
> `downtify/core/db/config.py`, `downtify/auth/activity.py`,
> `downtify/auth/traffic.py`.

## Scope

In scope: the constants that bound memory, concurrency, connection count, disk
use, cache size, page/listing size and buffered writes. Out of scope: the memory
*recommendation UI* mechanics and the loop cadences that use these budgets (see
`../operational-requirements.md`), and the physical data model
(`../data-contracts.md`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `NFR-09` | Memory budget + pressure levels (normal/careful/hold, critical) | below |
| `NFR-10` | Automatic budget derivation (setting / cgroup 85% / half machine) | below |
| `NFR-11` | Recommended-memory constants and their provenance labels | below |
| `NFR-12` | Heavy-job line: `slots()` 0/1, one job at a time, persisted line | below |
| `NFR-13` | Download-slot bounds (parallel + dedicated maintenance slots, Focus) | below |
| `NFR-14` | Database connection-pool bounds | below |
| `NFR-15` | Disk guard thresholds | below |
| `NFR-16` | Stream cache, transcode cache and the 600 s duration cap | below |
| `NFR-17` | API listing / page bounds | below |
| `NFR-18` | Buffered per-user traffic counters | below |

`NFR-09`…`NFR-18` are new ids allocated by this expansion. (observed) Evidence:
this table.

## Body

### Capability layer

Downtify bounds its own resource use in four places: (1) a **memory budget** with
pressure levels that throttle new work before memory runs out; (2) a **single
heavy-job line** so two expensive library jobs never run at once; (3) **caches
that evict by size** (stream and transcode); and (4) **paged/capped listings** so
an API answer stays bounded. A rebuild MUST keep each bound and its default.

### Technology record

**Memory budget and pressure levels — `NFR-09`.** A ratio of `used / budget` drives
`normal → careful → hold`: **careful at 70 %** (left below 65 %) and **hold at
85 %** (left only below 60 % and at least **30 s** after it began), with
**critical at 95 %** entering `hold` at once; a level must persist
`SUSTAIN_SECONDS = 10.0` s before it counts, so a one-reading spike does not raise
it. (observed) Evidence: `downtify/maintenance/memory.py:27,160-224`. The effects:
on `careful` at most half the parallel downloads run at once and one watch check
at a time (instead of two); on `hold` nothing new starts (downloads, watch checks,
the hourly file check) while running work finishes; **nothing is cancelled**, and
both lift by themselves as memory falls. (documented) Evidence:
`downtify/maintenance/memory_guard.py:1-27,89-92,349-371`.

**Automatic budget derivation — `NFR-10`.** `budget_bytes` returns, in order: an
explicit `memory_budget_gb` setting (if > 0); else `min(cgroup_limit, machine) *
85 / 100` when a cgroup limit exists; else **half of machine RAM**; else `None`
(unknown). `memory_budget_gb` is clamped to 0–1024 GB (0 = automatic). (observed)
Evidence: `downtify/maintenance/memory.py:130-157`. The auto-share is
`85 / 100` and the "careful" target the recommendation aims under is
`70 / 100` (`_CAREFUL_SHARE`). (observed) Evidence:
`downtify/maintenance/memory_guard.py:58-65`.

**Recommended-memory constants (provenance) — `NFR-11`.** The source labels each
constant with its provenance, reproduced here verbatim as the source states it:
`BASE_MIB = 340` (measured), `PER_1K_SONGS_MIB = 12` (measured),
`PER_DOWNLOAD_MIB = 60` (estimated), `HEADROOM_MIB = 840` (measured); the
recommendation is a conservative plain sum rounded up to whole GB, with a minimum
of 1 GB. (observed: the labels; the values themselves are `measured`/`estimated`
as annotated) Evidence: `downtify/maintenance/memory.py:16-21,240-249`.

**Heavy-job line — `NFR-12`.** `slots(level, used, budget)` returns **0 while the
level is `hold`, otherwise 1** — at most **one** heavy job runs at once; `used`
and `budget` no longer affect the count. (observed) Evidence:
`downtify/maintenance/memory.py:227-231`. The coordinator admits one heavy job at
a time: a caller gets a turn immediately if a slot is free and nothing waits,
otherwise the run is kept in a **persisted line** (saved to a file under the data
dir and reloaded at startup) and answered `202` with its position; `tick` starts
the next waiting run when memory allows; hand-fix jobs jump the queue. (observed /
documented) Evidence: `downtify/maintenance/coordinator.py:1-11`,
`../operational-requirements/04-backups-and-maintenance.md` `OPS-05`. The line
keeps `HISTORY_MAX = 30` past runs and a `RESUME_GRACE_SECONDS = 30.0` restart
grace. (observed) Evidence: `downtify/maintenance/coordinator.py:41,57-61`.

**Download-slot bounds — `NFR-13`.** `max_parallel_downloads` bounds the songs
being downloaded at once. `maintenance_download_slots` is a whole number **0
(shared) to `MAX_SLOTS = 8`** (`clamp`); above 0, maintenance downloads get that
many **dedicated** slots that normal downloads never use. While **Focus** is on,
the maintenance job gets a pool of **every** slot (shared + dedicated together),
and the downloads Focus holds keep their shared slots. (observed) Evidence:
`downtify/maintenance/slots.py:1-16,29-58,61-77,93-111`.
`careful_cap(slots) = max(1, slots // 2)` — at most half the slots on `careful`.
(observed) Evidence: `downtify/maintenance/memory_guard.py:89-92`.

**Database connection-pool bounds — `NFR-14`.** The default pool is
**`pool_min = 2`, `pool_max = 20`, `pool_timeout = 10.0`** seconds, overridable by
`DB_POOL_MIN` / `DB_POOL_MAX` / `DB_POOL_TIMEOUT`; validation requires
`pool_min ≥ 0`, `pool_max ≥ 1` and `pool_max ≥ pool_min`. (observed) Evidence:
`downtify/core/db/config.py:132-170`. See also `../deployment-architecture.md`
`DEP-24`.

**Disk guard — `NFR-15`.** A disk-guard loop pauses downloads before the volume
fills: it samples free space of the download and data folders every
`CHECK_SECONDS = 30` s, pausing when free space drops below `min_free_space_gb`
(default **5**; `0` = off) and resuming once every folder has
`RESUME_MARGIN_GB = 1` above the limit. (observed / documented) Evidence:
`../deployment-architecture/05-database-backends-and-topology.md` `DEP-27`,
`../operational-requirements.md`; code: `downtify/downloads/disk_guard.py:8-46`,
`downtify/web/app.py:777-780`. (The guard's cadence is catalogued as `OPS-06`.)

**Stream / transcode caps — `NFR-16`.**
- **Stream cache:** default size cap `DEFAULT_STREAM_CACHE_MB = 1024`, default
  concurrency `DEFAULT_STREAM_CONCURRENCY = 2`; a second, **music-video preview**
  cache defaults to `DEFAULT_VIDEO_PREVIEW_CACHE_MB = 512` and **one** download at
  a time. Env overrides: `DOWNTIFY_STREAM_CACHE_MB`,
  `DOWNTIFY_STREAM_CONCURRENCY`, `DOWNTIFY_VIDEO_PREVIEW_CACHE_MB`. Concurrency is
  an `asyncio.Semaphore`. (observed) Evidence:
  `downtify/player/stream.py:152-158,244-259,482-517`.
- **Transcode cache:** default `DEFAULT_CACHE_BYTES = 2 GiB`, default
  `DEFAULT_MAX_CONCURRENT = 2`, `TRANSCODE_TIMEOUT = 300.0` s; allowed bitrates
  `(96, 128, 160, 192, 256, 320)`. Env: `DOWNTIFY_TRANSCODE_CACHE_MB`,
  `DOWNTIFY_TRANSCODE_CONCURRENCY`. (observed) Evidence:
  `downtify/player/transcode.py:47-53,170-183,326-346`.
- **Duration cap:** `MAX_TRACK_DURATION_SECONDS = 600` (10 minutes) is the default
  bound for both downloads and streaming; a cached stream past the bound is
  deleted rather than served; `0` serves everything. (observed) Evidence:
  `downtify/downloads/downloader.py:170,194-196`;
  `downtify/player/stream.py:194-196,198-205,287-312`.
- Both caches evict **least-recently-used first** until under their size limit,
  and never serve a `.part` file. (observed) Evidence:
  `downtify/player/stream.py:234-242,441-472`,
  `downtify/player/transcode.py:16-24,295-323`.

**API listing / page bounds — `NFR-17`.** The activity listing is paged:
`MAX_PAGE = 200` entries per request (a request asks for `limit + 1` to detect a
next page). The now-playing record keeps at most `MAX_QUEUE = 500` songs of a
player's queue (cut around the one playing, keeping `QUEUE_HISTORY = 50` before
it). (observed) Evidence: `downtify/auth/activity.py:38-44,196-230,450-477`.

**Buffered traffic counters — `NFR-18`.** Per-user traffic (`in` bytes fetched
upstream, `out` bytes served) is kept as **counters** (one row per
`(user_id, direction)`), not events. Adding **only touches memory** — the
middleware runs on the event loop for every response, so a database write there
would stall every request — and a background loop flushes the pending bytes every
`FLUSH_INTERVAL_SECONDS = 30` s; `totals()` includes unsaved bytes; a failed flush
puts the bytes back for the next try. Deleting an account drops its rows.
(observed) Evidence: `downtify/auth/traffic.py:1-19,38-39,83-137,151-167`.

### Provenance summary

| Constant | Value | Kind | Evidence |
| --- | --- | --- | --- |
| `CAREFUL_ON` / `HOLD_ON` / `CRITICAL` | 0.70 / 0.85 / 0.95 | code constant | `memory.py:174-179` |
| `SUSTAIN_SECONDS` | 10.0 s | code constant | `memory.py:27` |
| `_AUTO_SHARE_OF_LIMIT` | 0.85 | code constant | `memory_guard.py:62` |
| `BASE_MIB` / `PER_1K_SONGS_MIB` / `PER_DOWNLOAD_MIB` / `HEADROOM_MIB` | 340 / 12 / 60 / 840 | source-labelled measured / measured / estimated / measured | `memory.py:16-21` |
| `slots(...)` | 0 on `hold`, else 1 | code constant | `memory.py:227-231` |
| `MAX_SLOTS` (maintenance) | 8 | code constant | `slots.py:30` |
| `pool_min` / `pool_max` / `pool_timeout` | 2 / 20 / 10.0 | env default | `config.py:136-138` |
| `min_free_space_gb` / `RESUME_MARGIN_GB` | 5 / 1 | setting default / code constant | `disk_guard.py` (via DEP-27) |
| stream cache / concurrency | 1024 MB / 2 | env default | `stream.py:153,158` |
| video-preview cache / concurrency | 512 MB / 1 | env default | `stream.py:155,514` |
| transcode cache / concurrency / timeout | 2 GiB / 2 / 300 s | code constant | `transcode.py:49,51,53` |
| `MAX_TRACK_DURATION_SECONDS` | 600 | code constant | `downloader.py:170` |
| activity `MAX_PAGE` / `MAX_QUEUE` | 200 / 500 | code constant | `activity.py:40,42` |
| `FLUSH_INTERVAL_SECONDS` | 30 s | code constant | `traffic.py:39` |

## Compatibility & deviations

- **`documented` vs `observed`.** The pressure-level constants, pool bounds, cache
  caps and page bounds are read from source (`observed`). The memory
  *recommendation* values are carried with the source's own `measured`/`estimated`
  labels — they are not re-measured here. (observed / documented) Evidence:
  `NFR-11`, `downtify/maintenance/memory.py:16-21`.
- **`min_free_space_gb` default (5) and `RESUME_MARGIN_GB` (1)** are taken from the
  DEP/disk-guard record in this package, which cites the code; the exact default
  was cross-read there rather than re-derived. (documented) Evidence:
  `../deployment-architecture/05-database-backends-and-topology.md` `DEP-27`.
- **No absolute memory NFR.** The budget and levels are *relative* to the detected
  limit or machine; there is no fixed MB/GB memory target to meet. (observed)
  Evidence: `NFR-10`.

## Open questions

- **Q-NFR-9** — The exact `disk_guard.py` constant names/values (`min_free_space_gb`,
  `RESUME_MARGIN_GB`, `CHECK_SECONDS`) are cited here via the DEP/`OPS` records and
  a partial source read; a full re-read for line numbers is outstanding. Class:
  **documented** (values), line-precise class **unknown**. Evidence:
  `../deployment-architecture/05-database-backends-and-topology.md` `DEP-27`.
- **Q-NFR-10** — Whether any deployment relies on the pool defaults (2/20/10) as a
  contract for the documented "many clients" case, or sizes them per host, was not
  traced. Class: **unknown**. Evidence:
  `../deployment-architecture/05-database-backends-and-topology.md` Q-13.
- **Q-NFR-11** — Whether the stream/transcode cache limits are enforced across
  process boundaries (the fold worker) was not traced; each `StreamCache`/
  `Transcoder` keeps its own directory and limit. Class: **unknown**. Evidence:
  `downtify/player/stream.py:482-517`, `downtify/player/transcode.py:326-346`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/maintenance/memory.py:16-27,130-157,160-231,240-249` | levels, budget derivation, slots, recommendation constants |
| `downtify/maintenance/memory_guard.py:1-27,58-65,89-92,336-408` | budget shares, careful cap, guard/advice |
| `downtify/maintenance/coordinator.py:1-11,41,57-61,603-751` | heavy-job line, one at a time, persistence |
| `downtify/maintenance/slots.py:1-16,29-58,93-111` | parallel + dedicated slots, Focus pool |
| `downtify/core/db/config.py:132-170` | pool bounds and validation |
| `downtify/player/stream.py:152-158,234-259,441-517` | stream/video-preview cache caps, LRU prune, concurrency |
| `downtify/player/transcode.py:47-53,170-183,295-346` | transcode cache cap, concurrency, timeout, bitrates |
| `downtify/downloads/downloader.py:170,194-196` | `MAX_TRACK_DURATION_SECONDS = 600` |
| `downtify/auth/activity.py:38-44,196-230,450-477` | activity page bound, now-playing queue bound |
| `downtify/auth/traffic.py:1-19,38-39,83-137,151-167` | buffered traffic counters |
| `downtify/downloads/disk_guard.py`, `downtify/web/app.py:777-780` | disk guard (via DEP-27) |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
