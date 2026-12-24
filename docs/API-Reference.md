# API Reference

The main API uses `/api/v1`. Health checks use `/health` and selected compatibility routes use `/api/v2`. JSON payloads use `camelCase` field names.

When local authentication is enabled, authenticate using either a session cookie or `X-Api-Key: hlm_key_...` / `Authorization: Bearer hlm_key_...`.

---

## External events and remote servers

An integration can ask Helm to scan one indexed library path with `POST /api/v1/external/autoscan` and a JSON body such as `{"path":"/media/movies/new"}`. Use `POST /api/v1/external/inform` for an individual change such as `{"event":"add","path":"/media/movies/new/movie.mkv"}`. Supported events include `add`, `change` and `delete`. Deletion removes an idle inventory record and leaves the file on disk. Supply `libraryId` for overlapping roots. Widget clients can read `GET /api/v1/external/status`.

In **Servers**, administrators can register up to 32 remote instances. Use the base URL including any path prefix, and give each remote a dedicated read key. The local server contacts each dashboard and node endpoint directly. Use HTTPS over untrusted networks. Keys are stored in the local database, so protect its backups. The summary at `GET /api/v1/servers/summary` includes the local server and excludes unreachable instances from file totals. A library indexed on two servers counts twice.

## Assistant access

MCP is disabled by default. Enable it under **Integrations** or with `helm ctl mcp settings --enable`. Start with read access and enable authentication before opening network access. Remote clients can send JSON-RPC 2.0 requests to `POST /api/v1/mcp`. Local clients can run the stdio bridge.

```sh
helm ctl mcp tools --allow read
helm ctl mcp call helm_dashboard_summary --allow read
helm ctl mcp stdio --allow read
helm ctl mcp config-snippet --client codex --transport cli
```

Use a scoped API key via `HELM_API_KEY` in the client environment. A local allowlist can further restrict tools. The server enforces its own permissions on every call. Administrators can view or edit the policy at `/api/v1/mcp/settings` using GET and PUT. Environment overrides apply at startup and lock those controls until removed.

| Server variable | Effect |
|---|---|
| `HELM_MCP_ENABLED` | Set `true` or `false` to override availability. |
| `HELM_MCP_PERMISSIONS` | Choose comma-separated `read`, `write`, `destructive`, `variables` and `raw` permissions, or `none`. A fresh scan requires both write and destructive access. |
| `HELM_MCP_TOKEN` | Optional independent credential of at least 16 characters for MCP calls and reading MCP settings. It receives the full configured MCP policy. Use a random secret and rotate it by restarting the server. |

Read results mask variable values unless variable access is enabled. Raw tools provide diagnostics and read-only collection exports. The setting update tool only changes `queue_order`. Review diagnostic data before sharing it.

## Diagnostics and sample clips

Use `helm ctl config --help` for saved connections. Treat the profile file as a secret because it can hold API keys and sessions. Use `helm ctl server time` for a clock check, `helm ctl server ready` to check readiness and `helm ctl api list` to discover documented endpoints. Administrators can inspect `GET /api/v1/system/debug`, select a category such as `/api/v1/system/debug/queues` or request a paginated export using `POST /api/v1/system/db-export`.

From the file inspector, generate a sample with FFmpeg or send `POST /api/v1/files/{id}/sample` with `{"startSecs":15,"durationSecs":10}`. Helm attempts a stream copy first and can fall back to an H.264/AAC Matroska clip. The response gives the path on the server. Clips remain in the data directory under `samples/` until removed and consume disk space. Valid durations range from 0.5 to 300 seconds.

## Health, Dashboard & Live Events

