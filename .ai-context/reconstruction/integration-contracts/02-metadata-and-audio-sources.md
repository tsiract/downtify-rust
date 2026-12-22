# Metadata and Audio Sources

> Purpose-first: this file carries the **technology records** (`INT-*`) for how a
> pasted link becomes metadata and how a song's audio is found, fetched, converted
> and tagged. Capability layer: `RES-01` (link resolution), `RES-02` (audio
> acquisition), `RES-03` (conversion/tagging), `RES-09` (alternative sources).
> Technology record: Spotify embed, yt-dlp/YouTube Music, slskd/Deemix/SoundCloud,
> ffmpeg/mutagen, MusicBrainz, and the Aurral hand-over.
> Companion documents: `external-services.md`, `failure-behavior.md`
> (CAP-01..CAP-05), `01-responsibility-model.md`.
> Evidence: `downtify/metadata/`, `downtify/sources/`, `downtify/tagging/`.

## Scope

In scope: link resolution (`INT-01`), audio acquisition (`INT-02`), alternative
sources (`INT-03`), the conversion/tagging pipeline (`INT-04`), the watched-artist
catalogue source (`INT-10`), and the external hand-over (`INT-13`). Out of scope:
lyrics/cover/identity (see `03-lyrics-cover-and-identity.md`) and library
persistence (`data-contracts.md`).

## Body — technology records

### INT-01 — Spotify metadata (link resolution)

**Responsibility carried:** RES-01. **Technology:** public `open.spotify.com`
embed pages read with `httpx`.

**Contract.** No client credentials, no authentication, no premium account. A
`SPOTIFY_URL_RE` matches `track|album|playlist|artist|episode|show/{id}`,
tolerating `intl-<lang>/` prefixes and a missing scheme. The embed payload lacks
the album for a track and often sets `releaseDate: null`; the canonical
`open.spotify.com/<type>/{id}` HTML Open-Graph tags (`music:album`,
`music:album:track`, `music:release_date`) fill those in. A full Chrome-like UA
gets a shell; a bare `Mozilla/5.0` gets the OG-rich document for album pages.

**Guarantees.** The endpoint is undocumented, so query "hashes" are learnt from
the player and persisted, and calls are throttled.

**Failure behavior.** A page that no longer parses degrades to whatever fields
were obtained; see `failure-behavior.md` CAP-01.

Evidence: `downtify/metadata/spotify.py:1-6,28-60`;
`downtify/metadata/spotify_hashes.py` (wired `downtify/web/app.py:971-973`);
`downtify/metadata/spotify_throttle.py`.

### INT-02 — YouTube / yt-dlp (audio acquisition)

**Responsibility carried:** RES-02. **Technology:** `yt-dlp` invoked as a library,
with `ytmusicapi` for search/match.

**Contract.** yt-dlp is loaded from a Settings-managed folder put on `sys.path`
before any import. A `YtdlpFolder` holds in-progress/completed files and recovers
a restart's leftovers. YouTube cookies come from an uploaded `cookies.txt`,
refreshed by a background loop that rotates the signed-in session cookies.
YouTube Music lookups sign in "as a browser" using `__Secure-3PAPISID`-derived
`SAPISIDHASH` headers.

**Guarantees.** Downloads keep working without cookies as a guest, but
Premium-only songs are then invisible.

**Failure behavior.** The health monitor flags repeated failures and the
self-updater may repair yt-dlp (see `INT-17` in
`05-operational-integrations.md`).

Evidence: `downtify/sources/providers.py:1-2,20-22`;
`downtify/sources/ytdlp/boot.py` (imported first in `downtify/web/app.py:23-26`);
`downtify/web/app.py:187-204` (`YtdlpFolder`);
`downtify/sources/ytdlp/cookies.py`;
`downtify/sources/ytdlp/cookie_refresh.py`, `downtify/web/app.py:731-735`;
`downtify/sources/ytmusic_auth.py:1-28`.

### INT-03 — Alternative audio sources (slskd, Deemix, SoundCloud)

**Responsibility carried:** RES-09. Each is **off by default**.

- **slskd** (Soulseek): `httpx` against the slskd HTTP API. Search defaults are
  raised for "search harder" (`HARDER_SEARCH = {searchTimeout: 30_000,
  responseLimit: 200}`); a "quality ladder" sorts candidate files into bands
  (`lossless, high, mid, low, poor, trash, unknown`) crossed with a format order
  and walks them in steps. An outage tracker exists and missed searches are
  stored.
- **Deemix** (Deezer): `httpx` against a self-hosted Deemix server. Settings are
  normalized and **a stored ARL is never accepted**; embedded credentials in the
  base URL are rejected. Bitrate is constrained to `{'1','3','9'}`; download
  timeout clamped to 30–3600 s. Output is read back via `mutagen`.
- **SoundCloud**: reached through yt-dlp's supported extractors.

**Guarantees.** When a preferred source fails, the quality ladder falls to the
next acceptable source/quality band rather than failing outright.

**Failure behavior.** A source needs credentials it lacks → it is skipped for
that request, not surfaced as a crash; the track falls back to YouTube. Evidence:
`failure-behavior.md` CAP-04.

