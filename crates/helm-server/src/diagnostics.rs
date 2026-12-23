use std::collections::BTreeMap;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::Json;
use chrono::{Local, Utc};
use helm_flow::redact_integration_url;
use serde::Deserialize;
use serde_json::{json, Value};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::{filter_public_settings, ApiError, ApiResult, AppState};

fn is_sensitive_env_key(key: &str) -> bool {
    let up = key.to_ascii_uppercase();
    up.contains("SECRET")
        || up.contains("PASSWORD")
        || up.contains("PASSWD")
        || up.contains("TOKEN")
        || up.contains("KEY")
        || up.contains("CREDENTIAL")
        || up.contains("PRIVATE")
}

pub fn collect_redacted_helm_env() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in std::env::vars_os() {
        let k = k.to_string_lossy().into_owned();
        let v = v.to_string_lossy().into_owned();
        if !k.starts_with("HELM_") {
            continue;
        }
        if is_sensitive_env_key(&k)
            || reqwest::Url::parse(&v).is_ok_and(|url| {
                !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
            })
        {
            out.insert(k, "[REDACTED]".to_string());
        } else {
            out.insert(k, v);
        }
    }
    out
}

/// `GET/POST /api/v1/system/time` and `POST /api/v2/get-time-now`
pub async fn get_server_time() -> ApiResult<Value> {
    let utc = Utc::now();
    let local = Local::now();
    let (schedule_slot, timezone) = helm_worker::current_schedule_slot_and_tz();
    Ok(Json(json!({
        "utc": utc.to_rfc3339(),
        "local": local.to_rfc3339(),
        "unixMs": utc.timestamp_millis(),
        "unixSecs": utc.timestamp(),
        "timezone": timezone,
        "offset": local.offset().to_string(),
        "scheduleSlot": schedule_slot,
    })))
}

async fn collect_db_status(state: &AppState) -> Result<Value, ApiError> {
    Ok(state.db.db_status_report().await?)
}

/// `GET/POST /api/v1/system/db-status` and `POST /api/v2/get-db-statuses`
pub async fn get_db_statuses(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(collect_db_status(&state).await?))
}

/// `GET /api/v1/system/db-smoke` and `GET /api/v2/rust/db-smoke`
pub async fn get_db_smoke(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(state.db.db_smoke_report().await?))
}

fn collect_process_snapshot() -> Value {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory().with_cpu(),
    );
    let self_pid = Pid::from_u32(std::process::id());
    let parent_info = sys.process(self_pid).map(|p| {
        json!({
            "pid": self_pid.as_u32(),
            "name": p.name().to_string_lossy(),
            "memoryBytes": p.memory(),
            "cpuPct": p.cpu_usage(),
            "status": format!("{:?}", p.status()),
        })
    });

    let mut children = Vec::new();
    for (pid, proc_info) in sys.processes() {
        if proc_info.parent() == Some(self_pid) {
            children.push(json!({
                "pid": pid.as_u32(),
                "parentPid": self_pid.as_u32(),
                "name": proc_info.name().to_string_lossy(),
                "memoryBytes": proc_info.memory(),
                "cpuPct": proc_info.cpu_usage(),
                "status": format!("{:?}", proc_info.status()),
            }));
        }
    }
    children.sort_by_key(|c| c["pid"].as_u64().unwrap_or(0));

    json!({
        "server": parent_info.unwrap_or_else(|| json!({
            "pid": std::process::id(),
            "name": "helm",
        })),
        "children": children,
        "childCount": children.len(),
    })
}

/// `GET /api/v1/system/processes`
pub async fn get_system_processes() -> ApiResult<Value> {
    let snapshot = tokio::task::spawn_blocking(collect_process_snapshot)
        .await
        .map_err(|e| ApiError::internal(format!("Process snapshot failed: {e}")))?;
    Ok(Json(snapshot))
}

