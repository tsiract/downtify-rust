# Target Architecture 05 — Cache and Coordination: Valkey

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document proposes **Valkey** (a Redis-wire-compatible
> store) as an optional cache/coordination layer, and freezes exactly which
> responsibilities may move to it, how keys are namespaced and aged, and the rule
> that Valkey is **optional with a graceful in-process fallback**. It records the
> deliberate deviation from the observed "one container, no sidecars" topology
> (TA-101) so the rebuild team knows the boundary it is crossing. The team needs
> this to decide caching, rate limiting and cross-connection coordination without
> accidentally moving *durable* state off the `DATA-*` stores.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-501 | Valkey is an optional cache/coordination layer | proposed |
| TA-502 | HTTP ETag / response cache moves to Valkey | proposed |
| TA-503 | Cover and lyrics caches move to Valkey | proposed |
| TA-504 | Spotify and playlist caches move to Valkey | proposed |
| TA-505 | The rate limiter moves to Valkey | proposed |
| TA-506 | Single-use WebSocket tickets move to Valkey | proposed |
| TA-507 | Pairing codes move to Valkey | proposed |
| TA-508 | Presence and playback-sync state moves to Valkey | proposed |
| TA-509 | WebSocket pub/sub uses Valkey | proposed |
| TA-510 | Buffered traffic counters use Valkey | proposed |
| TA-511 | Download-queue ephemeral state uses Valkey | proposed |
| TA-512 | The device-name cache moves to Valkey | proposed |
| TA-513 | Optional-with-fallback rule (in-process degrade) | proposed |
| TA-514 | Durable `DATA-*` state MUST NOT move to Valkey | proposed |
| TA-515 | Single-container topology deviation (recorded) | proposed |
| TA-516 | Keyspace and TTL guidance | proposed |

## Scope

In scope: which responsibilities move to Valkey, what must stay put, keyspace/TTL
guidance, and the fallback and topology rules. Out of scope: the storage decision
(sub-document 04), the ETag wire behaviour itself (`api-contracts/01`, restated
only), and the middleware wiring (sub-document 06).

## Body

### Decision (ta-501)

