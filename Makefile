# Downtify — the day-to-day entry points: build, serve, and a hot-reloading
# dev stack. The quality gate stays in `scripts/check.sh` (`npm run check`).
#
#   make dev     Cranelift backend + a source watcher, the SPA on Vite
#   make build   the production build: Rust (release/LLVM) + the SSG/PWA SPA
#   make serve   run the built stack
#   make kill    free the local ports (Docker's published ports are left alone)
#
# Dev and serve listen on different ports, so both can run side by side.

SHELL := bash

# ── Ports ──────────────────────────────────────────────────────────────
# Dev: the backend on :8000, the Vite dev server (the SPA, with HMR) on :5173.
DEV_PORT     ?= 8000
DEV_WEB_PORT ?= 5173
# Serve: the built backend serves the built SPA, on its own port.
SERVE_PORT   ?= 8080
HOST         ?= 127.0.0.1

# ── Paths ──────────────────────────────────────────────────────────────
ROOT       := $(CURDIR)
SERVER_BIN := $(ROOT)/target/release/downtify-server
SPA_DIR    := $(ROOT)/frontend/dist
DATABASE_DIR   ?= $(ROOT)/.dev/data
DOWNLOAD_DIR   ?= $(ROOT)/.dev/downloads

.DEFAULT_GOAL := help
.PHONY: help kill dev build serve

help:
	@echo "make dev     — Cranelift + watcher: SPA on Vite, backend rebuilt on change"
	@echo "make build   — production build: Rust (release/LLVM) + the SSG/PWA SPA"
	@echo "make serve   — run the built stack on http://$(HOST):$(SERVE_PORT)"
	@echo "make kill    — free the local ports (:$(DEV_PORT), :$(DEV_WEB_PORT), :$(SERVE_PORT))"

# Stop whatever listens on the local ports — never a Docker-published port.
kill:
	@bash scripts/free-ports.sh $(DEV_PORT) $(DEV_WEB_PORT) $(SERVE_PORT)

# Free the dev ports, then run the backend (Cranelift, restarted on a source
# change) beside the Vite dev server (HMR). Ctrl-C stops both.
dev: kill
	@DEV_PORT=$(DEV_PORT) DEV_WEB_PORT=$(DEV_WEB_PORT) HOST=$(HOST) DATABASE_DIR=$(DATABASE_DIR) DOWNLOAD_DIR=$(DOWNLOAD_DIR) bash scripts/dev-stack.sh

# The production build: Rust on the pinned stable toolchain (LLVM), then the
# SSG + PWA frontend. `serve` runs what this produces.
build:
	@echo "▸ rust — cargo build --release"
	cargo build --release
	@echo "▸ web — vite-ssg + PWA"
	npm --prefix frontend run build

# Free the serve port, then run the built backend (which serves the built SPA).
serve:
	@bash scripts/free-ports.sh $(SERVE_PORT)
	@test -x $(SERVER_BIN) || { echo "missing $(SERVER_BIN) — run 'make build' first" >&2; exit 1; }
	@test -f $(SPA_DIR)/index.html || { echo "missing $(SPA_DIR) — run 'make build' first" >&2; exit 1; }
	@echo "▸ serving on http://$(HOST):$(SERVE_PORT)  (Ctrl-C to stop)"
	@WEB_GUI_LOCATION=$(SPA_DIR) DATABASE_DIR=$(DATABASE_DIR) DOWNLOAD_DIR=$(DOWNLOAD_DIR) $(SERVER_BIN) --host $(HOST) --port $(SERVE_PORT)
