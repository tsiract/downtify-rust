# Verification and Acceptance

> **Purpose.** This document states how a rebuild team verifies each area against
> the contract documents, because the original must be assumed **gone** and cannot
> be diffed against. Verification is **contract-based**: interface conformance
> (`API-*`), security conformance (`SEC-*`), rule conformance (`RULE-*`),
> persistence and startup resumption, failure behaviour, and the two hard parity
> checks that a "clean rewrite" most often breaks — **tag byte-parity** and the
> **Subsonic 200-error** convention. Each check is a record (`RG-VER-*`) with the
> observable assertion, the governing document, and the evidence.
>
> Evidence base: `api-contracts*` (`API-*`), `security-requirements.md` (`SEC-*`),
> `functional-capabilities.md` (`RULE-*`), `data-contracts.md`,
> `failure-behavior.md`, `operational-requirements.md`, `deployment-architecture.md`.

## Scope

- **In scope:** the contract-test strategy and the acceptance records `RG-VER-01` …
  `RG-VER-14`; the cross-checking procedure that uses the package's own docs.
- **Out of scope:** the readiness gates (`01`), the build order (`02`) and the
  per-capability recipes (`03`); migration verification (`05`).
- **Compatibility target:** behavioural equivalence against the contract documents.
  Where a schema is `unknown`, the check asserts the documented behaviour, not an
  invented schema.

## Verification strategy

Because the source is assumed gone, a rebuild MUST verify against the contract
documents, not against the original binary. Five families of check, applied per
area:

- **Interface conformance** — every `API-*` operation answers with the documented
  method, auth scope and success/error shape, including Subsonic's 200-error
  convention. Evidence: `.ai-context/reconstruction/api-contracts.md:40-55,92-99`.
