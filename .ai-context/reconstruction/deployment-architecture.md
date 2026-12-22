# Deployment Architecture

> How Downtify is packaged and run. Capability layer: a single self-contained
> service process that serves an HTTP/WebSocket API, a static single-page app and
> a music library over two mounted volumes, backed by one of two database
> backends. Technology record: the concrete image build and runtime variables.
> This is the **index** of the deployment-architecture topic; each area below
> expands into a numbered sub-document. Evidence: `Dockerfile`,
> `docker-compose.yml`, `.env.example`, `entrypoint.sh`, `healthcheck.sh`,
> `downtify/core/paths.py`, `downtify/web/app.py`, `docs/database.md`.

## Scope

The deployment topic is split because it outgrew one readable document. This
index names the sub-documents, the records they define, and the deployment
topology at a glance. Records are stable `DEP-*` ids defined once in the file
named below.

## Sub-documents

| File | Covers | DEP-* ids |
| --- | --- | --- |
| `deployment-architecture/01-container-image.md` | Multi-stage build, stages, runtime utilities, labels, entrypoint | `DEP-01`–`DEP-08` |
| `deployment-architecture/02-volumes-and-filesystem.md` | `/downloads` + `/data` contract, in-progress→completed staging, SPA location, ownership | `DEP-09`–`DEP-13` |
| `deployment-architecture/03-configuration-surface.md` | Full env-var table, `.env` loading, `settings.json` persistence | `DEP-14`–`DEP-16` |
| `deployment-architecture/04-startup-and-shutdown-sequence.md` | Load-bearing startup ordering, shutdown, idempotent/resumable restart | `DEP-17`–`DEP-19` |
| `deployment-architecture/05-database-backends-and-topology.md` | SQLite vs PostgreSQL, WAL, migrations/markers, pool config, compose profile, PROPOSED embedded-SQLite default + optional Valkey, quotas/disk guard | `DEP-20`–`DEP-27` |
| `deployment-architecture/06-networking-health-and-discovery.md` | Port/bind resolution, `/api/health`, healthcheck, mDNS, DNS, egress proxy | `DEP-28`–`DEP-34` |

Stable-ID note: `DEP-*` denotes a **deployment record**. The registry of these
ids lives per file; this index only maps file → id range.

## Topology summary

**Shape.** One long-running server process. It owns:
- the HTTP + WebSocket API and the Subsonic bridge,
- the static single-page app bundle,
- the on-disk music library and its metadata,
- background loops (see `operational-requirements.md`),
- the database connection (SQLite files or PostgreSQL).

There is no separate worker, queue process, scheduler or reverse proxy in the
packaged deployment. Evidence: `downtify/web/app.py:637`, `entrypoint.sh:7-9`.

```text
        ┌─────────────────────────── one container ───────────────────────────┐
Browser │  static SPA  +  /api HTTP + /api/ws WebSocket + /rest Subsonic        │
   │    │            │                                                          │
   └───►│  FastAPI app (uvicorn)  ── background loops ── yt-dlp / ffmpeg / deno  │
        │            │                                                          │
        │   /downloads  (music)        /data  (SQLite files | PG conn + secrets)│
        └───────────────────────────────────────────────────────────────────────┘
                                   │ outbound (proxy-aware)
                                   ▼
   YouTube / YT Music / Spotify embed / Deezer / iTunes / MusicBrainz / lrclib /
   ListenBrainz / slskd / Deemix / Navidrome / OIDC provider / GitHub Releases
```

**PROPOSED topology (rebuild target, labelled — not observed).** The Rust
rebuild defaults to **embedded SQLite (bundled)** and **MAY** add an **optional
Valkey** service for caching/coordination — a deliberate deviation from the
observed "one container, no sidecars" shape above. When Valkey is absent the
behaviour must match the observed single-container model. See
`deployment-architecture/05-database-backends-and-topology.md` `DEP-26`.
Evidence for the observed baseline: `docker-compose.yml:1-65`,
`docs/database.md:7-16`.

## Compatibility & deviations

- **Rebuild requirement:** the deployment shape, the two-volume split, the
  `EXPOSE 8000` + `/api/health` probe, the env surface, and startup
  idempotence/resumability are contracts. Evidence: `Dockerfile:95-104`,
  `downtify/web/app.py:642-881`.
- **PROPOSED (not observed):** embedded-SQLite default and optional Valkey —
  see the topology summary and `05-database-backends-and-topology.md` `DEP-26`.
- **Documented ↔ observed deviations carried in the sub-documents:** the SPA path
  default differs between code and `.env.example` (`02`); the port-source wording
  is `Settings > Server` in code but was documented as `Settings > Apps` (`06`);
  `su-exec` privilege drop is present in the image but not invoked by the shipped
  entrypoint (`01`).
- **No sidecars, no packaged reverse proxy/TLS** in the observed deployment; a
  reverse proxy is assumed external. Evidence: `downtify/web/app.py:637`,
  `entrypoint.sh:7-9`.

## Open questions

- `Q-19` — Resource limits (CPU/memory caps, ulimits) are not set in the image or
  compose; the operator's orchestrator supplies them. Class: unknown.
- `Q-20` — TLS termination is not part of the image; a reverse proxy is assumed
  but not packaged. Class: unknown.
- `Q-21` — `MIGRATED_TO_SQLITE` marker semantics (mirror of the PostgreSQL
  marker) were seen referenced at startup but its writer was not traced.
  Class: unknown. Evidence: `downtify/web/app.py:618-640`.
- Per-sub-document questions live in each file as `Q-01`…`Q-18`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `Dockerfile:1-104` | image build, volumes, EXPOSE, HEALTHCHECK, ENTRYPOINT |
| `docker-compose.yml:1-65` | services, volumes, DNS, opt-in postgres profile |
| `.env.example:1-23` | environment surface example |
| `entrypoint.sh:1-9` | entrypoint (host, log level, no port) |
| `healthcheck.sh:1-15` | container probe |
| `downtify/core/paths.py:14-24` | path variables + `.env` load |
| `downtify/web/app.py:637-881` | build_app, startup, shutdown |
| `docs/database.md:1-186` | backend selection, WAL, migrations, pool, compose |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
