use crate::ctl::library_basic;
use std::collections::{BTreeMap, HashSet};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use clap::Subcommand;
use helm_core::{
    default_container_filter, default_schedule, HealthCheckMode, Library, QueueOrder,
    StagingExpireAction, TranscodeProfile,
};
use serde_json::{json, Map, Value};

use crate::ctl::{CtlOutput, HelmCtlClient};

pub const SETTINGS_GROUPS: &[&str] = &[
    "filters",
    "scanner",
    "processing",
    "health",
    "staging",
    "schedule",
    "queue",
    "variables",
];

pub const DESCRIBE_GROUPS: &[&str] = &[
    "general",
    "paths",
    "filters",
    "scanner",
    "processing",
    "health",
    "staging",
    "schedule",
    "queue",
    "variables",
];

fn parse_cli_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!(
            "Invalid boolean '{other}' (expected true/false, yes/no, on/off, or 1/0)"
        )),
    }
}

fn parse_health_check_mode(raw: &str) -> Result<HealthCheckMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "disabled" | "none" => Ok(HealthCheckMode::Off),
        "quick" => Ok(HealthCheckMode::Quick),
        "thorough" => Ok(HealthCheckMode::Thorough),
        other => Err(format!(
            "Invalid health check mode '{other}' (expected off, quick, or thorough)"
        )),
    }
}

fn parse_processing_mode(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "profile" | "quick" | "classic" => Ok("profile".to_string()),
        "flow" => Ok("flow".to_string()),
        other => Err(format!(
            "Invalid processing mode '{other}' (expected profile or flow)"
        )),
    }
}

