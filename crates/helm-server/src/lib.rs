pub mod scanner;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::stream::Stream;
use helm_core::*;
use helm_db::{Database, FileQuery};
use helm_media::probe_file;
use helm_worker::WorkerManager;
use serde::Deserialize;
use serde_json::json;
use tokio::fs;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

use crate::scanner::{scan_library, FolderWatchManager};

pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub workers: WorkerManager,
    pub watchers: Arc<FolderWatchManager>,
    pub events: broadcast::Sender<LiveEvent>,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub started_at: Instant,
    pub version: String,
}

pub async fn run_server(cfg: ServerConfig) -> Result<()> {
    fs::create_dir_all(&cfg.data_dir).await?;
    let db_path = cfg.data_dir.join("helm.db");
    let db = Database::connect(&db_path).await?;
    let recovered = db.recover_stale_processing().await?;
    if recovered > 0 {
        warn!(recovered, "Recovered interrupted jobs back to queued");
    }

    let (events_tx, _) = broadcast::channel::<LiveEvent>(512);
    let version = env!("CARGO_PKG_VERSION").to_string();

    let workers = WorkerManager::new(
        db.clone(),
        events_tx.clone(),
        cfg.data_dir.clone(),
        version.clone(),
    )
    .await?;
    workers.start_background_loops();

    let wake_workers = workers.clone();
    let watchers = FolderWatchManager::new(
        db.clone(),
        events_tx.clone(),
        Arc::new(move || wake_workers.notify_work()),
    );
    let _ = watchers.sync_watchers().await;

    let state = AppState {
        db,
        workers,
        watchers,
        events: events_tx,
        data_dir: cfg.data_dir.clone(),
        web_dir: cfg.web_dir.clone(),
        started_at: Instant::now(),
        version,
    };

    // Periodic interval scanner loop
    let periodic_state = state.clone();
    tokio::spawn(async move {
        let mut last_scans: std::collections::HashMap<String, Instant> =
            std::collections::HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if let Ok(libs) = periodic_state.db.list_libraries().await {
                for lib in libs {
                    if lib.paused || lib.scan_interval_secs == 0 {
                        continue;
                    }
                    let due = last_scans
                        .get(&lib.id)
                        .map(|t| t.elapsed() >= Duration::from_secs(lib.scan_interval_secs))
                        .unwrap_or(false);
                    if due {
                        last_scans.insert(lib.id.clone(), Instant::now());
                        if let Ok(res) =
                            scan_library(&periodic_state.db, &periodic_state.events, &lib, false)
                                .await
                        {
                            if res.added > 0 || res.updated > 0 {
                                periodic_state.workers.notify_work();
                            }
                        }
                    } else {
                        last_scans.entry(lib.id.clone()).or_insert_with(Instant::now);
                    }
                }
            }
        }
    });

    let app = build_router(state);
    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse()?;
    info!(%addr, data_dir = %cfg.data_dir.display(), "Helm server listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/events", get(sse_events))
        .route("/dashboard", get(get_dashboard))
        .route("/analytics", get(get_analytics))
        .route("/libraries", get(list_libraries).post(create_library))
        .route(
            "/libraries/{id}",
            get(get_library)
                .patch(update_library)
                .delete(delete_library),
        )
        .route("/libraries/{id}/scan", post(trigger_library_scan))
        .route("/files", get(list_files))
        .route("/files/bulk", post(bulk_file_action))
        .route("/files/{id}", get(get_file).delete(delete_file))
        .route("/files/{id}/requeue", post(requeue_file))
        .route("/files/{id}/health-check", post(queue_health_check))
        .route("/files/{id}/rescan", post(rescan_file))
        .route("/files/{id}/verdict", post(file_staging_verdict))
        .route("/jobs", get(list_jobs))
        .route("/jobs/{id}", get(get_job))
        .route("/jobs/{id}/log", get(get_job_log))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/nodes", get(list_nodes))
        .route("/nodes/{id}", patch(update_node))
        .route("/nodes/{id}/redetect", post(redetect_node))
        .route("/system/capabilities", get(get_capabilities))
        .route("/system/settings", get(get_settings).put(put_settings))
        .route("/system/backup", post(create_backup))
        .route("/fs/list", get(list_directory));

    Router::new()
        .route("/health", get(health))
        .nest("/api/v1", api)
        .fallback(serve_web_asset)
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

