# Acceptance Criteria — index

> **Purpose.** This is the stable entry point for the behavioural acceptance suite a
> rebuilt Downtify must pass. Because the source is assumed **deleted**, acceptance
> cannot mean "it behaves like the old binary on my machine"; it is
> **contract-based** — every scenario states a GIVEN/WHEN/THEN that is judged against
> the contract documents alone. This folder turns the package's behavioural content
> (`CAP-*`, `RULE-*`, `WF-*`, `API-*`, `SEC-AUTH-*`, `SEC-*`, `FAIL-*`, `OPS-*`,
> `DEP-*`, `INT-*`, `DEV-*`) into source-free, executable-shaped scenarios a test
> author can implement without ever reading this package's source.
>
> This file is the index; the scenarios live in the numbered sub-documents. Every
> scenario carries a stable `AC-*` id, the contract it verifies, the observable
> result, and an evidence line. Nothing here restates the source documents — it
> links them by id. The step-by-step acceptance of a rebuild is governed by
> `rebuild-guide/04-verification-and-acceptance.md` (`RG-VER-01`…`RG-VER-14`); this
> folder supplies the concrete GIVEN/WHEN/THEN the checks are built from.

## Scope

**Covers**

- Every capability (`CAP-01`…`CAP-15`), business rule (`RULE-01`…`RULE-34`),
  workflow (`WF-01`…`WF-09`), interface operation (`API-*`), auth mechanic
  (`SEC-AUTH-*`), security requirement (`SEC-*`), failure record (`FAIL-*`),
  operational requirement (`OPS-*`), deployment record (`DEP-*`) and integration
  contract (`INT-*`) that has an **observable** outcome.
- The four load-bearing parity scenarios explicitly: the Subsonic
  "HTTP 200 with in-body `status=failed`" convention (`AC-501`), the per-user
  storage-quota rejection `HTTP 507` (`AC-210`), the "every registered route is
  classified" authorization invariant (`AC-209`), and the tag byte-parity
  obligation (`AC-311`).
- Provenance discipline: each scenario is labelled `derived-from-observation` (the
  behaviour is recorded in a contract document and, where a test name confirms it,
  in an existing test) or `PROPOSED-test` (a scenario this package proposes, with no
  existing test to confirm it).

**Does not cover**

- Latency/throughput/non-functional acceptance — the performance claims were not
  measured (`non-functional-requirements.md` is not-yet-investigated; `RG-VER` Q-2).
- A formal state-machine gate (`state-machines.md` is not-yet-investigated;
  `RG-UNK-01`).
- The `unknown` fields of responses whose schema is only a builder function
  (`RG-UNK-09`): those scenarios assert the documented status and shape, never an
  invented field set.

**ID band and registry.** Sub-documents take a **per-file hundred band**; ids are
assigned once and never reused. A scenario that is superseded is deprecated in
place, not renumbered.

| File | Band | Ids | Scenario count |
| --- | --- | --- | --- |
| [01-method-and-conventions.md](acceptance-criteria/01-method-and-conventions.md) | 100s | `AC-101`–`AC-110` | 10 |
| [02-authentication-and-access.md](acceptance-criteria/02-authentication-and-access.md) | 200s | `AC-201`–`AC-216` | 16 |
| [03-download-and-library.md](acceptance-criteria/03-download-and-library.md) | 300s | `AC-301`–`AC-318` | 18 |
| [04-playback-and-streaming.md](acceptance-criteria/04-playback-and-streaming.md) | 400s | `AC-401`–`AC-412` | 12 |
| [05-integrations-and-monitor.md](acceptance-criteria/05-integrations-and-monitor.md) | 500s | `AC-501`–`AC-516` | 16 |
| [06-operations-and-failures.md](acceptance-criteria/06-operations-and-failures.md) | 600s | `AC-601`–`AC-617` | 17 |

**Total: 89 scenarios** across six bands.

## Sub-documents

