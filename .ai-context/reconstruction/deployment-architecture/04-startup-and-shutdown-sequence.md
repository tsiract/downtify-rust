# Startup and Shutdown Sequence

> The load-bearing order in which the service becomes ready and stops.
> **Capability layer:** the API answers only after every pre-serve startup step
> completes, and a restart must resume interrupted downloads, upgrades and
> sweeps rather than corrupt them. **Technology record:** the ordered steps in
> the FastAPI lifespan and the reverse-order shutdown.
> Evidence: `downtify/web/app.py:637-881`.

## Scope

Covers the ready-gated startup ordering, the shutdown ordering, and the
idempotent/resumable restart guarantee. It does **not** cover the individual
background loops' cadences (see `operational-requirements.md`) or what each loop
does beyond its startup position.

## Body

### Capability layer

The page answers only after every step before the app's internal `yield`
completes, so the startup order is part of the contract. A restart in the middle
of a download, an upgrade or a monitor sweep must **resume**, not corrupt.
Evidence: `downtify/web/app.py:642-870`.

### Technology record — startup sequence

The page answers only after every step before the app's internal `yield`
completes, so the startup order is part of the contract. Evidence:
`downtify/web/app.py:642-870`.

1. Create `/downloads` and `/data`. Warn if a `MIGRATED_TO_SQLITE` marker exists.
   Evidence: `downtify/web/app.py:638-640`.
2. Record startup timings; start the library catalog worker; bind the event loop.
   Evidence: `downtify/web/app.py:645-648`.
3. Create the **download semaphore** (clamped parallel downloads) and the
   **maintenance semaphore** (memory budget). Evidence: `downtify/web/app.py:649-656`.
4. Open the monitor database and the library stores; seed the reconcile log
   **before** the sweep starts. Evidence: `downtify/web/app.py:657-670`.
5. Spawn background loops (trash watcher, discovery cleanup, Spotify cache,
   companion, monitor, cookie refresh, traffic flush, reconcile, update check,
   yt-dlp update, usage snapshot, disk guard, maintenance, artist-art sharpen,
   backup schedule, notifications, ratings schedule, YouTube upgrade nightly).
   Evidence: `downtify/web/app.py:671-826`.
6. Ownership backfill (first-run migration of existing files to the migration
   user); failure is logged and retried next start, not fatal.
   Evidence: `downtify/web/app.py:684-690`.
7. Warm the library listing on a daemon **thread** (not the event loop).
   Evidence: `downtify/web/app.py:691-695`.
8. Optional mDNS announcement when discovery is enabled and identity exists.
   Evidence: `downtify/web/app.py:827-837`.
9. Rewrite the liked-songs playlist file if it is missing.
   Evidence: `downtify/web/app.py:840-844`.
10. **Resume interrupted work** in order: library upgrade (skipped in
    library-only mode), download queue, then YouTube upgrade — each independent
    and non-fatal on failure. Evidence: `downtify/web/app.py:846-869`.
11. Log "ready". Evidence: `downtify/web/app.py:870`.

### Technology record — shutdown

On lifespan exit the app clears the maintenance coordinator and gate, stops the
mDNS announcer, shuts down spawned resources, then closes the database runtime.
Evidence: `downtify/web/app.py:872-881`.

### DEP records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `DEP-17` | Startup is ready-gated: the API answers only after all pre-`yield` steps complete, in the order above. | observed | `downtify/web/app.py:642-870` |
| `DEP-18` | Shutdown is ordered: clear maintenance coordinator/gate → stop mDNS → shut down spawned resources (incl. WebSockets) → close the database runtime. | observed | `downtify/web/app.py:872-881`, `operational-requirements.md` OPS-17 |
| `DEP-19` | Startup is idempotent and resumable: a restart mid-download, mid-upgrade or mid-sweep resumes; ordering (reconcile log before sweep; queue before YouTube upgrade) is semantic, not cosmetic. | observed + requirement | `downtify/web/app.py:663,846-869` |

### Rebuild requirement

Startup must be *idempotent and resumable*. A restart mid-download, mid-upgrade,
or mid-monitor-sweep must resume, not corrupt. The ordering above (reconcile log
before sweep; queue before YouTube upgrade) is semantic, not cosmetic.
Evidence: `downtify/web/app.py:663,846-869`.

## Compatibility & deviations

- **Rebuild requirement:** reproduce the ready-gate and the semantic ordering;
  keep each resume step independent and non-fatal, and keep the reverse-order
  shutdown. Evidence: `downtify/web/app.py:642-881`,
  `operational-requirements.md` OPS-02, OPS-17.
- In-process restart (a new port applies on restart; Settings can request an
  immediate in-process restart so the PID is unchanged) is a related mechanic;
  see `06-networking-health-and-discovery.md` and
  `operational-requirements.md` OPS-14.

## Open questions

- `Q-10` — Supervision/restart policy for a crashed background loop (the spawn
  helper was seen; restart semantics were not fully traced). Class: unknown.
  Evidence: `operational-requirements.md` Unknowns.
- `Q-11` — Exact timeout budget for the pre-`yield` step ("startup timings" are
  recorded but the overall ceiling was not traced). Class: unknown.
  Evidence: `downtify/web/app.py:645`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `downtify/web/app.py:637-640` | dirs created + SQLite-marker warning |
| `downtify/web/app.py:642-648` | lifespan open, timings, catalog worker, loop |
| `downtify/web/app.py:649-670` | semaphores, monitor/library stores, reconcile log seed |
| `downtify/web/app.py:671-826` | background loop spawn set |
| `downtify/web/app.py:684-695` | ownership backfill + listing warm thread |
| `downtify/web/app.py:827-844` | mDNS announce + liked-songs file |
| `downtify/web/app.py:846-870` | resume order + ready log |
| `downtify/web/app.py:872-881` | shutdown order |
| `operational-requirements.md` OPS-02/17 | ready-gate + graceful shutdown |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
