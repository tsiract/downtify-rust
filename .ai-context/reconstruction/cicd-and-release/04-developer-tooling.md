# Developer Tooling

> **Purpose.** Record what a developer uses locally: the single command surface
> (the `Makefile`), how to run, format, lint and test the project, how to build
> the docs, how to run the benchmarks, the interactive API client, and the
> PostgreSQL helper targets — including the **destructive** ones. **Capability
> layer first:** the project must offer reproducible one-command workflows for
> running, checking and shipping, and for exercising both database backends.
> **Technology record:** `make`, `uv`, Ruff, pytest, Prettier, Vitest, VitePress,
> `docker compose`, and the helper scripts. Evidence: `Makefile`, `pyproject.toml`,
> `docs/package.json`, `.prettierrc.js`, `tests/`, `benchmarks/`, `tools/`.

## Scope

Covers the local developer workflows encoded in the `Makefile` and companion
scripts. It does not repeat the CI versions of the same checks (see
`01-ci-pipeline-and-quality-gates.md`) or the image build (see
`02-container-build-and-release.md`). The benchmark **numbers** belong to the
still-unwritten `non-functional-requirements.md` (see index `Q-*`); this document
only records how the runners are invoked.

## Body

### Capability layer

A developer must be able to, with one command each:
1. **Run** the backend (and, separately, the frontend dev server).
2. **Format and lint** all three languages (Python, frontend JS/Vue, docs).
3. **Test** everything (frontend unit tests, docs tests, backend tests with
   coverage).
4. **Build/run the docs** site locally and check translation coverage.
5. **Run the benchmarks** (both the committed CodSpeed benchmarks and the ad-hoc
   scale scripts).
6. **Exercise the mobile/playlist API interactively.**
7. **Bring up, migrate, inspect, back up and reset** the optional PostgreSQL
   service, without touching the SQLite data.

**Rebuild obligations (RFC-2119).** A rebuild MUST provide equivalents for the
run/format/lint/test/doc flows and for the PostgreSQL helper operations. It
MUST clearly mark the destructive operations (data-volume drop, downloads/data
wipe). It MAY reorganise the targets as long as the operations remain
discoverable.

### Technology record

#### The command surface (`Makefile`)

The `Makefile` is the single entry point. It defines `DOWNTIFY_VERSION := 3.16.1`
and `TARGET := henriquesebastiao/downtify`, and `all: build up`. Evidence:
`Makefile:1-6`.

| Target | Effect | Evidence |
| --- | --- | --- |
| `all` | `build` then `up` | `Makefile:6` |
| `build` | `docker buildx build . --no-cache` | `Makefile:8-9` |
| `clean` | deletes `*.mp3` under `downloads/` | `Makefile:11-12` |
| `up` | `docker compose up --build -d` | `Makefile:14-15` |
| `down` | `docker compose down` + `docker rmi downtify:latest` | `Makefile:17-19` |
| `run` | `uv run python main.py web` | `Makefile:21-22` |
| `format` | `ruff format .`, `ruff check . --fix`, `prettier --write frontend/src/. docs/.vitepress/.` | `Makefile:24-26` |
| `lint` | `prettier --check …`, `ruff check .`, `ruff check . --diff` | `Makefile:28-30` |
| `export` | `uv export --no-hashes --no-dev -o requirements.txt` | `Makefile:32-33` |
| `changelog` | `github_changelog_generator … -o CHANGELOG` | `Makefile:35-37` |
| `test` | Vitest (frontend) + Vitest (docs) + `pytest -x -s -v --cov=downtify` + `coverage html` | `Makefile:39-42` |
| `version` | bump (see `03`) | `Makefile:44-50` |
| `doc` | `npm install --prefix docs` + `npm run dev --prefix docs` | `Makefile:52-54` |
| `doc-build` | `npm ci --prefix docs` + `npm run build --prefix docs` | `Makefile:56-58` |
| `doc-i18n` | `npm run i18n --prefix docs -- status $(LOCALE)` | `Makefile:60-62` |
| `rm` | **destructive**: `sudo rm -rf docker/downloads/*` and `docker/data/*` | `Makefile:64-68` |
| `db-up` | `docker compose --profile postgres up -d --wait postgres` | `Makefile:70-72` |
| `db-migrate` | `db-up` then `main.py db-migrate --from-sqlite /data --to postgresql://…` | `Makefile:74-78` |
| `db-shell` | `docker compose exec postgres psql -U downtify downtify` | `Makefile:80-81` |
| `db-backup` | `pg_dump` → `docker/pg-backup-<timestamp>.sql` | `Makefile:83-85` |
| `db-reset` | **DANGER**: `docker compose --profile postgres down -v` (drops the `pgdata` volume) | `Makefile:87-89` |
| `update` | `uvx uv-bump` + `npm --prefix frontend update -S` + `uv export …` | `Makefile:91-94` |
| `%` | catch-all no-op (`@:`) | `Makefile:96-97` |

