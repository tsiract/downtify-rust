# Downtify — Reconstruction Index (source-free wiring layer)

> Investigation target: the `downtify/` Python backend of the self-hosted music
> downloader + player at `/Users/daisoncarino/Projects/downtify`.
> Purpose of this package: let an **independent team rebuild the backend's required
> behavior**, written as if the source will be deleted. The seeded destination for
> that rebuild is `~/Projects/downtify-rust` (Rust).

## Investigation contract

- **Root approved:** `/Users/daisoncarino/Projects/downtify` (backend package `downtify/`, docs, tests, Docker, Makefile).
- **Outcome:** specifications for a clean rebuild, framed toward a Rust rewrite (`rebuild-guide.md`, `target-architecture.md`).
- **Independent implementers:** a team with no access to this repository's source.
- **Environment model:** self-hosted single Docker container; SQLite or PostgreSQL; optional companion services (slskd, Deemix, Navidrome, ListenBrainz, SUB/WAVE radio).
- **In scope (v0.3):** the Vue web frontend (`frontend/`) is now documented as user-visible behaviour — see `web-frontend.md` and `web-frontend/`.
- **In scope (v0.4):** all remaining top-level topics are expanded into folders of numbered sub-documents (`integration-contracts/`, `authorization-model/`, `security-requirements/`, `deployment-architecture/`, `operational-requirements/`, `failure-behavior/`, `data-contracts/`, `rebuild-guide/`, `target-architecture/`). Storage (embedded SQLite default) and cache (Valkey) decisions are recorded in `target-architecture/` (`TA-124`, `TA-125`) and `data-contracts/`/`integration-contracts/`.
- **In scope (v0.5):** the last four "not-yet-investigated" outputs are now generated as folders of sub-documents — `state-machines/`, `non-functional-requirements/` (incl. benchmarks), `acceptance-criteria/`, and `cicd-and-release/` (CI, Docker build/release, versioning, developer tooling, repository automation). **No output remains `not-yet-investigated`.**
- **Exclusions:** the first-party mobile apps (separate repos) are out of scope; only the backend contract they consume is captured (`api-contracts/13-mobile-api.md`).
- **Evidence annex:** this is an internal investigation of the user's own repository, so evidence is cited inline as `path:line`. **Clean-room caveat:** for a true code-free handoff, move the `Evidence` lines in each document into a separately controlled annex and give the rebuild team opaque `EV-*` IDs only. None of these documents contain source code, secrets, or long excerpts.
- **Tooling note:** the `ctxforge` CLI was **not available** in this environment, so this investigation was performed by direct static reading (per SKILL.md rule 10). No project code was executed.

## How to read this package

Each document has two halves: a **capability layer** (domain terms, no vendor needed)
and a **technology record** (the concrete technology carrying the responsibility, with
evidence). Every material statement carries an evidence line or is marked `unknown`.

## Coverage table

Top-level documents are the stable entry points. A topic that outgrew one
readable document expands into a sibling folder of numbered sub-documents, listed
inline below its entry point (per the documented expansion rule).

