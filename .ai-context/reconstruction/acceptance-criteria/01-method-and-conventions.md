# Acceptance Criteria — 01 · Method and conventions

> **Purpose.** This document defines how to read, execute and judge the acceptance
> suite, and states the cross-cutting conventions every other band relies on: that a
> single HTTP origin serves all interfaces, that a caller's access is decided by a
> ranked scope with default-deny, that two **incompatible** error conventions
> coexist, and that the response edges (compression, conditional GET, CORS, async
> jobs, WebSocket denial) are fixed. It exists so the rebuild team can turn the rest
> of the suite into tests without re-deciding these shared rules. Each scenario is
> source-free: it names the observable result, not the code path.

## Scope

**Covers**

- How a scenario is structured and what the provenance labels mean.
- What "the rebuild passes" means against an assumed-deleted source
  (`rebuild-guide/04` `RG-VER-*`).
- The conventions shared by every interface family: one origin, ranked scope,
  default-deny, the two error conventions, gzip/ETag/CORS, `202` + job id, and the
  denied-WebSocket close code.
- The rule that a missing document is **not** evidence that a behaviour is absent.

**Does not cover**

- The per-area scenarios themselves (bands `AC-2xx`…`AC-6xx`).
- Non-functional acceptance (`Q-1` in the [index](../acceptance-criteria.md)).

**Band.** This file owns `AC-101`–`AC-110`. Ids are assigned once and never reused.

## Scenarios

### AC-101 — One origin serves every interface family

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `API-*` (interface overview), `RG-VER-11`
**GIVEN** a running server bound to a single HTTP origin
**WHEN** a browser, a first-party app, a third-party Subsonic player and the compiled
GUI client each connect
**THEN** all four are served from that one origin: the Web/App JSON API under
`/api/...`, the library file routes outside `/api` (`/list`, `/tracks`, `/media/...`,
`/cover`, `/lyrics`, `/delete`), the Subsonic surface under `/rest/<method>`, and the
single WebSocket at `/api/ws` — with the compiled GUI mounted at `/` and library
audio at `/downloads`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts.md:18-38`

### AC-102 — A caller's access is decided by a ranked scope with `held >= needed`

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `SEC-AUTH-02`, `RG-VER-09`
**GIVEN** a request that has been resolved to exactly one principal holding one scope
**WHEN** the route's required scope is compared against the held scope over the total
order `public < client < user < admin`
**THEN** the request is allowed **iff** `held >= needed`; otherwise it is denied by
the denial semantics of `AC-208`.

*Technology record.* The order is a total order and the comparison is a plain `>=`;
there is no per-permission ACL. Evidence:
`.ai-context/reconstruction/authorization-model/02-roles-and-scope-model.md`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts.md:46-48`

### AC-103 — Default-deny: an unlisted protected path requires `admin`

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `SEC-AUTH-02a`, `RULE-*` (unlisted-route rule), `RG-VER-01`
**GIVEN** a request to a path under one of the protected prefixes
(`/api/`, `/downloads/`, `/media/`, `/tracks`, `/list`, `/playlists`, `/lyrics`,
`/cover`, `/playlist-cover`, `/delete`, `/docs`, `/redoc`, `/openapi.json`, `/rest/`)
**WHEN** no ordered routing rule matches it
**THEN** the needed scope falls to `admin` (fail-closed), never to open; the concrete
"every registered route is listed" proof is `AC-209`.

**Source:** Evidence: `.ai-context/reconstruction/authorization-model/03-route-authorization-table.md:29-43`

### AC-104 — Two error conventions coexist and are never unified

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `DEV-02`, `RG-VER-07`
**GIVEN** the same failing condition (e.g. insufficient authorization) reached
through two different surfaces
**WHEN** a native `/api` call fails
**THEN** it answers a real HTTP error status (e.g. `401`/`403`);
**AND WHEN** a Subsonic `/rest/<method>` call fails
**THEN** it answers **HTTP `200`** with a document whose `status` is `"failed"` and an
`error {code, message}` — the canonical Subsonic assertion is `AC-501`.

**Source:** Evidence: `.ai-context/reconstruction/known-deviations.md:21-32`

