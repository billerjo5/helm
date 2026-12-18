use super::*;
use std::collections::HashSet;

impl Database {
    /// Protect by basename across aliases. A matching name in another cache
    /// can only make cleanup more conservative.
    pub async fn cache_reservations(&self) -> Result<(HashSet<String>, HashSet<String>)> {
        let mut tx = self.pool.begin().await?;
        let paths: Vec<String> = sqlx::query_scalar(
            "SELECT staged_cache_path FROM media_files WHERE staged_cache_path IS NOT NULL
             UNION ALL SELECT working_cache_path FROM flow_handoffs
               WHERE working_cache_path IS NOT NULL AND status IN ('running','waiting')
             UNION ALL SELECT abs_path FROM media_files WHERE file_name LIKE 'helm-%'
             UNION ALL SELECT output_path FROM media_files WHERE output_path LIKE '%helm-%'
             UNION ALL SELECT quarantined_path FROM media_files WHERE quarantined_path LIKE '%helm-%'")
             .fetch_all(&mut *tx).await?;
        let active: Vec<String> =
            sqlx::query_scalar("SELECT id FROM jobs WHERE status IN ('queued','running')")
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok((
            paths
                .iter()
                .filter_map(|p| Path::new(p).file_name()?.to_str().map(str::to_lowercase))
                .collect(),
            active.into_iter().collect(),
        ))
    }
}