| Output | Status | Reason / notes | IDs defined |
| --- | --- | --- | --- |
| `index.md` | generated | this file | — |
| `product-overview.md` | generated | scope, actors, capability map | — |
| `functional-capabilities.md` | generated | behaviour slices | `CAP-*` |
| `business-workflows.md` | generated | end-to-end flows | `WF-*` |
| `domain-model.md` | generated | concepts + entities | — |
| `data-contracts.md` | generated | persistence model | `DATA-*` |
| `api-contracts.md` | generated (index) | entry point for the interface folder | `API-*` |
| ↳ `api-contracts/01-system-health-and-conventions.md` | generated | system health + cross-cutting conventions | `API-01` |
| ↳ `api-contracts/02-authentication-and-sessions.md` | generated | auth, sessions, devices, pairing | `API-02` |
| ↳ `api-contracts/03-accounts-users-and-playback-sync.md` | generated | profile, users, activity, playback sync | `API-03` |
| ↳ `api-contracts/04-search-url-and-preview.md` | generated | search, finder, URL resolve, previews | `API-04` |
| ↳ `api-contracts/05-downloads-and-queue.md` | generated | downloads, music video, queue | `API-05`/`API-06` |
| ↳ `api-contracts/06-library-catalog-and-tools.md` | generated | catalog, usage, library tools | `API-07`/`API-08` |
| ↳ `api-contracts/07-playlists.md` | generated | playlists, batches, sharing, M3U | `API-09` |
| ↳ `api-contracts/08-likes-and-streaming.md` | generated | likes, streaming/transcode | `API-10`/`API-11` |
| ↳ `api-contracts/09-podcasts.md` | generated | podcasts | `API-12` |
| ↳ `api-contracts/10-monitor-discover-artists.md` | generated | monitor, wanted, discover, artists | `API-13`–`API-15` |
| ↳ `api-contracts/11-settings-and-integrations.md` | generated | settings, integrations, maintenance tools | `API-16`,`18`,`19`,`24`–`27`,`29`,`33`–`40` |
| ↳ `api-contracts/12-doctor-and-ai.md` | generated | Doctor surface + AI/MCP | `API-22`/`API-23` |
| ↳ `api-contracts/13-mobile-api.md` | generated | first-party mobile `/api/v1` | `API-20` |
| ↳ `api-contracts/14-trash-and-download-policy.md` | generated | trash, download policy | `API-21`/`API-28` |
| ↳ `api-contracts/15-subsonic.md` | generated | Subsonic/OpenSubsonic `/rest` | `API-31` |
| ↳ `api-contracts/16-file-routes.md` | generated | file/listing routes | `API-32` |
| `integration-contracts.md` | generated (index) | entry point for the integration folder | `RES-*` / `INT-*` |
| ↳ `integration-contracts/01-responsibility-model.md` | generated | responsibility catalogue, optionality policy, cross-cutting rules | `RES-01`–`RES-19` |
| ↳ `integration-contracts/02-metadata-and-audio-sources.md` | generated | Spotify resolve, YouTube/yt-dlp, alt sources, conversion/tagging, MusicBrainz, Aurral | `RES-01/02/03/09`; `INT-01`–`INT-04`,`INT-10`,`INT-13` |
| ↳ `integration-contracts/03-lyrics-cover-and-identity.md` | generated | lyrics providers, cover sources, ISRC/AcoustID identity | `RES-04/05/06`; `INT-05`–`INT-07` |
| ↳ `integration-contracts/04-external-music-servers.md` | generated | ListenBrainz, Navidrome (Subsonic), Spotify companion, radio | `RES-07/08/17/18`; `INT-08`,`INT-09`,`INT-14`,`INT-21` |
| ↳ `integration-contracts/05-operational-integrations.md` | generated | notifications, Discord bot, MCP/AI, update check, yt-dlp self-repair, mDNS, proxy | `RES-10`–`RES-14`,`RES-16`; `INT-11`,`INT-12`,`INT-15`–`INT-19` |
| ↳ `integration-contracts/06-persistence-and-cache-responsibility.md` | generated | persistence, backups, **cache & ephemeral coordination (Valkey, PROPOSED)** | `RES-15/19`; `INT-20`,`INT-22`,`INT-23` |
| `external-services.md` | generated | third-party service records | `EXT-*` |
| `authorization-model.md` | generated (index) | entry point for who-can-call-what | `SEC-AUTH-*` |
| ↳ `authorization-model/01-identities-and-credentials.md` | generated | identities + credential formats/lifetimes | `SEC-AUTH-04`,`-05`,`-06`,`-07`,`-09` (+sub-letters) |
| ↳ `authorization-model/02-roles-and-scope-model.md` | generated | scope ladder, roles, library-only, disable-auth | `SEC-AUTH-01`,`-03`,`-12`,`-13` (+sub-letters) |
| ↳ `authorization-model/03-route-authorization-table.md` | generated | ordered `(methods,path)→scope` rules; every-route-classified guarantee | `SEC-AUTH-02` (+sub-letters) |
| ↳ `authorization-model/04-per-user-isolation-and-quotas.md` | generated | shared vs per-user library, visibility, ownership, quotas, traffic | `SEC-AUTH-10`,`-11` (+sub-letters) |
| ↳ `authorization-model/05-subsonic-authorization.md` | generated | Subsonic app-password model, sign-in modes, rate limit | `SEC-AUTH-08` (+sub-letters) |
| `security-requirements.md` | generated (index) | entry point for controls + unknowns | `SEC-*` |
| ↳ `security-requirements/01-authentication-security.md` | generated | KDF, hashed credentials, signed URLs, tickets, pairing, throttling, OIDC | `SEC-01`–`SEC-02`,`SEC-04`–`SEC-08`,`SEC-13` |
| ↳ `security-requirements/02-transport-headers-and-cors.md` | generated | cookie attributes, CORS, gzip, ETag caching, `WWW-Authenticate` | `SEC-03`,`SEC-10` |
| ↳ `security-requirements/03-secrets-and-configuration.md` | generated | secret locations, `settings.json` boundary, `*_FILE`, `.env`, export scrub | `SEC-11`,`SEC-14` |
| ↳ `security-requirements/04-network-proxy-and-egress.md` | generated | outbound proxy policy, TLS trust boundary, LAN discovery | `SEC-17` |
| ↳ `security-requirements/05-redaction-audit-and-logging.md` | generated | global log redactor, audit trail, what is not logged | `SEC-12` |
| ↳ `security-requirements/06-unknowns-and-open-risks.md` | generated | unknowns register + residual risks | `SEC-18` |
| `deployment-architecture.md` | generated (index) | entry point for packaging & runtime | `DEP-*` |
| ↳ `deployment-architecture/01-container-image.md` | generated | multi-stage build, stages, runtime utils, labels, entrypoint | `DEP-01`–`DEP-08` |
| ↳ `deployment-architecture/02-volumes-and-filesystem.md` | generated | `/downloads`+`/data` contract, staging, SPA location, ownership | `DEP-09`–`DEP-13` |
| ↳ `deployment-architecture/03-configuration-surface.md` | generated | env-var table, `.env` loading, `settings.json` persistence | `DEP-14`–`DEP-16` |
| ↳ `deployment-architecture/04-startup-and-shutdown-sequence.md` | generated | load-bearing startup ordering, shutdown, resumable restart | `DEP-17`–`DEP-19` |
| ↳ `deployment-architecture/05-database-backends-and-topology.md` | generated | SQLite vs PG, WAL, markers, pool, compose profile, **PROPOSED embedded-SQLite + optional Valkey** | `DEP-20`–`DEP-27` |
| ↳ `deployment-architecture/06-networking-health-and-discovery.md` | generated | port/bind resolution, `/api/health`, healthcheck, mDNS, egress | `DEP-28`–`DEP-34` |
| `operational-requirements.md` | generated (index) | entry point for running-service duties | `OPS-*` |
| ↳ `operational-requirements/01-background-loops-and-cadences.md` | generated | every in-process loop, cadence, first-run delay, failure isolation | `OPS-01`,`OPS-06`–`OPS-12`,`OPS-20`–`OPS-23` |
| ↳ `operational-requirements/02-health-and-readiness.md` | generated | health semantics, container probe, readiness gate, listen port | `OPS-02`,`OPS-03`,`OPS-14`,`OPS-24` |
| ↳ `operational-requirements/03-logging-and-observability.md` | generated | log levels/sinks/rotation, redactor, startup timings | `OPS-15`,`OPS-16`,`OPS-19`,`OPS-25` |
| ↳ `operational-requirements/04-backups-and-maintenance.md` | generated | backup schedule/product/retention, restore, heavy-job line | `OPS-05`,`OPS-26`–`OPS-28` |
| ↳ `operational-requirements/05-update-and-self-repair.md` | generated | update check, yt-dlp self-update, quiet-restart gate | `OPS-04`,`OPS-13`,`OPS-29`,`OPS-30` |
| ↳ `operational-requirements/06-discovery-and-shutdown.md` | generated | mDNS/DNS-SD announcement, ordered bounded shutdown | `OPS-17`,`OPS-18`,`OPS-31`–`OPS-33` |
| `failure-behavior.md` | generated (index) | entry point for failure modes | `FAIL-*` |
| ↳ `failure-behavior/01-failure-model-and-degradation.md` | generated | degradation model, capability isolation, fail-closed rules | `FAIL-001`–`FAIL-005` |
| ↳ `failure-behavior/02-library-and-download-failures.md` | generated | acquisition, tagging/cover/lyrics, queue, disk guard, upgrades | `FAIL-101`–`FAIL-118` |
| ↳ `failure-behavior/03-monitor-and-integration-failures.md` | generated | provider absences, slskd/Deemix, monitor backoff, external servers | `FAIL-201`–`FAIL-224` |
| ↳ `failure-behavior/04-auth-and-streaming-failures.md` | generated | auth/session/ticket/pairing/rate-limit, quotas, Subsonic, streaming | `FAIL-301`–`FAIL-325` |
| ↳ `failure-behavior/05-startup-and-database-failures.md` | generated | DB unavailable, PG-unreachable health, migration failures, restart recovery | `FAIL-401`–`FAIL-414` |
| ↳ `failure-behavior/06-doctor-and-repair-failures.md` | generated | Doctor job failures, guarded-repair refusals, AI/MCP error model | `FAIL-501`–`FAIL-520` |
| `web-frontend.md` | generated (index) | entry point for the UI folder (scope widened in v0.3) | `UI-*` |
| ↳ `web-frontend/01-application-shell.md` | generated | persistent shell frame + chrome | `UI-100`,`UIC-101…` |
| ↳ `web-frontend/02-navigation-and-routing.md` | generated | route table, redirects, scroll, auth gate | `UIR-200…` |
| ↳ `web-frontend/03-desktop-layout.md` | generated | desktop composition, grids, tables | `UI-300…`,`UIC-303…` |
| ↳ `web-frontend/04-mobile-layout.md` | generated | phone shell, bottom nav, PWA | `UI-400…`,`UIC-401…` |
| ↳ `web-frontend/05-screens-inventory.md` | generated | one section per screen | `UI-HOME…UI-SETTINGS` |
| ↳ `web-frontend/06-player-and-now-playing.md` | generated | playback, mini-player, sync, karaoke | `UIP-600…` |
| ↳ `web-frontend/07-client-state-and-api.md` | generated | browser state + API-client map | `UIS-700…` |
| ↳ `web-frontend/08-interaction-patterns.md` | generated | shared UI primitives, shortcuts, i18n | `UIX-800…` |
| `rebuild-guide.md` | generated (index) | entry point for the rebuild plan | `RG-*` |
| ↳ `rebuild-guide/01-scope-and-readiness-gates.md` | generated | "code is deleted" test, target-stack decisions, readiness gates | `RG-GATE-01`–`RG-GATE-19`,`RG-UNK-01`–`RG-UNK-10` |
| ↳ `rebuild-guide/02-build-order.md` | generated | ordered build plan + parity checkpoint per step; client-driven `RG-SUB-01`–`RG-SUB-11` gap table | `RG-STEP-01`–`RG-STEP-11` |
| ↳ `rebuild-guide/03-per-capability-build-recipes.md` | generated | one recipe per capability area + governing contracts | `RG-RECIPE-01`–`RG-RECIPE-15` |
| ↳ `rebuild-guide/04-verification-and-acceptance.md` | generated | contract-based verification (interface/security/rule/tag-parity/Subsonic/startup/client/coverage-parity) | `RG-VER-01`–`RG-VER-16` |
| ↳ `rebuild-guide/05-migration-and-cutover.md` | generated | migrate an existing install, secrets/FS carry-over, cutover/rollback | `RG-MIG-01`–`RG-MIG-06` |
| ↳ `rebuild-guide/06-python-test-parity.md` | generated | 1:1 Python test-suite coverage baseline (≈338 modules) + module→crate→record mapping; "beyond Python" extras | `RG-VER-16` |
| ↳ `rebuild-guide/07-context-coverage-and-analyzer-gaps.md` | generated | **meta** (no contract IDs): how this package was produced & consumed, coverage gaps (`G-1`…`G-4`), and `ctxforge` recommendations | — |
| `target-architecture.md` | generated (index, proposed) | entry point for the Rust design, **not observed/approved** | `TA-*` |
| ↳ `target-architecture/01-design-principles-and-constraints.md` | generated (proposed) | principles; must-not-change vs may-change; carrier changes (incl. **SQLite default**, **Valkey**) | `TA-101`–`TA-125` |
| ↳ `target-architecture/02-workspace-layout.md` | generated (proposed) | Cargo workspace, two binaries, crate split, `RES-*`→crate map | `TA-201`–`TA-214` |
| ↳ `target-architecture/03-technology-mapping.md` | generated (proposed) | responsibility→Rust-technology matrix ("Rust-everything"), retained tools | `TA-301`–`TA-322` |
| ↳ `target-architecture/04-storage-sqlite-and-postgres.md` | generated (proposed) | embedded SQLite default (bundled), file-per-store + WAL, optional PG, dialect abstraction | `TA-401`–`TA-411` |
| ↳ `target-architecture/05-cache-and-coordination-valkey.md` | generated (proposed) | Valkey optional cache/coordination, keyspace/TTL, in-process fallback | `TA-501`–`TA-516` |
| ↳ `target-architecture/06-server-skeleton-and-startup.md` | generated (proposed) | axum skeleton, middleware order, shared state, loops, shutdown, CLI | `TA-601`–`TA-610` |
| ↳ `target-architecture/07-authorization-layer-and-parity-risks.md` | generated (proposed) | tower authz layer, denial semantics, parity-risk list, must-not-change | `TA-701`–`TA-720` |
| ↳ `target-architecture/08-frontend-target-and-migration-path.md` | generated (proposed) + observed status | frontend options (Vue parity vs Rust/WASM), migration path, non-claims; **observed implemented-frontend status** (SSG, shared config + runtime hydration, View Transitions, PWA zoom, optimisation, player) — `DEV-13`/`DEV-14` frontend-side fixes **resolved** (2026-12-24), Rust-server alignment as `RG-STEP-11` | `TA-801`–`TA-818` |
| `known-deviations.md` | generated | doc↔code contradictions (incl. `DEV-13`/`DEV-14` for the rebuild frontend — both **resolved** on the frontend side) | `DEV-*` |
| `business-rules.md` | expanded into `functional-capabilities.md` | rules are recorded per capability | `RULE-*` |
| `state-machines.md` | generated (index) | entry point for the stateful-entity lifecycles | `STATE-*` |
| ↳ `state-machines/01-state-model-overview.md` | generated | every machine, where it lives, durable vs ephemeral | `STATE-01`–`STATE-04` |
| ↳ `state-machines/02-download-queue.md` | generated | queue item lifecycle, pause switch, queue version/notify | `STATE-05`–`STATE-09` |
| ↳ `state-machines/03-library-upgrade-and-audio-replace.md` | generated | upgrade run/job states, YouTube statuses, audio replacement | `STATE-10`–`STATE-14` |
| ↳ `state-machines/04-monitor-and-watch.md` | generated | watch, retry backoff, discovery rotation, reconcile sweep | `STATE-15`–`STATE-19` |
| ↳ `state-machines/05-trash-and-doctor-repair.md` | generated | trash lifecycle, Doctor statuses, duplicate-merge, fail-closed guard | `STATE-20`–`STATE-25` |
| ↳ `state-machines/06-auth-session-and-playback-sync.md` | generated | session/device/ticket/pairing, OIDC, presence, sync, handover | `STATE-26`–`STATE-33` |
| `non-functional-requirements.md` | generated (index) | entry point for measurable NFRs | `NFR-*` |
| ↳ `non-functional-requirements/01-performance-and-benchmarks.md` | generated | hot-path benchmarks, how they run, what is asserted vs measured | `NFR-01`–`NFR-08` |
| ↳ `non-functional-requirements/02-resource-and-capacity.md` | generated | memory budget, heavy-job line, DB pool, disk guard, stream caps | `NFR-09`–`NFR-18` |
| ↳ `non-functional-requirements/03-reliability-and-availability.md` | generated | single process, fail-one-capability, resumable startup, loop isolation | `NFR-19`–`NFR-26` |
| ↳ `non-functional-requirements/04-scalability.md` | generated | SQLite file-per-store + WAL vs PostgreSQL, 100k-track rehearsal, contention | `NFR-27`–`NFR-33` |
| ↳ `non-functional-requirements/05-privacy-and-data-handling.md` | generated | no-Spotify-account posture, hash-only secrets, retention, export scrub | `NFR-34`–`NFR-40` |
| `acceptance-criteria.md` | generated (index) | entry point for source-free Given/When/Then scenarios | `AC-*` |
| ↳ `acceptance-criteria/01-method-and-conventions.md` | generated | how to read a scenario, provenance labels, "rebuild passes" | `AC-101`–`AC-110` |
| ↳ `acceptance-criteria/02-authentication-and-access.md` | generated | sign-in/OIDC, sessions, pairing, WS ticket, scope ladder, Subsonic creds, quota | `AC-201`–`AC-216` |
| ↳ `acceptance-criteria/03-download-and-library.md` | generated | resolve→download→tag→list, identity, trash/restore, upgrade; failure paths | `AC-301`–`AC-318` |
| ↳ `acceptance-criteria/04-playback-and-streaming.md` | generated | stream/transcode, 600s cap, seek/Range, now-playing, sync/handoff | `AC-401`–`AC-412` |
| ↳ `acceptance-criteria/05-integrations-and-monitor.md` | generated | watch→reconcile→download, provider fallbacks, external servers, notifications | `AC-501`–`AC-516` |
| ↳ `acceptance-criteria/06-operations-and-failures.md` | generated | restart/DB switch, health, backup/restore, update/self-repair, fail-closed, mDNS | `AC-601`–`AC-617` |
| `cicd-and-release.md` | generated (index) | entry point for build / CI / release / tooling | `CICD-*` |
| ↳ `cicd-and-release/01-ci-pipeline-and-quality-gates.md` | generated | Test/Docs/Smokeshow/CodSpeed/Codeflash jobs, dual-backend pytest, required vs advisory | `CICD-01`–`CICD-12` |
| ↳ `cicd-and-release/02-container-build-and-release.md` | generated | release trigger, multi-arch Buildx, registries, tag strategy, OCI annotations | `CICD-13`–`CICD-20` |
| ↳ `cicd-and-release/03-versioning-and-changelog.md` | generated | version source-of-truth, bump procedure, changelog, release highlights | `CICD-21`–`CICD-26` |
| ↳ `cicd-and-release/04-developer-tooling.md` | generated | Makefile targets, local run/lint/test, docs toolchain, benchmark runners, DB helpers | `CICD-27`–`CICD-35` |
| ↳ `cicd-and-release/05-repository-automation.md` | generated | Dependabot, CODEOWNERS, labeler, stale, templates, SECURITY policy | `CICD-36`–`CICD-40` |

