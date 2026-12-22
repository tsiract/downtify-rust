# The reverse-engineering pattern (REA-aligned)

Context Forge is a **context-creation** project whose centre of gravity is **reverse engineering**: it turns an existing system into evidence-backed specifications another team can rebuild, without the original code. This reference fixes the *pattern* every investigation follows so the result is reproducible, traceable and hard to hallucinate.

The discipline below is adapted from **REA — "Reverse Engineer Anything"** (`https://github.com/morluto/rea`), a companion skill and MCP server for shipped-artifact analysis. Context Forge adopts REA's evidence method; it does not vendor REA and does not require it for source-repository work.

## When the pattern applies

Use this pattern for any claim that depends on evidence you must inspect rather than assume:

- An existing source repository you must describe for a rebuild.
- A **shipped artifact** whose behavior is not established by available source: native binaries, managed assemblies (.NET PE), Electron/JavaScript bundles (ASAR), archives, Bun `--compile` or Deno `compile` outputs, Apple bundles, Android APK, firmware/UEFI.
- A requested comparison with runtime behavior the source alone cannot prove.

For **ordinary source-repository architecture analysis**, use the normal repository tools and this skill's own references; only bring in REA when a target is a built artifact or the question needs decompilation or runtime observation.

## The five evidence rules

1. **Label every conclusion `observed`, `inferred` or `unknown`.** Observations come from evidence you cite; inferences are reasoning over that evidence; unknowns are named gaps. Never present an inference as an observation.
2. **Cite an Evidence ID for every material statement.** A statement without a traceable ID is worse than an honest gap. Keep the ID stable so later passes and parallel workers can reuse it.
3. **Static analysis never observed execution.** Say "the code path implies X", not "the app does X at runtime". Runtime claims need runtime evidence.
4. **Keep the finding ledger.** Maintain a concise ledger that links each conclusion to: its Evidence IDs, confidence, evidence type (static / config / documentation / runtime / developer-confirmed), the search boundary you searched, and the remaining unknowns.
5. **Preserve limitations and partial coverage.** A bounded search stays bounded; a large target stays partially covered. Do not describe a broad investigation as complete while required questions are open.

These mirror the labeling already required by `references/01-investigation-and-evidence.md`; this reference adds the artifact-grade version.

## Work summary-first

Start with the smallest result that answers the question and expand only where a specific question remains open.

- Prefer a **summary** result first; request **complete** detail only when the dossier must travel.
- When a producer retains a full record under a `parent_evidence_id`, reuse that reference instead of repeating the analysis.
- Do not repeat an identical analysis or a rejected call without a changed input or a resolved blocker.
- For a large artifact whose size is unknown, request a layout/module summary before drilling into the graph.

Context Forge follows the same rule: `ctxforge pack` gives a bounded reading set, and a RAG `query` returns a bounded hit list with scores rather than the whole store.

## Route by format, then continue past the route

Recognize the artifact's shape before choosing a tool, because the route changes the evidence type:

| Shape | Route | Evidence you can cite |
| --- | --- | --- |
| Native binary / firmware | native disassembly/entropy/YARA | offsets, SHA-256, layout |
| Managed .NET PE | managed-assembly inspection | type/method metadata |
| Electron / ASAR / JS bundle | JavaScript application analysis | module graph, feature traces |
| Apple bundle / Android APK | bundle/APK inventory and static references | declarations, resources |
| Archive / packaged (`--compile`, `compile`) | archive extraction | member inventory, entry points |

### Framework and runtime routes (Qt, Unity, Unreal, .NET)

Four shapes recur in real repositories and shipped builds. They route the same
way REA routes a target format: **read the marker, cite the evidence, then state
what the marker does not prove.** `ctxforge extract` labels each with a platform
`id` (`qt`, `unity`, `unreal`, `dotnet`) and the note it returns; the routes below
add what to inspect and what stays unknown.

