# Repository Automation

> **Purpose.** Record how the repository maintains itself and its community:
> dependency updates, ownership, pull-request labeling, stale/onboarding bots,
> project-board automation, issue and discussion templates, and the security
> policy. **Capability layer first:** the project must keep dependencies fresh,
> route changes to the right owner, label and triage contributions, and give
> first-time contributors a clear path and a private way to report security
> issues. **Technology record:** the concrete GitHub integrations (Dependabot,
> CODEOWNERS, `actions/labeler`, `actions/stale`, `actions/first-interaction`,
> `actions/add-to-project`, YAML issue/discussion forms). Evidence:
> `.github/dependabot.yml`, `.github/CODEOWNERS`, `.github/labeler.yml`,
> `.github/workflows/*`, `.github/ISSUE_TEMPLATE/*`, `.github/DISCUSSION_TEMPLATE/*`,
> `SECURITY.md`, `CONTRIBUTING.md`.

## Scope

Covers the automations that operate on the **repository** (issues, PRs,
dependencies, security reporting) rather than on the code artifact. It does not
cover the build/test/quality gates (see `01-ci-pipeline-and-quality-gates.md`)
except where an automation is implemented as a workflow (the labeler, and the
trigger/`workflow_run` pairs).

## Body

### Capability layer

The repository must:
1. **Keep dependencies current** across every ecosystem it uses, on a schedule.
2. **Declare ownership** so changes can be routed to a reviewer.
3. **Label pull requests** by the files they touch — including from forks.
4. **Keep the issue/PR queue clean** (mark and close stale items) and **welcome
   first-time contributors**.
5. **Add new issues/PRs to a project board** automatically.
6. **Guide reporters** via structured issue forms and discussion categories, with
   blank issues disabled.
7. **Provide a private security-reporting path** and a documented policy.

**Rebuild obligations (RFC-2119).** A rebuild SHOULD replicate the dependency-
update schedule, ownership, PR labeling and stale/onboarding automations to keep
the same maintenance properties. It MUST provide a private vulnerability-reporting
path and a security policy before it is promoted as production-ready. It MAY
choose different tooling (any bot that achieves the same effect). Evidence:
`.github/dependabot.yml`, `.github/CODEOWNERS`, `SECURITY.md`.

### Technology record

#### Dependency updates — Dependabot

- `version: 2`, four update ecosystems, all with `directory: "/"`:
  `github-actions`, `docker-compose`, `docker`, `uv`. Evidence:
  `.github/dependabot.yml:1-39`.
- Schedule for every ecosystem: `interval: "cron"`, `cronjob: "0 1 1 * *"`
  (first of each month, 01:00), `timezone: "America/Sao_Paulo"`. Evidence:
  `.github/dependabot.yml:5-8`.
- Each ecosystem assigns the maintainer `henriquesebastiao`. Evidence:
  `.github/dependabot.yml:9-10`.
- The `uv` ecosystem sets `exclude-paths: ["requirements.txt"]`, so the generated
  file is not updated directly (it is regenerated from `pyproject.toml`/lock;
  see `03`). Evidence: `.github/dependabot.yml:38-39`.
- `SECURITY.md` states Dependabot covers the Python dependencies (including
  `yt-dlp`), the Docker base image, and the GitHub Actions used in CI. Evidence:
  `SECURITY.md:143`.

#### Ownership — CODEOWNERS

- A single default rule `* @henriquesebastiao` assigns every path to one owner.
  Evidence: `.github/CODEOWNERS:1`.

#### Pull-request labeling — labeler (two-workflow split)

The labeler is deliberately split into two workflows so that labeling works for
**fork** pull requests after GitHub began blocking `pull_request_target` in public
repositories (workflow comment, dated 2026-12-02):

- **`labeler-trigger.yml`** runs under plain `pull_request`
  (`[opened, reopened, synchronize]`), declares `permissions: {}`, and does
  nothing but echo a message. It exists only to start the second workflow.
  Evidence: `.github/workflows/labeler-trigger.yml:1-19`.
- **`labeler.yml`** runs on `workflow_run` of "Labeler trigger" (completed),
  from the default branch with the repository token, requires
  `event == 'pull_request'` and `conclusion == 'success'`, looks the PR up by its
  head owner/branch and verifies it still points at the triggering SHA, then runs
  `actions/labeler@v7`. Nothing from the PR is checked out or executed.
  Evidence: `.github/workflows/labeler.yml:1-53`.