#[derive(Subcommand, Debug, Clone)]
pub enum LibrariesCmd {
    /// Edit the ordered plugin stack for a library.
    Plugin { #[command(subcommand)] cmd: crate::ctl::plugins::StackCmd },
    /// Inspect or update basic processing settings (encoder, container, arguments, bounds, audio policy)
    Basic {
        #[command(subcommand)]
        cmd: library_basic::LibraryBasicCmd,
    },
    /// Inspect or edit basic-mode video/audio codec rules
    Codec {
        #[command(subcommand)]
        cmd: library_basic::LibraryCodecCmd,
    },
    /// List configured libraries
    List {
        /// Include paths, scanner, processing, and filter details
        #[arg(long)]
        full: bool,
    },
    /// Inspect one library or extract specific fields
    Get {
        /// Library ID
        id: String,
        /// Optional single field name or dot path (e.g. name, cacheDir, transcodeProfile.targetCodec)
        field: Option<String>,
        /// Select multiple fields (comma-separated or repeated)
        #[arg(long, value_delimiter = ',', conflicts_with = "field")]
        keys: Vec<String>,
        /// Show all configuration fields in human output
        #[arg(long)]
        full: bool,
    },
    /// Print the configurable library option schema
    Describe {
        /// Filter options to one group (general, paths, filters, scanner, processing, health, staging, schedule, queue, variables)
        #[arg(long)]
        group: Option<String>,
    },
    /// Create a new library from source folders and cache path
    Create {
        /// Display name for the library
        name: String,
        /// Source folder path (repeat for multiple source folders)
        #[arg(long = "folder", alias = "source", required = true)]
        folders: Vec<String>,
        /// Transcode cache directory
        #[arg(long = "cache", alias = "cache-dir")]
        cache: String,
        /// Optional separate output directory
        #[arg(long = "output-folder", alias = "output-dir")]
        output_folder: Option<String>,
        /// Optional quarantine directory for corrupted files
        #[arg(long = "quarantine-dir")]
        quarantine_dir: Option<String>,
        /// Enable or disable filesystem folder watching
        #[arg(long = "watch", alias = "folder-watch", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        watch: Option<bool>,
        /// Scan library automatically on server startup
        #[arg(long = "scan-on-start", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        scan_on_start: Option<bool>,
        /// Periodic scan interval in seconds (0 disables periodic scan)
        #[arg(long = "scan-interval")]
        scan_interval: Option<u64>,
        /// Concurrent probe threads during scanning (1..=32)
        #[arg(long = "scanner-threads")]
        scanner_threads: Option<u32>,
        /// Stability intake hold delay in seconds
        #[arg(long = "intake-delay")]
        intake_delay: Option<u32>,
        /// Hold hardlinked files in intake
        #[arg(long = "skip-hardlinks", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        skip_hardlinks: Option<bool>,
        /// Enable (true) or pause (false) library processing
        #[arg(long = "processing", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool, conflicts_with = "paused")]
        processing: Option<bool>,
        /// Pause (true) or unpause (false) library processing
        #[arg(long = "paused", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        paused: Option<bool>,
        /// Allowed container extensions (comma-separated or repeated, e.g. mkv,mp4)
        #[arg(long = "containers", alias = "container-filter", value_delimiter = ',')]
        containers: Vec<String>,
        /// Exclude path substrings/patterns (repeatable)
        #[arg(long = "exclude", alias = "exclude-patterns")]
        exclude: Vec<String>,
        /// Health check mode: off, quick, or thorough
        #[arg(long = "health-check", value_parser = parse_health_check_mode)]
        health_check: Option<HealthCheckMode>,
        /// Use GPU acceleration for health checks
        #[arg(long = "health-check-gpu", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        health_check_gpu: Option<bool>,
        /// Processing mode: profile or flow
        #[arg(long = "mode", value_parser = parse_processing_mode)]
        mode: Option<String>,
        /// Flow ID to attach to this library
        #[arg(long = "flow")]
        flow: Option<String>,
        /// Require staging review before replacing source files
        #[arg(long = "staging", alias = "staging-mode", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        staging: Option<bool>,
        /// Relative library dispatch priority (-1000..=1000)
        #[arg(long = "priority", allow_hyphen_values = true)]
        priority: Option<i32>,
        /// Queue dispatch order (e.g. oldest_first, largest_first, path_asc)
        #[arg(long = "queue-order")]
        queue_order: Option<String>,
        /// Required worker node tags (comma-separated or repeated)
        #[arg(long = "node-tag", value_delimiter = ',')]
        node_tags: Vec<String>,
        /// Per-library variable in KEY=VALUE form (repeatable)
        #[arg(long = "var")]
        vars: Vec<String>,
    },
    /// Clone an existing library with independent paths (created paused)
    #[command(alias = "clone")]
    Copy {
        /// Source library ID to clone
        id: String,
        /// Display name for the new cloned library
        #[arg(long)]
        name: String,
        /// Source folder path(s) for the clone (defaults to source library paths if omitted)
        #[arg(long = "folder", alias = "source")]
        folders: Vec<String>,
        /// Cache directory for the clone (defaults to source library cache if omitted)
        #[arg(long = "cache", alias = "cache-dir")]
        cache: Option<String>,
        /// Optional output directory for the clone
        #[arg(long = "output-folder", alias = "output-dir")]
        output_folder: Option<String>,
        /// Optional quarantine directory for the clone
        #[arg(long = "quarantine-dir")]
        quarantine_dir: Option<String>,
    },
    /// Copy selected settings groups from one library to one or more destination libraries
    CopySettings {
        /// Source library ID
        id: String,
        /// Destination library IDs
        targets: Vec<String>,
        /// Additional destination library IDs (comma-separated or repeated)
        #[arg(long = "to", value_delimiter = ',')]
        to: Vec<String>,
        /// Setting groups to copy: filters, scanner, processing, health, staging, schedule, queue, variables, or all
        #[arg(long = "groups", required = true, value_delimiter = ',')]
        groups: Vec<String>,
        /// Preview diff without committing changes
        #[arg(long = "dry-run", alias = "preview")]
        dry_run: bool,
    },
    /// Change relative library processing order using library priority
    Move {
        /// Library ID to move
        id: String,
        /// Target 1-based position (1..=N), or top/first, bottom/last, up, down, or priority:<n>
        #[arg(long = "to", allow_hyphen_values = true)]
        to: String,
    },
    /// Rename a library while keeping its ID stable
    Rename {
        /// Library ID
        id: String,
        /// New display name
        name: String,
    },
    /// Partially update library configuration
    Update {
        /// Library ID
        id: String,
        /// New display name
        #[arg(long)]
        name: Option<String>,
        /// Replace source folder paths (repeat for multiple)
        #[arg(long = "folder", alias = "source")]
        folders: Vec<String>,
        /// Replace cache directory
        #[arg(long = "cache", alias = "cache-dir")]
        cache: Option<String>,
        /// Set or clear (empty string) output directory
        #[arg(long = "output-folder", alias = "output-dir")]
        output_folder: Option<String>,
        /// Set or clear (empty string) quarantine directory
        #[arg(long = "quarantine-dir")]
        quarantine_dir: Option<String>,
        /// Enable or disable filesystem folder watching
        #[arg(long = "watch", alias = "folder-watch", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        watch: Option<bool>,
        /// Enable or disable scan on startup
        #[arg(long = "scan-on-start", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        scan_on_start: Option<bool>,
        /// Periodic scan interval in seconds
        #[arg(long = "scan-interval")]
        scan_interval: Option<u64>,
        /// Scanner concurrency threads (1..=32)
        #[arg(long = "scanner-threads")]
        scanner_threads: Option<u32>,
        /// Intake hold delay in seconds
        #[arg(long = "intake-delay")]
        intake_delay: Option<u32>,
        /// Hold hardlinked files in intake
        #[arg(long = "skip-hardlinks", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        skip_hardlinks: Option<bool>,
        /// Enable (true) or pause (false) library processing
        #[arg(long = "processing", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool, conflicts_with = "paused")]
        processing: Option<bool>,
        /// Pause (true) or unpause (false) library processing
        #[arg(long = "paused", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        paused: Option<bool>,
        /// Replace allowed container extensions (comma-separated or repeated)
        #[arg(long = "containers", alias = "container-filter", value_delimiter = ',')]
        containers: Vec<String>,
        /// Replace exclude patterns (repeatable)
        #[arg(long = "exclude", alias = "exclude-patterns")]
        exclude: Vec<String>,
        /// Health check mode: off, quick, or thorough
        #[arg(long = "health-check", value_parser = parse_health_check_mode)]
        health_check: Option<HealthCheckMode>,
        /// Use GPU acceleration for health checks
        #[arg(long = "health-check-gpu", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        health_check_gpu: Option<bool>,
        /// Processing mode: profile or flow
        #[arg(long = "mode", value_parser = parse_processing_mode)]
        mode: Option<String>,
        /// Flow ID (pass empty string to detach flow)
        #[arg(long = "flow")]
        flow: Option<String>,
        /// Enable or disable staging review
        #[arg(long = "staging", alias = "staging-mode", num_args = 0..=1, default_missing_value = "true", value_parser = parse_cli_bool)]
        staging: Option<bool>,
        /// Relative library priority (-1000..=1000)
        #[arg(long = "priority", allow_hyphen_values = true)]
        priority: Option<i32>,
        /// Queue order (pass empty string or 'default' to clear)
        #[arg(long = "queue-order")]
        queue_order: Option<String>,
        /// Replace required worker node tags (comma-separated or repeated)
        #[arg(long = "node-tag", value_delimiter = ',')]
        node_tags: Vec<String>,
    },
    /// Set a single library setting by key (supports dot paths like transcodeProfile.quality or variables.FOO)
    Set {
        /// Library ID
        id: String,
        /// Setting key (camelCase, snake_case, or dot path)
        key: String,
        /// Setting value
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Allow raw/unlisted keys or bypass local schema check
        #[arg(long)]
        force: bool,
    },
    /// Delete a library definition (media files on disk are never touched)
    Delete {
        /// Library ID
        id: String,
    },
    /// Show backlog and file/health status counts for one library
    Status {
        /// Library ID
        id: String,
    },
    /// Clear indexed media records for a library while keeping its settings and files on disk
    ForgetFiles {
        /// Library ID
        id: String,
    },
    /// Trigger an immediate scan of a library by ID
    Scan {
        /// Library ID
        id: String,
        /// Force a full re-probe of unchanged files
        #[arg(long)]
        fresh: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum BackupsCmd {
    /// List stored database backups
    List {
        /// Include timestamps and detailed metadata
        #[arg(long)]
        full: bool,
    },
    /// Create a hot VACUUM INTO database backup now
    Create {
        /// Start backup in the background and return immediately so status can be polled
        #[arg(long = "background", alias = "async")]
        background: bool,
    },
    /// Show live backup/restore progress, completion, or stale state
    Status,
    /// Clear a stale or finished backup status and clean orphaned temp files
    ResetStatus,
    /// Delete one named backup or prune backups by --keep / --older-than
    Delete {
        /// Exact backup filename to delete
        #[arg(conflicts_with_all = ["keep", "older_than", "kind"])]
        name: Option<String>,
        /// Keep the newest N matching backups and delete older ones
        #[arg(long)]
        keep: Option<usize>,
        /// Delete matching backups older than this duration (e.g. 30m, 24h, 7d, 2w) or RFC3339 timestamp
        #[arg(long = "older-than")]
        older_than: Option<String>,
        /// Restrict pruning to one backup kind: manual, scheduled, or pre_restore
        #[arg(long, value_parser = ["manual", "scheduled", "pre_restore"])]
        kind: Option<String>,
        /// Preview which backups would be deleted without removing them
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConfigHistoryCmd {
    /// List saved configuration revisions (live and deleted libraries/flows)
    List {
        /// Show only deleted libraries and flows
        #[arg(long)]
        deleted: bool,
        /// Filter by entity type: library or flow
        #[arg(long = "entity-type", alias = "type", alias = "kind", value_parser = ["library", "flow"])]
        entity_type: Option<String>,
        /// Filter to one entity ID
        #[arg(long = "entity-id", alias = "id")]
        entity_id: Option<String>,
        /// Maximum revisions to return
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Include full configuration snapshots
        #[arg(long)]
        full: bool,
    },
    /// Restore a saved revision of an existing or deleted library/flow
    Restore {
        /// Entity ID (library or flow ID)
        entity_id: String,
        /// Revision number to restore
        revision: i64,
        /// Entity type: library or flow (auto-detected if omitted)
        #[arg(long = "entity-type", alias = "type", alias = "kind", value_parser = ["library", "flow"])]
        entity_type: Option<String>,
        /// Replacement name when recovering a deleted library or flow
        #[arg(long)]
        name: Option<String>,
        /// Force recovery of a deleted entity instead of live rollback
        #[arg(long)]
        deleted: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum FsCmd {
    /// List subdirectories under a server path
    List {
        /// Directory path on the Helm server
        path: Option<String>,
        /// Directory path on the Helm server (alternative flag form)
        #[arg(long = "path", conflicts_with = "path")]
        path_flag: Option<String>,
    },
}

// ─── Key & Schema Helpers ────────────────────────────────────────────────────

fn to_camel_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('_') && !trimmed.contains('-') {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut upper_next = false;
    for ch in trimmed.chars() {
        if ch == '_' || ch == '-' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn lookup_json_field<'a>(root: &'a Value, path: &str) -> Option<(String, &'a Value)> {
    let mut current = root;
    let mut canonical_parts = Vec::new();
    for (idx, part) in path.split('.').enumerate() {
        let obj = current.as_object()?;
        if let Some(val) = obj.get(part) {
            canonical_parts.push(part.to_string());
            current = val;
            continue;
        }
        // For `variables.<KEY>` preserve exact key casing; otherwise try camelCase normalization.
        if idx > 0 && canonical_parts.first().map(String::as_str) == Some("variables") {
            return None;
        }
        let camel = to_camel_key(part);
        if let Some(val) = obj.get(&camel) {
            canonical_parts.push(camel);
            current = val;
            continue;
        }
        // Case-insensitive fallback on object keys
        if let Some((k, val)) = obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(&camel)) {
            canonical_parts.push(k.clone());
            current = val;
            continue;
        }
        return None;
    }
    Some((canonical_parts.join("."), current))
}

fn format_scalar_or_json(val: &Value) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn library_schema_entries() -> Vec<Value> {
    let default_profile = TranscodeProfile::default();
    vec![
        json!({"key":"name","group":"general","type":"string","mutable":true,"cliFlag":"--name","description":"Library display name"}),
        json!({"key":"paused","group":"general","type":"boolean","mutable":true,"default":false,"cliFlag":"--paused / --processing","description":"Pause or resume worker dispatch for this library"}),
        json!({"key":"sourcePaths","group":"paths","type":"string[]","mutable":true,"cliFlag":"--folder","description":"One or more server directories scanned for media files"}),
        json!({"key":"cacheDir","group":"paths","type":"string","mutable":true,"cliFlag":"--cache","description":"Temporary transcode cache directory"}),
        json!({"key":"outputDir","group":"paths","type":"string|null","mutable":true,"default":null,"cliFlag":"--output-folder","description":"Optional separate output directory (null replaces in place)"}),
        json!({"key":"quarantineDir","group":"paths","type":"string|null","mutable":true,"default":null,"cliFlag":"--quarantine-dir","description":"Directory where corrupted files are quarantined"}),
        json!({"key":"containerFilter","group":"filters","type":"string[]","mutable":true,"default":default_container_filter(),"cliFlag":"--containers","description":"Allowed media container extensions"}),
        json!({"key":"excludePatterns","group":"filters","type":"string[]","mutable":true,"default":[],"cliFlag":"--exclude","description":"Path substrings or patterns excluded from scanning"}),
        json!({"key":"folderWatch","group":"scanner","type":"boolean","mutable":true,"default":true,"cliFlag":"--watch","description":"Watch source directories for filesystem events"}),
        json!({"key":"scanIntervalSecs","group":"scanner","type":"integer","mutable":true,"default":3600,"cliFlag":"--scan-interval","description":"Periodic rescan interval in seconds (0 disables)"}),
        json!({"key":"intakeDelaySecs","group":"scanner","type":"integer","mutable":true,"default":0,"cliFlag":"--intake-delay","description":"Stability wait window in seconds before queueing new files (0..=2592000)"}),
        json!({"key":"skipHardlinks","group":"scanner","type":"boolean","mutable":true,"default":false,"cliFlag":"--skip-hardlinks","description":"Hold hardlinked files in intake until link count drops to 1"}),
        json!({"key":"scanOnStart","group":"scanner","type":"boolean","mutable":true,"default":false,"cliFlag":"--scan-on-start","description":"Trigger an automatic scan on server startup"}),
        json!({"key":"scannerThreads","group":"scanner","type":"integer","mutable":true,"default":4,"cliFlag":"--scanner-threads","description":"Concurrent ffprobe workers during library scans (1..=32)"}),
        json!({"key":"flowId","group":"processing","type":"string|null","mutable":true,"default":null,"cliFlag":"--flow / --mode","description":"Attached Flow ID (null uses transcodeProfile)"}),
        json!({"key":"transcodeProfile","group":"processing","type":"object","mutable":true,"default":default_profile,"description":"Quick transcode profile settings (supports transcodeProfile.<field>)"}),
        json!({"key":"healthCheckMode","group":"health","type":"enum","mutable":true,"default":"quick","allowedValues":["off","quick","thorough"],"cliFlag":"--health-check","description":"Integrity check mode for discovered files"}),
        json!({"key":"healthCheckGpu","group":"health","type":"boolean","mutable":true,"default":false,"cliFlag":"--health-check-gpu","description":"Allow hardware decoding during thorough health checks"}),
        json!({"key":"stagingMode","group":"staging","type":"boolean","mutable":true,"default":true,"cliFlag":"--staging","description":"Hold completed transcodes in staging review before replacement"}),
        json!({"key":"maxStagedFiles","group":"staging","type":"integer","mutable":true,"default":0,"description":"Maximum staged outputs allowed for this library (0 = unlimited)"}),
        json!({"key":"minCacheFreeMib","group":"staging","type":"integer","mutable":true,"default":0,"description":"Minimum free cache disk space in MiB required before dispatching"}),
        json!({"key":"stagingAutoExpireHours","group":"staging","type":"integer","mutable":true,"default":0,"description":"Hours before unreviewed staged outputs auto-expire (0..=8760)"}),
        json!({"key":"stagingExpireAction","group":"staging","type":"enum","mutable":true,"default":"reject","allowedValues":["reject","approve"],"description":"Action taken when staged outputs expire"}),
        json!({"key":"autoQuarantineCorrupted","group":"staging","type":"boolean","mutable":true,"default":false,"description":"Automatically move corrupted files into quarantineDir"}),
        json!({"key":"schedule","group":"schedule","type":"boolean[168]","mutable":true,"default":default_schedule(),"description":"168-slot weekly processing schedule (7 days x 24 hours)"}),
        json!({"key":"priority","group":"queue","type":"integer","mutable":true,"default":0,"cliFlag":"--priority","description":"Relative library priority (-1000..=1000; higher runs first)"}),
        json!({"key":"queueOrder","group":"queue","type":"enum|null","mutable":true,"default":null,"allowedValues":["oldest_first","newest_first","largest_first","smallest_first","path_asc","path_desc","bitrate_desc","modified_newest"],"cliFlag":"--queue-order","description":"Per-library file dispatch ordering override"}),
        json!({"key":"requiredNodeTags","group":"queue","type":"string[]","mutable":true,"default":[],"cliFlag":"--node-tag","description":"Worker node tags required to process files from this library"}),
        json!({"key":"variables","group":"variables","type":"object","mutable":true,"default":{},"cliFlag":"--var","description":"Library-scoped key/value variables available to flows (supports variables.<KEY>)"}),
    ]
}

fn parse_string_list(raw: &str) -> Result<Vec<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<String>>(trimmed)
            .context("Expected a JSON array of strings");
    }
    Ok(trimmed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

fn parse_optional_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_duration_or_timestamp(raw: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("--older-than value cannot be empty"));
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }

    let mut total_secs: i64 = 0;
    let mut num_buf = String::new();
    let mut matched_any = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
            continue;
        }
        if num_buf.is_empty() {
            return Err(anyhow!(
                "Invalid --older-than '{raw}': use durations like 30m, 24h, 7d, 2w or an RFC3339 timestamp"
            ));
        }
        let n: i64 = num_buf
            .parse()
            .with_context(|| format!("Invalid duration number in '{raw}'"))?;
        num_buf.clear();
        let mult = match ch.to_ascii_lowercase() {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'w' => 604_800,
            _ => {
                return Err(anyhow!(
                    "Unsupported duration unit '{ch}' in '{raw}' (use s, m, h, d, or w)"
                ));
            }
        };
        total_secs = total_secs
            .checked_add(
                n.checked_mul(mult)
                    .ok_or_else(|| anyhow!("Duration overflow in '{raw}'"))?,
            )
            .ok_or_else(|| anyhow!("Duration overflow in '{raw}'"))?;
        matched_any = true;
    }
    if !num_buf.is_empty() || !matched_any {
        return Err(anyhow!(
            "Invalid --older-than '{raw}': specify a unit (s, m, h, d, w) or an RFC3339 timestamp"
        ));
    }
    Ok(now - ChronoDuration::seconds(total_secs))
}

fn parse_vars(raw: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            return Err(anyhow!("Invalid --var '{item}' (expected KEY=VALUE)"));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(anyhow!("Variable key cannot be empty in '{item}'"));
        }
        map.insert(key.to_string(), v.to_string());
    }
    Ok(map)
}

fn expand_groups(raw_groups: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for g in raw_groups {
        let norm = g.trim().to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        if norm == "all" {
            for &all_g in SETTINGS_GROUPS {
                if !out.iter().any(|x| x == all_g) {
                    out.push(all_g.to_string());
                }
            }
            continue;
        }
        if !SETTINGS_GROUPS.contains(&norm.as_str()) {
            return Err(anyhow!(
                "Unknown settings group '{g}' (expected one of: {}, all)",
                SETTINGS_GROUPS.join(", ")
            ));
        }
        if !out.iter().any(|x| x == &norm) {
            out.push(norm);
        }
    }
    if out.is_empty() {
        return Err(anyhow!(
            "Specify at least one settings group ({})",
            SETTINGS_GROUPS.join(", ")
        ));
    }
    Ok(out)
}

/// Compute priority updates needed to place `move_id` at `target_idx` (0-based) in `libraries`,
/// which are already ordered by `priority DESC, created_at ASC`.
/// Returns `Vec<(library_id, new_priority)>` containing only libraries whose priority must change.
fn plan_priority_move(
    libraries: &[Library],
    move_id: &str,
    target_idx: usize,
) -> Result<Vec<(String, i32)>> {
    let Some(cur_idx) = libraries.iter().position(|l| l.id == move_id) else {
        return Err(anyhow!("Library '{move_id}' not found"));
    };
    if libraries.len() <= 1 || cur_idx == target_idx {
        return Ok(Vec::new());
    }

    let mut desired: Vec<&Library> = libraries.iter().collect();
    let moved = desired.remove(cur_idx);
    desired.insert(target_idx, moved);

    // Fast path: adjust ONLY the moved library if a strict integer priority fits between neighbors.
    let single_candidate = if target_idx == 0 {
        let next_p = desired[1].priority;
        if next_p < 1000 {
            Some((next_p + 10).min(1000))
        } else {
            None
        }
    } else if target_idx + 1 == desired.len() {
        let prev_p = desired[target_idx - 1].priority;
        if prev_p > -1000 {
            Some((prev_p - 10).max(-1000))
        } else {
            None
        }
    } else {
        let prev_p = desired[target_idx - 1].priority;
        let next_p = desired[target_idx + 1].priority;
        if prev_p - next_p >= 2 {
            Some(next_p + (prev_p - next_p) / 2)
        } else {
            None
        }
    };

    if let Some(new_p) = single_candidate {
        if new_p != moved.priority {
            return Ok(vec![(moved.id.clone(), new_p)]);
        }
        return Ok(Vec::new());
    }

    // Fallback: rebalance priorities strictly decreasing across `desired` within -1000..=1000.
    let n = desired.len();
    if n > 2001 {
        return Err(anyhow!(
            "Cannot assign strictly unique priorities across {n} libraries (limit 2001)"
        ));
    }
    let step = (2000 / (n.saturating_sub(1).max(1)) as i32).clamp(1, 10);
    let span = step * (n as i32 - 1);
    let top = (span / 2).min(1000);
    let mut updates = Vec::new();
    for (idx, lib) in desired.iter().enumerate() {
        let target_p = (top - (idx as i32) * step).clamp(-1000, 1000);
        if lib.priority != target_p {
            updates.push((lib.id.clone(), target_p));
        }
    }
    Ok(updates)
}

// ─── Libraries Handler ───────────────────────────────────────────────────────

pub async fn execute_libraries(client: &HelmCtlClient, cmd: LibrariesCmd) -> Result<CtlOutput> {
    match cmd {
        LibrariesCmd::Plugin { cmd } => crate::ctl::plugins::stack(client, cmd).await,
        LibrariesCmd::Basic { cmd } => library_basic::run_library_basic(client, cmd).await,
        LibrariesCmd::Codec { cmd } => library_basic::run_library_codec(client, cmd).await,
        LibrariesCmd::List { full } => {
            let libs = client
                .request_json(reqwest::Method::GET, &["api", "v1", "libraries"], &[], None)
                .await?;
            let mut lines = Vec::new();
            if let Some(arr) = libs.as_array() {
                if arr.is_empty() {
                    lines.push("No libraries configured.".to_string());
                } else {
                    for l in arr {
                        let id = l.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let name = l.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let paused = l.get("paused").and_then(|v| v.as_bool()).unwrap_or(false);
                        let prio = l.get("priority").and_then(|v| v.as_i64()).unwrap_or(0);
                        lines.push(format!(
                            "{id}  {name}  (priority={prio}, {})",
                            if paused { "paused" } else { "active" }
                        ));
                        if full {
                            let sources = l
                                .get("sourcePaths")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|s| s.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                                .unwrap_or_default();
                            let cache = l.get("cacheDir").and_then(|v| v.as_str()).unwrap_or("");
                            let out = l
                                .get("outputDir")
                                .and_then(|v| v.as_str())
                                .unwrap_or("(in-place)");
                            let flow = l
                                .get("flowId")
                                .and_then(|v| v.as_str())
                                .map(|f| format!("flow:{f}"))
                                .unwrap_or_else(|| "profile".to_string());
                            let health = l
                                .get("healthCheckMode")
                                .and_then(|v| v.as_str())
                                .unwrap_or("quick");
                            let watch = l
                                .get("folderWatch")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let staging = l
                                .get("stagingMode")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            lines.push(format!(
                                "    sources=[{sources}]  cache={cache}  output={out}"
                            ));
                            lines.push(format!(
                                "    mode={flow}  health={health}  watch={watch}  staging={staging}"
                            ));
                        }
                    }
                }
            }
            Ok(CtlOutput {
                json: libs,
                human: lines.join("\n"),
            })
        }
        LibrariesCmd::Get {
            id,
            field,
            keys,
            full,
        } => {
            let lib = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "libraries", &id],
                    &[],
                    None,
                )
                .await?;
            if let Some(f) = field {
                let Some((_canon, val)) = lookup_json_field(&lib, &f) else {
                    return Err(anyhow!(
                        "Unknown library field '{f}'. Run 'libraries describe' to list fields."
                    ));
                };
                return Ok(CtlOutput {
                    json: val.clone(),
                    human: format_scalar_or_json(val),
                });
            }
            if !keys.is_empty() {
                let mut selected = Map::new();
                let mut lines = Vec::new();
                for k in &keys {
                    let trimmed = k.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Some((canon, val)) = lookup_json_field(&lib, trimmed) else {
                        return Err(anyhow!(
                            "Unknown library field '{trimmed}'. Run 'libraries describe' to list fields."
                        ));
                    };
                    lines.push(format!("{canon}: {}", format_scalar_or_json(val)));
                    selected.insert(canon, val.clone());
                }
                return Ok(CtlOutput {
                    json: Value::Object(selected),
                    human: lines.join("\n"),
                });
            }

            let mut lines = vec![
                format!(
                    "{} ({})",
                    lib["name"].as_str().unwrap_or(""),
                    lib["id"].as_str().unwrap_or(&id)
                ),
                format!(
                    "  Status   : {}  (priority={})",
                    if lib["paused"].as_bool().unwrap_or(false) {
                        "paused"
                    } else {
                        "active"
                    },
                    lib["priority"].as_i64().unwrap_or(0)
                ),
                format!(
                    "  Sources  : {}",
                    lib["sourcePaths"]
                        .as_array()
                        .map(|a| a
                            .iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(", "))
                        .unwrap_or_default()
                ),
                format!("  Cache    : {}", lib["cacheDir"].as_str().unwrap_or("")),
                format!(
                    "  Output   : {}",
                    lib["outputDir"].as_str().unwrap_or("(in-place)")
                ),
                format!(
                    "  Mode     : {}",
                    lib["flowId"]
                        .as_str()
                        .map(|f| format!("flow ({f})"))
                        .unwrap_or_else(|| "profile".to_string())
                ),
                format!(
                    "  Health   : {} (gpu={})",
                    lib["healthCheckMode"].as_str().unwrap_or("quick"),
                    lib["healthCheckGpu"].as_bool().unwrap_or(false)
                ),
                format!(
                    "  Scanner  : watch={}, scanOnStart={}, interval={}s, threads={}",
                    lib["folderWatch"].as_bool().unwrap_or(false),
                    lib["scanOnStart"].as_bool().unwrap_or(false),
                    lib["scanIntervalSecs"].as_u64().unwrap_or(0),
                    lib["scannerThreads"].as_u64().unwrap_or(4)
                ),
            ];
            if full {
                lines.push(format!(
                    "  Staging  : mode={}, maxFiles={}, minCacheFreeMiB={}, autoExpireHours={}, action={}",
                    lib["stagingMode"].as_bool().unwrap_or(false),
                    lib["maxStagedFiles"].as_u64().unwrap_or(0),
                    lib["minCacheFreeMib"].as_u64().unwrap_or(0),
                    lib["stagingAutoExpireHours"].as_u64().unwrap_or(0),
                    lib["stagingExpireAction"].as_str().unwrap_or("reject"),
                ));
                lines.push(format!(
                    "  Filters  : containers={}, exclude={}",
                    serde_json::to_string(&lib["containerFilter"]).unwrap_or_default(),
                    serde_json::to_string(&lib["excludePatterns"]).unwrap_or_default(),
                ));
                lines.push(format!(
                    "  Queue    : order={}, nodeTags={}",
                    lib["queueOrder"].as_str().unwrap_or("default"),
                    serde_json::to_string(&lib["requiredNodeTags"]).unwrap_or_default(),
                ));
                lines.push(format!(
                    "  Profile  : {}",
                    serde_json::to_string(&lib["transcodeProfile"]).unwrap_or_default()
                ));
                lines.push(format!(
                    "  Vars     : {}",
                    serde_json::to_string(&lib["variables"]).unwrap_or_default()
                ));
            }
            Ok(CtlOutput {
                json: lib,
                human: lines.join("\n"),
            })
        }
        LibrariesCmd::Describe { group } => {
            let filter = if let Some(g) = group {
                let norm = g.trim().to_ascii_lowercase();
                if !DESCRIBE_GROUPS.contains(&norm.as_str()) {
                    return Err(anyhow!(
                        "Unknown option group '{g}' (expected one of: {})",
                        DESCRIBE_GROUPS.join(", ")
                    ));
                }
                Some(norm)
            } else {
                None
            };
            let fields: Vec<Value> = library_schema_entries()
                .into_iter()
                .filter(|f| {
                    filter
                        .as_deref()
                        .map(|g| f["group"].as_str() == Some(g))
                        .unwrap_or(true)
                })
                .collect();
            let mut lines = Vec::new();
            for f in &fields {
                let key = f["key"].as_str().unwrap_or("");
                let grp = f["group"].as_str().unwrap_or("");
                let ty = f["type"].as_str().unwrap_or("");
                let desc = f["description"].as_str().unwrap_or("");
                lines.push(format!("[{grp}]  {key} ({ty})  — {desc}"));
            }
            Ok(CtlOutput {
                json: json!({
                    "groups": DESCRIBE_GROUPS,
                    "copySettingsGroups": SETTINGS_GROUPS,
                    "group": filter,
                    "fields": fields,
                }),
                human: lines.join("\n"),
            })
        }
        LibrariesCmd::Create {
            name,
            folders,
            cache,
            output_folder,
            quarantine_dir,
            watch,
            scan_on_start,
            scan_interval,
            scanner_threads,
            intake_delay,
            skip_hardlinks,
            processing,
            paused,
            containers,
            exclude,
            health_check,
            health_check_gpu,
            mode,
            flow,
            staging,
            priority,
            queue_order,
            node_tags,
            vars,
        } => {
            if let Some(p) = priority {
                if !(-1000..=1000).contains(&p) {
                    return Err(anyhow!("Priority must be between -1000 and 1000"));
                }
            }
            let flow_id = match (mode.as_deref(), flow) {
                (Some("flow"), Some(fid)) if !fid.trim().is_empty() => Some(fid.trim().to_string()),
                (Some("flow"), _) => {
                    return Err(anyhow!("--mode flow requires --flow <FLOW_ID>"));
                }
                (Some("profile"), Some(fid)) if !fid.trim().is_empty() => {
                    return Err(anyhow!("Cannot combine --mode profile with --flow"));
                }
                (Some("profile"), _) => None,
                (None, Some(fid)) => parse_optional_string(&fid),
                (None, None) => None,
                _ => None,
            };

            let mut body = Map::new();
            body.insert("name".into(), json!(name));
            body.insert("sourcePaths".into(), json!(folders));
            body.insert("cacheDir".into(), json!(cache));
            if let Some(out) = output_folder {
                body.insert("outputDir".into(), json!(parse_optional_string(&out)));
            }
            if let Some(qdir) = quarantine_dir {
                body.insert("quarantineDir".into(), json!(parse_optional_string(&qdir)));
            }
            if let Some(v) = watch {
                body.insert("folderWatch".into(), json!(v));
            }
            if let Some(v) = scan_on_start {
                body.insert("scanOnStart".into(), json!(v));
            }
            if let Some(v) = scan_interval {
                body.insert("scanIntervalSecs".into(), json!(v));
            }
            if let Some(v) = scanner_threads {
                body.insert("scannerThreads".into(), json!(v));
            }
            if let Some(v) = intake_delay {
                body.insert("intakeDelaySecs".into(), json!(v));
            }
            if let Some(v) = skip_hardlinks {
                body.insert("skipHardlinks".into(), json!(v));
            }
            if let Some(proc_enabled) = processing {
                body.insert("paused".into(), json!(!proc_enabled));
            } else if let Some(p) = paused {
                body.insert("paused".into(), json!(p));
            }
            if !containers.is_empty() {
                let cleaned: Vec<String> = containers
                    .into_iter()
                    .map(|c| c.trim().trim_start_matches('.').to_ascii_lowercase())
                    .filter(|c| !c.is_empty())
                    .collect();
                body.insert("containerFilter".into(), json!(cleaned));
            }
            if !exclude.is_empty() {
                body.insert("excludePatterns".into(), json!(exclude));
            }
            if let Some(hc) = health_check {
                body.insert("healthCheckMode".into(), json!(hc));
            }
            if let Some(gpu) = health_check_gpu {
                body.insert("healthCheckGpu".into(), json!(gpu));
            }
            if let Some(fid) = flow_id {
                body.insert("flowId".into(), json!(fid));
            }
            if let Some(s) = staging {
                body.insert("stagingMode".into(), json!(s));
            }
            if let Some(p) = priority {
                body.insert("priority".into(), json!(p));
            }
            if let Some(qo) = queue_order {
                if qo.trim().is_empty() || qo.trim().eq_ignore_ascii_case("default") {
                    body.insert("queueOrder".into(), Value::Null);
                } else {
                    let parsed = QueueOrder::from_str_strict(&qo).map_err(|e| anyhow!(e))?;
                    body.insert("queueOrder".into(), json!(parsed));
                }
            }
            if !node_tags.is_empty() {
                body.insert("requiredNodeTags".into(), json!(node_tags));
            }
            if !vars.is_empty() {
                body.insert("variables".into(), json!(parse_vars(&vars)?));
            }

            let created = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "libraries"],
                    &[],
                    Some(Value::Object(body)),
                )
                .await?;
            let human = format!(
                "Created library {} ({})",
                created["id"].as_str().unwrap_or(""),
                created["name"].as_str().unwrap_or("")
            );
            Ok(CtlOutput {
                json: created,
                human,
            })
        }
        LibrariesCmd::Copy {
            id,
            name,
            folders,
            cache,
            output_folder,
            quarantine_dir,
        } => {
            // If folders or cache were omitted, inherit from the source library so both explicit
            // path overrides and quick clones work cleanly against CloneRequest.
            let (source_paths, cache_dir, inherited_out, inherited_quarantine) =
                if folders.is_empty() || cache.is_none() {
                    let src = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "libraries", &id],
                            &[],
                            None,
                        )
                        .await?;
                    let src_lib: Library =
                        serde_json::from_value(src).context("Failed to decode source library")?;
                    (
                        if folders.is_empty() {
                            src_lib.source_paths
                        } else {
                            folders
                        },
                        cache.unwrap_or(src_lib.cache_dir),
                        src_lib.output_dir,
                        src_lib.quarantine_dir,
                    )
                } else {
                    (folders, cache.unwrap(), None, None)
                };

            let mut body = Map::new();
            body.insert("name".into(), json!(name));
            body.insert("sourcePaths".into(), json!(source_paths));
            body.insert("cacheDir".into(), json!(cache_dir));
            let final_out = match output_folder {
                Some(raw) => parse_optional_string(&raw),
                None => inherited_out,
            };
            if let Some(out) = final_out {
                body.insert("outputDir".into(), json!(out));
            }
            let final_q = match quarantine_dir {
                Some(raw) => parse_optional_string(&raw),
                None => inherited_quarantine,
            };
            if let Some(q) = final_q {
                body.insert("quarantineDir".into(), json!(q));
            }

            let cloned = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "libraries", &id, "clone"],
                    &[],
                    Some(Value::Object(body)),
                )
                .await?;
            let human = format!(
                "Cloned library {id} -> {} ({}, paused)",
                cloned["id"].as_str().unwrap_or(""),
                cloned["name"].as_str().unwrap_or("")
            );
            Ok(CtlOutput {
                json: cloned,
                human,
            })
        }
        LibrariesCmd::CopySettings {
            id,
            targets,
            to,
            groups,
            dry_run,
        } => {
            let mut target_ids = Vec::new();
            for t in targets.into_iter().chain(to.into_iter()) {
                let trimmed = t.trim();
                if !trimmed.is_empty() && !target_ids.iter().any(|x| x == trimmed) {
                    target_ids.push(trimmed.to_string());
                }
            }
            if target_ids.is_empty() {
                return Err(anyhow!(
                    "Specify at least one destination library ID (positional or --to)"
                ));
            }
            let expanded_groups = expand_groups(&groups)?;
            let preview = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "libraries", &id, "copy-settings"],
                    &[],
                    Some(json!({
                        "targetIds": target_ids,
                        "groups": expanded_groups,
                    })),
                )
                .await?;

            if dry_run {
                let mut lines = vec![format!(
                    "Preview copy-settings from {id} (groups: {}):",
                    expanded_groups.join(", ")
                )];
                if let Some(changes) = preview.get("changes").and_then(|v| v.as_array()) {
                    for ch in changes {
                        let tid = ch["id"].as_str().unwrap_or("");
                        let tname = ch["name"].as_str().unwrap_or("");
                        let field_count = ch["fields"].as_array().map(|a| a.len()).unwrap_or(0);
                        lines.push(format!("  {tid}  {tname}  ({field_count} field change(s))"));
                    }
                }
                return Ok(CtlOutput {
                    json: preview,
                    human: lines.join("\n"),
                });
            }

            let token = preview
                .get("previewToken")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Server preview response did not include previewToken"))?;

            let committed = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "libraries", &id, "copy-settings"],
                    &[],
                    Some(json!({
                        "targetIds": target_ids,
                        "groups": expanded_groups,
                        "previewToken": token,
                    })),
                )
                .await?;
            let updated = committed
                .get("updated")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            Ok(CtlOutput {
                json: committed,
                human: format!(
                    "Copied {} from {id} to {updated} destination library(ies)",
                    expanded_groups.join(", ")
                ),
            })
        }
        LibrariesCmd::Move { id, to } => {
            let raw_libs = client
                .request_json(reqwest::Method::GET, &["api", "v1", "libraries"], &[], None)
                .await?;
            let libs: Vec<Library> =
                serde_json::from_value(raw_libs).context("Failed to decode library list")?;
            let Some(cur_idx) = libs.iter().position(|l| l.id == id) else {
                return Err(anyhow!("Library '{id}' not found"));
            };

            let target_trimmed = to.trim();
            if let Some(raw_prio) = target_trimmed
                .strip_prefix("priority:")
                .or_else(|| target_trimmed.strip_prefix("prio:"))
            {
                let prio: i32 = raw_prio
                    .trim()
                    .parse()
                    .with_context(|| format!("Invalid priority value '{raw_prio}'"))?;
                if !(-1000..=1000).contains(&prio) {
                    return Err(anyhow!("Priority must be between -1000 and 1000"));
                }
                client
                    .request_json(
                        reqwest::Method::PATCH,
                        &["api", "v1", "libraries", &id],
                        &[],
                        Some(json!({ "priority": prio })),
                    )
                    .await?;
            } else {
                let len = libs.len();
                let target_idx = match target_trimmed.to_ascii_lowercase().as_str() {
                    "top" | "first" => 0,
                    "bottom" | "last" => len.saturating_sub(1),
                    "up" => cur_idx.saturating_sub(1),
                    "down" => (cur_idx + 1).min(len.saturating_sub(1)),
                    other => {
                        let pos: usize = other.parse().map_err(|_| {
                            anyhow!(
                                "Invalid --to '{to}': expected 1..={len}, top/first, bottom/last, up, down, or priority:<n>"
                            )
                        })?;
                        if pos == 0 || pos > len {
                            return Err(anyhow!(
                                "Position must be between 1 and {len} (1 = highest processing priority)"
                            ));
                        }
                        pos - 1
                    }
                };
                let updates = plan_priority_move(&libs, &id, target_idx)?;
                if !updates.is_empty() {
                    let expected = libs
                        .iter()
                        .map(|lib| (&lib.id, &lib.updated_at))
                        .collect::<Vec<_>>();
                    client
                        .request_json(
                            reqwest::Method::PATCH,
                            &["api", "v1", "libraries", "priorities"],
                            &[],
                            Some(json!({"expected":expected,"changes":updates})),
                        )
                        .await?;
                }
            }

            let after_raw = client
                .request_json(reqwest::Method::GET, &["api", "v1", "libraries"], &[], None)
                .await?;
            let after: Vec<Library> =
                serde_json::from_value(after_raw).context("Failed to decode updated libraries")?;
            let new_idx = after
                .iter()
                .position(|l| l.id == id)
                .ok_or_else(|| anyhow!("Moved library '{id}' no longer present"))?;
            let moved_lib = &after[new_idx];
            let order: Vec<Value> = after
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    json!({
                        "position": i + 1,
                        "id": l.id,
                        "name": l.name,
                        "priority": l.priority,
                    })
                })
                .collect();
            let mut lines = vec![format!(
                "Moved library {} ({}) to position {} (priority={})",
                moved_lib.id,
                moved_lib.name,
                new_idx + 1,
                moved_lib.priority
            )];
            for (i, l) in after.iter().enumerate() {
                lines.push(format!(
                    "  #{:<2}  {}  {}  (priority={})",
                    i + 1,
                    l.id,
                    l.name,
                    l.priority
                ));
            }
            Ok(CtlOutput {
                json: json!({
                    "id": moved_lib.id,
                    "name": moved_lib.name,
                    "position": new_idx + 1,
                    "priority": moved_lib.priority,
                    "order": order,
                }),
                human: lines.join("\n"),
            })
        }
        LibrariesCmd::Rename { id, name } => {
            if name.trim().is_empty() {
                return Err(anyhow!("New library name cannot be empty"));
            }
            let updated = client
                .request_json(
                    reqwest::Method::PATCH,
                    &["api", "v1", "libraries", &id],
                    &[],
                    Some(json!({ "name": name.trim() })),
                )
                .await?;
            let human = format!(
                "Renamed library {id} to '{}'",
                updated["name"].as_str().unwrap_or(name.trim())
            );
            Ok(CtlOutput {
                json: updated,
                human,
            })
        }
        LibrariesCmd::Update {
            id,
            name,
            folders,
            cache,
            output_folder,
            quarantine_dir,
            watch,
            scan_on_start,
            scan_interval,
            scanner_threads,
            intake_delay,
            skip_hardlinks,
            processing,
            paused,
            containers,
            exclude,
            health_check,
            health_check_gpu,
            mode,
            flow,
            staging,
            priority,
            queue_order,
            node_tags,
        } => {
            if let Some(p) = priority {
                if !(-1000..=1000).contains(&p) {
                    return Err(anyhow!("Priority must be between -1000 and 1000"));
                }
            }
            let mut body = Map::new();
            if let Some(n) = name {
                body.insert("name".into(), json!(n));
            }
            if !folders.is_empty() {
                body.insert("sourcePaths".into(), json!(folders));
            }
            if let Some(c) = cache {
                body.insert("cacheDir".into(), json!(c));
            }
            if let Some(out) = output_folder {
                body.insert("outputDir".into(), json!(parse_optional_string(&out)));
            }
            if let Some(q) = quarantine_dir {
                body.insert("quarantineDir".into(), json!(parse_optional_string(&q)));
            }
            if let Some(v) = watch {
                body.insert("folderWatch".into(), json!(v));
            }
            if let Some(v) = scan_on_start {
                body.insert("scanOnStart".into(), json!(v));
            }
            if let Some(v) = scan_interval {
                body.insert("scanIntervalSecs".into(), json!(v));
            }
            if let Some(v) = scanner_threads {
                body.insert("scannerThreads".into(), json!(v));
            }
            if let Some(v) = intake_delay {
                body.insert("intakeDelaySecs".into(), json!(v));
            }
            if let Some(v) = skip_hardlinks {
                body.insert("skipHardlinks".into(), json!(v));
            }
            if let Some(proc_enabled) = processing {
                body.insert("paused".into(), json!(!proc_enabled));
            } else if let Some(p) = paused {
                body.insert("paused".into(), json!(p));
            }
            if !containers.is_empty() {
                let cleaned: Vec<String> = containers
                    .into_iter()
                    .map(|c| c.trim().trim_start_matches('.').to_ascii_lowercase())
                    .filter(|c| !c.is_empty())
                    .collect();
                body.insert("containerFilter".into(), json!(cleaned));
            }
            if !exclude.is_empty() {
                body.insert("excludePatterns".into(), json!(exclude));
            }
            if let Some(hc) = health_check {
                body.insert("healthCheckMode".into(), json!(hc));
            }
            if let Some(gpu) = health_check_gpu {
                body.insert("healthCheckGpu".into(), json!(gpu));
            }
            match (mode.as_deref(), flow) {
                (Some("profile"), Some(fid)) if !fid.trim().is_empty() => {
                    return Err(anyhow!("Cannot combine --mode profile with --flow"));
                }
                (Some("profile"), _) => {
                    body.insert("flowId".into(), Value::Null);
                    let current = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "libraries", &id],
                            &[],
                            None,
                        )
                        .await?;
                    if let Some(mut profile) = current.get("transcodeProfile").cloned() {
                        if let Some(obj) = profile.as_object_mut() {
                            obj.insert("enabled".into(), json!(true));
                        }
                        body.insert("transcodeProfile".into(), profile);
                    }
                }
                (Some("flow"), Some(fid)) if !fid.trim().is_empty() => {
                    body.insert("flowId".into(), json!(fid.trim()));
                }
                (Some("flow"), _) => {
                    let current = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "libraries", &id],
                            &[],
                            None,
                        )
                        .await?;
                    if current
                        .get("flowId")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().is_empty())
                        .unwrap_or(true)
                    {
                        return Err(anyhow!(
                            "--mode flow requires --flow <FLOW_ID> when library has no flow attached"
                        ));
                    }
                }
                (None, Some(fid)) => {
                    body.insert("flowId".into(), json!(parse_optional_string(&fid)));
                }
                _ => {}
            }
            if let Some(s) = staging {
                body.insert("stagingMode".into(), json!(s));
            }
            if let Some(p) = priority {
                body.insert("priority".into(), json!(p));
            }
            if let Some(qo) = queue_order {
                if qo.trim().is_empty() || qo.trim().eq_ignore_ascii_case("default") {
                    body.insert("queueOrder".into(), Value::Null);
                } else {
                    let parsed = QueueOrder::from_str_strict(&qo).map_err(|e| anyhow!(e))?;
                    body.insert("queueOrder".into(), json!(parsed));
                }
            }
            if !node_tags.is_empty() {
                body.insert("requiredNodeTags".into(), json!(node_tags));
            }

            if body.is_empty() {
                return Err(anyhow!("Specify at least one setting flag to update"));
            }

            let updated = client
                .request_json(
                    reqwest::Method::PATCH,
                    &["api", "v1", "libraries", &id],
                    &[],
                    Some(Value::Object(body)),
                )
                .await?;
            let human = format!(
                "Updated library {id} ({})",
                updated["name"].as_str().unwrap_or("")
            );
            Ok(CtlOutput {
                json: updated,
                human,
            })
        }
        LibrariesCmd::Set {
            id,
            key,
            value,
            force,
        } => {
            let patch = build_single_key_patch(client, &id, &key, &value, force).await?;
            let updated = client
                .request_json(
                    reqwest::Method::PATCH,
                    &["api", "v1", "libraries", &id],
                    &[],
                    Some(patch),
                )
                .await?;
            Ok(CtlOutput {
                json: updated,
                human: format!("Updated setting '{key}' on library {id}"),
            })
        }
        LibrariesCmd::Delete { id } => {
            let res = client
                .request_json(
                    reqwest::Method::DELETE,
                    &["api", "v1", "libraries", &id],
                    &[],
                    None,
                )
                .await?;
            Ok(CtlOutput {
                json: res,
                human: format!(
                    "Deleted library {id} (source media files on disk were not modified)"
                ),
            })
        }
        LibrariesCmd::Status { id } => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "libraries", &id, "status"],
                    &[],
                    None,
                )
                .await?;
            let name = res["name"].as_str().unwrap_or("");
            let paused = res["paused"].as_bool().unwrap_or(false);
            let prio = res["priority"].as_i64().unwrap_or(0);
            let lines = vec![
                format!(
                    "Library {name} ({id}) — {} (priority={prio})",
                    if paused { "paused" } else { "active" }
                ),
                format!(
                    "  Files   : {} total · {} queued transcode · {} processing · {} staged · {} completed · {} skipped · {} error · {} hold ({} intake)",
                    res["totalFiles"],
                    res["queuedTranscode"],
                    res["processing"],
                    res["staged"],
                    res["completed"],
                    res["skipped"],
                    res["transcodeErrors"],
                    res["hold"],
                    res["intakeHeld"],
                ),
                format!(
                    "  Health  : {} unscanned · {} queued · {} healthy · {} corrupted · {} errors · {} quarantined",
                    res["healthUnscanned"],
                    res["healthQueued"],
                    res["healthy"],
                    res["healthCorrupted"],
                    res["healthErrors"],
                    res["quarantined"],
                ),
                format!(
                    "  Jobs    : {} active  |  Size: {} B (original {} B, net saved {} B)",
                    res["activeJobs"],
                    res["totalSizeBytes"],
                    res["originalSizeBytes"],
                    res["spaceSavedBytes"],
                ),
            ];
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        LibrariesCmd::ForgetFiles { id } => {
            let res = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "libraries", &id, "forget-files"],
                    &[],
                    None,
                )
                .await?;
            let count = res
                .get("removed")
                .or_else(|| res.get("deleted"))
                .or_else(|| res.get("forgotten"))
                .or_else(|| res.get("cleared"))
                .or_else(|| res.get("count"))
                .and_then(|v| v.as_u64());
            let human = match count {
                Some(n) => format!(
                    "Cleared library index for {id} ({n} record(s) removed; library settings and files on disk preserved)"
                ),
                None => format!(
                    "Cleared library index for {id} (library settings and files on disk preserved)"
                ),
            };
            Ok(CtlOutput { json: res, human })
        }
        LibrariesCmd::Scan { id, fresh } => {
            let res = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "libraries", &id, "scan"],
                    &[],
                    Some(json!({ "fresh": fresh })),
                )
                .await?;
            let added = res.get("added").and_then(|v| v.as_u64()).unwrap_or(0);
            let updated = res.get("updated").and_then(|v| v.as_u64()).unwrap_or(0);
            let removed = res.get("removed").and_then(|v| v.as_u64()).unwrap_or(0);
            Ok(CtlOutput {
                json: res,
                human: format!(
                    "Scan complete for {id}: +{added} added, ~{updated} updated, -{removed} removed"
                ),
            })
        }
    }
}

