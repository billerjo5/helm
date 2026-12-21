use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use helm_core::BackupKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::warn;
use uuid::Uuid;

use crate::{phase4_routes, ApiError, ApiResult, AppState};

const STATUS_FILE_NAME: &str = ".backup-status.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackupRunState {
    #[default]
    Idle,
    Running,
    Completed,
    Failed,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupOperationKind {
    Backup,
    Restore,
}

#[derive(Debug, Clone)]
pub struct ActiveBackupRun {
    pub run_id: String,
    pub operation: BackupOperationKind,
    pub kind: BackupKind,
    pub backup_name: String,
    pub stage: String,
    pub started_at: String,
    pub updated_at: String,
    pub estimated_total_bytes: u64,
    pub temp_path: Option<PathBuf>,
    pub dest_path: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub struct BackupStatusTracker {
    active: Arc<StdMutex<Option<ActiveBackupRun>>>,
}

impl BackupStatusTracker {
    pub fn active_snapshot(&self) -> Option<ActiveBackupRun> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_active(&self, run: ActiveBackupRun) {
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = Some(run);
    }

    fn update_stage(&self, run_id: &str, stage: &str, updated_at: &str) {
        if let Some(run) = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            if run.run_id == run_id {
                run.stage = stage.to_string();
                run.updated_at = updated_at.to_string();
            }
        }
    }

