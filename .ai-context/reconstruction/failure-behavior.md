# Failure Behavior — index

> **Purpose.** This is the stable entry point for how the rebuilt backend must
> behave when something fails. It defines nothing new itself: it points to the
> numbered sub-documents that hold the per-capability failure records (outcome,
> recovery and evidence), summarises the degradation model in one line, and
> registers the `FAIL-*` id scheme. A rebuild team must be able to reconstruct
> every failure mode and its required behaviour from this folder alone, with no
> access to the source.
>
> This single file was expanded into the `failure-behavior/` folder so each area
> stays readable. Every failure record from the former single file is preserved in
> the sub-documents.

## Sub-documents

| File | Covers | `FAIL-*` ids |
| --- | --- | --- |
| [01-failure-model-and-degradation.md](failure-behavior/01-failure-model-and-degradation.md) | General model: capability isolation, degrade-to-built-in, non-fatal resumable startup, fail-closed destructive ops; the `FAIL-*` scheme and summary table | `FAIL-001`…`FAIL-005` |
| [02-library-and-download-failures.md](failure-behavior/02-library-and-download-failures.md) | Acquisition, tagging/cover/lyrics, download queue, disk guard, library upgrade & audio replacement, destructive-operation guard codes | `FAIL-101`…`FAIL-118` |
| [03-monitor-and-integration-failures.md](failure-behavior/03-monitor-and-integration-failures.md) | Provider absences (Spotify/yt-dlp/lyrics/cover/identity), slskd/Deemix, playlist-monitor backoff, ListenBrainz, Navidrome, MusicBrainz, notifications, backups, proxy, companions | `FAIL-201`…`FAIL-224` |
| [04-auth-and-streaming-failures.md](failure-behavior/04-auth-and-streaming-failures.md) | Auth/session/token/ticket/pairing/rate-limit, quotas, OIDC/no-auth posture, Subsonic degraded behaviour, streaming/transcode/sync failures | `FAIL-301`…`FAIL-325` |
| [05-startup-and-database-failures.md](failure-behavior/05-startup-and-database-failures.md) | Database unavailable, PostgreSQL-unreachable health semantics, migration failures & markers, mid-operation restart recovery, port/shutdown | `FAIL-401`…`FAIL-414` |
| [06-doctor-and-repair-failures.md](failure-behavior/06-doctor-and-repair-failures.md) | Doctor job start/queue failures, guarded-repair refusals, AI/MCP helper availability and error model, repair no-ops and idempotency | `FAIL-501`…`FAIL-520` |

## Degradation model (one line)

> **A failure degrades one capability, never the server, and nothing is silently
> lost** — an optional provider's absence falls back to a built-in default, an
> interrupted operation resumes on the next start, and the only irreversible
> path (permanent music deletion) fails closed. Evidence:
> `downtify/web/app.py:439-458,671-826,840-869`.

## Stable-ID registry (this folder)

| Prefix | Meaning | Owner |
| --- | --- | --- |
| `FAIL-0xx` | Cross-cutting failure model / rule | `01-failure-model-and-degradation.md` |
| `FAIL-1xx` | Library & download failure | `02-library-and-download-failures.md` |
| `FAIL-2xx` | Monitor & integration failure | `03-monitor-and-integration-failures.md` |
| `FAIL-3xx` | Auth & streaming failure | `04-auth-and-streaming-failures.md` |
| `FAIL-4xx` | Startup & database failure | `05-startup-and-database-failures.md` |
| `FAIL-5xx` | Doctor & repair failure | `06-doctor-and-repair-failures.md` |

Ids are **stable**: keep any existing id, add new ones; never renumber. Every
record carries its own `Evidence:` line and a classification.

## Compatibility & deviations

- **Two error conventions coexist.** Native `/api/...` uses HTTP status codes;
  Subsonic `/rest/...` returns failures under HTTP 200 with `status="failed"`
  (`DEV-02`). See `04-auth-and-streaming-failures.md`. Evidence:
  `../known-deviations.md` DEV-02.
- **One deliberate hard failure.** Disabling local login without an OIDC provider
  aborts startup with `ValueError`; the trash misconfiguration stops the server —
  both by design (`FAIL-004`, `FAIL-309`). Evidence:
  `downtify/web/app.py:439-458,907-917`.
- **Legacy song-failure semantics are kept.** A watched song is retried
  indefinitely, never marked permanently failed (`FAIL-205`, `FAIL-206`).
  Evidence: `downtify/monitor/retry_backoff.py:11-13,35-39,116`.
- **Wall-clock vs. effect.** Legacy behaviour recorded here supersedes any
  earlier summary; the numbered sub-documents are authoritative when they differ
  from a one-line statement.

## Open questions

- `Q-1` — **Loop failure supervision** (restart of a crashed loop). See
  `01-failure-model-and-degradation.md` Q-1. `unknown`.
- `Q-2` — **Interactive (non-watch) total-source outage** behaviour. See
  `02-library-and-download-failures.md` `FAIL-108`. Partially `unknown`.
- `Q-3` — **Per-integration HTTP timeout/retry** beyond the documented ones. See
  `03-monitor-and-integration-failures.md` Q-1. Partially `unknown`.
- `Q-4` — **Notification event durability** across restart. See
  `01-failure-model-and-degradation.md` Q-4. `unknown`.
- `Q-5` — **PostgreSQL behaviour under contention** and **migration fidelity**
  (read statically, not executed). See `05-startup-and-database-failures.md`.
  `unknown`.
- `Q-6` — **Interrupted-repair recovery** (a repair killed by a restart). See
  `06-doctor-and-repair-failures.md` Q-4. `unknown`.

## Evidence index

Folder-level evidence base: `downtify/web/app.py`, `downtify/monitor/`,
`downtify/integrations/`, `downtify/library/`, `downtify/sources/`,
`downtify/tagging/`, `downtify/doctor/`, `downtify/player/`, `downtify/auth/`,
`downtify/core/db/`. Per-topic evidence is listed in each sub-document. The
failure modes are cross-linked from `functional-capabilities.md` (`CAP-*`),
`integration-contracts.md` (`RES-*`/`INT-*`), `operational-requirements.md`
(`OPS-*`), `security-requirements.md` (`SEC-*`), `known-deviations.md` (`DEV-*`)
and `data-contracts.md` (`DATA-*`). Classification: observed, inferred, unknown.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
