use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Days, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use helm_core::*;
use helm_flow::{
    dispatch_integration, redact_integration_url,
    run_hosted_plugin, sanitize_integration_error, test_integration, PluginExecutionInput, PluginHost,
    PluginFileContext,
};
use serde::Deserialize;
use serde_json::json;
use tokio::fs;
use tokio::sync::watch;
use tokio_util::io::ReaderStream;
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::AuthIdentity;
use crate::{ApiError, ApiResult, AppState};

// ─── Plugins API ─────────────────────────────────────────────────────────────

pub async fn list_plugins(State(state): State<AppState>) -> ApiResult<Vec<PluginRecord>> {
    Ok(Json(state.db.list_plugins().await?))
}

pub async fn list_plugin_registry(
    State(state): State<AppState>,
) -> ApiResult<Vec<RegistryPluginStatus>> {
    let installed = state.db.list_plugins().await?;
    let by_slug: HashMap<String, PluginRecord> = installed
        .into_iter()
        .map(|p| (p.slug.clone(), p))
        .collect();

    let list = crate::plugin_repository::registry(&state).await?
        .into_iter()
        .map(|entry| {
            let existing = by_slug.get(&entry.slug);
            let matches_registry_script = existing
                .map(|p| p.runtime == entry.runtime && p.script_content == entry.script)
                .unwrap_or(false);
            RegistryPluginStatus {
                digest: crate::plugin_repository::digest(std::slice::from_ref(&entry)),
                installed: existing.is_some(),
                installed_plugin_id: existing.map(|p| p.id.clone()),
                installed_enabled: existing.map(|p| p.enabled),
                matches_registry_script,
                entry,
            }
        })
        .collect();
    Ok(Json(list))
}

pub async fn install_registry_plugin(
    State(state): State<AppState>,
    AxumPath(slug): AxumPath<String>,
    body: Option<Json<InstallRegistryPluginRequest>>,
) -> ApiResult<InstallRegistryPluginResponse> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let entry = crate::plugin_repository::registry(&state).await?.into_iter().find(|e| e.slug == slug)
        .ok_or_else(|| ApiError::not_found(format!("Curated registry plugin '{slug}' not found")))?;

    if req.expected_digest.is_some_and(|expected| {
        expected != crate::plugin_repository::digest(std::slice::from_ref(&entry))
    }) {
        return Err(ApiError::conflict("Plugin changed since preview. Reload the registry before installing."));
    }
    if let Some(existing) = state.db.get_plugin_by_slug(&entry.slug).await? {
        if !req.overwrite {
            return Err(ApiError::conflict(format!(
                "Plugin '{}' is already installed; pass overwrite=true to update it from the registry",
                entry.slug
            )));
        }
        let updated = state
            .db
            .update_plugin(
                &existing.id,
                UpdatePluginRequest {
                    name: Some(entry.name),
                    description: Some(entry.description),
                    runtime: Some(entry.runtime),
                    script_content: Some(entry.script),
                    entrypoint: Some(None),
                    timeout_secs: Some(entry.timeout_secs),
                    enabled: req.enabled,
                },
            )
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?
            .ok_or_else(|| ApiError::not_found("Plugin not found"))?;
        return Ok(Json(InstallRegistryPluginResponse {
            action: "updated".into(),
            plugin: updated,
        }));
    }

    let created = state
        .db
        .create_plugin(CreatePluginRequest {
            slug: entry.slug,
            name: entry.name,
            description: entry.description,
            runtime: entry.runtime,
            script_content: entry.script,
            entrypoint: None,
            timeout_secs: entry.timeout_secs,
            enabled: req.enabled.unwrap_or(true),
        })
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;

    Ok(Json(InstallRegistryPluginResponse {
        action: "installed".into(),
        plugin: created,
    }))
}

pub async fn create_plugin(
    State(state): State<AppState>,
    Json(req): Json<CreatePluginRequest>,
) -> ApiResult<PluginRecord> {
    let created = state
        .db
        .create_plugin(req)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(created))
}

pub async fn update_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdatePluginRequest>,
) -> ApiResult<PluginRecord> {
    let updated = state
        .db
        .update_plugin(&id, req)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
        .ok_or_else(|| ApiError::not_found("Plugin not found"))?;
    Ok(Json(updated))
}

