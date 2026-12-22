#!/usr/bin/env bash
#
# The single quality gate for downtify-rust.
#
# It runs, in order:
#   1. the deterministic config check  (generated TS/Rust artifacts are in sync)
#   2. Rust: cargo fmt --check, cargo clippy -D warnings, cargo test
#   3. Web:  prettier --check, vue-tsc, vitest
#   4. Web:  the vite-ssg + PWA production build
#
# Run it directly (`./scripts/check.sh`), via `npm run check`, or let the git
# pre-commit hook (.githooks/pre-commit) call it for you — the hook runs this
# exact script so "green locally" and "green in CI" mean the same thing.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

step() { printf '\n\033[1;36m▸ %s\033[0m\n' "$1"; }

# cargo ships in ~/.cargo/bin; a non-login shell (git hooks, CI) may not have
# it on PATH yet.
if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

if [ ! -d frontend/node_modules ]; then
  echo "frontend/node_modules is missing — run: npm --prefix frontend install" >&2
  exit 1
fi

step "config — generated artifacts are in sync"
node scripts/gen-config.mjs --check

step "rust — cargo fmt --check"
cargo fmt --all -- --check

step "rust — cargo clippy (-D warnings)"
cargo clippy --workspace --all-targets -- -D warnings

step "rust — cargo test"
cargo test --workspace

step "web — prettier --check"
npm --prefix frontend run format:check

step "web — vue-tsc (types)"
npm --prefix frontend run typecheck

step "web — vitest"
npm --prefix frontend run test

step "web — vite-ssg + PWA build"
npm --prefix frontend run build

printf '\n\033[1;32m✓ all gates passed\033[0m\n'
