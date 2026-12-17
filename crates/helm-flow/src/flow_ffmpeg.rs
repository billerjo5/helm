use std::collections::HashSet;
use std::path::Path;

use anyhow::{anyhow, ensure, Result};
use helm_core::{FlowNode, HwAccelPreference, NodeCapabilities, TranscodeProfile};
use helm_media::{
    build_loudnorm_filter, is_image_subtitle_codec, language_display_name, normalize_audio_codec,
    normalize_language_code, normalize_subtitle_codec, parse_language_list,
    resolve_ffmpeg_video_encoder, verify_output_file, verify_preservation, BuiltCommand,
    CompatPlacement, CompatTrackMode, CropRect, LoudnormMeasurement, LoudnormParams,
    MediaProbeSummary, SubtitleDefaultMode, VerifiedOutput, VideoMetadataDetails,
};
use regex::RegexBuilder;
use serde_json::Value;

use crate::engine::{cfg_bool, cfg_f64, cfg_str};
use crate::flow_conditions::{
    compare_property_value, lookup_json_path, normalize_video_or_audio_codec, stream_bitrate_bps,
};

#[derive(Debug, Clone, Default)]
pub(crate) struct VideoEncodingExtras {
    /// `"quality"` | `"fixed_bitrate"` | `"source_multiplier"`
    pub rate_control: String,
    pub target_bitrate_kbps: f64,
    pub bitrate_multiplier_pct: f64,
    pub min_bitrate_kbps: f64,
    pub max_bitrate_kbps: f64,
    /// `"downscale_only"` | `"exact_height"` | `"fit_box"`
    pub scale_mode: String,
    pub target_width: i64,
    pub max_fps: f64,
    pub b_frames: i32,
    pub gpu_quality: Option<u8>,
}

