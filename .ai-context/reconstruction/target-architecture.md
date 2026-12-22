# Target Architecture (Proposed — Rust) — index

> **Status: PROPOSED. Not observed, not approved.** Everything reachable from this
> index is a design opinion for the rebuild target `~/Projects/downtify-rust`,
> **not** a finding about the existing system. The behaviour contracts live in the
> sibling reconstruction documents (`data-contracts.md`, `api-contracts.md`,
> `integration-contracts.md`, `authorization-model.md`, `security-requirements.md`,
> `deployment-architecture.md`, `operational-requirements.md`, `failure-behavior.md`,
> `web-frontend.md`); where any statement here conflicts with a contract document,
> the contract wins.
>
> **Purpose.** This is the stable entry point for the proposed Rust target
> architecture. It was one file; it has been expanded into the
> `target-architecture/` folder (one sub-document per concern) so a rebuild team
> can read each design decision on its own. This index states the decisions at a
> glance, points at each sub-document, and records the deviations and non-claims.
> **Framing:** the existing system is one Python process (FastAPI/uvicorn) with
> in-process background loops, a dialect-agnostic database layer, and external
> tools (yt-dlp, ffmpeg, Deno). The Rust rebuild keeps that **shape** — one
> process, one binary, two volumes — and changes the implementation language and
> libraries.

## Sub-documents

| File | Covers | `TA-*` ids |
| --- | --- | --- |
| [01-design-principles-and-constraints.md](target-architecture/01-design-principles-and-constraints.md) | Principles; what the rebuild MUST NOT change; what it MAY change freely; the three proposed carrier changes | TA-101…TA-125 |
| [02-workspace-layout.md](target-architecture/02-workspace-layout.md) | Cargo workspace, two binaries, crate split, `RES-*`→crate boundary map, dependency direction | TA-201…TA-214 |
| [03-technology-mapping.md](target-architecture/03-technology-mapping.md) | Responsibility→Rust-technology matrix ("Rust-everything"), parity-risk notes, retained external tools | TA-301…TA-322 |
| [04-storage-sqlite-and-postgres.md](target-architecture/04-storage-sqlite-and-postgres.md) | Embedded SQLite default (bundled), file-per-store + WAL, optional PostgreSQL, dialect abstraction, migration markers | TA-401…TA-411 |
| [05-cache-and-coordination-valkey.md](target-architecture/05-cache-and-coordination-valkey.md) | Valkey optional cache/coordination: which responsibilities move, keyspace/TTL, in-process fallback, single-container deviation | TA-501…TA-516 |
| [06-server-skeleton-and-startup.md](target-architecture/06-server-skeleton-and-startup.md) | axum server skeleton, middleware order, shared state, background loops, startup resumptions, shutdown, CLI | TA-601…TA-610 |
| [07-authorization-layer-and-parity-risks.md](target-architecture/07-authorization-layer-and-parity-risks.md) | tower authz layer, denial semantics, the parity-risk list (§6), the must-not-change list | TA-701…TA-720 |
| [08-frontend-target-and-migration-path.md](target-architecture/08-frontend-target-and-migration-path.md) | Frontend options (Vue parity vs optional Rust/WASM), suggested migration path, explicit non-claims | TA-801…TA-811 |

## Decisions at a glance

- **Persistence — SQLite default (PROPOSED).** Embedded SQLite with a **bundled**
  library (no external DB server), keeping today's **six file-per-store** layout
  and **WAL**; **PostgreSQL stays optional** behind the runtime switch, preserving
  the `DATA-00` dialect-abstraction responsibility and its invariants. *Rationale:*
  zero external dependency, smallest footprint, matches today's default. → sub-document 04.
- **Cache/coordination — Valkey (PROPOSED, optional).** Valkey (Redis-wire-compatible)
  for HTTP ETag/response cache, cover/lyrics caches, Spotify/playlist caches, the
  rate limiter, single-use WS tickets, pairing codes, presence/playback-sync, WS
  pub/sub, buffered traffic counters, download-queue ephemeral state and the
  device-name cache. **Optional with a graceful in-process fallback**; it holds
  **no durable state**. A deliberate **deviation** from the observed "one
  container, no sidecars" topology. → sub-document 05.
