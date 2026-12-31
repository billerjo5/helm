use std::collections::{BTreeMap, BTreeSet, HashSet};

use helm_core::{
    canonical_audio_codec, canonical_video_codec, default_container_filter, default_schedule,
    normalize_container_token, split_shell_args, AudioTranscodePolicy, BasicCommandMode,
    BasicProcessingFilter, CodecFilterMode, CodecFilterRule, CreateLibraryRequest, HealthCheckMode,
    HealthCheckPolicy, HwAccelPreference, MediaEngine, QuickHealthEngine, StagingExpireAction,
    TranscodeProfile, ORIGINAL_CONTAINER,
};
use serde_json::{Map, Value};

const SCHEDULE_SLOTS: usize = 168;
const DEFAULT_SCANNER_THREADS: u32 = 4;
const MIN_SCANNER_THREADS: u32 = 1;
const MAX_SCANNER_THREADS: u32 = 32;
const MAX_INTAKE_DELAY_SECS: u32 = 2_592_000;
const MIN_PRIORITY: i32 = -1000;
const MAX_PRIORITY: i32 = 1000;
const HOURLY_SCAN_INTERVAL_SECS: u64 = 3600;
const MAX_HANDBRAKE_PRESET_NAME_LEN: usize = 128;

#[derive(Debug, Clone)]
pub(super) struct Mapped {
    pub request: CreateLibraryRequest,
    pub requires_output: bool,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

/// Map a Tdarr library JSON object (3.01 `librarysettingsjsondb` or 3.13 export shape) and
/// optional Tdarr flow definitions (`flowsjsondb`) into a safe, staged, paused Helm
/// `CreateLibraryRequest` alongside explicit migration warnings and blockers.
///
/// The caller owns library IDs, duplicate name checks, path remapping/validation, and
/// opt-in handling when `blockers` is non-empty.
pub(super) fn map_library(library: &Value, flows: &[Value]) -> Result<Mapped, String> {
    let obj = library
        .as_object()
        .ok_or_else(|| "Tdarr library entry must be a JSON object.".to_string())?;

    let mut warnings = Vec::new();
    let mut blockers = Vec::new();

    let name = match get_trimmed_str(obj, "name") {
        Some(n) if !n.is_empty() => n,
        _ => {
            warnings.push(
                "Tdarr has no library name. Helm assigned a temporary name you can change after import."
                    .to_string(),
            );
            String::new()
        }
    };

    let source_paths = map_source_paths(obj, &mut warnings);
    let cache_dir = match get_trimmed_str(obj, "cache") {
        Some(c) if !c.is_empty() => c,
        _ => {
            warnings.push(
                "Tdarr library cache path is missing or empty; configure a cache directory before importing."
                    .to_string(),
            );
            String::new()
        }
    };

    if get_bool(obj, "isDirectoryLibrary") == Some(true) {
        blockers.push(
            "Tdarr 'isDirectoryLibrary' (directory-as-item mode) is not supported in Helm, which indexes individual media files."
                .to_string(),
        );
    }

    let requires_output = get_bool(obj, "folderToFolderConversion").unwrap_or(false);
    let output_dir = requires_output
        .then(|| map_output_dir(obj, &mut warnings))
        .flatten();
    let container_filter = map_container_filter(obj, &mut warnings);
    let exclude_patterns = map_exclude_patterns(obj, &mut warnings);

    let (scan_interval_secs, intake_delay_secs, skip_hardlinks, scanner_threads) =
        map_scan_settings(obj, &mut warnings);

    if get_bool(obj, "processLibrary") == Some(true) {
        warnings.push(
            "Tdarr had processLibrary enabled, but imported libraries are forced paused and staged for safety; review settings before unpausing."
                .to_string(),
        );
    }

    let priority = map_priority(obj, &mut warnings);
    let schedule = map_schedule(obj, &mut warnings);
    let health_policy = map_health_policy(obj, &mut warnings);
    let health_check_mode: HealthCheckMode = health_policy.effective_mode();
    let health_check_gpu = health_policy.effective_gpu();

    let mut transcode_profile = map_processing(obj, flows, &mut warnings, &mut blockers);

    if !blockers.is_empty() && transcode_profile.enabled {
        transcode_profile.enabled = false;
    }

    transcode_profile.normalize();
    if let Err(err) = transcode_profile.validate() {
        blockers.push(format!(
            "Mapped transcode profile failed validation ({err}); transcoding has been disabled."
        ));
        transcode_profile = disabled_transcode_profile();
    }

    let request = CreateLibraryRequest {
        name,
        source_paths,
        cache_dir,
        output_dir,
        container_filter,
        exclude_patterns,
        // Forced safe defaults on every imported library:
        folder_watch: false,
        scan_interval_secs,
        intake_delay_secs,
        skip_hardlinks,
        scan_on_start: false,
        scanner_threads,
        paused: true,
        staging_mode: true,
        max_staged_files: 0,
        min_cache_free_mib: 0,
        staging_auto_expire_hours: 0,
        staging_expire_action: StagingExpireAction::Reject,
        quarantine_dir: None,
        auto_quarantine_corrupted: false,
        schedule,
        health_check_mode,
        health_check_gpu,
        health_check_policy: Some(health_policy),
        transcode_profile,
        flow_id: None,
        priority,
        queue_order: None,
        required_node_tags: Vec::new(),
        variables: BTreeMap::new(),
    };

    Ok(Mapped {
        request,
        requires_output,
        warnings,
        blockers,
    })
}

fn disabled_transcode_profile() -> TranscodeProfile {
    TranscodeProfile {
        bilingual_episode: false,
        enabled: false,
        engine: MediaEngine::Ffmpeg,
        command_mode: BasicCommandMode::Structured,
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
        input_args: Vec::new(),
        extra_args: Vec::new(),
        handbrake_preset: None,
        handbrake_preset_json: None,
        mkv_keep_languages: Vec::new(),
        filter: BasicProcessingFilter::default(),
        audio_policy: AudioTranscodePolicy::default(),
    }
}

fn map_source_paths(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    match obj.get("folder") {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    if !out.iter().any(|existing| existing == s) {
                        out.push(s.to_string());
                    }
                }
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => {
            warnings
                .push("Tdarr 'folder' field has an unexpected type and was ignored.".to_string());
        }
    }
    if out.is_empty() {
        warnings.push(
            "Tdarr library source 'folder' is missing or empty; configure a source path before importing."
                .to_string(),
        );
    }
    out
}

