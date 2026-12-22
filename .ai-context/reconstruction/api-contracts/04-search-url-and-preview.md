# Search, URL resolution and preview

**Purpose.** This document specifies how a caller searches for music, turns a
pasted streaming URL into tracks, gets a 30-second preview clip, finds where to
buy a release, and asks for similar tracks. This is the discovery surface: the
Search and Finder pages, the "paste a link" flows, and the previews used when a
result has no clip of its own. The rebuild team needs this contract to reproduce
the provider-backed search results, the URL-to-tracks resolver, and the exact
response shapes the frontend renders — and to keep them consistent with the
library-only mode that changes several of these answers to local ones.

Half 1 describes the interface in domain terms (the capability layer); Half 2
names the concrete technology once, with evidence.

Evidence base: `downtify/web/routes/search.py`, `downtify/discovery/buy_links.py`,
`downtify/library/library_only.py`, `downtify/auth/core.py`.

## Scope

- **In scope:** the group `API-04` operations — `/api/songs/search`,
  `/api/albums/search`, the `/api/finder/*` family, `/api/song/url` and
  `/api/url` (aliases), `/api/url/resolve`, `/api/preview`, `/api/buy`, and
  `/api/similar/tracks`.
- **Out of scope:** download and queue operations that consume these results
  (`API-05`/`API-06`); music videos and their search (`API-05`); the discovery /
  chart and artist-profile families (separate groups); library browsing.
- **Compatibility target:** HTTP/JSON over one origin; this router declares no
  prefix and carries the shared library-only dependency. Where a response schema
  is not derivable it is marked `unknown, see <file>`.

---

## Half 1 — Capability layer

The discovery surface lets a caller:

1. **Search songs** — a free-text query, answered either by external providers or
   (in library-only mode) by local library rows.
2. **Search albums** — likewise, but only when the caller's `search_albums`
   preference (or the server default) allows it.
3. **Search with the Finder** — a provider-specific search returning songs, albums
   and artists together, and drill-downs (an artist's photo, bio, social links,
   related artists and top songs; an artist's songs and full discography; album
   track counts; an album's detail with its tracks).
4. **Resolve a pasted link** — a Spotify, YouTube Music, Deezer, SoundCloud or
   Apple-style track/album/playlist (or an artist channel/handle/link) turned into
   tracks or release summaries.
5. **Get a preview clip** — a 30-second sample for a song that has none of its own.
6. **Find where to buy** — the iTunes Store item (with price), Bandcamp and Qobuz
   searches, and the artist's website, to support the artist.
7. **Find similar tracks** — a provider radio mix seeded by a track or an artist.

Domain notes:

- Several of these answers change under **library-only mode**: some have local
  implementations and keep working; the purely external ones are refused with
  `409`.
- The **URL resolver** is the same logic behind two routes (`/api/song/url` and
  `/api/url`, aliases), plus a structured variant (`/api/url/resolve`) that always
  returns an object with a name and cover.

---

## Half 2 — Technology record

**Framework.** FastAPI handlers on the app built by `build_app()`; the router
declares no prefix and adds `dependencies=[Depends(deps.library_only_guard)]`, so
every route here is subject to the library-only refusal described in the
conventions document. Evidence: `downtify/web/routes/search.py:79`.

**Providers.** Results come from external metadata/source clients behind a
provider facade (`downtify.sources.providers`) and metadata modules
(`downtify.metadata.deezer`, `downtify.metadata.spotify`); iTunes lookups go
through `downtify.metadata.itunes`. Evidence:
`downtify/web/routes/search.py:67-76,88,127,147,551-556`.

**Song and album row shapes.** The exact field set of a song row is produced by the
providers/library layer and is not enumerated here:
`unknown, see downtify/sources/providers.py`. `/api/songs/search` augments each
external row with `download_by_metadata: true`; library-only rows come from
`library_only.search(...)`. Evidence:
`downtify/web/routes/search.py:87-90`.

**Library-only classification.** In the library-only policy, `/api/songs/search`,
`/api/albums/search`, `/api/finder/search` and `/api/similar/tracks` are **local
routes** (answered locally); `/api/finder/`, `/api/preview`, `/api/url`,
`/api/song/url` are **remote prefixes**, refused `409` when the mode is on.
Evidence: `downtify/library/library_only.py:19-31,87-95,106-115`.

### Scope anchors

- `GET /api/(songs|albums|artists)/search` → `CLIENT`. Evidence:
  `downtify/auth/core.py:1126`.
- `GET /api/finder/` → `CLIENT`. Evidence: `core.py:1128`.
- `GET /api/similar/` → `CLIENT`. Evidence: `core.py:1129`.
- `GET /api/(song/url|url|url/resolve|preview|stream|buy)` → `CLIENT`. Evidence:
  `core.py:1132-1136`.

### Operation index

| Sub-id | Method + path | Needs | Async? |
| --- | --- | --- | --- |
| API-04-01 | `GET /api/songs/search` | client | no |
| API-04-02 | `GET /api/albums/search` | client | no |
| API-04-03 | `GET /api/finder/search` | client | no |
| API-04-04 | `GET /api/finder/artist` | client | no |
| API-04-05 | `GET /api/finder/artist/songs` | client | no |
| API-04-06 | `GET /api/finder/artist/albums` | client | no |
| API-04-07 | `GET /api/finder/albums/track_counts` | client | no |
| API-04-08 | `GET /api/finder/album` | client | no |
| API-04-09 | `GET /api/song/url` | client | no |
| API-04-10 | `GET /api/url` | client | no |
| API-04-11 | `GET /api/url/resolve` | client | no |
| API-04-12 | `GET /api/preview` | client | no |
| API-04-13 | `GET /api/buy` | client | no |
| API-04-14 | `GET /api/similar/tracks` | client | no |

### Per-operation detail

#### API-04-01 — `GET /api/songs/search`
- **Needs:** `client`.
- **Query:** `query` (string, default `''`).
- **Behaviour:** in library-only mode, answers from the caller's library. Otherwise
  searches the providers (limit 20) and marks each row `download_by_metadata:
  true`. When the providers return nothing, the query itself, and slskd is an
  effective audio provider, a single fallback stub song ("Artist - Title" split)
  is offered so it can still be downloaded from Soulseek.
- **Response:** a list of song rows.
- **Status:** `200`; `409` in library-only mode only for remote paths (this route
  is a local route, so it stays `200`).
- Evidence: `downtify/web/routes/search.py:82-108`;
  `downtify/library/library_only.py:19,88`.

#### API-04-02 — `GET /api/albums/search`
- **Needs:** `client`.
- **Query:** `query` (string, default `''`), `limit` (int, 1–50, default 25).
- **Behaviour:** returns `[]` when the caller's `search_albums` preference (server
  default `true`) is off. Otherwise searches the providers, or the local catalog in
  library-only mode.
