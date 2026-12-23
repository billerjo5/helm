//! Storage changes belong to durable publications, independently of job outcomes.
use super::*;
use serde::Serialize;

/// The operation on disk is independent of how the worker finalizes file status.
pub enum PublicationKind {
    Edit,
    Replacement,
    Output,
}

impl PublicationKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Replacement => "replacement",
            Self::Output => "output",
        }
    }
}

pub enum AdjustmentOutcome {
    Accepted,
    Conflict,
    UnknownLibrary,
}

/// A missing job ID means approval of an existing stage. Its producing job may
/// have expired, so use the attribution stored alongside the staged fingerprint.
pub struct Publication<'a> {
    pub kind: PublicationKind,
    pub job_id: Option<&'a str>,
    pub removed_bytes: i64,
    pub written_bytes: i64,
}

impl Publication<'_> {
    pub(super) async fn record(
        self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        file_id: &str,
        now: &str,
    ) -> Result<bool> {
        let result = sqlx::query(
            r#"INSERT INTO storage_changes
               (event_id, published_at, library_id, file_id, node_id, worker_type,
                kind, removed_bytes, written_bytes)
               SELECT COALESCE('job:' || ?1, m.staged_event_id), ?2, m.library_id, m.id,
                      CASE WHEN ?1 IS NULL THEN m.staged_node_id ELSE j.node_id END,
                      CASE WHEN ?1 IS NULL THEN m.staged_worker_type ELSE j.worker_slot END,
                      ?3, ?4, ?5
               FROM media_files m LEFT JOIN jobs j ON j.id = ?1
               WHERE m.id = ?6
               ON CONFLICT(event_id) DO NOTHING"#,
        )
        .bind(self.job_id)
        .bind(now)
        .bind(self.kind.as_str())
        .bind(self.removed_bytes)
        .bind(self.written_bytes)
        .bind(file_id)
        .execute(&mut **tx)
        .await?;
        if result.rows_affected() == 0 {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM storage_changes WHERE event_id = 'job:' || ? AND file_id = ?)",
            ).bind(self.job_id).bind(file_id).fetch_one(&mut **tx).await?;
            anyhow::ensure!(exists, "Publication has no matching file or job");
            return Ok(false);
        }
        Ok(true)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageBucket {
    pub date: String,
    pub library_id: String,
    pub node_id: Option<String>,
    pub node_name: Option<String>,
    pub kind: String,
    pub changes: i64,
    pub reclaimed_bytes: i64,
    pub growth_bytes: i64,
    pub space_saved_bytes: i64,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    pub reclaimed_bytes: i64,
    pub growth_bytes: i64,
    pub space_saved_bytes: i64,
    pub changes: i64,
    pub history: Vec<StorageBucket>,
}

pub fn storage_cutoff(range: &str) -> Option<String> {
    let days = match range {
        "7d" => 7,
        "30d" => 30,
        "90d" => 90,
        _ => return None,
    };
    Some((Utc::now() - ChronoDuration::days(days)).to_rfc3339())
}

