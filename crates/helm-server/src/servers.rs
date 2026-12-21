use std::time::Duration;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use chrono::Utc;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;
use uuid::Uuid;

use crate::{ApiError, ApiResult, AppState};

static SERVER_EDITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub const REMOTE_SERVERS_SETTING_KEY: &str = "remote_servers";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredRemoteServer {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_at: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteServerView {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub has_api_key: bool,
    pub api_key_preview: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRemoteServerRequest {
    pub name: String,
    pub url: String,
    pub api_key: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MonitoredServerSummary {
    pub id: String,
    pub name: String,
    pub url: Option<String>,
    pub is_local: bool,
    pub enabled: bool,
    pub reachable: bool,
    pub version: Option<String>,
    pub uptime_secs: Option<u64>,
    pub total_files: i64,
    pub queued_transcode: i64,
    pub processing: i64,
    pub staged: i64,
    pub completed: i64,
    pub transcode_errors: i64,
    pub health_queued: i64,
    pub health_errors: i64,
    pub active_jobs: usize,
    pub total_nodes: usize,
    pub online_nodes: usize,
    pub space_saved_bytes: i64,
    pub error: Option<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MultiServerTotals {
    pub server_count: usize,
    pub online_servers: usize,
    pub offline_servers: usize,
    pub total_files: i64,
    pub queued_transcode: i64,
    pub processing: i64,
    pub staged: i64,
    pub completed: i64,
    pub transcode_errors: i64,
    pub health_queued: i64,
    pub health_errors: i64,
    pub active_jobs: usize,
    pub total_nodes: usize,
    pub online_nodes: usize,
    pub space_saved_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiServerSummaryResponse {
    pub generated_at: String,
    pub totals: MultiServerTotals,
    pub servers: Vec<MonitoredServerSummary>,
}

fn mask_api_key(raw: Option<&str>) -> Option<String> {
    raw.filter(|key| !key.trim().is_empty())
        .map(|_| "••••••••".to_owned())
}

impl StoredRemoteServer {
    pub fn to_view(&self) -> RemoteServerView {
        let trimmed = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        RemoteServerView {
            id: self.id.clone(),
            name: self.name.clone(),
            url: self.url.clone(),
            enabled: self.enabled,
            has_api_key: trimmed.is_some(),
            api_key_preview: mask_api_key(trimmed),
            created_at: self.created_at.clone(),
        }
    }
}

pub async fn load_stored_remote_servers(
    state: &AppState,
) -> Result<Vec<StoredRemoteServer>, ApiError> {
    let raw = state.db.get_setting(REMOTE_SERVERS_SETTING_KEY).await?;
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    serde_json::from_value(val)
        .map_err(|_| ApiError::internal("Invalid remote server configuration"))
}

async fn save_stored_remote_servers(
    state: &AppState,
    servers: &[StoredRemoteServer],
) -> Result<(), ApiError> {
    let val = serde_json::to_value(servers)
        .map_err(|e| ApiError::internal(format!("Failed to serialize remote servers: {e}")))?;
    state
        .db
        .set_setting(REMOTE_SERVERS_SETTING_KEY, &val)
        .await?;
    Ok(())
}

fn normalize_server_url(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed)
        .map_err(|e| ApiError::bad_request(format!("Invalid server URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::bad_request(
            "Server URL must use http:// or https://",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(ApiError::bad_request("Server URL must include a hostname"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ApiError::bad_request(
            "Server URL must not embed credentials; pass apiKey separately",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ApiError::bad_request(
            "Server URLs cannot include queries or fragments",
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

/// `GET /api/v1/servers`
pub async fn list_remote_servers(
    State(state): State<AppState>,
) -> ApiResult<Vec<RemoteServerView>> {
    let list = load_stored_remote_servers(&state).await?;
    Ok(Json(list.iter().map(StoredRemoteServer::to_view).collect()))
}

/// `POST /api/v1/servers` (admin-only)
pub async fn add_remote_server(
    State(state): State<AppState>,
    Json(req): Json<AddRemoteServerRequest>,
) -> ApiResult<RemoteServerView> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(ApiError::bad_request(
            "Server name must be between 1 and 80 characters",
        ));
    }
    let url = normalize_server_url(&req.url)?;
    let api_key = req
        .api_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let _guard = SERVER_EDITS.lock().await;
    let mut list = load_stored_remote_servers(&state).await?;
    if list.len() >= 32 {
        return Err(ApiError::bad_request(
            "Maximum of 32 remote Helm servers reached",
        ));
    }
    if list
        .iter()
        .any(|s| s.url.eq_ignore_ascii_case(&url) || s.name.eq_ignore_ascii_case(name))
    {
        return Err(ApiError::conflict(
            "A remote server with that name or URL is already configured",
        ));
    }

    let rec = StoredRemoteServer {
        id: Uuid::new_v4().to_string(),
        name: name.to_string(),
        url,
        api_key,
        enabled: req.enabled,
        created_at: Utc::now().to_rfc3339(),
    };
    let view = rec.to_view();
    list.push(rec);
    save_stored_remote_servers(&state, &list).await?;
    Ok(Json(view))
}

/// `DELETE /api/v1/servers/{id}` (admin-only)
pub async fn delete_remote_server(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let _guard = SERVER_EDITS.lock().await;
    let mut list = load_stored_remote_servers(&state).await?;
    let before = list.len();
    list.retain(|s| s.id != id);
    if list.len() == before {
        return Err(ApiError::not_found("Remote server not found"));
    }
    save_stored_remote_servers(&state, &list).await?;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

async fn read_remote_json(mut response: reqwest::Response) -> Result<Value, ()> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| ())
}

// Never relay remote error bodies or request details to dashboard readers.
async fn poll_remote_server(
    client: &reqwest::Client,
    srv: &StoredRemoteServer,
) -> MonitoredServerSummary {
    let checked_at = Utc::now().to_rfc3339();
    let unavailable = |error: String| MonitoredServerSummary {
        id: srv.id.clone(),
        name: srv.name.clone(),
        url: Some(srv.url.clone()),
        enabled: srv.enabled,
        error: Some(error),
        checked_at: checked_at.clone(),
        ..Default::default()
    };
    if !srv.enabled {
        return unavailable("Disabled".into());
    }
    let fetch = |endpoint: &str| {
        let req = client.get(format!(
            "{}/api/v1/{endpoint}",
            srv.url.trim_end_matches('/')
        ));
        match srv.api_key.as_deref() {
            Some(key) => req.header("X-API-Key", key),
            None => req,
        }
    };
    let resp = match fetch("dashboard").send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => return unavailable(format!("HTTP {}", r.status().as_u16())),
        Err(_) => return unavailable("Connection failed".into()),
    };
    let dash = match read_remote_json(resp).await {
        Ok(v) if v["totalFiles"].is_i64() => v,
        _ => return unavailable("Invalid dashboard response".into()),
    };
    let node_data = match fetch("nodes").send().await {
        Ok(r) if r.status().is_success() => read_remote_json(r).await.ok(),
        _ => None,
    };
    let (total_nodes, online_nodes) = match node_data {
        Some(Value::Array(list)) => (
            list.len(),
            list.iter().filter(|n| n["status"] == "online").count(),
        ),
        _ => {
            let online = dash["onlineNodes"].as_u64().unwrap_or(0) as usize;
            (online, online)
        }
    };

    let active_jobs = dash["activeJobs"].as_array().map(|a| a.len()).unwrap_or(0);

    MonitoredServerSummary {
        id: srv.id.clone(),
        name: srv.name.clone(),
        url: Some(srv.url.clone()),
        is_local: false,
        enabled: true,
        reachable: true,
        version: dash["serverVersion"]
            .as_str()
            .or_else(|| dash["version"].as_str())
            .filter(|value| {
                value.len() <= 128 && !srv.api_key.as_ref().is_some_and(|key| value.contains(key))
            })
            .map(str::to_string),
        uptime_secs: dash["uptimeSecs"].as_u64(),
        total_files: dash["totalFiles"].as_i64().unwrap_or(0),
        queued_transcode: dash["queuedTranscode"].as_i64().unwrap_or(0),
        processing: dash["processing"].as_i64().unwrap_or(0),
        staged: dash["staged"].as_i64().unwrap_or(0),
        completed: dash["completed"].as_i64().unwrap_or(0),
        transcode_errors: dash["transcodeErrors"].as_i64().unwrap_or(0),
        health_queued: dash["healthQueued"].as_i64().unwrap_or(0),
        health_errors: dash["healthErrors"].as_i64().unwrap_or(0),
        active_jobs,
        total_nodes,
        online_nodes,
        space_saved_bytes: dash["spaceSavedBytes"].as_i64().unwrap_or(0),
        error: None,
        checked_at,
    }
}

pub async fn compute_servers_summary(
    state: &AppState,
) -> Result<MultiServerSummaryResponse, ApiError> {
    let uptime_secs = state.started_at.elapsed().as_secs();
    let local_dash = state
        .db
        .dashboard_summary(&state.version, uptime_secs)
        .await?;
    let local_nodes = state.db.list_nodes().await?;
    let local_online_nodes = local_nodes.iter().filter(|n| n.status == "online").count();
    let local_name = state
        .db
        .get_setting("server_name")
        .await
        .ok()
        .flatten()
        .and_then(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Local Server".to_string());

    let local_summary = MonitoredServerSummary {
        id: "local".to_string(),
        name: local_name,
        url: None,
        is_local: true,
        enabled: true,
        reachable: true,
        version: Some(state.version.clone()),
        uptime_secs: Some(uptime_secs),
        total_files: local_dash.total_files,
        queued_transcode: local_dash.queued_transcode,
        processing: local_dash.processing,
        staged: local_dash.staged,
        completed: local_dash.completed,
        transcode_errors: local_dash.transcode_errors,
        health_queued: local_dash.health_queued,
        health_errors: local_dash.health_errors,
        active_jobs: local_dash.active_jobs.len(),
        total_nodes: local_nodes.len(),
        online_nodes: local_online_nodes,
        space_saved_bytes: local_dash.space_saved_bytes,
        error: None,
        checked_at: Utc::now().to_rfc3339(),
    };

    let remotes = load_stored_remote_servers(state).await?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| ApiError::internal(format!("HTTP client error: {e}")))?;

    let remote_summaries =
        join_all(remotes.iter().map(|srv| poll_remote_server(&client, srv))).await;

    let mut servers = Vec::with_capacity(1 + remote_summaries.len());
    servers.push(local_summary);
    servers.extend(remote_summaries);

    let mut totals = MultiServerTotals::default();
    for s in &servers {
        totals.server_count += 1;
        if s.reachable {
            totals.online_servers += 1;
            totals.total_files = totals.total_files.saturating_add(s.total_files);
            totals.queued_transcode = totals.queued_transcode.saturating_add(s.queued_transcode);
            totals.processing = totals.processing.saturating_add(s.processing);
            totals.staged = totals.staged.saturating_add(s.staged);
            totals.completed = totals.completed.saturating_add(s.completed);
            totals.transcode_errors = totals.transcode_errors.saturating_add(s.transcode_errors);
            totals.health_queued = totals.health_queued.saturating_add(s.health_queued);
            totals.health_errors = totals.health_errors.saturating_add(s.health_errors);
            totals.active_jobs = totals.active_jobs.saturating_add(s.active_jobs);
            totals.total_nodes = totals.total_nodes.saturating_add(s.total_nodes);
            totals.online_nodes = totals.online_nodes.saturating_add(s.online_nodes);
            totals.space_saved_bytes = totals.space_saved_bytes.saturating_add(s.space_saved_bytes);
        } else {
            totals.offline_servers += 1;
        }
    }

    Ok(MultiServerSummaryResponse {
        generated_at: Utc::now().to_rfc3339(),
        totals,
        servers,
    })
}

/// `GET /api/v1/servers/summary`
pub async fn get_servers_summary(
    State(state): State<AppState>,
) -> ApiResult<MultiServerSummaryResponse> {
    Ok(Json(compute_servers_summary(&state).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use std::sync::Arc;
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    #[test]
    fn credentials_stay_out_of_server_views() {
        for url in [
            "https://user:pass@example.com",
            "http://localhost/?token=abc",
            "https://example.com/#token",
        ] {
            assert!(normalize_server_url(url).is_err());
        }
        assert_eq!(
            mask_api_key(Some("123456789")),
            mask_api_key(Some("secret"))
        );
    }

    async fn make_state(version: &str) -> (TempDir, AppState) {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            version.to_string(),
        )
        .await
        .unwrap();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: version.to_string(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
        };
        (dir, state)
    }

    #[tokio::test]
    async fn multi_server_monitoring_aggregates_local_and_remote_with_masked_keys() {
        let (_dir_remote, remote_state) = make_state("0.1.0-remote").await;
        remote_state.db.set_auth_enabled(true).await.unwrap();
        let remote_key = remote_state
            .db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "fleet-monitor".into(),
                    scope: helm_core::ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;

        let remote_app = crate::build_router(remote_state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, remote_app).await;
        });

        let (_dir_local, local_state) = make_state("0.1.0-local").await;
        let app = crate::build_router(local_state.clone());

        // Add remote server
        let add_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/servers")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "name": "Remote Box",
                            "url": format!("http://127.0.0.1:{}", addr.port()),
                            "apiKey": remote_key
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(add_resp.status(), StatusCode::OK);
        let added_bytes = axum::body::to_bytes(add_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let added: RemoteServerView = serde_json::from_slice(&added_bytes).unwrap();
        assert!(added.has_api_key);
        let raw_json = String::from_utf8(added_bytes.to_vec()).unwrap();
        assert!(!raw_json.contains(&remote_key), "API key must be masked");

        // Generic /system/settings must NOT expose remote_servers
        let settings_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/system/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let settings_bytes = axum::body::to_bytes(settings_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let settings_str = String::from_utf8(settings_bytes.to_vec()).unwrap();
        assert!(!settings_str.contains(&remote_key));
        assert!(!settings_str.contains("remote_servers"));

        // Summary aggregates both local and remote
        let sum_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/servers/summary")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sum_resp.status(), StatusCode::OK);
        let sum_bytes = axum::body::to_bytes(sum_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let summary: MultiServerSummaryResponse = serde_json::from_slice(&sum_bytes).unwrap();
        assert_eq!(summary.totals.server_count, 2);
        assert_eq!(summary.totals.online_servers, 2);
        assert_eq!(summary.totals.offline_servers, 0);
        assert_eq!(summary.servers[0].version.as_deref(), Some("0.1.0-local"));
        assert_eq!(summary.servers[1].version.as_deref(), Some("0.1.0-remote"));
        assert!(summary.servers[1].reachable);

        // Delete remote server
        let del_resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/servers/{}", added.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);

        server_task.abort();
    }
}