async fn build_single_key_patch(
    client: &HelmCtlClient,
    id: &str,
    raw_key: &str,
    raw_value: &str,
    force: bool,
) -> Result<Value> {
    let trimmed_key = raw_key.trim();
    if trimmed_key.is_empty() {
        return Err(anyhow!("Setting key cannot be empty"));
    }

    // Nested variables.<KEY>
    if let Some(var_name) = trimmed_key.strip_prefix("variables.") {
        if var_name.trim().is_empty() {
            return Err(anyhow!("Variable name cannot be empty in '{trimmed_key}'"));
        }
        let current = client
            .request_json(
                reqwest::Method::GET,
                &["api", "v1", "libraries", id],
                &[],
                None,
            )
            .await?;
        let mut vars: BTreeMap<String, String> =
            serde_json::from_value(current["variables"].clone()).unwrap_or_default();
        if raw_value.trim().eq_ignore_ascii_case("null") {
            vars.remove(var_name);
        } else {
            vars.insert(var_name.to_string(), raw_value.to_string());
        }
        return Ok(json!({ "variables": vars }));
    }

    // Nested transcodeProfile.<field>
    if let Some(sub) = trimmed_key
        .strip_prefix("transcodeProfile.")
        .or_else(|| trimmed_key.strip_prefix("transcode_profile."))
    {
        let sub_key = to_camel_key(sub);
        let current = client
            .request_json(
                reqwest::Method::GET,
                &["api", "v1", "libraries", id],
                &[],
                None,
            )
            .await?;
        let mut profile = current
            .get("transcodeProfile")
            .cloned()
            .ok_or_else(|| anyhow!("Library response missing transcodeProfile"))?;
        let obj = profile
            .as_object_mut()
            .ok_or_else(|| anyhow!("transcodeProfile is not an object"))?;
        let parsed_val = match sub_key.as_str() {
            "enabled"
            | "stripSubtitles"
            | "stripAttachments"
            | "skipIfAlreadyTargetCodec"
            | "rejectIfLarger" => json!(parse_cli_bool(raw_value).map_err(|e| anyhow!(e))?),
            "quality" => {
                let q: u8 = raw_value
                    .trim()
                    .parse()
                    .with_context(|| format!("Invalid u8 value '{raw_value}' for {trimmed_key}"))?;
                json!(q)
            }
            "durationTolerancePct" => {
                let f: f64 = raw_value
                    .trim()
                    .parse()
                    .with_context(|| format!("Invalid float '{raw_value}' for {trimmed_key}"))?;
                json!(f)
            }
            "durationToleranceSecs" => {
                if raw_value.trim().is_empty() || raw_value.trim().eq_ignore_ascii_case("null") {
                    Value::Null
                } else {
                    let f: f64 = raw_value.trim().parse().with_context(|| {
                        format!("Invalid float '{raw_value}' for {trimmed_key}")
                    })?;
                    json!(f)
                }
            }
            "extraArgs" | "mkvKeepLanguages" => json!(parse_string_list(raw_value)?),
            "handbrakePreset" => json!(parse_optional_string(raw_value)),
            "engine" | "targetCodec" | "targetContainer" | "hwAccel" | "preset" | "audioMode" => {
                json!(raw_value.trim())
            }
            other if force => {
                let v = serde_json::from_str::<Value>(raw_value)
                    .unwrap_or_else(|_| Value::String(raw_value.to_string()));
                obj.insert(other.to_string(), v);
                return Ok(json!({ "transcodeProfile": profile }));
            }
            other => {
                return Err(anyhow!(
                    "Unknown transcodeProfile field '{other}'. Pass --force to send a raw value."
                ));
            }
        };
        obj.insert(sub_key, parsed_val);
        return Ok(json!({ "transcodeProfile": profile }));
    }

    let key = to_camel_key(trimmed_key);
    let mut patch = Map::new();
    match key.as_str() {
        "name" | "cacheDir" => {
            patch.insert(key, json!(raw_value.trim()));
        }
        "outputDir" | "quarantineDir" | "flowId" => {
            patch.insert(key, json!(parse_optional_string(raw_value)));
        }
        "sourcePaths" | "containerFilter" | "excludePatterns" | "requiredNodeTags" => {
            patch.insert(key, json!(parse_string_list(raw_value)?));
        }
        "folderWatch"
        | "skipHardlinks"
        | "scanOnStart"
        | "paused"
        | "stagingMode"
        | "autoQuarantineCorrupted"
        | "healthCheckGpu" => {
            patch.insert(
                key,
                json!(parse_cli_bool(raw_value).map_err(|e| anyhow!(e))?),
            );
        }
        "processing" => {
            let enabled = parse_cli_bool(raw_value).map_err(|e| anyhow!(e))?;
            patch.insert("paused".into(), json!(!enabled));
        }
        "scanIntervalSecs" => {
            let v: u64 = raw_value
                .trim()
                .parse()
                .with_context(|| format!("Invalid integer '{raw_value}' for scanIntervalSecs"))?;
            patch.insert(key, json!(v));
        }
        "intakeDelaySecs"
        | "scannerThreads"
        | "maxStagedFiles"
        | "minCacheFreeMib"
        | "stagingAutoExpireHours" => {
            let v: u32 = raw_value
                .trim()
                .parse()
                .with_context(|| format!("Invalid integer '{raw_value}' for {key}"))?;
            patch.insert(key, json!(v));
        }
        "priority" => {
            let v: i32 = raw_value
                .trim()
                .parse()
                .with_context(|| format!("Invalid integer '{raw_value}' for priority"))?;
            patch.insert(key, json!(v));
        }
        "healthCheckMode" => {
            let m = parse_health_check_mode(raw_value).map_err(|e| anyhow!(e))?;
            patch.insert(key, json!(m));
        }
        "stagingExpireAction" => {
            let action = match raw_value.trim().to_ascii_lowercase().as_str() {
                "reject" => StagingExpireAction::Reject,
                "approve" => StagingExpireAction::Approve,
                other => {
                    return Err(anyhow!(
                        "Invalid stagingExpireAction '{other}' (expected reject or approve)"
                    ));
                }
            };
            patch.insert(key, json!(action));
        }
        "queueOrder" => {
            let trimmed = raw_value.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("null")
                || trimmed.eq_ignore_ascii_case("default")
            {
                patch.insert(key, Value::Null);
            } else {
                let order = QueueOrder::from_str_strict(trimmed).map_err(|e| anyhow!(e))?;
                patch.insert(key, json!(order));
            }
        }
        "schedule" => {
            let sched: Vec<bool> = match raw_value.trim().to_ascii_lowercase().as_str() {
                "all" | "always" => vec![true; 168],
                "none" | "never" => vec![false; 168],
                _ => serde_json::from_str(raw_value)
                    .context("schedule must be 'all', 'none', or a JSON array of 168 booleans")?,
            };
            if sched.len() != 168 {
                return Err(anyhow!(
                    "schedule must contain exactly 168 booleans (got {})",
                    sched.len()
                ));
            }
            patch.insert(key, json!(sched));
        }
        "variables" => {
            let map: BTreeMap<String, String> = serde_json::from_str(raw_value)
                .context("variables must be a JSON object of string key/value pairs")?;
            patch.insert(key, json!(map));
        }
        "transcodeProfile" => {
            let profile: TranscodeProfile = serde_json::from_str(raw_value)
                .context("transcodeProfile must be a valid JSON TranscodeProfile object")?;
            patch.insert(key, json!(profile));
        }
        _ if force => {
            let parsed = serde_json::from_str::<Value>(raw_value)
                .unwrap_or_else(|_| Value::String(raw_value.to_string()));
            patch.insert(key, parsed);
        }
        _ => {
            return Err(anyhow!(
                "Unknown library setting '{raw_key}'. Run 'libraries describe' to see valid keys (or pass --force)."
            ));
        }
    }
    Ok(Value::Object(patch))
}

