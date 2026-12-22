# Library upgrade and audio replacement — states and transitions

> **Purpose.** This document specifies the stateful machines of the library
> upgrade: the **run** (a scan-then-repair pass over the library), the **jobs**
> inside it (one track), the **YouTube-upgrade** status of a file, the
> **audio-replacement receipt** left when Deemix audio replaces an original, and
> the **hand-replaced** protection that keeps a manually replaced file from being
> overwritten. Every state is durable (in the library DB) and is resumed after a
> restart; a rebuild team needs these vocabularies to reproduce what the upgrade
> page and the operators' tooling read, and to reproduce the resume and fail-closed
> rules. Cross-link `api-contracts` (the upgrade and YouTube-upgrade endpoints) and
> `data-contracts/01-library-store.md` (`DATA-01`).

## Scope

- **In scope:** the upgrade **run** state set and transitions (`STATE-10`); the
  upgrade **job** state set (`STATE-11`); the **YouTube-upgrade** per-file status
  (and the run status beside it) (`STATE-12`); the **audio-replacement receipt**
  states (`STATE-13`); the **hand-replaced** source vocabulary and protection flag
  (`STATE-14`).
- **Out of scope:** the tag-writing itself (artwork/lyrics/metadata providers) and
  the Deemix search; the scan-selection heuristics; the endpoints' shapes; the
  monitor's watches (see 04) and the Doctor's duplicate merge (see 05, which reuses
  `STATE-13` via `STATE-23`).
- **Compatibility target:** the observed system; every statement carries
  `Evidence: <path>:<line>` or is labelled `unknown`. Half 1 is the technology-free
  model; Half 2 is the technology record.

---

## Half 1 — Technology-free model

### `STATE-10` — library-upgrade run

- **State set:** `scanning`, `ready`, `running`, `paused`, `done`, `cancelled`.
  Evidence: `downtify/upgrade/store.py:23-28` (observed).
- **Live/resumable subset:** `LIVE_STATES = (scanning, ready, running, paused)` —
  the states a run can still be resumed from after a restart. Evidence:
  `downtify/upgrade/store.py:30-31` (observed).
- **Initial state:** `scanning` (a new run is inserted in this state by
  `create_run`). Evidence: `downtify/upgrade/store.py:155-170` (observed).
- **Terminal states:** `done`, `cancelled` (both stamp `finished_at`).
  Evidence: `downtify/upgrade/store.py:186-194` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `scanning` | a scan is started | no run is running; Deemix replacement available when that mode is asked for | a run row is created; a scan worker thread starts |
| `scanning` | `ready` | the scan completes | — | the found jobs, totals and summary are written to the run |
| `scanning` | `ready` | the scan completes, "scan then upgrade" on and jobs found | the global queue is not paused | as above, then `_begin` → `running` |
| `scanning` | `cancelled` | the scan is stopped/cancelled mid-scan | — | publish; the run is left cancelled |
| `scanning` | `cancelled` | the scan raises | — | the error message is kept (`_scan_error`); publish |
| `ready` | `running` | start (run the scan's jobs) | latest run's state is `ready` or `paused`; the global queue is not paused | in-flight jobs requeued; a run worker thread starts |
| `paused` | `running` | resume / a restart with the queue not paused | run state is `paused` | in-flight jobs requeued; a run worker thread starts |
| `running` | `paused` | pause requested, or a finalization error while cancelled is false | — | in-flight jobs requeued |
| `running` | `cancelled` | cancel requested, or a finalization error while cancelled | — | in-flight jobs requeued |
| `running` | `done` | no queued job is left to take | — | `finished_at` stamped |
| (restart) `scanning` | `cancelled` | process start resumes the latest run | — | the run's jobs are deleted (a half-scan isn't trusted) |
| (restart) `running` | `running` *or* `paused` | process start resumes the latest run | queue not paused → `running`; queue paused → `paused` | in-flight jobs requeued; the run restarts with the categories it remembered |

  Evidence: `downtify/upgrade/runner.py:1596-1617,1647-1650,1740-1750,1942-1972,
  1974-1988,2013-2022,2033-2036,2165-2176,2178-2182,2184-2212` (observed).
- **Side effects / notes (observed):**
  - `start` and `resume` both require the global download queue to be un-paused;
    `resume` additionally requires the latest run to be `paused`. Evidence:
    `downtify/upgrade/runner.py:1942-1953,2178-2182`.
  - `start` remembers the chosen categories on the run so a restart re-runs the
    same set. Evidence: `downtify/upgrade/runner.py:1967-1971`.
  - "Scan, then upgrade" begins the run straight from `scanning` only when jobs
    were found and the queue is not paused. Evidence:
    `downtify/upgrade/runner.py:1741-1745`.
