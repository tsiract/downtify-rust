# Known Deviations

> Points where documentation, declared intent, or a previous convention disagrees
> with the observed behavior, or where a claim is declared but unverified. Each
> `DEV-*` record states the deviation, the observed truth, and the evidence. These
> are the traps a rebuild team must not fall into. Evidence: `docs/`,
> `downtify/web/app.py`, `downtify/auth/`, `downtify/trash_worker.py`,
> `downtify/tagging/lyrics.py`, `downtify/web/routes/subsonic.py`.

## DEV-01 — `DOWNTIFY_REQUIRE_SIGN_IN` is dead configuration

The variable from earlier versions is **no longer used**: signing in is always
required (unless `DOWNTIFY_DISABLE_AUTH` is set). When the variable is present,
the server logs a warning and ignores it. **Deviation:** an operator or old doc
may still treat it as functional. Evidence: `downtify/web/app.py:598-602`,
`docs/getting-started/environment-variables.md:53`.

**Rebuild rule:** implement an unconditional "sign-in required unless auth is
explicitly disabled" model; do **not** reintroduce an optional-sign-in switch.

## DEV-02 — Subsonic errors use HTTP 200, not HTTP status

The `/rest/<method>` surface reports failures as a **failed status document under
HTTP 200** (Subsonic convention), unlike the `/api/...` surface which uses real
HTTP status codes. Also, `/rest/` is `PUBLIC` in the route middleware yet the
route **self-authenticates** (it must, because of the 200-error convention).
**Deviation:** the global default-deny route table does not describe the true
protection of `/rest/`. Evidence: `api-contracts.md` API-31,
`downtify/web/routes/subsonic.py:23-26`, `downtify/auth/core.py:1017-1020`.

**Rebuild rule:** keep two error conventions — HTTP-status for the native API,
in-body status for Subsonic — and guard `/rest/` inside the handler.

## DEV-03 — Legacy lyrics provider ids are accepted but no-ops

The identifiers `genius`, `musixmatch` and `azlyrics` are still accepted for
compatibility but are **no-ops**; the real providers are lrclib → NetEase → Kugou.
**Deviation:** a config naming a legacy provider silently produces no lyrics.
Evidence: `downtify/tagging/lyrics.py:10,43-53`.

**Rebuild rule:** either reject legacy ids loudly or map them; never treat them as
working providers.

## DEV-04 — The old trash-worker launcher is a deprecated shim; its flags are ignored

`python -m downtify.trash_worker` still works but is deprecated (a note is
printed); the real entry point is `downtify.library.trash_worker`. The CLI flags
`--database` and `--auth-database` are documented as **optional and ignored** when
`DATABASE_URL` is set, and `--data-dir` is only used in certain modes.
**Deviation:** old runbooks invoking the old module or expecting those flags to
select files are wrong. Evidence: `downtify/trash_worker.py:1-21`,
`downtify/library/trash_worker.py:13,91,99-104`.

## DEV-05 — SQLite/PostgreSQL migration markers can disagree with the active backend

A completed **PostgreSQL** migration leaves a `MIGRATED_TO_POSTGRES` marker; if
the server then starts on SQLite (no connection set) it **warns that the SQLite
files are stale** but keeps running. A mirror `MIGRATED_TO_SQLITE` marker is also
checked at startup. **Deviation:** the deployment can run on a backend that is not
the one the data was migrated to, on purpose and without a hard failure.
Evidence: `downtify/web/app.py:618-640`.

**Rebuild rule:** a backend/marker mismatch must warn, not silently mix data, and
must never hard-fail a healthy startup in a way that loses availability.

## DEV-06 — Wildcard CORS coexists with cookie auth, but without credentials

CORS is `allow_origins=['*']`. Cookie-authenticated browsers therefore exist, but
`allow_credentials=False` means the wildcard is **not** a cross-site request
forgery vector. **Deviation:** "wildcard CORS + cookie session" looks unsafe in
review; it is safe here only because credentials are off and apps use a token
header. Evidence: `downtify/web/app.py:926-944`,
`security-requirements.md` SEC-10.

**Rebuild rule:** preserve `allow_credentials=False` with the wildcard, or drop the
wildcard. Never enable both.

## DEV-07 — The listen port has four sources and cannot always be changed in the UI

Port precedence is `--port` → `DOWNTIFY_PORT`/`PORT` → stored setting
(`server.json`) → `8000`. The first two **cannot be changed from Settings** (the
page says which one set the port); the stored value can. A port change applies on
restart. **Deviation:** a UI port change appears to do nothing where env/CLI wins,
and the Dockerfile comment mentions only `DOWNTIFY_PORT` / Settings.
Evidence: `downtify/core/server_port.py:3-11`, `Dockerfile:98-99`.

## DEV-08 — Default credentials ship by design

A fresh install has `admin`/`downtify`, with a change-password nudge.
**Deviation:** a "no default credentials" security expectation is not met; the
operator is expected to change it. The exact enforcement (hard block vs.
suggestion) was **not fully traced**. Evidence: `authorization-model.md`
SEC-AUTH, `downtify/auth/users.py`.

## DEV-09 — `DOWNTIFY_DISABLE_AUTH` makes any reachable client the admin

When set, there is no sign-in and anyone who can reach the server uses it as
admin; the server logs a loud warning on startup. **Deviation:** it is a
deliberate, dangerous posture, not a bug. Evidence: `downtify/web/app.py:603-609`,
`security-requirements.md` SEC-14.

## DEV-10 — Some external services are used without a documented public API

- **Deezer** metadata uses the keyless public `api.deezer.com` **and** an internal
  `pipe.deezer.com/api` GraphQL endpoint with an anonymous token.
- **Apple Music** uses a **scraped developer token** against
  `amp-api.music.apple.com`.
- **Spotify embed** is scraped keyless.

**Deviation:** these are undocumented/undocumented-purpose endpoints that can
change without notice; the docs present the features, not the fragility. Evidence:
`external-services.md` EXT-04/06/07.

**Rebuild rule:** isolate each of these behind the responsibility boundary
(`integration-contracts.md`) so a provider change is a one-module fix.

## DEV-11 — "Subsonic API v1.16.1 / OpenSubsonic" is a declared target, not a certified conformance

The project states a compatibility target rather than an audited conformance
result. **Deviation:** a client may assume stricter conformance than is proven.
Evidence: `api-contracts.md` API-31, `docs/api-reference.md`.

## DEV-12 — A restart can be requested in-process

Settings can restart the server **within the same OS process** (Docker/tini and
systemd see one process continuing), which can surprise an orchestrator expecting
a fresh PID. Evidence: `downtify/core/server_port.py:8-11`, `downtify/cli.py`.

## DEV-13 — The SSG prerender strips the viewport directives (PWA zoom regression)

*Seen in the rebuild frontend (`~/Projects/downtify-rust/frontend`), not the
original Python system.* The source document requests
`viewport-fit=cover, maximum-scale=1, user-scalable=no` so an installed app does
not zoom and a tapped input does not auto-zoom. The static build, however,
prerenders the shell through a head manager whose **default** viewport
(`width=device-width, initial-scale=1`) overrides the template, so the served
`dist/index.html` ships **without** the `viewport-fit`/`maximum-scale`/
`user-scalable` directives. The iOS gesture guards (`gesture*`, multi-touch
pinch) still run, but they do not cover the input-focus auto-zoom the removed
directives suppress. **Deviation:** the page's stated viewport intent is not what
ships. Evidence: `frontend/index.html:12-15`, `frontend/dist/index.html:15`,
`frontend/src/pwa/ios.ts:10-41`.

