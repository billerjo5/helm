use std::fs::File;
use std::io::{BufRead, BufReader as StdBufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use helm_core::{QualityMetricStats, QualityMetricsSummary};
use ssimulacra2::{
    compute_frame_ssimulacra2, ColorPrimaries, Frame, MatrixCoefficients, Plane,
    TransferCharacteristic, Yuv, YuvConfig,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::probe::{probe_file, MediaProbeSummary};
use crate::runner::RunProgress;

const FULL_CHUNK_SECS: f64 = 10.0;
const SUBSAMPLE_CHUNK_SECS: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplingMode {
    Segments,
    Subsample,
    Full,
}

impl SamplingMode {
    pub fn from_str_strict(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().as_str() {
            "segments" => Ok(Self::Segments),
            "subsample" => Ok(Self::Subsample),
            "full" => Ok(Self::Full),
            other => Err(anyhow!(
                "Invalid samplingMode '{other}' (expected 'segments', 'subsample', or 'full')"
            )),
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        Self::from_str_strict(s).unwrap_or(Self::Segments)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Segments => "segments",
            Self::Subsample => "subsample",
            Self::Full => "full",
        }
    }
}

#[derive(Debug, Clone)]
pub struct QualityMeasureOptions {
    pub vmaf_neg: bool,
    pub cambi: bool,
    pub ssim: bool,
    pub ssimulacra2: bool,
    pub sampling_mode: SamplingMode,
    pub sample_segments: u32,
    pub segment_secs: f64,
    pub subsample_n: u32,
    pub ssimulacra2_stride: u32,
    pub vmaf_model: String,
    pub threads: usize,
    /// Optional root directory for bounded temporary Y4M/JSON scratch files (e.g. library cache dir).
    pub scratch_dir: Option<PathBuf>,
}

impl Default for QualityMeasureOptions {
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 8))
            .unwrap_or(4);
        Self {
            vmaf_neg: true,
            cambi: true,
            ssim: true,
            ssimulacra2: false,
            sampling_mode: SamplingMode::Segments,
            sample_segments: 5,
            segment_secs: 5.0,
            subsample_n: 10,
            ssimulacra2_stride: 5,
            vmaf_model: "auto".to_string(),
            threads,
            scratch_dir: None,
        }
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Locate the standalone `vmaf` binary, checking `$VMAF_BIN`, `$PATH`, and common user/system paths.
/// Necessary because systemd user services often omit `~/.local/bin` from `PATH`.
/// Skips non-executable candidates so a stray file earlier in PATH cannot shadow a valid binary.
pub fn resolve_vmaf_binary() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os("VMAF_BIN") {
        let p = PathBuf::from(env_bin);
        if is_executable_file(&p) {
            return Some(p);
        }
    }

    let bin_name = if cfg!(windows) { "vmaf.exe" } else { "vmaf" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(bin_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    let mut fallbacks: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        fallbacks.push(PathBuf::from(home).join(".local/bin").join(bin_name));
    }
    fallbacks.push(PathBuf::from("/usr/local/bin").join(bin_name));
    fallbacks.push(PathBuf::from("/usr/bin").join(bin_name));

    fallbacks.into_iter().find(|p| is_executable_file(p))
}

/// Compute mean, min, p5, p95, max, and frame count from per-frame metric values.
pub fn compute_stats(scores: &[f64]) -> Option<QualityMetricStats> {
    let mut vals: Vec<f64> = scores.iter().copied().filter(|v| v.is_finite()).collect();
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let n = vals.len();
    let sum: f64 = vals.iter().sum();
    let mean = sum / (n as f64);
    let min = vals[0];
    let max = vals[n - 1];
    let p5 = percentile_sorted(&vals, 0.05);
    let p95 = percentile_sorted(&vals, 0.95);
    Some(QualityMetricStats {
        mean,
        min,
        p5,
        p95,
        max,
        frames: n,
    })
}

fn percentile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = q.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - (lo as f64);
        sorted[lo] * (1.0 - frac) + sorted[hi] * frac
    }
}

