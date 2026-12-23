use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use helm_core::{
    FlowGraph, FlowNode, FlowRecord, FlowSimulationResult, HealthCheckMode, HealthCheckPolicy,
    HealthHwBackend, HwAccelPreference, Library, MediaEngine, MediaFile, NodeCapabilities,
    NodeHealthCheckConfig, PluginRecord, QualityMetricsSummary, QuickHealthEngine, SimulatedStep,
    TranscodeProfile,
};
use helm_media::{
    build_ffmpeg_command_with_tracks, build_loudnorm_filter, build_mkvpropedit_command,
    build_transcode_command, detect_black_bars_crop, inspect_video_metadata,
    is_live_size_limit_exceeded, is_missing_compat_track, measure_loudnorm_pass1_stream,
    measure_video_quality, normalize_subtitle_codec, parse_language_list, parse_track_inventory,
    probe_file, resolve_ffmpeg_video_encoder, resolve_health_hw_decoder, resolve_track_mapping,
    run_health_check_with_options, run_mkvpropedit, run_transcode, run_transcode_with_guard,
    verify_output_file, AudioTrackFilterConfig, CompatPlacement, CompatTrackMode, CropRect,
    HealthCheckRunOptions, LiveSizeGuard, LoudnormMeasurement, LoudnormParams, MediaProbeSummary,
    MetadataCleanupConfig, MkvPropEditOptions, OutputPlan, QualityMeasureOptions, RunProgress,
    SamplingMode, SubtitleDefaultMode, SubtitleTrackFilterConfig, TrackInventory,
    TrackProcessingPlan, VideoMetadataDetails,
};
use regex::RegexBuilder;
use serde_json::json;
use tokio::fs;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::catalog::{
    parse_hw_pref, validate_flow_graph, validate_flow_references, MAX_SUBFLOW_DEPTH,
};
use crate::flow_conditions::{
    eval_check_audio_codec, eval_check_file_age, eval_check_hdr, eval_check_media_property,
    eval_check_media_type, eval_check_processing_state, eval_check_resolution,
    eval_check_streams_count, eval_check_video_codec, eval_video_bitrate_all_streams,
};
use crate::flow_ffmpeg::{
    is_audio_only_container, parse_audio_extras, parse_audio_track_extras, parse_ensure_audio_node,
    parse_loudnorm_extras, parse_metadata_extras, parse_stream_remove_node,
    parse_stream_reorder_node, parse_subtitle_track_extras, parse_video_extras,
    plan_and_build_flow_ffmpeg, resolve_target_container, verify_flow_ffmpeg_output,
    AudioEncodingExtras, AudioTrackExtras, EnsureAudioRule, FlowFfmpegBuildInput, LoudnormExtras,
    MetadataExtras, StreamRemoveRule, StreamReorderConfig, SubtitleTrackExtras, VideoEncodingExtras,
};
use crate::media_ops::{
    build_handbrake_command_extended, build_mkvpropedit_command_with_chapters,
    extract_subtitles_to_srt, import_subtitle_sidecars, is_live_size_band_exceeded,
    lookup_original_language, run_transcode_with_size_band, validate_and_tokenize_handbrake_args,
    LiveSizeBandGuard,
};
use crate::plugins::{run_hosted_plugin, PluginExecutionInput, PluginFileContext, PluginHost};

const MAX_FLOW_STEPS: usize = 400;

#[derive(Debug, Clone, Copy)]
struct QualityAdjustment {
    offset: i32,
    min: u8,
    max: u8,
}

impl QualityAdjustment {
    fn apply(self, base_quality: u8) -> u8 {
        if self.offset == 0 {
            return base_quality;
        }
        (base_quality as i32 + self.offset).clamp(self.min as i32, self.max as i32) as u8
    }

    fn compose(
        outer: Option<QualityAdjustment>,
        inner_offset: i32,
        inner_min: u8,
        inner_max: u8,
    ) -> QualityAdjustment {
        let total_offset = outer
            .map(|o| o.offset.saturating_add(inner_offset))
            .unwrap_or(inner_offset);
        QualityAdjustment {
            offset: total_offset,
            min: inner_min,
            max: inner_max,
        }
    }
}

fn compute_stepdown_ladder(
    start_q: u8,
    step: i32,
    min_q: u8,
    max_q: u8,
    max_attempts: usize,
) -> Vec<u8> {
    let clamped_start = start_q.clamp(min_q, max_q);
    let mut ladder = Vec::with_capacity(max_attempts);
    let mut cur = clamped_start;
    for _ in 0..max_attempts {
        ladder.push(cur);
        let next = (cur as i32 + step).clamp(min_q as i32, max_q as i32) as u8;
        if next == cur {
            break;
        }
        cur = next;
    }
    ladder
}

fn is_better_metric_score(candidate: f64, incumbent: f64, op: &str) -> bool {
    match op {
        "lte" | "lt" => candidate < incumbent,
        _ => candidate > incumbent,
    }
}

fn evaluate_quality_threshold(
    summary: &QualityMetricsSummary,
    metric: &str,
    stat: &str,
    op: &str,
    threshold: f64,
) -> Result<(bool, Option<f64>, String)> {
    let (label, stats_opt) = match metric {
        "vmaf_neg" => ("VMAF NEG", summary.vmaf_neg.as_ref()),
        "ssimulacra2" => ("SSIMULACRA2", summary.ssimulacra2.as_ref()),
        "ssim" => ("SSIM", summary.ssim.as_ref()),
        "cambi" => ("CAMBI", summary.cambi.as_ref()),
        other => return Err(anyhow!("Unsupported quality metric '{other}'")),
    };
    let Some(stats) = stats_opt else {
        return Ok((
            false,
            None,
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
        ok,
        Some(actual),
        format!("{label} ({stat}) = {fmt_val} {op} {threshold} -> {ok}"),
    ))
}

fn stepdown_measure_options(
    node: &FlowNode,
    metric: &str,
    cache_dir: &Path,
) -> Result<QualityMeasureOptions> {
    let (vmaf_neg, cambi, ssim, ssimulacra2) = match metric {
        "vmaf_neg" | "cambi" => (true, true, true, false),
        "ssim" => (false, false, true, false),
        "ssimulacra2" => (false, false, false, true),
        other => return Err(anyhow!("Unsupported quality metric '{other}'")),
    };
    Ok(QualityMeasureOptions {
        vmaf_neg,
        cambi,
        ssim,
        ssimulacra2,
        sampling_mode: SamplingMode::from_str_strict(cfg_str(node, "samplingMode", "segments"))?,
        sample_segments: cfg_f64(node, "sampleSegments", 5.0).clamp(1.0, 20.0) as u32,
        segment_secs: cfg_f64(node, "segmentSecs", 5.0).clamp(1.0, 60.0),
        subsample_n: cfg_f64(node, "subsampleN", 10.0).clamp(1.0, 120.0) as u32,
        ssimulacra2_stride: cfg_f64(node, "ssimulacra2Stride", 5.0).clamp(1.0, 60.0) as u32,
        vmaf_model: cfg_str(node, "vmafModel", "auto").to_string(),
        scratch_dir: Some(cache_dir.to_path_buf()),
        ..Default::default()
    })
}

#[derive(Debug, Clone)]
struct FfmpegHdrOptions {
    hdr_mode: String,
    tonemap_algo: String,
    deinterlace: String,
    ten_bit_policy: String,
    tune: String,
}

#[derive(Debug, Clone)]
struct FfmpegLoudnormState {
    params: LoudnormParams,
    fallback_audio_mode: String,
    /// Per output audio stream measurements (output index 0, 1, ...). Empty when unmeasured/single-pass.
    per_stream_measured: Vec<Option<LoudnormMeasurement>>,
    has_audio: bool,
    extras: LoudnormExtras,
}

#[derive(Debug, Clone)]
struct FfmpegAutoCropState {
    limit: u32,
    min_crop_px: u32,
    sample_count: u32,
    resolved_crop: Option<CropRect>,
}

#[derive(Debug, Clone, Copy)]
struct FfmpegLiveSizeGuardState {
    max_ratio_pct: f64,
    min_ratio_pct: f64,
    min_progress_pct: f64,
}

#[derive(Debug, Clone)]
struct FfmpegBuilderState {
    builder_active: bool,
    container: String,
    force_conform: bool,
    preserve_data_streams: bool,
    hw_accel: HwAccelPreference,
    codec: String,
    quality: u8,
    quality_adjusted_by_retry: bool,
    preset: String,
    max_height: i64,
    video_extras: VideoEncodingExtras,
    audio_mode: String,
    audio_extras: AudioEncodingExtras,
    ensure_audio_rules: Vec<EnsureAudioRule>,
    strip_subtitles: bool,
    input_args: Vec<String>,
    extra_args: Vec<String>,
    track_plan: TrackProcessingPlan,
    audio_track_extras: AudioTrackExtras,
    subtitle_track_extras: SubtitleTrackExtras,
    metadata_extras: MetadataExtras,
    remove_rules: Vec<StreamRemoveRule>,
    reorder: Option<StreamReorderConfig>,
    hdr_options: Option<FfmpegHdrOptions>,
    loudnorm: Option<FfmpegLoudnormState>,
    auto_crop: Option<FfmpegAutoCropState>,
    live_size_guard: Option<FfmpegLiveSizeGuardState>,
}

impl Default for FfmpegBuilderState {
    fn default() -> Self {
        Self {
            builder_active: false,
            container: "mkv".to_string(),
            force_conform: false,
            preserve_data_streams: false,
            hw_accel: HwAccelPreference::Auto,
            codec: "hevc".to_string(),
            quality: 24,
            quality_adjusted_by_retry: false,
            preset: "medium".to_string(),
            max_height: 0,
            video_extras: VideoEncodingExtras::default(),
            audio_mode: "copy".to_string(),
            audio_extras: AudioEncodingExtras::default(),
            ensure_audio_rules: Vec::new(),
            strip_subtitles: false,
            input_args: Vec::new(),
            extra_args: Vec::new(),
            track_plan: TrackProcessingPlan::default(),
            audio_track_extras: AudioTrackExtras::default(),
            subtitle_track_extras: SubtitleTrackExtras::default(),
            metadata_extras: MetadataExtras::default(),
            remove_rules: Vec::new(),
            reorder: None,
            hdr_options: None,
            loudnorm: None,
            auto_crop: None,
            live_size_guard: None,
        }
    }
}

impl FfmpegBuilderState {
    fn uses_extended_planner(&self) -> bool {
        self.force_conform
            || self.preserve_data_streams
            || !matches!(self.container.as_str(), "mkv" | "mp4")
            || self.codec.eq_ignore_ascii_case("vp9")
            || self.video_extras.is_active()
            || self.audio_extras.is_active(&self.audio_mode)
            || !self.ensure_audio_rules.is_empty()
            || !self.input_args.is_empty()
            || self.audio_track_extras.is_active()
            || self.subtitle_track_extras.is_active()
            || self.metadata_extras.is_active()
            || !self.remove_rules.is_empty()
            || self.reorder.is_some()
            || self.loudnorm.as_ref().is_some_and(|l| l.extras.is_active())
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
        self.has_custom_pix_fmt()
            || self.has_custom_color_flag("-color_trc")
            || self.has_custom_color_flag("-color_primaries")
            || self.has_custom_color_flag("-colorspace")
    }

    fn has_custom_pix_fmt(&self) -> bool {
        self.extra_args
            .iter()
            .any(|a| a == "-pix_fmt" || a.starts_with("-pix_fmt:"))
    }

    fn has_custom_color_flag(&self, flag: &str) -> bool {
        let prefix = format!("{flag}:");
        self.extra_args
            .iter()
            .any(|a| a == flag || a.starts_with(&prefix))
    }

    fn has_custom_audio_args(&self) -> bool {
        self.extra_args.iter().any(|a| {
            matches!(a.as_str(), "-c:a" | "-acodec" | "-codec:a" | "-an" | "-map")
                || a.starts_with("-c:a:")
                || a.starts_with("-codec:a:")
        })
    }

    fn has_custom_audio_codec(&self) -> bool {
        self.extra_args.iter().any(|a| {
            matches!(a.as_str(), "-c:a" | "-acodec" | "-codec:a" | "-an")
                || a.starts_with("-c:a:")
                || a.starts_with("-codec:a:")
        })
    }

    fn has_custom_audio_copy(&self) -> bool {
        let mut i = 0;
        while i < self.extra_args.len() {
            let a = self.extra_args[i].as_str();
            if (matches!(a, "-c:a" | "-acodec" | "-codec:a")
                || a.starts_with("-c:a:")
                || a.starts_with("-codec:a:"))
                && self
                    .extra_args
                    .get(i + 1)
                    .is_some_and(|v| v.eq_ignore_ascii_case("copy"))
            {
                return true;
            }
            i += 1;
        }
        false
    }

    #[cfg(test)]
    fn to_profile(
        &self,
        source_height: Option<i64>,
        duration_tol_pct: f64,
    ) -> Result<TranscodeProfile> {
        self.to_profile_with_context(
            source_height,
            None,
            None,
            &VideoMetadataDetails::default(),
            &NodeCapabilities::default(),
            duration_tol_pct,
        )
    }

    fn to_profile_with_context(
        &self,
        source_height: Option<i64>,
        source_video_codec: Option<&str>,
        source_bit_depth: Option<i64>,
        source_meta: &VideoMetadataDetails,
        caps: &NodeCapabilities,
        duration_tol_pct: f64,
    ) -> Result<TranscodeProfile> {
        if self.track_plan.is_active() && self.extra_args.iter().any(|a| a == "-map") {
            return Err(anyhow!(
                "Cannot combine FFmpeg Track Filter blocks with custom -map arguments in FFmpeg Extra Output Args"
            ));
        }

        let is_copy = self.codec.eq_ignore_ascii_case("copy");
        let mut extra = self.extra_args.clone();
        let mut vf_parts: Vec<String> = Vec::new();
        let (resolved_vcodec, _) = resolve_ffmpeg_video_encoder(&self.codec, self.hw_accel, caps);

        if let Some(hdr) = &self.hdr_options {
            let hdr_mode = hdr.hdr_mode.as_str();
            let is_dv5 = source_meta.has_dolby_vision && source_meta.dv_profile == Some(5);

            if hdr_mode == "strip_dv_to_hdr10" && is_dv5 {
                return Err(anyhow!(
                    "Cannot strip Dolby Vision RPU from Dolby Vision Profile 5 (no HDR10 base layer); route Profile 5 separately via Check HDR"
                ));
            }
            if hdr_mode == "tonemap_sdr" && is_dv5 {
                return Err(anyhow!(
                    "Dolby Vision Profile 5 uses proprietary IPTPQc2 color space and cannot be tone-mapped with standard zscale; route Profile 5 separately via Check HDR"
                ));
            }

            if is_copy {
                if hdr_mode == "strip_dv_to_hdr10" {
                    let src_is_hevc = source_video_codec
                        .map(|c| matches!(c.to_ascii_lowercase().as_str(), "hevc" | "h265"))
                        .unwrap_or(false);
                    if src_is_hevc {
                        extra.extend([
                            "-bsf:v".to_string(),
                            "filter_units=remove_types=62|63".to_string(),
                        ]);
                    }
                }
            } else {
                // 1. Deinterlacing filter
                match hdr.deinterlace.as_str() {
                    "auto_if_interlaced" if source_meta.is_interlaced => {
                        vf_parts.push("bwdif=mode=send_frame:parity=auto:deint=interlaced".into());
                    }
                    "force_bwdif" => {
                        vf_parts.push("bwdif=mode=send_frame".into());
                    }
                    "force_yadif" => {
                        vf_parts.push("yadif=mode=send_frame".into());
                    }
                    _ => {}
                }

                // 1b. Auto black-bar crop (after deinterlace, before tonemap/scale)
                if let Some(crop) = self
                    .auto_crop
                    .as_ref()
                    .and_then(|c| c.resolved_crop.as_ref())
                {
                    vf_parts.push(crop.as_vf_filter());
                }

                // 2. HDR -> SDR tone mapping filter
                let tonemapping = hdr_mode == "tonemap_sdr" && source_meta.is_any_hdr();
                if tonemapping {
                    let algo = match hdr.tonemap_algo.as_str() {
                        "mobius" | "reinhard" | "clip" => hdr.tonemap_algo.as_str(),
                        _ => "hable",
                    };
                    vf_parts.push(format!(
                        "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap={algo}:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
                    ));
                }

                // 3. Color tags & pixel format — check each flag independently so a custom
                //    `-pix_fmt` never suppresses BT.709 tone-map color tags (or vice versa).
                let has_custom_primaries = self.has_custom_color_flag("-color_primaries");
                let has_custom_trc = self.has_custom_color_flag("-color_trc");
                let has_custom_colorspace = self.has_custom_color_flag("-colorspace");
                let has_custom_pix_fmt = self.has_custom_pix_fmt();

                if tonemapping {
                    if !has_custom_primaries {
                        extra.extend(["-color_primaries".into(), "bt709".into()]);
                    }
                    if !has_custom_trc {
                        extra.extend(["-color_trc".into(), "bt709".into()]);
                    }
                    if !has_custom_colorspace {
                        extra.extend(["-colorspace".into(), "bt709".into()]);
                    }
                } else if matches!(hdr_mode, "preserve_hdr" | "strip_dv_to_hdr10")
                    && source_meta.is_any_hdr()
                {
                    let primaries = source_meta
                        .color_primaries
                        .as_deref()
                        .unwrap_or("bt2020");
                    let transfer = source_meta.color_transfer.as_deref().unwrap_or(
                        if source_meta.has_hlg && !source_meta.has_hdr10 {
                            "arib-std-b67"
                        } else {
                            "smpte2084"
                        },
                    );
                    let space = source_meta.color_space.as_deref().unwrap_or("bt2020nc");
                    if !has_custom_primaries {
                        extra.extend(["-color_primaries".into(), primaries.to_string()]);
                    }
                    if !has_custom_trc {
                        extra.extend(["-color_trc".into(), transfer.to_string()]);
                    }
                    if !has_custom_colorspace {
                        extra.extend(["-colorspace".into(), space.to_string()]);
                    }
                }

                if !has_custom_pix_fmt {
                    let is_hevc_or_av1 = matches!(
                        normalize_codec(&self.codec.to_ascii_lowercase()),
                        "hevc" | "av1"
                    );
                    let want_10bit = match hdr.ten_bit_policy.as_str() {
                        "force_8bit" => false,
                        "force_10bit" => is_hevc_or_av1 && !tonemapping,
                        _ => {
                            is_hevc_or_av1
                                && !tonemapping
                                && (source_meta.is_any_hdr() || source_bit_depth.unwrap_or(8) >= 10)
                        }
                    };
                    if want_10bit {
                        let pf = if resolved_vcodec.ends_with("_nvenc")
                            || resolved_vcodec.ends_with("_vaapi")
                            || resolved_vcodec.ends_with("_qsv")
                            || resolved_vcodec.ends_with("_amf")
                            || resolved_vcodec.ends_with("_videotoolbox")
                        {
                            "p010le"
                        } else {
                            "yuv420p10le"
                        };
                        extra.extend(["-pix_fmt".into(), pf.to_string()]);
                    } else if hdr.ten_bit_policy == "force_8bit" {
                        extra.extend(["-pix_fmt".into(), "yuv420p".into()]);
                    }
                }

                // 4. Encoder tune (only on compatible software encoders)
                if hdr.tune != "none" {
                    let tune_ok = match resolved_vcodec.as_str() {
                        "libx264" => matches!(
                            hdr.tune.as_str(),
                            "film" | "animation" | "grain" | "fastdecode"
                        ),
                        "libx265" => matches!(
                            hdr.tune.as_str(),
                            "animation" | "grain" | "fastdecode"
                        ),
                        _ => false,
                    };
                    if tune_ok {
                        extra.extend(["-tune".into(), hdr.tune.clone()]);
                    }
                }
            }
        }

        // Auto black-bar crop when HDR options block was not used
        if !is_copy && self.hdr_options.is_none() {
            if let Some(crop) = self
                .auto_crop
                .as_ref()
                .and_then(|c| c.resolved_crop.as_ref())
            {
                vf_parts.push(crop.as_vf_filter());
            }
        }

        let effective_height = if !is_copy {
            self.auto_crop
                .as_ref()
                .and_then(|c| c.resolved_crop.as_ref())
                .map(|c| c.height as i64)
                .or(source_height)
        } else {
            source_height
        };

        if !is_copy && self.max_height > 0 {
            if self.filter_complex_kind() == FilterComplexKind::VideoOrUnknown {
                return Err(anyhow!(
                    "Cannot combine maxHeight ({}p) with a video or script -filter_complex graph; set maxHeight to 0 and include scaling in -filter_complex",
                    self.max_height
                ));
            }
            if effective_height.is_some_and(|h| h > self.max_height) && !self.has_custom_video_scale() {
                vf_parts.push(format!("scale=-2:{}", self.max_height));
            }
        }

        if !vf_parts.is_empty() {
            if self.filter_complex_kind() == FilterComplexKind::VideoOrUnknown {
                return Err(anyhow!(
                    "Cannot combine FFmpeg HDR/Deinterlace/Crop/Scale video filters with a video -filter_complex graph"
                ));
            }
            // Merge cleanly with any existing -vf / -filter:v in extra_args into a single -vf flag.
            let mut merged_extra: Vec<String> = Vec::with_capacity(extra.len() + 2);
            let mut existing_vf: Vec<String> = Vec::new();
            let mut i = 0;
            while i < extra.len() {
                if (extra[i] == "-vf" || extra[i] == "-filter:v") && i + 1 < extra.len() {
                    let v = extra[i + 1].trim();
                    if !v.is_empty() {
                        existing_vf.push(v.to_string());
                    }
                    i += 2;
                    continue;
                }
                merged_extra.push(extra[i].clone());
                i += 1;
            }
            vf_parts.extend(existing_vf);
            merged_extra.push("-vf".to_string());
            merged_extra.push(vf_parts.join(","));
            extra = merged_extra;
        }

        let mut effective_audio_mode = self.audio_mode.clone();
        if let Some(ln) = &self.loudnorm {
            if ln.has_audio {
                if self.filter_complex_kind() != FilterComplexKind::None {
                    return Err(anyhow!(
                        "Cannot combine FFmpeg Audio Loudness Normalization with a custom -filter_complex graph"
                    ));
                }
                if self.has_custom_audio_copy() {
                    return Err(anyhow!(
                        "Cannot combine FFmpeg Audio Loudness Normalization with custom audio stream copy (-c:a copy)"
                    ));
                }
                let mut merged_extra: Vec<String> = Vec::with_capacity(extra.len() + 4);
                let mut existing_af: Vec<String> = Vec::new();
                let mut i = 0;
                while i < extra.len() {
                    if (extra[i] == "-af" || extra[i] == "-filter:a") && i + 1 < extra.len() {
                        let v = extra[i + 1].trim();
                        if !v.is_empty() {
                            existing_af.push(v.to_string());
                        }
                        i += 2;
                        continue;
                    }
                    merged_extra.push(extra[i].clone());
                    i += 1;
                }
                if ln.per_stream_measured.len() > 1 {
                    // Emit independent per-stream loudnorm filters so multi-track movies never
                    // apply track 0's gain measurements to commentary or secondary languages.
                    for (out_idx, meas) in ln.per_stream_measured.iter().enumerate() {
                        let mut parts = existing_af.clone();
                        parts.push(build_loudnorm_filter(&ln.params, meas.as_ref()));
                        merged_extra.push(format!("-filter:a:{out_idx}"));
                        merged_extra.push(parts.join(","));
                    }
                } else {
                    let single_meas = ln.per_stream_measured.first().and_then(|m| m.as_ref());
                    let mut parts = existing_af;
                    parts.push(build_loudnorm_filter(&ln.params, single_meas));
                    merged_extra.push("-af".to_string());
                    merged_extra.push(parts.join(","));
                }
                extra = merged_extra;

                if effective_audio_mode.eq_ignore_ascii_case("copy")
                    && !self.has_custom_audio_codec()
                {
                    effective_audio_mode = ln.fallback_audio_mode.clone();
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
            audio_mode: effective_audio_mode,
            strip_subtitles: self.strip_subtitles,
            strip_attachments: false,
            skip_if_already_target_codec: false,
            reject_if_larger: false, // Handled explicitly by compare_output_size block in flows
            duration_tolerance_pct: duration_tol_pct,
            duration_tolerance_secs: None,
            bilingual_episode: false,
            extra_args: extra,
            handbrake_preset: None,
            mkv_keep_languages: vec![],
            ..Default::default()
        })
    }
}

#[derive(Debug, Clone)]
struct WorkingState {
    pending_subtitles: helm_media::subtitles::PendingSubtitles,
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
            pending_subtitles: Default::default(),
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

    async fn live_probe(&mut self) -> Result<&MediaProbeSummary> {
        if self.latest_probe.is_none() {
            let probe = probe_file(&self.path).await?;
            self.audio_codecs = probe.audio_codecs.clone();
            self.current_probe_json = Some(probe.raw_json.clone());
            self.latest_probe = Some(probe);
        }
        Ok(self.latest_probe.as_ref().expect("live probe populated"))
    }

    fn video_metadata(&self) -> VideoMetadataDetails {
        let raw = self
            .latest_probe
            .as_ref()
            .map(|p| &p.raw_json)
            .or(self.current_probe_json.as_ref());
        let mut details = inspect_video_metadata(raw);
        if details.duration_secs.is_none() {
            details.duration_secs = self.duration_secs;
        }
        if !details.is_any_hdr() {
            if let Some(hdr) = self.hdr_format.as_deref() {
                let lower = hdr.to_ascii_lowercase();
                if lower.contains("dolby") {
                    details.has_dolby_vision = true;
                }
                if lower.contains("hdr10+") {
                    details.has_hdr10_plus = true;
                    details.has_hdr10 = true;
                } else if lower.contains("hdr10") {
                    details.has_hdr10 = true;
                } else if lower.contains("hlg") {
                    details.has_hlg = true;
                }
            }
        }
        details
    }

    fn apply_in_place_probed(&mut self, size_bytes: i64, probe: MediaProbeSummary) {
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

#[derive(Debug, Clone)]
pub struct InPlaceSourceMutation {
    pub size_bytes: i64,
    pub mtime_ms: i64,
    pub probe: Option<MediaProbeSummary>,
    pub last_command: Option<String>,
}

async fn snapshot_path_identity(path: &Path) -> Result<(i64, i64)> {
    let meta = fs::metadata(path).await?;
    Ok(metadata_identity(&meta))
}

async fn verify_in_place_source(
    path: &Path,
    expected: Option<(i64, i64)>,
    skip_hardlinks: bool,
) -> Result<(i64, i64)> {
    let (meta, links) = helm_media::source_metadata(path, skip_hardlinks).await?;
    if links.is_some() {
        return Err(anyhow!("Source has multiple hardlinks. Refusing direct in-place MKVPropEdit."));
    }
    let current = metadata_identity(&meta);
    if let Some(expected) = expected {
        if current != expected {
            return Err(anyhow!(
                "Source file changed on disk (expected size={}/mtime={}, found size={}/mtime={}). Refusing direct in-place MKVPropEdit.",
                expected.0, expected.1, current.0, current.1
            ));
        }
    }
    Ok(current)
}

fn metadata_identity(meta: &std::fs::Metadata) -> (i64, i64) {
    let size = meta.len() as i64;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    (size, mtime_ms)
}

#[derive(Debug, Clone, Default)]
pub struct FlowRuntimeContext {
    pub plugins_dir: Option<PathBuf>,
    /// Shared by all plugin nodes and subflows within this job attempt.
    pub script_launched: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub plugins: HashMap<String, PluginRecord>,
    pub sub_flows: HashMap<String, FlowRecord>,
    /// Global variables defined in System Settings (overridden by library & flow variables).
    pub global_variables: BTreeMap<String, String>,
    /// Tags configured on the currently executing worker node.
    pub node_tags: Vec<String>,
    /// True when executing on the embedded server node (can access credentials/plugins).
    pub is_embedded: bool,
    /// When resuming a mid-flow handoff, start execution at this `require_node_tag` node ID.
    pub resume_from_node_id: Option<String>,
    /// Optional handed-off working cache file `(path, container_ext, is_modified)`.
    pub initial_working_file: Option<(PathBuf, String, bool)>,
    /// Flow variables captured before a mid-flow worker handoff.
    pub initial_flow_variables: serde_json::Map<String, serde_json::Value>,
    /// Quality measurements captured before a mid-flow worker handoff.
    pub initial_quality_metrics: Option<QualityMetricsSummary>,
    /// Flow error message captured before a mid-flow worker handoff (e.g. inside `on_flow_error`).
    pub initial_error_message: Option<String>,
    /// Permitted only on the embedded server when Staging Mode is off and `output_dir` is unset.
    pub allow_in_place_source_edits: bool,
    /// Verified `(size_bytes, mtime_ms)` of the original source file captured at job start so
    /// direct in-place `mkvpropedit` refuses to edit a file that changed externally.
    pub expected_source_identity: Option<(i64, i64)>,
}

impl FlowRuntimeContext {
    // Modified remote handoffs transfer only the checkpoint. The remote file path
    // resolves to that artifact even when the block asks for the original input.
    fn original_input(&self, file: &MediaFile, size: i64) -> Result<WorkingState> {
        anyhow::ensure!(
            self.is_embedded || !matches!(self.initial_working_file, Some((_, _, true))),
            "Original input unavailable after a modified remote handoff. Reset before the handoff or use the embedded worker."
        );
        Ok(WorkingState::from_media_file(file, size))
    }
}

#[derive(Debug)]
pub enum FlowExecutionOutcome {
    Replace {
        subtitles: helm_media::subtitles::PendingSubtitles,
        cache_file: PathBuf,
        target_container: String,
        size_bytes: i64,
        probe: MediaProbeSummary,
        last_command: Option<String>,
        quality_metrics: Option<QualityMetricsSummary>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    InPlaceUpdated {
        size_bytes: i64,
        mtime_ms: i64,
        probe: MediaProbeSummary,
        last_command: Option<String>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    Stage {
        subtitles: helm_media::subtitles::PendingSubtitles,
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
        in_place_mutation: Option<InPlaceSourceMutation>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    Handoff {
        resume_node_id: String,
        required_tags: Vec<String>,
        require_embedded: bool,
        cache_file: Option<PathBuf>,
        target_container: String,
        working_is_modified: bool,
        flow_variables: serde_json::Map<String, serde_json::Value>,
        quality_metrics: Option<QualityMetricsSummary>,
        error_message: Option<String>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
    Fail {
        message: String,
        quality_metrics: Option<QualityMetricsSummary>,
        in_place_mutation: Option<InPlaceSourceMutation>,
        post_webhooks: Vec<PendingWebhook>,
        post_integrations: Vec<PendingIntegration>,
    },
}

fn json_value_to_template_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn resolve_flow_variable(
    key: &str,
    flow_vars: &serde_json::Map<String, serde_json::Value>,
    lib_vars: &BTreeMap<String, String>,
    global_vars: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(v) = flow_vars.get(key) {
        return Some(json_value_to_template_string(v));
    }
    if let Some(v) = lib_vars.get(key) {
        return Some(v.clone());
    }
    if let Some(v) = global_vars.get(key) {
        return Some(v.clone());
    }
    None
}

/// Interpolate `{{...}}` template tokens using flow variables, library variables, global variables,
/// media file metadata, library metadata, and error context. Unrecognized tokens are left untouched.
pub fn interpolate_template(
    input: &str,
    file: &MediaFile,
    library_id: &str,
    library_name: &str,
    flow_vars: &serde_json::Map<String, serde_json::Value>,
    lib_vars: &BTreeMap<String, String>,
    global_vars: &BTreeMap<String, String>,
    error_message: Option<&str>,
) -> String {
    if !input.contains("{{") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let raw_token = &after_open[..end];
        let token = raw_token.trim();
        let resolved: Option<String> = if let Some(k) = token.strip_prefix("var.") {
            Some(
                resolve_flow_variable(k.trim(), flow_vars, lib_vars, global_vars)
                    .unwrap_or_default(),
            )
        } else if let Some(k) = token.strip_prefix("lib.") {
            Some(lib_vars.get(k.trim()).cloned().unwrap_or_default())
        } else if let Some(k) = token.strip_prefix("global.") {
            Some(global_vars.get(k.trim()).cloned().unwrap_or_default())
        } else {
            match token {
                "file.name" => Some(file.file_name.clone()),
                "file.stem" => Some(
                    Path::new(&file.file_name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&file.file_name)
                        .to_string(),
                ),
                "file.ext" => Some(file.extension.clone()),
                "file.path" => Some(file.abs_path.clone()),
                "file.dir" => Some(
                    Path::new(&file.abs_path)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                "file.codec" => Some(file.video_codec.clone().unwrap_or_default()),
                "file.container" => Some(file.container.clone().unwrap_or_default()),
                "file.width" => Some(file.video_width.map(|v| v.to_string()).unwrap_or_default()),
                "file.height" => Some(file.video_height.map(|v| v.to_string()).unwrap_or_default()),
                "library.id" => Some(library_id.to_string()),
                "library.name" => Some(library_name.to_string()),
                "error.message" => Some(error_message.unwrap_or_default().to_string()),
                _ => None,
            }
        };
        if let Some(val) = resolved {
            out.push_str(&val);
        } else {
            out.push_str("{{");
            out.push_str(raw_token);
            out.push_str("}}");
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

fn evaluate_variable_condition(actual: Option<&str>, op: &str, expected: &str) -> bool {
    let val = actual.unwrap_or("");
    match op {
        "exists" => !val.is_empty(),
        "not_equals" => val != expected,
        "contains" => val.contains(expected),
        "gt" => match (val.trim().parse::<f64>(), expected.trim().parse::<f64>()) {
            (Ok(a), Ok(b)) => a > b,
            _ => false,
        },
        "lt" => match (val.trim().parse::<f64>(), expected.trim().parse::<f64>()) {
            (Ok(a), Ok(b)) => a < b,
            _ => false,
        },
        _ => val == expected,
    }
}

pub(crate) fn cfg_str<'a>(node: &'a FlowNode, key: &str, default: &'a str) -> &'a str {
    node.config
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(default)
}

pub(crate) fn cfg_f64(node: &FlowNode, key: &str, default: f64) -> f64 {
    node.config
        .get(key)
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(default)
}

pub(crate) fn cfg_bool(node: &FlowNode, key: &str, default: bool) -> bool {
    node.config
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn parse_ffmpeg_hdr_options_node(node: &FlowNode) -> FfmpegHdrOptions {
    FfmpegHdrOptions {
        hdr_mode: cfg_str(node, "hdrMode", "preserve_hdr").trim().to_ascii_lowercase(),
        tonemap_algo: cfg_str(node, "tonemapAlgo", "hable").trim().to_ascii_lowercase(),
        deinterlace: cfg_str(node, "deinterlace", "off").trim().to_ascii_lowercase(),
        ten_bit_policy: cfg_str(node, "tenBitPolicy", "auto").trim().to_ascii_lowercase(),
        tune: cfg_str(node, "tune", "none").trim().to_ascii_lowercase(),
    }
}

pub(crate) fn loudnorm_fallback(node: &FlowNode) -> &'static str {
    match cfg_str(node, "fallbackAudioMode", "aac_51").trim().to_ascii_lowercase().as_str() {
        "aac_stereo" => "aac_stereo",
        "opus" => "opus",
        _ => "aac_51",
    }
}

fn parse_ffmpeg_loudnorm_node(node: &FlowNode, has_audio: bool) -> FfmpegLoudnormState {
    let extras = parse_loudnorm_extras(node);
    // When maxGainDb > 0, force pass-1 measurement so gain cap can be computed accurately from input_i.
    let dual_pass = cfg_bool(node, "dualPass", true) || extras.max_gain_db > 0.0;
    FfmpegLoudnormState {
        params: LoudnormParams {
            target_i: cfg_f64(node, "targetI", -16.0).clamp(-70.0, -5.0),
            target_tp: cfg_f64(node, "targetTp", -1.5).clamp(-9.0, 0.0),
            target_lra: cfg_f64(node, "targetLra", 11.0).clamp(1.0, 20.0),
            dual_pass,
        },
        fallback_audio_mode: loudnorm_fallback(node).into(),
        per_stream_measured: Vec::new(),
        has_audio,
        extras,
    }
}

/// Split a trusted FFmpeg custom-args template on whitespace FIRST, then interpolate variables
/// inside each argument token individually so whitespace or flags inside media filenames/variables
/// can never inject extra FFmpeg options or output destinations.
fn render_custom_ffmpeg_args<F>(template: &str, mut render_fn: F) -> Result<Vec<String>>
where
    F: FnMut(&str) -> String,
{
    let mut out = Vec::new();
    for raw_tok in template.split_whitespace() {
        if raw_tok == "-i" || raw_tok == "-y" || raw_tok == "-n" {
            return Err(anyhow!(
                "FFmpeg Extra Output Args does not permit '{raw_tok}'"
            ));
        }
        let rendered = if raw_tok.contains("{{") {
            let val = render_fn(raw_tok);
            if val.contains('\0') {
                return Err(anyhow!(
                    "Interpolated FFmpeg argument contains an invalid NUL byte"
                ));
            }
            if !raw_tok.starts_with('-') && val.trim_start().starts_with('-') {
                return Err(anyhow!(
                    "Interpolated variable value '{val}' cannot introduce a new FFmpeg flag"
                ));
            }
            val
        } else {
            raw_tok.to_string()
        };
        if !rendered.is_empty() {
            out.push(rendered);
        }
    }
    Ok(out)
}

/// Measure per-stream EBU R128 pass-1 loudness for every mapped audio output stream (up to 4
/// streams; remaining streams or failed measurements safely fall back to single-pass loudnorm).
async fn populate_loudnorm_measurements(
    exec_ff: &mut FfmpegBuilderState,
    input_path: &Path,
    audio_stream_count: usize,
    track_inv: Option<&TrackInventory>,
    ltx: &mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    let Some(ln) = exec_ff.loudnorm.as_mut() else {
        return Ok(());
    };
    if !ln.has_audio || !ln.params.dual_pass {
        return Ok(());
    }
    let specs: Vec<String> = if exec_ff.track_plan.is_active() {
        if let Some(inv) = track_inv {
            let resolved = resolve_track_mapping(
                inv,
                &exec_ff.track_plan,
                &exec_ff.container,
                exec_ff.strip_subtitles,
            );
            resolved
                .audio_outputs
                .iter()
                .map(|a| format!("0:{}", a.source_stream_index))
                .collect()
        } else {
            (0..audio_stream_count)
                .map(|i| format!("0:a:{i}?"))
                .collect()
        }
    } else {
        (0..audio_stream_count)
            .map(|i| format!("0:a:{i}?"))
            .collect()
    };

    if specs.is_empty() {
        ln.has_audio = false;
        return Ok(());
    }

    const MAX_DUAL_PASS_STREAMS: usize = 16;
    let first_only = ln.extras.stream_scope == "first_only";
    let mut measurements: Vec<Option<LoudnormMeasurement>> = Vec::with_capacity(specs.len());
    for (idx, spec) in specs.iter().enumerate() {
        if idx >= MAX_DUAL_PASS_STREAMS || (first_only && idx > 0) {
            measurements.push(None);
            continue;
        }
        match measure_loudnorm_pass1_stream(input_path, spec, &ln.params, ltx, cancel_rx.clone())
            .await
        {
            Ok(m) => {
                if m.is_none() {
                    let _ = ltx.send(format!(
                        "[helm:loudnorm] Pass 1 measurement unavailable for stream {spec}; falling back to single-pass loudnorm"
                    ));
                }
                measurements.push(m);
            }
            Err(err) => {
                if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                    return Err(err);
                }
                let _ = ltx.send(format!(
                    "[helm:loudnorm] Pass 1 failed for stream {spec} ({err}); falling back to single-pass loudnorm"
                ));
                measurements.push(None);
            }
        }
    }
    ln.per_stream_measured = measurements;
    Ok(())
}

fn parse_ffmpeg_auto_crop_node(node: &FlowNode) -> FfmpegAutoCropState {
    FfmpegAutoCropState {
        limit: cfg_f64(node, "limit", 24.0).clamp(0.0, 255.0).round() as u32,
        min_crop_px: cfg_f64(node, "minCropPx", 16.0).clamp(2.0, 1080.0).round() as u32,
        sample_count: cfg_f64(node, "sampleCount", 5.0).clamp(1.0, 10.0).round() as u32,
        resolved_crop: None,
    }
}

fn parse_ffmpeg_live_size_guard_node(node: &FlowNode) -> FfmpegLiveSizeGuardState {
    FfmpegLiveSizeGuardState {
        max_ratio_pct: cfg_f64(node, "maxRatioPct", 100.0).clamp(10.0, 500.0),
        min_ratio_pct: cfg_f64(node, "minRatioPct", 0.0).clamp(0.0, 500.0),
        min_progress_pct: cfg_f64(node, "minProgressPct", 25.0).clamp(5.0, 95.0),
    }
}

fn parse_mkvpropedit_node(node: &FlowNode) -> (String, MkvPropEditOptions) {
    let edit_mode = cfg_str(node, "editMode", "working_copy")
        .trim()
        .to_ascii_lowercase();
    let opts = MkvPropEditOptions {
        segment_title_mode: cfg_str(node, "segmentTitleMode", "delete")
            .trim()
            .to_ascii_lowercase(),
        custom_title: Some(cfg_str(node, "customTitle", "").trim().to_string())
            .filter(|s| !s.is_empty()),
        clear_track_titles: cfg_bool(node, "clearTrackTitles", false),
        strip_global_tags: cfg_bool(node, "stripGlobalTags", false),
        strip_all_tags: cfg_bool(node, "stripAllTags", false),
        add_track_statistics_tags: cfg_bool(node, "addTrackStatisticsTags", true),
        delete_track_statistics_tags: cfg_bool(node, "deleteTrackStatisticsTags", false),
        default_audio_language: Some(cfg_str(node, "defaultAudioLanguage", "").trim().to_string())
            .filter(|s| !s.is_empty()),
        default_subtitle_mode: cfg_str(node, "defaultSubtitleMode", "keep")
            .trim()
            .to_ascii_lowercase(),
    };
    (edit_mode, opts)
}

fn evaluate_hw_encoder(node: &FlowNode, caps: &NodeCapabilities) -> (&'static str, String) {
    let wanted = cfg_str(node, "encoder", "any_hevc_hw")
        .trim()
        .to_ascii_lowercase();
    let available = match wanted.as_str() {
        "any_gpu" => !caps.hw_encoders.is_empty(),
        "any_hevc_hw" => caps.hw_encoders.iter().any(|e| e.starts_with("hevc_")),
        "any_av1_hw" => caps.hw_encoders.iter().any(|e| e.starts_with("av1_")),
        "any_h264_hw" => caps.hw_encoders.iter().any(|e| e.starts_with("h264_")),
        specific => caps
            .hw_encoders
            .iter()
            .any(|e| e.eq_ignore_ascii_case(specific)),
    };
    let port = if available { "available" } else { "unavailable" };
    let desc = format!(
        "Hardware encoder '{wanted}' is {port} (node encoders: [{}])",
        caps.hw_encoders.join(", ")
    );
    (port, desc)
}

fn normalize_codec(c: &str) -> &str {
    match c {
        "h265" | "hevc" | "x265" => "hevc",
        "h264" | "avc" | "x264" => "h264",
        "dca" | "dts" => "dts",
        other => other,
    }
}

async fn flow_hash<D: sha2::Digest + Default>(
    path: &Path,
    cancel: &watch::Receiver<bool>,
) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut input = fs::File::open(path).await?;
    let before = input.metadata().await?;
    anyhow::ensure!(before.is_file(), "Expected a regular file");
    let mut hash = D::default();
    let mut buf = vec![0; 256 * 1024];
    loop {
        anyhow::ensure!(!*cancel.borrow(), "Job cancelled by user");
        let read = input.read(&mut buf).await?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
    }
    let after = input.metadata().await?;
    anyhow::ensure!(
        metadata_identity(&before) == metadata_identity(&after),
        "File changed while hashing"
    );
    Ok(hex::encode(hash.finalize()))
}

async fn sibling_matches(source: &Path, suffix: &str, height: f64) -> Result<bool> {
    anyhow::ensure!(
        suffix.starts_with('.')
            && suffix.len() > 1
            && !suffix.contains(['/', '\\'])
            && !suffix.chars().any(char::is_control),
        "Expected a filename suffix such as .en.srt"
    );
    anyhow::ensure!(
        height.fract() == 0. && (0.0..=65535.).contains(&height),
        "Invalid video height"
    );
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("Missing input stem"))?;
    let path = source.with_file_name(format!("{stem}{suffix}"));
    if path == source {
        return Ok(false);
    }
    match fs::symlink_metadata(&path).await {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    if height == 0.0 {
        return Ok(true);
    }
    Ok(probe_file(&path).await?.video_height == Some(height as i64))
}

fn evaluate_condition(node: &FlowNode, file: &MediaFile, st: &WorkingState) -> Result<(&'static str, String)> {
    let raw_json = st
        .latest_probe
        .as_ref()
        .map(|p| &p.raw_json)
        .or(st.current_probe_json.as_ref());
    match node.block_type.as_str() {
        "check_video_codec" => Ok(eval_check_video_codec(
            node,
            st.video_codec.as_deref(),
            raw_json,
        )),
        "check_resolution" => Ok(eval_check_resolution(node, st.video_width, st.video_height)),
        "check_hdr" => Ok(eval_check_hdr(
            node,
            st.hdr_format.as_deref(),
            st.video_bit_depth,
            raw_json,
        )),
        "check_video_properties" => {
            let mode = cfg_str(node, "mode", "is_interlaced");
            let threshold = cfg_f64(node, "threshold", 30.0);
            let match_text = cfg_str(node, "matchText", "").trim().to_ascii_lowercase();
            let err_on_unknown = cfg_str(node, "onUnknown", "false")
                .trim()
                .eq_ignore_ascii_case("error");
            let meta = st.video_metadata();
            let (ok, desc) = match mode {
                "is_interlaced" => (
                    meta.is_interlaced,
                    format!(
                        "Interlaced={} (field_order={:?})",
                        meta.is_interlaced, meta.field_order
                    ),
                ),
                "fps_gt" => {
                    let fps = meta.frame_rate.unwrap_or(0.0);
                    let ok = fps > threshold;
                    (ok, format!("FPS {fps:.3} > {threshold} -> {ok}"))
                }
                "fps_lt" => {
                    let fps = meta.frame_rate.unwrap_or(0.0);
                    let ok = fps > 0.0 && fps < threshold;
                    (ok, format!("FPS {fps:.3} < {threshold} -> {ok}"))
                }
                "duration_gt" => {
                    let mins = meta.duration_secs.unwrap_or(0.0) / 60.0;
                    let ok = mins > threshold;
                    (ok, format!("Duration {mins:.1} min > {threshold} min -> {ok}"))
                }
                "duration_lt" => {
                    let mins = meta.duration_secs.unwrap_or(0.0) / 60.0;
                    let ok = mins > 0.0 && mins < threshold;
                    (ok, format!("Duration {mins:.1} min < {threshold} min -> {ok}"))
                }
                "video_bitrate_gt" => eval_video_bitrate_all_streams(
                    raw_json,
                    meta.video_bitrate_bps,
                    true,
                    threshold,
                    err_on_unknown,
                )?,
                "video_bitrate_lt" => eval_video_bitrate_all_streams(
                    raw_json,
                    meta.video_bitrate_bps,
                    false,
                    threshold,
                    err_on_unknown,
                )?,
                "bit_depth_gte" => {
                    let max_stream_depth = crate::flow_conditions::real_video_streams(raw_json)
                        .into_iter()
                        .filter_map(crate::flow_conditions::stream_bit_depth)
                        .max();
                    let depth = max_stream_depth.or(st.video_bit_depth).unwrap_or(8) as f64;
                    let ok = depth >= threshold;
                    (ok, format!("Bit depth {depth:.0} >= {threshold:.0} -> {ok}"))
                }
                "video_stream_count_gt" => {
                    let count = crate::flow_conditions::real_video_streams(raw_json).len();
                    let ok = (count as f64) > threshold;
                    (ok, format!("Video stream count {count} > {threshold:.0} -> {ok}"))
                }
                "color_space_bt2020" => {
                    let ok = meta
                        .color_primaries
                        .as_deref()
                        .is_some_and(|p| p.contains("bt2020"))
                        || meta
                            .color_space
                            .as_deref()
                            .is_some_and(|s| s.contains("bt2020"));
                    (
                        ok,
                        format!(
                            "Color primaries={:?}, space={:?} -> bt2020={ok}",
                            meta.color_primaries, meta.color_space
                        ),
                    )
                }
                "has_chapters" => (meta.has_chapters, format!("Has chapters -> {}", meta.has_chapters)),
                "has_attachments" => (
                    meta.has_attachments,
                    format!("Has attachments/cover art -> {}", meta.has_attachments),
                ),
                "pix_fmt_match" => {
                    let pf = meta.pix_fmt.as_deref().unwrap_or("");
                    let ok = !match_text.is_empty() && pf.contains(&match_text);
                    (
                        ok,
                        format!("pix_fmt='{pf}' contains '{match_text}' -> {ok}"),
                    )
                }
                other => return Err(anyhow!("Unsupported check_video_properties mode '{other}'")),
            };
            Ok((if ok { "true" } else { "false" }, desc))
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
            let inv = st.track_inventory().unwrap_or_default();
            Ok(eval_check_audio_codec(node, &inv, &st.audio_codecs))
        }
        "check_streams_count" => {
            let inv = st.track_inventory().unwrap_or_default();
            eval_check_streams_count(node, raw_json, &inv)
        }
        "check_file_age" => eval_check_file_age(node, Path::new(&file.abs_path), &st.path),
        "check_media_type" => {
            let inv = st.track_inventory().unwrap_or_default();
            Ok(eval_check_media_type(
                node,
                &inv,
                st.video_codec.as_deref(),
                &st.audio_codecs,
                st.size_bytes,
            ))
        }
        "check_file_changed" => {
            let path = st.path != Path::new(&file.abs_path);
            let size = st.size_bytes != st.original_size_bytes;
            let yes = match cfg_str(node, "mode", "either") {
                "path" => path,
                "size" => size,
                _ => path || size,
            };
            Ok((
                if yes { "true" } else { "false" },
                format!("Path changed: {path}, size changed: {size}"),
            ))
        }
        "check_medium" => {
            let streams = st
                .current_probe_json
                .as_ref()
                .and_then(|j| j["streams"].as_array());
            let video = streams.map_or(st.video_codec.is_some(), |s| {
                s.iter().any(|v| {
                    v["codec_type"] == "video"
                        && v["disposition"]["attached_pic"] != 1
                        && v["disposition"]["attached_pic"] != true
                })
            });
            let audio = streams.map_or(!st.audio_codecs.is_empty(), |s| {
                s.iter().any(|v| v["codec_type"] == "audio")
            });
            let port = if video {
                "video"
            } else if audio {
                "audio"
            } else {
                "other"
            };
            Ok((port, format!("Media type: {port}")))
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
            let working = cfg_bool(node, "working", false);
            let target = match (working, filename_only) {
                (true, true) => st.path.file_name().and_then(|s| s.to_str()).unwrap_or_default(),
                (true, false) => st.path.to_str().unwrap_or_default(),
                (false, true) => &file.file_name,
                (false, false) => &file.relative_path,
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
        "compare_output_duration" => {
            let min = cfg_f64(node, "minDurationPct", 95.0);
            let max = cfg_f64(node, "maxDurationPct", 105.0);
            if !min.is_finite() || !max.is_finite() || min < 0.0 || max < min {
                return Err(anyhow!("Duration limits must be finite and 0 ≤ minimum ≤ maximum"));
            }
            let valid = |d: &f64| d.is_finite() && *d > 0.0;
            let Some((original, current)) = file.duration_secs.filter(valid).zip(st.duration_secs.filter(valid)) else {
                return Ok(("unknown", "Original or working duration is unavailable".into()));
            };
            let pct = (current * 1_000_000.0).round() * 100.0 / (original * 1_000_000.0).round();
            let port = if pct < min { "short" } else if pct > max { "long" } else { "pass" };
            Ok((port, format!("Duration {current:.3}s is {pct:.3}% of {original:.3}s (allowed {min}%–{max}%)")))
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
            let (ok, _, desc) = evaluate_quality_threshold(summary, metric, stat, op, threshold)?;
            Ok((if ok { "pass" } else { "fail" }, desc))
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
                "has_exact_channels" => {
                    let target_ch = threshold.round() as i64;
                    let m = inv.audio.iter().any(|a| a.channels == target_ch);
                    (
                        m,
                        format!("Has audio track with exact channels == {target_ch} -> {m}"),
                    )
                }
                "bitrate_gt" => {
                    let m = inv.audio.iter().any(|a| {
                        a.bitrate_bps
                            .is_some_and(|bps| (bps as f64 / 1000.0) > threshold)
                    });
                    (
                        m,
                        format!("Any audio track bitrate > {threshold:.0} kbps -> {m}"),
                    )
                }
                "bitrate_lt" => {
                    let m = inv.audio.iter().any(|a| {
                        a.bitrate_bps
                            .is_some_and(|bps| bps > 0 && (bps as f64 / 1000.0) < threshold)
                    });
                    (
                        m,
                        format!("Any audio track bitrate < {threshold:.0} kbps -> {m}"),
                    )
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

pub(crate) fn parse_audio_track_filter_node(node: &FlowNode) -> Result<AudioTrackFilterConfig> {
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

pub(crate) fn parse_subtitle_track_filter_node(node: &FlowNode) -> Result<SubtitleTrackFilterConfig> {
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

pub(crate) fn parse_metadata_cleanup_node(node: &FlowNode) -> MetadataCleanupConfig {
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
        strip_attachments: false,
        skip_if_already_target_codec: false,
        reject_if_larger: false,
        duration_tolerance_pct: 5.0,
        duration_tolerance_secs: None,
        bilingual_episode: false,
        extra_args: vec![],
        handbrake_preset: Some(cfg_str(node, "preset", "Fast 1080p30").to_string()),
        mkv_keep_languages: vec![],
        ..Default::default()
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
        strip_attachments: false,
        skip_if_already_target_codec: false,
        reject_if_larger: false,
        duration_tolerance_pct: 5.0,
        duration_tolerance_secs: None,
        bilingual_episode: false,
        extra_args: vec![],
        handbrake_preset: None,
        mkv_keep_languages: langs,
        ..Default::default()
    }
}

#[derive(Debug, Default, Clone)]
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
            "check_video_properties" if self.hdr || self.bitrate || self.resolution || self.track_inventory => Some(format!(
                "Node '{}' checks video/container properties after a simulated encode or header edit; actual values are only known after real execution.",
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
            "compare_output_duration" if self.size => Some(format!(
                "Node '{}' uses the pre-encode duration until the working file is probed.", node.label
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum SimSubOutcome {
    Completed { commit: Option<&'static str> },
    Skipped,
    Failed(String),
}

struct SimRunCtx<'a> {
    file: &'a MediaFile,
    library_id: &'a str,
    library_name: &'a str,
    cache_dir: &'a str,
    caps: &'a NodeCapabilities,
    sub_flows: &'a HashMap<String, FlowRecord>,
    lib_vars: &'a BTreeMap<String, String>,
    global_vars: &'a BTreeMap<String, String>,
    flow_vars: serde_json::Map<String, serde_json::Value>,
    error_message: Option<String>,
    visited: Vec<SimulatedStep>,
    warnings: Vec<String>,
    uses_gpu: bool,
    sim_in_place_edited: bool,
    steps: usize,
    call_stack: Vec<String>,
}

/// Dry-run a Flow against a MediaFile's stored ffprobe metadata without spawning external commands,
/// touching disk, or sending webhooks.
pub fn simulate_flow(
    graph: &FlowGraph,
    file: &MediaFile,
    cache_dir: &str,
    caps: &NodeCapabilities,
) -> Result<FlowSimulationResult> {
    simulate_flow_with_subflows(graph, file, cache_dir, caps, &HashMap::new())
}

/// Dry-run a Flow with access to saved Sub-Flows for nested `sub_flow` and `retry_sub_flow` blocks.
pub fn simulate_flow_with_subflows(
    graph: &FlowGraph,
    file: &MediaFile,
    cache_dir: &str,
    caps: &NodeCapabilities,
    sub_flows: &HashMap<String, FlowRecord>,
) -> Result<FlowSimulationResult> {
    let empty_vars = BTreeMap::new();
    simulate_flow_with_variables(
        graph,
        file,
        &file.library_id,
        "",
        cache_dir,
        caps,
        sub_flows,
        &empty_vars,
        &empty_vars,
    )
}

/// Dry-run a Flow with sub-flows plus library and global variables for template interpolation.
#[allow(clippy::too_many_arguments)]
pub fn simulate_flow_with_variables(
    graph: &FlowGraph,
    file: &MediaFile,
    library_id: &str,
    library_name: &str,
    cache_dir: &str,
    caps: &NodeCapabilities,
    sub_flows: &HashMap<String, FlowRecord>,
    lib_vars: &BTreeMap<String, String>,
    global_vars: &BTreeMap<String, String>,
) -> Result<FlowSimulationResult> {
    validate_flow_graph(graph).map_err(|e| anyhow!(e))?;

    let mut st = WorkingState::from_media_file(file, file.size_bytes);
    let mut uncertainty = SimUncertainty::default();
    let mut sim_measured_metrics: HashSet<&'static str> = HashSet::new();
    let mut sim_metrics_plugin_uncertain = false;

    let mut ctx = SimRunCtx {
        file,
        library_id,
        library_name,
        cache_dir,
        caps,
        sub_flows,
        lib_vars,
        global_vars,
        flow_vars: serde_json::Map::new(),
        error_message: None,
        visited: Vec::new(),
        warnings: Vec::new(),
        uses_gpu: false,
        sim_in_place_edited: false,
        steps: 0,
        call_stack: Vec::new(),
    };

    let mut outcome = simulate_graph_inner(
        graph,
        &mut st,
        &mut uncertainty,
        &mut sim_measured_metrics,
        &mut sim_metrics_plugin_uncertain,
        &mut ctx,
        None,
        None,
        None,
        None,
        0,
    )?;

    if let SimSubOutcome::Failed(ref err_msg) = outcome {
        if let Some(err_node) = graph.nodes.iter().find(|n| n.block_type == "on_flow_error") {
            ctx.error_message = Some(err_msg.clone());
            ctx.flow_vars
                .insert("last_error".to_string(), json!(err_msg));
            if cfg_bool(err_node, "resetWorkingFile", true) && !ctx.sim_in_place_edited {
                st = WorkingState::from_media_file(file, file.size_bytes);
            }
            outcome = simulate_graph_inner(
                graph,
                &mut st,
                &mut uncertainty,
                &mut sim_measured_metrics,
                &mut sim_metrics_plugin_uncertain,
                &mut ctx,
                Some(err_node.id.as_str()),
                None,
                None,
                None,
                0,
            )?;
        }
    }

    let final_outcome = match outcome {
        SimSubOutcome::Completed { commit: Some("replace") } => {
            if ctx.sim_in_place_edited && !st.is_modified {
                "in_place_updated".to_string()
            } else {
                "replace".to_string()
            }
        }
        SimSubOutcome::Completed { commit: Some("stage") } => {
            if ctx.sim_in_place_edited && !st.is_modified {
                ctx.warnings.push(
                    "Direct in-place MKVPropEdit already modified the source file and cannot be held in Staging; live execution will fail".to_string(),
                );
                "fail".to_string()
            } else {
                "stage".to_string()
            }
        }
        SimSubOutcome::Completed { .. } => {
            if ctx.sim_in_place_edited && !st.is_modified {
                "in_place_updated".to_string()
            } else {
                "no_terminal_action".to_string()
            }
        }
        SimSubOutcome::Skipped => "skip".to_string(),
        SimSubOutcome::Failed(_) => "fail".to_string(),
    };

    Ok(FlowSimulationResult {
        file_id: file.id.clone(),
        file_name: file.file_name.clone(),
        visited_steps: ctx.visited,
        final_outcome,
        uses_gpu: ctx.uses_gpu,
        warnings: ctx.warnings,
    })
}

#[allow(clippy::too_many_arguments)]
fn simulate_graph_inner(
    graph: &FlowGraph,
    st: &mut WorkingState,
    uncertainty: &mut SimUncertainty,
    sim_measured_metrics: &mut HashSet<&'static str>,
    sim_metrics_plugin_uncertain: &mut bool,
    ctx: &mut SimRunCtx<'_>,
    entry_node_id: Option<&str>,
    sub_flow_name: Option<&str>,
    attempt: Option<u32>,
    quality_adj: Option<QualityAdjustment>,
    depth: usize,
) -> Result<SimSubOutcome> {
    validate_flow_graph(graph).map_err(|e| anyhow!(e))?;

    let node_map: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut edges_by_src: HashMap<(&str, &str), &str> = HashMap::new();
    for e in &graph.edges {
        edges_by_src.insert((e.source.as_str(), e.source_handle.as_str()), e.target.as_str());
    }

    let entry_id = if let Some(eid) = entry_node_id {
        eid
    } else {
        graph
            .nodes
            .iter()
            .find(|n| n.block_type == "input_file")
            .ok_or_else(|| anyhow!("No input_file node"))?
            .id
            .as_str()
    };

    let mut ff = FfmpegBuilderState::default();
    let mut pending_commit: Option<&'static str> = None;
    let mut current_id = Some(entry_id);

    while let Some(nid) = current_id {
        ctx.steps += 1;
        if ctx.steps > MAX_FLOW_STEPS {
            ctx.warnings.push(format!(
                "Simulation exceeded maximum step limit ({MAX_FLOW_STEPS})"
            ));
            return Ok(SimSubOutcome::Failed(format!(
                "Simulation exceeded maximum step limit ({MAX_FLOW_STEPS})"
            )));
        }
        let node = node_map[nid];
        let mut branch_taken: Option<String> = None;
        let mut cmd_preview: Option<String> = None;
        let summary: String;
        let render = |raw: &str, ctx: &SimRunCtx<'_>| {
            interpolate_template(
                raw,
                ctx.file,
                ctx.library_id,
                ctx.library_name,
                &ctx.flow_vars,
                ctx.lib_vars,
                ctx.global_vars,
                ctx.error_message.as_deref(),
            )
        };

        match node.block_type.as_str() {
            "input_file" => {
                summary = format!(
                    "Loaded {} ({:?} {}p, {} bytes)",
                    ctx.file.file_name,
                    st.video_codec.as_deref().unwrap_or("unknown"),
                    st.video_height.unwrap_or(0),
                    st.size_bytes
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "on_flow_error" => {
                summary = format!(
                    "Caught flow error: {}",
                    ctx.error_message.as_deref().unwrap_or("Flow failed")
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "file_hash" => {
                let key = cfg_str(node, "key", "digest").trim();
                ctx.flow_vars
                    .insert(key.to_string(), json!("<runtime digest>"));
                summary = format!("Hash into var.{key} at runtime");
                ctx.warnings.push(format!("Node '{}': simulation does not read file bytes. Digest comparisons are provisional.",node.label));
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "check_sibling" => {
                summary = "Simulating missing companion".into();
                ctx.warnings.push(format!(
                    "Node '{}': simulation does not access the source directory. Assuming missing.",
                    node.label
                ));
                branch_taken = Some("false".into());
                current_id = next_node_id(&edges_by_src, nid, "false");
            }
            "workspace_copy" | "workspace_reset" => {
                if node.block_type == "workspace_copy" {
                    st.path =
                        PathBuf::from(ctx.cache_dir).join(format!("helm-sim-work.{}", st.extension));
                    st.is_modified = true;
                    summary = "Copy current file to private workspace".into();
                } else {
                    *st = WorkingState::from_media_file(ctx.file, ctx.file.size_bytes);
                    *uncertainty = Default::default();
                    summary = "Reset to original source".into();
                }
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "set_variable" => {
                let key = cfg_str(node, "key", "").trim().to_string();
                let val = render(cfg_str(node, "value", ""), ctx);
                if !key.is_empty() {
                    ctx.flow_vars.insert(key.clone(), json!(val));
                }
                summary = format!("Set var.{key} = \"{val}\"");
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "check_variable" => {
                let key = cfg_str(node, "key", "").trim();
                let op = cfg_str(node, "operator", "equals");
                let expected = render(cfg_str(node, "value", ""), ctx);
                let actual = resolve_flow_variable(key, &ctx.flow_vars, ctx.lib_vars, ctx.global_vars);
                let matched = evaluate_variable_condition(actual.as_deref(), op, &expected);
                let branch = if matched { "true" } else { "false" };
                summary = format!(
                    "var.{key} ({}) {op} \"{expected}\" -> {branch}",
                    actual.as_deref().unwrap_or("<unset>")
                );
                branch_taken = Some(branch.into());
                current_id = next_node_id(&edges_by_src, nid, branch);
            }
            "require_node_tag" => {
                let raw_tags = cfg_str(node, "tags", "");
                let req_tags = helm_core::normalize_node_tags(vec![raw_tags.to_string()]);
                let req_emb = cfg_bool(node, "requireEmbedded", false);
                summary = format!(
                    "Require node tags [{}]{} (would hand off mid-flow if current worker lacks tags)",
                    req_tags.join(", "),
                    if req_emb { " + embedded server" } else { "" }
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "comment" => {
                summary = format!("Note: {}", render(cfg_str(node, "note", "(empty)"), ctx));
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "stop_skip" => {
                let reason = render(cfg_str(node, "reason", "Skipped by flow"), ctx);
                summary = format!("Skip: {reason}");
                ctx.visited.push(SimulatedStep {
                    node_id: node.id.clone(),
                    block_type: node.block_type.clone(),
                    label: node.label.clone(),
                    branch_taken: None,
                    summary,
                    command_preview: None,
                    sub_flow_name: sub_flow_name.map(str::to_string),
                    attempt,
                });
                if let Some(c) = pending_commit {
                    return Ok(SimSubOutcome::Completed { commit: Some(c) });
                }
                return Ok(SimSubOutcome::Skipped);
            }
            "fail_flow" => {
                let msg = render(cfg_str(node, "message", "Flow failed"), ctx);
                summary = format!("Fail: {msg}");
                ctx.visited.push(SimulatedStep {
                    node_id: node.id.clone(),
                    block_type: node.block_type.clone(),
                    label: node.label.clone(),
                    branch_taken: None,
                    summary,
                    command_preview: None,
                    sub_flow_name: sub_flow_name.map(str::to_string),
                    attempt,
                });
                return Ok(SimSubOutcome::Failed(msg));
            }
            "sub_flow" => {
                let target_id = cfg_str(node, "flowId", "").trim();
                let input_source = cfg_str(node, "inputSource", "working");
                let propagate_commit = cfg_bool(node, "propagateCommit", false);

                let step_idx = ctx.visited.len();
                ctx.visited.push(SimulatedStep {
                    node_id: node.id.clone(),
                    block_type: node.block_type.clone(),
                    label: node.label.clone(),
                    branch_taken: None,
                    summary: String::new(),
                    command_preview: None,
                    sub_flow_name: sub_flow_name.map(str::to_string),
                    attempt,
                });

                let (port, desc) = if depth >= MAX_SUBFLOW_DEPTH {
                    let msg = format!("Sub-flow depth limit ({MAX_SUBFLOW_DEPTH}) exceeded");
                    ctx.warnings.push(msg.clone());
                    ("error", msg)
                } else if ctx.call_stack.iter().any(|s| s == target_id) {
                    let msg = format!("Recursive sub-flow call to '{target_id}' blocked");
                    ctx.warnings.push(msg.clone());
                    ("error", msg)
                } else if let Some(sub_rec) = ctx.sub_flows.get(target_id) {
                    let pre_st = st.clone();
                    let pre_unc = uncertainty.clone();
                    let pre_metrics = sim_measured_metrics.clone();
                    let pre_plugin_unc = *sim_metrics_plugin_uncertain;

                    if input_source == "original" {
                        *st = WorkingState::from_media_file(ctx.file, ctx.file.size_bytes);
                        *uncertainty = SimUncertainty::default();
                        sim_measured_metrics.clear();
                        *sim_metrics_plugin_uncertain = false;
                    }

                    ctx.call_stack.push(target_id.to_string());
                    let child_res = simulate_graph_inner(
                        &sub_rec.graph,
                        st,
                        uncertainty,
                        sim_measured_metrics,
                        sim_metrics_plugin_uncertain,
                        ctx,
                        None,
                        Some(&sub_rec.name),
                        attempt,
                        quality_adj,
                        depth + 1,
                    );
                    ctx.call_stack.pop();

                    match child_res {
                        Ok(SimSubOutcome::Completed { commit }) => {
                            if input_source == "original" && !st.is_modified {
                                // Retain parent's working file AND its measurement state; never
                                // apply an unmodified original-source child's scores to parent.
                                *st = pre_st;
                                *uncertainty = pre_unc;
                                *sim_measured_metrics = pre_metrics;
                                *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            }
                            if propagate_commit {
                                if let Some(c) = commit {
                                    pending_commit = Some(c);
                                }
                            }
                            (
                                "done",
                                format!(
                                    "Sub-flow '{}' completed (input={input_source}{})",
                                    sub_rec.name,
                                    if propagate_commit && commit.is_some() {
                                        format!(", propagated commit={}", commit.unwrap_or(""))
                                    } else {
                                        String::new()
                                    }
                                ),
                            )
                        }
                        Ok(SimSubOutcome::Skipped) => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            (
                                "skipped",
                                format!("Sub-flow '{}' skipped (working state preserved)", sub_rec.name),
                            )
                        }
                        Ok(SimSubOutcome::Failed(_)) => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            (
                                "error",
                                format!("Sub-flow '{}' failed (working state rolled back)", sub_rec.name),
                            )
                        }
                        Err(e) => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            ctx.warnings.push(format!("Sub-flow '{}' error: {e}", sub_rec.name));
                            ("error", format!("Sub-flow '{}' error: {e}", sub_rec.name))
                        }
                    }
                } else {
                    let msg = format!("Referenced sub-flow '{target_id}' not found");
                    ctx.warnings.push(msg.clone());
                    ("error", msg)
                };

                ctx.visited[step_idx].branch_taken = Some(port.to_string());
                ctx.visited[step_idx].summary = desc.clone();
                if ctx.steps > MAX_FLOW_STEPS {
                    return Ok(SimSubOutcome::Failed("Simulation exceeded maximum step limit".into()));
                }
                let next = next_node_id(&edges_by_src, nid, port);
                if port == "error" && next.is_none() {
                    return Ok(SimSubOutcome::Failed(desc));
                }
                current_id = next;
                continue;
            }
            "retry_sub_flow" => {
                let target_id = cfg_str(node, "flowId", "").trim();
                let max_attempts = cfg_f64(node, "maxAttempts", 3.0).clamp(1.0, 10.0) as u32;
                let quality_step = cfg_f64(node, "qualityStep", -2.0).clamp(-20.0, 20.0) as i32;
                let min_q = cfg_f64(node, "minQuality", 14.0).clamp(0.0, 51.0) as u8;
                let max_q = cfg_f64(node, "maxQuality", 36.0).clamp(0.0, 51.0) as u8;
                let retry_on_skip = cfg_bool(node, "retryOnSkip", false);
                let propagate_commit = cfg_bool(node, "propagateCommit", false);

                let step_idx = ctx.visited.len();
                ctx.visited.push(SimulatedStep {
                    node_id: node.id.clone(),
                    block_type: node.block_type.clone(),
                    label: node.label.clone(),
                    branch_taken: None,
                    summary: String::new(),
                    command_preview: None,
                    sub_flow_name: sub_flow_name.map(str::to_string),
                    attempt,
                });

                let schedule: Vec<String> = (0..max_attempts as i32)
                    .map(|i| format!("{:+}", i * quality_step))
                    .collect();

                let (port, desc) = if depth >= MAX_SUBFLOW_DEPTH {
                    let msg = format!("Sub-flow depth limit ({MAX_SUBFLOW_DEPTH}) exceeded");
                    ctx.warnings.push(msg.clone());
                    ("exhausted", msg)
                } else if ctx.call_stack.iter().any(|s| s == target_id) {
                    let msg = format!("Recursive sub-flow call to '{target_id}' blocked");
                    ctx.warnings.push(msg.clone());
                    ("exhausted", msg)
                } else if let Some(sub_rec) = ctx.sub_flows.get(target_id) {
                    ctx.warnings.push(format!(
                        "Node '{}' retries '{}' up to {max_attempts}x with quality offset schedule [{}] (clamped Q {min_q}..={max_q}); dry-run previews Attempt #1.",
                        node.label,
                        sub_rec.name,
                        schedule.join(", ")
                    ));
                    let pre_st = st.clone();
                    let pre_unc = uncertainty.clone();
                    let pre_metrics = sim_measured_metrics.clone();
                    let pre_plugin_unc = *sim_metrics_plugin_uncertain;
                    let attempt_adj = QualityAdjustment::compose(quality_adj, 0, min_q, max_q);

                    ctx.call_stack.push(target_id.to_string());
                    let child_res = simulate_graph_inner(
                        &sub_rec.graph,
                        st,
                        uncertainty,
                        sim_measured_metrics,
                        sim_metrics_plugin_uncertain,
                        ctx,
                        None,
                        Some(&sub_rec.name),
                        Some(1),
                        Some(attempt_adj),
                        depth + 1,
                    );
                    ctx.call_stack.pop();

                    match child_res {
                        Ok(SimSubOutcome::Completed { commit }) => {
                            if propagate_commit {
                                if let Some(c) = commit {
                                    pending_commit = Some(c);
                                }
                            }
                            (
                                "pass",
                                format!(
                                    "Attempt 1/{max_attempts} of '{}' passed (retry offsets [{}])",
                                    sub_rec.name,
                                    schedule.join(", ")
                                ),
                            )
                        }
                        Ok(SimSubOutcome::Skipped) if !retry_on_skip => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            (
                                "skipped",
                                format!(
                                    "Attempt 1/{max_attempts} of '{}' hit Stop/Skip -> exited immediately",
                                    sub_rec.name
                                ),
                            )
                        }
                        Ok(SimSubOutcome::Skipped) => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            (
                                "exhausted",
                                format!(
                                    "Attempt 1/{max_attempts} of '{}' skipped (retryOnSkip=true -> would retry up to {max_attempts}x)",
                                    sub_rec.name
                                ),
                            )
                        }
                        Ok(SimSubOutcome::Failed(_)) => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            (
                                "exhausted",
                                format!(
                                    "Attempt 1/{max_attempts} of '{}' failed (would retry with offsets [{}])",
                                    sub_rec.name,
                                    schedule.join(", ")
                                ),
                            )
                        }
                        Err(e) => {
                            *st = pre_st;
                            *uncertainty = pre_unc;
                            *sim_measured_metrics = pre_metrics;
                            *sim_metrics_plugin_uncertain = pre_plugin_unc;
                            ctx.warnings.push(format!("Retry sub-flow '{}' error: {e}", sub_rec.name));
                            ("exhausted", format!("Sub-flow '{}' error: {e}", sub_rec.name))
                        }
                    }
                } else {
                    let msg = format!("Referenced sub-flow '{target_id}' not found");
                    ctx.warnings.push(msg.clone());
                    ("exhausted", msg)
                };

                ctx.visited[step_idx].branch_taken = Some(port.to_string());
                ctx.visited[step_idx].summary = desc.clone();
                if ctx.steps > MAX_FLOW_STEPS {
                    return Ok(SimSubOutcome::Failed("Simulation exceeded maximum step limit".into()));
                }
                let next = next_node_id(&edges_by_src, nid, port);
                if port == "exhausted" && next.is_none() {
                    return Ok(SimSubOutcome::Failed(desc));
                }
                current_id = next;
                continue;
            }
            "reset_working_file" => {
                if ctx.sim_in_place_edited {
                    summary = "Cannot reset working file after direct in-place MKVPropEdit modified the source".to_string();
                    ctx.warnings.push(summary.clone());
                    return Ok(SimSubOutcome::Failed(summary));
                }
                *st = WorkingState::from_media_file(ctx.file, ctx.file.size_bytes);
                ff = FfmpegBuilderState::default();
                *uncertainty = SimUncertainty::default();
                sim_measured_metrics.clear();
                *sim_metrics_plugin_uncertain = false;
                summary = format!("Reset working file back to original '{}'", ctx.file.file_name);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "check_processing_state" => {
                let (port, desc) = eval_check_processing_state(st.is_modified, &ctx.flow_vars, ctx.file);
                summary = desc;
                branch_taken = Some(port.to_string());
                current_id = next_node_id(&edges_by_src, nid, port);
            }
            "repeat_until_stable" => {
                let target_id = cfg_str(node, "flowId", "").trim();
                let max_cycles = cfg_f64(node, "maxCycles", 4.0).clamp(1.0, 10.0) as u32;
                let stop_on_skip = cfg_bool(node, "stopOnSkip", true);
                let stop_on_no_change = cfg_bool(node, "stopOnNoChange", true);
                let stop_after_first = cfg_bool(node, "stopAfterFirstChange", false);
                let propagate_commit = cfg_bool(node, "propagateCommit", false);

                let step_idx = ctx.visited.len();
                ctx.visited.push(SimulatedStep {
                    node_id: node.id.clone(),
                    block_type: node.block_type.clone(),
                    label: node.label.clone(),
                    branch_taken: None,
                    summary: String::new(),
                    command_preview: None,
                    sub_flow_name: sub_flow_name.map(str::to_string),
                    attempt,
                });

                let (port, desc) = if depth >= MAX_SUBFLOW_DEPTH {
                    ("error", format!("Sub-flow nesting depth exceeded max ({MAX_SUBFLOW_DEPTH})"))
                } else if ctx.call_stack.iter().any(|s| s == target_id) {
                    ("error", format!("Recursive cycle detected calling sub-flow '{target_id}'"))
                } else if let Some(sub_rec) = ctx.sub_flows.get(target_id) {
                    let mut final_port = "max_cycles";
                    let mut final_desc = format!(
                        "Reached maxCycles ({max_cycles}) running '{}'",
                        sub_rec.name
                    );
                    let mut total_changes: u32 = 0;

                    for cyc in 1..=max_cycles {
                        ctx.flow_vars.insert("cycle_index".into(), json!(cyc.to_string()));
                        ctx.flow_vars.insert(
                            "cycle_processed".into(),
                            json!(if total_changes > 0 { "true" } else { "false" }),
                        );
                        ctx.flow_vars.insert("total_changes".into(), json!(total_changes.to_string()));

                        let pre_path = st.path.clone();
                        let pre_modified = st.is_modified;
                        let pre_codec = st.video_codec.clone();
                        let pre_ext = st.extension.clone();
                        let pre_size = st.size_bytes;

                        ctx.call_stack.push(target_id.to_string());
                        let sub_res = simulate_graph_inner(
                            &sub_rec.graph,
                            st,
                            uncertainty,
                            sim_measured_metrics,
                            sim_metrics_plugin_uncertain,
                            ctx,
                            None,
                            Some(&sub_rec.name),
                            Some(cyc),
                            quality_adj,
                            depth + 1,
                        );
                        ctx.call_stack.pop();

                        match sub_res {
                            Ok(SimSubOutcome::Skipped) => {
                                if stop_on_skip {
                                    final_port = "converged";
                                    final_desc = format!(
                                        "Converged on cycle {cyc}/{max_cycles} ('{}' skipped)",
                                        sub_rec.name
                                    );
                                    break;
                                }
                            }
                            Ok(SimSubOutcome::Completed { commit }) => {
                                if propagate_commit && commit.is_some() {
                                    pending_commit = commit;
                                }
                                let changed = st.path != pre_path
                                    || (st.is_modified && !pre_modified)
                                    || st.video_codec != pre_codec
                                    || st.extension != pre_ext
                                    || st.size_bytes != pre_size;
                                if changed {
                                    total_changes += 1;
                                    ctx.flow_vars.insert("cycle_processed".into(), json!("true"));
                                    ctx.flow_vars.insert("total_changes".into(), json!(total_changes.to_string()));
                                    if stop_after_first {
                                        final_port = "converged";
                                        final_desc = format!(
                                            "Stopped after first modifying cycle {cyc}/{max_cycles} ('{}')",
                                            sub_rec.name
                                        );
                                        break;
                                    }
                                } else if stop_on_no_change {
                                    final_port = "converged";
                                    final_desc = format!(
                                        "Converged with no change on cycle {cyc}/{max_cycles} ('{}')",
                                        sub_rec.name
                                    );
                                    break;
                                }
                            }
                            Ok(SimSubOutcome::Failed(msg)) => {
                                final_port = "error";
                                final_desc = format!("Cycle {cyc} failed: {msg}");
                                break;
                            }
                            Err(e) => {
                                final_port = "error";
                                final_desc = format!("Cycle {cyc} error: {e}");
                                break;
                            }
                        }
                    }
                    (final_port, final_desc)
                } else {
                    let msg = format!("Referenced sub-flow '{target_id}' not found");
                    ctx.warnings.push(msg.clone());
                    ("error", msg)
                };

                ctx.visited[step_idx].branch_taken = Some(port.to_string());
                ctx.visited[step_idx].summary = desc.clone();
                let next = next_node_id(&edges_by_src, nid, port);
                if port == "error" && next.is_none() {
                    return Ok(SimSubOutcome::Failed(desc));
                }
                current_id = next;
                continue;
            }
            "check_media_property" => {
                let raw_json = st
                    .latest_probe
                    .as_ref()
                    .map(|p| &p.raw_json)
                    .or(st.current_probe_json.as_ref());
                let expected = render(cfg_str(node, "value", ""), ctx);
                let (port, desc) = eval_check_media_property(node, raw_json, &expected)?;
                summary = desc;
                branch_taken = Some(port.to_string());
                current_id = next_node_id(&edges_by_src, nid, port);
            }
            "check_video_codec"
            | "check_resolution"
            | "check_hdr"
            | "check_video_properties"
            | "check_container"
            | "check_audio_codec"
            | "check_audio_tracks"
            | "check_subtitle_codec"
            | "check_streams_count"
            | "check_file_age"
            | "check_media_type"
            | "check_file_changed" | "check_medium"
            | "check_file_size"
            | "check_bitrate"
            | "check_path_regex"
            | "compare_output_duration"
            | "compare_output_size" => {
                let uncertain = if let Some(warn) = uncertainty.warning_for(node) {
                    ctx.warnings.push(warn);
                    true
                } else {
                    false
                };
                if node.block_type == "check_video_properties" {
                    let mode = cfg_str(node, "mode", "is_interlaced");
                    let meta = st.video_metadata();
                    if mode == "has_chapters" && !meta.chapters_inspected {
                        ctx.warnings.push(format!(
                            "Node '{}': cached probe predates chapter inspection (-show_chapters); live execution will refresh the probe automatically.",
                            node.label
                        ));
                    } else if matches!(mode, "video_bitrate_gt" | "video_bitrate_lt")
                        && meta.video_bitrate_bps.is_none()
                    {
                        ctx.warnings.push(format!(
                            "Node '{}': video stream bitrate metadata is missing (use check_bitrate for container bitrate or run MKVPropEdit track statistics).",
                            node.label
                        ));
                    }
                } else if node.block_type == "check_hdr" {
                    let mode = cfg_str(node, "mode", "any_hdr");
                    let meta = st.video_metadata();
                    if matches!(mode, "hdr10_plus" | "dv_or_hdr10_plus")
                        && !meta.frame_side_data_inspected
                        && (st.video_bit_depth.unwrap_or(8) >= 10 || meta.is_any_hdr())
                    {
                        ctx.warnings.push(format!(
                            "Node '{}': cached probe predates decoded-frame HDR10+ side-data inspection; live execution will inspect frame side data automatically.",
                            node.label
                        ));
                    }
                }
                let (port, desc) = evaluate_condition(node, ctx.file, st)?;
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
            "check_hw_encoder" => {
                let (port, desc) = evaluate_hw_encoder(node, ctx.caps);
                summary = desc;
                branch_taken = Some(port.to_string());
                current_id = next_node_id(&edges_by_src, nid, port);
            }
            "check_quality_metric" => {
                let metric = cfg_str(node, "metric", "vmaf_neg");
                let stat = cfg_str(node, "stat", "mean");
                let op = cfg_str(node, "operator", "gte");
                let threshold = cfg_f64(node, "threshold", 93.0);
                if sim_measured_metrics.contains(metric) {
                    if *sim_metrics_plugin_uncertain {
                        ctx.warnings.push(format!(
                            "Node '{}' checks {} after an external plugin; if that plugin outputs a new working file, previously measured quality metrics will be invalidated and remeasurement will be required.",
                            node.label, metric
                        ));
                    } else {
                        ctx.warnings.push(format!(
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
                    ctx.warnings.push(format!(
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
                    force_conform: cfg_bool(node, "forceConform", false),
                    preserve_data_streams: cfg_bool(node, "preserveDataStreams", false),
                    hw_accel: parse_hw_pref(cfg_str(node, "hwAccel", "auto")),
                    ..Default::default()
                };
                summary = format!(
                    "Initialized FFmpeg builder (container={}, hwAccel={:?}{}{})",
                    ff.container,
                    ff.hw_accel,
                    if ff.force_conform { ", forceConform" } else { "" },
                    if ff.preserve_data_streams { ", keepData" } else { "" }
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_video" => {
                ff.codec = cfg_str(node, "codec", "hevc").to_string();
                let base_q = cfg_f64(node, "quality", 24.0).clamp(0.0, 51.0) as u8;
                if !ff.codec.eq_ignore_ascii_case("copy") {
                    ff.quality = quality_adj.map(|a| a.apply(base_q)).unwrap_or(base_q);
                    ff.quality_adjusted_by_retry = quality_adj.is_some();
                } else {
                    ff.quality = base_q;
                    ff.quality_adjusted_by_retry = false;
                }
                ff.preset = cfg_str(node, "preset", "medium").to_string();
                ff.max_height = cfg_f64(node, "maxHeight", 0.0) as i64;
                ff.video_extras = parse_video_extras(node);
                summary = format!(
                    "Video: codec={}, Q={}{}, preset={}{}",
                    ff.codec,
                    ff.quality,
                    if ff.quality != base_q {
                        format!(" (base {base_q})")
                    } else {
                        String::new()
                    },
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
                ff.audio_extras = parse_audio_extras(node);
                summary = format!("Audio mode: {}", ff.audio_mode);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_ensure_audio" => {
                let lang = render(cfg_str(node, "language", ""), ctx);
                let rule = parse_ensure_audio_node(node, &lang);
                summary = format!(
                    "Ensure audio ({}): {} {}ch (lang={})",
                    rule.mode,
                    rule.codec,
                    rule.channels,
                    if rule.language.is_empty() { "any" } else { &rule.language }
                );
                ff.ensure_audio_rules.push(rule);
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
                let mut acfg = parse_audio_track_filter_node(node)?;
                let rendered_langs = render(cfg_str(node, "keepLanguages", "eng, und"), ctx);
                acfg.keep_languages = parse_language_list(&rendered_langs);
                ff.audio_track_extras = parse_audio_track_extras(node);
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
                let mut scfg = parse_subtitle_track_filter_node(node)?;
                let rendered_langs = render(cfg_str(node, "keepLanguages", "eng, und"), ctx);
                scfg.keep_languages = parse_language_list(&rendered_langs);
                ff.subtitle_track_extras = parse_subtitle_track_extras(node);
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
            "ffmpeg_remove_streams" => {
                let val = render(cfg_str(node, "value", ""), ctx);
                let rule = parse_stream_remove_node(node, &val);
                summary = format!(
                    "Remove streams: scope={}, prop='{}', data={}, image={}",
                    rule.scope, rule.property, rule.remove_data_streams, rule.remove_image_streams
                );
                ff.remove_rules.push(rule);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_reorder_streams" => {
                let rc = parse_stream_reorder_node(node);
                summary = format!(
                    "Reorder streams: types=[{}], keys=[{}]",
                    rc.stream_type_order.join(","),
                    rc.sort_keys.join(",")
                );
                ff.reorder = Some(rc);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_metadata" => {
                let mcfg = parse_metadata_cleanup_node(node);
                ff.metadata_extras = parse_metadata_extras(node);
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
            "ffmpeg_hdr_options" => {
                let hcfg = parse_ffmpeg_hdr_options_node(node);
                summary = format!(
                    "HDR/Color: mode={}, deint={}, bitDepth={}, tune={}",
                    hcfg.hdr_mode, hcfg.deinterlace, hcfg.ten_bit_policy, hcfg.tune
                );
                ff.hdr_options = Some(hcfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_loudnorm" => {
                let lcfg = parse_ffmpeg_loudnorm_node(node, !st.audio_codecs.is_empty());
                summary = if lcfg.has_audio {
                    format!(
                        "Loudnorm ({}-pass): I={:.1} LUFS, TP={:.1} dBTP, LRA={:.1} LU{}",
                        if lcfg.params.dual_pass { 2 } else { 1 },
                        lcfg.params.target_i,
                        lcfg.params.target_tp,
                        lcfg.params.target_lra,
                        if ff.audio_mode.eq_ignore_ascii_case("copy") {
                            format!(" (re-encoding audio as {})", lcfg.fallback_audio_mode)
                        } else {
                            String::new()
                        }
                    )
                } else {
                    "Loudnorm skipped (source has no audio streams)".to_string()
                };
                ff.loudnorm = Some(lcfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_auto_crop" => {
                let acfg = parse_ffmpeg_auto_crop_node(node);
                summary = format!(
                    "Auto black-bar crop: limit={}, minCropPx={}, samples={} (crop rectangle measured at runtime)",
                    acfg.limit, acfg.min_crop_px, acfg.sample_count
                );
                ff.auto_crop = Some(acfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_live_size_guard" => {
                let gcfg = parse_ffmpeg_live_size_guard_node(node);
                summary = format!(
                    "Live output size guard: abort if > {:.1}% of source (projection active >= {:.0}% progress)",
                    gcfg.max_ratio_pct, gcfg.min_progress_pct
                );
                ff.live_size_guard = Some(gcfg);
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_custom_args" => {
                let in_res = render_custom_ffmpeg_args(cfg_str(node, "inputArgs", ""), |tok| render(tok, ctx));
                let out_res = render_custom_ffmpeg_args(cfg_str(node, "args", ""), |tok| render(tok, ctx));
                match (in_res, out_res) {
                    (Ok(in_tokens), Ok(out_tokens)) => {
                        ff.input_args.extend(in_tokens.clone());
                        ff.extra_args.extend(out_tokens.clone());
                        summary = format!(
                            "Appended {} input arg(s) and {} output arg(s)",
                            in_tokens.len(),
                            out_tokens.len()
                        );
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        summary = format!("Invalid FFmpeg custom args: {err}");
                        ctx.warnings.push(summary.clone());
                    }
                }
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "ffmpeg_execute" => {
                let tol = cfg_f64(node, "durationTolerancePct", 5.0);
                let mut exec_ff = ff.clone();
                if !exec_ff.quality_adjusted_by_retry && !exec_ff.codec.eq_ignore_ascii_case("copy") {
                    if let Some(adj) = quality_adj {
                        exec_ff.quality = adj.apply(exec_ff.quality);
                    }
                }
                let src_meta = st.video_metadata();
                if exec_ff.uses_extended_planner() {
                    let ext = resolve_target_container(&exec_ff.container, &st.extension);
                    let sim_out = PathBuf::from(ctx.cache_dir).join(format!("helm-sim.{ext}"));
                    let dummy_probe = st.latest_probe.clone().unwrap_or_else(|| MediaProbeSummary {
                        container: Some(st.extension.clone()),
                        video_codec: st.video_codec.clone(),
                        video_width: st.video_width,
                        video_height: st.video_height,
                        video_bit_depth: st.video_bit_depth,
                        hdr_format: st.hdr_format.clone(),
                        audio_codecs: st.audio_codecs.clone(),
                        subtitle_codecs: st.subtitle_codecs.clone(),
                        duration_secs: st.duration_secs,
                        bitrate_bps: st.bitrate_bps,
                        raw_json: st.current_probe_json.clone().unwrap_or_else(|| json!({})),
                    });
                    let hdr_tuple = exec_ff.hdr_options.as_ref().map(|h| {
                        (
                            h.hdr_mode.as_str(),
                            h.tonemap_algo.as_str(),
                            h.deinterlace.as_str(),
                            h.ten_bit_policy.as_str(),
                            h.tune.as_str(),
                        )
                    });
                    let ln_tuple = exec_ff.loudnorm.as_ref().filter(|l| l.has_audio).map(|l| {
                        (
                            &l.params,
                            l.fallback_audio_mode.as_str(),
                            l.per_stream_measured.as_slice(),
                            &l.extras,
                        )
                    });
                    let build_inp = FlowFfmpegBuildInput {
                        input_path: &st.path,
                        output_path: &sim_out,
                        source_ext: &st.extension,
                        input_probe: &dummy_probe,
                        source_meta: &src_meta,
                        caps: ctx.caps,
                        strip_attachments: false,
                        duration_tolerance_pct: tol,
                        duration_tolerance_secs: None,
                        container: &exec_ff.container,
                        force_conform: exec_ff.force_conform,
                        preserve_data_streams: exec_ff.preserve_data_streams,
                        hw_accel: exec_ff.hw_accel,
                        codec: &exec_ff.codec,
                        quality: exec_ff.quality,
                        preset: &exec_ff.preset,
                        max_height: exec_ff.max_height,
                        video_extras: &exec_ff.video_extras,
                        audio_mode: &exec_ff.audio_mode,
                        audio_extras: &exec_ff.audio_extras,
                        ensure_audio_rules: &exec_ff.ensure_audio_rules,
                        strip_subtitles: exec_ff.strip_subtitles,
                        audio_filter: exec_ff.track_plan.audio.as_ref(),
                        audio_track_extras: &exec_ff.audio_track_extras,
                        subtitle_filter: exec_ff.track_plan.subtitles.as_ref(),
                        subtitle_track_extras: &exec_ff.subtitle_track_extras,
                        metadata_cleanup: exec_ff.track_plan.metadata.as_ref(),
                        metadata_extras: &exec_ff.metadata_extras,
                        remove_rules: &exec_ff.remove_rules,
                        reorder: exec_ff.reorder.as_ref(),
                        hdr_mode: hdr_tuple,
                        auto_crop: exec_ff.auto_crop.as_ref().and_then(|c| c.resolved_crop.as_ref()),
                        loudnorm: ln_tuple,
                        input_args: &exec_ff.input_args,
                        extra_args: &exec_ff.extra_args,
                    };
                    match plan_and_build_flow_ffmpeg(&build_inp) {
                        Ok(planned) => {
                            for note in planned.notes {
                                ctx.warnings.push(note);
                            }
                            if planned.command.uses_gpu {
                                ctx.uses_gpu = true;
                            }
                            cmd_preview = Some(planned.command.preview.clone());
                            st.path = sim_out;
                            st.is_modified = true;
                            st.extension = planned.target_container.clone();
                            if is_audio_only_container(&planned.target_container) {
                                st.video_codec = None;
                                st.video_width = None;
                                st.video_height = None;
                            } else if !exec_ff.codec.eq_ignore_ascii_case("copy") {
                                st.video_codec = Some(exec_ff.codec.to_lowercase());
                            }
                            sim_measured_metrics.clear();
                            *sim_metrics_plugin_uncertain = false;
                            uncertainty.track_inventory = true;
                            uncertainty.size = true;
                            uncertainty.bitrate = true;
                            summary = format!(
                                "Would execute extended FFmpeg plan ({}) -> .{}",
                                if planned.command.uses_gpu { "GPU" } else { "CPU" },
                                planned.target_container
                            );
                            branch_taken = Some("success".into());
                            current_id = next_node_id(&edges_by_src, nid, "success");
                        }
                        Err(e) => {
                            summary = format!("Invalid FFmpeg config: {e}");
                            ctx.warnings.push(summary.clone());
                            branch_taken = Some("error".into());
                            current_id = next_node_id(&edges_by_src, nid, "error");
                        }
                    }
                } else {
                let built_res = exec_ff
                    .to_profile_with_context(
                        st.video_height,
                        st.video_codec.as_deref(),
                        st.video_bit_depth,
                        &src_meta,
                        ctx.caps,
                        tol,
                    )
                    .and_then(|prof| {
                    let ext = prof.target_container.trim().trim_start_matches('.');
                    let ext = if ext.is_empty() { "mkv" } else { ext }.to_string();
                    let sim_out = PathBuf::from(ctx.cache_dir).join(format!("helm-sim.{ext}"));
                    if exec_ff.track_plan.is_active() {
                        prof.validate().map_err(|msg| anyhow!(msg))?;
                        let inv = st.track_inventory();
                        if inv.is_none() {
                            ctx.warnings.push(
                                "File has no stored ffprobe stream data; track-level FFmpeg preview fell back to default stream mapping"
                                    .to_string(),
                            );
                        }
                        let (built, notes) = build_ffmpeg_command_with_tracks(
                            &st.path,
                            &sim_out,
                            &prof,
                            ctx.caps,
                            inv.as_ref(),
                            Some(&exec_ff.track_plan),
                        );
                        Ok((prof, ext, sim_out, built, notes))
                    } else {
                        let built = build_transcode_command(&st.path, &sim_out, &prof, ctx.caps)?;
                        Ok((prof, ext, sim_out, built, vec![]))
                    }
                });
                match built_res {
                    Ok((prof, ext, sim_out, built, notes)) => {
                        for note in notes {
                            ctx.warnings.push(note);
                        }
                        if built.uses_gpu {
                            ctx.uses_gpu = true;
                        }
                        cmd_preview = Some(built.preview.clone());
                        apply_simulated_ffmpeg_state(
                            &exec_ff,
                            &prof,
                            &ext,
                            sim_out,
                            st,
                            uncertainty,
                            sim_measured_metrics,
                            sim_metrics_plugin_uncertain,
                        );
                        let is_video_copy = prof.target_codec.eq_ignore_ascii_case("copy");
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
                        ctx.warnings.push(summary.clone());
                        branch_taken = Some("error".into());
                        current_id = next_node_id(&edges_by_src, nid, "error");
                    }
                }
                }
            }
            "ffmpeg_quality_stepdown" => {
                if ff.codec.eq_ignore_ascii_case("copy") {
                    summary = "Adaptive Quality Step-Down requires a video encoder (codec cannot be 'copy')".to_string();
                    ctx.warnings.push(summary.clone());
                    let next = next_node_id(&edges_by_src, nid, "error");
                    ctx.visited.push(SimulatedStep {
                        node_id: node.id.clone(),
                        block_type: node.block_type.clone(),
                        label: node.label.clone(),
                        branch_taken: Some("error".into()),
                        summary: summary.clone(),
                        command_preview: None,
                        sub_flow_name: sub_flow_name.map(str::to_string),
                        attempt,
                    });
                    if next.is_none() {
                        return Ok(SimSubOutcome::Failed(summary));
                    }
                    current_id = next;
                    continue;
                } else {
                    let start_cfg = cfg_f64(node, "startQuality", 0.0).clamp(0.0, 51.0) as u8;
                    let step = cfg_f64(node, "qualityStep", -2.0).clamp(-20.0, 20.0) as i32;
                    let min_q = cfg_f64(node, "minQuality", 16.0).clamp(0.0, 51.0) as u8;
                    let max_q = cfg_f64(node, "maxQuality", 34.0).clamp(0.0, 51.0) as u8;
                    let max_attempts = cfg_f64(node, "maxAttempts", 4.0).clamp(1.0, 10.0) as usize;
                    let metric = cfg_str(node, "metric", "vmaf_neg");
                    let stat = cfg_str(node, "stat", "mean");
                    let op = cfg_str(node, "operator", "gte");
                    let threshold = cfg_f64(node, "threshold", 93.0);
                    let max_size_pct = cfg_f64(node, "maxSizePct", 99.0);
                    let tol = cfg_f64(node, "durationTolerancePct", 5.0);

                    if matches!(metric, "vmaf_neg" | "cambi") && ctx.caps.vmaf_version.is_none() {
                        ctx.warnings.push(
                            "Standalone `vmaf` binary is not installed on this host (required for VMAF NEG / CAMBI)"
                                .into(),
                        );
                    }

                    // Apply retry quality_adj at most once: either to explicit startQuality, or to
                    // inherited ff.quality only if ffmpeg_video did not already apply it.
                    let effective_start = if start_cfg > 0 {
                        quality_adj.map(|a| a.apply(start_cfg)).unwrap_or(start_cfg)
                    } else if ff.quality_adjusted_by_retry {
                        ff.quality
                    } else {
                        quality_adj.map(|a| a.apply(ff.quality)).unwrap_or(ff.quality)
                    };
                    let ladder = compute_stepdown_ladder(
                        effective_start,
                        if step == 0 { -2 } else { step },
                        min_q.min(max_q),
                        max_q.max(min_q),
                        max_attempts,
                    );
                    let mut attempt_ff = ff.clone();
                    attempt_ff.quality = ladder.first().copied().unwrap_or(effective_start);

                    let src_meta = st.video_metadata();
                    let built_res = attempt_ff
                        .to_profile_with_context(
                            st.video_height,
                            st.video_codec.as_deref(),
                            st.video_bit_depth,
                            &src_meta,
                            ctx.caps,
                            tol,
                        )
                        .and_then(|prof| {
                        let ext = prof.target_container.trim().trim_start_matches('.');
                        let ext = if ext.is_empty() { "mkv" } else { ext }.to_string();
                        let sim_out = PathBuf::from(ctx.cache_dir).join(format!("helm-sim.{ext}"));
                        if attempt_ff.track_plan.is_active() {
                            prof.validate().map_err(|msg| anyhow!(msg))?;
                            let inv = st.track_inventory();
                            let (built, notes) = build_ffmpeg_command_with_tracks(
                                &st.path,
                                &sim_out,
                                &prof,
                                ctx.caps,
                                inv.as_ref(),
                                Some(&attempt_ff.track_plan),
                            );
                            Ok((prof, ext, sim_out, built, notes))
                        } else {
                            let built = build_transcode_command(&st.path, &sim_out, &prof, ctx.caps)?;
                            Ok((prof, ext, sim_out, built, vec![]))
                        }
                    });

                    match built_res {
                        Ok((prof, ext, sim_out, built, notes)) => {
                            for note in notes {
                                ctx.warnings.push(note);
                            }
                            if built.uses_gpu {
                                ctx.uses_gpu = true;
                            }
                            cmd_preview = Some(built.preview.clone());
                            apply_simulated_ffmpeg_state(
                                &attempt_ff,
                                &prof,
                                &ext,
                                sim_out,
                                st,
                                uncertainty,
                                sim_measured_metrics,
                                sim_metrics_plugin_uncertain,
                            );
                            match metric {
                                "vmaf_neg" | "cambi" => {
                                    sim_measured_metrics.insert("vmaf_neg");
                                    sim_measured_metrics.insert("cambi");
                                    sim_measured_metrics.insert("ssim");
                                }
                                "ssim" => {
                                    sim_measured_metrics.insert("ssim");
                                }
                                "ssimulacra2" => {
                                    sim_measured_metrics.insert("ssimulacra2");
                                }
                                _ => {}
                            }
                            let ladder_str = ladder
                                .iter()
                                .map(|q| format!("Q{q}"))
                                .collect::<Vec<_>>()
                                .join(" -> ");
                            let size_note = if max_size_pct > 0.0 {
                                format!(", size <= {max_size_pct:.0}%")
                            } else {
                                String::new()
                            };
                            ctx.warnings.push(format!(
                                "Node '{}' runs adaptive step-down [{ladder_str}] targeting {metric} ({stat}) {op} {threshold}{size_note} (real frame scoring required; assuming 'pass' in dry-run).",
                                node.label
                            ));
                            summary = format!(
                                "Adaptive step-down ({}) ladder [{ladder_str}] until {metric} {op} {threshold}{size_note}",
                                if built.uses_gpu { "GPU" } else { "CPU" }
                            );
                            branch_taken = Some("pass".into());
                            current_id = next_node_id(&edges_by_src, nid, "pass");
                        }
                        Err(e) => {
                            summary = format!("Invalid FFmpeg step-down config: {e}");
                            ctx.warnings.push(summary.clone());
                            let next = next_node_id(&edges_by_src, nid, "error");
                            ctx.visited.push(SimulatedStep {
                                node_id: node.id.clone(),
                                block_type: node.block_type.clone(),
                                label: node.label.clone(),
                                branch_taken: Some("error".into()),
                                summary: summary.clone(),
                                command_preview: None,
                                sub_flow_name: sub_flow_name.map(str::to_string),
                                attempt,
                            });
                            if next.is_none() {
                                return Ok(SimSubOutcome::Failed(summary));
                            }
                            current_id = next;
                            continue;
                        }
                    }
                }
            }
            "handbrake_encode" => {
                let mut prof = build_handbrake_profile(node);
                if let Some(adj) = quality_adj {
                    prof.quality = adj.apply(prof.quality);
                }
                let ext = prof.target_container.trim().trim_start_matches('.');
                let ext = if ext.is_empty() { "mkv" } else { ext };
                let sim_out = PathBuf::from(ctx.cache_dir).join(format!("helm-sim.{ext}"));
                if ctx.caps.handbrake_version.is_none() {
                    ctx.warnings.push("HandBrakeCLI is not installed on this host".to_string());
                }
                match build_transcode_command(&st.path, &sim_out, &prof, ctx.caps) {
                    Ok(built) => {
                        if built.uses_gpu {
                            ctx.uses_gpu = true;
                        }
                        cmd_preview = Some(built.preview.clone());
                        st.path = sim_out;
                        st.is_modified = true;
                        st.extension = ext.to_lowercase();
                        sim_measured_metrics.clear();
                        *sim_metrics_plugin_uncertain = false;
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
                            "Would execute HandBrakeCLI ({}, RF {}) -> simulated size ~65%",
                            if built.uses_gpu { "GPU" } else { "CPU" },
                            prof.quality
                        );
                        branch_taken = Some("success".into());
                        current_id = next_node_id(&edges_by_src, nid, "success");
                    }
                    Err(e) => {
                        summary = format!("Invalid HandBrakeCLI config: {e}");
                        ctx.warnings.push(summary.clone());
                        branch_taken = Some("error".into());
                        current_id = next_node_id(&edges_by_src, nid, "error");
                    }
                }
            }
            "mkvtoolnix_remux" => {
                let prof = build_mkv_profile(node);
                let sim_out = PathBuf::from(ctx.cache_dir).join("helm-sim.mkv");
                if ctx.caps.mkvmerge_version.is_none() {
                    ctx.warnings.push("mkvmerge is not installed on this host".to_string());
                }
                match build_transcode_command(&st.path, &sim_out, &prof, ctx.caps) {
                    Ok(built) => {
                        cmd_preview = Some(built.preview.clone());
                        st.path = sim_out;
                        st.is_modified = true;
                        st.extension = "mkv".to_string();
                        sim_measured_metrics.clear();
                        *sim_metrics_plugin_uncertain = false;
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
                        ctx.warnings.push(summary.clone());
                        branch_taken = Some("error".into());
                        current_id = next_node_id(&edges_by_src, nid, "error");
                    }
                }
            }
            "mkvpropedit_edit" => {
                let (edit_mode, opts) = parse_mkvpropedit_node(node);
                if ctx.caps.mkvpropedit_version.is_none() {
                    ctx.warnings
                        .push("mkvpropedit is not installed on this host".to_string());
                }
                if !st.extension.eq_ignore_ascii_case("mkv") {
                    summary = format!(
                        "Skipped MKVPropEdit: working file is '.{}' (MKV only)",
                        st.extension
                    );
                    branch_taken = Some("skipped".into());
                    current_id = next_node_id(&edges_by_src, nid, "skipped");
                } else if edit_mode != "in_place_source" && ctx.sim_in_place_edited {
                    summary = "Cannot run Working Copy MKVPropEdit after a Direct In-Place edit already modified the source file".to_string();
                    ctx.warnings.push(summary.clone());
                    branch_taken = Some("error".into());
                    current_id = next_node_id(&edges_by_src, nid, "error");
                } else {
                    let inv = st.track_inventory();
                    let editing_source_in_place = !st.is_modified && edit_mode == "in_place_source";
                    let sim_target = if editing_source_in_place {
                        st.path.clone()
                    } else {
                        PathBuf::from(ctx.cache_dir).join("helm-sim-propedit.mkv")
                    };
                    match build_mkvpropedit_command(
                        &sim_target,
                        &ctx.file.file_name,
                        &opts,
                        inv.as_ref(),
                    ) {
                        Ok(None) => {
                            summary = "MKVPropEdit no-op (no matching header/tag edits enabled)"
                                .to_string();
                            branch_taken = Some("skipped".into());
                            current_id = next_node_id(&edges_by_src, nid, "skipped");
                        }
                        Ok(Some(built)) => {
                            cmd_preview = Some(built.preview.clone());
                            // Header/flag/tag/statistics edits invalidate downstream track-flag,
                            // size, and BPS-derived bitrate predictions until real execution.
                            uncertainty.track_inventory = true;
                            uncertainty.size = true;
                            uncertainty.bitrate = true;
                            if editing_source_in_place {
                                ctx.sim_in_place_edited = true;
                                summary =
                                    "Would edit MKV headers/tags directly in place on source (embedded only, no staging)"
                                        .to_string();
                            } else {
                                st.path = sim_target;
                                st.is_modified = true;
                                summary = "Would copy MKV to isolated cache candidate and update headers/tags via mkvpropedit (zero remux)"
                                    .to_string();
                            }
                            branch_taken = Some("success".into());
                            current_id = next_node_id(&edges_by_src, nid, "success");
                        }
                        Err(e) => {
                            summary = format!("Invalid MKVPropEdit config: {e}");
                            ctx.warnings.push(summary.clone());
                            branch_taken = Some("error".into());
                            current_id = next_node_id(&edges_by_src, nid, "error");
                        }
                    }
                }
            }
            "extract_subtitles" => {
                let langs = cfg_str(node, "languages", "");
                let remove_emb = cfg_bool(node, "removeEmbedded", false);
                summary = format!(
                    "Would extract matching text subtitles to .srt (langs='{}', removeEmbedded={remove_emb})",
                    if langs.is_empty() { "all" } else { langs }
                );
                if remove_emb {
                    st.is_modified = true;
                    uncertainty.track_inventory = true;
                }
                branch_taken = Some("extracted".into());
                current_id = next_node_id(&edges_by_src, nid, "extracted");
            }
            "import_subtitles" => {
                let langs = cfg_str(node, "languages", "");
                summary = format!(
                    "Would discover & import matching sidecar subtitles (langs='{}')",
                    if langs.is_empty() { "all" } else { langs }
                );
                st.is_modified = true;
                uncertainty.track_inventory = true;
                branch_taken = Some("imported".into());
                current_id = next_node_id(&edges_by_src, nid, "imported");
            }
            "lookup_original_language" => {
                let out_var = cfg_str(node, "outputVar", "original_language").trim();
                let fb = cfg_str(node, "fallbackLanguage", "").trim();
                let sim_val = if !fb.is_empty() { fb } else { "eng" };
                if !out_var.is_empty() {
                    ctx.flow_vars.insert(out_var.to_string(), json!(sim_val));
                }
                summary = format!(
                    "Would query metadata API and set var.{out_var} (dry-run placeholder '{sim_val}')"
                );
                branch_taken = Some("found".into());
                current_id = next_node_id(&edges_by_src, nid, "found");
            }
            "health_check" => {
                let mode = cfg_str(node, "mode", "quick");
                let gpu_mode = cfg_str(node, "gpuMode", "off");
                summary = format!(
                    "Would run '{mode}' health check (gpu={gpu_mode}; assuming healthy in dry-run)"
                );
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
                    ctx.warnings.push(
                        "Measure Video Quality reached before any encode/remux block produced a working file"
                            .into(),
                    );
                }
                if (vmaf_neg || cambi) && ctx.caps.vmaf_version.is_none() {
                    ctx.warnings.push(
                        "Standalone `vmaf` binary is not installed on this host (required for VMAF NEG / CAMBI)"
                            .into(),
                    );
                }
                sim_measured_metrics.clear();
                *sim_metrics_plugin_uncertain = false;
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
                if ctx.sim_in_place_edited && !st.is_modified {
                    summary = "Direct in-place MKVPropEdit already updated source MKV; would refresh DB metadata".to_string();
                } else {
                    if !st.is_modified {
                        ctx.warnings.push("Replace Original reached before any encode/remux block produced a working file".into());
                    }
                    summary = "Would verify source unchanged and atomically commit output".to_string();
                }
                pending_commit = Some("replace");
                branch_taken = Some("done".into());
                current_id = next_node_id(&edges_by_src, nid, "done");
            }
            "stage_for_approval" => {
                if ctx.sim_in_place_edited {
                    ctx.warnings.push("Hold in Staging cannot run after a Direct In-Place MKVPropEdit already modified the source file".into());
                    summary = "Invalid: cannot stage after Direct In-Place source edit".to_string();
                } else {
                    if !st.is_modified {
                        ctx.warnings.push("Hold in Staging reached before any encode/remux block produced a working file".into());
                    }
                    summary = "Would hold verified output in Staging Queue for approval".to_string();
                }
                pending_commit = Some("stage");
                branch_taken = Some("done".into());
                current_id = next_node_id(&edges_by_src, nid, "done");
            }
            "http_webhook" => {
                let url = render(cfg_str(node, "url", ""), ctx);
                let ev = render(cfg_str(node, "eventName", "helm.flow.completed"), ctx);
                summary = if url.trim().is_empty() {
                    "Webhook skipped (URL empty)".to_string()
                } else {
                    format!("Would POST '{ev}' JSON to {url}")
                };
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "notify_integration" => {
                let target = render(cfg_str(node, "integrationName", ""), ctx);
                let target = target.trim();
                let ev = render(cfg_str(node, "eventName", "helm.flow.completed"), ctx);
                summary = if target.is_empty() {
                    "Integration notify skipped (integrationName empty)".to_string()
                } else {
                    format!("Would trigger Integration '{target}' with event '{ev}'")
                };
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "web_request" | "webRequest" => {
                let method = cfg_str(node, "method", "GET").trim().to_ascii_uppercase();
                let url = render(cfg_str(node, "url", ""), ctx);
                let expected = cfg_str(node, "expectedStatus", "200-299");
                summary = format!(
                    "Would send HTTP {method} to '{}' (expecting {expected}; assuming 'success' in dry-run)",
                    url.trim()
                );
                branch_taken = Some("success".into());
                current_id = next_node_id(&edges_by_src, nid, "success");
            }
            "notify_radarr_sonarr" | "notifyRadarrOrSonarr" => {
                let arr = cfg_str(node, "arr", "sonarr");
                let host = render(cfg_str(node, "host", ""), ctx);
                let unmonitor = cfg_bool(node, "unmonitor", false);
                summary = format!(
                    "Would notify {arr} at '{}' (unmonitor={unmonitor}; assuming 'out' in dry-run)",
                    host.trim()
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "add_to_radarr" => {
                let host = render(cfg_str(node, "host", ""), ctx);
                let term = render(cfg_str(node, "term", "{{file.stem}}"), ctx);
                summary = format!(
                    "Would add '{}' to Radarr at '{}' (assuming 'out' in dry-run)",
                    term.trim(),
                    host.trim()
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "apprise" => {
                let title = render(cfg_str(node, "title", "Helm Media Ops"), ctx);
                summary = format!("Would send Apprise notification '{title}'");
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "plex_refresh" => {
                let host = render(cfg_str(node, "host", ""), ctx);
                let section = cfg_str(node, "sectionId", "all");
                summary = format!(
                    "Would refresh Plex section '{section}' at '{}' with translated path",
                    host.trim()
                );
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "autoscan_notify" => {
                let mode = cfg_str(node, "mode", "autoscan");
                let host = render(cfg_str(node, "host", ""), ctx);
                summary = format!("Would notify {mode} at '{}'", host.trim());
                branch_taken = Some("out".into());
                current_id = next_node_id(&edges_by_src, nid, "out");
            }
            "external_plugin" => {
                let slug = cfg_str(node, "pluginSlug", "").trim();
                if !sim_measured_metrics.is_empty() {
                    *sim_metrics_plugin_uncertain = true;
                }
                ctx.warnings.push(format!(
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

        ctx.visited.push(SimulatedStep {
            node_id: node.id.clone(),
            block_type: node.block_type.clone(),
            label: node.label.clone(),
            branch_taken,
            summary,
            command_preview: cmd_preview,
            sub_flow_name: sub_flow_name.map(str::to_string),
            attempt,
        });
    }

    Ok(SimSubOutcome::Completed {
        commit: pending_commit,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_simulated_ffmpeg_state(
    ff: &FfmpegBuilderState,
    prof: &TranscodeProfile,
    ext: &str,
    sim_out: PathBuf,
    st: &mut WorkingState,
    uncertainty: &mut SimUncertainty,
    sim_measured_metrics: &mut HashSet<&'static str>,
    sim_metrics_plugin_uncertain: &mut bool,
) {
    st.path = sim_out;
    st.is_modified = true;
    st.extension = ext.to_lowercase();
    sim_measured_metrics.clear();
    *sim_metrics_plugin_uncertain = false;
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

enum SubFlowStatus {
    Completed { pending_commit: Option<&'static str> },
    Skipped { reason: String },
    Failed { message: String },
    Handoff {
        resume_node_id: String,
        required_tags: Vec<String>,
        require_embedded: bool,
    },
}

struct ExecEnv<'a> {
    job_id: &'a str,
    file: &'a MediaFile,
    lib: &'a Library,
    source_size_bytes: i64,
    cache_dir: &'a Path,
    caps: &'a NodeCapabilities,
    runtime_ctx: &'a FlowRuntimeContext,
    ptx: mpsc::UnboundedSender<RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
}

struct ExecState {
    st: WorkingState,
    /// Tracks any direct in-place mutation performed on the original source file (`in_place_source`
    /// mode) independently of the terminal flow outcome so database metadata is always reconciled
    /// and downstream cache-producing/staging steps are strictly blocked.
    in_place_mutation: Option<InPlaceSourceMutation>,
    /// Diagnostic quality metrics from a failed/exhausted attempt or sub-flow, kept strictly
    /// separate from `st.quality_metrics` so downstream quality gates and plugins never evaluate
    /// a discarded candidate's score against the retained working file.
    diagnostic_quality_metrics: Option<QualityMetricsSummary>,
    created_cache_files: Vec<PathBuf>,
    post_webhooks: Vec<PendingWebhook>,
    post_integrations: Vec<PendingIntegration>,
    flow_variables: serde_json::Map<String, serde_json::Value>,
    last_plugin: Option<String>,
    plugin_cycle: usize,
    error_message: Option<String>,
    steps: usize,
    call_stack: Vec<String>,
}

async fn cleanup_unkept_cache_files(files: Vec<PathBuf>, keep_a: Option<&Path>, keep_b: Option<&Path>) {
    for p in files {
        if keep_a.is_some_and(|k| k == p.as_path()) || keep_b.is_some_and(|k| k == p.as_path()) {
            continue;
        }
        let _ = fs::remove_file(&p).await;
    }
}

/// Execute a validated FlowGraph with optional server-local runtime context (installed external
/// plugins and transitive sub-flow snapshots).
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
    if !runtime_ctx.sub_flows.is_empty() {
        validate_flow_references(None, graph, &runtime_ctx.sub_flows)
            .map_err(|e| anyhow!("Invalid flow sub-flow references: {e}"))?;
    }

    let cache_dir = PathBuf::from(&lib.cache_dir);
    fs::create_dir_all(&cache_dir).await?;

    let env = ExecEnv {
        job_id,
        file,
        lib,
        source_size_bytes,
        cache_dir: &cache_dir,
        caps,
        runtime_ctx,
        ptx,
        ltx,
        cancel_rx,
    };

    let mut initial_st = WorkingState::from_media_file(file, source_size_bytes);
    if let Some((ref cache_path, ref ext, is_mod)) = runtime_ctx.initial_working_file {
        if is_mod {
            // Require the handoff checkpoint artifact to exist and probe cleanly; never silently
            // fall back to the original source file if a modified handoff artifact disappeared.
            let meta = fs::metadata(cache_path).await.map_err(|e| {
                anyhow!(
                    "Handoff working cache file missing or unreadable ({}): {e}",
                    cache_path.display()
                )
            })?;
            let size = meta.len() as i64;
            let probe = probe_file(cache_path).await.map_err(|e| {
                anyhow!(
                    "Handoff working cache file failed ffprobe verification ({}): {e}",
                    cache_path.display()
                )
            })?;
            initial_st.path = cache_path.clone();
            initial_st.extension = ext.clone();
            initial_st.size_bytes = size;
            initial_st.is_modified = true;
            initial_st.apply_in_place_probed(size, probe);
        }
    }
    if let Some(ref qm) = runtime_ctx.initial_quality_metrics {
        initial_st.quality_metrics = Some(qm.clone());
    }

    let mut state = ExecState {
        st: initial_st,
        in_place_mutation: None,
        diagnostic_quality_metrics: None,
        created_cache_files: Vec::new(),
        post_webhooks: Vec::new(),
        post_integrations: Vec::new(),
        flow_variables: runtime_ctx.initial_flow_variables.clone(),
        last_plugin: None,
        plugin_cycle: 0,
        error_message: runtime_ctx.initial_error_message.clone(),
        steps: 0,
        call_stack: Vec::new(),
    };

    let mut status_res = execute_graph_inner(
        graph,
        &env,
        &mut state,
        runtime_ctx.resume_from_node_id.as_deref(),
        None,
        0,
    )
    .await;

    // Flow-wide On Flow Error handler (single-shot; never runs on explicit user cancellation).
    let caught_error_msg: Option<String> = if *env.cancel_rx.borrow() {
        None
    } else {
        match &status_res {
            Ok(SubFlowStatus::Failed { message }) => Some(message.clone()),
            Err(e) => Some(e.to_string()),
            _ => None,
        }
    };
    if let Some(err_msg) = caught_error_msg {
        if let Some(err_node) = graph.nodes.iter().find(|n| n.block_type == "on_flow_error") {
            let _ = env.ltx.send(format!(
                "[helm:flow] Triggering On Flow Error handler '{}': {err_msg}",
                err_node.label
            ));
            state.error_message = Some(err_msg.clone());
            state
                .flow_variables
                .insert("last_error".to_string(), json!(err_msg));
            status_res = async {
                if cfg_bool(err_node, "resetWorkingFile", true) && state.in_place_mutation.is_none() {
                    state.st = runtime_ctx.original_input(file, source_size_bytes)?;
                }
                execute_graph_inner(graph, &env, &mut state, Some(err_node.id.as_str()), None, 0).await
            }.await;
        }
    }

    // A subtitle-only stage needs an independent preview for the existing review
    // and fingerprint machinery. Approval must never replace the original video.
    if matches!(status_res, Ok(SubFlowStatus::Completed { pending_commit: Some("stage") }))
        && !state.st.is_modified && !state.st.pending_subtitles.is_empty()
        && state.in_place_mutation.is_none()
    {
        let mut cancel = env.cancel_rx.clone();
        let preview = async {
            let mut input = fs::File::open(&state.st.path).await?;
            let temp = tempfile::Builder::new()
                .prefix("helm-sub-preview-")
                .suffix(&format!(".{}", state.st.extension))
                .tempfile_in(&cache_dir)?;
            let (output, path) = temp.into_parts();
            let mut output = fs::File::from_std(output);
            let bytes = tokio::select! {
                result = tokio::io::copy(&mut input, &mut output) => result?,
                Ok(()) = cancel.changed() => return Err(anyhow!("Job cancelled by user")),
            };
            output.sync_all().await?;
            anyhow::ensure!(bytes == source_size_bytes as u64, "Source changed during subtitle extraction");
            let probe = probe_file(&path).await?;
            Ok((path.keep()?, probe))
        }.await;
        match preview {
            Ok((path, probe)) => {
                state.created_cache_files.push(path.clone());
                state.st.path = path;
                state.st.latest_probe = Some(probe);
                state.st.is_modified = true;
                state.st.pending_subtitles.subtitles_only = true;
            }
            Err(err) => status_res = Err(err),
        }
    }
    // Only stand-alone exports have no video commit to carry the sidecars.
    let standalone_export = matches!(status_res, Ok(SubFlowStatus::Completed { pending_commit: Some("replace") }))
        || (matches!(status_res, Ok(SubFlowStatus::Completed { pending_commit: None }))
            && !lib.staging_mode && !graph.nodes.iter().any(|n| n.block_type == "stage_for_approval"));

    let report_metrics_for_skip_or_fail = || {
        state
            .st
            .quality_metrics
            .clone()
            .or_else(|| state.diagnostic_quality_metrics.clone())
    };

    let result: Result<FlowExecutionOutcome> = match status_res {
        Err(e) => {
            if state.in_place_mutation.is_some()
                || !state.post_webhooks.is_empty()
                || !state.post_integrations.is_empty()
            {
                // Preserve source-mutation accounting & any error-handler notifications.
                Ok(FlowExecutionOutcome::Fail {
                    message: e.to_string(),
                    quality_metrics: report_metrics_for_skip_or_fail(),
                    in_place_mutation: state.in_place_mutation.take(),
                    post_webhooks: std::mem::take(&mut state.post_webhooks),
                    post_integrations: std::mem::take(&mut state.post_integrations),
                })
            } else {
                Err(e)
            }
        }
        Ok(SubFlowStatus::Skipped { reason }) => Ok(FlowExecutionOutcome::Skip {
            reason,
            quality_metrics: report_metrics_for_skip_or_fail(),
            in_place_mutation: state.in_place_mutation.take(),
            post_webhooks: std::mem::take(&mut state.post_webhooks),
            post_integrations: std::mem::take(&mut state.post_integrations),
        }),
        Ok(SubFlowStatus::Handoff {
            resume_node_id,
            required_tags,
            require_embedded,
        }) => Ok(FlowExecutionOutcome::Handoff {
            resume_node_id,
            required_tags,
            require_embedded,
            cache_file: if state.st.is_modified {
                Some(state.st.path.clone())
            } else {
                None
            },
            target_container: state.st.extension.clone(),
            working_is_modified: state.st.is_modified,
            flow_variables: std::mem::take(&mut state.flow_variables),
            quality_metrics: state.st.quality_metrics.take(),
            error_message: state.error_message.take(),
            post_webhooks: std::mem::take(&mut state.post_webhooks),
            post_integrations: std::mem::take(&mut state.post_integrations),
        }),
        Ok(SubFlowStatus::Failed { message }) => Ok(FlowExecutionOutcome::Fail {
            message,
            quality_metrics: report_metrics_for_skip_or_fail(),
            in_place_mutation: state.in_place_mutation.take(),
            post_webhooks: std::mem::take(&mut state.post_webhooks),
            post_integrations: std::mem::take(&mut state.post_integrations),
        }),
        Ok(SubFlowStatus::Completed { pending_commit }) => match pending_commit {
            Some("replace") => {
                if let Some(mut mutation) = state.in_place_mutation.take() {
                    if let Some(probe) = mutation.probe.take() {
                        Ok(FlowExecutionOutcome::InPlaceUpdated {
                            size_bytes: mutation.size_bytes,
                            mtime_ms: mutation.mtime_ms,
                            probe,
                            last_command: mutation.last_command.or_else(|| state.st.last_command.clone()),
                            post_webhooks: std::mem::take(&mut state.post_webhooks),
                            post_integrations: std::mem::take(&mut state.post_integrations),
                        })
                    } else {
                        Ok(FlowExecutionOutcome::Fail {
                            message: "Direct in-place MKVPropEdit modified the source file, but post-edit metadata verification was unavailable".into(),
                            quality_metrics: report_metrics_for_skip_or_fail(),
                            in_place_mutation: Some(mutation),
                            post_webhooks: std::mem::take(&mut state.post_webhooks),
                            post_integrations: std::mem::take(&mut state.post_integrations),
                        })
                    }
                } else if !state.st.is_modified {
                    Ok(FlowExecutionOutcome::Skip {
                        reason: "Flow reached Replace Original without modifying the file".into(),
                        quality_metrics: report_metrics_for_skip_or_fail(),
                        in_place_mutation: None,
                        post_webhooks: std::mem::take(&mut state.post_webhooks),
                        post_integrations: std::mem::take(&mut state.post_integrations),
                    })
                } else {
                    let probe = match state.st.latest_probe.take() {
                        Some(p) => p,
                        None => probe_file(&state.st.path).await?,
                    };
                    Ok(FlowExecutionOutcome::Replace {
                        subtitles: std::mem::take(&mut state.st.pending_subtitles),
                        cache_file: state.st.path.clone(),
                        target_container: state.st.extension.clone(),
                        size_bytes: state.st.size_bytes,
                        probe,
                        last_command: state.st.last_command.clone(),
                        quality_metrics: state.st.quality_metrics.clone(),
                        post_webhooks: std::mem::take(&mut state.post_webhooks),
                        post_integrations: std::mem::take(&mut state.post_integrations),
                    })
                }
            }
            Some("stage") => {
                if let Some(mutation) = state.in_place_mutation.take() {
                    Ok(FlowExecutionOutcome::Fail {
                        message: "Direct in-place MKVPropEdit already modified the source file and cannot be held in Staging; use Working Copy mode instead".into(),
                        quality_metrics: report_metrics_for_skip_or_fail(),
                        in_place_mutation: Some(mutation),
                        post_webhooks: std::mem::take(&mut state.post_webhooks),
                        post_integrations: std::mem::take(&mut state.post_integrations),
                    })
                } else if !state.st.is_modified {
                    Ok(FlowExecutionOutcome::Skip {
                        reason: "Flow reached Hold in Staging without modifying the file".into(),
                        quality_metrics: report_metrics_for_skip_or_fail(),
                        in_place_mutation: None,
                        post_webhooks: std::mem::take(&mut state.post_webhooks),
                        post_integrations: std::mem::take(&mut state.post_integrations),
                    })
                } else {
                    let probe = match state.st.latest_probe.take() {
                        Some(p) => p,
                        None => probe_file(&state.st.path).await?,
                    };
                    Ok(FlowExecutionOutcome::Stage {
                        subtitles: std::mem::take(&mut state.st.pending_subtitles),
                        cache_file: state.st.path.clone(),
                        target_container: state.st.extension.clone(),
                        size_bytes: state.st.size_bytes,
                        probe,
                        last_command: state.st.last_command.clone(),
                        quality_metrics: state.st.quality_metrics.clone(),
                        post_webhooks: std::mem::take(&mut state.post_webhooks),
                        post_integrations: std::mem::take(&mut state.post_integrations),
                    })
                }
            }
            _ => {
                if let Some(mut mutation) = state.in_place_mutation.take() {
                    if let Some(probe) = mutation.probe.take() {
                        Ok(FlowExecutionOutcome::InPlaceUpdated {
                            size_bytes: mutation.size_bytes,
                            mtime_ms: mutation.mtime_ms,
                            probe,
                            last_command: mutation.last_command.or_else(|| state.st.last_command.clone()),
                            post_webhooks: std::mem::take(&mut state.post_webhooks),
                            post_integrations: std::mem::take(&mut state.post_integrations),
                        })
                    } else {
                        Ok(FlowExecutionOutcome::Fail {
                            message: "Direct in-place MKVPropEdit modified the source file, but post-edit metadata verification was unavailable".into(),
                            quality_metrics: report_metrics_for_skip_or_fail(),
                            in_place_mutation: Some(mutation),
                            post_webhooks: std::mem::take(&mut state.post_webhooks),
                            post_integrations: std::mem::take(&mut state.post_integrations),
                        })
                    }
                } else {
                    Ok(FlowExecutionOutcome::Skip {
                        reason: "Flow finished without a Replace or Stage action".into(),
                        quality_metrics: report_metrics_for_skip_or_fail(),
                        in_place_mutation: None,
                        post_webhooks: std::mem::take(&mut state.post_webhooks),
                        post_integrations: std::mem::take(&mut state.post_integrations),
                    })
                }
            }
        },
    };

    // Per-step checks cannot detect a small duration drift that accumulates over a chain.
    // Keep this check before cleanup so rejected outputs never survive as winning artifacts.
    let result = result.and_then(|outcome| {
        if lib.transcode_profile.duration_tolerance_secs.is_some() {
            if let FlowExecutionOutcome::Replace { probe, .. } | FlowExecutionOutcome::Stage { probe, .. } = &outcome {
                helm_media::verify_duration_tolerance(
                    file.duration_secs, probe.duration_secs, &lib.transcode_profile,
                )?;
            }
        }
        Ok(outcome)
    });

    let result = if standalone_export && !state.st.pending_subtitles.is_empty()
        && matches!(result, Ok(FlowExecutionOutcome::Skip { .. }))
    {
        let source = PathBuf::from(&file.abs_path);
        let subtitles = state.st.pending_subtitles;
        let published = tokio::task::spawn_blocking(move || {
            subtitles.publish(&source)?.commit();
            Ok::<_, anyhow::Error>(())
        }).await?;
        published.and(result)
    } else { result };

    // Clean up ALL intermediate cache files, keeping only the winning final cache_file (if any)
    let keep_path: Option<&Path> = match &result {
        Ok(FlowExecutionOutcome::Replace { cache_file, .. })
        | Ok(FlowExecutionOutcome::Stage { cache_file, .. }) => Some(cache_file.as_path()),
        Ok(FlowExecutionOutcome::Handoff { cache_file, .. }) => cache_file.as_deref(),
        _ => None,
    };
    cleanup_unkept_cache_files(state.created_cache_files, keep_path, None).await;

    result
}

fn execute_graph_inner<'a>(
    graph: &'a FlowGraph,
    env: &'a ExecEnv<'a>,
    state: &'a mut ExecState,
    entry_node_id: Option<&'a str>,
    quality_adj: Option<QualityAdjustment>,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<SubFlowStatus>> + Send + 'a>> {
    Box::pin(async move {
        validate_flow_graph(graph).map_err(|e| anyhow!("Invalid flow graph: {e}"))?;

        let node_map: HashMap<&str, &FlowNode> =
            graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut edges_by_src: HashMap<(&str, &str), &str> = HashMap::new();
        for e in &graph.edges {
            edges_by_src.insert((e.source.as_str(), e.source_handle.as_str()), e.target.as_str());
        }

        let entry_id = if let Some(eid) = entry_node_id {
            let Some(resume_node) = node_map.get(eid) else {
                return Err(anyhow!(
                    "Handoff resume node '{eid}' no longer exists in flow graph"
                ));
            };
            if resume_node.block_type != "require_node_tag" && resume_node.block_type != "on_flow_error" {
                return Err(anyhow!(
                    "Handoff resume node '{eid}' has unexpected block type '{}' (expected require_node_tag)",
                    resume_node.block_type
                ));
            }
            eid
        } else {
            graph
                .nodes
                .iter()
                .find(|n| n.block_type == "input_file")
                .ok_or_else(|| anyhow!("Flow has no input_file node"))?
                .id
                .as_str()
        };

        let mut ff = FfmpegBuilderState::default();
        let mut pending_commit: Option<&'static str> = None; // "replace" | "stage"
        let mut current_id = Some(entry_id);
        let depth_prefix = if depth > 0 {
            format!("[sub:d{depth}] ")
        } else {
            String::new()
        };

        let job_id = env.job_id;
        let file = env.file;
        let lib = env.lib;
        let cache_dir = env.cache_dir;
        let caps = env.caps;
        let runtime_ctx = env.runtime_ctx;
        let ptx = &env.ptx;
        let ltx = &env.ltx;
        let cancel_rx = &env.cancel_rx;

        while let Some(nid) = current_id {
            if *cancel_rx.borrow() {
                return Err(anyhow!("Job cancelled by user"));
            }
            state.steps += 1;
            if state.steps > MAX_FLOW_STEPS {
                return Err(anyhow!("Flow exceeded maximum step limit ({MAX_FLOW_STEPS})"));
            }

            let steps = state.steps;
            let Some(&node) = node_map.get(nid) else {
                return Err(anyhow!(
                    "Flow node '{nid}' no longer exists in graph"
                ));
            };
            let _ = ltx.send(format!(
                "[helm:flow] {depth_prefix}Step {steps}: {} ({})",
                node.label, node.block_type
            ));
            let render = |raw: &str, st_ref: &ExecState| {
                interpolate_template(
                    raw,
                    file,
                    &lib.id,
                    &lib.name,
                    &st_ref.flow_variables,
                    &lib.variables,
                    &runtime_ctx.global_variables,
                    st_ref.error_message.as_deref(),
                )
            };

            match node.block_type.as_str() {
                "input_file" | "on_flow_error" => {
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "file_hash" => {
                    let key = cfg_str(node, "key", "digest").trim();
                    let path = if cfg_bool(node, "original", false) {
                        Path::new(&file.abs_path)
                    } else {
                        &state.st.path
                    };
                    let value = match cfg_str(node, "algorithm", "sha256") {
                        "sha256" => flow_hash::<sha2::Sha256>(path, cancel_rx).await?,
                        "sha512" => flow_hash::<sha2::Sha512>(path, cancel_rx).await?,
                        _ => return Err(anyhow!("Unknown hash algorithm")),
                    };
                    state.flow_variables.insert(key.to_string(), json!(value));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "check_sibling" => {
                    let matched = sibling_matches(
                        Path::new(&file.abs_path),
                        cfg_str(node, "suffix", ".en.srt"),
                        cfg_f64(node, "height", 0.),
                    )
                    .await?;
                    current_id = next_node_id(&edges_by_src, nid, if matched { "true" } else { "false" });
                }
                "workspace_copy" => {
                    anyhow::ensure!(
                        state.in_place_mutation.is_none(),
                        "Cannot copy after direct edits"
                    );
                    let ext = &state.st.extension;
                    anyhow::ensure!(
                        !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()),
                        "Invalid working extension"
                    );
                    let target = cache_dir.join(format!(
                        "helm-{job_id}-s{steps}-{}.{ext}",
                        Uuid::new_v4().simple()
                    ));
                    let mut input = fs::File::open(&state.st.path).await?;
                    let before = input.metadata().await?;
                    let mut output = fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&target)
                        .await?;
                    state.created_cache_files.push(target.clone());
                    let mut cancel = cancel_rx.clone();
                    let size = tokio::select! {
                        result=tokio::io::copy(&mut input,&mut output)=>result?,
                        Ok(())=cancel.changed()=>return Err(anyhow!("Job cancelled by user")),
                    };
                    output.sync_all().await?;
                    anyhow::ensure!(
                        size == before.len()
                            && metadata_identity(&before) == metadata_identity(&input.metadata().await?),
                        "File changed during copy"
                    );
                    state.st.path = target;
                    state.st.size_bytes = size as i64;
                    state.st.is_modified = true;
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "workspace_reset" => {
                    anyhow::ensure!(
                        state.in_place_mutation.is_none(),
                        "Cannot reset after direct edits"
                    );
                    state.st = runtime_ctx.original_input(file, env.source_size_bytes)?;
                    if cfg_bool(node, "clear", false) {
                        cleanup_unkept_cache_files(
                            std::mem::take(&mut state.created_cache_files),
                            None,
                            None,
                        )
                        .await;
                    }
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "set_variable" => {
                    let key = cfg_str(node, "key", "").trim().to_string();
                    let val = render(cfg_str(node, "value", ""), state);
                    if !key.is_empty() {
                        state.flow_variables.insert(key.clone(), json!(val));
                        let _ = ltx.send(format!(
                            "[helm:flow] {depth_prefix}Set var.{key} = \"{val}\""
                        ));
                    }
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "check_variable" => {
                    let key = cfg_str(node, "key", "").trim();
                    let op = cfg_str(node, "operator", "equals");
                    let expected = render(cfg_str(node, "value", ""), state);
                    let actual = resolve_flow_variable(
                        key,
                        &state.flow_variables,
                        &lib.variables,
                        &runtime_ctx.global_variables,
                    );
                    let matched = evaluate_variable_condition(actual.as_deref(), op, &expected);
                    let branch = if matched { "true" } else { "false" };
                    let _ = ltx.send(format!(
                        "[helm:flow] {depth_prefix}Check var.{key} ({}) {op} \"{expected}\" -> {branch}",
                        actual.as_deref().unwrap_or("<unset>")
                    ));
                    current_id = next_node_id(&edges_by_src, nid, branch);
                }
                "require_node_tag" => {
                    let raw_tags = cfg_str(node, "tags", "");
                    let req_tags = helm_core::normalize_node_tags(vec![raw_tags.to_string()]);
                    let req_emb = cfg_bool(node, "requireEmbedded", false);
                    let already_resumed_here = entry_node_id == Some(nid);
                    let node_matches = (!req_emb || runtime_ctx.is_embedded)
                        && helm_core::node_matches_required_tags(&runtime_ctx.node_tags, &req_tags);
                    if already_resumed_here || node_matches {
                        let _ = ltx.send(format!(
                            "[helm:flow] {depth_prefix}Node satisfies tag requirement [{}]{}",
                            req_tags.join(", "),
                            if req_emb { " + embedded" } else { "" }
                        ));
                        current_id = next_node_id(&edges_by_src, nid, "out");
                    } else if depth > 0 {
                        return Err(anyhow!(
                            "Require Node Tag handoff is only supported at top-level flow scope"
                        ));
                    } else if state.in_place_mutation.is_some() {
                        return Err(anyhow!(
                            "Cannot hand off to another worker after a direct in-place MKVPropEdit"
                        ));
                    } else if ff.builder_active {
                        return Err(anyhow!(
                            "Cannot hand off mid-flow inside an unfinished FFmpeg builder sequence; place require_node_tag before ffmpeg_begin or after ffmpeg_execute"
                        ));
                    } else if !state.st.pending_subtitles.is_empty() {
                        return Err(anyhow!("Cannot hand off pending subtitles. Require the worker before extraction."));
                    } else if pending_commit.is_some() {
                        return Err(anyhow!(
                            "Cannot hand off mid-flow after replace_original or stage_for_approval"
                        ));
                    } else {
                        let _ = ltx.send(format!(
                            "[helm:flow] Handing off mid-flow to worker with tags [{}]{}",
                            req_tags.join(", "),
                            if req_emb { " + embedded server" } else { "" }
                        ));
                        return Ok(SubFlowStatus::Handoff {
                            resume_node_id: nid.to_string(),
                            required_tags: req_tags,
                            require_embedded: req_emb,
                        });
                    }
                }
                "comment" => {
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "stop_skip" => {
                    let reason = render(cfg_str(node, "reason", "Skipped by flow"), state);
                    if pending_commit.is_some() {
                        // Match simulator: a commit/stage action already occurred on this path,
                        // so stopping here preserves that pending output instead of discarding it.
                        let _ = ltx.send(format!(
                            "[helm:flow] {depth_prefix}Stopping branch after pending output action: {reason}"
                        ));
                        break;
                    }
                    let _ = ltx.send(format!("[helm:flow] {depth_prefix}Stopping cleanly: {reason}"));
                    return Ok(SubFlowStatus::Skipped { reason });
                }
                "fail_flow" => {
                    let msg = render(cfg_str(node, "message", "Flow failed"), state);
                    return Ok(SubFlowStatus::Failed { message: msg });
                }
                "sub_flow" => {
                    let target_id = cfg_str(node, "flowId", "").trim().to_string();
                    let input_source = cfg_str(node, "inputSource", "working");
                    let propagate_commit = cfg_bool(node, "propagateCommit", false);

                    if depth >= MAX_SUBFLOW_DEPTH {
                        let err = anyhow!("Sub-flow nesting depth limit ({MAX_SUBFLOW_DEPTH}) exceeded");
                        let _ = ltx.send(format!("[helm:subflow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    if state.call_stack.iter().any(|s| s == &target_id) {
                        let err = anyhow!("Recursive sub-flow call to '{target_id}' blocked");
                        let _ = ltx.send(format!("[helm:subflow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let Some(sub_rec) = runtime_ctx.sub_flows.get(&target_id) else {
                        let err = anyhow!("Referenced sub-flow '{target_id}' not found in runtime snapshot");
                        let _ = ltx.send(format!("[helm:subflow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    };

                    let _ = ltx.send(format!(
                        "[helm:subflow] Entering '{}' (v{}, input={input_source}, propagateCommit={propagate_commit})",
                        sub_rec.name, sub_rec.version
                    ));

                    let pre_path = state.st.path.clone();
                    let parent_qm_var = state.flow_variables.get("qualityMetrics").cloned();
                    let mut child_vars = state.flow_variables.clone();
                    let child_start_st = if input_source == "original" {
                        // Switching input to the original source invalidates the parent encode's
                        // plugin-visible qualityMetrics inside the child.
                        child_vars.remove("qualityMetrics");
                        // Original input resets the video, not the batch of pending
                        // exports. A child may return only subtitles while the parent
                        // retains a video whose embedded tracks were already removed.
                        WorkingState {
                            pending_subtitles: state.st.pending_subtitles.clone(),
                            ..runtime_ctx.original_input(file, env.source_size_bytes)?
                        }
                    } else {
                        state.st.clone()
                    };
                    let mut child_state = ExecState {
                        st: child_start_st,
                        diagnostic_quality_metrics: None,
                        created_cache_files: Vec::new(),
                        post_webhooks: Vec::new(),
                        post_integrations: Vec::new(),
                        flow_variables: child_vars,
                        last_plugin: state.last_plugin.clone(),
                        plugin_cycle: state.plugin_cycle,
                        steps: state.steps,
                        call_stack: state.call_stack.clone(),
                        in_place_mutation: state.in_place_mutation.clone(),
                        error_message: state.error_message.clone(),
                    };
                    child_state.call_stack.push(target_id.clone());

                    let child_res = execute_graph_inner(
                        &sub_rec.graph,
                        env,
                        &mut child_state,
                        None,
                        quality_adj,
                        depth + 1,
                    )
                    .await;
                    state.steps = child_state.steps;
                    let child_mutated_in_place = child_state.in_place_mutation.is_some();
                    if let Some(m) = child_state.in_place_mutation.take() {
                        if !state.st.is_modified {
                            if let Some(ref p) = m.probe {
                                state.st.apply_in_place_probed(m.size_bytes, p.clone());
                            }
                        }
                        state.in_place_mutation = Some(m);
                    }

                    match child_res {
                        Ok(SubFlowStatus::Completed { pending_commit: child_commit }) => {
                            let adopt_st = input_source == "working"
                                || child_state.st.is_modified
                                || child_mutated_in_place;
                            if adopt_st {
                                let keep_child_path = child_state.st.path.clone();
                                // Clean up intermediate child cache files immediately, keeping the winning output
                                let mut to_remove = Vec::new();
                                for p in child_state.created_cache_files {
                                    if p == keep_child_path {
                                        state.created_cache_files.push(p);
                                    } else {
                                        to_remove.push(p);
                                    }
                                }
                                cleanup_unkept_cache_files(
                                    to_remove,
                                    Some(keep_child_path.as_path()),
                                    Some(pre_path.as_path()),
                                )
                                .await;
                                state.st = child_state.st;
                                state.diagnostic_quality_metrics = child_state.diagnostic_quality_metrics;
                                state.flow_variables = child_state.flow_variables;
                                if let Some(qm) = state.st.quality_metrics.as_ref() {
                                    if let Ok(val) = serde_json::to_value(qm) {
                                        state.flow_variables.insert("qualityMetrics".into(), val);
                                    }
                                } else {
                                    state.flow_variables.remove("qualityMetrics");
                                }
                            } else {
                                cleanup_unkept_cache_files(
                                    child_state.created_cache_files,
                                    Some(pre_path.as_path()),
                                    None,
                                )
                                .await;
                                if !child_state.st.pending_subtitles.is_empty() {
                                    state.st.pending_subtitles = child_state.st.pending_subtitles;
                                }
                                // Parent retained its own working file: preserve parent's
                                // quality_metrics and plugin-visible qualityMetrics verbatim!
                                state.flow_variables = child_state.flow_variables;
                                match parent_qm_var {
                                    Some(val) => {
                                        state.flow_variables.insert("qualityMetrics".into(), val);
                                    }
                                    None => {
                                        state.flow_variables.remove("qualityMetrics");
                                    }
                                }
                            }
                            state.post_webhooks.extend(child_state.post_webhooks);
                            state.post_integrations.extend(child_state.post_integrations);
                            if propagate_commit {
                                if let Some(c) = child_commit {
                                    pending_commit = Some(c);
                                }
                            }
                            let _ = ltx.send(format!(
                                "[helm:subflow] '{}' completed -> branch 'done'",
                                sub_rec.name
                            ));
                            current_id = next_node_id(&edges_by_src, nid, "done");
                        }
                        Ok(SubFlowStatus::Skipped { reason }) => {
                            cleanup_unkept_cache_files(
                                child_state.created_cache_files,
                                Some(pre_path.as_path()),
                                None,
                            )
                            .await;
                            if let Some(diag) = child_state
                                .st
                                .quality_metrics
                                .or(child_state.diagnostic_quality_metrics)
                            {
                                state.diagnostic_quality_metrics = Some(diag);
                            }
                            let _ = ltx.send(format!(
                                "[helm:subflow] '{}' skipped ({reason}) -> branch 'skipped'",
                                sub_rec.name
                            ));
                            current_id = next_node_id(&edges_by_src, nid, "skipped");
                        }
                        Ok(SubFlowStatus::Handoff { .. }) => {
                            return Err(anyhow!("Sub-flow handoff is not supported inside nested sub-flows"));
                        }
                        Ok(SubFlowStatus::Failed { message }) => {
                            cleanup_unkept_cache_files(
                                child_state.created_cache_files,
                                Some(pre_path.as_path()),
                                None,
                            )
                            .await;
                            if let Some(diag) = child_state
                                .st
                                .quality_metrics
                                .or(child_state.diagnostic_quality_metrics)
                            {
                                state.diagnostic_quality_metrics = Some(diag);
                            }
                            let _ = ltx.send(format!(
                                "[helm:subflow] '{}' failed: {message}",
                                sub_rec.name
                            ));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Ok(SubFlowStatus::Failed { message });
                            }
                        }
                        Err(err) => {
                            cleanup_unkept_cache_files(
                                child_state.created_cache_files,
                                Some(pre_path.as_path()),
                                None,
                            )
                            .await;
                            if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                return Err(err);
                            }
                            let _ = ltx.send(format!(
                                "[helm:subflow] '{}' error: {err}",
                                sub_rec.name
                            ));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "retry_sub_flow" => {
                    let target_id = cfg_str(node, "flowId", "").trim().to_string();
                    let max_attempts = cfg_f64(node, "maxAttempts", 3.0).clamp(1.0, 10.0) as u32;
                    let quality_step = cfg_f64(node, "qualityStep", -2.0).clamp(-20.0, 20.0) as i32;
                    let min_q = cfg_f64(node, "minQuality", 14.0).clamp(0.0, 51.0) as u8;
                    let max_q = cfg_f64(node, "maxQuality", 36.0).clamp(0.0, 51.0) as u8;
                    let retry_on_skip = cfg_bool(node, "retryOnSkip", false);
                    let propagate_commit = cfg_bool(node, "propagateCommit", false);

                    if depth >= MAX_SUBFLOW_DEPTH {
                        let err = anyhow!("Sub-flow nesting depth limit ({MAX_SUBFLOW_DEPTH}) exceeded");
                        let _ = ltx.send(format!("[helm:retry] {err}"));
                        if let Some(ex_next) = next_node_id(&edges_by_src, nid, "exhausted") {
                            current_id = Some(ex_next);
                            continue;
                        }
                        return Err(err);
                    }
                    if state.call_stack.iter().any(|s| s == &target_id) {
                        let err = anyhow!("Recursive sub-flow call to '{target_id}' blocked");
                        let _ = ltx.send(format!("[helm:retry] {err}"));
                        if let Some(ex_next) = next_node_id(&edges_by_src, nid, "exhausted") {
                            current_id = Some(ex_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let Some(sub_rec) = runtime_ctx.sub_flows.get(&target_id) else {
                        let err = anyhow!("Referenced sub-flow '{target_id}' not found in runtime snapshot");
                        let _ = ltx.send(format!("[helm:retry] {err}"));
                        if let Some(ex_next) = next_node_id(&edges_by_src, nid, "exhausted") {
                            current_id = Some(ex_next);
                            continue;
                        }
                        return Err(err);
                    };

                    let base_st = state.st.clone();
                    let base_vars = state.flow_variables.clone();
                    let mut last_attempt_metrics: Option<QualityMetricsSummary> = None;
                    let mut last_error_msg: Option<String> = None;
                    let mut loop_branch: &'static str = "exhausted";

                    for attempt in 1..=max_attempts {
                        if *cancel_rx.borrow() {
                            return Err(anyhow!("Job cancelled by user"));
                        }
                        let offset = (attempt as i32 - 1) * quality_step;
                        let attempt_adj = QualityAdjustment::compose(
                            quality_adj,
                            offset,
                            min_q.min(max_q),
                            max_q.max(min_q),
                        );

                        let _ = ltx.send(format!(
                            "[helm:retry] Attempt {attempt}/{max_attempts} invoking '{}' (qualityOffset={:+}, clamp {}..={})",
                            sub_rec.name,
                            attempt_adj.offset,
                            attempt_adj.min,
                            attempt_adj.max
                        ));

                        let mut attempt_vars = base_vars.clone();
                        attempt_vars.insert("retryAttempt".into(), json!(attempt));
                        attempt_vars.insert("retryMaxAttempts".into(), json!(max_attempts));
                        attempt_vars.insert("retryQualityOffset".into(), json!(attempt_adj.offset));

                        let mut child_state = ExecState {
                            st: base_st.clone(),
                            diagnostic_quality_metrics: None,
                            created_cache_files: Vec::new(),
                            post_webhooks: Vec::new(),
                            post_integrations: Vec::new(),
                            flow_variables: attempt_vars,
                            last_plugin: state.last_plugin.clone(),
                            plugin_cycle: state.plugin_cycle,
                            steps: state.steps,
                            call_stack: state.call_stack.clone(),
                            in_place_mutation: state.in_place_mutation.clone(),
                            error_message: state.error_message.clone(),
                        };
                        child_state.call_stack.push(target_id.clone());

                        let child_res = execute_graph_inner(
                            &sub_rec.graph,
                            env,
                            &mut child_state,
                            None,
                            Some(attempt_adj),
                            depth + 1,
                        )
                        .await;
                        state.steps = child_state.steps;
                        if let Some(m) = child_state.in_place_mutation.take() {
                            if !state.st.is_modified {
                                if let Some(ref p) = m.probe {
                                    state.st.apply_in_place_probed(m.size_bytes, p.clone());
                                }
                            }
                            state.in_place_mutation = Some(m);
                            cleanup_unkept_cache_files(
                                child_state.created_cache_files,
                                Some(base_st.path.as_path()),
                                None,
                            )
                            .await;
                            return Err(anyhow!(
                                "Retry loop cannot continue after a Direct In-Place MKVPropEdit modified the source file; switch editMode to 'Working Copy in Cache'"
                            ));
                        }

                        match child_res {
                            Ok(SubFlowStatus::Completed { pending_commit: child_commit }) => {
                                let keep_child_path = child_state.st.path.clone();
                                let mut to_remove = Vec::new();
                                for p in child_state.created_cache_files {
                                    if p == keep_child_path {
                                        state.created_cache_files.push(p);
                                    } else {
                                        to_remove.push(p);
                                    }
                                }
                                cleanup_unkept_cache_files(
                                    to_remove,
                                    Some(keep_child_path.as_path()),
                                    Some(base_st.path.as_path()),
                                )
                                .await;

                                state.st = child_state.st;
                                state.diagnostic_quality_metrics = child_state.diagnostic_quality_metrics;
                                state.post_webhooks.extend(child_state.post_webhooks);
                                state.post_integrations.extend(child_state.post_integrations);
                                state.flow_variables = child_state.flow_variables;
                                if propagate_commit {
                                    if let Some(c) = child_commit {
                                        pending_commit = Some(c);
                                    }
                                }
                                let _ = ltx.send(format!(
                                    "[helm:retry] Attempt {attempt}/{max_attempts} passed -> branch 'pass'"
                                ));
                                loop_branch = "pass";
                                break;
                            }
                            Ok(SubFlowStatus::Skipped { reason }) => {
                                cleanup_unkept_cache_files(
                                    child_state.created_cache_files,
                                    Some(base_st.path.as_path()),
                                    None,
                                )
                                .await;
                                if let Some(diag) = child_state
                                    .st
                                    .quality_metrics
                                    .or(child_state.diagnostic_quality_metrics)
                                {
                                    last_attempt_metrics = Some(diag);
                                }
                                if !retry_on_skip {
                                    let _ = ltx.send(format!(
                                        "[helm:retry] Attempt {attempt}/{max_attempts} skipped ({reason}) -> exiting loop via 'skipped'"
                                    ));
                                    loop_branch = "skipped";
                                    break;
                                }
                                let _ = ltx.send(format!(
                                    "[helm:retry] Attempt {attempt}/{max_attempts} skipped ({reason}); retrying..."
                                ));
                                last_error_msg = Some(reason);
                            }
                            Ok(SubFlowStatus::Handoff { .. }) => {
                                return Err(anyhow!("Sub-flow handoff is not supported inside retry sub-flows"));
                            }
                            Ok(SubFlowStatus::Failed { message }) => {
                                cleanup_unkept_cache_files(
                                    child_state.created_cache_files,
                                    Some(base_st.path.as_path()),
                                    None,
                                )
                                .await;
                                if let Some(diag) = child_state
                                    .st
                                    .quality_metrics
                                    .or(child_state.diagnostic_quality_metrics)
                                {
                                    last_attempt_metrics = Some(diag);
                                }
                                let _ = ltx.send(format!(
                                    "[helm:retry] Attempt {attempt}/{max_attempts} failed: {message}"
                                ));
                                last_error_msg = Some(message);
                            }
                            Err(err) => {
                                cleanup_unkept_cache_files(
                                    child_state.created_cache_files,
                                    Some(base_st.path.as_path()),
                                    None,
                                )
                                .await;
                                if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                    return Err(err);
                                }
                                let _ = ltx.send(format!(
                                    "[helm:retry] Attempt {attempt}/{max_attempts} errored: {err}"
                                ));
                                last_error_msg = Some(err.to_string());
                            }
                        }
                    }

                    if loop_branch == "exhausted" {
                        if let Some(diag) = last_attempt_metrics {
                            state.diagnostic_quality_metrics = Some(diag);
                        }
                        let msg = last_error_msg
                            .unwrap_or_else(|| format!("All {max_attempts} retry attempts exhausted"));
                        let _ = ltx.send(format!(
                            "[helm:retry] All {max_attempts} attempt(s) exhausted: {msg}"
                        ));
                        if let Some(ex_next) = next_node_id(&edges_by_src, nid, "exhausted") {
                            current_id = Some(ex_next);
                        } else {
                            return Ok(SubFlowStatus::Failed { message: msg });
                        }
                    } else {
                        if loop_branch == "skipped" {
                            if let Some(diag) = last_attempt_metrics {
                                state.diagnostic_quality_metrics = Some(diag);
                            }
                        }
                        current_id = next_node_id(&edges_by_src, nid, loop_branch);
                    }
                }
                "reset_working_file" => {
                    if state.in_place_mutation.is_some() {
                        return Err(anyhow!(
                            "Cannot reset working file after Direct In-Place MKVPropEdit already modified the source"
                        ));
                    }
                    let orig_size = state.st.original_size_bytes;
                    state.st = runtime_ctx.original_input(file, orig_size)?;
                    ff = FfmpegBuilderState::default();
                    state.flow_variables.remove("qualityMetrics");
                    let _ = ltx.send(format!(
                        "[helm:flow] {depth_prefix}  -> Reset working file back to original '{}'",
                        file.file_name
                    ));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "check_processing_state" => {
                    let (port, desc) =
                        eval_check_processing_state(state.st.is_modified, &state.flow_variables, file);
                    let _ = ltx.send(format!("[helm:flow] {depth_prefix}  -> {desc} (branch: {port})"));
                    current_id = next_node_id(&edges_by_src, nid, port);
                }
                "repeat_until_stable" => {
                    let target_id = cfg_str(node, "flowId", "").trim();
                    let max_cycles = cfg_f64(node, "maxCycles", 4.0).clamp(1.0, 10.0) as u32;
                    let stop_on_skip = cfg_bool(node, "stopOnSkip", true);
                    let stop_on_no_change = cfg_bool(node, "stopOnNoChange", true);
                    let stop_after_first = cfg_bool(node, "stopAfterFirstChange", false);
                    let propagate_commit = cfg_bool(node, "propagateCommit", false);

                    if depth >= MAX_SUBFLOW_DEPTH {
                        return Err(anyhow!(
                            "Sub-flow nesting depth exceeded max ({MAX_SUBFLOW_DEPTH}) calling '{target_id}'"
                        ));
                    }
                    if state.call_stack.iter().any(|s| s == target_id) {
                        return Err(anyhow!("Recursive cycle detected calling sub-flow '{target_id}'"));
                    }
                    let Some(sub_rec) = env.runtime_ctx.sub_flows.get(target_id) else {
                        let msg = format!("Referenced sub-flow '{target_id}' not found");
                        let _ = ltx.send(format!("[helm:flow] {msg}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(anyhow!(msg));
                    };

                    let mut loop_branch = "max_cycles";
                    let mut last_err_msg: Option<String> = None;
                    let mut total_changes: u32 = 0;

                    for cyc in 1..=max_cycles {
                        state
                            .flow_variables
                            .insert("cycle_index".into(), json!(cyc.to_string()));
                        state.flow_variables.insert(
                            "cycle_processed".into(),
                            json!(if total_changes > 0 { "true" } else { "false" }),
                        );
                        state
                            .flow_variables
                            .insert("total_changes".into(), json!(total_changes.to_string()));

                        let pre_path = state.st.path.clone();
                        let pre_modified = state.st.is_modified;
                        let pre_size = state.st.size_bytes;

                        let _ = ltx.send(format!(
                            "[helm:cycle] Starting cycle {cyc}/{max_cycles} of '{}'",
                            sub_rec.name
                        ));
                        state.call_stack.push(target_id.to_string());
                        let res = execute_graph_inner(
                            &sub_rec.graph,
                            env,
                            state,
                            None,
                            quality_adj,
                            depth + 1,
                        )
                        .await;
                        state.call_stack.pop();

                        match res {
                            Ok(SubFlowStatus::Skipped { reason }) => {
                                let _ = ltx.send(format!(
                                    "[helm:cycle] Cycle {cyc}/{max_cycles} skipped ({reason})"
                                ));
                                if stop_on_skip {
                                    loop_branch = "converged";
                                    break;
                                }
                            }
                            Ok(SubFlowStatus::Completed { pending_commit: sub_commit }) => {
                                if propagate_commit && sub_commit.is_some() {
                                    pending_commit = sub_commit;
                                }
                                let changed = state.st.path != pre_path
                                    || (state.st.is_modified && !pre_modified)
                                    || state.st.size_bytes != pre_size;
                                if changed {
                                    total_changes += 1;
                                    state
                                        .flow_variables
                                        .insert("cycle_processed".into(), json!("true"));
                                    state.flow_variables.insert(
                                        "total_changes".into(),
                                        json!(total_changes.to_string()),
                                    );
                                    let _ = ltx.send(format!(
                                        "[helm:cycle] Cycle {cyc}/{max_cycles} modified working file (changes={total_changes})"
                                    ));
                                    if stop_after_first {
                                        loop_branch = "converged";
                                        break;
                                    }
                                } else {
                                    let _ = ltx.send(format!(
                                        "[helm:cycle] Cycle {cyc}/{max_cycles} made no change"
                                    ));
                                    if stop_on_no_change {
                                        loop_branch = "converged";
                                        break;
                                    }
                                }
                            }
                            Ok(SubFlowStatus::Failed { message }) => {
                                last_err_msg = Some(message);
                                loop_branch = "error";
                                break;
                            }
                            Ok(SubFlowStatus::Handoff { .. }) => {
                                return Err(anyhow!(
                                    "Sub-flow '{}' attempted node handoff inside repeat_until_stable",
                                    sub_rec.name
                                ));
                            }
                            Err(err) => {
                                if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                    return Err(err);
                                }
                                last_err_msg = Some(err.to_string());
                                loop_branch = "error";
                                break;
                            }
                        }
                    }

                    if loop_branch == "error" {
                        let msg = last_err_msg.unwrap_or_else(|| "Compliance cycle failed".into());
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                        } else {
                            return Ok(SubFlowStatus::Failed { message: msg });
                        }
                    } else {
                        current_id = next_node_id(&edges_by_src, nid, loop_branch);
                    }
                }
                "check_media_property" => {
                    if state.st.latest_probe.is_none() && state.st.current_probe_json.is_none() {
                        if let Ok(live_probe) = probe_file(&state.st.path).await {
                            state.st.current_probe_json = Some(live_probe.raw_json.clone());
                            state.st.hdr_format = live_probe.hdr_format.clone();
                            state.st.latest_probe = Some(live_probe);
                        }
                    }
                    let raw_json = state
                        .st
                        .latest_probe
                        .as_ref()
                        .map(|p| &p.raw_json)
                        .or(state.st.current_probe_json.as_ref());
                    let expected = render(cfg_str(node, "value", ""), state);
                    let (port, desc) = eval_check_media_property(node, raw_json, &expected)?;
                    let _ = ltx.send(format!("[helm:flow] {depth_prefix}  -> {desc} (branch: {port})"));
                    current_id = next_node_id(&edges_by_src, nid, port);
                }
                "check_video_codec"
                | "check_resolution"
                | "check_hdr"
                | "check_video_properties"
                | "check_container"
                | "check_audio_codec"
                | "check_audio_tracks"
                | "check_subtitle_codec"
                | "check_streams_count"
                | "check_file_age"
                | "check_media_type"
                | "check_file_changed"
                | "check_medium"
                | "check_file_size"
                | "check_bitrate"
                | "check_path_regex"
                | "compare_output_duration"
                | "compare_output_size"
                | "check_quality_metric" => {
                    let needs_probe_refresh = if state.st.latest_probe.is_none() {
                        if matches!(
                            node.block_type.as_str(),
                            "check_audio_tracks"
                                | "check_audio_codec"
                                | "check_subtitle_codec"
                                | "check_hdr"
                                | "check_video_properties"
                                | "check_video_codec"
                                | "check_streams_count"
                                | "check_media_type"
                        ) && state.st.current_probe_json.is_none()
                        {
                            true
                        } else if node.block_type == "check_video_properties"
                            && cfg_str(node, "mode", "") == "has_chapters"
                            && !state.st.video_metadata().chapters_inspected
                        {
                            true
                        } else if node.block_type == "check_hdr"
                            && matches!(
                                cfg_str(node, "mode", ""),
                                "hdr10_plus" | "dv_or_hdr10_plus" | "any_hdr"
                            )
                            && !state.st.video_metadata().frame_side_data_inspected
                            && (state.st.video_bit_depth.unwrap_or(8) >= 10
                                || state.st.video_metadata().is_any_hdr())
                        {
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if needs_probe_refresh {
                        if let Ok(live_probe) = probe_file(&state.st.path).await {
                            state.st.current_probe_json = Some(live_probe.raw_json.clone());
                            state.st.hdr_format = live_probe.hdr_format.clone();
                            state.st.latest_probe = Some(live_probe);
                        }
                    }
                    let (port, desc) = evaluate_condition(node, file, &state.st)?;
                    let _ = ltx.send(format!("[helm:flow] {depth_prefix}  -> {desc} (branch: {port})"));
                    current_id = next_node_id(&edges_by_src, nid, port);
                }
                "check_hw_encoder" => {
                    let (port, desc) = evaluate_hw_encoder(node, caps);
                    let _ = ltx.send(format!("[helm:flow] {depth_prefix}  -> {desc} (branch: {port})"));
                    current_id = next_node_id(&edges_by_src, nid, port);
                }
                "ffmpeg_begin" => {
                    ff = FfmpegBuilderState {
                        builder_active: true,
                        container: cfg_str(node, "container", "mkv").to_lowercase(),
                        force_conform: cfg_bool(node, "forceConform", false),
                        preserve_data_streams: cfg_bool(node, "preserveDataStreams", false),
                        hw_accel: parse_hw_pref(cfg_str(node, "hwAccel", "auto")),
                        ..Default::default()
                    };
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_video" => {
                    ff.builder_active = true;
                    ff.codec = cfg_str(node, "codec", "hevc").to_string();
                    let base_q = cfg_f64(node, "quality", 24.0).clamp(0.0, 51.0) as u8;
                    if !ff.codec.eq_ignore_ascii_case("copy") {
                        ff.quality = quality_adj.map(|a| a.apply(base_q)).unwrap_or(base_q);
                        ff.quality_adjusted_by_retry = quality_adj.is_some();
                    } else {
                        ff.quality = base_q;
                        ff.quality_adjusted_by_retry = false;
                    }
                    if ff.quality != base_q {
                        let _ = ltx.send(format!(
                            "[helm:flow] {depth_prefix}  -> Retry quality adjustment applied: Q={base_q} -> Q={}",
                            ff.quality
                        ));
                    }
                    ff.preset = cfg_str(node, "preset", "medium").to_string();
                    ff.max_height = cfg_f64(node, "maxHeight", 0.0) as i64;
                    ff.video_extras = parse_video_extras(node);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_audio" => {
                    ff.builder_active = true;
                    ff.audio_mode = cfg_str(node, "audioMode", "copy").to_string();
                    ff.audio_extras = parse_audio_extras(node);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_ensure_audio" => {
                    ff.builder_active = true;
                    let lang = render(cfg_str(node, "language", ""), state);
                    ff.ensure_audio_rules.push(parse_ensure_audio_node(node, &lang));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_subtitles" => {
                    ff.builder_active = true;
                    ff.strip_subtitles = cfg_bool(node, "stripSubtitles", false);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_audio_tracks" => {
                    ff.builder_active = true;
                    let mut acfg = parse_audio_track_filter_node(node)?;
                    let rendered_langs = render(cfg_str(node, "keepLanguages", "eng, und"), state);
                    acfg.keep_languages = parse_language_list(&rendered_langs);
                    ff.audio_track_extras = parse_audio_track_extras(node);
                    ff.track_plan.audio = Some(acfg);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_subtitle_tracks" => {
                    ff.builder_active = true;
                    let mut scfg = parse_subtitle_track_filter_node(node)?;
                    let rendered_langs = render(cfg_str(node, "keepLanguages", "eng, und"), state);
                    scfg.keep_languages = parse_language_list(&rendered_langs);
                    ff.subtitle_track_extras = parse_subtitle_track_extras(node);
                    ff.track_plan.subtitles = Some(scfg);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_remove_streams" => {
                    ff.builder_active = true;
                    let val = render(cfg_str(node, "value", ""), state);
                    ff.remove_rules.push(parse_stream_remove_node(node, &val));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_reorder_streams" => {
                    ff.builder_active = true;
                    ff.reorder = Some(parse_stream_reorder_node(node));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_metadata" => {
                    ff.builder_active = true;
                    ff.track_plan.metadata = Some(parse_metadata_cleanup_node(node));
                    ff.metadata_extras = parse_metadata_extras(node);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_hdr_options" => {
                    ff.builder_active = true;
                    ff.hdr_options = Some(parse_ffmpeg_hdr_options_node(node));
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_loudnorm" => {
                    ff.builder_active = true;
                    if state.st.audio_codecs.is_empty() && state.st.latest_probe.is_none() {
                        if let Ok(live_probe) = probe_file(&state.st.path).await {
                            state.st.audio_codecs = live_probe.audio_codecs.clone();
                            state.st.current_probe_json = Some(live_probe.raw_json.clone());
                            state.st.latest_probe = Some(live_probe);
                        }
                    }
                    let lcfg =
                        parse_ffmpeg_loudnorm_node(node, !state.st.audio_codecs.is_empty());
                    if !lcfg.has_audio {
                        let _ = ltx.send(
                            "[helm:loudnorm] Working file has no audio streams; skipping loudnorm"
                                .to_string(),
                        );
                    }
                    ff.loudnorm = Some(lcfg);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_auto_crop" => {
                    ff.builder_active = true;
                    if (state.st.video_width.is_none() || state.st.video_height.is_none())
                        && state.st.latest_probe.is_none()
                    {
                        if let Ok(live_probe) = probe_file(&state.st.path).await {
                            state.st.video_width = live_probe.video_width;
                            state.st.video_height = live_probe.video_height;
                            state.st.duration_secs = live_probe.duration_secs;
                            state.st.current_probe_json = Some(live_probe.raw_json.clone());
                            state.st.latest_probe = Some(live_probe);
                        }
                    }
                    let mut acfg = parse_ffmpeg_auto_crop_node(node);
                    match detect_black_bars_crop(
                        &state.st.path,
                        state.st.duration_secs,
                        state.st.video_width.and_then(|v| u32::try_from(v).ok()),
                        state.st.video_height.and_then(|v| u32::try_from(v).ok()),
                        acfg.limit,
                        acfg.min_crop_px,
                        acfg.sample_count,
                        &ltx,
                        cancel_rx.clone(),
                    )
                    .await
                    {
                        Ok(rect) => {
                            acfg.resolved_crop = rect;
                        }
                        Err(err) => {
                            if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                return Err(err);
                            }
                            let _ = ltx.send(format!(
                                "[helm:crop] Black-bar detection failed ({err}); proceeding without crop"
                            ));
                        }
                    }
                    ff.auto_crop = Some(acfg);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_live_size_guard" => {
                    ff.builder_active = true;
                    let gcfg = parse_ffmpeg_live_size_guard_node(node);
                    let _ = ltx.send(format!(
                        "[helm:guard] Armed live output-size guard: max {:.1}% of source (projection >= {:.0}% progress)",
                        gcfg.max_ratio_pct, gcfg.min_progress_pct
                    ));
                    ff.live_size_guard = Some(gcfg);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_custom_args" => {
                    ff.builder_active = true;
                    let in_tokens = render_custom_ffmpeg_args(cfg_str(node, "inputArgs", ""), |tok| {
                        render(tok, state)
                    })?;
                    let out_tokens =
                        render_custom_ffmpeg_args(cfg_str(node, "args", ""), |tok| render(tok, state))?;
                    ff.input_args.extend(in_tokens);
                    ff.extra_args.extend(out_tokens);
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "ffmpeg_execute" => {
                    ff.builder_active = false;
                    if state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot run FFmpeg Execute after a Direct In-Place MKVPropEdit already modified the source file; switch editMode to 'Working Copy in Cache'"
                        );
                        let _ = ltx.send(format!("[helm:flow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let tol = cfg_f64(node, "durationTolerancePct", 5.0);
                    let mut exec_ff = ff.clone();
                    if !exec_ff.quality_adjusted_by_retry && !exec_ff.codec.eq_ignore_ascii_case("copy") {
                        if let Some(adj) = quality_adj {
                            let base_q = exec_ff.quality;
                            exec_ff.quality = adj.apply(base_q);
                            if exec_ff.quality != base_q {
                                let _ = ltx.send(format!(
                                    "[helm:flow] {depth_prefix}  -> Retry quality adjustment applied: Q={base_q} -> Q={}",
                                    exec_ff.quality
                                ));
                            }
                        }
                    }
                    let input_probe = state.st.live_probe().await?.clone();
                    let src_meta = state.st.video_metadata();

                    if exec_ff.uses_extended_planner() {
                        let ext = resolve_target_container(&exec_ff.container, &state.st.extension);
                        let out_path = cache_dir.join(format!(
                            "helm-{job_id}-s{steps}-{}.{ext}",
                            Uuid::new_v4().simple()
                        ));
                        state.created_cache_files.push(out_path.clone());

                        // Pre-plan once to get exact output audio stream specs for pass-1 loudnorm
                        let hdr_tuple = exec_ff.hdr_options.as_ref().map(|h| {
                            (
                                h.hdr_mode.as_str(),
                                h.tonemap_algo.as_str(),
                                h.deinterlace.as_str(),
                                h.ten_bit_policy.as_str(),
                                h.tune.as_str(),
                            )
                        });
                        if let Some(ref mut ln) = exec_ff.loudnorm {
                            if ln.has_audio && (ln.params.dual_pass || ln.extras.max_gain_db > 0.0) {
                                let probe_plan = plan_and_build_flow_ffmpeg(&FlowFfmpegBuildInput {
                                    input_path: &state.st.path,
                                    output_path: &out_path,
                                    source_ext: &state.st.extension,
                                    input_probe: &input_probe,
                                    source_meta: &src_meta,
                                    caps,
                                    strip_attachments: lib.transcode_profile.strip_attachments,
                                    duration_tolerance_pct: tol,
                                    duration_tolerance_secs: lib.transcode_profile.duration_tolerance_secs,
                                    container: &exec_ff.container,
                                    force_conform: exec_ff.force_conform,
                                    preserve_data_streams: exec_ff.preserve_data_streams,
                                    hw_accel: exec_ff.hw_accel,
                                    codec: &exec_ff.codec,
                                    quality: exec_ff.quality,
                                    preset: &exec_ff.preset,
                                    max_height: exec_ff.max_height,
                                    video_extras: &exec_ff.video_extras,
                                    audio_mode: &exec_ff.audio_mode,
                                    audio_extras: &exec_ff.audio_extras,
                                    ensure_audio_rules: &exec_ff.ensure_audio_rules,
                                    strip_subtitles: exec_ff.strip_subtitles,
                                    audio_filter: exec_ff.track_plan.audio.as_ref(),
                                    audio_track_extras: &exec_ff.audio_track_extras,
                                    subtitle_filter: exec_ff.track_plan.subtitles.as_ref(),
                                    subtitle_track_extras: &exec_ff.subtitle_track_extras,
                                    metadata_cleanup: exec_ff.track_plan.metadata.as_ref(),
                                    metadata_extras: &exec_ff.metadata_extras,
                                    remove_rules: &exec_ff.remove_rules,
                                    reorder: exec_ff.reorder.as_ref(),
                                    hdr_mode: hdr_tuple,
                                    auto_crop: exec_ff.auto_crop.as_ref().and_then(|c| c.resolved_crop.as_ref()),
                                    loudnorm: None,
                                    input_args: &exec_ff.input_args,
                                    extra_args: &exec_ff.extra_args,
                                });
                                if let Ok(pp) = probe_plan {
                                    let first_only = ln.extras.stream_scope == "first_only";
                                    let mut meas = Vec::with_capacity(pp.audio_output_source_specs.len());
                                    for (idx, (spec, already_tagged)) in pp.audio_output_source_specs.iter().enumerate() {
                                        if idx >= 16 || (first_only && idx > 0) || (ln.extras.tag_normalized && *already_tagged) {
                                            meas.push(None);
                                            continue;
                                        }
                                        match measure_loudnorm_pass1_stream(
                                            &state.st.path,
                                            spec,
                                            &ln.params,
                                            &ltx,
                                            cancel_rx.clone(),
                                        )
                                        .await
                                        {
                                            Ok(m) => meas.push(m),
                                            Err(err) => {
                                                if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                                    return Err(err);
                                                }
                                                meas.push(None);
                                            }
                                        }
                                    }
                                    ln.per_stream_measured = meas;
                                }
                            }
                        }

                        let ln_tuple = exec_ff.loudnorm.as_ref().filter(|l| l.has_audio).map(|l| {
                            (
                                &l.params,
                                l.fallback_audio_mode.as_str(),
                                l.per_stream_measured.as_slice(),
                                &l.extras,
                            )
                        });
                        let planned = match plan_and_build_flow_ffmpeg(&FlowFfmpegBuildInput {
                            input_path: &state.st.path,
                            output_path: &out_path,
                            source_ext: &state.st.extension,
                            input_probe: &input_probe,
                            source_meta: &src_meta,
                            caps,
                            strip_attachments: lib.transcode_profile.strip_attachments,
                            duration_tolerance_pct: tol,
                            duration_tolerance_secs: lib.transcode_profile.duration_tolerance_secs,
                            container: &exec_ff.container,
                            force_conform: exec_ff.force_conform,
                            preserve_data_streams: exec_ff.preserve_data_streams,
                            hw_accel: exec_ff.hw_accel,
                            codec: &exec_ff.codec,
                            quality: exec_ff.quality,
                            preset: &exec_ff.preset,
                            max_height: exec_ff.max_height,
                            video_extras: &exec_ff.video_extras,
                            audio_mode: &exec_ff.audio_mode,
                            audio_extras: &exec_ff.audio_extras,
                            ensure_audio_rules: &exec_ff.ensure_audio_rules,
                            strip_subtitles: exec_ff.strip_subtitles,
                            audio_filter: exec_ff.track_plan.audio.as_ref(),
                            audio_track_extras: &exec_ff.audio_track_extras,
                            subtitle_filter: exec_ff.track_plan.subtitles.as_ref(),
                            subtitle_track_extras: &exec_ff.subtitle_track_extras,
                            metadata_cleanup: exec_ff.track_plan.metadata.as_ref(),
                            metadata_extras: &exec_ff.metadata_extras,
                            remove_rules: &exec_ff.remove_rules,
                            reorder: exec_ff.reorder.as_ref(),
                            hdr_mode: hdr_tuple,
                            auto_crop: exec_ff.auto_crop.as_ref().and_then(|c| c.resolved_crop.as_ref()),
                            loudnorm: ln_tuple,
                            input_args: &exec_ff.input_args,
                            extra_args: &exec_ff.extra_args,
                        }) {
                            Ok(p) => p,
                            Err(err) => {
                                let _ = ltx.send(format!("[helm:flow] Output preflight failed: {err}"));
                                if let Some(next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(next);
                                    continue;
                                }
                                return Err(err);
                            }
                        };
                        for note in &planned.notes {
                            let _ = ltx.send(format!("[helm:tracks] {note}"));
                        }
                        state.st.last_command = Some(planned.command.preview.clone());
                        let band_guard = exec_ff.live_size_guard.map(|g| LiveSizeBandGuard {
                            output_path: out_path.clone(),
                            source_size_bytes: state.st.original_size_bytes,
                            max_ratio_pct: g.max_ratio_pct,
                            min_ratio_pct: g.min_ratio_pct,
                            min_progress_pct: g.min_progress_pct,
                        });
                        let run_res = run_transcode_with_size_band(
                            &planned.command,
                            MediaEngine::Ffmpeg,
                            state.st.duration_secs,
                            band_guard,
                            ptx.clone(),
                            ltx.clone(),
                            cancel_rx.clone(),
                        )
                        .await;
                        match run_res {
                            Ok(_) => match verify_flow_ffmpeg_output(
                                &planned,
                                &input_probe,
                                &out_path,
                                state.st.size_bytes,
                                tol,
                                lib.transcode_profile.duration_tolerance_secs,
                            )
                            .await
                            {
                                Ok(v) => {
                                    state.st.apply_verified(
                                        out_path,
                                        &planned.target_container,
                                        v.size_bytes,
                                        v.probe,
                                    );
                                    state.flow_variables.remove("qualityMetrics");
                                    current_id = next_node_id(&edges_by_src, nid, "success");
                                }
                                Err(err) => {
                                    let _ = fs::remove_file(&out_path).await;
                                    let _ = ltx.send(format!("[helm:flow] Verification failed: {err}"));
                                    if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                        current_id = Some(err_next);
                                    } else {
                                        return Err(err);
                                    }
                                }
                            },
                            Err(err) => {
                                let _ = fs::remove_file(&out_path).await;
                                if !is_live_size_band_exceeded(&err)
                                    && !is_live_size_limit_exceeded(&err)
                                    && err.to_string().contains("cancelled")
                                {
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
                        continue;
                    }

                    let track_inv_for_exec = parse_track_inventory(&input_probe.raw_json);
                    let actual_audio_stream_count = track_inv_for_exec.audio.len();
                    populate_loudnorm_measurements(
                        &mut exec_ff,
                        &state.st.path,
                        actual_audio_stream_count,
                        Some(&track_inv_for_exec),
                        &ltx,
                        cancel_rx.clone(),
                    )
                    .await?;
                    let mut prof = match exec_ff.to_profile_with_context(
                        state.st.video_height,
                        state.st.video_codec.as_deref(),
                        state.st.video_bit_depth,
                        &src_meta,
                        caps,
                        tol,
                    ) {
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
                    let out_path = cache_dir.join(format!(
                        "helm-{job_id}-s{steps}-{}.{ext}",
                        Uuid::new_v4().simple()
                    ));
                    state.created_cache_files.push(out_path.clone());

                    prof.strip_attachments = lib.transcode_profile.strip_attachments;
                    prof.duration_tolerance_secs = lib.transcode_profile.duration_tolerance_secs;
                    let plan = match OutputPlan::new(&input_probe, &prof, &exec_ff.track_plan) {
                        Ok(plan) => plan,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] Output preflight failed: {err}"));
                            if let Some(next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(next);
                                continue;
                            }
                            return Err(err);
                        }
                    };
                    let (built, notes) = plan.command(&state.st.path, &out_path, caps)?;
                    for note in notes {
                        let _ = ltx.send(format!("[helm:tracks] {note}"));
                    }
                    state.st.last_command = Some(built.preview.clone());
                    let run_res = if exec_ff
                        .live_size_guard
                        .is_some_and(|g| g.min_ratio_pct > 0.0)
                    {
                        let g = exec_ff.live_size_guard.unwrap();
                        run_transcode_with_size_band(
                            &built,
                            MediaEngine::Ffmpeg,
                            state.st.duration_secs,
                            Some(LiveSizeBandGuard {
                                output_path: out_path.clone(),
                                source_size_bytes: state.st.original_size_bytes,
                                max_ratio_pct: g.max_ratio_pct,
                                min_ratio_pct: g.min_ratio_pct,
                                min_progress_pct: g.min_progress_pct,
                            }),
                            ptx.clone(),
                            ltx.clone(),
                            cancel_rx.clone(),
                        )
                        .await
                    } else {
                        let size_guard = exec_ff.live_size_guard.map(|g| LiveSizeGuard {
                            output_path: out_path.clone(),
                            source_size_bytes: state.st.original_size_bytes,
                            max_ratio_pct: g.max_ratio_pct,
                            min_progress_pct: g.min_progress_pct,
                        });
                        run_transcode_with_guard(
                            &built,
                            MediaEngine::Ffmpeg,
                            state.st.duration_secs,
                            size_guard,
                            ptx.clone(),
                            ltx.clone(),
                            cancel_rx.clone(),
                        )
                        .await
                    };

                    match run_res {
                        Ok(_) => match plan.verify(&out_path, state.st.size_bytes).await {
                            Ok(v) => {
                                state.st.apply_verified(out_path, ext, v.size_bytes, v.probe);
                                state.flow_variables.remove("qualityMetrics");
                                current_id = next_node_id(&edges_by_src, nid, "success");
                            }
                            Err(err) => {
                                let _ = fs::remove_file(&out_path).await;
                                let _ = ltx.send(format!("[helm:flow] Verification failed: {err}"));
                                if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(err_next);
                                } else {
                                    return Err(err);
                                }
                            }
                        },
                        Err(err) => {
                            let _ = fs::remove_file(&out_path).await;
                            if !is_live_size_limit_exceeded(&err)
                                && !is_live_size_band_exceeded(&err)
                                && err.to_string().contains("cancelled")
                            {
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
                "ffmpeg_quality_stepdown" => {
                    ff.builder_active = false;
                    if state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot run FFmpeg Adaptive Quality Step-Down after a Direct In-Place MKVPropEdit already modified the source file; switch editMode to 'Working Copy in Cache'"
                        );
                        let _ = ltx.send(format!("[helm:stepdown] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    if ff.codec.eq_ignore_ascii_case("copy") {
                        let err = anyhow!(
                            "FFmpeg Adaptive Quality Step-Down requires a video encoder (codec cannot be 'copy')"
                        );
                        let _ = ltx.send(format!("[helm:stepdown] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }

                    let start_cfg = cfg_f64(node, "startQuality", 0.0).clamp(0.0, 51.0) as u8;
                    let step = cfg_f64(node, "qualityStep", -2.0).clamp(-20.0, 20.0) as i32;
                    let min_q = cfg_f64(node, "minQuality", 16.0).clamp(0.0, 51.0) as u8;
                    let max_q = cfg_f64(node, "maxQuality", 34.0).clamp(0.0, 51.0) as u8;
                    let max_attempts = cfg_f64(node, "maxAttempts", 4.0).clamp(1.0, 10.0) as usize;
                    let metric = cfg_str(node, "metric", "vmaf_neg");
                    let stat = cfg_str(node, "stat", "mean");
                    let op = cfg_str(node, "operator", "gte");
                    let threshold = cfg_f64(node, "threshold", 93.0);
                    let max_size_pct = cfg_f64(node, "maxSizePct", 99.0);
                    let tol = cfg_f64(node, "durationTolerancePct", 5.0);
                    let keep_best = cfg_bool(node, "keepBestOnExhaust", false);

                    let opts = match stepdown_measure_options(node, metric, cache_dir) {
                        Ok(o) => o,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:stepdown] Invalid metric options: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            }
                            return Err(err);
                        }
                    };

                    // Apply retry quality_adj at most once: either to explicit startQuality, or to
                    // inherited ff.quality only if ffmpeg_video did not already apply it.
                    let effective_start = if start_cfg > 0 {
                        quality_adj.map(|a| a.apply(start_cfg)).unwrap_or(start_cfg)
                    } else if ff.quality_adjusted_by_retry {
                        ff.quality
                    } else {
                        quality_adj.map(|a| a.apply(ff.quality)).unwrap_or(ff.quality)
                    };
                    let ladder = compute_stepdown_ladder(
                        effective_start,
                        if step == 0 { -2 } else { step },
                        min_q.min(max_q),
                        max_q.max(min_q),
                        max_attempts,
                    );

                    // Probe the reference source ONCE and (if track_plan active) the pre-loop input ONCE.
                    let ref_path = Path::new(&file.abs_path);
                    let ref_probe = match probe_file(ref_path).await {
                        Ok(p) => p,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:stepdown] Failed to probe reference file: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            }
                            return Err(err);
                        }
                    };
                    let input_probe = if state.st.path == ref_path {
                        &ref_probe
                    } else {
                        state.st.live_probe().await?
                    }.clone();
                    let track_inv = parse_track_inventory(&input_probe.raw_json);
                    let actual_stepdown_audio_streams = track_inv.audio.len();
                    populate_loudnorm_measurements(
                        &mut ff,
                        &state.st.path,
                        actual_stepdown_audio_streams,
                        Some(&track_inv),
                        &ltx,
                        cancel_rx.clone(),
                    )
                    .await?;

                    struct StepdownCandidate {
                        path: PathBuf,
                        ext: String,
                        size_bytes: i64,
                        probe: MediaProbeSummary,
                        last_command: String,
                        quality_metrics: QualityMetricsSummary,
                        metric_value: f64,
                        size_ok: bool,
                        quality: u8,
                        attempt: usize,
                    }

                    let base_input_path = state.st.path.clone();
                    let base_input_size = state.st.size_bytes;
                    let base_input_duration = state.st.duration_secs;
                    let base_input_height = state.st.video_height;
                    let orig_size = state.st.original_size_bytes;

                    let base_input_video_codec = state.st.video_codec.clone();
                    let base_input_bit_depth = state.st.video_bit_depth;
                    let base_input_meta = state.st.video_metadata();

                    let mut best: Option<StepdownCandidate> = None;
                    let mut last_metrics: Option<QualityMetricsSummary> = None;
                    let mut attempt_history: Vec<serde_json::Value> = Vec::new();
                    let mut passed_candidate: Option<StepdownCandidate> = None;
                    let mut fatal_error: Option<anyhow::Error> = None;

                    let total_planned = ladder.len();
                    for (idx, &q) in ladder.iter().enumerate() {
                        if *cancel_rx.borrow() {
                            if let Some(b) = best.take() {
                                let _ = fs::remove_file(&b.path).await;
                            }
                            return Err(anyhow!("Job cancelled by user"));
                        }
                        let attempt_num = idx + 1;
                        let _ = ltx.send(format!(
                            "[helm:stepdown] Attempt {attempt_num}/{total_planned}: encoding with Q={q} from {}",
                            base_input_path.display()
                        ));

                        let mut attempt_ff = ff.clone();
                        attempt_ff.quality = q;
                        let mut prof = match attempt_ff.to_profile_with_context(
                            base_input_height,
                            base_input_video_codec.as_deref(),
                            base_input_bit_depth,
                            &base_input_meta,
                            caps,
                            tol,
                        ) {
                            Ok(p) => p,
                            Err(err) => {
                                fatal_error = Some(err);
                                break;
                            }
                        };
                        let ext = prof.target_container.trim().trim_start_matches('.');
                        let ext = if ext.is_empty() { "mkv" } else { ext }.to_string();
                        let out_path = cache_dir.join(format!(
                            "helm-{job_id}-s{steps}-a{attempt_num}-{}.{ext}",
                            Uuid::new_v4().simple()
                        ));
                        state.created_cache_files.push(out_path.clone());

                        prof.strip_attachments = lib.transcode_profile.strip_attachments;
                        prof.duration_tolerance_secs = lib.transcode_profile.duration_tolerance_secs;
                        let plan = match OutputPlan::new(&input_probe, &prof, &attempt_ff.track_plan) {
                            Ok(plan) => plan,
                            Err(err) => {
                                fatal_error = Some(err);
                                break;
                            }
                        };
                        let (built, notes) = plan.command(&base_input_path, &out_path, caps)?;
                        for note in notes {
                            let _ = ltx.send(format!("[helm:tracks] {note}"));
                        }
                        let cmd_preview = built.preview.clone();
                        state.st.last_command = Some(cmd_preview.clone());

                        let size_guard = attempt_ff.live_size_guard.map(|g| LiveSizeGuard {
                            output_path: out_path.clone(),
                            source_size_bytes: orig_size,
                            max_ratio_pct: g.max_ratio_pct,
                            min_progress_pct: g.min_progress_pct,
                        });
                        let run_res = run_transcode_with_guard(
                            &built,
                            MediaEngine::Ffmpeg,
                            base_input_duration,
                            size_guard,
                            ptx.clone(),
                            ltx.clone(),
                            cancel_rx.clone(),
                        )
                        .await;

                        let verified = match run_res {
                            Ok(_) => match plan.verify(&out_path, base_input_size).await {
                                Ok(v) => v,
                                Err(err) => {
                                    let _ = fs::remove_file(&out_path).await;
                                    fatal_error = Some(err);
                                    break;
                                }
                            },
                            Err(err) => {
                                let _ = fs::remove_file(&out_path).await;
                                if is_live_size_limit_exceeded(&err) {
                                    attempt_history.push(json!({
                                        "attempt": attempt_num,
                                        "quality": q,
                                        "liveSizeLimitExceeded": true,
                                        "reason": err.to_string(),
                                    }));
                                    if step > 0 {
                                        // Stepping toward higher QP (smaller output) — try next rung.
                                        continue;
                                    }
                                    fatal_error = Some(err);
                                    break;
                                }
                                if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                    if let Some(b) = best.take() {
                                        let _ = fs::remove_file(&b.path).await;
                                    }
                                    return Err(err);
                                }
                                fatal_error = Some(err);
                                break;
                            }
                        };

                        let summary = match measure_video_quality(
                            ref_path,
                            &out_path,
                            &ref_probe,
                            &opts,
                            ptx.clone(),
                            ltx.clone(),
                            cancel_rx.clone(),
                        )
                        .await
                        {
                            Ok(s) => s,
                            Err(err) => {
                                let _ = fs::remove_file(&out_path).await;
                                if err.to_string().contains("cancelled") || *cancel_rx.borrow() {
                                    if let Some(b) = best.take() {
                                        let _ = fs::remove_file(&b.path).await;
                                    }
                                    return Err(err);
                                }
                                fatal_error = Some(err);
                                break;
                            }
                        };

                        let (metric_ok, actual_opt, metric_desc) =
                            match evaluate_quality_threshold(&summary, metric, stat, op, threshold) {
                                Ok(res) => res,
                                Err(err) => {
                                    let _ = fs::remove_file(&out_path).await;
                                    fatal_error = Some(err);
                                    break;
                                }
                            };
                        let size_pct = if orig_size > 0 {
                            (verified.size_bytes as f64 / orig_size as f64) * 100.0
                        } else {
                            100.0
                        };
                        let size_ok = max_size_pct <= 0.0 || size_pct <= max_size_pct;
                        let passed = metric_ok && size_ok;

                        let _ = ltx.send(format!(
                            "[helm:stepdown] Attempt {attempt_num}/{total_planned} (Q={q}): {metric_desc} | size={size_pct:.1}%{} -> {}",
                            if max_size_pct > 0.0 {
                                format!(" (max {max_size_pct:.0}%)")
                            } else {
                                String::new()
                            },
                            if passed { "PASS" } else { "RETRY" }
                        ));

                        attempt_history.push(json!({
                            "attempt": attempt_num,
                            "quality": q,
                            "metric": metric,
                            "stat": stat,
                            "value": actual_opt,
                            "metricPassed": metric_ok,
                            "sizeBytes": verified.size_bytes,
                            "sizePct": (size_pct * 10.0).round() / 10.0,
                            "sizePassed": size_ok,
                            "passed": passed,
                        }));
                        last_metrics = Some(summary.clone());

                        let candidate = StepdownCandidate {
                            path: out_path,
                            ext,
                            size_bytes: verified.size_bytes,
                            probe: verified.probe,
                            last_command: cmd_preview,
                            quality_metrics: summary,
                            metric_value: actual_opt.unwrap_or(f64::NAN),
                            size_ok,
                            quality: q,
                            attempt: attempt_num,
                        };

                        if passed {
                            if let Some(old_best) = best.take() {
                                let _ = fs::remove_file(&old_best.path).await;
                            }
                            passed_candidate = Some(candidate);
                            break;
                        }

                        if keep_best && candidate.metric_value.is_finite() {
                            let replace_best = match &best {
                                None => true,
                                Some(b) => {
                                    if candidate.size_ok && !b.size_ok {
                                        true
                                    } else if !candidate.size_ok && b.size_ok {
                                        false
                                    } else {
                                        is_better_metric_score(
                                            candidate.metric_value,
                                            b.metric_value,
                                            op,
                                        )
                                    }
                                }
                            };
                            if replace_best {
                                if let Some(old_best) = best.replace(candidate) {
                                    let _ = fs::remove_file(&old_best.path).await;
                                }
                            } else {
                                let _ = fs::remove_file(&candidate.path).await;
                            }
                        } else {
                            let _ = fs::remove_file(&candidate.path).await;
                        }
                    }

                    state
                        .flow_variables
                        .insert("stepdownAttempts".into(), json!(attempt_history));

                    if let Some(err) = fatal_error {
                        if let Some(old_best) = best.take() {
                            let _ = fs::remove_file(&old_best.path).await;
                        }
                        if let Some(qm) = last_metrics {
                            state.diagnostic_quality_metrics = Some(qm);
                        }
                        let _ = ltx.send(format!("[helm:stepdown] Error: {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                        } else {
                            return Err(err);
                        }
                    } else if let Some(win) = passed_candidate {
                        state.st.apply_verified(
                            win.path,
                            &win.ext,
                            win.size_bytes,
                            win.probe,
                        );
                        state.st.last_command = Some(win.last_command);
                        state.diagnostic_quality_metrics = None;
                        if let Ok(val) = serde_json::to_value(&win.quality_metrics) {
                            state.flow_variables.insert("qualityMetrics".into(), val);
                        }
                        state.st.quality_metrics = Some(win.quality_metrics);
                        let _ = ltx.send(format!(
                            "[helm:stepdown] Succeeded on attempt {} (Q={}) -> branch 'pass'",
                            win.attempt, win.quality
                        ));
                        current_id = next_node_id(&edges_by_src, nid, "pass");
                    } else if keep_best {
                        if let Some(b) = best.take() {
                            state.st.apply_verified(
                                b.path,
                                &b.ext,
                                b.size_bytes,
                                b.probe,
                            );
                            state.st.last_command = Some(b.last_command);
                            state.diagnostic_quality_metrics = None;
                            if let Ok(val) = serde_json::to_value(&b.quality_metrics) {
                                state.flow_variables.insert("qualityMetrics".into(), val);
                            }
                            state.st.quality_metrics = Some(b.quality_metrics);
                            let _ = ltx.send(format!(
                                "[helm:stepdown] Exhausted {total_planned} attempt(s); keeping best encode from attempt {} (Q={}) -> branch 'exhausted'",
                                b.attempt, b.quality
                            ));
                        } else if let Some(qm) = last_metrics {
                            state.diagnostic_quality_metrics = Some(qm);
                        }
                        current_id = next_node_id(&edges_by_src, nid, "exhausted");
                    } else {
                        if let Some(qm) = last_metrics {
                            state.diagnostic_quality_metrics = Some(qm);
                        }
                        let _ = ltx.send(format!(
                            "[helm:stepdown] Exhausted {total_planned} attempt(s) without meeting target -> branch 'exhausted'"
                        ));
                        current_id = next_node_id(&edges_by_src, nid, "exhausted");
                    }
                }
                "handbrake_encode" => {
                    if state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot run HandBrakeCLI Encode after a Direct In-Place MKVPropEdit already modified the source file; switch editMode to 'Working Copy in Cache'"
                        );
                        let _ = ltx.send(format!("[helm:flow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let mut prof = build_handbrake_profile(node);
                    let custom_hb_raw = cfg_str(node, "customArgs", "");
                    if !custom_hb_raw.trim().is_empty() {
                        match validate_and_tokenize_handbrake_args(custom_hb_raw, |tok| render(tok, state)) {
                            Ok(toks) => prof.extra_args.extend(toks),
                            Err(err) => {
                                let _ = ltx.send(format!("[helm:flow] Invalid HandBrake custom args: {err}"));
                                if let Some(next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(next);
                                    continue;
                                }
                                return Err(err);
                            }
                        }
                    }
                    if let Some(adj) = quality_adj {
                        let base_q = prof.quality;
                        prof.quality = adj.apply(base_q);
                        if prof.quality != base_q {
                            let _ = ltx.send(format!(
                                "[helm:flow] {depth_prefix}  -> Retry quality adjustment applied to HandBrake: RF {base_q} -> RF {}",
                                prof.quality
                            ));
                        }
                    }
                    let ext = prof.target_container.trim().trim_start_matches('.');
                    let ext = if ext.is_empty() { "mkv" } else { ext };
                    let out_path = cache_dir.join(format!(
                        "helm-{job_id}-s{steps}-{}.{ext}",
                        Uuid::new_v4().simple()
                    ));
                    state.created_cache_files.push(out_path.clone());

                    prof.strip_attachments = lib.transcode_profile.strip_attachments;
                    prof.duration_tolerance_secs = lib.transcode_profile.duration_tolerance_secs;
                    let input_probe = state.st.live_probe().await?.clone();
                    let tracks = TrackProcessingPlan::default();
                    let plan = match OutputPlan::new(&input_probe, &prof, &tracks) {
                        Ok(plan) => plan,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] Output preflight failed: {err}"));
                            if let Some(next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(next);
                                continue;
                            }
                            return Err(err);
                        }
                    };
                    let preset_json = cfg_str(node, "presetJson", "");
                    let built = match build_handbrake_command_extended(
                        &state.st.path,
                        &out_path,
                        &prof,
                        caps,
                        if preset_json.trim().is_empty() { None } else { Some(preset_json) },
                        cache_dir,
                        &mut state.created_cache_files,
                    )
                    .await
                    {
                        Ok(b) => b,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] HandBrake command build failed: {err}"));
                            if let Some(next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(next);
                                continue;
                            }
                            return Err(err);
                        }
                    };
                    state.st.last_command = Some(built.preview.clone());
                    let hb_max = cfg_f64(node, "liveMaxRatioPct", 0.0).max(0.0);
                    let hb_min = cfg_f64(node, "liveMinRatioPct", 0.0).max(0.0);
                    let hb_prog = cfg_f64(node, "liveMinProgressPct", 25.0).clamp(5.0, 95.0);
                    let hb_guard = (hb_max > 0.0 || hb_min > 0.0).then(|| LiveSizeBandGuard {
                        output_path: out_path.clone(),
                        source_size_bytes: state.st.original_size_bytes,
                        max_ratio_pct: hb_max,
                        min_ratio_pct: hb_min,
                        min_progress_pct: hb_prog,
                    });
                    let run_res = run_transcode_with_size_band(
                        &built,
                        MediaEngine::Handbrake,
                        state.st.duration_secs,
                        hb_guard,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await;

                    match run_res {
                        Ok(_) => match plan.verify(&out_path, state.st.size_bytes).await {
                            Ok(v) => {
                                state.st.apply_verified(out_path, ext, v.size_bytes, v.probe);
                                state.flow_variables.remove("qualityMetrics");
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
                            if !is_live_size_band_exceeded(&err)
                                && err.to_string().contains("cancelled")
                            {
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
                    if state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot run MKVToolNix Remux after a Direct In-Place MKVPropEdit already modified the source file; switch editMode to 'Working Copy in Cache'"
                        );
                        let _ = ltx.send(format!("[helm:flow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let mut prof = build_mkv_profile(node);
                    let out_path = cache_dir.join(format!(
                        "helm-{job_id}-s{steps}-{}.mkv",
                        Uuid::new_v4().simple()
                    ));
                    state.created_cache_files.push(out_path.clone());

                    prof.strip_attachments = lib.transcode_profile.strip_attachments;
                    prof.duration_tolerance_secs = lib.transcode_profile.duration_tolerance_secs;
                    let input_probe = state.st.live_probe().await?.clone();
                    let tracks = TrackProcessingPlan::default();
                    let plan = match OutputPlan::new(&input_probe, &prof, &tracks) {
                        Ok(plan) => plan,
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] Output preflight failed: {err}"));
                            if let Some(next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(next);
                                continue;
                            }
                            return Err(err);
                        }
                    };
                    let (built, _) = plan.command(&state.st.path, &out_path, caps)?;
                    state.st.last_command = Some(built.preview.clone());
                    let run_res = run_transcode(
                        &built,
                        MediaEngine::Mkvtoolnix,
                        state.st.duration_secs,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await;

                    match run_res {
                        Ok(_) => match plan.verify(&out_path, state.st.size_bytes).await {
                            Ok(v) => {
                                state.st.apply_verified(out_path, "mkv", v.size_bytes, v.probe);
                                state.flow_variables.remove("qualityMetrics");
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
                "mkvpropedit_edit" => {
                    let (edit_mode, opts) = parse_mkvpropedit_node(node);
                    if !state.st.extension.eq_ignore_ascii_case("mkv") {
                        let _ = ltx.send(format!(
                            "[helm:flow] {depth_prefix}  -> Skipping MKVPropEdit on non-MKV '.{}'",
                            state.st.extension
                        ));
                        current_id = next_node_id(&edges_by_src, nid, "skipped");
                        continue;
                    }
                    let editing_source_in_place =
                        !state.st.is_modified && edit_mode == "in_place_source";
                    if !editing_source_in_place && state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot run Working Copy MKVPropEdit after a Direct In-Place edit already modified the source file; keep all MKVPropEdit blocks in Working Copy mode"
                        );
                        let _ = ltx.send(format!("[helm:flow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        } else {
                            return Err(err);
                        }
                    }
                    if editing_source_in_place && !env.runtime_ctx.allow_in_place_source_edits {
                        let err = anyhow!(
                            "Direct in-place MKVPropEdit requires embedded execution with Staging Mode disabled and no Output Directory configured; switch editMode to 'Working Copy in Cache'"
                        );
                        let _ = ltx.send(format!("[helm:flow] {err}"));
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        } else {
                            return Err(err);
                        }
                    }

                    // Verify the source before probing and again immediately before each
                    // write. A new hardlink does not change either size or modification time.
                    let expected_id = state
                        .in_place_mutation
                        .as_ref()
                        .map(|m| (m.size_bytes, m.mtime_ms))
                        .or(env.runtime_ctx.expected_source_identity);
                    if editing_source_in_place {
                        if let Err(err) = verify_in_place_source(
                            &state.st.path, expected_id, lib.skip_hardlinks,
                        ).await {
                            let _ = ltx.send(format!("[helm:flow] {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            }
                            return Err(err);
                        }
                    }

                    if state.st.latest_probe.is_none() && state.st.current_probe_json.is_none() {
                        if let Ok(live_probe) = probe_file(&state.st.path).await {
                            state.st.current_probe_json = Some(live_probe.raw_json.clone());
                            state.st.latest_probe = Some(live_probe);
                        }
                    }
                    let inv = state.st.track_inventory();

                    let chapters_xml_raw = cfg_str(node, "chaptersXml", "");
                    let delete_chapters = cfg_bool(node, "deleteChapters", false);
                    let has_chapter_op = delete_chapters || !chapters_xml_raw.trim().is_empty();

                    // Determine whether any edits are actually requested before copying large files
                    let check_cmd = build_mkvpropedit_command(
                        &state.st.path,
                        &file.file_name,
                        &opts,
                        inv.as_ref(),
                    );
                    match check_cmd {
                        Ok(None) if !has_chapter_op => {
                            let _ = ltx.send(format!(
                                "[helm:flow] {depth_prefix}  -> MKVPropEdit no-op (nothing to update)"
                            ));
                            current_id = next_node_id(&edges_by_src, nid, "skipped");
                            continue;
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] Invalid MKVPropEdit config: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            } else {
                                return Err(err);
                            }
                        }
                        Ok(_) => {}
                    }

                    // Always isolate working-copy edits into a fresh cache candidate (even when
                    // `state.st.is_modified` is already true!) so parent sub-flows and error
                    // branches can never observe a mutated or half-written shared cache file.
                    let (target_path, isolated_candidate) = if editing_source_in_place {
                        (state.st.path.clone(), false)
                    } else {
                        let copy_path = cache_dir.join(format!(
                            "helm-{job_id}-s{steps}-{}.mkv",
                            Uuid::new_v4().simple()
                        ));
                        // Register before copying so any partial file is always tracked for cleanup.
                        state.created_cache_files.push(copy_path.clone());
                        let _ = ltx.send(format!(
                            "[helm:flow] {depth_prefix}  -> Copying MKV into isolated cache candidate for safe MKVPropEdit"
                        ));
                        if let Err(err) = fs::copy(&state.st.path, &copy_path).await {
                            let _ = fs::remove_file(&copy_path).await;
                            let msg = anyhow!("Failed to copy MKV to cache for mkvpropedit: {err}");
                            let _ = ltx.send(format!("[helm:flow] {msg}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            } else {
                                return Err(msg);
                            }
                        }
                        (copy_path, true)
                    };

                    let built = match build_mkvpropedit_command_with_chapters(
                        &target_path,
                        &file.file_name,
                        &opts,
                        inv.as_ref(),
                        if chapters_xml_raw.trim().is_empty() {
                            None
                        } else {
                            Some(chapters_xml_raw)
                        },
                        delete_chapters,
                        cache_dir,
                        &mut state.created_cache_files,
                    )
                    .await
                    {
                        Ok(Some((b, notes))) => {
                            for note in notes {
                                let _ = ltx.send(format!("[helm:mkvpropedit] {note}"));
                            }
                            b
                        }
                        Ok(None) => {
                            if isolated_candidate {
                                let _ = fs::remove_file(&target_path).await;
                            }
                            current_id = next_node_id(&edges_by_src, nid, "skipped");
                            continue;
                        }
                        Err(err) => {
                            if isolated_candidate {
                                let _ = fs::remove_file(&target_path).await;
                            }
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                                continue;
                            } else {
                                return Err(err);
                            }
                        }
                    };

                    // Re-verify source identity immediately before invoking mkvpropedit on source.
                    let pre_edit_source_id = if editing_source_in_place {
                        match verify_in_place_source(&target_path, expected_id, lib.skip_hardlinks).await {
                            Ok(id) => Some(id),
                            Err(err) => {
                                let _ = ltx.send(format!("[helm:flow] {err}"));
                                if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                    current_id = Some(err_next);
                                    continue;
                                }
                                return Err(err);
                            }
                        }
                    } else {
                        None
                    };

                    state.st.last_command = Some(built.preview.clone());
                    let allow_cancel_kill = !editing_source_in_place;
                    match run_mkvpropedit(&built, allow_cancel_kill, ltx.clone(), cancel_rx.clone())
                        .await
                    {
                        Ok(_) => {
                            if editing_source_in_place {
                                // Associate post-edit probe with a single verified (size, mtime)
                                // identity; retry once if file stats shifted during probe.
                                let mut verified_pair: Option<(i64, i64, MediaProbeSummary)> = None;
                                let mut last_probe_err: Option<anyhow::Error> = None;
                                let mut fallback_id = snapshot_path_identity(&target_path)
                                    .await
                                    .unwrap_or((state.st.size_bytes, file.mtime_ms));

                                for _ in 0..2 {
                                    let pre_probe_id = match snapshot_path_identity(&target_path).await
                                    {
                                        Ok(id) => id,
                                        Err(e) => {
                                            last_probe_err = Some(e);
                                            break;
                                        }
                                    };
                                    fallback_id = pre_probe_id;
                                    match probe_file(&target_path).await {
                                        Ok(probe) => {
                                            let post_probe_id =
                                                match snapshot_path_identity(&target_path).await {
                                                    Ok(id) => id,
                                                    Err(e) => {
                                                        last_probe_err = Some(e);
                                                        break;
                                                    }
                                                };
                                            fallback_id = post_probe_id;
                                            if pre_probe_id == post_probe_id {
                                                verified_pair =
                                                    Some((post_probe_id.0, post_probe_id.1, probe));
                                                break;
                                            }
                                            last_probe_err = Some(anyhow!(
                                                "Source file changed while verifying post-edit metadata"
                                            ));
                                        }
                                        Err(e) => {
                                            last_probe_err = Some(e);
                                            break;
                                        }
                                    }
                                }

                                match verified_pair {
                                    Some((new_size, new_mtime, probe)) => {
                                        state.st.apply_in_place_probed(new_size, probe.clone());
                                        state.in_place_mutation = Some(InPlaceSourceMutation {
                                            size_bytes: new_size,
                                            mtime_ms: new_mtime,
                                            probe: Some(probe),
                                            last_command: state.st.last_command.clone(),
                                        });
                                        if *cancel_rx.borrow() {
                                            return Err(anyhow!(
                                                "Job cancelled after in-place mkvpropedit completed safely"
                                            ));
                                        }
                                        current_id = next_node_id(&edges_by_src, nid, "success");
                                    }
                                    None => {
                                        let err = last_probe_err.unwrap_or_else(|| {
                                            anyhow!("Post-mkvpropedit verification failed")
                                        });
                                        // Source was already modified on disk; preserve mutation record
                                        // so the worker reconciles its on-disk identity even on failure.
                                        state.in_place_mutation = Some(InPlaceSourceMutation {
                                            size_bytes: fallback_id.0,
                                            mtime_ms: fallback_id.1,
                                            probe: None,
                                            last_command: state.st.last_command.clone(),
                                        });
                                        let _ = ltx.send(format!(
                                            "[helm:flow] Post-mkvpropedit probe failed: {err}"
                                        ));
                                        if let Some(err_next) =
                                            next_node_id(&edges_by_src, nid, "error")
                                        {
                                            current_id = Some(err_next);
                                        } else {
                                            return Err(err);
                                        }
                                    }
                                }
                            } else {
                                match probe_file(&target_path).await {
                                    Ok(probe) => {
                                        let new_size = fs::metadata(&target_path)
                                            .await
                                            .map(|m| m.len() as i64)
                                            .unwrap_or(state.st.size_bytes);
                                        let saved_qm = state.st.quality_metrics.clone();
                                        state.st.apply_verified(
                                            target_path,
                                            "mkv",
                                            new_size,
                                            probe,
                                        );
                                        // MKVPropEdit never re-encodes video frames, so perceptual
                                        // quality metrics measured upstream remain valid.
                                        state.st.quality_metrics = saved_qm;
                                        current_id = next_node_id(&edges_by_src, nid, "success");
                                    }
                                    Err(err) => {
                                        if isolated_candidate {
                                            let _ = fs::remove_file(&target_path).await;
                                        }
                                        let _ = ltx.send(format!(
                                            "[helm:flow] Post-mkvpropedit probe failed: {err}"
                                        ));
                                        if let Some(err_next) =
                                            next_node_id(&edges_by_src, nid, "error")
                                        {
                                            current_id = Some(err_next);
                                        } else {
                                            return Err(err);
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            if isolated_candidate {
                                let _ = fs::remove_file(&target_path).await;
                            } else if editing_source_in_place {
                                // Even a failed mkvpropedit (e.g. ENOSPC mid-write) may have
                                // partially modified the source file on disk. Inspect its
                                // identity and record `in_place_mutation` if it changed so the
                                // worker reconciles stored size/mtime/probe metadata.
                                if let Ok(post_id) = snapshot_path_identity(&target_path).await {
                                    if pre_edit_source_id.is_none_or(|pre| pre != post_id) {
                                        let post_probe = probe_file(&target_path).await.ok();
                                        let verified_post = snapshot_path_identity(&target_path)
                                            .await
                                            .ok()
                                            .filter(|&id| id == post_id)
                                            .and(post_probe);
                                        if let Some(ref p) = verified_post {
                                            state.st.apply_in_place_probed(post_id.0, p.clone());
                                        }
                                        state.in_place_mutation = Some(InPlaceSourceMutation {
                                            size_bytes: post_id.0,
                                            mtime_ms: post_id.1,
                                            probe: verified_post,
                                            last_command: state.st.last_command.clone(),
                                        });
                                    }
                                }
                            }
                            if err.to_string().contains("cancelled") {
                                return Err(err);
                            }
                            let _ = ltx.send(format!("[helm:flow] MKVPropEdit failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "extract_subtitles" => {
                    if state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot extract/modify subtitles after a Direct In-Place MKVPropEdit"
                        );
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let input_probe = state.st.live_probe().await?.clone();
                    let langs = render(cfg_str(node, "languages", ""), state);
                    let remove_emb = cfg_bool(node, "removeEmbedded", false);
                    let overwrite = cfg_bool(node, "overwriteExisting", false);
                    let fail_bitmap = cfg_bool(node, "failOnBitmap", false);
                    match extract_subtitles_to_srt(
                        &state.st.path,
                        Path::new(&file.abs_path),
                        &input_probe,
                        &langs,
                        remove_emb,
                        overwrite,
                        fail_bitmap,
                        &state.st.pending_subtitles,
                        cache_dir,
                        &mut state.created_cache_files,
                        &ltx,
                    )
                    .await
                    {
                        Ok(res) => {
                            if res.extracted_count == 0 {
                                current_id = next_node_id(&edges_by_src, nid, "none");
                            } else {
                                state.st.pending_subtitles = res.subtitles;
                                if let Some((new_path, v)) = res.new_working_output {
                                    let ext = state.st.extension.clone();
                                    state.st.apply_verified(new_path, &ext, v.size_bytes, v.probe);
                                    state.flow_variables.remove("qualityMetrics");
                                }
                                current_id = next_node_id(&edges_by_src, nid, "extracted");
                            }
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:subs] Extract failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "import_subtitles" => {
                    if state.in_place_mutation.is_some() {
                        let err = anyhow!(
                            "Cannot import subtitles after a Direct In-Place MKVPropEdit"
                        );
                        if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                            current_id = Some(err_next);
                            continue;
                        }
                        return Err(err);
                    }
                    let input_probe = state.st.live_probe().await?.clone();
                    let langs = render(cfg_str(node, "languages", ""), state);
                    let skip_dup = cfg_bool(node, "skipDuplicateLanguage", true);
                    let container_cfg = cfg_str(node, "container", "keep");
                    match import_subtitle_sidecars(
                        &state.st.path,
                        Path::new(&file.abs_path),
                        &input_probe,
                        &langs,
                        skip_dup,
                        container_cfg,
                        &state.st.pending_subtitles,
                        cache_dir,
                        &mut state.created_cache_files,
                        &ltx,
                    )
                    .await
                    {
                        Ok(Some((new_path, out_ext, v, count))) => {
                            let _ = ltx.send(format!(
                                "[helm:subs] Imported {count} sidecar subtitle track(s)"
                            ));
                            state.st.apply_verified(new_path, &out_ext, v.size_bytes, v.probe);
                            state.flow_variables.remove("qualityMetrics");
                            current_id = next_node_id(&edges_by_src, nid, "imported");
                        }
                        Ok(None) => {
                            current_id = next_node_id(&edges_by_src, nid, "none");
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:subs] Import failed: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "lookup_original_language" => {
                    let url = render(cfg_str(node, "url", ""), state);
                    let hdr = cfg_str(node, "apiKeyHeader", "X-Api-Key");
                    let key = render(cfg_str(node, "apiKey", ""), state);
                    let jpath = cfg_str(node, "jsonPath", "");
                    let out_var = cfg_str(node, "outputVar", "original_language").trim();
                    let fb = cfg_str(node, "fallbackLanguage", "");
                    let timeout = cfg_f64(node, "timeoutSecs", 10.0).clamp(1.0, 60.0) as u64;
                    match lookup_original_language(&url, hdr, &key, jpath, fb, timeout).await {
                        Ok(lang) => {
                            if !out_var.is_empty() {
                                state.flow_variables.insert(out_var.to_string(), json!(lang));
                            }
                            let _ = ltx.send(format!(
                                "[helm:metadata] Resolved original language -> var.{out_var}='{lang}'"
                            ));
                            current_id = next_node_id(&edges_by_src, nid, "found");
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:metadata] Language lookup failed: {err}"));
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
                    let quick_engine =
                        QuickHealthEngine::from_str_lossy(cfg_str(node, "quickEngine", "ffprobe"));
                    let gpu_mode = cfg_str(node, "gpuMode", "off").trim().to_ascii_lowercase();
                    let use_gpu = mode.runs_thorough() && gpu_mode != "off" && !gpu_mode.is_empty();
                    let gpu_fallback_to_cpu = cfg_bool(node, "gpuFallbackToCpu", true);
                    let node_cfg = NodeHealthCheckConfig {
                        hwaccel_backend: if use_gpu {
                            HealthHwBackend::from_str_lossy(&gpu_mode)
                        } else {
                            HealthHwBackend::Auto
                        },
                        ..Default::default()
                    };
                    let hw_resolution = if use_gpu {
                        resolve_health_hw_decoder(caps, &node_cfg)
                    } else {
                        None
                    };
                    let mut policy = HealthCheckPolicy::from_legacy(mode, use_gpu);
                    policy.quick_engine = quick_engine;
                    policy.gpu_fallback_to_cpu = gpu_fallback_to_cpu;
                    let opts = HealthCheckRunOptions {
                        policy,
                        node_config: node_cfg,
                        use_gpu,
                        hw_resolution,
                        duration_secs: state.st.duration_secs,
                        ..Default::default()
                    };
                    match run_health_check_with_options(
                        &state.st.path,
                        opts,
                        ptx.clone(),
                        ltx.clone(),
                        cancel_rx.clone(),
                    )
                    .await
                    {
                        Ok(_) => {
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
                    state.st.quality_metrics = None;
                    state.flow_variables.remove("qualityMetrics");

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
                        scratch_dir: Some(cache_dir.to_path_buf()),
                        ..Default::default()
                    };
                    let ref_path = Path::new(&file.abs_path);
                    let ref_probe_res = probe_file(ref_path).await;
                    let measure_res = match ref_probe_res {
                        Ok(ref_probe) => {
                            measure_video_quality(
                                ref_path,
                                &state.st.path,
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
                                state.flow_variables.insert("qualityMetrics".to_string(), val);
                            }
                            state.st.quality_metrics = Some(summary);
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
                    if state.in_place_mutation.is_some() {
                        return Err(anyhow!(
                            "Direct in-place MKVPropEdit already modified the source file and cannot be held in Staging; switch editMode to 'Working Copy in Cache'"
                        ));
                    }
                    pending_commit = Some("stage");
                    current_id = next_node_id(&edges_by_src, nid, "done");
                }
                "http_webhook" => {
                    let url = render(cfg_str(node, "url", ""), state).trim().to_string();
                    let event_name =
                        render(cfg_str(node, "eventName", "helm.flow.completed"), state);
                    if !url.is_empty() {
                        if url.starts_with("http://") || url.starts_with("https://") {
                            state.post_webhooks.push(PendingWebhook { url, event_name });
                        } else {
                            let _ = ltx.send(format!(
                                "[helm:flow] Skipping webhook with invalid rendered URL '{url}'"
                            ));
                        }
                    }
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "notify_integration" => {
                    let target = render(cfg_str(node, "integrationName", ""), state)
                        .trim()
                        .to_string();
                    let event_name =
                        render(cfg_str(node, "eventName", "helm.flow.completed"), state);
                    if !target.is_empty() {
                        state
                            .post_integrations
                            .push(PendingIntegration { target, event_name });
                    }
                    current_id = next_node_id(&edges_by_src, nid, "out");
                }
                "web_request" | "webRequest" => {
                    let method = render(cfg_str(node, "method", "GET"), state)
                        .trim()
                        .to_ascii_uppercase();
                    let url = render(cfg_str(node, "url", ""), state).trim().to_string();
                    let expected_status =
                        render(cfg_str(node, "expectedStatus", "200-299"), state);
                    let timeout_secs = node
                        .config
                        .get("timeoutSecs")
                        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                        .unwrap_or(15);
                    let raw_headers = render(cfg_str(node, "headersJson", "{}"), state);
                    let headers: HashMap<String, String> = if raw_headers.trim().is_empty() {
                        HashMap::new()
                    } else {
                        serde_json::from_str::<HashMap<String, String>>(raw_headers.trim())
                            .unwrap_or_default()
                    };
                    let body_rendered = render(cfg_str(node, "body", ""), state);
                    let body = if body_rendered.is_empty() {
                        None
                    } else {
                        Some(body_rendered)
                    };
                    let save_status_var = cfg_str(node, "saveStatusVar", "").trim().to_string();
                    let save_response_var = cfg_str(node, "saveResponseVar", "").trim().to_string();

                    match crate::integrations::execute_web_request(
                        &crate::integrations::WebRequestConfig {
                            method: method.clone(),
                            url: url.clone(),
                            headers,
                            body,
                            expected_status: expected_status.clone(),
                            timeout_secs,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
                            if !save_status_var.is_empty() {
                                state.flow_variables.insert(
                                    save_status_var,
                                    json!(outcome.status_code.to_string()),
                                );
                            }
                            if !save_response_var.is_empty() {
                                state
                                    .flow_variables
                                    .insert(save_response_var, json!(outcome.body.clone()));
                            }
                            let branch = if outcome.matched {
                                "success"
                            } else {
                                "alternate"
                            };
                            let _ = ltx.send(format!(
                                "[helm:flow] web_request {method} {url} -> HTTP {} ({branch})",
                                outcome.status_code
                            ));
                            current_id = next_node_id(&edges_by_src, nid, branch);
                        }
                        Err(err) => {
                            let _ = ltx.send(format!(
                                "[helm:flow] web_request {method} {url} failed: {err}"
                            ));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else if let Some(alt_next) =
                                next_node_id(&edges_by_src, nid, "alternate")
                            {
                                current_id = Some(alt_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "notify_radarr_sonarr" | "notifyRadarrOrSonarr" => {
                    let arr = render(cfg_str(node, "arr", "sonarr"), state);
                    let host = render(cfg_str(node, "host", ""), state);
                    let api_key = render(cfg_str(node, "apiKey", ""), state);
                    let refresh = cfg_bool(node, "refresh", true);
                    let unmonitor = cfg_bool(node, "unmonitor", false);
                    let file_path_override = render(cfg_str(node, "filePath", ""), state);
                    let file_path = if file_path_override.trim().is_empty() {
                        file.abs_path.clone()
                    } else {
                        file_path_override.trim().to_string()
                    };
                    match crate::integrations::notify_radarr_or_sonarr(
                        &crate::integrations::ArrNotifyConfig {
                            arr,
                            host,
                            api_key,
                            file_path,
                            refresh,
                            unmonitor,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
                            let _ = ltx.send(format!("[helm:flow] {}", outcome.message));
                            let branch = if outcome.matched { "out" } else { "not_found" };
                            current_id = next_node_id(&edges_by_src, nid, branch)
                                .or_else(|| next_node_id(&edges_by_src, nid, "out"));
                        }
                        Err(err) => {
                            let _ = ltx.send(format!(
                                "[helm:flow] notify_radarr_sonarr error: {err}"
                            ));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "add_to_radarr" => {
                    let host = render(cfg_str(node, "host", ""), state);
                    let api_key = render(cfg_str(node, "apiKey", ""), state);
                    let term_raw = render(cfg_str(node, "term", "{{file.stem}}"), state);
                    let term = if term_raw.trim().is_empty() {
                        Path::new(&file.file_name)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&file.file_name)
                            .to_string()
                    } else {
                        term_raw.trim().to_string()
                    };
                    let root_folder_path =
                        render(cfg_str(node, "rootFolderPath", "/movies"), state);
                    let quality_profile_id = node
                        .config
                        .get("qualityProfileId")
                        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                        .unwrap_or(1);
                    let monitored = cfg_bool(node, "monitored", true);
                    let search_for_movie = cfg_bool(node, "searchForMovie", false);
                    match crate::integrations::add_movie_to_radarr(
                        &crate::integrations::RadarrAddMovieConfig {
                            host,
                            api_key,
                            term,
                            root_folder_path,
                            quality_profile_id,
                            monitored,
                            search_for_movie,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
                            let _ = ltx.send(format!("[helm:flow] {}", outcome.message));
                            let branch = if outcome.already_exists {
                                "exists"
                            } else {
                                "out"
                            };
                            current_id = next_node_id(&edges_by_src, nid, branch)
                                .or_else(|| next_node_id(&edges_by_src, nid, "out"));
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] add_to_radarr error: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "apprise" => {
                    let api_raw = render(cfg_str(node, "appriseApiUrl", ""), state);
                    let apprise_api_url = if api_raw.trim().is_empty() {
                        None
                    } else {
                        Some(api_raw.trim().to_string())
                    };
                    let urls = render(cfg_str(node, "urls", ""), state);
                    let title = render(cfg_str(node, "title", "Helm Media Ops"), state);
                    let body = render(cfg_str(node, "body", "Finished {{file.name}}"), state);
                    let notify_type = render(cfg_str(node, "notifyType", "info"), state);
                    match crate::integrations::send_apprise_notification(
                        &crate::integrations::AppriseConfig {
                            apprise_api_url,
                            urls,
                            title,
                            body,
                            notify_type,
                            auth_header: None,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
                            let _ = ltx.send(format!("[helm:flow] {}", outcome.message));
                            current_id = next_node_id(&edges_by_src, nid, "out");
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] apprise error: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "plex_refresh" => {
                    let base_url = render(cfg_str(node, "host", ""), state);
                    let token = render(cfg_str(node, "token", ""), state);
                    let section_id = render(cfg_str(node, "sectionId", "all"), state);
                    let source_prefix = render(cfg_str(node, "sourcePrefix", ""), state);
                    let target_prefix = render(cfg_str(node, "targetPrefix", ""), state);
                    match crate::integrations::send_plex_refresh(
                        &crate::integrations::PlexRefreshConfig {
                            base_url,
                            token,
                            section_id,
                            file_path: Some(file.abs_path.clone()),
                            source_prefix,
                            target_prefix,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
                            let _ = ltx.send(format!("[helm:flow] {}", outcome.message));
                            current_id = next_node_id(&edges_by_src, nid, "out");
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] plex_refresh error: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                "autoscan_notify" => {
                    let mode = render(cfg_str(node, "mode", "autoscan"), state);
                    let base_url = render(cfg_str(node, "host", ""), state);
                    let username = render(cfg_str(node, "username", ""), state);
                    let secret = render(cfg_str(node, "secret", ""), state);
                    let source_prefix = render(cfg_str(node, "sourcePrefix", ""), state);
                    let target_prefix = render(cfg_str(node, "targetPrefix", ""), state);
                    match crate::integrations::send_autoscan_notification(
                        &crate::integrations::AutoscanConfig {
                            base_url,
                            mode,
                            username,
                            secret,
                            file_path: file.abs_path.clone(),
                            source_prefix,
                            target_prefix,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
                            let _ = ltx.send(format!("[helm:flow] {}", outcome.message));
                            current_id = next_node_id(&edges_by_src, nid, "out");
                        }
                        Err(err) => {
                            let _ = ltx.send(format!("[helm:flow] autoscan_notify error: {err}"));
                            if let Some(err_next) = next_node_id(&edges_by_src, nid, "error") {
                                current_id = Some(err_next);
                            } else {
                                return Err(err);
                            }
                        }
                    }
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
                        file: PluginFileContext::for_runtime(file, plugin.runtime),
                        working_path: state.st.path.to_string_lossy().to_string(),
                        cache_dir: cache_dir.to_string_lossy().to_string(),
                        variables: state.flow_variables.clone(),
                    };
                    let _ = ltx.send(format!(
                        "[helm:plugin] Running plugin '{}' ({:?})",
                        plugin.slug, plugin.runtime
                    ));
                    state.plugin_cycle += 1;
                    let host = if plugin.runtime.is_commonjs() {
                        let current = &state.st;
                        PluginHost {
                            describe: false,
                            script_launched: runtime_ctx.script_launched.clone(),
                            log: Some(ltx.clone()),
                            progress: Some(ptx.clone()),
                            context: json!({
                                "library": lib,
                                "globalVariables": runtime_ctx.global_variables,
                                "jobId": job_id,
                                "node": {
                                    "tags": runtime_ctx.node_tags,
                                    "isEmbedded": runtime_ctx.is_embedded,
                                    "capabilities": caps,
                                },
                                "nodeType": if runtime_ctx.is_embedded { "embedded" } else { "remote" },
                                "cycle": state.plugin_cycle,
                                "lastSuccessfulPlugin": state.last_plugin,
                                "workingFile": {
                                    "extension": current.extension,
                                    "sizeBytes": current.size_bytes,
                                    "videoCodec": current.video_codec,
                                    "videoWidth": current.video_width,
                                    "videoHeight": current.video_height,
                                    "videoBitDepth": current.video_bit_depth,
                                    "audioCodecs": current.audio_codecs,
                                    "subtitleCodecs": current.subtitle_codecs,
                                    "ffProbeData": current.current_probe_json,
                                    "durationSecs": current.duration_secs,
                                    "bitrateBps": current.bitrate_bps,
                                },
                            }),
                        }
                    } else {
                        PluginHost {
                            script_launched: runtime_ctx.script_launched.clone(),
                            ..Default::default()
                        }
                    };
                    match run_hosted_plugin(plugin, plugins_root, &input, timeout_override, cancel_rx, host)
                        .await
                    {
                        Ok(res) => {
                            let _ = ltx.send(format!(
                                "[helm:plugin] '{}' -> {} ({}ms): {}",
                                plugin.slug, res.branch, res.duration_ms, res.message
                            ));
                            if !plugin.runtime.is_commonjs() && !res.stderr.is_empty() {
                                let _ = ltx.send(format!("[helm:plugin:stderr] {}", res.stderr));
                            }
                            let mut port = if !res.ok {
                                "fail"
                            } else {
                                match res.branch.as_str() {
                                    "1" if next_node_id(&edges_by_src, nid, "1").is_none() => "pass",
                                    "2" if next_node_id(&edges_by_src, nid, "2").is_none() => "alt",
                                    value => ["pass", "alt", "1", "2", "3", "4", "5", "6", "7", "8"]
                                        .into_iter().find(|port| *port == value).unwrap_or("fail"),
                                }
                            };
                            let mut failure_reason = res.message.clone();
                            if res.ok && plugin.runtime == helm_core::PluginRuntime::FlowJs
                                && next_node_id(&edges_by_src, nid, port).is_none()
                            {
                                if let Some(path) = res.new_working_path.as_ref() {
                                    state.created_cache_files.push(PathBuf::from(path));
                                }
                                failure_reason = format!("Flow plugin output {} has no connection", res.branch);
                                let _ = ltx.send(format!("[helm:plugin] '{}' {failure_reason}", plugin.slug));
                                port = "fail";
                            }
                            if res.ok && port != "fail" {
                                if let Some(new_path) = res.new_working_path {
                                    let pb = PathBuf::from(&new_path);
                                    state.created_cache_files.push(pb.clone());
                                    let ext = pb
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .unwrap_or(&state.st.extension)
                                        .to_lowercase();
                                    let mut verify_prof = lib.transcode_profile.clone();
                                    verify_prof.target_container = ext.clone();
                                    verify_prof.reject_if_larger = false;
                                    let before = state.st.live_probe().await?.clone();
                                    let checked = verify_output_file(
                                        &pb,
                                        state.st.size_bytes,
                                        before.duration_secs,
                                        &verify_prof,
                                    )
                                    .await
                                    .and_then(|v| {
                                        helm_media::verify_preservation(
                                            &before, &v.probe, verify_prof.strip_attachments, false,
                                        )?;
                                        Ok(v)
                                    });
                                    match checked {
                                        Ok(verified) => {
                                            state.st.apply_verified(
                                                pb,
                                                &ext,
                                                verified.size_bytes,
                                                verified.probe,
                                            );
                                            state.flow_variables.remove("qualityMetrics");
                                            for (k, v) in res.variables {
                                                if k != "qualityMetrics" {
                                                    state.flow_variables.insert(k, v);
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
                                            state.flow_variables.insert(k, v);
                                        }
                                    }
                                }
                            }
                            if port != "fail" {
                                state.last_plugin = Some(plugin.slug.clone());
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

        Ok(SubFlowStatus::Completed { pending_commit })
    })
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
    use helm_core::{
        default_container_filter, default_schedule, FileStatus, HealthStatus, StagingExpireAction,
    };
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
            audio_languages: vec![],
            max_audio_channels: None,
            has_closed_captions: false,
            subtitle_codecs: vec![],
            queue_priority: 0,
            duration_secs: Some(120.0),
            bitrate_bps: Some(6_000_000),
            probe_json: None,
            intake: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_at: None,
            staged_reviewed_at: None,
            staged_quality_metrics: None,
            output_path: None,
            quarantined_path: None,
            quarantined_at: None,
            quarantine_reason: None,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn remote_checkpoint_cannot_masquerade_as_original_input() {
        let file = sample_file("h264", "/cache/checkpoint.mkv");
        let mut ctx = FlowRuntimeContext::default();
        assert!(ctx.original_input(&file, file.size_bytes).is_ok());
        ctx.initial_working_file = Some((file.abs_path.clone().into(), "mkv".into(), true));
        assert!(ctx.original_input(&file, file.size_bytes).is_err());
        ctx.is_embedded = true;
        let source = sample_file("h264", "/media/original.mkv");
        assert_eq!(ctx.original_input(&source, source.size_bytes).unwrap().path, Path::new(&source.abs_path));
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
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Off,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: Some("flow1".into()),
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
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

    fn fixture_library(dir: &TempDir, cache_dir: &Path) -> Library {
        Library {
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![dir.path().to_string_lossy().into()],
            cache_dir: cache_dir.to_string_lossy().into(),
            output_dir: None,
            container_filter: vec!["mp4".into(), "mkv".into()],
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 0,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: vec![true; 168],
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[tokio::test]
    async fn commonjs_flow_routes_fourth_output_and_stages_verified_classic_encoding() -> Result<()> {
        if Command::new("node")
            .arg("--version")
            .output()
            .await
            .is_err()
            || Command::new("ffmpeg")
                .arg("-version")
                .output()
                .await
                .is_err()
        {
            return Ok(());
        }
        let dir = TempDir::new()?;
        let src = dir.path().join("sample.mp4");
        let cache_dir = dir.path().join("cache");
        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=10:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&src)
            .status()
            .await?
            .success());
        let original = fs::read(&src).await?;
        let mut file = sample_file("h264", src.to_str().unwrap());
        file.duration_secs = Some(1.0);
        file.size_bytes = original.len() as i64;
        file.probe_json = Some(probe_file(&src).await?.raw_json);
        let mut lib = fixture_library(&dir, &cache_dir);
        lib.variables.insert("scope".into(), "library".into());
        let module = |slug: &str, runtime, script: &str| PluginRecord {
            id: slug.into(),
            slug: slug.into(),
            name: slug.into(),
            description: String::new(),
            runtime,
            script_content: script.into(),
            entrypoint: None,
            timeout_secs: 20,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let transcode = module(
            "encode",
            helm_core::PluginRuntime::Classic,
            r#"
              exports.details = () => ({ Operation:'Transcode', Inputs:[{name:'quality', defaultValue:18}] });
              exports.plugin = (file,library,inputs,other) => ({
                processFile: library.variables.scope === 'library' && other.globalVariables.scope === 'global',
                container:'.mkv', FFmpegMode:true, preset:'<io>-map 0 -c:v libx264 -crf ' + inputs.quality,
              });
            "#,
        );
        let router = module(
            "router",
            helm_core::PluginRuntime::FlowJs,
            r#"
              exports.details = () => ({ outputs:[{number:4}] });
              exports.plugin = async args => {
                if (args.inputFileObj.container !== 'mkv' || args.originalLibraryFile.container !== 'mp4'
                    || args.node.tags[0] !== 'test' || args.lastSuccessfulPlugin !== 'encode'
                    || args.jobId !== 'test-plugin-host') throw Error('Incorrect runtime context');
                const rescanned = await args.scanIndividualFile(args.inputFileObj.file);
                args.jobLog('ready');
                args.updateWorker({ percentage:42 });
                return { outputNumber:4, outputFileObj:args.inputFileObj, variables:{ codec:rescanned.ffProbeData.streams[0].codec_name } };
              };
            "#,
        );
        let ctx = FlowRuntimeContext {
            plugins_dir: Some(dir.path().join("plugins")),
            script_launched: Some(Default::default()),
            plugins: HashMap::from([
                ("encode".to_string(), transcode),
                ("router".to_string(), router),
            ]),
            node_tags: vec!["test".into()],
            global_variables: BTreeMap::from([("scope".to_string(), "global".to_string())]),
            is_embedded: true,
            ..Default::default()
        };
        let graph = FlowGraph {
            nodes: vec![
                mk_node("start", "input_file", json!({})),
                mk_node("encode", "external_plugin", json!({"pluginSlug":"encode"})),
                mk_node("router", "external_plugin", json!({"pluginSlug":"router"})),
                mk_node(
                    "check",
                    "check_variable",
                    json!({"key":"codec","operator":"equals","value":"h264"}),
                ),
                mk_node("stage", "stage_for_approval", json!({})),
            ],
            edges: vec![
                mk_edge("a", "start", "out", "encode"),
                mk_edge("b", "encode", "pass", "router"),
                mk_edge("c", "router", "4", "check"),
                mk_edge("d", "check", "true", "stage"),
            ],
        };
        let (ptx, mut progress) = mpsc::unbounded_channel();
        let (ltx, mut log) = mpsc::unbounded_channel();
        let (_tx, rx) = watch::channel(false);
        let result = execute_flow_with_context(
            "test-plugin-host",
            &graph,
            &file,
            &lib,
            file.size_bytes,
            &NodeCapabilities::default(),
            &ctx,
            ptx,
            ltx,
            rx,
        )
        .await?;
        let mut logs = Vec::new();
        while let Ok(line) = log.try_recv() {
            logs.push(line);
        }
        let FlowExecutionOutcome::Stage { cache_file, .. } = result else {
            panic!("Expected verified staging: {logs:?}");
        };
        assert!(ctx.script_launched.unwrap().load(std::sync::atomic::Ordering::Relaxed));
        assert!(logs.iter().any(|line| line.contains("ready")));
        assert!(std::iter::from_fn(|| progress.try_recv().ok()).any(|p| p.progress_pct == 42.0));
        assert!(cache_file.starts_with(cache_dir));
        assert_eq!(fs::read(&src).await?, original);
        Ok(())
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
        let lib = fixture_library(&dir, &cache_dir);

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
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: vec![true; 168],
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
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

    #[test]
    fn duration_ratio_branches_on_original_and_includes_both_limits() {
        let mut file = sample_file("h264", "/test.mkv");
        file.duration_secs = Some(100.0);
        let mut state = WorkingState::from_media_file(&file, file.size_bytes);
        let node = mk_node("ratio", "compare_output_duration", json!({}));
        for (duration, branch) in [
            (90.0, "short"), (95.0, "pass"), (100.0, "pass"),
            (105.0, "pass"), (110.0, "long"), (0.0, "unknown"),
        ] {
            state.duration_secs = Some(duration);
            assert_eq!(evaluate_condition(&node, &file, &state).unwrap().0, branch);
        }
        state.duration_secs = None;
        assert_eq!(evaluate_condition(&node, &file, &state).unwrap().0, "unknown");
        let reversed = mk_node("bad", "compare_output_duration", json!({"minDurationPct":110.0}));
        assert!(evaluate_condition(&reversed, &file, &state).is_err());
    }

    #[test]
    fn media_type_ignores_cover_art_and_path_checks_follow_the_selected_input() {
        let file = sample_file("h264", "/video/input.mp4");
        let mut st = WorkingState::from_media_file(&file, 3);
        let medium = mk_node("medium", "check_medium", json!({}));
        for (streams, expected) in [
            (
                json!([{"codec_type":"audio"},{"codec_type":"video","disposition":{"attached_pic":1}}]),
                "audio",
            ),
            (json!([{"codec_type":"video"}]), "video"),
            (json!([]), "other"),
        ] {
            st.current_probe_json = Some(json!({"streams":streams}));
            assert_eq!(evaluate_condition(&medium, &file, &st).unwrap().0, expected);
        }
        st.path = PathBuf::from("/cache/output.mp4");
        for (working, expected) in [(false, "other"), (true, "match")] {
            let test = mk_node(
                "name",
                "check_path_regex",
                json!({"pattern":"^output","filenameOnly":true,"working":working}),
            );
            assert_eq!(evaluate_condition(&test, &file, &st).unwrap().0, expected);
        }
        let test = mk_node("size", "check_file_changed", json!({"mode":"size"}));
        assert_eq!(evaluate_condition(&test, &file, &st).unwrap().0, "false");
        st.size_bytes = 4;
        assert_eq!(evaluate_condition(&test, &file, &st).unwrap().0, "true");
    }

    #[tokio::test]
    async fn workspace_flow_hashes_copies_checks_companions_and_clears_only_its_own_cache() {
        let tmp = TempDir::new().unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir(&cache).await.unwrap();
        let other = cache.join("other.mp4");
        fs::write(&other, b"preserve").await.unwrap();
        let source = tmp.path().join("Sample.mp4");
        fs::write(&source, b"abc").await.unwrap();
        let sibling = tmp.path().join("Sample.en.srt");
        assert!(!sibling_matches(&source, ".en.srt", 0.0).await.unwrap());
        assert!(sibling_matches(&source, ".en/../../file", 0.0)
            .await
            .is_err());
        fs::write(&sibling, b"subtitle").await.unwrap();
        let alt = tmp.path().join("Sample.720p.mkv");
        assert!(Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=64x720:duration=0.1",
                "-c:v",
                "mpeg4"
            ])
            .arg(&alt)
            .status()
            .await
            .unwrap()
            .success());
        assert!(sibling_matches(&source, ".720p.mkv", 720.).await.unwrap());
        assert!(!sibling_matches(&source, ".720p.mkv", 480.).await.unwrap());
        let mut file = sample_file("h264", source.to_str().unwrap());
        file.size_bytes = 3;
        let lib = Library {
            health_check_policy: None,
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![tmp.path().to_string_lossy().to_string()],
            cache_dir: cache.to_string_lossy().to_string(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Off,
            health_check_gpu: false,
            transcode_profile: TranscodeProfile::default(),
            flow_id: Some("flow1".into()),
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let graph = FlowGraph {
            nodes: vec![
                mk_node("i", "input_file", json!({})),
                mk_node("w", "workspace_copy", json!({})),
                mk_node("changed", "check_file_changed", json!({})),
                mk_node("hash", "file_hash", json!({"key":"test"})),
                mk_node(
                    "eq",
                    "check_variable",
                    json!({"key":"test","operator":"equals","value":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}),
                ),
                mk_node("side", "check_sibling", json!({"suffix":".en.srt"})),
                mk_node("reset", "workspace_reset", json!({"clear":true})),
                mk_node("again", "check_file_changed", json!({})),
                mk_node("end", "stop_skip", json!({"reason":"verified"})),
            ],
            edges: vec![
                mk_edge("1", "i", "out", "w"),
                mk_edge("2", "w", "out", "changed"),
                mk_edge("3", "changed", "true", "hash"),
                mk_edge("4", "hash", "out", "eq"),
                mk_edge("5", "eq", "true", "side"),
                mk_edge("6", "side", "true", "reset"),
                mk_edge("7", "reset", "out", "again"),
                mk_edge("8", "again", "false", "end"),
            ],
        };
        let (_, cancel) = watch::channel(false);
        let result = execute_flow(
            "test",
            &graph,
            &file,
            &lib,
            3,
            &NodeCapabilities::default(),
            mpsc::unbounded_channel().0,
            mpsc::unbounded_channel().0,
            cancel,
        )
        .await
        .unwrap();
        assert!(
            matches!(result, FlowExecutionOutcome::Skip{ref reason,..} if reason=="verified"),
            "{result:?}"
        );
        assert_eq!(fs::read(&source).await.unwrap(), b"abc");
        assert_eq!(fs::read(&other).await.unwrap(), b"preserve");
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);
    }

    fn mk_node(id: &str, block_type: &str, cfg: serde_json::Value) -> FlowNode {
        FlowNode {
            id: id.into(),
            block_type: block_type.into(),
            label: id.into(),
            position: helm_core::FlowPosition { x: 0.0, y: 0.0 },
            config: cfg.as_object().cloned().unwrap_or_default(),
        }
    }

    fn mk_edge(id: &str, src: &str, src_handle: &str, dst: &str) -> helm_core::FlowEdge {
        helm_core::FlowEdge {
            id: id.into(),
            source: src.into(),
            source_handle: src_handle.into(),
            target: dst.into(),
            target_handle: "in".into(),
        }
    }

    fn mk_flow_rec(id: &str, name: &str, graph: FlowGraph) -> FlowRecord {
        FlowRecord {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            version: 1,
            graph,
            is_template: false,
            template_key: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn sub_flow_validation_cycles_depth_and_static_analyzers() {
        use crate::catalog::{
            collect_sub_flow_snapshots, flow_node_has_required_tools_with_subflows,
            flow_output_verification_spec_with_subflows, flow_requires_embedded_node_with_subflows,
            flow_uses_gpu_with_subflows, validate_flow_references,
        };

        // 1. Single-graph validation rejects invalid stepdown/retry/sub_flow configs
        let bad_stepdown = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node(
                    "sd",
                    "ffmpeg_quality_stepdown",
                    json!({"qualityStep": 0, "minQuality": 18, "maxQuality": 30, "maxAttempts": 3}),
                ),
            ],
            edges: vec![mk_edge("e1", "in", "out", "sd")],
        };
        assert!(validate_flow_graph(&bad_stepdown).is_err());

        let bad_bounds = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node(
                    "sd",
                    "ffmpeg_quality_stepdown",
                    json!({"qualityStep": -2, "minQuality": 32, "maxQuality": 20, "maxAttempts": 3}),
                ),
            ],
            edges: vec![mk_edge("e1", "in", "out", "sd")],
        };
        assert!(validate_flow_graph(&bad_bounds).is_err());

        let empty_sub = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node("sf", "sub_flow", json!({"flowId": ""})),
            ],
            edges: vec![mk_edge("e1", "in", "out", "sf")],
        };
        assert!(validate_flow_graph(&empty_sub).is_err());

        // 2. Cross-flow validation: cycle, self-call, missing target, depth limit
        let leaf_graph = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node("b", "ffmpeg_begin", json!({"container": "mp4", "hwAccel": "nvenc"})),
                mk_node("v", "ffmpeg_video", json!({"codec": "hevc", "quality": 24})),
                mk_node("ex", "ffmpeg_execute", json!({"durationTolerancePct": 9.0})),
                mk_node("n", "notify_integration", json!({"integrationName": "Plex"})),
                mk_node("st", "stage_for_approval", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "in", "out", "b"),
                mk_edge("e2", "b", "out", "v"),
                mk_edge("e3", "v", "out", "ex"),
                mk_edge("e4", "ex", "success", "n"),
                mk_edge("e5", "n", "out", "st"),
            ],
        };
        let parent_graph = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node(
                    "sf",
                    "sub_flow",
                    json!({"flowId": "leaf", "inputSource": "working", "propagateCommit": false}),
                ),
                mk_node("rep", "replace_original", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "in", "out", "sf"),
                mk_edge("e2", "sf", "done", "rep"),
            ],
        };

        let mut all_flows = HashMap::new();
        all_flows.insert("leaf".into(), mk_flow_rec("leaf", "Leaf", leaf_graph.clone()));
        all_flows.insert("parent".into(), mk_flow_rec("parent", "Parent", parent_graph.clone()));

        // Valid parent -> leaf
        assert!(validate_flow_references(Some("parent"), &parent_graph, &all_flows).is_ok());

        // Self-call rejected
        let self_call = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node("sf", "sub_flow", json!({"flowId": "parent"})),
            ],
            edges: vec![mk_edge("e1", "in", "out", "sf")],
        };
        assert!(validate_flow_references(Some("parent"), &self_call, &all_flows).is_err());

        // Mutual cycle leaf -> parent rejected when updating leaf
        let cyclic_leaf = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node("sf", "sub_flow", json!({"flowId": "parent"})),
            ],
            edges: vec![mk_edge("e1", "in", "out", "sf")],
        };
        assert!(validate_flow_references(Some("leaf"), &cyclic_leaf, &all_flows).is_err());

        // Transitive snapshots and static analyzers
        let snaps = collect_sub_flow_snapshots(&parent_graph, &all_flows);
        assert!(snaps.contains_key("leaf"));

        let nvenc_caps = NodeCapabilities {
            ffmpeg_version: Some("6.1".into()),
            ffprobe_version: Some("6.1".into()),
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };
        assert!(flow_uses_gpu_with_subflows(&parent_graph, &snaps, &nvenc_caps));
        assert!(flow_node_has_required_tools_with_subflows(&parent_graph, &snaps, &nvenc_caps));
        assert!(!flow_node_has_required_tools_with_subflows(
            &parent_graph,
            &snaps,
            &NodeCapabilities::default()
        ));
        assert!(flow_requires_embedded_node_with_subflows(&parent_graph, &snaps));

        // Verification spec: propagateCommit=false adopts container & tolerance from leaf,
        // NOT leaf's stage_for_approval!
        let spec = flow_output_verification_spec_with_subflows(&parent_graph, &snaps);
        assert!(spec.allowed_containers.contains("mp4"));
        assert!((spec.duration_tolerance_pct - 9.0).abs() < 1e-6);
        assert!(spec.allows_replace);
        assert!(!spec.allows_stage);
    }

    #[test]
    fn simulator_traces_nested_subflow_and_stepdown_ladder() {
        // 1. Starter template #7 (Adaptive HEVC Quality Step-Down) simulates cleanly
        let tpl = default_flow_templates()
            .into_iter()
            .find(|t| t.name.contains("Adaptive HEVC Quality Step-Down"))
            .expect("step-down template present");
        let caps = NodeCapabilities {
            ffmpeg_version: Some("6.1".into()),
            ffprobe_version: Some("6.1".into()),
            vmaf_version: Some("3.0".into()),
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };
        let sim = simulate_flow(&tpl.graph, &sample_file("h264", "/media/Sample.mp4"), "/cache", &caps)
            .unwrap();
        assert_eq!(sim.final_outcome, "stage");
        assert!(sim.uses_gpu);
        assert!(
            sim.visited_steps
                .iter()
                .any(|s| s.block_type == "ffmpeg_quality_stepdown"
                    && s.summary.contains("Q26 -> Q24 -> Q22 -> Q20")),
            "expected step-down ladder in summary: {:?}",
            sim.visited_steps
        );

        // 2. Parent -> Sub-Flow nested trace
        let child_graph = FlowGraph {
            nodes: vec![
                mk_node("c1", "input_file", json!({})),
                mk_node("c2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "nvenc"})),
                mk_node("c3", "ffmpeg_video", json!({"codec": "hevc", "quality": 24})),
                mk_node("c4", "ffmpeg_execute", json!({"durationTolerancePct": 5})),
            ],
            edges: vec![
                mk_edge("ce1", "c1", "out", "c2"),
                mk_edge("ce2", "c2", "out", "c3"),
                mk_edge("ce3", "c3", "out", "c4"),
            ],
        };
        let parent_graph = FlowGraph {
            nodes: vec![
                mk_node("p1", "input_file", json!({})),
                mk_node(
                    "p2",
                    "sub_flow",
                    json!({"flowId": "child-1", "inputSource": "working", "propagateCommit": false}),
                ),
                mk_node("p3", "check_video_codec", json!({"codecs": "hevc"})),
                mk_node("p4", "stage_for_approval", json!({})),
                mk_node("p5", "fail_flow", json!({"message": "unexpected"})),
            ],
            edges: vec![
                mk_edge("pe1", "p1", "out", "p2"),
                mk_edge("pe2", "p2", "done", "p3"),
                mk_edge("pe3", "p3", "match", "p4"),
                mk_edge("pe4", "p3", "other", "p5"),
            ],
        };
        let mut sub_flows = HashMap::new();
        sub_flows.insert(
            "child-1".into(),
            mk_flow_rec("child-1", "Encode HEVC Stage", child_graph),
        );
        let sim2 = simulate_flow_with_subflows(
            &parent_graph,
            &sample_file("h264", "/media/Sample.mp4"),
            "/cache",
            &caps,
            &sub_flows,
        )
        .unwrap();
        assert_eq!(sim2.final_outcome, "stage");
        assert!(sim2.uses_gpu);
        assert!(sim2
            .visited_steps
            .iter()
            .any(|s| s.sub_flow_name.as_deref() == Some("Encode HEVC Stage")));
    }

    #[tokio::test]
    async fn end_to_end_subflow_chaining_stepdown_and_retry_loop() {
        let caps = helm_media::detect_capabilities().await;
        if caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none() {
            return;
        }

        let dir = TempDir::new().unwrap();
        let src = dir.path().join("source.mp4");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();

        // Generate a 2-second synthetic test video with rich texture so CRF changes affect SSIM clearly
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=2:size=320x240:rate=24",
                "-metadata",
                "title=Noisy.Release.Tag",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "16",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&src)
            .output()
            .await
            .unwrap();
        assert!(
            gen.status.success(),
            "ffmpeg gen failed: {}",
            String::from_utf8_lossy(&gen.stderr)
        );
        let src_size = std::fs::metadata(&src).unwrap().len() as i64;
        let probed = probe_file(&src).await.unwrap();

        let mut file = sample_file("h264", src.to_str().unwrap());
        file.size_bytes = src_size;
        file.original_size_bytes = src_size;
        file.video_width = probed.video_width;
        file.video_height = probed.video_height;
        file.duration_secs = probed.duration_secs;
        file.audio_codecs = vec![];
        file.probe_json = Some(probed.raw_json.clone());

        let lib = Library {
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![dir.path().to_string_lossy().into()],
            cache_dir: cache.to_string_lossy().into(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        // ── Test 1: Multi-stage Sub-Flow Chaining (Stage 1 encode -> Stage 2 metadata cleanup remux) ──
        let stage2_graph = FlowGraph {
            nodes: vec![
                mk_node("s1", "input_file", json!({})),
                mk_node("s2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("s3", "ffmpeg_video", json!({"codec": "copy"})),
                mk_node("s4", "ffmpeg_metadata", json!({"stripContainerTitle": true})),
                mk_node("s5", "ffmpeg_execute", json!({"durationTolerancePct": 10})),
            ],
            edges: vec![
                mk_edge("se1", "s1", "out", "s2"),
                mk_edge("se2", "s2", "out", "s3"),
                mk_edge("se3", "s3", "out", "s4"),
                mk_edge("se4", "s4", "out", "s5"),
            ],
        };
        let parent_chain = FlowGraph {
            nodes: vec![
                mk_node("p1", "input_file", json!({})),
                mk_node("p2", "ffmpeg_begin", json!({"container": "mp4", "hwAccel": "cpu"})),
                mk_node("p3", "ffmpeg_video", json!({"codec": "h264", "quality": 26, "preset": "ultrafast"})),
                mk_node("p4", "ffmpeg_execute", json!({"durationTolerancePct": 10})),
                mk_node(
                    "p5",
                    "sub_flow",
                    json!({"flowId": "stage-2", "inputSource": "working", "propagateCommit": false}),
                ),
                mk_node("p6", "stage_for_approval", json!({})),
            ],
            edges: vec![
                mk_edge("pe1", "p1", "out", "p2"),
                mk_edge("pe2", "p2", "out", "p3"),
                mk_edge("pe3", "p3", "out", "p4"),
                mk_edge("pe4", "p4", "success", "p5"),
                mk_edge("pe5", "p5", "done", "p6"),
            ],
        };
        let mut sub_flows = HashMap::new();
        sub_flows.insert(
            "stage-2".into(),
            mk_flow_rec("stage-2", "Stage 2 Cleanup", stage2_graph),
        );
        let ctx = FlowRuntimeContext {
            plugins_dir: None,
            plugins: HashMap::new(),
            sub_flows: sub_flows.clone(),
            global_variables: BTreeMap::new(),
            ..Default::default()
        };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let chain_out = execute_flow_with_context(
            "job-chain",
            &parent_chain,
            &file,
            &lib,
            src_size,
            &caps,
            &ctx,
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        match chain_out {
            FlowExecutionOutcome::Stage {
                cache_file,
                target_container,
                probe,
                ..
            } => {
                assert_eq!(target_container, "mkv");
                assert!(cache_file.exists());
                let inv = parse_track_inventory(&probe.raw_json);
                assert!(!inv.has_container_title, "Stage 2 sub-flow should strip container title");
                // Only the winning cache file should remain in cache dir!
                let remaining: Vec<_> = std::fs::read_dir(&cache)
                    .unwrap()
                    .filter_map(|e| e.ok())
                    .collect();
                assert_eq!(remaining.len(), 1, "intermediate Stage 1 cache file should be cleaned up");
                let _ = std::fs::remove_file(&cache_file);
            }
            other => panic!("Expected Stage from chained sub-flow, got {other:?}"),
        }

        // ── Test 2: FFmpeg Adaptive Quality Step-Down (starts coarse Q=48, steps -12 -> passes SSIM >= 0.94) ──
        let stepdown_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "h264", "quality": 48, "preset": "ultrafast"})),
                mk_node(
                    "n4",
                    "ffmpeg_quality_stepdown",
                    json!({
                        "startQuality": 0,
                        "qualityStep": -12,
                        "minQuality": 16,
                        "maxQuality": 50,
                        "maxAttempts": 4,
                        "metric": "ssim",
                        "stat": "mean",
                        "operator": "gte",
                        "threshold": 0.94,
                        "maxSizePct": 0,
                        "samplingMode": "segments",
                        "sampleSegments": 1,
                        "segmentSecs": 1,
                        "durationTolerancePct": 10,
                        "keepBestOnExhaust": false
                    }),
                ),
                mk_node("n5", "stage_for_approval", json!({})),
                mk_node("n6", "fail_flow", json!({"message": "exhausted"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "pass", "n5"),
                mk_edge("e5", "n4", "exhausted", "n6"),
            ],
        };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, mut lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let sd_out = execute_flow_with_context(
            "job-sd",
            &stepdown_graph,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        let mut logs = Vec::new();
        while let Ok(line) = lrx.try_recv() {
            logs.push(line);
        }
        match sd_out {
            FlowExecutionOutcome::Stage {
                cache_file,
                quality_metrics,
                ..
            } => {
                assert!(cache_file.exists());
                let qm = quality_metrics.expect("quality metrics attached");
                let ssim = qm.ssim.expect("ssim computed");
                assert!(ssim.mean >= 0.94, "expected SSIM >= 0.94, got {}", ssim.mean);
                // Attempt 1 (Q=48) should have retried before passing at a lower CRF
                assert!(
                    logs.iter().any(|l| l.contains("Attempt 2/")),
                    "expected multiple step-down attempts in logs: {logs:#?}"
                );
                let remaining: Vec<_> = std::fs::read_dir(&cache)
                    .unwrap()
                    .filter_map(|e| e.ok())
                    .collect();
                assert_eq!(remaining.len(), 1, "discarded step-down attempt files must be deleted");
                let _ = std::fs::remove_file(&cache_file);
            }
            other => panic!("Expected Stage from step-down loop, got {other:?}\nLogs:\n{logs:#?}"),
        }

        // ── Test 3: Bounded Retry Sub-Flow Loop (`retry_sub_flow`) stepping quality across attempts ──
        let gated_sub = FlowGraph {
            nodes: vec![
                mk_node("g1", "input_file", json!({})),
                mk_node("g2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("g3", "ffmpeg_video", json!({"codec": "h264", "quality": 48, "preset": "ultrafast"})),
                mk_node("g4", "ffmpeg_execute", json!({"durationTolerancePct": 10})),
                mk_node(
                    "g5",
                    "measure_quality",
                    json!({
                        "vmafNeg": false,
                        "cambi": false,
                        "ssim": true,
                        "ssimulacra2": false,
                        "samplingMode": "segments",
                        "sampleSegments": 1,
                        "segmentSecs": 1
                    }),
                ),
                mk_node(
                    "g6",
                    "check_quality_metric",
                    json!({"metric": "ssim", "stat": "mean", "operator": "gte", "threshold": 0.94}),
                ),
                mk_node("g7", "fail_flow", json!({"message": "SSIM below 0.94"})),
            ],
            edges: vec![
                mk_edge("ge1", "g1", "out", "g2"),
                mk_edge("ge2", "g2", "out", "g3"),
                mk_edge("ge3", "g3", "out", "g4"),
                mk_edge("ge4", "g4", "success", "g5"),
                mk_edge("ge5", "g5", "done", "g6"),
                mk_edge("ge6", "g6", "fail", "g7"),
            ],
        };
        let retry_parent = FlowGraph {
            nodes: vec![
                mk_node("r1", "input_file", json!({})),
                mk_node(
                    "r2",
                    "retry_sub_flow",
                    json!({
                        "flowId": "gated-sub",
                        "maxAttempts": 4,
                        "qualityStep": -12,
                        "minQuality": 16,
                        "maxQuality": 50,
                        "retryOnSkip": false,
                        "propagateCommit": false
                    }),
                ),
                mk_node("r3", "stage_for_approval", json!({})),
                mk_node("r4", "fail_flow", json!({"message": "retry exhausted"})),
            ],
            edges: vec![
                mk_edge("re1", "r1", "out", "r2"),
                mk_edge("re2", "r2", "pass", "r3"),
                mk_edge("re3", "r2", "exhausted", "r4"),
            ],
        };
        let mut retry_subs = HashMap::new();
        retry_subs.insert(
            "gated-sub".into(),
            mk_flow_rec("gated-sub", "Gated Encode Sub-Flow", gated_sub),
        );
        let retry_ctx = FlowRuntimeContext {
            plugins_dir: None,
            plugins: HashMap::new(),
            sub_flows: retry_subs,
            global_variables: BTreeMap::new(),
            ..Default::default()
        };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, mut lrx2) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let retry_out = execute_flow_with_context(
            "job-retry",
            &retry_parent,
            &file,
            &lib,
            src_size,
            &caps,
            &retry_ctx,
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        let mut logs2 = Vec::new();
        while let Ok(line) = lrx2.try_recv() {
            logs2.push(line);
        }
        match retry_out {
            FlowExecutionOutcome::Stage {
                cache_file,
                quality_metrics,
                ..
            } => {
                assert!(cache_file.exists());
                let ssim = quality_metrics.expect("metrics propagated").ssim.expect("ssim");
                assert!(ssim.mean >= 0.94, "expected SSIM >= 0.94, got {}", ssim.mean);
                assert!(
                    logs2.iter().any(|l| l.contains("Attempt 2/4")),
                    "expected retry loop to reach Attempt 2: {logs2:#?}"
                );
                let remaining: Vec<_> = std::fs::read_dir(&cache)
                    .unwrap()
                    .filter_map(|e| e.ok())
                    .collect();
                assert_eq!(remaining.len(), 1, "failed retry attempt cache files must be deleted");
            }
            other => panic!("Expected Stage from retry_sub_flow, got {other:?}\nLogs:\n{logs2:#?}"),
        }
    }

    #[test]
    fn astra_review_regressions_memoization_and_simulator_semantics() {
        use crate::catalog::validate_flow_references;

        // 1. Memoized O(V + E) reference validation on a dense 7-level diamond DAG (10^7 raw paths,
        //    only ~71 nodes) must finish almost instantaneously.
        let mut diamond: HashMap<String, FlowRecord> = HashMap::new();
        for lvl in (0..7).rev() {
            for idx in 0..8 {
                let id = format!("f_{lvl}_{idx}");
                let mut nodes = vec![mk_node("in", "input_file", json!({}))];
                let mut edges = Vec::new();
                if lvl < 6 {
                    // Chain references to all 8 flows in next level
                    let mut prev = "in".to_string();
                    for next_idx in 0..8 {
                        let nid = format!("sf_{next_idx}");
                        nodes.push(mk_node(
                            &nid,
                            "sub_flow",
                            json!({"flowId": format!("f_{}_{next_idx}", lvl + 1), "inputSource": "working"}),
                        ));
                        let prev_port = if prev == "in" { "out" } else { "done" };
                        edges.push(mk_edge(&format!("e_{next_idx}"), &prev, prev_port, &nid));
                        prev = nid;
                    }
                }
                diamond.insert(
                    id.clone(),
                    mk_flow_rec(&id, &id, FlowGraph { nodes, edges }),
                );
            }
        }
        let root_diamond = diamond["f_0_0"].graph.clone();
        let t0 = std::time::Instant::now();
        validate_flow_references(Some("f_0_0"), &root_diamond, &diamond).unwrap();
        // All 4 static analyzers must also memoize shared sub-flows in polynomial time
        use crate::catalog::{
            flow_node_has_required_tools_with_subflows, flow_output_verification_spec_with_subflows,
            flow_requires_embedded_node_with_subflows, flow_uses_gpu_with_subflows,
        };
        let caps_empty = NodeCapabilities::default();
        assert!(!flow_uses_gpu_with_subflows(&root_diamond, &diamond, &caps_empty));
        assert!(flow_node_has_required_tools_with_subflows(&root_diamond, &diamond, &caps_empty));
        let _ = flow_output_verification_spec_with_subflows(&root_diamond, &diamond);
        assert!(!flow_requires_embedded_node_with_subflows(&root_diamond, &diamond));
        assert!(
            t0.elapsed().as_secs_f64() < 1.0,
            "memoized reference validation and all 4 static analyzers should finish well under 1s"
        );

        // Exceeding MAX_FLOW_STEPS inside a nested sub-flow must fail the simulation even if
        // the parent had a prior stage_for_approval or an error edge!
        let mut long_nodes = vec![mk_node("l0", "input_file", json!({}))];
        let mut long_edges = Vec::new();
        for i in 1..=220 {
            long_nodes.push(mk_node(&format!("l{i}"), "comment", json!({"note": "step"})));
            long_edges.push(mk_edge(
                &format!("le{i}"),
                &format!("l{}", i - 1),
                "out",
                &format!("l{i}"),
            ));
        }
        let long_child = FlowGraph {
            nodes: long_nodes,
            edges: long_edges,
        };
        let overflow_parent = FlowGraph {
            nodes: vec![
                mk_node("op1", "input_file", json!({})),
                mk_node("op2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("op3", "ffmpeg_execute", json!({"durationTolerancePct": 5})),
                mk_node("op4", "stage_for_approval", json!({})),
                mk_node("op5", "sub_flow", json!({"flowId": "long-child", "inputSource": "working"})),
                mk_node("op6", "sub_flow", json!({"flowId": "long-child", "inputSource": "working"})),
            ],
            edges: vec![
                mk_edge("oe1", "op1", "out", "op2"),
                mk_edge("oe2", "op2", "out", "op3"),
                mk_edge("oe3", "op3", "success", "op4"),
                mk_edge("oe4", "op4", "done", "op5"),
                mk_edge("oe5", "op5", "done", "op6"),
            ],
        };
        let mut overflow_subs = HashMap::new();
        overflow_subs.insert(
            "long-child".into(),
            mk_flow_rec("long-child", "Long Child", long_child),
        );
        let sim_overflow = simulate_flow_with_subflows(
            &overflow_parent,
            &sample_file("h264", "/media/Sample.mp4"),
            "/cache",
            &caps_empty,
            &overflow_subs,
        )
        .unwrap();
        assert_eq!(
            sim_overflow.final_outcome, "fail",
            "truncated simulation exceeding MAX_FLOW_STEPS must fail, not report stage"
        );

        // 2. Unhandled failing sub-flow after a pending stage_for_approval must simulate as `fail`
        let failing_child = FlowGraph {
            nodes: vec![
                mk_node("c1", "input_file", json!({})),
                mk_node("c2", "fail_flow", json!({"message": "boom"})),
            ],
            edges: vec![mk_edge("ce1", "c1", "out", "c2")],
        };
        let parent_unhandled = FlowGraph {
            nodes: vec![
                mk_node("p1", "input_file", json!({})),
                mk_node("p2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("p3", "ffmpeg_execute", json!({"durationTolerancePct": 5})),
                mk_node("p4", "stage_for_approval", json!({})),
                mk_node("p5", "sub_flow", json!({"flowId": "fail-child", "inputSource": "working"})),
            ],
            edges: vec![
                mk_edge("pe1", "p1", "out", "p2"),
                mk_edge("pe2", "p2", "out", "p3"),
                mk_edge("pe3", "p3", "success", "p4"),
                mk_edge("pe4", "p4", "done", "p5"),
            ],
        };
        let mut subs = HashMap::new();
        subs.insert("fail-child".into(), mk_flow_rec("fail-child", "Failing Child", failing_child));
        let sim_fail = simulate_flow_with_subflows(
            &parent_unhandled,
            &sample_file("h264", "/media/Sample.mp4"),
            "/cache",
            &NodeCapabilities::default(),
            &subs,
        )
        .unwrap();
        assert_eq!(sim_fail.final_outcome, "fail");

        // 3. No-op original-source child must preserve parent's simulated measurement availability
        let noop_child = FlowGraph {
            nodes: vec![mk_node("c1", "input_file", json!({}))],
            edges: vec![],
        };
        let parent_preserve = FlowGraph {
            nodes: vec![
                mk_node("p1", "input_file", json!({})),
                mk_node("p2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("p3", "ffmpeg_execute", json!({"durationTolerancePct": 5})),
                mk_node(
                    "p4",
                    "measure_quality",
                    json!({"vmafNeg": false, "cambi": false, "ssim": true, "ssimulacra2": false}),
                ),
                mk_node("p5", "sub_flow", json!({"flowId": "noop", "inputSource": "original"})),
                mk_node(
                    "p6",
                    "check_quality_metric",
                    json!({"metric": "ssim", "stat": "mean", "operator": "gte", "threshold": 0.95}),
                ),
                mk_node("p7", "stage_for_approval", json!({})),
                mk_node("p8", "fail_flow", json!({"message": "lost metrics"})),
            ],
            edges: vec![
                mk_edge("pe1", "p1", "out", "p2"),
                mk_edge("pe2", "p2", "out", "p3"),
                mk_edge("pe3", "p3", "success", "p4"),
                mk_edge("pe4", "p4", "done", "p5"),
                mk_edge("pe5", "p5", "done", "p6"),
                mk_edge("pe6", "p6", "pass", "p7"),
                mk_edge("pe7", "p6", "fail", "p8"),
            ],
        };
        subs.insert("noop".into(), mk_flow_rec("noop", "No-op Original Child", noop_child));
        let sim_pres = simulate_flow_with_subflows(
            &parent_preserve,
            &sample_file("h264", "/media/Sample.mp4"),
            "/cache",
            &NodeCapabilities::default(),
            &subs,
        )
        .unwrap();
        assert_eq!(
            sim_pres.final_outcome, "stage",
            "no-op original-source child must not erase parent's measured SSIM availability"
        );
    }

    #[tokio::test]
    async fn astra_review_discarded_metrics_never_approve_retained_file() {
        let caps = helm_media::detect_capabilities().await;
        if caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("src.mp4");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();

        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=1:size=160x120:rate=24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&src)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());
        let src_size = std::fs::metadata(&src).unwrap().len() as i64;
        let probed = probe_file(&src).await.unwrap();
        let mut file = sample_file("h264", src.to_str().unwrap());
        file.size_bytes = src_size;
        file.original_size_bytes = src_size;
        file.video_width = probed.video_width;
        file.video_height = probed.video_height;
        file.duration_secs = probed.duration_secs;
        file.audio_codecs = vec![];
        file.probe_json = Some(probed.raw_json.clone());

        let lib = Library {
            id: "l1".into(),
            name: "Test".into(),
            source_paths: vec![dir.path().to_string_lossy().into()],
            cache_dir: cache.to_string_lossy().into(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        // Step-down exhausts (impossible SSIM >= 1.01, keepBestOnExhaust=false) -> routes to a
        // downstream check_quality_metric (SSIM >= 0.50). Because the attempt was discarded,
        // st.quality_metrics MUST be None so the gate MUST FAIL, while the top-level Fail outcome
        // STILL reports diagnostic_quality_metrics!
        let graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "h264", "quality": 24, "preset": "ultrafast"})),
                mk_node(
                    "n4",
                    "ffmpeg_quality_stepdown",
                    json!({
                        "startQuality": 0,
                        "qualityStep": -2,
                        "minQuality": 20,
                        "maxQuality": 30,
                        "maxAttempts": 1,
                        "metric": "ssim",
                        "stat": "mean",
                        "operator": "gte",
                        "threshold": 1.01,
                        "maxSizePct": 0,
                        "samplingMode": "segments",
                        "sampleSegments": 1,
                        "segmentSecs": 1,
                        "durationTolerancePct": 10,
                        "keepBestOnExhaust": false
                    }),
                ),
                mk_node(
                    "n5",
                    "check_quality_metric",
                    json!({"metric": "ssim", "stat": "mean", "operator": "gte", "threshold": 0.5}),
                ),
                mk_node("n6", "stage_for_approval", json!({})),
                mk_node("n7", "fail_flow", json!({"message": "gate properly rejected unmeasured retained file"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "exhausted", "n5"),
                mk_edge("e5", "n5", "pass", "n6"),
                mk_edge("e6", "n5", "fail", "n7"),
            ],
        };

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let out = execute_flow_with_context(
            "job-diag",
            &graph,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();

        match out {
            FlowExecutionOutcome::Fail {
                message,
                quality_metrics,
                ..
            } => {
                assert!(message.contains("gate properly rejected"));
                assert!(
                    quality_metrics.and_then(|q| q.ssim).is_some(),
                    "diagnostic metrics should still be reported on top-level Fail outcome"
                );
            }
            other => panic!("Expected Fail (not Stage!), got {other:?}"),
        }
    }

    #[test]
    fn check_hdr_video_properties_and_hw_encoder_simulation_branching() {
        // Hybrid Dolby Vision Profile 7 + HDR10+ + interlaced + chapters + attachment probe
        let rich_probe = json!({
            "format": {
                "format_name": "matroska,webm",
                "duration": "7200.0",
                "bit_rate": "25000000"
            },
            "chapters": [{"id": 0, "start_time": "0.0", "end_time": "600.0"}],
            "streams": [
                {
                    "index": 0,
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "profile": "Main 10",
                    "width": 3840,
                    "height": 2160,
                    "pix_fmt": "yuv420p10le",
                    "color_primaries": "bt2020",
                    "color_transfer": "smpte2084",
                    "color_space": "bt2020nc",
                    "field_order": "tt",
                    "avg_frame_rate": "60000/1001",
                    "bit_rate": "22000000",
                    "side_data_list": [
                        {
                            "side_data_type": "DOVI configuration record",
                            "dv_profile": 7,
                            "dv_bl_signal_compatibility_id": 6,
                            "rpu_present_flag": 1,
                            "el_present_flag": 1
                        },
                        {
                            "side_data_type": "HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"
                        }
                    ]
                },
                {
                    "index": 1,
                    "codec_type": "attachment",
                    "codec_name": "ttf"
                }
            ]
        });

        let mut file = sample_file("hevc", "/media/dv7-rich.mkv");
        file.video_width = Some(3840);
        file.video_height = Some(2160);
        file.video_bit_depth = Some(10);
        file.hdr_format = Some("Dolby Vision".into());
        file.duration_secs = Some(7200.0);
        file.bitrate_bps = Some(25_000_000);
        file.probe_json = Some(rich_probe);

        let caps = NodeCapabilities {
            hw_encoders: vec!["hevc_nvenc".into(), "av1_nvenc".into()],
            ..Default::default()
        };

        let graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "check_hdr", json!({"mode": "dv_profile_7"})),
                mk_node("n3", "check_hdr", json!({"mode": "hdr10_plus"})),
                mk_node("n4", "check_hdr", json!({"mode": "dv_profile_5"})),
                mk_node("n5", "check_video_properties", json!({"mode": "is_interlaced"})),
                mk_node("n6", "check_video_properties", json!({"mode": "fps_gt", "threshold": 50.0})),
                mk_node("n7", "check_video_properties", json!({"mode": "video_bitrate_gt", "threshold": 20.0})),
                mk_node("n8", "check_video_properties", json!({"mode": "has_chapters"})),
                mk_node("n9", "check_video_properties", json!({"mode": "has_attachments"})),
                mk_node("n10", "check_hw_encoder", json!({"encoder": "av1_nvenc"})),
                mk_node("n11", "check_hw_encoder", json!({"encoder": "hevc_qsv"})),
                mk_node("n12", "stop_skip", json!({"reason": "all matched"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "true", "n3"),
                mk_edge("e3", "n3", "true", "n4"),
                mk_edge("e4", "n4", "false", "n5"),
                mk_edge("e5", "n5", "true", "n6"),
                mk_edge("e6", "n6", "true", "n7"),
                mk_edge("e7", "n7", "true", "n8"),
                mk_edge("e8", "n8", "true", "n9"),
                mk_edge("e9", "n9", "true", "n10"),
                mk_edge("e10", "n10", "available", "n11"),
                mk_edge("e11", "n11", "unavailable", "n12"),
            ],
        };

        let sim = simulate_flow(&graph, &file, "/tmp", &caps).unwrap();
        assert_eq!(sim.final_outcome, "skip", "trace: {:?}", sim.visited_steps);
        assert!(sim.visited_steps.iter().any(|s| s.node_id == "n12"));
    }

    #[test]
    fn ffmpeg_hdr_options_guards_dv_profile5_and_merges_vf_filters() {
        let dv5_probe = json!({
            "streams": [{
                "index": 0,
                "codec_type": "video",
                "codec_name": "hevc",
                "pix_fmt": "yuv420p10le",
                "side_data_list": [{
                    "side_data_type": "DOVI configuration record",
                    "dv_profile": 5,
                    "rpu_present_flag": 1
                }]
            }]
        });

        let dv7_probe = json!({
            "streams": [{
                "index": 0,
                "codec_type": "video",
                "codec_name": "hevc",
                "pix_fmt": "yuv420p10le",
                "color_primaries": "bt2020",
                "color_transfer": "smpte2084",
                "color_space": "bt2020nc",
                "field_order": "tt",
                "side_data_list": [{
                    "side_data_type": "DOVI configuration record",
                    "dv_profile": 7,
                    "dv_bl_signal_compatibility_id": 6,
                    "rpu_present_flag": 1
                }]
            }]
        });

        let caps = NodeCapabilities::default();

        // 1. DV Profile 5 refused by strip_dv_to_hdr10 and tonemap_sdr
        let mut dv5_file = sample_file("hevc", "/media/dv5.mkv");
        dv5_file.probe_json = Some(dv5_probe);

        let strip_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "copy"})),
                mk_node("n4", "ffmpeg_hdr_options", json!({"hdrMode": "strip_dv_to_hdr10"})),
                mk_node("n5", "ffmpeg_execute", json!({})),
                mk_node("n6", "fail_flow", json!({"message": "caught dv5 error"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
                mk_edge("e5", "n5", "error", "n6"),
            ],
        };
        let sim_dv5 = simulate_flow(&strip_graph, &dv5_file, "/tmp", &caps).unwrap();
        assert_eq!(sim_dv5.final_outcome, "fail");
        assert!(sim_dv5
            .warnings
            .iter()
            .any(|w| w.contains("Profile 5")));

        // 2. DV Profile 7 HEVC copy strips RPU via filter_units=remove_types=62|63
        let mut dv7_file = sample_file("hevc", "/media/dv7.mkv");
        dv7_file.video_height = Some(2160);
        dv7_file.probe_json = Some(dv7_probe);

        let sim_dv7 = simulate_flow(&strip_graph, &dv7_file, "/tmp", &caps).unwrap();
        let exec_step = sim_dv7.visited_steps.iter().find(|s| s.node_id == "n5").unwrap();
        let preview = exec_step.command_preview.as_deref().unwrap_or("");
        assert!(
            preview.contains("filter_units=remove_types=62|63"),
            "expected DV RPU bitstream filter in preview: {preview}"
        );

        // 3. Tone-map + auto deinterlace + scale merges into ONE -vf argument, and x265 gets -tune grain
        let tonemap_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "hevc", "quality": 22, "preset": "medium", "maxHeight": 1080})),
                mk_node("n4", "ffmpeg_hdr_options", json!({"hdrMode": "tonemap_sdr", "tonemapAlgo": "mobius", "deinterlace": "auto_if_interlaced", "tenBitPolicy": "force_8bit", "tune": "grain"})),
                mk_node("n5", "ffmpeg_execute", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
            ],
        };
        let sim_tm = simulate_flow(&tonemap_graph, &dv7_file, "/tmp", &caps).unwrap();
        let tm_step = sim_tm.visited_steps.iter().find(|s| s.node_id == "n5").unwrap();
        let tm_preview = tm_step.command_preview.as_deref().unwrap_or("");
        assert_eq!(tm_preview.matches(" -vf ").count(), 1, "must merge into one -vf: {tm_preview}");
        assert!(tm_preview.contains("bwdif"), "interlaced source should auto-deinterlace: {tm_preview}");
        assert!(tm_preview.contains("tonemap=tonemap=mobius"), "tonemap algo missing: {tm_preview}");
        assert!(tm_preview.contains("scale=-2:1080"), "maxHeight scale missing: {tm_preview}");
        assert!(tm_preview.contains("-tune grain"), "x265 tune missing: {tm_preview}");

        // 4. Custom `-pix_fmt yuv420p` in Extra Output Args must NOT suppress BT.709 color tags
        //    when tone-mapping HDR -> SDR!
        let tonemap_custom_pixfmt = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "hevc", "quality": 22, "preset": "medium"})),
                mk_node("n4", "ffmpeg_hdr_options", json!({"hdrMode": "tonemap_sdr", "tonemapAlgo": "hable", "tenBitPolicy": "force_8bit"})),
                mk_node("n5", "ffmpeg_custom_args", json!({"args": "-pix_fmt yuv420p"})),
                mk_node("n6", "ffmpeg_execute", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
                mk_edge("e5", "n5", "out", "n6"),
            ],
        };
        let sim_tm_pf = simulate_flow(&tonemap_custom_pixfmt, &dv7_file, "/tmp", &caps).unwrap();
        let tm_pf_step = sim_tm_pf.visited_steps.iter().find(|s| s.node_id == "n6").unwrap();
        let tm_pf_preview = tm_pf_step.command_preview.as_deref().unwrap_or("");
        assert!(
            tm_pf_preview.contains("-color_primaries bt709")
                && tm_pf_preview.contains("-color_trc bt709")
                && tm_pf_preview.contains("-colorspace bt709"),
            "custom -pix_fmt must not drop BT.709 color tags during tonemap: {tm_pf_preview}"
        );
        assert_eq!(
            tm_pf_preview.matches("-pix_fmt").count(),
            1,
            "should not duplicate user's -pix_fmt: {tm_pf_preview}"
        );
    }

    #[tokio::test]
    async fn mkvpropedit_working_copy_in_place_and_static_guards() {
        use crate::{
            flow_node_has_required_tools_with_subflows,
            flow_requires_embedded_node_with_subflows,
        };

        // Static validation & analyzers
        let invalid_in_place = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "mkvpropedit_edit", json!({"editMode": "in_place_source", "segmentTitleMode": "delete"})),
                mk_node("n3", "stage_for_approval", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "success", "n3"),
            ],
        };
        let err = validate_flow_graph(&invalid_in_place).unwrap_err();
        assert!(
            err.contains("in_place_source") || err.contains("Direct In-Place") || err.contains("Staging"),
            "expected validation error for in_place_source -> stage_for_approval, got: {err}"
        );
        assert!(flow_requires_embedded_node_with_subflows(&invalid_in_place, &HashMap::new()));
        assert!(!flow_node_has_required_tools_with_subflows(
            &invalid_in_place,
            &HashMap::new(),
            &NodeCapabilities { mkvpropedit_version: None, ..Default::default() },
        ));
        assert!(flow_node_has_required_tools_with_subflows(
            &invalid_in_place,
            &HashMap::new(),
            &NodeCapabilities {
                mkvpropedit_version: Some("v82.0".into()),
                ffprobe_version: Some("6.1".into()),
                ..Default::default()
            },
        ));

        let working_copy_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node(
                    "n2",
                    "mkvpropedit_edit",
                    json!({
                        "editMode": "working_copy",
                        "segmentTitleMode": "delete",
                        "addTrackStatisticsTags": true,
                        "defaultAudioLanguage": "eng"
                    }),
                ),
                mk_node("n3", "replace_original", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "success", "n3"),
            ],
        };
        assert!(!flow_requires_embedded_node_with_subflows(&working_copy_graph, &HashMap::new()));
        assert!(validate_flow_graph(&working_copy_graph).is_ok());

        // Live execution with synthetic MKV (if ffmpeg + mkvpropedit are installed)
        let caps = helm_media::detect_capabilities().await;
        if caps.ffmpeg_version.is_none() || caps.mkvpropedit_version.is_none() {
            return;
        }

        let dir = std::env::temp_dir().join(format!("helm-flow-propedit-{}", Uuid::new_v4()));
        let cache = dir.join("cache");
        tokio::fs::create_dir_all(&cache).await.unwrap();
        let src_mkv = dir.join("sample.mkv");

        let status = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f", "lavfi", "-i", "testsrc=duration=1:size=160x120:rate=24",
                "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                "-metadata", "title=NOISY.RELEASE.TITLE",
                "-metadata:s:a:0", "language=eng",
                "-c:v", "libx264", "-preset", "ultrafast",
                "-c:a", "aac",
            ])
            .arg(&src_mkv)
            .output()
            .await
            .unwrap();
        assert!(status.status.success());

        let probe = helm_media::probe_file(&src_mkv).await.unwrap();
        let src_size = tokio::fs::metadata(&src_mkv).await.unwrap().len() as i64;
        let mut file = sample_file("h264", &src_mkv.to_string_lossy());
        file.relative_path = "sample.mkv".into();
        file.file_name = "sample.mkv".into();
        file.extension = "mkv".into();
        file.size_bytes = src_size;
        file.original_size_bytes = src_size;
        file.container = probe.container.clone();
        file.video_codec = probe.video_codec.clone();
        file.video_width = probe.video_width;
        file.video_height = probe.video_height;
        file.video_bit_depth = probe.video_bit_depth;
        file.hdr_format = probe.hdr_format.clone();
        file.audio_codecs = probe.audio_codecs.clone();
        file.subtitle_codecs = probe.subtitle_codecs.clone();
        file.duration_secs = probe.duration_secs;
        file.bitrate_bps = probe.bitrate_bps;
        file.probe_json = Some(probe.raw_json.clone());

        let lib = Library {
            id: "l1".into(),
            name: "Lib".into(),
            source_paths: vec![dir.to_string_lossy().to_string()],
            cache_dir: cache.to_string_lossy().to_string(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: false,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        // 1. Working copy mode edits a cache copy and leaves source untouched
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let out_wc = execute_flow_with_context(
            "job-wc",
            &working_copy_graph,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        match out_wc {
            FlowExecutionOutcome::Replace { cache_file, probe: new_probe, .. } => {
                assert_ne!(cache_file, src_mkv);
                assert!(!new_probe.raw_json.to_string().contains("NOISY.RELEASE.TITLE"));
                // Original source still has its title untouched!
                let orig_probe = helm_media::probe_file(&src_mkv).await.unwrap();
                assert!(orig_probe.raw_json.to_string().contains("NOISY.RELEASE.TITLE"));
                let _ = tokio::fs::remove_file(&cache_file).await;
            }
            other => panic!("Expected Replace in working_copy mode, got {other:?}"),
        }

        // 2. Direct in-place mode refused when allow_in_place_source_edits == false
        let in_place_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node(
                    "n2",
                    "mkvpropedit_edit",
                    json!({
                        "editMode": "in_place_source",
                        "segmentTitleMode": "delete",
                        "addTrackStatisticsTags": true
                    }),
                ),
            ],
            edges: vec![mk_edge("e1", "n1", "out", "n2")],
        };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let denied = execute_flow_with_context(
            "job-ip-denied",
            &in_place_graph,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext { allow_in_place_source_edits: false, ..Default::default() },
            ptx,
            ltx,
            crx,
        )
        .await;
        assert!(denied.is_err(), "in_place_source must be rejected when allow_in_place_source_edits is false");

        // 3. Direct in-place mode succeeds when allow_in_place_source_edits == true
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let out_ip = execute_flow_with_context(
            "job-ip-ok",
            &in_place_graph,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext { allow_in_place_source_edits: true, ..Default::default() },
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        match out_ip {
            FlowExecutionOutcome::InPlaceUpdated { probe: ip_probe, .. } => {
                assert!(!ip_probe.raw_json.to_string().contains("NOISY.RELEASE.TITLE"));
                // Source itself was updated directly with zero remux!
                let live_src = helm_media::probe_file(&src_mkv).await.unwrap();
                assert!(!live_src.raw_json.to_string().contains("NOISY.RELEASE.TITLE"));
            }
            other => panic!("Expected InPlaceUpdated, got {other:?}"),
        }

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn astra_review_regressions_subflow_isolation_in_place_guards_and_simulator() {
        // 1. Cross-subflow static guard rejects in_place_source -> stage_for_approval and retry loops
        let child_in_place = FlowGraph {
            nodes: vec![
                mk_node("c1", "input_file", json!({})),
                mk_node(
                    "c2",
                    "mkvpropedit_edit",
                    json!({"editMode": "in_place_source", "segmentTitleMode": "delete"}),
                ),
            ],
            edges: vec![mk_edge("ce1", "c1", "out", "c2")],
        };
        let parent_calls_then_stages = FlowGraph {
            nodes: vec![
                mk_node("p1", "input_file", json!({})),
                mk_node("p2", "sub_flow", json!({"flowId": "child-ip", "inputSource": "working"})),
                mk_node("p3", "stage_for_approval", json!({})),
            ],
            edges: vec![
                mk_edge("pe1", "p1", "out", "p2"),
                mk_edge("pe2", "p2", "done", "p3"),
            ],
        };
        let parent_retry_in_place = FlowGraph {
            nodes: vec![
                mk_node("r1", "input_file", json!({})),
                mk_node("r2", "retry_sub_flow", json!({"flowId": "child-ip", "maxAttempts": 2})),
            ],
            edges: vec![mk_edge("re1", "r1", "out", "r2")],
        };
        let mut all_flows = HashMap::new();
        all_flows.insert(
            "child-ip".to_string(),
            mk_flow_rec("child-ip", "Child In-Place", child_in_place),
        );
        assert!(
            validate_flow_references(None, &parent_calls_then_stages, &all_flows).is_err(),
            "parent calling in_place_source sub-flow then staging must be rejected"
        );
        assert!(
            validate_flow_references(None, &parent_retry_in_place, &all_flows).is_err(),
            "retry_sub_flow calling in_place_source sub-flow must be rejected"
        );

        // 2. Video bitrate check must NOT silently substitute total container bitrate
        let mut file_no_vbr = sample_file("hevc", "/media/no-vbr.mkv");
        file_no_vbr.extension = "mkv".into();
        file_no_vbr.file_name = "no-vbr.mkv".into();
        file_no_vbr.bitrate_bps = Some(25_000_000); // container total = 25 Mbps
        file_no_vbr.probe_json = Some(json!({
            "format": {"bit_rate": "25000000"},
            "chapters": [],
            "streams": [{
                "index": 0,
                "codec_type": "video",
                "codec_name": "hevc",
                "width": 1920,
                "height": 1080
            }]
        }));
        let vbr_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "check_video_properties", json!({"mode": "video_bitrate_gt", "threshold": 20.0})),
                mk_node("n3", "stop_skip", json!({"reason": "took true"})),
                mk_node("n4", "fail_flow", json!({"message": "took false"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "true", "n3"),
                mk_edge("e3", "n2", "false", "n4"),
            ],
        };
        let sim_vbr = simulate_flow(&vbr_graph, &file_no_vbr, "/tmp", &NodeCapabilities::default()).unwrap();
        assert_eq!(sim_vbr.final_outcome, "fail", "missing video BPS must NOT fall back to container bitrate");
        assert!(sim_vbr.warnings.iter().any(|w| w.contains("video stream bitrate metadata is missing")));

        // 3. Simulator predicts `in_place_updated` and warns on downstream checks after mkvpropedit
        let sim_ip_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node(
                    "n2",
                    "mkvpropedit_edit",
                    json!({"editMode": "in_place_source", "addTrackStatisticsTags": false, "deleteTrackStatisticsTags": true}),
                ),
                mk_node("n3", "check_bitrate", json!({"operator": "gt", "thresholdKbps": 1000})),
                mk_node("n4", "replace_original", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "success", "n3"),
                mk_edge("e3", "n3", "true", "n4"),
            ],
        };
        let sim_ip = simulate_flow(
            &sim_ip_graph,
            &file_no_vbr,
            "/tmp",
            &NodeCapabilities { mkvpropedit_version: Some("v82.0".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(sim_ip.final_outcome, "in_place_updated");
        assert!(
            sim_ip.warnings.iter().any(|w| w.contains("bitrate")),
            "downstream bitrate check after mkvpropedit must warn: {:?}",
            sim_ip.warnings
        );

        // Live MKVPropEdit tests: working-copy isolation on child rollback, Skip accounting, & source identity guard
        let caps = helm_media::detect_capabilities().await;
        if caps.ffmpeg_version.is_none() || caps.mkvpropedit_version.is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("helm-astra-propedit-{}", Uuid::new_v4()));
        let cache = dir.join("cache");
        tokio::fs::create_dir_all(&cache).await.unwrap();
        let src_mkv = dir.join("sample.mkv");

        let status = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f", "lavfi", "-i", "testsrc=duration=1:size=160x120:rate=24",
                "-metadata", "title=KEEP_PARENT_TITLE",
                "-c:v", "libx264", "-preset", "ultrafast",
            ])
            .arg(&src_mkv)
            .output()
            .await
            .unwrap();
        assert!(status.status.success());

        let probe = helm_media::probe_file(&src_mkv).await.unwrap();
        let (src_size, src_mtime) = snapshot_path_identity(&src_mkv).await.unwrap();
        let mut file = sample_file("h264", &src_mkv.to_string_lossy());
        file.relative_path = "sample.mkv".into();
        file.file_name = "sample.mkv".into();
        file.extension = "mkv".into();
        file.size_bytes = src_size;
        file.original_size_bytes = src_size;
        file.mtime_ms = src_mtime;
        file.probe_json = Some(probe.raw_json.clone());

        let lib = Library {
            id: "l1".into(),
            name: "Lib".into(),
            source_paths: vec![dir.to_string_lossy().to_string()],
            cache_dir: cache.to_string_lossy().to_string(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: false,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        // 4. Child sub-flow runs working_copy mkvpropedit on parent's cached MKV then skips ->
        //    parent's cached MKV must remain COMPLETELY UNTOUCHED!
        let child_strip_then_skip = FlowGraph {
            nodes: vec![
                mk_node("c1", "input_file", json!({})),
                mk_node(
                    "c2",
                    "mkvpropedit_edit",
                    json!({"editMode": "working_copy", "segmentTitleMode": "delete"}),
                ),
                mk_node("c3", "stop_skip", json!({"reason": "rollback child"})),
            ],
            edges: vec![
                mk_edge("ce1", "c1", "out", "c2"),
                mk_edge("ce2", "c2", "success", "c3"),
            ],
        };
        let parent_cached_then_sub = FlowGraph {
            nodes: vec![
                mk_node("p1", "input_file", json!({})),
                mk_node(
                    "p2",
                    "mkvpropedit_edit",
                    json!({"editMode": "working_copy", "segmentTitleMode": "keep", "addTrackStatisticsTags": true}),
                ),
                mk_node("p3", "sub_flow", json!({"flowId": "child-skip", "inputSource": "working"})),
                mk_node("p4", "replace_original", json!({})),
            ],
            edges: vec![
                mk_edge("pe1", "p1", "out", "p2"),
                mk_edge("pe2", "p2", "success", "p3"),
                mk_edge("pe3", "p3", "skipped", "p4"),
            ],
        };
        let mut sub_map = HashMap::new();
        sub_map.insert(
            "child-skip".to_string(),
            mk_flow_rec("child-skip", "Child Strip Skip", child_strip_then_skip),
        );
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let out_parent = execute_flow_with_context(
            "job-iso",
            &parent_cached_then_sub,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext {
                sub_flows: sub_map,
                ..Default::default()
            },
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        match out_parent {
            FlowExecutionOutcome::Replace { cache_file, probe: parent_probe, .. } => {
                assert!(
                    parent_probe.raw_json.to_string().contains("KEEP_PARENT_TITLE"),
                    "skipped child working_copy edit must NOT mutate parent's cached MKV!"
                );
                let _ = tokio::fs::remove_file(&cache_file).await;
            }
            other => panic!("Expected Replace with intact parent cache file, got {other:?}"),
        }

        // 5. Source identity mismatch refuses direct in-place edit
        let ip_then_skip = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node(
                    "n2",
                    "mkvpropedit_edit",
                    json!({"editMode": "in_place_source", "segmentTitleMode": "delete"}),
                ),
                mk_node("n3", "stop_skip", json!({"reason": "done after in-place"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "success", "n3"),
            ],
        };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let stale_err = execute_flow_with_context(
            "job-stale-id",
            &ip_then_skip,
            &file,
            &lib,
            src_size,
            &caps,
            &FlowRuntimeContext {
                allow_in_place_source_edits: true,
                expected_source_identity: Some((src_size + 999, src_mtime)),
                ..Default::default()
            },
            ptx,
            ltx,
            crx,
        )
        .await;
        assert!(stale_err.is_err(), "mismatched source identity must abort direct in-place edit");
        let still_orig = helm_media::probe_file(&src_mkv).await.unwrap();
        assert!(still_orig.raw_json.to_string().contains("KEEP_PARENT_TITLE"));

        // Adding a link after the job snapshot leaves the expected identity unchanged.
        let alias = dir.join("alias.mkv");
        tokio::fs::hard_link(&src_mkv, &alias).await.unwrap();
        let original = tokio::fs::read(&alias).await.unwrap();
        let protected = Library { skip_hardlinks: true, ..lib.clone() };
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let blocked = execute_flow_with_context(
            "job-linked-source",
            &ip_then_skip,
            &file,
            &protected,
            src_size,
            &caps,
            &FlowRuntimeContext {
                allow_in_place_source_edits: true,
                expected_source_identity: Some((src_size, src_mtime)),
                ..Default::default()
            },
            ptx,
            ltx,
            crx,
        ).await.unwrap_err();
        assert!(blocked.to_string().contains("hardlinks"), "{blocked}");
        assert_eq!(tokio::fs::read(&alias).await.unwrap(), original);
        tokio::fs::remove_file(alias).await.unwrap();

        // 6. in_place_source -> stop_skip surfaces `in_place_mutation` for DB reconciliation
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let skip_with_mut = execute_flow_with_context(
            "job-ip-skip",
            &ip_then_skip,
            &file,
            &protected,
            src_size,
            &caps,
            &FlowRuntimeContext {
                allow_in_place_source_edits: true,
                expected_source_identity: Some((src_size, src_mtime)),
                ..Default::default()
            },
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        match skip_with_mut {
            FlowExecutionOutcome::Skip { in_place_mutation, .. } => {
                let m = in_place_mutation.expect("Skip after in-place edit must carry mutation metadata");
                let p = m.probe.expect("verified post-edit probe must be attached");
                assert!(!p.raw_json.to_string().contains("KEEP_PARENT_TITLE"));
            }
            other => panic!("Expected Skip carrying in_place_mutation, got {other:?}"),
        }

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn variables_templating_and_on_flow_error_recovery() {
        let dir = std::env::temp_dir().join(format!("helm-gap12-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let src = dir.join("clip.mkv");
        tokio::fs::write(&src, b"dummy").await.unwrap();

        let file = MediaFile {
            id: "f-var".into(),
            library_id: "lib-var".into(),
            abs_path: src.to_string_lossy().into_owned(),
            relative_path: "clip.mkv".into(),
            file_name: "clip.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 5,
            original_size_bytes: 5,
            mtime_ms: 0,
            status: helm_core::FileStatus::Queued,
            health_status: helm_core::HealthStatus::Unscanned,
            container: Some("matroska".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            audio_languages: vec!["eng".into()],
            max_audio_channels: Some(2),
            has_closed_captions: false,
            subtitle_codecs: vec![],
            duration_secs: Some(10.0),
            bitrate_bps: Some(1000),
            probe_json: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_at: None,
            staged_reviewed_at: None,
            staged_quality_metrics: None,
            output_path: None,
            quarantined_path: None,
            quarantined_at: None,
            quarantine_reason: None,
            intake: None,
            queue_priority: 0,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        let mut lib_vars = BTreeMap::new();
        lib_vars.insert("tier".into(), "library-override".into());
        let mut global_vars = BTreeMap::new();
        global_vars.insert("tier".into(), "global-default".into());
        global_vars.insert("hook".into(), "https://example.invalid/err".into());

        let lib = Library {
            id: "lib-var".into(),
            name: "Movies".into(),
            source_paths: vec![dir.to_string_lossy().into_owned()],
            cache_dir: dir.to_string_lossy().into_owned(),
            output_dir: None,
            container_filter: helm_core::default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 1,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: helm_core::StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: helm_core::default_schedule(),
            health_check_mode: HealthCheckMode::Off,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: lib_vars.clone(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        // Main graph: input -> set_variable -> check_variable (matches lib override) -> fail_flow
        // On Flow Error: on_flow_error -> http_webhook (uses {{global.hook}} & {{error.message}}) -> stop_skip
        let graph = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node("sv", "set_variable", json!({"key": "label", "value": "{{file.stem}}-{{var.tier}}"})),
                mk_node("cv", "check_variable", json!({"key": "label", "operator": "equals", "value": "clip-library-override"})),
                mk_node("ff", "fail_flow", json!({"message": "boom-{{var.label}}"})),
                mk_node("err", "on_flow_error", json!({"resetWorkingFile": true})),
                mk_node("wh", "http_webhook", json!({"url": "{{global.hook}}", "eventName": "err:{{error.message}}"})),
                mk_node("sk", "stop_skip", json!({"reason": "recovered:{{error.message}}"})),
            ],
            edges: vec![
                mk_edge("e1", "in", "out", "sv"),
                mk_edge("e2", "sv", "out", "cv"),
                mk_edge("e3", "cv", "true", "ff"),
                mk_edge("e4", "err", "out", "wh"),
                mk_edge("e5", "wh", "out", "sk"),
            ],
        };

        // Dry-run simulation must follow check_variable -> fail_flow -> on_flow_error -> stop_skip
        let sim = simulate_flow_with_variables(
            &graph,
            &file,
            &lib.id,
            &lib.name,
            &lib.cache_dir,
            &NodeCapabilities::default(),
            &HashMap::new(),
            &lib_vars,
            &global_vars,
        )
        .unwrap();
        assert_eq!(sim.final_outcome, "skip");
        assert!(sim.visited_steps.iter().any(|s| s.block_type == "on_flow_error"));
        assert!(sim
            .visited_steps
            .last()
            .unwrap()
            .summary
            .contains("recovered:boom-clip-library-override"));

        // Live execution must trigger On Flow Error, collect templated webhook, and recover via stop_skip
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx_tx, crx) = watch::channel(false);
        let out = execute_flow_with_context(
            "job-gap12",
            &graph,
            &file,
            &lib,
            5,
            &NodeCapabilities::default(),
            &FlowRuntimeContext {
                global_variables: global_vars,
                ..Default::default()
            },
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        match out {
            FlowExecutionOutcome::Skip {
                reason,
                post_webhooks,
                ..
            } => {
                assert_eq!(reason, "recovered:boom-clip-library-override");
                assert_eq!(post_webhooks.len(), 1);
                assert_eq!(post_webhooks[0].url, "https://example.invalid/err");
                assert_eq!(
                    post_webhooks[0].event_name,
                    "err:boom-clip-library-override"
                );
            }
            other => panic!("Expected Skip after On Flow Error recovery, got {other:?}"),
        }

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn ffmpeg_loudnorm_auto_crop_and_live_size_guard_end_to_end() {
        let dir = std::env::temp_dir().join(format!("helm-gap15-{}", Uuid::new_v4()));
        let cache = dir.join("cache");
        tokio::fs::create_dir_all(&cache).await.unwrap();
        let src = dir.join("letterboxed.mkv");

        // Generate a 2-second 320x240 video with 40px top/bottom black bars (active 320x160 bright bar) + quiet sine audio.
        let gen = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x160:rate=24:duration=2,pad=320:240:0:40:black",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2,volume=-20dB",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "28",
                "-c:a",
                "aac",
                "-b:a",
                "96k",
                src.to_str().unwrap(),
            ])
            .status()
            .await
            .expect("ffmpeg must be available in test environment");
        assert!(gen.success(), "synthetic letterboxed clip generation failed");

        let probed = probe_file(&src).await.unwrap();
        assert_eq!(probed.video_width, Some(320));
        assert_eq!(probed.video_height, Some(240));
        let src_meta = tokio::fs::metadata(&src).await.unwrap();

        let file = MediaFile {
            id: "f-gap15".into(),
            library_id: "lib-gap15".into(),
            abs_path: src.to_string_lossy().to_string(),
            relative_path: "letterboxed.mkv".into(),
            file_name: "letterboxed.mkv".into(),
            extension: "mkv".into(),
            size_bytes: src_meta.len() as i64,
            original_size_bytes: src_meta.len() as i64,
            mtime_ms: 0,
            status: helm_core::FileStatus::Queued,
            health_status: helm_core::HealthStatus::Unscanned,
            container: Some("matroska".into()),
            video_codec: probed.video_codec.clone(),
            video_width: probed.video_width,
            video_height: probed.video_height,
            video_bit_depth: probed.video_bit_depth,
            hdr_format: probed.hdr_format.clone(),
            audio_codecs: probed.audio_codecs.clone(),
            audio_languages: vec!["und".into()],
            max_audio_channels: Some(1),
            has_closed_captions: false,
            subtitle_codecs: probed.subtitle_codecs.clone(),
            duration_secs: probed.duration_secs,
            bitrate_bps: probed.bitrate_bps,
            probe_json: Some(probed.raw_json.clone()),
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_at: None,
            staged_reviewed_at: None,
            staged_quality_metrics: None,
            output_path: None,
            quarantined_path: None,
            quarantined_at: None,
            quarantine_reason: None,
            intake: None,
            queue_priority: 0,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let lib = Library {
            id: "lib-gap15".into(),
            name: "Gap15".into(),
            source_paths: vec![dir.to_string_lossy().to_string()],
            cache_dir: cache.to_string_lossy().to_string(),
            output_dir: None,
            container_filter: helm_core::default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 1,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: helm_core::StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: helm_core::default_schedule(),
            health_check_mode: HealthCheckMode::Off,
            health_check_gpu: false,
            health_check_policy: None,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let caps = NodeCapabilities {
            ffmpeg_version: Some("6.0".into()),
            ffprobe_version: Some("6.0".into()),
            ..Default::default()
        };

        // 1. Flow with auto-crop + 2-pass loudnorm (while audio_mode remains default 'copy')
        let graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "h264", "quality": 26, "preset": "ultrafast", "maxHeight": 0})),
                mk_node("n4", "ffmpeg_auto_crop", json!({"limit": 24, "minCropPx": 16, "sampleCount": 3})),
                mk_node("n5", "ffmpeg_loudnorm", json!({"targetI": -16.0, "targetTp": -1.5, "targetLra": 11.0, "dualPass": true, "fallbackAudioMode": "aac_stereo"})),
                mk_node("n6", "ffmpeg_execute", json!({"durationTolerancePct": 15.0})),
                mk_node("n7", "replace_original", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
                mk_edge("e5", "n5", "out", "n6"),
                mk_edge("e6", "n6", "success", "n7"),
            ],
        };

        let sim = simulate_flow(&graph, &file, &lib.cache_dir, &caps).unwrap();
        assert_eq!(sim.final_outcome, "replace");
        let exec_cmd = sim
            .visited_steps
            .iter()
            .find(|s| s.block_type == "ffmpeg_execute")
            .and_then(|s| s.command_preview.clone())
            .expect("ffmpeg_execute preview");
        assert!(exec_cmd.contains("loudnorm=I=-16.0"), "expected loudnorm filter in preview: {exec_cmd}");
        assert!(exec_cmd.contains("-c:a aac"), "expected copy->aac fallback in preview: {exec_cmd}");

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, mut lrx) = mpsc::unbounded_channel();
        let (_cancel_tx, crx) = watch::channel(false);
        let outcome = execute_flow_with_context(
            "job-gap15-crop-loudnorm",
            &graph,
            &file,
            &lib,
            5,
            &caps,
            &FlowRuntimeContext::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        let mut logs = Vec::new();
        while let Ok(line) = lrx.try_recv() {
            logs.push(line);
        }
        let log_blob = logs.join("\n");
        assert!(log_blob.contains("[helm:crop] Detected black-bar crop"), "logs: {log_blob}");
        assert!(log_blob.contains("[helm:loudnorm] Measured I="), "logs: {log_blob}");

        match outcome {
            FlowExecutionOutcome::Replace { cache_file, probe: verified_probe, .. } => {
                assert_eq!(verified_probe.video_width, Some(320));
                assert_eq!(
                    verified_probe.video_height,
                    Some(160),
                    "40px top/bottom bars must be cropped from 240p down to 160p"
                );
                assert!(
                    verified_probe.audio_codecs.iter().any(|c| c == "aac"),
                    "loudnorm must re-encode audio to aac: {:?}",
                    verified_probe.audio_codecs
                );
                let _ = tokio::fs::remove_file(&cache_file).await;
            }
            other => panic!("Expected Replace outcome, got {other:?}"),
        }

        // 2. Live output-size guard: force an intentionally larger CRF 10 encode with maxRatioPct=15%
        let guard_graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv", "hwAccel": "cpu"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "h264", "quality": 8, "preset": "ultrafast", "maxHeight": 0})),
                mk_node("n4", "ffmpeg_live_size_guard", json!({"maxRatioPct": 15.0, "minProgressPct": 10.0})),
                mk_node("n5", "ffmpeg_execute", json!({"durationTolerancePct": 15.0})),
                mk_node("n6", "replace_original", json!({})),
                mk_node("n7", "stop_skip", json!({"reason": "aborted_by_live_size_guard"})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
                mk_edge("e5", "n5", "success", "n6"),
                mk_edge("e6", "n5", "error", "n7"),
            ],
        };
        let (ptx2, _prx2) = mpsc::unbounded_channel();
        let (ltx2, mut lrx2) = mpsc::unbounded_channel();
        let (_cancel_tx2, crx2) = watch::channel(false);
        let guard_out = execute_flow_with_context(
            "job-gap15-guard",
            &guard_graph,
            &file,
            &lib,
            5,
            &caps,
            &FlowRuntimeContext::default(),
            ptx2,
            ltx2,
            crx2,
        )
        .await
        .unwrap();
        let mut guard_logs = Vec::new();
        while let Ok(line) = lrx2.try_recv() {
            guard_logs.push(line);
        }
        let guard_log_blob = guard_logs.join("\n");
        assert!(
            guard_log_blob.contains("Live output-size limit exceeded"),
            "expected live size guard trigger in logs: {guard_log_blob}"
        );
        match guard_out {
            FlowExecutionOutcome::Skip { reason, .. } => {
                assert_eq!(reason, "aborted_by_live_size_guard");
            }
            other => panic!("Expected Skip via error port on live size guard trip, got {other:?}"),
        }

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[test]
    fn astra_regressions_custom_args_injection_and_handoff_builder_validation() {
        // Astra #6: Spaces in interpolated filenames stay inside one token; flag injection is blocked
        let tokens = render_custom_ffmpeg_args("-metadata title={{file.stem}} -g 240", |tok| {
            tok.replace("{{file.stem}}", "My Movie (2026) -x -f rawvideo /tmp/pwn")
        })
        .unwrap();
        assert_eq!(
            tokens,
            vec![
                "-metadata",
                "title=My Movie (2026) -x -f rawvideo /tmp/pwn",
                "-g",
                "240"
            ]
        );
        assert!(
            render_custom_ffmpeg_args("-metadata {{var.evil}}", |tok| {
                tok.replace("{{var.evil}}", "-y")
            })
            .is_err(),
            "Interpolated variable must not introduce a new FFmpeg flag"
        );
        assert!(
            render_custom_ffmpeg_args("-i /etc/passwd", |tok| tok.to_string()).is_err(),
            "Custom output args must reject -i"
        );

        // Astra #14: require_node_tag inside an unfinished FFmpeg builder must fail validation
        let invalid_handoff = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"container": "mkv"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "hevc", "quality": 22})),
                mk_node("n4", "require_node_tag", json!({"tags": "gpu"})),
                mk_node("n5", "ffmpeg_execute", json!({})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
            ],
        };
        assert!(
            validate_flow_graph(&invalid_handoff).is_err(),
            "require_node_tag between ffmpeg_begin and ffmpeg_execute must fail graph validation"
        );
    }

    #[test]
    fn leg_scoped_gpu_and_tool_checks_stop_at_unmatched_require_node_tag_and_start_at_resume() {
        use crate::catalog::{flow_node_has_required_tools_for_node, flow_uses_gpu_for_node};

        // Flow: input -> ffmpeg_begin(nvenc) -> ffmpeg_execute -> require_node_tag(vmaf-cpu) -> measure_quality(vmaf)
        let graph = FlowGraph {
            nodes: vec![
                mk_node("n1", "input_file", json!({})),
                mk_node("n2", "ffmpeg_begin", json!({"hwAccel": "nvenc", "container": "mkv"})),
                mk_node("n3", "ffmpeg_video", json!({"codec": "hevc"})),
                mk_node("n4", "ffmpeg_execute", json!({})),
                mk_node("n5", "require_node_tag", json!({"tags": "vmaf-cpu"})),
                mk_node("n6", "measure_quality", json!({"vmafNeg": true, "cambi": false})),
            ],
            edges: vec![
                mk_edge("e1", "n1", "out", "n2"),
                mk_edge("e2", "n2", "out", "n3"),
                mk_edge("e3", "n3", "out", "n4"),
                mk_edge("e4", "n4", "out", "n5"),
                mk_edge("e5", "n5", "out", "n6"),
            ],
        };
        let empty_subs = HashMap::new();

        // Leg 1 GPU node: has ffmpeg + ffprobe + nvenc, NO vmaf, tags=["gpu"]
        let gpu_caps = NodeCapabilities {
            ffmpeg_version: Some("7.0".into()),
            ffprobe_version: Some("7.0".into()),
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };
        assert!(
            flow_node_has_required_tools_for_node(
                &graph,
                &empty_subs,
                &gpu_caps,
                &["gpu".into()],
                false,
                None,
            ),
            "Leg 1 GPU node must NOT be blocked by downstream VMAF block past require_node_tag(vmaf-cpu)"
        );
        assert!(
            flow_uses_gpu_for_node(&graph, &empty_subs, &gpu_caps, &["gpu".into()], false, None),
            "Leg 1 GPU node must detect NVENC encode before handoff"
        );

        // Leg 2 CPU-VMAF node: has ffmpeg + ffprobe + vmaf, NO GPU encoders, tags=["vmaf-cpu"]
        let cpu_vmaf_caps = NodeCapabilities {
            ffmpeg_version: Some("7.0".into()),
            ffprobe_version: Some("7.0".into()),
            vmaf_version: Some("3.0".into()),
            hw_encoders: vec![],
            ..Default::default()
        };
        assert!(
            flow_node_has_required_tools_for_node(
                &graph,
                &empty_subs,
                &cpu_vmaf_caps,
                &["vmaf-cpu".into()],
                false,
                Some("n5"),
            ),
            "Resumed VMAF leg must pass tool checks on CPU-VMAF node"
        );
        assert!(
            !flow_uses_gpu_for_node(
                &graph,
                &empty_subs,
                &cpu_vmaf_caps,
                &["vmaf-cpu".into()],
                false,
                Some("n5"),
            ),
            "Resumed VMAF leg must NOT inherit GPU slot requirement from upstream leg 1"
        );
        // Even if the resumed node DOES have a GPU, leg 2 itself has no GPU blocks -> uses_gpu == false!
        let both_caps = NodeCapabilities {
            ffmpeg_version: Some("7.0".into()),
            ffprobe_version: Some("7.0".into()),
            vmaf_version: Some("3.0".into()),
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };
        assert!(
            !flow_uses_gpu_for_node(
                &graph,
                &empty_subs,
                &both_caps,
                &["vmaf-cpu".into()],
                false,
                Some("n5"),
            ),
            "Resumed CPU leg must not consume a GPU slot even on a GPU-capable node"
        );
    }

    #[tokio::test]
    async fn live_web_request_404_routes_to_alternate_output() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing",
                )
                .await;
        });

        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("clip.mkv");
        std::fs::write(&src, b"dummy").unwrap();
        let file = sample_file("h264", &src.to_string_lossy());
        let lib = Library {
            health_check_policy: None,
            id: "lib-web".into(),
            name: "Web".into(),
            source_paths: vec![tmp.path().to_string_lossy().into_owned()],
            cache_dir: tmp.path().to_string_lossy().into_owned(),
            output_dir: None,
            container_filter: helm_core::default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 3600,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 1,
            paused: false,
            staging_mode: false,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: helm_core::StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: helm_core::default_schedule(),
            health_check_mode: HealthCheckMode::Off,
            health_check_gpu: false,
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        let graph = FlowGraph {
            nodes: vec![
                mk_node("in", "input_file", json!({})),
                mk_node(
                    "req",
                    "web_request",
                    json!({
                        "method": "GET",
                        "url": format!("http://{addr}/not-here"),
                        "expectedStatus": "200-299",
                        "saveStatusVar": "http_code"
                    }),
                ),
                mk_node(
                    "wh_ok",
                    "http_webhook",
                    json!({"url": "http://127.0.0.1:1/ok", "eventName": "matched"}),
                ),
                mk_node(
                    "wh_alt",
                    "http_webhook",
                    json!({"url": "http://127.0.0.1:1/alt", "eventName": "alt:{{var.http_code}}"}),
                ),
                mk_node("done", "stop_skip", json!({"reason": "handled-alt"})),
            ],
            edges: vec![
                mk_edge("e1", "in", "out", "req"),
                mk_edge("e2", "req", "success", "wh_ok"),
                mk_edge("e3", "req", "alternate", "wh_alt"),
                mk_edge("e4", "wh_alt", "out", "done"),
            ],
        };

        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let outcome = execute_flow_with_context(
            "job-web-404",
            &graph,
            &file,
            &lib,
            5,
            &NodeCapabilities::default(),
            &FlowRuntimeContext::default(),
            ptx,
            ltx,
            crx,
        )
        .await
        .unwrap();
        srv.await.unwrap();

        match outcome {
            FlowExecutionOutcome::Skip {
                reason,
                post_webhooks,
                ..
            } => {
                assert_eq!(reason, "handled-alt");
                assert_eq!(post_webhooks.len(), 1);
                assert_eq!(post_webhooks[0].event_name, "alt:404");
            }
            other => panic!("Expected Skip via alternate branch, got {other:?}"),
        }
    }
}