| Shape | Route | Evidence you can cite | What it does not prove |
| --- | --- | --- | --- |
| Qt desktop application | Qt project, resource and form inspection | `*.pro` / `*.pri` (qmake) or a CMake target with `find_package(Qt…)`; `*.qrc` resources; `*.ui` forms; `qml/` modules; translation files | widget or QML behavior, which targets are actually built, or the installed Qt version |
| Unity project or build | IL2CPP / Mono and asset inspection | `ProjectSettings/ProjectVersion.txt`, `Assets/`, `Packages/manifest.json`, `*.unity` scenes; for a build, `Assembly-CSharp.dll` (Mono) or `global-metadata.dat` (IL2CPP) read as bytes | gameplay rules, scene wiring or serialized values without reading the assets |
| Unreal project or build | descriptor, module and asset inspection | `*.uproject` / `*.uplugin`, the engine association, `Source/` modules, `Config/`, and the `Content/` asset or `.pak` inventory | Blueprint or gameplay logic, map layout, or cooked asset contents |
| .NET project, solution or assembly | managed-assembly inspection | `*.sln`, `*.csproj` / `*.fsproj` / `*.vbproj` with `TargetFramework` and `PackageReference`; from a managed PE, type and method metadata, CIL and embedded resources | runtime behavior, whether a declared package is used, or which build shape (web, desktop, service) ships |

Newer runtime variants route through the same marker: `global-metadata.dat`
alone is an IL2CPP Unity build; `.pak`, `.umap` and `.uasset` are Unreal; `qml/`,
`*.ui` and `*.qrc` are Qt; a `*.deps.json` or single-file host beside a managed
assembly is still .NET. All four are **static** routes: reading a descriptor,
manifest or assembly never executes the target.

**Continue when no route recognizes the file.** A format refusal means *no route read the file*, not that it is unanalysable:

1. Start from the file bytes and the leading bytes; identify the magic from published specifications where you can.
2. Measure byte entropy and run any matching rules; entropy is byte distribution only — it does not prove plaintext, compression or encryption.
3. When no tool fits the next step, continue with **read-only** local means (hex dump, `strings`, a short script). **Never run the target.**
4. Cite offsets and the SHA-256; label each fact observed, derived or inferred. Do not present a guessed layout as parsed.
5. Offer a format request with the leading bytes, the layout found and where the samples come from.

## When only binaries are present (no source)

`ctxforge extract` labels a folder that contains **only compiled or packaged
artifacts** with the purpose `binary-artifact` and the notes below. `ctxforge`
does not read the bytes; the names are a routing hint, and the honest statement
is that **no source was found** — not that the system is unanalysable. This is the
normal shape of a **games reverse** (a shipped title with no code beside it), a
vendor drop of a desktop or server binary, or a console title brought to PC.

| What `ctxforge` reports | `id` | What the name proves | What it does not prove |
| --- | --- | --- | --- |
| Compiled executable or library | `native-binary` (`.exe`, `.dll`, `.so`, `.dylib`, `.elf`, `.com`, `.wasm`) | a compiled artifact with no source beside it | managed versus native, target platform, or any behavior |
| Installable package or bundle | `binary-package` (`.msi`, `.dmg`, `.deb`, `.rpm`, `.apk`, `.ipa`, `.appx`, `.msix`, `.nupkg`) | a packaged build | unpacked layout or contents; unpack to a bounded member inventory first |
| Packed game archive or asset bundle | `game-archive` (`.pak`, `.rpf`, `.unity3d`, `.assets`, `.bundle`, `.pck`, `.uasset`, `.umap`, `.wad`, `.vpk`) | packaged content | the contents; routes to format-specific extraction, not to reading |
| Xbox Series game build | `xbox-series` (`game_scarlett_master.exe`) | a console build by its entry executable name | that it runs anywhere by itself; see the LarpCity route below |
| Managed runtime descriptor | `dotnet` (`.deps.json`, `.runtimeconfig.json`) | a .NET host beside an assembly | whether the build is framework-dependent or self-contained |

When only binaries are present, **the rebuild is mainly an assembly, metadata and
runtime exercise, not a source reading exercise**:

1. **Orientation first.** Confirm which artifacts exist and which is the entry
   binary. A lone `game-archive` or `binary-package` routes to extraction; a lone
   executable routes to disassembly and metadata inspection.
2. **Static, then runtime.** Disassemble or inspect metadata for structure,
   strings and imported calls, and cite offsets and hashes. Runtime claims need
   runtime observation (a debugger, a trace, the user running the target); never
   present a static reading as observed behavior.
3. **Behavior still wins.** The output is the same document set — capabilities,
   rules, state, contracts, failure behavior. The evidence type is
   `static`/`runtime` rather than `source`, and every claim is labeled
   observed / inferred / unknown with its limitations.
