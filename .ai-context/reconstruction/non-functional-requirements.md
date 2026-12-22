# Non-Functional Requirements (Index)

> **Purpose.** This is the stable entry point for Downtify's **non-functional
> requirements**: the measurable qualities an independent rebuild must reproduce —
> performance and benchmarks, resource and capacity bounds, reliability and
> availability, scalability, and privacy / data handling. It defines nothing new
> itself; it names the numbered sub-documents that carry the `NFR-*` records and
> registers the id scheme. Every material statement in the sub-documents carries
> an inline `Evidence:` line or is marked `unknown`, and every claim is classified
> **observed / documented / inferred / developer-confirmed / unknown**.
>
> **This is an OBSERVED system, not a proposal.** Where a number exists only in
> prose (a document) and was never measured, it is labelled `documented`; where no
> measurement exists at all, it is labelled `unknown`. A performance number that is
> only asserted in a doc is `documented`, **not** `observed` — layout-validated
> protocols, not metered numbers.
>
> Parent: `index.md`. Cross-links: `data-contracts.md` (`DATA-*`),
> `operational-requirements.md` (`OPS-*`), `deployment-architecture.md` (`DEP-*`),
> `failure-behavior.md` (`FAIL-*`), `integration-contracts.md` (`RES-*`),
> `security-requirements/05-redaction-audit-and-logging.md`. Evidence: the
> sub-documents listed below and the source paths cited in them.

## Scope

In scope: which operations are benchmarked and how; the benchmark runner and what
is asserted versus merely measured; the resource budgets (memory levels, heavy-job
line, download slots, database pool, disk guard, stream/transcode caps, listing
bounds, traffic counters); the reliability posture (single process, capability
isolation, resumable startup, loop failure isolation, fail-closed boundaries);
the scalability posture (SQLite file-per-store + WAL, optional PostgreSQL, the
100k-track migration rehearsal, write contention) and its honest limits; and the
privacy/data-handling posture (no Spotify account, hashed secrets, activity
retention, what is not logged, three-way diagnostics scrubbing).

Out of scope: the *functional* contract of each capability (see
`functional-capabilities.md`, `business-workflows.md`); the physical data model
(`data-contracts.md`); the security controls themselves
(`security-requirements.md`); the loop cadences and startup/shutdown sequence
(`operational-requirements.md`, `deployment-architecture.md`). Those are cited,
not restated.

## Sub-documents

| File | Covers | `NFR-*` ids |
| --- | --- | --- |
| [01-performance-and-benchmarks.md](non-functional-requirements/01-performance-and-benchmarks.md) | Benchmarked hot paths, the benchmark runners, what is asserted vs measured, and the caveats | `NFR-01`…`NFR-08` |
| [02-resource-and-capacity.md](non-functional-requirements/02-resource-and-capacity.md) | Memory budget + levels, heavy-job line, download slots, DB pool, disk guard, stream/transcode caps, listing bounds, traffic counters | `NFR-09`…`NFR-18` |
| [03-reliability-and-availability.md](non-functional-requirements/03-reliability-and-availability.md) | Single process, fail-one-capability, resumable startup, loop failure isolation, fail-closed boundary, error semantics, loop-restart unknown | `NFR-19`…`NFR-26` |
| [04-scalability.md](non-functional-requirements/04-scalability.md) | SQLite file-per-store + WAL vs optional PostgreSQL, the 100k-track migration rehearsal, migration parity, write contention, and the honest limits | `NFR-27`…`NFR-33` |
| [05-privacy-and-data-handling.md](non-functional-requirements/05-privacy-and-data-handling.md) | No Spotify account/key/premium, no third-party analytics, hashed secrets, activity retention, what is not logged, diagnostics scrubbing | `NFR-34`…`NFR-40` |

## Stable-ID registry

| Prefix | Meaning | Owner document |
| --- | --- | --- |
| `NFR-01`…`NFR-08` | Performance & benchmark requirement | `non-functional-requirements/01-performance-and-benchmarks.md` |
| `NFR-09`…`NFR-18` | Resource & capacity requirement | `non-functional-requirements/02-resource-and-capacity.md` |
| `NFR-19`…`NFR-26` | Reliability & availability requirement | `non-functional-requirements/03-reliability-and-availability.md` |
| `NFR-27`…`NFR-33` | Scalability requirement | `non-functional-requirements/04-scalability.md` |
| `NFR-34`…`NFR-40` | Privacy & data-handling requirement | `non-functional-requirements/05-privacy-and-data-handling.md` |

Ids are **stable and assigned once**: keep any existing id, and never reuse or
renumber. `NFR-01`…`NFR-40` are allocated by this expansion; no `NFR-*` id
existed before it. (observed) Evidence: this index and the Stable-ID tables in
each sub-document.