pub async fn delete_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let existing = state.db.get_plugin(&id).await?;
    let ok = state.db.delete_plugin(&id).await?;
    if !ok {
        return Err(ApiError::not_found("Plugin not found"));
    }
    if let Some(plugin) = existing {
        if validate_plugin_slug(&plugin.slug).is_ok() {
            let dir = state.data_dir.join("plugins").join(&plugin.slug);
            let _ = fs::remove_dir_all(&dir).await;
        }
    }
    Ok(Json(json!({ "deleted": true })))
}

pub async fn test_plugin(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PluginTestRequest>,
) -> ApiResult<PluginTestResult> {
    invoke_plugin(state, id, req, false).await
}

/// Explicit admin action. Listing plugins must never evaluate installed code.
pub async fn plugin_details(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let req = PluginTestRequest {
        file_id: None,
        config: json!({}),
    };
    let Json(result) = invoke_plugin(state, id, req, true).await?;
    if !result.ok {
        return Err(ApiError::bad_request(result.message));
    }
    result
        .variables
        .get("metadata")
        .filter(|v| v.is_object())
        .cloned()
        .map(Json)
        .ok_or_else(|| ApiError::bad_request("Module returned invalid details"))
}

async fn invoke_plugin(
    state: AppState,
    id: String,
    req: PluginTestRequest,
    describe: bool,
) -> ApiResult<PluginTestResult> {
    let plugin = state
        .db
        .get_plugin(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Plugin not found"))?;

    if describe && !plugin.runtime.is_commonjs() {
        return Err(ApiError::bad_request(
            "Only CommonJS modules export details",
        ));
    }
    let file = if let Some(fid) = req.file_id.as_deref().filter(|s| !s.trim().is_empty()) {
        state
            .db
            .get_file(fid)
            .await?
            .ok_or_else(|| ApiError::not_found("Test media file not found"))?
    } else {
        MediaFile {
            id: "synthetic-test-file".into(),
            library_id: "synthetic-library".into(),
            abs_path: "/media/Sample.Movie.2026.1080p.mkv".into(),
            relative_path: "Sample.Movie.2026.1080p.mkv".into(),
            file_name: "Sample.Movie.2026.1080p.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 2_500_000_000,
            original_size_bytes: 2_500_000_000,
            mtime_ms: Utc::now().timestamp_millis(),
            status: FileStatus::Queued,
            health_status: HealthStatus::Healthy,
            container: Some("mkv".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            audio_languages: vec!["eng".into()],
            max_audio_channels: Some(2),
            has_closed_captions: false,
            subtitle_codecs: vec!["subrip".into()],
            queue_priority: 0,
            duration_secs: Some(5400.0),
            bitrate_bps: Some(3_700_000),
            probe_json: None,
            intake: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_at: None,
            staged_reviewed_at: None,
            staged_quality_metrics: None,
            quarantined_path: None,
            quarantined_at: None,
            quarantine_reason: None,
            output_path: None,
            last_error: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        }
    };

    let mut host = PluginHost {
        describe,
        ..Default::default()
    };
    if !describe && plugin.runtime.is_commonjs() {
        host.context = json!({
            "library": state.db.get_library(&file.library_id).await?,
            "globalVariables": state.db.get_global_variables().await?,
            "nodeType": "embedded",
            "cycle": 1,
        });
    }
    let plugins_root = state.data_dir.join("plugins");
    let test_root = state.data_dir.join("plugin-test-cache");
    fs::create_dir_all(&test_root).await?;
    // Drop also removes partial media if a disconnected client aborts the request.
    let test_cache = tempfile::tempdir_in(test_root)?;

    let input = PluginExecutionInput {
        protocol_version: 1,
        plugin_id: plugin.id.clone(),
        plugin_slug: plugin.slug.clone(),
        config: if req.config.is_null() {
            json!({})
        } else {
            req.config
        },
        working_path: file.abs_path.clone(),
        file: PluginFileContext::for_runtime(&file, plugin.runtime),
        cache_dir: test_cache.path().to_string_lossy().to_string(),
        variables: serde_json::Map::new(),
    };

    let (_tx, cancel_rx) = watch::channel(false);
    let timeout = describe.then_some(10);
    let run_res =
        run_hosted_plugin(&plugin, &plugins_root, &input, timeout, &cancel_rx, host).await;

    if describe {
        return run_res
            .map(Json)
            .map_err(|err| ApiError::bad_request(err.to_string()));
    }
    match run_res {
        Ok(res) => {
            let status_str = if res.ok { "ok" } else { "error" };
            let _ = state
                .db
                .record_plugin_run(&plugin.id, status_str, &res.message)
                .await;
            Ok(Json(res))
        }
        Err(err) => {
            let msg = err.to_string();
            let _ = state.db.record_plugin_run(&plugin.id, "error", &msg).await;
            Err(ApiError::bad_request(msg))
        }
    }
}

// ─── Integrations API & Event Loop ───────────────────────────────────────────

pub async fn list_integrations(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult<Vec<IntegrationRecord>> {
    let auth_enabled = state.db.is_auth_enabled().await?;
    let is_admin = !auth_enabled
        || identity
            .as_ref()
            .is_some_and(|Extension(id)| id.scope == ApiKeyScope::Admin);
    let mut items = state.db.list_integrations().await?;
    if !is_admin {
        for item in &mut items {
            item.url = redact_integration_url(&item.url, item.kind);
        }
    }
    Ok(Json(items))
}

pub async fn create_integration(
    State(state): State<AppState>,
    Json(req): Json<CreateIntegrationRequest>,
) -> ApiResult<IntegrationRecord> {
    let created = state
        .db
        .create_integration(req)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(created))
}

pub async fn update_integration(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateIntegrationRequest>,
) -> ApiResult<IntegrationRecord> {
    let updated = state
        .db
        .update_integration(&id, req)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
        .ok_or_else(|| ApiError::not_found("Integration not found"))?;
    Ok(Json(updated))
}

pub async fn delete_integration(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let ok = state.db.delete_integration(&id).await?;
    if !ok {
        return Err(ApiError::not_found("Integration not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

pub async fn test_integration_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<IntegrationTestResult> {
    let integ = state
        .db
        .get_integration_with_secret(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Integration not found"))?;
    match test_integration(&integ).await {
        Ok(mut res) => {
            res.message = sanitize_integration_error(&res.message, &integ.record.url, &integ.api_key);
            let status_str = if res.ok { "ok" } else { "error" };
            let _ = state
                .db
                .record_integration_result(&integ.record.id, status_str, &res.message)
                .await;
            Ok(Json(res))
        }
        Err(err) => {
            let msg = sanitize_integration_error(&err.to_string(), &integ.record.url, &integ.api_key);
            let _ = state
                .db
                .record_integration_result(&integ.record.id, "error", &msg)
                .await;
            Ok(Json(IntegrationTestResult {
                ok: false,
                status_code: None,
                message: msg,
                duration_ms: 0,
            }))
        }
    }
}

/// Subscribe to Helm's live event bus and dispatch notifications to all enabled integrations
/// subscribed to matching events. Deduplicates per `(integration_id, event_name, target_id)` so
/// distinct files completing back-to-back are never dropped while duplicate bursts on the same
/// file/library are suppressed.
pub fn spawn_integration_event_loop(state: AppState) {
    tokio::spawn(async move {
        let mut rx = state.events.subscribe();
        let mut last_fired: HashMap<(String, String, String), Instant> = HashMap::new();

        loop {
            let Ok(ev) = rx.recv().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                rx = state.events.subscribe();
                continue;
            };

            let matched: Option<(&'static str, String, String, serde_json::Value)> = match &ev {
                LiveEvent::JobFinished {
                    job_id,
                    file_id,
                    status,
                    ..
                } => {
                    let (ev_name, label) = match status {
                        JobStatus::Completed => ("on_job_completed", "completed"),
                        JobStatus::Staged => ("on_staged", "staged for review"),
                        JobStatus::Failed => ("on_job_failed", "failed"),
                        JobStatus::Cancelled | JobStatus::Running | JobStatus::Queued => continue,
                    };
                    let file_opt = state.db.get_file(file_id).await.ok().flatten();
                    let file_name = file_opt
                        .as_ref()
                        .map(|f| f.file_name.clone())
                        .unwrap_or_else(|| file_id.clone());
                    let file_path = file_opt
                        .as_ref()
                        .map(|f| f.abs_path.clone())
                        .unwrap_or_default();
                    let summary = format!("Job for {file_name} {label}");
                    Some((
                        ev_name,
                        job_id.clone(),
                        summary,
                        json!({
                            "jobId": job_id,
                            "fileId": file_id,
                            "fileName": file_name,
                            "filePath": file_path,
                            "status": label,
                        }),
                    ))
                }
                LiveEvent::ScanStatus {
                    library_id,
                    running,
                    added,
                    scanned,
                    ..
                } if !*running && *added > 0 => Some((
                    "on_scan_added",
                    library_id.clone(),
                    format!("Library scan discovered {added} new file(s) ({scanned} scanned)"),
                    json!({
                        "libraryId": library_id,
                        "added": added,
                        "scanned": scanned,
                    }),
                )),
                LiveEvent::FileUpdated {
                    file_id,
                    library_id,
                } => {
                    // Check if a file just transitioned to corrupted health status
                    if let Ok(Some(f)) = state.db.get_file(file_id).await {
                        if f.health_status == HealthStatus::Corrupted {
                            Some((
                                "on_health_corrupted",
                                file_id.clone(),
                                format!("Health check flagged corrupted media: {}", f.file_name),
                                json!({
                                    "fileId": file_id,
                                    "libraryId": library_id,
                                    "fileName": f.file_name,
                                    "filePath": f.abs_path,
                                    "status": "corrupted",
                                }),
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };

            let Some((ev_name, dedupe_id, summary, payload)) = matched else {
                continue;
            };

            // Keep deduplication cache strictly bounded
            if last_fired.len() > 512 {
                last_fired.retain(|_, t| t.elapsed() < Duration::from_secs(60));
            }

            let Ok(list) = state.db.list_integrations_with_secrets().await else {
                continue;
            };

            for integ in list {
                if !integ.record.enabled {
                    continue;
                }
                if !integ.record.events.iter().any(|e| e == ev_name) {
                    continue;
                }
                let key = (
                    integ.record.id.clone(),
                    ev_name.to_string(),
                    dedupe_id.clone(),
                );
                if last_fired
                    .get(&key)
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
                {
                    continue;
                }
                last_fired.insert(key, Instant::now());

                let db = state.db.clone();
                let ev_owned = ev_name.to_string();
                let summary_owned = summary.clone();
                let payload_owned = payload.clone();
                tokio::spawn(async move {
                    match dispatch_integration(&integ, &ev_owned, &summary_owned, payload_owned)
                        .await
                    {
                        Ok(msg) => {
                            let _ = db
                                .record_integration_result(&integ.record.id, "ok", &msg)
                                .await;
                            info!(integration = %integ.record.name, event = %ev_owned, "{msg}");
                        }
                        Err(err) => {
                            let msg = sanitize_integration_error(
                                &err.to_string(),
                                &integ.record.url,
                                &integ.api_key,
                            );
                            let _ = db
                                .record_integration_result(&integ.record.id, "error", &msg)
                                .await;
                            warn!(integration = %integ.record.name, event = %ev_owned, error = %msg, "Integration dispatch failed");
                        }
                    }
                });
            }
        }
    });
}

// ─── Database Backups & Live Restore API ─────────────────────────────────────

fn validate_backup_filename(name: &str) -> Result<String, ApiError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || !trimmed.ends_with(".db")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ApiError::bad_request("Invalid backup filename"));
    }
    Ok(trimmed.to_string())
}

fn resolve_backup_path(data_dir: &Path, name: &str) -> Result<PathBuf, ApiError> {
    let safe_name = validate_backup_filename(name)?;
    let backups_dir = data_dir.join("backups");
    let target = backups_dir.join(&safe_name);
    let canon_dir = std::fs::canonicalize(&backups_dir)
        .map_err(|_| ApiError::not_found("Backups directory does not exist"))?;
    let canon_target = std::fs::canonicalize(&target)
        .map_err(|_| ApiError::not_found("Backup file not found"))?;
    if !canon_target.starts_with(&canon_dir) || !canon_target.is_file() {
        return Err(ApiError::bad_request("Invalid backup path"));
    }
    Ok(canon_target)
}

pub fn classify_backup_kind(name: &str) -> BackupKind {
    if name.starts_with("auto-") {
        BackupKind::Scheduled
    } else if name.starts_with("pre-restore-") {
        BackupKind::PreRestore
    } else {
        BackupKind::Manual
    }
}

fn parse_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn local_date_at_hour_utc(date: NaiveDate, hour: u8) -> DateTime<Utc> {
    let h = u32::from(hour.min(23));
    let target_naive = date.and_time(NaiveTime::from_hms_opt(h, 0, 0).unwrap());
    if let Some(dt) = Local.from_local_datetime(&target_naive).earliest() {
        return dt.with_timezone(&Utc);
    }
    // Handle spring-forward DST gap (e.g. non-existent 02:00) by stepping forward one hour.
    let shifted = target_naive + chrono::Duration::hours(1);
    Local
        .from_local_datetime(&shifted)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&shifted))
}

/// Compute the next UTC instant a scheduled backup should run, or `None` if disabled.
pub fn compute_next_scheduled_backup(
    config: &BackupScheduleConfig,
    st: &BackupScheduleState,
    now_utc: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if !config.enabled {
        return None;
    }
    let interval_hours = config.interval_hours.clamp(1, 720);
    if interval_hours % 24 == 0 {
        let interval_days = u64::from(interval_hours / 24);
        if let Some(last) = st.last_run_at.as_deref().and_then(parse_rfc3339_utc) {
            let last_local_date = last.with_timezone(&Local).date_naive();
            let mut target_date = last_local_date
                .checked_add_days(Days::new(interval_days))
                .unwrap_or(last_local_date);
            let mut candidate = local_date_at_hour_utc(target_date, config.preferred_hour);
            // Guard against back-to-back runs if preferred_hour was moved earlier right after a run
            if candidate < last + chrono::Duration::hours(1) {
                target_date = target_date
                    .checked_add_days(Days::new(interval_days))
                    .unwrap_or(target_date);
                candidate = local_date_at_hour_utc(target_date, config.preferred_hour);
            }
            Some(candidate)
        } else {
            let base = st
                .enabled_at
                .as_deref()
                .and_then(parse_rfc3339_utc)
                .unwrap_or(now_utc);
            let base_local_date = base.with_timezone(&Local).date_naive();
            let mut candidate = local_date_at_hour_utc(base_local_date, config.preferred_hour);
            if candidate <= base {
                let next_date = base_local_date
                    .checked_add_days(Days::new(1))
                    .unwrap_or(base_local_date);
                candidate = local_date_at_hour_utc(next_date, config.preferred_hour);
            }
            Some(candidate)
        }
    } else {
        let base = st
            .last_run_at
            .as_deref()
            .and_then(parse_rfc3339_utc)
            .or_else(|| st.enabled_at.as_deref().and_then(parse_rfc3339_utc))
            .unwrap_or(now_utc);
        Some(base + chrono::Duration::hours(i64::from(interval_hours)))
    }
}

pub(crate) async fn list_backup_records(data_dir: &Path) -> Result<Vec<BackupRecord>, std::io::Error> {
    let backups_dir = data_dir.join("backups");
    if !backups_dir.exists() {
        return Ok(Vec::new());
    }
    let mut rd = fs::read_dir(&backups_dir).await?;
    let mut items = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if validate_backup_filename(&name).is_err() {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let created_at = meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        let kind = classify_backup_kind(&name);
        items.push(BackupRecord {
            name,
            size_bytes: meta.len(),
            created_at,
            kind,
        });
    }
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.name.cmp(&a.name)));
    Ok(items)
}

/// Prune oldest scheduled (`auto-*.db`) backups beyond `retention_count`, leaving manual
/// (`helm-*.db`), pre-restore safety (`pre-restore-*.db`), and any explicitly pinned
/// `preserve_name` snapshot untouched.
pub async fn prune_scheduled_backups(
    data_dir: &Path,
    retention_count: usize,
    preserve_name: Option<&str>,
) -> Result<Vec<String>, std::io::Error> {
    let keep = retention_count.max(1);
    let mut scheduled: Vec<BackupRecord> = list_backup_records(data_dir)
        .await?
        .into_iter()
        .filter(|b| b.kind == BackupKind::Scheduled)
        .collect();
    // Order newest-first by actual modification timestamp first, then millisecond-stamped name,
    // and always pin `preserve_name` at the head so the just-created snapshot is never pruned
    // even across same-second bursts or clock adjustments.
    scheduled.sort_by(|a, b| {
        let a_pinned = preserve_name.is_some_and(|p| p == a.name);
        let b_pinned = preserve_name.is_some_and(|p| p == b.name);
        b_pinned
            .cmp(&a_pinned)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.name.cmp(&a.name))
    });

    let mut pruned = Vec::new();
    if scheduled.len() <= keep {
        return Ok(pruned);
    }
    let backups_dir = data_dir.join("backups");
    for old in scheduled.into_iter().skip(keep) {
        if preserve_name.is_some_and(|p| p == old.name) {
            continue;
        }
        let p = backups_dir.join(&old.name);
        match fs::remove_file(&p).await {
            Ok(()) => pruned.push(old.name),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                warn!(backup = %old.name, error = %e, "Failed to prune rotated scheduled backup");
            }
        }
    }
    Ok(pruned)
}

async fn build_backup_schedule_status(state: &AppState) -> Result<BackupScheduleStatus, ApiError> {
    let config = state.db.get_backup_schedule_config().await?;
    let st = state.db.get_backup_schedule_state().await?;
    let now = Utc::now();
    let next_run_at = compute_next_scheduled_backup(&config, &st, now).map(|dt| dt.to_rfc3339());
    let scheduled_backup_count = list_backup_records(&state.data_dir)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|b| b.kind == BackupKind::Scheduled)
        .count();
    let (_, server_timezone) = helm_worker::current_schedule_slot_and_tz();
    Ok(BackupScheduleStatus {
        config,
        enabled_at: st.enabled_at,
        last_run_at: st.last_run_at,
        last_backup_name: st.last_backup_name,
        last_error: st.last_error,
        last_pruned_count: st.last_pruned_count,
        next_run_at,
        scheduled_backup_count,
        server_timezone,
    })
}

/// Persist `BackupScheduleConfig` under the backup lock, maintaining `enabled_at` transitions
/// identically whether updated via `/system/backups/schedule` or `/system/settings`.
pub async fn save_backup_schedule_config(
    state: &AppState,
    cfg: &BackupScheduleConfig,
) -> Result<(), ApiError> {
    if let Err(msg) = cfg.validate() {
        return Err(ApiError::bad_request(msg));
    }
    {
        let _backup_guard = state.backups.lock.lock().await;
        let prev_cfg = state.db.get_backup_schedule_config().await?;
        let mut st = state.db.get_backup_schedule_state().await?;
        if cfg.enabled && !prev_cfg.enabled {
            st.enabled_at = Some(Utc::now().to_rfc3339());
            st.last_error = None;
            state.db.set_backup_schedule_state(&st).await?;
        } else if !cfg.enabled && prev_cfg.enabled {
            st.enabled_at = None;
            state.db.set_backup_schedule_state(&st).await?;
        }
        state.db.set_backup_schedule_config(cfg).await?;
    }
    state.backups.wake.notify_one();
    Ok(())
}

pub async fn execute_scheduled_backup(
    state: &AppState,
    only_if_due: bool,
) -> Result<Option<(BackupRecord, Vec<String>)>, anyhow::Error> {
    let _backup_guard = state.backups.lock.lock().await;
    let config = state.db.get_backup_schedule_config().await?;
    let mut st = state.db.get_backup_schedule_state().await?;

    let now = Utc::now();
    if only_if_due {
        if !config.enabled {
            return Ok(None);
        }
        let Some(next) = compute_next_scheduled_backup(&config, &st, now) else {
            return Ok(None);
        };
        if now < next {
            return Ok(None);
        }
    }

    let backups_dir = state.data_dir.join("backups");
    let stamp = now.format("%Y%m%d-%H%M%S-%3f");
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    let name = format!("auto-{stamp}-{suffix}.db");
    let dest = backups_dir.join(&name);

    let mut run_guard = crate::backup_status::BackupRunGuard::begin(
        state,
        crate::backup_status::BackupOperationKind::Backup,
        BackupKind::Scheduled,
        name.clone(),
        "snapshotting",
        Some(dest.clone()),
    );

    match state.db.backup_to(&dest).await {
        Ok(size_bytes) => {
            run_guard.set_stage("pruning");
            let pruned = prune_scheduled_backups(
                &state.data_dir,
                config.retention_count as usize,
                Some(&name),
            )
            .await
            .unwrap_or_default();
            let now_iso = Utc::now().to_rfc3339();
            st.last_run_at = Some(now_iso.clone());
            st.last_backup_name = Some(name.clone());
            st.last_error = None;
            st.last_pruned_count = pruned.len();
            let _ = state.db.set_backup_schedule_state(&st).await;
            run_guard.finish_ok(Some(size_bytes), pruned.len());
            info!(
                backup = %name,
                size_bytes,
                pruned = pruned.len(),
                "Scheduled SQLite backup completed"
            );
            Ok(Some((
                BackupRecord {
                    name,
                    size_bytes,
                    created_at: now_iso,
                    kind: BackupKind::Scheduled,
                },
                pruned,
            )))
        }
        Err(err) => {
            let msg = err.to_string();
            st.last_error = Some(msg.clone());
            let _ = state.db.set_backup_schedule_state(&st).await;
            run_guard.finish_err(msg.clone());
            warn!(error = %msg, "Scheduled SQLite backup failed");
            Err(err)
        }
    }
}

pub fn spawn_backup_scheduler_loop(state: AppState) {
    tokio::spawn(async move {
        loop {
            let wait_secs = match (
                state.db.get_backup_schedule_config().await,
                state.db.get_backup_schedule_state().await,
            ) {
                (Ok(cfg), Ok(st)) if cfg.enabled => {
                    let now = Utc::now();
                    if let Some(next) = compute_next_scheduled_backup(&cfg, &st, now) {
                        if now >= next {
                            match execute_scheduled_backup(&state, true).await {
                                Ok(_) => 60,
                                Err(err) => {
                                    warn!(error = %err, "Scheduled backup run failed; retrying in 5 minutes");
                                    300
                                }
                            }
                        } else {
                            (next - now).num_seconds().clamp(5, 60) as u64
                        }
                    } else {
                        60
                    }
                }
                _ => 60,
            };

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                _ = state.backups.wake.notified() => {}
            }
        }
    });
}