**Rebuild rule:** the prerendered shell MUST emit the full viewport content
(model the viewport through the same head mechanism the build uses, or emit it
outside the manager's default), and a build-time check SHOULD assert the served
`index.html` still carries `maximum-scale=1, user-scalable=no`.

**Resolved (2026-12-24, rebuild).** The app now mounts through `ViteSSG(...)` with
the option `{ useHead: false }`, so vite-ssg installs **no** head manager: the
prerendered `dist/index.html` emits `index.html`'s head verbatim and keeps
`viewport-fit=cover, maximum-scale=1, user-scalable=no`. A second, independent
guard was added in the PWA layer — under `@media (pointer: coarse)` every form
field is given a 16px minimum (`max(16px, 1em)`), so a tapped input cannot
auto-zoom even where a browser ignores the viewport directives. Verified: the
build output still carries the full viewport content. Evidence (rebuild):
`frontend/src/main.ts:29-41`, `frontend/src/styles/pwa.css:55-69`,
`frontend/dist/index.html:10`.

## DEV-14 — The shared config's Vue half is build-time only, and its env overrides are dead

*Seen in the rebuild frontend (`~/Projects/downtify-rust/frontend`).* The shared
config `config/downtify.config.json` is generated into a TypeScript module for
the Vue app and a Rust module for the backend. The Rust side consumes its
generated constants at compile time, but **no module under `frontend/src`
imports the generated TS module** — it is read only by the build config (manifest
fields, dev proxy), so the intended runtime hydration of the shared config does
not happen. Separately, the frontend defines `process.env` as an empty object at
build time, which makes `config.ts`'s documented `process.env.*` overrides
(`PROTOCOL`, `BACKEND`, `PORT`, …) permanently fall through to `window.location`;
and the `WS_PROTOCOL` line (`x || y ? a : b`) has an operator-precedence error
that forces `wss:` whenever the env value is truthy. **Deviation:** the config
mechanism and its documented overrides are not what the code delivers. Evidence:
`scripts/gen-config.mjs:1-23`, `frontend/vite.config.ts:8,14,120-122`,
`frontend/src/config.ts:23-30`, `frontend/src/generated/app-config.ts`.

**Rebuild rule:** either hydrate the shared config at run time (one module the
app imports) or state plainly that it is build-time only; and make the
`WS_PROTOCOL` expression explicit (`process.env.WS_PROTOCOL ||
(locationIsHttps() ? 'wss:' : 'ws:')`), or drop the dead env overrides.

**Resolved (2026-12-24, rebuild).** Both halves of the mechanism now deliver:
the Vue side **hydrates at run time** and the dead env overrides are restored.
(1) `frontend/src/config.ts` now imports the generated `app-config.ts` and
exposes `API_PREFIX`/`WS_PATH` from it, so the shared config reaches the app at
run time, not only at build time; `frontend/src/model/api.js`'s `socketURL()`
consumes the hydrated `config.WS_PATH`. (2) The `WS_PROTOCOL` precedence is
parenthesised — `process.env.WS_PROTOCOL || (locationIsHttps() ? 'wss:' : 'ws:')`
— so a falsy env value falls through to the scheme derived from the page instead
of forcing `wss:`. (3) `frontend/vite.config.ts`'s `define` no longer blanks
`process.env`; it injects the actually-set values (empty otherwise), so the
documented `process.env.*` overrides (`PROTOCOL`, `BACKEND`, `PORT`, …) are live
again. Verified: `npm run build` emits `dist/index.html` and the app hydrates the
shared config; `node scripts/gen-config.mjs --check` reports up to date.
Evidence (rebuild): `frontend/src/config.ts:31-44`,
`frontend/src/model/api.js` (`socketURL`), `frontend/vite.config.ts` (`define`),
`frontend/src/generated/app-config.ts`.

## DEV-15 — Playlist names are a single global namespace, not per-user

A rebuild team will reasonably assume each user owns a **private** playlist
namespace — "my playlist `Chill`" and "your playlist `Chill`" coexist. The observed
store does **not** work that way: `playlists` is **keyed on `name`** (with
`user_id` merely a column), `playlist_tracks` keys on
`(playlist_name, track_spotify_id)`, and `manual_playlist_owners` maps one
`name_key` to one owner. So a playlist name is **globally unique across all users**,
and a second user cannot create a playlist whose name another user already holds.
The rename path says so outright: `409 A playlist with that name already exists`.
**Deviation:** the ownership/sharing model (`manual_playlist_owners`,
`playlist_shares`) *reads* as per-name collaboration, but the key makes it
per-server uniqueness — two users silently collide. Compounded by `DEV-02`, a
Subsonic client's `createPlaylist` that loses the race answers **HTTP 200** with an
in-body **failed** status, so the client (e.g. Substreamer) reports **success**
while no playlist is created. Evidence: `data-contracts/01-library-store.md`
`DATA-01-2`; `schema/library_a.py:11-42`; `api-contracts/07-playlists.md` `API-09-08`
(`409`); `api-contracts/15-subsonic.md` `API-31-32`; `DEV-02`.

**Rebuild rule:** decide the isolation scope explicitly and document it. Either
keep global uniqueness (and make `createPlaylist`/rename answer a clear,
client-visible failure that app clients can distinguish from success) **or** move
to **per-user namespacing** — which is what the ownership model implies — by keying
on `(user_id, name)` and keeping `playlist_shares` for the genuinely-shared case.
Do not leave the two models mixed.

## DEV-16 — `public` playlist visibility is not honoured for other non-admin users

A playlist's `visibility` is `private` / `shared` / `public` and the owner can set
it (the web app exposes it; the contract lists the three states —
`api-contracts/07-playlists.md`, "Ownership and sharing"). **Observed (maintainer,
2026-12-24):** after setting a playlist **public**, a **second, non-admin user
signed in to the native web app cannot see it** — their playlist list shows only
their own. Only an **admin** sees everyone's (which does match the contract and is
correct — see the "checked and found consistent" note below). **Deviation:** a
`public` playlist is documented as visible beyond its owner, but it does not
surface to other ordinary users on the native surface. Combined with `RG-SUB-01` /
`RG-SUB-02` (the Subsonic bridge neither emits nor lists `public`), the `public`
state is effectively inert on **both** surfaces. Evidence (contract):
`api-contracts/07-playlists.md:62-65,91`, `api-contracts/13-mobile-api.md`
`API-20-10`; (Subsonic) `api-contracts/15-subsonic.md` `API-31-30` / `API-31-33`.

**Rebuild rule:** treat playlist visibility as **one authoritative store** shared by
the native API and the Subsonic bridge. A playlist set `public` MUST appear in every
signed-in user's playlist list (native **and** `getPlaylists`); `shared` MUST
appear only for its named users; `private` only for the owner; an **admin** sees
all. A visibility change on either surface MUST be reflected on the other.

## DEV-17 — Playlist listings omit `owner`, so a sharee is offered delete

Substreamer (and OpenSubsonic clients generally) decide whether a playlist is
editable — including a **delete** action — from the playlist's **`owner`** field,
compared with the signed-in username; a **missing** `owner` is treated as "mine"
(literally `playlist?.owner == null || owner === username` → `canEdit`).
**Observed (maintainer, 2026-12-24):** when a playlist is shared to another user
from the Downtify web app, the **sharee CAN see it in Substreamer** (so explicit
`shared` propagation works) — but Substreamer also offers them **delete**, because
the bridge's `getPlaylists` / `getPlaylist` do not convey ownership. **Deviation:**
the contract keeps `deletePlaylist` owner-only (`API-31-34`) and lets only an
owner/editor change tracks (`api-contracts/07-playlists.md:59`), yet the listing
carries no `owner`, so a non-owner is invited to act — and if the server does not
also reject, could delete a playlist that is not theirs. The spec is itself loose
here: `15-subsonic.md:49` says an owner **or editor** may "delete", while
`API-31-34` says owner only. Evidence:
`substreamer/src/screens/playlist-detail.tsx:266-270,452,680`;
`api-contracts/15-subsonic.md` `API-31-30`/`API-31-31`/`API-31-34` (line 49 vs
253); `api-contracts/07-playlists.md:59`.

