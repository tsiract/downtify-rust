# Target Architecture 03 — Technology Mapping

> **Status: PROPOSED. Not observed, not approved.** A design opinion for
> `~/Projects/downtify-rust`, not a finding about the existing system.
>
> **Purpose.** This sub-document is the full responsibility → Rust-technology
> matrix: for each contract responsibility (a `RES-*`, a `SEC-*`, a `DATA-*`, an
> `API-*` concern), it names the concrete Rust technology proposed to carry it,
> once, with the parity risk that the swap introduces. It also states explicitly
> **which external tools the rebuild retains** because no mature Rust equivalent
> exists. The team needs this to choose its dependency set up front and to know
> where "a clean rewrite" can silently change observable behaviour.

## Stable-ID registry

| ID | Record | Classification |
| --- | --- | --- |
| TA-301 | HTTP + WebSocket server: `axum` + `tower` + `tokio` | proposed |
| TA-302 | Middleware: `tower-http` (CORS, compression, static) | proposed |
| TA-303 | ETag / JSON conditional-GET layer | proposed |
| TA-304 | Persistence: `sqlx` (`sqlite`, `postgres`) | proposed |
| TA-305 | Serialization: `serde` + `serde_json` | proposed |
| TA-306 | Outbound HTTP: `reqwest` (+ `rustls`, proxy) | proposed |
| TA-307 | Password KDF: `scrypt` (parity-frozen parameters) | proposed |
| TA-308 | Tokens / hashing / constant-time compare: `sha2`, `hmac`, `subtle`, `rand` | proposed |
| TA-309 | Sessions / tickets / pairing: `downtify-auth` | proposed |
| TA-310 | OIDC: `openidconnect` or `jsonwebtoken` + JWKS | proposed |
| TA-311 | Logging + redaction: `tracing` family | proposed |
| TA-312 | Config / env / `.env`: `dotenvy` + `envy` (or `figment`) | proposed |
| TA-313 | CLI subcommands: `clap` | proposed |
| TA-314 | Audio tags: `lofty` | proposed |
| TA-315 | Audio decode: `symphonia` | proposed |
| TA-316 | Loudness / ReplayGain: `ebur128` | proposed |
| TA-317 | Cover art / images: `image` | proposed |
| TA-318 | Cache / coordination client: `fred` or `redis` (Valkey) | proposed |
| TA-319 | Subprocess drivers: `tokio::process` | proposed |
| TA-320 | mDNS: `mdns-sd` | proposed |
| TA-321 | Time / scheduling: `tokio::time`, `chrono`/`time` | proposed |
| TA-322 | Retained external tools: `yt-dlp`, `ffmpeg`/`ffprobe`, Deno | proposed |

## Scope

In scope: the technology matrix, the retained external tools and their pinning,
and the parity-risk notes that attach to specific swaps. Out of scope: the
workspace split (sub-document 02), the storage decision detail (sub-document 04),
the cache decision detail (sub-document 05), the server skeleton (sub-document 06)
and the authorization layer (sub-document 07).

## Body

### Responsibility → technology matrix (ta-301…ta-321)

The table reproduces and extends the pre-expansion §3 table. Each row names the
carrying responsibility, the proposed Rust technology, and where the swap can
change behaviour.

