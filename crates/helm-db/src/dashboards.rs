use crate::Database;
use anyhow::{ensure, Result};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashSet;

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub admin_only: bool,
    #[serde(default)]
    pub hidden_nodes: Vec<String>,
    #[serde(default)]
    pub layouts: Vec<Value>,
}

impl Workspace {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.layouts.len() <= 48 && self.hidden_nodes.len() <= 500,
            "Too many layouts or hidden nodes"
        );
        ensure!(
            serde_json::to_vec(self)?.len() <= 512 * 1024,
            "Workspace exceeds 512 KiB"
        );
        let mut ids = HashSet::new();
        for layout in &self.layouts {
            let id = layout["id"].as_str().unwrap_or("");
            ensure!(
                !id.is_empty()
                    && id.len() <= 100
                    && ids.insert(id)
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "Use unique layout IDs with letters, numbers, underscores and hyphens"
            );
            let name = layout["name"].as_str().unwrap_or("").trim();
            ensure!(
                !name.is_empty() && name.len() <= 150,
                "Provide a dashboard name up to 150 bytes"
            );
            let widgets = layout["widgets"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("Expected a widget array"))?;
            ensure!(widgets.len() <= 24, "Each layout supports up to 24 widgets");
            for w in widgets {
                ensure!(
                    w["kind"].as_str().is_some_and(|s| !s.is_empty()),
                    "Each widget needs a kind"
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum SaveWorkspace {
    Saved(Workspace),
    Conflict(Workspace),
    Forbidden,
}

fn codec_matches_target(codec: &str, target: &str) -> bool {
    let c = codec.trim().to_ascii_lowercase();
    let t = target.trim().to_ascii_lowercase();
    if c.is_empty() || t.is_empty() {
        return false;
    }
    match t.as_str() {
        "hevc" | "h265" | "h.265" | "x265" => matches!(c.as_str(), "hevc" | "h265" | "hvc1" | "hev1"),
        "av1" | "av01" => matches!(c.as_str(), "av1" | "av01"),
        "h264" | "h.264" | "avc" | "x264" => matches!(c.as_str(), "h264" | "avc" | "avc1"),
        "vp9" => matches!(c.as_str(), "vp9" | "vp09"),
        _ => c == t,
    }
}

impl Database {
    pub async fn workspace(&self) -> Result<Workspace> {
        let Some(r) = sqlx::query("SELECT * FROM dashboard_workspace WHERE id=1")
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(Workspace::default());
        };
        Ok(Workspace {
            revision: r.try_get("revision")?,
            admin_only: r.try_get("admin_only")?,
            layouts: serde_json::from_str(r.try_get("layouts_json")?)?,
            hidden_nodes: serde_json::from_str(r.try_get("hidden_nodes_json")?)?,
        })
    }

    pub async fn save_workspace(&self, mut next: Workspace, admin: bool) -> Result<SaveWorkspace> {
        next.validate()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query(
            "SELECT revision, admin_only, layouts_json, hidden_nodes_json FROM dashboard_workspace WHERE id=1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let current = match existing {
            Some(r) => Workspace {
                revision: r.try_get("revision")?,
                admin_only: r.try_get("admin_only")?,
                layouts: serde_json::from_str(r.try_get("layouts_json")?)?,
                hidden_nodes: serde_json::from_str(r.try_get("hidden_nodes_json")?)?,
            },
            None => Workspace::default(),
        };
        if !admin && (current.admin_only || next.admin_only) {
            return Ok(SaveWorkspace::Forbidden);
        }
        if next.revision != current.revision {
            return Ok(SaveWorkspace::Conflict(current));
        }
        next.revision = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT OR REPLACE INTO dashboard_workspace (id,revision,admin_only,layouts_json,hidden_nodes_json) VALUES (1,?,?,?,?)",
        )
        .bind(&next.revision)
        .bind(next.admin_only)
        .bind(serde_json::to_string(&next.layouts)?)
        .bind(serde_json::to_string(&next.hidden_nodes)?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(SaveWorkspace::Saved(next))
    }

    pub async fn sample_resources(
        &self,
        minute: i64,
        metrics: &helm_core::NodeMetrics,
        endpoints: Value,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT OR REPLACE INTO dashboard_samples
            SELECT ?,?,?,?,count(*) FILTER (WHERE worker_slot='cpu'),count(*) FILTER (WHERE worker_slot='gpu'),
                   count(*) FILTER (WHERE worker_slot='health'),count(*) FILTER (WHERE worker_slot='health_gpu'),?
            FROM jobs WHERE status='running'",
        )
        .bind(minute)
        .bind(metrics.cpu_usage_pct)
        .bind(metrics.memory_used_bytes as i64)
        .bind(metrics.process_memory_bytes as i64)
        .bind(endpoints.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM dashboard_samples WHERE minute <= ?")
            .bind(minute - 60 * 24 * 180)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn resource_history(&self, minutes: i64) -> Result<Value> {
        let minutes = minutes.clamp(1, 60 * 24 * 180);
        let now = Utc::now();
        let from = now.timestamp() / 60 - minutes + 1;
        let width = (minutes + 239) / 240;
        let rows = sqlx::query(
            "SELECT max(minute) AS t,avg(cpu),avg(ram),avg(rss),avg(transcode_cpu),avg(transcode_gpu),avg(health_cpu),avg(health_gpu)
            FROM dashboard_samples WHERE minute>=?1 GROUP BY (minute-?1)/?2 ORDER BY t",
        )
        .bind(from)
        .bind(width)
        .fetch_all(&self.pool)
        .await?;
        let history = rows
            .iter()
            .map(|r| {
                json!({
                    "time": r.get::<i64, _>(0) * 60000,
                    "cpu": r.get::<f64, _>(1),
                    "ram": r.get::<f64, _>(2),
                    "rss": r.get::<f64, _>(3),
                    "transcodeCpu": r.get::<f64, _>(4),
                    "transcodeGpu": r.get::<f64, _>(5),
                    "healthCpu": r.get::<f64, _>(6),
                    "healthGpu": r.get::<f64, _>(7),
                })
            })
            .collect::<Vec<_>>();
        let routes: String = sqlx::query_scalar(
            "SELECT json_group_array(json_object('name',name,'requests',requests,'ms',CASE WHEN requests>0 THEN round(total/requests,2) ELSE 0 END,'errors',errors)) FROM
            (SELECT j.key name, sum(COALESCE(j.value->>'$.count', 0)) requests, sum(COALESCE(j.value->>'$.ms', 0.0)) total, sum(COALESCE(j.value->>'$.errors', 0)) errors
             FROM dashboard_samples,json_each(endpoints) j WHERE minute>=? GROUP BY j.key HAVING requests>0 ORDER BY total/requests DESC LIMIT 100)",
        )
        .bind(from)
        .fetch_one(&self.pool)
        .await?;

        // Worker verdict history bucketed over the same time window.
        let since_iso = (now - Duration::minutes(minutes)).to_rfc3339();
        let bucket_secs = (width * 60).max(60);
        let verdict_rows = sqlx::query(
            "SELECT (unixepoch(COALESCE(finished_at, started_at)) / ?2) * ?2 AS bucket_ts,
                    count(*) FILTER (WHERE job_type='transcode' AND status IN ('completed','staged')) AS t_ok,
                    count(*) FILTER (WHERE job_type='transcode' AND status='failed') AS t_err,
                    count(*) FILTER (WHERE job_type='transcode' AND status='cancelled') AS t_cancel,
                    count(*) FILTER (WHERE job_type='health_check' AND status IN ('completed','staged')) AS h_ok,
                    count(*) FILTER (WHERE job_type='health_check' AND status='failed') AS h_err,
                    count(*) FILTER (WHERE job_type='health_check' AND status='cancelled') AS h_cancel
             FROM jobs
             WHERE automation_item_id IS NULL AND stats_hidden = 0
               AND status IN ('completed','staged','failed','cancelled')
               AND julianday(COALESCE(finished_at, started_at)) >= julianday(?1)
             GROUP BY 1
             ORDER BY 1",
        )
        .bind(&since_iso)
        .bind(bucket_secs)
        .fetch_all(&self.pool)
        .await?;
        let worker_verdicts = verdict_rows
            .iter()
            .map(|r| {
                json!({
                    "time": r.get::<i64, _>(0) * 1000,
                    "transcodeSucceeded": r.get::<i64, _>(1),
                    "transcodeFailed": r.get::<i64, _>(2),
                    "transcodeCancelled": r.get::<i64, _>(3),
                    "healthSucceeded": r.get::<i64, _>(4),
                    "healthFailed": r.get::<i64, _>(5),
                    "healthCancelled": r.get::<i64, _>(6),
                })
            })
            .collect::<Vec<_>>();

        Ok(json!({
            "history": history,
            "endpoints": serde_json::from_str::<Value>(&routes)?,
            "workerVerdicts": worker_verdicts,
            "bucketMinutes": width,
            "windowMinutes": minutes,
        }))
    }

    pub async fn dashboard_inventory(
        &self,
        library: Option<&str>,
        target_codec: Option<&str>,
    ) -> Result<Value> {
        let raw: String = sqlx::query_scalar(include_str!("inventory_stats.sql"))
            .bind(library)
            .fetch_one(&self.pool)
            .await?;
        let mut doc: Value = serde_json::from_str(&raw)?;
        let target = target_codec
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("hevc");

        // Compute target codec conversion progress across indexed video files.
        let codec_rows = sqlx::query(
            "SELECT video_codec, count(*) AS cnt FROM media_files
             WHERE (?1 IS NULL OR library_id = ?1) AND video_codec IS NOT NULL AND trim(video_codec) != ''
             GROUP BY video_codec",
        )
        .bind(library)
        .fetch_all(&self.pool)
        .await?;
        let mut total_video = 0i64;
        let mut matched_video = 0i64;
        for r in codec_rows {
            let codec: String = r.get("video_codec");
            let cnt: i64 = r.get("cnt");
            total_video += cnt;
            if codec_matches_target(&codec, target) {
                matched_video += cnt;
            }
        }
        let target_pct = if total_video > 0 {
            (matched_video as f64 * 100.0 / total_video as f64 * 10.0).round() / 10.0
        } else {
            0.0
        };

        // Library queue ETA estimates using rolling 7-day throughput.
        let seven_days_ago = (Utc::now() - Duration::days(7)).to_rfc3339();
        let eta_rows = sqlx::query(
            "SELECT l.id, l.name,
                    (SELECT count(*) FROM media_files f WHERE f.library_id = l.id AND f.status = 'queued') AS queued_t,
                    (SELECT count(*) FROM media_files f WHERE f.library_id = l.id AND f.status = 'processing') AS proc_t,
                    (SELECT count(*) FROM media_files f WHERE f.library_id = l.id AND f.health_status = 'queued') AS queued_h,
                    (SELECT count(*) FROM media_files f WHERE f.library_id = l.id AND f.status = 'staged') AS staged,
                    (SELECT count(*) FROM media_files f WHERE f.library_id = l.id AND f.status = 'error') AS errs,
                    (SELECT count(*) FROM jobs j WHERE j.library_id = l.id AND j.automation_item_id IS NULL AND j.stats_hidden = 0
                        AND j.job_type = 'transcode' AND j.status IN ('completed','staged')
                        AND julianday(COALESCE(j.finished_at, j.started_at)) >= julianday(?2)) AS completed_7d,
                    (SELECT avg(CASE WHEN julianday(j.finished_at) >= julianday(j.started_at)
                        THEN (julianday(j.finished_at) - julianday(j.started_at)) * 86400.0 END)
                     FROM jobs j WHERE j.library_id = l.id AND j.automation_item_id IS NULL AND j.stats_hidden = 0
                        AND j.job_type = 'transcode' AND j.status IN ('completed','staged')
                        AND julianday(COALESCE(j.finished_at, j.started_at)) >= julianday(?2)) AS avg_secs
             FROM libraries l
             WHERE ?1 IS NULL OR l.id = ?1
             ORDER BY l.priority DESC, l.name ASC",
        )
        .bind(library)
        .bind(&seven_days_ago)
        .fetch_all(&self.pool)
        .await?;
        let mut library_etas = Vec::with_capacity(eta_rows.len());
        let mut total_backlog = 0i64;
        let mut total_completed_7d = 0i64;
        let mut total_eta_secs: Option<i64> = None;
        for r in eta_rows {
            let queued_t: i64 = r.get("queued_t");
            let proc_t: i64 = r.get("proc_t");
            let backlog = queued_t + proc_t;
            let completed_7d: i64 = r.get("completed_7d");
            let avg_secs: Option<f64> = r.get("avg_secs");
            total_backlog += backlog;
            total_completed_7d += completed_7d;
            let jobs_per_hour = completed_7d as f64 / (7.0 * 24.0);
            let (status, est_secs) = if backlog == 0 {
                ("idle", None)
            } else if jobs_per_hour > 0.0 {
                let s = ((backlog as f64 / jobs_per_hour) * 3600.0).round() as i64;
                ("active", Some(s))
            } else if let Some(avg) = avg_secs.filter(|v| *v > 0.0) {
                let s = (backlog as f64 * avg).round() as i64;
                ("active", Some(s))
            } else {
                ("estimating", None)
            };
            if let Some(s) = est_secs {
                total_eta_secs = Some(total_eta_secs.unwrap_or(0) + s);
            }
            library_etas.push(json!({
                "libraryId": r.get::<String, _>("id"),
                "libraryName": r.get::<String, _>("name"),
                "queuedTranscode": queued_t,
                "processing": proc_t,
                "queuedHealth": r.get::<i64, _>("queued_h"),
                "staged": r.get::<i64, _>("staged"),
                "errors": r.get::<i64, _>("errs"),
                "completed7d": completed_7d,
                "jobsPerHour": (jobs_per_hour * 100.0).round() / 100.0,
                "status": status,
                "estimatedRemainingSecs": est_secs,
            }));
        }
        let overall_eta_secs = if total_backlog == 0 {
            None
        } else if total_completed_7d > 0 {
            let rate = total_completed_7d as f64 / (7.0 * 24.0);
            Some(((total_backlog as f64 / rate) * 3600.0).round() as i64)
        } else {
            total_eta_secs
        };

        // Node-by-library metric matrix.
        let matrix_rows = sqlx::query(
            "SELECT j.node_id, COALESCE(n.name, j.node_id) AS node_name,
                    j.library_id, COALESCE(l.name, j.library_id) AS library_name,
                    count(*) AS jobs,
                    count(*) FILTER (WHERE j.status IN ('completed','staged')) AS succeeded,
                    count(*) FILTER (WHERE j.status = 'failed') AS failed,
                    count(*) FILTER (WHERE j.status = 'cancelled') AS cancelled,
                    coalesce(sum(CASE WHEN j.status IN ('completed','staged') THEN j.input_size_bytes ELSE 0 END), 0) AS input_bytes,
                    coalesce(sum(CASE WHEN j.status IN ('completed','staged') AND j.job_type = 'transcode' AND j.output_size_bytes IS NOT NULL
                        THEN j.input_size_bytes - j.output_size_bytes ELSE 0 END), 0) AS saved_bytes
             FROM jobs j
             LEFT JOIN nodes n ON n.id = j.node_id
             LEFT JOIN libraries l ON l.id = j.library_id
             WHERE j.automation_item_id IS NULL AND j.stats_hidden = 0
               AND j.status IN ('completed','staged','failed','cancelled')
               AND (?1 IS NULL OR j.library_id = ?1)
             GROUP BY j.node_id, j.library_id
             ORDER BY jobs DESC, node_name ASC, library_name ASC
             LIMIT 200",
        )
        .bind(library)
        .fetch_all(&self.pool)
        .await?;
        let node_library_matrix = matrix_rows
            .iter()
            .map(|r| {
                let succ: i64 = r.get("succeeded");
                let fail: i64 = r.get("failed");
                let fail_pct = if succ + fail > 0 {
                    Some((fail as f64 * 100.0 / (succ + fail) as f64 * 10.0).round() / 10.0)
                } else {
                    None
                };
                json!({
                    "nodeId": r.get::<String, _>("node_id"),
                    "nodeName": r.get::<String, _>("node_name"),
                    "libraryId": r.get::<String, _>("library_id"),
                    "libraryName": r.get::<String, _>("library_name"),
                    "jobs": r.get::<i64, _>("jobs"),
                    "succeeded": succ,
                    "failed": fail,
                    "cancelled": r.get::<i64, _>("cancelled"),
                    "failurePct": fail_pct,
                    "inputBytes": r.get::<i64, _>("input_bytes"),
                    "savedBytes": r.get::<i64, _>("saved_bytes"),
                })
            })
            .collect::<Vec<_>>();

        // Recent failures / cancellations for jump-to-report links.
        let fail_rows = sqlx::query(
            "SELECT j.id, j.file_id, j.file_name, j.library_id, COALESCE(l.name, j.library_id) AS library_name,
                    j.node_id, COALESCE(n.name, j.node_id) AS node_name,
                    j.job_type, j.status, j.engine, j.worker_slot, j.error_summary, j.started_at, j.finished_at
             FROM jobs j
             LEFT JOIN libraries l ON l.id = j.library_id
             LEFT JOIN nodes n ON n.id = j.node_id
             WHERE j.report_hidden = 0 AND j.status IN ('failed','cancelled')
               AND (?1 IS NULL OR j.library_id = ?1)
             ORDER BY COALESCE(j.finished_at, j.started_at) DESC
             LIMIT 20",
        )
        .bind(library)
        .fetch_all(&self.pool)
        .await?;
        let recent_failures = fail_rows
            .iter()
            .map(|r| {
                json!({
                    "id": r.get::<String, _>("id"),
                    "fileId": r.get::<String, _>("file_id"),
                    "fileName": r.get::<String, _>("file_name"),
                    "libraryId": r.get::<String, _>("library_id"),
                    "libraryName": r.get::<String, _>("library_name"),
                    "nodeId": r.get::<String, _>("node_id"),
                    "nodeName": r.get::<String, _>("node_name"),
                    "jobType": r.get::<String, _>("job_type"),
                    "status": r.get::<String, _>("status"),
                    "engine": r.get::<String, _>("engine"),
                    "workerSlot": r.get::<String, _>("worker_slot"),
                    "errorSummary": r.get::<Option<String>, _>("error_summary"),
                    "startedAt": r.get::<String, _>("started_at"),
                    "finishedAt": r.get::<Option<String>, _>("finished_at"),
                })
            })
            .collect::<Vec<_>>();

        // Failures grouped by media attributes (codec, container, resolution).
        let fail_media_rows = sqlx::query(
            "SELECT coalesce(nullif(lower(f.video_codec),''), 'unknown') AS codec,
                    coalesce(nullif(lower(f.container),''), 'unknown') AS container,
                    CASE WHEN f.video_width IS NOT NULL AND f.video_height IS NOT NULL
                         THEN f.video_width||'×'||f.video_height ELSE 'Unknown' END AS resolution,
                    count(*) AS cnt
             FROM jobs j
             LEFT JOIN media_files f ON f.id = j.file_id
             WHERE j.automation_item_id IS NULL AND j.stats_hidden = 0 AND j.status = 'failed'
               AND (?1 IS NULL OR j.library_id = ?1)
             GROUP BY 1, 2, 3
             ORDER BY cnt DESC
             LIMIT 25",
        )
        .bind(library)
        .fetch_all(&self.pool)
        .await?;
        let failures_by_media = fail_media_rows
            .iter()
            .map(|r| {
                json!({
                    "codec": r.get::<String, _>("codec"),
                    "container": r.get::<String, _>("container"),
                    "resolution": r.get::<String, _>("resolution"),
                    "count": r.get::<i64, _>("cnt"),
                })
            })
            .collect::<Vec<_>>();

        // All-time lifetime job counters (independent of current inventory).
        let life_row = sqlx::query(
            "SELECT count(*) AS total,
                    count(*) FILTER (WHERE job_type = 'transcode') AS transcodes,
                    count(*) FILTER (WHERE job_type = 'health_check') AS checks,
                    count(*) FILTER (WHERE status IN ('completed','staged')) AS succeeded,
                    count(*) FILTER (WHERE status = 'failed') AS failed,
                    count(*) FILTER (WHERE status = 'cancelled') AS cancelled
             FROM jobs
             WHERE automation_item_id IS NULL AND stats_hidden = 0
               AND status IN ('completed','staged','failed','cancelled')
               AND (?1 IS NULL OR library_id = ?1)",
        )
        .bind(library)
        .fetch_one(&self.pool)
        .await?;

        if let Some(obj) = doc.as_object_mut() {
            obj.insert(
                "targetCodec".into(),
                json!({
                    "codec": target.to_ascii_lowercase(),
                    "matched": matched_video,
                    "totalVideo": total_video,
                    "remaining": (total_video - matched_video).max(0),
                    "pct": target_pct,
                }),
            );
            obj.insert("libraryEtas".into(), Value::Array(library_etas));
            obj.insert("overallEtaSecs".into(), json!(overall_eta_secs));
            obj.insert(
                "nodeLibraryMatrix".into(),
                Value::Array(node_library_matrix),
            );
            obj.insert("recentFailures".into(), Value::Array(recent_failures));
            obj.insert("failuresByMedia".into(), Value::Array(failures_by_media));
            obj.insert(
                "lifetime".into(),
                json!({
                    "totalJobs": life_row.get::<i64, _>("total"),
                    "transcodes": life_row.get::<i64, _>("transcodes"),
                    "healthChecks": life_row.get::<i64, _>("checks"),
                    "succeeded": life_row.get::<i64, _>("succeeded"),
                    "failed": life_row.get::<i64, _>("failed"),
                    "cancelled": life_row.get::<i64, _>("cancelled"),
                }),
            );
        }

        Ok(doc)
    }

    pub async fn annual_summary(&self, year: i32) -> Result<Value> {
        let raw: String = sqlx::query_scalar(include_str!("annual.sql"))
            .bind(format!("{year:04}-01-01"))
            .bind(format!("{:04}-01-01", year + 1))
            .fetch_one(&self.pool)
            .await?;
        let mut doc: Value = serde_json::from_str(&raw)?;
        if let Some(obj) = doc.as_object_mut() {
            obj.insert("year".into(), json!(year));
        }
        Ok(doc)
    }

    pub async fn reset_hidden_job_stats(&self) -> Result<u64> {
        let res = sqlx::query(
            "UPDATE jobs SET stats_hidden = 1 WHERE report_hidden = 1 AND stats_hidden = 0",
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn reset_job_stats_range(
        &self,
        from: &str,
        to: &str,
        library_id: Option<&str>,
    ) -> Result<u64> {
        let res = sqlx::query(
            "UPDATE jobs SET stats_hidden = 1
             WHERE stats_hidden = 0
               AND julianday(COALESCE(finished_at, started_at)) >= julianday(?1)
               AND julianday(COALESCE(finished_at, started_at)) < julianday(?2)
               AND (?3 IS NULL OR library_id = ?3)",
        )
        .bind(from)
        .bind(to)
        .bind(library_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::{
        default_schedule, CreateLibraryRequest, FileStatus, HealthCheckMode, HealthStatus, Job,
        JobStatus, JobType, MediaEngine, NodeMetrics, StagingExpireAction, TranscodeProfile,
    };
    use std::collections::BTreeMap;

    async fn test_db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::connect(&dir.path().join("test.db")).await.unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn workspace_enforces_optimistic_revisions_and_admin_only_lock() {
        let (_dir, db) = test_db().await;
        let initial = db.workspace().await.unwrap();
        assert!(initial.revision.is_empty());
        assert!(!initial.admin_only);

        // Non-admin can save when unlocked and admin_only remains false.
        let mut first = initial.clone();
        first.layouts.push(json!({
            "id": "ops-overview",
            "name": "Ops Overview",
            "widgets": [{"id": "w1", "kind": "kpi_cards"}]
        }));
        let saved = match db.save_workspace(first.clone(), false).await.unwrap() {
            SaveWorkspace::Saved(w) => w,
            other => panic!("expected Saved, got {other:?}"),
        };
        assert!(!saved.revision.is_empty());

        // Stale revision conflicts and returns the current workspace.
        match db.save_workspace(first, true).await.unwrap() {
            SaveWorkspace::Conflict(cur) => assert_eq!(cur.revision, saved.revision),
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Non-admin cannot turn on admin_only.
        let mut try_lock = saved.clone();
        try_lock.admin_only = true;
        assert!(matches!(
            db.save_workspace(try_lock.clone(), false).await.unwrap(),
            SaveWorkspace::Forbidden
        ));

        // Admin can enable admin_only; afterwards non-admin edits are forbidden.
        let locked = match db.save_workspace(try_lock, true).await.unwrap() {
            SaveWorkspace::Saved(w) => w,
            other => panic!("expected Saved, got {other:?}"),
        };
        assert!(locked.admin_only);
        assert!(matches!(
            db.save_workspace(locked.clone(), false).await.unwrap(),
            SaveWorkspace::Forbidden
        ));

        // Invalid layout ID rejected.
        let mut bad = locked;
        bad.layouts.push(json!({"id": "bad id!", "name": "Bad", "widgets": []}));
        assert!(db.save_workspace(bad, true).await.is_err());
    }

    #[tokio::test]
    async fn resource_history_buckets_samples_and_aggregates_endpoints() {
        let (_dir, db) = test_db().await;
        let now_min = Utc::now().timestamp() / 60;
        let metrics = NodeMetrics {
            cpu_usage_pct: 42.5,
            memory_used_bytes: 2_000_000_000,
            process_memory_bytes: 150_000_000,
            ..NodeMetrics::default()
        };
        db.sample_resources(
            now_min - 2,
            &metrics,
            json!({"/api/v1/dashboard": {"count": 4, "ms": 20.0, "errors": 0}}),
        )
        .await
        .unwrap();
        db.sample_resources(
            now_min - 1,
            &metrics,
            json!({
                "/api/v1/dashboard": {"count": 6, "ms": 40.0, "errors": 1},
                "/api/v1/files": {"count": 2, "ms": 100.0, "errors": 0}
            }),
        )
        .await
        .unwrap();

        let short = db.resource_history(60).await.unwrap();
        assert_eq!(short["bucketMinutes"], 1);
        assert_eq!(short["history"].as_array().unwrap().len(), 2);
        let endpoints = short["endpoints"].as_array().unwrap();
        assert_eq!(endpoints.len(), 2);
        assert_eq!(endpoints[0]["name"], "/api/v1/files");
        assert_eq!(endpoints[0]["ms"], 50.0);
        assert_eq!(endpoints[1]["name"], "/api/v1/dashboard");
        assert_eq!(endpoints[1]["requests"], 10);
        assert_eq!(endpoints[1]["ms"], 6.0);
        assert_eq!(endpoints[1]["errors"], 1);

        // Long window buckets multiple minutes together.
        let long = db.resource_history(60 * 24 * 30).await.unwrap();
        assert!(long["bucketMinutes"].as_i64().unwrap() > 1);
    }

    #[tokio::test]
    async fn inventory_and_annual_queries_compute_distributions_matrix_and_stats_hiding() {
        let (dir, db) = test_db().await;
        let media_dir = dir.path().join("movies");
        std::fs::create_dir_all(&media_dir).unwrap();
        let lib = db
            .create_library(CreateLibraryRequest {
                health_check_policy: None,
                name: "Movies".into(),
                source_paths: vec![media_dir.to_string_lossy().into()],
                cache_dir: dir.path().join("cache").to_string_lossy().into(),
                output_dir: None,
                container_filter: vec!["mkv".into(), "mp4".into()],
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 0,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 1,
                paused: true,
                staging_mode: false,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Off,
                health_check_gpu: false,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        let probe = json!({
            "streams": [
                {"codec_type": "video", "codec_name": "hevc", "nb_frames": "1200"},
                {"codec_type": "audio", "codec_name": "aac", "tags": {"language": "eng"}},
                {"codec_type": "subtitle", "codec_name": "subrip", "tags": {"language": "spa"}}
            ]
        });

        let (file_a, _) = db
            .upsert_scanned_file(crate::UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: media_dir.join("a.mkv").to_string_lossy().into(),
                relative_path: "a.mkv".into(),
                file_name: "a.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 1_000_000,
                mtime_ms: 100_000,
                initial_status: FileStatus::Completed,
                initial_health_status: HealthStatus::Healthy,
                container: Some("mkv".into()),
                video_codec: Some("hevc".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(10),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec!["subrip".into()],
                duration_secs: Some(60.0),
                bitrate_bps: Some(5_000_000),
                probe_json: Some(probe.clone()),
            })
            .await
            .unwrap();
        let (file_b, _) = db
            .upsert_scanned_file(crate::UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: media_dir.join("b.mp4").to_string_lossy().into(),
                relative_path: "b.mp4".into(),
                file_name: "b.mp4".into(),
                extension: "mp4".into(),
                size_bytes: 2_000_000,
                mtime_ms: 101_000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Unscanned,
                container: Some("mp4".into()),
                video_codec: Some("h264".into()),
                video_width: Some(3840),
                video_height: Some(2160),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec!["subrip".into()],
                duration_secs: Some(120.0),
                bitrate_bps: Some(10_000_000),
                probe_json: Some(probe),
            })
            .await
            .unwrap();

        let job_ok = Job {
            id: uuid::Uuid::new_v4().to_string(),
            file_id: file_a.id.clone(),
            library_id: lib.id.clone(),
            file_name: "a.mkv".into(),
            node_id: "embedded-local".into(),
            worker_slot: "gpu".into(),
            job_type: JobType::Transcode,
            engine: MediaEngine::Ffmpeg,
            status: JobStatus::Completed,
            priority: 0,
            progress_pct: 100.0,
            fps: 60.0,
            speed: 2.0,
            eta_secs: Some(0.0),
            current_step: "Done".into(),
            command_preview: None,
            input_size_bytes: 1_500_000,
            output_size_bytes: Some(1_000_000),
            started_at: "2026-06-15T10:00:00+00:00".into(),
            finished_at: Some("2026-06-15T10:01:00+00:00".into()),
            report_path: None,
            error_summary: None,
            quality_metrics: None,
        };
        let job_fail = Job {
            id: uuid::Uuid::new_v4().to_string(),
            file_id: file_b.id.clone(),
            library_id: lib.id.clone(),
            file_name: "b.mp4".into(),
            node_id: "embedded-local".into(),
            worker_slot: "cpu".into(),
            job_type: JobType::Transcode,
            engine: MediaEngine::Ffmpeg,
            status: JobStatus::Failed,
            priority: 0,
            progress_pct: 10.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: "Failed".into(),
            command_preview: None,
            input_size_bytes: 2_000_000,
            output_size_bytes: None,
            started_at: "2026-06-15T11:00:00+00:00".into(),
            finished_at: Some("2026-06-15T11:00:30+00:00".into()),
            report_path: None,
            error_summary: Some("Encoder exited 1".into()),
            quality_metrics: None,
        };
        db.insert_job(&job_ok).await.unwrap();
        db.insert_job(&job_fail).await.unwrap();

        let inv = db.dashboard_inventory(None, Some("hevc")).await.unwrap();
        assert_eq!(inv["files"], 2);
        assert_eq!(inv["streams"], 6);
        assert_eq!(inv["targetCodec"]["matched"], 1);
        assert_eq!(inv["targetCodec"]["totalVideo"], 2);
        assert_eq!(inv["targetCodec"]["pct"], 50.0);
        assert_eq!(inv["recentFailures"].as_array().unwrap().len(), 1);
        assert_eq!(inv["nodeLibraryMatrix"].as_array().unwrap().len(), 1);
        assert_eq!(inv["nodeLibraryMatrix"][0]["jobs"], 2);
        assert_eq!(inv["lifetime"]["totalJobs"], 2);

        let annual = db.annual_summary(2026).await.unwrap();
        assert_eq!(annual["year"], 2026);
        assert_eq!(annual["jobs"], 2);
        assert_eq!(annual["succeeded"], 1);
        assert_eq!(annual["failed"], 1);
        assert_eq!(annual["busiestDay"], "2026-06-15");
        assert_eq!(annual["busiestMonth"], "2026-06");
        assert_eq!(annual["activeDays"], 1);

        // Bounded date range reset hides stats without deleting job rows.
        let hidden = db
            .reset_job_stats_range("2026-06-15T10:30:00Z", "2026-06-16T00:00:00Z", None)
            .await
            .unwrap();
        assert_eq!(hidden, 1);
        let annual_after = db.annual_summary(2026).await.unwrap();
        assert_eq!(annual_after["jobs"], 1);
        assert_eq!(annual_after["failed"], 0);
        assert!(db.get_job(&job_fail.id).await.unwrap().is_some());
    }
}
