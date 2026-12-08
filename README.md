# Helm

**Helm** is a clean-room, open-source media transcoding, health-checking, and workflow automation platform built in **Rust** (`axum` + `tokio` + SQLite WAL) with a crisp dark **React + TypeScript** operations console.

> **Status:** Active development — **Phase 1 (Core Single-Host Engine)** is live and functional. Phase 2 (Native Flow Studio & Simulator), Phase 3 (Distributed Linux/Windows Worker Nodes), and Phase 4 (Plugins, Auth & Integrations) follow next.

## Key Features (Phase 1)

- **Single-Binary Rust Server + Embedded Worker:** Low RAM footprint (~15–30 MB idle), SQLite WAL database (`VACUUM INTO` hot backups), no external DB required.
- **Pluggable Media Engines:** Native runners for **FFmpeg / `ffprobe`**, **HandBrakeCLI**, and **MKVToolNix** (`mkvmerge` / `mkvpropedit`).
- **Auto-Verified GPU Acceleration:** Live micro-probe verification for NVIDIA NVENC, VAAPI, QSV, AMF, and VideoToolbox (with automatic CPU fallback).
- **Safe File Replacement & Staging Queue:** All transcodes write to an isolated cache, pass post-encode `ffprobe` + duration + size verification, and either hold in Staging for manual approval or replace originals via `fsync` + atomic swap.
- **Real-Time Ops UI (SSE):** Live progress bars, FPS, speed, ETA, streaming job logs, CPU/RAM/GPU telemetry, library scanner + real-time folder watcher, 7×24 schedules, and codec/resolution analytics.

## Quick Start (Local Linux / Windows)

### Prerequisites
- Rust toolchain (`stable`) + Node.js 22+
- `ffmpeg` and `ffprobe` on `PATH` (optional: `HandBrakeCLI`, `mkvpropedit`, `mkvmerge`)

### Build & Run

```bash
# 1. Build Web UI
cd web && npm install && npm run build && cd ..

# 2. Check host media tools & GPU encoders
cargo run --release --bin helm -- doctor

# 3. Start Helm on http://localhost:8484
cargo run --release --bin helm -- server
```

### Docker Compose

```bash
docker compose -f docker/compose.yaml up -d --build
```

## CLI Reference

```bash
helm server [--host 0.0.0.0] [--port 8484] [--data-dir ./data] [--web-dir ./web/dist]
helm doctor [--json]
```

## Workspace Structure

- `crates/helm-core` — Shared domain models & SSE live event types
- `crates/helm-db` — SQLite WAL store, embedded migrations & backup support
- `crates/helm-media` — FFmpeg, `ffprobe`, HandBrakeCLI, MKVToolNix runners, GPU detector & atomic file replacement
- `crates/helm-worker` — Embedded worker slot scheduler, telemetry & staging verdict commit
- `crates/helm-server` — Axum REST API (`/api/v1/*`), SSE event stream, library scanner & `notify` folder watcher
- `crates/helm-cli` — Unified `helm` CLI binary
- `web/` — React 19 + TypeScript + Tailwind + Recharts operations console