fn map_output_dir(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> Option<String> {
    if get_bool(obj, "folderToFolderConversionDeleteSource") == Some(true) {
        warnings.push(
            "Tdarr had folderToFolderConversionDeleteSource enabled; Helm never deletes source files when outputDir is set."
                .to_string(),
        );
    }
    if get_bool(obj, "folderToFolderRecordHistory") == Some(false) {
        warnings.push(
            "Tdarr had folderToFolderRecordHistory disabled; Helm always records processed file history in its database."
                .to_string(),
        );
    }
    if get_bool(obj, "copyIfConditionsMet") == Some(true) {
        warnings.push(
            "Tdarr had copyIfConditionsMet enabled; Helm does not copy skipped or already-compliant files into outputDir."
                .to_string(),
        );
    }

    match get_trimmed_str(obj, "output") {
        Some(path) if !path.is_empty() => Some(path),
        _ => {
            warnings.push(
                "Choose a separate output folder to preserve Tdarr folder-to-folder conversion."
                    .to_string(),
            );
            None
        }
    }
}

fn map_container_filter(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> Vec<String> {
    let raw_items = match obj.get("containerFilter") {
        Some(Value::String(s)) => s
            .split(|c| matches!(c, ',' | '\n' | '\r'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Some(Value::Null) | None => {
            warnings.push(
                "Tdarr 'containerFilter' is missing; defaulted to Helm's standard media container list."
                    .to_string(),
            );
            return default_container_filter();
        }
        Some(_) => {
            warnings.push(
                "Tdarr 'containerFilter' has an unexpected type; defaulted to Helm's standard media container list."
                    .to_string(),
            );
            return default_container_filter();
        }
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut dropped = 0usize;

    for raw in raw_items {
        let token = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        let valid = !token.is_empty()
            && token.len() <= 10
            && token.chars().all(|c| c.is_ascii_alphanumeric())
            && token != ORIGINAL_CONTAINER;
        if !valid {
            dropped += 1;
            continue;
        }
        if seen.insert(token.clone()) {
            out.push(token);
        }
    }

    if dropped > 0 {
        warnings.push(format!(
            "Dropped {dropped} invalid container extension(s) from Tdarr containerFilter."
        ));
    }
    if out.is_empty() {
        warnings.push(
            "Tdarr 'containerFilter' had no valid extensions; defaulted to Helm's standard media container list."
                .to_string(),
        );
        return default_container_filter();
    }
    out
}

fn map_exclude_patterns(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> Vec<String> {
    let raw_items = match obj.get("foldersToIgnore") {
        Some(Value::String(s)) => s
            .split(|c| matches!(c, ',' | '\n' | '\r'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Some(Value::Null) | None => Vec::new(),
        Some(_) => {
            warnings.push(
                "Tdarr 'foldersToIgnore' has an unexpected type and was ignored.".to_string(),
            );
            Vec::new()
        }
    };

    let mut out = Vec::new();
    let mut seen_lower = HashSet::new();
    let mut dropped_control = 0usize;

    for item in raw_items {
        if item.chars().any(char::is_control) {
            dropped_control += 1;
            continue;
        }
        let lower = item.to_ascii_lowercase();
        if seen_lower.insert(lower) {
            out.push(item);
        }
    }

    if dropped_control > 0 {
        warnings.push(format!(
            "Dropped {dropped_control} invalid foldersToIgnore entry containing control characters."
        ));
    }

    if !out.is_empty() && get_bool(obj, "foldersToIgnoreCaseInsensitive") == Some(false) {
        warnings.push(
            "Tdarr 'foldersToIgnore' was case-sensitive; Helm excludePatterns always match case-insensitively."
                .to_string(),
        );
    }

    out
}

fn map_scan_settings(
    obj: &Map<String, Value>,
    warnings: &mut Vec<String>,
) -> (u64, u32, bool, u32) {
    if get_bool(obj, "folderWatching") == Some(true) {
        let interval_note = get_i64(obj, "folderWatchScanInterval")
            .filter(|&v| v > 0)
            .map(|v| {
                format!(" (Tdarr polling interval {v}s is not used by Helm's native FS watcher)")
            })
            .unwrap_or_default();
        warnings.push(format!(
            "Tdarr folderWatching was enabled, but folderWatch is forced off on import for safety{interval_note}."
        ));
    }

    if get_bool(obj, "scanOnStart") == Some(true) {
        warnings.push(
            "Tdarr scanOnStart was enabled, but scanOnStart is forced off on import for safety."
                .to_string(),
        );
    }

    let scan_interval_secs = if get_bool(obj, "scheduledScanFindNew") == Some(true) {
        HOURLY_SCAN_INTERVAL_SECS
    } else {
        0
    };

    let intake_delay_secs = if get_bool(obj, "holdNewFiles") == Some(true) {
        // Tdarr stores `holdFor` in seconds; `holdForDisplayUnit` is UI display-only.
        match get_f64(obj, "holdFor") {
            Some(v) if v >= 0.0 => {
                let rounded = v.round();
                if rounded > f64::from(MAX_INTAKE_DELAY_SECS) {
                    warnings.push(format!(
                        "Tdarr holdFor ({rounded:.0}s) exceeds Helm's 30-day maximum; clamped to {MAX_INTAKE_DELAY_SECS}s."
                    ));
                    MAX_INTAKE_DELAY_SECS
                } else {
                    rounded as u32
                }
            }
            Some(_) => {
                warnings.push(
                    "Tdarr holdFor is negative while holdNewFiles is enabled; intakeDelaySecs set to 0."
                        .to_string(),
                );
                0
            }
            None => {
                warnings.push(
                    "Tdarr holdNewFiles is enabled, but holdFor is missing or non-numeric; intakeDelaySecs set to 0."
                        .to_string(),
                );
                0
            }
        }
    } else {
        0
    };

    let skip_hardlinks = get_bool(obj, "filterHardlinked").unwrap_or(false);

    let scanner_threads = match obj.get("scannerThreadCount") {
        None | Some(Value::Null) => DEFAULT_SCANNER_THREADS,
        Some(_) => match get_i64(obj, "scannerThreadCount") {
            Some(v) if v < i64::from(MIN_SCANNER_THREADS) => {
                warnings.push(format!(
                    "Tdarr scannerThreadCount ({v}) is below Helm's minimum; clamped to {MIN_SCANNER_THREADS}."
                ));
                MIN_SCANNER_THREADS
            }
            Some(v) if v > i64::from(MAX_SCANNER_THREADS) => {
                warnings.push(format!(
                    "Tdarr scannerThreadCount ({v}) exceeds Helm's maximum; clamped to {MAX_SCANNER_THREADS}."
                ));
                MAX_SCANNER_THREADS
            }
            Some(v) => v as u32,
            None => {
                warnings.push(format!(
                    "Tdarr scannerThreadCount is invalid; defaulted to {DEFAULT_SCANNER_THREADS}."
                ));
                DEFAULT_SCANNER_THREADS
            }
        },
    };

    if has_non_empty_text(obj, "filterCodecsSkip") {
        warnings.push(
            "Tdarr scan-level 'filterCodecsSkip' has no direct scan-filter equivalent in Helm; configure codec exclusions in processing filters if needed."
                .to_string(),
        );
    }
    if has_non_empty_text(obj, "filterContainersSkip") {
        warnings.push(
            "Tdarr scan-level 'filterContainersSkip' is not automatically applied; remove excluded extensions from Helm's containerFilter if needed."
                .to_string(),
        );
    }
    if has_non_empty_text(obj, "filterResolutionsSkip") {
        warnings.push(
            "Tdarr scan-level 'filterResolutionsSkip' has no direct scan-filter equivalent in Helm; configure resolution bounds in processing filters or a Flow if needed."
                .to_string(),
        );
    }

    let mut unsupported_scanners = Vec::new();
    if get_bool(obj, "exifToolScan") == Some(true) {
        unsupported_scanners.push("exifToolScan");
    }
    if get_bool(obj, "mediaInfoScan") == Some(true) {
        unsupported_scanners.push("mediaInfoScan");
    }
    if get_bool(obj, "ffprobeShowData") == Some(true) {
        unsupported_scanners.push("ffprobeShowData");
    }
    if !unsupported_scanners.is_empty() {
        warnings.push(format!(
            "Tdarr scanner metadata options ({}) are not used by Helm; Helm probes media streams with ffprobe.",
            unsupported_scanners.join(", ")
        ));
    }
    if get_bool(obj, "closedCaptionScan") == Some(true) {
        warnings.push(
            "Tdarr closedCaptionScan was enabled; Helm detects closed captions via ffprobe rather than running an extra scan pass."
                .to_string(),
        );
    }

    (
        scan_interval_secs,
        intake_delay_secs,
        skip_hardlinks,
        scanner_threads,
    )
}

fn map_priority(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> i32 {
    match obj.get("priority") {
        None | Some(Value::Null) => 0,
        Some(_) => match get_i64(obj, "priority") {
            Some(v) if v < i64::from(MIN_PRIORITY) => {
                warnings.push(format!(
                    "Tdarr priority ({v}) is below Helm's minimum; clamped to {MIN_PRIORITY}."
                ));
                MIN_PRIORITY
            }
            Some(v) if v > i64::from(MAX_PRIORITY) => {
                warnings.push(format!(
                    "Tdarr priority ({v}) exceeds Helm's maximum; clamped to {MAX_PRIORITY}."
                ));
                MAX_PRIORITY
            }
            Some(v) => v as i32,
            None => {
                warnings.push("Tdarr priority is non-numeric; defaulted to 0.".to_string());
                0
            }
        },
    }
}

fn map_schedule(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> Vec<bool> {
    let Some(raw) = obj.get("schedule") else {
        warnings.push(
            "Tdarr schedule is missing; defaulted to all 168 hourly slots enabled (library remains paused)."
                .to_string(),
        );
        return default_schedule();
    };
    if raw.is_null() {
        warnings.push(
            "Tdarr schedule is null; defaulted to all 168 hourly slots enabled (library remains paused)."
                .to_string(),
        );
        return default_schedule();
    }
    let Some(arr) = raw.as_array() else {
        warnings.push(
            "Tdarr schedule is not an array; defaulted to all 168 hourly slots enabled (library remains paused)."
                .to_string(),
        );
        return default_schedule();
    };

    if arr.len() == SCHEDULE_SLOTS && arr.iter().all(Value::is_boolean) {
        return arr.iter().map(|v| v.as_bool().unwrap_or(false)).collect();
    }

    // First try day:hour `_id`-addressed objects (Tdarr 3.01 / 3.13 format: "Sun:00-01" .. "Sat:23-00").
    let mut addressed = vec![false; SCHEDULE_SLOTS];
    let mut seen_slots = vec![false; SCHEDULE_SLOTS];
    let mut addressed_count = 0usize;
    let mut duplicate_slots = 0usize;

    for item in arr {
        let Some(item_obj) = item.as_object() else {
            continue;
        };
        let Some(slot_id) = item_obj.get("_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(slot) = parse_tdarr_schedule_slot_id(slot_id) else {
            continue;
        };
        let checked = get_bool(item_obj, "checked").unwrap_or(false);
        if seen_slots[slot] {
            duplicate_slots += 1;
        } else {
            seen_slots[slot] = true;
            addressed_count += 1;
        }
        addressed[slot] = checked;
    }

    if addressed_count == SCHEDULE_SLOTS && duplicate_slots == 0 && arr.len() == SCHEDULE_SLOTS {
        return addressed;
    }
    if addressed_count > 0 {
        let missing = SCHEDULE_SLOTS - addressed_count;
        warnings.push(format!(
            "Tdarr schedule had {addressed_count}/168 recognized day-hour slots (missing={missing}, duplicates={duplicate_slots}); unrecognized slots set to disabled."
        ));
        return addressed;
    }

    // Fallback: positional 168-object array (older Tdarr format where `_id` is "00-01" without day prefix).
    if arr.len() == SCHEDULE_SLOTS {
        let mut positional = Vec::with_capacity(SCHEDULE_SLOTS);
        let mut all_valid = true;
        for item in arr {
            if let Some(checked) = item.as_object().and_then(|o| get_bool(o, "checked")) {
                positional.push(checked);
            } else {
                all_valid = false;
                break;
            }
        }
        if all_valid {
            return positional;
        }
    }

    warnings.push(format!(
        "Tdarr schedule could not be parsed (len={}); defaulted to all 168 hourly slots enabled (library remains paused).",
        arr.len()
    ));
    default_schedule()
}

fn parse_tdarr_schedule_slot_id(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    let (day_part, hour_part) = trimmed.split_once(':')?;
    let day: usize = match day_part.trim().to_ascii_lowercase().as_str() {
        "sun" | "sunday" => 0,
        "mon" | "monday" => 1,
        "tue" | "tues" | "tuesday" => 2,
        "wed" | "wednesday" => 3,
        "thu" | "thur" | "thurs" | "thursday" => 4,
        "fri" | "friday" => 5,
        "sat" | "saturday" => 6,
        _ => return None,
    };
    let (start_str, end_str) = hour_part.trim().split_once('-')?;
    let start: usize = start_str.trim().parse().ok()?;
    let end: usize = end_str.trim().parse().ok()?;
    if start >= 24 || (end != (start + 1) % 24 && end != start + 1) {
        return None;
    }
    Some(day * 24 + start)
}

fn map_health_policy(obj: &Map<String, Value>, warnings: &mut Vec<String>) -> HealthCheckPolicy {
    let process_health = get_bool(obj, "processHealthChecks");
    let handbrake_scan = get_bool(obj, "handbrakescan");
    let ffmpeg_scan = get_bool(obj, "ffmpegscan");

    let disabled_policy = HealthCheckPolicy {
        enabled: false,
        quick_enabled: false,
        thorough_enabled: false,
        quick_engine: QuickHealthEngine::Ffprobe,
        allow_cpu_workers: true,
        allow_gpu_workers: false,
        gpu_fallback_to_cpu: true,
    };

    if process_health == Some(false) {
        return disabled_policy;
    }

    let quick = handbrake_scan.unwrap_or(false);
    let thorough = ffmpeg_scan.unwrap_or(false);

    if !quick && !thorough {
        if process_health == Some(true) {
            warnings.push(
                "Tdarr processHealthChecks is enabled, but neither handbrakescan nor ffmpegscan is enabled; health checks disabled."
                    .to_string(),
            );
        } else if process_health.is_none() && handbrake_scan.is_none() && ffmpeg_scan.is_none() {
            warnings.push(
                "Tdarr health check fields are missing; health checks defaulted to off."
                    .to_string(),
            );
        }
        return disabled_policy;
    }

    let policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: quick,
        thorough_enabled: thorough,
        quick_engine: if quick {
            QuickHealthEngine::Handbrake
        } else {
            QuickHealthEngine::Ffprobe
        },
        allow_cpu_workers: true,
        allow_gpu_workers: false,
        gpu_fallback_to_cpu: true,
    };

    debug_assert!(policy.validate().is_ok());
    debug_assert_ne!(policy.effective_mode(), HealthCheckMode::Off);
    policy
}

fn map_processing(
    obj: &Map<String, Value>,
    flows: &[Value],
    warnings: &mut Vec<String>,
    blockers: &mut Vec<String>,
) -> TranscodeProfile {
    let mut profile = disabled_transcode_profile();

    let process_transcodes = get_bool(obj, "processTranscodes");
    let dm = obj.get("decisionMaker").and_then(Value::as_object);

    if obj.get("decisionMaker").is_some() && !obj["decisionMaker"].is_null() && dm.is_none() {
        blockers.push(
            "Tdarr 'decisionMaker' field is not a JSON object; transcoding disabled to avoid unintended encoding."
                .to_string(),
        );
        return profile;
    }

    let settings_flows = dm
        .and_then(|d| get_bool(d, "settingsFlows"))
        .unwrap_or(false);
    let settings_plugin = dm
        .and_then(|d| get_bool(d, "settingsPlugin"))
        .unwrap_or(false);
    let settings_video = dm
        .and_then(|d| get_bool(d, "settingsVideo"))
        .unwrap_or(false);
    let settings_audio = dm
        .and_then(|d| get_bool(d, "settingsAudio"))
        .unwrap_or(false);

    let active_mode_count = usize::from(settings_flows)
        + usize::from(settings_plugin)
        + usize::from(settings_video)
        + usize::from(settings_audio);

    if active_mode_count > 1 {
        warnings.push(
            "Tdarr decisionMaker has multiple processing modes enabled simultaneously; transcoding will remain disabled unless resolved."
                .to_string(),
        );
    }

    if settings_flows {
        blockers.push(describe_flow_blocker(obj, flows));
    }

    if settings_plugin {
        blockers.push(describe_classic_plugin_blocker(obj));
    }

    if settings_audio {
        if let Some(d) = dm {
            let _ = map_decision_maker_audio_filter(d, &mut profile.filter, warnings);
        }
        blockers.push(
            "Tdarr Basic Audio transcoding relies on raw CLI preset arguments and cannot be provably mapped to Helm's structured AudioTranscodePolicy. Configure audio processing manually in Helm or opt in to import library settings only."
                .to_string(),
        );
    }

    if settings_video {
        let mut video_filter_ok = true;
        if let Some(d) = dm {
            video_filter_ok =
                map_decision_maker_video_filter(d, &mut profile.filter, warnings, blockers);
        }

        if !settings_flows && !settings_plugin && !settings_audio {
            map_basic_video_profile(
                obj,
                process_transcodes,
                video_filter_ok,
                &mut profile,
                warnings,
                blockers,
            );
        } else {
            blockers.push(
                "Tdarr Basic Video mode is combined with unsupported processing modes; transcoding disabled."
                    .to_string(),
            );
        }
    }

    if active_mode_count == 0 {
        // No explicit decisionMaker mode enabled. Check for implicit flow/classic references or unknown state.
        let flow_id_present = has_non_empty_text(obj, "flowId");
        let checked_plugins = count_checked_plugins(obj);

        if process_transcodes == Some(false) {
            // Explicitly disabled in Tdarr and no active mode flag -> clean disabled import.
            if dm.is_none() && flow_id_present {
                blockers.push(describe_flow_blocker(obj, flows));
            } else if dm.is_none() && checked_plugins > 0 {
                blockers.push(describe_classic_plugin_blocker(obj));
            }
        } else if dm.is_none() && flow_id_present {
            blockers.push(describe_flow_blocker(obj, flows));
        } else if dm.is_none() && checked_plugins > 0 {
            blockers.push(describe_classic_plugin_blocker(obj));
        } else if process_transcodes == Some(true) {
            blockers.push(
                "Tdarr has processTranscodes enabled, but no supported decisionMaker processing mode is active; transcoding disabled to prevent unintended default encoding."
                    .to_string(),
            );
        } else {
            warnings.push(
                "Tdarr processing mode is unspecified or disabled; transcoding remains disabled."
                    .to_string(),
            );
        }
    }

    profile
}

fn map_basic_video_profile(
    obj: &Map<String, Value>,
    process_transcodes: Option<bool>,
    video_filter_ok: bool,
    profile: &mut TranscodeProfile,
    warnings: &mut Vec<String>,
    blockers: &mut Vec<String>,
) {
    let use_handbrake = get_bool(obj, "handbrake").unwrap_or(false);
    let use_ffmpeg = get_bool(obj, "ffmpeg").unwrap_or(false);

    if use_handbrake && use_ffmpeg {
        blockers.push(
            "Tdarr Basic Video mode has both handbrake and ffmpeg enabled; engine selection is ambiguous and cannot be safely migrated."
                .to_string(),
        );
        return;
    }

    if !use_handbrake && !use_ffmpeg {
        blockers.push(
            "Tdarr Basic Video mode has neither handbrake nor ffmpeg enabled; transcoding disabled to prevent unintended default encoding."
                .to_string(),
        );
        return;
    }

    if use_ffmpeg {
        blockers.push(
            "Tdarr Basic FFmpeg mode uses raw CLI arguments in 'preset', which are not imported automatically for safety. Configure Helm's structured FFmpeg transcode profile manually or opt in to import library settings only."
                .to_string(),
        );
        return;
    }

    // Basic HandBrake video mode: provably compatible ONLY when container is a HandBrake-supported
    // container and `preset` is strictly a single safe `-Z <name>` / `--preset <name>` selector
    // with zero custom arguments or external preset files.
    let raw_container = get_trimmed_str(obj, "container").unwrap_or_default();
    let norm_container = normalize_container_token(&raw_container);
    let handbrake_container_supported =
        matches!(norm_container.as_str(), "mkv" | "mp4" | "m4v" | "webm");
    if !handbrake_container_supported {
        blockers.push(
            "Tdarr Basic HandBrake target container is missing or not provably supported by Helm's HandBrakeCLI runner (supported: mkv, mp4, m4v, webm)."
                .to_string(),
        );
        return;
    }

    let raw_preset = match obj.get("preset").and_then(Value::as_str) {
        Some(s) => s,
        None => {
            blockers.push(
                "Tdarr Basic HandBrake 'preset' is missing or not a string; transcoding disabled."
                    .to_string(),
            );
            return;
        }
    };

    let preset_name = match parse_safe_handbrake_preset(raw_preset) {
        Ok(name) => name,
        Err(reason) => {
            blockers.push(format!(
                "Tdarr Basic HandBrake preset cannot be imported automatically: {reason}. Configure Helm transcoding manually or opt in to import library settings only."
            ));
            return;
        }
    };

    if !video_filter_ok {
        return;
    }

    profile.engine = MediaEngine::Handbrake;
    profile.command_mode = BasicCommandMode::PresetOnly;
    profile.target_container = norm_container;
    profile.handbrake_preset = Some(preset_name);
    profile.handbrake_preset_json = None;
    profile.input_args.clear();
    profile.extra_args.clear();
    profile.skip_if_already_target_codec = false;
    profile.reject_if_larger = true;

    match process_transcodes {
        Some(true) => {
            profile.enabled = true;
        }
        Some(false) => {
            profile.enabled = false;
        }
        None => {
            profile.enabled = false;
            warnings.push(
                "Tdarr 'processTranscodes' flag is missing; mapped Basic HandBrake preset but kept transcoding disabled for safety."
                    .to_string(),
            );
        }
    }
}

fn parse_safe_handbrake_preset(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("preset string is empty".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("preset string contains control characters".to_string());
    }

    let tokens = split_shell_args(trimmed)
        .map_err(|_| "preset string has invalid quoting or escape syntax".to_string())?;

    let candidate = match tokens.as_slice() {
        [flag, name] if flag == "-Z" || flag == "--preset" => name.as_str(),
        [single] => single.strip_prefix("--preset=").ok_or_else(|| {
            "contains custom HandBrake CLI arguments beyond a single -Z/--preset selector"
                .to_string()
        })?,
        _ => {
            return Err(
                "contains custom HandBrake CLI arguments beyond a single -Z/--preset selector"
                    .to_string(),
            );
        }
    };

    if candidate.is_empty() || candidate.trim() != candidate {
        return Err(
            "HandBrake preset name is empty or has leading/trailing whitespace".to_string(),
        );
    }
    if candidate.len() > MAX_HANDBRAKE_PRESET_NAME_LEN {
        return Err("HandBrake preset name exceeds maximum allowed length".to_string());
    }
    if candidate.starts_with('-') {
        return Err("HandBrake preset name must not start with '-'".to_string());
    }
    if candidate.contains("..") {
        return Err(
            "HandBrake preset name contains disallowed path traversal sequence".to_string(),
        );
    }
    if !candidate.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, ' ' | '-' | '_' | '.' | '/' | '(' | ')' | ',' | '+' | ':')
    }) {
        return Err("HandBrake preset name contains disallowed characters".to_string());
    }

    Ok(candidate.to_string())
}

fn map_decision_maker_video_filter(
    dm: &Map<String, Value>,
    filter: &mut BasicProcessingFilter,
    warnings: &mut Vec<String>,
    blockers: &mut Vec<String>,
) -> bool {
    let mut ok = true;

    let exclude_switch = get_bool(dm, "videoExcludeSwitch").unwrap_or(true);
    filter.video_codecs_mode = if exclude_switch {
        CodecFilterMode::Exclude
    } else {
        CodecFilterMode::Include
    };

    // Older exports use a single list for both modes.
    let legacy = dm.get("video_codec_names_exclude");
    let codec_array = if exclude_switch {
        legacy
    } else {
        dm.get("video_codec_names_include").or(legacy)
    };

    if let Some(val) = codec_array {
        let (rules, invalid_count) = parse_codec_rules(val, false);
        filter.video_codecs = rules;
        if invalid_count > 0 {
            ok = false;
            blockers.push(format!(
                "Tdarr video codec filter contains {invalid_count} invalid codec rule(s); transcoding disabled to prevent mismatched filtering."
            ));
        }
    }

    if filter.video_codecs_mode == CodecFilterMode::Include
        && !filter.video_codecs.iter().any(|r| r.enabled)
    {
        warnings.push(
            "Tdarr video codec filter is in include mode with no enabled codecs; no video files will match until codecs are enabled."
                .to_string(),
        );
    }

    match parse_mb_range(
        dm.get("video_size_range_include"),
        "video_size_range_include",
    ) {
        Ok((min_mb, max_mb)) => {
            filter.video_size_min_mb = min_mb;
            filter.video_size_max_mb = max_mb;
        }
        Err(msg) => {
            ok = false;
            blockers.push(msg);
        }
    }

    match parse_u32_range(
        dm.get("video_height_range_include"),
        "video_height_range_include",
    ) {
        Ok((min_h, max_h)) => {
            filter.video_height_min = min_h;
            filter.video_height_max = max_h;
        }
        Err(msg) => {
            ok = false;
            blockers.push(msg);
        }
    }

    match parse_u32_range(
        dm.get("video_width_range_include"),
        "video_width_range_include",
    ) {
        Ok((min_w, max_w)) => {
            filter.video_width_min = min_w;
            filter.video_width_max = max_w;
        }
        Err(msg) => {
            ok = false;
            blockers.push(msg);
        }
    }

    ok
}

fn map_decision_maker_audio_filter(
    dm: &Map<String, Value>,
    filter: &mut BasicProcessingFilter,
    warnings: &mut Vec<String>,
) -> bool {
    let mut ok = true;

    let exclude_switch = get_bool(dm, "audioExcludeSwitch").unwrap_or(true);
    filter.audio_codecs_mode = if exclude_switch {
        CodecFilterMode::Exclude
    } else {
        CodecFilterMode::Include
    };

    // Older exports use a single list for both modes.
    let legacy = dm.get("audio_codec_names_exclude");
    let codec_array = if exclude_switch {
        legacy
    } else {
        dm.get("audio_codec_names_include").or(legacy)
    };

    if let Some(val) = codec_array {
        let (rules, invalid_count) = parse_codec_rules(val, true);
        filter.audio_codecs = rules;
        if invalid_count > 0 {
            ok = false;
            warnings.push(format!(
                "Skipped {invalid_count} invalid Tdarr audio codec filter rule(s)."
            ));
        }
    }

    match parse_mb_range(
        dm.get("audio_size_range_include"),
        "audio_size_range_include",
    ) {
        Ok((min_mb, max_mb)) => {
            filter.audio_size_min_mb = min_mb;
            filter.audio_size_max_mb = max_mb;
        }
        Err(msg) => {
            ok = false;
            warnings.push(msg);
        }
    }

    ok
}

fn parse_codec_rules(val: &Value, is_audio: bool) -> (Vec<CodecFilterRule>, usize) {
    let Some(arr) = val.as_array() else {
        return (Vec::new(), usize::from(!val.is_null()));
    };

    let mut rules = Vec::new();
    let mut seen = HashSet::new();
    let mut invalid = 0usize;

    for item in arr {
        let Some(item_obj) = item.as_object() else {
            invalid += 1;
            continue;
        };
        let Some(enabled) = get_bool(item_obj, "checked") else {
            invalid += 1;
            continue;
        };
        let Some(raw_codec) = item_obj.get("codec").and_then(Value::as_str) else {
            if enabled {
                invalid += 1;
            }
            continue;
        };
        if raw_codec.trim().is_empty() && !enabled {
            continue;
        }
        let canonical = if is_audio {
            canonical_audio_codec(raw_codec)
        } else {
            canonical_video_codec(raw_codec)
        };
        let valid = !canonical.is_empty()
            && canonical.len() <= 32
            && canonical
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        if !valid {
            invalid += 1;
            continue;
        }
        if seen.insert(canonical.clone()) {
            rules.push(CodecFilterRule {
                codec: canonical,
                enabled,
                comment: None,
            });
        } else if enabled {
            if let Some(existing) = rules.iter_mut().find(|r| r.codec == canonical) {
                existing.enabled = true;
            }
        }
    }

    (rules, invalid)
}

fn parse_mb_range(
    val: Option<&Value>,
    field_name: &str,
) -> Result<(Option<f64>, Option<f64>), String> {
    let Some(v) = val else {
        return Ok((None, None));
    };
    if v.is_null() {
        return Ok((None, None));
    }
    let Some(obj) = v.as_object() else {
        return Err(format!(
            "Tdarr '{field_name}' is not an object; cannot safely apply size bounds."
        ));
    };

    let min_raw = match obj.get("min") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            get_f64(obj, "min")
                .ok_or_else(|| format!("Tdarr '{field_name}.min' is not a valid finite number."))?,
        ),
    };
    let max_raw = match obj.get("max") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            get_f64(obj, "max")
                .ok_or_else(|| format!("Tdarr '{field_name}.max' is not a valid finite number."))?,
        ),
    };

    if let Some(lo) = min_raw {
        if lo < 0.0 {
            return Err(format!("Tdarr '{field_name}.min' cannot be negative."));
        }
    }
    if let Some(hi) = max_raw {
        if hi < 0.0 {
            return Err(format!("Tdarr '{field_name}.max' cannot be negative."));
        }
    }
    if let (Some(lo), Some(hi)) = (min_raw, max_raw) {
        if lo > hi {
            return Err(format!(
                "Tdarr '{field_name}' minimum ({lo}) exceeds maximum ({hi})."
            ));
        }
    }

    let min_out = min_raw.filter(|&lo| lo > 0.0);
    Ok((min_out, max_raw))
}

fn parse_u32_range(
    val: Option<&Value>,
    field_name: &str,
) -> Result<(Option<u32>, Option<u32>), String> {
    let Some(v) = val else {
        return Ok((None, None));
    };
    if v.is_null() {
        return Ok((None, None));
    }
    let Some(obj) = v.as_object() else {
        return Err(format!(
            "Tdarr '{field_name}' is not an object; cannot safely apply dimension bounds."
        ));
    };

    let parse_u32_bound = |key: &str| -> Result<Option<u32>, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(_) => {
                let n = get_i64(obj, key)
                    .ok_or_else(|| format!("Tdarr '{field_name}.{key}' is not a valid integer."))?;
                if n < 0 || n > i64::from(u32::MAX) {
                    return Err(format!(
                        "Tdarr '{field_name}.{key}' ({n}) is outside the valid range."
                    ));
                }
                Ok(Some(n as u32))
            }
        }
    };

    let min_raw = parse_u32_bound("min")?;
    let max_raw = parse_u32_bound("max")?;

    if let (Some(lo), Some(hi)) = (min_raw, max_raw) {
        if lo > hi {
            return Err(format!(
                "Tdarr '{field_name}' minimum ({lo}) exceeds maximum ({hi})."
            ));
        }
    }

    let min_out = min_raw.filter(|&lo| lo > 0);
    Ok((min_out, max_raw))
}

