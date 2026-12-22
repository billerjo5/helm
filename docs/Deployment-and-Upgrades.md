# Deployment, Networking & Coordinated Upgrades

This guide covers deploying Helm natively across Linux (x86_64 & ARM64), Windows, and macOS, running behind reverse proxies under nested base paths, dual-stack IPv6 networking, private CA TLS trust, hardened Docker Compose deployments, and coordinated native upgrades with rollback.

---

## 1. Configuration Precedence & Unified Home Directory

Helm resolves configuration with strict precedence:

1. **CLI flags** (`--port`, `--host`, `--base-path`, `--ffmpeg-path`, …)
2. **Environment variables** (`HELM_PORT`, `HELM_HOST`, `HELM_BASE_PATH`, `HELM_FFMPEG_PATH`, …)
3. **JSON configuration file** (`--config` / `HELM_CONFIG_FILE`, or auto-discovered `<HELM_HOME>/config.json`)
4. **Built-in defaults**

Use `HELM_CTL_CONFIG_FILE` or `helm ctl --config-file` for client profiles. Keep this file separate from the server configuration in `HELM_CONFIG_FILE`.

Setting `--home` or `HELM_HOME` derives a self-contained directory tree automatically:

```text
<HELM_HOME>/
├── config.json   # Optional persistent configuration (auto-loaded if present)
├── data/         # helm.db (SQLite WAL), backups, node credentials
├── logs/         # Optional service logs
├── cache/        # Default scratch/transcode cache
└── updates/      # SHA-256 verified release downloads, staged builds & rollback pointers
```

### Example `config.json`

A single `config.json` can configure `helm server`, `helm node`, and `helm doctor` (or separate overrides via optional `serverConfig` and `nodeConfig` sections):

```json
{
  "homeDir": "/var/lib/helm",
  "host": "::",
  "port": 8484,
  "uiPort": 8485,
  "basePath": "/media/tools",
  "internalWorker": true,
  "tools": {
    "ffmpeg": "/opt/ffmpeg-7/bin/ffmpeg",
    "ffprobe": "/opt/ffmpeg-7/bin/ffprobe",
    "handbrake": "/usr/bin/HandBrakeCLI",
    "mkvpropedit": "/usr/bin/mkvpropedit",
    "mkvmerge": "/usr/bin/mkvmerge",
    "ccextractor": "/usr/bin/ccextractor"
  },
  "nodeConfig": {
    "server": "https://helm.internal:8484/media/tools",
    "storageMode": "relay",
    "caCert": "/etc/helm/private-ca.pem"
  }
}
```

Inspect resolved configuration without starting the server or connecting a node:

```bash
helm server --home /var/lib/helm --show-config
helm node --home /var/lib/helm-node --show-config
```

### Server-Only Coordinator Mode

Run the Helm server without an embedded worker (dispatching all media jobs to remote `helm node` workers):

```bash
helm server --no-internal-worker
# or
HELM_INTERNAL_WORKER=false helm server
```

### Media Tool Path Overrides

Every external media tool can be pinned explicitly via CLI flags, environment variables, or `config.json`:

| Tool | CLI Flag | Environment Variable |
|---|---|---|
| FFmpeg | `--ffmpeg-path` | `HELM_FFMPEG_PATH` |
| FFprobe | `--ffprobe-path` | `HELM_FFPROBE_PATH` |
| HandBrakeCLI | `--handbrake-path` | `HELM_HANDBRAKE_PATH` |
| mkvpropedit | `--mkvpropedit-path` | `HELM_MKVPROPEDIT_PATH` |
| mkvmerge | `--mkvmerge-path` | `HELM_MKVMERGE_PATH` |
| CCExtractor | `--ccextractor-path` | `HELM_CCEXTRACTOR_PATH` |

Verify effective paths and detected versions with `helm doctor` or `GET /api/v1/system/runtime`.

---

## 2. Native Platform Notes (Linux x86_64, ARM64, Windows, macOS)

