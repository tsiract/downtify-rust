# Share a skill back: redacted contribution

Context Forge improves when its users send back what it did not know. This reference defines **what** a contribution is, **what must never leave the user's machine**, and **how an agent turns a finding into a GitHub issue** with `ctxforge share-skill`. The binary does not reason: **you, the agent, author the digest** by following this reference and the `workflows/skill-sharing.md` procedure, and the command only validates and formats it.

## The contribution is a generalized finding, not the project

A contribution is a **pattern Context Forge missed or got wrong**, stated so it applies to any project:

- a project shape the extract did not recognise (a new platform, a service-only layout, a source-less artifact);
- a framework, platform or service it mis-detected, and the marker that would have identified it;
- a responsibility worth its own workflow (how a certain service, engine or subsystem behaves in general);
- a technique that made the investigation work and should be reusable.

One finding per issue. The finding is described in **neutral, domain terms** — the same standard the reconstruction package uses (`references/11-capability-abstraction.md`). A finding that only makes sense for the contributor's project is not shareable yet; generalize it first.

## What must never leave the machine

The digest the agent authors **must not contain** any of:

- file paths — absolute, home or relative — or the project, repository or organisation name;
- source code, long excerpts, or implementation-derived pseudocode;
- secrets, tokens, API keys, private-key blocks, or anything high-entropy (long hex, JWTs);
- URLs of any kind, or hostnames that identify the user's environment;
- personal, customer or production data, or any internal identifier.

Naming a **public, well-known technology** (a language, a public framework, a named product) is fine and expected: that is the evidence class the skill already works with. Everything that points at the user's own environment is removed.

`ctxforge share-skill` enforces this with a **fail-closed** check: if a field still matches any of the classes above, the command refuses the digest and exits 1, listing the classes to fix. A refused digest produces no URL. The check is a backstop, not a licence to include borderline material — the agent is responsible for the generalization.

## Never stored on the user's side

The digest is streamed to the command **on standard input** and is **never written to disk** by Context Forge. The only local file involved is the optional `.ai-context/memory.json`, which already holds the path-free environment facts (see `references/14-ctxforge-cli.md`). The command may read it to attach an "Environment" section to the issue; it never writes the digest anywhere.

## The command

`ctxforge share-skill [--repo OWNER/REPO] [--format text|url|json] [--submit] [DIRECTORY]`

It reads a JSON digest on stdin:

```json
{
  "title": "short issue title",
  "summary": "one paragraph: what the pattern is",
  "details": "how to recognize it in any project and what ctxforge should learn",
  "category": "optional grouping, for example game or service"
}
```

`title`, `summary` and `details` are required and non-empty. `category` is optional. Extra fields are ignored — only these fields are used to build the issue, so no other field can leak.

Behaviour:

- **Redaction check** (fail-closed) on every field, then the digest plus a prefilled `https://github.com/<repo>/issues/new?title=&body=&labels=skill-sharing` URL is produced. Default repo is `tsiract/ctxforge`.
- `--format text` (default) prints the body and the URL; `--format url` prints only the URL (one line, for scripting); `--format json` prints `{repo, label, title, body, url}`.
- It **opens and submits nothing** by default: the user reviews and clicks Create in the browser.
- `--submit` creates the issue with the GitHub CLI (`gh issue create`) after ensuring the `skill-sharing` label exists. It requires `gh` to be installed and authenticated. The body is streamed to `gh` on stdin, so nothing is written to disk.

Exit codes: `0` success; `1` invalid JSON, a missing field, a failed redaction check, or a submit error; `2` usage — empty stdin, a malformed repo, an unknown format, or extra arguments.

## Label and review

Every contribution carries the **`skill-sharing`** label so the maintainer can triage it. The label is created on the ctxforge repository by the `--submit` path when it does not exist; when the user opens the prefilled URL by hand, GitHub applies the label if it exists (an unknown label is ignored by the form).

Always show the digest and its destination to the user and get explicit approval before submitting. Submitting is an external, public action under the user's GitHub identity; it is never automatic.

## After sharing

The maintainer reads the labelled issues, mines accepted findings into new references or workflows, and folds them into the next bundle. A contributor can also open a **pull request** on the ctxforge repository for the skill change directly. A shared finding does not edit the user's project or the installed skill; it is a proposal to the maintainers.