- **Response:** a list of album summaries.
- **Status:** `200`.
- Evidence: `downtify/web/routes/search.py:111-127`.

#### API-04-03 — `GET /api/finder/search`
- **Needs:** `client`.
- **Query:** `query` (string, default `''`), `limit` (int, 1–50, default 25).
- **Behaviour:** the Finder page's provider search; in library-only mode it returns
  local `tracks`/`albums`/`artists` reshaped into the same keys.
- **Response:** `{songs, albums, artists}`. Songs are shaped like the chart's
  tracks plus Deezer ids; albums/artists are summaries with Deezer ids, fans and
  counts.
- **Status:** `200`; `502` when the provider fails.
- Evidence: `downtify/web/routes/search.py:133-149`.

#### API-04-04 — `GET /api/finder/artist`
- **Needs:** `client`.
- **Query:** `artist_id` (string, **required**, digits only), `lang` (string, ≤16,
  default `en`).
- **Behaviour:** a Deezer artist's detail; the HTML bio is converted to plain text
  (paragraphs split by a blank line) before returning.
- **Response:** the Deezer artist object with `bio` (plain text) in place of
  `bio_html`: fields include photo, fans, album count, `bio`, `social`,
  `related`, `top_songs` (exact field set
  `unknown, see downtify/metadata/deezer.py`).
- **Status:** `200`; `502` when Deezer fails; `422` on a non-numeric `artist_id`.
- Evidence: `downtify/web/routes/search.py:152-164`.

#### API-04-05 — `GET /api/finder/artist/songs`
- **Needs:** `client`.
- **Query:** `artist_id` (required, digits only), `name` (string, **required**,
  min length 1).
- **Behaviour:** the artist's songs as a Finder-search shape; albums and artists
  are always empty.
- **Response:** `{songs, albums: [], artists: []}`.
- **Status:** `200`; `502` when Deezer fails; `422` on bad params.
- Evidence: `downtify/web/routes/search.py:167-180`.

