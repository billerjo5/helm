use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::str::FromStr;

mod automation_history;
mod cache;
mod file_selection;
pub use file_selection::*;
mod library_maintenance;
mod library_status;
mod tdarr;
pub use tdarr::ImportBatch;
mod access;
mod dashboards;
pub use dashboards::*;
mod performance;
pub use performance::*;
mod phase4;
mod storage;
pub use access::{is_reserved_internal_key_name, SessionAuthRecord};
pub use library_maintenance::*;
pub use library_status::*;
pub use storage::*;

use anyhow::{Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use helm_core::*;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

#[derive(Debug)]
pub struct FlowEditConflict;

impl std::fmt::Display for FlowEditConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This Flow changed since you opened it. Duplicate your draft or reload the latest revision.")
    }
}
impl std::error::Error for FlowEditConflict {}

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

fn normalize_staged_sha256(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid staged output SHA-256 fingerprint"
    );
    Ok(trimmed.to_ascii_lowercase())
}

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
    // Dispatch is serialized by WorkerManager. Previews take a read-only snapshot.
    queue_rotations: std::sync::Arc<std::sync::Mutex<HashMap<(bool, i32), QueueRotation>>>,
}

#[derive(Debug, Clone, Default)]
pub struct JobListFilter {
    pub limit: i64,
    pub offset: i64,
    pub status: Option<String>,
    pub file_id: Option<String>,
    pub library_id: Option<String>,
    pub job_type: Option<String>,
    pub node_id: Option<String>,
    pub include_hidden: bool,
}

#[derive(Debug, Clone, Default)]
pub struct JobDeleteFilter {
    pub job_ids: Option<Vec<String>>,
    pub status: Option<String>,
    pub library_id: Option<String>,
    pub job_type: Option<String>,
    pub before: Option<String>,
    pub remove_stats: bool,
}

#[derive(Debug, Clone, Default)]
pub struct JobDeletePlan {
    pub deleted_ids: Vec<String>,
    pub skipped_running: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct FileQuery {
    pub library_id: Option<String>,
    pub status: Option<String>,
    pub health_status: Option<String>,
    pub audio_codec: Option<String>,
    pub min_bitrate_bps: Option<i64>,
    pub max_bitrate_bps: Option<i64>,
    pub min_duration_secs: Option<i64>,
    pub max_duration_secs: Option<i64>,
    pub search: Option<String>,
    pub video_codec: Option<String>,
    pub container: Option<String>,
    pub hdr: Option<String>,
    pub audio_language: Option<String>,
    pub min_audio_channels: Option<i64>,
    pub max_audio_channels: Option<i64>,
    pub closed_captions: Option<bool>,
    pub min_height: Option<i64>,
    pub max_height: Option<i64>,
    pub min_size_bytes: Option<i64>,
    pub max_size_bytes: Option<i64>,
    pub path_prefix: Option<String>,
    pub quarantined: Option<bool>,
    pub sort_by: Option<String>,
    pub sort_dir: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

/// Search in bounded batches without decoding full job metrics for non-matches.
pub struct LogCandidate {
    pub id: String,
    pub started_at: String,
    pub file_name: String,
    pub error_summary: Option<String>,
    pub command_preview: Option<String>,
    pub has_report: bool,
}

enum SqlBind {
    Text(String),
    Int(i64),
}

fn escape_like_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn queue_order_sql(order: QueueOrder, prefix: &str, use_file_priority: bool) -> String {
    use QueueOrder::*;
    let p = prefix;
    // Only static expressions reach ORDER BY. A final unique key keeps pagination
    // stable even when several files share a timestamp or lack probe metadata.
    let sort = match order {
        NoSort => format!("{p}rowid"),
        OldestFirst => format!("{p}created_at"),
        NewestFirst => format!("{p}created_at DESC"),
        LargestFirst => format!("{p}size_bytes DESC, {p}created_at"),
        SmallestFirst => format!("{p}size_bytes, {p}created_at"),
        PathAsc => format!("{p}relative_path COLLATE NOCASE"),
        PathDesc => format!("{p}relative_path COLLATE NOCASE DESC"),
        BitrateDesc => format!("{p}bitrate_bps DESC NULLS LAST, {p}size_bytes DESC"),
        BitrateAsc => format!("{p}bitrate_bps ASC NULLS LAST, {p}size_bytes"),
        ModifiedNewest => format!("{p}mtime_ms DESC"),
        ModifiedOldest => format!("{p}mtime_ms"),
        CreatedNewest => format!("{p}source_created_ms DESC NULLS LAST"),
        CreatedOldest => format!("{p}source_created_ms ASC NULLS LAST"),
        FilenameAsc => format!("{p}file_name COLLATE NOCASE"),
        FilenameDesc => format!("{p}file_name COLLATE NOCASE DESC"),
        ContainerAsc => format!("{p}extension COLLATE NOCASE"),
        ContainerDesc => format!("{p}extension COLLATE NOCASE DESC"),
        VideoCodecAsc => format!("NULLIF({p}video_codec,'') COLLATE NOCASE ASC NULLS LAST"),
        VideoCodecDesc => format!("NULLIF({p}video_codec,'') COLLATE NOCASE DESC NULLS LAST"),
        AudioCodecAsc => format!("NULLIF(json_extract({p}audio_codecs_json,'$[0]'),'') COLLATE NOCASE ASC NULLS LAST"),
        AudioCodecDesc => format!("NULLIF(json_extract({p}audio_codecs_json,'$[0]'),'') COLLATE NOCASE DESC NULLS LAST"),
        DurationAsc => format!("{p}duration_secs ASC NULLS LAST"),
        DurationDesc => format!("{p}duration_secs DESC NULLS LAST"),
        ResolutionAsc => format!("({p}video_width * {p}video_height) ASC NULLS LAST"),
        ResolutionDesc => format!("({p}video_width * {p}video_height) DESC NULLS LAST"),
    };
    if use_file_priority {
        format!("{p}queue_priority DESC, {sort}, {p}id")
    } else {
        format!("{sort}, {p}id")
    }
}

type QueueGroups = BTreeMap<(QueueOrder, Option<String>), Vec<String>>;

/// Partition `(library_id, priority, effective_queue_order)` into deterministic priority tiers
/// (highest priority first), grouped by effective `QueueOrder` within each tier.
/// Shared by both worker claim scheduling and `list_files(sortBy=queue_order)`.
fn partition_libraries_by_priority_and_order(
    libraries: &[(String, i32, QueueOrder)],
    alternate: bool,
) -> BTreeMap<Reverse<i32>, QueueGroups> {
    let mut tiers: BTreeMap<Reverse<i32>, QueueGroups> = BTreeMap::new();
    for (lib_id, prio, order) in libraries {
        tiers
            .entry(Reverse(*prio))
            .or_default()
            .entry((*order, alternate.then(|| lib_id.clone())))
            .or_default()
            .push(lib_id.clone());
    }
    tiers
}

/// Choose the least recently served eligible library. A claim on a disjoint
/// pool must not undo the progress of a worker serving other libraries.
#[derive(Clone, Default)]
struct QueueRotation {
    sequence: u64,
    served: HashMap<String, u64>,
}

impl QueueRotation {
    fn record(&mut self, library: String) {
        self.sequence += 1;
        self.served.insert(library, self.sequence);
    }
}
struct QueueHead {
    id: String,
    library_id: String,
    priority: i32,
    created: String,
}

impl QueueHead {
    fn rank<'a>(&'a self, rotation: Option<&QueueRotation>, use_priority: bool) -> (Reverse<i32>, u64, &'a str, &'a str) {
        let priority = Reverse(if use_priority { self.priority } else { 0 });
        match rotation {
            Some(r) => (priority, r.served.get(&self.library_id).copied().unwrap_or(0), &self.library_id, &self.id),
            None => (priority, 0, &self.created, &self.id),
        }
    }
}

fn claim_filter(health: bool) -> &'static str {
    if health {
        "health_status = 'queued' AND status NOT IN ('processing', 'hold') AND quarantined_path IS NULL AND intake_since_ms IS NULL"
    } else {
        "status = 'queued' AND quarantined_path IS NULL AND intake_since_ms IS NULL AND id NOT IN (SELECT file_id FROM flow_handoffs WHERE status IN ('waiting', 'running')) AND id NOT IN (SELECT file_id FROM automation_run_items WHERE status IN ('queued', 'running', 'handed_off'))"
    }
}

pub fn normalize_language_filter_code(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let base = trimmed.split(['-', '_']).next().unwrap_or("").trim();
    match base {
        "en" => "eng".into(),
        "es" => "spa".into(),
        "fr" => "fra".into(),
        "de" => "deu".into(),
        "it" => "ita".into(),
        "pt" => "por".into(),
        "ja" => "jpn".into(),
        "ko" => "kor".into(),
        "zh" => "zho".into(),
        "ru" => "rus".into(),
        "nl" => "nld".into(),
        "pl" => "pol".into(),
        "sv" => "swe".into(),
        "no" => "nor".into(),
        "da" => "dan".into(),
        "fi" => "fin".into(),
        "tr" => "tur".into(),
        "ar" => "ara".into(),
        "hi" => "hin".into(),
        "cs" => "ces".into(),
        "hu" => "hun".into(),
        "ro" => "ron".into(),
        "el" => "ell".into(),
        "he" => "heb".into(),
        "th" => "tha".into(),
        "vi" => "vie".into(),
        "uk" => "ukr".into(),
        "ger" => "deu".into(),
        "fre" => "fra".into(),
        "chi" => "zho".into(),
        "dut" => "nld".into(),
        "cze" => "ces".into(),
        "rum" => "ron".into(),
        "gre" => "ell".into(),
        other => other.to_string(),
    }
}

