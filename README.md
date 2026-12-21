# Helm

**Helm** is a fast, standalone, open-source media transcoding, perceptual quality gating, health-checking, and workflow automation platform built in **Rust** (`axum` + `tokio` + SQLite WAL + `tokio-tungstenite`) with a dark **React 19 + TypeScript + React Flow** operations console.

> **Zero external database, zero paywall, single native binary:** One `helm` executable powers the server, embedded worker, standalone Linux/Windows remote worker nodes, visual Flow Studio, perceptual quality metrics (`VMAF NEG`, pure-Rust `SSIMULACRA2`, `CAMBI`, `SSIM`), track-level audio/subtitle cleanup, external plugins, native integrations, and optional local authentication.

---

## Documentation & Knowledgebase

Full guides live in [`docs/`](docs/Home.md) and are mirrored to the GitHub Wiki:

| Guide | Topics |
|---|---|
| **[Getting Started](docs/Getting-Started.md)** | Console themes, prerequisites, local build, Docker & GPU setup, systemd units, `helm ctl` management CLI |
| **[Bilingual episodes](docs/Bilingual-Episodes.md)** | Stage Japanese and English episodes for review, resume offline manifests and compare runs |
| **[Deployment & Upgrades](docs/Deployment-and-Upgrades.md)** | `HELM_HOME` / `config.json`, tool overrides, reverse proxies (`--base-path`), `--ui-port`, dual-stack IPv6, private CA TLS, hardened Docker (`PUID`/`PGID`/`TZ`), coordinated upgrades & rollback |
| **[Architecture](docs/Architecture.md)** | Rust workspace crates, SQLite WAL schema, SSE bus, scheduler, file safety |
| **[Libraries & Staging](docs/Libraries-and-Staging.md)** | Multi-path libraries, folder watch, stable time, hardlink filtering, 7×24 schedules, health checks, staging limits and bulk review |
| **[Flow Studio](docs/Flow-Studio.md)** | Visual DAG editor, Dry-Run Flow Simulator, all 48 built-in blocks (incl. 2-pass loudnorm, auto black-bar crop, live size guard), Variables, On Flow Error, Mid-Flow Tag Handoff, Starter Templates, Revision History, Cron Flow Automations |
| **[Perceptual Quality Metrics](docs/Perceptual-Quality-Metrics.md)** | VMAF NEG, pure-Rust SSIMULACRA2, CAMBI, SSIM, sampling modes & quality gating |
| **[Audio, Subtitles & Metadata](docs/Audio-Subtitle-and-Metadata.md)** | Language/commentary/SDH/bitmap filtering, Stereo/5.1 compat tracks, title cleanup |
| **[Distributed Nodes](docs/Distributed-Nodes.md)** | `helm node` agent (Linux/Windows), enrollment tokens, Direct vs HTTP Relay, bandwidth limits, free VRAM thresholds |
| **[Plugins & Integrations](docs/Plugins-and-Integrations.md)** | External polyglot plugin protocol (v1), Sonarr, Radarr, Plex, Jellyfin, Discord, Slack, Webhooks |
| **[Security & Backups](docs/Security-and-Backups.md)** | Optional Argon2id RBAC auth, OpenID Connect (OIDC/SSO), scoped API keys, hot & scheduled rotating SQLite backups, live restore, per-item revision history |
| **[API Reference](docs/API-Reference.md)** | Complete `/api/v1/*` REST, SSE, and WebSocket reference |

---

## Key Capabilities