// ─── Backups Handler ─────────────────────────────────────────────────────────

pub async fn execute_backups(client: &HelmCtlClient, cmd: BackupsCmd) -> Result<CtlOutput> {
    match cmd {
        BackupsCmd::List { full } => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "backups"],
                    &[],
                    None,
                )
                .await?;
            let mut lines = Vec::new();
            if let Some(arr) = res.as_array() {
                if arr.is_empty() {
                    lines.push("No backups found.".to_string());
                } else {
                    for b in arr {
                        let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let sz = b.get("sizeBytes").and_then(|v| v.as_u64()).unwrap_or(0);
                        let kind = b.get("kind").and_then(|v| v.as_str()).unwrap_or("manual");
                        if full {
                            let created =
                                b.get("createdAt").and_then(|v| v.as_str()).unwrap_or("-");
                            lines.push(format!("{name}  [{kind}]  {sz} bytes  {created}"));
                        } else {
                            lines.push(format!("{name}  [{kind}]  {sz} bytes"));
                        }
                    }
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        BackupsCmd::Create { background } => {
            let query = if background {
                vec![("async", "true".to_string())]
            } else {
                Vec::new()
            };
            let res = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "system", "backup"],
                    &query,
                    None,
                )
                .await?;
            let name = res
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("backup")
                .to_string();
            let human = if background {
                format!("Started hot database backup in background: {name}")
            } else {
                format!("Created hot database backup: {name}")
            };
            Ok(CtlOutput { json: res, human })
        }
        BackupsCmd::Status => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "backups", "status"],
                    &[],
                    None,
                )
                .await?;
            let state_str = res["state"].as_str().unwrap_or("idle");
            let in_progress = res["inProgress"].as_bool().unwrap_or(false);
            let stale = res["stale"].as_bool().unwrap_or(false);
            let pct = res["progressPct"].as_f64().unwrap_or(0.0);
            let count = res["backupCount"].as_u64().unwrap_or(0);
            let mut lines = vec![format!(
                "Backup Status: {state_str} (inProgress={in_progress}, stale={stale}, progress={pct:.1}%, storedBackups={count})"
            )];
            if let Some(name) = res.get("backupName").and_then(|v| v.as_str()) {
                let kind = res.get("kind").and_then(|v| v.as_str()).unwrap_or("-");
                let stage = res.get("stage").and_then(|v| v.as_str()).unwrap_or("-");
                lines.push(format!("  Snapshot : {name} [{kind}]  stage={stage}"));
            }
            if let (Some(written), Some(est)) = (
                res.get("bytesWritten").and_then(|v| v.as_u64()),
                res.get("estimatedTotalBytes").and_then(|v| v.as_u64()),
            ) {
                lines.push(format!("  Bytes    : {written} / {est}"));
            }
            if let Some(reason) = res.get("staleReason").and_then(|v| v.as_str()) {
                lines.push(format!("  Stale    : {reason}"));
            }
            if let Some(orphans) = res.get("orphanedTempFiles").and_then(|v| v.as_array()) {
                if !orphans.is_empty() {
                    let names: Vec<&str> = orphans.iter().filter_map(|v| v.as_str()).collect();
                    lines.push(format!("  Orphans  : {}", names.join(", ")));
                }
            }
            if let Some(err) = res.get("error").and_then(|v| v.as_str()) {
                lines.push(format!("  Error    : {err}"));
            }
            if let Some(last) = res.get("lastCompletedName").and_then(|v| v.as_str()) {
                let at = res
                    .get("lastCompletedAt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-");
                lines.push(format!("  Last OK  : {last} ({at})"));
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        BackupsCmd::ResetStatus => {
            let res = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "system", "backups", "reset-status"],
                    &[],
                    None,
                )
                .await?;
            let human = format!(
                "Reset backup status (previousState={}, cleanedTempFiles={})",
                res["previousState"].as_str().unwrap_or("unknown"),
                res["cleanedTempFiles"]
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0)
            );
            Ok(CtlOutput { json: res, human })
        }
        BackupsCmd::Delete {
            name,
            keep,
            older_than,
            kind,
            dry_run,
        } => {
            if let Some(target_name) = name {
                if dry_run {
                    return Ok(CtlOutput {
                        json: json!({
                            "dryRun": true,
                            "wouldDelete": [target_name],
                        }),
                        human: format!("Would delete backup {target_name}"),
                    });
                }
                let res = client
                    .request_json(
                        reqwest::Method::DELETE,
                        &["api", "v1", "system", "backups", &target_name],
                        &[],
                        None,
                    )
                    .await?;
                return Ok(CtlOutput {
                    json: json!({
                        "deleted": [target_name],
                        "deletedCount": 1,
                        "response": res,
                    }),
                    human: format!("Deleted backup {target_name}"),
                });
            }

            if keep.is_none() && older_than.is_none() {
                return Err(anyhow!(
                    "Provide a backup <NAME>, or --keep <N>, or --older-than <DURATION>"
                ));
            }
            let cutoff = match older_than.as_deref() {
                Some(raw) => Some(parse_duration_or_timestamp(raw, Utc::now())?),
                None => None,
            };

            let all = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "backups"],
                    &[],
                    None,
                )
                .await?;
            let records = all.as_array().ok_or_else(|| {
                anyhow!("Unexpected non-array response from /api/v1/system/backups")
            })?;

            let mut candidates: Vec<&Value> = records
                .iter()
                .filter(|b| {
                    kind.as_deref()
                        .map(|k| b.get("kind").and_then(|v| v.as_str()).unwrap_or("manual") == k)
                        .unwrap_or(true)
                })
                .collect();
            // Ensure newest-first order
            candidates.sort_by(|a, b| {
                let ta = a.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");
                let tb = b.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");
                let na = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let nb = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
                tb.cmp(ta).then_with(|| nb.cmp(na))
            });

            let protect_newest = keep.unwrap_or(0);
            let mut to_delete: Vec<String> = Vec::new();
            let mut kept: Vec<String> = Vec::new();
            for (idx, b) in candidates.iter().enumerate() {
                let bname = b
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if bname.is_empty() {
                    continue;
                }
                if idx < protect_newest {
                    kept.push(bname);
                    continue;
                }
                let matches_age = match cutoff {
                    Some(limit_dt) => b
                        .get("createdAt")
                        .and_then(|v| v.as_str())
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc) < limit_dt)
                        .unwrap_or(false),
                    None => true,
                };
                if matches_age {
                    to_delete.push(bname);
                } else {
                    kept.push(bname);
                }
            }

            if dry_run {
                let mut lines = vec![format!(
                    "Dry run: would delete {} backup(s), keeping {}",
                    to_delete.len(),
                    kept.len()
                )];
                for n in &to_delete {
                    lines.push(format!("  - {n}"));
                }
                return Ok(CtlOutput {
                    json: json!({
                        "dryRun": true,
                        "wouldDelete": to_delete,
                        "kept": kept,
                    }),
                    human: lines.join("\n"),
                });
            }

            let mut deleted = Vec::new();
            for bname in &to_delete {
                client
                    .request_json(
                        reqwest::Method::DELETE,
                        &["api", "v1", "system", "backups", bname],
                        &[],
                        None,
                    )
                    .await
                    .with_context(|| format!("Failed to delete backup '{bname}'"))?;
                deleted.push(bname.clone());
            }

            let mut lines = vec![format!(
                "Deleted {} backup(s) ({} kept)",
                deleted.len(),
                kept.len()
            )];
            for n in &deleted {
                lines.push(format!("  - {n}"));
            }
            Ok(CtlOutput {
                json: json!({
                    "deleted": deleted,
                    "deletedCount": to_delete.len(),
                    "keptCount": kept.len(),
                    "kept": kept,
                }),
                human: lines.join("\n"),
            })
        }
    }
}