- **Persistence:** durable — the run is a row in `library_upgrade_runs` in the
  library DB. Evidence: `downtify/upgrade/store.py:1-8,102-117` (observed).

### `STATE-11` — library-upgrade job

- **State set:** `queued`, `running`, `done`, `skipped`, `failed`.
  Evidence: `downtify/upgrade/store.py:33-38` (observed).
- **Initial state:** `queued` (jobs are inserted queued after the scan). Evidence:
  `downtify/upgrade/store.py:227-252` (observed).
- **Terminal states:** `done`, `skipped`, `failed` (the three counted as
  *finished*). Evidence: `downtify/upgrade/store.py:342-349` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `queued` | the scan found work for a track | row absent (post-insert `DO NOTHING`) | a job row is inserted |
| `queued` | `running` | a worker claims the next job | row locked/skipped-locked on PostgreSQL so two claimers never take one track | `status=running`, `stage` cleared |
| `running` | `done` | the track was processed (or an audio replacement finalized) | — | `detail`/`changed` written |
| `running` | `skipped` | a category in the job isn't in the run's chosen set | — | `detail='Not selected'` |
| `running` | `failed` | the track's processing raises | — | `detail` written, `stage` cleared |
| `running` | `queued` | restart (re-queue interrupted jobs) | — | `stage` cleared |

  Evidence: `downtify/upgrade/store.py:254-282,292-315,317-327`;
  `downtify/upgrade/runner.py:1990-2031` (observed).
- **Side effects (observed):** a job row is keyed by `(run_id, stored_path)`; the
  run's `counts` derive `total/queued/running/completed/skipped/failed/finished`.
  Evidence: `downtify/upgrade/store.py:118-137,329-359`.
- **Persistence:** durable — `library_upgrade_jobs`; interrupted `running` jobs are
  put back to `queued` on restart. Evidence:
  `downtify/upgrade/store.py:118-133,317-327` (observed).

### `STATE-12` — YouTube-upgrade file status (and its run status)

- **Per-file state set:** `waiting`, `upgraded`, `failed`, `fine`, `missing`.
  Evidence: `downtify/upgrade/youtube_store.py:28` (observed).
