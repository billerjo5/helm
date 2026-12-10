use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Result};
use helm_core::{
    FlowGraph, FlowNode, FlowSimulationResult, HealthCheckMode, HwAccelPreference, Library,
    MediaEngine, MediaFile, NodeCapabilities, PluginRecord, QualityMetricsSummary, SimulatedStep,
    TranscodeProfile,
};
use helm_media::{
    build_ffmpeg_command_with_tracks, build_transcode_command, is_missing_compat_track,
    measure_video_quality, normalize_subtitle_codec, parse_language_list, parse_track_inventory,
    probe_file, run_health_check, run_transcode, verify_output_file, AudioTrackFilterConfig,
    CompatPlacement, CompatTrackMode, MediaProbeSummary, MetadataCleanupConfig,
    QualityMeasureOptions, RunProgress, SamplingMode, SubtitleDefaultMode,
    SubtitleTrackFilterConfig, TrackInventory, TrackProcessingPlan,
};
use regex::RegexBuilder;
use serde_json::json;
use tokio::fs;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::catalog::{parse_hw_pref, validate_flow_graph};
use crate::plugins::{run_external_plugin, PluginExecutionInput, PluginFileContext};

const MAX_FLOW_STEPS: usize = 200;

#[derive(Debug, Clone)]
struct FfmpegBuilderState {
    container: String,
    hw_accel: HwAccelPreference,
    codec: String,
    quality: u8,
    preset: String,
    max_height: i64,
    audio_mode: String,
    strip_subtitles: bool,
    extra_args: Vec<String>,
    track_plan: TrackProcessingPlan,
}