// ─── Config History Handler ──────────────────────────────────────────────────

async fn fetch_deleted_history(client: &HelmCtlClient) -> Result<Vec<Value>> {
    let raw = client
        .request_json(
            reqwest::Method::GET,
            &["api", "v1", "config-history"],
            &[],
            None,
        )
        .await?;
    Ok(raw.as_array().cloned().unwrap_or_default())
}

async fn fetch_entity_revisions_optional(
    client: &HelmCtlClient,
    kind: &str,
    id: &str,
) -> Result<Option<Vec<Value>>> {
    let segment = match kind {
        "library" => "libraries",
        "flow" => "flows",
        other => return Err(anyhow!("Unsupported entity type '{other}'")),
    };
    let (status, val) = client
        .request_json_status(
            reqwest::Method::GET,
            &["api", "v1", segment, id, "revisions"],
            &[],
            None,
        )
        .await?;
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        let detail = val
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("request failed");
        return Err(anyhow!(
            "HTTP {} from /api/v1/{segment}/{id}/revisions: {detail}",
            status.as_u16()
        ));
    }
    Ok(Some(val.as_array().cloned().unwrap_or_default()))
}

pub async fn execute_config_history(
    client: &HelmCtlClient,
    cmd: ConfigHistoryCmd,
) -> Result<CtlOutput> {
    match cmd {
        ConfigHistoryCmd::List {
            deleted,
            entity_type,
            entity_id,
            limit,
            full,
        } => {
            let deleted_records = fetch_deleted_history(client).await?;
            let deleted_keys: HashSet<(String, String)> = deleted_records
                .iter()
                .filter_map(|r| {
                    Some((
                        r.get("entityType")?.as_str()?.to_string(),
                        r.get("entityId")?.as_str()?.to_string(),
                    ))
                })
                .collect();

            let mut collected: Vec<Value> = Vec::new();
            let mut seen_ids: HashSet<String> = HashSet::new();
            let mut push_unique = |mut rec: Value| {
                let etype = rec["entityType"].as_str().unwrap_or("").to_string();
                let eid = rec["entityId"].as_str().unwrap_or("").to_string();
                let rev_id = rec["id"].as_str().unwrap_or("").to_string();
                if !rev_id.is_empty() && !seen_ids.insert(rev_id) {
                    return;
                }
                let is_del = deleted_keys.contains(&(etype, eid));
                if let Some(obj) = rec.as_object_mut() {
                    obj.insert("deleted".into(), json!(is_del));
                }
                collected.push(rec);
            };

            if let Some(ref eid) = entity_id {
                let kinds: Vec<&str> = match entity_type.as_deref() {
                    Some(k) => vec![k],
                    None => vec!["library", "flow"],
                };
                let mut found_any = false;
                for kind in kinds {
                    if let Some(revs) = fetch_entity_revisions_optional(client, kind, eid).await? {
                        found_any = true;
                        let mut added_for_kind = false;
                        for r in revs {
                            let is_del = deleted_keys.contains(&(kind.to_string(), eid.clone()));
                            if deleted && !is_del {
                                continue;
                            }
                            push_unique(r);
                            added_for_kind = true;
                        }
                        if entity_type.is_none() && added_for_kind {
                            break;
                        }
                    }
                }
                if !found_any && !deleted {
                    return Err(anyhow!("No configuration revisions found for '{eid}'"));
                }
            } else if deleted {
                for r in deleted_records {
                    if let Some(ref et) = entity_type {
                        if r.get("entityType").and_then(|v| v.as_str()) != Some(et.as_str()) {
                            continue;
                        }
                    }
                    push_unique(r);
                }
            } else {
                // Live libraries
                if entity_type.is_none() || entity_type.as_deref() == Some("library") {
                    let libs = client
                        .request_json(reqwest::Method::GET, &["api", "v1", "libraries"], &[], None)
                        .await?;
                    if let Some(arr) = libs.as_array() {
                        for lib in arr {
                            if let Some(lid) = lib.get("id").and_then(|v| v.as_str()) {
                                if let Some(revs) =
                                    fetch_entity_revisions_optional(client, "library", lid).await?
                                {
                                    for r in revs {
                                        push_unique(r);
                                    }
                                }
                            }
                        }
                    }
                }
                // Live flows
                if entity_type.is_none() || entity_type.as_deref() == Some("flow") {
                    let flows = client
                        .request_json(reqwest::Method::GET, &["api", "v1", "flows"], &[], None)
                        .await?;
                    if let Some(arr) = flows.as_array() {
                        for flow in arr {
                            if let Some(fid) = flow.get("id").and_then(|v| v.as_str()) {
                                if let Some(revs) =
                                    fetch_entity_revisions_optional(client, "flow", fid).await?
                                {
                                    for r in revs {
                                        push_unique(r);
                                    }
                                }
                            }
                        }
                    }
                }
                // Also include revisions of deleted entities
                for del in deleted_records {
                    let et = del.get("entityType").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(ref filter_et) = entity_type {
                        if et != filter_et.as_str() {
                            continue;
                        }
                    }
                    if let Some(eid) = del.get("entityId").and_then(|v| v.as_str()) {
                        if let Some(revs) = fetch_entity_revisions_optional(client, et, eid).await?
                        {
                            for r in revs {
                                push_unique(r);
                            }
                            continue;
                        }
                    }
                    push_unique(del);
                }
            }

            collected.sort_by(|a, b| {
                let ca = a.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");
                let cb = b.get("createdAt").and_then(|v| v.as_str()).unwrap_or("");
                let ra = a.get("revision").and_then(|v| v.as_i64()).unwrap_or(0);
                let rb = b.get("revision").and_then(|v| v.as_i64()).unwrap_or(0);
                cb.cmp(ca).then_with(|| rb.cmp(&ra))
            });
            collected.truncate(limit.max(1));

            let mut lines = Vec::new();
            if collected.is_empty() {
                lines.push("No configuration revisions found.".to_string());
            } else {
                for r in &collected {
                    let et = r["entityType"].as_str().unwrap_or("");
                    let eid = r["entityId"].as_str().unwrap_or("");
                    let rev = r["revision"].as_i64().unwrap_or(0);
                    let ename = r["entityName"].as_str().unwrap_or("");
                    let summary = r["summary"].as_str().unwrap_or("");
                    let created = r["createdAt"].as_str().unwrap_or("");
                    let state_tag = if r["deleted"].as_bool().unwrap_or(false) {
                        "deleted"
                    } else {
                        "active"
                    };
                    lines.push(format!(
                        "{et}  {eid}  rev #{rev}  {ename}  [{state_tag}]  {created}  {summary}"
                    ));
                    if full {
                        if let Some(snap) = r.get("snapshot") {
                            lines.push(format!(
                                "  snapshot: {}",
                                serde_json::to_string(snap).unwrap_or_default()
                            ));
                        }
                    }
                }
            }

            if !full {
                for r in &mut collected {
                    if let Some(obj) = r.as_object_mut() {
                        obj.remove("snapshot");
                    }
                }
            }

            Ok(CtlOutput {
                json: Value::Array(collected),
                human: lines.join("\n"),
            })
        }
        ConfigHistoryCmd::Restore {
            entity_id,
            revision,
            entity_type,
            name,
            deleted,
        } => {
            // Resolve entity kind (library vs flow) and whether it still exists live.
            let (kind, exists_live) =
                resolve_config_entity(client, &entity_id, entity_type.as_deref()).await?;

            if !deleted && exists_live {
                let seg = if kind == "library" {
                    "libraries"
                } else {
                    "flows"
                };
                let rev_str = revision.to_string();
                let restored = client
                    .request_json(
                        reqwest::Method::POST,
                        &[
                            "api",
                            "v1",
                            seg,
                            &entity_id,
                            "revisions",
                            &rev_str,
                            "restore",
                        ],
                        &[],
                        None,
                    )
                    .await?;
                let human = format!(
                    "Restored {kind} {entity_id} ({}) to revision #{revision}",
                    restored["name"].as_str().unwrap_or("")
                );
                return Ok(CtlOutput {
                    json: restored,
                    human,
                });
            }

            // Deleted entity recovery path via POST /api/v1/config-history/{kind}/{id}/{revision}/recover
            let recover_name = if let Some(explicit) = name {
                explicit.trim().to_string()
            } else {
                let revs = fetch_entity_revisions_optional(client, &kind, &entity_id)
                    .await?
                    .unwrap_or_default();
                revs.iter()
                    .find(|r| r.get("revision").and_then(|v| v.as_i64()) == Some(revision))
                    .and_then(|r| r.get("entityName").and_then(|v| v.as_str()))
                    .map(str::to_string)
                    .ok_or_else(|| {
                        anyhow!(
                            "Could not determine entity name for deleted {kind} '{entity_id}' rev #{revision}; pass --name <NAME>"
                        )
                    })?
            };

            let rev_str = revision.to_string();
            let recovered = client
                .request_json(
                    reqwest::Method::POST,
                    &[
                        "api",
                        "v1",
                        "config-history",
                        &kind,
                        &entity_id,
                        &rev_str,
                        "recover",
                    ],
                    &[],
                    Some(json!({ "name": recover_name })),
                )
                .await?;
            let human = format!(
                "Recovered deleted {kind} {entity_id} rev #{revision} as {} ({})",
                recovered["id"].as_str().unwrap_or(""),
                recovered["name"].as_str().unwrap_or(&recover_name)
            );
            Ok(CtlOutput {
                json: recovered,
                human,
            })
        }
    }
}

