# Scope and Readiness Gates

> **Purpose.** This document defines the test that decides whether this
> reconstruction package is complete enough for a source-free rebuild — the
> **"code is deleted" test** — enumerates the readiness gates the package must
> pass before a rebuild team starts, and lists the unresolved unknowns that block
> a readiness claim. An independent team with **no access** to
> `/Users/daisoncarino/Projects/downtify` MUST be able to build the required
> behaviour from this package alone; where that is not yet provable, this document
> says so rather than implying readiness.
>
> Evidence base: this reconstruction package (`.ai-context/reconstruction/`).

## Scope

- **In scope:** what is being rebuilt; the "code is deleted" test and its
  procedure; the readiness gates (`RG-GATE-*`); the unresolved unknowns that block
  a readiness claim (`RG-UNK-*`); the target-stack decisions this package is read
  under.
- **Out of scope:** the ordered build plan (`02-build-order.md`), the per-capability
  recipes (`03-per-capability-build-recipes.md`), the verification detail
  (`04-verification-and-acceptance.md`) and migration/cutover
  (`05-migration-and-cutover.md`).
- **Compatibility target:** behavioural equivalence with the observed system for
  every documented surface. No statement here is invented; anything not provable
  from the package is marked `unknown`.

## What is being rebuilt

A **single self-hosted service** that resolves a music link, finds and downloads
the audio, tags it, files it into a library, serves it back over HTTP/WebSocket and
a Subsonic bridge, keeps watched playlists in sync, and manages accounts —
deployable as one container with two volumes. Evidence:
`.ai-context/reconstruction/product-overview.md:3-13`,
`.ai-context/reconstruction/deployment-architecture.md:11-22`.

- Product identity (observed): "Downtify", version `3.16.1`, licence AGPL-3.0.
  Evidence: `.ai-context/reconstruction/index.md:108`.
- The rebuild target is `~/Projects/downtify-rust` (Rust). The Rust design in
  `target-architecture.md` is **PROPOSED — not observed, not approved**; the
  behaviour in this package is the contract and the Rust shape is an
  implementation choice. Evidence:
  `.ai-context/reconstruction/target-architecture.md:3-14`.

### Target-stack decisions under which this package is read

These are **DECISIONS, labelled PROPOSED (not observed)**. They shape the build
order and migration notes only; they do **not** change any behavioural contract.

- **PROPOSED:** an **embedded SQLite** datastore is the default persistence for the
  rebuild; PostgreSQL remains an optional backend. (Observability note: the
  observed system already defaults to SQLite and keeps PostgreSQL opt-in.)
  Evidence: `.ai-context/reconstruction/deployment-architecture.md:106-124`.
- **PROPOSED:** an **optional Valkey cache** MAY be added for hot read paths. The
  observed system has **no external cache**; a rebuild MUST keep behaviour
  identical when the cache is absent. Evidence:
  `.ai-context/reconstruction/deployment-architecture.md:11-22`.
- **PROPOSED:** a **Rust-everything** implementation with the external tools
  **retained** (yt-dlp, ffmpeg, Deno) shipped as subprocesses, exactly as the
  observed image ships them. Evidence:
  `.ai-context/reconstruction/target-architecture.md:18-19,77`,
  `.ai-context/reconstruction/deployment-architecture.md:27-42`.

## The "code is deleted" test

**Statement.** Assume `/Users/daisoncarino/Projects/downtify` is deleted before the
rebuild team starts. Hand them **only** `.ai-context/reconstruction/`. The package
passes the test when an independent team can (a) implement every required behaviour
without reading the original source, (b) reproduce every parity-critical constant
from prose alone, and (c) verify their build against the contract documents rather
than against the original binary.

`RG-GATE-01` — **No source code in the package.** The package MUST contain no
source code, no secrets and no long excerpts; only behaviour and evidence lines.
State: PASS. Evidence: `.ai-context/reconstruction/index.md:17`.