// ─── Error helper ────────────────────────────────────────────────────────────

struct ApiError(StatusCode, String);

impl ApiError {
    fn internal(e: impl std::fmt::Display) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
    fn bad_request(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
    fn not_found(msg: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, msg.into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(value: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

impl From<std::io::Error> for ApiError {
    fn from(value: std::io::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult<T> = std::result::Result<Json<T>, ApiError>;

// ─── Handlers ────────────────────────────────────────────────────────────────

async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "ok": true,
        "name": "helm",
        "version": state.version,
        "uptimeSecs": state.started_at.elapsed().as_secs(),
        "dataDir": state.data_dir.to_string_lossy(),
    }))
}

async fn sse_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    let rx = state.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => {
            let data = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default().data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

async fn get_dashboard(State(state): State<AppState>) -> ApiResult<DashboardSummary> {
    let summary = state
        .db
        .dashboard_summary(&state.version, state.started_at.elapsed().as_secs())
        .await?;
    Ok(Json(summary))
}

async fn get_analytics(State(state): State<AppState>) -> ApiResult<AnalyticsSummary> {
    Ok(Json(state.db.analytics_summary().await?))
}

// Libraries
async fn list_libraries(State(state): State<AppState>) -> ApiResult<Vec<Library>> {
    Ok(Json(state.db.list_libraries().await?))
}

async fn get_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Library> {
    let lib = state
        .db
        .get_library(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    Ok(Json(lib))
}

async fn create_library(
    State(state): State<AppState>,
    Json(req): Json<CreateLibraryRequest>,
) -> ApiResult<Library> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("Library name is required"));
    }
    if req.source_paths.is_empty() {
        return Err(ApiError::bad_request("At least one source path is required"));
    }
    if req.cache_dir.trim().is_empty() {
        return Err(ApiError::bad_request("Cache directory is required"));
    }

    let lib = state.db.create_library(req).await?;
    let _ = state.watchers.sync_watchers().await;
    state.workers.notify_work();
    Ok(Json(lib))
}

async fn update_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateLibraryRequest>,
) -> ApiResult<Library> {
    let lib = state
        .db
        .update_library(&id, req)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    let _ = state.watchers.sync_watchers().await;
    state.workers.notify_work();
    Ok(Json(lib))
}

async fn delete_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let deleted = state.db.delete_library(&id).await?;
    if !deleted {
        return Err(ApiError::not_found("Library not found"));
    }
    let _ = state.watchers.sync_watchers().await;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize, Default)]
struct ScanRequest {
    #[serde(default)]
    fresh: bool,
}

