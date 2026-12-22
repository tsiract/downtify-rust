# Background Loops and Cadences

> What the running server does on a timer, with no external scheduler.
> Capability layer: the recurrent maintenance the service performs on its own
> while it serves requests, one independent job per concern. Technology record:
> each `asyncio` task, its cadence, its first-run delay, and how a failure is
> contained. Parent: `../operational-requirements.md`. Cross-links:
> `../deployment-architecture.md` (startup order), `../failure-behavior.md`
> (per-capability failure), `04-backups-and-maintenance.md` (heavy-job line),
> `05-update-and-self-repair.md` (update loops), `06-discovery-and-shutdown.md`
> (announcer, shutdown). Evidence: `downtify/web/app.py:642-881`,
> `downtify/services/state.py:422-460`.

## Scope

In scope: every background loop spawned during `build_app`'s lifespan, its
cadence and first delay, and its failure isolation. Out of scope: readiness and
health (`02-health-and-readiness.md`), the log/redaction mechanics
(`03-logging-and-observability.md`), the backup schedule's product and the heavy
job line (`04-backups-and-maintenance.md`), the update/self-repair loops
(`05-update-and-self-repair.md`), and the announcer + shutdown ordering
(`06-discovery-and-shutdown.md`). The same loops appear as one row each in the
cadence summary of the parent index.

## Stable IDs

| id | Concern | Cadence | Section |
| --- | --- | --- | --- |
| `OPS-01` | Every loop is an in-process task, tracked and cancelled on shutdown | — | below |
| `OPS-06` | Disk guard pauses downloads before the disk fills | 30 s | below |
| `OPS-07` | Served-byte counters are buffered and flushed | 30 s | below |
| `OPS-08` | Playlist monitor sweep | 60 s | below |
| `OPS-09` | Downloaded-track reconcile sweep | 3600 s | below |
| `OPS-10` | Discovery cleanup + library-size snapshot | 3600 s | below |
| `OPS-11` | YouTube cookie keep-alive | 15 min (default) | below |
| `OPS-12` | Scheduled maintenance loops (backup, notifications, ratings, YouTube upgrade, artist art) | mixed | below |
| `OPS-20` | Music-trash watcher | 2 s wake | below |
| `OPS-21` | Spotify playlist cache warm | 300 s idle | below |
| `OPS-22` | Spotify companion tick | 60 s | below |
| `OPS-23` | Heavy-job supervisor tick | 3 s | below |

`OPS-01`, `06`–`12` are preserved from the pre-expansion single file; `OPS-20`…
`23` are added here. The update-check loop (`OPS-04`) and yt-dlp update loop
(`OPS-13`) are owned by `05-update-and-self-repair.md`.

## Body

### OPS-01 — The server owns its background work in-process

Every recurrent job is an `asyncio` task spawned during startup and tracked so
it can be cancelled on shutdown. There is no external scheduler, cron or worker.
Each task is added to a process-wide set and removed when it finishes; shutdown
cancels the set. (observed) Evidence: `downtify/web/app.py:642-881`,
`downtify/services/state.py:422-460`.

**Requirement.** A rebuild must run these loops in the same process lifecycle as
the API, started after the stores are open and cancelled on shutdown. A loop that
dies must not take the whole server down. Each loop wraps its body in a
`try/except` that logs and continues (never re-raises into the loop), so one
loop's exception cannot stop another loop or the API. (observed) Evidence:
`downtify/monitor/core.py:4107-4109`, `downtify/services/usage.py:342-347`,
`downtify/auth/traffic.py:159-167`, `downtify/core/update_check.py:118-123`.

A subset of spawned tasks (import batches, CSV batches, stream prefetch, audio
replace, monitor check runs, queue restore, Navidrome ratings) additionally takes
a "library-only" lease; their task names are matched by prefix at spawn.
(observed) Evidence: `downtify/services/state.py:424-455`.

### OPS-08 — The playlist monitor sweeps every 60 s

The monitor loop wakes every `MONITOR_LOOP_INTERVAL = 60` s and processes due
watches. A watch's due time is `last_checked + interval`, snapped for whole-day
intervals to `DOWNTIFY_MONITOR_SYNC_TIME` (never earlier than an unsnapped due
time). Each due watch is checked under a per-check time budget
(`WATCH_CHECK_BUDGET_SECONDS = 30 * 60` s); a watch that runs out defers its
remaining songs to the next sweep. (observed) Evidence:
`downtify/monitor/core.py:93,104,4030-4109`, `downtify/web/app.py:716-727`.

**Requirement.** The same loop must feed downloads through the shared parallel
download semaphore. The monitor waits on `queue_pause` (resuming 8 s after a
pause lifts) before and between watches. (observed) Evidence:
`downtify/web/app.py:714-715`, `downtify/monitor/core.py:96,4042-4045`.

### OPS-09 — A slower reconcile sweep forgets vanished files

