# Perceptual Video Quality Metrics

Helm natively measures perceptual video quality comparing any transcoded working file against the original source file, and lets Flows branch automatically on measured scores.

## Supported Metrics

| Metric | Engine | Scale | Direction | Typical Transparent Target |
|---|---|---|---|---|
| **VMAF NEG** | Standalone `vmaf` CLI (`vmaf_v0.6.1neg` / `vmaf_4k_v0.6.1neg`) | `0 – 100` | Higher is better | `>= 93` (mean), `>= 88` (p5) |
| **SSIMULACRA2** | Built-in **pure Rust** (`ssimulacra2` + `y4m`, XYB color space) | `0 – 100` | Higher is better | `>= 75` (mean), `>= 65` (p5) |
| **CAMBI** | Standalone `vmaf` CLI (`--feature cambi`) | `0 – 24` | **Lower is better** | `<= 5` (mean), `<= 8` (p95) |
| **SSIM** | `vmaf` CLI (`float_ssim`) with automatic FFmpeg `ssim` fallback | `0 – 1` | Higher is better | `>= 0.98` (mean) |

Each measured metric records full distribution statistics:
- `mean`, `min`, `p5` (5th percentile), `p95` (95th percentile), `max`, and `frames`.

---

## Binary Requirements & Scheduling

- **SSIMULACRA2** and **SSIM** require **no extra binaries** beyond `ffmpeg`/`ffprobe`.
- **VMAF NEG** and **CAMBI** use the standalone `vmaf` CLI binary (`resolve_vmaf_binary()` checks `$VMAF_BIN`, `$PATH`, `~/.local/bin/vmaf`, `/usr/local/bin/vmaf`, and `/usr/bin/vmaf`, skipping non-executable files and reading version strings from both `stdout` and `stderr`).
- When a Flow's reachable `measure_quality` or `ffmpeg_quality_stepdown` node (including inside referenced Sub-Flows) enables VMAF NEG or CAMBI, the cluster scheduler automatically restricts dispatch to worker nodes reporting `vmafVersion` in their capabilities.

---

## Accuracy, Alignment & Disk Safety

Helm's quality engine (`crates/helm-media/src/quality.rs`) enforces strict measurement accuracy:
- **Non-Attached Stream Selection:** Probes both reference and distorted files and maps the exact non-attached video stream index (`-map 0:<idx>`) so embedded cover art (`attached_pic=1`) is never scored.
- **Shared Timestamp Grid & Exact Frame Counts:** Applies `fps=fps=<ref_rate>` before subsampling/scaling and verifies `ref_frames == dist_frames` on every extracted window (and paired EOF in SSIMULACRA2, `eof_action=endall` in FFmpeg SSIM, and scored frame counts in `vmaf`). Truncated or misaligned outputs fail explicitly instead of silently scoring a matching prefix.
- **Per-Stream Color Metadata:** Reads explicit `color_primaries`, `color_space`, `color_transfer`, and `color_range` from **both** streams (supporting 8-bit `yuv420p` and 10-bit `yuv420p10le`, SDR BT.709/ST170M, and HDR PQ/HLG BT.2020) and passes separate `YuvConfig`s to SSIMULACRA2 so transfer/range regressions are accurately penalized.
- **Bounded Scratch Disk Footprint:** Scratch Y4M files live inside the library's `cache_dir` (never `/tmp`), are chunked into bounded `<= 10s` windows across `Full`, `Segments`, and `Subsample` modes, and are deleted immediately after each window is scored.
- **Immediate Cancellation:** Cancelling a running job kills active `ffmpeg`/`vmaf` subprocesses and aborts the Rust SSIMULACRA2 loop between frames.

---

## Sampling Modes (`measure_quality`)

| Mode | How It Works | Best For |
|---|---|---|
| **`segments`** *(default)* | Scores `sampleSegments` (1–20, default 5) evenly spaced clips of `segmentSecs` (1–60s, default 5s) across 10%–90% of duration. Long segments and short-video shortcuts automatically split into bounded `<= 10s` chunks. | Fast, accurate library-wide gating (seconds per file). |
| **`subsample`** | Trims source timeline in bounded chunks (`-t` before `-i`) and scores every `subsampleN`-th frame across the whole video with zero window overlap. | Uniform coverage across the full runtime. |
| **`full`** | Evaluates 100% of frames in bounded 10-second chunks. | Exhaustive archival verification. |

- **`ssimulacra2Stride`:** Within `segments` or `full` windows, scores every `K`-th frame with SSIMULACRA2 (default `5`; set `1` for every frame).
- **`vmafModel`:** `auto` selects `vmaf_4k_v0.6.1neg` when reference height `>= 2160` and `vmaf_v0.6.1neg` otherwise.

---

## Quality Gating in Flows (`check_quality_metric`)

Connect `measure_quality` → `check_quality_metric`:
- **Metric:** `vmaf_neg`, `ssimulacra2`, `ssim`, or `cambi`
- **Statistic:** `mean`, `p5`, `min`, `p95`, or `max`
- **Operator:** `gte` (`>=`), `gt` (`>`), `lte` (`<=`), `lt` (`<`)
- **Threshold:** Finite numeric target (e.g., `93.0` for VMAF NEG, `75.0` for SSIMULACRA2, `5.0` for CAMBI with `lte`).

### Adaptive Quality Step-Down (`ffmpeg_quality_stepdown` & `retry_sub_flow`)
- Use **`ffmpeg_quality_stepdown`** directly in an FFmpeg pipeline to automatically step CRF/CQ across up to 10 bounded attempts (e.g. `CQ 26 → 24 → 22 → 20`) until your target metric (`vmaf_neg`, `ssimulacra2`, `ssim`, or `cambi`) and optional `maxSizePct` pass — always re-encoding from the pre-loop input with zero generational loss and deleting failed attempts immediately.
- Use **`retry_sub_flow`** when you want a bounded retry/step-down loop across multiple quality gates (e.g. `VMAF NEG >= 93` **and** `CAMBI <= 5` **and** `size <= 90%`) inside a reusable Sub-Flow.

### Stale-Metric Protection
- Starting a new `measure_quality` node or modifying the working file via any subsequent encode/remux/plugin automatically clears both working-state metrics and `flow_variables["qualityMetrics"]`.
- External plugins can read `input.variables.qualityMetrics` but cannot overwrite that reserved key.
- Even when a Flow branches to **Fail Flow** or **Stop / Skip** after a failed quality gate, Helm still persists the measured scores onto the **Job Report** (across both embedded and remote workers) so you can see exactly why the encode was rejected.

---

## Viewing Results in the Web UI

- **Job Report Drawer:** Displays a **Perceptual Quality Metrics** card showing all enabled metrics (`mean`, `p5`/`min` or `p95`/`max`, frame count, sampling mode, VMAF model, and elapsed time).
- **Staging Queue (`Files → Staged`):** Displays compact color-coded `VMAF`, `SSIM2`, `CAMBI`, and `SSIM` badges on each staged row plus the full breakdown inside the File Inspector before you click **Approve & Replace**.
- **System Diagnostics:** Shows detected `VMAF CLI` version alongside built-in pure-Rust `SSIMULACRA2` support.

> **Note on Score Colors:** Badge and tile colors (green/amber/red) reflect general visual quality guidance (`VMAF ≥ 93`, `SSIM2 ≥ 75`, `CAMBI ≤ 5`, `SSIM ≥ 0.98`), not your custom flow gate thresholds.
