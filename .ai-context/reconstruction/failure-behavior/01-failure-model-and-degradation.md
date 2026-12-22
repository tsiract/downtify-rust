# Failure model and degradation

> **Purpose.** This document states the *general* failure model the rebuilt
> backend must follow: how a fault is contained, how the system degrades to a
> built-in default when an optional provider is absent, how interrupted work
> resumes after a restart, and how destructive operations fail closed. It also
> defines the stable `FAIL-*` id scheme and the summary table that maps every
> failure record to its owning sub-document. It is the entry point an independent
> team reads before the per-area records in this folder.
>
> Two halves. **Capability layer:** the observable outcome and recovery the user
> or operator sees. **Technology record:** the concrete mechanism that carries it
> today, with evidence. Behaviour only; no code, no secrets.

## Scope

- **In scope:** the cross-cutting rules that apply to *every* failure record in
  this folder (`FAIL-0xx`); the `FAIL-*` id scheme; the summary table.
- **Out of scope:** each concrete failure record, held in the numbered
  sub-documents `02`–`06` of this folder and summarised here.
- **Companion documents:** `../failure-behavior.md` (the index that replaces the
  former single file), `../integration-contracts.md` (`RES-*`/`INT-*`),
  `../operational-requirements.md` (`OPS-*`), `../security-requirements.md`
  (`SEC-*`), `../known-deviations.md` (`DEV-*`), `../data-contracts.md` (`DATA-*`).

---

## Half 1 — Capability layer

The governing principle, observed across the code base, is:

> **A failure degrades one capability, never the server**, and **nothing is
> silently lost** — a failure is recorded, surfaced and (where the work is
> scheduled) retried. Evidence: `downtify/web/app.py:671-826`.

Four load-bearing rules follow from it (each is a `FAIL-0xx` record below):

1. **Capability isolation** — one failing job, loop or provider must not stop the
   API or another capability.
2. **Degrade to the built-in default** — when an *optional* provider is absent,
   wrong or unreachable, the system falls back to its built-in (YouTube-based)
   behaviour rather than failing the request.
3. **Non-fatal, resumable startup** — interrupted work (queue, upgrades, sync) is
   logged and resumed on the next start; a startup step that fails does not stop
   the server.
4. **Fail closed on destructive operations** — an irreversible-data-loss path
   (permanent deletion) is refused and its misconfiguration stops the server
   rather than silently reverting.

## Half 2 — Technology record

### FAIL-001 — Capability isolation

Every recurrent job is an independent `asyncio` task tracked by the app state; a
loop that raises is logged and does not take down the API or the other loops.
Downloads run with a bounded concurrency so one job's failure leaves the queue
working. **Rebuild requirement:** a failing unit of work MUST NOT propagate to
the process or to an unrelated capability. Evidence:
`downtify/web/app.py:671-826`; `../operational-requirements.md` OPS-01.

### FAIL-002 — Degrade to the built-in default

