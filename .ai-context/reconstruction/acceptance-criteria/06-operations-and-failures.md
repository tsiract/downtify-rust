# Acceptance Criteria — 06 · Operations and failures

> **Purpose.** This band states the observable acceptance for running the service:
> the load-bearing startup order and its resumable restart, health/readiness, the
> SQLite↔PostgreSQL backend switch and its markers, migration safety, backup/restore,
> the update and self-repair machinery, the fail-closed guard on irreversible
> operations, LAN discovery, ordered shutdown, and the listen-port precedence. Each
> scenario is source-free and names the exact status, code or ordering a rebuild must
> reproduce, so that "a restart resumes rather than corrupts" is a testable claim.

## Scope

**Covers**

- Startup readiness, resume ordering and shutdown (`DEP-17`…`DEP-19`, `OPS-02`,
  `OPS-17`, `OPS-31`, `FAIL-409`, `FAIL-414`).
- Health semantics and the container probe (`API-01-02`, `OPS-03`, `OPS-24`,
  `FAIL-401`/`-402`/`-403`).
- Backend markers and migration safety (`DEV-05`, `FAIL-404`…`FAIL-408`), backup/
  restore (`OPS-26`/`-27`), heavy-job serialisation (`OPS-05`), update and self-repair
  (`OPS-04`, `OPS-13`, `OPS-29`, `OPS-30`), the destructive-op guard (`OPS-28`),
  LAN discovery (`OPS-18`, `OPS-32`, `OPS-33`) and port precedence (`OPS-14`,
  `DEV-07`, `DEV-12`).

**Does not cover**

- The loops' individual business outcomes (bands `AC-3xx`/`AC-5xx`); this band covers
  their lifecycle, cadence and independence.

**Band.** This file owns `AC-601`–`AC-616`.

## Scenarios

### AC-601 — Startup is ready-gated, ordered, and resumes interrupted work

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `DEP-17`, `DEP-19`, `OPS-02`, `RG-VER-05`
**GIVEN** a cold start
**WHEN** the lifespan runs
**THEN** the API answers only **after** all pre-`yield` steps complete in order
(including seeding the reconcile log **before** the monitor sweep); interrupted work
resumes in the order **library upgrade → download queue → YouTube upgrade**, each
independent and non-fatal (library upgrade is skipped in library-only mode); and the
final step logs "ready".

**Source:** Evidence: `.ai-context/reconstruction/deployment-architecture/04-startup-and-shutdown-sequence.md:54-57,69-71`, `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:91`

### AC-602 — A restart mid-operation resumes without corruption

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `DEP-19`, `FAIL-409`, `RG-VER-05`
**GIVEN** the process killed mid-download, mid-upgrade or mid-sweep
**WHEN** it restarts
**THEN** each interrupted operation resumes (not just one); the semantic ordering
(queue before YouTube upgrade; reconcile log before sweep) is preserved; and no loss or
corruption occurs.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:91-97`, `.ai-context/reconstruction/deployment-architecture/04-startup-and-shutdown-sequence.md:75-77`

### AC-603 — `/api/health` is a database probe; `503` only for an unreachable PostgreSQL

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `API-01-02`, `OPS-03`, `FAIL-401`, `FAIL-402`
**GIVEN** a running server
**WHEN** `GET /api/health` is called
**THEN** it answers `200` with `{status:"ok", version}`; it answers `503` with
`{status:"database_unavailable"}` **only** when the database runtime's `healthcheck()`
returns exactly `False` (a configured but unreachable PostgreSQL); on SQLite the answer
stays `200`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:211-218`, `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:41-49`, `.ai-context/reconstruction/operational-requirements/02-health-and-readiness.md:35-39`

### AC-604 — `/api/version` is public and returns a bare version string

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `API-01-01`
**GIVEN** an unauthenticated client
**WHEN** it calls `GET /api/version`
**THEN** it answers `200` with the bare product version string (no wrapper object), and
the route is public.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:195-206`

### AC-605 — The container health probe is bounded and can be disabled

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-24`
**GIVEN** the Docker healthcheck
**WHEN** it probes the server
**THEN** it uses the recorded bound (interval 30 s, timeout 5 s, retries 20, start
period 3) and reads the chosen port (from `/tmp/downtify.port` when applicable);
setting `DOWNTIFY_HEALTHCHECK=0`/`false`/`no`/`off` disables the probe.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/02-health-and-readiness.md:51-62`

### AC-606 — A backend/marker mismatch warns and keeps running

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `DEV-05`, `FAIL-407`
**GIVEN** a completed PostgreSQL migration (marker `MIGRATED_TO_POSTGRES` present)
**WHEN** the server starts on SQLite (no connection set)
**THEN** it warns that the SQLite files are stale but **keeps running**; a mirrored
`MIGRATED_TO_SQLITE` marker is also honoured; a healthy startup is never hard-failed in
a way that loses availability.

**Source:** Evidence: `.ai-context/reconstruction/known-deviations.md:54-64`, `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:74-79`

### AC-607 — Migration is transactional, verified, and refuses to run twice

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `FAIL-404`, `FAIL-405`, `FAIL-406`
**GIVEN** a file→server migration
**WHEN** it runs
**THEN** all tables are copied in **one transaction**; verification compares row counts
and a checksum per table and exits `1` on mismatch; running it twice (marker exists or
target has rows) is **refused**, and `--force` empties the target first.

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:62-73`