#### API-04-06 — `GET /api/finder/artist/albums`
- **Needs:** `client`.
- **Query:** `artist_id` (required, digits only).
- **Behaviour:** the artist's whole discography, most recent first; a release's
  `track_count` is `null` until known.
- **Response:** a list of release summaries.
- **Status:** `200`; `502`; `422`.
- Evidence: `downtify/web/routes/search.py:183-190`.

#### API-04-07 — `GET /api/finder/albums/track_counts`
- **Needs:** `client`.
- **Query:** `ids` (string, comma-separated album ids; up to 50 are answered).
- **Behaviour:** resolves each album's track count, throttled under the provider's
  request quota; only albums the provider answered appear.
- **Response:** a map `{album_id: track_count}`.
- **Status:** `200`.
- Evidence: `downtify/web/routes/search.py:193-197`.

#### API-04-08 — `GET /api/finder/album`
- **Needs:** `client`.
- **Query:** `album_id` (required, digits only).
- **Behaviour:** an album's detail with downloadable song rows.
- **Response:** label, genres, UPC, length, fans, contributors and `tracks` (exact
  field set `unknown, see downtify/metadata/deezer.py`).
- **Status:** `200`; `502`; `422`.
- Evidence: `downtify/web/routes/search.py:200-207`.

#### API-04-09 — `GET /api/song/url`
- **Needs:** `client`.
- **Query:** `url` (string, **required**).
- **Behaviour:** resolves a Spotify, YouTube Music, Deezer or SoundCloud URL (or a
  YouTube Music/Deezer artist URL) to its tracks/releases; see the shared resolver
  below.
- **Response:** the resolver's raw result (a list of tracks or release
  summaries) — a track returns one song object; an album/playlist returns its
  tracks; a Deezer artist URL returns release summaries.
- **Status:** `200`; `400 Invalid URL` or an unsupported entity type; `404` for a
  resource the provider cannot find; `502` when the provider call fails.
- Evidence: `downtify/web/routes/search.py:210-212,220-294`.

#### API-04-10 — `GET /api/url`
- **Needs:** `client`.
- **Query:** `url` (string, **required**).
- **Behaviour:** an alias of API-04-09 (same resolver).
- **Response / status:** identical to API-04-09.
- Evidence: `downtify/web/routes/search.py:215-217,220-294`.

#### API-04-11 — `GET /api/url/resolve`
- **Needs:** `client`.
- **Query:** `url` (string, **required**).
- **Behaviour:** the same inputs as API-04-09 but always an object, adding the
  collection's name and cover. A Deezer track's own `preview_url` survives into its
  song row.
- **Response:** `{kind, name, subtitle, cover_url, year, tracks, albums}`; `kind`
  ∈ `track|album|playlist|artist`. For an artist, `albums` holds release summaries
  and `tracks` is empty; for a track, `tracks` holds the one song and `subtitle`
  is its artists label; for an album, `subtitle` is its artists label and
  `cover_url`/`year` are filled.
- **Status:** `200`; `400 Invalid URL` or unsupported entity type; `404` when the
  provider cannot find the resource; `502` when the provider call fails.
- Evidence: `downtify/web/routes/search.py:304-467`.

#### API-04-12 — `GET /api/preview`
- **Needs:** `client`.
- **Query:** `artist` (string, **required**), `title` (string, **required**),
  `duration` (float, optional).
- **Behaviour:** finds a 30-second preview clip from Deezer for a song that has no
  clip of its own. The lookup runs off the event loop.
- **Response:** `{preview_url}` — an empty string when Deezer has no matching song.
- **Status:** `200`; `503` when Deezer could not be asked (the rebuild MUST NOT
  treat this as a fatal error).
- Evidence: `downtify/web/routes/search.py:470-487`.

#### API-04-13 — `GET /api/buy`
- **Needs:** `client`.
- **Query:** `artist` (string, ≤200, default `''`), `title` (string, ≤300, default
  `''`), `album` (string, ≤300, default `''`), `country` (string, ≤8, default
  `''` → `US`).
- **Behaviour:** builds "where to buy" links to support the artist. The kind is a
  song when `title` is set, else an album when `album` is set, else the artist.
  The iTunes Store item (with price) is looked up; when nothing clearly matches, a
  search is used. Bandcamp and Qobuz links are searches; the artist's saved
  profile website is added when present (never fetched here).
- **Response:** `{kind, query, links}`, each link `{store, label, url, match,
  price, currency}` (`match: true` opens the item itself; `price` only on a
  standalone iTunes item).