## Stable-ID registry

| Prefix | Meaning | Owner document |
| --- | --- | --- |
| `CAP-*` | Capability | `functional-capabilities.md` |
| `WF-*` | Business workflow | `business-workflows.md` |
| `RULE-*` | Business rule | `functional-capabilities.md` |
| `STATE-*` | State machine / state | `state-machines/*` |
| `DATA-*` | Data group / store | `data-contracts/*` |
| `API-*` | Interface operation (group) | `api-contracts.md` |
| `API-<GROUP>-<NN>` | Interface operation (per-endpoint sub-id) | `api-contracts/*` |
| `RES-*` | Responsibility (capability layer) | `integration-contracts/01-responsibility-model.md` |
| `INT-*` | Integration contract | `integration-contracts/*` |
| `EXT-*` | External-service record | `external-services.md` |
| `SEC-*` / `SEC-AUTH-*` | Security requirement / auth mechanic | `security-requirements/*`, `authorization-model/*` |
| `OPS-*` | Operational requirement | `operational-requirements/*` |
| `DEP-*` | Deployment record | `deployment-architecture/*` |
| `FAIL-*` | Failure-behaviour record | `failure-behavior/*` |
| `TA-*` | Target-architecture decision (**PROPOSED**; `TA-812`–`TA-818` are the **observed** implemented-frontend status) | `target-architecture/*` |
| `RG-*` | Rebuild-guide gate/step/recipe/verification/migration | `rebuild-guide/*` |
| `NFR-*` | Non-functional requirement | `non-functional-requirements/*` |
| `AC-*` | Acceptance criterion / scenario | `acceptance-criteria/*` |
| `CICD-*` | Build / CI / release / tooling record | `cicd-and-release/*` |
| `DEV-*` | Known deviation | `known-deviations.md` |
| `UP-*` | Upstream-tracker defect not to reproduce (guard) | `known-deviations.md` |
| `UI-*` | Web screen / screen-group | `web-frontend.md`, `web-frontend/01,03,04,05` |
| `UIR-*` | Web route | `web-frontend/02-navigation-and-routing.md` |
| `UIC-*` | Web shell / layout / component behaviour | `web-frontend/01,03,04,06,08` |
| `UIP-*` | Web player behaviour | `web-frontend/06-player-and-now-playing.md` |
| `UIS-*` | Web client state store / API-client module | `web-frontend/07-client-state-and-api.md` |
| `UIX-*` | Web interaction pattern | `web-frontend/01,04,06,08` |
| `EV-*` | Evidence record | inline `Evidence:` lines (annex-ready) |