fn extract_track_metadata_from_probe(
    probe_json: Option<&serde_json::Value>,
) -> (Vec<String>, Option<i64>, bool) {
    let Some(streams) = probe_json
        .and_then(|v| v.get("streams"))
        .and_then(|s| s.as_array())
    else {
        return (Vec::new(), None, false);
    };

    let mut langs: Vec<String> = Vec::new();
    let mut max_channels: Option<i64> = None;
    let mut has_cc = false;

    for s in streams {
        let ctype = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
        match ctype {
            "audio" => {
                if let Some(ch) = s.get("channels").and_then(|v| v.as_i64()) {
                    if ch > 0 {
                        max_channels = Some(max_channels.map_or(ch, |m| m.max(ch)));
                    }
                }
                if let Some(raw_lang) = s
                    .get("tags")
                    .and_then(|t| t.get("language").or_else(|| t.get("LANGUAGE")))
                    .and_then(|v| v.as_str())
                {
                    let norm = normalize_language_filter_code(raw_lang);
                    if !norm.is_empty() && !langs.contains(&norm) {
                        langs.push(norm);
                    }
                }
            }
            "video" => {
                let cc_num = s
                    .get("closed_captions")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let cc_bool = s
                    .get("closed_captions")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if cc_num > 0 || cc_bool {
                    has_cc = true;
                }
            }
            "subtitle" => {
                let cname = s
                    .get("codec_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(cname.as_str(), "eia_608" | "cea_608" | "cea_708" | "cc_dec") {
                    has_cc = true;
                }
            }
            _ => {}
        }
    }
    langs.sort();
    (langs, max_channels, has_cc)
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
    /// A binary can reopen the running database only if it understands every
    /// applied migration, including the checksums SQLx verifies at startup.
    pub fn schema_fingerprint() -> String {
        let mut digest = Sha256::new();
        for migration in sqlx::migrate!("./migrations").iter() {
            digest.update(migration.version.to_be_bytes());
            digest.update(migration.checksum.as_ref());
        }
        hex::encode(digest.finalize())
    }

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

        let db = Self { pool, queue_rotations: Default::default() };
        if let Err(err) = db.backfill_track_filter_metadata().await {
            tracing::warn!(%err, "Track filter metadata backfill failed");
        }
        Ok(db)
    }

    pub async fn backfill_track_filter_metadata(&self) -> Result<()> {
        let already_done = self
            .get_setting("track_metadata_backfill_v1")
            .await?
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if already_done {
            return Ok(());
        }

        const BATCH_SIZE: i64 = 200;
        let mut cursor = String::new();
        loop {
            let rows: Vec<(String, String)> = sqlx::query_as(
                r#"
                SELECT id, probe_json FROM media_files
                WHERE id > ?
                  AND probe_json IS NOT NULL
                  AND max_audio_channels IS NULL
                  AND audio_languages_json = '[]'
                  AND has_closed_captions = 0
                ORDER BY id ASC
                LIMIT ?
                "#,
            )
            .bind(&cursor)
            .bind(BATCH_SIZE)
            .fetch_all(&self.pool)
            .await?;

            if rows.is_empty() {
                break;
            }
            let last_id = rows.last().map(|(id, _)| id.clone()).unwrap_or_default();
            let mut tx = self.pool.begin().await?;
            for (id, raw) in &rows {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
                    let (langs, max_ch, has_cc) = extract_track_metadata_from_probe(Some(&parsed));
                    if !langs.is_empty() || max_ch.is_some() || has_cc {
                        sqlx::query(
                            "UPDATE media_files SET audio_languages_json = ?, max_audio_channels = ?, has_closed_captions = ? WHERE id = ?",
                        )
                        .bind(serde_json::to_string(&langs)?)
                        .bind(max_ch)
                        .bind(if has_cc { 1i64 } else { 0i64 })
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
            }
            tx.commit().await?;
            cursor = last_id;
            if (rows.len() as i64) < BATCH_SIZE {
                break;
            }
        }

        self.set_setting("track_metadata_backfill_v1", &serde_json::json!(true))
            .await?;
        Ok(())
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn db_status_report(&self) -> Result<serde_json::Value> {
        const TABLES: &[&str] = &[
            "libraries",
            "media_files",
            "jobs",
            "nodes",
            "flows",
            "automations",
            "automation_runs",
            "plugins",
            "integrations",
            "users",
            "api_keys",
            "settings",
            "config_revisions",
            "storage_changes",
        ];
        let mut collections = Vec::with_capacity(TABLES.len());
        for &table in TABLES {
            let query = format!("SELECT COUNT(*) FROM {table}");
            let count: i64 = sqlx::query_scalar(&query)
                .fetch_one(&self.pool)
                .await
                .unwrap_or(-1);
            collections.push(serde_json::json!({
                "collection": table,
                "ready": count >= 0,
                "count": count,
            }));
        }
        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&self.pool)
            .await
            .unwrap_or_else(|_| "unknown".into());
        let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
            .fetch_one(&self.pool)
            .await
            .unwrap_or(0);
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&self.pool)
            .await
            .unwrap_or(0);
        let migrations_applied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&self.pool)
            .await
            .unwrap_or(0);
        Ok(serde_json::json!({
            "ok": true,
            "engine": "sqlite",
            "journalMode": journal_mode,
            "pageCount": page_count,
            "pageSize": page_size,
            "dbSizeBytes": page_count.saturating_mul(page_size),
            "migrationsApplied": migrations_applied,
            "collections": collections,
        }))
    }

    pub async fn db_smoke_report(&self) -> Result<serde_json::Value> {
        const TABLES: &[&str] = &[
            "libraries",
            "media_files",
            "jobs",
            "nodes",
            "flows",
            "automations",
            "plugins",
            "integrations",
            "users",
            "api_keys",
            "settings",
            "config_revisions",
            "storage_changes",
        ];
        let quick_check: String = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_one(&self.pool)
            .await?;
        let mig_rows = sqlx::query(
            "SELECT version, description, success FROM _sqlx_migrations ORDER BY version ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut failed_migrations = Vec::new();
        let mut latest_version: Option<i64> = None;
        let mut latest_description: Option<String> = None;
        for row in &mig_rows {
            let ver: i64 = row.get("version");
            let desc: String = row.get("description");
            let ok: bool = row.get("success");
            if !ok {
                failed_migrations.push(ver);
            }
            latest_version = Some(ver);
            latest_description = Some(desc);
        }
        let mut tables_verified = Vec::new();
        let mut missing_tables = Vec::new();
        for &table in TABLES {
            let exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&self.pool)
            .await
            .unwrap_or(0);
            if exists > 0 {
                tables_verified.push(table);
            } else {
                missing_tables.push(table);
            }
        }
        let ok = quick_check.eq_ignore_ascii_case("ok")
            && failed_migrations.is_empty()
            && missing_tables.is_empty();
        Ok(serde_json::json!({
            "ok": ok,
            "integrity": quick_check,
            "migrationsApplied": mig_rows.len(),
            "failedMigrations": failed_migrations,
            "latestVersion": latest_version,
            "latestDescription": latest_description,
            "tablesVerified": tables_verified,
            "missingTables": missing_tables,
        }))
    }

    pub async fn backup_to(&self, dest: &Path) -> Result<u64> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = dest.with_extension("db.tmp");
        let _ = std::fs::remove_file(&tmp);
        let sql = format!(
            "VACUUM INTO '{}'",
            tmp.to_string_lossy().replace('\'', "''")
        );
        if let Err(err) = sqlx::query(&sql).execute(&self.pool).await {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp, dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0))
    }

    pub async fn recover_stale_processing(&self) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        // First restore any files owned by interrupted automation items back to their pre-claim
        // status (e.g. 'error' for an errors-scope automation) BEFORE the generic reset to 'queued',
        // so retrying an errors-scope automation does not lose eligibility or get hijacked by normal queue.
        let r0 = sqlx::query(
            r#"
            UPDATE media_files
            SET status = (
                SELECT CASE
                    WHEN i.previous_file_status IN ('queued', 'completed', 'skipped', 'error')
                    THEN i.previous_file_status
                    ELSE 'queued'
                END
                FROM automation_run_items i
                WHERE i.file_id = media_files.id
                  AND i.status = 'running'
                  AND NOT EXISTS (
                      SELECT 1 FROM flow_handoffs h
                      WHERE h.automation_item_id = i.id
                        AND h.status IN ('waiting', 'running')
                  )
                ORDER BY i.updated_at DESC
                LIMIT 1
            ),
            updated_at = ?
            WHERE status = 'processing'
              AND EXISTS (
                  SELECT 1 FROM automation_run_items i
                  WHERE i.file_id = media_files.id
                    AND i.status = 'running'
                    AND NOT EXISTS (
                        SELECT 1 FROM flow_handoffs h
                        WHERE h.automation_item_id = i.id
                          AND h.status IN ('waiting', 'running')
                    )
              )
            "#,
        )
        .bind(&now)
        .execute(&self.pool)
        .await?;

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

        // Re-queue interrupted automation run items ONLY when not owned by an active mid-flow handoff,
        // marking retried = 1 so interrupted retries remain claimable even on pre-0019 rows.
        let r3 = sqlx::query(
            r#"
            UPDATE automation_run_items
            SET status = 'queued', job_id = NULL, retried = 1, updated_at = ?
            WHERE status = 'running'
              AND NOT EXISTS (
                  SELECT 1 FROM flow_handoffs h
                  WHERE h.automation_item_id = automation_run_items.id
                    AND h.status IN ('waiting', 'running')
              )
            "#,
        )
        .bind(&now)
        .execute(&self.pool)
        .await?;

        // Re-queue interrupted mid-flow worker handoffs back to waiting.
        let r4 = sqlx::query(
            "UPDATE flow_handoffs SET status = 'waiting', updated_at = ? WHERE status = 'running'",
        )
        .bind(&now)
        .execute(&self.pool)
        .await?;

        // At startup no synchronous automation is executing in-process, so finalize ALL 'running'
        // automation runs that have zero queued/running/handed_off items (including crashed sync runs).
        self.reconcile_orphaned_automation_runs(true).await?;

        Ok(r0.rows_affected()
            + r1.rows_affected()
            + r2.rows_affected()
            + r3.rows_affected()
            + r4.rows_affected())
    }

    /// Reconcile `automation_runs` stuck in `'running'` after all of their items were resolved or
    /// cascade-deleted. Pass `include_synchronous = false` during live operation so active
    /// synchronous actions (`total_files = 0`, e.g. scan/health/requeue/backup) are never
    /// prematurely finalized while still executing; pass `true` only during startup crash recovery.
    pub async fn reconcile_orphaned_automation_runs(&self, include_synchronous: bool) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        let sync_guard = if include_synchronous {
            ""
        } else {
            " AND total_files > 0"
        };
        let sql = format!(
            r#"
            UPDATE automation_runs
            SET status = CASE WHEN failed_files > 0 THEN 'error' ELSE 'ok' END,
                message = CASE
                    WHEN message = '' THEN 'Completed (all pending items resolved or removed)'
                    ELSE message
                END,
                finished_at = COALESCE(finished_at, ?)
            WHERE status = 'running'{sync_guard}
              AND NOT EXISTS (
                  SELECT 1 FROM automation_run_items i
                  WHERE i.run_id = automation_runs.id
                    AND i.status IN ('queued', 'running', 'handed_off')
              )
            "#
        );
        let res = sqlx::query(&sql)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    // ─── Libraries ───────────────────────────────────────────────────────────

    pub async fn list_libraries(&self) -> Result<Vec<Library>> {
        let rows = sqlx::query("SELECT * FROM libraries ORDER BY priority DESC, created_at ASC")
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
        let mut tx = self.pool.begin().await?;
        let lib = Self::create_library_tx(&mut tx, req).await?;
        tx.commit().await?;
        Ok(lib)
    }

    async fn create_library_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        req: CreateLibraryRequest,
    ) -> Result<Library> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let schedule = if req.schedule.len() == 168 {
            req.schedule
        } else {
            default_schedule()
        };
        let health_policy = req.health_check_policy.unwrap_or_else(|| {
            HealthCheckPolicy::from_legacy(req.health_check_mode, req.health_check_gpu)
        });
        let health_check_mode = health_policy.effective_mode();
        let health_check_gpu = health_policy.effective_gpu();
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
            intake_delay_secs: req.intake_delay_secs,
            skip_hardlinks: req.skip_hardlinks,
            scan_on_start: req.scan_on_start,
            scanner_threads: req.scanner_threads,
            paused: req.paused,
            staging_mode: req.staging_mode,
            max_staged_files: req.max_staged_files,
            min_cache_free_mib: req.min_cache_free_mib,
            staging_auto_expire_hours: req.staging_auto_expire_hours.min(8760),
            staging_expire_action: req.staging_expire_action,
            quarantine_dir: req
                .quarantine_dir
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            auto_quarantine_corrupted: req.auto_quarantine_corrupted,
            schedule,
            health_check_mode,
            health_check_gpu,
            health_check_policy: Some(health_policy),
            transcode_profile: req.transcode_profile,
            flow_id: req.flow_id,
            priority: req.priority.clamp(-1000, 1000),
            queue_order: req.queue_order,
            required_node_tags: normalize_node_tags(req.required_node_tags),
            variables: sanitize_variables(req.variables),
            created_at: now.clone(),
            updated_at: now,
        };

        sqlx::query(
            r#"
            INSERT INTO libraries (
                id, name, source_paths_json, cache_dir, output_dir,
                container_filter_json, exclude_patterns_json,
                folder_watch, scan_interval_secs, intake_delay_secs, skip_hardlinks,
                scan_on_start, scanner_threads, paused, staging_mode,
                max_staged_files, min_cache_free_mib, staging_auto_expire_hours, staging_expire_action,
                quarantine_dir, auto_quarantine_corrupted,
                schedule_json, health_check_mode, health_check_gpu, health_check_policy_json, transcode_profile_json, flow_id,
                priority, queue_order, required_node_tags_json, variables_json, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
        .bind(lib.intake_delay_secs)
        .bind(lib.skip_hardlinks)
        .bind(lib.scan_on_start)
        .bind(lib.scanner_threads)
        .bind(if lib.paused { 1i64 } else { 0i64 })
        .bind(if lib.staging_mode { 1i64 } else { 0i64 })
        .bind(lib.max_staged_files)
        .bind(lib.min_cache_free_mib)
        .bind(lib.staging_auto_expire_hours as i64)
        .bind(lib.staging_expire_action.as_str())
        .bind(&lib.quarantine_dir)
        .bind(if lib.auto_quarantine_corrupted { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&lib.schedule)?)
        .bind(lib.health_check_mode.as_str())
        .bind(if lib.health_check_gpu { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&lib.effective_health_policy())?)
        .bind(serde_json::to_string(&lib.transcode_profile)?)
        .bind(&lib.flow_id)
        .bind(lib.priority)
        .bind(lib.queue_order.map(|q| q.as_str()))
        .bind(serde_json::to_string(&lib.required_node_tags)?)
        .bind(serde_json::to_string(&lib.variables)?)
        .bind(&lib.created_at)
        .bind(&lib.updated_at)
        .execute(&mut **tx)
        .await?;

        let snap = serde_json::to_string(&lib)?;
        record_config_revision_tx(
            tx,
            ConfigEntityType::Library,
            &lib.id,
            &lib.name,
            "Created library",
            &snap,
            &lib.created_at,
        )
        .await?;

        Ok(lib)
    }

    pub async fn update_library(&self, id: &str, req: UpdateLibraryRequest) -> Result<Option<Library>> {
        self.update_library_with_summary(id, req, None).await
    }

    pub async fn update_library_with_summary(
        &self,
        id: &str,
        req: UpdateLibraryRequest,
        custom_summary: Option<&str>,
    ) -> Result<Option<Library>> {
        let mut libs = self.update_libraries_atomically(vec![(id.to_owned(), req)], custom_summary).await?;
        Ok(libs.pop())
    }

    /// The server holds all affected scan locks and the worker state lock through validation
    /// and commit. A missing destination rolls back the entire batch, including its history.
    pub async fn update_libraries_atomically(
        &self,
        updates: Vec<(String, UpdateLibraryRequest)>,
        custom_summary: Option<&str>,
    ) -> Result<Vec<Library>> {
        let mut tx = self.pool.begin().await?;
        let mut results = Vec::with_capacity(updates.len());
        for (id, req) in updates {
            let Some(row) = sqlx::query("SELECT * FROM libraries WHERE id = ?")
                .bind(&id).fetch_optional(&mut *tx).await? else {
                return Ok(Vec::new());
            };
            results.push(Self::update_library_tx(&mut tx, row_to_library(&row)?, req, custom_summary).await?);
        }
        tx.commit().await?;
        Ok(results)
    }

    async fn update_library_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        before: Library,
        req: UpdateLibraryRequest,
        custom_summary: Option<&str>,
    ) -> Result<Library> {
        let id = &before.id;
        let mut lib = before.clone();

        if let Some(v) = req.name { lib.name = v; }
        if let Some(v) = req.source_paths { lib.source_paths = v; }
        if let Some(v) = req.cache_dir { lib.cache_dir = v; }
        if let Some(v) = req.output_dir { lib.output_dir = v; }
        if let Some(v) = req.container_filter { lib.container_filter = v; }
        if let Some(v) = req.exclude_patterns { lib.exclude_patterns = v; }
        if let Some(v) = req.folder_watch { lib.folder_watch = v; }
        let intake_changed = req.intake_delay_secs.is_some_and(|v| v != lib.intake_delay_secs)
            || req.skip_hardlinks.is_some_and(|v| v != lib.skip_hardlinks);
        if let Some(v) = req.intake_delay_secs { lib.intake_delay_secs = v; }
        if let Some(v) = req.skip_hardlinks { lib.skip_hardlinks = v; }
        if let Some(v) = req.scan_on_start { lib.scan_on_start = v; }
        if let Some(v) = req.scanner_threads { lib.scanner_threads = v; }
        if let Some(v) = req.scan_interval_secs { lib.scan_interval_secs = v; }
        if let Some(v) = req.paused { lib.paused = v; }
        if let Some(v) = req.staging_mode { lib.staging_mode = v; }
        if let Some(v) = req.max_staged_files { lib.max_staged_files = v; }
        if let Some(v) = req.min_cache_free_mib { lib.min_cache_free_mib = v; }
        if let Some(v) = req.staging_auto_expire_hours {
            lib.staging_auto_expire_hours = v.min(8760);
        }
        if let Some(v) = req.staging_expire_action {
            lib.staging_expire_action = v;
        }
        if let Some(v) = req.quarantine_dir {
            lib.quarantine_dir = v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        }
        if let Some(v) = req.auto_quarantine_corrupted {
            lib.auto_quarantine_corrupted = v;
        }
        if let Some(v) = req.schedule {
            if v.len() == 168 {
                lib.schedule = v;
            }
        }
        let mut health_policy = lib.effective_health_policy();
        if let Some(v) = req.health_check_policy {
            health_policy = v;
        } else if req.health_check_mode.is_some() || req.health_check_gpu.is_some() {
            health_policy.apply_legacy_patch(req.health_check_mode, req.health_check_gpu);
        }
        lib.health_check_mode = health_policy.effective_mode();
        lib.health_check_gpu = health_policy.effective_gpu();
        lib.health_check_policy = Some(health_policy);
        if let Some(v) = req.transcode_profile { lib.transcode_profile = v; }
        if let Some(v) = req.flow_id { lib.flow_id = v; }
        if let Some(v) = req.priority { lib.priority = v.clamp(-1000, 1000); }
        if let Some(v) = req.queue_order { lib.queue_order = v; }
        if let Some(v) = req.required_node_tags { lib.required_node_tags = normalize_node_tags(v); }
        if let Some(v) = req.variables { lib.variables = sanitize_variables(v); }
        lib.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE libraries SET
                name = ?, source_paths_json = ?, cache_dir = ?, output_dir = ?,
                container_filter_json = ?, exclude_patterns_json = ?,
                folder_watch = ?, scan_interval_secs = ?, intake_delay_secs = ?, skip_hardlinks = ?,
                scan_on_start = ?, scanner_threads = ?, paused = ?, staging_mode = ?,
                max_staged_files = ?, min_cache_free_mib = ?,
                staging_auto_expire_hours = ?, staging_expire_action = ?,
                quarantine_dir = ?, auto_quarantine_corrupted = ?,
                schedule_json = ?, health_check_mode = ?, health_check_gpu = ?, health_check_policy_json = ?, transcode_profile_json = ?,
                flow_id = ?, priority = ?, queue_order = ?, required_node_tags_json = ?, variables_json = ?, updated_at = ?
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
        .bind(lib.intake_delay_secs)
        .bind(lib.skip_hardlinks)
        .bind(lib.scan_on_start)
        .bind(lib.scanner_threads)
        .bind(if lib.paused { 1i64 } else { 0i64 })
        .bind(if lib.staging_mode { 1i64 } else { 0i64 })
        .bind(lib.max_staged_files)
        .bind(lib.min_cache_free_mib)
        .bind(lib.staging_auto_expire_hours as i64)
        .bind(lib.staging_expire_action.as_str())
        .bind(&lib.quarantine_dir)
        .bind(if lib.auto_quarantine_corrupted { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&lib.schedule)?)
        .bind(lib.health_check_mode.as_str())
        .bind(if lib.health_check_gpu { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&lib.effective_health_policy())?)
        .bind(serde_json::to_string(&lib.transcode_profile)?)
        .bind(&lib.flow_id)
        .bind(lib.priority)
        .bind(lib.queue_order.map(|q| q.as_str()))
        .bind(serde_json::to_string(&lib.required_node_tags)?)
        .bind(serde_json::to_string(&lib.variables)?)
        .bind(&lib.updated_at)
        .bind(&lib.id)
        .execute(&mut **tx)
        .await?;

        if intake_changed {
            sqlx::query("UPDATE media_files SET intake_check_ms = 0 WHERE library_id = ? AND intake_since_ms IS NOT NULL")
                .bind(id).execute(&mut **tx).await?;
        }

        let before_snap = serde_json::to_string(&before)?;
        ensure_baseline_revision_tx(
            tx,
            ConfigEntityType::Library,
            &before.id,
            &before.name,
            &before_snap,
            &before.updated_at,
        )
        .await?;
        let summary = custom_summary
            .map(str::to_string)
            .unwrap_or_else(|| summarize_library_diff(&before, &lib));
        let after_snap = serde_json::to_string(&lib)?;
        record_config_revision_tx(
            tx,
            ConfigEntityType::Library,
            &lib.id,
            &lib.name,
            &summary,
            &after_snap,
            &lib.updated_at,
        )
        .await?;
        Ok(lib)
    }

    pub async fn restore_library_snapshot(
        &self,
        id: &str,
        snapshot: &Library,
        restored_from_rev: i64,
    ) -> Result<Option<Library>> {
        let req = UpdateLibraryRequest {
            name: Some(snapshot.name.clone()),
            source_paths: Some(snapshot.source_paths.clone()),
            cache_dir: Some(snapshot.cache_dir.clone()),
            output_dir: Some(snapshot.output_dir.clone()),
            container_filter: Some(snapshot.container_filter.clone()),
            exclude_patterns: Some(snapshot.exclude_patterns.clone()),
            folder_watch: Some(snapshot.folder_watch),
            scan_interval_secs: Some(snapshot.scan_interval_secs),
            intake_delay_secs: Some(snapshot.intake_delay_secs),
            skip_hardlinks: Some(snapshot.skip_hardlinks),
            scan_on_start: Some(snapshot.scan_on_start),
            scanner_threads: Some(snapshot.scanner_threads),
            paused: Some(snapshot.paused),
            staging_mode: Some(snapshot.staging_mode),
            max_staged_files: Some(snapshot.max_staged_files),
            min_cache_free_mib: Some(snapshot.min_cache_free_mib),
            staging_auto_expire_hours: Some(snapshot.staging_auto_expire_hours),
            staging_expire_action: Some(snapshot.staging_expire_action),
            quarantine_dir: Some(snapshot.quarantine_dir.clone()),
            auto_quarantine_corrupted: Some(snapshot.auto_quarantine_corrupted),
            schedule: Some(snapshot.schedule.clone()),
            health_check_mode: Some(snapshot.health_check_mode),
            health_check_gpu: Some(snapshot.health_check_gpu),
            health_check_policy: Some(snapshot.effective_health_policy()),
            transcode_profile: Some(snapshot.transcode_profile.clone()),
            flow_id: Some(snapshot.flow_id.clone()),
            priority: Some(snapshot.priority),
            queue_order: Some(snapshot.queue_order),
            required_node_tags: Some(snapshot.required_node_tags.clone()),
            variables: Some(snapshot.variables.clone()),
        };
        let label = format!("Restored from revision #{restored_from_rev}");
        self.update_library_with_summary(id, req, Some(&label)).await
    }

    pub async fn has_quarantined_files(&self, library_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM media_files WHERE library_id = ? AND quarantined_path IS NOT NULL)",
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn delete_library(&self, id: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        // Capture legacy records that predate revision history as well.
        if let Some(row) = sqlx::query("SELECT * FROM libraries WHERE id = ?")
            .bind(id).fetch_optional(&mut *tx).await? {
            let snapshot = row_to_library(&row)?;
            record_config_revision_tx(&mut tx, ConfigEntityType::Library, id, &snapshot.name,
                "Deleted", &serde_json::to_string(&snapshot)?, &Utc::now().to_rfc3339()).await?;
        }
        let res = sqlx::query("DELETE FROM libraries WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if res.rows_affected() > 0 {
            let _ = self.reconcile_orphaned_automation_runs(false).await;
        }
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
        self.save_scan(input, None, None).await
    }

    pub async fn save_scan(
        &self,
        input: UpsertScannedFile,
        hold: Option<IntakeHold>,
        source_created_ms: Option<i64>,
    ) -> Result<(MediaFile, bool)> {
        let now = Utc::now().to_rfc3339();
        let (audio_languages, max_audio_channels, has_closed_captions) =
            extract_track_metadata_from_probe(input.probe_json.as_ref());
        let audio_languages_json = serde_json::to_string(&audio_languages)?;
        if let Some(existing) = self.get_file_by_path(&input.abs_path).await? {
            anyhow::ensure!(
                existing.library_id == input.library_id,
                "Path belongs to a different library"
            );
            if let Some(hold) = hold {
                self.defer_intake(&existing.id, input.size_bytes, input.mtime_ms, hold, None)
                    .await?;
                return Ok((
                    self.get_file(&existing.id)
                        .await?
                        .context("File removed during scan")?,
                    false,
                ));
            }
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
                    original_size_bytes = CASE WHEN intake_since_ms IS NOT NULL AND probe_json IS NULL
                        THEN ? ELSE original_size_bytes END,
                    size_bytes = ?, mtime_ms = ?, source_created_ms = ?,
                    intake_since_ms = NULL, intake_links = NULL, intake_check_ms = NULL, intake_changed = 0, intake_retry = 0,
                    status = CASE
                        WHEN intake_since_ms IS NOT NULL AND ? = 0 AND status = 'queued' THEN 'error'
                        WHEN ? = 1 AND (size_bytes != ? OR mtime_ms != ? OR intake_changed = 1) AND status = 'error'
                        THEN ?
                        ELSE status
                    END,
                    health_status = CASE
                        WHEN intake_since_ms IS NOT NULL AND ? = 0 AND health_status = 'queued' THEN 'error'
                        WHEN ? = 1 AND (size_bytes != ? OR mtime_ms != ? OR intake_changed = 1) AND health_status IN ('error', 'corrupted')
                        THEN ?
                        ELSE health_status
                    END,
                    last_error = CASE
                        WHEN ? = 1 AND (size_bytes != ? OR mtime_ms != ? OR intake_changed = 1) AND (status = 'error' OR health_status IN ('error', 'corrupted'))
                        THEN NULL
                        ELSE last_error
                    END,
                    container = ?, video_codec = ?, video_width = ?, video_height = ?,
                    video_bit_depth = ?, hdr_format = ?,
                    audio_codecs_json = ?, audio_languages_json = ?, max_audio_channels = ?, has_closed_captions = ?,
                    subtitle_codecs_json = ?,
                    duration_secs = ?, bitrate_bps = ?, probe_json = ?,
                    inode_key = CASE WHEN size_bytes != ? OR mtime_ms != ? OR intake_changed = 1 THEN NULL ELSE inode_key END,
                    content_hash = CASE WHEN size_bytes != ? OR mtime_ms != ? OR intake_changed = 1 THEN NULL ELSE content_hash END,
                    content_hash_mode = CASE WHEN size_bytes != ? OR mtime_ms != ? OR intake_changed = 1 THEN NULL ELSE content_hash_mode END,
                    updated_at = ?
                WHERE id = ? AND status != 'processing' AND quarantined_path IS NULL
                "#,
            )
            .bind(&input.relative_path)
            .bind(&input.file_name)
            .bind(&input.extension)
            .bind(input.size_bytes)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(source_created_ms)
            .bind(probe_ok)
            .bind(probe_ok)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(input.initial_status.as_str())
            .bind(probe_ok)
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
            .bind(&audio_languages_json)
            .bind(max_audio_channels)
            .bind(if has_closed_captions { 1i64 } else { 0i64 })
            .bind(serde_json::to_string(&input.subtitle_codecs)?)
            .bind(input.duration_secs)
            .bind(input.bitrate_bps)
            .bind(input.probe_json.as_ref().map(|v| v.to_string()))
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(input.size_bytes)
            .bind(input.mtime_ms)
            .bind(&now)
            .bind(&existing.id)
            .execute(&self.pool)
            .await?;

            let updated = self
                .get_file(&existing.id)
                .await?
                .context("File removed during scan")?;
            return Ok((updated, false));
        }

        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO media_files (
                id, library_id, abs_path, relative_path, file_name, extension,
                size_bytes, original_size_bytes, mtime_ms, source_created_ms,
                status, health_status,
                container, video_codec, video_width, video_height, video_bit_depth, hdr_format,
                audio_codecs_json, audio_languages_json, max_audio_channels, has_closed_captions,
                subtitle_codecs_json, duration_secs, bitrate_bps, probe_json,
                intake_since_ms, intake_check_ms, intake_links, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
        .bind(source_created_ms)
        .bind(input.initial_status.as_str())
        .bind(input.initial_health_status.as_str())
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
        .bind(hold.map(|h| h.since_ms))
        .bind(hold.map(|h| h.check_at_ms))
        .bind(hold.and_then(|h| h.hardlinks))
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let created = self
            .get_file(&id)
            .await?
            .context("File removed after insert")?;
        Ok((created, true))
    }

    /// Return a just-claimed job to its queue and block both queues in the same write.
    /// Ordinary scanner observations preserve the existing intent, including manual holds.
    pub async fn defer_intake(
        &self,
        id: &str,
        size: i64,
        mtime: i64,
        hold: IntakeHold,
        claim: Option<JobType>,
    ) -> Result<()> {
        let transcode = matches!(claim, Some(JobType::Transcode));
        let health = matches!(claim, Some(JobType::HealthCheck));
        sqlx::query(
            r#"UPDATE media_files SET
                intake_since_ms = ?, intake_check_ms = ?, intake_links = ?, intake_retry = ?,
                intake_changed = intake_changed OR size_bytes != ? OR mtime_ms != ?,
                size_bytes = ?, mtime_ms = ?,
                status = CASE WHEN ? THEN 'queued' ELSE status END,
                health_status = CASE WHEN ? THEN 'queued' ELSE health_status END,
                updated_at = ?
            WHERE id = ? AND quarantined_path IS NULL AND (status != 'processing' OR ?)"#,
        )
        .bind(hold.since_ms)
        .bind(hold.check_at_ms)
        .bind(hold.hardlinks)
        .bind(hold.retry)
        .bind(size)
        .bind(mtime)
        .bind(size)
        .bind(mtime)
        .bind(transcode)
        .bind(health)
        .bind(Utc::now().to_rfc3339())
        .bind(id)
        .bind(transcode)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn due_intake_files(&self) -> Result<Vec<MediaFile>> {
        let rows = sqlx::query(
            "SELECT * FROM media_files WHERE intake_since_ms IS NOT NULL
             AND intake_check_ms <= ? AND quarantined_path IS NULL AND status != 'processing'
             ORDER BY intake_check_ms LIMIT 128",
        )
        .bind(Utc::now().timestamp_millis())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    pub async fn retry_intake_later(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE media_files SET intake_retry = 1, intake_check_ms = ? WHERE id = ? AND intake_since_ms IS NOT NULL AND intake_check_ms <= ?")
            .bind(Utc::now().timestamp_millis() + 30_000).bind(id).bind(Utc::now().timestamp_millis())
            .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn list_library_file_paths(
        &self,
        library_id: &str,
    ) -> Result<Vec<(String, String, i64, i64, bool, bool, Option<i64>)>> {
        let rows = sqlx::query(
            "SELECT id, abs_path, size_bytes, mtime_ms, (quarantined_path IS NOT NULL), (intake_since_ms IS NOT NULL), source_created_ms FROM media_files WHERE library_id = ?",
        )
        .bind(library_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.get(0),
                    r.get(1),
                    r.get(2),
                    r.get(3),
                    r.get::<i64, _>(4) != 0,
                    r.get::<i64, _>(5) != 0,
                    r.get(6),
                )
            })
            .collect())
    }

    /// Reuse the directory walk on upgraded libraries. Do not re-probe files,
    /// reset decisions, or apply timestamps to media changed since discovery.
    pub async fn update_scan_creation_times(
        &self,
        entries: &[(&str, &str, i64, i64, i64)],
    ) -> Result<()> {
        sqlx::query("UPDATE media_files AS f SET source_created_ms=json_extract(e.value,'$[4]')
            FROM json_each(?) AS e WHERE f.id=json_extract(e.value,'$[0]')
              AND f.abs_path=json_extract(e.value,'$[1]')
              AND f.size_bytes=json_extract(e.value,'$[2]') AND f.mtime_ms=json_extract(e.value,'$[3]')
              AND f.quarantined_path IS NULL AND f.pending_move_json IS NULL")
            .bind(serde_json::to_string(entries)?)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_file(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM media_files WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() > 0 {
            let _ = self.reconcile_orphaned_automation_runs(false).await;
        }
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete_file_if_idle(&self, id: &str, path: &str) -> Result<bool> {
        let res = sqlx::query(&format!(
            "DELETE FROM media_files AS f WHERE id = ? AND abs_path = ?
             AND status NOT IN ('processing', 'staged') AND quarantined_path IS NULL
             AND pending_move_json IS NULL AND {}", file_selection::UNRESERVED
        ))
        .bind(id)
        .bind(path)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() > 0 {
            let _ = self.reconcile_orphaned_automation_runs(false).await;
        }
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
            "UPDATE media_files SET status = ?, last_error = ?, updated_at = ? WHERE id = ? AND status NOT IN ('processing', 'staged')",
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
            "SELECT COUNT(*) FROM media_files WHERE id != ? AND (abs_path = ? OR output_path = ? OR quarantined_path = ?)",
        )
        .bind(file_id)
        .bind(path)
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

    async fn queue_options(&self) -> Result<(bool, bool)> {
        let (alternate, use_priority): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key='alternate_libraries' AND value_json='true'),
                    NOT EXISTS(SELECT 1 FROM settings WHERE key='use_file_priority' AND value_json='false')"
        ).fetch_one(&self.pool).await?;
        Ok((alternate, use_priority))
    }

    fn queue_rotation(&self, health: bool, priority: i32) -> QueueRotation {
        self.queue_rotations.lock().unwrap().get(&(health, priority)).cloned().unwrap_or_default()
    }

    pub async fn has_pending_queue(&self, health: bool, libraries: &[String], locked: &[String]) -> Result<bool> {
        if libraries.is_empty() {
            return Ok(false);
        }
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM media_files WHERE {} AND library_id IN (SELECT value FROM json_each(?))
             AND id NOT IN (SELECT value FROM json_each(?)))", claim_filter(health)
        );
        Ok(sqlx::query_scalar(&sql)
            .bind(serde_json::to_string(libraries)?)
            .bind(serde_json::to_string(locked)?)
            .fetch_one(&self.pool).await?)
    }

    pub async fn get_global_queue_order(&self) -> Result<QueueOrder> {
        let val = self.get_setting("queue_order").await?;
        Ok(val
            .and_then(|v| v.as_str().map(QueueOrder::from_str_lossy))
            .unwrap_or(QueueOrder::OldestFirst))
    }

    fn file_predicate(query: &FileQuery) -> (String, Vec<SqlBind>) {
        let mut where_clauses = vec!["1=1".to_string()];
        let mut binds: Vec<SqlBind> = Vec::new();

        if let Some(lib_id) = &query.library_id {
            if !lib_id.is_empty() {
                where_clauses.push("f.library_id = ?".to_string());
                binds.push(SqlBind::Text(lib_id.clone()));
            }
        }
        if let Some(st) = &query.status {
            if st == "transcode_issues" {
                where_clauses.push("(f.status='error' OR (f.status='hold' AND f.transcode_issue IS NOT NULL))".into());
            } else if st == "health_issues" {
                where_clauses.push("(f.health_status IN ('error','corrupted') OR
                    (f.health_status='unscanned' AND f.health_issue IS NOT NULL))".into());
            } else if st == "finished" {
                where_clauses.push("f.status IN ('completed','skipped')".into());
            } else if st == "intake" {
                where_clauses
                    .push("f.intake_since_ms IS NOT NULL AND f.quarantined_path IS NULL".into());
            } else if !st.is_empty() && st != "all" {
                if st == "queued" {
                    where_clauses.push("f.intake_since_ms IS NULL".into());
                }
                where_clauses.push("f.status = ?".to_string());
                binds.push(SqlBind::Text(st.clone()));
            }
        }
        if let Some(hs) = &query.health_status {
            if !hs.is_empty() && hs != "all" {
                if hs == "queued" {
                    where_clauses.push("f.intake_since_ms IS NULL AND f.status != 'hold'".into());
                }
                where_clauses.push("f.health_status = ?".to_string());
                binds.push(SqlBind::Text(hs.clone()));
            }
        }
        if let Some(s) = &query.search {
            if !s.trim().is_empty() {
                where_clauses.push(
                    "(f.file_name LIKE ? ESCAPE '\\' OR f.relative_path LIKE ? ESCAPE '\\' OR COALESCE(f.video_codec, '') LIKE ? ESCAPE '\\')"
                        .to_string(),
                );
                let pat = format!("%{}%", escape_like_literal(s.trim()));
                binds.push(SqlBind::Text(pat.clone()));
                binds.push(SqlBind::Text(pat.clone()));
                binds.push(SqlBind::Text(pat));
            }
        }
        if let Some(vc) = &query.video_codec {
            let norm = vc.trim().to_ascii_lowercase();
            if !norm.is_empty() && norm != "all" {
                match norm.as_str() {
                    "hevc" | "h265" | "x265" => {
                        where_clauses
                            .push("LOWER(COALESCE(f.video_codec, '')) IN ('hevc', 'h265')".into());
                    }
                    "h264" | "avc" | "x264" => {
                        where_clauses
                            .push("LOWER(COALESCE(f.video_codec, '')) IN ('h264', 'avc')".into());
                    }
                    other => {
                        where_clauses.push("LOWER(COALESCE(f.video_codec, '')) = ?".into());
                        binds.push(SqlBind::Text(other.to_string()));
                    }
                }
            }
        }
        if let Some(cont) = &query.container {
            let norm = cont.trim().trim_start_matches('.').to_ascii_lowercase();
            if !norm.is_empty() && norm != "all" {
                where_clauses.push("LOWER(f.extension) = ?".into());
                binds.push(SqlBind::Text(norm));
            }
        }
        if let Some(hdr) = &query.hdr {
            match hdr.trim().to_ascii_lowercase().as_str() {
                "" | "all" => {}
                "any_hdr" => {
                    where_clauses.push("(f.hdr_format IS NOT NULL AND f.hdr_format != '')".into());
                }
                "sdr" => {
                    where_clauses.push("(f.hdr_format IS NULL OR f.hdr_format = '')".into());
                }
                "dolby_vision" => {
                    where_clauses.push("LOWER(COALESCE(f.hdr_format, '')) LIKE '%dolby%'".into());
                }
                "hdr10" => {
                    where_clauses.push("LOWER(COALESCE(f.hdr_format, '')) LIKE '%hdr10%'".into());
                }
                _ => {}
            }
        }
        if let Some(lang_raw) = &query.audio_language {
            let langs: Vec<String> = lang_raw
                .split(',')
                .map(normalize_language_filter_code)
                .filter(|c| !c.is_empty() && c != "all")
                .collect();
            if !langs.is_empty() {
                let placeholders = vec!["?"; langs.len()].join(", ");
                where_clauses.push(format!(
                    "EXISTS (SELECT 1 FROM json_each(f.audio_languages_json) WHERE LOWER(value) IN ({placeholders}))"
                ));
                for code in langs {
                    binds.push(SqlBind::Text(code));
                }
            }
        }
        if let Some(min_ch) = query.min_audio_channels {
            where_clauses
                .push("f.max_audio_channels IS NOT NULL AND f.max_audio_channels >= ?".into());
            binds.push(SqlBind::Int(min_ch));
        }
        if let Some(max_ch) = query.max_audio_channels {
            where_clauses
                .push("f.max_audio_channels IS NOT NULL AND f.max_audio_channels <= ?".into());
            binds.push(SqlBind::Int(max_ch));
        }
        if let Some(cc) = query.closed_captions {
            where_clauses.push(if cc {
                "f.has_closed_captions = 1".into()
            } else {
                "f.has_closed_captions = 0".into()
            });
        }
        if let Some(q) = query.quarantined {
            if q {
                where_clauses.push("f.quarantined_path IS NOT NULL".into());
            } else {
                where_clauses.push("f.quarantined_path IS NULL".into());
            }
        }
        if let Some(min_h) = query.min_height {
            where_clauses.push("f.video_height IS NOT NULL AND f.video_height >= ?".into());
            binds.push(SqlBind::Int(min_h));
        }
        if let Some(max_h) = query.max_height {
            where_clauses.push("f.video_height IS NOT NULL AND f.video_height <= ?".into());
            binds.push(SqlBind::Int(max_h));
        }
        if let Some(min_b) = query.min_size_bytes {
            where_clauses.push("f.size_bytes >= ?".into());
            binds.push(SqlBind::Int(min_b));
        }
        if let Some(max_b) = query.max_size_bytes {
            where_clauses.push("f.size_bytes <= ?".into());
            binds.push(SqlBind::Int(max_b));
        }
        if let Some(prefix) = &query.path_prefix {
            let trimmed = prefix.trim().trim_start_matches('/');
            if !trimmed.is_empty() {
                where_clauses.push("LOWER(f.relative_path) LIKE ? ESCAPE '\\'".into());
                binds.push(SqlBind::Text(format!(
                    "%{}%",
                    escape_like_literal(&trimmed.to_ascii_lowercase())
                )));
            }
        }

        if let Some(codec) = query
            .audio_codec
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            where_clauses.push(
                "EXISTS (SELECT 1 FROM json_each(f.audio_codecs_json) WHERE lower(value) = ?)"
                    .into(),
            );
            binds.push(SqlBind::Text(codec.to_ascii_lowercase()));
        }
        for (column, min, max) in [
            ("bitrate_bps", query.min_bitrate_bps, query.max_bitrate_bps),
            (
                "duration_secs",
                query.min_duration_secs,
                query.max_duration_secs,
            ),
        ] {
            if let Some(lo) = min {
                where_clauses.push(format!("f.{column} >= ?"));
                binds.push(SqlBind::Int(lo));
            }
            if let Some(hi) = max {
                where_clauses.push(format!("f.{column} <= ?"));
                binds.push(SqlBind::Int(hi));
            }
        }
        if query
            .sort_by
            .as_deref()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("queue_order"))
            && query.status.as_deref() == Some("queued")
        {
            where_clauses.push(UNRESERVED.into());
        }
        (where_clauses.join(" AND "), binds)
    }

    pub async fn list_files(&self, query: FileQuery) -> Result<PagedResult<MediaFile>> {
        let issue_column = match query.status.as_deref() {
            Some("transcode_issues") => Some("transcode_issue"),
            Some("health_issues") => Some("health_issue"),
            _ => None,
        };
        let limit = if query.limit <= 0 { 50 } else { query.limit.min(500) };
        let offset = query.offset.max(0);

        let (where_sql, binds) = Self::file_predicate(&query);
        let count_sql = format!(
            "SELECT COUNT(*) FROM media_files f JOIN libraries l ON l.id = f.library_id WHERE {where_sql}"
        );
        let mut count_q = sqlx::query_scalar::<_, i64>(&count_sql);
        for b in &binds {
            count_q = match b {
                SqlBind::Text(s) => count_q.bind(s),
                SqlBind::Int(n) => count_q.bind(*n),
            };
        }
        let total = count_q.fetch_one(&self.pool).await?;

        let sort_key = query
            .sort_by
            .as_deref()
            .unwrap_or("updated_at")
            .trim()
            .to_ascii_lowercase();
        let dir_override = query
            .sort_dir
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase());
        let dir = |default_dir: &'static str| -> &'static str {
            match dir_override.as_deref() {
                Some("asc") => "ASC",
                Some("desc") => "DESC",
                _ => default_dir,
            }
        };

        if sort_key == "queue_order" {
            let items = self
                .list_files_in_queue_order(
                    &where_sql,
                    &binds,
                    query.library_id.as_deref().filter(|s| !s.is_empty()),
                    issue_column,
                    query.health_status.as_deref() == Some("queued") && query.status.as_deref() != Some("queued"),
                    total,
                    limit,
                    offset,
                )
                .await?;
            return Ok(PagedResult {
                items,
                total,
                limit,
                offset,
            });
        }

        let order_sql: String = match sort_key.as_str() {
            "created_at" => format!("f.created_at {}, f.id ASC", dir("DESC")),
            "size_bytes" => format!("f.size_bytes {}, f.created_at ASC, f.id ASC", dir("DESC")),
            "file_name" => format!("LOWER(f.file_name) {}, f.id ASC", dir("ASC")),
            "relative_path" => format!("LOWER(f.relative_path) {}, f.id ASC", dir("ASC")),
            "bitrate_bps" => format!(
                "COALESCE(f.bitrate_bps, 0) {}, f.size_bytes DESC, f.id ASC",
                dir("DESC")
            ),
            "video_height" => format!(
                "COALESCE(f.video_height, 0) {}, f.size_bytes DESC, f.id ASC",
                dir("DESC")
            ),
            "mtime_ms" => format!("f.mtime_ms {}, f.id ASC", dir("DESC")),
            "staged_at" => format!("COALESCE(f.staged_at, f.updated_at) {}, f.id ASC", dir("ASC")),
            "quarantined_at" => format!("COALESCE(f.quarantined_at, f.updated_at) {}, f.id ASC", dir("DESC")),
            _ => format!("f.updated_at {}, f.id ASC", dir("DESC")),
        };

        let list_sql = format!(
            "SELECT f.* FROM media_files f JOIN libraries l ON l.id = f.library_id WHERE {where_sql} ORDER BY {order_sql} LIMIT ? OFFSET ?"
        );
        let mut list_q = sqlx::query(&list_sql);
        for b in &binds {
            list_q = match b {
                SqlBind::Text(s) => list_q.bind(s),
                SqlBind::Int(n) => list_q.bind(*n),
            };
        }
        list_q = list_q.bind(limit).bind(offset);

        let rows = list_q.fetch_all(&self.pool).await?;
        let items: Result<Vec<MediaFile>> = rows.iter().map(|row| listed_file(row, issue_column)).collect();

        Ok(PagedResult {
            items: items?,
            total,
            limit,
            offset,
        })
    }

    async fn list_files_in_queue_order(
        &self,
        where_sql: &str,
        binds: &[SqlBind],
        library_id_filter: Option<&str>,
        issue_column: Option<&str>,
        is_health: bool,
        total: i64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<MediaFile>> {
        if total <= 0 || offset >= total || limit <= 0 {
            return Ok(Vec::new());
        }

        let global_order = self.get_global_queue_order().await?;
        let libs = self.list_libraries().await?;
        let target_libs: Vec<(String, i32, QueueOrder)> = libs
            .into_iter()
            .filter(|l| library_id_filter.map(|id| l.id == id).unwrap_or(true))
            .map(|l| (l.id, l.priority, l.queue_order.unwrap_or(global_order)))
            .collect();
        if target_libs.is_empty() {
            return Ok(Vec::new());
        }

        let (alternate, use_priority) = self.queue_options().await?;
        let tiers = partition_libraries_by_priority_and_order(&target_libs, alternate);

        // Fast path: all matching libraries share a single priority tier and a single QueueOrder.
        if tiers.len() == 1 {
            let order_groups = tiers.values().next().unwrap();
            if order_groups.len() == 1 {
                let &(order, _) = order_groups.keys().next().unwrap();
                let order_sql = queue_order_sql(order, "f.", use_priority);
                let list_sql = format!(
                    "SELECT f.* FROM media_files f JOIN libraries l ON l.id = f.library_id WHERE {where_sql} ORDER BY {order_sql} LIMIT ? OFFSET ?"
                );
                let mut q = sqlx::query(&list_sql);
                for b in binds {
                    q = match b {
                        SqlBind::Text(s) => q.bind(s),
                        SqlBind::Int(n) => q.bind(*n),
                    };
                }
                let rows = q.bind(limit).bind(offset).fetch_all(&self.pool).await?;
                return rows.iter().map(|row| listed_file(row, issue_column)).collect();
            }
        }

        let mut remaining_skip = offset;
        let mut remaining_take = limit;
        let mut items: Vec<MediaFile> = Vec::with_capacity(limit as usize);

        for (Reverse(tier), order_groups) in tiers {
            let mut rotation = alternate.then(|| self.queue_rotation(is_health, tier));
            if remaining_take <= 0 {
                break;
            }
            let tier_lib_ids: Vec<&String> = order_groups.values().flatten().collect();
            if tier_lib_ids.is_empty() {
                continue;
            }

            let tier_ph = tier_lib_ids
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            let tier_count_sql = format!(
                "SELECT COUNT(*) FROM media_files f JOIN libraries l ON l.id = f.library_id WHERE {where_sql} AND f.library_id IN ({tier_ph})"
            );
            let mut cq = sqlx::query_scalar::<_, i64>(&tier_count_sql);
            for b in binds {
                cq = match b {
                    SqlBind::Text(s) => cq.bind(s),
                    SqlBind::Int(n) => cq.bind(*n),
                };
            }
            for id in &tier_lib_ids {
                cq = cq.bind(*id);
            }
            let tier_count = cq.fetch_one(&self.pool).await?;
            if tier_count <= 0 {
                continue;
            }
            if remaining_skip >= tier_count {
                remaining_skip -= tier_count;
                continue;
            }

            let take_from_tier = remaining_take.min(tier_count - remaining_skip);
            if order_groups.len() == 1 {
                let (&(order, _), lib_ids) = order_groups.iter().next().unwrap();
                let lib_ph = lib_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
                let order_sql = queue_order_sql(order, "f.", use_priority);
                let sql = format!(
                    "SELECT f.* FROM media_files f JOIN libraries l ON l.id = f.library_id WHERE {where_sql} AND f.library_id IN ({lib_ph}) ORDER BY {order_sql} LIMIT ? OFFSET ?"
                );
                let mut q = sqlx::query(&sql);
                for b in binds {
                    q = match b {
                        SqlBind::Text(s) => q.bind(s),
                        SqlBind::Int(n) => q.bind(*n),
                    };
                }
                for id in lib_ids {
                    q = q.bind(id);
                }
                let rows = q
                    .bind(take_from_tier)
                    .bind(remaining_skip)
                    .fetch_all(&self.pool)
                    .await?;
                for row in &rows {
                    items.push(listed_file(row, issue_column)?);
                }
            } else {
                // Multiple QueueOrder policies share this priority tier: perform the exact same
                // k-way head merge used by `claim_next_file_ordered`.
                let need = remaining_skip + take_from_tier;
                let mut streams: Vec<VecDeque<QueueHead>> =
                    Vec::with_capacity(order_groups.len());
                for (&(order, _), lib_ids) in &order_groups {
                    let lib_ph = lib_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
                    let order_sql = queue_order_sql(order, "f.", use_priority);
                    let sql = format!(
                        "SELECT f.id, f.library_id, f.queue_priority, f.created_at FROM media_files f JOIN libraries l ON l.id = f.library_id WHERE {where_sql} AND f.library_id IN ({lib_ph}) ORDER BY {order_sql} LIMIT ?"
                    );
                    let mut q = sqlx::query(&sql);
                    for b in binds {
                        q = match b {
                            SqlBind::Text(s) => q.bind(s),
                            SqlBind::Int(n) => q.bind(*n),
                        };
                    }
                    for id in lib_ids {
                        q = q.bind(id);
                    }
                    let rows = q.bind(need).fetch_all(&self.pool).await?;
                    let stream: VecDeque<QueueHead> = rows
                        .iter()
                        .map(|r| {
                            Ok(QueueHead {
                                id: r.try_get("id")?,
                                library_id: r.try_get("library_id")?,
                                priority: r.try_get("queue_priority")?,
                                created: r.try_get("created_at")?,
                            })
                        })
                        .collect::<Result<_>>()?;
                    if !stream.is_empty() {
                        streams.push(stream);
                    }
                }

                let mut page_ids: Vec<String> = Vec::with_capacity(take_from_tier as usize);
                for step in 0..need {
                    let best_idx = streams
                        .iter()
                        .enumerate()
                        .filter_map(|(i, s)| s.front().map(|head| (i, head)))
                        .min_by_key(|(_, head)| head.rank(rotation.as_ref(), use_priority))
                        .map(|(i, _)| i);
                    let Some(idx) = best_idx else { break };
                    let QueueHead { id, library_id, .. } = streams[idx].pop_front().unwrap();
                    if let Some(r) = &mut rotation {
                        r.record(library_id);
                    }
                    if step >= remaining_skip {
                        page_ids.push(id);
                    }
                }

                if !page_ids.is_empty() {
                    let id_ph = page_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
                    let hydrate_sql = format!("SELECT * FROM media_files WHERE id IN ({id_ph})");
                    let mut hq = sqlx::query(&hydrate_sql);
                    for id in &page_ids {
                        hq = hq.bind(id);
                    }
                    let rows = hq.fetch_all(&self.pool).await?;
                    let mut by_id: HashMap<String, MediaFile> =
                        HashMap::with_capacity(rows.len());
                    for row in &rows {
                        let mf = listed_file(row, issue_column)?;
                        by_id.insert(mf.id.clone(), mf);
                    }
                    for id in page_ids {
                        if let Some(mf) = by_id.remove(&id) {
                            items.push(mf);
                        }
                    }
                }
            }

            remaining_skip = 0;
            remaining_take -= take_from_tier;
        }

        Ok(items)
    }

    pub async fn update_file_queue_priority(&self, id: &str, priority: i32) -> Result<Option<MediaFile>> {
        let clamped = priority.clamp(-1000, 1000);
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query("UPDATE media_files SET queue_priority = ?, updated_at = ? WHERE id = ?")
            .bind(clamped)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Ok(None);
        }
        self.get_file(id).await
    }

    /// Atomically add `delta` to a file's `queue_priority` clamped to `[-1000, 1000]`.
    pub async fn adjust_file_queue_priority(&self, id: &str, delta: i32) -> Result<Option<MediaFile>> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE media_files SET queue_priority = MIN(1000, MAX(-1000, queue_priority + ?)), updated_at = ? WHERE id = ?",
        )
        .bind(delta)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(None);
        }
        self.get_file(id).await
    }

    pub async fn bulk_update_file_queue_priority(
        &self,
        ids: &[String],
        delta_or_reset: Option<i32>,
    ) -> Result<u64> {
        if ids.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().to_rfc3339();
        let mut affected = 0u64;
        for id in ids {
            let res = match delta_or_reset {
                None => {
                    sqlx::query(
                        "UPDATE media_files SET queue_priority = 0, updated_at = ? WHERE id = ?",
                    )
                    .bind(&now)
                    .bind(id)
                    .execute(&self.pool)
                    .await?
                }
                Some(delta) => {
                    sqlx::query(
                        "UPDATE media_files SET queue_priority = MAX(-1000, MIN(1000, queue_priority + ?)), updated_at = ? WHERE id = ?",
                    )
                    .bind(delta)
                    .bind(&now)
                    .bind(id)
                    .execute(&self.pool)
                    .await?
                }
            };
            affected += res.rows_affected();
        }
        Ok(affected)
    }

    pub async fn update_file_status(
        &self,
        id: &str,
        status: FileStatus,
        last_error: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE media_files SET status = ?1, last_error = ?2,
            transcode_issue = CASE WHEN ?1='error' THEN ?2 END, updated_at = ?3 WHERE id = ?4")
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
            "UPDATE media_files SET health_status = ?1, last_error = COALESCE(?2, last_error),
             health_issue = CASE WHEN ?1 IN ('error','corrupted') THEN ?2 END, updated_at = ?3 WHERE id = ?4",
        )
        .bind(health_status.as_str())
        .bind(last_error)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Count each transcode once, including the transition from processing to staged.
    pub async fn staging_load(&self) -> Result<Vec<(String, i64, i64)>> {
        Ok(sqlx::query_as(
            "SELECT library_id, SUM(status = 'staged'), SUM(status = 'processing')
             FROM media_files WHERE status IN ('processing', 'staged') GROUP BY library_id",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn has_staged_files(&self, library_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM media_files WHERE library_id = ? AND status = 'staged')",
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn set_file_staged(
        &self,
        id: &str,
        cache_path: &str,
        staged_size: i64,
        source_size_bytes: i64,
        source_mtime_ms: i64,
        staged_output_sha256: &str,
        job_id: Option<&str>,
    ) -> Result<()> {
        self.set_file_staged_with_subtitles(
            id,
            cache_path,
            staged_size,
            source_size_bytes,
            source_mtime_ms,
            staged_output_sha256,
            job_id,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn set_file_staged_with_subtitles(
        &self,
        id: &str,
        cache_path: &str,
        staged_size: i64,
        source_size_bytes: i64,
        source_mtime_ms: i64,
        staged_output_sha256: &str,
        job_id: Option<&str>,
        subtitles_json: Option<&str>,
    ) -> Result<()> {
        let normalized_sha256 = normalize_staged_sha256(staged_output_sha256)?;
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            UPDATE media_files SET
                status = 'staged',
                staged_cache_path = ?,
                staged_size_bytes = ?,
                staged_source_size_bytes = ?,
                staged_source_mtime_ms = ?,
                staged_output_sha256 = ?,
                staged_event_id = COALESCE('job:' || ?, 'stage:' || hex(randomblob(16))),
                staged_node_id = (SELECT node_id FROM jobs WHERE id = ?),
                staged_worker_type = (SELECT worker_slot FROM jobs WHERE id = ?),
                staged_at = ?, staged_reviewed_at = NULL,
                staged_quality_metrics_json = NULL,
                last_error = NULL,
                updated_at = ?
            WHERE id = ? AND pending_move_json IS NULL AND quarantined_path IS NULL
            "#,
        )
        .bind(cache_path)
        .bind(staged_size)
        .bind(source_size_bytes)
        .bind(source_mtime_ms)
        .bind(&normalized_sha256)
        .bind(job_id)
        .bind(job_id)
        .bind(job_id)
        .bind(&now)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(result.rows_affected() == 1, "Staging target disappeared or moved");
        // Updating staged_event_id cleared the previous batch, even on restage.
        if let Some(payload) = subtitles_json {
            sqlx::query("INSERT INTO staged_subtitles(file_id, payload) VALUES (?, ?)")
                .bind(id).bind(payload).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn mark_staged_reviewed(&self, id: &str, version: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let result = sqlx::query("UPDATE media_files SET staged_reviewed_at=COALESCE(staged_reviewed_at,?), updated_at=?
            WHERE id=? AND status='staged' AND staged_at=? AND quarantined_path IS NULL")
            .bind(&now).bind(&now).bind(id).bind(version).execute(&self.pool).await?;
        anyhow::ensure!(result.rows_affected() == 1, "Staged output changed");
        Ok(())
    }

    pub async fn get_file_staged_output_sha256(&self, id: &str) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT staged_output_sha256 FROM media_files WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(sha,)| sha))
    }

    pub async fn get_file_staged_subtitles(&self, file_id: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT payload FROM staged_subtitles WHERE file_id = ?")
            .bind(file_id)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn set_file_staged_at(&self, id: &str, staged_at: &str) -> Result<()> {
        sqlx::query("UPDATE media_files SET staged_at = ? WHERE id = ?")
            .bind(staged_at)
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
        created_ms: Option<i64>,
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
        publication: Option<Publication<'_>>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let (audio_languages, max_audio_channels, has_closed_captions) =
            extract_track_metadata_from_probe(probe_json);
        let mut tx = self.pool.begin().await?;
        if let Some(change) = publication {
            if !change.record(&mut tx, id, &now).await? {
                // Retried completion. Never overwrite newer file metadata.
                return Ok(());
            }
        }
        sqlx::query(
            r#"
            UPDATE media_files SET
                abs_path = ?, relative_path = ?, file_name = ?, extension = ?,
                size_bytes = ?, mtime_ms = ?, source_created_ms = ?,
                status = 'completed',
                staged_cache_path = NULL, staged_size_bytes = NULL,
                staged_source_size_bytes = NULL, staged_source_mtime_ms = NULL,
                staged_output_sha256 = NULL,
                staged_event_id = NULL, staged_node_id = NULL, staged_worker_type = NULL,
                staged_at = NULL, staged_reviewed_at = NULL,
                staged_quality_metrics_json = NULL,
                output_path = NULL,
                last_error = NULL,
                inode_key = NULL,
                content_hash = NULL,
                content_hash_mode = NULL,
                container = ?, video_codec = ?, video_width = ?, video_height = ?,
                video_bit_depth = ?, hdr_format = ?,
                audio_codecs_json = ?, audio_languages_json = ?, max_audio_channels = ?, has_closed_captions = ?,
                subtitle_codecs_json = ?,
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
        .bind(created_ms)
        .bind(container)
        .bind(video_codec)
        .bind(video_width)
        .bind(video_height)
        .bind(video_bit_depth)
        .bind(hdr_format)
        .bind(serde_json::to_string(audio_codecs)?)
        .bind(serde_json::to_string(&audio_languages)?)
        .bind(max_audio_channels)
        .bind(if has_closed_captions { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(subtitle_codecs)?)
        .bind(duration_secs)
        .bind(bitrate_bps)
        .bind(probe_json.map(|v| v.to_string()))
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Refresh a file's on-disk identity (`size_bytes`, `mtime_ms`) and `ffprobe` metadata
    /// after an in-place source modification without changing its current `status`.
    #[allow(clippy::too_many_arguments)]
    pub async fn refresh_file_metadata(
        &self,
        id: &str,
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
        publication: Option<Publication<'_>>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let (audio_languages, max_audio_channels, has_closed_captions) =
            extract_track_metadata_from_probe(probe_json);
        let mut tx = self.pool.begin().await?;
        if let Some(change) = publication {
            if !change.record(&mut tx, id, &now).await? {
                // Retried completion. Never overwrite newer file metadata.
                return Ok(());
            }
        }
        sqlx::query(
            r#"
            UPDATE media_files SET
                size_bytes = ?, mtime_ms = ?,
                container = ?, video_codec = ?, video_width = ?, video_height = ?,
                video_bit_depth = ?, hdr_format = ?,
                audio_codecs_json = ?, audio_languages_json = ?, max_audio_channels = ?, has_closed_captions = ?,
                subtitle_codecs_json = ?,
                duration_secs = ?, bitrate_bps = ?, probe_json = ?,
                inode_key = NULL, content_hash = NULL, content_hash_mode = NULL,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(new_size)
        .bind(new_mtime_ms)
        .bind(container)
        .bind(video_codec)
        .bind(video_width)
        .bind(video_height)
        .bind(video_bit_depth)
        .bind(hdr_format)
        .bind(serde_json::to_string(audio_codecs)?)
        .bind(serde_json::to_string(&audio_languages)?)
        .bind(max_audio_channels)
        .bind(if has_closed_captions { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(subtitle_codecs)?)
        .bind(duration_secs)
        .bind(bitrate_bps)
        .bind(probe_json.map(|v| v.to_string()))
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Mark a file completed when written to a separate `output_dir` while keeping the source
    /// file's indexed identity (`abs_path`, `size_bytes`, `mtime_ms`) intact so rescans do not
    /// delete the completed record or re-enqueue the original source.
    pub async fn mark_file_output_written(
        &self,
        id: &str,
        output_path: &str,
        publication: Option<Publication<'_>>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        if let Some(change) = publication {
            if !change.record(&mut tx, id, &now).await? {
                // Retried completion. Never overwrite newer file metadata.
                return Ok(());
            }
        }
        sqlx::query(
            r#"
            UPDATE media_files SET
                status = 'completed',
                output_path = ?,
                staged_cache_path = NULL, staged_at = NULL, staged_reviewed_at = NULL,
                staged_size_bytes = NULL,
                staged_source_size_bytes = NULL,
                staged_source_mtime_ms = NULL,
                staged_output_sha256 = NULL,
                staged_event_id = NULL, staged_node_id = NULL, staged_worker_type = NULL,
                staged_quality_metrics_json = NULL,
                last_error = NULL,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(output_path)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn clear_file_staged(
        &self,
        id: &str,
        next_status: FileStatus,
        error: Option<&str>,
        clear_cache_path: bool,
    ) -> Result<()> {
        sqlx::query(
            r#"UPDATE media_files SET
                status = ?, last_error = COALESCE(?, last_error),
                staged_cache_path = CASE WHEN ? THEN NULL ELSE staged_cache_path END,
                staged_size_bytes = NULL, staged_source_size_bytes = NULL,
                staged_source_mtime_ms = NULL, staged_output_sha256 = NULL,
                staged_event_id = NULL, staged_node_id = NULL, staged_worker_type = NULL, staged_at = NULL, staged_reviewed_at = NULL,
                staged_quality_metrics_json = NULL, updated_at = ?
            WHERE id = ? AND status = 'staged'"#,
        )
        .bind(next_status.as_str())
        .bind(error)
        .bind(clear_cache_path)
        .bind(Utc::now().to_rfc3339())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// List non-staged files that still carry a `staged_cache_path` after a transient cache
    /// deletion failure so the background cleanup task can retry removing them.
    pub async fn list_orphan_staged_cache_files(&self) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT id, staged_cache_path FROM media_files WHERE status != 'staged' AND staged_cache_path IS NOT NULL LIMIT 100",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    pub async fn clear_orphan_staged_cache_path(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE media_files SET staged_cache_path = NULL WHERE id = ? AND status != 'staged'",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_expired_staged_files(
        &self,
        library_id: &str,
        cutoff_rfc3339: &str,
    ) -> Result<Vec<MediaFile>> {
        let rows = sqlx::query(
            r#"
            SELECT * FROM media_files
            WHERE library_id = ?
              AND status = 'staged'
              AND quarantined_path IS NULL
              AND COALESCE(staged_at, updated_at) <= ?
            ORDER BY COALESCE(staged_at, updated_at) ASC, id ASC
            LIMIT 100
            "#,
        )
        .bind(library_id)
        .bind(cutoff_rfc3339)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_file).collect()
    }

    /// Reserve both public names in the existing crash-recovery journal. The
    /// quarantine marker excludes this row from scans, pruning and dispatch.
    pub async fn begin_library_move(
        &self,
        file: &MediaFile,
        destination: &str,
        journal: &str,
    ) -> Result<bool> {
        let sql = format!(
            "UPDATE media_files AS f SET pending_move_json=?, move_published=0,
            quarantined_path=? WHERE id=? AND abs_path=? AND updated_at=?
            AND status NOT IN ('processing','staged') AND intake_since_ms IS NULL
            AND staged_cache_path IS NULL AND quarantined_path IS NULL
            AND pending_move_json IS NULL AND {}
            AND NOT EXISTS(SELECT 1 FROM media_files WHERE abs_path=? OR output_path=?
                OR quarantined_path=? OR output_path=f.abs_path)",
            file_selection::UNRESERVED
        );
        let result = sqlx::query(&sql)
            .bind(journal)
            .bind(destination)
            .bind(&file.id)
            .bind(&file.abs_path)
            .bind(&file.updated_at)
            .bind(destination)
            .bind(destination)
            .bind(destination)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Record the exact destination before the first rename. Preserve the old status
    /// and any staged output until publication so an aborted move can be undone.
    pub async fn begin_quarantine_move(
        &self, id: &str, path: &str, reason: Option<&str>, restoring: bool, journal: &str,
    ) -> Result<bool> {
        let res = sqlx::query(
            r#"UPDATE media_files SET pending_move_json = ?, move_published = 0,
                quarantined_path = ?, quarantine_reason = CASE WHEN ? THEN quarantine_reason ELSE ? END
            WHERE id = ? AND status != 'processing' AND pending_move_json IS NULL
                AND ((? AND quarantined_path = ?) OR (NOT ? AND quarantined_path IS NULL))"#,
        )
        .bind(journal).bind(path).bind(restoring).bind(reason).bind(id)
        .bind(restoring).bind(path).bind(restoring)
        .execute(&self.pool).await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn pending_move_ids(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM media_files WHERE pending_move_json IS NOT NULL",
        ).fetch_all(&self.pool).await?)
    }

    pub async fn pending_move(&self, id: &str) -> Result<Option<(String, bool)>> {
        Ok(sqlx::query_as(
            "SELECT pending_move_json, move_published FROM media_files WHERE id = ? AND pending_move_json IS NOT NULL",
        ).bind(id).fetch_optional(&self.pool).await?)
    }

    pub async fn mark_move_published(&self, id: &str, journal: &str) -> Result<()> {
        let res = sqlx::query(
            "UPDATE media_files SET move_published = 1 WHERE id = ? AND pending_move_json = ?",
        ).bind(id).bind(journal).execute(&self.pool).await?;
        anyhow::ensure!(res.rows_affected() == 1, "Quarantine journal changed during publication");
        Ok(())
    }

    pub async fn finish_quarantine_move(
        &self, id: &str, journal: &str, restoring: bool, published: bool,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let journal_value: serde_json::Value = serde_json::from_str(journal)?;
        let changes = match (restoring, published) {
            (false, true) if journal_value.get("index_move").is_some() =>
                r#"abs_path = quarantined_path, quarantined_path = NULL,
                    relative_path = json_extract(?3,'$.index_move.relative'),
                    file_name = json_extract(?3,'$.index_move.name'),
                    quarantine_reason = NULL, updated_at = ?1"#,
            // Leave staged_cache_path for the cleanup sweep if interrupted after commit.
            (false, true) => r#"status = 'hold', health_status = 'corrupted',
                quarantined_at = ?1, updated_at = ?1, staged_size_bytes = NULL, staged_source_size_bytes = NULL,
                staged_source_mtime_ms = NULL, staged_output_sha256 = NULL,
                staged_event_id = NULL, staged_node_id = NULL, staged_worker_type = NULL, staged_at = NULL, staged_reviewed_at = NULL, staged_quality_metrics_json = NULL"#,
            (true, true) => r#"quarantined_path = NULL, quarantined_at = NULL,
                quarantine_reason = NULL, status = 'hold', health_status = 'unscanned',
                last_error = NULL, updated_at = ?1"#,
            (false, false) => "quarantined_path = NULL, quarantine_reason = NULL, updated_at = ?1",
            (true, false) => "updated_at = ?1",
        };
        let sql = format!(
            "UPDATE media_files SET {changes}, pending_move_json = NULL, move_published = 0
             WHERE id = ?2 AND pending_move_json = ?3 AND move_published = ?4"
        );
        let res = sqlx::query(&sql).bind(now).bind(id).bind(journal).bind(published)
            .execute(&self.pool).await?;
        anyhow::ensure!(res.rows_affected() == 1, "Quarantine journal changed during finalization");
        Ok(())
    }

    pub async fn claim_next_transcode_file(
        &self,
        allowed_library_ids: &[String],
        exclude_file_ids: &[String],
    ) -> Result<Option<MediaFile>> {
        let libs: Vec<(String, i32, QueueOrder)> = allowed_library_ids
            .iter()
            .map(|id| (id.clone(), 0, QueueOrder::OldestFirst))
            .collect();
        self.claim_next_transcode_file_ordered(&libs, exclude_file_ids)
            .await
    }

    /// Claim the next queued transcode file respecting per-library priority weights (descending)
    /// and each library's effective `QueueOrder`.
    pub async fn claim_next_transcode_file_ordered(
        &self,
        allowed_libraries: &[(String, i32, QueueOrder)],
        exclude_file_ids: &[String],
    ) -> Result<Option<MediaFile>> {
        self.claim_next_file_ordered(allowed_libraries, exclude_file_ids, false)
            .await
    }

    pub async fn claim_next_health_file(
        &self,
        allowed_library_ids: &[String],
        exclude_file_ids: &[String],
    ) -> Result<Option<MediaFile>> {
        let libs: Vec<(String, i32, QueueOrder)> = allowed_library_ids
            .iter()
            .map(|id| (id.clone(), 0, QueueOrder::OldestFirst))
            .collect();
        self.claim_next_health_file_ordered(&libs, exclude_file_ids)
            .await
    }

    /// Claim the next queued health-check file respecting per-library priority weights (descending)
    /// and each library's effective `QueueOrder`.
    pub async fn claim_next_health_file_ordered(
        &self,
        allowed_libraries: &[(String, i32, QueueOrder)],
        exclude_file_ids: &[String],
    ) -> Result<Option<MediaFile>> {
        self.claim_next_file_ordered(allowed_libraries, exclude_file_ids, true)
            .await
    }

    async fn claim_next_file_ordered(
        &self,
        allowed_libraries: &[(String, i32, QueueOrder)],
        exclude_file_ids: &[String],
        is_health: bool,
    ) -> Result<Option<MediaFile>> {
        if allowed_libraries.is_empty() {
            return Ok(None);
        }

        let (alternate, use_priority) = self.queue_options().await?;
        let tiers = partition_libraries_by_priority_and_order(allowed_libraries, alternate);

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
        let status_filter = claim_filter(is_health);

        for (Reverse(tier), order_groups) in tiers {
            let rotation = alternate.then(|| self.queue_rotation(is_health, tier));
            let mut tier_candidates: Vec<QueueHead> = Vec::new();
            for ((order, _), lib_ids) in order_groups {
                let lib_ph = lib_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
                let order_sql = queue_order_sql(order, "", use_priority);
                let sql = format!(
                    "SELECT id, library_id, queue_priority, created_at FROM media_files WHERE {status_filter} AND library_id IN ({lib_ph}){excl_clause} ORDER BY {order_sql} LIMIT 1"
                );
                let mut q = sqlx::query(&sql);
                for id in &lib_ids {
                    q = q.bind(id);
                }
                for id in exclude_file_ids {
                    q = q.bind(id);
                }
                if let Some(row) = q.fetch_optional(&self.pool).await? {
                    tier_candidates.push(QueueHead {
                        id: row.try_get("id")?,
                        library_id: row.try_get("library_id")?,
                        priority: row.try_get("queue_priority")?,
                        created: row.try_get("created_at")?,
                    });
                }
            }
            let Some(winner) = tier_candidates.iter()
                .min_by_key(|head| head.rank(rotation.as_ref(), use_priority))
            else { continue };
            let now = Utc::now().to_rfc3339();
            let res = if is_health {
                sqlx::query(
                    "UPDATE media_files SET health_status = 'unscanned', updated_at = ? WHERE id = ? AND health_status = 'queued' AND status NOT IN ('processing', 'hold') AND intake_since_ms IS NULL AND quarantined_path IS NULL",
                )
                .bind(&now)
                .bind(&winner.id)
                .execute(&self.pool)
                .await?
            } else {
                sqlx::query(
                    r#"
                    UPDATE media_files SET status = 'processing', updated_at = ?
                    WHERE id = ? AND status = 'queued' AND intake_since_ms IS NULL AND quarantined_path IS NULL
                      AND id NOT IN (SELECT file_id FROM flow_handoffs WHERE status IN ('waiting', 'running'))
                      AND id NOT IN (SELECT file_id FROM automation_run_items WHERE status IN ('queued', 'running', 'handed_off'))
                    "#,
                )
                .bind(&now)
                .bind(&winner.id)
                .execute(&self.pool)
                .await?
            };
            if res.rows_affected() == 1 {
                if alternate {
                    self.queue_rotations.lock().unwrap().entry((is_health, tier))
                        .or_default().record(winner.library_id.clone());
                }
                return self.get_file(&winner.id).await;
            }
            return Ok(None);
        }

        Ok(None)
    }

    // ─── Jobs ────────────────────────────────────────────────────────────────

    pub async fn insert_job(&self, job: &Job) -> Result<()> {
        self.insert_dispatched_job(job, None).await
    }

    pub async fn insert_dispatched_job(&self, job: &Job, automation_item_id: Option<&str>) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO jobs (
                id, file_id, library_id, file_name, job_type, engine,
                node_id, worker_slot, status, priority,
                progress_pct, fps, speed, eta_secs, current_step,
                input_size_bytes, output_size_bytes, command_preview,
                started_at, finished_at, report_path, error_summary, automation_item_id
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
        .bind(automation_item_id)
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
        let (jobs, _) = self
            .list_jobs_filtered(&JobListFilter {
                limit,
                offset: 0,
                status: status.map(str::to_string),
                file_id: file_id.map(str::to_string),
                ..JobListFilter::default()
            })
            .await?;
        Ok(jobs)
    }

    pub async fn list_jobs_filtered(&self, filter: &JobListFilter) -> Result<(Vec<Job>, i64)> {
        let limit = if filter.limit <= 0 {
            100
        } else {
            filter.limit.min(500)
        };
        let offset = filter.offset.max(0);
        let mut clauses = Vec::new();
        let mut binds: Vec<String> = Vec::new();

        if !filter.include_hidden {
            clauses.push("report_hidden = 0".to_string());
        } else {
            clauses.push("1=1".to_string());
        }
        if let Some(st) = filter.status.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            clauses.push("status = ?".to_string());
            binds.push(st.to_string());
        }
        if let Some(fid) = filter.file_id.as_deref().filter(|s| !s.is_empty()) {
            clauses.push("file_id = ?".to_string());
            binds.push(fid.to_string());
        }
        if let Some(lid) = filter.library_id.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            clauses.push("library_id = ?".to_string());
            binds.push(lid.to_string());
        }
        if let Some(jt) = filter.job_type.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            clauses.push("job_type = ?".to_string());
            binds.push(jt.to_string());
        }
        if let Some(nid) = filter.node_id.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            clauses.push("node_id = ?".to_string());
            binds.push(nid.to_string());
        }

        let where_sql = clauses.join(" AND ");
        let count_sql = format!("SELECT count(*) FROM jobs WHERE {where_sql}");
        let mut count_q = sqlx::query_scalar::<_, i64>(&count_sql);
        for b in &binds {
            count_q = count_q.bind(b);
        }
        let total = count_q.fetch_one(&self.pool).await?;

        let sql = format!(
            "SELECT * FROM jobs WHERE {where_sql} ORDER BY started_at DESC, id DESC LIMIT ? OFFSET ?"
        );
        let mut q = sqlx::query(&sql);
        for b in &binds {
            q = q.bind(b);
        }
        q = q.bind(limit).bind(offset);
        let rows = q.fetch_all(&self.pool).await?;
        Ok((rows.iter().map(row_to_job).collect(), total))
    }

    pub async fn delete_job_reports(&self, filter: &JobDeleteFilter) -> Result<JobDeletePlan> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT id, status FROM jobs WHERE report_hidden = 0",
        );
        if let Some(ids) = &filter.job_ids {
            if ids.is_empty() {
                return Ok(JobDeletePlan::default());
            }
            qb.push(" AND id IN (");
            let mut sep = qb.separated(", ");
            for id in ids {
                sep.push_bind(id);
            }
            qb.push(")");
        }
        if let Some(st) = filter.status.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            qb.push(" AND status = ").push_bind(st);
        }
        if let Some(lid) = filter.library_id.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            qb.push(" AND library_id = ").push_bind(lid);
        }
        if let Some(jt) = filter.job_type.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            qb.push(" AND job_type = ").push_bind(jt);
        }
        if let Some(before) = filter.before.as_deref().filter(|s| !s.is_empty()) {
            qb.push(" AND julianday(COALESCE(finished_at, started_at)) < julianday(")
                .push_bind(before)
                .push(")");
        }

        let rows = qb.build().fetch_all(&mut *tx).await?;
        let mut deleted_ids = Vec::new();
        let mut skipped_running = 0usize;
        for row in rows {
            let id: String = row.get("id");
            let status: String = row.get("status");
            if status == "running" {
                skipped_running += 1;
            } else {
                deleted_ids.push(id);
            }
        }

        for chunk in deleted_ids.chunks(200) {
            let mut upd = if filter.remove_stats {
                sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                    "UPDATE jobs SET report_hidden = 1, stats_hidden = 1, report_path = NULL WHERE id IN (",
                )
            } else {
                sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                    "UPDATE jobs SET report_hidden = 1, report_path = NULL WHERE id IN (",
                )
            };
            let mut sep = upd.separated(", ");
            for id in chunk {
                sep.push_bind(id);
            }
            upd.push(")");
            upd.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(JobDeletePlan {
            deleted_ids,
            skipped_running,
        })
    }

    pub async fn count_hidden_report_stats(&self) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE report_hidden = 1 AND stats_hidden = 0",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    pub async fn list_jobs_for_export(&self, limit: i64, offset: i64) -> Result<Vec<Job>> {
        let rows = sqlx::query("SELECT * FROM jobs ORDER BY started_at DESC, id DESC LIMIT ? OFFSET ?")
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(row_to_job).collect())
    }

    pub async fn list_jobs_for_log_search(
        &self,
        status: Option<&str>,
        library_id: Option<&str>,
        job_type: Option<&str>,
        before: Option<&(String, String)>,
        limit: i64,
    ) -> Result<Vec<LogCandidate>> {
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT id, started_at, file_name, error_summary, command_preview,
                    report_path IS NOT NULL AS has_report FROM jobs WHERE report_hidden = 0",
        );
        for (clause, value) in [
            (" AND status = ", status),
            (" AND library_id = ", library_id),
            (" AND job_type = ", job_type),
        ] {
            if let Some(value) = value.filter(|v| !v.is_empty() && *v != "all") {
                query.push(clause).push_bind(value);
            }
        }
        if let Some((started_at, id)) = before {
            query
                .push(" AND (started_at, id) < (")
                .push_bind(started_at)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
        query
            .push(" ORDER BY started_at DESC, id DESC LIMIT ")
            .push_bind(limit.clamp(1, 256));
        let rows = query.build().fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|row| LogCandidate {
                id: row.get("id"),
                started_at: row.get("started_at"),
                file_name: row.get("file_name"),
                error_summary: row.get("error_summary"),
                command_preview: row.get("command_preview"),
                has_report: row.get("has_report"),
            })
            .collect())
    }

    /// Recheck retention in one snapshot after scanning. The caller passes at
    /// most one result page, so this stays below SQLite's bind parameter limit.
    pub async fn retained_search_jobs(&self, ids: &[String]) -> Result<HashMap<String, Job>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT * FROM jobs WHERE report_hidden = 0 AND id IN (",
        );
        let mut list = query.separated(", ");
        for id in ids {
            list.push_bind(id);
        }
        query.push(")");
        let rows = query.build().fetch_all(&self.pool).await?;
        Ok(rows.iter().map(|r| (r.get("id"), row_to_job(r))).collect())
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
        let sched = if node.schedule.len() == 168 {
            &node.schedule
        } else {
            &default_schedule()
        };
        sqlx::query(
            r#"
            INSERT INTO nodes (
                id, name, is_embedded, status, os, arch, version, storage_mode,
                capabilities_json, worker_limits_json, health_check_config_json, path_mappings_json,
                allowed_library_ids_json, tags_json, paused, schedule_json, priority, last_seen_at, metrics_json
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
        .bind(serde_json::to_string(&node.health_check_config)?)
        .bind(serde_json::to_string(&node.path_mappings)?)
        .bind(serde_json::to_string(&node.allowed_library_ids)?)
        .bind(serde_json::to_string(&normalize_node_tags(node.tags.clone()))?)
        .bind(if node.paused { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(sched)?)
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
        if let Some(v) = req.worker_limits { v.apply_to(&mut node.worker_limits); }
        if let Some(mut v) = req.health_check_config {
            let _ = v.validate_and_normalize();
            node.health_check_config = v;
        }
        if let Some(v) = req.path_mappings { node.path_mappings = v; }
        if let Some(v) = req.allowed_library_ids { node.allowed_library_ids = v; }
        if let Some(v) = req.tags { node.tags = normalize_node_tags(v); }
        if let Some(v) = req.storage_mode { node.storage_mode = v; }
        if let Some(v) = req.paused { node.paused = v; }
        if let Some(v) = req.schedule {
            if v.len() == 168 {
                node.schedule = v;
            }
        }
        if let Some(v) = req.priority { node.priority = v; }

        sqlx::query(
            r#"
            UPDATE nodes SET
                name = ?, worker_limits_json = ?, health_check_config_json = ?, path_mappings_json = ?,
                allowed_library_ids_json = ?, tags_json = ?, storage_mode = ?, paused = ?,
                schedule_json = ?, priority = ?
            WHERE id = ?
            "#,
        )
        .bind(&node.name)
        .bind(serde_json::to_string(&node.worker_limits)?)
        .bind(serde_json::to_string(&node.health_check_config)?)
        .bind(serde_json::to_string(&node.path_mappings)?)
        .bind(serde_json::to_string(&node.allowed_library_ids)?)
        .bind(serde_json::to_string(&node.tags)?)
        .bind(node.storage_mode.as_str())
        .bind(if node.paused { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(&node.schedule)?)
        .bind(node.priority)
        .bind(&node.id)
        .execute(&self.pool)
        .await?;

        Ok(Some(node))
    }

    // ─── Mid-Flow Worker Handoffs ────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub async fn create_flow_handoff(
        &self,
        file_id: &str,
        library_id: &str,
        flow_id: &str,
        resume_node_id: &str,
        required_tags: Vec<String>,
        require_embedded: bool,
        working_cache_path: Option<&str>,
        working_target_container: Option<&str>,
        working_is_modified: bool,
        flow_variables: &serde_json::Map<String, serde_json::Value>,
        automation_item_id: Option<&str>,
        source_size_bytes: Option<i64>,
        source_mtime_ms: Option<i64>,
        flow_snapshot_json: Option<&str>,
        sub_flows_snapshot_json: Option<&str>,
        allowed_node_ids: &[String],
        quality_metrics: Option<&QualityMetricsSummary>,
        error_message: Option<&str>,
    ) -> Result<FlowHandoffRecord> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let norm_tags = normalize_node_tags(required_tags);
        let quality_metrics_json = quality_metrics
            .map(serde_json::to_string)
            .transpose()?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO flow_handoffs (
                id, file_id, library_id, flow_id, resume_node_id,
                required_tags_json, require_embedded,
                working_cache_path, working_target_container, working_is_modified,
                flow_variables_json, automation_item_id,
                source_size_bytes, source_mtime_ms,
                flow_snapshot_json, sub_flows_snapshot_json, allowed_node_ids_json,
                quality_metrics_json, error_message,
                status, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'waiting', ?, ?)
            "#,
        )
        .bind(&id)
        .bind(file_id)
        .bind(library_id)
        .bind(flow_id)
        .bind(resume_node_id)
        .bind(serde_json::to_string(&norm_tags)?)
        .bind(if require_embedded { 1i64 } else { 0i64 })
        .bind(working_cache_path)
        .bind(working_target_container)
        .bind(if working_is_modified { 1i64 } else { 0i64 })
        .bind(serde_json::to_string(flow_variables)?)
        .bind(automation_item_id)
        .bind(source_size_bytes)
        .bind(source_mtime_ms)
        .bind(flow_snapshot_json)
        .bind(sub_flows_snapshot_json)
        .bind(serde_json::to_string(allowed_node_ids)?)
        .bind(&quality_metrics_json)
        .bind(error_message)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        // Transition parent automation item to distinct 'handed_off' state so recovery never
        // restarts the automation from scratch while this checkpoint is waiting or running.
        if let Some(item_id) = automation_item_id {
            sqlx::query(
                "UPDATE automation_run_items SET status = 'handed_off', updated_at = ? WHERE id = ? AND status IN ('running', 'queued', 'handed_off')",
            )
            .bind(&now)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        }
        // Return the media file from 'processing' to 'queued' atomically so the next handoff
        // leg can claim it cleanly while ordinary dispatch still excludes active handoffs.
        sqlx::query(
            "UPDATE media_files SET status = 'queued', updated_at = ? WHERE id = ? AND status = 'processing'",
        )
        .bind(&now)
        .bind(file_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(FlowHandoffRecord {
            id,
            file_id: file_id.to_string(),
            library_id: library_id.to_string(),
            flow_id: flow_id.to_string(),
            resume_node_id: resume_node_id.to_string(),
            required_tags: norm_tags,
            require_embedded,
            working_cache_path: working_cache_path.map(str::to_string),
            working_target_container: working_target_container.map(str::to_string),
            working_is_modified,
            flow_variables: flow_variables.clone(),
            automation_item_id: automation_item_id.map(str::to_string),
            source_size_bytes,
            source_mtime_ms,
            flow_snapshot_json: flow_snapshot_json.map(str::to_string),
            sub_flows_snapshot_json: sub_flows_snapshot_json.map(str::to_string),
            allowed_node_ids: allowed_node_ids.to_vec(),
            quality_metrics: quality_metrics.cloned(),
            error_message: error_message.map(str::to_string),
            status: "waiting".to_string(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn has_active_flow_handoffs(&self, library_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM flow_handoffs WHERE library_id = ? AND status IN ('waiting', 'running'))",
        )
        .bind(library_id)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn list_waiting_flow_handoffs(&self, limit: i64) -> Result<Vec<FlowHandoffRecord>> {
        self.list_waiting_flow_handoffs_page(None, limit).await
    }

    pub async fn list_waiting_flow_handoffs_page(
        &self,
        after: Option<(&str, &str)>,
        limit: i64,
    ) -> Result<Vec<FlowHandoffRecord>> {
        let clamped = limit.clamp(1, 5000);
        let rows = if let Some((created_at, id)) = after {
            sqlx::query(
                "SELECT * FROM flow_handoffs WHERE status = 'waiting' AND (created_at > ? OR (created_at = ? AND id > ?)) ORDER BY created_at ASC, id ASC LIMIT ?",
            )
            .bind(created_at)
            .bind(created_at)
            .bind(id)
            .bind(clamped)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT * FROM flow_handoffs WHERE status = 'waiting' ORDER BY created_at ASC, id ASC LIMIT ?",
            )
            .bind(clamped)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(row_to_flow_handoff).collect()
    }

    pub async fn list_active_flow_handoffs(&self, limit: i64) -> Result<Vec<FlowHandoffRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM flow_handoffs WHERE status IN ('waiting', 'running') ORDER BY created_at DESC LIMIT ?",
        )
        .bind(limit.clamp(1, 500))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_flow_handoff).collect()
    }

    /// Atomically claim a waiting handoff and transition its media file to 'processing' so
    /// staging capacity accounting tracks the resumed leg cleanly across ticks.
    pub async fn claim_flow_handoff(&self, id: &str, file_id: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let file_res = sqlx::query(
            "UPDATE media_files SET status = 'processing', updated_at = ? WHERE id = ? AND status != 'processing' AND quarantined_path IS NULL",
        )
        .bind(&now)
        .bind(file_id)
        .execute(&mut *tx)
        .await?;
        if file_res.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(false);
        }
        let res = sqlx::query(
            "UPDATE flow_handoffs SET status = 'running', updated_at = ? WHERE id = ? AND status = 'waiting'",
        )
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn requeue_flow_handoff(&self, id: &str, file_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE flow_handoffs SET status = 'waiting', updated_at = ? WHERE id = ? AND status = 'running'",
        )
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE media_files SET status = 'queued', updated_at = ? WHERE id = ? AND status = 'processing'",
        )
        .bind(&now)
        .bind(file_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn finish_flow_handoff(&self, id: &str, status: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE flow_handoffs SET status = ?, updated_at = ? WHERE id = ?")
            .bind(status)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn queued_counts_by_library(&self) -> Result<HashMap<String, (i64, i64)>> {
        let rows = sqlx::query(
            r#"
            SELECT
                library_id,
                SUM(CASE WHEN status = 'queued' AND quarantined_path IS NULL AND intake_since_ms IS NULL THEN 1 ELSE 0 END) AS q_transcode,
                SUM(CASE WHEN health_status = 'queued' AND status NOT IN ('processing', 'hold') AND quarantined_path IS NULL AND intake_since_ms IS NULL THEN 1 ELSE 0 END) AS q_health
            FROM media_files
            GROUP BY library_id
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::new();
        for r in rows {
            let lid: String = r.get("library_id");
            let qt: i64 = r.get("q_transcode");
            let qh: i64 = r.get("q_health");
            out.insert(lid, (qt, qh));
        }
        Ok(out)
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

    pub async fn get_backup_schedule_config(&self) -> Result<BackupScheduleConfig> {
        match self.get_setting("backup_schedule").await? {
            Some(v) => Ok(serde_json::from_value(v).unwrap_or_default()),
            None => Ok(BackupScheduleConfig::default()),
        }
    }

    pub async fn set_backup_schedule_config(&self, cfg: &BackupScheduleConfig) -> Result<()> {
        let v = serde_json::to_value(cfg)?;
        self.set_setting("backup_schedule", &v).await
    }

    pub async fn get_backup_schedule_state(&self) -> Result<BackupScheduleState> {
        match self.get_setting("backup_schedule_state").await? {
            Some(v) => Ok(serde_json::from_value(v).unwrap_or_default()),
            None => Ok(BackupScheduleState::default()),
        }
    }

    pub async fn set_backup_schedule_state(&self, st: &BackupScheduleState) -> Result<()> {
        let v = serde_json::to_value(st)?;
        self.set_setting("backup_schedule_state", &v).await
    }

    // ─── Configuration Revision History ──────────────────────────────────────

    pub async fn deleted_configurations(&self) -> Result<Vec<ConfigRevisionRecord>> {
        let rows = sqlx::query(
            r#"SELECT * FROM config_revisions r
               WHERE r.summary = 'Deleted'
                 AND NOT EXISTS (SELECT 1 FROM config_revisions newer
                    WHERE newer.entity_type = r.entity_type AND newer.entity_id = r.entity_id
                      AND newer.revision > r.revision)
                 AND NOT EXISTS (SELECT 1 FROM libraries l WHERE l.id = r.entity_id)
                 AND NOT EXISTS (SELECT 1 FROM flows f WHERE f.id = r.entity_id)
               ORDER BY r.created_at DESC"#,
        ).fetch_all(&self.pool).await?;
        rows.iter().map(row_to_config_revision).collect()
    }

    pub async fn list_config_revisions(
        &self,
        entity_type: ConfigEntityType,
        entity_id: &str,
        limit: i64,
    ) -> Result<Vec<ConfigRevisionRecord>> {
        let capped = limit.clamp(1, MAX_REVISIONS_PER_ENTITY);
        let rows = sqlx::query(
            r#"
            SELECT id, entity_type, entity_id, revision, entity_name, summary, snapshot_json, created_at
            FROM config_revisions
            WHERE entity_type = ? AND entity_id = ?
            ORDER BY revision DESC
            LIMIT ?
            "#,
        )
        .bind(entity_type.as_str())
        .bind(entity_id)
        .bind(capped)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_config_revision).collect()
    }

    pub async fn get_config_revision(
        &self,
        entity_type: ConfigEntityType,
        entity_id: &str,
        revision: i64,
    ) -> Result<Option<ConfigRevisionRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, entity_type, entity_id, revision, entity_name, summary, snapshot_json, created_at
            FROM config_revisions
            WHERE entity_type = ? AND entity_id = ? AND revision = ?
            "#,
        )
        .bind(entity_type.as_str())
        .bind(entity_id)
        .bind(revision)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(row_to_config_revision).transpose()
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
        self.create_flow_with_options(req, None, "Created flow").await
    }

    pub async fn create_flow_with_options(
        &self,
        req: CreateFlowRequest,
        template_key: Option<String>,
        summary: &str,
    ) -> Result<FlowRecord> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let flow = FlowRecord {
            id,
            name: req.name,
            description: req.description,
            version: 1,
            graph: req.graph,
            is_template: req.is_template,
            template_key,
            created_at: now.clone(),
            updated_at: now,
        };
        let mut tx = self.pool.begin().await?;
        Self::insert_flow_tx(&mut tx, &flow, summary).await?;
        tx.commit().await?;
        Ok(flow)
    }

    async fn insert_flow_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        flow: &FlowRecord,
        summary: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO flows (id, name, description, version, graph_json, is_template, template_key, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&flow.id)
        .bind(&flow.name)
        .bind(&flow.description)
        .bind(flow.version)
        .bind(serde_json::to_string(&flow.graph)?)
        .bind(if flow.is_template { 1i64 } else { 0i64 })
        .bind(&flow.template_key)
        .bind(&flow.created_at)
        .bind(&flow.updated_at)
        .execute(&mut **tx)
        .await?;

        let snap = serde_json::to_string(flow)?;
        record_config_revision_tx(
            tx,
            ConfigEntityType::Flow,
            &flow.id,
            &flow.name,
            summary,
            &snap,
            &flow.created_at,
        )
        .await?;
        Ok(())
    }

    /// Save a private copy. Other libraries and automations may still use the previous graph.
    pub async fn assign_stack_flow(
        &self,
        mut library: Library,
        graph: helm_core::FlowGraph,
    ) -> Result<Option<Library>> {
        let now = Utc::now().to_rfc3339();
        let flow = FlowRecord {
            id: Uuid::new_v4().to_string(),
            name: format!("{} · Plugin stack", library.name),
            description: "Ordered plugins with staged output".into(),
            version: 1,
            graph,
            is_template: false,
            template_key: None,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let mut tx = self.pool.begin().await?;
        Self::insert_flow_tx(&mut tx, &flow, "Created library stack").await?;
        let updated = sqlx::query(
            "UPDATE libraries SET flow_id = ?, updated_at = ? WHERE id = ? AND updated_at = ?",
        )
        .bind(&flow.id)
        .bind(&now)
        .bind(&library.id)
        .bind(&library.updated_at)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(None);
        }
        ensure_baseline_revision_tx(
            &mut tx,
            ConfigEntityType::Library,
            &library.id,
            &library.name,
            &serde_json::to_string(&library)?,
            &library.updated_at,
        ).await?;
        library.flow_id = Some(flow.id);
        library.updated_at = now;
        record_config_revision_tx(
            &mut tx,
            ConfigEntityType::Library,
            &library.id,
            &library.name,
            "Assigned plugin stack",
            &serde_json::to_string(&library)?,
            &library.updated_at,
        ).await?;
        tx.commit().await?;
        Ok(Some(library))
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
                template_key: None,
                created_at: now.clone(),
                updated_at: now.clone(),
            };
            sqlx::query(
                r#"
                INSERT INTO flows (id, name, description, version, graph_json, is_template, template_key, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&flow.id)
            .bind(&flow.name)
            .bind(&flow.description)
            .bind(flow.version)
            .bind(serde_json::to_string(&flow.graph)?)
            .bind(if flow.is_template { 1i64 } else { 0i64 })
            .bind(&flow.template_key)
            .bind(&flow.created_at)
            .bind(&flow.updated_at)
            .execute(&mut *tx)
            .await?;

            let snap = serde_json::to_string(&flow)?;
            record_config_revision_tx(
                &mut tx,
                ConfigEntityType::Flow,
                &flow.id,
                &flow.name,
                "Imported flow",
                &snap,
                &flow.created_at,
            )
            .await?;
            created.push(flow);
        }
        tx.commit().await?;
        Ok(created)
    }

    pub async fn update_flow(&self, id: &str, req: UpdateFlowRequest) -> Result<Option<FlowRecord>> {
        self.update_flow_with_options(id, req, None, false).await
    }

    pub async fn update_flow_with_options(
        &self,
        id: &str,
        req: UpdateFlowRequest,
        custom_summary: Option<&str>,
        force_bump_version: bool,
    ) -> Result<Option<FlowRecord>> {
        let Some(before) = self.get_flow(id).await? else {
            return Ok(None);
        };
        if req.expected_updated_at.as_ref().is_some_and(|stamp| stamp != &before.updated_at) {
            return Err(FlowEditConflict.into());
        }
        let mut flow = before.clone();
        let mut bumped = false;
        if let Some(v) = req.name {
            flow.name = v;
        }
        if let Some(v) = req.description {
            flow.description = v;
        }
        if let Some(v) = req.graph {
            flow.graph = v;
            flow.version += 1;
            bumped = true;
        }
        if force_bump_version && !bumped {
            flow.version += 1;
        }
        if let Some(v) = req.is_template {
            flow.is_template = v;
        }
        flow.updated_at = Utc::now().to_rfc3339();

        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            UPDATE flows SET
                name = ?, description = ?, version = ?, graph_json = ?,
                is_template = ?, updated_at = ?
            WHERE id = ? AND updated_at = ?
            "#,
        )
        .bind(&flow.name)
        .bind(&flow.description)
        .bind(flow.version)
        .bind(serde_json::to_string(&flow.graph)?)
        .bind(if flow.is_template { 1i64 } else { 0i64 })
        .bind(&flow.updated_at)
        .bind(&flow.id)
        .bind(&before.updated_at)
        .execute(&mut *tx)
        .await?;

        if result.rows_affected() != 1 {
            return Err(FlowEditConflict.into());
        }

        let before_snap = serde_json::to_string(&before)?;
        ensure_baseline_revision_tx(
            &mut tx,
            ConfigEntityType::Flow,
            &before.id,
            &before.name,
            &before_snap,
            &before.updated_at,
        )
        .await?;
        let summary = custom_summary
            .map(str::to_string)
            .unwrap_or_else(|| summarize_flow_diff(&before, &flow));
        let after_snap = serde_json::to_string(&flow)?;
        record_config_revision_tx(
            &mut tx,
            ConfigEntityType::Flow,
            &flow.id,
            &flow.name,
            &summary,
            &after_snap,
            &flow.updated_at,
        )
        .await?;
        tx.commit().await?;
        Ok(Some(flow))
    }

    pub async fn restore_flow_snapshot(
        &self,
        id: &str,
        snapshot: &FlowRecord,
        restored_from_rev: i64,
    ) -> Result<Option<FlowRecord>> {
        let req = UpdateFlowRequest {
            expected_updated_at: None,
            name: Some(snapshot.name.clone()),
            description: Some(snapshot.description.clone()),
            graph: Some(snapshot.graph.clone()),
            is_template: Some(snapshot.is_template),
        };
        let label = format!("Restored from revision #{restored_from_rev}");
        self.update_flow_with_options(id, req, Some(&label), true)
            .await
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
        let mut tx = self.pool.begin().await?;
        // Capture legacy records that predate revision history as well.
        if let Some(row) = sqlx::query("SELECT * FROM flows WHERE id = ?")
            .bind(id).fetch_optional(&mut *tx).await? {
            let snapshot = row_to_flow(&row)?;
            record_config_revision_tx(&mut tx, ConfigEntityType::Flow, id, &snapshot.name,
                "Deleted", &serde_json::to_string(&snapshot)?, &Utc::now().to_rfc3339()).await?;
        }
        let res = sqlx::query("DELETE FROM flows WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if res.rows_affected() > 0 {
            let _ = self.reconcile_orphaned_automation_runs(false).await;
        }
        Ok(res.rows_affected() > 0)
    }

    // ─── Global Flow Variables ───────────────────────────────────────────────

    pub async fn get_global_variables(&self) -> Result<BTreeMap<String, String>> {
        let raw = self.get_setting("global_variables").await?;
        let Some(raw) = raw else {
            return Ok(BTreeMap::new());
        };
        let parsed: BTreeMap<String, String> = serde_json::from_value(raw).unwrap_or_default();
        Ok(sanitize_variables(parsed))
    }

    pub async fn set_global_variables(
        &self,
        vars: BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        let clean = sanitize_variables(vars);
        let val = serde_json::to_value(&clean)?;
        self.set_setting("global_variables", &val).await?;
        Ok(clean)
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
        let target_library_ids = normalize_string_id_list(req.target_library_ids, req.target_library_id.as_deref());
        let target_library_id = req
            .target_library_id
            .filter(|s| !s.trim().is_empty())
            .or_else(|| target_library_ids.first().cloned());
        let target_node_ids = normalize_string_id_list(req.target_node_ids, None);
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
            target_library_id,
            target_library_ids,
            target_node_ids,
            flow_id: req.flow_id.filter(|s| !s.trim().is_empty()),
            action_config: if req.action_config.is_null() {
                serde_json::json!({})
            } else {
                req.action_config
            },
            allow_overlap: req.allow_overlap,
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
                action_type, target_library_id, target_library_ids_json, target_node_ids_json,
                flow_id, action_config_json, allow_overlap,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&rec.id)
        .bind(&rec.name)
        .bind(if rec.enabled { 1i64 } else { 0i64 })
        .bind(&rec.trigger_type)
        .bind(rec.trigger_config.to_string())
        .bind(&rec.action_type)
        .bind(&rec.target_library_id)
        .bind(serde_json::to_string(&rec.target_library_ids)?)
        .bind(serde_json::to_string(&rec.target_node_ids)?)
        .bind(&rec.flow_id)
        .bind(rec.action_config.to_string())
        .bind(if rec.allow_overlap { 1i64 } else { 0i64 })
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
            rec.target_library_id = v.filter(|s| !s.trim().is_empty());
            if req.target_library_ids.is_none() {
                rec.target_library_ids = rec
                    .target_library_id
                    .iter()
                    .cloned()
                    .collect();
            }
        }
        if let Some(v) = req.target_library_ids {
            rec.target_library_ids = normalize_string_id_list(v, None);
            rec.target_library_id = rec.target_library_ids.first().cloned();
        }
        if let Some(v) = req.target_node_ids {
            rec.target_node_ids = normalize_string_id_list(v, None);
        }
        if let Some(v) = req.flow_id {
            rec.flow_id = v.filter(|s| !s.trim().is_empty());
        }
        if let Some(v) = req.action_config {
            rec.action_config = v;
        }
        if let Some(v) = req.allow_overlap {
            rec.allow_overlap = v;
        }
        rec.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE automations SET
                name = ?, enabled = ?, trigger_type = ?, trigger_config_json = ?,
                action_type = ?, target_library_id = ?, target_library_ids_json = ?,
                target_node_ids_json = ?, flow_id = ?, action_config_json = ?,
                allow_overlap = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&rec.name)
        .bind(if rec.enabled { 1i64 } else { 0i64 })
        .bind(&rec.trigger_type)
        .bind(rec.trigger_config.to_string())
        .bind(&rec.action_type)
        .bind(&rec.target_library_id)
        .bind(serde_json::to_string(&rec.target_library_ids)?)
        .bind(serde_json::to_string(&rec.target_node_ids)?)
        .bind(&rec.flow_id)
        .bind(rec.action_config.to_string())
        .bind(if rec.allow_overlap { 1i64 } else { 0i64 })
        .bind(&rec.updated_at)
        .bind(&rec.id)
        .execute(&self.pool)
        .await?;
        Ok(Some(rec))
    }

    pub async fn has_running_automation_run(&self, automation_id: &str) -> Result<bool> {
        let _ = self.reconcile_orphaned_automation_runs(false).await;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_runs WHERE automation_id = ? AND status = 'running'",
        )
        .bind(automation_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count > 0)
    }

    /// Atomically create a `running` automation run and enqueue all of its items in one SQLite
    /// transaction so an insertion error can never leave a permanently stuck `running` run.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_automation_run_with_items(
        &self,
        automation_id: &str,
        trigger_source: &str,
        message: &str,
        flow_id: &str,
        target_library_ids: &[String],
        allowed_node_ids: &[String],
        file_scope: &str,
        files: &[MediaFile],
    ) -> Result<AutomationRunRecord> {
        self.enqueue_automation(automation_id, trigger_source, message, flow_id, target_library_ids,
            allowed_node_ids, file_scope, files, &serde_json::Value::Null).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_automation(
        &self,
        automation_id: &str,
        trigger_source: &str,
        message: &str,
        flow_id: &str,
        target_library_ids: &[String],
        allowed_node_ids: &[String],
        file_scope: &str,
        files: &[MediaFile],
        options: &serde_json::Value,
    ) -> Result<AutomationRunRecord> {
        let immediate = options["executeImmediately"] == true;
        let priority = if !immediate { 0 } else if options["bypassWorkerLimits"] == true { 2 } else { 1 };
        let skip_staging = immediate && options["bypassStagedFileLimit"] == true;
        let payload = options.get("payload").map(|p| p.to_string()).unwrap_or_else(|| "{}".into());
        let now = Utc::now().to_rfc3339();
        let run_id = Uuid::new_v4().to_string();
        let nodes_json = serde_json::to_string(allowed_node_ids)?;
        let libs_json = serde_json::to_string(target_library_ids)?;
        let total_files = files.len() as i64;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO automation_runs (
                id, automation_id, trigger_source, status, message,
                target_flow_id, target_library_ids_json, target_node_ids_json,
                total_files, completed_files, failed_files, skipped_files,
                started_at, finished_at, payload_json
            ) VALUES (?, ?, ?, 'running', ?, ?, ?, ?, ?, 0, 0, 0, ?, NULL, ?)
            "#,
        )
        .bind(&run_id)
        .bind(automation_id)
        .bind(trigger_source)
        .bind(message)
        .bind(flow_id)
        .bind(&libs_json)
        .bind(&nodes_json)
        .bind(total_files)
        .bind(&now)
        .bind(payload)
        .execute(&mut *tx)
        .await?;

        for (idx, f) in files.iter().enumerate() {
            let item_id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO automation_run_items (
                    id, run_id, automation_id, file_id, library_id, flow_id,
                    allowed_node_ids_json, seq, file_scope, status, created_at, updated_at,
                    launch_priority, bypass_staging
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?, ?)
                "#,
            )
            .bind(&item_id)
            .bind(&run_id)
            .bind(automation_id)
            .bind(&f.id)
            .bind(&f.library_id)
            .bind(flow_id)
            .bind(&nodes_json)
            .bind(idx as i64)
            .bind(file_scope)
            .bind(&now)
            .bind(&now)
            .bind(priority)
            .bind(skip_staging)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        Ok(AutomationRunRecord {
            id: run_id,
            automation_id: automation_id.to_string(),
            trigger_source: trigger_source.to_string(),
            status: "running".to_string(),
            message: message.to_string(),
            target_flow_id: Some(flow_id.to_string()),
            target_library_ids: target_library_ids.to_vec(),
            target_node_ids: allowed_node_ids.to_vec(),
            total_files,
            completed_files: 0,
            failed_files: 0,
            skipped_files: 0,
            started_at: now,
            finished_at: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_automation_run(
        &self,
        automation_id: &str,
        trigger_source: &str,
        status: &str,
        message: &str,
        target_flow_id: Option<&str>,
        target_library_ids: &[String],
        target_node_ids: &[String],
        total_files: i64,
        finished: bool,
    ) -> Result<AutomationRunRecord> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let finished_at = if finished { Some(now.clone()) } else { None };
        sqlx::query(
            r#"
            INSERT INTO automation_runs (
                id, automation_id, trigger_source, status, message,
                target_flow_id, target_library_ids_json, target_node_ids_json,
                total_files, completed_files, failed_files, skipped_files,
                started_at, finished_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, 0, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(automation_id)
        .bind(trigger_source)
        .bind(status)
        .bind(message)
        .bind(target_flow_id)
        .bind(serde_json::to_string(target_library_ids)?)
        .bind(serde_json::to_string(target_node_ids)?)
        .bind(total_files)
        .bind(&now)
        .bind(&finished_at)
        .execute(&self.pool)
        .await?;

        Ok(AutomationRunRecord {
            id,
            automation_id: automation_id.to_string(),
            trigger_source: trigger_source.to_string(),
            status: status.to_string(),
            message: message.to_string(),
            target_flow_id: target_flow_id.map(str::to_string),
            target_library_ids: target_library_ids.to_vec(),
            target_node_ids: target_node_ids.to_vec(),
            total_files,
            completed_files: 0,
            failed_files: 0,
            skipped_files: 0,
            started_at: now,
            finished_at,
        })
    }

    pub async fn finish_automation_run(
        &self,
        run_id: &str,
        status: &str,
        message: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE automation_runs SET status = ?, message = ?, finished_at = ? WHERE id = ?",
        )
        .bind(status)
        .bind(message)
        .bind(&now)
        .bind(run_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_automation_runs(
        &self,
        automation_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AutomationRunRecord>> {
        let lim = limit.clamp(1, 200);
        let rows = if let Some(aid) = automation_id {
            sqlx::query(
                "SELECT * FROM automation_runs WHERE automation_id = ? ORDER BY started_at DESC LIMIT ?",
            )
            .bind(aid)
            .bind(lim)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query("SELECT * FROM automation_runs ORDER BY started_at DESC LIMIT ?")
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
        };
        rows.iter().map(row_to_automation_run).collect()
    }

    pub async fn list_files_for_automation_scope(
        &self,
        library_ids: &[String],
        scope: &str,
    ) -> Result<Vec<MediaFile>> {
        if library_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ph = library_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let status_clause = match scope.trim().to_ascii_lowercase().as_str() {
            "all" | "all_eligible" => "status IN ('queued', 'completed', 'skipped', 'error')",
            "errors" | "error" => "status = 'error'",
            "unprocessed" => "status IN ('queued', 'error')",
            _ => "status = 'queued'",
        };
        let sql = format!(
            "SELECT * FROM media_files WHERE library_id IN ({ph}) AND {status_clause} AND quarantined_path IS NULL AND intake_since_ms IS NULL ORDER BY queue_priority DESC, created_at ASC, id ASC"
        );
        let mut q = sqlx::query(&sql);
        for id in library_ids {
            q = q.bind(id);
        }
        let rows = q.fetch_all(&self.pool).await?;
        rows.iter().map(row_to_file).collect()
    }

    pub async fn enqueue_automation_run_items(
        &self,
        run_id: &str,
        automation_id: &str,
        flow_id: &str,
        allowed_node_ids: &[String],
        files: &[MediaFile],
    ) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let nodes_json = serde_json::to_string(allowed_node_ids)?;
        let mut tx = self.pool.begin().await?;
        for f in files {
            let item_id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO automation_run_items (
                    id, run_id, automation_id, file_id, library_id, flow_id,
                    allowed_node_ids_json, status, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?)
                "#,
            )
            .bind(&item_id)
            .bind(run_id)
            .bind(automation_id)
            .bind(&f.id)
            .bind(&f.library_id)
            .bind(flow_id)
            .bind(&nodes_json)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE automation_runs SET total_files = ? WHERE id = ?")
            .bind(files.len() as i64)
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(files.len())
    }

    pub async fn list_queued_automation_run_items(&self, limit: i64) -> Result<Vec<AutomationRunItem>> {
        self.list_queued_automation_run_items_page(None, limit).await
    }

    pub async fn list_queued_automation_run_items_page(
        &self,
        after: Option<(i64, &str, i64, &str)>,
        limit: i64,
    ) -> Result<Vec<AutomationRunItem>> {
        let clamped = limit.clamp(1, 5000);
        let rows = if let Some((priority, created_at, seq, id)) = after {
            sqlx::query(
                r#"
                SELECT * FROM automation_run_items
                WHERE status = 'queued'
                  AND (launch_priority < ? OR (launch_priority = ? AND (created_at, seq, id) > (?, ?, ?)))
                ORDER BY launch_priority DESC, created_at ASC, seq ASC, id ASC
                LIMIT ?
                "#,
            )
            .bind(priority)
            .bind(priority)
            .bind(created_at)
            .bind(seq)
            .bind(id)
            .bind(clamped)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT * FROM automation_run_items WHERE status = 'queued' ORDER BY launch_priority DESC, created_at ASC, seq ASC, id ASC LIMIT ?",
            )
            .bind(clamped)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(row_to_automation_run_item).collect()
    }

    pub async fn get_automation_item_allowed_nodes(&self, item_id: &str) -> Result<Vec<String>> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT allowed_node_ids_json FROM automation_run_items WHERE id = ?",
        )
        .bind(item_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(raw
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default())
    }

    /// Atomically revalidate a media file against the automation item's scope & live state
    /// (rejecting newly held, staged, quarantined, processing, or handoff-owned files) and
    /// transition BOTH `automation_run_items.status = 'running'` and `media_files.status = 'processing'`
    /// so staging capacity accounting tracks every automation job cleanly.
    pub async fn claim_automation_run_item_with_file(
        &self,
        item_id: &str,
        file_id: &str,
        file_scope: &str,
    ) -> Result<std::result::Result<(), &'static str>> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        // Acquire write lock first by tentatively claiming the queued automation item
        let claim_res = sqlx::query(
            "UPDATE automation_run_items SET status = 'running', updated_at = ? WHERE id = ? AND status = 'queued'",
        )
        .bind(&now)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;
        if claim_res.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(Err("already_claimed"));
        }

        let item_meta = sqlx::query(
            "SELECT retried FROM automation_run_items WHERE id = ?",
        )
        .bind(item_id)
        .fetch_one(&mut *tx)
        .await?;
        let retried: i64 = item_meta.try_get("retried").unwrap_or(0);

        let file_row = sqlx::query(
            "SELECT status, quarantined_path, intake_since_ms FROM media_files WHERE id = ?",
        )
        .bind(file_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(fr) = file_row else {
            tx.rollback().await?;
            return Ok(Err("missing"));
        };
        let status: String = fr.get("status");
        let quarantined: Option<String> = fr.get("quarantined_path");
        let intake: Option<i64> = fr.get("intake_since_ms");
        if quarantined.is_some() {
            tx.rollback().await?;
            return Ok(Err("quarantined"));
        }
        if intake.is_some() {
            tx.rollback().await?;
            return Ok(Err("busy"));
        }
        if status == "processing" {
            tx.rollback().await?;
            return Ok(Err("busy"));
        }
        if status == "hold" || status == "staged" {
            tx.rollback().await?;
            return Ok(Err("ineligible_status"));
        }
        let scope_ok = (retried != 0 && status == "queued")
            || match file_scope.trim().to_ascii_lowercase().as_str() {
                "all" | "all_eligible" => {
                    matches!(status.as_str(), "queued" | "completed" | "skipped" | "error")
                }
                "errors" | "error" => status == "error",
                "unprocessed" => matches!(status.as_str(), "queued" | "error"),
                _ => status == "queued",
            };
        if !scope_ok {
            tx.rollback().await?;
            return Ok(Err("ineligible_scope"));
        }

        let active_handoff: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM flow_handoffs WHERE file_id = ? AND status IN ('waiting', 'running')",
        )
        .bind(file_id)
        .fetch_one(&mut *tx)
        .await?;
        if active_handoff > 0 {
            tx.rollback().await?;
            return Ok(Err("busy"));
        }

        // Persist the original pre-claim file status once so any retry/requeue can restore it
        // faithfully (e.g. keeping 'error' files eligible for an errors-scope automation).
        sqlx::query(
            "UPDATE automation_run_items SET previous_file_status = COALESCE(previous_file_status, ?) WHERE id = ?",
        )
        .bind(&status)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;

        let upd = sqlx::query(
            "UPDATE media_files SET status = 'processing', updated_at = ? WHERE id = ? AND status = ?",
        )
        .bind(&now)
        .bind(file_id)
        .bind(&status)
        .execute(&mut *tx)
        .await?;
        if upd.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(Err("busy"));
        }

        tx.commit().await?;
        Ok(Ok(()))
    }

    pub async fn requeue_automation_run_item(&self, item_id: &str, file_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            r#"
            UPDATE automation_run_items
            SET status = 'queued', job_id = NULL, retried = 1, updated_at = ?
            WHERE id = ? AND status = 'running'
              AND NOT EXISTS (
                  SELECT 1 FROM flow_handoffs h
                  WHERE h.automation_item_id = automation_run_items.id
                    AND h.status IN ('waiting', 'running')
              )
            "#,
        )
        .bind(&now)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() > 0 {
            let prev: Option<String> = sqlx::query_scalar(
                "SELECT previous_file_status FROM automation_run_items WHERE id = ?",
            )
            .bind(item_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            let restore_status = match prev.as_deref() {
                Some("queued" | "completed" | "skipped" | "error") => prev.as_deref().unwrap(),
                _ => "queued",
            };
            sqlx::query(
                "UPDATE media_files SET status = ?, updated_at = ? WHERE id = ? AND status = 'processing'",
            )
            .bind(restore_status)
            .bind(&now)
            .bind(file_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn complete_automation_run_item(
        &self,
        item_id: &str,
        outcome: &str, // "completed" | "skipped" | "failed" | "cancelled"
        job_id: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        // Acquire SQLite RESERVED write lock FIRST before any SELECT to eliminate deferred
        // read-to-write upgrade deadlocks under concurrent worker completions.
        let upd = sqlx::query(
            "UPDATE automation_run_items SET status = ?, job_id = COALESCE(?, job_id), error_message = ?, updated_at = ? WHERE id = ?",
        )
        .bind(outcome)
        .bind(job_id)
        .bind(error_message)
        .bind(&now)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;
        if upd.rows_affected() == 0 {
            tx.commit().await?;
            return Ok(());
        }

        let row = sqlx::query(
            "SELECT run_id, automation_id FROM automation_run_items WHERE id = ?",
        )
        .bind(item_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(());
        };
        let run_id: String = row.get("run_id");
        let automation_id: String = row.get("automation_id");

        let completed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_run_items WHERE run_id = ? AND status = 'completed'",
        )
        .bind(&run_id)
        .fetch_one(&mut *tx)
        .await?;
        let skipped: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_run_items WHERE run_id = ? AND status = 'skipped'",
        )
        .bind(&run_id)
        .fetch_one(&mut *tx)
        .await?;
        let failed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_run_items WHERE run_id = ? AND status IN ('failed', 'cancelled')",
        )
        .bind(&run_id)
        .fetch_one(&mut *tx)
        .await?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automation_run_items WHERE run_id = ? AND status IN ('queued', 'running', 'handed_off')",
        )
        .bind(&run_id)
        .fetch_one(&mut *tx)
        .await?;

        let summary = format!(
            "Flow run: {completed} completed, {skipped} skipped, {failed} failed ({remaining} remaining)"
        );

        if remaining == 0 {
            let final_status = if failed > 0 { "error" } else { "ok" };
            let final_msg = format!(
                "Flow run finished: {completed} completed, {skipped} skipped, {failed} failed"
            );
            sqlx::query(
                r#"
                UPDATE automation_runs
                SET completed_files = ?, skipped_files = ?, failed_files = ?,
                    status = ?, message = ?, finished_at = ?
                WHERE id = ?
                "#,
            )
            .bind(completed)
            .bind(skipped)
            .bind(failed)
            .bind(final_status)
            .bind(&final_msg)
            .bind(&now)
            .bind(&run_id)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE automations SET last_run_at = ?, last_status = ?, last_message = ?, updated_at = ? WHERE id = ?",
            )
            .bind(&now)
            .bind(final_status)
            .bind(&final_msg)
            .bind(&now)
            .bind(&automation_id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                r#"
                UPDATE automation_runs
                SET completed_files = ?, skipped_files = ?, failed_files = ?, message = ?
                WHERE id = ?
                "#,
            )
            .bind(completed)
            .bind(skipped)
            .bind(failed)
            .bind(&summary)
            .bind(&run_id)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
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
        let res = sqlx::query("DELETE FROM automations WHERE id = ? AND NOT EXISTS (SELECT 1 FROM automation_runs WHERE automation_id=automations.id AND status='running')")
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
                COALESCE(SUM(CASE WHEN status = 'queued' AND intake_since_ms IS NULL THEN 1 ELSE 0 END), 0) as queued_transcode,
                COALESCE(SUM(CASE WHEN status = 'processing' THEN 1 ELSE 0 END), 0) as processing,
                COALESCE(SUM(CASE WHEN status = 'staged' THEN 1 ELSE 0 END), 0) as staged,
                COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0) as completed,
                COALESCE(SUM(CASE WHEN status = 'skipped' THEN 1 ELSE 0 END), 0) as skipped,
                COALESCE(SUM(CASE WHEN status = 'error' THEN 1 ELSE 0 END), 0) as transcode_errors,
                COALESCE(SUM(CASE WHEN status = 'hold' OR intake_since_ms IS NOT NULL THEN 1 ELSE 0 END), 0) as hold,
                COALESCE(SUM(CASE WHEN health_status = 'queued' AND intake_since_ms IS NULL AND status != 'hold' THEN 1 ELSE 0 END), 0) as health_queued,
                COALESCE(SUM(CASE WHEN health_status = 'healthy' THEN 1 ELSE 0 END), 0) as healthy,
                COALESCE(SUM(CASE WHEN health_status IN ('corrupted', 'error') THEN 1 ELSE 0 END), 0) as health_errors,
                COALESCE(SUM(CASE WHEN quarantined_path IS NOT NULL THEN 1 ELSE 0 END), 0) as quarantined,
                COALESCE(SUM(size_bytes), 0) as total_size_bytes,
                COALESCE(SUM(original_size_bytes), 0) as original_size_bytes
            FROM media_files
            "#,
        )
        .fetch_one(&self.pool)
        .await?;

        let total_size_bytes: i64 = row.get("total_size_bytes");
        let original_size_bytes: i64 = row.get("original_size_bytes");
        let space_saved_bytes = sqlx::query_scalar(
            "SELECT COALESCE(SUM(removed_bytes - written_bytes), 0) FROM storage_changes",
        )
        .fetch_one(&self.pool)
        .await?;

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
            quarantined: row.get("quarantined"),
            total_size_bytes,
            original_size_bytes,
            space_saved_bytes,
            active_jobs,
            libraries_count: lib_row.get("total"),
            paused_libraries: lib_row.get("paused"),
            online_nodes,
            waiting_reasons: Vec::new(),
            server_version: server_version.to_string(),
            uptime_secs,
        })
    }

    pub async fn analytics_summary(&self) -> Result<AnalyticsSummary> {
        self.analytics_summary_filtered("30d", None).await
    }

    pub async fn analytics_summary_filtered(
        &self,
        range: &str,
        library_id: Option<&str>,
    ) -> Result<AnalyticsSummary> {
        let normalized_range = match range.trim().to_ascii_lowercase().as_str() {
            "7d" => "7d",
            "30d" => "30d",
            "90d" => "90d",
            "all" => "all",
            _ => "30d",
        };
        let cutoff_iso = storage_cutoff(normalized_range);
        let lib_filter = library_id.map(str::trim).filter(|s| !s.is_empty());
        let file_where = if lib_filter.is_some() {
            " WHERE library_id = ?"
        } else {
            ""
        };

        let by_codec = self
            .bucket_query_opt(
                &format!("SELECT COALESCE(NULLIF(video_codec, ''), 'unknown') as name, COUNT(*) as count, COALESCE(SUM(size_bytes), 0) as size_bytes FROM media_files{file_where} GROUP BY name ORDER BY count DESC"),
                lib_filter,
            )
            .await?;
        let by_container = self
            .bucket_query_opt(
                &format!("SELECT COALESCE(NULLIF(LOWER(extension), ''), 'unknown') as name, COUNT(*) as count, COALESCE(SUM(size_bytes), 0) as size_bytes FROM media_files{file_where} GROUP BY name ORDER BY count DESC"),
                lib_filter,
            )
            .await?;
        let by_resolution = self
            .bucket_query_opt(
                &format!(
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
                    FROM media_files{file_where}
                    GROUP BY name
                    ORDER BY count DESC
                    "#
                ),
                lib_filter,
            )
            .await?;
        let by_status = self
            .bucket_query_opt(
                &format!(
                    "SELECT CASE WHEN intake_since_ms IS NOT NULL AND status = 'queued' THEN 'intake' ELSE status END as name, COUNT(*) as count, COALESCE(SUM(size_bytes), 0) as size_bytes FROM media_files{file_where} GROUP BY name ORDER BY count DESC"
                ),
                lib_filter,
            )
            .await?;

        let totals_sql = format!(
            "SELECT COUNT(*) as total_files, COALESCE(SUM(size_bytes), 0) as total_size_bytes FROM media_files{file_where}"
        );
        let mut tq = sqlx::query(&totals_sql);
        if let Some(lid) = lib_filter {
            tq = tq.bind(lid);
        }
        let totals = tq.fetch_one(&self.pool).await?;
        let total_size_bytes: i64 = totals.get("total_size_bytes");
        let baselines = self.load_stats_baselines().await?;
        let mut libraries = BTreeMap::new();
        for row in sqlx::query(
            "SELECT l.id, l.name, COUNT(m.id) AS count,
                    COALESCE(SUM(m.size_bytes), 0) AS current_size,
                    COALESCE(SUM(m.original_size_bytes), 0) AS original_size
             FROM libraries l LEFT JOIN media_files m ON m.library_id = l.id
             WHERE ?1 IS NULL OR l.id = ?1 GROUP BY l.id",
        )
        .bind(lib_filter)
        .fetch_all(&self.pool)
        .await?
        {
            let stat = LibrarySavingsStat {
                library_id: row.get("id"),
                library_name: row.get("name"),
                file_count: row.get("count"),
                current_size_bytes: row.get("current_size"),
                original_size_bytes: row.get("original_size"),
                space_saved_bytes: 0,
            };
            libraries.insert(stat.library_id.clone(), stat);
        }

        let (
            legacy_estimate_bytes,
            nodes,
            days,
            attempted_savings_bytes,
            reclaimed_bytes,
            growth_bytes,
            space_saved_bytes,
        ) = if !baselines.is_empty() {
            let agg = self
                .aggregate_analytics_with_baselines(
                    cutoff_iso.as_deref(),
                    lib_filter,
                    &baselines,
                    &mut libraries,
                )
                .await?;
            (
                agg.legacy_estimate_bytes,
                agg.nodes,
                agg.days,
                agg.attempted_savings_bytes,
                agg.reclaimed_bytes,
                agg.growth_bytes,
                agg.space_saved_bytes,
            )
        } else {
            let legacy_estimate_bytes = sqlx::query_scalar(
                "SELECT SUM(estimated_bytes) FROM storage_legacy_estimates WHERE ?1 IS NULL OR library_id = ?1",
            )
            .bind(lib_filter)
            .fetch_one(&self.pool)
            .await?;

            // A job can finish long before its output is approved, or never be
            // approved. Aggregate attempts and publications on their own clocks.
            let mut nodes = BTreeMap::new();
            let mut days = BTreeMap::new();
            let mut attempted_savings_bytes = 0i64;
            for row in sqlx::query(
                "SELECT substr(COALESCE(j.finished_at, j.started_at), 1, 10) AS day,
                        j.node_id, COALESCE(n.name, j.node_id) AS node_name,
                        COUNT(*) AS total,
                        SUM(j.status IN ('completed', 'staged')) AS completed,
                        SUM(j.status = 'failed') AS failed,
                        SUM(j.status = 'cancelled') AS cancelled,
                        SUM(CASE WHEN j.job_type = 'transcode' AND j.status IN ('completed', 'staged')
                                 AND j.output_size_bytes IS NOT NULL
                                 THEN j.input_size_bytes - j.output_size_bytes ELSE 0 END) AS attempted
                 FROM jobs j LEFT JOIN nodes n ON n.id = j.node_id
                 WHERE j.automation_item_id IS NULL AND j.status IN ('completed', 'staged', 'failed', 'cancelled')
                   AND (?1 IS NULL OR COALESCE(j.finished_at, j.started_at) >= ?1)
                   AND (?2 IS NULL OR j.library_id = ?2)
                 GROUP BY day, j.node_id",
            )
            .bind(cutoff_iso.as_deref())
            .bind(lib_filter)
            .fetch_all(&self.pool)
            .await?
            {
                let node_id: String = row.get("node_id");
                let node = nodes
                    .entry(node_id.clone())
                    .or_insert_with(|| NodeThroughputStat {
                        node_id,
                        node_name: row.get("node_name"),
                        ..Default::default()
                    });
                let date: String = row.get("day");
                let day = days
                    .entry(date.clone())
                    .or_insert_with(|| AnalyticsHistoryPoint {
                        date,
                        ..Default::default()
                    });
                let completed: i64 = row.get("completed");
                let failed: i64 = row.get("failed");
                node.total_jobs += row.get::<i64, _>("total");
                node.completed_jobs += completed;
                node.failed_jobs += failed;
                node.cancelled_jobs += row.get::<i64, _>("cancelled");
                day.completed_jobs += completed;
                day.failed_jobs += failed;
                attempted_savings_bytes += row.get::<i64, _>("attempted");
            }

            let storage = self
                .storage_report(cutoff_iso.as_deref(), lib_filter, None, None)
                .await?;
            for bucket in storage.history {
                let date = bucket.date;
                days.entry(date.clone())
                    .or_insert_with(|| AnalyticsHistoryPoint {
                        date,
                        ..Default::default()
                    })
                    .space_saved_bytes += bucket.space_saved_bytes;
                // Report retention and deletion must not hide a publication.
                let library_id = bucket.library_id;
                libraries
                    .entry(library_id.clone())
                    .or_insert_with(|| LibrarySavingsStat {
                        library_name: format!("Removed library ({library_id})"),
                        library_id,
                        ..Default::default()
                    })
                    .space_saved_bytes += bucket.space_saved_bytes;
                if let Some(node_id) = bucket.node_id {
                    nodes
                        .entry(node_id.clone())
                        .or_insert_with(|| NodeThroughputStat {
                            node_name: bucket.node_name.unwrap_or_else(|| node_id.clone()),
                            node_id,
                            ..Default::default()
                        })
                        .space_saved_bytes += bucket.space_saved_bytes;
                }
            }
            (
                legacy_estimate_bytes,
                nodes,
                days,
                attempted_savings_bytes,
                storage.reclaimed_bytes,
                storage.growth_bytes,
                storage.space_saved_bytes,
            )
        };

        let mut by_library: Vec<_> = libraries.into_values().collect();
        by_library.sort_by_key(|l| Reverse(l.space_saved_bytes));
        let mut node_throughput: Vec<_> = nodes.into_values().collect();
        node_throughput.sort_by_key(|n| Reverse(n.total_jobs));
        let mut jobs_in_range = 0;
        let mut completed_in_range = 0;
        for n in &mut node_throughput {
            jobs_in_range += n.total_jobs;
            completed_in_range += n.completed_jobs;
            let decided = n.completed_jobs + n.failed_jobs;
            if decided > 0 {
                n.success_rate_pct =
                    (n.completed_jobs as f64 * 1000.0 / decided as f64).round() / 10.0;
            }
        }
        let mut running = 0;
        let history_series = days
            .into_values()
            .map(|mut day| {
                running += day.space_saved_bytes;
                day.cumulative_saved_bytes = running;
                day
            })
            .collect();

        let total_decided: i64 = node_throughput
            .iter()
            .map(|n| n.completed_jobs + n.failed_jobs)
            .sum();
        let overall_success_rate_pct = if total_decided == 0 {
            100.0
        } else {
            ((completed_in_range as f64) * 100.0 / (total_decided as f64) * 10.0).round() / 10.0
        };

        Ok(AnalyticsSummary {
            by_codec,
            by_container,
            by_resolution,
            by_status,
            total_files: totals.get("total_files"),
            total_size_bytes,
            space_saved_bytes,
            reclaimed_bytes,
            growth_bytes,
            attempted_savings_bytes,
            legacy_estimate_bytes,
            range: normalized_range.to_string(),
            by_library,
            node_throughput,
            history_series,
            jobs_in_range,
            overall_success_rate_pct,
        })
    }

    async fn bucket_query_opt(
        &self,
        sql: &str,
        library_id: Option<&str>,
    ) -> Result<Vec<BucketCount>> {
        let mut q = sqlx::query(sql);
        if let Some(lid) = library_id {
            q = q.bind(lid);
        }
        let rows = q.fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| BucketCount {
                name: r.get("name"),
                count: r.get("count"),
                size_bytes: r.get("size_bytes"),
            })
            .collect())
    }

    // ─── Read-Only Duplicate Media Detection ─────────────────────────────────

    pub async fn list_files_for_duplicate_scan(
        &self,
        library_id: Option<&str>,
    ) -> Result<Vec<(String, String, i64, i64, Option<String>, Option<String>)>> {
        let rows = if let Some(lid) = library_id.map(str::trim).filter(|s| !s.is_empty()) {
            sqlx::query(
                "SELECT id, abs_path, size_bytes, mtime_ms, inode_key, content_hash_mode FROM media_files WHERE library_id = ? AND quarantined_path IS NULL ORDER BY id ASC",
            )
            .bind(lid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT id, abs_path, size_bytes, mtime_ms, inode_key, content_hash_mode FROM media_files WHERE quarantined_path IS NULL ORDER BY id ASC",
            )
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.get("id"),
                    r.get("abs_path"),
                    r.get("size_bytes"),
                    r.get("mtime_ms"),
                    r.try_get::<Option<String>, _>("inode_key").ok().flatten(),
                    r.try_get::<Option<String>, _>("content_hash_mode")
                        .ok()
                        .flatten(),
                )
            })
            .collect())
    }

    pub async fn update_file_fingerprint_if_unchanged(
        &self,
        file_id: &str,
        expected_size_bytes: i64,
        expected_mtime_ms: i64,
        inode_key: Option<&str>,
        content_hash: Option<&str>,
        mode: Option<&str>,
    ) -> Result<bool> {
        // Never downgrade a verified 'full' SHA-256 hash back to 'sampled' on the exact same
        // physical file (size + mtime + non-null matching inode_key). If the inode changed (e.g.
        // a same-size replacement preserving mtime), overwrite with the freshly computed fingerprint.
        let res = sqlx::query(
            r#"
            UPDATE media_files
            SET inode_key = ?,
                content_hash = CASE
                    WHEN ? = 'sampled'
                         AND content_hash_mode = 'full'
                         AND content_hash IS NOT NULL
                         AND inode_key IS NOT NULL
                         AND ? IS NOT NULL
                         AND inode_key = ?
                    THEN content_hash
                    ELSE ?
                END,
                content_hash_mode = CASE
                    WHEN ? = 'sampled'
                         AND content_hash_mode = 'full'
                         AND content_hash IS NOT NULL
                         AND inode_key IS NOT NULL
                         AND ? IS NOT NULL
                         AND inode_key = ?
                    THEN content_hash_mode
                    ELSE ?
                END
            WHERE id = ? AND size_bytes = ? AND mtime_ms = ? AND quarantined_path IS NULL
            "#,
        )
        .bind(inode_key)
        .bind(mode)
        .bind(inode_key)
        .bind(inode_key)
        .bind(content_hash)
        .bind(mode)
        .bind(inode_key)
        .bind(inode_key)
        .bind(mode)
        .bind(file_id)
        .bind(expected_size_bytes)
        .bind(expected_mtime_ms)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn duplicate_report(&self, library_id: Option<&str>) -> Result<DuplicateReport> {
        let lib_filter = library_id.map(str::trim).filter(|s| !s.is_empty());
        let rows = if let Some(lid) = lib_filter {
            sqlx::query(
                r#"
                SELECT m.id, m.library_id, l.name as library_name, m.file_name, m.relative_path,
                       m.abs_path, m.size_bytes, m.video_codec, m.video_height, m.duration_secs,
                       m.inode_key, m.content_hash, m.content_hash_mode
                FROM media_files m
                JOIN libraries l ON l.id = m.library_id
                WHERE m.library_id = ? AND m.quarantined_path IS NULL
                ORDER BY m.file_name ASC
                "#,
            )
            .bind(lid)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT m.id, m.library_id, l.name as library_name, m.file_name, m.relative_path,
                       m.abs_path, m.size_bytes, m.video_codec, m.video_height, m.duration_secs,
                       m.inode_key, m.content_hash, m.content_hash_mode
                FROM media_files m
                JOIN libraries l ON l.id = m.library_id
                WHERE m.quarantined_path IS NULL
                ORDER BY m.file_name ASC
                "#,
            )
            .fetch_all(&self.pool)
            .await?
        };

        let entries: Vec<DuplicateFileEntry> = rows
            .into_iter()
            .map(|r| DuplicateFileEntry {
                file_id: r.get("id"),
                library_id: r.get("library_id"),
                library_name: r.get("library_name"),
                file_name: r.get("file_name"),
                relative_path: r.get("relative_path"),
                abs_path: r.get("abs_path"),
                size_bytes: r.get("size_bytes"),
                video_codec: r.get("video_codec"),
                video_height: r.get("video_height"),
                duration_secs: r.get("duration_secs"),
                inode_key: r.try_get::<Option<String>, _>("inode_key").ok().flatten(),
                content_hash: r.try_get::<Option<String>, _>("content_hash").ok().flatten(),
                content_hash_mode: r
                    .try_get::<Option<String>, _>("content_hash_mode")
                    .ok()
                    .flatten(),
            })
            .collect();

        let total_indexed_files = entries.len() as i64;
        let hashed_files = entries
            .iter()
            .filter(|e| e.content_hash.as_deref().is_some_and(|s| !s.is_empty()))
            .count() as i64;

        // 1. Hardlink groups (same inode_key -> 0 extra disk space!)
        let mut by_inode: BTreeMap<String, Vec<DuplicateFileEntry>> = BTreeMap::new();
        for e in &entries {
            if let Some(ref ik) = e.inode_key {
                if !ik.is_empty() {
                    by_inode.entry(ik.clone()).or_default().push(e.clone());
                }
            }
        }
        let mut hardlink_groups: Vec<DuplicateGroup> = Vec::new();
        for (ik, files) in by_inode {
            if files.len() >= 2 {
                let label = format!("Hardlink inode {ik} ({} paths, shared storage)", files.len());
                hardlink_groups.push(DuplicateGroup {
                    key: format!("inode:{ik}"),
                    kind: "hardlink".to_string(),
                    label,
                    files,
                    reclaimable_bytes: 0,
                });
            }
        }

        // 2. Exact content hash duplicates across DISTINCT inodes (ONLY full SHA-256 hashes qualify
        //    as confirmed exact duplicates; sampled hashes are classified separately as candidates
        //    with 0 confirmed reclaimable bytes until verified with Full SHA-256).
        let mut by_full_hash: BTreeMap<String, Vec<DuplicateFileEntry>> = BTreeMap::new();
        let mut by_sampled_hash: BTreeMap<String, Vec<DuplicateFileEntry>> = BTreeMap::new();
        for e in &entries {
            if let Some(ref h) = e.content_hash {
                if !h.is_empty() {
                    if e.content_hash_mode.as_deref() == Some("full") {
                        by_full_hash.entry(h.clone()).or_default().push(e.clone());
                    } else {
                        by_sampled_hash.entry(h.clone()).or_default().push(e.clone());
                    }
                }
            }
        }
        let mut exact_hash_groups: Vec<DuplicateGroup> = Vec::new();
        let mut exact_grouped_file_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for (h, files) in by_full_hash {
            // Deduplicate by inode so hardlink aliases of a single physical file don't count as duplicates
            let mut distinct_inodes: HashMap<String, i64> = HashMap::new();
            for f in &files {
                let storage_key = f
                    .inode_key
                    .clone()
                    .unwrap_or_else(|| format!("path:{}", f.file_id));
                distinct_inodes
                    .entry(storage_key)
                    .or_insert(f.size_bytes.max(0));
            }
            if distinct_inodes.len() >= 2 {
                let total_distinct: i64 = distinct_inodes.values().sum();
                let max_one = distinct_inodes.values().copied().max().unwrap_or(0);
                let reclaimable = (total_distinct - max_one).max(0);
                let short = &h[..h.len().min(12)];
                for f in &files {
                    exact_grouped_file_ids.insert(f.file_id.clone());
                }
                exact_hash_groups.push(DuplicateGroup {
                    key: format!("hash:{h}"),
                    kind: "exact_hash".to_string(),
                    label: format!(
                        "Identical content (full SHA-256 {short}…) · {} copies across {} physical file(s)",
                        files.len(),
                        distinct_inodes.len()
                    ),
                    files,
                    reclaimable_bytes: reclaimable,
                });
            }
        }
        exact_hash_groups.sort_by(|a, b| b.reclaimable_bytes.cmp(&a.reclaimable_bytes));

        // 2b. Sampled hash candidates (unverified partial-region matches -> 0 confirmed reclaimable)
        let mut property_groups: Vec<DuplicateGroup> = Vec::new();
        for (h, files) in by_sampled_hash {
            let mut distinct_inodes: HashMap<String, i64> = HashMap::new();
            for f in &files {
                let storage_key = f
                    .inode_key
                    .clone()
                    .unwrap_or_else(|| format!("path:{}", f.file_id));
                distinct_inodes
                    .entry(storage_key)
                    .or_insert(f.size_bytes.max(0));
            }
            if distinct_inodes.len() >= 2 {
                let short = &h[..h.len().min(12)];
                for f in &files {
                    exact_grouped_file_ids.insert(f.file_id.clone());
                }
                property_groups.push(DuplicateGroup {
                    key: format!("sampled:{h}"),
                    kind: "sampled_hash".to_string(),
                    label: format!(
                        "Sampled hash candidate ({short}… — run Full SHA-256 to verify identical bytes) · {} copies across {} physical file(s)",
                        files.len(),
                        distinct_inodes.len()
                    ),
                    files,
                    reclaimable_bytes: 0,
                });
            }
        }

        // 3. Media-property duplicates (normalized title stem + duration within ±2.0s via
        //    sorted proximity clustering instead of fixed bucket boundaries, distinct inodes,
        //    excluding groups already grouped by exact or sampled hash).
        let mut by_stem: BTreeMap<String, Vec<DuplicateFileEntry>> = BTreeMap::new();
        for e in &entries {
            if exact_grouped_file_ids.contains(&e.file_id) {
                continue;
            }
            let stem = normalize_media_stem(&e.file_name);
            if stem.len() < 3 {
                continue;
            }
            by_stem.entry(stem).or_default().push(e.clone());
        }
        let mut prop_clusters: Vec<(String, String, Vec<DuplicateFileEntry>)> = Vec::new();
        for (stem, stem_files) in by_stem {
            let mut with_dur: Vec<(f64, DuplicateFileEntry)> = Vec::new();
            let mut no_dur: Vec<DuplicateFileEntry> = Vec::new();
            for f in stem_files {
                if let Some(d) = f.duration_secs.filter(|d| d.is_finite() && *d > 0.0) {
                    with_dur.push((d, f));
                } else {
                    no_dur.push(f);
                }
            }
            with_dur.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.file_id.cmp(&b.1.file_id))
            });
            let mut cluster_idx = 0usize;
            let mut cur_cluster: Vec<DuplicateFileEntry> = Vec::new();
            let mut cluster_min_dur: Option<f64> = None;
            for (d, f) in with_dur {
                if let Some(min_d) = cluster_min_dur {
                    if (d - min_d) > 2.0 {
                        if !cur_cluster.is_empty() {
                            prop_clusters.push((
                                format!("{stem}::dur{cluster_idx}"),
                                stem.clone(),
                                std::mem::take(&mut cur_cluster),
                            ));
                            cluster_idx += 1;
                        }
                        cluster_min_dur = Some(d);
                    }
                } else {
                    cluster_min_dur = Some(d);
                }
                cur_cluster.push(f);
            }
            if !cur_cluster.is_empty() {
                prop_clusters.push((
                    format!("{stem}::dur{cluster_idx}"),
                    stem.clone(),
                    cur_cluster,
                ));
            }
            if !no_dur.is_empty() {
                prop_clusters.push((format!("{stem}::nodur"), stem, no_dur));
            }
        }
        for (k, display_title, files) in prop_clusters {
            let mut distinct_inodes: HashMap<String, i64> = HashMap::new();
            for f in &files {
                let storage_key = f
                    .inode_key
                    .clone()
                    .unwrap_or_else(|| format!("path:{}", f.file_id));
                distinct_inodes
                    .entry(storage_key)
                    .or_insert(f.size_bytes.max(0));
            }
            if distinct_inodes.len() >= 2 {
                let total_distinct: i64 = distinct_inodes.values().sum();
                let max_one = distinct_inodes.values().copied().max().unwrap_or(0);
                let reclaimable = (total_distinct - max_one).max(0);
                property_groups.push(DuplicateGroup {
                    key: format!("prop:{k}"),
                    kind: "media_properties".to_string(),
                    label: format!(
                        "Matching media properties: \"{display_title}\" ({} files)",
                        files.len()
                    ),
                    files,
                    reclaimable_bytes: reclaimable,
                });
            }
        }
        property_groups.sort_by(|a, b| b.reclaimable_bytes.cmp(&a.reclaimable_bytes));

        let estimated_reclaimable_bytes: i64 = exact_hash_groups
            .iter()
            .chain(property_groups.iter())
            .map(|g| g.reclaimable_bytes)
            .sum();

        Ok(DuplicateReport {
            total_hardlink_groups: hardlink_groups.len(),
            total_exact_duplicate_groups: exact_hash_groups.len(),
            total_property_duplicate_groups: property_groups.len(),
            hardlink_groups,
            exact_hash_groups,
            property_groups,
            estimated_reclaimable_bytes,
            hashed_files,
            total_indexed_files,
        })
    }
}