impl Default for FfmpegBuilderState {
    fn default() -> Self {
        Self {
            container: "mkv".to_string(),
            hw_accel: HwAccelPreference::Auto,
            codec: "hevc".to_string(),
            quality: 24,
            preset: "medium".to_string(),
            max_height: 0,
            audio_mode: "copy".to_string(),
            strip_subtitles: false,
            extra_args: Vec::new(),
            track_plan: TrackProcessingPlan::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterComplexKind {
    None,
    AudioOnly,
    VideoOrUnknown,
}

fn is_explicit_audio_stream_pad(pad: &str) -> bool {
    let clean = pad.trim().trim_end_matches('?');
    let parts: Vec<&str> = clean.split(':').collect();
    match parts.as_slice() {
        [idx, "a"] => !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit()),
        [idx, "a", sub] => {
            !idx.is_empty()
                && idx.chars().all(|c| c.is_ascii_digit())
                && !sub.is_empty()
                && sub.chars().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

fn is_audio_to_video_filter(filter_name: &str) -> bool {
    matches!(
        filter_name.to_ascii_lowercase().as_str(),
        "abitscope"
            | "adrawgraph"
            | "agraphmonitor"
            | "ahistogram"
            | "aphasemeter"
            | "avectorscope"
            | "showcqt"
            | "showcwt"
            | "showfreqs"
            | "showspatial"
            | "showspectrum"
            | "showspectrumpic"
            | "showvolume"
            | "showwaves"
            | "showwavespic"
    )
}

/// Returns `true` only when `raw` is a syntactically explicit audio-only FFmpeg filtergraph:
/// every semicolon-separated chain consumes only explicit audio stream specifiers (`[0:a]`,
/// `[0:a:0]`) or pads produced by prior audio-only chains, and no filter converts audio to video.
fn is_audio_only_filtergraph(raw: &str) -> bool {
    let graph = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if graph.is_empty() {
        return false;
    }

    let mut known_audio_pads: std::collections::HashSet<String> = std::collections::HashSet::new();

    for chain_raw in graph.split(';') {
        let mut s = chain_raw.trim();
        if s.is_empty() {
            return false;
        }

        let mut input_count = 0usize;
        while s.starts_with('[') {
            let Some(end) = s.find(']') else {
                return false;
            };
            let pad = s[1..end].trim();
            if pad.is_empty() {
                return false;
            }
            if !is_explicit_audio_stream_pad(pad) && !known_audio_pads.contains(pad) {
                return false;
            }
            input_count += 1;
            s = s[end + 1..].trim_start();
        }
        if input_count == 0 {
            return false;
        }

        let mut output_pads: Vec<String> = Vec::new();
        while s.ends_with(']') {
            let Some(start) = s.rfind('[') else {
                return false;
            };
            let pad = s[start + 1..s.len() - 1].trim();
            if pad.is_empty() || pad.contains(':') {
                return false;
            }
            output_pads.push(pad.to_string());
            s = s[..start].trim_end();
        }

        if s.is_empty() || s.contains('[') || s.contains(']') {
            return false;
        }

        for filt in s.split(',') {
            let f = filt.trim();
            if f.is_empty() {
                return false;
            }
            let name = f.split(['=', '@']).next().unwrap_or("").trim();
            if name.is_empty() || is_audio_to_video_filter(name) {
                return false;
            }
        }

        for pad in output_pads {
            known_audio_pads.insert(pad);
        }
    }

    true
}

impl FfmpegBuilderState {
    fn has_custom_video_scale(&self) -> bool {
        self.extra_args.iter().any(|a| {
            matches!(a.as_str(), "-vf" | "-filter:v" | "-s")
                || a.starts_with("-filter:v:")
                || a.starts_with("-s:")
        })
    }

    fn filter_complex_kind(&self) -> FilterComplexKind {
        let mut found = false;
        let mut i = 0;
        while i < self.extra_args.len() {
            let arg = self.extra_args[i].as_str();
            if arg == "-filter_complex_script" {
                return FilterComplexKind::VideoOrUnknown;
            }
            if arg == "-filter_complex" || arg == "-lavfi" {
                found = true;
                let Some(val) = self.extra_args.get(i + 1) else {
                    return FilterComplexKind::VideoOrUnknown;
                };
                if !is_audio_only_filtergraph(val) {
                    return FilterComplexKind::VideoOrUnknown;
                }
                i += 2;
                continue;
            }
            i += 1;
        }
        if found {
            FilterComplexKind::AudioOnly
        } else {
            FilterComplexKind::None
        }
    }

    fn has_custom_video_codec(&self) -> bool {
        self.extra_args.iter().any(|a| {
            matches!(a.as_str(), "-c:v" | "-vcodec" | "-codec:v" | "-vn")
                || a.starts_with("-c:v:")
                || a.starts_with("-codec:v:")
        })
    }

    fn has_custom_hdr_args(&self) -> bool {
        self.extra_args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-pix_fmt" | "-color_trc" | "-color_primaries" | "-colorspace"
            ) || a.starts_with("-pix_fmt:")
        })
    }

    fn has_custom_audio_args(&self) -> bool {
        self.extra_args.iter().any(|a| {
            matches!(a.as_str(), "-c:a" | "-acodec" | "-codec:a" | "-an" | "-map")
                || a.starts_with("-c:a:")
                || a.starts_with("-codec:a:")
        })
    }

    fn to_profile(
        &self,
        source_height: Option<i64>,
        duration_tol_pct: f64,
    ) -> Result<TranscodeProfile> {
        if self.track_plan.is_active() && self.extra_args.iter().any(|a| a == "-map") {
            return Err(anyhow!(
                "Cannot combine FFmpeg Track Filter blocks with custom -map arguments in FFmpeg Extra Output Args"
            ));
        }
        let mut extra = self.extra_args.clone();
        if !self.codec.eq_ignore_ascii_case("copy") && self.max_height > 0 {
            if self.filter_complex_kind() == FilterComplexKind::VideoOrUnknown {
                return Err(anyhow!(
                    "Cannot combine maxHeight ({}p) with a video or script -filter_complex graph; set maxHeight to 0 and include scaling in -filter_complex",
                    self.max_height
                ));
            }
            if source_height.is_some_and(|h| h > self.max_height) {
                // Only inject -vf scale when user hasn't already provided a simple video filter/scale arg
                // (audio-only -filter_complex graphs safely keep -vf scaling)
                if !self.has_custom_video_scale() {
                    extra.push("-vf".to_string());
                    extra.push(format!("scale=-2:{}", self.max_height));
                }
            }
        }
        Ok(TranscodeProfile {
            enabled: true,
            engine: MediaEngine::Ffmpeg,
            target_codec: self.codec.clone(),
            target_container: self.container.clone(),
            hw_accel: self.hw_accel,
            quality: self.quality,
            preset: self.preset.clone(),
            audio_mode: self.audio_mode.clone(),
            strip_subtitles: self.strip_subtitles,
            skip_if_already_target_codec: false,
            reject_if_larger: false, // Handled explicitly by compare_output_size block in flows
            duration_tolerance_pct: duration_tol_pct,
            extra_args: extra,
            handbrake_preset: None,
            mkv_keep_languages: vec![],
        })
    }
}

#[derive(Debug, Clone)]
struct WorkingState {
    path: PathBuf,
    is_modified: bool,
    extension: String,
    size_bytes: i64,
    original_size_bytes: i64,
    video_codec: Option<String>,
    video_width: Option<i64>,
    video_height: Option<i64>,
    video_bit_depth: Option<i64>,
    hdr_format: Option<String>,
    audio_codecs: Vec<String>,
    subtitle_codecs: Vec<String>,
    duration_secs: Option<f64>,
    bitrate_bps: Option<i64>,
    current_probe_json: Option<serde_json::Value>,
    latest_probe: Option<MediaProbeSummary>,
    last_command: Option<String>,
    quality_metrics: Option<QualityMetricsSummary>,
}

impl WorkingState {
    fn from_media_file(file: &MediaFile, current_size: i64) -> Self {
        Self {
            path: PathBuf::from(&file.abs_path),
            is_modified: false,
            extension: file.extension.to_lowercase(),
            size_bytes: current_size,
            original_size_bytes: current_size,
            video_codec: file.video_codec.clone(),
            video_width: file.video_width,
            video_height: file.video_height,
            video_bit_depth: file.video_bit_depth,
            hdr_format: file.hdr_format.clone(),
            audio_codecs: file.audio_codecs.clone(),
            subtitle_codecs: file.subtitle_codecs.clone(),
            duration_secs: file.duration_secs,
            bitrate_bps: file.bitrate_bps,
            current_probe_json: file.probe_json.clone(),
            latest_probe: None,
            last_command: None,
            quality_metrics: None,
        }
    }

    fn apply_verified(&mut self, path: PathBuf, ext: &str, size_bytes: i64, probe: MediaProbeSummary) {
        self.path = path;
        self.is_modified = true;
        self.extension = ext.to_lowercase();
        self.size_bytes = size_bytes;
        self.video_codec = probe.video_codec.clone();
        self.video_width = probe.video_width;
        self.video_height = probe.video_height;
        self.video_bit_depth = probe.video_bit_depth;
        self.hdr_format = probe.hdr_format.clone();
        self.audio_codecs = probe.audio_codecs.clone();
        self.subtitle_codecs = probe.subtitle_codecs.clone();
        self.duration_secs = probe.duration_secs;
        self.bitrate_bps = probe.bitrate_bps;
        self.current_probe_json = Some(probe.raw_json.clone());
        self.latest_probe = Some(probe);
        // Any subsequent encode/remux invalidates previously measured quality metrics.
        self.quality_metrics = None;
    }

    fn track_inventory(&self) -> Option<TrackInventory> {
        self.latest_probe
            .as_ref()
            .map(|p| parse_track_inventory(&p.raw_json))
            .or_else(|| self.current_probe_json.as_ref().map(parse_track_inventory))
    }
}

#[derive(Debug, Clone)]
pub struct PendingWebhook {
    pub url: String,
    pub event_name: String,
}

#[derive(Debug, Clone)]
pub struct PendingIntegration {
    pub target: String,
    pub event_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct FlowRuntimeContext {
    pub plugins_dir: Option<PathBuf>,
    pub plugins: HashMap<String, PluginRecord>,
}

#[derive(Debug)]
pub enum FlowExecutionOutcome {
    Replace {
        cache_file: PathBuf,
        target_container: String,
        size_bytes: i64,
        probe: MediaProbeSummary,
        last_command: Option<String>,
        quality_metrics: Option<QualityMetricsSummary>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    Stage {
        cache_file: PathBuf,
        target_container: String,
        size_bytes: i64,
        probe: MediaProbeSummary,
        last_command: Option<String>,
        quality_metrics: Option<QualityMetricsSummary>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    Skip {
        reason: String,
        quality_metrics: Option<QualityMetricsSummary>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    Fail {
        message: String,
        quality_metrics: Option<QualityMetricsSummary>,
    },
}

fn cfg_str<'a>(node: &'a FlowNode, key: &str, default: &'a str) -> &'a str {
    node.config
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(default)
}

fn cfg_f64(node: &FlowNode, key: &str, default: f64) -> f64 {
    node.config
        .get(key)
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(default)
}

fn cfg_bool(node: &FlowNode, key: &str, default: bool) -> bool {
    node.config
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn normalize_codec(c: &str) -> &str {
    match c {
        "h265" | "hevc" | "x265" => "hevc",
        "h264" | "avc" | "x264" => "h264",
        "dca" | "dts" => "dts",
        other => other,
    }
}

fn evaluate_condition(node: &FlowNode, file: &MediaFile, st: &WorkingState) -> Result<(&'static str, String)> {
    match node.block_type.as_str() {
        "check_video_codec" => {
            let list: Vec<String> = cfg_str(node, "codecs", "hevc, av1")
                .split(',')
                .map(|s| normalize_codec(s.trim().to_lowercase().as_str()).to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let curr_raw = st.video_codec.as_deref().unwrap_or("unknown").to_lowercase();
            let curr = normalize_codec(&curr_raw);
            let matched = list.iter().any(|c| c == curr);
            Ok((
                if matched { "match" } else { "other" },
                format!(
                    "Video codec '{}' {} [{}]",
                    curr_raw,
                    if matched { "matched" } else { "did not match" },
                    list.join(", ")
                ),
            ))
        }
        "check_resolution" => {
            let op = cfg_str(node, "operator", "gte");
            let threshold = cfg_f64(node, "height", 1080.0) as i64;
            let actual = st.video_height.unwrap_or(0);
            let ok = match op {
                "gt" => actual > threshold,
                "lte" => actual <= threshold,
                "lt" => actual < threshold,
                _ => actual >= threshold,
            };
            Ok((
                if ok { "true" } else { "false" },
                format!("Video height {actual}px {op} {threshold}px -> {ok}"),
            ))
        }
        "check_hdr" => {
            let mode = cfg_str(node, "mode", "any_hdr");
            let hdr = st.hdr_format.as_deref().unwrap_or("").to_lowercase();
            let depth = st.video_bit_depth.unwrap_or(8);
            let ok = match mode {
                "dolby_vision" => hdr.contains("dolby"),
                "hdr10" => hdr.contains("hdr10"),
                "10bit_plus" => depth >= 10,
                "sdr" => hdr.is_empty(),
                _ => !hdr.is_empty(),
            };
            Ok((
                if ok { "true" } else { "false" },
                format!(
                    "HDR={:?}, bitDepth={depth} vs mode '{mode}' -> {ok}",
                    st.hdr_format.as_deref().unwrap_or("SDR")
                ),
            ))
        }
        "check_container" => {
            let list: Vec<String> = cfg_str(node, "containers", "mkv")
                .split(',')
                .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            let curr = st.extension.to_lowercase();
            let matched = list.iter().any(|c| c == &curr);
            Ok((
                if matched { "match" } else { "other" },
                format!(
                    "Container '.{curr}' {} [{}]",
                    if matched { "matched" } else { "did not match" },
                    list.join(", ")
                ),
            ))
        }
        "check_audio_codec" => {
            let list: Vec<String> = cfg_str(node, "codecs", "dts, truehd")
                .split(',')
                .map(|s| normalize_codec(s.trim().to_lowercase().as_str()).to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let matched = st.audio_codecs.iter().any(|ac| {
                let lower = ac.to_lowercase();
                let norm = normalize_codec(lower.as_str());
                list.iter().any(|t| t == norm)
            });
            Ok((
                if matched { "match" } else { "other" },
                format!(
                    "Audio streams [{}] {} [{}]",
                    st.audio_codecs.join(", "),
                    if matched { "matched" } else { "did not match" },
                    list.join(", ")
                ),
            ))
        }
        "check_file_size" => {
            let op = cfg_str(node, "operator", "gt");
            let threshold_mb = cfg_f64(node, "sizeMb", 500.0);
            let actual_mb = st.size_bytes as f64 / (1024.0 * 1024.0);
            let ok = match op {
                "lt" => actual_mb < threshold_mb,
                _ => actual_mb > threshold_mb,
            };
            Ok((
                if ok { "true" } else { "false" },
                format!("Size {actual_mb:.1} MB {op} {threshold_mb:.1} MB -> {ok}"),
            ))
        }
        "check_bitrate" => {
            let op = cfg_str(node, "operator", "gt");
            let threshold_kbps = cfg_f64(node, "bitrateKbps", 8000.0);
            let actual_kbps = st.bitrate_bps.unwrap_or(0) as f64 / 1000.0;
            let ok = match op {
                "lt" => actual_kbps < threshold_kbps,
                _ => actual_kbps > threshold_kbps,
            };
            Ok((
                if ok { "true" } else { "false" },
                format!("Bitrate {actual_kbps:.0} kbps {op} {threshold_kbps:.0} kbps -> {ok}"),
            ))
        }
        "check_path_regex" => {
            let pat = cfg_str(node, "pattern", "");
            let filename_only = cfg_bool(node, "filenameOnly", false);
            let target = if filename_only {
                &file.file_name
            } else {
                &file.relative_path
            };
            let re = RegexBuilder::new(pat)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| anyhow!("invalid regex '{pat}': {e}"))?;
            let matched = re.is_match(target);
            Ok((
                if matched { "match" } else { "other" },
                format!("Regex /{pat}/ against '{target}' -> {matched}"),
            ))
        }
        "compare_output_size" => {
            let max_pct = cfg_f64(node, "maxSizePct", 99.0);
            let min_pct = cfg_f64(node, "minSizePct", 5.0);
            let pct = if st.original_size_bytes > 0 {
                (st.size_bytes as f64 / st.original_size_bytes as f64) * 100.0
            } else {
                100.0
            };
            let ok = pct <= max_pct && pct >= min_pct;
            Ok((
                if ok { "pass" } else { "fail" },
                format!("Output is {pct:.1}% of original (allowed {min_pct:.0}%–{max_pct:.0}%) -> {ok}"),
            ))
        }
        "check_quality_metric" => {
            let metric = cfg_str(node, "metric", "vmaf_neg");
            let stat = cfg_str(node, "stat", "mean");
            let op = cfg_str(node, "operator", "gte");
            let threshold = cfg_f64(node, "threshold", 93.0);

            let Some(summary) = st.quality_metrics.as_ref() else {
                return Ok((
                    "fail",
                    format!("Quality metric '{metric}' was not measured upstream -> fail"),
                ));
            };
            let (label, stats_opt) = match metric {
                "vmaf_neg" => ("VMAF NEG", summary.vmaf_neg.as_ref()),
                "ssimulacra2" => ("SSIMULACRA2", summary.ssimulacra2.as_ref()),
                "ssim" => ("SSIM", summary.ssim.as_ref()),
                "cambi" => ("CAMBI", summary.cambi.as_ref()),
                other => return Err(anyhow!("Unsupported quality metric '{other}'")),
            };
            let Some(stats) = stats_opt else {
                return Ok((
                    "fail",
                    format!("{label} was not enabled in upstream Measure Video Quality block -> fail"),
                ));
            };
            let actual = match stat {
                "mean" => stats.mean,
                "min" => stats.min,
                "p5" => stats.p5,
                "p95" => stats.p95,
                "max" => stats.max,
                other => return Err(anyhow!("Unsupported quality stat '{other}'")),
            };
            let ok = match op {
                "gte" => actual >= threshold,
                "gt" => actual > threshold,
                "lte" => actual <= threshold,
                "lt" => actual < threshold,
                other => return Err(anyhow!("Unsupported quality operator '{other}'")),
            };
            let fmt_val = if metric == "ssim" {
                format!("{actual:.4}")
            } else {
                format!("{actual:.2}")
            };
            Ok((
                if ok { "pass" } else { "fail" },
                format!("{label} ({stat}) = {fmt_val} {op} {threshold} -> {ok}"),
            ))
        }
        "check_audio_tracks" => {
            let mode = cfg_str(node, "mode", "missing_compat_stereo");
            let threshold = cfg_f64(node, "threshold", 2.0).max(0.0);
            let langs = parse_language_list(cfg_str(node, "keepLanguages", "eng, und"));
            let inv = st.track_inventory().unwrap_or_default();

            let (matched, desc) = match mode {
                "missing_compat_stereo" => {
                    let m = is_missing_compat_track(&inv, CompatTrackMode::AacStereo, &langs);
                    (
                        m,
                        format!(
                            "Audio tracks ({}) {} stereo compatibility track",
                            inv.audio.len(),
                            if m { "missing" } else { "already have / do not need" }
                        ),
                    )
                }
                "missing_compat_51" => {
                    let m = is_missing_compat_track(&inv, CompatTrackMode::Eac351, &langs);
                    (
                        m,
                        format!(
                            "Audio tracks ({}) {} AC3/EAC3 5.1 compatibility track",
                            inv.audio.len(),
                            if m { "missing" } else { "already have / do not need" }
                        ),
                    )
                }
                "max_channels_gt" => {
                    let max_ch = inv.audio.iter().map(|a| a.channels).max().unwrap_or(0);
                    let m = (max_ch as f64) > threshold;
                    (m, format!("Max audio channels {max_ch} > {threshold:.0} -> {m}"))
                }
                "has_commentary" => {
                    let m = inv.audio.iter().any(|a| a.is_commentary || a.is_descriptive);
                    (m, format!("Audio commentary/descriptive track present -> {m}"))
                }
                "has_unwanted_language" => {
                    let m = !langs.is_empty()
                        && inv
                            .audio
                            .iter()
                            .any(|a| !langs.contains(&a.normalized_language()));
                    (
                        m,
                        format!("Audio outside keep languages [{}] -> {m}", langs.join(", ")),
                    )
                }
                "track_count_gt" => {
                    let n = inv.audio.len();
                    let m = (n as f64) > threshold;
                    (m, format!("Audio track count {n} > {threshold:.0} -> {m}"))
                }
                other => return Err(anyhow!("Unsupported check_audio_tracks mode '{other}'")),
            };
            Ok((if matched { "match" } else { "other" }, desc))
        }
        "check_subtitle_codec" => {
            let mode = cfg_str(node, "mode", "has_image_subs");
            let inv = st.track_inventory().unwrap_or_default();

            let (matched, desc) = match mode {
                "has_image_subs" => {
                    let m = inv.subtitles.iter().any(|s| s.is_image_based);
                    (m, format!("Image/bitmap subtitles (PGS/VobSub/DVB) present -> {m}"))
                }
                "has_sdh" => {
                    let m = inv.subtitles.iter().any(|s| s.is_sdh);
                    (m, format!("SDH / hearing-impaired subtitles present -> {m}"))
                }
                "has_commentary" => {
                    let m = inv.subtitles.iter().any(|s| s.is_commentary);
                    (m, format!("Commentary subtitles present -> {m}"))
                }
                "has_unwanted_language" => {
                    let langs = parse_language_list(cfg_str(node, "keepLanguages", "eng, und"));
                    let m = !langs.is_empty()
                        && inv
                            .subtitles
                            .iter()
                            .any(|s| !langs.contains(&s.normalized_language()));
                    (
                        m,
                        format!("Subtitles outside keep languages [{}] -> {m}", langs.join(", ")),
                    )
                }
                "has_codec" => {
                    let wanted: Vec<String> = cfg_str(node, "codecs", "pgs, vobsub")
                        .split(',')
                        .map(normalize_subtitle_codec)
                        .filter(|s| !s.is_empty())
                        .collect();
                    let m = inv.subtitles.iter().any(|s| {
                        let norm = normalize_subtitle_codec(&s.codec);
                        wanted.iter().any(|w| w == &norm)
                    }) || st.subtitle_codecs.iter().any(|c| {
                        let norm = normalize_subtitle_codec(c);
                        wanted.iter().any(|w| w == &norm)
                    });
                    (
                        m,
                        format!("Subtitle codecs match [{}] -> {m}", wanted.join(", ")),
                    )
                }
                "has_any" => {
                    let m = !inv.subtitles.is_empty() || !st.subtitle_codecs.is_empty();
                    (
                        m,
                        format!(
                            "Subtitle tracks present ({}) -> {m}",
                            inv.subtitles.len().max(st.subtitle_codecs.len())
                        ),
                    )
                }
                other => return Err(anyhow!("Unsupported check_subtitle_codec mode '{other}'")),
            };
            Ok((if matched { "match" } else { "other" }, desc))
        }
        other => Err(anyhow!("Not a condition block: {other}")),
    }
}

fn next_node_id<'a>(
    edges_by_src: &HashMap<(&'a str, &'a str), &'a str>,
    node_id: &'a str,
    port: &'a str,
) -> Option<&'a str> {
    edges_by_src.get(&(node_id, port)).copied()
}

fn parse_audio_track_filter_node(node: &FlowNode) -> Result<AudioTrackFilterConfig> {
    let add_compat_track =
        CompatTrackMode::from_str_strict(cfg_str(node, "addCompatTrack", "none"))
            .map_err(|e| anyhow!(e))?;
    let compat_placement =
        CompatPlacement::from_str_strict(cfg_str(node, "compatPlacement", "after_primary"))
            .map_err(|e| anyhow!(e))?;
    let remove_codecs: Vec<String> = cfg_str(node, "removeCodecs", "")
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(AudioTrackFilterConfig {
        keep_languages: parse_language_list(cfg_str(node, "keepLanguages", "eng, und")),
        fallback_keep_original: cfg_bool(node, "fallbackKeepOriginal", true),
        remove_commentary: cfg_bool(node, "removeCommentary", false),
        remove_descriptive: cfg_bool(node, "removeDescriptive", false),
        remove_codecs,
        reorder_by_language: cfg_bool(node, "reorderByLanguage", true),
        set_default_first: cfg_bool(node, "setDefaultFirst", true),
        add_compat_track,
        compat_placement,
    })
}

fn parse_subtitle_track_filter_node(node: &FlowNode) -> Result<SubtitleTrackFilterConfig> {
    let default_mode =
        SubtitleDefaultMode::from_str_strict(cfg_str(node, "defaultMode", "clear_all"))
            .map_err(|e| anyhow!(e))?;
    let convert_text_to = cfg_str(node, "convertTextTo", "copy").trim().to_lowercase();
    if !matches!(convert_text_to.as_str(), "copy" | "srt" | "mov_text") {
        return Err(anyhow!(
            "Invalid convertTextTo '{convert_text_to}' (expected 'copy', 'srt', or 'mov_text')"
        ));
    }
    Ok(SubtitleTrackFilterConfig {
        keep_languages: parse_language_list(cfg_str(node, "keepLanguages", "eng, und")),
        remove_image_subs: cfg_bool(node, "removeImageSubs", false),
        remove_sdh: cfg_bool(node, "removeSdh", false),
        remove_commentary: cfg_bool(node, "removeCommentary", false),
        keep_forced: cfg_bool(node, "keepForced", true),
        reorder_by_language: cfg_bool(node, "reorderByLanguage", true),
        default_mode,
        convert_text_to,
    })
}

fn parse_metadata_cleanup_node(node: &FlowNode) -> MetadataCleanupConfig {
    MetadataCleanupConfig {
        strip_container_title: cfg_bool(node, "stripContainerTitle", true),
        strip_all_container_meta: cfg_bool(node, "stripAllContainerMeta", false),
        strip_video_titles: cfg_bool(node, "stripVideoTitles", false),
        strip_audio_titles: cfg_bool(node, "stripAudioTitles", false),
        strip_subtitle_titles: cfg_bool(node, "stripSubtitleTitles", false),
        strip_chapters: cfg_bool(node, "stripChapters", false),
        normalize_audio_titles: cfg_bool(node, "normalizeAudioTitles", false),
    }
}

fn build_handbrake_profile(node: &FlowNode) -> TranscodeProfile {
    TranscodeProfile {
        enabled: true,
        engine: MediaEngine::Handbrake,
        target_codec: cfg_str(node, "codec", "hevc").to_string(),
        target_container: cfg_str(node, "container", "mkv").to_string(),
        hw_accel: parse_hw_pref(cfg_str(node, "hwAccel", "auto")),
        quality: cfg_f64(node, "quality", 24.0).clamp(0.0, 51.0) as u8,
        preset: String::new(),
        audio_mode: cfg_str(node, "audioMode", "copy").to_string(),
        strip_subtitles: cfg_bool(node, "stripSubtitles", false),
        skip_if_already_target_codec: false,
        reject_if_larger: false,
        duration_tolerance_pct: 5.0,
        extra_args: vec![],
        handbrake_preset: Some(cfg_str(node, "preset", "Fast 1080p30").to_string()),
        mkv_keep_languages: vec![],
    }
}

fn build_mkv_profile(node: &FlowNode) -> TranscodeProfile {
    let langs: Vec<String> = cfg_str(node, "keepLanguages", "")
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    TranscodeProfile {
        enabled: true,
        engine: MediaEngine::Mkvtoolnix,
        target_codec: "copy".to_string(),
        target_container: "mkv".to_string(),
        hw_accel: HwAccelPreference::Cpu,
        quality: 24,
        preset: String::new(),
        audio_mode: "copy".to_string(),
        strip_subtitles: cfg_bool(node, "stripSubtitles", false),
        skip_if_already_target_codec: false,
        reject_if_larger: false,
        duration_tolerance_pct: 5.0,
        extra_args: vec![],
        handbrake_preset: None,
        mkv_keep_languages: langs,
    }
}

#[derive(Debug, Default)]
struct SimUncertainty {
    video_codec: bool,
    resolution: bool,
    hdr: bool,
    audio_codecs: bool,
    track_inventory: bool,
    size: bool,
    bitrate: bool,
}

impl SimUncertainty {
    fn warning_for(&self, node: &FlowNode) -> Option<String> {
        match node.block_type.as_str() {
            "check_video_codec" if self.video_codec => Some(format!(
                "Node '{}' checks video codec after custom FFmpeg video args; actual post-encode codec is only known after real execution.",
                node.label
            )),
            "check_resolution" if self.resolution => Some(format!(
                "Node '{}' checks resolution after an encode whose output dimensions cannot be predicted (e.g., HandBrake preset or custom FFmpeg filter); preview uses the pre-encode height.",
                node.label
            )),
            "check_hdr" if self.hdr => Some(format!(
                "Node '{}' checks HDR/bit-depth after a simulated video encode; actual post-encode HDR metadata is only known after real execution.",
                node.label
            )),
            "check_audio_codec" if self.audio_codecs => Some(format!(
                "Node '{}' checks audio codecs after a step whose output audio tracks cannot be fully predicted (e.g., language filtering, HandBrake copy fallback, or custom FFmpeg args); actual tracks are only known after real execution.",
                node.label
            )),
            "check_audio_tracks" | "check_subtitle_codec" if self.track_inventory => Some(format!(
                "Node '{}' inspects detailed stream tracks after a simulated encode/remux; actual output stream inventory is only known after real execution.",
                node.label
            )),
            "check_file_size" if self.size => Some(format!(
                "Node '{}' checks file size using a simulated estimate; actual output size is only known after real execution.",
                node.label
            )),
            "compare_output_size" if self.size => Some(format!(
                "Node '{}' compares output size using a simulated estimate; actual size savings are only known after real execution.",
                node.label
            )),
            "check_bitrate" if self.bitrate => Some(format!(
                "Node '{}' checks bitrate using a simulated estimate; actual post-encode bitrate is only known after real execution.",
                node.label
            )),
            _ => None,
        }
    }
}

/// Dry-run a Flow against a MediaFile's stored ffprobe metadata without spawning external commands,
/// touching disk, or sending webhooks.
pub fn simulate_flow(
    graph: &FlowGraph,
    file: &MediaFile,
    cache_dir: &str,
    caps: &NodeCapabilities,
) -> Result<FlowSimulationResult> {
    validate_flow_graph(graph).map_err(|e| anyhow!(e))?;

    let node_map: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut edges_by_src: HashMap<(&str, &str), &str> = HashMap::new();
    for e in &graph.edges {
        edges_by_src.insert((e.source.as_str(), e.source_handle.as_str()), e.target.as_str());
    }

    let entry = graph
        .nodes
        .iter()
        .find(|n| n.block_type == "input_file")
        .ok_or_else(|| anyhow!("No input_file node"))?;

    let mut st = WorkingState::from_media_file(file, file.size_bytes);
    let mut ff = FfmpegBuilderState::default();
    let mut visited = Vec::new();
    let mut warnings = Vec::new();
    let mut uses_gpu = false;
    let mut final_outcome = "no_terminal_action".to_string();
    let mut uncertainty = SimUncertainty::default();
    let mut sim_measured_metrics: std::collections::HashSet<&'static str> =
        std::collections::HashSet::new();
    let mut sim_metrics_plugin_uncertain = false;

    let mut current_id = Some(entry.id.as_str());
    let mut steps = 0usize;

    while let Some(nid) = current_id {
        steps += 1;
        if steps > MAX_FLOW_STEPS {
            warnings.push("Simulation hit max step limit (200)".to_string());
            break;
        }
        let node = node_map[nid];
        let mut branch_taken: Option<String> = None;
        let mut cmd_preview: Option<String> = None;
        let summary: String;

        match node.block_type.as_str() {
            "input_file" => {
                summary = format!(
                    "Loaded {} ({:?} {}p, {} bytes)",
                    file.file_name,
                    file.video_codec.as_deref().unwrap_or("unknown"),
                    file.video_height.unwrap_or(0),
                    file.size_bytes
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "comment" => {
                summary = format!("Note: {}", cfg_str(node, "note", "(empty)"));
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "stop_skip" => {
                summary = format!("Skip: {}", cfg_str(node, "reason", "Skipped by flow"));
                if final_outcome == "no_terminal_action" {
                    final_outcome = "skip".to_string();
                }
                current_id = None;
            }
            "fail_flow" => {
                summary = format!("Fail: {}", cfg_str(node, "message", "Flow failed"));
                final_outcome = "fail".to_string();
                current_id = None;
            }
            "check_video_codec"
            | "check_resolution"
            | "check_hdr"
            | "check_container"
            | "check_audio_codec"
            | "check_audio_tracks"
            | "check_subtitle_codec"
            | "check_file_size"
            | "check_bitrate"
            | "check_path_regex"
            | "compare_output_size" => {
                let uncertain = if let Some(warn) = uncertainty.warning_for(node) {
                    warnings.push(warn);
                    true
                } else {
                    false
                };
                let (port, desc) = evaluate_condition(node, file, &st)?;
                summary = if uncertain {
                    if matches!(
                        node.block_type.as_str(),
                        "check_file_size" | "compare_output_size" | "check_bitrate"
                    ) {
                        format!("Estimated (dry-run): {desc}")
                    } else {
                        format!("Uncertain post-encode value (evaluated on pre-encode metadata): {desc}")
                    }
                } else {
                    desc
                };
                branch_taken = Some(port.to_string());
                current_id = next_node_id(&edges_by_src, nid, port);
            }
            "check_quality_metric" => {
                let metric = cfg_str(node, "metric", "vmaf_neg");
                let stat = cfg_str(node, "stat", "mean");
                let op = cfg_str(node, "operator", "gte");
                let threshold = cfg_f64(node, "threshold", 93.0);
                if sim_measured_metrics.contains(metric) {
                    if sim_metrics_plugin_uncertain {
                        warnings.push(format!(
                            "Node '{}' checks {} after an external plugin; if that plugin outputs a new working file, previously measured quality metrics will be invalidated and remeasurement will be required.",
                            node.label, metric
                        ));
                    } else {
                        warnings.push(format!(
                            "Node '{}' checks {} ({stat} {op} {threshold}) which requires real frame scoring (assuming 'pass' in dry-run).",
                            node.label, metric
                        ));
                    }
                    summary = format!(
                        "Would evaluate {metric} ({stat}) {op} {threshold} (assuming pass in dry-run)"
                    );
                    branch_taken = Some("pass".into());
                    current_id = next_node_id(&edges_by_src, nid, "pass");
                } else {
                    warnings.push(format!(
                        "Node '{}' checks '{}' without an upstream Measure Video Quality block enabling it.",
                        node.label, metric
                    ));
                    summary = format!("Metric '{metric}' not measured upstream -> fail");
                    branch_taken = Some("fail".into());
                    current_id = next_node_id(&edges_by_src, nid, "fail");
                }
            }
            "ffmpeg_begin" => {
                ff = FfmpegBuilderState {
                    container: cfg_str(node, "container", "mkv").to_lowercase(),
                    hw_accel: parse_hw_pref(cfg_str(node, "hwAccel", "auto")),
                    ..Default::default()
                };
                summary = format!(
                    "Initialized FFmpeg builder (container={}, hwAccel={:?})",
                    ff.container, ff.hw_accel
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_video" => {
                ff.codec = cfg_str(node, "codec", "hevc").to_string();
                ff.quality = cfg_f64(node, "quality", 24.0).clamp(0.0, 51.0) as u8;
                ff.preset = cfg_str(node, "preset", "medium").to_string();
                ff.max_height = cfg_f64(node, "maxHeight", 0.0) as i64;
                summary = format!(
                    "Video: codec={}, Q={}, preset={}{}",
                    ff.codec,
                    ff.quality,
                    ff.preset,
                    if ff.max_height > 0 {
                        format!(", maxHeight={}p", ff.max_height)
                    } else {
                        String::new()
                    }
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_audio" => {
                ff.audio_mode = cfg_str(node, "audioMode", "copy").to_string();
                summary = format!("Audio mode: {}", ff.audio_mode);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_subtitles" => {
                ff.strip_subtitles = cfg_bool(node, "stripSubtitles", false);
                summary = if ff.strip_subtitles {
                    "Subtitles: strip all".into()
                } else {
                    "Subtitles: copy".into()
                };
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_audio_tracks" => {
                let acfg = parse_audio_track_filter_node(node)?;
                let lang_desc = if acfg.keep_languages.is_empty() {
                    "all".to_string()
                } else {
                    acfg.keep_languages.join(",")
                };
                summary = format!(
                    "Audio tracks: langs=[{lang_desc}], commentary={}, compat={:?}",
                    if acfg.remove_commentary { "strip" } else { "keep" },
                    acfg.add_compat_track
                );
                ff.track_plan.audio = Some(acfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_subtitle_tracks" => {
                let scfg = parse_subtitle_track_filter_node(node)?;
                let lang_desc = if scfg.keep_languages.is_empty() {
                    "all".to_string()
                } else {
                    scfg.keep_languages.join(",")
                };
                summary = format!(
                    "Subtitles: langs=[{lang_desc}], image={}, sdh={}, default={:?}",
                    if scfg.remove_image_subs { "strip" } else { "keep" },
                    if scfg.remove_sdh { "strip" } else { "keep" },
                    scfg.default_mode
                );
                ff.track_plan.subtitles = Some(scfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_metadata" => {
                let mcfg = parse_metadata_cleanup_node(node);
                summary = format!(
                    "Metadata: containerTitle={}, allMeta={}, normAudioTitles={}",
                    if mcfg.strip_container_title { "strip" } else { "keep" },
                    if mcfg.strip_all_container_meta { "strip" } else { "keep" },
                    mcfg.normalize_audio_titles
                );
                ff.track_plan.metadata = Some(mcfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_custom_args" => {
                let raw = cfg_str(node, "args", "");
                let tokens: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
                ff.extra_args.extend(tokens.clone());
                summary = format!("Appended {} extra arg(s)", tokens.len());
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_execute" => {
                let tol = cfg_f64(node, "durationTolerancePct", 5.0);
                let built_res = ff.to_profile(st.video_height, tol).and_then(|prof| {
                    let ext = prof.target_container.trim().trim_start_matches('.');
                    let ext = if ext.is_empty() { "mkv" } else { ext }.to_string();
                    let sim_out = PathBuf::from(cache_dir).join(format!("helm-sim.{ext}"));
                    if ff.track_plan.is_active() {
                        prof.validate().map_err(|msg| anyhow!(msg))?;
                        let inv = st.track_inventory();
                        if inv.is_none() {
                            warnings.push(
                                "File has no stored ffprobe stream data; track-level FFmpeg preview fell back to default stream mapping"
                                    .to_string(),
                            );
                        }
                        let (built, notes) = build_ffmpeg_command_with_tracks(
                            &st.path,
                            &sim_out,
                            &prof,
                            caps,
                            inv.as_ref(),
                            Some(&ff.track_plan),
                        );
                        Ok((prof, ext, sim_out, built, notes))
                    } else {
                        let built = build_transcode_command(&st.path, &sim_out, &prof, caps)?;
                        Ok((prof, ext, sim_out, built, vec![]))
                    }
                });
                match built_res {
                    Ok((prof, ext, sim_out, built, notes)) => {
                        for note in notes {
                            warnings.push(note);
                        }
                        if built.uses_gpu {
                            uses_gpu = true;
                        }
                        cmd_preview = Some(built.preview.clone());
                        // Update predictable output fields and track uncertain fields so downstream
                        // conditions preview accurately or warn when real probing is required.
                        st.path = sim_out;
                        st.is_modified = true;
                        st.extension = ext.to_lowercase();
                        sim_measured_metrics.clear();
                        sim_metrics_plugin_uncertain = false;
                        uncertainty.size = true;
                        uncertainty.bitrate = true;
                        uncertainty.track_inventory = true;
                        if ff.track_plan.audio.is_some() {
                            uncertainty.audio_codecs = true;
                        }

                        let custom_vcodec = ff.has_custom_video_codec();
                        let custom_vscale = ff.has_custom_video_scale();
                        let fc_kind = ff.filter_complex_kind();
                        let has_video_fc = fc_kind == FilterComplexKind::VideoOrUnknown;
                        let has_any_fc = fc_kind != FilterComplexKind::None;
                        let custom_hdr = ff.has_custom_hdr_args();
                        let custom_audio = ff.has_custom_audio_args();
                        let is_video_copy = prof.target_codec.eq_ignore_ascii_case("copy");

                        if custom_vcodec {
                            uncertainty.video_codec = true;
                            uncertainty.resolution = true;
                            uncertainty.hdr = true;
                        } else if !is_video_copy {
                            st.video_codec = Some(prof.target_codec.to_lowercase());
                            uncertainty.video_codec = false;
                            uncertainty.hdr = true;
                            st.size_bytes = ((st.size_bytes as f64) * 0.65) as i64;
                            st.bitrate_bps = st.bitrate_bps.map(|b| ((b as f64) * 0.65) as i64);
                        }

                        if custom_vscale || has_video_fc {
                            uncertainty.resolution = true;
                            uncertainty.hdr = true;
                        } else if !is_video_copy && !custom_vcodec && ff.max_height > 0 && !uncertainty.resolution {
                            match st.video_height {
                                Some(h) if h > ff.max_height => {
                                    st.video_height = Some(ff.max_height);
                                }
                                Some(_) => {}
                                None => {
                                    uncertainty.resolution = true;
                                }
                            }
                        }

                        if custom_hdr {
                            uncertainty.hdr = true;
                        }

                        if custom_audio || has_any_fc {
                            uncertainty.audio_codecs = true;
                        } else {
                            match prof.audio_mode.as_str() {
                                "aac_stereo" | "aac_51" => {
                                    if !uncertainty.audio_codecs && !st.audio_codecs.is_empty() {
                                        st.audio_codecs = vec!["aac".to_string()];
                                    }
                                }
                                "opus" => {
                                    if !uncertainty.audio_codecs && !st.audio_codecs.is_empty() {
                                        st.audio_codecs = vec!["opus".to_string()];
                                    }
                                }
                                _ => {}
                            }
                        }

                        if prof.strip_subtitles {
                            st.subtitle_codecs.clear();
                        }
                        summary = if !is_video_copy {
                            format!(
                                "Would execute FFmpeg ({}) -> simulated size ~65%",
                                if built.uses_gpu { "GPU" } else { "CPU" }
                            )
                        } else {
                            "Would execute FFmpeg (stream copy)".to_string()
                        };
                        branch_taken = Some("success".into());
                        current_id = next_node_id(&edges_by_src, nid, "success");
                    }
                    Err(e) => {
                        summary = format!("Invalid FFmpeg config: {e}");
                        warnings.push(summary.clone());
                        branch_taken = Some("error".into());
                        current_id = next_node_id(&edges_by_src, nid, "error");
                    }
                }
            }
            "handbrake_encode" => {
                let prof = build_handbrake_profile(node);
                let ext = prof.target_container.trim().trim_start_matches('.');
                let ext = if ext.is_empty() { "mkv" } else { ext };
                let sim_out = PathBuf::from(cache_dir).join(format!("helm-sim.{ext}"));
                if caps.handbrake_version.is_none() {
                    warnings.push("HandBrakeCLI is not installed on this host".to_string());
                }
                match build_transcode_command(&st.path, &sim_out, &prof, caps) {
                    Ok(built) => {
                        if built.uses_gpu {
                            uses_gpu = true;
                        }
                        cmd_preview = Some(built.preview.clone());
                        st.path = sim_out;
                        st.is_modified = true;
                        st.extension = ext.to_lowercase();
                        sim_measured_metrics.clear();
                        sim_metrics_plugin_uncertain = false;
                        st.video_codec = Some(prof.target_codec.to_lowercase());
                        st.size_bytes = ((st.size_bytes as f64) * 0.65) as i64;
                        st.bitrate_bps = st.bitrate_bps.map(|b| ((b as f64) * 0.65) as i64);
                        uncertainty.video_codec = false;
                        // HandBrake presets (e.g. Fast 1080p30) can resize output and alter HDR/bit-depth
                        uncertainty.resolution = true;
                        uncertainty.hdr = true;
                        uncertainty.size = true;
                        uncertainty.bitrate = true;
                        uncertainty.track_inventory = true;
                        match prof.audio_mode.as_str() {
                            "aac_stereo" | "aac_51" => {
                                if !uncertainty.audio_codecs && !st.audio_codecs.is_empty() {
                                    st.audio_codecs = vec!["aac".to_string()];
                                }
                            }
                            "opus" => {
                                if !uncertainty.audio_codecs && !st.audio_codecs.is_empty() {
                                    st.audio_codecs = vec!["opus".to_string()];
                                }
                            }
                            _ => {
                                // HandBrake `-E copy` can fall back when a track codec is unsupported by target container
                                if !st.audio_codecs.is_empty() {
                                    uncertainty.audio_codecs = true;
                                }
                            }
                        }
                        if prof.strip_subtitles {
                            st.subtitle_codecs.clear();
                        }
                        summary = format!(
                            "Would execute HandBrakeCLI ({}) -> simulated size ~65%",
                            if built.uses_gpu { "GPU" } else { "CPU" }
                        );
                        branch_taken = Some("success".into());
                        current_id = next_node_id(&edges_by_src, nid, "success");
                    }
                    Err(e) => {
                        summary = format!("Invalid HandBrakeCLI config: {e}");
                        warnings.push(summary.clone());
                        branch_taken = Some("error".into());
                        current_id = next_node_id(&edges_by_src, nid, "error");
                    }
                }
            }
            "mkvtoolnix_remux" => {
                let prof = build_mkv_profile(node);
                let sim_out = PathBuf::from(cache_dir).join("helm-sim.mkv");
                if caps.mkvmerge_version.is_none() {
                    warnings.push("mkvmerge is not installed on this host".to_string());
                }
                match build_transcode_command(&st.path, &sim_out, &prof, caps) {
                    Ok(built) => {
                        cmd_preview = Some(built.preview.clone());
                        st.path = sim_out;
                        st.is_modified = true;
                        st.extension = "mkv".to_string();
                        sim_measured_metrics.clear();
                        sim_metrics_plugin_uncertain = false;
                        uncertainty.size = true;
                        uncertainty.bitrate = true;
                        uncertainty.track_inventory = true;
                        if !prof.mkv_keep_languages.is_empty() && !st.audio_codecs.is_empty() {
                            uncertainty.audio_codecs = true;
                        }
                        if prof.strip_subtitles {
                            st.subtitle_codecs.clear();
                        }
                        summary = "Would remux into MKV via mkvmerge".to_string();
                        branch_taken = Some("success".into());
                        current_id = next_node_id(&edges_by_src, nid, "success");
                    }
                    Err(e) => {
                        summary = format!("Invalid MKVToolNix config: {e}");
                        warnings.push(summary.clone());
                        branch_taken = Some("error".into());
                        current_id = next_node_id(&edges_by_src, nid, "error");
                    }
                }
            }
            "health_check" => {
                let mode = cfg_str(node, "mode", "quick");
                summary = format!("Would run '{mode}' health check (assuming healthy in dry-run)");
                branch_taken = Some("healthy".into());
                current_id = next_node_id(&edges_by_src, nid, "healthy");
            }
            "measure_quality" => {
                let vmaf_neg = cfg_bool(node, "vmafNeg", true);
                let cambi = cfg_bool(node, "cambi", true);
                let ssim = cfg_bool(node, "ssim", true);
                let ssim2 = cfg_bool(node, "ssimulacra2", false);
                let mode = cfg_str(node, "samplingMode", "segments");

                if !st.is_modified {
                    warnings.push(
                        "Measure Video Quality reached before any encode/remux block produced a working file"
                            .into(),
                    );
                }
                if (vmaf_neg || cambi) && caps.vmaf_version.is_none() {
                    warnings.push(
                        "Standalone `vmaf` binary is not installed on this host (required for VMAF NEG / CAMBI)"
                            .into(),
                    );
                }
                sim_measured_metrics.clear();
                sim_metrics_plugin_uncertain = false;
                let mut names = Vec::new();
                if vmaf_neg {
                    sim_measured_metrics.insert("vmaf_neg");
                    names.push("VMAF NEG");
                }
                if cambi {
                    sim_measured_metrics.insert("cambi");
                    names.push("CAMBI");
                }
                if ssim {
                    sim_measured_metrics.insert("ssim");
                    names.push("SSIM");
                }
                if ssim2 {
                    sim_measured_metrics.insert("ssimulacra2");
                    names.push("SSIMULACRA2");
                }
                summary = format!(
                    "Would measure [{}] via '{mode}' sampling",
                    names.join(", ")
                );
                branch_taken = Some("done".into());
                current_id = next_node_id(&edges_by_src, nid, "done");
            }
            "replace_original" => {
                if !st.is_modified {
                    warnings.push("Replace Original reached before any encode/remux block produced a working file".into());
                }
                summary = "Would verify source unchanged and atomically commit output".to_string();
                final_outcome = "replace".to_string();
                branch_taken = Some("done".into());
                current_id = next_node_id(&edges_by_src, nid, "done");
            }
            "stage_for_approval" => {
                if !st.is_modified {
                    warnings.push("Hold in Staging reached before any encode/remux block produced a working file".into());
                }
                summary = "Would hold verified output in Staging Queue for approval".to_string();
                final_outcome = "stage".to_string();
                branch_taken = Some("done".into());
                current_id = next_node_id(&edges_by_src, nid, "done");
            }
            "http_webhook" => {
                let url = cfg_str(node, "url", "");
                let ev = cfg_str(node, "eventName", "helm.flow.completed");
                summary = if url.trim().is_empty() {
                    "Webhook skipped (URL empty)".to_string()
                } else {
                    format!("Would POST '{ev}' JSON to {url}")
                };
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "notify_integration" => {
                let target = cfg_str(node, "integrationName", "").trim();
                let ev = cfg_str(node, "eventName", "helm.flow.completed");
                summary = if target.is_empty() {
                    "Integration notify skipped (integrationName empty)".to_string()
                } else {
                    format!("Would trigger Integration '{target}' with event '{ev}'")
                };
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "external_plugin" => {
                let slug = cfg_str(node, "pluginSlug", "").trim();
                if !sim_measured_metrics.is_empty() {
                    sim_metrics_plugin_uncertain = true;
                }
                warnings.push(format!(
                    "External plugin '{slug}' is not executed during dry-run simulation (assuming 'pass' branch)"
                ));
                summary = format!("Would run external plugin '{slug}' (assuming pass in dry-run)");
                branch_taken = Some("pass".into());
                current_id = next_node_id(&edges_by_src, nid, "pass");
            }
            other => {
                summary = format!("Unknown block '{other}'");
                current_id = None;
            }
        }

        visited.push(SimulatedStep {
            node_id: node.id.clone(),
            block_type: node.block_type.clone(),
            label: node.label.clone(),
            branch_taken,
            summary,
            command_preview: cmd_preview,
        });
    }

    Ok(FlowSimulationResult {
        file_id: file.id.clone(),
        file_name: file.file_name.clone(),
        visited_steps: visited,
        final_outcome,
        uses_gpu,
        warnings,
    })
}

/// Execute a validated FlowGraph on a real media file, streaming progress & logs and cleaning up
/// intermediate cache files automatically.
#[allow(clippy::too_many_arguments)]
pub async fn execute_flow(
    job_id: &str,
    graph: &FlowGraph,
    file: &MediaFile,
    lib: &Library,
    source_size_bytes: i64,
    caps: &NodeCapabilities,
    ptx: mpsc::UnboundedSender<RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<FlowExecutionOutcome> {
    execute_flow_with_context(
        job_id,
        graph,
        file,
        lib,
        source_size_bytes,
        caps,
        &FlowRuntimeContext::default(),
        ptx,
        ltx,
        cancel_rx,
    )
    .await
}

/// Execute a validated FlowGraph with optional server-local runtime context (installed external
/// plugins).
#[allow(clippy::too_many_arguments)]
pub async fn execute_flow_with_context(
    job_id: &str,
    graph: &FlowGraph,
    file: &MediaFile,
    lib: &Library,
    source_size_bytes: i64,
    caps: &NodeCapabilities,
    runtime_ctx: &FlowRuntimeContext,
    ptx: mpsc::UnboundedSender<RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<FlowExecutionOutcome> {
    validate_flow_graph(graph).map_err(|e| anyhow!("Invalid flow graph: {e}"))?;

    let node_map: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut edges_by_src: HashMap<(&str, &str), &str> = HashMap::new();
    for e in &graph.edges {
        edges_by_src.insert((e.source.as_str(), e.source_handle.as_str()), e.target.as_str());
    }

    let entry = graph
        .nodes
        .iter()
        .find(|n| n.block_type == "input_file")
        .ok_or_else(|| anyhow!("Flow has no input_file node"))?;

    let cache_dir = PathBuf::from(&lib.cache_dir);
    fs::create_dir_all(&cache_dir).await?;

    let mut st = WorkingState::from_media_file(file, source_size_bytes);
    let mut ff = FfmpegBuilderState::default();
    let mut created_cache_files: Vec<PathBuf> = Vec::new();
    let mut post_webhooks: Vec<PendingWebhook> = Vec::new();
    let mut post_integrations: Vec<PendingIntegration> = Vec::new();
    let mut flow_variables: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let mut pending_commit: Option<&'static str> = None; // "replace" | "stage"

    let mut current_id = Some(entry.id.as_str());
    let mut steps = 0usize;

    let result: Result<FlowExecutionOutcome> = async {
        while let Some(nid) = current_id {
            if *cancel_rx.borrow() {
                return Err(anyhow!("Job cancelled by user"));
            }
            steps += 1;
            if steps > MAX_FLOW_STEPS {
                return Err(anyhow!("Flow exceeded maximum step limit ({MAX_FLOW_STEPS})"));
            }

            let node = node_map[nid];
            let _ = ltx.send(format!(
                "[helm:flow] Step {steps}: {} ({})",
                node.label, node.block_type
            ));

            match node.block_type.as_str() {
                "input_file" => {
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "comment" => {
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "stop_skip" => {
                    let reason = cfg_str(node, "reason", "Skipped by flow").to_string();
                    if pending_commit.is_some() {
                        // Match simulator: a commit/stage action already occurred on this path,
                        // so stopping here preserves that pending output instead of discarding it.
                        let _ = ltx.send(format!(
                            "[helm:flow] Stopping branch after pending output action: {reason}"
                        ));
                        break;
                    }
                    let _ = ltx.send(format!("[helm:flow] Stopping cleanly: {reason}"));
                    return Ok(FlowExecutionOutcome::Skip {
                        reason,
                        quality_metrics: st.quality_metrics.clone(),
                        post_webhooks: std::mem::take(&mut post_webhooks),
                        post_integrations: std::mem::take(&mut post_integrations),
                    });
                }
                "fail_flow" => {
                    let msg = cfg_str(node, "message", "Flow failed").to_string();
                    return Ok(FlowExecutionOutcome::Fail {
                        message: msg,
                        quality_metrics: st.quality_metrics.clone(),
                    });
                }
                "check_video_codec"
                | "check_resolution"
                | "check_hdr"
                | "check_container"
                | "check_audio_codec"
                | "check_audio_tracks"
                | "check_subtitle_codec"
                | "check_file_size"
                | "check_bitrate"
                | "check_path_regex"
                | "compare_output_size"
                | "check_quality_metric" => {
                    if matches!(
                        node.block_type.as_str(),
                        "check_audio_tracks" | "check_subtitle_codec"
                    ) && st.latest_probe.is_none()
                        && st.current_probe_json.is_none()
                    {
                        if let Ok(live_probe) = probe_file(&st.path).await {
                            st.current_probe_json = Some(live_probe.raw_json.clone());
                            st.latest_probe = Some(live_probe);
                        }
                    }
                    let (port, desc) = evaluate_condition(node, file, &st)?;
                    let _ = ltx.send(format!("[helm:flow]   -> {desc} (branch: {port})"));
                    current_id = next_node_id(&edges_by_src, nid, port);
                }
                "ffmpeg_begin" => {
                    ff = FfmpegBuilderState {
                        container: cfg_str(node, "container", "mkv").to_lowercase(),
                        hw_accel: parse_hw_pref(cfg_str(node, "hwAccel", "auto")),
                        ..Default::default()
                    };
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_video" => {
                    ff.codec = cfg_str(node, "codec", "hevc").to_string();
                    ff.quality = cfg_f64(node, "quality", 24.0).clamp(0.0, 51.0) as u8;
                    ff.preset = cfg_str(node, "preset", "medium").to_string();
                    ff.max_height = cfg_f64(node, "maxHeight", 0.0) as i64;
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_audio" => {
                    ff.audio_mode = cfg_str(node, "audioMode", "copy").to_string();
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_subtitles" => {
                    ff.strip_subtitles = cfg_bool(node, "stripSubtitles", false);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_audio_tracks" => {
                    ff.track_plan.audio = Some(parse_audio_track_filter_node(node)?);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_subtitle_tracks" => {
                    ff.track_plan.subtitles = Some(parse_subtitle_track_filter_node(node)?);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_metadata" => {
                    ff.track_plan.metadata = Some(parse_metadata_cleanup_node(node));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_custom_args" => {
                    let raw = cfg_str(node, "args", "");
                    ff.extra_args
                        .extend(raw.split_whitespace().map(str::to_string));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_execute" => {
                    let tol = cfg_f64(node, "durationTolerancePct", 5.0);
                    let prof = match ff.to_profile(st.video_height, tol) {
                        Ok(p) => p,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] Invalid FFmpeg config: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            } else {
                                return Err(err);
                            }
                        }
                    };
                    let ext = prof.target_container.trim().trim_start_matches('.');
                    let ext = if ext.is_empty() { "mkv" } else { ext };
                    let out_path = cache_dir.join(format!("helm-{job_id}-s{steps}-{}.{ext}", Uuid::new_v4().simple()));
                    created_cache_files.push(out_path.clone());

                    let built = if ff.track_plan.is_active() {
                        prof.validate().map_err(|msg| anyhow!(msg))?;
                        // Always probe live working file if latest_probe isn't populated yet so
                        // explicit stream indices match the exact file on disk.
                        let live_probe = if let Some(p) = &st.latest_probe {
                            p.clone()
                        } else {
                            let p = probe_file(&st.path).await?;
                            st.current_probe_json = Some(p.raw_json.clone());
                            st.latest_probe = Some(p.clone());
                            p
                        };
                        let inv = parse_track_inventory(&live_probe.raw_json);
                        let (cmd, notes) = build_ffmpeg_command_with_tracks(
                            &st.path,
                            &out_path,
                            &prof,
                            caps,
                            Some(&inv),
                            Some(&ff.track_plan),
                        );
                        for note in notes {
                            let _ = ltx.send(format!("[helm:tracks] {note}"));
                        }
                        cmd
                    } else {
                        build_transcode_command(&st.path, &out_path, &prof, caps)?
                    };
                    st.last_command = Some(built.preview.clone());
                    let run_res = run_transcode(
                        &built,
                        MediaEngine::Ffmpeg,
                        st.duration_secs,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await;

                    match run_res {
                        Ok(_) => match verify_output_file(&out_path, st.size_bytes, st.duration_secs, &prof).await {
                            Ok(v) => {
                                st.apply_verified(out_path, ext, v.size_bytes, v.probe);
                                flow_variables.remove("qualityMetrics");
                                current_id = next_node_id(&edges_by_src, nid, "success");
                            }
                            Err(err) => {
                                let _ = ltx.send(format!("[helm:flow] Verification failed: {err}"));
                                if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(err_next);
                                } else {
                                    return Err(err);
                                }
                            }
                        },
                        Err(err) => {
                            if err.to_string().contains("cancelled") {
                                return Err(err);
                            }
                            let _ = ltx.send(format!("[helm:flow] FFmpeg failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "handbrake_encode" => {
                    let prof = build_handbrake_profile(node);
                    let ext = prof.target_container.trim().trim_start_matches('.');
                    let ext = if ext.is_empty() { "mkv" } else { ext };
                    let out_path = cache_dir.join(format!("helm-{job_id}-s{steps}-{}.{ext}", Uuid::new_v4().simple()));
                    created_cache_files.push(out_path.clone());

                    let built = if ff.track_plan.is_active() {
                        prof.validate().map_err(|msg| anyhow!(msg))?;
                        // Always probe live working file if latest_probe isn't populated yet so
                        // explicit stream indices match the exact file on disk.
                        let live_probe = if let Some(p) = &st.latest_probe {
                            p.clone()
                        } else {
                            let p = probe_file(&st.path).await?;
                            st.current_probe_json = Some(p.raw_json.clone());
                            st.latest_probe = Some(p.clone());
                            p
                        };
                        let inv = parse_track_inventory(&live_probe.raw_json);
                        let (cmd, notes) = build_ffmpeg_command_with_tracks(
                            &st.path,
                            &out_path,
                            &prof,
                            caps,
                            Some(&inv),
                            Some(&ff.track_plan),
                        );
                        for note in notes {
                            let _ = ltx.send(format!("[helm:tracks] {note}"));
                        }
                        cmd
                    } else {
                        build_transcode_command(&st.path, &out_path, &prof, caps)?
                    };
                    st.last_command = Some(built.preview.clone());
                    let run_res = run_transcode(
                        &built,
                        MediaEngine::Handbrake,
                        st.duration_secs,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await;

                    match run_res {
                        Ok(_) => match verify_output_file(&out_path, st.size_bytes, st.duration_secs, &prof).await {
                            Ok(v) => {
                                st.apply_verified(out_path, ext, v.size_bytes, v.probe);
                                flow_variables.remove("qualityMetrics");
                                current_id = next_node_id(&edges_by_src, nid, "success");
                            }
                            Err(err) => {
                                let _ = ltx.send(format!("[helm:flow] Verification failed: {err}"));
                                if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(err_next);
                                } else {
                                    return Err(err);
                                }
                            }
                        },
                        Err(err) => {
                            if err.to_string().contains("cancelled") {
                                return Err(err);
                            }
                            let _ = ltx.send(format!("[helm:flow] HandBrakeCLI failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "mkvtoolnix_remux" => {
                    let prof = build_mkv_profile(node);
                    let out_path = cache_dir.join(format!("helm-{job_id}-s{steps}-{}.mkv", Uuid::new_v4().simple()));
                    created_cache_files.push(out_path.clone());

                    let built = if ff.track_plan.is_active() {
                        prof.validate().map_err(|msg| anyhow!(msg))?;
                        // Always probe live working file if latest_probe isn't populated yet so
                        // explicit stream indices match the exact file on disk.
                        let live_probe = if let Some(p) = &st.latest_probe {
                            p.clone()
                        } else {
                            let p = probe_file(&st.path).await?;
                            st.current_probe_json = Some(p.raw_json.clone());
                            st.latest_probe = Some(p.clone());
                            p
                        };
                        let inv = parse_track_inventory(&live_probe.raw_json);
                        let (cmd, notes) = build_ffmpeg_command_with_tracks(
                            &st.path,
                            &out_path,
                            &prof,
                            caps,
                            Some(&inv),
                            Some(&ff.track_plan),
                        );
                        for note in notes {
                            let _ = ltx.send(format!("[helm:tracks] {note}"));
                        }
                        cmd
                    } else {
                        build_transcode_command(&st.path, &out_path, &prof, caps)?
                    };
                    st.last_command = Some(built.preview.clone());
                    let run_res = run_transcode(
                        &built,
                        MediaEngine::Mkvtoolnix,
                        st.duration_secs,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await;

                    match run_res {
                        Ok(_) => match verify_output_file(&out_path, st.size_bytes, st.duration_secs, &prof).await {
                            Ok(v) => {
                                st.apply_verified(out_path, "mkv", v.size_bytes, v.probe);
                                flow_variables.remove("qualityMetrics");
                                current_id = next_node_id(&edges_by_src, nid, "success");
                            }
                            Err(err) => {
                                let _ = ltx.send(format!("[helm:flow] Verification failed: {err}"));
                                if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(err_next);
                                } else {
                                    return Err(err);
                                }
                            }
                        },
                        Err(err) => {
                            if err.to_string().contains("cancelled") {
                                return Err(err);
                            }
                            let _ = ltx.send(format!("[helm:flow] MKVToolNix failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "health_check" => {
                    let mode = HealthCheckMode::from_str_lossy(cfg_str(node, "mode", "quick"));
                    match run_health_check(
                        &st.path,
                        mode,
                        st.duration_secs,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await
                    {
                        Ok(()) => {
                            current_id = next_node_id(&edges_by_src, nid, "healthy");
                        }
                        Err(err) => {
                            if err.to_string().contains("cancelled") {
                                return Err(err);
                            }
                            let _ = ltx.send(format!("[helm:flow] Health check failed: {err}"));
                            if let Some(bad_next) = next_node_id(&edges_by_src, nid, "corrupted") {
                                current_id = Some(bad_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "measure_quality" => {
                    // Always invalidate any previous measurement before starting a new one so a
                    // failed remeasurement never leaves stale upstream scores active.
                    st.quality_metrics = None;
                    flow_variables.remove("qualityMetrics");

                    let opts = QualityMeasureOptions {
                        vmaf_neg: cfg_bool(node, "vmafNeg", true),
                        cambi: cfg_bool(node, "cambi", true),
                        ssim: cfg_bool(node, "ssim", true),
                        ssimulacra2: cfg_bool(node, "ssimulacra2", false),
                        sampling_mode: SamplingMode::from_str_strict(cfg_str(
                            node,
                            "samplingMode",
                            "segments",
                        ))?,
                        sample_segments: cfg_f64(node, "sampleSegments", 5.0).clamp(1.0, 20.0) as u32,
                        segment_secs: cfg_f64(node, "segmentSecs", 5.0).clamp(1.0, 60.0),
                        subsample_n: cfg_f64(node, "subsampleN", 10.0).clamp(1.0, 120.0) as u32,
                        ssimulacra2_stride: cfg_f64(node, "ssimulacra2Stride", 5.0).clamp(1.0, 60.0)
                            as u32,
                        vmaf_model: cfg_str(node, "vmafModel", "auto").to_string(),
                        scratch_dir: Some(cache_dir.clone()),
                        ..Default::default()
                    };
                    let ref_path = Path::new(&file.abs_path);
                    let ref_probe_res = probe_file(ref_path).await;
                    let measure_res = match ref_probe_res {
                        Ok(ref_probe) => {
                            measure_video_quality(
                                ref_path,
                                &st.path,
                                &ref_probe,
                                &opts,
                                ptx.clone(),
                                ltx.clone(),
                                cancel_rx.clone(),
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    };
                    match measure_res {
                        Ok(summary) => {
                            if let Ok(val) = serde_json::to_value(&summary) {
                                flow_variables.insert("qualityMetrics".to_string(), val);
                            }
                            st.quality_metrics = Some(summary);
                            current_id = next_node_id(&edges_by_src, nid, "done");
                        }
                        Err(err) => {
                            if err.to_string().contains("cancelled") {
                                return Err(err);
                            }
                            let _ = ltx.send(format!("[helm:flow] Quality measurement failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "replace_original" => {
                    pending_commit = Some("replace");
                    current_id = next_node_id(&edges_by_src, nid, "done");
                }
                "stage_for_approval" => {
                    pending_commit = Some("stage");
                    current_id = next_node_id(&edges_by_src, nid, "done");
                }
                "http_webhook" => {
                    let url = cfg_str(node, "url", "").trim().to_string();
                    let event_name = cfg_str(node, "eventName", "helm.flow.completed").to_string();
                    if !url.is_empty() {
                        post_webhooks.push(PendingWebhook { url, event_name });
                    }
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "notify_integration" => {
                    let target = cfg_str(node, "integrationName", "").trim().to_string();
                    let event_name = cfg_str(node, "eventName", "helm.flow.completed").to_string();
                    if !target.is_empty() {
                        post_integrations.push(PendingIntegration { target, event_name });
                    }
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "external_plugin" => {
                    let slug = cfg_str(node, "pluginSlug", "").trim().to_string();
                    let timeout_override = node
                        .config
                        .get("timeoutSecs")
                        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                        .filter(|&v| v > 0);
                    let cfg_val: serde_json::Value = {
                        let raw = cfg_str(node, "configJson", "{}").trim();
                        if raw.is_empty() {
                            json!({})
                        } else {
                            serde_json::from_str(raw)
                                .map_err(|e| anyhow!("Invalid plugin configJson: {e}"))?
                        }
                    };
                    let plugins_root = runtime_ctx.plugins_dir.as_deref().ok_or_else(|| {
                        anyhow!(
                            "External plugin '{slug}' cannot run without a server plugins directory"
                        )
                    })?;
                    let plugin = runtime_ctx.plugins.get(&slug).ok_or_else(|| {
                        anyhow!("External plugin '{slug}' is not installed or is disabled")
                    })?;
                    if !plugin.enabled {
                        return Err(anyhow!("External plugin '{slug}' is disabled"));
                    }
                    let input = PluginExecutionInput {
                        protocol_version: 1,
                        plugin_id: plugin.id.clone(),
                        plugin_slug: plugin.slug.clone(),
                        config: cfg_val,
                        file: PluginFileContext::from(file),
                        working_path: st.path.to_string_lossy().to_string(),
                        cache_dir: cache_dir.to_string_lossy().to_string(),
                        variables: flow_variables.clone(),
                    };
                    let _ = ltx.send(format!(
                        "[helm:plugin] Running plugin '{}' ({:?})",
                        plugin.slug, plugin.runtime
                    ));
                    match run_external_plugin(plugin, plugins_root, &input, timeout_override, &cancel_rx).await {
                        Ok(res) => {
                            let _ = ltx.send(format!(
                                "[helm:plugin] '{}' -> {} ({}ms): {}",
                                plugin.slug, res.branch, res.duration_ms, res.message
                            ));
                            if !res.stderr.is_empty() {
                                let _ = ltx.send(format!("[helm:plugin:stderr] {}", res.stderr));
                            }
                            let mut port: &'static str = if !res.ok {
                                "fail"
                            } else {
                                match res.branch.as_str() {
                                    "pass" => "pass",
                                    "alt" => "alt",
                                    _ => "fail",
                                }
                            };
                            let mut failure_reason = res.message.clone();
                            if res.ok && port != "fail" {
                                if let Some(new_path) = res.new_working_path {
                                    let pb = PathBuf::from(&new_path);
                                    created_cache_files.push(pb.clone());
                                    let ext = pb
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .unwrap_or(&st.extension)
                                        .to_lowercase();
                                    let mut verify_prof = lib.transcode_profile.clone();
                                    verify_prof.target_container = ext.clone();
                                    verify_prof.reject_if_larger = false;
                                    match verify_output_file(
                                        &pb,
                                        st.size_bytes,
                                        st.duration_secs,
                                        &verify_prof,
                                    )
                                    .await
                                    {
                                        Ok(verified) => {
                                            st.apply_verified(
                                                pb,
                                                &ext,
                                                verified.size_bytes,
                                                verified.probe,
                                            );
                                            flow_variables.remove("qualityMetrics");
                                            for (k, v) in res.variables {
                                                if k != "qualityMetrics" {
                                                    flow_variables.insert(k, v);
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            failure_reason = format!(
                                                "output failed media safety verification: {err}"
                                            );
                                            let _ = ltx.send(format!(
                                                "[helm:plugin] '{}' {failure_reason}",
                                                plugin.slug
                                            ));
                                            port = "fail";
                                        }
                                    }
                                } else {
                                    for (k, v) in res.variables {
                                        if k != "qualityMetrics" {
                                            flow_variables.insert(k, v);
                                        }
                                    }
                                }
                            }
                            if port == "fail" && next_node_id(&edges_by_src, nid, "fail").is_none() {
                                return Err(anyhow!(
                                    "Plugin '{}' failed: {failure_reason}",
                                    plugin.slug
                                ));
                            }
                            current_id = next_node_id(&edges_by_src, nid, port);
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:plugin] '{}' error: {err}", plugin.slug));
                            if let Some(fail_next) = next_node_id(&edges_by_src, nid, "fail") {
                                current_id = Some(fail_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                other => {
                    return Err(anyhow!("Unsupported block type '{other}'"));
                }
            }
        }

        // Terminal commit decision
        match pending_commit {
            Some("replace") => {
                if !st.is_modified {
                    return Ok(FlowExecutionOutcome::Skip {
                        reason: "Flow reached Replace Original without modifying the file".into(),
                        quality_metrics: st.quality_metrics.clone(),
                        post_webhooks,
                        post_integrations,
                    });
                }
                let probe = match st.latest_probe {
                    Some(p) => p,
                    None => probe_file(&st.path).await?,
                };
                Ok(FlowExecutionOutcome::Replace {
                    cache_file: st.path.clone(),
                    target_container: st.extension.clone(),
                    size_bytes: st.size_bytes,
                    probe,
                    last_command: st.last_command.clone(),
                    quality_metrics: st.quality_metrics.clone(),
                    post_webhooks,
                    post_integrations,
                })
            }
            Some("stage") => {
                if !st.is_modified {
                    return Ok(FlowExecutionOutcome::Skip {
                        reason: "Flow reached Hold in Staging without modifying the file".into(),
                        quality_metrics: st.quality_metrics.clone(),
                        post_webhooks,
                        post_integrations,
                    });
                }
                let probe = match st.latest_probe {
                    Some(p) => p,
                    None => probe_file(&st.path).await?,
                };
                Ok(FlowExecutionOutcome::Stage {
                    cache_file: st.path.clone(),
                    target_container: st.extension.clone(),
                    size_bytes: st.size_bytes,
                    probe,
                    last_command: st.last_command.clone(),
                    quality_metrics: st.quality_metrics.clone(),
                    post_webhooks,
                    post_integrations,
                })
            }
            _ => Ok(FlowExecutionOutcome::Skip {
                reason: "Flow finished without a Replace or Stage action".into(),
                quality_metrics: st.quality_metrics.clone(),
                post_webhooks,
                post_integrations,
            }),
        }
    }
    .await;

    // Clean up ALL intermediate cache files, keeping only the winning final cache_file (if any)
    let keep_path: Option<&Path> = match &result {
        Ok(FlowExecutionOutcome::Replace { cache_file, .. })
        | Ok(FlowExecutionOutcome::Stage { cache_file, .. }) => Some(cache_file.as_path()),
        _ => None,
    };
    for p in created_cache_files {
        if keep_path.is_some_and(|kp| kp == p.as_path()) {
            continue;
        }
        let _ = fs::remove_file(&p).await;
    }

    result
}

/// Dispatch post-commit/post-stage webhooks safely with strict http(s) scheme check and timeout.
pub async fn send_webhook(
    url: &str,
    event_name: &str,
    payload: serde_json::Value,
) -> Result<()> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(anyhow!("Webhook URL must start with http:// or https://"));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let resp = client
        .post(trimmed)
        .json(&json!({
            "event": event_name,
            "source": "helm",
            "data": payload,
        }))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("Webhook returned HTTP {}", resp.status()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{flow_uses_gpu, validate_flow_graph};
    use crate::templates::default_flow_templates;
    use helm_core::{default_container_filter, default_schedule, FileStatus, HealthStatus};
    use tempfile::TempDir;
    use tokio::process::Command;

    fn sample_file(codec: &str, abs_path: &str) -> MediaFile {
        MediaFile {
            id: "f1".into(),
            library_id: "l1".into(),
            abs_path: abs_path.into(),
            relative_path: "Movies/Sample.mp4".into(),
            file_name: "Sample.mp4".into(),
            extension: "mp4".into(),
            size_bytes: 100_000_000,
            original_size_bytes: 100_000_000,
            mtime_ms: 1000,
            status: FileStatus::Queued,
            health_status: HealthStatus::Queued,
            container: Some("mp4".into()),
            video_codec: Some(codec.into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(120.0),
            bitrate_bps: Some(6_000_000),
            probe_json: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_quality_metrics: None,
            output_path: None,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn all_default_templates_are_valid_dags() {
        for tpl in default_flow_templates() {
            validate_flow_graph(&tpl.graph)
                .unwrap_or_else(|e| panic!("Template '{}' failed validation: {e}", tpl.name));
        }
    }

    #[test]
    fn validator_rejects_cycles() {
        let mut tpl = default_flow_templates().remove(0);
        // Add cycle edge from n5 back to n4
        tpl.graph.edges.push(helm_core::FlowEdge {
            id: "cycle".into(),
            source: "n5".into(),
            source_handle: "out".into(),
            target: "n4".into(),
            target_handle: "in".into(),
        });
        assert!(validate_flow_graph(&tpl.graph).is_err());
    }

    #[test]
    fn dry_run_simulator_branches_and_predicts_gpu() {
        let tpl = default_flow_templates().remove(0); // HEVC GPU / Auto Transcode (Staged)
        let caps = NodeCapabilities {
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };
        assert!(flow_uses_gpu(&tpl.graph, &caps));

        // H.264 file takes transcode -> stage path using hevc_nvenc
        let sim_h264 = simulate_flow(&tpl.graph, &sample_file("h264", "/media/Sample.mp4"), "/cache", &caps).unwrap();
        assert_eq!(sim_h264.final_outcome, "stage");
        assert!(sim_h264.uses_gpu);
        assert!(sim_h264
            .visited_steps
            .iter()
            .any(|s| s.command_preview.as_deref().unwrap_or("").contains("hevc_nvenc")));

        // HEVC file skips immediately
        let sim_hevc = simulate_flow(&tpl.graph, &sample_file("hevc", "/media/Sample.mp4"), "/cache", &caps).unwrap();
        assert_eq!(sim_hevc.final_outcome, "skip");
        assert!(!sim_hevc.uses_gpu);
    }

    #[test]
    fn flow_uses_gpu_handles_default_execute_and_multi_branch_begins() {
        let caps = NodeCapabilities {
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };

        // 1. ffmpeg_execute without ffmpeg_video still defaults to HEVC + Auto HW -> uses GPU
        let g_default_exec = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "in".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "ex".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "Exec".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
            ],
            edges: vec![helm_core::FlowEdge {
                id: "e1".into(),
                source: "in".into(),
                source_handle: "out".into(),
                target: "ex".into(),
                target_handle: "in".into(),
            }],
        };
        assert!(flow_uses_gpu(&g_default_exec, &caps));

        // 2. Branch 1 uses nvenc, Branch 2 (later in node array) uses cpu -> must still detect GPU!
        let g_multi = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "in".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "chk".into(),
                    block_type: "check_container".into(),
                    label: "Chk".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "b_gpu".into(),
                    block_type: "ffmpeg_begin".into(),
                    label: "GPU Begin".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"hwAccel": "nvenc"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "ex_gpu".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "GPU Exec".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "b_cpu".into(),
                    block_type: "ffmpeg_begin".into(),
                    label: "CPU Begin".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 100.0 },
                    config: serde_json::from_value(json!({"hwAccel": "cpu"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "ex_cpu".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "CPU Exec".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 100.0 },
                    config: serde_json::Map::new(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge {
                    id: "e1".into(),
                    source: "in".into(),
                    source_handle: "out".into(),
                    target: "chk".into(),
                    target_handle: "in".into(),
                },
                helm_core::FlowEdge {
                    id: "e2".into(),
                    source: "chk".into(),
                    source_handle: "match".into(),
                    target: "b_gpu".into(),
                    target_handle: "in".into(),
                },
                helm_core::FlowEdge {
                    id: "e3".into(),
                    source: "b_gpu".into(),
                    source_handle: "out".into(),
                    target: "ex_gpu".into(),
                    target_handle: "in".into(),
                },
                helm_core::FlowEdge {
                    id: "e4".into(),
                    source: "chk".into(),
                    source_handle: "other".into(),
                    target: "b_cpu".into(),
                    target_handle: "in".into(),
                },
                helm_core::FlowEdge {
                    id: "e5".into(),
                    source: "b_cpu".into(),
                    source_handle: "out".into(),
                    target: "ex_cpu".into(),
                    target_handle: "in".into(),
                },
            ],
        };
        assert!(flow_uses_gpu(&g_multi, &caps));
    }

    #[test]
    fn simulator_updates_scaled_height_and_transcoded_audio_for_downstream_checks() {
        let mut f4k = sample_file("h264", "/media/4k.mkv");
        f4k.video_height = Some(2160);
        f4k.audio_codecs = vec!["dts".into()];

        let graph = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n2".into(),
                    block_type: "ffmpeg_begin".into(),
                    label: "Begin".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::from_value(json!({"container": "mkv", "hwAccel": "cpu"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n3".into(),
                    block_type: "ffmpeg_video".into(),
                    label: "Scale 1080".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codec": "hevc", "maxHeight": 1080})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n4".into(),
                    block_type: "ffmpeg_audio".into(),
                    label: "AAC".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 0.0 },
                    config: serde_json::from_value(json!({"audioMode": "aac_stereo"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n5".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "Exec".into(),
                    position: helm_core::FlowPosition { x: 400.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n6".into(),
                    block_type: "check_resolution".into(),
                    label: "Still 4K?".into(),
                    position: helm_core::FlowPosition { x: 500.0, y: 0.0 },
                    config: serde_json::from_value(json!({"operator": "gte", "height": 2160})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n7".into(),
                    block_type: "check_audio_codec".into(),
                    label: "Still DTS?".into(),
                    position: helm_core::FlowPosition { x: 600.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codecs": "dts"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n8".into(),
                    block_type: "replace_original".into(),
                    label: "Replace".into(),
                    position: helm_core::FlowPosition { x: 700.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "out".into(), target: "n3".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "out".into(), target: "n4".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e4".into(), source: "n4".into(), source_handle: "out".into(), target: "n5".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e5".into(), source: "n5".into(), source_handle: "success".into(), target: "n6".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e6".into(), source: "n6".into(), source_handle: "false".into(), target: "n7".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e7".into(), source: "n7".into(), source_handle: "other".into(), target: "n8".into(), target_handle: "in".into() },
            ],
        };

        let sim = simulate_flow(&graph, &f4k, "/cache", &NodeCapabilities::default()).unwrap();
        assert_eq!(sim.final_outcome, "replace");
        let res_step = sim.visited_steps.iter().find(|s| s.node_id == "n6").unwrap();
        assert_eq!(res_step.branch_taken.as_deref(), Some("false"));
        let aud_step = sim.visited_steps.iter().find(|s| s.node_id == "n7").unwrap();
        assert_eq!(aud_step.branch_taken.as_deref(), Some("other"));
    }

    #[test]
    fn simulator_warns_on_uncertain_post_encode_checks_and_preserves_video_only_audio() {
        // 1. HandBrake encode -> check_resolution + check_file_size must warn
        let mut f4k = sample_file("h264", "/media/4k.mkv");
        f4k.video_height = Some(2160);
        let hb_graph = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n2".into(),
                    block_type: "handbrake_encode".into(),
                    label: "HB".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codec": "hevc", "preset": "Fast 1080p30", "audioMode": "copy"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n3".into(),
                    block_type: "check_resolution".into(),
                    label: "Check Res".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"operator": "gte", "height": 2160})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n4".into(),
                    block_type: "check_file_size".into(),
                    label: "Check Size".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 0.0 },
                    config: serde_json::from_value(json!({"operator": "gt", "sizeMb": 100})).unwrap(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "success".into(), target: "n3".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "true".into(), target: "n4".into(), target_handle: "in".into() },
            ],
        };
        let hb_sim = simulate_flow(&hb_graph, &f4k, "/cache", &NodeCapabilities::default()).unwrap();
        assert!(hb_sim.warnings.iter().any(|w| w.contains("Check Res")));
        assert!(hb_sim.warnings.iter().any(|w| w.contains("Check Size")));
        let res_step = hb_sim.visited_steps.iter().find(|s| s.node_id == "n3").unwrap();
        assert!(res_step.summary.contains("Uncertain post-encode value"));
        let size_step = hb_sim.visited_steps.iter().find(|s| s.node_id == "n4").unwrap();
        assert!(size_step.summary.contains("Estimated (dry-run):"));

        // 2. Custom -vf overrides maxHeight -> check_resolution warns instead of claiming 1080p;
        //    and video-only input with audioMode=aac_stereo must NOT invent an AAC track
        let mut video_only = sample_file("h264", "/media/silent.mkv");
        video_only.video_height = Some(2160);
        video_only.audio_codecs = vec![];
        let custom_vf_graph = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n2".into(),
                    block_type: "ffmpeg_video".into(),
                    label: "Vid".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codec": "hevc", "maxHeight": 1080})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n3".into(),
                    block_type: "ffmpeg_audio".into(),
                    label: "Aud".into(),
                    position: helm_core::FlowPosition { x: 150.0, y: 0.0 },
                    config: serde_json::from_value(json!({"audioMode": "aac_stereo"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n4".into(),
                    block_type: "ffmpeg_custom_args".into(),
                    label: "Custom VF".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"args": "-vf scale=1280:-2"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n5".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "Exec".into(),
                    position: helm_core::FlowPosition { x: 250.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n6".into(),
                    block_type: "check_resolution".into(),
                    label: "Post-VF Res".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 0.0 },
                    config: serde_json::from_value(json!({"operator": "gte", "height": 2160})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n7".into(),
                    block_type: "check_audio_codec".into(),
                    label: "Has AAC?".into(),
                    position: helm_core::FlowPosition { x: 350.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codecs": "aac"})).unwrap(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "out".into(), target: "n3".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "out".into(), target: "n4".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e4".into(), source: "n4".into(), source_handle: "out".into(), target: "n5".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e5".into(), source: "n5".into(), source_handle: "success".into(), target: "n6".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e6".into(), source: "n6".into(), source_handle: "true".into(), target: "n7".into(), target_handle: "in".into() },
            ],
        };
        let vf_sim = simulate_flow(&custom_vf_graph, &video_only, "/cache", &NodeCapabilities::default()).unwrap();
        assert!(vf_sim.warnings.iter().any(|w| w.contains("Post-VF Res")));
        let aac_step = vf_sim.visited_steps.iter().find(|s| s.node_id == "n7").unwrap();
        assert_eq!(aac_step.branch_taken.as_deref(), Some("other"));

        // 3. MKVToolNix remux with keepLanguages -> check_audio_codec must warn
        let mut dts_file = sample_file("hevc", "/media/movie.mp4");
        dts_file.audio_codecs = vec!["dts".into(), "aac".into()];
        let mkv_graph = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n2".into(),
                    block_type: "mkvtoolnix_remux".into(),
                    label: "MKV".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::from_value(json!({"keepLanguages": "eng"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n3".into(),
                    block_type: "check_audio_codec".into(),
                    label: "Post-MKV Audio".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codecs": "dts"})).unwrap(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "success".into(), target: "n3".into(), target_handle: "in".into() },
            ],
        };
        let mkv_sim = simulate_flow(&mkv_graph, &dts_file, "/cache", &NodeCapabilities::default()).unwrap();
        assert!(mkv_sim.warnings.iter().any(|w| w.contains("Post-MKV Audio")));

        // 4. Audio-only -filter_complex keeps maxHeight video scaling, whereas video/unknown
        //    -filter_complex + maxHeight is rejected cleanly (and succeeds when maxHeight == 0)
        let mut fc_builder = FfmpegBuilderState::default();
        fc_builder.codec = "hevc".into();
        fc_builder.max_height = 1080;
        fc_builder.extra_args = vec!["-filter_complex".into(), "[0:a]loudnorm[a]".into()];
        let prof = fc_builder.to_profile(Some(2160), 5.0).unwrap();
        assert!(
            prof.extra_args.windows(2).any(|w| w[0] == "-vf" && w[1] == "scale=-2:1080"),
            "Audio-only -filter_complex should keep -vf scale=-2:1080, got {:?}",
            prof.extra_args
        );

        let mut multi_audio_fc = FfmpegBuilderState::default();
        multi_audio_fc.codec = "hevc".into();
        multi_audio_fc.max_height = 1080;
        multi_audio_fc.extra_args = vec![
            "-filter_complex".into(),
            "[0:a]asplit=2[a1][a2];[a1]loudnorm[aout]".into(),
        ];
        assert!(multi_audio_fc.to_profile(Some(2160), 5.0).is_ok());

        let mut video_fc = FfmpegBuilderState::default();
        video_fc.codec = "hevc".into();
        video_fc.max_height = 1080;
        video_fc.extra_args = vec![
            "-filter_complex".into(),
            "[0:v]hflip[v]".into(),
            "-map".into(),
            "[v]".into(),
        ];
        assert!(
            video_fc.to_profile(Some(2160), 5.0).is_err(),
            "Video -filter_complex combined with maxHeight should be rejected"
        );
        video_fc.max_height = 0;
        let video_fc_prof = video_fc.to_profile(Some(2160), 5.0).unwrap();
        assert!(!video_fc_prof.extra_args.iter().any(|a| a == "-vf"));

        let mut a2v_fc = FfmpegBuilderState::default();
        a2v_fc.codec = "hevc".into();
        a2v_fc.max_height = 1080;
        a2v_fc.extra_args = vec![
            "-filter_complex".into(),
            "[0:a]showwaves=s=1280x720[v]".into(),
        ];
        assert!(a2v_fc.to_profile(Some(2160), 5.0).is_err());

        // Simulator routes conflicting video -filter_complex + maxHeight to error branch with warning
        let conflict_fc_graph = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n2".into(),
                    block_type: "ffmpeg_video".into(),
                    label: "Vid".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codec": "hevc", "maxHeight": 1080})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n3".into(),
                    block_type: "ffmpeg_custom_args".into(),
                    label: "Video FC".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"args": "-filter_complex [0:v]hflip[v] -map [v]"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n4".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "Exec".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n5".into(),
                    block_type: "fail_flow".into(),
                    label: "Fail".into(),
                    position: helm_core::FlowPosition { x: 400.0, y: 0.0 },
                    config: serde_json::from_value(json!({"message": "bad config"})).unwrap(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "out".into(), target: "n3".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "out".into(), target: "n4".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e4".into(), source: "n4".into(), source_handle: "error".into(), target: "n5".into(), target_handle: "in".into() },
            ],
        };
        let conflict_sim =
            simulate_flow(&conflict_fc_graph, &f4k, "/cache", &NodeCapabilities::default()).unwrap();
        assert_eq!(conflict_sim.final_outcome, "fail");
        assert!(conflict_sim
            .warnings
            .iter()
            .any(|w| w.contains("Cannot combine maxHeight")));

        // 5. Chained HandBrake -> FFmpeg maxHeight must NOT clear resolution uncertainty
        let chained_graph = FlowGraph {
            nodes: vec![
                helm_core::FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "In".into(),
                    position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n2".into(),
                    block_type: "handbrake_encode".into(),
                    label: "HB".into(),
                    position: helm_core::FlowPosition { x: 100.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codec": "hevc", "preset": "Fast 720p30"})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n3".into(),
                    block_type: "ffmpeg_video".into(),
                    label: "Cap 1080".into(),
                    position: helm_core::FlowPosition { x: 200.0, y: 0.0 },
                    config: serde_json::from_value(json!({"codec": "hevc", "maxHeight": 1080})).unwrap(),
                },
                helm_core::FlowNode {
                    id: "n4".into(),
                    block_type: "ffmpeg_execute".into(),
                    label: "FF".into(),
                    position: helm_core::FlowPosition { x: 300.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                helm_core::FlowNode {
                    id: "n5".into(),
                    block_type: "check_resolution".into(),
                    label: "Chained Res".into(),
                    position: helm_core::FlowPosition { x: 400.0, y: 0.0 },
                    config: serde_json::from_value(json!({"operator": "gte", "height": 1080})).unwrap(),
                },
            ],
            edges: vec![
                helm_core::FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "success".into(), target: "n3".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "out".into(), target: "n4".into(), target_handle: "in".into() },
                helm_core::FlowEdge { id: "e4".into(), source: "n4".into(), source_handle: "success".into(), target: "n5".into(), target_handle: "in".into() },
            ],
        };
        let chained_sim = simulate_flow(&chained_graph, &f4k, "/cache", &NodeCapabilities::default()).unwrap();
        assert!(chained_sim.warnings.iter().any(|w| w.contains("Chained Res")));
    }

    #[tokio::test]
    async fn live_flow_execution_transcodes_synthetic_clip_to_staged_hevc() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("sample.mp4");
        let cache = tmp.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();

        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=2:size=320x240:rate=24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "1800k",
            ])
            .arg(&src)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());

        let probe = probe_file(&src).await.unwrap();
        let orig_size = std::fs::metadata(&src).unwrap().len() as i64;
        let mut mf = sample_file("h264", &src.to_string_lossy());
        mf.size_bytes = orig_size;
        mf.original_size_bytes = orig_size;
        mf.duration_secs = probe.duration_secs;
        mf.video_width = probe.video_width;
        mf.video_height = probe.video_height;

        let lib = Library {
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![tmp.path().to_string_lossy().to_string()],
            cache_dir: cache.to_string_lossy().to_string(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            paused: false,
            staging_mode: true,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Off,
            transcode_profile: TranscodeProfile::default(),
            flow_id: Some("flow1".into()),
            created_at: String::new(),
            updated_at: String::new(),
        };

        let mut tpl = default_flow_templates().remove(0);
        // Set preset ultrafast + CPU so test runs identically on any machine
        for n in &mut tpl.graph.nodes {
            if n.block_type == "ffmpeg_begin" {
                n.config.insert("hwAccel".into(), json!("cpu"));
            }
            if n.block_type == "ffmpeg_video" {
                n.config.insert("preset".into(), json!("ultrafast"));
                n.config.insert("quality".into(), json!(30));
            }
        }

        // Also verify stop_skip AFTER stage_for_approval preserves Stage (matching simulator)
        tpl.graph.edges.push(helm_core::FlowEdge {
            id: "e_stage_to_stop".into(),
            source: "n9".into(),
            source_handle: "done".into(),
            target: "n10".into(),
            target_handle: "in".into(),
        });

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let outcome = execute_flow(
            "test-job",
            &tpl.graph,
            &mf,
            &lib,
            orig_size,
            &NodeCapabilities::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();

        match outcome {
            FlowExecutionOutcome::Stage {
                cache_file,
                size_bytes,
                probe,
                ..
            } => {
                assert!(cache_file.exists());
                assert!(size_bytes < orig_size);
                assert_eq!(probe.video_codec.as_deref(), Some("hevc"));
            }
            other => panic!("Expected Stage outcome, got {other:?}"),
        }
    }

    #[test]
    fn quality_metric_validation_and_tool_requirements() {
        use crate::catalog::flow_node_has_required_tools;
        use helm_core::{FlowEdge, FlowPosition};

        let make_graph = |cfg: serde_json::Value| FlowGraph {
            nodes: vec![
                FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "Input".into(),
                    position: FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                FlowNode {
                    id: "n2".into(),
                    block_type: "measure_quality".into(),
                    label: "Measure".into(),
                    position: FlowPosition { x: 200.0, y: 0.0 },
                    config: cfg.as_object().cloned().unwrap_or_default(),
                },
            ],
            edges: vec![FlowEdge {
                id: "e1".into(),
                source: "n1".into(),
                source_handle: "out".into(),
                target: "n2".into(),
                target_handle: "in".into(),
            }],
        };

        // Reject when all four metrics are disabled
        let all_off = make_graph(json!({
            "vmafNeg": false,
            "cambi": false,
            "ssim": false,
            "ssimulacra2": false
        }));
        assert!(validate_flow_graph(&all_off).is_err());

        // SSIM + SSIMULACRA2 only -> does NOT require vmaf binary
        let rust_only = make_graph(json!({
            "vmafNeg": false,
            "cambi": false,
            "ssim": true,
            "ssimulacra2": true
        }));
        assert!(validate_flow_graph(&rust_only).is_ok());
        let caps_no_vmaf = NodeCapabilities {
            ffmpeg_version: Some("ffmpeg 6.0".into()),
            ffprobe_version: Some("ffprobe 6.0".into()),
            vmaf_version: None,
            ..Default::default()
        };
        assert!(flow_node_has_required_tools(&rust_only, &caps_no_vmaf));

        // VMAF NEG enabled -> requires vmaf binary
        let with_vmaf = make_graph(json!({
            "vmafNeg": true,
            "cambi": false,
            "ssim": false,
            "ssimulacra2": false
        }));
        assert!(!flow_node_has_required_tools(&with_vmaf, &caps_no_vmaf));
        let caps_with_vmaf = NodeCapabilities {
            vmaf_version: Some("vmaf 3.0".into()),
            ..caps_no_vmaf
        };
        assert!(flow_node_has_required_tools(&with_vmaf, &caps_with_vmaf));

        // Reject invalid check_quality_metric operator (e.g. "<=" instead of "lte")
        let bad_op_graph = FlowGraph {
            nodes: vec![
                FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "Input".into(),
                    position: FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                FlowNode {
                    id: "n2".into(),
                    block_type: "check_quality_metric".into(),
                    label: "Check CAMBI".into(),
                    position: FlowPosition { x: 200.0, y: 0.0 },
                    config: json!({
                        "metric": "cambi",
                        "stat": "mean",
                        "operator": "<=",
                        "threshold": 5.0
                    })
                    .as_object()
                    .cloned()
                    .unwrap(),
                },
            ],
            edges: vec![FlowEdge {
                id: "e1".into(),
                source: "n1".into(),
                source_handle: "out".into(),
                target: "n2".into(),
                target_handle: "in".into(),
            }],
        };
        assert!(validate_flow_graph(&bad_op_graph).is_err());

        // Simulator warns when check_quality_metric follows an external plugin after measure_quality
        let plugin_between = FlowGraph {
            nodes: vec![
                FlowNode {
                    id: "n1".into(),
                    block_type: "input_file".into(),
                    label: "Input".into(),
                    position: FlowPosition { x: 0.0, y: 0.0 },
                    config: serde_json::Map::new(),
                },
                FlowNode {
                    id: "n2".into(),
                    block_type: "measure_quality".into(),
                    label: "Measure".into(),
                    position: FlowPosition { x: 200.0, y: 0.0 },
                    config: json!({ "vmafNeg": false, "cambi": false, "ssim": true, "ssimulacra2": false })
                        .as_object()
                        .cloned()
                        .unwrap(),
                },
                FlowNode {
                    id: "n3".into(),
                    block_type: "external_plugin".into(),
                    label: "Plugin".into(),
                    position: FlowPosition { x: 400.0, y: 0.0 },
                    config: json!({ "pluginSlug": "my-plugin" }).as_object().cloned().unwrap(),
                },
                FlowNode {
                    id: "n4".into(),
                    block_type: "check_quality_metric".into(),
                    label: "Check SSIM".into(),
                    position: FlowPosition { x: 600.0, y: 0.0 },
                    config: json!({ "metric": "ssim", "stat": "mean", "operator": "gte", "threshold": 0.95 })
                        .as_object()
                        .cloned()
                        .unwrap(),
                },
            ],
            edges: vec![
                FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "done".into(), target: "n3".into(), target_handle: "in".into() },
                FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "pass".into(), target: "n4".into(), target_handle: "in".into() },
            ],
        };
        let sim = simulate_flow(&plugin_between, &sample_file("h264", "/tmp/a.mp4"), "/tmp", &caps_with_vmaf).unwrap();
        assert!(
            sim.warnings.iter().any(|w| w.contains("remeasurement will be required")),
            "expected post-plugin metric invalidation warning, got {:?}",
            sim.warnings
        );
    }

    #[tokio::test]
    async fn end_to_end_quality_gated_flow_executes_and_attaches_metrics() {
        if Command::new("ffmpeg").arg("-version").output().await.is_err() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let src_path = dir.path().join("sample.mp4");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();

        let status = Command::new("ffmpeg")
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
                "12",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&src_path)
            .status()
            .await
            .unwrap();
        assert!(status.success());

        let orig_size = std::fs::metadata(&src_path).unwrap().len() as i64;
        let mut mf = sample_file("h264", src_path.to_str().unwrap());
        mf.duration_secs = Some(1.0);
        mf.video_width = Some(320);
        mf.video_height = Some(180);
        let lib = Library {
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![dir.path().to_string_lossy().into()],
            cache_dir: cache_dir.to_string_lossy().into(),
            output_dir: None,
            container_filter: vec!["mp4".into(), "mkv".into()],
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 0,
            paused: false,
            staging_mode: true,
            schedule: vec![true; 168],
            health_check_mode: HealthCheckMode::Quick,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        let has_vmaf = helm_media::resolve_vmaf_binary().is_some();
        let mut tpl = default_flow_templates()
            .into_iter()
            .find(|t| t.name.contains("Quality-Gated"))
            .expect("quality-gated template should exist");

        // Force fast CPU encode & full clip measurement on 1s synthetic clip
        for n in &mut tpl.graph.nodes {
            if n.block_type == "ffmpeg_begin" {
                n.config.insert("hwAccel".into(), json!("cpu"));
            } else if n.block_type == "ffmpeg_video" {
                n.config.insert("codec".into(), json!("h264"));
                n.config.insert("quality".into(), json!(22));
                n.config.insert("preset".into(), json!("ultrafast"));
            } else if n.block_type == "measure_quality" {
                n.config.insert("vmafNeg".into(), json!(has_vmaf));
                n.config.insert("cambi".into(), json!(has_vmaf));
                n.config.insert("ssim".into(), json!(true));
                n.config.insert("ssimulacra2".into(), json!(true));
                n.config.insert("samplingMode".into(), json!("full"));
                n.config.insert("ssimulacra2Stride".into(), json!(6));
            } else if n.block_type == "check_quality_metric" {
                n.config.insert("metric".into(), json!("ssim"));
                n.config.insert("stat".into(), json!("mean"));
                n.config.insert("operator".into(), json!("gte"));
                n.config.insert("threshold".into(), json!(0.85));
            }
        }

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let outcome = execute_flow(
            "quality-pass-job",
            &tpl.graph,
            &mf,
            &lib,
            orig_size,
            &NodeCapabilities::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();

        match outcome {
            FlowExecutionOutcome::Stage {
                cache_file,
                quality_metrics,
                ..
            } => {
                assert!(cache_file.exists());
                let qm = quality_metrics.expect("stage outcome should carry quality metrics");
                assert!(qm.ssim.is_some());
                assert!(qm.ssimulacra2.is_some());
                if has_vmaf {
                    assert!(qm.vmaf_neg.is_some());
                    assert!(qm.cambi.is_some());
                }
            }
            other => panic!("Expected Stage outcome with quality metrics, got {other:?}"),
        }

        // Now raise threshold to impossible 0.999999 and verify Fail still carries quality_metrics!
        for n in &mut tpl.graph.nodes {
            if n.block_type == "check_quality_metric" {
                n.config.insert("threshold".into(), json!(0.999999));
            }
        }
        let (ptx2, _prx2) = mpsc::unbounded_channel();
        let (ltx2, _lrx2) = mpsc::unbounded_channel();
        let (_ctx2, crx2) = watch::channel(false);

        let fail_outcome = execute_flow(
            "quality-fail-job",
            &tpl.graph,
            &mf,
            &lib,
            orig_size,
            &NodeCapabilities::default(),
            ptx2,
            ltx2,
            crx2,
        )
        .await
        .unwrap();

        match fail_outcome {
            FlowExecutionOutcome::Fail {
                quality_metrics, ..
            } => {
                assert!(
                    quality_metrics.is_some(),
                    "failed quality-gated job should preserve measured quality metrics"
                );
            }
            other => panic!("Expected Fail outcome when threshold unmet, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn end_to_end_track_cleanup_filters_reorders_synthesizes_compat_and_cleans_metadata() {
        if Command::new("ffmpeg").arg("-version").output().await.is_err() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let src_path = dir.path().join("multi_track.mkv");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();

        // Create a 1-second MKV with:
        // - Video (h264)
        // - Audio 0: Spanish commentary stereo (ac3)
        // - Audio 1: English 5.1 surround (ac3)
        // - Container title: "Movie.2026.2160p.REMUX-GRP"
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x120:rate=24:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=channel_layout=5.1:sample_rate=48000:duration=1",
                "-map",
                "0:v:0",
                "-map",
                "1:a:0",
                "-map",
                "2:a:0",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a:0",
                "ac3",
                "-ac:a:0",
                "2",
                "-c:a:1",
                "ac3",
                "-ac:a:1",
                "6",
                "-metadata",
                "title=Movie.2026.2160p.REMUX-GRP",
                "-metadata:s:a:0",
                "language=spa",
                "-metadata:s:a:0",
                "title=Spanish Commentary",
                "-disposition:a:0",
                "default+comment",
                "-metadata:s:a:1",
                "language=eng",
                "-metadata:s:a:1",
                "title=English 5.1",
                "-disposition:a:1",
                "0",
            ])
            .arg(&src_path)
            .status()
            .await
            .unwrap();
        assert!(status.success());

        let src_probe = probe_file(&src_path).await.unwrap();
        let src_inv = parse_track_inventory(&src_probe.raw_json);
        assert!(src_inv.has_container_title);
        assert_eq!(src_inv.audio.len(), 2);
        assert!(is_missing_compat_track(
            &src_inv,
            CompatTrackMode::AacStereo,
            &["eng".into()]
        ));

        let orig_size = std::fs::metadata(&src_path).unwrap().len() as i64;
        let mut mf = sample_file("h264", src_path.to_str().unwrap());
        mf.extension = "mkv".into();
        mf.duration_secs = Some(1.0);
        mf.video_width = Some(160);
        mf.video_height = Some(120);
        mf.probe_json = Some(src_probe.raw_json.clone());

        let lib = Library {
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![dir.path().to_string_lossy().into()],
            cache_dir: cache_dir.to_string_lossy().into(),
            output_dir: None,
            container_filter: vec!["mkv".into()],
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 0,
            paused: false,
            staging_mode: true,
            schedule: vec![true; 168],
            health_check_mode: HealthCheckMode::Quick,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        let tpl = default_flow_templates()
            .into_iter()
            .find(|t| t.name.contains("Track Cleanup"))
            .expect("track cleanup template should exist");

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let outcome = execute_flow(
            "track-cleanup-job",
            &tpl.graph,
            &mf,
            &lib,
            orig_size,
            &NodeCapabilities::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();

        match outcome {
            FlowExecutionOutcome::Stage {
                cache_file, probe, ..
            } => {
                assert!(cache_file.exists());
                let out_inv = parse_track_inventory(&probe.raw_json);
                assert!(
                    !out_inv.has_container_title,
                    "noisy container title should be cleared"
                );
                // Track 0: original English 5.1 AC3 copied & set default
                // Track 1: synthesized English 2.0 AAC Stereo compat track (Spanish commentary dropped!)
                assert_eq!(out_inv.audio.len(), 2, "expected 2 English tracks: {:?}", out_inv.audio);
                assert_eq!(out_inv.audio[0].normalized_language(), "eng");
                assert_eq!(out_inv.audio[0].channels, 6);
                assert_eq!(out_inv.audio[0].codec, "ac3");
                assert!(out_inv.audio[0].is_default);
                assert_eq!(
                    out_inv.audio[0].title.as_deref(),
                    Some("English 5.1 (AC3)")
                );

                assert_eq!(out_inv.audio[1].normalized_language(), "eng");
                assert_eq!(out_inv.audio[1].channels, 2);
                assert_eq!(out_inv.audio[1].codec, "aac");
                assert!(!out_inv.audio[1].is_default);
                assert_eq!(
                    out_inv.audio[1].title.as_deref(),
                    Some("English Stereo (AAC)")
                );
                assert!(!is_missing_compat_track(
                    &out_inv,
                    CompatTrackMode::AacStereo,
                    &["eng".into()]
                ));
            }
            other => panic!("Expected Stage outcome from track cleanup template, got {other:?}"),
        }
    }
}
