#!/usr/bin/env bash
#
# The hot-reloading dev stack behind `make dev`:
#
#   • the backend built and run through the Cranelift backend (`scripts/dev.sh`),
#     rebuilt and restarted whenever a Rust source under `crates/` changes, and
#   • the Vite dev server for the SPA, which proxies the API to the backend.
#
# Ctrl-C stops both. `cargo-watch` / `watchexec` are not assumed to be
# installed, so the watcher is a small poll loop over the source tree's
# fingerprint (mtime + size of every Rust input).
#
# Ports always come from the environment (`make dev` exports them), so the dev
# backend and the Vite server stay on the distinct ports `make` chose.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DEV_PORT="${DEV_PORT:-8000}"
DEV_WEB_PORT="${DEV_WEB_PORT:-5173}"
HOST="${HOST:-127.0.0.1}"
DATABASE_DIR="${DATABASE_DIR:-$ROOT/.dev/data}"
DOWNLOAD_DIR="${DOWNLOAD_DIR:-$ROOT/.dev/downloads}"

mkdir -p "$DATABASE_DIR" "$DOWNLOAD_DIR"

SERVER_BIN="$ROOT/target/debug/downtify-server"
backend_pid=""
web_pid=""

cleanup() {
  trap - INT TERM EXIT
  for pid in "$backend_pid" "$web_pid"; do
    if [ -n "$pid" ]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  echo
  echo "dev-stack: stopped."
}
trap cleanup INT TERM EXIT

# (Re)start the backend, replacing a previous instance if one is running.
start_backend() {
  if [ -n "$backend_pid" ]; then
    kill "$backend_pid" 2>/dev/null || true
    wait "$backend_pid" 2>/dev/null || true
    backend_pid=""
  fi
  DATABASE_DIR="$DATABASE_DIR" DOWNLOAD_DIR="$DOWNLOAD_DIR" \
    "$SERVER_BIN" --host "$HOST" --port "$DEV_PORT" &
  backend_pid=$!
}

# A cheap content fingerprint of every Rust input. Any change to it means the
# backend is stale and should be rebuilt.
fingerprint() {
  {
    find "$ROOT/crates" -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -print 2>/dev/null
    printf '%s\n' "$ROOT/Cargo.toml" "$ROOT/Cargo.lock"
  } | sort | xargs stat -f '%m %z' 2>/dev/null | cksum
}

echo "dev-stack: backend on http://$HOST:$DEV_PORT   SPA on http://$HOST:$DEV_WEB_PORT"
echo "dev-stack: building the backend (Cranelift)…"
if ! bash scripts/dev.sh build -p downtify-server; then
  echo "dev-stack: backend build failed — fix it and it retries on the next change." >&2
fi

# The SPA dev server (Vite, HMR) proxies the API to the dev backend.
DOWNTIFY_DEV_BACKEND="http://127.0.0.1:$DEV_PORT" \
  npm --prefix frontend run dev -- --host "$HOST" --port "$DEV_WEB_PORT" &
web_pid=$!

if [ -x "$SERVER_BIN" ]; then
  start_backend
else
  echo "dev-stack: no backend binary yet — it starts as soon as it builds." >&2
fi

last="$(fingerprint)"
while true; do
  sleep 1

  # The SPA dev server (or the whole stack) going away ends the session.
  if ! kill -0 "$web_pid" 2>/dev/null; then
    echo "dev-stack: the SPA dev server exited." >&2
    break
  fi

  now="$(fingerprint)"
  if [ "$now" != "$last" ]; then
    last="$now"
    echo "dev-stack: source change detected — rebuilding the backend…"
    if bash scripts/dev.sh build -p downtify-server; then
      start_backend
      echo "dev-stack: backend restarted on :$DEV_PORT"
    else
      echo "dev-stack: build failed — waiting for the next change." >&2
    fi
  fi
done
