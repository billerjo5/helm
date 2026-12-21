use std::path::Path;
use std::time::SystemTime;

use anyhow::{anyhow, Result};
use helm_core::{FlowNode, MediaFile};
use helm_media::{
    normalize_audio_codec, normalize_language_code, parse_language_list, TrackInventory,
};
use regex::RegexBuilder;
use serde_json::Value;

use crate::engine::{cfg_bool, cfg_f64, cfg_str};

pub(crate) fn normalize_video_or_audio_codec(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "h265" | "hevc" | "x265" => "hevc".to_string(),
        "h264" | "avc" | "x264" => "h264".to_string(),
        "av01" | "av1" => "av1".to_string(),
        "vp09" | "vp9" => "vp9".to_string(),
        "dca" | "dts" => "dts".to_string(),
        "ac-3" | "ac3" => "ac3".to_string(),
        "ec-3" | "eac3" => "eac3".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn real_video_streams<'a>(raw_json: Option<&'a Value>) -> Vec<&'a Value> {
    let Some(streams) = raw_json
        .and_then(|v| v.get("streams"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    streams
        .iter()
        .filter(|s| {
            s.get("codec_type").and_then(|v| v.as_str()) == Some("video")
                && s.get("disposition")
                    .and_then(|d| d.get("attached_pic"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
                    != 1
        })
        .collect()
}

pub(crate) fn stream_bit_depth(stream: &Value) -> Option<i64> {
    if let Some(raw) = stream.get("bits_per_raw_sample").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    }) {
        if raw > 0 {
            return Some(raw);
        }
    }
    if let Some(pix) = stream.get("pix_fmt").and_then(|v| v.as_str()) {
        let lower = pix.to_ascii_lowercase();
        if lower.contains("16") {
            return Some(16);
        }
        if lower.contains("12") {
            return Some(12);
        }
        if lower.contains("10") || lower.contains("p010") {
            return Some(10);
        }
        if !lower.is_empty() {
            return Some(8);
        }
    }
    if let Some(profile) = stream.get("profile").and_then(|v| v.as_str()) {
        let lower = profile.to_ascii_lowercase();
        if lower.contains("10") {
            return Some(10);
        }
    }
    None
}

pub(crate) fn stream_bitrate_bps(stream: &Value) -> Option<i64> {
    if let Some(br) = stream.get("bit_rate").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    }) {
        if br > 0 {
            return Some(br);
        }
    }
    if let Some(tags) = stream.get("tags").and_then(|v| v.as_object()) {
        for (k, v) in tags {
            let kl = k.to_ascii_lowercase();
            if kl == "bps" || kl.starts_with("bps-") || kl == "bit_rate" {
                if let Some(br) = v
                    .as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                {
                    if br > 0 {
                        return Some(br);
                    }
                }
            }
        }
    }
    None
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct StreamHdrFlags {
    pub has_dolby_vision: bool,
    pub dv_profile: Option<u8>,
    pub has_hdr10_plus: bool,
    pub has_hdr10: bool,
    pub has_hlg: bool,
    pub bit_depth: i64,
}

impl StreamHdrFlags {
    pub fn is_any_hdr(self) -> bool {
        self.has_dolby_vision || self.has_hdr10_plus || self.has_hdr10 || self.has_hlg
    }

    pub fn is_dynamic_hdr(self) -> bool {
        self.has_dolby_vision || self.has_hdr10_plus
    }
}

pub(crate) fn inspect_stream_hdr(stream: &Value) -> StreamHdrFlags {
    let mut flags = StreamHdrFlags {
        bit_depth: stream_bit_depth(stream).unwrap_or(8),
        ..Default::default()
    };

    let transfer = stream
        .get("color_transfer")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if transfer == "smpte2084" {
        flags.has_hdr10 = true;
    } else if transfer == "arib-std-b67" {
        flags.has_hlg = true;
    }

    if let Some(side_list) = stream.get("side_data_list").and_then(|v| v.as_array()) {
        for sd in side_list {
            let sd_type = sd
                .get("side_data_type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if sd_type.contains("dovi") || sd_type.contains("dolby vision") {
                flags.has_dolby_vision = true;
                if let Some(p) = sd.get("dv_profile").and_then(|v| v.as_u64()) {
                    flags.dv_profile = Some(p as u8);
                }
            } else if sd_type.contains("hdr10+")
                || sd_type.contains("2094-40")
                || sd_type.contains("dynamic hdr")
            {
                flags.has_hdr10_plus = true;
                flags.has_hdr10 = true;
            }
        }
    }

    if let Some(tag) = stream.get("codec_tag_string").and_then(|v| v.as_str()) {
        let lower = tag.to_ascii_lowercase();
        if matches!(lower.as_str(), "dvhe" | "dvh1" | "dvav" | "dva1") {
            flags.has_dolby_vision = true;
        }
    }

    flags
}

