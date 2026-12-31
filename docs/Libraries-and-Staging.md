# Libraries, Health Checks & Staging

Migrating an existing setup? See [Import from Tdarr](Tdarr-Migration) for supported sources, path mapping and undo.

## Configuring a Library

Each library in **Libraries** defines an independent processing policy:

| Setting | Description |
|---|---|
| **Source Paths** | One or more root directories scanned recursively for media files. |
| **Cache Directory** | Isolated working directory for temporary encodes, remuxes, and bounded perceptual quality scratch chunks. Always place on fast local storage (SSD/NVMe) with enough headroom for active workers. |
| **Output Directory** *(optional)* | When set, completed outputs are written here (preserving relative subfolder structure) and original source files are left untouched. When empty, Helm atomically replaces the original file after verification. |
| **Container Filter** | File extensions included during scans (e.g. `mkv, mp4, mov, avi, ts, m4v, webm`). |
| **Exclude Patterns** | Substring / path exclusions skipped during scanning (e.g. `.trickplay`, `@eaDir`, `extras`). |
| **Folder Watch** | Real-time filesystem watcher (`notify`) that detects new or modified files without waiting for a full scan. |
| **Scan Interval** | Periodic background rescan interval in seconds (`0` disables periodic rescans). |
| **Scan on server start** | Scan this library when the server starts, unless the library is paused. Off by default. |
| **Parallel probes** | Limit concurrent probes in this library to 1–32. The default is 4. |
| **Stable time** | Wait up to 30 days for a file to stay unchanged before probing it. Enter the interval in seconds. The default of 0 disables the delay. |
| **Skip hardlinked files** | Defer files with more than one hardlink, including links outside the library. Off by default. |
| **7×24 Weekly Schedule** | 168-slot hourly schedule grid controlling exactly when workers may dispatch jobs for this library. |
| **Queue Priority** | Integer weight from `-1000` to `1000` (default `0`). Workers always drain queued transcode and health-check jobs from higher-priority libraries before lower-priority libraries. |
| **Queue Dispatch Order** | Optional per-library ordering strategy. See [Queue ordering](#dispatch-priority--queue-order). When unset (`null`), the library inherits the global default from **Settings → Queue & Scheduling Defaults**. |
| **Staging Mode** | Holds completed outputs in cache (`status = staged`) for manual inspection before you approve, reject or mark an output failed. |
| **Pending output limit** | Pause new transcodes when staged files plus running transcodes reach this count. Zero disables the limit. |
| **Free space reserve (MiB)** | Pause new transcodes at or below this much free space on the server cache volume. Zero disables the reserve. |
| **Staged Auto-Expiry** | Optional per-library expiration timer (`stagingAutoExpireHours`, `0` = disabled, up to `8760`) with configurable `stagingExpireAction`: **Auto-Reject** (`reject`, default — deletes the staged cache file and marks the item `skipped` to reclaim space) or **Auto-Approve** (`approve` — atomically commits the staged output after the waiting period using the full source-identity safety guard). |
| **Corrupted File Quarantine** | Optional isolated `quarantineDir` and opt-in `autoQuarantineCorrupted` toggle. Automatically (or manually from **Files**) moves corrupted files out of source folders while preserving subfolder structure, with 1-click **Restore** or **Permanent Delete**. |
| **Assigned Flow vs Quick Profile** | Assign a visual DAG Flow from **Flows**, or fall back to the library's built-in Quick Transcode Profile. |

---

## Waiting for incoming files

If a downloader or another program writes directly into a source folder, try a **Stable time** of 120 seconds. Helm starts the timer when it first sees the file. Each observed change in size or modification time restarts the timer. A pause longer than the interval can look like a finished copy, so choose an interval longer than typical pauses.

Open **Queues & Files → Intake** to see why a file is waiting and when Helm will check again. The wait survives server restarts and blocks probing, transcoding and health checks. Helm rechecks pending files even with folder watch and periodic scans disabled. Workers check the source again before starting a job when either intake option is enabled. With **Skip hardlinked files** enabled, Helm also rechecks the link count before committing cached output and immediately before each direct MKV header edit.

- **Check again** checks the file immediately. Helm also checks hardlinked files on scans and every five minutes. Removing the extra links allows processing once the stable time has elapsed. If a scheduled intake check fails or takes longer than 30 seconds, Helm keeps both queues blocked for that file and schedules a retry in 30 seconds. Check the source mount and library filters if this persists.
- **Release timer now** skips the remaining delay for a finished copy. Helm checks the file again and retains the hold if it changed or still has multiple links under the hardlink policy.
- **Hold** pauses both queues independently of intake. Requeue releases a manual hold. It leaves any remaining intake wait in place.

## Quick Profile

Select an engine and a target container. Choose `original` to keep each input extension. The encoder must support the selected container and Helm checks the result before publication. Use codec lists to include or exclude files. Disabling a rule keeps its value for later. Video rules can also restrict width, height and file size. Audio-only files have their own size range and optional FFmpeg policy.

Use structured controls for ordinary encodes. For HandBrake you can select a named preset or import its JSON and run the preset without additional encoding overrides. Custom arguments are for trusted operators. Helm supplies the source and destination. For FFmpeg put input options before `<io>` and output options after it when using the CLI. Custom commands and presets still need to preserve the required tracks, chapters and attachments. A preset that only retains the first audio stream can therefore fail verification on multilingual input.

Inspect and edit the policy with `helm ctl library basic show`, `helm ctl library basic set` and `helm ctl library codec`. Append `--help` for arguments and examples of supported options.

## Health Checks

- **Off** disables automatic checks. You can still request checks from **Files**.
- **Quick** checks the container and playable streams with FFprobe or scans titles with HandBrakeCLI. HandBrake can report zero titles for unsupported media. That result alone cannot trigger quarantine.
- **Thorough** decodes the file with FFmpeg to detect truncated files, bitstream errors and broken packets.
- **Both** runs the quick check first and continues to a full decode if it passes.

Choose CPU and GPU worker eligibility in the library. Configure the decoder and separate input and output arguments for each worker type in **Nodes**. With fallback enabled, a failed hardware decode is retried on the CPU. With fallback disabled, a GPU failure is an operational error and cannot by itself trigger quarantine.

Files track `healthStatus` independently from transcode `status`: `unscanned`, `queued`, `healthy`, `corrupted`, or `error`.

---

## Output checks

In **Libraries → Output checks**, choose how Helm handles attachments and duration for Quick Profile and Flow jobs.

- Leave **Remove embedded attachments** off to preserve subtitle fonts. Helm compares the name, MIME type, title and SHA-256 payload of each attachment and checks the chapter count. For files with fonts, use FFmpeg or MKVToolNix with MKV output. Use MKVToolNix for embedded cover art. An incompatible conversion stops before encoding. Enable removal only if losing all attachments is acceptable. The API field is `transcodeProfile.stripAttachments`, which defaults to `false`.
- Set **Maximum duration difference** to `1` to accept up to one second of change in either direction, including on short clips. Missing duration metadata fails this check. The API field `transcodeProfile.durationToleranceSecs` accepts 0 through 3600 seconds. A blank field or `null` keeps the percentage check on inputs longer than five seconds.
- FFmpeg copies additional video angles and applies video filters to the primary stream. Helm checks the planned audio and subtitle order, languages and codecs, plus MKV default and forced flags. Use the profile and Flow controls for track selection and chapter removal. In structured mode, FFmpeg arguments that override the track plan, such as `-sn`, `-c:a` or `-map_chapters`, stop the job before encoding. Existing `-map 0:t? -c:t copy` font mappings remain supported.
- Remote workers check each operation. The server probes returned media again and checks it against the source and the permitted Flow selections. Look in the job report for the mismatched track or attachment.

## Staging capacity

Set limits in **Libraries → Staging capacity**. Both default to zero. In **Queues & Files → Staged**, check the number of staged and running files, the free space and any pause reason. The Dashboard also shows blocked caches.

Helm applies the smallest nonzero pending limit and largest free space reserve across libraries using the same cache directory. For example, if the limit is 10 and there are 7 staged files and 2 transcodes running, one more transcode can start. Every transcode reserves a slot because a Flow can choose to stage an output. Health checks continue, and other caches can still dispatch. Reviewing files or freeing space lets work resume automatically.

The reserve checks available space on the server before dispatch, including for remote jobs. For a new cache directory, Helm checks its nearest existing parent. If the free space check fails, new transcodes wait only on the affected cache and only if it has a reserve. Running jobs continue and can use more space, so allow headroom for their temporary files. Remote workers may also need local scratch space.

When any limit is enabled, Helm resolves cache paths before checking space so different paths to the same directory share one budget. If a path cannot be resolved, Helm cannot tell which libraries share that cache. It pauses all new transcodes, shows the unresolved path and retries automatically. Health checks and running jobs continue.

## Staging Queue & Atomic Safety

Select up to 200 outputs in **Queues & Files → Staged**. Choose **Approve**, **Reject** or **Mark failed** and confirm the listed paths. The results show each decision independently, including any file that was busy or had changed. A failed approval leaves the output available for review. If cleanup is pending, Helm retries removal of the discarded cache file in the background.

Review pending outputs before changing source, output or cache paths, deleting a library, or requeuing or removing a staged file.

**Upgrading with pending reviews** — Outputs staged before Helm recorded SHA-256 fingerprints cannot be approved. Approve them before upgrading, or reject them and requeue the source after upgrading. Auto-approval also requires a fingerprint.

When **Staging Mode** is enabled (or a Flow terminates at **Hold in Staging Queue**):

1. Helm verifies the encoded file in `cache_dir` and records a SHA-256 fingerprint of the staged bytes, the original source's `(size_bytes, mtime_ms)` identity plus any measured **Perceptual Quality Metrics**.
2. The file appears under **Files → Staged** showing:
   - Original size → Staged size delta
   - Color-coded `VMAF`, `SSIM2`, `CAMBI`, and `SSIM` badges (when measured)
   - Full File Inspector breakdown (Quality Metrics card, Audio & Subtitle Track inventory, Job History, raw `ffprobe` JSON)
3. **Approve**
   - The confirmation dialog lists each SRT that Helm will create or replace. For a subtitle-only approval, the original video stays in place and Helm discards the cached preview. The video replacement steps below apply only to jobs with a video output.
   - Re-checks that the source file has not been modified since encoding started.
   - Probes the stage and checks its SHA-256 again on the destination filesystem before publication. A modified or swapped file fails even when its byte count is unchanged. Staging and approval each read the entire output once for hashing.
   - Atomically replaces the original file (handling container changes like `.mp4` → `.mkv` cleanly and deleting the old file only after the new file is safely synced in place), or writes into `output_dir`.
   - Clears `staged_cache_path` and `staged_quality_metrics_json` and updates the indexed metadata from the new file's `ffprobe` summary.
4. **Reject**
   - Deletes the staged cache file, clears staged metadata, and marks the file `skipped` (leaving the original untouched).
5. **Mark failed**
   - Discards the staged output, keeps the original, and records the review decision in **Errors**. Requeue the file to retry. The original job report remains intact.
6. **Staged Auto-Expiry**
   - When `stagingAutoExpireHours > 0`, Helm's background sweep checks `staged_at` every minute and displays live countdown timers in **Files → Staged**.
   - **Auto-Reject** safely deletes expired cache files and marks items `skipped` to prevent unbounded cache growth.
   - **Auto-Approve** runs the exact same guarded atomic commit pipeline (re-verifying original file `(size_bytes, mtime_ms)` and probing the staged file). If auto-approve fails (e.g., original changed externally), the stale cache file is cleaned up and the item transitions to `error` with details instead of retrying indefinitely.

---

## Corrupted File Quarantine

Configure a **Quarantine Directory** (`quarantineDir`) on a library to isolate unreadable or corrupted media out of active media folders:

- Enable **Auto-quarantine files with confirmed corruption** to move files after a health check detects invalid media data or a recognized decode failure. Missing tools, storage failures, cancellations and unclassified errors leave files in place. Update remote agents to enable confirmed corruption reports. Older agents can flag files for manual review.
- In **Files**, you can also move a file manually. Helm preserves relative directories and chooses a new name on collision. Across filesystems, it copies and syncs the file before removing the source. Scans skip quarantine directories and preserve the original record.
- Before a quarantine or restore, Helm records the exact paths in SQLite and reserves the original file under a private name. If another application creates a replacement, Helm leaves it in place. After an interruption Helm finishes or rolls back pending moves at startup. If storage is unavailable, the record stays protected and Helm retries every minute.
- In **Files → Quarantined**, inspect the reason and path. **Restore Original** leaves the file on hold and unscanned, and refuses to overwrite an existing replacement. **Delete Permanently** removes the isolated file from disk and deletes its record.
- Restore or delete quarantined files before changing source or quarantine paths or deleting a library. Helm blocks these changes while the library has quarantined files or active operations.

---

## Queue Ordering & Advanced File Filtering

### Dispatch Priority & Queue Order

Workers use the following rules for transcodes and health checks.

1. **Library Priority Tiers:** Enabled libraries within their active 7×24 schedule are grouped by `priority` (descending, `-1000..=1000`). A library with priority `+50` always drains ahead of a priority `0` library.
2. **Per-Library or Global Queue Order:** Within a priority tier, each library orders its queued files using its `queueOrder` override, or falls back to the **Global Default Queue Order** configured in **Settings → Queue & Scheduling Defaults** (and directly inline on **Files → Queued** for administrators):
   - `oldest_first` — Earliest indexed files first (FIFO, default).
   - `newest_first` — Most recently indexed files first.
   - `largest_first` — Largest file size first (reclaim disk space fastest).
   - `smallest_first` — Smallest file size first (clear quick wins fastest).
   - `path_asc` / `path_desc` — Alphabetical A → Z or Z → A by file path (ideal for processing TV episodes in order).
   - `no_sort` uses SQLite row order within the priority tier.
   - `created_newest` / `created_oldest` use filesystem birth time. Run an incremental scan after upgrading to populate existing entries. Filesystems without birth time leave this field unknown.
   - `modified_newest` / `modified_oldest` use the on-disk modification time.
   - Use `_asc` or `_desc` with `filename`, `container` (extension), `audio_codec` (first stream), `video_codec`, `duration`, `resolution` (pixel count) or `bitrate`. Missing measurements sort last.

Use `helm ctl queue show` to inspect the default and available policies. Administrators can change the global policy with `helm ctl queue sort duration_desc`. A library override still takes precedence.

Under **Settings → Queue & Scheduling Defaults**, administrators can also set three independent preferences. The example below enables library rotation, keeps saved file priorities active and favors health checks.

```sh
helm ctl queue priority --jobs health_check --libraries true --files true
helm ctl queue show
```

- **Queue preference** defaults to `balanced`, which lets both pools run independently. With `transcode` or `health_check`, workers defer new claims from the other queue for a dispatch cycle when eligible preferred work is waiting anywhere in the fleet. A busy pool with a backlog counts. A disabled pool or a library with no compatible online worker does not. Running jobs, handoffs and scheduled Flow automations continue. A continuous preferred backlog can keep the other queue waiting.
- **Alternate libraries** defaults to off. With `--libraries true`, each queue favors the least recently served eligible library of equal priority, using library ID to break ties. Each library keeps its own sort order. Rotation starts over on server restart. Previewing pages leaves the rotation unchanged.
- **Apply saved file priorities** defaults to on. Higher file priorities go first within a library priority tier, before rotation and sorting. Set `--files false` to ignore them while retaining the saved values. Omit any flags to leave those settings unchanged.

### Diagnose and retry

Each queue records its own failure or cancellation message. Requeuing clears that queue’s cancellation, so a later manual skip or hold stays out of cancellation retries. Cancellations from before this upgrade remain in Reports. Helm cannot tell whether an operator subsequently skipped or held those files.

On **Files**, choose **Failed & cancelled transcodes** or **Health issues & cancellations**. Recognized errors show a suggested cause and a recovery step. Expand **Original error** to read the source message.

After correcting the cause, choose **Preview all pages** to confirm eligible retries for the current filters. If a file changes, refresh the preview. Cancelled transcodes remain held until you explicitly release them. Health retries queue a new check. A quarantined file must be restored first.

To stop work, filter **Reports** by **Running** and choose **Review cancellations on this page**. Remove any jobs you want to keep. The confirmation targets only the listed job IDs even if the table refreshes. A stop request may take time to finish. If the worker could not be signalled, check the refreshed job status before retrying.

### Sorting & Filtering in **Files**

- **Sort selector:** Sort by `Recently Updated`, `Dispatch Order (Queue)` (shows the configured priority + queue order across matching files, auto-selected when clicking the **Queued** tab), `File Size`, `Bitrate`, `Path`, `Indexed Date`, or `File Modified`. Paused libraries, 7×24 schedules, and worker node restrictions can change what runs next.
- **Advanced Media Filters:** Expand the **Filters** drawer to combine server-side filters by **Video Codec** (including aliases like `hevc`/`h265`, `h264`/`avc`, `av1`), **Resolution** (`4K`, `1080p`, `720p`, `SD`), **HDR** (`HDR Only`, `SDR Only`), **Container** (`mkv`, `mp4`, etc.), **Min/Max Size (MB)**, and **Folder / Path Contains**, alongside the existing status, health, library, and search filters.

---

## Bulk File Actions

For files outside staging, select rows in **Queues & Files** and choose a bulk action.
- **Requeue** — Resets eligible files to `queued` for transcoding.
- **Health Check** — Queues selected files for health verification.
- **Hold** — Pauses both transcodes and health checks until you release the hold.
- **Skip** — Marks selected files `skipped`.
- **Remove DB** — Removes records from Helm's database (never deletes media files from disk).

Active (`processing`) files are automatically protected and skipped during bulk mutations.

## Clone a library or copy selected settings

Select a saved library. **Clone** creates an independent, paused library with a new ID. Enter its source folders and check the cache, output and quarantine locations. The clone inherits the saved filters, processing profile, Flow assignment, weekly schedule and variables. It starts with an empty index. A blank output folder means in-place processing when you resume.

Choose **Copy settings** to update existing libraries. Select the policy groups and destinations, then choose **Preview changes**. Review each before and after value before applying. Helm preserves each destination’s name, paths and paused state. If the source or a destination changes after preview, generate a new preview. All changes commit together.

API clients can preview with `POST /api/v1/libraries/{id}/copy-settings` and this body.

```json
{"targetIds":["destination-a","destination-b"],"groups":["filters","schedule"]}
```

Repeat the request with the returned `previewToken` added to the body to apply the changes. Available groups are `filters`, `scanner`, `processing`, `health`, `staging`, `queue`, `schedule` and `variables`. The processing group includes the assigned Flow. The staging group includes auto-expiry and automatic quarantine settings.

## Maintain a library

**Scan New** handles changed files. **Fresh Scan** re-probes existing files and keeps prior decisions for unchanged media. **Clear Index & Rescan** rebuilds idle decisions and priorities. **Fresh Scan All** applies that rebuild across libraries. Cancelling stops remaining probes and skips the final cleanup if it has yet to start. Updates that have already committed remain in the index.

Requeue controls cover all pages. Active files, staged outputs, pending moves, queued automation items, Flow handoffs and quarantine records are protected. **Clear Library Records** removes idle index entries while preserving source files and configuration. Statistics resets change the analytics baseline and preserve the job and storage histories.

**Upload Media** streams to an existing folder in a configured source. Uploads require a supported extension, readable audio or video, and a destination filesystem that supports hard links for publication without overwriting existing files. The default file size limit is 16 GiB. Set `HELM_MAX_UPLOAD_BYTES` to change the limit in bytes. Cancel pending files in the queue or inspect a failed file to see its error.

## Library commands

Use `helm ctl libraries describe` to inspect configuration fields and `--json` for script output. For example, these commands show the current profile and preview a settings transfer.

```sh
helm ctl libraries list
helm ctl libraries status "$LIBRARY_ID"
helm ctl libraries get "$LIBRARY_ID" transcodeProfile.targetCodec
helm ctl libraries copy-settings "$LIBRARY_ID" "$DESTINATION_ID" --groups filters,schedule --dry-run --json
helm ctl config-history list --deleted
```

Omit `--dry-run` to fetch a new preview and immediately apply it. Use the HTTP endpoint and the exact token from a previous preview when the operation must fail if settings have changed since review. Moving a library changes its processing priority. If priorities are tied, Helm can rebalance several libraries together.
