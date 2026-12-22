# Flow Studio & Automations

Helm includes a native visual **DAG Flow Studio** (powered by React Flow) with **48 built-in blocks**, reusable **Sub-Flows**, **Bounded Quality Step-Down / Retry Loops**, **Reusable Global & Library Variables**, **Flow-Wide Error Recovery (`on_flow_error`)**, **Mid-Flow Tag Handoff (`require_node_tag`)**, strict graph validation, starter templates, and a **Dry-Run Flow Simulator**.

## Flows Overview & Editor

Opening **Flows** lands on the **Flows Overview** grid, where each Flow displays:
- Custom Flow vs Starter Template badge
- Highlight tags (`FFmpeg`, `HandBrake`, `MKVToolNix`, `MKVPropEdit`, `HDR / DV`, `HW Routing`, `Quality Metrics`, `Step-Down Loop`, `Sub-Flow`, `Track Cleanup`, `Health Check`, `Plugin`, `Staging`, `Replace`, `Notify`)
- Node & edge counts and which Libraries currently use the Flow
- Quick actions: **Open in Studio**, **Clone**, **Delete**

Inside **Flow Studio**, drag blocks from the left palette, connect output ports to inputs, edit node settings in the right inspector, and save or test with the **Simulator**.

## Graph Validation Rules

Every Flow is validated before saving and before execution (`validate_flow_graph` and `validate_flow_references` in `crates/helm-flow/src/catalog.rs`):
- Exactly one `input_file` entry node.
- Strictly acyclic DAG (intra-flow cycles, self-loops, and cross-flow sub-flow recursion cycles like `A -> B -> A` are rejected).
- Maximum sub-flow nesting depth is bounded at `8`, and total execution steps across parent + sub-flows + retries are capped at `400`.
- Every output port may have at most one outgoing edge.
- Flows currently referenced by a Library **or** another Flow's `sub_flow` / `retry_sub_flow` block cannot be deleted (`409 Conflict`).
- Block-specific parameters are strictly validated (regex syntax, `http(s)://` webhook URLs, plugin slugs & JSON configs, finite numeric thresholds, step-down/retry attempt & CRF bounds, and valid enum options).

---

## Dry-Run Flow Simulator

Click **Simulate** in Flow Studio and pick any scanned file from any library. Helm walks the DAG in memory using the file's stored `ffprobe` metadata — **without spawning external binaries, touching disk, or sending webhooks** — and reports:
- Step-by-step branch path taken
- Exact generated `ffmpeg` / `HandBrakeCLI` / `mkvmerge` / `mkvpropedit` command previews
- Predicted GPU usage
- Final terminal outcome (`replace`, `stage`, `skip`, `fail`, or `no_terminal_action`)
- Explicit warnings whenever a downstream check depends on real post-encode probing (e.g. post-encode file size, bitrate, quality score, or post-plugin state).

---

## Complete Built-in Block Reference (45 Blocks)

### Entry & Control
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `input_file` | Input File | `out` | Flow entry point receiving the queued file and `ffprobe` metadata. |
| `on_flow_error` | On Flow Error | `out` | Optional flow-wide error handler triggered on unhandled failures (exposes `{{error.message}}`, optionally resets the working file to source, and runs recovery/notification blocks). |
| `set_variable` | Set Variable | `out` | Sets a flow-scoped variable usable downstream via `{{var.key}}` (supports `{{file.*}}`, `{{lib.*}}`, `{{global.*}}`, `{{error.message}}`). |
| `check_variable` | Check Variable | `true`, `false` | Branches on a resolved flow/library/global variable (`equals`, `not_equals`, `contains`, `exists`, `gt`, `lt`). |
| `require_node_tag` | Require Node Tag / Handoff | `out` | Hands off execution mid-flow to a worker node carrying the requested tags (or back to the embedded server via `requireEmbedded: true` to preserve server-only credential handling). |
| `stop_skip` | Stop / Skip File | *(none)* | Cleanly ends the flow without replacing the file (marks `skipped`). |
| `fail_flow` | Fail Flow | *(none)* | Aborts the flow with a custom error message (preserves measured quality metrics on the job report). |
| `comment` | Comment / Passthrough | `out` | Adds inline documentation and passes execution straight through. |
| `sub_flow` | Call Sub-Flow | `done`, `skipped`, `error` | Invokes another saved Flow as a reusable stage (`working` chained or `original` fresh start, optional commit propagation; rolls back state & deletes temp files on skip/error). Works on both embedded and remote nodes. |
| `retry_sub_flow` | Bounded Retry / Step-Down Loop | `pass`, `skipped`, `exhausted` | Runs a Sub-Flow up to `maxAttempts` (1–10) from the pre-loop file snapshot (zero generational loss), stepping FFmpeg/HandBrake CRF/CQ by `qualityStep` on each retry until it passes. |