**TA-501 — Valkey is an optional cache/coordination layer.** The rebuild MAY use
Valkey for the responsibilities listed in TA-502…TA-512. Valkey is **off by
default**; when unset, every responsibility below degrades to the observed
in-process mechanism (TA-513). It carries **no durable state** (TA-514).
*Rationale:* these are all today held in-process (in-memory stores, caches,
buffered counters), which is correct for one process but does not survive the
process, cannot be shared across processes, and loses its content on restart by
design. *Observed baseline:* all of these are in-process. Evidence:
`.ai-context/reconstruction/operational-requirements.md:62-66`,
`.ai-context/reconstruction/authorization-model.md:118-124`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:76-78`.

> **Classification.** The list of responsibilities is *observed* (each exists
> today, in-process). Their **relocation to Valkey is PROPOSED** and is the
> deviation recorded in TA-515.

### Responsibilities that may move to Valkey (ta-502…ta-512)

| ID | Responsibility | Observed in-process baseline | Evidence |
| --- | --- | --- | --- |
| TA-502 | HTTP ETag / response cache (the five list paths) | `JsonETagMiddleware` buffers the body and computes a strong ETag per request | `api-contracts/01-system-health-and-conventions.md:76-78,152-157` |
| TA-503 | Cover and lyrics caches | cover cache / cover-thumb caches exist on disk | `integration-contracts.md:118-126` |
| TA-504 | Spotify / playlist caches | a Spotify cache loop and a monitor playlist cache | `deployment-architecture.md:171-174`, `integration-contracts.md:43-58` |
| TA-505 | Rate limiter | in-process `RateLimiter` for web sign-in and Subsonic | `security-requirements.md:61-66` |
| TA-506 | Single-use WebSocket tickets | `TicketStore` keeps `sha256(ticket) → (expiry, principal)` in memory | `authorization-model.md:118-124` |
| TA-507 | Pairing codes | pairing code valid `PAIRING_TTL_SECONDS = 300` | `security-requirements.md:46-50` |
| TA-508 | Presence / playback-sync state | WS connections held in-process; presence recomputed and broadcast | `failure-behavior.md:88-99` |
| TA-509 | WebSocket pub/sub (broadcast to connections) | single-process connection registry | `failure-behavior.md:88-99`, `operational-requirements.md:163-168` |
| TA-510 | Buffered traffic counters | accumulated in memory and flushed by a periodic loop | `operational-requirements.md:62-66` |
| TA-511 | Download-queue ephemeral state | queue restore reads durable state; live slotting is in-process | `deployment-architecture.md:185-187`, `failure-behavior.md:33-45` |
| TA-512 | Device-name cache | device labels resolved from the auth store | `authorization-model.md:193-198` |

Each entry above is an *eligible* move; the rebuild MAY keep any of them
in-process if the fallback (TA-513) is the chosen mode.

### What must stay on the `DATA-*` stores (ta-514)

**TA-514 — Durable state MUST NOT move to Valkey.** The `DATA-*` stores remain the
system of record. In particular these MUST NOT be relocated to cache:

- users, sessions, device tokens, federated identities and Subsonic app passwords
  (`DATA-03`);
- the library catalog, playlists, likes, download queue/log, quotas and traffic
  **ledger** (`DATA-01`);
- monitor watches, seen albums, artist catalogue and the download policy
  (`DATA-02`);
- activity log and the durable per-user traffic counters (`DATA-04`);
- Doctor caches whose purpose is idempotent repair (`DATA-05`);
- `settings.json` and the per-user `prefs_json` (`DATA-06`).

TA-510 and TA-511 are the **buffer / ephemeral projection** only: the periodic
flush still writes the durable counter (`OPS-07`) and the queue still restores
from durable state on start (`failure-behavior.md:41-45`). Evidence:
`.ai-context/reconstruction/data-contracts.md:25-94,96-105`,
`.ai-context/reconstruction/operational-requirements.md:62-66`.

### Optional-with-fallback rule (ta-513)

**TA-513 — Graceful in-process fallback.** When Valkey is not configured or is
unreachable, every responsibility in TA-502…TA-512 MUST fall back to an
in-process mechanism that preserves the same observable behaviour:

- the ETag cache falls back to computing the ETag per request (slower, identical
  wire result);
- the rate limiter falls back to the in-process counter;
- WS tickets, pairing codes and presence fall back to in-memory maps (already the
  observed behaviour);
- the traffic buffer falls back to the in-memory buffer plus the periodic flush.

A Valkey outage MUST degrade performance, never correctness, and MUST NOT make the
server "unhealthy": the `503 database_unavailable` condition stays tied to
PostgreSQL reachability (TA-411), not to Valkey. The rebuild MUST treat Valkey as
**optional** in the same sense the package uses for integrations — off-and-inert
until enabled. Evidence:
`.ai-context/reconstruction/integration-contracts.md:311-315`,
`.ai-context/reconstruction/operational-requirements.md:29-37`.

### Keyspace and TTL guidance (ta-516)

**TA-516.** Keys SHOULD be namespaced by responsibility and MUST carry a TTL so the
cache is never the source of truth. Suggested shape (illustrative):

| Concern | Key shape | TTL guidance |
| --- | --- | --- |
| ETag / response cache | `downtify:etag:<path>` | short (seconds to low minutes); MUST evict when the underlying data changes |
| Cover cache | `downtify:cover:<content-key>` | long; invalidated on tag/cover rewrite |
| Lyrics cache | `downtify:lyrics:<content-key>` | long; invalidated on re-tag |
| Spotify / playlist cache | `downtify:spotify:<id>` / `downtify:playlist:<id>` | short; matches the loops' re-fetch cadence |
| Rate limiter | `downtify:rl:<address>:<scope>` | at least the limiter window (e.g. 300 s for Subsonic 20/300 s) |
| WS ticket | `downtify:ws-ticket:<sha256>` | the ticket TTL (`SEC-AUTH-07`); single-use, `DEL` on first claim |
| Pairing code | `downtify:pair:<code-hash>` | `PAIRING_TTL_SECONDS = 300` (`SEC-06`) |
| Presence / playback-sync | `downtify:presence:<user>` / `downtify:sync:<session>` | short, refreshed by heartbeat |
| WS pub/sub | channel `downtify:ws:<topic>` | n/a (pub/sub, not keyed) |
| Traffic buffer | `downtify:traffic:<user>` | flushed periodically; then cleared |
| Download-queue ephemeral | `downtify:queue:<job>` | bounded by the job lifecycle |
| Device-name cache | `downtify:device:<id>` | moderate; invalidated on device edit |

This table is guidance, not a contract: the wire behaviour (`API-*`, `SEC-*`)
does not observe key names, so the rebuild MAY choose its own names (TA-120).
Evidence for the TTL constants cited: `security-requirements.md:39-50`,
`authorization-model.md:118-124`.

### The single-container deviation (ta-515)

**TA-515 — Recorded deviation.** The observed topology is explicitly "one
container, no sidecars" (TA-101). Adopting Valkey crosses that boundary. This
sub-document records the crossing as a **deliberate deviation** and constrains it:

- Valkey is **optional** and, when disabled, the deployment is again exactly one
  container with no sidecars (TA-513);
- when enabled, Valkey is a **cache/coordination sidecar only** — it holds no
  durable state (TA-514), so losing it is never data loss;
- enabling Valkey MUST NOT change any `API-*`/`SEC-*` observable, only
  performance and cross-process behaviour.

Evidence for the observed topology: `.ai-context/reconstruction/deployment-architecture.md:18-21,207-221`.

## Compatibility & deviations

- **Deviation:** an optional Valkey sidecar, which the observed deployment does
  not have. Mitigated by TA-513 (fallback) and TA-514 (no durable state).
- The ETag **wire behaviour** is unchanged by this decision; only the *carrier* of
  the cached body may differ (TA-502, sub-document 03 TA-303).
- Nothing in `DATA-*` is moved (TA-514); the durable traffic ledger and queue
  persistence remain in the database.

## Open questions

- **Q-5101.** Is any operator willing to run a second container, or is
  single-container absolute? If absolute, Valkey ships only in in-process mode
  (see Q-1102). *unknown* — no operator input gathered.
- **Q-5102.** Which client to standardise on, `fred` or `redis`? Both are
  wire-compatible with Valkey; the choice is free (TA-120).
- **Q-5103.** Does WS pub/sub add value in a **single-process** deployment, or is
  it only useful if the rebuild ever runs more than one process? The observed
  system is single-process, so pub/sub is a scaling affordance rather than a
  parity requirement. *unknown*.
- **Q-5104.** Should the rate limiter's exact window/semantics (e.g. Subsonic
  20 per 300 s) be preserved identically when moved to Valkey? The package
  records the values but not the algorithm's finer points. Evidence:
  `.ai-context/reconstruction/security-requirements.md:52-66`.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/deployment-architecture.md` | 18-21, 171-174, 185-187, 207-221 |
| `.ai-context/reconstruction/operational-requirements.md` | 29-37, 62-66, 163-168 |
| `.ai-context/reconstruction/authorization-model.md` | 118-124, 193-198 |
| `.ai-context/reconstruction/security-requirements.md` | 39-66 |
| `.ai-context/reconstruction/data-contracts.md` | 25-105 |
| `.ai-context/reconstruction/failure-behavior.md` | 33-45, 88-99 |
| `.ai-context/reconstruction/integration-contracts.md` | 43-58, 118-126, 311-315 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 76-78, 152-157 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
