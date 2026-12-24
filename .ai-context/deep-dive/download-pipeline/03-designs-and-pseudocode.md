# Download pipeline — designs and controlled pseudocode (`DESIGN-*`, `PSEUDO-*`)

Designs are recorded the way an ADR records a decision: **context, forces, decision, status, consequences**. The status separates **observed** design (what the code does), **intended** design (what a reader infers it meant to do) and **proposed** design (a target not yet implemented). A design note explains *why* a structure exists; the behavior lives in the reconstruction package and is linked, never inlined.

Pseudocode appears **only here**, only where behavior is non-obvious, and each block is language-neutral and behaviour-level — it describes the algorithm, not the original syntax, and is **not source**. Every block carries its `PSEUDO-*` ID, the evidence ID, a `not source` label, the `MOD-*` it serves and the invariant it preserves.

Module dossiers: `01-modules.md`. Call graph: `02-call-graph.md`.

---

## Design notes

### DESIGN-01 — Staging lives outside the music folder

- **Context** — A download is a long, fallible process: fetch bytes, fetch cover and lyrics, embed tags, then file the result. Every one of those steps can fail or be killed mid-way (`FAIL-113`).
- **Forces** — A library scanner reads the music folder continuously; it must never see a partial, untagged or mis-named file. The final library filename depends on resolved tags, which do not exist until the file is fully tagged.
- **Decision** — All work happens in a staging area (`in-progress/`) *beside* the data dir, not in the music folder; a finished file is delivered into a separate `completed/` mirror at its final library-relative path, and only then moved into the library (`MOD-01`).
- **Status** — observed.
- **Consequences** — The scanner can never race a partial write; recovery at startup becomes possible by draining `in-progress/` and delivering `completed/` leftovers. Cost: the staging area needs space on the same filesystem as the library for the fast path (see `DESIGN-11`), and startup must run a recovery pass (`CALL-02`).

### DESIGN-02 — Three separate holds on the queue

- **Context** — Downloads must be stoppable for three unrelated reasons: the user hits Pause; a maintenance task wants every slot (Focus); the disk is about to fill.
- **Forces** — These reasons overlap in time and have different scopes: the user pause stops ordinary and maintenance jobs alike; Focus stops ordinary jobs but *not* a maintenance job (it is the reason Focus exists); the disk guard pauses everything.
- **Decision** — Model the holds as separate flags/levels rather than one "paused" boolean: a user pause flag, a Focus lock with its running/total counts, and a memory level (`Normal`/`Careful`/`Hold`). A job waits only on the holds that apply to it (`MOD-02`).
- **Status** — observed.
- **Consequences** — A maintenance job keeps running under Focus; independence means a release of one hold does not lift another (the queue stays paused until *all* applicable holds clear). Cost: more state to reason about, and the drained-callback must fire exactly once per true drain (`DESIGN-06`).

### DESIGN-03 — The slot is taken before the wait

- **Context** — A job must hold a concurrency slot while it runs, and it must also wait while the queue is held.
- **Forces** — If a job waited for the pause to lift *before* taking a slot, a burst of resumed jobs would all wake at once and pile onto the pool; taking a slot first throttles arrival.
- **Decision** — Acquire the slot from the pool **first**, then wait for the pause gate, then mark the job running (`MOD-06` `execute`; `queue.rs:371` before `queue.rs:388`). Holding a slot during the paused wait is deliberate.
- **Status** — observed.
- **Consequences** — At most `parallel` jobs are ever past the gate at once, and a paused queue holds no more than its slot budget in waiting tasks. Cost: while paused, slots are occupied by tasks that have not started — the queue is "full" of waiters, which is intended.

### DESIGN-04 — Epoch guard on pool rebuild

- **Context** — "Parallel downloads" and the dedicated maintenance slots are settings a user can change while downloads run.
- **Forces** — The pool is a set of semaphores; rebuilding it invalidates permits already handed out. A waiter that captured a permit from the *old* pool must not run under stale limits.
- **Decision** — Tag the pool with an `epoch`; rebuild replaces the semaphores and bumps the epoch. `acquire` snapshots the epoch, waits for a permit, and if the epoch changed underneath it, **discards the permit and retries** against the new pool (`MOD-03`).
- **Status** — observed.
- **Consequences** — A settings change takes effect for waiting jobs without a restart and without over-admitting concurrency. Cost: a possible extra wait/retry on the changing reload; the guard is the reason the queue can safely hot-apply a slot change.

### DESIGN-05 — The disk guard decides, the caller acts

- **Context** — Free space must be watched and the queue paused before the disk fills.
- **Forces** — The decision ("are we low?") and the action (pause/resume the queue, announce it) have different owners: the guard is pure policy over a reading; the queue owns the switches; the loop owns the timing.
- **Decision** — `DiskGuard::decide` returns a `Decision` (`Nothing`/`Pause`/`Repause`/`Warn`/`Resume`) and holds only hysteresis memory; the scheduled loop (`MOD-11`) translates the decision into `queue.pause()`/`queue.resume()` and a broadcast (`MOD-04`).
- **Status** — observed.
- **Consequences** — The guard is trivially testable (a reading in, a decision out) and reusable; the loop stays thin. Cost: the "admin took over" interaction (manual pause/resume wins until space recovers, `FAIL-104`) is tracked as memory inside the guard, so the guard is not purely stateless.

