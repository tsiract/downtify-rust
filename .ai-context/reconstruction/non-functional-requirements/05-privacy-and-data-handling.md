# Privacy and Data Handling

> **Purpose.** What the observed system does with data that is *not* the user's
> own music: it needs **no Spotify account, no API key and no Premium** to resolve
> metadata (it scrapes a public page), it ships **no advertising and no
> third-party analytics telemetry**, it stores every **credential only as a
> hash**, it keeps an **actor-attributable activity trail bounded by retention**,
> and it can produce a **diagnostics export that scrubs secrets three ways** yet
> deliberately keeps some personal data so the report is useful. This file records
> that posture and states plainly what is kept, what is removed, and what is
> `unknown`.
>
> **Capability layer:** metadata resolution that needs no privileged third-party
> account, observability and exports that never leak a credential, and a bounded,
> attributable audit trail. **Technology record:** the public embed + anonymous
> endpoint path, the scrypt / SHA-256 hashing, the diagnostics scrubbing passes,
> the log-file options, and the activity store.
>
> Parent: `../non-functional-requirements.md`. Cross-links:
> `../security-requirements/05-redaction-audit-and-logging.md` (`SEC-12*`),
> `../security-requirements/01-authentication-security.md` (`SEC-01`/`SEC-02`),
> `../security-requirements/03-secrets-and-configuration.md` (`SEC-11*`),
> `../integration-contracts.md` (`RES-01`/`INT-01` metadata),
> `../external-services.md` (`EXT-*`). Evidence: `README.md`, `docs/how-it-works.md`,
> `downtify/auth/users.py`, `downtify/auth/activity.py`, `downtify/core/diagnostics.py`,
> `downtify/core/log.py`, `downtify/core/telemetry.py`.

## Scope

In scope: the third-party accounts/keys the system does **not** require; the
absence of ads/analytics; credential storage as hashes; how secrets leave (or do
not leave) the process via config, logs and exports; the activity trail's
retention and clipping; the diagnostics export's three-way scrubbing and its
keep/remove list. Out of scope: the authentication mechanics themselves
(`../security-requirements/01-authentication-security.md`), the log/redaction
pipeline detail (`../security-requirements/05-redaction-audit-and-logging.md`), and
the logical data model of the activity store (`../data-contracts/`).

## Stable IDs

| id | Concern | Section |
| --- | --- | --- |
| `NFR-34` | Metadata resolution needs no Spotify account, API key or Premium | below |
| `NFR-35` | No advertising and no third-party analytics telemetry | below |
| `NFR-36` | Credentials are stored only as hashes (scrypt / SHA-256) | below |
| `NFR-37` | Secrets are handled by name-and-location; values never leave unredacted | below |
| `NFR-38` | Activity trail is bounded by retention and clipped, and is actor-attributable | below |
| `NFR-39` | Diagnostics export scrubs secrets three ways and keeps/removes a defined list | below |
| `NFR-40` | Log/written output is globally redacted and excludes frame-local values | below |

`NFR-34`…`NFR-40` are new ids allocated by this expansion. (observed) Evidence:
this table.

## Body

### Capability layer

A rebuild MUST resolve track/album/playlist metadata and audio **without requiring
any privileged third-party account or key**, MUST ship **no ad or analytics
telemetry of its own**, MUST store **no credential in recoverable form**, MUST
keep any audit/observability artifact **free of secret values**, and MUST keep the
operator's **diagnostic export safe to share** while remaining useful. It MAY keep
non-secret personal data (server addresses, usernames, paths, media names) where
that is what makes the artifact useful. (observed) Evidence: the technology records
below and `../security-requirements/05-redaction-audit-and-logging.md`.

### Technology record

