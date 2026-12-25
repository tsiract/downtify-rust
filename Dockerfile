# syntax=docker/dockerfile:1
#
# Downtify-rust container image.
#
# One multi-stage build produces one runtime image. The build toolchains never
# ship: only the compiled `downtify-cli` binary and the pre-built SPA land in the
# runtime stage, which carries the external tools the download path shells out to
# (`ffmpeg`/`ffprobe`) and an init as PID 1.
#
# Multi-arch: built for `linux/amd64` and `linux/arm64` (aarch64). The arm64
# image is the one this rebuild targets first — the author runs it on a UGREEN
# NAS DH4300 (aarch64).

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

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        libssl3 \
        ffmpeg \
        tini \
        tzdata \
        curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=rust /usr/local/bin/downtify-cli /usr/local/bin/downtify-cli
COPY --from=web  /src/frontend/dist        /app/frontend/dist

WORKDIR /app

LABEL org.opencontainers.image.title="Downtify" \
      org.opencontainers.image.description="Self-hosted music downloader and player (Rust rebuild)." \
      org.opencontainers.image.source="https://github.com/tsiract/downtify-rust" \
      org.opencontainers.image.licenses="AGPL-3.0" \
      org.opencontainers.image.vendor="Downtify contributors"

# Defaults are non-secret and match the two declared volumes; the port is
# resolved by the application (env → saved setting → default), never baked here.
ENV DOWNLOAD_DIR=/downloads \
    DATABASE_DIR=/data \
    DOWNTIFY_LOG_LEVEL=info

VOLUME ["/downloads", "/data"]
EXPOSE 8000

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8000/api/health || exit 1

ENTRYPOINT ["/usr/bin/tini", "-g", "--"]
CMD ["downtify-cli", "web", "--host", "0.0.0.0"]