| Method | Path | Description |
|---|---|---|
| `GET` | `/health` | Unauthenticated server health check (`ok`, `version`, `uptimeSecs`, `authEnabled`, `serverScheduleSlot`, `serverTimezone`, and `dataDir` when permitted). |
| `GET` | `/api/v1/docs` | Self-contained interactive API explorer authenticated with the active browser session cookie. |
| `GET` | `/api/v1/openapi.json` | OpenAPI 3.1.0 JSON specification for Helm's `/api/v1` endpoints. |
| `GET` | `/api/v1/auth/verify` | Verify the current session cookie or API key (`200` with `valid`, `authMethod`, `authProvider`, `scope`, `user`; `401` if invalid/expired). |
| `GET` | `/api/v1/events` | Server-Sent Events (SSE) stream of live `LiveEvent` updates. |
| `GET` | `/api/v1/dashboard` | Summary counters, lifetime net savings since tracking began, online nodes, and active jobs. |
| `GET` | `/api/v1/dashboards/workspace` | Fetch shared custom dashboard layouts, `hiddenNodes`, `adminOnly` lock, and optimistic `revision`. |
| `PUT` | `/api/v1/dashboards/workspace` | Atomically save shared dashboard layouts, hidden nodes, and admin lock (HTTP 409 with `current` on stale revision; HTTP 403 when locked for non-admins). |
| `GET` | `/api/v1/stats/resources` | Server CPU, host RAM, server RSS, process identity, API route latencies, active worker pool history, and worker verdict trends (`?range=1h\|24h\|3d\|7d\|30d\|180d` or `?minutes=...`). |
| `GET` | `/api/v1/stats/inventory` | Codec, resolution, container, status, audio, language and stream distributions, target codec conversion progress (`?targetCodec=hevc`), per-library queue ETAs, node-by-library matrix, recent failures, and lifetime totals (`?libraryId=...`). |
| `GET` | `/api/v1/stats/annual` | Calendar-year recap (`?year=YYYY`): job/transcode/check counts, duration & longest job, active days, busiest day & month, net bytes, biggest saving/growth, and top nodes/libraries. |
| `POST` | `/api/v1/stats/reset-hidden` | Exclude statistical contribution of jobs whose reports were hidden (admin-only). |
| `POST` | `/api/v1/stats/reset-range` | Exclude job statistics within a bounded RFC3339 interval `{ from, to, libraryId? }` without deleting job rows (admin-only). |
| `GET` | `/api/v1/analytics` | Media distributions plus historical analytics (`?range=7d\|30d\|90d\|all&libraryId=...`), per-node throughput & success rates, per-library savings, and daily saved-space series. |
| `GET` | `/api/v1/analytics/export.csv` | Download historical throughput, node stats, and library savings as CSV (`?range=...&libraryId=...`). |
| `GET` | `/api/v1/stats/space-saved` | Committed totals and daily history by library, producing node and change kind. Optional filters include `range` (7d, 30d, 90d or all, default all), `libraryId`, `nodeId`, and `workerType` (cpu or gpu). |
| `POST` | `/api/v1/stats/space-saved` | Record an external storage change. Requires admin privileges when authentication is enabled. |
| `GET` | `/api/v1/duplicates` | Read-only duplicate media report separating same-inode hardlinks (0 extra bytes) from exact SHA-256 duplicates and media-property matches (`?libraryId=...`). |
| `POST` | `/api/v1/duplicates/scan` | Compute sampled (default) or full SHA-256 fingerprints & inode keys without modifying any media files (`{ libraryId?, mode?: "sampled" \| "full" }`). |
| `GET` | `/api/v1/fs/list?path=...` | Server filesystem directory browser for library path pickers. |
| `POST` | `/api/v1/system/help-command` | Run a strictly allowlisted FFmpeg or HandBrakeCLI help query (`{ tool: "ffmpeg" \| "handbrake", topic, target? }`). Arbitrary shell execution is rejected with HTTP 400. |
| `GET` | `/api/v1/system/tuning` | Return live catalog tier (`standard`, `medium`, `large` at 100k+ files), SQLite footprint, and tuning recommendations. |

### Reading storage history

`spaceSavedBytes` is signed. Each published change contributes the logical length of files removed or overwritten minus the length written. A 20 MB reduction and 15 MB increase give 5 MB net savings. The totals also show both amounts separately as `reclaimedBytes` and `growthBytes`. A separate output initially adds its entire size. Replacing it counts only the difference from its previous size. This measures changes to media files and excludes temporary caches, filesystem allocation, compression, and snapshots.

Changes count on their UTC publication date, including delayed approvals. Reporting survives deletion of jobs, files, and libraries. Analytics defaults to a rolling 30 days and the cumulative series starts at zero for each selected window. Current inventory is independent of that window. Two estimates are separate from committed savings.

- `attemptedSavingsBytes` sums input minus output for retained completed and staged transcodes in the window. This can include rejected trials.
- `legacyEstimateBytes` is the original minus current indexed size at upgrade, or null without an older inventory. Old reports cannot reliably prove which outputs were published.

To record an independent change, send a JSON body such as `{"eventId":"archive-42","libraryId":"<id>","removedBytes":20000000,"writtenBytes":15000000}`. Use a unique event ID of 1–128 bytes and nonnegative counts up to 1 PiB each. A new event requires an existing library. An identical retry returns the same result even after the library is deleted. Reusing the ID with different values returns HTTP 409. Adjustments affect the library and overall history from receipt time. They have no producing node or worker and never modify media files.

