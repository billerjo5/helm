# Architecture

Helm is designed as a single-binary, clean-room Rust platform backed by embedded SQLite (WAL mode) and a reactive React 19 SPA.

## Workspace Layout

| Crate / Dir | Responsibility |
|---|---|
| `crates/helm-core` | Shared domain structs (`Library`, `MediaFile`, `Job`, `NodeRecord`, `FlowGraph`, `QualityMetricsSummary`), WebSocket node protocol, SSE `LiveEvent`, and path translation logic. |
| `crates/helm-db` | Async `sqlx` SQLite pool (`WAL` + `NORMAL` sync), embedded migrations (`0001`–`0006`), crash recovery (`recover_stale_processing`), hot `VACUUM INTO` backups, and transactional live restore. |
| `crates/helm-media` | Media tool runners (`FFmpeg`, `HandBrakeCLI`, `mkvmerge`, `mkvpropedit`), `ffprobe` & Dolby Vision/HDR10+ metadata parser, live GPU micro-probe (`capabilities.rs`), perceptual quality measurement (`quality.rs`), stream track planner (`tracks.rs`), and atomic output commit (`safety.rs`). |
| `crates/helm-flow` | DAG validator, dry-run `simulate_flow`, live `execute_flow_with_context`, 41-block catalog, starter templates, process-isolated external plugin runner, and native integration dispatchers. |
| `crates/helm-worker` | Multi-node scheduler, embedded local worker loop, standalone `helm node` WebSocket agent, resumable HTTP Relay client/server plumbing, and host/GPU telemetry. |
| `crates/helm-server` | Axum HTTP/WebSocket/SSE server (`/api/v1/*`), optional Argon2id auth + session/CSRF/API-key middleware, parallel library scanner, `notify` folder watcher, and automation/integration background loops. |
| `crates/helm-cli` | Unified binary entrypoint (`helm server`, `helm node`, `helm doctor`). |
| `web/` | React 19, TypeScript, Tailwind CSS v4, TanStack Query, React Flow (`@xyflow/react`), Recharts. |

---

## Data Persistence (SQLite WAL)

Helm stores all state in `<data-dir>/helm.db` with embedded SQL migrations executed automatically on startup:

- `0001_initial.sql` — Libraries, media files, jobs, nodes, settings.
- `0002_phase2_flows.sql` — Flows, automations, library `flow_id`.
- `0003_phase3_nodes.sql` — Enrollment tokens, node storage modes, path mappings, job leases.
- `0004_staging_source_guard.sql` — Source size & mtime snapshots for staged files and output-directory tracking.
- `0005_phase4_plugins_integrations_auth.sql` — External plugins, integrations, local auth users, sessions, and scoped API keys.
- `0006_quality_metrics.sql` — `quality_metrics_json` on `jobs` and `staged_quality_metrics_json` on `media_files`.

On startup, `recover_stale_processing()` automatically returns any jobs interrupted by a crash or restart back to `queued` so files are never stranded in `processing`.

---

## Real-Time Event Bus (SSE)

The server maintains a `tokio::sync::broadcast<LiveEvent>` channel streamed to connected browsers at `GET /api/v1/events`:
- `JobStarted`, `JobProgress` (percent, FPS, speed, ETA, active step), `JobLog` (live command stdout/stderr lines), `JobFinished`
- `FileUpdated`, `ScanProgress`, `NodeUpdated`
- Automatic integration dispatch subscribes to job & scan events in the background.

---

## Scheduling & Execution Lifecycle

1. **Discovery:** Library scanner or `notify` folder watcher discovers media files matching `containerFilter` (excluding `excludePatterns` and nested `cache_dir` paths) and probes them with `ffprobe`.
2. **Scheduling:** `WorkerManager` matches queued transcode and health-check files against active libraries (honoring `paused` and the 7×24 weekly `schedule`) and capable online nodes:
   - Checks node `paused`, `allowedLibraryIds`, `priority`, available `transcodeGpu` / `transcodeCpu` / `healthCheck` slots.
   - Verifies required tools via `flow_node_has_required_tools()` (`ffmpeg`, `ffprobe`, `HandBrakeCLI`, `mkvmerge`, and `vmaf` when VMAF NEG or CAMBI is enabled).
   - Routes Flows containing server-local `external_plugin` or `notify_integration` blocks to the embedded node automatically (`flow_requires_embedded_node()`).
3. **Isolated Cache Execution:** All encodes, remuxes, and quality scratch files are written strictly inside `lib.cache_dir` (never mutating the source file in place).
4. **Verification & Commit (`crates/helm-media/src/safety.rs`):**
   - Verifies output exists, is non-empty, passes `ffprobe` with valid streams, and falls within configured duration tolerance and size guardrails.
   - **Staging Mode:** Holds verified output in cache alongside source `(size_bytes, mtime_ms)` identity and optional quality metrics until manually approved or rejected.
   - **Direct Commit / Approve:** Re-verifies source identity is unchanged, reserves destination path against concurrent collisions, `fsync`s output, and atomically swaps (or cross-FS copies + verifies + renames), refusing to clobber unrelated existing destination files.
   - **Output Directory Mode:** Writes to `lib.output_dir` preserving relative subdirectories while keeping source files untouched.
