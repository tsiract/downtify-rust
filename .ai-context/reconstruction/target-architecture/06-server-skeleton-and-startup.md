# Target Architecture 06 — Server Skeleton and Startup

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document describes the `downtify-server` binary: how the
> process starts, how the layered `axum` router is assembled (with the middleware
> order it MUST reproduce), how shared state and background loops are owned, and
> how shutdown is ordered. It mirrors the observed startup sequence, because that
> ordering is load-bearing: the page must answer only after the stores are open,
> and a restart must resume, not corrupt. The team needs the exact load-bearing
> shape before writing any handler.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-601 | Process launch: create volumes, load `.env`, resolve port, write `/tmp/downtify.port` | proposed |
| TA-602 | Router assembly and the middleware chain (order is load-bearing) | proposed |
| TA-603 | Shared state: pools, auth store, download semaphore, maintenance budget, connections | proposed |
| TA-604 | Stores open and the reconcile log is seeded before any sweep | proposed |
| TA-605 | Background loops run as tracked in-process tasks | proposed |
| TA-606 | Non-fatal startup resumptions, in order | proposed |
| TA-607 | Graceful ordered shutdown | proposed |
| TA-608 | Static SPA mount and library-audio mount | proposed |
| TA-609 | The `downtify-cli` binary and the in-process restart | proposed |
| TA-610 | WebSocket handling: ticket claim and denial close code | proposed |

## Scope

In scope: the process lifecycle, router/middleware assembly, shared state, loops,
startup resumptions, static mounts and shutdown. Out of scope: the authorization
layer internals (sub-document 07), the storage carrier (sub-document 04), the
cache carrier (sub-document 05) and the per-endpoint shapes (`api-contracts/`).

## Body

### Process launch (ta-601)

**TA-601.** The binary reproduces the load-bearing startup of the observed entry
point: create `/downloads` and `/data`; load `.env`; resolve the port
(`--port` → env → `server.json` → `8000`); write the chosen port to
`/tmp/downtify.port`; and set up logging with redaction. *Observed baseline:* the
server creates both directories at startup if missing and the port is written on
start. Evidence: `.ai-context/reconstruction/deployment-architecture.md:66-67,75-81`,
`.ai-context/reconstruction/operational-requirements.md:125-132`.

### Router assembly and middleware order (ta-602)

**TA-602.** The rebuild MUST reproduce the observed middleware chain. The observed
stack is added in this order, and a **later add wraps the ones before it** (the
last added is outermost):

| Order added | Responsibility | Notes |
| --- | --- | --- |
| 1 | Traffic counting | runs *inside* auth so it sees the resolved principal |
| 2 | Auth (resolve principal + enforce the route rule table) | sub-document 07 |
| 3 | CORS | `allow_origins=["*"]`, **`allow_credentials=False`**; exposes `Accept-Ranges, Content-Length, Content-Range, ETag, X-Downtify-Transcoded` |
| 4 | JSON ETag | conditional `304` for the five named list paths only |
| 5 | gzip | responses ≥ 1000 bytes at level 4 |

Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:67-78`.

> **Rebuild caution.** FastAPI/Starlette and tower differ in the direction a
> registration wraps, so the rebuild MUST verify the equivalent nesting
> empirically rather than assume a one-to-one mapping. The invariant to preserve
> is the *observed nesting* — gzip outermost, then ETag, then CORS, then auth, with
> traffic counting innermost and inside auth — not any particular API call order.
> Evidence: `.ai-context/reconstruction/target-architecture.md:88-92` (pre-expansion §4.2).

Routers are registered in ordered groups, **first match wins** where two routes
can match the same request; the radio router is included first and the library
file router last. The rebuild MUST preserve route ordering semantics, or a route
can be shadowed. Evidence:
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:80-84`.

### Shared state (ta-603)