**No Spotify account / key / Premium — `NFR-34`.** Metadata comes from the
**public** `open.spotify.com/embed` page — "No Spotify account, API key or Premium
subscription is needed; the embed page is publicly accessible" — with the full
playlist listing taken from Spotify's **anonymous** `api.spotify.com` endpoint with
pagination. The project states this twice as a headline property ("No Spotify
account, no API keys, no Premium"; "No Spotify API key, no developer account, no
Premium"). (documented / observed) Evidence: `docs/how-it-works.md:16`;
`README.md:13,67`. The *mechanism* is observed (the embed/anonymous path is the
described pipeline); the durability of the "no account needed" property depends on
the provider continuing to expose those endpoints, which is not under the app's
control — see Q-NFR-19.

**No ads, no analytics — `NFR-35`.** The README states "No ads, no analytics,
nothing behind a paywall". No first-party analytics/telemetry sink is referenced in
the code paths read; the only outbound "telemetry" is redaction/structured logging
for the operator (`downtify/core/telemetry.py`, `downtify/core/log.py`). (documented)
Evidence: `README.md:67`.

**Credentials stored only as hashes — `NFR-36`.** Account passwords are stored as
**scrypt** hashes (`N = 2**15`, `r = 8`, `p = 1`, fresh 16-byte per-user salt,
self-describing `scrypt$N$r$p$salt$hash` string); random long credentials (session
ids, device secrets, WebSocket tickets, pairing codes) are stored as **SHA-256**
hashes, never in clear. (observed) Evidence: `downtify/auth/users.py:23-24,46-53,87-102`;
`../security-requirements/01-authentication-security.md` (`SEC-01a`, `SEC-02a`).

**Secrets handled by name-and-location — `NFR-37`.** A field is treated as a secret
because of its **name** (contains `password`/`secret`/`token`/`api_key`/
`authorization`/`cookie`/`webhook`/`private_key`, or is exactly `key`/`arl`/`pass`/
`sig`/`auth`, or is one of the section-scoped children `webhook.url` / `ntfy.topic`)
— not by inspecting a value in the normal path. Secret values are therefore handled
by *where they live and what they are called*; they are never written to the
activity trail and are blanked in the diagnostics export. (observed) Evidence:
`downtify/core/diagnostics.py:51-68,125-133`;
`../security-requirements/03-secrets-and-configuration.md`.

**Activity trail: bounded and attributable — `NFR-38`.** An activity store
(`<data>/downtify_activity.db`) records sign-ins (and failures), sign-outs,
playback, downloads, likes, deletions, audio-replaced, app pairing, account
create/change/delete and settings-saved events, each with the actor (`user_id`,
`username`), a one-line `summary`, a `detail` object, a `client` label and the
`ip`. Fields are **clipped** (`username` 64, `kind` 32, `summary` 300,
`detail_json` 4 000 chars); entries older than `RETENTION_DAYS = 90` are pruned.
The trail is **deliberately** actor-attributable (usernames/addresses kept) — a
record, not a leak. Recording never fails the request it describes. (observed)
Evidence: `downtify/auth/activity.py:6-18,35-44,158-194`;
`../security-requirements/05-redaction-audit-and-logging.md` (`SEC-12f`).

**Diagnostics export scrubbed three ways — `NFR-39`.** The export
(`downtify-diagnostics-*.txt`, meant to be pasted into an AI chat or a public
issue) removes secrets in **three passes, so one gap is not a leak**: (1)
`scrub_mapping` blanks settings/notification fields whose **name** says they hold a
secret; (2) `scrub_text` blanks secret-looking **values** anywhere in the text
(email addresses, webhook links, `user:password@` in links, `api_key=...`, bearer
tokens); (3) `live_secrets` collects the secret values actually set and they are
removed wherever they still appear, log lines included (values shorter than
`_MIN_LIVE_SECRET = 6` are not searched, to avoid blanking ordinary words). The
export's own header states the kept/removed split: **kept** — server addresses,
user names, folder paths, song/artist/playlist names; **removed** — passwords, API
keys, tokens, webhook links, bot tokens, cookies, signed-link signatures, email
addresses. Only the **last ~1 000 000 bytes** of the log are included. (observed)
Evidence: `downtify/core/diagnostics.py:1-22,44-72,142-176,212-241,405-478`.

**Written output globally redacted, no frame-local values — `NFR-40`.** Every log
message — the app's or a library's — passes through one global loguru patcher
(`redact_url_secrets`) before reaching the terminal or the file; stdlib logging
(uvicorn, httpx, …) is intercepted into the same path. The file sink uses
`diagnose=False`, so tracebacks are written **without** each frame's variable
values (which can hold passwords/keys), and is bounded (rotate at
`LOG_ROTATE_BYTES = 5 000 000`, `retention=1`). Deliberately **not** logged:
integration-check exceptions (only `type(exc).__name__`), notification webhook
tokens (only channel + HTTP status), and settings values (names only).
(observed) Evidence: `downtify/core/log.py:37-125`; `downtify/core/telemetry.py:9-38`;
`../security-requirements/05-redaction-audit-and-logging.md` (`SEC-12a`…`SEC-12g`).

## Compatibility & deviations

- **"Kept on purpose" is a deliberate privacy choice, not an oversight.** The
  diagnostics export and the activity trail retain personal, non-secret data
  (addresses, usernames, paths, media names) because that is what makes them
  useful; a rebuild MUST NOT treat them as a leak, and MUST keep only *secrets*
  excluded. (observed) Evidence: `downtify/core/diagnostics.py:8-11`;
  `../security-requirements/05-redaction-audit-and-logging.md` (Compatibility).
- **Redaction is centralised, not per-site.** The global loguru patcher means a new
  call site inherits redaction; a rebuild MUST keep it centralised. (observed)
  Evidence: `downtify/core/log.py:96-99`.
- **Traffic counters are buffered, not per-request writes.** Per-user in/out byte
  counters touch memory on the request path and are flushed in the background
  (`FLUSH_INTERVAL_SECONDS = 30`); this is a data-handling convenience, and the
  counters hold no credential. (observed) Evidence: `downtify/auth/traffic.py:1-19,38-39`.
- **`documented` vs `observed` for the "no account" claim.** The *absence* of a
  Spotify account/key in the app is observed (the described pipeline is
  embed/anonymous-only); the guarantee that the provider keeps those endpoints open
  is not something the app controls. (documented / inferred) Evidence:
  `docs/how-it-works.md:16`; Q-NFR-19.

## Open questions

- **Q-NFR-18** — Whether any activity `detail` object has been observed to carry a
  secret value: the settings path is names-only, but not every writer was traced.
  Class: **unknown**. Evidence:
  `../security-requirements/05-redaction-audit-and-logging.md` Q-13;
  `downtify/auth/activity.py:158-194`.
- **Q-NFR-19** — Whether the "no Spotify account / key / Premium" property is a
  durable guarantee or merely the current state of the public embed / anonymous
  endpoints (which the provider could change or gate). Class: **unknown** (the
  app-side absence is observed; the provider-side durability is not). Evidence:
  `docs/how-it-works.md:16`, `README.md:13,67`.
- **Q-NFR-20** — Whether a third-party library that writes directly to a file
  descriptor (bypassing `logging`/loguru) would escape the global redactor: only
  the `logging`-based path is intercepted. Class: **unknown**. Evidence:
  `../security-requirements/05-redaction-audit-and-logging.md` Q-12;
  `downtify/core/log.py:17-34,112-125`.
- **Q-NFR-21** — Whether the personal data the diagnostics export *keeps*
  (addresses, usernames, paths, media names) is subject to any retention or
  deletion obligation: the export is generated on demand and is not covered by the
  activity store's 90-day retention. Class: **unknown**. Evidence:
  `downtify/core/diagnostics.py:8-11,405-478`; `downtify/auth/activity.py:35-36`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `README.md:13,67` | no Spotify account/key/Premium; no ads, no analytics |
| `docs/how-it-works.md:16` | public embed, no account needed, anonymous endpoint |
| `downtify/auth/users.py:23-24,46-53,87-102` | passwords stored as scrypt hashes |
| `downtify/auth/activity.py:6-18,35-44,158-194` | activity trail, retention 90 days, clipping |
| `downtify/core/diagnostics.py:1-22,44-72,142-241,405-478` | three-way scrubbing, kept/removed list, log tail cap |
| `downtify/core/log.py:37-125` | global redactor, `diagnose=False`, rotation/retention |
| `downtify/core/telemetry.py:9-38` | sensitive substrings, URL/Subsonic masking |
| `downtify/auth/traffic.py:1-19,38-39` | buffered per-user byte counters (no credential) |
| `../security-requirements/05-redaction-audit-and-logging.md` | `SEC-12a`…`SEC-12g`, what is not logged |
| `../security-requirements/01-authentication-security.md` | `SEC-01a`/`SEC-02a` hashed storage |
| `../security-requirements/03-secrets-and-configuration.md` | secrets held by name/location |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