- **Rust-everything (PROPOSED).** Server `axum` + `tower` + `tokio`; SQLite via
  `sqlx`; Valkey via `fred`/`redis`; tags via `lofty`; audio decode via
  `symphonia`; loudness via `ebur128`; images via `image`; mDNS via `mdns-sd`. → sub-document 03.
- **Retained external tools (PROPOSED).** Where no mature Rust equivalent exists,
  the pinned binaries stay: **`yt-dlp`** (YouTube acquisition), **`ffmpeg`**
  (transcode/measure), **Deno** (yt-dlp's JS runtime). → sub-document 03.
- **Frontend (PROPOSED).** Keep the documented **Vue SPA as the parity
  reference**; a Rust→WASM SPA (Leptos/Dioxus) is an **optional** target only,
  never required for parity. → sub-document 08.

## Compatibility & deviations

- The pre-expansion `target-architecture.md` (§1…§10) is **fully preserved**: §1–§2
  → sub-document 01/02, §3 → 03, §4 → 06, §5–§7 → 07, §8 → 01, §9–§10 → 08. No
  existing content or `§` structure was dropped; it was redistributed.
- **Deviation 1 (storage carrier):** this target freezes **SQLite as the bundled
  default** and keeps PostgreSQL optional; no `DATA-*` invariant is relaxed.
  → sub-document 04.
- **Deviation 2 (topology):** the optional **Valkey** sidecar departs from the
  observed single-container/no-sidecar topology; it is off by default, holds no
  durable state, and has an in-process fallback. → sub-document 05.
- **Deviation 3 (frontend, optional):** a Rust→WASM SPA is permitted but never
  required; the Vue SPA remains the parity reference. → sub-document 08.
- Nothing here relaxes the must-not-change list (sub-document 07, TA-720).

## Open questions

- **Q-1.** Is the **file-per-store** SQLite layout externally load-bearing (could
  the stores collapse without breaking an operator)? Recorded as `unknown`.
  Evidence: `data-contracts.md:23`.
- **Q-2.** Is single-container an **absolute** constraint? If so, Valkey must ship
  only in in-process mode. *unknown* — no operator input gathered. → Q-1102, Q-5101.
- **Q-3.** Can `ebur128` reproduce the `ffmpeg`-based loudness values (and `lofty`
  the mutagen tag frames) exactly, or within a defined tolerance? Requires measured
  cross-checks. → Q-3101, Q-3102, TA-711, TA-712.
- **Q-4.** Does axum's `Router::layer` add-order produce the same **nesting** as the
  observed FastAPI `add_middleware` order? MUST be confirmed empirically. → Q-6101.
- **Q-5.** Frontend stack (Vue vs Rust/WASM) and — if WASM — behavioural fidelity.
  → Q-8101, Q-8102.
- **Q-6.** `non-functional-requirements.md` and `state-machines.md` are
  **not-yet-investigated**; if the rebuild needs them as gates they must be
  produced. → TA-809, TA-810.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 1-181 (whole file, redistributed) |
| `.ai-context/reconstruction/index.md` | 74, 77-78, 117-118 |
| `.ai-context/reconstruction/rebuild-guide.md` | 16-20, 41-74 |
| `.ai-context/reconstruction/data-contracts.md` | 7-23, 96-105 |
| `.ai-context/reconstruction/deployment-architecture.md` | 18-21, 104-124, 157-197 |
| `.ai-context/reconstruction/integration-contracts.md` | 20-39, 96-106, 273-282, 311-315 |
| `.ai-context/reconstruction/security-requirements.md` | 9-165 |
| `.ai-context/reconstruction/authorization-model.md` | 25-77, 92-137, 165-199 |
| `.ai-context/reconstruction/operational-requirements.md` | 11-27, 29-37, 46-52, 62-84, 119-132, 163-189 |
| `.ai-context/reconstruction/failure-behavior.md` | 9-10, 33-49, 88-99, 101-118 |
| `.ai-context/reconstruction/known-deviations.md` | 10-32, 54-64, 123-127 |
| `.ai-context/reconstruction/web-frontend.md` | 5-13, 15-35, 50-61 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 67-84, 86-179 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
