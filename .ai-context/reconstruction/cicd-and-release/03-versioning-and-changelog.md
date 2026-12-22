# Versioning and Changelog

> **Purpose.** Record how the product version is defined, how it is bumped
> across the repository, how the changelog is produced, and how the in-app
> "What's new" highlights couple to it. **Capability layer first:** a single
> version has to be the source of truth, a bump has to update every place that
> mirrors it atomically, and a changelog has to be generated from history.
> **Technology record:** `version.sh`, the `Makefile` `version`/`changelog`/
> `update` targets, `[tool.uv]`, and the docs build's version read. Evidence:
> `version.sh`, `Makefile`, `pyproject.toml`, `docs/.vitepress/config.mjs`,
> `CONTRIBUTING.md`.

## Scope

Covers the version source-of-truth and the manual bump procedure, the changelog
generation target, the release-highlights coupling, and the dependency-upgrade
policy (`uv`). It does **not** cover the release-time image tags (see
`02-container-build-and-release.md`) or the local test/format commands (see
`04-developer-tooling.md`).

## Body

### Capability layer

Version management must satisfy:

1. **One authoritative version.** There must be a single field a tool reads to
   learn "the version of this build", and it must be readable without installing
   the project (the docs build reads it from source). Evidence: `version.sh:18-21`,
   `docs/.vitepress/config.mjs:59-61`.
2. **Bump updates all mirrors.** A version bump MUST update every file that
   duplicates the version; otherwise the image label, the Python package
   metadata, the frontend package and the Make variable drift apart.
   Evidence: `version.sh:51-81`.
3. **Semver-only, strictly `X.Y.Z`.** The bump tool MUST reject anything that is
   not three dot-separated integers (so no `-rc`, no `+build` metadata is
   accepted by the tool itself). Evidence: `version.sh:23-28`.
4. **Idempotent.** Bumping to the current version MUST be a no-op.
   Evidence: `version.sh:44-47`.
5. **Changelog generated from history**, not hand-written. Evidence:
   `Makefile:35-37`.
6. **Release highlights are optional but encouraged.** A bump SHOULD be
   accompanied by per-version "What's new" entries; if absent, the in-app dialog
   must still degrade gracefully. Evidence: `version.sh:83-89`.

**Rebuild obligations (RFC-2119).** A rebuild MUST keep a single authoritative
version, MUST update every mirror on a bump, and MUST reject non-`X.Y.Z` inputs.
It SHOULD generate the changelog from VCS history and MAY keep or drop the
in-app highlights.

### Technology record

#### Version source-of-truth and mirrors

- **Authoritative source:** `downtify/__init__.py`, field `__version__` (read by
  `version.sh` via `grep -m1 "__version__"`). Evidence: `version.sh:18-21`.
  Current value `3.16.1`. Evidence: `pyproject.toml:3`, `Dockerfile:31`,
  `Makefile:3`, `frontend/package.json:3`.
- **Mirrors updated by a bump** (each via an in-place text substitution of the
  old value):
  1. `downtify/__init__.py` — `__version__ = '<old>'` → `'<new>'`
  2. `pyproject.toml` — `version = "<old>"`
  3. `frontend/package.json` — `"version": "<old>"`
  4. `Makefile` — `DOWNTIFY_VERSION := <old>`
  5. `Dockerfile` — both `LABEL version="<old>"` and
     `org.opencontainers.image.version="<old>"`
  Evidence: `version.sh:51-81`.
- After the substitutions, `version.sh` prints a verification block (`grep` over
  `__init__.py`, `pyproject.toml`, `frontend/package.json`, `Dockerfile` label).
  Evidence: `version.sh:91-98`.

#### Bump procedure

- Entry point: **`make version X.Y.Z`**. The Makefile target reads the second
  word of the goals (`$(word 2,$(MAKECMDGOALS))`), runs `./version.sh <version>`,
  then `npm install --prefix frontend`, then re-formats the tree
  (`ruff format .; ruff check . --fix; prettier --write frontend/src/.`).
  Evidence: `Makefile:44-50`.
- `version.sh --current` prints the current version and exits.
  Evidence: `version.sh:34-37`.
- The Makefile's catch-all `%: @:` rule keeps the extra goal word (the version)
  from being treated as an unknown target. Evidence: `Makefile:96-97`.
- Contributors MUST NOT bump the version in their PRs; only maintainers do so at
  release time. Evidence: `CONTRIBUTING.md:354`.

#### Changelog

- `make changelog` runs `github_changelog_generator -u henriquesebastiao -p
  downtify -o CHANGELOG --no-verbose`, writing the repository `CHANGELOG` file.
  Evidence: `Makefile:35-37`.
- The generator is an external CLI, not pinned in the repository (see index
  `Q-CICD-06`). Evidence: `Makefile:36`.

#### Release-highlights coupling (in-app "What's new")

- `version.sh` checks `frontend/src/lib/releaseHighlights.js` for an entry keyed
  by the new version. If the entry is missing it only *warns* (does not fail):
  the "What's new" dialog then links to the GitHub release only. Evidence:
  `version.sh:83-89`.
- A rebuild MUST therefore either reproduce this optional map (per-version
  highlights) or make the dialog degrade to a release link. Evidence:
  `version.sh:85-89`.

#### Dependency-upgrade policy (`uv`)

