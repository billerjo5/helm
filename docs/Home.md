# Helm Knowledgebase

Welcome to the **Helm** documentation and operations knowledgebase.

Helm is a standalone media transcoding, perceptual quality gating, health-checking, and workflow automation platform written in Rust with an embedded SQLite WAL datastore and a React 19 + React Flow web console.

## Documentation Map

### Foundations
- **[Getting Started](Getting-Started.md)** — Prerequisites, building from source, Docker/GPU deployment, systemd services, and CLI commands (`helm server`, `helm node`, `helm doctor`).
- **[Architecture](Architecture.md)** — Crate layout, SQLite WAL migrations, real-time SSE event bus, worker scheduling, and atomic file replacement invariants.

### Media Processing & Flows
- **[Libraries & Staging](Libraries-and-Staging.md)** — Library configuration, folder watching, 7×24 schedules, queue priority weights & dispatch ordering, advanced file filtering, quick/thorough health checks, Staging Queue with Auto-Expiry, and Corrupted File Quarantine.
- **[Flow Studio](Flow-Studio.md)** — Visual DAG authoring, Dry-Run Flow Simulator, complete reference of all 41 built-in blocks, reusable Sub-Flows, bounded quality step-down / retry loops, HDR/Dolby Vision & `mkvpropedit` zero-remux blocks, 1-click Flow Bundle & Quick Profile import/export, starter templates, and Automations.
- **[Perceptual Quality Metrics](Perceptual-Quality-Metrics.md)** — Measuring and gating encodes with **VMAF NEG**, pure-Rust **SSIMULACRA2**, **CAMBI**, and **SSIM**.
- **[Audio, Subtitles & Metadata](Audio-Subtitle-and-Metadata.md)** — Track-level language/commentary/SDH/bitmap filtering, Stereo & 5.1 compatibility audio synthesis, disposition flags, and title cleanup.

### Cluster, Extensibility & Security
- **[Deployment & Upgrades](Deployment-and-Upgrades.md)** — Configuration precedence (`HELM_HOME`, `config.json`), tool overrides, reverse proxies (`--base-path`), dedicated `--ui-port`, dual-stack IPv6, private CA TLS, hardened Docker (`PUID`/`PGID`/`TZ`/`HELM_ROLE`/`HELM_FFMPEG_VERSION`), managed restart, and SHA-256 verified native upgrades with rollback.
- **[Distributed Nodes](Distributed-Nodes.md)** — Running standalone Linux & Windows `helm node` workers in Direct (SMB/NFS) or HTTP Relay mode with per-node 7×24 active schedules, GPU telemetry, and lease recovery.
- **[Plugins & Integrations](Plugins-and-Integrations.md)** — Curated Plugin Registry, 1-click `.helm-plugin.json` export/import, process-isolated external plugins (v1 JSON protocol), and native Sonarr, Radarr, Plex, Jellyfin, Discord, Slack, and signed Webhooks.
- **[Security & Backups](Security-and-Backups.md)** — Optional Argon2id authentication, RBAC roles, scoped API keys, hot SQLite snapshots, and live transactional restore.
- **[API Reference](API-Reference.md)** — Complete `/api/v1/*` REST, SSE, and WebSocket endpoint catalog.

---

## Maintaining This Knowledgebase

`docs/` in the main repository is the **single source of truth**:
1. Update the relevant page(s) in `docs/` in the same pull request whenever adding a Flow block, API route, CLI flag, or UI feature.
2. Mirror changes to the GitHub Wiki by running `./scripts/sync-wiki.sh` (or automatically via the GitHub Actions wiki sync workflow on pushes to `main`).
