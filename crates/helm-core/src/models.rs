use std::collections::BTreeMap;

use crate::health::{HealthCheckPolicy, NodeHealthCheckConfig};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaEngine {
    Ffmpeg,
    Handbrake,
    Mkvtoolnix,
}

impl MediaEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Handbrake => "handbrake",
            Self::Mkvtoolnix => "mkvtoolnix",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "handbrake" => Self::Handbrake,
            "mkvtoolnix" => Self::Mkvtoolnix,
            _ => Self::Ffmpeg,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HwAccelPreference {
    Auto,
    Nvenc,
    Vaapi,
    Qsv,
    Amf,
    Videotoolbox,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheckMode {
    Off,
    Quick,
    Thorough,
    Both,
}

impl HealthCheckMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Quick => "quick",
            Self::Thorough => "thorough",
            Self::Both => "both",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "thorough" => Self::Thorough,
            "both" => Self::Both,
            _ => Self::Quick,
        }
    }

    pub fn from_checks(quick: bool, thorough: bool) -> Self {
        match (quick, thorough) {
            (true, true) => Self::Both,
            (true, false) => Self::Quick,
            (false, true) => Self::Thorough,
            (false, false) => Self::Off,
        }
    }

    pub fn runs_quick(&self) -> bool {
        matches!(self, Self::Quick | Self::Both)
    }

    pub fn runs_thorough(&self) -> bool {
        matches!(self, Self::Thorough | Self::Both)
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueOrder {
    #[default]
    OldestFirst,
    NewestFirst,
    NoSort,
    CreatedNewest,
    CreatedOldest,
    ModifiedNewest,
    ModifiedOldest,
    LargestFirst,
    SmallestFirst,
    BitrateDesc,
    BitrateAsc,
    PathAsc,
    PathDesc,
    FilenameAsc,
    FilenameDesc,
    ContainerAsc,
    ContainerDesc,
    AudioCodecAsc,
    AudioCodecDesc,
    VideoCodecAsc,
    VideoCodecDesc,
    DurationAsc,
    DurationDesc,
    ResolutionAsc,
    ResolutionDesc,
}

impl QueueOrder {
    pub const ALL: &'static [Self] = &[
        Self::OldestFirst,
        Self::NewestFirst,
        Self::NoSort,
        Self::CreatedNewest,
        Self::CreatedOldest,
        Self::ModifiedNewest,
        Self::ModifiedOldest,
        Self::LargestFirst,
        Self::SmallestFirst,
        Self::BitrateDesc,
        Self::BitrateAsc,
        Self::PathAsc,
        Self::PathDesc,
        Self::FilenameAsc,
        Self::FilenameDesc,
        Self::ContainerAsc,
        Self::ContainerDesc,
        Self::AudioCodecAsc,
        Self::AudioCodecDesc,
        Self::VideoCodecAsc,
        Self::VideoCodecDesc,
        Self::DurationAsc,
        Self::DurationDesc,
        Self::ResolutionAsc,
        Self::ResolutionDesc,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OldestFirst => "oldest_first",
            Self::NewestFirst => "newest_first",
            Self::NoSort => "no_sort",
            Self::CreatedNewest => "created_newest",
            Self::CreatedOldest => "created_oldest",
            Self::ModifiedNewest => "modified_newest",
            Self::ModifiedOldest => "modified_oldest",
            Self::LargestFirst => "largest_first",
            Self::SmallestFirst => "smallest_first",
            Self::BitrateDesc => "bitrate_desc",
            Self::BitrateAsc => "bitrate_asc",
            Self::PathAsc => "path_asc",
            Self::PathDesc => "path_desc",
            Self::FilenameAsc => "filename_asc",
            Self::FilenameDesc => "filename_desc",
            Self::ContainerAsc => "container_asc",
            Self::ContainerDesc => "container_desc",
            Self::AudioCodecAsc => "audio_codec_asc",
            Self::AudioCodecDesc => "audio_codec_desc",
            Self::VideoCodecAsc => "video_codec_asc",
            Self::VideoCodecDesc => "video_codec_desc",
            Self::DurationAsc => "duration_asc",
            Self::DurationDesc => "duration_desc",
            Self::ResolutionAsc => "resolution_asc",
            Self::ResolutionDesc => "resolution_desc",
        }
    }

    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        Self::ALL.iter().copied()
            .find(|q| q.as_str().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| format!("Invalid queue order '{s}' (expected one of {})",
                Self::ALL.iter().map(Self::as_str).collect::<Vec<_>>().join(", ")))
    }

    pub fn from_str_lossy(s: &str) -> Self {
        Self::from_str_strict(s).unwrap_or(Self::OldestFirst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Queued,
    Processing,
    Staged,
    Completed,
    Skipped,
    Error,
    Hold,
}

impl FileStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Processing => "processing",
            Self::Staged => "staged",
            Self::Completed => "completed",
            Self::Skipped => "skipped",
            Self::Error => "error",
            Self::Hold => "hold",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "processing" => Self::Processing,
            "staged" => Self::Staged,
            "completed" => Self::Completed,
            "skipped" => Self::Skipped,
            "error" => Self::Error,
            "hold" => Self::Hold,
            _ => Self::Queued,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Unscanned,
    Queued,
    Healthy,
    Corrupted,
    Error,
}

impl HealthStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unscanned => "unscanned",
            Self::Queued => "queued",
            Self::Healthy => "healthy",
            Self::Corrupted => "corrupted",
            Self::Error => "error",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "healthy" => Self::Healthy,
            "corrupted" => Self::Corrupted,
            "error" => Self::Error,
            _ => Self::Unscanned,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobType {
    Transcode,
    HealthCheck,
}

impl JobType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Transcode => "transcode",
            Self::HealthCheck => "health_check",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "health_check" => Self::HealthCheck,
            _ => Self::Transcode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Staged,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Staged => "staged",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "staged" => Self::Staged,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Queued,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    Direct,
    Relay,
}

impl StorageMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relay => "relay",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "relay" => Self::Relay,
            _ => Self::Direct,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeProfile {
    #[serde(default)]
    pub bilingual_episode: bool,
    pub enabled: bool,
    pub engine: MediaEngine,
    #[serde(default)]
    pub command_mode: crate::BasicCommandMode,
    pub target_codec: String,
    pub target_container: String,
    pub hw_accel: HwAccelPreference,
    pub quality: u8,
    pub preset: String,
    pub audio_mode: String,
    pub strip_subtitles: bool,
    #[serde(default)]
    pub strip_attachments: bool,
    pub skip_if_already_target_codec: bool,
    pub reject_if_larger: bool,
    pub duration_tolerance_pct: f64,
    #[serde(default)]
    pub duration_tolerance_secs: Option<f64>,
    #[serde(default)]
    pub input_args: Vec<String>,
    pub extra_args: Vec<String>,
    pub handbrake_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handbrake_preset_json: Option<String>,
    pub mkv_keep_languages: Vec<String>,
    #[serde(default)]
    pub filter: crate::BasicProcessingFilter,
    #[serde(default)]
    pub audio_policy: crate::AudioTranscodePolicy,
}

impl TranscodeProfile {
    pub fn bilingual_episode() -> Self {
        Self {
            bilingual_episode: true,
            hw_accel: HwAccelPreference::Cpu,
            quality: 14,
            audio_mode: "aac_192".into(),
            skip_if_already_target_codec: false,
            reject_if_larger: false,
            duration_tolerance_secs: Some(1.0),
            handbrake_preset: None,
            ..Self::default()
        }
    }

    pub fn validate_library_policy(
        &self,
        staging: bool,
        expiry: u32,
        flow: Option<&str>,
    ) -> Result<(), String> {
        if self.bilingual_episode && (!staging || expiry != 0 || flow.is_some()) {
            return Err("Bilingual episodes require manual staging, no auto-expiry and no assigned Flow.".into());
        }
        Ok(())
    }

    pub fn normalize(&mut self) {
        self.target_codec = match self.target_codec.trim().to_ascii_lowercase().as_str() {
            "h265" | "x265" => "hevc".to_string(),
            "avc" | "x264" => "h264".to_string(),
            other => other.to_string(),
        };
        self.target_container = crate::normalize_container_token(&self.target_container);
        self.audio_mode = self.audio_mode.trim().to_ascii_lowercase();
        self.preset = self.preset.trim().to_string();
        self.input_args.retain(|a| !a.trim().is_empty());
        self.extra_args.retain(|a| !a.trim().is_empty());
        self.handbrake_preset = self
            .handbrake_preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.handbrake_preset_json = self
            .handbrake_preset_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if self.handbrake_preset.is_none() {
            if let Some(raw_json) = self.handbrake_preset_json.as_deref() {
                if let Some(name) = crate::extract_handbrake_preset_name_from_json(raw_json) {
                    self.handbrake_preset = Some(name);
                }
            }
        }
        self.filter.normalize();
        self.audio_policy.normalize();
    }

    pub fn resolve_target_container(&self, source_ext: &str) -> String {
        crate::resolve_container_extension(&self.target_container, source_ext, "mkv")
    }

    pub fn resolve_effective_container(&self, is_audio_only: bool, source_ext: &str) -> String {
        if is_audio_only && self.audio_policy.enabled {
            self.audio_policy.resolve_target_container(source_ext)
        } else {
            self.resolve_target_container(source_ext)
        }
    }

