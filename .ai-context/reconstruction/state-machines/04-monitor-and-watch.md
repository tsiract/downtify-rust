# Monitor and watch — states and transitions

> **Purpose.** This document specifies the stateful machines of the Playlist
> Monitor: a **watch** (a monitored playlist, artist or podcast) and its activity
> states; the **retry backoff** that governs when a song a watch keeps failing to
> download is tried again; the **discovery-rotation row** that decides what happens
> to songs that leave a ListenBrainz discovery watch; the **artist-catalogue release
> state** shown for a watched artist; and the **reconciliation sweep** that forgets a
> downloaded song once its file is gone. A rebuild team needs these vocabularies to
> reproduce the Monitor page and the deliberate "a failing song is never given up
> on" rule. Cross-link `data-contracts/02-monitor-and-doctor-stores.md` (`DATA-02`)
> and `failure-behavior.md` (`FAIL-205`, `FAIL-206`).

## Scope

- **In scope:** the watch's own states (`STATE-15`); the watch retry/backoff machine
  (`STATE-16`); the discovery-rotation row states (`STATE-17`); the artist-catalogue
  release state (`STATE-18`); the reconciliation sweep and its held/forgotten result
  (`STATE-19`).
- **Out of scope:** the media fetchers (Spotify/YouTube Music/Deezer/MusicBrainz) and
  the song-matching; the download-queue item a watch's download becomes (see 02); the
  endpoint shapes; the trash lifecycle a discovery rotation reaches (see 05).
- **Compatibility target:** the observed system; every statement carries
  `Evidence: <path>:<line>` or is labelled `unknown`. Half 1 is the technology-free
  model; Half 2 is the technology record.

---

## Half 1 — Technology-free model

### `STATE-15` — monitor watch

- **State set (composed, not a single enum):**
  - **Enabled / disabled** — the `enabled` flag; a disabled watch is not scheduled.
    Evidence: `downtify/monitor/core.py:519-528` (observed).
  - **Due / not-due** — derived from `last_checked` and the watch's interval;
    a watch with no `last_checked` is due. Evidence:
    `downtify/monitor/core.py:286-297,140-146` (observed).
  - **Baseline pending** — an artist "new releases only" watch that still has to
    record the artist's current discography as already there. Evidence:
    `downtify/monitor/core.py:542-544` (observed).
- **Kind vocabulary:** `playlist`, `artist`, `podcast`. Evidence:
  `downtify/monitor/core.py:300-307` (observed).
- **Source vocabulary:** `spotify`, `youtube_music`, `deezer`, `musicbrainz`,
  `listenbrainz`. Evidence: `downtify/monitor/core.py:309-322` (observed).
- **Initial state:** a new watch is created enabled, due (`last_checked` empty), and
  (for a "new releases only" artist watch) baseline-pending. Evidence:
  `downtify/monitor/core.py:519-554,1326` (observed).
- **Terminal state:** none — the switch cycles; a watch is removed by deletion.
  Evidence: `downtify/monitor/core.py:883-899` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | enabled / due | a watch is created | — | a `monitored_playlists` row |
| due | not-due | a check finishes | the check did not run out of its time budget | `last_checked` written |
| due | due | a check runs out of its budget | — | `last_checked` is left out, so the watch stays due and carries on next sweep |
| enabled | disabled | the user disables it | — | not scheduled |
| disabled | enabled | the user enables it | — | scheduled again |
| (any) | baseline-pending | an artist "new releases only" watch is created | — | set |
| baseline-pending | (cleared) | the baseline discography is recorded | — | `baseline_pending` cleared |
| (any) | due (`last_checked` reset) | the watch is retargeted to a new source id | — | `last_checked`/`last_track_count` cleared |

  Evidence: `downtify/monitor/core.py:140-146,286-297,519-554,883-899,1326,1348`
  (observed).
- **Side effects / notes (observed):** the scheduler checks watches one at a time
  under a per-check time budget (`WATCH_CHECK_BUDGET_SECONDS = 30 * 60`); a check
  that runs out leaves the watch due. Evidence:
  `downtify/monitor/core.py:99-123,140-146`.
- **Persistence:** durable — a `monitored_playlists` row in the monitor DB; the
  schedule (`last_checked`) survives a restart. Evidence:
  `downtify/monitor/core.py:595-604` (observed).

### `STATE-16` — watch retry backoff

