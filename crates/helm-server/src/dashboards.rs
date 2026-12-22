//! Custom shared dashboard workspaces, resource & endpoint history, inventory distributions,
//! and annual recap endpoints.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{MatchedPath, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Datelike, Utc};
use helm_core::{ApiKeyScope, NodeMetrics};
use helm_worker::EMBEDDED_NODE_ID;
use helm_db::{SaveWorkspace, Workspace};
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::warn;

use crate::auth::AuthIdentity;
use crate::{ApiError, ApiResult, AppState};

const MAX_TRACKED_ROUTES: usize = 100;

#[derive(Default, Clone)]
struct RouteCounter {
    count: u64,
    ms: f64,
    errors: u64,
}

#[derive(Default)]
pub struct EndpointMetrics {
    routes: Mutex<HashMap<String, RouteCounter>>,
}

impl EndpointMetrics {
    pub fn record(&self, route: &str, elapsed_ms: f64, is_error: bool) {
        let Ok(mut map) = self.routes.lock() else {
            return;
        };
        if !map.contains_key(route) && map.len() >= MAX_TRACKED_ROUTES {
            return;
        }
        let entry = map.entry(route.to_string()).or_default();
        entry.count += 1;
        entry.ms += elapsed_ms;
        if is_error {
            entry.errors += 1;
        }
    }

    pub fn take_json(&self) -> Value {
        let Ok(mut map) = self.routes.lock() else {
            return json!({});
        };
        let drained = std::mem::take(&mut *map);
        let mut obj = serde_json::Map::with_capacity(drained.len());
        for (k, v) in drained {
            obj.insert(
                k,
                json!({
                    "count": v.count,
                    "ms": (v.ms * 100.0).round() / 100.0,
                    "errors": v.errors,
                }),
            );
        }
        Value::Object(obj)
    }

