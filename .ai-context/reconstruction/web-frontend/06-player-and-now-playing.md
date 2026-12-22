# Web Frontend — 06 · Player and Now Playing

## Purpose

This document describes everything a user can *hear and see* while music is playing in
Downtify's web app: how a chosen song becomes sound (resolution and streaming), the
always-present docked mini-player, the full-screen Now playing panel, the queue and
up-next list, seeking and the waveform, synced lyrics, the equalizer, liking, volume and
loudness normalisation, the music-video background, and the multi-device behaviours
(playback sync, hand-off, and the separate karaoke window). The rebuild team needs it
because playback is the reason the product exists; the module names below are the ones a
rebuild must re-create to satisfy the same user-visible contract, and the streaming,
sync and karaoke behaviours are not derivable from the backend API documents alone.

## Scope

**Covers**
- The playback contract: what happens between tapping a song and hearing it, including
  streaming of not-downloaded songs.
- The docked mini-player (desktop and mobile) and its responsive control plan.
- The full Now playing panel: layout, panel tabs, transport, extras — and its `?np=1`
  deep link and `?panel=` side-panel query.
- The queue / up-next presentation and reordering.
- Seeking: the flat `SeekBar`, the waveform `WaveSeekBar`, and the shared slider model.
- Synced lyrics (LRC), scroll-follow, timing adjustment, and karaoke rendering.
- The equalizer (10 bands + preamp/headroom) and volume normalisation.
- The like button, volume control, per-device volume, Media Session, sleep timer,
  playback speed, repeat and shuffle.
- The music-video background and cover palette.
- Multi-device playback sync (leader/follower/output, presence, hand-over) and the
  cross-window karaoke stage.
- Desktop-vs-mobile presentation differences for all of the above.

**Does not cover**
- The shell frame, navigation model and shell breakpoints (see `01-application-shell.md`,
  `02-navigation-and-routing.md`); this document covers only the player's own behaviour.
- The static page layouts (see `03-desktop-layout.md`, `04-mobile-layout.md`).
- Backend streaming, loudness and sync endpoints' payload schemas (see the API contract
  documents); this document describes the client's use of them.
- Shared UI primitives (modal, menu, toast, slider chrome) — see
  `08-interaction-patterns.md`.

## Stable IDs

| ID | Kind | Meaning |
| --- | --- | --- |
| `UIP-600` | Player behaviour | Playback contract (resolve → stream → play) |
| `UIP-601` | Player behaviour | Streaming of not-downloaded songs and prefetch |
| `UIP-602` | Player behaviour | Queue, up-next and reordering |
| `UIP-603` | Player behaviour | Seeking (flat bar and waveform bar) |
| `UIP-604` | Player behaviour | Synced lyrics, scroll-follow and timing adjust |
| `UIP-605` | Player behaviour | Equalizer |
| `UIP-606` | Player behaviour | Like |
| `UIP-607` | Player behaviour | Volume and loudness normalisation |
| `UIP-608` | Player behaviour | Music-video background and cover palette |
| `UIP-609` | Player behaviour | Media Session integration |
| `UIP-610` | Player behaviour | Sleep timer, playback speed, repeat, shuffle |
| `UIP-611` | Player behaviour | Multi-device playback sync |
| `UIP-612` | Player behaviour | Device sessions and hand-off |
| `UIP-613` | Player behaviour | Karaoke window |
| `UIX-614` | Interaction | Now playing open/close and `?np=1` |
| `UIC-620` | Shell component | Docked mini-player |
| `UIC-621` | Shell component | Now playing panel |
| `UIC-622` | Shell component | Now playing backdrop |
| `UIC-623` | Shell component | Track details |
| `UIC-624` | Shell component | Per-device volume control |

## Body

### Playback contract (`UIP-600`)

One `<audio>` element is shared by the whole app; there is no per-view player. A single
player store owns it and exposes the current track, playing/paused state, the playhead,
rate, volume, queue and transport actions. Every player-affecting view (queues, album
pages, the now-playing panel, lyrics, the equalizer) reads and drives that one store.
Evidence: frontend/src/model/player.js:1-1168 (observed).

To play a *library* track, the store points the shared element at the track's local
stream URL and starts playback; to play a track that is *not downloaded*, it uses the
streaming path (`UIP-601`). The store keeps one track ahead resolved so the next song
starts without a wait.
Evidence: frontend/src/model/player.js (observed); frontend/src/model/stream.js:1-94 (observed).

