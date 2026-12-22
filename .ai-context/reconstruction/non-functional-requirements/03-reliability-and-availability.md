# Reliability and Availability

> **Purpose.** The reliability posture a rebuild must reproduce: a **single
> process** with no separate worker/queue/scheduler sidecar; a failure that
> **degrades one capability, never the whole server**; a **non-fatal, resumable
> startup** that keeps optional capabilities from blocking the server; **background
> loops that isolate their own failures**; and the one deliberate **fail-closed**
> boundary (irreversible deletion). This file also states, honestly, **what is NOT
> guaranteed** — in particular that **no automatic restart of a completed/crashed
> loop task was found**.
>
> **Capability layer:** the server stays up and serves everything it can when one
> capability is broken; interrupted work resumes on the next start. **Technology
> record:** the FastAPI/uvicorn single process, the startup lifespan ordering, the
> SQLite-always-healthy vs PostgreSQL-503 health rule, and the loop tasks tracked
> for an ordered shutdown.
>
> Parent: `../non-functional-requirements.md`. Cross-links:
> `../failure-behavior.md` (`FAIL-*`, degradation model),
> `../operational-requirements.md` (`OPS-*`, loop cadences, health, shutdown),
> `../deployment-architecture.md` (`DEP-17`…`DEP-19` startup/shutdown, `DEP-21`
> health). Evidence: `downtify/web/app.py`, `downtify/services/state.py`,
> `downtify/core/db/runtime.py`, `downtify/auth/traffic.py`.

## Scope

In scope: process model, capability isolation, startup resumability, loop failure
isolation, the fail-closed boundary, the database-failure health semantics, and the
ordered shutdown. Out of scope: the *per-failure* records (outcome/recovery for
each capability — see `failure-behavior/`) and the loop cadences themselves (see
`../operational-requirements/01-background-loops-and-cadences.md`). Those are
cited, not restated.

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `NFR-19` | A single process (no separate worker/queue/scheduler sidecar) | below |
| `NFR-20` | A failure degrades one capability, never the server | below |
| `NFR-21` | Non-fatal, resumable startup | below |
| `NFR-22` | Background-loop failure isolation | below |
| `NFR-23` | Only the irreversible path (deletion) fails closed | below |
| `NFR-24` | Database-failure health semantics (SQLite healthy / PG 503) | below |
| `NFR-25` | What is NOT guaranteed: no automatic loop restart found | below |
| `NFR-26` | Ordered, bounded shutdown | below |

`NFR-19`…`NFR-26` are new ids allocated by this expansion. (observed) Evidence:
this table.

## Body

### Capability layer

Reliability here means **containment, not restart orchestration**: the system is
built so that a broken capability cannot take down the server, an interrupted
operation resumes on the next start, and an irreversible operation refuses rather
than guesses. A rebuild MUST preserve those containment guarantees; it MUST NOT
assume a supervisor restarts crashed internal tasks (none was found).

### Technology record

**Single process — `NFR-19`.** The service is one process (FastAPI on uvicorn).
There is **no separate worker, queue process, scheduler or reverse proxy**; the
background loops run in-process as tasks. (observed) Evidence:
`../integration-contracts.md` (topology note), `downtify/web/app.py` lifespan.
The heavy-job coordinator "never runs a job itself"; it only starts a caller's
start function when a slot is free. (observed) Evidence:
`downtify/maintenance/coordinator.py:1-11`.

**Fail one capability, never the server — `NFR-20`.** The documented degradation
model is: *a failure degrades one capability, never the server, and nothing is
silently lost* — an optional provider's absence falls back to a built-in default,
an interrupted operation resumes on the next start, and the only irreversible path
(permanent music deletion) fails closed. (documented, from the failure model)
Evidence: `../failure-behavior.md:26-32` (degradation model; `FAIL-001`…`FAIL-005`).

**Non-fatal, resumable startup — `NFR-21`.** Startup keeps optional capabilities
from blocking the server, and interrupted work resumes on restart. The
coordinator's saved line is reloaded at startup so a run that was running goes back
to the front of the queue. (observed / documented) Evidence:
`downtify/maintenance/coordinator.py:256-320`;
`../deployment-architecture/04-startup-and-shutdown-sequence.md` (`DEP-17`…`DEP-19`);
`../failure-behavior/05-startup-and-database-failures.md` (`FAIL-401`…`FAIL-414`).
Two deliberate hard failures exist (login disabled without OIDC; trash
misconfiguration) — see `NFR-23` and `../failure-behavior.md:54-57`.

**Background-loop failure isolation — `NFR-22`.** Each loop catches its own errors
and keeps running rather than propagating. Representative: the traffic-flush loop
runs its flush off the event loop and, on failure, logs at debug and continues
(`downtify/auth/traffic.py:151-167`); the notification dispatcher and other loops
follow the same "log and carry on" pattern. Loop cadences are catalogued in
`../operational-requirements.md` (`OPS-01`, `OPS-06`…`OPS-12`, `OPS-20`…`OPS-23`).
(observed) Evidence: `downtify/auth/traffic.py:159-167`;
`../operational-requirements/01-background-loops-and-cadences.md`.

