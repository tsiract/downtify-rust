# State model overview

> **Purpose.** This document is the map of every long-lived stateful entity in
> Downtify: what it is, where its states live (which store, or memory), and whether
> it is **durable** (survives a restart and is resumed) or **ephemeral**
> (rebuilt after a restart). It states the cross-cutting rules a rebuild MUST
> honour — failure isolation, restart-resume, and the durability classification —
> and the `STATE-*` id scheme. It adds no new machine: the machines themselves are
> in the sibling sub-documents.

## Scope

- **In scope:** the classification of each machine (durable vs ephemeral, where
  held), the general failure-isolation rule, the restart-resume rule, and the
  registry of the `STATE-*` ids owned by each sub-document.
- **Out of scope:** the per-machine state sets, transitions, triggers and guards —
  those are in `02`–`06`. Endpoint shapes are in `api-contracts.md`; store schemas
  are in `data-contracts.md`; failure outcomes are in `failure-behavior.md`.
- **Compatibility target:** the observed system; every statement carries
  `Evidence: <path>:<line>` or is labelled `unknown`.

## The general rule — a failed action degrades one capability

> **A failure degrades one capability, never the server, and nothing is silently
> lost.** An interrupted operation resumes on the next start; the only irreversible
> path (permanent music deletion) fails closed. Evidence:
> `downtify/web/app.py:439-458,671-826,840-869`; cross-linked as `FAIL-001` in
> `failure-behavior/01-failure-model-and-degradation.md`.

For state machines this means (classification: **observed**, corroborated by
`FAIL-001`):

- **A failed transition does not abort the process.** A download job that fails
  moves to `error` and is saved, not raised into the server (`STATE-05`).
  Evidence: `downtify/services/downloads.py:1085-1130`.
- **Machine state is isolated per entity.** One failing watch, one failing job or
  one failing upgrade does not change the state of the others. Evidence:
  `downtify/monitor/core.py:1301-1411` (per-watch checks);
  `downtify/services/downloads.py:855-895` (per-song lock + job).
- **The irreversible machine fails closed.** Music trash only moves/purges when
  every fingerprint check passes; any mismatch raises a typed error and the state
  goes to `error` rather than deleting (`STATE-20`, `STATE-25`). Evidence:
  `downtify/library/trash.py:971-1038`.

## Durability classification

A rebuild MUST classify every machine as durable or ephemeral and treat it
accordingly. Classification: **observed** (each from the module that owns it).

| Class | Meaning | Where held | Effect on restart |
| --- | --- | --- | --- |
| **Durable** | The state is in a store and is *resumed* | library DB / monitor DB / auth DB | The live states are read back and the work continues (`STATE-03` in the index; here `STATE-01`) |
| **Durable (switch)** | A single setting, not a record flow | `download_queue_state` / settings JSON | Read back; the switch keeps its value |
| **Ephemeral** | In memory only; re-derived | process memory | Lost; rebuilt from live sockets/traffic or dropped |

Registry (machine → class → owner document):

| Machine | Class | Held by | Doc |
| --- | --- | --- | --- |
| Library-upgrade run & jobs | Durable | library DB (`library_upgrade_runs`, jobs) | 03 |
| YouTube-upgrade file status | Durable | library DB (`youtube_upgrade`) | 03 |
| Audio-replacement receipt | Durable | library DB (`library_audio_replacements`) | 03 |
| Hand-replaced file | Durable | library DB (`hand_replaced_files`) | 03 |
| Download-queue **item** | Ephemeral (+ durable failed/pending copy) | memory; library DB tables | 02 |
| Queue **pause/Focus** switch | Durable (switch) | `download_queue_state` | 02 |
| Queue version / notifications | Ephemeral | per-broadcast / client ref | 02 |
| Monitor watch | Durable | monitor DB (`monitored_playlists`) | 04 |
| Watch retry backoff | Durable-ish | monitor DB (`watch_failures`; start-over in `download_queue_state`) | 04 |
| Discovery-rotation row | Durable | monitor DB (`discovery_left`) | 04 |
| Artist-catalogue release state | Derived | computed per read | 04 |
| Reconciliation-sweep result | Durable | monitor DB (watch history) | 04 |
| Music-trash item | Durable | library DB (`library_trash`) | 05 |
| Doctor audio-verification status | Derived | computed per pass | 05 |
| Duplicate-merge receipt | Durable | library DB (audio-replacement receipts) | 05 |
| Maintenance/repair run | Durable | coordinator line (JSON) + task records | 05 |
| Browser session | Durable | auth DB (sessions) | 06 |
| Device token | Durable | auth DB (devices) | 06 |
| WebSocket ticket | Ephemeral | memory (`TicketStore`) | 06 |
| Pairing | Ephemeral | memory (`PairingStore`) | 06 |
| OIDC transaction | Ephemeral | memory | 06 |
| Presence | Ephemeral | memory (`Presence`) | 06 |
| Playback-sync group | Ephemeral | memory (`SyncGroups`) | 06 |

