//! Non-destructive library maintenance operations and statistics reset baselines.
//!
//! All maintenance operations strictly preserve media files on disk, protect
//! active/staged/quarantined records, and preserve the append-only `storage_changes` ledger.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use helm_core::*;
use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::file_selection::UNRESERVED;
use crate::{extract_track_metadata_from_probe, row_to_file, Database, UpsertScannedFile};

const STATS_BASELINES_KEY: &str = "library_stats_baselines";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMaintenanceCounts {
    pub library_id: String,
    pub affected: u64,
    pub skipped_active: u64,
    pub skipped_staged: u64,
    pub skipped_quarantined: u64,
    pub remaining: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatsResetBaseline {
    pub reset_at: String,
    #[serde(default)]
    pub excluded_job_ids: Vec<String>,
    #[serde(default)]
    pub excluded_event_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatsBaselines {
    #[serde(default)]
    pub global: Option<StatsResetBaseline>,
    #[serde(default)]
    pub by_library: BTreeMap<String, StatsResetBaseline>,
}

impl StatsBaselines {
    pub fn is_empty(&self) -> bool {
        self.global.is_none() && self.by_library.is_empty()
    }

    pub fn has_baseline_for(&self, library_id: &str) -> bool {
        self.global.is_some() || self.by_library.contains_key(library_id)
    }

    fn allows_job(&self, library_id: &str, job_id: &str, event_ts: &str) -> bool {
        if let Some(global) = &self.global {
            if !baseline_allows(global, &global.excluded_job_ids, job_id, event_ts) {
                return false;
            }
        }
        if let Some(per_lib) = self.by_library.get(library_id) {
            if !baseline_allows(per_lib, &per_lib.excluded_job_ids, job_id, event_ts) {
                return false;
            }
        }
        true
    }

    fn allows_storage_event(&self, library_id: &str, event_id: &str, published_at: &str) -> bool {
        if let Some(global) = &self.global {
            if !baseline_allows(global, &global.excluded_event_ids, event_id, published_at) {
                return false;
            }
        }
        if let Some(per_lib) = self.by_library.get(library_id) {
            if !baseline_allows(per_lib, &per_lib.excluded_event_ids, event_id, published_at) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatsResetResult {
    pub scope: String,
    pub library_id: Option<String>,
    pub reset_at: String,
    pub preserved_storage_ledger_rows: i64,
    pub preserved_files: i64,
}

pub(crate) struct BaselineAnalyticsAggregation {
    pub legacy_estimate_bytes: Option<i64>,
    pub nodes: BTreeMap<String, NodeThroughputStat>,
    pub days: BTreeMap<String, AnalyticsHistoryPoint>,
    pub attempted_savings_bytes: i64,
    pub reclaimed_bytes: i64,
    pub growth_bytes: i64,
    pub space_saved_bytes: i64,
}

fn timestamp_is_at_or_after(ts: &str, baseline_ts: &str) -> bool {
    match (
        DateTime::parse_from_rfc3339(ts),
        DateTime::parse_from_rfc3339(baseline_ts),
    ) {
        (Ok(a), Ok(b)) => a >= b,
        _ => ts >= baseline_ts,
    }
}

fn baseline_allows(
    baseline: &StatsResetBaseline,
    excluded_ids: &[String],
    id: &str,
    event_ts: &str,
) -> bool {
    if excluded_ids.iter().any(|x| x == id) {
        return false;
    }
    timestamp_is_at_or_after(event_ts, &baseline.reset_at)
}

fn push_not_in_ids(qb: &mut QueryBuilder<'_, Sqlite>, col: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    qb.push(" AND ");
    qb.push(col);
    qb.push(" NOT IN (");
    let mut sep = qb.separated(", ");
    for id in ids {
        sep.push_bind(id.clone());
    }
    qb.push(")");
}

impl Database {
    async fn count_protected_in_library(
        &self,
        library_id: &str,
        locked_file_ids: &[String],
    ) -> Result<(u64, u64, u64)> {
        // Keep counting on SQLite's side. The scheduler lock is held here, and
        // loading every row would unnecessarily delay unrelated worker claims.
        let row = sqlx::query(&format!(
            "WITH protected AS (
                SELECT CASE
                    WHEN status = 'processing' OR id IN (SELECT value FROM json_each(?)) THEN 1
                    WHEN status = 'staged' THEN 2
                    WHEN quarantined_path IS NOT NULL THEN 3
                    WHEN pending_move_json IS NOT NULL OR NOT ({UNRESERVED}) THEN 1
                END AS reason FROM media_files AS f WHERE library_id = ?
            )
            SELECT COUNT(*) FILTER (WHERE reason = 1) AS active,
                   COUNT(*) FILTER (WHERE reason = 2) AS staged,
                   COUNT(*) FILTER (WHERE reason = 3) AS quarantined FROM protected"
        ))
        .bind(serde_json::to_string(locked_file_ids)?)
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?;
        Ok((
            row.get::<i64, _>("active") as u64,
            row.get::<i64, _>("staged") as u64,
            row.get::<i64, _>("quarantined") as u64,
        ))
    }

    /// Upsert a scanned file during a fresh index rebuild.
    ///
    /// Resets prior transcode/health decisions, error messages, priority overrides, and
    /// output links for idle rows while strictly protecting active (`processing`),
    /// `staged`, and `quarantined` rows.
    ///
    /// Returns `(file, inserted, skipped_protected)`.
    pub async fn save_fresh_scan(
        &self,
        input: UpsertScannedFile,
        hold: Option<IntakeHold>,
        source_created_ms: Option<i64>,
    ) -> Result<(MediaFile, bool, bool)> {
        if let Some(existing) = self.get_file_by_path(&input.abs_path).await? {
            anyhow::ensure!(
                existing.library_id == input.library_id,
                "Path belongs to a different library"
            );
            if existing.status == FileStatus::Processing
                || existing.status == FileStatus::Staged
                || existing.quarantined_path.is_some()
            {
                return Ok((existing, false, true));
            }

            let now = Utc::now().to_rfc3339();
            let (audio_languages, max_audio_channels, has_closed_captions) =
                extract_track_metadata_from_probe(input.probe_json.as_ref());
            let audio_languages_json = serde_json::to_string(&audio_languages)?;

            let res = sqlx::query(&format!(
                r#"
                UPDATE media_files AS f SET
                    relative_path = ?, file_name = ?, extension = ?,
                    size_bytes = ?, original_size_bytes = ?, mtime_ms = ?, source_created_ms = ?,
                    status = ?, health_status = ?, last_error = NULL,
                    queue_priority = 0, output_path = NULL,
                    inode_key = NULL, content_hash = NULL, content_hash_mode = NULL,
                    intake_since_ms = ?, intake_check_ms = ?, intake_links = ?,
                    intake_changed = 0, intake_retry = 0,
                    container = ?, video_codec = ?, video_width = ?, video_height = ?,
                    video_bit_depth = ?, hdr_format = ?,
                    audio_codecs_json = ?, audio_languages_json = ?,
                    max_audio_channels = ?, has_closed_captions = ?,
                    subtitle_codecs_json = ?,
                    duration_secs = ?, bitrate_bps = ?, probe_json = ?,
                    updated_at = ?
                WHERE id = ?
                  AND status NOT IN ('processing', 'staged')
                  AND quarantined_path IS NULL AND pending_move_json IS NULL AND {UNRESERVED}
                "#
            ))
            .bind(&input.relative_path)
            .bind(&input.file_name)
            .bind(&input.extension)
            .bind(input.size_bytes)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(source_created_ms)
            .bind(input.initial_status.as_str())
            .bind(input.initial_health_status.as_str())
            .bind(hold.map(|h| h.since_ms))
            .bind(hold.map(|h| h.check_at_ms))
            .bind(hold.and_then(|h| h.hardlinks))
            .bind(&input.container)
            .bind(&input.video_codec)
            .bind(input.video_width)
            .bind(input.video_height)
            .bind(input.video_bit_depth)
            .bind(&input.hdr_format)
            .bind(serde_json::to_string(&input.audio_codecs)?)
            .bind(&audio_languages_json)
            .bind(max_audio_channels)
            .bind(if has_closed_captions { 1i64 } else { 0i64 })
            .bind(serde_json::to_string(&input.subtitle_codecs)?)
            .bind(input.duration_secs)
            .bind(input.bitrate_bps)
            .bind(input.probe_json.as_ref().map(|v| v.to_string()))
            .bind(&now)
            .bind(&existing.id)
            .execute(&self.pool)
            .await?;

            let current = self
                .get_file(&existing.id)
                .await?
                .context("File removed during fresh scan")?;
            let skipped_protected = res.rows_affected() == 0;
            return Ok((current, false, skipped_protected));
        }

        let (file, inserted) = self.save_scan(input, hold, source_created_ms).await?;
        Ok((file, inserted, false))
    }

    /// Requeue all eligible idle files in a library for transcoding across all pages.
    pub async fn requeue_library_transcode(
        &self,
        library_id: &str,
        locked_file_ids: &[String],
    ) -> Result<LibraryMaintenanceCounts> {
        let (skipped_active, skipped_staged, skipped_quarantined) = self
            .count_protected_in_library(library_id, locked_file_ids)
            .await?;
        let now = Utc::now().to_rfc3339();
        let mut qb = QueryBuilder::<Sqlite>::new(
            "UPDATE media_files AS f SET status = 'queued', last_error = NULL, updated_at = ",
        );
        qb.push_bind(&now);
        qb.push(" WHERE library_id = ");
        qb.push_bind(library_id);
        qb.push(" AND status NOT IN ('processing', 'staged') AND quarantined_path IS NULL");
        qb.push(" AND pending_move_json IS NULL AND ").push(UNRESERVED);
        push_not_in_ids(&mut qb, "id", locked_file_ids);

        let res = qb.build().execute(&self.pool).await?;
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM media_files WHERE library_id = ?")
                .bind(library_id)
                .fetch_one(&self.pool)
                .await?;

        Ok(LibraryMaintenanceCounts {
            library_id: library_id.to_string(),
            affected: res.rows_affected(),
            skipped_active,
            skipped_staged,
            skipped_quarantined,
            remaining: remaining.max(0) as u64,
        })
    }

    /// Requeue all eligible idle files in a library for health checks across all pages
    /// (including healthy, errored, corrupted, and unscanned records).
    pub async fn requeue_library_health(
        &self,
        library_id: &str,
        locked_file_ids: &[String],
    ) -> Result<LibraryMaintenanceCounts> {
        let (skipped_active, skipped_staged, skipped_quarantined) = self
            .count_protected_in_library(library_id, locked_file_ids)
            .await?;
        let now = Utc::now().to_rfc3339();
        let mut qb = QueryBuilder::<Sqlite>::new(
            "UPDATE media_files AS f SET health_status = 'queued', updated_at = ",
        );
        qb.push_bind(&now);
        qb.push(" WHERE library_id = ");
        qb.push_bind(library_id);
        qb.push(" AND status NOT IN ('processing', 'staged') AND quarantined_path IS NULL");
        qb.push(" AND pending_move_json IS NULL AND ").push(UNRESERVED);
        push_not_in_ids(&mut qb, "id", locked_file_ids);

        let res = qb.build().execute(&self.pool).await?;
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM media_files WHERE library_id = ?")
                .bind(library_id)
                .fetch_one(&self.pool)
                .await?;

        Ok(LibraryMaintenanceCounts {
            library_id: library_id.to_string(),
            affected: res.rows_affected(),
            skipped_active,
            skipped_staged,
            skipped_quarantined,
            remaining: remaining.max(0) as u64,
        })
    }

    /// Clear eligible indexed `media_files` records for a library while keeping library
    /// configuration, source files on disk, protected active/staged/quarantined rows, and
    /// the `storage_changes` ledger intact.
    pub async fn forget_library_files(
        &self,
        library_id: &str,
        locked_file_ids: &[String],
    ) -> Result<LibraryMaintenanceCounts> {
        let (skipped_active, skipped_staged, skipped_quarantined) = self
            .count_protected_in_library(library_id, locked_file_ids)
            .await?;

        let mut qb = QueryBuilder::<Sqlite>::new("DELETE FROM media_files AS f WHERE library_id = ");
        qb.push_bind(library_id);
        qb.push(" AND status NOT IN ('processing', 'staged') AND quarantined_path IS NULL");
        qb.push(" AND pending_move_json IS NULL AND ").push(UNRESERVED);
        push_not_in_ids(&mut qb, "id", locked_file_ids);

        let res = qb.build().execute(&self.pool).await?;
        let removed = res.rows_affected();
        if removed > 0 {
            let _ = self.reconcile_orphaned_automation_runs(false).await;
        }
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM media_files WHERE library_id = ?")
                .bind(library_id)
                .fetch_one(&self.pool)
                .await?;

        Ok(LibraryMaintenanceCounts {
            library_id: library_id.to_string(),
            affected: removed,
            skipped_active,
            skipped_staged,
            skipped_quarantined,
            remaining: remaining.max(0) as u64,
        })
    }

    /// Load persisted non-destructive statistics reset baselines.
    pub async fn load_stats_baselines(&self) -> Result<StatsBaselines> {
        let Some(val) = self.get_setting(STATS_BASELINES_KEY).await? else {
            return Ok(StatsBaselines::default());
        };
        Ok(serde_json::from_value(val).unwrap_or_default())
    }

    async fn save_stats_baselines(&self, baselines: &StatsBaselines) -> Result<()> {
        let val = serde_json::to_value(baselines)?;
        self.set_setting(STATS_BASELINES_KEY, &val).await
    }

    async fn capture_baseline(
        &self,
        library_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<StatsResetBaseline> {
        let reset_at = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
        // SQLite time functions round to milliseconds. Snapshot existing IDs
        // within that margin so earlier events that round to the reset instant
        // stay excluded without moving the actual cutoff for new events.
        let snapshot_since = (now - chrono::Duration::milliseconds(1))
            .to_rfc3339_opts(SecondsFormat::Nanos, true);

        let job_rows = if let Some(lid) = library_id {
            sqlx::query(
                "SELECT id, COALESCE(finished_at, started_at) AS ts
                 FROM jobs
                 WHERE library_id = ? AND status IN ('completed', 'staged', 'failed', 'cancelled')",
            )
            .bind(lid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT id, COALESCE(finished_at, started_at) AS ts
                 FROM jobs
                 WHERE status IN ('completed', 'staged', 'failed', 'cancelled')",
            )
            .fetch_all(&self.pool)
            .await?
        };
        let mut excluded_job_ids = Vec::new();
        for row in job_rows {
            let ts: String = row.get("ts");
            if timestamp_is_at_or_after(&ts, &snapshot_since) {
                excluded_job_ids.push(row.get("id"));
            }
        }

        let storage_rows = if let Some(lid) = library_id {
            sqlx::query("SELECT event_id, published_at FROM storage_changes WHERE library_id = ?")
                .bind(lid)
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query("SELECT event_id, published_at FROM storage_changes")
                .fetch_all(&self.pool)
                .await?
        };
        let mut excluded_event_ids = Vec::new();
        for row in storage_rows {
            let ts: String = row.get("published_at");
            if timestamp_is_at_or_after(&ts, &snapshot_since) {
                excluded_event_ids.push(row.get("event_id"));
            }
        }

        Ok(StatsResetBaseline {
            reset_at,
            excluded_job_ids,
            excluded_event_ids,
        })
    }

    /// Record a non-destructive statistics reset baseline for a single library.
    /// Preserves all indexed files, active/staged/quarantined jobs, neighbor libraries,
    /// and every row in the `storage_changes` ledger.
    pub async fn reset_library_stats(&self, library_id: &str) -> Result<StatsResetResult> {
        let baseline = self.capture_baseline(Some(library_id), Utc::now()).await?;
        let mut baselines = self.load_stats_baselines().await?;
        let reset_at = baseline.reset_at.clone();
        baselines
            .by_library
            .insert(library_id.to_string(), baseline);
        self.save_stats_baselines(&baselines).await?;

        let preserved_storage_ledger_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM storage_changes WHERE library_id = ?")
                .bind(library_id)
                .fetch_one(&self.pool)
                .await?;
        let preserved_files: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM media_files WHERE library_id = ?")
                .bind(library_id)
                .fetch_one(&self.pool)
                .await?;

        Ok(StatsResetResult {
            scope: "library".to_string(),
            library_id: Some(library_id.to_string()),
            reset_at,
            preserved_storage_ledger_rows,
            preserved_files,
        })
    }

    /// Record a non-destructive statistics reset baseline across all libraries.
    /// Preserves all indexed files, active/staged/quarantined jobs, and every row in
    /// the `storage_changes` ledger.
    pub async fn reset_all_library_stats(&self) -> Result<StatsResetResult> {
        let baseline = self.capture_baseline(None, Utc::now()).await?;
        let reset_at = baseline.reset_at.clone();
        let baselines = StatsBaselines {
            global: Some(baseline),
            by_library: BTreeMap::new(),
        };
        self.save_stats_baselines(&baselines).await?;

        let preserved_storage_ledger_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM storage_changes")
                .fetch_one(&self.pool)
                .await?;
        let preserved_files: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_files")
            .fetch_one(&self.pool)
            .await?;

        Ok(StatsResetResult {
            scope: "all".to_string(),
            library_id: None,
            reset_at,
            preserved_storage_ledger_rows,
            preserved_files,
        })
    }

    /// Aggregate analytics job and storage counters honoring active non-destructive
    /// statistics reset baselines without deleting any rows from `jobs` or `storage_changes`.
    pub(crate) async fn aggregate_analytics_with_baselines(
        &self,
        cutoff: Option<&str>,
        lib_filter: Option<&str>,
        baselines: &StatsBaselines,
        libraries: &mut BTreeMap<String, LibrarySavingsStat>,
    ) -> Result<BaselineAnalyticsAggregation> {
        let legacy_rows = sqlx::query(
            "SELECT library_id, estimated_bytes FROM storage_legacy_estimates
             WHERE ?1 IS NULL OR library_id = ?1",
        )
        .bind(lib_filter)
        .fetch_all(&self.pool)
        .await?;
        let mut legacy_sum = 0i64;
        let mut has_legacy = false;
        for row in legacy_rows {
            let lid: String = row.get("library_id");
            if !baselines.has_baseline_for(&lid) {
                legacy_sum += row.get::<i64, _>("estimated_bytes");
                has_legacy = true;
            }
        }
        let legacy_estimate_bytes = has_legacy.then_some(legacy_sum);

        let mut nodes = BTreeMap::new();
        let mut days = BTreeMap::new();
        let mut attempted_savings_bytes = 0i64;

        let job_rows = sqlx::query(
            "SELECT j.id, j.library_id, j.node_id, COALESCE(n.name, j.node_id) AS node_name,
                    j.job_type, j.status, j.input_size_bytes, j.output_size_bytes,
                    COALESCE(j.finished_at, j.started_at) AS ts
             FROM jobs j LEFT JOIN nodes n ON n.id = j.node_id
             WHERE j.automation_item_id IS NULL AND j.status IN ('completed', 'staged', 'failed', 'cancelled')
               AND (?1 IS NULL OR COALESCE(j.finished_at, j.started_at) >= ?1)
               AND (?2 IS NULL OR j.library_id = ?2)",
        )
        .bind(cutoff)
        .bind(lib_filter)
        .fetch_all(&self.pool)
        .await?;

        for row in job_rows {
            let job_id: String = row.get("id");
            let lid: String = row.get("library_id");
            let ts: String = row.get("ts");
            if !baselines.allows_job(&lid, &job_id, &ts) {
                continue;
            }
            let node_id: String = row.get("node_id");
            let node = nodes
                .entry(node_id.clone())
                .or_insert_with(|| NodeThroughputStat {
                    node_id,
                    node_name: row.get("node_name"),
                    ..Default::default()
                });
            let date: String = ts.chars().take(10).collect();
            let day = days
                .entry(date.clone())
                .or_insert_with(|| AnalyticsHistoryPoint {
                    date,
                    ..Default::default()
                });
            let status: String = row.get("status");
            let job_type: String = row.get("job_type");
            node.total_jobs += 1;
            match status.as_str() {
                "completed" | "staged" => {
                    node.completed_jobs += 1;
                    day.completed_jobs += 1;
                    if job_type == "transcode" {
                        if let Some(out_sz) = row.get::<Option<i64>, _>("output_size_bytes") {
                            let in_sz: i64 = row.get("input_size_bytes");
                            attempted_savings_bytes += in_sz - out_sz;
                        }
                    }
                }
                "failed" => {
                    node.failed_jobs += 1;
                    day.failed_jobs += 1;
                }
                "cancelled" => {
                    node.cancelled_jobs += 1;
                }
                _ => {}
            }
        }

        let node_names: HashMap<String, String> = sqlx::query("SELECT id, name FROM nodes")
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| (r.get("id"), r.get("name")))
            .collect();

        let storage_rows = sqlx::query(
            "SELECT event_id, published_at, library_id, node_id, removed_bytes, written_bytes
             FROM storage_changes
             WHERE (?1 IS NULL OR published_at >= ?1)
               AND (?2 IS NULL OR library_id = ?2)
             ORDER BY published_at ASC",
        )
        .bind(cutoff)
        .bind(lib_filter)
        .fetch_all(&self.pool)
        .await?;

        let mut reclaimed_bytes = 0i64;
        let mut growth_bytes = 0i64;
        for row in storage_rows {
            let event_id: String = row.get("event_id");
            let published_at: String = row.get("published_at");
            let lid: String = row.get("library_id");
            if !baselines.allows_storage_event(&lid, &event_id, &published_at) {
                continue;
            }
            let removed: i64 = row.get("removed_bytes");
            let written: i64 = row.get("written_bytes");
            let reclaimed = (removed - written).max(0);
            let growth = (written - removed).max(0);
            let net = reclaimed - growth;
            reclaimed_bytes += reclaimed;
            growth_bytes += growth;

            let date: String = published_at.chars().take(10).collect();
            days.entry(date.clone())
                .or_insert_with(|| AnalyticsHistoryPoint {
                    date,
                    ..Default::default()
                })
                .space_saved_bytes += net;

            libraries
                .entry(lid.clone())
                .or_insert_with(|| LibrarySavingsStat {
                    library_name: format!("Removed library ({lid})"),
                    library_id: lid,
                    ..Default::default()
                })
                .space_saved_bytes += net;

            if let Some(node_id) = row.get::<Option<String>, _>("node_id") {
                let name = node_names
                    .get(&node_id)
                    .cloned()
                    .unwrap_or_else(|| node_id.clone());
                nodes
                    .entry(node_id.clone())
                    .or_insert_with(|| NodeThroughputStat {
                        node_name: name,
                        node_id,
                        ..Default::default()
                    })
                    .space_saved_bytes += net;
            }
        }

        let _ = row_to_file; // keep import clean if needed
        Ok(BaselineAnalyticsAggregation {
            legacy_estimate_bytes,
            nodes,
            days,
            attempted_savings_bytes,
            reclaimed_bytes,
            growth_bytes,
            space_saved_bytes: reclaimed_bytes - growth_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Publication, PublicationKind};

    async fn setup_db() -> (tempfile::TempDir, Database) {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db"))
            .await
            .unwrap();
        (tmp, db)
    }

    async fn create_lib(db: &Database, name: &str, src: &str) -> Library {
        db.create_library(
            serde_json::from_value(serde_json::json!({
                "name": name,
                "sourcePaths": [src],
                "cacheDir": format!("{src}/.cache"),
            }))
            .unwrap(),
        )
        .await
        .unwrap()
    }

    async fn insert_file(
        db: &Database,
        id: &str,
        library_id: &str,
        path: &str,
        status: &str,
        health: &str,
        quarantined_path: Option<&str>,
    ) {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO media_files
             (id, library_id, abs_path, relative_path, file_name, extension,
              size_bytes, original_size_bytes, mtime_ms, status, health_status,
              quarantined_path, last_error, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, 'mkv', 1000, 2000, 100, ?, ?, ?, 'old err', ?, ?)",
        )
        .bind(id)
        .bind(library_id)
        .bind(path)
        .bind(path)
        .bind(id)
        .bind(status)
        .bind(health)
        .bind(quarantined_path)
        .bind(&now)
        .bind(&now)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn queue_rotation_matches_paged_preview_and_respects_priorities() -> Result<()> {
        use crate::FileQuery;
        use serde_json::json;
        let (_tmp, db) = setup_db().await;
        let mut libs = [create_lib(&db, "Movies", "/movies").await, create_lib(&db, "Shows", "/shows").await];
        libs.sort_by(|a, b| a.id.cmp(&b.id));
        let [a, b] = libs;
        for (lib, ids) in [(&a, ["a1", "a2", "a3"]), (&b, ["b1", "b2", "b3"])] {
            for id in ids {
                insert_file(&db, id, &lib.id, &format!("/media/{id}"), "queued", "queued", None).await;
            }
        }
        let eligible = [(a.id.clone(), 0, QueueOrder::FilenameAsc), (b.id.clone(), 0, QueueOrder::FilenameDesc)];
        db.set_setting("queue_order", &json!("filename_asc")).await?;
        sqlx::query("UPDATE libraries SET queue_order='filename_desc' WHERE id=?")
            .bind(&b.id).execute(&db.pool).await?;
        db.set_setting("alternate_libraries", &json!(true)).await?;
        sqlx::query("UPDATE media_files SET queue_priority=3 WHERE id='b1'").execute(&db.pool).await?;
        let preview = |offset| db.list_files(FileQuery {
            sort_by: Some("queue_order".into()), status: Some("queued".into()),
            offset, limit: 3, ..Default::default()
        });
        assert_eq!(preview(0).await?.items[0].id, "b1");
        db.set_setting("use_file_priority", &json!(false)).await?;
        assert_eq!(preview(1).await?.items.into_iter().map(|f| f.id).collect::<Vec<_>>(), ["b3", "a2", "b2"]);
        assert_eq!(db.claim_next_health_file_ordered(&eligible, &[]).await?.unwrap().id, "a1");
        assert_eq!(db.claim_next_transcode_file_ordered(&eligible, &[]).await?.unwrap().id, "a1");
        assert_eq!(preview(0).await?.items[0].id, "b3");
        for id in ["b3", "a2", "b2"] {
            assert_eq!(db.clone().claim_next_transcode_file_ordered(&eligible, &[]).await?.unwrap().id, id);
        }
        db.set_setting("use_file_priority", &json!(true)).await?;
        assert_eq!(preview(0).await?.items[0].id, "b1");
        let higher = [(a.id.clone(), 1, QueueOrder::FilenameAsc), eligible[1].clone()];
        assert_eq!(db.claim_next_transcode_file_ordered(&higher, &[]).await?.unwrap().id, "a3");
        assert!(!db.has_pending_queue(false, &[b.id.clone()], &["b1".into()]).await?);
        assert_eq!(db.claim_next_transcode_file_ordered(&eligible, &[]).await?.unwrap().id, "b1");
        Ok(())
    }

    #[tokio::test]
    async fn disjoint_workers_cannot_starve_alternating_libraries() -> Result<()> {
        let (_tmp, db) = setup_db().await;
        let mut libs = Vec::new();
        for name in ["one", "two", "three"] {
            let lib = create_lib(&db, name, &format!("/{name}")).await;
            for i in 0..2 {
                let id = format!("{name}-{i}");
                insert_file(&db, &id, &lib.id, &format!("/media/{id}"), "queued", "queued", None).await;
            }
            libs.push((lib.id, 0, QueueOrder::OldestFirst));
        }
        libs.sort();
        db.set_setting("alternate_libraries", &serde_json::json!(true)).await?;
        for i in [0, 2, 1, 2] {
            let pool = if i == 2 { &libs[2..] } else { &libs[..2] };
            let claim = db.claim_next_transcode_file_ordered(pool, &[]).await?.unwrap();
            assert_eq!(claim.library_id, libs[i].0);
        }
        Ok(())
    }

    #[tokio::test]
    async fn dispatch_and_preview_share_metadata_sort_and_null_policy() {
        use crate::FileQuery;
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Order", "/media").await;
        for (id, rank) in [("c", 3), ("a", 1), ("b", 2)] {
            insert_file(&db, id, &lib.id, &format!("/media/{id}"), "queued", "queued", None).await;
            sqlx::query("UPDATE media_files SET source_created_ms=?1, mtime_ms=?1,
                duration_secs=?1, bitrate_bps=?1, video_width=?1, video_height=100,
                audio_codecs_json=json_array(?2), video_codec=?2, extension=?2 WHERE id=?2")
                .bind(rank).bind(id).execute(&db.pool).await.unwrap();
        }
        db.update_scan_creation_times(&[("a","/media/a",1000,1,4),("b","/media/b",1000,999,9)])
            .await.unwrap();
        let times: Vec<i64> = sqlx::query_scalar("SELECT source_created_ms FROM media_files ORDER BY id")
            .fetch_all(&db.pool).await.unwrap();
        assert_eq!(times, [4,2,3]);
        db.update_scan_creation_times(&[("a","/media/a",1000,1,1)]).await.unwrap();
        for &order in QueueOrder::ALL {
            let name = order.as_str();
            assert_eq!(serde_json::json!(order), name);
            assert_eq!(QueueOrder::from_str_strict(name).unwrap(), order);
            db.set_setting("queue_order", &serde_json::json!(name)).await.unwrap();
            sqlx::query("UPDATE media_files SET status='queued'").execute(&db.pool).await.unwrap();
            let preview = db.list_files(FileQuery {
                sort_by: Some("queue_order".into()), limit: 3, ..Default::default()
            }).await.unwrap();
            let ids: Vec<_> = preview.items.into_iter().map(|f| f.id).collect();
            let expected = match order {
                QueueOrder::NoSort => ["c","a","b"],
                QueueOrder::OldestFirst | QueueOrder::NewestFirst |
                QueueOrder::LargestFirst | QueueOrder::SmallestFirst => continue,
                _ if name.ends_with("_desc") || name.ends_with("_newest") => ["c","b","a"],
                _ => ["a","b","c"],
            };
            assert_eq!(ids, expected, "{name}");
            let eligible = [(lib.id.clone(), 0, order)];
            for id in ids {
                assert_eq!(db.claim_next_transcode_file_ordered(&eligible, &[]).await.unwrap().unwrap().id, id);
            }
        }
        sqlx::query("UPDATE media_files SET status='queued',duration_secs=NULL WHERE id='a'")
            .execute(&db.pool).await.unwrap();
        sqlx::query("UPDATE media_files SET status='queued' WHERE id='b'").execute(&db.pool).await.unwrap();
        let eligible = [(lib.id.clone(), 0, QueueOrder::DurationAsc)];
        assert_eq!(db.claim_next_transcode_file_ordered(&eligible, &[]).await.unwrap().unwrap().id, "b");
    }

    #[tokio::test]
    async fn recovery_filters_keep_cancellations_separate_and_protect_holds() {
        use crate::{FileQuery, SelectionAction};
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Issues", "/media").await;
        for (id, status, health) in [
            ("failed","error","healthy"), ("cancelled","hold","healthy"),
            ("held","hold","unscanned"), ("damaged","completed","corrupted"),
            ("stopped","skipped","unscanned"), ("retry","queued","healthy"),
        ] {
            insert_file(&db, id, &lib.id, &format!("/media/{id}.mkv"), status, health, None).await;
        }
        for (id, kind) in [("cancelled","transcode"), ("stopped","health_check"), ("retry","transcode")] {
            sqlx::query("INSERT INTO jobs(id,file_id,library_id,file_name,job_type,engine,
                node_id,worker_slot,status,started_at) VALUES (?1,?1,?2,'f',?3,'ffmpeg','N','cpu','running','now')")
                .bind(id).bind(&lib.id).bind(kind).execute(&db.pool).await.unwrap();
            db.finish_job(id, JobStatus::Cancelled, None, Some("cancelled")).await.unwrap();
        }
        let filter = |status: &str| FileQuery { status: Some(status.into()), limit: 10, ..Default::default() };
        for (key, expected) in [
            ("transcode_issues", ["cancelled","failed"]),
            ("health_issues", ["damaged","stopped"]),
            ("finished", ["damaged","stopped"]),
        ] {
            let mut ids: Vec<_> = db.list_files(filter(key)).await.unwrap().items.into_iter().map(|f| f.id).collect();
            ids.sort();
            assert_eq!(ids, expected);
        }
        let preview = db.file_selection(filter("transcode_issues"), SelectionAction::Requeue, &[], None)
            .await.unwrap().unwrap();
        assert_eq!((preview.matched, preview.eligible), (2,1));
        db.update_file_status("failed", FileStatus::Queued, None).await.unwrap();
        assert!(db.file_selection(filter("transcode_issues"), SelectionAction::Requeue,
            &[], Some(&preview.preview_token)).await.unwrap().is_none());
        assert_eq!(db.get_file("cancelled").await.unwrap().unwrap().status, FileStatus::Hold);

        db.update_file_health("stopped", HealthStatus::Queued, None).await.unwrap();
        assert!(db.skip_pending_health("stopped").await.unwrap());
        db.update_file_status("cancelled", FileStatus::Queued, None).await.unwrap();
        db.update_file_status("cancelled", FileStatus::Hold, None).await.unwrap();
        assert_eq!(db.list_files(filter("health_issues")).await.unwrap().total, 1);
        assert_eq!(db.list_files(filter("transcode_issues")).await.unwrap().total, 0);

        for (kind, msg) in [("transcode", "encoder failed"), ("health_check", "decoder failed")] {
            sqlx::query("INSERT INTO jobs(id,file_id,library_id,file_name,job_type,engine,
                node_id,worker_slot,status,started_at) VALUES (?1,'failed',?2,'f',?1,'ffmpeg','N','cpu','running','now')")
                .bind(kind).bind(&lib.id).execute(&db.pool).await.unwrap();
            if kind == "transcode" {
                db.update_file_status("failed", FileStatus::Error, Some(msg)).await.unwrap();
            } else {
                db.update_file_health("failed", HealthStatus::Error, Some(msg)).await.unwrap();
            }
            db.finish_job(kind, JobStatus::Failed, None, Some(msg)).await.unwrap();
        }
        for (key, msg) in [("transcode_issues", "encoder failed"), ("health_issues", "decoder failed")] {
            let mut q = filter(key);
            q.sort_by = Some("queue_order".into());
            let page = db.list_files(q).await.unwrap();
            assert_eq!(page.items.iter().find(|f| f.id=="failed").unwrap().last_error.as_deref(), Some(msg));
        }
    }

    #[tokio::test]
    async fn maintenance_and_pruning_preserve_waiting_handoffs() {
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Reserved", "/media").await;
        insert_file(&db, "held", &lib.id, "/media/m.mkv", "queued", "healthy", None).await;
        sqlx::query("INSERT INTO flow_handoffs
            (id,file_id,library_id,flow_id,resume_node_id,working_cache_path,created_at,updated_at)
            VALUES ('h','held',?,'flow','resume','/cache/working.mkv','now','now')")
            .bind(&lib.id).execute(&db.pool).await.unwrap();
        for counts in [
            db.requeue_library_transcode(&lib.id, &[]).await.unwrap(),
            db.requeue_library_health(&lib.id, &[]).await.unwrap(),
            db.forget_library_files(&lib.id, &[]).await.unwrap(),
        ] {
            assert_eq!((counts.affected, counts.skipped_active), (0, 1));
        }
        assert!(!db.delete_file_if_idle("held", "/media/m.mkv").await.unwrap());
        assert!(db.cache_reservations().await.unwrap().0.contains("working.mkv"));
    }

    #[tokio::test]
    async fn calendar_buckets_reconcile_filtered_totals_and_partial_window_rates() {
        use crate::PerformanceQuery;
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Movies", "/media/movies").await;
        insert_file(&db, "test", &lib.id, "/media/movies/a.mkv", "completed", "healthy", None).await;
        let end = chrono::DateTime::parse_from_rfc3339("2024-03-04T12:00:00Z")
            .unwrap().with_timezone(&Utc);
        for (i, (finish, status, node, kind)) in [
            ("2024-02-29T23:59:59Z", "completed", "A", "transcode"),
            ("2024-03-01T00:00:00Z", "failed", "A", "transcode"),
            ("2024-03-03T23:59:59Z", "cancelled", "A", "transcode"),
            ("2024-03-04T00:00:00Z", "staged", "A", "transcode"),
            ("2024-03-04T12:00:00Z", "failed", "A", "transcode"),
            ("2024-03-04T01:00:00Z", "failed", "B", "transcode"),
            ("2024-03-04T02:00:00Z", "completed", "A", "health_check"),
        ].into_iter().enumerate() {
            sqlx::query("INSERT INTO jobs(id,file_id,library_id,file_name,job_type,engine,
                node_id,worker_slot,status,input_size_bytes,output_size_bytes,started_at,finished_at)
                VALUES (?,'test',?,'a.mkv',?,'ffmpeg',?,'cpu',?,100,80,?,?)")
                .bind(i.to_string()).bind(&lib.id).bind(kind).bind(node).bind(status)
                .bind(finish).bind(finish).execute(&db.pool).await.unwrap();
        }
        let mut q = PerformanceQuery {
            range: Some("7d".into()), node_id: Some("A".into()),
            library_id: Some(lib.id.clone()), job_type: Some("transcode".into()),
            ..Default::default()
        };
        for by in ["month","week","day","hour","jobType","outcome","workerSlot"] {
            q.group_by = Some(by.into());
            let report = db.performance(&q, end).await.unwrap();
            assert_eq!(report.current.jobs, 4);
            assert_eq!(report.current.input_bytes, 200);
            assert_eq!(report.current.failed, 1);
            assert_eq!(report.current.cancelled, 1);
            assert_eq!(report.groups.iter().map(|g| g.metrics.jobs).sum::<i64>(), 4);
            if by == "month" {
                assert_eq!(report.groups[0].id, "2024-02-01");
                assert_eq!(report.groups[1].metrics.jobs_per_hour, 3. / 84.);
            } else if by == "week" {
                assert_eq!(report.groups[0].id, "2024-02-26");
                assert_eq!(report.groups[1].metrics.jobs_per_hour, 1. / 12.);
            }
        }
        q.job_type = None;
        let report = db.performance(&q, end).await.unwrap();
        assert_eq!(report.current.transcode_jobs, 4);
        assert_eq!(report.current.health_check_jobs, 1);
        assert_eq!(report.current.standard_jobs, 5);
    }

    #[tokio::test]
    async fn performance_reset_distinguishes_script_jobs_in_the_same_millisecond() -> Result<()> {
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Movies", "/movies").await;
        insert_file(&db, "clip", &lib.id, "/movies/a.mkv", "completed", "healthy", None).await;
        let reset = "2025-07-01T12:00:00.123400000Z".parse::<DateTime<Utc>>()?;
        let query = crate::PerformanceQuery {
            source: Some("automation".into()),
            script: Some("recorded".into()),
            ..Default::default()
        };
        let end = reset + chrono::Duration::seconds(1);
        for (id, finish) in [
            ("before", "2025-07-01T12:00:00.123100000+00:00"),
            ("after", "2025-07-01T12:00:00.123450000+00:00"),
        ] {
            sqlx::query(
                "INSERT INTO jobs(id,file_id,library_id,file_name,job_type,engine,node_id,worker_slot,
                 status,started_at,finished_at,automation_item_id,script_launched)
                 VALUES (?,'clip',?,'a.mkv','transcode','ffmpeg','A','cpu','completed',?,?,'item',1)",
            )
            .bind(id)
            .bind(&lib.id)
            .bind(finish)
            .bind(finish)
            .execute(&db.pool)
            .await?;
            let report = db.performance(&query, end).await?;
            assert_eq!(report.current.script_jobs, 1);
            assert_eq!(report.current.last_finished.as_deref(), Some(finish));
            if id == "before" {
                let mut baselines = StatsBaselines::default();
                let baseline = db.capture_baseline(Some(&lib.id), reset).await?;
                baselines.by_library.insert(lib.id.clone(), baseline);
                db.save_stats_baselines(&baselines).await?;
                assert_eq!(db.performance(&query, end).await?.current.jobs, 0);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn performance_windows_percentiles_filters_and_reset() {
        use crate::PerformanceQuery;
        use chrono::Duration;
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Movies", "/movies").await;
        insert_file(
            &db,
            "clip",
            &lib.id,
            "/movies/a.mkv",
            "completed",
            "healthy",
            None,
        )
        .await;
        let end = DateTime::parse_from_rfc3339("2025-07-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        for (i, (ago, secs, status, node)) in [
            (60, 10, "completed", "A"),
            (30, 20, "failed", "A"),
            (15, 40, "staged", "B"),
            (1, 30, "cancelled", "B"),
            (61, 5, "completed", "A"),
            (0, 90, "failed", "C"),
            (121, 1, "completed", "C"),
            (1, 70, "running", "C"),
            (3, 80, "completed", "C"),
        ]
        .into_iter()
        .enumerate()
        {
            let ts = end - Duration::minutes(ago);
            sqlx::query("INSERT INTO jobs (id,file_id,library_id,file_name,job_type,engine,
                    node_id,worker_slot,status,input_size_bytes,output_size_bytes,started_at,finished_at,automation_item_id)
                    VALUES (?,'clip',?,'a.mkv','transcode','ffmpeg',?,'cpu',?,500,600,?,?,?)")
                    .bind(i.to_string()).bind(&lib.id).bind(node).bind(status)
                    .bind((ts-Duration::seconds(secs)).to_rfc3339()).bind(ts.to_rfc3339())
                    .bind((i==8).then_some("automation")).execute(&db.pool).await.unwrap();
        }
        let mut q = PerformanceQuery {
            range: Some("1h".into()),
            limit: Some(1),
            ..Default::default()
        };
        let report = db.performance(&q, end).await.unwrap();
        assert_eq!(report.previous.jobs, 1);
        assert_eq!(report.current.jobs, 4);
        assert_eq!(report.current.input_bytes, 1000);
        assert_eq!(report.current.grew, 2);
        assert_eq!(report.current.cancelled, 1);
        assert_eq!(report.current.standard_jobs, 4);
        assert_eq!(report.current.automation_jobs, 0);
        assert_eq!(report.current.script_jobs, 0);
        assert_eq!(report.current.mean_secs, Some(25.));
        assert_eq!(report.current.median_secs, Some(25.));
        assert_eq!(report.current.p95_secs, Some(40.));
        assert!(report.truncated);
        assert_eq!(report.groups[0].id, "A");
        q.group_by = Some("hour".into());
        q.node_id = Some("A".into());
        let report = db.performance(&q, end).await.unwrap();
        assert_eq!(report.groups[0].metrics.failure_pct, Some(50.));
        assert_eq!(report.groups[0].metrics.jobs_per_hour, 2.);
        q.node_id = None;
        q.group_by = Some("library".into());
        assert_eq!(
            db.performance(&q, end).await.unwrap().groups[0].name,
            "Movies"
        );

        // Script activity overlaps both sources. Repeated launches count once per attempt.
        for id in ["1", "4", "8", "8"] {
            db.record_script_launch(id).await.unwrap();
        }
        q.limit = None;
        q.group_by = Some("source".into());
        q.source = Some("all".into());
        let report = db.performance(&q, end).await.unwrap();
        assert_eq!(report.previous.script_jobs, 1);
        assert_eq!(report.current.jobs, 5);
        assert_eq!(report.current.standard_jobs, 4);
        assert_eq!(report.current.automation_jobs, 1);
        assert_eq!(report.current.script_jobs, 2);
        assert_eq!(report.groups[0].id, "standard");
        assert_eq!(report.groups[0].metrics.script_jobs, 1);
        assert_eq!(report.groups[1].id, "automation");
        assert_eq!(report.groups[1].metrics.script_jobs, 1);

        q.group_by = Some("script".into());
        let report = db.performance(&q, end).await.unwrap();
        assert_eq!(report.groups[0].id, "unrecorded");
        assert_eq!(report.groups[0].metrics.jobs, 3);
        assert_eq!(report.groups[1].id, "recorded");
        assert_eq!(report.groups[1].metrics.jobs, 2);

        q.group_by = Some("hour".into());
        q.script = Some("recorded".into());
        q.source = Some("automation".into());
        let report = db.performance(&q, end).await.unwrap();
        assert_eq!(report.current.jobs, 1);
        assert_eq!(report.current.input_bytes, 500);
        assert_eq!(report.previous.jobs, 0);
        assert_eq!(report.groups[0].metrics.script_jobs, 1);
        q.script = Some("unrecorded".into());
        assert_eq!(db.performance(&q, end).await.unwrap().current.jobs, 0);
        q.script = None;
        q.source = Some("all".into());
        db.reset_library_stats(&lib.id).await.unwrap();
        assert_eq!(db.performance(&q, end).await.unwrap().current.jobs, 0);
        q.limit = Some(0);
        assert!(db.performance(&q, end).await.is_err());
    }

    #[tokio::test]
    async fn requeue_transcode_and_health_span_multiple_pages_and_protect_busy_rows() {
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Movies", "/media/movies").await;

        // Create 65 idle files (>1 page of 50) in mixed statuses + 4 protected files.
        for i in 0..65 {
            let status = match i % 4 {
                0 => "completed",
                1 => "skipped",
                2 => "error",
                _ => "hold",
            };
            let health = match i % 4 {
                0 => "healthy",
                1 => "error",
                2 => "corrupted",
                _ => "unscanned",
            };
            insert_file(
                &db,
                &format!("idle-{i}"),
                &lib.id,
                &format!("/media/movies/f-{i}.mkv"),
                status,
                health,
                None,
            )
            .await;
        }
        insert_file(
            &db,
            "proc-1",
            &lib.id,
            "/media/movies/p.mkv",
            "processing",
            "healthy",
            None,
        )
        .await;
        insert_file(
            &db,
            "locked-1",
            &lib.id,
            "/media/movies/l.mkv",
            "completed",
            "healthy",
            None,
        )
        .await;
        insert_file(
            &db,
            "staged-1",
            &lib.id,
            "/media/movies/s.mkv",
            "staged",
            "healthy",
            None,
        )
        .await;
        insert_file(
            &db,
            "quar-1",
            &lib.id,
            "/media/movies/q.mkv",
            "error",
            "corrupted",
            Some("/q/q.mkv"),
        )
        .await;

        let locked = vec!["locked-1".to_string()];
        let tr = db
            .requeue_library_transcode(&lib.id, &locked)
            .await
            .unwrap();
        assert_eq!(tr.affected, 65);
        assert_eq!(tr.skipped_active, 2);
        assert_eq!(tr.skipped_staged, 1);
        assert_eq!(tr.skipped_quarantined, 1);
        assert_eq!(
            db.get_file("idle-0").await.unwrap().unwrap().status,
            FileStatus::Queued
        );
        assert_eq!(
            db.get_file("idle-64").await.unwrap().unwrap().status,
            FileStatus::Queued
        );
        assert!(db
            .get_file("idle-2")
            .await
            .unwrap()
            .unwrap()
            .last_error
            .is_none());
        assert_eq!(
            db.get_file("proc-1").await.unwrap().unwrap().status,
            FileStatus::Processing
        );
        assert_eq!(
            db.get_file("locked-1").await.unwrap().unwrap().status,
            FileStatus::Completed
        );
        assert_eq!(
            db.get_file("staged-1").await.unwrap().unwrap().status,
            FileStatus::Staged
        );
        assert_eq!(
            db.get_file("quar-1").await.unwrap().unwrap().status,
            FileStatus::Error
        );

        let hr = db.requeue_library_health(&lib.id, &locked).await.unwrap();
        assert_eq!(hr.affected, 65);
        assert_eq!(hr.skipped_active, 2);
        assert_eq!(hr.skipped_staged, 1);
        assert_eq!(hr.skipped_quarantined, 1);
        assert_eq!(
            db.get_file("idle-0").await.unwrap().unwrap().health_status,
            HealthStatus::Queued
        );
        assert_eq!(
            db.get_file("idle-1").await.unwrap().unwrap().health_status,
            HealthStatus::Queued
        );
        assert_eq!(
            db.get_file("idle-2").await.unwrap().unwrap().health_status,
            HealthStatus::Queued
        );
        assert_eq!(
            db.get_file("idle-3").await.unwrap().unwrap().health_status,
            HealthStatus::Queued
        );
        assert_eq!(
            db.get_file("staged-1")
                .await
                .unwrap()
                .unwrap()
                .health_status,
            HealthStatus::Healthy
        );
        assert_eq!(
            db.get_file("quar-1").await.unwrap().unwrap().health_status,
            HealthStatus::Corrupted
        );
    }

    #[tokio::test]
    async fn forget_files_keeps_config_protected_rows_and_storage_ledger() {
        let (_tmp, db) = setup_db().await;
        let lib = create_lib(&db, "Shows", "/media/shows").await;
        insert_file(
            &db,
            "idle-1",
            &lib.id,
            "/media/shows/a.mkv",
            "completed",
            "healthy",
            None,
        )
        .await;
        insert_file(
            &db,
            "staged-1",
            &lib.id,
            "/media/shows/b.mkv",
            "staged",
            "healthy",
            None,
        )
        .await;
        insert_file(
            &db,
            "quar-1",
            &lib.id,
            "/media/shows/c.mkv",
            "error",
            "corrupted",
            Some("/q/c.mkv"),
        )
        .await;

        db.record_storage_adjustment("evt-keep", &lib.id, 50_000, 20_000)
            .await
            .unwrap();

        let res = db.forget_library_files(&lib.id, &[]).await.unwrap();
        assert_eq!(res.affected, 1);
        assert_eq!(res.skipped_staged, 1);
        assert_eq!(res.skipped_quarantined, 1);
        assert_eq!(res.remaining, 2);

        // Library config, protected rows, and storage ledger all survive.
        assert!(db.get_library(&lib.id).await.unwrap().is_some());
        assert!(db.get_file("idle-1").await.unwrap().is_none());
        assert!(db.get_file("staged-1").await.unwrap().is_some());
        assert!(db.get_file("quar-1").await.unwrap().is_some());
        let ledger = db
            .storage_report(None, Some(&lib.id), None, None)
            .await
            .unwrap();
        assert_eq!(ledger.space_saved_bytes, 30_000);
    }

    #[tokio::test]
    async fn reset_stats_one_and_all_preserve_indexed_files_neighbor_and_storage_ledger() {
        let (_tmp, db) = setup_db().await;
        let lib_a = create_lib(&db, "LibA", "/media/a").await;
        let lib_b = create_lib(&db, "LibB", "/media/b").await;

        insert_file(
            &db,
            "fa",
            &lib_a.id,
            "/media/a/1.mkv",
            "completed",
            "healthy",
            None,
        )
        .await;
        insert_file(
            &db,
            "fb",
            &lib_b.id,
            "/media/b/1.mkv",
            "completed",
            "healthy",
            None,
        )
        .await;

        let now = Utc::now().to_rfc3339();
        for (jid, fid, lid) in [("ja", "fa", &lib_a.id), ("jb", "fb", &lib_b.id)] {
            sqlx::query(
                "INSERT INTO jobs (id, file_id, library_id, file_name, job_type, engine, node_id, worker_slot, status, input_size_bytes, output_size_bytes, started_at, finished_at)
                 VALUES (?, ?, ?, '1.mkv', 'transcode', 'ffmpeg', 'local', 'cpu', 'completed', 10000, 4000, ?, ?)",
            )
            .bind(jid)
            .bind(fid)
            .bind(lid)
            .bind(&now)
            .bind(&now)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        db.mark_file_output_written(
            "fa",
            "/out/a.mkv",
            Some(Publication {
                kind: PublicationKind::Replacement,
                job_id: Some("ja"),
                removed_bytes: 10_000,
                written_bytes: 4_000,
            }),
        )
        .await
        .unwrap();
        db.mark_file_output_written(
            "fb",
            "/out/b.mkv",
            Some(Publication {
                kind: PublicationKind::Replacement,
                job_id: Some("jb"),
                removed_bytes: 20_000,
                written_bytes: 5_000,
            }),
        )
        .await
        .unwrap();

        // Reset LibA only; LibB must be unchanged and storage ledger preserved.
        let r_a = db.reset_library_stats(&lib_a.id).await.unwrap();
        assert_eq!(r_a.preserved_files, 1);
        assert_eq!(r_a.preserved_storage_ledger_rows, 1);

        let a_stats = db
            .analytics_summary_filtered("all", Some(&lib_a.id))
            .await
            .unwrap();
        assert_eq!(a_stats.total_files, 1);
        assert_eq!(a_stats.jobs_in_range, 0);
        assert_eq!(a_stats.space_saved_bytes, 0);

        let b_stats = db
            .analytics_summary_filtered("all", Some(&lib_b.id))
            .await
            .unwrap();
        assert_eq!(b_stats.total_files, 1);
        assert_eq!(b_stats.jobs_in_range, 1);
        assert_eq!(b_stats.space_saved_bytes, 15_000);

        // Storage ledger itself still retains both publications.
        let ledger_all = db.storage_report(None, None, None, None).await.unwrap();
        assert_eq!(ledger_all.space_saved_bytes, 21_000);

        // Reset all library statistics without dropping indexed files or ledger.
        let r_all = db.reset_all_library_stats().await.unwrap();
        assert_eq!(r_all.preserved_files, 2);
        assert_eq!(r_all.preserved_storage_ledger_rows, 2);

        let all_stats = db.analytics_summary_filtered("all", None).await.unwrap();
        assert_eq!(all_stats.total_files, 2);
        assert_eq!(all_stats.jobs_in_range, 0);
        assert_eq!(all_stats.space_saved_bytes, 0);
        assert!(all_stats.history_series.is_empty());

        // Storage ledger still retains all rows.
        assert_eq!(
            db.storage_report(None, None, None, None)
                .await
                .unwrap()
                .changes,
            2
        );

        // New post-reset publication immediately counts from 0.
        db.record_storage_adjustment("post-reset", &lib_a.id, 9_000, 3_000)
            .await
            .unwrap();
        let after = db
            .analytics_summary_filtered("all", Some(&lib_a.id))
            .await
            .unwrap();
        assert_eq!(after.space_saved_bytes, 6_000);
    }
}