- **Source vocabulary (a file's provenance):** `youtube-music`, `youtube`, or
  `analysed` (found by quality analysis). Evidence:
  `downtify/upgrade/youtube_store.py:12-13` (documented).
- **Initial state:** `waiting` (to do). Evidence:
  `downtify/upgrade/youtube_store.py:8-11` (documented).
- **Terminal-ish states:** `upgraded`, `fine`, `missing`; `failed` is *sticky* until
  a retry. Evidence: `downtify/upgrade/youtube_store.py:8-11` (documented).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `waiting` | a YouTube-sourced file is enumerated | — | a `waiting` row |
| `waiting` | `upgraded` | a better slskd copy replaced the file | — | the new file is recorded |
| `waiting` | `fine` | the file is good as it is | — | — |
| `waiting` | `failed` | no acceptable copy | — | `reason` given; the file keeps its YouTube copy |
| `waiting` | `missing` | the file is gone | — | — |
| `failed` | `waiting` | a person presses Try again (`mark_retry`) | the failure's reason is not in `NO_RETRY_REASONS` (`no_tags`, `not_better`) | `reason`/`detail`/`settings` cleared |

  Evidence: `downtify/upgrade/youtube_store.py:28-46,415-437` (observed).
- **Validation guard (observed):** the files endpoint rejects any `status` not in
  the state set with HTTP 400 `bad_status`. Evidence:
  `downtify/web/routes/youtube_upgrade.py:148-153`.
- **Run state beside it (observed):** the YouTube-upgrade *run* reports
  `running`, `done`, `stopped`, or `failed`; a run interrupted by shutdown stays
  `running` so a restart resumes, and a run that lost slskd records `failed` with a
  stop reason while its files wait for the next run. Evidence:
  `downtify/upgrade/youtube_upgrade.py:990-1016,1018-1023`.
- **Persistence:** durable — `youtube_upgrade_files` in the library DB, one row per
  library file. Evidence: `downtify/upgrade/youtube_store.py:1-14,48-51`
  (documented/observed).

### `STATE-13` — audio-replacement receipt

- **State set:** `prepared` (default), `linked`, `retained`, `removed`; a
  *linked-like* set `_LINKED = (linked, retained, removed, complete)` is treated as
  "the reference is now the new file". Evidence:
  `downtify/upgrade/deemix_store.py:15,77-82` (observed).
- **Initial state:** `prepared` (the column default; a receipt is inserted
  prepared). Evidence: `downtify/upgrade/deemix_store.py:77-82,115-136` (observed).
- **Terminal states:** `retained` (original kept by request) and `removed` (original
  verified and deleted); `linked` is the publication step before cleanup. Evidence:
  `downtify/upgrade/deemix.py:342-348,390-410` (observed).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `prepared` | a verified recording was prepared | receipt inserted once per `old_file` (`save_prepared` never overwrites) | a durable receipt with old/new keys, shas and metadata |
| `prepared` | `linked` | references are relinked (after M3U publication) | `assert_relinked` passed (no authoritative table still points at the old path) | authoritative references updated; `state='linked'` |
| `prepared`/`linked` | `retained` | the original is kept by request | — | `state='retained'`, detail "Original kept by request" |
| `prepared`/`linked` | `removed` | the verified original is deleted | original's sha still matches the receipt; the file isn't playing; the guard passes | `state='removed'`, `source_deleted` set, original unlinked |
| `removed` | `removed` | a cleanup already completed (original already gone) | receipt state was `linked`/`removed` and the original is absent | detail "Cleanup already completed" |

  Evidence: `downtify/upgrade/deemix.py:325-414`;
  `downtify/upgrade/deemix_store.py:183-222,344-347` (observed).
- **Guards (observed, fail-closed):**
  - `assert_relinked` raises if any authoritative table (`library_tracks`,
    `playlist_tracks`, `liked_tracks`, `track_owners`, `hidden_library_items`) still
    references an old path — cleanup is blocked rather than deleting. Evidence:
    `downtify/upgrade/deemix_store.py:206-222`.
  - The target's sha must match the receipt, the original's sha must match before
    publication/cleanup, and nothing is deleted while it is playing. Evidence:
    `downtify/upgrade/deemix.py:313-323,340-354,395-410`.
- **Summary buckets (observed):** `summary` returns `prepared/linked/removed/
  retained/blocked`, where a `removed` (`source_deleted`) row counts as `removed`
  and a `complete` row counts as `retained`; `blocked` is a bucket, not a written
  state. Evidence: `downtify/upgrade/deemix_store.py:183-204`.
- **Persistence:** durable — `library_audio_replacements` (plus
  `library_audio_sync_aliases` for a mobile id that predates a feed duplicate) in
  the library DB. Evidence: `downtify/upgrade/deemix_store.py:51-89` (observed).

### `STATE-14` — hand-replaced file

- **State set:** a library file is either *protected* (whose audio an admin replaced
  by hand, or which was swapped on disk outside Downtify) or *not*. The source
  vocabulary is `youtube`, `soundcloud`, `file`, `disk`. Evidence:
  `downtify/upgrade/hand_replaced.py:30-33` (observed/documented).
- **Initial state / membership:** a file is added to the protected set when Replace
  audio succeeds, or the first time a download would land on it after it was swapped
  on disk (`disk`). Evidence: `downtify/upgrade/hand_replaced.py:11-19,61`
  (observed/documented).
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | protected | Replace audio (YouTube/SoundCloud/file) | — | a `hand_replaced_files` row |
| (none) | protected (`disk`) | a download would overwrite a file whose audio is no longer what Downtify wrote | the downloader notices the swap | a `hand_replaced_files` row |
| protected | (none) | the admin lifts protection from the Replace-audio dialog | — | the row is removed |

  Evidence: `downtify/upgrade/hand_replaced.py:11-19,40-61`;
  `downtify/upgrade/runner.py:2039-2056` (observed/documented).
- **Side effects (observed):** a protected file is skipped by the downloader (a
  download that would land on it counts as "already downloaded") and by the
  upgrade's audio replacement (the upgrade marks such a file source `disk`).
  Evidence: `downtify/upgrade/runner.py:2039-2056`;
  `downtify/upgrade/hand_replaced.py:11-19` (documented).
- **Persistence:** durable — `hand_replaced_files` (file, source, replaced_at) in the
  library DB. Evidence: `downtify/upgrade/hand_replaced.py:40-56` (observed).

---

## Half 2 — Technology record

| Concern | Technology | Evidence |
| --- | --- | --- |
| Run and job rows | `library_upgrade_runs`, `library_upgrade_jobs`, `library_upgrade_checks` — one library DB | `downtify/upgrade/store.py:102-152` |
| Store access | dialect-aware `as_database(path, 'library')` (`Database`/`Connection`) | `downtify/upgrade/store.py:93-100`; `downtify/upgrade/deemix_store.py:54-60` |
| Run state write | `LibraryUpgradeDB.set_state` (stamps `finished_at` on done/cancelled) | `downtify/upgrade/store.py:186-194` |
| Job claim | `take_next` (transaction + `FOR UPDATE SKIP LOCKED` on PostgreSQL) | `downtify/upgrade/store.py:254-282` |
| YouTube-upgrade rows | `youtube_upgrade_files` (`_COLUMNS`) | `downtify/upgrade/youtube_store.py:48-51` |
| YouTube-upgrade routes | FastAPI router under `/api/library/youtube-upgrade`, admin-only | `downtify/web/routes/youtube_upgrade.py:53-55,146-162` |
| Audio-replacement receipts | `library_audio_replacements`, `library_audio_sync_aliases` | `downtify/upgrade/deemix_store.py:62-89` |
| Hand-replaced files | `hand_replaced_files` | `downtify/upgrade/hand_replaced.py:44-56` |
| Run worker | a daemon `threading.Thread` per scan/run | `downtify/upgrade/runner.py:1610-1616,1982-1988` |

Cross-links: this machine's store record is `data-contracts/01-library-store.md`
(`DATA-01`); the endpoints are in `api-contracts`; the duplicate-merge machine in 05
(`STATE-23`) reuses the `STATE-13` receipts under `MERGE_RUN = 0`
(`downtify/doctor/duplicate_merge.py:46-50`). The failure-isolation rule is
`STATE-02` and `FAIL-001`.

## Compatibility & deviations

- **A restart drops a half-scan but resumes a running run.** A rebuild **MUST**
  cancel a `scanning` run and its jobs at start, and **MUST** re-queue a `running`
  run's jobs and continue it (or park it `paused` when the queue is paused).
  Evidence: `downtify/upgrade/runner.py:2184-2212`.
- **"Scan, then upgrade" is one user action, two states.** The run passes through
  `ready` (marked and published) before `running`. A rebuild **SHOULD** keep the
  `ready` state observable because everything else reads it. Evidence:
  `downtify/upgrade/runner.py:1740-1745,1949-1953`.
- **`complete` is a linked-like receipt state, not written by the current code.**
  `_LINKED` and `path_alias` accept `complete` and `summary` folds it into
  `retained`, but the writers only set `prepared`/`linked`/`retained`/`removed`.
  A rebuild **MAY** keep `complete` as a read-only legacy value. Evidence:
  `downtify/upgrade/deemix_store.py:15,178-204`; `downtify/upgrade/deemix.py:344`.
- **A failed YouTube-upgrade is sticky.** `failed` does not retry by itself; only
  `mark_retry` returns it to `waiting`, and reasons in `NO_RETRY_REASONS` never are.
  A rebuild **MUST** keep that gate. Evidence:
  `downtify/upgrade/youtube_store.py:29-30,415-437`.

## Open questions

- `Q-1` — **The `complete` receipt state's producer.** No writer of `state='complete'`
  was found; it is only read (and folded into `retained`). `unknown, see
  downtify/upgrade/deemix.py` and `downtify/upgrade/deemix_store.py`. Partially
  `unknown`.
- `Q-2` — **Whether `blocked` is ever stored.** It appears only as a `summary`
  bucket, not among the written states. `unknown, see
  downtify/upgrade/deemix_store.py:183-204`. `unknown`.
- `Q-3` — **The full `cancelled`/`paused` conditions inside the run loop** (the exact
  set of "blocked" reasons that call `_pause_with`) are summarised, not enumerated.
  `unknown, see downtify/upgrade/runner.py`. Partially `unknown`.
- `Q-4` — **The scan-error retention** (`_scan_error`) is held in memory and its
  lifecycle beyond the next publish is `unknown, see downtify/upgrade/runner.py`.
  `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/upgrade/store.py` | 1-8, 23-38, 102-152, 155-170, 186-194, 227-359 |
| `downtify/upgrade/runner.py` | 1596-1617, 1647-1650, 1740-1750, 1942-1988, 2013-2036, 2039-2056, 2165-2212 |
| `downtify/upgrade/youtube_store.py` | 1-14, 27-46, 415-437 |
| `downtify/upgrade/youtube_upgrade.py` | 990-1023 |
| `downtify/web/routes/youtube_upgrade.py` | 44-48, 53-55, 146-162 |
| `downtify/upgrade/deemix_store.py` | 15, 51-89, 115-136, 155-222, 344-347 |
| `downtify/upgrade/deemix.py` | 313-414 |
| `downtify/upgrade/hand_replaced.py` | 1-19, 30-61 |
| `downtify/doctor/duplicate_merge.py` | 46-50 |

Cross-links: `data-contracts/01-library-store.md` (`DATA-01`), `api-contracts.md`
(upgrade and YouTube-upgrade endpoints), `failure-behavior.md` (`FAIL-001`),
`known-deviations.md` (`DEV-*`).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
