# Download pipeline — module dossiers (`MOD-*`)

Scope: the download subsystem of Downtify 3.0 — the `downtify-download` crate and the server code that drives it. One dossier per unit of responsibility. Paths are given because the source is present; this track is internal.

A dossier describes **structure**. The behavior lives in the reconstruction package (`../../reconstruction/`); link to it, never inline it.

| ID | Module | Path |
| --- | --- | --- |
| MOD-01 | `staging` | `crates/downtify-download/src/staging.rs` |
| MOD-02 | `pause` | `crates/downtify-download/src/pause.rs` |
| MOD-03 | `slots` | `crates/downtify-download/src/slots.rs` |
| MOD-04 | `disk_guard` | `crates/downtify-download/src/disk_guard.rs` |
| MOD-05 | `progress` | `crates/downtify-download/src/progress.rs` |
| MOD-06 | `queue` | `crates/downtify-download/src/queue.rs` |
| MOD-07 | `driver` | `crates/downtify-download/src/driver.rs` |
| MOD-08 | `still_missing` | `crates/downtify-download/src/still_missing.rs` |
| MOD-09 | `DownloadRunner` | `crates/downtify-server/src/downloader.rs` |
| MOD-10 | `JobProgressSink` | `crates/downtify-server/src/state.rs` (sink), `src/ws.rs` |
| MOD-11 | disk watch loop | `crates/downtify-server/src/lib.rs` (`spawn_disk_watch`) |
| MOD-12 | state wiring / startup | `crates/downtify-server/src/state.rs` (`AppState::new`), `src/lib.rs` |

---

## MOD-01 `staging`

- **Responsibility** — Guarantee no half-finished file is ever inside the music folder: an `in-progress/` → `completed/` staging beside the data dir, with atomic delivery into the library.
- **Public surface** — `Staging` (`new`, `ensure`, `in_progress`, `completed`, `begin_job`, `deliver`, `recover`), `JobFolder` (removed on drop), `move_into_place`, the `IN_PROGRESS` / `COMPLETED` / `MOVING_SUFFIX` constants.
- **Depends on / depended on by** — depends on `std::fs` only; depended on by MOD-06 (via `QueueOptions.staging`), MOD-09 (`deliver`), MOD-12 (`recover` at startup).
- **Data** — the `in-progress/` and `completed/` folders under `ytdlp_dir` (`YTDLP_DIR`, default `<data>/ytdlp`); a finished file's path is mirrored under `completed/` at its library-relative path.
- **Entry points** — `CAP`/`WF`: download run (deliver), process start (recover).
- **State and lifecycle** — no cross-call state. `begin_job` creates one folder per download; `JobFolder::drop` removes it whatever the outcome.
- **Design** — see `DESIGN-01` (staging deliberately outside the music folder) and `DESIGN-11` (atomic same-disk rename, hidden-name copy across disks).
- **Invariants and failure** — a partial or untagged file must never surface in the library (`FAIL-113`); `recover` drops `in-progress/` leftovers and moves `completed/` in, never overwriting a file the library already has.
- **Evidence** — `staging.rs` (observed); `INT-02`, `FAIL-113`, `RG-STEP-05`.

## MOD-02 `pause`

- **Responsibility** — The three distinct holds on the queue: the user pause, the maintenance **Focus** lock, and the memory guard; plus the staggered ramp-up after a resume.
- **Public surface** — `QueuePause` (`pause`, `resume`, `stagger`, `focus_on`/`focus_off`, `wait`, `wait_focus`, `wait_for_start`, `running`, `blocked`, `active`, `state`, `status`, `set_memory`, `set_on_drained`), `QueueState`, `MemoryLevel`, `QueueStatus`, `careful_cap`, `DrainedCallback`.
- **Depends on / depended on by** — `tokio::sync::Notify` + a fair `start_lock`; depended on by MOD-03 (`focused()`), MOD-06, MOD-11, MOD-12 (`set_on_drained`).
- **Data** — in-memory `Inner`: paused, focused, focus_total/focus_since, `normal`/`maintenance` running counts, memory level + cap, ramp window (`resumed_at`, `ramp_until`, `next_start`). No persistence — the *store* remembers `paused` (see MOD-06).
- **Entry points** — queue control routes (`pause`/`resume`), maintenance Focus toggle, memory guard, and every job start.
- **Design** — `DESIGN-02` (three separate holds), `DESIGN-10` (staggered ramp), `DESIGN-06` (drain callback).
- **Invariants and failure** — running downloads are never stopped (`FAIL-103`); a maintenance job waits only for the ordinary pause, not Focus; a paused queue that drains announces once.
- **Evidence** — `pause.rs` (observed); `RULE-11`, `RULE-09`, `FAIL-103`, `API-30`.

