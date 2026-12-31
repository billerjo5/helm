# Getting Started

This guide covers installing prerequisites, building Helm from source, running it via systemd or Docker Compose, and verifying hardware acceleration.

## Console appearance

Helm starts in dark mode. Use the sun or moon button in the console header or on the sign-in screen to switch between light and dark themes. The browser saves the choice for this Helm address. When browser storage is blocked, the change lasts until reload.

To compare job outcomes, open **Dashboard → Edit Workspace** and add **Job trends** from the gallery. Choose up to three metrics with compatible units, then select a library, node and job type for that panel. Save the workspace to share the layout. A pinned period overrides the dashboard history period for that widget. Other widgets retain their own filters.

Job trends and **Analytics → Job performance** start with standard jobs. To compare automation with standard work, select **All sources** and chart **Standard jobs** and **Automation jobs** as stacked bars. Select **Script launched** to focus on attempts that ran script plugins. Each attempt counts once even when several scripts ran. Older jobs have no recorded launches. **Jobs with scripts** overlaps both sources, so use separate bars or lines to compare it with either source.

With **Both queues** selected, stack **Transcodes** and **Health checks** to compare job types. You can also stack successful, failed and cancelled attempts. Counts and input bytes support running totals. Rates and durations stay per bucket. The numbers above the chart compare the selected period with the preceding period of equal length. CSV exports the chart series. Staged jobs count as successful attempts even when rejected later. Check the storage ledger for committed savings.

To restore the default widgets on one dashboard, select it and choose **Edit Workspace → Reset Default**. Confirm, preview the layout, then choose **Save Workspace** to share it or **Cancel** to discard the draft. Reset keeps the dashboard name, other layouts, hidden nodes and workspace permissions.

## Prerequisites

### Required
- **FFmpeg & `ffprobe`** on `PATH` (FFmpeg 6+ recommended).
- For building from source: **Rust (`stable`)** and **Node.js 22+**.

### Optional Media & Quality Tools
- **`vmaf` CLI** — Enables **VMAF NEG** (`vmaf_v0.6.1neg`, `vmaf_4k_v0.6.1neg`) and **CAMBI** banding detection. Helm searches `$VMAF_BIN`, `$PATH`, `~/.local/bin/vmaf`, `/usr/local/bin/vmaf`, and `/usr/bin/vmaf`. *(Pure-Rust **SSIMULACRA2** and FFmpeg **SSIM** work out of the box without installing `vmaf`.)*
- **`HandBrakeCLI`** — Enables the HandBrakeCLI engine & `handbrake_encode` flow block.
- **`mkvmerge` / `mkvpropedit`** (`mkvtoolnix`) — Enables lossless Matroska remuxing via `mkvtoolnix_remux` and instant zero-remux header/tag/stats updates via `mkvpropedit_edit`.
- **`python3` / `node`** — Required only if you run Python or Node.js external plugins.

---

## Building From Source

```bash
# 1. Build the React Web UI bundle into web/dist
cd web
npm ci
npm run build
cd ..

# 2. Build the unified release binary (target/release/helm)
cargo build --release --bin helm

# 3. Verify detected media binaries & live-tested GPU encoders
./target/release/helm doctor

# 4. Launch Helm on http://localhost:8484
./target/release/helm server
```

> **Tip:** `helm doctor` runs a real 1-frame micro-encode probe against every detected hardware encoder (`hevc_nvenc`, `h264_nvenc`, `av1_nvenc`, `hevc_vaapi`, `hevc_qsv`, `hevc_amf`, `hevc_videotoolbox`) so Helm never tries to dispatch to a driver-broken encoder.

---

## CLI Reference

```bash
# Run the Helm server + embedded local worker
helm server \
  --host 0.0.0.0 \
  --port 8484 \
  --data-dir ./data \
  --web-dir ./web/dist

# Run a standalone remote worker node (Linux or Windows)
helm node \
  --server http://<helm-host>:8484 \
  --token hlm_join_... \
  --storage-mode relay \
  --name gpu-worker-1 \
  --data-dir ./node-data \
  --cache-dir ./node-cache

# Print host media & GPU diagnostics (add --json for machine-readable output)
helm doctor [--json]

# Scriptable management CLI against a running Helm server
# (supports --server / HELM_SERVER_URL, --api-key / HELM_API_KEY, and --json)
helm ctl status
helm ctl stats space-saved [--range 7d|30d|90d|all] [--library <id>] [--node <id>] [--worker-type cpu|gpu] [--full]
helm ctl --json stats space-saved --range 30d --full
helm ctl libraries list
helm ctl libraries scan <library-id> [--fresh]
helm ctl files list [--library <id>] [--status queued] [--limit 50]
helm ctl files requeue <file-id>
helm ctl files priority <file-id> 20
helm ctl jobs list [--status running]
helm ctl jobs search "encoder" [--status failed] [--library <id>] [--job-type transcode] [--limit 50] [--cursor <token>]
helm ctl --json jobs search "out of memory" --status failed
helm ctl jobs cancel <job-id>
helm ctl jobs wait [--timeout 3600] [--poll 2] [--ignore-errors]
helm ctl automations list
helm ctl automations run <automation-id>
helm ctl backups list
helm ctl backups create
```

