# Subsonic / OpenSubsonic API (`/rest/<method>`)

**Purpose.** This document specifies Downtify's implementation of the **Subsonic
API** and the **OpenSubsonic** extensions to it, so a third-party player from the
Subsonic family (Symfonium, Feishin, DSub, Substreamer, Tempo, Amperfy, play:Sub, …)
can browse and play the library, star (= like) songs, rate albums/artists, keep
playlists, scrobble plays, and — while *Search YouTube Music too* is on — find and
stream songs that are not downloaded yet. It is detailed enough to re-implement the
wire format, the three sign-in modes, the id scheme, and the method set.

Half 1 describes the interface in domain terms; Half 2 names the concrete
technology once, with evidence.

Evidence base: `downtify/web/routes/subsonic.py`, `downtify/subsonic/protocol.py`,
`downtify/subsonic/views.py`, `downtify/subsonic/index.py`,
`downtify/subsonic/store.py`, `downtify/subsonic/credentials.py`,
`docs/features/subsonic.md`, `docs/mobile-client-contract.md`.

## Scope

- **In scope:** the `/rest/<method>` transport, the three authentication modes,
  the response envelope and formats (XML/JSON/JSONP), the error model, the id
  scheme, the complete method set, and the per-account storage (stars, ratings, play
  queue).
- **Out of scope:** the web app's own `/api/...` and the first-party `/api/v1`
  mobile surface (see `13-mobile-api.md`).
- **Compatibility target:** **Subsonic API v1.16.1** plus OpenSubsonic. The declared
  version is `1.16.1`; it is a *reported* target, not a certified conformance claim
  (see `known-deviations.md`, DEV-11).

---

## Half 1 — Capability layer

A Subsonic app connected to Downtify can:

1. **Browse** the library as folders (indexes, music folder, directories) and as
   ID3 objects (artists, albums, songs, genres).
2. **Play and download** songs, with server-side transcoding when the app asks for
   a lower bitrate or another format.
3. **Fetch covers** for songs, albums, artists and playlists, and **lyrics**
   (plain and synced) for a song.
4. **Star/unstar** songs (a star on a song is a like, shared with the web app),
   **rate** songs/albums/artists (kept per account), and keep a **play queue** to
   resume on another device.
5. **Search** the library by free text (and, optionally, YouTube Music for songs
   not yet downloaded).
6. **Scrobble** plays into the account's Stats/Discover, and report **now playing**.
7. **Manage Library playlists** it owns or is an editor of (create, update, delete).

What an account sees is what it sees in the web app: anything an admin hid is left
out, and with *Each user has their own library* on, only its own songs. An admin's
app password manages **no more** than a user's — accounts and settings stay in the
web app.

---

## Half 2 — Technology record

**Framework.** Part of the same **FastAPI** application; the Subsonic router is
included last but one in the ordered tuple (`downtify/web/routers.py:103`). Evidence:
`downtify/web/routes/subsonic.py:41-109`.

### Transport

- One catch-all route: `@router.api_route('/rest/{name}', methods=['GET', 'POST'])`.
  A name ending in `.view` is accepted and the suffix is stripped
  (`getArtists.view` → `getArtists`). Evidence:
  `downtify/web/routes/subsonic.py:334-341`.
- **Parameters** come from the query string; for a **form POST**
  (`application/x-www-form-urlencoded`) they also come from the body, which MUST be
  ≤ 1 000 000 bytes (else a generic Subsonic error). A parameter name MAY repeat
  (`id=1&id=2`), read with `all(name)`. Evidence:
  `downtify/web/routes/subsonic.py:140-237`.
- **Format:** XML by default; JSON with `f=json`; JSONP with `f=jsonp&callback=`.
  The `callback` name MUST match `^[A-Za-z_$][A-Za-z0-9_$.]{0,63}$` or it falls
  back to `callback`. Evidence: `downtify/subsonic/protocol.py:131-149`.
