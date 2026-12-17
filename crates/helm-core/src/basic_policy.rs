use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{MediaEngine, MediaFile, TranscodeProfile};

pub const ORIGINAL_CONTAINER: &str = "original";
pub const MAX_HANDBRAKE_PRESET_JSON_BYTES: usize = 512 * 1024;

fn default_true() -> bool {
    true
}

fn default_audio_target_codec() -> String {
    "aac".to_string()
}

fn default_audio_target_container() -> String {
    "m4a".to_string()
}

fn default_audio_bitrate() -> Option<String> {
    Some("192k".to_string())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BasicCommandMode {
    /// Generate structured engine options (codec, quality, audio mode, subtitles) plus optional extra arguments.
    #[default]
    Structured,
    /// Run a named or imported HandBrake preset directly without generated codec/quality/audio overrides.
    PresetOnly,
    /// Pass user-supplied raw input/output arguments directly to the selected engine without generated defaults.
    CustomArgs,
}

impl BasicCommandMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Structured => "structured",
            Self::PresetOnly => "preset_only",
            Self::CustomArgs => "custom_args",
        }
    }

    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "structured" => Ok(Self::Structured),
            "preset_only" | "preset-only" | "preset" => Ok(Self::PresetOnly),
            "custom_args" | "custom-args" | "custom" => Ok(Self::CustomArgs),
            other => Err(format!(
                "Unsupported commandMode '{other}' (expected structured, preset_only, or custom_args)."
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecFilterMode {
    /// Skip files whose codec matches an enabled rule in the list.
    #[default]
    Exclude,
    /// Process only files whose codec matches an enabled rule in the list.
    Include,
}

impl CodecFilterMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Exclude => "exclude",
            Self::Include => "include",
        }
    }

    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "exclude" => Ok(Self::Exclude),
            "include" => Ok(Self::Include),
            other => Err(format!(
                "Unsupported codec filter mode '{other}' (expected exclude or include)."
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodecFilterRule {
    pub codec: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

impl CodecFilterRule {
    pub fn new(codec: impl Into<String>) -> Self {
        Self {
            codec: codec.into(),
            enabled: true,
            comment: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasicProcessingFilter {
    #[serde(default)]
    pub video_codecs_mode: CodecFilterMode,
    #[serde(default)]
    pub video_codecs: Vec<CodecFilterRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_size_min_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_size_max_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_height_min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_height_max: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_width_min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_width_max: Option<u32>,
    #[serde(default)]
    pub audio_codecs_mode: CodecFilterMode,
    #[serde(default)]
    pub audio_codecs: Vec<CodecFilterRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_size_min_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_size_max_mb: Option<f64>,
}

impl BasicProcessingFilter {
    pub fn normalize(&mut self) {
        normalize_codec_rules(&mut self.video_codecs, false);
        normalize_codec_rules(&mut self.audio_codecs, true);
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_codec_rules(&self.video_codecs, "videoCodecs")?;
        validate_codec_rules(&self.audio_codecs, "audioCodecs")?;
        validate_mb_range(
            self.video_size_min_mb,
            self.video_size_max_mb,
            "videoSizeMinMb",
            "videoSizeMaxMb",
        )?;
        validate_mb_range(
            self.audio_size_min_mb,
            self.audio_size_max_mb,
            "audioSizeMinMb",
            "audioSizeMaxMb",
        )?;
        validate_u32_range(
            self.video_height_min,
            self.video_height_max,
            "videoHeightMin",
            "videoHeightMax",
        )?;
        validate_u32_range(
            self.video_width_min,
            self.video_width_max,
            "videoWidthMin",
            "videoWidthMax",
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTranscodePolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_audio_target_codec")]
    pub target_codec: String,
    #[serde(default = "default_audio_target_container")]
    pub target_container: String,
    #[serde(
        default = "default_audio_bitrate",
        skip_serializing_if = "Option::is_none"
    )]
    pub bitrate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default = "default_true")]
    pub skip_if_already_target_codec: bool,
    #[serde(default)]
    pub custom_args_only: bool,
    #[serde(default)]
    pub input_args: Vec<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

impl Default for AudioTranscodePolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            target_codec: default_audio_target_codec(),
            target_container: default_audio_target_container(),
            bitrate: default_audio_bitrate(),
            channels: None,
            sample_rate: None,
            skip_if_already_target_codec: true,
            custom_args_only: false,
            input_args: Vec::new(),
            extra_args: Vec::new(),
        }
    }
}

impl AudioTranscodePolicy {
    pub fn normalize(&mut self) {
        let trimmed_codec = self.target_codec.trim();
        self.target_codec = if trimmed_codec.is_empty() {
            default_audio_target_codec()
        } else {
            canonical_audio_codec(trimmed_codec)
        };
        let normalized_container = normalize_container_token(&self.target_container);
        self.target_container = if normalized_container.is_empty() {
            default_audio_target_container()
        } else {
            normalized_container
        };
        self.bitrate = self
            .bitrate
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        self.input_args.retain(|a| !a.trim().is_empty());
        self.extra_args.retain(|a| !a.trim().is_empty());
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_encoder_args(&self.input_args, &self.extra_args)?;
        let container = normalize_container_token(&self.target_container);
        if !is_valid_container_token(&container) {
            return Err(format!(
                "Invalid audioPolicy.targetContainer '{}' (expected 1-10 ASCII alphanumeric characters or 'original').",
                self.target_container
            ));
        }

        if self.enabled && self.custom_args_only {
            if self.extra_args.iter().all(|a| a.trim().is_empty())
                && self.input_args.iter().all(|a| a.trim().is_empty())
            {
                return Err(
                    "audioPolicy.extraArgs or audioPolicy.inputArgs must be non-empty when audioPolicy.customArgsOnly is enabled."
                        .to_string(),
                );
            }
        } else {
            let codec = canonical_audio_codec(&self.target_codec);
            if !matches!(
                codec.as_str(),
                "aac"
                    | "opus"
                    | "mp3"
                    | "flac"
                    | "alac"
                    | "vorbis"
                    | "ac3"
                    | "eac3"
                    | "pcm_s16le"
                    | "copy"
            ) {
                return Err(format!(
                    "Unsupported audioPolicy.targetCodec '{}' (expected aac, opus, mp3, flac, alac, vorbis, ac3, eac3, pcm_s16le, or copy).",
                    self.target_codec
                ));
            }
        }

        if let Some(bitrate) = self
            .bitrate
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower = bitrate.to_ascii_lowercase();
            let digits = lower
                .strip_suffix('k')
                .or_else(|| lower.strip_suffix('m'))
                .unwrap_or(&lower);
            if digits.is_empty()
                || !digits.chars().all(|c| c.is_ascii_digit())
                || digits.parse::<u64>().map(|v| v == 0).unwrap_or(true)
            {
                return Err(format!(
                    "Invalid audioPolicy.bitrate '{}' (expected positive number with optional k/m suffix, e.g. 192k).",
                    bitrate
                ));
            }
        }

        if let Some(ch) = self.channels {
            if !(1..=8).contains(&ch) {
                return Err(format!(
                    "audioPolicy.channels ({ch}) must be between 1 and 8."
                ));
            }
        }

        if let Some(sr) = self.sample_rate {
            if !(8_000..=384_000).contains(&sr) {
                return Err(format!(
                    "audioPolicy.sampleRate ({sr}) must be between 8000 and 384000 Hz."
                ));
            }
        }

        Ok(())
    }

    pub fn resolve_target_container(&self, source_ext: &str) -> String {
        resolve_container_extension(&self.target_container, source_ext, "m4a")
    }
}

pub fn canonical_video_codec(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "h265" | "x265" | "hevc" | "hvc1" | "hev1" | "libx265" => "hevc".to_string(),
        "h264" | "avc" | "avc1" | "x264" | "libx264" => "h264".to_string(),
        "av1" | "av01" | "libsvtav1" | "svt_av1" | "libaom-av1" => "av1".to_string(),
        "vp9" | "vp09" | "libvpx-vp9" => "vp9".to_string(),
        "vp8" | "libvpx" => "vp8".to_string(),
        "mpeg2" | "mpeg2video" => "mpeg2video".to_string(),
        "mpeg4" | "xvid" | "divx" => "mpeg4".to_string(),
        "vc1" | "wvc1" => "vc1".to_string(),
        other => other.to_string(),
    }
}