## Program identity (observed)

- Product: "Downtify", version `3.16.1`, licence AGPL-3.0. Evidence: `pyproject.toml:4`, `Dockerfile:31`, `README.md:294`.
- One-line purpose: paste a music link, download a correctly tagged file, play it back or serve it. No Spotify account/API key/premium is used for metadata. Evidence: `README.md:12-14`, `docs/how-it-works.md:14-20`.

## Open unknowns (blocking or high-value)

1. **Runtime behaviour under PostgreSQL contention** — the code supports PG but behaviour was only read statically. (blocks any NFR claim)
2. **Exact YouTube anti-bot player-client ordering** — observed in docs; needs confirmation against `downtify/sources/ytdlp/`.
3. **Live external API contracts** (Spotify anonymous endpoint shape, Deezer GraphQL `pipe.deezer.com`, lrclib/NetEase/Kugou) — recorded from code, not verified against live services.
4. **AI/Doctor LLM provider** — provider abstraction exists (`downtify/doctor/ai.py`); the concrete model/endpoint and its data-handling were not fully traced.
5. **Migration fidelity** — `downtify/core/db/migrate_sqlite.py` copying semantics (orphan skipping, checksums) were documented, not executed.
6. **Web UI exact behaviour** — the SPA is now documented (`web-frontend/`), but a few items remain open: the exact responsive breakpoint value (`md`/`48rem`/`900px` appear in different sources), locale-bundle completeness, and whether any global touch gestures exist (none found; recorded as `unknown`). See `web-frontend.md` open questions.

