# Doctor and repair failures

> **Purpose.** This document records what the rebuilt backend must do when a
> **Doctor job cannot start or run**, when the **AI/MCP helper is unavailable**,
> and how a repair behaves when it is a **no-op** or must be **idempotent**
> (refused on stale data, remembered across runs, cancelled mid-run). It states
> the observable outcome (a queued `202`, a `409` refusal, an `isError` tool
> result) and the recovery, then the concrete mechanic with evidence.
>
> Two halves. **Capability layer:** the operator/assistant-visible result (job
> queued not failed; a repair acts only on what the last check proved; a repeated
> repair is safe). **Technology record:** the job/gate/refusal mechanics.
> Behaviour only.

## Scope

- **In scope:** the **Doctor** (`/api/doctor`) and the **Doctor AI helper**
  (`/api/doctor/ai`, `/api/doctor/ai/mcp`) failure behaviour (`CAP-11`): job
  start/queue failures, guarded-repair refusals, the AI helper's availability and
  error model, and the idempotency of repairs. Discovery/artist-page maintenance
  failures are recorded separately (`FAIL-220`).
- **Out of scope:** the maintenance coordinator itself (`../operational-requirements.md`
  OPS-05); trash operations (`02-library-and-download-failures.md`); the passing
  catalogue of Doctor findings.

---

## Half 1 — Capability layer

- A **Doctor job that cannot start now is queued, not failed** — the API answers
  `202` and the run starts later with its saved options.
- A **repair acts only on what the last check proved**; if the relevant section is
  stale it is **refused** rather than acting on stale data.
- A **repeated decision is remembered**: a duplicate pair kept apart stays kept
  apart; a reset brings it back on the next check. Repairs are safe to re-run.
- The **AI helper is optional and in-memory**: off by default, stops itself when
  idle, and a restart turns it off and forgets its suggestions.

## Half 2 — Technology record

### Doctor job start and coordination

- **FAIL-501 — A heavy job cannot start (coordinator unavailable).** The server
  explicitly turns the maintenance "focus" **off** so downloads are not blocked by
  a job that will never run; the failure is logged. Evidence:
  `downtify/web/app.py:781-791`; `../operational-requirements.md` OPS-05.
- **FAIL-502 — A Doctor job cannot start now (turn-waiting).** A heavy route
  starts a job now, or answers `202` with `{waiting, position, run_id}` and queues
  it on the Maintenance line; a job dict carries `state` one of
  `running`/`done`/`failed`. It MUST NOT run two Doctor jobs at once. Evidence:
  `downtify/web/routes/doctor.py:219-345`;
  `api-contracts/12-doctor-and-ai.md`.
- **FAIL-503 — A repair on a stale section is refused.** A repair whose section is
  out of date is refused with `409` `rescan_first`. Evidence:
  `downtify/web/routes/doctor.py:348-354`.
- **FAIL-504 — Duplicate merge/keep on files the last check did not group.**
  Refused with `409` `dedupe_rescan` (checked now and again when the job starts).
  Evidence: `downtify/web/routes/doctor.py:1424-1435`.
- **FAIL-505 — A merge fails at merge time.** Merge-time `MergeError` codes:
  `dedupe_invalid`, `dedupe_missing`, `dedupe_replacement_pending`,
  `dedupe_trash`, `dedupe_remove`. Evidence:
  `downtify/web/routes/doctor.py:1698-1753`.
- **FAIL-506 — The slskd scan cannot get the queue.** If the queue is busy past
  `DRAIN_TIMEOUT = 30 * 60` s or the job is cancelled it raises `409` `queue_busy`;
  the queue hold expires after `PAUSE_EXPIRY = 60 * 60` s if nobody acts. Evidence:
  `downtify/web/routes/doctor.py:151,153,678-703`.
- **FAIL-507 — Cleanup/convert/redownload without a prior scan.** `409`
  `scan_first` / `rescan_first` when no required scan result exists. Evidence:
  `downtify/web/routes/doctor.py:804-840,1871-1872,2305-2318`.
- **FAIL-508 — Converting without ffmpeg.** `503` `convert_no_ffmpeg`; a broken
  **thorough** scan without ffmpeg is `503` `broken_no_ffmpeg`. Evidence:
  `downtify/web/routes/doctor.py:1985-2035,2205-2234`.
- **FAIL-509 — Album catalogue unreachable.** `502` `albums_unreachable` when the
  catalogues (Deezer, else YouTube Music) cannot be reached. Evidence:
  `downtify/web/routes/doctor.py:2570-2602`.
- **FAIL-510 — No downloader wired to the Doctor.** `500` `doctor_no_downloader`
  for redownload/leftover-clean/album-download. Evidence:
  `downtify/web/routes/doctor.py:2305-2318,2460-2467,2543-2691`.
- **FAIL-511 — A format scan with no formats chosen.** `400` `formats_none` when
  no format is chosen and none is saved in `avoid_formats`. Evidence:
  `downtify/web/routes/doctor.py:1867-1899`.
- **FAIL-519 — A Doctor job is cancelled mid-run.** `POST /api/doctor/cancel`
  sets the job's `cancel` flag; a merge-many stops **between groups**. Evidence:
  `downtify/web/routes/doctor.py:357-360,1543-1635`.

### Doctor caches and repair idempotency

- **FAIL-512 — Audio hashes / duplicate cache corrupt.** The specific Doctor
  operation fails; **the library is untouched**. The caches exist to make repairs
  idempotent (`audio_hashes`, `kept_apart`). Evidence:
  `../data-contracts.md` DATA-05; `downtify/doctor/{audio,duplicate_merge}.py`.
