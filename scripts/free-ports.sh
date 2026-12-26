#!/usr/bin/env bash
#
# Free local TCP ports — the `make kill` helper, also run by `make dev` and
# `make serve` before they bind their ports.
#
# Every process holding one of the given ports is killed, **except** anything
# that belongs to Docker: a port published by a running container is left
# alone, so `make kill` never tears down a live `docker compose` stack.
#
# Idempotent: a port with nothing listening is a silent no-op.
#
# Usage:
#   ./scripts/free-ports.sh 8000 5173 8080
set -uo pipefail

# lsof lives in /usr/sbin on macOS, which a non-login shell may not have on PATH.
LSOF="${LSOF:-}"
if [ -z "$LSOF" ]; then
  for candidate in /usr/sbin/lsof "$(command -v lsof || true)"; do
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
      LSOF="$candidate"
      break
    fi
  done
fi
if [ -z "$LSOF" ]; then
  echo "free-ports: lsof not found — skipping" >&2
  exit 0
fi

[ "$#" -eq 0 ] && exit 0

# Published host ports of every running container, e.g. "0.0.0.0:8000->80/tcp"
# → "8000". Docker's userland proxies (`com.docker.backend`, `vpnkit`) hold
# these; we refuse to touch both the process and the port.
docker_ports=""
if command -v docker >/dev/null 2>&1; then
  docker_ports="$(
    docker ps --format '{{.Ports}}' 2>/dev/null \
      | tr ',' '\n' \
      | sed -n 's/.*:\([0-9][0-9]*\)->.*/\1/p' \
      | sort -u
  )"
fi

is_docker_port() {
  [ -n "$docker_ports" ] && printf '%s\n' "$docker_ports" | grep -qx "$1"
}

is_docker_process() {
  # $1 = pid. Only Docker's own proxies look like this; everything else is fair
  # game. Match on the executable path lsof reports for the pid.
  local pid="$1" cmd
  cmd="$("$LSOF" -p "$pid" -a -d txt -Fn 2>/dev/null | sed -n 's/^n//p' | head -n 1)"
  case "$cmd" in
    *com.docker*|*docker-proxy*|*vpnkit*|*Docker.app*) return 0 ;;
    *) return 1 ;;
  esac
}

self="$$"

# Pass 1: ask nicely.
for port in "$@"; do
  if is_docker_port "$port"; then
    echo "free-ports: :$port is published by Docker — left alone"
    continue
  fi
  pids="$("$LSOF" -ti "tcp:$port" 2>/dev/null || true)"
  for pid in $pids; do
    [ -z "$pid" ] && continue
    [ "$pid" = "$self" ] && continue
    if is_docker_process "$pid"; then
      echo "free-ports: :$port held by Docker (pid $pid) — left alone"
      continue
    fi
    echo "free-ports: freeing :$port (pid $pid)"
    kill "$pid" 2>/dev/null || true
  done
done

# Let the sockets drain, then escalate whatever is still holding a port.
sleep 0.3
for port in "$@"; do
  is_docker_port "$port" && continue
  pids="$("$LSOF" -ti "tcp:$port" 2>/dev/null || true)"
  for pid in $pids; do
    [ -z "$pid" ] && continue
    [ "$pid" = "$self" ] && continue
    is_docker_process "$pid" && continue
    echo "free-ports: :$port still held by pid $pid — SIGKILL"
    kill -9 "$pid" 2>/dev/null || true
  done
done

exit 0