pub fn canonical_audio_codec(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "aac" | "mp4a" | "av_aac" | "libfdk_aac" => "aac".to_string(),
        "opus" | "libopus" => "opus".to_string(),
        "mp3" | "mp3float" | "libmp3lame" => "mp3".to_string(),
        "flac" => "flac".to_string(),
        "alac" => "alac".to_string(),
        "vorbis" | "libvorbis" => "vorbis".to_string(),
        "ac3" | "a52" => "ac3".to_string(),
        "eac3" | "ec-3" => "eac3".to_string(),
        "dts" | "dca" => "dts".to_string(),
        "truehd" => "truehd".to_string(),
        "wav" => "pcm_s16le".to_string(),
        other => other.to_string(),
    }
}

fn audio_codec_matches_rule(file_codec: &str, rule_codec: &str) -> bool {
    let f = canonical_audio_codec(file_codec);
    let r = canonical_audio_codec(rule_codec);
    if f == r {
        return true;
    }
    r == "pcm" && f.starts_with("pcm_")
}

pub fn normalize_container_token(raw: &str) -> String {
    let cleaned = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    match cleaned.as_str() {
        "source" | "same" | "keep" | "original" => ORIGINAL_CONTAINER.to_string(),
        other => other.to_string(),
    }
}

pub fn is_valid_container_token(normalized: &str) -> bool {
    if normalized == ORIGINAL_CONTAINER {
        return true;
    }
    !normalized.is_empty()
        && normalized.len() <= 10
        && normalized.chars().all(|c| c.is_ascii_alphanumeric())
}

