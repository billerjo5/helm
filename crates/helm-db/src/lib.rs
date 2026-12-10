use std::path::Path;
use std::str::FromStr;

mod phase4;

use anyhow::{Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use helm_core::*;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

pub fn hash_secret_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn generate_secret_token(prefix: &str) -> String {
    format!(
        "{prefix}_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
}

#[derive(Debug, Clone, Default)]
pub struct FileQuery {
    pub library_id: Option<String>,
    pub status: Option<String>,
    pub health_status: Option<String>,
    pub search: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone)]
pub struct UpsertScannedFile {
    pub library_id: String,
    pub abs_path: String,
    pub relative_path: String,
    pub file_name: String,
    pub extension: String,
    pub size_bytes: i64,
    pub mtime_ms: i64,
    pub initial_status: FileStatus,
    pub initial_health_status: HealthStatus,
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub video_bit_depth: Option<i64>,
    pub hdr_format: Option<String>,
    pub audio_codecs: Vec<String>,
    pub subtitle_codecs: Vec<String>,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<i64>,
    pub probe_json: Option<serde_json::Value>,
}

impl Database {
    pub async fn connect(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create database dir {}", parent.display()))?;
        }

        let url = format!("sqlite://{}", db_path.display());
        let opts = SqliteConnectOptions::from_str(&url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(10));

        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await
            .with_context(|| format!("connect sqlite at {}", db_path.display()))?;

        sqlx::migrate!("./migrations").run(&pool).await?;

        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn backup_to(&self, dest: &Path) -> Result<u64> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let sql = format!(
            "VACUUM INTO '{}'",
            dest.to_string_lossy().replace('\'', "''")
        );
        sqlx::query(&sql).execute(&self.pool).await?;
        Ok(std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0))
    }

    pub async fn recover_stale_processing(&self) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        let r1 = sqlx::query(
            "UPDATE media_files SET status = 'queued', updated_at = ? WHERE status = 'processing'",
        )
        .bind(&now)
        .execute(&self.pool)
        .await?;

        // Restore interrupted health checks BEFORE marking running jobs failed
        let r2 = sqlx::query(
            r#"
            UPDATE media_files
            SET health_status = 'queued', updated_at = ?
            WHERE id IN (
                SELECT file_id FROM jobs WHERE status = 'running' AND job_type = 'health_check'
            ) AND health_status = 'unscanned'
            "#,
        )
        .bind(&now)
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "UPDATE jobs SET status = 'failed', finished_at = ?, error_summary = COALESCE(error_summary, 'Interrupted by server restart') WHERE status = 'running'",
        )
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(r1.rows_affected() + r2.rows_affected())
    }

    // ─── Libraries ───────────────────────────────────────────────────────────

    pub async fn list_libraries(&self) -> Result<Vec<Library>> {
        let rows = sqlx::query("SELECT * FROM libraries ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_library).collect()
    }

    pub async fn get_library(&self, id: &str) -> Result<Option<Library>> {
        let row = sqlx::query("SELECT * FROM libraries WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_library).transpose()
    }

    pub async fn create_library(&self, req: CreateLibraryRequest) -> Result<Library> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let schedule = if req.schedule.len() == 168 {
            req.schedule
        } else {
            default_schedule()
        };
        let lib = Library {
            id,
            name: req.name,
            source_paths: req.source_paths,
            cache_dir: req.cache_dir,
            output_dir: req.output_dir,
            container_filter: req.container_filter,
            exclude_patterns: req.exclude_patterns,
            folder_watch: req.folder_watch,
            scan_interval_secs: req.scan_interval_secs,
            paused: req.paused,
            staging_mode: req.staging_mode,
            schedule,
            health_check_mode: req.health_check_mode,
            transcode_profile: req.transcode_profile,
            flow_id: req.flow_id,
            created_at: now.clone(),
            updated_at: now,
        };

        sqlx::query(
            r#"
            INSERT INTO libraries (
                id, name, source_paths_json, cache_dir, output_dir,
                container_filter_json, exclude_patterns_json,
                folder_watch, scan_interval_secs, paused, staging_mode,
                schedule_json, health_check_mode, transcode_profile_json, flow_id,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&lib.id)
        .bind(&lib.name)
        .bind(serde_json::to_string(&lib.source_paths)?)
        .bind(&lib.cache_dir)
        .bind(&lib.output_dir)
        .bind(serde_json::to_string(&lib.container_filter)?)
        .bind(serde_json::to_string(&lib.exclude_patterns)?)
        .bind(if lib.folder_watch { 1i64 } else { 0i64 })
        .bind(lib.scan_interval_secs as i64)
        .bind(if lib.paused { 1i64 } else { 0i64 })
        .bind(if lib.staging_mode { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&lib.schedule)?)
        .bind(lib.health_check_mode.as_str())
        .bind(serde_json::to_string(&lib.transcode_profile)?)
        .bind(&lib.flow_id)
        .bind(&lib.created_at)
        .bind(&lib.updated_at)
        .execute(&self.pool)
        .await?;

        Ok(lib)
    }

    pub async fn update_library(&self, id: &str, req: UpdateLibraryRequest) -> Result<Option<Library>> {
        let Some(mut lib) = self.get_library(id).await? else {
            return Ok(None);
        };

        if let Some(v) = req.name { lib.name = v; }
        if let Some(v) = req.source_paths { lib.source_paths = v; }
        if let Some(v) = req.cache_dir { lib.cache_dir = v; }
        if let Some(v) = req.output_dir { lib.output_dir = v; }
        if let Some(v) = req.container_filter { lib.container_filter = v; }
        if let Some(v) = req.exclude_patterns { lib.exclude_patterns = v; }
        if let Some(v) = req.folder_watch { lib.folder_watch = v; }
        if let Some(v) = req.scan_interval_secs { lib.scan_interval_secs = v; }
        if let Some(v) = req.paused { lib.paused = v; }
        if let Some(v) = req.staging_mode { lib.staging_mode = v; }
        if let Some(v) = req.schedule {
            if v.len() == 168 {
                lib.schedule = v;
            }
        }
        if let Some(v) = req.health_check_mode { lib.health_check_mode = v; }
        if let Some(v) = req.transcode_profile { lib.transcode_profile = v; }
        if let Some(v) = req.flow_id { lib.flow_id = v; }
        lib.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE libraries SET
                name = ?, source_paths_json = ?, cache_dir = ?, output_dir = ?,
                container_filter_json = ?, exclude_patterns_json = ?,
                folder_watch = ?, scan_interval_secs = ?, paused = ?, staging_mode = ?,
                schedule_json = ?, health_check_mode = ?, transcode_profile_json = ?,
                flow_id = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&lib.name)
        .bind(serde_json::to_string(&lib.source_paths)?)
        .bind(&lib.cache_dir)
        .bind(&lib.output_dir)
        .bind(serde_json::to_string(&lib.container_filter)?)
        .bind(serde_json::to_string(&lib.exclude_patterns)?)
        .bind(if lib.folder_watch { 1i64 } else { 0i64 })
        .bind(lib.scan_interval_secs as i64)
        .bind(if lib.paused { 1i64 } else { 0i64 })
        .bind(if lib.staging_mode { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&lib.schedule)?)
        .bind(lib.health_check_mode.as_str())
        .bind(serde_json::to_string(&lib.transcode_profile)?)
        .bind(&lib.flow_id)
        .bind(&lib.updated_at)
        .bind(&lib.id)
        .execute(&self.pool)
        .await?;

        Ok(Some(lib))
    }

    pub async fn delete_library(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM libraries WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ─── Media Files ─────────────────────────────────────────────────────────

    pub async fn get_file(&self, id: &str) -> Result<Option<MediaFile>> {
        let row = sqlx::query("SELECT * FROM media_files WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_file).transpose()
    }

    pub async fn get_file_by_path(&self, abs_path: &str) -> Result<Option<MediaFile>> {
        let row = sqlx::query("SELECT * FROM media_files WHERE abs_path = ?")
            .bind(abs_path)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_file).transpose()
    }

    pub async fn upsert_scanned_file(&self, input: UpsertScannedFile) -> Result<(MediaFile, bool)> {
        let now = Utc::now().to_rfc3339();
        if let Some(existing) = self.get_file_by_path(&input.abs_path).await? {
            let probe_ok = if input.probe_json.is_some() { 1i64 } else { 0i64 };

            // Atomic SQL conditional update:
            // - Never writes stale status/health_status from an earlier read (cannot undo worker claims).
            // - Skips rows actively being processed by a worker.
            // - Only resets failed error/corrupted states when live SQLite row size/mtime changed
            //   AND the fresh probe succeeded.
            sqlx::query(
                r#"
                UPDATE media_files SET
                    relative_path = ?, file_name = ?, extension = ?,
                    size_bytes = ?, mtime_ms = ?,
                    status = CASE
                        WHEN ? = 1 AND (size_bytes != ? OR mtime_ms != ?) AND status = 'error'
                        THEN ?
                        ELSE status
                    END,
                    health_status = CASE
                        WHEN ? = 1 AND (size_bytes != ? OR mtime_ms != ?) AND health_status IN ('error', 'corrupted')
                        THEN ?
                        ELSE health_status
                    END,
                    last_error = CASE
                        WHEN ? = 1 AND (size_bytes != ? OR mtime_ms != ?) AND (status = 'error' OR health_status IN ('error', 'corrupted'))
                        THEN NULL
                        ELSE last_error
                    END,
                    container = ?, video_codec = ?, video_width = ?, video_height = ?,
                    video_bit_depth = ?, hdr_format = ?,
                    audio_codecs_json = ?, subtitle_codecs_json = ?,
                    duration_secs = ?, bitrate_bps = ?, probe_json = ?,
                    updated_at = ?
                WHERE id = ? AND status != 'processing'
                "#,
            )
            .bind(&input.relative_path)
            .bind(&input.file_name)
            .bind(&input.extension)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(probe_ok)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(input.initial_status.as_str())
            .bind(probe_ok)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(input.initial_health_status.as_str())
            .bind(probe_ok)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(&input.container)
            .bind(&input.video_codec)
            .bind(input.video_width)
            .bind(input.video_height)
            .bind(input.video_bit_depth)
            .bind(&input.hdr_format)
            .bind(serde_json::to_string(&input.audio_codecs)?)
            .bind(serde_json::to_string(&input.subtitle_codecs)?)
            .bind(input.duration_secs)
            .bind(input.bitrate_bps)
            .bind(input.probe_json.as_ref().map(|v| v.to_string()))
            .bind(&now)
            .bind(&existing.id)
            .execute(&self.pool)
            .await?;

            let updated = self
                .get_file(&existing.id)
                .await?
                .expect("file exists after update");
            return Ok((updated, false));
        }

        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO media_files (
                id, library_id, abs_path, relative_path, file_name, extension,
                size_bytes, original_size_bytes, mtime_ms,
                status, health_status,
                container, video_codec, video_width, video_height, video_bit_depth, hdr_format,
                audio_codecs_json, subtitle_codecs_json, duration_secs, bitrate_bps, probe_json,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(&input.library_id)
        .bind(&input.abs_path)
        .bind(&input.relative_path)
        .bind(&input.file_name)
        .bind(&input.extension)
        .bind(input.size_bytes)
        .bind(input.size_bytes)
        .bind(input.mtime_ms)
        .bind(input.initial_status.as_str())
        .bind(input.initial_health_status.as_str())
        .bind(&input.container)
        .bind(&input.video_codec)
        .bind(input.video_width)
        .bind(input.video_height)
        .bind(input.video_bit_depth)
        .bind(&input.hdr_format)
        .bind(serde_json::to_string(&input.audio_codecs)?)
        .bind(serde_json::to_string(&input.subtitle_codecs)?)
        .bind(input.duration_secs)
        .bind(input.bitrate_bps)
        .bind(input.probe_json.as_ref().map(|v| v.to_string()))
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let created = self.get_file(&id).await?.expect("file exists after insert");
        Ok((created, true))
    }

    pub async fn list_library_file_paths(&self, library_id: &str) -> Result<Vec<(String, String, i64, i64)>> {
        let rows = sqlx::query(
            "SELECT id, abs_path, size_bytes, mtime_ms FROM media_files WHERE library_id = ?",
        )
        .bind(library_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect())
    }

    pub async fn delete_file(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM media_files WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete_file_if_idle(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM media_files WHERE id = ? AND status != 'processing'")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn update_file_status_if_idle(
        &self,
        id: &str,
        status: FileStatus,
        last_error: Option<&str>,
    ) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE media_files SET status = ?, last_error = ?, updated_at = ? WHERE id = ? AND status != 'processing'",
        )
        .bind(status.as_str())
        .bind(last_error)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn has_processing_files_in_library(&self, library_id: &str) -> Result<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM media_files WHERE library_id = ? AND status = 'processing'",
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count > 0)
    }

    pub async fn has_other_file_using_path(&self, file_id: &str, path: &str) -> Result<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM media_files WHERE id != ? AND (abs_path = ? OR output_path = ?)",
        )
        .bind(file_id)
        .bind(path)
        .bind(path)
        .fetch_one(&self.pool)
        .await?;
        Ok(count > 0)
    }

    pub async fn clear_stale_output_links(&self, exclude_file_id: &str, old_path: &str) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE media_files SET output_path = NULL, updated_at = ? WHERE id != ? AND output_path = ?",
        )
        .bind(&now)
        .bind(exclude_file_id)
        .bind(old_path)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_files(&self, query: FileQuery) -> Result<PagedResult<MediaFile>> {
        let limit = if query.limit <= 0 { 50 } else { query.limit.min(500) };
        let offset = query.offset.max(0);

        let mut where_clauses = vec!["1=1".to_string()];
        let mut binds: Vec<String> = Vec::new();

        if let Some(lib_id) = &query.library_id {
            if !lib_id.is_empty() {
                where_clauses.push("library_id = ?".to_string());
                binds.push(lib_id.clone());
            }
        }
        if let Some(st) = &query.status {
            if !st.is_empty() && st != "all" {
                where_clauses.push("status = ?".to_string());
                binds.push(st.clone());
            }
        }
        if let Some(hs) = &query.health_status {
            if !hs.is_empty() && hs != "all" {
                where_clauses.push("health_status = ?".to_string());
                binds.push(hs.clone());
            }
        }
        if let Some(s) = &query.search {
            if !s.trim().is_empty() {
                where_clauses.push("(file_name LIKE ? OR relative_path LIKE ? OR video_codec LIKE ?)".to_string());
                let pat = format!("%{}%", s.trim());
                binds.push(pat.clone());
                binds.push(pat.clone());
                binds.push(pat);
            }
        }

        let where_sql = where_clauses.join(" AND ");
        let count_sql = format!("SELECT COUNT(*) FROM media_files WHERE {where_sql}");
        let mut count_q = sqlx::query_scalar::<_, i64>(&count_sql);
        for b in &binds {
            count_q = count_q.bind(b);
        }
        let total = count_q.fetch_one(&self.pool).await?;

        let list_sql = format!(
            "SELECT * FROM media_files WHERE {where_sql} ORDER BY updated_at DESC LIMIT ? OFFSET ?"
        );
        let mut list_q = sqlx::query(&list_sql);
        for b in &binds {
            list_q = list_q.bind(b);
        }
        list_q = list_q.bind(limit).bind(offset);

        let rows = list_q.fetch_all(&self.pool).await?;
        let items: Result<Vec<MediaFile>> = rows.iter().map(row_to_file).collect();

        Ok(PagedResult {
            items: items?,
            total,
            limit,
            offset,
        })
    }

    pub async fn update_file_status(
        &self,
        id: &str,
        status: FileStatus,
        last_error: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE media_files SET status = ?, last_error = ?, updated_at = ? WHERE id = ?")
            .bind(status.as_str())
            .bind(last_error)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_file_health(
        &self,
        id: &str,
        health_status: HealthStatus,
        last_error: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE media_files SET health_status = ?, last_error = COALESCE(?, last_error), updated_at = ? WHERE id = ?",
        )
        .bind(health_status.as_str())
        .bind(last_error)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_file_staged(
        &self,
        id: &str,
        cache_path: &str,
        staged_size: i64,
        source_size_bytes: i64,
        source_mtime_ms: i64,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE media_files SET
                status = 'staged',
                staged_cache_path = ?,
                staged_size_bytes = ?,
                staged_source_size_bytes = ?,
                staged_source_mtime_ms = ?,
                staged_quality_metrics_json = NULL,
                last_error = NULL,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(cache_path)
        .bind(staged_size)
        .bind(source_size_bytes)
        .bind(source_mtime_ms)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_file_staged_quality_metrics(
        &self,
        id: &str,
        metrics: Option<&QualityMetricsSummary>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let json = metrics.map(serde_json::to_string).transpose()?;
        sqlx::query(
            "UPDATE media_files SET staged_quality_metrics_json = ?, updated_at = ? WHERE id = ?",
        )
        .bind(json)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_file_replaced(
        &self,
        id: &str,
        new_abs_path: &str,
        new_relative_path: &str,
        new_file_name: &str,
        new_ext: &str,
        new_size: i64,
        new_mtime_ms: i64,
        container: Option<&str>,
        video_codec: Option<&str>,
        video_width: Option<i64>,
        video_height: Option<i64>,
        video_bit_depth: Option<i64>,
        hdr_format: Option<&str>,
        audio_codecs: &[String],
        subtitle_codecs: &[String],
        duration_secs: Option<f64>,
        bitrate_bps: Option<i64>,
        probe_json: Option<&serde_json::Value>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE media_files SET
                abs_path = ?, relative_path = ?, file_name = ?, extension = ?,
                size_bytes = ?, mtime_ms = ?,
                status = 'completed',
                staged_cache_path = NULL, staged_size_bytes = NULL,
                staged_source_size_bytes = NULL, staged_source_mtime_ms = NULL,
                staged_quality_metrics_json = NULL,
                output_path = NULL,
                last_error = NULL,
                container = ?, video_codec = ?, video_width = ?, video_height = ?,
                video_bit_depth = ?, hdr_format = ?,
                audio_codecs_json = ?, subtitle_codecs_json = ?,
                duration_secs = ?, bitrate_bps = ?, probe_json = ?,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(new_abs_path)
        .bind(new_relative_path)
        .bind(new_file_name)
        .bind(new_ext)
        .bind(new_size)
        .bind(new_mtime_ms)
        .bind(container)
        .bind(video_codec)
        .bind(video_width)
        .bind(video_height)
        .bind(video_bit_depth)
        .bind(hdr_format)
        .bind(serde_json::to_string(audio_codecs)?)
        .bind(serde_json::to_string(subtitle_codecs)?)
        .bind(duration_secs)
        .bind(bitrate_bps)
        .bind(probe_json.map(|v| v.to_string()))
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Mark a file completed when written to a separate `output_dir` while keeping the source
    /// file's indexed identity (`abs_path`, `size_bytes`, `mtime_ms`) intact so rescans do not
    /// delete the completed record or re-enqueue the original source.
    pub async fn mark_file_output_written(&self, id: &str, output_path: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE media_files SET
                status = 'completed',
                output_path = ?,
                staged_cache_path = NULL,
                staged_size_bytes = NULL,
                staged_source_size_bytes = NULL,
                staged_source_mtime_ms = NULL,
                staged_quality_metrics_json = NULL,
                last_error = NULL,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(output_path)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn clear_file_staged(&self, id: &str, next_status: FileStatus) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE media_files SET status = ?, staged_cache_path = NULL, staged_size_bytes = NULL, staged_source_size_bytes = NULL, staged_source_mtime_ms = NULL, staged_quality_metrics_json = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(next_status.as_str())
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn claim_next_transcode_file(
        &self,
        allowed_library_ids: &[String],
        exclude_file_ids: &[String],
    ) -> Result<Option<MediaFile>> {
        if allowed_library_ids.is_empty() {
            return Ok(None);
        }
        let lib_ph = allowed_library_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(", ");
        let excl_clause = if exclude_file_ids.is_empty() {
            String::new()
        } else {
            let ex_ph = exclude_file_ids
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            format!(" AND id NOT IN ({ex_ph})")
        };
        let sql = format!(
            "SELECT * FROM media_files WHERE status = 'queued' AND library_id IN ({lib_ph}){excl_clause} ORDER BY created_at ASC LIMIT 1"
        );
        let mut q = sqlx::query(&sql);
        for id in allowed_library_ids {
            q = q.bind(id);
        }
        for id in exclude_file_ids {
            q = q.bind(id);
        }
        let Some(row) = q.fetch_optional(&self.pool).await? else {
            return Ok(None);
        };
        let file = row_to_file(&row)?;
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE media_files SET status = 'processing', updated_at = ? WHERE id = ? AND status = 'queued'",
        )
        .bind(&now)
        .bind(&file.id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 1 {
            Ok(self.get_file(&file.id).await?)
        } else {
            Ok(None)
        }
    }

    pub async fn claim_next_health_file(
        &self,
        allowed_library_ids: &[String],
        exclude_file_ids: &[String],
    ) -> Result<Option<MediaFile>> {
        if allowed_library_ids.is_empty() {
            return Ok(None);
        }
        let lib_ph = allowed_library_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(", ");
        let excl_clause = if exclude_file_ids.is_empty() {
            String::new()
        } else {
            let ex_ph = exclude_file_ids
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            format!(" AND id NOT IN ({ex_ph})")
        };
        let sql = format!(
            "SELECT * FROM media_files WHERE health_status = 'queued' AND status != 'processing' AND library_id IN ({lib_ph}){excl_clause} ORDER BY created_at ASC LIMIT 1"
        );
        let mut q = sqlx::query(&sql);
        for id in allowed_library_ids {
            q = q.bind(id);
        }
        for id in exclude_file_ids {
            q = q.bind(id);
        }
        let Some(row) = q.fetch_optional(&self.pool).await? else {
            return Ok(None);
        };
        let file = row_to_file(&row)?;
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE media_files SET health_status = 'unscanned', updated_at = ? WHERE id = ? AND health_status = 'queued'",
        )
        .bind(&now)
        .bind(&file.id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 1 {
            Ok(self.get_file(&file.id).await?)
        } else {
            Ok(None)
        }
    }

    // ─── Jobs ────────────────────────────────────────────────────────────────

    pub async fn insert_job(&self, job: &Job) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO jobs (
                id, file_id, library_id, file_name, job_type, engine,
                node_id, worker_slot, status, priority,
                progress_pct, fps, speed, eta_secs, current_step,
                input_size_bytes, output_size_bytes, command_preview,
                started_at, finished_at, report_path, error_summary
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&job.id)
        .bind(&job.file_id)
        .bind(&job.library_id)
        .bind(&job.file_name)
        .bind(job.job_type.as_str())
        .bind(job.engine.as_str())
        .bind(&job.node_id)
        .bind(&job.worker_slot)
        .bind(job.status.as_str())
        .bind(job.priority)
        .bind(job.progress_pct)
        .bind(job.fps)
        .bind(job.speed)
        .bind(job.eta_secs)
        .bind(&job.current_step)
        .bind(job.input_size_bytes)
        .bind(job.output_size_bytes)
        .bind(&job.command_preview)
        .bind(&job.started_at)
        .bind(&job.finished_at)
        .bind(&job.report_path)
        .bind(&job.error_summary)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_job_progress(
        &self,
        job_id: &str,
        progress_pct: f64,
        fps: f64,
        speed: f64,
        eta_secs: Option<f64>,
        current_step: &str,
        command_preview: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE jobs SET
                progress_pct = ?, fps = ?, speed = ?, eta_secs = ?, current_step = ?,
                command_preview = COALESCE(?, command_preview)
            WHERE id = ?
            "#,
        )
        .bind(progress_pct)
        .bind(fps)
        .bind(speed)
        .bind(eta_secs)
        .bind(current_step)
        .bind(command_preview)
        .bind(job_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_job(
        &self,
        job_id: &str,
        status: JobStatus,
        output_size_bytes: Option<i64>,
        error_summary: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let pct = if matches!(status, JobStatus::Completed | JobStatus::Staged) {
            100.0
        } else {
            0.0
        };
        sqlx::query(
            r#"
            UPDATE jobs SET
                status = ?,
                progress_pct = CASE WHEN ? > progress_pct THEN ? ELSE progress_pct END,
                output_size_bytes = ?,
                finished_at = ?,
                error_summary = ?
            WHERE id = ?
            "#,
        )
        .bind(status.as_str())
        .bind(pct)
        .bind(pct)
        .bind(output_size_bytes)
        .bind(&now)
        .bind(error_summary)
        .bind(job_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_job_quality_metrics(
        &self,
        job_id: &str,
        metrics: &QualityMetricsSummary,
    ) -> Result<()> {
        let json = serde_json::to_string(metrics)?;
        sqlx::query("UPDATE jobs SET quality_metrics_json = ? WHERE id = ?")
            .bind(json)
            .bind(job_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_jobs(&self, limit: i64, status: Option<&str>, file_id: Option<&str>) -> Result<Vec<Job>> {
        let limit = if limit <= 0 { 100 } else { limit.min(500) };
        let mut clauses = vec!["1=1".to_string()];
        let mut binds: Vec<String> = Vec::new();

        if let Some(st) = status {
            if !st.is_empty() && st != "all" {
                clauses.push("status = ?".to_string());
                binds.push(st.to_string());
            }
        }
        if let Some(fid) = file_id {
            if !fid.is_empty() {
                clauses.push("file_id = ?".to_string());
                binds.push(fid.to_string());
            }
        }

        let sql = format!(
            "SELECT * FROM jobs WHERE {} ORDER BY started_at DESC LIMIT ?",
            clauses.join(" AND ")
        );
        let mut q = sqlx::query(&sql);
        for b in &binds {
            q = q.bind(b);
        }
        q = q.bind(limit);
        let rows = q.fetch_all(&self.pool).await?;
        Ok(rows.iter().map(row_to_job).collect())
    }

    pub async fn get_job(&self, id: &str) -> Result<Option<Job>> {
        let row = sqlx::query("SELECT * FROM jobs WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(row_to_job))
    }

    // ─── Nodes ───────────────────────────────────────────────────────────────

    pub async fn upsert_node(&self, node: &NodeRecord) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO nodes (
                id, name, is_embedded, status, os, arch, version, storage_mode,
                capabilities_json, worker_limits_json, path_mappings_json,
                allowed_library_ids_json, paused, priority, last_seen_at, metrics_json
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                os = excluded.os,
                arch = excluded.arch,
                version = excluded.version,
                capabilities_json = excluded.capabilities_json,
                last_seen_at = excluded.last_seen_at,
                metrics_json = excluded.metrics_json
            "#,
        )
        .bind(&node.id)
        .bind(&node.name)
        .bind(if node.is_embedded { 1i64 } else { 0i64 })
        .bind(&node.status)
        .bind(&node.os)
        .bind(&node.arch)
        .bind(&node.version)
        .bind(node.storage_mode.as_str())
        .bind(serde_json::to_string(&node.capabilities)?)
        .bind(serde_json::to_string(&node.worker_limits)?)
        .bind(serde_json::to_string(&node.path_mappings)?)
        .bind(serde_json::to_string(&node.allowed_library_ids)?)
        .bind(if node.paused { 1i64 } else { 0i64 })
        .bind(node.priority)
        .bind(&node.last_seen_at)
        .bind(serde_json::to_string(&node.metrics)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_nodes(&self) -> Result<Vec<NodeRecord>> {
        let rows = sqlx::query("SELECT * FROM nodes ORDER BY is_embedded DESC, priority DESC, name ASC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_node).collect()
    }

    pub async fn get_node(&self, id: &str) -> Result<Option<NodeRecord>> {
        let row = sqlx::query("SELECT * FROM nodes WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_node).transpose()
    }

    pub async fn update_node(&self, id: &str, req: UpdateNodeRequest) -> Result<Option<NodeRecord>> {
        let Some(mut node) = self.get_node(id).await? else {
            return Ok(None);
        };
        if let Some(v) = req.name { node.name = v; }
        if let Some(v) = req.worker_limits { node.worker_limits = v; }
        if let Some(v) = req.path_mappings { node.path_mappings = v; }
        if let Some(v) = req.allowed_library_ids { node.allowed_library_ids = v; }
        if let Some(v) = req.storage_mode { node.storage_mode = v; }
        if let Some(v) = req.paused { node.paused = v; }
        if let Some(v) = req.priority { node.priority = v; }

        sqlx::query(
            r#"
            UPDATE nodes SET
                name = ?, worker_limits_json = ?, path_mappings_json = ?,
                allowed_library_ids_json = ?, storage_mode = ?, paused = ?, priority = ?
            WHERE id = ?
            "#,
        )
        .bind(&node.name)
        .bind(serde_json::to_string(&node.worker_limits)?)
        .bind(serde_json::to_string(&node.path_mappings)?)
        .bind(serde_json::to_string(&node.allowed_library_ids)?)
        .bind(node.storage_mode.as_str())
        .bind(if node.paused { 1i64 } else { 0i64 })
        .bind(node.priority)
        .bind(&node.id)
        .execute(&self.pool)
        .await?;

        Ok(Some(node))
    }

    pub async fn update_node_metrics(&self, id: &str, metrics: &NodeMetrics) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE nodes SET metrics_json = ?, last_seen_at = ?, status = 'online' WHERE id = ?")
            .bind(serde_json::to_string(metrics)?)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_node_capabilities(&self, id: &str, caps: &NodeCapabilities) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE nodes SET capabilities_json = ?, last_seen_at = ? WHERE id = ?")
            .bind(serde_json::to_string(caps)?)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_node_status(&self, id: &str, status: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE nodes SET status = ?, last_seen_at = ? WHERE id = ?")
            .bind(status)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn mark_all_remote_nodes_offline(&self) -> Result<()> {
        sqlx::query("UPDATE nodes SET status = 'offline' WHERE is_embedded = 0")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_node_auth_token_hash(&self, id: &str, token_hash: &str) -> Result<()> {
        sqlx::query("UPDATE nodes SET auth_token_hash = ? WHERE id = ?")
            .bind(token_hash)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn find_node_by_token_hash(&self, token_hash: &str) -> Result<Option<NodeRecord>> {
        let row = sqlx::query("SELECT * FROM nodes WHERE auth_token_hash = ? AND is_embedded = 0")
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_node).transpose()
    }

    pub async fn delete_node(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM nodes WHERE id = ? AND is_embedded = 0")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ─── Enrollment Tokens ───────────────────────────────────────────────────

    pub async fn create_enrollment_token(
        &self,
        req: CreateEnrollmentTokenRequest,
    ) -> Result<CreateEnrollmentTokenResponse> {
        let id = Uuid::new_v4().to_string();
        let raw_token = generate_secret_token("hlm_join");
        let token_hash = hash_secret_token(&raw_token);
        let now = Utc::now();
        let created_at = now.to_rfc3339();
        let expires_at = req
            .expires_in_hours
            .filter(|h| *h > 0)
            .map(|h| (now + ChronoDuration::hours(h)).to_rfc3339());
        let label = if req.label.trim().is_empty() {
            "Remote Worker".to_string()
        } else {
            req.label.trim().to_string()
        };
        let max_uses = req.max_uses.filter(|m| *m > 0);

        sqlx::query(
            r#"
            INSERT INTO node_enrollment_tokens (id, label, token_hash, max_uses, used_count, expires_at, revoked, created_at)
            VALUES (?, ?, ?, ?, 0, ?, 0, ?)
            "#,
        )
        .bind(&id)
        .bind(&label)
        .bind(&token_hash)
        .bind(max_uses)
        .bind(&expires_at)
        .bind(&created_at)
        .execute(&self.pool)
        .await?;

        Ok(CreateEnrollmentTokenResponse {
            token: raw_token,
            record: EnrollmentTokenRecord {
                id,
                label,
                max_uses,
                used_count: 0,
                expires_at,
                revoked: false,
                created_at,
            },
        })
    }

    pub async fn list_enrollment_tokens(&self) -> Result<Vec<EnrollmentTokenRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM node_enrollment_tokens ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(row_to_enrollment_token).collect())
    }

    pub async fn revoke_enrollment_token(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("UPDATE node_enrollment_tokens SET revoked = 1 WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete_enrollment_token(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM node_enrollment_tokens WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Atomically validate and consume an enrollment token (checks revoked, expiry, and max_uses).
    pub async fn consume_enrollment_token(
        &self,
        raw_token: &str,
    ) -> Result<Option<EnrollmentTokenRecord>> {
        let token_hash = hash_secret_token(raw_token);
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            r#"
            UPDATE node_enrollment_tokens
            SET used_count = used_count + 1
            WHERE token_hash = ?
              AND revoked = 0
              AND (expires_at IS NULL OR expires_at > ?)
              AND (max_uses IS NULL OR used_count < max_uses)
            "#,
        )
        .bind(&token_hash)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() != 1 {
            return Ok(None);
        }
        let row = sqlx::query("SELECT * FROM node_enrollment_tokens WHERE token_hash = ?")
            .bind(&token_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(row_to_enrollment_token))
    }

    pub async fn renew_job_leases(&self, job_ids: &[String], lease_expires_at: &str) -> Result<()> {
        for jid in job_ids {
            sqlx::query("UPDATE jobs SET lease_expires_at = ? WHERE id = ? AND status = 'running'")
                .bind(lease_expires_at)
                .bind(jid)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    // ─── Settings ────────────────────────────────────────────────────────────

    pub async fn get_setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value_json FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some((raw,)) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    pub async fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO settings (key, value_json, updated_at) VALUES (?, ?, ?) ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(value.to_string())
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_settings(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value_json FROM settings ORDER BY key ASC")
            .fetch_all(&self.pool)
            .await?;
        let mut map = serde_json::Map::new();
        for (k, raw) in rows {
            if let Ok(v) = serde_json::from_str(&raw) {
                map.insert(k, v);
            }
        }
        Ok(map)
    }

    // ─── Flows ───────────────────────────────────────────────────────────────

    pub async fn list_flows(&self) -> Result<Vec<FlowRecord>> {
        let rows = sqlx::query("SELECT * FROM flows ORDER BY is_template ASC, updated_at DESC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_flow).collect()
    }

    pub async fn get_flow(&self, id: &str) -> Result<Option<FlowRecord>> {
        let row = sqlx::query("SELECT * FROM flows WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_flow).transpose()
    }

    pub async fn create_flow(&self, req: CreateFlowRequest) -> Result<FlowRecord> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let flow = FlowRecord {
            id,
            name: req.name,
            description: req.description,
            version: 1,
            graph: req.graph,
            is_template: req.is_template,
            created_at: now.clone(),
            updated_at: now,
        };
        sqlx::query(
            r#"
            INSERT INTO flows (id, name, description, version, graph_json, is_template, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&flow.id)
        .bind(&flow.name)
        .bind(&flow.description)
        .bind(flow.version)
        .bind(serde_json::to_string(&flow.graph)?)
        .bind(if flow.is_template { 1i64 } else { 0i64 })
        .bind(&flow.created_at)
        .bind(&flow.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(flow)
    }

    /// Atomically insert multiple flows (with pre-assigned IDs, e.g. for portable bundle imports
    /// containing nested sub-flows) inside a single SQLite transaction.
    pub async fn create_flows_transactional(
        &self,
        entries: Vec<(String, CreateFlowRequest)>,
    ) -> Result<Vec<FlowRecord>> {
        let mut tx = self.pool.begin().await?;
        let now = Utc::now().to_rfc3339();
        let mut created = Vec::with_capacity(entries.len());
        for (id, req) in entries {
            let flow = FlowRecord {
                id,
                name: req.name,
                description: req.description,
                version: 1,
                graph: req.graph,
                is_template: req.is_template,
                created_at: now.clone(),
                updated_at: now.clone(),
            };
            sqlx::query(
                r#"
                INSERT INTO flows (id, name, description, version, graph_json, is_template, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&flow.id)
            .bind(&flow.name)
            .bind(&flow.description)
            .bind(flow.version)
            .bind(serde_json::to_string(&flow.graph)?)
            .bind(if flow.is_template { 1i64 } else { 0i64 })
            .bind(&flow.created_at)
            .bind(&flow.updated_at)
            .execute(&mut *tx)
            .await?;
            created.push(flow);
        }
        tx.commit().await?;
        Ok(created)
    }

    pub async fn update_flow(&self, id: &str, req: UpdateFlowRequest) -> Result<Option<FlowRecord>> {
        let Some(mut flow) = self.get_flow(id).await? else {
            return Ok(None);
        };
        if let Some(v) = req.name {
            flow.name = v;
        }
        if let Some(v) = req.description {
            flow.description = v;
        }
        if let Some(v) = req.graph {
            flow.graph = v;
            flow.version += 1;
        }
        if let Some(v) = req.is_template {
            flow.is_template = v;
        }
        flow.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE flows SET
                name = ?, description = ?, version = ?, graph_json = ?,
                is_template = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&flow.name)
        .bind(&flow.description)
        .bind(flow.version)
        .bind(serde_json::to_string(&flow.graph)?)
        .bind(if flow.is_template { 1i64 } else { 0i64 })
        .bind(&flow.updated_at)
        .bind(&flow.id)
        .execute(&self.pool)
        .await?;
        Ok(Some(flow))
    }

    pub async fn count_libraries_using_flow(&self, flow_id: &str) -> Result<i64> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM libraries WHERE flow_id = ?")
                .bind(flow_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(count)
    }

    pub async fn delete_flow(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM flows WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ─── Automations ─────────────────────────────────────────────────────────

    pub async fn list_automations(&self) -> Result<Vec<AutomationRecord>> {
        let rows = sqlx::query("SELECT * FROM automations ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_automation).collect()
    }

    pub async fn get_automation(&self, id: &str) -> Result<Option<AutomationRecord>> {
        let row = sqlx::query("SELECT * FROM automations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_automation).transpose()
    }

    pub async fn create_automation(&self, req: CreateAutomationRequest) -> Result<AutomationRecord> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let rec = AutomationRecord {
            id,
            name: req.name,
            enabled: req.enabled,
            trigger_type: req.trigger_type,
            trigger_config: if req.trigger_config.is_null() {
                serde_json::json!({})
            } else {
                req.trigger_config
            },
            action_type: req.action_type,
            target_library_id: req.target_library_id,
            flow_id: req.flow_id,
            action_config: if req.action_config.is_null() {
                serde_json::json!({})
            } else {
                req.action_config
            },
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: now.clone(),
            updated_at: now,
        };
        sqlx::query(
            r#"
            INSERT INTO automations (
                id, name, enabled, trigger_type, trigger_config_json,
                action_type, target_library_id, flow_id, action_config_json,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&rec.id)
        .bind(&rec.name)
        .bind(if rec.enabled { 1i64 } else { 0i64 })
        .bind(&rec.trigger_type)
        .bind(rec.trigger_config.to_string())
        .bind(&rec.action_type)
        .bind(&rec.target_library_id)
        .bind(&rec.flow_id)
        .bind(rec.action_config.to_string())
        .bind(&rec.created_at)
        .bind(&rec.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(rec)
    }

    pub async fn update_automation(
        &self,
        id: &str,
        req: UpdateAutomationRequest,
    ) -> Result<Option<AutomationRecord>> {
        let Some(mut rec) = self.get_automation(id).await? else {
            return Ok(None);
        };
        if let Some(v) = req.name {
            rec.name = v;
        }
        if let Some(v) = req.enabled {
            rec.enabled = v;
        }
        if let Some(v) = req.trigger_type {
            rec.trigger_type = v;
        }
        if let Some(v) = req.trigger_config {
            rec.trigger_config = v;
        }
        if let Some(v) = req.action_type {
            rec.action_type = v;
        }
        if let Some(v) = req.target_library_id {
            rec.target_library_id = v;
        }
        if let Some(v) = req.flow_id {
            rec.flow_id = v;
        }
        if let Some(v) = req.action_config {
            rec.action_config = v;
        }
        rec.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE automations SET
                name = ?, enabled = ?, trigger_type = ?, trigger_config_json = ?,
                action_type = ?, target_library_id = ?, flow_id = ?, action_config_json = ?,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&rec.name)
        .bind(if rec.enabled { 1i64 } else { 0i64 })
        .bind(&rec.trigger_type)
        .bind(rec.trigger_config.to_string())
        .bind(&rec.action_type)
        .bind(&rec.target_library_id)
        .bind(&rec.flow_id)
        .bind(rec.action_config.to_string())
        .bind(&rec.updated_at)
        .bind(&rec.id)
        .execute(&self.pool)
        .await?;
        Ok(Some(rec))
    }

    pub async fn record_automation_run(
        &self,
        id: &str,
        status: &str,
        message: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE automations SET last_run_at = ?, last_status = ?, last_message = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(status)
        .bind(message)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_automation(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM automations WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn requeue_error_files_in_library(&self, library_id: &str) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE media_files SET status = 'queued', last_error = NULL, updated_at = ? WHERE library_id = ? AND status = 'error'",
        )
        .bind(&now)
        .bind(library_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn queue_unscanned_health_in_library(
        &self,
        library_id: &str,
        exclude_file_ids: &[String],
    ) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        let excl_clause = if exclude_file_ids.is_empty() {
            String::new()
        } else {
            let ph = exclude_file_ids
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            format!(" AND id NOT IN ({ph})")
        };
        let sql = format!(
            "UPDATE media_files SET health_status = 'queued', updated_at = ? WHERE library_id = ? AND health_status = 'unscanned' AND status != 'processing'{excl_clause}"
        );
        let mut q = sqlx::query(&sql).bind(&now).bind(library_id);
        for id in exclude_file_ids {
            q = q.bind(id);
        }
        let res = q.execute(&self.pool).await?;
        Ok(res.rows_affected())
    }

    // ─── Dashboard & Analytics ───────────────────────────────────────────────

    pub async fn dashboard_summary(&self, server_version: &str, uptime_secs: u64) -> Result<DashboardSummary> {
        let row = sqlx::query(
            r#"
            SELECT
                COUNT(*) as total_files,
                COALESCE(SUM(CASE WHEN status = 'queued' THEN 1 ELSE 0 END), 0) as queued_transcode,
                COALESCE(SUM(CASE WHEN status = 'processing' THEN 1 ELSE 0 END), 0) as processing,
                COALESCE(SUM(CASE WHEN status = 'staged' THEN 1 ELSE 0 END), 0) as staged,
                COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0) as completed,
                COALESCE(SUM(CASE WHEN status = 'skipped' THEN 1 ELSE 0 END), 0) as skipped,
                COALESCE(SUM(CASE WHEN status = 'error' THEN 1 ELSE 0 END), 0) as transcode_errors,
                COALESCE(SUM(CASE WHEN status = 'hold' THEN 1 ELSE 0 END), 0) as hold,
                COALESCE(SUM(CASE WHEN health_status = 'queued' THEN 1 ELSE 0 END), 0) as health_queued,
                COALESCE(SUM(CASE WHEN health_status = 'healthy' THEN 1 ELSE 0 END), 0) as healthy,
                COALESCE(SUM(CASE WHEN health_status IN ('corrupted', 'error') THEN 1 ELSE 0 END), 0) as health_errors,
                COALESCE(SUM(size_bytes), 0) as total_size_bytes,
                COALESCE(SUM(original_size_bytes), 0) as original_size_bytes
            FROM media_files
            "#,
        )
        .fetch_one(&self.pool)
        .await?;

        let total_size_bytes: i64 = row.get("total_size_bytes");
        let original_size_bytes: i64 = row.get("original_size_bytes");
        let space_saved_bytes = (original_size_bytes - total_size_bytes).max(0);

        let lib_row = sqlx::query(
            "SELECT COUNT(*) as total, COALESCE(SUM(CASE WHEN paused = 1 THEN 1 ELSE 0 END), 0) as paused FROM libraries",
        )
        .fetch_one(&self.pool)
        .await?;

        let online_nodes: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE status = 'online'")
                .fetch_one(&self.pool)
                .await?;

        let active_jobs = self.list_jobs(50, Some("running"), None).await?;

        Ok(DashboardSummary {
            total_files: row.get("total_files"),
            queued_transcode: row.get("queued_transcode"),
            processing: row.get("processing"),
            staged: row.get("staged"),
            completed: row.get("completed"),
            skipped: row.get("skipped"),
            transcode_errors: row.get("transcode_errors"),
            hold: row.get("hold"),
            health_queued: row.get("health_queued"),
            healthy: row.get("healthy"),
            health_errors: row.get("health_errors"),
            total_size_bytes,
            original_size_bytes,
            space_saved_bytes,
            active_jobs,
            libraries_count: lib_row.get("total"),
            paused_libraries: lib_row.get("paused"),
            online_nodes,
            server_version: server_version.to_string(),
            uptime_secs,
        })
    }

    pub async fn analytics_summary(&self) -> Result<AnalyticsSummary> {
        let by_codec = self
            .bucket_query(
                "SELECT COALESCE(NULLIF(video_codec, ''), 'unknown') as name, COUNT(*) as count, COALESCE(SUM(size_bytes), 0) as size_bytes FROM media_files GROUP BY name ORDER BY count DESC",
            )
            .await?;
        let by_container = self
            .bucket_query(
                "SELECT COALESCE(NULLIF(LOWER(extension), ''), 'unknown') as name, COUNT(*) as count, COALESCE(SUM(size_bytes), 0) as size_bytes FROM media_files GROUP BY name ORDER BY count DESC",
            )
            .await?;
        let by_resolution = self
            .bucket_query(
                r#"
                SELECT
                    CASE
                        WHEN video_height IS NULL THEN 'unknown'
                        WHEN video_height >= 2000 THEN '4K'
                        WHEN video_height >= 1000 THEN '1080p'
                        WHEN video_height >= 700 THEN '720p'
                        WHEN video_height >= 480 THEN '480p'
                        ELSE 'SD'
                    END as name,
                    COUNT(*) as count,
                    COALESCE(SUM(size_bytes), 0) as size_bytes
                FROM media_files
                GROUP BY name
                ORDER BY count DESC
                "#,
            )
            .await?;
        let by_status = self
            .bucket_query(
                "SELECT status as name, COUNT(*) as count, COALESCE(SUM(size_bytes), 0) as size_bytes FROM media_files GROUP BY status ORDER BY count DESC",
            )
            .await?;

        let totals = sqlx::query(
            "SELECT COUNT(*) as total_files, COALESCE(SUM(size_bytes), 0) as total_size_bytes, COALESCE(SUM(original_size_bytes), 0) as original_size_bytes FROM media_files",
        )
        .fetch_one(&self.pool)
        .await?;

        let total_size_bytes: i64 = totals.get("total_size_bytes");
        let original_size_bytes: i64 = totals.get("original_size_bytes");

        Ok(AnalyticsSummary {
            by_codec,
            by_container,
            by_resolution,
            by_status,
            total_files: totals.get("total_files"),
            total_size_bytes,
            space_saved_bytes: (original_size_bytes - total_size_bytes).max(0),
        })
    }

    async fn bucket_query(&self, sql: &str) -> Result<Vec<BucketCount>> {
        let rows = sqlx::query(sql).fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| BucketCount {
                name: r.get("name"),
                count: r.get("count"),
                size_bytes: r.get("size_bytes"),
            })
            .collect())
    }
}

fn row_to_library(r: &sqlx::sqlite::SqliteRow) -> Result<Library> {
    let source_paths: Vec<String> = serde_json::from_str(r.get("source_paths_json"))?;
    let container_filter: Vec<String> = serde_json::from_str(r.get("container_filter_json"))?;
    let exclude_patterns: Vec<String> = serde_json::from_str(r.get("exclude_patterns_json"))?;
    let schedule: Vec<bool> = serde_json::from_str(r.get("schedule_json"))?;
    let transcode_profile: TranscodeProfile =
        serde_json::from_str(r.get("transcode_profile_json"))?;

    Ok(Library {
        id: r.get("id"),
        name: r.get("name"),
        source_paths,
        cache_dir: r.get("cache_dir"),
        output_dir: r.get("output_dir"),
        container_filter,
        exclude_patterns,
        folder_watch: r.get::<i64, _>("folder_watch") != 0,
        scan_interval_secs: r.get::<i64, _>("scan_interval_secs").max(0) as u64,
        paused: r.get::<i64, _>("paused") != 0,
        staging_mode: r.get::<i64, _>("staging_mode") != 0,
        schedule,
        health_check_mode: HealthCheckMode::from_str_lossy(r.get("health_check_mode")),
        transcode_profile,
        flow_id: r.get("flow_id"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn row_to_file(r: &sqlx::sqlite::SqliteRow) -> Result<MediaFile> {
    let audio_codecs: Vec<String> = serde_json::from_str(r.get("audio_codecs_json")).unwrap_or_default();
    let subtitle_codecs: Vec<String> =
        serde_json::from_str(r.get("subtitle_codecs_json")).unwrap_or_default();
    let probe_raw: Option<String> = r.get("probe_json");
    let probe_json = probe_raw.and_then(|s| serde_json::from_str(&s).ok());
    let staged_quality_metrics = r
        .try_get::<Option<String>, _>("staged_quality_metrics_json")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok());

    Ok(MediaFile {
        id: r.get("id"),
        library_id: r.get("library_id"),
        abs_path: r.get("abs_path"),
        relative_path: r.get("relative_path"),
        file_name: r.get("file_name"),
        extension: r.get("extension"),
        size_bytes: r.get("size_bytes"),
        original_size_bytes: r.get("original_size_bytes"),
        mtime_ms: r.get("mtime_ms"),
        status: FileStatus::from_str_lossy(r.get("status")),
        health_status: HealthStatus::from_str_lossy(r.get("health_status")),
        container: r.get("container"),
        video_codec: r.get("video_codec"),
        video_width: r.get("video_width"),
        video_height: r.get("video_height"),
        video_bit_depth: r.get("video_bit_depth"),
        hdr_format: r.get("hdr_format"),
        audio_codecs,
        subtitle_codecs,
        duration_secs: r.get("duration_secs"),
        bitrate_bps: r.get("bitrate_bps"),
        probe_json,
        staged_cache_path: r.get("staged_cache_path"),
        staged_size_bytes: r.get("staged_size_bytes"),
        staged_source_size_bytes: r.get("staged_source_size_bytes"),
        staged_source_mtime_ms: r.get("staged_source_mtime_ms"),
        staged_quality_metrics,
        output_path: r.get("output_path"),
        last_error: r.get("last_error"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn row_to_job(r: &sqlx::sqlite::SqliteRow) -> Job {
    let quality_metrics = r
        .try_get::<Option<String>, _>("quality_metrics_json")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok());
    Job {
        id: r.get("id"),
        file_id: r.get("file_id"),
        library_id: r.get("library_id"),
        file_name: r.get("file_name"),
        job_type: JobType::from_str_lossy(r.get("job_type")),
        engine: MediaEngine::from_str_lossy(r.get("engine")),
        node_id: r.get("node_id"),
        worker_slot: r.get("worker_slot"),
        status: JobStatus::from_str_lossy(r.get("status")),
        priority: r.get("priority"),
        progress_pct: r.get("progress_pct"),
        fps: r.get("fps"),
        speed: r.get("speed"),
        eta_secs: r.get("eta_secs"),
        current_step: r.get("current_step"),
        input_size_bytes: r.get("input_size_bytes"),
        output_size_bytes: r.get("output_size_bytes"),
        command_preview: r.get("command_preview"),
        started_at: r.get("started_at"),
        finished_at: r.get("finished_at"),
        report_path: r.get("report_path"),
        error_summary: r.get("error_summary"),
        quality_metrics,
    }
}

fn row_to_node(r: &sqlx::sqlite::SqliteRow) -> Result<NodeRecord> {
    let capabilities: NodeCapabilities =
        serde_json::from_str(r.get("capabilities_json")).unwrap_or_default();
    let worker_limits: WorkerLimits =
        serde_json::from_str(r.get("worker_limits_json")).unwrap_or_default();
    let path_mappings: Vec<PathMapping> =
        serde_json::from_str(r.get("path_mappings_json")).unwrap_or_default();
    let allowed_library_ids: Vec<String> = r
        .try_get::<String, _>("allowed_library_ids_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let metrics: NodeMetrics = serde_json::from_str(r.get("metrics_json")).unwrap_or_default();

    Ok(NodeRecord {
        id: r.get("id"),
        name: r.get("name"),
        is_embedded: r.get::<i64, _>("is_embedded") != 0,
        status: r.get("status"),
        os: r.get("os"),
        arch: r.get("arch"),
        version: r.get("version"),
        storage_mode: StorageMode::from_str_lossy(r.get("storage_mode")),
        capabilities,
        worker_limits,
        path_mappings,
        allowed_library_ids,
        paused: r.get::<i64, _>("paused") != 0,
        priority: r.get("priority"),
        last_seen_at: r.get("last_seen_at"),
        metrics,
    })
}

fn row_to_enrollment_token(r: &sqlx::sqlite::SqliteRow) -> EnrollmentTokenRecord {
    EnrollmentTokenRecord {
        id: r.get("id"),
        label: r.get("label"),
        max_uses: r.get("max_uses"),
        used_count: r.get("used_count"),
        expires_at: r.get("expires_at"),
        revoked: r.get::<i64, _>("revoked") != 0,
        created_at: r.get("created_at"),
    }
}

fn row_to_flow(r: &sqlx::sqlite::SqliteRow) -> Result<FlowRecord> {
    let graph: FlowGraph = serde_json::from_str(r.get("graph_json")).unwrap_or_default();
    Ok(FlowRecord {
        id: r.get("id"),
        name: r.get("name"),
        description: r.get("description"),
        version: r.get("version"),
        graph,
        is_template: r.get::<i64, _>("is_template") != 0,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn row_to_automation(r: &sqlx::sqlite::SqliteRow) -> Result<AutomationRecord> {
    let trigger_config = serde_json::from_str(r.get("trigger_config_json"))
        .unwrap_or_else(|_| serde_json::json!({}));
    let action_config = serde_json::from_str(r.get("action_config_json"))
        .unwrap_or_else(|_| serde_json::json!({}));
    Ok(AutomationRecord {
        id: r.get("id"),
        name: r.get("name"),
        enabled: r.get::<i64, _>("enabled") != 0,
        trigger_type: r.get("trigger_type"),
        trigger_config,
        action_type: r.get("action_type"),
        target_library_id: r.get("target_library_id"),
        flow_id: r.get("flow_id"),
        action_config,
        last_run_at: r.get("last_run_at"),
        last_status: r.get("last_status"),
        last_message: r.get("last_message"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn library_file_job_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "Movies".into(),
                source_paths: vec!["/media/movies".into()],
                cache_dir: "/tmp/helm-cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: true,
                scan_interval_secs: 3600,
                paused: false,
                staging_mode: true,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
            })
            .await
            .unwrap();

        let (file, inserted) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/movies/test.mkv".into(),
                relative_path: "test.mkv".into(),
                file_name: "test.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 1_000_000,
                mtime_ms: 123456,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Queued,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec!["subrip".into()],
                duration_secs: Some(120.0),
                bitrate_bps: Some(5_000_000),
                probe_json: None,
            })
            .await
            .unwrap();
        assert!(inserted);
        assert_eq!(file.status, FileStatus::Queued);

        let claimed = db
            .claim_next_transcode_file(&[lib.id.clone()], &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, file.id);
        assert_eq!(claimed.status, FileStatus::Processing);

        // Claiming again returns None while already processing
        assert!(db
            .claim_next_transcode_file(&[lib.id.clone()], &[])
            .await
            .unwrap()
            .is_none());

        // A concurrent scan upsert must NOT overwrite 'processing' back to 'queued'
        let (after_scan, _) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/movies/test.mkv".into(),
                relative_path: "test.mkv".into(),
                file_name: "test.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 1_000_000,
                mtime_ms: 123456,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Queued,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec!["subrip".into()],
                duration_secs: Some(120.0),
                bitrate_bps: Some(5_000_000),
                probe_json: Some(serde_json::json!({"ok": true})),
            })
            .await
            .unwrap();
        assert_eq!(after_scan.status, FileStatus::Processing);

        let summary = db.dashboard_summary("0.1.0", 10).await.unwrap();
        assert_eq!(summary.total_files, 1);
        assert_eq!(summary.processing, 1);
    }

    #[tokio::test]
    async fn recovers_interrupted_health_checks_and_resets_changed_error_files() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let lib = db
            .create_library(CreateLibraryRequest {
                name: "Test".into(),
                source_paths: vec!["/media".into()],
                cache_dir: "/tmp/cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                paused: false,
                staging_mode: true,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Thorough,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
            })
            .await
            .unwrap();

        // Simulate partial copy failing probe -> inserted as error
        let (err_file, _) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/partial.mp4".into(),
                relative_path: "partial.mp4".into(),
                file_name: "partial.mp4".into(),
                extension: "mp4".into(),
                size_bytes: 100,
                mtime_ms: 1000,
                initial_status: FileStatus::Error,
                initial_health_status: HealthStatus::Error,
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
        assert_eq!(err_file.status, FileStatus::Error);
        assert_eq!(err_file.health_status, HealthStatus::Error);

        // Copy finishes -> size & mtime change and ffprobe succeeds -> statuses recover to queued
        let (recovered_file, inserted) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/partial.mp4".into(),
                relative_path: "partial.mp4".into(),
                file_name: "partial.mp4".into(),
                extension: "mp4".into(),
                size_bytes: 5000,
                mtime_ms: 2000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Queued,
                container: Some("mp4".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(60.0),
                bitrate_bps: Some(1000),
                probe_json: Some(serde_json::json!({"ok": true})),
            })
            .await
            .unwrap();
        assert!(!inserted);
        assert_eq!(recovered_file.status, FileStatus::Queued);
        assert_eq!(recovered_file.health_status, HealthStatus::Queued);

        // Claim health check and insert running health_check job, then simulate server restart
        let claimed = db
            .claim_next_health_file(&[lib.id.clone()], &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.health_status, HealthStatus::Unscanned);
        db.insert_job(&Job {
            id: Uuid::new_v4().to_string(),
            file_id: claimed.id.clone(),
            library_id: lib.id.clone(),
            file_name: claimed.file_name.clone(),
            job_type: JobType::HealthCheck,
            engine: MediaEngine::Ffmpeg,
            node_id: "embedded-local".into(),
            worker_slot: "health".into(),
            status: JobStatus::Running,
            priority: 0,
            progress_pct: 10.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: "Health check".into(),
            input_size_bytes: 5000,
            output_size_bytes: None,
            command_preview: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            report_path: None,
            error_summary: None,
            quality_metrics: None,
        })
        .await
        .unwrap();

        let count = db.recover_stale_processing().await.unwrap();
        assert_eq!(count, 1);
        let after = db.get_file(&claimed.id).await.unwrap().unwrap();
        assert_eq!(after.health_status, HealthStatus::Queued);
    }

    #[tokio::test]
    async fn enrollment_token_lifecycle_enforces_max_uses_and_revocation() {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("test.db")).await.unwrap();

        // One-time token succeeds once, fails second time
        let created = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "Win-RTX".into(),
                max_uses: Some(1),
                expires_in_hours: Some(24),
            })
            .await
            .unwrap();
        assert!(created.token.starts_with("hlm_join_"));
        assert!(db.consume_enrollment_token(&created.token).await.unwrap().is_some());
        assert!(db.consume_enrollment_token(&created.token).await.unwrap().is_none());

        // Revoked reusable token fails immediately
        let reusable = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "Lab".into(),
                max_uses: None,
                expires_in_hours: None,
            })
            .await
            .unwrap();
        assert!(db.revoke_enrollment_token(&reusable.record.id).await.unwrap());
        assert!(db.consume_enrollment_token(&reusable.token).await.unwrap().is_none());

        // Persistent node auth token lookup
        let node = NodeRecord {
            id: "node-abc".into(),
            name: "Remote-1".into(),
            is_embedded: false,
            status: "online".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            version: "0.1.0".into(),
            storage_mode: StorageMode::Relay,
            capabilities: NodeCapabilities::default(),
            worker_limits: WorkerLimits::default(),
            path_mappings: vec![],
            allowed_library_ids: vec!["lib-1".into()],
            paused: false,
            priority: 20,
            last_seen_at: Utc::now().to_rfc3339(),
            metrics: NodeMetrics::default(),
        };
        db.upsert_node(&node).await.unwrap();
        let raw_node_tok = generate_secret_token("hlm_node");
        let h = hash_secret_token(&raw_node_tok);
        db.set_node_auth_token_hash(&node.id, &h).await.unwrap();
        let found = db.find_node_by_token_hash(&h).await.unwrap().unwrap();
        assert_eq!(found.id, "node-abc");
        assert_eq!(found.allowed_library_ids, vec!["lib-1".to_string()]);
    }
}
