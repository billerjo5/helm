//! Completed job attempts are timed independently of published storage changes.
use crate::Database;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PerformanceQuery {
    pub range: Option<String>,
    pub group_by: Option<String>,
    pub library_id: Option<String>,
    pub node_id: Option<String>,
    pub job_type: Option<String>,
    pub source: Option<String>,
    pub script: Option<String>,
    pub limit: Option<u16>,
}

impl PerformanceQuery {
    pub fn window(&self) -> Option<Duration> {
        if !matches!(
            self.group_by.as_deref(),
            None | Some(
                "source"
                    | "script"
                    | "node"
                    | "library"
                    | "jobType"
                    | "outcome"
                    | "workerSlot"
                    | "day"
                    | "hour"
                    | "week"
                    | "month"
            )
        ) || !matches!(
            self.job_type.as_deref(),
            None | Some("health_check" | "transcode")
        ) || !matches!(
            self.source.as_deref(),
            None | Some("standard" | "automation" | "all")
        ) || !matches!(
            self.script.as_deref(),
            None | Some("recorded" | "unrecorded")
        ) || !(1..=200).contains(&self.limit.unwrap_or(20))
        {
            return None;
        }
        Some(match self.range.as_deref().unwrap_or("24h") {
            "1h" => Duration::hours(1),
            "24h" => Duration::days(1),
            "3d" => Duration::days(3),
            "7d" => Duration::days(7),
            "30d" => Duration::days(30),
            "90d" => Duration::days(90),
            "180d" => Duration::days(180),
            "365d" => Duration::days(365),
            _ => return None,
        })
    }
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    pub jobs: i64,
    pub transcode_jobs: i64,
    pub health_check_jobs: i64,
    pub standard_jobs: i64,
    pub automation_jobs: i64,
    pub script_jobs: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub grew: i64,
    pub input_bytes: i64,
    pub jobs_per_hour: f64,
    pub bytes_per_hour: f64,
    pub failure_pct: Option<f64>,
    pub mean_secs: Option<f64>,
    pub max_secs: Option<f64>,
    pub median_secs: Option<f64>,
    pub p95_secs: Option<f64>,
    pub last_finished: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Performance {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub previous_from: DateTime<Utc>,
    pub current: Metrics,
    pub previous: Metrics,
    pub groups: Vec<Group>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub metrics: Metrics,
}

impl Database {
    pub async fn record_script_launch(&self, job_id: &str) -> Result<()> {
        sqlx::query("UPDATE jobs SET script_launched = 1 WHERE id = ?")
            .bind(job_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn performance(
        &self,
        q: &PerformanceQuery,
        until: DateTime<Utc>,
    ) -> Result<Performance> {
        let window = q
            .window()
            .ok_or_else(|| anyhow::anyhow!("Invalid job query"))?;
        let from = until - window;
        let previous_from = from - window;
        let limit = q.limit.unwrap_or(20) as usize;
        let group = q.group_by.as_deref().unwrap_or("node");
        let chronological = matches!(group, "day" | "hour" | "week" | "month");
        let mut report = Performance {
            from,
            until,
            previous_from,
            current: Metrics::default(),
            previous: Metrics::default(),
            groups: vec![],
            truncated: false,
        };
        // Rank on the server so a large library never requires loading all jobs into the client.
        let rows = sqlx::query(include_str!("performance.sql"))
            .bind(previous_from.to_rfc3339())
            .bind(from.to_rfc3339())
            .bind(until.to_rfc3339())
            .bind(&q.library_id)
            .bind(&q.node_id)
            .bind(&q.job_type)
            .bind(group)
            .bind(chronological)
            .bind(limit as i64 + 3)
            .bind(q.source.as_deref().unwrap_or("standard"))
            .bind(&q.script)
            .fetch_all(&self.pool)
            .await?;
        for r in rows {
            let kind: i64 = r.try_get("kind")?;
            let jobs: i64 = r.try_get("jobs")?;
            let failed: i64 = r.try_get("failed")?;
            let succeeded: i64 = r.try_get("succeeded")?;
            let input_bytes: i64 = r.try_get("input_bytes")?;
            let hours = if kind == 2 && chronological {
                let start: i64 = r.try_get("bucket_start")?;
                let end: i64 = r.try_get("bucket_end")?;
                (until.timestamp_millis().min(end * 1000)
                    - from.timestamp_millis().max(start * 1000))
                .max(1) as f64
                    / 3_600_000.
            } else {
                window.num_hours() as f64
            };
            let metrics = Metrics {
                jobs,
                transcode_jobs: r.try_get("transcode_jobs")?,
                health_check_jobs: r.try_get("health_check_jobs")?,
                standard_jobs: r.try_get("standard_jobs")?,
                automation_jobs: r.try_get("automation_jobs")?,
                script_jobs: r.try_get("script_jobs")?,
                failed,
                succeeded,
                input_bytes,
                grew: r.try_get("grew")?,
                cancelled: r.try_get("cancelled")?,
                jobs_per_hour: jobs as f64 / hours,
                bytes_per_hour: input_bytes as f64 / hours,
                failure_pct: (succeeded + failed > 0)
                    .then(|| 100. * failed as f64 / (succeeded + failed) as f64),
                mean_secs: r.try_get("mean_secs")?,
                max_secs: r.try_get("max_secs")?,
                median_secs: r.try_get("median_secs")?,
                p95_secs: r.try_get("p95_secs")?,
                last_finished: r.try_get("latest")?,
            };
            match kind {
                0 => report.previous = metrics,
                1 => report.current = metrics,
                _ if report.groups.len() >= limit => report.truncated = true,
                _ => report.groups.push(Group {
                    id: r.try_get("bucket")?,
                    name: r.try_get("label")?,
                    metrics,
                }),
            }
        }
        if chronological {
            report.groups.reverse();
        }
        Ok(report)
    }
}