### Linux (x86_64 & ARM64)
- The release recipe under `ci/workflows/release.yml` defines Linux x64 and ARM64 tarballs containing `helm` and `web/`, with a separate `SHA256SUMS` file.
- Systemd unit templates live in `deploy/helm.service` and `deploy/helm-node.service`.
- Use `--open-browser` (`HELM_OPEN_BROWSER=true`) for desktop workstations (customizable via `HELM_BROWSER_CMD`).

### Windows (x86_64)
- The release recipe defines a Windows x64 ZIP containing `helm.exe` and `web/` for manual installation.
- When `helm node` is given a wildcard bind address (`0.0.0.0` or `[::]`), Windows rejects connections with `WSAEADDRNOTAVAIL`. Helm automatically repairs wildcard connect hosts to loopback (`127.0.0.1` / `[::1]`) and logs a clear warning recommending an explicit LAN/loopback address.
- Mapped storage (`--storage-mode direct`) translates POSIX server roots to Windows drive letters (`Z:\`) and UNC shares (`\\nas\media`) case-insensitively.

### macOS (Apple Silicon & Intel)
- Build natively from source with Rust stable and Node.js 22+:
  ```bash
  (cd web && npm ci && npm run build)
  cargo build --release --bin helm
  ./target/release/helm doctor   # probes Apple VideoToolbox (hevc_videotoolbox / h264_videotoolbox)
  ```
- `--open-browser` launches via `open` on macOS.

> Local validation covered the Linux x64 binary and Web UI bundle. The recipe defines archive layouts for other platforms. Package availability depends on the release build.

---

## 3. Reverse Proxy Under `--base-path` & Dedicated `--ui-port`

Run Helm under a nested URL prefix such as `/media/tools`:

```bash
helm server \
  --host 127.0.0.1 \
  --port 8484 \
  --base-path /media/tools
```

Helm automatically:
- Serves `/media/tools/health`, `/media/tools/api/v1/*`, `/media/tools/api/v1/events` (SSE), and `/media/tools/api/v1/nodes/ws` (WebSocket).
- Injects `<base href="/media/tools/" />` and `window.__HELM_BASE_PATH__` into `index.html` so SPA navigation, API calls, and EventSource streams stay under the prefix without rebuilding the frontend.

### Dedicated Web UI Port (`--ui-port`)

To isolate interactive console traffic from remote worker WebSockets and HTTP relay transfers:

```bash
helm server \
  --host 0.0.0.0 \
  --port 8484 \
  --ui-port 8485 \
  --base-path /media/tools
```

- Port `8484` serves the worker API, WebSocket control plane (`/api/v1/nodes/ws`), HTTP relay endpoints, and `/health`.
- Port `8485` serves the Web UI and console API while returning HTTP `421 Misdirected Request` on worker WebSocket/relay paths.
- Administrators can independently restart the dedicated UI listener without dropping active worker jobs via **System → Restart UI Listener**, `POST /api/v1/system/restart-ui`, or `helm ctl server restart-ui`.

### Nginx Example (`/media/tools`)

```nginx
location = /media/tools {
    return 301 /media/tools/;
}

location /media/tools/ {
    proxy_pass http://127.0.0.1:8484/media/tools/;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;

    # Required for remote node WebSockets (/api/v1/nodes/ws)
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";

    # Required for live SSE stream (/api/v1/events) and large HTTP relay streams
    proxy_buffering off;
    proxy_request_buffering off;
    proxy_read_timeout 3600s;
    client_max_body_size 0;
}
```

### Caddy Example (`/media/tools`)

```caddyfile
media.example.com {
    redir /media/tools /media/tools/ permanent
    handle /media/tools/* {
        reverse_proxy 127.0.0.1:8484 {
            flush_interval -1
        }
    }
}
```

### Traefik v3 Dynamic Config Example (`/media/tools`)

```yaml
http:
  routers:
    helm:
      rule: "Host(`media.example.com`) && PathPrefix(`/media/tools`)"
      entryPoints: ["websecure"]
      tls: {}
      service: helm-svc
  services:
    helm-svc:
      loadBalancer:
        passHostHeader: true
        responseForwarding:
          flushInterval: "100ms"
        servers:
          - url: "http://127.0.0.1:8484"
```

---

## 4. Dual-Stack IPv6 & Private CA TLS

### Dual-Stack IPv6 Listener

Bind `--host ::` (or `[::]`) to enable dual-stack IPv6 + IPv4 sockets (`IPV6_V6ONLY=false` where supported by the OS):

```bash
helm server --host :: --port 8484
```

Connect remote nodes or CLI clients over IPv6 unambiguously using bracketed URLs or explicit `--server-ip` / `--server-port`:

```bash
helm node --server "http://[::1]:8484" --token hlm_join_...
helm node --server-ip ::1 --server-port 8484 --token hlm_join_...
helm ctl --server "http://[::1]:8484" status
```

### Strict TLS & Custom Private CA (`HELM_CA_CERT`)

Helm **always enforces strict TLS certificate validation** and refuses insecure opt-out variables (`HELM_TLS_INSECURE`, `HELM_INSECURE_SKIP_VERIFY`, `NODE_TLS_REJECT_UNAUTHORIZED=0` are ignored and surfaced in `GET /api/v1/system/runtime`).

For internal HTTPS reverse proxies or private release mirrors signed by an organization/homelab CA, supply the root CA PEM bundle via `--ca-cert` or `HELM_CA_CERT`:

```bash
# Remote worker connecting to HTTPS server signed by a private CA
helm node \
  --server https://helm.lan:8484 \
  --ca-cert /etc/helm/private-ca.pem \
  --token hlm_join_...

# Management CLI
helm ctl --server https://helm.lan:8484 --ca-cert /etc/helm/private-ca.pem status

# Server fetching updates from a private HTTPS release index
HELM_CA_CERT=/etc/helm/private-ca.pem \
HELM_UPDATE_INDEX_URL=https://releases.lan/helm/manifest.json \
helm server
```

---

## 5. Hardened Docker & Container Deployment

`docker/Dockerfile` and `docker/compose.yaml` ship a single hardened image supporting all container roles:

| Feature | Configuration | Behavior |
|---|---|---|
| **Pinned image tags** | `HELM_IMAGE_TAG=0.1.0` | Defaults to an explicit release tag rather than floating `:latest`. Upgrade or roll back by changing `HELM_IMAGE_TAG`. |
| **Container role modes** | `HELM_ROLE=all \| server \| node` | `all`: server + embedded worker; `server`: coordinator-only (`--no-internal-worker`); `node`: standalone remote worker. |
| **Non-root ownership** | `PUID=1000`, `PGID=1000`, `UMASK=002` | `docker/entrypoint.sh` creates/updates the `helm` user & group, preserves `/dev/dri` GPU device group membership, chowns only Helm state directories (`/data`, `/cache`, `/node-data`), never touches `/media` ownership, and drops privileges via `gosu`. |
| **Schedule timezone** | `TZ=America/New_York` | Image bundles `tzdata`; entrypoint configures `/etc/localtime` & `/etc/timezone` so 7×24 library/node schedules and backup schedules match local time. |
| **FFmpeg version selection** | `HELM_FFMPEG_VERSION=system \| 7 \| …` | Build-time `FFMPEG_STATIC_URL` + `FFMPEG_STATIC_SHA256` installs a verified custom FFmpeg into `/opt/helm/ffmpeg/<ver>/bin/`; at runtime `entrypoint.sh` resolves `/opt/helm/ffmpeg/<ver>/bin/ffmpeg` (or verifies system FFmpeg matches the major version) and fails fast if mismatched. |
| **Real healthchecks** | `/usr/local/bin/helm-healthcheck.sh` | Server/all containers probe base-path-aware `/health`; node containers run `helm node healthcheck`, failing whenever the node is disconnected, its heartbeat is stale, or the agent PID exited. |
| **Container update guard** | `HELM_IN_CONTAINER=true` | Disables in-place native binary self-replacement and directs operators to update the pinned `HELM_IMAGE_TAG`. |

### Common Docker Compose Commands

```bash
# Start all-in-one Helm server + embedded worker on pinned tag
PUID=$(id -u) PGID=$(id -g) TZ=America/New_York HELM_IMAGE_TAG=0.1.0 \
  docker compose -f docker/compose.yaml up -d

# Start server-only coordinator (no embedded worker)
HELM_ROLE=server HELM_IMAGE_TAG=0.1.0 \
  docker compose -f docker/compose.yaml up -d

# Add a containerized remote worker node
HELM_NODE_TOKEN=hlm_join_... TZ=America/New_York HELM_IMAGE_TAG=0.1.0 \
  docker compose -f docker/compose.yaml --profile worker up -d

# Verify node healthcheck manually inside the worker container
docker exec helm-node helm node healthcheck --data-dir /node-data --json
```

---

## 6. Managed Process Inspection, Restart & Coordinated Native Upgrades

### Managed Process Inspection & Restart (Admin Only)

Inspect the server process, memory/CPU usage, active workers, and all child media encoder processes (`ffmpeg`, `HandBrakeCLI`, `mkvmerge`, `vmaf`):

```bash
helm ctl server runtime
helm ctl server version
helm ctl server processes
```

Trigger a graceful server restart (cancelling active embedded jobs and cleanly terminating tracked helper child processes before re-execing) or restart only the dedicated UI listener:

```bash
helm ctl server restart --reason "Applying config update"
helm ctl server restart-ui
```

All endpoints (`GET /api/v1/system/processes`, `POST /api/v1/system/restart`, `POST /api/v1/system/restart-ui`, and `/api/v1/updater/*`) strictly require **Admin** credentials when authentication is enabled.

### Web Bundle & Fleet Version Checks

- **`GET /api/v1/system/version`** compares `serverVersion` against `web/dist/version.json`. When a browser loads a stale console bundle, Helm displays a top-level **Version Mismatch** banner with a one-click reload button.
- **`POST /api/v1/nodes/version-check`** (and `helm ctl node version-check [--version 0.1.0]`) checks every registered node or a candidate version against the server's minimum supported node version and major-version protocol compatibility. Remote nodes with incompatible versions are rejected cleanly during the WebSocket `Hello` handshake.

### Coordinated Native Upgrade & Rollback Workflow

The native updater supports GitHub Releases JSON as well as custom release manifests via `HELM_UPDATE_INDEX_URL`:

```bash
# 1. Check available versions and release notes without modifying disk
helm ctl updater check

# 2. Inspect matching platform packages and SHA-256 digests
helm ctl updater packages --version 0.2.0

# 3. Download, verify SHA-256 checksum (rejects tampered files), and stage release
helm ctl updater install 0.2.0

# 4. Drain active worker jobs and relaunch into 0.2.0
helm ctl updater relaunch --version 0.2.0

# 5. Roll back to the previous recorded release binary if needed
helm ctl updater relaunch --rollback

# 6. Recover from a stalled download or failed state and clean partial `.part` files
helm ctl updater reset

# 7. Configure scheduled auto-update window & rollback retention count
helm ctl updater policy --enabled true --window-start 2 --window-end 4 --keep-previous 3
```

The same controls — including multi-release release notes, fleet version alignment badges, process tree inspector, and rollback buttons — are available to administrators under **System** in the Web Console.

Scheduled checks run every 15 minutes while enabled, during the configured local-time
window. Overnight windows wrap across midnight. Equal start and end hours allow checks
all day. Scheduled updates require HTTPS for the index and the package. Use an index
you trust to publish the expected SHA-256 digest. Enable auto-relaunch explicitly to
activate an eligible staged release after dispatch drains. Rollback is an administrator
action. Service managers configured to restart a fixed executable need to deploy the
staged package through their own deployment process.

A server relaunch can request a restart from idle remote agents on a different version.
Deploy the matching binary on each remote host through its service manager. The native
updater accepts raw executables and tar.gz archives. A binary rollback reuses the current
database. Before upgrading, save the current executable and a database backup together.
Helm allows an in-app rollback only when it recorded the target executable running with
the same database migrations and its bytes still match that record. This check also
applies to relaunching a historical version and to staged downgrades. Older update
histories may lack this information. If compatibility is unknown or migrations changed,
stop Helm and recover the old binary and matching pre-upgrade database offline. Restoring
a backup loses database changes made since that snapshot.