The player persists its queue and current position across reloads (session persistence),
so reopening the app resumes where the user left off; Media Session metadata and
transport handlers are kept in step with the current track (`UIP-609`).
Evidence: frontend/src/model/player.js (observed).

### Streaming of not-downloaded songs (`UIP-601`)

A tap on a not-downloaded song does not download anything. The client:
1. Resolves the song to a YouTube video id — the song's own id if it carries one,
   otherwise a search whose best result must match the requested duration within a
   tolerance of **10 seconds**; it throws when there is no artist/title or no match.
   Evidence: frontend/src/model/streamResolve.js:13-63 (observed).
2. Asks the backend for the stream URL: `/api/stream/file?video_id=<id>[&duration=<s>]`.
   The backend downloads the audio once into its stream cache and serves it, so playback
   never depends on the browser reaching YouTube.
   Evidence: frontend/src/model/streamResolve.js:65-82 (observed).
3. Plays it as a **transient** track (`stream: true`, `file: ''`) that is never stored,
   tagged, or persisted — it is gone from the queue on reload.
   Evidence: frontend/src/model/stream.js:44-58 (observed).

Songs longer than **`MAX_STREAM_SECONDS = 600`** seconds are refused locally, before any
YouTube request. A stream request that fails (or a competing request that supersedes it)
makes `playStream` return `false`, and the caller shows an error toast.
Evidence: frontend/src/model/stream.js:70-85 (observed);
frontend/src/model/streamResolve.js:65-66 (observed).

While a row's stream is resolving, that row shows a spinner keyed by `artist|title`
(`resolvingKey`), and the current track is recognised as "streaming song *X*" by video id
or by artist+title. Other backend calls the client makes for streaming are
`API.getStreamUrl` (`/api/stream`) and `API.prefetchStream` (`POST /api/stream/prefetch`);
the latter warms the server cache so skipping starts instantly, silently swallowing
failures.
Evidence: frontend/src/model/stream.js:13-42 (observed);
frontend/src/model/streamResolve.js:84-105 (observed).

Library-only mode disables streaming and prefetch entirely.
Evidence: frontend/src/model/streamResolve.js:51,99 (observed).

### Queue, up-next and reordering (`UIP-602`)

The Now playing view's **Up next** panel has a header reading "Up next" with a count
summary and a "Clear upcoming" action; the current track is listed first with an accent
title, its cover and animated equalizer bars. Upcoming items render with a transition
group, capped at **200** rendered rows. Each row has a drag handle for reordering
(disabled while shuffle is on), a remove button, and its duration. An empty queue shows a
"queue ends" state.
Evidence: frontend/src/components/player/UpNextPanel.vue:1-170 (observed).

The player exposes an `upcoming` list and shuffle/repeat state; reordering, removal and
clearing mutate that list and are persisted with the queue.
Evidence: frontend/src/components/player/UpNextPanel.vue (observed);
frontend/src/model/player.js (observed).

### Seeking — flat bar and waveform bar (`UIP-603`)

Two seek presentations exist, sharing one slider model:
- **Flat `SeekBar`** — a thin hairline rail at rest that swells under the pointer, drag or
  keyboard focus, with a thumb and a time tooltip under the cursor. It has a tall
  invisible hit strip that straddles the player's top edge so it stays easy to grab.
  It is a `role="slider"` with `tabindex=0` and full ARIA value attributes.
  Evidence: frontend/src/components/player/SeekBar.vue:1-177 (observed).
- **`WaveSeekBar`** — a canvas waveform (height 48 px; bar baseline 35 px; max wave 26 px)
  whose palette is blended per frame from the cover palette, with a 22 px thumb. It uses
  a playhead helper and glides the playhead while playing.
  Evidence: frontend/src/components/player/WaveSeekBar.vue:1-224 (observed).

Both use the shared **`useSlider`** hook for pointer capture, drag updates
(`update:modelValue` while dragging) and a single `commit` on release or key; its keyboard
mapping is Arrow (± step), PageUp/PageDown (± larger step), Home/End (bounds). It supports
vertical sliders and snapping.
Evidence: frontend/src/components/player/useSlider.js:1-89 (observed).

The gliding playback time is produced by `useSmoothTime`, an rAF-driven reactive value
that pauses while the document is hidden, so the thumb and time advance smoothly rather
than jumping once per `timeupdate`.
Evidence: frontend/src/components/player/useSmoothTime.js:1-55 (observed).