## MOD-03 `slots`

- **Responsibility** — Bound how many downloads run at once: the shared "Parallel downloads" pool, the optional dedicated maintenance slots, and the every-slot Focus pool.
- **Public surface** — `SlotPool` (`new`, `acquire`, `parallel`, `maintenance`, `total`), `Slot`, and the clamps `clamp_parallel_downloads`, `clamp_maintenance_slots`, `parallel_downloads`, `dedicated`, `total`.
- **Depends on / depended on by** — depends on MOD-02 (`focused()`), `Settings`; depended on by MOD-06.
- **Data** — `State{parallel, maintenance, epoch, pools}`; `Pools` holds three `tokio::sync::Semaphore`s. Rebuilt on a setting change.
- **Design** — `DESIGN-03` (slot is taken before waiting), `DESIGN-04` (epoch guard on rebuild).
- **Invariants and failure** — concurrency never exceeds the configured count (`FAIL-103` means wait, not fail); "Parallel downloads" clamps to `1..=30` (default 3); dedicated slots clamp to `0..=8`.
- **Evidence** — `slots.rs` (observed); `RULE-10`, `FAIL-103`.

## MOD-04 `disk_guard`

- **Responsibility** — Watch the folders Downtify writes to and decide when to pause (disk low) or resume (space back) the queue — never fail a download.
- **Public surface** — `DiskGuard` (`decide`, `holding`, `last`, `low`, `admin_took_over`), `DiskWatch` (`new`, `guard`, `check`), `Decision`, `Low`, `free_space`, `lowest`/`lowest_with`, `min_free_gb`/`min_free_gb_value`, `human`, constants (`CHECK_SECONDS` 30, `RESUME_MARGIN_GB` 1, `DEFAULT_MIN_FREE_GB` 5).
- **Depends on / depended on by** — depends on `Settings`, `libc::statvfs`; depended on by MOD-11.
- **Data** — in-memory `Memory{paused_by_disk, held_off, warned, last}`; the limit is `min_free_space_gb` (0 = off).
- **Design** — `DESIGN-05` (the guard decides, the caller acts).
- **Invariants and failure** — pause below the limit, resume once every watched folder is `limit + margin` free (hysteresis avoids flapping); a manual pause/resume takes over until space recovers (`FAIL-104`, `OPS-06`).
- **Evidence** — `disk_guard.rs` (observed); `FAIL-104`, `OPS-06`.

## MOD-05 `progress`

- **Responsibility** — Push live download progress to clients; never poll (`RULE-12`, `API-30`).
- **Public surface** — `ProgressBus` (`new`, `with_sink`, `set_sink`, `publish`), `ProgressSink`, `NoopSink`, `ProgressEvent` (+ builders), `STATUS_QUEUED/DOWNLOADING/DONE/ERROR`.
- **Depends on / depended on by** — `std` + `serde` only; depended on by MOD-06, MOD-09 (report), MOD-10 (the installed sink), MOD-12 (wiring).
- **Data** — one `RwLock<Arc<dyn ProgressSink>>`; `ProgressEvent{song_id, song, user_ids, progress, message, provider, filename, status}`.
- **Design** — `DESIGN-09` (pluggable sink keeps the pipeline free of the web layer).
- **Invariants and failure** — an event's `user_ids` gates who sees it (empty = broadcast); a bus with no installed sink drops reports silently.
- **Evidence** — `progress.rs` (observed); `RULE-12`, `API-30`.

