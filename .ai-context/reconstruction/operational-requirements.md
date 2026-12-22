# Operational Requirements

> What the running service must do while it is up: the work it schedules for
> itself, how it reports health, what it logs, how it stays recoverable, how it
> repairs and updates itself, and how it announces and stops. This file is the
> **index** for the split operational-requirements set; each concern now has its
> own sub-document under `operational-requirements/`. Capability layer: the
> recurrent maintenance and observability the server performs on its own.
> Technology record: the concrete loop cadences, log mechanics, backup format,
> update path and shutdown order. Parent: `index.md`. Cross-links:
> `deployment-architecture.md` (startup sequence, volumes, networking),
> `failure-behavior.md` (per-capability failure, fail-closed rules),
> `integration-contracts.md` (INT-16/17/18),
> `security-requirements.md` (secrets). Evidence: the sub-documents listed below;
> the pre-expansion single file `operational-requirements.md` (`OPS-01`…`OPS-19`).

## Sub-documents

| File | Covers | OPS-* ids |
| --- | --- | --- |
| `operational-requirements/01-background-loops-and-cadences.md` | Every in-process loop, its cadence, first-run delay, and failure isolation | `OPS-01`, `OPS-06`, `OPS-07`, `OPS-08`, `OPS-09`, `OPS-10`, `OPS-11`, `OPS-12`, `OPS-20`, `OPS-21`, `OPS-22`, `OPS-23` |
| `operational-requirements/02-health-and-readiness.md` | `/api/health` semantics, the container probe and its disable switch, the readiness gate, listen-port resolution | `OPS-02`, `OPS-03`, `OPS-14`, `OPS-24` |
| `operational-requirements/03-logging-and-observability.md` | Log levels, sinks and rotation budget, the redactor, startup timings, what is deliberately not logged | `OPS-15`, `OPS-16`, `OPS-19`, `OPS-25` |
| `operational-requirements/04-backups-and-maintenance.md` | Backup schedule/product/retention, the restore path, the heavy-job line under a memory budget, destructive-operation gating | `OPS-05`, `OPS-26`, `OPS-27`, `OPS-28` |
| `operational-requirements/05-update-and-self-repair.md` | The hourly Downtify update check, the yt-dlp self-update loop, the quiet-restart gate and post-repair re-queue | `OPS-04`, `OPS-13`, `OPS-29`, `OPS-30` |
| `operational-requirements/06-discovery-and-shutdown.md` | The mDNS/DNS-SD announcement, its record and interface selection, and the ordered, bounded shutdown | `OPS-17`, `OPS-18`, `OPS-31`, `OPS-32`, `OPS-33` |

`OPS-01`…`OPS-19` are preserved from the pre-expansion single file (allocated
semantics unchanged, some now hosted in a different sub-document). `OPS-20`…
`OPS-33` are added by this expansion. No ID was renumbered. (observed) Evidence:
the Stable ID tables in each sub-document.

## Cadence summary

One row per recurrent loop, consolidated from sub-documents 01 and 05. Cadences
are code constants unless a setting is named. (observed) Evidence: each
sub-document's Stable ID table and Body.

