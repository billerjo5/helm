# Stage 1: Build Web UI
FROM node:22-alpine AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build Rust binary
FROM rust:1.85-bookworm AS rust-builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
RUN cargo build --release --bin helm

# Stage 3: Minimal runtime with FFmpeg, MKVToolNix & HandBrakeCLI
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    ffmpeg \
    mkvtoolnix \
    handbrake-cli \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=rust-builder /src/target/release/helm /usr/local/bin/helm
COPY --from=web-builder /src/web/dist /usr/local/share/helm/web

ENV HELM_HOST=0.0.0.0 \
    HELM_PORT=8484 \
    HELM_DATA_DIR=/data \
    HELM_WEB_DIR=/usr/local/share/helm/web

EXPOSE 8484
VOLUME ["/data", "/media", "/cache"]
ENTRYPOINT ["helm", "server"]