    fn clear_if_matches(&self, run_id: &str) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|r| r.run_id == run_id) {
            *guard = None;
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedBackupStatus {
    #[serde(default)]
    pub state: BackupRunState,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub operation: Option<BackupOperationKind>,
    #[serde(default)]
    pub kind: Option<BackupKind>,
    #[serde(default)]
    pub backup_name: Option<String>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub estimated_total_bytes: Option<u64>,
    #[serde(default)]
    pub pruned_count: usize,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub last_completed_name: Option<String>,
    #[serde(default)]
    pub last_completed_kind: Option<BackupKind>,
    #[serde(default)]
    pub last_completed_at: Option<String>,
    #[serde(default)]
    pub last_completed_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupStatusResponse {
    pub state: BackupRunState,
    pub in_progress: bool,
    pub stale: bool,
    pub can_reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<BackupOperationKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<BackupKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_written: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_total_bytes: Option<u64>,
    pub progress_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub pruned_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub orphaned_temp_files: Vec<String>,
    pub backup_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_completed_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_completed_kind: Option<BackupKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_completed_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetBackupStatusResponse {
    pub ok: bool,
    pub reset: bool,
    pub previous_state: BackupRunState,
    pub cleaned_temp_files: Vec<String>,
    pub status: BackupStatusResponse,
}

#[derive(Debug, Deserialize, Default)]
pub struct CreateBackupQuery {
    #[serde(default, rename = "async", alias = "background")]
    pub r#async: bool,
}

pub fn status_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("backups").join(STATUS_FILE_NAME)
}

fn estimate_source_db_bytes(data_dir: &Path) -> u64 {
    let main = std::fs::metadata(data_dir.join("helm.db"))
        .map(|m| m.len())
        .unwrap_or(0);
    let wal = std::fs::metadata(data_dir.join("helm.db-wal"))
        .map(|m| m.len())
        .unwrap_or(0);
    main.saturating_add(wal)
}

enum LoadedStatus {
    Missing,
    Valid(PersistedBackupStatus),
    Corrupted(String),
}

fn read_persisted_status(data_dir: &Path) -> LoadedStatus {
    let path = status_file_path(data_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LoadedStatus::Missing,
        Err(e) => {
            return LoadedStatus::Corrupted(format!("Unable to read backup status metadata: {e}"))
        }
    };
    match serde_json::from_str::<PersistedBackupStatus>(&raw) {
        Ok(st) => LoadedStatus::Valid(st),
        Err(e) => LoadedStatus::Corrupted(format!("Backup status metadata is unreadable ({e})")),
    }
}

pub fn write_persisted_status(data_dir: &Path, status: &PersistedBackupStatus) {
    let backups_dir = data_dir.join("backups");
    if let Err(e) = std::fs::create_dir_all(&backups_dir) {
        warn!(error = %e, "Failed to create backups directory for status file");
        return;
    }
    let path = status_file_path(data_dir);
    let tmp = backups_dir.join(format!(
        "{STATUS_FILE_NAME}.{}.tmp",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let payload = match serde_json::to_vec_pretty(status) {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "Failed to serialize backup status");
            return;
        }
    };
    if let Err(e) = std::fs::write(&tmp, payload) {
        warn!(error = %e, "Failed to write temporary backup status file");
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        warn!(error = %e, "Failed to atomically replace backup status file");
        let _ = std::fs::remove_file(&tmp);
    }
}

fn list_orphaned_temp_files(data_dir: &Path) -> Vec<String> {
    let backups_dir = data_dir.join("backups");
    let Ok(rd) = std::fs::read_dir(&backups_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".db.tmp")
            || !["auto-", "helm-", "pre-restore-"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            found.push(name);
        }
    }
    found.sort();
    found
}

/// RAII guard for tracking an active backup or restore run.
///
/// Clearing the in-memory active slot on `Drop` guarantees a cancelled or panicked task never
/// deadlocks status reporting, while leaving `.backup-status.json` in `Running` so the abnormal
/// interruption is surfaced as `stale` until recovered via `POST /api/v1/system/backups/reset-status`
/// or superseded by a subsequent backup.
pub struct BackupRunGuard {
    tracker: BackupStatusTracker,
    data_dir: PathBuf,
    run_id: String,
    operation: BackupOperationKind,
    kind: BackupKind,
    backup_name: String,
    started_at: String,
    estimated_total_bytes: u64,
    persisted: PersistedBackupStatus,
    finished: bool,
}

impl BackupRunGuard {
    pub fn begin(
        state: &AppState,
        operation: BackupOperationKind,
        kind: BackupKind,
        backup_name: String,
        stage: &str,
        dest_path: Option<PathBuf>,
    ) -> Self {
        let now = Utc::now().to_rfc3339();
        let run_id = Uuid::new_v4().to_string();
        let estimated_total_bytes = estimate_source_db_bytes(&state.data_dir);
        let temp_path = dest_path.as_ref().map(|p| p.with_extension("db.tmp"));

        let prev = match read_persisted_status(&state.data_dir) {
            LoadedStatus::Valid(st) => st,
            _ => PersistedBackupStatus::default(),
        };

        let persisted = PersistedBackupStatus {
            state: BackupRunState::Running,
            run_id: Some(run_id.clone()),
            operation: Some(operation),
            kind: Some(kind),
            backup_name: Some(backup_name.clone()),
            stage: Some(stage.to_string()),
            started_at: Some(now.clone()),
            updated_at: Some(now.clone()),
            completed_at: None,
            size_bytes: None,
            estimated_total_bytes: Some(estimated_total_bytes),
            pruned_count: 0,
            error: None,
            last_completed_name: prev.last_completed_name,
            last_completed_kind: prev.last_completed_kind,
            last_completed_at: prev.last_completed_at,
            last_completed_size_bytes: prev.last_completed_size_bytes,
        };

        state.backups.tracker.set_active(ActiveBackupRun {
            run_id: run_id.clone(),
            operation,
            kind,
            backup_name: backup_name.clone(),
            stage: stage.to_string(),
            started_at: now.clone(),
            updated_at: now.clone(),
            estimated_total_bytes,
            temp_path,
            dest_path,
        });
        write_persisted_status(&state.data_dir, &persisted);

        Self {
            tracker: state.backups.tracker.clone(),
            data_dir: state.data_dir.clone(),
            run_id,
            operation,
            kind,
            backup_name,
            started_at: now,
            estimated_total_bytes,
            persisted,
            finished: false,
        }
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn set_stage(&mut self, stage: &str) {
        let now = Utc::now().to_rfc3339();
        self.persisted.stage = Some(stage.to_string());
        self.persisted.updated_at = Some(now.clone());
        self.tracker.update_stage(&self.run_id, stage, &now);
        write_persisted_status(&self.data_dir, &self.persisted);
    }

    pub fn finish_ok(mut self, size_bytes: Option<u64>, pruned_count: usize) {
        let now = Utc::now().to_rfc3339();
        self.persisted.state = BackupRunState::Completed;
        self.persisted.stage = Some("completed".to_string());
        self.persisted.updated_at = Some(now.clone());
        self.persisted.completed_at = Some(now.clone());
        self.persisted.size_bytes = size_bytes;
        self.persisted.pruned_count = pruned_count;
        self.persisted.error = None;
        if self.operation == BackupOperationKind::Backup {
            self.persisted.last_completed_name = Some(self.backup_name.clone());
            self.persisted.last_completed_kind = Some(self.kind);
            self.persisted.last_completed_at = Some(now);
            self.persisted.last_completed_size_bytes = size_bytes;
        }
        write_persisted_status(&self.data_dir, &self.persisted);
        self.tracker.clear_if_matches(&self.run_id);
        self.finished = true;
    }

    pub fn finish_err(mut self, error: impl Into<String>) {
        let now = Utc::now().to_rfc3339();
        self.persisted.state = BackupRunState::Failed;
        self.persisted.stage = Some("failed".to_string());
        self.persisted.updated_at = Some(now.clone());
        self.persisted.completed_at = Some(now);
        self.persisted.error = Some(error.into());
        write_persisted_status(&self.data_dir, &self.persisted);
        self.tracker.clear_if_matches(&self.run_id);
        self.finished = true;
    }

    pub fn started_at(&self) -> &str {
        &self.started_at
    }

    pub fn estimated_total_bytes(&self) -> u64 {
        self.estimated_total_bytes
    }
}

impl Drop for BackupRunGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.tracker.clear_if_matches(&self.run_id);
        }
    }
}

