#!/usr/bin/env bash
#
# Fast development builds — the Cranelift codegen backend.
#
# Cranelift compiles dramatically faster than LLVM, which is exactly what you
# want while iterating locally (build / test / run). It is a *nightly-only*
# backend, so this wrapper runs cargo on nightly; production and the quality
# gate keep the pinned **stable** toolchain (LLVM) — see `rust-toolchain.toml`.
#
# Why not `[profile.dev] codegen-backend = "cranelift"` in Cargo.toml? That
# profile key is still an unstable Cargo feature: the moment the key appears,
# the manifest fails to parse on stable ("feature `codegen-backend` is
# required"), which would break `scripts/check.sh` and CI. So the switch lives
# here, applied only when a developer opts in, and never touches the gate.
#
# Usage:
#   ./scripts/dev.sh build
#   ./scripts/dev.sh build -p downtify-cli
#   ./scripts/dev.sh test -p downtify-library
#   ./scripts/dev.sh run -p downtify-cli -- --help
#
# A `--release` / `-r` build is production: it is handed straight to the pinned
# stable toolchain (LLVM), so shipped artifacts are unaffected.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# cargo ships in ~/.cargo/bin; a non-login shell may not have it on PATH yet.
if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

# Production build → pinned stable toolchain (LLVM). Nothing to do here.
for arg in "$@"; do
  if [ "$arg" = "--release" ] || [ "$arg" = "-r" ]; then
    exec cargo "$@"
  fi
done

if ! rustup toolchain list 2>/dev/null | grep -q '^nightly'; then
  cat >&2 <<'EOF'
dev.sh: the nightly toolchain is required for the Cranelift backend.
        install it with:
          rustup toolchain install nightly --profile minimal \
            --component rustc-codegen-cranelift-preview
EOF
  exit 1
fi

# nightly provides the `-Zcodegen-backend` flag; Cranelift is the backend.
export RUSTUP_TOOLCHAIN="nightly"
export RUSTFLAGS="${RUSTFLAGS:-} -Zcodegen-backend=cranelift"

exec cargo "$@"