## Change log

- v0.1 — first pass. Framing + behaviour + data + interfaces + integrations + auth + deployment + Rust target. No tree hash recorded (`ctxforge validate` unavailable). Documents `state-machines`, `non-functional-requirements`, `acceptance-criteria`, `cicd-and-release` remain not-yet-investigated.
- v0.2 — all documents in the coverage table generated and seeded into `~/Projects/downtify-rust` (git-init repo: `README.md` + `.ai-context/reconstruction/`). Still not-yet-investigated: `state-machines`, `non-functional-requirements`, `acceptance-criteria`, `cicd-and-release`.
- v0.3 — depth pass for a self-sufficient handoff.
  - `api-contracts.md` **expanded into `api-contracts/`** (16 numbered sub-documents): every operation group now carries per-endpoint request/response shapes, params, status codes and error behaviour, with per-operation sub-ids `API-<GROUP>-<NN>`. Parent `API-01…API-40` group ids unchanged.
  - **New `web-frontend.md` + `web-frontend/`** (8 sub-documents): the previously out-of-scope Vue SPA is now documented as user-visible behaviour — shell, navigation/routing, desktop layout, mobile layout, per-screen inventory, player/Now playing, client state/API map, and shared interaction patterns. New stable-ID prefixes: `UI-*`, `UIR-*`, `UIC-*`, `UIP-*`, `UIS-*`, `UIX-*`.
  - Scope widened: the Vue frontend is in scope (mobile apps remain out of scope).
  - Still not-yet-investigated: `state-machines`, `non-functional-requirements`, `acceptance-criteria`, `cicd-and-release`.
- v0.4 — "smaller footprint, Rust everywhere" pass. Every remaining top-level topic expanded into a folder of numbered sub-documents, and the two storage/cache decisions added to the target:
  - `integration-contracts.md` → `integration-contracts/` (6): `RES-01`..`RES-18` and `INT-01`..`INT-22` preserved verbatim; adds **`RES-19`/`INT-23` = Valkey (PROPOSED, optional)** for cache + ephemeral coordination.
  - `authorization-model.md` → `authorization-model/` (5): `SEC-AUTH-01`..`SEC-AUTH-13` preserved, `-<n><letter>` sub-ids additive.
  - `security-requirements.md` → `security-requirements/` (6): `SEC-01`..`SEC-18` preserved; `SEC-18a` (cookie `SameSite=Lax`/`Secure`) and `SEC-18b` (same-origin CSRF check) **closed**; residuals (`SEC-18c`/`SEC-18e`) recorded.
  - `deployment-architecture.md` → `deployment-architecture/` (6): new `DEP-01`..`DEP-34`.
  - `operational-requirements.md` → `operational-requirements/` (6): `OPS-01`..`OPS-19` preserved, `OPS-20`..`OPS-33` added; cadence summary table.
  - `failure-behavior.md` → `failure-behavior/` (6): new `FAIL-001`..`FAIL-520`.
  - `data-contracts.md` → `data-contracts/` (6) and `rebuild-guide.md` → `rebuild-guide/` (5) and `target-architecture.md` → `target-architecture/` (8).
  - **Storage decision (PROPOSED, `TA-124`/`DEP-26`):** the Rust rebuild defaults to **embedded bundled SQLite**, keeping the observed six file-per-store layout + WAL, with **PostgreSQL optional** behind the runtime switch — the current system already defaults to SQLite, so this is a natural fit, not a compromise.
  - **Cache decision (PROPOSED, `TA-125`/`RES-19`/`INT-23`):** **Valkey** (Redis-wire-compatible) for HTTP ETag, cover/lyrics/Spotify caches, rate limiter, tickets, pairing, presence/sync, WS pub/sub and traffic counters — **optional, no durable state, in-process fallback**; an explicit deviation from the "no sidecars" topology.
  - **Rust-everything (PROPOSED):** `axum`+`tower`+`tokio`, `sqlx`, `lofty`/`symphonia`/`ebur128`, `image`, `fred`/`redis`; retained external tools where no mature Rust equivalent exists (**yt-dlp**, **ffmpeg**, **Deno**).