Under `prefers-reduced-motion`, SeekBar removes its transitions and WaveSeekBar flattens
the wave level, but the playhead still glides.
Evidence: frontend/src/components/player/SeekBar.vue (observed);
frontend/src/components/player/WaveSeekBar.vue (observed).

Generic fills elsewhere (e.g. volume) use **`SliderBar`**, which stays thin at rest,
thickens under the pointer (via scale, not height) and slides its fill with
`translateX(percent-100%)`.
Evidence: frontend/src/components/player/SliderBar.vue:1-87 (observed).

### Synced lyrics, scroll-follow and timing adjust (`UIP-604`)

Lyrics load lazily per file and are cached; parsing produces timed lines from LRC
(time-tags and an offset tag) plus a plain-text fallback. On failure the cache entry is
dropped.
Evidence: frontend/src/model/lyrics.js:1-41 (observed); frontend/src/lib/lrc.js:1-80 (observed).

The panel finds the **active line** by binary search over the parsed times, computes a
per-line reveal progress (assume ~0.25 s per character with a 3 s minimum) and a count-in
of 3 beats before a line. The active line auto-centres using an offset-based scroll helper.
Manual scrolling suppresses auto-centre for **4 seconds**.
Evidence: frontend/src/components/player/LyricsPanel.vue:1-347 (observed);
frontend/src/lib/lrc.js (observed); frontend/src/lib/lyricsScroll.js:1-19 (observed).

A **karaoke** mode windows the lyrics so the sung portion of the current line fills
gradually; the fill animation is suppressed under reduced motion.
Evidence: frontend/src/components/player/LyricsPanel.vue (observed).

**Timing adjustment** is offered only for library tracks (not streams, not podcasts):
a timer button toggles the adjust UI offering "sooner"/"later" in **0.1 s** steps up to
**60 s**, a reset, and a save; the shift is persisted server-side via `API.shiftLyrics`
and replaces the cached result.
Evidence: frontend/src/model/lyrics.js:32-41 (observed); frontend/src/lib/lrc.js (observed).

Loading shows a skeleton; a track with no lyrics, or unsynced lyrics, shows a dedicated
state. The panel is reused read-only inside the karaoke window (`UIP-613`).
Evidence: frontend/src/components/player/LyricsPanel.vue (observed).

### Equalizer (`UIP-605`)

The equalizer is a Web Audio graph built lazily on a user gesture (autoplay policy) with
**10 bands** (a 31 Hz low-shelf, eight peaking filters, and a 16 kHz high-shelf at Q≈1.41),
plus a preamp and an automatic headroom stage. Band gain and preamp are limited to ±12 dB
in 0.5 dB steps. Presets are flat, bass boost, treble boost, vocal, rock, electronic and
acoustic, with a "custom" state when bands no longer match a preset. Settings persist under
`downtify-equalizer` and sync across tabs.
Evidence: frontend/src/lib/equalizer.js:1-235 (observed);
frontend/src/model/equalizer.js:1-289 (observed).

The panel presents an enable switch, a preset menu, a reset, an experimentally-flagged
response-curve SVG drawn from the band magnitudes, one **vertical** `EqBandSlider` per band
and for the preamp (double-click resets a band to 0 dB), plus a clip warning, a headroom
hint, an error line and an "unsupported" line. The output node also receives the
normalisation gain so both operate together.
Evidence: frontend/src/components/player/EqualizerPanel.vue:1-236 (observed);
frontend/src/components/player/EqBandSlider.vue:1-111 (observed).

If the browser cannot build the graph, the panel reports it is unsupported rather than
failing silently.
Evidence: frontend/src/model/equalizer.js (observed).

### Like (`UIP-606`)

The like button toggles the track in the user's likes; the heart plays a short punch pop
**only** on the tap that likes (not on un-like) and only when not already liked. It is
disabled when there is no file (e.g. a stream carries no file). The pop is suppressed under
reduced motion.
Evidence: frontend/src/components/player/LikeButton.vue:1-61 (observed).

### Volume and loudness normalisation (`UIP-607`)

Loudness normalisation is opt-in (default off) with three levels (normal / louder /
maximum) stored locally; level offsets are normal (0), louder (+6) and maximum (+12) dB.
Per-track loudness profiles are fetched from the backend and cached with a 10-minute TTL
and a bounded cache size; the computed gain is applied to the audio output, influenced by
the equalizer's output node.
Evidence: frontend/src/model/playerPrefs.js (observed);
frontend/src/model/normalization.js:1-106 (observed).