| Responsibility (contract) | Proposed Rust technology | Parity risk / notes |
| --- | --- | --- |
| HTTP + WS server | `axum` + `tower` + `tokio` | MUST reproduce `API-*` shapes and the observed middleware order (TA-302; sub-document 06) |
| Middleware (CORS, gzip, static) | `tower-http` (`CorsLayer`, `CompressionLayer`, `ServeDir`) | CORS `allow_origins=["*"]` with **`allow_credentials(false)`** (`SEC-10`) |
| ETag JSON cache | custom `tower` layer (+ Valkey, sub-document 05) | Same five list paths as `JsonETagMiddleware`; strong ETag = quoted `blake2b(body, digest_size=16)` |
| Persistence | `sqlx` (features `sqlite`, `postgres`, `runtime-tokio-rustls`) | One abstraction over both; migrations per backend (`DATA-*`, `DEV-05`); detail sub-document 04 |
| Serialization | `serde` + `serde_json` | Field names are part of `API-*`/`DATA-*` |
| Outbound HTTP | `reqwest` (+ `rustls`, proxy support) | MUST honour the proxy policy (`SEC-17`) |
| Password KDF | `scrypt` crate (`N=2^15, r=8, p=1`) | **Keep scrypt for parity** (`SEC-01`); argon2 would change stored hashes |
| Tokens / hashing / compare | `sha2`, `hmac`, `subtle`, `rand` | SHA-256 storage, constant-time compare (`SEC-02`); `subtle` for the constant-time requirement |
| Sessions / tickets / pairing | in `downtify-auth` | Cookie `downtify_session`, token prefix `dtfy_`, single-use ticket (`SEC-03/05/06`) |
| OIDC | `openidconnect` or `jsonwebtoken` + JWKS | Authorization Code + PKCE, verify id-token (`SEC-13`) |
| Logging + redaction | `tracing` + `tracing-subscriber` + `tracing-appender` | Custom layer applies the redactor (`SEC-12`, `OPS-15/16`) |
| Config / env / `.env` | `dotenvy` + `envy` (or `figment`) | Same env surface (`deployment-architecture.md`) |
| CLI subcommands | `clap` | `web`, `auth-reset`, `db-migrate`, trash worker |
| Audio tags | `lofty` | Mutagen equivalent; **verify frame names** (ta-314; sub-document 07) |
| Audio decode | `symphonia` | Decode for loudness/verification; **not** a transcode replacement (see retained tools) |
| Loudness / ReplayGain | `ebur128` | Must produce equivalent values to the ffmpeg-based Python path (sub-document 07) |
| Cover art / images | `image` | Sizing/format parity (cover resize never enlarges beyond master) |
| Cache / coordination | `fred` or `redis` client (Valkey) | Optional-with-fallback; sub-document 05 |
| Subprocess (yt-dlp, ffmpeg, Deno) | `tokio::process` | Tools stay external, shipped like the Dockerfile does (ta-322) |
| mDNS | `mdns-sd` | `_downtify._tcp.local.` with the version/host/port TXT record (`OPS-18`) |
| Time / scheduling | `tokio::time`, `chrono`/`time` | Loop cadences per `OPS-*` |

Evidence for the parity obligations named in the right column:
`.ai-context/reconstruction/security-requirements.md:9-165`,
`.ai-context/reconstruction/operational-requirements.md:39-118,134-162`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:148-167`,
`.ai-context/reconstruction/known-deviations.md:54-64`,
`.ai-context/reconstruction/target-architecture.md:58-79` (pre-expansion §3).

### Rust-everything: naming each technology once (ta-301…ta-321)

**TA-301 — `axum` + `tower` + `tokio`.** The server, middleware composition and
async runtime. `tokio` is multi-threaded by default where the Python server is a
single event loop, so every piece of shared mutable state becomes an explicit
`Mutex`/`RwLock`/`DashMap` with equivalent — not stronger or weaker — guarantees
(sub-document 07, parity risk 7). Evidence:
`.ai-context/reconstruction/target-architecture.md:143-146` (pre-expansion §6.7).

**TA-302 — `tower-http`.** CORS, compression and static-file serving. The CORS
configuration is frozen: wildcard origin with **no** credentials (`SEC-10`).
Compression triggers at the same threshold (responses ≥ 1000 bytes, gzip),
preserving the observed behaviour. Evidence:
`.ai-context/reconstruction/security-requirements.md:75-81`,
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:150-151`.

