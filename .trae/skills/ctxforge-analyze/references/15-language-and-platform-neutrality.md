# Work with any language or platform

This skill is language-neutral. It does not assume Go, PHP, Swift, Rust, JavaScript or any other language. The same procedure covers a web application, a mobile application, a desktop application, a game, a service, a system daemon, a kernel or a driver.

The rule is simple: **the behavior is the subject, the language is context.** A capability exists because actors can do something with an observable result. The language and framework only explain how it was done.

## What changes with a language

Only three things change:

1. **Where the evidence lives.** File names, build manifests, framework folders and configuration files differ. Find them once and record them.
2. **Which vocabulary is neutral.** Name the framework once as evidence, then write the capability in domain words.
3. **Which tool can help.** Some tools, such as `ctxforge symbols`, read one language only. Treat them as location hints. Never let a missing tool block the work.

Everything else stays the same: actors, rules, state, contracts, failures, acceptance scenarios, readiness gates.

## Discovery order for any language

1. Read the build and dependency manifests. They show intent and the technology record. Use `ctxforge extract` to list them.
2. Find the entry points. Use the platform kind from the extract: a web server, an app delegate, a main window, a `main` loop, a systemd unit, a kernel module entry.
3. Follow one complete user path. The path crosses files and folders. This shows the real boundaries.
4. Write down the external services and the responsibility each one carries.
5. Repeat for a second path that fails or is denied. Failure behavior is part of the specification.
6. Check coverage against the actors, not against folders.

## Common project shapes

| Shape | Typical markers | Usual entry point | Usual capabilities to find |
| --- | --- | --- | --- |
| Web application (PHP, Node, Bun, Python, Ruby, Java) | framework manifest, templates, routes | HTTP route file, server bootstrap | requests, sessions, authorization, jobs, schedules, email |
| Single-page or server-side web front end (React, Svelte, Vue, Angular) | package manifest, component folder, framework config | app root component or router | screens, forms, validation, client state, API calls, shared links |
| Function or serverless backend (for example AWS Lambda or a managed function platform) | deployment manifest, handler export, infrastructure definition | exported handler per event source | events, timeouts, retries, idempotency, dead letters, permissions |
| Node.js or Bun command-line tool | package manifest with a binary entry, script | binary entry file | inputs, outputs, exit codes, side effects on files |
| Shopware, WordPress, Drupal or another platform product | product core folders, plugin folder | plugin or theme entry, product bootstrap | extensions, hooks, templates, stored data |
| Data-only or analysis project (notebooks, queries, models) | notebook, query and model files, environment files | the query or notebook entry | inputs, transforms, outputs, reproducibility, data ownership |
| Mobile application | Xcode project, Gradle project, Flutter manifest | app delegate, scene, activity, main widget | screens, navigation, permissions, local storage, sync, notifications |
| Desktop application (Tauri, Electron, .NET, Qt) | Tauri config, Electron or ASAR manifest, `*.csproj` / `*.sln`, `*.pro` / `*.qrc` | native shell plus web or UI layer | windows, local files, system integration, updates |
| Game (Unity, Unreal, Godot, custom) | engine project file, scene and asset files | main scene or game loop (Unity `MonoBehaviour`, Unreal `GameMode`, Godot `Node`) | game states, rules, input, assets, save data, networking |
| Service or daemon | service build, unit file, main loop | process start | message handling, timers, state, retries, health |
| System or kernel | kernel config, module build, device tree | module init, kernel entry | syscalls, device contract, interrupts, memory ownership, concurrency |
| Data or batch pipeline | job definitions, scheduler config | schedule trigger | inputs, transforms, outputs, failure and replay |
| **Shipped artifact with no source** | only `.exe`/`.dll`/`.so`/`.dylib`/`.wasm`, an installer (`.msi`/`.dmg`/`.apk`/`.appx`), or a packed game archive (`.rpf`/`.pak`/`.unity3d`); no source beside them | the entry executable, or a member of the entry archive | the same capabilities, rules, state and contracts as any project — read from disassembly, metadata and runtime observation, with every unresolved unknown stated; a console title brought to PC adds a compatibility-layer record (see `references/17-reverse-engineering-pattern.md`) |