The volume control is a mute button plus a slider (a compact button that opens a popover
dialog above the bar is used when space is tight). The slider and the gain/icon are mapped
through a perceptual curve. The popover closes on outside pointer-down, resize or Escape,
and refocuses on Escape.
Evidence: frontend/src/components/player/VolumeControl.vue:1-169 (observed).

On a phone the mini-player never shows inline volume (the device's own buttons do it) —
see the control plan in `UIC-620`. When controlling **another** device, a native range
input drives that device's volume, and edits are sent optimistically (`UIC-624`).
Evidence: frontend/src/components/shell/DeviceVolume.vue:1-33 (observed);
frontend/src/model/deviceVolume.js:1-95 (observed).

### Music-video background and cover palette (`UIP-608`)

When a track has a music video and the "play videos" preference (default on) is set, Now
playing shows a **muted, inline, picture-in-picture-disabled** video synced to the audio:
the sync action seeks the video when it drifts beyond a limit, otherwise nudges playback.
The video ignores streams and podcasts. Video lookups are cached and re-asked after a
30-second miss TTL.
Evidence: frontend/src/components/player/MusicVideo.vue:1-73 (observed);
frontend/src/lib/musicVideo.js:1-78 (observed); frontend/src/model/musicVideo.js:1-88 (observed).

The backdrop (dark, blurred cover) derives a colour palette from the cover image via a
canvas extraction cached per cover URL; that palette also feeds the waveform bar
(`UIP-603`). When the current track is karaoke, a decorative "smoke" overlay fans eight
puffs from the top-right (paused when not playing, hidden entirely under reduced motion).
Evidence: frontend/src/components/player/NowPlayingBackdrop.vue:1-107 (observed);
frontend/src/model/coverPalette.js:1-54 (observed);
frontend/src/components/player/KaraokeSmoke.vue:1-114 (observed).

### Media Session (`UIP-609`)

The player publishes the current track's metadata (title, artist, artwork) and transport
handlers (play/pause/next/prev/seek) to the browser's Media Session so OS-level media keys
and the lock screen control playback.
Evidence: frontend/src/model/player.js (observed).

### Sleep timer, playback speed, repeat, shuffle (`UIP-610`)

The sleep timer offers fixed durations (15/30/45/60/90 minutes), "end of track", and an
"off" entry, driven from a shared menu definition; the current selection is shown
(relative to a periodically-updated "now"). Repeat cycles off / all / one; shuffle toggles
and disables manual reordering while on. Podcast episodes expose a playback-speed menu
(0.75–2×); extra controls live in a menu on phones.
Evidence: frontend/src/components/shell/playerControls.js:105-122 (observed);
frontend/src/components/shell/NowPlaying.vue:140-900 (observed).

### Multi-device playback sync (`UIP-611`)

A group of the user's devices can play the same music in sync. The client elects one
**leader**; other devices are **followers**; the group can have an **output** device
(other devices are silent). Roles and the member list are computed from presence frames.
Evidence: frontend/src/model/sync.js:1-1194 (observed); frontend/src/lib/sync.js:1-384 (observed).

The leader periodically emits its state (every ~1 s) and answers clock probes; followers
estimate the clock offset NTP-style from pongs and correct their local playback by nudging
the playback rate (dead-zone based) or seeking when far off. Auto-sync, a manual
per-device delay (up to 500 ms), a chosen device name (stored under `downtify-browser-id`)
and the auto-sync flag (stored under `downtify-sync-auto`) are all persisted locally.
Evidence: frontend/src/model/sync.js (observed); frontend/src/lib/sync.js (observed).

Presence frames also carry per-device volume, and drive the "who is playing" UI. The group
survives leader loss by hand-over: a planned successor takes over when the leader has been
silent past a threshold. Volume presence is throttled (≈150 ms). A diagnostics handle is
exposed on the window for troubleshooting.
Evidence: frontend/src/model/sync.js (observed); frontend/src/lib/sync.js (observed).

### Device sessions and hand-off (`UIP-612`)

Independently of sync groups, the user can hand playback between their signed-in browser
sessions. A hand-off model polls the account's other sessions (every ~30 s), reports this
device's queue (bounded, with a history slice) and exposes commands (play/pause/next/
previous/seek/volume/load) that travel as websocket messages
(`playback_command`/`playback_state`/`playback_transferred`). It decides whether playback
can be continued here or listened to elsewhere, and can send a "load" plan that restores
the queue/position on the target device.
Evidence: frontend/src/model/handoff.js:1-208 (observed);
frontend/src/lib/handoff.js:1-169 (observed).