impl VideoEncodingExtras {
    pub fn is_active(&self) -> bool {
        matches!(
            self.rate_control.as_str(),
            "fixed_bitrate" | "source_multiplier"
        ) || matches!(self.scale_mode.as_str(), "exact_height" | "fit_box")
            || self.max_fps > 0.0
            || self.b_frames >= 0
            || self.gpu_quality.is_some()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AudioEncodingExtras {
    pub target_codec: String,
    pub only_source_codecs: Vec<String>,
    /// 0 = keep per-stream channels
    pub channels: i64,
    /// 0 = keep/auto
    pub bitrate_kbps: i64,
    /// 0 = keep original sample rate
    pub sample_rate: i64,
    pub apply_drc: bool,
}

impl AudioEncodingExtras {
    pub fn is_active(&self, audio_mode: &str) -> bool {
        !matches!(audio_mode, "copy" | "aac_stereo" | "aac_51" | "opus")
            || !self.only_source_codecs.is_empty()
            || self.channels > 0
            || self.bitrate_kbps > 0
            || self.sample_rate > 0
            || self.apply_drc
    }
}

#[derive(Debug, Clone)]
pub(crate) struct EnsureAudioRule {
    pub codec: String,
    pub channels: i64,
    pub language: String,
    pub bitrate_kbps: i64,
    pub sample_rate: i64,
    /// `"ensure_once"` | `"add_per_source"` | `"replace_matching"`
    pub mode: String,
    pub only_if_source_channels_gte: i64,
    pub only_if_source_codecs: Vec<String>,
    /// `"after_primary"` | `"first_default"` | `"after_source"` | `"end"`
    pub placement: String,
    pub title_template: String,
    pub fallback_any_language: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AudioTrackExtras {
    pub keep_unlisted_languages: bool,
    pub remove_channels: Vec<i64>,
    pub remove_match_codecs: Vec<String>,
    pub remove_match_channels: i64,
    pub remove_match_languages: Vec<String>,
    pub keep_one_only: bool,
    pub keep_exact_channels: i64,
    pub default_channels: i64,
    pub tag_missing_language: String,
}

impl AudioTrackExtras {
    pub fn is_active(&self) -> bool {
        self.keep_unlisted_languages
            || !self.remove_channels.is_empty()
            || !self.remove_match_codecs.is_empty()
            || self.remove_match_channels > 0
            || !self.remove_match_languages.is_empty()
            || self.keep_one_only
            || self.keep_exact_channels > 0
            || self.default_channels > 0
            || !self.tag_missing_language.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SubtitleTrackExtras {
    pub keep_unlisted_languages: bool,
    pub remove_codecs: Vec<String>,
    pub tag_missing_language: String,
    pub remove_closed_captions: bool,
}

impl SubtitleTrackExtras {
    pub fn is_active(&self) -> bool {
        self.keep_unlisted_languages
            || !self.remove_codecs.is_empty()
            || !self.tag_missing_language.is_empty()
            || self.remove_closed_captions
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MetadataExtras {
    pub clean_title_pattern: String,
    /// `"all"` | `"container"` | `"streams"`
    pub clean_title_scope: String,
}

impl MetadataExtras {
    pub fn is_active(&self) -> bool {
        !self.clean_title_pattern.trim().is_empty()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StreamRemoveRule {
    pub scope: String,
    pub property: String,
    pub operator: String,
    pub value: String,
    pub case_sensitive: bool,
    pub remove_data_streams: bool,
    pub remove_image_streams: bool,
    pub keep_last_audio: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct StreamReorderConfig {
    pub stream_type_order: Vec<String>,
    pub sort_keys: Vec<String>,
    pub language_order: Vec<String>,
    /// `"desc"` | `"asc"` | `"custom"`
    pub channel_order: String,
    pub custom_channel_order: Vec<i64>,
    pub codec_order: Vec<String>,
    pub preserve_data_streams: bool,
    pub preserve_attachments: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LoudnormExtras {
    pub max_gain_db: f64,
    /// `"all"` | `"first_only"`
    pub stream_scope: String,
    pub tag_normalized: bool,
}

impl LoudnormExtras {
    pub fn is_active(&self) -> bool {
        self.max_gain_db > 0.0 || self.stream_scope == "first_only" || self.tag_normalized
    }
}

pub(crate) fn is_audio_only_container(container: &str) -> bool {
    matches!(
        container
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str(),
        "mp3" | "flac" | "m4a" | "ogg" | "opus"
    )
}

pub(crate) fn resolve_target_container(configured: &str, source_ext: &str) -> String {
    let c = configured
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if c.is_empty() || c == "original" {
        let src = source_ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if src.is_empty() {
            "mkv".to_string()
        } else {
            src
        }
    } else {
        c
    }
}

pub(crate) fn parse_video_extras(node: &FlowNode) -> VideoEncodingExtras {
    let gpu_q_raw = cfg_f64(node, "gpuQuality", 0.0);
    VideoEncodingExtras {
        rate_control: cfg_str(node, "rateControl", "quality")
            .trim()
            .to_ascii_lowercase(),
        target_bitrate_kbps: cfg_f64(node, "targetBitrateKbps", 0.0).max(0.0),
        bitrate_multiplier_pct: cfg_f64(node, "bitrateMultiplierPct", 50.0).clamp(1.0, 500.0),
        min_bitrate_kbps: cfg_f64(node, "minBitrateKbps", 0.0).max(0.0),
        max_bitrate_kbps: cfg_f64(node, "maxBitrateKbps", 0.0).max(0.0),
        scale_mode: cfg_str(node, "scaleMode", "downscale_only")
            .trim()
            .to_ascii_lowercase(),
        target_width: cfg_f64(node, "targetWidth", 0.0).max(0.0) as i64,
        max_fps: cfg_f64(node, "maxFps", 0.0).max(0.0),
        b_frames: cfg_f64(node, "bFrames", -1.0) as i32,
        gpu_quality: if gpu_q_raw > 0.0 {
            Some(gpu_q_raw.clamp(1.0, 51.0) as u8)
        } else {
            None
        },
    }
}

pub(crate) fn parse_audio_extras(node: &FlowNode) -> AudioEncodingExtras {
    let only_source_codecs: Vec<String> = cfg_str(node, "onlySourceCodecs", "")
        .split(',')
        .map(|s| normalize_audio_codec(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let ch_raw = cfg_str(node, "channels", "keep")
        .trim()
        .to_ascii_lowercase();
    let channels = match ch_raw.as_str() {
        "keep" | "" | "0" => 0,
        other => other.parse::<i64>().unwrap_or(0).max(0),
    };
    AudioEncodingExtras {
        target_codec: normalize_audio_codec(cfg_str(node, "targetCodec", "aac")),
        only_source_codecs,
        channels,
        bitrate_kbps: cfg_f64(node, "bitrateKbps", 0.0).max(0.0) as i64,
        sample_rate: cfg_f64(node, "sampleRate", 0.0).max(0.0) as i64,
        apply_drc: cfg_bool(node, "applyDrc", false),
    }
}

pub(crate) fn parse_ensure_audio_node(node: &FlowNode, lang_rendered: &str) -> EnsureAudioRule {
    let raw_lang = lang_rendered.trim();
    let language = if raw_lang.is_empty() || raw_lang.eq_ignore_ascii_case("any") {
        String::new()
    } else {
        normalize_language_code(raw_lang)
    };
    let only_if_source_codecs: Vec<String> = cfg_str(node, "onlyIfSourceCodecs", "")
        .split(',')
        .map(|s| normalize_audio_codec(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    EnsureAudioRule {
        codec: normalize_audio_codec(cfg_str(node, "codec", "aac")),
        channels: cfg_f64(node, "channels", 2.0).clamp(1.0, 8.0) as i64,
        language,
        bitrate_kbps: cfg_f64(node, "bitrateKbps", 0.0).max(0.0) as i64,
        sample_rate: cfg_f64(node, "sampleRate", 0.0).max(0.0) as i64,
        mode: cfg_str(node, "mode", "ensure_once")
            .trim()
            .to_ascii_lowercase(),
        only_if_source_channels_gte: cfg_f64(node, "onlyIfSourceChannelsGte", 0.0).max(0.0) as i64,
        only_if_source_codecs,
        placement: cfg_str(node, "placement", "after_primary")
            .trim()
            .to_ascii_lowercase(),
        title_template: cfg_str(node, "titleTemplate", "").trim().to_string(),
        fallback_any_language: cfg_bool(node, "fallbackAnyLanguage", true),
    }
}

pub(crate) fn parse_audio_track_extras(node: &FlowNode) -> AudioTrackExtras {
    let remove_channels: Vec<i64> = cfg_str(node, "removeChannels", "")
        .split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .filter(|&c| c > 0)
        .collect();
    let remove_match_codecs: Vec<String> = cfg_str(node, "removeMatchCodecs", "")
        .split(',')
        .map(|s| normalize_audio_codec(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let remove_match_languages = parse_language_list(cfg_str(node, "removeMatchLanguages", ""));
    let tag_raw = cfg_str(node, "tagMissingLanguage", "").trim();
    let tag_missing_language = if tag_raw.is_empty() {
        String::new()
    } else {
        normalize_language_code(tag_raw)
    };
    AudioTrackExtras {
        keep_unlisted_languages: cfg_bool(node, "keepUnlistedLanguages", false),
        remove_channels,
        remove_match_codecs,
        remove_match_channels: cfg_f64(node, "removeMatchChannels", 0.0).max(0.0) as i64,
        remove_match_languages,
        keep_one_only: cfg_bool(node, "keepOneOnly", false),
        keep_exact_channels: cfg_f64(node, "keepExactChannels", 0.0).max(0.0) as i64,
        default_channels: cfg_f64(node, "defaultChannels", 0.0).max(0.0) as i64,
        tag_missing_language,
    }
}

pub(crate) fn parse_subtitle_track_extras(node: &FlowNode) -> SubtitleTrackExtras {
    let remove_codecs: Vec<String> = cfg_str(node, "removeCodecs", "")
        .split(',')
        .map(|s| normalize_subtitle_codec(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let tag_raw = cfg_str(node, "tagMissingLanguage", "").trim();
    let tag_missing_language = if tag_raw.is_empty() {
        String::new()
    } else {
        normalize_language_code(tag_raw)
    };
    SubtitleTrackExtras {
        keep_unlisted_languages: cfg_bool(node, "keepUnlistedLanguages", false),
        remove_codecs,
        tag_missing_language,
        remove_closed_captions: cfg_bool(node, "removeClosedCaptions", false),
    }
}

pub(crate) fn parse_metadata_extras(node: &FlowNode) -> MetadataExtras {
    MetadataExtras {
        clean_title_pattern: cfg_str(node, "cleanTitlePattern", "").trim().to_string(),
        clean_title_scope: cfg_str(node, "cleanTitleScope", "all")
            .trim()
            .to_ascii_lowercase(),
    }
}

pub(crate) fn parse_stream_remove_node(node: &FlowNode, value_rendered: &str) -> StreamRemoveRule {
    StreamRemoveRule {
        scope: cfg_str(node, "scope", "any").trim().to_ascii_lowercase(),
        property: cfg_str(node, "property", "").trim().to_string(),
        operator: cfg_str(node, "operator", "equals")
            .trim()
            .to_ascii_lowercase(),
        value: value_rendered.to_string(),
        case_sensitive: cfg_bool(node, "caseSensitive", false),
        remove_data_streams: cfg_bool(node, "removeDataStreams", false),
        remove_image_streams: cfg_bool(node, "removeImageStreams", false),
        keep_last_audio: cfg_bool(node, "keepLastAudio", true),
    }
}

pub(crate) fn parse_stream_reorder_node(node: &FlowNode) -> StreamReorderConfig {
    let stream_type_order: Vec<String> = cfg_str(
        node,
        "streamTypeOrder",
        "video, audio, subtitle, attachment, data",
    )
    .split(',')
    .map(|s| s.trim().to_ascii_lowercase())
    .filter(|s| !s.is_empty())
    .collect();
    let sort_keys: Vec<String> = cfg_str(node, "sortKeys", "type, language, channels, codec")
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let language_order = parse_language_list(cfg_str(node, "languageOrder", ""));
    let channel_order = cfg_str(node, "channelOrder", "desc")
        .trim()
        .to_ascii_lowercase();
    let custom_channel_order: Vec<i64> = cfg_str(node, "customChannelOrder", "")
        .split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .filter(|&c| c > 0)
        .collect();
    let codec_order: Vec<String> = cfg_str(node, "codecOrder", "")
        .split(',')
        .map(|s| normalize_video_or_audio_codec(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    StreamReorderConfig {
        stream_type_order,
        sort_keys,
        language_order,
        channel_order,
        custom_channel_order,
        codec_order,
        preserve_data_streams: cfg_bool(node, "preserveDataStreams", true),
        preserve_attachments: cfg_bool(node, "preserveAttachments", true),
    }
}

pub(crate) fn parse_loudnorm_extras(node: &FlowNode) -> LoudnormExtras {
    LoudnormExtras {
        max_gain_db: cfg_f64(node, "maxGainDb", 0.0).max(0.0),
        stream_scope: cfg_str(node, "streamScope", "all")
            .trim()
            .to_ascii_lowercase(),
        tag_normalized: cfg_bool(node, "tagNormalized", false),
    }
}

// ── Internal raw stream representation ───────────────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct RawStream {
    pub index: usize,
    pub codec_type: String,
    pub codec_name: String,
    pub attached_pic: bool,
    pub is_image_video: bool,
    pub channels: i64,
    pub sample_rate: Option<i64>,
    pub bitrate_bps: Option<i64>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_commentary: bool,
    pub is_descriptive: bool,
    pub is_sdh: bool,
    pub is_original: bool,
    pub is_image_sub: bool,
    pub loudnorm_tagged: bool,
    pub raw: Value,
}

impl RawStream {
    pub fn normalized_language(&self) -> String {
        self.language
            .as_deref()
            .map(normalize_language_code)
            .unwrap_or_else(|| "und".to_string())
    }
}

fn raw_stream_tag(s: &Value, key: &str) -> Option<String> {
    let tags = s.get("tags")?.as_object()?;
    for (k, v) in tags {
        if k.eq_ignore_ascii_case(key) {
            if let Some(txt) = v.as_str() {
                let t = txt.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

fn disp(s: &Value, key: &str) -> bool {
    s.get("disposition")
        .and_then(|d| d.get(key))
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        == 1
}

fn is_still_image_codec(codec: &str) -> bool {
    matches!(
        codec,
        "mjpeg" | "png" | "bmp" | "gif" | "webp" | "tiff" | "ppm" | "pgm" | "pbm"
    )
}

pub(crate) fn parse_raw_streams(raw_json: &Value) -> Vec<RawStream> {
    let Some(arr) = raw_json.get("streams").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let has_non_image_video = arr.iter().any(|s| {
        s.get("codec_type").and_then(|v| v.as_str()) == Some("video")
            && !disp(s, "attached_pic")
            && !is_still_image_codec(
                s.get("codec_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
            )
    });

    arr.iter()
        .enumerate()
        .map(|(pos, s)| {
            let index = s
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(pos);
            let codec_type = s
                .get("codec_type")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let codec_name = s
                .get("codec_name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let attached_pic = disp(s, "attached_pic");
            let avg_fps = s
                .get("avg_frame_rate")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let nb_frames = s.get("nb_frames").and_then(|v| {
                v.as_str()
                    .and_then(|x| x.parse::<u64>().ok())
                    .or_else(|| v.as_u64())
            });
            let is_image_video = codec_type == "video"
                && (attached_pic
                    || (is_still_image_codec(&codec_name)
                        && (avg_fps == "0/0"
                            || avg_fps == "90000/1"
                            || nb_frames.is_some_and(|n| n <= 1)
                            || has_non_image_video)));
            let title = raw_stream_tag(s, "title");
            let title_lower = title.as_deref().unwrap_or("").to_ascii_lowercase();
            let is_commentary = disp(s, "comment")
                || title_lower.contains("commentary")
                || title_lower.contains("rifftrax");
            let is_descriptive = disp(s, "visual_impaired")
                || title_lower.contains("audio description")
                || title_lower.contains("descriptive")
                || title_lower.contains("(ad)");
            let is_sdh = disp(s, "hearing_impaired")
                || title_lower.contains("sdh")
                || title_lower.contains("hearing impaired")
                || title_lower.contains("(cc)");
            let is_forced = disp(s, "forced")
                || title_lower.contains("forced")
                || title_lower.contains("signs & songs");
            let loudnorm_tagged =
                raw_stream_tag(s, "HELM_LOUDNORM").is_some_and(|v| v.eq_ignore_ascii_case("done"));

            RawStream {
                index,
                codec_type: codec_type.clone(),
                codec_name: codec_name.clone(),
                attached_pic,
                is_image_video,
                channels: s.get("channels").and_then(|v| v.as_i64()).unwrap_or(0),
                sample_rate: s.get("sample_rate").and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|t| t.trim().parse::<i64>().ok()))
                }),
                bitrate_bps: stream_bitrate_bps(s),
                language: raw_stream_tag(s, "language"),
                title,
                is_default: disp(s, "default"),
                is_forced,
                is_commentary,
                is_descriptive,
                is_sdh,
                is_original: disp(s, "original"),
                is_image_sub: codec_type == "subtitle" && is_image_subtitle_codec(&codec_name),
                loudnorm_tagged,
                raw: s.clone(),
            }
        })
        .collect()
}

fn stream_matches_remove_rule(s: &RawStream, rule: &StreamRemoveRule) -> Result<bool> {
    if rule.remove_data_streams && s.codec_type == "data" {
        return Ok(true);
    }
    if rule.remove_image_streams && s.is_image_video {
        return Ok(true);
    }
    if rule.property.is_empty() {
        return Ok(false);
    }
    let scope_ok = match rule.scope.as_str() {
        "any" | "all" | "" => true,
        "video" => s.codec_type == "video" && !s.attached_pic,
        "audio" => s.codec_type == "audio",
        "subtitle" => s.codec_type == "subtitle",
        "data" => s.codec_type == "data",
        "attachment" => s.codec_type == "attachment" || s.attached_pic,
        other => s.codec_type == other,
    };
    if !scope_ok {
        return Ok(false);
    }
    let actual = lookup_json_path(&s.raw, &rule.property);
    compare_property_value(actual, &rule.operator, &rule.value, rule.case_sensitive)
}

fn audio_encoder_for_codec(codec: &str) -> Result<&'static str> {
    match normalize_audio_codec(codec).as_str() {
        "aac" => Ok("aac"),
        "ac3" => Ok("ac3"),
        "eac3" => Ok("eac3"),
        "opus" => Ok("libopus"),
        "mp3" => Ok("libmp3lame"),
        "flac" => Ok("flac"),
        "vorbis" => Ok("libvorbis"),
        other => Err(anyhow!("Unsupported target audio codec '{other}'")),
    }
}

fn default_audio_bitrate_kbps(codec: &str, channels: i64) -> i64 {
    match normalize_audio_codec(codec).as_str() {
        "flac" => 0,
        "mp3" => 192,
        "opus" => {
            if channels >= 6 {
                320
            } else {
                160
            }
        }
        "ac3" => {
            if channels >= 6 {
                640
            } else {
                192
            }
        }
        "eac3" => {
            if channels >= 6 {
                768
            } else {
                256
            }
        }
        _ => {
            if channels >= 6 {
                384
            } else {
                192
            }
        }
    }
}

fn channel_layout_label(channels: i64) -> &'static str {
    match channels {
        1 => "Mono",
        2 => "Stereo",
        6 => "5.1",
        8 => "7.1",
        _ => "Multi",
    }
}

fn is_mp4_like(container: &str) -> bool {
    matches!(container, "mp4" | "m4v" | "mov")
}

fn is_audio_compatible_with_container(codec: &str, container: &str) -> bool {
    let norm = normalize_audio_codec(codec);
    match container {
        "mp4" | "m4v" | "m4a" => matches!(
            norm.as_str(),
            "aac" | "ac3" | "eac3" | "mp3" | "alac" | "opus"
        ),
        "mov" => matches!(
            norm.as_str(),
            "aac" | "ac3" | "eac3" | "mp3" | "alac" | "pcm_s16le" | "pcm_s24le"
        ),
        "webm" => matches!(norm.as_str(), "opus" | "vorbis"),
        "mp3" => norm == "mp3",
        "flac" => norm == "flac",
        "ogg" | "opus" => matches!(norm.as_str(), "opus" | "vorbis"),
        _ => true,
    }
}

pub(crate) fn resolve_flow_video_encoder(
    codec: &str,
    hw_accel: HwAccelPreference,
    caps: &NodeCapabilities,
) -> Result<(String, bool)> {
    let norm = normalize_video_or_audio_codec(codec);
    if norm == "copy" {
        return Ok(("copy".to_string(), false));
    }
    if norm == "vp9" {
        let has = |name: &str| {
            caps.hw_encoders
                .iter()
                .any(|e| e.eq_ignore_ascii_case(name))
        };
        return match hw_accel {
            HwAccelPreference::Vaapi if has("vp9_vaapi") => Ok(("vp9_vaapi".into(), true)),
            HwAccelPreference::Qsv if has("vp9_qsv") => Ok(("vp9_qsv".into(), true)),
            HwAccelPreference::Auto => {
                if has("vp9_qsv") {
                    Ok(("vp9_qsv".into(), true))
                } else if has("vp9_vaapi") {
                    Ok(("vp9_vaapi".into(), true))
                } else {
                    Ok(("libvpx-vp9".into(), false))
                }
            }
            _ => Ok(("libvpx-vp9".into(), false)),
        };
    }
    if !matches!(norm.as_str(), "hevc" | "h264" | "av1") {
        return Err(anyhow!("Unsupported target video codec '{codec}'"));
    }
    Ok(resolve_ffmpeg_video_encoder(&norm, hw_accel, caps))
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct PlannedOutStream {
    pub kind: String, // "video" | "audio" | "subtitle" | "attachment" | "data"
    pub source_index: usize,
    pub codec_name: String,
    pub language: Option<String>,
    pub tag_language_override: Option<String>,
    pub title: Option<String>,
    pub clear_title: bool,
    pub channels: i64,
    pub sample_rate: Option<i64>,
    pub bitrate_bps: Option<i64>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_commentary: bool,
    pub is_descriptive: bool,
    pub is_original: bool,
    pub is_image_sub: bool,
    pub loudnorm_tagged: bool,
    // Audio encoding override for this output stream (None => copy)
    pub audio_encode: Option<AudioOutEncoding>,
    // Subtitle codec override ("copy" | "srt" | "mov_text")
    pub sub_codec: String,
    pub synthesized: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct AudioOutEncoding {
    pub encoder: String,
    pub target_codec: String,
    pub channels: Option<i64>,
    pub bitrate_kbps: Option<i64>,
    pub sample_rate: Option<i64>,
    pub apply_drc: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct FlowFfmpegBuildInput<'a> {
    pub input_path: &'a Path,
    pub output_path: &'a Path,
    pub source_ext: &'a str,
    pub input_probe: &'a MediaProbeSummary,
    pub source_meta: &'a VideoMetadataDetails,
    pub caps: &'a NodeCapabilities,
    pub strip_attachments: bool,
    pub duration_tolerance_pct: f64,
    pub duration_tolerance_secs: Option<f64>,
    // Builder settings
    pub container: &'a str,
    pub force_conform: bool,
    pub preserve_data_streams: bool,
    pub hw_accel: HwAccelPreference,
    pub codec: &'a str,
    pub quality: u8,
    pub preset: &'a str,
    pub max_height: i64,
    pub video_extras: &'a VideoEncodingExtras,
    pub audio_mode: &'a str,
    pub audio_extras: &'a AudioEncodingExtras,
    pub ensure_audio_rules: &'a [EnsureAudioRule],
    pub strip_subtitles: bool,
    pub audio_filter: Option<&'a helm_media::AudioTrackFilterConfig>,
    pub audio_track_extras: &'a AudioTrackExtras,
    pub subtitle_filter: Option<&'a helm_media::SubtitleTrackFilterConfig>,
    pub subtitle_track_extras: &'a SubtitleTrackExtras,
    pub metadata_cleanup: Option<&'a helm_media::MetadataCleanupConfig>,
    pub metadata_extras: &'a MetadataExtras,
    pub remove_rules: &'a [StreamRemoveRule],
    pub reorder: Option<&'a StreamReorderConfig>,
    pub hdr_mode: Option<(&'a str, &'a str, &'a str, &'a str, &'a str)>, // hdr_mode, tonemap_algo, deinterlace, ten_bit_policy, tune
    pub auto_crop: Option<&'a CropRect>,
    pub loudnorm: Option<(
        &'a LoudnormParams,
        &'a str,
        &'a [Option<LoudnormMeasurement>],
        &'a LoudnormExtras,
    )>,
    pub input_args: &'a [String],
    pub extra_args: &'a [String],
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct PlannedFlowFfmpeg {
    pub command: BuiltCommand,
    pub target_container: String,
    pub notes: Vec<String>,
    pub expected_video_count: usize,
    pub expected_audio_count: usize,
    pub expected_subtitle_count: usize,
    pub retained_indices: HashSet<usize>,
    pub expected_data_count: usize,
    pub strips_chapters: bool,
    pub audio_output_source_specs: Vec<(String, bool)>, // (0:idx, already_loudnorm_tagged)
}

pub(crate) fn plan_and_build_flow_ffmpeg(
    inp: &FlowFfmpegBuildInput<'_>,
) -> Result<PlannedFlowFfmpeg> {
    let target_container = resolve_target_container(inp.container, inp.source_ext);
    let audio_only = is_audio_only_container(&target_container);
    let raw_streams = parse_raw_streams(&inp.input_probe.raw_json);
    let mut notes = Vec::new();

    // Validate custom args safety
    for arg in inp.input_args {
        if matches!(arg.as_str(), "-i" | "-y" | "-n") {
            return Err(anyhow!("FFmpeg input args do not permit '{arg}'"));
        }
    }

    // 1. Apply generic stream removal rules
    let mut kept_raw: Vec<RawStream> = Vec::new();
    let total_audio_initial = raw_streams
        .iter()
        .filter(|s| s.codec_type == "audio")
        .count();
    let mut removed_audio_count = 0usize;

    for s in raw_streams {
        let mut drop_it = false;
        let mut guard_last_audio = false;
        for rule in inp.remove_rules {
            if stream_matches_remove_rule(&s, rule)? {
                drop_it = true;
                if rule.keep_last_audio {
                    guard_last_audio = true;
                }
                break;
            }
        }
        if drop_it && s.codec_type == "audio" && guard_last_audio {
            if total_audio_initial.saturating_sub(removed_audio_count) <= 1 {
                notes.push(format!(
                    "Kept last remaining audio stream 0:{} despite remove rule (keepLastAudio)",
                    s.index
                ));
                drop_it = false;
            }
        }
        if drop_it {
            if s.codec_type == "audio" {
                removed_audio_count += 1;
            }
            notes.push(format!(
                "Dropped {} stream 0:{} ({}) by stream removal rule",
                s.codec_type, s.index, s.codec_name
            ));
        } else {
            kept_raw.push(s);
        }
    }

    // Partition by type
    let mut videos: Vec<RawStream> = Vec::new();
    let mut audios: Vec<RawStream> = Vec::new();
    let mut subs: Vec<RawStream> = Vec::new();
    let mut attachments: Vec<RawStream> = Vec::new();
    let mut datas: Vec<RawStream> = Vec::new();

    for s in kept_raw {
        match s.codec_type.as_str() {
            "video" => {
                if s.attached_pic {
                    attachments.push(s);
                } else {
                    videos.push(s);
                }
            }
            "audio" => audios.push(s),
            "subtitle" => subs.push(s),
            "attachment" => attachments.push(s),
            "data" => datas.push(s),
            _ => {}
        }
    }

    // 2. Audio-only container handling
    if audio_only {
        ensure!(
            !audios.is_empty(),
            "Cannot transcode to audio-only container '{target_container}': source contains no audio streams"
        );
        if !videos.is_empty() {
            videos.clear();
        }
        subs.clear();
        if !attachments.is_empty() {
            attachments.clear();
        }
        datas.clear();
    }

    // 3. Attachments & data streams safety checks
    let preserve_data = inp.preserve_data_streams
        || inp.reorder.is_some_and(|r| {
            r.preserve_data_streams && r.stream_type_order.iter().any(|t| t == "data")
        });
    let remove_data_explicit = inp.remove_rules.iter().any(|r| r.remove_data_streams);
    if remove_data_explicit || !preserve_data {
        datas.clear();
    } else if inp.force_conform && (is_mp4_like(&target_container) || target_container == "webm") {
        if !datas.is_empty() {
            notes.push(format!(
                "Force conform dropped {} incompatible data stream(s) for {target_container}",
                datas.len()
            ));
            datas.clear();
        }
    }

    if inp.strip_attachments {
        attachments.clear();
    } else if !attachments.is_empty() && target_container != "mkv" {
        if inp.force_conform {
            notes.push(format!(
                "Force conform dropped {} attachment(s) unsupported in '{target_container}'",
                attachments.len()
            ));
            attachments.clear();
        } else {
            return Err(anyhow!(
                "Cannot preserve {} attachment(s) in '{target_container}'. Choose MKV, enable Force Conform, or explicitly strip attachments.",
                attachments.len()
            ));
        }
    }
    // Check embedded attached_pic cover art when encoding with FFmpeg
    if !audio_only && attachments.iter().any(|a| a.attached_pic) {
        if inp.force_conform || inp.strip_attachments {
            attachments.retain(|a| !a.attached_pic);
        } else if inp.remove_rules.iter().any(|r| r.remove_image_streams) {
            attachments.retain(|a| !a.attached_pic);
        }
    }

    // 4. Filter audio tracks
    let mut planned_audios: Vec<PlannedOutStream> = Vec::new();
    let orig_audios = audios.clone();
    if let Some(af) = inp.audio_filter {
        let ax = inp.audio_track_extras;
        let mut filtered: Vec<RawStream> = audios
            .into_iter()
            .filter(|a| {
                if !af.keep_languages.is_empty() && !ax.keep_unlisted_languages {
                    if !af.keep_languages.contains(&a.normalized_language()) {
                        return false;
                    }
                }
                if af.remove_commentary && a.is_commentary {
                    return false;
                }
                if af.remove_descriptive && a.is_descriptive {
                    return false;
                }
                if !ax.remove_channels.is_empty() && ax.remove_channels.contains(&a.channels) {
                    return false;
                }
                // Combined codec + channels + language removal predicate
                let has_combo = !ax.remove_match_codecs.is_empty()
                    || ax.remove_match_channels > 0
                    || !ax.remove_match_languages.is_empty();
                if has_combo {
                    let codec_ok = ax.remove_match_codecs.is_empty()
                        || ax
                            .remove_match_codecs
                            .contains(&normalize_audio_codec(&a.codec_name));
                    let ch_ok =
                        ax.remove_match_channels <= 0 || a.channels == ax.remove_match_channels;
                    let lang_ok = ax.remove_match_languages.is_empty()
                        || ax.remove_match_languages.contains(&a.normalized_language());
                    if codec_ok && ch_ok && lang_ok {
                        return false;
                    }
                }
                true
            })
            .collect();

        if !af.remove_codecs.is_empty() {
            let norm_drop: Vec<String> = af
                .remove_codecs
                .iter()
                .map(|c| normalize_audio_codec(c))
                .collect();
            let without: Vec<RawStream> = filtered
                .iter()
                .filter(|a| !norm_drop.contains(&normalize_audio_codec(&a.codec_name)))
                .cloned()
                .collect();
            if !without.is_empty() {
                filtered = without;
            }
        }

        if ax.keep_exact_channels > 0 {
            let exact: Vec<RawStream> = filtered
                .iter()
                .filter(|a| a.channels == ax.keep_exact_channels)
                .cloned()
                .collect();
            if !exact.is_empty() {
                filtered = exact;
            }
        }

        if filtered.is_empty() && af.fallback_keep_original && !orig_audios.is_empty() {
            notes.push("Audio filter matched no tracks; falling back to original audio".into());
            filtered = orig_audios.clone();
        }

        if af.reorder_by_language {
            let lang_rank = |lang: &str| -> usize {
                af.keep_languages
                    .iter()
                    .position(|l| l == lang)
                    .unwrap_or(usize::MAX)
            };
            filtered.sort_by_key(|a| {
                (
                    lang_rank(&a.normalized_language()),
                    a.is_commentary || a.is_descriptive,
                    std::cmp::Reverse(a.channels),
                    a.index,
                )
            });
        }

        if ax.keep_one_only && filtered.len() > 1 {
            filtered.truncate(1);
            notes.push("Kept single highest-priority matching audio track (keepOneOnly)".into());
        }

        for a in filtered {
            let tag_lang =
                if !ax.tag_missing_language.is_empty() && a.normalized_language() == "und" {
                    Some(ax.tag_missing_language.clone())
                } else {
                    None
                };
            planned_audios.push(PlannedOutStream {
                kind: "audio".into(),
                source_index: a.index,
                codec_name: a.codec_name,
                language: a.language,
                tag_language_override: tag_lang,
                title: a.title,
                clear_title: false,
                channels: a.channels,
                sample_rate: a.sample_rate,
                bitrate_bps: a.bitrate_bps,
                is_default: a.is_default,
                is_forced: a.is_forced,
                is_commentary: a.is_commentary,
                is_descriptive: a.is_descriptive,
                is_original: a.is_original,
                is_image_sub: false,
                loudnorm_tagged: a.loudnorm_tagged,
                audio_encode: None,
                sub_codec: String::new(),
                synthesized: false,
            });
        }

        // Legacy compat track from ffmpeg_audio_tracks
        if af.add_compat_track != CompatTrackMode::None && !planned_audios.is_empty() {
            let target_ch = af.add_compat_track.target_channels();
            let target_codec = normalize_audio_codec(af.add_compat_track.codec());
            let already_exists = planned_audios.iter().any(|a| {
                let norm = normalize_audio_codec(&a.codec_name);
                if af.add_compat_track == CompatTrackMode::AacStereo {
                    a.channels <= 2
                        && matches!(norm.as_str(), "aac" | "ac3" | "eac3" | "mp3" | "opus")
                } else {
                    norm == target_codec && a.channels == target_ch
                }
            });
            if !already_exists {
                let src = planned_audios[0].clone();
                let synth_ch = src.channels.min(target_ch).max(1);
                let br_kbps = af
                    .add_compat_track
                    .bitrate()
                    .trim_end_matches('k')
                    .parse::<i64>()
                    .unwrap_or(192);
                let synth = PlannedOutStream {
                    kind: "audio".into(),
                    source_index: src.source_index,
                    codec_name: target_codec.clone(),
                    language: src.language.clone(),
                    tag_language_override: src.tag_language_override.clone(),
                    title: Some(af.add_compat_track.label().to_string()),
                    clear_title: false,
                    channels: synth_ch,
                    sample_rate: src.sample_rate,
                    bitrate_bps: Some(br_kbps * 1000),
                    is_default: af.compat_placement == CompatPlacement::FirstDefault,
                    is_forced: false,
                    is_commentary: false,
                    is_descriptive: false,
                    is_original: false,
                    is_image_sub: false,
                    loudnorm_tagged: false,
                    audio_encode: Some(AudioOutEncoding {
                        encoder: audio_encoder_for_codec(&target_codec)?.to_string(),
                        target_codec,
                        channels: Some(synth_ch),
                        bitrate_kbps: Some(br_kbps),
                        sample_rate: None,
                        apply_drc: false,
                    }),
                    sub_codec: String::new(),
                    synthesized: true,
                };
                if af.compat_placement == CompatPlacement::FirstDefault {
                    planned_audios.insert(0, synth);
                } else {
                    planned_audios.insert(1.min(planned_audios.len()), synth);
                }
            }
        }
    } else {
        for a in audios {
            planned_audios.push(PlannedOutStream {
                kind: "audio".into(),
                source_index: a.index,
                codec_name: a.codec_name,
                language: a.language,
                tag_language_override: None,
                title: a.title,
                clear_title: false,
                channels: a.channels,
                sample_rate: a.sample_rate,
                bitrate_bps: a.bitrate_bps,
                is_default: a.is_default,
                is_forced: a.is_forced,
                is_commentary: a.is_commentary,
                is_descriptive: a.is_descriptive,
                is_original: a.is_original,
                is_image_sub: false,
                loudnorm_tagged: a.loudnorm_tagged,
                audio_encode: None,
                sub_codec: String::new(),
                synthesized: false,
            });
        }
    }

    // 5. Apply `ffmpeg_ensure_audio` rules (ensure_once, add_per_source, replace_matching)
    for rule in inp.ensure_audio_rules {
        let encoder = audio_encoder_for_codec(&rule.codec)?.to_string();
        let target_codec = normalize_audio_codec(&rule.codec);
        let eff_bitrate = if rule.bitrate_kbps > 0 {
            rule.bitrate_kbps
        } else {
            default_audio_bitrate_kbps(&target_codec, rule.channels)
        };
        let eff_sr = if rule.sample_rate > 0 {
            Some(rule.sample_rate)
        } else {
            None
        };

        let track_matches_target = |a: &PlannedOutStream| -> bool {
            let lang_now = a
                .tag_language_override
                .as_deref()
                .or(a.language.as_deref())
                .map(normalize_language_code)
                .unwrap_or_else(|| "und".to_string());
            let lang_ok = rule.language.is_empty() || lang_now == rule.language;
            let codec_ok = normalize_audio_codec(&a.codec_name) == target_codec;
            let ch_ok = a.channels == rule.channels;
            let sr_ok = eff_sr.is_none() || a.sample_rate == eff_sr;
            lang_ok && codec_ok && ch_ok && sr_ok
        };

        let is_eligible_source = |a: &PlannedOutStream| -> bool {
            if a.synthesized {
                return false;
            }
            if rule.only_if_source_channels_gte > 0 && a.channels < rule.only_if_source_channels_gte
            {
                return false;
            }
            if !rule.only_if_source_codecs.is_empty()
                && !rule
                    .only_if_source_codecs
                    .contains(&normalize_audio_codec(&a.codec_name))
            {
                return false;
            }
            true
        };

        let make_title = |src: &PlannedOutStream| -> Option<String> {
            if rule.title_template.eq_ignore_ascii_case("preserve_source") {
                return src.title.clone();
            }
            if !rule.title_template.is_empty() {
                return Some(rule.title_template.clone());
            }
            let lang_code = src
                .tag_language_override
                .as_deref()
                .or(src.language.as_deref())
                .map(normalize_language_code)
                .unwrap_or_else(|| "und".to_string());
            Some(format!(
                "{} {} ({})",
                language_display_name(&lang_code),
                channel_layout_label(rule.channels),
                target_codec.to_uppercase()
            ))
        };

        match rule.mode.as_str() {
            "replace_matching" => {
                for a in &mut planned_audios {
                    if !is_eligible_source(a) {
                        continue;
                    }
                    let lang_now = a
                        .tag_language_override
                        .as_deref()
                        .or(a.language.as_deref())
                        .map(normalize_language_code)
                        .unwrap_or_else(|| "und".to_string());
                    if !rule.language.is_empty() && lang_now != rule.language {
                        continue;
                    }
                    if normalize_audio_codec(&a.codec_name) == target_codec
                        && a.channels == rule.channels
                        && (eff_sr.is_none() || a.sample_rate == eff_sr)
                    {
                        continue;
                    }
                    let new_title = make_title(a);
                    a.codec_name = target_codec.clone();
                    a.channels = rule.channels;
                    if let Some(sr) = eff_sr {
                        a.sample_rate = Some(sr);
                    }
                    a.title = new_title;
                    a.audio_encode = Some(AudioOutEncoding {
                        encoder: encoder.clone(),
                        target_codec: target_codec.clone(),
                        channels: Some(rule.channels),
                        bitrate_kbps: (eff_bitrate > 0).then_some(eff_bitrate),
                        sample_rate: eff_sr,
                        apply_drc: false,
                    });
                    a.synthesized = true;
                }
            }
            "add_per_source" => {
                let mut next_list: Vec<PlannedOutStream> =
                    Vec::with_capacity(planned_audios.len() * 2);
                let mut added_at_front: Vec<PlannedOutStream> = Vec::new();
                let mut added_at_end: Vec<PlannedOutStream> = Vec::new();
                for a in planned_audios.iter() {
                    let lang_now = a
                        .tag_language_override
                        .as_deref()
                        .or(a.language.as_deref())
                        .map(normalize_language_code)
                        .unwrap_or_else(|| "und".to_string());
                    let lang_ok = rule.language.is_empty() || lang_now == rule.language;
                    let eligible = is_eligible_source(a) && lang_ok;
                    let already_same = normalize_audio_codec(&a.codec_name) == target_codec
                        && a.channels == rule.channels
                        && (eff_sr.is_none() || a.sample_rate == eff_sr);
                    if rule.placement == "after_source" {
                        next_list.push(a.clone());
                    }
                    if eligible && !already_same {
                        let synth = PlannedOutStream {
                            kind: "audio".into(),
                            source_index: a.source_index,
                            codec_name: target_codec.clone(),
                            language: a.language.clone(),
                            tag_language_override: a.tag_language_override.clone(),
                            title: make_title(a),
                            clear_title: false,
                            channels: rule.channels,
                            sample_rate: eff_sr.or(a.sample_rate),
                            bitrate_bps: (eff_bitrate > 0).then_some(eff_bitrate * 1000),
                            is_default: rule.placement == "first_default",
                            is_forced: false,
                            is_commentary: a.is_commentary,
                            is_descriptive: a.is_descriptive,
                            is_original: false,
                            is_image_sub: false,
                            loudnorm_tagged: false,
                            audio_encode: Some(AudioOutEncoding {
                                encoder: encoder.clone(),
                                target_codec: target_codec.clone(),
                                channels: Some(rule.channels),
                                bitrate_kbps: (eff_bitrate > 0).then_some(eff_bitrate),
                                sample_rate: eff_sr,
                                apply_drc: false,
                            }),
                            sub_codec: String::new(),
                            synthesized: true,
                        };
                        match rule.placement.as_str() {
                            "first_default" => added_at_front.push(synth),
                            "after_source" => next_list.push(synth),
                            _ => added_at_end.push(synth),
                        }
                    }
                    if rule.placement != "after_source" {
                        next_list.push(a.clone());
                    }
                }
                if !added_at_front.is_empty() {
                    added_at_front.extend(next_list);
                    next_list = added_at_front;
                }
                next_list.extend(added_at_end);
                planned_audios = next_list;
            }
            _ => {
                // ensure_once (idempotent!)
                if !planned_audios.iter().any(track_matches_target) {
                    let candidate = planned_audios
                        .iter()
                        .filter(|a| {
                            is_eligible_source(a)
                                && !a.is_commentary
                                && !a.is_descriptive
                                && (rule.language.is_empty()
                                    || a.tag_language_override
                                        .as_deref()
                                        .or(a.language.as_deref())
                                        .map(normalize_language_code)
                                        .unwrap_or_else(|| "und".to_string())
                                        == rule.language)
                        })
                        .max_by_key(|a| a.channels)
                        .or_else(|| {
                            if rule.fallback_any_language {
                                planned_audios
                                    .iter()
                                    .filter(|a| is_eligible_source(a))
                                    .max_by_key(|a| a.channels)
                            } else {
                                None
                            }
                        })
                        .cloned();

                    if let Some(src) = candidate {
                        let synth = PlannedOutStream {
                            kind: "audio".into(),
                            source_index: src.source_index,
                            codec_name: target_codec.clone(),
                            language: if !rule.language.is_empty() && src.language.is_none() {
                                Some(rule.language.clone())
                            } else {
                                src.language.clone()
                            },
                            tag_language_override: src.tag_language_override.clone(),
                            title: make_title(&src),
                            clear_title: false,
                            channels: rule.channels,
                            sample_rate: eff_sr.or(src.sample_rate),
                            bitrate_bps: (eff_bitrate > 0).then_some(eff_bitrate * 1000),
                            is_default: rule.placement == "first_default",
                            is_forced: false,
                            is_commentary: false,
                            is_descriptive: false,
                            is_original: false,
                            is_image_sub: false,
                            loudnorm_tagged: false,
                            audio_encode: Some(AudioOutEncoding {
                                encoder: encoder.clone(),
                                target_codec: target_codec.clone(),
                                channels: Some(rule.channels),
                                bitrate_kbps: (eff_bitrate > 0).then_some(eff_bitrate),
                                sample_rate: eff_sr,
                                apply_drc: false,
                            }),
                            sub_codec: String::new(),
                            synthesized: true,
                        };
                        match rule.placement.as_str() {
                            "first_default" => planned_audios.insert(0, synth),
                            "end" => planned_audios.push(synth),
                            _ => planned_audios.insert(1.min(planned_audios.len()), synth),
                        }
                        notes.push(format!(
                            "Synthesized {} {}ch audio stream from source 0:{}",
                            target_codec, rule.channels, src.source_index
                        ));
                    }
                } else {
                    notes.push(format!(
                        "Audio variant {} {}ch already present; skipped duplicate synthesis",
                        target_codec, rule.channels
                    ));
                }
            }
        }
    }

    // 6. Apply `ffmpeg_audio` mode & container conformance to non-synthesized audio streams
    for a in &mut planned_audios {
        if a.audio_encode.is_some() {
            continue;
        }
        let src_norm = normalize_audio_codec(&a.codec_name);
        let codec_matches_filter = inp.audio_extras.only_source_codecs.is_empty()
            || inp.audio_extras.only_source_codecs.contains(&src_norm);

        let mut enc_opt: Option<AudioOutEncoding> = if !codec_matches_filter {
            None
        } else {
            match inp.audio_mode {
                "aac_stereo" => Some(AudioOutEncoding {
                    encoder: "aac".into(),
                    target_codec: "aac".into(),
                    channels: Some(2),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        192
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "aac_stereo_drc" => Some(AudioOutEncoding {
                    encoder: "aac".into(),
                    target_codec: "aac".into(),
                    channels: Some(2),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        192
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: true,
                }),
                "aac_51" => Some(AudioOutEncoding {
                    encoder: "aac".into(),
                    target_codec: "aac".into(),
                    channels: Some(a.channels.clamp(1, 6)),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        384
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "opus" => Some(AudioOutEncoding {
                    encoder: "libopus".into(),
                    target_codec: "opus".into(),
                    channels: (inp.audio_extras.channels > 0).then_some(inp.audio_extras.channels),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        160
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "mp3" => Some(AudioOutEncoding {
                    encoder: "libmp3lame".into(),
                    target_codec: "mp3".into(),
                    channels: (inp.audio_extras.channels > 0).then_some(inp.audio_extras.channels),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        192
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "flac" => Some(AudioOutEncoding {
                    encoder: "flac".into(),
                    target_codec: "flac".into(),
                    channels: (inp.audio_extras.channels > 0).then_some(inp.audio_extras.channels),
                    bitrate_kbps: None,
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "ac3" => Some(AudioOutEncoding {
                    encoder: "ac3".into(),
                    target_codec: "ac3".into(),
                    channels: (inp.audio_extras.channels > 0).then_some(inp.audio_extras.channels),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        default_audio_bitrate_kbps("ac3", a.channels)
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "eac3" => Some(AudioOutEncoding {
                    encoder: "eac3".into(),
                    target_codec: "eac3".into(),
                    channels: (inp.audio_extras.channels > 0).then_some(inp.audio_extras.channels),
                    bitrate_kbps: Some(if inp.audio_extras.bitrate_kbps > 0 {
                        inp.audio_extras.bitrate_kbps
                    } else {
                        default_audio_bitrate_kbps("eac3", a.channels)
                    }),
                    sample_rate: (inp.audio_extras.sample_rate > 0)
                        .then_some(inp.audio_extras.sample_rate),
                    apply_drc: inp.audio_extras.apply_drc,
                }),
                "standardize_codec" | "custom" => {
                    let tc = if inp.audio_extras.target_codec.is_empty() {
                        "aac".to_string()
                    } else {
                        inp.audio_extras.target_codec.clone()
                    };
                    if inp.audio_mode == "standardize_codec"
                        && src_norm == tc
                        && (inp.audio_extras.channels <= 0
                            || inp.audio_extras.channels == a.channels)
                        && inp.audio_extras.bitrate_kbps <= 0
                        && inp.audio_extras.sample_rate <= 0
                        && !inp.audio_extras.apply_drc
                    {
                        None // Already target codec; copy untouched!
                    } else {
                        let enc = audio_encoder_for_codec(&tc)?.to_string();
                        let ch = if inp.audio_extras.channels > 0 {
                            Some(inp.audio_extras.channels)
                        } else {
                            None // Preserve per-stream channel layout!
                        };
                        let br = if tc == "flac" {
                            None
                        } else if inp.audio_extras.bitrate_kbps > 0 {
                            Some(inp.audio_extras.bitrate_kbps)
                        } else if inp.audio_mode == "standardize_codec" {
                            // Preserve per-stream source bitrate when known, clamped to sane bounds
                            a.bitrate_bps
                                .map(|b| (b / 1000).clamp(64, 640))
                                .or_else(|| Some(default_audio_bitrate_kbps(&tc, a.channels)))
                        } else {
                            Some(default_audio_bitrate_kbps(&tc, ch.unwrap_or(a.channels)))
                        };
                        Some(AudioOutEncoding {
                            encoder: enc,
                            target_codec: tc,
                            channels: ch,
                            bitrate_kbps: br,
                            sample_rate: (inp.audio_extras.sample_rate > 0)
                                .then_some(inp.audio_extras.sample_rate),
                            apply_drc: inp.audio_extras.apply_drc,
                        })
                    }
                }
                _ => None, // copy
            }
        };

        // Audio-only container auto-codec when audio_mode == "copy" and source codec mismatches
        if enc_opt.is_none()
            && audio_only
            && !is_audio_compatible_with_container(&src_norm, &target_container)
        {
            let (enc, tc) = match target_container.as_str() {
                "mp3" => ("libmp3lame", "mp3"),
                "flac" => ("flac", "flac"),
                "m4a" => ("aac", "aac"),
                "opus" | "ogg" => ("libopus", "opus"),
                _ => ("aac", "aac"),
            };
            let br = if tc == "flac" {
                None
            } else if inp.audio_extras.bitrate_kbps > 0 {
                Some(inp.audio_extras.bitrate_kbps)
            } else {
                Some(default_audio_bitrate_kbps(tc, a.channels))
            };
            enc_opt = Some(AudioOutEncoding {
                encoder: enc.into(),
                target_codec: tc.into(),
                channels: (inp.audio_extras.channels > 0).then_some(inp.audio_extras.channels),
                bitrate_kbps: br,
                sample_rate: (inp.audio_extras.sample_rate > 0)
                    .then_some(inp.audio_extras.sample_rate),
                apply_drc: inp.audio_extras.apply_drc,
            });
        }

        // Container force_conform for incompatible audio
        let eff_codec = enc_opt
            .as_ref()
            .map(|e| e.target_codec.as_str())
            .unwrap_or(src_norm.as_str());
        if !is_audio_compatible_with_container(eff_codec, &target_container) {
            if inp.force_conform {
                let (enc, tc) = if target_container == "webm" {
                    ("libopus", "opus")
                } else {
                    ("aac", "aac")
                };
                let ch = if tc == "aac" {
                    Some(a.channels.clamp(1, 6))
                } else {
                    None
                };
                enc_opt = Some(AudioOutEncoding {
                    encoder: enc.into(),
                    target_codec: tc.into(),
                    channels: ch,
                    bitrate_kbps: Some(default_audio_bitrate_kbps(tc, ch.unwrap_or(a.channels))),
                    sample_rate: None,
                    apply_drc: false,
                });
                notes.push(format!(
                    "Force conform transcoding incompatible audio 0:{} ({src_norm}) -> {tc} for {target_container}",
                    a.source_index
                ));
            } else if target_container == "webm" {
                return Err(anyhow!(
                    "Audio codec '{eff_codec}' on stream 0:{} is incompatible with WebM; select Opus audio or enable Force Conform",
                    a.source_index
                ));
            }
        }

        if let Some(enc) = enc_opt {
            if let Some(ch) = enc.channels {
                a.channels = ch;
            }
            a.codec_name = enc.target_codec.clone();
            a.audio_encode = Some(enc);
        }
    }

    // 7. Filter subtitles
    let mut planned_subs: Vec<PlannedOutStream> = Vec::new();
    if !inp.strip_subtitles && !audio_only {
        let sx = inp.subtitle_track_extras;
        let filtered_subs: Vec<RawStream> = if let Some(sf) = inp.subtitle_filter {
            let mut list: Vec<RawStream> = subs
                .into_iter()
                .filter(|s| {
                    if sf.remove_image_subs && s.is_image_sub {
                        return false;
                    }
                    if !sx.remove_codecs.is_empty()
                        && sx
                            .remove_codecs
                            .contains(&normalize_subtitle_codec(&s.codec_name))
                    {
                        return false;
                    }
                    if sf.remove_sdh && s.is_sdh {
                        return false;
                    }
                    if sf.remove_commentary && s.is_commentary {
                        return false;
                    }
                    if !sf.keep_languages.is_empty() && !sx.keep_unlisted_languages {
                        let lang_match = sf.keep_languages.contains(&s.normalized_language());
                        if !lang_match {
                            if sf.keep_forced && s.is_forced {
                                return true;
                            }
                            return false;
                        }
                    }
                    true
                })
                .collect();

            if sf.reorder_by_language {
                let lang_rank = |lang: &str| -> usize {
                    sf.keep_languages
                        .iter()
                        .position(|l| l == lang)
                        .unwrap_or(usize::MAX)
                };
                list.sort_by_key(|s| (lang_rank(&s.normalized_language()), !s.is_forced, s.index));
            }
            list
        } else {
            subs
        };

        let conv_target = inp
            .subtitle_filter
            .map(|sf| sf.convert_text_to.as_str())
            .unwrap_or("copy");

        for s in filtered_subs {
            if is_mp4_like(&target_container) {
                if s.is_image_sub {
                    if inp.force_conform {
                        notes.push(format!(
                            "Force conform dropped incompatible bitmap subtitle 0:{} ({}) for {target_container}",
                            s.index, s.codec_name
                        ));
                        continue;
                    } else {
                        return Err(anyhow!(
                            "Cannot preserve bitmap subtitle 0:{} ({}) in {target_container}. Enable Remove image/bitmap subs, Force Conform, or choose MKV.",
                            s.index, s.codec_name
                        ));
                    }
                }
            } else if target_container == "webm" {
                let norm = normalize_subtitle_codec(&s.codec_name);
                if norm != "webvtt" {
                    if inp.force_conform {
                        notes.push(format!(
                            "Force conform dropped non-WebVTT subtitle 0:{} ({}) for webm",
                            s.index, s.codec_name
                        ));
                        continue;
                    } else {
                        return Err(anyhow!(
                            "Cannot preserve subtitle 0:{} ({}) in WebM; strip subtitles or enable Force Conform.",
                            s.index, s.codec_name
                        ));
                    }
                }
            }

            let sub_codec = if is_mp4_like(&target_container) {
                "mov_text".to_string()
            } else if target_container == "mkv" {
                let norm = normalize_subtitle_codec(&s.codec_name);
                if conv_target == "srt" && !s.is_image_sub {
                    "srt".to_string()
                } else if inp.force_conform && norm == "mov_text" {
                    "srt".to_string()
                } else {
                    "copy".to_string()
                }
            } else {
                "copy".to_string()
            };

            let tag_lang =
                if !sx.tag_missing_language.is_empty() && s.normalized_language() == "und" {
                    Some(sx.tag_missing_language.clone())
                } else {
                    None
                };

            planned_subs.push(PlannedOutStream {
                kind: "subtitle".into(),
                source_index: s.index,
                codec_name: s.codec_name,
                language: s.language,
                tag_language_override: tag_lang,
                title: s.title,
                clear_title: false,
                channels: 0,
                sample_rate: None,
                bitrate_bps: None,
                is_default: s.is_default,
                is_forced: s.is_forced,
                is_commentary: s.is_commentary,
                is_descriptive: false,
                is_original: false,
                is_image_sub: s.is_image_sub,
                loudnorm_tagged: false,
                audio_encode: None,
                sub_codec,
                synthesized: false,
            });
        }
    }

    // 8. Build video, attachment, and data planned streams
    let planned_videos: Vec<PlannedOutStream> = videos
        .into_iter()
        .map(|v| PlannedOutStream {
            kind: "video".into(),
            source_index: v.index,
            codec_name: v.codec_name,
            language: v.language,
            tag_language_override: None,
            title: v.title,
            clear_title: false,
            channels: 0,
            sample_rate: None,
            bitrate_bps: v.bitrate_bps,
            is_default: v.is_default,
            is_forced: false,
            is_commentary: false,
            is_descriptive: false,
            is_original: false,
            is_image_sub: false,
            loudnorm_tagged: false,
            audio_encode: None,
            sub_codec: String::new(),
            synthesized: false,
        })
        .collect();

    let planned_attachments: Vec<PlannedOutStream> = attachments
        .into_iter()
        .map(|a| PlannedOutStream {
            kind: "attachment".into(),
            source_index: a.index,
            codec_name: a.codec_name,
            language: a.language,
            tag_language_override: None,
            title: a.title,
            clear_title: false,
            channels: 0,
            sample_rate: None,
            bitrate_bps: None,
            is_default: false,
            is_forced: false,
            is_commentary: false,
            is_descriptive: false,
            is_original: false,
            is_image_sub: false,
            loudnorm_tagged: false,
            audio_encode: None,
            sub_codec: String::new(),
            synthesized: false,
        })
        .collect();

    let planned_datas: Vec<PlannedOutStream> = datas
        .into_iter()
        .map(|d| PlannedOutStream {
            kind: "data".into(),
            source_index: d.index,
            codec_name: d.codec_name,
            language: d.language,
            tag_language_override: None,
            title: d.title,
            clear_title: false,
            channels: 0,
            sample_rate: None,
            bitrate_bps: None,
            is_default: false,
            is_forced: false,
            is_commentary: false,
            is_descriptive: false,
            is_original: false,
            is_image_sub: false,
            loudnorm_tagged: false,
            audio_encode: None,
            sub_codec: String::new(),
            synthesized: false,
        })
        .collect();

    // 9. Combine & optionally reorder streams by multi-key `StreamReorderConfig`
    let mut all_out: Vec<PlannedOutStream> = Vec::new();
    all_out.extend(planned_videos);
    all_out.extend(planned_audios);
    all_out.extend(planned_subs);
    all_out.extend(planned_attachments);
    all_out.extend(planned_datas);

    if let Some(rc) = inp.reorder {
        let type_rank = |k: &str| -> usize {
            rc.stream_type_order
                .iter()
                .position(|t| t == k)
                .unwrap_or(usize::MAX)
        };
        let lang_rank = |s: &PlannedOutStream| -> usize {
            let l = s
                .tag_language_override
                .as_deref()
                .or(s.language.as_deref())
                .map(normalize_language_code)
                .unwrap_or_else(|| "und".to_string());
            rc.language_order
                .iter()
                .position(|x| x == &l)
                .unwrap_or(usize::MAX)
        };
        let ch_rank = |ch: i64| -> i64 {
            match rc.channel_order.as_str() {
                "asc" => ch,
                "custom" => rc
                    .custom_channel_order
                    .iter()
                    .position(|&c| c == ch)
                    .map(|p| p as i64)
                    .unwrap_or(i64::MAX),
                _ => -ch, // desc (highest channels first)
            }
        };
        let codec_rank = |c: &str| -> usize {
            let norm = normalize_video_or_audio_codec(c);
            rc.codec_order
                .iter()
                .position(|x| x == &norm)
                .unwrap_or(usize::MAX)
        };

        all_out.sort_by(|a, b| {
            for key in &rc.sort_keys {
                let ord = match key.as_str() {
                    "type" | "stream_type" => type_rank(&a.kind).cmp(&type_rank(&b.kind)),
                    "language" | "lang" => lang_rank(a).cmp(&lang_rank(b)),
                    "channels" | "channel" => ch_rank(a.channels).cmp(&ch_rank(b.channels)),
                    "codec" => codec_rank(&a.codec_name).cmp(&codec_rank(&b.codec_name)),
                    _ => std::cmp::Ordering::Equal,
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            a.source_index.cmp(&b.source_index)
        });
    }

    // Apply audio default flags (either defaultChannels or setDefaultFirst)
    {
        let mut audio_indices: Vec<usize> = all_out
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.kind == "audio").then_some(i))
            .collect();
        if inp.audio_track_extras.default_channels > 0 {
            if let Some(&winner) = audio_indices
                .iter()
                .find(|&&i| all_out[i].channels == inp.audio_track_extras.default_channels)
            {
                for &i in &audio_indices {
                    all_out[i].is_default = i == winner;
                }
            }
        } else if inp.audio_filter.is_some_and(|af| af.set_default_first)
            && !audio_indices.is_empty()
        {
            let first = audio_indices[0];
            for &i in &audio_indices {
                all_out[i].is_default = i == first;
            }
        }
        audio_indices.clear();
    }

    // Apply subtitle default flags
    if let Some(sf) = inp.subtitle_filter {
        let sub_indices: Vec<usize> = all_out
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.kind == "subtitle").then_some(i))
            .collect();
        match sf.default_mode {
            SubtitleDefaultMode::Preserve => {}
            SubtitleDefaultMode::ClearAll => {
                for &i in &sub_indices {
                    all_out[i].is_default = false;
                }
            }
            SubtitleDefaultMode::FirstForced => {
                let first_forced = sub_indices.iter().copied().find(|&i| all_out[i].is_forced);
                for &i in &sub_indices {
                    all_out[i].is_default = Some(i) == first_forced;
                }
            }
            SubtitleDefaultMode::First => {
                let first = sub_indices.first().copied();
                for &i in &sub_indices {
                    all_out[i].is_default = Some(i) == first;
                }
            }
        }
    }

    // Apply pattern-based title cleaning (clear only titles matching pattern!)
    let title_regex = if inp.metadata_extras.is_active() {
        Some(
            RegexBuilder::new(&inp.metadata_extras.clean_title_pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| anyhow!("Invalid cleanTitlePattern regex: {e}"))?,
        )
    } else {
        None
    };

    if let Some(ref re) = title_regex {
        if matches!(
            inp.metadata_extras.clean_title_scope.as_str(),
            "all" | "streams" | ""
        ) {
            for s in &mut all_out {
                if let Some(ref t) = s.title {
                    if re.is_match(t) {
                        s.clear_title = true;
                        s.title = None;
                    }
                }
            }
        }
    }

    // 10. Resolve video encoder & check WebM video compatibility
    let mut uses_gpu = false;
    let mut vcodec = "copy".to_string();
    let has_video_out = all_out.iter().any(|s| s.kind == "video");
    if has_video_out && !audio_only {
        let (vc, gpu) = resolve_flow_video_encoder(inp.codec, inp.hw_accel, inp.caps)?;
        vcodec = vc;
        uses_gpu = gpu;

        if target_container == "webm" {
            let src_vcodec = all_out
                .iter()
                .find(|s| s.kind == "video")
                .map(|s| normalize_video_or_audio_codec(&s.codec_name))
                .unwrap_or_default();
            let eff_v = if vcodec == "copy" {
                src_vcodec.as_str()
            } else {
                inp.codec
            };
            let eff_norm = normalize_video_or_audio_codec(eff_v);
            if !matches!(eff_norm.as_str(), "vp8" | "vp9" | "av1") {
                return Err(anyhow!(
                    "Video codec '{eff_v}' is incompatible with WebM container; choose VP9 or AV1 video or MKV container"
                ));
            }
        }
    }

    // 11. Assemble FFmpeg command arguments
    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-nostdin".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-stats_period".to_string(),
        "0.5".to_string(),
    ];

    if has_video_out && vcodec.ends_with("_vaapi") {
        args.extend([
            "-vaapi_device".to_string(),
            "/dev/dri/renderD128".to_string(),
        ]);
    }

    // Pre-input custom arguments go BEFORE -i
    for tok in inp.input_args {
        if !tok.trim().is_empty() {
            args.push(tok.clone());
        }
    }

    args.extend([
        "-i".to_string(),
        inp.input_path.to_string_lossy().to_string(),
    ]);

    if audio_only {
        args.push("-vn".to_string());
    }

    // Emit -map in exact planned order!
    let mut audio_output_source_specs = Vec::new();
    for s in &all_out {
        args.extend(["-map".to_string(), format!("0:{}", s.source_index)]);
        if s.kind == "audio" {
            audio_output_source_specs.push((format!("0:{}", s.source_index), s.loudnorm_tagged));
        }
    }

    // Container metadata & chapter stripping
    let mut strips_chapters = false;
    if let Some(mcfg) = inp.metadata_cleanup {
        if mcfg.strip_all_container_meta {
            args.extend(["-map_metadata".into(), "-1".into()]);
        } else if mcfg.strip_container_title {
            args.extend(["-metadata".into(), "title=".into()]);
        }
        if mcfg.strip_chapters {
            args.extend(["-map_chapters".into(), "-1".into()]);
            strips_chapters = true;
        }
    }
    if let Some(ref re) = title_regex {
        if matches!(
            inp.metadata_extras.clean_title_scope.as_str(),
            "all" | "container" | ""
        ) {
            let container_title = inp
                .input_probe
                .raw_json
                .get("format")
                .and_then(|f| f.get("tags"))
                .and_then(|t| t.as_object())
                .and_then(|tags| {
                    tags.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("title"))
                        .and_then(|(_, v)| v.as_str())
                });
            if container_title.is_some_and(|t| re.is_match(t)) {
                args.extend(["-metadata".into(), "title=".into()]);
            }
        }
    }

    // Video encoding options, filters, rate control, scaling, fps, HDR, closed captions
    let mut extra = inp.extra_args.to_vec();
    if has_video_out && !audio_only {
        let is_copy = vcodec == "copy";
        let mut vf_parts: Vec<String> = Vec::new();
        let mut bsf_v_parts: Vec<String> = Vec::new();

        if let Some((hdr_mode, tonemap_algo, deinterlace, ten_bit_policy, tune)) = inp.hdr_mode {
            let is_dv5 = inp.source_meta.has_dolby_vision && inp.source_meta.dv_profile == Some(5);
            if hdr_mode == "strip_dv_to_hdr10" && is_dv5 {
                return Err(anyhow!(
                    "Cannot strip Dolby Vision RPU from Dolby Vision Profile 5 (no HDR10 base layer)"
                ));
            }
            if hdr_mode == "tonemap_sdr" && is_dv5 {
                return Err(anyhow!(
                    "Dolby Vision Profile 5 cannot be tone-mapped with standard zscale"
                ));
            }
            if is_copy {
                if hdr_mode == "strip_dv_to_hdr10" {
                    let src_is_hevc = inp.input_probe.video_codec.as_deref().is_some_and(|c| {
                        matches!(c.to_ascii_lowercase().as_str(), "hevc" | "h265")
                    });
                    if src_is_hevc {
                        bsf_v_parts.push("filter_units=remove_types=62|63".to_string());
                    }
                }
            } else {
                match deinterlace {
                    "auto_if_interlaced" if inp.source_meta.is_interlaced => {
                        vf_parts.push("bwdif=mode=send_frame:parity=auto:deint=interlaced".into());
                    }
                    "force_bwdif" => vf_parts.push("bwdif=mode=send_frame".into()),
                    "force_yadif" => vf_parts.push("yadif=mode=send_frame".into()),
                    _ => {}
                }
                if let Some(crop) = inp.auto_crop {
                    vf_parts.push(crop.as_vf_filter());
                }
                let tonemapping = hdr_mode == "tonemap_sdr" && inp.source_meta.is_any_hdr();
                if tonemapping {
                    let algo = match tonemap_algo {
                        "mobius" | "reinhard" | "clip" => tonemap_algo,
                        _ => "hable",
                    };
                    vf_parts.push(format!(
                        "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap={algo}:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
                    ));
                    extra.extend([
                        "-color_primaries".into(),
                        "bt709".into(),
                        "-color_trc".into(),
                        "bt709".into(),
                        "-colorspace".into(),
                        "bt709".into(),
                    ]);
                } else if matches!(hdr_mode, "preserve_hdr" | "strip_dv_to_hdr10")
                    && inp.source_meta.is_any_hdr()
                {
                    let primaries = inp
                        .source_meta
                        .color_primaries
                        .as_deref()
                        .unwrap_or("bt2020");
                    let transfer = inp.source_meta.color_transfer.as_deref().unwrap_or(
                        if inp.source_meta.has_hlg && !inp.source_meta.has_hdr10 {
                            "arib-std-b67"
                        } else {
                            "smpte2084"
                        },
                    );
                    let space = inp.source_meta.color_space.as_deref().unwrap_or("bt2020nc");
                    extra.extend([
                        "-color_primaries".into(),
                        primaries.into(),
                        "-color_trc".into(),
                        transfer.into(),
                        "-colorspace".into(),
                        space.into(),
                    ]);
                }
                if !extra.iter().any(|a| a == "-pix_fmt") {
                    let is_hevc_or_av1_or_vp9 = matches!(
                        normalize_video_or_audio_codec(inp.codec).as_str(),
                        "hevc" | "av1" | "vp9"
                    );
                    let want_10bit = match ten_bit_policy {
                        "force_8bit" => false,
                        "force_10bit" => is_hevc_or_av1_or_vp9 && !tonemapping,
                        _ => {
                            is_hevc_or_av1_or_vp9
                                && !tonemapping
                                && (inp.source_meta.is_any_hdr()
                                    || inp.input_probe.video_bit_depth.unwrap_or(8) >= 10)
                        }
                    };
                    if want_10bit {
                        let pf = if uses_gpu { "p010le" } else { "yuv420p10le" };
                        extra.extend(["-pix_fmt".into(), pf.into()]);
                    } else if ten_bit_policy == "force_8bit" {
                        extra.extend(["-pix_fmt".into(), "yuv420p".into()]);
                    }
                }
                if tune != "none" {
                    let tune_ok = match vcodec.as_str() {
                        "libx264" => matches!(tune, "film" | "animation" | "grain" | "fastdecode"),
                        "libx265" => matches!(tune, "animation" | "grain" | "fastdecode"),
                        _ => false,
                    };
                    if tune_ok {
                        extra.extend(["-tune".into(), tune.into()]);
                    }
                }
            }
        } else if !is_copy {
            if let Some(crop) = inp.auto_crop {
                vf_parts.push(crop.as_vf_filter());
            }
        }

        // Scaling (downscale_only | exact_height | fit_box)
        if !is_copy && (inp.max_height > 0 || inp.video_extras.target_width > 0) {
            let eff_h = inp
                .auto_crop
                .map(|c| c.height as i64)
                .or(inp.input_probe.video_height);
            match inp.video_extras.scale_mode.as_str() {
                "exact_height" if inp.max_height > 0 => {
                    if eff_h != Some(inp.max_height) {
                        vf_parts.push(format!("scale=-2:{}", inp.max_height));
                    }
                }
                "fit_box" if inp.video_extras.target_width > 0 && inp.max_height > 0 => {
                    let w = inp.video_extras.target_width;
                    let h = inp.max_height;
                    vf_parts.push(format!(
                        "scale='if(gt(a,{w}/{h}),{w},-2)':'if(gt(a,{w}/{h}),-2,{h})'"
                    ));
                }
                _ if inp.max_height > 0 => {
                    if eff_h.is_some_and(|h| h > inp.max_height) {
                        vf_parts.push(format!("scale=-2:{}", inp.max_height));
                    }
                }
                _ => {}
            }
        }

        // Framerate cap (never increases lower rate!)
        if !is_copy && inp.video_extras.max_fps > 0.0 {
            let cap = inp.video_extras.max_fps;
            match inp.source_meta.frame_rate {
                Some(src_fps) if src_fps > 0.0 && src_fps <= cap + 0.01 => {
                    notes.push(format!(
                        "Source frame rate {src_fps:.3} fps <= cap {cap} fps; leaving unchanged"
                    ));
                }
                Some(src_fps) if src_fps > cap + 0.01 => {
                    vf_parts.push(format!("fps={cap}"));
                    notes.push(format!("Capping frame rate {src_fps:.3} fps -> {cap} fps"));
                }
                _ => {
                    vf_parts.push(format!("fps=fps='min(source_fps,{cap})'"));
                }
            }
        }

        // Closed caption stripping
        if inp.subtitle_track_extras.remove_closed_captions {
            let src_v = inp
                .input_probe
                .video_codec
                .as_deref()
                .map(normalize_video_or_audio_codec)
                .unwrap_or_default();
            if is_copy {
                match src_v.as_str() {
                    "h264" => bsf_v_parts.push("filter_units=remove_types=6".to_string()),
                    "hevc" => bsf_v_parts.push("filter_units=remove_types=39|40".to_string()),
                    _ => {
                        notes.push(format!(
                            "Closed-caption stream-copy filter not applicable to codec '{src_v}'"
                        ));
                    }
                }
            } else {
                if matches!(
                    vcodec.as_str(),
                    "libx264" | "libx265" | "h264_nvenc" | "hevc_nvenc"
                ) {
                    extra.extend(["-a53cc".into(), "0".into()]);
                }
                if vcodec == "libx264" || vcodec == "h264_nvenc" {
                    bsf_v_parts.push("filter_units=remove_types=6".to_string());
                } else if vcodec == "libx265" || vcodec == "hevc_nvenc" {
                    bsf_v_parts.push("filter_units=remove_types=39|40".to_string());
                }
            }
        }

        // Merge -vf with any extra -vf and VAAPI hwupload
        if vcodec.ends_with("_vaapi") {
            let mut vaapi_ten_bit = false;
            let mut cleaned: Vec<String> = Vec::new();
            let mut i = 0;
            while i < extra.len() {
                if (extra[i] == "-vf" || extra[i] == "-filter:v") && i + 1 < extra.len() {
                    vf_parts.push(extra[i + 1].clone());
                    i += 2;
                    continue;
                }
                if extra[i] == "-pix_fmt" && i + 1 < extra.len() {
                    if extra[i + 1].to_ascii_lowercase().contains("10") {
                        vaapi_ten_bit = true;
                    }
                    i += 2;
                    continue;
                }
                cleaned.push(extra[i].clone());
                i += 1;
            }
            extra = cleaned;
            let vaapi_fmt = if vaapi_ten_bit { "p010" } else { "nv12" };
            vf_parts.push(format!("format={vaapi_fmt},hwupload"));
        } else if !vf_parts.is_empty() {
            let mut cleaned: Vec<String> = Vec::new();
            let mut i = 0;
            while i < extra.len() {
                if (extra[i] == "-vf" || extra[i] == "-filter:v") && i + 1 < extra.len() {
                    vf_parts.push(extra[i + 1].clone());
                    i += 2;
                    continue;
                }
                cleaned.push(extra[i].clone());
                i += 1;
            }
            extra = cleaned;
        }
        if !vf_parts.is_empty() {
            args.extend(["-vf".to_string(), vf_parts.join(",")]);
        }

        args.extend(["-c:v".to_string(), vcodec.clone()]);

        if !is_copy {
            let eff_q = if uses_gpu {
                inp.video_extras.gpu_quality.unwrap_or(inp.quality)
            } else {
                inp.quality
            };
            match inp.video_extras.rate_control.as_str() {
                "fixed_bitrate" => {
                    let target_k = inp.video_extras.target_bitrate_kbps.round() as i64;
                    ensure!(
                        target_k > 0,
                        "fixed_bitrate mode requires targetBitrateKbps > 0"
                    );
                    let max_k = ((target_k as f64) * 1.4).round() as i64;
                    let buf_k = target_k * 2;
                    args.extend([
                        "-b:v".into(),
                        format!("{target_k}k"),
                        "-maxrate".into(),
                        format!("{max_k}k"),
                        "-bufsize".into(),
                        format!("{buf_k}k"),
                    ]);
                    if vcodec == "libvpx-vp9" {
                        args.extend([
                            "-deadline".into(),
                            "good".into(),
                            "-cpu-used".into(),
                            "4".into(),
                        ]);
                    }
                }
                "source_multiplier" => {
                    let src_bps = inp
                        .source_meta
                        .video_bitrate_bps
                        .or(inp.input_probe.bitrate_bps)
                        .filter(|&b| b > 0);
                    let mut target_k = if let Some(bps) = src_bps {
                        ((bps as f64 / 1000.0) * (inp.video_extras.bitrate_multiplier_pct / 100.0))
                            .round() as i64
                    } else {
                        inp.video_extras.target_bitrate_kbps.round() as i64
                    };
                    ensure!(
                        target_k > 0,
                        "Source bitrate is unknown and no positive fallback targetBitrateKbps was configured"
                    );
                    if inp.video_extras.min_bitrate_kbps > 0.0 {
                        target_k = target_k.max(inp.video_extras.min_bitrate_kbps.round() as i64);
                    }
                    if inp.video_extras.max_bitrate_kbps > 0.0 {
                        target_k = target_k.min(inp.video_extras.max_bitrate_kbps.round() as i64);
                    }
                    let max_k = ((target_k as f64) * 1.4).round() as i64;
                    let buf_k = target_k * 2;
                    notes.push(format!(
                        "Computed video target bitrate {target_k}k (source={:?} bps, multiplier={}%, fallback={}k)",
                        src_bps, inp.video_extras.bitrate_multiplier_pct, inp.video_extras.target_bitrate_kbps
                    ));
                    args.extend([
                        "-b:v".into(),
                        format!("{target_k}k"),
                        "-maxrate".into(),
                        format!("{max_k}k"),
                        "-bufsize".into(),
                        format!("{buf_k}k"),
                    ]);
                    if vcodec == "libvpx-vp9" {
                        args.extend([
                            "-deadline".into(),
                            "good".into(),
                            "-cpu-used".into(),
                            "4".into(),
                        ]);
                    }
                }
                _ => {
                    let q = eff_q.to_string();
                    if vcodec.ends_with("_nvenc") {
                        let preset = if inp.preset.starts_with('p') {
                            inp.preset.to_string()
                        } else {
                            "p5".to_string()
                        };
                        args.extend([
                            "-preset".into(),
                            preset,
                            "-rc".into(),
                            "vbr".into(),
                            "-cq".into(),
                            q,
                            "-b:v".into(),
                            "0".into(),
                        ]);
                    } else if vcodec.ends_with("_vaapi") {
                        args.extend(["-qp".into(), q]);
                    } else if vcodec.ends_with("_qsv") {
                        args.extend(["-global_quality".into(), q]);
                    } else if vcodec == "libsvtav1" {
                        args.extend(["-crf".into(), q, "-preset".into(), "6".into()]);
                    } else if vcodec == "libvpx-vp9" {
                        args.extend([
                            "-crf".into(),
                            q,
                            "-b:v".into(),
                            "0".into(),
                            "-deadline".into(),
                            "good".into(),
                            "-cpu-used".into(),
                            "4".into(),
                        ]);
                    } else {
                        let lower_preset = inp.preset.trim().to_ascii_lowercase();
                        let sw_preset = match lower_preset.as_str() {
                            "" | "p5" => "medium",
                            "p1" | "p2" => "ultrafast",
                            "p3" => "veryfast",
                            "p4" => "fast",
                            "p6" => "slow",
                            "p7" => "slower",
                            other => other,
                        };
                        args.extend(["-crf".into(), q, "-preset".into(), sw_preset.into()]);
                    }
                }
            }

            if inp.video_extras.b_frames >= 0 {
                args.extend(["-bf".into(), inp.video_extras.b_frames.to_string()]);
            }
        }

        if !bsf_v_parts.is_empty() {
            args.extend(["-bsf:v".into(), bsf_v_parts.join(",")]);
        }
    }

    // Per-stream metadata, dispositions, audio/subtitle codecs, loudnorm + DRC filters
    let mut v_out = 0usize;
    let mut a_out = 0usize;
    let mut s_out = 0usize;
    let mut t_out = 0usize;
    let mut d_out = 0usize;

    let strip_video_titles = inp.metadata_cleanup.is_some_and(|m| m.strip_video_titles);
    let strip_audio_titles = inp.metadata_cleanup.is_some_and(|m| m.strip_audio_titles);
    let strip_sub_titles = inp
        .metadata_cleanup
        .is_some_and(|m| m.strip_subtitle_titles);
    let norm_audio_titles = inp
        .metadata_cleanup
        .is_some_and(|m| m.normalize_audio_titles);

    for s in &all_out {
        match s.kind.as_str() {
            "video" => {
                if strip_video_titles || s.clear_title {
                    args.extend([format!("-metadata:s:v:{v_out}"), "title=".into()]);
                }
                v_out += 1;
            }
            "audio" => {
                let mut af_parts: Vec<String> = Vec::new();
                let mut encode_for_this = s.audio_encode.clone();

                // Loudnorm for this stream
                if let Some((ln_params, fallback_mode, meas_slice, ln_extras)) = inp.loudnorm {
                    let in_scope = ln_extras.stream_scope != "first_only" || a_out == 0;
                    let skip_tagged = ln_extras.tag_normalized && s.loudnorm_tagged;
                    if in_scope && !skip_tagged {
                        let meas = meas_slice.get(a_out).and_then(|m| m.as_ref());
                        let mut eff_params = ln_params.clone();
                        if ln_extras.max_gain_db > 0.0 {
                            if let Some(m) = meas {
                                if let Ok(measured_i) = m.input_i.trim().parse::<f64>() {
                                    if measured_i.is_finite() {
                                        let capped = measured_i + ln_extras.max_gain_db;
                                        if eff_params.target_i > capped {
                                            eff_params.target_i = capped.clamp(-70.0, -5.0);
                                            notes.push(format!(
                                                "Capped loudnorm gain on audio {a_out} to +{:.1} dB (input {:.1} -> target {:.1} LUFS)",
                                                ln_extras.max_gain_db, measured_i, eff_params.target_i
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        af_parts.push(build_loudnorm_filter(&eff_params, meas));
                        if encode_for_this.is_none() {
                            let (enc, tc, ch, br) = match fallback_mode {
                                "aac_stereo" => ("aac", "aac", Some(2), Some(192)),
                                "opus" => ("libopus", "opus", None, Some(160)),
                                _ => ("aac", "aac", Some(s.channels.clamp(1, 6)), Some(384)),
                            };
                            encode_for_this = Some(AudioOutEncoding {
                                encoder: enc.into(),
                                target_codec: tc.into(),
                                channels: ch,
                                bitrate_kbps: br,
                                sample_rate: None,
                                apply_drc: false,
                            });
                        }
                        if ln_extras.tag_normalized {
                            args.extend([
                                format!("-metadata:s:a:{a_out}"),
                                "HELM_LOUDNORM=done".into(),
                            ]);
                        }
                    } else if skip_tagged {
                        notes.push(format!(
                            "Audio stream {a_out} already carries HELM_LOUDNORM=done; skipping re-normalization"
                        ));
                    }
                }

                if let Some(ref enc) = encode_for_this {
                    if enc.apply_drc {
                        af_parts.push(
                            "acompressor=threshold=-20dB:ratio=4:attack=5:release=50".to_string(),
                        );
                    }
                    args.extend([format!("-c:a:{a_out}"), enc.encoder.clone()]);
                    if let Some(ch) = enc.channels {
                        args.extend([format!("-ac:a:{a_out}"), ch.max(1).to_string()]);
                    }
                    if let Some(br) = enc.bitrate_kbps {
                        if br > 0 {
                            args.extend([format!("-b:a:{a_out}"), format!("{br}k")]);
                        }
                    }
                    if let Some(sr) = enc.sample_rate {
                        if sr > 0 {
                            args.extend([format!("-ar:a:{a_out}"), sr.to_string()]);
                        }
                    }
                } else {
                    args.extend([format!("-c:a:{a_out}"), "copy".into()]);
                }

                if !af_parts.is_empty() {
                    args.extend([format!("-filter:a:{a_out}"), af_parts.join(",")]);
                }

                if let Some(ref lang) = s.tag_language_override {
                    args.extend([format!("-metadata:s:a:{a_out}"), format!("language={lang}")]);
                } else if s.synthesized {
                    if let Some(ref lang) = s.language {
                        args.extend([format!("-metadata:s:a:{a_out}"), format!("language={lang}")]);
                    }
                }

                if norm_audio_titles {
                    let lang_code = s
                        .tag_language_override
                        .as_deref()
                        .or(s.language.as_deref())
                        .map(normalize_language_code)
                        .unwrap_or_else(|| "und".to_string());
                    let label = format!(
                        "{} {} ({})",
                        language_display_name(&lang_code),
                        channel_layout_label(s.channels),
                        s.codec_name.to_uppercase()
                    );
                    args.extend([format!("-metadata:s:a:{a_out}"), format!("title={label}")]);
                } else if s.synthesized {
                    if let Some(ref t) = s.title {
                        args.extend([format!("-metadata:s:a:{a_out}"), format!("title={t}")]);
                    }
                } else if strip_audio_titles || s.clear_title {
                    args.extend([format!("-metadata:s:a:{a_out}"), "title=".into()]);
                }

                if !audio_only {
                    let mut disps: Vec<&str> = Vec::new();
                    if s.is_default {
                        disps.push("default");
                    }
                    if s.is_commentary {
                        disps.push("comment");
                    }
                    if s.is_descriptive {
                        disps.push("visual_impaired");
                    }
                    if s.is_original {
                        disps.push("original");
                    }
                    let disp_val = if disps.is_empty() {
                        "0".to_string()
                    } else {
                        disps.join("+")
                    };
                    args.extend([format!("-disposition:a:{a_out}"), disp_val]);
                }

                a_out += 1;
            }
            "subtitle" => {
                args.extend([format!("-c:s:{s_out}"), s.sub_codec.clone()]);
                if let Some(ref lang) = s.tag_language_override {
                    args.extend([format!("-metadata:s:s:{s_out}"), format!("language={lang}")]);
                }
                if strip_sub_titles || s.clear_title {
                    args.extend([format!("-metadata:s:s:{s_out}"), "title=".into()]);
                }
                let mut disps: Vec<&str> = Vec::new();
                if s.is_default {
                    disps.push("default");
                }
                if s.is_forced {
                    disps.push("forced");
                }
                if s.is_commentary {
                    disps.push("comment");
                }
                let disp_val = if disps.is_empty() {
                    "0".to_string()
                } else {
                    disps.join("+")
                };
                args.extend([format!("-disposition:s:{s_out}"), disp_val]);
                s_out += 1;
            }
            "attachment" => {
                args.extend([format!("-c:t:{t_out}"), "copy".into()]);
                t_out += 1;
            }
            "data" => {
                args.extend([format!("-c:d:{d_out}"), "copy".into()]);
                d_out += 1;
            }
            _ => {}
        }
    }

    if is_mp4_like(&target_container) && !extra.iter().any(|a| a == "-movflags") {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }

    for tok in extra {
        if !tok.trim().is_empty() {
            args.push(tok);
        }
    }

    args.push(inp.output_path.to_string_lossy().to_string());

    let preview = format!(
        "ffmpeg {}",
        args.iter()
            .map(|a| {
                if a.contains(' ') || a.contains('\'') || a.contains('"') {
                    format!("'{}'", a.replace('\'', "'\\''"))
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    );

    Ok(PlannedFlowFfmpeg {
        command: BuiltCommand {
            binary: "ffmpeg".into(),
            args,
            preview,
            uses_gpu,
        },
        target_container,
        notes,
        expected_video_count: v_out,
        expected_audio_count: a_out,
        expected_subtitle_count: s_out,
        retained_indices: all_out.iter().map(|s| s.source_index).collect(),
        expected_data_count: d_out,
        strips_chapters,
        audio_output_source_specs,
    })
}

pub(crate) async fn verify_flow_ffmpeg_output(
    planned: &PlannedFlowFfmpeg,
    input_probe: &MediaProbeSummary,
    output_path: &Path,
    original_size: i64,
    duration_tolerance_pct: f64,
    duration_tolerance_secs: Option<f64>,
) -> Result<VerifiedOutput> {
    let mut dummy_prof = TranscodeProfile::default();
    dummy_prof.target_container = planned.target_container.clone();
    dummy_prof.duration_tolerance_pct = duration_tolerance_pct;
    dummy_prof.duration_tolerance_secs = duration_tolerance_secs;
    dummy_prof.reject_if_larger = false;

    let verified = verify_output_file(
        output_path,
        original_size,
        input_probe.duration_secs,
        &dummy_prof,
    )
    .await?;

    // Restrict the input to the authorized selection. Removing one stream must
    // never switch off chapter or attachment checks for all remaining streams.
    let mut retained = input_probe.clone();
    if let Some(streams) = retained.raw_json["streams"].as_array_mut() {
        streams.retain(|s| {
            s["index"]
                .as_u64()
                .is_some_and(|n| planned.retained_indices.contains(&(n as usize)))
        });
    }
    verify_preservation(&retained, &verified.probe, false, planned.strips_chapters)?;

    let out_streams = parse_raw_streams(&verified.probe.raw_json);
    if planned.expected_data_count > 0 {
        let data_count = out_streams
            .iter()
            .filter(|s| s.codec_type == "data")
            .count();
        ensure!(
            data_count == planned.expected_data_count,
            "Output data stream count mismatch"
        );
    }
    let got_v = out_streams
        .iter()
        .filter(|s| s.codec_type == "video" && !s.attached_pic)
        .count();
    let got_a = out_streams
        .iter()
        .filter(|s| s.codec_type == "audio")
        .count();
    let got_s = out_streams
        .iter()
        .filter(|s| s.codec_type == "subtitle")
        .count();

    ensure!(
        got_v == planned.expected_video_count,
        "Output video stream count mismatch: expected {}, found {got_v}",
        planned.expected_video_count
    );
    ensure!(
        got_a == planned.expected_audio_count,
        "Output audio stream count mismatch: expected {}, found {got_a}",
        planned.expected_audio_count
    );
    ensure!(
        got_s == planned.expected_subtitle_count,
        "Output subtitle stream count mismatch: expected {}, found {got_s}",
        planned.expected_subtitle_count
    );

    Ok(verified)
}

/// Helper to collect distinct subtitle/audio language codes for return-checks or logging.
#[allow(dead_code)]
pub(crate) fn collect_languages(streams: &[PlannedOutStream], kind: &str) -> HashSet<String> {
    streams
        .iter()
        .filter(|s| s.kind == kind)
        .map(|s| {
            s.tag_language_override
                .as_deref()
                .or(s.language.as_deref())
                .map(normalize_language_code)
                .unwrap_or_else(|| "und".to_string())
        })
        .collect()
}