pub async fn build_backup_status(state: &AppState) -> BackupStatusResponse {
    // Snapshot the active run before reading its persistent state. A run that
    // finishes during this poll can still be shown as running until the next
    // poll. Count snapshots last so a completed run is already in inventory.
    let active = state.backups.tracker.active_snapshot();
    let loaded = read_persisted_status(&state.data_dir);
    let active = active.or_else(|| state.backups.tracker.active_snapshot());
    let orphaned_temp_files = if active.is_none() {
        list_orphaned_temp_files(&state.data_dir)
    } else {
        Vec::new()
    };
    let backup_count = phase4_routes::list_backup_records(&state.data_dir)
        .await
        .map(|v| v.len())
        .unwrap_or(0);

    let persisted_last = match &loaded {
        LoadedStatus::Valid(st) => Some(st),
        _ => None,
    };

    // Never wait on `state.backups.lock` so polling works concurrently while a backup runs.
    if let Some(active) = active {
        let bytes_written = active
            .temp_path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            .or_else(|| {
                active
                    .dest_path
                    .as_ref()
                    .and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            })
            .unwrap_or(0);
        let progress_pct = if active.estimated_total_bytes > 0 {
            ((bytes_written as f64 / active.estimated_total_bytes as f64) * 100.0).clamp(0.0, 99.0)
        } else {
            0.0
        };
        return BackupStatusResponse {
            state: BackupRunState::Running,
            in_progress: true,
            stale: false,
            can_reset: false,
            stale_reason: None,
            run_id: Some(active.run_id),
            operation: Some(active.operation),
            kind: Some(active.kind),
            backup_name: Some(active.backup_name),
            stage: Some(active.stage),
            started_at: Some(active.started_at),
            updated_at: Some(active.updated_at),
            completed_at: None,
            bytes_written: Some(bytes_written),
            estimated_total_bytes: Some(active.estimated_total_bytes),
            progress_pct,
            size_bytes: None,
            pruned_count: 0,
            error: None,
            orphaned_temp_files: Vec::new(),
            backup_count,
            last_completed_name: persisted_last.and_then(|p| p.last_completed_name.clone()),
            last_completed_kind: persisted_last.and_then(|p| p.last_completed_kind),
            last_completed_at: persisted_last.and_then(|p| p.last_completed_at.clone()),
            last_completed_size_bytes: persisted_last.and_then(|p| p.last_completed_size_bytes),
        };
    }

    match loaded {
        LoadedStatus::Corrupted(reason) => BackupStatusResponse {
            state: BackupRunState::Stale,
            in_progress: false,
            stale: true,
            can_reset: true,
            stale_reason: Some(reason),
            run_id: None,
            operation: None,
            kind: None,
            backup_name: None,
            stage: None,
            started_at: None,
            updated_at: None,
            completed_at: None,
            bytes_written: None,
            estimated_total_bytes: None,
            progress_pct: 0.0,
            size_bytes: None,
            pruned_count: 0,
            error: None,
            orphaned_temp_files,
            backup_count,
            last_completed_name: None,
            last_completed_kind: None,
            last_completed_at: None,
            last_completed_size_bytes: None,
        },
        LoadedStatus::Missing => {
            let stale = !orphaned_temp_files.is_empty();
            BackupStatusResponse {
                state: if stale {
                    BackupRunState::Stale
                } else {
                    BackupRunState::Idle
                },
                in_progress: false,
                stale,
                can_reset: stale,
                stale_reason: if stale {
                    Some(format!(
                        "Found {} orphaned backup temp file(s) with no active backup running",
                        orphaned_temp_files.len()
                    ))
                } else {
                    None
                },
                run_id: None,
                operation: None,
                kind: None,
                backup_name: None,
                stage: None,
                started_at: None,
                updated_at: None,
                completed_at: None,
                bytes_written: None,
                estimated_total_bytes: None,
                progress_pct: 0.0,
                size_bytes: None,
                pruned_count: 0,
                error: None,
                orphaned_temp_files,
                backup_count,
                last_completed_name: None,
                last_completed_kind: None,
                last_completed_at: None,
                last_completed_size_bytes: None,
            }
        }
        LoadedStatus::Valid(st) => {
            let interrupted =
                st.state == BackupRunState::Running || st.state == BackupRunState::Stale;
            let stale = interrupted || !orphaned_temp_files.is_empty();
            let effective_state = if stale {
                BackupRunState::Stale
            } else {
                st.state
            };
            let stale_reason = if interrupted {
                Some(
                    "Previous backup did not complete cleanly and is no longer running".to_string(),
                )
            } else if !orphaned_temp_files.is_empty() {
                Some(format!(
                    "Found {} orphaned backup temp file(s) with no active backup running",
                    orphaned_temp_files.len()
                ))
            } else {
                None
            };
            let progress_pct = match effective_state {
                BackupRunState::Completed => 100.0,
                _ => 0.0,
            };
            let can_reset = stale
                || matches!(
                    effective_state,
                    BackupRunState::Failed | BackupRunState::Completed
                );
            BackupStatusResponse {
                state: effective_state,
                in_progress: false,
                stale,
                can_reset,
                stale_reason,
                run_id: st.run_id,
                operation: st.operation,
                kind: st.kind,
                backup_name: st.backup_name,
                stage: st.stage,
                started_at: st.started_at,
                updated_at: st.updated_at,
                completed_at: st.completed_at,
                bytes_written: st.size_bytes,
                estimated_total_bytes: st.estimated_total_bytes,
                progress_pct,
                size_bytes: st.size_bytes,
                pruned_count: st.pruned_count,
                error: st.error,
                orphaned_temp_files,
                backup_count,
                last_completed_name: st.last_completed_name,
                last_completed_kind: st.last_completed_kind,
                last_completed_at: st.last_completed_at,
                last_completed_size_bytes: st.last_completed_size_bytes,
            }
        }
    }
}