### AC-105 — Responses at or above 1000 bytes are gzip-compressed

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `RG-VER-12`
**GIVEN** a client that advertises `Accept-Encoding: gzip`
**WHEN** the response body is ≥ 1000 bytes
**THEN** the body is gzip-compressed at level 4; a body under 1000 bytes is left
uncompressed.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:150`

### AC-106 — Named JSON list paths emit `ETag` and answer `304`

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `RG-VER-12`
**GIVEN** any of the five named JSON list paths `/tracks`, `/playlists`,
`/api/library/albums`, `/api/library/artists`, `/api/library/summary`
**WHEN** a client re-requests with `If-None-Match` equal to the previously returned
strong `ETag`
**THEN** the server answers `304` with the same `ETag` and an empty body; a first
request returns `200` with a freshly computed strong `ETag`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:77,153-157`

### AC-107 — CORS allows any origin but never credentials, and exposes a fixed header set

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `SEC-10`, `DEV-06`, `RG-VER-12`
**GIVEN** a cross-origin request
**WHEN** the browser evaluates the CORS response
**THEN** the origin is allowed for any value, `allow_credentials` is **false** (so the
wildcard is not a credentials-bearing CSRF vector), and the exposed headers include
`Accept-Ranges, Content-Length, Content-Range, ETag, X-Downtify-Transcoded`.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:76,158-160`

### AC-108 — A long-running operation answers `202` with a pollable job id

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `API-05` (async answers), `RG-VER-12`
**GIVEN** a request that starts long-running work rather than completing inline
**WHEN** the server accepts the request
**THEN** it answers `202` with a job id (or the batch's `job_ids`) that the client can
poll to completion, instead of blocking.

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md:65`

### AC-109 — A denied WebSocket is closed with code `4401` before accept

**Provenance:** derived-from-observation · **Band:** 01
**Verifies:** `FAIL-303`, `RG-VER-12`
**GIVEN** a WebSocket connection to `/api/ws` that the middleware denies
**WHEN** the handshake is attempted
**THEN** the server closes it with code `4401` **before** `accept()`; the socket is
never upgraded. (Distinct from the `4401` used at sign-out; see `AC-612`.)

**Source:** Evidence: `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:136`

### AC-110 — A missing document is not evidence that a behaviour is absent

**Provenance:** PROPOSED-test · **Band:** 01
**Verifies:** `RG-VER-01`…`RG-VER-14`, `index.md` coverage table
**GIVEN** an implementer who finds no dedicated sub-document for a behaviour they
must rebuild
**WHEN** they decide whether the behaviour is required
**THEN** they MUST derive it from the nearest governing document listed in the
package index (a capability `CAP-*`, a workflow `WF-*`, or an interface `API-*`) and
MUST NOT treat the absence of a sub-document as proof the behaviour does not exist;
where no governing document pins the outcome, the clause is `unknown` (`Q-1`…`Q-5`,
[index](../acceptance-criteria.md)).

**Source:** Evidence: `.ai-context/reconstruction/index.md:27-129`

## Compatibility & deviations

- **Two error conventions** (`AC-104`) are the single most likely thing a "clean
  rewrite" unifies by mistake; unifying them breaks real Subsonic clients. Evidence:
  `.ai-context/reconstruction/known-deviations.md:21-32`.
- **Wildcard CORS with cookie auth** looks unsafe in review but is safe only because
  `allow_credentials=False`; a rebuild MUST keep one of the two safe postures and
  never enable both. Evidence: `.ai-context/reconstruction/known-deviations.md:66-76`.
- **`503` on `/api/health` is narrow** — only an unreachable PostgreSQL backend, not
  SQLite; the full assertion is `AC-602`.

## Open questions

- `Q-1` (`non-functional`) — No latency/throughput acceptance is possible;
  performance was never measured. Evidence: `.ai-context/reconstruction/index.md:127`.
- `Q-4` (`provenance`) — Whether `PROPOSED-test` scenarios become mandatory gates is
  a program decision. Evidence:
  `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md:255-263`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/api-contracts.md` | 18-55 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 76-77, 136, 150-160 |
| `.ai-context/reconstruction/api-contracts/05-downloads-and-queue.md` | 65 |
| `.ai-context/reconstruction/authorization-model/03-route-authorization-table.md` | 29-43 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32, 66-76 |
| `.ai-context/reconstruction/index.md` | 27-129 |
| `.ai-context/reconstruction/rebuild-guide/04-verification-and-acceptance.md` | 255-263 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