Evidence: `downtify/upgrade/store.py:1-8,30-31`;
`downtify/downloads/queue.py:1-19,404-434,659-673`;
`downtify/monitor/discovery_rotation.py:60-86`;
`downtify/library/trash.py:37-61`;
`downtify/auth/core.py:117,132-134`;
`downtify/player/presence.py:1-7`; `downtify/player/sync.py:1-11`.

Cross-references to the store records: `data-contracts/01-library-store.md`
(`DATA-01`, which owns the queue/log, ownership/visibility/trash and upgrades),
`data-contracts/02-monitor-and-doctor-stores.md` (`DATA-02`, watches and
processed state; `DATA-05`, audio-hash/kept-apart caches),
`data-contracts/03-auth-and-activity-stores.md` (`DATA-03`, users/sessions/paired
devices), and `data-contracts/04-settings-and-non-relational-state.md`
(`DATA-06`, the settings document).

## Holds in memory vs. in a store — the split

- **Held in memory** (ephemeral): the live download-queue item map, the pause
  switch's runtime flags and counters, presence entries, sync groups, tickets,
  pairings, OIDC transactions. Evidence: `downtify/services/state.py:313`
  (`download_jobs` is a dict on the app state); `downtify/downloads/queue.py:84-107`;
  `downtify/player/presence.py:57-64`; `downtify/player/sync.py:1-11`.
- **Held in a store** (durable): library-upgrade runs/jobs, YouTube-upgrade rows,
  audio-replacement receipts, hand-replaced files, the queue pause flag and the
  failed/pending download copies, monitor watches and their history, discovery
  rotation, trash items, sessions/devices. Evidence:
  `downtify/upgrade/store.py:1-8`; `downtify/downloads/queue.py:404-434`;
  `downtify/library/trash.py:60-75`; `downtify/monitor/core.py:603-604`.

## Technology record

| Concern | Technology | Evidence |
| --- | --- | --- |
| Store access | one dialect-aware `Database`/`Connection` abstraction (`as_database(name)`) | `downtify/core/db/core.py`; `downtify/downloads/queue.py:44,394` |
| Named stores | `'library'`, `'monitor'`, `'auth'` (and settings) | `downtify/services/state.py:312-321` |
| Queue pause persistence | table `download_queue_state` (key/value) | `downtify/downloads/queue.py:429-434,621-673` |
| Failed/pending copies | tables `pending_downloads`, `failed_downloads` | `downtify/downloads/queue.py:409-428` |
| Upgrade runs/jobs | tables in the library DB | `downtify/upgrade/store.py:150-170` |
| Trash | table `library_trash` (+ `library_trash_meta`, `library_trash_blocks`) | `downtify/library/trash.py:60-75` |
| Watches | table `monitored_playlists` | `downtify/monitor/core.py:603-604` |
| Sessions/devices | auth DB | `downtify/auth/core.py:103-127`; `data-contracts/03` |

## Rebuild obligations (RFC-2119 sense)

- A rebuild **MUST** keep each machine's *behaviour* — which transitions exist,
  their triggers and guards, and whether they survive a restart — even if it
  renames an internal value. (Classification: **inferred** from the observable
  contracts; corroborated by `FAIL-001`.)
- A rebuild **MUST** resume the durable machines from their live states after a
  restart and **MUST** treat ephemeral ones as re-derivable (see `STATE-03`
  below). Evidence: `downtify/upgrade/store.py:30-31`;
  `downtify/downloads/queue.py:1-19`.
