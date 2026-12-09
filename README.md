# Helm

**Helm** is a clean-room, open-source media transcoding, health-checking, and workflow automation platform built in **Rust** (`axum` + `tokio` + SQLite WAL + `tokio-tungstenite`) with a dark **React 19 + TypeScript + React Flow** operations console.

> **Zero external database, zero paywall, zero Tdarr code:** One single `helm` binary powers the server, embedded worker, standalone Linux/Windows remote worker nodes, visual Flow Studio, external plugins, integrations, and optional local authentication.

---

## Key Features

### Phase 1 — Core Single-Host Engine & Live Ops UI
- **Single-Binary Rust Server + Embedded Worker:** ~15–30 MB idle RAM, SQLite WAL database, hot `VACUUM INTO` backups, and live transactional restore.
- **Pluggable Media Engines:** Native runners for **FFmpeg / `ffprobe`**, **HandBrakeCLI**, and **MKVToolNix** (`mkvmerge` / `mkvpropedit`).
- **Auto-Verified GPU Acceleration:** Live micro-probe verification for NVIDIA NVENC, VAAPI, Intel QSV, AMD AMF, and Apple VideoToolbox with automatic CPU fallback.
- **No-Corruption File Safety & Staging Queue:** Isolated cache encoding, post-encode `ffprobe` + duration + size verification, source identity checks, Staging Queue approval/rejection, and `fsync` + atomic swap replacement.
- **Real-Time Ops Console (SSE):** Live job progress, FPS, speed, ETA, streaming logs, CPU/RAM/GPU telemetry, folder watcher (`notify`), 7×24 library schedules, and codec/resolution analytics.

### Phase 2 — Native Flow Studio, Simulator & Automations
- **Visual DAG Flow Studio (React Flow):** 27 built-in blocks covering media inspection/branching, composable FFmpeg pipelines, HandBrakeCLI, MKVToolNix, health checks, staging/commit, webhooks, integrations, and external plugins.
- **Dry-Run Flow Simulator:** Simulate any Flow against any scanned file's `ffprobe` metadata to inspect the exact branch path, GPU usage, warnings, and generated CLI commands before encoding a single byte.
- **Automations Engine:** Interval, event-driven (`on_job_completed`, `on_job_failed`, `on_scan_added`), and manual automations for library scans, error retries, health sweeps, webhooks, and integration triggers.

### Phase 3 — Distributed Worker Nodes (Linux & Windows)
- **Standalone `helm node` Agent:** WebSocket control plane with one-time or multi-use enrollment tokens (`hlm_join_*`), automatic persistent credential storage (`0600`), and legacy credential migration.
- **Dual Storage Modes:**
  - **Mapped Storage (`direct`):** Cross-platform POSIX ↔ Windows drive/UNC path translation with a one-click **Test Path Mappings** diagnostic.
  - **HTTP Relay (`relay`):** Zero-mount resumable `Range` download + streaming upload over authenticated per-job relay tokens.
- **Cluster Orchestration:** Per-node CPU/GPU/Health slot limits, priority scheduling, library routing allowlists, GPU metrics (`nvidia-smi` / sysfs), and automatic lease expiration + crash recovery.

### Phase 4 — External Plugins, Integrations, Auth & Packaging
- **External Plugin Protocol (v1):** Process-isolated plugins in Python, Bash, Node.js, or custom executables communicating via JSON-over-stdin/stdout, with built-in Plugin Manager UI, starter templates, interactive live test runner, strict timeouts, cancellation, and cache-directory containment.
- **First-Class Integrations:** Native connectors for **Sonarr**, **Radarr**, **Plex**, **Jellyfin**, **Discord**, **Slack**, and **HMAC-SHA256 signed Webhooks** — triggered automatically on live events, from Automations, or directly inside Flow Studio (`Notify Integration`).
- **Optional Local Authentication & Scoped API Keys:** Zero login wall out of the box (open homelab mode); enable Argon2id user accounts, HTTP-only `SameSite=Lax` sessions with CSRF origin protection, login rate limiting, and `read` / `write` / `admin` scoped API keys (`X-Api-Key: hlm_key_…`) at any time under **System**.
- **Hot Backups & Live Restore:** Create, download, delete, and atomically restore SQLite snapshots directly from the Web UI (with automatic pre-restore safety snapshots).

---

## Quick Start

### Prerequisites
- Rust toolchain (`stable`) + Node.js 22+
- `ffmpeg` and `ffprobe` on `PATH` (optional: `HandBrakeCLI`, `mkvpropedit`, `mkvmerge`, `python3`)

### Build & Run Locally

```bash
# 1. Build Web UI
cd web && npm install && npm run build && cd ..

# 2. Check host media binaries & verified GPU encoders
cargo run --release --bin helm -- doctor

# 3. Start Helm on http://localhost:8484
cargo run --release --bin helm -- server
```