- **Status:** `200`; `400 artist is required`.
- Evidence: `downtify/web/routes/search.py:490-527`;
  `downtify/discovery/buy_links.py:70-140`.

#### API-04-14 — `GET /api/similar/tracks`
- **Needs:** `client`.
- **Query:** `artist` (string, ≤200, default `''`), `track` (string, ≤200, default
  `''`), `limit` (int, 1–50, default 20).
- **Behaviour:** finds tracks similar to a seed (either `artist` or `track` alone
  is enough) using the provider's own radio mix; in library-only mode answers from
  the local library.
- **Response:** `{artist, track, source, tracks}` — downloadable song rows plus
  `match`.
- **Status:** `200`; `502` when the provider cannot be used.
- Evidence: `downtify/web/routes/search.py:530-558`.

**Shared URL resolver (API-04-09/10/11).** The resolver matches a URL against
Spotify, YouTube, Deezer, then SoundCloud parsers in order; the first match
wins. It accepts track/album/playlist URLs, plus an artist channel/handle
(YouTube Music) or artist link (Deezer) which resolves to release summaries.
An unsupported entity kind → `400`; a provider `ValueError` → `404`; any other
provider failure → `502`; no parser matched → `400 Invalid URL`. Evidence:
`downtify/web/routes/search.py:220-294,432-467`.

---

## Compatibility & deviations

- **URL resolver order.** The rebuild MUST try the parsers in the order
  Spotify → YouTube → Deezer → SoundCloud and stop at the first match; `/api/url`
  and `/api/song/url` MUST remain aliases of one resolver. Evidence:
  `downtify/web/routes/search.py:220-294,432-467`.
- **`/api/url/resolve` always returns an object.** Unlike the aliases (which may
  return a bare list), `resolve` MUST always return the
  `{kind, name, subtitle, cover_url, year, tracks, albums}` object, with an artist
  filling `albums` rather than `tracks`. Evidence:
  `downtify/web/routes/search.py:422-467`.
- **`search_albums` preference gate.** `/api/albums/search` MUST return `[]` when
  the caller's preference (falling back to the server default) is off. Evidence:
  `downtify/web/routes/search.py:117-122`.
- **Preview is best-effort.** `/api/preview` MUST answer `200` with an empty
  `preview_url` when no clip is found, and reserve `503` for a provider failure.
  Evidence: `downtify/web/routes/search.py:481-487`.
- **Library-only carve-outs.** Under library-only mode, `/api/songs/search`,
  `/api/albums/search`, `/api/finder/search` and `/api/similar/tracks` MUST keep
  working from the local library, while `/api/finder/artist*`, `/api/finder/album`,
  `/api/preview`, `/api/url` and `/api/song/url` MUST be refused `409`. Evidence:
  `downtify/library/library_only.py:19-31,87-115`.
- **`artist_id`/`album_id` validation.** Finder drill-downs MUST reject a
  non-numeric id with `422` (a route-level pattern), distinct from the `502`
  provider failure. Evidence: `downtify/web/routes/search.py:154,169,185,202`.

## Open questions

- `Q-1` — The exact field set of a song row and an album summary returned by the
  providers is not enumerated: `unknown, see downtify/sources/providers.py` and
  `downtify/metadata/deezer.py`.
- `Q-2` — The `{songs, albums, artists}` sub-shapes of `/api/finder/search`
  (which Deezer ids and counts each carries) are summarised, not fully listed:
  `unknown, see downtify/metadata/deezer.py` (`finder_search`).
- `Q-3` — The `source` value and `match` field semantics in `/api/similar/tracks`
  are not restated: `unknown, see downtify/sources/providers.py`
  (`youtube_similar_tracks`).
- `Q-4` — The exact entity-kind tuples returned by each URL parser
  (`parse_spotify_url` etc.) are not enumerated: `unknown, see`
  `downtify/metadata/spotify.py`, `downtify/metadata/deezer.py`,
  `downtify/sources/providers.py`.

## Evidence index

| Path | Lines |
| --- | --- |
| `downtify/web/routes/search.py` | 79, 82-127, 130-217, 220-294, 297-467, 470-527, 530-558 |
| `downtify/discovery/buy_links.py` | 31-53, 70-140 |
| `downtify/library/library_only.py` | 16, 19-31, 60-79, 87-115 |
| `downtify/auth/core.py` | 1126, 1128-1129, 1132-1136 |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
