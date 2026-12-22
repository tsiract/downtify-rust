# API Contracts — index

> **Purpose.** This is the stable entry point for every interface contract the
> rebuilt system must expose. It states the interface families, the cross-cutting
> conventions they all share, and links each operation group to its detailed
> sub-document in `api-contracts/`. A rebuild team must be able to re-implement
> the whole external surface — request/response shapes, auth, status codes and
> error behaviour — from this folder alone, with no access to the source.
>
> This file is the index; the detail lives in the numbered sub-documents. The
> single-file version of this document was expanded into this folder (same
> `API-*` group ids) so each family stays readable.

Evidence base for the whole folder: `downtify/web/routers.py`,
`downtify/web/app.py`, `downtify/web/routes/*.py`, `downtify/auth/core.py`,
`downtify/subsonic/*`, and the per-family source cited in each sub-document.

## Interface overview (capability layer)

Downtify exposes **four interface families** on one HTTP origin:

1. **Web/App JSON API** under `/api/...` — the API the bundled web UI and the
   first-party mobile apps call. JSON in, JSON out.
2. **Library file routes outside `/api`** — `/list`, `/tracks`, `/media/{path}`,
   `/cover`, `/lyrics`, `/delete`, and a ZIP archive hand-off. These serve bytes
   and listings, not a typed JSON resource model.
3. **Subsonic/OpenSubsonic API** under `/rest/<method>` (and `/rest/<method>.view`)
   — a *third-party-compatible* interface so Subsonic-family players can browse,
   stream, star and scrobble. XML/JSON/JSONP.
4. **A live channel** — one WebSocket at `/api/ws` carrying library/queue/device
   change pushes and real-time playback-sync signalling.

Plus a **static surface**: the compiled web GUI is mounted at `/` and library
audio at `/downloads`.

Coverage note: the surface is large (~360 route registrations across ~42 route
modules plus the radio router). The folder groups them into families with stable
ids; it lists representative operations per family rather than every alias.

## Cross-cutting conventions

Reproduced verbatim on every endpoint. Full detail, with evidence, is in
[01-system-health-and-conventions.md](api-contracts/01-system-health-and-conventions.md):

- **One origin** serves browsers, first-party apps, third-party Subsonic players
  and the compiled GUI.
- **Ranked access**: a caller holds exactly one scope; a route needs one; access is
  `held >= needed` over `public < client < user < admin`.
- **A library-only mode** can deny every operation that would fetch, resolve or
  suggest music externally while local answers keep working.
- **Predictable edges**: responses ≥ 1000 bytes are gzip-compressed (level 4); a
  fixed set of JSON list endpoints emits `ETag` and answers `304`; CORS allows any
  origin but never sends credentials cross-origin; cross-origin callers may read
  `Accept-Ranges, Content-Length, Content-Range, ETag, X-Downtify-Transcoded`;
  long-running operations answer `202` with a job id to poll.

## Sub-documents in this folder

Each sub-document keeps the parent `API-*` group id(s) from the original single
file and registers per-operation sub-ids `API-<GROUP>-<NN>` in a table at its top.

| # | Sub-document | Group ids | Status |
| --- | --- | --- | --- |
| 01 | [System, health and cross-cutting conventions](api-contracts/01-system-health-and-conventions.md) | `API-01`, references `API-30` | generated |
| 02 | [Authentication and sessions](api-contracts/02-authentication-and-sessions.md) | `API-02` | generated |
| 03 | [Accounts, users and playback sync](api-contracts/03-accounts-users-and-playback-sync.md) | `API-03` | generated |
| 04 | [Search, URL resolution and previews](api-contracts/04-search-url-and-preview.md) | `API-04` | generated |
| 05 | [Downloads and download queue](api-contracts/05-downloads-and-queue.md) | `API-05`, `API-06` | generated |
| 06 | [Library catalog and library tools](api-contracts/06-library-catalog-and-tools.md) | `API-07`, `API-08` | generated |
| 07 | [Playlists](api-contracts/07-playlists.md) | `API-09` | generated |
| 08 | [Likes and audio streaming](api-contracts/08-likes-and-streaming.md) | `API-10`, `API-11` | generated |
| 09 | [Podcasts](api-contracts/09-podcasts.md) | `API-12` | generated |
| 10 | [Monitor, wanted, discover and artists](api-contracts/10-monitor-discover-artists.md) | `API-13`, `API-14`, `API-15` | generated |
| 11 | [Settings, integrations and maintenance tools](api-contracts/11-settings-and-integrations.md) | `API-16`, `API-18`, `API-19`, `API-24`–`API-27`, `API-29`, `API-33`–`API-40` | generated |
| 12 | [Doctor and Doctor AI](api-contracts/12-doctor-and-ai.md) | `API-22`, `API-23` | generated |
| 13 | [Mobile API (`/api/v1`)](api-contracts/13-mobile-api.md) | `API-20` | generated |
| 14 | [Trash and download policy](api-contracts/14-trash-and-download-policy.md) | `API-21`, `API-28` | generated |
| 15 | [Subsonic / OpenSubsonic](api-contracts/15-subsonic.md) | `API-31` | generated |
| 16 | [Library file routes](api-contracts/16-file-routes.md) | `API-32` | generated |
| — | [Live channel (WebSocket `/api/ws`)](api-contracts/01-system-health-and-conventions.md) | `API-30` | generated (in 01) |

Group→sub-document mapping is 1:1 with the original `API-01`…`API-40` set; the
only regrouping is that closely-related groups share a document (e.g. `API-05`
and `API-06`; `API-07` and `API-08`).

## The consumer of this folder

The bundled web UI is documented separately; each screen's calls map back to a
group here. See the [Web Frontend index](web-frontend.md) (client state →
route-family map is in `web-frontend/07-client-state-and-api.md`).

## Compatibility and deviations

- The `API-*` group ids are stable and unchanged from the single-file version;
  per-operation sub-ids are new and additive.
- The Subsonic error model (HTTP `200` with a failed status document) is a
  deliberate deviation from HTTP semantics the rebuild MUST preserve; see 15.
- `POST /api/download/url` returns a bare filename string (or an
  `already_in_library` object) rather than a typed resource; see 05.

## Open questions

- **Q-1** Exact response JSON schemas where only a builder function is visible
  (aggregate listings, reconcile results, job documents) — tracked per
  sub-document; blocks full schema-equivalence, not behavioural equivalence.
- **Q-2** The complete Subsonic method set was enumerated to the extent the
  handler table allowed; a few methods' parameter edge cases remain
  `unknown, see downtify/subsonic/*`.
- **Q-3** Live external API contracts (Spotify anonymous endpoints, Deezer
  GraphQL, lrclib/NetEase/Kugou) are recorded from code, not verified against the
  live services; see `external-services.md`.

## Evidence index

Folder-level evidence: `downtify/web/routers.py`, `downtify/web/app.py`,
`downtify/auth/core.py`. Per-group evidence is listed at the end of each
sub-document. Classification: observed, inferred.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify.