`RG-GATE-02` — **Evidence is present for every material statement.** Every
statement MUST carry an `Evidence:` line or be marked `unknown`. State: PASS for
the generated documents; a handful of `unknown, see <file>` markers remain by
design. Evidence: `.ai-context/reconstruction/index.md:22-24,113-118`.

### Test procedure

1. **Isolate.** Give the team a copy of `.ai-context/reconstruction/` with the
   repository and any other source access removed.
2. **Attempt the headline flow** (`WF-01`): paste a link, get a tagged file.
   Evidence: `.ai-context/reconstruction/business-workflows.md:6-18`.
3. **Reproduce the parity-critical constants** from prose alone (the list in
   "Parity-critical constants" below) without consulting the original.
4. **Verify against the contracts** using `04-verification-and-acceptance.md`.
5. **Record every gap** they had to assume; each recorded assumption that the
   package does not settle is a failed gate.

If any step needs the original source, the test **fails** and the responsible gate
below is not met.

### Parity-critical constants (must be recoverable from prose)

`RG-GATE-03` — The following details MUST be stated explicitly somewhere in the
package, because a "clean rewrite" can silently change each one:

- session cookie name `downtify_session`, device-token prefix `dtfy_`, signed-URL
  inputs (`method + path + sorted query`), WS single-use ticket, pairing TTL 300 s
  — Evidence: `.ai-context/reconstruction/authorization-model.md:93-137`,
  `.ai-context/reconstruction/target-architecture.md:110-121`.
- Subsonic error convention: HTTP **200** with an in-body failed status — Evidence:
  `.ai-context/reconstruction/known-deviations.md:21-32`,
  `.ai-context/reconstruction/api-contracts/15-subsonic.md:97-113`.
- tag frame names (ISRC in `TSRC`/`ISRC`, lyrics in `SYLT`/`USLT`/`LYRICS`/`©lyr`;
  **no** MusicBrainz IDs) — Evidence:
  `.ai-context/reconstruction/integration-contracts.md:96-104`,
  `.ai-context/reconstruction/target-architecture.md:124-131`.
- port precedence `--port` → `DOWNTIFY_PORT`/`PORT` → `server.json` → `8000`, plus
  the `/tmp/downtify.port` write — Evidence:
  `.ai-context/reconstruction/operational-requirements.md:125-132`.
- scrypt parameters (`N=2^15, r=8, p=1`) and SHA-256 token storage — Evidence:
  `.ai-context/reconstruction/security-requirements.md:9-24`.
- the two-volume split (`/downloads`, `/data`) as a contract — Evidence:
  `.ai-context/reconstruction/deployment-architecture.md:53-73`.

State: PASS — all the above are documented.

## Readiness gates

Each gate is a precondition for a readiness claim. A gate is `PASS`, `PARTIAL`
(claimable with a recorded caveat) or `FAIL` (blocks the claim). Ratings below are
**documented** from the package's own status markers, not measured at runtime.