impl Database {
    /// External changes use a separate key space. An identical retry succeeds,
    /// while reusing a key for a different change is a conflict.
    pub async fn record_storage_adjustment(
        &self,
        event_id: &str,
        library_id: &str,
        removed: i64,
        written: i64,
    ) -> Result<AdjustmentOutcome> {
        let key = format!("adjustment:{event_id}");
        let mut tx = self.pool.begin().await?;
        // Gate insertion on a live library in the same statement. A saved event
        // survives library deletion and still determines replay vs. conflict.
        sqlx::query(
            "INSERT INTO storage_changes (event_id,published_at,library_id,kind,removed_bytes,written_bytes)
             SELECT ?1, ?2, id, 'adjustment', ?4, ?5 FROM libraries WHERE id = ?3
             ON CONFLICT(event_id) DO NOTHING",
        )
        .bind(&key)
        .bind(Utc::now().to_rfc3339())
        .bind(library_id)
        .bind(removed)
        .bind(written)
        .execute(&mut *tx)
        .await?;
        let matches: Option<bool> = sqlx::query_scalar(
            "SELECT library_id = ? AND removed_bytes = ? AND written_bytes = ?
             FROM storage_changes WHERE event_id = ?",
        )
        .bind(library_id)
        .bind(removed)
        .bind(written)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match matches {
            Some(true) => AdjustmentOutcome::Accepted,
            Some(false) => AdjustmentOutcome::Conflict,
            None => AdjustmentOutcome::UnknownLibrary,
        })
    }

    pub async fn storage_report(
        &self,
        cutoff: Option<&str>,
        library_id: Option<&str>,
        node_id: Option<&str>,
        worker_type: Option<&str>,
    ) -> Result<StorageReport> {
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT substr(published_at,1,10) AS day, library_id, node_id, kind,
                    (SELECT name FROM nodes WHERE id = storage_changes.node_id) AS node_name,
                    COUNT(*) AS changes,
                    SUM(MAX(removed_bytes - written_bytes, 0)) AS reclaimed,
                    SUM(MAX(written_bytes - removed_bytes, 0)) AS growth
             FROM storage_changes WHERE 1=1",
        );
        for (clause, value) in [
            (" AND published_at >= ", cutoff),
            (" AND library_id = ", library_id),
            (" AND node_id = ", node_id),
            (" AND worker_type = ", worker_type),
        ] {
            if let Some(value) = value {
                query.push(clause).push_bind(value);
            }
        }
        query.push(
            " GROUP BY day, library_id, node_id, kind ORDER BY day, library_id, node_id, kind",
        );
        let mut report = StorageReport::default();
        for row in query.build().fetch_all(&self.pool).await? {
            let reclaimed_bytes: i64 = row.get("reclaimed");
            let growth_bytes: i64 = row.get("growth");
            let changes = row.get("changes");
            report.reclaimed_bytes += reclaimed_bytes;
            report.growth_bytes += growth_bytes;
            report.changes += changes;
            report.history.push(StorageBucket {
                date: row.get("day"),
                node_id: row.get("node_id"),
                node_name: row.get("node_name"),
                library_id: row.get("library_id"),
                kind: row.get("kind"),
                changes,
                reclaimed_bytes,
                growth_bytes,
                space_saved_bytes: reclaimed_bytes - growth_bytes,
            });
        }
        report.space_saved_bytes = report.reclaimed_bytes - report.growth_bytes;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn staged_attribution_and_signed_history_survive_restart_and_retention() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let db = Database::connect(&path).await?;
        let lib = db
            .create_library(serde_json::from_value(serde_json::json!({
                "name":"Test","sourcePaths":["/media"],"cacheDir":"/cache"
            }))?)
            .await?;
        sqlx::query(
            "INSERT INTO media_files (id,library_id,abs_path,relative_path,file_name,extension,
             size_bytes,original_size_bytes,mtime_ms,created_at,updated_at)
             VALUES ('file',?,'/media/a.mkv','a.mkv','a.mkv','mkv',50000000,50000000,1,'','')",
        )
        .bind(&lib.id)
        .execute(&db.pool)
        .await?;
        sqlx::query(
            "INSERT INTO jobs (id,file_id,library_id,file_name,job_type,engine,node_id,worker_slot,status,started_at)
             VALUES ('first','file',?,'a.mkv','transcode','ffmpeg','remote','gpu','staged','2020-01-01')"
        ).bind(&lib.id).execute(&db.pool).await?;
        db.set_file_staged(
            "file",
            "/cache/staged",
            30_000_000,
            50_000_000,
            1,
            &"a".repeat(64),
            Some("first"),
        )
        .await?;
        sqlx::query("DELETE FROM jobs").execute(&db.pool).await?;
        assert_eq!(db.analytics_summary().await?.space_saved_bytes, 0);
        // Simulate approval long after the producing job was pruned.
        db.mark_file_replaced(
            "file",
            "/media/a.mkv",
            "a.mkv",
            "a.mkv",
            "mkv",
            30_000_000,
            2,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &[],
            &[],
            None,
            None,
            None,
            Some(Publication {
                kind: PublicationKind::Replacement,
                job_id: None,
                removed_bytes: 50_000_000,
                written_bytes: 30_000_000,
            }),
        )
        .await?;
        let filtered = db
            .storage_report(None, Some(&lib.id), Some("remote"), Some("gpu"))
            .await?;
        assert_eq!(filtered.history[0].kind, "replacement");
        assert_eq!(filtered.space_saved_bytes, 20_000_000);
        assert_eq!(
            db.storage_report(None, None, Some("remote"), Some("cpu"))
                .await?
                .changes,
            0
        );
        assert_eq!(
            db.analytics_summary().await?.node_throughput[0].space_saved_bytes,
            20_000_000
        );
        sqlx::query("UPDATE storage_changes SET published_at = '2020-01-02T00:00:00+00:00'")
            .execute(&db.pool)
            .await?;

        let growth = || {
            Some(Publication {
                kind: PublicationKind::Output,
                job_id: Some("second"),
                removed_bytes: 0,
                written_bytes: 15_000_000,
            })
        };
        db.mark_file_output_written("file", "/out/a.mkv", growth())
            .await?;
        db.pool.close().await;
        let db = Database::connect(&path).await?;
        db.mark_file_output_written("file", "/out/stale.mkv", growth())
            .await?;
        assert_eq!(
            db.get_file("file").await?.unwrap().output_path.as_deref(),
            Some("/out/a.mkv")
        );
        db.delete_file("file").await?;
        let recent = db.analytics_summary_filtered("7d", Some(&lib.id)).await?;
        assert_eq!(
            (
                recent.total_files,
                recent.jobs_in_range,
                recent.space_saved_bytes
            ),
            (0, 0, -15_000_000)
        );
        assert_eq!(recent.by_library[0].space_saved_bytes, -15_000_000);
        assert_eq!(
            db.analytics_summary_filtered("all", Some("other"))
                .await?
                .space_saved_bytes,
            0
        );
        db.delete_library(&lib.id).await?;
        let all = db.analytics_summary_filtered("all", None).await?;
        assert_eq!(
            (all.reclaimed_bytes, all.growth_bytes, all.space_saved_bytes),
            (20_000_000, 15_000_000, 5_000_000)
        );
        assert_eq!(all.history_series.len(), 2);
        assert_eq!(all.history_series[0].cumulative_saved_bytes, 20_000_000);
        assert_eq!(all.history_series[1].cumulative_saved_bytes, 5_000_000);
        assert_eq!(
            db.dashboard_summary("test", 1).await?.space_saved_bytes,
            5_000_000
        );
        Ok(())
    }

    #[tokio::test]
    async fn migration_freezes_inventory_estimate_without_inventing_publications() -> Result<()> {
        let pool = SqlitePool::connect("sqlite::memory:").await?;
        let mut conn = pool.acquire().await?;
        sqlx::raw_sql(
            "CREATE TABLE media_files(library_id TEXT, original_size_bytes INTEGER,
                       size_bytes INTEGER, staged_cache_path TEXT);
                       INSERT INTO media_files VALUES ('l',100,60,NULL),('l',80,100,'/stage');",
        )
        .execute(&mut *conn)
        .await?;
        sqlx::raw_sql(include_str!("../migrations/0021_storage_changes.sql"))
            .execute(&mut *conn)
            .await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(staged_event_id) FROM media_files")
                .fetch_one(&mut *conn)
                .await?,
            1
        );
        sqlx::query("DELETE FROM media_files")
            .execute(&mut *conn)
            .await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT estimated_bytes FROM storage_legacy_estimates")
                .fetch_one(&mut *conn)
                .await?,
            20
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM storage_changes")
                .fetch_one(&mut *conn)
                .await?,
            0
        );
        Ok(())
    }
}