- v0.5 — "solid coverage" pass. The four remaining not-yet-investigated outputs are generated, closing the coverage table (nothing left to investigate):
  - **New `state-machines.md` + `state-machines/` (6):** every durable/ephemeral stateful entity — download-queue item (wire states `queued`/`downloading`/`done`/`error`, durable failed store `failed`, pause switch `running`/`pausing`/`paused`), library-upgrade run/job states, YouTube statuses, audio replacement, monitor retry backoff, discovery rotation, reconcile sweep, trash lifecycle, Doctor statuses, duplicate-merge, and auth session/device/ticket/pairing/presence/sync/handover. New prefix **`STATE-*`** (`STATE-01`..`STATE-33`).
  - **New `non-functional-requirements.md` + `non-functional-requirements/` (5):** measurable NFRs incl. **benchmarks** (CodSpeed hot-path benches, standalone offline scripts `benchmarks/*.py`, opt-in frontend queue-timing experiment), memory/heavy-job/DB-pool/disk-guard/stream caps, reliability (single process, fail-one-capability, resumable startup, loop isolation), scalability (SQLite file-per-store + WAL vs PostgreSQL, 100k-track rehearsal, DB contention), and privacy/data handling. New prefix **`NFR-*`** (`NFR-01`..`NFR-40`).
  - **New `acceptance-criteria.md` + `acceptance-criteria/` (6):** source-free Given/When/Then scenarios (89 total) with provenance labels, including the hard-parity cases (Subsonic HTTP 200 + `status="failed"`; quota → HTTP 507; every route classified / default-deny; tag byte-parity). New prefix **`AC-*`** (`AC-101`..`AC-617`, per-file hundred bands).
  - **New `cicd-and-release.md` + `cicd-and-release/` (5):** CI pipeline and quality gates (Test on SQLite **and** PostgreSQL, Ruff, frontend Vitest, Docs, Smokeshow coverage threshold, CodSpeed, Codeflash), container build and release (release-triggered multi-arch Buildx, Docker Hub + GHCR, tag strategy, OCI annotations), versioning/changelog/release-highlights, developer tooling (Makefile targets, local run/lint/test, docs toolchain, benchmark runners, DB helpers), and repository automation (Dependabot, CODEOWNERS, labeler, stale, templates, SECURITY policy). New prefix **`CICD-*`** (`CICD-01`..`CICD-40`). This is the "docker and so on" area the maintainers asked for.
  - **Solidity check:** `.ai-context/` previously held only `reconstruction/`; every output listed in the coverage table is now `generated`, so the package is complete against the documented catalog. No `not-yet-investigated` outputs remain.