- **Cache-Control:** every Subsonic answer is `no-store`. Streamed/cover media
  carries its own cache header (below). Evidence:
  `downtify/web/routes/subsonic.py:240-251`.

### Response envelope and serialization

The response is a single `subsonic-response` object:
`{status: 'ok'|'failed', version, type, serverVersion, openSubsonic: true}`, plus
the payload keys when ok, or `{error: {code, message}}` when failed.
`version = API_VERSION = '1.16.1'`, `type = SERVER_TYPE = 'downtify'`,
`serverVersion = <Downtify version>`, `openSubsonic = true`. Evidence:
`downtify/subsonic/protocol.py:19-22,58-75`.

The payload is built as the JSON shape and rendered to XML by **one rule**: a scalar
becomes an attribute, a dict becomes a child element, a list repeats that element,
and a `value` key becomes the element's text; `None` values are skipped. The XML
declares `xmlns="http://subsonic.org/restapi"`. Evidence:
`downtify/subsonic/protocol.py:78-128`.

### Error model (critical deviation)

**Errors are Subsonic errors, not HTTP errors.** A failed call still answers
**HTTP 200** with a document whose `status` is `"failed"` and an `error` object
`{code, message}`. This is why `/rest/` is declared `PUBLIC` in the auth middleware
(the route checks the Subsonic credentials itself). Error codes: `GENERIC=0`,
`MISSING_PARAMETER=10`, `CLIENT_TOO_OLD=20`, `WRONG_CREDENTIALS=40`,
`TOKEN_NOT_SUPPORTED=41`, `AUTH_NOT_SUPPORTED=42`, `CONFLICTING_AUTH=43`,
`INVALID_API_KEY=44`, `NOT_AUTHORIZED=50`, `NOT_FOUND=70`. Evidence:
`downtify/web/routes/subsonic.py:23-27,360-388`;
`downtify/subsonic/protocol.py:24-34`; `downtify/auth/core.py:1020`.

A handler that raises a FastAPI `HTTPException` is translated: `404`→`NOT_FOUND`,
`403`/`401`→`NOT_AUTHORIZED`, anything else→`GENERIC`. An unknown method raises
`GENERIC` "Not supported: …". When the Subsonic API is switched off, every call
except the public one raises `NOT_AUTHORIZED`. Evidence:
`downtify/web/routes/subsonic.py:343-359,376-385`.

### Authentication (three modes)

Sign-in reads `_sign_in`. Modes:

1. **OpenSubsonic `apiKey` alone** → `check_api_key`; failure →
   `INVALID_API_KEY` (44).
2. **`u` + `p`** — the app password, plain or `enc:<hex>` (`decode_password`) →
   `check_password`.
3. **`u` + `t` + `s`** — `t = md5(password + s)` → `check_token`.

Rules:

- Sending `apiKey` together with a username/secret → `CONFLICTING_AUTH` (43).
- Missing both `apiKey` and `u` → `missing('u')` = `MISSING_PARAMETER` (10).
- Missing the secret → `missing('p')` (10).
- A wrong secret → `WRONG_CREDENTIALS` (40) with a message telling the app to use a
  Subsonic app password from Settings > Apps, not the account password. A Downtify
  account password **does not work** here (it is a scrypt hash that cannot answer the
  md5 challenge).
- Failed sign-ins are **rate-limited per client IP**: `RateLimiter(limit=20,
  window=300.0)` — after 20 failures in 300 s the caller is refused with
  `WRONG_CREDENTIALS` until the window rolls. A success resets the counter.
- When the store has `auth_disabled`, an anonymous call MAY resolve to the open
  principal.

Evidence: `downtify/web/routes/subsonic.py:119-120,274-331`;
`downtify/subsonic/credentials.py:59-67,213-298`.

### Public method and limits

- `getOpenSubsonicExtensions` is the **only** method answered without signing in
  (`_PUBLIC_METHODS`). It reports the OpenSubsonic extensions
  `apiKeyAuthentication`, `formPost`, `songLyrics` (each version `[1]`). Evidence:
  `downtify/web/routes/subsonic.py:116,343-347,404-412`.