fn normalize_media_stem(file_name: &str) -> String {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let mut out = String::with_capacity(stem.len());
    let mut last_space = true;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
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
        intake_delay_secs: r.get::<i64, _>("intake_delay_secs") as u32,
        skip_hardlinks: r.get("skip_hardlinks"),
        scan_on_start: r.get("scan_on_start"),
        scanner_threads: r.get::<i64, _>("scanner_threads").clamp(1, 32) as u32,
        scan_interval_secs: r.get::<i64, _>("scan_interval_secs").max(0) as u64,
        paused: r.get::<i64, _>("paused") != 0,
        staging_mode: r.get::<i64, _>("staging_mode") != 0,
        max_staged_files: r.get("max_staged_files"),
        min_cache_free_mib: r.get("min_cache_free_mib"),
        staging_auto_expire_hours: r
            .try_get::<i64, _>("staging_auto_expire_hours")
            .unwrap_or(0)
            .clamp(0, 8760) as u32,
        staging_expire_action: r
            .try_get::<String, _>("staging_expire_action")
            .map(|s| StagingExpireAction::from_str_lossy(&s))
            .unwrap_or_default(),
        quarantine_dir: r
            .try_get::<Option<String>, _>("quarantine_dir")
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty()),
        auto_quarantine_corrupted: r
            .try_get::<i64, _>("auto_quarantine_corrupted")
            .unwrap_or(0)
            != 0,
        schedule,
        health_check_mode: HealthCheckMode::from_str_lossy(r.get("health_check_mode")),
        health_check_gpu: r.try_get::<i64, _>("health_check_gpu").unwrap_or(0) != 0,
        health_check_policy: Some(
            r.try_get::<Option<String>, _>("health_check_policy_json")
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<HealthCheckPolicy>(&s).ok())
                .unwrap_or_else(|| {
                    HealthCheckPolicy::from_legacy(
                        HealthCheckMode::from_str_lossy(r.get("health_check_mode")),
                        r.try_get::<i64, _>("health_check_gpu").unwrap_or(0) != 0,
                    )
                }),
        ),
        transcode_profile,
        flow_id: r.get("flow_id"),
        priority: r.try_get::<i32, _>("priority").unwrap_or(0),
        queue_order: r
            .try_get::<Option<String>, _>("queue_order")
            .ok()
            .flatten()
            .and_then(|s| QueueOrder::from_str_strict(&s).ok()),
        required_node_tags: r
            .try_get::<String, _>("required_node_tags_json")
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .map(normalize_node_tags)
            .unwrap_or_default(),
        variables: r
            .try_get::<String, _>("variables_json")
            .ok()
            .and_then(|s| serde_json::from_str::<BTreeMap<String, String>>(&s).ok())
            .map(sanitize_variables)
            .unwrap_or_default(),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn listed_file(row: &sqlx::sqlite::SqliteRow, issue_column: Option<&str>) -> Result<MediaFile> {
    let mut file = row_to_file(row)?;
    if let Some(column) = issue_column {
        file.last_error = row.try_get(column)?;
    }
    Ok(file)
}