- **Label rules** (`.github/labeler.yml`) map changed files to labels:
  `backend` (`downtify/**`, `main.py`), `frontend` (`frontend/**` except i18n),
  `translation` (`frontend/src/i18n/**`, `docs/.vitepress/locales/**`, the
  per-language `docs/<locale>/**`), `download` (specific download/provider/
  spotify files), `monitor`, `lyrics`, `docker` (`Dockerfile`,
  `docker-compose.yml`, `entrypoint.sh`, `.dockerignore`, `docker/**`),
  `dependencies` (`pyproject.toml`, `requirements.txt`, `uv.lock`,
  `frontend/package*.json`, `frontend/yarn.lock`), `tests` (`tests/**`), `ci`
  (`.github/**`), `documentation` (`README.md`, `CHANGELOG`, `docs/**`).
  Evidence: `.github/labeler.yml:1-83`.

#### Queue hygiene — stale

- `stale.yml` runs on a **daily schedule** (`cron: '30 1 * * *'`), with
  `actions/stale@v11` and write permissions for actions/issues/pull-requests.
  Items with no activity for **60 days** are marked stale and closed **7 days**
  later unless updated. Evidence: `.github/workflows/stale.yml:1-18`.

#### Onboarding — first-interaction

- `first-interaction.yml` runs on `pull_request_target: [opened]` and
  `issues: [opened]`, with write permissions for issues/PRs, and uses
  `actions/first-interaction@v3` to post a long welcome message to first-time
  contributors. The workflow comment states it MUST never check out or execute PR
  code. Evidence: `.github/workflows/first-interaction.yml:1-112`.
- The greeting reiterates project rules the contributing docs also state:
  format/lint/test locally, don't hand-edit `requirements.txt`, don't widen the
  linter, don't bump the version, keep UI text in locale files, and route security
  reports privately. Evidence: `.github/workflows/first-interaction.yml:80-93`.

#### Project board — add-to-project

- `add-to-project.yml` runs on `issues: [opened, reopened, transferred]` and
  `pull_request_target: [opened, reopened]` (chosen so fork PRs also get the
  secret; the job never checks out PR code), and calls `actions/add-to-project@v2`
  with `project-url: https://github.com/users/henriquesebastiao/projects/24` and
  `secrets.ADD_TO_PROJECT_PAT`. Evidence: `.github/workflows/add-to-project.yml:1-19`.

#### Issue and discussion templates

- **Issue forms** (`.github/ISSUE_TEMPLATE/`): `bug_report.yml` (labels `bug`,
  `needs triage`; project `henriquesebastiao/24`), `feature_request.yml`
  (`enhancement`, `needs triage`), `question.yml` (`question`),
  `translation_request.yml` (`translation`, `i18n`). Each declares required
  fields and a checklist. Evidence: `.github/ISSUE_TEMPLATE/bug_report.yml:1-152`,
  `feature_request.yml:1-70`, `question.yml:1-69`, `translation_request.yml:1-88`.
- **`config.yml`** sets `blank_issues_enabled: false` and links to GitHub
  Discussions for anything that does not fit a template. Evidence:
  `.github/ISSUE_TEMPLATE/config.yml:1-5`.
- **Discussion categories** (`.github/DISCUSSION_TEMPLATE/`): `announcements`,
  `general`, `ideas`, `q-and-a`, `show-and-tell`, each an interactive form.
  Evidence: `.github/DISCUSSION_TEMPLATE/announcements.yml:1-11`,
  `general.yml:1-23`, `ideas.yml:1-51`, `q-and-a.yml:1-57`, `show-and-tell.yml:1-46`.

#### Security policy and funding

- `SECURITY.md` defines: only the **latest release** is supported; reporting via
  GitHub private vulnerability reporting (preferred) or email; acknowledgement
  within 3 business days, fix SLAs by severity; coordinated disclosure up to 90
  days; an explicit in/out-of-scope list (including **the release pipeline — the
  GitHub Actions workflows** as in scope); safe harbor; and the project's own
  controls (secret scanning with push protection, Dependabot, tests on every PR,
  credential masking in logs). Evidence: `SECURITY.md:23-146`.
- `FUNDING.yml` declares GitHub Sponsors and Buy Me a Coffee for the maintainer.
  Evidence: `.github/FUNDING.yml:1-2`.
- `CODE_OF_CONDUCT.md` exists and is referenced by `CONTRIBUTING.md` and
  `SECURITY.md` (including an "how the maintainer uses AI" section). Evidence:
  `CONTRIBUTING.md:30-33`, `SECURITY.md:146`.

