# Investigate a desktop application

Use this workflow when `ctxforge extract` reports `tauri`, a `desktop-app` kind, or when the user says the project is a Tauri, Electron, .NET or Qt desktop application.

## Confirm the shape

Run `ctxforge extract --tag desktop-app [DIRECTORY]`. Record the markers: the Tauri configuration, the native shell, the front-end package manifest, the build target list. Record the declared targets and versions from configuration as evidence.

A Tauri or Electron application has two halves. Write both. The user sees the window. The operating system sees native file access, processes and permissions.

## Variants: Qt and .NET

The reading order above holds; only the evidence set changes.

- **Qt** — read the qmake `.pro`/`.pri` project or the CMake target that calls `find_package(Qt…)`, the `*.qrc` resource files, the `*.ui` forms and the `qml/` modules. The project names the modules and targets; it does not prove which target ships or how a widget or QML binding behaves.
- **.NET** — read the `.sln` and each `*.csproj`/`*.fsproj` for `TargetFramework` and `PackageReference`, and treat a managed PE (`*.dll`/`*.exe`) as metadata and CIL. A framework reference such as `Microsoft.WindowsDesktop.App.WPF` says which desktop stack is intended, not that every window is reachable.

## Shipped build with no source

When `ctxforge extract` finds only compiled artifacts — it reports the `binary-artifact` purpose, with `native-binary` for an executable or library and `binary-package` for an installer or bundle — there is no project file or source to read. Unpack an installer to a bounded member inventory; for an executable, inspect metadata and disassemble, and treat a `.deps.json`/`.runtimeconfig.json` beside a managed assembly as evidence of a .NET host. The rebuild then comes from disassembly, metadata and runtime observation, with every unresolved unknown stated. Follow `references/17-reverse-engineering-pattern.md`. Never run the artifact without the user's approval.

## Where the behavior lives

1. **Window and shell.** Windows, menus, tray, keyboard shortcuts, single-instance behavior, startup arguments, auto-start.
2. **Rendering layer.** Screens, routes, state, forms and validation in the web or UI layer, written as user-visible behavior.
3. **Commands across the boundary.** Every command the UI sends to the native side and every event the native side sends back: name, input, output, error, permission and trust check.
4. **Native capabilities.** File system, dialogs, clipboard, notifications, network, processes, shell, auto-update, deep links and OS integration. For each: what is allowed, what is refused, and where the permission is declared.
5. **Local data.** Settings files, databases, caches, log locations, migration of an older format, uninstall behavior.
6. **Updates.** Update source, signature check, version rules, rollback and failure behavior.
7. **Install and release.** Installers, package formats, signing, code signing and notarization or store requirements.

## Typical third-party services in desktop projects

Record as `EXT-*` plus technology record: update service, crash reporting, telemetry, licensing server, cloud sync, storage and identity. For the update service, record the signature and rollback contract; it is a security requirement, not only a provider choice.

## Traps

- The permission list in configuration is a declaration. It is not proof that a command is reachable, or safe.
- A command that takes a file path from the UI can reach files outside the intended folder. Record the check that limits it, and state the risk if there is none. Do not claim an exploit without proof.
- Desktop platforms differ in paths, permissions and install per user. Record each supported platform separately when behavior differs.

## Minimum output

`product-overview.md`, `functional-capabilities.md`, `business-workflows.md`, `api-contracts.md` for the UI-to-native commands, `data-contracts.md`, `security-requirements.md`, `deployment-architecture.md`, `failure-behavior.md`, `acceptance-criteria.md`, and `external-services.md`.
