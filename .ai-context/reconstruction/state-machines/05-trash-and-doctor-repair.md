# Trash and Doctor/repair — states and transitions

> **Purpose.** This document specifies the stateful machines of the two destructive
> tools: the **music trash** (an item proposed, moved, held, restored or purged, with
> a fail-closed guard) and its **worker mode**, the **Doctor** audio-verification
> status, the **duplicate-merge receipt** states (which reuse the library-upgrade
> audio-replacement receipts), the **maintenance/repair run** and its task states,
> and the **fail-closed destructive guard** that ties them together. A rebuild team
> needs these vocabularies to reproduce operator tooling and the promise that the
> only irreversible path (music deletion) never deletes on doubt. Cross-link
> `data-contracts/02-monitor-and-doctor-stores.md` (`DATA-02`),
> `failure-behavior.md` (`FAIL-001`) and `known-deviations.md` (`DEV-*`).

## Scope

- **In scope:** the music-trash item lifecycle (`STATE-20`); the trash worker mode
  (`STATE-21`); the Doctor audio-verification status (`STATE-22`); the
  duplicate-merge receipt done-states (`STATE-23`); the maintenance/repair run and
  its task states (`STATE-24`); the fail-closed destructive guard (`STATE-25`).
- **Out of scope:** the tag/library writes the repairs perform; the endpoints'
  shapes; the audio-replacement receipt itself (see `STATE-13` in 03, reused here);
  the watch that feeds a discovery rotation into the trash (see 04).
- **Compatibility target:** the observed system; every statement carries
  `Evidence: <path>:<line>` or is labelled `unknown`. Half 1 is the technology-free
  model; Half 2 is the technology record.

---

## Half 1 — Technology-free model

### `STATE-20` — music-trash item

- **State set:** `preview`, `pending`, `moving`, `trashed`, `restore_pending`,
  `restoring`, `restored`, `purging`, `purged`, `error`. Evidence:
  `downtify/library/trash.py:47-61,613-647,692-716,933-937,1025-1037` (observed).
- **Work-claimable set (a worker picks these up):** `pending`, `moving`,
  `restore_pending`, `restoring`, `purging`, plus a `trashed` row whose
  `expires` has passed. Evidence: `downtify/library/trash.py:46-51` (observed).
- **Blocking set (an item in these states blocks a duplicate identity):**
  `pending`, `moving`, `trashed`, `restore_pending`, `restoring`, `purging`,
  `purged`, `error`. Evidence: `downtify/library/trash.py:52-61` (observed).
- **Initial state:** `preview` (a proposal, not yet confirmed). Evidence:
  `downtify/library/trash.py:570-590` (observed).
- **Terminal states:** `restored` (the file is back), `purged` (the file is gone).
  Evidence: `downtify/library/trash.py:1034-1037` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `preview` | an admin proposes songs to trash | a valid user; 1–200 songs; each has identity keys | a batch with a `preview` row per song (fingerprints captured) |
| `preview` | `pending` | the admin confirms the batch | every row still `preview`; none older than `PREVIEW_SECONDS`; no other pending op on the same file; every fingerprint still matches the original | the batch becomes `pending`; identity blocks added; the journal revision bumps |
| `pending` | `moving` | a worker claims the item | the row is still pending (atomic claim) | `state=moving` |
| `moving` | `trashed` | the move completes | the whole operation validated before the first move; permissions/ignore-file checks pass | `state=trashed`, `moved` set, `expires = moved + RETENTION_SECONDS` |
| `trashed` | `purging` | the retention window has passed and a worker claims it | `expires` is set and now ≥ `expires` | `state=purging` |
| `trashed` | `restore_pending` | a restore is requested | not `preview`/`moving`/`restoring`/`purging`/`purged`; not past retention | `state=restore_pending`, `action=restore` |
| `restore_pending` | `restoring` | a worker claims the item | the row is still restore-pending | `state=restoring` |
| `restoring` | `restored` | the restore completes | every fingerprint validated first | `state=restored`, block cleared |
| `purging` | `purged` | the purge completes | every fingerprint validated first | `state=purged` |
| any (claimed) | `error` | a move/restore/purge raises | an `OSError` or a `TrashError` | `state=error` with the failure code |

  Evidence: `downtify/library/trash.py:46-61,513-595,613-659,692-716,905-938,
  927-1038` (observed).