### Conditions
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `check_video_codec` | Check Video Codec | `match`, `other` | Matches normalized video codec list (`hevc`/`h265`, `h264`/`avc`, `av1`, etc.). |
| `check_resolution` | Check Resolution | `true`, `false` | Compares video height (`gte`, `gt`, `lte`, `lt`) against pixels (e.g. `2160`, `1080`). |
| `check_hdr` | Check HDR / Dolby Vision | `true`, `false` | Branches on `any_hdr`, `dv_or_hdr10_plus`, `dolby_vision`, `dv_profile_5`, `dv_profile_7`, `dv_profile_8`, `hdr10_plus`, `hdr10`, `hlg`, `10bit_plus`, or `sdr`. |
| `check_video_properties` | Check Video Properties | `true`, `false` | Inspects interlacing (`field_order`), frame rate (FPS), duration (min), video-stream bitrate (Mbps), bit depth, BT.2020 color space, pixel format substring, chapters, or embedded attachments. |
| `check_hw_encoder` | Check Hardware Encoder | `available`, `unavailable` | Branches dynamically on the executing node's verified GPU encoders (`any_gpu`, `any_hevc_hw`, `any_av1_hw`, `any_h264_hw`, or specific `hevc_nvenc`/`av1_nvenc`/`hevc_vaapi`/`hevc_qsv`/`hevc_amf`/`hevc_videotoolbox`). |
| `check_container` | Check Container | `match`, `other` | Matches file extension/container list (`mkv`, `mp4`, `mov`, etc.). |
| `check_audio_codec` | Check Audio Codec | `match`, `other` | Branches if any audio stream matches a codec list (`dts`/`dca`, `truehd`, `aac`, etc.). |
| `check_audio_tracks` | Check Audio Tracks | `match`, `other` | Inspects missing stereo/5.1 compat track, max channels, commentary/AD, unwanted languages, or track count. |
| `check_subtitle_codec` | Check Subtitle Tracks | `match`, `other` | Inspects bitmap/image subs (PGS/VobSub/DVB), SDH, commentary, unwanted languages, codec match, or any subs. |
| `check_file_size` | Check File Size | `true`, `false` | Compares working file size in MB (`gt`, `lt`). |
| `check_bitrate` | Check Bitrate | `true`, `false` | Compares total media bitrate in kbps (`gt`, `lt`). |
| `check_path_regex` | Check Path / Filename Regex | `match`, `other` | Evaluates a Rust regex against relative path or filename. |
| `compare_output_duration` | Compare Output Duration | `short`, `pass`, `long`, `unknown` | Compares the working duration to the original. The inclusive range defaults to 95–105% (`minDurationPct`, `maxDurationPct`). Missing or zero durations take `unknown`. Earlier output checks still apply. |
| `compare_output_size` | Compare New vs Original Size | `pass`, `fail` | Enforces `minSizePct`–`maxSizePct` of original size (guards against bloated or truncated encodes). |
| `check_quality_metric` | Check Quality Metric | `pass`, `fail` | Evaluates `vmaf_neg`, `ssimulacra2`, `ssim`, or `cambi` (`mean`, `p5`, `min`, `p95`, `max`) against a threshold. |