    pub fn effective_handbrake_preset_name(&self) -> Option<String> {
        self.handbrake_preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                self.handbrake_preset_json
                    .as_deref()
                    .and_then(crate::extract_handbrake_preset_name_from_json)
            })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.bilingual_episode {
            let mut preset = Self::bilingual_episode();
            preset.enabled = self.enabled;
            if self != &preset {
                return Err("Bilingual episode settings are fixed. Reapply the preset.".into());
            }
            return Ok(());
        }
        crate::validate_encoder_args(&self.input_args, &self.extra_args)?;
        let container = crate::normalize_container_token(&self.target_container);
        if !crate::is_valid_container_token(&container) {
            return Err(format!(
                "Invalid targetContainer '{}' (expected 1-10 ASCII alphanumeric characters or 'original').",
                self.target_container
            ));
        }

        if let Some(raw_json) = self
            .handbrake_preset_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            crate::validate_handbrake_preset_json(raw_json)?;
        }

        match self.command_mode {
            crate::BasicCommandMode::Structured => {
                let codec = self.target_codec.trim().to_ascii_lowercase();
                if !matches!(
                    codec.as_str(),
                    "hevc" | "h265" | "x265" | "h264" | "avc" | "x264" | "av1" | "copy"
                ) {
                    return Err(format!(
                        "Unsupported targetCodec '{}' (expected hevc, h264, av1, or copy).",
                        self.target_codec
                    ));
                }
                let max_quality = if matches!(codec.as_str(), "av1" | "copy")
                    || self.engine == MediaEngine::Mkvtoolnix
                {
                    63
                } else {
                    51
                };
                if self.quality > max_quality {
                    return Err(format!(
                        "Quality ({}) must be between 0 and {} for {}.",
                        self.quality, max_quality, self.target_codec
                    ));
                }
                let audio_mode = self.audio_mode.trim().to_ascii_lowercase();
                if !matches!(audio_mode.as_str(), "copy" | "aac_stereo" | "aac_51" | "opus") {
                    return Err(format!(
                        "Unsupported audioMode '{}' (expected copy, aac_stereo, aac_51, or opus).",
                        self.audio_mode
                    ));
                }
                if self.engine == MediaEngine::Handbrake && codec == "copy" {
                    return Err("HandBrakeCLI does not support video stream copy; choose a video codec or use FFmpeg/MKVToolNix.".to_string());
                }
            }
            crate::BasicCommandMode::PresetOnly => {
                if self.engine != MediaEngine::Handbrake {
                    return Err(
                        "commandMode 'preset_only' is only supported with the HandBrakeCLI engine."
                            .to_string(),
                    );
                }
                if self.effective_handbrake_preset_name().is_none() {
                    return Err(
                        "HandBrake preset_only mode requires handbrakePreset or handbrakePresetJson with a PresetName."
                            .to_string(),
                    );
                }
            }
            crate::BasicCommandMode::CustomArgs => {
                let has_extra = self.extra_args.iter().any(|a| !a.trim().is_empty());
                let has_input = self.input_args.iter().any(|a| !a.trim().is_empty());
                if !has_extra && !(self.engine == MediaEngine::Ffmpeg && has_input) {
                    return Err(
                        "Custom arguments mode requires at least one argument in extraArgs (or inputArgs for FFmpeg)."
                            .to_string(),
                    );
                }
            }
        }

        if !self.duration_tolerance_pct.is_finite()
            || self.duration_tolerance_pct < 0.0
            || self.duration_tolerance_pct > 100.0
        {
            return Err("durationTolerancePct must be a finite number between 0 and 100.".to_string());
        }
        if let Some(secs) = self.duration_tolerance_secs {
            if !(0.0..=3600.0).contains(&secs) {
                return Err(
                    "durationToleranceSecs must be a finite number between 0 and 3600.".to_string(),
                );
            }
        }
        if self.engine == MediaEngine::Mkvtoolnix
            && !matches!(container.as_str(), "mkv" | "mka")
        {
            return Err("MKVToolNix only produces Matroska (.mkv or .mka) outputs; set targetContainer to \"mkv\".".to_string());
        }
        self.filter.validate()?;
        self.audio_policy.validate()?;
        Ok(())
    }
}

impl Default for TranscodeProfile {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: MediaEngine::Ffmpeg,
            command_mode: crate::BasicCommandMode::Structured,
            target_codec: "hevc".to_string(),
            target_container: "mkv".to_string(),
            hw_accel: HwAccelPreference::Auto,
            quality: 24,
            preset: "medium".to_string(),
            audio_mode: "copy".to_string(),
            strip_subtitles: false,
            strip_attachments: false,
            skip_if_already_target_codec: true,
            reject_if_larger: true,
            duration_tolerance_pct: 5.0,
            duration_tolerance_secs: None,
            bilingual_episode: false,
            input_args: Vec::new(),
            extra_args: Vec::new(),
            handbrake_preset: Some("Fast 1080p30".to_string()),
            handbrake_preset_json: None,
            mkv_keep_languages: Vec::new(),
            filter: crate::BasicProcessingFilter::default(),
            audio_policy: crate::AudioTranscodePolicy::default(),
        }
    }
}

