# CI Pipeline and Quality Gates

> **Purpose.** Describe the quality gates that run on every change before it can
> reach a release. **Capability layer first:** what a change must pass
> (lint → backend tests on two database backends → frontend tests → coverage
> artifact → documentation build), and which of these block a merge versus merely
> advise. **Technology record:** the concrete GitHub Actions workflows, the
> Python/Node toolchain they install, and the artifacts they produce. Evidence:
> `.github/workflows/test.yml`, `docs.yml`, `codspeed.yml`, `codeflash.yaml`,
> `smokeshow.yml`, `pyproject.toml`.

## Scope

Covers the CI workflows that validate contributions and the documentation: the
Test workflow (backend + frontend), the Docs workflow, and the three advisory
workflows (Smokeshow, CodSpeed, Codeflash). It does **not** cover the
release-time image build (see `02-container-build-and-release.md`) or the bots
that label/triage issues (see `05-repository-automation.md`).

**Classification key:** `observed` (read from the workflow files), `configured`
(present in the repository but not executed here), `inferred` (derived from the
observed configuration), `unknown` (not determined). Every gate below is
`configured`; no run was observed.

## Body

### Capability layer

A change proposed as a pull request, or pushed to a branch, must be validated by
an automated pipeline that:
1. **Checks code style** and fails on any violation.
2. **Runs the backend test suite against SQLite** (the default store backend).
3. **Runs the same backend test suite against PostgreSQL**, against a real
   database service, so both persistence backends are exercised.
4. **Runs the frontend test suite** on a pinned Node toolchain with a locked
   dependency install.
5. **Produces a coverage report** that a separate, advisory step can publish.
6. Independently, **builds the documentation site** and fails on dead links or
   broken anchors before anything is published.
7. Optionally, **measures performance** and **optimizes hot code** on relevant
   changes, without blocking the release.

The pipeline MUST be able to run **without network access from the tests**: the
suite installs offline fakes and stubs HTTP so that no real Spotify/YouTube/
lyrics service is contacted. Evidence: `tests/conftest.py:21-131` (autouse
offline fixtures), `CONTRIBUTING.md:307`.

**Rebuild obligations (RFC-2119).** A rebuild MUST run the backend suite against
**both** SQLite and PostgreSQL before release; MUST run the linter and frontend
tests as gates; MUST publish the documentation only after a successful build
with link/anchor checking; and SHOULD emit a coverage artifact. The performance
and optimization steps MAY be dropped or replaced with equivalent signals.

### Technology record

All of the above is carried by **GitHub Actions**. Workflows live in
`.github/workflows/`. Evidence: `.github/workflows/`.

#### Test workflow (blocking)

- **Trigger:** every push and every pull request. Evidence: `.github/workflows/test.yml:1`.
- **Job `test` (name "Tests"):** runs on `ubuntu-latest`. Evidence: `.github/workflows/test.yml:6-8`.
- **Toolchain:** `astral-sh/setup-uv` (with cache keyed on `pyproject.toml`)
  then `actions/setup-python` at `python-version: '3.13'`; dependencies installed
  with `uv sync --all-extras --dev --frozen` (the `--frozen` byte-freezes the
  lockfile so an out-of-date lock fails the build). Evidence:
  `.github/workflows/test.yml:32-45`.
- **Lint gate:** `uv run --no-sync ruff check .` followed by
  `ruff check . --diff`. Evidence: `.github/workflows/test.yml:47-48`.
- **Backend tests — SQLite:** `uv run --no-sync pytest -x -s -v --cov=downtify`
  (no backend env var set, so the default SQLite path is used). Evidence:
  `.github/workflows/test.yml:50-51`.
- **Backend tests — PostgreSQL:** the same command with
  `TEST_DATABASE_URL: postgresql://postgres:postgres@localhost:5432/downtify_test`.
  A real `postgres:17` **service container** is declared with `POSTGRES_DB:
  downtify_test` and a `pg_isready` health check. Evidence:
  `.github/workflows/test.yml:10-22`, `.github/workflows/test.yml:53-56`.
  A rebuild MUST provide an equivalent PostgreSQL service and pass its URL
  through the same environment variable so the `tests/pg/` and
  `backend_db`-parametrized tests activate. Evidence: `tests/conftest.py:133-138`
  (`TEST_DATABASE_URL` gates the PG fixtures), `tests/conftest.py:172-177`
  (`backend_db` runs twice per backend).
- **Coverage artifact:** `coverage html` writes `htmlcov`, uploaded as the
  artifact named `coverage-html` via `actions/upload-artifact`.
  Evidence: `.github/workflows/test.yml:58-65`.