pub async fn get_backup_status(State(state): State<AppState>) -> ApiResult<BackupStatusResponse> {
    Ok(Json(build_backup_status(&state).await))
}

pub async fn reset_backup_status(
    State(state): State<AppState>,
) -> ApiResult<ResetBackupStatusResponse> {
    let _backup_guard = state.backups.lock.try_lock().map_err(|_| {
        ApiError::conflict(
            "Cannot reset backup status while a database backup or restore is actively running",
        )
    })?;
    if state.backups.tracker.active_snapshot().is_some() {
        return Err(ApiError::conflict(
            "Cannot reset backup status while a database backup or restore is actively running",
        ));
    }

    let before = build_backup_status(&state).await;
    let previous_state = before.state;

    // Safely clean up orphaned `*.db.tmp` files while holding the exclusive backup lock.
    let mut cleaned_temp_files = Vec::new();
    let backups_dir = state.data_dir.join("backups");
    for name in list_orphaned_temp_files(&state.data_dir) {
        let p = backups_dir.join(&name);
        if std::fs::symlink_metadata(&p)
            .map(|m| m.file_type().is_file())
            .unwrap_or(false)
            && std::fs::remove_file(&p).is_ok()
        {
            cleaned_temp_files.push(name);
        }
    }

    // Preserve last completed snapshot summary only if that snapshot still exists on disk.
    let (last_name, last_kind, last_at, last_size) = match before.last_completed_name.as_deref() {
        Some(name) if backups_dir.join(name).is_file() => (
            before.last_completed_name,
            before.last_completed_kind,
            before.last_completed_at,
            before.last_completed_size_bytes,
        ),
        _ => (None, None, None, None),
    };

    let clean = PersistedBackupStatus {
        state: BackupRunState::Idle,
        last_completed_name: last_name,
        last_completed_kind: last_kind,
        last_completed_at: last_at,
        last_completed_size_bytes: last_size,
        ..PersistedBackupStatus::default()
    };
    write_persisted_status(&state.data_dir, &clean);
    drop(_backup_guard);

    let status = build_backup_status(&state).await;
    Ok(Json(ResetBackupStatusResponse {
        ok: true,
        reset: true,
        previous_state,
        cleaned_temp_files,
        status,
    }))
}