/// Classify a video frame size into a named resolution class, distinguishing UHD (3840x2160)
/// from DCI 4K (4096x2160) and 8K UHD from DCI 8K.
pub(crate) fn classify_resolution(width: Option<i64>, height: Option<i64>) -> &'static str {
    let w = width.unwrap_or(0);
    let h = height.unwrap_or(0);
    if w <= 0 && h <= 0 {
        return "Other";
    }
    if w >= 8000 || (w >= 7900 && h >= 4000) {
        return "DCI8K";
    }
    if w >= 7200 || h >= 4300 {
        return "8KUHD";
    }
    if w >= 4000 && w < 7200 && h >= 1700 {
        return "DCI4K";
    }
    if w >= 3600 || h >= 2000 {
        return "4KUHD";
    }
    if w >= 2400 || h >= 1350 {
        return "1440p";
    }
    if w >= 1800 || h >= 1000 {
        return "1080p";
    }
    if w >= 1200 || h >= 680 {
        return "720p";
    }
    if h >= 540 || (w >= 700 && h >= 520) {
        return "576p";
    }
    if h >= 400 || w >= 600 {
        return "480p";
    }
    "Other"
}

pub(crate) fn normalize_resolution_class(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    match clean.as_str() {
        "480p" | "sd" => "480p".to_string(),
        "576p" => "576p".to_string(),
        "720p" | "hd" => "720p".to_string(),
        "1080p" | "fhd" | "fullhd" => "1080p".to_string(),
        "1440p" | "2k" | "qhd" => "1440p".to_string(),
        "4k" | "4kuhd" | "uhd" | "2160p" => "4KUHD".to_string(),
        "dci4k" | "4kdci" | "cinema4k" => "DCI4K".to_string(),
        "8k" | "8kuhd" | "4320p" => "8KUHD".to_string(),
        "dci8k" | "8kdci" => "DCI8K".to_string(),
        "other" => "Other".to_string(),
        _ => raw.trim().to_string(),
    }
}

/// Evaluate `check_video_codec` across ALL real video streams (or primary only if configured).
pub(crate) fn eval_check_video_codec(
    node: &FlowNode,
    primary_codec: Option<&str>,
    raw_json: Option<&Value>,
) -> (&'static str, String) {
    let list: Vec<String> = cfg_str(node, "codecs", "hevc, av1")
        .split(',')
        .map(normalize_video_or_audio_codec)
        .filter(|s| !s.is_empty())
        .collect();
    let scope = cfg_str(node, "streamScope", "any")
        .trim()
        .to_ascii_lowercase();

    let mut codecs: Vec<String> = if scope == "primary" {
        primary_codec
            .map(|c| vec![normalize_video_or_audio_codec(c)])
            .unwrap_or_default()
    } else {
        let streams = real_video_streams(raw_json);
        if streams.is_empty() {
            primary_codec
                .map(|c| vec![normalize_video_or_audio_codec(c)])
                .unwrap_or_default()
        } else {
            streams
                .into_iter()
                .filter_map(|s| s.get("codec_name").and_then(|v| v.as_str()))
                .map(normalize_video_or_audio_codec)
                .collect()
        }
    };
    if codecs.is_empty() {
        codecs.push("unknown".to_string());
    }

    let matched = if scope == "all" {
        !codecs.is_empty() && codecs.iter().all(|c| list.iter().any(|t| t == c))
    } else {
        codecs.iter().any(|c| list.iter().any(|t| t == c))
    };

    (
        if matched { "match" } else { "other" },
        format!(
            "Video codecs [{}] ({scope}) {} [{}]",
            codecs.join(", "),
            if matched { "matched" } else { "did not match" },
            list.join(", ")
        ),
    )
}

