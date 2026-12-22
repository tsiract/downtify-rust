# Container Build and Release

> **Purpose.** Describe how the deployable artifact is produced and published.
> **Capability layer first:** the pipeline must be triggered by a *published
> release*, build one image for two CPU architectures, and push it to more than
> one registry under a predictable set of tags, with image metadata stamped from
> the release tag. **Technology record:** the concrete GitHub Actions build job
> (QEMU + Buildx + `docker/metadata-action` + `docker/build-push-action`) and the
> secrets it consumes. The **contents** of the image are documented separately
> (see `deployment-architecture/01-container-image.md`, `DEP-01`–`DEP-08`) and are
> not repeated here. Evidence: `.github/workflows/build.yml`, `Dockerfile`.

## Scope

Covers the release-triggered container pipeline: its trigger, the version/registry/
tag/annotation configuration, the multi-architecture strategy, and the secrets it
uses. It links to (does not duplicate) the image's internal build — stages,
runtime utilities, entrypoint, labels baked into the `Dockerfile` — which is the
subject of `deployment-architecture/01-container-image.md`.

## Body

### Capability layer

Publishing a deployable artifact must satisfy these requirements:

1. **Triggered by a release, not by a branch push.** An image is published only
   when a release is *published*, so the artifact always corresponds to a tagged
   release of the product. Evidence: `.github/workflows/build.yml:3-5`.
2. **One image, two architectures.** The published image MUST support both
   `linux/amd64` and `linux/arm64` (home servers and NAS boxes are commonly ARM).
   Evidence: `.github/workflows/build.yml:74`.
3. **Multiple registries.** The same artifact MUST be pushed to more than one
   registry so users can pull from their preferred one. Evidence:
   `.github/workflows/build.yml:30-32`.
4. **Predictable tag strategy.** A release MUST be pullable by exact version,
   by `major.minor`, by `major`, and as `latest`; a **pre-release** MUST NOT
   overwrite `latest` and MUST get only its own tag. Evidence:
   `.github/workflows/build.yml:33-42`.
5. **Stamp image metadata from the release.** The image MUST carry OCI
   annotations (title, description, source, version, authors, licence, vendor,
   base image) derived from the release. Evidence: `.github/workflows/build.yml:43-52`.
6. **Credentials by name only.** Registry authentication uses repository
   secrets; the pipeline MUST NOT embed credentials in the workflow.
   Evidence: `.github/workflows/build.yml:54-65`.

**Rebuild obligations (RFC-2119).** A rebuild MUST publish the image from a
release event; MUST build both `linux/amd64` and `linux/arm64`; MUST push to at
least one public registry; SHOULD use the four-tag scheme (`{{version}}`,
`{{major}}.{{minor}}`, `{{major}}`, `latest`) with the pre-release exception;
and MUST NOT let a pre-release claim `latest`.

### Technology record

The pipeline is a single GitHub Actions workflow, `build.yml`, with one job
`build-and-push` on `ubuntu-latest`. Evidence: `.github/workflows/build.yml:7-9`.

#### Trigger and checkout

- Trigger: `on: release: types: [published]`. Evidence: `.github/workflows/build.yml:3-5`.
- Checkout uses `actions/checkout` with `fetch-depth: 0` (full history, so tags
  are available). Evidence: `.github/workflows/build.yml:11-14`.

#### Version derivation

- The version is extracted from git tags into a step output: an
  `echo "VERSION=$(git describe --tags --always | cut -d'-' -f1)"` writes to
  `$GITHUB_OUTPUT`. This `VERSION` output is used for the
  `org.opencontainers.image.version` annotation (the **tag list** itself is
  produced by the metadata action from the release tag, not from this step).
  Evidence: `.github/workflows/build.yml:16-18,47`.
  Rebuild note: on a tag the `git describe` result is the tag; the `cut -d'-'`
  strips any `-<n>-g<sha>` suffix, and on an untagged `--always` fallback it
  yields a short SHA. Exact behaviour on a `-rc` tag was not executed (see index
  `Q-CICD-03`).

