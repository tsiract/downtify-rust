# Volumes and Filesystem

> Where the running service keeps its state. **Capability layer:** all
> persistent state lives on two operator-managed volumes — the music library and
> a state directory — and the server stages in-progress downloads outside the
> library so an unfinished file is never visible to a library scan.
> **Technology record:** the two declared Docker volumes, the `DOWNLOAD_DIR` /
> `DATABASE_DIR` / `YTDLP_DIR` / `WEB_GUI_LOCATION` paths and the yt-dlp
> `in-progress/` → `completed/` staging. Evidence: `Dockerfile:95-96`,
> `downtify/core/paths.py:18-24`, `downtify/sources/ytdlp/folder.py:1-139`.

## Scope

Covers the two volumes, the filesystem layout inside them, the staging hand-off
that keeps half-written files out of the library, the SPA bundle location, and
file ownership. It does **not** cover the image build (see
`01-container-image.md`) or the database files that live under `/data` beyond
their location (see `05-database-backends-and-topology.md`).

## Body

### Capability layer

The server must split state across **two mounts**: a **library root** (finished
media the operator manages and backs up themselves) and a **state root** (the
only thing a backup must capture — databases, secrets, settings, caches). A
**work area** for the downloader must sit under the state root, never inside the
library, and must hand a finished file into the library only once it is complete
and tagged. Nothing stateful may be written into the image layer.
Evidence: `Dockerfile:95-96`, `downtify/core/paths.py:18-24`.

### Technology record

Two declared volumes. Evidence: `Dockerfile:95-96`.

| Mount | Variable | Default | Holds |
| --- | --- | --- | --- |
| `/downloads` | `DOWNLOAD_DIR` | `/downloads` | The music library (finished songs, playlists-as-files, artist art) |
| `/data` | `DATABASE_DIR` | `/data` | Databases, `yt-dlp` work dir, secrets, backups |

- `YTDLP_DIR` defaults to `<DATABASE_DIR>/ytdlp`; downloads land in an
  `in-progress/` area and move into the library through `completed/`, so a
  half-finished file is never inside the music folder.
  Evidence: `downtify/core/paths.py:20-23`.
- The server creates both directories at startup if missing.
  Evidence: `downtify/web/app.py:638-639`.
- The SPA location defaults to `/downtify/frontend/dist` in code and is
  overridden by `WEB_GUI_LOCATION` (`/frontend/dist` in `.env.example`).
  Evidence: `downtify/core/paths.py:24`, `.env.example:2`.
- **Rebuild requirement:** the two-volume split is a contract. `/data` is the
  only stateful location to back up; `/downloads` is user data the operator
  already manages. A rebuild must not write state into the image layer.

### Staging: `in-progress/` → `completed/` → library

The downloader's work root holds exactly two folders:

- `in-progress/` — one sub-folder per download (named from a random hex id),
  where yt-dlp writes its `.part` file, the upstream audio and the converted
  file. The folder is removed however the download ends, so a failed or stopped
  download never leaves a half-done or untagged file in the library.
  Evidence: `downtify/sources/ytdlp/folder.py:6-9,68-77`.
- `completed/` — a finished, tagged song on its way into the library, kept at
  the same relative path it will occupy there. A song left here by a restart is
  moved into the library at the next start. Evidence:
  `downtify/sources/ytdlp/folder.py:10-12,79-93`.

Hand-off into place is **atomic per file**: a rename on the same filesystem, or
— across filesystems — a copy to a hidden sibling name (`.<name>.downtify-moving`)
followed by `fsync` and a rename into place. Evidence:
`downtify/sources/ytdlp/folder.py:32-57`.

Recovery on startup (`YtdlpFolder.recover`) drops leftovers under `in-progress/`
and moves what `completed/` holds into the library, **not overwriting a newer
file** the library already has. Evidence: `downtify/sources/ytdlp/folder.py:95-138`.

### SPA and library mounts inside the running app