pub fn default_container_filter() -> Vec<String> {
    [
        "mkv", "mp4", "mov", "m4v", "avi", "ts", "m2ts", "webm", "wmv", "flv", "mpg", "mpeg",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

pub fn default_schedule() -> Vec<bool> {
    vec![true; 168]
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagingExpireAction {
    #[default]
    Reject,
    Approve,
}

impl StagingExpireAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Approve => "approve",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "approve" => Self::Approve,
            _ => Self::Reject,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuarantineFileRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

pub fn normalize_node_tags(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        for piece in item.split(',') {
            let cleaned: String = piece
                .trim()
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .take(48)
                .collect();
            if !cleaned.is_empty() && !out.iter().any(|x| x == &cleaned) {
                out.push(cleaned);
            }
        }
    }
    out
}

pub fn node_matches_required_tags(node_tags: &[String], required_tags: &[String]) -> bool {
    if required_tags.is_empty() {
        return true;
    }
    required_tags
        .iter()
        .all(|req| node_tags.iter().any(|t| t.eq_ignore_ascii_case(req)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    pub id: String,
    pub name: String,
    pub source_paths: Vec<String>,
    pub cache_dir: String,
    pub output_dir: Option<String>,
    pub container_filter: Vec<String>,
    pub exclude_patterns: Vec<String>,
    pub folder_watch: bool,
    pub scan_interval_secs: u64,
    #[serde(default)]
    pub intake_delay_secs: u32,
    #[serde(default)]
    pub skip_hardlinks: bool,
    #[serde(default)]
    pub scan_on_start: bool,
    #[serde(default = "default_scanner_threads")]
    pub scanner_threads: u32,
    pub paused: bool,
    pub staging_mode: bool,
    #[serde(default)]
    pub max_staged_files: u32,
    #[serde(default)]
    pub min_cache_free_mib: u32,
    #[serde(default)]
    pub staging_auto_expire_hours: u32,
    #[serde(default)]
    pub staging_expire_action: StagingExpireAction,
    #[serde(default)]
    pub quarantine_dir: Option<String>,
    #[serde(default)]
    pub auto_quarantine_corrupted: bool,
    pub schedule: Vec<bool>,
    pub health_check_mode: HealthCheckMode,
    #[serde(default)]
    pub health_check_gpu: bool,
    #[serde(default)]
    pub health_check_policy: Option<HealthCheckPolicy>,
    pub transcode_profile: TranscodeProfile,
    pub flow_id: Option<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub queue_order: Option<QueueOrder>,
    #[serde(default)]
    pub required_node_tags: Vec<String>,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateLibraryRequest {
    pub name: String,
    pub source_paths: Vec<String>,
    pub cache_dir: String,
    pub output_dir: Option<String>,
    #[serde(default = "default_container_filter")]
    pub container_filter: Vec<String>,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    #[serde(default = "default_true")]
    pub folder_watch: bool,
    #[serde(default = "default_scan_interval")]
    pub scan_interval_secs: u64,
    #[serde(default)]
    pub intake_delay_secs: u32,
    #[serde(default)]
    pub skip_hardlinks: bool,
    #[serde(default)]
    pub scan_on_start: bool,
    #[serde(default = "default_scanner_threads")]
    pub scanner_threads: u32,
    #[serde(default)]
    pub paused: bool,
    #[serde(default = "default_true")]
    pub staging_mode: bool,
    #[serde(default)]
    pub max_staged_files: u32,
    #[serde(default)]
    pub min_cache_free_mib: u32,
    #[serde(default)]
    pub staging_auto_expire_hours: u32,
    #[serde(default)]
    pub staging_expire_action: StagingExpireAction,
    #[serde(default)]
    pub quarantine_dir: Option<String>,
    #[serde(default)]
    pub auto_quarantine_corrupted: bool,
    #[serde(default = "default_schedule")]
    pub schedule: Vec<bool>,
    #[serde(default = "default_health_mode")]
    pub health_check_mode: HealthCheckMode,
    #[serde(default)]
    pub health_check_gpu: bool,
    #[serde(default)]
    pub health_check_policy: Option<HealthCheckPolicy>,
    #[serde(default)]
    pub transcode_profile: TranscodeProfile,
    pub flow_id: Option<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub queue_order: Option<QueueOrder>,
    #[serde(default)]
    pub required_node_tags: Vec<String>,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

fn default_scanner_threads() -> u32 {
    4
}

fn default_scan_interval() -> u64 {
    3600
}

fn default_health_mode() -> HealthCheckMode {
    HealthCheckMode::Quick
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLibraryRequest {
    pub name: Option<String>,
    pub source_paths: Option<Vec<String>>,
    pub cache_dir: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub output_dir: Option<Option<String>>,
    pub container_filter: Option<Vec<String>>,
    pub exclude_patterns: Option<Vec<String>>,
    pub folder_watch: Option<bool>,
    pub scan_interval_secs: Option<u64>,
    pub intake_delay_secs: Option<u32>,
    pub skip_hardlinks: Option<bool>,
    pub scan_on_start: Option<bool>,
    pub scanner_threads: Option<u32>,
    pub paused: Option<bool>,
    pub staging_mode: Option<bool>,
    pub max_staged_files: Option<u32>,
    pub min_cache_free_mib: Option<u32>,
    pub staging_auto_expire_hours: Option<u32>,
    pub staging_expire_action: Option<StagingExpireAction>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub quarantine_dir: Option<Option<String>>,
    pub auto_quarantine_corrupted: Option<bool>,
    pub schedule: Option<Vec<bool>>,
    pub health_check_mode: Option<HealthCheckMode>,
    pub health_check_gpu: Option<bool>,
    pub health_check_policy: Option<HealthCheckPolicy>,
    pub transcode_profile: Option<TranscodeProfile>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub flow_id: Option<Option<String>>,
    pub priority: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub queue_order: Option<Option<QueueOrder>>,
    pub required_node_tags: Option<Vec<String>>,
    #[serde(default)]
    pub variables: Option<BTreeMap<String, String>>,
}

/// A file remains ineligible for both queues until a successful stability check.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntakeHold {
    pub since_ms: i64,
    pub check_at_ms: i64,
    pub hardlinks: Option<i64>,
    #[serde(default)]
    pub retry: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaFile {
    pub id: String,
    pub library_id: String,
    pub abs_path: String,
    pub relative_path: String,
    pub file_name: String,
    pub extension: String,
    pub size_bytes: i64,
    pub original_size_bytes: i64,
    pub mtime_ms: i64,
    pub status: FileStatus,
    pub health_status: HealthStatus,
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub video_bit_depth: Option<i64>,
    pub hdr_format: Option<String>,
    pub audio_codecs: Vec<String>,
    #[serde(default)]
    pub audio_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_audio_channels: Option<i64>,
    #[serde(default)]
    pub has_closed_captions: bool,
    pub subtitle_codecs: Vec<String>,
    #[serde(default)]
    pub queue_priority: i32,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<i64>,
    pub probe_json: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake: Option<IntakeHold>,
    pub staged_cache_path: Option<String>,
    pub staged_size_bytes: Option<i64>,
    pub staged_source_size_bytes: Option<i64>,
    pub staged_source_mtime_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_at: Option<String>,
    #[serde(default)]
    pub staged_reviewed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_quality_metrics: Option<QualityMetricsSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantined_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantined_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine_reason: Option<String>,
    pub output_path: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub file_id: String,
    pub library_id: String,
    pub file_name: String,
    pub job_type: JobType,
    pub engine: MediaEngine,
    pub node_id: String,
    pub worker_slot: String,
    pub status: JobStatus,
    pub priority: i32,
    pub progress_pct: f64,
    pub fps: f64,
    pub speed: f64,
    pub eta_secs: Option<f64>,
    pub current_step: String,
    pub input_size_bytes: i64,
    pub output_size_bytes: Option<i64>,
    pub command_preview: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub report_path: Option<String>,
    pub error_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_metrics: Option<QualityMetricsSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QualityMetricStats {
    pub mean: f64,
    pub min: f64,
    pub p5: f64,
    pub p95: f64,
    pub max: f64,
    pub frames: usize,
}

impl QualityMetricStats {
    pub fn is_valid(&self) -> bool {
        self.frames > 0
            && self.mean.is_finite()
            && self.min.is_finite()
            && self.p5.is_finite()
            && self.p95.is_finite()
            && self.max.is_finite()
            && self.min <= self.max + 1e-6
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QualityMetricsSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf_neg: Option<QualityMetricStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cambi: Option<QualityMetricStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssim: Option<QualityMetricStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssimulacra2: Option<QualityMetricStats>,
    pub sampling_mode: String,
    pub frames_evaluated: usize,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf_model: Option<String>,
}

impl QualityMetricsSummary {
    /// Return a sanitized copy if at least one valid metric with finite statistics is present.
    pub fn sanitized(&self) -> Option<Self> {
        let vmaf_neg = self.vmaf_neg.clone().filter(QualityMetricStats::is_valid);
        let cambi = self.cambi.clone().filter(QualityMetricStats::is_valid);
        let ssim = self.ssim.clone().filter(QualityMetricStats::is_valid);
        let ssimulacra2 = self
            .ssimulacra2
            .clone()
            .filter(QualityMetricStats::is_valid);
        if vmaf_neg.is_none() && cambi.is_none() && ssim.is_none() && ssimulacra2.is_none() {
            return None;
        }
        let sampling_mode = match self.sampling_mode.as_str() {
            "segments" | "subsample" | "full" => self.sampling_mode.clone(),
            _ => "segments".to_string(),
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
        Some(Self {
            vmaf_neg,
            cambi,
            ssim,
            ssimulacra2,
            sampling_mode,
            frames_evaluated,
            duration_ms: self.duration_ms,
            vmaf_model: self
                .vmaf_model
                .clone()
                .filter(|m| matches!(m.as_str(), "vmaf_v0.6.1neg" | "vmaf_4k_v0.6.1neg")),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolOverrides {
    pub ffmpeg: Option<String>,
    pub ffprobe: Option<String>,
    pub handbrake: Option<String>,
    pub mkvpropedit: Option<String>,
    pub mkvmerge: Option<String>,
    pub ccextractor: Option<String>,
}

impl ToolOverrides {
    /// Merge `self` (higher priority) over `fallback` (lower priority).
    pub fn merge_over(&self, fallback: &Self) -> Self {
        let pick = |a: &Option<String>, b: &Option<String>| {
            a.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| b.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
        };
        Self {
            ffmpeg: pick(&self.ffmpeg, &fallback.ffmpeg),
            ffprobe: pick(&self.ffprobe, &fallback.ffprobe),
            handbrake: pick(&self.handbrake, &fallback.handbrake),
            mkvpropedit: pick(&self.mkvpropedit, &fallback.mkvpropedit),
            mkvmerge: pick(&self.mkvmerge, &fallback.mkvmerge),
            ccextractor: pick(&self.ccextractor, &fallback.ccextractor),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeCapabilities {
    pub ffmpeg_version: Option<String>,
    pub ffprobe_version: Option<String>,
    pub handbrake_version: Option<String>,
    pub mkvpropedit_version: Option<String>,
    pub mkvmerge_version: Option<String>,
    #[serde(default)]
    pub ccextractor_version: Option<String>,
    #[serde(default)]
    pub vmaf_version: Option<String>,
    #[serde(default)]
    pub tool_paths: BTreeMap<String, String>,
    pub hw_encoders: Vec<String>,
    pub gpus: Vec<String>,
    pub cpu_cores: usize,
    pub total_memory_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HourlySlots {
    pub transcode_cpu: Option<u32>,
    pub transcode_gpu: Option<u32>,
    pub health_check: Option<u32>,
    pub health_check_gpu: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerLimits {
    #[serde(default)]
    pub awake_working: bool,
    #[serde(default)]
    pub awake_connected: bool,
    #[serde(default)]
    pub awake_grace_secs: u64,
    #[serde(default)]
    pub media_priority: u8,
    #[serde(default)]
    pub excluded_library_ids: Vec<String>,
    #[serde(default)]
    pub gpu_accepts_cpu: bool,
    /// Sunday first, in server local time. Empty means inherit all base counts.
    #[serde(default)]
    pub hourly_slots: Vec<HourlySlots>,
    #[serde(default)]
    pub schedule_disabled: bool,
    /// Zero leaves the independent GPU limits in effect.
    #[serde(default)]
    pub max_gpu_jobs: u32,
    pub transcode_cpu: u32,
    pub transcode_gpu: u32,
    pub health_check: u32,
    #[serde(default)]
    pub health_check_gpu: u32,
    #[serde(default)]
    pub relay_download_mbps: u32,
    #[serde(default)]
    pub relay_upload_mbps: u32,
    #[serde(default)]
    pub min_free_vram_mb: u32,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            awake_working: false,
            awake_connected: false,
            awake_grace_secs: 0,
            media_priority: 0,
            excluded_library_ids: Vec::new(),
            gpu_accepts_cpu: false,
            hourly_slots: Vec::new(),
            schedule_disabled: false,
            max_gpu_jobs: 0,
            transcode_cpu: 1,
            transcode_gpu: 1,
            health_check: 2,
            health_check_gpu: 0,
            relay_download_mbps: 0,
            relay_upload_mbps: 0,
            min_free_vram_mb: 0,
        }
    }
}

impl WorkerLimits {
    /// Apply only to the scheduler's local snapshot. Never persist effective counts.
    pub fn apply_hour(&mut self, schedule: &[bool], slot: usize) -> bool {
        if self.schedule_disabled {
            return true;
        }
        if schedule.len() == 168 && schedule.get(slot) == Some(&false) {
            return false;
        }
        if let Some(hour) = self.hourly_slots.get(slot) {
            self.transcode_cpu = hour.transcode_cpu.unwrap_or(self.transcode_cpu);
            self.transcode_gpu = hour.transcode_gpu.unwrap_or(self.transcode_gpu);
            self.health_check = hour.health_check.unwrap_or(self.health_check);
            self.health_check_gpu = hour.health_check_gpu.unwrap_or(self.health_check_gpu);
        }
        true
    }

    pub fn gpu_slot_open(&self, transcodes: u32, checks: u32) -> bool {
        self.max_gpu_jobs == 0 || transcodes.saturating_add(checks) < self.max_gpu_jobs
    }

    pub fn gpu_transcode_open(&self, transcodes: u32, checks: u32) -> bool {
        transcodes < self.transcode_gpu && self.gpu_slot_open(transcodes, checks)
    }

    pub fn gpu_dispatch_allowed(&self, metrics: &NodeMetrics) -> bool {
        self.min_free_vram_mb == 0
            || metrics.gpu_vram_total_mb.zip(metrics.gpu_vram_used_mb)
                .and_then(|(total, used)| total.checked_sub(used))
                .is_some_and(|free| free >= u64::from(self.min_free_vram_mb))
    }
}

/// Preserve omitted limits, including when an older console edits the worker slots.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerLimitsPatch {
    pub awake_working: Option<bool>,
    pub awake_connected: Option<bool>,
    pub awake_grace_secs: Option<u64>,
    pub excluded_library_ids: Option<Vec<String>>,
    pub gpu_accepts_cpu: Option<bool>,
    pub hourly_slots: Option<Vec<HourlySlots>>,
    pub schedule_disabled: Option<bool>,
    pub max_gpu_jobs: Option<u32>,
    pub transcode_cpu: Option<u32>,
    pub transcode_gpu: Option<u32>,
    pub health_check: Option<u32>,
    pub health_check_gpu: Option<u32>,
    pub relay_download_mbps: Option<u32>,
    pub relay_upload_mbps: Option<u32>,
    pub min_free_vram_mb: Option<u32>,
}

impl WorkerLimitsPatch {
    pub fn apply_to(self, limits: &mut WorkerLimits) {
        limits.awake_working = self.awake_working.unwrap_or(limits.awake_working);
        limits.awake_connected = self.awake_connected.unwrap_or(limits.awake_connected);
        limits.awake_grace_secs = self.awake_grace_secs.unwrap_or(limits.awake_grace_secs);
        if let Some(ids) = self.excluded_library_ids {
            limits.excluded_library_ids = ids;
        }
        limits.gpu_accepts_cpu = self.gpu_accepts_cpu.unwrap_or(limits.gpu_accepts_cpu);
        if let Some(hours) = self.hourly_slots {
            limits.hourly_slots = hours;
        }
        limits.schedule_disabled = self.schedule_disabled.unwrap_or(limits.schedule_disabled);
        limits.max_gpu_jobs = self.max_gpu_jobs.unwrap_or(limits.max_gpu_jobs);
        limits.transcode_cpu = self.transcode_cpu.unwrap_or(limits.transcode_cpu);
        limits.transcode_gpu = self.transcode_gpu.unwrap_or(limits.transcode_gpu);
        limits.health_check = self.health_check.unwrap_or(limits.health_check);
        limits.health_check_gpu = self.health_check_gpu.unwrap_or(limits.health_check_gpu);
        limits.relay_download_mbps = self.relay_download_mbps.unwrap_or(limits.relay_download_mbps);
        limits.relay_upload_mbps = self.relay_upload_mbps.unwrap_or(limits.relay_upload_mbps);
        limits.min_free_vram_mb = self.min_free_vram_mb.unwrap_or(limits.min_free_vram_mb);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathMapping {
    pub server_prefix: String,
    pub node_prefix: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeMetrics {
    #[serde(default)]
    pub inhibitor: String,
    #[serde(default)]
    pub process_memory_bytes: u64,
    #[serde(default)]
    pub peak_process_memory_bytes: u64,
    #[serde(default)]
    pub process_uptime_secs: u64,
    pub cpu_usage_pct: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub gpu_usage_pct: Option<f32>,
    pub gpu_vram_used_mb: Option<u64>,
    pub gpu_vram_total_mb: Option<u64>,
    pub active_workers: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeRecord {
    pub id: String,
    pub name: String,
    pub is_embedded: bool,
    pub status: String,
    pub os: String,
    pub arch: String,
    pub version: String,
    pub storage_mode: StorageMode,
    pub capabilities: NodeCapabilities,
    pub worker_limits: WorkerLimits,
    #[serde(default)]
    pub health_check_config: NodeHealthCheckConfig,
    pub path_mappings: Vec<PathMapping>,
    #[serde(default)]
    pub allowed_library_ids: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub paused: bool,
    #[serde(default = "default_schedule")]
    pub schedule: Vec<bool>,
    pub priority: i32,
    pub last_seen_at: String,
    pub metrics: NodeMetrics,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNodeRequest {
    pub name: Option<String>,
    pub worker_limits: Option<WorkerLimitsPatch>,
    pub health_check_config: Option<NodeHealthCheckConfig>,
    pub path_mappings: Option<Vec<PathMapping>>,
    pub allowed_library_ids: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub storage_mode: Option<StorageMode>,
    pub paused: Option<bool>,
    pub schedule: Option<Vec<bool>>,
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowHandoffRecord {
    pub id: String,
    pub file_id: String,
    pub library_id: String,
    pub flow_id: String,
    pub resume_node_id: String,
    #[serde(default)]
    pub required_tags: Vec<String>,
    #[serde(default)]
    pub require_embedded: bool,
    pub working_cache_path: Option<String>,
    pub working_target_container: Option<String>,
    #[serde(default)]
    pub working_is_modified: bool,
    #[serde(default)]
    pub flow_variables: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_metrics: Option<QualityMetricsSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub automation_item_id: Option<String>,
    #[serde(default)]
    pub source_size_bytes: Option<i64>,
    #[serde(default)]
    pub source_mtime_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_snapshot_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_flows_snapshot_json: Option<String>,
    #[serde(default)]
    pub allowed_node_ids: Vec<String>,
    pub status: String, // "waiting" | "running" | "completed" | "failed"
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingWaitingReason {
    pub kind: String, // "library_tags" | "handoff" | "gpu_health"
    pub scope_id: String,
    pub scope_name: String,
    #[serde(default)]
    pub required_tags: Vec<String>,
    pub queued_count: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowPosition {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowNode {
    pub id: String,
    pub block_type: String,
    pub label: String,
    pub position: FlowPosition,
    #[serde(default)]
    pub config: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowEdge {
    pub id: String,
    pub source: String,
    pub source_handle: String,
    pub target: String,
    #[serde(default = "default_target_handle")]
    pub target_handle: String,
}

fn default_target_handle() -> String {
    "in".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowGraph {
    #[serde(default)]
    pub nodes: Vec<FlowNode>,
    #[serde(default)]
    pub edges: Vec<FlowEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: i32,
    pub graph: FlowGraph,
    pub is_template: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFlowRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub graph: FlowGraph,
    #[serde(default)]
    pub is_template: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFlowRequest {
    /// Timestamp from the last read. Includes edits that do not bump graph version.
    pub expected_updated_at: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub graph: Option<FlowGraph>,
    pub is_template: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockSelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockInputField {
    pub key: String,
    pub label: String,
    pub input_type: String, // "text" | "number" | "select" | "switch" | "textarea" | "flow_select"
    pub default_value: serde_json::Value,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub help: Option<String>,
    #[serde(default)]
    pub options: Vec<BlockSelectOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockPort {
    pub id: String,
    pub label: String,
    pub tone: String, // "cyan" | "emerald" | "amber" | "rose" | "slate"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockDefinition {
    pub block_type: String,
    pub name: String,
    pub category: String, // "entry" | "condition" | "ffmpeg" | "media" | "output" | "control"
    pub description: String,
    pub has_input: bool,
    pub inputs: Vec<BlockInputField>,
    pub outputs: Vec<BlockPort>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatedStep {
    pub node_id: String,
    pub block_type: String,
    pub label: String,
    pub branch_taken: Option<String>,
    pub summary: String,
    pub command_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_flow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowSimulationResult {
    pub file_id: String,
    pub file_name: String,
    pub visited_steps: Vec<SimulatedStep>,
    pub final_outcome: String, // "replace" | "stage" | "skip" | "fail" | "no_terminal_action"
    pub uses_gpu: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulateFlowRequest {
    pub file_id: String,
    /// Optional unsaved graph from the Flow Studio canvas to simulate before saving.
    pub graph: Option<FlowGraph>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRecord {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub trigger_type: String, // "manual" | "interval" | "cron" | "startup" | "event"
    pub trigger_config: serde_json::Value,
    pub action_type: String, // "scan_library" | "requeue_errors" | "queue_health_checks" | "http_webhook" | "notify_integration" | "run_flow"
    pub target_library_id: Option<String>,
    #[serde(default)]
    pub target_library_ids: Vec<String>,
    #[serde(default)]
    pub target_node_ids: Vec<String>,
    pub flow_id: Option<String>,
    pub action_config: serde_json::Value,
    #[serde(default)]
    pub allow_overlap: bool,
    pub last_run_at: Option<String>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAutomationRequest {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub trigger_type: String,
    #[serde(default)]
    pub trigger_config: serde_json::Value,
    pub action_type: String,
    pub target_library_id: Option<String>,
    #[serde(default)]
    pub target_library_ids: Vec<String>,
    #[serde(default)]
    pub target_node_ids: Vec<String>,
    pub flow_id: Option<String>,
    #[serde(default)]
    pub action_config: serde_json::Value,
    #[serde(default)]
    pub allow_overlap: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAutomationRequest {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub trigger_type: Option<String>,
    pub trigger_config: Option<serde_json::Value>,
    pub action_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub target_library_id: Option<Option<String>>,
    pub target_library_ids: Option<Vec<String>>,
    pub target_node_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub flow_id: Option<Option<String>>,
    pub action_config: Option<serde_json::Value>,
    pub allow_overlap: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunRecord {
    pub id: String,
    pub automation_id: String,
    pub trigger_source: String,
    pub status: String, // "running" | "ok" | "error" | "skipped_overlap"
    pub message: String,
    pub target_flow_id: Option<String>,
    #[serde(default)]
    pub target_library_ids: Vec<String>,
    #[serde(default)]
    pub target_node_ids: Vec<String>,
    pub total_files: i64,
    pub completed_files: i64,
    pub failed_files: i64,
    pub skipped_files: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunItem {
    /// 0 = normal, 1 = immediate, 2 = immediate with worker-count override.
    #[serde(default)]
    pub launch_priority: i64,
    #[serde(default)]
    pub bypass_staging: bool,
    pub id: String,
    pub run_id: String,
    pub automation_id: String,
    pub file_id: String,
    pub library_id: String,
    pub flow_id: String,
    #[serde(default)]
    pub allowed_node_ids: Vec<String>,
    #[serde(default)]
    pub seq: i64,
    #[serde(default = "default_file_scope")]
    pub file_scope: String,
    pub status: String,
    pub job_id: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_file_scope() -> String {
    "queued".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalVariablesPayload {
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSummary {
    pub total_files: i64,
    pub queued_transcode: i64,
    pub processing: i64,
    pub staged: i64,
    pub completed: i64,
    pub skipped: i64,
    pub transcode_errors: i64,
    pub hold: i64,
    pub health_queued: i64,
    pub healthy: i64,
    pub health_errors: i64,
    #[serde(default)]
    pub quarantined: i64,
    pub total_size_bytes: i64,
    pub original_size_bytes: i64,
    pub space_saved_bytes: i64,
    pub active_jobs: Vec<Job>,
    pub libraries_count: i64,
    pub paused_libraries: i64,
    pub online_nodes: i64,
    #[serde(default)]
    pub waiting_reasons: Vec<RoutingWaitingReason>,
    pub server_version: String,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketCount {
    pub name: String,
    pub count: i64,
    pub size_bytes: i64,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySavingsStat {
    pub library_id: String,
    pub library_name: String,
    pub file_count: i64,
    pub current_size_bytes: i64,
    pub original_size_bytes: i64,
    pub space_saved_bytes: i64,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeThroughputStat {
    pub node_id: String,
    pub node_name: String,
    pub total_jobs: i64,
    pub completed_jobs: i64,
    pub failed_jobs: i64,
    pub cancelled_jobs: i64,
    pub success_rate_pct: f64,
    pub space_saved_bytes: i64,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsHistoryPoint {
    pub date: String,
    pub completed_jobs: i64,
    pub failed_jobs: i64,
    pub space_saved_bytes: i64,
    pub cumulative_saved_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsSummary {
    pub by_codec: Vec<BucketCount>,
    pub by_container: Vec<BucketCount>,
    pub by_resolution: Vec<BucketCount>,
    pub by_status: Vec<BucketCount>,
    pub total_files: i64,
    pub total_size_bytes: i64,
    pub space_saved_bytes: i64,
    #[serde(default)]
    pub reclaimed_bytes: i64,
    #[serde(default)]
    pub growth_bytes: i64,
    #[serde(default)]
    pub attempted_savings_bytes: i64,
    #[serde(default)]
    pub legacy_estimate_bytes: Option<i64>,
    #[serde(default)]
    pub range: String,
    #[serde(default)]
    pub by_library: Vec<LibrarySavingsStat>,
    #[serde(default)]
    pub node_throughput: Vec<NodeThroughputStat>,
    #[serde(default)]
    pub history_series: Vec<AnalyticsHistoryPoint>,
    #[serde(default)]
    pub jobs_in_range: i64,
    #[serde(default)]
    pub overall_success_rate_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateFileEntry {
    pub file_id: String,
    pub library_id: String,
    pub library_name: String,
    pub file_name: String,
    pub relative_path: String,
    pub abs_path: String,
    pub size_bytes: i64,
    pub video_codec: Option<String>,
    pub video_height: Option<i64>,
    pub duration_secs: Option<f64>,
    pub inode_key: Option<String>,
    pub content_hash: Option<String>,
    pub content_hash_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub key: String,
    pub kind: String, // "hardlink" | "exact_hash" | "media_properties"
    pub label: String,
    pub files: Vec<DuplicateFileEntry>,
    pub reclaimable_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateReport {
    pub hardlink_groups: Vec<DuplicateGroup>,
    pub exact_hash_groups: Vec<DuplicateGroup>,
    pub property_groups: Vec<DuplicateGroup>,
    pub total_hardlink_groups: usize,
    pub total_exact_duplicate_groups: usize,
    pub total_property_duplicate_groups: usize,
    pub estimated_reclaimable_bytes: i64,
    pub hashed_files: i64,
    pub total_indexed_files: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateScanRequest {
    pub library_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>, // "sampled" | "full"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateScanResult {
    pub mode: String,
    pub scanned_files: usize,
    pub hashed_files: usize,
    pub skipped_unreadable: usize,
    pub report: DuplicateReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PagedResult<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<DirectoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkFileActionRequest {
    /// The console binds a selection to the exact staged outputs that were reviewed.
    #[serde(default)]
    pub expected_staged_at: Option<std::collections::HashMap<String, String>>,
    pub file_ids: Vec<String>,
    pub action: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagingDecision {
    Reviewed,
    Requeue,
    Approve,
    Reject,
    Fail,
}

impl From<bool> for StagingDecision {
    fn from(approve: bool) -> Self {
        if approve {
            Self::Approve
        } else {
            Self::Reject
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFilePriorityRequest {
    /// Explicit priority override (`-1000..=1000`). Takes precedence over `action` when set.
    #[serde(default)]
    pub priority: Option<i32>,
    /// Convenience action: `"bump"` (+100), `"defer"` (-100), or `"reset"` (0).
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobLogMatchedLine {
    pub line_number: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobLogSearchMatch {
    pub job: Job,
    pub matched_lines: Vec<JobLogMatchedLine>,
    pub total_matches_in_job: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobLogSearchResponse {
    pub query: String,
    pub scanned_jobs: usize,
    /// Only true when the remaining search range was exhausted without read failures.
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub incomplete_jobs: usize,
    #[serde(default)]
    pub next_cursor: Option<String>,
    pub results: Vec<JobLogSearchMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingVerdictRequest {
    pub approve: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub library_id: String,
    pub scanned: usize,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub errors: usize,
}

// ─── Phase 4: External Plugins ───────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginRuntime {
    Python3,
    Bash,
    Node,
    Classic,
    FlowJs,
    Executable,
}

impl PluginRuntime {
    pub fn is_commonjs(self) -> bool {
        matches!(self, Self::Classic | Self::FlowJs)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Python3 => "python3",
            Self::Bash => "bash",
            Self::Node => "node",
            Self::Classic => "classic",
            Self::FlowJs => "flowjs",
            Self::Executable => "executable",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "python" | "python3" => Self::Python3,
            "sh" | "bash" => Self::Bash,
            "node" | "nodejs" | "javascript" => Self::Node,
            "classic" => Self::Classic,
            "flowjs" => Self::FlowJs,
            "executable" | "binary" => Self::Executable,
            _ => Self::Python3,
        }
    }

    pub fn script_extension(&self) -> &'static str {
        match self {
            Self::Python3 => "py",
            Self::Bash => "sh",
            Self::Node => "mjs",
            Self::Classic | Self::FlowJs => "cjs",
            Self::Executable => "bin",
        }
    }
}

pub fn validate_plugin_slug(slug: &str) -> Result<(), String> {
    let s = slug.trim();
    if s.is_empty() || s.len() > 48 {
        return Err("Plugin slug must be 1..=48 characters".into());
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err("Plugin slug must start with a lowercase letter or digit".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(
            "Plugin slug may only contain lowercase letters, digits, hyphens, and underscores"
                .into(),
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRecord {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub runtime: PluginRuntime,
    pub script_content: String,
    pub entrypoint: Option<String>,
    pub timeout_secs: u64,
    pub enabled: bool,
    pub last_run_at: Option<String>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePluginRequest {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_plugin_runtime")]
    pub runtime: PluginRuntime,
    #[serde(default)]
    pub script_content: String,
    pub entrypoint: Option<String>,
    #[serde(default = "default_plugin_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_plugin_runtime() -> PluginRuntime {
    PluginRuntime::Python3
}

fn default_plugin_timeout() -> u64 {
    60
}

fn default_empty_obj() -> serde_json::Value {
    serde_json::json!({})
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePluginRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub runtime: Option<PluginRuntime>,
    pub script_content: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub entrypoint: Option<Option<String>>,
    pub timeout_secs: Option<u64>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTestRequest {
    pub file_id: Option<String>,
    #[serde(default = "default_empty_obj")]
    pub config: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTestResult {
    pub ok: bool,
    pub branch: String,
    pub message: String,
    pub new_working_path: Option<String>,
    pub variables: serde_json::Map<String, serde_json::Value>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
}

// ─── Phase 4: Integrations ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntegrationKind {
    Sonarr,
    Radarr,
    Plex,
    Jellyfin,
    Discord,
    Slack,
    Webhook,
    Autoscan,
    Apprise,
}

impl IntegrationKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sonarr => "sonarr",
            Self::Radarr => "radarr",
            Self::Plex => "plex",
            Self::Jellyfin => "jellyfin",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Webhook => "webhook",
            Self::Autoscan => "autoscan",
            Self::Apprise => "apprise",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sonarr" => Self::Sonarr,
            "radarr" => Self::Radarr,
            "plex" => Self::Plex,
            "jellyfin" => Self::Jellyfin,
            "discord" => Self::Discord,
            "slack" => Self::Slack,
            "autoscan" => Self::Autoscan,
            "apprise" => Self::Apprise,
            _ => Self::Webhook,
        }
    }
}

/// Canonical notification events supported by Discord, Slack, Webhook, and Apprise rules.
pub const NOTIFICATION_EVENTS: &[(&str, &str, &str)] = &[
    ("on_server_started", "Server Started", "system"),
    ("on_worker_connected", "Worker Connected", "system"),
    ("on_worker_disconnected", "Worker Disconnected", "system"),
    ("on_cache_full", "Cache / Staging Full", "system"),
    ("on_update_ready", "Server Update Ready", "system"),
    ("on_transcode_success", "Transcode Succeeded", "transcode"),
    ("on_transcode_failed", "Transcode Failed", "transcode"),
    ("on_transcode_cancelled", "Transcode Cancelled", "transcode"),
    ("on_health_success", "Health Check Succeeded", "health"),
    ("on_health_failed", "Health Check Failed", "health"),
    ("on_health_cancelled", "Health Check Cancelled", "health"),
    ("on_staged", "Staged Result Needs Review", "review"),
    ("on_job_completed", "Any Job Completed", "legacy"),
    ("on_job_failed", "Any Job Failed", "legacy"),
    ("on_health_corrupted", "Health Corrupted", "legacy"),
    ("on_scan_added", "New Files Scanned", "scan"),
];

pub fn normalize_notification_event(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on_server_started" | "server_started" | "serverstarted" | "server-started" => {
            Some("on_server_started")
        }
        "on_worker_connected"
        | "worker_connected"
        | "workerconnected"
        | "node_connected"
        | "worker-connected" => Some("on_worker_connected"),
        "on_worker_disconnected"
        | "worker_disconnected"
        | "workerdisconnected"
        | "node_disconnected"
        | "worker-disconnected" => Some("on_worker_disconnected"),
        "on_cache_full" | "cache_full" | "cachefull" | "cache-full" => Some("on_cache_full"),
        "on_update_ready" | "update_ready" | "updateready" | "server_update" | "update-ready" => {
            Some("on_update_ready")
        }
        "on_transcode_success"
        | "transcode_success"
        | "transcodesuccess"
        | "transcode-success" => Some("on_transcode_success"),
        "on_transcode_failed"
        | "transcode_failed"
        | "transcodefail"
        | "transcodefailed"
        | "transcode-failed" => Some("on_transcode_failed"),
        "on_transcode_cancelled"
        | "transcode_cancelled"
        | "transcode_canceled"
        | "transcodecancelled"
        | "transcode-cancelled" => Some("on_transcode_cancelled"),
        "on_health_success"
        | "health_success"
        | "healthchecksuccess"
        | "health-success" => Some("on_health_success"),
        "on_health_failed"
        | "health_failed"
        | "healthcheckfail"
        | "healthcheckfailed"
        | "health-failed" => Some("on_health_failed"),
        "on_health_cancelled"
        | "health_cancelled"
        | "health_canceled"
        | "healthcheckcancelled"
        | "health-cancelled" => Some("on_health_cancelled"),
        "on_staged"
        | "on_review_needed"
        | "review_needed"
        | "staged"
        | "needs_review"
        | "review-needed" => Some("on_staged"),
        "on_job_completed" | "job_completed" => Some("on_job_completed"),
        "on_job_failed" | "job_failed" => Some("on_job_failed"),
        "on_health_corrupted" | "health_corrupted" => Some("on_health_corrupted"),
        "on_scan_added" | "scan_added" => Some("on_scan_added"),
        _ => None,
    }
}

pub fn mask_secret_hint(secret: &str) -> Option<String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 4 {
        Some("••••".to_string())
    } else {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        Some(format!("••••{tail}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationRecord {
    pub id: String,
    pub name: String,
    pub kind: IntegrationKind,
    pub enabled: bool,
    pub url: String,
    pub has_api_key: bool,
    pub api_key_hint: Option<String>,
    pub events: Vec<String>,
    pub config: serde_json::Value,
    pub last_triggered_at: Option<String>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct IntegrationWithSecret {
    pub record: IntegrationRecord,
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateIntegrationRequest {
    pub name: String,
    pub kind: IntegrationKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default = "default_empty_obj")]
    pub config: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateIntegrationRequest {
    pub name: Option<String>,
    pub kind: Option<IntegrationKind>,
    pub enabled: Option<bool>,
    pub url: Option<String>,
    pub api_key: Option<String>,
    pub clear_api_key: Option<bool>,
    pub events: Option<Vec<String>>,
    pub config: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationTestResult {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub message: String,
    pub duration_ms: u64,
}

// ─── Phase 4: Local Auth, API Keys & Backups ─────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Admin,
    Operator,
    Viewer,
}

impl UserRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Operator => "operator",
            Self::Viewer => "viewer",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Self::Admin,
            "operator" => Self::Operator,
            _ => Self::Viewer,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    pub role: UserRole,
    pub created_at: String,
    pub updated_at: String,
    pub last_login_at: Option<String>,
    #[serde(default)]
    pub must_change_password: bool,
    #[serde(default)]
    pub sso_only: bool,
}

#[derive(Debug, Clone)]
pub struct UserWithPassword {
    pub user: UserRecord,
    pub password_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetUserPasswordResponse {
    pub user: UserRecord,
    pub temporary_password: String,
    pub must_change_password: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiKeyScope {
    Read,
    Write,
    Admin,
}

impl ApiKeyScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Self::Admin,
            "write" => Self::Write,
            _ => Self::Read,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyRecord {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub scope: ApiKeyScope,
    pub created_by: Option<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked: bool,
    pub created_at: String,
    #[serde(default)]
    pub env_managed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateApiKeyRequest {
    pub name: String,
    #[serde(default = "default_api_key_scope")]
    pub scope: ApiKeyScope,
    pub expires_in_days: Option<i64>,
}

fn default_api_key_scope() -> ApiKeyScope {
    ApiKeyScope::Read
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateApiKeyResponse {
    pub api_key: String,
    pub record: ApiKeyRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PublicSsoProvider {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub login_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusResponse {
    pub auth_enabled: bool,
    pub has_users: bool,
    pub authenticated: bool,
    pub user: Option<UserRecord>,
    #[serde(default)]
    pub auth_method: Option<String>,
    #[serde(default)]
    pub auth_provider: Option<String>,
    #[serde(default)]
    pub auth_provider_name: Option<String>,
    #[serde(default)]
    pub oidc_enabled: bool,
    #[serde(default)]
    pub oidc_provider_name: Option<String>,
    #[serde(default)]
    pub sso_providers: Vec<PublicSsoProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcStoredConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_oidc_provider_name")]
    pub provider_name: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default)]
    pub redirect_uri: String,
    #[serde(default = "default_oidc_scopes")]
    pub scopes: String,
    #[serde(default = "default_oidc_role_claim")]
    pub role_claim: String,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub operator_groups: Vec<String>,
    #[serde(default = "default_oidc_default_role")]
    pub default_role: UserRole,
    #[serde(default = "default_true")]
    pub auto_provision_users: bool,
    #[serde(default = "default_true")]
    pub sync_role_on_login: bool,
    #[serde(default)]
    pub require_verified_email: bool,
}

fn default_oidc_provider_name() -> String {
    "SSO".to_string()
}

fn default_oidc_scopes() -> String {
    "openid email profile".to_string()
}

fn default_oidc_role_claim() -> String {
    "groups".to_string()
}

fn default_oidc_default_role() -> UserRole {
    UserRole::Viewer
}

impl Default for OidcStoredConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider_name: default_oidc_provider_name(),
            issuer_url: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            redirect_uri: String::new(),
            scopes: default_oidc_scopes(),
            role_claim: default_oidc_role_claim(),
            admin_groups: Vec::new(),
            operator_groups: Vec::new(),
            default_role: default_oidc_default_role(),
            auto_provision_users: true,
            sync_role_on_login: true,
            require_verified_email: false,
        }
    }
}

impl OidcStoredConfig {
    pub fn to_view(&self) -> OidcConfigView {
        OidcConfigView {
            enabled: self.enabled,
            provider_name: self.provider_name.clone(),
            issuer_url: self.issuer_url.clone(),
            client_id: self.client_id.clone(),
            has_client_secret: !self.client_secret.trim().is_empty(),
            redirect_uri: self.redirect_uri.clone(),
            scopes: self.scopes.clone(),
            role_claim: self.role_claim.clone(),
            admin_groups: self.admin_groups.clone(),
            operator_groups: self.operator_groups.clone(),
            default_role: self.default_role,
            auto_provision_users: self.auto_provision_users,
            sync_role_on_login: self.sync_role_on_login,
            require_verified_email: self.require_verified_email,
            allow_new_signins: true,
            env_managed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcConfigView {
    pub enabled: bool,
    pub provider_name: String,
    pub issuer_url: String,
    pub client_id: String,
    pub has_client_secret: bool,
    pub redirect_uri: String,
    pub scopes: String,
    pub role_claim: String,
    pub admin_groups: Vec<String>,
    pub operator_groups: Vec<String>,
    pub default_role: UserRole,
    pub auto_provision_users: bool,
    pub sync_role_on_login: bool,
    #[serde(default)]
    pub require_verified_email: bool,
    #[serde(default = "default_true")]
    pub allow_new_signins: bool,
    #[serde(default)]
    pub env_managed: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateOidcConfigRequest {
    pub enabled: bool,
    #[serde(default = "default_oidc_provider_name")]
    pub provider_name: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub clear_client_secret: bool,
    #[serde(default)]
    pub redirect_uri: String,
    #[serde(default = "default_oidc_scopes")]
    pub scopes: String,
    #[serde(default = "default_oidc_role_claim")]
    pub role_claim: String,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub operator_groups: Vec<String>,
    #[serde(default = "default_oidc_default_role")]
    pub default_role: UserRole,
    #[serde(default = "default_true")]
    pub auto_provision_users: bool,
    #[serde(default = "default_true")]
    pub sync_role_on_login: bool,
    #[serde(default)]
    pub require_verified_email: Option<bool>,
    #[serde(default)]
    pub allow_new_signins: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SsoProviderKind {
    Google,
    Entra,
    Github,
    Oidc,
}

impl SsoProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Entra => "entra",
            Self::Github => "github",
            Self::Oidc => "oidc",
        }
    }

    pub fn from_id_or_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "google" => Self::Google,
            "entra" | "microsoft" | "azure" => Self::Entra,
            "github" => Self::Github,
            _ => Self::Oidc,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SsoProviderStoredConfig {
    pub id: String,
    pub kind: SsoProviderKind,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_new_signins: bool,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub tenant_id: String,
    #[serde(default)]
    pub api_base_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default)]
    pub redirect_uri: String,
    #[serde(default)]
    pub scopes: String,
    #[serde(default = "default_oidc_role_claim")]
    pub role_claim: String,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub operator_groups: Vec<String>,
    #[serde(default = "default_oidc_default_role")]
    pub default_role: UserRole,
    #[serde(default = "default_true")]
    pub auto_provision_users: bool,
    #[serde(default = "default_true")]
    pub sync_role_on_login: bool,
    #[serde(default)]
    pub require_verified_email: bool,
}

impl SsoProviderStoredConfig {
    pub fn default_for(id: &str, kind: SsoProviderKind) -> Self {
        match kind {
            SsoProviderKind::Google => Self {
                id: id.to_string(),
                kind,
                enabled: false,
                allow_new_signins: true,
                display_name: "Google".to_string(),
                issuer_url: "https://accounts.google.com".to_string(),
                tenant_id: String::new(),
                api_base_url: String::new(),
                client_id: String::new(),
                client_secret: String::new(),
                redirect_uri: String::new(),
                scopes: "openid email profile".to_string(),
                role_claim: "groups".to_string(),
                admin_groups: Vec::new(),
                operator_groups: Vec::new(),
                default_role: UserRole::Viewer,
                auto_provision_users: true,
                sync_role_on_login: false,
                require_verified_email: true,
            },
            SsoProviderKind::Entra => Self {
                id: id.to_string(),
                kind,
                enabled: false,
                allow_new_signins: true,
                display_name: "Microsoft Entra".to_string(),
                issuer_url: String::new(),
                tenant_id: "common".to_string(),
                api_base_url: String::new(),
                client_id: String::new(),
                client_secret: String::new(),
                redirect_uri: String::new(),
                scopes: "openid email profile".to_string(),
                role_claim: "groups".to_string(),
                admin_groups: Vec::new(),
                operator_groups: Vec::new(),
                default_role: UserRole::Viewer,
                auto_provision_users: true,
                sync_role_on_login: true,
                require_verified_email: false,
            },
            SsoProviderKind::Github => Self {
                id: id.to_string(),
                kind,
                enabled: false,
                allow_new_signins: true,
                display_name: "GitHub".to_string(),
                issuer_url: "https://github.com".to_string(),
                tenant_id: String::new(),
                api_base_url: "https://api.github.com".to_string(),
                client_id: String::new(),
                client_secret: String::new(),
                redirect_uri: String::new(),
                scopes: "read:user user:email".to_string(),
                role_claim: String::new(),
                admin_groups: Vec::new(),
                operator_groups: Vec::new(),
                default_role: UserRole::Viewer,
                auto_provision_users: true,
                sync_role_on_login: false,
                require_verified_email: true,
            },
            SsoProviderKind::Oidc => Self {
                id: id.to_string(),
                kind,
                enabled: false,
                allow_new_signins: true,
                display_name: if id == "oidc" {
                    "SSO".to_string()
                } else {
                    id.to_string()
                },
                issuer_url: String::new(),
                tenant_id: String::new(),
                api_base_url: String::new(),
                client_id: String::new(),
                client_secret: String::new(),
                redirect_uri: String::new(),
                scopes: "openid email profile".to_string(),
                role_claim: "groups".to_string(),
                admin_groups: Vec::new(),
                operator_groups: Vec::new(),
                default_role: UserRole::Viewer,
                auto_provision_users: true,
                sync_role_on_login: true,
                require_verified_email: false,
            },
        }
    }

    pub fn from_legacy_oidc(cfg: &OidcStoredConfig) -> Self {
        Self {
            id: "oidc".to_string(),
            kind: SsoProviderKind::Oidc,
            enabled: cfg.enabled,
            allow_new_signins: true,
            display_name: cfg.provider_name.clone(),
            issuer_url: cfg.issuer_url.clone(),
            tenant_id: String::new(),
            api_base_url: String::new(),
            client_id: cfg.client_id.clone(),
            client_secret: cfg.client_secret.clone(),
            redirect_uri: cfg.redirect_uri.clone(),
            scopes: cfg.scopes.clone(),
            role_claim: cfg.role_claim.clone(),
            admin_groups: cfg.admin_groups.clone(),
            operator_groups: cfg.operator_groups.clone(),
            default_role: cfg.default_role,
            auto_provision_users: cfg.auto_provision_users,
            sync_role_on_login: cfg.sync_role_on_login,
            require_verified_email: cfg.require_verified_email,
        }
    }

    pub fn to_legacy_oidc(&self) -> OidcStoredConfig {
        OidcStoredConfig {
            enabled: self.enabled,
            provider_name: if self.display_name.trim().is_empty() {
                "SSO".to_string()
            } else {
                self.display_name.clone()
            },
            issuer_url: self.issuer_url.clone(),
            client_id: self.client_id.clone(),
            client_secret: self.client_secret.clone(),
            redirect_uri: self.redirect_uri.clone(),
            scopes: self.scopes.clone(),
            role_claim: self.role_claim.clone(),
            admin_groups: self.admin_groups.clone(),
            operator_groups: self.operator_groups.clone(),
            default_role: self.default_role,
            auto_provision_users: self.auto_provision_users,
            sync_role_on_login: self.sync_role_on_login,
            require_verified_email: self.require_verified_email,
        }
    }

    pub fn effective_issuer_url(&self) -> String {
        let explicit = self.issuer_url.trim().trim_end_matches('/');
        if !explicit.is_empty() {
            return explicit.to_string();
        }
        match self.kind {
            SsoProviderKind::Google => "https://accounts.google.com".to_string(),
            SsoProviderKind::Entra => {
                let tenant = self.tenant_id.trim();
                let t = if tenant.is_empty() { "common" } else { tenant };
                format!("https://login.microsoftonline.com/{t}/v2.0")
            }
            SsoProviderKind::Github => "https://github.com".to_string(),
            SsoProviderKind::Oidc => String::new(),
        }
    }

    pub fn is_configured(&self) -> bool {
        if self.client_id.trim().is_empty() {
            return false;
        }
        match self.kind {
            SsoProviderKind::Github => !self.client_secret.trim().is_empty(),
            _ => !self.effective_issuer_url().is_empty(),
        }
    }

    pub fn to_view(&self, env_managed: bool) -> SsoProviderView {
        SsoProviderView {
            id: self.id.clone(),
            kind: self.kind,
            enabled: self.enabled,
            allow_new_signins: self.allow_new_signins,
            configured: self.is_configured(),
            env_managed,
            display_name: self.display_name.clone(),
            issuer_url: self.issuer_url.clone(),
            effective_issuer_url: self.effective_issuer_url(),
            tenant_id: self.tenant_id.clone(),
            api_base_url: self.api_base_url.clone(),
            client_id: self.client_id.clone(),
            has_client_secret: !self.client_secret.trim().is_empty(),
            redirect_uri: self.redirect_uri.clone(),
            scopes: self.scopes.clone(),
            role_claim: self.role_claim.clone(),
            admin_groups: self.admin_groups.clone(),
            operator_groups: self.operator_groups.clone(),
            default_role: self.default_role,
            auto_provision_users: self.auto_provision_users,
            sync_role_on_login: self.sync_role_on_login,
            require_verified_email: self.require_verified_email,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SsoProviderView {
    pub id: String,
    pub kind: SsoProviderKind,
    pub enabled: bool,
    pub allow_new_signins: bool,
    pub configured: bool,
    pub env_managed: bool,
    pub display_name: String,
    pub issuer_url: String,
    pub effective_issuer_url: String,
    pub tenant_id: String,
    pub api_base_url: String,
    pub client_id: String,
    pub has_client_secret: bool,
    pub redirect_uri: String,
    pub scopes: String,
    pub role_claim: String,
    pub admin_groups: Vec<String>,
    pub operator_groups: Vec<String>,
    pub default_role: UserRole,
    pub auto_provision_users: bool,
    pub sync_role_on_login: bool,
    pub require_verified_email: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSsoProviderRequest {
    pub kind: Option<SsoProviderKind>,
    pub enabled: Option<bool>,
    pub allow_new_signins: Option<bool>,
    pub display_name: Option<String>,
    pub issuer_url: Option<String>,
    pub tenant_id: Option<String>,
    pub api_base_url: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    #[serde(default)]
    pub clear_client_secret: bool,
    pub redirect_uri: Option<String>,
    pub scopes: Option<String>,
    pub role_claim: Option<String>,
    pub admin_groups: Option<Vec<String>>,
    pub operator_groups: Option<Vec<String>>,
    pub default_role: Option<UserRole>,
    pub auto_provision_users: Option<bool>,
    pub sync_role_on_login: Option<bool>,
    pub require_verified_email: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleOAuthImportResponse {
    pub client_id: String,
    pub has_client_secret: bool,
    pub redirect_uris: Vec<String>,
    pub expected_callback_url: String,
    pub callback_matched: bool,
    pub warnings: Vec<String>,
    pub applied: bool,
    pub provider: Option<SsoProviderView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LinkedSsoIdentity {
    pub provider_id: String,
    pub issuer: String,
    pub email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingSsoAssignment {
    pub provider_id: String,
    pub email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserLoginMethodsView {
    pub password: bool,
    pub sso_only: bool,
    pub must_change_password: bool,
    pub can_disable_password: bool,
    pub providers: Vec<LinkedSsoIdentity>,
    pub pending_providers: Vec<PendingSsoAssignment>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackupKind {
    #[default]
    Manual,
    Scheduled,
    PreRestore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRecord {
    pub name: String,
    pub size_bytes: u64,
    pub created_at: String,
    #[serde(default)]
    pub kind: BackupKind,
}

fn default_backup_interval_hours() -> u32 {
    24
}

fn default_backup_preferred_hour() -> u8 {
    3
}

fn default_backup_retention_count() -> u32 {
    7
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackupScheduleConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_backup_interval_hours")]
    pub interval_hours: u32,
    #[serde(default = "default_backup_preferred_hour")]
    pub preferred_hour: u8,
    #[serde(default = "default_backup_retention_count")]
    pub retention_count: u32,
}

impl Default for BackupScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_hours: default_backup_interval_hours(),
            preferred_hour: default_backup_preferred_hour(),
            retention_count: default_backup_retention_count(),
        }
    }
}

impl BackupScheduleConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=720).contains(&self.interval_hours) {
            return Err("Backup interval must be between 1 and 720 hours".into());
        }
        if self.preferred_hour > 23 {
            return Err("Preferred backup hour must be between 0 and 23".into());
        }
        if !(1..=365).contains(&self.retention_count) {
            return Err("Backup retention count must be between 1 and 365".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupScheduleState {
    #[serde(default)]
    pub enabled_at: Option<String>,
    #[serde(default)]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub last_backup_name: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_pruned_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupScheduleStatus {
    pub config: BackupScheduleConfig,
    pub enabled_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_backup_name: Option<String>,
    pub last_error: Option<String>,
    pub last_pruned_count: usize,
    pub next_run_at: Option<String>,
    pub scheduled_backup_count: usize,
    pub server_timezone: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunScheduledBackupResponse {
    pub backup: BackupRecord,
    pub pruned_names: Vec<String>,
    pub status: BackupScheduleStatus,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigEntityType {
    Flow,
    Library,
}

impl ConfigEntityType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Flow => "flow",
            Self::Library => "library",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "library" => Self::Library,
            _ => Self::Flow,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigRevisionRecord {
    pub id: String,
    pub entity_type: ConfigEntityType,
    pub entity_id: String,
    pub revision: i64,
    pub entity_name: String,
    pub summary: String,
    pub snapshot: serde_json::Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowTemplateStatus {
    pub key: String,
    pub name: String,
    pub description: String,
    pub node_count: usize,
    pub installed: bool,
    pub installed_flow_id: Option<String>,
    pub installed_flow_name: Option<String>,
    pub modified: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallFlowTemplatesRequest {
    #[serde(default)]
    pub keys: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallFlowTemplatesResponse {
    pub installed: Vec<FlowRecord>,
    pub skipped_keys: Vec<String>,
}

// ─── Curated Plugin Registry & Portable Bundles ──────────────────────────────

pub const FLOW_BUNDLE_KIND: &str = "helm.flow_bundle";
pub const PROFILE_BUNDLE_KIND: &str = "helm.profile";
pub const PLUGIN_BUNDLE_KIND: &str = "helm.plugin";
pub const BUNDLE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryPluginEntry {
    pub slug: String,
    pub name: String,
    pub version: String,
    pub category: String,
    pub tags: Vec<String>,
    pub description: String,
    pub author: String,
    pub runtime: PluginRuntime,
    pub timeout_secs: u64,
    pub sample_config: serde_json::Value,
    pub script: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryPluginStatus {
    #[serde(default)]
    pub digest: String,
    #[serde(flatten)]
    pub entry: RegistryPluginEntry,
    pub installed: bool,
    pub installed_plugin_id: Option<String>,
    pub installed_enabled: Option<bool>,
    pub matches_registry_script: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRegistryPluginRequest {
    pub expected_digest: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRegistryPluginResponse {
    pub action: String,
    pub plugin: PluginRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedFlow {
    pub export_key: String,
    pub name: String,
    pub description: String,
    pub graph: FlowGraph,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowBundle {
    pub schema_version: u32,
    pub kind: String,
    pub exported_at: String,
    pub primary_flow: ExportedFlow,
    #[serde(default)]
    pub sub_flows: Vec<ExportedFlow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFlowBundleRequest {
    pub bundle: FlowBundle,
    pub name_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFlowBundleResponse {
    pub primary_flow: FlowRecord,
    pub imported_sub_flows: Vec<FlowRecord>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileBundle {
    pub schema_version: u32,
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub exported_at: String,
    pub profile: TranscodeProfile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateProfileResponse {
    pub profile: TranscodeProfile,
    pub name: Option<String>,
    pub description: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CuratedProfilePreset {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub profile: TranscodeProfile,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_limits_and_vram_dispatch_boundary() {
        let mut limits: WorkerLimits = serde_json::from_value(serde_json::json!({
            "transcodeCpu": 3, "transcodeGpu": 2, "healthCheck": 4
        })).unwrap();
        assert_eq!(limits.transcode_cpu, 3);
        assert_eq!((limits.relay_download_mbps, limits.relay_upload_mbps), (0, 0));
        let mut metrics = NodeMetrics::default();
        assert!(limits.gpu_dispatch_allowed(&metrics));
        limits.min_free_vram_mb = 1024;
        assert!(!limits.gpu_dispatch_allowed(&metrics));
        metrics.gpu_vram_total_mb = Some(4096);
        assert!(!limits.gpu_dispatch_allowed(&metrics));
        for (used, allowed) in [(5000, false), (3073, false), (3072, true), (0, true)] {
            metrics.gpu_vram_used_mb = Some(used);
            assert_eq!(limits.gpu_dispatch_allowed(&metrics), allowed);
        }
    }

    #[test]
    fn update_library_distinguishes_omitted_and_null_output_dir() {
        let omitted: UpdateLibraryRequest = serde_json::from_str(r#"{"name":"A"}"#).unwrap();
        assert_eq!(omitted.output_dir, None);

        let cleared: UpdateLibraryRequest =
            serde_json::from_str(r#"{"outputDir":null}"#).unwrap();
        assert_eq!(cleared.output_dir, Some(None));

        let set: UpdateLibraryRequest =
            serde_json::from_str(r#"{"outputDir":"/out"}"#).unwrap();
        assert_eq!(set.output_dir, Some(Some("/out".to_string())));
    }

    #[test]
    fn bilingual_policy_is_fixed_and_requires_manual_review() {
        let mut preset = TranscodeProfile::bilingual_episode();
        assert!(preset.validate().is_ok());
        assert!(preset.validate_library_policy(true, 0, None).is_ok());
        assert!(preset.validate_library_policy(false, 0, None).is_err());
        assert!(preset.validate_library_policy(true, 1, None).is_err());
        assert!(preset.validate_library_policy(true, 0, Some("flow")).is_err());
        preset.quality = 23;
        assert!(preset.validate().is_err());
    }

    #[test]
    fn transcode_profile_validates_engine_constraints() {
        let mut mkv_mp4 = TranscodeProfile::default();
        mkv_mp4.engine = MediaEngine::Mkvtoolnix;
        mkv_mp4.target_container = "mp4".into();
        assert!(mkv_mp4.validate().is_err());

        mkv_mp4.target_container = "mkv".into();
        assert!(mkv_mp4.validate().is_ok());

        let mut hb_copy = TranscodeProfile::default();
        hb_copy.engine = MediaEngine::Handbrake;
        hb_copy.target_codec = "copy".into();
        assert!(hb_copy.validate().is_err());

        let mut av1_high = TranscodeProfile::default();
        av1_high.target_codec = "av1".into();
        av1_high.quality = 55;
        assert!(av1_high.validate().is_ok());
        av1_high.quality = 64;
        assert!(av1_high.validate().is_err());

        let mut hevc_high = TranscodeProfile::default();
        hevc_high.target_codec = "hevc".into();
        hevc_high.quality = 51;
        assert!(hevc_high.validate().is_ok());
        hevc_high.quality = 52;
        assert!(hevc_high.validate().is_err());
    }

    #[test]
    fn transcode_profile_media_preservation_serde_and_validation() {
        let mut legacy_json = serde_json::to_value(TranscodeProfile::default()).unwrap();
        let fields = legacy_json.as_object_mut().unwrap();
        fields.remove("stripAttachments");
        fields.remove("durationToleranceSecs");
        let legacy: TranscodeProfile = serde_json::from_value(legacy_json).unwrap();
        assert!(!legacy.strip_attachments);
        assert_eq!(legacy.duration_tolerance_secs, None);
        assert!(legacy.validate().is_ok());

        // CamelCase serialization & deserialization round-trip
        let mut custom = TranscodeProfile::default();
        custom.strip_attachments = true;
        custom.duration_tolerance_secs = Some(1.5);
        let serialized = serde_json::to_value(&custom).unwrap();
        assert_eq!(serialized.get("stripAttachments"), Some(&serde_json::json!(true)));
        assert_eq!(serialized.get("durationToleranceSecs"), Some(&serde_json::json!(1.5)));
        let roundtrip: TranscodeProfile = serde_json::from_value(serialized).unwrap();
        assert!(roundtrip.strip_attachments);
        assert_eq!(roundtrip.duration_tolerance_secs, Some(1.5));

        // Explicit null durationToleranceSecs deserializes to None
        let mut null_json = serde_json::to_value(&custom).unwrap();
        null_json["durationToleranceSecs"] = serde_json::Value::Null;
        let parsed_null: TranscodeProfile = serde_json::from_value(null_json).unwrap();
        assert_eq!(parsed_null.duration_tolerance_secs, None);

        // Validation boundaries for duration_tolerance_secs (finite 0..=3600)
        for valid in [None, Some(0.0), Some(1.0), Some(3600.0)] {
            let mut p = TranscodeProfile::default();
            p.duration_tolerance_secs = valid;
            assert!(p.validate().is_ok(), "expected {:?} to be valid", valid);
        }
        for invalid in [
            Some(-0.001),
            Some(-1.0),
            Some(3600.001),
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(f64::NEG_INFINITY),
        ] {
            let mut p = TranscodeProfile::default();
            p.duration_tolerance_secs = invalid;
            assert!(p.validate().is_err(), "expected {:?} to fail validation", invalid);
        }
    }
}

#[cfg(test)]
mod worker_schedule_tests {
    use super::*;

    #[test]
    fn weekly_limits_preserve_inheritance_and_bypass_without_erasing_entries() {
        let mut base: WorkerLimits =
            serde_json::from_str(r#"{"transcodeCpu":2,"transcodeGpu":3,"healthCheck":1}"#).unwrap();
        assert!(base.gpu_transcode_open(2, 8));
        let mut week = vec![true; 168];
        week[0] = false;
        let hours = vec![serde_json::json!({"transcodeCpu":0,"healthCheckGpu":2}); 168];
        let patch: WorkerLimitsPatch =
            serde_json::from_value(serde_json::json!({"hourlySlots":hours,"maxGpuJobs":3}))
                .unwrap();
        patch.apply_to(&mut base);
        assert!(!base.clone().apply_hour(&week, 0));
        let mut active = base.clone();
        assert!(active.apply_hour(&week, 167));
        assert_eq!(
            (
                active.transcode_cpu,
                active.transcode_gpu,
                active.health_check,
                active.health_check_gpu
            ),
            (0, 3, 1, 2)
        );
        assert!(active.gpu_transcode_open(1, 1));
        assert!(!active.gpu_transcode_open(1, 2));
        assert!(!active.gpu_slot_open(3, 0));
        base.schedule_disabled = true;
        assert!(base.apply_hour(&week, 0));
        assert_eq!(base.transcode_cpu, 2);
        assert_eq!(base.hourly_slots.len(), 168);
    }
}