- **Job `frontend-test` (name "Frontend tests"):** separate job; sets
  `working-directory: frontend`, `actions/setup-node` at `node-version: '26'`
  with npm cache on `frontend/package-lock.json`, installs with `npm ci`, and
  runs `npm test` (Vitest). Evidence: `.github/workflows/test.yml:67-90`.
  `frontend/package.json` defines `test` as `vitest run`. Evidence:
  `frontend/package.json:10`.

#### Docs workflow (blocking for the site)

- **Trigger:** push to `master` **or** `main`. Evidence: `.github/workflows/docs.yml:3-6`.
- **Permissions:** `contents: read`, `pages: write`, `id-token: write`; a
  `pages` concurrency group with `cancel-in-progress: false`. Evidence:
  `.github/workflows/docs.yml:7-13`.
- **Build job:** `configure-pages`, `checkout` with full history (for "Last
  updated"), `setup-node` at Node `26` caching `docs/package-lock.json`, then
  `npm ci --prefix docs`, `npm test --prefix docs`, and `npm run build --prefix
  docs`. The build **fails on dead links and broken anchors** — the workflow
  comment states this, and the VitePress config throws on broken anchors at
  build end. Evidence: `.github/workflows/docs.yml:15-34`,
  `docs/.vitepress/config.mjs:515-519`.
- **Deploy job:** a separate job (deliberately split from build) that calls
  `actions/deploy-pages` into the `docs` GitHub environment. Evidence:
  `.github/workflows/docs.yml:38-45`.

#### Advisory workflows (non-blocking signals)

| Workflow | Trigger | What it does | Blocking? |
| --- | --- | --- | --- |
| Smokeshow | `workflow_run` after **Test** completes successfully | Downloads the `coverage-html` artifact and uploads it to Smokeshow, writing a coverage **status**; threshold `SMOKESHOW_GITHUB_COVERAGE_THRESHOLD=50` | Advisory (writes a status; does not gate by itself) |
| CodSpeed | push to `main`, every PR, `workflow_dispatch` | Runs `pytest tests/benchmarks --codspeed` under `CodSpeedHQ/action` in **simulation** mode, with OIDC (`id-token: write`) | Perf signal (could be made a check) |
| Codeflash | PR touching `downtify/**`, `workflow_dispatch` | Runs `codeflash` to propose optimizations; skipped when the actor is `codeflash-ai[bot]` | Bot (never blocks) |

Evidence: `.github/workflows/smokeshow.yml:1-36`,
`.github/workflows/codspeed.yml:1-45`, `.github/workflows/codeflash.yaml:1-39`.

Notes on the advisory workflows:
- Smokeshow only runs when the *Test* workflow's conclusion is `success`
  (`.github/workflows/smokeshow.yml:10`), and it uses `dawidd6/action-download-artifact`
  against `test.yml` at the triggering commit's head SHA with `allow_forks: true`
  (`.github/workflows/smokeshow.yml:23-27`). It parses the coverage percentage
  from the artifact and writes a commit/PR status under the `coverage` context.
- CodSpeed uses **OIDC** (`id-token: write` → `CodSpeedHQ/action`) rather than a
  stored token, and runs in `mode: simulation` (wall-clock-free simulation for
  reproducibility on shared runners). Evidence: `.github/workflows/codspeed.yml:12-14,41-45`.
- Codeflash reads `CODEFLASH_API_KEY` from secrets and only triggers when files
  under `downtify/**` change; a `concurrency` group with `cancel-in-progress: true`
  ensures only the latest PR push is optimized. Evidence:
  `.github/workflows/codeflash.yaml:3-13,20-23`.

#### `CICD` records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `CICD-01` | Backend validation runs on every push **and** pull request. | configured | `.github/workflows/test.yml:1` |
| `CICD-02` | Lint (Ruff `check` + `--diff`) is a gate of the Test workflow. | configured | `.github/workflows/test.yml:47-48` |
| `CICD-03` | The backend test suite is run against **SQLite** (default path). | configured | `.github/workflows/test.yml:50-51` |
| `CICD-04` | The backend test suite is run again against **PostgreSQL** via a `postgres:17` service and `TEST_DATABASE_URL`. | configured | `.github/workflows/test.yml:10-22,53-56` |
| `CICD-05` | CI installs Python 3.13 and deps with `uv sync --all-extras --dev --frozen` (lockfile-frozen). | configured | `.github/workflows/test.yml:39-45` |
| `CICD-06` | A coverage HTML report is produced and stored as the `coverage-html` artifact. | configured | `.github/workflows/test.yml:58-65` |
| `CICD-07` | A separate frontend job runs Vitest on Node 26 with `npm ci`. | configured | `.github/workflows/test.yml:67-90` |
| `CICD-08` | Smokeshow publishes an advisory coverage-percentage status with a 50% threshold after a successful Test run. | configured | `.github/workflows/smokeshow.yml:1-36` |
| `CICD-09` | CodSpeed runs the benchmark suite in simulation mode on `main`, PRs and dispatch (perf signal, OIDC). | configured | `.github/workflows/codspeed.yml:1-45` |
| `CICD-10` | Codeflash runs on PRs touching `downtify/**`, skipping its own bot commits (advisory optimizer). | configured | `.github/workflows/codeflash.yaml:1-39` |
| `CICD-11` | The Docs workflow builds VitePress on push to `master`/`main` (failing on dead links/anchors) and deploys to GitHub Pages. | configured | `.github/workflows/docs.yml:1-45`, `docs/.vitepress/config.mjs:515-519` |
| `CICD-12` | Tests are configured to run offline (network stubbed) so CI needs no external services beyond PostgreSQL. | observed | `tests/conftest.py:21-131` |

## Compatibility & deviations

- **Rebuild requirement:** `CICD-03` + `CICD-04` together are the core promise —
  a rebuild MUST verify both persistence backends in CI. Evidence:
  `.github/workflows/test.yml:50-56`.
- **`--frozen` matters:** the install step uses `--frozen`, so a rebuild MUST
  keep its dependency lockfile current or the pipeline fails. Evidence:
  `.github/workflows/test.yml:45`.
- **Python version mismatch (deviation):** CI Python is `3.13`; the runtime image
  is `python:3.15-alpine`. A rebuild SHOULD align these or document the gap.
  Evidence: `.github/workflows/test.yml:42`, `Dockerfile:28`.
- **Advisory vs required:** Smokeshow, CodSpeed and Codeflash do not *fail the
  build* by their configuration here; only the Test and Docs workflows fail runs.
  Whether branch-protection makes Them required is `unknown` (see index
  `Q-CICD-01`). Evidence: `.github/workflows/smokeshow.yml`, `codspeed.yml`,
  `codeflash.yaml`.
- **Ruff command is duplicated twice** (`ruff check .` then `ruff check . --diff`);
  the second run only prints a diff and does not change the exit status beyond
  the first. Evidence: `.github/workflows/test.yml:48`.
- **Coverage concurrency:** coverage is configured for `["thread","gevent"]`,
  matching the gevent dev dependency. Evidence: `pyproject.toml:39-40`,
  `pyproject.toml:29`.

## Open questions

- `Q-CICD-07` — Which of these workflows are **required** checks in branch
  protection, so that a red Test run actually blocks merge? Class: unknown.
- `Q-CICD-08` — Is the Smokeshow threshold (50) enforced as a merge blocker or
  only surfaced as a status? Class: unknown. Evidence: `.github/workflows/smokeshow.yml:32`.
- `Q-CICD-09` — Are `tests/benchmarks/` executed in the normal Test workflow, or
  only under CodSpeed? The normal run calls `pytest` with `testpaths=["tests"]`,
  which would include them, but the benchmark marker's effect under plain pytest
  was not executed. Class: inferred. Evidence: `pyproject.toml:35-37`,
  `.github/workflows/codspeed.yml:45`.
- `Q-CICD-10` — The `pytest-codspeed` plugin is a dev dependency; whether a plain
  `pytest` run errors without the CodSpeed runtime was not executed. Class:
  unknown. Evidence: `pyproject.toml:30`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `.github/workflows/test.yml:1` | push + PR trigger |
| `.github/workflows/test.yml:6-22` | jobs, runner, PostgreSQL service |
| `.github/workflows/test.yml:32-45` | uv/Python install, frozen sync |
| `.github/workflows/test.yml:47-56` | Ruff gate, SQLite + PostgreSQL pytest |
| `.github/workflows/test.yml:58-65` | coverage html + artifact |
| `.github/workflows/test.yml:67-90` | frontend Vitest job |
| `.github/workflows/docs.yml:1-45` | docs build + Pages deploy |
| `.github/workflows/smokeshow.yml:1-36` | advisory coverage status |
| `.github/workflows/codspeed.yml:1-45` | perf gate, simulation, OIDC |
| `.github/workflows/codeflash.yaml:1-39` | optimizer bot, filters |
| `tests/conftest.py:21-138` | offline fixtures, `TEST_DATABASE_URL`, PG/sqlite fixtures |
| `frontend/package.json:10` | Vitest `test` script |
| `docs/.vitepress/config.mjs:515-519` | build fails on broken anchors |
| `pyproject.toml:29-71` | dev deps, pytest/coverage/ruff config |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
