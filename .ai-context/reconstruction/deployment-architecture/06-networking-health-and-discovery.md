# Networking, Health and Discovery

> How the service is reached, probed and found. **Capability layer:** the
> service listens on one TCP port (resolved from a defined precedence), is
> probed over HTTP for liveness, can advertise itself on the LAN, and can route
> its egress through a proxy. **Technology record:** port/bind resolution, the
> `/api/health` contract, the container `HEALTHCHECK`, mDNS announcement, DNS
> resolvers and the egress-proxy policy. Evidence: `entrypoint.sh`, `Dockerfile`,
> `healthcheck.sh`, `downtify/core/server_port.py`, `downtify/core/mdns.py`,
> `downtify/core/proxy.py`, `downtify/web/routes/system.py`,
> `docker-compose.yml`.

## Scope

Covers listening port/bind resolution, the health endpoint and container probe,
LAN discovery, DNS resolvers and the egress proxy. It does **not** cover TLS
termination, the reverse-proxy assumption, or resource limits (see the index
"Compatibility & deviations" and open questions).

## Body

### Capability layer

The service listens on a single port chosen by a defined precedence, always
binds inside the container to all interfaces, answers a health probe over HTTP,
and (optionally) advertises itself over mDNS so apps find it on the LAN. All
outbound HTTP may be routed through a proxy.
Evidence: `downtify/core/server_port.py`, `entrypoint.sh:7-9`,
`downtify/core/mdns.py`, `downtify/core/proxy.py`.

### Technology record — networking

- **Port:** `8000` by default (`EXPOSE 8000`), overridable by `DOWNTIFY_PORT`,
  else the port saved in `Settings > Apps`, else 8000. On start the chosen port
  is written to `/tmp/downtify.port`. Evidence: `Dockerfile:99`,
  `entrypoint.sh:5-6`, `healthcheck.sh:14`.
  - Observed precedence (code): `--port` → `DOWNTIFY_PORT`/`PORT` env →
    `Settings > Server` (`<data>/server.json`) → `8000`. The first two cannot be
    changed from Settings. Evidence: `downtify/core/server_port.py:63-84`,
    `operational-requirements.md` OPS-14.
- **Bind address:** `0.0.0.0` in the container. Evidence: `entrypoint.sh:8`.
- **mDNS discovery:** an optional announcer advertises the service on the LAN
  (`_downtify._tcp.local.`) with the running version, host and port when network
  discovery is enabled. Evidence: `downtify/web/app.py:827-837`,
  `downtify/core/mdns.py`.
  - The TXT record carries `id`, `name`, `version`, `api`, `port`, `scheme`,
    `path`; `DOWNTIFY_DISCOVERY=false` (or `0`/`no`/`off`) turns it off.
    Evidence: `downtify/core/mdns.py:33,38-64`.
- **DNS:** compose pins public resolvers (`1.1.1.1`, `1.0.0.1`).
  Evidence: `docker-compose.yml:38-40`.
- **Egress proxy:** all outbound HTTP can be routed through a proxy
  (`DOWNTIFY_PROXY`, `DOWNTIFY_PROXY_STRICT`, `DOWNTIFY_PROXY_BYPASS`).
  Evidence: `.env.example:5-9`, `downtify/core/proxy.py`.
  - Supported proxy schemes: `http`, `https`, `socks5`, `socks5h`; local
    bypasses (`localhost`, `127.0.0.1`, `::1`) are added when a proxy is set;
    strict mode requires a proxy and rejects `NO_PROXY=*`.
    Evidence: `downtify/core/proxy.py:48-110,120-126`.

### Technology record — health check

The container health probe requests `http://127.0.0.1:<port>/api/health` with
`wget`. `HEALTHCHECK` runs every 30 s, 5 s timeout, 20 s start period, 3
retries. Evidence: `Dockerfile:101-102`, `healthcheck.sh:14-15`.

- `DOWNTIFY_HEALTHCHECK=0` (or `false`/`no`/`off`) makes the probe always report
  healthy without touching the server (for an orchestrator that owns liveness).
  Evidence: `healthcheck.sh:8-10`.
