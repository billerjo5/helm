//! All-page selection uses the same predicate as the file browser. Revalidate
//! membership, versions and reservations in one write transaction before applying.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(crate) const UNRESERVED: &str = "NOT EXISTS (SELECT 1 FROM flow_handoffs h WHERE h.file_id=f.id AND h.status IN ('waiting','running'))
    AND NOT EXISTS (SELECT 1 FROM automation_run_items a WHERE a.file_id=f.id AND a.status IN ('queued','running','handed_off'))";

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionAction {
    Requeue,
    Skip,
    HealthCheck,
    SkipHealth,
    ResetPriority,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionPreview {
    pub matched: usize,
    pub eligible: usize,
    pub affected: u64,
    pub sample: Vec<String>,
    pub preview_token: String,
}

fn bind_filter<'a>(
    sql: &'a str,
    binds: &'a [SqlBind],
) -> sqlx::query::Query<'a, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'a>> {
    binds.iter().fold(sqlx::query(sql), |q, val| match val {
        SqlBind::Text(s) => q.bind(s),
        SqlBind::Int(n) => q.bind(*n),
    })
}

impl Database {
    /// Capture a single, lightweight snapshot across all pages. Every later
    /// decision is checked against this candidate's timestamp under a lease.
    pub async fn staged_selection(&self, mut filter: FileQuery) -> Result<Vec<serde_json::Value>> {
        filter.status = Some("staged".into());
        let (predicate, binds) = Self::file_predicate(&filter);
        let sql = format!("SELECT f.id, f.abs_path, f.staged_at, f.staged_cache_path, f.staged_reviewed_at,
            f.size_bytes, f.staged_size_bytes FROM media_files f JOIN libraries l ON l.id=f.library_id
            WHERE {predicate} ORDER BY f.id");
        bind_filter(&sql, &binds)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| {
                Ok(serde_json::json!({
                    "id": row.try_get::<String,_>("id")?,
                    "status": "staged",
                    "absPath": row.try_get::<String,_>("abs_path")?,
                    "stagedAt": row.try_get::<Option<String>,_>("staged_at")?,
                    "stagedReviewedAt": row.try_get::<Option<String>,_>("staged_reviewed_at")?,
                    "stagedCachePath": row.try_get::<Option<String>,_>("staged_cache_path")?,
                    "sizeBytes": row.try_get::<i64,_>("size_bytes")?,
                    "stagedSizeBytes": row.try_get::<Option<i64>,_>("staged_size_bytes")?,
                }))
            })
            .collect()
    }

    /// Describe only the selected stage versions. Keep SRT text and overwrite
    /// fingerprints out of the API, including for large cross-page selections.
    pub async fn staged_subtitle_preview(
        &self,
        versions: &HashMap<String, String>,
    ) -> Result<HashMap<String, serde_json::Value>> {
        let rows = sqlx::query(
            "SELECT f.id, json_extract(s.payload, '$.subtitles_only') AS subtitles_only,
             (SELECT json_group_array(json_object(
                 'name', json_extract(entry.value, '$.name'),
                 'action', CASE WHEN json_type(entry.value, '$.previous') = 'array'
                                THEN 'replace' ELSE 'create' END))
              FROM json_each(s.payload, '$.files') entry) AS files
             FROM json_each(?) selected
             JOIN media_files f ON f.id = selected.key AND f.staged_at = selected.value
             LEFT JOIN staged_subtitles s ON s.file_id = f.id
             WHERE f.status = 'staged'",
        )
        .bind(serde_json::to_string(versions)?)
        .fetch_all(&self.pool)
        .await?;
        let mut details = HashMap::new();
        for row in rows {
            let files: serde_json::Value = serde_json::from_str(row.try_get("files")?)?;
            let only = row.try_get::<Option<bool>, _>("subtitles_only")?.unwrap_or(false);
            details.insert(row.try_get("id")?, serde_json::json!({
                "subtitlesOnly": only, "files": files
            }));
        }
        Ok(details)
    }