fn describe_flow_blocker(obj: &Map<String, Value>, flows: &[Value]) -> String {
    let flow_id = get_trimmed_str(obj, "flowId").unwrap_or_default();
    if flow_id.is_empty() {
        return "Tdarr Flow mode is enabled with no flowId assigned; Tdarr Flows are not automatically migrated. Recreate the workflow in Helm or opt in to import library settings only."
            .to_string();
    }

    let matched = flows.iter().find_map(|f| {
        let f_obj = f.as_object()?;
        let id = get_trimmed_str(f_obj, "_id")?;
        (id == flow_id).then_some(f_obj)
    });

    let Some(flow_obj) = matched else {
        return "Tdarr Flow assignment is not automatically migrated (assigned flow definition was not found in the supplied flows table). Recreate the workflow in Helm or opt in to import library settings only."
            .to_string();
    };

    let plugins = flow_obj
        .get("flowPlugins")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let edges_count = flow_obj
        .get("flowEdges")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);

    let mut code_or_cli_types = BTreeSet::new();
    let mut local_plugin_count = 0usize;

    for plugin in plugins {
        let Some(p_obj) = plugin.as_object() else {
            continue;
        };
        if let Some(repo) = get_trimmed_str(p_obj, "sourceRepo") {
            if !repo.is_empty() && !repo.eq_ignore_ascii_case("Community") {
                local_plugin_count += 1;
            }
        }
        if let Some(pname) = get_trimmed_str(p_obj, "pluginName") {
            if is_high_risk_flow_plugin_name(&pname) && is_safe_identifier(&pname) {
                code_or_cli_types.insert(pname);
            }
        }
    }

    let mut details = vec![format!(
        "{} plugin(s), {} edge(s)",
        plugins.len(),
        edges_count
    )];
    if local_plugin_count > 0 {
        details.push(format!(
            "{local_plugin_count} non-Community/local plugin(s)"
        ));
    }
    if !code_or_cli_types.is_empty() {
        let listed: Vec<&str> = code_or_cli_types
            .iter()
            .take(8)
            .map(String::as_str)
            .collect();
        details.push(format!(
            "code/CLI/classic plugin type(s): {}",
            listed.join(", ")
        ));
    }

    format!(
        "Tdarr Flow assignment is not automatically migrated ({}). Flow code, CLI commands, and plugin inputs are never imported. Recreate the workflow in Helm or opt in to import library settings only.",
        details.join("; ")
    )
}

