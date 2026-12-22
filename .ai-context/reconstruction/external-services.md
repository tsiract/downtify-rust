# External Services

> One `EXT-*` record per third-party service Downtify depends on or talks to.
> Each record is technology-honest: it names the service, the boundary it sits
> on, what it is asked for and what it gives back, the auth it needs, and how
> failure is handled. **None of these is required to run Downtify** except the
> YouTube path (EXT-01) for the default download flow.
> Evidence: the module paths cited per record.

Legend — **Auth**: `none` = keyless/anonymous; `key` = an operator- or
user-supplied credential; `self-hosted` = a service the operator runs themselves.

---

### EXT-01 — YouTube (via yt-dlp) — audio source
- **Purpose:** fetch the audio for a song.
- **Boundary / protocol:** `yt-dlp` library; extractor-specific HTTP.
- **Auth:** none by default (guest); an uploaded `cookies.txt` signs it in and
  unlocks Premium-only tracks.
- **Gives back:** an audio stream written to disk; metadata used for matching.
- **Guarantees:** works as a guest; cookies improve coverage; cookies are rotated
  by a background loop to stay valid.
- **Failure:** health monitor flags repeated failures; the self-updater may repair
  yt-dlp and (only when quiet) restart the server.
- **Evidence:** `downtify/sources/ytdlp/`, `downtify/sources/providers.py`,
  `app.py:238-291,731-735,764-771`.

### EXT-02 — YouTube Music (via ytmusicapi) — search/match
- **Purpose:** search and match a song/album/artist to a downloadable video.
- **Protocol:** `ytmusicapi` (Internal YouTube Music API).
- **Auth:** guest, or browser sign-in via `__Secure-3PAPISID`-derived
  `SAPISIDHASH` headers built from the cookies file.
- **Failure:** guest mode silently hides Premium-only songs from albums
  (a known behaviour, issue #761).
- **Evidence:** `downtify/sources/ytmusic_auth.py:1-28`,
  `downtify/sources/providers.py:20-41`.

### EXT-03 — SoundCloud — audio source
- **Purpose:** alternative audio source. **Boundary:** yt-dlp extractor.
- **Auth:** none. **Evidence:** `downtify/sources/providers.py:1`.

### EXT-04 — Spotify public embed pages — metadata (keyless)
- **Purpose:** resolve a pasted Spotify link into track/album/playlist/artist/
  episode/show metadata.
- **Boundary:** `open.spotify.com/embed/...` and canonical `open.spotify.com/...`
  HTML, read with `httpx`. **Auth:** none — explicitly **no Web API key, no
  client credentials, no premium**.
- **Gives back:** JSON from the embed payload plus Open-Graph `music:*` meta tags
  for the album/release date the embed omits.
- **Guarantees:** undocumented; query "hashes" are learnt from the player and
  cached; requests are throttled.
- **Failure:** partial metadata; fallback pages tried.
- **Evidence:** `downtify/metadata/spotify.py:1-60`,
  `downtify/metadata/spotify_hashes.py`, `spotify_throttle.py`.

### EXT-05 — Spotify companion (browser extension) — personal mixes
- **Purpose:** read the *signed-in user's* personal Spotify mixes (Daily Mix,
  Discover Weekly, Release Radar, mood/genre/decade/artist mixes, radios).
- **Boundary:** a browser extension running in the user's own signed-in browser;
  Downtify issues read instructions and receives song lists.
- **Auth:** the user's own Spotify session **stays in the browser**.
- **Guarantees:** schedule-driven (slots, seats, kinds), one read at a time,
  spread out; Downtify never holds the Spotify credential.
- **Failure:** generic (signed-out) lists only.
- **Evidence:** `downtify/integrations/spotify_companion.py:1-30`,
  `downtify/integrations/companion_extension/`.

### EXT-06 — Deezer — metadata, charts, artist bios, covers, ISRC
- **Purpose:** artist photo/bio/social/related data; global trending chart;
  resolve pasted Deezer links; Finder search; ISRC for downloads; cover art.
- **Boundary / protocol:**
  - `api.deezer.com/search/artist`, `/search/track`, `/artist/{id}/related`,
    `/chart` — **public, keyless**.
  - Artist bio/social has **no public REST equivalent**; it requires Deezer's
    internal, undocumented web-player GraphQL at `pipe.deezer.com/api`, which
    accepts only an anonymous token's exact persisted "ArtistFull" query text
    (fragile; a change needs a fresh capture, not a rewrite).
  - 30-second previews come from `cdnt-preview.dzcdn.net`.
- **Auth:** anonymous token at `auth.deezer.com/login/anonymous`.
- **Failure:** related-artists still work when bio fails; chart/search are keyless.
- **Evidence:** `downtify/metadata/deezer.py:1-55`.