## Libraries

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/libraries` | List all configured libraries. |
| `POST` | `/api/v1/libraries` | Create a new library (supports `priority` `-1000..=1000`, `queueOrder`, `stagingAutoExpireHours`/`stagingExpireAction`, and `quarantineDir`/`autoQuarantineCorrupted`). |
| `GET` | `/api/v1/libraries/{id}` | Get a single library. |
| `PATCH` | `/api/v1/libraries/{id}` | Update library settings, schedule, transcode profile, `priority`, `queueOrder`, staging auto-expiry, quarantine settings, or `flowId`. |
| `DELETE` | `/api/v1/libraries/{id}` | Delete a library record and its indexed file rows (never deletes media on disk). |
| `POST` | `/api/v1/libraries/{id}/scan` | Trigger an immediate background scan. |
| `GET` | `/api/v1/libraries/{id}/revisions` | List up to 50 saved configuration revisions for a library (newest first). |
| `POST` | `/api/v1/libraries/{id}/revisions/{revision}/restore` | Roll back a single library to a prior revision (runs full path, flow, staging, and quarantine validation; records a new revision). |

Library creation and updates accept `intakeDelaySecs` (0–2592000, default 0), `skipHardlinks` (default false), `scanOnStart` (default false) and `scannerThreads` (1–32, default 4). Set `scanIntervalSecs` to 0 to disable periodic scans. Intake rechecks run independently.

Set `maxStagedFiles` and `minCacheFreeMib` on library creation or update. Both accept nonnegative 32-bit integers and default to 0 (disabled). Libraries sharing a cache directory use the lowest enabled count and highest reserve. New transcodes pause when running plus staged files meet the limit, or when free bytes are at or below the reserve. Health checks continue.

## Files & Staging Queue

Use `status=intake` to list files waiting for a stable source or a single hardlink. The optional `intake` object contains `sinceMs` and `checkAtMs` in Unix milliseconds, a nullable `hardlinks` count and a `retry` flag for unsuccessful source checks. Queue intent stays in `status` and `healthStatus`. Both queue filters exclude files awaiting intake. A manual `hold` also blocks both queues until released.

| Method | Path | Description |
|---|---|---|
| `POST` | `/api/v1/staging/preview` | Send a map of 1–200 file IDs to their `stagedAt` timestamps. Each result includes `subtitlesOnly` and a list of subtitle names with `create` or `replace` actions. A stale selection returns HTTP 409. |
| `GET` | `/api/v1/staging/capacity` | One entry per cache with enabled limits. Returns `cacheDir`, `libraryIds`, effective limits, `availableBytes`, `staged`, `processing` and nullable `blockedReason`. If a cache path cannot be resolved, one entry reports the unresolved path and all paused library IDs. |
| `GET` | `/api/v1/files` | Paginated file query (`status`, `healthStatus`, `quarantined`, `libraryId`, `search`, `videoCodec`, `container`, `hdr`, `audioLanguage`, `minAudioChannels`, `maxAudioChannels`, `closedCaptions`, `minHeight`, `maxHeight`, `minSizeMb`, `maxSizeMb`, `pathPrefix`, `sortBy`, `sortDir`, `limit`, `offset`). `sortBy=queue_order` previews worker dispatch priority (including per-file `queuePriority` overrides when enabled) and per-library queue order across matching libraries. |
| `POST` | `/api/v1/files/bulk` | Apply `requeue`, `health_check`, `hold`, `skip`, `delete`, `bump_priority`, `defer_priority`, or `reset_priority` to eligible files. Staging decisions use `approve`, `reject` or `fail`. |
| `PATCH` | `/api/v1/files/{id}/priority` | Set an individual file's queue priority (`{ priority: -1000..=1000 }` or `{ action: "bump" \| "defer" \| "reset" }`) across both transcode and health-check queues. |
| `GET` | `/api/v1/files/{id}` | Get file record including `probeJson`, `stagedQualityMetrics`, `stagedAt`, and quarantine metadata. |
| `DELETE` | `/api/v1/files/{id}` | Remove file record from database (blocked while quarantined so disk files are not orphaned). |
| `POST` | `/api/v1/files/{id}/requeue` | Requeue a file for transcoding. |
| `POST` | `/api/v1/files/{id}/health-check` | Queue a file for health check. |
| `POST` | `/api/v1/files/{id}/rescan` | Recheck intake and probe the file if eligible. |
| `POST` | `/api/v1/files/{id}/release-intake` | Skip the remaining stable time and return the refreshed file. A changed or blocked source returns HTTP 409. Manual holds remain in place. |
| `POST` | `/api/v1/files/{id}/verdict` | Approve or reject a staged output (`{ approve: true | false }`). |
| `POST` | `/api/v1/files/{id}/quarantine` | Move a file into its library's `quarantineDir` (`{ reason? }`) and place in `hold`. |
| `POST` | `/api/v1/files/{id}/quarantine/restore` | Restore a quarantined file back to its original path (refuses overwrite, sets `hold` + `unscanned`). |
| `DELETE` | `/api/v1/files/{id}/quarantine` | Permanently delete a verified quarantined file from disk and remove its DB record. |

### Reviewing staged files

Send 1–200 file IDs to `POST /api/v1/files/bulk`. Include the `stagedAt` value returned for each selection to prevent decisions on replacement outputs. Without `expectedStagedAt`, the server snapshots current staging times at the start of the request.

```json
{
  "action": "fail",
  "fileIds": ["file-a", "file-b"],
  "expectedStagedAt": {
    "file-a": "2026-01-10T12:30:00+00:00",
    "file-b": "2026-01-10T12:32:00+00:00"
  }
}
```

Read `affected` and `results` even on HTTP 200. Each distinct ID returns `fileId` and `ok`, plus either `status` and `cleanupPending` or an `error` message. A successful `fail` decision sets `status` to `error` and keeps the source. A successful `reject` sets it to `skipped`. Successful decisions stand if a later item fails. After a disconnect, check current file states before retrying.

## Jobs & Reports

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/jobs` | List paginated jobs (`limit`, `offset`, `status`, `fileId`, `libraryId`, `jobType`, `nodeId`); includes `X-Total-Count` response header. |
| `GET` | `/api/v1/jobs/storage` | Report retained `.log` file count, total bytes on disk, and hidden-report statistics count. |
| `GET` | `/api/v1/jobs/search-logs` | Search retained filenames, error summaries, command previews and log lines (`q`, `status`, `libraryId`, `jobType`, `limit`, `cursor`). |
| `GET` | `/api/v1/jobs/{id}` | Get a single job record including `qualityMetrics` and `commandPreview`. |
| `DELETE` | `/api/v1/jobs/{id}` | Delete a single non-running job report (`?removeStats=true\|false`; HTTP 409 if running). |
| `POST` | `/api/v1/jobs/delete` | Bulk-delete non-running job reports by `jobIds`, filter (`status`, `libraryId`, `jobType`, `before`), or `all: true`, optionally removing statistical contribution (`removeStats`). |
| `GET` | `/api/v1/jobs/{id}/log` | Read persisted job log output. |
| `GET` | `/api/v1/jobs/{id}/download` | Export a complete plain-text job report including metadata header and execution log (`?anonymize=true` redacts filenames). |
| `POST` | `/api/v1/jobs/{id}/cancel` | Cancel a running embedded or remote job immediately. |