4. **State the gap.** A rebuild that must reproduce observable behavior without
   the source is the goal; the unknowns you could not resolve are part of the
   deliverable, not a failure.

`ctxforge` itself never runs or reads the artifact. Disassembly, unpacking and
runtime observation need external tools the user approves (see *Installing REA*
below); record exactly what you ran and what each result does and does not prove.

### Console title to PC: the LarpCity route

Bringing an **Xbox Series title to PC** is a source-less reverse with a known
runtime. A shipped console title is an unpacked game folder that contains
`game_scarlett_master.exe`, the `.rpf` archives (for example `appdata0.rpf`,
`common.rpf`, `levels.rpf`) and `data\ttdb\graphics\ttdb_graphics.ttpf`. LarpCity
(`github.com/larpcity/larp`, a modified **VIctory** build, GPL-3.0-or-later) is a
**D3D12 compatibility layer**, not a hardware emulator: it answers the title's OS
and runtime calls and translates its D3D12, shader, audio and input to PC
equivalents, running the supplied files natively on Windows or Linux/Proton.

How this shapes the investigation:

- `ctxforge extract` reports the folder as `xbox-series` (kind `game`) because the
  entry name `game_scarlett_master.exe` is present. A `game` kind otherwise routes
  to `workflows/game-projects.md`; the runtime layer is an **external tool record**,
  not part of the title's own behavior.
- LarpCity **ships no game files** and requires the user's own copy; cite the game
  directory and the `ttdb_graphics.ttpf` size (`34,411,776` bytes) as the runtime's
  documented requirement, not as a fact about the title.
- The runtime names its own artifacts (`larp.exe`, the `Larp\` folder,
  `settings.ini`, `LARP_*` variables). Treat these as the compatibility layer's
  contract. The save container is an Xbox save format under the profile folder
  (`data\7952987A\saves\` and `storage\`, default `%LOCALAPPDATA%\larp\data\7952987A\`),
  shared across VIctory-derived layers, so **save migration** copies both folders
  to exactly that level. It is not affiliated with the title's publisher.
- Name the tool and version you used (for example LarpCity `v1.2.4`) and what it
  does not prove: it does not prove the title's gameplay rules, only that its
  calls were translated and observed. LarpCity is distinct from other forks
  (`larp-amd`, `VIda-LARP`, `larp-amd-linux`, `Darner`, and CNF's original larp);
  when a user names one, record which one and its version, because behavior differs.

## Wiring into the Context Forge workflow

1. **Frame** the target and decide the route: source repository (normal tools) or shipped artifact (REA path).
2. **Gather** evidence with Context Forge facts (`extract`, `search`, `pack`, `rag`) and, for artifacts, a REA-backed MCP server if the user approves installing one.
3. **Classify** every claim as observed / inferred / unknown and open a finding ledger.
4. **Write** the documents from `references/09-document-catalog.md`, with a per-document header of evidence IDs and status.
5. **Wire** the outputs together with the index in `references/18-context-index-and-wiring.md` so a reader can follow any statement back to its evidence.
6. **Reconcile** — see step 4, "Reconcile knowledge", in `SKILL.md` — and record the unresolved unknowns rather than filling them.

## Installing REA (optional, user-approved)

REA ships as an MCP server plus a skill. Installing the skill only supplies instructions; it does not register the server or install analysis engines (Ghidra, IDA, Hopper, JADX, Kuna, Binwalk, Unblob). When a target is a shipped artifact and the user approves, register REA as a **separate MCP server** alongside Context Forge, then use the REA reference guides for the relevant format. Context Forge's own MCP server (`ctxforge mcp`, see `references/16-rag-and-external-knowledge.md`) is independent and reads only the local knowledge store.

REA is one entry in Context Forge's **external-skill catalog**: `ctxforge skills inspect rea` prints the exact install step, endpoint, documentation and limitations, and `ctxforge skills suggest` recommends it when `extract` reports a source-less artifact. Read `references/19-external-skills.md` for the full list (REA, Rust Anything, Figma, Atlassian, GitHub, the Unity, Unreal, Godot and Qt editor servers, Fallow and jscpd for duplicated and dead code, and Dashboard Design and Build Admin Panel for admin and dashboard UI) and the detect-then-recommend handoff. Context Forge installs none of them.

Never install unrelated software to repair tooling, and never widen the target or action beyond what the user requested.