fn row_to_file(r: &sqlx::sqlite::SqliteRow) -> Result<MediaFile> {
    let audio_codecs: Vec<String> = serde_json::from_str(r.get("audio_codecs_json")).unwrap_or_default();
    let audio_languages: Vec<String> = r
        .try_get::<String, _>("audio_languages_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let max_audio_channels: Option<i64> = r
        .try_get::<Option<i64>, _>("max_audio_channels")
        .ok()
        .flatten();
    let has_closed_captions: bool = r
        .try_get::<i64, _>("has_closed_captions")
        .map(|v| v != 0)
        .unwrap_or(false);
    let queue_priority: i32 = r.try_get::<i32, _>("queue_priority").unwrap_or(0);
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
        audio_languages,
        max_audio_channels,
        has_closed_captions,
        subtitle_codecs,
        queue_priority,
        duration_secs: r.get("duration_secs"),
        bitrate_bps: r.get("bitrate_bps"),
        probe_json,
        intake: r
            .get::<Option<i64>, _>("intake_since_ms")
            .map(|since_ms| IntakeHold {
                since_ms,
                check_at_ms: r.get("intake_check_ms"),
                hardlinks: r.get("intake_links"),
                retry: r.get("intake_retry"),
            }),
        staged_cache_path: r.get("staged_cache_path"),
        staged_size_bytes: r.get("staged_size_bytes"),
        staged_source_size_bytes: r.get("staged_source_size_bytes"),
        staged_source_mtime_ms: r.get("staged_source_mtime_ms"),
        staged_reviewed_at: r.try_get("staged_reviewed_at").unwrap_or_default(),
        staged_at: r.try_get::<Option<String>, _>("staged_at").ok().flatten(),
        staged_quality_metrics,
        quarantined_path: r
            .try_get::<Option<String>, _>("quarantined_path")
            .ok()
            .flatten(),
        quarantined_at: r
            .try_get::<Option<String>, _>("quarantined_at")
            .ok()
            .flatten(),
        quarantine_reason: r
            .try_get::<Option<String>, _>("quarantine_reason")
            .ok()
            .flatten(),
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
    let health_check_config: NodeHealthCheckConfig = r
        .try_get::<Option<String>, _>("health_check_config_json")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let path_mappings: Vec<PathMapping> =
        serde_json::from_str(r.get("path_mappings_json")).unwrap_or_default();
    let allowed_library_ids: Vec<String> = r
        .try_get::<String, _>("allowed_library_ids_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let tags: Vec<String> = r
        .try_get::<String, _>("tags_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .map(normalize_node_tags)
        .unwrap_or_default();
    let metrics: NodeMetrics = serde_json::from_str(r.get("metrics_json")).unwrap_or_default();

    let schedule: Vec<bool> = r
        .try_get::<Option<String>, _>("schedule_json")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<Vec<bool>>(&s).ok())
        .filter(|v| v.len() == 168)
        .unwrap_or_else(default_schedule);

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
        health_check_config,
        path_mappings,
        allowed_library_ids,
        tags,
        paused: r.get::<i64, _>("paused") != 0,
        schedule,
        priority: r.get("priority"),
        last_seen_at: r.get("last_seen_at"),
        metrics,
    })
}

