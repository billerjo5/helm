# Flow Studio & Automations

Helm includes a native visual **DAG Flow Studio** (powered by React Flow) with **31 built-in blocks**, strict graph validation, starter templates, and a **Dry-Run Flow Simulator**.

## Flows Overview & Editor

Opening **Flows** lands on the **Flows Overview** grid, where each Flow displays:
- Custom Flow vs Starter Template badge
- Highlight tags (`FFmpeg`, `HandBrake`, `MKVToolNix`, `Quality Metrics`, `Track Cleanup`, `Health Check`, `Plugin`, `Staging`, `Replace`, `Notify`)
- Node & edge counts and which Libraries currently use the Flow
- Quick actions: **Open in Studio**, **Clone**, **Delete**

Inside **Flow Studio**, drag blocks from the left palette, connect output ports to inputs, edit node settings in the right inspector, and save or test with the **Simulator**.

## Graph Validation Rules

Every Flow is validated before saving and before execution (`validate_flow_graph` in `crates/helm-flow/src/catalog.rs`):
- Exactly one `input_file` entry node.
- Strictly acyclic DAG (cycles and self-loops are rejected).
- Every output port may have at most one outgoing edge.
- Block-specific parameters are strictly validated (regex syntax, `http(s)://` webhook URLs, plugin slugs & JSON configs, finite numeric thresholds, valid metric/operator/stat/track enum options).

---

## Dry-Run Flow Simulator

Click **Simulate** in Flow Studio and pick any scanned file from any library. Helm walks the DAG in memory using the file's stored `ffprobe` metadata — **without spawning external binaries, touching disk, or sending webhooks** — and reports:
- Step-by-step branch path taken
- Exact generated `ffmpeg` / `HandBrakeCLI` / `mkvmerge` command previews
- Predicted GPU usage
- Final terminal outcome (`replace`, `stage`, `skip`, `fail`, or `no_terminal_action`)
- Explicit warnings whenever a downstream check depends on real post-encode probing (e.g. post-encode file size, bitrate, quality score, or post-plugin state).

---

## Complete Built-in Block Reference (31 Blocks)

### Entry & Control
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `input_file` | Input File | `out` | Flow entry point receiving the queued file and `ffprobe` metadata. |
| `stop_skip` | Stop / Skip File | *(none)* | Cleanly ends the flow without replacing the file (marks `skipped`). |
| `fail_flow` | Fail Flow | *(none)* | Aborts the flow with a custom error message (preserves measured quality metrics on the job report). |
| `comment` | Comment / Passthrough | `out` | Adds inline documentation and passes execution straight through. |

### Conditions
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `check_video_codec` | Check Video Codec | `match`, `other` | Matches normalized video codec list (`hevc`/`h265`, `h264`/`avc`, `av1`, etc.). |
| `check_resolution` | Check Resolution | `true`, `false` | Compares video height (`gte`, `gt`, `lte`, `lt`) against pixels (e.g. `2160`, `1080`). |
| `check_hdr` | Check HDR / Bit Depth | `true`, `false` | Branches on `any_hdr`, `dolby_vision`, `hdr10`, `10bit_plus`, or `sdr`. |
| `check_container` | Check Container | `match`, `other` | Matches file extension/container list (`mkv`, `mp4`, `mov`, etc.). |
| `check_audio_codec` | Check Audio Codec | `match`, `other` | Branches if any audio stream matches a codec list (`dts`/`dca`, `truehd`, `aac`, etc.). |
| `check_audio_tracks` | Check Audio Tracks | `match`, `other` | Inspects missing stereo/5.1 compat track, max channels, commentary/AD, unwanted languages, or track count. |
| `check_subtitle_codec` | Check Subtitle Tracks | `match`, `other` | Inspects bitmap/image subs (PGS/VobSub/DVB), SDH, commentary, unwanted languages, codec match, or any subs. |
| `check_file_size` | Check File Size | `true`, `false` | Compares working file size in MB (`gt`, `lt`). |
| `check_bitrate` | Check Bitrate | `true`, `false` | Compares total media bitrate in kbps (`gt`, `lt`). |
| `check_path_regex` | Check Path / Filename Regex | `match`, `other` | Evaluates a Rust regex against relative path or filename. |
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
| `ffmpeg_custom_args` | FFmpeg Extra Output Args | `out` | Appends raw whitespace-split output args (no shell expansion). |
| `ffmpeg_execute` | FFmpeg Execute | `success`, `error` | Executes the built FFmpeg command into cache and verifies output with `ffprobe` + duration tolerance. |

### Other Media Runners, Quality & Health
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `handbrake_encode` | HandBrakeCLI Encode | `success`, `error` | Transcodes via `HandBrakeCLI` with preset, codec, HW accel, RF quality, audio, and subtitle options. |
| `mkvtoolnix_remux` | MKVToolNix Remux / Filter | `success`, `error` | Lossless Matroska remux via `mkvmerge` with optional language filter and subtitle strip. |
| `health_check` | Health Check | `healthy`, `corrupted` | Runs `quick` (`ffprobe`) or `thorough` (full FFmpeg decode) validation on the working file. |
| `measure_quality` | Measure Video Quality | `done`, `error` | Computes VMAF NEG, CAMBI, SSIM, and pure-Rust SSIMULACRA2 comparing the working file against the original source. |

### Outputs, Notifications & Plugins
| Block Type | Name | Ports | Purpose |
|---|---|---|---|
| `replace_original` | Replace Original / Commit Output | `done` | Marks the verified working file for atomic replacement (or `output_dir` commit). |
| `stage_for_approval` | Hold in Staging Queue | `done` | Holds the verified working file in the Staging Queue for manual Approve/Reject. |
| `http_webhook` | HTTP Webhook Notify | `out` | Queues a JSON POST webhook fired after terminal commit/stage/skip. |
| `notify_integration` | Notify Integration | `out` | Triggers a configured Integration (Sonarr, Radarr, Plex, Jellyfin, Discord, Slack, signed Webhook). |
| `external_plugin` | Run External Plugin | `pass`, `alt`, `fail` | Runs an installed external plugin via JSON stdin/stdout with timeout & cache isolation. |

---

## Built-in Starter Templates

Fresh Helm installations seed 6 starter templates:
1. **HEVC GPU / Auto Transcode (Staged)**
2. **AV1 High-Efficiency Pipeline (Auto Replace)**
3. **MKV Remux & Cleanup (MKVToolNix)**
4. **Thorough Health Check**
5. **HEVC Quality-Gated (VMAF NEG + SSIMULACRA2)**
6. **Plex / Jellyfin Track Cleanup & Stereo Compat (Lossless Remux)**

---

## Automations

Under **Automations**, create automated rules triggered by:
- **Interval** (every N minutes)
- **Events:** `on_job_completed`, `on_job_failed`, `on_scan_added`
- **Manual** (on-demand **Run Now**)

Supported actions:
- Scan all libraries or a specific library
- Requeue errored files
- Queue unscanned files for health check
- Send an HTTP webhook
- Trigger a configured Integration