    pub fn snapshot_list(&self) -> Vec<Value> {
        let Ok(map) = self.routes.lock() else {
            return vec![];
        };
        let mut out: Vec<_> = map
            .iter()
            .filter(|(_, v)| v.count > 0)
            .map(|(name, v)| {
                json!({
                    "name": name,
                    "requests": v.count,
                    "ms": ((v.ms / v.count as f64) * 100.0).round() / 100.0,
                    "errors": v.errors,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            b["ms"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["ms"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }
}

pub async fn track_endpoint_latency(
    Extension(metrics): Extension<Arc<EndpointMetrics>>,
    req: Request,
    next: Next,
) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| req.uri().path().to_string());
    let start = Instant::now();
    let resp = next.run(req).await;
    if route != "/api/v1/events" && route != "/events" {
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        let is_error = resp.status().is_client_error() || resp.status().is_server_error();
        metrics.record(&route, elapsed_ms, is_error);
    }
    resp
}

pub fn spawn_resource_sampler(state: AppState, endpoint_metrics: Arc<EndpointMetrics>) {
    tokio::spawn(async move {
        // Wait briefly for the embedded node telemetry loop to publish its first reading.
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            let minute = Utc::now().timestamp() / 60;
            let metrics = current_server_metrics(&state).await;
            let endpoints = endpoint_metrics.take_json();
            if let Err(err) = state.db.sample_resources(minute, &metrics, endpoints).await {
                warn!(%err, "Failed to record periodic resource sample");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

async fn current_server_metrics(state: &AppState) -> NodeMetrics {
    if let Ok(Some(node)) = state.db.get_node(EMBEDDED_NODE_ID).await {
        if node.metrics.memory_total_bytes > 0 || node.metrics.process_memory_bytes > 0 {
            return node.metrics;
        }
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.refresh_cpu_usage();
    let pid = std::process::id();
    let spid = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    let rss = sys.process(spid).map(|p| p.memory()).unwrap_or(0);
    NodeMetrics {
        cpu_usage_pct: sys.global_cpu_usage(),
        memory_used_bytes: sys.used_memory(),
        memory_total_bytes: sys.total_memory(),
        process_memory_bytes: rss,
        peak_process_memory_bytes: rss,
        process_uptime_secs: state.started_at.elapsed().as_secs(),
        ..NodeMetrics::default()
    }
}

fn server_process_identity() -> Value {
    let pid = std::process::id();
    let mut sys = sysinfo::System::new();
    let spid = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    let proc = sys.process(spid);
    let parent_pid = proc.and_then(|p| p.parent()).map(|p| p.as_u32());
    let name = proc
        .map(|p| p.name().to_string_lossy().into_owned())
        .unwrap_or_else(|| "helm".into());
    json!({
        "pid": pid,
        "parentPid": parent_pid,
        "name": name,
    })
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/dashboards/workspace",
            get(get_workspace).put(put_workspace),
        )
        .route("/stats/resources", get(get_resource_history))
        .route("/stats/inventory", get(get_inventory_stats))
        .route("/stats/annual", get(get_annual_summary))
        .route("/stats/reset-hidden", post(reset_hidden_stats))
        .route("/stats/reset-range", post(reset_range_stats))
}

async fn get_workspace(State(state): State<AppState>) -> ApiResult<Workspace> {
    Ok(Json(state.db.workspace().await?))
}

async fn put_workspace(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Workspace>,
) -> Response {
    let auth_enabled = match state.db.is_auth_enabled().await {
        Ok(v) => v,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let is_admin = if auth_enabled {
        identity
            .as_ref()
            .is_some_and(|Extension(id)| id.scope == ApiKeyScope::Admin)
    } else {
        true
    };
    if let Err(err) = body.validate() {
        return ApiError::bad_request(err.to_string()).into_response();
    }
    match state.db.save_workspace(body, is_admin).await {
        Ok(SaveWorkspace::Saved(saved)) => (StatusCode::OK, Json(saved)).into_response(),
        Ok(SaveWorkspace::Conflict(current)) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Dashboard workspace was updated in another session. Reload or overwrite.",
                "current": current,
            })),
        )
            .into_response(),
        Ok(SaveWorkspace::Forbidden) => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "Dashboard editing is restricted to administrators."
            })),
        )
            .into_response(),
        Err(err) => ApiError::from(err).into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ResourceQuery {
    range: Option<String>,
    minutes: Option<i64>,
}

fn parse_resource_minutes(q: &ResourceQuery) -> Result<i64, ApiError> {
    if let Some(m) = q.minutes {
        if !(1..=60 * 24 * 180).contains(&m) {
            return Err(ApiError::bad_request(
                "minutes must be between 1 and 259200 (180 days)",
            ));
        }
        return Ok(m);
    }
    match q.range.as_deref().unwrap_or("24h") {
        "1h" => Ok(60),
        "24h" | "1d" => Ok(60 * 24),
        "3d" => Ok(60 * 24 * 3),
        "7d" => Ok(60 * 24 * 7),
        "30d" => Ok(60 * 24 * 30),
        "180d" => Ok(60 * 24 * 180),
        _ => Err(ApiError::bad_request(
            "range must be one of 1h, 24h, 3d, 7d, 30d, 180d",
        )),
    }
}

async fn get_resource_history(
    State(state): State<AppState>,
    endpoint_metrics: Option<Extension<Arc<EndpointMetrics>>>,
    Query(q): Query<ResourceQuery>,
) -> ApiResult<Value> {
    let minutes = parse_resource_minutes(&q)?;
    let mut doc = state.db.resource_history(minutes).await?;
    let current = current_server_metrics(&state).await;
    if let Some(obj) = doc.as_object_mut() {
        obj.insert("current".into(), serde_json::to_value(&current).unwrap_or(json!({})));
        obj.insert("process".into(), server_process_identity());
        // If no persisted endpoint samples exist yet, expose live in-memory latency readings.
        let persisted_empty = obj
            .get("endpoints")
            .and_then(|v| v.as_array())
            .is_none_or(|a| a.is_empty());
        if persisted_empty {
            if let Some(Extension(m)) = endpoint_metrics {
                obj.insert("endpoints".into(), Value::Array(m.snapshot_list()));
            }
        }
    }
    Ok(Json(doc))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct InventoryQuery {
    library_id: Option<String>,
    target_codec: Option<String>,
}

async fn get_inventory_stats(
    State(state): State<AppState>,
    Query(q): Query<InventoryQuery>,
) -> ApiResult<Value> {
    let lib = q
        .library_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target = q
        .target_codec
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let doc = state.db.dashboard_inventory(lib, target).await?;
    Ok(Json(doc))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AnnualQuery {
    year: Option<i32>,
}

async fn get_annual_summary(
    State(state): State<AppState>,
    Query(q): Query<AnnualQuery>,
) -> ApiResult<Value> {
    let year = q.year.unwrap_or_else(|| Utc::now().year());
    if !(2000..=2100).contains(&year) {
        return Err(ApiError::bad_request("year must be between 2000 and 2100"));
    }
    let doc = state.db.annual_summary(year).await?;
    Ok(Json(doc))
}

async fn reset_hidden_stats(State(state): State<AppState>) -> ApiResult<Value> {
    let affected = state.db.reset_hidden_job_stats().await?;
    Ok(Json(json!({ "affected": affected })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetRangeRequest {
    from: String,
    to: String,
    library_id: Option<String>,
}

async fn reset_range_stats(
    State(state): State<AppState>,
    Json(body): Json<ResetRangeRequest>,
) -> ApiResult<Value> {
    let from = DateTime::parse_from_rfc3339(body.from.trim())
        .map_err(|_| ApiError::bad_request("from must be a valid RFC3339 timestamp"))?;
    let to = DateTime::parse_from_rfc3339(body.to.trim())
        .map_err(|_| ApiError::bad_request("to must be a valid RFC3339 timestamp"))?;
    if from >= to {
        return Err(ApiError::bad_request("from must be strictly earlier than to"));
    }
    let lib = body
        .library_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let affected = state
        .db
        .reset_job_stats_range(&from.to_rfc3339(), &to.to_rfc3339(), lib)
        .await?;
    Ok(Json(json!({
        "affected": affected,
        "from": from.to_rfc3339(),
        "to": to.to_rfc3339(),
        "libraryId": lib,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth, build_router, oidc, scanner::FolderWatchManager, AppState, BackupCoordinator};
    use helm_core::UserRole;
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use tokio::sync::broadcast;

    async fn start_test_server() -> (tempfile::TempDir, String, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            auth_runtime: Default::default(),
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (dir, format!("http://{addr}"), state)
    }

    #[tokio::test]
    async fn dashboard_workspace_conflict_and_admin_only_permissions() {
        let (_dir, base, state) = start_test_server().await;
        let client = reqwest::Client::new();

        // Setup initial admin user & issue write/admin/read keys.
        let hash = auth::hash_password("TestPassword123!".into()).await.unwrap();
        state
            .db
            .create_user("admin", &hash, UserRole::Admin)
            .await
            .unwrap();
        let admin_key = state
            .db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "admin-k".into(),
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
                helm_core::CreateApiKeyRequest {
                    name: "write-k".into(),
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
                helm_core::CreateApiKeyRequest {
                    name: "read-k".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;

        // Initial workspace read works for read key.
        let ws: Workspace = client
            .get(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &read_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ws.revision.is_empty());

        // Read key cannot save workspace (403).
        let r = client
            .put(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &read_key)
            .json(&ws)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // Write key can save when unlocked.
        let mut next = ws.clone();
        next.layouts.push(json!({
            "id": "main",
            "name": "Main",
            "historyRange": "30d",
            "widgets": [{"id": "w1", "kind": "kpi_cards"},
                {"id":"w2", "kind":"job_trends", "range":"7d", "libraryId":"lib",
                 "settings":{"nodeId":"A","jobType":"health_check","bucket":"week",
                             "source":"all","script":"recorded",
                             "metrics":["standardJobs","automationJobs"],"style":"stacked"}}]
        }));
        let saved: Workspace = client
            .put(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &write_key)
            .json(&next)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!saved.revision.is_empty());
        let reloaded: Workspace = client.get(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &read_key).send().await.unwrap().error_for_status()
            .unwrap().json().await.unwrap();
        assert_eq!(reloaded.layouts, next.layouts);

        // Stale revision yields 409 Conflict with current state.
        let conflict = client
            .put(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &admin_key)
            .json(&next)
            .send()
            .await
            .unwrap();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let conflict_body: Value = conflict.json().await.unwrap();
        assert_eq!(conflict_body["current"]["revision"], saved.revision);

        // Write key cannot enable adminOnly.
        let mut lock_req = saved.clone();
        lock_req.admin_only = true;
        let forb = client
            .put(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &write_key)
            .json(&lock_req)
            .send()
            .await
            .unwrap();
        assert_eq!(forb.status(), StatusCode::FORBIDDEN);

        // Admin enables adminOnly, then write key is blocked.
        let locked: Workspace = client
            .put(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &admin_key)
            .json(&lock_req)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(locked.admin_only);
        let blocked = client
            .put(format!("{base}/api/v1/dashboards/workspace"))
            .header("X-API-Key", &write_key)
            .json(&locked)
            .send()
            .await
            .unwrap();
        assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn stats_resources_inventory_annual_and_reset_validation() {
        let (_dir, base, _state) = start_test_server().await;
        let client = reqwest::Client::new();

        let stats = format!("{base}/api/v1/stats/query");
        let report: Value = client
            .get(format!("{stats}?source=all&script=recorded&groupBy=source"))
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        for window in ["current", "previous"] {
            for field in ["standardJobs", "automationJobs", "scriptJobs", "transcodeJobs", "healthCheckJobs"] {
                assert_eq!(report[window][field], 0);
            }
        }
        for invalid in ["source=unknown", "script=maybe"] {
            let response = client.get(format!("{stats}?{invalid}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }

        // Hit inventory and annual endpoints.
        let inv: Value = client
            .get(format!("{base}/api/v1/stats/inventory?targetCodec=hevc"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(inv["files"], 0);
        assert_eq!(inv["targetCodec"]["codec"], "hevc");

        let annual: Value = client
            .get(format!("{base}/api/v1/stats/annual?year=2026"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(annual["year"], 2026);
        assert_eq!(annual["jobs"], 0);

        let bad_year = client
            .get(format!("{base}/api/v1/stats/annual?year=1800"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_year.status(), StatusCode::BAD_REQUEST);

        // Resources endpoint returns current metrics + live tracked endpoints.
        let res: Value = client
            .get(format!("{base}/api/v1/stats/resources?range=24h"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(res["current"]["memoryTotalBytes"].as_u64().is_some());
        assert!(res["process"]["pid"].as_u64().is_some());
        assert!(res["endpoints"].as_array().unwrap().len() >= 1);

        let bad_range = client
            .get(format!("{base}/api/v1/stats/resources?range=bogus"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_range.status(), StatusCode::BAD_REQUEST);

        let bad_reset = client
            .post(format!("{base}/api/v1/stats/reset-range"))
            .json(&json!({"from": "2026-06-02T00:00:00Z", "to": "2026-06-01T00:00:00Z"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_reset.status(), StatusCode::BAD_REQUEST);
    }
}