### AC-608 — A misconfigured PostgreSQL names the variable, not its value

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `FAIL-408`, `SEC-11`
**GIVEN** a PostgreSQL connection with a missing/partial configuration
**WHEN** the server reports the problem
**THEN** it names the offending **variable** and never echoes its value (no secret in
logs or error text).

**Source:** Evidence: `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:80-90`

### AC-609 — A backup is atomic, retained, and never overwrites a good one

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-26`, `WF-08`
**GIVEN** a scheduled or on-demand backup
**WHEN** it runs
**THEN** it produces a `.partial` file, flushes+fsyncs, reads back and compares with the
source, then renames; on any failure the partial is deleted; the document is
`format="downtify-backup"`, `version=1`; retention keeps the `KEEP=2` newest; intervals
are `(0, 24, 72, 168)` hours (`0` = off); uploaded backups over `MAX_UPLOAD_BYTES =
200 MiB` are refused; a good backup is never overwritten with a partial.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/04-backups-and-maintenance.md:73-103`

### AC-610 — Restore recovers data from an artifact

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-27`, `WF-08`
**GIVEN** a backup artifact
**WHEN** it is restored (by name or upload)
**THEN** the data is recovered and the restore is guarded against collisions (a
`restore_collision` is reported rather than blindly overwritten).

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/04-backups-and-maintenance.md:106`, `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:181-194`

### AC-611 — Irreversible operations are gated fail-closed with stable codes

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-28`, `DEV-05`
**GIVEN** a destructive operation (delete, restore, move)
**WHEN** a precondition is not met
**THEN** it is refused fail-closed with a stable **private** code (e.g.
`root_unavailable`, `nas_marker_missing`/`nas_marker_changed`, `unsafe_symlink`,
`file_changed`, `restore_collision`, `trash_file_changed`, `atomic_move_unsupported`);
no data is destroyed when the guard cannot prove safety.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/04-backups-and-maintenance.md:116-147`, `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md:181-194`

### AC-612 — Heavy library jobs take turns under a memory budget

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-05`, `RG-VER-10`
**GIVEN** several heavy jobs (scan/upgrade/convert)
**WHEN** they contend
**THEN** they run one at a time behind one queue under a memory budget
(`min(cgroup,machine) * 85 / 100` else half RAM), with levels normal → careful (70%) →
hold (85%) → critical (95%) that escalate only after `SUSTAIN_SECONDS = 10`; the guard
is **fail-open for downloads** (it never fails them).

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/04-backups-and-maintenance.md:39`

### AC-613 — The update check runs hourly and never blocks a page

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-04`, `FAIL-218`
**GIVEN** the GitHub Releases update check
**WHEN** it runs
**THEN** it runs once immediately then every `CHECK_INTERVAL_SECONDS = 3600` s with
`REQUEST_TIMEOUT = 10` s in a worker thread, returning a status object
`{current_version, latest_version, update_available, release_url, last_checked}` or
`None`; a failure is cached and never blocks a request.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/05-update-and-self-repair.md:37-56`

### AC-614 — yt-dlp self-updates and restarts only when quiet

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-13`, `OPS-29`, `OPS-30`
**GIVEN** a yt-dlp self-update available from PyPI
**WHEN** the update loop decides to install
**THEN** it installs only when Downtify is "quiet" (nothing queued/downloading and no
long jobs, or the drain wait `DRAIN_SECONDS = 300` elapsed); a candidate wheel larger
than `MAX_WHEEL_BYTES = 40 MiB` is rejected; a restart gate re-queues interrupted work
after repair, and a repair that cannot restart quietly waits rather than dropping the
queue.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/05-update-and-self-repair.md:57-98`

### AC-615 — mDNS announces the service, with a fixed TXT record, and skips virtual bridges

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-18`, `OPS-32`, `OPS-33`, `FAIL-224`
**GIVEN** LAN discovery enabled
**WHEN** the announcer starts
**THEN** it registers `<instance>._downtify._tcp.local.` with host
`downtify-<id8>.local.` and a TXT record `id`, `name`, `version`, `api`, `port`,
`scheme`, `path`; it skips virtual bridges (docker/`br-`/`veth`/…); behind a Docker
bridge where discovery is absent it degrades without failing the server; a rename
re-announces.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/06-discovery-and-shutdown.md:36-63`, `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md:157`