For [report searches](API-Reference.md#searching-retained-reports), repeat the same command with the returned `--cursor` to search older jobs. Check every page for unreadable reports before concluding that there were no matches.

---

## Systemd Deployment (Linux)

Ready-to-use systemd unit templates live in `deploy/`:
- **Server:** `deploy/helm.service`
- **Remote Worker:** `deploy/helm-node.service`

For a user-level systemd service:

```bash
mkdir -p ~/.config/systemd/user
cp deploy/helm.service ~/.config/systemd/user/helm.service
# Edit ExecStart / WorkingDirectory / paths as needed
systemctl --user daemon-reload
systemctl --user enable --now helm.service
systemctl --user status helm.service
```

Check health anytime:
```bash
curl -s http://localhost:8484/health
```

---

## Docker & GPU Deployment

`docker/Dockerfile` builds a multi-stage image bundling `helm`, `web/dist`, `ffmpeg`, `HandBrakeCLI`, `mkvtoolnix`, and `python3`.

```bash
# Start Helm server on port 8484
docker compose -f docker/compose.yaml up -d --build

# Start an optional containerized HTTP Relay worker
HELM_NODE_TOKEN=hlm_join_... docker compose -f docker/compose.yaml --profile worker up -d
```

### Hardware Passthrough
- **Intel QSV / Linux VAAPI:** Uncomment `devices: ["/dev/dri:/dev/dri"]` in `docker/compose.yaml`.
- **NVIDIA NVENC:** Install `nvidia-container-toolkit` and uncomment the `deploy.resources.reservations.devices` NVIDIA section in `docker/compose.yaml`.

---

## First-Run Onboarding Wizard & Checklist

On a brand-new installation, eligible administrators (Open Homelab Mode or a signed-in admin after initial auth bootstrap) automatically see the **First-Run Setup Wizard** with three starting paths:

- **Start Fresh** — Verifies required/optional media binaries (`FFmpeg`, `FFprobe`, `HandBrakeCLI`, `MKVToolNix`, `VMAF CLI`, `CCExtractor`) and verified hardware encoders, validates candidate media source and isolated cache directories (checking readability, writability, free space, and source/cache overlap), tunes embedded worker concurrency, lets you choose Open Homelab Mode or bootstrap local authentication, and launches Helm's existing **Create New Library** form with **Staging Mode enabled**.
- **Migrate from Tdarr** — Offered when the running build includes the Tdarr migration module (`GET /api/v1/tdarr/status` returning `{"available": true}`); otherwise explains that this build does not include Tdarr migration.
- **Restore Helm Backup** — Lists snapshots in `<data-dir>/backups` and restores via Helm's transactional live-restore controls (with automatic pre-restore safety snapshot).

Completion and skip decisions are stored server-wide in Helm's database settings (`onboarding_state_v1`), and existing/upgraded installations with libraries, files, jobs, custom flows, automations, plugins, integrations, remote nodes, remote servers, or multiple user accounts are never hijacked by auto-launch. Administrators can reopen the wizard anytime from **Settings → Console Preferences & Help → First-Run Setup Wizard**.

### Quick Checklist

1. Open `http://localhost:8484` and complete or skip the **First-Run Setup Wizard** (or visit **Settings** to confirm detected binaries and verified hardware encoders).
2. Open **Libraries → New Library**, add one or more source directories, set an isolated **Cache Directory**, and keep **Staging Mode** enabled while validating your settings.
3. Choose either a **Quick Transcode Profile** or assign a visual Flow from **Flows** (starter templates are pre-seeded on fresh installs).
4. Click **Scan** on your library, monitor live encoding on **Dashboard**, inspect metrics & logs in **Jobs**, and approve/reject staged outputs under **Files → Staged**.
