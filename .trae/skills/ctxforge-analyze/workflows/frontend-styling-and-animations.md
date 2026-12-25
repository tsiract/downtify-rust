# Document front-end styling, layout and motion

Use this workflow when the visible design of a web or desktop front end must be reproduced from `.ai-context/` alone — colours, spacing, layout, component states, theming, and animation. This is part of the **deep-dive track** (`references/21-code-structure-and-deep-dive.md`), not the behavior-only reconstruction package. Use the plain behavior workflow `workflows/web-front-ends.md` for screens, routes, state and API contracts; use this one for the visual system.

## Inventory the design tokens

Read the stylesheet sources, theme files and design tokens, and record each as a `TOKEN-*`: colour palette (incl. semantic names), spacing scale, type scale and families, radii, shadows, z-layers and breakpoints. Prefer the named token over the raw value; record the raw value as evidence. Mark a token whose meaning is unclear `unknown`.

## Record the layout system

1. The layout primitives: grid and flex usage, container widths and max-widths, gutters.
2. The breakpoints and exactly **what changes at each** (columns, navigation, density). A breakpoint whose effect is not evidenced stays `unknown`.
3. The desktop, tablet and phone compositions, and where they diverge.

## Record component states

For each shared component: default, hover, focus (visible ring and offset), active, disabled, loading, error and empty. State the visible change for each; if a state does not exist, say so rather than inventing one.

## Record motion

Record each animation as a `MOTION-*`: what it animates, the trigger, the duration, the easing, whether it is a transition or a keyframe sequence, and the **reduced-motion** alternative. Note motion that is decorative versus motion that carries meaning (a state change, a route change, an enter/exit).

## Record theming

Record the theme variants (light, dark, high-contrast) and what each overrides. Use one term with one meaning across tokens, motion and behavior documents.

## Where it goes and what proves it

- Write the records into the deep-dive track (its own file set, or within the `web-frontend` deep-dive dossiers) and wire them through `deep-dive/index.md`.
- CSS-like sketches (token tables, a transition snippet) belong **here**, never in `.ai-context/reconstruction/`.
- Cite evidence for every value; label an inferred or unobserved value `inferred` or `unknown`. A screenshot or a design file is a documented claim about intent, not proof of the shipped styling — reconcile it against the actual stylesheets and preserve the contradiction.