fn row_to_flow_handoff(r: &sqlx::sqlite::SqliteRow) -> Result<FlowHandoffRecord> {
    let required_tags: Vec<String> = serde_json::from_str(r.get("required_tags_json"))
        .map(normalize_node_tags)
        .unwrap_or_default();
    let flow_variables: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(r.get("flow_variables_json")).unwrap_or_default();
    let allowed_node_ids: Vec<String> = r
        .try_get::<String, _>("allowed_node_ids_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(FlowHandoffRecord {
        id: r.get("id"),
        file_id: r.get("file_id"),
        library_id: r.get("library_id"),
        flow_id: r.get("flow_id"),
        resume_node_id: r.get("resume_node_id"),
        required_tags,
        require_embedded: r.get::<i64, _>("require_embedded") != 0,
        working_cache_path: r.get("working_cache_path"),
        working_target_container: r.get("working_target_container"),
        working_is_modified: r.get::<i64, _>("working_is_modified") != 0,
        flow_variables,
        automation_item_id: r.get("automation_item_id"),
        source_size_bytes: r.try_get::<Option<i64>, _>("source_size_bytes").ok().flatten(),
        source_mtime_ms: r.try_get::<Option<i64>, _>("source_mtime_ms").ok().flatten(),
        flow_snapshot_json: r.try_get::<Option<String>, _>("flow_snapshot_json").ok().flatten(),
        sub_flows_snapshot_json: r
            .try_get::<Option<String>, _>("sub_flows_snapshot_json")
            .ok()
            .flatten(),
        allowed_node_ids,
        quality_metrics: r
            .try_get::<Option<String>, _>("quality_metrics_json")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<QualityMetricsSummary>(&s).ok()),
        error_message: r
            .try_get::<Option<String>, _>("error_message")
            .ok()
            .flatten(),
        status: r.get("status"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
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

const MAX_REVISIONS_PER_ENTITY: i64 = 50;

async fn ensure_baseline_revision_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    entity_type: ConfigEntityType,
    entity_id: &str,
    entity_name: &str,
    snapshot_json: &str,
    created_at: &str,
) -> Result<()> {
    let existing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM config_revisions WHERE entity_type = ? AND entity_id = ?",
    )
    .bind(entity_type.as_str())
    .bind(entity_id)
    .fetch_one(&mut **tx)
    .await?;
    if existing == 0 {
        record_config_revision_tx(
            tx,
            entity_type,
            entity_id,
            entity_name,
            "Baseline before edit",
            snapshot_json,
            created_at,
        )
        .await?;
    }
    Ok(())
}

