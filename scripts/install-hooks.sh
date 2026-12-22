#!/usr/bin/env bash
#
# Point this checkout at the version-controlled hooks in .githooks/.
#
# Hooks are *copied* into .git/hooks/ (not registered via
# `git config core.hooksPath`) so this never touches your git configuration.
# Idempotent: safe to run by hand or automatically on `npm install` (the root
# `prepare` script calls it).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v git >/dev/null 2>&1 || [ ! -d .git ]; then
  echo "install-hooks: not a git checkout — nothing to do" >&2
  exit 0
fi

mkdir -p .git/hooks
for hook in .githooks/*; do
  [ -f "$hook" ] || continue
  name="$(basename "$hook")"
  cp "$hook" ".git/hooks/$name"
  chmod +x ".git/hooks/$name"
  echo "install-hooks: installed $name"
done
