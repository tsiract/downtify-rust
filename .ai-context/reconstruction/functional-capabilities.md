# Functional Capabilities

Behaviour-first slices. Each entry states what the responsibility must do (capability
layer) and, separately, the technology that carries it today (technology record).
`RULE-*` items are the observable rules folded in from `business-rules`.

---

## CAP-01 — Link & query resolution

**Capability layer.** Given a pasted URL or free-text query, determine what it points to
(track / album / playlist / artist / show / episode / search) and produce normalized
metadata: title, all credited artists, album, album artist, release year, track number,
duration, cover image URL, explicit flag. Supported inputs: Spotify, Deezer, YouTube
Music, YouTube, SoundCloud, CSV exports, plain search. Evidence: `README.md:182-194`, `docs/how-it-works.md:14-49`.

- `RULE-01` — Playlist listings from an embed are capped (~50–100); the full list is fetched with pagination from the anonymous web endpoint. Evidence: `docs/how-it-works.md:20`.
- `RULE-02` — Playlist embed entries lack per-track release year and reuse the playlist cover; the monitor re-fetches each new track individually before download. Evidence: `docs/how-it-works.md:22-24`.
- `RULE-03` — CSV import accepts Soundiiz / TuneMyMusic / Exportify exports via case-insensitive column matching; bounded (~5000 rows). Evidence: `downtify/library/csv_import.py`.

**Technology record.** Spotify metadata via scraping the public `open.spotify.com/embed`
pages + anonymous `api.spotify.com` pagination (`downtify/metadata/spotify.py`,
`downtify/metadata/spotify_hashes.py`); Deezer via public `api.deezer.com` and internal
`pipe.deezer.com` GraphQL for bio/related (`downtify/metadata/deezer.py`); URL
classification and provider resolution in `downtify/sources/providers.py`.

**Boundary / unknowns.** Live shape of the Spotify anonymous endpoint is `unknown` (not verified against the live service).

---

## CAP-02 — Audio matching

**Capability layer.** Choose the audio item whose recording best matches the source
track, and *reject* matches rather than download the wrong song.

- `RULE-04` — A result is accepted only if its title resembles the source title and shares ≥1 artist; version variants (karaoke, cover, instrumental, sped-up/slowed, live, acoustic, remix, other-language) are rejected unless the source is that version. Evidence: `docs/how-it-works.md:30`.
- `RULE-05` — Among acceptable results, the one with duration closest to the source wins, with a bonus for a matching album name. Evidence: `docs/how-it-works.md:30`.
- `RULE-06` — Search is retried with word order swapped (`<title> <artist>` vs `<artist> <title>`), then by scanning the album tracklist. Evidence: `docs/how-it-works.md:30`.
- `RULE-07` — Fallback to standard YouTube when YouTube Music has no acceptable match **or** its best match is >10s off; a YouTube result never exceeds 30s off; it replaces a YT-Music match only when strictly closer. Evidence: `docs/how-it-works.md:34-39`.
- `RULE-08` — No acceptable match → track fails with a "Could not find a YouTube match" error rather than downloading the wrong song. Evidence: `docs/how-it-works.md:41`.

**Technology record.** `ytmusicapi` search with title/artist normalization and
version-suffix handling (`downtify/sources/providers.py`); matching helpers and caches in
`downtify/metadata/*`. Duration tolerance is a setting.

---

## CAP-03 — Download pipeline & queue

**Capability layer.** Accept resolved tracks, download them with bounded concurrency,
survive restart, allow pause/resume, and stream live progress to clients.

- `RULE-09` — Queue is persistent (database-backed) and restored at startup; unfinished jobs are re-queued with staggered ramp-up. Evidence: `downtify/downloads/queue.py`, `downtify/services/downloads.py`, `docs/database.md:25`.
- `RULE-10` — Concurrency is bounded by a setting; maintenance downloads get separate configurable slots. Evidence: `downtify/maintenance/slots.py`, `downtify/web/app.py` (download semaphore).
- `RULE-11` — Pause is three distinct mechanisms: queue pause (user), focus lock (maintenance), memory guard. Evidence: `downtify/downloads/queue.py`, `downtify/maintenance/{focus,memory_guard,gate}.py`.
- `RULE-12` — Progress is pushed over a WebSocket, not polled. Evidence: `docs/how-it-works.md:81`.

**Technology record.** Worker model uses a thread pool with a semaphore
(`downtify/downloads/downloader.py`); persistence in the `pending_downloads` /
`download_queue_state` tables; progress broadcast via `downtify/services/state.py` connections.

---

## CAP-04 — Source providers & quality ladder

**Capability layer.** Try audio sources in descending quality order and stop at the best
available band; keep the source audio untouched only when the user asks.

