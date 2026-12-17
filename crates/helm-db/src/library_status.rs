use anyhow::Result;
use helm_core::HealthCheckMode;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::Database;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryStatusSummary {
    pub library_id: String,
    pub name: String,
    pub paused: bool,
    pub priority: i32,
    pub folder_watch: bool,
    pub scan_on_start: bool,
    pub staging_mode: bool,
    pub health_check_mode: HealthCheckMode,
    pub flow_id: Option<String>,
    pub total_files: i64,
    pub queued_transcode: i64,
    pub processing: i64,
    pub staged: i64,
    pub completed: i64,
    pub skipped: i64,
    pub transcode_errors: i64,
    pub hold: i64,
    pub intake_held: i64,
    pub health_unscanned: i64,
    pub health_queued: i64,
    pub healthy: i64,
    pub health_corrupted: i64,
    pub health_errors: i64,
    pub quarantined: i64,
    pub active_jobs: i64,
    pub total_size_bytes: i64,
    pub original_size_bytes: i64,
    pub space_saved_bytes: i64,
}

impl Database {
    pub async fn library_status(&self, library_id: &str) -> Result<Option<LibraryStatusSummary>> {
        let Some(lib) = self.get_library(library_id).await? else {
            return Ok(None);
        };

        let row = sqlx::query(
            r#"
            SELECT
                COUNT(*) as total_files,
                COALESCE(SUM(CASE WHEN status = 'queued' AND intake_since_ms IS NULL THEN 1 ELSE 0 END), 0) as queued_transcode,
                COALESCE(SUM(CASE WHEN status = 'processing' THEN 1 ELSE 0 END), 0) as processing,
                COALESCE(SUM(CASE WHEN status = 'staged' THEN 1 ELSE 0 END), 0) as staged,
                COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0) as completed,
                COALESCE(SUM(CASE WHEN status = 'skipped' THEN 1 ELSE 0 END), 0) as skipped,
                COALESCE(SUM(CASE WHEN status = 'error' THEN 1 ELSE 0 END), 0) as transcode_errors,
                COALESCE(SUM(CASE WHEN status = 'hold' OR intake_since_ms IS NOT NULL THEN 1 ELSE 0 END), 0) as hold,
                COALESCE(SUM(CASE WHEN intake_since_ms IS NOT NULL THEN 1 ELSE 0 END), 0) as intake_held,
                COALESCE(SUM(CASE WHEN health_status = 'unscanned' THEN 1 ELSE 0 END), 0) as health_unscanned,
                COALESCE(SUM(CASE WHEN health_status = 'queued' AND intake_since_ms IS NULL AND status != 'hold' THEN 1 ELSE 0 END), 0) as health_queued,
                COALESCE(SUM(CASE WHEN health_status = 'healthy' THEN 1 ELSE 0 END), 0) as healthy,
                COALESCE(SUM(CASE WHEN health_status = 'corrupted' THEN 1 ELSE 0 END), 0) as health_corrupted,
                COALESCE(SUM(CASE WHEN health_status IN ('corrupted', 'error') THEN 1 ELSE 0 END), 0) as health_errors,
                COALESCE(SUM(CASE WHEN quarantined_path IS NOT NULL THEN 1 ELSE 0 END), 0) as quarantined,
                COALESCE(SUM(size_bytes), 0) as total_size_bytes,
                COALESCE(SUM(original_size_bytes), 0) as original_size_bytes
            FROM media_files
            WHERE library_id = ?
            "#,
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?;

        let space_saved_bytes: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(removed_bytes - written_bytes), 0) FROM storage_changes WHERE library_id = ?",
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?;

        let active_jobs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE library_id = ? AND status = 'running'",
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?;

        Ok(Some(LibraryStatusSummary {
            library_id: lib.id,
            name: lib.name,
            paused: lib.paused,
            priority: lib.priority,
            folder_watch: lib.folder_watch,
            scan_on_start: lib.scan_on_start,
            staging_mode: lib.staging_mode,
            health_check_mode: lib.health_check_mode,
            flow_id: lib.flow_id,
            total_files: row.get("total_files"),
            queued_transcode: row.get("queued_transcode"),
            processing: row.get("processing"),
            staged: row.get("staged"),
            completed: row.get("completed"),
            skipped: row.get("skipped"),
            transcode_errors: row.get("transcode_errors"),
            hold: row.get("hold"),
            intake_held: row.get("intake_held"),
            health_unscanned: row.get("health_unscanned"),
            health_queued: row.get("health_queued"),
            healthy: row.get("healthy"),
            health_corrupted: row.get("health_corrupted"),
            health_errors: row.get("health_errors"),
            quarantined: row.get("quarantined"),
            active_jobs,
            total_size_bytes: row.get("total_size_bytes"),
            original_size_bytes: row.get("original_size_bytes"),
            space_saved_bytes,
        }))
    }
}