**TA-603.** Before serving, the binary constructs shared state: the database
pools, the auth store, the **download semaphore** (clamped parallel downloads)
and the **maintenance budget** (one heavy job at a time within a memory budget),
plus the WS connection registry. Watch downloads and manual downloads share the
one parallel-download limit. *Observed baseline:* the download semaphore and
maintenance semaphore are created at startup. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:167-168`,
`.ai-context/reconstruction/operational-requirements.md:46-52`,
`.ai-context/reconstruction/failure-behavior.md:43-45`.

### Store opening order (ta-604)

**TA-604.** The monitor database and the library stores open first, and the
reconcile log is seeded **before** the reconcile sweep starts. This ordering is
semantic: seeding after the sweep would let a slower reconcile run against a
stale log. *Observed baseline:* "seed the reconcile log before the sweep starts."
Evidence: `.ai-context/reconstruction/deployment-architecture.md:169-170`,
`.ai-context/reconstruction/operational-requirements.md:79-84`.

### Background loops (ta-605)

**TA-605.** Every recurrent job is an in-process task spawned during startup and
tracked so it can be cancelled on shutdown — no external scheduler, cron or
worker. Each loop is independent: one loop's failure MUST NOT stop another or the
API. The rebuild MUST reproduce the same set tracked in
`operational-requirements.md` (`monitor-loop`, `reconcile-loop`,
`update-check-loop`, `disk-guard-loop`, `maintenance-loop`, `backup-schedule`,
`notifications-loop`, `cookie-refresh-loop`, `traffic-flush`, and the others).
*Observed baseline:* loops are `asyncio` tasks spawned during startup and tracked
for cancellation. Evidence:
`.ai-context/reconstruction/operational-requirements.md:11-19,21-27`,
`.ai-context/reconstruction/deployment-architecture.md:171-174`.

### Non-fatal startup resumptions (ta-606)

**TA-606.** After the loops start, the binary performs the non-fatal startup
resumptions **in this order**:

1. ownership backfill (first-run migration of existing files to the migration
   user);
2. liked-songs playlist file (rewrite if missing);
3. library upgrade (skipped in library-only mode);
4. **download queue** restore;
5. YouTube upgrade resume.

Each is independent and **non-fatal** on failure (logged and retried next start).
The order is semantic: the queue is restored before the YouTube upgrade so an
upgrade never races a not-yet-restored queue. *Observed baseline:* the exact
ordering. Evidence: `.ai-context/reconstruction/deployment-architecture.md:176-188`,
`.ai-context/reconstruction/target-architecture.md:100-101` (pre-expansion §4.6).

### Shutdown (ta-607)

**TA-607.** On shutdown the binary clears the maintenance coordinator and gate,
stops the mDNS announcer, shuts down spawned resources (including closing
WebSockets), then closes the database runtime. *Observed baseline:* the ordered
shutdown. Evidence:
`.ai-context/reconstruction/operational-requirements.md:163-168`.

### Static surfaces (ta-608)

**TA-608.** The compiled SPA is mounted at `/` with an `index.html` fallback;
hashed `assets/` files carry `Cache-Control: public, max-age=31536000, immutable`
and `text/html` carries `Cache-Control: no-cache`. Library audio is mounted at
`/downloads` behind a mount that hides trashed/remapped files but still serves an
old playback URL that a verified audio replacement remapped. Evidence:
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:169-179`.

### CLI binary (ta-609)

**TA-609.** The `downtify-cli` binary maps the observed subcommands (`web`,
`auth-reset`, `db-migrate`, the trash worker) and the graceful **in-process**
restart (`DEV-12`). The restart keeps the same OS process (so Docker/tini and
systemd see one process continuing), which the rebuild MUST preserve. Evidence:
`.ai-context/reconstruction/known-deviations.md:123-127`,
`.ai-context/reconstruction/operational-requirements.md:125-132`.

### WebSocket handling (ta-610)

**TA-610.** WebSockets are subject to the same middleware chain: the middleware
claims `?ticket=` for a WS scope (a single-use ticket, `SEC-AUTH-05/07`) and a
denied handshake is closed with code `4401` **before** `accept()`. Trailing-slash
route equivalence applies to WS routes as it does to HTTP. Evidence:
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:136-137`,
`.ai-context/reconstruction/authorization-model.md:118-124`.

## Compatibility & deviations

- This sub-document preserves the pre-expansion §4 startup sequence and adds the
  precise middleware table and the static/WS details from `api-contracts/01`.
- The tower wrapping-direction caution is retained verbatim in intent: the rebuild
  MUST verify nesting, not assume the FastAPI order maps one-to-one.
- If Valkey is enabled (sub-document 05), the traffic buffer and WS registry MAY
  move to it, but the startup ordering and the "traffic counts inside auth"
  invariant are unchanged.

## Open questions

- **Q-6101.** Does axum's `Router::layer` add-order produce the same wrapping as
  the observed FastAPI `add_middleware` order, or must the registration be
  reversed? MUST be confirmed empirically before shipping (the invariant, not the
  API call order, is what is fixed).
- **Q-6102.** Loop-failure supervision: does a crashed loop get restarted, and
  after what delay? The package records the spawn helper but not the
  supervision/restart semantics. *unknown*. Evidence:
  `.ai-context/reconstruction/operational-requirements.md:184-189`.
- **Q-6103.** Are the startup timings recorded in the observed process
  (step 2) observable behaviour the rebuild must emit, or internal instrumentation?
  Assumed internal; *unknown*. Evidence:
  `.ai-context/reconstruction/deployment-architecture.md:165-166`.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 81-106 |
| `.ai-context/reconstruction/deployment-architecture.md` | 66-67, 75-81, 157-197 |
| `.ai-context/reconstruction/operational-requirements.md` | 11-27, 46-52, 79-84, 125-132, 163-189 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 67-84, 136-137, 169-179 |
| `.ai-context/reconstruction/authorization-model.md` | 118-124 |
| `.ai-context/reconstruction/failure-behavior.md` | 43-45 |
| `.ai-context/reconstruction/known-deviations.md` | 123-127 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