### DESIGN-06 — The drain callback

- **Context** — When a *paused* queue finally empties, its state changed to `Paused` for a reason the user must see.
- **Forces** — Emptying is observed inside the pause primitive; announcing it needs the WS hub, which the primitive must not know about.
- **Decision** — The pause primitive exposes `set_on_drained(cb)`; the server wires a closure that broadcasts the queue state (`MOD-12` `state.rs:184`; fired at `pause.rs:432`). The callback fires once per true drain (`MOD-02`).
- **Status** — observed.
- **Consequences** — The primitive stays free of the web layer while the server still gets the event. Cost: a reference cycle (closure → hub/queue) that lives only as long as the queue — acceptable for a process-lifetime singleton.

### DESIGN-07 — The `JobRunner` boundary

- **Context** — The queue mechanics (slots, pause, persistence, slots) are reusable; the actual "turn a song into a file" work needs the web, matching, tagging and library layers.
- **Forces** — The download crate must not depend on the server, the sources matcher or the tagger; yet the queue must invoke that work.
- **Decision** — Define a `JobRunner` trait; `execute` calls `runner.run` through `Arc<dyn JobRunner>` (`CALL-13`). The concrete `DownloadRunner` lives in the server and is injected at construction (`MOD-12`).
- **Status** — observed.
- **Consequences** — The queue is a dependency-inverted engine; the crate owns scheduling, the server owns work. Cost: an async trait-object hop and a `Box::pin` future per job.

### DESIGN-08 — The `Acquire` boundary

- **Context** — Acquisition is yt-dlp today, but the queue must not be bound to one tool (SoundCloud, slskd, Deemix are its own capability, `RG-STEP-10`).
- **Forces** — A runner needs "give me an audio file for this request"; the *how* (which binary, which flags) is an implementation detail.
- **Decision** — A second trait boundary, `Acquire` (`acquire`), sits between the runner and yt-dlp (`CALL-14`); the concrete `YtDlpDriver` implements it.
- **Status** — observed.
- **Consequences** — A new provider is a new `Acquire`; the runner and queue are unchanged. Cost: the request/response types (`AcquireRequest`, `Acquired`) must be broad enough for every provider.

### DESIGN-09 — A pluggable progress sink

- **Context** — Progress must be pushed to clients (`RULE-12`), but the download crate must not know about WS connections or routing.
- **Forces** — Many emit sites (queue, runner), one delivery mechanism (the hub), a crate boundary between them.
- **Decision** — `ProgressBus` holds an `RwLock<Arc<dyn ProgressSink>>`; emit sites call `publish`; the server installs `JobProgressSink`, which fans a `ProgressEvent` out to the job's waiters and admins (`MOD-05` → `MOD-10`, `CALL-12`/`CALL-25`).
- **Status** — observed.
- **Consequences** — Noop by default (a bus with no sink drops reports), swappable at runtime via `set_sink`. Cost: an event's visibility depends entirely on the sink's `user_ids` gating; an empty list means broadcast.

### DESIGN-10 — Staggered ramp after a resume

- **Context** — Restoring a saved queue, or resuming after a pause, can wake every pending job at once.
- **Forces** — A burst of simultaneous downloads hammers the source, the disk and rate limits; the pool already caps *concurrency*, but not the rate of *arrivals*.
- **Decision** — After a resume/stagger, open a short ramp window (`MIN_RAMP_SECONDS`); while it is open, `wait_for_start` serialises starts through a fair lock and spaces successive starts by `START_INTERVAL` (`MOD-02`; restore calls `stagger`, `CALL-04`).
- **Status** — observed.
- **Consequences** — The first wave ramps in instead of stampeding; steady state is unaffected once the window closes. Cost: a resumed queue reaches full concurrency slightly slower, by design.

### DESIGN-11 — Atomic delivery: rename, else hidden-name copy

- **Context** — The final move into the library must never leave a visible partial file, but staging and the library may sit on different filesystems.
- **Forces** — Same-filesystem `rename` is atomic; a cross-filesystem move is a copy + unlink, which is *not* atomic and can be interrupted.
- **Decision** — `move_into_place` first tries `rename`; if that fails (cross-device), it copies to a hidden sibling name (`.<name>.downtify-moving`) and then `rename`s the hidden file into place, so the library only ever sees the complete name (`MOD-01`).
- **Status** — observed.
- **Consequences** — The scanner sees either nothing or a complete file; an interrupted cross-device move leaves only a hidden `.downtify-moving` file, swept by recovery. Cost: a cross-device delivery briefly consumes space for both copies and requires the hidden-name convention.

---

## Controlled pseudocode

Each block is **not source**: language-neutral and behaviour-level, describing the algorithm so it can be reproduced without the original file.