#### Multi-architecture

- `docker/setup-qemu-action` installs QEMU emulation and
  `docker/setup-buildx-action` enables Buildx. Evidence: `.github/workflows/build.yml:20-24`.
- The build (`docker/build-push-action`) sets
  `platforms: linux/amd64,linux/arm64` and `push: true`, context `.`, and passes
  `DOCKER_METADATA_OUTPUT_JSON` as a build arg. Evidence: `.github/workflows/build.yml:67-76`.

#### Registries and tags

- Registries: `henriquesebastiao/downtify` (Docker Hub) and
  `ghcr.io/${{ github.repository }}` (GitHub Container Registry). Evidence:
  `.github/workflows/build.yml:30-32`.
- Tag strategy via `docker/metadata-action`:
  `type=semver,pattern={{version}}`, `type=semver,pattern={{major}}.{{minor}}`,
  `type=semver,pattern={{major}}`, and `type=raw,value=latest` enabled only when
  the release is **not** a pre-release (`enable=${{ !github.event.release.prerelease }}`).
  The `flavor` sets `latest=false` so the action does not auto-add `latest`.
  Evidence: `.github/workflows/build.yml:36-42`.
  This means a `3.12.0` release publishes `3.12.0`, `3.12`, `3`, `latest`; a
  `3.12.0-rc.1` release publishes only its own tag. Evidence:
  `.github/workflows/build.yml:33-35` (workflow comment stating the intent).

#### OCI annotations

- The metadata action is configured with `org.opencontainers.image.*` annotations:
  `description`, `url`, `source`, `version`, `authors`, `licenses` (`AGPL-3.0`),
  `vendor`, `base.name` (`python:3.13-alpine`), `title`. Evidence:
  `.github/workflows/build.yml:43-52`.
  Note: `base.name` is annotated as `python:3.13-alpine` here while the actual
  `Dockerfile` final stage is `python:3.15-alpine` — a configured deviation.
  Evidence: `.github/workflows/build.yml:51`, `Dockerfile:28`.

#### Secrets (names only)

- Docker Hub login uses `secrets.DOCKERHUB_USERNAME` and `secrets.DOCKERHUB_TOKEN`.
  Evidence: `.github/workflows/build.yml:54-58`.
- GHCR login uses `registry: ghcr.io`, `github.actor` as username and
  `secrets.GITHUB_TOKEN` as password (the automatic token). Evidence:
  `.github/workflows/build.yml:60-65`.

#### Relationship to the image contents

The image is produced by the repository `Dockerfile`: a multi-stage build on
`python:3.15-alpine` and `node:26-alpine` that ships the server, pre-built SPA,
FFmpeg/ffprobe and Deno, under `tini`. Evidence: `Dockerfile:1-104`. A rebuild
MUST NOT change the *observable* properties of that artifact without recording a
deviation — the authoritative, detailed record is
`deployment-architecture/01-container-image.md` (`DEP-01`–`DEP-08`); this
document only fixes the publication side. Evidence:
`.ai-context/reconstruction/deployment-architecture/01-container-image.md:64-75`.

#### `CICD` records

