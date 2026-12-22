# Performance and Benchmarks

> **Purpose.** What a rebuild must know about how Downtify's performance is
> *exercised and checked*: which operations are benchmarked (and why those are the
> hot paths), how the benchmarks are run, what each one **asserts** versus merely
> **measures**, and the honest caveats. It also records the single most important
> non-functional fact about this system: **no CI wall-clock timing threshold
> exists** — the benchmarks are relative/diagnostic, not budgets to meet.
>
> **Capability layer:** the performance-critical operations are the ones that run
> per track (name/title matching) and per whole library (folding an external
> library onto downloads, building/reading M3U), so a rebuild must keep those
> operations behaviour-identical and re-check their cost on a representative
> fixture. **Technology record:** CodSpeed via `pytest-codspeed`, the standalone
> offline Python benchmarks, and the opt-in Node/vitest client experiment.
>
> Parent: `../non-functional-requirements.md`. Cross-links:
> `../operational-requirements.md` (`OPS-*` cadence), `../deployment-architecture.md`
> (`DEP-*`). Evidence: `tests/benchmarks/`, `benchmarks/`,
> `frontend/benchmarks/`, `docs/catalog-performance.md`, `docs/queue-performance.md`,
> `pyproject.toml`, `Makefile`.

## Scope

In scope: the benchmarked operations, their inputs, the runners, the assertions
each makes, and the caveats. Out of scope: the *functional* correctness of those
operations (see `functional-capabilities.md`) and the cadence of the background
loops that drive them (`../operational-requirements.md` `OPS-*`). The catalog-fold
worker *responsibility* is stated at the capability level here; its process
mechanics belong with the operational records.

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `NFR-01` | Library-wide operations are benchmarked (fold, M3U build/read) | below |
| `NFR-02` | Name/title matching helpers are a per-track hot path, benchmarked | below |
| `NFR-03` | The library benchmark asserts exact partition/content invariants | below |
| `NFR-04` | The catalog-fold benchmark asserts identical results vs a baseline commit | below |
| `NFR-05` | The client queue-sync timing experiment is opt-in and asserts final-state/notification invariants | below |
| `NFR-06` | No CI wall-clock timing threshold exists | below |
| `NFR-07` | How the benchmarks are run (runners) | below |
| `NFR-08` | Caveats: timings exclude network/DOM; cold-start cost remains | below |

`NFR-01`…`NFR-08` are new ids allocated by this expansion. (observed) Evidence:
this table.

## Body

### Capability layer

The performance-critical operations are those in the **per-track** path and the
**whole-library** path. The per-track path (name and title matching helpers) runs
on **every track of a playlist or library listing**, so it is the operation whose
cost matters most as a library grows. (observed) Evidence:
`tests/benchmarks/test_bench_text_matching.py:1-6`. The whole-library path folds
external library folders onto downloads and reads/writes M3U playlists — an
operation over the whole library, done whenever the listing is (re)built.
(observed) Evidence: `tests/benchmarks/test_bench_library.py:1-5`. A rebuild MUST
keep these operations behaviour-identical and re-measure them on a representative
fixture; it MUST NOT assume a numeric latency budget, because none is recorded.

### Technology record

**CodSpeed benchmarks (hot paths) — `NFR-01`, `NFR-02`.** Two `pytest` modules
under `tests/benchmarks/` mark their tests with `pytest.mark.benchmark`, which is
what the CodSpeed plugin (`pytest-codspeed`, a dev dependency) instruments.
(observed) Evidence: `tests/benchmarks/test_bench_library.py:57,64,88,106`,
`tests/benchmarks/test_bench_text_matching.py:81,88,96,104,111,122`,
`pyproject.toml:30`.

- **Library-wide operations** benchmarked: partitioning external entries against
  owned entries (folding), computing each entry's song identity, building M3U
  content, and reading M3U entries. Inputs are **synthetic and built offline** —
  "nothing reads a user's music." (observed) Evidence:
  `tests/benchmarks/test_bench_library.py:1-5,18-54,88-110`.
- **Per-track matching helpers** benchmarked: file-name / playlist-name
  sanitisation, title/file name keys, artist splitting and various-artists / act
  detection, YouTube-probe title matching, remote-text acceptability (with mix
  suffix stripping), and Spotify track-id normalisation — each over a batch of
  realistic, synthetic inputs (no network, no user data). (observed) Evidence:
  `tests/benchmarks/test_bench_text_matching.py:12-125`.