### PSEUDO-01 — Acquire a slot across a pool rebuild

- **not source**.
- **Serves** — `MOD-03` (slots); used by `MOD-06` `execute`.
- **Evidence** — `slots.rs` (observed); `DESIGN-03`, `DESIGN-04`, `FAIL-103`.
- **Invariant** — concurrency never exceeds the configured count; a permit from a superseded pool is never used.

```text
function acquire(kind):                      # kind = ordinary | maintenance
  repeat:
    epoch ← current epoch
    pool  ← focused() ? focus_pool
                     : (kind is maintenance ? maintenance_pool : shared_pool)
    permit ← pool.acquire()                  # may wait
    if epoch == current epoch:
       return Slot(permit)                   # permit is valid for this pool
    # else: the pool was rebuilt while we waited; drop permit and retry
```

### PSEUDO-02 — Wait for a start under the ramp

- **not source**.
- **Serves** — `MOD-02` (pause); drives `MOD-06` `execute`.
- **Evidence** — `pause.rs` (observed); `RULE-11`, `DESIGN-10`, `FAIL-103`.
- **Invariant** — no start occurs while any applicable hold is set; during the ramp, successive starts are spaced.

```text
function wait_for_start(kind):               # kind = ordinary | maintenance
  wait until not(blocked(kind)):             # blocked = user pause, or Focus for ordinary
      await hold_cleared
  lock start_lock                            # fair: FIFO across waiters
  try:
    if ramp window is open:
       now ← clock()
       delay ← max(0, next_start − now)
       if delay > 0: sleep(delay)
       next_start ← clock() + START_INTERVAL
  finally:
    unlock start_lock

# resume(): set paused=false; resumed_at=now; ramp_until=now+MIN_RAMP_SECONDS;
#           next_start=resumed_at; notify all waiters.
```

### PSEUDO-03 — Disk guard decision with hysteresis

- **not source**.
- **Serves** — `MOD-04` (disk_guard); driven by `MOD-11`; acts on `MOD-06`.
- **Evidence** — `disk_guard.rs` (observed); `FAIL-104`, `OPS-06`.
- **Invariant** — pause below the limit, resume only after every watched folder reaches `limit + margin`; a manual action wins until space recovers.

```text
function decide(readings):                   # limit = min_free_gb (0 = off)
  if limit == 0: return NOTHING
  low ← lowest(free over watched folders)
  if admin_took_over and low >= limit + MARGIN: admin_took_over ← false
  if admin_took_over: return NOTHING
  if holding:
     if low >= limit + MARGIN:
        holding ← false; warned ← false
        return RESUME
     if not warned:
        warned ← true
        return WARN                          # already paused: announce, don't re-pause
     return NOTHING
  else:
     if low < limit:
        holding ← true
        return PAUSE
     return NOTHING
```

### PSEUDO-04 — Deliver a finished file atomically

- **not source**.
- **Serves** — `MOD-01` (staging); called by `MOD-09`/`MOD-06` delivery.
- **Evidence** — `staging.rs` (observed); `FAIL-113`, `DESIGN-11`.
- **Invariant** — the library path is never a partial file.

```text
function move_into_place(src, dest):
  ensure parent(dest) exists
  try:
    rename(src, dest)                        # same filesystem: atomic
    return
  catch cross_device:
    hidden ← parent(dest) / ("." + name(dest) + MOVING_SUFFIX)
    copy(src, hidden)                        # visible name not yet taken
    rename(hidden, dest)                     # atomic publish
    remove(src)
```

### PSEUDO-05 — Run one job, holding its slot through the wait

- **not source**.
- **Serves** — `MOD-06` (queue) `execute`; invokes `MOD-02`, `MOD-03`, `MOD-05`, `MOD-07`.
- **Evidence** — `queue.rs:366-449` (observed); `DESIGN-03`, `FAIL-101`, `FAIL-103`.
- **Invariant** — a slot is held before the paused wait; one `song_id` never runs twice; every terminal outcome is recorded and the slot released.

```text
function execute(job):
  slot ← pool.acquire(kind(job))             # taken BEFORE the wait (DESIGN-03)
  pause.wait_for_start(kind(job))
  marker ← pause.running(kind(job))          # Counter; released on drop
  progress.publish(QUEUED → DOWNLOADING)
  try:
    outcome ← runner.run(job)                # dynamic: Arc<dyn JobRunner>
    if outcome in {COMPLETED, SKIPPED}:
       queue.remove_pending(job)
       progress.publish(DONE)
    else:                                    # FAILED
       record_failure(job, outcome.reason)   # persist for Retry
       queue.remove_pending(job)
  finally:
    release marker; release slot             # drop order frees both
```

---

## Coverage

Designs: `DESIGN-01`–`DESIGN-11`, all **observed** (none intended-only or proposed in this slice). Pseudocode: `PSEUDO-01`–`PSEUDO-05`, covering the five non-obvious orderings/guards of the pipeline (pool rebuild, ramp, hysteresis, atomic delivery, slot-before-wait). No design maps to zero modules; no module dossier cites a design not defined here.