### EXT-07 — iTunes Search + Apple Music catalog — genre / artist bio
- **Purpose:** genre metadata (`itunes.apple.com/search`, keyless, returns
  `primaryGenreName`); richer artist bio/origin/formation from Apple Music's
  internal `amp-api.music.apple.com`.
- **Auth:** iTunes none. Apple Music uses a **fixed developer bearer token**
  scraped from Apple's public web-player JS bundle (no Apple ID); cached until its
  `exp` nears. The `l=` locale must be one of the storefront's supported tags.
- **Failure:** iTunes retries HTTP 403/429 after `(2.0, 5.0)` s and is
  courtesy-throttled at `_MIN_INTERVAL = 0.35 s`.
- **Evidence:** `downtify/metadata/itunes.py:1-28`,
  `downtify/metadata/apple_music.py:1-25`.

### EXT-08 — MusicBrainz — artist catalogue (CC0)
- **Purpose:** a watched artist's whole catalogue (release groups/editions).
- **Boundary:** public web service, read directly. **Auth:** none.
- **Contract:** ≤1 request/second process-wide, Downtify User-Agent; `503` =
  slow down (retried).
- **Guarantees:** artist identity is resolved only on an unambiguous match (one
  artist scoring 100 on the exact name, or via a Deezer/YouTube Music link).
- **Evidence:** `downtify/metadata/musicbrainz.py:1-27`.

### EXT-09 — Cover Art Archive (via MusicBrainz)
- **Purpose:** a release edition's cover when MusicBrainz knows it.
- **Evidence:** `downtify/metadata/musicbrainz.py:22-26`.

### EXT-10 — AcoustID (Chromaprint) — fingerprint identity
- **Purpose:** confirm a file's identity when tags/ISRC can't; find an old file's
  ISRC.
- **Boundary:** `acoustid.org` API with a Chromaprint fingerprint.
- **Auth:** **opt-in**; the admin's own free application key in
  `<data>/.acoustid_key` (only the last 4 chars ever shown).
- **Contract:** ≤3 requests/second process-wide; result accepted only at
  `MIN_SCORE`+ ; no MusicBrainz IDs ever written to files.
- **Failure:** confident-or-nothing — an ambiguous/absent match changes nothing.
- **Evidence:** `downtify/metadata/acoustid.py:1-30`.

### EXT-11 — lrclib — lyrics (keyless)
- **Purpose:** synced/plain lyrics. **Boundary:** `https://lrclib.net/api`.
- **Auth:** none. **Evidence:** `downtify/tagging/lyrics.py:3,43`.

### EXT-12 — NetEase Cloud Music — lyrics (keyless)
- **Boundary:** `https://music.163.com/api`. **Auth:** none.
- **Evidence:** `downtify/tagging/lyrics.py:4,44`.

### EXT-13 — Kugou Music — lyrics (keyless)
- **Boundary:** `https://lyrics.kugou.com`. **Auth:** none.
- **Evidence:** `downtify/tagging/lyrics.py:5,45`.

### EXT-14 — ListenBrainz — scrobbling
- **Purpose:** send each account's plays to that account's own ListenBrainz
  profile; also discovery watches.
- **Boundary:** `https://api.listenbrainz.org` (or a self-hosted equivalent:
  Maloja, Koito…).
- **Auth:** per-account **user token** saved in Settings; clients named
  `Downtify`.
- **Contract:** batch up to 100; keep up to 5000 pending per account; back off
  `(60, 300, 900, 3600)` s; timeout 20 s; 401 stops the account, 400 drops one
  listen.
- **Evidence:** `downtify/integrations/listenbrainz.py:44-60`.

### EXT-15 — Navidrome — external Subsonic server
- **Purpose:** keep playlists in sync, copy star ratings, read plays/stars into
  Discover, map Navidrome ids.
- **Boundary:** the **Subsonic API** over `httpx`.
- **Auth:** operator-supplied Navidrome login (token/salt scheme).
- **Contract:** playlist song ids added in batches of 80 via form POST (GET would
  hit HTTP 414); wrong credentials = Subsonic code 40.
- **Failure:** keeps the last answer; never breaks Discover.
- **Evidence:** `downtify/integrations/navidrome.py:36-41`,
  `navidrome_listens.py:1-19`.

### EXT-16 — slskd (Soulseek) — peer-to-peer audio source
- **Purpose:** alternative track search/download. **Boundary:** slskd HTTP API.
- **Auth:** self-hosted; operator-supplied.
- **Contract:** default search time 15 s/100 responders; `HARDER_SEARCH` doubles
  both (30 s/200). Files ranked by a quality ladder.
- **Failure:** outage tracking; misses stored; falls back to YouTube.
- **Evidence:** `downtify/sources/slskd.py:1-58`, `slskd_outage.py`,
  `slskd_misses.py`, `quality_ladder.py`.

### EXT-17 — Deemix (self-hosted Deezer downloader) — audio source
- **Purpose:** fetch Deezer audio. **Boundary:** self-hosted Deemix HTTP server.
- **Auth:** operator-supplied; the ARL lives in Deemix, **never stored** by
  Downtify; embedded credentials in the base URL are rejected.