### Composable FFmpeg Pipeline
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `ffmpeg_begin` | FFmpeg Command Begin | `out` | Resets & initializes an FFmpeg builder (`container`: `mkv`/`mp4`, `hwAccel`: `auto`/`nvenc`/`vaapi`/`qsv`/`amf`/`videotoolbox`/`cpu`). |
| `ffmpeg_video` | FFmpeg Set Video | `out` | Sets video codec (`hevc`, `av1`, `h264`, `copy`), quality (CRF/CQ), preset, and optional `maxHeight` downscale. |
| `ffmpeg_audio` | FFmpeg Set Audio | `out` | Sets global audio mode (`copy`, `aac_stereo`, `aac_51`, `opus`). |
| `ffmpeg_subtitles` | FFmpeg Set Subtitles | `out` | Quick toggle to keep or strip all subtitle streams. |
| `ffmpeg_audio_tracks` | FFmpeg Filter / Reorder Audio | `out` | Track-level language/commentary/AD/codec filtering, reordering, default flag, and Stereo/5.1 compat synthesis. |
| `ffmpeg_subtitle_tracks` | FFmpeg Filter / Clean Subtitles | `out` | Track-level language/bitmap/SDH/commentary filtering, forced preservation, default normalization, and text conversion. |
| `ffmpeg_metadata` | FFmpeg Clean Metadata / Titles | `out` | Strips noisy container/stream titles, metadata, or chapters, and optionally normalizes audio titles. |
| `ffmpeg_hdr_options` | FFmpeg HDR, Color & Deinterlace | `out` | Preserves HDR10/HLG color tags & 10-bit output, strips Dolby Vision RPU on HEVC copy (`filter_units=remove_types=62\|63`, with Profile 5 safety guard), tone-maps HDR→SDR (`zscale` + `tonemap`), auto/force deinterlaces (`bwdif`/`yadif`), and sets encoder-safe `-tune`. |
| `ffmpeg_loudnorm` | FFmpeg Audio Loudness Normalization | `out` | EBU R128 loudness normalization (`targetI`, `targetTp`, `targetLra`) with true two-pass linear measurement (automatic single-pass fallback) and automatic audio codec selection (`aac_51`/`aac_stereo`/`opus`) when audio mode is `copy`. |
| `ffmpeg_auto_crop` | FFmpeg Auto Black-Bar Crop | `out` | Samples multiple timestamps with `cropdetect` to compute a conservative even-aligned union crop rectangle (`crop=W:H:X:Y`) removing letterbox/pillarbox black bars above `minCropPx`. |
| `ffmpeg_live_size_guard` | FFmpeg Live Output Size Guard | `out` | Monitors growing output file size during FFmpeg encoding and aborts early (cleaning up partial cache files and routing to `error`) if actual or projected size exceeds `maxRatioPct` of source size. |
| `ffmpeg_custom_args` | FFmpeg Extra Output Args | `out` | Appends raw whitespace-split output args (no shell expansion). |
| `ffmpeg_execute` | FFmpeg Execute | `success`, `error` | Executes the built FFmpeg command into cache and verifies output with `ffprobe` + duration tolerance. |
| `ffmpeg_quality_stepdown` | FFmpeg Adaptive Quality Step-Down | `pass`, `exhausted`, `error` | Runs the active FFmpeg builder in a bounded encode → verify → measure-quality → step-CRF loop (always from the pre-loop input, zero generational loss) until the perceptual metric and optional `maxSizePct` pass. |

### Other Media Runners, Quality & Health
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `handbrake_encode` | HandBrakeCLI Encode | `success`, `error` | Transcodes via `HandBrakeCLI` with preset, codec, HW accel, RF quality, audio, and subtitle options. |
| `mkvtoolnix_remux` | MKVToolNix Remux / Filter | `success`, `error` | Lossless Matroska remux via `mkvmerge` with optional language filter and subtitle strip. |
| `mkvpropedit_edit` | MKVPropEdit Header & Tags | `success`, `skipped`, `error` | Instant zero-remux Matroska (`.mkv`) header, segment/track title, default audio/subtitle flag, XML tag, and track statistics updates via `mkvpropedit` (`working_copy` safe for Staging/Remote, or `in_place_source` for embedded non-staged zero-copy edits). |
| `health_check` | Health Check | `healthy`, `corrupted` | Runs `quick` (`ffprobe`) or `thorough` (full FFmpeg decode) validation on the working file. |
| `measure_quality` | Measure Video Quality | `done`, `error` | Computes VMAF NEG, CAMBI, SSIM, and pure-Rust SSIMULACRA2 comparing the working file against the original source. |