- **Guards (observed, fail-closed):** the whole operation is validated before the
  first move or unlink — target/source existence, collisions, and the fingerprint of
  every file (original where a move is expected, target where a restore/purge is);
  any mismatch raises a typed `TrashError` and the state goes to `error` rather than
  deleting. A restore of a never-moved file only shows it again. Evidence:
  `downtify/library/trash.py:971-1038`.
- **Retention & preview (observed):** a trashed item is kept `RETENTION_DAYS = 30`
  (`RETENTION_SECONDS`); a proposal must be confirmed within `PREVIEW_SECONDS = 600`.
  Evidence: `downtify/library/trash.py:37-40,613-629,1025-1033`.
- **Persistence:** durable — `library_trash` (per-item state) plus
  `library_trash_meta` (a `revision`, and the blocking identities in
  `library_trash_blocks`). Evidence: `downtify/library/trash.py:60-75,644-657`
  (observed).

### `STATE-21` — trash worker mode

- **State set:** `embedded`, `external`. Evidence:
  `downtify/library/trash.py:41` (observed).
- **Initial state:** one of the two, set by configuration (default embedded — the
  worker runs beside the app).
- **Allowed transitions:** a configuration change between `embedded` and `external`;
  the mode does not change the item transitions, only which process claims them.
- **Guards / notes (observed):** a single-process lifetime lock (`worker_lock`) keeps
  a second worker from racing the first, and the hidden-path cache re-reads the
  journal's revision after `HIDDEN_RECHECK_SECONDS = 2.0` because a separate worker
  process may change it. Evidence: `downtify/library/trash.py:42-44,130-158`.
- **Persistence:** configuration, not a record flow.

### `STATE-22` — Doctor audio-verification status

- **State set:** `verified`, `different`, `unmatched`, `unreadable`, `recent`,
  `missing`. Evidence: `downtify/doctor/core.py:156-161` (observed).
- **Initial state:** `unmatched` (the base result for a leftover before any match).
  Evidence: `downtify/doctor/core.py:324-330` (observed).
- **Terminal state:** the status is *derived per pass* — recomputed each check, not
  stored as a durable status.
- **Allowed transitions (derived):**

| From | To | Trigger | Guard |
| --- | --- | --- | --- |
| (base) | `missing` | the file is gone since the listing | `locate` fails or `stat` fails |
| (base) | `recent` | the file changed within `RECENT_SECONDS` | `now - mtime < RECENT_SECONDS` |
| (base) | `unmatched` | no library file looks like it | no candidates |
| (base) | `unreadable` | ffmpeg couldn't read the file | digest is `None` |
| (base) | `different` | candidates exist, none bit-identical | — |
| `different` | `verified` | a library file holds bit-identical audio | the audio md5 matches |

  Evidence: `downtify/doctor/core.py:300-369` (observed).
- **Guard (observed):** `verified` is the **only** status a cleanup acts on;
  everything else is kept. Evidence: `downtify/doctor/core.py:303-312` (documented).
- **Cross-referenced derived vocabularies (observed):** the integration check reports
  `ok`/`warn`/`fail` (`downtify/integrations/check.py:41-43`), and the storage
  forecast reports `ok`/`not_growing`/`backlog_too_big`/`no_disk`
  (`downtify/library/storage_forecast.py:63-70`). These are cross-linked here, not
  owned by this folder.
- **Persistence:** none — computed per pass.

### `STATE-23` — duplicate-merge receipt state

- **State set:** the audio-replacement receipt states of `STATE-13` (`prepared`,
  `linked`, `retained`, `removed`; `complete` read as linked-like). Evidence:
  `downtify/doctor/duplicate_merge.py:40-50`;
  `downtify/upgrade/deemix_store.py:15` (observed).
- **Done-states (a receipt done with, may be replaced):** `_DONE_STATES = (removed,
  complete, retained)`. Evidence: `downtify/doctor/duplicate_merge.py:48-50`
  (observed).
- **Run id (observed):** a merge writes its receipts under `MERGE_RUN = 0` (a library
  upgrade run is 1 or more). Evidence: `downtify/doctor/duplicate_merge.py:46-47`.
- **Allowed transitions:** the same as `STATE-13` (`prepared` → `linked` →
  `retained`/`removed`), plus the "keep both" path:
  - a group of look-alikes an admin declared different songs is recorded as pairs
    (`kept_apart`); the group stays out of the Doctor's list while every pair is
    recorded, and a later third copy brings the group back. Evidence:
    `downtify/doctor/duplicate_merge.py:79-109` (documented).
