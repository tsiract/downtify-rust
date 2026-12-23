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

## Doc-vs-code items that were checked and found consistent

Recorded so the rebuild team does not chase them:

- The sign-in requirement and `DOWNTIFY_DISABLE_AUTH` behavior are documented
  consistently with the code. Evidence:
  `docs/getting-started/environment-variables.md:53`, `downtify/web/app.py:598-609`.
- The database file list and WAL/PostgreSQL behavior in `docs/database.md` match
  the observed store layout. Evidence: `docs/database.md`, `data-contracts.md`.

## Unknowns

- **Security headers / CSRF protection** claimed or implied in docs vs. what is
  actually emitted was **not fully traced** (see `security-requirements.md`
  SEC-18). Marked **unknown**.
- **`docs/api-reference.md` completeness** — whether every documented method is
  implemented and every implemented route documented was not exhaustively diffed
  (the file was too large to read whole; the route surface was extracted
  separately). Marked **unknown**.