async fn trigger_library_scan(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<ScanRequest>>,
) -> ApiResult<ScanResult> {
    let lib = state
        .db
        .get_library(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    let fresh = body.map(|b| b.fresh).unwrap_or(false);
    let res = scan_library(&state.db, &state.events, &lib, fresh).await?;
    state.workers.notify_work();
    Ok(Json(res))
}

// Files
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct FilesQueryParams {
    library_id: Option<String>,
    status: Option<String>,
    health_status: Option<String>,
    search: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

fn default_limit() -> i64 {
    50
}

async fn list_files(
    State(state): State<AppState>,
    Query(q): Query<FilesQueryParams>,
) -> ApiResult<PagedResult<MediaFile>> {
    let res = state
        .db
        .list_files(FileQuery {
            library_id: q.library_id,
            status: q.status,
            health_status: q.health_status,
            search: q.search,
            limit: q.limit,
            offset: q.offset,
        })
        .await?;
    Ok(Json(res))
}

async fn get_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    Ok(Json(file))
}

async fn delete_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let deleted = state.db.delete_file(&id).await?;
    if !deleted {
        return Err(ApiError::not_found("File not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

async fn requeue_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    state
        .db
        .update_file_status(&file.id, FileStatus::Queued, None)
        .await?;
    state.workers.notify_work();
    let updated = state.db.get_file(&file.id).await?.unwrap();
    Ok(Json(updated))
}

async fn queue_health_check(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    state
        .db
        .update_file_health(&file.id, HealthStatus::Queued, None)
        .await?;
    state.workers.notify_work();
    let updated = state.db.get_file(&file.id).await?.unwrap();
    Ok(Json(updated))
}

async fn rescan_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    let path = Path::new(&file.abs_path);
    let meta = fs::metadata(path)
        .await
        .map_err(|_| ApiError::not_found("File no longer exists on disk"))?;
    let probe = probe_file(path).await?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(file.mtime_ms);

    let (updated, _) = state
        .db
        .upsert_scanned_file(helm_db::UpsertScannedFile {
            library_id: file.library_id,
            abs_path: file.abs_path,
            relative_path: file.relative_path,
            file_name: file.file_name,
            extension: file.extension,
            size_bytes: meta.len() as i64,
            mtime_ms,
            initial_status: file.status,
            initial_health_status: file.health_status,
            container: probe.container,
            video_codec: probe.video_codec,
            video_width: probe.video_width,
            video_height: probe.video_height,
            video_bit_depth: probe.video_bit_depth,
            hdr_format: probe.hdr_format,
            audio_codecs: probe.audio_codecs,
            subtitle_codecs: probe.subtitle_codecs,
            duration_secs: probe.duration_secs,
            bitrate_bps: probe.bitrate_bps,
            probe_json: Some(probe.raw_json),
        })
        .await?;
    Ok(Json(updated))
}

async fn file_staging_verdict(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<StagingVerdictRequest>,
) -> ApiResult<MediaFile> {
    let updated = state
        .workers
        .apply_staging_verdict(&id, req.approve)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(updated))
}

async fn bulk_file_action(
    State(state): State<AppState>,
    Json(req): Json<BulkFileActionRequest>,
) -> ApiResult<serde_json::Value> {
    let mut affected = 0usize;
    for id in &req.file_ids {
        match req.action.as_str() {
            "requeue" => {
                state.db.update_file_status(id, FileStatus::Queued, None).await?;
                affected += 1;
            }
            "skip" => {
                state.db.update_file_status(id, FileStatus::Skipped, None).await?;
                affected += 1;
            }
            "hold" => {
                state.db.update_file_status(id, FileStatus::Hold, None).await?;
                affected += 1;
            }
            "health_check" => {
                state.db.update_file_health(id, HealthStatus::Queued, None).await?;
                affected += 1;
            }
            "delete" => {
                if state.db.delete_file(id).await? {
                    affected += 1;
                }
            }
            other => return Err(ApiError::bad_request(format!("Unknown bulk action: {other}"))),
        }
    }
    state.workers.notify_work();
    Ok(Json(json!({ "affected": affected })))
}

// Jobs
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct JobsQueryParams {
    #[serde(default = "default_job_limit")]
    limit: i64,
    status: Option<String>,
    file_id: Option<String>,
}

fn default_job_limit() -> i64 {
    100
}

async fn list_jobs(
    State(state): State<AppState>,
    Query(q): Query<JobsQueryParams>,
) -> ApiResult<Vec<Job>> {
    let jobs = state
        .db
        .list_jobs(q.limit, q.status.as_deref(), q.file_id.as_deref())
        .await?;
    Ok(Json(jobs))
}

async fn get_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Job> {
    let job = state
        .db
        .get_job(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Job not found"))?;
    Ok(Json(job))
}

async fn get_job_log(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let path = state.workers.report_path(&id);
    let content = fs::read_to_string(&path).await.unwrap_or_default();
    Ok(Json(json!({ "jobId": id, "log": content })))
}

async fn cancel_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let signalled = state.workers.cancel_job(&id).await;
    Ok(Json(json!({ "cancelled": signalled })))
}

// Nodes
async fn list_nodes(State(state): State<AppState>) -> ApiResult<Vec<NodeRecord>> {
    Ok(Json(state.db.list_nodes().await?))
}

async fn update_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateNodeRequest>,
) -> ApiResult<NodeRecord> {
    let node = state
        .db
        .update_node(&id, req)
        .await?
        .ok_or_else(|| ApiError::not_found("Node not found"))?;
    state.workers.notify_work();
    Ok(Json(node))
}