/// Evaluate `check_resolution` supporting height threshold, width threshold, and named resolution classes.
pub(crate) fn eval_check_resolution(
    node: &FlowNode,
    video_width: Option<i64>,
    video_height: Option<i64>,
) -> (&'static str, String) {
    let mode = cfg_str(node, "mode", "height_threshold")
        .trim()
        .to_ascii_lowercase();
    if mode == "resolution_class" {
        let actual_class = classify_resolution(video_width, video_height);
        let wanted: Vec<String> = cfg_str(node, "resolutionClasses", "4KUHD")
            .split(',')
            .map(normalize_resolution_class)
            .filter(|s| !s.is_empty())
            .collect();
        let ok = wanted.iter().any(|w| w.eq_ignore_ascii_case(actual_class));
        return (
            if ok { "true" } else { "false" },
            format!(
                "Resolution {}x{} classified as '{}' in [{}] -> {ok}",
                video_width.unwrap_or(0),
                video_height.unwrap_or(0),
                actual_class,
                wanted.join(", ")
            ),
        );
    }
    if mode == "width_threshold" {
        let op = cfg_str(node, "operator", "gte");
        let threshold = cfg_f64(node, "width", cfg_f64(node, "height", 1920.0)) as i64;
        let actual = video_width.unwrap_or(0);
        let ok = match op {
            "gt" => actual > threshold,
            "lte" => actual <= threshold,
            "lt" => actual < threshold,
            "eq" => actual == threshold,
            _ => actual >= threshold,
        };
        return (
            if ok { "true" } else { "false" },
            format!("Video width {actual}px {op} {threshold}px -> {ok}"),
        );
    }

    let op = cfg_str(node, "operator", "gte");
    let threshold = cfg_f64(node, "height", 1080.0) as i64;
    let actual = video_height.unwrap_or(0);
    let ok = match op {
        "gt" => actual > threshold,
        "lte" => actual <= threshold,
        "lt" => actual < threshold,
        "eq" => actual == threshold,
        _ => actual >= threshold,
    };
    (
        if ok { "true" } else { "false" },
        format!("Video height {actual}px {op} {threshold}px -> {ok}"),
    )
}

/// Evaluate `check_hdr` across all real video streams so secondary HDR or 10-bit video tracks are detected.
pub(crate) fn eval_check_hdr(
    node: &FlowNode,
    fallback_hdr_format: Option<&str>,
    fallback_bit_depth: Option<i64>,
    raw_json: Option<&Value>,
) -> (&'static str, String) {
    let mode = cfg_str(node, "mode", "any_hdr");
    let streams = real_video_streams(raw_json);

    let per_stream: Vec<StreamHdrFlags> = if !streams.is_empty() {
        streams.into_iter().map(inspect_stream_hdr).collect()
    } else {
        let mut f = StreamHdrFlags {
            bit_depth: fallback_bit_depth.unwrap_or(8),
            ..Default::default()
        };
        if let Some(hdr) = fallback_hdr_format {
            let lower = hdr.to_ascii_lowercase();
            if lower.contains("dolby") {
                f.has_dolby_vision = true;
            }
            if lower.contains("hdr10+") {
                f.has_hdr10_plus = true;
                f.has_hdr10 = true;
            } else if lower.contains("hdr10") {
                f.has_hdr10 = true;
            } else if lower.contains("hlg") {
                f.has_hlg = true;
            }
        }
        vec![f]
    };

    let max_depth = per_stream
        .iter()
        .map(|s| s.bit_depth)
        .max()
        .unwrap_or(fallback_bit_depth.unwrap_or(8));

    let ok = match mode {
        "dolby_vision" => per_stream.iter().any(|s| s.has_dolby_vision),
        "dv_profile_5" => per_stream
            .iter()
            .any(|s| s.has_dolby_vision && s.dv_profile == Some(5)),
        "dv_profile_7" => per_stream
            .iter()
            .any(|s| s.has_dolby_vision && s.dv_profile == Some(7)),
        "dv_profile_8" => per_stream
            .iter()
            .any(|s| s.has_dolby_vision && s.dv_profile == Some(8)),
        "hdr10_plus" => per_stream.iter().any(|s| s.has_hdr10_plus),
        "hdr10" => per_stream.iter().any(|s| s.has_hdr10),
        "hlg" => per_stream.iter().any(|s| s.has_hlg),
        "dv_or_hdr10_plus" => per_stream.iter().any(|s| s.is_dynamic_hdr()),
        "10bit_plus" => max_depth >= 10,
        "sdr" => !per_stream.iter().any(|s| s.is_any_hdr()),
        _ => per_stream.iter().any(|s| s.is_any_hdr()),
    };

    let dv_note = per_stream
        .iter()
        .find_map(|s| s.dv_profile)
        .map(|p| format!(" DV-P{p}"))
        .unwrap_or_default();
    let plus_note = if per_stream.iter().any(|s| s.has_hdr10_plus) {
        " HDR10+"
    } else {
        ""
    };
    (
        if ok { "true" } else { "false" },
        format!(
            "HDR={:?}{dv_note}{plus_note}, maxBitDepth={max_depth} across {} video stream(s) vs mode '{mode}' -> {ok}",
            fallback_hdr_format.unwrap_or("SDR"),
            per_stream.len()
        ),
    )
}