- A rebuild **MUST** preserve the fail-closed guard on the only irreversible
  machine (music deletion). Evidence: `downtify/library/trash.py:971-1038`.
- A rebuild **SHOULD** keep the same wire-visible state names (queue item status,
  YouTube-upgrade status, doctor status, integration-check result) so clients and
  operators see a familiar vocabulary. Evidence:
  `downtify/services/downloads.py:1002,1044,1097`;
  `downtify/upgrade/youtube_store.py:28`; `downtify/doctor/core.py:156-161`;
  `downtify/integrations/check.py:41-43`.
- A rebuild **MAY** replace the carriers (SQLite/PostgreSQL) but MUST preserve
  which machines are durable and their resume behaviour. Evidence:
  `data-contracts/00-persistence-abstraction-and-backend-choice.md`.

### `STATE-03` — restart-resume rule

- **State set:** `LIVE_STATES = {scanning, ready, running, paused}` for a library
  upgrade run. Evidence: `downtify/upgrade/store.py:23-31` (observed).
- **Transition on restart:** a run in `scanning` is cancelled (an untrustworthy
  half-scan is dropped); a run in `running` is re-queued and either re-started or
  moved to `paused` when the global queue is paused. Evidence:
  `downtify/upgrade/runner.py:2184-2212` (observed).
- **A rebuild MUST** reproduce the same resume rule for the upgrade run (see 03).

### `STATE-02` — failure-isolation rule (machine view)

- **Statement:** a failing transition moves *that* entity to a terminal/failed
  state and leaves every other entity's state untouched; the process survives.
  Evidence: `downtify/services/downloads.py:1085-1130`;
  `downtify/library/trash.py:917-924` (observed; cross-link `FAIL-001`).

### `STATE-04` — rebuild obligations

- The obligations are the RFC-2119 list above; owned here so the index can cite
  a single id. Classification: **inferred**/`documented`.

## Compatibility & deviations

- **Two carriers, one model.** The rebuild MAY keep SQLite default and PostgreSQL
  optional; the durable/ephemeral split and resume rule are the invariant, not the
  table names. Evidence:
  `data-contracts/00-persistence-abstraction-and-backend-choice.md`.
- **Docstring vs. code.** Where a module docstring describes a state slightly
  differently from the code, this folder records the code; the module docstring is
  cited as `documented`.

## Open questions

- `Q-1` — **Complete persisted column set per machine.** Many machines have their
  in-memory or partial schema visible; the full durable column set is `unknown,
  see` the owning store and `data-contracts/01`. `unknown`.
- `Q-2` — **Cross-process visibility of ephemeral state** when the trash external
  worker or the maintenance coordinator runs beside the app. Partially `unknown`;
  see `downtify/library/trash.py:42-44` (`HIDDEN_RECHECK_SECONDS` re-reads the
  journal revision, implying a separate process may change it).

## Evidence index

| Statement | Evidence |
| --- | --- |
| Failure degrades one capability, not the server | `downtify/web/app.py:439-458,671-826,840-869`; `FAIL-001` |
| Upgrade run live states | `downtify/upgrade/store.py:23-31` |
| Upgrade resume after restart | `downtify/upgrade/runner.py:2184-2212` |
| Queue item is in-memory; pause/failed durable | `downtify/downloads/queue.py:1-19,404-434,659-673`; `downtify/services/state.py:313` |
| Trash is durable and fail-closed | `downtify/library/trash.py:37-61,971-1038` |
| Watches durable | `downtify/monitor/core.py:603-604` |
| Sessions/devices durable | `downtify/auth/core.py:103-127` |
| Presence/sync/tickets ephemeral | `downtify/player/presence.py:1-7`; `downtify/player/sync.py:1-11`; `downtify/auth/core.py:117,1508-1525` |
| Store abstraction and named stores | `downtify/core/db/core.py`; `downtify/services/state.py:312-321` |

Cross-links: `api-contracts.md` (`API-*`), `data-contracts.md` (`DATA-*`),
`failure-behavior.md` (`FAIL-001`), `operational-requirements.md` (`OPS-*`),
`authorization-model.md` (`SEC-AUTH-*`), `known-deviations.md` (`DEV-*`).

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
