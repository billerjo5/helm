# syntax=docker/dockerfile:1

# Stage 1: Build React + TypeScript Web UI (pinned Node 22 Alpine)
FROM node:22-alpine AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build single Rust binary (`helm`)
FROM rust:1.89-bookworm AS rust-builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY scripts/hevc_recipes.py ./scripts/hevc_recipes.py
RUN cargo build --locked --release --bin helm

# Stage 3: Runtime with FFmpeg, HandBrakeCLI, MKVToolNix, Python3, tzdata, gosu, and optional VAAPI
FROM debian:bookworm-slim

ARG INSTALL_VAAPI=true
# Optional pinned FFmpeg build/version selection.
# Keep HELM_FFMPEG_VERSION=system to use Debian's ffmpeg, or pass FFMPEG_STATIC_URL + FFMPEG_STATIC_SHA256
# with HELM_FFMPEG_VERSION=7 to install a verified FFmpeg tarball into /opt/helm/ffmpeg/<ver>/bin/.
ARG HELM_FFMPEG_VERSION=system
ARG FFMPEG_STATIC_URL=""
ARG FFMPEG_STATIC_SHA256=""

LABEL org.opencontainers.image.title="Helm" \
      org.opencontainers.image.description="Clean-room standalone media transcoding, health-checking, and workflow automation engine" \
      org.opencontainers.image.source="https://github.com/billerjo5/helm"

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    ffmpeg \
    gosu \
    handbrake-cli \
    mkvtoolnix \
    nodejs \
    python3 \
    tzdata \
    xz-utils \
    && if [ "$INSTALL_VAAPI" = "true" ]; then \
         apt-get install -y --no-install-recommends mesa-va-drivers vainfo; \
       fi \
    && rm -rf /var/lib/apt/lists/*

# Optional checksum-verified custom FFmpeg bundle installation (e.g. FFmpeg 7)
RUN set -eu; if [ -n "$FFMPEG_STATIC_URL" ]; then \
      test -n "$FFMPEG_STATIC_SHA256" || { echo "FFMPEG_STATIC_SHA256 is required when FFMPEG_STATIC_URL is set" >&2; exit 1; }; \
      mkdir -p "/opt/helm/ffmpeg/${HELM_FFMPEG_VERSION}/bin" /tmp/ffmpeg-dl; \
      curl -fsSL "$FFMPEG_STATIC_URL" -o /tmp/ffmpeg-dl/ffmpeg.archive; \
      printf '%s  %s\n' "$FFMPEG_STATIC_SHA256" /tmp/ffmpeg-dl/ffmpeg.archive | sha256sum -c --strict -; \
      tar -xf /tmp/ffmpeg-dl/ffmpeg.archive -C /tmp/ffmpeg-dl; \
      ff_bin="$(find /tmp/ffmpeg-dl -type f -name ffmpeg | head -n 1)"; \
      fp_bin="$(find /tmp/ffmpeg-dl -type f -name ffprobe | head -n 1)"; \
      test -n "$ff_bin"; install -m 0755 "$ff_bin" "/opt/helm/ffmpeg/${HELM_FFMPEG_VERSION}/bin/ffmpeg"; \
      if [ -n "$fp_bin" ]; then install -m 0755 "$fp_bin" "/opt/helm/ffmpeg/${HELM_FFMPEG_VERSION}/bin/ffprobe"; fi; \
      rm -rf /tmp/ffmpeg-dl; \
    fi

WORKDIR /app
COPY --from=rust-builder /src/target/release/helm /usr/local/bin/helm
COPY --from=web-builder /src/web/dist /usr/local/share/helm/web
COPY docker/entrypoint.sh /usr/local/bin/helm-entrypoint.sh
COPY docker/healthcheck.sh /usr/local/bin/helm-healthcheck.sh
RUN chmod 0755 /usr/local/bin/helm /usr/local/bin/helm-entrypoint.sh /usr/local/bin/helm-healthcheck.sh

ENV HELM_HOST=0.0.0.0 \
    HELM_PORT=8484 \
    HELM_ROLE=all \
    HELM_IN_CONTAINER=true \
    HELM_DATA_DIR=/data \
    HELM_CACHE_DIR=/cache \
    HELM_WEB_DIR=/usr/local/share/helm/web \
    HELM_FFMPEG_VERSION=${HELM_FFMPEG_VERSION} \
    TZ=UTC \
    PUID=1000 \
    PGID=1000 \
    UMASK=002 \
    NVIDIA_VISIBLE_DEVICES=all \
    NVIDIA_DRIVER_CAPABILITIES=compute,video,utility

EXPOSE 8484
VOLUME ["/data", "/media", "/cache"]

# Real healthcheck: server/all probes HTTP /health (base-path aware);
# node runs `helm node healthcheck` and fails when disconnected or stale.
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/helm-healthcheck.sh"]

# Unified image supports HELM_ROLE=all (server + embedded worker), HELM_ROLE=server (server-only),
# and HELM_ROLE=node (remote worker), as well as explicit `helm <subcommand>` arguments.
ENTRYPOINT ["/usr/local/bin/helm-entrypoint.sh"]
CMD []