### Connect a Remote Worker Node (Linux or Windows)

1. Open **Worker Nodes → Enrollment Tokens** in Helm and generate a join token (`hlm_join_...`).
2. Start a worker on another machine:

```bash
# Zero-mount HTTP Relay mode (no SMB/NFS required):
helm node --server http://<helm-host>:8484 --token hlm_join_... --storage-mode relay

# Or Mapped Storage mode (shared SMB/NFS mounts):
helm node --server http://<helm-host>:8484 --token hlm_join_... --storage-mode direct
```

After first enrollment, Helm saves a persistent node token in `<data-dir>/node-credentials.json` (`0600`) so restarts reconnect automatically even after a one-use join token is spent.

---

## Docker & GPU Deployment

The multi-stage image in [docker/Dockerfile](docker/Dockerfile) bundles `helm`, the Web UI, `ffmpeg`, `HandBrakeCLI`, `mkvtoolnix`, `python3`, and optional VAAPI drivers, and supports both `helm server` and `helm node`:

```bash
# Start Helm server
docker compose -f docker/compose.yaml up -d --build

# Optionally spin up a containerized relay worker node
HELM_NODE_TOKEN=hlm_join_... docker compose -f docker/compose.yaml --profile worker up -d
```

- **Intel QSV / Linux VAAPI:** uncomment `devices: ["/dev/dri:/dev/dri"]` in [docker/compose.yaml](docker/compose.yaml).
- **NVIDIA NVENC:** uncomment the `deploy.resources.reservations.devices` NVIDIA block (requires `nvidia-container-toolkit`).

### Systemd Units
- Server unit: [deploy/helm.service](deploy/helm.service)
- Remote worker unit: [deploy/helm-node.service](deploy/helm-node.service)

---

## External Plugin Protocol (v1)

Plugins are managed in the **Plugins** tab and invoked in Flow Studio via the **Run External Plugin** block. Helm writes JSON to `stdin` and parses the JSON object written to `stdout`:

**Input (`stdin`):**
```json
{
  "protocolVersion": 1,
  "pluginId": "uuid",
  "pluginSlug": "size-codec-gate",
  "config": { "minMb": 500 },
  "file": {
    "id": "file-uuid",
    "fileName": "Movie.mkv",
    "absPath": "/media/Movie.mkv",
    "sizeBytes": 2500000000,
    "videoCodec": "h264",
    "videoWidth": 1920,
    "videoHeight": 1080,
    "audioCodecs": ["aac"],
    "durationSecs": 5400.0
  },
  "workingPath": "/media/Movie.mkv",
  "cacheDir": "/data/cache",
  "variables": {}
}
```

**Output (`stdout`):**
```json
{
  "branch": "pass",
  "message": "File meets threshold (2384.2 MB >= 500 MB)",
  "newWorkingPath": null,
  "variables": { "sizeMb": 2384.2 }
}
```

- `branch`: `"pass"` | `"alt"` | `"fail"` — routes execution along the matching output port on the `Run External Plugin` block.
- `newWorkingPath` (optional): if a plugin transforms the file, it may return a new file path strictly inside `cacheDir`; Helm probes and adopts it as the active working file.

---

## CLI Reference

```bash
helm server [--host 0.0.0.0] [--port 8484] [--data-dir ./data] [--web-dir ./web/dist]
helm node --server http://host:8484 [--token hlm_join_...] [--storage-mode relay|direct] [--name worker-1] [--data-dir ./node-data] [--cache-dir ./node-cache]
helm doctor [--json]
```

## Workspace Structure

- `crates/helm-core` — Shared domain models, Flow DAG schemas, Node WS protocol & SSE live event types
- `crates/helm-db` — SQLite WAL store, embedded migrations (`0001`–`0005`), backups & atomic live restore
- `crates/helm-media` — FFmpeg, `ffprobe`, HandBrakeCLI, MKVToolNix runners, GPU micro-probe & atomic file replacement
- `crates/helm-flow` — DAG execution engine, built-in block catalog, dry-run simulator, external plugin runner & native integration dispatchers
- `crates/helm-worker` — Multi-node scheduler, embedded worker, standalone `helm node` agent, HTTP relay & GPU telemetry
- `crates/helm-server` — Axum REST + WS + SSE API (`/api/v1/*`), Argon2id auth & scoped API keys, scanner, folder watcher & automation/integration loops
- `crates/helm-cli` — Unified `helm` CLI binary
- `web/` — React 19 + TypeScript + Tailwind + React Flow + Recharts operations console
- `docker/` & `deploy/` — Multi-stage Dockerfile, Docker Compose & systemd unit templates
- `ci/workflows/` — GitHub Actions CI & Linux/Windows release workflow templates