### Searching retained reports

Use `GET /api/v1/jobs/search-logs?q=encoder&status=failed&limit=50`. A read-scoped API key is sufficient when authentication is enabled. The query is a single line of literal text, 1–256 UTF-8 bytes after trimming. ASCII letters match regardless of case. Job types are `transcode` and `health_check`.

Each page contains at most `limit` matching jobs (default 50, range 1–200) ordered by start time and ID, newest first. Each matching metadata field and each matching log line counts once. Results include up to five excerpts per job. Line zero identifies a metadata excerpt. Logs are scanned in chunks up to their length when opened. Run the search again to see later writes.

- `scannedJobs` counts jobs examined on this page, including jobs without matches.
- If `nextCursor` is present, repeat the request with the same query and filters and add `cursor=<nextCursor>`. A page can end at the result limit or after about 15 seconds between reports, even with zero matches. The server finishes the current report before paging.
- `incompleteJobs` counts expected reports the server could not fully read on this page. Available matches are still returned. A job with no associated report is searched through its metadata alone.
- `complete` is true when this page reached the end without read failures. For a full search, follow every cursor and check `incompleteJobs` on every page. Four concurrent searches are allowed. Additional requests receive HTTP 429.

The Reports page cancels the active request when you clear the search or change filters. The server checks cancellation between file reads. Deleted jobs are excluded even if their files remain on disk.

