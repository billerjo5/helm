use super::*;
use serde_json::{json, Value};

impl Database {
    /// Expose the immutable payload under a dedicated namespace. The library
    /// passed here is a per-dispatch clone, including on remote and resumed jobs.
    pub async fn apply_automation_payload(&self, item: &str, library: &mut Library) -> Result<()> {
        let raw: String = sqlx::query_scalar(
            "SELECT r.payload_json FROM automation_runs r JOIN automation_run_items i
                ON i.run_id=r.id WHERE i.id=?",
        )
        .bind(item)
        .fetch_one(&self.pool)
        .await?;
        let payload: Value = serde_json::from_str(&raw)?;
        library.variables.insert("automation.payload".into(), raw);
        if let Some(fields) = payload.as_object() {
            for (name, value) in fields {
                library.variables.insert(
                    format!("automation.payload.{name}"),
                    value
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| value.to_string()),
                );
            }
        }
        Ok(())
    }

    /// Only expire initial launches, never interrupted or handed-off work.
    pub async fn expire_automation_launches(&self) -> Result<()> {
        let now = Utc::now();
        let cutoff = (now - ChronoDuration::minutes(5)).to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let ids: Vec<String>=sqlx::query_scalar(
            "UPDATE automation_run_items SET status='failed', updated_at=?, error_message='No worker accepted this immediate launch within five minutes'
             WHERE status='queued' AND launch_priority>0 AND created_at<=? AND previous_file_status IS NULL AND retried=0 RETURNING run_id"
        ).bind(now.to_rfc3339()).bind(cutoff).fetch_all(&mut *tx).await?;
        for run in ids.into_iter().collect::<std::collections::HashSet<_>>() {
            let ended: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM automation_run_items WHERE run_id=? AND status IN ('queued','running','handed_off'))")
                .bind(&run).fetch_one(&mut *tx).await?;
            let message = "Immediate launch timed out waiting for a worker";
            sqlx::query("UPDATE automation_runs SET failed_files=(SELECT COUNT(*) FROM automation_run_items WHERE run_id=? AND status IN ('failed','cancelled')),
                 status=CASE WHEN ? THEN 'error' ELSE status END,finished_at=CASE WHEN ? THEN ? ELSE finished_at END,message=? WHERE id=?")
                .bind(&run).bind(ended).bind(ended).bind(now.to_rfc3339()).bind(message).bind(&run).execute(&mut *tx).await?;
            if ended {
                sqlx::query(
                    "UPDATE automations SET last_status='error', last_message=?, last_run_at=?
                 WHERE id=(SELECT automation_id FROM automation_runs WHERE id=?)",
                )
                .bind(message)
                .bind(now.to_rfc3339())
                .bind(&run)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn record_notification_report(
        &self,
        run: &str,
        seq: i64,
        report: &Value,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO automation_notifications(run_id, seq, report_json) VALUES (?,?,?)",
        )
        .bind(run)
        .bind(seq)
        .bind(report.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_notification_run(
        &self,
        run: &str,
        done: i64,
        failed: i64,
        message: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE automation_runs SET status=?, message=?, total_files=?, completed_files=?, failed_files=?, finished_at=? WHERE id=?")
            .bind(if failed>0 {"error"} else {"ok"}).bind(message).bind(done+failed).bind(done).bind(failed)
            .bind(Utc::now().to_rfc3339()).bind(run).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn automation_run_details(&self, run_id: &str, after: i64) -> Result<Vec<Value>> {
        let notifications:Vec<String> = sqlx::query_scalar(
            "SELECT report_json FROM automation_notifications WHERE run_id=? AND seq>? ORDER BY seq LIMIT 500"
        ).bind(run_id).bind(after).fetch_all(&self.pool).await?;
        if !notifications.is_empty() {
            return notifications
                .into_iter()
                .map(|s| Ok(serde_json::from_str(&s)?))
                .collect();
        }
        let rows=sqlx::query(
            "SELECT i.id, i.seq, i.status, i.error_message, l.name AS library_name,
                  COALESCE(j.file_name,m.file_name) AS file_name, j.id AS job_id,
                  COALESCE(n.name,j.node_id) AS node_name, j.started_at,
                  CASE WHEN j.id IS NULL THEN NULL ELSE MAX(0,CAST((julianday(COALESCE(j.finished_at,'now'))-julianday(j.started_at))*1000 AS INTEGER)) END AS elapsed
             FROM automation_run_items i
             JOIN libraries l ON l.id=i.library_id JOIN media_files m ON m.id=i.file_id
             LEFT JOIN jobs j ON j.id=COALESCE(i.job_id,(SELECT id FROM jobs WHERE automation_item_id=i.id ORDER BY started_at DESC LIMIT 1))
             LEFT JOIN nodes n ON n.id=j.node_id
             WHERE i.run_id=? AND i.seq>? ORDER BY i.seq LIMIT 500"
        ).bind(run_id).bind(after).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|r|json!({
            "id": r.get::<String,_>("id"),"seq":r.get::<i64,_>("seq"),
            "status":r.get::<String,_>("status"),"error":r.get::<Option<String>,_>("error_message"),
            "library":r.get::<String,_>("library_name"),"file":r.get::<String,_>("file_name"),
            "node":r.get::<Option<String>,_>("node_name"),"jobId":r.get::<Option<String>,_>("job_id"),
            "startedAt":r.get::<Option<String>,_>("started_at"),"elapsedMs":r.get::<Option<i64>,_>("elapsed"),
        })).collect())
    }

    /// Run deletion cascades only to dispatch items. Media, job reports and
    /// automation definitions survive. Do not allow deletion while work is live.
    pub async fn clear_automation_history(&self, run_ids: &[String], all: bool) -> Result<u64> {
        let result=sqlx::query("DELETE FROM automation_runs WHERE status!='running' AND finished_at IS NOT NULL
            AND (? OR id IN (SELECT value FROM json_each(?)))
            AND NOT EXISTS (SELECT 1 FROM automation_run_items WHERE run_id=automation_runs.id AND status IN ('queued','running','handed_off'))")
            .bind(all).bind(serde_json::to_string(run_ids)?).execute(&self.pool).await?;
        Ok(result.rows_affected())
    }
}
