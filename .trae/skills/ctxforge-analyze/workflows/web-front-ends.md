# Investigate a web front end

Use this workflow when `ctxforge extract` reports `javascript-package` with a browser framework, or when the user says the front end is React, Svelte, Vue, Angular or a similar browser framework.

The front end is a system of its own. It has routes, state, rules, contracts and failure behavior. Write it as user-visible behavior, not as a component tree.

## Confirm the shape

Run `ctxforge extract --tag react --tag svelte --tag vue --tag front-end [DIRECTORY]`. Record:

1. Rendering model. Single page, server rendering, static generation, islands, or a mix. This decides what the user sees on a slow network and on a hard refresh.
2. Router. Which route table is real, which routes are public, which need a session.
3. State layers. Local component state, shared store, server-state cache, URL state, persisted state. Record which one owns each fact.
4. Build and runtime. Bundler, target browsers, environment variables, content security policy.
5. Contracts. Which backend or service each screen calls, and where those calls are defined.

## Where the behavior lives

1. **Screens and routes.** For each screen: who may open it, what it shows while loading, when empty, when it fails, and which actions it offers.
2. **Navigation and guards.** Redirects, protected routes, deep links, browser back, restored scroll and form state.
3. **Forms and validation.** Field rules, client-side checks, server-side re-checks, duplicate-submit protection, draft and autosave behavior, and error messages the user sees.
4. **Client state.** What is stored, where it lives (memory, storage, cache), what causes it to update, and what happens when it is stale.
5. **API contracts.** Each call: method, path, request and response shape, error mapping, retry, timeout and cancellation.
6. **Rendering details that users notice.** Loading indicators, optimistic updates, pagination, sorting, filtering, accessibility semantics, keyboard paths.
7. **Security in the browser.** Where credentials live, how the session is attached, which data is trusted from the client, and what the server checks again.
8. **Assets and versions.** Cache rules, cache busting, deployment of a new version to an open tab, and what a stale client does.

## Universal workflows that still apply

Front ends often touch design and tracking tools. Their contents are evidence, and the rebuild team must be able to act on them:

- **Design files** (for example Figma). Record the screen inventory, states, breakpoints and copy rules that the product relies on. Record what a design does not prove: the real validation, the real error text and the real permissions. Link each design frame to the capability it depicts, or mark it unmatched.
- **Work items and trackers** (for example Jira, Trello). Use them for intent and acceptance language only. A ticket is a documented claim, not proof of behavior. Record contradictions between the ticket and the code.
- **Knowledge bases** (for example Confluence). Use as documented claims; check age and owner.

Record each tool as an `EXT-*` record with the responsibility it serves to the product. Access to a tool is not proof you may read it: ask before external access.

## Traps

- State that exists only in the browser is a real store. Record its shape and its failure behavior when it is cleared or outdated.
- A client-side check is a convenience, not a rule. Find the server-side rule, or record that none exists.
- A component library hides markup. Describe the rendered behavior, not the library.
- Feature flags make several behaviors exist at once. Record each flagged variant and the default.
- A route that a user can reach by URL is part of the contract, even if the UI never links to it.

## Minimum output

Write `web-frontend.md` — the primary home for the front end's rendering model, routes and guards, screen inventory, navigation, client-side state and interaction patterns — and split it into a numbered sub-document per cohesive area once it outgrows one readable file (`references/09-document-catalog.md`; the visual tokens and motion go to the deep-dive track). Then the behavior documents it consumes and drives: `product-overview.md`, `functional-capabilities.md`, `business-workflows.md`, `business-rules.md`, `api-contracts.md`, `authorization-model.md`, `data-contracts.md` for state the browser owns, `acceptance-criteria.md`, and `failure-behavior.md`. Add `integration-contracts.md` and `external-services.md` for design, tracker, analytics and identity tools.
