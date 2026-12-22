# Product Overview

## Scope and purpose

Downtify is a **self-hosted music system**: it downloads audio for a pasted link or
search query, tags it into a media-library-quality file, indexes it, and serves it back
as a streaming app (browser player + Subsonic API + M3U files for Jellyfin/Navidrome/Plex).
Secondary purposes: scheduled playlist/artist monitoring, library health repair (`Doctor`),
and multi-user accounts with sharing.

- Meta-level statement: "Paste a link. Get the music." Evidence: `README.md:9-14`.
- Pipeline shape (metadata → match → download+tag): Evidence: `docs/how-it-works.md:7-12`.
- Distribution: one Docker image (amd64 + arm64), SQLite or PostgreSQL. Evidence: `README.md:61-63`, `Dockerfile`.

## Explicit non-goals (observed)

- **No Spotify credentials.** Metadata is scraped from public Spotify embed pages; audio never comes from Spotify. Evidence: `README.md:199-203`, `docs/how-it-works.md:14-20`.
- **No "code walkthrough" intent.** This package specifies behaviour; the Rust target is a rebuild, not a port-by-copy.

## Actors / roles

| Actor | Description | Evidence |
| --- | --- | --- |
| Anonymous / public | Can read health, server info, auth status, OIDC start/callback. | `downtify/auth/core.py:1001` (RULES), `downtify/web/routes/auth.py:145,300,350,380` |
| Authenticated user | Any signed-in principal (browser session, paired device, signed URL). | `downtify/auth/core.py:84-92` (scopes) |
| Browser user (role `user`) | Session-cookie principal with a user account. | `downtify/auth/core.py` sessions; `downtify/auth/users.py` |
| Admin | Elevated role; manages users, settings, providers, maintenance, Doctor, backups. | `downtify/web/admin_access.py:14`, `downtify/auth/core.py:1001` |
| Paired app / device | Mobile or Subsonic client holder of a device token or app password. | `downtify/web/routes/auth.py:537-709`, `downtify/auth/core.py:124-128` |
| External client (Subsonic) | Symfonium/Feishin/DSub/etc. speaking the Subsonic protocol. | `downtify/subsonic/protocol.py:20` |
| Companion services (machine actors) | slskd, Deemix, Navidrome, ListenBrainz, SUB/WAVE radio. | `downtify/integrations/*`, `downtify/sources/*` |

Multi-user model: a **shared library by default**, with optional per-user isolation
(ownership, per-user folders, quotas) and per-playlist sharing. Evidence: `README.md:165`,
`downtify/services/access.py`.

## Capability map

C = core (required for the headline flow); R = recommended; O = optional/toggleable.

| # | Capability ID | Name | Band |
| --- | --- | --- | --- |
| 1 | `CAP-01` | Link & query resolution (Spotify/Deezer/YT Music/SoundCloud/CSV/search) | C |
| 2 | `CAP-02` | Audio matching against YouTube Music / YouTube | C |
| 3 | `CAP-03` | Download pipeline & persistent queue | C |
| 4 | `CAP-04` | Audio source providers & quality ladder (yt-dlp, SoundCloud, slskd, Deemix) | C (yt-dlp) / O (others) |
| 5 | `CAP-05` | Tagging, cover art, lyrics, ReplayGain, naming, M3U | C |
| 6 | `CAP-06` | Library catalog, indexing, visibility, reconcile | C |
| 7 | `CAP-07` | Playback streaming, transcoding, cross-device sync | C |
| 8 | `CAP-08` | Playlist monitor (scheduled watch + new-release detection) | R |
| 9 | `CAP-09` | Subsonic protocol bridge | R |
| 10 | `CAP-10` | Accounts, auth (session/device/OIDC/Subsonic), sharing, quotas | C |
| 11 | `CAP-11` | Doctor: health scan, repair, AI/MCP helper | R |
| 12 | `CAP-12` | Discovery, artist pages, charts, similar, buy links | O |
| 13 | `CAP-13` | Podcasts, stats/year recap | O |
| 14 | `CAP-14` | Notifications, backups, diagnostics, maintenance coordinator | R |
| 15 | `CAP-15` | Library upgrade & audio replacement | R |

Detail per capability is in `functional-capabilities.md`.

## Boundaries (runtime vs folder vs manifest)

- **Runtime boundary:** one Python process (`python main.py web`) hosting FastAPI + Uvicorn, plus **in-process background threads/tasks** (monitor, reconcile, traffic flush, update check, yt-dlp update, backups, etc.). Evidence: `downtify/cli.py`, `downtify/web/app.py` lifespan, `main.py:7`.
- **Separate process:** a trash worker (`python -m downtify.library.trash_worker`) that shares the same stores. Evidence: `docs/database.md:171-176`, `downtify/trash_worker.py`.
- **External processes invoked as tools:** `ffmpeg`/`ffprobe` (conversion/loudness), `yt-dlp`, Deno (challenge solving). Evidence: `Dockerfile:66-78`, `pyproject.toml:19`.
- **Persistent folder boundaries:** `/downloads` (music output, mounted volume), `/data` (databases, settings.json, caches, cookies, auth secret, server identity), `/slskd` (optional shared folder). Evidence: `docker-compose.yml:14-21`, `Dockerfile:95-96`.
- **Config boundary:** a mix of environment variables (deployment-level) and a `settings.json` file (application-level, editable in-app). Evidence: `.env.example`, `docs/database.md:90-103`, `downtify/services/settings.py`.

## Key unresolved assumptions

- Whether the rebuild must reproduce the **exact same HTTP/Subsonic response shapes** for binary client compatibility (mobile apps + third-party Subsonic clients). This is treated as a **compatibility constraint** in `rebuild-guide.md`.
- Whether the SQLite **file-per-store** layout is a compatibility requirement or an implementation detail (PostgreSQL mode collapses them into one database). Evidence: `docs/database.md:18-31,33-41`.