**What the library benchmark *asserts* — `NFR-03`.** Besides timing, it asserts
the exact partition result: 400 owned entries stay owned, and the 200 external
entries split into kept + skipped summing to 200; the M3U content starts with
`#EXTM3U` and keeps every entry, and the read-back row count equals the written
count. So the fixture's size (400 owned + 200 external) and the invariants are
fixed in the test. (observed) Evidence:
`tests/benchmarks/test_bench_library.py:52-54,57-61,88-110`.

**Catalog-fold benchmark — `NFR-04`.** A standalone offline script
(`benchmarks/catalog_fold.py`) benchmarks the catalog partition over generated
artist names and track counters; it loads the **baseline** pure functions from a
pinned public Git commit (default ref
`6d7bebf00d7e41c011645b9ebe1de004c9e31e74`), runs both the baseline and the current
function over the same entries, and **asserts the complete partition results are
identical** (`assert ... == ..., 'Behavior changed'`). It prints a JSON summary
(entries, external count, seconds and speedup) — the speedup is *reported*, not
asserted. `--external` (default 4000) sets the fixture size; `--baseline-ref`
selects another locally available baseline. (observed) Evidence:
`benchmarks/catalog_fold.py:15-21,26-49,52-96`; `docs/catalog-performance.md:20-31`.

**Client queue-sync timing experiment — `NFR-05`.** A Node/vitest test
(`frontend/benchmarks/queue-sync.test.js`) loads the baseline queue module via
`git show` (no network fetch), loads the current module, and compares the two for
250, 2 000 and 10 000 generated jobs. It **asserts** two things: the final states
are equal (`expect(current.final).toEqual(old.final)`) and an unchanged snapshot
produces **zero** queue-version notifications
(`expect(current.timing.unchanged_notifications).toBe(0)`). Initial population,
medians of three unchanged snapshots, and medians of three snapshots changing 10 %
of rows are *reported*, not thresholded. The whole describe block is skipped unless
`DOWNTIFY_QUEUE_BENCHMARK=1`. (observed) Evidence:
`frontend/benchmarks/queue-sync.test.js:1,55-92,94-142`; `docs/queue-performance.md:1-5,23-29`.

**No timing threshold anywhere — `NFR-06`.** The frontend file is explicitly an
"Opt-in timing experiment, not a wall-clock assertion in CI"
(`frontend/benchmarks/queue-sync.test.js:1`), and `docs/queue-performance.md` states
the timings "are diagnostic measurements, not timing thresholds in CI". No Python
benchmark asserts a duration either. **A rebuild MUST NOT assume a numeric latency
NFR exists.** (observed) Evidence: `frontend/benchmarks/queue-sync.test.js:1`,
`docs/queue-performance.md:29`.

**How the benchmarks are run — `NFR-07`.** The Python tests live under
`tests/` (`testpaths = ["tests"]`, `asyncio_mode = 'auto'`); the Makefile `test`
target runs `uv run pytest -x -s -v --cov=downtify` — i.e. the `benchmark`-marked
tests execute under the normal pytest run, and **no separate benchmark Make
target exists**. The `benchmark` marker is used in the test files but is *not*
declared under `[tool.pytest.ini_options]` (no `markers = [...]`), so it is an
undeclared marker today. The standalone scripts are invoked directly (e.g.
`python benchmarks/catalog_fold.py --repo .`, and the contention/scale scripts
document `uv run --frozen python benchmarks/...`). The frontend experiment is run
with `DOWNTIFY_QUEUE_BENCHMARK=1 npm test -- benchmarks/queue-sync.test.js`. The
exact CI wiring (`--codspeed` or not) was not read — see Q-NFR-4. (observed, except
the CI wiring: unknown) Evidence: `pyproject.toml:30,35-37`, `Makefile:39-42`,
`tests/benchmarks/test_bench_library.py:57`,
`docs/catalog-performance.md:23-25`, `docs/queue-performance.md:9-13,23`,
`benchmarks/migrate_scale.py:13-14`.

**Caveats (`NFR-08`).**
- The client timings **exclude provider/network latency and browser DOM
  rendering**, and result comparison / initialisation sit outside the repeated
  timing samples. (observed) Evidence: `docs/queue-performance.md:25-29`;
  `frontend/benchmarks/queue-sync.test.js:63,73-81`.
- The catalog-fold benchmark measures **catalog calculation, not provider or
  network speed**, and its timings depend on CPU and Python version.
  (documented) Evidence: `docs/catalog-performance.md:30-31`.
- **Cold-start cost remains.** A cold library still has to build its first
  listing; the worker-process isolation "does not remove that initial work".
  The size of that cost is unmeasured here. (documented; magnitude `unknown`)
  Evidence: `docs/catalog-performance.md:18`.
