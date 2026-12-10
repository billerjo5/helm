# syntax=docker/dockerfile:1

# Stage 1: Build React + TypeScript Web UI
FROM node:22-alpine AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build single static-linked-style Rust binary (`helm`)
FROM rust:bookworm AS rust-builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
RUN cargo build --release --bin helm

# Stage 3: Runtime with FFmpeg, HandBrakeCLI, MKVToolNix, Python3 (for plugins), and optional VAAPI
FROM debian:bookworm-slim

ARG INSTALL_VAAPI=true

LABEL org.opencontainers.image.title="Helm" \
      org.opencontainers.image.description="Clean-room standalone media transcoding, health-checking, and workflow automation engine" \
      org.opencontainers.image.source="https://github.com/billerjo5/helm"

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    ffmpeg \
    handbrake-cli \
    mkvtoolnix \
    nodejs \
    python3 \
    && if [ "$INSTALL_VAAPI" = "true" ]; then \
         apt-get install -y --no-install-recommends mesa-va-drivers vainfo; \
       fi \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=rust-builder /src/target/release/helm /usr/local/bin/helm
COPY --from=web-builder /src/web/dist /usr/local/share/helm/web

ENV HELM_HOST=0.0.0.0 \
    HELM_PORT=8484 \
    HELM_DATA_DIR=/data \
    HELM_WEB_DIR=/usr/local/share/helm/web \
    NVIDIA_VISIBLE_DEVICES=all \
    NVIDIA_DRIVER_CAPABILITIES=compute,video,utility

EXPOSE 8484
VOLUME ["/data", "/media", "/cache"]

# Check HTTP /health when running `helm server`; when running `helm node` (no HTTP server),
# verify PID 1 is alive.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD sh -c 'if tr "\0" " " < /proc/1/cmdline | grep -q " node"; then exit 0; else curl -fsS "http://127.0.0.1:${HELM_PORT}/health" >/dev/null; fi'

# Same image supports both `helm server` (default) and `helm node ...`
ENTRYPOINT ["helm"]
CMD ["server"]