async fn build_debug_category(state: &AppState, category: &str) -> Result<Value, ApiError> {
    let uptime_secs = state.started_at.elapsed().as_secs();
    match category.trim().to_ascii_lowercase().as_str() {
        "server" => {
            let (slot, tz) = helm_worker::current_schedule_slot_and_tz();
            Ok(json!({
                "version": state.version,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "pid": std::process::id(),
                "uptimeSecs": uptime_secs,
                "timezone": tz,
                "scheduleSlot": slot,
                "dataDir": state.data_dir.display().to_string(),
                "hasWebDir": state.web_dir.is_some(),
            }))
        }
        "database" | "db" => collect_db_status(state).await,
        "workers" | "nodes" => {
            let nodes = state.db.list_nodes().await?;
            let waiting = state
                .workers
                .compute_waiting_reasons()
                .await
                .unwrap_or_default();
            Ok(json!({
                "nodeCount": nodes.len(),
                "onlineNodes": nodes.iter().filter(|n| n.status == "online").count(),
                "nodes": nodes.iter().map(|n| json!({
                    "id": n.id,
                    "name": n.name,
                    "status": n.status,
                    "online": n.status == "online",
                    "isEmbedded": n.is_embedded,
                    "paused": n.paused,
                    "workerLimits": n.worker_limits,
                    "tags": n.tags,
                })).collect::<Vec<_>>(),
                "waitingReasons": waiting,
            }))
        }
        "queues" => {
            let summary = state
                .db
                .dashboard_summary(&state.version, uptime_secs)
                .await?;
            let active_scans = state.watchers.active_scan_library_ids();
            Ok(json!({
                "totalFiles": summary.total_files,
                "queuedTranscode": summary.queued_transcode,
                "processing": summary.processing,
                "staged": summary.staged,
                "completed": summary.completed,
                "skipped": summary.skipped,
                "transcodeErrors": summary.transcode_errors,
                "healthQueued": summary.health_queued,
                "healthy": summary.healthy,
                "healthErrors": summary.health_errors,
                "activeJobs": summary.active_jobs.len(),
                "activeScans": active_scans,
            }))
        }
        "auth" => {
            let enabled = state.db.is_auth_enabled().await?;
            let users = state.db.count_users().await?;
            let keys = state.db.list_api_keys().await?;
            Ok(json!({
                "authEnabled": enabled,
                "userCount": users,
                "apiKeyCount": keys.len(),
                "hasSigningSecret": state.auth_runtime.signing_secret.is_some(),
                "envSsoProviders": state.auth_runtime.env_sso_providers.keys().collect::<Vec<_>>(),
            }))
        }
        "env" => Ok(json!({
            "redacted": true,
            "variables": collect_redacted_helm_env(),
        })),
        "processes" => tokio::task::spawn_blocking(collect_process_snapshot)
            .await
            .map_err(|e| ApiError::internal(format!("Process snapshot failed: {e}"))),
        "integrations" => {
            let items = state.db.list_integrations().await?;
            Ok(json!({
                "count": items.len(),
                "items": items.iter().map(|i| json!({
                    "id": i.id,
                    "name": i.name,
                    "kind": i.kind.as_str(),
                    "enabled": i.enabled,
                    "url": redact_integration_url(&i.url, i.kind),
                    "hasApiKey": i.has_api_key,
                    "events": i.events,
                    "lastStatus": i.last_status,
                })).collect::<Vec<_>>(),
            }))
        }
        other => Err(ApiError::bad_request(format!(
            "Unknown debug category '{other}'. Valid categories: server, database, workers, queues, auth, env, processes, integrations"
        ))),
    }
}

/// `GET /api/v1/system/debug` (admin-only consolidated diagnostics report; secrets redacted)
pub async fn get_system_debug(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({
        "generatedAt": Utc::now().to_rfc3339(),
        "server": build_debug_category(&state, "server").await?,
        "database": build_debug_category(&state, "database").await?,
        "workers": build_debug_category(&state, "workers").await?,
        "queues": build_debug_category(&state, "queues").await?,
        "auth": build_debug_category(&state, "auth").await?,
        "env": build_debug_category(&state, "env").await?,
        "processes": build_debug_category(&state, "processes").await?,
        "integrations": build_debug_category(&state, "integrations").await?,
    })))
}

