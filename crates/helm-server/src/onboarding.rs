//! First-run onboarding wizard state, system readiness checks, and path/cache validation.
//!
//! State is persisted server-wide in the existing `settings` table under the reserved key
//! [`ONBOARDING_SETTING_KEY`] (no SQL migrations required) and protected against generic edits
//! via `PUT /api/v1/system/settings`.
use std::path::{Path, PathBuf};

use axum::extract::{Extension, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use helm_core::WorkerLimits;
use helm_db::{FileQuery, JobListFilter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::AuthIdentity;
use crate::{phase4_routes, ApiError, ApiResult, AppState};

/// Reserved `settings` table key holding durable server-wide first-run onboarding state.
pub const ONBOARDING_SETTING_KEY: &str = "onboarding_state_v1";

const LOW_CACHE_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024; // 5 GiB

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStatus {
    Pending,
    Completed,
    Skipped,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingPath {
    Fresh,
    TdarrMigrate,
    RestoreBackup,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredOnboardingState {
    pub status: Option<OnboardingStatus>,
    pub selected_path: Option<OnboardingPath>,
    pub updated_at: Option<String>,
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExistingDataSummary {
    pub libraries_count: usize,
    pub files_count: i64,
    pub jobs_count: i64,
    pub custom_flows_count: usize,
    pub automations_count: usize,
    pub plugins_count: usize,
    pub integrations_count: usize,
    pub remote_nodes_count: usize,
    pub remote_servers_count: usize,
    pub users_count: i64,
}

impl ExistingDataSummary {
    pub fn has_existing_data(&self) -> bool {
        self.libraries_count > 0
            || self.files_count > 0
            || self.jobs_count > 0
            || self.custom_flows_count > 0
            || self.automations_count > 0
            || self.plugins_count > 0
            || self.integrations_count > 0
            || self.remote_nodes_count > 0
            || self.remote_servers_count > 0
            // A single user is compatible with fresh-install auth bootstrap (LoginScreen or env seed).
            || self.users_count > 1
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolReadinessItem {
    pub key: &'static str,
    pub label: &'static str,
    pub required: bool,
    pub available: bool,
    pub version: Option<String>,
    pub resolved_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathCheckResult {
    pub key: Option<String>,
    pub label: Option<String>,
    pub role: String,
    pub path: String,
    pub resolved_path: Option<String>,
    pub exists: bool,
    pub is_dir: bool,
    pub readable: bool,
    pub writable: Option<bool>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub warnings: Vec<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedWorkerSnapshot {
    pub id: String,
    pub name: String,
    pub status: String,
    pub paused: bool,
    pub worker_limits: WorkerLimits,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateOnboardingRequest {
    pub action: String,
    #[serde(default)]
    pub selected_path: Option<OnboardingPath>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckPathRequest {
    pub path: String,
    #[serde(default = "default_check_role")]
    pub role: String,
    #[serde(default)]
    pub compare_path: Option<String>,
}

fn default_check_role() -> String {
    "source".to_string()
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/system/onboarding",
            get(get_onboarding_status).put(update_onboarding_status),
        )
        .route("/system/onboarding/check-path", post(check_onboarding_path))
}

async fn load_stored_state(state: &AppState) -> Result<StoredOnboardingState, ApiError> {
    let raw = state.db.get_setting(ONBOARDING_SETTING_KEY).await?;
    Ok(raw
        .and_then(|v| serde_json::from_value::<StoredOnboardingState>(v).ok())
        .unwrap_or_default())
}

fn disk_space_for_path(path: &Path) -> (Option<u64>, Option<u64>) {
    #[cfg(unix)]
    {
        let mut probe = Some(path);
        while let Some(p) = probe {
            if p.exists() {
                if let Ok(st) = rustix::fs::statvfs(p) {
                    let frag = if st.f_frsize > 0 {
                        st.f_frsize
                    } else {
                        st.f_bsize
                    };
                    let free = st.f_bavail.saturating_mul(frag);
                    let total = st.f_blocks.saturating_mul(frag);
                    return (Some(free), Some(total));
                }
                break;
            }
            probe = p.parent();
        }
        (None, None)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        (None, None)
    }
}

fn normalize_path_for_compare(p: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(p) {
        return canon;
    }
    let mut suffix = Vec::new();
    let mut cur = p;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(mut canon) = std::fs::canonicalize(parent) {
            for part in suffix.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        cur = parent;
    }
    p.to_path_buf()
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    let na = normalize_path_for_compare(a);
    let nb = normalize_path_for_compare(b);
    na == nb || na.starts_with(&nb) || nb.starts_with(&na)
}

pub fn inspect_directory(
    path: &Path,
    role: &str,
    compare_path: Option<&Path>,
    key: Option<String>,
    label: Option<String>,
) -> PathCheckResult {
    inspect_directory_with_exclusions(path, role, compare_path, &[], key, label)
}

pub fn inspect_directory_with_exclusions(
    path: &Path,
    role: &str,
    compare_path: Option<&Path>,
    existing_library_sources: &[PathBuf],
    key: Option<String>,
    label: Option<String>,
) -> PathCheckResult {
    let raw_display = path.to_string_lossy().to_string();
    let exists = path.exists();
    let is_dir = exists && path.is_dir();
    let resolved_path = if exists {
        std::fs::canonicalize(path)
            .ok()
            .map(|p| p.to_string_lossy().to_string())
    } else {
        None
    };

    let readable = if is_dir {
        std::fs::read_dir(path).is_ok()
    } else {
        false
    };

    // Only explicit `cache` checks probe writability, and never inside any candidate or
    // existing library media source so folder watchers are never triggered.
    let overlaps_compare = compare_path.is_some_and(|other| {
        !other.as_os_str().is_empty() && paths_overlap(path, other)
    });
    let overlaps_existing_library = existing_library_sources
        .iter()
        .any(|src| !src.as_os_str().is_empty() && paths_overlap(path, src));
    let overlaps = overlaps_compare || overlaps_existing_library;

    let writable = (role == "cache" && is_dir && !overlaps)
        .then(|| tempfile::NamedTempFile::new_in(path).is_ok());

    let (free_bytes, total_bytes) = disk_space_for_path(path);
    let mut warnings = Vec::new();

    if !exists {
        warnings.push("Directory does not exist on the server host yet.".to_string());
    } else if !is_dir {
        warnings.push("Path exists but is not a directory.".to_string());
    } else {
        if !readable {
            warnings.push("Helm cannot read this directory (check permissions / container mount).".to_string());
        }
        if writable == Some(false) {
            warnings.push("Cache directory is not writable by the Helm server process.".to_string());
        }
    }

    if role == "cache" || key.as_deref() == Some("cacheDir") {
        if let Some(free) = free_bytes {
            if free < LOW_CACHE_FREE_BYTES {
                warnings.push(
                    "Less than 5 GiB free on the cache volume; transcoding large files may pause or fail."
                        .to_string(),
                );
            }
        }
    }

    if overlaps_compare {
        warnings.push(
            "Cache directory overlaps the media source directory. Choose an isolated cache path."
                .to_string(),
        );
    }
    if overlaps_existing_library {
        let prefix = if role == "runtime" {
            "Default cache directory"
        } else {
            "Cache directory"
        };
        warnings.push(format!(
            "{prefix} overlaps an existing library source directory. Choose an isolated cache path."
        ));
    }

    let ok = exists && is_dir && readable && (role != "cache" || writable == Some(true)) && !overlaps;

    PathCheckResult {
        key,
        label,
        role: role.to_string(),
        path: raw_display,
        resolved_path,
        exists,
        is_dir,
        readable,
        writable,
        free_bytes,
        total_bytes,
        warnings,
        ok,
    }
}

async fn collect_existing_library_sources(state: &AppState) -> Result<Vec<PathBuf>, ApiError> {
    let libraries = state.db.list_libraries().await?;
    Ok(libraries
        .into_iter()
        .flat_map(|lib| lib.source_paths.into_iter())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect())
}

async fn collect_existing_data(state: &AppState) -> Result<ExistingDataSummary, ApiError> {
    let libraries_count = state.db.list_libraries().await?.len();
    let files_count = state
        .db
        .list_files(FileQuery {
            limit: 1,
            ..Default::default()
        })
        .await?
        .total;
    let (_, jobs_count) = state
        .db
        .list_jobs_filtered(&JobListFilter {
            limit: 1,
            include_hidden: true,
            ..Default::default()
        })
        .await?;
    let custom_flows_count = state
        .db
        .list_flows()
        .await?
        .into_iter()
        .filter(|f| !f.is_template && f.template_key.is_none())
        .count();
    let automations_count = state.db.list_automations().await?.len();
    let plugins_count = state.db.list_plugins().await?.len();
    let integrations_count = state.db.list_integrations().await?.len();
    let nodes = state.db.list_nodes().await?;
    let remote_nodes_count = nodes.iter().filter(|n| !n.is_embedded).count();
    let remote_servers_count = state
        .db
        .get_setting(crate::servers::REMOTE_SERVERS_SETTING_KEY)
        .await?
        .and_then(|v| v.as_array().map(|a| a.len()))
        .unwrap_or(0);
    let users_count = state.db.count_users().await?;

    Ok(ExistingDataSummary {
        libraries_count,
        files_count,
        jobs_count,
        custom_flows_count,
        automations_count,
        plugins_count,
        integrations_count,
        remote_nodes_count,
        remote_servers_count,
        users_count,
    })
}

async fn build_onboarding_payload(
    state: &AppState,
    identity: Option<&AuthIdentity>,
) -> Result<Value, ApiError> {
    let stored = load_stored_state(state).await?;
    let existing_data = collect_existing_data(state).await?;
    let has_existing_data = existing_data.has_existing_data();
    let effective_status = stored.status.unwrap_or(OnboardingStatus::Pending);
    let should_auto_show = effective_status == OnboardingStatus::Pending && !has_existing_data;

    let auth_enabled = state.db.is_auth_enabled().await?;
    let has_users = existing_data.users_count > 0;

    let caps = state.workers.capabilities().await;
    let nodes = state.db.list_nodes().await?;
    let total_nodes = nodes.len();
    let online_nodes = nodes.iter().filter(|n| n.status == "online").count();
    let embedded_node = nodes.into_iter().find(|n| n.is_embedded).map(|n| {
        EmbeddedWorkerSnapshot {
            id: n.id,
            name: n.name,
            status: n.status,
            paused: n.paused,
            worker_limits: n.worker_limits,
        }
    });

    let backups_dir = state.data_dir.join("backups");
    let backups_count = phase4_routes::list_backup_records(&state.data_dir)
        .await
        .map(|v| v.len())
        .unwrap_or(0);

    let data_dir = state.runtime.data_dir.clone();
    let cache_dir = state.runtime.cache_dir.clone();
    let logs_dir = state.runtime.logs_dir.clone();
    let existing_library_sources = collect_existing_library_sources(state).await?;
    let path_checks = tokio::task::spawn_blocking(move || {
        vec![
            inspect_directory_with_exclusions(
                &data_dir,
                "runtime",
                None,
                &[],
                Some("dataDir".to_string()),
                Some("Data Directory".to_string()),
            ),
            inspect_directory_with_exclusions(
                &cache_dir,
                "runtime",
                None,
                &existing_library_sources,
                Some("cacheDir".to_string()),
                Some("Default Cache Directory".to_string()),
            ),
            inspect_directory_with_exclusions(
                &logs_dir,
                "runtime",
                None,
                &[],
                Some("logsDir".to_string()),
                Some("Logs Directory".to_string()),
            ),
        ]
    })
    .await
    .map_err(|e| ApiError::internal(format!("Path readiness probe failed: {e}")))?;

    let tools = vec![
        ToolReadinessItem {
            key: "ffmpeg",
            label: "FFmpeg",
            required: true,
            available: caps.ffmpeg_version.is_some(),
            version: caps.ffmpeg_version.clone(),
            resolved_path: caps.tool_paths.get("ffmpeg").cloned(),
        },
        ToolReadinessItem {
            key: "ffprobe",
            label: "FFprobe",
            required: true,
            available: caps.ffprobe_version.is_some(),
            version: caps.ffprobe_version.clone(),
            resolved_path: caps.tool_paths.get("ffprobe").cloned(),
        },
        ToolReadinessItem {
            key: "handbrake",
            label: "HandBrakeCLI",
            required: false,
            available: caps.handbrake_version.is_some(),
            version: caps.handbrake_version.clone(),
            resolved_path: caps.tool_paths.get("handbrake").cloned(),
        },
        ToolReadinessItem {
            key: "mkvmerge",
            label: "MKVToolNix (mkvmerge)",
            required: false,
            available: caps.mkvmerge_version.is_some(),
            version: caps.mkvmerge_version.clone(),
            resolved_path: caps.tool_paths.get("mkvmerge").cloned(),
        },
        ToolReadinessItem {
            key: "mkvpropedit",
            label: "MKVToolNix (mkvpropedit)",
            required: false,
            available: caps.mkvpropedit_version.is_some(),
            version: caps.mkvpropedit_version.clone(),
            resolved_path: caps.tool_paths.get("mkvpropedit").cloned(),
        },
        ToolReadinessItem {
            key: "vmaf",
            label: "VMAF CLI",
            required: false,
            available: caps.vmaf_version.is_some(),
            version: caps.vmaf_version.clone(),
            resolved_path: caps.tool_paths.get("vmaf").cloned(),
        },
        ToolReadinessItem {
            key: "ccextractor",
            label: "CCExtractor",
            required: false,
            available: caps.ccextractor_version.is_some(),
            version: caps.ccextractor_version.clone(),
            resolved_path: caps.tool_paths.get("ccextractor").cloned(),
        },
    ];

    Ok(json!({
        "status": effective_status,
        "selectedPath": stored.selected_path,
        "updatedAt": stored.updated_at,
        "updatedBy": stored.updated_by,
        "eligible": true,
        "hasExistingData": has_existing_data,
        "existingDataSummary": existing_data,
        "shouldAutoShow": should_auto_show,
        "auth": {
            "authEnabled": auth_enabled,
            "hasUsers": has_users,
            "authMethod": identity.map(|i| i.auth_method.as_str()).unwrap_or(if auth_enabled { "session" } else { "open" }),
            "username": identity.and_then(|i| i.user.as_ref().map(|u| u.username.as_str())),
        },
        "readiness": {
            "tools": tools,
            "gpu": {
                "hwEncoders": caps.hw_encoders,
                "gpus": caps.gpus,
                "hasHardwareAccel": !caps.hw_encoders.is_empty(),
            },
            "host": {
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "cpuCores": caps.cpu_cores,
                "totalMemoryBytes": caps.total_memory_bytes,
                "inContainer": state.runtime.in_container,
                "internalWorker": state.runtime.internal_worker,
                "version": state.version,
            },
            "paths": path_checks,
            "workers": {
                "internalWorkerEnabled": state.runtime.internal_worker,
                "totalNodes": total_nodes,
                "onlineNodes": online_nodes,
                "embeddedNode": embedded_node,
            },
            "backupsCount": backups_count,
            "backupsDir": backups_dir.to_string_lossy(),
        },
    }))
}

async fn get_onboarding_status(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult<Value> {
    let id_ref = identity.as_ref().map(|Extension(id)| id);
    Ok(Json(build_onboarding_payload(&state, id_ref).await?))
}

async fn update_onboarding_status(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(req): Json<UpdateOnboardingRequest>,
) -> ApiResult<Value> {
    let action = req.action.trim().to_ascii_lowercase();
    let id_ref = identity.as_ref().map(|Extension(id)| id);
    let actor = id_ref
        .and_then(|id| id.user.as_ref().map(|u| u.username.clone()))
        .or_else(|| id_ref.map(|id| id.auth_method.clone()))
        .unwrap_or_else(|| "open".to_string());

    let mut stored = load_stored_state(&state).await?;
    let now = Utc::now().to_rfc3339();

    match action.as_str() {
        "complete" => {
            stored.status = Some(OnboardingStatus::Completed);
            if req.selected_path.is_some() {
                stored.selected_path = req.selected_path;
            }
            stored.updated_at = Some(now);
            stored.updated_by = Some(actor);
        }
        "skip" => {
            stored.status = Some(OnboardingStatus::Skipped);
            stored.updated_at = Some(now);
            stored.updated_by = Some(actor);
        }
        "reset" => {
            stored.status = Some(OnboardingStatus::Pending);
            stored.selected_path = None;
            stored.updated_at = Some(now);
            stored.updated_by = Some(actor);
        }
        other => {
            return Err(ApiError::bad_request(format!(
                "Invalid onboarding action '{other}' (expected 'complete', 'skip', or 'reset')"
            )));
        }
    }

    let val = serde_json::to_value(&stored)
        .map_err(|e| ApiError::internal(format!("Failed to serialize onboarding state: {e}")))?;
    state.db.set_setting(ONBOARDING_SETTING_KEY, &val).await?;

    Ok(Json(build_onboarding_payload(&state, id_ref).await?))
}

async fn check_onboarding_path(
    State(state): State<AppState>,
    Json(req): Json<CheckPathRequest>,
) -> ApiResult<PathCheckResult> {
    let raw_path = req.path.trim().to_string();
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err(ApiError::bad_request(
            "Provide a non-empty directory path without NUL bytes",
        ));
    }
    let role = req.role.trim().to_ascii_lowercase();
    if !matches!(role.as_str(), "source" | "cache") {
        return Err(ApiError::bad_request(
            "Invalid path role (expected 'source' or 'cache')",
        ));
    }
    let compare = req
        .compare_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .map(PathBuf::from);
    let existing_library_sources = if role == "cache" {
        collect_existing_library_sources(&state).await?
    } else {
        Vec::new()
    };

    let result = tokio::task::spawn_blocking(move || {
        inspect_directory_with_exclusions(
            Path::new(&raw_path),
            &role,
            compare.as_deref(),
            &existing_library_sources,
            None,
            None,
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("Path check task failed: {e}")))?;

    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use axum::body::Body;
    use axum::http::{header, Method, Request, StatusCode};
    use helm_core::{
        ApiKeyScope, CreateApiKeyRequest, CreateFlowRequest, CreateLibraryRequest, FlowGraph,
        LiveEvent, UserRole,
    };
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use serde_json::{json, Value};
    use tempfile::TempDir;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    use super::*;
    use crate::{auth, build_router, oidc, scanner::FolderWatchManager, BackupCoordinator};

    async fn test_app() -> (TempDir, AppState, axum::Router) {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let cache_dir = data_dir.join("cache");
        let logs_dir = data_dir.join("logs");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::create_dir_all(&logs_dir).unwrap();

        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(32);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "0.1.0-test".into(),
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
            runtime: crate::runtime::RuntimeContext::for_tests(&data_dir),
            data_dir,
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: auth::AuthRuntime::default(),
        };
        let router = build_router(state.clone());
        (dir, state, router)
    }

    async fn send_json(
        router: &axum::Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
        api_key: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(k) = api_key {
            builder = builder.header("x-api-key", k);
        }
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, parsed)
    }

    #[tokio::test]
    async fn fresh_open_install_auto_shows_and_persists_skip_complete_reset() {
        let (_dir, state, app) = test_app().await;

        // Seed built-in starter templates as run_server does on fresh installs;
        // seeded templates must NOT trigger existing-data suppression.
        crate::seed_initial_starter_templates(&state.db)
            .await
            .unwrap();

        let (st, body) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["status"], "pending");
        assert_eq!(body["hasExistingData"], false);
        assert_eq!(body["shouldAutoShow"], true);
        assert_eq!(body["eligible"], true);
        assert!(body["readiness"]["tools"].as_array().unwrap().len() >= 2);
        assert_eq!(body["readiness"]["paths"].as_array().unwrap().len(), 3);

        // Skip persists server-wide and suppresses auto-show
        let (st, skipped) = send_json(
            &app,
            Method::PUT,
            "/api/v1/system/onboarding",
            Some(json!({ "action": "skip" })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(skipped["status"], "skipped");
        assert_eq!(skipped["shouldAutoShow"], false);

        // Subsequent GET reflects durable skipped state
        let (st, reload) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reload["status"], "skipped");
        assert_eq!(reload["shouldAutoShow"], false);

        // Complete with selected path
        let (st, done) = send_json(
            &app,
            Method::PUT,
            "/api/v1/system/onboarding",
            Some(json!({ "action": "complete", "selectedPath": "fresh" })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(done["status"], "completed");
        assert_eq!(done["selectedPath"], "fresh");
        assert_eq!(done["shouldAutoShow"], false);

        // Reset returns to pending
        let (st, reset) = send_json(
            &app,
            Method::PUT,
            "/api/v1/system/onboarding",
            Some(json!({ "action": "reset" })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reset["status"], "pending");
        assert_eq!(reset["shouldAutoShow"], true);
    }

    #[tokio::test]
    async fn existing_data_suppresses_auto_show_to_avoid_hijacking_upgrades() {
        let (dir, state, app) = test_app().await;

        let src = dir.path().join("media");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        state
            .db
            .create_library(
                serde_json::from_value::<CreateLibraryRequest>(json!({
                    "name": "Existing Movies",
                    "sourcePaths": [src],
                    "cacheDir": cache
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        let (st, body) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["status"], "pending");
        assert_eq!(body["hasExistingData"], true);
        assert_eq!(body["existingDataSummary"]["librariesCount"], 1);
        assert_eq!(body["shouldAutoShow"], false);
    }

    #[tokio::test]
    async fn custom_flow_suppresses_auto_show() {
        let (_dir, state, app) = test_app().await;

        state
            .db
            .create_flow(CreateFlowRequest {
                name: "My Custom Pipeline".into(),
                description: "User-built flow".into(),
                graph: FlowGraph {
                    nodes: vec![],
                    edges: vec![],
                },
                is_template: false,
            })
            .await
            .unwrap();

        let (st, body) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["hasExistingData"], true);
        assert_eq!(body["existingDataSummary"]["customFlowsCount"], 1);
        assert_eq!(body["shouldAutoShow"], false);
    }

    #[tokio::test]
    async fn auth_bootstrap_compatibility_and_admin_only_enforcement() {
        let (_dir, state, app) = test_app().await;

        // Bootstrap initial admin (simulating LoginScreen or HELM_AUTH_MODE=required + single admin)
        let hash = auth::hash_password("supersecret123".into()).await.unwrap();
        state
            .db
            .create_initial_admin_user("admin", &hash)
            .await
            .unwrap();
        state.db.set_auth_enabled(true).await.unwrap();

        let admin_key = state
            .db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "admin-key".into(),
                    scope: ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;
        let write_key = state
            .db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "operator-key".into(),
                    scope: ApiKeyScope::Write,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;
        let read_key = state
            .db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "viewer-key".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;

        // Unauthenticated -> 401
        let (st, _) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // Read & Write keys -> 403 Forbidden
        let (st, _) = send_json(
            &app,
            Method::GET,
            "/api/v1/system/onboarding",
            None,
            Some(&read_key),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = send_json(
            &app,
            Method::GET,
            "/api/v1/system/onboarding",
            None,
            Some(&write_key),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({ "path": "/", "role": "source" })),
            Some(&write_key),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Single bootstrapped admin on a fresh DB STILL gets shouldAutoShow == true!
        let (st, body) = send_json(
            &app,
            Method::GET,
            "/api/v1/system/onboarding",
            None,
            Some(&admin_key),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["auth"]["authEnabled"], true);
        assert_eq!(body["auth"]["hasUsers"], true);
        assert_eq!(body["hasExistingData"], false);
        assert_eq!(body["shouldAutoShow"], true);

        // Creating a second user marks the install as having existing multi-user setup
        let hash2 = auth::hash_password("operatorpass123".into()).await.unwrap();
        state
            .db
            .create_user("alice", &hash2, UserRole::Operator)
            .await
            .unwrap();
        let (st, body2) = send_json(
            &app,
            Method::GET,
            "/api/v1/system/onboarding",
            None,
            Some(&admin_key),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body2["hasExistingData"], true);
        assert_eq!(body2["shouldAutoShow"], false);
    }

    #[tokio::test]
    async fn reserved_setting_key_is_protected_from_generic_settings_endpoint() {
        let (_dir, _state, app) = test_app().await;

        let (st, err) = send_json(
            &app,
            Method::PUT,
            "/api/v1/system/settings",
            Some(json!({ "onboarding_state_v1": { "status": "completed" } })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(err["error"]
            .as_str()
            .unwrap_or("")
            .contains("/api/v1/system/onboarding"));

        // Persist via the dedicated onboarding endpoint, then confirm generic GET hides it
        let (st, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/system/onboarding",
            Some(json!({ "action": "skip" })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, settings) = send_json(&app, Method::GET, "/api/v1/system/settings", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(settings.get(ONBOARDING_SETTING_KEY).is_none());
    }

    #[tokio::test]
    async fn check_path_validates_existence_writability_and_cache_overlap() {
        let (dir, _state, app) = test_app().await;
        let media_dir = dir.path().join("media");
        let nested_cache = media_dir.join("cache");
        let isolated_cache = dir.path().join("isolated-cache");
        let missing_dir = dir.path().join("does-not-exist");
        std::fs::create_dir_all(&nested_cache).unwrap();
        std::fs::create_dir_all(&isolated_cache).unwrap();

        let source = super::inspect_directory(&media_dir, "source", None, None, None);
        assert!(source.ok && source.readable);
        assert_eq!(source.writable, None);

        // Isolated cache vs source -> ok
        let (st, res) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": isolated_cache.to_string_lossy(),
                "role": "cache",
                "comparePath": media_dir.to_string_lossy()
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(res["ok"], true);
        assert_eq!(res["exists"], true);
        assert_eq!(res["readable"], true);
        assert_eq!(res["writable"], true);

        // Nested cache inside source -> overlap error
        let (st, overlap) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": nested_cache.to_string_lossy(),
                "role": "cache",
                "comparePath": media_dir.to_string_lossy()
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(overlap["ok"], false);
        assert!(overlap["writable"].is_null());
        assert!(overlap["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("overlaps")));

        // Missing directory -> ok == false
        let (st, missing) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": missing_dir.to_string_lossy(),
                "role": "source"
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(missing["ok"], false);
        assert_eq!(missing["exists"], false);

        // Invalid role -> 400
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({ "path": media_dir.to_string_lossy(), "role": "invalid" })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn get_onboarding_runtime_checks_are_read_only_and_flag_library_source_overlap() {
        let (dir, state, app) = test_app().await;

        // First confirm GET onboarding leaves all runtime directories read-only (writable == null)
        // even when a runtime directory is not writable by the process.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&state.runtime.cache_dir, std::fs::Permissions::from_mode(0o555))
                .unwrap();
        }

        let (st, body) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&state.runtime.cache_dir, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        assert_eq!(st, StatusCode::OK);
        let paths = body["readiness"]["paths"].as_array().unwrap();
        assert_eq!(paths.len(), 3);
        for entry in paths {
            assert_eq!(entry["role"], "runtime");
            assert!(
                entry["writable"].is_null(),
                "GET onboarding must stay read-only without write probes: {entry}"
            );
            assert_eq!(entry["ok"], true);
        }

        // Now configure an existing library whose watched source equals runtime.cache_dir,
        // using a separate library cache directory.
        let separate_cache = dir.path().join("separate-cache");
        std::fs::create_dir_all(&separate_cache).unwrap();
        state
            .db
            .create_library(
                serde_json::from_value::<CreateLibraryRequest>(json!({
                    "name": "Watched Cache Dir",
                    "sourcePaths": [state.runtime.cache_dir],
                    "cacheDir": separate_cache
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        let (st, body2) = send_json(&app, Method::GET, "/api/v1/system/onboarding", None, None).await;
        assert_eq!(st, StatusCode::OK);
        let cache_entry = body2["readiness"]["paths"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["key"] == "cacheDir")
            .unwrap();
        assert!(cache_entry["writable"].is_null());
        assert_eq!(cache_entry["ok"], false);
        assert!(cache_entry["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("existing library source")));
    }

    #[tokio::test]
    async fn check_path_cache_skips_write_probe_when_overlapping_existing_library_source() {
        let (dir, state, app) = test_app().await;
        let existing_source = dir.path().join("watched-movies");
        let nested_in_existing = existing_source.join("sub");
        let existing_cache = dir.path().join("existing-cache");
        let other_candidate_source = dir.path().join("other-media");
        let isolated_cache = dir.path().join("isolated-cache");
        std::fs::create_dir_all(&nested_in_existing).unwrap();
        std::fs::create_dir_all(&existing_cache).unwrap();
        std::fs::create_dir_all(&other_candidate_source).unwrap();
        std::fs::create_dir_all(&isolated_cache).unwrap();

        state
            .db
            .create_library(
                serde_json::from_value::<CreateLibraryRequest>(json!({
                    "name": "Existing Movies",
                    "sourcePaths": [existing_source],
                    "cacheDir": existing_cache
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        // Exact match with existing library source and no comparePath -> skip write probe
        let (st, exact) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": existing_source.to_string_lossy(),
                "role": "cache"
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(exact["ok"], false);
        assert!(exact["writable"].is_null());
        assert!(exact["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("existing library source")));

        // Nested child of existing library source, even when comparePath is an unrelated folder -> skip write probe
        let (st, nested) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": nested_in_existing.to_string_lossy(),
                "role": "cache",
                "comparePath": other_candidate_source.to_string_lossy()
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(nested["ok"], false);
        assert!(nested["writable"].is_null());
        assert!(nested["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("existing library source")));

        // Parent directory containing existing library source -> skip write probe
        let (st, parent) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": dir.path().to_string_lossy(),
                "role": "cache"
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(parent["ok"], false);
        assert!(parent["writable"].is_null());

        // Isolated cache still probes writability and succeeds
        let (st, ok_cache) = send_json(
            &app,
            Method::POST,
            "/api/v1/system/onboarding/check-path",
            Some(json!({
                "path": isolated_cache.to_string_lossy(),
                "role": "cache",
                "comparePath": other_candidate_source.to_string_lossy()
            })),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ok_cache["ok"], true);
        assert_eq!(ok_cache["writable"], true);
    }
}
