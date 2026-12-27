use super::*;
use anyhow::ensure;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBatch {
    pub id: String,
    pub created_at: String,
    pub names: Vec<String>,
    pub undone: bool,
}

fn receipt(row: &sqlx::sqlite::SqliteRow) -> Result<ImportBatch> {
    Ok(ImportBatch {
        id: row.try_get("id")?,
        created_at: row.try_get("created_at")?,
        names: serde_json::from_str(row.try_get("names_json")?)?,
        undone: row.try_get("undone")?,
    })
}

impl Database {
    pub async fn tdarr_batches(&self) -> Result<Vec<ImportBatch>> {
        sqlx::query("SELECT * FROM tdarr_batches ORDER BY created_at DESC LIMIT 50")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(receipt)
            .collect()
    }

    pub async fn tdarr_imported_ids(&self) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT external_id FROM tdarr_libraries")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn import_tdarr(
        &self,
        selections: Vec<(String, CreateLibraryRequest)>,
    ) -> Result<ImportBatch> {
        ensure!(!selections.is_empty(), "Empty import");
        let batch = ImportBatch {
            id: Uuid::new_v4().to_string(),
            created_at: Utc::now().to_rfc3339(),
            names: selections.iter().map(|(_, req)| req.name.clone()).collect(),
            undone: false,
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO tdarr_batches(id,created_at,names_json) VALUES(?,?,?)")
            .bind(&batch.id)
            .bind(&batch.created_at)
            .bind(serde_json::to_string(&batch.names)?)
            .execute(&mut *tx)
            .await?;
        for (key, req) in selections {
            ensure!(
                req.paused
                    && req.staging_mode
                    && req.staging_auto_expire_hours == 0
                    && !req.folder_watch
                    && !req.scan_on_start
                    && !req.auto_quarantine_corrupted
                    && req.flow_id.is_none(),
                "Imported libraries require manual activation"
            );
            let lib = Self::create_library_tx(&mut tx, req).await?;
            sqlx::query("INSERT INTO tdarr_libraries(external_id,batch_id,library_id,original_updated_at) VALUES(?,?,?,?)")
                .bind(key).bind(&batch.id).bind(&lib.id).bind(&lib.updated_at).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(batch)
    }

    pub async fn tdarr_batch_ids(&self, batch: &str) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT library_id FROM tdarr_libraries WHERE batch_id=? ORDER BY library_id",
        )
        .bind(batch)
        .fetch_all(&self.pool)
        .await?)
    }

    // Deleting a library normally cascades to media and jobs. Only remove a
    // whole unused batch, and never silently drop a later automation reference.
    pub async fn undo_tdarr(&self, batch: &str) -> Result<Option<ImportBatch>> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query("SELECT * FROM tdarr_batches WHERE id=? AND undone=0")
            .bind(batch)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        let mut info = receipt(&row)?;
        let result = sqlx::query(
            "DELETE FROM libraries AS l WHERE l.paused=1
            AND EXISTS (SELECT 1 FROM tdarr_libraries m WHERE m.batch_id=? AND m.library_id=l.id
                AND m.original_updated_at=l.updated_at)
            AND NOT EXISTS (SELECT 1 FROM media_files WHERE library_id=l.id)
            AND NOT EXISTS (SELECT 1 FROM jobs WHERE library_id=l.id)
            AND NOT EXISTS (SELECT 1 FROM automations a WHERE a.target_library_id=l.id
                OR l.id IN (SELECT value FROM json_each(a.target_library_ids_json)))",
        )
        .bind(batch)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != info.names.len() as u64 {
            tx.rollback().await?;
            return Ok(None);
        }
        sqlx::query("UPDATE tdarr_batches SET undone=1 WHERE id=?")
            .bind(batch)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        info.undone = true;
        Ok(Some(info))
    }
}