**TA-303 — ETag / conditional GET.** A custom `tower` layer reproduces the
`JsonETagMiddleware`: strong ETag of the buffered body, `Cache-Control: private,
no-cache`, `304` on `If-None-Match` match, non-`200` untouched, and only for the
five named list paths. The body-cache carrier MAY be Valkey (sub-document 05) but
the wire behaviour MUST be identical. Evidence:
`.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md:152-157`.

**TA-304 — `sqlx`.** Dialect-aware persistence (`sqlite`, `postgres`). Detail and
the SQLite-default/bundled decision in sub-document 04. Evidence:
`.ai-context/reconstruction/data-contracts.md:7-23`.

**TA-305 — `serde` / `serde_json`.** Serialization; field names are contract.

**TA-306 — `reqwest`.** Outbound HTTP, with the shared proxy policy applied to
every client (`SEC-17`, `RES-13`). Evidence:
`.ai-context/reconstruction/integration-contracts.md:273-282`.

**TA-307 — `scrypt`.** Password hashing at the frozen parameters `N=2^15, r=8,
p=1`. **Keep scrypt**; switching to argon2 would invalidate every stored hash.
Evidence: `.ai-context/reconstruction/security-requirements.md:9-16`.

**TA-308 — `sha2`, `hmac`, `subtle`, `rand`.** SHA-256 storage of tokens and
session ids, HMAC signing, constant-time comparison and random generation. The
`subtle` crate carries the "no short-circuit on mismatch" requirement.
Evidence: `.ai-context/reconstruction/security-requirements.md:17-44`.

**TA-309 — sessions / tickets / pairing.** Kept in `downtify-auth`; the cookie
name, token prefix and TTL constants are contract (sub-document 07).

**TA-310 — OIDC.** `openidconnect` (or `jsonwebtoken` + a JWKS cache), doing
Authorization Code + PKCE and verifying the id-token against a JWK set and a
claims registry. Evidence:
`.ai-context/reconstruction/security-requirements.md:110-116`.

**TA-311 — `tracing` family.** Unified logging with a redaction layer. The
redactor runs before emission, matching the observed "redact on every message"
requirement; the stdlib-interception concern maps to wiring the HTTP/`hyper`
access logs through the same subscriber. Evidence:
`.ai-context/reconstruction/operational-requirements.md:134-162`.

