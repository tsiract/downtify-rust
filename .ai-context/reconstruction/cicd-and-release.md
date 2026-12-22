# CI/CD and Release

> **Purpose.** Document everything that happens *around* the product code:
> how contributions are gated before merge, how the deployable image is built
> and published, how the version and changelog are managed, what a developer
> runs locally, and how the repository automates itself. **Capability layer
> first** (what the build/release pipeline must *do*, in domain terms —
> triggers, gates, artifacts, approvals), then a **technology record** naming
> the concrete tools once (GitHub Actions, `uv`, Ruff, pytest, Vitest,
> CodSpeed, Docker Buildx, VitePress, Dependabot). Evidence: `.github/workflows/`,
> `Makefile`, `version.sh`, `pyproject.toml`, `Dockerfile`, `.github/dependabot.yml`.

## Scope

This is the stable **entry point** for the CI/CD-and-release topic. The topic
outgrew one readable document, so it is split into the numbered sub-documents
listed below (expansion rule used across this package). This index names the
sub-documents, the `CICD-*` records they define, and the pipeline shape at a
glance. Records are stable `CICD-*` ids defined **once** in the file named
below and never reused.

**In scope:** the CI quality gates and their artifacts; the release-triggered
container build and publication; version source-of-truth and bump procedure;
the changelog and release-highlights coupling; local developer tooling
(Makefile targets, formatters, test runners, benchmark runners, the
PostgreSQL helper targets); repository automation (Dependabot, CODEOWNERS,
labeler, stale, first-interaction, project automation, issue/discussion
templates, security policy).

**Out of scope (cross-linked, not duplicated):** the *contents* of the
container image (stages, runtime utilities, entrypoint, volumes, env surface —
those are `DEP-01`–`DEP-08` in `deployment-architecture/01-container-image.md`);
the runtime behaviour of the app; the performance numbers the benchmarks are
meant to protect (those belong to the still-unwritten
`non-functional-requirements.md`).

**Configured vs actual.** Every statement below describes what the repository
**configures** (workflow triggers, gates, jobs, artifacts). No workflow was
executed for this investigation; the repository's CI has not been run or
observed here. Where a statement would depend on a live run it is marked
`unknown`.

## Sub-documents

| File | Covers | `CICD-*` ids |
| --- | --- | --- |
| `cicd-and-release/01-ci-pipeline-and-quality-gates.md` | The full quality-gate pipeline: per-job triggers, services, backends, artifacts, the frontend test job, and required-vs-advisory classification | `CICD-01`–`CICD-12` |
| `cicd-and-release/02-container-build-and-release.md` | How the image is built and published: release trigger, multi-arch, registries, tag strategy, OCI annotations, secrets used | `CICD-13`–`CICD-20` |
| `cicd-and-release/03-versioning-and-changelog.md` | Version source-of-truth, the bump procedure and the files it changes, the changelog generator, release-highlights coupling, the `uv` upgrade policy | `CICD-21`–`CICD-26` |
| `cicd-and-release/04-developer-tooling.md` | Makefile target catalogue, local run/format/lint/test, docs dev+build, benchmark runners, the interactive playlist client, PostgreSQL helper targets and the destructive targets | `CICD-27`–`CICD-35` |
| `cicd-and-release/05-repository-automation.md` | Dependabot, CODEOWNERS, labeler (two-workflow split), stale, first-interaction, add-to-project, issue/discussion templates, SECURITY policy | `CICD-36`–`CICD-40` |

Stable-ID note: `CICD-*` denotes a **CI/CD or release record**. The registry of
these ids lives per file; this index only maps file → id range.

## Pipeline at a glance (configured)

```text
                      ┌──────────────────────── pull request / push ───────────────────────┐
                      │                                                                      │
  push / PR  ─────────┼─► Test workflow                                                       │
                      │     ├─ Lint (Ruff check)                       [blocking]            │
                      │     ├─ pytest  → SQLite                        [blocking]            │
                      │     ├─ pytest  → PostgreSQL (service, :5432)   [blocking]            │
                      │     ├─ coverage html → artifact `coverage-html`                       │
                      │     └─ Frontend: npm ci + Vitest               [blocking]            │
                      │                                                                      │
                      ├─► CodSpeed benchmarks (main + PR + dispatch)   [perf signal]        │
                      ├─► Codeflash optimize (PR touching downtify/**) [bot, advisory]       │
                      └─► Labeler trigger → Labeler (PR)               [labels only]        │
                      │                                                                      │
  Test completes ─────┼─► Smokeshow (coverage % status, threshold 50)   [advisory]           │
                      └──────────────────────────────────────────────────────────────────────┘

  push to master/main ──► Docs workflow ─ npm ci/test/build (VitePress) ─► GitHub Pages

  GitHub Release published ──► Build workflow ─ QEMU+Buildx ─► multi-arch image
                                                ─► Docker Hub + ghcr.io (4 tags or 1 prerelease tag)

  schedule (daily) ──► Stale;  monthly ──► Dependabot
```

**Rebuild obligations (RFC-2119).** A rebuild that wishes to preserve this
project's release guarantees MUST, before any release:
- run the backend test suite against **both** SQLite **and** PostgreSQL;
- run the linter and the frontend test suite;
- build the documentation site (failing on dead links/anchors) before publishing it.
It SHOULD gate merges on the Test workflow, produce a coverage artifact, and
publish a multi-architecture image to at least one registry. It MAY drop the
advisory bots (Smokeshow, CodSpeed, Codeflash) without changing the release
contract. Evidence: `.github/workflows/test.yml`, `.github/workflows/docs.yml`,
`.github/workflows/build.yml`.

