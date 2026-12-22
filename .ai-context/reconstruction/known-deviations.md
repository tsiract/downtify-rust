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
