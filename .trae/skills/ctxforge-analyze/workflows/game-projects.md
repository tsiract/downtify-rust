# Investigate a game project

Use this workflow when `ctxforge extract` reports a `game` kind, or when the user says the project is a game.

## Confirm the shape

Run `ctxforge extract --tag game [DIRECTORY]`. Record the engine marker and its version when it is in configuration. Then list the scenes, levels, assets and data tables. A large asset folder is not a behavior: it is input to behavior.

## Engine variants: Unity and Unreal

- **Unity** — the engine version is in `ProjectSettings/ProjectVersion.txt`, scenes are `*.unity`, and package dependencies are in `Packages/manifest.json`. In a shipped build, a Mono `Assembly-CSharp.dll` still carries managed metadata; an IL2CPP build keeps `global-metadata.dat` and native `libil2cpp`. Read scene wiring, not the scene bytes.
- **Unreal** — the engine association is in the `*.uproject`; modules are under `Source/`, settings under `Config/`, and assets under `Content/` (packaged as `.pak` in a build). Blueprints store logic as data: name the rule first, then read the graph as behavior, and mark anything you cannot read as unknown.

## Shipped build with no source

When `ctxforge extract` finds only compiled artifacts — it reports the `binary-artifact` purpose, and a game build often shows `game-archive` (`.pak`, `.rpf`, `.uasset`, `.umap`) or `native-binary` — there is no scene or Blueprint to read. The rebuild is then an **assembly, metadata and runtime reverse**, not a source reading. Name the entry executable, disassemble or inspect metadata for structure and imports, and get runtime behavior from observation with the user's approval. Follow `references/17-reverse-engineering-pattern.md`; mark every unresolved rule as unknown.

### Xbox Series title to PC (LarpCity)

An **Xbox Series** build is reported as `xbox-series` (kind `game`) because its entry executable is `game_scarlett_master.exe`. The unpacked folder also holds `.rpf` archives (`appdata0.rpf`, `common.rpf`, `levels.rpf`, …) and `data\ttdb\graphics\ttdb_graphics.ttpf`. **LarpCity** (`github.com/larpcity/larp`, a modified **VIctory** build) is a **D3D12 compatibility layer**, not an emulator: it answers the title's OS and runtime calls and translates D3D12, shaders, audio and input to PC equivalents, running the user's own files natively.

- Treat the compatibility layer as an **external tool record** (`EXT-*`), with its name and version (for example LarpCity `v1.2.4`); record its packaging contract (`larp.exe`, the `Larp\` folder, `settings.ini`, `LARP_*` variables) as what the runtime requires, not as the title's behavior.
- Cite the game directory and the runtime's documented requirement (the `.rpf` set and the `34,411,776`-byte `ttdb_graphics.ttpf`) as requirements, and state that the layer ships no game files.
- The save container is an Xbox save format under `data\7952987A\` (`saves\` and `storage\`, default `%LOCALAPPDATA%\larp\data\7952987A\`) and is shared across VIctory-derived layers, so record save migration as copying **both** folders to exactly that level.
- The gameplay rules, win/loss conditions, economy and persistence come from **observation** of the running title and from any assets you legitimately read, never from guessing the disassembly. Label static and runtime evidence separately.

## Where the behavior lives

1. **Game states.** Main menu, loading, playing, paused, failed, completed, and every transition with its trigger.
2. **Rules.** Win and loss conditions, scores, progression, unlocks, difficulty changes, timers and resource economy. Write each as a rule with a condition and an outcome.
3. **Input.** Controls per device, remapping, input during pause or cutscene, and behavior with no input.
4. **Entities and systems.** Player, enemies, hazards, items and spawn logic, written as observable behavior, not as engine classes.
5. **Persistence.** Save slots, what is saved, save versioning, corruption handling, and what happens to a save from an older version.
6. **Content pipeline.** Scene and level data, localization, asset loading, and how new content is added without changing code.
7. **Platform features.** Achievements, leaderboards, cloud save, in-app purchase, controller support and store compliance.
8. **Runtime requirements.** Frame-rate targets, load times, memory and disk limits, and the platforms that are supported.

## Typical third-party services in game projects

Record as `EXT-*` plus technology record: store and platform services, achievements and leaderboards, multiplayer or relay servers, cloud save, analytics, crash reporting, payment, advertising and moderation. For online play, record the authority model: which side decides the result. That choice is a contract, not a detail.

## Traps

- A scene file can contain both data and logic. Do not copy scene content. Extract the rule that uses the data.
- Randomness and timing change outcomes. Record the seed or scheduling rule when it affects fairness or reproducibility.
- Difficulty and balance values are requirements when players depend on them. Record the values and where they live, and mark them as tunable.
- A prototype folder, a test level or a disabled mode is not a shipped capability. Mark it.

## Minimum output

`product-overview.md`, `functional-capabilities.md`, `business-workflows.md`, `business-rules.md`, `state-machines.md`, `data-contracts.md`, `failure-behavior.md`, `non-functional-requirements.md` and `acceptance-criteria.md`, plus `external-services.md` when services exist. Acceptance scenarios must cover a full session from start to completion, including failure.
