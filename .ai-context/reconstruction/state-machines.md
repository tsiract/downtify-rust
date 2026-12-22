# State Machines — index

> **Purpose.** This is the stable entry point for the state vocabularies and the
> allowed transitions of Downtify's long-lived stateful entities — the download
> queue, the library upgrade and audio replacement, the playlist/artist monitor
> and its watches, music trash, the Doctor/repair, auth sessions/device tokens/
> tickets/pairing, and playback sync. It defines nothing new itself: it registers
> the `STATE-*` id scheme, summarises the durability model in one line, and points
> to the numbered sub-documents that hold the per-machine records (states,
> transitions, triggers, guards, side effects and where each is persisted). A
> rebuild team must be able to reconstruct every stateful machine and its required
> transitions from this folder alone, with no access to the source.

## Scope

- **In scope:** the *state sets* (the named values an entity can hold), the
  *initial/terminal* states, the allowed *transitions* with their triggers and
  guards, the *side effects* of a transition, and where the state is *persisted*
  (which store survives a restart) or held *in memory* (lost on restart).
- **Out of scope:** the HTTP/JSON shapes of the endpoints that read or drive these
  states (see `api-contracts.md`), the physical schema of the stores (see
  `data-contracts.md`), the failure outcomes themselves (see `failure-behavior.md`),
  and the loop cadences that advance the timed machines (see
  `operational-requirements.md`).
- **Compatibility target:** the observed system. Every material statement carries
  an inline `Evidence: <path>:<line>` or is labelled `unknown`. Claims are
  classified **observed** (read directly in code), **documented** (stated in a
  docstring/comment), **inferred** (derived from surrounding code) or **unknown**.
- **Rule for rebuilds:** a state vocabulary and its transitions are a contract; a
  rebuild SHOULD keep the same names where a wire value is exposed, and MUST keep
  the same *behaviour* (which transitions exist, what each trigger/guard is, and
  whether the state survives a restart) even where it renames an internal value.

## Durability model (one line)

> **Two kinds of state: durable (in a store, survives a restart and is resumed) and
> ephemeral (in memory, lost on restart and rebuilt).** A rebuild MUST resume the
> durable machines from their live states after a restart and MUST treat the
> ephemeral ones as re-derivable; a failed transition degrades one capability, not
> the server. Evidence: `downtify/upgrade/store.py:30-31`,
> `downtify/downloads/queue.py:1-19`, `downtify/player/presence.py:1-7`.

## Sub-documents

| File | Covers | `STATE-*` ids |
| --- | --- | --- |
| [01-state-model-overview.md](state-machines/01-state-model-overview.md) | The overview: every machine, where it lives, durable vs ephemeral, the failure-isolation and restart-resume rules, and the rebuild obligations | `STATE-01`…`STATE-04` |
| [02-download-queue.md](state-machines/02-download-queue.md) | Download-queue item lifecycle, the pause/Focus switch, the queue-version/notification mechanism, persistence and restart restore, the failed/missing store | `STATE-05`…`STATE-09` |
| [03-library-upgrade-and-audio-replace.md](state-machines/03-library-upgrade-and-audio-replace.md) | Library-upgrade run states and their jobs, YouTube-upgrade statuses, audio-replacement receipt states, hand-replaced protection | `STATE-10`…`STATE-14` |
| [04-monitor-and-watch.md](state-machines/04-monitor-and-watch.md) | Watch lifecycle, the reconcile sweep, retry/backoff ("retried indefinitely"), discovery rotation, artist-catalogue release states | `STATE-15`…`STATE-19` |
| [05-trash-and-doctor-repair.md](state-machines/05-trash-and-doctor-repair.md) | Music-trash lifecycle and worker modes, Doctor audio-verification statuses, duplicate-merge done-states, maintenance/repair run states, the fail-closed destructive guard | `STATE-20`…`STATE-25` |
| [06-auth-session-and-playback-sync.md](state-machines/06-auth-session-and-playback-sync.md) | Browser session, device token, WebSocket ticket, pairing, OIDC transaction, presence, playback-sync group and handover | `STATE-26`…`STATE-33` |

## Machine registry (this folder)

