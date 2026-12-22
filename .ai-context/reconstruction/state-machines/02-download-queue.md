# Download queue — states and transitions

> **Purpose.** This document specifies the two stateful machines behind the
> download queue — the **per-song job** (its lifecycle from enqueue to done/failed)
> and the **queue pause switch** (running/pausing/paused) — plus how the queue
> version/notification reaches clients and how the queue survives a restart. A
> rebuild team needs this to reproduce the exact job states the web UI and the
> queue endpoints depend on, and the resume rules that make an interrupted queue
> continue after a restart. Cross-link `api-contracts/05-downloads-and-queue.md`
> (`API-05`/`API-06`).

## Scope

- **In scope:** the download-job status vocabulary and its transitions
  (`STATE-05`); the pause/Focus switch states (`STATE-06`); the queue-version and
  notification mechanism (`STATE-07`); the persistence and restart-restore rule
  (`STATE-08`); and the saved failed/missing store (`STATE-09`).
- **Out of scope:** the endpoint request/response shapes (see `API-05`/`API-06`);
  the provider search that precedes a job; the library catalog writes a finished
  download makes; the monitor's own download of watch songs (see 04).
- **Compatibility target:** the observed system; every statement carries
  `Evidence: <path>:<line>` or is labelled `unknown`. Half 1 is the technology-free
  model; Half 2 is the technology record.

---

## Half 1 — Technology-free model

### `STATE-05` — download-queue item lifecycle

- **State set (server/wire):** `queued`, `downloading`, `done`, `error`. A job
  whose failure was saved also carries an internal `saved_failed` marker.
  Evidence: `downtify/services/downloads.py:504-505,1002,1044,1097,679`.
- **Initial state:** `queued` (the default a new job is registered with).
  Evidence: `downtify/services/downloads.py:504-505,1547`.
- **Terminal states:** `done`, `error` (both persist a copy; see `STATE-08`).
  Evidence: `downtify/services/downloads.py:930-935,1044-1046,1097,1104-1115`.
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| (none) | `queued` | a song is enqueued (single/batch/album/CSV) | — | job row created; pending copy saved | 
| `queued` | `downloading` | a worker takes the job | a download slot + the pause switch are free; quota check passes | a `downloading` WebSocket frame at progress 0 |
| `downloading` | `done` | the download succeeds | — | `filename`/`progress=100` set; `download_done` notification; ownership recorded; a `done` frame |
| `queued`/`downloading` | `done` | skip-if-present finds the file already in the library | `overwrite_existing_files` off and an existing file matches | `OUTCOME_SKIPPED` recorded; a `done` frame |
| `downloading` | `error` | the download raises | — | `error` frame with per-source `sources`; `download_failed` notification; a failed copy saved |
| `error` | `queued` | the operator retries the job | — | the `saved_failed` marker is dropped; the saved failed copy is forgotten |
| any (live) | (same) | a second account asks for the same track | the job is `queued`/`downloading` | the requester joins the waiter set; the active job is not reset |

  Evidence: `downtify/services/downloads.py:504-542,924-935,1002-1012,1038-1082,
  1085-1130`; `downtify/services/downloads.py:834-836` (marker drop).
- **Class note (observed):** a job re-registered while its status is not
  `queued`/`downloading` is **reset** to the requested status with progress 0
  (`register_job`); a live job is joined, not reset. Evidence:
  `downtify/services/downloads.py:528-541`.
- **Wire vs. client vocabulary (documented):** the server sends
  `queued`/`downloading`/`done`/`error`; the web UI maps these to the strings
  `In Queue`/`Downloading...`/`Done`/`Error` and derives a coarse
  `queued`/`active`/`done`/`failed` for display. Evidence:
  `frontend/src/model/download.js:15-20,150-156,178-202`.
- **Persistence:** the live job map is in memory (ephemeral); `queued` jobs are
  mirrored to `pending_downloads`, `error` jobs to `failed_downloads`, each keyed
  by song id (durable). Evidence: `downtify/services/state.py:313`;
  `downtify/downloads/queue.py:409-428,436-474,532-561`.

### `STATE-06` — queue pause/Focus switch

- **State set:** `running`, `pausing`, `paused`. The switch is composed from two
  independent flags (the ordinary **pause** and **Focus**) plus running counts.
  Evidence: `downtify/downloads/queue.py:46-48,166-185,187-195`.
- **Initial state:** `running` (nothing holds the queue). Evidence:
  `downtify/downloads/queue.py:84-95,182-185`.
