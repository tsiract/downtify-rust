# Settings and Non-Relational State

> The persistence responsibilities that do **not** fit a table: one server-wide
> settings document that the whole process reads and clamps, a family of small
> JSON state files that live beside it, and per-user preferences that stay in the
> relational store. Capability layer: who owns each value, what the defaults are,
> how values are validated and made safe, and which files must survive a restart.
> Technology record: the concrete file names, locations, merge order and write
> strategy. Evidence: `downtify/services/settings.py`,
> `downtify/web/app.py`, `downtify/monitor/reconcile_log.py`,
> `downtify/radio_routes.py`, `downtify/integrations/notifications.py`,
> `downtify/sources/ytdlp/boot.py`, `downtify/integrations/spotify_companion.py`.

## Scope

This file defines the `DATA-06` records and their sub-ids. It covers the
server-wide settings document, the sibling JSON state files in the data
directory, and the boundary between server-wide settings and per-user
preferences. It does not cover the relational stores (`DATA-01`..`DATA-05`) or the
persistence abstraction (`DATA-00`).

## Record register

| Sub-id | Record | Carrier (observed) |
| --- | --- | --- |
| `DATA-06-1` | Server-wide settings document | `{data_dir}/settings.json` |
| `DATA-06-2` | Sibling JSON state files | several files/folders beside `settings.json` |
| `DATA-06-3` | Per-user preferences boundary | `users.prefs_json` (auth store) |
| `DATA-06-4` | Derived / effective settings | recomputed in memory on load |

## Body

### DATA-06-1 — Server-wide settings document

**Responsibility.** Hold every value that applies to the whole install — audio
providers, formats and quality, download limits, feature toggles, integration
blocks, maintenance slots, library-upgrade defaults — as one JSON document that
the process loads at start and writes when an admin changes something. The
document is a *config carrier*: the rebuild MAY keep JSON on disk or move it into
the relational store, but it MUST preserve the ownership, the default set, the
merge semantics and the clamps below.

**Location.** The document is `{data_dir}/settings.json`; the data directory is
`DATABASE_DIR` (default `/data`). Evidence:
`downtify/web/app.py:962-963`.

**Ownership.** The server owns the file; there is one document per install, not
one per user. Evidence: `downtify/services/settings.py:81-297`.

**Default set.** A code-defined dictionary of defaults is the base for every
load, so a missing key always resolves to a value. It includes scalar knobs
(`library_only`, `format`, `bitrate`, `max_parallel_downloads`,
`download_delay_seconds`, `max_track_duration_seconds`, `cover_resolution`,
`ui_language`, `organize_by_artist`/`organize_by_album`, loudness/doctor toggles,
`acoustid_enabled`) and nested blocks (`deemix`, `slskd`, `navidrome`,
`navidrome_ratings`, `library_upgrade`, `external_library`). Evidence:
`downtify/services/settings.py:81-297`.

**Merge semantics.** On load the saved document is merged *over* the defaults.
- Unknown keys sent by a client are ignored; only keys present in the default set
  are kept. Evidence: `downtify/services/settings.py:593-599`.
- Nested blocks (`_NESTED_SETTINGS`) are merged key by key, so a document written
  by an older version still gains every newer nested option.
  Evidence: `downtify/services/settings.py:303-310`, `:596-597`.
- A small set of keys has a *previous default* (`_PREVIOUS_DEFAULTS`) that a saved
  document without the key keeps instead of the current default. This is a
  deliberate behaviour, not a bug: flipping a newer default on by itself would
  reorganize an existing library. Evidence:
  `downtify/services/settings.py:579-584`, `:592`.

**Validation and clamping.** Every bounded value is coerced and clamped on load so
a malformed or hostile document cannot drive the process out of range:
- parallel downloads into `[1, MAX_PARALLEL_DOWNLOADS]`;
- inter-download delay into `[0, 300]` seconds;
- longest track taken: `0` means "everything", otherwise `[60, 6*3600]` seconds;
- cover resolution into `[300, 3000]` px; minimum cover resolution into `[0, 3000]`;
- retry budget into `[0, 1440]`;
- `ui_language` cleaned to a two-letter (optionally region-tagged) code or emptied;
- `library_only` coerced to a strict boolean;
- maintenance download slots clamped by the maintenance-slot helper.
Evidence: `downtify/services/settings.py:313-402`, `:600-635`.