- **State set (per failing song, in `watch_failures`):**
  - **not-failing** (no row), **failing-and-waiting** (next try in the future),
    **failing-and-due** (next try is now or past).
  - The wait start-over is a single process-wide moment (`_started_over`); a song
    that failed before it counts as not-waiting. Evidence:
    `downtify/monitor/retry_backoff.py:41-46,104-117` (observed).
- **Initial state:** a song with no failure row is not-failing. Evidence:
  `downtify/monitor/watch_history.py:216-248` (observed).
- **Terminal state:** none — a failing song is **never given up on**; it only leaves
  the set by succeeding, leaving the playlist, or the watch being retargeted.
  Evidence: `downtify/monitor/retry_backoff.py:11-13,19`;
  `downtify/monitor/watch_history.py:13-15` (documented).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| not-failing | failing-and-waiting | a download attempt fails | — | a `watch_failures` row (attempts=1) |
| failing-and-waiting | failing-and-due | the computed next-try time passes | — | tried on the next check |
| failing-and-due | failing-and-waiting | it fails again | — | `attempts+1`, `last_failed_at` updated; the wait grows |
| failing-and-waiting | not-failing | it succeeds | — | the failure row is deleted |
| (any failing) | failing-and-due | "Check now" on the watch (tries every failure) | within an `every_failure` scope | waits ignored for that check |
| (any failing) | failing-and-due | the waits start over (a new Downtify/yt-dlp version, or other sources) | the song's last failure is before the start-over moment | tried on the next check |
| (any failing) | not-failing | "Forget failures" | — | the failure rows are dropped |

  Evidence: `downtify/monitor/retry_backoff.py:74-91,94-152`;
  `downtify/monitor/watch_history.py:120-151,250-279` (observed).
- **Guards / rules (observed/documented):**
  - The wait is the time failing divided by `WAIT_SHARE = 4`, clamped to
    `[MIN_WAIT = 1h, MAX_WAIT = 7d]`. Evidence:
    `downtify/monitor/retry_backoff.py:35-39,115-117`.
  - "Retried indefinitely" is deliberate: a failing watch song is not moved to a
    permanent `failed`; it waits and is retried (`FAIL-205`, `FAIL-206`). Evidence:
    `downtify/monitor/retry_backoff.py:11-13` (documented).
  - The fingerprint that triggers a start-over is the Downtify+yt-dlp version pair.
    Evidence: `downtify/monitor/retry_backoff.py:155-161`.
- **Persistence:** the `watch_failures` rows are durable; the start-over moment is
  read back from the queue state at start and is a process-global value. Evidence:
  `downtify/monitor/watch_history.py:65-77,216-248`;
  `downtify/monitor/retry_backoff.py:41-46,62-80` (observed).

### `STATE-17` — discovery-rotation row

- **State set:** `out`, `kept`, `trashed`. Evidence:
  `downtify/monitor/discovery_rotation.py:82-86` (observed).
