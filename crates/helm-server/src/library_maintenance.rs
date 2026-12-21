//! Safe library maintenance, scan orchestration, path checks, and streaming source uploads.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use helm_core::MediaFile;
use helm_db::{LibraryMaintenanceCounts, StatsResetResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs::OpenOptions;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::scanner::{collect_excluded_dirs, is_under_any_dir};
use crate::{ApiError, ApiResult, AppState};

/// Default maximum streaming upload size (16 GiB). Can be overridden via `HELM_MAX_UPLOAD_BYTES`.
const DEFAULT_MAX_UPLOAD_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Uploads must match both this media allowlist and the library filter.
const SAFE_FALLBACK_MEDIA_EXTS: &[&str] = &[
    "mkv", "mp4", "mov", "m4v", "avi", "ts", "m2ts", "webm", "wmv", "flv", "mpg", "mpeg", "ogv",
    "3gp", "mp3", "flac", "aac", "opus", "wav", "m4a",
];

fn max_upload_bytes() -> u64 {
    std::env::var("HELM_MAX_UPLOAD_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_UPLOAD_BYTES)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/libraries/{id}/rebuild", post(rebuild_library))
        .route("/fs/check", get(check_directory_path))
        .route("/libraries/scans/active", get(list_active_scans))
        .route("/libraries/scan-all", post(scan_all_libraries))
        .route("/libraries/scans/cancel-all", post(cancel_all_scans))
        .route("/libraries/{id}/scan/cancel", post(cancel_library_scan))
        .route(
            "/libraries/{id}/requeue-transcode",
            post(requeue_library_transcode),
        )
        .route(
            "/libraries/{id}/requeue-health",
            post(requeue_library_health),
        )
        .route("/libraries/{id}/forget-files", post(forget_library_files))
        .route("/libraries/{id}/reset-stats", post(reset_library_stats))
        .route("/libraries/reset-stats", post(reset_all_library_stats))
        .route("/libraries/stats/baselines", get(get_stats_baselines))
        .route(
            "/libraries/{id}/upload",
            post(upload_library_file).layer(DefaultBodyLimit::disable()),
        )
}

// ─── Source path existence & readability check ──────────────────────

#[derive(Deserialize, Default)]
struct CheckPathQuery {
    path: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryCheckResponse {
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub readable: bool,
    pub parent_exists: bool,
    pub nearest_existing_parent: Option<String>,
    pub will_be_created: bool,
    pub status: String,
    pub warning: Option<String>,
}

async fn check_directory_path(
    Query(q): Query<CheckPathQuery>,
) -> ApiResult<DirectoryCheckResponse> {
    let raw = q.path.unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Ok(Json(DirectoryCheckResponse {
            path: trimmed.to_string(),
            exists: false,
            is_dir: false,
            readable: false,
            parent_exists: false,
            nearest_existing_parent: None,
            will_be_created: false,
            status: "invalid".to_string(),
            warning: Some("Enter a valid server directory path.".to_string()),
        }));
    }

    let target = PathBuf::from(trimmed);
    let mut nearest_existing_parent = None;
    let mut parent_exists = false;
    for parent in target.ancestors().skip(1) {
        if tokio::fs::metadata(parent).await.is_ok_and(|m| m.is_dir()) {
            parent_exists = target.parent() == Some(parent);
            nearest_existing_parent = Some(parent.to_string_lossy().to_string());
            break;
        }
    }

    match tokio::fs::metadata(&target).await {
        Ok(meta) if meta.is_dir() => match tokio::fs::read_dir(&target).await {
            Ok(_) => Ok(Json(DirectoryCheckResponse {
                path: trimmed.to_string(),
                exists: true,
                is_dir: true,
                readable: true,
                parent_exists,
                nearest_existing_parent,
                will_be_created: false,
                status: "ok".to_string(),
                warning: None,
            })),
            Err(err) => Ok(Json(DirectoryCheckResponse {
                path: trimmed.to_string(),
                exists: true,
                is_dir: true,
                readable: false,
                parent_exists,
                nearest_existing_parent,
                will_be_created: false,
                status: "unreadable".to_string(),
                warning: Some(format!(
                    "Directory exists on the server but cannot be read by Helm: {err}"
                )),
            })),
        },
        Ok(_) => Ok(Json(DirectoryCheckResponse {
            path: trimmed.to_string(),
            exists: true,
            is_dir: false,
            readable: false,
            parent_exists,
            nearest_existing_parent,
            will_be_created: false,
            status: "not_a_directory".to_string(),
            warning: Some(
                "Path exists on the server but is a file, not a directory. Choose a folder instead."
                    .to_string(),
            ),
        })),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent_hint = match &nearest_existing_parent {
                Some(parent) => format!(" Nearest existing parent: {parent}."),
                None => String::new(),
            };
            Ok(Json(DirectoryCheckResponse {
                path: trimmed.to_string(),
                exists: false,
                is_dir: false,
                readable: false,
                parent_exists,
                nearest_existing_parent,
                will_be_created: false,
                status: "missing".to_string(),
                warning: Some(format!(
                    "Directory does not exist on the server and will not be created automatically. Scans will skip this path until it exists or is mounted.{parent_hint}"
                )),
            }))
        }
        Err(err) => Ok(Json(DirectoryCheckResponse {
            path: trimmed.to_string(),
            exists: false,
            is_dir: false,
            readable: false,
            parent_exists,
            nearest_existing_parent,
            will_be_created: false,
            status: "unreadable".to_string(),
            warning: Some(format!("Cannot inspect directory on the server: {err}")),
        })),
    }
}