## Compatibility & deviations

- **Absence of a budget is itself a finding.** The system records **no CI
  wall-clock timing threshold** anywhere; the frontend experiment is explicitly
  *not* a CI threshold, and no Python benchmark asserts a duration. A rebuild MUST
  NOT assume a numeric latency NFR exists to meet. (observed) Evidence:
  `non-functional-requirements/01-performance-and-benchmarks.md` `NFR-05`,`NFR-06`.
- **`documented` vs `observed`.** The recommended-memory constants carry their own
  provenance labels in the source (measured / estimated), which are reproduced
  as-is; timings published in `docs/` are distinct from code constants and are
  labelled `documented`. (observed / documented) Evidence:
  `non-functional-requirements/02-resource-and-capacity.md` `NFR-11`;
  `downtify/maintenance/memory.py:16-21`.
- **Parent coverage row not updated.** The `index.md` coverage table still lists
  `non-functional-requirements.md` as **not-yet-investigated**; this package
  supersedes that row. `index.md` was deliberately not edited (the package owner
  regenerates it). (observed) Evidence: `index.md:127`.
- **Cross-reference style.** Cross-document references use relative paths
  (`../operational-requirements.md`) and sibling names within
  `non-functional-requirements/`. (observed) Evidence: the Cross-links lines in
  each sub-document.

## Open questions

- **Q-NFR-1** — Should a rebuild set a *numeric* performance NFR (latency or
  throughput budget)? The observed system has none; only relative benchmarks
  exist. Class: **unknown** (no target recorded). Evidence:
  `non-functional-requirements/01-performance-and-benchmarks.md`.
- **Q-NFR-2** — PostgreSQL write-contention behaviour was never measured in this
  package (the benchmark exists but no result is recorded). Class: **unknown**.
  Evidence: `non-functional-requirements/04-scalability.md` `NFR-33`,
  `benchmarks/db_contention.py`.
- **Q-NFR-3** — Whether a crashed/returned background loop is ever restarted
  automatically: no such supervisor was found. Class: **unknown**. Evidence:
  `non-functional-requirements/03-reliability-and-availability.md` `NFR-25`;
  `failure-behavior/01-failure-model-and-degradation.md` Q-1.
- **Q-NFR-4** — The exact CI CodSpeed invocation (`.github/workflows/*`) was not
  read in depth, so *how* the `benchmark`-marked tests are executed in CI (with or
  without `--codspeed`) is unconfirmed. Class: **unknown**. Evidence:
  `index.md:129`; `non-functional-requirements/01-performance-and-benchmarks.md`
  `NFR-07`.
- **Q-NFR-5** — The cold-start cost of the catalog-fold worker process (a cold
  library must build its first listing) is unmeasured. Class: **unknown** (
  `documented` that it exists, no number). Evidence:
  `docs/catalog-performance.md:18,30-31`;
  `non-functional-requirements/01-performance-and-benchmarks.md` `NFR-08`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `non-functional-requirements/01-performance-and-benchmarks.md` | Benchmarked hot paths, runners, caveats |
| `non-functional-requirements/02-resource-and-capacity.md` | Memory/line/slots/pool/disk/stream caps |
| `non-functional-requirements/03-reliability-and-availability.md` | Reliability posture and unknowns |
| `non-functional-requirements/04-scalability.md` | SQLite/PG, migration rehearsal, contention |
| `non-functional-requirements/05-privacy-and-data-handling.md` | Privacy and data handling |
| `tests/benchmarks/test_bench_library.py`, `tests/benchmarks/test_bench_text_matching.py` | CodSpeed hot-path benchmarks |
| `benchmarks/catalog_fold.py`, `benchmarks/db_contention.py`, `benchmarks/migrate_scale.py` | Standalone offline benchmarks |
| `frontend/benchmarks/queue-sync.test.js`, `docs/queue-performance.md` | Opt-in client timing experiment |
| `docs/catalog-performance.md` | Catalog fold responsiveness |
| `downtify/maintenance/` (`memory.py`, `memory_guard.py`, `slots.py`, `gate.py`, `coordinator.py`) | Resource/capacity constants |
| `downtify/player/stream.py`, `downtify/player/transcode.py` | Streaming/transcode caps |
| `downtify/core/db/config.py`, `downtify/core/db/sqlite_utils.py` | Pool bounds, WAL |
| `downtify/auth/activity.py`, `downtify/auth/traffic.py` | Activity retention, traffic counters |
| `downtify/core/telemetry.py`, `downtify/core/log.py`, `downtify/core/diagnostics.py` | Redaction, diagnostics scrubbing |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