pub fn resolve_container_extension(target: &str, source_ext: &str, fallback: &str) -> String {
    let normalized = normalize_container_token(target);
    if normalized == ORIGINAL_CONTAINER {
        let src = source_ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if !src.is_empty() && src.len() <= 10 && src.chars().all(|c| c.is_ascii_alphanumeric()) {
            return src;
        }
        return fallback.to_string();
    }
    if !normalized.is_empty() {
        normalized
    } else {
        fallback.to_string()
    }
}

fn normalize_codec_rules(rules: &mut Vec<CodecFilterRule>, is_audio: bool) {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<CodecFilterRule> = Vec::with_capacity(rules.len());
    for mut rule in rules.drain(..) {
        let cleaned = if is_audio {
            canonical_audio_codec(&rule.codec)
        } else {
            canonical_video_codec(&rule.codec)
        };
        if cleaned.is_empty() || seen.iter().any(|existing| existing == &cleaned) {
            continue;
        }
        rule.codec = cleaned.clone();
        rule.comment = rule
            .comment
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        seen.push(cleaned);
        out.push(rule);
    }
    *rules = out;
}

/// The worker owns the input, cache destination and overwrite policy.
pub(crate) fn validate_encoder_args(input: &[String], output: &[String]) -> Result<(), String> {
    for arg in input.iter().chain(output) {
        let key = arg.trim().split('=').next().unwrap_or_default();
        if matches!(
            key,
            "-i" | "--input"
                | "-o"
                | "--output"
                | "-y"
                | "-n"
                | "-stdin"
                | "-attach"
                | "-dump_attachment"
        ) {
            return Err(format!(
                "Encoder argument '{key}' conflicts with worker-managed files"
            ));
        }
    }
    Ok(())
}

fn validate_codec_rules(rules: &[CodecFilterRule], field: &str) -> Result<(), String> {
    let mut seen: Vec<String> = Vec::new();
    for rule in rules {
        let c = rule.codec.trim().to_ascii_lowercase();
        if c.is_empty()
            || c.len() > 32
            || !c
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        {
            return Err(format!(
                "Invalid codec entry '{}' in {field} (expected 1-32 ASCII alphanumeric, '_' or '-' characters).",
                rule.codec
            ));
        }
        if seen.iter().any(|existing| existing == &c) {
            return Err(format!(
                "Duplicate codec entry '{}' in {field}.",
                rule.codec
            ));
        }
        seen.push(c);
    }
    Ok(())
}

fn validate_mb_range(
    min: Option<f64>,
    max: Option<f64>,
    min_name: &str,
    max_name: &str,
) -> Result<(), String> {
    if let Some(v) = min {
        if !v.is_finite() || v < 0.0 {
            return Err(format!("{min_name} must be a finite non-negative number."));
        }
    }
    if let Some(v) = max {
        if !v.is_finite() || v < 0.0 {
            return Err(format!("{max_name} must be a finite non-negative number."));
        }
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(format!(
                "{min_name} ({lo}) cannot exceed {max_name} ({hi})."
            ));
        }
    }
    Ok(())
}

fn validate_u32_range(
    min: Option<u32>,
    max: Option<u32>,
    min_name: &str,
    max_name: &str,
) -> Result<(), String> {
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(format!(
                "{min_name} ({lo}) cannot exceed {max_name} ({hi})."
            ));
        }
    }
    Ok(())
}

/// Validate an imported HandBrake JSON preset payload and return its primary preset name if present.
pub fn validate_handbrake_preset_json(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_HANDBRAKE_PRESET_JSON_BYTES {
        return Err(format!(
            "handbrakePresetJson exceeds maximum size of {} KiB.",
            MAX_HANDBRAKE_PRESET_JSON_BYTES / 1024
        ));
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("handbrakePresetJson is not valid JSON: {e}"))?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| "handbrakePresetJson must be a JSON object.".to_string())?;
    if let Some(list) = obj.get("PresetList") {
        let arr = list
            .as_array()
            .ok_or_else(|| "handbrakePresetJson.PresetList must be an array.".to_string())?;
        if arr.is_empty() {
            return Err(
                "handbrakePresetJson.PresetList must contain at least one preset.".to_string(),
            );
        }
        let first_name = arr.iter().find_map(extract_preset_name_from_value);
        if first_name.is_none() {
            return Err(
                "handbrakePresetJson.PresetList entries must include a non-empty PresetName."
                    .to_string(),
            );
        }
        return Ok(first_name);
    }
    if let Some(name) = extract_preset_name_from_value(&parsed) {
        return Ok(Some(name));
    }
    Err("handbrakePresetJson must contain a PresetList array or a PresetName field.".to_string())
}