| ID | Gate | State | Basis |
| --- | --- | --- | --- |
| `RG-GATE-01` | No source/secrets/excerpts in the package | PASS | `index.md:17` |
| `RG-GATE-02` | Evidence or `unknown` on every material statement | PASS | `index.md:22-24` |
| `RG-GATE-03` | Parity-critical constants recoverable from prose | PASS | `authorization-model.md`, `known-deviations.md`, `integration-contracts.md`, `operational-requirements.md`, `security-requirements.md` |
| `RG-GATE-04` | Wire contracts (native API) complete | PASS | `api-contracts.md:64-84`, `api-contracts/*` |
| `RG-GATE-05` | Authorization / scope model documented | PASS | `authorization-model.md:25-179` |
| `RG-GATE-06` | Persistence model documented | PASS | `data-contracts.md:7-104` |
| `RG-GATE-07` | Deployment / runtime / startup order documented | PASS | `deployment-architecture.md:157-197` |
| `RG-GATE-08` | Failure behaviour per capability documented | PASS | `failure-behavior.md:3-208` |
| `RG-GATE-09` | Web UI specified as behaviour | PASS | `web-frontend.md:1-104` |
| `RG-GATE-10` | Subsonic bridge specified to re-implementation depth | PASS | `api-contracts/15-subsonic.md:1-348` |
| `RG-GATE-11` | State machines formalised | FAIL | `STATE-*` — not-yet-investigated (`index.md:77`) |
| `RG-GATE-12` | Non-functional requirements measured | FAIL | `NFR-*` — not-yet-investigated (`index.md:78`) |
| `RG-GATE-13` | Acceptance criteria written (Given/When/Then) | FAIL | `AC-*` — not-yet-investigated (`index.md:79`) |
| `RG-GATE-14` | CI/CD and release documented | FAIL | `.github/workflows/*` unread (`index.md:80`) |
| `RG-GATE-15` | Evidence moved to a controlled annex, opaque `EV-*` ids only | PARTIAL | Clean-room caveat; annex not yet split out (`index.md:17`) |
| `RG-GATE-16` | Live external-API contracts verified against the services | FAIL | recorded from code, not live (`index.md:115`, `external-services.md:242-249`) |
| `RG-GATE-17` | Runtime behaviour under PostgreSQL contention verified | FAIL | statically read only (`index.md:113`) |
| `RG-GATE-18` | YouTube anti-bot player-client ordering confirmed | PARTIAL | observed in docs; needs confirmation (`index.md:114`) |
| `RG-GATE-19` | SQLite→PostgreSQL migration walked end-to-end | PARTIAL | documented, not executed (`index.md:117`) |

No readiness claim is made for `RG-GATE-11` … `RG-GATE-14` and `RG-GATE-16`,
`RG-GATE-17`. See the next section. Gates 15, 18 and 19 are `PARTIAL`: the
behaviour is claimable, but the caveat MUST be carried into the rebuild plan.

## Unknowns blocking a readiness claim

These unknowns are the reason a readiness claim is **not** made for the whole
surface. Each MUST be resolved (or explicitly accepted as a non-goal) before the
goal of "full behavioural equivalence" is asserted. They restate and group the
package's own open unknowns.

| ID | Unknown | Blocks | Source |
| --- | --- | --- | --- |
| `RG-UNK-01` | No canonical state machine for queue/watch/upgrade/trash | `RG-GATE-11` | `index.md:77` |
| `RG-UNK-02` | Performance claims in `docs/*performance.md` not measured | `RG-GATE-12` | `index.md:78` |
| `RG-UNK-03` | Behaviour under PostgreSQL contention only read statically | `RG-GATE-17` | `index.md:113` |
| `RG-UNK-04` | Exact YouTube anti-bot player-client ordering needs confirmation against `downtify/sources/ytdlp/` | `RG-GATE-18` | `index.md:114` |
| `RG-UNK-05` | Live external API shapes (Spotify embed, Deezer `pipe.deezer.com`, lrclib/NetEase/Kugou) not verified live | `RG-GATE-16` | `index.md:115` |
| `RG-UNK-06` | Doctor AI/LLM provider and its data handling not fully traced | `RG-GATE-16` | `index.md:116` |
| `RG-UNK-07` | SQLite→PostgreSQL migration copying semantics documented, not executed | `RG-GATE-19` | `index.md:117` |
| `RG-UNK-08` | Exact web responsive breakpoint value (`md`/`48rem`/`900px` disagree); locale-bundle completeness; global touch gestures | `RG-GATE-09` (caveat) | `index.md:118`, `web-frontend.md:87-95` |
| `RG-UNK-09` | Response JSON schemas where only a builder function is visible (aggregate listings, reconcile results, job documents) | schema-equivalence only | `api-contracts.md:101-111` |
| `RG-UNK-10` | Radio (`/api/v1/radio`) upstream/provider not identified | `RG-GATE-04` (caveat) | `external-services.md:242-249` |