The application mounts the library root read-only-style at `/downloads` and
mounts the SPA bundle at `/` with HTML fallback. Evidence:
`downtify/web/app.py:1077-1086`.

### DEP records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `DEP-09` | `/downloads` (`DOWNLOAD_DIR`) is the music-library volume. | observed | `Dockerfile:95`, `downtify/core/paths.py:18` |
| `DEP-10` | `/data` (`DATABASE_DIR`) is the state volume: databases, secrets, settings, backups. | observed | `Dockerfile:96`, `downtify/core/paths.py:19` |
| `DEP-11` | yt-dlp work dir (`YTDLP_DIR`, default `<DATABASE_DIR>/ytdlp`) stages `in-progress/` → `completed/` → library; the move into place is atomic. | observed | `downtify/core/paths.py:20-23`, `downtify/sources/ytdlp/folder.py:32-138` |
| `DEP-12` | The SPA bundle is served from `WEB_GUI_LOCATION` (code default `/downtify/frontend/dist`; `.env.example` `/frontend/dist`) mounted at `/`. | observed | `downtify/core/paths.py:24`, `downtify/web/app.py:1082-1086` |
| `DEP-13` | Written-file ownership is controlled by `UID`/`GID`/`UMASK` (image env defaults `1000`/`1000`/`022`); the active privilege-drop call is not confirmed. | documented / partially unknown | `Dockerfile:51-53`, `CLAUDE.md:16`, `entrypoint.sh:1-9` |

## Compatibility & deviations

- **Rebuild requirement:** keep the two-mount split; keep the downloader work
  area under the state root; keep the "complete before visible" hand-off
  (atomic rename, or copy + `fsync` + rename across filesystems); keep recovery
  of `completed/` on restart. Evidence: `downtify/core/paths.py:20-23`,
  `downtify/sources/ytdlp/folder.py:37-57,95-138`.
- **Deviation:** the code default SPA path (`/downtify/frontend/dist`) differs
  from `.env.example` (`/frontend/dist`); the image copies the bundle to
  `./frontend/dist`, so the example value matches the image, not the code
  default. Evidence: `downtify/core/paths.py:24`, `.env.example:2`,
  `Dockerfile:88`. (See `known-deviations.md`.)
- Ownership (`UID`/`GID`/`UMASK`) is declared in the image and documented, but
  `entrypoint.sh` does not apply it in the shipped image (see
  `01-container-image.md` Q-01). Class: partially unknown.

## Open questions

- `Q-04` — Is the `in-progress/` folder guaranteed removable on crash (e.g. on
  `SIGKILL`), given only a normal-exit finally-block is observed? Class:
  inferred/unknown. Evidence: `downtify/sources/ytdlp/folder.py:72-77`.
- `Q-05` — What is the retention/size policy for the `completed/` staging tree
  if a move repeatedly fails? Not traced. Class: unknown.
  Evidence: `downtify/sources/ytdlp/folder.py:110-130`.
- `Q-06` — Does the server require the two mounts to be on the same filesystem,
  or is the cross-filesystem copy path the supported configuration? Observed
  handling exists for both; no stated requirement. Class: unknown.
  Evidence: `downtify/sources/ytdlp/folder.py:43-57`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `Dockerfile:95-96` | two declared volumes |
| `downtify/core/paths.py:18-24` | `DOWNLOAD_DIR`/`DATABASE_DIR`/`YTDLP_DIR`/`WEB_GUI_LOCATION` defaults |
| `downtify/web/app.py:638-639` | directories created at startup |
| `downtify/web/app.py:1077-1086` | `/downloads` + SPA mounts |
| `downtify/sources/ytdlp/folder.py:1-139` | staging, atomic move, recovery |
| `.env.example:2` | `WEB_GUI_LOCATION` example value |
| `Dockerfile:51-53` | `UID`/`GID`/`UMASK` env |
| `CLAUDE.md:16`, `CONTRIBUTING.md:203` | documented ownership claim |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