- `RULE-13` — Quality bands: `lossless > high > mid > low > poor > trash`; step order `normal > last_resort > backup`; format conversion factors apply (e.g. Opus ≈ 1.6× MP3). Evidence: `downtify/sources/quality_ladder.py`.
- `RULE-14` — Default audio source is YouTube Music, YouTube as fallback; SoundCloud, Soulseek (slskd), Deemix are opt-in. Evidence: `README.md:207-211`, `docs/how-it-works.md:32-49`.

**Technology record.** yt-dlp configured with multiple player clients and anti-bot options
(`downtify/sources/ytdlp/*`, `downtify/downloads/downloader.py`); slskd search/download
(`downtify/sources/slskd*.py`); Deemix remote (`downtify/sources/deemix.py`).

---

## CAP-05 — Tagging, cover art, lyrics, naming, M3U

**Capability layer.** Write into each file: title, every credited artist, album artist
(source's album artist else first artist), compilation flag, album, year, track number,
cover (JPEG), plain + synced lyrics, explicit mark, and optional ReplayGain; then name and
place the file per settings, and emit an M3U per playlist.

- `RULE-15` — Format tags depend on the output container (ID3 / Vorbis / MP4). Evidence: `docs/how-it-works.md:64-77`.
- `RULE-16` — Filenames come from a template (default `{artists} - {title}`), with invalid characters stripped. Evidence: `docs/how-it-works.md:85-86`.
- `RULE-17` — "Organize by artist" files under the album artist (compilations: first artist); otherwise root or a per-playlist/album folder. Evidence: `docs/how-it-works.md:87-88`, `docs/features/file-organization.md`.
- `RULE-18` — Lyrics come from keyless providers (LRCLIB, NetEase, Kugou); a timing offset is user-adjustable. Evidence: `README.md:161`, `docs/features/lyrics.md`.

**Technology record.** `mutagen` for tags, `ffmpeg` for conversion, ReplayGain (EBU R128
2.0) in `downtify/tagging/replaygain.py`, cover sources in `downtify/tagging/cover_sources.py`,
M3U writer in `downtify/playlists/m3u.py`.

---

## CAP-06 — Library catalog

**Capability layer.** Map downloaded files to a searchable catalog (tracks, albums,
artists, playlists), support external (already-on-disk) folders, admin visibility rules,
and reconcile on-disk state with the database after moves.

- `RULE-19` — External folders are scanned in place (not copied), bounded in count, and de-duplicated against the library. Evidence: `downtify/library/external*.py`.
- `RULE-20` — Admin-hidden tracks/albums/artists are invisible to non-admins and survive file moves/rewrites. Evidence: `downtify/library/visibility.py`, `downtify/services/access.py`.
- `RULE-21` — Reconcile rescans disk, refreshes playlist paths, syncs to Navidrome, regenerates M3U. Evidence: `downtify/library/reconcile.py`, `downtify/library/catalog_worker.py`.

**Technology record.** Track index + metadata cache keyed by a content key
(`downtify/library/track_index.py`, `metadata_cache.py`); listing cache
(`downtify/library/listing_store.py`) with ETag serving (`downtify/web/etag.py`).

---

## CAP-07 — Playback streaming & cross-device sync

**Capability layer.** Stream library audio with range/seeking; stream *online* (not-yet-downloaded)
audio by caching it; transcode on the fly for size-limited clients; keep multiple signed-in
devices playing in sync (one leader, others follow) with transfer between devices.

- `RULE-22` — Streaming online audio downloads it into a bounded LRU cache folder with seeking; a direct (non-proxied) URL is also offered. Evidence: `downtify/web/routes/stream.py`, `downtify/player/stream.py`.
- `RULE-23` — Sync groups are coordinated over the WebSocket (`/api/ws`); the leader pushes `sync_state`. Evidence: `downtify/services/playback_sync.py`, `downtify/player/sync.py`.

**Technology record.** Transcoding in `downtify/player/transcode.py`; presence in
`downtify/player/presence.py`; ranges via Starlette `FileResponse`.

---

## CAP-08 — Playlist monitor

**Capability layer.** On a schedule, check watched Spotify/Deezer/YouTube Music playlists
and artists for new items and download only the new ones; track per-artist discography
completeness (`complete/partly/missing/upcoming/skipped`); surface "wanted" (missing) songs.

- `RULE-24` — Watch scheduling supports interval and daily-or-longer anchored at a local time (`DOWNTIFY_MONITOR_SYNC_TIME`), with `TZ`. Evidence: `.env.example:11-19`.
- `RULE-25` — Failed watch downloads are recorded with attempt counts and retried with backoff. Evidence: `downtify/monitor/retry_backoff.py`, `downtify/monitor/watch_history.py`.
- `RULE-26` — A Deezer-link playlist can be downloaded but cannot be watched (no discography resolver). Evidence: `docs/how-it-works.md:48`.

**Technology record.** Monitor loop in `downtify/monitor/core.py`; artist catalogue in
`downtify/monitor/artist_catalogue.py`; store in the `monitor` DB group.

---

## CAP-09 — Subsonic bridge

**Capability layer.** Expose the library, likes, playlists and play history over the
Subsonic/OpenSubsonic protocol so third-party clients work unchanged; also expose online
(YouTube Music) results in search and stream them.

- `RULE-27` — Advertises API version `1.16.1` with `openSubsonic:true` and extensions `apiKeyAuthentication v1`, `formPost v1`, `songLyrics v1`. Evidence: `downtify/subsonic/protocol.py:20`.
- `RULE-28` — Auth: `apiKey`, `u`+`p` (plain or `enc:` hex), or `u`+`t`+`s` (`md5(password+salt)`). Evidence: `downtify/subsonic/credentials.py`.
- `RULE-29` — Starring an online song queues it for download. Evidence: `downtify/web/routes/subsonic.py` (scrobble/star handlers).

**Technology record.** Protocol rendering (XML default / JSON / JSONP) in
`downtify/subsonic/protocol.py`; views in `downtify/subsonic/views.py`; index in
`downtify/subsonic/index.py`.

---

## CAP-10 — Accounts, auth, sharing, quotas

**Capability layer.** Multiple users on one server; sign-in by password or OIDC; pair
mobile apps; issue Subsonic app passwords; per-user storage quotas; share or collaborate
on playlists; an activity log.

- `RULE-30` — Programmatic first-run default credentials `admin`/`downtify`, changeable in Settings; auth can be disabled entirely (`DOWNTIFY_DISABLE_AUTH=true`). Evidence: `README.md:85`.
- `RULE-31` — Playlist visibility is `private` / `shared` (view) / collaborative (edit). Evidence: `downtify/playlists/shares.py`, `docs/features/collaborative-playlists.md`.
- `RULE-32` — Quotas are enforced by counting served bytes per user (traffic counters). Evidence: `downtify/auth/traffic.py`, `downtify/auth/storage_quota.py`.

**Technology record.** Stores in the `auth` DB group; crypto in `downtify/auth/core.py`
(sha256 token hashes, HMAC-signed URLs, josercf for OIDC).

---

## CAP-11 — Doctor

**Capability layer.** Scan library health and offer surgical repairs: duplicate files,
format issues, broken/incomplete files, incomplete albums, cover/lyric/tag upgrades,
Navidrome link repair, slskd leftovers; plus an **AI helper** that can inspect the library
over MCP and propose fixes.

- `RULE-33` — Duplicate pairs the admin chose to keep apart are remembered and skipped. Evidence: `downtify/doctor/duplicate_merge.py` (`kept_apart`).
- `RULE-34` — The AI helper is exposed as an MCP endpoint with its own key. Evidence: `downtify/web/routes/doctor_ai.py` (`mcp_router`), `downtify/doctor/ai.py`.

**Technology record.** Sections in `downtify/doctor/*`; audio hashes in the `doctor` DB group.

---

## CAP-12 — Discovery & artist pages

**Capability layer.** Browse Deezer charts, discover artists/albums not yet owned, similar
songs, artist top songs/albums/bios/photos, "where to buy" links. Evidence: `README.md:159`, `downtify/discovery/*`, `downtify/web/routes/{discover,artists}.py`.

## CAP-13 — Podcasts & stats

**Capability layer.** Subscribe to podcasts by RSS/Spotify link/name, download episodes,
resume playback; per-user listening stats and a shareable "year in music". Evidence: `README.md:162`, `downtify/player/{podcasts,year_recap,play_history}.py`.

## CAP-14 — Notifications, backups, diagnostics, maintenance

**Capability layer.** Notify on Discord/ntfy/Gotify/webhook; scheduled backups with
restore; a diagnostics export; a coordinator that serialises heavy jobs (scan/upgrade/
convert) behind one queue with focus mode. Evidence: `downtify/integrations/notifications.py`, `downtify/web/routes/{backups,diagnostics,maintenance}.py`, `downtify/maintenance/coordinator.py`.

## CAP-15 — Library upgrade & audio replacement

**Capability layer.** Upgrade existing files in place (bigger covers, missing lyrics, tags),
replace audio when a song matched the wrong version, and replace low-bitrate files; keep a
per-file history of where each file came from. Evidence: `downtify/upgrade/*`, `downtify/web/routes/{library_tools,low_bitrate,youtube_upgrade}.py`.
