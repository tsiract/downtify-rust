# Backups and Maintenance

> What the running service does to keep an install recoverable and to serialise
> its expensive jobs. Capability layer: self-contained backups (with music left
> out on purpose), a single heavy-job line under a memory budget, and
> fail-closed rules for destructive operations. Technology record: the backup
> file format and write protocol, the maintenance coordinator and its memory
> levels, and the trash gating. Parent: `../operational-requirements.md`.
> Cross-links: `../deployment-architecture.md` (volumes, `/data` is the stateful
> root), `../failure-behavior.md` (fail-closed section),
> `../security-requirements.md` SEC-16. Evidence: `downtify/core/backup.py`,
> `downtify/web/routes/backups.py`, `downtify/maintenance/coordinator.py`,
> `downtify/maintenance/memory.py`, `downtify/web/app.py:781-805`.

## Scope

In scope: the backup schedule and retention, the backup document shape, the
restore path, the heavy-job coordinator and its memory budget, and the gating of
destructive operations. Out of scope: the loop catalogue
(`01-background-loops-and-cadences.md`, where the backup/notifications/ratings
loops are listed) and the update/self-repair path
(`05-update-and-self-repair.md`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `OPS-05` | Heavy library jobs take turns under a memory budget | below |
| `OPS-26` | Backups: schedule, product and retention | below |
| `OPS-27` | Backups: restore path | below |
| `OPS-28` | Destructive-operation gating (fail closed) | below |

`OPS-05` is preserved from the pre-expansion file; `OPS-26`…`28` are added. The
backup *schedule loop's* cadence is `OPS-12` in
`01-background-loops-and-cadences.md`.

## Body

### OPS-05 — Heavy library jobs take turns under a memory budget

A maintenance coordinator admits one heavy job at a time within a memory budget,
so concurrent heavy jobs cannot exhaust memory. A caller asks for a turn; the
coordinator starts it when a slot is free, otherwise keeps it in a persisted
line and answers `202` with its position; `tick` (every 3 s, see `OPS-23`) starts
the next waiting run when memory allows. Jobs that are hand-fixes jump to the
front of the line; a run whose start is "not ready" keeps its place while the
runs behind it proceed. The line (running, waiting, interrupted, history) is
saved to a file under the data dir and reloaded at startup, so a restart carries
it on. (observed) Evidence: `downtify/web/app.py:781-791`,
`downtify/maintenance/coordinator.py:157-353,603-751,1108-1178`,
`downtify/maintenance/gate.py:64-171`.

- **Slots:** `slots(level, used, budget)` is `0` while the level is `hold`,
  otherwise `1` — at most one heavy job runs at once. (observed) Evidence:
  `downtify/maintenance/memory.py:227-231`.
- **Memory budget:** `budget_bytes` returns an explicit `memory_budget_gb`
  setting when set, else `min(cgroup_limit, machine) * 85 / 100` when a cgroup
  limit exists, else half of machine RAM, else `None`. (observed) Evidence:
  `downtify/maintenance/memory.py:146-157`.
- **Levels:** a ratio of used/budget drives `normal → careful` at 70% (left below
  65%) and `hold` at 85% (left only below 60% and at least 30 s after it began),
  with `critical` at 95% entering hold at once; a level must persist
  `SUSTAIN_SECONDS = 10.0` s before it counts, so a one-reading spike does not
  raise it. (observed) Evidence: `downtify/maintenance/memory.py:27,160-224`.
- **Fail-open for downloads:** if the coordinator cannot start, the app logs an
  error and explicitly turns the "wait for maintenance" focus **off**
  (`turn_off('unavailable')`) so downloads are not blocked by a job that will
  never run. (observed) Evidence: `downtify/web/app.py:783-788`.

**Requirement.** A rebuild must bound concurrent heavy work and must not let a
broken coordinator block downloads.

### OPS-26 — Backups: schedule, product and retention

A backup is one gzip-compressed JSON file in the `backups` folder beside
`settings.json` (under `/data`). Its document is `format = "downtify-backup"`,
`version = 1`, and holds: the settings, every watch with its options, and one
record per library song (artist, title, album, where it came from, and the
Spotify track when known). **Music files are not in a backup**; when they are
lost, the song list lets a restored install re-queue what is missing.
(observed) Evidence: `downtify/core/backup.py:1-15,32-43,90-141,400-407`,
`downtify/web/routes/backups.py:50-54`.

- **File naming and retention:** `downtify-backup-YYYYMMDD-HHMMSS.json.gz`;
  `KEEP = 2` newest backups are kept (a new one bumps the oldest out). Schedule
  intervals are `INTERVALS = (0, 24, 72, 168)` hours (`0` = off). (observed)
  Evidence: `downtify/core/backup.py:34-43,197-204,300-320`.
- **Write protocol (never fewer than two good copies):** write under a
  `.partial` name, flush+fsync, read back and compare with the source, then
  `os.replace` into place and fsync the directory; only after a verified rename
  are older backups pruned. A failure at any point deletes the partial and
  leaves every existing backup as it was. (observed) Evidence:
  `downtify/core/backup.py:244-297`.
- **Schedule:** a loop wakes every `SCHEDULE_CHECK_SECONDS = 600` s (first delay
  120 s) and runs a backup when `due(last, interval_hours)` says so (no prior
  backup, or `interval_hours` elapsed). (observed) Evidence:
  `downtify/web/routes/backups.py:43-44,140-159`, `downtify/core/backup.py:323-339`.
- **Uploaded backups** are refused past `MAX_UPLOAD_BYTES = 200 MiB`
  (compressed). `parse` accepts gzip or plain JSON and refuses a document whose
  version is newer than the running build. (observed) Evidence:
  `downtify/core/backup.py:43,147-176`.

**Requirement.** A rebuild must never overwrite a good backup with a partial
one, and must keep at least two generations.

### OPS-27 — Backups: restore path

A restore reapplies settings (only keys present in the current default set, via
the normal settings route so the change is logged), adds the backup's watches
that this install does not already have (keyed by Spotify id + URL, recording
added/already-there counts), and identifies songs whose file is no longer on
disk so they can be re-queued. It does not delete anything present.
(observed) Evidence: `downtify/web/routes/backups.py:180-209`,
`downtify/core/backup.py:342-407`.

### OPS-28 — Destructive-operation gating (fail closed)

- **Trash misconfiguration stops the server** rather than silently reverting to
  permanent deletion: an unusable `DOWNTIFY_TRASH_CONFIG` raises during startup
  (`trash_from_env` error is logged with a fix hint and re-raised). (observed)
  Evidence: `downtify/web/app.py:439-458`, `../security-requirements.md` SEC-16.
- **Trash operations use stable, private failure codes** (`root_unavailable`,
  `nas_marker_missing`/`nas_marker_changed`, `unsafe_symlink`, `file_changed`,
  `restore_collision`, `trash_file_changed`, `atomic_move_unsupported`) that
  never expose private paths. (observed) Evidence:
  `../failure-behavior.md` (destructive-operation failures),
  `downtify/library/trash.py:60,80,170-331,383-396`.
- **Delete/restore collisions are reported, never overwritten.** (observed)
  Evidence: `downtify/library/trash.py:321`.
- The design intent: a destructive capability must **fail closed** — refuse and
  report, not guess — and the recovery path (trash) must exist before deletion is
  offered. (observed) Evidence: `downtify/web/app.py:439-458`.

## Compatibility & deviations

- A backup intentionally excludes the music files and every secret-bearing file
  (`notifications.json`, ListenBrainz tokens, the auth/Subsonic secrets): this
  keeps a backup credential-free. By the same rule `notifications.json` is kept
  outside `settings.json`. (observed) Evidence: `../integration-contracts.md`
  (cross-cutting rules), `downtify/core/backup.py:1-15`.
- The backup folder is `backups` relative to `settings.json` (i.e. under
  `/data`); `/downloads` is never backed up because the operator already manages
  that user data. (observed) Evidence: `downtify/web/routes/backups.py:50-54`,
  `../deployment-architecture.md` (volumes).

## Open questions

- **Q-OPS-26:** Whether a scheduled backup failure is retried sooner than the
  next check window was not explicitly traced; the schedule loop simply re-checks
  every 600 s. Marked **unknown**. Evidence: `downtify/web/routes/backups.py:140-159`.
- **Q-OPS-27:** The coordinator's saved-line file name/location (referenced as
  `FILE_NAME` under the data dir) and its retention were read at header level
  only. Marked **unknown**. Evidence: `downtify/web/routes/maintenance.py:112`.

## Evidence index

- `downtify/core/backup.py:1-407` — format, write protocol, retention, restore helpers.
- `downtify/web/routes/backups.py:43-209` — schedule loop, make, restore.
- `downtify/maintenance/coordinator.py:157-353,603-1178` — line, request, tick, persistence.
- `downtify/maintenance/gate.py:28-171` — route-to-line bridge, scheduled runs.
- `downtify/maintenance/memory.py:27,146-231` — budget, levels, slots.
- `downtify/web/app.py:439-458,781-805` — trash fail-closed; coordinator start; backup loop.
- `downtify/library/trash.py:60,80,170-396` — trash failure codes and collisions.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