| # | Sub-document | Covers | Band |
| --- | --- | --- | --- |
| 01 | [Method and conventions](acceptance-criteria/01-method-and-conventions.md) | How to read a scenario, provenance labels, what "the rebuild passes" means, and the cross-cutting conventions every family shares (one origin, scope ladder, two error conventions, gzip/ETag/CORS, `202`, WS `4401`) | 100s |
| 02 | [Authentication and access](acceptance-criteria/02-authentication-and-access.md) | Sign-in and sessions, first-run defaults, OIDC, pairing, device tokens, WS tickets, the scope ladder and default-deny, the every-route-classified invariant, quotas, Subsonic app credentials, traffic counters | 200s |
| 03 | [Download and library](acceptance-criteria/03-download-and-library.md) | URL resolve → download → tag/cover/lyrics → listing, content-key identity, quality ladder, disk guard, staging, trash/restore, upgrades, and download failure paths | 300s |
| 04 | [Playback and streaming](acceptance-criteria/04-playback-and-streaming.md) | Library streaming with range/seek, transcode, online (not-downloaded) streaming and the 600 s cap, likes, playback sync and hand-off | 400s |
| 05 | [Integrations and monitor](acceptance-criteria/05-integrations-and-monitor.md) | The Subsonic bridge (including the 200-error convention), the playlist monitor and its backoff, provider absences/fallbacks, external music servers, notifications, identity providers | 500s |
| 06 | [Operations and failures](acceptance-criteria/06-operations-and-failures.md) | Ready-gated startup and resumable restart, health/readiness, backend markers, migration, backup/restore, update/self-repair, the fail-closed destructive guard, mDNS, shutdown, port precedence | 600s |

## Compatibility & deviations

- **Two error conventions coexist and MUST NOT be unified.** The native `/api`
  surface answers real HTTP status codes; the Subsonic `/rest` surface answers
  **HTTP 200** with a failed status document (`DEV-02`). `AC-501` guards this.
  Evidence: `.ai-context/reconstruction/known-deviations.md:21-32`.
- **`PROPOSED-test` is not `observed`.** A `PROPOSED-test` scenario is an assertion
  this package recommends; the rebuild team MAY implement it, but it does not by
  itself prove parity. `derived-from-observation` scenarios trace to a contract
  document and, where noted, to an existing test **name** only (no test code was
  read or copied).
- **`unknown` clauses are honest.** Where the source documents do not pin an
  observable outcome, the `THEN` clause reads `unknown` and names the governing
  open question rather than inventing a value.
- **Contract tests beat binary diffs.** Acceptance is on the contract documents, not
  on a diff against the assumed-deleted original. Evidence:
  `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:236-251`.

## Open questions

- `Q-1` (`non-functional`) — No latency/throughput acceptance is possible; the
  performance claims were recorded but never measured. Evidence:
  `.ai-context/reconstruction/index.md:127`.
- `Q-2` (`coverage`) — The Subsonic method set was enumerated to the extent the
  handler table allowed; a few methods' parameter edge cases remain `unknown`.
  Evidence: `.ai-context/reconstruction/api-contracts.md:106-108`.
- `Q-3` (`schema`) — Some responses are only visible as a builder function, so the
  exact JSON field set is `unknown`; scenarios assert status and shape only.
  Evidence: `.ai-context/reconstruction/api-contracts.md:103-105`.
- `Q-4` (`provenance`) — Whether a `PROPOSED-test` scenario is promoted to a
  mandatory gate is a program decision for the rebuild team. Evidence:
  `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:255-263`.
- `Q-5` (`environment`) — Live external-service contracts (Spotify anonymous
  endpoint, Deezer GraphQL, lrclib/NetEase/Kugou) were recorded from code, not
  verified against the live services, so provider-shape assertions are behavioural,
  not byte-exact. Evidence: `.ai-context/reconstruction/index.md:168`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/index.md` | 127, 168 |
| `.ai-context/reconstruction/api-contracts.md` | 40-55, 57-84, 92-99, 101-111 |
| `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md` | 26-51, 138-176, 236-263 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32 |
| `.ai-context/reconstruction/functional-capabilities.md` | 9-207 |
| `.ai-context/reconstruction/business-workflows.md` | 6-86 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