**Rebuild rule:** (1) every `getPlaylists` / `getPlaylist` entry MUST emit `owner`
(the owner's username, matching the `u` username) so a client can tell it is not
the owner; (2) `deletePlaylist` and `updatePlaylist` MUST be **owner-only**
server-side and answer the in-body **failed** status otherwise — a sharee MUST NOT
be able to delete. Decide explicitly whether editors may delete (the native API
says no: `API-09-20` is owner-only).

**Refinement (maintainer, 2026-12-24) — a sharee's "delete" is a *leave*, not a
destroy.** Rather than only answering `failed`, the bridge SHOULD treat a
`deletePlaylist` from a **non-owner** as a self-scoped **leave / unfollow**: drop
the playlist from that caller's `shared_with_me` set only, leaving the owner's
playlist — and every other sharee's copy — intact. This matches
`authorization-model/04-per-user-isolation-and-quotas.md:82-88` (`SEC-AUTH-10d`:
listings carry `owner_id`, `mine`, `followed`, `shared_with_me`, `can_edit_tracks`).
The Subsonic wire has no "unfollow" method, so `deletePlaylist` is the only signal a
sharee can send, and the client expects the item to disappear from *their* list — a
hard `failed` would leave them stuck with it. The leave MUST be **attributable and
not silent**: record an activity entry (`security-requirements/05-redaction-audit-and-logging.md:93-100`,
`SEC-12f` — `kind`/`user_id`/`username`/`summary`/`detail`) so the owner can see
**which** user removed it. Label it a *share removal*, never "deleted by X"; it is
not a deletion. A leave MUST NOT blacklist the user — the owner may re-share later.
Surfacing "who left" is a **Downtify-native** behaviour (web/PWA + the `/api/v1`
follow/unfollow); a Subsonic client shows only that the playlist is gone, not who
left. Editor delete is resolved the same way: an editor may edit tracks if granted,
but leaving is still a leave, not a destroy.

## DEV-18 — A sharee's leave rewrites `public` into an enumerated `shared` list

**Observed (maintainer, 2026-12-24):** the owner set a playlist to **`public`** (so
all users see it; 9 other users plus the owner). When **one** of those users removed
the playlist on their side, Downtify did **not** treat it as a per-user opt-out — it
**stopped treating the playlist as public** and rewrote it as a `shared` list naming
the **other eight** users. **Deviation:** `public` is a property of the playlist
(visible to *everyone*, including users created later), while a leave is a property
of the user; the spec already models the correct per-user opt-out.
`api-contracts/13-mobile-api.md:182-184` (`API-20-…` listing) shows public playlists
as "followed, plus — unless *Show public playlists* is off — the rest", and
`API-20-13`/`API-20-14` **follow / unfollow** a public playlist idempotently without
touching its visibility. A **non-owner must not change visibility at all**:
`api-contracts/07-playlists.md` `API-09-13` (`PUT /api/library/playlists/visibility`)
is **owner-only**. Enumerating membership also **freezes** it — a user added later
would never see a playlist the owner still calls public. Evidence:
`downtify/web/routes/mobile.py:172-229,541-570`;
`downtify/web/routes/playlists.py:679-788`.

**Rebuild rule:** a leave — however triggered (`DELETE /playlists/follow`, a Subsonic
`deletePlaylist`, or the *Show public playlists* opt-out) — MUST be recorded **per
user** and MUST leave the owner's `visibility` **unchanged**; a `public` playlist
stays `public`, and its membership is **never** materialised into a `shared_with`
list. Only the owner may change `visibility`/`shared_with`/`editors`. Combined with
`DEV-17`: the leaver stops seeing it (self-scoped), the owner keeps `public`, and
the owner's activity trail names the leaver.

## DEV-19 — CI is manual-only in the rebuild; coverage runs locally

**Observed (upstream):** the Python project gates every push and pull request with
the Test workflow (`CICD-01`) and publishes the image on a *published release*
(`CICD-13`). Evidence: `.github/workflows/test.yml:1`, `.github/workflows/build.yml:3-5`.

**Deviation (project decision, 2026-12-24):** the rebuild does **not** activate
automatic test CI. The everyday test/coverage run is **local** (`./scripts/check.sh`
on the maintainer's Mac). GitHub Actions is used **only** through two hand-triggered
workflows (`workflow_dispatch`), never `push` / `pull_request` / `release`:
- `.github/workflows/test-coverage.yml` — the **final** coverage gate (the quality
  gate, then Rust `cargo llvm-cov` + Web `vitest --coverage`).
- `.github/workflows/docker-image.yml` — the multi-arch image build/publish to the
  **GitHub Container Registry** (`ghcr.io/<owner>/<repo>`).

**Rebuild rule — deliberate, tracked departure:** a rebuild MUST NOT wire the test
suite to `push`/`pull_request`, and MUST NOT trigger the image build on a release
event; the final coverage run and the image build are **manual triggers only**.
The image MUST build for `linux/amd64` **and** `linux/arm64` — the arm64 variant is
the primary target (aarch64, UGREEN NAS DH4300). Evidence:
`.github/workflows/test-coverage.yml`, `.github/workflows/docker-image.yml`,
`Dockerfile`.

## DEV-20 — The settings route works over the raw settings map, not a merged one

**Observed (upstream):** `POST /api/settings/update` runs over
`app_state.settings`, which the app's start-up already merged over
`DEFAULT_SETTINGS` and clamped (`downtify/web/app.py` boot →
`services/settings.py:load_settings`), so every key the loop iterates is
present and in range before the request arrives. It also threads the new
settings into live objects: it re-reads the download concurrency into
`downloader`, re-refreshes the maintenance slot pool (`maintenance_slots.refresh`),
rebuilds the `download_semaphore` / `maintenance_semaphore`, and, when library
paths moved, calls `invalidate_library_paths_cache`, `unmap_removed_extra_folders`,
`normalize_lyrics_location` and `bind_lrc_resolver`. Evidence:
`downtify/web/routes/settings.py:233-573`, `downtify/services/settings.py`.

**Deviation (reconstruction):** `crates/downtify-server/src/routes/settings.rs`
reads and writes `AppState.settings` (a `downtify-core::settings::Settings` over
the raw file map — `Settings::load` reads the file only, no defaults merge / no
clamp). Consequences the rebuild accepts:
- The per-key loop is driven by `settings_service::default_settings()` and only
  touches keys the payload names, so a request over a default-less file still
  works, but a key absent from both the file and the payload is not back-filled
  by this route (the boot `load_settings` merge has no caller yet).
- There is no live `downloader` object to thread: the Rust `DownloadRunner`
  reads `Settings` on each pick-up, so a concurrency change lands on the next
  download with no per-request push.
- `SlotPool` rebuilds itself from the live settings, so no semaphore rebuild or
  `maintenance_slots.refresh` is needed; the parallel-limit side-effects only
  nudge slskd (`reset_slskd_parallelism`).
- The library-path housekeeping (`invalidate_library_paths_cache`,
  `unmap_removed_extra_folders`, `normalize_lyrics_location`, `bind_lrc_resolver`)
  has no Rust counterpart at this route; extra folders are re-derived from the
  settings on each scan.
- `DELETE /api/cookies` cannot surface the Python `OSError → 500`
  (`"Could not remove the file: …"`): `CookiesStore::delete() -> bool`, so a
  failed unlink is reported as the store's ordinary status, not a 500.

**Rebuild rule:** keep the route over `Settings::load`'s raw map; do **not** add
a per-request defaults-merge or a live-downloader push here without porting the
boot `load_settings` merge and a `DownloadRunner` settings handle first. The
error shapes, the change bookkeeping (`settings_changed` activity, names only)
and the `music_policy_changed` hub frame match Python.

## DEV-21 — The download policy serialises with an in-process mutex, not row locks

**Observed (upstream):** `downtify/downloads/policy.py` keeps one connection and
guards a find-or-create with an exclusive write section — `BEGIN IMMEDIATE` on
SQLite, a `pg_advisory_xact_lock(hashtext('download_policy'))` plus
`SELECT … FOR UPDATE` on PostgreSQL (`_begin_write` / `_row_lock`) — and holds
the in-flight attempt set in a `threading.RLock`. `str.casefold()` folds the
keys. The route (`downtify/web/routes/download_policy.py`) answers
`503 {code: 'monitor_unavailable'}` when `state.monitor_db` is absent. Evidence:
`downtify/downloads/policy.py:1-312`, `downtify/web/routes/download_policy.py`.

**Deviation (reconstruction):** `crates/downtify-monitor/src/download_policy.rs`
runs each statement on a pooled connection and serialises the same find-or-create
with an in-process `tokio::sync::Mutex`, keeping the active set in memory (as
Python does). Consequences the rebuild accepts:
- A **second process** writing the same monitor database concurrently is not
  covered — a self-hosted install runs one server.
- Keys fold with `str::to_lowercase()` rather than `casefold()` (the same choice
  `downtify-library`'s `fold_text` makes); the two agree on every input these
  keys carry.
- The monitor store always exists in Rust, so the route never answers
  `503 monitor_unavailable`.
- A body that fails the `Track` bounds (`name` required 1..500, `duration` a
  float in `0..=86400`, `artists` ≤ 20 strings, the string `max_length`s) answers
  `422 {"detail": "…"}` (a single message) rather than FastAPI's list-shaped
  `detail`. The coded refusals keep their exact shapes: `403 admin_required`,
  `422 identity_uncertain`, `409 attempt_still_stopping`, `404 item_not_found`.
- The enforcement wrapper (`crates/downtify-server/src/downloader.rs`) checks the
  policy at `begin`, once more before the fetch, and once more at the publish
  boundary — Python also runs `cancel_check` on every yt-dlp progress tick, but
  the Rust progress `Report` callback is synchronous and cannot await a
  checkpoint, so there is no mid-transfer abort. The exclusion is still honoured
  before the file is filed, and the `finish` bookkeeping (the `try/finally`) is
  identical. Python's own checks are throttled to 2 s, so a suppression landing
  within 2 s of the last check is missed in both.

**Rebuild rule:** the store's semantics (identity resolution, the cumulative
attempt-time budget, the `identity_uncertain` refusal, manual suppress/resume)
match Python; keep them. Do **not** reintroduce `503 monitor_unavailable`
without an optional monitor store, and do not widen the serialising gate to a
cross-process lock without a real second-writer requirement.

## DEV-22 — The external trash worker takes `--data-dir`, not per-store file paths

**Observed (upstream):** `downtify/library/trash_worker.py` runs the bounded
filesystem worker on its own. On SQLite it requires `--database` and
`--auth-database` **files**, opens the auth database through a **read-only**
SQLite URI (`?mode=ro`) and rechecks each user's `role` inside the worker pass;
on PostgreSQL both flags are ignored and the stores come from `--data-dir`
(default `DATABASE_DIR` or `/data`) with the recheck in a `READ ONLY`
transaction. `--limit` clamps to `1..20`; the summary is
`{processed, succeeded, failed}`. Evidence:
`downtify/library/trash_worker.py:35-171`.

**Deviation (reconstruction):** the workspace keeps **one file per store group
under `DATABASE_DIR`** (DATA-00), so `crates/downtify-cli/src/main.rs`
(`TrashWorker`) takes a single `--data-dir` for both backends and derives the
library (`downtify_library.db`) and auth (`downtify_auth.db`) files from it; the
SQLite files must already exist (`required_database_unavailable`, mirroring the
Python guard) so a misconfiguration never creates an empty library. Consequences
the rebuild accepts:
- `--database` / `--auth-database` are not offered; the mount the operator
  allowlists is the data directory, not two individual files.
- The auth store is opened through the pooled `Db`, which is **read-write**,
  not the read-only URI/transaction Python uses. The worker only ever reads
  (`SELECT id FROM users WHERE role = 'admin'`), so the behavior matches; a
  read-only pool is a possible later tightening.
- The admin set is read **once per pass** (as the embedded worker already does in
  `routes::trash::admin_ids`) rather than queried per user mid-pass. For one
  bounded pass the two agree.
- `required_database_unavailable` is reported as a `stderr` error with a
  non-zero exit (Python prints the bare string and `SystemExit`s); the
  user-facing result and the summary JSON are unchanged.
Guarded by `crates/downtify-cli/tests/trash_worker.rs` (a mirror of
`tests/test_trash_worker_unittest.py`).

**Rebuild rule:** keep the worker's observable contract (one pass, `--limit`
`1..20`, the `{processed, succeeded, failed}` JSON on stdout, nothing moved when
the requesting account is no longer an admin). If a per-file `--database`
interface is ever required, add it rather than replacing `--data-dir`.

## DEV-23 — The embedded trash worker does not wait for the library upgrade

**Observed (upstream):** `downtify/web/routes/trash.py:run_worker_pass` returns
`[]` and moves nothing while the library upgrade is running
(`state.upgrade_runner.status()['state'] == 'running'`), so a pass never rewrites
a file the upgrade is rewriting. Evidence: `tests/test_trash_embedded.py::
test_embedded_worker_waits_for_the_library_upgrade`.

**Deviation (reconstruction):** the library upgrade runner is **not ported**
yet (`downtify/upgrade/runner.py`; the deferred work is recorded as `UP-09`),
so `crates/downtify-server/src/routes/trash.rs:held_back` notes the missing
runner and lets a pass proceed — it only holds back the work ids whose file is
playing. Consequence: the embedded worker may move a file while an upgrade is
running, which cannot happen in the Python build. Guard this when the upgrade
runner lands (`held_back` should return `None` while it is running).

**Rebuild rule:** restore the "hold every operation back while the upgrade runs"
behavior together with the upgrade-runner port; do not add a separate flag.

## DEV-24 — The PostgreSQL trash test variants have no Rust harness

**Observed (upstream):** `tests/pg/test_library_trash_pg.py` and
`tests/pg/test_trash_worker_pg.py` re-run the trash store and worker against a
real PostgreSQL database, gated on `TEST_DATABASE_URL` with a per-test
`create schema` / `drop schema`. They pin the PostgreSQL-only branches: the
`make_authorizer(Database)` path, `test_postgres_main_ignores_file_args`,
`test_postgres_main_without_file_args`, and the SQLite-only
`test_sqlite_main_still_requires_file_args`.

**Deviation (reconstruction):** the workspace has **no PostgreSQL test harness**
(no `TEST_DATABASE_URL` / `#[ignore]`-style gate anywhere in `crates/`), so the
`tests/pg/` variants are not mirrored. The **SQLite** halves that are shared with
the non-pg suites *are* covered: `the_admin_set_holds_the_admins_only`
(`crates/downtify-cli/src/main.rs`) pins the admin recheck over a real SQLite
auth file, and `crates/downtify-library/src/trash.rs` runs the whole store over
SQLite. The backend-specific trash branches that only a live PostgreSQL can
exercise stay unverified until a PG test harness exists.

**Rebuild rule:** when a PostgreSQL test harness is introduced, port the
`tests/pg/test_*.py` trash variants 1:1; keep the store dialect-agnostic (the
`is_postgres()` guard in `crates/downtify-library/src/trash.rs`) so both backends
behave the same.

## DEV-25 — The AcoustID library-upgrade cases wait on the upgrade runner

**Observed (upstream):** `tests/test_acoustid.py` drives the **library upgrade**
with the AcoustID category (`tests/test_acoustid.py::_library` + the seven cases
after it: `test_acoustid_categories_are_a_run_of_their_own`,
`test_looking_up_by_sound_writes_nothing`,
`test_a_confirmed_file_gets_only_its_isrc`,
`test_anything_less_than_sure_leaves_the_file_alone`,
`test_nothing_is_asked_while_acoustid_is_off`,
`test_a_refused_key_fails_the_track_and_writes_nothing`,
`test_a_look_up_scan_never_turns_into_a_writing_run`): the runner queues the
`CATEGORY_ACOUSTID` work, skips it while the setting is off, and writes a
confirmed ISRC into a verified working copy (a lookup-only scan writes nothing).

**Deviation (reconstruction):** the library upgrade runner is **not ported**
yet (`downtify/upgrade/runner.py`; the deferred work is recorded as `UP-09`) —
the same missing piece that leaves `DEV-23` open — so those seven
library-upgrade cases have no Rust counterpart. What *is* mirrored is everything
below the runner: the whole `acoustid` module
(`crates/downtify-library/src/acoustid.rs`: key store, fingerprinter, pacing,
`judge`/`identify`/`status`/`check_key`) and the settings routes
(`crates/downtify-server/src/routes/acoustid.rs`). The `identify` →
`judge` → ISRC path the upgrade runner would call is covered directly, so only
the runner-orchestration assertions stay unverified.

**Rebuild rule:** when the upgrade runner lands (`UP-09`), add the AcoustID
category wrapper and port the seven cases 1:1; keep the runner calling
`acoustid::identify`/`status` exactly as the web routes do.

## DEV-26 — Storage quotas: no "not ready" guards, and the Doctor hook waits for the Doctor slice

**Observed (upstream):** `downtify/web/routes/storage_quota.py` reaches its
services through `_quotas()` / `_users()`, which raise an `HTTPException(500,
"Quotas are not ready")` / `(500, "Sign-in is not ready")` when the quota store
or the user table is missing (the app boots them lazily). The five ops are
otherwise thin reads/writes. Separately, the quota is *enforced* elsewhere:
`downtify/services/quota.py::storage_quota_refusal` is called from
`services/downloads.py` before a download starts (raising
`QuotaExceededError`, surfaced as HTTP `507` via
`QUOTA_STATUS_CODE`), and `ensure_storage_quota` is called from the download,
Subsonic and Doctor routes.

**Deviation (reconstruction):** two things.

1. `crates/downtify-server/src/routes/storage_quota.rs` has **no** `500`
   "not ready" paths. The Rust `StorageQuotas` store is built once in
   `AppState` (`Stores::new` + `ensure_schemas`, `StoreGroup::Library`), so it is
   always present; the handlers read it directly instead of through an accessor
   that can fail. `tests/test_storage_quota.py`'s `/me`-without-a-user case is
   mirrored as `401`, which is what an absent principal means in the Rust auth
   middleware.
2. The **enforcement** half is ported. `crate::quota::ensure_storage_quota`
   (the `507`, `ApiError::InsufficientStorage`) guards every download handler
   (`routes/downloads.rs`: `download_url`, `download_batch`, `download_csv`,
   `download_album`), the music-video save
   (`routes/music_video.rs::download_music_video`) and the Subsonic "download
   online" (`routes/subsonic.rs::download_online`, mapped to the Subsonic
   `GENERIC` error like `_respond`'s `HTTPException` map). The queue refuses a
   job that runs out of space *while it waited* through the `QuotaGuard` trait
   (`downtify-download/src/queue.rs`), implemented by `StoreQuotaGuard`
   (`crate::quota`): `SEC-AUTH-11a` — a quota is enforced when asked for **and**
   when it starts. The one **remaining** call site is the Doctor
   `albums_download` (`web/routes/doctor.py:2662`), which waits for the Doctor
   routes themselves to be ported (they are not yet).

**Rebuild rule:** when the Doctor routes land, call `ensure_storage_quota` in
`albums_download` before queueing, exactly where the Python does. The refusal
cases from `tests/test_storage_quota.py` (`test_no_quota_never_refuses`,
`test_default_quota_refuses_who_is_out_of_space`,
`test_ensure_storage_quota_answers_507`,
`test_a_queued_download_is_refused_when_it_starts`, and the `storage_quota_refusal`
half of `test_own_quota_beats_the_default`) are mirrored in
`crate::quota::tests` and `downtify-download/src/queue.rs::tests`. Keep the
management routes free of the not-ready guards: the store is always present in
the Rust build.

## DEV-27 — The usage report has no `user_folders`, and its JSON keys are ordered

**Observed (upstream):** `downtify/services/usage.py::usage_library_inputs`
threads `user_folders` from `downtify/services/user_folder_service.py::folders()`
into `library.usage.usage_report(...)` so the *Working copies* / leftover scan
also walks a user's own extra folders. The route
(`downtify/web/routes/library_usage.py`) returns the report as a plain `dict`, so
its keys keep **insertion order** (`days`, `library`, `by_provider`, `working`,
`disk`, `snapshot`, `music_videos`) in the JSON body.

**Deviation (reconstruction):** two things the rebuild accepts.
1. `user_folder_service` has **no Rust port yet**, so
   `crates/downtify-server/src/routes/library.rs::usage_context` passes
   `user_folders = &[]` to `usage_report`. Consequence: a user's own extra
   folders are not counted as working-copy sources until that service lands.
   Everything else (library totals, per-provider totals, the in-place slskd
   split, the disk figures, the snapshot day, the music-video totals) matches.
2. The workspace root `serde_json` is built **without** `preserve_order`, so a
   `serde_json::Map` serialises its keys **alphabetically** (`by_provider`,
   `days`, `disk`, `library`, `music_videos`, `snapshot`, `working`) rather than
   in Python's insertion order. Every key and value is identical; only the
   order differs, which no consumer reads positionally.

**Rebuild rule:** port `user_folder_service` and pass its folders through
`usage_context` when it lands; if a byte-for-byte body ever matters, enable
`serde_json`'s `preserve_order` and build the map in the Python order, but keep
the current values.

## DEV-28 — Export diagnostics: unported facts stand in for the Python values

**Observed (upstream):** `downtify/core/diagnostics.py::collect_system` fills
its `## System` section from the running Python process — the pinned `yt-dlp`
version, `platform.platform()`/`platform.machine()`, the cgroup/`memory.py`
reading, and the Python runtime version. The route
(`downtify/web/routes/diagnostics.py`) also threads in
`maintenance_routes.song_count()` (songs in the library) and the notification
dispatcher's config (`notifications_routes.dispatcher.cfg`) as the report's
`## Notifications` section.

**Deviation (reconstruction):** `crates/downtify-core/src/diagnostics.rs` and
`crates/downtify-server/src/routes/diagnostics.rs` port the report exactly, but
four facts cannot be read yet and stand in for the Python value:
1. `yt-dlp`, `Python` and `Memory` are `'unknown'` — the pinned yt-dlp version,
   a Python runtime and the cgroup memory reader are not ported.
2. `System` and `Architecture` report `std::env::consts::OS` / `::ARCH` (the OS
   and CPU the binary was built for) instead of `platform.platform()` /
   `platform.machine()`.
3. `Songs in library` is `'unknown'`: the maintenance counter
   (`maintenance.py::song_count`, which returns `None` before its first count)
   has no Rust port, so `None` is passed — the same value Python shows early on.
4. `## Notifications` is an empty `{}`: the notification dispatcher that owned
   it is not ported.

Everything else matches: `Downtify`, `ffmpeg` (`ffmpeg -version` first line),
`In Docker`, the two disk figures (`statvfs`), `Running for` (the process start
marker), the features list, the settings/notifications scrubbing, the
environment allow-list, the log tail across the rotated file, and the three
secret-removal passes.

**Rebuild rule:** fill each `'unknown'` (and the empty notifications map) when
its source lands — the yt-dlp pin, the memory reader (since ported, in
`downtify-core` `memory`; the report does not read it yet), the song counter and
the notifications dispatcher — leaving the report's shape untouched.

## DEV-29 — `memory.trim()` has no Python garbage collector

**Observed (upstream):** `downtify/maintenance/memory.py::trim` frees memory
back to the OS in two steps: `gc.collect()` (run Python's cyclic garbage
collector) and then `ctypes.CDLL('libc.so.6').malloc_trim(0)` (ask glibc to
return free arena memory), swallowing an `OSError`/`AttributeError` off glibc.

**Deviation (reconstruction):** `crates/downtify-core/src/memory.rs::trim`
keeps only the second step, and only where it exists: it declares `malloc_trim`
and calls it under `#[cfg(all(target_env = "gnu", target_os = "linux"))]`, so it
is a no-op on musl and on macOS. Rust has no cyclic GC and no `gc.collect()`
equivalent, so the first step has nothing to do here. The visible contract —
"free what can be freed, never raise" — is unchanged; on a glibc/Linux host the
behaviour matches the Python original.

**Rebuild rule:** none required. If a future allocator exposes an explicit
collect, call it before `malloc_trim`; keep `trim` infallible.

## DEV-30 — The SUB/WAVE radio relay drops the Python client's teardown knobs

**Observed (upstream):** `downtify/radio_routes.py` proxies a SUB/WAVE station
with `httpx`: `_settings_path` derives the settings file from
`state.settings_path` (`<data>/settings.json`); each call builds an
`AsyncClient(base_url=station)`, `trust_env=False`, `Timeout(8, connect=3)`; and
`radio_stream` returns a `StreamingResponse` whose
`background=BackgroundTask(client.aclose)` closes the client once the body ends.

**Deviation (reconstruction):** `crates/downtify-server/src/routes/radio.rs`
keeps every observable behaviour (the same eight routes, the same status codes,
the same `X-Downtify-Radio` write guard, the same `transition_wait_ms`), but the
transport can only be spelled four different ways:

- the settings file is `<data>/subwave-radio-settings.json` directly, because the
  Rust `AppState` has no `settings_path` field (the merged settings never live in
  a file the app tracks by path);
- `reqwest` has no `base_url`, so the station origin is prefixed onto each
  request path rather than baked into the client;
- `trust_env=False` is `ClientBuilder::no_proxy()` — the one environment knob
  `reqwest` would otherwise read — and `Timeout(8, connect=3)` is an 8 s total /
  3 s connect budget;
- `BackgroundTask(client.aclose)` has no counterpart: dropping the response body
  (which happens when the client disconnects) releases `reqwest`'s pooled
  connection, so the upstream stream is not held open past the request.

`transition_wait_ms` also reimplements Python's `round` as round-half-to-even,
because Rust's `f64::round` rounds halves away from zero and would disagree on an
exact `.5`.

**Rebuild rule:** treat the settings-file path and the transport as
implementation detail; preserve the routes, the guard header, the refusal
messages and the pending-profile semantics.

## DEV-31 — The star-rating route's state file and shutdown cancellation

**Observed (upstream):** `downtify/web/routes/navidrome_ratings.py` keeps its
`navidrome_ratings.json` in `_data_dir()` — `Path(state.settings_path).parent`
when the state carries one, else `/data`. The walk runs as an `asyncio` task
named `navidrome-ratings`; a `POST /cancel` sets the job's `cancel` flag and the
worker reports `stopped`, while a process shutdown raises `asyncio.CancelledError`
inside the task and the route records the run as `interrupted` (so the next run
resumes). `_navidrome_message(exc)` returns the failure text with the `httpx`
exception's class name appended (`Could not reach Navidrome (ConnectError)`).

**Deviation (reconstruction):** `crates/downtify-server/src/routes/navidrome_ratings.rs`
keeps every observable behaviour (the same three routes, the same
`409 ratings_busy` / `400 navidrome_not_configured` / `403 admin_required`
refusals, the `409`-library-only refusal raised by the run itself, the same
`202`-while-waiting gate, the same `SAVE_EVERY=25` resume save):

- the state file is `<data>/navidrome_ratings.json` under
  `state.paths.database_dir`, because the Rust `AppState` has no `settings_path`
  field (the same substitution `DEV-30` records for the radio settings file);
- `_navidrome_message`'s `(ConnectError)` suffix is dropped: the Subsonic client
  folds transport and unreadable failures into single messages
  (`navidrome::UNREACHABLE_NAVIDROME` / `navidrome::UNREADABLE_NAVIDROME`, or
  `HTTP <n>`), so the text is the message alone (truncated to 160 chars, as
  Python does);
- Python's `ValueError` (an unreadable Subsonic body) is folded into a
  `SubsonicError` by the client, so it fails the job as `navidrome_failed` the
  same way (`ratings_failed` is left for an unexpected panic);
- Rust has no `asyncio.CancelledError`. `shutdown_signal()` calls
  `routes::navidrome_ratings::cancel_on_shutdown()`, which flips the running
  job's `cancel` flag (best effort) so the worker stops promptly and the finished
  run is marked `interrupted`; the process may still exit before the worker
  notices, in which case the run is left `stopped` and the saved resume point
  still carries the next run forward.

**Rebuild rule:** treat the state-file path and the shutdown mechanics as
implementation detail; preserve the routes, the refusals, the resume/`last_run`
state file shape and the `202`-while-waiting behaviour.

## DEV-32 — The Maintenance page's section counts and per-kind refusals

**Observed (upstream):** `downtify/web/routes/maintenance.py`'s `_view` fills a
`sections` map whose headers show a count. `_library_upgrade_count` reads the
upgrade runner (`state.upgrade_runner`), `_youtube_upgrade_count` the YouTube
upgrade store, `_low_bitrate_count` the low-bitrate route's last report, and
`_doctor_count` the Doctor route's last result; each answer is `None` ("not
scanned yet" / "not known") when its store is empty, and `_safe_count` maps a
raised error to `None`. The `ai-helper` section reads the Doctor's AI helper
(whether it is on, whether it waits, whether the Doctor is busy, its staleness).
`POST /start/{kind}` refuses a kind whose own job is already running
(`doctor_*` consults the Doctor job, `loudness` the loudness scan,
`artist_art_sharpen` the sharpen job, `ratings` its own run, `cover_upgrade`
its own check).

**Deviation (reconstruction):** `crates/downtify-server/src/routes/maintenance.rs`
keeps the page, every route, the `202`-while-waiting gate, the `503 Starting up`
`_require`, the `422` body validation and the `can_start` set; but the Rust
`AppState` has **no `upgrade_runner`, no `youtube_upgrade` store, no
`low_bitrate` route and no `doctor` route** yet, and the Doctor AI helper is not
ported:

- `library_upgrade_count` / `youtube_upgrade_count` / `low_bitrate_count` /
  `doctor_count` each answer `None`, so the four section headers show `null` —
  exactly what Python answers when its store is empty;
- the `ai-helper` section answers `{"running": false, "waiting": 0,
  "doctor_busy": false, "stale": []}` (off);
- the per-kind refusals for `doctor_*`, `loudness` and `artist_art_sharpen` are
  no-ops (there is no running job to refuse on). The kinds still take their
  turn through the coordinator, and a kind whose job is not registered refuses
  with its `CannotRebuild` message. `ratings` and `cover_upgrade` reuse the
  already-ported `navidrome_ratings::refuse_now` and `covers::refuse_if_running`
  and behave as Python does.

**Rebuild rule:** treat the four counts, the `ai-helper` section and the
`doctor_*`/`loudness`/`artist_art_sharpen` refusals as deferred until their own
route modules land; preserve the page shape, the six routes, the gate, the
`422`/`404`/`409` answers and the `startable` set.

## DEV-33 — The backup engine's directory fsync is Unix-only

**Observed (upstream):** `downtify/core/backup.py`'s `write_backup` commits a new
backup with a write→fsync→read-back→rename dance and then calls `_fsync_dir`
(`os.open(folder, os.O_RDONLY)` + `os.fsync`) so the `rename` itself survives a
crash. `_NAME` is `IsoFormat('seconds')` (`downtify-backup-YYYYmmdd-HHMMSS.json.gz`)
and the gzip container is written with `GzipFile(filename=name, mtime=0)`. A
second backup inside the same second recurses with `now + timedelta(seconds=1)`.

**Deviation (reconstruction):** `crates/downtify-core/src/backup.rs` keeps the
whole dance (the `.partial` temp, the read-back compare, the `rename`, the same-
second `+1` bump, the failure path that removes the partial and deletes nothing)
and the gzip `filename`/`mtime(0)` pairing (`GzBuilder::new().filename(name)
.mtime(0)`); but the directory fsync is gated `#[cfg(unix)]` (a `File::open
(folder).sync_all()`), so on a non-Unix target it is a no-op. This repository
ships for the Docker/Linux target, where the behaviour is identical.

**Rebuild rule:** keep the directory fsync on Unix; treat its absence elsewhere
as benign (the read-back compare already proves the file was written before the
rename).

## DEV-34 — The backups route's folder, readiness guards and async listing

**Observed (upstream):** `downtify/web/routes/backups.py` keeps its backups in
`Path(state.settings_path).parent / 'backups'`, and `_folder_or_503` returns a
`503` "No data folder" when `state.settings_path` is `None`. Two more guards
return a `503` before any work: `state.downloader is None` ("Downloader not
ready") and `state.monitor_db is None` ("Monitor not ready"). The library and
watch listings it saves are read synchronously, and a restore posts the settings
through `update_settings_endpoint`.

**Deviation (reconstruction):** `crates/downtify-server/src/routes/backups.rs`
resolves the folder as `state.paths.database_dir.join("backups")` — the same
directory in every real deployment, since the settings file is always
`data_dir/settings.json` — so the "No data folder" branch collapses. The
`downloader`/`monitor_db` readiness guards have no counterpart: the Rust download
runner ([`DownloadQueue`]) and the monitor store always exist on `AppState`, so
they can never be `None`. The listing halves (`listing_for_request`,
`list_playlists`, `spotify_ids_by_filename`, `file_providers.lookup`) are `async`
here where Python's are blocking; the blocking filesystem halves
(`write_backup`/`list_backups`/`read`/`parse`/`missing_songs`) run off the
runtime on `tokio::task::spawn_blocking` (the `asyncio.to_thread` stand-in). A
restore applies its settings through [`settings_routes::apply_update`] (the Rust
`update_settings_endpoint`), which clamps and persists exactly as the settings
form does. `app_version` is `AppState::version`.

**Rebuild rule:** keep the folder at `data_dir/backups`; drop the three `503`
readiness guards (their subjects always exist); keep the filesystem work on
`spawn_blocking`.

## DEV-35 — The notifications route's data directory, bot view and sources

**Observed (upstream):** `downtify/web/routes/notifications.py` finds its data
directory as `Path(state.settings_path).parent` (else `/data`) and reads/writes
`notifications.json` there. `_view()` includes a `bot` key from
`discord_bot.DiscordBot.status()` — `{state, error, user, invite_url, commands}`
— and `setup()` registers eight task sources (`doctor, ratings, wanted, upgrade,
loudness, low_bitrate, youtube_upgrade, covers`) on the dispatcher plus
`bot.apply` as a config hook.

**Deviation (reconstruction):** `crates/downtify-server/src/routes/notifications.rs`
resolves the settings file as `state.paths.database_dir.join("notifications.json")`
— the same directory in every real deployment, since the settings file is always
`data_dir/settings.json` (the `DEV-34` situation). The Discord bot
(`discord_bot.py`) is not ported yet, so `_view`'s `bot` key reports the off state
(`state: "off"`, empty `error`/`user`/`invite_url`) with the command names — the
exact shape Python answers while the bot is off, which is the default for a
webhook-only or disabled Discord channel. The task sources belong to the Doctor,
Library-upgrade, low-bitrate and YouTube-upgrade route modules, which are not
ported yet, so no source is registered and the page's task list stays empty (the
coordinator still reads the dispatcher, so this is consistent); the `answer`
helpers behind the Discord commands come with those modules. The two refusals
that carry text use a new `ApiError::CodedMessage` variant so the body keeps the
exact Python shape `{"detail": {"code": …, "message": …}}`.

**Rebuild rule:** keep the settings file at `data_dir/notifications.json`; report
the bot's off state until `discord_bot.py` lands; register the task sources only
once their route modules exist.

## DEV-36 — Complete-album: sequential edition reads and the reduced library context

**Observed (upstream):** `downtify/library/album_completion.py` reads Deezer's
editions in a thread pool — `_deezer_editions` (`:264`) wraps the per-id reads in
`ThreadPoolExecutor(max_workers=len(ids))` and `pool.map` — so the (up to
`CANDIDATES_MAX = 5`) album reads run concurrently. The route
(`downtify/web/routes/library.py:300`) calls `app_state.library_context()`, the
full context: the download root plus the slskd source folder, the extra library
folders and the hidden rules.

**Deviation (reconstruction):** `crates/downtify-library/src/album_completion.rs`
runs the same reads sequentially (each is one throttled request anyway, and
`pool.map` preserves order, so the result is identical — only the latency
differs). The route
(`crates/downtify-server/src/routes/library.rs`) builds its context with
`LibraryContext::new(state.paths.download_dir)` — the download root only, the
established convention every other catalogue route in this crate uses (`albums`,
`artists`, `summary`, `lookup`, `usage`), not Python's full `library_context()`.
So an album that lives only in an slskd copy or an extra folder is reported `404`
"not in your library" here. The album-editions engine and store are otherwise
faithful: the `Lookup` dataclass becomes a trait (same injection seam), the
600 s in-process cache and its `_CACHE_MAX = 256` bound are preserved, and the
`album_editions` store's base64+zlib wire format, constants and 30/7-day windows
match `album_editions.py`.

**Rebuild rule:** keep the edition-read result (order + which editions) exact;
sequential vs parallel is a latency choice only. Use whatever library context the
other catalogue routes use, so "in your library" means the same thing across the
API.

## DEV-37 — Compilation marks: duration tolerance and unsupported containers

**Observed (upstream):** `downtify/tagging/compilation.py` rewrites an album's
tracks to mark it a various-artists compilation by hand. Three details matter in
the reconstruction:

1. `retag_file` (`:254`) verifies the rewritten copy with its own
   `_DURATION_TOLERANCE_SECONDS = 1.0` (`:53`).
2. `write_album_artist_tags` raises `CompilationError('Unsupported format: …')`
   (`:234`) for a file no writer handles, so the track lands in `failed`.
3. The route marks an album so the album's **later downloads** carry the same
   tags: `CompilationMarks.override_for` is consumed by the downloader's
   `album_override` hook.

**Deviation (reconstruction):**

1. `crates/downtify-library/src/compilation.rs` reuses the shared
   `crate::upgrade::verify_replacement`, whose tolerance is
   `DURATION_TOLERANCE_SECONDS = 2.0`. Both catch only a truncated or corrupted
   copy (a tag write never touches audio), so every real failure still fails.
2. `downtify_tagging::tags::write_album_artist_tags` leaves an unsupported
   container unchanged instead of raising, so such a track is reported in
   `changed` rather than `failed`. No library audio file is an unsupported
   container.
3. The `album_override` downloader hook **is now ported**
   (`crates/downtify-server/src/downloader.rs`: `DownloadRunner::with_compilation_marks`
   + `apply_album_override`, wired in `state.rs`), applied at the top of the job
   body before the skip check so both the destination path and the tags use the
   mark, mirroring Python's `_with_album_override` after enrichment. No deviation
   remains here.

**Rebuild rule:** the mark/unmark result (the album artist and flag on every
track, and the remembered mark) must match exactly, and a later download of the
same album must be tagged with the mark — the downloader reads
`CompilationMarks::override_for` before it names or tags the file.

## DEV-38 — Container image and release workflow: Rust runtime tools and cache

**Observed (upstream):** the legacy `Dockerfile` is a multi-stage build whose
final `python:3.15-alpine` runtime carries ffmpeg/ffprobe (`mwader/static-ffmpeg`),
Deno (`denoland/deno:alpine`, copied together with its `/usr/local/lib/glibc`
shim), the Python app and the SPA, started under `tini -g -- ./entrypoint.sh`.
`.github/workflows/build.yml` publishes on `release: [published]` to DockerHub +
GHCR as `linux/amd64,linux/arm64` with a four-tag scheme and OCI annotations, and
**no** Buildx cache.

**Deviation (reconstruction), `Dockerfile` + `.github/workflows/docker-image.yml`:**

1. The runtime base is `debian:bookworm-slim`, not `python:3.15-alpine` — there is
   no Python in the image; the server is the compiled `downtify-cli` (stable/LLVM
   toolchain, not Cranelift). The "no build toolchain ships" property and the
   single-image shape are kept, and the port is still never baked in.
2. Deno comes from the binary-only `denoland/deno:bin`
   (`COPY --from=deno-bin /deno /usr/local/bin/deno`), a standard glibc build that
   runs directly on the Debian runtime. `ytdlp_deno.rs`'s `use_image_glibc` looks
   for `/usr/local/lib/glibc` (an Alpine path), so it is correctly **not**
   triggered here; the updater can still install a newer Deno under `<data>/deno`.
3. `yt-dlp` is added as the standalone release binary (arch-matched `yt-dlp_linux`
   / `yt-dlp_linux_aarch64`) at `/usr/local/bin/yt-dlp`, because the Rust download
   driver, the ytmusic search and the stream resolver all shell out to it —
   upstream carried yt-dlp only as a Python package.
4. No `entrypoint.sh`, privilege drop or `su-exec` user management: the image runs
   `tini -g -- downtify-cli web --host 0.0.0.0` directly and runs as root (upstream
   declared `su-exec` but its shipped entrypoint never invoked it — dormant; see
   `deployment-architecture/01-container-image.md` `Q-01`).
5. The `HEALTHCHECK` inlines the upstream `healthcheck.sh` logic — it honours
   `DOWNTIFY_HEALTHCHECK`, then reads `DOWNTIFY_PORT` / `/tmp/downtify.port` / 8000
   — instead of shipping the script, and uses `curl` rather than busybox `wget`.
6. The workflow adds a Buildx layer cache (`type=gha`) — upstream had none —
   because the Rust release build is long. Everything else mirrors upstream: the
   `release: [published]` trigger, `fetch-depth: 0`, the version-from-tags step,
   QEMU + Buildx, the two registries, the four-tag scheme and the OCI annotations.

**Rebuild rule:** the image stays one immutable artifact that carries the SPA and
the external tools the download path needs (ffmpeg/ffprobe, Deno, yt-dlp) under an
init as PID 1, with the port resolved at run time; a published release still yields
the same multi-arch, multi-registry, four-tag publication.

## DEV-39 — The library maintenance tools: the in-place upgrade, the video list and the lyrics offset

**Observed (upstream):** `downtify/web/routes/library_tools.py` (1345 lines) serves,
under the library-only guard alone (no admin dependency), the in-place Library
upgrade (`GET /api/library/upgrade`, `…/jobs`, `POST …/scan|start|pause|resume|cancel`)
over `downtify/upgrade/runner.py`'s `LibraryUpgradeRunner`, the music-video look-up list
(`GET …/music-videos`, `POST …/music-videos/discard`) over the `music_videos` store, and
the time-synced lyrics shift (`POST /api/library/lyrics/offset`). It also declares
`replace/*` (DeeMix/slskd audio replacement, the `hand_replaced` store), `loudness/*`
(the loudness analyser) and `song-details/*`. `_register_kinds()` registers the
`upgrade_scan`/`upgrade_run` maintenance kinds at import. Neighbouring helpers this port
also unblocked: `trash.ensure_idle`'s `library_task_active` refusal,
`settings._set_library_only`'s upgrade-busy refusal, and
`downloads.global_queue_status`'s paused-upgrade track count.

**Deviation (reconstruction), `crates/downtify-server/src/routes/library_tools.rs` + wiring:**

1. The `replace/*`, `loudness/*` and `song-details/*` routes are **not ported** — there is
   no `audio_replace` engine, no `hand_replaced` store, no loudness analyser and no
   `song_details` module. Their paths stay in `library_only.rs`
   (`REMOTE_PREFIXES`/`REMOTE_ACTIONS`) so the guard still refuses them while the mode is
   on, exactly as it refuses the Python routes it cannot serve.
   `POST /api/library/compilation` is served by `routes/library.rs` (not duplicated here).
2. The runner's injected branches are `None`: `audio_replacement`, `hand_replaced`,
   `download_sources`, `by_sound`, `add_replaygain`, `look_up_video` and `save_video`.
   `LyricsCache` has no Rust implementation and there is no `replaygain.rs`, so the two
   ReplayGain `PathPredicate`s are `None` and those categories report themselves
   unavailable, as Python does when a branch is absent.
3. `spotify_id_for` is a **synchronous** `Arc<dyn Fn(&str) -> String>` in the engine but
   `TrackIndex::spotify_id_for_filename` is async, so the closure bridges with
   `block_in_place` / a fresh runtime — the same bridge the sync `Start`s use, because
   `gate::run`'s default `on_loop` path calls the start on the async worker thread.
4. `library_context_from_state` has no `playlist_catalog`; the metadata cache the routes
   pass is `Some(state.metadata_cache)` now that the cache exists.
5. `GET …/jobs`' `limit` is **clamped** to `1..=1000` rather than answering `422` out of
   range (a FastAPI `Query(ge=, le=)` bound the port does not thread through the extractor).
6. A `500`-class store failure inside a start has no `StartError` shape, so it is reported
   as a `409` refusal carrying the error's sentence (`start_refusal`), where Python raises a
   `500` only for an uncaught non-`RuntimeError`.
7. Rust's `shift_track_lyrics` does not shift an ID3 `SYLT` frame (Python's does); it
   rewrites the `.lrc` sidecar and the unsynced tags only.