pub async fn get_backup_schedule(State(state): State<AppState>) -> ApiResult<BackupScheduleStatus> {
    Ok(Json(build_backup_schedule_status(&state).await?))
}

pub async fn put_backup_schedule(
    State(state): State<AppState>,
    Json(req): Json<BackupScheduleConfig>,
) -> ApiResult<BackupScheduleStatus> {
    save_backup_schedule_config(&state, &req).await?;
    Ok(Json(build_backup_schedule_status(&state).await?))
}

pub async fn run_scheduled_backup_now(
    State(state): State<AppState>,
) -> ApiResult<RunScheduledBackupResponse> {
    let (backup, pruned_names) = execute_scheduled_backup(&state, false)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Scheduled backup did not produce a snapshot"))?;
    let status = build_backup_schedule_status(&state).await?;
    Ok(Json(RunScheduledBackupResponse {
        backup,
        pruned_names,
        status,
    }))
}

pub async fn list_backups(State(state): State<AppState>) -> ApiResult<Vec<BackupRecord>> {
    Ok(Json(list_backup_records(&state.data_dir).await?))
}

pub async fn download_backup(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> std::result::Result<Response, ApiError> {
    let safe_name = validate_backup_filename(&name)?;
    let path = resolve_backup_path(&state.data_dir, &safe_name)?;
    let file = fs::File::open(&path).await?;
    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/vnd.sqlite3")
        .header(
            CONTENT_DISPOSITION,
            format!("attachment; filename=\"{safe_name}\""),
        )
        .body(body)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(resp)
}

pub async fn delete_backup(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let safe_name = validate_backup_filename(&name)?;
    let _guard = state.backups.lock.try_lock().map_err(|_| {
        ApiError::conflict("Cannot delete a snapshot during a backup or restore")
    })?;
    let path = resolve_backup_path(&state.data_dir, &safe_name)?;
    fs::remove_file(&path).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBackupRequest {
    #[serde(default)]
    pub include_auth: bool,
}

pub async fn restore_backup(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let req: RestoreBackupRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        RestoreBackupRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("Invalid restore options JSON: {e}")))?
    };
    let include_auth = req.include_auth;

    // Hold BOTH the exclusive worker/scheduler state lock AND the exclusive scan barrier (after
    // stopping all folder watchers and draining any in-flight scans) across activity checks,
    // pre-restore safety snapshot, transactional SQLite restore, and recovery so neither workers
    // nor scans/watchers can mutate the DB during or right after restore.
    // Scans acquire file leases while holding the shared scan barrier.
    let _backup_guard = state.backups.lock.lock().await;
    let _scan_guard = state.watchers.drain_and_lock_scans().await;
    let _state_guard = state.workers.lock_state().await;

    let active = state.workers.active_job_count().await;
    let locked = state.workers.locked_file_ids().await.len();
    if active > 0 || locked > 0 {
        let _ = state.watchers.sync_watchers().await;
        return Err(ApiError::conflict(format!(
            "Cannot restore database while {active} job(s) / {locked} file operation(s) are active; pause nodes or wait for completion first"
        )));
    }
    let backup_path = match resolve_backup_path(&state.data_dir, &name) {
        Ok(p) => p,
        Err(e) => {
            let _ = state.watchers.sync_watchers().await;
            return Err(e);
        }
    };

    // Always capture an automatic collision-resistant safety snapshot before restoring and abort
    // cleanly if creation fails.
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let suffix = &Uuid::new_v4().simple().to_string()[..8];
    let safety_name = format!("pre-restore-{stamp}-{suffix}.db");
    let pre_snap = state.data_dir.join("backups").join(&safety_name);
    let mut run_guard = crate::backup_status::BackupRunGuard::begin(
        &state,
        crate::backup_status::BackupOperationKind::Restore,
        BackupKind::PreRestore,
        name.clone(),
        "safety_backup",
        Some(pre_snap.clone()),
    );
    if let Err(e) = state.db.backup_to(&pre_snap).await {
        run_guard.finish_err(format!("Pre-restore safety backup failed: {e}"));
        let _ = state.watchers.sync_watchers().await;
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Pre-restore safety backup failed: {e}"),
        ));
    }

    run_guard.set_stage("restoring");
    let restored_tables = match state.db.restore_from(&backup_path, include_auth).await {
        Ok(n) => n,
        Err(e) => {
            run_guard.finish_err(e.to_string());
            let _ = state.watchers.sync_watchers().await;
            return Err(ApiError::bad_request(e.to_string()));
        }
    };

    run_guard.set_stage("recovering");
    // Reconcile any in-flight jobs/files/remote nodes captured in a hot snapshot so restored
    // records are never stranded in `processing` / `running` state.
    let recovered_jobs = match state.db.recover_stale_processing().await {
        Ok(n) => n,
        Err(e) => {
            run_guard.finish_err(e.to_string());
            let _ = state.watchers.sync_watchers().await;
            return Err(e.into());
        }
    };
    let _ = state.watchers.sync_watchers().await;
    if let Err(e) = state.db.mark_all_remote_nodes_offline().await {
        run_guard.finish_err(e.to_string());
        return Err(e.into());
    }
    // A snapshot's VRAM reading cannot authorize new work. Remote nodes must
    // send another heartbeat, and the local sampler will refresh on its next tick.
    if let Err(e) = state
        .db
        .update_node_metrics(helm_worker::EMBEDDED_NODE_ID, &NodeMetrics::default())
        .await
    {
        run_guard.finish_err(e.to_string());
        return Err(e.into());
    }
    let nodes = match state.db.list_nodes().await {
        Ok(list) => list,
        Err(e) => {
            run_guard.finish_err(e.to_string());
            return Err(e.into());
        }
    };
    for node in nodes {
        state.workers.push_node_config_update(&node).await;
    }

    let restored_size = std::fs::metadata(&backup_path).ok().map(|m| m.len());
    run_guard.finish_ok(restored_size, 0);

    drop(_scan_guard);
    drop(_state_guard);
    drop(_backup_guard);
    state.backups.wake.notify_one();
    state.workers.notify_work();

    Ok(Json(json!({
        "ok": true,
        "restoredFrom": name,
        "restoredTables": restored_tables,
        "recoveredJobs": recovered_jobs,
        "authPreserved": !include_auth,
        "safetyBackup": safety_name,
    })))
}
