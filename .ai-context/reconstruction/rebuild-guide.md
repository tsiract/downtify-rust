# Rebuild Guide — index

> **Purpose.** This is the stable entry point for the rebuild: how an independent
> team rebuilds Downtify's required behavior without the original source. It links
> the rebuild's scope and readiness gates, the ordered build plan, the
> per-capability recipes, the verification strategy and the migration/cutover path,
> and states the readiness ceiling of the whole package. This file is the index; the
> detail lives in the numbered sub-documents in `rebuild-guide/`.
>
> Evidence base: this reconstruction package (`.ai-context/reconstruction/`).

## Read order

Read the sub-documents in order. Before them, read the behaviour contracts in the
package root (`index.md`, `product-overview.md`, `functional-capabilities.md`,
`business-workflows.md`, `domain-model.md`, `data-contracts.md`, `api-contracts.md`,
`integration-contracts.md`, `external-services.md`, `authorization-model.md`,
`security-requirements.md`, `deployment-architecture.md`,
`operational-requirements.md`, `failure-behavior.md`, `known-deviations.md`,
`web-frontend.md`, `target-architecture.md`).

## Sub-documents

| File | Covers | RG-* ids |
| --- | --- | --- |
| [01-scope-and-readiness-gates.md](rebuild-guide/01-scope-and-readiness-gates.md) | The "code is deleted" test; what is being rebuilt; the target-stack decisions (PROPOSED); the readiness gates; the unknowns that block a readiness claim | `RG-GATE-01`…`RG-GATE-19`, `RG-UNK-01`…`RG-UNK-10` |
| [02-build-order.md](rebuild-guide/02-build-order.md) | The ordered build plan and the parity checkpoint at each step | `RG-STEP-01`…`RG-STEP-10` |
| [03-per-capability-build-recipes.md](rebuild-guide/03-per-capability-build-recipes.md) | One recipe per capability area: what to build and the governing contract documents | `RG-RECIPE-01`…`RG-RECIPE-15` |
| [04-verification-and-acceptance.md](rebuild-guide/04-verification-and-acceptance.md) | Contract-based verification: interface/security/rule/persistence/failure conformance, tag byte-parity, Subsonic 200-error, startup resumption | `RG-VER-01`…`RG-VER-14` |
| [05-migration-and-cutover.md](rebuild-guide/05-migration-and-cutover.md) | Migrating an existing install (SQLite↔PostgreSQL markers, data migration, `settings.json`), secrets/filesystem carry-over, cutover and rollback | `RG-MIG-01`…`RG-MIG-06` |

## Build order in one line

**skeleton/config/deploy/health/logging → persistence+auth → download → serving/WS
→ monitor → subsonic → integrations**, with a parity checkpoint at every step; the
target build is `~/Projects/downtify-rust` (Rust) under the PROPOSED decisions
(embedded SQLite default; optional Valkey cache; Rust-everything with retained
yt-dlp/ffmpeg/Deno). Evidence:
`.ai-context/reconstruction/rebuild-guide/02-build-order.md`,
`.ai-context/reconstruction/target-architecture.md:3-14`.

## Compatibility & deviations

- **The readiness claim is deliberately withheld.** Gates `RG-GATE-11`…`RG-GATE-14`
  and `RG-GATE-16`/`RG-GATE-17` are `FAIL` (state machines, non-functional
  requirements, acceptance criteria, CI/CD, live external-API verification,
  PostgreSQL runtime). A rebuild MAY start for the documented core but MUST NOT
  claim full equivalence until `RG-UNK-01`…`RG-UNK-07` are resolved. Evidence:
  `.ai-context/reconstruction/index.md:77-81,113-118`.
- **The Rust target is not approved.** `target-architecture.md` is PROPOSED; the
  behaviour contracts win on any conflict. Evidence:
  `.ai-context/reconstruction/target-architecture.md:3-14`.
- **Two hard parity checks gate acceptance** (Subsonic 200-error, tag byte-parity)
  plus the mandatory "every route is listed" test. Evidence:
  `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md`.
- **`known-deviations.md` are contract, not bug.** The `DEV-*` behaviours MUST be
  preserved. Evidence: `.ai-context/reconstruction/known-deviations.md:1-8`.

## Open questions

- `Q-1` — Whether a state-machine (`RG-UNK-01`), NFR (`RG-UNK-02`) or acceptance-
  criteria (`RG-UNK-03`) formalisation is required as a gate is a program decision.
  Evidence: `.ai-context/reconstruction/index.md:77-79`.
- `Q-2` — Whether the SQLite file-per-store layout is a compatibility requirement or
  an implementation detail is unresolved. Evidence:
  `.ai-context/reconstruction/data-contracts.md:23`.
- `Q-3` — Whether the rebuild must reproduce exact HTTP/Subsonic response shapes for
  binary client compatibility is treated as a compatibility constraint, but a few
  builder-function schemas are `unknown`. Evidence:
  `.ai-context/reconstruction/api-contracts.md:101-111`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/index.md` | 77-81, 113-118 |
| `.ai-context/reconstruction/target-architecture.md` | 3-14 |
| `.ai-context/reconstruction/data-contracts.md` | 23 |
| `.ai-context/reconstruction/api-contracts.md` | 101-111 |
| `.ai-context/reconstruction/known-deviations.md` | 1-8 |
| `.ai-context/reconstruction/rebuild-guide/02-build-order.md` | (build order) |
| `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md` | (parity checks) |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