- `pyproject.toml` sets `[tool.uv] upgrade = true`, so `uv lock`/`uv sync`
  prefer newer versions within constraints. Evidence: `pyproject.toml:42-43`.
- `make update` runs, in order: `uvx uv-bump` (bump dependency version
  constraints to latest), `npm --prefix frontend update -S` (update frontend
  runtime deps), and `uv export --no-hashes --no-dev -o requirements.txt`
  (re-export the pinned runtime requirements the Docker build consumes).
  Evidence: `Makefile:91-94`.
- `requirements.txt` is **generated** (`uv export --no-hashes --no-dev`) and MUST
  NOT be hand-edited; the Docker build installs from it. Evidence:
  `Makefile:32-33`, `Dockerfile:8`, `CONTRIBUTING.md:254`.
- Dependency changes SHOULD also run `uv lock && make export` so the lockfile and
  the exported requirements stay consistent. Evidence: `CONTRIBUTING.md:247-254`.

#### Version read by the docs build

- The VitePress config parses `__version__` out of `downtify/__init__.py` at
  build time (regex `/__version__\s*=\s*'([^']+)'/`) and uses it in structured
  data / `llms.txt`. Evidence: `docs/.vitepress/config.mjs:59-61,524-531`.
  Rebuild note: the docs MUST be able to read the version without importing the
  backend.

#### `CICD` records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `CICD-21` | The authoritative version is `downtify/__init__.py:__version__`, mirrored in `pyproject.toml`, `frontend/package.json`, `Makefile`, and two `Dockerfile` labels. | observed | `version.sh:18-21,51-81` |
| `CICD-22` | The bump entry point is `make version X.Y.Z`, which runs `version.sh` then reinstalls the frontend and re-formats the tree. | observed | `Makefile:44-50` |
| `CICD-23` | The bump rejects any input that is not strict `X.Y.Z` and is a no-op when the version is unchanged. | observed | `version.sh:23-28,44-47` |
| `CICD-24` | The changelog is generated by `make changelog` (external `github_changelog_generator`) into the repo `CHANGELOG` file. | observed | `Makefile:35-37` |
| `CICD-25` | A bump SHOULD add a version entry to `frontend/src/lib/releaseHighlights.js`; absence only warns and the dialog falls back to a release link. | observed | `version.sh:83-89` |
| `CICD-26` | The `uv` upgrade policy (`[tool.uv] upgrade = true`) and `make update` keep dependency constraints and `requirements.txt` current. | observed | `pyproject.toml:42-43`, `Makefile:91-94` |

## Compatibility & deviations

- **Rebuild requirement:** single authoritative version + atomic mirror update +
  strict semver. Evidence: `version.sh:23-28,51-81`.
- **`make version` re-formats the whole tree** and reinstalls frontend deps as a
  side effect; a rebuild SHOULD keep the bump independent of formatting if it
  wants a clean diff, or replicate this behaviour. Evidence: `Makefile:48-50`.
- **The version tool cannot express pre-releases** (`-rc.1`, build metadata),
  yet the release pipeline explicitly handles pre-releases for image tagging.
  So a pre-release's version string is produced by the **git tag**, not by
  `version.sh`. Evidence: `version.sh:24`, `.github/workflows/build.yml:42`.
- **Documented ↔ observed:** `CONTRIBUTING.md` lists the version mirror set as
  `pyproject.toml`, `downtify/__init__.py`, `frontend/package.json`, `Makefile`,
  `Dockerfile` labels — matching `version.sh` exactly. Evidence:
  `CONTRIBUTING.md:353`, `version.sh:51-81`.
- **`uv export` uses `--no-hashes`**, so `requirements.txt` is not hash-pinned;
  a rebuild MAY add hashes if it wants reproducible/verifiable installs.
  Evidence: `Makefile:33`.

## Open questions

- `Q-CICD-15` — `github_changelog_generator` is unpinned; the exact version and
  its configuration (sections, labels) are unknown. Class: unknown.
  Evidence: `Makefile:36`.
- `Q-CICD-16` — What `uvx uv-bump` uses as the "latest" source and how it
  interacts with the `>=` lower bounds in `pyproject.toml` was not executed.
  Class: unknown. Evidence: `Makefile:92`, `pyproject.toml:7-22`.
- `Q-CICD-17` — Whether the in-app highlights file is required for a release was
  not enforced by tooling (the check only warns), so the release process's
  expectation is a convention, not a gate. Class: inferred. Evidence:
  `version.sh:83-89`.
- `Q-CICD-18` — Where the `CHANGELOG` file is published (release notes vs the
  docs `changelog.md`) and whether they are kept in sync was not traced. Class:
  unknown. Evidence: `Makefile:35-37`, `docs/changelog.md`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `version.sh:18-28` | version read, `--current`, semver validation |
| `version.sh:44-47` | idempotent no-op |
| `version.sh:51-81` | the five mirror updates |
| `version.sh:83-89` | releaseHighlights reminder (warn-only) |
| `version.sh:91-98` | post-bump verification |
| `Makefile:32-33` | `export` target |
| `Makefile:35-37` | `changelog` target |
| `Makefile:44-50` | `version` target |
| `Makefile:91-94` | `update` target |
| `Makefile:96-97` | catch-all goal rule |
| `pyproject.toml:42-43` | `[tool.uv] upgrade = true` |
| `docs/.vitepress/config.mjs:59-61` | docs read version from source |
| `CONTRIBUTING.md:350-355` | branching/releases policy |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