- The `.PHONY` list enumerates the targets **except `update`** (a small
  inconsistency). Evidence: `Makefile:99`.
- `db-migrate` is documented (in comments) to be run after `make down`; the
  SQLite files under `docker/data` are never modified by it; the operator then
  enables `DATABASE_URL` in `docker-compose.yml`. Evidence: `Makefile:74-76`.

#### Running locally

- **Backend:** `make run` = `uv run python main.py web`, serving on
  `DOWNTIFY_PORT` (default 8000). Evidence: `Makefile:21-22`, `CONTRIBUTING.md:181-186`.
- **Frontend dev:** `npm --prefix frontend run dev` (Vite, hot reload, proxies
  API calls to the backend). Evidence: `CONTRIBUTING.md:190-194`,
  `frontend/package.json:6`.
- **Docker:** `make up` / `make down`. Evidence: `Makefile:14-19`, `CONTRIBUTING.md:196-203`.
- Local prerequisites: Python (Docker pins 3.15), `uv`, Node 20+, npm, `ffmpeg`,
  `git`; `.python-version` pins the interpreter and `uv` picks it up.
  Evidence: `CONTRIBUTING.md:135-149`.

#### Formatting and linting

- **Python:** Ruff is the single source of truth. Config in `pyproject.toml`:
  `line-length = 79`, `quote-style = 'single'`, `preview = true`, lint rules
  `I, F, E, W, PL, PT`, with per-file ignores that MUST NOT be widened.
  Evidence: `pyproject.toml:45-64`, `CONTRIBUTING.md:222-231`.
- **Frontend/docs (JS/Vue):** Prettier with config in `.prettierrc.js` (no
  semicolons, single quotes, 2-space, `printWidth` 80). Evidence: `.prettierrc.js:1-11`,
  `CONTRIBUTING.md:239`.
- Local commands: `make format` then `make lint`; commit formatting with the code
  change, never as a separate "format" commit. Evidence: `Makefile:24-30`,
  `CONTRIBUTING.md:270-285`.

#### Testing locally

- `make test` runs Vitest for the frontend, Vitest for the docs, then pytest with
  coverage and `coverage html`. Evidence: `Makefile:39-42`.
- Vitest scripts: frontend `vitest run` (`frontend/package.json:10`); docs
  `vitest run --dir .vitepress/tests` (`docs/package.json:9`).
- Backend pytest config: `testpaths = ["tests"]`, `asyncio_mode = 'auto'`;
  coverage concurrency `["thread","gevent"]`. Evidence: `pyproject.toml:35-40`.
- Tests MUST run offline (stub HTTP with fixtures/`monkeypatch`); never call
  Spotify/YouTube/lrclib. Evidence: `CONTRIBUTING.md:307`, `tests/conftest.py:21-131`.
- There is **no `make test-pg`**: the PostgreSQL suite is exercised by setting
  `TEST_DATABASE_URL` (as CI does) and running pytest; without it the PG fixtures
  skip. Evidence: `tests/conftest.py:133-138`, `.github/workflows/test.yml:53-56`.

#### Docs toolchain

- Docs are a VitePress site under `docs/`. Scripts: `dev`, `build`, `preview`,
  `test`, `i18n`. Evidence: `docs/package.json:5-11`.
- `make doc` → dev server; `make doc-build` → `npm ci` + production build (fails
  on dead links and broken anchors). Evidence: `Makefile:52-58`,
  `CONTRIBUTING.md:205-212`.
