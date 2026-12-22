# Business Workflows

End-to-end flows as an independent team must reproduce them. Stages, alternate paths,
and observable outcomes. Evidence is cited per stage.

## WF-01 — Paste a link, get a tagged file (headline flow)

Actor: authenticated browser user.

1. User submits a URL (or search text) via the download UI/API. Evidence: `downtify/web/routes/downloads.py`, `search.py`.
2. System classifies the URL and resolves metadata (`CAP-01`). Evidence: `downtify/sources/providers.py`, `downtify/metadata/*`.
3. For an album/playlist, the track list is expanded (pagination per `RULE-01`). Evidence: `docs/how-it-works.md:20`.
4. For each track: match audio (`CAP-02`), then enqueue a download job (`CAP-03`). Evidence: `downtify/services/downloads.py`.
5. Worker downloads (yt-dlp) → converts (ffmpeg) → tags (mutagen) → writes a file (`CAP-05`). Evidence: `docs/how-it-works.md:51-77`.
6. Catalog is updated and clients are told over WebSocket (`library_changed`). Evidence: `downtify/services/library_events.py`, `downtify/services/state.py`.
7. Observable outcome: a correctly named, tagged file in `/downloads`, visible in the Library, streamable, and picked up by media servers via M3U.

Alternate/error: no match → job fails with a message (`RULE-08`); disk low → downloads pause (disk guard).

## WF-02 — First run and onboarding

1. Container starts (`entrypoint.sh`), serving built frontend + API. Evidence: `Dockerfile:85-102`.
2. On no users, the system offers default `admin`/`downtify` (`RULE-30`), or auth may be disabled. Evidence: `README.md:85`.
3. User changes password in Settings → General; optionally enables OIDC. Evidence: `docs/features/users.md`, `downtify/auth/oidc.py`.
4. Observable outcome: a usable server reachable at `:8000`.

## WF-03 — Pair a mobile app / issue a Subsonic app password

1. User opens Settings → Apps, generates a **pairing code** or a **Subsonic app password**. Evidence: `downtify/web/routes/auth.py:650` (pairing), `:596-611` (subsonic).
2. App claims the pairing code (`POST /api/auth/pair`) **or** uses the app password against `/rest/...`.
3. Server issues a device token (`dtfy_<device_id>_<token>`) used as `Authorization: Bearer`. Evidence: `downtify/auth/core.py:124-128`.
4. Observable outcome: the client can list and stream the library; a `device_paired` event is pushed to the browser. Evidence: `downtify/services/state.py`.

## WF-04 — Watch a playlist/artist and auto-download new songs

1. User adds a watch (Spotify/Deezer/YT Music playlist or artist) with an interval. Evidence: `downtify/web/routes/monitor.py:480`.
2. The monitor loop checks on schedule (`RULE-24`), fetches new items, and re-fetches per-track metadata (`RULE-02`).
3. New items are matched and enqueued; failures recorded with retry/backoff (`RULE-25`).
4. For artists, the release catalogue is updated with completeness states (`CAP-08`); "wanted" songs can be downloaded in bulk. Evidence: `downtify/web/routes/wanted.py`.
5. Observable outcome: the watched playlist stays in sync; the watch shows what each check added and how much space it took.

## WF-05 — Stream to a Subsonic client

1. Client authenticates with `apiKey` or `u`+`t`+`s` (`RULE-28`) against `/rest/<method>`.
2. Client browses (`getArtists`, `getAlbum`, …) and requests `stream`.
3. Server returns library bytes, or transcodes when `format`/`maxBitRate` are given (`CAP-07`). Online results (prefixed `yt-`) are fetched/streamed from the cache. Evidence: `downtify/web/routes/subsonic.py`.
4. Observable outcome: playback in Symfonium/Feishin/etc. without downloading first.

## WF-06 — Repair the library with the Doctor

1. Admin opens Doctor and starts a scan; the maintenance coordinator may queue it behind other heavy jobs (`CAP-14`).
2. Doctor computes sections (duplicates, formats, broken, incomplete albums, covers/lyrics/tags). Evidence: `downtify/doctor/core.py`.
3. Admin applies a repair; files are changed in place with a history record (`CAP-15`). Duplicate "keep apart" choices persist (`RULE-33`).
4. Observable outcome: a healthier library; a report of what changed.

## WF-07 — Continue playback on another device

1. User is playing on device A; device B is signed in. Presence is tracked over the WebSocket. Evidence: `downtify/player/presence.py`.
2. User transfers playback (`POST /api/playback/transfer`) or joins a sync group; the leader pushes `sync_state` (`RULE-23`).
3. Observable outcome: playback resumes/continues on the target device, optionally in sync across devices.

## WF-08 — Back up and restore

1. Admin enables a backup schedule or creates a backup on demand. Evidence: `downtify/web/routes/backups.py`.
2. A backup artifact is produced and listed; it can be downloaded or restored (by name or upload).
3. Observable outcome: data can be recovered after restore.

## WF-09 — Import an existing library (external folders + M3U + CSV)

1. Admin adds external music folders (scanned in place, `RULE-19`) and/or imports existing M3U playlists. Evidence: `docs/features/external-library.md`, `docs/features/external-playlists.md`.
2. Optionally imports a CSV export (Soundiiz/TuneMyMusic/Exportify) to create playlists. Evidence: `downtify/library/csv_import.py`.
3. Observable outcome: pre-existing music appears in the library alongside downloads.

## Workflow ↔ capability matrix

| WF | CAPs used |
| --- | --- |
| WF-01 | 01,02,03,04,05,06,07 |
| WF-02 | 10 |
| WF-03 | 10,09 |
| WF-04 | 08,01,02,03 |
| WF-05 | 09,07,06 |
| WF-06 | 11,15,14 |
| WF-07 | 07,03 |
| WF-08 | 14 |
| WF-09 | 06,01,05 |