/// `GET /api/v1/system/debug/{category}` (admin-only named diagnostics category)
pub async fn get_system_debug_category(
    State(state): State<AppState>,
    AxumPath(category): AxumPath<String>,
) -> ApiResult<Value> {
    let data = build_debug_category(&state, &category).await?;
    Ok(Json(json!({
        "category": category.trim().to_ascii_lowercase(),
        "generatedAt": Utc::now().to_rfc3339(),
        "data": data,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct ToolHelpQuery {
    pub topic: Option<String>,
}

/// `GET /api/v1/system/tool-help/{tool}` — safely run allowlisted media tool help commands.
pub async fn get_tool_help(
    AxumPath(tool): AxumPath<String>,
    Query(q): Query<ToolHelpQuery>,
) -> ApiResult<Value> {
    let norm = tool.trim().to_ascii_lowercase();
    let (binary, base_args): (&str, Vec<&str>) = match norm.as_str() {
        "ffmpeg" => ("ffmpeg", vec!["-hide_banner", "-h"]),
        "ffprobe" => ("ffprobe", vec!["-hide_banner", "-h"]),
        "handbrake" | "handbrakecli" => ("HandBrakeCLI", vec!["--help"]),
        "mkvpropedit" => ("mkvpropedit", vec!["--help"]),
        "mkvmerge" => ("mkvmerge", vec!["--help"]),
        other => {
            return Err(ApiError::bad_request(format!(
                "Unsupported tool '{other}'. Allowed tools: ffmpeg, ffprobe, handbrake, mkvpropedit, mkvmerge"
            )));
        }
    };

    let mut args: Vec<String> = base_args.into_iter().map(str::to_string).collect();
    if let Some(topic) = q.topic.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if topic.len() > 64
            || !topic
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=' | b':' | b'.'))
        {
            return Err(ApiError::bad_request("Invalid tool help topic"));
        }
        if matches!(norm.as_str(), "ffmpeg" | "ffprobe") {
            args.push(topic.to_string());
        }
    }

    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(&args);
    let output = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .map_err(|_| ApiError::internal(format!("Timed out running '{binary}' help")))?
        .map_err(|e| ApiError::not_found(format!("Tool '{binary}' is not available on server: {e}")))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = if stdout.trim().is_empty() {
        stderr.to_string()
    } else {
        stdout.to_string()
    };

    Ok(Json(json!({
        "tool": norm,
        "binary": binary,
        "topic": q.topic,
        "exitCode": output.status.code(),
        "output": combined.chars().take(65_536).collect::<String>(),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbExportRequest {
    pub collection: String,
    pub mode: Option<String>,
    pub id: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// Safe read-only administrative collection export (`POST /api/v1/system/db-export` and
/// `POST /api/v2/cruddb`). Mutations are explicitly rejected; secrets & credential hashes are never
/// exported.
pub async fn db_export_readonly(
    State(state): State<AppState>,
    Json(req): Json<DbExportRequest>,
) -> ApiResult<Value> {
    if let Some(mode) = req.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let lower = mode.to_ascii_lowercase();
        if !matches!(lower.as_str(), "getall" | "getbyid" | "get" | "read" | "export" | "list") {
            return Err(ApiError::forbidden(format!(
                "Direct database mutation mode '{mode}' is disabled by design; use typed /api/v1 resource endpoints"
            )));
        }
    }

    let limit = req.limit.unwrap_or(100).clamp(1, 500);
    let offset = req.offset.unwrap_or(0);
    let query_offset = i64::try_from(offset)
        .map_err(|_| ApiError::bad_request("Offset exceeds supported range"))?;
    let id_filter = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let col = req.collection.trim().to_ascii_lowercase();
    let records: Vec<Value> = match col.as_str() {
        "libraries" | "librarysettingsjsondb" => {
            let mut items = state.db.list_libraries().await?;
            if let Some(id) = id_filter {
                items.retain(|x| x.id == id);
            }
            items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|mut x| {
                    x.variables.clear();
                    serde_json::to_value(x).unwrap_or(Value::Null)
                })
                .collect()
        }
        "files" | "media_files" | "filejsondb" => {
            let items = if let Some(id) = id_filter {
                if offset == 0 {
                    state.db.get_file(id).await?.into_iter().collect()
                } else {
                    Vec::new()
                }
            } else {
                state
                    .db
                    .list_files(helm_db::FileQuery {
                        limit: limit as i64,
                        offset: query_offset,
                        ..Default::default()
                    })
                    .await?
                    .items
            };
            items
                .into_iter()
                .map(|mut file| {
                    file.probe_json = None;
                    file.last_error = None;
                    serde_json::to_value(file).unwrap_or(Value::Null)
                })
                .collect()
        }
        "jobs" => {
            let items = if let Some(id) = id_filter {
                if offset == 0 {
                    state.db.get_job(id).await?.into_iter().collect()
                } else {
                    Vec::new()
                }
            } else {
                state
                    .db
                    .list_jobs_for_export(limit as i64, query_offset)
                    .await?
            };
            items
                .into_iter()
                .map(|mut job| {
                    job.command_preview = None;
                    job.error_summary = None;
                    serde_json::to_value(job).unwrap_or(Value::Null)
                })
                .collect()
        }
        "nodes" => {
            let mut items = state.db.list_nodes().await?;
            if let Some(id) = id_filter {
                items.retain(|x| x.id == id);
            }
            items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|x| serde_json::to_value(x).unwrap_or(Value::Null))
                .collect()
        }
        "flows" => {
            let mut items = state.db.list_flows().await?;
            if let Some(id) = id_filter {
                items.retain(|x| x.id == id);
            }
            items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|mut x| {
                    for node in &mut x.graph.nodes {
                        node.config.clear();
                    }
                    serde_json::to_value(x).unwrap_or(Value::Null)
                })
                .collect()
        }
        "automations" => {
            let mut items = state.db.list_automations().await?;
            if let Some(id) = id_filter {
                items.retain(|x| x.id == id);
            }
            items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|mut x| {
                    x.action_config = Value::Null;
                    x.trigger_config = Value::Null;
                    x.last_message = None;
                    serde_json::to_value(x).unwrap_or(Value::Null)
                })
                .collect()
        }
        "plugins" => {
            let mut items = state.db.list_plugins().await?;
            if let Some(id) = id_filter {
                items.retain(|x| x.id == id || x.slug == id);
            }
            items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|mut x| {
                    x.script_content.clear();
                    x.last_message = None;
                    serde_json::to_value(x).unwrap_or(Value::Null)
                })
                .collect()
        }
        "integrations" => {
            let mut items = state.db.list_integrations().await?;
            if let Some(id) = id_filter {
                items.retain(|x| x.id == id || x.name.eq_ignore_ascii_case(id));
            }
            items
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|mut x| {
                    x.url = redact_integration_url(&x.url, x.kind);
                    x.api_key_hint = None;
                    x.config = Value::Null;
                    x.last_message = None;
                    serde_json::to_value(x).unwrap_or(Value::Null)
                })
                .collect()
        }
        "settings" | "settingsglobaljsondb" => {
            let map = filter_public_settings(state.db.list_settings().await?);
            let mut rows: Vec<Value> = map
                .into_iter()
                .filter(|(k, _)| id_filter.is_none_or(|f| f == k))
                .map(|(k, v)| json!({ "key": k, "value": v }))
                .collect();
            rows.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
            rows.into_iter().skip(offset).take(limit).collect()
        }
        "users" | "user_sessions" | "api_keys" => {
            return Err(ApiError::forbidden(format!(
                "Collection '{col}' contains authentication credentials and cannot be exported via db-export"
            )));
        }
        other => {
            return Err(ApiError::bad_request(format!(
                "Unsupported collection '{other}'. Exportable collections: libraries, files, jobs, nodes, flows, automations, plugins, integrations, settings"
            )));
        }
    };

    Ok(Json(json!({
        "collection": col,
        "readOnly": true,
        "count": records.len(),
        "offset": offset,
        "limit": limit,
        "records": records,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsSchemaQuery {
    pub group: Option<String>,
}

/// `GET /api/v1/system/settings/schema` — describe available global settings, types, defaults,
/// and allowed values (supports `helm ctl settings describe`).
pub async fn get_settings_schema(
    State(state): State<AppState>,
    Query(q): Query<SettingsSchemaQuery>,
) -> ApiResult<Value> {
    let current = filter_public_settings(state.db.list_settings().await?);
    let mut entries = vec![
        json!({
            "key": "queue_order",
            "group": "queue",
            "type": "string",
            "default": "oldest_first",
            "allowedValues": helm_core::QueueOrder::ALL,
            "writable": true,
            "description": "Default global queue ordering for libraries that do not set an override.",
            "currentValue": current.get("queue_order").cloned().unwrap_or_else(|| json!("oldest_first")),
        }),
        json!({
            "key": "queue_priority", "group": "queue", "type": "string",
            "default": "balanced", "allowedValues": ["balanced", "transcode", "health_check"],
            "writable": true,
            "description": "Prefer one queue across eligible workers, or let both pools run independently.",
            "currentValue": current.get("queue_priority").cloned().unwrap_or_else(|| json!("balanced")),
        }),
        json!({
            "key": "alternate_libraries", "group": "queue", "type": "boolean",
            "default": false, "allowedValues": [true, false], "writable": true,
            "description": "Rotate among libraries of equal priority within each queue.",
            "currentValue": current.get("alternate_libraries").cloned().unwrap_or_else(|| json!(false)),
        }),
        json!({
            "key": "use_file_priority", "group": "queue", "type": "boolean",
            "default": true, "allowedValues": [true, false], "writable": true,
            "description": "Honor saved per-file priorities before applying library rotation and sort order.",
            "currentValue": current.get("use_file_priority").cloned().unwrap_or_else(|| json!(true)),
        }),
        json!({
            "key": "backup_schedule",
            "group": "backups",
            "type": "object",
            "default": { "enabled": false, "intervalHours": 24, "preferredHour": 3, "retentionCount": 7 },
            "allowedValues": null,
            "writable": true,
            "description": "Automatic hot SQLite backup schedule configuration.",
            "currentValue": current.get("backup_schedule").cloned().unwrap_or(Value::Null),
        }),
        json!({
            "key": "global_variables",
            "group": "flows",
            "type": "object",
            "default": {},
            "allowedValues": null,
            "writable": true,
            "description": "Global key-value variables available to Flow templates as {{global.*}}.",
            "currentValue": current.get("global_variables").cloned().unwrap_or_else(|| json!({})),
        }),
        json!({
            "key": "auth_enabled",
            "group": "security",
            "type": "boolean",
            "default": false,
            "allowedValues": [true, false],
            "writable": false,
            "description": "Whether local/API authentication is active (managed via /api/v1/auth/mode).",
            "currentValue": state.db.is_auth_enabled().await?,
        }),
        json!({
            "key": "log_level",
            "group": "system",
            "type": "string",
            "default": "info",
            "allowedValues": ["error", "warn", "info", "debug", "trace"],
            "writable": true,
            "description": "Preferred log verbosity label stored for operator visibility.",
            "currentValue": current.get("log_level").cloned().unwrap_or_else(|| json!("info")),
        }),
        json!({
            "key": "server_label",
            "group": "system",
            "type": "string",
            "default": "",
            "allowedValues": null,
            "writable": true,
            "description": "Optional friendly deployment label shown in diagnostics and multi-server views.",
            "currentValue": current.get("server_label").cloned().unwrap_or_else(|| json!("")),
        }),
    ];

    if let Some(grp) = q.group.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        entries.retain(|e| {
            e["group"]
                .as_str()
                .is_some_and(|g| g.eq_ignore_ascii_case(grp))
        });
    }

    Ok(Json(json!({
        "settings": entries,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use std::sync::Arc;

    #[tokio::test]
    async fn diagnostics_endpoints_enforce_admin_and_redact_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let db = helm_db::Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let (events_tx, _) = tokio::sync::broadcast::channel(64);
        let workers = helm_worker::WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            dir.path().to_path_buf(),
            "0.1.0-diag".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: std::time::Instant::now(),
            version: "0.1.0-diag".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
        };

        let app = crate::build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // Setup auth with admin + read key
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/setup"))
                .header(axum::http::header::ORIGIN, &base)
                .json(&json!({ "username": "admin", "password": "AdminPassword123!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let admin_key = db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "diag-admin".into(),
                    scope: helm_core::ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;
        let read_key = db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "diag-read".into(),
                    scope: helm_core::ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;

        // Time endpoint works for read key
        let time_resp = client
            .get(format!("{base}/api/v1/system/time"))
            .header("X-API-Key", &read_key)
            .send()
            .await
            .unwrap();
        assert_eq!(time_resp.status(), StatusCode::OK);
        let time_json: Value = time_resp.json().await.unwrap();
        assert!(time_json["utc"].as_str().is_some());
        assert!(time_json["timezone"].as_str().is_some());

        // Debug / db-status / db-smoke / db-export are strictly admin-only
        for path in [
            "/api/v1/system/debug",
            "/api/v1/system/debug/server",
            "/api/v2/debug",
            "/api/v2/debug-vars/queues",
            "/api/v1/system/db-status",
            "/api/v1/system/db-smoke",
            "/api/v1/system/processes",
        ] {
            assert_eq!(
                client
                    .get(format!("{base}{path}"))
                    .header("X-API-Key", &read_key)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "read key must be forbidden from {path}"
            );
            assert_eq!(
                client
                    .get(format!("{base}{path}"))
                    .header("X-API-Key", &admin_key)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK,
                "admin key must access {path}"
            );
        }

        // Verify db-smoke reports ok=true and applied migrations
        let smoke: Value = client
            .get(format!("{base}/api/v1/system/db-smoke"))
            .header("X-API-Key", &admin_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(smoke["ok"], true);
        assert!(smoke["migrationsApplied"].as_u64().unwrap() >= 20);

        // Verify db-export rejects mutations and users collection, but exports safe collections
        assert_eq!(
            client
                .post(format!("{base}/api/v1/system/db-export"))
                .header("X-API-Key", &admin_key)
                .json(&json!({ "collection": "libraries", "mode": "delete" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/system/db-export"))
                .header("X-API-Key", &admin_key)
                .json(&json!({ "collection": "users" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let export: Value = client
            .post(format!("{base}/api/v1/system/db-export"))
            .header("X-API-Key", &admin_key)
            .json(&json!({ "collection": "libraries" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(export["readOnly"], true);
        assert_eq!(export["collection"], "libraries");

        db.create_integration(helm_core::CreateIntegrationRequest {
            name: "Diagnostic test".into(),
            kind: helm_core::IntegrationKind::Webhook,
            enabled: true,
            url: "https://example.invalid/hooks/private-path-secret".into(),
            api_key: "diagnostic-key-9234".into(),
            events: Vec::new(),
            config: json!({"headers": {"Authorization": "opaque-config-secret"}}),
        })
        .await
        .unwrap();
        let integrations: Value = client
            .post(format!("{base}/api/v1/system/db-export"))
            .header("X-API-Key", &admin_key)
            .json(&json!({ "collection": "integrations" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let record = integrations["records"].as_array().unwrap().first().unwrap();
        assert_eq!(record["url"], "https://example.invalid/•••");
        assert_eq!(record["hasApiKey"], true);
        assert!(record["apiKeyHint"].is_null());
        assert!(record["config"].is_null());

        // Verify settings schema works
        let schema: Value = client
            .get(format!("{base}/api/v1/system/settings/schema?group=queue"))
            .header("X-API-Key", &read_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(schema["settings"][0]["key"], "queue_order");

        task.abort();
    }
}