fn extract_preset_name_from_value(v: &Value) -> Option<String> {
    if let Some(name) = v
        .get("PresetName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_string());
    }
    if let Some(children) = v.get("ChildrenArray").and_then(Value::as_array) {
        for child in children {
            if let Some(found) = extract_preset_name_from_value(child) {
                return Some(found);
            }
        }
    }
    None
}

pub fn extract_handbrake_preset_name_from_json(raw: &str) -> Option<String> {
    validate_handbrake_preset_json(raw).ok().flatten()
}

/// Parse a CLI-style argument string honoring single and double quotes.
pub fn split_shell_args(raw: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut token_started = false;

    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            token_started = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => current.push(ch),
            }
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                token_started = true;
            }
            '\'' => {
                in_single = true;
                token_started = true;
            }
            '"' => {
                in_double = true;
                token_started = true;
            }
            c if c.is_whitespace() => {
                if token_started {
                    args.push(std::mem::take(&mut current));
                    token_started = false;
                }
            }
            _ => {
                current.push(ch);
                token_started = true;
            }
        }
    }

    if escaped || in_single || in_double {
        return Err("Unterminated quote or escape sequence in custom arguments.".to_string());
    }
    if token_started {
        args.push(current);
    }
    Ok(args)
}

/// Split an FFmpeg raw argument string into `(input_args, output_args)` using the `<io>` separator
/// when present. If `<io>` is absent, all tokens are returned as output arguments.
pub fn split_ffmpeg_io_args(raw: &str) -> Result<(Vec<String>, Vec<String>), String> {
    if let Some((before, after)) = raw.split_once("<io>") {
        if after.contains("<io>") {
            return Err("FFmpeg arguments may contain at most one '<io>' separator.".to_string());
        }
        Ok((split_shell_args(before)?, split_shell_args(after)?))
    } else {
        Ok((Vec::new(), split_shell_args(raw)?))
    }
}

/// Detect whether raw custom arguments or imported HandBrake presets require GPU hardware
/// regardless of the structured hardware acceleration setting.
pub fn custom_args_require_gpu(profile: &TranscodeProfile) -> bool {
    let tokens_need_gpu = |tokens: &[String]| -> bool {
        let mut prev_flag = "";
        for tok in tokens {
            let lower = tok.trim().to_ascii_lowercase();
            if lower.is_empty() {
                continue;
            }
            if matches!(
                lower.as_str(),
                "-vaapi_device"
                    | "-qsv_device"
                    | "-init_hw_device"
                    | "-filter_hw_device"
                    | "-hwaccel_device"
                    | "-hwaccel_output_format"
                    | "--enable-nvdec"
                    | "--enable-qsv-decoding"
                    | "--enable-vce-decoding"
            ) {
                return true;
            }
            if prev_flag == "-hwaccel"
                && matches!(
                    lower.as_str(),
                    "cuda"
                        | "cuvid"
                        | "nvdec"
                        | "vaapi"
                        | "qsv"
                        | "d3d11va"
                        | "dxva2"
                        | "videotoolbox"
                        | "amf"
                        | "vulkan"
                        | "opencl"
                        | "rkmpp"
                        | "vdpau"
                )
            {
                return true;
            }
            if lower.ends_with("_nvenc")
                || lower.ends_with("_vaapi")
                || lower.ends_with("_qsv")
                || lower.ends_with("_amf")
                || lower.ends_with("_videotoolbox")
                || lower.ends_with("_cuvid")
                || lower.ends_with("_rkmpp")
                || lower.starts_with("nvenc_")
                || lower.starts_with("qsv_")
                || lower.starts_with("vce_")
                || lower.starts_with("vt_")
                || lower.contains("scale_cuda")
                || lower.contains("scale_npp")
                || lower.contains("scale_vaapi")
                || lower.contains("scale_qsv")
                || lower.contains("hwupload_cuda")
                || lower.contains("hwupload")
                || lower.contains("tonemap_opencl")
                || lower.contains("tonemap_vaapi")
                || lower.contains("yadif_cuda")
            {
                return true;
            }
            prev_flag = tok.trim();
        }
        false
    };

    if tokens_need_gpu(&profile.input_args) || tokens_need_gpu(&profile.extra_args) {
        return true;
    }

    if profile.engine == MediaEngine::Handbrake {
        if let Some(json_raw) = profile.handbrake_preset_json.as_deref() {
            if let Ok(parsed) = serde_json::from_str::<Value>(json_raw) {
                if handbrake_json_uses_gpu(&parsed) {
                    return true;
                }
            }
        }
        if profile.command_mode == BasicCommandMode::PresetOnly {
            if let Some(name) = profile.handbrake_preset.as_deref() {
                let lower = name.to_ascii_lowercase();
                if lower.contains("nvenc")
                    || lower.contains("qsv")
                    || lower.contains("vce")
                    || lower.contains("videotoolbox")
                {
                    return true;
                }
            }
        }
    }

    false
}

