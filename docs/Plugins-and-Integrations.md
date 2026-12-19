# External Plugins & Native Integrations

## External Plugin Protocol (v1)

Helm supports process-isolated external plugins written in **Python (`python3`)**, **Bash (`bash`)**, **Node.js (`node`)**, or any standalone **executable** binary.

Manage plugins in the **Plugins** tab: browse and install official plugins in 1 click from the **Curated Plugin Registry**, import/export `.helm-plugin.json` bundles, edit inline, enable/disable, or dry-run with the **Test Runner**, and invoke them inside Flows with the **Run External Plugin** (`external_plugin`) block.

### Curated Plugin Registry & Portable Plugin Bundles

Helm ships an offline-ready **Curated Plugin Registry** (`GET /api/v1/plugins/registry`, admin install via `POST /api/v1/plugins/registry/{slug}/install`) with 9 built-in plugins:

| Slug | Runtime | Category | Purpose |
|---|---|---|---|
| `size-codec-gate` | `python3` | Routing | Routes large non-HEVC/AV1 files (`>= minMb`) to `pass` and skips smaller or already-modern files. |
| `release-tag-router` | `bash` | Routing | Matches configurable release markers (`REMUX\|2160p\|IMAX`) in filenames and paths. |
| `lossless-audio-audit` | `node` | Audio | Detects true lossless audio tracks (TrueHD, DTS-HD MA, PCM, FLAC, MLP, ALAC) using stream profiles so lossy DTS core is not misclassified. |
| `hdr-dolby-vision-guard` | `python3` | Routing | Protects Dolby Vision, HDR10/HDR10+, or 10-bit video by routing them onto dedicated branches. |
| `bitrate-per-pixel-gate` | `python3` | Quality | Computes bits-per-pixel efficiency (`minBpp`) so already-compressed files are skipped. |
| `subtitle-count-audit` | `python3` | Subtitles | Flags files with too many subtitle tracks or bitmap subtitles (PGS/VobSub/DVB). |
| `aspect-ratio-crop-detect` | `python3` | Quality | Samples video with FFmpeg `cropdetect` to detect letterbox black bars and emit `detectedCrop`. |
| `duration-episode-classifier` | `python3` | Routing | Separates feature-length movies from TV episodes and short clips via `mediaClass`. |
| `hevc-recipes` | `python3` | Transcode | Encode one primary video to 10-bit HEVC while copying other streams into MKV. |

Inspect any registry plugin's full source code and sample `configJson` before installing, reset a customized plugin back to the official registry script, or export/import any plugin as a versioned `.helm-plugin.json` (`schemaVersion: 1`, `kind: "helm.plugin"`).

### CommonJS modules and library stacks

Only install code you trust. Reading installed module details executes JavaScript with the server account's permissions. Process timeouts and output checks do not sandbox code. The embedded worker handles external plugins. Remote nodes receive no plugin scripts.

Use **Build plugin** to combine filters with an action or install a CommonJS module with `details()` and `plugin()` exports. The `classic` runtime reads `Inputs` defaults and expects a Boolean `processFile`. Filters route to pass or alternate. Transcodes and remuxes can request supported FFmpeg or HandBrake options. The host supplies the input and cache destination. Unsupported options and requeue requests fail. The `flowjs` runtime supports numbered outputs 1–8 and returned variables. Modules that require automatic package installation or direct host database callbacks need adaptation.

Use **Build stack** to add installed plugins or paste an array of steps. Map unknown identifiers to installed slugs. Pasting JSON never installs code. A repeated step may have its own inputs. Disabled steps stay in the stack and are omitted during compilation. Saving an assignment creates a staged Flow for the selected library and leaves shared Flows intact. Reload after a revision conflict.

```sh
helm ctl library plugin list LIBRARY_ID
helm ctl library plugin add LIBRARY_ID PLUGIN_SLUG
helm ctl library plugin set LIBRARY_ID 1 false
```

Positions start at one. Confirm replacement before assigning a stack over a hand-written Flow.

### Catalog revisions

Import a JSON array of registry entries or configure `HELM_PLUGIN_CATALOG_URL` with a direct HTTPS URL. Redirects are refused. The limit is 1,000 entries and 4 MiB. Set `HELM_PLUGIN_REFRESH_HOURS` to 1–8760 for periodic metadata refresh. The built-in entries are protected.

Use `helm ctl plugin sync` to refresh metadata and `helm ctl plugin repo-versions` to see revisions. Use `pin REVISION` or `unpin` to select a snapshot or track the latest. Refresh and pinning leave installed scripts alone. Inspect source before using `helm ctl plugin update SLUG`. Overwriting local edits requires explicit approval.

### HEVC recipes

The `hevc-recipes` sample uses `"preview": true` to list modes without encoding. Remove that flag to encode. Use a staging destination. The encoder needs FFmpeg with 10-bit libx265 and ffprobe. For longer jobs that may exceed the 600-second plugin timeout, run the batch script from the project root.

```sh
python3 scripts/hevc_recipes.py medium-18 manifest.json output
```

Supply a JSON array such as `["episode-01.mkv", "episode-02.mkv"]`. Relative paths start at the manifest directory. Use unique file stems and one writer per output directory. The script checks stream layout, attachments, chapters and duration. It records hashes, output bytes and measured video bitrate in `episodes.csv`. Repeat the command to resume. Existing destinations must match a recorded input and output hash.

- `medium-12`, `medium-15`, `medium-18`, `slow-15` and `slow-16` select preset and constant rate factor.
- `medium-2330k` requests 2,330 kb/s video.
- `fast-800mb` and `medium-600mb` budget for copied packets and reserve muxing space. Outputs above 800,000,000 or 600,000,000 bytes respectively fail verification.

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
    "videoBitrateBps": 3500000,
    "audioCodecs": ["aac"],
    "subtitleCodecs": ["subrip"],
    "audioTracks": [{ "codecName": "aac", "profile": "LC", "channels": 2, "bitrateBps": 192000, "language": "eng" }],
    "subtitleTracks": [{ "codecName": "subrip", "language": "eng" }],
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