### Karaoke window (`UIP-613`)

A separate browser window renders a karaoke stage at `/karaoke.html`. The main app opens it
with window features `popup,width=1280,height=720`, and both windows communicate over a
`BroadcastChannel`. The host records its id under `downtify-karaoke-host`; the stage page
connects to the host id passed in its URL (`?host=<id>`) and reads a read-only mirror of the
host's state. The page loads only the karaoke component (never the full player).
Evidence: frontend/src/model/karaokeStage.js:1-108 (observed);
frontend/src/lib/karaokeStage.js:1-43 (observed);
frontend/src/model/karaokeStageMirror.js:1-53 (observed);
frontend/src/karaoke.js:1-9 (observed); frontend/karaoke.html (observed).

The stage pings the host (~2 s) and treats silence past ~6 s as a disconnected host; it
sends a "bye" on page hide. The stage hides the cursor after **3 s** idle, uses a wake lock
while open, shows an up-next title on `md`+ screens, and displays the lyrics panel in
karaoke read-only mode. When idle it shows a waiting state.
Evidence: frontend/src/components/player/KaraokeStage.vue:1-106 (observed);
frontend/src/components/player/KaraokeUpNext.vue:1-22 (observed).

### Now playing open/close and `?np=1` (`UIX-614`)

The full Now playing panel is an overlay addressed by the query `?np=1` (see
`02-navigation-and-routing.md`), so back/forward open and close it and it is linkable. It
closes automatically when there is no current track, locks body scrolling while open, and
moves focus to its close button on open.
Evidence: frontend/src/components/shell/NowPlaying.vue:140-900 (observed);
frontend/src/components/shell/NowPlaying.vue (observed).

### Docked mini-player (`UIC-620`)

The mini-player is docked in the shell (see `01-application-shell.md`, `03-desktop-layout.md`,
`04-mobile-layout.md`) and is visible whenever there is a current track and Now playing is
closed. It shows the track artist/title, a hairline progress affordance on phones, and a
transport whose buttons are chosen by a pure **control plan**: optional controls give way
one at a time (least important first) as the bar narrows, and the volume degrades from
inline (button + slider) to compact (button opening the slider) to none.
Evidence: frontend/src/components/shell/MiniPlayer.vue:340-659 (observed);
frontend/src/components/shell/playerControls.js:1-104 (observed).

On a phone (`max-width: 767px`) there is no clock, no inline volume, and "Now playing" and
"lyrics" only ever appear in the overflow menu (a tap on the track opens Now playing).
Evidence: frontend/src/components/shell/playerControls.js:34-46,71-85 (observed).

The mini-player's three sections can be resized by dragging; the layout is a validated
three-part split (each part 0–1, summing to 1) persisted under `downtify-mini-player-layout`,
falling back to the default when invalid.
Evidence: frontend/src/components/shell/MiniPlayer.vue (observed);
frontend/src/model/playerPrefs.js (observed); frontend/src/components/shell/miniPlayerLayout.js (observed).

Track title/artist swap with a small cross-fade on change. If a stream download is
possible, the mini-player offers a download action and a "downloaded" check.
Evidence: frontend/src/components/shell/MiniPlayer.vue (observed).

### Now playing panel (`UIC-621`)

The panel is rendered via `Teleport` to `body` with a large enter/leave transition, over
the backdrop (`UIC-622`). The header holds a close control, and — in karaoke — compact
track info, the like button, any playback error, an up-next title (`xl`+), a karaoke-window
button when the stage is connected, an up-next visibility toggle, a panel-tab list (`lg`+),
and a track menu (`lg:hidden`). Panel tabs are lyrics / karaoke / queue / details /
equalizer, filtered by track kind: lyrics panels are hidden for podcasts and streams, and
details are hidden for streams.
Evidence: frontend/src/components/shell/NowPlaying.vue:140-900 (observed);
frontend/src/lib/panels.js:1-65 (observed).

