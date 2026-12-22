# Target Architecture 01 — Design Principles and Constraints

> **Status: PROPOSED. Not observed, not approved.** Everything in this document is
> a design opinion for the rebuild target `~/Projects/downtify-rust`, **not** a
> finding about the existing system.
>
> **Purpose.** This sub-document states the *rules of play* for the Rust rebuild:
> the principles that shape every later decision, the things the rebuild **MUST
> NOT change** because they are behaviour contracts, and the things it **MAY
> change freely**. The rebuild team needs this first so it can tell a forbidden
> change (a wire shape, a stored secret, a startup ordering) from an allowed one
> (a crate name, an internal module layout). Each later sub-document applies these
> rules to one concern. Where any statement here conflicts with a sibling
> contract document (`api-contracts.md`, `security-requirements.md`,
> `authorization-model.md`, `data-contracts.md`, `deployment-architecture.md`,
> `operational-requirements.md`, `failure-behavior.md`), the contract document
> wins.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-101 | One binary, one process, one container (with one proposed cache deviation) | proposed |
| TA-102 | Behaviour contracts are non-negotiable | proposed |
| TA-103 | Responsibility boundaries become crate boundaries | proposed |
| TA-104 | Failures degrade one capability, never the server | proposed |
| TA-105 | No behavioural drift on parity-critical details | proposed |
| TA-106 | Behaviour and design over code; the contract documents are the spec | proposed |
| TA-110 | Deployment-topology invariants (MUST NOT change) | proposed |
| TA-111 | Wire-contract and error-convention invariants (MUST NOT change) | proposed |
| TA-112 | Security-control invariants (MUST NOT change) | proposed |
| TA-113 | Startup-resumability and fail-closed invariants (MUST NOT change) | proposed |
| TA-114 | `DATA-*` persistence invariants (MUST NOT change) | proposed |
| TA-120 | Freely changeable: language, crates, module layout, identifiers | proposed |
| TA-121 | Freely changeable: dialect-abstraction implementation | proposed |
| TA-122 | Freely changeable: log formatting (redaction and rotation preserved) | proposed |
| TA-123 | Freely changeable: internal scheduling mechanism (cadences preserved) | proposed |
| TA-124 | Proposed carrier change: embedded SQLite as the default store | proposed |
| TA-125 | Proposed carrier change: Valkey for cache/coordination (explicit topology deviation) | proposed |

## Scope

In scope: the principles, the frozen surface, the free surface, and the three
deliberate carrier changes that this target proposes. Out of scope: the mechanics
of each concern (workspace split, technology matrix, storage, cache, server
skeleton, authorization, frontend), which are owned by sub-documents 02–08.

## Body

### Governing principles (ta-101…ta-106)

**TA-101 — One binary, one process, one container.** The rebuild mirrors the
observed shape: one long-running server process that owns the HTTP/WebSocket API,
the Subsonic bridge, the static SPA, the background loops and the database
connection, packaged as one image with the same two volumes. It introduces no
new service, broker or sidecar **except one proposed, optional cache component**
(TA-125). *Observed baseline:* "There is no separate worker, queue process,
scheduler or reverse proxy in the packaged deployment."
Evidence: `.ai-context/reconstruction/deployment-architecture.md:18-21`.

**TA-102 — Behaviour contracts are non-negotiable.** Wire shapes, security
controls, the scope model, the persistence invariants and the startup ordering
are reproduced, not "improved". The rebuild MUST treat the sibling documents as
its specification. *Observed baseline:* the package frames the behaviour as the
contract and the Rust shape as an implementation choice.
Evidence: `.ai-context/reconstruction/rebuild-guide.md:16-20`.

**TA-103 — Responsibility boundaries become crate boundaries.** Each `RES-*` in
`integration-contracts.md` maps to a crate or module so that replacing one
provider is a local change. *Observed baseline:* provider fragility is exactly
why these boundaries exist; the rebuild rule is to isolate each undocumented
provider behind its boundary. Evidence: `.ai-context/reconstruction/integration-contracts.md:13-18`,
`.ai-context/reconstruction/known-deviations.md:102-115`.