## Flows, Simulator & Automations

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/blocks` | List all 41 built-in Flow block definitions, input schemas, and ports. |
| `GET` | `/api/v1/flows` | List all Flows and starter templates. |
| `GET` | `/api/v1/flows/templates` | List all 9 built-in starter templates with stable `key`, installation status, and modified flag. |
| `POST` | `/api/v1/flows/templates/install` | Install missing starter templates (`{ keys?: string[] }`; empty installs all missing). Never overwrites existing flows or edits. |
| `POST` | `/api/v1/flows` | Create and validate a new Flow. |
| `POST` | `/api/v1/flows/import` | Atomically import a portable `helm.flow_bundle` v1 JSON bundle (including nested sub-flows with UUID remapping and missing-plugin warnings). |
| `GET` | `/api/v1/flows/{id}` | Get a single Flow. |
| `PATCH` | `/api/v1/flows/{id}` | Update and validate a Flow graph or metadata. |
| `DELETE` | `/api/v1/flows/{id}` | Delete a Flow. |
| `GET` | `/api/v1/flows/{id}/revisions` | List up to 50 saved revisions for a Flow (newest first). |
| `POST` | `/api/v1/flows/{id}/revisions/{revision}/restore` | Roll back a single Flow to a prior revision (validates graph and sub-flow references; records a new revision). |
| `GET` | `/api/v1/flows/{id}/export` | Export a Flow and all transitively referenced sub-flows as a portable `helm.flow_bundle` v1 JSON bundle. |
| `POST` | `/api/v1/flows/{id}/simulate` | Dry-run a Flow against `{ fileId, graph? }` without touching disk. |
| `GET` | `/api/v1/profiles/presets` | List curated Quick Transcode Profile presets for 1-click library configuration. |
| `POST` | `/api/v1/profiles/validate` | Validate and normalize a `helm.profile` v1 bundle or raw `TranscodeProfile` JSON object. |
| `GET` | `/api/v1/automations` | List all automation rules. |
| `POST` | `/api/v1/automations` | Create an automation rule (`cron`, `startup`, `interval`, `event`, `manual`; supports `run_flow` across chosen libraries/nodes with `allowOverlap`). |
| `PATCH` | `/api/v1/automations/{id}` | Update an automation rule. |
| `DELETE` | `/api/v1/automations/{id}` | Delete an automation rule. |
| `POST` | `/api/v1/automations/{id}/run` | Run an automation immediately and return the created `AutomationRunRecord`. |
| `GET` | `/api/v1/automations/{id}/runs` | List per-run history for a specific automation (`?limit=50`). |
| `GET` | `/api/v1/automation-runs` | List recent automation runs across all automations (`?limit=50`). |
| `GET` | `/api/v1/system/variables` | Fetch global Flow template variables. |
| `PUT` | `/api/v1/system/variables` | Replace global Flow template variables (**admin-only**). |

## Worker Nodes & HTTP Relay

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/nodes` | List embedded and remote worker nodes with capabilities & telemetry. |
| `GET` | `/api/v1/nodes/ws` | WebSocket control plane for `helm node` agents. |
| `PATCH` | `/api/v1/nodes/{id}` | Update node name, worker limits (including `healthCheckGpu`), `tags`, priority, allowed libraries, path mappings, storage mode, manual `paused`, or 168-hour `schedule`. |
| `GET` | `/api/v1/system/waiting-reasons` | List active routing waiting reasons (unmatched library tags, missing GPU health workers, or waiting mid-flow handoffs). |
| `GET` | `/api/v1/handoffs` | List active waiting/running mid-flow worker handoff checkpoints. |
| `DELETE` | `/api/v1/nodes/{id}` | Remove a remote worker node. |
| `POST` | `/api/v1/nodes/{id}/redetect` | Re-detect binaries & GPU encoders on a node. |
| `POST` | `/api/v1/nodes/{id}/test-mappings` | Run path mapping existence/read/write checks on a remote worker. |
| `GET` | `/api/v1/nodes/tokens` | List enrollment tokens. |
| `POST` | `/api/v1/nodes/tokens` | Create a join token (`label`, `maxUses`, `expiresInHours`). |
| `POST` | `/api/v1/nodes/tokens/{id}/revoke` | Revoke an enrollment token. |
| `DELETE` | `/api/v1/nodes/tokens/{id}` | Delete an enrollment token. |
| `GET` | `/api/v1/relay/jobs/{job_id}/source` | Resumable `Range` download of source media for HTTP Relay workers. |
| `PUT` | `/api/v1/relay/jobs/{job_id}/output` | Streaming upload of encoded output from HTTP Relay workers. |

### Updating worker limits

`PATCH /api/v1/nodes/{id}` accepts a partial `workerLimits` object. Omitted fields retain their values. This example keeps the existing CPU, GPU and health check slot counts.

```json
{
  "workerLimits": {
    "relayDownloadMbps": 40,
    "relayUploadMbps": 10,
    "minFreeVramMb": 1024
  }
}
```

All three fields are nonnegative integers and default to zero (disabled). Relay rates are shared per node and direction, measured in decimal megabits per second from the worker's perspective. Upload pacing requires an updated worker agent. The VRAM minimum uses MiB, like the reported `gpuVramTotalMb` and `gpuVramUsedMb` fields. When enabled, new GPU work waits for a valid reading at or above the minimum free memory.