A distinct hourly sweep (`RECONCILE_LOOP_INTERVAL = 3600` s) removes a
downloaded-track record once its file is gone from the registered library
folders, with a persisted reconcile log so results survive a restart. It runs
*before* the monitor sweep is spawned. External folder settings are re-resolved
each sweep, so changes need no restart. It waits on `queue_pause` with
`maintenance=True` (it only reads files, so the maintenance focus does not hold
it). (observed) Evidence: `downtify/web/app.py:660-663,746-753`,
`downtify/monitor/core.py:150,4248-4280`.

### OPS-10 — Discovery and usage loops run hourly

- ListenBrainz discovery cleanup runs hourly (`RUN_SECONDS = 3600`, first run
  after `FIRST_RUN_SECONDS = 600`), up to `MAX_PER_WATCH = 50` songs per watch
  per run; removals only happen for an admin while the music trash is on.
  (observed) Evidence: `downtify/services/discovery_cleanup.py:44-47,290-306`,
  `downtify/web/routes/listenbrainz.py:264-265`, `downtify/web/app.py:677-679`.
- Library-size snapshots run hourly (`USAGE_SNAPSHOT_INTERVAL = 3600`, first run
  after `USAGE_SNAPSHOT_FIRST_DELAY = 300` s) so the usage page has day-by-day
  growth even when nobody opens it. (observed) Evidence:
  `downtify/services/usage.py:64,68,350-363`, `downtify/web/app.py:774-776`.

### OPS-11 — YouTube cookies are kept signed in on a timer

When a cookies store exists, the loop refreshes the YouTube session cookies
every `DEFAULT_INTERVAL_MINUTES = 15`, overridable by
`DOWNTIFY_COOKIES_REFRESH_MINUTES` (clamped to `0` = off, else `5`–`1440`); the
first run waits `_STARTUP_DELAY_SECONDS = 30` s so boot is not slowed. Each pass
asks Google to rotate the session cookies, loads `https://www.youtube.com/` with
the jar, merges every changed cookie back into the file, and records the result
as the store's `health` (surfaced by `GET /api/cookies`). (observed) Evidence:
`downtify/sources/ytdlp/cookie_refresh.py:59-62,103-121,212-307`,
`downtify/web/app.py:728-735`.

### OPS-12 — Scheduled maintenance loops

- **Backups:** a schedule loop wakes every `SCHEDULE_CHECK_SECONDS = 600` s
  (first delay 120 s) and runs due automatic backups. The product policy and
  restore path live in `04-backups-and-maintenance.md`. (observed) Evidence:
  `downtify/web/routes/backups.py:43-44,150-159`, `downtify/web/app.py:802-805`.
- **Notifications:** a loop runs the dispatcher (poll `POLL_SECONDS = 3.0` s);
  it reads job records and sends what changed, off until an admin enables it.
  (observed) Evidence: `downtify/web/routes/notifications.py:988-995`,
  `downtify/integrations/notifications.py:114`, `downtify/web/app.py:806-810`.
- **Navidrome ratings:** a repeat schedule loop wakes every 3600 s (first delay
  600 s) and mirrors star ratings; its task name must not start with
  `navidrome-ratings` (that prefix is the library-only lease a running job
  holds). (observed) Evidence: `downtify/web/routes/navidrome_ratings.py:315-326`,
  `downtify/web/app.py:814-820`, `downtify/services/state.py:432`.
- **YouTube upgrade:** a nightly run at local hour `NIGHTLY_HOUR = 3`, in batches
  of `NIGHTLY_BATCH = 200`; it wakes at `seconds_until_hour`, starts at most one
  run per calendar day, and only when slskd and the music trash are ready.
  (observed) Evidence: `downtify/upgrade/youtube_upgrade.py:704-710,1508-1580`,
  `downtify/web/app.py:821-826`.
- **Artist art sharpen:** asks for a pass `FIRST_RUN_DELAY = 600` s after start
  and then every `RUN_EVERY = 24 h`, for the kinds the settings allow; the pass
  joins the end of the heavy-job line (see `OPS-23`). (observed) Evidence:
  `downtify/discovery/artist_art_sharpen.py:51-52,294-318`,
  `downtify/web/app.py:792-801`.

### OPS-06 — Downloads pause before the disk fills

A disk-guard loop samples free space of the folders Downtify writes to (the
download folder and the data folder) every `CHECK_SECONDS = 30` s, and pauses
downloads when the folder with the least free space drops below
`min_free_space_gb` (`DEFAULT_MIN_FREE_GB = 5`, `0` = off, clamped to
`MAX_MIN_FREE_GB = 10000`). It resumes only after every folder has
`RESUME_MARGIN_GB = 1` more than the limit again, so the queue does not flip
around the limit. A manual pause/resume takes over until space recovers.
(observed) Evidence: `downtify/downloads/disk_guard.py:30-46,96-173`,
`downtify/services/usage.py:337-347`, `downtify/web/app.py:777-780`.

### OPS-07 — Served-byte counters are buffered and flushed

