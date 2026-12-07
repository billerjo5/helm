# Tdarr Helm

A crisp, high-density dark media-operations web UI for **Tdarr** (built for Tdarr v3+ / `/api/v2`).

Tdarr Helm runs completely alongside Tdarr as a standalone web app + zero-dependency reverse proxy (`server.mjs`), talking only to Tdarr's versioned `/api/v2` API (default port `8266`). It never modifies Tdarr's files or container, so Tdarr updates never overwrite your UI — and the stock UI on `:8265` stays intact as a one-click fallback.

---

## Features

- **Live Ops Dashboard:** KPI overview, live active workers (progress bars, FPS, ETA, elapsed time, one-click streaming **Live Log**, Cancel, Force Kill), inline Node CPU/RAM telemetry & worker limit steppers, Staged quick-verdict queue, Automation quick-launch, and paused-library quick-enable banners.
- **Queues & Files:** Unified tabs for **Staged**, **All Files**, **Transcode Queue / Done / Errors**, **Health Queue / Healthy / Errors**, and **Hold** — with bulk actions and a slide-over **File & Media Inspector** (`ffProbe` streams, per-file job reports, rescan, and 30s sample creation).
- **Flows Studio:** Visual React Flow graph editor dynamically populated from Tdarr's live Community & Local flow plugin and template catalogs. Dynamically renders all input types (`text`, `textarea`, `dropdown`, `switch`, `directory` with live server folder picker) and evaluates Tdarr `displayConditions`, plus Auto-Layout (**Tidy**), Lock/Unlock, Duplicate, Templates, and Flow JSON Import/Export.
- **Automations:** Create, edit, delete, and trigger Tdarr 3.x automations on demand with direct jumps to their linked Flow.
- **Libraries:** Source/Cache/Output directory pickers (Linux & Windows path aware), Flow assignment, classic plugin stack ordering, codec/resolution/folder filters, interactive 7×24 schedule grid, and live Scan Find New / Scan Fresh / Folder Watch controls.
- **Nodes, Reports & Logs, Plugins, Analytics & System:** Node configuration & inline logs, colorized streaming job report drawer, filterable Server & Node logs, Flow & Classic plugin browser/editor, codec/resolution/latency charts, backups, config history restore, duplicate finder, and a built-in **API Update Compatibility Monitor**.

---

## Requirements

- A running **Tdarr Server** (v3+ / `/api/v2`, default port `8266`)
- **Either** [Node.js 22+](https://nodejs.org/) **or** Docker / Docker Compose

---

## Quick Start

### Option 1: Docker Compose (Linux, macOS, Windows)

```bash
git clone https://github.com/billerjo5/tdarr-helm.git
cd tdarr-helm
docker compose up -d --build
```

Open **`http://localhost:8267`**.

Edit `compose.yaml` if your Tdarr Server is on a different host or port:

```yaml
environment:
  - PORT=8267
  - TDARR_SERVER_URL=http://host.docker.internal:8266
  - TDARR_STOCK_UI_PORT=8265
  # Optional if Tdarr auth is enabled:
  # - TDARR_API_KEY=your_tdarr_api_key
```

---

### Option 2: Native Node.js (Linux / macOS)

```bash
git clone https://github.com/billerjo5/tdarr-helm.git
cd tdarr-helm
npm install
npm run build
npm start
```

Open **`http://localhost:8267`**.

For development with hot reload:

```bash
npm run dev
```

#### Run as a Linux `systemd --user` Service

If you cloned the repo into `~/Projects/tdarr-helm` (adjust paths in `tdarr-helm.service` if stored elsewhere):

```bash
mkdir -p ~/.config/systemd/user
cp tdarr-helm.service ~/.config/systemd/user/tdarr-helm.service
systemctl --user daemon-reload
systemctl --user enable --now tdarr-helm.service
```

To check status or logs:

```bash
systemctl --user status tdarr-helm.service
journalctl --user -u tdarr-helm.service -f
```

*(Optional: run `loginctl enable-linger "$USER"` if you want the service to start at boot before graphical login.)*

---

### Option 3: Native Node.js (Windows PowerShell)

```powershell
git clone https://github.com/billerjo5/tdarr-helm.git
cd tdarr-helm
npm install
npm run build

# Optional overrides (defaults shown):
$env:PORT = "8267"
$env:TDARR_SERVER_URL = "http://127.0.0.1:8266"
$env:TDARR_STOCK_UI_PORT = "8265"

npm start
```

Open **`http://localhost:8267`**. To run it persistently in the background on Windows, use **Docker Desktop**, **PM2**, **NSSM**, or **Windows Task Scheduler**.

---

## Configuration (Environment Variables)

| Variable | Default | Description |
| --- | --- | --- |
| `PORT` | `8267` | Port Tdarr Helm listens on |
| `HOST` | `0.0.0.0` | Bind address |
| `TDARR_SERVER_URL` | `http://127.0.0.1:8266` | Upstream Tdarr Server URL (all `/api/*` requests are proxied here) |
| `TDARR_STOCK_UI_PORT` | `8265` | Port used by the **Stock UI ↗** fallback button in the top bar |
| `TDARR_API_KEY` | *(empty)* | Optional API key injected as `x-api-key` if your Tdarr Server has auth enabled |

---

## Update Resilience & Checking After Tdarr Upgrades

Tdarr Helm is designed to survive Tdarr upgrades with minimal maintenance:

1. **Merge-safe writes:** Database updates fetch the latest record from `/api/v2/cruddb` and merge only modified fields so newly added upstream options are preserved.
2. **Dynamic plugin schemas:** Flow plugins, classic plugins, and templates are loaded dynamically from Tdarr at runtime.
3. **API Drift Check:** After updating Tdarr, verify every endpoint Tdarr Helm uses against Tdarr's live OpenAPI 3.0.3 schema:

```bash
npm run check:drift
```

Or open **System & API → API Update Check** right inside the UI.