fn select_vmaf_model(requested: &str, ref_height: i64) -> &'static str {
    match requested.trim().to_lowercase().as_str() {
        "4k" | "vmaf_4k_v0.6.1neg" => "vmaf_4k_v0.6.1neg",
        "1080p" | "hd" | "vmaf_v0.6.1neg" => "vmaf_v0.6.1neg",
        _ => {
            if ref_height >= 2160 {
                "vmaf_4k_v0.6.1neg"
            } else {
                "vmaf_v0.6.1neg"
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct VideoStreamMetadata {
    stream_index: Option<i64>,
    fps_ratio: Option<String>,
    fps_f64: Option<f64>,
    color_primaries: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_range: Option<String>,
}

fn extract_primary_video_metadata(probe: &MediaProbeSummary) -> VideoStreamMetadata {
    let mut meta = VideoStreamMetadata::default();
    let Some(streams) = probe.raw_json.get("streams").and_then(|v| v.as_array()) else {
        return meta;
    };

    for s in streams {
        if s.get("codec_type").and_then(|v| v.as_str()) != Some("video") {
            continue;
        }
        let attached = s
            .get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            == 1;
        if attached {
            continue;
        }

        meta.stream_index = s.get("index").and_then(|v| v.as_i64());

        for key in ["avg_frame_rate", "r_frame_rate"] {
            if let Some(rate) = s.get(key).and_then(|v| v.as_str()) {
                if let Some((num_s, den_s)) = rate.split_once('/') {
                    if let (Ok(n), Ok(d)) = (num_s.parse::<f64>(), den_s.parse::<f64>()) {
                        if d > 0.0 && n > 0.0 {
                            let fps = n / d;
                            if fps.is_finite() && (1.0..=240.0).contains(&fps) {
                                meta.fps_ratio = Some(format!("{}/{}", num_s.trim(), den_s.trim()));
                                meta.fps_f64 = Some(fps);
                                break;
                            }
                        }
                    }
                }
            }
        }

        let str_field = |k: &str| {
            s.get(k)
                .and_then(|v| v.as_str())
                .map(|x| x.trim().to_lowercase())
                .filter(|x| !x.is_empty() && x != "unknown" && x != "unspecified")
        };

        meta.color_primaries = str_field("color_primaries");
        meta.color_space = str_field("color_space");
        meta.color_transfer = str_field("color_transfer");
        meta.color_range = str_field("color_range");
        break;
    }

    meta
}

fn parse_color_primaries(tag: Option<&str>) -> Option<ColorPrimaries> {
    match tag? {
        "bt709" => Some(ColorPrimaries::BT709),
        "bt470m" => Some(ColorPrimaries::BT470M),
        "bt470bg" => Some(ColorPrimaries::BT470BG),
        "smpte170m" => Some(ColorPrimaries::ST170M),
        "smpte240m" => Some(ColorPrimaries::ST240M),
        "film" => Some(ColorPrimaries::Film),
        "bt2020" => Some(ColorPrimaries::BT2020),
        "smpte428" | "smpte428_1" => Some(ColorPrimaries::ST428),
        "smpte431" => Some(ColorPrimaries::P3DCI),
        "smpte432" => Some(ColorPrimaries::P3Display),
        "jedec-p22" | "ebu3213" => Some(ColorPrimaries::Tech3213),
        _ => None,
    }
}

fn parse_matrix_coefficients(tag: Option<&str>) -> Option<MatrixCoefficients> {
    match tag? {
        "gbr" | "rgb" => Some(MatrixCoefficients::Identity),
        "bt709" => Some(MatrixCoefficients::BT709),
        "fcc" => Some(MatrixCoefficients::BT470M),
        "bt470bg" => Some(MatrixCoefficients::BT470BG),
        "smpte170m" => Some(MatrixCoefficients::ST170M),
        "smpte240m" => Some(MatrixCoefficients::ST240M),
        "ycgco" => Some(MatrixCoefficients::YCgCo),
        "bt2020nc" | "bt2020_ncl" => Some(MatrixCoefficients::BT2020NonConstantLuminance),
        "bt2020c" | "bt2020_cl" => Some(MatrixCoefficients::BT2020ConstantLuminance),
        "smpte2085" => Some(MatrixCoefficients::ST2085),
        "chroma-derived-nc" => Some(MatrixCoefficients::ChromaticityDerivedNonConstantLuminance),
        "chroma-derived-c" => Some(MatrixCoefficients::ChromaticityDerivedConstantLuminance),
        "ictcp" => Some(MatrixCoefficients::ICtCp),
        _ => None,
    }
}

fn parse_transfer_characteristic(tag: Option<&str>) -> Option<TransferCharacteristic> {
    match tag? {
        "bt709" | "bt1886" => Some(TransferCharacteristic::BT1886),
        "gamma22" | "bt470m" => Some(TransferCharacteristic::BT470M),
        "gamma28" | "bt470bg" => Some(TransferCharacteristic::BT470BG),
        "smpte170m" => Some(TransferCharacteristic::ST170M),
        "smpte240m" => Some(TransferCharacteristic::ST240M),
        "linear" => Some(TransferCharacteristic::Linear),
        "log100" => Some(TransferCharacteristic::Logarithmic100),
        "log316" => Some(TransferCharacteristic::Logarithmic316),
        "iec61966-2-4" => Some(TransferCharacteristic::XVYCC),
        "bt1361e" => Some(TransferCharacteristic::BT1361E),
        "iec61966-2-1" | "srgb" => Some(TransferCharacteristic::SRGB),
        "bt2020-10" | "bt2020_10bit" => Some(TransferCharacteristic::BT2020Ten),
        "bt2020-12" | "bt2020_12bit" => Some(TransferCharacteristic::BT2020Twelve),
        "smpte2084" => Some(TransferCharacteristic::PerceptualQuantizer),
        "smpte428" | "smpte428_1" => Some(TransferCharacteristic::ST428),
        "arib-std-b67" => Some(TransferCharacteristic::HybridLogGamma),
        _ => None,
    }
}

fn build_yuv_config(
    probe: &MediaProbeSummary,
    meta: &VideoStreamMetadata,
    bit_depth: u8,
) -> YuvConfig {
    let hdr = probe.hdr_format.as_deref().unwrap_or("").to_lowercase();
    let height = probe.video_height.unwrap_or(1080);

    let (fallback_primaries, fallback_matrix, fallback_transfer) = if hdr.contains("hlg") {
        (
            ColorPrimaries::BT2020,
            MatrixCoefficients::BT2020NonConstantLuminance,
            TransferCharacteristic::HybridLogGamma,
        )
    } else if hdr.contains("hdr")
        || hdr.contains("pq")
        || hdr.contains("dolby")
        || hdr.contains("2084")
    {
        (
            ColorPrimaries::BT2020,
            MatrixCoefficients::BT2020NonConstantLuminance,
            TransferCharacteristic::PerceptualQuantizer,
        )
    } else if height < 720 {
        (
            ColorPrimaries::ST170M,
            MatrixCoefficients::ST170M,
            TransferCharacteristic::BT1886,
        )
    } else {
        (
            ColorPrimaries::BT709,
            MatrixCoefficients::BT709,
            TransferCharacteristic::BT1886,
        )
    };

    let full_range = matches!(meta.color_range.as_deref(), Some("pc" | "jpeg" | "full"));

    YuvConfig {
        bit_depth,
        subsampling_x: 1,
        subsampling_y: 1,
        full_range,
        matrix_coefficients: parse_matrix_coefficients(meta.color_space.as_deref())
            .unwrap_or(fallback_matrix),
        transfer_characteristics: parse_transfer_characteristic(meta.color_transfer.as_deref())
            .unwrap_or(fallback_transfer),
        color_primaries: parse_color_primaries(meta.color_primaries.as_deref())
            .unwrap_or(fallback_primaries),
    }
}

#[derive(Debug, Clone)]
struct SampleWindow {
    start_secs: Option<f64>,
    duration_secs: Option<f64>,
    frame_limit: Option<u32>,
    subsample_n: Option<u32>,
}

fn push_bounded_range(
    windows: &mut Vec<SampleWindow>,
    range_start: f64,
    range_dur: f64,
    fps: Option<f64>,
    open_ended_tail: bool,
) {
    let mut offset = 0.0;
    while offset < range_dur - 0.05 {
        let remaining = range_dur - offset;
        let is_last = remaining <= FULL_CHUNK_SECS * 1.25;
        let chunk_dur = if is_last { remaining } else { FULL_CHUNK_SECS };
        let start = range_start + offset;
        let use_open_tail = is_last && open_ended_tail;
        windows.push(SampleWindow {
            start_secs: if start <= 0.0 { None } else { Some(start) },
            duration_secs: if use_open_tail { None } else { Some(chunk_dur) },
            frame_limit: if use_open_tail {
                None
            } else {
                fps.map(|f| (f * chunk_dur).round().max(1.0) as u32)
            },
            subsample_n: None,
        });
        if is_last {
            break;
        }
        offset += FULL_CHUNK_SECS;
    }
}

fn plan_full_chunks(duration_secs: Option<f64>, fps: Option<f64>) -> Vec<SampleWindow> {
    if let Some(total) = duration_secs.filter(|d| d.is_finite() && *d > FULL_CHUNK_SECS * 1.5) {
        let mut windows = Vec::new();
        push_bounded_range(&mut windows, 0.0, total, fps, true);
        windows
    } else {
        vec![SampleWindow {
            start_secs: None,
            duration_secs: None,
            frame_limit: None,
            subsample_n: None,
        }]
    }
}

fn plan_windows(
    opts: &QualityMeasureOptions,
    duration_secs: Option<f64>,
    fps: Option<f64>,
) -> Vec<SampleWindow> {
    match opts.sampling_mode {
        SamplingMode::Full => plan_full_chunks(duration_secs, fps),
        SamplingMode::Subsample => {
            let step = opts.subsample_n.max(1);
            // Scale source chunk duration by subsample step (capped at SUBSAMPLE_CHUNK_SECS) so
            // emitted uncompressed Y4M stays bounded to <= FULL_CHUNK_SECS of frames even at step=1.
            let chunk_secs = (FULL_CHUNK_SECS * (step as f64)).min(SUBSAMPLE_CHUNK_SECS);
            if let Some(total) =
                duration_secs.filter(|d| d.is_finite() && *d > chunk_secs * 1.5)
            {
                let mut windows = Vec::new();
                let mut start = 0.0;
                while start < total - 0.05 {
                    let remaining = total - start;
                    let is_last = remaining <= chunk_secs * 1.25;
                    windows.push(SampleWindow {
                        start_secs: if start == 0.0 { None } else { Some(start) },
                        duration_secs: if is_last { None } else { Some(chunk_secs) },
                        frame_limit: None,
                        subsample_n: Some(step),
                    });
                    if is_last {
                        break;
                    }
                    start += chunk_secs;
                }
                windows
            } else {
                vec![SampleWindow {
                    start_secs: None,
                    duration_secs: None,
                    frame_limit: None,
                    subsample_n: Some(step),
                }]
            }
        }
        SamplingMode::Segments => {
            let k = opts.sample_segments.clamp(1, 20);
            let seg_dur = opts.segment_secs.clamp(1.0, 60.0);
            let Some(total) = duration_secs.filter(|d| d.is_finite() && *d > 0.0) else {
                let mut windows = Vec::new();
                push_bounded_range(&mut windows, 0.0, seg_dur, fps, false);
                return windows;
            };

            // If segments would cover most of the video, score the full video via bounded chunks
            // so even large sampleSegments * segmentSecs never materialize an unbounded Y4M pair.
            if total <= seg_dur * (k as f64) * 1.25 || total <= seg_dur * 1.5 {
                return plan_full_chunks(Some(total), fps);
            }

            let usable_start = total * 0.10;
            let usable_end = (total * 0.90 - seg_dur).max(usable_start);

            let mut windows = Vec::new();
            for i in 0..k {
                let frac = if k == 1 {
                    0.5
                } else {
                    (i as f64) / ((k - 1) as f64)
                };
                let start = usable_start + frac * (usable_end - usable_start);
                push_bounded_range(&mut windows, start, seg_dur, fps, false);
            }
            windows
        }
    }
}

async fn run_cancellable_command(
    mut cmd: Command,
    label: &str,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(i32, String, String)> {
    if *cancel_rx.borrow() {
        return Err(anyhow!("Job cancelled by user"));
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {label}"))?;

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let stdout_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut out = String::new();
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
            if out.len() < 128 * 1024 {
                out.push_str(&line);
            }
            line.clear();
        }
        out
    });

    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut out = String::new();
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
            if out.len() < 128 * 1024 {
                out.push_str(&line);
            }
            line.clear();
        }
        out
    });

    let status = tokio::select! {
        res = child.wait() => res.with_context(|| format!("{label} wait failed"))?,
        _ = cancel_rx.changed() => {
            let _ = child.kill().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(anyhow!("Job cancelled by user"));
        }
    };

    let out_str = stdout_task.await.unwrap_or_default();
    let err_str = stderr_task.await.unwrap_or_default();
    Ok((status.code().unwrap_or(-1), out_str, err_str))
}