**TA-312 — `dotenvy` + `envy`.** Environment and `.env` loading with the same
variable surface. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:126-155`.

**TA-313 — `clap`.** The CLI subcommands and the in-process restart (`DEV-12`).

**TA-314 — `lofty`.** Audio tagging. This is the highest tag-parity risk: `lofty`
and mutagen differ in frame names/containers, so byte-level output MUST be
verified (sub-document 07, parity risk 1). Evidence:
`.ai-context/reconstruction/integration-contracts.md:96-106`.

**TA-315 — `symphonia`.** Audio decoding, used for measurement and verification —
not as a replacement for `ffmpeg` transcoding (see ta-322). If a format the user
requests is outside `symphonia`'s decoders, the retained `ffmpeg` path still
covers conversion. *Assumption:* the exact format matrix was not verified against
`symphonia`'s supported codecs. Evidence:
`.ai-context/reconstruction/integration-contracts.md:96-106`.

**TA-316 — `ebur128`.** Loudness analysis / ReplayGain. The Python path measures
via `ffmpeg`; the Rust path MUST produce equivalent values, so a cross-check
against the retained `ffmpeg` measurement is required (sub-document 07, parity
risk 2). Evidence:
`.ai-context/reconstruction/integration-contracts.md:96-106`.

**TA-317 — `image`.** Cover-art decode/resize/encode with the "resize but never
enlarge beyond the master" rule. Evidence:
`.ai-context/reconstruction/integration-contracts.md:118-126`.

**TA-318 — `fred` or `redis`.** The Valkey client (optional; sub-document 05).

**TA-319 — `tokio::process`.** Spawning the retained external tools with the same
staging, timeout and quiet-restart semantics. Evidence:
`.ai-context/reconstruction/operational-requirements.md:119-123`.

**TA-320 — `mdns-sd`.** Registering `_downtify._tcp.local.` with the TXT record
the first-party app reads. Evidence:
`.ai-context/reconstruction/integration-contracts.md:264-271`.

**TA-321 — `tokio::time` + `chrono`/`time`.** The background loop cadences and
scheduling semantics per `OPS-*`.

### Retained external tools (ta-322)

**TA-322 — The rebuild retains three external tools.** Where no mature Rust
equivalent exists, the pinned binaries stay, shipped the way the observed image
ships them:

| Tool | Responsibility kept external | Why retained |
| --- | --- | --- |
| `yt-dlp` | YouTube / YouTube Music acquisition (`RES-02`), self-repair (`RES-11`) | No mature Rust extractor set; the anti-bot player-client ordering and the self-repair path are themselves contract (sub-document 07, parity risk 6) |
| `ffmpeg` / `ffprobe` | Transcode, convert, and the reference loudness measurement (`RES-03`) | The authoritative transcode/measure path; `symphonia`/`ebur128` supplement but do not replace it |
| Deno | The JS runtime `yt-dlp` uses to solve YouTube signatures | Required by `yt-dlp`; the observed image ships Deno for exactly this. Evidence: `.ai-context/reconstruction/deployment-architecture.md:30-48` |

The build MUST pin these binaries (as the observed multi-stage image does) and
MUST reproduce the anti-bot player-client ordering and the self-repair /
quiet-restart path, not simplify them. Evidence:
`.ai-context/reconstruction/deployment-architecture.md:25-51`,
`.ai-context/reconstruction/target-architecture.md:140-142` (pre-expansion §6.6).

## Compatibility & deviations

- The matrix preserves the pre-expansion §3 table and adds `symphonia` (decode),
  `ebur128` (loudness) and the Valkey client (`fred`/`redis`); the retained
  external tools are unchanged from the pre-expansion §3.
- **Deliberate deviation:** the cache/coordination row introduces an optional
  Valkey dependency not present in the observed topology (sub-document 05,
  TA-125). It is off by default with an in-process fallback.
- `symphonia` does not replace `ffmpeg`; the retained-tool table is authoritative
  if the two ever disagree on a format. This is stated so the rebuild does not
  silently drop `ffmpeg`.

## Open questions

- **Q-3101.** Does `symphonia` cover every output format the download pipeline
  must decode for verification? The package does not enumerate the user
  format/bitrate matrix against `symphonia`'s codecs. *unknown*.
- **Q-3102.** Can `ebur128` reproduce the ffmpeg-based loudness values exactly, or
  within a defined tolerance? Requires a measured cross-check. *unknown*.
- **Q-3103.** Which OIDC library to standardise on (`openidconnect` vs
  `jsonwebtoken` + JWKS)? Both satisfy `SEC-13`; the choice is free (TA-120).
- **Q-3104.** Does `mdns-sd` emit a TXT record identical to `python-zeroconf`'s
  (server id, name, version, API version, port, scheme)? Not verified.

## Evidence index

| Source | Lines |
| --- | --- |
| `.ai-context/reconstruction/target-architecture.md` (pre-expansion) | 58-79, 140-146 |
| `.ai-context/reconstruction/security-requirements.md` | 9-44, 75-81, 110-116 |
| `.ai-context/reconstruction/data-contracts.md` | 7-23 |
| `.ai-context/reconstruction/integration-contracts.md` | 96-126, 264-282 |
| `.ai-context/reconstruction/operational-requirements.md` | 39-123, 134-162 |
| `.ai-context/reconstruction/api-contracts/01-system-health-and-conventions.md` | 148-167 |
| `.ai-context/reconstruction/deployment-architecture.md` | 25-51, 126-155 |
| `.ai-context/reconstruction/known-deviations.md` | 54-64 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
