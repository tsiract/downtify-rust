# External skills and MCP servers

Context Forge ships **one** skill of its own: this one. Everything that is not
reverse-engineering *context creation* belongs to a **third-party skill or MCP
server** the user installs and authorizes, not to a new Context Forge skill.
Context Forge knows which external option fits which project and recommends it;
it never reimplements the option, installs it, or runs its code. Fewer skills
shipped here means the user can swap an option without waiting for Context Forge
to catch up.

Use this reference whenever a task needs a capability Context Forge does not
have: reverse-engineering a **source-less artifact** (an executable, library,
installer or game archive), **porting an app to Rust**, reading a **Figma**
design, reading a live **Jira**, **Confluence** or **GitHub** project,
**inspecting and driving a running Unity, Unreal, Godot or Qt application**,
**finding duplicated and dead code** across an existing codebase, or **building a
legible admin or dashboard UI** for a front end. Recommend the external option
instead of inventing a Context Forge command for it.

## The catalog is data, not a skill

`ctxforge skills` lists the external options Context Forge recommends. It is the
single source of truth, and it is deliberately small:

| Command | What it does |
| --- | --- |
| `ctxforge skills list` | Print the whole catalog as JSON. |
| `ctxforge skills inspect ID` | Print one option: purpose, how to install, endpoint, documentation, limitations, verification date. |
| `ctxforge skills suggest [--text] [DIRECTORY]` | Detect which options fit the project and print the matches with the evidence that recommended them. |

`suggest` is deterministic and offline: it runs `ctxforge extract`, turns the
facts into a **signal** vocabulary, and matches the signals against each
option's triggers. It reads no artifact bytes and contacts no service. It
installs nothing — the user installs and authorizes each option.

## Detect, then recommend

The signals come from `ctxforge extract` facts, so detection follows the same
evidence rules as the rest of this skill:

- the **purpose kind** and each **platform id** (`binary-artifact`,
  `native-binary`, `binary-package`, `game-archive`, `xbox-series`, `game`,
  `desktop-app`, `dotnet`, `qt`, `unity`, `unreal`, `godot`, `go-project`,
  `python-project`, `javascript-package`, …);
- **config files** that name a host (`.github/…` → GitHub, `.gitlab-ci.yml` →
  GitLab);
- the **external-tools evidence** and **documents** that name a design or
  tracker product (`figma.config.json`, a `*.fig` file, `.jira.yml`,
  `.trello.yml`, `confluence.yml`);
- the **topics** extracted from the same names (`design-and-product-sources`).

A signal recommends an option; it does not prove the option is installed or that
it will work. Report the recommendation and its evidence, then stop and ask the
user before anything is installed.

## The recommendations

| Option | Kind | Recommend it when | What it adds |
| --- | --- | --- | --- |
| **REA — Reverse Engineer Anything** | skill + MCP | a **source-less artifact** must be read: native binary or library (`.exe`, `.dll`, `.so`, `.dylib`, `.wasm`), managed .NET PE, Android APK / iOS IPA, Apple bundle, JavaScript/Electron/ASAR bundle, or game archive | disassembly, byte/metadata and runtime-observation routes for a target with no source; the evidence type is `static`/`runtime` |
| **Rust Anything (port to Rust)** | skill + MCP | an app in a **supported source language** (TypeScript, JavaScript, Python, Go, Ruby, Java, C, PHP, C#, Kotlin, PowerShell, Swift) could be **ported to Rust** | records the original's behavior and replays the same inputs against the Rust port, so a migration is checked unit by unit instead of rewritten blind |
| **Figma MCP server** | MCP | a **Figma** design is the source of a user interface | structured components, variables, layout and FigJam data, so a UI is rebuilt from the design, not a screenshot |
| **Atlassian MCP server** | MCP | a live **Jira** or **Confluence** (or Bitbucket) project is in scope | permission-scoped live reads of issues and pages; Context Forge's offline `ctxforge rag` connectors stay the source for an air-gapped index |
| **GitHub MCP server** | MCP | the project lives on **GitHub** and live issues, pull requests or code search are needed | live repository access from the AI tool, with OAuth or a token |
| **MCP for Unity** | MCP | a **Unity** project must be inspected or exercised in the editor | drives the Unity Editor — scenes, GameObjects, C# scripts, assets, tests, builds — over a local MCP server |
| **Unreal MCP (Epic Games)** | MCP | an **Unreal Engine** project must be inspected or driven in the editor | Epic's built-in MCP plugin (UE 5.8+) spawns actors, builds Blueprints and materials and runs automation tests; a community server covers 5.7 and older |
| **Godot MCP** | MCP | a **Godot** project must be run or inspected | launches the Godot editor, runs the project in debug mode and captures its output; community server |
| **Sonde (Qt application MCP)** | skill + MCP | a running **Qt** application must be inspected | sees the live QObject, widget and Qt Quick trees and drives the app with synthetic input; a community probe you link into a build you control |
| **Fallow (TypeScript/JavaScript code health)** | skill + MCP | an existing **TypeScript or JavaScript** project must be read for **duplicated or dead code**, import cycles, complexity hotspots or weak tests | a JS/TS code-health analyzer that reports duplication and structure as extra evidence and gates pull requests; register it with `npx fallow agent install` |
| **jscpd (copy/paste detector, 224 languages)** | skill + MCP | **duplicated or near-duplicate code** must be found in a project of any of **224 languages** (Go, Python, Java, Ruby, PHP, C#, Swift, C/C++, Rust, JS/TS, …) | token-based clone detection with a token-efficient `ai` report and an MCP server so an agent checks whether code already exists before writing more; the general fallback when Fallow does not cover the language |
| **Dashboard Design (data-screen UI quality)** | skill | a **front-end** admin, analytics or ops screen must be **designed or critiqued** so it reads at a glance | a senior-designer workflow for data screens: one question per screen, named layouts, KPI tiles, charts, tables and honest states, with a screenshot QA pass; respects the project's own design system |
| **Build Admin Panel (research, scope, build, verify)** | skill | a back-office **admin panel, dashboard, backoffice or CMS** must be **built or scoped** for an existing app | a six-phase method: read the real backend schemas and guards, surface scope questions, then build auth, dashboard and one feature domain at a time, verified by driving a real browser before it is called done |

`ctxforge skills inspect ID` prints the exact install step, endpoint,
documentation links and honest limitations for each option; always read it
before you recommend one, and never state a capability the option's own
documentation does not claim.

## How to hand off

1. Run `ctxforge extract` (or `ctxforge skills suggest`) and read the signals.
2. Recommend the matching option by **id**, with the evidence that recommended it
   and the install step from `ctxforge skills inspect ID`.
3. **Stop.** Installing third-party software and authorizing an MCP server are
   the user's decisions; Context Forge installs nothing and sends no data.
4. After the user installs and authorizes it, use the option's own tools for its
   capability. Keep Context Forge's role fixed: it extracted the facts, it does
   not perform the disassembly, the design read or the tracker read.
5. Record which option, version and what each result does and does not prove in
   the finding ledger, exactly as `references/17-reverse-engineering-pattern.md`
   requires for an external tool.

## Boundaries

- Do **not** add a Context Forge command for a capability an external option
  already covers. The catalog is the extension point: a new option is a data
  entry with its triggers, install step and verified documentation.
- Do **not** install, update or run a third-party option without explicit
  approval, and do **not** widen the target or action beyond what the user
  asked.
- Do **not** claim an option is installed or working because a signal matched.
- A vendor's name, pricing, limits and guarantees are evidence only when the
  option's documentation states them; otherwise mark them unknown.
