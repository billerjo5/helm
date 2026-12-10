# Libraries, Health Checks & Staging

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
| **7×24 Weekly Schedule** | 168-slot hourly schedule grid controlling exactly when workers may dispatch jobs for this library. |
| **Staging Mode** | Holds completed outputs in cache (`status = staged`) for manual inspection and Approve/Reject before replacing the original. |
| **Assigned Flow vs Quick Profile** | Assign a visual DAG Flow from **Flows**, or fall back to the library's built-in Quick Transcode Profile. |

---

## Health Checks

Helm supports three per-library health-check modes (plus manual bulk health checks from **Files**):

- **`off`** — No automatic health checks.
- **`quick`** — Runs `ffprobe` and verifies container integrity and at least one playable video or audio stream.
- **`thorough`** — Runs a full-frame `ffmpeg -v error -i <file> -f null -` decode across the entire file to detect bitstream corruption, truncated files, or broken packets.

Files track `healthStatus` independently from transcode `status`: `unscanned`, `queued`, `healthy`, `corrupted`, or `error`.

---

## Staging Queue & Atomic Safety

When **Staging Mode** is enabled (or a Flow terminates at **Hold in Staging Queue**):

1. Helm verifies the encoded file in `cache_dir` and records the original source's `(size_bytes, mtime_ms)` identity plus any measured **Perceptual Quality Metrics**.
2. The file appears under **Files → Staged** showing:
   - Original size → Staged size delta
   - Color-coded `VMAF`, `SSIM2`, `CAMBI`, and `SSIM` badges (when measured)
   - Full File Inspector breakdown (Quality Metrics card, Audio & Subtitle Track inventory, Job History, raw `ffprobe` JSON)
3. **Approve & Replace:**
   - Re-checks that the source file has not been modified since encoding started.
   - Atomically replaces the original file (handling container changes like `.mp4` → `.mkv` cleanly and deleting the old file only after the new file is safely synced in place), or writes into `output_dir`.
   - Clears `staged_cache_path` and `staged_quality_metrics_json` and updates the indexed metadata from the new file's `ffprobe` summary.
4. **Reject:**
   - Deletes the staged cache file, clears staged metadata, and moves the file to `hold` (leaving the original untouched).

---

## Bulk File Actions

In **Files**, select any rows and apply bulk actions:
- **Requeue** — Resets eligible files to `queued` for transcoding.
- **Health Check** — Queues selected files for health verification.
- **Hold** — Pauses selected files so workers skip them.
- **Skip** — Marks selected files `skipped`.
- **Remove DB** — Removes records from Helm's database (never deletes media files from disk).

Active (`processing`) files are automatically protected and skipped during bulk mutations.