**Write strategy (observed limitation).** The save path writes the document with a
plain text write and does **not** use a temporary file plus rename, and it logs
and swallows write failures. Sibling state files in the same directory *do* use
temporary-file-plus-replace (see `DATA-06-2`). A rebuild SHOULD make the settings
write atomic (write to a sibling temp file, `os.replace`) so a crash mid-write
cannot truncate the document; this is a **recommended strengthening**, not an
observed behaviour. Evidence: `downtify/services/settings.py:647-651`.

### DATA-06-2 — Sibling JSON state files

**Responsibility.** Keep small, non-relational, mostly regenerable state beside
`settings.json`. These files are notes next to the databases: losing one degrades
a feature but does not corrupt the relational data. Evidence:
`downtify/monitor/reconcile_log.py:11-12`.

**Inventory.** The observed files/folders in the data directory are:

| File / folder | Holds | Write strategy | Evidence |
| --- | --- | --- | --- |
| `monitor_reconcile.json` | Last library sweep, lately forgotten songs, a held sweep | temp file + replace | `downtify/monitor/reconcile_log.py:33`, `:75-86` |
| `subwave-radio-settings.json` | SUB/WAVE radio enable + transition | temp file + `os.replace` | `downtify/radio_routes.py:54-57`, `:72-80` |
| `notifications.json` | Notification channels (webhook URLs/tokens — secrets) | (not inspected) | `downtify/integrations/notifications.py:5-6`, `:48` |
| `ytdlp.json` + `yt-dlp/<version>/` | Pinned yt-dlp version state and installed copies | (not inspected) | `downtify/sources/ytdlp/boot.py:29-32`, `:83-88` |
| `spotify_companion/` (`companion.json`, `snapshots/`) | Companion sign-in state and mix snapshots | (not inspected) | `downtify/integrations/spotify_companion.py:47-48`, `:67-69` |
| `backups/` | Scheduled and manual backups | backup writer | `downtify/web/routes/backups.py:50-54` |
| `.acoustid_key` | AcoustID application key (a secret, kept out of `settings.json`) | temp file + `os.replace`, mode `0600` | `downtify/metadata/acoustid.py:14-16`, `:117-134` |
| `.subsonic_secret` | Key sealing Subsonic app passwords | (key material) | `downtify/subsonic/credentials.py:16-20` |
| `.auth_secret` | Signing key for the auth store | (key material) | `downtify/auth/core.py:32` |
| cookies store | yt-dlp cookies for authenticated sources | (not inspected) | `downtify/sources/ytdlp/cookies.py:10` |

**Secrets stay out of the settings document.** The AcoustID key, the Subsonic
seal key and the auth signing key live in their own files, never in
`settings.json`, because `GET /api/settings` hands that document out and the API
shows only a masked hint (last four characters) for such a key. Evidence:
`downtify/metadata/acoustid.py:14-16`, `downtify/auth/core.py:32`.

**Bounded state.** `monitor_reconcile.json` keeps at most `KEEP = 500` forgotten
songs (`SAMPLE = 50` shown for a held sweep), and it *holds* a sweep — forgets
nothing — when a sweep would forget at least `HOLD_MIN = 50` songs and at least
`HOLD_SHARE = 0.10` of all of them, guarding against a briefly unmounted library
folder being read as mass deletion. Evidence:
`downtify/monitor/reconcile_log.py:34-41`, `:48-52`.

### DATA-06-3 — Per-user preferences boundary

**Responsibility.** Keep each user's own preferences **separate** from the
server-wide document. Per-user preferences are a JSON object stored in the `users`
row of the auth store (`DATA-03`), not in `settings.json`. Evidence:
`downtify/auth/users.py:232`, `:619-630`.