async fn record_config_revision_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    entity_type: ConfigEntityType,
    entity_id: &str,
    entity_name: &str,
    summary: &str,
    snapshot_json: &str,
    created_at: &str,
) -> Result<i64> {
    let next_rev: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(revision), 0) + 1 FROM config_revisions WHERE entity_type = ? AND entity_id = ?",
    )
    .bind(entity_type.as_str())
    .bind(entity_id)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        r#"
        INSERT INTO config_revisions (id, entity_type, entity_id, revision, entity_name, summary, snapshot_json, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(Uuid::new_v4().to_string())
    .bind(entity_type.as_str())
    .bind(entity_id)
    .bind(next_rev)
    .bind(entity_name)
    .bind(summary)
    .bind(snapshot_json)
    .bind(created_at)
    .execute(&mut **tx)
    .await?;

    // Retain at most MAX_REVISIONS_PER_ENTITY newest revisions per entity
    sqlx::query(
        r#"
        DELETE FROM config_revisions
        WHERE entity_type = ? AND entity_id = ?
          AND revision <= (
              SELECT COALESCE(MAX(revision), 0) - ?
              FROM config_revisions
              WHERE entity_type = ? AND entity_id = ?
          )
        "#,
    )
    .bind(entity_type.as_str())
    .bind(entity_id)
    .bind(MAX_REVISIONS_PER_ENTITY)
    .bind(entity_type.as_str())
    .bind(entity_id)
    .execute(&mut **tx)
    .await?;

    Ok(next_rev)
}