- **Guard (observed):** a merge refuses (a typed `MergeError` with a code, "refused
  before anything changed") if the receipt path belongs to a still-in-progress
  operation. Evidence: `downtify/doctor/duplicate_merge.py:52-59` (observed).
- **Persistence:** durable — the receipts in `library_audio_replacements` and the
  kept-apart pairs in `kept_apart` (the `doctor_dupes` store). Evidence:
  `downtify/doctor/duplicate_merge.py:44,87-100` (observed).

### `STATE-24` — maintenance/repair run (and its task)

- **Run state set:** `waiting`, `running`, `done`, `failed`, `stopped`, `skipped`,
  `interrupted`. Evidence:
  `downtify/maintenance/coordinator.py:274-283,369,381-395,412-431,473,1014-1029`
  (observed).
- **Task state set (the reading of a heavy job):** `running`, `done`, `stopped`,
  `failed`. Evidence: `downtify/integrations/notifications.py:372-386,409-414`
  (observed).
- **Initial state:** `waiting`. Evidence: `downtify/maintenance/coordinator.py:365-375`
  (observed).
- **Terminal states:** `done`, `failed`, `stopped`, `skipped`, `interrupted`.
  Evidence: `downtify/maintenance/coordinator.py:381-395,473` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `waiting` | a run is requested (or scheduled) | kind known; not a duplicate of a `unique` kind already waiting/running | a run on the line with `seq` |
| `waiting` | `running` | a free slot is found | not paused; a free slot exists | `started_at` set; a task record |
| `running` | `done` | the kind finishes | — | `finished_at` set; pushed to history |
| `running` | `failed` | the kind raises | — | `error` set; dependents skipped |
| `running` | `stopped` | a dependent's kind failed/stopped | — | dependents skipped |
| `waiting` | `skipped` | a prerequisite run failed or stopped | — | `_finish(..., 'skipped', ...)` |
| `running`/`waiting` | `interrupted` | a restart, or the run cannot start again | a run of a kind this Downtify no longer knows; one interrupted row per kind/slot | moved to the interrupted list; announced if it came from the saved file |

  Evidence: `downtify/maintenance/coordinator.py:269-284,363-379,381-431,473,
  1014-1029,1141-1167` (observed).
- **Restart rule (observed):** on load, a `running` run becomes `waiting` again
  (flagged `resumed`) and re-queues to the front; a run of an unknown kind becomes
  `interrupted`. A run that was running before the restart holds the line for
  `RESUME_GRACE_SECONDS = 30.0`. Evidence:
  `downtify/maintenance/coordinator.py:61,269-284,402-410` (observed).
- **Persistence:** durable — a line JSON file (`running`/`waiting`/`interrupted`/
  `history`/`paused`), history capped at `HISTORY_MAX = 30`; plus the task records
  the sources provide. Evidence:
  `downtify/maintenance/coordinator.py:41,343-357` (observed).

### `STATE-25` — fail-closed destructive guard

- **Statement (rule, not an enum):** no destructive action happens on doubt. This is
  the cross-cutting guard for the only irreversible path (music deletion). A rebuild
  **MUST** preserve it. Classification: **observed**, corroborated by `FAIL-001`.
- **Where it applies (observed):**
  - **Trash**: the whole move/restore/purge is validated before the first move or
    unlink; any mismatch raises a typed `TrashError` and the item goes to `error`
    rather than deleting. Evidence: `downtify/library/trash.py:971-1038`.
  - **Duplicate merge**: refuses with a `MergeError` code *before anything changed*.
    Evidence: `downtify/doctor/duplicate_merge.py:52-59`.
  - **Audio replacement / merge publication**: `assert_relinked` raises if any
    authoritative table still references an old path (cleanup blocked). Evidence:
    `downtify/upgrade/deemix_store.py:206-222`.
  - **Doctor cleanup**: only `verified` (bit-identical) leftovers are acted on.
    Evidence: `downtify/doctor/core.py:303-312`.
- **Persistence:** none (the guard is a control rule).

---

## Half 2 — Technology record

| Concern | Technology | Evidence |
| --- | --- | --- |
| Trash store | `library_trash`, `library_trash_meta`, `library_trash_blocks` | `downtify/library/trash.py:60-75` |
| Trash worker lock | `worker_lock` (fcntl/msvcrt single-process lock) | `downtify/library/trash.py:130-158` |
| Trash constants | `TRASH_DIR`, `RETENTION_DAYS`, `PREVIEW_SECONDS`, `WORKER_MODES`, `HIDDEN_RECHECK_SECONDS` | `downtify/library/trash.py:37-44` |
| Doctor status | computed `STATUS_*` in `check_leftovers` | `downtify/doctor/core.py:156-161,300-369` |
| Doctor checks/repairs | `CHECKS`, `REPAIR_IMPACT`, `stale_after` | `downtify/doctor/core.py:85-153` |
| Duplicate merge | `AudioReplacementStore` receipts + `kept_apart` (`doctor_dupes`) | `downtify/doctor/duplicate_merge.py:40-59,87-100` |
| Maintenance line | coordinator line JSON + `Task`/`TaskList` records | `downtify/maintenance/coordinator.py:343-357`; `downtify/integrations/notifications.py:372-406` |
| Maintenance kinds | `JobSpec` registry (`jobs.py`) | `downtify/maintenance/jobs.py:28-76` |

Cross-links: this machine's store record is
`data-contracts/02-monitor-and-doctor-stores.md` (`DATA-02`); the audio-replacement
receipt states are `STATE-13` in 03; the failure-isolation rule is `STATE-02` and
`FAIL-001`; the derived integration/forecast vocabularies are cross-referenced in
`api-contracts.md` and `operational-requirements.md`.

## Compatibility & deviations

- **The trash is durable and fail-closed.** A rebuild **MUST** keep every item
  transition durable, **MUST** confirm previews within the preview window, and
  **MUST** validate every fingerprint before a move/unlink. Evidence:
  `downtify/library/trash.py:613-659,971-1038`.
- **Two worker modes, one state model.** A rebuild **MAY** run the worker embedded or
  external, but **MUST** keep the single-process lock and re-read the journal
  revision so a second process never races. Evidence:
  `downtify/library/trash.py:41-44,130-158`.
- **The Doctor status is derived, the merge receipt is durable.** A rebuild **MUST**
  recompute the Doctor status per pass and **MUST** keep the merge receipts durable.
  Evidence: `downtify/doctor/core.py:300-369`;
  `downtify/doctor/duplicate_merge.py:40-50`.
- **Reused vocabulary.** The duplicate-merge receipt states are the audio-replacement
  receipt states; a rebuild **SHOULD** keep them shared rather than inventing a second
  set. Evidence: `downtify/doctor/duplicate_merge.py:40-50`;
  `downtify/upgrade/deemix_store.py:15`.

## Open questions

- `Q-1` — **The exact `library_trash` column set** (action, requested_by, moved,
  expires, blocked, error, manifest) and the `library_trash_meta` keys are partly
  visible: `unknown, see downtify/library/trash.py` and `data-contracts/02`.
  Partially `unknown`.
- `Q-2` — **The external-worker cross-process claim semantics.** The work query and
  the lock are read; whether an external worker shares every transition rule exactly
  is `unknown, see downtify/library/trash_worker.py`. Partially `unknown`.
- `Q-3` — **The full maintenance kinds registry and each kind's slot/hand-fix
  behaviour** is summarised from the coordinator; the complete `JobSpec` set is
  `unknown, see downtify/maintenance/jobs.py` and the route modules. Partially
  `unknown`.
- `Q-4` — **The `doctor_dupes` store's full schema** (besides `kept_apart`) is
  `unknown, see downtify/doctor/duplicate_merge.py` and `data-contracts/02`.
  `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/library/trash.py` | 37-75, 130-158, 513-595, 613-716, 905-1038 |
| `downtify/doctor/core.py` | 85-161, 300-369 |
| `downtify/doctor/duplicate_merge.py` | 40-59, 79-109 |
| `downtify/maintenance/coordinator.py` | 41, 269-284, 343-431, 473, 1014-1029, 1141-1167 |
| `downtify/maintenance/jobs.py` | 28-76 |
| `downtify/integrations/notifications.py` | 372-414 |
| `downtify/integrations/check.py` | 41-43 |
| `downtify/library/storage_forecast.py` | 63-70 |
| `downtify/upgrade/deemix_store.py` | 15, 206-222 |

Cross-links: `data-contracts/02-monitor-and-doctor-stores.md` (`DATA-02`),
`failure-behavior.md` (`FAIL-001`), `known-deviations.md` (`DEV-*`),
`api-contracts.md` (trash/Doctor/maintenance endpoints).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
