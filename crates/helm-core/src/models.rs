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
}

impl HealthCheckMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Quick => "quick",
            Self::Thorough => "thorough",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "thorough" => Self::Thorough,
            _ => Self::Quick,
        }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeProfile {
    pub enabled: bool,
    pub engine: MediaEngine,
    pub target_codec: String,
    pub target_container: String,
    pub hw_accel: HwAccelPreference,
    pub quality: u8,
    pub preset: String,
    pub audio_mode: String,
    pub strip_subtitles: bool,
    pub skip_if_already_target_codec: bool,
    pub reject_if_larger: bool,
    pub duration_tolerance_pct: f64,
    pub extra_args: Vec<String>,
    pub handbrake_preset: Option<String>,
    pub mkv_keep_languages: Vec<String>,
}

impl Default for TranscodeProfile {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: MediaEngine::Ffmpeg,
            target_codec: "hevc".to_string(),
            target_container: "mkv".to_string(),
            hw_accel: HwAccelPreference::Auto,
            quality: 24,
            preset: "medium".to_string(),
            audio_mode: "copy".to_string(),
            strip_subtitles: false,
            skip_if_already_target_codec: true,
            reject_if_larger: true,
            duration_tolerance_pct: 5.0,
            extra_args: Vec::new(),
            handbrake_preset: Some("Fast 1080p30".to_string()),
            mkv_keep_languages: Vec::new(),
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
    pub paused: bool,
    pub staging_mode: bool,
    pub schedule: Vec<bool>,
    pub health_check_mode: HealthCheckMode,
    pub transcode_profile: TranscodeProfile,
    pub flow_id: Option<String>,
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
    pub paused: bool,
    #[serde(default = "default_true")]
    pub staging_mode: bool,
    #[serde(default = "default_schedule")]
    pub schedule: Vec<bool>,
    #[serde(default = "default_health_mode")]
    pub health_check_mode: HealthCheckMode,
    #[serde(default)]
    pub transcode_profile: TranscodeProfile,
    pub flow_id: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_scan_interval() -> u64 {
    3600
}

fn default_health_mode() -> HealthCheckMode {
    HealthCheckMode::Quick
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLibraryRequest {
    pub name: Option<String>,
    pub source_paths: Option<Vec<String>>,
    pub cache_dir: Option<String>,
    pub output_dir: Option<Option<String>>,
    pub container_filter: Option<Vec<String>>,
    pub exclude_patterns: Option<Vec<String>>,
    pub folder_watch: Option<bool>,
    pub scan_interval_secs: Option<u64>,
    pub paused: Option<bool>,
    pub staging_mode: Option<bool>,
    pub schedule: Option<Vec<bool>>,
    pub health_check_mode: Option<HealthCheckMode>,
    pub transcode_profile: Option<TranscodeProfile>,
    pub flow_id: Option<Option<String>>,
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
    pub subtitle_codecs: Vec<String>,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<i64>,
    pub probe_json: Option<serde_json::Value>,
    pub staged_cache_path: Option<String>,
    pub staged_size_bytes: Option<i64>,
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
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeCapabilities {
    pub ffmpeg_version: Option<String>,
    pub ffprobe_version: Option<String>,
    pub handbrake_version: Option<String>,
    pub mkvpropedit_version: Option<String>,
    pub mkvmerge_version: Option<String>,
    pub hw_encoders: Vec<String>,
    pub gpus: Vec<String>,
    pub cpu_cores: usize,
    pub total_memory_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerLimits {
    pub transcode_cpu: u32,
    pub transcode_gpu: u32,
    pub health_check: u32,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            transcode_cpu: 1,
            transcode_gpu: 1,
            health_check: 2,
        }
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
    pub path_mappings: Vec<PathMapping>,
    pub paused: bool,
    pub priority: i32,
    pub last_seen_at: String,
    pub metrics: NodeMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNodeRequest {
    pub name: Option<String>,
    pub worker_limits: Option<WorkerLimits>,
    pub path_mappings: Option<Vec<PathMapping>>,
    pub storage_mode: Option<StorageMode>,
    pub paused: Option<bool>,
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: i32,
    pub graph_json: serde_json::Value,
    pub is_template: bool,
    pub created_at: String,
    pub updated_at: String,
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
    pub total_size_bytes: i64,
    pub original_size_bytes: i64,
    pub space_saved_bytes: i64,
    pub active_jobs: Vec<Job>,
    pub libraries_count: i64,
    pub paused_libraries: i64,
    pub online_nodes: i64,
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
    pub file_ids: Vec<String>,
    pub action: String,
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