**Semantics.** Preferences are read as a JSON object, cleaned before use, and
merged (new values over existing) on update, so a partial update does not drop
the other preferences. A row whose stored JSON is unreadable yields an empty set
rather than an error. Evidence: `downtify/auth/users.py:619-639`.

**Boundary rule for a rebuild.** Server-wide settings and per-user preferences are
distinct scopes. A rebuild MUST keep them separate — one shared document for the
install, one preference object per user — and MUST NOT put per-user values into a
single global file.

### DATA-06-4 — Derived / effective settings

**Responsibility.** On load, the process computes *effective* values that are not
stored as such: the effective external-library folders, the effective quality
ladder, the normalized lyrics location, and the effective provider lists. These
are functions of the defaults, the saved document and the running state. Evidence:
`downtify/services/settings.py:628-641`.

**Rebuild obligation.** The rebuild MUST recompute these on load rather than
persisting them, so that changing the default set in a later version cannot leave
a stale derived value on disk.

## Compatibility & deviations

- **Atomic-write deviation.** The task framing describes `settings.json` as an
  atomic write. Observed code writes it with a plain text write and no
  temp-file-plus-replace. Sibling state files use the atomic pattern. This is a
  deviation to verify against the rebuild's requirements. Evidence:
  `downtify/services/settings.py:647-651` versus
  `downtify/monitor/reconcile_log.py:75-86`,
  `downtify/radio_routes.py:72-80`, `downtify/metadata/acoustid.py:127-134`.
- **Rebuild obligation.** A rebuild MUST preserve: the default set as the load
  base; unknown-key rejection; key-by-key nested merge; `_PREVIOUS_DEFAULTS`
  behaviour; every clamp/clean; secrets kept out of the handed-out document; the
  server-wide-versus-per-user split; and the bounded sizes (`KEEP`, `HOLD_SHARE`).
- **`_PREVIOUS_DEFAULTS` is behaviour, not cosmetics.** A rebuild that simply
  takes current defaults for all keys will reorganize existing libraries on
  upgrade. Evidence: `downtify/services/settings.py:576-584`.
- **Write strategy of the uninspected files** (`notifications.json`,
  `ytdlp.json`, `spotify_companion/`, cookies store, `.subsonic_secret`) is
  `unknown` at the time of writing; only their existence and purpose are
  documented here.

## Open questions

- `Q-DATA06-1`: Is `settings.json` write atomicity a hard external requirement, or
  is the plain-write behaviour acceptable as long as a crash cannot lose the whole
  document? The rebuild decision hinges on this. Evidence:
  `downtify/services/settings.py:647-651`.
- `Q-DATA06-2`: Do the uninspected sibling files (`notifications.json`,
  `ytdlp.json`, `spotify_companion/`, cookies store) each use temp-file-plus-
  replace, and does any of them carry secrets that must be excluded from backups?
  Evidence: `downtify/integrations/notifications.py:5-6`.
- `Q-DATA06-3`: Which `_PREVIOUS_DEFAULTS` keys must be honoured, and for how many
  versions, so an upgrade never silently changes library organization? Evidence:
  `downtify/services/settings.py:576-584`.

## Evidence index

| Statement | Evidence |
| --- | --- |
| Settings document path | `downtify/web/app.py:962-963` |
| Default set | `downtify/services/settings.py:81-297` |
| Nested-setting keys | `downtify/services/settings.py:303-310` |
| Clamps / cleaners | `downtify/services/settings.py:313-402`, `:600-635` |
| Previous defaults | `downtify/services/settings.py:579-584` |
| Load merge semantics | `downtify/services/settings.py:587-644` |
| Save (plain write) | `downtify/services/settings.py:647-651` |
| Sibling state files | `downtify/monitor/reconcile_log.py`, `downtify/radio_routes.py`, `downtify/integrations/notifications.py`, `downtify/sources/ytdlp/boot.py`, `downtify/integrations/spotify_companion.py`, `downtify/web/routes/backups.py`, `downtify/metadata/acoustid.py`, `downtify/subsonic/credentials.py`, `downtify/auth/core.py` |
| Per-user preferences | `downtify/auth/users.py:232`, `:619-639` |
| Derived settings | `downtify/services/settings.py:628-641` |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
