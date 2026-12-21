use std::path::Path;
use std::process::Stdio;

use anyhow::Result;
use helm_core::{
    HealthCheckMode, HealthCheckPolicy, HealthHwBackend, NodeCapabilities, NodeHealthCheckConfig,
    QuickHealthEngine,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

use crate::probe::probe_file;
use crate::runner::{FfmpegProgressState, RunProgress};

/// Typed health-check error distinguishing confirmed media corruption from operational/storage
/// errors (such as missing files, unreadable mounts, missing binaries, or refused GPU fallback)
/// and cancellation.
#[derive(Debug)]
pub enum HealthCheckError {
    Corrupted(String),
    Operational(String),
    Cancelled,
}

impl std::fmt::Display for HealthCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Corrupted(msg) => write!(f, "{msg}"),
            Self::Operational(msg) => write!(f, "{msg}"),
            Self::Cancelled => write!(f, "Health check cancelled by user"),
        }
    }
}

impl std::error::Error for HealthCheckError {}

/// Returns `true` only when a health-check failure represents confirmed stream/container
/// corruption (never for spawn failures, storage/mount errors, or cancellation).
pub fn is_confirmed_health_corruption(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<HealthCheckError>(),
        Some(HealthCheckError::Corrupted(_))
    )
}

/// Returns `true` when a health-check failure was caused by user cancellation.
pub fn is_health_check_cancelled(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<HealthCheckError>(),
        Some(HealthCheckError::Cancelled)
    )
}

/// How a hardware decode backend was selected for thorough health checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthHwSource {
    NodeOverride,
    VerifiedEncoder,
    GpuDiscovery,
}

impl HealthHwSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NodeOverride => "node override",
            Self::VerifiedEncoder => "verified encoder capability",
            Self::GpuDiscovery => "GPU discovery fallback",
        }
    }
}

/// Resolved hardware decode configuration for a GPU-backed thorough health check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthHwResolution {
    pub backend: HealthHwBackend,
    pub hwaccel: &'static str,
    pub vaapi_device: Option<String>,
    pub source: HealthHwSource,
}

/// Which decode path actually completed a thorough health check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthDecodePath {
    None,
    Cpu,
    GpuHardware(HealthHwBackend),
    GpuFallbackToCpu(HealthHwBackend),
    GpuSoftwareFallback(HealthHwBackend),
}

/// Telemetry and command summary returned by a completed health check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthCheckOutcome {
    pub quick_ran: bool,
    pub quick_engine: Option<QuickHealthEngine>,
    pub thorough_ran: bool,
    pub decode_path: HealthDecodePath,
    pub hw_resolution: Option<HealthHwResolution>,
    pub selected_decoder: Option<String>,
    pub hw_decode_confirmed: bool,
    pub commands: Vec<String>,
}

/// Execution options for running a health check with policy, per-node overrides, and optional
/// binary path overrides (used in tests).
#[derive(Debug, Clone)]
pub struct HealthCheckRunOptions {
    pub policy: HealthCheckPolicy,
    pub node_config: NodeHealthCheckConfig,
    pub use_gpu: bool,
    pub hw_resolution: Option<HealthHwResolution>,
    pub duration_secs: Option<f64>,
    pub ffmpeg_bin: String,
    pub handbrake_bin: String,
}

impl Default for HealthCheckRunOptions {
    fn default() -> Self {
        Self {
            policy: HealthCheckPolicy::default(),
            node_config: NodeHealthCheckConfig::default(),
            use_gpu: false,
            hw_resolution: None,
            duration_secs: None,
            ffmpeg_bin: "ffmpeg".to_string(),
            handbrake_bin: "HandBrakeCLI".to_string(),
        }
    }
}