- `/api/health` returns non-OK (503 `database_unavailable`) only when the
  PostgreSQL backend is unreachable; SQLite-only deployments answer OK.
  Evidence: `api-contracts.md` API-01, `docs/database.md`,
  `downtify/web/routes/system.py:48-72`, `downtify/core/db/runtime.py:66-79`.
- Otherwise it returns `200` `{"status": "ok", "version": ...}`.
  Evidence: `downtify/web/routes/system.py:72`.
- The probe URL is public in the route table (no auth required).
  Evidence: `downtify/auth/core.py:1005`.

### DEP records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `DEP-28` | Listening port resolves as `--port` → `DOWNTIFY_PORT`/`PORT` env → `Settings > Server` (`<data>/server.json`) → `8000`, and is written to `/tmp/downtify.port`. | observed | `downtify/core/server_port.py:63-84,104-110`, `healthcheck.sh:14` |
| `DEP-29` | The container binds `0.0.0.0`; the default port is `8000` (`EXPOSE 8000`). | observed | `entrypoint.sh:8`, `Dockerfile:99` |
| `DEP-30` | `/api/health` is a liveness probe: `200 {"status":"ok"}` normally; `503 {"status":"database_unavailable"}` only when PostgreSQL is unreachable; never fails on SQLite. | observed | `downtify/web/routes/system.py:48-72`, `downtify/core/db/runtime.py:66-79` |
| `DEP-31` | The container `HEALTHCHECK` `wget`s `http://127.0.0.1:<port>/api/health` every 30 s (5 s timeout, 20 s start period, 3 retries); `DOWNTIFY_HEALTHCHECK=0` forces healthy. | observed | `Dockerfile:101-102`, `healthcheck.sh:8-15` |
| `DEP-32` | Optional mDNS announcer advertises `_downtify._tcp.local.` with id/name/version/api/port/scheme/path when discovery is enabled and an identity exists. | observed | `downtify/core/mdns.py:33-64`, `downtify/web/app.py:827-837` |
| `DEP-33` | The shipped compose pins DNS resolvers `1.1.1.1` and `1.0.0.1`. | observed | `docker-compose.yml:38-40` |
| `DEP-34` | Outbound HTTP honours a proxy policy (`DOWNTIFY_PROXY`, `_STRICT`, `_BYPASS`) supporting http/https/socks5/socks5h with local bypasses and a strict mode. | observed | `downtify/core/proxy.py:37-171`, `.env.example:5-9` |

## Compatibility & deviations

- **Rebuild requirement:** keep the port precedence and the `/tmp/downtify.port`
  hand-off; keep the health contract (process-alive vs database-reachable) and
  the always-healthy SQLite path; keep egress under the configured proxy policy.
  Evidence: `downtify/core/server_port.py`, `downtify/core/db/runtime.py:66-79`,
  `security-requirements.md` SEC-17.
- **Documented ↔ observed wording:** the original deployment note described the
  third port source as `Settings > Apps`; the code reads `Settings > Server`
  (`<data>/server.json`). The precedence is otherwise identical.
  Evidence: `downtify/core/server_port.py:3-7`, `operational-requirements.md`
  OPS-14.

## Open questions

- `Q-16` — TLS termination is not part of the image; a reverse proxy is assumed
  but not packaged. Class: unknown (assumed external).
- `Q-17` — Resource limits (CPU/memory caps, ulimits) are not set in the image or
  compose; the operator's orchestrator supplies them. Class: unknown.
- `Q-18` — Does mDNS reach the LAN only under `network_mode: host`? The module
  notes multicast stays inside the default bridge network. Class: documented.
  Evidence: `downtify/core/mdns.py:13-17`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `entrypoint.sh:5-9` | bind host, no `--port` |
| `Dockerfile:99,101-102` | `EXPOSE 8000`, `HEALTHCHECK` |
| `healthcheck.sh:8-15` | probe toggle, port fallback, wget target |
| `downtify/core/server_port.py:26-33,63-84,104-110` | port precedence + runtime file |
| `downtify/core/mdns.py:33-64` | service type + TXT record |
| `downtify/web/app.py:827-837` | announcer start |
| `docker-compose.yml:38-40` | DNS resolvers |
| `downtify/core/proxy.py:37-171` | proxy policy |
| `downtify/web/routes/system.py:48-72` | health endpoint body |
| `downtify/core/db/runtime.py:66-79` | PG-only health failure |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