#### `CICD` records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `CICD-36` | Dependabot updates four ecosystems (github-actions, docker-compose, docker, uv) monthly, assigning the maintainer, excluding `requirements.txt` from the `uv` ecosystem. | observed | `.github/dependabot.yml:1-39` |
| `CICD-37` | `CODEOWNERS` assigns every path to `@henriquesebastiao`. | observed | `.github/CODEOWNERS:1` |
| `CICD-38` | PR labeling is split into a `pull_request` trigger and a `workflow_run` labeler for fork safety, with file-based label rules. | observed | `.github/workflows/labeler-trigger.yml:1-19`, `labeler.yml:1-53`, `.github/labeler.yml:1-83` |
| `CICD-39` | Stale (daily, 60d→close in 7d) and first-interaction (welcome on first issue/PR) housekeeping automations are configured. | observed | `.github/workflows/stale.yml:1-18`, `first-interaction.yml:1-112` |
| `CICD-40` | New issues/PRs are auto-added to the project board; structured issue and discussion forms exist (blank issues disabled); `SECURITY.md` defines the private-reporting policy and lists the release pipeline as in scope. | observed | `.github/workflows/add-to-project.yml:1-19`, `.github/ISSUE_TEMPLATE/*`, `.github/DISCUSSION_TEMPLATE/*`, `SECURITY.md:23-146` |

## Compatibility & deviations

- **Rebuild requirement:** a private security-reporting path and a security policy
  are MUST-haves; the dependency/ownership/labeling/housekeeping bots are
  SHOULD-haves. Evidence: `SECURITY.md:35-44`, `.github/dependabot.yml`,
  `.github/CODEOWNERS`.
- **Fork-safety design is load-bearing:** the labeler and `first-interaction`
  workflows explicitly never check out or run PR code, and the labeler is split
  precisely because GitHub blocked `pull_request_target` in public repositories
  from 2026-12-02. A rebuild using the same hosting MUST preserve this split or an
  equivalent fork-safe approach. Evidence: `.github/workflows/labeler.yml:4-15`,
  `.github/workflows/first-interaction.yml:4-5`.
- **Documented ↔ observed:** the issue templates' project reference
  (`henriquesebastiao/24`) matches the `add-to-project` project URL
  (`https://github.com/users/henriquesebastiao/projects/24`). Evidence:
  `.github/ISSUE_TEMPLATE/bug_report.yml:4`, `.github/workflows/add-to-project.yml:18`.
- **`translation_request.yml` claims the app ships English, Spanish and
  Brazilian Portuguese**, which is a snapshot that may lag the `frontend/src/i18n`
  locales and the docs locales. Class: documented. Evidence:
  `.github/ISSUE_TEMPLATE/translation_request.yml:9`.
- **The Dependabot `uv` ecosystem excludes `requirements.txt` but not `uv.lock`**,
  so lockfile updates flow through Dependabot while the generated requirements
  file is refreshed by `make export`. Evidence: `.github/dependabot.yml:30-39`,
  `Makefile:32-33`.

## Open questions

- `Q-CICD-23` — Whether the project board, project-scoped templates and the
  `ADD_TO_PROJECT_PAT` secret are still active/provisioned is a repository
  setting, out of band. Class: unknown. Evidence:
  `.github/workflows/add-to-project.yml:18-19`.
- `Q-CICD-24` — The stale bot has no explicit `days-before-stale`/`days-before-close`
  inputs, so the 60/7-day policy comes from `actions/stale` **defaults** and the
  message text, not from explicit configuration. A rebuild relying on defaults
  could drift. Class: inferred. Evidence: `.github/workflows/stale.yml:15-18`.
- `Q-CICD-25` — Whether `blank_issues_enabled: false` plus the four templates
  leaves any path to file a plain issue (e.g. for security) is handled by
  `SECURITY.md` instead. Class: inferred. Evidence:
  `.github/ISSUE_TEMPLATE/config.yml:1`, `SECURITY.md:35-44`.
- `Q-CICD-26` — The exact set of GitHub labels (names/colours) is not defined in
  the repository beyond the names referenced by the labeler config and templates;
  the label set itself is a repository setting. Class: unknown. Evidence:
  `.github/labeler.yml:1-83`, `.github/ISSUE_TEMPLATE/bug_report.yml:3`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `.github/dependabot.yml:1-39` | dependency-update ecosystems + schedule |
| `.github/CODEOWNERS:1` | ownership |
| `.github/workflows/labeler-trigger.yml:1-19` | PR-label trigger (fork-safe) |
| `.github/workflows/labeler.yml:1-53` | labeler run + PR lookup |
| `.github/labeler.yml:1-83` | file→label rules |
| `.github/workflows/stale.yml:1-18` | stale automation |
| `.github/workflows/first-interaction.yml:1-112` | onboarding greeting |
| `.github/workflows/add-to-project.yml:1-19` | project-board automation |
| `.github/ISSUE_TEMPLATE/*` | issue forms + config |
| `.github/DISCUSSION_TEMPLATE/*` | discussion forms |
| `SECURITY.md:23-146` | supported versions, reporting, scope, controls |
| `.github/FUNDING.yml:1-2` | funding links |
| `CONTRIBUTING.md:30-33,392` | conduct + translation labels |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