/// Extract a DRM render device path like `/dev/dri/renderD128` from a GPU capability string.
pub fn extract_drm_render_device(gpu_label: &str) -> Option<String> {
    let idx = gpu_label.find("/dev/dri/renderD")?;
    let rest = &gpu_label[idx..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '/' | '_' | '-' | '.'))
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    if candidate.len() > "/dev/dri/renderD".len() {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Resolve the VAAPI render device path using per-node override, discovered GPU capabilities,
/// environment override, or the standard Linux default.
pub fn resolve_vaapi_device(caps: &NodeCapabilities, node_cfg: &NodeHealthCheckConfig) -> String {
    if let Some(dev) = node_cfg
        .vaapi_device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return dev.to_string();
    }
    for gpu in &caps.gpus {
        if let Some(dev) = extract_drm_render_device(gpu) {
            return dev;
        }
    }
    if let Ok(env_dev) = std::env::var("HELM_VAAPI_DEVICE") {
        let trimmed = env_dev.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "/dev/dri/renderD128".to_string()
}

fn is_nvidia_gpu_label(lower: &str) -> bool {
    [
        "nvidia", "geforce", "quadro", "tesla", "rtx", "gtx", "titan", "nvdec", "cuda",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

fn is_rkmpp_gpu_label(lower: &str) -> bool {
    lower.contains("rkmpp") || lower.contains("rockchip") || lower.contains("mpp_service")
}

fn is_vaapi_gpu_label(lower: &str) -> bool {
    lower.contains("vaapi") || lower.contains("/dev/dri/render")
}

fn is_qsv_gpu_label(lower: &str) -> bool {
    lower.contains("qsv")
        || lower.contains("intel")
        || lower.contains("uhd graphics")
        || lower.contains("iris")
}

fn is_videotoolbox_gpu_label(lower: &str) -> bool {
    lower.contains("videotoolbox") || lower.contains("apple")
}

fn is_d3d11va_gpu_label(lower: &str) -> bool {
    lower.contains("d3d11va") || lower.contains("amd") || lower.contains("radeon")
}

/// Resolve a hardware decode backend for GPU-backed thorough health checks, checking:
/// 1. Explicit per-node hardware backend override (`node_cfg.hwaccel_backend`)
/// 2. Verified FFmpeg hardware encoders (`caps.hw_encoders`)
/// 3. GPU discovery fallback (`caps.gpus`, e.g. `nvidia-smi`, Rockchip RKMPP, DRM/VAAPI) when
///    encoder probing failed or returned empty.
pub fn resolve_health_hw_decoder(
    caps: &NodeCapabilities,
    node_cfg: &NodeHealthCheckConfig,
) -> Option<HealthHwResolution> {
    let make = |backend: HealthHwBackend, source: HealthHwSource| -> Option<HealthHwResolution> {
        let hwaccel = backend.as_ffmpeg_hwaccel()?;
        let vaapi_device = if backend == HealthHwBackend::Vaapi {
            Some(resolve_vaapi_device(caps, node_cfg))
        } else {
            None
        };
        Some(HealthHwResolution {
            backend,
            hwaccel,
            vaapi_device,
            source,
        })
    };

    if node_cfg.hwaccel_backend != HealthHwBackend::Auto {
        return make(node_cfg.hwaccel_backend, HealthHwSource::NodeOverride);
    }

    if caps.hw_encoders.iter().any(|e| e.ends_with("_nvenc")) {
        return make(HealthHwBackend::Cuda, HealthHwSource::VerifiedEncoder);
    }
    if caps.hw_encoders.iter().any(|e| e.ends_with("_qsv")) {
        return make(HealthHwBackend::Qsv, HealthHwSource::VerifiedEncoder);
    }
    if caps.hw_encoders.iter().any(|e| e.ends_with("_vaapi")) {
        return make(HealthHwBackend::Vaapi, HealthHwSource::VerifiedEncoder);
    }
    if caps
        .hw_encoders
        .iter()
        .any(|e| e.ends_with("_videotoolbox"))
    {
        return make(
            HealthHwBackend::Videotoolbox,
            HealthHwSource::VerifiedEncoder,
        );
    }
    if caps.hw_encoders.iter().any(|e| e.ends_with("_amf")) {
        return make(HealthHwBackend::D3d11va, HealthHwSource::VerifiedEncoder);
    }
    if caps.hw_encoders.iter().any(|e| e.ends_with("_rkmpp")) {
        return make(HealthHwBackend::Rkmpp, HealthHwSource::VerifiedEncoder);
    }

    // Fallback to GPU discovery when encoder probing failed or is unavailable.
    let lower_gpus: Vec<String> = caps.gpus.iter().map(|g| g.to_ascii_lowercase()).collect();
    if lower_gpus.iter().any(|g| is_nvidia_gpu_label(g)) {
        return make(HealthHwBackend::Cuda, HealthHwSource::GpuDiscovery);
    }
    if lower_gpus.iter().any(|g| is_rkmpp_gpu_label(g)) {
        return make(HealthHwBackend::Rkmpp, HealthHwSource::GpuDiscovery);
    }
    if lower_gpus.iter().any(|g| g.contains("qsv")) {
        return make(HealthHwBackend::Qsv, HealthHwSource::GpuDiscovery);
    }
    if lower_gpus.iter().any(|g| is_vaapi_gpu_label(g)) {
        return make(HealthHwBackend::Vaapi, HealthHwSource::GpuDiscovery);
    }
    if lower_gpus.iter().any(|g| is_qsv_gpu_label(g)) {
        return make(HealthHwBackend::Qsv, HealthHwSource::GpuDiscovery);
    }
    if lower_gpus.iter().any(|g| is_videotoolbox_gpu_label(g)) {
        return make(HealthHwBackend::Videotoolbox, HealthHwSource::GpuDiscovery);
    }
    if lower_gpus.iter().any(|g| is_d3d11va_gpu_label(g)) {
        return make(HealthHwBackend::D3d11va, HealthHwSource::GpuDiscovery);
    }

    None
}

/// Select a hardware `-hwaccel` decode backend string for GPU-backed thorough health checks.
pub fn select_hwaccel_for_health_decode(caps: &NodeCapabilities) -> Option<&'static str> {
    resolve_health_hw_decoder(caps, &NodeHealthCheckConfig::default()).map(|r| r.hwaccel)
}

/// Check whether a worker node has the media binaries required by a library's health-check policy.
pub fn node_has_required_health_tools(policy: &HealthCheckPolicy, caps: &NodeCapabilities) -> bool {
    if !policy.enabled {
        return false;
    }
    if policy.quick_enabled {
        match policy.quick_engine {
            QuickHealthEngine::Ffprobe => {
                if caps.ffprobe_version.is_none() {
                    return false;
                }
            }
            QuickHealthEngine::Handbrake => {
                if caps.handbrake_version.is_none() {
                    return false;
                }
            }
        }
    }
    if policy.thorough_enabled && (caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none())
    {
        return false;
    }
    true
}

/// Build the HandBrakeCLI quick scan argument vector.
pub fn build_handbrake_quick_scan_args(input: &Path) -> Vec<String> {
    vec![
        "--scan".to_string(),
        "-i".to_string(),
        input.to_string_lossy().to_string(),
    ]
}

fn args_specify_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

/// Build the FFmpeg argument vector for a thorough decode health check pass.
///
/// CPU input/output options apply ONLY when `hw_resolution` is `None`.
/// GPU input/output options apply ONLY when `hw_resolution` is `Some(...)`.
pub fn build_thorough_decode_args(
    input: &Path,
    hw_resolution: Option<&HealthHwResolution>,
    node_cfg: &NodeHealthCheckConfig,
) -> Vec<String> {
    let mut args = vec![
        "-v".to_string(),
        if hw_resolution.is_some() {
            "level+verbose".to_string()
        } else {
            "error".to_string()
        },
        "-nostdin".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-stats_period".to_string(),
        "0.5".to_string(),
    ];

    if let Some(hw) = hw_resolution {
        if !args_specify_flag(&node_cfg.gpu_input_args, "-hwaccel") {
            args.push("-hwaccel".to_string());
            args.push(hw.hwaccel.to_string());
        }
        if hw.backend == HealthHwBackend::Vaapi
            && !args_specify_flag(&node_cfg.gpu_input_args, "-hwaccel_device")
            && !args_specify_flag(&node_cfg.gpu_input_args, "-vaapi_device")
        {
            args.push("-hwaccel_device".to_string());
            args.push(
                hw.vaapi_device
                    .as_deref()
                    .unwrap_or("/dev/dri/renderD128")
                    .to_string(),
            );
        }
        for opt in &node_cfg.gpu_input_args {
            if !opt.trim().is_empty() {
                args.push(opt.clone());
            }
        }
    } else {
        for opt in &node_cfg.cpu_input_args {
            if !opt.trim().is_empty() {
                args.push(opt.clone());
            }
        }
    }

    args.push("-i".to_string());
    args.push(input.to_string_lossy().to_string());

    let output_opts = if hw_resolution.is_some() {
        &node_cfg.gpu_output_args
    } else {
        &node_cfg.cpu_output_args
    };
    for opt in output_opts {
        if !opt.trim().is_empty() {
            args.push(opt.clone());
        }
    }

    args.extend(["-f".to_string(), "null".to_string(), "-".to_string()]);
    args
}

/// Unknown process failures (including unsupported codecs or hardware init failures) must never
/// be classified as confirmed media corruption.
pub fn has_decode_corruption(summary: &str) -> bool {
    let msg = summary.to_ascii_lowercase();
    let operational_exclusions = [
        "input/output error",
        "no such file",
        "permission denied",
        "stale file handle",
        "transport endpoint",
        "cannot allocate memory",
        "decoder not found",
        "device creation failed",
        "hardware device setup failed",
        "failed to initialise",
        "failed to initialize",
        "no device available",
        "cannot load libcuda",
        "error while opening decoder",
        "is not supported",
        "unrecognized option",
        "option not found",
    ];
    if operational_exclusions.iter().any(|s| msg.contains(s)) {
        return false;
    }

    [
        "invalid data found when processing input",
        "corrupt decoded frame",
        "packet corrupt",
        "invalid nal unit",
        "error while decoding mb",
        "crc mismatch",
        "file ended prematurely",
        "invalid frame header",
        "exceeds containing master element",
        "missing picture in access unit",
        "non-existing pps",
        "decode_slice_header error",
        "ebml header parsing failed",
        "moov atom not found",
        "invalid bitstream",
        "truncated",
    ]
    .iter()
    .any(|s| msg.contains(s))
}

/// Classify HandBrakeCLI `--scan` exit code and output into pass, confirmed corruption, or
/// operational error.
pub fn classify_handbrake_scan_output(
    exit_code: Option<i32>,
    combined_output: &str,
    file_still_readable: bool,
) -> std::result::Result<(), HealthCheckError> {
    let lower = combined_output.to_ascii_lowercase();
    let operational_markers = [
        "input/output error",
        "no such file",
        "permission denied",
        "stale file handle",
        "transport endpoint",
        "cannot allocate memory",
        "unknown option",
        "unrecognized option",
        "error while loading shared libraries",
    ];
    if !file_still_readable
        || exit_code.is_none()
        || operational_markers.iter().any(|m| lower.contains(m))
    {
        return Err(HealthCheckError::Operational(format!(
            "Could not complete HandBrake quick scan: {}",
            summarize_tail(combined_output, exit_code)
        )));
    }

    // Diagnostic text includes the input path. Never classify a file by a
    // substring such as "corrupt" in its name, or assume exit zero found a title.
    if exit_code == Some(0)
        && lower.lines().any(|line| {
            line.split_once("scan thread found ")
                .is_some_and(|(_, rest)| {
                    rest.split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<usize>().ok())
                        .is_some_and(|n| n > 0)
                        && rest.contains(" valid title")
                })
        })
    {
        return Ok(());
    }

    Err(HealthCheckError::Operational(format!(
        "HandBrake quick scan exited with {}: {}",
        exit_code.unwrap_or(-1),
        summarize_tail(combined_output, exit_code)
    )))
}

fn summarize_tail(output: &str, exit_code: Option<i32>) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return format!("exited with {}", exit_code.unwrap_or(-1));
    }
    let start = lines.len().saturating_sub(4);
    lines[start..].join(" | ")
}