async fn resolve_config_entity(
    client: &HelmCtlClient,
    entity_id: &str,
    explicit_kind: Option<&str>,
) -> Result<(String, bool)> {
    let candidates: Vec<&str> = match explicit_kind {
        Some(k) => vec![k],
        None => vec!["library", "flow"],
    };

    // First check live entities
    for &kind in &candidates {
        let seg = if kind == "library" {
            "libraries"
        } else {
            "flows"
        };
        let (status, val) = client
            .request_json_status(
                reqwest::Method::GET,
                &["api", "v1", seg, entity_id],
                &[],
                None,
            )
            .await?;
        if status.is_success() {
            return Ok((kind.to_string(), true));
        }
        if status != reqwest::StatusCode::NOT_FOUND {
            let detail = val
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("request failed");
            return Err(anyhow!(
                "HTTP {} from /api/v1/{seg}/{entity_id}: {detail}",
                status.as_u16()
            ));
        }
    }

    // Not live; check if revisions exist for a deleted entity
    for &kind in &candidates {
        if let Some(revs) = fetch_entity_revisions_optional(client, kind, entity_id).await? {
            if !revs.is_empty() {
                return Ok((kind.to_string(), false));
            }
        }
    }

    Err(anyhow!(
        "No live or deleted configuration found for entity '{entity_id}'"
    ))
}

// ─── Filesystem Handler ──────────────────────────────────────────────────────