- **Single-Binary Rust Engine + Embedded SQLite WAL:** Low idle RAM (~15–30 MB), automatic crash recovery, hot `VACUUM INTO` backups, and transactional live database restore.
- **Pluggable Media Engines & Verified Hardware Acceleration:** Native runners for **FFmpeg / `ffprobe`**, **HandBrakeCLI**, and **MKVToolNix** (`mkvmerge` / `mkvpropedit`) with live micro-probe verification for NVIDIA NVENC, VAAPI, Intel QSV, AMD AMF, and Apple VideoToolbox (automatic CPU fallback).
- **Visual Flow Studio & Dry-Run Simulator:** 48 built-in DAG blocks for media conditions, composable FFmpeg pipelines (including two-pass EBU R128 loudnorm, multi-sample black-bar auto-crop, and live mid-encode output size guard), track cleanup, quality measurement/gating, reusable global & library variables, flow-wide error handling (`on_flow_error`), mid-flow tag handoffs (`require_node_tag`), HandBrake, MKVToolNix, health checks, staging/replace, notifications, and external plugins — plus dry-run simulation against any scanned file before touching disk.
- **Native Perceptual Video Quality Metrics:** Built-in **VMAF NEG**, **pure-Rust SSIMULACRA2**, **CAMBI** banding detection, and **SSIM** with shared CFR timestamp alignment, per-stream color metadata awareness, bounded-disk chunking, flow condition gating, and score cards in Job Reports & the Staging Queue.
- **Track-Level Audio, Subtitle & Metadata Management:** ISO 639-1/639-2 language normalization, commentary/AD/SDH/bitmap subtitle filtering, idempotent Stereo & 5.1 compatibility track synthesis alongside lossless audio, forced-flag preservation, container/stream title cleanup, and a structured track inspector in the Web UI.
- **Distributed Worker Nodes (Linux & Windows):** WebSocket control plane with enrollment tokens (`hlm_join_*`), Mapped Storage (`direct`) with POSIX ↔ Windows path translation + diagnostics, and zero-mount resumable HTTP Relay (`relay`) with per-node upload and download limits. Optional free VRAM thresholds pause new GPU work.
- **External Plugins, Native Integrations, CLI & Optional Auth/OIDC:** Polyglot JSON stdin/stdout plugins with interactive test runner, first-class Sonarr/Radarr/Plex/Jellyfin/Discord/Slack/HMAC-signed webhook connectors, scriptable `helm ctl` management CLI (`status`, `libraries`, `files`, `jobs wait`, `automations`, `backups`), customizable Files table columns & Dashboard widgets, and optional Argon2id multi-user RBAC + OpenID Connect (PKCE/JWKS) SSO + scoped API keys.

---

## Quick Start

### Prerequisites
- Rust toolchain (`stable`) + Node.js 22+
- `ffmpeg` and `ffprobe` on `PATH`
- Optional: `vmaf` (for VMAF NEG / CAMBI — SSIMULACRA2 and SSIM work out of the box), `HandBrakeCLI`, `mkvmerge` / `mkvpropedit`, `python3`

### Build & Run Locally

```bash
# 1. Build Web UI
cd web && npm install && npm run build && cd ..

# 2. Inspect host binaries & verified GPU encoders
cargo run --release --bin helm -- doctor

# 3. Start Helm on http://localhost:8484
cargo run --release --bin helm -- server
```

### Docker Compose

```bash
# Start Helm server
docker compose -f docker/compose.yaml up -d --build

# Optionally spin up a containerized relay worker node
HELM_NODE_TOKEN=hlm_join_... docker compose -f docker/compose.yaml --profile worker up -d
```

See [Getting Started](docs/Getting-Started.md) for GPU passthrough, systemd units (`deploy/helm.service`, `deploy/helm-node.service`), and full CLI options.

---

## Workspace Structure

- `crates/helm-core` — Domain models, Flow DAG schemas, Node WS protocol, quality stats & SSE event types
- `crates/helm-db` — SQLite WAL store, embedded migrations (`0001`–`0012`), hot backups, revision history & live restore
- `crates/helm-media` — FFmpeg, `ffprobe`, HandBrakeCLI, MKVToolNix runners, perceptual quality engine (`quality.rs`), track planner (`tracks.rs`), GPU micro-probe & atomic file replacement
- `crates/helm-flow` — DAG execution engine, 41-block catalog, dry-run simulator, starter templates, external plugin runner & native integration dispatchers
- `crates/helm-worker` — Multi-node scheduler, embedded worker, standalone `helm node` agent, HTTP relay & GPU telemetry
- `crates/helm-server` — Axum REST + WS + SSE API (`/api/v1/*`), Argon2id auth & scoped API keys, scanner, folder watcher & automation/integration loops
- `crates/helm-cli` — Unified `helm` CLI binary
- `web/` — React 19 + TypeScript + Tailwind + React Flow + Recharts operations console
- `docs/` — Versioned Knowledgebase (mirrored to the GitHub Wiki via `scripts/sync-wiki.sh`)
- `docker/` & `deploy/` — Multi-stage Dockerfile, Docker Compose & systemd unit templates
- `ci/workflows/` — GitHub Actions CI & Linux/Windows release workflow templates
