# Context coverage & analyzer gaps (method note)

> **Status:** a *meta* note about this package and the tooling that produced it —
> **not** a behavior contract, and it defines no `CAP-*`/`API-*`/… IDs. It records
> (a) how the reconstruction package was actually produced, (b) how the Rust
> rebuild consumed it, (c) the coverage gaps found by re-checking the Python
> source against the specs, and (d) concrete improvements for the `ctxforge`
> tool. It exists so the package can be re-used to improve `~/Projects/ctxforge`.

## 1. How this package was produced

- The `ctxforge` CLI **never ran** for this investigation. `index.md` (Tooling
  note) records that the CLI "was not available in this environment, so this
  investigation was performed by direct static reading (per SKILL.md rule 10). No
  project code was executed." The package is therefore **agent-authored from
  reading the source**, not tool-generated.
- What `ctxforge` *would* have contributed is file/manifest level only
  (languages, manifests, declared dependency groups, regex route patterns,
  path-based topic signals, docs and config lists). It does not parse schemas,
  build call graphs, or extract behaviour, rules or contracts — so every
  behaviour statement here necessarily came from an agent reading files.
- Consequence: coverage quality depends on the agent, and the gaps below are
  **agent misses**, not tool limits. They are exactly the misses a first-class
  tool should catch.

## 2. How the rebuild consumed it

Evidence: the commit history of `~/Projects/downtify-rust` (48 commits).

- The package was **seeded in the first commit**, `31a6401` ("feat: Rust
  workspace foundation (RG-STEP-01/02)"), which adds all of
  `.ai-context/reconstruction/**`.
- Every rebuild commit names its governing `.ai-context` IDs — `RG-STEP-04`,
  `TA-205`, `EXT-16`, `RES-09`, `API-04`, `API-09-10`, `RG-VER-01`, …
- The commit bodies **also cite the Python module** each slice ports, by path —
  e.g. `downtify/monitor/core.py`, `downtify/sources/slskd.py`,
  `downtify/metadata/spotify.py`, `downtify/web/routes/monitor.py`,
  `downtify/playlists/names.py`, `web/app.py:746`.

**Conclusion:** the rebuild did **not** rely on `.ai-context` alone. It used the
package as the *plan and the ID/tracking layer*, and the original Python source
as the *ground truth* for each port. The package is a map, not the territory —
which is why closing the gaps below matters before the source is deleted.

## 3. Assessment method

Enumerate the Python package (`~/Projects/downtify/downtify/`, ≈289 module files
across 17 subpackages plus `web/routes/`), then check each area against the
specs. Behaviour-level coverage is high; the raw module count overstates the
gap because most uncovered modules are intentional implementation detail
(service layers, framework glue, utilities) that a source-free behaviour spec
should omit.

## 4. Well covered

Auth/authorization (`auth/`), download pipeline & queue (`downloads/`), library
catalogue (`library/`), playlists (`playlists/`), the Subsonic bridge
(`subsonic/`), monitor/watch (`monitor/`), Doctor + AI (`doctor/`), the upgrade
system (`upgrade/`), streaming & playback sync (`player/`), discovery
(`discovery/`), integrations (`integrations/`), the maintenance coordinator
(`maintenance/`), core infrastructure (`core/`), tagging (`tagging/`), and the
whole web API surface (`web/routes/`, 43 files → `api-contracts/`).

## 5. Confirmed gaps

### `G-1` — `metadata/listenbrainz_playlists.py` is uncovered (silent)

The ListenBrainz **playlist-fetch module** has no coverage: no `api-contracts/`,
`integration-contracts/`, `RES-*`/`INT-*` entry, and no `Q-*` open question. The
discovery rotation that consumes it *is* documented (`STATE-19`, `OPS-10`), so
this is an uncovered **producer**, not an uncovered feature — the rotation is
specified but its ListenBrainz playlist source contract is not. This is the one
gap with no mention anywhere in the package.

### `G-2` — `API-30` (WebSocket live channel) is promised but never written

`api-contracts.md` lists `API-30` as "generated (in 01)", and
`api-contracts/01-system-health-and-conventions.md:184` says the channel is
"documented in full as `API-30`" — yet the same document (:25) says the channel
is "**out of scope** … and only referenced here", and the only content is a
short reference block (:181-189). The frame **envelope and payloads**
(`library_changed`, queue/device change pushes, `sync_state`, presence) are
scattered across `business-workflows.md:15`, `functional-capabilities.md`
(`RULE-12`, `RULE-23`) and `api-contracts/03`, but never consolidated as a
contract. The WS channel is load-bearing for the SPA, so a rebuild needs the
frame set enumerated. **Internal contradiction to fix.**

### `G-3` — Evidence-path defect: `hand_replaced.py` cited under the wrong package

Three citations in `failure-behavior/02-library-and-download-failures.md` point
at `downtify/library/hand_replaced.py`. The module does **not** exist there; it
lives at `downtify/upgrade/hand_replaced.py` (as `data-contracts/01` correctly
cites). A capture error that proves specs can cite a non-existent path.

### `G-4` — Declared-open unknowns (already tracked, not new gaps)

These are honestly recorded as `Q-*` and are *not* silent misses, but they block
a fully source-free rebuild until resolved: `Q-4` (`true_quality` verdict
vocabulary, `state-machines.md:126`), `Q-5` (auth rate-limiter window/limit
values, `state-machines.md:129`), plus `index.md`'s program-level unknowns
(PostgreSQL contention, yt-dlp anti-bot client ordering, live external API
shapes, the AI/Doctor provider, migration fidelity).

## 6. Recommendations for `ctxforge`

Grounded in the gaps and defects above:

1. **Evidence anchors with path validation.** `G-3` shows prose evidence can
   cite a non-existent module. Emit and re-check `file:line` anchors (the package
   already cites `path:line` inline) so drift and typos are caught automatically.
2. **Schema / DDL extraction.** The package needed column-level schema
   (`data-contracts/01` cites `schema/library_a.py`); a facts-only tool cannot
   parse SQL or ORM definitions. A migrations/schema extractor (tables, columns,
   keys, constraints) removes a whole hand pass.
3. **Route reachability & mount order.** `extract` finds route-declaration
   patterns but cannot prove a route is mounted or reachable; the spec had to
   trace the mount order by hand (`web/app.py`, `web/routers.py`). Add a
   mount/reachability pass.
4. **Behaviour-surface inventories.** WS event/frame sets (`G-2`), background
   loops with cadences, and the env/config surface are load-bearing but invisible
   to a manifest-level tool. A generic "channels + loops + config" inventory
   would surface them.
5. **Coverage ledger per module.** This exercise (module ⇄ spec mapping) was done
   entirely by hand; a first-class coverage report would make gaps visible
   instead of inferred — including silent ones like `G-1`.
6. **Own the unknown register.** The package's `Q-*` registers are a strength; the
   tool could store, carry and re-check them instead of leaving them as prose.

## 7. Evidence index

| Claim | Evidence |
| --- | --- |
| CLI not run; agent-authored | `index.md` (Tooling note) |
| Package seeded in commit 1 | `git show --stat 31a6401` |
| Rebuild cites Python paths | commit bodies, e.g. `git log --format=%b` |
| `G-1` uncovered | `downtify/metadata/listenbrainz_playlists.py`; no spec match |
| `G-2` thin | `api-contracts/01:25,181-199`; `api-contracts.md:80` |
| `G-3` wrong path | `failure-behavior/02:158,203,227` vs `downtify/upgrade/hand_replaced.py` |
| `G-4` unknowns | `state-machines.md:126,129`; `index.md` (Open unknowns) |
