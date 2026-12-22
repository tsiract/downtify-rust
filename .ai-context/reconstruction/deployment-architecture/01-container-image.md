# Container Image

> How the deployable artifact is built. **Capability layer:** a single,
> self-contained, immutable runtime image that carries the server, its Python
> dependencies, the pre-built single-page app and the external tools it shells
> out to (`ffmpeg`/`ffprobe`, Deno), started under a small init process.
> **Technology record:** the concrete multi-stage `Dockerfile` and the
> `ENTRYPOINT`/`CMD` wiring. Evidence: `Dockerfile:1-104`, `entrypoint.sh:1-9`.

## Scope

Covers the image build inputs (stages, bases, copied artifacts), the runtime
utilities the image installs, the image metadata/labels, and the process
entrypoint. It does **not** cover the volumes the image declares (see
`02-volumes-and-filesystem.md`), the variables it sets (see
`03-configuration-surface.md`), or how the process starts up once running (see
`04-startup-and-shutdown-sequence.md`).

**Classification key used below** — `observed` (read directly from build files),
`documented` (read from project docs), `inferred` (derived from observed
behaviour), `unknown` (not traced).

## Body

### Capability layer

The image must be a **multi-stage build that produces exactly one runtime
image** (no build toolchain, no package installer, no compilers ship). It must
contain: the application package, its pinned Python dependencies, the compiled
SPA bundle, and the external binaries the download path requires. It must run
under an init that forwards signals, and its entrypoint must start the server
without hard-coding the listen port. Evidence: `Dockerfile:1-104`.

### Technology record

A **multi-stage build** produces one runtime image. Evidence: `Dockerfile:1-104`.

| Stage | Base | Purpose | Evidence |
| --- | --- | --- | --- |
| `ffmpeg-bin` | `mwader/static-ffmpeg:latest` | Static `ffmpeg`/`ffprobe` binaries | `Dockerfile:1` |
| `deno-bin` | `denoland/deno:alpine` | Deno (YouTube signature solving) | `Dockerfile:2` |
| `builder` | `python:3.15-alpine` | Install Python dependencies from `requirements.txt` | `Dockerfile:4-11` |
| `frontend-builder` | `node:26-alpine` | Build the Vue SPA with `npm ci && npm run build` | `Dockerfile:17-25` |
| final | `python:3.15-alpine` | Minimal runtime, copies artifacts from the stages above | `Dockerfile:28` |

- The builder installs pinned wheels then **uninstalls `pip`** from the runtime
  copy so no package installer ships. Evidence: `Dockerfile:10-11,74`.
- The runtime image removes the base image's site-packages and copies in the
  exact environment built above. Evidence: `Dockerfile:74,81-82`.
- FFmpeg and ffprobe binaries are copied to `/usr/local/bin`. Deno plus its glibc
  runtime is copied and symlinked. Evidence: `Dockerfile:66-78`.
- Runtime Alpine utilities: `shadow`, `su-exec` (privilege drop), `tini` (init),
  `tzdata`. Evidence: `Dockerfile:59-64`.
- The SPA build output is copied to `./frontend/dist`. Evidence: `Dockerfile:88`.
- Scripts are normalized to Unix line endings. Evidence: `Dockerfile:91`.
- **Entrypoint:** `/sbin/tini -g -- ./entrypoint.sh`, which execs the server with
  `--host 0.0.0.0` and the configured log level; the port is resolved by the
  application (env → saved setting → default), never hard-coded here.
  Evidence: `Dockerfile:104`, `entrypoint.sh:3-9`.

Image labels record version `3.16.1`, AGPL-3.0 and the upstream source.
Evidence: `Dockerfile:30-43`.

### DEP records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `DEP-01` | One runtime image is produced by a multi-stage build; build inputs never ship. | observed | `Dockerfile:1-104` |
| `DEP-02` | `ffmpeg-bin` stage supplies static `ffmpeg`/`ffprobe`. | observed | `Dockerfile:1,77-78` |
| `DEP-03` | `deno-bin` stage supplies Deno plus its glibc loader. | observed | `Dockerfile:2,67-70` |
| `DEP-04` | `builder` stage installs pinned Python wheels and then removes `pip`. | observed | `Dockerfile:4-11` |
| `DEP-05` | `frontend-builder` stage builds the Vue SPA from a pinned lockfile. | observed | `Dockerfile:17-25` |
| `DEP-06` | Final stage swaps site-packages and adds init/privilege-drop/timezone utilities. | observed | `Dockerfile:59-64,74,81-82` |
| `DEP-07` | Image metadata records version `3.16.1`, licence AGPL-3.0 and upstream source. | observed | `Dockerfile:30-43` |
| `DEP-08` | `ENTRYPOINT` runs `tini -g -- ./entrypoint.sh`; the port is not hard-coded. | observed | `Dockerfile:104`, `entrypoint.sh:1-9` |