pub async fn create_backup(
    State(state): State<AppState>,
    Query(query): Query<CreateBackupQuery>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let lock_guard =
        state.backups.lock.clone().try_lock_owned().map_err(|_| {
            ApiError::conflict("A database backup or restore is already in progress")
        })?;

    let backups_dir = state.data_dir.join("backups");
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    let name = format!("helm-{stamp}-{suffix}.db");
    let dest = backups_dir.join(&name);

    let run_guard = BackupRunGuard::begin(
        &state,
        BackupOperationKind::Backup,
        BackupKind::Manual,
        name.clone(),
        "snapshotting",
        Some(dest.clone()),
    );
    let run_id = run_guard.run_id().to_string();

    if query.r#async {
        let status = build_backup_status(&state).await;
        let state_bg = state.clone();
        let dest_bg = dest.clone();
        let name_bg = name.clone();
        tokio::spawn(async move {
            let _lock = lock_guard;
            match state_bg.db.backup_to(&dest_bg).await {
                Ok(size) => {
                    run_guard.finish_ok(Some(size), 0);
                }
                Err(err) => {
                    warn!(backup = %name_bg, error = %err, "Background SQLite backup failed");
                    run_guard.finish_err(err.to_string());
                }
            }
        });
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "ok": true,
                "started": true,
                "runId": run_id,
                "name": name,
                "kind": "manual",
                "status": status,
            })),
        ));
    }

    let res = state.db.backup_to(&dest).await;
    match res {
        Ok(size) => {
            run_guard.finish_ok(Some(size), 0);
            drop(lock_guard);
            Ok((
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "name": name,
                    "kind": "manual",
                    "path": dest.to_string_lossy(),
                    "sizeBytes": size,
                    "createdAt": Utc::now().to_rfc3339(),
                })),
            ))
        }
        Err(err) => {
            run_guard.finish_err(err.to_string());
            drop(lock_guard);
            Err(err.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use helm_core::{ApiKeyScope, CreateApiKeyRequest, LiveEvent};
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use tempfile::TempDir;
    use tokio::sync::broadcast;

    use super::*;
    use crate::{auth, build_router, oidc, scanner::FolderWatchManager, BackupCoordinator};

    async fn test_server(
        with_auth: bool,
    ) -> (
        TempDir,
        AppState,
        String,
        Option<(String, String, String)>,
        tokio::task::JoinHandle<()>,
    ) {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();

        let keys = if with_auth {
            let pw_hash = auth::hash_password("BackupTestPass123!".into())
                .await
                .unwrap();
            let admin = db
                .create_initial_admin_user("backupadmin", &pw_hash)
                .await
                .unwrap()
                .expect("admin user");
            let read_k = db
                .create_api_key(
                    CreateApiKeyRequest {
                        name: "read".into(),
                        scope: ApiKeyScope::Read,
                        expires_in_days: None,
                    },
                    Some(&admin.id),
                )
                .await
                .unwrap()
                .api_key;
            let write_k = db
                .create_api_key(
                    CreateApiKeyRequest {
                        name: "write".into(),
                        scope: ApiKeyScope::Write,
                        expires_in_days: None,
                    },
                    Some(&admin.id),
                )
                .await
                .unwrap()
                .api_key;
            let admin_k = db
                .create_api_key(
                    CreateApiKeyRequest {
                        name: "admin".into(),
                        scope: ApiKeyScope::Admin,
                        expires_in_days: None,
                    },
                    Some(&admin.id),
                )
                .await
                .unwrap()
                .api_key;
            Some((read_k, write_k, admin_k))
        } else {
            None
        };

        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "test-backup-status".into(),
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
            version: "test-backup-status".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}/api/v1");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (dir, state, base, keys, handle)
    }

    #[tokio::test]
    async fn backup_status_requires_admin_scope() {
        let (_dir, _state, base, keys, handle) = test_server(true).await;
        let (read_k, write_k, admin_k) = keys.unwrap();
        let client = reqwest::Client::new();

        // Unauthenticated -> 401
        let r = client
            .get(format!("{base}/system/backups/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

        // Read & Write keys -> 403
        for k in [&read_k, &write_k] {
            let r1 = client
                .get(format!("{base}/system/backups/status"))
                .header("X-API-Key", k)
                .send()
                .await
                .unwrap();
            assert_eq!(r1.status(), StatusCode::FORBIDDEN);

            let r2 = client
                .post(format!("{base}/system/backups/reset-status"))
                .header("X-API-Key", k)
                .send()
                .await
                .unwrap();
            assert_eq!(r2.status(), StatusCode::FORBIDDEN);
        }

        // Admin key -> 200
        let ok: BackupStatusResponse = client
            .get(format!("{base}/system/backups/status"))
            .header("X-API-Key", &admin_k)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok.state, BackupRunState::Idle);
        assert!(!ok.in_progress);
        assert!(!ok.stale);

        handle.abort();
    }

    #[tokio::test]
    async fn backup_status_tracks_progress_completion_active_conflict_and_stale_reset() {
        let (_dir, state, base, _keys, handle) = test_server(false).await;
        let client = reqwest::Client::new();

        // 1. Initial idle state
        let st: BackupStatusResponse = client
            .get(format!("{base}/system/backups/status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st.state, BackupRunState::Idle);
        assert_eq!(st.backup_count, 0);

        // 2. Sync manual backup completes and records status
        let created: Value = client
            .post(format!("{base}/system/backup"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let snap1 = created["name"].as_str().unwrap().to_string();
        let st: BackupStatusResponse = client
            .get(format!("{base}/system/backups/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st.state, BackupRunState::Completed);
        assert!(!st.in_progress);
        assert!(!st.stale);
        assert_eq!(st.progress_pct, 100.0);
        assert_eq!(st.backup_name.as_deref(), Some(snap1.as_str()));
        assert_eq!(st.last_completed_name.as_deref(), Some(snap1.as_str()));
        assert_eq!(st.backup_count, 1);

        // 3. Async/background manual backup returns 202 and completes on poll
        let started_resp = client
            .post(format!("{base}/system/backup?async=true"))
            .send()
            .await
            .unwrap();
        assert_eq!(started_resp.status(), StatusCode::ACCEPTED);
        let started_json: Value = started_resp.json().await.unwrap();
        assert_eq!(started_json["started"], true);
        let snap2 = started_json["name"].as_str().unwrap().to_string();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let finished = loop {
            let poll: BackupStatusResponse = client
                .get(format!("{base}/system/backups/status"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if !poll.in_progress && poll.backup_name.as_deref() == Some(snap2.as_str()) {
                break poll;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Background backup timed out: {poll:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(finished.state, BackupRunState::Completed);
        assert_eq!(finished.progress_pct, 100.0);
        assert_eq!(finished.backup_count, 2);

        // 4. Simulate an active in-progress backup while polling & verifying safety guards
        let lock_guard = state.backups.lock.clone().try_lock_owned().unwrap();
        let active_name = "helm-active-test.db".to_string();
        let active_dest = state.data_dir.join("backups").join(&active_name);
        let unrelated = state.data_dir.join("backups/other.db.tmp");
        std::fs::write(&unrelated, b"unrelated").unwrap();
        let active_tmp = active_dest.with_extension("db.tmp");
        std::fs::write(&active_tmp, vec![0u8; 2048]).unwrap();
        let run_guard = BackupRunGuard::begin(
            &state,
            BackupOperationKind::Backup,
            BackupKind::Manual,
            active_name.clone(),
            "snapshotting",
            Some(active_dest.clone()),
        );

        // Status endpoint must NOT block on backup lock and must report live progress
        let live: BackupStatusResponse = client
            .get(format!("{base}/system/backups/status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(live.state, BackupRunState::Running);
        assert!(live.in_progress);
        assert!(!live.stale);
        assert!(!live.can_reset);
        assert_eq!(live.backup_name.as_deref(), Some(active_name.as_str()));
        assert_eq!(live.bytes_written, Some(2048));

        // Resetting while actively running MUST return 409 Conflict
        let conflict_reset = client
            .post(format!("{base}/system/backups/reset-status"))
            .send()
            .await
            .unwrap();
        assert_eq!(conflict_reset.status(), StatusCode::CONFLICT);

        // Starting another manual backup while actively running MUST return 409 Conflict
        let conflict_start = client
            .post(format!("{base}/system/backup"))
            .send()
            .await
            .unwrap();
        assert_eq!(conflict_start.status(), StatusCode::CONFLICT);

        // 5. Drop run_guard WITHOUT finish_ok/finish_err (simulated crash/interruption)
        drop(run_guard);
        drop(lock_guard);

        let stale: BackupStatusResponse = client
            .get(format!("{base}/system/backups/status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stale.state, BackupRunState::Stale);
        assert!(!stale.in_progress);
        assert!(stale.stale);
        assert!(stale.can_reset);
        assert!(stale.stale_reason.is_some());
        assert_eq!(
            stale.orphaned_temp_files,
            vec!["helm-active-test.db.tmp".to_string()]
        );

        // 6. Reset clears stale status AND orphaned temp file without deleting real backups
        let reset_res: ResetBackupStatusResponse = client
            .post(format!("{base}/system/backups/reset-status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(reset_res.ok);
        assert!(reset_res.reset);
        assert_eq!(reset_res.previous_state, BackupRunState::Stale);
        assert_eq!(
            reset_res.cleaned_temp_files,
            vec!["helm-active-test.db.tmp".to_string()]
        );
        assert!(!active_tmp.exists());
        assert_eq!(std::fs::read(unrelated).unwrap(), b"unrelated");
        assert_eq!(reset_res.status.state, BackupRunState::Idle);
        assert!(!reset_res.status.stale);
        assert_eq!(reset_res.status.backup_count, 2);
        assert_eq!(
            reset_res.status.last_completed_name.as_deref(),
            Some(snap2.as_str())
        );

        // 7. Corrupted status JSON file is detected as stale and recovered cleanly
        std::fs::write(status_file_path(&state.data_dir), b"{not valid json").unwrap();
        let corrupt: BackupStatusResponse = client
            .get(format!("{base}/system/backups/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(corrupt.state, BackupRunState::Stale);
        assert!(corrupt.stale);
        let recovered: ResetBackupStatusResponse = client
            .post(format!("{base}/system/backups/reset-status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(recovered.status.state, BackupRunState::Idle);
        assert!(!recovered.status.stale);

        handle.abort();
    }
}