fn is_high_risk_flow_plugin_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "customfunction"
            | "runcli"
            | "runclassictranscodeplugin"
            | "runclassicfilterplugin"
            | "customarguments"
            | "ffmpegcommandcustomarguments"
            | "execute"
            | "handbrakecustomarguments"
    ) || lower.contains("custom")
        || lower.contains("cli")
        || lower.contains("classic")
}

fn is_safe_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn count_checked_plugins(obj: &Map<String, Value>) -> usize {
    obj.get("pluginIDs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|p| {
                    p.as_object()
                        .and_then(|o| get_bool(o, "checked"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0)
}

fn describe_classic_plugin_blocker(obj: &Map<String, Value>) -> String {
    let items = obj
        .get("pluginIDs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut enabled_total = 0usize;
    let mut community_enabled = 0usize;
    let mut local_enabled = 0usize;
    let mut other_enabled = 0usize;

    for item in items {
        let Some(p_obj) = item.as_object() else {
            continue;
        };
        if get_bool(p_obj, "checked") != Some(true) {
            continue;
        }
        enabled_total += 1;
        match get_trimmed_str(p_obj, "source")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "community" => community_enabled += 1,
            "local" => local_enabled += 1,
            _ => other_enabled += 1,
        }
    }

    let sequential_note = if get_bool(obj, "processPluginsSequentially") == Some(false) {
        "; processPluginsSequentially=false"
    } else {
        ""
    };

    let breakdown = if other_enabled > 0 {
        format!(
            "{enabled_total} enabled plugin(s): {community_enabled} Community, {local_enabled} Local, {other_enabled} other{sequential_note}"
        )
    } else {
        format!(
            "{enabled_total} enabled plugin(s): {community_enabled} Community, {local_enabled} Local{sequential_note}"
        )
    };

    format!(
        "Tdarr Classic Plugin Stack is not supported in Helm ({breakdown}). Classic JavaScript plugins and InputsDB settings are never imported. Configure Helm processing or Flows manually, or opt in to import library settings only."
    )
}

fn get_bool(obj: &Map<String, Value>, key: &str) -> Option<bool> {
    match obj.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn get_f64(obj: &Map<String, Value>, key: &str) -> Option<f64> {
    let v = match obj.get(key)? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

fn get_i64(obj: &Map<String, Value>, key: &str) -> Option<i64> {
    match obj.get(key)? {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).ok()
            } else {
                let f = n.as_f64()?;
                if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f < i64::MAX as f64
                {
                    Some(f as i64)
                } else {
                    None
                }
            }
        }
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn get_trimmed_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
}

fn has_non_empty_text(obj: &Map<String, Value>, key: &str) -> bool {
    match obj.get(key) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => arr
            .iter()
            .any(|v| v.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn synthetic_tdarr_schedule(active_slots: &[usize]) -> Value {
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let active: HashSet<usize> = active_slots.iter().copied().collect();
        let mut items = Vec::with_capacity(SCHEDULE_SLOTS);
        for (day_idx, day_name) in DAYS.iter().enumerate() {
            for hour in 0..24usize {
                let slot = day_idx * 24 + hour;
                let next_hour = (hour + 1) % 24;
                items.push(json!({
                    "_id": format!("{day_name}:{hour:02}-{next_hour:02}"),
                    "checked": active.contains(&slot),
                }));
            }
        }
        Value::Array(items)
    }

    fn assert_forced_safety_defaults(req: &CreateLibraryRequest) {
        assert!(req.paused, "imported libraries must be paused");
        assert!(req.staging_mode, "imported libraries must use staging mode");
        assert_eq!(req.staging_auto_expire_hours, 0);
        assert_eq!(req.staging_expire_action, StagingExpireAction::Reject);
        assert!(req.quarantine_dir.is_none());
        assert!(!req.auto_quarantine_corrupted);
        assert!(!req.folder_watch, "folder watch must be forced off");
        assert!(!req.scan_on_start, "scan on start must be forced off");
        assert!(req.flow_id.is_none(), "flow_id must never be auto-assigned");
        assert!(req.variables.is_empty(), "variables must never be imported");
        assert!(
            req.transcode_profile.input_args.is_empty()
                && req.transcode_profile.extra_args.is_empty(),
            "raw encoder args must never be imported"
        );
        assert!(req.transcode_profile.handbrake_preset_json.is_none());
        assert!(req.transcode_profile.validate().is_ok());
        if let Some(ref hp) = req.health_check_policy {
            assert!(hp.validate().is_ok());
        }
    }

    #[test]
    fn rejects_non_object_library_json() {
        assert!(map_library(&json!(null), &[]).is_err());
        assert!(map_library(&json!([]), &[]).is_err());
        assert!(map_library(&json!("bad"), &[]).is_err());
    }

    #[test]
    fn maps_tdarr_3_01_flow_library_with_safety_defaults_and_no_secret_leaks() {
        let secret_token = "SUPER_SECRET_API_TOKEN_DO_NOT_LEAK";
        let private_flow_name = "PrivateInternalFlowName";
        let mut lib = json!({
            "_id": "synLib001",
            "name": "Synthetic Movies",
            "folder": "/synthetic/media/movies",
            "cache": "/synthetic/cache/movies",
            "output": "/",
            "folderToFolderConversion": false,
            "folderToFolderConversionDeleteSource": false,
            "folderToFolderRecordHistory": true,
            "copyIfConditionsMet": false,
            "isDirectoryLibrary": false,
            "containerFilter": "mkv,mp4,mov,m4v,avi,ts,m2ts",
            "foldersToIgnore": "",
            "foldersToIgnoreCaseInsensitive": false,
            "filterCodecsSkip": "",
            "filterContainersSkip": "",
            "filterResolutionsSkip": "",
            "filterHardlinked": true,
            "folderWatching": true,
            "useFsEvents": false,
            "folderWatchScanInterval": 30,
            "scheduledScanFindNew": false,
            "scanOnStart": true,
            "scannerThreadCount": 2,
            "exifToolScan": true,
            "mediaInfoScan": true,
            "ffprobeShowData": false,
            "closedCaptionScan": false,
        });
        let processing = json!({
            "processLibrary": true,
            "processTranscodes": true,
            "processHealthChecks": true,
            "holdNewFiles": false,
            "holdFor": 3600,
            "holdForDisplayUnit": "hours",
            "handbrakescan": true,
            "ffmpegscan": false,
            "handbrake": true,
            "ffmpeg": false,
            "preset": "-Z \"Very Fast 1080p30\"",
            "container": ".mkv",
            "priority": 0,
            "flowId": "synFlow001",
            "processPluginsSequentially": true,
            "pluginIDs": [
                {
                    "_id": "p1",
                    "id": "Tdarr_Plugin_Synthetic_One",
                    "checked": true,
                    "priority": 0,
                    "source": "Community",
                    "InputsDB": { "apiKey": secret_token }
                }
            ],
            "decisionMaker": {
                "settingsFlows": true,
                "settingsPlugin": false,
                "settingsVideo": false,
                "settingsAudio": false,
                "videoExcludeSwitch": true,
                "audioExcludeSwitch": true,
                "video_codec_names_exclude": [{ "codec": "hevc", "checked": true }],
                "audio_codec_names_exclude": [{ "codec": "aac", "checked": true }],
                "video_size_range_include": { "min": 0, "max": 100000 },
                "video_height_range_include": { "min": 0, "max": 3000 },
                "video_width_range_include": { "min": 0, "max": 4000 },
                "audio_size_range_include": { "min": 0, "max": 10 }
            },
            "schedule": synthetic_tdarr_schedule(&[0, 25, 167]),
            "createdAt": 1700000000000i64,
            "navItemSelected": "navSource",
            "scanButtons": true,
            "scanFound": "Files: 100",
            "sizeDiff": 0.0,
            "totalHealthCheckCount": 0,
            "totalTranscodeCount": 0.0
        });
        lib.as_object_mut()
            .unwrap()
            .extend(processing.as_object().unwrap().clone());

        let flows = vec![json!({
            "_id": "synFlow001",
            "name": private_flow_name,
            "description": secret_token,
            "priority": 0,
            "isUiLocked": false,
            "flowPlugins": [
                {
                    "id": "n1",
                    "name": "Input",
                    "pluginName": "inputFile",
                    "sourceRepo": "Community",
                    "inputsDB": {}
                },
                {
                    "id": "n2",
                    "name": "Run Script",
                    "pluginName": "customFunction",
                    "sourceRepo": "Community",
                    "inputsDB": { "code": format!("const k = '{secret_token}';") }
                }
            ],
            "flowEdges": [
                { "id": "e1", "source": "n1", "target": "n2", "sourceHandle": "1", "targetHandle": "1" }
            ]
        })];

        let mapped = map_library(&lib, &flows).expect("should map 3.01 flow library");
        assert_forced_safety_defaults(&mapped.request);

        assert_eq!(mapped.request.name, "Synthetic Movies");
        assert_eq!(mapped.request.source_paths, vec!["/synthetic/media/movies"]);
        assert_eq!(mapped.request.cache_dir, "/synthetic/cache/movies");
        // Placeholder "/" must be ignored when folderToFolderConversion is false.
        assert!(mapped.request.output_dir.is_none());
        assert_eq!(
            mapped.request.container_filter,
            vec!["mkv", "mp4", "mov", "m4v", "avi", "ts", "m2ts"]
        );
        assert!(mapped.request.skip_hardlinks);
        assert_eq!(mapped.request.scan_interval_secs, 0);
        assert_eq!(mapped.request.intake_delay_secs, 0);
        assert_eq!(mapped.request.scanner_threads, 2);
        assert_eq!(mapped.request.health_check_mode, HealthCheckMode::Quick);
        assert!(!mapped.request.health_check_gpu);
        assert_eq!(
            mapped
                .request
                .health_check_policy
                .as_ref()
                .unwrap()
                .quick_engine,
            QuickHealthEngine::Handbrake
        );

        assert_eq!(mapped.request.schedule.len(), 168);
        assert!(mapped.request.schedule[0]);
        assert!(mapped.request.schedule[25]);
        assert!(mapped.request.schedule[167]);
        assert!(!mapped.request.schedule[1]);

        // Flow mode is blocked, processing is disabled, and unused basic video filters are NOT imported.
        assert!(!mapped.request.transcode_profile.enabled);
        assert_eq!(
            mapped.request.transcode_profile.filter,
            BasicProcessingFilter::default()
        );
        assert_eq!(mapped.blockers.len(), 1);
        assert!(mapped.blockers[0].contains("2 plugin(s), 1 edge(s)"));
        assert!(mapped.blockers[0].contains("customFunction"));

        // Neither secrets nor private flow names may leak into blockers or warnings.
        for msg in mapped.blockers.iter().chain(mapped.warnings.iter()) {
            assert!(!msg.contains(secret_token));
            assert!(!msg.contains(private_flow_name));
        }
    }

    #[test]
    fn maps_provably_compatible_basic_handbrake_preset_library() {
        let mut lib: Value = serde_json::from_str(
            r#"{
            "name": "Synthetic Basic HandBrake",
            "folder": "/synthetic/tv",
            "cache": "/synthetic/cache",
            "output": "/synthetic/output",
            "folderToFolderConversion": true,
            "folderToFolderConversionDeleteSource": false,
            "folderToFolderRecordHistory": true,
            "copyIfConditionsMet": false,
            "isDirectoryLibrary": false,
            "containerFilter": ".mkv, .mp4, MKV",
            "foldersToIgnore": "extras, samples\nbehind_the_scenes",
            "foldersToIgnoreCaseInsensitive": true,
            "filterHardlinked": true,
            "folderWatching": false,
            "scheduledScanFindNew": true,
            "scanOnStart": false,
            "scannerThreadCount": 6,
            "processLibrary": false,
            "processTranscodes": true,
            "processHealthChecks": true,
            "holdNewFiles": true,
            "holdFor": 1800,
            "holdForDisplayUnit": "minutes",
            "handbrakescan": true,
            "ffmpegscan": true,
            "handbrake": true,
            "ffmpeg": false,
            "preset": "-Z \"Very Fast 1080p30\"",
            "container": ".mkv",
            "priority": 12,
            "decisionMaker": {
                "settingsFlows": false,
                "settingsPlugin": false,
                "settingsVideo": true,
                "settingsAudio": false,
                "videoExcludeSwitch": true,
                "video_codec_names_exclude": [
                    { "codec": "hevc", "checked": true },
                    { "codec": "h264", "checked": false }
                ],
                "video_size_range_include": { "min": 50, "max": 25000 },
                "video_height_range_include": { "min": 720, "max": 2160 },
                "video_width_range_include": { "min": 1280, "max": 3840 }
            },
            "schedule": []
        }"#,
        )
        .unwrap();
        lib["schedule"] = json!(vec![true; 168]);

        let mapped = map_library(&lib, &[]).expect("should map compatible basic HandBrake library");
        assert_forced_safety_defaults(&mapped.request);
        assert!(
            mapped.blockers.is_empty(),
            "blockers: {:?}",
            mapped.blockers
        );

        assert_eq!(
            mapped.request.output_dir.as_deref(),
            Some("/synthetic/output")
        );
        assert_eq!(mapped.request.container_filter, vec!["mkv", "mp4"]);
        assert_eq!(
            mapped.request.exclude_patterns,
            vec!["extras", "samples", "behind_the_scenes"]
        );
        assert_eq!(mapped.request.scan_interval_secs, 3600);
        assert_eq!(mapped.request.intake_delay_secs, 1800);
        assert_eq!(mapped.request.scanner_threads, 6);
        assert_eq!(mapped.request.priority, 12);
        assert_eq!(mapped.request.health_check_mode, HealthCheckMode::Both);

        let tp = &mapped.request.transcode_profile;
        assert!(tp.enabled);
        assert_eq!(tp.engine, MediaEngine::Handbrake);
        assert_eq!(tp.command_mode, BasicCommandMode::PresetOnly);
        assert_eq!(tp.handbrake_preset.as_deref(), Some("Very Fast 1080p30"));
        assert_eq!(tp.target_container, "mkv");
        assert!(!tp.skip_if_already_target_codec);
        assert_eq!(tp.filter.video_codecs_mode, CodecFilterMode::Exclude);
        assert_eq!(tp.filter.video_codecs.len(), 2);
        assert_eq!(tp.filter.video_codecs[0].codec, "hevc");
        assert!(tp.filter.video_codecs[0].enabled);
        assert_eq!(tp.filter.video_codecs[1].codec, "h264");
        assert!(!tp.filter.video_codecs[1].enabled);
        assert_eq!(tp.filter.video_size_min_mb, Some(50.0));
        assert_eq!(tp.filter.video_size_max_mb, Some(25000.0));
        assert_eq!(tp.filter.video_height_min, Some(720));
        assert_eq!(tp.filter.video_height_max, Some(2160));
        assert_eq!(tp.filter.video_width_min, Some(1280));
        assert_eq!(tp.filter.video_width_max, Some(3840));
    }

    #[test]
    fn blocks_custom_args_ffmpeg_and_unsafe_handbrake_presets() {
        let base = |hb: bool, ff: bool, preset: &str, container: &str| {
            json!({
                "name": "Custom Args Lib",
                "folder": "/synthetic/src",
                "cache": "/synthetic/cache",
                "processTranscodes": true,
                "handbrake": hb,
                "ffmpeg": ff,
                "preset": preset,
                "container": container,
                "decisionMaker": {
                    "settingsFlows": false,
                    "settingsPlugin": false,
                    "settingsVideo": true,
                    "settingsAudio": false
                },
                "schedule": vec![true; 168]
            })
        };

        let cases = [
            base(true, false, "-Z \"Fast 1080p30\" -e x265 -q 20", ".mkv"),
            base(
                true,
                false,
                "--preset-import-file /synthetic/custom.json -Z \"Custom\"",
                ".mkv",
            ),
            base(true, false, "-Z \"-flag-injection\"", ".mkv"),
            base(true, false, "-Z \"Fast 1080p30\"", ".avi"),
            base(true, false, "-Z \"Fast 1080p30\"", "original"),
            base(false, true, ",-map 0 -c:v libx265 -crf 22", ".mkv"),
            base(true, true, "-Z \"Fast 1080p30\"", ".mkv"),
            base(false, false, "-Z \"Fast 1080p30\"", ".mkv"),
        ];

        for case in cases {
            let mapped = map_library(&case, &[]).expect("should return Mapped with blocker");
            assert_forced_safety_defaults(&mapped.request);
            assert!(
                !mapped.request.transcode_profile.enabled,
                "processing must remain disabled for blocked case: {case}"
            );
            assert!(
                !mapped.blockers.is_empty(),
                "expected explicit blocker for case: {case}"
            );
        }
    }

    #[test]
    fn blocks_classic_plugin_stack_without_leaking_inputs_db() {
        let fake_secret = "FAKE_WEBHOOK_TOKEN_98765";
        let lib = json!({
            "name": "Classic Stack Lib",
            "folder": "/synthetic/src",
            "cache": "/synthetic/cache",
            "processTranscodes": true,
            "processPluginsSequentially": false,
            "pluginIDs": [
                {
                    "id": "Tdarr_Plugin_Syn_A",
                    "checked": true,
                    "source": "Community",
                    "InputsDB": { "webhookSecret": fake_secret }
                },
                {
                    "id": "Tdarr_Plugin_Syn_Local",
                    "checked": true,
                    "source": "Local",
                    "InputsDB": { "token": fake_secret }
                },
                {
                    "id": "Tdarr_Plugin_Syn_Disabled",
                    "checked": false,
                    "source": "Local",
                    "InputsDB": {}
                }
            ],
            "decisionMaker": {
                "settingsFlows": false,
                "settingsPlugin": true,
                "settingsVideo": false,
                "settingsAudio": false
            },
            "schedule": vec![true; 168]
        });

        let mapped = map_library(&lib, &[]).expect("should map classic stack as blocked");
        assert_forced_safety_defaults(&mapped.request);
        assert!(!mapped.request.transcode_profile.enabled);
        assert_eq!(mapped.blockers.len(), 1);
        assert!(mapped.blockers[0].contains("2 enabled plugin(s): 1 Community, 1 Local"));
        assert!(mapped.blockers[0].contains("processPluginsSequentially=false"));
        for msg in mapped.blockers.iter().chain(mapped.warnings.iter()) {
            assert!(!msg.contains(fake_secret));
        }
    }

    #[test]
    fn blocks_basic_audio_mode_and_maps_audio_filter_rules_disabled() {
        let lib = json!({
            "name": "Audio Lib",
            "folder": "/synthetic/music",
            "cache": "/synthetic/cache",
            "processTranscodes": true,
            "ffmpeg": true,
            "handbrake": false,
            "preset": ",-c:a libopus -b:a 128k",
            "container": ".opus",
            "decisionMaker": {
                "settingsFlows": false,
                "settingsPlugin": false,
                "settingsVideo": false,
                "settingsAudio": true,
                "audioExcludeSwitch": false,
                "audio_codec_names_exclude": [
                    { "codec": "flac", "checked": true },
                    { "codec": "wav", "checked": true }
                ],
                "audio_size_range_include": { "min": 1.5, "max": 500.0 }
            },
            "schedule": vec![true; 168]
        });

        let mapped = map_library(&lib, &[]).expect("should map audio mode as blocked");
        assert_forced_safety_defaults(&mapped.request);
        assert!(!mapped.request.transcode_profile.enabled);
        assert!(!mapped.request.transcode_profile.audio_policy.enabled);
        assert_eq!(mapped.blockers.len(), 1);
        assert_eq!(
            mapped.request.transcode_profile.filter.audio_codecs_mode,
            CodecFilterMode::Include
        );
        assert_eq!(
            mapped.request.transcode_profile.filter.audio_codecs.len(),
            2
        );
        assert_eq!(
            mapped.request.transcode_profile.filter.audio_size_min_mb,
            Some(1.5)
        );
        assert_eq!(
            mapped.request.transcode_profile.filter.audio_size_max_mb,
            Some(500.0)
        );
    }

    #[test]
    fn directory_library_blocks_and_disables_even_compatible_handbrake() {
        let lib = json!({
            "name": "DVD Folders",
            "folder": "/synthetic/dvds",
            "cache": "/synthetic/cache",
            "isDirectoryLibrary": true,
            "processTranscodes": true,
            "handbrake": true,
            "ffmpeg": false,
            "preset": "--preset=\"Fast 1080p30\"",
            "container": "mp4",
            "decisionMaker": {
                "settingsFlows": false,
                "settingsPlugin": false,
                "settingsVideo": true,
                "settingsAudio": false
            },
            "schedule": vec![true; 168]
        });

        let mapped = map_library(&lib, &[]).expect("should map directory library with blocker");
        assert_forced_safety_defaults(&mapped.request);
        assert!(!mapped.request.transcode_profile.enabled);
        assert!(mapped
            .blockers
            .iter()
            .any(|b| b.contains("isDirectoryLibrary")));
    }

    #[test]
    fn minimal_unknown_library_never_enables_default_encoding() {
        let lib = json!({
            "name": "Minimal",
            "folder": "/synthetic/src",
            "cache": "/synthetic/cache"
        });

        let mapped = map_library(&lib, &[]).expect("should map minimal library safely");
        assert_forced_safety_defaults(&mapped.request);
        assert!(!mapped.request.transcode_profile.enabled);
        assert_eq!(mapped.request.health_check_mode, HealthCheckMode::Off);
        assert_eq!(mapped.request.schedule.len(), 168);
        assert_eq!(mapped.request.container_filter, default_container_filter());
        assert!(mapped.blockers.is_empty());
        assert!(!mapped.warnings.is_empty());
    }

    #[test]
    fn parses_reordered_schedule_positional_schedule_and_clamps_bounds() {
        // Reordered day-hour schedule where only Mon:02-03 (slot 26) and Sun:00-01 (slot 0) are enabled.
        let mut items = synthetic_tdarr_schedule(&[0, 26])
            .as_array()
            .unwrap()
            .clone();
        items.reverse();

        let lib = json!({
            "name": "Clamped Bounds",
            "folder": "/synthetic/src",
            "cache": "/synthetic/cache",
            "processTranscodes": false,
            "scannerThreadCount": 99,
            "holdNewFiles": true,
            "holdFor": 9_999_999,
            "priority": 5000,
            "schedule": items
        });

        let mapped = map_library(&lib, &[]).expect("should map and clamp bounds");
        assert_forced_safety_defaults(&mapped.request);
        assert_eq!(mapped.request.scanner_threads, MAX_SCANNER_THREADS);
        assert_eq!(mapped.request.intake_delay_secs, MAX_INTAKE_DELAY_SECS);
        assert_eq!(mapped.request.priority, MAX_PRIORITY);
        assert!(mapped.request.schedule[0]);
        assert!(mapped.request.schedule[26]);
        assert!(!mapped.request.schedule[1]);

        // Positional schedule without day prefixes.
        let positional: Vec<Value> = (0..168)
            .map(|i| json!({ "_id": format!("{:02}-{:02}", i % 24, (i + 1) % 24), "checked": i == 5 }))
            .collect();
        let lib_pos = json!({
            "name": "Positional Schedule",
            "folder": "/synthetic/src",
            "cache": "/synthetic/cache",
            "processTranscodes": false,
            "scannerThreadCount": 0,
            "priority": -5000,
            "schedule": positional
        });
        let mapped_pos = map_library(&lib_pos, &[]).expect("should map positional schedule");
        assert_eq!(mapped_pos.request.scanner_threads, MIN_SCANNER_THREADS);
        assert_eq!(mapped_pos.request.priority, MIN_PRIORITY);
        assert!(mapped_pos.request.schedule[5]);
        assert!(!mapped_pos.request.schedule[0]);
    }

    #[test]
    fn maps_health_check_modes_accurately() {
        let check = |process: bool, hb: bool, ff: bool| {
            let lib = json!({
                "name": "Health Test",
                "folder": "/synthetic/src",
                "cache": "/synthetic/cache",
                "processTranscodes": false,
                "processHealthChecks": process,
                "handbrakescan": hb,
                "ffmpegscan": ff,
                "schedule": vec![true; 168]
            });
            map_library(&lib, &[]).unwrap().request
        };

        let off = check(false, true, true);
        assert_eq!(off.health_check_mode, HealthCheckMode::Off);
        assert!(!off.health_check_policy.as_ref().unwrap().enabled);

        let quick = check(true, true, false);
        assert_eq!(quick.health_check_mode, HealthCheckMode::Quick);
        assert_eq!(
            quick.health_check_policy.as_ref().unwrap().quick_engine,
            QuickHealthEngine::Handbrake
        );

        let thorough = check(true, false, true);
        assert_eq!(thorough.health_check_mode, HealthCheckMode::Thorough);
        assert_eq!(
            thorough.health_check_policy.as_ref().unwrap().quick_engine,
            QuickHealthEngine::Ffprobe
        );

        let both = check(true, true, true);
        assert_eq!(both.health_check_mode, HealthCheckMode::Both);
        assert_eq!(
            both.health_check_policy.as_ref().unwrap().quick_engine,
            QuickHealthEngine::Handbrake
        );

        let neither = check(true, false, false);
        assert_eq!(neither.health_check_mode, HealthCheckMode::Off);
        assert!(neither.health_check_policy.unwrap().validate().is_ok());
    }

    #[test]
    fn unknown_active_transcode_mode_and_implicit_flow_are_blocked() {
        let unknown_active = json!({
            "name": "Unknown Active Mode",
            "folder": "/synthetic/src",
            "cache": "/synthetic/cache",
            "processTranscodes": true,
            "decisionMaker": {
                "settingsFlows": false,
                "settingsPlugin": false,
                "settingsVideo": false,
                "settingsAudio": false
            },
            "schedule": vec![true; 168]
        });
        let mapped = map_library(&unknown_active, &[]).unwrap();
        assert_forced_safety_defaults(&mapped.request);
        assert!(!mapped.request.transcode_profile.enabled);
        assert_eq!(mapped.blockers.len(), 1);

        let implicit_flow = json!({
            "name": "Implicit Flow",
            "folder": "/synthetic/src",
            "cache": "/synthetic/cache",
            "processTranscodes": true,
            "flowId": "missingFlow999",
            "schedule": vec![true; 168]
        });
        let mapped_flow = map_library(&implicit_flow, &[]).unwrap();
        assert_forced_safety_defaults(&mapped_flow.request);
        assert!(!mapped_flow.request.transcode_profile.enabled);
        assert_eq!(mapped_flow.blockers.len(), 1);
        assert!(mapped_flow.blockers[0].contains("not found"));
    }
    #[test]
    fn include_mode_prefers_explicit_rules_and_rejects_invalid_flags() {
        let mut dm = json!({"videoExcludeSwitch":false,
            "video_codec_names_exclude":[{"codec":"hevc","checked":true}],
            "video_codec_names_include":[{"codec":"h264","checked":true}]});
        let mut filter = BasicProcessingFilter::default();
        let mut blockers = Vec::new();
        assert!(map_decision_maker_video_filter(
            dm.as_object().unwrap(),
            &mut filter,
            &mut vec![],
            &mut blockers
        ));
        assert_eq!(filter.video_codecs[0].codec, "h264");
        dm["video_codec_names_include"][0]["checked"] = json!("unknown");
        assert!(!map_decision_maker_video_filter(
            dm.as_object().unwrap(),
            &mut filter,
            &mut vec![],
            &mut blockers
        ));
        assert!(!blockers.is_empty());
    }
}