**TA-104 — Failures degrade one capability, never the server.** A background loop
or a provider failing must not stop the process; a failed step is recorded,
surfaced and retried. *Observed baseline:* "failures degrade one capability,
never the server". Evidence: `.ai-context/reconstruction/failure-behavior.md:9-10`.

**TA-105 — No behavioural drift on parity-critical details.** The rebuild MUST
reproduce the cookie name, token prefix, signed-URL inputs, the Subsonic
HTTP-200-error convention and the tag frame names exactly. These are enumerated in
sub-document 07. *Observed baseline:* the enumerated parity risks.
Evidence: `.ai-context/reconstruction/known-deviations.md:21-32`,
`.ai-context/reconstruction/integration-contracts.md:100-106`.

**TA-106 — Behaviour and design over code.** This package contains no source
code, pseudocode or secrets; the rebuild works from behaviour. *Observed
baseline:* "no source code, no secrets and no long excerpts".
Evidence: `.ai-context/reconstruction/index.md:17`.

### What the rebuild must not change (ta-110…ta-114)

**TA-110 — Deployment-topology invariants.** The rebuild MUST keep: one
container; the two volumes `/downloads` (music, user-managed) and `/data`
(state); `EXPOSE 8000`; the `/api/health` container probe; and the environment
variable surface. State MUST NOT be written into the image layer. *Observed
baseline:* the two-volume split is declared a contract.
Evidence: `.ai-context/reconstruction/deployment-architecture.md:71-73,94-102,126-149`.