- **Terminal state:** none — the switch cycles for the life of the process and
  keeps its pause value across restarts. Evidence:
  `downtify/downloads/queue.py:659-673`.
- **Derivation (guards):**
  - `blocked` = the ordinary pause **or** Focus is on.
  - `state` = `running` when not blocked; `pausing` when blocked and at least one
    download is still running; `paused` when blocked and none is running.
  Evidence: `downtify/downloads/queue.py:166-185`.
- **Allowed transitions:**

| From | To | Trigger | Guard | Side effects |
| --- | --- | --- | --- | --- |
| `running` | `pausing` | pause (user/disk guard/slskd outage/Doctor) or Focus on | some download still running | a `queue_state` frame |
| `pausing` | `paused` | the last running download ends | — | `on_drained` fired; a `queue_state` frame |
| `paused` | `running` | resume | — | Focus cleared too; starts staggered; a `queue_state` frame |
| `running` | `running` | Focus on then off with no downloads | — | a `queue_state` frame |

  Evidence: `downtify/downloads/queue.py:197-211,230-241,333-363`;
  `downtify/services/downloads.py:1445-1453,722-730`.
- **Guards/notes (documented):** Focus holds only *normal* downloads; maintenance
  downloads go on. A separate memory-guard level (`normal`/`careful`/`hold`) is a
  third hold and does not show as a pause. Evidence:
  `downtify/downloads/queue.py:65-82,145-164,274-278`.
- **Persistence:** the ordinary pause value is durable in `download_queue_state`
  (key `paused`); Focus and the memory level are ephemeral. Evidence:
  `downtify/downloads/queue.py:659-673,84-95`.

### `STATE-07` — queue version / notification

- **State set (ephemeral):** the client keeps a monotonically increasing
  **queue version** counter; the server has no version of its own and instead
  *pushes* state.
- **Mechanism (observed):**
  - Per-item changes bump the client counter, coalesced within a batch.
    Evidence: `frontend/src/model/download.js:22-46,89-101,229-241`.
  - The server pushes named frames: `queue_reload` (an import rebuilt the queue),
    `queue_state` (pause/resume), and per-job progress frames (`queued`/
    `downloading`/`done`/`error`, each carrying the song and progress).
    Evidence: `downtify/downloads/queue.py:715-730`;
    `downtify/services/downloads.py:1004-1012,1073-1082,1119-1129`.
  - The client also polls `GET /api/queue` every 3 seconds while it holds active
    items, reconciling with the server. Evidence:
    `frontend/src/model/download.js:259-267,274-303`.
  - Job frames are delivered only to the job's waiters and the admins.
    Evidence: `downtify/services/state.py:244-263`.
- **Persistence:** none — notifications and the client counter are ephemeral.

### `STATE-08` — persistence and restart restore

- **Trigger:** process start.
- **Transitions on restart (durable → live):**
  - each saved `pending_downloads` row → a live job registered `queued`; Evidence:
    `downtify/services/downloads.py:1542-1563`.
  - each saved `failed_downloads` row → a live job registered `error` (with its
    message), marked `saved_failed`, and **never run on its own**. Evidence:
    `downtify/services/downloads.py:1566-1600`.
  - the saved pause value is read back; if paused, nothing starts; if not, the
    first wave of starts is staggered. Evidence:
    `downtify/downloads/queue.py:1-19,659-673`;
    `downtify/services/downloads.py:1553-1560`.
- **Side effects:** a `queue-restore` task drains the restored queue; restored
  rows keep their waiters. Evidence: `downtify/services/downloads.py:1561-1563,
  1627-1668`.
- **Class note (observed):** a download cancelled by shutdown leaves its saved job
  in place, so the next start downloads it again. Evidence:
  `downtify/services/downloads.py:884-895`.
- **Rebuild obligation:** a rebuild **MUST** restore unfinished jobs as `queued`
  and saved failures as `error` (not auto-run), and **MUST** honour the saved pause
  on start. Evidence: `downtify/services/downloads.py:1542-1600`.

### `STATE-09` — saved failed / missing store

- **State set:** a song is either *in the failed store* or not; the "missing" view
  merges two sources (watch failures and saved failed jobs) and subtracts songs
  that have since arrived.
- **Bounds/guards:** the failed store is capped (`FAILED_LIMIT = 2000`, oldest
  dropped first). Evidence: `downtify/downloads/queue.py:52-53,562-567`.
- **Transitions:** a job that fails → a saved failed row; retry/remove/clear →
  the row is forgotten; when the song later comes in it is excluded from the
  missing view. Evidence: `downtify/downloads/queue.py:532-584,640-657`;
  `downtify/web/routes/queue.py:86-140`.
