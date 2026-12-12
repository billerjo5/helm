# Distributed Worker Nodes

Helm scales horizontally across Linux and Windows machines using the exact same `helm` binary running in `helm node` mode.

## Enrollment & Authentication

1. Open **Worker Nodes → Enrollment Tokens** in the Web UI (or call `POST /api/v1/nodes/tokens`) to generate a join token (`hlm_join_...`).
   - Optionally cap `maxUses` (e.g. `1` for one-time enrollment) and `expiresInHours`.
   - Tokens can be revoked at any time without disconnecting already-enrolled nodes.
2. Start the worker agent:
   ```bash
   helm node \
     --server http://<helm-host>:8484 \
     --token hlm_join_... \
     --storage-mode relay \
     --name gaming-pc-rtx
   ```
3. On successful enrollment, the server issues a unique persistent node token saved atomically to `<data-dir>/node-credentials.json` with `0600` permissions (so restarts reconnect automatically even after a one-time join token is exhausted).

---

## Storage Modes

### HTTP Relay Mode (`--storage-mode relay`) — Zero Mounts Required
Best for remote desktops, gaming PCs, cloud GPUs, or mixed OS nodes without SMB/NFS:
- Worker downloads the source file via authenticated, resumable HTTP `Range` requests (`GET /api/v1/relay/jobs/{job_id}/source`).
- Worker transcodes into its local `--cache-dir`.
- Worker streams the output back (`PUT /api/v1/relay/jobs/{job_id}/output`) using a per-job single-use relay token.
- Server verifies the uploaded output with `ffprobe` and enforces the library/Flow's staging & container policy before committing or staging.

### Mapped Storage Mode (`--storage-mode direct`) — Shared SMB/NFS
Best for LAN servers sharing fast NAS/SMB/NFS storage:
- Configure **Path Mappings** on the node under **Worker Nodes** translating server prefixes to node-local paths (supports Linux POSIX ↔ Windows drive letters like `Z:\` and UNC shares like `\\nas\media`, case-insensitive on Windows).
- Click **Test Path Mappings** (`POST /api/v1/nodes/{id}/test-mappings`) to verify existence, readability, and cache-dir writability on the remote worker before dispatching jobs.
- Server takes ownership of job-prefixed cache outputs inside `lib.cache_dir` and verifies them with `ffprobe` server-side before committing.

---

## Scheduling, Telemetry & Crash Recovery

- **Per-Node Controls & Scheduled Node Pause:** Configure `transcodeGpu`, `transcodeCpu`, and `healthCheck` slot limits, node `priority`, `allowedLibraryIds`, manual `paused` toggle, and a **per-node 7×24 Active Schedule** (`schedule`, 168 hourly slots with 24/7, Nights, and Off-Peak presets) in **Worker Nodes**. During paused hours, the node displays a **Scheduled Pause** badge and stops claiming new jobs while in-flight jobs complete cleanly; it automatically resumes at the next active hour.
- **Capability Routing:** Nodes report detected `ffmpeg`, `ffprobe`, `vmaf`, `HandBrakeCLI`, `mkvmerge`, `mkvpropedit`, verified GPU encoders, CPU cores, and RAM. Jobs are only dispatched to nodes possessing all tools required by the Flow.
- **Server-Local Flows:** Flows containing `external_plugin` or `notify_integration` blocks automatically stay on the embedded server node so secrets and plugin scripts never leave the server.
- **Live Telemetry:** Agents stream CPU usage, memory usage, active workers, and NVIDIA GPU / VRAM utilization (`nvidia-smi` or Linux sysfs) over WebSocket heartbeats.
- **Lease Recovery:** Remote jobs maintain rolling server leases; if a worker crashes or disconnects mid-job, the server automatically reaps the lease, cleans up partial relay files, and returns the media file to `queued`.