- v0.6 — implemented-rebuild-frontend status pass.
  - **`target-architecture/08-frontend-target-and-migration-path.md`** gains an **observed** status record for the shipped rebuild frontend (`~/Projects/downtify-rust/frontend`), recorded as new ids `TA-812`–`TA-818`, plus a feature-goal scorecard. It answers the six goals the maintainers asked about: **SSG** (`vite-ssg` prerenders the app shell only; `/` hydrates, deeper routes are SPA — `TA-812`), a **shared JSON config** generated for both sides but consumed by Vue at build time only, with no runtime hydration (`TA-813`), the **View Transition API** being absent (`TA-814`), **PWA zoom suppression** present in source but stripped from the prerendered shell (`TA-815`), the **optimisation** posture with two config defects (`TA-818`), and a **player** designed against the original's flakiness — single audio element, gesture unlock, Media Session re-assert, one-ahead prefetch, Range-safe service worker (`TA-816`, `TA-817`).
  - **`known-deviations.md`** gains `DEV-13` (the SSG prerender strips `maximum-scale`/`user-scalable`/`viewport-fit`, so the served shell loses the input-autozoom guard) and `DEV-14` (the shared config's Vue half is build-time only; `process.env` is blanked so its documented overrides are dead; `WS_PROTOCOL` has an operator-precedence bug).
  - Scope note: these rows describe the **implemented rebuild repository**, distinct from the original-system investigation and from the (still PROPOSED) target design.
- v0.7 — accepted frontend fixes pass (2026-12-24, rebuild). Four of the six observed frontend goals are brought to **met** on the Vue side; the Rust-side remainder is sequenced as `RG-STEP-11`.
  - **`DEV-13` resolved** — the app now mounts through `ViteSSG(..., { useHead: false })`, so vite-ssg installs no head manager and the prerendered `dist/index.html` keeps the full viewport (`viewport-fit=cover, maximum-scale=1, user-scalable=no`); a second guard gives form fields a 16px minimum under `@media (pointer: coarse)` so a tapped input cannot auto-zoom. Verified in the shipped `dist/index.html`.
  - **`DEV-14` resolved** — `frontend/src/config.ts` now imports the generated `app-config.ts` and hydrates `API_PREFIX`/`WS_PATH` at run time (consumed by `model/api.js`'s `socketURL()`); `WS_PROTOCOL` is parenthesised (`process.env.WS_PROTOCOL || (locationIsHttps() ? 'wss:' : 'ws:')`); `vite.config.ts`'s `define` no longer blanks `process.env`, so the documented overrides are live again.
  - **View Transition API added** — `frontend/src/router/viewTransition.js` wires `document.startViewTransition` route-keyed (fires only on a `viewKey` change), honours `prefers-reduced-motion`, and degrades to the existing `page` transition; `motion.css` carries the cross-fade keyframes.
  - **`target-architecture/08`** revised: `TA-813`/`TA-814`/`TA-815`/`TA-818` now read as **resolved**, the feature-goal scorecard shows goals 2/3/4 met (goal 5 good, one open build-timing warning), and `Q-8104` records the Vue-side resolution while keeping the Rust-server alignment open.
  - **Rust work documented** — new `RG-STEP-11` in `rebuild-guide/02-build-order.md` sequences the **Rust/server** alignment with the same shared config (`server.apiPrefix`, `server.wsPath`, and the `.env`/env precedence), per the maintainers' instruction that all Rust work be captured as `RG-STEP-{NN}` (no `.rs` file was edited).
- v0.8 — Subsonic bridge client-parity pass (2026-12-24, rebuild). Cloned the first-party client **Substreamer** (`~/Projects/substreamer`, React Native) and diffed the Subsonic/OpenSubsonic surface it exercises against the original-system contract (`api-contracts/15-subsonic.md`, `API-31`), to record the capabilities the original server did not fully leverage.
  - **`rebuild-guide/02-build-order.md`** — `RG-STEP-09` (Subsonic bridge) now carries an explicit **Status: Open — not started** (no `subsonic` module and no `/rest/<method>` route in `crates/`; only `POST /api/auth/subsonic` exists) and a **client-driven gap checklist** (`RG-SUB-01`…`RG-SUB-08`): `updatePlaylist` ignoring `public`/`comment`, `getPlaylists` not surfacing other users' public playlists, the stubbed share family (`getShares`/`createShare`/`updateShare`/`deleteShare`), missing OpenSubsonic extensions (`playQueueByIndex`, `playbackReport`, `transcodeOffset`), `getUser` role fields, `getLyricsBySongId` reachability, `changePassword`, and the podcast / internet-radio / video bridges — plus a "not gaps" list of the `API-31` methods that only need building.
  - **`api-contracts/15-subsonic.md`** — a new **Client-driven extension gaps** subsection records the same, so the contract itself flags the surface a real client needs beyond the original.
  - **Observed client workaround recorded** — a maintainer reports that turning a playlist into an **album** makes it appear in a client's **Recently Added** (`getAlbumList2 type=newest`), used to surface playlists in Substreamer while `RG-SUB-01`/`02` are open. Logged as an emergent semantics mismatch (not contract) in `02-build-order.md` (`RG-STEP-09`) and `15-subsonic.md` (+ new `Q-5`).
  - No `.rs` file was edited; this is a tracking update only.
- v0.9 — Subsonic multi-user & client-conformance pass (2026-12-24, rebuild). A second maintainer finding (a cross-user playlist-name collision) traced to a global-name data model, plus a request to track a *client-conformance* test suite against Substreamer.
  - **`known-deviations.md`** — new **`DEV-15`**: playlist names are a **single global namespace** (`playlists` keyed on `name`; `user_id` is only a column), so two users cannot hold the same name; compounded by `DEV-02` (a failed Subsonic call is HTTP 200), a client reads the rejection as **success**.
  - **`rebuild-guide/02-build-order.md`** — `RG-STEP-09` gap table gains **`RG-SUB-09`** (global playlist-name collision).
  - **`api-contracts/15-subsonic.md`** — the client-driven gaps list gains the playlist-name-collision bullet.
  - **`rebuild-guide/04-verification-and-acceptance.md`** — new acceptance record **`RG-VER-15`** "Client conformance (Substreamer × Downtify)": a two-user, client-driven contract suite (`CT-01`…`CT-07`) covering name collisions, public playlists, shares, cross-device resume, roles, Recently Added, and 200-error parity.
  - No `.rs` file was edited; this is a tracking update only.
- v0.10 — Public-playlist visibility pass (2026-12-24, rebuild). A maintainer logged in as a second user and found the native web app shows them only their own playlists — a `public` playlist is not surfaced to other ordinary users, on **either** surface.
  - **`known-deviations.md`** — new **`DEV-16`**: `public` playlist visibility is not honoured for other non-admin users on the native surface; combined with `RG-SUB-01`/`02` the `public` state is inert on both surfaces. Rebuild rule: one authoritative visibility store shared by the native API and the Subsonic bridge, reflected both ways. Also added a **checked-and-consistent** note that an admin correctly sees all playlists.
  - **`rebuild-guide/02-build-order.md`** — `RG-SUB-01` / `RG-SUB-02` strengthened to require the same authoritative visibility across surfaces.
  - **`api-contracts/15-subsonic.md`** — the `public`-flag gap bullet now notes the native surface shares the defect.
  - **`rebuild-guide/04-verification-and-acceptance.md`** — `RG-VER-15` `CT-02` made **cross-surface** (public via Subsonic shows in web and vice versa) and a new **`CT-08`** asserts an admin sees all playlists.
  - No `.rs` file was edited; this is a tracking update only.
- v0.11 — Shared-playlist authorization pass (2026-12-24, rebuild). A maintainer shared a playlist from Downtify to another user: it **appears** in Substreamer (sharing works), but Substreamer also offers the sharee **delete** — it gates edit/delete on the playlist's `owner`, and a missing `owner` reads as "mine".
  - **`known-deviations.md`** — new **`DEV-17`**: playlist listings omit `owner`, so a non-owner is invited to delete/edit. Rebuild rule: emit `owner` on every playlist **and** keep `deletePlaylist`/`updatePlaylist` owner-only. Also added a **checked-and-consistent** note that explicit sharing does propagate to a Subsonic client.
  - **`rebuild-guide/02-build-order.md`** — `RG-STEP-09` gap table gains **`RG-SUB-10`** (missing `owner` + owner-only delete).
  - **`api-contracts/15-subsonic.md`** — new gaps bullet: playlist `owner` must be emitted; owner-only delete/update.
  - **`rebuild-guide/04-verification-and-acceptance.md`** — `RG-VER-15` gains **`CT-09`** (a sharee cannot delete; `owner` is present).
  - No `.rs` file was edited; this is a tracking update only.
- v0.12 — Shared-playlist *leave* refinement (2026-12-24, rebuild). A maintainer proposed that a sharee's "delete" should remove the playlist only from **their** side while the **owner** sees **which** user removed it — validated as the correct model and recorded as a refinement of `DEV-17`.
  - **`known-deviations.md`** — `DEV-17` gains a **refinement**: a non-owner's `deletePlaylist` is a self-scoped **leave/unfollow** (drop from that caller's `shared_with_me` only), never a destroy; it MUST be attributable via an activity entry (`SEC-12f`) so the owner sees which user left; a leave is not a blacklist; editor delete resolves the same way. Grounded in `SEC-AUTH-10d` and `SEC-12f`.
  - **`rebuild-guide/02-build-order.md`** — `RG-SUB-10` fix column now states the downgrade-to-leave rule and its attribution requirement.
  - **`rebuild-guide/04-verification-and-acceptance.md`** — `CT-09` rewritten: B's `deletePlaylist` removes the playlist from B's listing only, keeps it for A and other sharees, records an activity entry naming B, and must not block a later re-share.
  - No `.rs` file was edited; this is a tracking update only.
- v0.13 — A leave must not de-publicise a playlist (2026-12-24, rebuild). A maintainer reported that when one of the users seeing a **public** playlist removed it on their side, Downtify stopped treating the playlist as public and rewrote it as a `shared` list of the remaining users.
  - **`known-deviations.md`** — new **`DEV-18`**: a sharee's leave rewrites `public` into an enumerated `shared` list. Rebuild rule: a leave is a **per-user opt-out** (`followed:false` / *Show public playlists*) and MUST leave the owner's `visibility` unchanged; membership is never materialised; only the owner may change visibility (`API-09-13`). Grounded in `API-20-13`/`API-20-14`.
  - **`rebuild-guide/02-build-order.md`** — `RG-STEP-09` gap table gains **`RG-SUB-11`**; the `RG-SUB-01`…`RG-SUB-11` range is now current.
  - **`api-contracts/15-subsonic.md`** — the `public`-flag gap bullet now states a leave must not rewrite `public` into an enumerated `shared` list; tracked-range bumped to `RG-SUB-11`.
  - **`rebuild-guide/04-verification-and-acceptance.md`** — `RG-VER-15` gains **`CT-10`** (a public playlist stays public after a leave; a user added later still sees it).
  - No `.rs` file was edited; this is a tracking update only.
- v0.14 — Upstream issue triage (2026-12-24, rebuild). The Python project's public tracker (`henriquesebastiao/downtify`) was triaged for defects the Rust rewrite must not reproduce; Windows-only and docs-only reports were dropped.
  - **`known-deviations.md`** — new section **"Upstream issue tracker — defects not to reproduce"** with `UP-01`…`UP-10`, each cross-checked against `crates/`/`frontend/`. Notable: `UP-01` (#902 path component >255 bytes — **no byte-length cap exists in Rust**, so the same failure is live); `UP-02` (#854/#709 library-hit linking is deferred); `UP-03` (#692 playlist delete removes shared audio); `UP-06` (#851 podcast 403 — **already covered** by the shared `HttpClient` UA).
  - No `.rs` file was edited; this is a tracking update only.
- v0.15 — Progress checkpoint + a git-ignored remaining-work log (2026-12-24, rebuild). A maintainer asked how far the rebuild has come and for a place the coder always logs what is left.
  - **`rebuild-guide/02-build-order.md`** — `RG-STEP-09` **Status** corrected from *"Open — not started"* to **Built**: the `subsonic/` module and `routes/subsonic.rs` exist and are mounted at `lib.rs:407`; the outstanding work is only the `RG-SUB-01`…`RG-SUB-11` client-parity gaps. Progress estimate ≈ **90%** of the `RG-STEP-01`…`RG-STEP-11` sequence (`01`–`08` built, `09`/`10` built with open gaps, `11` open).
  - **`.checkpoint.md`** (repo root, **git-ignored** via `.gitignore`) — new local log where the coder records the outstanding work at the end of every pass: the open build-order step, the `RG-SUB-*` gaps, and the `UP-*` guards.
  - No `.rs` file was edited; this is a tracking update only.
- v0.16 — Python test-suite parity as the coverage floor (2026-12-24, rebuild). A maintainer asked that `.ai-context` carry the **full** Python test coverage so the Rust rebuild can reach **1:1**, and then exceed it by covering the bugs raised earlier.
  - **`rebuild-guide/06-python-test-parity.md`** — new doc: the inventory of the upstream Python suite (`tests/**`, ≈338 modules = ≈279 top-level + `tests/db/` 14 + `tests/pg/` 43 + 2 benchmarks) and the **module → Rust crate → `RG-VER-*` mapping**, plus the "beyond Python" extras (client `CT-*` cases, `UP-*`/`DEV-*` regressions). How the suite ran (two backends, coverage, codspeed) is recorded too.
  - **`rebuild-guide/04-verification-and-acceptance.md`** — new acceptance record **`RG-VER-16`** (Python test-suite parity, 1:1 baseline); acceptance scope widened to `RG-VER-01`…`RG-VER-16`; a compatibility bullet makes "Python coverage is the floor, not the ceiling" explicit.
  - **`.checkpoint.md`** (git-ignored) — new `RG-VER-16` ledger section so the acting session records which modules are mapped and which remain; `02-build-order.md` now states the log convention.
  - No `.rs` file was edited; this is a tracking update only.
- v0.17 — Manual-only CI, GHCR container setup, and the coverage policy stated (2026-12-24, rebuild). A maintainer fixed the release model (no automatic test CI; everyday coverage runs locally) and asked for the container to be set up for the **UGREEN NAS DH4300** (aarch64).
  - **Coverage policy (stated):** our coverage = the Python coverage **plus more** — the only accepted route to parity. Recorded in `rebuild-guide/06-python-test-parity.md`.
  - **New files:** `Dockerfile` + `.dockerignore` — one multi-stage image (Rust `downtify-cli` binary + SSG SPA + `ffmpeg`, under `tini`), built for `linux/amd64` and `linux/arm64`.
  - **New (manual-only):** `.github/workflows/test-coverage.yml` (the **final** coverage gate) and `.github/workflows/docker-image.yml` (multi-arch build → **GHCR** `ghcr.io/<owner>/<repo>`). Both are `workflow_dispatch` only — no `push`/`pull_request`/`release` triggers.
  - **`known-deviations.md`** — new **`DEV-19`** records the deliberate, tracked departure from `CICD-01` (test on every push/PR) and `CICD-13` (image on a published release).
  - No `.rs` file was edited; this is a tracking update only.
- v0.18 — Context-coverage & analyzer-gap note (2026-12-24, rebuild). A maintainer asked whether the rebuild relied on the Python source or on `.ai-context` alone, and for the gaps the analyzer missed, to be re-used to improve `~/Projects/ctxforge`.
  - **How the rebuild consumed the package (finding):** it did **not** rely on `.ai-context` alone. The package is the plan/ID-tracking layer (commits name `RG-STEP-*`, `TA-*`, `EXT-*`, `RES-09`, `API-*`); the original Python source is the ground truth each slice ports (commit bodies cite `downtify/monitor/core.py`, `downtify/sources/slskd.py`, `web/app.py:746`, …). The package was seeded whole in the first commit `31a6401`.
  - **New `rebuild-guide/07-context-coverage-and-analyzer-gaps.md`** (meta; no contract IDs): how the package was produced (the `ctxforge` CLI never ran — agent-authored) and consumed, coverage gaps `G-1`…`G-4`, and six `ctxforge` recommendations (evidence-path validation, schema/DDL extraction, route reachability, behaviour-surface inventories, coverage ledger, owned unknown register).
  - **Confirmed gaps:** `G-1` `metadata/listenbrainz_playlists.py` uncovered (silent); `G-2` `API-30` WebSocket frame contract promised but never written (internal contradiction at `api-contracts/01:25` vs `:184`); `G-3` evidence-path defect (below); `G-4` declared-open `Q-*` unknowns (already tracked).
  - **`failure-behavior/02-library-and-download-failures.md`** — corrected an evidence-path defect: three citations of `downtify/library/hand_replaced.py` → `downtify/upgrade/hand_replaced.py` (the module's real home, already correct in `data-contracts/01`).
  - No `.rs` file was edited; this is a tracking update only.