/// Evaluate `check_audio_codec` with optional per-track bitrate range, exact channel count,
/// language filter, and `any` / `all` stream matching on the SAME audio stream.
pub(crate) fn eval_check_audio_codec(
    node: &FlowNode,
    inv: &TrackInventory,
    fallback_audio_codecs: &[String],
) -> (&'static str, String) {
    let codecs_raw = cfg_str(node, "codecs", "dts, truehd");
    let codecs: Vec<String> = codecs_raw
        .split(',')
        .map(|s| normalize_audio_codec(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let min_kbps = cfg_f64(node, "minBitrateKbps", 0.0).max(0.0);
    let max_kbps = cfg_f64(node, "maxBitrateKbps", 0.0).max(0.0);
    let exact_channels = cfg_f64(node, "exactChannels", 0.0).max(0.0) as i64;
    let langs = parse_language_list(cfg_str(node, "languages", ""));
    let match_mode = cfg_str(node, "matchMode", "any")
        .trim()
        .to_ascii_lowercase();

    let has_advanced_filter =
        min_kbps > 0.0 || max_kbps > 0.0 || exact_channels > 0 || !langs.is_empty();

    if inv.audio.is_empty() && !has_advanced_filter && !fallback_audio_codecs.is_empty() {
        let matched = if match_mode == "all" {
            fallback_audio_codecs.iter().all(|ac| {
                let norm = normalize_audio_codec(ac);
                codecs.is_empty() || codecs.iter().any(|t| t == &norm)
            })
        } else {
            fallback_audio_codecs.iter().any(|ac| {
                let norm = normalize_audio_codec(ac);
                codecs.is_empty() || codecs.iter().any(|t| t == &norm)
            })
        };
        return (
            if matched { "match" } else { "other" },
            format!(
                "Audio streams [{}] {} [{}]",
                fallback_audio_codecs.join(", "),
                if matched { "matched" } else { "did not match" },
                codecs.join(", ")
            ),
        );
    }

    let stream_matches = |a: &helm_media::AudioTrackInfo| -> bool {
        if !codecs.is_empty() {
            let norm = normalize_audio_codec(&a.codec);
            if !codecs.iter().any(|t| t == &norm) {
                return false;
            }
        }
        if exact_channels > 0 && a.channels != exact_channels {
            return false;
        }
        if !langs.is_empty() && !langs.contains(&a.normalized_language()) {
            return false;
        }
        if min_kbps > 0.0 || max_kbps > 0.0 {
            let Some(bps) = a.bitrate_bps else {
                return false;
            };
            let kbps = bps as f64 / 1000.0;
            if min_kbps > 0.0 && kbps < min_kbps {
                return false;
            }
            if max_kbps > 0.0 && kbps > max_kbps {
                return false;
            }
        }
        true
    };

    let matched = if inv.audio.is_empty() {
        false
    } else if match_mode == "all" {
        inv.audio.iter().all(stream_matches)
    } else {
        inv.audio.iter().any(stream_matches)
    };

    let summaries: Vec<String> = inv
        .audio
        .iter()
        .map(|a| {
            let br = a
                .bitrate_bps
                .map(|b| format!("@{}k", b / 1000))
                .unwrap_or_default();
            format!(
                "{}:{}ch{}{}",
                a.codec,
                a.channels,
                br,
                format!("/{}", a.normalized_language())
            )
        })
        .collect();

    (
        if matched { "match" } else { "other" },
        format!(
            "Audio streams [{}] ({match_mode}) {} criteria (codecs=[{}], ch={}, kbps={}..{}, langs=[{}])",
            summaries.join(", "),
            if matched { "matched" } else { "did not match" },
            codecs.join(", "),
            exact_channels,
            min_kbps,
            max_kbps,
            langs.join(", ")
        ),
    )
}

/// Evaluate `check_streams_count` by media stream type.
pub(crate) fn eval_check_streams_count(
    node: &FlowNode,
    raw_json: Option<&Value>,
    inv: &TrackInventory,
) -> Result<(&'static str, String)> {
    let stream_type = cfg_str(node, "streamType", "video")
        .trim()
        .to_ascii_lowercase();
    let op = cfg_str(node, "operator", "gt").trim().to_ascii_lowercase();
    let target = cfg_f64(node, "count", 1.0).max(0.0).round() as usize;

    let streams = raw_json
        .and_then(|v| v.get("streams"))
        .and_then(|v| v.as_array());

    let actual: usize = match stream_type.as_str() {
        "video" => {
            if let Some(arr) = streams {
                arr.iter()
                    .filter(|s| {
                        s.get("codec_type").and_then(|v| v.as_str()) == Some("video")
                            && s.get("disposition")
                                .and_then(|d| d.get("attached_pic"))
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0)
                                != 1
                    })
                    .count()
            } else {
                inv.video.iter().filter(|v| !v.attached_pic).count()
            }
        }
        "audio" => {
            if let Some(arr) = streams {
                arr.iter()
                    .filter(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"))
                    .count()
            } else {
                inv.audio.len()
            }
        }
        "subtitle" => {
            if let Some(arr) = streams {
                arr.iter()
                    .filter(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("subtitle"))
                    .count()
            } else {
                inv.subtitles.len()
            }
        }
        "data" => streams
            .map(|arr| {
                arr.iter()
                    .filter(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("data"))
                    .count()
            })
            .unwrap_or(0),
        "attachment" => streams
            .map(|arr| {
                arr.iter()
                    .filter(|s| {
                        s.get("codec_type").and_then(|v| v.as_str()) == Some("attachment")
                            || s.get("disposition")
                                .and_then(|d| d.get("attached_pic"))
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0)
                                == 1
                    })
                    .count()
            })
            .unwrap_or(0),
        "all" => streams
            .map(|arr| arr.len())
            .unwrap_or(inv.video.len() + inv.audio.len() + inv.subtitles.len()),
        other => return Err(anyhow!("Unsupported streamType '{other}'")),
    };

    let ok = match op.as_str() {
        "eq" => actual == target,
        "gt" => actual > target,
        "gte" => actual >= target,
        "lt" => actual < target,
        "lte" => actual <= target,
        other => return Err(anyhow!("Unsupported operator '{other}'")),
    };

    Ok((
        if ok { "true" } else { "false" },
        format!("{stream_type} stream count {actual} {op} {target} -> {ok}"),
    ))
}

/// Resolve a dot-separated JSON property path (case-insensitive on object keys as fallback).
pub(crate) fn lookup_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.').map(str::trim).filter(|s| !s.is_empty()) {
        match cur {
            Value::Object(map) => {
                if let Some(v) = map.get(part) {
                    cur = v;
                } else if let Some((_, v)) = map.iter().find(|(k, _)| k.eq_ignore_ascii_case(part))
                {
                    cur = v;
                } else {
                    return None;
                }
            }
            Value::Array(arr) => {
                let idx = part.parse::<usize>().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

pub(crate) fn value_as_comparable_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn value_as_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

pub(crate) fn compare_property_value(
    actual: Option<&Value>,
    op: &str,
    expected: &str,
    case_sensitive: bool,
) -> Result<bool> {
    if op == "exists" {
        return Ok(
            actual.is_some_and(|v| !v.is_null() && !value_as_comparable_string(v).is_empty())
        );
    }
    let Some(val) = actual else {
        return Ok(op == "not_equals" || op == "not_contains");
    };
    let s_actual = value_as_comparable_string(val);
    let (lhs, rhs) = if case_sensitive {
        (s_actual.clone(), expected.to_string())
    } else {
        (s_actual.to_ascii_lowercase(), expected.to_ascii_lowercase())
    };

    match op {
        "equals" => Ok(lhs == rhs),
        "not_equals" => Ok(lhs != rhs),
        "contains" => Ok(lhs.contains(&rhs)),
        "not_contains" => Ok(!lhs.contains(&rhs)),
        "in_list" => {
            let items: Vec<String> = expected
                .split(',')
                .map(|item| {
                    if case_sensitive {
                        item.trim().to_string()
                    } else {
                        item.trim().to_ascii_lowercase()
                    }
                })
                .filter(|s| !s.is_empty())
                .collect();
            Ok(items.iter().any(|item| item == &lhs))
        }
        "regex" => {
            let re = RegexBuilder::new(expected)
                .case_insensitive(!case_sensitive)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| anyhow!("Invalid regex '{expected}': {e}"))?;
            Ok(re.is_match(&s_actual))
        }
        "gt" | "gte" | "lt" | "lte" => {
            let (Some(a), Ok(b)) = (value_as_f64(val), expected.trim().parse::<f64>()) else {
                return Ok(false);
            };
            Ok(match op {
                "gt" => a > b,
                "gte" => a >= b,
                "lt" => a < b,
                "lte" => a <= b,
                _ => false,
            })
        }
        other => Err(anyhow!("Unsupported property operator '{other}'")),
    }
}

/// Evaluate `check_media_property` against arbitrary stream or format ffprobe properties/tags.
pub(crate) fn eval_check_media_property(
    node: &FlowNode,
    raw_json: Option<&Value>,
    expected_rendered: &str,
) -> Result<(&'static str, String)> {
    let scope = cfg_str(node, "scope", "any_stream")
        .trim()
        .to_ascii_lowercase();
    let prop = cfg_str(node, "property", "codec_tag_string").trim();
    let op = cfg_str(node, "operator", "equals")
        .trim()
        .to_ascii_lowercase();
    let case_sensitive = cfg_bool(node, "caseSensitive", false);
    let match_mode = cfg_str(node, "matchMode", "any")
        .trim()
        .to_ascii_lowercase();

    if prop.is_empty() {
        return Err(anyhow!(
            "check_media_property requires a non-empty property path"
        ));
    }

    let Some(root) = raw_json else {
        return Ok((
            "other",
            format!("Probe metadata unavailable for property '{prop}' -> other"),
        ));
    };

    if scope == "format" {
        let fmt_root = root.get("format").unwrap_or(root);
        let prop_trimmed = prop.strip_prefix("format.").unwrap_or(prop);
        let actual =
            lookup_json_path(fmt_root, prop_trimmed).or_else(|| lookup_json_path(root, prop));
        let ok = compare_property_value(actual, &op, expected_rendered, case_sensitive)?;
        return Ok((
            if ok { "match" } else { "other" },
            format!(
                "Format property '{prop}' ({:?}) {op} '{expected_rendered}' -> {ok}",
                actual.map(value_as_comparable_string)
            ),
        ));
    }

    let streams = root
        .get("streams")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let filtered: Vec<&Value> = streams
        .iter()
        .filter(|s| {
            let ct = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
            match scope.as_str() {
                "any_stream" | "all_streams" => true,
                "video_stream" => {
                    ct == "video"
                        && s.get("disposition")
                            .and_then(|d| d.get("attached_pic"))
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0)
                            != 1
                }
                "audio_stream" => ct == "audio",
                "subtitle_stream" => ct == "subtitle",
                "data_stream" => ct == "data",
                "attachment_stream" => {
                    ct == "attachment"
                        || s.get("disposition")
                            .and_then(|d| d.get("attached_pic"))
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0)
                            == 1
                }
                _ => true,
            }
        })
        .collect();

    if filtered.is_empty() {
        return Ok((
            "other",
            format!("No streams in scope '{scope}' for property '{prop}' -> other"),
        ));
    }

    let use_all = scope == "all_streams" || match_mode == "all";
    let mut matched = use_all;
    for s in &filtered {
        let actual = lookup_json_path(s, prop);
        let ok = compare_property_value(actual, &op, expected_rendered, case_sensitive)?;
        if use_all {
            if !ok {
                matched = false;
                break;
            }
        } else if ok {
            matched = true;
            break;
        }
    }

    Ok((
        if matched { "match" } else { "other" },
        format!(
            "Property '{prop}' across {} {scope} stream(s) ({match_mode}) {op} '{expected_rendered}' -> {matched}",
            filtered.len()
        ),
    ))
}