The body is a grid: on `xl`+ a side "Up next" column is shown (toggled by a preference,
default on); the artwork stage scales down slightly while playing and the artwork is hidden
on phones. On phones, the panel tabs collapse into a single toggle that shows one panel at a
time.
Evidence: frontend/src/components/shell/NowPlaying.vue (observed);
frontend/src/model/playerPrefs.js (observed).

The footer holds the seek row (duration on both sides and the waveform seek bar with a
commit-seek handler), the transport (podcast skip −15/+30 s, "similar" wand, shuffle,
previous, play/pause, next, repeat, and a download-or-checked control), and, from `lg` up,
extras (podcast speed, sleep timer, volume with the light palette). Phones get speed/sleep
and panel-toggle buttons instead.
Evidence: frontend/src/components/shell/NowPlaying.vue (observed).

Leaving the panel selects a tab via a router `replace` on `?panel=`, so a specific panel is
deep-linkable; a default panel is chosen when none is requested or the requested one is
unavailable.
Evidence: frontend/src/components/shell/NowPlaying.vue (observed);
frontend/src/lib/panels.js (observed).

### Now playing backdrop (`UIC-622`)

The backdrop is a tinted base plus a heavily blurred, scaled cover, overlaid with an
optional muted music video (positioned by the cover crop) and a dark gradient veil; the
karaoke smoke overlay is added when the current track is karaoke. A failed video load is
reported upward so the background can fall back to the cover.
Evidence: frontend/src/components/player/NowPlayingBackdrop.vue:1-107 (observed).

### Track details (`UIC-623`)

The details panel lists title, artist, album, track number, year, length, format, size,
date added and file, with links to the album and artist and a "save to device" anchor.
Evidence: frontend/src/components/player/TrackDetails.vue:1-76 (observed).

### Per-device volume control (`UIC-624`)

When the user is not the output device, a native range input sets that device's own volume;
level ↔ percent mapping goes through the shared volume helpers. Edits are applied
optimistically and held (a short hold window) until reconciled from presence or session
reports.
Evidence: frontend/src/components/shell/DeviceVolume.vue:1-33 (observed);
frontend/src/model/deviceVolume.js:1-95 (observed).

## Responsive presentation (summary)

The player switches presentation at three widths, consistent with the shell
(`01-application-shell.md`):

| Breakpoint | Width (px) | Player-specific change |
| --- | --- | --- |
| `sm` (< 640) | — | Phone volume handling; mini-player has no inline volume below its phone plan |
| phone (`max-width: 767px`) | 768 | Mini-player drops clock + inline volume; Now playing + lyrics only in the overflow menu; artwork hidden in Now playing |
| `md` (768) | 768 | Karaoke stage shows its up-next title |
| `lg` (1024) | 1024 | Now playing shows panel tabs and footer extras (speed, sleep, volume) |
| `xl` (1280) | 1280 | Now playing adds the side "Up next" column (preference-controlled) |

Evidence: frontend/src/components/shell/NowPlaying.vue (observed);
frontend/src/components/shell/MiniPlayer.vue (observed);
frontend/src/components/shell/playerControls.js (observed).

## Compatibility & deviations

- The rebuilt UI MUST keep the shared-single-audio model: any queue, album or panel can
  drive one player, and the now-playing overlay is addressed by `?np=1` (the `/player`
  legacy route redirects to it). Otherwise deep links break.
  Evidence: frontend/src/model/player.js (observed); frontend/src/router/index.js (observed).
- The rebuilt UI MUST reproduce the streaming contract exactly — same `/api/stream/file`
  query shape, the 600-second cap, transient (non-persisted) stream tracks, and the
  duration tolerance used when picking a video id — because the backend cache and the
  "resume without downloading" behaviour depend on it.
  Evidence: frontend/src/model/streamResolve.js:13-82 (observed);
  frontend/src/model/stream.js (observed).
- The rebuilt UI SHOULD keep the sync constants' magnitudes (emit ~1 s, clock ~2 s,
  alignment ms, rate-shift dead-zone, seek threshold) so devices remain mutually
  compatible; the exact values live in `frontend/src/lib/sync.js`.
  Evidence: frontend/src/lib/sync.js:1-384 (observed).
- **Deviation:** the karaoke stage is a **separate document window** (`/karaoke.html`)
  connected by `BroadcastChannel`, not an in-app route; a rebuild that renders karaoke
  inside the SPA would still satisfy the visible contract but not the multi-window
  behaviour (second-screen use).
  Evidence: frontend/src/model/karaokeStage.js (observed);
  frontend/src/components/player/KaraokeStage.vue (observed).