- **FAIL-518 — Repair no-ops and idempotency.** A pair the admin chose to keep
  apart is remembered and skipped until another look-alike turns up;
  `keep`/`apart` resets (`/duplicates/keep/reset`, `/playlists/apart/reset`,
  `/albums/ignore/reset`) bring a decision back on the next health check; a
  receipt is `{kept, removed, failed, playlists, trash, leftovers}` with kept-apart
  playlist pairs prefixed `m3u:`. Evidence:
  `downtify/doctor/duplicate_merge.py:47,76`; `downtify/web/routes/doctor.py:1479-1483,1128-1136,2635-2639`;
  `../functional-capabilities.md` RULE-33.

### AI / MCP helper availability

- **FAIL-513 — The AI helper is off.** The MCP endpoint answers `503` while the
  helper is stopped. Evidence: `downtify/web/routes/doctor_ai.py:109-169`;
  `api-contracts/12-doctor-and-ai.md`.
- **FAIL-514 — A wrong or old MCP key.** `401` `{error}` with header
  `WWW-Authenticate: Bearer`; each start makes a new key (`dtai_` + token), kept
  in memory only. Evidence: `downtify/doctor/ai.py:44-52`; `downtify/web/routes/doctor_ai.py:118-133`.
- **FAIL-515 — MCP message errors.** A parse error → `400` with a JSON-RPC
  `PARSE_ERROR`; a message that is not JSON-RPC 2.0 → `INVALID_REQUEST`; an unknown
  method → `METHOD_NOT_FOUND`; an unknown tool → `INVALID_PARAMS`; a tool that
  raises → an `isError` text result. `GET`/`DELETE` on the endpoint answer `405`
  with `Allow: POST`. Evidence: `downtify/doctor/ai.py:1293-1337`;
  `downtify/web/routes/doctor_ai.py:172-180`.
- **FAIL-516 — Applying suggestions is refused.** `409`
  `{code: 'ai_apply_failed', message}` when the apply is refused; the first job
  starts now so a refusal returns at once, later jobs follow one Doctor job at a
  time. Evidence: `downtify/web/routes/doctor_ai.py:71-87`; `downtify/doctor/ai.py:1135-1199`.
- **FAIL-517 — The AI helper stops when idle or on restart.** `IDLE_STOP = 2h`
  without a request; state is in-memory only, so a restart turns it off and
  forgets its suggestions. A `/settings` change while it is off is `409`
  `ai_not_running`. Evidence: `downtify/doctor/ai.py:44-52,96-141`;
  `downtify/web/routes/doctor_ai.py:57-68`.
- **FAIL-520 — The AI provider/model is absent.** No provider abstraction exists
  in-repo: Downtify **is** the MCP server; an external assistant connects to
  `/api/doctor/ai/mcp`. There is no model endpoint to be "down". Evidence:
  `downtify/doctor/ai.py:1-22,143-148`; `api-contracts/12-doctor-and-ai.md` (Q-4).

---

## Compatibility & deviations

- **Queue, do not fail, a heavy job.** A rebuilt system MUST answer `202` and queue
  a Doctor job that cannot start now, and MUST run one Doctor job at a time.
  Evidence: `downtify/web/routes/doctor.py:219-345`.
- **Repairs act only on proven data.** A stale section or an ungrouped pair MUST be
  refused (`409`), never acted on. Evidence:
  `downtify/web/routes/doctor.py:348-354,1424-1435`.
- **slskd cleanup is the only audio-deleting step and is gated three times.**
  Evidence: `downtify/web/routes/doctor.py:1-16,806-920`.
- **MCP transport is minimal.** Only `initialize`, `ping`, `tools/list`,
  `tools/call`; one `POST` per message, plain JSON, no sessions/event stream.
  Evidence: `downtify/doctor/ai.py:1-17,1293-1337`.
- **The helper is stateless across restart.** State MUST be in-memory only.
  Evidence: `downtify/doctor/ai.py:44`.

## Open questions

- `Q-1` — **Per-finding object shapes** of the health-check result are produced in
  `downtify/doctor/core.py` and not restated field-by-field. `unknown, see
  api-contracts/12-doctor-and-ai.md` Q-1.
- `Q-2` — **`CopyResult.as_dict()`** (slskd file rows) is not enumerated.
  `unknown, see downtify/doctor/core.py` (`api-contracts/12-doctor-and-ai.md` Q-2).
- `Q-3` — **Concurrent apply vs. cancel** ordering for the AI helper's in-flight
  job was not traced. `unknown`.
- `Q-4` — **Interrupted-repair recovery**: whether a repair killed by a restart
  leaves a half-applied change (e.g. a partially merged playlist) was not traced.
  `unknown`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/doctor.py` | 1-16, 148-161, 219-360, 348-354, 678-840, 1128-1136, 1424-1476, 1479-1541, 1543-1635, 1698-1753, 1871-2035, 2205-2234, 2305-2467, 2543-2691 |
| `downtify/web/routes/doctor_ai.py` | 24-28, 57-87, 109-180 |
| `downtify/doctor/ai.py` | 1-52, 96-167, 1135-1199, 1293-1337 |
| `downtify/doctor/duplicate_merge.py` | 47, 76 |
| `downtify/doctor/core.py` | 56-64, 69-131, 156-161 |
| `downtify/web/app.py` | 781-791 |
| `../data-contracts.md` | DATA-05 |
| `api-contracts/12-doctor-and-ai.md` | full |
| `../operational-requirements.md` | OPS-05, OPS-12 |

Classification: observed; `unknown` for `Q-1`…`Q-4`.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