/// Evaluate `check_file_age` based on filesystem modification timestamp (`mtime`).
pub(crate) fn eval_check_file_age(
    node: &FlowNode,
    source_path: &Path,
    working_path: &Path,
) -> Result<(&'static str, String)> {
    let target = cfg_str(node, "target", "source")
        .trim()
        .to_ascii_lowercase();
    let op = cfg_str(node, "operator", "older_than")
        .trim()
        .to_ascii_lowercase();
    let threshold = cfg_f64(node, "threshold", 30.0).max(0.0);
    let unit = cfg_str(node, "unit", "days").trim().to_ascii_lowercase();

    let path = if target == "working" {
        working_path
    } else {
        source_path
    };

    let unit_secs = match unit.as_str() {
        "seconds" => 1.0,
        "minutes" => 60.0,
        "hours" => 3600.0,
        "days" => 86_400.0,
        other => return Err(anyhow!("Unsupported age unit '{other}'")),
    };
    let threshold_secs = threshold * unit_secs;

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(err) => {
            return Ok((
                "false",
                format!(
                    "File '{}' metadata unavailable ({err}); age check -> false",
                    path.display()
                ),
            ));
        }
    };
    let mtime = meta
        .modified()
        .map_err(|e| anyhow!("Failed reading mtime: {e}"))?;
    let age_secs = SystemTime::now()
        .duration_since(mtime)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);

    let ok = match op.as_str() {
        "older_than" => age_secs >= threshold_secs,
        "newer_than" => age_secs < threshold_secs,
        other => return Err(anyhow!("Unsupported age operator '{other}'")),
    };
    let age_in_unit = age_secs / unit_secs;

    Ok((
        if ok { "true" } else { "false" },
        format!("File modified {age_in_unit:.2} {unit} ago ({op} {threshold} {unit}) -> {ok}"),
    ))
}