8. The three neighbouring helpers read the runner's **live `busy` flag** where Python reads
   its status text: `trash.ensure_idle` (`library_task_active`),
   `settings._set_library_only`, and `downloads.global_queue_status`'s `active += 1` /
   `state = "pausing"` while paused. `library_only.Policy`'s own `_active` counter stays
   unmodelled (no in-flight counter).
9. `maintenance.section_counts`'s `library-upgrade` count stays `null`: the count is on the
   async runner status, which the sync section counts cannot reach.

**Rebuild rule:** under the library-only guard alone, an admin or a signed-in user can scan
then run an in-place upgrade whose kinds take their turn through the coordinator and survive
a restart; the music-video list discards a selection by name (or `all`) and the lyrics offset
moves a signed-in user's time-synced lyrics; every refusal keeps the exact detail string
(`A library upgrade is already running`, `Name the songs in "files", or send "all": true`,
`offset_ms must be a non-zero whole number of milliseconds, at most 60000`,
`This song has no time-synced lyrics`, `File not found`).

## Doc-vs-code items that were checked and found consistent

Recorded so the rebuild team does not chase them:

- The sign-in requirement and `DOWNTIFY_DISABLE_AUTH` behavior are documented
  consistently with the code. Evidence:
  `docs/getting-started/environment-variables.md:53`, `downtify/web/app.py:598-609`.