- **Rule conformance** — every `RULE-*` holds under test (e.g. "an unlisted route
  requires admin" → assert every route is listed). Evidence:
  `.ai-context/reconstruction/functional-capabilities.md:6-44`.
- **Persistence conformance** — every store in `data-contracts.md` round-trips, and
  a restart resumes queue/upgrade/monitor without loss. Evidence:
  `.ai-context/reconstruction/data-contracts.md:96-104`,
  `.ai-context/reconstruction/deployment-architecture.md:157-197`.
- **Failure conformance** — each case in `failure-behavior.md` produces the stated
  outcome. Evidence: `.ai-context/reconstruction/failure-behavior.md:3-208`.
- **Security conformance** — each `SEC-*` has an observable check. Evidence:
  `.ai-context/reconstruction/security-requirements.md:1-166`.

**Cross-checking without the source.** Where behaviour could differ, re-derive from
the upstream project's public documentation under `docs/`: `how-it-works.md`,
`api-reference.md`, `database.md`, `mobile-client-contract.md`,
`catalog-performance.md`, `queue-performance.md` and `features/*.md`. Evidence:
`.ai-context/reconstruction/index.md:20-24`.

## Acceptance records

| ID | Area | Check family | Governing documents |
| --- | --- | --- | --- |
| `RG-VER-01` | Interface conformance (`API-*`) | interface | `api-contracts.md`, `api-contracts/*` |
| `RG-VER-02` | Security conformance (`SEC-*`) | security | `security-requirements.md` |
| `RG-VER-03` | Rule conformance (`RULE-*`) | rule | `functional-capabilities.md` |
| `RG-VER-04` | Persistence round-trip (`DATA-*`) | persistence | `data-contracts.md` |
| `RG-VER-05` | Startup resumption | persistence | `deployment-architecture.md` |
| `RG-VER-06` | Failure conformance | failure | `failure-behavior.md` |
| `RG-VER-07` | Subsonic 200-error parity | interface | `api-contracts/15-subsonic.md`, `known-deviations.md` DEV-02 |
| `RG-VER-08` | Tag byte-parity | parity | `integration-contracts.md` INT-04/07, `target-architecture.md` |
| `RG-VER-09` | Authorization model parity | security | `authorization-model.md` |
| `RG-VER-10` | Concurrency/loop model parity | failure | `operational-requirements.md` |
| `RG-VER-11` | Deployment/topology parity | interface | `deployment-architecture.md` |
| `RG-VER-12` | Header/edge conventions parity | interface | `api-contracts/01-system-health-and-conventions.md` |
| `RG-VER-13` | Web-UI behavioural parity | interface | `web-frontend.md`, `web-frontend/*` |
| `RG-VER-14` | External-service degradation | failure | `external-services.md`, `integration-contracts.md` |

---

### `RG-VER-01` — Interface conformance (`API-*`)

**Assert.** Every documented operation answers with the recorded method, the
recorded auth scope and the recorded success/error status shape. Each `API-*`
sub-document carries a per-operation table a rebuild MUST turn into a contract
test. A non-listed route MUST fall to `admin` (default-deny), not to open. Evidence:
`.ai-context/reconstruction/api-contracts.md:57-84,101-111`.

---

### `RG-VER-02` — Security conformance (`SEC-*`)

**Assert.** Each `SEC-*` has an observable check: a hash-only secret store; a
constant-time comparison that does not short-circuit; no secret in `settings.json`,
backups or logs; wildcard CORS **without** credentials; single-use WS tickets;
fail-closed destructive operations with stable private failure codes. Evidence:
`.ai-context/reconstruction/security-requirements.md:9-166`.

---

### `RG-VER-03` — Rule conformance (`RULE-*`)

**Assert.** Each `RULE-*` in `functional-capabilities.md` holds under test — for
example "an unlisted route requires admin" is proven by asserting every registered
route appears in the route table (see `RG-VER-09`). Evidence:
`.ai-context/reconstruction/functional-capabilities.md:17-40`,
`.ai-context/reconstruction/authorization-model.md:38-77`.

---

### `RG-VER-04` — Persistence round-trip (`DATA-*`)

**Assert.** Every store in `data-contracts.md` (`DATA-01` … `DATA-06`) round-trips:
write, read-back, restart, read-back. UTC-text timestamps; JSON-in-text blobs; the
**content key** — not the path — is the file↔catalog join key, so a move does not
create a duplicate row. Evidence:
`.ai-context/reconstruction/data-contracts.md:25-45,96-104`.

---

### `RG-VER-05` — Startup resumption

**Assert.** The startup order is load-bearing and idempotent: a restart resumes the
**download queue**, the **library upgrade** and the **YouTube upgrade**, each
independently and non-fatally; the reconcile log is seeded **before** the monitor
sweep; the process answers `/api/health` only after the pre-`yield` steps complete.
Kill the process mid-download, mid-upgrade and mid-sweep, restart, and assert no
loss or corruption. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:157-197`,
`.ai-context/reconstruction/operational-requirements.md:21-27`.

---

### `RG-VER-06` — Failure conformance

**Assert.** Each case in `failure-behavior.md` produces the stated outcome:
failures degrade one capability and never the server; nothing is silently lost;
startup failures are non-fatal and retried next start; background loops are
independent; the monitor retries failing songs on the never-give-up backoff
(`wait = failing / 4`, clamped `1 h` … `7 days`); a changed condition resets all
waits. Evidence: `.ai-context/reconstruction/failure-behavior.md:9-20,101-118`.

---

### `RG-VER-07` — Subsonic 200-error parity (hard parity)

**Assert.** A **failed** Subsonic call answers **HTTP 200** with a document whose
`status` is `"failed"` and an `error {code, message}`. `WRONG_CREDENTIALS` is 40,
`CONFLICTING_AUTH` 43, `NOT_AUTHORIZED` 50; the account password is rejected (only
the app password works); a `FastAPI`-style `HTTPException` is translated
(`404`→`NOT_FOUND`, `401/403`→`NOT_AUTHORIZED`, else `GENERIC`); `getOpenSubsonicExtensions`
is the only public method. This is the single most likely "clean fix" to break real
Subsonic apps. Evidence:
`.ai-context/reconstruction/api-contracts/15-subsonic.md:97-141`,
`.ai-context/reconstruction/known-deviations.md:21-32`.

---

### `RG-VER-08` — Tag byte-parity (hard parity)

**Assert.** Tag output is equivalent at the frame level: title, all credited
artists, album artist, compilation, album, year, track number, JPEG cover, plain +
synced lyrics, explicit mark, optional ReplayGain. Lyrics attach per container
(`SYLT`/`USLT` for MP3, `LYRICS` for FLAC/Vorbis/Opus, `©lyr` for M4A); ISRC as
`TSRC`/`ISRC`; **no MusicBrainz IDs** are written. A different tag library
(e.g. `lofty` instead of mutagen) MUST be verified against these rules, because a
different writer can silently rename or drop a frame. Evidence:
`.ai-context/reconstruction/integration-contracts.md:96-127`,
`.ai-context/reconstruction/target-architecture.md:124-131`.

---

### `RG-VER-09` — Authorization model parity (hard parity)

**Assert.** The scope total order is `public < client < user < admin`; access is
`held >= needed`; the route table's **first match wins** and anything unlisted needs
`admin`; a test asserts **every registered route appears in the table**. Cookie is
`downtify_session` (HttpOnly, sliding 30 days); device token `dtfy_<id>_<secret>`
stored SHA-256; a signed URL signs `method + path + sorted query`; a WS ticket is
single-use; pairing TTL is 300 s. Evidence:
`.ai-context/reconstruction/authorization-model.md:25-137`,
`.ai-context/reconstruction/security-requirements.md:39-50,68-81`,
`.ai-context/reconstruction/target-architecture.md:108-121`.

---

### `RG-VER-10` — Concurrency / loop model parity

**Assert.** Every recurrent job is an in-process task started after the stores open
and cancelled on shutdown; a crashed loop does not stop the server or another loop;
served-byte counters are buffered and flushed (never lost on a normal shutdown);
the disk guard pauses (never fails) downloads; the download and monitor paths share
one semaphore. Evidence:
`.ai-context/reconstruction/operational-requirements.md:11-27,54-66,184-189`,
`.ai-context/reconstruction/failure-behavior.md:14-20`.

---

### `RG-VER-11` — Deployment / topology parity

**Assert.** One container, one process, one HTTP origin; two volumes (`/downloads`,
`/data`) with the two-volume split as a contract (no state in the image layer);
`EXPOSE 8000`; the `/api/health` probe; the env surface; the pinned public DNS in
compose; outbound egress through the proxy policy. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:11-22,53-102,126-155,207-221`,
`.ai-context/reconstruction/security-requirements.md:145-150`.

---

### `RG-VER-12` — Header / edge conventions parity

**Assert.** Responses ≥ 1000 bytes are gzip-compressed (level 4); the five named
JSON list paths emit `ETag` and answer `304`; CORS allows any origin with
`allow_credentials=False` and exposes `Accept-Ranges, Content-Length,
Content-Range, ETag, X-Downtify-Transcoded`; long-running operations answer `202`
with a pollable job id; a denied WebSocket is closed `4401` before accept. Evidence:
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:76-78,148-167`.

---

### `RG-VER-13` — Web-UI behavioural parity

**Assert.** The rebuilt UI reproduces the observable behaviour, not the code: the
route paths **and route names** (a deep-link/PWA contract, including the legacy
redirects), the localStorage keys and URL/query state, and the desktop↔mobile
**behaviour switch** at the `md` breakpoint. A rebuild MAY choose a store library
but MUST reproduce the observable persistence. Evidence:
`.ai-context/reconstruction/web-frontend.md:74-95`.

---

### `RG-VER-14` — External-service degradation

**Assert.** Each optional integration is off-and-inert until enabled and degrades
one capability only: a preferred source failing falls to the next quality band; a
lyrics/cover provider failing falls to the next provider without failing the
download; slskd/Deemix/Navidrome being offline leaves other capabilities intact;
test buttons report success/failure without echoing exception text. Evidence:
`.ai-context/reconstruction/external-services.md:223-240`,
`.ai-context/reconstruction/integration-contracts.md:311-327`,
`.ai-context/reconstruction/failure-behavior.md:51-75`.

## Compatibility & deviations

- **Contract tests beat binary diffs.** A rebuilt implementation MUST be accepted on
  the contract documents, not on "it behaves like the old binary on my machine",
  because the old binary is assumed deleted. Evidence:
  `.ai-context/reconstruction/index.md:5-8`.
- **Two hard parity checks gate acceptance.** `RG-VER-07` (Subsonic 200-error) and
  `RG-VER-08` (tag byte-parity) MUST pass before a compatibility claim; both are
  places where a rewrite silently diverges. Evidence:
  `.ai-context/reconstruction/target-architecture.md:122-147`.
- **`unknown` schemas.** Where a response schema is only a builder function
  (`RG-UNK-09`), the test asserts behaviour and the documented status, not an
  invented field set. Evidence: `.ai-context/reconstruction/api-contracts.md:101-111`.
- **The route-table test is mandatory.** "Every route is listed" MUST be an
  executable test, or the default-deny guarantee is unproven. Evidence:
  `.ai-context/reconstruction/authorization-model.md:38-45`.

## Open questions

- `Q-1` — The acceptance criteria are not yet written as Given/When/Then
  (`AC-*`, not-yet-investigated); the `RG-VER-*` checks are the current substitute.
  Evidence: `.ai-context/reconstruction/index.md:79`.
- `Q-2` — Non-functional acceptance (latency, throughput) cannot be asserted because
  the performance claims were not measured (`NFR-*`). Evidence:
  `.ai-context/reconstruction/index.md:78`.
- `Q-3` — Whether a state-machine formalisation (`RG-UNK-01`) is required as an
  acceptance gate is a program decision. Evidence:
  `.ai-context/reconstruction/index.md:77`.

## Evidence index

| Path | Lines |
| --- | --- |
| `.ai-context/reconstruction/api-contracts.md` | 40-99, 101-111 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 76-78, 148-167 |
| `.ai-context/reconstruction/api-contracts/15-subsonic.md` | 97-141 |
| `.ai-context/reconstruction/security-requirements.md` | 9-166 |
| `.ai-context/reconstruction/authorization-model.md` | 25-137 |
| `.ai-context/reconstruction/functional-capabilities.md` | 6-44 |
| `.ai-context/reconstruction/data-contracts.md` | 7-104 |
| `.ai-context/reconstruction/deployment-architecture.md` | 11-22, 53-102, 126-197, 207-221 |
| `.ai-context/reconstruction/failure-behavior.md` | 3-208 |
| `.ai-context/reconstruction/operational-requirements.md` | 11-27, 54-66, 184-189 |
| `.ai-context/reconstruction/integration-contracts.md` | 96-127, 311-327 |
| `.ai-context/reconstruction/external-services.md` | 223-240 |
| `.ai-context/reconstruction/known-deviations.md` | 21-32 |
| `.ai-context/reconstruction/target-architecture.md` | 108-147 |
| `.ai-context/reconstruction/web-frontend.md` | 74-95 |
| `.ai-context/reconstruction/index.md` | 5-8, 20-24, 77-79 |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