/// Evaluate `check_media_type` (video vs audio-only gate with codec and size exclusions).
pub(crate) fn eval_check_media_type(
    node: &FlowNode,
    inv: &TrackInventory,
    video_codec: Option<&str>,
    audio_codecs: &[String],
    size_bytes: i64,
) -> (&'static str, String) {
    let has_real_video = inv.video.iter().any(|v| !v.attached_pic) || video_codec.is_some();
    let has_audio = !inv.audio.is_empty() || !audio_codecs.is_empty();

    let min_mb = cfg_f64(node, "minSizeMb", 0.0).max(0.0);
    let max_mb = cfg_f64(node, "maxSizeMb", 0.0).max(0.0);
    let size_mb = size_bytes as f64 / (1024.0 * 1024.0);

    if min_mb > 0.0 && size_mb < min_mb {
        return (
            "skip",
            format!("File size {size_mb:.2} MB < min {min_mb:.2} MB -> skip"),
        );
    }
    if max_mb > 0.0 && size_mb > max_mb {
        return (
            "skip",
            format!("File size {size_mb:.2} MB > max {max_mb:.2} MB -> skip"),
        );
    }

    if has_real_video {
        let excl: Vec<String> = cfg_str(node, "excludeVideoCodecs", "")
            .split(',')
            .map(normalize_video_or_audio_codec)
            .filter(|s| !s.is_empty())
            .collect();
        let active_v: Vec<String> = if !inv.video.is_empty() {
            inv.video
                .iter()
                .filter(|v| !v.attached_pic)
                .map(|v| normalize_video_or_audio_codec(&v.codec))
                .collect()
        } else {
            video_codec
                .map(|c| vec![normalize_video_or_audio_codec(c)])
                .unwrap_or_default()
        };
        if !excl.is_empty()
            && !active_v.is_empty()
            && active_v.iter().all(|c| excl.iter().any(|e| e == c))
        {
            return (
                "skip",
                format!(
                    "Video codec [{}] in excluded list [{}] -> skip",
                    active_v.join(", "),
                    excl.join(", ")
                ),
            );
        }
        return (
            "video",
            format!("Video media ({:.2} MB) eligible -> video", size_mb),
        );
    }

    if has_audio {
        let excl: Vec<String> = cfg_str(node, "excludeAudioCodecs", "")
            .split(',')
            .map(|s| normalize_audio_codec(s.trim()))
            .filter(|s| !s.is_empty())
            .collect();
        let active_a: Vec<String> = if !inv.audio.is_empty() {
            inv.audio
                .iter()
                .map(|a| normalize_audio_codec(&a.codec))
                .collect()
        } else {
            audio_codecs
                .iter()
                .map(|c| normalize_audio_codec(c))
                .collect()
        };
        if !excl.is_empty()
            && !active_a.is_empty()
            && active_a.iter().all(|c| excl.iter().any(|e| e == c))
        {
            return (
                "skip",
                format!(
                    "Audio-only codec [{}] in excluded list [{}] -> skip",
                    active_a.join(", "),
                    excl.join(", ")
                ),
            );
        }
        return (
            "audio",
            format!("Audio-only media ({:.2} MB) eligible -> audio", size_mb),
        );
    }

    (
        "skip",
        "No playable video or audio streams -> skip".to_string(),
    )
}