- **Contract:** bitrate ∈ {1,3,9}; timeout clamped 30–3600 s; audio read back via
  mutagen.
- **Evidence:** `downtify/sources/deemix.py:1,19-60`.

### EXT-18 — Aurral — external library consumer
- **Purpose:** hand finished downloads to Aurral's own library.
- **Boundary:** the Aurral Downtify plugin calls Dedicated Downtify endpoints
  (`/api/aurral/*`); files land in `aurral-handover/<job>`.
- **Auth:** `aurral_enabled` + a key (`POST /api/aurral/key`).
- **Guarantees:** isolated — no library bookkeeping; jobs in-memory (404 after a
  restart).
- **Evidence:** `downtify/integrations/aurral.py:1-30`, `web/routes/aurral.py`.

### EXT-19 — GitHub Releases — update check
- **Purpose:** tell the footer a newer Downtify exists.
- **Boundary:** `api.github.com/.../releases/latest`. **Auth:** none.
- **Contract:** hourly; timeout 10 s; never blocks a page load.
- **Evidence:** `downtify/core/update_check.py:20-28`.

### EXT-20 — OIDC identity provider — sign-in
- **Purpose:** authenticate users through an external identity provider.
- **Boundary:** OIDC Authorization Code flow (`joserfc`); state in a
  `downtify_oidc_state` cookie.
- **Auth:** `OIDCConfig.from_env()`; when local login is disabled an OIDC provider
  **must** be configured or startup raises `ValueError`.
- **Evidence:** `downtify/auth/oidc.py`, `web/routes/auth.py:350-443`,
  `app.py:907-917`.

### EXT-21 — Notification channels — Discord / ntfy / Gotify / webhook
- **Purpose:** report long-job progress and one-off events.
- **Boundary:** outbound `httpx`. **Auth:** per-channel secrets in
  `notifications.json` (never in `settings.json`/backups).
- **Contract:** off by default; Discord progress edits one message in place;
  events of the same kind batched for `BATCH_SECONDS`; secrets never logged.
- **Evidence:** `downtify/integrations/notifications.py:1-71`.

### EXT-22 — Discord gateway — bot
- **Purpose:** read-only slash commands. **Boundary:** Discord gateway WebSocket.
- **Auth:** bot token (secret, sent to Discord only).
- **Guarantees:** no privileged intents; read-only; channel/user allow-list.
- **Evidence:** `downtify/integrations/discord_bot.py:1-18`.

### EXT-23 — AI assistant clients (MCP) — Doctor helper
- **Purpose:** let an MCP client (Claude Code, Claude Desktop, any MCP client)
  inspect Doctor findings and suggest repairs.
- **Boundary:** an MCP "Streamable HTTP" server on Downtify itself.
- **Auth:** a per-start key generated when the admin starts the helper.
- **Evidence:** `downtify/doctor/ai.py:1-52`.

### EXT-24 — LAN / mDNS (not an internet service)
- **Purpose:** the Android app's "Found on this network".
- **Boundary:** multicast DNS-SD `_downtify._tcp.local.` with a TXT record.
- **Evidence:** `downtify/core/mdns.py:1-56`.

---

## Service-dependency summary

| Service | Blocks what if down | Fallback |
| --- | --- | --- |
| YouTube/yt-dlp (EXT-01) | New downloads | alternative sources (slskd/Deemix/SoundCloud) if configured; self-repair |
| YouTube Music (EXT-02) | Search/match quality | guest results |
| Spotify embed (EXT-04) | Link resolution | none (core flow) |
| Deezer (EXT-06) | Biographies, some ISRC/covers | keyless parts still work |
| Apple Music (EXT-07) | Artist bios | iTunes genre still works |
| MusicBrainz (EXT-08) | Artist-catalogue watches | Spotify/YouTube watch paths |
| AcoustID (EXT-10) | Fingerprint identity | tags/ISRC path |
| Lyrics providers | Lyrics | downloads still complete |
| ListenBrainz (EXT-14) | Scrobbling | plays queue locally |
| Navidrome (EXT-15) | Sync/ratings/Discover weighting | Downtify's own data |
| slskd/Deemix/Aurral | those sources only | YouTube |
| GitHub (EXT-19) | Update hint only | none needed |
| OIDC (EXT-20) | external sign-in | local login (if enabled) |
| Notifications/Discord | reporting only | job records on the page |

## Not yet investigated

- **Live contract verification** of Deezer `pipe.deezer.com` GraphQL and the
  Apple Music `amp-api` token mechanism (recorded from code, not exercised).
- The **radio** upstream (EXT for `/api/v1/radio`) was not identified.
- Exact Spotify embed JSON field names were not enumerated.
- Subsonic version advertised (`v1.16.1`) is from `docs/api-reference.md`, not
  from a live probe.