## MOD-06 `queue`

- **Responsibility** — The persistent, resumable queue and its bounded-concurrency worker: restore at startup, submit, run one job, record the outcome, keep the switches and the slot pool.
- **Public surface** — `DownloadQueue` (`new`, `restore`, `submit`, `run_now`, `pending`, `failed`, `forget`, `clear`, `clear_failed`, `forget_failed`, `retry_failed`, `pause`, `resume`, `paused`, `prune_log`, `status`, `pause_switch`, `slots`), `QueueOptions`, `JobRunner`, `JobOutcome`, `RestoreReport`.
- **Depends on / depended on by** — MOD-01/02/03/05 + `downtify-db` (`QueueStore`, `DownloadLog`); depended on by the routes (`downloads`, `queue`, `subsonic`), the monitor engine, and MOD-12.
- **Data** — persisted pending rows + failed rows + `paused` flag in the download stores; in-memory `jobs: HashMap<song_id, JoinHandle>` guarding one run per id.
- **Entry points** — process start (`restore`), `POST /api/download/url`, queue routes, monitor engine, Subsonic (all `submit`/`run_now`).
- **State and lifecycle** — one spawned task per job; a job leaves the pending queue on any terminal outcome (completed, skipped, failed); only the failed list keeps it for Retry.
- **Design** — `DESIGN-07` (the `JobRunner` boundary), `DESIGN-10` (restore ramp).
- **Invariants and failure** — a busy slot means *wait*, never fail; a duplicate `song_id` never starts twice; a failed job is recorded with its reason and the queue carries on (`FAIL-101`, `FAIL-102`, `FAIL-103`).
- **Evidence** — `queue.rs` (observed); `RULE-09`, `RULE-10`, `FAIL-101..103`.

## MOD-07 `driver`

- **Responsibility** — The acquisition half: turn a matched video id (or SoundCloud URL) into an untagged audio file in a staging folder, reporting progress; and the yt-dlp health signal.
- **Public surface** — the `Acquire` trait (`acquire`), `AcquireRequest`, `Acquired`, `AcquireFuture`, `Report`; the concrete `YtDlpDriver` (audio + video); `VideoRequest`; `YtdlpHealth`.
- **Depends on / depended on by** — `downtify-sources` (`parse_soundcloud_url`), `tokio::process` (shells out to the `yt-dlp` binary), `libc`/fs; depended on by MOD-09 and `music_video_save`.
- **Data** — writes only into the caller's staging folder; `YtdlpHealth` counts the failure streak and flags YouTube *failing*.
- **Design** — `DESIGN-08` (the `Acquire` boundary frees the queue from any one tool).
- **Invariants and failure** — a SoundCloud Go+ preview is a failure, not a file; an unreadable-audio format is retried up to 3 times; YouTube "page needs to be reloaded" is retried with backoff; real failures feed the health signal that self-repair watches (`RES-02`, `RES-11`, `FAIL-109`).
- **Evidence** — `driver.rs` (observed); `RES-02`, `RES-11`, `FAIL-109`.

## MOD-08 `still_missing`

- **Responsibility** — Merge the Queue's "Still missing" list from two saved sources: a watch's failing songs and the queue's failed jobs; one row per song, latest failure first.
- **Public surface** — `MissingFailure` (plain row) and the merge that produces the list (JSON rows for the Queue view).
- **Depends on / depended on by** — `downtify-db` rows + plain values only (keeps the crate to `core`/`db`/`sources`); depended on by the queue routes.
- **Data** — reads `watch_failures` and `failed_downloads`; a song some watch now holds a file for is left out; one queued/downloading again reads `retrying`.
- **Entry points** — the Queue view's "Still missing" tab.
- **Design** — the merge takes plain rows, not the monitor's own types, to hold the crate boundary (`DESIGN-07` spirit).
- **Invariants and failure** — a song failing in both lists (or several watches) shows once; a pasted link/album/CSV failure is retried by forgetting it. **Partial: only the module contract (`MissingFailure` + doc) was read; the merge body was not.**
- **Evidence** — `still_missing.rs` header (observed); merge body **unknown** (open question `DD-1`).