/// Evaluate `check_processing_state`: checks whether the working file has already been modified.
pub(crate) fn eval_check_processing_state(
    is_modified: bool,
    flow_vars: &serde_json::Map<String, Value>,
    _file: &MediaFile,
) -> (&'static str, String) {
    let cycle_processed = flow_vars
        .get("cycle_processed")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("true"));
    let processed = is_modified || cycle_processed;
    (
        if processed {
            "processed"
        } else {
            "unprocessed"
        },
        format!(
            "Processing state: modified={is_modified}, cycle_processed={cycle_processed} -> {}",
            if processed {
                "processed"
            } else {
                "unprocessed"
            }
        ),
    )
}

/// Helper to inspect all real video streams for bitrate checks (with optional error on unknown).
pub(crate) fn eval_video_bitrate_all_streams(
    raw_json: Option<&Value>,
    fallback_bps: Option<i64>,
    is_gt: bool,
    threshold_mbps: f64,
    error_on_unknown: bool,
) -> Result<(bool, String)> {
    let streams = real_video_streams(raw_json);
    let mut known: Vec<i64> = streams
        .iter()
        .filter_map(|s| stream_bitrate_bps(s))
        .collect();
    if known.is_empty() {
        if let Some(fb) = fallback_bps.filter(|&b| b > 0) {
            known.push(fb);
        }
    }
    if known.is_empty() {
        if error_on_unknown {
            return Err(anyhow!(
                "Video stream bitrate is unavailable across all video streams"
            ));
        }
        return Ok((
            false,
            "Video stream bitrate unknown across all video streams -> false".to_string(),
        ));
    }

    let ok = known.iter().any(|&bps| {
        let mbps = bps as f64 / 1_000_000.0;
        if is_gt {
            mbps > threshold_mbps
        } else {
            mbps > 0.0 && mbps < threshold_mbps
        }
    });
    let op_str = if is_gt { ">" } else { "<" };
    let fmt_rates: Vec<String> = known
        .iter()
        .map(|b| format!("{:.2} Mbps", *b as f64 / 1_000_000.0))
        .collect();
    Ok((
        ok,
        format!(
            "Video stream bitrate(s) [{}] {op_str} {threshold_mbps} Mbps -> {ok}",
            fmt_rates.join(", ")
        ),
    ))
}

