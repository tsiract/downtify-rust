# Integration Contracts (Index)

> Purpose-first: this is the entry point for Downtify's **integration contracts**
> folder. It indexes the two halves of the model — the technology-free
> **capability layer** (`RES-*` responsibilities) and the **technology records**
> (`INT-*` contracts naming the concrete integration that carries each
> responsibility). Each topic now lives in its own sub-document.
> A rebuild team may keep or replace any technology as long as the responsibility
> is met. Companion document: `external-services.md` (`EXT-*`) records the
> third-party services themselves.
> Evidence: `downtify/integrations/`, `downtify/sources/`, `downtify/metadata/`,
> `downtify/tagging/`, `downtify/discovery/`, `downtify/core/`, `downtify/doctor/`.

## Sub-documents

| File | Covers | RES-* / INT-* ids |
| --- | --- | --- |
| `integration-contracts/01-responsibility-model.md` | responsibility catalogue + optionality policy + cross-cutting rules | RES-01..RES-19 |
| `integration-contracts/02-metadata-and-audio-sources.md` | Spotify link resolution, YouTube/yt-dlp acquisition, alternative sources, conversion/tagging, MusicBrainz catalogue, Aurral hand-over | RES-01/02/03/09; INT-01, INT-02, INT-03, INT-04, INT-10, INT-13 |
| `integration-contracts/03-lyrics-cover-and-identity.md` | lyrics providers, cover sources, identity (ISRC/AcoustID) | RES-04/05/06; INT-05, INT-06, INT-07 |
| `integration-contracts/04-external-music-servers.md` | ListenBrainz, Navidrome over Subsonic, Spotify companion, radio | RES-07/08/17/18; INT-08, INT-09, INT-14, INT-21 |
| `integration-contracts/05-operational-integrations.md` | notifications, Discord bot, MCP/AI helper, update check, yt-dlp self-repair, mDNS, outbound proxy | RES-10/11/12/13/14/16; INT-11, INT-12, INT-15, INT-16, INT-17, INT-18, INT-19 |
| `integration-contracts/06-persistence-and-cache-responsibility.md` | persistence, backups, cache & ephemeral coordination (**Valkey, PROPOSED**) | RES-15/19; INT-20, INT-22, INT-23 |

Identifier registry (unchanged in spirit; expanded, never renumbered):
`RES-*` = responsibility (owner: `01-responsibility-model.md`); `INT-*` = integration
contract (owner: the sub-document that carries it). The full `RES-01`..`RES-18`
table and every previously published `INT-01`..`INT-22` record are preserved
verbatim across the sub-documents.

## Cache decision (PROPOSED)

The observed system already caches derived data and holds short-lived
cross-session state in several places (a body-hash JSON/ETag middleware, an
on-disk cover cache and cover thumbnails, a lyrics-lookup cache, a Spotify
playlist cache, a monitor reconcile cache, and in-process rate-limiter / ticket /
pairing / presence maps). The Rust rebuild adopts **Valkey** (Redis-wire
compatible) for these cache and ephemeral-coordination duties (plus WS pub/sub
and buffered traffic counters), **optional with a graceful in-process fallback**.
This is a **deliberate deviation** from the observed "one container, no sidecars"
topology. It is recorded as the new responsibility **`RES-19`** with technology
record **`INT-23`**. Full detail: `integration-contracts/06-persistence-and-cache-responsibility.md`.

## Compatibility & deviations

- **No `RES-*`/`INT-*` identifier was renumbered.** `RES-01`..`RES-18` and
  `INT-01`..`INT-22` are preserved across the sub-documents.
- **`RES-19` / `INT-23` (Valkey) are PROPOSED, not observed.** The record is
  `INT-23` rather than `INT-19` because `INT-19` is already the observed
  outbound-proxy contract; reusing it would collide or force a renumber.
- **Topology deviation:** Valkey adds a second service, contradicting
  `deployment-architecture.md` ("no separate worker, queue process, scheduler or
  reverse proxy") and `target-architecture.md` §1 ("no new services, brokers or
  sidecars"). It is made acceptable only by being optional-with-fallback, and
  durable state stays in SQLite/PostgreSQL (`data-contracts.md`).
- The `<data>` placeholder means the `DATABASE_DIR` volume (`/data` by default);
  see `deployment-architecture.md`.

## Open questions

- **Q-IC-1** — Reconcile the Valkey deviation with `index.md`'s coverage table
  and `target-architecture.md` §1/§3 (both currently state a strict
  one-container/no-sidecar principle). Status: **open**.
- **Q-IC-2** — Confirm whether `RES-19` is optional (proposed) or required, and
  whether Valkey also carries traffic counters and WS pub/sub. Status:
  **PROPOSED / unresolved**.
- **Q-IC-3** — Live verification of external contracts (Spotify embed shape,
  Deezer `pipe.deezer.com` GraphQL, lrclib/NetEase/Kugou, the radio upstream) and
  the AI/Doctor LLM provider remains outstanding. Status: **unknown** (carried
  from the sub-documents).

## Evidence index

| Claim | Evidence |
| --- | --- |
| Folder structure / responsibilities | `integration-contracts/01-responsibility-model.md` .. `06-persistence-and-cache-responsibility.md` |
| Cache inventory + Valkey decision | `integration-contracts/06-persistence-and-cache-responsibility.md` (`INT-23`) |
| Single-container observed topology | `deployment-architecture.md:20-21` |
| Rust target one-container principle | `target-architecture.md` §1, §3 |
| Durable state stays in the database | `data-contracts.md` (`DATA-00`..`DATA-06`) |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