**Readiness rule.** A rebuild MAY start now for the documented core (`CAP-01` …
`CAP-10`). A rebuild MUST NOT claim full behavioural equivalence until
`RG-UNK-01` … `RG-UNK-07` are resolved or explicitly accepted as non-goals.
`RG-UNK-08` … `RG-UNK-10` are caveats to be carried, not blockers to starting.

## Compatibility & deviations

- **The readiness claim is deliberately not made.** This document states the
  ceiling of the package rather than implying completeness; a team that reads only
  the coverage table in `index.md` could over-trust it. Evidence:
  `.ai-context/reconstruction/index.md:77-80`.
- **"Documented" does not mean "verified".** External-service shapes and the
  PostgreSQL runtime were recorded from code, not exercised; a rebuilt behaviour
  that matches the code-recorded shape MAY still differ from the live service.
  Evidence: `.ai-context/reconstruction/external-services.md:242-249`,
  `.ai-context/reconstruction/index.md:113-117`.
- **The trash nuances are load-bearing.** Destructive-operation behaviour (fail
  closed; stable private failure codes) MUST be preserved; a "cleaner" delete path
  would deviate. Evidence: `.ai-context/reconstruction/known-deviations.md:21-32`,
  `.ai-context/reconstruction/failure-behavior.md:189-200`.
- **Deviations are traps.** The `DEV-*` records in `known-deviations.md` are the
  behaviours a rebuild is most likely to "fix" by accident; they are contract, not
  bug. Evidence: `.ai-context/reconstruction/known-deviations.md:1-8`.

## Open questions

- `Q-1` — Whether the SQLite **file-per-store** layout is a compatibility
  requirement or an implementation detail is unresolved; PostgreSQL collapses the
  stores into one database. It affects migration and backup. Evidence:
  `.ai-context/reconstruction/data-contracts.md:23`,
  `.ai-context/reconstruction/product-overview.md:68-71`.
- `Q-2` — Whether the rebuild must reproduce the exact HTTP/Subsonic response
  shapes for binary client compatibility is treated as a **compatibility
  constraint**, but the exact schema for a few builder functions is `unknown`.
  Evidence: `.ai-context/reconstruction/api-contracts.md:101-111`.
- `Q-3` — Whether a state-machine (`RG-UNK-01`) or NFR (`RG-UNK-02`) formalisation
  is required as a gate is a program decision, not derivable from the package.
  Evidence: `.ai-context/reconstruction/index.md:77-79`.
- `Q-4` — The exact breakpoint value the rebuilt UI MUST match is unresolved; the
  rebuild MUST match the *behaviour switch*, not a guessed number. Evidence:
  `.ai-context/reconstruction/web-frontend.md:87-95`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/index.md` | 17, 22-24, 77-81, 99-118 |
| `.ai-context/reconstruction/product-overview.md` | 3-13, 68-71 |
| `.ai-context/reconstruction/deployment-architecture.md` | 11-22, 27-42, 53-73, 106-124, 157-197 |
| `.ai-context/reconstruction/target-architecture.md` | 3-14, 18-19, 77, 110-131, 148-172 |
| `.ai-context/reconstruction/authorization-model.md` | 25-179 |
| `.ai-context/reconstruction/security-requirements.md` | 9-24 |
| `.ai-context/reconstruction/data-contracts.md` | 7-104 |
| `.ai-context/reconstruction/failure-behavior.md` | 3-208 |
| `.ai-context/reconstruction/known-deviations.md` | 1-32 |
| `.ai-context/reconstruction/external-services.md` | 242-249 |
| `.ai-context/reconstruction/web-frontend.md` | 1-104 |
| `.ai-context/reconstruction/integration-contracts.md` | 96-104 |
| `.ai-context/reconstruction/operational-requirements.md` | 125-132 |
| `.ai-context/reconstruction/business-workflows.md` | 6-18 |
| `.ai-context/reconstruction/api-contracts.md` | 64-84, 101-111 |
| `.ai-context/reconstruction/api-contracts/15-subsonic.md` | 1-348 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