| Loop / concern | Cadence | First run | OPS id |
| --- | --- | --- | --- |
| Playlist monitor sweep | `MONITOR_LOOP_INTERVAL = 60` s | immediate | `OPS-08` |
| Downloaded-track reconcile sweep | `RECONCILE_LOOP_INTERVAL = 3600` s | immediate | `OPS-09` |
| ListenBrainz discovery cleanup | `RUN_SECONDS = 3600` s | `FIRST_RUN_SECONDS = 600` s | `OPS-10` |
| Library-size snapshot | `USAGE_SNAPSHOT_INTERVAL = 3600` s | `USAGE_SNAPSHOT_FIRST_DELAY = 300` s | `OPS-10` |
| YouTube cookie keep-alive | `DEFAULT_INTERVAL_MINUTES = 15` (env-overridable) | `_STARTUP_DELAY_SECONDS = 30` s | `OPS-11` |
| Backup schedule | `SCHEDULE_CHECK_SECONDS = 600` s | 120 s | `OPS-12` |
| Notifications dispatcher | poll `POLL_SECONDS = 3.0` s | off until enabled | `OPS-12` |
| Navidrome ratings mirror | 3600 s | 600 s | `OPS-12` |
| YouTube upgrade | nightly `NIGHTLY_HOUR = 3` (batch `NIGHTLY_BATCH = 200`) | at the hour | `OPS-12` |
| Artist-art sharpen | `RUN_EVERY = 24` h | `FIRST_RUN_DELAY = 600` s | `OPS-12` |
| Disk guard | `CHECK_SECONDS = 30` s | immediate | `OPS-06` |
| Traffic flush | `FLUSH_INTERVAL_SECONDS = 30` s | immediate | `OPS-07` |
| Music-trash watcher | wakes every `_WATCH_SECONDS = 2.0` s (or at once while busy) | immediate | `OPS-20` |
| Spotify playlist cache warm | `idle_seconds = 300` s | immediate | `OPS-21` |
| Spotify companion tick | `TICK_SECONDS = 60` s | immediate | `OPS-22` |
| Heavy-job supervisor tick | `LOOP_SECONDS = 3` s | immediate | `OPS-23` |
| Downtify update check | `CHECK_INTERVAL_SECONDS = 3600` s | immediate | `OPS-04` |
| yt-dlp update loop | tick `TICK_SECONDS = 60` s; check daily `CHECK_SECONDS = 24 * 3600` s, urgent `URGENT_GAP_SECONDS = 2 * 3600` s | `STARTUP_DELAY_SECONDS = 120` s | `OPS-13`, `OPS-29` |

## Compatibility & deviations

- The split preserves every `OPS-*` id from the pre-expansion file and adds new
  sub-ids without renumbering, so an earlier reference to `OPS-01`…`OPS-19` still
  resolves. (observed) Evidence: the Stable ID tables in each sub-document.
- The backup *schedule loop's* cadence is catalogued under `OPS-12`
  (`01-background-loops-and-cadences.md`) while the backup *product, retention and
  restore* are `OPS-26`/`OPS-27` (`04-backups-and-maintenance.md`); the heavy-job
  supervisor loop (`OPS-23`) is separate from the heavy-job line itself
  (`OPS-05`). (observed) Evidence: `01-background-loops-and-cadences.md`,
  `04-backups-and-maintenance.md`.
- Cross-document references use relative paths (`../failure-behavior.md`,
  `../integration-contracts.md`) and sibling names within
  `operational-requirements/`. (observed) Evidence: the Cross-links lines in each
  sub-document.

## Open questions

- **Q-OPS-32:** Whether the loop failure policy is uniform (no automatic restart
  of a finished task was found) is recorded as unknown in
  `01-background-loops-and-cadences.md` (`Q-OPS-20`). Marked **unknown**.
- **Q-OPS-33:** The diagnose/export path may read back the already-redacted log
  file; whether the diagnostics bundle embeds the raw file was only partially
  traced (`03-logging-and-observability.md`, `Q-OPS-25`). Partially **unknown**.
- Per-file unknowns (`Q-OPS-*` in each sub-document) remain authoritative there;
  this index does not restate them all.

## Evidence index

- `operational-requirements/01-background-loops-and-cadences.md` — loop catalogue.
- `operational-requirements/02-health-and-readiness.md` — health, readiness, port.
- `operational-requirements/03-logging-and-observability.md` — logging, redaction.
- `operational-requirements/04-backups-and-maintenance.md` — backups, coordinator.
- `operational-requirements/05-update-and-self-repair.md` — update, self-repair.
- `operational-requirements/06-discovery-and-shutdown.md` — discovery, shutdown.
- `downtify/web/app.py:642-881` — lifespan; every spawn/shutdown site referenced by
  the sub-documents.
- `downtify/services/state.py:419-557` — task tracking, shutdown routine.
- `downtify/core/log.py`, `downtify/core/telemetry.py` — logging and redaction.
- `downtify/core/backup.py`, `downtify/maintenance/` — backup and coordinator.
- `downtify/core/update_check.py`, `downtify/sources/ytdlp/update.py` — update paths.
- `downtify/core/mdns.py`, `downtify/core/server_port.py` — discovery, port.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
