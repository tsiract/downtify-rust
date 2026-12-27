# syntax=docker/dockerfile:1
#
# Downtify-rust container image.
#
# Follows the upstream Downtify image's configuration — a single self-contained
# runtime image that carries the server, the pre-built SPA, and the external
# tools the download path shells out to (ffmpeg/ffprobe, Deno, yt-dlp), under an
# init as PID 1. The one difference: the server is the compiled Rust
# `downtify-cli` binary built on the standard stable toolchain (LLVM), not
# Python — and not the Cranelift dev backend.
#
# Multi-arch: built for `linux/amd64` and `linux/arm64` (aarch64). The arm64
# image is the one this rebuild targets first — the author runs it on a UGREEN
# NAS DH4300 (aarch64).

# ---------------------------------------------------------------------------
# Static ffmpeg / ffprobe. The upstream image ships the same static binaries so
# the runtime needs no shared codec libraries.
# ---------------------------------------------------------------------------
FROM mwader/static-ffmpeg:latest AS ffmpeg-bin

# ---------------------------------------------------------------------------
# Deno — yt-dlp's YouTube challenge solver. The official binary-only image is
# multi-arch; its Deno is a standard glibc build that runs directly on the Debian
# runtime below. The Rust yt-dlp updater may still install a newer Deno under
# <data>/deno at run time.
# ---------------------------------------------------------------------------
FROM denoland/deno:bin AS deno-bin

# ---------------------------------------------------------------------------
# Web stage — build the SSG/PWA bundle. The output is architecture-independent,
# so it runs on the native build platform whatever the target arch is.
# ---------------------------------------------------------------------------
FROM --platform=$BUILDPLATFORM node:22-alpine AS web
WORKDIR /src
COPY frontend/package.json frontend/package-lock.json ./frontend/
RUN npm --prefix frontend ci
COPY frontend ./frontend
# `frontend/src/generated/app-config.ts` is committed and kept in sync by the
# `gen-config --check` gate, so the build needs no code generation step.
RUN npm --prefix frontend run build

# ---------------------------------------------------------------------------
# Rust stage — compile the workspace release binary for the target arch.
# ---------------------------------------------------------------------------
FROM rust:1.89-slim-bookworm AS rust
WORKDIR /src
# sqlx pulls native-tls for the PostgreSQL backend, so the builder needs OpenSSL
# headers; outbound HTTPS (reqwest) stays on rustls.
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p downtify-cli \
    && cp target/release/downtify-cli /usr/local/bin/downtify-cli

# ---------------------------------------------------------------------------
# Runtime stage — minimal, one immutable image.
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

ARG TARGETARCH

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        libssl3 \
        tini \
        tzdata \
        curl \
    && rm -rf /var/lib/apt/lists/*

# yt-dlp — the download driver, the ytmusic search and the stream resolver all
# shell out to it. The standalone release binary carries its own runtime (no
# Python in the image); `--version` proves the arch-appropriate asset runs.
RUN set -eux; \
    case "${TARGETARCH}" in \
        amd64) ytdlp=yt-dlp_linux ;; \
        arm64) ytdlp=yt-dlp_linux_aarch64 ;; \
        *) echo "no yt-dlp build for ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /usr/local/bin/yt-dlp \
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/${ytdlp}"; \
    chmod 0755 /usr/local/bin/yt-dlp; \
    /usr/local/bin/yt-dlp --version

COPY --from=ffmpeg-bin /ffmpeg  /usr/local/bin/ffmpeg
COPY --from=ffmpeg-bin /ffprobe /usr/local/bin/ffprobe
COPY --from=deno-bin   /deno    /usr/local/bin/deno

COPY --from=rust /usr/local/bin/downtify-cli /usr/local/bin/downtify-cli
COPY --from=web  /src/frontend/dist          /app/frontend/dist

WORKDIR /app

LABEL org.opencontainers.image.title="Downtify" \
      org.opencontainers.image.description="Self-hosted music downloader and player (Rust rebuild)." \
      org.opencontainers.image.source="https://github.com/tsiract/downtify-rust" \
      org.opencontainers.image.licenses="AGPL-3.0" \
      org.opencontainers.image.vendor="Downtify contributors"

# Defaults are non-secret and match the two declared volumes; the port is
# resolved by the application (env → saved setting → default), never baked here.
# `DOWNTIFY_HEALTHCHECK=0` disables the probe, as upstream (`healthcheck.sh`).
ENV DOWNLOAD_DIR=/downloads \
    DATABASE_DIR=/data \
    DOWNTIFY_LOG_LEVEL=info \
    DOWNTIFY_HEALTHCHECK=1

VOLUME ["/downloads", "/data"]
EXPOSE 8000

# The port the server listens on is not baked in: the probe reads
# `DOWNTIFY_PORT`, else the `/tmp/downtify.port` the server writes at start, else
# 8000 — the same order the upstream `healthcheck.sh` uses.
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD case "${DOWNTIFY_HEALTHCHECK:-1}" in 0 | [Ff]alse | [Nn]o | [Oo]ff) exit 0 ;; esac; \
    port="${DOWNTIFY_PORT:-$(cat /tmp/downtify.port 2>/dev/null)}"; \
    curl -fsS "http://127.0.0.1:${port:-8000}/api/health" || exit 1

ENTRYPOINT ["/usr/bin/tini", "-g", "--"]
CMD ["downtify-cli", "web", "--host", "0.0.0.0"]
