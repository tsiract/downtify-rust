# downtify-rust

A **clean-room Rust rebuild** of the Downtify backend — the self-hosted music
downloader + player. "Paste a link. Get the music."

This repository started from a **reconstruction specification package** and now
holds the rebuild itself: a Rust workspace (`crates/`) and the TypeScript,
SSG-built PWA frontend (`frontend/`). The required behavior is rebuilt from the
specifications alone, without access to the original Python source.

## Credits & motivation

This project would not exist without **[Downtify](https://github.com/henriquesebastiao/downtify)**
by **[henriquesebastiao](https://github.com/henriquesebastiao)** — the original
self-hosted music downloader + player, written in Python and released under the
**GNU AGPL-3.0**. All product concept, feature design and behaviour come from
that project; this rebuild only reimplements its backend in Rust. Please star,
support and credit the upstream project.

**Why a Rust rebuild?** The original Python stack is comfortable on a full
server, but its runtime footprint (~**400–500 MB of RAM** while serving) is heavy
for the low-cost hardware this rebuild targets. This project aims to run the same
product on **low-cost computers**, and specifically on the author's
**UGREEN NAS DH4300** (aarch64), where a lean, single-binary Tokio + axum server
keeps idle and streaming memory dramatically lower. The goal is byte-for-byte
behavioural parity with the original at a fraction of the memory cost.

## Status

- **Specifications:** ready. See [`.ai-context/reconstruction/`](.ai-context/reconstruction/).
- **Rust backend (`crates/`):** in progress — the Tokio + axum server skeleton,
  the authorization layer, the file + system routes and the CLI build, test and
  lint clean.
- **Frontend (`frontend/`):** in progress — the Vue UI carried over as
  TypeScript and built as a static (SSG), installable PWA.

## What is being rebuilt

A single self-hosted service that:

- resolves a music link (Spotify/YouTube/Deezer/…),
- finds and downloads the audio, tags it, and files it into a library,
- serves it back over HTTP/WebSocket and a Subsonic bridge,
- keeps watched playlists in sync,
- manages accounts, roles and per-user libraries,

deployable as **one container with two volumes** (`/downloads`, `/data`),
backed by SQLite by default or PostgreSQL optionally.

The behavior contracts are the source of truth; the Rust shape is an
implementation choice.

## Repository layout

| Path | What it is |
| --- | --- |
| `crates/` | The Rust workspace: `downtify-core` (domain, config, scopes), `downtify-server` (Tokio + axum HTTP/WebSocket), `downtify-cli` (the `web` / `auth-reset` / `db-migrate` entry points). |
| `frontend/` | The Vue 3 UI carried over as TypeScript and built with `vite-ssg` into a static, installable PWA. |
| `config/downtify.config.json` | The single source of truth for values shared by Rust and the frontend. |
| `scripts/gen-config.mjs` | Deterministic generator that projects that config into `frontend/src/generated/app-config.ts` and `crates/downtify-core/src/generated/config.rs`. |
| `scripts/check.sh` | The one quality gate (see below). |
| `.ai-context/reconstruction/` | The behavioural contract the rebuild is written against. |

## Build & quality gate

The backend is a Cargo workspace and the frontend an npm package; both are
driven from the repository root:

```sh
cargo run -p downtify-server          # or: cargo run -p downtify-cli -- web
npm --prefix frontend run dev         # SPA dev server (proxies the API)
npm --prefix frontend run build       # SSG + PWA production build
```

`npm run check` (or `./scripts/check.sh`) is the single gate: it verifies the
generated config is in sync, then runs `cargo fmt --check`, `cargo clippy -D
warnings`, `cargo test`, `prettier --check`, `vue-tsc`, `vitest` and the
SSG/PWA build. A `pre-commit` hook — installed by `scripts/install-hooks.sh`
(run automatically on `npm install`) — executes the same gate, so nothing
lands unless it is green.

## Read the specs in this order

1. [`index.md`](.ai-context/reconstruction/index.md) — wiring, ID registry, open unknowns.
2. [`product-overview.md`](.ai-context/reconstruction/product-overview.md) — scope, actors, capability map.
3. [`functional-capabilities.md`](.ai-context/reconstruction/functional-capabilities.md) — `CAP-*` + `RULE-*`.
4. [`business-workflows.md`](.ai-context/reconstruction/business-workflows.md) — `WF-*`.
5. [`domain-model.md`](.ai-context/reconstruction/domain-model.md) — concepts and entities.
6. [`data-contracts.md`](.ai-context/reconstruction/data-contracts.md) — `DATA-*`.
7. [`api-contracts.md`](.ai-context/reconstruction/api-contracts.md) — `API-*` (HTTP, Subsonic, WebSocket, middleware order).
8. [`integration-contracts.md`](.ai-context/reconstruction/integration-contracts.md) — `RES-*` / `INT-*`.
9. [`external-services.md`](.ai-context/reconstruction/external-services.md) — `EXT-*`.
10. [`authorization-model.md`](.ai-context/reconstruction/authorization-model.md) — `SEC-AUTH-*`.
11. [`security-requirements.md`](.ai-context/reconstruction/security-requirements.md) — `SEC-*`.
12. [`deployment-architecture.md`](.ai-context/reconstruction/deployment-architecture.md) — container, volumes, env, startup order.
13. [`operational-requirements.md`](.ai-context/reconstruction/operational-requirements.md) — `OPS-*`.
14. [`failure-behavior.md`](.ai-context/reconstruction/failure-behavior.md) — per-capability failures.
15. [`known-deviations.md`](.ai-context/reconstruction/known-deviations.md) — `DEV-*` (traps).
16. [`target-architecture.md`](.ai-context/reconstruction/target-architecture.md) — **proposed** Rust design (not approved).
17. [`rebuild-guide.md`](.ai-context/reconstruction/rebuild-guide.md) — build order, verification, readiness.

## How the specifications are written

Each document has two halves: a **capability layer** (domain terms, no vendor
required) and a **technology record** (the concrete technology carrying the
responsibility, with evidence). Every material statement carries an evidence line
or is marked `unknown`. Stable IDs (`CAP-*`, `WF-*`, `RULE-*`, `DATA-*`, `API-*`,
`RES-*`, `INT-*`, `EXT-*`, `SEC-*`, `OPS-*`, `DEV-*`) wire the documents together.

## Non-goals

- The original Vue front end and the mobile apps are **out of scope**; only the
  contracts they consume are captured.
- These documents contain **no source code, no secrets, and no long excerpts**.

## Licence

This rebuild is licensed under the **GNU Affero General Public License v3.0**,
inherited from the original [Downtify](https://github.com/henriquesebastiao/downtify)
project, which is also AGPL-3.0. Because this project is derived from and
compatible with the upstream work, the upstream copyright and licence notice must
be preserved. Confirm the licence posture before distributing.