## Compatibility & deviations

- **Rebuild requirement (contract):** the release-triggered build, the
  multi-arch image, and the two backend test runs are the load-bearing parts of
  this topic; the advisory bots are not. Evidence: `.github/workflows/build.yml:3-5`,
  `.github/workflows/build.yml:74`, `.github/workflows/test.yml:50-56`.
- **Documented ↔ configured deviation — Python version.** CI installs Python
  `3.13` in the Test and CodSpeed workflows and `3.10` in Smokeshow, while the
  shipped image is built on `python:3.15-alpine` and `pyproject.toml` allows
  `>=3.11,<3.15`. The CI Python is therefore **not** identical to the runtime
  Python. Evidence: `.github/workflows/test.yml:42`, `.github/workflows/smokeshow.yml:19`,
  `Dockerfile:28`, `pyproject.toml:6`.
- **Documented ↔ configured deviation — Node version.** CI sets up Node `26`
  (frontend and docs), matching the image's `node:26-alpine` frontend builder,
  while `CONTRIBUTING.md` lists a minimum of Node 20.x. Evidence:
  `.github/workflows/test.yml:82`, `Dockerfile:17`, `CONTRIBUTING.md:141`.
- **Documented ↔ configured deviation — branch names.** The Docs workflow runs
  on pushes to **both** `master` and `main`, but `CONTRIBUTING.md` describes all
  work targeting `main` only. Evidence: `.github/workflows/docs.yml:3-6`,
  `CONTRIBUTING.md:352`.
- **Version is duplicated across five files** (see `03`), so a rebuild MUST keep
  them in sync or derive them from one source. Evidence: `version.sh:51-81`.
- **`make version` has a shell-quoting caveat:** the target re-runs
  `ruff format .; ruff check . --fix` on the *whole tree* as part of the bump.
  Evidence: `Makefile:44-50`.

## Open questions

- `Q-CICD-01` — Which CI jobs are **required** branch-protection checks (versus
  merely configured to run)? The repository does not contain the branch-protection
  ruleset; only the workflow definitions are present. Class: unknown.
- `Q-CICD-02` — Whether the coverage gate (Smokeshow threshold 50) can block a
  merge is a repository-settings decision, not visible in the workflows; the
  workflow itself only writes a commit status. Class: unknown.
- `Q-CICD-03` — The `git describe --tags --always | cut -d'-' -f1` version
  derivation is configured, but its output on a tag such as `3.12.0-rc.1`
  (`3.12.0`) versus on an untagged `--always` SHA was not executed. Class:
  inferred. Evidence: `.github/workflows/build.yml:18`.
- `Q-CICD-04` — Whether `node:26-alpine` and `python:3.15-alpine` are published,
  pullable bases at the time of reading (i.e. whether the build would succeed)
  was not verified. Class: unknown. Evidence: `Dockerfile:17,28`.
- `Q-CICD-05` — The `ADD_TO_PROJECT_PAT`, `CODEFLASH_API_KEY`,
  `SMOKESHOW_AUTH_KEY`, `DOCKERHUB_USERNAME` and `DOCKERHUB_TOKEN` secrets are
  referenced by name; their provisioning is a repository setting, out of band.
  Class: unknown (names are evidence; values are not recorded).
- `Q-CICD-06` — `github_changelog_generator` (the `make changelog` tool) is
  invoked as a local CLI and is **not** pinned anywhere in the repository; the
  version used is unknown. Class: unknown. Evidence: `Makefile:35-36`.
- Per-sub-document questions live in each file as `Q-CICD-*`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `.github/workflows/test.yml:1-90` | push/PR triggers, Ruff, dual-backend pytest, coverage artifact, frontend job |
| `.github/workflows/build.yml:1-76` | release trigger, version, QEMU/Buildx, registries, tags, annotations, secrets |
| `.github/workflows/docs.yml:1-45` | master/main trigger, VitePress build, Pages deploy |
| `.github/workflows/codspeed.yml:1-45` | perf gate, simulation mode, OIDC |
| `.github/workflows/codeflash.yaml:1-39` | optimization bot, path filter, actor guard |
| `.github/workflows/smokeshow.yml:1-36` | coverage status, threshold 50, workflow_run wiring |
| `.github/workflows/add-to-project.yml:1-19` | issue/PR → project automation |
| `.github/workflows/labeler.yml`, `labeler-trigger.yml` | PR labeling split (fork-safe) |
| `.github/workflows/stale.yml`, `first-interaction.yml` | housekeeping + onboarding bots |
| `Makefile:1-99` | developer/build/DB target catalogue |
| `version.sh:1-98` | semver validation, file bump, release-highlights reminder |
| `pyproject.toml:1-71` | deps, dev group, pytest/coverage/ruff/codeflash config |
| `Dockerfile:1-104` | image base pins (cross-link to `DEP-*`) |
| `.github/dependabot.yml:1-39` | dependency-update ecosystems + schedule |
| `.github/CODEOWNERS:1` | default owner |
| `SECURITY.md:23-146` | supported versions, reporting, CI/test claims |
| `CONTRIBUTING.md:216-355` | local setup, standards, testing, branching/releases |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