Every optional integration is "off-and-inert" until enabled and, when absent, the
system keeps working on its built-in defaults. The built-in download path is
YouTube via yt-dlp with YouTube Music search; lyrics, cover art, ISRC/AcoustID,
scrobbling, external-server sync, alternative sources, notifications and the AI
helper are all optional enrichments or alternatives. **Rebuild requirement:** an
absent optional provider MUST be treated as "not available for this request", not
as a request-level or server-level error. Evidence:
`../integration-contracts.md` (Capability layer, RES-01…RES-18; "Optional means
off-and-inert"); `../functional-capabilities.md` CAP-04/05.

### FAIL-003 — Non-fatal, resumable startup

Startup runs a fixed, ordered sequence; the page answers only after it completes,
but each *resumption* step (ownership backfill, download-queue restore, library
upgrade, YouTube upgrade, liked-songs playlist rewrite) is individually
non-fatal: on error it logs and lets the next start try again. **Rebuild
requirement:** startup MUST be idempotent and resumable — a restart mid-download,
mid-upgrade or mid-monitor-sweep resumes, never corrupts. Evidence:
`downtify/web/app.py:684-690,840-869`; `../operational-requirements.md` OPS-02;
`../deployment-architecture.md` ("Startup sequence").

### FAIL-004 — Fail-closed destructive operations

Permanent music deletion is the one irreversible path, and it is opt-in. If the
trash configuration cannot be loaded the server **stops** rather than quietly
deleting for good; a "hand-replaced" file is protected from being overwritten;
trash moves use stable, private failure codes and never expose private paths.
**Rebuild requirement:** irreversible data loss MUST be opt-in, and its
misconfiguration MUST fail closed (refuse the operation), never fall back to
permanent deletion. Evidence: `downtify/web/app.py:439-458`;
`../security-requirements.md` SEC-16. Records: `FAIL-116`, and the trash codes in
`02-library-and-download-failures.md`.

### FAIL-005 — Record, surface, retry (nothing silently lost)

A failure is written down (a stable code, an attempt count or a history row),
surfaced (the job status, a health signal, an operator test button, a
notification), and — where the work is scheduled — retried. Scheduled retries use
an explicit backoff (watch failures) or a fixed loop cadence; one-off interactive
requests report the failure and stop. **Rebuild requirement:** a failure MUST have
an observable trace, and a scheduled failure MUST have a defined retry policy.
Evidence: `downtify/monitor/retry_backoff.py:1-19`;
`../operational-requirements.md` OPS-09, OPS-12.

### The `FAIL-*` id scheme

Failure records use a stable id `FAIL-<area><NN>`:

- The leading block digit names the owning sub-document and area:
  - `FAIL-0xx` — the model and cross-cutting rules (this document).
  - `FAIL-1xx` — library and download failures (`02-…`).
  - `FAIL-2xx` — monitor and integration failures (`03-…`).
  - `FAIL-3xx` — auth and streaming failures (`04-…`).
  - `FAIL-4xx` — startup and database failures (`05-…`).
  - `FAIL-5xx` — Doctor and repair failures (`06-…`).
- `NN` is a per-area sequence number. Ids are **stable**: never renumber an
  existing record; add a new one. Each sub-document registers its own table.

### Summary table

| Area | Sub-document | `FAIL-*` ids | Source of the failure modes |
| --- | --- | --- | --- |
| Model / cross-cutting | `01-failure-model-and-degradation.md` | `FAIL-001`…`FAIL-005` | `functional-capabilities.md`, `integration-contracts.md`, `operational-requirements.md` |
| Library & download | `02-library-and-download-failures.md` | `FAIL-101`…`FAIL-118` | CAP-03/04/05/06/15; OPS-06; `security-requirements.md` SEC-16 |
| Monitor & integration | `03-monitor-and-integration-failures.md` | `FAIL-201`…`FAIL-224` | CAP-01/02/08/12/13/14; `integration-contracts.md` INT-01…INT-22 |
| Auth & streaming | `04-auth-and-streaming-failures.md` | `FAIL-301`…`FAIL-325` | CAP-07/09/10; `security-requirements.md` SEC-06…SEC-15; `api-contracts/02,08,15` |
| Startup & database | `05-startup-and-database-failures.md` | `FAIL-401`…`FAIL-414` | CAP-06; OPS-02/03; `deployment-architecture.md`; `data-contracts.md` |
| Doctor & repair | `06-doctor-and-repair-failures.md` | `FAIL-501`…`FAIL-520` | CAP-11; `api-contracts/12-doctor-and-ai.md`; `data-contracts.md` DATA-05 |

Cross-cutting rules carried by every record, when relevant: **degrade to
built-in** (FAIL-002), **capability isolation** (FAIL-001), **non-fatal
retry/resume** (FAIL-003/005), **fail closed** (FAIL-004).

---

## Compatibility & deviations

- **Degrade, do not fail.** A rebuilt system MUST treat an optional provider's
  absence as a per-request fallback, not an error. Evidence:
  `../integration-contracts.md` ("Optional means off-and-inert").
- **Fail closed only for irreversible loss.** Only permanent music deletion fails
  closed and stops the server on misconfiguration; every other startup or
  integration failure is non-fatal. Evidence: `downtify/web/app.py:439-458,684-690`.
- **Two error conventions coexist.** Native `/api/...` uses HTTP status codes;
  Subsonic `/rest/...` returns failures under HTTP 200 (`DEV-02`). A rebuild MUST
  keep both. Evidence: `../known-deviations.md` DEV-02; `api-contracts/15-subsonic.md`.
- **One deliberate hard failure.** Disabling local login without an OIDC provider
  fails startup with `ValueError` on purpose (see `FAIL-314`). Evidence:
  `downtify/web/app.py:907-917`.

## Open questions

- `Q-1` — **Loop failure supervision.** Whether a crashed background loop is
  restarted, and after what delay, was not fully traced (the spawn helper was
  seen). `unknown, see ../operational-requirements.md` OPS-01 / `downtify/web/app.py`.
- `Q-2` — **Per-call outbound retry/backoff.** Every integration's HTTP timeout
  and retry policy beyond the documented ones (ListenBrainz, MusicBrainz) was not
  traced for all integrations. Partially `unknown, see ../integration-contracts.md`.
- `Q-3` — **Interactive (non-watch) total-source-outage.** When *all* audio sources
  are down for a manual download, the single request is assumed to fail with a
  reported error (the backoff applies only to watches). Not fully traced; `unknown`.
- `Q-4` — **Notification durability.** Whether un-sent notification events survive
  a restart was not traced. `unknown, see downtify/integrations/notifications.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/app.py` | 439-458, 671-826, 684-690, 840-869, 907-917 |
| `downtify/monitor/retry_backoff.py` | 1-19 |
| `../integration-contracts.md` | Capability layer (RES-01…RES-18) |
| `../functional-capabilities.md` | CAP-01…CAP-15 |
| `../operational-requirements.md` | OPS-01, OPS-02, OPS-06, OPS-09 |
| `../security-requirements.md` | SEC-14, SEC-16 |
| `../known-deviations.md` | DEV-02 |

Classification: observed (startup resumption, fail-closed trash, capability
isolation); inferable (the built-in default is the YouTube path); `unknown` for
`Q-1`…`Q-4`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