fn handbrake_json_uses_gpu(v: &Value) -> bool {
    if let Some(enc) = v.get("VideoEncoder").and_then(Value::as_str) {
        let lower = enc.to_ascii_lowercase();
        if lower.starts_with("nvenc_")
            || lower.starts_with("qsv_")
            || lower.starts_with("vce_")
            || lower.starts_with("vt_")
        {
            return true;
        }
    }
    if let Some(list) = v.get("PresetList").and_then(Value::as_array) {
        if list.iter().any(handbrake_json_uses_gpu) {
            return true;
        }
    }
    if let Some(children) = v.get("ChildrenArray").and_then(Value::as_array) {
        if children.iter().any(handbrake_json_uses_gpu) {
            return true;
        }
    }
    false
}

/// File properties used by the basic processing eligibility evaluator.
#[derive(Debug, Clone)]
pub struct BasicMediaInput {
    pub file_name: String,
    pub extension: String,
    pub size_bytes: i64,
    pub video_codec: Option<String>,
    pub video_width: Option<u32>,
    pub video_height: Option<u32>,
    pub audio_codecs: Vec<String>,
}

impl BasicMediaInput {
    pub fn from_media_file(file: &MediaFile) -> Self {
        Self {
            file_name: file.file_name.clone(),
            extension: file.extension.clone(),
            size_bytes: file.size_bytes,
            video_codec: file.video_codec.clone(),
            video_width: file.video_width.and_then(|v| u32::try_from(v).ok()),
            video_height: file.video_height.and_then(|v| u32::try_from(v).ok()),
            audio_codecs: file.audio_codecs.clone(),
        }
    }