fn summarize_flow_diff(before: &FlowRecord, after: &FlowRecord) -> String {
    let mut parts: Vec<String> = Vec::new();
    if before.name != after.name {
        parts.push(format!("renamed to '{}'", after.name));
    }
    if before.description != after.description {
        parts.push("updated description".into());
    }
    let before_graph = serde_json::to_string(&before.graph).unwrap_or_default();
    let after_graph = serde_json::to_string(&after.graph).unwrap_or_default();
    if before_graph != after_graph {
        parts.push(format!(
            "graph ({} blocks, {} edges)",
            after.graph.nodes.len(),
            after.graph.edges.len()
        ));
    }
    if before.is_template != after.is_template {
        parts.push(if after.is_template {
            "marked as template".into()
        } else {
            "unmarked as template".into()
        });
    }
    if parts.is_empty() {
        "Saved flow".into()
    } else {
        format!("Updated {}", parts.join(", "))
    }
}

fn summarize_library_diff(before: &Library, after: &Library) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if before.name != after.name {
        parts.push("name");
    }
    if before.source_paths != after.source_paths
        || before.cache_dir != after.cache_dir
        || before.output_dir != after.output_dir
    {
        parts.push("paths");
    }
    if before.container_filter != after.container_filter
        || before.exclude_patterns != after.exclude_patterns
        || before.folder_watch != after.folder_watch
        || before.scan_interval_secs != after.scan_interval_secs
        || before.intake_delay_secs != after.intake_delay_secs
        || before.skip_hardlinks != after.skip_hardlinks
        || before.scan_on_start != after.scan_on_start
        || before.scanner_threads != after.scanner_threads
    {
        parts.push("scanner & intake");
    }
    if before.paused != after.paused {
        parts.push(if after.paused { "paused" } else { "resumed" });
    }
    if before.staging_mode != after.staging_mode
        || before.max_staged_files != after.max_staged_files
        || before.min_cache_free_mib != after.min_cache_free_mib
        || before.staging_auto_expire_hours != after.staging_auto_expire_hours
        || before.staging_expire_action != after.staging_expire_action
    {
        parts.push("staging");
    }
    if before.quarantine_dir != after.quarantine_dir
        || before.auto_quarantine_corrupted != after.auto_quarantine_corrupted
    {
        parts.push("quarantine");
    }
    if before.schedule != after.schedule {
        parts.push("schedule");
    }
    if before.health_check_mode != after.health_check_mode
        || before.health_check_gpu != after.health_check_gpu
        || before.effective_health_policy() != after.effective_health_policy()
    {
        parts.push("health check");
    }
    if before.required_node_tags != after.required_node_tags {
        parts.push("node tag routing");
    }
    if before.flow_id != after.flow_id {
        parts.push("flow assignment");
    }
    if before.variables != after.variables {
        parts.push("variables");
    }
    if serde_json::to_string(&before.transcode_profile).ok()
        != serde_json::to_string(&after.transcode_profile).ok()
    {
        parts.push("transcode profile");
    }
    if before.priority != after.priority || before.queue_order != after.queue_order {
        parts.push("queue ordering");
    }
    if parts.is_empty() {
        "Saved library settings".into()
    } else {
        format!("Updated {}", parts.join(", "))
    }
}