- **Mode vocabulary (the watch's choice):** `keep` (default), `unless_kept`,
  `unless_played`. Evidence: `downtify/monitor/discovery_rotation.py:44-47`
  (observed).
- **Initial state:** a song that leaves the playlist becomes `out` (when it had a
  file). Evidence: `downtify/monitor/discovery_rotation.py:206-239` (observed).
- **Terminal states:** `kept` (kept for good), `trashed` (sent to the music trash).
  A song back in the playlist is removed from the tracking (no state). Evidence:
  `downtify/monitor/discovery_rotation.py:206-239,256-274` (observed).
- **Decision vocabulary:** `KEEP`, `TRASH`, `WAIT`. Evidence:
  `downtify/monitor/discovery_rotation.py:55-58` (observed).
- **Allowed transitions:**

| From | To | Trigger | Decision | Side effects |
| --- | --- | --- | --- | --- |
| (in playlist) | `out` | the song leaves the playlist | — | an `out` row with `left_at` |
| `out` | `out` | the song returns, then leaves again | — | the `out` row is deleted on return, re-created on leave |
| `out` | `kept` | decided KEEP after `weeks` out | mode not effective (`keep_all`), not downloaded here, liked, held elsewhere, starred, rated, or played enough | a `kept` row |
| `out` | `trashed` | decided TRASH after `weeks` out | the song was downloaded here and not kept | moved to the music trash; a `trashed` row |
| `out` | `out` (waits) | decided WAIT | Navidrome is set up but couldn't answer | tried again next run |

  Evidence: `downtify/monitor/discovery_rotation.py:129-155,241-254,256-274`
  (observed).
- **Guards (observed):** a song is only ever removed when this watch downloaded it
  itself; a song the library already had, another account owns, or another
  playlist/watch holds is kept for good. Evidence:
  `downtify/monitor/discovery_rotation.py:17-29,135-140,289-298` (documented).
- **Persistence:** durable — `discovery_left` (state) and `discovery_options`
  (mode/weeks) in the monitor DB. Evidence:
  `downtify/monitor/discovery_rotation.py:60-80` (observed).

### `STATE-18` — artist-catalogue release state

- **State set:** `complete`, `partly`, `upcoming`, `missing`, `skipped`,
  `not_watched`, `off`, `not_own`. Evidence:
  `downtify/monitor/artist_catalogue.py:57-68` (observed).
- **Choice vocabulary (the user's per-release choice):** `''` (follow the watch),
  `on` (download), `off` (never). Evidence:
  `downtify/monitor/artist_catalogue.py:55` (observed).
- **Initial state:** a listed release with no tracklist read yet is `missing` if
  wanted, `upcoming` if announced but not out, `not_watched` if its type/kind isn't
  watched, `skipped` if it predates a "new releases only" watch, or `not_own` if it
  is a guest spot/bootleg. Evidence:
  `downtify/monitor/artist_catalogue.py:17-40` (documented).
- **Terminal states:** none of its own — the state is recomputed from the library's
  holdings each time the catalogue is viewed; `off` and `not_own` are effectively
  sticky choices/flags.
- **Allowed transitions (derived):**

| From | To | Trigger | Guard |
| --- | --- | --- | --- |
| `missing` | `partly` | some tracks arrive | at least one but not all tracks held |
| `partly` | `complete` | every track arrives | every track of the tracklist held |
| `upcoming` | (`missing`/`partly`/`complete`) | the release date passes and tracks arrive | a check on or after the release day |
| `missing`/`partly` | `off` | the user switches the release off | — |
| (any) | `not_own` | the release is found not to be the artist's own | a guest spot or bootleg |

  Evidence: `downtify/monitor/artist_catalogue.py:17-40,59-68` (documented); the
  ordering that makes one row of a duplicate listing take the best state is
  `downtify/monitor/artist_catalogue.py:676-678,730-732` (observed).
- **Persistence:** derived from `artist_catalogue` (the last listing) plus the
  library's holdings — computed per read, not stored as a single status. Evidence:
  `downtify/monitor/artist_catalogue.py:91-125,676-732` (observed/inferred).

### `STATE-19` — reconciliation sweep

- **State set (the sweep's result):** **normal** (it forgot the missing songs) or
  **held** (it would forget too many, so it forgot none and an admin must confirm).
  Evidence: `downtify/monitor/reconcile_log.py:1-21,48-52` (observed).
- **Watch-event outcome vocabulary (beside it):** `downloaded`, `linked`,
  `unknown`. Evidence: `downtify/monitor/watch_history.py:32-38` (observed).
- **Initial state:** no sweep recorded yet. Evidence:
  `downtify/monitor/reconcile_log.py:63-73` (observed).
- **Terminal state:** none — sweeps repeat hourly.
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | recorded (normal) | an hourly sweep finds missing files | fewer than `HOLD_MIN` missing, or fewer than `HOLD_SHARE` of all | the affected `downloaded_tracks` rows are forgotten so the watch re-downloads |
| (none) | recorded (held) | an hourly sweep | at least `HOLD_MIN` (50) missing **and** at least `HOLD_SHARE` (0.10) of all | nothing forgotten; the Monitor page asks an admin |
| recorded (held) | recorded (normal) | a later sweep finds fewer missing | the hold threshold no longer met | the hold clears by itself |

  Evidence: `downtify/monitor/reconcile_log.py:33-52,55-80`;
  `downtify/monitor/core.py:4112-4280` (observed).
- **Side effects / notes (observed):**
  - The sweep runs independently of the per-watch schedule, every
    `RECONCILE_LOOP_INTERVAL = 3600` seconds, and reads external folder settings
    each sweep. Evidence: `downtify/monitor/core.py:149-150,4248-4280`.
  - A held sweep exists because a briefly absent library folder would otherwise look
    like every song gone at once (issue #394). Evidence:
    `downtify/monitor/reconcile_log.py:1-21` (documented).
- **Persistence:** durable — `monitor_reconcile.json` beside the databases (safe to
  lose), the forgotten-songs list (`KEEP = 500`) and the last sweep. The sweep's
  effect is durable in `downloaded_tracks`/`watch_events`. Evidence:
  `downtify/monitor/reconcile_log.py:11-19,33-41,75-80` (observed/documented).

---

## Half 2 — Technology record

| Concern | Technology | Evidence |
| --- | --- | --- |
| Watches | `monitored_playlists` in the monitor DB | `downtify/monitor/core.py:595-604` |
| Watch loop cadence | `MONITOR_LOOP_INTERVAL = 60`, `_WATCH_RESUME_DELAY`, `_RECONCILE_RESUME_DELAY` | `downtify/monitor/core.py:93-104` |
| Retry/backoff | `retry_backoff` (`MIN_WAIT`/`MAX_WAIT`/`WAIT_SHARE`; `_started_over`); `watch_failures` | `downtify/monitor/retry_backoff.py:35-46`; `downtify/monitor/watch_history.py:65-77` |
| Discovery rotation | `discovery_left`, `discovery_options` | `downtify/monitor/discovery_rotation.py:60-80` |
| Artist catalogue | `artist_catalogue` table + computed view | `downtify/monitor/artist_catalogue.py:91-125` |
| Reconciliation | `reconcile_log.ReconcileLog` (`monitor_reconcile.json`), `reconcile_loop` | `downtify/monitor/reconcile_log.py:33-80`; `downtify/monitor/core.py:4248-4280` |
| Watch history | `watch_events`, `watch_failures` | `downtify/monitor/watch_history.py:45-78` |

Cross-links: this machine's store record is `data-contracts/02-monitor-and-doctor-stores.md`
(`DATA-02`); the trash a rotation reaches is `STATE-20` in 05; the download a watch
starts is `STATE-05` in 02; the failure outcomes are `failure-behavior/02`
(`FAIL-205`, `FAIL-206`).

## Compatibility & deviations

- **A watch never permanently fails a song.** A rebuild **MUST NOT** introduce a
  permanent `failed` for a watch song: it waits under the backoff and is retried
  (`FAIL-205`, `FAIL-206`). Evidence:
  `downtify/monitor/retry_backoff.py:11-13`.
- **Status codes vs. derived states.** Some "states" here are computed per read
  (`due`, the artist-catalogue release state) and some are stored (the discovery
  row, the watch flag). A rebuild **MUST** keep the stored ones durable and **MAY**
  recompute the derived ones. Evidence:
  `downtify/monitor/core.py:286-297`;
  `downtify/monitor/artist_catalogue.py:676-732`.
- **A held sweep is a first-class state.** A rebuild **MUST** preserve the hold so a
  briefly absent folder never mass-forgets a library. Evidence:
  `downtify/monitor/reconcile_log.py:48-52`.

## Open questions

- `Q-1` — **The full `monitored_playlists` column set and the exact due computation
  with a per-watch timetable** (a sync time env var is referenced) is `unknown, see
  downtify/monitor/core.py` (`_next_due_at`) and `data-contracts/02`. Partially
  `unknown`.
- `Q-2` — **The full `artist_catalogue` state derivation** (which holdings count,
  and the exact rule for `skipped`/`not_own`) is summarised from the docstring, not
  enumerated in the computed code. `unknown, see
  downtify/monitor/artist_catalogue.py:676-732`. Partially `unknown`.
- `Q-3` — **The `watch_events` provenance row's full field set** (watch key/name at
  the time, backfill flag) is summarised. `unknown, see
  downtify/monitor/watch_history.py` and `data-contracts/02`. `unknown`.
- `Q-4` — **Where the retry start-over moment is persisted.** The module reads it
  back through the queue state but the exact key is `unknown, see
  downtify/monitor/retry_backoff.py` (`set_started_over`/`started_over` callers).
  `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/monitor/core.py` | 93-150, 286-322, 519-554, 595-604, 883-899, 1326-1348, 4112-4280 |
| `downtify/monitor/retry_backoff.py` | 11-46, 62-117, 120-161 |
| `downtify/monitor/watch_history.py` | 32-38, 45-78, 120-151, 216-279 |
| `downtify/monitor/discovery_rotation.py` | 17-86, 129-155, 206-298 |
| `downtify/monitor/artist_catalogue.py` | 17-68, 91-125, 676-732 |
| `downtify/monitor/reconcile_log.py` | 1-80 |

Cross-links: `data-contracts/02-monitor-and-doctor-stores.md` (`DATA-02`),
`failure-behavior.md` (`FAIL-205`, `FAIL-206`), `operational-requirements.md`
(`OPS-*`), `api-contracts.md` (monitor endpoints).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