- `make doc-i18n LOCALE=pt-BR` → translation coverage for one language
  (`npm run i18n -- status`). The docs build also emits `llms.txt` at build end.
  Evidence: `Makefile:60-62`, `docs/.vitepress/config.mjs:521-532`.
- The docs theme imports the app's design tokens/icons from `frontend/`; the Vite
  server is allowed to read the repo root. Evidence: `docs/.vitepress/config.mjs:509-513`.

#### Benchmark runners

Two distinct families exist:

1. **Committed CodSpeed benchmarks** under `tests/benchmarks/` — `pytest` tests
   marked `@pytest.mark.benchmark`, run in CI via
   `pytest tests/benchmarks --codspeed`. They build synthetic, offline inputs
   (external-library fold, M3U build/read). Evidence:
   `tests/benchmarks/test_bench_library.py:1-110`, `.github/workflows/codspeed.yml:45`.
2. **Ad-hoc scale scripts** under `benchmarks/` — run manually with `uv run`,
   synthetic-only, printing plain-text summaries; they never touch a user's
   library:
   - `benchmarks/catalog_fold.py` — compares `library.external` behaviour against
     a pinned baseline git ref. Evidence: `benchmarks/catalog_fold.py:1-29`.
   - `benchmarks/db_contention.py` — write-contention across stores on SQLite or a
     throwaway PostgreSQL schema. Evidence: `benchmarks/db_contention.py:1-25`.
   - `benchmarks/migrate_scale.py` — SQLite→PostgreSQL migration rehearsal with
     per-table counts/timings/memory; invoked e.g.
     `uv run --frozen python benchmarks/migrate_scale.py --tracks 100000 --database-url …`.
     Evidence: `benchmarks/migrate_scale.py:1-25`.

The performance claims these validate belong to `non-functional-requirements.md`
(index-listed as not-yet-investigated); this document records only the runners.

#### Interactive API client

- `tools/playlist_client.py` is a `cmd`-based interactive client for the mobile
  playlist API. Run `python tools/playlist_client.py [server-url]`; it prompts
  for a device token or a pairing code (a value starting with `dtfy_` is treated
  as a token, otherwise it is exchanged at `/api/auth/pair`). It offers `info`,
  `library`, `list`, `smoke`, `create`, `rename`, `add`, `remove`,
  `remove_entry`, `order`, `quit`. Evidence: `tools/playlist_client.py:1-221`.

#### PostgreSQL helper targets (optional profile)

- The PostgreSQL service is **opt-in** via the compose profile `postgres`. Evidence:
  `Makefile:70-72`.
- `make db-up` starts it with `--wait`; `make db-shell` opens `psql`; `make
  db-backup` dumps to a timestamped file under `docker/`; `make db-migrate`
  copies an existing SQLite install into the compose PostgreSQL (stop the app
  first). Evidence: `Makefile:70-85`.

#### Destructive operations (MUST be treated as dangerous)

- `make db-reset` runs `docker compose --profile postgres down -v`, which
  **deletes the PostgreSQL data volume** and all data in it. Evidence:
  `Makefile:87-89`.
- `make rm` runs `sudo rm -rf docker/downloads/*`, `docker/downloads/.*`,
  `docker/data/*`, `docker/data/.*` — **permanently wipes the downloads and data
  directories** (and uses `sudo`). Evidence: `Makefile:64-68`.
- `make clean` deletes `*.mp3` under `downloads/`. Evidence: `Makefile:11-12`.
  A rebuild MUST NOT hide the destructive nature of `db-reset`/`rm`.