## Plugins & Integrations

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/plugins` | List external plugins. |
| `GET` | `/api/v1/plugins/registry` | List curated official plugins with installation status and script-match flags. |
| `POST` | `/api/v1/plugins/registry/{slug}/install` | Install or update (`overwrite: true`) a curated plugin from the registry (admin only). |
| `POST` | `/api/v1/plugins` | Create an external plugin. |
| `PATCH` | `/api/v1/plugins/{id}` | Update plugin script, runtime, timeout, or enabled state. |
| `DELETE` | `/api/v1/plugins/{id}` | Delete an external plugin. |
| `POST` | `/api/v1/plugins/{id}/test` | Execute a live test run of an external plugin against a sample or real file. |
| `GET` | `/api/v1/integrations` | List configured integrations (secrets redacted). |
| `POST` | `/api/v1/integrations` | Create an integration (Sonarr, Radarr, Plex, Jellyfin, Discord, Slack, Webhook). |
| `PATCH` | `/api/v1/integrations/{id}` | Update an integration. |
| `DELETE` | `/api/v1/integrations/{id}` | Delete an integration. |
| `POST` | `/api/v1/integrations/{id}/test` | Send a live test request to an integration. |

## System, Backups & Auth

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/system/capabilities` | Host media binaries (`ffmpeg`, `ffprobe`, `vmaf`, `HandBrakeCLI`, `mkvmerge`, `ccextractor`) & verified hardware encoders. |
| `GET` | `/api/v1/system/runtime` | Effective home/data/logs/cache/updates paths, host/port/`uiPort`/`basePath`, timezone, resolved tool paths, and TLS policy. |
| `GET` | `/api/v1/system/version` | Server version, web bundle version (`version.json`), mismatch indicator, and minimum compatible node version. |
| `GET` | `/api/v1/system/processes` | Server PID/memory/uptime and active descendant/tracked media encoder helper processes (admin only). |
| `POST` | `/api/v1/system/restart` | Gracefully cancel embedded jobs, terminate tracked media helpers, and restart the Helm server (admin only). |
| `POST` | `/api/v1/system/restart-ui` | Independently restart the dedicated `--ui-port` listener without interrupting worker jobs (admin only). |
| `POST` | `/api/v1/nodes/version-check` | Evaluate fleet or candidate node version compatibility against the running server. |
| `GET` | `/api/v1/updater/status` | Updater state, staged release, rollback history, fleet version alignments, and auto-update policy (admin only). |
| `PUT` | `/api/v1/updater/policy` | Configure scheduled auto-update window, channel, drain alignment, and rollback retention plan (admin only). |
| `POST` | `/api/v1/updater/check` | Query the configured release catalog (`HELM_UPDATE_INDEX_URL` or GitHub Releases) for available versions & release notes (admin only). |
| `POST` | `/api/v1/updater/packages` | List platform-matched release packages and SHA-256 digests for a target version/OS/arch (admin only). |
| `POST` | `/api/v1/updater/install` | Download, verify SHA-256 checksum, and stage a specific release binary/archive (admin only; disabled in containers). |
| `POST` | `/api/v1/updater/relaunch` | Drain active workers, align idle mismatched remote nodes, and relaunch into a staged release or roll back (`rollback: true`) (admin only). |
| `POST` | `/api/v1/updater/reset` | Reset stalled updater state, restore drain-paused nodes, and remove partial `.part` downloads (admin only). |
| `GET` / `PUT` | `/api/v1/system/settings` | Get or update global settings (including `queue_order`, `queue_priority` (balanced, transcode or health_check), `alternate_libraries` (default false) and `use_file_priority` (default true), described by `GET /api/v1/system/settings/schema?group=queue`). `PUT` requires admin access and rejects reserved internal keys such as `onboarding_state_v1`. |
| `GET` / `PUT` | `/api/v1/system/onboarding` | Get server-wide first-run onboarding state, existing-data detection, and host readiness diagnostics (tools, GPU, runtime paths, workers, backups), or persist `{ "action": "complete" \| "skip" \| "reset", "selectedPath"?: "fresh" \| "tdarr_migrate" \| "restore_backup" }` (admin or open mode only). |
| `POST` | `/api/v1/system/onboarding/check-path` | Validate a candidate `source` or `cache` directory on the server host for existence, readability, writability, free disk space, and source/cache overlap (admin or open mode only). |
| `POST` | `/api/v1/system/backup` | Create a manual hot SQLite backup (`helm-*.db`, admin only). |
| `GET` | `/api/v1/system/backups` | List available backups with `kind` (`manual`, `scheduled`, `pre_restore`, admin only). |
| `GET` / `PUT` | `/api/v1/system/backups/schedule` | Get or update automatic rotating backup schedule (`enabled`, `intervalHours` 1–720, `preferredHour` 0–23, `retentionCount` 1–365; admin only). |
| `POST` | `/api/v1/system/backups/run-scheduled` | Run a scheduled backup (`auto-*.db`) and apply retention pruning immediately (admin only). |
| `GET` | `/api/v1/system/backups/{name}/download` | Download a backup `.db` file. |
| `POST` | `/api/v1/system/backups/{name}/restore` | Live-restore a backup (auto-creates a safety snapshot first). |
| `DELETE` | `/api/v1/system/backups/{name}` | Delete a backup file. |
| `GET` | `/api/v1/auth/status` | Auth enabled state, `hasUsers`, `oidcEnabled`, `oidcProviderName`, and current user info. |
| `POST` | `/api/v1/auth/setup` | Initialize first admin account and enable local auth. |
| `POST` | `/api/v1/auth/login` | Sign in with username/password (sets `HttpOnly` session cookie). |
| `POST` | `/api/v1/auth/logout` | Sign out and invalidate current session. |
| `GET` / `PUT` | `/api/v1/auth/oidc/config` | View (secret redacted) or update optional OIDC/SSO provider settings (admin only). |
| `GET` | `/api/v1/auth/oidc/login` | Start PKCE S256 OpenID Connect authorization redirect. |
| `GET` | `/api/v1/auth/oidc/callback` | Verify OIDC callback, JWKS signature, nonce, provision/link user, and issue session cookie. |
| `POST` | `/api/v1/auth/change-password` | Update current user password. |
| `POST` | `/api/v1/auth/mode` | Enable or disable local auth (admin only). |
| `GET` / `POST` | `/api/v1/auth/users` | List or create users (admin only). |
| `DELETE` | `/api/v1/auth/users/{id}` | Delete a user (admin only). |
| `GET` / `POST` | `/api/v1/auth/api-keys` | List or create scoped API keys (admin only). |
| `DELETE` | `/api/v1/auth/api-keys/{id}` | Revoke and delete an API key (admin only). |