- `MAX_LIST = 500` — every list size/count parameter is clamped to `[0, 500]`.
  Evidence: `downtify/web/routes/subsonic.py:111-112,182-183`.
- `ONLINE_RESULTS = 10` — YouTube Music songs added to a search's first song page.
  Evidence: `downtify/web/routes/subsonic.py:117-118`.
- One music folder: `{'id': 1, 'name': 'Music'}` (`MUSIC_FOLDER`). Evidence:
  `downtify/web/routes/subsonic.py:113-114`.

### Id scheme

Built from the library sync rows (`downtify/subsonic/index.py:1-20`):

| Kind | Id form |
| --- | --- |
| song | `t…` (the same track id the Downtify apps use) |
| album | `al-` + the row's `album_id` (album artist + album title); songs without an album go to one `[Unknown album]` per album artist |
| artist | `ar-` + a hash of the name (case-insensitive), or the row's `artist_id` for an album artist; only album artists are listed |
| online song | `yt-` + the YouTube video id |
| playlist | `pl-` + a hash of its name |

`artist_id_for`, `playlist_id_for`, `sort_name`, `index_letter`, `year_of` and the
`IGNORED_ARTICLES = ('The', 'El', 'La', 'Las', 'Le', 'Les', 'Los', 'Die')` set drive
sorting/indexing. Evidence: `downtify/subsonic/index.py:35-94,53-63`.

### Per-account storage