Evidence: `downtify/sources/slskd.py:51-58`, `downtify/sources/quality_ladder.py`,
`downtify/sources/slskd_outage.py`, `downtify/sources/slskd_misses.py`;
`downtify/sources/deemix.py:1,19-27,34-60`; `downtify/sources/providers.py:1`.

### INT-04 — Audio conversion and tagging

**Responsibility carried:** RES-03. **Technology:** `ffmpeg` (a static build
copied into the image, see `deployment-architecture.md`) plus `mutagen`.

**Contract.** The `Downloader` is constructed with the user's format, bitrate,
output template, organize-by-artist/album, cover options, ISRC/ReplayGain
writing, verification and overwrite policy. Lyrics are attached as
`SYLT`/`USLT` (MP3), `LYRICS` (FLAC/Vorbis/Opus) or the `©lyr` atom (M4A); ISRC
as `TSRC`/`ISRC`. A "loudness" analyzer and a ReplayGain writer exist.

**Failure behavior.** An ffmpeg conversion failure fails the job for that track;
no partial file enters the library (the `in-progress/` → `completed/` staging
guarantees this). Evidence: `failure-behavior.md` CAP-05,
`downtify/core/paths.py:20-23`.

Evidence: `downtify/web/app.py:986-1041` (Downloader construction);
`downtify/tagging/lyrics.py:32-36`; `downtify/metadata/isrc.py:25-26`;
`downtify/tagging/loudness.py`; `downtify/tagging/replaygain.py`.

### INT-10 — MusicBrainz (watched-artist catalogue)

**Responsibility carried:** RES-01/RES-02 enrichment for artist watches.
**Technology:** the public MusicBrainz web service, read directly.

**Contract.** At most one request/second (process-wide) with a Downtify
User-Agent; `503` = slow down (retried). Maps a watched artist to a MusicBrainz
artist through its Deezer/YouTube Music links or, by name, only when exactly one
artist scores 100. Lists release groups (typed like Lidarr metadata profiles),
filters to the artist's own groups of the wanted types, ranks editions (official,
explicit, most tracks) and turns the chosen edition's tracks into songs with
their ISRCs and a Cover Art Archive cover when available.

**Guarantees.** Artist identity is resolved only on an unambiguous match (one
artist scoring 100 on the exact name, or via a Deezer/YouTube Music link).

Evidence: `downtify/metadata/musicbrainz.py:1-27` (Cover Art Archive:
`musicbrainz.py:22-26`), `external-services.md` EXT-08/EXT-09.

### INT-13 — Aurral hand-over (external library consumer)

**Responsibility carried:** RES-02/RES-09 to an external consumer. Aurral
(https://github.com/lklynet/aurral) uses Downtify as a download *source* via an
Aurral Downtify plugin. **Off until an admin enables `aurral_enabled`.**

**Contract.** Hand-over downloads are deliberately isolated: written to
`aurral-handover/<job>` beside `settings.json` (never the music folder); **no**
after-download bookkeeping (no track index, listing, playlists, Navidrome,
download log, provenance record); a song already in the library is handed over
read-only; with slskd the file is copied out and slskd's copy left alone.

**Guarantees / failure behavior.** The folder is deleted when taken/cancelled,
after `JOB_TTL_SECONDS`, and on every start. Jobs are in-memory, so after a
restart Aurral gets a 404 and moves on. Evidence: `failure-behavior.md` CAP-14.

Evidence: `downtify/integrations/aurral.py:1-30`, `downtify/web/app.py:813`.

## Compatibility & deviations

- No behavioural deviation recorded for these records; they reproduce the
  previously published `integration-contracts.md` INT-01..INT-04, INT-10, INT-13.
- The rebuild MUST reproduce the **tag frame** and staging behaviour (see
  `target-architecture.md` §6 parity risks); this is a rebuilt-system obligation,
  not a deviation.

## Open questions

- **Q-02-1** — Exact YouTube anti-bot player-client ordering is observed in docs
  but not confirmed against `downtify/sources/ytdlp/`. Status: **documented**.
- **Q-02-2** — Live contract shape of the Spotify embed JSON fields was not
  enumerated. Status: **unknown**.
- **Q-02-3** — `integrations/check.py` code catalogue for source tests was read
  only at header level. Status: **inferred**.

## Evidence index

| Record | Evidence |
| --- | --- |
| INT-01 | `downtify/metadata/spotify.py:1-6,28-60`, `spotify_hashes.py`, `spotify_throttle.py` |
| INT-02 | `downtify/sources/providers.py:1-2,20-22`, `sources/ytdlp/`, `sources/ytmusic_auth.py:1-28`, `web/app.py:187-204,731-735` |
| INT-03 | `downtify/sources/slskd.py:51-58`, `quality_ladder.py`, `deemix.py:1,19-60`, `providers.py:1` |
| INT-04 | `downtify/web/app.py:986-1041`, `tagging/lyrics.py:32-36`, `metadata/isrc.py:25-26` |
| INT-10 | `downtify/metadata/musicbrainz.py:1-27` |
| INT-13 | `downtify/integrations/aurral.py:1-30`, `downtify/web/app.py:813` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