### AC-616 — Shutdown is reverse-ordered, bounded, idempotent; port precedence is fixed

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-17`, `OPS-31`, `DEP-18`, `OPS-14`, `DEV-07`, `DEV-12`, `FAIL-412`, `FAIL-414`
**GIVEN** the server shutting down
**WHEN** the lifespan exits
**THEN** shutdown is reverse-ordered (clear maintenance coordinator/gate → stop mDNS →
shut down spawned resources incl. WebSockets → close the database runtime), is bounded
(~1.0 s) and idempotent, and releases the process; WebSockets close with `1012` on
shutdown but `4401` on sign-out. Separately, the listen port resolves
`--port` → `DOWNTIFY_PORT`/`PORT` → stored setting (`server.json`) → `8000`; a Settings
port change answers `409` when env/CLI locks it; and an in-process restart uses
`os.execv` so orchestrators see one process (PID unchanged).

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/06-discovery-and-shutdown.md:70-113`, `.ai-context/reconstruction/operational-requirements/02-health-and-readiness.md:83-94`, `.ai-context/reconstruction/known-deviations.md:78-85,123-127`, `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:100-107`

### AC-617 — Background loops are independent; counters are never lost

**Provenance:** derived-from-observation · **Band:** 06
**Verifies:** `OPS-01`, `RG-VER-10`
**GIVEN** the set of in-process loops (monitor sweep 60 s, reconcile 3600 s, discovery
+ usage 3600 s, cookie keep-alive 15 min, disk guard 30 s, traffic flush 30 s, trash
watcher 2 s, companion 60 s, heavy-job tick 3 s, backup loop 600 s)
**WHEN** any one loop raises
**THEN** it is isolated (the server and other loops keep running) and is cancelled on
shutdown; served-byte counters are buffered and flushed so a normal shutdown never
loses them.

**Source:** Evidence: `.ai-context/reconstruction/operational-requirements/01-background-loops-and-cadences.md:29-139`, `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:184-188`

## Compatibility & deviations

- **`503` on `/api/health` is narrow** — only an unreachable PostgreSQL; a rebuild that
  returns `503` for a missing warm listing or an SQLite hiccup diverges (`AC-603`).
  Evidence: `.ai-context/reconstruction/operational-requirements/02-health-and-readiness.md:39`.
- **An in-process restart keeps the same PID** (`AC-616`), which surprises an
  orchestrator expecting a fresh PID (`DEV-12`). Evidence:
  `.ai-context/reconstruction/known-deviations.md:123-127`.
- **The port cannot always be changed in the UI** (`DEV-07`); env/CLI wins and the page
  must say which source set it.
- **Warn, do not fail, on a backend/marker mismatch** (`AC-606`) — availability beats
  purity here. Evidence: `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:127`.

## Open questions

- `Q-11` (`migration`) — Migration fidelity (`migrate_sqlite.py` orphan skipping /
  checksums) was documented, not executed. Evidence:
  `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md:139`.
- `Q-12` (`gate`) — The exact set of "long jobs" the quiet-restart gate enumerates was
  read only at the call site. Evidence:
  `.ai-context/reconstruction/operational-requirements/05-update-and-self-repair.md:113`.
- `Q-13` (`discovery`) — Whether a re-announce also fires on a port change (vs only a
  rename) is `unknown`. Evidence:
  `.ai-context/reconstruction/operational-requirements/06-discovery-and-shutdown.md:123`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/deployment-architecture/04-startup-and-shutdown-sequence.md` | 54-57, 69-77, 110-112 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 195-230 |
| `.ai-context/reconstruction/failure-behavior/05-startup-and-database-failures.md` | 41-107, 127-139 |
| `.ai-context/reconstruction/operational-requirements/01-background-loops-and-cadences.md` | 29-139 |
| `.ai-context/reconstruction/operational-requirements/02-health-and-readiness.md` | 26-94 |
| `.ai-context/reconstruction/operational-requirements/04-backups-and-maintenance.md` | 28-147 |
| `.ai-context/reconstruction/operational-requirements/05-update-and-self-repair.md` | 28-113 |
| `.ai-context/reconstruction/operational-requirements/06-discovery-and-shutdown.md` | 26-123 |
| `.ai-context/reconstruction/failure-behavior/02-library-and-download-failures.md` | 181-194 |
| `.ai-context/reconstruction/failure-behavior/03-monitor-and-integration-failures.md` | 157 |
| `.ai-context/reconstruction/known-deviations.md` | 54-64, 78-85, 123-127 |
| `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md` | 184-188 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