### Entrypoint behaviour

- `entrypoint.sh` reads `DOWNTIFY_LOG_LEVEL` (default `info`) and `exec`s
  `python main.py web --host 0.0.0.0 --log-level "${LOG_LEVEL}"`. It passes **no
  `--port`**, so the application resolves the port itself.
  Evidence: `entrypoint.sh:3-9`.
- `tini` runs as PID 1 with `-g` (signal group), so container stop signals reach
  the server and the process is reaped. Evidence: `Dockerfile:104`.
- The image sets `PATH` to include `/home/downtify/.local/bin`.
  Evidence: `Dockerfile:93`.

### Environment baked into the image

The image sets non-secret defaults as `ENV` (these are initial defaults, not a
deployment contract): `PYTHONDONTWRITEBYTECODE=1`, `PYTHONUNBUFFERED=1`,
`PYTHON_COLORS=0`, `DOWNTIFY_LOG_LEVEL=info`, `DOWNTIFY_HEALTHCHECK=1`,
`UID=1000`, `GID=1000`, `UMASK=022`. Evidence: `Dockerfile:46-53`.

> Note: `UID`/`GID`/`UMASK` are declared as image `ENV` and documented as
> controlling written-file ownership (`CLAUDE.md:16`, `CONTRIBUTING.md:203`), but
> the shipped `entrypoint.sh` **does not invoke `su-exec`** to drop privileges.
> The privilege-drop step is therefore `unknown` at deploy time; see
> `02-volumes-and-filesystem.md` DEP-13.

## Compatibility & deviations

- **Rebuild requirement:** the runtime image must remain a single immutable
  artifact that contains the SPA and the external tools, with an init as PID 1;
  the port must never be baked into the entrypoint. Evidence: `Dockerfile:104`,
  `entrypoint.sh:3-9`.
- **Documented ↔ observed deviation:** the presence of `su-exec` in the image is
  observed, but an active privilege-drop call in `entrypoint.sh` is **not**
  observed (the script `exec`s Python directly). Treat "privilege drop" as
  declared-but-unconfirmed. Evidence: `Dockerfile:62`, `entrypoint.sh:1-9`.
- The `python:3.15-alpine` and `node:26-alpine` bases are the observed pins;
  a rebuild MAY change the base image but MUST preserve the stage outputs and
  the "no build tooling ships" property. Evidence: `Dockerfile:4,17,28`.

## Open questions

- `Q-01` — Is the `su-exec` privilege-drop actually exercised by any deployed
  entrypoint, or is it dormant? The shipped script does not call it.
  Evidence: `entrypoint.sh:1-9`. Class: unknown.
- `Q-02` — Are the `requirements.txt` versions fully pinned (hashes), or only
  version-constrained? Not traced here. Class: unknown.
- `Q-03` — Does anything depend on the exact `python:3.15` minor/Alpine tag for
  ABI reasons? Not traced. Class: unknown.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `Dockerfile:1-104` | Whole multi-stage build |
| `Dockerfile:1-2` | `ffmpeg-bin`, `deno-bin` stages |
| `Dockerfile:4-11` | `builder` stage + pip removal |
| `Dockerfile:17-25` | `frontend-builder` stage |
| `Dockerfile:28` | final runtime base |
| `Dockerfile:30-43` | image labels/metadata |
| `Dockerfile:46-53` | baked `ENV` defaults |
| `Dockerfile:59-64` | runtime utilities (`shadow`,`su-exec`,`tini`,`tzdata`) |
| `Dockerfile:66-78` | Deno + ffmpeg/ffprobe copies |
| `Dockerfile:81-82,88,91` | site-packages swap, SPA copy, line-ending fix |
| `Dockerfile:93,95-104` | PATH, volumes, EXPOSE, HEALTHCHECK, ENTRYPOINT |
| `entrypoint.sh:1-9` | entrypoint behaviour (host, log level, no port) |
| `CLAUDE.md:16`, `CONTRIBUTING.md:203` | documented UID/GID/UMASK claim |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
