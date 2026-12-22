# Security Requirements

> The security controls Downtify must keep for a rebuild to be equivalent. Each
> `SEC-*` record states the requirement, the mechanic that satisfies it, and the
> evidence. This is the **index** of the security-requirements topic; every record
> below is defined once in the sub-document named against it. Authorization
> mechanics (`SEC-AUTH-*`) live in `authorization-model.md`. Evidence:
> `downtify/auth/`, `downtify/web/`, `downtify/core/`, `downtify/sources/`,
> `downtify/library/`.

## Scope

The topic is split because it outgrew one readable file. This index names the
sub-documents, the records they define, and the overall security posture at a
glance. Records are stable `SEC-*` ids defined once in the file named below; the
ids first published in the single-file version (`SEC-01`…`SEC-18`) are preserved
unchanged, and new `*a`…`*g` sub-ids were added for traceability only.

## Sub-documents

| File | Covers | `SEC-*` ids |
| --- | --- | --- |
| `security-requirements/01-authentication-security.md` | Password KDF, hashed credential storage, constant-time compare, signed URLs, single-use tickets, pairing window, sign-in throttling, OIDC verification | `SEC-01`–`SEC-02` (with `SEC-02a/b/c`), `SEC-04` (–`a/b`), `SEC-05` (–`a/b`), `SEC-06`, `SEC-07`, `SEC-08`, `SEC-13` |
| `security-requirements/02-transport-headers-and-cors.md` | Session/OIDC cookie attributes, CORS policy, gzip, ETag/`private` caching, `WWW-Authenticate` | `SEC-03` (–`a`), `SEC-10` (–`a`) |
| `security-requirements/03-secrets-and-configuration.md` | Secret names/locations, the `settings.json` boundary, the `*_FILE` mechanism, `.env` loading, diagnostic-export scrubbing, dangerous modes | `SEC-11` (–`a`…`g`), `SEC-14` |
| `security-requirements/04-network-proxy-and-egress.md` | Outbound proxy policy (`DOWNTIFY_PROXY`/`_STRICT`/`_BYPASS`), TLS-termination trust boundary, LAN discovery exposure | `SEC-17` (–`a`…`f`) |
| `security-requirements/05-redaction-audit-and-logging.md` | Global log redactor, stdlib-logging interception, URL/mapping redaction, log-file options, activity/audit trail, what is not logged | `SEC-12` (–`a`…`g`) |
| `security-requirements/06-unknowns-and-open-risks.md` | Every previously-`unknown` record and its resolution, plus residual risks (`R-*`) | `SEC-18` (–`a`…`e`) |

## Summary

- **Identity proof is strong.** Passwords use scrypt at the OWASP minimum; long
  random credentials are stored only as SHA-256 hashes and compared constant-time;
  signed URLs bind method/path/query; WebSocket tickets and pairing codes are
  single-use and time-bounded; sign-in is throttled per address; OIDC id-tokens
  are signature- and claim-verified. (`01`)
- **Transport is cookie-safe and cross-origin-safe.** The session cookie is
  `HttpOnly`, `SameSite=Lax`, `Secure`-when-HTTPS; CORS is wildcard-origin with
  `allow_credentials=False`; credential-bearing/denied responses are `no-store`; a
  `401` carries a standard `WWW-Authenticate` challenge. The cookie attributes were
  the one gap in the previous version and are now documented (`SEC-18a`). (`02`)
- **Secrets are segregated.** Each secret lives in its own file under the state
  volume (or its own JSON file); never in `settings.json`, backups or logs; the
  Deemix ARL is never stored at all; the diagnostic export is scrubbed three ways.
  (`03`)
- **Egress is operator-controlled** through one shared proxy policy with a
  fail-closed strict mode; transport security is delegated to an external TLS
  reverse proxy whose forwarding headers are believed only from trusted peers; LAN
  discovery advertises non-secret metadata and can be turned off. (`04`)
- **Observability does not leak and is attributable.** Every log line passes a
  global redactor; the log file omits frame-local values in tracebacks; a separate
  activity trail records actor/action/client/address and never fails the request.
  (`05`)
- **Open items are explicit.** No security-header middleware and no at-rest
  encryption were observed; the default `admin`/`downtify` credential is a nudge to
  change, not a hard block. These are the accepted "the environment provides it"
  postures; the full register is in `06`.

## Compatibility & deviations

- **Stable IDs.** `SEC-01`…`SEC-18` keep their original meaning; sub-ids are
  additive and never renumber a parent. Evidence: the single-file version of this
  document and each sub-document's "Records in this file" table.
- The auth model **always requires sign-in**; the old `DOWNTIFY_REQUIRE_SIGN_IN` is
  accepted but ignored with a warning. Evidence: `downtify/web/app.py:598-602`; see
  `known-deviations.md`.
- Records that were `unknown` and are now closed (`SEC-18a`, `SEC-18b`) MUST be
  rebuilt as requirements; records that remain open (`SEC-18c`, `SEC-18e`) MUST be
  a deliberate, recorded decision. Evidence:
  `security-requirements/06-unknowns-and-open-risks.md`.

## Open questions

- **Q-01** — Subsonic method-level authorization mapping (what an admin's app
  password can do beyond a user's) is bounded to "no more than a user's" but not
  exhaustively enumerated. Class: unknown. Evidence:
  `security-requirements/01-authentication-security.md` (`Q-01`).
- **Q-02** — Whether any integration constructs an outbound client that escapes
  the shared proxy policy was not traced for every call path. Class: unknown.
  Evidence: `security-requirements/04-network-proxy-and-egress.md` (`Q-09`).
- **Q-03** — Whether any activity `detail` object can carry a secret (the settings
  path is names-only; not every caller was traced). Class: unknown. Evidence:
  `security-requirements/05-redaction-audit-and-logging.md` (`Q-13`).
- Per-sub-document questions live in each file as `Q-01`…`Q-17`.
- **Open questions from the deployment topic** (`../deployment-architecture.md`
  `Q-20`: TLS not packaged) are referenced from `04` and `06`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `security-requirements/01-authentication-security.md` | KDF, tokens, signed URLs, tickets, pairing, throttling, OIDC |
| `security-requirements/02-transport-headers-and-cors.md` | cookie attributes, CORS, caching, `WWW-Authenticate` |
| `security-requirements/03-secrets-and-configuration.md` | secret locations, `*_FILE`, `.env`, export scrub |
| `security-requirements/04-network-proxy-and-egress.md` | proxy policy, TLS trust boundary, LAN discovery |
| `security-requirements/05-redaction-audit-and-logging.md` | log redactor, audit trail, not-logged |
| `security-requirements/06-unknowns-and-open-risks.md` | unknowns register + residual risks |
| `downtify/auth/`, `downtify/web/`, `downtify/core/` | source of every observation above |
| `authorization-model.md` | `SEC-AUTH-*` ranked authorization (referenced, not defined here) |
| `known-deviations.md` | `DOWNTIFY_REQUIRE_SIGN_IN` ignored-with-warning |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