## Filtered queue actions and export

Use `status=transcode_issues`, `status=health_issues` or `status=finished` to group failed and cancelled transcodes, failed and cancelled health checks, or completed and skipped transcodes respectively. These filters also apply to export and bulk preview. The two issue filters return the selected queue’s message in `lastError`. A cancellation remains an issue until the next queue decision. Historical cancellations predating this tracking are available in Reports.

Use `GET /api/v1/files` with `audioCodec`, `minBitrateBps`, `maxBitrateBps`, `minDurationSecs` and `maxDurationSecs` alongside the existing library, status and media filters. Bounds are inclusive whole numbers. `GET /api/v1/files/export.csv` exports the matching IDs in ID order across all pages from one database snapshot. Exports over 64 MiB require narrower filters.

Send the following body to `POST /api/v1/files/selection` to preview across pages.

```json
{"filters":{"status":"queued","audioCodec":"opus"},"action":"skip"}
```

The response includes the matching count, eligible count, example paths and a preview token. Repeat the request with the returned `previewToken` at the top level to apply it. A changed selection returns HTTP 409 and leaves all records untouched. An empty filters object matches the entire index.

Available actions are `skip`, `requeue`, `health_check`, `skip_health` and `reset_priority`. Held, busy, reserved, staged, quarantined and intake records are protected. Skipping a pending health check returns it to unscanned and leaves transcode status unchanged. Use `POST /api/v1/files/bulk` with explicit file IDs for selected rows.

### Staged review and publication recovery

`GET /api/v1/staging/selection` accepts the file browser filters and returns a snapshot of staged IDs, timestamps, paths and sizes across pages. Pass the exact `expectedStagedAt` map and `fileIds` to `POST /api/v1/files/bulk` in batches of up to 200. Each result is independent. Refresh before retrying anything unconfirmed.

- `reviewed` records the review time without publishing or changing expiry.
- `approve` verifies and publishes the cache. Retry after repairing a missing destination using the same staged version.
- `reject` discards the cache and skips the file. `fail` discards it and records an error.
- `requeue_staged` discards the cache before queueing a fresh encode. If cleanup fails the candidate stays staged.

Use `helm ctl staged list [--library ID] [--search TEXT]`, `staged get ID`, `staged approve ID`, `staged reject ID` or `staged verdict ACTION ID...`. The CLI snapshots the current IDs and timestamps before submitting the first verdict.

### Cache inspection

Administrators can open **Files → Staged → Browse caches** or use `helm ctl cache list` (`GET /api/v1/system/cache`). Aliases share a listing. Cleanup is restricted to unlinked regular Helm job files at least 24 hours old on Unix, outside protected roots. Active jobs, staged outputs, handoffs, unfamiliar names, symbolic links and hard links are protected.

`helm ctl cache clean` previews eligible files. Use `cache clean --apply` for a fresh sweep or `cache delete TOKEN` for one listed file. The API accepts an array of 1–1000 inventory tokens under `tokens` via POST to the same endpoint. Refresh after a conflict. Each file is claimed and checked again before deletion. Inspect the individual results for failures.

