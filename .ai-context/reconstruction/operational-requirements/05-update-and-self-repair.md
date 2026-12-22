# Update and Self-Repair

> How the running service watches for a newer version of itself and of its
> downloader, and how it repairs a broken download path without losing work.
> Capability layer: an advisory "a newer Downtify is out" signal that never
> blocks a page, and a self-repair loop that can swap the downloader binary and
> restart onto it. Technology record: the GitHub Releases check, the yt-dlp
> updater and health monitor, the quiet-restart gate, and the in-process
> restart. Parent: `../operational-requirements.md`. Cross-links:
> `../integration-contracts.md` (INT-16, INT-17), `../failure-behavior.md`
> (CAP-03, CAP-15), `02-health-and-readiness.md` (port/restart),
> `06-discovery-and-shutdown.md` (shutdown). Evidence:
> `downtify/core/update_check.py`, `downtify/sources/ytdlp/update.py`,
> `downtify/sources/ytdlp/health.py`, `downtify/web/app.py:238-291,754-771`.

## Scope

In scope: the hourly Downtify update check, the yt-dlp self-update loop, the
health monitor that triggers repair, the quiet-restart gate, and the re-queue of
previously failing work after a repair. Out of scope: the general loop catalogue
(`01-background-loops-and-cadences.md`) and the graceful-shutdown ordering
(`06-discovery-and-shutdown.md`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `OPS-04` | Update check runs hourly and never blocks a page | below |
| `OPS-13` | yt-dlp self-updates and can request a restart when idle | below |
| `OPS-29` | The yt-dlp update loop's cadence and PyPI check | below |
| `OPS-30` | The quiet-restart gate and post-repair re-queue | below |

`OPS-04`/`13` are preserved from the pre-expansion file; `OPS-29`/`30` are added.

## Body

### OPS-04 — Update check runs hourly and never blocks a page

A loop checks GitHub Releases
(`https://api.github.com/repos/henriquesebastiao/downtify/releases/latest`)
once immediately and then every `CHECK_INTERVAL_SECONDS = 3600` s, with a
`REQUEST_TIMEOUT = 10` s; the network call runs in a worker thread via
`asyncio.to_thread`. The result is cached in an `UpdateChecker`; the
`GET /api/check_update` endpoint only reads that cache, so a page load never
waits on GitHub. The check never raises: a network error or GitHub's
unauthenticated rate limit just carries the previous result over until the next
hour. Version parsing tolerates `2.11.0`, `v2.11.0` and `Downtify 2.11.0`. The
cached status shape is `{current_version, latest_version, update_available,
release_url, last_checked}`; before the first run the endpoint returns `None`.
(observed) Evidence: `downtify/core/update_check.py:20-123`,
`downtify/web/app.py:754-763`, `downtify/web/routes/system.py:75-83`,
`../integration-contracts.md` INT-16.

**Requirement.** A rebuild must keep the outbound check off the request path and
must not fail a request when GitHub is unreachable.

### OPS-13 — yt-dlp self-updates and can request a restart when idle

A yt-dlp update loop drives a `YtdlpUpdater` with a health monitor. When YouTube
downloads keep failing and a tested fix is ready, the updater may restart the
server — but only when Downtify is "quiet": nothing queued/downloading and no
long job running, or after a drain wait. The download queue is saved before the
restart and carried on afterwards, so an in-flight queue survives. (observed)
Evidence: `downtify/web/app.py:238-291,764-771`, `downtify/sources/ytdlp/update.py`,
`downtify/sources/ytdlp/health.py`, `../integration-contracts.md` INT-17.

### OPS-29 — The yt-dlp update loop's cadence and PyPI check

The loop notes the boot outcome (`after_boot`), waits
`STARTUP_DELAY_SECONDS = 120` s so boot is not slowed, then ticks every
`TICK_SECONDS = 60` s. On each tick, if `check_due()` it runs `check_now()` in a
worker thread, then calls `maybe_restart()`.

- `check_due()` is true daily (`CHECK_SECONDS = 24 * 3600`) while the updater is
  switched on; while it is off (or urgent) it only runs when YouTube downloads
  keep failing, at `URGENT_GAP_SECONDS = 2 * 3600` — i.e. "repair within two
  hours". (observed) Evidence: `downtify/sources/ytdlp/update.py:78-93,684-693,1345-1361`.
- `after_boot` drops a saved yt-dlp copy that would not load and falls back to
  the previous/built-in build (announced once), and announces a newly used
  version once. A candidate wheel larger than `MAX_WHEEL_BYTES = 40 MiB` is
  refused; a tested fix is verified within `TEST_TIMEOUT_SECONDS = 180` s.
  (observed) Evidence: `downtify/sources/ytdlp/update.py:89-93,612-649`.

### OPS-30 — The quiet-restart gate and post-repair re-queue

A restart happens only when `maybe_restart` finds a different yt-dlp waiting,
the updater is on and `auto_restart` is set, and the server is idle. "Idle"
means the app reports itself quiet; if not, the failing-restart path is used:
restart only when long jobs are quiet **and** either nothing is downloading or
the drain wait has elapsed (`DRAIN_SECONDS = 300`). The gate calls
`request_restart`, which stops the server so the CLI restarts it in the same
process (see `OPS-14`). After a repair, `on_repaired` starts the retry waits
over (`start_retry_waits_over('YouTube downloads repaired')`) so watch songs that
failed meanwhile are tried at the next check. (observed) Evidence:
`downtify/web/app.py:244-266`, `downtify/sources/ytdlp/update.py:91-93,1288-1342`.

**Requirement.** A rebuild must never restart mid-download or mid-long-job
without first saving the queue; a repair that cannot restart quietly must wait,
not force.

## Compatibility & deviations

- The updater's "update yt-dlp by itself" switch is a setting (`enabled`), and
  the repair can still run the no-download parts (and report that an update is
  out) while switched off. (observed) Evidence:
  `downtify/sources/ytdlp/update.py:98-117,684-693`, `downtify/web/app.py:268-291`.
- The restart is in-process (`os.execv`): the PID does not change. This differs
  from an orchestrator restart, and is shared with the port-change path.
  (observed) Evidence: `downtify/cli.py:246-253`, `downtify/core/server_port.py:8-11`.

## Open questions

- **Q-OPS-28:** The exact set of "long jobs" the quiet-restart checks
  (`_long_jobs_quiet`) and how it enumerates them was read only at the call site.
  Marked **unknown**. Evidence: `downtify/web/app.py:249`.
- **Q-OPS-29:** Whether a nightly vs stable yt-dlp channel selection changes the
  restart gating beyond the version comparison was not fully traced. Marked
  **unknown**. Evidence: `downtify/sources/ytdlp/update.py:95-96,657-677`.

## Evidence index

- `downtify/core/update_check.py:20-123` — GitHub Releases check loop and cache.
- `downtify/web/routes/system.py:75-83` — `GET /api/check_update` reads the cache.
- `downtify/sources/ytdlp/update.py:78-93,612-693,1288-1361` — updater, cadence, restart gate.
- `downtify/sources/ytdlp/health.py` — YouTube health monitor.
- `downtify/web/app.py:238-291,754-771` — updater wiring; both loops spawned.
- `downtify/cli.py:246-253` — in-process restart on `restart_wanted`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