Stars/ratings of **albums and artists** and the **play queue** are stored per
account in `downtify_library.db` (`subsonic_annotations`, `subsonic_play_queues`) or
PostgreSQL (migration `0014_subsonic`). A **song's star is its like** (shared with
the web app), so only a song's *rating* lives here. `KINDS = {'song','album',
'artist'}`, `MAX_QUEUE = 1000`, `MAX_ID_LENGTH = 64`. Ratings are clamped to 0–5
(`0` removes). Evidence: `downtify/subsonic/store.py:14-34,79-157,161-228`.

### Object serialization (fields apps consume)

- **Song (`Child`)** — `downtify/subsonic/views.py:126-182`: `id, parent, isDir,
  title, album, artist, track, year, genre, coverArt, size, contentType, suffix,
  duration, bitRate (kbps), path, isVideo, playCount, created, albumId, artistId,
  type, mediaType, samplingRate, channelCount, genres, artists, displayArtist,
  albumArtists, displayAlbumArtist, explicitStatus, sortName, musicBrainzId`, plus
  `played` / `starred` / `userRating` when present.
- **Album (`AlbumID3`)** — `views.py:197-232`: `id, name, artist, artistId,
  songCount, duration, created, year, genre, playCount, genres, artists,
  displayArtist, isCompilation, explicitStatus, sortName, mediaType, musicBrainzId`,
  optional `coverArt`/`played`/`starred`/`userRating`, and `song` when requested.
- **Album as folder (`Child`)** — `views.py:234-258`.
- **Artist (`ArtistID3`)** — `views.py:262-282`: `id, name, albumCount, sortName,
  mediaType, musicBrainzId, roles`, optional `coverArt`/`starred`/`userRating`, and
  `album` when requested.
- **Online song (`Child`)** — `views.py:297-334`: `yt-`-prefixed, `suffix: 'm4a'`,
  `contentType: 'audio/mp4'`, `comment: 'YouTube Music'`.
- Only the OpenSubsonic fields Downtify has data for are filled; the rest are left
  out, which tells an app they are unsupported. Evidence: `views.py:1-7`.

### Media responses

- `stream` and `getCoverArt` for songs delegate to the file-route cover, so the
  cover header is `Cache-Control: private, max-age=604800` (thumb) or `public,
  max-age=86400` (full). Online covers use `private, max-age=86400`. Streamed audio
  uses `private, max-age=604800`. Evidence:
  `downtify/web/routes/subsonic.py:1254,1318-1373`.
- Transcoding: `format=raw` or no limit → original; `m4a` maps to `aac`; an unknown
  format → original; a file that already fits the target → original. Evidence:
  `downtify/web/routes/subsonic.py:1217-1243`.

### Method set (complete)

Registered via the `@method(...)` decorator into `_HANDLERS`. Evidence:
`downtify/web/routes/subsonic.py:128-134,394-1795`.

| Sub-id | Method(s) | Category | Behaviour notes |
| --- | --- | --- | --- |
| API-31-01 | `ping` | System | `{}` (liveness). |
| API-31-02 | `getLicense` | System | `{license:{valid:true}}`. |
| API-31-03 | `getOpenSubsonicExtensions` | System | **public**; the 3 extensions. |
| API-31-04 | `tokenInfo` | System | `{tokenInfo:{username}}`. |
| API-31-05 | `getScanStatus` | System | `scanning:false`, `count`, `folderCount:1`. |
| API-31-06 | `startScan` | System | refreshes the index, then scan status. |
| API-31-07 | `getMusicFolders` | Browsing | the one folder `{id:1,name:'Music'}`. |
| API-31-08 | `getIndexes` | Browsing | artists by letter; honours `ifModifiedSince`; `ignoredArticles`, `lastModified`. |
| API-31-09 | `getArtists` | Browsing | artists by letter (ID3). |
| API-31-10 | `getMusicDirectory` | Browsing | folder `Child` list for an artist/album id. |
| API-31-11 | `getArtist` | Browsing | `ArtistID3` with albums. |
| API-31-12 | `getAlbum` | Browsing | `AlbumID3` with songs. |
| API-31-13 | `getSong` | Browsing | a `Child` (library or `yt-`). |
| API-31-14 | `getGenres` | Browsing | `{value, songCount, albumCount}` per genre. |
| API-31-15 | `getArtistInfo`, `getArtistInfo2` | Browsing | empty bio; similar artists by shared genre; `count` ≤ 500. |
| API-31-16 | `getAlbumInfo`, `getAlbumInfo2` | Browsing | empty notes. |
| API-31-17 | `getSimilarSongs`, `getSimilarSongs2` | Browsing | songs by same artist/genre; `count` ≤ 500. |
| API-31-18 | `getTopSongs` | Browsing | an artist's songs by play count. |
| API-31-19 | `getVideos` | Browsing | `{videos:{}}` (none). |
| API-31-20 | `getAlbumList` | Lists | by `type` (`random`, `newest`, `alphabeticalByName`, `alphabeticalByArtist`, `frequent`, `recent`, `starred`, `highest`, `byYear`, `byGenre`); `size` ≤ 500, `offset`. |
| API-31-21 | `getAlbumList2` | Lists | same, ID3 shape. |
| API-31-22 | `getRandomSongs` | Lists | `genre`, `fromYear`, `toYear`, `size` ≤ 500. |
| API-31-23 | `getSongsByGenre` | Lists | `genre`, `count`, `offset`. |
| API-31-24 | `getNowPlaying` | Lists | active players; `minutesAgo`, `playerId`, `playerName`. |
| API-31-25 | `getStarred` | Lists | starred artists/albums/songs (folder shapes). |
| API-31-26 | `getStarred2` | Lists | starred artists/albums/songs (ID3 shapes). |
| API-31-27 | `search2` | Searching | `query`, `*Count` ≤ 500, `*Offset`; non-ID3 shapes; adds online songs on page 1. |
| API-31-28 | `search3` | Searching | as `search2`, ID3 shapes. |
| API-31-29 | `search` | Searching | legacy `any/title/artist/album`; `offset`, `totalHits`, `match`. |
| API-31-30 | `getPlaylists` | Playlists | `username` (own unless admin). |
| API-31-31 | `getPlaylist` | Playlists | by `id`, with entries. |
| API-31-32 | `createPlaylist` | Playlists | new by `name`, or replace songs of `playlistId`. |
| API-31-33 | `updatePlaylist` | Playlists | `playlistId`; add `songIdToAdd`, remove `songIndexToRemove`, rename by `name`. |
| API-31-34 | `deletePlaylist` | Playlists | by `id`; owner only. |
| API-31-35 | `stream` | Media | `id`, `format`, `maxBitRate`; transcodes or serves original. |
| API-31-36 | `download` | Media | `id`; the file as-is, as an attachment. |
| API-31-37 | `getCoverArt` | Media | `id` (song/album/artist/playlist/`yt-`), `size`. |
| API-31-38 | `getLyrics` | Media | by `artist`/`title`; plain text into `value`. |
| API-31-39 | `getLyricsBySongId` | Media | `id`; structured synced + plain lyrics. |
| API-31-40 | `getAvatar` | Media | always `NOT_FOUND`. |
| API-31-41 | `star` | Annotation | by `id`/`albumId`/`artistId`; a song star is a like. |
| API-31-42 | `unstar` | Annotation | opposite of `star`. |
| API-31-43 | `setRating` | Annotation | `id`, `rating` 0–5. |
| API-31-44 | `scrobble` | Annotation | `id` (may repeat), `time`, `submission`; false = now playing. |
| API-31-45 | `getUser` | Users | own account, or any if admin. |
| API-31-46 | `getUsers` | Users | admin only. |
| API-31-47 | `createUser`, `updateUser`, `deleteUser`, `changePassword`, `jukeboxControl` | Users | unsupported: `NOT_AUTHORIZED` (50). |
| API-31-48 | `getPlayQueue` | Play queue | the saved queue, if any. |
| API-31-49 | `savePlayQueue` | Play queue | `id` (repeating), `current`, `position`. |
| API-31-50 | `getBookmarks` | Play queue | `{bookmarks:{}}`. |
| API-31-51 | `getPodcasts`, `getNewestPodcasts`, `getInternetRadioStations`, `getChatMessages` | Unsupported | empty result objects. |
| API-31-52 | `getShares`, `createShare`, `updateShare`, `deleteShare` | Shares | a share **is** a public playlist (rebuild bridge, `RG-SUB-03`): `id` is the playlist's Subsonic id, `url` the app's playlist page. |

Evidence: the handler decorators and bodies at
`downtify/web/routes/subsonic.py:394-1795`.

### Search behaviour (library + online)

- `search2`/`search3` page artists/albums/songs with per-kind `*Count` (≤ 500) and
  `*Offset`. An empty query (or `""`, which some apps send to list everything)
  matches all. On the **first page of songs** (offset 0, count > 0) and only for a
  non-empty query, up to `ONLINE_RESULTS = 10` YouTube Music songs the library lacks
  (matched by artist + title) are appended — while *Search YouTube Music too* is on
  and the server is not in library-only mode. Evidence:
  `downtify/web/routes/subsonic.py:865-963`; `downtify/subsonic/index.py:286-321`.
- Starring a `yt-` song **downloads** it into the account's library and likes it,
  honouring the storage quota. Evidence:
  `downtify/web/routes/subsonic.py:1463-1517`.

### Credentials storage

Each app password is created with `POST /api/auth/subsonic` and is a **paired device**
of its account (platform `Subsonic`), listed/revoked with other apps and stopped by
"sign out everywhere". Stored in `subsonic_passwords` (`downtify_auth.db`): a
SHA-256 of the password (for `p` and `apiKey`) plus, for the md5 challenge, the
password sealed with a key in `<data>/.subsonic_secret` (HMAC-SHA256 keystream +
tag). `PASSWORD_LENGTH = 24`, alphabet with no look-alike letters (~143 bits).
Evidence: `downtify/subsonic/credentials.py:9-20,36-56,104-297`.

---

## Compatibility & deviations

- **DEV-02 — HTTP 200 with a failed status.** Subsonic errors MUST be returned as
  HTTP 200 with `status="failed"`, not as HTTP error codes. This is why `/rest/` is
  `PUBLIC` and the route authenticates itself. A rebuilt system MUST reproduce this
  or real Subsonic apps will mis-handle errors. Evidence:
  `downtify/web/routes/subsonic.py:23-27`; `downtify/auth/core.py:1020`.
- **DEV-11 — declared, not certified.** The server reports `version="1.16.1"` and
  `openSubsonic="true"`; this is a target, not a certification. Evidence:
  `downtify/subsonic/protocol.py:19-22`; `docs/features/subsonic.md:69`.
- **No account management.** `createUser`/`updateUser`/`deleteUser`/
  `changePassword`/`jukeboxControl` answer `NOT_AUTHORIZED` (50); the web app owns
  accounts. Evidence: `downtify/web/routes/subsonic.py:1703-1714`.
- **A song's star is a like.** Stars/ratings of songs and of albums/artists are
  handled differently (star ↔ like; ratings stay per account). Evidence:
  `downtify/subsonic/store.py:1-12`.
- **Account password reuse is impossible by design** (scrypt vs. md5 challenge).
  Evidence: `downtify/subsonic/credentials.py:1-14`.

## Client-driven extension gaps

The method set above is what the **original** server implemented. A first-party
Subsonic/OpenSubsonic client can use more of the surface; the rebuild SHOULD close
these gaps (tracked as `RG-SUB-01`…`RG-SUB-11` in
`../rebuild-guide/02-build-order.md`, `RG-STEP-09`):

- **Playlist `public` flag** — `updatePlaylist` (`API-31-33`) documents only add /
  remove / rename; a client's Public toggle is therefore a no-op and `getPlaylists`
  (`API-31-30`) does not surface other users' public playlists. The **native web
  surface likewise hides a public playlist from other ordinary users** (`DEV-16`),
  so `public` must be one authoritative, cross-surface state. A leave by one user
  MUST NOT rewrite `public` into an enumerated `shared` list — it is a per-user
  opt-out, not an owner visibility change (`DEV-18`, `RG-SUB-11`).
- **Shares** — **closed (`RG-SUB-03`).** `getShares` / `createShare` /
  `updateShare` / `deleteShare` now bridge onto the app's own sharing store: a
  Subsonic **share** *is* a Downtify **public playlist** (`DEV-16`), its `id` the
  playlist's Subsonic id and its `url` the app's playlist page
  (`/library/playlist?name=…`). `createShare` makes the named playlist public,
  `deleteShare` makes it private, `updateShare` acknowledges (a Downtify share
  carries no description/expiry of its own). The original stubbed `getShares`
  empty (`API-31-51`).
- **OpenSubsonic extensions** — **closed bar `transcodeOffset` (`RG-SUB-04`).**
  `apiKeyAuthentication`, `formPost`, `songLyrics`, `playQueueByIndex`
  (`getPlayQueueByIndex` / `savePlayQueueByIndex`) and `playbackReport`
  (`reportPlayback`, acknowledged) are advertised and implemented;
  `transcodeOffset` stays acknowledged-only.
- **`getUser` roles** — **closed (`RG-SUB-05`).** `getUser` emits `adminRole` and
  `shareRole`; a client gates its Scan/Share UI on them. `shareRole` stays
  `false`, so the client's Share UI is deliberately hidden while Downtify sharing
  is playlist-only.
- **`getLyricsBySongId` reachability** — **closed (`RG-SUB-06`).** A client may
  key structured lyrics off the server type / version rather than the extension
  list; the classic `getLyrics` fallback is populated, so lyrics still arrive.
- **`changePassword`, podcasts, internet radio, videos** — left out or stubbed
  above; bridge from the web-app surfaces (`API-12`, music video) if a client
  exposes them.
- **Playlist name collisions** — `createPlaylist` (`API-31-32`) is "new by `name`";
  because playlist names are **globally unique** (`DEV-15`), a second user's
  same-named create cannot succeed, and the failure is an HTTP-200 failed document
  (`DEV-02`) that app clients read as **success**.
- **Playlist `owner` omitted** — `getPlaylists`/`getPlaylist` MUST emit `owner`; a
  client that sees no `owner` treats the playlist as its own and offers **delete**
  to a sharee (`DEV-17`). `deletePlaylist`/`updatePlaylist` MUST stay owner-only;
  a **non-owner's** `deletePlaylist` is downgraded to a self-scoped **leave**
  (removes it for that caller only) and recorded as an attributable activity entry
  so the owner sees which user left (`DEV-17` refinement; `SEC-AUTH-10d`, `SEC-12f`).

Evidence (client, cloned for reference at `~/Projects/substreamer`):
`src/services/subsonicService.ts`, `modules/subsonic-api/src/index.ts`,
`src/services/serverCapabilityService.ts`.

## Observed client workaround (playlists surfaced as albums)

**Maintainer report, 2026-12-24 — unverified against source.** A playlist exposed
as an **album** is picked up by a Subsonic client's **Recently Added** shelf
(`getAlbumList2?type=newest|recent`). The maintainer uses this to make Downtify
playlists show up in **Substreamer** today, precisely because the playlist surface
itself is scoped/private (`RG-SUB-01`/`RG-SUB-02` above).

This is a **semantics mismatch**, not intended contract: it means playlists are
masquerading as albums. The rebuild MUST decide it deliberately rather than lean
on the accident —

- either playlists stay only in `getPlaylists` (and the album list stays albums), or
- playlists are *also* projected as `AlbumID3` entries, in which case the mapping
  (which playlists, what `created` / `songCount` / `coverArt`, how they interact
  with real albums in `newest` / `recent`) must be specified.

Until decided, treat the "playlist shows in Recently Added" behaviour as
**emergent, not contractual**. The original Python bridge is not available to
confirm the mechanism (the package is source-free); verify against a live server
before promoting it. See `Q-5`.

## Open questions

- `Q-1` — `getArtistInfo`/`getAlbumInfo` return empty biographies/notes and a
  `musicBrainzId: ''`; whether a rebuild must source real data is a product
  decision, not derivable here. Evidence:
  `downtify/web/routes/subsonic.py:562-597`.
- `Q-2` — The exact `Child`/`AlbumID3`/`ArtistID3` fields actually consumed by a
  given app vary; the field list above is what `views.py` emits.
- `Q-3` — `getLicense`, `getScanStatus`, `getVideos`, `getBookmarks`,
  `getPodcasts`, `getNewestPodcasts`, `getInternetRadioStations`,
  `getChatMessages` are stubs; their exact empty-object key names are as listed at
  `downtify/web/routes/subsonic.py:399-401,420-428,671-673,1765-1795`. (`getShares`
  is no longer among them — it is bridged to public playlists, `API-31-52`.)
- `Q-5` — Should playlists be projected as albums? A maintainer reports that
  turning a playlist into an album makes it appear in a client's **Recently
  Added** (`getAlbumList2 type=newest`), used as a workaround while the playlist
  surface is private (`RG-SUB-01`/`02`). Whether the bridge SHOULD model playlists
  as `AlbumID3` entries (and if so how) is a product decision, not derivable here.
  See "Observed client workaround" above.
- `Q-4` — Online-song identifiers (`yt-`) are non-standard; `docs/mobile-client-contract.md`
  documents the first-party app flow, not this extension. Cross-check `Q-*` there.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/subsonic.py` | 23-27, 111-134, 140-251, 274-388, 394-1795 |
| `downtify/subsonic/protocol.py` | 19-34, 39-75, 78-149 |
| `downtify/subsonic/views.py` | 1-55, 58-72, 78-334 |
| `downtify/subsonic/index.py` | 1-94, 97-321 |
| `downtify/subsonic/store.py` | 14-34, 79-240 |
| `downtify/subsonic/credentials.py` | 9-20, 36-67, 104-298 |
| `docs/features/subsonic.md` | 30-74 |
| `docs/mobile-client-contract.md` | (app flow) |
| `downtify/auth/core.py` | 1020, 1118 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