- **Persistence:** durable in the library DB (`failed_downloads`; watch failures
  in the monitor DB). Evidence: `downtify/downloads/queue.py:418-428`;
  `downtify/web/routes/queue.py:99-139`.

---

## Half 2 — Technology record

| Concern | Technology | Evidence |
| --- | --- | --- |
| Live job map | an in-memory dict on the app state, keyed by song id | `downtify/services/state.py:313`; `downtify/services/downloads.py:516-527` |
| Job status write | string field `status` on the job dict | `downtify/services/downloads.py:1002,1044,1097` |
| Pause switch | `QueuePause` singleton `queue_pause` | `downtify/downloads/queue.py:366` |
| Pause persistence | `download_queue_state` key/value table | `downtify/downloads/queue.py:429-434,659-673` |
| Pending/failed copies | `pending_downloads`, `failed_downloads` tables | `downtify/downloads/queue.py:409-428` |
| Queue read/clear routes | FastAPI handlers in the queue router | `downtify/web/routes/queue.py:42,57-232` |
| Frame broadcast | `ConnectionManager.broadcast_job` / `broadcast` | `downtify/services/state.py:244-279` |
| Client model | Vue reactive model `download.js` | `frontend/src/model/download.js:15-329` |

Cross-links: this machine's store record is `data-contracts/01-library-store.md`
(`DATA-01`); the endpoints are `api-contracts/05-downloads-and-queue.md`
(`API-05`/`API-06`); the failure outcomes are `failure-behavior/02` (`FAIL-101`,
`FAIL-102`); the loops that read the pause switch are
`operational-requirements/01-background-loops-and-cadences.md` (`OPS-*`).

## Compatibility & deviations

- **Key and ownership.** A job is keyed by song id; two accounts share one job row
  and a waiter set; an admin sees every job. A rebuild **MUST** preserve this.
  Evidence: `downtify/services/downloads.py:504-553`;
  `downtify/web/routes/queue.py:45-83`.
- **`error`, not `failed`, on the wire.** The saved-failed *store* calls the state
  `failed`, but the live job's wire status is `error`; the web UI derives a display
  state `failed`. A rebuild **SHOULD** keep both names as they are. Evidence:
  `downtify/services/downloads.py:1097`; `downtify/downloads/queue.py:418-428`;
  `frontend/src/model/download.js:150-156`.
- **`position` is derived, not stored.** Position is the 1-based place among
  `queued`+`downloading` rows in the returned slice, `null` once finished.
  Evidence: `downtify/web/routes/queue.py:69-82`.
- **Focus vs. ordinary pause.** Resuming **MUST** clear Focus; Focus alone must
  not stop maintenance downloads. Evidence:
  `downtify/downloads/queue.py:166-185`; `downtify/web/routes/queue.py:223-232`.

## Open questions

- `Q-1` — **The full persisted column set of a pending/failed row** and the base
  job field set on the wire are not enumerated: `unknown, see
  downtify/services/downloads.py` and `data-contracts/01`. `unknown`.
- `Q-2` — **The `queue_state` / per-job frame field sets** are summarised, not
  enumerated: `unknown, see downtify/services/downloads.py` (`_broadcast_queue_state`)
  and `downtify/services/state.py` (`broadcast_job`). `unknown`.
- `Q-3` — **The `still_missing` row field set** is not enumerated: `unknown, see
  downtify/downloads/still_missing.py`. `unknown`.
- `Q-4` — **Whether a job can return from `done`/`error` to a live state other
  than by a fresh register.** Only the reset-on-reregister path is observed; other
  revival paths are `unknown`. Partially `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/services/downloads.py` | 504-553, 675-700, 810-935, 960-1131, 1445-1483, 1542-1600, 1627-1668 |
| `downtify/downloads/queue.py` | 1-19, 46-53, 65-211, 230-363, 366, 404-434, 436-474, 532-584, 640-673, 715-730 |
| `downtify/web/routes/queue.py` | 42, 45-83, 86-232 |
| `downtify/services/state.py` | 244-279, 313 |
| `frontend/src/model/download.js` | 15-46, 89-101, 150-156, 178-241, 259-329 |
| `downtify/services/downloads.py` (notifications) | 1048-1050, 1116-1118 |

Cross-links: `api-contracts/05-downloads-and-queue.md` (`API-05`,`API-06`),
`data-contracts/01-library-store.md` (`DATA-01`),
`failure-behavior/02-library-and-download-failures.md` (`FAIL-101`,`FAIL-102`).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