// ─── Scan all, Fresh scan all, Cancel scan ────────

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ScanAllRequest {
    #[serde(default)]
    fresh: bool,
    #[serde(default)]
    skip_paused: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScanAllLibraryItem {
    library_id: String,
    library_name: String,
    scanned: usize,
    added: usize,
    updated: usize,
    removed: usize,
    errors: usize,
    skipped_protected: usize,
    cancelled: bool,
    error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScanAllResponse {
    fresh: bool,
    libraries_scanned: usize,
    cancelled: usize,
    failed: usize,
    total_scanned: usize,
    total_added: usize,
    total_updated: usize,
    total_removed: usize,
    total_errors: usize,
    results: Vec<ScanAllLibraryItem>,
}

async fn rebuild_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<helm_core::ScanResult> {
    let outcome = state.watchers.scan_library_outcome(&id, true, true).await?;
    if outcome.cancelled {
        return Err(ApiError::conflict(
            "Rebuild cancelled. Unchecked files were retained.",
        ));
    }
    state.workers.notify_work();
    Ok(Json(outcome.result))
}

async fn scan_all_libraries(
    State(state): State<AppState>,
    body: Option<Json<ScanAllRequest>>,
) -> ApiResult<ScanAllResponse> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let libs = state.db.list_libraries().await?;
    let mut results = Vec::new();
    let mut total_scanned = 0usize;
    let mut total_added = 0usize;
    let mut total_updated = 0usize;
    let mut total_removed = 0usize;
    let mut total_errors = 0usize;
    let mut cancelled = 0usize;
    let mut failed = 0usize;

    for lib in libs {
        if req.skip_paused && lib.paused {
            continue;
        }
        match state
            .watchers
            .scan_library_outcome(&lib.id, req.fresh, req.fresh)
            .await
        {
            Ok(outcome) => {
                total_scanned += outcome.result.scanned;
                total_added += outcome.result.added;
                total_updated += outcome.result.updated;
                total_removed += outcome.result.removed;
                total_errors += outcome.result.errors;
                if outcome.cancelled {
                    cancelled += 1;
                }
                results.push(ScanAllLibraryItem {
                    library_id: lib.id,
                    library_name: lib.name,
                    scanned: outcome.result.scanned,
                    added: outcome.result.added,
                    updated: outcome.result.updated,
                    removed: outcome.result.removed,
                    errors: outcome.result.errors,
                    skipped_protected: outcome.skipped_protected,
                    cancelled: outcome.cancelled,
                    error: None,
                });
                // Cancelling an all-library operation must stop pending scans too.
                if outcome.cancelled {
                    break;
                }
            }
            Err(err) => {
                failed += 1;
                results.push(ScanAllLibraryItem {
                    library_id: lib.id,
                    library_name: lib.name,
                    scanned: 0,
                    added: 0,
                    updated: 0,
                    removed: 0,
                    errors: 1,
                    skipped_protected: 0,
                    cancelled: false,
                    error: Some(err.to_string()),
                });
            }
        }
    }

    if total_added > 0 || total_updated > 0 {
        state.workers.notify_work();
    }

    Ok(Json(ScanAllResponse {
        fresh: req.fresh,
        libraries_scanned: results.len(),
        cancelled,
        failed,
        total_scanned,
        total_added,
        total_updated,
        total_removed,
        total_errors,
        results,
    }))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveScansResponse {
    active_library_ids: Vec<String>,
}

async fn list_active_scans(State(state): State<AppState>) -> ApiResult<ActiveScansResponse> {
    Ok(Json(ActiveScansResponse {
        active_library_ids: state.watchers.active_scan_library_ids(),
    }))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelScanResponse {
    library_id: String,
    cancelled: bool,
    message: String,
}

async fn cancel_library_scan(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<CancelScanResponse> {
    if state.db.get_library(&id).await?.is_none() {
        return Err(ApiError::not_found("Library not found"));
    }
    let cancelled = state.watchers.cancel_scan(&id);
    let message = if cancelled {
        "Cancellation requested for active scan; existing index will be preserved".to_string()
    } else {
        "No active scan is currently running for this library".to_string()
    };
    Ok(Json(CancelScanResponse {
        library_id: id,
        cancelled,
        message,
    }))
}

async fn cancel_all_scans(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let cancelled = state.watchers.cancel_all_scans();
    Ok(Json(serde_json::json!({ "cancelled": cancelled })))
}

// ─── Library-wide requeue & forget-files ──────────

fn protected_only_conflict(action: &str, counts: &LibraryMaintenanceCounts) -> ApiError {
    ApiError::conflict(format!(
        "Cannot {action}: all remaining files are protected ({} active, {} staged, {} quarantined)",
        counts.skipped_active, counts.skipped_staged, counts.skipped_quarantined
    ))
}

async fn requeue_library_transcode(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<LibraryMaintenanceCounts> {
    let counts = {
        let _guard = state.workers.lock_state().await;
        if state.db.get_library(&id).await?.is_none() {
            return Err(ApiError::not_found("Library not found"));
        }
        let locked = state.workers.locked_file_ids().await;
        let counts = state.db.requeue_library_transcode(&id, &locked).await?;
        if counts.affected == 0
            && (counts.skipped_active + counts.skipped_staged + counts.skipped_quarantined) > 0
        {
            return Err(protected_only_conflict(
                "requeue library for transcoding",
                &counts,
            ));
        }
        counts
    };
    if counts.affected > 0 {
        state.workers.notify_work();
    }
    Ok(Json(counts))
}

async fn requeue_library_health(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<LibraryMaintenanceCounts> {
    let counts = {
        let _guard = state.workers.lock_state().await;
        if state.db.get_library(&id).await?.is_none() {
            return Err(ApiError::not_found("Library not found"));
        }
        let locked = state.workers.locked_file_ids().await;
        let counts = state.db.requeue_library_health(&id, &locked).await?;
        if counts.affected == 0
            && (counts.skipped_active + counts.skipped_staged + counts.skipped_quarantined) > 0
        {
            return Err(protected_only_conflict(
                "requeue library for health checks",
                &counts,
            ));
        }
        counts
    };
    if counts.affected > 0 {
        state.workers.notify_work();
    }
    Ok(Json(counts))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForgetFilesResponse {
    library_id: String,
    removed: u64,
    affected: u64,
    skipped_active: u64,
    skipped_staged: u64,
    skipped_quarantined: u64,
    remaining: u64,
}

async fn forget_library_files(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<ForgetFilesResponse> {
    let _scan_lock = state.watchers.library_lock(&id).await.lock_owned().await;
    let _worker_guard = state.workers.lock_state().await;
    if state.db.get_library(&id).await?.is_none() {
        return Err(ApiError::not_found("Library not found"));
    }
    let locked = state.workers.locked_file_ids().await;
    let counts = state.db.forget_library_files(&id, &locked).await?;
    if counts.affected == 0
        && (counts.skipped_active + counts.skipped_staged + counts.skipped_quarantined) > 0
    {
        return Err(protected_only_conflict("clear library records", &counts));
    }
    Ok(Json(ForgetFilesResponse {
        library_id: counts.library_id,
        removed: counts.affected,
        affected: counts.affected,
        skipped_active: counts.skipped_active,
        skipped_staged: counts.skipped_staged,
        skipped_quarantined: counts.skipped_quarantined,
        remaining: counts.remaining,
    }))
}

// ─── Non-destructive library statistics reset ──────────────

async fn reset_library_stats(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<StatsResetResult> {
    // Serialize read-modify-write of the shared baseline setting with other
    // resets and database restore without taking the worker dispatch lock.
    let _guard = state.backups.lock.lock().await;
    if state.db.get_library(&id).await?.is_none() {
        return Err(ApiError::not_found("Library not found"));
    }
    let res = state.db.reset_library_stats(&id).await?;
    Ok(Json(res))
}

async fn reset_all_library_stats(State(state): State<AppState>) -> ApiResult<StatsResetResult> {
    // Serialize read-modify-write of the shared baseline setting with other
    // resets and database restore without taking the worker dispatch lock.
    let _guard = state.backups.lock.lock().await;
    let res = state.db.reset_all_library_stats().await?;
    Ok(Json(res))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatsBaselinesView {
    global_reset_at: Option<String>,
    by_library: BTreeMap<String, String>,
}

async fn get_stats_baselines(State(state): State<AppState>) -> ApiResult<StatsBaselinesView> {
    let baselines = state.db.load_stats_baselines().await?;
    Ok(Json(StatsBaselinesView {
        global_reset_at: baselines.global.map(|b| b.reset_at),
        by_library: baselines
            .by_library
            .into_iter()
            .map(|(k, v)| (k, v.reset_at))
            .collect(),
    }))
}

// ─── Safe streaming source uploads ────────────────

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UploadQuery {
    file_name: Option<String>,
    source_root_index: Option<usize>,
    destination_root: Option<String>,
    subdir: Option<String>,
    rescan: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadLibraryFileResponse {
    library_id: String,
    file_name: String,
    path: String,
    relative_path: String,
    size_bytes: u64,
    sha256: String,
    file: Option<MediaFile>,
}

struct TempUploadGuard {
    path: Option<PathBuf>,
}

impl TempUploadGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn defuse(&mut self) {
        self.path = None;
    }
}

impl Drop for TempUploadGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn validate_upload_file_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("Upload fileName is required"));
    }
    if name.len() > 255 {
        return Err(ApiError::bad_request(
            "Upload fileName cannot exceed 255 bytes",
        ));
    }
    if name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(ApiError::bad_request(
            "Upload fileName contains invalid path or control characters",
        ));
    }
    if name == "." || name == ".." || name.starts_with('.') {
        return Err(ApiError::bad_request(
            "Hidden files and relative path segments are not allowed for upload",
        ));
    }
    if name.to_ascii_lowercase().ends_with(".helm.tmp") {
        return Err(ApiError::bad_request(
            "Temporary '.helm.tmp' filenames cannot be uploaded",
        ));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(name.to_string()),
        _ => Err(ApiError::bad_request(
            "Upload fileName must be a single filename without directory components",
        )),
    }
}

fn validate_upload_subdir(raw: &str) -> Result<PathBuf, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(PathBuf::new());
    }
    if trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.starts_with('/')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(ApiError::bad_request(
            "Destination subfolder must be a safe relative path without leading slashes or backslashes",
        ));
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.starts_with('.') || s == ".." {
                    return Err(ApiError::bad_request(
                        "Destination subfolder cannot contain hidden or parent-directory segments",
                    ));
                }
                rel.push(seg);
            }
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ApiError::bad_request(
                    "Destination subfolder cannot traverse outside the library source directory",
                ));
            }
        }
    }
    Ok(rel)
}