fn row_to_config_revision(r: &sqlx::sqlite::SqliteRow) -> Result<ConfigRevisionRecord> {
    let raw_snap: String = r.get("snapshot_json");
    let snapshot: serde_json::Value =
        serde_json::from_str(&raw_snap).unwrap_or_else(|_| serde_json::json!({}));
    let etype_str: String = r.get("entity_type");
    Ok(ConfigRevisionRecord {
        id: r.get("id"),
        entity_type: ConfigEntityType::from_str_lossy(&etype_str),
        entity_id: r.get("entity_id"),
        revision: r.get("revision"),
        entity_name: r.get("entity_name"),
        summary: r.get("summary"),
        snapshot,
        created_at: r.get("created_at"),
    })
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
        template_key: r
            .try_get::<Option<String>, _>("template_key")
            .ok()
            .flatten(),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn sanitize_variables(vars: BTreeMap<String, String>) -> BTreeMap<String, String> {
    vars.into_iter()
        .filter_map(|(k, v)| {
            let key = k.trim().to_string();
            if key.is_empty() || key.len() > 128 {
                return None;
            }
            let val = if v.len() > 4096 {
                v.chars().take(4096).collect()
            } else {
                v
            };
            Some((key, val))
        })
        .collect()
}

fn normalize_string_id_list(ids: Vec<String>, fallback_single: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    if let Some(single) = fallback_single.map(str::trim).filter(|s| !s.is_empty()) {
        if !out.iter().any(|x| x == single) {
            out.insert(0, single.to_string());
        }
    }
    out
}

fn row_to_automation(r: &sqlx::sqlite::SqliteRow) -> Result<AutomationRecord> {
    let trigger_config = serde_json::from_str(r.get("trigger_config_json"))
        .unwrap_or_else(|_| serde_json::json!({}));
    let action_config = serde_json::from_str(r.get("action_config_json"))
        .unwrap_or_else(|_| serde_json::json!({}));
    let target_library_id: Option<String> = r.get("target_library_id");
    let raw_lib_ids: Vec<String> = r
        .try_get::<String, _>("target_library_ids_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let target_library_ids =
        normalize_string_id_list(raw_lib_ids, target_library_id.as_deref());
    let target_node_ids: Vec<String> = r
        .try_get::<String, _>("target_node_ids_json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let allow_overlap = r.try_get::<i64, _>("allow_overlap").unwrap_or(0) != 0;
    Ok(AutomationRecord {
        id: r.get("id"),
        name: r.get("name"),
        enabled: r.get::<i64, _>("enabled") != 0,
        trigger_type: r.get("trigger_type"),
        trigger_config,
        action_type: r.get("action_type"),
        target_library_id,
        target_library_ids,
        target_node_ids,
        flow_id: r.get("flow_id"),
        action_config,
        allow_overlap,
        last_run_at: r.get("last_run_at"),
        last_status: r.get("last_status"),
        last_message: r.get("last_message"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn row_to_automation_run(r: &sqlx::sqlite::SqliteRow) -> Result<AutomationRunRecord> {
    let target_library_ids: Vec<String> = serde_json::from_str(r.get("target_library_ids_json"))
        .unwrap_or_default();
    let target_node_ids: Vec<String> =
        serde_json::from_str(r.get("target_node_ids_json")).unwrap_or_default();
    Ok(AutomationRunRecord {
        id: r.get("id"),
        automation_id: r.get("automation_id"),
        trigger_source: r.get("trigger_source"),
        status: r.get("status"),
        message: r.get("message"),
        target_flow_id: r.get("target_flow_id"),
        target_library_ids,
        target_node_ids,
        total_files: r.get("total_files"),
        completed_files: r.get("completed_files"),
        failed_files: r.get("failed_files"),
        skipped_files: r.get("skipped_files"),
        started_at: r.get("started_at"),
        finished_at: r.get("finished_at"),
    })
}

fn row_to_automation_run_item(r: &sqlx::sqlite::SqliteRow) -> Result<AutomationRunItem> {
    let allowed_node_ids: Vec<String> =
        serde_json::from_str(r.get("allowed_node_ids_json")).unwrap_or_default();
    Ok(AutomationRunItem {
        launch_priority: r.get("launch_priority"),
        bypass_staging: r.get("bypass_staging"),
        id: r.get("id"),
        run_id: r.get("run_id"),
        automation_id: r.get("automation_id"),
        file_id: r.get("file_id"),
        library_id: r.get("library_id"),
        flow_id: r.get("flow_id"),
        allowed_node_ids,
        seq: r.try_get::<i64, _>("seq").unwrap_or(0),
        file_scope: r
            .try_get::<String, _>("file_scope")
            .unwrap_or_else(|_| "queued".to_string()),
        status: r.get("status"),
        job_id: r.get("job_id"),
        error_message: r.get("error_message"),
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
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: BTreeMap::new(),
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
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Thorough,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: BTreeMap::new(),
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
            health_check_config: NodeHealthCheckConfig::default(),
            path_mappings: vec![],
            allowed_library_ids: vec!["lib-1".into()],
            tags: vec![],
            paused: false,
            schedule: default_schedule(),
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

    #[tokio::test]
    async fn queue_ordering_priority_weights_and_rich_filters() {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("test.db")).await.unwrap();

        let lib_high = db
            .create_library(CreateLibraryRequest {
                name: "4K Movies".into(),
                source_paths: vec!["/media/4k".into()],
                cache_dir: "/cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 10,
                queue_order: Some(QueueOrder::LargestFirst),
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        let lib_low = db
            .create_library(CreateLibraryRequest {
                name: "TV Shows".into(),
                source_paths: vec!["/media/tv".into()],
                cache_dir: "/cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: -5,
                queue_order: None, // inherits global setting
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        // Global default -> path_asc for inheriting libraries
        db.set_setting("queue_order", &serde_json::json!("path_asc"))
            .await
            .unwrap();
        assert_eq!(db.get_global_queue_order().await.unwrap(), QueueOrder::PathAsc);

        let files_spec = [
            (&lib_high.id, "/media/4k/small.mkv", "small.mkv", "mkv", 500_000_000i64, 1000i64, "h264", 1080, None, 4_000_000),
            (&lib_high.id, "/media/4k/huge.mkv", "huge.mkv", "mkv", 9_000_000_000i64, 2000i64, "hevc", 2160, Some("Dolby Vision"), 25_000_000),
            (&lib_low.id, "/media/tv/Show_A/S01E02.mp4", "Show_A/S01E02.mp4", "mp4", 2_000_000_000i64, 3000i64, "h264", 1080, Some("HDR10"), 8_000_000),
            (&lib_low.id, "/media/tv/Show_A/S01E01.mp4", "Show_A/S01E01.mp4", "mp4", 1_000_000_000i64, 4000i64, "av1", 720, None, 2_000_000),
        ];
        for (lib_id, abs, rel, ext, size, mtime, codec, height, hdr, bitrate) in files_spec {
            let fname = Path::new(abs).file_name().unwrap().to_string_lossy().to_string();
            db.upsert_scanned_file(UpsertScannedFile {
                library_id: lib_id.clone(),
                abs_path: abs.into(),
                relative_path: rel.into(),
                file_name: fname,
                extension: ext.into(),
                size_bytes: size,
                mtime_ms: mtime,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Queued,
                container: Some(ext.into()),
                video_codec: Some(codec.into()),
                video_width: Some(1920),
                video_height: Some(height),
                video_bit_depth: Some(if hdr.is_some() { 10 } else { 8 }),
                hdr_format: hdr.map(str::to_string),
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(120.0),
                bitrate_bps: Some(bitrate),
                probe_json: None,
            })
            .await
            .unwrap();
        }

        // 1. Dispatch-order preview in list_files matches priority DESC + per-library queue_order
        let preview = db
            .list_files(FileQuery {
                status: Some("queued".into()),
                sort_by: Some("queue_order".into()),
                limit: 20,
                ..Default::default()
            })
            .await
            .unwrap();
        let preview_names: Vec<&str> = preview.items.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(
            preview_names,
            vec!["huge.mkv", "small.mkv", "S01E01.mp4", "S01E02.mp4"]
        );

        // 2. Rich filters: codec alias (h265 -> hevc), HDR, resolution, size, container, pathPrefix
        let hevc_only = db
            .list_files(FileQuery {
                video_codec: Some("h265".into()),
                hdr: Some("dolby_vision".into()),
                min_height: Some(2160),
                min_size_bytes: Some(5_000_000_000),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(hevc_only.total, 1);
        assert_eq!(hevc_only.items[0].file_name, "huge.mkv");

        let sdr_only = db
            .list_files(FileQuery {
                hdr: Some("sdr".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(sdr_only.total, 2);

        let prefix_match = db
            .list_files(FileQuery {
                path_prefix: Some("Show_A/".into()),
                container: Some("mp4".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(prefix_match.total, 2);

        // Literal '_' in pathPrefix must NOT match arbitrary single char (e.g. 'ShowXA/')
        let prefix_miss = db
            .list_files(FileQuery {
                path_prefix: Some("Show%A".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(prefix_miss.total, 0);

        // 3. Worker claim order drains high-priority (largest_first) before low-priority (path_asc)
        let allowed = vec![
            (lib_high.id.clone(), lib_high.priority, QueueOrder::LargestFirst),
            (lib_low.id.clone(), lib_low.priority, QueueOrder::PathAsc),
        ];
        let mut claimed = Vec::new();
        while let Some(f) = db.claim_next_transcode_file_ordered(&allowed, &[]).await.unwrap() {
            claimed.push(f.file_name);
        }
        assert_eq!(claimed, vec!["huge.mkv", "small.mkv", "S01E01.mp4", "S01E02.mp4"]);

        // 4. Zero max_size_bytes is strictly enforced (does NOT get discarded as "unbounded")
        let zero_max = db
            .list_files(FileQuery {
                max_size_bytes: Some(0),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(zero_max.total, 0);
    }

    #[tokio::test]
    async fn queue_order_preview_matches_repeated_claims_for_mixed_policies_and_ties() {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();

        // Two equal-priority libraries with DIFFERENT QueueOrders (largest_first vs oldest_first)
        let lib_largest = db
            .create_library(CreateLibraryRequest {
                name: "Equal Prio Largest".into(),
                source_paths: vec!["/media/a".into()],
                cache_dir: "/cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 10,
                queue_order: Some(QueueOrder::LargestFirst),
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        let lib_oldest = db
            .create_library(CreateLibraryRequest {
                name: "Equal Prio Oldest".into(),
                source_paths: vec!["/media/b".into()],
                cache_dir: "/cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 10,
                queue_order: Some(QueueOrder::OldestFirst),
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        // Lower-priority library with bitrate_desc to verify exact tie-breaker parity (bitrate -> size -> id)
        let lib_bitrate = db
            .create_library(CreateLibraryRequest {
                name: "Tie Bitrate".into(),
                source_paths: vec!["/media/c".into()],
                cache_dir: "/cache".into(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: Some(QueueOrder::BitrateDesc),
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        let insert_with_ts = |lib_id: String, name: &str, size: i64, bitrate: i64, mtime: i64| {
            UpsertScannedFile {
                library_id: lib_id,
                abs_path: format!("/media/{name}"),
                relative_path: name.to_string(),
                file_name: name.to_string(),
                extension: "mkv".into(),
                size_bytes: size,
                mtime_ms: mtime,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Queued,
                container: Some("mkv".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(60.0),
                bitrate_bps: Some(bitrate),
                probe_json: None,
            }
        };

        // Insert files and set explicit created_at timestamps to reproduce mixed-policy & tie edge cases
        let f_small_old = db
            .upsert_scanned_file(insert_with_ts(lib_largest.id.clone(), "small_old.mkv", 1_000, 5_000, 100))
            .await
            .unwrap();
        let f_mid = db
            .upsert_scanned_file(insert_with_ts(lib_oldest.id.clone(), "mid_oldest.mkv", 2_000, 5_000, 100))
            .await
            .unwrap();
        let f_big_new = db
            .upsert_scanned_file(insert_with_ts(lib_largest.id.clone(), "big_new.mkv", 10_000, 5_000, 100))
            .await
            .unwrap();
        // Equal bitrate in lib_bitrate: smaller file is OLDER, larger file is NEWER.
        // BitrateDesc tie-breaker MUST pick larger file first (size_bytes DESC), NOT created_at ASC.
        let f_tie_small_older = db
            .upsert_scanned_file(insert_with_ts(lib_bitrate.id.clone(), "tie_small_older.mkv", 1_500, 8_000, 500))
            .await
            .unwrap();
        let f_tie_large_newer = db
            .upsert_scanned_file(insert_with_ts(lib_bitrate.id.clone(), "tie_large_newer.mkv", 9_500, 8_000, 500))
            .await
            .unwrap();

        for (id, ts) in [
            (&f_small_old.0.id, "2026-01-01T00:00:00Z"),
            (&f_mid.0.id, "2026-01-02T00:00:00Z"),
            (&f_big_new.0.id, "2026-01-03T00:00:00Z"),
            (&f_tie_small_older.0.id, "2026-01-01T00:00:00Z"),
            (&f_tie_large_newer.0.id, "2026-01-05T00:00:00Z"),
        ] {
            sqlx::query("UPDATE media_files SET created_at = ? WHERE id = ?")
                .bind(ts)
                .bind(id)
                .execute(db.pool())
                .await
                .unwrap();
        }

        // Full preview
        let full_preview = db
            .list_files(FileQuery {
                status: Some("queued".into()),
                sort_by: Some("queue_order".into()),
                limit: 20,
                ..Default::default()
            })
            .await
            .unwrap();
        let preview_names: Vec<String> = full_preview
            .items
            .iter()
            .map(|f| f.file_name.clone())
            .collect();

        // Paginated preview (1 item per page across tier boundaries and mixed-policy tier)
        let mut paged_names = Vec::new();
        for offset in 0..5 {
            let page = db
                .list_files(FileQuery {
                    status: Some("queued".into()),
                    sort_by: Some("queue_order".into()),
                    limit: 1,
                    offset,
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(page.items.len(), 1);
            paged_names.push(page.items[0].file_name.clone());
        }

        // Actual repeated worker claims
        let allowed = vec![
            (lib_largest.id.clone(), lib_largest.priority, QueueOrder::LargestFirst),
            (lib_oldest.id.clone(), lib_oldest.priority, QueueOrder::OldestFirst),
            (lib_bitrate.id.clone(), lib_bitrate.priority, QueueOrder::BitrateDesc),
        ];
        let mut claimed_names = Vec::new();
        while let Some(f) = db.claim_next_transcode_file_ordered(&allowed, &[]).await.unwrap() {
            claimed_names.push(f.file_name);
        }

        let expected = vec![
            "mid_oldest.mkv".to_string(),
            "big_new.mkv".to_string(),
            "small_old.mkv".to_string(),
            "tie_large_newer.mkv".to_string(),
            "tie_small_older.mkv".to_string(),
        ];
        assert_eq!(claimed_names, expected);
        assert_eq!(preview_names, claimed_names);
        assert_eq!(paged_names, claimed_names);
    }

    #[tokio::test]
    async fn config_revisions_capture_legacy_baseline_and_prune_oldest() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();

        // Simulate a legacy pre-0012 flow row that has zero entries in config_revisions
        let flow = db
            .create_flow(CreateFlowRequest {
                name: "Legacy Flow".into(),
                description: "Original description".into(),
                is_template: false,
                graph: FlowGraph::default(),
            })
            .await
            .unwrap();
        sqlx::query("DELETE FROM config_revisions WHERE entity_id = ?")
            .bind(&flow.id)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .list_config_revisions(ConfigEntityType::Flow, &flow.id, 50)
            .await
            .unwrap()
            .is_empty());

        // First edit after upgrade captures BOTH Rev #1 ("Baseline before edit") and Rev #2
        db.update_flow(
            &flow.id,
            UpdateFlowRequest {
                description: Some("Edited #1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let revs = db
            .list_config_revisions(ConfigEntityType::Flow, &flow.id, 50)
            .await
            .unwrap();
        assert_eq!(revs.len(), 2);
        assert_eq!(revs[1].revision, 1);
        assert_eq!(revs[1].summary, "Baseline before edit");
        assert_eq!(revs[1].snapshot["description"], "Original description");
        assert_eq!(revs[0].revision, 2);
        assert_eq!(revs[0].snapshot["description"], "Edited #1");

        // Make 55 more edits -> total retained must be capped at 50 newest revisions (8..=57)
        for i in 2..=56 {
            db.update_flow(
                &flow.id,
                UpdateFlowRequest {
                    description: Some(format!("Edited #{i}")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let capped = db
            .list_config_revisions(ConfigEntityType::Flow, &flow.id, 100)
            .await
            .unwrap();
        assert_eq!(capped.len(), MAX_REVISIONS_PER_ENTITY as usize);
        assert_eq!(capped.first().unwrap().revision, 57);
        assert_eq!(capped.last().unwrap().revision, 8);
    }

    #[tokio::test]
    async fn upgrade_from_0022_preserves_staged_media_and_reopens() -> Result<()> {
        let tmp = TempDir::new()?;
        let path = tmp.path().join("upgrade.db");
        let opts = SqliteConnectOptions::new().filename(&path).create_if_missing(true);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await?;
        let mut previous = sqlx::migrate!("./migrations");
        previous.migrations.to_mut().retain(|m| m.version <= 22);
        previous.run(&pool).await?;
        sqlx::query(
            "INSERT INTO libraries (id,name,source_paths_json,cache_dir,container_filter_json,
             exclude_patterns_json,schedule_json,transcode_profile_json,created_at,updated_at)
             VALUES ('lib','Upgrade','[]','/cache','[]','[]','[]',?,datetime('now'),datetime('now'))"
        )
        .bind(r#"{"enabled":true,"engine":"ffmpeg","targetCodec":"hevc","targetContainer":"mkv",
            "hwAccel":"auto","quality":22,"preset":"medium","audioMode":"copy","stripSubtitles":false,
            "skipIfAlreadyTargetCodec":true,"rejectIfLarger":true,"durationTolerancePct":1.0,
            "extraArgs":[],"mkvKeepLanguages":[]}"#)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO media_files (id,library_id,abs_path,relative_path,file_name,extension,
             size_bytes,original_size_bytes,mtime_ms,status,staged_cache_path,staged_size_bytes,created_at,updated_at)
             VALUES ('file','lib','/media/a.mkv','a.mkv','a.mkv','mkv',123,123,1,'staged','/cache/a.mkv',99,
             datetime('now'),datetime('now'))"
        ).execute(&pool).await?;
        pool.close().await;
        for _ in 0..2 {
            let db = Database::connect(&path).await?;
            let file = db.get_file("file").await?.unwrap();
            assert_eq!(file.status, FileStatus::Staged);
            assert_eq!(file.staged_cache_path.as_deref(), Some("/cache/a.mkv"));
            assert_eq!(file.staged_size_bytes, Some(99));
            assert_eq!(db.get_library("lib").await?.unwrap().name, "Upgrade");
            db.pool.close().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn migration_0012_handles_duplicate_template_names_without_unique_error() {
        use sqlx::Executor;

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy_dupes.db");
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))
            .unwrap()
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();

        // Create legacy pre-0012 flows table with two duplicate starter templates of the same name
        pool.execute(
            r#"
            CREATE TABLE flows (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                version INTEGER NOT NULL DEFAULT 1,
                graph_json TEXT NOT NULL,
                is_template INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO flows (id, name, description, version, graph_json, is_template, created_at, updated_at)
            VALUES
                ('older-tpl', 'Thorough Health Check', 'first', 1, '{"nodes":[],"edges":[]}', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
                ('newer-tpl', 'Thorough Health Check', 'second', 1, '{"nodes":[],"edges":[]}', 1, '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z');
            "#,
        )
        .await
        .unwrap();

        let migration_sql = include_str!("../migrations/0012_backups_history_templates.sql");
        pool.execute(migration_sql).await.unwrap();

        let older_key: Option<String> =
            sqlx::query_scalar("SELECT template_key FROM flows WHERE id = 'older-tpl'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let newer_key: Option<String> =
            sqlx::query_scalar("SELECT template_key FROM flows WHERE id = 'newer-tpl'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(older_key.as_deref(), Some("thorough-health-check"));
        assert!(newer_key.is_none());
    }

    #[tokio::test]
    async fn astra_regressions_handoff_recovery_and_cascade_run_reconciliation() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let lib_req: CreateLibraryRequest = serde_json::from_value(serde_json::json!({
            "name": "Auto Recovery Lib",
            "sourcePaths": ["/media"],
            "cacheDir": "/cache",
            "folderWatch": false,
            "scanOnStart": false,
            "stagingMode": true
        }))
        .unwrap();
        let lib = db.create_library(lib_req).await.unwrap();
        let (file, _) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/movie.mkv".into(),
                relative_path: "movie.mkv".into(),
                file_name: "movie.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 5000,
                mtime_ms: 1000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Unscanned,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(10.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();

        let flow = db
            .create_flow(CreateFlowRequest {
                name: "Test Flow".into(),
                description: String::new(),
                graph: FlowGraph {
                    nodes: vec![],
                    edges: vec![],
                },
                is_template: false,
            })
            .await
            .unwrap();

        let auto_req: CreateAutomationRequest = serde_json::from_value(serde_json::json!({
            "name": "Flow Auto",
            "enabled": true,
            "triggerType": "cron",
            "triggerConfig": { "expression": "0 * * * *" },
            "actionType": "run_flow",
            "targetLibraryId": lib.id,
            "targetLibraryIds": [lib.id],
            "targetNodeIds": [],
            "flowId": flow.id,
            "actionConfig": { "fileScope": "queued" },
            "allowOverlap": false
        }))
        .unwrap();
        let auto = db.create_automation(auto_req).await.unwrap();

        let run = db
            .create_automation_run_with_items(
                &auto.id,
                "manual",
                "testing",
                &flow.id,
                &[lib.id.clone()],
                &[],
                "queued",
                &[file.clone()],
            )
            .await
            .unwrap();
        let items = db.list_queued_automation_run_items(10).await.unwrap();
        assert_eq!(items.len(), 1);

        // Claim automation item and hand off -> item transitions to 'handed_off'
        assert!(db
            .claim_automation_run_item_with_file(&items[0].id, &file.id, "queued")
            .await
            .unwrap()
            .is_ok());
        let handoff = db
            .create_flow_handoff(
                &file.id,
                &lib.id,
                &flow.id,
                "n_tag",
                vec!["gpu".into()],
                false,
                None,
                Some("mkv"),
                false,
                &serde_json::Map::new(),
                Some(&items[0].id),
                Some(5000),
                Some(1000),
                None,
                None,
                &[],
                None,
                None,
            )
            .await
            .unwrap();

        // Astra #9: recover_stale_processing must NOT re-queue the handed_off automation item!
        assert!(db.claim_flow_handoff(&handoff.id, &file.id).await.unwrap());
        db.recover_stale_processing().await.unwrap();
        assert!(
            db.list_queued_automation_run_items(10).await.unwrap().is_empty(),
            "handed_off automation item must not be requeued alongside waiting handoff"
        );
        assert_eq!(db.list_waiting_flow_handoffs(10).await.unwrap().len(), 1);

        // Astra #16: deleting the media file must cascade items AND finalize the parent run so
        // overlap guard is never permanently wedged.
        assert!(db.delete_file(&file.id).await.unwrap());
        assert!(
            !db.has_running_automation_run(&auto.id).await.unwrap(),
            "Deleting last file of a running automation run must reconcile the parent run"
        );
        let runs = db.list_automation_runs(Some(&auto.id), 10).await.unwrap();
        assert_eq!(runs[0].id, run.id);
        assert_ne!(runs[0].status, "running");
    }

    #[tokio::test]
    async fn greptile_r1_regressions_errors_retry_sync_reconcile_fingerprints_and_duration_clustering() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "R1 Regressions".into(),
                source_paths: vec!["/media/r1".into()],
                cache_dir: "/tmp/r1-cache".into(),
                output_dir: None,
                container_filter: vec!["mkv".into()],
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 0,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 1,
                paused: false,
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
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();

        let flow = db
            .create_flow(CreateFlowRequest {
                name: "Simple Flow".into(),
                description: "".into(),
                graph: FlowGraph {
                    nodes: vec![FlowNode {
                        id: "n1".into(),
                        block_type: "input_file".into(),
                        label: "Input".into(),
                        position: FlowPosition { x: 0.0, y: 0.0 },
                        config: serde_json::Map::new(),
                    }],
                    edges: vec![],
                },
                is_template: false,
            })
            .await
            .unwrap();

        // 1. Thread #6: errors-scope automation retry preserves 'error' status across BOTH
        //    requeue_automation_run_item AND recover_stale_processing!
        let err_file = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/r1/broken.mkv".into(),
                relative_path: "broken.mkv".into(),
                file_name: "broken.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 5000,
                mtime_ms: 1000,
                initial_status: FileStatus::Error,
                initial_health_status: HealthStatus::Unscanned,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(300.9),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap()
            .0;

        let auto = db
            .create_automation(CreateAutomationRequest {
                name: "Retry Errors".into(),
                enabled: true,
                trigger_type: "manual".into(),
                trigger_config: serde_json::json!({}),
                action_type: "run_flow".into(),
                target_library_id: Some(lib.id.clone()),
                target_library_ids: vec![lib.id.clone()],
                target_node_ids: vec![],
                flow_id: Some(flow.id.clone()),
                action_config: serde_json::json!({"fileScope": "errors"}),
                allow_overlap: false,
            })
            .await
            .unwrap();

        let _run = db
            .create_automation_run_with_items(
                &auto.id,
                "manual",
                "retry errors",
                &flow.id,
                &[lib.id.clone()],
                &[],
                "errors",
                &[err_file.clone()],
            )
            .await
            .unwrap();
        let items = db.list_queued_automation_run_items(10).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(db
            .claim_automation_run_item_with_file(&items[0].id, &err_file.id, "errors")
            .await
            .unwrap()
            .is_ok());
        // Simulate worker disconnect / dispatch failure requeue
        db.requeue_automation_run_item(&items[0].id, &err_file.id)
            .await
            .unwrap();
        assert_eq!(
            db.get_file(&err_file.id).await.unwrap().unwrap().status,
            FileStatus::Error,
            "requeue_automation_run_item must restore original error status"
        );
        // Must still be claimable under 'errors' scope!
        assert!(db
            .claim_automation_run_item_with_file(&items[0].id, &err_file.id, "errors")
            .await
            .unwrap()
            .is_ok());
        // Simulate crash/restart recovery
        db.recover_stale_processing().await.unwrap();
        assert_eq!(
            db.get_file(&err_file.id).await.unwrap().unwrap().status,
            FileStatus::Error,
            "recover_stale_processing must restore pre-claim error status for interrupted automation items"
        );
        assert!(db
            .claim_automation_run_item_with_file(&items[0].id, &err_file.id, "errors")
            .await
            .unwrap()
            .is_ok());

        // 2. Thread #11: live reconcile_orphaned_automation_runs(false) must NOT finish a live
        //    synchronous automation run (total_files == 0), while startup recovery(true) DOES.
        let sync_auto = db
            .create_automation(CreateAutomationRequest {
                name: "Sync Scan".into(),
                enabled: true,
                trigger_type: "manual".into(),
                trigger_config: serde_json::json!({}),
                action_type: "scan_library".into(),
                target_library_id: Some(lib.id.clone()),
                target_library_ids: vec![lib.id.clone()],
                target_node_ids: vec![],
                flow_id: None,
                action_config: serde_json::json!({}),
                allow_overlap: false,
            })
            .await
            .unwrap();
        let sync_run = db
            .create_automation_run(
                &sync_auto.id,
                "manual",
                "running",
                "scanning",
                None,
                &[lib.id.clone()],
                &[],
                0,
                false,
            )
            .await
            .unwrap();
        assert!(
            db.has_running_automation_run(&sync_auto.id).await.unwrap(),
            "live synchronous automation run must remain running across live reconcile"
        );
        assert_eq!(db.reconcile_orphaned_automation_runs(false).await.unwrap(), 0);
        assert_eq!(
            db.list_automation_runs(Some(&sync_auto.id), 10)
                .await
                .unwrap()[0]
                .status,
            "running"
        );
        // Startup crash recovery (include_synchronous = true) finalizes the crashed sync run.
        assert!(db.reconcile_orphaned_automation_runs(true).await.unwrap() >= 1);
        assert_ne!(
            db.list_automation_runs(Some(&sync_auto.id), 10)
                .await
                .unwrap()[0]
                .status,
            "running"
        );
        let _ = sync_run;

        // 3. Threads #12 & #13: full hash preserved on sampled update, and cleared on refresh_file_metadata.
        assert!(db
            .update_file_fingerprint_if_unchanged(
                &err_file.id,
                5000,
                1000,
                Some("1:100"),
                Some("fullhash-abc"),
                Some("full"),
            )
            .await
            .unwrap());
        assert!(db
            .update_file_fingerprint_if_unchanged(
                &err_file.id,
                5000,
                1000,
                Some("1:100"),
                Some("sampled-xyz"),
                Some("sampled"),
            )
            .await
            .unwrap());
        let rep = db.duplicate_report(Some(&lib.id)).await.unwrap();
        assert_eq!(rep.hashed_files, 1);
        let list_fp = db
            .list_files_for_duplicate_scan(Some(&lib.id))
            .await
            .unwrap();
        assert_eq!(
            list_fp[0].5.as_deref(),
            Some("full"),
            "sampled scan must never downgrade a verified full SHA-256 hash on the same inode"
        );
        // If the file is replaced with a different inode (same size & mtime), sampled scan MUST
        // overwrite the stale full hash instead of keeping old content hash on the new inode!
        assert!(db
            .update_file_fingerprint_if_unchanged(
                &err_file.id,
                5000,
                1000,
                Some("1:200"),
                Some("sampled-new-inode"),
                Some("sampled"),
            )
            .await
            .unwrap());
        let list_replaced = db
            .list_files_for_duplicate_scan(Some(&lib.id))
            .await
            .unwrap();
        assert_eq!(
            list_replaced[0].5.as_deref(),
            Some("sampled"),
            "replaced file with new inode must overwrite stale full hash"
        );
        db.refresh_file_metadata(
            &err_file.id,
            5100,
            2000,
            Some("matroska"),
            Some("h264"),
            Some(1920),
            Some(1080),
            Some(8),
            None,
            &["aac".into()],
            &[],
            Some(300.9),
            Some(1000),
            None,
            None,
        )
        .await
        .unwrap();
        let list_after = db
            .list_files_for_duplicate_scan(Some(&lib.id))
            .await
            .unwrap();
        assert_eq!(
            list_after[0].5, None,
            "refresh_file_metadata must invalidate stale content_hash_mode"
        );

        // 4. Thread #14: duration proximity clustering matches 300.9s & 301.1s across fixed 2s boundary
        let _near_copy = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/r1/sub/broken.mp4".into(),
                relative_path: "sub/broken.mp4".into(),
                file_name: "broken.mp4".into(),
                extension: "mp4".into(),
                size_bytes: 4000,
                mtime_ms: 1000,
                initial_status: FileStatus::Completed,
                initial_health_status: HealthStatus::Healthy,
                container: Some("mp4".into()),
                video_codec: Some("hevc".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(301.1),
                bitrate_bps: Some(900),
                probe_json: None,
            })
            .await
            .unwrap()
            .0;
        let _far_copy = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/r1/other/broken.mkv".into(),
                relative_path: "other/broken.mkv".into(),
                file_name: "broken.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 3000,
                mtime_ms: 1000,
                initial_status: FileStatus::Completed,
                initial_health_status: HealthStatus::Healthy,
                container: Some("matroska".into()),
                video_codec: Some("hevc".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(305.5),
                bitrate_bps: Some(900),
                probe_json: None,
            })
            .await
            .unwrap()
            .0;
        let _chained_copy = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/r1/chain/broken.mkv".into(),
                relative_path: "chain/broken.mkv".into(),
                file_name: "broken.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 3500,
                mtime_ms: 1000,
                initial_status: FileStatus::Completed,
                initial_health_status: HealthStatus::Healthy,
                container: Some("matroska".into()),
                video_codec: Some("hevc".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(303.0),
                bitrate_bps: Some(900),
                probe_json: None,
            })
            .await
            .unwrap()
            .0;
        let dup_rep = db.duplicate_report(Some(&lib.id)).await.unwrap();
        assert_eq!(
            dup_rep.property_groups.len(),
            1,
            "300.9s and 301.1s cluster together (span <= 2.0s), while 303.0s (2.1s from 300.9s) and 305.5s must not chain into the cluster"
        );
        assert_eq!(dup_rep.property_groups[0].files.len(), 2);

        // 5. Thread #3: handoff persists quality_metrics & error_message cleanly
        let qm = QualityMetricsSummary {
            vmaf_neg: Some(QualityMetricStats {
                mean: 95.4,
                min: 90.0,
                p5: 91.5,
                p95: 98.0,
                max: 99.0,
                frames: 120,
            }),
            ..Default::default()
        };
        let ho = db
            .create_flow_handoff(
                &err_file.id,
                &lib.id,
                &flow.id,
                "n_tag",
                vec!["gpu".into()],
                false,
                None,
                Some("mkv"),
                false,
                &serde_json::Map::new(),
                None,
                Some(5100),
                Some(2000),
                None,
                None,
                &[],
                Some(&qm),
                Some("recoverable upstream error"),
            )
            .await
            .unwrap();
        let fetched = db.list_waiting_flow_handoffs_page(None, 10).await.unwrap();
        let found = fetched.iter().find(|h| h.id == ho.id).unwrap();
        assert_eq!(
            found
                .quality_metrics
                .as_ref()
                .and_then(|m| m.vmaf_neg.as_ref())
                .map(|s| s.mean),
            Some(95.4)
        );
        assert_eq!(
            found.error_message.as_deref(),
            Some("recoverable upstream error")
        );
    }

    #[tokio::test]
    async fn staged_output_sha256_persists_validates_and_clears_across_transitions() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("db")).await.unwrap();
        let lib = db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name": "StagedIdentity",
                    "sourcePaths": ["/media/staged"],
                    "cacheDir": "/cache/staged",
                    "quarantineDir": "/quarantine/staged",
                    "stagingMode": true
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let (file, _) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: "/media/staged/clip.mkv".into(),
                relative_path: "clip.mkv".into(),
                file_name: "clip.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 2048,
                mtime_ms: 1_700_000_000_000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Healthy,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(10.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();

        // Invalid or empty fingerprints must be rejected.
        assert!(db
            .set_file_staged(
                &file.id,
                "/cache/staged/out.mkv",
                1024,
                2048,
                1_700_000_000_000,
                "",
                None
            )
            .await
            .is_err());
        assert!(db
            .set_file_staged(
                &file.id,
                "/cache/staged/out.mkv",
                1024,
                2048,
                1_700_000_000_000,
                "not-a-sha256",
                None,
            )
            .await
            .is_err());

        let upper_sha = "A".repeat(64);
        let lower_sha = "a".repeat(64);
        db.set_file_staged_with_subtitles(
            &file.id,
            "/cache/staged/out.mkv",
            1024,
            2048,
            1_700_000_000_000,
            &upper_sha,
            None,
            Some("[]"),
        )
        .await
        .unwrap();
        assert_eq!(
            db.get_file_staged_output_sha256(&file.id).await.unwrap().as_deref(),
            Some(lower_sha.as_str())
        );

        assert_eq!(db.get_file_staged_subtitles(&file.id).await.unwrap().as_deref(), Some("[]"));
        // Even an unguarded maintenance delete cannot orphan the reviewed bytes.
        assert!(db.delete_file(&file.id).await.is_err());
        assert!(db.set_file_staged("missing", "/cache/staged/missing.mkv", 1, 2, 3,
            &lower_sha, None).await.is_err());
        assert_eq!(db.get_file(&file.id).await.unwrap().unwrap().status, FileStatus::Staged);
        sqlx::query("INSERT INTO jobs (id, file_id, library_id, file_name, job_type, engine,
            node_id, worker_slot, status, started_at) VALUES ('active', ?, ?, 'clip.mkv',
            'transcode', 'ffmpeg', 'node', 'cpu', 'running', '2025-01-01')")
            .bind(&file.id).bind(&lib.id).execute(&db.pool).await.unwrap();
        let (names, jobs) = db.cache_reservations().await.unwrap();
        assert!(names.contains("out.mkv") && jobs.contains("active"));

        // Clearing via clear_file_staged must clear staged_output_sha256.
        db.clear_file_staged(&file.id, FileStatus::Skipped, None, true)
            .await
            .unwrap();
        assert_eq!(db.get_file_staged_output_sha256(&file.id).await.unwrap(), None);
        assert!(db.get_file_staged_subtitles(&file.id).await.unwrap().is_none());

        // Re-stage and verify mark_file_replaced clears staged_output_sha256.
        let sha2 = "b".repeat(64);
        db.set_file_staged_with_subtitles(
            &file.id,
            "/cache/staged/out2.mkv",
            1024,
            2048,
            1_700_000_000_000,
            &sha2,
            None,
            Some("[]"),
        )
        .await
        .unwrap();
        db.mark_file_replaced(
            &file.id,
            "/media/staged/clip.mkv",
            "clip.mkv",
            "clip.mkv",
            "mkv",
            1024,
            1_700_000_001_000,
            Some(1234),
            Some("matroska"),
            Some("hevc"),
            Some(1920),
            Some(1080),
            Some(8),
            None,
            &["aac".into()],
            &[],
            Some(10.0),
            Some(900),
            None,
            None,
        )
        .await
        .unwrap();
        let birth: i64 = sqlx::query_scalar("SELECT source_created_ms FROM media_files WHERE id=?")
            .bind(&file.id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(birth, 1234);
        assert_eq!(db.get_file_staged_output_sha256(&file.id).await.unwrap(), None);
        assert!(db.get_file_staged_subtitles(&file.id).await.unwrap().is_none());

        // Re-stage and verify mark_file_output_written clears staged_output_sha256.
        db.set_file_staged_with_subtitles(
            &file.id,
            "/cache/staged/out3.mkv",
            1024,
            2048,
            1_700_000_000_000,
            &sha2,
            None,
            Some("[]"),
        )
        .await
        .unwrap();
        db.mark_file_output_written(&file.id, "/out/clip.mkv", None)
            .await
            .unwrap();
        assert_eq!(db.get_file_staged_output_sha256(&file.id).await.unwrap(), None);
        assert!(db.get_file_staged_subtitles(&file.id).await.unwrap().is_none());

        // Re-stage and verify finish_quarantine_move clears staged_output_sha256.
        db.set_file_staged_with_subtitles(
            &file.id,
            "/cache/staged/out4.mkv",
            1024,
            2048,
            1_700_000_000_000,
            &sha2,
            None,
            Some("[]"),
        )
        .await
        .unwrap();
        let started = db
            .begin_quarantine_move(
                &file.id,
                "/quarantine/staged/clip.mkv",
                Some("corrupt"),
                false,
                "{}",
            )
            .await
            .unwrap();
        assert!(started);
        db.mark_move_published(&file.id, "{}").await.unwrap();
        db.finish_quarantine_move(&file.id, "{}", false, true)
            .await
            .unwrap();
        assert_eq!(db.get_file_staged_output_sha256(&file.id).await.unwrap(), None);
        assert!(db.get_file_staged_subtitles(&file.id).await.unwrap().is_none());

        // A quarantined file cannot receive a new candidate. Restore first.
        assert!(db.set_file_staged(&file.id, "/cache/staged/blocked.mkv",
            1024, 2048, 1_700_000_000_000, &sha2, None).await.is_err());
        assert!(db.begin_quarantine_move(&file.id, "/quarantine/staged/clip.mkv", None,
            true, "{}").await.unwrap());
        db.mark_move_published(&file.id, "{}").await.unwrap();
        db.finish_quarantine_move(&file.id, "{}", true, true).await.unwrap();

        // Simulate an entry staged before migration.
        db.set_file_staged(
            &file.id,
            "/cache/staged/out5.mkv",
            1024,
            2048,
            1_700_000_000_000,
            &sha2,
            None,
        )
        .await
        .unwrap();
        sqlx::query("UPDATE media_files SET staged_output_sha256 = NULL WHERE id = ?")
            .bind(&file.id).execute(db.pool()).await.unwrap();
        assert_eq!(db.get_file_staged_output_sha256(&file.id).await.unwrap(), None);
    }
    #[tokio::test]
    async fn upgrade_from_0029_preserves_staged_files_and_allows_subtitle_restage() -> Result<()> {
        let tmp = TempDir::new()?;
        let path = tmp.path().join("upgrade_0029.db");
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await?;
        let mut previous = sqlx::migrate!("./migrations");
        previous.migrations.to_mut().retain(|m| m.version <= 29);
        previous.run(&pool).await?;

        sqlx::query(
            "INSERT INTO libraries (id,name,source_paths_json,cache_dir,container_filter_json,
             exclude_patterns_json,schedule_json,transcode_profile_json,created_at,updated_at)
             VALUES ('lib','Upgrade29','[]','/cache','[]','[]','[]',?,datetime('now'),datetime('now'))",
        )
        .bind(
            r#"{"enabled":true,"engine":"ffmpeg","targetCodec":"hevc","targetContainer":"mkv",
            "hwAccel":"auto","quality":22,"preset":"medium","audioMode":"copy","stripSubtitles":false,
            "skipIfAlreadyTargetCodec":true,"rejectIfLarger":true,"durationTolerancePct":1.0,
            "extraArgs":[],"mkvKeepLanguages":[]}"#,
        )
        .execute(&pool)
        .await?;
        let sha = "c".repeat(64);
        sqlx::query(
            "INSERT INTO media_files (id,library_id,abs_path,relative_path,file_name,extension,
             size_bytes,original_size_bytes,mtime_ms,status,staged_cache_path,staged_size_bytes,
             staged_output_sha256,created_at,updated_at)
             VALUES ('file29','lib','/media/legacy.mkv','legacy.mkv','legacy.mkv','mkv',123,123,1,
             'staged','/cache/legacy.mkv',99,?,datetime('now'),datetime('now'))",
        )
        .bind(&sha)
        .execute(&pool)
        .await?;
        pool.close().await;

        let db = Database::connect(&path).await?;
        assert_eq!(
            db.get_file_staged_output_sha256("file29").await?.as_deref(),
            Some(sha.as_str())
        );
        assert_eq!(db.get_file_staged_subtitles("file29").await?, None);

        let payload = r#"[{"lang":"eng","format":"srt"}]"#;
        db.set_file_staged_with_subtitles(
            "file29",
            "/cache/legacy_new.mkv",
            90,
            123,
            1,
            &sha,
            None,
            Some(payload),
        )
        .await?;
        assert_eq!(
            db.get_file_staged_subtitles("file29").await?.as_deref(),
            Some(payload)
        );
        db.set_file_staged("file29", "/cache/retry.mkv", 90, 123, 1, &sha, None).await?;
        assert!(db.get_file_staged_subtitles("file29").await?.is_none());
        Ok(())
    }
}