pub async fn execute_fs(client: &HelmCtlClient, cmd: FsCmd) -> Result<CtlOutput> {
    match cmd {
        FsCmd::List { path, path_flag } => {
            let target = path.or(path_flag);
            let mut query = Vec::new();
            if let Some(p) = target {
                if !p.trim().is_empty() {
                    query.push(("path", p));
                }
            }
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "fs", "list"],
                    &query,
                    None,
                )
                .await?;
            let current = res["path"].as_str().unwrap_or("");
            let mut lines = vec![format!("Path: {current}")];
            if let Some(parent) = res.get("parent").and_then(|v| v.as_str()) {
                lines.push(format!("Parent: {parent}"));
            }
            if let Some(entries) = res.get("entries").and_then(|v| v.as_array()) {
                if entries.is_empty() {
                    lines.push("No subdirectories.".to_string());
                } else {
                    for e in entries {
                        let name = e["name"].as_str().unwrap_or("");
                        let full_path = e["path"].as_str().unwrap_or("");
                        lines.push(format!("  {name}/  ({full_path})"));
                    }
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    use clap::Parser;
    use helm_core::{CreateFlowRequest, FileStatus, HealthStatus, LiveEvent};
    use helm_db::{Database, UpsertScannedFile};
    use helm_flow::starter_flow_templates;
    use helm_server::auth::LoginRateLimiter;
    use helm_server::backup_status::{
        status_file_path, BackupOperationKind, BackupRunGuard, BackupRunState,
    };
    use helm_server::oidc::OidcStateStore;
    use helm_server::scanner::FolderWatchManager;
    use helm_server::{build_router, AppState, BackupCoordinator};
    use helm_worker::WorkerManager;
    use tokio::sync::broadcast;

    use crate::ctl::{execute_ctl, CtlArgs, CtlOutput};

    #[derive(Parser)]
    struct TestCtlCli {
        #[command(flatten)]
        ctl: CtlArgs,
    }

    async fn run_cli(args: &[&str]) -> Result<CtlOutput> {
        let mut argv = vec!["ctl"];
        argv.extend_from_slice(args);
        let parsed = crate::with_cli_stack(|| TestCtlCli::try_parse_from(argv))??;
        execute_ctl(parsed.ctl).await
    }

    async fn spawn_disposable_server() -> (
        tempfile::TempDir,
        AppState,
        String,
        tokio::task::JoinHandle<()>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "test-b1-cli".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            db,
            workers,
            watchers,
            events: events_tx,
            runtime: helm_server::runtime::RuntimeContext::for_tests(&data_dir),
            data_dir,
            web_dir: None,
            started_at: Instant::now(),
            version: "test-b1-cli".into(),
            login_limiter: LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: OidcStateStore::default(),
            auth_runtime: helm_server::auth::AuthRuntime::default(),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (dir, state, base, handle)
    }

    #[tokio::test]
    async fn cli_automation_lifecycle_and_launch_scope() {
        let (_dir, _state, base, handle) = spawn_disposable_server().await;
        let rule = r#"{"name":"Sweep","triggerType":"cron","triggerConfig":{"cron":"0 2 * * *","runOnStartup":true},"actionType":"http_webhook","actionConfig":{"url":"http://127.0.0.1:1"}}"#;
        async fn api(base: &str, args: &[&str]) -> Result<CtlOutput> {
            let mut argv = vec!["--server", base, "--json", "automation"];
            argv.extend_from_slice(args);
            run_cli(&argv).await
        }
        let saved = api(&base, &["create", rule]).await.unwrap().json;
        let id = saved["id"].as_str().unwrap();
        assert_eq!(api(&base, &["get", id]).await.unwrap().json["triggerConfig"]["runOnStartup"], true);
        assert_eq!(api(&base, &["rename", id, "Evening"]).await.unwrap().json["name"], "Evening");
        assert_eq!(api(&base, &["update", id, r#"{"enabled":false}"#]).await.unwrap().json["enabled"], false);
        assert!(api(&base, &["run", id, "--node", "missing"]).await.is_err());
        assert_eq!(api(&base, &["runs", id]).await.unwrap().json, serde_json::json!([]));
        assert_eq!(api(&base, &["delete", id]).await.unwrap().json["deleted"], true);
        handle.abort();
    }

    #[tokio::test]
    async fn node_controls_and_cli_are_scoped_to_the_selected_agent() {
        use helm_core::{CreateEnrollmentTokenRequest,NodeProvision,NodeCapabilities,ServerToNodeMsg,StorageMode};
        let (_dir, state, base, handle) = spawn_disposable_server().await;
        let join = state.db.create_enrollment_token(CreateEnrollmentTokenRequest {
            label: "test".into(), ..Default::default()
        }).await.unwrap();
        let initial = NodeProvision {
            paused: true, priority: Some(41), health_check_gpu:Some(2),
            ..Default::default()
        };
        let (node, issued, mut rx, _, sess) = state.workers.register_provisioned_node(
            None,"test".into(),join.token,"linux".into(),"x86".into(),"1".into(),
            StorageMode::Relay,NodeCapabilities::default(),Some(initial)
        ).await.unwrap();
        assert!(node.paused);
        assert_eq!(node.worker_limits.health_check_gpu, 2);
        assert_eq!(node.priority, 41);
        let id = node.id.as_str();
        for args in [
            vec!["node","check",id],
            vec!["node","resume",id],
            vec!["node","tags","add",id,"fast"],
            vec!["node","libraries","skip",id,"lib-1"],
            vec!["worker","limit",id,"transcode-cpu","4"],
            vec!["node","schedule","pause",id,"2","4"],
            vec!["node","schedule","off",id],
            vec!["node","schedule","on",id],
            vec!["node","restart",id],
        ] {
            let mut argv=vec!["--server",&base,"--json"];
            argv.extend(args);
            run_cli(&argv).await.unwrap();
        }
        loop {
            let msg = rx.try_recv().unwrap();
            if matches!(msg, ServerToNodeMsg::StopAgent{restart:true}) {break;}
        }
        assert!(run_cli(&["--server",&base,"node","disconnect",id]).await.is_err());
        state.workers.unregister_remote_node(id,sess).await;
        assert!(run_cli(&["--server",&base,"node","check",id]).await.is_err());
        let (node, _, mut rx, _, new_sess) = state.workers.register_provisioned_node(
            Some(id.into()),"test".into(),issued.unwrap(),"linux".into(),"x86".into(),"1".into(),
            StorageMode::Relay,NodeCapabilities::default(),Some(NodeProvision::default())
        ).await.unwrap();
        assert_ne!(sess,new_sess);
        assert!(!node.paused);
        assert_eq!(node.tags,["fast"]);
        assert_eq!(node.worker_limits.transcode_cpu,4);
        assert_eq!(node.worker_limits.excluded_library_ids,["lib-1"]);
        assert_eq!(node.schedule[1..6],[true,false,false,false,true]);
        assert!(!node.worker_limits.schedule_disabled);
        let status = run_cli(&["--server",&base,"node","status",id]).await.unwrap().json;
        assert_eq!(status["session"]["sessionId"],new_sess);
        assert!(status["workers"].as_array().unwrap().is_empty());
        run_cli(&["--server",&base,"node","disconnect",id]).await.unwrap();
        assert!(matches!(rx.try_recv().unwrap(),ServerToNodeMsg::StopAgent{restart:false}));
        assert!(state.workers.request_agent_stop(helm_worker::EMBEDDED_NODE_ID,true).await.is_err());
        handle.abort();
    }

    #[tokio::test]
    async fn cli_staging_review_requeue_and_retry_publication() {
        use sha2::{Digest, Sha256};
        let (dir, state, base, handle) = spawn_disposable_server().await;
        let src = dir.path().join("src");
        let cache = dir.path().join("cache");
        let out = dir.path().join("output");
        for path in [&src, &cache] {
            std::fs::create_dir(path).unwrap();
        }
        let lib = state
            .db
            .create_library(
                serde_json::from_value(json!({
                    "name":"test","sourcePaths":[src],"cacheDir":cache,"outputDir":out,
                    "scanIntervalSecs":0,"intakeDelaySecs":0
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let path = src.join("film.mp4");
        assert!(std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:duration=0.2",
                "-c:v",
                "mpeg4"
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        state.watchers.scan_library(&lib.id, false).await.unwrap();
        let file = state
            .db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let original = std::fs::read(&path).unwrap();
        let candidate = cache.join("candidate.mp4");
        let id = &file.id;
        let mut previous = String::new();
        for action in ["requeue_staged", "reject", "approve"] {
            std::fs::copy(&path, &candidate).unwrap();
            state
                .db
                .set_file_staged(
                    id,
                    candidate.to_str().unwrap(),
                    file.size_bytes,
                    file.size_bytes,
                    file.mtime_ms,
                    &format!("{:x}", Sha256::digest(&original)),
                    None,
                )
                .await
                .unwrap();
            let rows = run_cli(&["--server", &base, "staged", "list", "--search", "film"])
                .await
                .unwrap()
                .json;
            assert_eq!(rows[0]["id"], file.id);
            assert_eq!(rows[0]["stagedReviewedAt"], Value::Null);
            if !previous.is_empty() {
                assert!(state
                    .workers
                    .review_staged(id, helm_core::StagingDecision::Reject, Some(&previous))
                    .await
                    .is_err());
            }
            previous = rows[0]["stagedAt"].as_str().unwrap().into();
            run_cli(&["--server", &base, "staged", "verdict", "reviewed", id])
                .await
                .unwrap();
            let info = run_cli(&["--server", &base, "--json", "staged", "get", id])
                .await
                .unwrap()
                .json;
            assert!(info["stagedReviewedAt"].is_string());
            assert_eq!(info["deltaBytes"], 0);
            assert!(candidate.exists());
            if action == "requeue_staged" {
                run_cli(&["--server", &base, "staged", "verdict", action, id])
                    .await
                    .unwrap();
                assert_eq!(
                    state.db.get_file(id).await.unwrap().unwrap().status,
                    FileStatus::Queued
                );
            } else {
                if action == "approve" {
                    std::fs::write(&out, b"blocked").unwrap();
                    assert!(run_cli(&["--server", &base, "staged", "approve", id])
                        .await
                        .is_err());
                    assert!(candidate.exists());
                    std::fs::remove_file(&out).unwrap();
                }
                run_cli(&["--server", &base, "staged", action, id])
                    .await
                    .unwrap();
            }
            assert!(!candidate.exists());
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        assert_eq!(std::fs::read(out.join("film.mp4")).unwrap(), original);
        handle.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_cache_cleanup_protects_links_recent_and_stale_tokens() {
        use std::fs::{create_dir, File};
        let (dir, state, base, handle) = spawn_disposable_server().await;
        let src = dir.path().join("src");
        let cache = dir.path().join("cache");
        create_dir(&src).unwrap();
        create_dir(&cache).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&cache, &alias).unwrap();
        for (name, root) in [("first", &cache), ("second", &alias)] {
            state
                .db
                .create_library(
                    serde_json::from_value(json!({"name":name,"sourcePaths":[src],"cacheDir":root}))
                        .unwrap(),
                )
                .await
                .unwrap();
        }
        let stale = |i| {
            let p = cache.join(format!("helm-00000000-0000-4000-a000-00000000000{i}.mp4"));
            let file = File::create(&p).unwrap();
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(90000))
                .unwrap();
            p
        };
        let old = stale(1);
        let linked = stale(2);
        std::fs::hard_link(&linked, src.join("safe.mp4")).unwrap();
        std::os::unix::fs::symlink(
            &old,
            cache.join("helm-00000000-0000-4000-a000-000000000003.mp4"),
        )
        .unwrap();
        let recent = stale(4);
        std::fs::write(&recent, b"recent").unwrap();
        let args = ["--server", &base, "cache", "list"];
        let list = run_cli(&args).await.unwrap().json;
        assert_eq!(list.as_array().unwrap().len(), 4);
        assert_eq!(list[0]["libraries"].as_array().unwrap().len(), 2);
        let token = list[0]["token"].as_str().unwrap();
        std::fs::rename(&old, src.join("old")).unwrap();
        let replacement = stale(1);
        assert!(run_cli(&["--server", &base, "cache", "delete", token])
            .await
            .is_err());
        assert!(replacement.exists());
        let preview = run_cli(&["--server", &base, "cache", "clean"])
            .await
            .unwrap()
            .json;
        assert_eq!(preview.as_array().unwrap().len(), 1);
        let token = preview[0]["token"].as_str().unwrap();
        run_cli(&["--server", &base, "cache", "delete", token])
            .await
            .unwrap();
        assert!(!old.exists());
        let next = stale(5);
        let result = run_cli(&["--server", &base, "cache", "clean", "--apply"])
            .await
            .unwrap()
            .json;
        assert_eq!(result["removed"], 1);
        assert!(!next.exists());
        assert!(linked.exists() && recent.exists());
        handle.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_file_transfer_move_recover_and_quarantine() {
        let (dir, state, base, handle) = spawn_disposable_server().await;
        let src = dir.path().join("media");
        let cache = src.join("cache");
        let quarantine = dir.path().join("quarantine");
        std::fs::create_dir_all(&cache).unwrap();
        let lib = state
            .db
            .create_library(
                serde_json::from_value(json!({"name":"Video","sourcePaths":[src],"cacheDir":cache,
        "quarantineDir":quarantine,"intakeDelaySecs":0}))
                .unwrap(),
            )
            .await
            .unwrap();
        let local = dir.path().join("input.mp4");
        assert!(std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:duration=0.2",
                "-c:v",
                "mpeg4"
            ])
            .arg(&local)
            .status()
            .unwrap()
            .success());
        let media = std::fs::read(&local).unwrap();
        let f = run_cli(&[
            "--server",
            &base,
            "file",
            "upload",
            &lib.id,
            local.to_str().unwrap(),
        ])
        .await
        .unwrap()
        .json;
        let id = f["file"]["id"].as_str().unwrap();
        let original = src.join("input.mp4");
        let copy = dir.path().join("copy.mp4");
        let download = [
            "--server",
            &base,
            "file",
            "download",
            id,
            copy.to_str().unwrap(),
        ];
        run_cli(&download).await.unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), media);
        assert!(run_cli(&download).await.is_err());
        run_cli(&["--server", &base, "file", "set", id, "priority", "55"])
            .await
            .unwrap();
        let collision = src.join("occupied.mp4");
        std::fs::write(&collision, b"taken").unwrap();
        std::os::unix::fs::symlink(dir.path(), src.join("outside")).unwrap();
        for bad in [
            "../escape.mp4",
            "outside/test.mp4",
            "cache/bad.mp4",
            "occupied.mp4",
            "bad.txt",
        ] {
            assert!(
                run_cli(&["--server", &base, "file", "move", id, bad])
                    .await
                    .is_err(),
                "{bad}"
            );
            assert_eq!(std::fs::read(&original).unwrap(), media);
        }
        let moved = run_cli(&[
            "--server",
            &base,
            "file",
            "move",
            id,
            "Season 1/episode.mp4",
        ])
        .await
        .unwrap()
        .json;
        assert_eq!(moved["id"], id);
        assert_eq!(moved["queuePriority"], 55);
        assert_eq!(moved["fileName"], "episode.mp4");
        let destination = src.join("Season 1/episode.mp4");
        assert!(!original.exists());
        assert_eq!(std::fs::read(&destination).unwrap(), media);
        assert_eq!(std::fs::read(&collision).unwrap(), b"taken");
        let record = state.db.get_file(id).await.unwrap().unwrap();
        let plan = helm_media::plan_library_move(&destination, &src, std::path::Path::new("input.mp4"))
            .await
            .unwrap();
        let journal = serde_json::to_string(&plan).unwrap();
        assert!(state
            .db
            .begin_library_move(&record, original.to_str().unwrap(), &journal)
            .await
            .unwrap());
        plan.publish().unwrap();
        // Emulate a stop before the publication marker was saved.
        state.workers.recover_quarantine_moves().await.unwrap();
        state.workers.recover_quarantine_moves().await.unwrap();
        assert_eq!(
            state.db.get_file(id).await.unwrap().unwrap().file_name,
            "input.mp4"
        );
        assert!(state.db.pending_move(id).await.unwrap().is_none());
        assert_eq!(std::fs::read(&original).unwrap(), media);
        assert!(
            run_cli(&["--server", &base, "file", "delete", id, "--confirm"])
                .await
                .is_err()
        );
        run_cli(&["--server", &base, "file", "quarantine", id])
            .await
            .unwrap();
        assert!(!original.exists());
        std::fs::write(&original, b"other").unwrap();
        assert!(run_cli(&["--server", &base, "file", "restore", id])
            .await
            .is_err());
        assert_eq!(std::fs::read(&original).unwrap(), b"other");
        std::fs::remove_file(&original).unwrap();
        run_cli(&["--server", &base, "file", "restore", id])
            .await
            .unwrap();
        assert_eq!(std::fs::read(&original).unwrap(), media);
        run_cli(&["--server", &base, "file", "forget", id])
            .await
            .unwrap();
        assert!(original.exists());
        assert!(state.db.get_file(id).await.unwrap().is_none());
        state.watchers.scan_library(&lib.id, false).await.unwrap();
        let fresh = state
            .db
            .get_file_by_path(original.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let q = run_cli(&["--server", &base, "file", "quarantine", &fresh.id])
            .await
            .unwrap()
            .json;
        run_cli(&["--server", &base, "file", "delete", &fresh.id, "--confirm"])
            .await
            .unwrap();
        assert!(!std::path::Path::new(q["quarantinedPath"].as_str().unwrap()).exists());
        assert!(state.db.get_file(&fresh.id).await.unwrap().is_none());
        handle.abort();
    }

    #[tokio::test]
    async fn account_access_respects_scope_and_revokes_sessions() {
        use helm_core::{ApiKeyScope, CreateApiKeyRequest, UserRole};
        let (_dir, state, base, handle) = spawn_disposable_server().await;
        let db = &state.db;
        let admin = db
            .create_initial_admin_user("owner", "test")
            .await
            .unwrap()
            .unwrap();
        let other = db
            .create_user("test", "test", UserRole::Viewer)
            .await
            .unwrap();
        let session = db.create_session(&other.id, 1).await.unwrap();
        let root = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "root".into(),
                    scope: ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                Some(&admin.id),
            )
            .await
            .unwrap();
        async fn call(base: &str, key: &str, args: &[&str]) -> Result<Value> {
            let mut words = vec!["--server", base, "--api-key", key];
            words.extend_from_slice(args);
            Ok(run_cli(&words).await?.json)
        }
        let token = &root.api_key;
        let k = call(
            &base,
            token,
            &["api-key", "create", "Read", "--expires-in-days", "2"],
        )
        .await
        .unwrap();
        let read = k["apiKey"].as_str().unwrap();
        let id = k["record"]["id"].as_str().unwrap();
        for args in [
            vec!["user", "list"],
            vec!["api-key", "rename", id, "new"],
            vec!["user", "set-role", &other.id, "admin"],
            vec!["sso", "list"],
        ] {
            assert!(call(&base, read, &args)
                .await
                .unwrap_err()
                .to_string()
                .contains("403"));
        }
        assert!(call(&base, token, &["api-key", "create", " read "])
            .await
            .is_err());
        assert!(call(&base, token, &["api-key", "rename", id, "ROOT"])
            .await
            .is_err());
        let renamed = call(&base, token, &["api-key", "rename", id, "backup"])
            .await
            .unwrap();
        assert_eq!(renamed["scope"], "read");
        assert_eq!(renamed["expiresAt"], k["record"]["expiresAt"]);
        assert!(!renamed.to_string().contains(read));
        assert_eq!(
            db.validate_api_key(read).await.unwrap().unwrap().name,
            "backup"
        );
        assert!(
            call(&base, token, &["user", "set-role", &admin.id, "viewer"])
                .await
                .is_err()
        );
        assert_eq!(
            call(&base, token, &["user", "set-role", &other.id, "operator"])
                .await
                .unwrap()["role"],
            "operator"
        );
        assert!(db.validate_session(&session).await.unwrap().is_none());
        assert_eq!(
            call(&base, token, &["user", "login-methods", &other.id])
                .await
                .unwrap()["password"],
            true
        );
        call(&base, token, &["api-key", "delete", id])
            .await
            .unwrap();
        assert!(db.validate_api_key(read).await.unwrap().is_none());
        handle.abort();
    }

    #[tokio::test]
    async fn cli_library_lifecycle_status_forget_and_move() {
        let (dir, state, base, handle) = spawn_disposable_server().await;
        let mk = |name: &str| {
            let p = dir.path().join(name);
            std::fs::create_dir_all(&p).unwrap();
            p.to_string_lossy().to_string()
        };
        let src1 = mk("src1");
        let src2 = mk("src2");
        let src3 = mk("src3");
        let src_clone = mk("src-clone");
        let cache = mk("cache");
        let out_dir = mk("out");

        // library-describe (all + --group)
        let desc = run_cli(&["--server", &base, "--json", "library", "describe"])
            .await
            .unwrap();
        assert!(desc.json["fields"].as_array().unwrap().len() >= 20);
        let desc_filters = run_cli(&[
            "--server", &base, "--json", "library", "describe", "--group", "filters",
        ])
        .await
        .unwrap();
        let filter_fields = desc_filters.json["fields"].as_array().unwrap();
        assert_eq!(filter_fields.len(), 2);
        assert!(
            run_cli(&["--server", &base, "library", "describe", "--group", "nope"])
                .await
                .is_err()
        );

        // library-create
        let created1 = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "create",
            "Movies",
            "--folder",
            &src1,
            "--cache",
            &cache,
            "--output-folder",
            &out_dir,
            "--watch",
            "false",
            "--scan-on-start",
            "true",
            "--processing",
            "true",
            "--containers",
            "mkv,mp4",
            "--health-check",
            "quick",
            "--mode",
            "profile",
            "--var",
            "ENV=staging",
        ])
        .await
        .unwrap();
        let id1 = created1.json["id"].as_str().unwrap().to_string();
        assert_eq!(created1.json["name"], "Movies");
        assert_eq!(created1.json["paused"], false);
        assert_eq!(created1.json["folderWatch"], false);
        assert_eq!(created1.json["scanOnStart"], true);
        assert_eq!(created1.json["containerFilter"], json!(["mkv", "mp4"]));
        assert_eq!(created1.json["variables"]["ENV"], "staging");

        let created2 = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "create",
            "Shows",
            "--folder",
            &src2,
            "--cache",
            &cache,
            "--watch",
            "false",
            "--containers",
            "avi",
            "--var",
            "ENV=shows",
        ])
        .await
        .unwrap();
        let id2 = created2.json["id"].as_str().unwrap().to_string();

        let created3 = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "create",
            "Anime",
            "--folder",
            &src3,
            "--cache",
            &cache,
            "--watch",
            "false",
            "--containers",
            "webm",
            "--var",
            "ENV=anime",
        ])
        .await
        .unwrap();
        let id3 = created3.json["id"].as_str().unwrap().to_string();

        // library-list (--full and singular alias)
        let list_out = run_cli(&["--server", &base, "library", "list", "--full"])
            .await
            .unwrap();
        assert_eq!(list_out.json.as_array().unwrap().len(), 3);
        assert!(list_out.human.contains("sources=["));

        // library-get (single field, snake_case, nested dot path, --keys, --full)
        let get_name = run_cli(&["--server", &base, "--json", "library", "get", &id1, "name"])
            .await
            .unwrap();
        assert_eq!(get_name.json, json!("Movies"));
        assert_eq!(get_name.human, "Movies");

        let get_snake = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "get",
            &id1,
            "cache_dir",
        ])
        .await
        .unwrap();
        assert_eq!(get_snake.json, json!(cache));

        let get_nested = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "get",
            &id1,
            "transcodeProfile.targetCodec",
        ])
        .await
        .unwrap();
        assert_eq!(get_nested.json, json!("hevc"));

        let get_keys = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "get",
            &id1,
            "--keys",
            "name,scan_on_start,variables.ENV",
        ])
        .await
        .unwrap();
        assert_eq!(get_keys.json["name"], "Movies");
        assert_eq!(get_keys.json["scanOnStart"], true);
        assert_eq!(get_keys.json["variables.ENV"], "staging");

        assert!(
            run_cli(&["--server", &base, "library", "get", &id1, "noSuchField"])
                .await
                .is_err()
        );

        // library-update (partial)
        let upd = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "update",
            &id1,
            "--health-check",
            "thorough",
            "--processing",
            "false",
            "--containers",
            "mkv,mov",
        ])
        .await
        .unwrap();
        assert_eq!(upd.json["healthCheckMode"], "thorough");
        assert_eq!(upd.json["paused"], true);
        assert_eq!(upd.json["containerFilter"], json!(["mkv", "mov"]));
        // Unspecified fields preserved
        assert_eq!(upd.json["scanOnStart"], true);

        // library-set (scalar, nested transcodeProfile, nested variables, --force guard)
        let set_prio = run_cli(&[
            "--server", &base, "--json", "library", "set", &id1, "priority", "5",
        ])
        .await
        .unwrap();
        assert_eq!(set_prio.json["priority"], 5);

        let set_q = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "set",
            &id1,
            "transcodeProfile.quality",
            "21",
        ])
        .await
        .unwrap();
        assert_eq!(set_q.json["transcodeProfile"]["quality"], 21);

        let set_var = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "set",
            &id1,
            "variables.TIER",
            "gold",
        ])
        .await
        .unwrap();
        assert_eq!(set_var.json["variables"]["TIER"], "gold");

        assert!(run_cli(&[
            "--server",
            &base,
            "library",
            "set",
            &id1,
            "unknownKey",
            "123"
        ])
        .await
        .is_err());
        assert!(run_cli(&[
            "--server",
            &base,
            "library",
            "set",
            &id1,
            "unknownKey",
            "123",
            "--force"
        ])
        .await
        .is_ok());

        // library-rename (stable ID)
        let renamed = run_cli(&[
            "--server", &base, "--json", "library", "rename", &id1, "Cinema",
        ])
        .await
        .unwrap();
        assert_eq!(renamed.json["id"], id1);
        assert_eq!(renamed.json["name"], "Cinema");

        // library-move (reorders libraries using priority even across ties)
        let mv1 = run_cli(&[
            "--server", &base, "--json", "library", "move", &id3, "--to", "1",
        ])
        .await
        .unwrap();
        assert_eq!(mv1.json["position"], 1);
        assert_eq!(mv1.json["order"][0]["id"], id3);

        let mv2 = run_cli(&[
            "--server", &base, "--json", "library", "move", &id3, "--to", "2",
        ])
        .await
        .unwrap();
        assert_eq!(mv2.json["position"], 2);
        assert_eq!(mv2.json["order"][1]["id"], id3);

        // library-copy (clone)
        let cloned = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "copy",
            &id1,
            "--name",
            "Cinema Clone",
            "--folder",
            &src_clone,
            "--cache",
            &cache,
        ])
        .await
        .unwrap();
        let clone_id = cloned.json["id"].as_str().unwrap().to_string();
        assert_ne!(clone_id, id1);
        assert_eq!(cloned.json["name"], "Cinema Clone");
        assert_eq!(cloned.json["paused"], true);
        assert_eq!(cloned.json["variables"]["TIER"], "gold");
        assert_eq!(cloned.json["containerFilter"], json!(["mkv", "mov"]));

        // library-copy-settings (--dry-run preview then commit)
        let dry = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "copy-settings",
            &id1,
            &id2,
            &id3,
            "--groups",
            "filters",
            "--dry-run",
        ])
        .await
        .unwrap();
        assert!(dry.json["previewToken"].as_str().is_some());
        // Targets unchanged after --dry-run
        assert_eq!(
            state
                .db
                .get_library(&id2)
                .await
                .unwrap()
                .unwrap()
                .container_filter,
            vec!["avi"]
        );

        let committed = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "copy-settings",
            &id1,
            "--to",
            &format!("{id2},{id3}"),
            "--groups",
            "filters",
        ])
        .await
        .unwrap();
        assert_eq!(committed.json["updated"], 2);
        let l2 = state.db.get_library(&id2).await.unwrap().unwrap();
        let l3 = state.db.get_library(&id3).await.unwrap().unwrap();
        assert_eq!(l2.container_filter, vec!["mkv", "mov"]);
        assert_eq!(l3.container_filter, vec!["mkv", "mov"]);
        // Paths and variables preserved
        assert_eq!(l2.source_paths, vec![src2.clone()]);
        assert_eq!(l3.source_paths, vec![src3.clone()]);
        assert_eq!(l2.variables["ENV"], "shows");
        assert_eq!(l3.variables["ENV"], "anime");

        // library-status + library-forget-files + library-delete
        let media_path = dir.path().join("src1").join("clip.mkv");
        std::fs::write(&media_path, b"media-bytes").unwrap();
        state
            .db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: id1.clone(),
                abs_path: media_path.to_string_lossy().into_owned(),
                relative_path: "clip.mkv".into(),
                file_name: "clip.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 11,
                mtime_ms: 1000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Healthy,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1280),
                video_height: Some(720),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec![],
                subtitle_codecs: vec![],
                duration_secs: Some(5.0),
                bitrate_bps: Some(100),
                probe_json: None,
            })
            .await
            .unwrap();

        let status = run_cli(&["--server", &base, "--json", "library", "status", &id1])
            .await
            .unwrap();
        assert_eq!(status.json["totalFiles"], 1);
        assert_eq!(status.json["queuedTranscode"], 1);
        assert_eq!(status.json["healthy"], 1);

        let forgot = run_cli(&["--server", &base, "--json", "library", "forget-files", &id1])
            .await
            .unwrap();
        assert_eq!(forgot.json["removed"], 1);
        assert!(state.db.get_library(&id1).await.unwrap().is_some());
        assert_eq!(std::fs::read(&media_path).unwrap(), b"media-bytes");

        let status_after = run_cli(&["--server", &base, "--json", "library", "status", &id1])
            .await
            .unwrap();
        assert_eq!(status_after.json["totalFiles"], 0);

        let deleted = run_cli(&["--server", &base, "--json", "library", "delete", &id1])
            .await
            .unwrap();
        assert_eq!(deleted.json["deleted"], true);
        assert!(state.db.get_library(&id1).await.unwrap().is_none());
        assert_eq!(std::fs::read(&media_path).unwrap(), b"media-bytes");

        handle.abort();
    }

    #[tokio::test]
    async fn cli_config_history_backups_and_fs() {
        let (dir, state, base, handle) = spawn_disposable_server().await;
        let mk = |name: &str| {
            let p = dir.path().join(name);
            std::fs::create_dir_all(&p).unwrap();
            p.to_string_lossy().to_string()
        };
        let src_a = mk("hist-a");
        let src_b = mk("hist-b");
        let cache = mk("cache");
        let fs_root = dir.path().join("browse");
        std::fs::create_dir_all(fs_root.join("alpha")).unwrap();
        std::fs::create_dir_all(fs_root.join("beta")).unwrap();

        // fs-list
        let fs_out = run_cli(&[
            "--server",
            &base,
            "--json",
            "fs",
            "list",
            &fs_root.to_string_lossy(),
        ])
        .await
        .unwrap();
        let entry_names: Vec<&str> = fs_out.json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert_eq!(entry_names, vec!["alpha", "beta"]);

        // Seed two libraries + edit lib A twice + delete lib B + create & delete a flow
        let la = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "create",
            "AlphaLib",
            "--folder",
            &src_a,
            "--cache",
            &cache,
            "--watch",
            "false",
            "--priority",
            "1",
        ])
        .await
        .unwrap();
        let la_id = la.json["id"].as_str().unwrap().to_string();

        let lb = run_cli(&[
            "--server",
            &base,
            "--json",
            "library",
            "create",
            "BetaLib",
            "--folder",
            &src_b,
            "--cache",
            &cache,
            "--watch",
            "false",
            "--priority",
            "2",
        ])
        .await
        .unwrap();
        let lb_id = lb.json["id"].as_str().unwrap().to_string();

        run_cli(&[
            "--server", &base, "library", "set", &la_id, "priority", "42",
        ])
        .await
        .unwrap();
        run_cli(&["--server", &base, "library", "delete", &lb_id])
            .await
            .unwrap();

        let tpl = starter_flow_templates().into_iter().next().unwrap();
        let flow = state
            .db
            .create_flow(CreateFlowRequest {
                name: "ScratchFlow".into(),
                description: "test".into(),
                graph: tpl.request.graph,
                is_template: false,
            })
            .await
            .unwrap();
        state.db.delete_flow(&flow.id).await.unwrap();

        // config-history-list: compact vs --full, --entity-id, --deleted, --entity-type
        let hist_a = run_cli(&[
            "--server",
            &base,
            "--json",
            "config-history",
            "list",
            "--entity-type",
            "library",
            "--entity-id",
            &la_id,
        ])
        .await
        .unwrap();
        let arr_a = hist_a.json.as_array().unwrap();
        assert!(arr_a.len() >= 2);
        assert!(arr_a[0].get("snapshot").is_none());

        let hist_full = run_cli(&[
            "--server",
            &base,
            "--json",
            "config-history",
            "list",
            "--entity-id",
            &la_id,
            "--limit",
            "1",
            "--full",
        ])
        .await
        .unwrap();
        assert_eq!(hist_full.json.as_array().unwrap().len(), 1);
        assert!(hist_full.json[0].get("snapshot").is_some());

        let hist_del = run_cli(&[
            "--server",
            &base,
            "--json",
            "config-history",
            "list",
            "--deleted",
        ])
        .await
        .unwrap();
        let del_arr = hist_del.json.as_array().unwrap();
        assert_eq!(del_arr.len(), 2);

        // config-history-restore: live rollback of AlphaLib to rev #1 (priority=1)
        let restored_live = run_cli(&[
            "--server",
            &base,
            "--json",
            "config-history",
            "restore",
            &la_id,
            "1",
        ])
        .await
        .unwrap();
        assert_eq!(restored_live.json["id"], la_id);
        assert_eq!(restored_live.json["priority"], 1);

        // config-history-restore: recover deleted BetaLib (conflict with AlphaLib, then custom --name)
        assert!(run_cli(&[
            "--server",
            &base,
            "config-history",
            "restore",
            &lb_id,
            "1",
            "--name",
            "AlphaLib",
        ])
        .await
        .is_err());

        let recovered_lib = run_cli(&[
            "--server",
            &base,
            "--json",
            "config-history",
            "restore",
            &lb_id,
            "1",
            "--name",
            "BetaRecovered",
        ])
        .await
        .unwrap();
        assert_ne!(recovered_lib.json["id"], lb_id);
        assert_eq!(recovered_lib.json["name"], "BetaRecovered");
        assert_eq!(recovered_lib.json["paused"], true);

        // config-history-restore: recover deleted flow
        let recovered_flow = run_cli(&[
            "--server",
            &base,
            "--json",
            "config-history",
            "restore",
            &flow.id,
            "1",
        ])
        .await
        .unwrap();
        assert_ne!(recovered_flow.json["id"], flow.id);
        assert_eq!(recovered_flow.json["name"], "ScratchFlow");

        // backup-create, backup-list (--full + alias), backup-status,
        // backup-reset-status, backup-delete (single, --keep, --older-than, --dry-run)
        let b1 = run_cli(&["--server", &base, "--json", "backup", "create"])
            .await
            .unwrap();
        let b1_name = b1.json["name"].as_str().unwrap().to_string();

        let b_status = run_cli(&["--server", &base, "--json", "backup", "status"])
            .await
            .unwrap();
        assert_eq!(b_status.json["state"], "completed");
        assert_eq!(b_status.json["progressPct"], 100.0);

        // Simulate stale interrupted backup + orphaned temp file, inspect via CLI, then reset
        {
            let _lock = state.backups.lock.clone().try_lock_owned().unwrap();
            let orphan_path = state.data_dir.join("backups").join("helm-stale.db");
            let orphan_tmp = orphan_path.with_extension("db.tmp");
            std::fs::write(&orphan_tmp, b"partial").unwrap();
            let guard = BackupRunGuard::begin(
                &state,
                BackupOperationKind::Backup,
                helm_core::BackupKind::Manual,
                "helm-stale.db".into(),
                "snapshotting",
                Some(orphan_path),
            );
            let live_cli = run_cli(&["--server", &base, "--json", "backup", "status"])
                .await
                .unwrap();
            assert_eq!(live_cli.json["state"], "running");
            assert_eq!(live_cli.json["inProgress"], true);
            drop(guard);
        }

        let stale_cli = run_cli(&["--server", &base, "--json", "backup", "status"])
            .await
            .unwrap();
        assert_eq!(stale_cli.json["state"], "stale");
        assert_eq!(stale_cli.json["stale"], true);
        assert!(status_file_path(&state.data_dir).exists());

        let reset_cli = run_cli(&["--server", &base, "--json", "backup", "reset-status"])
            .await
            .unwrap();
        assert_eq!(reset_cli.json["reset"], true);
        assert_eq!(reset_cli.json["previousState"], "stale");
        assert_eq!(reset_cli.json["status"]["state"], "idle");
        assert_eq!(
            reset_cli.json["cleanedTempFiles"],
            json!(["helm-stale.db.tmp"])
        );

        // Create two more backups to test list --full, delete --dry-run, --keep, and single delete
        let b2 = run_cli(&["--server", &base, "--json", "backup", "create"])
            .await
            .unwrap();
        let b2_name = b2.json["name"].as_str().unwrap().to_string();
        let b3 = run_cli(&["--server", &base, "--json", "backup", "create"])
            .await
            .unwrap();
        let b3_name = b3.json["name"].as_str().unwrap().to_string();

        let blist = run_cli(&["--server", &base, "backup", "list", "--full"])
            .await
            .unwrap();
        assert_eq!(blist.json.as_array().unwrap().len(), 3);
        assert!(blist.human.contains(&b1_name));
        assert!(blist.human.contains(&b2_name));
        assert!(blist.human.contains(&b3_name));

        // --dry-run --keep 2 leaves all 3 intact
        let dry_del = run_cli(&[
            "--server",
            &base,
            "--json",
            "backup",
            "delete",
            "--keep",
            "2",
            "--dry-run",
        ])
        .await
        .unwrap();
        assert_eq!(dry_del.json["wouldDelete"].as_array().unwrap().len(), 1);
        assert_eq!(
            run_cli(&["--server", &base, "--json", "backup", "list"])
                .await
                .unwrap()
                .json
                .as_array()
                .unwrap()
                .len(),
            3
        );

        // --keep 2 deletes oldest 1 backup
        let keep_del = run_cli(&[
            "--server", &base, "--json", "backup", "delete", "--keep", "2",
        ])
        .await
        .unwrap();
        assert_eq!(keep_del.json["deletedCount"], 1);
        assert_eq!(keep_del.json["keptCount"], 2);

        // --older-than 1h deletes 0 fresh backups, whereas future RFC3339 cutoff deletes 1 with --keep 1
        let older_none = run_cli(&[
            "--server",
            &base,
            "--json",
            "backup",
            "delete",
            "--older-than",
            "1h",
        ])
        .await
        .unwrap();
        assert_eq!(older_none.json["deletedCount"], 0);

        let future_ts = (Utc::now() + ChronoDuration::hours(1)).to_rfc3339();
        let older_keep = run_cli(&[
            "--server",
            &base,
            "--json",
            "backup",
            "delete",
            "--keep",
            "1",
            "--older-than",
            &future_ts,
        ])
        .await
        .unwrap();
        assert_eq!(older_keep.json["deletedCount"], 1);
        assert_eq!(older_keep.json["keptCount"], 1);

        // Single named delete removes the final remaining backup
        let remaining_list = run_cli(&["--server", &base, "--json", "backup", "list"])
            .await
            .unwrap();
        let last_name = remaining_list.json[0]["name"].as_str().unwrap().to_string();
        let single_del = run_cli(&["--server", &base, "--json", "backup", "delete", &last_name])
            .await
            .unwrap();
        assert_eq!(single_del.json["deletedCount"], 1);
        assert_eq!(
            run_cli(&["--server", &base, "--json", "backup", "list"])
                .await
                .unwrap()
                .json
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // Silence unused import warning for BackupRunState in test assertions
        let _ = BackupRunState::Idle;
        handle.abort();
    }

    #[tokio::test]
    async fn cli_account_reset_password_sso_providers_and_unlink() {
        let (dir, state, base, handle) = spawn_disposable_server().await;
        let owner_hash = helm_server::auth::hash_password("OwnerPass123!".into())
            .await
            .unwrap();
        let owner = state
            .db
            .create_initial_admin_user("owner", &owner_hash)
            .await
            .unwrap()
            .unwrap();
        let admin_key = state
            .db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "cli-admin".into(),
                    scope: helm_core::ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                Some(&owner.id),
            )
            .await
            .unwrap()
            .api_key;

        // 1. Create an SSO-only viewer via CLI (`--sso-only --sso google:viewer@example.test`)
        let created = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "user",
            "create",
            "sso-viewer",
            "--role",
            "viewer",
            "--sso-only",
            "--sso",
            "google:viewer@example.test",
        ])
        .await
        .unwrap();
        let uid = created.json["id"].as_str().unwrap().to_string();
        assert_eq!(created.json["role"], "viewer");
        assert_eq!(created.json["ssoOnly"], true);

        let lm = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "user",
            "login-methods",
            &uid,
        ])
        .await
        .unwrap();
        assert_eq!(lm.json["password"], false);
        assert_eq!(lm.json["ssoOnly"], true);
        assert_eq!(lm.json["pendingProviders"][0]["providerId"], "google");

        // 2. Add a second pending provider via `user login-methods --sso`, then unlink google via `sso unlink`
        run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "user",
            "login-methods",
            &uid,
            "--sso",
            "github:viewer@example.test",
        ])
        .await
        .unwrap();
        let after_unlink = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "sso",
            "unlink",
            "google",
            "--user",
            &uid,
        ])
        .await
        .unwrap();
        assert_eq!(after_unlink.json["pendingProviders"].as_array().unwrap().len(), 1);
        assert_eq!(after_unlink.json["pendingProviders"][0]["providerId"], "github");

        // Last-login-method protection: unlinking the final remaining provider fails!
        assert!(run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "sso",
            "unlink",
            "github",
            "--user",
            &uid,
        ])
        .await
        .is_err());

        // 3. Configure Google via `--credentials` JSON file + Entra via `--tenant` + check `sso list` & `sso providers`
        let google_json = dir.path().join("google-client.json");
        std::fs::write(
            &google_json,
            serde_json::json!({
                "web": {
                    "client_id": "cli-google-client",
                    "client_secret": "cli-google-secret",
                    "redirect_uris": [format!("{base}/api/v1/auth/sso/google/callback")]
                }
            })
            .to_string(),
        )
        .unwrap();
        let g_import = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "sso",
            "set",
            "google",
            "--credentials",
            &google_json.to_string_lossy(),
            "--enabled",
            "true",
        ])
        .await
        .unwrap();
        assert_eq!(g_import.json["applied"], true);
        assert_eq!(g_import.json["callbackMatched"], true);

        let entra_set = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "sso",
            "set",
            "entra",
            "--tenant",
            "organizations",
            "--client-id",
            "entra-cli-client",
            "--enabled",
            "true",
        ])
        .await
        .unwrap();
        assert_eq!(
            entra_set.json["effectiveIssuerUrl"],
            "https://login.microsoftonline.com/organizations/v2.0"
        );

        let sso_list = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "sso",
            "list",
        ])
        .await
        .unwrap();
        assert!(sso_list.json.get("requireVerifiedEmail").is_some());
        assert!(sso_list.json["providers"].as_array().unwrap().len() >= 4);

        let pub_sso = run_cli(&["--server", &base, "--json", "sso", "providers"])
            .await
            .unwrap();
        let pub_ids: Vec<&str> = pub_sso.json["providers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert!(pub_ids.contains(&"google"));
        assert!(pub_ids.contains(&"entra"));

        // 4. Issue temporary password for a local account via `user reset-password`
        let local_hash = helm_server::auth::hash_password("OldLocal123!".into())
            .await
            .unwrap();
        let local_user = state
            .db
            .create_user("local-op", &local_hash, helm_core::UserRole::Operator)
            .await
            .unwrap();
        let reset = run_cli(&[
            "--server",
            &base,
            "--api-key",
            &admin_key,
            "--json",
            "user",
            "reset-password",
            &local_user.id,
        ])
        .await
        .unwrap();
        assert_eq!(reset.json["mustChangePassword"], true);
        assert!(reset.json["temporaryPassword"].as_str().unwrap().len() >= 16);

        handle.abort();
    }
}
