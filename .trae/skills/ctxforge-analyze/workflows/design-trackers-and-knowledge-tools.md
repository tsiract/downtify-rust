# Use design, tracker and knowledge tools as sources

A project usually has material outside its repository: design files, work items, a wiki and planning boards. This workflow tells you what each tool can prove and how to record it.

The general rule does not change: tool content is **documented, not observed**. A design frame, a ticket or a wiki page is a claim somebody made. Behavior in code is observed. Keep the two apart in every document, and keep contradictions.

## Ask before access

An external tool needs network access and often an account. Ask the user before you read it. Record the tool, the workspace or project name, the date you read it and the account scope by reference, never by value. Do not extract personal data, customer records or confidential plans.

## What each kind of tool can give you

| Tool kind | Example | What it can prove | What it cannot prove |
| --- | --- | --- | --- |
| Design file | Figma, Penpot, Sketch | screen inventory, states, breakpoints, copy, flow intent | real validation, real error text, real permissions, real data volumes |
| Work items | Jira, Trello, Linear, GitHub Issues | intent, accepted scope, acceptance wording, decisions, known defects | current behavior, completeness, ownership of the code |
| Knowledge base | Confluence, Notion, a wiki | documented contracts, runbooks, architecture claims, history | freshness; a page can be years old and wrong |
| Runbook and paging tool | incident and on-call tooling | operational expectations, thresholds, escalation | that the thresholds are met today |

## What to record

1. **A source register.** One line per source: kind, name, link or location reference, owner, last update, status (authoritative, supporting, stale, unknown) and the documents it informs.
2. **Screen and flow inventory.** From design files: each screen, its states, its breakpoints and the capability it depicts. Mark frames with no capability in the code, and capabilities with no frame.
3. **Intent and acceptance wording.** From trackers: the task, the stated rule, the acceptance language, the person or role who confirmed it. Attribute it as developer-confirmed or documented.
4. **Contradictions.** Where a ticket, a design or a wiki page disagrees with the code, keep both and flag it as an open question. Do not silently pick one.
5. **Coverage.** Link each claim to the capability or contract ID it changes. A source with no link is a lead, not evidence.
6. **A service record for the tool itself** if the product depends on it at run time, for example an embedded board, an in-app design preview or a help centre. Record it as `EXT-*` in `external-services.md`.

## Traps

- An old wiki page is not a requirement. Record its age and ask.
- A ticket marked done is a claim about a past state, not proof of current behavior.
- A design can be newer or older than the code. The code is the observed state; the design is the intent. Say which one you used.
- Screenshots in a ticket show one state. Record the state you saw, not the whole screen.
- Do not copy a comment thread. Record the decision, the date and the role that made it.

## Minimum output

Add a `Source register` section to `product-overview.md` or the evidence annex, and use the sources in `functional-capabilities.md`, `business-workflows.md`, `business-rules.md` and `acceptance-criteria.md` with provenance labels. Record every unmatched design screen or tracking item in the coverage ledger with its status.