**Fail-closed only for the irreversible path — `NFR-23`.** The only *fail-closed*
(abort-and-report) boundary is permanent deletion: an unusable trash configuration
stops the server rather than silently reverting to permanent deletion, and trash
operations use stable, private failure codes that never expose private paths;
delete/restore collisions are reported, never overwritten. Disabling local login
without an OIDC provider also aborts startup by design. (observed) Evidence:
`../operational-requirements/04-backups-and-maintenance.md` `OPS-28`;
`../failure-behavior.md:54-57`.

**Database-failure health semantics — `NFR-24`.** `/api/health` reports non-OK
**only when PostgreSQL is unreachable**; **SQLite is always healthy** (a local file
cannot be "unreachable"). A server started in SQLite mode while a
`MIGRATED_TO_POSTGRES` marker exists logs a warning that the SQLite files are
stale. (observed) Evidence:
`../deployment-architecture/05-database-backends-and-topology.md` `DEP-21`/`DEP-23`;
`downtify/core/db/runtime.py:66-79`; `../failure-behavior/05-startup-and-database-failures.md`.

**What is NOT guaranteed — `NFR-25`.** **No automatic restart of a completed or
crashed background loop task was found.** The loops are supervised only in the
sense that a failing iteration logs and continues; whether a loop whose coroutine
*returns* (rather than raises) is ever re-spawned is **unknown**. Likewise the
notification-event durability across restart is `unknown`. A rebuild MUST NOT
assume a crashed loop auto-restarts. (unknown) Evidence:
`../failure-behavior/01-failure-model-and-degradation.md` Q-1;
`../operational-requirements.md` Q-OPS-32.

**Ordered, bounded shutdown — `NFR-26`.** Shutdown is ordered and bounded: spawned
tasks are tracked and cancelled/awaited, and side effects flush once more (the
traffic counters flush on shutdown, in addition to the periodic flush). The
catalog-fold worker is released on shutdown. (observed / documented) Evidence:
`../operational-requirements/06-discovery-and-shutdown.md` (`OPS-31`…`OPS-33`);
`downtify/services/state.py:419-557`; `downtify/auth/traffic.py:151-167`;
`docs/catalog-performance.md:12`.

## Compatibility & deviations

- **Degrade-to-built-in is a hard requirement.** A rebuild MUST NOT turn an
  optional provider's absence into a server failure; the documented rule is
  fall-back-to-default. (documented) Evidence: `../failure-behavior.md:26-32`.
- **Two deliberate hard failures stay hard.** Login-without-OIDC and
  trash-misconfiguration abort by design; a rebuild MUST keep these as
  fail-closed, not convert them to warnings. (observed) Evidence:
  `../failure-behavior.md:54-57`, `../operational-requirements/04-backups-and-maintenance.md` `OPS-28`.
- **Health is backend-specific.** The "SQLite always healthy / PG 503" rule is a
  contract to preserve; it is not a generic "the DB is down" check. (observed)
  Evidence: `NFR-24`.
- **Supervision gap is explicit.** The absence of loop auto-restart is recorded as
  a *finding*, not a defect to invent a fix for. (unknown) Evidence: `NFR-25`.

## Open questions

- **Q-NFR-12** — Does a background loop whose coroutine returns (not raises) get
  re-spawned anywhere? No such supervisor was found. Class: **unknown**. Evidence:
  `../failure-behavior/01-failure-model-and-degradation.md` Q-1.
- **Q-NFR-13** — Notification event durability across a restart (are queued
  notifications replayed?) was not traced. Class: **unknown**. Evidence:
  `../failure-behavior.md:73-74`.
- **Q-NFR-14** — Under PostgreSQL, is "unreachable" the only health-degrading
  condition, or can a stalled pool also degrade health? Behaviour was read
  statically. Class: **unknown**. Evidence: `downtify/core/db/runtime.py:66-79`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `../failure-behavior.md:26-32,54-57` | degradation model, deliberate hard failures |
| `../operational-requirements/04-backups-and-maintenance.md` `OPS-05`/`OPS-28` | heavy-job line, fail-closed deletion |
| `../operational-requirements/06-discovery-and-shutdown.md` | ordered bounded shutdown |
| `../deployment-architecture/05-database-backends-and-topology.md` `DEP-21`/`DEP-23` | health + markers |
| `downtify/maintenance/coordinator.py:1-11,256-320` | coordinator never self-runs; resumable line |
| `downtify/auth/traffic.py:151-167` | loop failure isolation; shutdown flush |
| `downtify/core/db/runtime.py:66-79` | PG-unreachable health semantics |
| `downtify/services/state.py:419-557` | task tracking and shutdown |
| `docs/catalog-performance.md:12` | worker released on shutdown |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
