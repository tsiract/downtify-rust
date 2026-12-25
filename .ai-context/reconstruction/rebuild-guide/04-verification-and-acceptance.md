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
  `RG-VER-16`; the cross-checking procedure that uses the package's own docs.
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
| `RG-VER-15` | Client conformance (Substreamer × Downtify) | interface | `api-contracts/15-subsonic.md`, `02-build-order.md` `RG-STEP-09`, `known-deviations.md` DEV-02/DEV-15 |
| `RG-VER-16` | Python test-suite parity (1:1 coverage baseline) | coverage | upstream `tests/**`, `rebuild-guide/06-python-test-parity.md`, `known-deviations.md` `UP-*` |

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

### `RG-VER-15` — Client conformance (Substreamer × Downtify)

**Assert.** A real Subsonic/OpenSubsonic client — **Substreamer** (React Native;
reference clone at `~/Projects/substreamer`) — drives the `/rest/<method>` bridge
end-to-end, and every method it calls answers the documented shape with the
**in-body** status convention. This is a *client-driven* suite: it exercises the
surface the client actually uses (`RG-STEP-09`, `RG-SUB-01`…`RG-SUB-09`), not the
whole `API-31` table. Cases (Given/When/Then) run against a **two-user** server:

- **CT-01 — playlist create name collision.** GIVEN users A and B, WHEN B calls
  `createPlaylist(name="Chill")` and A already owns `Chill`, THEN the client MUST
  see a **failed** in-body status (never a silent 200-success) and the bridge MUST
  NOT mutate A's playlist. (`DEV-15`, `RG-SUB-09`.)
- **CT-02 — public playlist visibility (cross-surface).** GIVEN A sets a playlist
  public via `updatePlaylist({public:true})`, WHEN B calls `getPlaylists`, THEN B
  sees it — **and** the same playlist MUST appear in B's **native web** playlist
  list; a playlist set public on the web MUST also appear in `getPlaylists`.
  (`RG-SUB-01`, `RG-SUB-02`, `DEV-16`.)
- **CT-03 — shares round-trip.** `createShare` → `getShares` → `updateShare` →
  `deleteShare` return real `share` objects. (`RG-SUB-03`.)
- **CT-04 — cross-device resume.** `getPlayQueueByIndex` / `savePlayQueueByIndex`
  and `reportPlayback` round-trip once the extensions are advertised. (`RG-SUB-04`.)
- **CT-05 — roles.** `getUser` reports `adminRole` / `shareRole`, so the client's
  Scan/Share UI gates correctly. (`RG-SUB-05`.)
- **CT-06 — Recently Added.** `getAlbumList2(type=newest|recent)` returns the
  documented album set; assert whether playlists appear (the `15-subsonic.md` `Q-5`
  decision).
- **CT-07 — 200-error parity.** Every failing method answers HTTP 200 with
  `status="failed"` and an `error{code,message}`. (`DEV-02`, `RG-VER-07`.)
- **CT-08 — admin sees all.** GIVEN playlists owned by several users, WHEN an admin
  lists playlists (native **and** `getPlaylists`), THEN they see every one.
  (`API-31-30`.)
- **CT-09 — sharee cannot delete; a sharee's "delete" is a leave.** GIVEN A shares a
  playlist to B, WHEN B's client lists playlists, THEN the entry MUST carry `owner=A`
  (so B's UI hides edit/delete), and WHEN B calls `updatePlaylist`, THEN the server
  MUST answer the in-body **failed** status and the playlist MUST remain. WHEN B
  calls `deletePlaylist`, THEN the playlist MUST vanish from **B's** listing only —
  it MUST remain for A and for every other sharee — and A's activity trail MUST
  record an entry naming **B** as the user who removed it (a share removal, not a
  "deleted by B"). An owner's `deletePlaylist` MUST still destroy it. A later
  re-share to B MUST succeed (a leave is not a blacklist). (`DEV-17`, `RG-SUB-10`,
  `SEC-AUTH-10d`, `SEC-12f`.)
- **CT-10 — a public playlist stays public after a leave.** GIVEN A owns a `public`
  playlist visible to N other users, WHEN one of them removes it on their side, THEN
  A's playlist MUST still report `visibility=public` (NOT a `shared` list of the
  remaining N-1), its `shared_with` MUST NOT be enumerated, the leaver MUST stop
  seeing it, and a user created **afterwards** MUST still see it. Only the owner's
  `PUT /api/library/playlists/visibility` may change visibility. (`DEV-18`,
  `RG-SUB-11`, `API-20-13`/`API-20-14`.)

**Pass criterion.** Substreamer completes each flow with no silent success on a
failed call, and the two-user isolation cases (CT-01, CT-02) hold.

### `RG-VER-16` — Python test-suite parity (1:1 coverage baseline)

**Assert.** Every Python test module under `tests/**` (≈338 modules, v3.16.1) has an
equivalent Rust test — a unit test, an integration test, or a case in an existing
`RG-VER-*` harness — so the rebuild is **coverage-for-coverage** with the original,
and then goes **beyond** it. The module→crate→record inventory is
`rebuild-guide/06-python-test-parity.md`; the suite runs under **both** SQLite and
PostgreSQL (`RG-VER-04`), matching the Python CI. The extras the rebuild MUST add
on top of Python are the client cases (`RG-VER-15`) and the bug regressions
(`UP-01`…`UP-10`, `DEV-15`…`DEV-18`). **Live status is kept in `.checkpoint.md`**
(repo root, git-ignored): the acting session records which modules are mapped and
which remain. Evidence: upstream `tests/**`,
`.github/workflows/test.yml`, `rebuild-guide/06-python-test-parity.md`.

**Criterion.** No Python `test_*.py` module is left without a Rust counterpart or a
logged justification; the two-backend run passes; every `UP-*` becomes a failing
test first, then a passing one.

---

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
- **Python coverage is the floor, not the ceiling.** `RG-VER-16` requires a 1:1
  Rust counterpart for every Python `test_*.py` module; the client cases
  (`RG-VER-15`) and the bug regressions (`UP-*`, `DEV-*`) are coverage the original
  never had. Progress on this is logged in `.checkpoint.md`. Evidence:
  `rebuild-guide/06-python-test-parity.md`.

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
| `rebuild-guide/06-python-test-parity.md` | inventory + mapping (`RG-VER-16`) |
| `downtify/tests/**` (upstream) | ≈338 Python test modules, v3.16.1 |
| `downtify/.github/workflows/test.yml` (upstream) | two-backend pytest + frontend Vitest |

Classification: observed, documented, inferred, unknown (per statement above).

Last verified: 2026-12-24 — repo at /Users/daisoncarino/Projects/downtify-rust
(`RG-VER-16` added: 1:1 Python test-suite parity; status ledger in `.checkpoint.md`).
