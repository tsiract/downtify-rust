# Share a skill back to Context Forge (redacted)

Use this workflow when the user asks to share, contribute or send a finding back to Context Forge — for example "send this back", "contribute what we learned about this game", "report the pattern ctxforge missed", or the `/ctxforge-share-skill` command. The mission is to give the maintainers a **generalized** insight that improves the shared skill, and to give them **nothing** from the user's machine. Read `references/22-skill-sharing.md` for the full rules.

## Pick one finding

Choose a single pattern Context Forge missed or got wrong: a project shape it did not recognise, a framework/platform/service it mis-detected, a responsibility worth a new workflow, or a technique that made the investigation work. One finding per issue.

## Generalize it

Rewrite the finding so it applies to any project, in neutral, domain terms. Replace every project-specific detail with its general form. Do not paste code: describe behavior.

**Never include** file paths (absolute or relative), the project or repository name, source or long excerpts, secrets/tokens/keys/URLs, personal or customer data, internal identifiers, or anything that identifies the user or their employer. Naming a public, well-known technology is fine and expected.

## Build the digest

Author a JSON object and stream it to the command on stdin. It is never written to disk.

```json
{
  "title": "short issue title",
  "summary": "one paragraph: what the pattern is",
  "details": "how to recognize it in any project and what ctxforge should learn",
  "category": "optional grouping, for example game or service"
}
```

`title`, `summary` and `details` are required and non-empty. Do not add other fields; only these are used.

## Compile and show it

1. Confirm `ctxforge` is on PATH (`ctxforge version`). If it is missing, say so and stop — do not fabricate a submission.
2. Run the command with the digest on stdin, for example:

   `printf '%s' "$DIGEST" | ctxforge share-skill --format text`

   The directory argument defaults to the current project, so the optional `.ai-context/memory.json` environment block is attached automatically. Use `--repo OWNER/REPO` only to target a fork.
3. If it exits `1`, the digest failed the redaction check. Read the listed classes, generalize or remove that material, and run it again. Do not retry the same digest unchanged.
4. Show the user the digest and the destination, and get **explicit approval** before submitting.

## Submit

- With approval, and only if `gh` is installed and authenticated, run the same pipeline with `--submit` to create the issue labelled `skill-sharing` (the command creates the label if the repository lacks it):

  `printf '%s' "$DIGEST" | ctxforge share-skill --submit`

- Otherwise print the prefilled URL from `--format url` and hand it to the user to open and Create in the browser.

Never submit without the user's approval: it is a public action under their GitHub identity. Context Forge itself never opens or submits anything.