    pub async fn skip_pending_health(&self, id: &str) -> Result<bool> {
        let sql = format!("UPDATE media_files AS f SET health_status='unscanned', updated_at=?
            WHERE f.id=? AND f.health_status='queued' AND f.status NOT IN ('hold','processing','staged')
            AND f.quarantined_path IS NULL AND f.intake_since_ms IS NULL AND {UNRESERVED}");
        Ok(sqlx::query(&sql)
            .bind(Utc::now().to_rfc3339())
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    /// None signals a stale preview. No mutation is possible in the preview request.
    pub async fn file_selection(
        &self,
        mut filter: FileQuery,
        action: SelectionAction,
        locked: &[String],
        token: Option<&str>,
    ) -> Result<Option<SelectionPreview>> {
        filter.limit = 0;
        filter.offset = 0;
        let (predicate, binds) = Self::file_predicate(&filter);
        let busy: HashSet<_> = locked.iter().map(String::as_str).collect();
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(&filter, action))?);
        let mut ids = Vec::new();
        let mut sample = Vec::new();
        let mut matched = 0;
        let sql = format!(
            r#"SELECT f.id, f.updated_at, f.abs_path, f.status, f.health_status,
            f.queue_priority, l.updated_at AS policy_version,
            (f.intake_since_ms IS NULL AND f.quarantined_path IS NULL
             AND f.pending_move_json IS NULL AND f.status NOT IN ('processing','staged','hold')
             AND (l.skip_hardlinks=0 OR COALESCE(f.intake_links,1)<=1)
             AND EXISTS (SELECT 1 FROM json_each(l.source_paths_json)
                 WHERE instr(replace(f.abs_path,char(92),'/'), rtrim(replace(value,char(92),'/'),'/') || '/') = 1)
             AND NOT EXISTS (SELECT 1 FROM json_each(l.exclude_patterns_json)
                 WHERE trim(value)<>'' AND instr(lower(f.abs_path),lower(trim(value)))>0)
             AND (json_array_length(l.container_filter_json)=0 OR EXISTS
                 (SELECT 1 FROM json_each(l.container_filter_json) WHERE lower(ltrim(trim(value),'.'))=lower(f.extension)))
             AND {UNRESERVED}) AS idle
            FROM media_files f JOIN libraries l ON l.id=f.library_id
            WHERE {predicate} AND f.id > ? ORDER BY f.id LIMIT 1000"#
        );
        let mut tx = self
            .pool
            .begin_with(if token.is_some() {
                "BEGIN IMMEDIATE"
            } else {
                "BEGIN"
            })
            .await?;
        let mut cursor = String::new();
        loop {
            let rows = bind_filter(&sql, &binds)
                .bind(&cursor)
                .fetch_all(&mut *tx)
                .await?;
            if rows.is_empty() {
                break;
            }
            matched += rows.len();
            for row in rows {
                let id: String = row.try_get("id")?;
                let path: String = row.try_get("abs_path")?;
                let health: String = row.try_get("health_status")?;
                let eligible = row.try_get::<bool, _>("idle")?
                    && !busy.contains(id.as_str())
                    && (!matches!(action, SelectionAction::SkipHealth) || health == "queued");
                hash.update(serde_json::to_vec(&(
                    &id,
                    &path,
                    eligible,
                    &health,
                    row.try_get::<String, _>("status")?,
                    row.try_get::<i64, _>("queue_priority")?,
                    row.try_get::<String, _>("updated_at")?,
                    row.try_get::<String, _>("policy_version")?,
                ))?);
                cursor.clone_from(&id);
                if eligible {
                    if sample.len() < 5 {
                        sample.push(path);
                    }
                    ids.push(id);
                }
            }
        }
        let preview_token = hex::encode(hash.finalize());
        let mut affected = 0;
        if let Some(token) = token {
            if preview_token != token {
                tx.rollback().await?;
                return Ok(None);
            }
            let assignment = match action {
                SelectionAction::Requeue => "status='queued', last_error=NULL",
                SelectionAction::Skip => "status='skipped', last_error=NULL",
                SelectionAction::HealthCheck => "health_status='queued'",
                SelectionAction::SkipHealth => "health_status='unscanned'",
                SelectionAction::ResetPriority => "queue_priority=0",
            };
            let sql=format!("UPDATE media_files SET {assignment},updated_at=? WHERE id IN (SELECT value FROM json_each(?))");
            let now = Utc::now().to_rfc3339();
            for chunk in ids.chunks(1000) {
                affected += sqlx::query(&sql)
                    .bind(&now)
                    .bind(serde_json::to_string(chunk)?)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            }
            anyhow::ensure!(
                affected == ids.len() as u64,
                "Selection changed during update"
            );
        }
        tx.commit().await?;
        Ok(Some(SelectionPreview {
            matched,
            eligible: ids.len(),
            affected,
            sample,
            preview_token,
        }))
    }

    pub async fn export_file_selection(&self, filter: &FileQuery) -> Result<String> {
        let (predicate, binds) = Self::file_predicate(filter);
        let sql = format!("SELECT f.id,f.library_id,f.relative_path,f.status,f.health_status,f.size_bytes,f.original_size_bytes,f.video_codec,f.bitrate_bps,f.duration_secs
            FROM media_files f JOIN libraries l ON l.id=f.library_id WHERE {predicate} AND f.id > ? ORDER BY f.id LIMIT 1000");
        let mut csv=String::from("id,libraryId,relativePath,status,healthStatus,sizeBytes,originalSizeBytes,videoCodec,bitrateBps,durationSecs\r\n");
        let mut tx = self.pool.begin().await?;
        let mut cursor = String::new();
        loop {
            let rows = bind_filter(&sql, &binds)
                .bind(&cursor)
                .fetch_all(&mut *tx)
                .await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                cursor = row.try_get("id")?;
                let fields = [
                    cursor.clone(),
                    row.try_get("library_id")?,
                    row.try_get("relative_path")?,
                    row.try_get("status")?,
                    row.try_get("health_status")?,
                    row.try_get::<i64, _>("size_bytes")?.to_string(),
                    row.try_get::<i64, _>("original_size_bytes")?.to_string(),
                    row.try_get::<Option<String>, _>("video_codec")?
                        .unwrap_or_default(),
                    row.try_get::<Option<i64>, _>("bitrate_bps")?
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                    row.try_get::<Option<f64>, _>("duration_secs")?
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                ];
                for (i, field) in fields.iter().enumerate() {
                    if i > 0 {
                        csv.push(',');
                    }
                    csv.push('"');
                    // Neutralize formulas when a spreadsheet opens an untrusted filename.
                    if field.trim_start().starts_with(['=', '+', '-', '@']) {
                        csv.push('\'');
                    }
                    csv.push_str(&field.replace('"', "\"\""));
                    csv.push('"');
                }
                csv.push_str("\r\n");
                anyhow::ensure!(
                    csv.len() <= 64 * 1024 * 1024,
                    "Export exceeds 64 MiB. Narrow the filters."
                );
            }
        }
        tx.commit().await?;
        Ok(csv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn selection_spans_pages_protects_ineligible_files_and_rejects_drift() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("test.db");
        let db = Database::connect(&path).await.unwrap();
        let lib = db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name":"Movies", "sourcePaths":["/films"], "cacheDir":"/cache",
                    "skipHardlinks":true, "excludePatterns":["excluded"]
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        sqlx::query(r#"WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<1012)
            INSERT INTO media_files (id,library_id,abs_path,relative_path,file_name,extension,size_bytes,original_size_bytes,mtime_ms,
                status, health_status,audio_codecs_json,duration_secs,bitrate_bps,created_at,updated_at,intake_since_ms,intake_links,quarantined_path)
            SELECT printf('%04d',i), ?, '/films/' || i || CASE WHEN i=7 THEN 'excluded' ELSE '' END || '.mkv',
                CASE WHEN i=9 THEN '=SUM("1",2)' ELSE i || '.mkv' END, i || '.mkv', 'mkv', 100, 100, 55,
                CASE i WHEN 1 THEN 'processing' WHEN 2 THEN 'staged' WHEN 3 THEN 'hold' ELSE 'completed' END, 'queued',
                CASE WHEN i=1012 THEN '["aac"]' ELSE '["opus","flac"]' END,
                CASE WHEN i=1011 THEN 11.5 ELSE 10 END, CASE WHEN i=1010 THEN 1 ELSE 200 END, 'a','b',
                CASE WHEN i=4 THEN 1 END, CASE WHEN i=5 THEN 2 END, CASE WHEN i=6 THEN '/quarantine' END FROM seq"#)
            .bind(&lib.id).execute(&db.pool).await.unwrap();
        let filter = FileQuery {
            audio_codec: Some("OPUS".into()),
            min_bitrate_bps: Some(200),
            max_bitrate_bps: Some(200),
            min_duration_secs: Some(10),
            max_duration_secs: Some(10),
            offset: 1000,
            limit: 50,
            ..Default::default()
        };
        let page = db.list_files(filter.clone()).await.unwrap();
        assert_eq!((page.total, page.items.len()), (1009, 9));
        let csv = db.export_file_selection(&filter).await.unwrap();
        assert_eq!(csv.lines().count(), 1010);
        assert!(csv.contains("\"'=SUM(\"\"1\"\",2)\""));
        assert!(csv.contains("\"1009\",") && !csv.contains("\"1010\","));
        let busy = vec!["0008".to_string()];
        let preview = db
            .file_selection(filter.clone(), SelectionAction::Skip, &busy, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (preview.matched, preview.eligible, preview.affected),
            (1009, 1001, 0)
        );
        let token = Some(preview.preview_token.as_str());
        assert!(db
            .file_selection(filter.clone(), SelectionAction::Requeue, &busy, token)
            .await
            .unwrap()
            .is_none());
        assert!(db
            .file_selection(filter.clone(), SelectionAction::Skip, &[], token)
            .await
            .unwrap()
            .is_none());
        // A replacement with the same count must also invalidate the preview.
        sqlx::query("UPDATE media_files SET bitrate_bps=CASE id WHEN '1010' THEN 200 ELSE 1 END WHERE id IN ('1010','1009')")
            .execute(&db.pool).await.unwrap();
        assert!(db
            .file_selection(filter.clone(), SelectionAction::Skip, &busy, token)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            db.get_file("0009").await.unwrap().unwrap().status,
            FileStatus::Completed
        );
        for action in [
            SelectionAction::Skip,
            SelectionAction::Requeue,
            SelectionAction::SkipHealth,
            SelectionAction::HealthCheck,
        ] {
            let p = db
                .file_selection(filter.clone(), action, &busy, None)
                .await
                .unwrap()
                .unwrap();
            let result = db
                .file_selection(filter.clone(), action, &busy, Some(&p.preview_token))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.affected, 1001);
            let f = db.get_file("0009").await.unwrap().unwrap();
            if matches!(action, SelectionAction::SkipHealth) {
                assert_eq!(f.health_status, HealthStatus::Unscanned);
                assert_eq!(f.status, FileStatus::Queued);
            }
            assert!(db
                .file_selection(filter.clone(), action, &busy, Some(&p.preview_token))
                .await
                .unwrap()
                .is_none());
        }
        drop(db);
        let db = Database::connect(&path).await.unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM media_files WHERE status='queued' AND health_status='queued'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(n, 1001);
        for id in [
            "0004", "0005", "0006", "0007", "0008", "1009", "1011", "1012",
        ] {
            assert_eq!(
                db.get_file(id).await.unwrap().unwrap().status,
                FileStatus::Completed
            );
        }
    }
}