#[derive(Debug, Default)]
struct HwDecodeTelemetry {
    selected_decoder: Option<String>,
    hw_decode_confirmed: bool,
    diagnostic_lines: Vec<String>,
}

fn is_hw_failure_line(lower: &str) -> bool {
    [
        "failed",
        "error",
        "cannot ",
        "no device",
        "not supported",
        "unavailable",
        "invalid argument",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

fn parse_selected_decoder(line: &str) -> Option<String> {
    // Matches FFmpeg verbose output:
    //   [verbose] Selecting decoder 'h264' because of requested hwaccel method cuda
    if let Some(rest) = line.split("Selecting decoder '").nth(1) {
        if let Some(name) = rest.split('\'').next() {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    // Matches explicit cuvid/rkmpp/qsv/vaapi decoder lines like `[h264_cuvid @ 0x...]`
    if let Some(rest) = line.strip_prefix('[') {
        if let Some(name) = rest.split(" @ ").next() {
            let n = name.trim();
            if n.ends_with("_cuvid")
                || n.ends_with("_rkmpp")
                || n.ends_with("_qsv")
                || n.ends_with("_vaapi")
            {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn line_confirms_hw_decode(line: &str, backend: HealthHwBackend) -> bool {
    let lower = line.to_ascii_lowercase();
    if is_hw_failure_line(&lower) || lower.contains("because of requested hwaccel method") {
        return false;
    }
    match backend {
        HealthHwBackend::Cuda => {
            lower.contains("nvdec capabilities")
                || lower.contains("pix_fmt: cuda")
                || lower.contains("_cuvid @")
                || lower.contains("using cuda")
                || lower.contains("hwaccel cuda confirmed")
        }
        HealthHwBackend::Qsv => {
            lower.contains("pix_fmt: qsv")
                || lower.contains("_qsv @")
                || lower.contains("using qsv")
                || lower.contains("initializing qsv")
                || lower.contains("mfx session")
                || lower.contains("vpl")
                || lower.contains("hwaccel qsv confirmed")
        }
        HealthHwBackend::Vaapi => {
            lower.contains("pix_fmt: vaapi")
                || lower.contains("_vaapi @")
                || lower.contains("using vaapi")
                || lower.contains("vaapi_vld")
                || lower.contains("initialised vaapi")
                || lower.contains("initialized vaapi")
                || lower.contains("hwaccel vaapi confirmed")
        }
        HealthHwBackend::D3d11va => {
            lower.contains("pix_fmt: d3d11")
                || lower.contains("using d3d11va")
                || lower.contains("d3d11va_vld")
                || lower.contains("hwaccel d3d11va confirmed")
        }
        HealthHwBackend::Videotoolbox => {
            lower.contains("pix_fmt: videotoolbox")
                || lower.contains("using videotoolbox")
                || lower.contains("videotoolbox_vld")
                || lower.contains("hwaccel videotoolbox confirmed")
        }
        HealthHwBackend::Rkmpp => {
            lower.contains("pix_fmt: drm_prime")
                || lower.contains("pix_fmt: rkmpp")
                || lower.contains("_rkmpp @")
                || lower.contains("using rkmpp")
                || lower.contains("mpp_dec")
                || lower.contains("hwaccel rkmpp confirmed")
        }
        HealthHwBackend::Auto => false,
    }
}

fn is_ffmpeg_error_line(line: &str, verbose_mode: bool) -> bool {
    if !verbose_mode {
        return true;
    }
    if line.contains("[error]") || line.contains("[fatal]") || line.contains("[panic]") {
        return true;
    }
    // If FFmpeg emitted an untagged line (or user overrode -v) that does not carry a non-error
    // level tag, keep error-like lines.
    let has_non_error_tag = line.contains("[verbose]")
        || line.contains("[info]")
        || line.contains("[warning]")
        || line.contains("[debug]")
        || line.contains("[trace]");
    !has_non_error_tag
}

/// Run a health check using full library policy, per-node options, and optional GPU decode.
pub async fn run_health_check_with_options(
    input: &Path,
    opts: HealthCheckRunOptions,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<HealthCheckOutcome> {
    let policy = &opts.policy;
    let mode = policy.effective_mode();
    let hw_res = if opts.use_gpu {
        opts.hw_resolution.clone()
    } else {
        None
    };

    let hw_desc = hw_res
        .as_ref()
        .map(|h| {
            let dev = h
                .vaapi_device
                .as_deref()
                .map(|d| format!(", device: {d}"))
                .unwrap_or_default();
            format!(
                " (GPU decode: {} via {}{dev}; fallback: {})",
                h.hwaccel,
                h.source.label(),
                if policy.gpu_fallback_to_cpu {
                    "cpu"
                } else {
                    "refused"
                }
            )
        })
        .unwrap_or_default();

    let _ = log_tx.send(format!(
        "[helm] Running {:?} health check{} on {}",
        mode,
        hw_desc,
        input.display()
    ));

    // Verify file accessibility before probing so storage/mount outages are classified as
    // operational errors rather than media corruption.
    if let Err(err) = tokio::fs::File::open(input).await {
        return Err(HealthCheckError::Operational(format!(
            "Source file inaccessible for health check ({}): {err}",
            input.display()
        ))
        .into());
    }

    if *cancel_rx.borrow() {
        return Err(HealthCheckError::Cancelled.into());
    }

    let mut commands = Vec::new();
    let mut quick_ran = false;
    let mut quick_engine = None;
    let mut has_video_stream: Option<bool> = None;

    // Stage 1: Quick health check (when Quick or Both is enabled; Off runs quick probe for legacy parity).
    if !policy.enabled || policy.quick_enabled {
        quick_ran = true;
        quick_engine = Some(policy.quick_engine);
        match policy.quick_engine {
            QuickHealthEngine::Ffprobe => {
                let probe = run_ffprobe_validation(input, &cancel_rx).await?;
                has_video_stream = Some(probe.video_codec.is_some());
                commands.push(format!(
                    "ffprobe -v error -show_error -show_format -show_streams {}",
                    shell_quote(&input.to_string_lossy())
                ));
                let _ = log_tx.send(
                    "[helm] Quick health check (ffprobe) passed (valid streams & container)"
                        .to_string(),
                );
            }
            QuickHealthEngine::Handbrake => {
                let cmd_preview = run_handbrake_quick_scan(
                    input,
                    &opts.handbrake_bin,
                    log_tx.clone(),
                    cancel_rx.clone(),
                )
                .await?;
                commands.push(cmd_preview);
                let _ = log_tx.send(
                    "[helm] Quick health check (HandBrakeCLI --scan) passed (valid title detected)"
                        .to_string(),
                );
            }
        }

        if !policy.enabled || !policy.thorough_enabled {
            let _ = progress_tx.send(RunProgress {
                written_bytes: None,
                progress_pct: 100.0,
                fps: 0.0,
                speed: 0.0,
                eta_secs: Some(0.0),
                step: format!("Quick check passed ({})", policy.quick_engine.as_str()),
            });
            return Ok(HealthCheckOutcome {
                quick_ran,
                quick_engine,
                thorough_ran: false,
                decode_path: HealthDecodePath::None,
                hw_resolution: hw_res,
                selected_decoder: None,
                hw_decode_confirmed: false,
                commands,
            });
        }
    }

    // Ensure container/stream probe runs before thorough decode so damaged headers are cleanly
    // classified and we know whether a video stream exists for GPU decode verification.
    if has_video_stream.is_none() {
        let probe = run_ffprobe_validation(input, &cancel_rx).await?;
        has_video_stream = Some(probe.video_codec.is_some());
    }
    let expect_video_hw_decode = has_video_stream.unwrap_or(true);

    // Stage 2: Thorough full-frame FFmpeg decode (GPU first if assigned, with policy-controlled fallback).
    if let Some(hw) = hw_res.as_ref() {
        match run_thorough_decode_pass(
            input,
            &opts.ffmpeg_bin,
            Some(hw),
            &opts.node_config,
            opts.duration_secs,
            progress_tx.clone(),
            log_tx.clone(),
            cancel_rx.clone(),
        )
        .await
        {
            Ok((cmd, telemetry)) => {
                commands.push(cmd);
                if expect_video_hw_decode && !telemetry.hw_decode_confirmed {
                    if !policy.gpu_fallback_to_cpu {
                        let msg = format!(
                            "GPU hardware health decode ({}) did not engage hardware acceleration (CPU fallback refused by policy)",
                            hw.hwaccel
                        );
                        let _ = log_tx.send(format!("[helm] {msg}"));
                        return Err(HealthCheckError::Operational(msg).into());
                    }
                    let _ = log_tx.send(format!(
                        "[helm] Thorough health check (GPU {} requested; software decoder used) passed with zero decode errors",
                        hw.hwaccel
                    ));
                    return Ok(HealthCheckOutcome {
                        quick_ran,
                        quick_engine,
                        thorough_ran: true,
                        decode_path: HealthDecodePath::GpuSoftwareFallback(hw.backend),
                        hw_resolution: Some(hw.clone()),
                        selected_decoder: telemetry.selected_decoder,
                        hw_decode_confirmed: false,
                        commands,
                    });
                }
                let dec_note = telemetry
                    .selected_decoder
                    .as_deref()
                    .map(|d| format!("; decoder: {d}"))
                    .unwrap_or_default();
                let confirm_note = if telemetry.hw_decode_confirmed {
                    "; hardware decode confirmed"
                } else {
                    ""
                };
                let _ = log_tx.send(format!(
                    "[helm] Thorough health check (GPU {}{dec_note}{confirm_note}) passed with zero decode errors",
                    hw.hwaccel
                ));
                return Ok(HealthCheckOutcome {
                    quick_ran,
                    quick_engine,
                    thorough_ran: true,
                    decode_path: HealthDecodePath::GpuHardware(hw.backend),
                    hw_resolution: Some(hw.clone()),
                    selected_decoder: telemetry.selected_decoder,
                    hw_decode_confirmed: telemetry.hw_decode_confirmed,
                    commands,
                });
            }
            Err(err) if is_health_check_cancelled(&err) => {
                return Err(err);
            }
            Err(err) => {
                if !policy.gpu_fallback_to_cpu {
                    let msg = format!(
                        "GPU health decode ({}) failed and CPU fallback is disabled by policy: {err}",
                        hw.hwaccel
                    );
                    let _ = log_tx.send(format!("[helm] {msg}"));
                    return Err(HealthCheckError::Operational(msg).into());
                }
                let _ = log_tx.send(format!(
                    "[helm] GPU health decode ({}) failed ({err}); falling back to CPU thorough decode",
                    hw.hwaccel
                ));
                let (cpu_cmd, _) = run_thorough_decode_pass(
                    input,
                    &opts.ffmpeg_bin,
                    None,
                    &opts.node_config,
                    opts.duration_secs,
                    progress_tx,
                    log_tx.clone(),
                    cancel_rx,
                )
                .await?;
                commands.push(cpu_cmd);
                let _ = log_tx.send(
                    "[helm] Thorough health check (CPU fallback) passed with zero decode errors"
                        .to_string(),
                );
                return Ok(HealthCheckOutcome {
                    quick_ran,
                    quick_engine,
                    thorough_ran: true,
                    decode_path: HealthDecodePath::GpuFallbackToCpu(hw.backend),
                    hw_resolution: Some(hw.clone()),
                    selected_decoder: None,
                    hw_decode_confirmed: false,
                    commands,
                });
            }
        }
    }

    // CPU thorough decode pass
    let (cpu_cmd, telemetry) = run_thorough_decode_pass(
        input,
        &opts.ffmpeg_bin,
        None,
        &opts.node_config,
        opts.duration_secs,
        progress_tx,
        log_tx.clone(),
        cancel_rx,
    )
    .await?;
    commands.push(cpu_cmd);
    let _ = log_tx
        .send("[helm] Thorough health check (CPU) passed with zero decode errors".to_string());
    Ok(HealthCheckOutcome {
        quick_ran,
        quick_engine,
        thorough_ran: true,
        decode_path: HealthDecodePath::Cpu,
        hw_resolution: None,
        selected_decoder: telemetry.selected_decoder,
        hw_decode_confirmed: false,
        commands,
    })
}

async fn run_ffprobe_validation(
    input: &Path,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<crate::probe::MediaProbeSummary> {
    let probed = probe_file(input).await;
    if *cancel_rx.borrow() {
        return Err(HealthCheckError::Cancelled.into());
    }
    let probe = match probed {
        Ok(p) => p,
        Err(err) => {
            let msg = err.to_string();
            if err.is::<crate::probe::InvalidMediaData>() {
                return Err(HealthCheckError::Corrupted(msg).into());
            }
            return Err(HealthCheckError::Operational(msg).into());
        }
    };
    if probe.video_codec.is_none() && probe.audio_codecs.is_empty() {
        // Missing codec metadata is not evidence of corruption. In particular,
        // never auto-quarantine a multi-video file with an unidentified primary.
        if probe.raw_json["streams"].as_array().is_some_and(|streams| {
            streams.iter().any(|s| {
                matches!(s["codec_type"].as_str(), Some("video" | "audio"))
                    && s["disposition"]["attached_pic"] != 1
            })
        }) {
            return Err(HealthCheckError::Operational(
                "Media streams found, but the primary codec could not be identified".into(),
            )
            .into());
        }
        return Err(HealthCheckError::Corrupted(
            "No playable video or audio streams found".to_string(),
        )
        .into());
    }
    Ok(probe)
}

async fn run_handbrake_quick_scan(
    input: &Path,
    handbrake_bin: &str,
    log_tx: mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<String> {
    let args = build_handbrake_quick_scan_args(input);
    let preview = format!("{handbrake_bin} {}", shell_join(&args));
    let _ = log_tx.send(format!("$ {preview}"));

    let mut child = crate::process_priority::media_command(handbrake_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            anyhow::Error::from(HealthCheckError::Operational(format!(
                "failed to spawn {handbrake_bin} for quick health scan: {e}"
            )))
        })?;

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let log_out = log_tx.clone();
    let stdout_task = tokio::spawn(async move {
        let mut lines = Vec::new();
        let mut reader = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if lines.len() < 200 || trimmed.contains("scan thread found ") {
                    lines.push(trimmed.to_string());
                }
                if trimmed.contains("title")
                    || trimmed.contains("ERROR")
                    || trimmed.contains("error")
                {
                    let _ = log_out.send(format!("[handbrake] {trimmed}"));
                }
            }
        }
        lines
    });

    let log_err = log_tx.clone();
    let stderr_task = tokio::spawn(async move {
        let mut lines = Vec::new();
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if lines.len() < 200 || trimmed.contains("scan thread found ") {
                    lines.push(trimmed.to_string());
                }
                if trimmed.contains("scan thread")
                    || trimmed.contains("title")
                    || trimmed.contains("ERROR")
                    || trimmed.contains("open failed")
                    || trimmed.contains("unrecognized")
                {
                    let _ = log_err.send(format!("[handbrake] {trimmed}"));
                }
            }
        }
        lines
    });

    let status = tokio::select! {
        res = child.wait() => res.map_err(|e| {
            anyhow::Error::from(HealthCheckError::Operational(format!("wait on {handbrake_bin} failed: {e}")))
        })?,
        _ = wait_for_cancel(&mut cancel_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(HealthCheckError::Cancelled.into());
        }
    };

    let mut combined = stdout_task.await.unwrap_or_default();
    combined.extend(stderr_task.await.unwrap_or_default());
    let combined_text = combined.join("\n");
    let still_readable = tokio::fs::File::open(input).await.is_ok();

    if let Err(err) = classify_handbrake_scan_output(status.code(), &combined_text, still_readable)
    {
        // Unsupported formats and audio-only files can produce zero titles.
        // Only an independent media error may authorize automatic quarantine.
        if still_readable
            && status.success()
            && combined_text.contains("scan thread found 0 valid title")
        {
            run_ffprobe_validation(input, &cancel_rx).await?;
        }
        return Err(err.into());
    }
    Ok(preview)
}

#[allow(clippy::too_many_arguments)]
async fn run_thorough_decode_pass(
    input: &Path,
    ffmpeg_bin: &str,
    hw_resolution: Option<&HealthHwResolution>,
    node_cfg: &NodeHealthCheckConfig,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<(String, HwDecodeTelemetry)> {
    let args = build_thorough_decode_args(input, hw_resolution, node_cfg);
    let preview = format!("{ffmpeg_bin} {}", shell_join(&args));
    let _ = log_tx.send(format!("$ {preview}"));

    let mut child = crate::process_priority::media_command(ffmpeg_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            anyhow::Error::from(HealthCheckError::Operational(format!(
                "failed to spawn {ffmpeg_bin} for thorough health check: {e}"
            )))
        })?;

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let verbose_mode = hw_resolution.is_some();
    let backend = hw_resolution.map(|h| h.backend);
    let log_tx_err = log_tx.clone();
    let stderr_task = tokio::spawn(async move {
        let mut errors = Vec::new();
        let mut telemetry = HwDecodeTelemetry::default();
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(hw_backend) = backend {
                if telemetry.selected_decoder.is_none() {
                    if let Some(dec) = parse_selected_decoder(trimmed) {
                        telemetry.selected_decoder = Some(dec);
                    }
                }
                if line_confirms_hw_decode(trimmed, hw_backend) {
                    telemetry.hw_decode_confirmed = true;
                    if telemetry.diagnostic_lines.len() < 8 {
                        telemetry.diagnostic_lines.push(trimmed.to_string());
                    }
                    let _ = log_tx_err.send(format!("[hwaccel] {trimmed}"));
                } else if trimmed.contains("Selecting decoder '") {
                    if telemetry.diagnostic_lines.len() < 8 {
                        telemetry.diagnostic_lines.push(trimmed.to_string());
                    }
                    let _ = log_tx_err.send(format!("[hwaccel] {trimmed}"));
                }
            }
            if is_ffmpeg_error_line(trimmed, verbose_mode) {
                let _ = log_tx_err.send(format!("[decode error] {trimmed}"));
                if errors.len() < 10 {
                    errors.push(trimmed.to_string());
                }
            }
        }
        (errors, telemetry)
    });

    let step_label = match hw_resolution {
        Some(hw) => format!("Health check (GPU {} decode)", hw.hwaccel),
        None => "Health check (full decode)".to_string(),
    };
    let stdout_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout).lines();
        let mut state = FfmpegProgressState::default();
        while let Ok(Some(line)) = reader.next_line().await {
            if let Some(p) = state.feed_line(&line, duration_secs, &step_label) {
                let _ = progress_tx.send(p);
            }
        }
    });

    let status = tokio::select! {
        res = child.wait() => res.map_err(|e| {
            anyhow::Error::from(HealthCheckError::Operational(format!("wait on {ffmpeg_bin} failed: {e}")))
        })?,
        _ = wait_for_cancel(&mut cancel_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(HealthCheckError::Cancelled.into());
        }
    };

    let _ = stdout_task.await;
    let (errors, telemetry) = stderr_task.await.unwrap_or_default();

    if !status.success() || !errors.is_empty() {
        let summary = if errors.is_empty() {
            format!("{ffmpeg_bin} exited with {}", status.code().unwrap_or(-1))
        } else {
            errors.join(" | ")
        };
        if status.code().is_none()
            || !has_decode_corruption(&summary)
            || tokio::fs::File::open(input).await.is_err()
        {
            return Err(HealthCheckError::Operational(format!(
                "Could not complete health check: {summary}"
            ))
            .into());
        }
        return Err(HealthCheckError::Corrupted(format!("Health check failed: {summary}")).into());
    }

    Ok((preview, telemetry))
}

/// Legacy entrypoint preserved for existing callers.
pub async fn run_health_check(
    input: &Path,
    mode: HealthCheckMode,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    run_health_check_with_hwaccel(
        input,
        mode,
        None,
        duration_secs,
        progress_tx,
        log_tx,
        cancel_rx,
    )
    .await
}

/// Legacy entrypoint with optional `-hwaccel` backend string preserved for existing callers.
pub async fn run_health_check_with_hwaccel(
    input: &Path,
    mode: HealthCheckMode,
    hwaccel: Option<&str>,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    let hw_resolution = hwaccel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| {
            let backend = HealthHwBackend::from_str_strict(s).ok()?;
            let hw = backend.as_ffmpeg_hwaccel()?;
            Some(HealthHwResolution {
                backend,
                hwaccel: hw,
                vaapi_device: if backend == HealthHwBackend::Vaapi {
                    Some(resolve_vaapi_device(
                        &NodeCapabilities::default(),
                        &NodeHealthCheckConfig::default(),
                    ))
                } else {
                    None
                },
                source: HealthHwSource::NodeOverride,
            })
        });
    let policy = HealthCheckPolicy::from_legacy(mode, hw_resolution.is_some());
    let opts = HealthCheckRunOptions {
        policy,
        node_config: NodeHealthCheckConfig::default(),
        use_gpu: hw_resolution.is_some(),
        hw_resolution,
        duration_secs,
        ..Default::default()
    };
    run_health_check_with_options(input, opts, progress_tx, log_tx, cancel_rx)
        .await
        .map(|_| ())
}

async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

fn shell_quote(s: &str) -> String {
    if s.contains(' ') || s.contains('"') || s.contains('\'') {
        format!("\"{}\"", s.replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_hardware_decoders_and_gpu_discovery_fallback() {
        // Verified encoder capability selection
        for (enc, expected) in [
            ("h264_nvenc", HealthHwBackend::Cuda),
            ("hevc_qsv", HealthHwBackend::Qsv),
            ("h264_vaapi", HealthHwBackend::Vaapi),
            ("hevc_videotoolbox", HealthHwBackend::Videotoolbox),
            ("h264_amf", HealthHwBackend::D3d11va),
            ("hevc_rkmpp", HealthHwBackend::Rkmpp),
        ] {
            let caps = NodeCapabilities {
                hw_encoders: vec![enc.into()],
                ..Default::default()
            };
            let res = resolve_health_hw_decoder(&caps, &NodeHealthCheckConfig::default())
                .unwrap_or_else(|| panic!("expected backend for {enc}"));
            assert_eq!(res.backend, expected);
            assert_eq!(res.source, HealthHwSource::VerifiedEncoder);
            if expected == HealthHwBackend::Vaapi {
                assert_eq!(res.vaapi_device.as_deref(), Some("/dev/dri/renderD128"));
            }
        }

        // NVIDIA discovery via nvidia-smi when encoder probing failed
        let nvidia_only_caps = NodeCapabilities {
            hw_encoders: vec![],
            gpus: vec!["NVIDIA GeForce RTX 2070".into()],
            ..Default::default()
        };
        let res = resolve_health_hw_decoder(&nvidia_only_caps, &NodeHealthCheckConfig::default())
            .expect("NVIDIA GPU discovery fallback should resolve CUDA");
        assert_eq!(res.backend, HealthHwBackend::Cuda);
        assert_eq!(res.hwaccel, "cuda");
        assert_eq!(res.source, HealthHwSource::GpuDiscovery);

        // Rockchip RKMPP via GPU discovery fallback
        let rkmpp_caps = NodeCapabilities {
            hw_encoders: vec![],
            gpus: vec!["Rockchip RKMPP (/dev/mpp_service)".into()],
            ..Default::default()
        };
        let res = resolve_health_hw_decoder(&rkmpp_caps, &NodeHealthCheckConfig::default())
            .expect("Rockchip RKMPP discovery should resolve rkmpp");
        assert_eq!(res.backend, HealthHwBackend::Rkmpp);
        assert_eq!(res.hwaccel, "rkmpp");
        assert_eq!(res.source, HealthHwSource::GpuDiscovery);

        // VAAPI explicit render device from discovered GPU label and node override
        let vaapi_caps = NodeCapabilities {
            hw_encoders: vec!["h264_vaapi".into()],
            gpus: vec!["DRM/VAAPI Render Device (/dev/dri/renderD129)".into()],
            ..Default::default()
        };
        let res_disc =
            resolve_health_hw_decoder(&vaapi_caps, &NodeHealthCheckConfig::default()).unwrap();
        assert_eq!(
            res_disc.vaapi_device.as_deref(),
            Some("/dev/dri/renderD129")
        );

        let res_override = resolve_health_hw_decoder(
            &vaapi_caps,
            &NodeHealthCheckConfig {
                vaapi_device: Some("/dev/dri/renderD130".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            res_override.vaapi_device.as_deref(),
            Some("/dev/dri/renderD130")
        );
    }

    #[test]
    fn builds_distinct_cpu_and_gpu_thorough_input_output_options() {
        let cfg = NodeHealthCheckConfig {
            cpu_input_args: vec!["-err_detect".into(), "aggressive".into()],
            cpu_output_args: vec!["-map".into(), "0:v:0".into()],
            gpu_input_args: vec!["-extra_hw_frames".into(), "4".into()],
            gpu_output_args: vec!["-an".into()],
            vaapi_device: Some("/dev/dri/renderD129".into()),
            hwaccel_backend: HealthHwBackend::Auto,
        };

        // CPU pass gets ONLY CPU input/output args
        let cpu_args = build_thorough_decode_args(Path::new("/media/clip.mkv"), None, &cfg);
        let i_idx = cpu_args.iter().position(|a| a == "-i").unwrap();
        let err_idx = cpu_args.iter().position(|a| a == "-err_detect").unwrap();
        let map_idx = cpu_args.iter().position(|a| a == "-map").unwrap();
        let f_idx = cpu_args.iter().position(|a| a == "-f").unwrap();
        assert!(
            err_idx < i_idx,
            "CPU input option must precede -i: {cpu_args:?}"
        );
        assert!(
            map_idx > i_idx && map_idx < f_idx,
            "CPU output option must follow -i and precede -f null: {cpu_args:?}"
        );
        assert!(!cpu_args.contains(&"-extra_hw_frames".to_string()));
        assert!(!cpu_args.contains(&"-an".to_string()));
        assert!(!cpu_args.contains(&"-hwaccel".to_string()));

        // GPU VAAPI pass gets ONLY GPU input/output args + explicit render device
        let vaapi_res = HealthHwResolution {
            backend: HealthHwBackend::Vaapi,
            hwaccel: "vaapi",
            vaapi_device: Some("/dev/dri/renderD129".into()),
            source: HealthHwSource::VerifiedEncoder,
        };
        let gpu_args =
            build_thorough_decode_args(Path::new("/media/clip.mkv"), Some(&vaapi_res), &cfg);
        let gi_idx = gpu_args.iter().position(|a| a == "-i").unwrap();
        let extra_idx = gpu_args
            .iter()
            .position(|a| a == "-extra_hw_frames")
            .unwrap();
        let an_idx = gpu_args.iter().position(|a| a == "-an").unwrap();
        let gf_idx = gpu_args.iter().position(|a| a == "-f").unwrap();
        let dev_idx = gpu_args
            .iter()
            .position(|a| a == "-hwaccel_device")
            .unwrap();
        assert_eq!(gpu_args[dev_idx + 1], "/dev/dri/renderD129");
        assert!(
            extra_idx < gi_idx,
            "GPU input option must precede -i: {gpu_args:?}"
        );
        assert!(
            an_idx > gi_idx && an_idx < gf_idx,
            "GPU output option must follow -i and precede -f null: {gpu_args:?}"
        );
        assert!(!gpu_args.contains(&"-err_detect".to_string()));
        assert!(!gpu_args.contains(&"-map".to_string()));
    }

    #[test]
    fn classifies_handbrake_scan_outcomes_and_decode_errors() {
        assert!(classify_handbrake_scan_output(
            Some(0),
            "libhb: scan thread found 1 valid title(s)\n+ title 1:",
            true
        )
        .is_ok());

        let corrupt = classify_handbrake_scan_output(
            Some(0),
            "libhb: scan thread found 0 valid title(s)\nNo title found.",
            true,
        )
        .unwrap_err();
        assert!(matches!(corrupt, HealthCheckError::Operational(_)));

        let op = classify_handbrake_scan_output(Some(1), "open failed: Input/output error", false)
            .unwrap_err();
        assert!(matches!(op, HealthCheckError::Operational(_)));

        assert!(has_decode_corruption(
            "Element at 0x1493f ending at 0x467d exceeds containing master element"
        ));
        assert!(has_decode_corruption("Invalid NAL unit size (-123 > 2276)"));
        assert!(!has_decode_corruption(
            "Failed to initialise VAAPI connection: -1"
        ));
        assert!(!has_decode_corruption("Bit depth 10 is not supported."));
    }

    #[test]
    fn detects_hardware_decode_confirmation_vs_silent_software_fallback() {
        assert!(line_confirms_hw_decode(
            "[h264 @ 0x1] [verbose] NVDEC capabilities:",
            HealthHwBackend::Cuda
        ));
        assert!(line_confirms_hw_decode(
            "[h264 @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: cuda",
            HealthHwBackend::Cuda
        ));
        assert!(!line_confirms_hw_decode(
            "[verbose] Selecting decoder 'h264' because of requested hwaccel method cuda",
            HealthHwBackend::Cuda
        ));
        assert!(!line_confirms_hw_decode(
            "[h264 @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: yuv420p10le",
            HealthHwBackend::Cuda
        ));
        assert!(line_confirms_hw_decode(
            "[hevc @ 0x1] [verbose] Reinit context to 1920x1080, pix_fmt: vaapi",
            HealthHwBackend::Vaapi
        ));
        assert!(!line_confirms_hw_decode(
            "[AVHWDeviceContext @ 0x1] Failed to initialise VAAPI connection: -1",
            HealthHwBackend::Vaapi
        ));
        assert!(line_confirms_hw_decode(
            "[h264_rkmpp @ 0x1] [verbose] Reinit context to 1920x1080, pix_fmt: drm_prime",
            HealthHwBackend::Rkmpp
        ));
    }
}