### Outputs, Notifications & Plugins
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `replace_original` | Replace Original / Commit Output | `done` | Marks the verified working file for atomic replacement (or `output_dir` commit). |
| `extract_subtitles` | Extract Subtitles to Sidecar SRT | `extracted`, `none`, `error` | Prepares matching text tracks as SRTs for publication beside the source. |
| `stage_for_approval` | Hold in Staging Queue | `done` | Holds the verified working file in the Staging Queue for manual Approve/Reject. |
| `http_webhook` | HTTP Webhook Notify | `out` | Queues a JSON POST webhook fired after terminal commit/stage/skip. |
| `notify_integration` | Notify Integration | `out` | Triggers a configured Integration (Sonarr, Radarr, Plex, Jellyfin, Discord, Slack, signed Webhook). |
| `external_plugin` | Run External Plugin | `pass`, `alt`, `fail` | Runs an installed external plugin via JSON stdin/stdout with timeout & cache isolation. |

---

## Reviewing extracted subtitles

Connect **Extract Subtitles** to **Hold in Staging** to review the SRTs and video together. The embedded worker stores pending subtitle text in the database (up to 16 MiB total per file). A subtitle-only review uses a full preview copy in cache. Approval leaves the source video unchanged in that case. Put worker handoffs before extraction.

Until approval, the source folder stays untouched. Rejection, failure and requeue discard pending subtitles. Automatic expiry follows the configured verdict. With overwrite off, an existing SRT and its embedded track are kept. With overwrite on, approval checks the original SRT contents again. If another program created or changed an SRT, review the conflict and requeue.

If a crash interrupts an approved write, check for hidden `.helm-sub-backup-*` directories beside the video. Preserve their contents and compare them with the published files before retrying. The filesystem cannot commit a video and several subtitles in one rename.

## Built-in Starter Templates & Recovery

Fresh Helm installations seed 9 starter templates with stable identifiers (`templateKey`):
1. **HEVC GPU / Auto Transcode (Staged)** (`hevc-gpu-auto-staged`)
2. **AV1 High-Efficiency Pipeline (Auto Replace)** (`av1-high-efficiency-replace`)
3. **MKV Remux & Cleanup (MKVToolNix)** (`mkv-remux-cleanup`)
4. **Thorough Health Check** (`thorough-health-check`)
5. **HEVC Quality-Gated (VMAF NEG + SSIMULACRA2)** (`hevc-quality-gated-vmaf`)
6. **Plex / Jellyfin Track Cleanup & Stereo Compat (Lossless Remux)** (`plex-jellyfin-track-cleanup`)
7. **Adaptive HEVC Quality Step-Down (VMAF NEG >= 93)** (`adaptive-hevc-quality-stepdown`)
8. **Dolby Vision / HDR10+ Safe 10-Bit Pipeline** (`dolby-vision-hdr10-safe-10bit`)
9. **Zero-Remux MKV Header & Stats Cleanup (MKVPropEdit)** (`zero-remux-mkv-header-cleanup`)

Upgraded installations keep existing flows and intentional deletions untouched on startup. Open **Flows → Starter Templates** (or call `GET /api/v1/flows/templates` and `POST /api/v1/flows/templates/install`) to inspect which starter templates are installed, edited, or missing, and install missing ones individually or in one click without overwriting existing flows.

## Flow Revision History & Selective Rollback

Every edit to a Flow is saved as a monotonic revision (`Rev #1`, `Rev #2`, … up to 50 revisions per Flow). Click **History** on any Flow card or inside the Flow Studio toolbar to review timestamps, block/edge counts, and change summaries, and restore an earlier revision of that single Flow without reverting unrelated Flows or Libraries.

---

## Multi-Stage Sub-Flows & Bounded Retry Loops

