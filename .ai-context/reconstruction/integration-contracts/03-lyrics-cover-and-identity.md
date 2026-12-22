# Lyrics, Cover and Identity

> Purpose-first: this file carries the **technology records** (`INT-*`) for the
> enrichment passes applied to a downloaded file — lyrics, cover art and recording
> identity. Capability layer: `RES-04` (lyrics), `RES-05` (cover art), `RES-06`
> (identity: ISRC / fingerprint). Technology record: lrclib/NetEase/Kugou,
> Spotify/iTunes/YouTube Music/Deezer, Deezer + AcoustID.
> Companion documents: `external-services.md`, `failure-behavior.md` (CAP-05),
> `01-responsibility-model.md`.
> Evidence: `downtify/tagging/`, `downtify/metadata/`.

## Scope

In scope: the lyrics-provider chain (`INT-05`), the cover-art source set
(`INT-06`), and recording identity via ISRC and AcoustID fingerprints (`INT-07`).
Out of scope: the tag-writing mechanics (see INT-04 in
`02-metadata-and-audio-sources.md`) and the caching of these lookups (see
`06-persistence-and-cache-responsibility.md`).

## Body — technology records

### INT-05 — Lyrics providers

**Responsibility carried:** RES-04. **Technology:** three keyless HTTP APIs,
walked in the user's configured order, stopping at the first provider with a hit
(or the first with *synced* lyrics when `synced_only`):
`lrclib.net/api`, `music.163.com/api` (NetEase), `lyrics.kugou.com` (Kugou).

**Contract.** A shared `_USER_AGENT` names Downtify; per-request timeout 10 s.
Legacy ids `genius`, `musixmatch`, `azlyrics` are accepted as no-ops so old
settings round-trip.

**Failure behavior.** A provider failure moves to the next provider in order; a
total miss leaves no lyrics without failing the download. Evidence:
`failure-behavior.md` CAP-05.

Evidence: `downtify/tagging/lyrics.py:1-16,43-53`;
`external-services.md` EXT-11/EXT-12/EXT-13.

### INT-06 — Cover art sources

**Responsibility carried:** RES-05. **Technology:** the known sources (Spotify,
iTunes, YouTube Music, Deezer) are asked concurrently (`ThreadPoolExecutor`),
each returns a cover at the configured size, the sizes are measured, and the
best one the preference asks for is kept.

**Contract.** iTunes/YouTube Music resize to the requested size but never
enlarge beyond the master. Cover caching and thumbnails exist (see
`06-persistence-and-cache-responsibility.md`).

**Failure behavior.** A source failure moves to the next source; a total miss
leaves the track untagged with art, not failed. Evidence: `failure-behavior.md`
CAP-05, `external-services.md` EXT-09.

Evidence: `downtify/tagging/cover_sources.py:1-18`;
`downtify/tagging/cover_cache.py`; `downtify/tagging/cover_thumbs.py`.

### INT-07 — Identity: ISRC and AcoustID

**Responsibility carried:** RES-06.

**ISRC.** Taken from the song's catalogue, from Deezer's track, or from a Deezer
search that agrees on exactly one code for results matching artist+title within
a length tolerance.

**AcoustID.** Opt-in, off by default; uses a Chromaprint fingerprint against
`acoustid.org` with an admin's own key stored in `<data>/.acoustid_key` (never
`settings.json`; only the last four characters are shown). Confident-or-nothing
(`MIN_SCORE`); an ISRC is written only if the agreeing recordings name exactly
one; **no MusicBrainz IDs are ever written** to files (they are Navidrome's
persistent IDs). Politely rate-limited to 3 req/s.

**Guarantees.** The fingerprint step changes nothing on an ambiguous or absent
match. The key never leaves `<data>/`.

Evidence: `downtify/metadata/isrc.py:15-26`; `downtify/metadata/acoustid.py:1-30`;
`external-services.md` EXT-06/EXT-10.

## Compatibility & deviations

- No behavioural deviation recorded; these reproduce the previously published
  `integration-contracts.md` INT-05..INT-07.
- The "no MusicBrainz IDs written" rule is a **rebuilt-system obligation** — the
  rebuild MUST NOT introduce MusicBrainz ID tagging. See `target-architecture.md`
  §6.

## Open questions

- **Q-03-1** — Live contract shape of the Deezer `pipe.deezer.com` GraphQL and
  the lrclib/NetEase/Kugou responses was recorded from code, not verified against
  the live services. Status: **documented**.
- **Q-03-2** — `tagging/cover_variants.py` provider details were not fully read.
  Status: **unknown**.

## Evidence index

| Record | Evidence |
| --- | --- |
| INT-05 | `downtify/tagging/lyrics.py:1-16,43-53` |
| INT-06 | `downtify/tagging/cover_sources.py:1-18`, `cover_cache.py`, `cover_thumbs.py` |
| INT-07 | `downtify/metadata/isrc.py:15-26`, `downtify/metadata/acoustid.py:1-30` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
