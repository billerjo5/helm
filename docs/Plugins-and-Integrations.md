# External Plugins & Native Integrations

## External Plugin Protocol (v1)

Helm supports process-isolated external plugins written in **Python (`python3`)**, **Bash (`bash`)**, **Node.js (`node`)**, or any standalone **executable** binary.

Manage plugins in the **Plugins** tab (create from built-in starter templates, edit inline, enable/disable, or dry-run with the **Test Runner**) and invoke them inside Flows with the **Run External Plugin** (`external_plugin`) block.

### Protocol Contract (JSON over `stdin` / `stdout`)

Helm writes one JSON object to the plugin's `stdin` and expects one JSON object on `stdout`:

**Input (`stdin`):**
```json
{
  "protocolVersion": 1,
  "pluginId": "plugin-uuid",
  "pluginSlug": "size-codec-gate",
  "config": { "minMb": 500 },
  "file": {
    "id": "file-uuid",
    "libraryId": "library-uuid",
    "fileName": "Movie.mkv",
    "relativePath": "Movies/Movie.mkv",
    "absPath": "/media/Movies/Movie.mkv",
    "extension": "mkv",
    "sizeBytes": 2500000000,
    "videoCodec": "h264",
    "videoWidth": 1920,
    "videoHeight": 1080,
    "audioCodecs": ["aac"],
    "subtitleCodecs": ["subrip"],
    "durationSecs": 5400.0
  },
  "workingPath": "/media/Movies/Movie.mkv",
  "cacheDir": "/data/cache",
  "variables": {
    "qualityMetrics": { "...": "present if measured upstream" }
  }
}
```

**Output (`stdout`):**
```json
{
  "branch": "pass",
  "message": "File meets size threshold (2384.2 MB >= 500 MB)",
  "newWorkingPath": null,
  "variables": { "sizeMb": 2384.2 }
}
```

### Security & Isolation Guarantees
- **Branch routing:** `branch` must be `"pass"`, `"alt"`, or `"fail"`. Non-zero exit codes always force `"fail"` even if stdout claims `"pass"`.
- **Cache-directory containment:** If a plugin returns `newWorkingPath`, Helm canonicalizes the path, verifies it resides strictly inside `cacheDir`, runs `ffprobe` + media verification, and invalidates any prior `qualityMetrics`.
- **Reserved variables:** Plugins can read `input.variables.qualityMetrics` (when measured upstream) but cannot overwrite the reserved `qualityMetrics` key.
- **Process group & timeout safety:** Plugins run in an isolated process group (`setsid` on Unix) with configurable timeouts (`1–600s`) and immediate cancellation cleanup (reaping detached descendant processes cleanly).
- **Embedded-only execution:** Flows containing `external_plugin` run strictly on the embedded server node.

---

## Native Integrations

Configure integrations under **Integrations** (each has a built-in **Test Connection** button):

| Provider | What It Does |
|---|---|
| **Sonarr** | Triggers a `RescanSeries` / refresh command via `/api/v3/command` with `X-Api-Key`. |
| **Radarr** | Triggers a `RescanMovie` / refresh command via `/api/v3/command` with `X-Api-Key`. |
| **Plex** | Triggers a library section refresh (`/library/sections/{id}/refresh`) via `X-Plex-Token`. |
| **Jellyfin** | Triggers a library refresh (`/Library/Refresh`) via `X-Emby-Token`. |
| **Discord** | Posts rich color-coded embeds to a Discord webhook URL. |
| **Slack** | Posts formatted event notifications to a Slack Incoming Webhook URL. |
| **Signed Webhook** | POSTs structured JSON with an `X-Helm-Signature-256: sha256=<hex>` HMAC-SHA256 signature header when a signing secret is configured. |

### Triggering Integrations
1. **Automatic Event Subscriptions:** Enable `on_job_completed`, `on_job_failed`, `on_job_staged`, or `on_scan_added` directly on each Integration.
2. **Flow Studio:** Add a **Notify Integration** (`notify_integration`) block anywhere after encoding/staging.
3. **Automations:** Schedule or event-trigger an Integration from the **Automations** page.