/// Helper to normalize an arbitrary language name/code (e.g. "Japanese", "fr", "eng") to ISO 639-2.
pub(crate) fn normalize_language_name_or_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "english" => "eng".to_string(),
        "japanese" => "jpn".to_string(),
        "french" => "fre".to_string(),
        "german" => "ger".to_string(),
        "spanish" => "spa".to_string(),
        "italian" => "ita".to_string(),
        "portuguese" => "por".to_string(),
        "russian" => "rus".to_string(),
        "chinese" | "mandarin" | "cantonese" => "chi".to_string(),
        "korean" => "kor".to_string(),
        "dutch" => "dut".to_string(),
        "swedish" => "swe".to_string(),
        "norwegian" => "nor".to_string(),
        "danish" => "dan".to_string(),
        "finnish" => "fin".to_string(),
        "polish" => "pol".to_string(),
        "czech" => "cze".to_string(),
        "turkish" => "tur".to_string(),
        "arabic" => "ara".to_string(),
        "hindi" => "hin".to_string(),
        "thai" => "tha".to_string(),
        "vietnamese" => "vie".to_string(),
        "indonesian" => "ind".to_string(),
        "ukrainian" => "ukr".to_string(),
        "greek" => "gre".to_string(),
        "hebrew" => "heb".to_string(),
        "hungarian" => "hun".to_string(),
        "romanian" => "rum".to_string(),
        _ => normalize_language_code(trimmed),
    }
}