### Reusable Sub-Flows (`sub_flow`)
- Compose multi-stage pipelines (e.g. Stage 1 Video Encode → Stage 2 Track Cleanup & Stereo Compat) or route 4K HDR vs 1080p SDR files to dedicated reusable sub-flows.
- **`inputSource`:** `working` chains the current working file across stages; `original` restarts cleanly from the library source file.
- **`propagateCommit`:** Off by default so a sub-flow's `replace_original` / `stage_for_approval` returns to the parent (`done`) for further chaining; turn on to delegate the terminal commit decision to the sub-flow.
- **Distributed Workers:** Helm automatically snapshots all transitively referenced sub-flows into `RemoteJobAssignment.subFlows` and analyzes GPU, required binaries (`ffmpeg`, `vmaf`, etc.), embedded-node requirements (`external_plugin` / `notify_integration`), and output verification specs across the full sub-flow tree.

### Bounded Quality Step-Down (`ffmpeg_quality_stepdown` & `retry_sub_flow`)
- **Zero Generational Loss:** Every retry/step-down iteration always re-encodes from the **pre-loop input snapshot** (never re-encoding a previous failed attempt's lossy output).
- **Immediate Cache Hygiene:** Discarded attempt files are deleted immediately between attempts so cache disk usage stays bounded.
- **Single-Flow Mode (`ffmpeg_quality_stepdown`):** Drops right into any composable FFmpeg chain (`ffmpeg_begin → ffmpeg_video → ... → ffmpeg_quality_stepdown`), stepping CRF/CQ by `qualityStep` within `[minQuality, maxQuality]` up to `maxAttempts` until the target perceptual metric (`vmaf_neg`, `ssimulacra2`, `ssim`, or `cambi`) and optional `maxSizePct` pass. Set `keepBestOnExhaust` to retain the highest-scoring attempt on the `exhausted` branch for manual staging review.
- **Multi-Block Loop Mode (`retry_sub_flow`):** Wraps any arbitrary Sub-Flow (multi-metric gates, size checks, track cleanup, external plugins) in a bounded 1–10 attempt retry loop that shifts `ffmpeg_video` and `handbrake_encode` quality by `(attempt - 1) * qualityStep` on every retry and exposes `retryAttempt`, `retryMaxAttempts`, and `retryQualityOffset` in `flow_variables`.

---

## Portable Flow Bundles & Quick Profile Import / Export

- **Flow Bundles (`.helm-flow.json`):** Export any Flow from **Flows** or the **Flow Studio** toolbar via `GET /api/v1/flows/{id}/export` (download or 1-click Copy JSON). Helm packages `primaryFlow` together with all transitively referenced `sub_flow` / `retry_sub_flow` dependencies using `schemaVersion: 1`, `kind: "helm.flow_bundle"`.
- **Atomic Import & Remapping:** Import a `.helm-flow.json` bundle (or legacy bare flow JSON) by uploading a file or pasting JSON (`POST /api/v1/flows/import`). Helm validates every graph, checks cycle freedom and nesting depth, remaps bundled `exportKey` references to fresh UUIDs, deduplicates names automatically, surfaces warnings if any `external_plugin` slug is not yet installed, and persists the full bundle inside a single SQLite transaction.
- **Quick Transcode Profiles (`.helm-profile.json`):** In **Libraries → Quick Transcode Profile**, apply curated presets (`GET /api/v1/profiles/presets`), export the current profile as `helm.profile` v1 JSON (download or Copy JSON), or import & server-validate (`POST /api/v1/profiles/validate`) a shared profile directly into your library draft.

---

## Automations

Under **Automations**, create automated rules triggered by:
- **Cron Schedule** (5-field local-time cron expressions like `0 2 * * *`, `*/30 * * * *`, or macros `@hourly`, `@daily`, `@weekly`, `@monthly`)
- **Interval** (every N minutes)
- **Server Startup** (`startup`, fires once shortly after Helm starts)
- **Events:** `on_job_completed`, `on_job_failed`, `on_scan_added`
- **Manual / API** (on-demand **Run Now** or `POST /api/v1/automations/{id}/run`)

Supported actions:
- **Run Selected Flow** (`run_flow`) across one or more chosen libraries and optional target worker nodes, with configurable file scope (`queued`, `unprocessed`, `errors`, or `all`)
- Scan one or more libraries
- Requeue errored files
- Queue unscanned files for health check
- Send an HTTP webhook
- Trigger a configured Integration

Every execution creates an individual **Automation Run** record (`automation_runs`) tracking trigger source, status (`running`, `ok`, `error`, `skipped_overlap`), per-file progress, and summary message. Overlap prevention is enabled by default (`allowOverlap: false`) so a new trigger is safely skipped while a prior run is still active.

## Reusable Global & Library Variables

Define global variables in **Settings → Global Flow Variables** (`PUT /api/v1/system/variables`, admin-only) and per-library overrides in **Libraries → Edit Library → Library Flow Variables**. Inside Flow blocks (webhooks, integrations, custom FFmpeg arguments, skip/fail reasons, `set_variable`, `check_variable`), reference templates such as `{{var.key}}` (flow → library → global precedence), `{{lib.key}}`, `{{global.key}}`, `{{file.stem}}`, `{{file.codec}}`, `{{library.name}}`, and `{{error.message}}`.

## Working with stream rules

Use **Check Streams Count**, **Check Media Property**, **Check Media Type** and **Check File Age** to branch before building a command. Use **Reset Working File** to discard the current working copy. A repeated child Flow can recheck compliance after each pass, up to the configured cycle limit.

Use the FFmpeg builder to ensure an audio track exists, remove streams by property or reorder the retained streams. Check the simulated command and run a sample before applying a rule across a library. An audio-only target discards video. Force Conform can discard incompatible streams and attachments. Leave it disabled when preservation is required.

**Extract Subtitles** exports text tracks beside the source as SRT files. Existing files are kept by default, along with the corresponding embedded tracks. Only successful, nonempty exports qualify for embedded removal. Sidecars are published during this step and remain on disk even if a later step fails or a staged video is rejected. **Import Subtitles** reads matching sidecars beside the original source.

Sidecar operations, metadata lookup and dynamic stream changes that require the exact local selection run on the embedded worker. For a metadata lookup, use a fixed HTTP or HTTPS host, put variables in the path or query, and reference a stored variable for the API key. Redirects are disabled.

## Editing shortcuts

Drag a block from the palette to place it at the pointer, or click to insert it. Shift-drag selects multiple blocks. Double-click a block to inspect its settings and output connections. **Duplicate block** copies the selected block and its settings without copying its connections. The input and global error handler are unique.

Use Ctrl or Command with S to save, Z to undo and Shift Z to redo. Text fields retain their own undo behavior while focused. Undo history holds up to 80 recent edits for the open Flow. Switching Flows or reloading clears that history. Saved revisions remain available in History.

**Lock canvas** keeps the current Flow open for inspection and prevents graph edits. The browser remembers the lock for each Flow and the snap-to-grid setting across Flows. Search starter templates by name. The import preview identifies unavailable block types in the main graph and bundled child Flows.

### Saving a shared Flow

The editor includes the saved record’s `updatedAt` value as `expectedUpdatedAt` when saving. The API returns HTTP 409 if another edit has landed, including a rename or description change. Your draft stays on the canvas. Choose **Duplicate draft** to keep it as a separate Flow, or **Reload** to discard it and open the latest saved revision.
### Inspecting and isolating working files

- **Calculate File Hash** reads the original or current working file in chunks and stores a lowercase SHA-256 or SHA-512 digest in a Flow variable. A subsequent Check Variable can compare it with an expected digest.
- **Check Media Type** routes video, audio and other inputs separately. Attached cover art does not turn an audio file into a video.
- **Check Working File Change** compares paths, byte sizes or either. A workspace copy changes the path even if its size is identical. The filename regex block can also target the working file.
- **Check Companion File** looks beside the original for its exact stem plus a suffix. For example, for `Episode.mkv`, use `.en.srt` or `.720p.mkv`. An optional height requires a matching video probe. This block runs on the embedded node.
- **Copy to Workspace** creates a private working copy. **Return to Original** selects the original and can clear intermediate files owned by this invocation. These blocks cannot follow direct in-place edits. To send a compliant input to a separate destination, connect Copy to Workspace to Commit Output in a library with an output directory.

Simulation does not read file contents or inspect sibling files. Digest comparisons are provisional and the companion check takes the missing branch. Test these branches with a disposable input before using them in production.