Do not force a project into one shape. A Laravel application with an iOS client and a shared API has three shapes plus one contract set. A typical JavaScript product has four: a browser front end, a Node or Bun backend, a serverless deployment definition, and a set of external tools for design, tracking and documentation. Record each one,

## Neutral wording

Rewrite the technology into a responsibility. Keep the technology in the record.

| Concrete statement | Neutral capability statement |
| --- | --- |
| "`UserController` calls `Auth::attempt()` in `LoginController.php`." | "An unauthenticated visitor submits an identifier and a secret. The system accepts the credentials or rejects them with one generic message." |
| "The app uses `@FetchRequest` and SwiftUI views." | "The list screen shows stored records, updates after a change, and shows an empty state when no record exists." |
| "Tauri `invoke('read_file')` reads the config." | "The desktop shell reads a local configuration file and reports a missing file as a user-visible error." |
| "Godot `Area2D` triggers `queue_free()`." | "When the player touches a hazard, the player object is removed and the level ends in a failure state." |
| "Unity `MonoBehaviour.Update` applies `Input.GetAxis('Horizontal')` to the camera." | "Holding a movement control moves the camera at a steady rate; releasing it stops the camera." |
| "Unreal `GameMode::RestartPlayer` respawns the pawn." | "After a player is defeated, the system places a new player character at the level start after a short delay." |
| "A Qt `QFileDialog::getSaveFileName` path is passed to `QFile::write`." | "The user chooses a destination file; the document is written there, and an unwritable destination is reported as an error." |
| ".NET `[Authorize]` rejects the request before the action body runs." | "A request without a valid session is refused before any data is read or changed." |
| "The kernel module calls `kfree_skb()`." | "On this path, the system releases the buffer once, and no other code uses it afterwards." |
| "The `Booking` component calls `useMutation` from React Query and revalidates on focus." | "After a member saves a booking, the booking list shows the new entry without a page reload, and a returning tab shows current data." |
| "The Lambda handler reads `event.Records` and writes it to DynamoDB." | "Each accepted upload produces one stored processing record within the documented delay; a repeated delivery does not create a second record." |
| "The Figma `Checkout` frame shows a disabled button." | "The pay action stays unavailable until every required field is valid; the design shows the state, the code defines the rule." |

The last row is a reminder about sources: a design, a ticket or a wiki page is what someone intended or drew. Behavior in code is what happens. Say which one you used, and keep a contradiction visible instead of resolving it silently.

The neutral statement must keep the observable result: who acts, what they give, what they see, what changes, and what happens on failure.

## Cross-language handoff

The rebuild team may use another language. Do not describe the old language as the requirement. Write:

- the interface contract (protocol, fields, formats, versioning), free of library types;
- the data model in logical terms, plus the physical constraints that matter (uniqueness, ordering, transactions, retention);
- the operational requirement (latency, availability, recovery, audit), not the tool that produced it;
- the compatibility constraints that a rebuild must keep, for example a wire format, a file layout on disk, a URL, or a saved-state schema;
- the parts that may change freely if the behavior stays the same.

State clearly when the current implementation leaks into the contract: a public URL, a database schema that partners read, a file format users keep, or a plugin interface. These become compatibility requirements, not implementation details.

## Minimum acceptance test

For any language or platform, a rebuilt system is acceptable when:

1. Every capability in `functional-capabilities.md` produces the same observable outputs for the same inputs.
2. Every failure in `failure-behavior.md` occurs with the same visible result.
3. Every contract in `api-contracts.md`, `data-contracts.md` and `integration-contracts.md` is met.
4. Every scenario in `acceptance-criteria.md` passes without the original source.

If a reader needs the original source to do any of these, the document is not finished.