| Machine | Sub-doc | Ids | Durability |
| --- | --- | --- | --- |
| Library-upgrade run / jobs | 03 | `STATE-10`, `STATE-11` | durable (library DB) |
| YouTube-upgrade file status | 03 | `STATE-12` | durable (library DB) |
| Audio-replacement receipt | 03 | `STATE-13` | durable (library DB) |
| Hand-replaced file | 03 | `STATE-14` | durable (library DB) |
| Download-queue item | 02 | `STATE-05` | ephemeral in-memory + durable failed/pending copy |
| Queue pause/Focus switch | 02 | `STATE-06` | durable (`download_queue_state`) |
| Queue version / notifications | 02 | `STATE-07` | ephemeral (per-broadcast / client counter) |
| Failed/missing job store | 02 | `STATE-09` | durable (library DB) |
| Monitor watch | 04 | `STATE-15` | durable (monitor DB) |
| Watch retry backoff | 04 | `STATE-16` | durable-ish (waits recomputed; start-over persisted) |
| Discovery-rotation row | 04 | `STATE-17` | durable (monitor DB) |
| Artist-catalogue release state | 04 | `STATE-18` | derived (computed, not stored) |
| Library reconciliation sweep | 04 | `STATE-19` | durable result (monitor DB) |
| Music-trash item | 05 | `STATE-20` | durable (library DB) |
| Trash worker mode | 05 | `STATE-21` | configuration (embedded/external) |
| Doctor audio-verification status | 05 | `STATE-22` | derived (computed per pass) |
| Duplicate-merge receipt state | 05 | `STATE-23` | durable (library DB) |
| Maintenance/repair run | 05 | `STATE-24` | durable (line JSON + task records) |
| Browser session | 06 | `STATE-26` | durable (auth DB) |
| Device token | 06 | `STATE-27` | durable (auth DB) |
| WebSocket ticket | 06 | `STATE-28` | ephemeral (in memory) |
| Pairing | 06 | `STATE-29` | ephemeral (in memory) |
| OIDC transaction | 06 | `STATE-30` | ephemeral (in memory) |
| Presence | 06 | `STATE-31` | ephemeral (in memory) |
| Playback-sync group | 06 | `STATE-32` | ephemeral (in memory) |

Also documented within 02–06 but not given a standalone machine id: the queue
item's per-job `saved_failed` marker (`STATE-05`), the Focus tap on the pause
switch (`STATE-06`), the integration-check `ok/warn/fail` result
(`api-contracts/11`), and the storage-forecast status set (cross-referenced in
05). The auth session/device/ticket/pairing lifetimes are also stated in
`api-contracts/02-authentication-and-sessions.md` (`API-02`); this folder records
them as *states*.

## Compatibility & deviations

- **Two error/state conventions coexist.** Native `/api/...` machines expose named
  states; the Subsonic `/rest` surface reports failures under HTTP 200 (see
  `known-deviations.md` `DEV-02`) and has no states of its own here.
- **Durable linear machines vs. memory-derived ones.** The library upgrade, the
  trash item, the upgrade jobs and the queue pause switch are durable and MUST be
  resumed; the download-queue item, presence, sync groups, tickets, pairings and
  OIDC transactions are in memory and MUST be re-derived. Evidence:
  `downtify/upgrade/store.py:30-31`, `downtify/downloads/queue.py:1-19`,
  `downtify/player/sync.py:1-11`.
- **"Retried indefinitely" is deliberate.** A watched song is never moved to a
  permanent `failed`; it waits and is retried (`FAIL-205`, `FAIL-206`). See
  04-monitor-and-watch.md. Evidence: `downtify/monitor/retry_backoff.py:11-13`.
- **Naming.** Where the same domain idea is carried by more than one literal
  (e.g. a queue item is `queued`/`downloading`/`done`/`error` on the wire, but the
  web UI shows `In Queue`/`Downloading...`/`Done`/`Error` and derives
  `queued`/`done`/`failed`/`active`), the sub-documents state the wire value first.
  Evidence: `downtify/services/downloads.py:1002,1044,1097`;
  `frontend/src/model/download.js:15-20,150-156`.

## Open questions

- `Q-1` — **Where the live PostgreSQL schema stores the durable download-queue
  state.** The SQLite DDL lives in the queue module; the PostgreSQL schema is said
  to come from the migrations but is not read here. `unknown, see
  downtify/core/db/migrations/schema/*`. Partially `unknown`.
- `Q-2` — **The exact download-queue job row field set written to the store.**
  The in-memory row shape is partly visible; the full persisted column set is
  `unknown, see downtify/services/downloads.py` and `data-contracts/01`. `unknown`.
- `Q-3` — **Whether the trash worker (external mode) shares the transition rules
  exactly when driven by another process.** The work query and the state set are
  read; the cross-process claim semantics are `unknown, see
  downtify/library/trash_worker.py`. Partially `unknown`.
- `Q-4` — **The full `true_quality` verdict vocabulary.** `low`/`high`/`unsure`
  are documented in the module docstring; the exact returned enum was not
  enumerated here. `unknown, see downtify/upgrade/true_quality.py`.
- `Q-5` — **The rate-limiter window/limit values** behind the auth machines'
  transitions are `unknown, see downtify/auth/core.py` (cross-referenced from
  `api-contracts/02`). `unknown`.

## Evidence index

Folder-level evidence base: `downtify/downloads/queue.py`,
`downtify/services/downloads.py`, `downtify/web/routes/queue.py`,
`downtify/upgrade/`, `downtify/monitor/`, `downtify/library/trash.py`,
`downtify/doctor/`, `downtify/maintenance/`, `downtify/auth/`, `downtify/player/`,
`frontend/src/model/download.js`. Per-machine evidence is listed at the end of
each sub-document. Cross-linked from `api-contracts.md` (`API-*`),
`data-contracts.md` (`DATA-*`), `failure-behavior.md` (`FAIL-*`),
`operational-requirements.md` (`OPS-*`), `authorization-model.md` (`SEC-*`) and
`known-deviations.md` (`DEV-*`). Classification: observed, documented, inferred,
unknown.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