#[allow(clippy::too_many_arguments)]
async fn extract_y4m_clip(
    input: &Path,
    output: &Path,
    stream_index: Option<i64>,
    target_w: i64,
    target_h: i64,
    target_fps_ratio: Option<&str>,
    pix_fmt: &str,
    window: &SampleWindow,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<()> {
    let ffmpeg_bin = crate::tools::resolve_tool(crate::tools::ToolKind::Ffmpeg);
    let mut cmd = Command::new(&ffmpeg_bin);
    cmd.args(["-v", "error", "-nostdin", "-y"]);
    if let Some(ss) = window.start_secs {
        cmd.args(["-ss", &format!("{ss:.6}")]);
    }
    // Apply -t BEFORE -i so duration limits the source timeline BEFORE `select`/`setpts`
    // compress output timestamps in subsample mode (preventing overlapping chunk reads).
    if let Some(dur) = window.duration_secs {
        cmd.args(["-t", &format!("{dur:.6}")]);
    }
    cmd.arg("-i").arg(input);

    let map_spec = match stream_index {
        Some(idx) if idx >= 0 => format!("0:{idx}"),
        _ => "0:v:0".to_string(),
    };
    cmd.args(["-map", &map_spec, "-an", "-sn", "-dn"]);

    let mut vf_parts: Vec<String> = Vec::new();
    // Enforce a shared timestamp-based CFR sampling grid across both reference & distorted
    // before any frame subsampling or scaling so VFR/CFR differences cannot drift.
    if let Some(fps_ratio) = target_fps_ratio {
        vf_parts.push(format!("fps=fps={fps_ratio}"));
    }
    if let Some(n) = window.subsample_n.filter(|&n| n > 1) {
        vf_parts.push(format!("select='not(mod(n\\,{n}))',setpts=N/FRAME_RATE/TB"));
    }
    vf_parts.push(format!(
        "scale={target_w}:{target_h}:flags=bicubic,format={pix_fmt}"
    ));
    cmd.args(["-vf", &vf_parts.join(",")]);

    if let Some(frames) = window.frame_limit {
        cmd.args(["-frames:v", &frames.to_string()]);
    }
    cmd.args(["-fps_mode", "passthrough"]);
    cmd.args(["-strict", "-1", "-f", "yuv4mpegpipe"]).arg(output);

    let (code, _stdout, stderr) =
        run_cancellable_command(cmd, "ffmpeg y4m extract", cancel_rx).await?;
    if code != 0 {
        return Err(anyhow!(
            "ffmpeg Y4M extraction failed (exit {}): {}",
            code,
            stderr.trim()
        ));
    }
    Ok(())
}

/// Fast O(frames) Y4M frame counter that seeks past pixel payloads without copying frame buffers.
fn count_y4m_frames(path: &Path) -> Result<usize> {
    let f = File::open(path).with_context(|| format!("failed to open y4m {}", path.display()))?;
    let mut reader = StdBufReader::new(f);

    let mut header = String::new();
    let n = reader.read_line(&mut header)?;
    if n == 0 || !header.starts_with("YUV4MPEG2 ") {
        return Err(anyhow!("invalid Y4M header in {}", path.display()));
    }

    let mut width: Option<usize> = None;
    let mut height: Option<usize> = None;
    let mut bytes_per_sample: usize = 1;
    for tok in header.trim().split_whitespace().skip(1) {
        if let Some(w) = tok.strip_prefix('W') {
            width = w.parse::<usize>().ok();
        } else if let Some(h) = tok.strip_prefix('H') {
            height = h.parse::<usize>().ok();
        } else if let Some(c) = tok.strip_prefix('C') {
            if c.contains("p10") || c.contains("p12") || c.contains("p14") || c.contains("p16") {
                bytes_per_sample = 2;
            }
        }
    }
    let w = width.ok_or_else(|| anyhow!("missing Y4M width in {}", path.display()))?;
    let h = height.ok_or_else(|| anyhow!("missing Y4M height in {}", path.display()))?;
    // Both extracted clips are 4:2:0 (yuv420p or yuv420p10le).
    let frame_bytes = (w * h + 2 * (w / 2) * (h / 2)) * bytes_per_sample;

    let mut count = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if !line.starts_with("FRAME") {
            return Err(anyhow!(
                "corrupt Y4M frame marker '{}' in {}",
                line.trim(),
                path.display()
            ));
        }
        reader
            .seek_relative(frame_bytes as i64)
            .with_context(|| format!("truncated Y4M frame {count} in {}", path.display()))?;
        count += 1;
    }

    Ok(count)
}

