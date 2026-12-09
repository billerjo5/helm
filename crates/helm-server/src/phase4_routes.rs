use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Utc};
use helm_core::*;
use helm_flow::{
    dispatch_integration, run_external_plugin, test_integration, PluginExecutionInput,
    PluginFileContext,
};
use serde_json::json;
use tokio::fs;
use tokio::sync::watch;
use tokio_util::io::ReaderStream;
use tracing::{info, warn};

use crate::{ApiError, ApiResult, AppState};

// ─── Plugins API ─────────────────────────────────────────────────────────────

pub async fn list_plugins(State(state): State<AppState>) -> ApiResult<Vec<PluginRecord>> {
    Ok(Json(state.db.list_plugins().await?))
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
    let plugin = state
        .db
        .get_plugin(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Plugin not found"))?;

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
            subtitle_codecs: vec!["subrip".into()],
            duration_secs: Some(5400.0),
            bitrate_bps: Some(3_700_000),
            probe_json: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            output_path: None,
            last_error: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        }
    };

    let plugins_root = state.data_dir.join("plugins");
    let test_cache = state.data_dir.join("plugin-test-cache");
    fs::create_dir_all(&test_cache).await?;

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
        file: PluginFileContext::from(&file),
        cache_dir: test_cache.to_string_lossy().to_string(),
        variables: serde_json::Map::new(),
    };

    let (_tx, cancel_rx) = watch::channel(false);
    match run_external_plugin(&plugin, &plugins_root, &input, None, &cancel_rx).await {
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

pub async fn list_integrations(State(state): State<AppState>) -> ApiResult<Vec<IntegrationRecord>> {
    Ok(Json(state.db.list_integrations().await?))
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
        Ok(res) => {
            let status_str = if res.ok { "ok" } else { "error" };
            let _ = state
                .db
                .record_integration_result(&integ.record.id, status_str, &res.message)
                .await;
            Ok(Json(res))
        }
        Err(err) => {
            let msg = err.to_string();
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
/// subscribed to matching events (with a per-integration cooldown to prevent notification storms).
pub fn spawn_integration_event_loop(state: AppState) {
    tokio::spawn(async move {
        let mut rx = state.events.subscribe();
        let mut last_fired: HashMap<(String, String), Instant> = HashMap::new();

        loop {
            let Ok(ev) = rx.recv().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                rx = state.events.subscribe();
                continue;
            };

            let matched: Option<(&'static str, String, serde_json::Value)> = match &ev {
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

            let Some((ev_name, summary, payload)) = matched else {
                continue;
            };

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
                let key = (integ.record.id.clone(), ev_name.to_string());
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
                            let msg = err.to_string();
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

pub async fn list_backups(State(state): State<AppState>) -> ApiResult<Vec<BackupRecord>> {
    let backups_dir = state.data_dir.join("backups");
    if !backups_dir.exists() {
        return Ok(Json(Vec::new()));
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
        items.push(BackupRecord {
            name,
            size_bytes: meta.len(),
            created_at,
        });
    }
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.name.cmp(&a.name)));
    Ok(Json(items))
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
    let path = resolve_backup_path(&state.data_dir, &name)?;
    fs::remove_file(&path).await?;
    Ok(Json(json!({ "deleted": true })))
}

pub async fn restore_backup(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let active = state.workers.active_job_count().await;
    if active > 0 {
        return Err(ApiError::conflict(format!(
            "Cannot restore database while {active} job(s) are running; pause nodes or cancel active jobs first"
        )));
    }
    let backup_path = resolve_backup_path(&state.data_dir, &name)?;

    // Always capture an automatic safety snapshot before restoring
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let pre_snap = state
        .data_dir
        .join("backups")
        .join(format!("pre-restore-{stamp}.db"));
    let _ = state.db.backup_to(&pre_snap).await;

    let restored_tables = state
        .db
        .restore_from(&backup_path)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;

    let _ = state.watchers.sync_watchers().await;
    state.workers.notify_work();

    Ok(Json(json!({
        "ok": true,
        "restoredFrom": name,
        "restoredTables": restored_tables,
        "safetyBackup": pre_snap.file_name().and_then(|n| n.to_str()).unwrap_or(""),
    })))
}