- The database file list and WAL/PostgreSQL behavior in `docs/database.md` match
  the observed store layout. Evidence: `docs/database.md`, `data-contracts.md`.
- An **admin** sees every playlist (own + all users'), as the contract's "own
  unless admin" expects; a maintainer confirmed this works (2026-12-24). Evidence:
  `api-contracts/07-playlists.md:91`, `api-contracts/15-subsonic.md` `API-31-30`.
- Explicit **sharing** works across surfaces: a playlist shared to a named user
  from the web app **does** appear for that user in a Subsonic client; a maintainer
  confirmed this in Substreamer (2026-12-24). Evidence:
  `api-contracts/07-playlists.md:62-65`.

## Unknowns

- **Security headers / CSRF protection** claimed or implied in docs vs. what is
  actually emitted was **not fully traced** (see `security-requirements.md`
  SEC-18). Marked **unknown**.
- **`docs/api-reference.md` completeness** — whether every documented method is
  implemented and every implemented route documented was not exhaustively diffed
  (the file was too large to read whole; the route surface was extracted
  separately). Marked **unknown**.

## Upstream issue tracker — defects not to reproduce

Triaged from the Python project's public tracker
(`https://github.com/henriquesebastiao/downtify`) on **2026-12-24**. Windows-only
and docs-only reports were dropped (maintainer rule). "Rust exposure" is what this
rebuild (`crates/`, `frontend/`) was found to do.

| ID | Upstream | Defect | Rust exposure (2026-12-24) |
|----|----------|--------|----------------------------|
| `UP-01` | #902 (open) | A path component over 255 **bytes** (a "Zalgo" album name: 228 chars / 448 bytes) makes the `Artist/Album/` folder fail with `Errno 36 Filename too long`, on every retry. | **Fixed.** `crates/downtify-core/src/naming.rs` `sanitize_file_name` now cuts each component to `MAX_COMPONENT_BYTES` (255) at a `char` boundary, drops a combining mark left without its base character, and trims a trailing space or dot; the full name still reaches the tags. Guarded by `a_long_component_is_cut_to_the_byte_cap`, `the_cut_lands_on_a_char_boundary`, `a_dangling_combining_mark_is_dropped`. |
| `UP-02` | #854 (open), #709 (closed) | Files already in the library are not linked into a tracked playlist; "Wanted" and "Download missing" disagree on whether a track is held. | **Fixed.** `MonitorEngine::split_new_tracks` (`crates/downtify-server/src/monitor_engine.rs`) links a new track the library already holds as `OUTCOME_LINKED` when *Overwrite existing files* is off: by its Spotify id in the track index (`library_file_for`, which forgets a dead entry), else as the same song under another id (`same_song_in_library`, indexing the file under the new id — the `#573` fix). The same-song matcher is `crates/downtify-library/src/songs.rs` (`song_key` + length within 3 s; `(Album Version)` / `(From "…")` folded away). Guarded by `an_index_hit_on_an_existing_file_is_linked`, `an_index_hit_whose_file_is_gone_is_forgotten`, `a_same_song_under_another_id_is_linked_and_indexed`, `a_same_song_whose_file_is_gone_is_not_linked`. |
| `UP-03` | #692 (closed) | Deleting a playlist deletes its audio files, **including files shared with other playlists**. | **Fixed.** `routes::playlists::delete_named` drops the store row and the sidecar M3U and never unlinks the audio — a delete is metadata-only. Guarded by `deleting_a_playlist_keeps_its_audio`. |
| `UP-04` | #777 (closed) | Unliking a song leaves a stale entry when it is the **only** song in the liked playlist. | **Fixed.** `LikedTracks::unlike` deletes the row unconditionally and `routes::likes::sync_liked_playlist` removes the emptied M3U; the playlist list is read live from the M3Us on every request (`routes::playlists::listing_rows`), so no cached listing can go stale. Guarded by `unliking_the_last_song_removes_the_liked_playlist_and_its_listing`. |
| `UP-05` | #691 (closed) | Every downloaded playlist shows a second, empty card once M3U generation is on. | **Fixed.** `routes::playlists::listing_rows` merges the M3U side and the store side by name into one card, and skips an empty downloaded playlist; there is one listing source. Guarded by `a_store_playlist_and_its_m3u_are_one_card`. |
| `UP-06` | #851 (closed) | Podcast episode/artwork fetch returns 403 because no `User-Agent` is sent. | **Already covered.** The shared `HttpClient` defaults a browser UA (`crates/downtify-sources/src/http.rs:223,130`). Keep this when the podcast download path is built. |
| `UP-07` | #829 (open) | A Deemix "Test connection" wrongly reports "Navidrome rejected the username or password". | **Fixed.** Deemix's login failure arrives as the check pair `auth` + `bad_credentials` — the same pair Navidrome reports — so the single locale key `auth_bad_credentials` was shown for both. `frontend/src/lib/connectionTest.js` now scopes the message to the source being tested: `SOURCE_KEYS.deemix` maps that pair to `deemix_bad_credentials`, `describeTest` takes a `source`, and `ConnectionTest.vue` passes `source: props.kind`; the `deemix_bad_credentials` message ("Deemix refused the login. Check the ARL file it reads from.") was added to all 14 locales. The Rust `check_deemix` already emits the right check shape. Guarded by `connectionTest.test.js` → "words a Deemix login failure as Deemix's, not Navidrome's". |
| `UP-08` | #761 (open), #767 & #696 (closed) | YouTube Music Premium: metadata lookups run as a **guest** (uploaded cookies ignored), Premium-only tracks vanish, downloads fail (GVS PO Token / stale yt-dlp JS solver). | **Code part fixed; the rest is ops.** `crates/downtify-sources/src/ytmusic_auth.rs` ports `downtify/sources/ytmusic_auth.py` — `auth_headers(path)` builds ytmusicapi's browser sign-in headers (`cookie` for YouTube hosts, broadest domain first; `x-goog-authuser: 0`; the `SAPISIDHASH 0_0` authorization placeholder) from a Netscape `cookies.txt`, requiring `__Secure-3PAPISID`, and `signed_in_as` reads the identity back. `InnerTubeSearch` signs every lookup in with `DOWNTIFY_COOKIES_FILE` (`new()`/`with_client()`/`with_auth_cookies`) and, on a `401`/`403`, asks again as a guest (`post_json_authed`). Guarded by 9 `ytmusic_auth` tests (no SAPISID, `#HttpOnly_`, expiry, narrowest-domain-wins, …) plus `a_client_is_a_guest_without_a_cookies_file`, `auth_cookies_sign_the_client_in`, `a_refusal_is_a_401_or_403`. The GVS PO-Token provider and yt-dlp currency remain dependency/ops work. |
| `UP-09` | #698, #710, #711, #662, #669, #795, #708, #570 (closed) | Watch/tag/format defects: "Original" format leaves files untagged and fails validation; an unreadable stream fails forever; a retried watch song is filed under "unknown" with no album; one recording saved under several titles; a cross-provider album downloaded twice; "new releases" repeats; sporadic "`cookies.txt` is not a Netscape format file". | Guard each when the matching watch/tag path is built. |
| `UP-10` | #688, #664 (closed) | Frontend: track context menu overflows the viewport; "Find similar" submit button missing from the DOM. | Frontend regression checks. |

**Ignored:** #760 (`Errno 28 No space left on device` — Windows 11 / WSL2, disk
full) and #830 (docs link, not functional).

**Tracker size (2026-12-24):** 9 open `bug` issues, 82 closed `bug` issues.