async fn atomic_publish_no_clobber(temp_path: &Path, dest_path: &Path) -> Result<(), ApiError> {
    // A checked rename may overwrite a new destination. Refuse publication if
    // this filesystem cannot create a link without replacing an existing file.
    match tokio::fs::hard_link(temp_path, dest_path).await {
        Ok(()) => {
            tokio::fs::remove_file(temp_path).await?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(ApiError::conflict(
            "A file already exists at this destination",
        )),
        Err(err) => Err(ApiError::from(err)),
    }
}

async fn upload_library_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<UploadLibraryFileResponse> {
    let lib = state
        .db
        .get_library(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;

    let raw_name = q
        .file_name
        .as_deref()
        .or_else(|| headers.get("x-file-name").and_then(|v| v.to_str().ok()))
        .unwrap_or("");
    let file_name = validate_upload_file_name(raw_name)?;

    // Enforce extension against library container_filter (or safe fallback media allowlist).
    let ext = Path::new(&file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if ext.is_empty() {
        return Err(ApiError::bad_request(
            "Uploaded files must have a media file extension",
        ));
    }
    let allowed_exts: Vec<String> = lib
        .container_filter
        .iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    if !SAFE_FALLBACK_MEDIA_EXTS.contains(&ext.as_str()) {
        return Err(ApiError::bad_request("Unsupported upload container"));
    }
    if !allowed_exts.is_empty() {
        if !allowed_exts.iter().any(|allowed| allowed == &ext) {
            return Err(ApiError::bad_request(format!(
                "File extension '.{ext}' is not permitted by this library's container filter ({})",
                allowed_exts.join(", ")
            )));
        }
    }

    // Resolve chosen source root strictly against lib.source_paths (never arbitrary paths).
    if lib.source_paths.is_empty() {
        return Err(ApiError::bad_request(
            "Library has no configured source directories",
        ));
    }
    let selected_root_str = if let Some(dest_root) = q
        .destination_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lib.source_paths
            .iter()
            .find(|s| s.trim() == dest_root)
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "Destination '{dest_root}' is not a configured source directory for library '{}'",
                    lib.name
                ))
            })?
            .trim()
            .to_string()
    } else {
        let idx = q.source_root_index.unwrap_or(0);
        lib.source_paths
            .get(idx)
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "Invalid sourceRootIndex {idx} (library has {} source path(s))",
                    lib.source_paths.len()
                ))
            })?
            .trim()
            .to_string()
    };

    let raw_root = PathBuf::from(&selected_root_str);
    let canon_root = tokio::fs::canonicalize(&raw_root).await.map_err(|_| {
        ApiError::bad_request(format!(
            "Destination directory '{}' does not exist or is not accessible on the server",
            raw_root.display()
        ))
    })?;
    let root_meta = tokio::fs::metadata(&canon_root).await.map_err(|err| {
        ApiError::bad_request(format!(
            "Cannot access destination directory '{}': {err}",
            raw_root.display()
        ))
    })?;
    if !root_meta.is_dir() {
        return Err(ApiError::bad_request(format!(
            "Destination path '{}' is not a directory",
            raw_root.display()
        )));
    }

    let rel_subdir = validate_upload_subdir(q.subdir.as_deref().unwrap_or(""))?;
    // Verify each subdirectory component exists, is a real directory, and is not a symlink.
    let mut walk_check = canon_root.clone();
    for comp in rel_subdir.components() {
        walk_check.push(comp);
        let sym = tokio::fs::symlink_metadata(&walk_check)
            .await
            .map_err(|_| {
                ApiError::bad_request(format!(
                    "Destination subfolder '{}' does not exist inside '{}'",
                    rel_subdir.display(),
                    raw_root.display()
                ))
            })?;
        if sym.file_type().is_symlink() {
            return Err(ApiError::bad_request(
                "Uploading through symbolic links in destination subfolders is not allowed",
            ));
        }
        if !sym.is_dir() {
            return Err(ApiError::bad_request(format!(
                "Destination subfolder '{}' is not a directory",
                rel_subdir.display()
            )));
        }
    }

    let canon_target_dir = tokio::fs::canonicalize(&walk_check).await.map_err(|_| {
        ApiError::bad_request(format!(
            "Destination directory '{}' is not accessible on the server",
            walk_check.display()
        ))
    })?;
    if canon_target_dir != canon_root && !canon_target_dir.starts_with(&canon_root) {
        return Err(ApiError::bad_request(
            "Destination resolves outside the library's configured source directory",
        ));
    }

    // Refuse writing into cache, quarantine, or this library's output directory.
    let all_libs = state.db.list_libraries().await?;
    let excluded_dirs = collect_excluded_dirs(&all_libs, &lib).await;
    if is_under_any_dir(&canon_target_dir, &excluded_dirs) {
        return Err(ApiError::bad_request(
            "Destination overlaps an excluded cache, output, or quarantine directory",
        ));
    }

    let canon_dest_path = canon_target_dir.join(&file_name);
    let raw_dest_path = if rel_subdir.as_os_str().is_empty() {
        raw_root.join(&file_name)
    } else {
        raw_root.join(&rel_subdir).join(&file_name)
    };
    let relative_path = if rel_subdir.as_os_str().is_empty() {
        file_name.clone()
    } else {
        rel_subdir.join(&file_name).to_string_lossy().to_string()
    };

    // Enforce exclude patterns so uploaded files are never silently hidden from the library.
    let lower_dest = raw_dest_path.to_string_lossy().to_lowercase();
    for pat in &lib.exclude_patterns {
        let p = pat.trim().to_lowercase();
        if !p.is_empty() && lower_dest.contains(&p) {
            return Err(ApiError::bad_request(format!(
                "Destination path matches library exclude pattern '{pat}'"
            )));
        }
    }

    // Never overwrite an existing file or symlink.
    match tokio::fs::symlink_metadata(&canon_dest_path).await {
        Ok(_) => {
            return Err(ApiError::conflict(format!(
                "File '{file_name}' already exists at destination; overwriting existing media is not permitted"
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(ApiError::from(e)),
    }

    let max_bytes = max_upload_bytes();
    let expected_len: Option<u64> = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    if let Some(len) = expected_len {
        if len == 0 {
            return Err(ApiError::bad_request("Cannot upload an empty file"));
        }
        if len > max_bytes {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("Upload exceeds maximum permitted size of {max_bytes} bytes"),
            ));
        }
    }

    // Stream directly to a hidden `.helm.tmp` file in the destination directory with O_EXCL.
    let temp_name = format!(".helm-upload-{}.helm.tmp", Uuid::new_v4().simple());
    let temp_path = canon_target_dir.join(temp_name);
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .await
        .map_err(|err| {
            ApiError::bad_request(format!(
                "Cannot write to destination directory '{}': {err}",
                raw_root.display()
            ))
        })?;
    let mut cleanup_guard = TempUploadGuard::new(temp_path.clone());

    let mut stream = body.into_data_stream();
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;

    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => {
                if bytes.is_empty() {
                    continue;
                }
                written = written.saturating_add(bytes.len() as u64);
                if written > max_bytes {
                    drop(out);
                    return Err(ApiError(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        format!("Upload exceeds maximum permitted size of {max_bytes} bytes"),
                    ));
                }
                hasher.update(&bytes);
                if let Err(err) = out.write_all(&bytes).await {
                    drop(out);
                    return Err(ApiError::from(err));
                }
            }
            Err(err) => {
                drop(out);
                return Err(ApiError::bad_request(format!(
                    "Upload stream interrupted or cancelled: {err}"
                )));
            }
        }
    }

    if let Err(err) = out.flush().await {
        drop(out);
        return Err(ApiError::from(err));
    }
    if let Err(err) = out.sync_data().await {
        drop(out);
        return Err(ApiError::from(err));
    }
    drop(out);

    if written == 0 {
        return Err(ApiError::bad_request("Cannot upload an empty file"));
    }
    if let Some(expected) = expected_len {
        if written != expected {
            return Err(ApiError::bad_request(format!(
                "Upload incomplete: received {written} of {expected} bytes"
            )));
        }
    }

    // Transfers can outlive a library edit. Revalidate under the scan lock
    // before publication, without holding that lock for the entire upload.
    let probe = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        helm_media::probe_file(&temp_path),
    )
    .await
    .map_err(|_| ApiError::bad_request("Uploaded media probe timed out"))?
    .map_err(|_| ApiError::bad_request("Upload does not contain readable media"))?;
    if probe.video_codec.is_none() && probe.audio_codecs.is_empty() {
        return Err(ApiError::bad_request(
            "Upload has no playable video or audio tracks",
        ));
    }
    let scan_guard = state
        .watchers
        .library_lock(&lib.id)
        .await
        .lock_owned()
        .await;
    let guard = state.watchers.upload_barrier().await;
    if state
        .db
        .get_library(&lib.id)
        .await?
        .is_none_or(|current| current.updated_at != lib.updated_at)
        || tokio::fs::canonicalize(raw_root.join(&rel_subdir)).await? != canon_target_dir
    {
        return Err(ApiError::conflict(
            "Upload destination changed during transfer",
        ));
    }
    atomic_publish_no_clobber(&temp_path, &canon_dest_path).await?;
    drop(guard);
    drop(scan_guard);
    cleanup_guard.defuse();

    let sha256 = hex::encode(hasher.finalize());
    let indexed = if q.rescan.unwrap_or(true) {
        match state
            .watchers
            .index_uploaded_file(&lib.id, &raw_dest_path, &relative_path)
            .await
        {
            Ok(file) => Some(file),
            Err(err) => {
                tracing::warn!(%err, path = %raw_dest_path.display(), "Uploaded file saved but immediate index failed");
                None
            }
        }
    } else {
        None
    };

    Ok(Json(UploadLibraryFileResponse {
        library_id: lib.id,
        file_name,
        path: raw_dest_path.to_string_lossy().to_string(),
        relative_path,
        size_bytes: written,
        sha256,
        file: indexed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use helm_core::{ApiKeyScope, CreateApiKeyRequest, FileStatus, HealthStatus, Library};
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use std::sync::Arc;
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    use crate::scanner::FolderWatchManager;
    use crate::{build_router, BackupCoordinator};

    async fn make_app(root: &Path) -> (Router, AppState) {
        let db = Database::connect(&root.join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers =
            WorkerManager::new(db.clone(), events.clone(), root.to_owned(), "test".into())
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
            db,
            workers,
            watchers,
            events,
            data_dir: root.to_owned(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
            runtime: crate::runtime::RuntimeContext::for_tests(root),
        };
        let app = build_router(state.clone());
        (app, state)
    }

    async fn create_lib(state: &AppState, name: &str, src: &Path, cache: &Path) -> Library {
        state
            .db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name": name,
                    "sourcePaths": [src],
                    "cacheDir": cache,
                    "folderWatch": false,
                    "scanIntervalSecs": 0,
                    "healthCheckMode": "quick",
                    "intakeDelaySecs": 0
                }))
                .unwrap(),
            )
            .await
            .unwrap()
    }

    fn write_clip(path: &Path) {
        assert!(std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:duration=0.2",
                "-c:v",
                "mpeg4",
            ])
            .arg(path)
            .status()
            .unwrap()
            .success());
    }

    async fn json_body(res: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn check_directory_path_warns_on_missing_and_non_dir() {
        let tmp = TempDir::new().unwrap();
        let (app, _state) = make_app(tmp.path()).await;
        let existing = tmp.path().join("media");
        std::fs::create_dir(&existing).unwrap();
        let missing = tmp.path().join("absent-media");
        let file = tmp.path().join("not-a-dir.mkv");
        std::fs::write(&file, b"abc").unwrap();

        let res = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/api/v1/fs/check?path={}",
                    url::form_urlencoded::byte_serialize(existing.to_str().unwrap().as_bytes())
                        .collect::<String>()
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["status"], "ok");
        assert_eq!(body["exists"], true);
        assert!(body["warning"].is_null());

        let res = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/api/v1/fs/check?path={}",
                    url::form_urlencoded::byte_serialize(missing.to_str().unwrap().as_bytes())
                        .collect::<String>()
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["status"], "missing");
        assert_eq!(body["exists"], false);
        assert_eq!(body["willBeCreated"], false);
        assert!(body["warning"].as_str().unwrap().contains("does not exist"));
        // Must NEVER create the directory on disk.
        assert!(!missing.exists());

        let res = app
            .oneshot(
                Request::get(format!(
                    "/api/v1/fs/check?path={}",
                    url::form_urlencoded::byte_serialize(file.to_str().unwrap().as_bytes())
                        .collect::<String>()
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        let body = json_body(res).await;
        assert_eq!(body["status"], "not_a_directory");
        assert!(body["warning"]
            .as_str()
            .unwrap()
            .contains("not a directory"));
    }

    #[tokio::test]
    async fn scan_all_new_and_fresh_across_two_libraries() {
        let tmp = TempDir::new().unwrap();
        let (app, state) = make_app(tmp.path()).await;
        let src_a = tmp.path().join("lib-a");
        let src_b = tmp.path().join("lib-b");
        std::fs::create_dir(&src_a).unwrap();
        std::fs::create_dir(&src_b).unwrap();
        let lib_a = create_lib(&state, "Alpha", &src_a, &tmp.path().join("cache-a")).await;
        let lib_b = create_lib(&state, "Beta", &src_b, &tmp.path().join("cache-b")).await;

        let clip_a = src_a.join("a1.mp4");
        let clip_b = src_b.join("b1.mp4");
        write_clip(&clip_a);
        write_clip(&clip_b);

        // One command finds new items in both libraries.
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/libraries/scan-all")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"fresh":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["librariesScanned"], 2);
        assert_eq!(body["totalAdded"], 2);

        // Mark both as Completed, then trigger fresh scan all to rebuild both.
        let fa = state
            .db
            .get_file_by_path(clip_a.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let fb = state
            .db
            .get_file_by_path(clip_b.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        state
            .db
            .update_file_status(&fa.id, FileStatus::Completed, None)
            .await
            .unwrap();
        state
            .db
            .update_file_status(&fb.id, FileStatus::Skipped, None)
            .await
            .unwrap();

        let res = app
            .oneshot(
                Request::post("/api/v1/libraries/scan-all")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"fresh":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["fresh"], true);
        assert_eq!(body["librariesScanned"], 2);
        assert_eq!(
            state.db.get_file(&fa.id).await.unwrap().unwrap().status,
            FileStatus::Queued
        );
        assert_eq!(
            state.db.get_file(&fb.id).await.unwrap().unwrap().status,
            FileStatus::Queued
        );
        assert!(state.db.get_library(&lib_a.id).await.unwrap().is_some());
        assert!(state.db.get_library(&lib_b.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn filtered_queue_preview_export_and_apply_share_the_same_scope() {
        let tmp = TempDir::new().unwrap();
        let (app, state) = make_app(tmp.path()).await;
        let src = tmp.path().join("films");
        std::fs::create_dir(&src).unwrap();
        let lib = create_lib(&state, "Movies", &src, &tmp.path().join("cache")).await;
        let path = src.join("film.mp4");
        write_clip(&path);
        state.watchers.scan_library(&lib.id, false).await.unwrap();
        let file = state
            .db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let request = |token: Option<&str>| {
            Request::post("/api/v1/files/selection")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "filters":{"libraryId":lib.id,"search":"film","maxDurationSecs":100},
                        "action":"skip","previewToken":token
                    })
                    .to_string(),
                ))
                .unwrap()
        };
        let preview = json_body(app.clone().oneshot(request(None)).await.unwrap()).await;
        assert_eq!(preview["eligible"], 1, "{preview}");
        let token = preview["previewToken"].as_str().unwrap();
        let export = app
            .clone()
            .oneshot(
                Request::get("/api/v1/files/export.csv?search=film&maxDurationSecs=100")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(export.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(export.into_body(), 4096)
            .await
            .unwrap();
        assert!(std::str::from_utf8(&bytes).unwrap().contains(&file.id));
        let invalid = app
            .clone()
            .oneshot(
                Request::get("/api/v1/files?minDurationSecs=5&maxDurationSecs=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        let result = json_body(app.clone().oneshot(request(Some(token))).await.unwrap()).await;
        assert_eq!(result["affected"], 1, "{result}");
        assert_eq!(
            app.clone()
                .oneshot(request(Some(token)))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        state
            .db
            .update_file_health(&file.id, HealthStatus::Queued, None)
            .await
            .unwrap();
        let selected = Request::post("/api/v1/files/bulk")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({"fileIds":[file.id],"action":"skip_health"}).to_string(),
            ))
            .unwrap();
        let response = json_body(app.oneshot(selected).await.unwrap()).await;
        assert_eq!(response["affected"], 1, "{response}");
        let after = state.db.get_file(&file.id).await.unwrap().unwrap();
        assert_eq!(after.health_status, HealthStatus::Unscanned);
        assert_eq!(after.status, FileStatus::Skipped);
        assert!(path.exists());
    }

    #[tokio::test]
    async fn maintenance_endpoints_and_protections() {
        let tmp = TempDir::new().unwrap();
        let (app, state) = make_app(tmp.path()).await;
        let src_a = tmp.path().join("lib-a");
        let src_b = tmp.path().join("lib-b");
        std::fs::create_dir(&src_a).unwrap();
        std::fs::create_dir(&src_b).unwrap();
        let lib_a = create_lib(&state, "Alpha", &src_a, &tmp.path().join("cache-a")).await;
        let lib_b = create_lib(&state, "Beta", &src_b, &tmp.path().join("cache-b")).await;

        let disk_clip = src_a.join("keep-on-disk.mp4");
        write_clip(&disk_clip);
        state.watchers.scan_library(&lib_a.id, false).await.unwrap();
        let real_file = state
            .db
            .get_file_by_path(disk_clip.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();

        // Populate 60 additional idle files in Alpha across >1 page + 1 staged file.
        for i in 0..60 {
            let p = src_a.join(format!("p-{i:02}.mkv"));
            let (f, _) = state
                .db
                .upsert_scanned_file(helm_db::UpsertScannedFile {
                    library_id: lib_a.id.clone(),
                    abs_path: p.to_string_lossy().to_string(),
                    relative_path: format!("p-{i:02}.mkv"),
                    file_name: format!("p-{i:02}.mkv"),
                    extension: "mkv".into(),
                    size_bytes: 1000,
                    mtime_ms: 100,
                    initial_status: FileStatus::Completed,
                    initial_health_status: if i % 2 == 0 {
                        HealthStatus::Healthy
                    } else {
                        HealthStatus::Error
                    },
                    container: None,
                    video_codec: None,
                    video_width: None,
                    video_height: None,
                    video_bit_depth: None,
                    hdr_format: None,
                    audio_codecs: vec![],
                    subtitle_codecs: vec![],
                    duration_secs: None,
                    bitrate_bps: None,
                    probe_json: None,
                })
                .await
                .unwrap();
            if i == 0 {
                state
                    .db
                    .set_file_staged(
                        &f.id,
                        tmp.path().join("cache-a/staged.mkv").to_str().unwrap(),
                        500,
                        1000,
                        100,
                        &"b".repeat(64),
                        None,
                    )
                    .await
                    .unwrap();
            }
        }
        state
            .db
            .update_file_status(&real_file.id, FileStatus::Completed, None)
            .await
            .unwrap();

        // Cancel scan endpoint returns clean response when idle.
        let res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/scan/cancel", lib_a.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(json_body(res).await["cancelled"], false);

        // Requeue whole library for encoding across pages, skipping staged file.
        let res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/requeue-transcode", lib_a.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["affected"], 60);
        assert_eq!(body["skippedStaged"], 1);

        // Requeue whole library for health across pages (healthy + error together).
        let res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/requeue-health", lib_a.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["affected"], 60);
        assert_eq!(body["skippedStaged"], 1);

        // Record storage ledger entries for both libraries before resetting stats.
        state
            .db
            .record_storage_adjustment("stat-a", &lib_a.id, 100_000, 40_000)
            .await
            .unwrap();
        state
            .db
            .record_storage_adjustment("stat-b", &lib_b.id, 80_000, 30_000)
            .await
            .unwrap();

        // Reset Alpha stats only; Beta stays unchanged; ledger preserved.
        let res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/reset-stats", lib_a.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let a_analytics = state
            .db
            .analytics_summary_filtered("all", Some(&lib_a.id))
            .await
            .unwrap();
        let b_analytics = state
            .db
            .analytics_summary_filtered("all", Some(&lib_b.id))
            .await
            .unwrap();
        assert_eq!(a_analytics.space_saved_bytes, 0);
        assert_eq!(a_analytics.total_files, 61);
        assert_eq!(b_analytics.space_saved_bytes, 50_000);

        // Reset all stats without dropping indexed files or storage ledger.
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/libraries/reset-stats")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let all_analytics = state
            .db
            .analytics_summary_filtered("all", None)
            .await
            .unwrap();
        assert_eq!(all_analytics.space_saved_bytes, 0);
        assert_eq!(all_analytics.total_files, 61);
        assert_eq!(
            state
                .db
                .storage_report(None, None, None, None)
                .await
                .unwrap()
                .space_saved_bytes,
            110_000
        );

        // Forget files clears idle rows, protects staged row, keeps media on disk,
        // keeps library config, and preserves storage ledger.
        let res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/forget-files", lib_a.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = json_body(res).await;
        assert_eq!(body["removed"], 60);
        assert_eq!(body["skippedStaged"], 1);
        assert_eq!(body["remaining"], 1);
        assert!(
            disk_clip.exists(),
            "source media file on disk must never be deleted"
        );
        assert!(state.db.get_library(&lib_a.id).await.unwrap().is_some());
        assert_eq!(
            state
                .db
                .storage_report(None, Some(&lib_a.id), None, None)
                .await
                .unwrap()
                .space_saved_bytes,
            60_000
        );

        // Calling forget-files again when only the staged file remains returns 409 Conflict.
        let res = app
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/forget-files", lib_a.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn safe_uploads_hashes_cancel_cleanup_and_security_checks() {
        let tmp = TempDir::new().unwrap();
        let (app, state) = make_app(tmp.path()).await;
        let src = tmp.path().join("media");
        let sub = src.join("clips");
        std::fs::create_dir_all(&sub).unwrap();
        let lib = create_lib(&state, "Uploads", &src, &tmp.path().join("cache")).await;

        // Generate two real tiny clips to upload.
        let gen1 = tmp.path().join("src1.mp4");
        let gen2 = tmp.path().join("src2.mp4");
        write_clip(&gen1);
        write_clip(&gen2);
        let bytes1 = std::fs::read(&gen1).unwrap();
        let bytes2 = std::fs::read(&gen2).unwrap();
        let hash1 = hex::encode(Sha256::digest(&bytes1));
        let hash2 = hex::encode(Sha256::digest(&bytes2));

        // Upload clip 1 to root, clip 2 to valid subdir.
        let res1 = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "/api/v1/libraries/{}/upload?fileName=clip1.mp4&rescan=true",
                    lib.id
                ))
                .header(header::CONTENT_LENGTH, bytes1.len().to_string())
                .body(Body::from(bytes1.clone()))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res1.status(), StatusCode::OK);
        let b1 = json_body(res1).await;
        assert_eq!(b1["sha256"], hash1);
        assert_eq!(b1["sizeBytes"], bytes1.len() as u64);
        assert!(b1["file"]["id"].is_string());
        assert_eq!(
            hex::encode(Sha256::digest(
                std::fs::read(src.join("clip1.mp4")).unwrap()
            )),
            hash1
        );

        let res2 = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "/api/v1/libraries/{}/upload?fileName=clip2.mp4&subdir=clips&rescan=true",
                    lib.id
                ))
                .header(header::CONTENT_LENGTH, bytes2.len().to_string())
                .body(Body::from(bytes2.clone()))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res2.status(), StatusCode::OK);
        let b2 = json_body(res2).await;
        assert_eq!(b2["sha256"], hash2);
        assert_eq!(
            hex::encode(Sha256::digest(
                std::fs::read(sub.join("clip2.mp4")).unwrap()
            )),
            hash2
        );

        // Reject invalid data before making a media filename visible.
        let invalid = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "/api/v1/libraries/{}/upload?fileName=invalid.mp4",
                    lib.id
                ))
                .body(Body::from("not a clip"))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        assert!(!src.join("invalid.mp4").exists());

        // No overwrite of existing media (409 Conflict, original bytes intact).
        let overwrite = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "/api/v1/libraries/{}/upload?fileName=clip1.mp4",
                    lib.id
                ))
                .body(Body::from(b"tampered".to_vec()))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(overwrite.status(), StatusCode::CONFLICT);
        assert_eq!(std::fs::read(src.join("clip1.mp4")).unwrap(), bytes1);

        // Interrupted/truncated upload cleans up temp file and adds no media.
        let partial = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "/api/v1/libraries/{}/upload?fileName=aborted.mp4",
                    lib.id
                ))
                .header(header::CONTENT_LENGTH, "10000")
                .body(Body::from(b"partial-bytes".to_vec()))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(partial.status(), StatusCode::BAD_REQUEST);
        assert!(!src.join("aborted.mp4").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&src)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".helm.tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "aborted upload must leave no .helm.tmp files"
        );

        // Invalid destination, traversal, disallowed extension all rejected.
        for bad_url in [
            format!(
                "/api/v1/libraries/{}/upload?fileName=bad.mp4&destinationRoot=/nonexistent/dir",
                lib.id
            ),
            format!("/api/v1/libraries/{}/upload?fileName=../escape.mp4", lib.id),
            format!(
                "/api/v1/libraries/{}/upload?fileName=bad.mp4&subdir=../escape",
                lib.id
            ),
            format!(
                "/api/v1/libraries/{}/upload?fileName=bad.mp4&subdir=missing-sub",
                lib.id
            ),
            format!("/api/v1/libraries/{}/upload?fileName=shell.sh", lib.id),
            format!("/api/v1/libraries/{}/upload?fileName=.hidden.mp4", lib.id),
        ] {
            let res = app
                .clone()
                .oneshot(
                    Request::post(bad_url)
                        .body(Body::from(bytes1.clone()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST);
            let err_body = json_body(res).await;
            assert!(err_body["error"].as_str().is_some_and(|s| !s.is_empty()));
        }

        // Auth check: read-only API key cannot upload or trigger maintenance writes.
        state
            .db
            .create_user("admin", "hash", helm_core::UserRole::Admin)
            .await
            .unwrap();
        state
            .db
            .set_setting("auth_enabled", &serde_json::json!(true))
            .await
            .unwrap();
        let read_key = state
            .db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "viewer".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap();
        let denied = app
            .oneshot(
                Request::post(format!("/api/v1/libraries/{}/forget-files", lib.id))
                    .header("x-api-key", &read_key.api_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    }
}