- Because the measured fixtures are synthetic (≤ a few thousand entries), they do
  **not** establish behaviour at very large libraries; the migration rehearsal
  (see `04-scalability.md`) is the only large-N rehearsal found. (inferred)
  Evidence: `tests/benchmarks/test_bench_library.py:54`,
  `benchmarks/catalog_fold.py:17-18`, `benchmarks/migrate_scale.py:747-752`.

**Catalog-fold worker responsibility (capability layer).** During the web app's
lifespan a **single spawned worker process** computes the pure folded listing;
only plain listing rows cross the boundary (the worker never receives SQLite
stores, credentials or filesystem writers); **one submission at a time** bounds
queued work; standalone library calls stay synchronous; the app releases the
worker on shutdown; listing writers serialize their read/modify/publish cycle
while UI requests keep reading the last cached snapshot; a **failed calculation
leaves the previous snapshot available**. (documented) Evidence:
`docs/catalog-performance.md:8-18`. The exact process/transport is not restated
here (see `../operational-requirements.md`).

**Queue-sync responsibility (capability layer).** Queue synchronisation indexes
items by the same identity the server uses — **song id, falling back to URL** — so
applying a snapshot is a linear lookup rather than a search per row; changed
batches and WebSocket messages publish **one queue version**, unchanged snapshots
publish none. This is an **internal** optimisation: endpoints, response shapes,
polling cadence, provider order and download settings are unchanged, and it does
not make a provider transfer or an audio conversion faster. (documented) Evidence:
`docs/queue-performance.md:1-5`.

## Compatibility & deviations

- **Relative, not absolute.** Every benchmark is either a behaviour-parity check
  (catalog fold, client queue sync) or a monitored trend (CodSpeed); none defines
  a pass/fail duration. A rebuild MUST keep the parity assertions and MAY keep the
  trend measurement, but MUST NOT invent a threshold the original did not have.
  (observed) Evidence: `NFR-06`, `benchmarks/catalog_fold.py:84`,
  `frontend/benchmarks/queue-sync.test.js:1,124-125`.
- **Undeclared `benchmark` marker.** The marker is applied without a registered
  declaration, so the build should not rely on it being a registered marker.
  (observed) Evidence: `tests/benchmarks/`, `pyproject.toml:35-37`.
- **`docs/` timings are not code constants.** Statements such as ffmpeg running
  "50–100× faster than real time" (in `downtify/player/transcode.py:12-13`) and
  "first byte in well under a second" are design rationale, `documented`, and were
  not measured by any benchmark read here. (documented) Evidence:
  `downtify/player/transcode.py:6-14`.

## Open questions

- **Q-NFR-6** — The exact CI invocation of the CodSpeed tests (`--codspeed`, and
  whether the `benchmark` subset runs at all in CI) was not read; the
  `.github/workflows/*` files were out of scope. Class: **unknown**. Evidence:
  `index.md:129`, `pyproject.toml:30,35-37`.
- **Q-NFR-7** — Whether any consumer depends on the benchmark fixture sizes (400
  owned + 200 external; `--external 4000`) as a contract rather than a sample.
  Class: **unknown**. Evidence: `tests/benchmarks/test_bench_library.py:54`,
  `benchmarks/catalog_fold.py:17`.
- **Q-NFR-8** — The magnitude of the catalog-fold cold-start and worker-spawn cost
  is unmeasured. Class: **unknown**. Evidence: `docs/catalog-performance.md:18`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `tests/benchmarks/test_bench_library.py:1-110` | CodSpeed library benchmarks, fixture 400+200, partition/M3U asserts |
| `tests/benchmarks/test_bench_text_matching.py:1-125` | CodSpeed per-track matching hot path |
| `benchmarks/catalog_fold.py:15-96` | Offline catalog-fold parity vs baseline commit |
| `frontend/benchmarks/queue-sync.test.js:1,55-142` | Opt-in client timing experiment, final-state + notification asserts |
| `docs/catalog-performance.md:8-31` | Fold responsiveness, worker, cold-start, caveats |
| `docs/queue-performance.md:1-29` | Queue-sync indexing, internal-only, caveats |
| `pyproject.toml:30,35-37` | `pytest-codspeed` dep, pytest config (no marker decl) |
| `Makefile:39-42` | `test` target = pytest (+ frontend/docs npm tests) |
| `downtify/player/transcode.py:6-14` | `documented` (unmeasured) ffmpeg speed rationale |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