async fn redetect_node(
    State(state): State<AppState>,
    AxumPath(_id): AxumPath<String>,
) -> ApiResult<NodeCapabilities> {
    let caps = state.workers.redetect_capabilities().await?;
    Ok(Json(caps))
}

// System
async fn get_capabilities(State(state): State<AppState>) -> ApiResult<NodeCapabilities> {
    Ok(Json(state.workers.capabilities().await))
}

async fn get_settings(
    State(state): State<AppState>,
) -> ApiResult<serde_json::Map<String, serde_json::Value>> {
    Ok(Json(state.db.list_settings().await?))
}

async fn put_settings(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<serde_json::Map<String, serde_json::Value>> {
    for (k, v) in body {
        state.db.set_setting(&k, &v).await?;
    }
    Ok(Json(state.db.list_settings().await?))
}

async fn create_backup(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let backups_dir = state.data_dir.join("backups");
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let dest = backups_dir.join(format!("helm-{stamp}.db"));
    let size = state.db.backup_to(&dest).await?;
    Ok(Json(json!({
        "ok": true,
        "path": dest.to_string_lossy(),
        "sizeBytes": size,
    })))
}

// Filesystem browser
#[derive(Deserialize, Default)]
struct FsListParams {
    path: Option<String>,
}

async fn list_directory(Query(q): Query<FsListParams>) -> ApiResult<DirectoryListing> {
    let raw = q.path.unwrap_or_default();
    let target = if raw.trim().is_empty() {
        #[cfg(windows)]
        {
            PathBuf::from("C:\\")
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/")
        }
    } else {
        PathBuf::from(raw.trim())
    };

    let mut read_dir = fs::read_dir(&target)
        .await
        .map_err(|e| ApiError::bad_request(format!("Cannot read {}: {e}", target.display())))?;

    let mut entries = Vec::new();
    while let Ok(Some(entry)) = read_dir.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        entries.push(DirectoryEntry {
            name,
            path: entry.path().to_string_lossy().to_string(),
            is_dir: true,
        });
    }
    entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let parent = target
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty());

    Ok(Json(DirectoryListing {
        path: target.to_string_lossy().to_string(),
        parent,
        entries,
    }))
}

// Static web UI serving with SPA fallback
async fn serve_web_asset(State(state): State<AppState>, uri: Uri) -> Response {
    let Some(web_dir) = &state.web_dir else {
        return (
            StatusCode::NOT_FOUND,
            "Web UI directory not configured. Build web/dist or pass --web-dir.",
        )
            .into_response();
    };

    let req_path = uri.path().trim_start_matches('/');
    if req_path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response();
    }

    let candidate = if req_path.is_empty() {
        web_dir.join("index.html")
    } else {
        // Prevent path traversal
        let clean = req_path.replace("..", "");
        let p = web_dir.join(clean);
        if p.is_file() {
            p
        } else {
            web_dir.join("index.html")
        }
    };

    match fs::read(&candidate).await {
        Ok(bytes) => {
            let mime = mime_guess::from_path(&candidate).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref())], bytes).into_response()
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            format!("UI bundle not found at {}. Run `npm run build` in web/.", candidate.display()),
        )
            .into_response(),
    }
}