| ID | Record | Class | Evidence |
| --- | --- | --- | --- |
| `CICD-13` | The image build is triggered only by a **published release**. | configured | `.github/workflows/build.yml:3-5` |
| `CICD-14` | A version string is derived from git tags and used in the image annotation. | configured | `.github/workflows/build.yml:16-18,47` |
| `CICD-15` | The build produces a multi-arch image for `linux/amd64` and `linux/arm64` via QEMU + Buildx. | configured | `.github/workflows/build.yml:20-24,74` |
| `CICD-16` | The image is pushed to Docker Hub (`henriquesebastiao/downtify`) **and** GHCR (`ghcr.io/<repo>`). | configured | `.github/workflows/build.yml:30-32` |
| `CICD-17` | Tag strategy is `{{version}}`, `{{major}}.{{minor}}`, `{{major}}`, `latest`; `latest` is suppressed for pre-releases. | configured | `.github/workflows/build.yml:36-42` |
| `CICD-18` | OCI image annotations (title, description, source, url, version, authors, licence AGPL-3.0, vendor, base.name) are applied from the release. | configured | `.github/workflows/build.yml:43-52` |
| `CICD-19` | Registry authentication uses `DOCKERHUB_USERNAME`/`DOCKERHUB_TOKEN` and `GITHUB_TOKEN`; no credentials are embedded. | configured | `.github/workflows/build.yml:54-65` |
| `CICD-20` | The image contents (stages, tools, entrypoint) are owned by the deployment topic; this workflow only publishes them. | observed | `.github/workflows/build.yml:67-76`, `deployment-architecture/01-container-image.md:64-75` |

## Compatibility & deviations

- **Rebuild requirement:** release-triggered, multi-arch, multi-registry
  publication with the four-tag scheme is the contract. Evidence:
  `.github/workflows/build.yml:3-5,30-42,74`.
- **Deviation — `base.name` annotation vs Dockerfile base:** the annotation says
  `python:3.13-alpine`, the Dockerfile final stage is `python:3.15-alpine`.
  Evidence: `.github/workflows/build.yml:51`, `Dockerfile:28`.
- **Deviation — version source:** the annotation version comes from
  `git describe` on the checked-out tag, while the `Dockerfile` also bakes a
  literal `org.opencontainers.image.version` label. If they diverge, the metadata
  action overwrites/sets the published annotation. The `Dockerfile` literal is a
  fixed build-time label. Evidence: `.github/workflows/build.yml:47`,
  `Dockerfile:31,36`.
- **No image signing or SBOM step** is configured in the workflow; supply-chain
  attestation is not present. Class: observed absence. Evidence:
  `.github/workflows/build.yml:1-76`.
- **No caching of the Buildx build** is configured (no `cache-from`/`cache-to`).
  Evidence: `.github/workflows/build.yml:69-76`.

## Open questions

- `Q-CICD-11` — Is the Docker Hub repository `henriquesebastiao/downtify`
  publicly readable and does its token have the required scopes? Out of band.
  Class: unknown. Evidence: `.github/workflows/build.yml:31,57-58`.
- `Q-CICD-12` — `docker/login-action@v4.8.0` is pinned to a full semver while the
  other Docker actions are major-only (`@v4`, `@v6`, `@v7`); the reason is not
  recorded. Class: unknown. Evidence: `.github/workflows/build.yml:21,24,28,55,61,69`.
- `Q-CICD-13` — Whether `git describe --tags --always` on a pre-release tag such
  as `3.12.0-rc.1` yields `3.12.0` and whether that is the intended annotation
  version was not executed. Class: inferred. Evidence: `.github/workflows/build.yml:18`.
- `Q-CICD-14` — Whether the emulated `linux/arm64` build of the native
  dependencies (FFmpeg/Deno copies) succeeds under QEMU was not executed. Class:
  unknown. Evidence: `.github/workflows/build.yml:20-24`.

## Evidence index

| Reference | What it supports |
| --- | --- |
| `.github/workflows/build.yml:3-5` | release-published trigger |
| `.github/workflows/build.yml:11-18` | checkout (full history), version derivation |
| `.github/workflows/build.yml:20-24` | QEMU + Buildx setup |
| `.github/workflows/build.yml:26-52` | images, tag strategy, annotations |
| `.github/workflows/build.yml:54-65` | registry logins + secrets |
| `.github/workflows/build.yml:67-76` | build-push action, platforms, build args |
| `Dockerfile:1-104` | image build (cross-linked to `DEP-*`) |
| `deployment-architecture/01-container-image.md:64-75` | authoritative `DEP-01`–`DEP-08` records |

Last verified: 2026-12-23 — repo at /Users/daisoncarino/Projects/downtify