## MOD-09 `DownloadRunner`

- **Responsibility** — The server's `JobRunner`: for one job, resolve the source, download through the driver, tag, and deliver into the library.
- **Public surface** — `DownloadRunner` (`new`), `impl JobRunner for DownloadRunner::run`, plus `acquire_request`, `tag_fields`, `known_video_id`, `over_duration` helpers.
- **Depends on / depended on by** — MOD-05, MOD-07, `downtify-sources` (matching, providers), `downtify-tagging` (tags/lyrics/cover), the library, MOD-01 (`deliver`); depended on by MOD-06 (injected at construction, MOD-12).
- **Data** — reads/writes the library and staging; no long-lived state of its own.
- **Design** — `DESIGN-07` (the runner owns the work; the queue owns the mechanics).
- **Invariants and failure** — a track marked `_match_by_metadata` must be matched by name/artist, never by its carried id; a track over the duration cap is refused with a message; the lyrics sidecar failure is logged, not fatal.
- **Evidence** — `downloader.rs` (observed); `RES-02`, `RG-STEP-05`.

## MOD-10 `JobProgressSink`

- **Responsibility** — The installed `ProgressSink`: deliver each `ProgressEvent` to the `/api/ws` connections of the job's waiters and the admins.
- **Public surface** — `JobProgressSink::new(hub, registry)`; `impl ProgressSink::publish`; the `queue_state_frame` frame builder (`ws.rs`).
- **Depends on / depended on by** — MOD-05 (implements `ProgressSink`), the WS hub (`hub.send_all`); wired in MOD-12.
- **Entry points** — every progress report and every queue-state broadcast.
- **Invariants and failure** — progress is pushed, never polled (`RULE-12`); the `queue_state` frame is the flat switch status with its `type` (`API-30`).
- **Evidence** — `state.rs`, `ws.rs` (observed); `RULE-12`, `API-30`.

## MOD-11 disk watch loop

- **Responsibility** — Every `CHECK_SECONDS`, read the watched folders, ask MOD-04 what to do, and pause/resume the queue accordingly, announcing the change.
- **Public surface** — `spawn_disk_watch(state)` (`lib.rs`), `announce_queue_state(state)`.
- **Depends on / depended on by** — MOD-04 (`state.disk.check`), MOD-06 (`state.queue.pause`/`resume`/`paused`), the WS hub.
- **Entry points** — a `tokio::time::interval` task started at process start.
- **Invariants and failure** — the loop only acts on a `Decision`; a `Warn` (space low while already paused) never re-pauses (`FAIL-104`, `OPS-06`).
- **Evidence** — `lib.rs` (observed); `FAIL-104`, `OPS-06`.

## MOD-12 state wiring / startup

- **Responsibility** — Construct the pipeline once (`QueuePause`, `SlotPool`, `ProgressBus`+sink, `DownloadRunner`, `DownloadQueue`, `DiskWatch`), and bring it up at startup (recover staging, restore the queue, prune the log, start the watch loops).
- **Public surface** — `AppState::new` fields (`queue`, `queue_pause`, `slots`/`pool`, `progress`, `disk`), the drained callback, `recover_staging`, `run_startup_migrations`.
- **Depends on / depended on by** — MOD-01..07,10,11; the root `run`/`main`.
- **Entry points** — process start.
- **State and lifecycle** — one shared `AppState` for the process lifetime; the drained callback closes over the hub and the queue.
- **Design** — `DESIGN-06` (drain callback), `DESIGN-07` (injection).
- **Invariants and failure** — startup recovery/restore/prune failures are logged, never fatal; the queue comes back paused if it was saved so, and the first wave ramp-ups (`FAIL-102`, `FAIL-113`).
- **Evidence** — `state.rs`, `lib.rs` (observed); `FAIL-102`, `FAIL-113`, `TA-206`.

---

Coverage: 12 modules; 11 fully read, 1 partial (MOD-08). No module maps to zero capabilities.