#### `CICD` records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `CICD-27` | The `Makefile` is the single local command surface for build/run/check/test/DB operations. | observed | `Makefile:1-99` |
| `CICD-28` | Local backend run is `make run` (`uv run python main.py web`); frontend dev is Vite; container run is `make up`. | observed | `Makefile:14-22`, `CONTRIBUTING.md:181-203` |
| `CICD-29` | Formatting/linting locally is Ruff (Python) + Prettier (frontend/docs), via `make format` / `make lint`. | observed | `Makefile:24-30`, `.prettierrc.js:1-11` |
| `CICD-30` | `make test` runs frontend + docs Vitest and the backend pytest suite with coverage. | observed | `Makefile:39-42` |
| `CICD-31` | Docs dev/build/i18n are `make doc` / `make doc-build` / `make doc-i18n LOCALE=…` (VitePress). | observed | `Makefile:52-62`, `docs/package.json:5-11` |
| `CICD-32` | Benchmarks exist in two families: committed CodSpeed tests under `tests/benchmarks/` and manual scale scripts under `benchmarks/`. | observed | `tests/benchmarks/test_bench_library.py:1-110`, `benchmarks/*.py` |
| `CICD-33` | `tools/playlist_client.py` is an interactive client for the mobile playlist API. | observed | `tools/playlist_client.py:1-221` |
| `CICD-34` | PostgreSQL is opt-in; `db-up`/`db-migrate`/`db-shell`/`db-backup` manage the compose service without touching SQLite data. | observed | `Makefile:70-85` |
| `CICD-35` | `db-reset` and `rm` are destructive (volume drop; `sudo rm -rf` of downloads/data) and MUST be treated as data-destroying. | observed | `Makefile:64-68,87-89` |

## Compatibility & deviations

- **Rebuild requirement:** the run/format/lint/test/doc flows and the PostgreSQL
  helpers are the tooling contract; the destructive targets MUST stay clearly
  destructive. Evidence: `Makefile:1-99`.
- **Documented ↔ observed:** `CONTRIBUTING.md` shows `make test` as frontend
  Vitest + backend pytest; the actual target **also** runs the docs Vitest suite.
  Evidence: `Makefile:40-42`, `CONTRIBUTING.md:297-302`.
- **`.PHONY` omits `update`** (and is a single line), so an `update` file in the
  working tree could shadow the target. Evidence: `Makefile:99`.
- **`db-migrate` uses a hard-coded target schema/user** (`postgresql://downtify:${
  POSTGRES_PASSWORD:-downtify}@postgres:5432/downtify`), so the destination DB is
  fixed to the compose defaults. Evidence: `Makefile:78`.
- **`make clean`/`make rm` assume the compose layout** (`downloads/`,
  `docker/downloads`, `docker/data`); they do not resolve paths from the running
  configuration. Evidence: `Makefile:11-12,64-68`.
- **Prettier is invoked but not declared as a project dependency** in the root;
  the developer is expected to have it available (e.g. via npx or a global
  install). Class: inferred. Evidence: `Makefile:26,29`.

## Open questions

- `Q-CICD-19` — Is Prettier installed globally, via npx, or as a transitive
  dependency? It is not listed in `frontend/package.json` or `docs/package.json`
  dev dependencies, yet `make format`/`make lint` call it directly. Class:
  unknown. Evidence: `Makefile:26,29`, `frontend/package.json:23-30`.
- `Q-CICD-20` — `make db-migrate` depends on the app image's CLI
  (`main.py db-migrate`); whether the exact migration semantics are stable across
  versions belongs to the data-contracts topic. Class: inferred. Evidence:
  `Makefile:78`.
- `Q-CICD-21` — Are the `benchmarks/` scale scripts wired to any CI job, or run
  only by hand? They were not referenced by any workflow. Class: observed
  absence. Evidence: `benchmarks/`, `.github/workflows/`.
- `Q-CICD-22` — Whether `make rm` / `db-reset` require confirmation or are
  guarded by any prompt was not observed; they run unconditionally. Class:
  observed. Evidence: `Makefile:64-68,87-89`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `Makefile:1-99` | whole target catalogue |
| `Makefile:24-30` | format/lint |
| `Makefile:39-42` | test |
| `Makefile:52-62` | docs dev/build/i18n |
| `Makefile:64-89` | destructive + PostgreSQL helpers |
| `Makefile:91-94` | update |
| `.prettierrc.js:1-11` | Prettier config |
| `pyproject.toml:35-64` | pytest, coverage, Ruff config |
| `docs/package.json:5-11` | docs scripts |
| `frontend/package.json:5-11` | frontend scripts |
| `tests/benchmarks/test_bench_library.py:1-110` | committed CodSpeed benchmarks |
| `benchmarks/*.py` | manual scale scripts |
| `tools/playlist_client.py:1-221` | interactive API client |
| `tests/conftest.py:133-138` | `TEST_DATABASE_URL` gating |
| `CONTRIBUTING.md:135-309` | prerequisites, setup, standards, testing |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
