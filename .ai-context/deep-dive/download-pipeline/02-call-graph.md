# Download pipeline — call graph (`CALL-*`)

A **static structural map** of the download subsystem: who calls whom, by what kind of edge. The table is authoritative; any diagram is only a view of it. This is evidence of *structure*, not of runtime order, frequency, reachability or timing — see the caveat at the end.

Nodes are modules (`MOD-*`) and notable functions/handlers. Edges are call, construction (wiring), event, async task or schedule, and callback.

## Roots

| Root | Where | Starts |
| --- | --- | --- |
| R1 process start | `downtify-server/src/main.rs` → `lib.rs::run` | startup recovery, queue restore, watch loops, the router |
| R2 HTTP handlers | `src/routes/downloads.rs`, `routes/queue.rs`, `routes/subsonic.rs`, `routes/monitor.rs` | submit / run-now / pause / resume / forget / retry |
| R3 scheduled tick | `spawn_disk_watch` `interval(CHECK_SECONDS)` | disk guard decisions |
| R4 monitor engine | `src/monitor_engine.rs` (`queue.run_now`) | monitor-driven downloads |
| R5 WS drain callback | `pause.set_on_drained` closure | `queue_state` broadcast |

## Edges

| ID | From | To | Kind | Trigger | Sync/async | Evidence | Class |
| --- | --- | --- | --- | --- | --- | --- | --- |
| CALL-01 | R1 startup | MOD-12 `recover_staging` | call | process start | sync | `lib.rs:112,183` | observed |
| CALL-02 | MOD-12 `recover_staging` | MOD-01 `Staging::recover` | call | startup | sync | `lib.rs:189` | observed |
| CALL-03 | R1 startup | MOD-06 `DownloadQueue::restore` | call | startup | async | `lib.rs:113` | observed |
| CALL-04 | MOD-06 `restore` | MOD-02 `stagger` / `pause` / `resume` | call | restore | sync | `queue.rs:200-207` | observed |
| CALL-05 | MOD-06 `restore`/`submit`/`retry_failed` | MOD-06 `start` → `work` | async task | job added | async | `queue.rs:209,222,331` | observed |
| CALL-06 | R2 handler `POST /api/download/url` | MOD-06 `run_now` | call | HTTP request | async | `routes/downloads.rs:137,346` | observed |
| CALL-07 | R2 handler (album/CSV/monitor) | MOD-06 `submit` | call | HTTP request | async | `routes/downloads.rs:208,248,318` | observed |
| CALL-08 | R4 monitor engine | MOD-06 `run_now` | call | monitor loop | async | `monitor_engine.rs:294` | observed |
| CALL-09 | MOD-06 `execute` | MOD-02 `blocked` / `wait_for_start` / `running` | call | job start | async | `queue.rs:366-388` | observed |
| CALL-10 | MOD-06 `execute` | MOD-03 `SlotPool::acquire` | call | job start | async | `queue.rs:371` | observed |
| CALL-11 | MOD-03 `acquire` | MOD-02 `focused` | call | slot pick | sync | `slots.rs:166,183` | observed |
| CALL-12 | MOD-06 `execute` / `report` | MOD-05 `ProgressBus::publish` | event (push) | status change | sync | `queue.rs:492` | observed |
| CALL-13 | MOD-06 `execute` | MOD-06 `runner.run` (`JobRunner`) | call (dynamic) | job start | async | `queue.rs:387` | observed |
| CALL-14 | MOD-09 `run` → `run_job` | MOD-07 `Acquire::acquire` (`YtDlpDriver`) | call (dynamic) | audio needed | async | `downloader.rs:358`, `state.rs:162` | observed |
| CALL-15 | MOD-09 `run_job` | `downtify-sources` match/providers | call | source resolve | async | `downloader.rs` | observed |
| CALL-16 | MOD-09 `run_job` | `downtify-tagging` + cover | call | file fetched | sync/async | `downloader.rs:380` | observed |
| CALL-17 | MOD-09 `run_job` | MOD-01 `Staging::deliver` | call | file tagged | sync | `downloader.rs` (via `options.staging`) | inferred |
| CALL-18 | MOD-07 `YtDlpDriver` | MOD-07 `YtdlpHealth` | event (failure) | real failure | sync | `driver.rs` header | observed |
| CALL-19 | MOD-06 `execute` | MOD-06 `record_failure` | call | job failed | async | `queue.rs:444,449` | observed |
| CALL-20 | MOD-06 `execute`/`record_failure` | `downtify-db` `QueueStore`/`DownloadLog` | call (persist) | outcome | async | `queue.rs:220,396-400,457-467` | observed |
| CALL-21 | R3 tick | MOD-04 `DiskWatch::check` | call | every 30 s | sync | `lib.rs:207,210` | observed |
| CALL-22 | MOD-04 `check` | MOD-04 `DiskGuard::decide` | call | each reading | sync | `disk_guard.rs:286` | observed |
| CALL-23 | R3 tick (Decision) | MOD-06 `pause` / `resume` | call | low / recovered | async | `lib.rs:222,231` | observed |
| CALL-24 | MOD-12 `set_on_drained` | MOD-10 / WS `send_all` | callback | paused queue drained | sync | `state.rs:184`, `pause.rs:432` | observed |
| CALL-25 | MOD-10 `JobProgressSink::publish` | WS hub `send_all` | event (push) | progress report | sync | `state.rs:156`, `ws.rs` | observed |
| CALL-26 | R2 handler (pause/resume) | MOD-10 `queue_state_frame` → WS | event (push) | user action | sync | `routes/queue.rs:288,296` | observed |
| CALL-27 | MOD-12 `AppState::new` | MOD-02/03/05/06/07/09/10 construction | construction (DI) | process start | sync | `state.rs:153-199` | observed |

## Cycles and dynamic dispatch

- **Runner boundary.** `execute` → `JobRunner::run` is a trait object (`Arc<dyn JobRunner>`); the concrete `DownloadRunner` lives in the server (CALL-13). The crate never names the runner — a deliberate inversion so the pipeline stays free of the web/tagging halves (`DESIGN-07`).
- **Driver boundary.** `run_job` → `Acquire::acquire` is the second trait object (`Arc<dyn Acquire>`), so the queue is independent of yt-dlp (`DESIGN-08`).
- **Progress sink.** `ProgressBus::publish` dispatches to an `RwLock<Arc<dyn ProgressSink>>` that the server swaps in (CALL-12 → CALL-25) — an event edge that leaves the crate.
- **Callback.** `QueuePause` fires `on_drained` (CALL-24) when a paused queue empties; the closure closes over the hub and the queue (a small reference cycle through `Arc`, broken by the `Arc` only being held while the queue lives).

## Where the graph is incomplete

- Route coverage is the union of `downloads`, `queue`, `subsonic` and `monitor` handlers found by grep; a handler not matched here is **not** proven absent — this is a reading of the named files, not a census.
- CALL-17 (`deliver`) is **inferred**: the runner receives `QueueOptions.staging` and is documented to deliver through it; the exact call site was not opened.
- Monitor-driven edges (`monitor_engine.rs`) are recorded by the single `run_now` call; the reconcile/watch loop that drives it is outside this slice.
- `still_missing` (MOD-08) is a read-side module reached from the queue routes; its edges are **unknown** here (`DD-1`).

## What this graph does not prove

It is static. It does **not** prove runtime order, call frequency, that any edge executes in a given run, or timing. It does not prove a route is mounted or reachable. Runtime claims require runtime evidence.
