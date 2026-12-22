# Produce a technology-neutral rebuild package

Use this workflow for the main goal: a team must rebuild the system without the original code, and it may choose another language or platform.

1. **Get the facts.** Run `ctxforge extract` and record the platforms, manifests and dependency groups. Read `references/14-ctxforge-cli.md` for the field meanings. Cite the tool version and the evidence paths. If the tool is not available, record that and start from the build manifests.
2. **Fix the system kind.** Use the detected `kind` and the system-kind table in `references/12-rebuild-blueprint.md`. A Laravel web application, an iOS app, a Tauri desktop application, a game and a kernel need different rebuild orders. Write the kind into `rebuild-guide.md`.
3. **Slice into capabilities.** Use `references/11-capability-abstraction.md`. Give each slice an ID, an actor, a trigger, inputs, rules, state, outputs, failures and acceptance scenarios. Slice by user-visible outcome, not by folder.
4. **Write both halves.** For every capability write the neutral half first, then the technology record. Link them by responsibility ID. For services, use `references/13-third-party-services.md`.
5. **Write the rebuild guide.** Build order, compatibility constraints that must not change (wire formats, saved data, public addresses, plugin contracts), what the team may replace freely, and the verification strategy.
6. **Check the delete test.** Read each document as if the code no longer exists. Where do you still need the code? Rewrite or mark that part unknown.
7. **Check readiness.** Apply the gates in `references/07-blueprint-and-readiness.md`. State the gaps, not a score.

Do not propose a new technology stack unless the user asks for one. The rebuild package states what must be true, not which tool must be chosen.