**TA-111 — Wire-contract and error-convention invariants.** The rebuild MUST keep
the `API-*` success and error shapes, the two error conventions (native HTTP
status vs Subsonic in-body status), the middleware responsibility chain and the
default-deny route-table semantics. *Observed baseline:* the Subsonic 200-error
convention is a documented trap. Evidence: `.ai-context/reconstruction/known-deviations.md:21-32`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:67-84`.

**TA-112 — Security-control invariants.** Every `SEC-*` control MUST hold in the
rebuild: the memory-hard password KDF, hash-only secret storage, constant-time
comparison, HttpOnly sliding session, HMAC signed URLs, single-use WS tickets,
bounded pairing, separate rate-limited Subsonic credentials, default-deny
authorization, wildcard CORS **without** credentials, and the segregation of
secrets from settings/backups/logs. *Observed baseline:* each `SEC-*` record.
Evidence: `.ai-context/reconstruction/security-requirements.md:9-165`.

**TA-113 — Startup-resumability and fail-closed invariants.** Startup MUST be
idempotent and resumable (a restart mid-download/mid-upgrade/mid-sweep resumes,
never corrupts), and destructive operations MUST fail closed (a trash
misconfiguration stops the server rather than silently reverting to permanent
deletion). *Observed baseline:* "startup must be idempotent and resumable".
Evidence: `.ai-context/reconstruction/deployment-architecture.md:194-197`,
`.ai-context/reconstruction/security-requirements.md:135-143`.

**TA-114 — `DATA-*` persistence invariants.** The rebuild MUST preserve: the
content key as the join key between disk and catalog; UTC text timestamps;
JSON-in-text for unstructured blobs; hash-only secret storage; the 90-day
activity retention; and the bounded queue/log sizes. *Observed baseline:* the
cross-store invariants. Evidence: `.ai-context/reconstruction/data-contracts.md:96-105`.

### What may change freely (ta-120…ta-123)

**TA-120 — Language, crates, module layout, internal identifiers.** *Observed
baseline:* "Language, crates, module layout, internal identifiers."
Evidence: `.ai-context/reconstruction/target-architecture.md:156-162` (pre-expansion §8).

**TA-121 — Dialect-abstraction implementation**, provided both backends and the
migration markers behave the same (`MIGRATED_TO_POSTGRES` / `MIGRATED_TO_SQLITE`).
*Observed baseline:* the dialect-abstraction implementation is free to change so
long as both backends and the markers behave the same.
Evidence: `.ai-context/reconstruction/known-deviations.md:54-64`,
`.ai-context/reconstruction/data-contracts.md:7-23`.

**TA-122 — Log formatting**, provided redaction of URL secrets and the rotation
budget are preserved. *Observed baseline:* "Log formatting, provided redaction and
the rotation budget are preserved." Evidence: `.ai-context/reconstruction/operational-requirements.md:134-162`.

**TA-123 — Internal scheduling mechanism**, provided loop cadences and their
semantics match `OPS-*`. *Observed baseline:* "Internal scheduling mechanism,
provided cadences and semantics match `OPS-*`."
Evidence: `.ai-context/reconstruction/operational-requirements.md:11-19,39-118`.

### The three carrier changes this target proposes (ta-124, ta-125)

These are **PROPOSED changes to the physical carrier only**; the responsibility
and its invariants stay exactly as the contract documents state them. They are
recorded here as decisions and elaborated in sub-documents 04, 05 and 03.

**TA-124 — Embedded SQLite is the default store** (bundled libsqlite3), keeping
the six file-per-store layout and WAL; PostgreSQL stays optional behind a runtime
switch that preserves the `DATA-00` dialect-abstraction responsibility. *Rationale:*
zero external dependency, smallest footprint, matches today's default. *Observed
baseline:* SQLite is the default (`downtify_library.db`, `downtify_monitor.db`,
`downtify_auth.db`, `downtify_activity.db`, `doctor/audio_hashes.db`,
`doctor/duplicates.db`, all WAL). Evidence: `.ai-context/reconstruction/deployment-architecture.md:104-124`,
`.ai-context/reconstruction/data-contracts.md:7-23`. Detail: sub-document 04.

**TA-125 — Valkey carries cache and coordination** (Redis-wire-compatible),
covering HTTP ETag/response cache, cover/lyrics caches, Spotify/playlist caches,
the rate limiter, single-use WS tickets, pairing codes, presence/playback-sync,
WS pub/sub, buffered traffic counters, download-queue ephemeral state and the
device-name cache. Valkey is **optional** with a graceful in-process fallback.
This is a **deliberate deviation** from the observed "one container, no sidecars"
topology (TA-101). *Observed baseline:* all of these are today held in-process
(counters, caches, ticket store, per-user traffic). Evidence:
`.ai-context/reconstruction/operational-requirements.md:62-66`,
`.ai-context/reconstruction/authorization-model.md:118-124`. Detail: sub-document 05.

## Compatibility & deviations

- This document deliberately departs from the pre-expansion `target-architecture.md`
  §1 in exactly one place: the "no new services … beyond the external tools"
  principle (TA-101) is narrowed by the **optional** Valkey deviation (TA-125),
  which is off by default and has an in-process fallback, so a deployment that
  never enables it remains one container with no sidecars.
- TA-110…TA-114 are restatements of obligations already carried by the sibling
  contract documents; they add no new obligation and MUST NOT be read as license
  to weaken any of them.
- TA-124 and TA-125 are carrier decisions only; they do **not** relax TA-114.

## Open questions

- **Q-1101.** Is the file-per-store SQLite layout externally load-bearing (could a
  rebuild collapse the stores into one file without breaking an operator's
  expectations)? The package records this as `unknown`.
  Evidence: `.ai-context/reconstruction/data-contracts.md:23`.
- **Q-1102.** Does an operator accept an optional sidecar at all, or is
  single-container an absolute constraint? If absolute, TA-125 must ship only in
  in-process mode. *unknown* — no operator input gathered.
- **Q-1103.** Should the rebuild treat `non-functional-requirements.md` (not yet
  investigated) as a gate? If not, no performance obligation is asserted here.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/index.md` | 17, 74 |
| `.ai-context/reconstruction/rebuild-guide.md` | 16-20 |
| `.ai-context/reconstruction/deployment-architecture.md` | 18-21, 71-73, 94-102, 104-124, 126-149, 194-197 |
| `.ai-context/reconstruction/integration-contracts.md` | 13-18, 100-106 |
| `.ai-context/reconstruction/data-contracts.md` | 7-23, 96-105 |
| `.ai-context/reconstruction/security-requirements.md` | 9-165 |
| `.ai-context/reconstruction/authorization-model.md` | 118-124 |
| `.ai-context/reconstruction/operational-requirements.md` | 11-19, 39-118, 134-162 |
| `.ai-context/reconstruction/failure-behavior.md` | 9-10 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32, 54-64, 102-115 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 67-84 |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 156-162 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