- **Deviation:** stream tracks deliberately carry no `file`, so the like button and lyrics
  timing-adjust are unavailable for them; the details panel is hidden for streams.
  Evidence: frontend/src/model/stream.js:44-58 (observed);
  frontend/src/components/player/LikeButton.vue (observed).

## Open questions

- **Q-1. Exact audio `preload`/buffering strategy.** The shared audio element's preload
  policy and buffering behaviour are not described here. Impact: low — visible only as
  start latency. (unknown; checked `frontend/src/model/player.js`.)
- **Q-2. Sync constant tuning rationale.** The precise values in `lib/sync.js` are observed,
  but why each was chosen (and any server-side counterpart) is not documented here.
  Impact: medium — wrong values make devices audibly drift. Evidence:
  frontend/src/lib/sync.js:1-384 (observed).
- **Q-3. Loudness profile endpoint schema.** The client calls a loudness endpoint and maps
  levels to +0/+6/+12 dB, but the profile shape is defined by the API documents, not here.
  Impact: low. Evidence: frontend/src/model/normalization.js (observed).
- **Q-4. Stream cache eviction.** How long the backend keeps a warmed stream, and whether
  the client re-warms it, is not visible from the client. Impact: low. (unknown.)
- **Q-5. Video-drift threshold tuning.** `DRIFT_LIMIT` (0.35 s) and the crop maths are
  observed; their tuning rationale is not documented. Impact: low.
  Evidence: frontend/src/lib/musicVideo.js:1-78 (observed).

## Evidence index

- frontend/src/model/player.js:1-1168 — shared audio element, queue, transport, persistence,
  Media Session, sync hooks.
- frontend/src/model/stream.js:1-94 — transient stream playback.
- frontend/src/model/streamResolve.js:1-105 — video-id resolution, `/api/stream/file`, cap,
  prefetch.
- frontend/src/model/playerPrefs.js — show-lyrics, normalize-volume, normalization level,
  play-videos, up-next, mini-player layout keys.
- frontend/src/model/lyrics.js:1-41 — lyrics cache, shift.
- frontend/src/lib/lrc.js:1-80 — LRC parse, active line, line progress, count-in.
- frontend/src/lib/lyricsScroll.js:1-19 — centre-active-line.
- frontend/src/model/equalizer.js:1-289 — graph, presets, persistence, output gain.
- frontend/src/lib/equalizer.js:1-235 — bands, presets, curve maths.
- frontend/src/model/normalization.js:1-106 — loudness profiles and gain.
- frontend/src/model/sync.js:1-1194 — leader/follower/output, presence, clock, hand-over.
- frontend/src/lib/sync.js:1-384 — pure sync maths.
- frontend/src/model/handoff.js:1-208 — sessions, commands, resume.
- frontend/src/lib/handoff.js:1-169 — queue report, plans, session labels.
- frontend/src/model/deviceVolume.js:1-95 — optimistic per-device volume.
- frontend/src/model/karaokeStage.js:1-108, frontend/src/lib/karaokeStage.js:1-43,
  frontend/src/model/karaokeStageMirror.js:1-53, frontend/src/karaoke.js:1-9,
  frontend/karaoke.html — karaoke window.
- frontend/src/model/musicVideo.js:1-88, frontend/src/lib/musicVideo.js:1-78 — music video.
- frontend/src/model/coverPalette.js:1-54 — cover palette.
- frontend/src/components/player/{SeekBar,WaveSeekBar,SliderBar,useSlider,useSmoothTime}.{vue,js} —
  seeking and gliding time.
- frontend/src/components/player/{LyricsPanel,EqualizerPanel,EqBandSlider,LikeButton,
  UpNextPanel,NowPlayingTrackInfo,NowPlayingBackdrop,TrackDetails,MusicVideo,VolumeControl,
  KaraokeStage,KaraokeUpNext,KaraokeSmoke}.vue — player components.
- frontend/src/components/shell/{NowPlaying,MiniPlayer,DeviceVolume}.vue — panel, mini-player,
  device volume.
- frontend/src/components/shell/playerControls.js:1-122 — control plan and sleep menu.
- frontend/src/components/shell/miniPlayerLayout.js — layout validation.
- frontend/src/lib/panels.js:1-65 — panel availability.

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