#[derive(Default)]
struct VmafParsedScores {
    vmaf: Vec<f64>,
    cambi: Vec<f64>,
    ssim: Vec<f64>,
    frame_count: usize,
}

#[allow(clippy::too_many_arguments)]
async fn run_vmaf_on_y4m(
    vmaf_bin: &Path,
    ref_y4m: &Path,
    dist_y4m: &Path,
    out_json: &Path,
    run_vmaf_neg: bool,
    run_cambi: bool,
    run_ssim: bool,
    model_version: &str,
    threads: usize,
    expected_frames: usize,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<VmafParsedScores> {
    let mut cmd = Command::new(vmaf_bin);
    cmd.arg("--reference")
        .arg(ref_y4m)
        .arg("--distorted")
        .arg(dist_y4m)
        .arg("--json")
        .arg("--output")
        .arg(out_json)
        .arg("--threads")
        .arg(threads.max(1).to_string())
        .arg("--quiet");

    if run_vmaf_neg {
        cmd.arg("--model").arg(format!("version={model_version}"));
    } else {
        cmd.arg("--no_prediction");
    }
    if run_cambi {
        cmd.args(["--feature", "cambi"]);
    }
    if run_ssim {
        cmd.args(["--feature", "float_ssim"]);
    }

    let (code, _stdout, stderr) = run_cancellable_command(cmd, "vmaf", cancel_rx).await?;
    if code != 0 {
        return Err(anyhow!(
            "vmaf exited with code {}: {}",
            code,
            stderr.trim()
        ));
    }

    let raw = tokio::fs::read(out_json)
        .await
        .with_context(|| format!("failed to read vmaf json {}", out_json.display()))?;
    let json: serde_json::Value =
        serde_json::from_slice(&raw).context("failed to parse vmaf json output")?;

    let mut parsed = VmafParsedScores::default();
    if let Some(frames) = json.get("frames").and_then(|f| f.as_array()) {
        parsed.frame_count = frames.len();
        for frame in frames {
            let Some(metrics) = frame.get("metrics") else {
                continue;
            };
            if run_vmaf_neg {
                if let Some(v) = metrics.get("vmaf").and_then(|x| x.as_f64()) {
                    parsed.vmaf.push(v);
                }
            }
            if run_cambi {
                if let Some(v) = metrics.get("cambi").and_then(|x| x.as_f64()) {
                    parsed.cambi.push(v);
                }
            }
            if run_ssim {
                if let Some(v) = metrics.get("float_ssim").and_then(|x| x.as_f64()) {
                    parsed.ssim.push(v);
                }
            }
        }
    }

    if parsed.frame_count != expected_frames {
        return Err(anyhow!(
            "vmaf scored {} frames but extracted window had {} frames",
            parsed.frame_count,
            expected_frames
        ));
    }

    Ok(parsed)
}

async fn run_ffmpeg_ssim_on_y4m(
    work_dir: &Path,
    ref_name: &str,
    dist_name: &str,
    stats_name: &str,
    expected_frames: usize,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<f64>> {
    // Run inside work_dir with simple relative filenames so FFmpeg's filtergraph & filter-option
    // parsers never encounter special characters (colons, commas, brackets, quotes, backslashes).
    let ffmpeg_bin = crate::tools::resolve_tool(crate::tools::ToolKind::Ffmpeg);
    let mut cmd = Command::new(&ffmpeg_bin);
    cmd.current_dir(work_dir)
        .args(["-v", "error", "-nostdin"])
        .arg("-i")
        .arg(dist_name)
        .arg("-i")
        .arg(ref_name)
        .args([
            "-lavfi",
            &format!("[0:v][1:v]ssim=stats_file={stats_name}:eof_action=endall"),
            "-f",
            "null",
            "-",
        ]);

    let (code, _stdout, stderr) = run_cancellable_command(cmd, "ffmpeg ssim", cancel_rx).await?;
    if code != 0 {
        return Err(anyhow!(
            "ffmpeg ssim failed (exit {}): {}",
            code,
            stderr.trim()
        ));
    }

    let stats_path = work_dir.join(stats_name);
    let text = tokio::fs::read_to_string(&stats_path)
        .await
        .with_context(|| format!("failed to read ssim stats {}", stats_path.display()))?;
    let scores = parse_ffmpeg_ssim_stats(&text);
    if scores.len() != expected_frames {
        return Err(anyhow!(
            "ffmpeg ssim scored {} frames but extracted window had {} frames",
            scores.len(),
            expected_frames
        ));
    }
    Ok(scores)
}

fn parse_ffmpeg_ssim_stats(text: &str) -> Vec<f64> {
    let mut scores = Vec::new();
    for line in text.lines() {
        for token in line.split_whitespace() {
            if let Some(val_str) = token.strip_prefix("All:") {
                if let Ok(v) = val_str.parse::<f64>() {
                    if v.is_finite() {
                        scores.push(v);
                    }
                }
            }
        }
    }
    scores
}

fn score_y4m_pair_ssimulacra2(
    ref_y4m: &Path,
    dist_y4m: &Path,
    ref_cfg: YuvConfig,
    dist_cfg: YuvConfig,
    stride: usize,
    cancel_flag: &AtomicBool,
) -> Result<Vec<f64>> {
    let ref_file = File::open(ref_y4m)
        .with_context(|| format!("failed to open reference y4m {}", ref_y4m.display()))?;
    let dist_file = File::open(dist_y4m)
        .with_context(|| format!("failed to open distorted y4m {}", dist_y4m.display()))?;

    let mut ref_dec = y4m::Decoder::new(StdBufReader::new(ref_file))
        .map_err(|e| anyhow!("failed to parse reference y4m header: {e}"))?;
    let mut dist_dec = y4m::Decoder::new(StdBufReader::new(dist_file))
        .map_err(|e| anyhow!("failed to parse distorted y4m header: {e}"))?;

    let width = ref_dec.get_width();
    let height = ref_dec.get_height();
    if width != dist_dec.get_width() || height != dist_dec.get_height() {
        return Err(anyhow!(
            "Y4M dimensions mismatch ({}x{} vs {}x{})",
            width,
            height,
            dist_dec.get_width(),
            dist_dec.get_height()
        ));
    }
    if width < 8 || height < 8 || width % 2 != 0 || height % 2 != 0 {
        return Err(anyhow!(
            "Y4M dimensions {width}x{height} must be even and at least 8x8 for SSIMULACRA2"
        ));
    }

    let bytes_per_sample = ref_dec.get_bytes_per_sample();
    if bytes_per_sample != dist_dec.get_bytes_per_sample() {
        return Err(anyhow!(
            "Y4M bit depth mismatch between reference and distorted"
        ));
    }

    let chroma_w = width / 2;
    let chroma_h = height / 2;
    let step = stride.max(1);
    let mut scores = Vec::new();
    let mut frame_idx: usize = 0;

    loop {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(anyhow!("Job cancelled by user"));
        }

        let ref_next = ref_dec.read_frame();
        let dist_next = dist_dec.read_frame();
        let (ref_frame, dist_frame) = match (ref_next, dist_next) {
            (Ok(r), Ok(d)) => (r, d),
            (Err(y4m::Error::EOF), Err(y4m::Error::EOF)) => break,
            (Err(y4m::Error::EOF), Ok(_)) => {
                return Err(anyhow!(
                    "SSIMULACRA2 frame count mismatch: distorted has extra frames after reference ended at frame {frame_idx}"
                ));
            }
            (Ok(_), Err(y4m::Error::EOF)) => {
                return Err(anyhow!(
                    "SSIMULACRA2 frame count mismatch: reference has extra frames after distorted ended at frame {frame_idx}"
                ));
            }
            (Err(e), _) => return Err(anyhow!("reference y4m decode error: {e}")),
            (_, Err(e)) => return Err(anyhow!("distorted y4m decode error: {e}")),
        };

        let should_score = frame_idx % step == 0;
        frame_idx += 1;
        if !should_score {
            continue;
        }

        let score = if bytes_per_sample == 1 {
            let src = y4m_frame_to_yuv_u8(&ref_frame, width, height, chroma_w, chroma_h, ref_cfg)?;
            let dst =
                y4m_frame_to_yuv_u8(&dist_frame, width, height, chroma_w, chroma_h, dist_cfg)?;
            compute_frame_ssimulacra2(src, dst)
                .map_err(|e| anyhow!("ssimulacra2 failed on frame {frame_idx}: {e}"))?
        } else {
            let src =
                y4m_frame_to_yuv_u16(&ref_frame, width, height, chroma_w, chroma_h, ref_cfg)?;
            let dst =
                y4m_frame_to_yuv_u16(&dist_frame, width, height, chroma_w, chroma_h, dist_cfg)?;
            compute_frame_ssimulacra2(src, dst)
                .map_err(|e| anyhow!("ssimulacra2 (10-bit) failed on frame {frame_idx}: {e}"))?
        };

        if score.is_finite() {
            scores.push(score);
        }
    }

    Ok(scores)
}

fn y4m_frame_to_yuv_u8(
    frame: &y4m::Frame<'_>,
    w: usize,
    h: usize,
    cw: usize,
    ch: usize,
    cfg: YuvConfig,
) -> Result<Yuv<u8>> {
    let mut y = Plane::<u8>::new(w, h, 0, 0, 0, 0);
    let mut u = Plane::<u8>::new(cw, ch, 1, 1, 0, 0);
    let mut v = Plane::<u8>::new(cw, ch, 1, 1, 0, 0);
    y.copy_from_raw_u8(frame.get_y_plane(), w, 1);
    u.copy_from_raw_u8(frame.get_u_plane(), cw, 1);
    v.copy_from_raw_u8(frame.get_v_plane(), cw, 1);
    Yuv::new(Frame { planes: [y, u, v] }, cfg)
        .map_err(|e| anyhow!("Yuv<u8> construction failed: {e}"))
}

fn y4m_frame_to_yuv_u16(
    frame: &y4m::Frame<'_>,
    w: usize,
    h: usize,
    cw: usize,
    ch: usize,
    cfg: YuvConfig,
) -> Result<Yuv<u16>> {
    let mut y = Plane::<u16>::new(w, h, 0, 0, 0, 0);
    let mut u = Plane::<u16>::new(cw, ch, 1, 1, 0, 0);
    let mut v = Plane::<u16>::new(cw, ch, 1, 1, 0, 0);
    y.copy_from_raw_u8(frame.get_y_plane(), w * 2, 2);
    u.copy_from_raw_u8(frame.get_u_plane(), cw * 2, 2);
    v.copy_from_raw_u8(frame.get_v_plane(), cw * 2, 2);
    Yuv::new(Frame { planes: [y, u, v] }, cfg)
        .map_err(|e| anyhow!("Yuv<u16> construction failed: {e}"))
}

/// Measure perceptual video quality metrics (VMAF NEG, CAMBI, SSIM, and pure-Rust SSIMULACRA2)
/// comparing `distorted` against `reference`.
pub async fn measure_video_quality(
    reference: &Path,
    distorted: &Path,
    ref_probe: &MediaProbeSummary,
    opts: &QualityMeasureOptions,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<QualityMetricsSummary> {
    if !opts.vmaf_neg && !opts.cambi && !opts.ssim && !opts.ssimulacra2 {
        return Err(anyhow!(
            "At least one quality metric (VMAF NEG, CAMBI, SSIM, or SSIMULACRA2) must be enabled"
        ));
    }
    if !reference.exists() {
        return Err(anyhow!("Reference video not found: {}", reference.display()));
    }
    if !distorted.exists() {
        return Err(anyhow!("Distorted video not found: {}", distorted.display()));
    }

    let started = Instant::now();
    let vmaf_bin = resolve_vmaf_binary();
    if (opts.vmaf_neg || opts.cambi) && vmaf_bin.is_none() {
        return Err(anyhow!(
            "Standalone `vmaf` binary not found in PATH or ~/.local/bin (required for VMAF NEG / CAMBI)"
        ));
    }

    // Probe distorted video as well so we map its real non-attached video stream and exact color tags.
    let dist_probe = probe_file(distorted).await?;
    let ref_meta = extract_primary_video_metadata(ref_probe);
    let dist_meta = extract_primary_video_metadata(&dist_probe);

    let raw_w = ref_probe.video_width.unwrap_or(1920).max(16);
    let raw_h = ref_probe.video_height.unwrap_or(1080).max(16);
    // Guarantee even dimensions for 4:2:0 Y4M & SSIMULACRA2.
    let target_w = (raw_w / 2) * 2;
    let target_h = (raw_h / 2) * 2;

    let is_10bit = ref_probe.video_bit_depth.unwrap_or(8) > 8
        || dist_probe.video_bit_depth.unwrap_or(8) > 8;
    let (pix_fmt, bit_depth): (&str, u8) = if is_10bit {
        ("yuv420p10le", 10)
    } else {
        ("yuv420p", 8)
    };
    let ref_yuv_cfg = build_yuv_config(ref_probe, &ref_meta, bit_depth);
    let dist_yuv_cfg = build_yuv_config(&dist_probe, &dist_meta, bit_depth);

    if ref_yuv_cfg.transfer_characteristics != dist_yuv_cfg.transfer_characteristics
        || ref_yuv_cfg.color_primaries != dist_yuv_cfg.color_primaries
        || ref_yuv_cfg.full_range != dist_yuv_cfg.full_range
    {
        let _ = log_tx.send(format!(
            "[helm] Warning: color metadata differs between reference ({:?}/{:?}, full_range={}) and distorted ({:?}/{:?}, full_range={}); SSIMULACRA2 evaluates true perceptual color difference, while VMAF/SSIM compare raw YUV sample planes",
            ref_yuv_cfg.color_primaries,
            ref_yuv_cfg.transfer_characteristics,
            ref_yuv_cfg.full_range,
            dist_yuv_cfg.color_primaries,
            dist_yuv_cfg.transfer_characteristics,
            dist_yuv_cfg.full_range,
        ));
    }

    let windows = plan_windows(opts, ref_probe.duration_secs, ref_meta.fps_f64);
    let model_version = select_vmaf_model(&opts.vmaf_model, target_h);

    let use_vmaf_cli = vmaf_bin.is_some() && (opts.vmaf_neg || opts.cambi || opts.ssim);
    let use_ffmpeg_ssim_fallback = opts.ssim && !use_vmaf_cli;

    let mut enabled_labels = Vec::new();
    if opts.vmaf_neg {
        enabled_labels.push(format!("VMAF NEG ({model_version})"));
    }
    if opts.cambi {
        enabled_labels.push("CAMBI".to_string());
    }
    if opts.ssim {
        enabled_labels.push("SSIM".to_string());
    }
    if opts.ssimulacra2 {
        enabled_labels.push("SSIMULACRA2 (Rust)".to_string());
    }

    let _ = log_tx.send(format!(
        "[helm] Measuring perceptual quality: {} | {}x{} {} | mode={} ({} window{})",
        enabled_labels.join(", "),
        target_w,
        target_h,
        pix_fmt,
        opts.sampling_mode.as_str(),
        windows.len(),
        if windows.len() == 1 { "" } else { "s" }
    ));

    let tmp_dir = if let Some(root) = opts.scratch_dir.as_deref() {
        tokio::fs::create_dir_all(root).await?;
        tempfile::Builder::new()
            .prefix("helm-quality-")
            .tempdir_in(root)
            .with_context(|| format!("failed to create quality scratch dir in {}", root.display()))?
    } else {
        tempfile::Builder::new()
            .prefix("helm-quality-")
            .tempdir()
            .context("failed to create temporary quality scratch dir")?
    };

    let mut all_vmaf: Vec<f64> = Vec::new();
    let mut all_cambi: Vec<f64> = Vec::new();
    let mut all_ssim: Vec<f64> = Vec::new();
    let mut all_ssimulacra2: Vec<f64> = Vec::new();

    let total_windows = windows.len().max(1);
    for (idx, window) in windows.iter().enumerate() {
        if *cancel_rx.borrow() {
            return Err(anyhow!("Job cancelled by user"));
        }

        let base_pct = (idx as f64 / total_windows as f64) * 100.0;
        let span_pct = 100.0 / (total_windows as f64);

        let _ = progress_tx.send(RunProgress {
            written_bytes: None,
            progress_pct: base_pct,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            step: format!("Quality: decoding window {}/{}", idx + 1, total_windows),
        });

        let ref_name = format!("ref_{idx}.y4m");
        let dist_name = format!("dist_{idx}.y4m");
        let ref_y4m = tmp_dir.path().join(&ref_name);
        let dist_y4m = tmp_dir.path().join(&dist_name);

        extract_y4m_clip(
            reference,
            &ref_y4m,
            ref_meta.stream_index,
            target_w,
            target_h,
            ref_meta.fps_ratio.as_deref(),
            pix_fmt,
            window,
            &mut cancel_rx,
        )
        .await?;
        extract_y4m_clip(
            distorted,
            &dist_y4m,
            dist_meta.stream_index,
            target_w,
            target_h,
            ref_meta.fps_ratio.as_deref(),
            pix_fmt,
            window,
            &mut cancel_rx,
        )
        .await?;

        // Enforce strict equal frame counts across both extracted Y4M streams so truncated or
        // temporally misaligned outputs never silently score only a matching prefix.
        let ref_count_path = ref_y4m.clone();
        let dist_count_path = dist_y4m.clone();
        let (ref_frames, dist_frames) = tokio::task::spawn_blocking(move || {
            let r = count_y4m_frames(&ref_count_path)?;
            let d = count_y4m_frames(&dist_count_path)?;
            Ok::<_, anyhow::Error>((r, d))
        })
        .await
        .context("y4m frame counter panicked")??;

        if ref_frames == 0 || dist_frames == 0 {
            return Err(anyhow!(
                "Empty extracted Y4M window {}/{} (reference={} frames, distorted={} frames)",
                idx + 1,
                total_windows,
                ref_frames,
                dist_frames
            ));
        }
        if ref_frames != dist_frames {
            return Err(anyhow!(
                "Frame count mismatch in window {}/{}: reference has {} frames, distorted has {} frames",
                idx + 1,
                total_windows,
                ref_frames,
                dist_frames
            ));
        }

        if use_vmaf_cli {
            let _ = progress_tx.send(RunProgress {
                written_bytes: None,
                progress_pct: base_pct + span_pct * 0.35,
                fps: 0.0,
                speed: 0.0,
                eta_secs: None,
                step: format!(
                    "Quality: scoring VMAF/CAMBI/SSIM ({}/{})",
                    idx + 1,
                    total_windows
                ),
            });
            let out_json = tmp_dir.path().join(format!("vmaf_{idx}.json"));
            let parsed = run_vmaf_on_y4m(
                vmaf_bin.as_ref().unwrap(),
                &ref_y4m,
                &dist_y4m,
                &out_json,
                opts.vmaf_neg,
                opts.cambi,
                opts.ssim,
                model_version,
                opts.threads,
                ref_frames,
                &mut cancel_rx,
            )
            .await?;
            all_vmaf.extend(parsed.vmaf);
            all_cambi.extend(parsed.cambi);
            all_ssim.extend(parsed.ssim);
            let _ = tokio::fs::remove_file(&out_json).await;
        } else if use_ffmpeg_ssim_fallback {
            let _ = progress_tx.send(RunProgress {
                written_bytes: None,
                progress_pct: base_pct + span_pct * 0.35,
                fps: 0.0,
                speed: 0.0,
                eta_secs: None,
                step: format!(
                    "Quality: scoring FFmpeg SSIM ({}/{})",
                    idx + 1,
                    total_windows
                ),
            });
            let stats_name = format!("ssim_{idx}.log");
            let ssim_scores = run_ffmpeg_ssim_on_y4m(
                tmp_dir.path(),
                &ref_name,
                &dist_name,
                &stats_name,
                ref_frames,
                &mut cancel_rx,
            )
            .await?;
            all_ssim.extend(ssim_scores);
            let _ = tokio::fs::remove_file(tmp_dir.path().join(&stats_name)).await;
        }

        if opts.ssimulacra2 {
            let _ = progress_tx.send(RunProgress {
                written_bytes: None,
                progress_pct: base_pct + span_pct * 0.70,
                fps: 0.0,
                speed: 0.0,
                eta_secs: None,
                step: format!(
                    "Quality: scoring SSIMULACRA2 ({}/{})",
                    idx + 1,
                    total_windows
                ),
            });

            let cancel_flag = Arc::new(AtomicBool::new(*cancel_rx.borrow()));
            let flag_clone = cancel_flag.clone();
            let mut cancel_watch = cancel_rx.clone();
            let watcher = tokio::spawn(async move {
                while cancel_watch.changed().await.is_ok() {
                    if *cancel_watch.borrow() {
                        flag_clone.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            });

            let ref_clone = ref_y4m.clone();
            let dist_clone = dist_y4m.clone();
            let stride = if opts.sampling_mode == SamplingMode::Subsample {
                1usize
            } else {
                opts.ssimulacra2_stride.max(1) as usize
            };
            let flag_for_blocking = cancel_flag.clone();
            let ssim2_res = tokio::task::spawn_blocking(move || {
                score_y4m_pair_ssimulacra2(
                    &ref_clone,
                    &dist_clone,
                    ref_yuv_cfg,
                    dist_yuv_cfg,
                    stride,
                    &flag_for_blocking,
                )
            })
            .await
            .context("ssimulacra2 worker panicked")?;
            watcher.abort();
            all_ssimulacra2.extend(ssim2_res?);
        }

        // Clean up window Y4M files immediately to keep scratch disk footprint bounded.
        let _ = tokio::fs::remove_file(&ref_y4m).await;
        let _ = tokio::fs::remove_file(&dist_y4m).await;
    }

    let elapsed = started.elapsed();
    let elapsed_secs = elapsed.as_secs_f64();
    let duration_ms = elapsed.as_millis() as u64;
    let vmaf_neg = if opts.vmaf_neg {
        compute_stats(&all_vmaf)
    } else {
        None
    };
    let cambi = if opts.cambi {
        compute_stats(&all_cambi)
    } else {
        None
    };
    let ssim = if opts.ssim {
        compute_stats(&all_ssim)
    } else {
        None
    };
    let ssimulacra2 = if opts.ssimulacra2 {
        compute_stats(&all_ssimulacra2)
    } else {
        None
    };

    let frames_evaluated = [
        vmaf_neg.as_ref().map(|s| s.frames).unwrap_or(0),
        cambi.as_ref().map(|s| s.frames).unwrap_or(0),
        ssim.as_ref().map(|s| s.frames).unwrap_or(0),
        ssimulacra2.as_ref().map(|s| s.frames).unwrap_or(0),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);

    if frames_evaluated == 0 {
        return Err(anyhow!(
            "Quality measurement produced zero scored frames (check video streams)"
        ));
    }

    let summary = QualityMetricsSummary {
        vmaf_neg,
        cambi,
        ssim,
        ssimulacra2,
        sampling_mode: opts.sampling_mode.as_str().to_string(),
        frames_evaluated,
        duration_ms,
        vmaf_model: if opts.vmaf_neg {
            Some(model_version.to_string())
        } else {
            None
        },
    };

    let mut report_parts = Vec::new();
    if let Some(v) = &summary.vmaf_neg {
        report_parts.push(format!(
            "VMAF NEG {:.2} (p5 {:.2}, min {:.2})",
            v.mean, v.p5, v.min
        ));
    }
    if let Some(s2) = &summary.ssimulacra2 {
        report_parts.push(format!(
            "SSIMULACRA2 {:.2} (p5 {:.2}, min {:.2})",
            s2.mean, s2.p5, s2.min
        ));
    }
    if let Some(c) = &summary.cambi {
        report_parts.push(format!(
            "CAMBI {:.2} (p95 {:.2}, max {:.2})",
            c.mean, c.p95, c.max
        ));
    }
    if let Some(s) = &summary.ssim {
        report_parts.push(format!("SSIM {:.4} (min {:.4})", s.mean, s.min));
    }

    let _ = log_tx.send(format!(
        "[helm] Quality results ({:.1}s, {} frames): {}",
        elapsed_secs,
        frames_evaluated,
        report_parts.join(" | ")
    ));
    let _ = progress_tx.send(RunProgress {
        written_bytes: None,
        progress_pct: 100.0,
        fps: 0.0,
        speed: 0.0,
        eta_secs: Some(0.0),
        step: "Quality measurement complete".to_string(),
    });

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::probe_file;

    #[test]
    fn compute_stats_calculates_percentiles_and_extrema() {
        let scores: Vec<f64> = (1..=100).map(|v| v as f64).collect();
        let st = compute_stats(&scores).expect("stats");
        assert_eq!(st.frames, 100);
        assert!((st.min - 1.0).abs() < 1e-6);
        assert!((st.max - 100.0).abs() < 1e-6);
        assert!((st.mean - 50.5).abs() < 1e-6);
        assert!((st.p5 - 5.95).abs() < 1e-6);
        assert!((st.p95 - 95.05).abs() < 1e-6);
    }

    #[test]
    fn parses_ffmpeg_ssim_stats_lines() {
        let sample = "n:1 Y:0.990 U:0.995 V:0.996 All:0.992100 (21.02)\nn:2 Y:0.985 U:0.991 V:0.992 All:0.987500 (19.03)\n";
        let scores = parse_ffmpeg_ssim_stats(sample);
        assert_eq!(scores.len(), 2);
        assert!((scores[0] - 0.9921).abs() < 1e-6);
        assert!((scores[1] - 0.9875).abs() < 1e-6);
    }

    #[test]
    fn honors_explicit_stream_color_tags_and_skips_attached_cover_art() {
        let raw = serde_json::json!({
            "streams": [
                {
                    "index": 0,
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "index": 1,
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 640,
                    "height": 480,
                    "avg_frame_rate": "24000/1001",
                    "color_primaries": "bt709",
                    "color_space": "bt709",
                    "color_transfer": "bt709",
                    "color_range": "pc",
                    "disposition": { "attached_pic": 0 }
                }
            ]
        });
        let probe = MediaProbeSummary {
            video_width: Some(640),
            video_height: Some(480),
            raw_json: raw,
            ..Default::default()
        };
        let meta = extract_primary_video_metadata(&probe);
        assert_eq!(meta.stream_index, Some(1));
        assert_eq!(meta.fps_ratio.as_deref(), Some("24000/1001"));

        let cfg = build_yuv_config(&probe, &meta, 8);
        // Must honor explicit BT.709 & full_range even at SD 480p instead of guessing ST170M limited.
        assert_eq!(cfg.color_primaries, ColorPrimaries::BT709);
        assert_eq!(cfg.matrix_coefficients, MatrixCoefficients::BT709);
        assert_eq!(cfg.transfer_characteristics, TransferCharacteristic::BT1886);
        assert!(cfg.full_range);
    }

    #[test]
    fn full_mode_chunks_long_videos_into_bounded_windows() {
        let opts = QualityMeasureOptions {
            sampling_mode: SamplingMode::Full,
            ..Default::default()
        };
        let windows = plan_windows(&opts, Some(120.0), Some(24.0));
        assert!(
            windows.len() >= 10,
            "expected chunked windows for 120s full scan, got {}",
            windows.len()
        );
        assert!(windows[0].start_secs.is_none());
        assert!(windows[0].duration_secs.is_some());
        assert!(windows.last().unwrap().duration_secs.is_none());
    }

    #[test]
    fn segments_short_video_shortcut_and_long_segments_stay_bounded() {
        // 5 segments x 60s on a 300s video triggers the short-video shortcut — must still be chunked!
        let opts = QualityMeasureOptions {
            sampling_mode: SamplingMode::Segments,
            sample_segments: 5,
            segment_secs: 60.0,
            ..Default::default()
        };
        let short_windows = plan_windows(&opts, Some(300.0), Some(24.0));
        assert!(
            short_windows.len() >= 25,
            "expected bounded chunks for 300s video, got {}",
            short_windows.len()
        );
        for w in &short_windows {
            if let Some(d) = w.duration_secs {
                assert!(d <= FULL_CHUNK_SECS * 1.25 + 1e-6);
            }
        }

        // Long 60s segments on a 2-hour video must also be chunked into <= 10s windows!
        let long_windows = plan_windows(&opts, Some(7200.0), Some(24.0));
        assert_eq!(long_windows.len(), 5 * 6);
        for w in &long_windows {
            assert!(w.duration_secs.is_some_and(|d| d <= FULL_CHUNK_SECS + 1e-6));
        }
    }

    #[tokio::test]
    async fn subsample_extraction_limits_source_duration_without_overlap() {
        if Command::new("ffmpeg").arg("-version").output().await.is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let clip_path = dir.path().join("clip_4s.mkv");
        let y4m_path = dir.path().join("sub_chunk.y4m");

        // 4-second 24fps clip = 96 frames total.
        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x120:rate=24:duration=4",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&clip_path)
            .status()
            .await
            .unwrap()
            .success());

        // Extract a 1.0s source window with subsample_n = 6 -> must yield ~4 frames (24 / 6),
        // NOT 16 frames (the whole 4s clip shortened by setpts).
        let window = SampleWindow {
            start_secs: Some(1.0),
            duration_secs: Some(1.0),
            frame_limit: None,
            subsample_n: Some(6),
        };
        let (_ctx, mut crx) = watch::channel(false);
        extract_y4m_clip(
            &clip_path,
            &y4m_path,
            Some(0),
            160,
            120,
            Some("24/1"),
            "yuv420p",
            &window,
            &mut crx,
        )
        .await
        .unwrap();

        let frames = count_y4m_frames(&y4m_path).unwrap();
        assert!(
            (3..=5).contains(&frames),
            "expected ~4 subsampled frames from 1s source window (not overlapping whole clip), got {frames}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn is_executable_file_rejects_non_executable_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("vmaf");
        std::fs::write(&f, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable_file(&f));
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable_file(&f));
    }

    #[tokio::test]
    async fn measure_video_quality_synthetic_clip_computes_all_four_metrics() {
        if Command::new("ffmpeg").arg("-version").output().await.is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ref_path = dir.path().join("ref.mkv");
        let dist_path = dir.path().join("dist.mkv");

        let status_ref = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=24:duration=1",
                "-c:v",
                "libx264",
                "-crf",
                "10",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&ref_path)
            .status()
            .await
            .unwrap();
        assert!(status_ref.success());

        let status_dist = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&ref_path)
            .args(["-c:v", "libx264", "-crf", "24", "-pix_fmt", "yuv420p"])
            .arg(&dist_path)
            .status()
            .await
            .unwrap();
        assert!(status_dist.success());

        let probe = probe_file(&ref_path).await.unwrap();
        let has_vmaf = resolve_vmaf_binary().is_some();
        let opts = QualityMeasureOptions {
            vmaf_neg: has_vmaf,
            cambi: has_vmaf,
            ssim: true,
            ssimulacra2: true,
            sampling_mode: SamplingMode::Full,
            ssimulacra2_stride: 4,
            scratch_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let summary = measure_video_quality(&ref_path, &dist_path, &probe, &opts, ptx, ltx, crx)
            .await
            .expect("quality measurement should succeed");

        let ssim = summary.ssim.expect("ssim should be computed");
        assert!(
            ssim.mean > 0.85 && ssim.mean <= 1.0,
            "unexpected ssim: {}",
            ssim.mean
        );
        assert!(ssim.frames >= 20);

        let ssim2 = summary.ssimulacra2.expect("ssimulacra2 should be computed");
        assert!(
            ssim2.mean > 30.0 && ssim2.mean <= 100.0,
            "unexpected ssimulacra2: {}",
            ssim2.mean
        );
        assert!(ssim2.frames >= 5);

        if has_vmaf {
            let vmaf = summary.vmaf_neg.expect("vmaf_neg should be computed");
            assert!(
                vmaf.mean > 50.0 && vmaf.mean <= 100.0,
                "unexpected vmaf: {}",
                vmaf.mean
            );
            let cambi = summary.cambi.expect("cambi should be computed");
            assert!(
                cambi.mean >= 0.0 && cambi.mean <= 24.0,
                "unexpected cambi: {}",
                cambi.mean
            );
            assert_eq!(summary.vmaf_model.as_deref(), Some("vmaf_v0.6.1neg"));
        }
    }

    #[tokio::test]
    async fn measure_video_quality_rejects_truncated_mismatched_frame_counts() {
        if Command::new("ffmpeg").arg("-version").output().await.is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ref_path = dir.path().join("ref_2s.mkv");
        let dist_path = dir.path().join("dist_1s.mkv");

        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x120:rate=12:duration=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&ref_path)
            .status()
            .await
            .unwrap()
            .success());

        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&ref_path)
            .args(["-t", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&dist_path)
            .status()
            .await
            .unwrap()
            .success());

        let probe = probe_file(&ref_path).await.unwrap();
        let opts = QualityMeasureOptions {
            vmaf_neg: false,
            cambi: false,
            ssim: true,
            ssimulacra2: true,
            sampling_mode: SamplingMode::Full,
            ..Default::default()
        };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let err = measure_video_quality(&ref_path, &dist_path, &probe, &opts, ptx, ltx, crx)
            .await
            .expect_err("truncated distorted clip must fail instead of scoring common prefix");
        assert!(
            err.to_string().contains("Frame count mismatch"),
            "unexpected error: {err}"
        );
    }
}