The global `keep_failed_outputs` setting preserves failed local Quick Profile and server-side remote encoder outputs for diagnosis. These consume cache space until cleaned. Explicit verdicts, transient relay parts and internal Flow scratch files retain their normal cleanup rules.

### Source files and recovery

On a server with authentication enabled, administrators can download indexed sources and move idle media from the Files inspector. `GET /api/v1/files/{id}/download` streams the original. `POST /api/v1/files/{id}/move` takes `relativePath` and `expectedUpdatedAt` from the selected file. Use the same extension under the same canonical source root. A move retains the file ID and job history. It changes only the selected file. Links, stale rows, excluded locations, occupied names and pending work are protected. Moves use the existing publication journal and require Unix file identity support.

Use `helm ctl file` with the following subcommands. The plural `files` also works.

| Command | Effect |
|---|---|
| `upload LIBRARY LOCAL_PATH [--root INDEX] [--subdir DIR]` | Stream a new file to a configured source, then index it. Root indexes start at zero. |
| `download ID LOCAL_PATH` | Stream to a temporary file and publish without replacing an existing local file. |
| `move ID RELATIVE_PATH` | Rename or move under the source root. |
| `set ID priority N` or `set ID status queued` | Update the queue priority or choose queued, hold or skipped. |
| `forget ID` | Remove an idle index entry while keeping the original on disk. A later scan can add it again. |
| `quarantine ID [--reason TEXT]` | Move media into the library's quarantine directory. |
| `restore ID` | Restore the quarantined file if its original path is available. |
| `delete ID --confirm` | Permanently remove an already quarantined file and its record. |

Set `max_pending_outputs` in system settings or the cache browser to cap staged plus running transcodes across all caches. Zero disables this global limit. Per-cache limits and free space reserves still apply. No running task is cancelled when the limit is lowered.

In the inspector, metadata suggestions replace existing standalone video codec, audio codec and height tags in the filename. Audio suggestions require a single codec. Check the editable preview before confirming. Directory names, the extension and companion files are left alone.

## Job performance

Open **Analytics → Job performance** or query `GET /api/v1/stats/query`. The link action copies the filters and a rolling time window. Export writes the displayed groups to CSV. Refresh updates the window against the server clock.

```sh
helm ctl stats query --range 7d --group-by library --job-type transcode --limit 20 --json
helm ctl stats query --range 30d --source all --group-by source --script recorded --json
```

| Parameter | Accepted values |
|---|---|
| `range` | `1h`, `24h` (default), `3d`, `7d`, `30d`, `90d`, `180d`, `365d` |
| `groupBy` | `node` (default), `library`, `jobType`, `source`, `script`, `outcome`, `workerSlot`, `hour`, `day`, `week`, `month` |
| `libraryId`, `nodeId` | Optional IDs. The CLI uses `--library` and `--node`. |
| `jobType` | `transcode` or `health_check`. Omit for both. |
| `source` | `standard` (default), `automation` or `all`. Use `all` to compare sources. |
| `script` | `recorded` or `unrecorded`. Omit to include both. |
| `limit` | 1–200 groups, default 20. Totals always include the full selection. |

The response compares two adjacent windows of equal duration. The start is inclusive and the end exclusive. Time groups use UTC and show the most recent nonempty buckets. Weeks start on Monday and months start on the first day. Hourly rates use only the part of each bucket inside the selected period. Other groups are ordered by descending attempts. Check `truncated` before relying on a complete group list.

Completed and staged jobs count as successful attempts. Their input sizes contribute to throughput. A larger output counts as growth for a successful transcode even if the user later rejects it. For committed savings use the storage ledger. Failures divided by successes plus failures give the failure rate. Cancellations count toward attempts and elapsed times. Durations use valid start and finish timestamps with a midpoint median and nearest-rank 95th percentile. Statistics resets and hidden statistics apply to both sources.

Each window and group includes `standardJobs` and `automationJobs`. Together these equal `jobs`. The same attempts are broken down by queue as `transcodeJobs` and `healthCheckJobs`. Automation jobs carry an automation item ID. A single run can produce multiple job attempts, including handoffs. Notification-only runs and items that never created a job are outside this report.

`scriptJobs` counts attempts with at least one recorded script plugin launch, regardless of outcome. It can overlap either source. The embedded worker tracks Python, Bash, Node, Classic and Flow JS plugin processes when they start and saves the flag when the Flow returns, including errors. Standalone plugin tests and executable plugins are excluded. Jobs from before launch tracking, and jobs interrupted before the flag was saved, can appear as `unrecorded` even if they used a script.