    pub fn is_audio_only(&self) -> bool {
        self.video_codec.is_none() && !self.audio_codecs.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicPolicyDecision {
    Process {
        is_audio_only: bool,
        use_audio_policy: bool,
        target_container: String,
    },
    Skip {
        reason: String,
    },
}

/// Evaluate basic processing eligibility rules (codec include/exclude lists, video size/height/width
/// bounds, audio-only size bounds, standalone audio policy, and already-compliant shortcut).
pub fn evaluate_basic_policy(
    input: &BasicMediaInput,
    profile: &TranscodeProfile,
) -> BasicPolicyDecision {
    let size_mb = input.size_bytes.max(0) as f64 / (1024.0 * 1024.0);
    let current_ext = input
        .extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let filter = &profile.filter;

    if input.is_audio_only() {
        let active_audio_rules: Vec<&CodecFilterRule> =
            filter.audio_codecs.iter().filter(|r| r.enabled).collect();
        let matched_codec = input.audio_codecs.iter().find(|fc| {
            active_audio_rules
                .iter()
                .any(|r| audio_codec_matches_rule(fc, &r.codec))
        });

        match filter.audio_codecs_mode {
            CodecFilterMode::Exclude => {
                if let Some(codec) = matched_codec {
                    return BasicPolicyDecision::Skip {
                        reason: format!(
                            "Audio codec '{}' is excluded by library audio codec rules",
                            canonical_audio_codec(codec)
                        ),
                    };
                }
            }
            CodecFilterMode::Include => {
                if active_audio_rules.is_empty() {
                    return BasicPolicyDecision::Skip {
                        reason: "Audio codec include mode has no enabled codec rules".to_string(),
                    };
                }
                if matched_codec.is_none() {
                    return BasicPolicyDecision::Skip {
                        reason: format!(
                            "Audio codecs [{}] are not in library audio include list",
                            input.audio_codecs.join(", ")
                        ),
                    };
                }
            }
        }

        if let Some(min_mb) = filter.audio_size_min_mb {
            if size_mb < min_mb {
                return BasicPolicyDecision::Skip {
                    reason: format!(
                        "Audio size {:.2} MiB is below minimum {:.2} MiB",
                        size_mb, min_mb
                    ),
                };
            }
        }
        if let Some(max_mb) = filter.audio_size_max_mb {
            if size_mb > max_mb {
                return BasicPolicyDecision::Skip {
                    reason: format!(
                        "Audio size {:.2} MiB exceeds maximum {:.2} MiB",
                        size_mb, max_mb
                    ),
                };
            }
        }

        if profile.audio_policy.enabled {
            let target_ext = profile.audio_policy.resolve_target_container(&current_ext);
            if profile.audio_policy.skip_if_already_target_codec
                && !profile.audio_policy.custom_args_only
            {
                let target_codec = canonical_audio_codec(&profile.audio_policy.target_codec);
                if target_codec != "copy"
                    && !input.audio_codecs.is_empty()
                    && input
                        .audio_codecs
                        .iter()
                        .all(|c| canonical_audio_codec(c) == target_codec)
                    && current_ext == target_ext
                {
                    return BasicPolicyDecision::Skip {
                        reason: format!("Already {target_codec}/{current_ext}"),
                    };
                }
            }
            return BasicPolicyDecision::Process {
                is_audio_only: true,
                use_audio_policy: true,
                target_container: target_ext,
            };
        }

        if profile.engine == MediaEngine::Handbrake {
            return BasicPolicyDecision::Skip {
                reason: "Audio-only file skipped: HandBrakeCLI requires a video stream; enable Standalone Audio Policy for audio-only files".to_string(),
            };
        }

        let target_ext = profile.resolve_target_container(&current_ext);
        return BasicPolicyDecision::Process {
            is_audio_only: true,
            use_audio_policy: false,
            target_container: target_ext,
        };
    }

    // Video media rules
    let current_vcodec = input
        .video_codec
        .as_deref()
        .map(canonical_video_codec)
        .unwrap_or_default();
    let active_video_rules: Vec<&CodecFilterRule> =
        filter.video_codecs.iter().filter(|r| r.enabled).collect();
    let video_codec_matched = !current_vcodec.is_empty()
        && active_video_rules
            .iter()
            .any(|r| canonical_video_codec(&r.codec) == current_vcodec);

    match filter.video_codecs_mode {
        CodecFilterMode::Exclude => {
            if video_codec_matched {
                return BasicPolicyDecision::Skip {
                    reason: format!(
                        "Video codec '{}' is excluded by library video codec rules",
                        current_vcodec
                    ),
                };
            }
        }
        CodecFilterMode::Include => {
            if active_video_rules.is_empty() {
                return BasicPolicyDecision::Skip {
                    reason: "Video codec include mode has no enabled codec rules".to_string(),
                };
            }
            if !video_codec_matched {
                return BasicPolicyDecision::Skip {
                    reason: format!(
                        "Video codec '{}' is not in library video include list",
                        if current_vcodec.is_empty() {
                            "unknown"
                        } else {
                            &current_vcodec
                        }
                    ),
                };
            }
        }
    }

    if let Some(min_mb) = filter.video_size_min_mb {
        if size_mb < min_mb {
            return BasicPolicyDecision::Skip {
                reason: format!(
                    "Video size {:.2} MiB is below minimum {:.2} MiB",
                    size_mb, min_mb
                ),
            };
        }
    }
    if let Some(max_mb) = filter.video_size_max_mb {
        if size_mb > max_mb {
            return BasicPolicyDecision::Skip {
                reason: format!(
                    "Video size {:.2} MiB exceeds maximum {:.2} MiB",
                    size_mb, max_mb
                ),
            };
        }
    }

    if let Some(height) = input.video_height {
        if let Some(min_h) = filter.video_height_min {
            if height < min_h {
                return BasicPolicyDecision::Skip {
                    reason: format!("Video height {height}px is below minimum {min_h}px"),
                };
            }
        }
        if let Some(max_h) = filter.video_height_max {
            if height > max_h {
                return BasicPolicyDecision::Skip {
                    reason: format!("Video height {height}px exceeds maximum {max_h}px"),
                };
            }
        }
    }

    if let Some(width) = input.video_width {
        if let Some(min_w) = filter.video_width_min {
            if width < min_w {
                return BasicPolicyDecision::Skip {
                    reason: format!("Video width {width}px is below minimum {min_w}px"),
                };
            }
        }
        if let Some(max_w) = filter.video_width_max {
            if width > max_w {
                return BasicPolicyDecision::Skip {
                    reason: format!("Video width {width}px exceeds maximum {max_w}px"),
                };
            }
        }
    }

    let target_ext = profile.resolve_target_container(&current_ext);
    if profile.skip_if_already_target_codec
        && profile.engine != MediaEngine::Mkvtoolnix
        && profile.command_mode == BasicCommandMode::Structured
    {
        let target_codec = canonical_video_codec(&profile.target_codec);
        if target_codec != "copy"
            && !current_vcodec.is_empty()
            && current_vcodec == target_codec
            && current_ext == target_ext
        {
            return BasicPolicyDecision::Skip {
                reason: format!("Already {current_vcodec}/{current_ext}"),
            };
        }
    }

    BasicPolicyDecision::Process {
        is_audio_only: false,
        use_audio_policy: false,
        target_container: target_ext,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HwAccelPreference;

    #[test]
    fn worker_manages_encoder_paths_and_overwrite_policy() {
        for arg in ["-i", "-o", "-y", "--output=other.mkv"] {
            let mut profile = TranscodeProfile::default();
            profile.input_args.push(arg.into());
            assert!(profile.validate().is_err());
            profile.input_args.clear();
            profile.audio_policy.enabled = true;
            profile.audio_policy.extra_args.push(arg.into());
            assert!(profile.validate().is_err());
        }
    }

    fn sample_video(codec: &str, ext: &str, size_mb: f64, w: u32, h: u32) -> BasicMediaInput {
        BasicMediaInput {
            file_name: format!("clip.{ext}"),
            extension: ext.to_string(),
            size_bytes: (size_mb * 1024.0 * 1024.0).round() as i64,
            video_codec: Some(codec.to_string()),
            video_width: Some(w),
            video_height: Some(h),
            audio_codecs: vec!["aac".to_string()],
        }
    }

    fn sample_audio(codec: &str, ext: &str, size_mb: f64) -> BasicMediaInput {
        BasicMediaInput {
            file_name: format!("track.{ext}"),
            extension: ext.to_string(),
            size_bytes: (size_mb * 1024.0 * 1024.0).round() as i64,
            video_codec: None,
            video_width: None,
            video_height: None,
            audio_codecs: vec![codec.to_string()],
        }
    }

    #[test]
    fn video_codec_exclude_and_include_invert_cleanly() {
        let mut profile = TranscodeProfile::default();
        profile.skip_if_already_target_codec = false;
        profile.filter.video_codecs =
            vec![CodecFilterRule::new("h264"), CodecFilterRule::new("vp9")];
        profile.filter.video_codecs_mode = CodecFilterMode::Exclude;

        let h264 = sample_video("h264", "mkv", 50.0, 1920, 1080);
        let hevc = sample_video("hevc", "mkv", 50.0, 1920, 1080);

        assert!(matches!(
            evaluate_basic_policy(&h264, &profile),
            BasicPolicyDecision::Skip { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&hevc, &profile),
            BasicPolicyDecision::Process { .. }
        ));

        profile.filter.video_codecs_mode = CodecFilterMode::Include;
        assert!(matches!(
            evaluate_basic_policy(&h264, &profile),
            BasicPolicyDecision::Process { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&hevc, &profile),
            BasicPolicyDecision::Skip { .. }
        ));
    }

    #[test]
    fn audio_codec_disabled_rule_preserves_value_and_inverts_cleanly() {
        let mut profile = TranscodeProfile::default();
        profile.audio_policy.enabled = true;
        profile.audio_policy.target_codec = "opus".to_string();
        profile.audio_policy.target_container = "opus".to_string();
        profile.filter.audio_codecs = vec![CodecFilterRule {
            codec: "flac".to_string(),
            enabled: true,
            comment: Some("Keep lossless".to_string()),
        }];
        profile.filter.audio_codecs_mode = CodecFilterMode::Exclude;

        let flac = sample_audio("flac", "flac", 30.0);
        let mp3 = sample_audio("mp3", "mp3", 8.0);

        assert!(matches!(
            evaluate_basic_policy(&flac, &profile),
            BasicPolicyDecision::Skip { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&mp3, &profile),
            BasicPolicyDecision::Process {
                is_audio_only: true,
                use_audio_policy: true,
                ..
            }
        ));

        // Invert to include mode
        profile.filter.audio_codecs_mode = CodecFilterMode::Include;
        assert!(matches!(
            evaluate_basic_policy(&flac, &profile),
            BasicPolicyDecision::Process {
                is_audio_only: true,
                use_audio_policy: true,
                ..
            }
        ));
        assert!(matches!(
            evaluate_basic_policy(&mp3, &profile),
            BasicPolicyDecision::Skip { .. }
        ));

        // Disable rule while preserving value in exclude mode
        profile.filter.audio_codecs_mode = CodecFilterMode::Exclude;
        profile.filter.audio_codecs[0].enabled = false;
        assert_eq!(profile.filter.audio_codecs[0].codec, "flac");
        assert!(matches!(
            evaluate_basic_policy(&flac, &profile),
            BasicPolicyDecision::Process {
                is_audio_only: true,
                use_audio_policy: true,
                ..
            }
        ));
    }

    #[test]
    fn video_size_height_width_and_audio_only_size_bounds() {
        let mut profile = TranscodeProfile::default();
        profile.skip_if_already_target_codec = false;
        profile.audio_policy.enabled = true;
        profile.filter.video_size_min_mb = Some(10.0);
        profile.filter.video_size_max_mb = Some(100.0);
        profile.filter.video_height_min = Some(720);
        profile.filter.video_height_max = Some(1080);
        profile.filter.video_width_min = Some(1280);
        profile.filter.video_width_max = Some(1920);
        profile.filter.audio_size_min_mb = Some(2.0);
        profile.filter.audio_size_max_mb = Some(20.0);

        // Exact video size boundaries pass; outside skips
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 10.0, 1280, 720), &profile),
            BasicPolicyDecision::Process { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 100.0, 1920, 1080), &profile),
            BasicPolicyDecision::Process { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 9.9, 1280, 720), &profile),
            BasicPolicyDecision::Skip { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 100.1, 1280, 720), &profile),
            BasicPolicyDecision::Skip { .. }
        ));

        // Height below / inside / above
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 50.0, 1280, 480), &profile),
            BasicPolicyDecision::Skip { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 50.0, 1920, 2160), &profile),
            BasicPolicyDecision::Skip { .. }
        ));

        // Equal-height sources distinguished by width
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 50.0, 960, 720), &profile),
            BasicPolicyDecision::Skip { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_video("h264", "mkv", 50.0, 1280, 720), &profile),
            BasicPolicyDecision::Process { .. }
        ));

        // Audio size interval applies solely to audio files (video of 50MB was unaffected by 20MB audio max)
        assert!(matches!(
            evaluate_basic_policy(&sample_audio("flac", "flac", 1.5), &profile),
            BasicPolicyDecision::Skip { .. }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_audio("flac", "flac", 10.0), &profile),
            BasicPolicyDecision::Process {
                is_audio_only: true,
                use_audio_policy: true,
                ..
            }
        ));
        assert!(matches!(
            evaluate_basic_policy(&sample_audio("flac", "flac", 25.0), &profile),
            BasicPolicyDecision::Skip { .. }
        ));
    }

    #[test]
    fn original_container_preserves_input_extension() {
        let mut profile = TranscodeProfile::default();
        profile.target_container = "original".to_string();

        let mkv = sample_video("h264", "mkv", 50.0, 1920, 1080);
        let mp4 = sample_video("h264", "mp4", 50.0, 1920, 1080);

        assert_eq!(
            evaluate_basic_policy(&mkv, &profile),
            BasicPolicyDecision::Process {
                is_audio_only: false,
                use_audio_policy: false,
                target_container: "mkv".to_string(),
            }
        );
        assert_eq!(
            evaluate_basic_policy(&mp4, &profile),
            BasicPolicyDecision::Process {
                is_audio_only: false,
                use_audio_policy: false,
                target_container: "mp4".to_string(),
            }
        );
    }

    #[test]
    fn custom_args_gpu_detection_catches_raw_gpu_flags_even_when_cpu_selected() {
        let mut profile = TranscodeProfile::default();
        profile.hw_accel = HwAccelPreference::Cpu;
        assert!(!custom_args_require_gpu(&profile));

        profile.input_args = vec!["-hwaccel".to_string(), "cuda".to_string()];
        assert!(custom_args_require_gpu(&profile));

        profile.input_args.clear();
        profile.extra_args = vec!["-c:v".to_string(), "hevc_nvenc".to_string()];
        assert!(custom_args_require_gpu(&profile));

        profile.engine = MediaEngine::Handbrake;
        profile.extra_args.clear();
        profile.handbrake_preset_json = Some(
            r#"{"PresetList":[{"PresetName":"My NVENC","VideoEncoder":"nvenc_h265"}]}"#.to_string(),
        );
        assert!(custom_args_require_gpu(&profile));
    }

    #[test]
    fn split_ffmpeg_io_args_and_handbrake_json_validation() {
        let (inp, out) = split_ffmpeg_io_args(
            "-hwaccel cuda -threads 2 <io> -c:v hevc_nvenc -metadata 'title=My Clip'",
        )
        .unwrap();
        assert_eq!(inp, vec!["-hwaccel", "cuda", "-threads", "2"]);
        assert_eq!(
            out,
            vec!["-c:v", "hevc_nvenc", "-metadata", "title=My Clip"]
        );

        let name =
            validate_handbrake_preset_json(r#"{"PresetList":[{"PresetName":"Archive HEVC"}]}"#)
                .unwrap();
        assert_eq!(name.as_deref(), Some("Archive HEVC"));
        assert!(validate_handbrake_preset_json("{}").is_err());
        assert!(validate_handbrake_preset_json("not json").is_err());
    }
}