Per-user served-byte counters are accumulated in memory (an event-loop write per
response would stall every request) and flushed by a loop every
`FLUSH_INTERVAL_SECONDS = 30` s off the event loop. Shutdown flushes once more.
(observed) Evidence: `downtify/auth/traffic.py:39,151-168`,
`downtify/web/app.py:736-741`, `downtify/services/state.py:541-545`.

### OPS-20 — The music-trash watcher drains queued trash work

When the music trash is configured, a watcher task publishes the trash journal's
changes to the library and, when the embedded worker is active, carries out the
queued moves, restores and expiries. It wakes on an event every
`_WATCH_SECONDS = 2.0` s, or immediately while more work is waiting (`continue`
without sitting out the interval). (observed) Evidence:
`downtify/web/routes/trash.py:45,407-430`, `downtify/web/app.py:671-675`.

### OPS-21 — Known Spotify playlists are kept cached

A loop keeps the cached Spotify track lists of known playlists fresh for the
playlist batch reports, sleeping `idle_seconds = 300` s between passes and
`delay_seconds = 1` s between individual playlists. With library-only mode on it
warms nothing. (observed) Evidence: `downtify/playlists/spotify_cache.py:475-505`,
`downtify/web/app.py:698-705`.

### OPS-22 — The Spotify companion is ticked

The companion store is opened before the monitor starts; a loop calls the
store's `tick` every `TICK_SECONDS = 60` s and sends the resulting health over
the WebSocket. (observed) Evidence:
`downtify/web/routes/spotify_companion.py:59,431-442`,
`downtify/web/app.py:709-713`.

### OPS-23 — The heavy-job supervisor is ticked

Heavy library jobs take turns under a memory budget (see
`04-backups-and-maintenance.md`). A supervisor loop calls the coordinator's
`tick` (and the memory-guard and focus ticks) every `LOOP_SECONDS = 3` s off the
event loop, and refreshes a big library's song count on a separate future.
(observed) Evidence: `downtify/web/routes/maintenance.py:67,123-148`,
`downtify/web/app.py:789-791`.

## Compatibility & deviations

- The off-event-loop pattern is a contract, not an optimisation: several loops
  run their SQLite/network work through `asyncio.to_thread` (`usage_snapshot`,
  `traffic_flush`, `coordinator.tick`, `cookie_refresh`) so a slow store cannot
  freeze the API. (observed) Evidence: `downtify/services/usage.py:360`,
  `downtify/auth/traffic.py:165`, `downtify/web/routes/maintenance.py:137`.
- Loop cadences are constants in code, not settings, except the cookie refresh
  interval (`DOWNTIFY_COOKIES_REFRESH_MINUTES`) and the disk-guard limit
  (`min_free_space_gb`). (observed) Evidence:
  `downtify/sources/ytdlp/cookie_refresh.py:103-121`,
  `downtify/downloads/disk_guard.py:43-53`.

## Open questions

- **Q-OPS-20:** Loop failure policy (whether a crashed loop task is restarted,
  and after what delay) was not fully traced; the spawn helper tracks tasks but
  no automatic restart of a finished task was found. Marked **unknown**.
- **Q-OPS-21:** Reconcile-log and monitor-log retention/rotation beyond the file
  location were not traced. Marked **unknown**.
- **Q-OPS-22:** Whether every loop tolerates `CancelledError` cleanly (only
  `cookie_refresh_loop` explicitly re-raises it) was not verified for all loops.
  Marked **unknown**.

## Evidence index

- `downtify/web/app.py:642-881` — lifespan; every `spawn_task` call.
- `downtify/services/state.py:422-460` — `spawn_task`, task tracking, lease prefixes.
- `downtify/monitor/core.py:93,96,104,150,4030-4109,4248-4280` — monitor + reconcile loops.
- `downtify/services/usage.py:64,68,337-363` — disk guard + usage snapshot loops.
- `downtify/services/discovery_cleanup.py:44-47,290-306` — discovery cleanup loop.
- `downtify/web/routes/listenbrainz.py:264-265` — cleanup loop wrapper.
- `downtify/sources/ytdlp/cookie_refresh.py:59-62,103-121,212-307` — cookie loop.
- `downtify/auth/traffic.py:39,151-168` — traffic flush loop.
- `downtify/downloads/disk_guard.py:30-46,96-173` — disk guard decision logic.
- `downtify/web/routes/backups.py:43-44,150-159` — backup schedule loop.
- `downtify/web/routes/notifications.py:988-995`; `downtify/integrations/notifications.py:114` — notifications.
- `downtify/web/routes/navidrome_ratings.py:315-326` — ratings schedule loop.
- `downtify/upgrade/youtube_upgrade.py:704-710,1508-1580` — nightly upgrade loop.
- `downtify/discovery/artist_art_sharpen.py:51-52,294-318` — artist-art sharpen loop.
- `downtify/web/routes/trash.py:45,407-430` — trash watcher.
- `downtify/playlists/spotify_cache.py:475-505` — Spotify cache loop.
- `downtify/web/routes/spotify_companion.py:59,431-442` — companion loop.
- `downtify/web/routes/maintenance.py:67,123-148` — heavy-job supervisor loop.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
