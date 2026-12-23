pub mod agent;
pub mod controls;
mod inhibitor;
pub mod bandwidth;
pub mod basic_exec;
pub mod capacity;
pub mod intake;
pub mod staged_identity;
pub mod telemetry;
pub mod tls;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{anyhow, ensure, Result};
use chrono::{Datelike, Duration as ChronoDuration, Timelike, Utc};
use helm_core::*;
use helm_db::{generate_secret_token, hash_secret_token, Database, PublicationKind};
use helm_flow::{
    collect_sub_flow_snapshots, dispatch_integration, execute_flow_with_context,
    flow_node_has_required_tools_for_node, flow_output_verification_spec_with_subflows,
    flow_requires_embedded_node_from, flow_requires_embedded_node_with_subflows,
    flow_uses_gpu_for_node, sanitize_integration_error, send_webhook, FlowExecutionOutcome,
    FlowOutputVerificationSpec, FlowRuntimeContext, PendingIntegration, PendingWebhook,
};
use helm_media::{
    OutputPlan, TrackProcessingPlan, compute_destination_path, delete_quarantined_file,
    detect_capabilities, is_confirmed_health_corruption, is_health_check_cancelled,
    node_has_required_health_tools, plan_quarantine, plan_restore, probe_file, profile_uses_gpu,
    publish_file_with_subtitles, resolve_health_hw_decoder, run_health_check_with_options, run_transcode,
    verify_output_file, HealthCheckRunOptions, QuarantineMove,
};
use sysinfo::System;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex, MutexGuard, Notify, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::telemetry::query_gpu_metrics;

fn source_birth_ms(metadata: &std::fs::Metadata) -> Option<i64> {
    metadata.created().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as i64)
}

pub const EMBEDDED_NODE_ID: &str = "embedded-local";
pub const REMOTE_JOB_LEASE_SECS: u64 = 60;
pub const REMOTE_NODE_STALE_SECS: u64 = 35;

/// Typed error returned by worker-coordinated file operations so HTTP routes can map
/// missing records, invalid configuration, conflicts, and I/O failures to exact status codes.
#[derive(Debug)]
pub enum WorkerOpError {
    NotFound(String),
    BadRequest(String),
    Conflict(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for WorkerOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(msg) | Self::BadRequest(msg) | Self::Conflict(msg) => {
                write!(f, "{msg}")
            }
            Self::Internal(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for WorkerOpError {}

impl From<anyhow::Error> for WorkerOpError {
    fn from(value: anyhow::Error) -> Self {
        Self::Internal(value)
    }
}

impl From<std::io::Error> for WorkerOpError {
    fn from(value: std::io::Error) -> Self {
        Self::Internal(value.into())
    }
}

enum JobControl {
    Embedded {
        cancel_tx: watch::Sender<bool>,
    },
    Remote {
        session_id: u64,
        storage_mode: StorageMode,
        relay_token_hash: Option<String>,
        relay_source_override: Option<PathBuf>,
        incoming_handoff_cache_path: Option<PathBuf>,
        relay_upload_path: Option<PathBuf>,
        in_flight_relay_parts: HashMap<String, PathBuf>,
        flow_verify_spec: Option<FlowOutputVerificationSpec>,
        flow_snapshot: Option<FlowRecord>,
        sub_flows: HashMap<String, FlowRecord>,
        allowed_node_ids: Vec<String>,
        flow_id: Option<String>,
        source_size_bytes: i64,
        source_mtime_ms: i64,
        lease_expires_at: Instant,
        last_progress_db: Instant,
        file: MediaFile,
        lib: Library,
    },
}

struct ActiveJob {
    step: controls::Step,
    acknowledged: bool,
    retiring: bool,
    node_id: String,
    file_id: String,
    library_id: String,
    job_type: JobType,
    uses_gpu: bool,
    finalizing: bool,
    automation_item_id: Option<String>,
    handoff_id: Option<String>,
    control: JobControl,
}

struct RemoteNodeSession {
    supports_control: bool,
    stopping: bool,
    connected_at: Instant,
    peer: Option<std::net::SocketAddr>,
    download: bandwidth::RelayRate,
    session_id: u64,
    tx: mpsc::UnboundedSender<ServerToNodeMsg>,
    shutdown_tx: watch::Sender<bool>,
    last_heartbeat: Instant,
    pending_mapping_tests: HashMap<String, oneshot::Sender<Vec<PathMappingCheckItem>>>,
    pending_redetect: Vec<oneshot::Sender<NodeCapabilities>>,
}

/// RAII lease preventing workers or concurrent HTTP actions from touching a file while a slow
/// operation (rescan probe or staging commit) is in progress.
pub struct FileLeaseGuard {
    file_id: String,
    busy_files: Arc<StdMutex<HashMap<String, String>>>,
}

impl Drop for FileLeaseGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.busy_files.lock() {
            guard.remove(&self.file_id);
        }
    }
}

/// Pause job dispatch in this process until the drain fails or restart takes over.
pub struct DispatchDrain {
    paused: Option<Arc<AtomicBool>>,
}

impl DispatchDrain {
    pub fn keep_paused(mut self) {
        self.paused.take();
    }
}

impl Drop for DispatchDrain {
    fn drop(&mut self) {
        if let Some(paused) = self.paused.take() {
            paused.store(false, Ordering::Release);
        }
    }
}

#[derive(Clone)]
pub struct WorkerManager {
    db: Database,
    events: broadcast::Sender<LiveEvent>,
    data_dir: PathBuf,
    version: String,
    internal_worker: bool,
    active_jobs: Arc<RwLock<HashMap<String, ActiveJob>>>,
    remote_nodes: Arc<RwLock<HashMap<String, RemoteNodeSession>>>,
    // Keep old heartbeat writes out of session replacement without waiting on dispatch I/O.
    session_metrics: Arc<RwLock<()>>,
    next_session_id: Arc<AtomicU64>,
    busy_files: Arc<StdMutex<HashMap<String, String>>>,
    state_lock: Arc<Mutex<()>>,
    draining: Arc<AtomicBool>,
    cache_sampler: Arc<capacity::CacheSampler>,
    capabilities: Arc<RwLock<NodeCapabilities>>,
    wake: Arc<Notify>,
}

impl WorkerManager {
    pub async fn new(
        db: Database,
        events: broadcast::Sender<LiveEvent>,
        data_dir: PathBuf,
        version: String,
    ) -> Result<Self> {
        Self::new_with_options(db, events, data_dir, version, true).await
    }

    pub async fn new_with_options(
        db: Database,
        events: broadcast::Sender<LiveEvent>,
        data_dir: PathBuf,
        version: String,
        internal_worker: bool,
    ) -> Result<Self> {
        fs::create_dir_all(data_dir.join("reports")).await?;
        let _ = db.mark_all_remote_nodes_offline().await;

        let mut caps = detect_capabilities().await;
        let mut sys = System::new();
        sys.refresh_memory();
        caps.total_memory_bytes = sys.total_memory();

        let existing = db.get_node(EMBEDDED_NODE_ID).await?;
        let hostname = System::host_name().unwrap_or_else(|| "local-host".to_string());

        if internal_worker {
            let node = NodeRecord {
                id: EMBEDDED_NODE_ID.to_string(),
                name: std::env::var("HELM_EMBEDDED_NODE_NAME").ok().filter(|s| !s.trim().is_empty())
                    .or_else(|| existing.as_ref().map(|n| n.name.clone()))
                    .unwrap_or_else(|| format!("{hostname} (Embedded)")),
                is_embedded: true,
                status: "online".to_string(),
                os: std::env::consts::OS.to_string(),
                arch: std::env::consts::ARCH.to_string(),
                version: version.clone(),
                storage_mode: StorageMode::Direct,
                capabilities: caps.clone(),
                worker_limits: existing
                    .as_ref()
                    .map(|n| n.worker_limits.clone())
                    .unwrap_or_default(),
                health_check_config: existing.as_ref().map(|n| n.health_check_config.clone()).unwrap_or_default(),
                path_mappings: existing
                    .as_ref()
                    .map(|n| n.path_mappings.clone())
                    .unwrap_or_default(),
                allowed_library_ids: existing
                    .as_ref()
                    .map(|n| n.allowed_library_ids.clone())
                    .unwrap_or_default(),
                tags: existing
                    .as_ref()
                    .map(|n| n.tags.clone())
                    .unwrap_or_default(),
                paused: existing.as_ref().map(|n| n.paused).unwrap_or(false),
                schedule: existing
                    .as_ref()
                    .map(|n| n.schedule.clone())
                    .unwrap_or_else(default_schedule),
                priority: existing.as_ref().map(|n| n.priority).unwrap_or(10),
                last_seen_at: Utc::now().to_rfc3339(),
                metrics: NodeMetrics::default(),
            };
            db.upsert_node(&node).await?;

            info!(
                node = %node.name,
                hw_encoders = ?caps.hw_encoders,
                gpus = ?caps.gpus,
                "Embedded worker initialized"
            );
        } else {
            if let Some(mut old) = existing {
                old.status = "offline".to_string();
                old.metrics = NodeMetrics::default();
                db.upsert_node(&old).await?;
            }
            info!("Starting in server-only mode (--no-internal-worker); embedded worker disabled");
        }

        let priority = db.get_setting("media_priority").await?.and_then(|v| v.as_u64()).unwrap_or(0);
        helm_media::process_priority::set_media_priority(priority.min(2) as u8);
        let manager = Self {
            db,
            events,
            data_dir,
            version,
            internal_worker,
            active_jobs: Arc::new(RwLock::new(HashMap::new())),
            remote_nodes: Arc::new(RwLock::new(HashMap::new())),
            session_metrics: Arc::new(RwLock::new(())),
            next_session_id: Arc::new(AtomicU64::new(1)),
            busy_files: Arc::new(StdMutex::new(HashMap::new())),
            state_lock: Arc::new(Mutex::new(())),
            draining: Arc::default(),
            cache_sampler: Arc::default(),
            capabilities: Arc::new(RwLock::new(caps)),
            wake: Arc::new(Notify::new()),
        };
        manager.recover_quarantine_moves().await?;
        Ok(manager)
    }

    pub fn internal_worker_enabled(&self) -> bool {
        self.internal_worker
    }

    pub async fn active_job_ids(&self) -> Vec<(String, String)> {
        self.active_jobs
            .read()
            .await
            .iter()
            .map(|(jid, job)| (jid.clone(), job.node_id.clone()))
            .collect()
    }

    pub async fn cancel_all_embedded_jobs(&self) -> usize {
        let embedded_ids: Vec<String> = self
            .active_jobs
            .read()
            .await
            .iter()
            .filter(|(_, job)| job.node_id == EMBEDDED_NODE_ID)
            .map(|(id, _)| id.clone())
            .collect();
        let mut count = 0usize;
        for id in embedded_ids {
            if self.cancel_job(&id).await {
                count += 1;
            }
        }
        count
    }

    pub async fn begin_dispatch_drain(&self) -> Result<DispatchDrain> {
        let _guard = self.state_lock.lock().await;
        ensure!(!self.draining.swap(true, Ordering::AcqRel), "Job dispatch is already draining");
        Ok(DispatchDrain {
            paused: Some(self.draining.clone()),
        })
    }

    pub async fn restore_paused_nodes(&self, node_ids: &[String]) {
        for id in node_ids {
            if let Ok(Some(updated)) = self
                .db
                .update_node(
                    id,
                    UpdateNodeRequest {
                        paused: Some(false),
                        ..Default::default()
                    },
                )
                .await
            {
                self.push_node_config_update(&updated).await;
            }
        }
    }

    pub fn notify_work(&self) {
        self.wake.notify_one();
    }

    pub async fn capabilities(&self) -> NodeCapabilities {
        self.capabilities.read().await.clone()
    }

    pub async fn lock_state(&self) -> MutexGuard<'_, ()> {
        self.state_lock.lock().await
    }

    pub async fn is_file_active(&self, file_id: &str) -> bool {
        let in_jobs = self
            .active_jobs
            .read()
            .await
            .values()
            .any(|j| j.file_id == file_id);
        if in_jobs {
            return true;
        }
        self.busy_files
            .lock()
            .map(|g| g.contains_key(file_id))
            .unwrap_or(false)
    }

    pub async fn acquire_file_lease(&self, file_id: &str) -> Result<FileLeaseGuard, WorkerOpError> {
        let _guard = self.state_lock.lock().await;
        if self.is_file_active(file_id).await {
            return Err(WorkerOpError::Conflict(
                "File is currently owned by an active worker or operation; try again once it finishes".into()
            ));
        }
        let f = self.db.get_file(file_id).await?
            .ok_or_else(|| WorkerOpError::NotFound("File not found".into()))?;
        if f.status == FileStatus::Processing {
            return Err(WorkerOpError::Conflict("File is currently being processed by an active worker".into()));
        }
        let library_id = f.library_id;
        let mut busy = self
            .busy_files
            .lock()
            .map_err(|_| anyhow!("busy_files lock poisoned"))?;
        if busy.contains_key(file_id) {
            return Err(WorkerOpError::Conflict("File is currently locked by another operation".into()));
        }
        busy.insert(file_id.to_string(), library_id);
        Ok(FileLeaseGuard {
            file_id: file_id.to_string(),
            busy_files: self.busy_files.clone(),
        })
    }

    pub async fn active_job_count(&self) -> usize {
        self.active_jobs.read().await.len()
    }

    async fn fire_integrations(
        &self,
        targets: &[PendingIntegration],
        ltx: &mpsc::UnboundedSender<String>,
        file: &MediaFile,
        outcome: &str,
        original_size_bytes: i64,
        output_size_bytes: Option<i64>,
    ) {
        for item in targets {
            let found = match self.db.get_integration_with_secret(&item.target).await {
                Ok(Some(v)) => Some(v),
                _ => self
                    .db
                    .get_integration_by_name_with_secret(&item.target)
                    .await
                    .ok()
                    .flatten(),
            };
            let Some(integ) = found else {
                let _ = ltx.send(format!(
                    "[helm:integration] Target '{}' not found; skipping",
                    item.target
                ));
                continue;
            };
            if !integ.record.enabled {
                let _ = ltx.send(format!(
                    "[helm:integration] '{}' is disabled; skipping",
                    integ.record.name
                ));
                continue;
            }
            let payload = serde_json::json!({
                "fileId": file.id,
                "libraryId": file.library_id,
                "fileName": file.file_name,
                "filePath": file.abs_path,
                "status": outcome,
                "originalSizeBytes": original_size_bytes,
                "outputSizeBytes": output_size_bytes,
            });
            let summary = format!("{} — {} ({})", file.file_name, outcome, item.event_name);
            match dispatch_integration(&integ, &item.event_name, &summary, payload).await {
                Ok(msg) => {
                    let _ = self
                        .db
                        .record_integration_result(&integ.record.id, "ok", &msg)
                        .await;
                    let _ = ltx.send(format!("[helm:integration] {}: {msg}", integ.record.name));
                }
                Err(err) => {
                    let msg = sanitize_integration_error(
                        &err.to_string(),
                        &integ.record.url,
                        &integ.api_key,
                    );
                    let _ = self
                        .db
                        .record_integration_result(&integ.record.id, "error", &msg)
                        .await;
                    let _ = ltx.send(format!(
                        "[helm:integration] {} failed: {msg}",
                        integ.record.name
                    ));
                }
            }
        }
    }

    pub async fn locked_file_ids(&self) -> Vec<String> {
        let mut ids: HashSet<String> = self
            .active_jobs
            .read()
            .await
            .values()
            .map(|j| j.file_id.clone())
            .collect();
        if let Ok(busy) = self.busy_files.lock() {
            ids.extend(busy.keys().cloned());
        }
        ids.into_iter().collect()
    }

    pub async fn is_library_active(&self, library_id: &str) -> bool {
        let in_jobs = self
            .active_jobs
            .read()
            .await
            .values()
            .any(|j| j.library_id == library_id);
        if in_jobs {
            return true;
        }
        let in_busy = self
            .busy_files
            .lock()
            .map(|g| g.values().any(|lid| lid == library_id))
            .unwrap_or(false);
        if in_busy {
            return true;
        }
        self.db
            .has_processing_files_in_library(library_id)
            .await
            .unwrap_or(false)
    }

    pub async fn redetect_capabilities(&self) -> Result<NodeCapabilities> {
        let mut caps = detect_capabilities().await;
        let mut sys = System::new();
        sys.refresh_memory();
        caps.total_memory_bytes = sys.total_memory();
        *self.capabilities.write().await = caps.clone();

        if let Some(mut node) = self.db.get_node(EMBEDDED_NODE_ID).await? {
            node.capabilities = caps.clone();
            node.last_seen_at = Utc::now().to_rfc3339();
            node.version = self.version.clone();
            self.db.upsert_node(&node).await?;
        }
        Ok(caps)
    }

    pub async fn redetect_node_capabilities(&self, node_id: &str) -> Result<NodeCapabilities> {
        if node_id == EMBEDDED_NODE_ID {
            return self.redetect_capabilities().await;
        }
        let rx = {
            let mut sessions = self.remote_nodes.write().await;
            let session = sessions
                .get_mut(node_id)
                .ok_or_else(|| anyhow!("Remote node '{node_id}' is not currently connected"))?;
            let (tx, rx) = oneshot::channel();
            session.pending_redetect.push(tx);
            let _ = session.tx.send(ServerToNodeMsg::RedetectCapabilities);
            rx
        };
        tokio::time::timeout(Duration::from_secs(20), rx)
            .await
            .map_err(|_| anyhow!("Timed out waiting for remote node to re-detect hardware"))?
            .map_err(|_| anyhow!("Remote node disconnected during hardware detection"))
    }

    pub async fn test_node_path_mappings(
        &self,
        node_id: &str,
        explicit_paths: Vec<String>,
    ) -> Result<TestPathMappingsResponse> {
        let node = self
            .db
            .get_node(node_id)
            .await?
            .ok_or_else(|| anyhow!("Node not found"))?;

        let mut server_paths: Vec<String> = explicit_paths
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if server_paths.is_empty() {
            let libs = self.db.list_libraries().await?;
            let mut seen = HashSet::new();
            for lib in libs {
                if !controls::accepts_library(&node, &lib.id)
                {
                    continue;
                }
                for sp in lib.source_paths {
                    if seen.insert(sp.clone()) {
                        server_paths.push(sp);
                    }
                }
                if seen.insert(lib.cache_dir.clone()) {
                    server_paths.push(lib.cache_dir);
                }
            }
        }

        if node.is_embedded {
            let checks = evaluate_local_path_checks(&server_paths, None).await;
            return Ok(TestPathMappingsResponse {
                node_id: node.id,
                storage_mode: node.storage_mode,
                checks,
            });
        }

        if node.storage_mode == StorageMode::Relay {
            let checks = server_paths
                .into_iter()
                .map(|sp| PathMappingCheckItem {
                    server_path: sp,
                    mapped_path: Some("(HTTP Relay — no mount required)".to_string()),
                    exists: true,
                    readable: true,
                    writable: true,
                    error: None,
                })
                .collect();
            return Ok(TestPathMappingsResponse {
                node_id: node.id,
                storage_mode: node.storage_mode,
                checks,
            });
        }

        let request_id = Uuid::new_v4().to_string();
        let rx = {
            let mut sessions = self.remote_nodes.write().await;
            let session = sessions
                .get_mut(node_id)
                .ok_or_else(|| anyhow!("Remote node '{node_id}' is offline"))?;
            let (tx, rx) = oneshot::channel();
            session.pending_mapping_tests.insert(request_id.clone(), tx);
            let _ = session.tx.send(ServerToNodeMsg::TestPathMappings {
                request_id: request_id.clone(),
                server_paths,
                path_mappings: node.path_mappings.clone(),
            });
            rx
        };

        let checks = match tokio::time::timeout(Duration::from_secs(15), rx).await {
            Ok(Ok(c)) => c,
            Ok(Err(_)) => return Err(anyhow!("Remote node disconnected during mapping test")),
            Err(_) => {
                if let Some(session) = self.remote_nodes.write().await.get_mut(node_id) {
                    session.pending_mapping_tests.remove(&request_id);
                }
                return Err(anyhow!("Timed out waiting for remote node path mapping check"));
            }
        };

        Ok(TestPathMappingsResponse {
            node_id: node.id,
            storage_mode: node.storage_mode,
            checks,
        })
    }

    pub async fn push_node_config_update(&self, node: &NodeRecord) {
        if node.is_embedded {
            return;
        }
        if let Some(session) = self.remote_nodes.read().await.get(&node.id) {
            session.download.set(node.worker_limits.relay_download_mbps);
            let _ = session.tx.send(ServerToNodeMsg::ConfigUpdate {
                worker_limits: WorkerLimits {
                    media_priority: helm_media::process_priority::media_priority(),
                    ..node.worker_limits.clone()
                },
                path_mappings: node.path_mappings.clone(),
                storage_mode: node.storage_mode,
                paused: node.paused,
            });
        }
    }

    pub async fn is_remote_node_connected(&self, node_id: &str) -> bool {
        self.remote_nodes.read().await.contains_key(node_id)
    }

    pub async fn cancel_job(&self, job_id: &str) -> bool {
        let remote_target = {
            let guard = self.active_jobs.read().await;
            match guard.get(job_id) {
                Some(active) if active.finalizing => return false,
                Some(active) => match &active.control {
                    JobControl::Embedded { cancel_tx } => {
                        let _ = cancel_tx.send(true);
                        return true;
                    }
                    JobControl::Remote { .. } => Some(active.node_id.clone()),
                },
                None => None,
            }
        };
        if let Some(node_id) = remote_target {
            if let Some(session) = self.remote_nodes.read().await.get(&node_id) {
                return session.tx.send(ServerToNodeMsg::CancelJob {
                    job_id: job_id.to_string(),
                }).is_ok();
            }
        }
        false
    }

    pub fn report_path(&self, job_id: &str) -> PathBuf {
        self.data_dir.join("reports").join(format!("{job_id}.log"))
    }

    pub fn reports_dir(&self) -> PathBuf {
        self.data_dir.join("reports")
    }

    pub fn start_background_loops(&self) {
        let watchdog = self.clone();
        tokio::spawn(async move { watchdog.stall_watchdog().await; });
        if self.internal_worker {
            let mgr_tel = self.clone();
            tokio::spawn(async move {
                mgr_tel.telemetry_loop().await;
            });
        }

        let mgr_disp = self.clone();
        tokio::spawn(async move {
            mgr_disp.dispatch_loop().await;
        });

        let mgr_reap = self.clone();
        tokio::spawn(async move {
            mgr_reap.lease_reaper_loop().await;
        });

        let mgr_maint = self.clone();
        tokio::spawn(async move {
            mgr_maint.maintenance_loop().await;
        });
    }

    async fn maintenance_loop(&self) {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(err) = self.recover_quarantine_moves().await {
                warn!(error = %err, "quarantine recovery sweep failed");
            }
            if let Err(err) = self.process_expired_staged_files().await {
                warn!(error = %err, "staged auto-expiry sweep failed");
            }
            if let Err(err) = self.cleanup_orphan_staged_cache_files().await {
                warn!(error = %err, "orphan staged cache cleanup failed");
            }
        }
    }

    async fn telemetry_loop(&self) {
        let mut sys = System::new_all();
        let mut peak = 0;
        let mut inhibitor = inhibitor::Inhibitor::default();
        loop {
            sys.refresh_cpu_usage();
            sys.refresh_memory();

            let cpu_usage_pct = sys.global_cpu_usage();
            let memory_used_bytes = sys.used_memory();
            let memory_total_bytes = sys.total_memory();
            let active_workers = self
                .active_jobs
                .read()
                .await
                .values()
                .filter(|j| j.node_id == EMBEDDED_NODE_ID)
                .count() as u32;
            let (gpu_usage_pct, gpu_vram_used_mb, gpu_vram_total_mb) = query_gpu_metrics().await;

            let limits = self.db.get_node(EMBEDDED_NODE_ID).await.ok().flatten()
                .map(|node|node.worker_limits).unwrap_or_default();
            let metrics = NodeMetrics {
                inhibitor: inhibitor.tick(&limits, active_workers > 0),
                cpu_usage_pct,
                memory_used_bytes,
                memory_total_bytes,
                gpu_usage_pct,
                gpu_vram_used_mb,
                gpu_vram_total_mb,
                active_workers,
                ..controls::process_metrics(&mut sys, &mut peak)
            };

            let _ = self.db.update_node_metrics(EMBEDDED_NODE_ID, &metrics).await;
            let _ = self.events.send(LiveEvent::NodeMetrics {
                node_id: EMBEDDED_NODE_ID.to_string(),
                metrics,
            });

            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    async fn lease_reaper_loop(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            self.reap_expired_remote_leases().await;
        }
    }

    async fn reap_expired_remote_leases(&self) {
        let now = Instant::now();
        let expired_job_ids: Vec<String> = {
            let guard = self.active_jobs.read().await;
            guard
                .iter()
                .filter_map(|(jid, job)| {
                    if job.finalizing {
                        return None;
                    }
                    match &job.control {
                        JobControl::Remote { lease_expires_at, .. } if *lease_expires_at <= now => {
                            Some(jid.clone())
                        }
                        _ => None,
                    }
                })
                .collect()
        };

        for jid in expired_job_ids {
            self.reap_expired_remote_job(
                &jid,
                "Remote node job lease expired — requeued for another worker",
            )
            .await;
        }

        // Also check stale heartbeats on connected remote sessions
        let stale_max = Duration::from_secs(REMOTE_NODE_STALE_SECS);
        let stale_nodes: Vec<(String, u64)> = {
            let sessions = self.remote_nodes.read().await;
            sessions
                .iter()
                .filter_map(|(nid, sess)| {
                    if sess.last_heartbeat.elapsed() >= stale_max {
                        Some((nid.clone(), sess.session_id))
                    } else {
                        None
                    }
                })
                .collect()
        };
        for (nid, sid) in stale_nodes {
            self.unregister_stale_remote_node(&nid, sid, stale_max)
                .await;
        }
    }

    /// Atomically re-check lease expiry under the write lock before reaping, so a heartbeat or
    /// progress update that renewed the lease since the read snapshot is never discarded.
    async fn reap_expired_remote_job(&self, job_id: &str, reason: &str) {
        let now = Instant::now();
        let removed = {
            let mut guard = self.active_jobs.write().await;
            let still_expired = guard.get(job_id).is_some_and(|job| {
                !job.finalizing
                    && matches!(
                        &job.control,
                        JobControl::Remote { lease_expires_at, .. } if *lease_expires_at <= now
                    )
            });
            if !still_expired {
                return;
            }
            guard.remove(job_id)
        };
        if let Some(job) = removed {
            self.finish_reaped_remote_job(job_id, job, reason).await;
        }
    }

    async fn reap_remote_job(&self, job_id: &str, reason: &str) {
        let removed = {
            let mut guard = self.active_jobs.write().await;
            if guard.get(job_id).is_some_and(|j| j.finalizing) {
                return;
            }
            guard.remove(job_id)
        };
        if let Some(job) = removed {
            self.finish_reaped_remote_job(job_id, job, reason).await;
        }
    }

    async fn finish_reaped_remote_job(&self, job_id: &str, job: ActiveJob, reason: &str) {
        let JobControl::Remote {
            relay_upload_path,
            in_flight_relay_parts,
            ..
        } = job.control
        else {
            return;
        };

        warn!(job_id = %job_id, node_id = %job.node_id, file_id = %job.file_id, "{reason}");
        if let Some(p) = relay_upload_path {
            let _ = fs::remove_file(&p).await;
        }
        for (_, part) in in_flight_relay_parts {
            let _ = fs::remove_file(&part).await;
        }

        let _ = self
            .db
            .finish_job(job_id, JobStatus::Failed, None, Some(reason))
            .await;
        if let Some(hid) = job.handoff_id.as_deref() {
            // Only requeue the active handoff checkpoint — its parent automation item remains
            // in 'handed_off' state so recovery never restarts the flow from scratch.
            let _ = self.db.requeue_flow_handoff(hid, &job.file_id).await;
        } else if let Some(item_id) = job.automation_item_id.as_deref() {
            let _ = self.db.requeue_automation_run_item(item_id, &job.file_id).await;
        }
        match job.job_type {
            JobType::Transcode => {
                let _ = self
                    .db
                    .update_file_status(&job.file_id, FileStatus::Queued, Some(reason))
                    .await;
            }
            JobType::HealthCheck => {
                let _ = self
                    .db
                    .update_file_health(&job.file_id, HealthStatus::Queued, Some(reason))
                    .await;
            }
        }
        let _ = self.events.send(LiveEvent::JobFinished {
            job_id: job_id.to_string(),
            file_id: job.file_id.clone(),
            status: JobStatus::Failed,
            output_size_bytes: None,
            error_summary: Some(reason.to_string()),
            from_automation: job.automation_item_id.is_some(),
        });
        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: job.file_id,
            library_id: job.library_id,
        });
        self.notify_work();
    }

    async fn dispatch_loop(&self) {
        loop {
            if let Err(err) = self.dispatch_tick().await {
                warn!(error = %err, "dispatch tick failed");
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                _ = self.wake.notified() => {}
            }
        }
    }

    async fn dispatch_tick(&self) -> Result<()> {
        let samples = self
            .cache_sampler
            .read(&self.db.list_libraries().await?)
            .await;

        // Hold state_lock across DB claim + active_jobs registration so HTTP mutations/deletions
        // can NEVER race with a worker claiming a file or library.
        let _state_guard = self.state_lock.lock().await;

        if self.draining.load(Ordering::Acquire)
            || self.db.get_setting("dispatch_paused").await? == Some(serde_json::Value::Bool(true))
        {
            return Ok(());
        }

        // Bound the time spent deferring a large backlog under the scheduler lock.
        let started = Instant::now();
        let mut deferred = 0;
        let mut deferral_limit_reached = || {
            deferred += 1;
            deferred >= 16 || started.elapsed() >= Duration::from_millis(500)
        };
        let libraries = self.db.list_libraries().await?;
        let mut capacity = capacity::Capacity::build(&self.db, &libraries, &samples).await?;
        let all_libs_map: HashMap<String, Library> = libraries
            .iter()
            .map(|lib| (lib.id.clone(), lib.clone()))
            .collect();
        let active_libs: HashMap<String, Library> = libraries
            .into_iter()
            .filter(|lib| !lib.paused && is_within_schedule(&lib.schedule))
            .map(|lib| (lib.id.clone(), lib))
            .collect();

        let mut has_queued_auto_items = !self
            .db
            .list_queued_automation_run_items_page(None, 1)
            .await
            .unwrap_or_default()
            .is_empty();
        let mut has_waiting_handoffs = !self
            .db
            .list_waiting_flow_handoffs_page(None, 1)
            .await
            .unwrap_or_default()
            .is_empty();

        if active_libs.is_empty() && !has_queued_auto_items && !has_waiting_handoffs {
            return Ok(());
        }

        let global_queue_order = self.db.get_global_queue_order().await?;

        // Snapshot all referenced flows and their transitive sub-flows ONCE under state_lock so
        // concurrent flow edits cannot switch a reserved CPU slot into a GPU encode (or vice versa)
        // on any node.
        let mut flow_snapshots: HashMap<String, (FlowRecord, HashMap<String, FlowRecord>)> =
            HashMap::new();
        let mut all_flows: HashMap<String, FlowRecord> = HashMap::new();
        let has_any_flow = has_queued_auto_items
            || has_waiting_handoffs
            || active_libs
                .values()
                .any(|l| l.flow_id.as_deref().is_some_and(|s| !s.trim().is_empty()));
        if has_any_flow {
            all_flows = self
                .db
                .list_flows()
                .await?
                .into_iter()
                .map(|f| (f.id.clone(), f))
                .collect();
            for lib in active_libs.values() {
                if let Some(flow_id) = lib.flow_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if let Some(flow) = all_flows.get(flow_id) {
                        let subs = collect_sub_flow_snapshots(&flow.graph, &all_flows);
                        flow_snapshots.insert(lib.id.clone(), (flow.clone(), subs));
                    }
                }
            }
        }

        // Dispatch across all eligible nodes in priority order (highest priority first).
        let mut nodes = self.db.list_nodes().await?;
        let priority_enabled = self.db.get_setting("use_node_priority").await? != Some(serde_json::json!(false));
        nodes.sort_by(|a, b| {
            (if priority_enabled { b.priority.cmp(&a.priority) } else { std::cmp::Ordering::Equal })
                .then_with(|| b.is_embedded.cmp(&a.is_embedded))
                .then_with(|| a.name.cmp(&b.name))
        });

        let embedded_caps = self.capabilities.read().await.clone();

        let (slot, _) = current_schedule_slot_and_tz();
        // In preference mode, visit the entire fleet before allowing fallback
        // claims. A health-only node must respect a transcode backlog on another
        // node and vice versa. Dedicated handoffs and automations run only once.
        let preference = self.db.get_setting("queue_priority").await?;
        let preferred_health = match preference.as_ref().and_then(serde_json::Value::as_str) {
            Some("health_check") => Some(true),
            Some("transcode") => Some(false),
            _ => None,
        };
        let mut preferred_pending = false;
        let fallback_nodes = if preferred_health.is_some() { nodes.clone() } else { Vec::new() };
        for (mut node, fallback) in nodes.into_iter().map(|n| (n, false))
            .chain(fallback_nodes.into_iter().map(|n| (n, true)))
        {
            if fallback && preferred_pending {
                break;
            }
            let allow_health = preferred_health.is_none_or(|health| health != fallback);
            if node.paused || node.status != "online" || !node.worker_limits.apply_hour(&node.schedule, slot) {
                continue;
            }
            if !node.is_embedded && !self.remote_nodes.read().await.get(&node.id).is_some_and(|s| !s.stopping) {
                continue;
            }

            let node_caps = if node.is_embedded {
                embedded_caps.clone()
            } else {
                node.capabilities.clone()
            };

            // Filter active libraries by per-node library routing and (for remote Direct nodes)
            // verify that the node has valid path mappings for the library's cache & source roots.
            let node_libs: HashMap<String, &Library> = active_libs
                .iter()
                .filter(|(lid, lib)| {
                    if !controls::accepts_library(&node, *lid)
                    {
                        return false;
                    }
                    if !node_matches_required_tags(&node.tags, &lib.required_node_tags) {
                        return false;
                    }
                    if !node.is_embedded && node.storage_mode == StorageMode::Direct {
                        let cache_ok = translate_path(&lib.cache_dir, &node.path_mappings).is_some();
                        let src_ok = !lib.source_paths.is_empty()
                            && lib
                                .source_paths
                                .iter()
                                .all(|sp| translate_path(sp, &node.path_mappings).is_some());
                        if !cache_ok || !src_ok {
                            return false;
                        }
                    }
                    true
                })
                .map(|(k, v)| (k.clone(), v))
                .collect();

            if node_libs.is_empty() && !has_queued_auto_items && !has_waiting_handoffs {
                continue;
            }

            // Count active slots owned by THIS node
            let (mut running_cpu, mut running_gpu, mut running_health_cpu, mut running_health_gpu) = {
                let guard = self.active_jobs.read().await;
                let mut c = 0u32;
                let mut g = 0u32;
                let mut hc = 0u32;
                let mut hg = 0u32;
                for j in guard.values().filter(|j| j.node_id == node.id) {
                    match j.job_type {
                        JobType::HealthCheck => {
                            if j.uses_gpu {
                                hg += 1;
                            } else {
                                hc += 1;
                            }
                        }
                        JobType::Transcode => {
                            if j.uses_gpu {
                                g += 1;
                            } else {
                                c += 1;
                            }
                        }
                    }
                }
                (c, g, hc, hg)
            };

            // CPU work borrowing a GPU slot still occupies that slot next tick.
            if node.worker_limits.gpu_accepts_cpu {
                let borrowed = controls::borrowed_slots(&node.worker_limits, running_cpu, running_gpu, running_health_gpu);
                running_gpu = running_gpu.saturating_add(borrowed);
                running_cpu -= borrowed;
            }
            // 0a. Waiting mid-flow worker handoffs routed by required tags / embedded-server policy.
            // Keyset-paginated so an arbitrarily large blocked batch never starves runnable handoffs behind it.
            if !fallback && has_waiting_handoffs {
                const PAGE_SIZE: i64 = 500;
                let mut cursor: Option<(String, String)> = None;
                let mut saw_unclaimed_handoff = false;
                let mut exhausted = false;
                loop {
                    let has_any_slot = running_cpu < node.worker_limits.transcode_cpu
                        || (node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                            && node.worker_limits.gpu_dispatch_allowed(&node.metrics));
                    if !has_any_slot {
                        saw_unclaimed_handoff = true;
                        break;
                    }
                    let page = self
                        .db
                        .list_waiting_flow_handoffs_page(
                            cursor.as_ref().map(|(c, id)| (c.as_str(), id.as_str())),
                            PAGE_SIZE,
                        )
                        .await
                        .unwrap_or_default();
                    if page.is_empty() {
                        exhausted = true;
                        break;
                    }
                    let page_len = page.len() as i64;
                    cursor = page.last().map(|h| (h.created_at.clone(), h.id.clone()));
                    for h in page {
                        let has_any_slot = running_cpu < node.worker_limits.transcode_cpu
                            || (node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                                && node.worker_limits.gpu_dispatch_allowed(&node.metrics));
                        if !has_any_slot {
                            saw_unclaimed_handoff = true;
                            break;
                        }
                        if h.require_embedded && !node.is_embedded {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        if !h.allowed_node_ids.is_empty()
                            && !h.allowed_node_ids.iter().any(|id| id == &node.id)
                        {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        if !node_matches_required_tags(&node.tags, &h.required_tags) {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        let Some(mut lib) = all_libs_map.get(&h.library_id).cloned() else {
                            let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                            if let Some(ref cp) = h.working_cache_path {
                                let _ = fs::remove_file(cp).await;
                            }
                            if let Some(ref aid) = h.automation_item_id {
                                let _ = self
                                    .db
                                    .complete_automation_run_item(
                                        aid,
                                        "failed",
                                        None,
                                        Some("Library removed before handoff"),
                                    )
                                    .await;
                            }
                            continue;
                        };
                        if let Some(id) = h.automation_item_id.as_deref() {
                            self.db.apply_automation_payload(id, &mut lib).await?;
                        }
                        // Enforce node-library authorization on every handoff leg!
                        // (Node tag requirement for this leg is explicitly `h.required_tags` from `require_node_tag`.)
                        if !controls::accepts_library(&node, &lib.id)
                        {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        if !node.is_embedded && node.storage_mode == StorageMode::Direct {
                            let cache_ok =
                                translate_path(&lib.cache_dir, &node.path_mappings).is_some();
                            let src_ok = !lib.source_paths.is_empty()
                                && lib
                                    .source_paths
                                    .iter()
                                    .all(|sp| translate_path(sp, &node.path_mappings).is_some());
                            if !cache_ok || !src_ok {
                                saw_unclaimed_handoff = true;
                                continue;
                            }
                        }
                        // Prefer the pinned flow & sub-flow snapshots captured at handoff creation so
                        // mid-flight Flow edits can never panic or mutate the remaining leg.
                        let (flow, subs) = if let Some(ref raw_flow) = h.flow_snapshot_json {
                            match serde_json::from_str::<FlowRecord>(raw_flow) {
                                Ok(pinned_flow) => {
                                    let pinned_subs: HashMap<String, FlowRecord> = h
                                        .sub_flows_snapshot_json
                                        .as_deref()
                                        .and_then(|s| serde_json::from_str(s).ok())
                                        .unwrap_or_else(|| {
                                            collect_sub_flow_snapshots(&pinned_flow.graph, &all_flows)
                                        });
                                    (pinned_flow, pinned_subs)
                                }
                                Err(_) => {
                                    let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                                    if let Some(ref cp) = h.working_cache_path {
                                        let _ = fs::remove_file(cp).await;
                                    }
                                    if let Some(ref aid) = h.automation_item_id {
                                        let _ = self
                                            .db
                                            .complete_automation_run_item(
                                                aid,
                                                "failed",
                                                None,
                                                Some("Corrupt pinned flow snapshot on handoff"),
                                            )
                                            .await;
                                    }
                                    continue;
                                }
                            }
                        } else {
                            let Some(f) = all_flows.get(&h.flow_id).cloned() else {
                                let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                                if let Some(ref cp) = h.working_cache_path {
                                    let _ = fs::remove_file(cp).await;
                                }
                                if let Some(ref aid) = h.automation_item_id {
                                    let _ = self
                                        .db
                                        .complete_automation_run_item(
                                            aid,
                                            "failed",
                                            None,
                                            Some("Flow deleted before handoff resumed"),
                                        )
                                        .await;
                                }
                                continue;
                            };
                            let s = collect_sub_flow_snapshots(&f.graph, &all_flows);
                            (f, s)
                        };
                        // Validate resume node still exists & is a require_node_tag boundary
                        let resume_ok = flow.graph.nodes.iter().any(|n| {
                            n.id == h.resume_node_id && n.block_type == "require_node_tag"
                        });
                        if !resume_ok {
                            let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                            let _ = self
                                .db
                                .update_file_status(
                                    &h.file_id,
                                    FileStatus::Error,
                                    Some("Handoff resume node no longer exists or changed block type"),
                                )
                                .await;
                            if let Some(ref cp) = h.working_cache_path {
                                let _ = fs::remove_file(cp).await;
                            }
                            if let Some(ref aid) = h.automation_item_id {
                                let _ = self
                                    .db
                                    .complete_automation_run_item(
                                        aid,
                                        "failed",
                                        None,
                                        Some("Handoff resume node invalid"),
                                    )
                                    .await;
                            }
                            continue;
                        }
                        // Preserve server-only handling of credentials & external plugins on resumed leg
                        if !node.is_embedded
                            && flow_requires_embedded_node_from(
                                &flow.graph,
                                &subs,
                                Some(&h.resume_node_id),
                            )
                        {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        // Resuming a modified working checkpoint always probes the checkpoint file
                        // with ffprobe before executing downstream nodes (even when downstream blocks
                        // only inspect variables, stage, or skip).
                        if h.working_is_modified && node_caps.ffprobe_version.is_none() {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        if !flow_node_has_required_tools_for_node(
                            &flow.graph,
                            &subs,
                            &node_caps,
                            &node.tags,
                            node.is_embedded,
                            Some(&h.resume_node_id),
                        ) {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        let uses_gpu = flow_uses_gpu_for_node(
                            &flow.graph,
                            &subs,
                            &node_caps,
                            &node.tags,
                            node.is_embedded,
                            Some(&h.resume_node_id),
                        );
                        let has_slot = if uses_gpu {
                            node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                                && node.worker_limits.gpu_dispatch_allowed(&node.metrics)
                        } else {
                            running_cpu < node.worker_limits.transcode_cpu
                        };
                        if !has_slot || !capacity.allows(&lib.id) {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        let locked = self.locked_file_ids().await;
                        if locked.iter().any(|id| id == &h.file_id) {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        let Some(file) = self.db.get_file(&h.file_id).await? else {
                            let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                            if let Some(ref cp) = h.working_cache_path {
                                let _ = fs::remove_file(cp).await;
                            }
                            continue;
                        };
                        if file.quarantined_path.is_some() || file.status == FileStatus::Hold {
                            saw_unclaimed_handoff = true;
                            continue;
                        }
                        if !self.db.claim_flow_handoff(&h.id, &h.file_id).await? {
                            continue;
                        }
                        capacity.reserve(&lib.id);
                        let auto_item = h.automation_item_id.clone();
                        if node.is_embedded {
                            self.spawn_transcode_job(
                                file,
                                lib,
                                Some(flow),
                                subs,
                                node_caps.clone(),
                                node.tags.clone(),
                                uses_gpu,
                                auto_item,
                                Some(h),
                            )
                            .await?;
                            if uses_gpu {
                                running_gpu += 1;
                            } else {
                                running_cpu += 1;
                            }
                        } else if self
                            .spawn_remote_transcode_job(
                                &node,
                                file,
                                lib,
                                Some(flow),
                                subs,
                                uses_gpu,
                                auto_item,
                                Some(h.clone()),
                            )
                            .await?
                        {
                            if uses_gpu {
                                running_gpu += 1;
                            } else {
                                running_cpu += 1;
                            }
                        } else {
                            let _ = self.db.requeue_flow_handoff(&h.id, &h.file_id).await;
                            saw_unclaimed_handoff = true;
                        }
                    }
                    if page_len < PAGE_SIZE {
                        exhausted = true;
                        break;
                    }
                }
                if exhausted && !saw_unclaimed_handoff {
                    has_waiting_handoffs = false;
                }
            }

            // 0. Scheduled / API Flow automation run items routed to this node.
            // Keyset-paginated so a large batch targeting another node never starves later items.
            if !fallback && has_queued_auto_items {
                const PAGE_SIZE: i64 = 500;
                let mut cursor: Option<(i64, String, i64, String)> = None;
                let mut saw_unclaimed_item = false;
                let mut exhausted = false;
                'automation_pages: loop {
                    let has_any_slot = running_cpu < node.worker_limits.transcode_cpu
                        || (node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                            && node.worker_limits.gpu_dispatch_allowed(&node.metrics));
                    if !has_any_slot && cursor.as_ref().is_some_and(|(priority, ..)| *priority < 2) {
                        saw_unclaimed_item = true;
                        break;
                    }
                    let page = self
                        .db
                        .list_queued_automation_run_items_page(
                            cursor
                                .as_ref()
                                .map(|(p, c, s, id)| (*p, c.as_str(), *s, id.as_str())),
                            PAGE_SIZE,
                        )
                        .await
                        .unwrap_or_default();
                    if page.is_empty() {
                        exhausted = true;
                        break;
                    }
                    let page_len = page.len() as i64;
                    cursor = page
                        .last()
                        .map(|i| (i.launch_priority, i.created_at.clone(), i.seq, i.id.clone()));
                    for item in page {
                        let has_any_slot = running_cpu < node.worker_limits.transcode_cpu
                            || (node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                                && node.worker_limits.gpu_dispatch_allowed(&node.metrics));
                        if !has_any_slot && item.launch_priority < 2 {
                            saw_unclaimed_item = true;
                            break;
                        }
                        if !item.allowed_node_ids.is_empty()
                            && !item.allowed_node_ids.iter().any(|id| id == &node.id)
                        {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        let Some(mut lib) = all_libs_map.get(&item.library_id).cloned() else {
                            let _ = self
                                .db
                                .complete_automation_run_item(
                                    &item.id,
                                    "failed",
                                    None,
                                    Some("Target library no longer exists"),
                                )
                                .await;
                            continue;
                        };
                        // Automations supply their own Flow, even for libraries without
                        // one assigned. Use the live policy under state_lock before
                        // routing or claiming work queued under an earlier profile.
                        if lib.transcode_profile.bilingual_episode {
                            self.db
                                .complete_automation_run_item(
                                    &item.id,
                                    "failed",
                                    None,
                                    Some("Flow automations cannot override manual bilingual episode review"),
                                )
                                .await?;
                            if deferral_limit_reached() {
                                // Stop automation paging across all nodes for this tick.
                                // Let ordinary queues run, then reacquire the scheduler
                                // lock with a fresh library snapshot for the next slice.
                                has_queued_auto_items = false;
                                self.notify_work();
                                break 'automation_pages;
                            }
                            continue;
                        }
                        if !controls::accepts_library(&node, &lib.id)
                        {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        if !node_matches_required_tags(&node.tags, &lib.required_node_tags) {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        if !node.is_embedded && node.storage_mode == StorageMode::Direct {
                            let cache_ok =
                                translate_path(&lib.cache_dir, &node.path_mappings).is_some();
                            let src_ok = !lib.source_paths.is_empty()
                                && lib
                                    .source_paths
                                    .iter()
                                    .all(|sp| translate_path(sp, &node.path_mappings).is_some());
                            if !cache_ok || !src_ok {
                                saw_unclaimed_item = true;
                                continue;
                            }
                        }
                        let Some(flow) = all_flows.get(&item.flow_id).cloned() else {
                            let _ = self
                                .db
                                .complete_automation_run_item(
                                    &item.id,
                                    "failed",
                                    None,
                                    Some("Target flow no longer exists"),
                                )
                                .await;
                            continue;
                        };
                        let subs = collect_sub_flow_snapshots(&flow.graph, &all_flows);
                        if !node.is_embedded
                            && flow_requires_embedded_node_with_subflows(&flow.graph, &subs)
                        {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        if !flow_node_has_required_tools_for_node(
                            &flow.graph,
                            &subs,
                            &node_caps,
                            &node.tags,
                            node.is_embedded,
                            None,
                        ) {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        let uses_gpu = flow_uses_gpu_for_node(
                            &flow.graph,
                            &subs,
                            &node_caps,
                            &node.tags,
                            node.is_embedded,
                            None,
                        );
                        let has_slot = if uses_gpu {
                            node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                                && node.worker_limits.gpu_dispatch_allowed(&node.metrics)
                        } else {
                            running_cpu < node.worker_limits.transcode_cpu
                        };
                        // Permit at most one extra slot per class. VRAM, combined GPU
                        // limits, disk reserves and explicit node pauses still apply.
                        let extra_slot = item.launch_priority == 2 && if uses_gpu {
                            running_gpu == node.worker_limits.transcode_gpu
                                && node.worker_limits.gpu_slot_open(running_gpu, running_health_gpu)
                                && node.worker_limits.gpu_dispatch_allowed(&node.metrics)
                        } else {
                            running_cpu == node.worker_limits.transcode_cpu
                        };
                        if (!has_slot && !extra_slot)
                            || !capacity.allows_automation(&lib.id, item.bypass_staging) {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        let locked = self.locked_file_ids().await;
                        if locked.iter().any(|id| id == &item.file_id) {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        let Some(file) = self.db.get_file(&item.file_id).await? else {
                            let _ = self
                                .db
                                .complete_automation_run_item(
                                    &item.id,
                                    "failed",
                                    None,
                                    Some("Target media file no longer exists"),
                                )
                                .await;
                            continue;
                        };
                        if !self.intake_ready(&file, &lib, JobType::Transcode).await? {
                            saw_unclaimed_item = true;
                            continue;
                        }
                        self.db.apply_automation_payload(&item.id, &mut lib).await?;
                        match self
                            .db
                            .claim_automation_run_item_with_file(
                                &item.id,
                                &item.file_id,
                                &item.file_scope,
                            )
                            .await?
                        {
                            Ok(()) => {}
                            Err("busy") => {
                                saw_unclaimed_item = true;
                                continue;
                            }
                            Err("already_claimed") => {
                                continue;
                            }
                            Err(reason) => {
                                let msg = match reason {
                                    "quarantined" => "File is quarantined",
                                    "ineligible_status" => "File is held or staged",
                                    "ineligible_scope" => {
                                        "File status no longer matches automation scope"
                                    }
                                    _ => "Target media file no longer exists",
                                };
                                let _ = self
                                    .db
                                    .complete_automation_run_item(
                                        &item.id,
                                        "skipped",
                                        None,
                                        Some(msg),
                                    )
                                    .await;
                                continue;
                            }
                        }
                        capacity.reserve(&lib.id);
                        if node.is_embedded {
                            self.spawn_transcode_job(
                                file,
                                lib,
                                Some(flow),
                                subs,
                                node_caps.clone(),
                                node.tags.clone(),
                                uses_gpu,
                                Some(item.id.clone()),
                                None,
                            )
                            .await?;
                            if uses_gpu {
                                running_gpu += 1;
                            } else {
                                running_cpu += 1;
                            }
                        } else if self
                            .spawn_remote_transcode_job(
                                &node,
                                file,
                                lib,
                                Some(flow),
                                subs,
                                uses_gpu,
                                Some(item.id.clone()),
                                None,
                            )
                            .await?
                        {
                            if uses_gpu {
                                running_gpu += 1;
                            } else {
                                running_cpu += 1;
                            }
                        } else {
                            let _ = self
                                .db
                                .requeue_automation_run_item(&item.id, &item.file_id)
                                .await;
                            saw_unclaimed_item = true;
                        }
                    }
                    if page_len < PAGE_SIZE {
                        exhausted = true;
                        break;
                    }
                }
                if exhausted && !saw_unclaimed_item {
                    has_queued_auto_items = false;
                }
            }

            // 1. Health checks for this node (separate GPU thorough decode pool + CPU health pool;
            //    libraries may allow CPU-only, GPU-only, or both worker classes).
            let node_can_gpu_health = node.worker_limits.health_check_gpu > 0
                && node.worker_limits.gpu_dispatch_allowed(&node.metrics)
                && resolve_health_hw_decoder(&node_caps, &node.health_check_config).is_some();

            let gpu_health_libs: Vec<(String, i32, QueueOrder)> = if node_can_gpu_health {
                node_libs
                    .values()
                    .filter(|l| {
                        let policy = l.effective_health_policy();
                        policy.enabled
                            && policy.thorough_enabled
                            && policy.allow_gpu_workers
                            && node_has_required_health_tools(&policy, &node_caps)
                    })
                    .map(|l| {
                        (
                            l.id.clone(),
                            l.priority,
                            l.queue_order.unwrap_or(global_queue_order),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };

            let cpu_health_libs: Vec<(String, i32, QueueOrder)> = node_libs
                .values()
                .filter(|l| {
                    let policy = l.effective_health_policy();
                    policy.enabled
                        && policy.allow_cpu_workers
                        && node_has_required_health_tools(&policy, &node_caps)
                })
                .map(|l| {
                    (
                        l.id.clone(),
                        l.priority,
                        l.queue_order.unwrap_or(global_queue_order),
                    )
                })
                .collect();

            if !fallback && preferred_health == Some(true) && !preferred_pending {
                let eligible: Vec<_> = gpu_health_libs.iter()
                    .chain(cpu_health_libs.iter().filter(|_| node.worker_limits.health_check > 0))
                    .map(|(id, ..)| id.clone()).collect();
                preferred_pending = self.db.has_pending_queue(true, &eligible, &self.locked_file_ids().await).await?;
            }

            while allow_health && running_health_gpu < node.worker_limits.health_check_gpu
                && node.worker_limits.gpu_slot_open(running_gpu, running_health_gpu)
                && !gpu_health_libs.is_empty()
            {
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_health_file_ordered(&gpu_health_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    if !self.intake_ready(&file, &lib, JobType::HealthCheck).await? {
                        if deferral_limit_reached() {
                            return Ok(());
                        }
                        continue;
                    }
                    if node.is_embedded {
                        self.spawn_health_job(file, lib, node.health_check_config.clone(), true)
                            .await?;
                        running_health_gpu += 1;
                    } else if self.spawn_remote_health_job(&node, file, lib, true).await? {
                        running_health_gpu += 1;
                    } else {
                        break;
                    }
                }
            }

            while allow_health && running_health_cpu < node.worker_limits.health_check
                && !cpu_health_libs.is_empty()
            {
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_health_file_ordered(&cpu_health_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    if !self.intake_ready(&file, &lib, JobType::HealthCheck).await? {
                        if deferral_limit_reached() {
                            return Ok(());
                        }
                        continue;
                    }
                    if node.is_embedded {
                        self.spawn_health_job(file, lib, node.health_check_config.clone(), false)
                            .await?;
                        running_health_cpu += 1;
                    } else if self.spawn_remote_health_job(&node, file, lib, false).await? {
                        running_health_cpu += 1;
                    } else {
                        break;
                    }
                }
            }

            if preferred_health.is_some() && allow_health {
                continue;
            }

            // 2. Partition this node's eligible libraries by GPU vs CPU using THIS node's
            //    capabilities, skipping any library whose required media tools are missing.
            let mut gpu_libs: Vec<(String, i32, QueueOrder)> = Vec::new();
            let mut cpu_libs: Vec<(String, i32, QueueOrder)> = Vec::new();
            for lib in node_libs.values() {
                let uses_gpu =
                    if let Some(flow_id) = lib.flow_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        match flow_snapshots.get(&lib.id) {
                            Some((flow, subs)) => {
                                if !node.is_embedded
                                    && flow_requires_embedded_node_with_subflows(&flow.graph, subs)
                                {
                                    continue;
                                }
                                if !flow_node_has_required_tools_for_node(
                                    &flow.graph,
                                    subs,
                                    &node_caps,
                                    &node.tags,
                                    node.is_embedded,
                                    None,
                                ) {
                                    continue;
                                }
                                flow_uses_gpu_for_node(
                                    &flow.graph,
                                    subs,
                                    &node_caps,
                                    &node.tags,
                                    node.is_embedded,
                                    None,
                                )
                            }
                            None => {
                                warn!(library_id = %lib.id, flow_id = %flow_id, "Assigned flow missing");
                                continue;
                            }
                        }
                    } else if lib.transcode_profile.enabled {
                        if !profile_node_has_required_tools(&lib.transcode_profile, &node_caps) {
                            continue;
                        }
                        profile_uses_gpu(&lib.transcode_profile, &node_caps)
                    } else {
                        continue;
                    };
                let entry = (
                    lib.id.clone(),
                    lib.priority,
                    lib.queue_order.unwrap_or(global_queue_order),
                );
                if uses_gpu {
                    gpu_libs.push(entry);
                } else {
                    cpu_libs.push(entry);
                }
            }

            if !fallback && preferred_health == Some(false) && !preferred_pending {
                // Count configured slots even when occupied, but skip libraries
                // blocked by routing, tools, cache policy or a disabled pool.
                let gpu_enabled = node.worker_limits.transcode_gpu > 0
                    && node.worker_limits.gpu_dispatch_allowed(&node.metrics);
                let cpu_enabled = controls::cpu_capacity(&node.worker_limits, 0, 0) > 0;
                let eligible: Vec<_> = gpu_libs.iter().filter(|_| gpu_enabled)
                    .chain(cpu_libs.iter().filter(|_| cpu_enabled))
                    .filter(|(id, ..)| capacity.allows(id))
                    .map(|(id, ..)| id.clone()).collect();
                preferred_pending = self.db.has_pending_queue(false, &eligible, &self.locked_file_ids().await).await?;
            }

            while node.worker_limits.gpu_transcode_open(running_gpu, running_health_gpu)
                && !gpu_libs.is_empty()
                && node.worker_limits.gpu_dispatch_allowed(&node.metrics)
            {
                gpu_libs.retain(|(id, _, _)| capacity.allows(id));
                if gpu_libs.is_empty() {
                    break;
                }
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_transcode_file_ordered(&gpu_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    if !self.intake_ready(&file, &lib, JobType::Transcode).await? {
                        if deferral_limit_reached() {
                            return Ok(());
                        }
                        continue;
                    }
                    capacity.reserve(&lib.id);
                    let (flow_snap, sub_flows) = match flow_snapshots.get(&lib.id).cloned() {
                        Some((f, subs)) => (Some(f), subs),
                        None => (None, HashMap::new()),
                    };
                    if node.is_embedded {
                        self.spawn_transcode_job(
                            file,
                            lib,
                            flow_snap,
                            sub_flows,
                            node_caps.clone(),
                            node.tags.clone(),
                            true,
                            None,
                            None,
                        )
                        .await?;
                        running_gpu += 1;
                    } else if self
                        .spawn_remote_transcode_job(
                            &node,
                            file,
                            lib,
                            flow_snap,
                            sub_flows,
                            true,
                            None,
                            None,
                        )
                        .await?
                    {
                        running_gpu += 1;
                    } else {
                        break;
                    }
                }
            }

            // Only lend idle transcode slots after native GPU work has had first choice.
            let cpu_limit = controls::cpu_capacity(&node.worker_limits, running_gpu, running_health_gpu);
            while running_cpu < cpu_limit && !cpu_libs.is_empty() {
                cpu_libs.retain(|(id, _, _)| capacity.allows(id));
                if cpu_libs.is_empty() {
                    break;
                }
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_transcode_file_ordered(&cpu_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    if !self.intake_ready(&file, &lib, JobType::Transcode).await? {
                        if deferral_limit_reached() {
                            return Ok(());
                        }
                        continue;
                    }
                    capacity.reserve(&lib.id);
                    let (flow_snap, sub_flows) = match flow_snapshots.get(&lib.id).cloned() {
                        Some((f, subs)) => (Some(f), subs),
                        None => (None, HashMap::new()),
                    };
                    if node.is_embedded {
                        self.spawn_transcode_job(
                            file,
                            lib,
                            flow_snap,
                            sub_flows,
                            node_caps.clone(),
                            node.tags.clone(),
                            false,
                            None,
                            None,
                        )
                        .await?;
                        running_cpu += 1;
                    } else if self
                        .spawn_remote_transcode_job(
                            &node,
                            file,
                            lib,
                            flow_snap,
                            sub_flows,
                            false,
                            None,
                            None,
                        )
                        .await?
                    {
                        running_cpu += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        Ok(())
    }

    async fn spawn_health_job(
        &self,
        file: MediaFile,
        lib: Library,
        node_health_config: NodeHealthCheckConfig,
        use_gpu: bool,
    ) -> Result<()> {
        let job_id = Uuid::new_v4().to_string();
        let report_path = self.report_path(&job_id);
        let slot = if use_gpu { "health_gpu" } else { "health" }.to_string();
        let policy = lib.effective_health_policy();
        let engine = if policy.quick_enabled
            && !policy.thorough_enabled
            && policy.quick_engine == QuickHealthEngine::Handbrake
        {
            MediaEngine::Handbrake
        } else {
            MediaEngine::Ffmpeg
        };
        let job = Job {
            id: job_id.clone(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::HealthCheck,
            engine,
            node_id: EMBEDDED_NODE_ID.to_string(),
            worker_slot: slot,
            status: JobStatus::Running,
            priority: lib.priority,
            progress_pct: 0.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: format!(
                "Health check ({:?}{})",
                policy.effective_mode(),
                if use_gpu { " · GPU" } else { "" }
            ),
            input_size_bytes: file.size_bytes,
            output_size_bytes: None,
            command_preview: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            report_path: Some(report_path.to_string_lossy().to_string()),
            error_summary: None,
            quality_metrics: None,
        };

        self.db.insert_job(&job).await?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                step: controls::Step::default(),
                acknowledged: true,
                retiring: false,
                node_id: EMBEDDED_NODE_ID.to_string(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::HealthCheck,
                uses_gpu: use_gpu,
                finalizing: false,
                automation_item_id: None,
                handoff_id: None,
                control: JobControl::Embedded { cancel_tx },
            },
        );
        let _ = self.events.send(LiveEvent::JobStarted { job });

        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.execute_health_job(
                job_id,
                file,
                lib,
                node_health_config,
                use_gpu,
                report_path,
                cancel_rx,
            )
            .await;
        });

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_health_job(
        &self,
        job_id: String,
        file: MediaFile,
        lib: Library,
        node_health_config: NodeHealthCheckConfig,
        use_gpu: bool,
        report_path: PathBuf,
        cancel_rx: watch::Receiver<bool>,
    ) {
        let (ptx, mut prx) = mpsc::unbounded_channel::<helm_media::RunProgress>();
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();

        let db_p = self.db.clone();
        let ev_p = self.events.clone();
        let jid_p = job_id.clone();
        let fid_p = file.id.clone();
        let active = self.active_jobs.clone();
        let prog_task = tokio::spawn(async move {
            let mut last_db = Instant::now() - Duration::from_secs(5);
            while let Some(p) = prx.recv().await {
                if let Some(job) = active.write().await.get_mut(&jid_p) {
                    job.step.update(&p.step, p.written_bytes);
                }
                let _ = ev_p.send(LiveEvent::JobProgress {
                    job_id: jid_p.clone(),
                    file_id: fid_p.clone(),
                    progress_pct: p.progress_pct,
                    fps: p.fps,
                    speed: p.speed,
                    eta_secs: p.eta_secs,
                    current_step: p.step.clone(),
                });
                if last_db.elapsed() >= Duration::from_secs(1) {
                    let _ = db_p
                        .update_job_progress(
                            &jid_p,
                            p.progress_pct,
                            p.fps,
                            p.speed,
                            p.eta_secs,
                            &p.step,
                            None,
                        )
                        .await;
                    last_db = Instant::now();
                }
            }
        });

        let ev_l = self.events.clone();
        let jid_l = job_id.clone();
        let rpath = report_path.clone();
        let log_task = tokio::spawn(async move {
            let mut log_file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&rpath)
                .await
                .ok();
            while let Some(line) = lrx.recv().await {
                if let Some(f) = log_file.as_mut() {
                    let _ = f.write_all(format!("{line}\n").as_bytes()).await;
                }
                let _ = ev_l.send(LiveEvent::JobLog {
                    job_id: jid_l.clone(),
                    line,
                });
            }
        });

        let checked_source = snapshot_source_identity(Path::new(&file.abs_path)).await.ok();
        let hw_resolution = if use_gpu {
            let caps = self.capabilities.read().await;
            resolve_health_hw_decoder(&caps, &node_health_config)
        } else {
            None
        };
        let opts = HealthCheckRunOptions {
            policy: lib.effective_health_policy(),
            node_config: node_health_config,
            use_gpu,
            hw_resolution,
            duration_secs: file.duration_secs,
            ..Default::default()
        };
        let result = run_health_check_with_options(
            Path::new(&file.abs_path),
            opts,
            ptx,
            ltx,
            cancel_rx,
        )
        .await;

        let _ = prog_task.await;
        let _ = log_task.await;

        let mut auto_quarantine_reason: Option<String> = None;
        match result {
            Ok(outcome) => {
                if let Some(cmd) = outcome.commands.last() {
                    let _ = self
                        .db
                        .update_job_progress(
                            &job_id,
                            100.0,
                            0.0,
                            0.0,
                            Some(0.0),
                            "Health check passed",
                            Some(cmd.as_str()),
                        )
                        .await;
                }
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Healthy, None)
                    .await;
                let _ = self
                    .db
                    .finish_job(&job_id, JobStatus::Completed, None, None)
                    .await;
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status: JobStatus::Completed,
                    output_size_bytes: None,
                    error_summary: None,
                    from_automation: false,
                });
            }
            Err(err) => {
                let msg = err.to_string();
                let cancelled = is_health_check_cancelled(&err);
                let confirmed_corrupted = is_confirmed_health_corruption(&err);
                let status = if cancelled {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                };
                // Leave cancelled health checks unscanned (stopped) so they do not auto-restart;
                // classify storage/spawn/IO failures as Error rather than Corrupted so healthy
                // media is never auto-quarantined on transient outages.
                let health = if cancelled {
                    HealthStatus::Unscanned
                } else if confirmed_corrupted {
                    HealthStatus::Corrupted
                } else {
                    HealthStatus::Error
                };
                let _ = self
                    .db
                    .update_file_health(&file.id, health, Some(&msg))
                    .await;
                let _ = self.db.finish_job(&job_id, status, None, Some(&msg)).await;
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status,
                    output_size_bytes: None,
                    error_summary: Some(msg.clone()),
                    from_automation: false,
                });
                if confirmed_corrupted {
                    auto_quarantine_reason = Some(msg);
                }
            }
        }

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        let quarantine_lease = {
            let _state_guard = self.state_lock.lock().await;
            self.active_jobs.write().await.remove(&job_id);
            if auto_quarantine_reason.is_some() {
                self.try_reserve_busy_file_locked(&file.id, &lib.id).await
            } else {
                None
            }
        };
        if let (Some(reason), Some(lease)) = (auto_quarantine_reason, quarantine_lease) {
            self.maybe_auto_quarantine_with_lease(&file, checked_source, &reason, lease)
                .await;
        }
        self.notify_work();
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_transcode_job(
        &self,
        file: MediaFile,
        lib: Library,
        flow_snapshot: Option<FlowRecord>,
        sub_flows: HashMap<String, FlowRecord>,
        caps: NodeCapabilities,
        node_tags: Vec<String>,
        uses_gpu: bool,
        automation_item_id: Option<String>,
        resume_handoff: Option<FlowHandoffRecord>,
    ) -> Result<()> {
        let job_id = Uuid::new_v4().to_string();
        let report_path = self.report_path(&job_id);
        let slot = if uses_gpu { "gpu" } else { "cpu" }.to_string();

        let job = Job {
            id: job_id.clone(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::Transcode,
            engine: lib.transcode_profile.engine,
            node_id: EMBEDDED_NODE_ID.to_string(),
            worker_slot: slot,
            status: JobStatus::Running,
            priority: lib.priority,
            progress_pct: 0.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: if resume_handoff.is_some() {
                "Resuming handed-off flow".to_string()
            } else {
                "Preparing transcode".to_string()
            },
            input_size_bytes: file.size_bytes,
            output_size_bytes: None,
            command_preview: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            report_path: Some(report_path.to_string_lossy().to_string()),
            error_summary: None,
            quality_metrics: None,
        };

        self.db.insert_dispatched_job(&job, automation_item_id.as_deref()).await?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let handoff_id = resume_handoff.as_ref().map(|h| h.id.clone());
        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                step: controls::Step::default(),
                acknowledged: true,
                retiring: false,
                node_id: EMBEDDED_NODE_ID.to_string(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::Transcode,
                uses_gpu,
                finalizing: false,
                automation_item_id: automation_item_id.clone(),
                handoff_id,
                control: JobControl::Embedded { cancel_tx },
            },
        );
        let _ = self.events.send(LiveEvent::JobStarted { job });

        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.execute_transcode_job(
                job_id,
                file,
                lib,
                flow_snapshot,
                sub_flows,
                caps,
                node_tags,
                report_path,
                cancel_rx,
                automation_item_id,
                resume_handoff,
            )
            .await;
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_transcode_job(
        &self,
        job_id: String,
        file: MediaFile,
        lib: Library,
        flow_snapshot: Option<FlowRecord>,
        sub_flows: HashMap<String, FlowRecord>,
        caps: NodeCapabilities,
        node_tags: Vec<String>,
        report_path: PathBuf,
        cancel_rx: watch::Receiver<bool>,
        automation_item_id: Option<String>,
        resume_handoff: Option<FlowHandoffRecord>,
    ) {
        let profile = &lib.transcode_profile;
        let (ptx, mut prx) = mpsc::unbounded_channel::<helm_media::RunProgress>();
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();

        let db_p = self.db.clone();
        let ev_p = self.events.clone();
        let jid_p = job_id.clone();
        let fid_p = file.id.clone();
        let active = self.active_jobs.clone();
        let prog_task = tokio::spawn(async move {
            let mut last_db = Instant::now() - Duration::from_secs(5);
            while let Some(p) = prx.recv().await {
                if let Some(job) = active.write().await.get_mut(&jid_p) {
                    job.step.update(&p.step, p.written_bytes);
                }
                let _ = ev_p.send(LiveEvent::JobProgress {
                    job_id: jid_p.clone(),
                    file_id: fid_p.clone(),
                    progress_pct: p.progress_pct,
                    fps: p.fps,
                    speed: p.speed,
                    eta_secs: p.eta_secs,
                    current_step: p.step.clone(),
                });
                if last_db.elapsed() >= Duration::from_secs(1) {
                    let _ = db_p
                        .update_job_progress(
                            &jid_p,
                            p.progress_pct,
                            p.fps,
                            p.speed,
                            p.eta_secs,
                            &p.step,
                            None,
                        )
                        .await;
                    last_db = Instant::now();
                }
            }
        });

        let ev_l = self.events.clone();
        let jid_l = job_id.clone();
        let rpath = report_path.clone();
        let log_task = tokio::spawn(async move {
            let mut log_file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&rpath)
                .await
                .ok();
            while let Some(line) = lrx.recv().await {
                if let Some(f) = log_file.as_mut() {
                    let _ = f.write_all(format!("{line}\n").as_bytes()).await;
                }
                let _ = ev_l.send(LiveEvent::JobLog {
                    job_id: jid_l.clone(),
                    line,
                });
            }
        });

        let outcome = self
            .run_transcode_pipeline(
                &job_id,
                &file,
                &lib,
                flow_snapshot.as_ref(),
                &sub_flows,
                profile,
                &caps,
                &node_tags,
                automation_item_id.as_deref(),
                resume_handoff.as_ref(),
                ptx,
                ltx,
                cancel_rx,
            )
            .await;

        let _ = prog_task.await;
        let _ = log_task.await;

        match outcome {
            Ok((job_status, out_size, new_handoff_cache)) => {
                let handed_off = new_handoff_cache.is_some();
                let _ = self.db.finish_job(&job_id, job_status, out_size, None).await;
                if let Some(ref h) = resume_handoff {
                    let _ = self.db.finish_flow_handoff(&h.id, "completed").await;
                    // Delete superseded checkpoint cache file unless it is still referenced by
                    // the newly staged file or the next handoff checkpoint.
                    if let Some(ref old_cp) = h.working_cache_path {
                        let still_staged = self
                            .db
                            .get_file(&file.id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|f| f.staged_cache_path)
                            .as_deref()
                            == Some(old_cp.as_str());
                        let still_handed_off = new_handoff_cache
                            .as_ref()
                            .and_then(|opt| opt.as_deref())
                            == Some(old_cp.as_str());
                        if !still_staged && !still_handed_off {
                            let _ = fs::remove_file(old_cp).await;
                        }
                    }
                }
                if !handed_off {
                    if let Some(item_id) = automation_item_id.as_deref() {
                        let item_status = match self.db.get_file(&file.id).await.ok().flatten() {
                            Some(f) if f.status == FileStatus::Skipped => "skipped",
                            _ => "completed",
                        };
                        if let Err(e) = self
                            .db
                            .complete_automation_run_item(item_id, item_status, Some(&job_id), None)
                            .await
                        {
                            warn!(item_id, error = %e, "Failed to finalize automation run item");
                        }
                    }
                }
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status: job_status,
                    output_size_bytes: out_size,
                    error_summary: None,
                    from_automation: automation_item_id.is_some(),
                });
            }
            Err(err) => {
                let msg = err.to_string();
                let cancelled = msg.contains("cancelled");
                let status = if cancelled {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                };
                // Leave cancelled transcodes in Hold so they stay stopped until explicitly requeued
                let fstatus = if cancelled {
                    FileStatus::Hold
                } else {
                    FileStatus::Error
                };
                error!(job_id = %job_id, file = %file.file_name, error = %msg, "Transcode job failed");
                let _ = self.db.update_file_status(&file.id, fstatus, Some(&msg)).await;
                let _ = self.db.finish_job(&job_id, status, None, Some(&msg)).await;
                if let Some(ref h) = resume_handoff {
                    let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                    if let Some(ref cp) = h.working_cache_path {
                        let _ = fs::remove_file(cp).await;
                    }
                }
                if let Some(item_id) = automation_item_id.as_deref() {
                    let item_status = if cancelled { "cancelled" } else { "failed" };
                    if let Err(e) = self
                        .db
                        .complete_automation_run_item(item_id, item_status, Some(&job_id), Some(&msg))
                        .await
                    {
                        warn!(item_id, error = %e, "Failed to finalize failed automation run item");
                    }
                }
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status,
                    output_size_bytes: None,
                    error_summary: Some(msg),
                    from_automation: automation_item_id.is_some(),
                });
            }
        }

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id,
            library_id: lib.id,
        });
        self.active_jobs.write().await.remove(&job_id);
        self.notify_work();
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_transcode_pipeline(
        &self,
        job_id: &str,
        file: &MediaFile,
        lib: &Library,
        flow_snapshot: Option<&FlowRecord>,
        sub_flows: &HashMap<String, FlowRecord>,
        profile: &TranscodeProfile,
        caps: &NodeCapabilities,
        node_tags: &[String],
        automation_item_id: Option<&str>,
        resume_handoff: Option<&FlowHandoffRecord>,
        ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
        ltx: mpsc::UnboundedSender<String>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(JobStatus, Option<i64>, Option<Option<String>>)> {
        // Snapshot the source file's current size & mtime before encoding begins, and on resumed
        // handoffs verify the original source has not changed since leg 1 began.
        let (cur_source_size, cur_source_mtime_ms) =
            snapshot_source_identity(Path::new(&file.abs_path))
                .await
                .map_err(|e| anyhow!("Source file unreadable before encode: {e}"))?;
        let (source_size, source_mtime_ms) = match resume_handoff
            .and_then(|h| h.source_size_bytes.zip(h.source_mtime_ms))
        {
            Some((orig_sz, orig_mt)) => {
                if cur_source_size != orig_sz || cur_source_mtime_ms != orig_mt {
                    return Err(anyhow!(
                        "Source media changed on disk while handoff waited (was {} bytes @ {}, now {} bytes @ {}); aborting stale checkpoint",
                        orig_sz,
                        orig_mt,
                        cur_source_size,
                        cur_source_mtime_ms
                    ));
                }
                (orig_sz, orig_mt)
            }
            None => (cur_source_size, cur_source_mtime_ms),
        };

        // If this job carries a Flow snapshot (either library-assigned or automation-dispatched),
        // execute the EXACT Flow snapshot inspected when choosing this worker's GPU/CPU slot.
        if let Some(flow) = flow_snapshot {
            let _ = ltx.send(format!(
                "[helm] Executing Flow '{}' (v{}) on {}",
                flow.name, flow.version, file.file_name
            ));

            let installed_plugins = self.db.list_plugins().await.unwrap_or_default();
            let global_variables = self.db.get_global_variables().await.unwrap_or_default();
            let initial_working_file = resume_handoff.and_then(|h| {
                h.working_cache_path.as_ref().map(|p| {
                    (
                        PathBuf::from(p),
                        h.working_target_container
                            .clone()
                            .unwrap_or_else(|| file.extension.clone()),
                        h.working_is_modified,
                    )
                })
            });
            let script_launched = Arc::new(AtomicBool::new(false));
            let runtime_ctx = FlowRuntimeContext {
                script_launched: Some(script_launched.clone()),
                plugins_dir: Some(self.data_dir.join("plugins")),
                plugins: installed_plugins
                    .into_iter()
                    .filter(|p| p.enabled)
                    .map(|p| (p.slug.clone(), p))
                    .collect(),
                sub_flows: sub_flows.clone(),
                global_variables,
                node_tags: node_tags.to_vec(),
                is_embedded: true,
                resume_from_node_id: resume_handoff.map(|h| h.resume_node_id.clone()),
                initial_working_file,
                initial_flow_variables: resume_handoff
                    .map(|h| h.flow_variables.clone())
                    .unwrap_or_default(),
                initial_quality_metrics: resume_handoff.and_then(|h| h.quality_metrics.clone()),
                initial_error_message: resume_handoff.and_then(|h| h.error_message.clone()),
                allow_in_place_source_edits: !lib.staging_mode
                    && lib
                        .output_dir
                        .as_deref()
                        .map(|s| s.trim().is_empty())
                        .unwrap_or(true),
                expected_source_identity: Some((source_size, source_mtime_ms)),
            };

            let outcome = execute_flow_with_context(
                job_id,
                &flow.graph,
                file,
                lib,
                source_size,
                caps,
                &runtime_ctx,
                ptx,
                ltx.clone(),
                cancel_rx,
            )
            .await;
            if script_launched.load(Ordering::Relaxed) {
                if let Err(error) = self.db.record_script_launch(job_id).await {
                    warn!(job_id, %error, "Could not record script activity");
                }
            }

            return match outcome? {
                FlowExecutionOutcome::Skip {
                    reason,
                    quality_metrics,
                    in_place_mutation,
                    post_webhooks,
                    post_integrations,
                } => {
                    if let Some(qm) = quality_metrics.as_ref() {
                        let _ = self.db.set_job_quality_metrics(job_id, qm).await;
                    }
                    let out_size = if let Some(mut_info) = in_place_mutation.as_ref() {
                        self.reconcile_in_place_mutation(file, mut_info, job_id, source_size, &ltx)
                            .await;
                        mut_info.size_bytes
                    } else {
                        source_size
                    };
                    let _ = ltx.send(format!("[helm] Flow skipped file: {reason}"));
                    self.db
                        .update_file_status(&file.id, FileStatus::Skipped, None)
                        .await?;
                    fire_webhooks(&post_webhooks, &ltx, file, "skipped", source_size, Some(out_size)).await;
                    self.fire_integrations(&post_integrations, &ltx, file, "skipped", source_size, Some(out_size))
                        .await;
                    Ok((JobStatus::Completed, Some(out_size), None))
                }
                FlowExecutionOutcome::Handoff {
                    resume_node_id,
                    required_tags,
                    require_embedded,
                    cache_file,
                    target_container,
                    working_is_modified,
                    flow_variables,
                    quality_metrics,
                    error_message,
                    post_webhooks,
                    post_integrations,
                } => {
                    let cache_path_str = cache_file.as_ref().map(|p| p.to_string_lossy().into_owned());
                    let allowed_nodes = if let Some(h) = resume_handoff {
                        h.allowed_node_ids.clone()
                    } else if let Some(aid) = automation_item_id {
                        self.db
                            .get_automation_item_allowed_nodes(aid)
                            .await
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let flow_snap_json = serde_json::to_string(flow).ok();
                    let subs_snap_json = serde_json::to_string(sub_flows).ok();
                    self.db
                        .create_flow_handoff(
                            &file.id,
                            &lib.id,
                            &flow.id,
                            &resume_node_id,
                            required_tags.clone(),
                            require_embedded,
                            cache_path_str.as_deref(),
                            Some(&target_container),
                            working_is_modified,
                            &flow_variables,
                            automation_item_id,
                            Some(source_size),
                            Some(source_mtime_ms),
                            flow_snap_json.as_deref(),
                            subs_snap_json.as_deref(),
                            &allowed_nodes,
                            quality_metrics.as_ref(),
                            error_message.as_deref(),
                        )
                        .await?;
                    // Leave file queued (excluded from fresh claims while handoff is active)
                    let _ = self
                        .db
                        .update_file_status(&file.id, FileStatus::Queued, None)
                        .await;
                    let _ = ltx.send(format!(
                        "[helm] Flow handed off at node '{resume_node_id}' waiting for tags [{}]{}",
                        required_tags.join(", "),
                        if require_embedded { " + embedded" } else { "" }
                    ));
                    fire_webhooks(&post_webhooks, &ltx, file, "handoff", source_size, None).await;
                    self.fire_integrations(&post_integrations, &ltx, file, "handoff", source_size, None)
                        .await;
                    Ok((JobStatus::Completed, None, Some(cache_path_str)))
                }
                FlowExecutionOutcome::Fail {
                    message,
                    quality_metrics,
                    in_place_mutation,
                    post_webhooks,
                    post_integrations,
                } => {
                    if let Some(qm) = quality_metrics.as_ref() {
                        let _ = self.db.set_job_quality_metrics(job_id, qm).await;
                    }
                    if let Some(mut_info) = in_place_mutation.as_ref() {
                        self.reconcile_in_place_mutation(file, mut_info, job_id, source_size, &ltx)
                            .await;
                    }
                    fire_webhooks(&post_webhooks, &ltx, file, "failed", source_size, None).await;
                    self.fire_integrations(&post_integrations, &ltx, file, "failed", source_size, None)
                        .await;
                    Err(anyhow!(message))
                }
                FlowExecutionOutcome::Stage {
                    subtitles,
                    cache_file,
                    size_bytes,
                    last_command,
                    quality_metrics,
                    post_webhooks,
                    post_integrations,
                    ..
                } => {
                    if let Some(cmd) = last_command.as_deref() {
                        let _ = self
                            .db
                            .update_job_progress(job_id, 100.0, 0.0, 0.0, Some(0.0), "Staged", Some(cmd))
                            .await;
                    }
                    if let Some(qm) = quality_metrics.as_ref() {
                        let _ = self.db.set_job_quality_metrics(job_id, qm).await;
                    }
                    if self.db.get_file(&file.id).await?.is_none()
                        || self.db.get_library(&lib.id).await?.is_none()
                    {
                        let _ = fs::remove_file(&cache_file).await;
                        return Err(anyhow!(
                            "File or library record was removed while flow was running; discarding output"
                        ));
                    }
                    self.stage_cache_output(
                        &file.id,
                        Some(job_id),
                        &cache_file,
                        size_bytes,
                        source_size,
                        source_mtime_ms,
                        subtitles,
                    )
                    .await?;
                    if quality_metrics.is_some() {
                        let _ = self
                            .db
                            .set_file_staged_quality_metrics(&file.id, quality_metrics.as_ref())
                            .await;
                    }
                    fire_webhooks(&post_webhooks, &ltx, file, "staged", source_size, Some(size_bytes)).await;
                    self.fire_integrations(
                        &post_integrations,
                        &ltx,
                        file,
                        "staged",
                        source_size,
                        Some(size_bytes),
                    )
                    .await;
                    Ok((JobStatus::Staged, Some(size_bytes), None))
                }
                FlowExecutionOutcome::Replace {
                    subtitles,
                    cache_file,
                    target_container,
                    size_bytes,
                    probe,
                    last_command,
                    quality_metrics,
                    post_webhooks,
                    post_integrations,
                } => {
                    if let Some(cmd) = last_command.as_deref() {
                        let _ = self
                            .db
                            .update_job_progress(job_id, 100.0, 0.0, 0.0, Some(0.0), "Committing", Some(cmd))
                            .await;
                    }
                    if let Some(qm) = quality_metrics.as_ref() {
                        let _ = self.db.set_job_quality_metrics(job_id, qm).await;
                    }
                    if self.db.get_file(&file.id).await?.is_none()
                        || self.db.get_library(&lib.id).await?.is_none()
                    {
                        let _ = fs::remove_file(&cache_file).await;
                        return Err(anyhow!(
                            "File or library record was removed while flow was running; discarding output"
                        ));
                    }
                    if let Err(err) = self
                        .commit_cache_file(
                            file,
                            Some(job_id),
                            lib,
                            &cache_file,
                            &target_container,
                            size_bytes,
                            &probe,
                            source_size,
                            source_mtime_ms,
                            None,
                            subtitles,
                        )
                        .await
                    {
                        let _ = fs::remove_file(&cache_file).await;
                        return Err(err);
                    }
                    let _ = ltx.send("[helm] Flow safely committed output file".to_string());
                    fire_webhooks(&post_webhooks, &ltx, file, "completed", source_size, Some(size_bytes)).await;
                    self.fire_integrations(
                        &post_integrations,
                        &ltx,
                        file,
                        "completed",
                        source_size,
                        Some(size_bytes),
                    )
                    .await;
                    Ok((JobStatus::Completed, Some(size_bytes), None))
                }
                FlowExecutionOutcome::InPlaceUpdated {
                    size_bytes,
                    mtime_ms,
                    probe,
                    last_command,
                    post_webhooks,
                    post_integrations,
                } => {
                    if let Some(cmd) = last_command.as_deref() {
                        let _ = self
                            .db
                            .update_job_progress(job_id, 100.0, 0.0, 0.0, Some(0.0), "Updated in place", Some(cmd))
                            .await;
                    }
                    if self.db.get_file(&file.id).await?.is_none()
                        || self.db.get_library(&lib.id).await?.is_none()
                    {
                        return Err(anyhow!(
                            "File or library record was removed while flow was running"
                        ));
                    }
                    let orig_path = Path::new(&file.abs_path);
                    let (final_size, final_mtime, final_probe) = match snapshot_source_identity(orig_path).await {
                        Ok((curr_size, curr_mtime)) if curr_size == size_bytes && curr_mtime == mtime_ms => {
                            (size_bytes, mtime_ms, probe)
                        }
                        Ok((curr_size, curr_mtime)) => {
                            // File changed after flow probe; re-probe once and verify stable identity
                            // so stale metadata is never blessed as current.
                            let fresh = probe_file(orig_path).await?;
                            let (after_size, after_mtime) = snapshot_source_identity(orig_path).await?;
                            if after_size != curr_size || after_mtime != curr_mtime {
                                return Err(anyhow!(
                                    "Source file changed concurrently while committing in-place metadata; refusing to store stale metadata"
                                ));
                            }
                            (after_size, after_mtime, fresh)
                        }
                        Err(err) => {
                            return Err(anyhow!(
                                "Source file {} is no longer accessible after in-place edit: {err}",
                                orig_path.display()
                            ));
                        }
                    };
                    self.db
                        .mark_file_replaced(
                            &file.id,
                            &file.abs_path,
                            &file.relative_path,
                            &file.file_name,
                            &file.extension,
                            final_size,
                            final_mtime,
                            fs::metadata(orig_path).await.ok().and_then(|m| source_birth_ms(&m)),
                            final_probe.container.as_deref(),
                            final_probe.video_codec.as_deref(),
                            final_probe.video_width,
                            final_probe.video_height,
                            final_probe.video_bit_depth,
                            final_probe.hdr_format.as_deref(),
                            &final_probe.audio_codecs,
                            &final_probe.subtitle_codecs,
                            final_probe.duration_secs,
                            final_probe.bitrate_bps,
                            Some(&final_probe.raw_json),
                            (final_size == size_bytes && final_mtime == mtime_ms).then_some(
                                helm_db::Publication {
                                    kind: PublicationKind::Edit,
                                    job_id: Some(job_id),
                                    removed_bytes: source_size,
                                    written_bytes: final_size,
                                },
                            ),
                        )
                        .await?;
                    let _ = ltx.send(
                        "[helm] Flow updated MKV headers/tags in place (zero remux) and refreshed metadata".to_string(),
                    );
                    fire_webhooks(&post_webhooks, &ltx, file, "completed", source_size, Some(final_size)).await;
                    self.fire_integrations(
                        &post_integrations,
                        &ltx,
                        file,
                        "completed",
                        source_size,
                        Some(final_size),
                    )
                    .await;
                    Ok((JobStatus::Completed, Some(final_size), None))
                }
            };
        }

        // Basic / Quick transcode profile path
        let cache_dir = PathBuf::from(&lib.cache_dir);
        let prepared = crate::basic_exec::prepare_basic_run(
            job_id,
            file,
            Path::new(&file.abs_path),
            &cache_dir,
            profile,
            caps,
        )
        .await?;
        let run_plan = match prepared {
            crate::basic_exec::PreparedBasicRun::Skip { reason } => {
                let _ = ltx.send(format!("[helm] Skipping {} — {reason}", file.file_name));
                self.db
                    .update_file_status(&file.id, FileStatus::Skipped, None)
                    .await?;
                return Ok((JobStatus::Completed, Some(file.size_bytes), None));
            }
            crate::basic_exec::PreparedBasicRun::Run(plan) => plan,
        };
        let cache_output = run_plan.cache_output.clone();
        self.db
            .update_job_progress(
                job_id,
                0.0,
                0.0,
                0.0,
                None,
                "Starting transcode",
                Some(&run_plan.built.preview),
            )
            .await?;

        let run_res = run_transcode(
            &run_plan.built,
            run_plan.engine,
            file.duration_secs,
            ptx,
            ltx.clone(),
            cancel_rx,
        )
        .await;

        if let Err(err) = run_res {
            self.cleanup_failed_output(&cache_output).await;
            return Err(err);
        }

        let _ = ltx.send("[helm] Verifying encoded output with ffprobe...".to_string());
        let verified = match crate::basic_exec::verify_basic_run(&run_plan, source_size).await {
            Ok(v) => v,
            Err(err) => {
                self.cleanup_failed_output(&cache_output).await;
                return Err(err);
            }
        };

        // Ensure the file & library still exist before committing or staging
        if self.db.get_file(&file.id).await?.is_none()
            || self.db.get_library(&lib.id).await?.is_none()
        {
            self.cleanup_failed_output(&cache_output).await;
            return Err(anyhow!(
                "File or library record was removed while job was running; discarding output"
            ));
        }

        let _ = ltx.send(format!(
            "[helm] Verified output: {} bytes (was {} bytes), codec={:?}",
            verified.size_bytes, source_size, verified.probe.video_codec
        ));

        if lib.staging_mode {
            let _ = ltx.send(format!(
                "[helm] Staging mode enabled — holding output at {} for approval",
                cache_output.display()
            ));
            self.stage_cache_output(
                &file.id,
                Some(job_id),
                &cache_output,
                verified.size_bytes,
                source_size,
                source_mtime_ms,
                Default::default(),
            )
            .await?;
            return Ok((JobStatus::Staged, Some(verified.size_bytes), None));
        }

        if let Err(err) = self
            .commit_cache_file(
                file,
                Some(job_id),
                lib,
                &cache_output,
                &run_plan.target_container,
                verified.size_bytes,
                &verified.probe,
                source_size,
                source_mtime_ms,
                None,
                Default::default(),
            )
            .await
        {
            self.cleanup_failed_output(&cache_output).await;
            return Err(err);
        }

        let _ = ltx.send("[helm] Safely committed output file".to_string());
        Ok((JobStatus::Completed, Some(verified.size_bytes), None))
    }

    /// Compute visible waiting reasons for libraries and mid-flow handoffs whose tag or GPU-health
    /// routing requirements cannot be satisfied by any currently online eligible worker node.
    pub async fn compute_waiting_reasons(&self) -> Result<Vec<RoutingWaitingReason>> {
        let libraries = self.db.list_libraries().await?;
        let (slot, _) = current_schedule_slot_and_tz();
        let nodes: Vec<_> = self.db.list_nodes().await?.into_iter().filter_map(|mut node| {
            node.worker_limits.apply_hour(&node.schedule, slot).then_some(node)
        }).collect();
        let queued_by_lib = self.db.queued_counts_by_library().await?;
        let handoffs = self.db.list_waiting_flow_handoffs(100).await?;
        let embedded_caps = self.capabilities.read().await.clone();
        let connected_remote: HashSet<String> = {
            let guard = self.remote_nodes.read().await;
            guard.keys().cloned().collect()
        };

        let eligible_nodes: Vec<(&NodeRecord, NodeCapabilities)> = nodes
            .iter()
            .filter(|n| {
                !n.paused
                    && n.status == "online"
                    && (n.is_embedded || connected_remote.contains(&n.id))
            })
            .map(|n| {
                let caps = if n.is_embedded {
                    embedded_caps.clone()
                } else {
                    n.capabilities.clone()
                };
                (n, caps)
            })
            .collect();

        let mut reasons: Vec<RoutingWaitingReason> = Vec::new();

        for lib in &libraries {
            if lib.paused || !is_within_schedule(&lib.schedule) {
                continue;
            }
            let (q_transcode, q_health) = queued_by_lib.get(&lib.id).copied().unwrap_or((0, 0));
            let total_q = q_transcode + q_health;
            if total_q == 0 {
                continue;
            }

            let matching_nodes: Vec<&(&NodeRecord, NodeCapabilities)> = eligible_nodes
                .iter()
                .filter(|(n, _)| {
                    controls::accepts_library(n, &lib.id)
                        && node_matches_required_tags(&n.tags, &lib.required_node_tags)
                })
                .collect();

            if !lib.required_node_tags.is_empty() && matching_nodes.is_empty() {
                reasons.push(RoutingWaitingReason {
                    kind: "library_tags".to_string(),
                    scope_id: lib.id.clone(),
                    scope_name: lib.name.clone(),
                    required_tags: lib.required_node_tags.clone(),
                    queued_count: total_q,
                    reason: format!(
                        "Waiting for an online worker node matching tags [{}]",
                        lib.required_node_tags.join(", ")
                    ),
                });
                continue;
            }

            let policy = lib.effective_health_policy();
            if q_health > 0 && policy.enabled {
                let has_gpu_health = policy.thorough_enabled
                    && policy.allow_gpu_workers
                    && matching_nodes.iter().any(|(n, caps)| {
                        node_has_required_health_tools(&policy, caps)
                            && n.worker_limits.health_check_gpu > 0
                            && n.worker_limits.gpu_dispatch_allowed(&n.metrics)
                            && resolve_health_hw_decoder(caps, &n.health_check_config).is_some()
                    });
                let has_cpu_health = policy.allow_cpu_workers
                    && matching_nodes.iter().any(|(n, caps)| {
                        node_has_required_health_tools(&policy, caps)
                            && n.worker_limits.health_check > 0
                    });
                if !has_gpu_health && !has_cpu_health {
                    if policy.thorough_enabled
                        && policy.allow_gpu_workers
                        && !policy.allow_cpu_workers
                    {
                        reasons.push(RoutingWaitingReason {
                            kind: "gpu_health".to_string(),
                            scope_id: lib.id.clone(),
                            scope_name: lib.name.clone(),
                            required_tags: lib.required_node_tags.clone(),
                            queued_count: q_health,
                            reason: "Thorough GPU health checks enabled, but no eligible online node has GPU Health slots > 0 with verified hardware decode (or free VRAM threshold is unmet)".to_string(),
                        });
                    } else if !matching_nodes
                        .iter()
                        .any(|(_, caps)| node_has_required_health_tools(&policy, caps))
                    {
                        let missing = if policy.quick_enabled
                            && policy.quick_engine == QuickHealthEngine::Handbrake
                        {
                            "HandBrakeCLI (and FFmpeg/ffprobe if thorough checks are also enabled)"
                        } else {
                            "FFmpeg/ffprobe"
                        };
                        reasons.push(RoutingWaitingReason {
                            kind: "health_tools".to_string(),
                            scope_id: lib.id.clone(),
                            scope_name: lib.name.clone(),
                            required_tags: lib.required_node_tags.clone(),
                            queued_count: q_health,
                            reason: format!(
                                "Health checks waiting for an eligible online node with {missing}"
                            ),
                        });
                    } else {
                        reasons.push(RoutingWaitingReason {
                            kind: "health_slots".to_string(),
                            scope_id: lib.id.clone(),
                            scope_name: lib.name.clone(),
                            required_tags: lib.required_node_tags.clone(),
                            queued_count: q_health,
                            reason: "Health checks waiting for an eligible online node with open CPU or GPU Health slots".to_string(),
                        });
                    }
                }
            }
        }

        for h in &handoffs {
            let has_node = eligible_nodes.iter().any(|(n, caps)| {
                (!h.require_embedded || n.is_embedded)
                    && node_matches_required_tags(&n.tags, &h.required_tags)
                    && (!h.working_is_modified || caps.ffprobe_version.is_some())
            });
            if !has_node {
                let file_name = self
                    .db
                    .get_file(&h.file_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|f| f.file_name)
                    .unwrap_or_else(|| h.file_id.clone());
                let mut req_desc = Vec::new();
                if !h.required_tags.is_empty() {
                    req_desc.push(format!("tags [{}]", h.required_tags.join(", ")));
                }
                if h.require_embedded {
                    req_desc.push("embedded server node".to_string());
                }
                if h.working_is_modified {
                    req_desc.push("ffprobe".to_string());
                }
                reasons.push(RoutingWaitingReason {
                    kind: "handoff".to_string(),
                    scope_id: h.id.clone(),
                    scope_name: file_name,
                    required_tags: h.required_tags.clone(),
                    queued_count: 1,
                    reason: format!(
                        "Mid-flow handoff waiting for an online worker with {}",
                        req_desc.join(" + ")
                    ),
                });
            }
        }

        Ok(reasons)
    }

    async fn cleanup_failed_output(&self, path: &Path) {
        if matches!(self.db.get_setting("keep_failed_outputs").await, Ok(Some(value)) if value == true) {
            warn!(path = %path.display(), "Retaining failed cache output for diagnostics");
            return;
        }
        let _ = fs::remove_file(path).await;
    }

    pub async fn apply_staging_verdict(&self, file_id: &str, approve: bool) -> Result<MediaFile> {
        self.review_staged(file_id, approve.into(), None).await
    }

    pub async fn review_staged(
        &self,
        file_id: &str,
        decision: StagingDecision,
        expected_staged_at: Option<&str>,
    ) -> Result<MediaFile> {
        let lease = self.acquire_file_lease(file_id).await?;
        // Once a decision starts, retain its lease through disk and DB updates even if
        // the requesting client disconnects. Later batch items have not started yet.
        let manager = self.clone();
        let id = file_id.to_owned();
        let expected = expected_staged_at.map(str::to_owned);
        tokio::spawn(async move {
            let result = manager
                .apply_staging_verdict_with_lease(&id, decision, expected.as_deref())
                .await;
            drop(lease);
            manager.notify_work();
            result
        })
        .await?
    }

    async fn apply_staging_verdict_with_lease(
        &self,
        file_id: &str,
        decision: StagingDecision,
        expected_staged_at: Option<&str>,
    ) -> Result<MediaFile> {
        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| anyhow!("File not found"))?;
        if file.status != FileStatus::Staged || file.quarantined_path.is_some() {
            return Err(anyhow!("File is not currently staged for approval"));
        }
        if expected_staged_at.is_some() && file.staged_at.as_deref() != expected_staged_at {
            return Err(anyhow!(
                "Staged output changed. Review the new output before deciding."
            ));
        }
        let lib = self
            .db
            .get_library(&file.library_id)
            .await?
            .ok_or_else(|| anyhow!("Library not found"))?;

        let cache_str = file
            .staged_cache_path
            .as_deref()
            .ok_or_else(|| anyhow!("File has no staged output in cache"))?;
        let cache_path = PathBuf::from(cache_str);

        if decision == StagingDecision::Reviewed {
            self.db.mark_staged_reviewed(file_id, file.staged_at.as_deref()
                .ok_or_else(|| anyhow!("Missing staged output timestamp"))?).await?;
            let _ = self.events.send(LiveEvent::FileUpdated {
                file_id: file.id.clone(), library_id: file.library_id.clone(),
            });
            return self.db.get_file(file_id).await?.ok_or_else(|| anyhow!("File disappeared"));
        }

        if decision != StagingDecision::Approve {
            let (status, error) = match decision {
                StagingDecision::Requeue => (FileStatus::Queued, None),
                StagingDecision::Fail => (
                    FileStatus::Error,
                    Some("Staged output marked failed during review"),
                ),
                _ => (FileStatus::Skipped, None),
            };
            let cleared_cache = remove_file_if_exists(&cache_path).await;
            // A new encode would overwrite our only reference to a pending cleanup.
            if decision == StagingDecision::Requeue && !cleared_cache {
                return Err(anyhow!("Could not discard the cache file. Fix access and retry."));
            }
            self.db
                .clear_file_staged(&file.id, status, error, cleared_cache)
                .await?;
            let _ = self.events.send(LiveEvent::FileUpdated {
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
            });
            return self
                .db
                .get_file(&file.id)
                .await?
                .ok_or_else(|| anyhow!("File record disappeared after staging rejection"));
        }

        if file.intake.is_some() {
            return Err(anyhow!(
                "Source is awaiting intake. Check the source before approving."
            ));
        }

        // Only the read-only preflight is cancellable. Never interrupt a commit.
        let subtitles: helm_media::subtitles::PendingSubtitles = self.db
            .get_file_staged_subtitles(&file.id).await?
            .map(|payload| serde_json::from_str(&payload)).transpose()?.unwrap_or_default();
        let expected_sha256 = self.db.get_file_staged_output_sha256(&file.id).await?;
        let (identity, probe, check) = staged_identity::verify_staged_output_for_approval(
            &cache_path,
            file.staged_size_bytes,
            expected_sha256.as_deref(),
        )
        .await?;
        let expected_size = file.staged_source_size_bytes.unwrap_or(file.size_bytes);
        let expected_mtime = file.staged_source_mtime_ms.unwrap_or(file.mtime_ms);
        let staged_container = cache_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| lib.transcode_profile.target_container.clone());

        self.commit_cache_file(
            &file,
            None,
            &lib,
            &cache_path,
            &staged_container,
            identity.size_bytes,
            &probe,
            expected_size,
            expected_mtime,
            Some(check),
            subtitles,
        )
        .await?;

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        self.db.get_file(&file.id).await?.ok_or_else(|| anyhow!("Staged file disappeared"))
    }

    /// Sweep all libraries with `staging_auto_expire_hours > 0` and apply each library's
    /// configured `staging_expire_action` (`Reject` or `Approve`) to expired staged outputs.
    pub async fn process_expired_staged_files(&self) -> Result<usize> {
        let libraries = self.db.list_libraries().await?;
        let mut processed = 0usize;

        for lib in libraries {
            if lib.staging_auto_expire_hours == 0 {
                continue;
            }
            let cutoff = (Utc::now()
                - ChronoDuration::hours(lib.staging_auto_expire_hours as i64))
            .to_rfc3339();
            let expired = self.db.list_expired_staged_files(&lib.id, &cutoff).await?;
            if expired.is_empty() {
                continue;
            }
            let approve = lib.staging_expire_action == StagingExpireAction::Approve;
            for file in expired {
                // Never act on a new staged output or a changed policy from a stale sweep.
                let Ok(_lease) = self.acquire_file_lease(&file.id).await else { continue };
                let Some(current) = self.db.get_file(&file.id).await? else { continue };
                if current.status != FileStatus::Staged || current.quarantined_path.is_some()
                    || current.staged_at != file.staged_at
                    || current.staged_cache_path != file.staged_cache_path
                    || current.library_id != lib.id
                {
                    continue;
                }
                let Some(policy) = self.db.get_library(&lib.id).await? else { break };
                if policy.staging_auto_expire_hours != lib.staging_auto_expire_hours
                    || policy.staging_expire_action != lib.staging_expire_action
                {
                    break;
                }
                match self
                    .apply_staging_verdict_with_lease(&file.id, approve.into(), None)
                    .await
                {
                    Ok(_) => {
                        info!(
                            file_id = %file.id,
                            file = %file.file_name,
                            library = %lib.name,
                            action = lib.staging_expire_action.as_str(),
                            hours = lib.staging_auto_expire_hours,
                            "Auto-expired staged output"
                        );
                        processed += 1;
                    }
                    Err(err) => {
                        warn!(
                            file_id = %file.id,
                            file = %file.file_name,
                            library = %lib.name,
                            action = lib.staging_expire_action.as_str(),
                            error = %err,
                            "Staged auto-expiry failed"
                        );
                        // If auto-approve failed (e.g. source changed on disk or cache missing),
                        // clean up the stale cache file and transition to Error so we do not
                        // loop indefinitely every minute or leak cache disk space.
                        if approve {
                            let cleared = match current.staged_cache_path.as_deref() {
                                Some(cp) => remove_file_if_exists(Path::new(cp)).await,
                                None => true,
                            };
                            let msg = format!(
                                "Staged auto-approve after {}h failed: {err}",
                                lib.staging_auto_expire_hours
                            );
                            self.db.clear_file_staged(
                                &file.id, FileStatus::Error, Some(&msg), cleared,
                            ).await?;
                            let _ = self.events.send(LiveEvent::FileUpdated {
                                file_id: file.id.clone(),
                                library_id: lib.id.clone(),
                            });
                            processed += 1;
                        }
                    }
                }
            }
        }
        Ok(processed)
    }

    /// Retry deleting any staged cache files left behind after a previous unlink failure
    /// (e.g. transient permission or busy-handle errors during reject, auto-expiry, or quarantine).
    pub async fn cleanup_orphan_staged_cache_files(&self) -> Result<usize> {
        let orphans = self.db.list_orphan_staged_cache_files().await?;
        let mut cleaned = 0usize;
        for (file_id, cache_path) in orphans {
            let Ok(_lease) = self.acquire_file_lease(&file_id).await else { continue };
            let Some(current) = self.db.get_file(&file_id).await? else { continue };
            if current.status != FileStatus::Staged
                && current.staged_cache_path.as_deref() == Some(cache_path.as_str())
                && remove_file_if_exists(Path::new(&cache_path)).await
            {
                self.db.clear_orphan_staged_cache_path(&file_id).await?;
                cleaned += 1;
            }
        }
        Ok(cleaned)
    }

    async fn try_reserve_busy_file_locked(
        &self,
        file_id: &str,
        library_id: &str,
    ) -> Option<FileLeaseGuard> {
        if self.is_file_active(file_id).await {
            return None;
        }
        let f = self.db.get_file(file_id).await.ok()??;
        if f.status == FileStatus::Processing || f.quarantined_path.is_some() {
            return None;
        }
        let mut busy = self.busy_files.lock().ok()?;
        if busy.contains_key(file_id) {
            return None;
        }
        busy.insert(file_id.to_string(), library_id.to_string());
        Some(FileLeaseGuard {
            file_id: file_id.to_string(),
            busy_files: self.busy_files.clone(),
        })
    }

    async fn maybe_auto_quarantine_with_lease(
        &self,
        file: &MediaFile,
        checked_source: Option<(i64, i64)>,
        reason: &str,
        _lease: FileLeaseGuard,
    ) {
        let file_id = &file.id;
        let Ok(Some(lib)) = self.db.get_library(&file.library_id).await else {
            return;
        };
        if !lib.auto_quarantine_corrupted {
            return;
        }
        if lib
            .quarantine_dir
            .as_deref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
        {
            return;
        }
        if checked_source.is_none()
            || snapshot_source_identity(Path::new(&file.abs_path)).await.ok() != checked_source
        {
            warn!(%file_id, "Source changed during health check, skipping quarantine");
            return;
        }
        match self.quarantine_file_with_lease(file_id, Some(reason)).await {
            Ok(updated) => {
                info!(
                    file_id = %updated.id,
                    file = %updated.file_name,
                    quarantined_path = ?updated.quarantined_path,
                    "Auto-quarantined corrupted media file"
                );
            }
            Err(err) => {
                warn!(
                    file_id = %file_id,
                    error = %err,
                    "Auto-quarantine of corrupted file failed; leaving file marked Corrupted"
                );
            }
        }
    }

    pub async fn move_library_file(
        &self,
        file_id: &str,
        expected_updated_at: &str,
        relative: &Path,
    ) -> Result<MediaFile, WorkerOpError> {
        let lease = self.acquire_file_lease(file_id).await?;
        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("File not found".into()))?;
        if file.updated_at != expected_updated_at
            || file.intake.is_some()
            || file.status == FileStatus::Staged
            || file.quarantined_path.is_some()
            || file.staged_cache_path.is_some()
        {
            return Err(WorkerOpError::Conflict(
                "File changed or is reserved".into(),
            ));
        }
        if relative.components().any(|c| {
            !matches!(c, std::path::Component::Normal(_))
                || c.as_os_str().to_string_lossy().starts_with('.')
        }) || relative.extension().is_none()
            || relative.extension() != Path::new(&file.abs_path).extension()
        {
            return Err(WorkerOpError::BadRequest(
                "Choose a relative path with the original extension".into(),
            ));
        }
        let libraries = self.db.list_libraries().await?;
        let lib = libraries
            .iter()
            .find(|l| l.id == file.library_id)
            .ok_or_else(|| WorkerOpError::NotFound("Library not found".into()))?;
        let source = Path::new(&file.abs_path);
        let root = lib
            .source_paths
            .iter()
            .map(Path::new)
            .find(|p| p.join(&file.relative_path) == source)
            .ok_or_else(|| WorkerOpError::BadRequest("Rescan to confirm this source root".into()))?;
        let dest = root.join(relative);
        if dest == source
            || lib.exclude_patterns.iter().any(|p| {
                !p.trim().is_empty()
                    && dest
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&p.trim().to_lowercase())
            })
        {
            return Err(WorkerOpError::BadRequest(
                "Destination unchanged or excluded".into(),
            ));
        }
        let canonical = fs::canonicalize(root).await.map_err(anyhow::Error::from)?;
        if canonical != root {
            return Err(WorkerOpError::BadRequest(
                "Moves require a canonical absolute source root".into(),
            ));
        }
        let mut excluded = Vec::new();
        for library in &libraries {
            excluded.push(library.cache_dir.clone());
            excluded.extend(library.quarantine_dir.clone());
            excluded.extend(library.output_dir.clone());
        }
        for path in excluded {
            if path.trim().is_empty() {
                continue;
            }
            let resolved = match fs::canonicalize(&path).await {
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => PathBuf::from(path),
                Err(e) => return Err(WorkerOpError::Internal(e.into())),
            };
            if dest.starts_with(&resolved) || source.starts_with(&resolved) {
                return Err(WorkerOpError::BadRequest(
                    "Path overlaps a cache, quarantine or output directory".into(),
                ));
            }
        }
        let plan = helm_media::plan_library_move(source, root, relative)
            .await
            .map_err(classify_quarantine_fs_err)?;
        let stamp = intake::SourceStamp::read(source, true).await?;
        if !stamp.matches(&file) || stamp.hardlinks.is_some() {
            return Err(WorkerOpError::Conflict(
                "Source changed or has multiple links".into(),
            ));
        }
        let manager = self.clone();
        tokio::spawn(async move {
            let _lease = lease;
            manager.execute_quarantine_move(&file, plan, None).await?;
            let _ = manager.events.send(LiveEvent::FileUpdated {
                file_id: file.id.clone(),
                library_id: file.library_id.clone(),
            });
            manager
                .db
                .get_file(&file.id)
                .await?
                .ok_or_else(|| WorkerOpError::NotFound("File disappeared".into()))
        })
        .await
        .map_err(anyhow::Error::from)?
    }

    async fn execute_quarantine_move(
        &self, file: &MediaFile, plan: QuarantineMove, reason: Option<&str>,
    ) -> Result<(), WorkerOpError> {
        let journal = serde_json::to_string(&plan).map_err(anyhow::Error::from)?;
        let path = plan.quarantine_path().to_str()
            .ok_or_else(|| WorkerOpError::BadRequest("Invalid quarantine path".into()))?;
        let reserved = if plan.index_move.is_some() {
            self.db.begin_library_move(file, path, &journal).await?
        } else {
            self.db.begin_quarantine_move(&file.id, path, reason, plan.restoring, &journal).await?
        };
        if !reserved {
            return Err(WorkerOpError::Conflict("File changed or another move is pending".into()));
        }
        let operation = plan.clone();
        let result = tokio::task::spawn_blocking(move || operation.publish())
            .await.map_err(anyhow::Error::from)?;
        if let Err(err) = result {
            let operation = plan.clone();
            // If the original name is occupied, leave the reservation and journal
            // intact. Recovery will retry without unlinking the new occupant.
            tokio::task::spawn_blocking(move || operation.rollback())
                .await.map_err(anyhow::Error::from)??;
            self.db.finish_quarantine_move(&file.id, &journal, plan.restoring, false).await?;
            return Err(classify_quarantine_fs_err(err));
        }
        self.complete_published_move(&file.id, &journal, plan).await?;
        Ok(())
    }

    async fn complete_published_move(
        &self, id: &str, journal: &str, plan: QuarantineMove,
    ) -> Result<()> {
        // Persist publication before dropping the private source. Both the cleanup
        // and the marker are idempotent if the process exits before finalization.
        let sync = plan.clone();
        tokio::task::spawn_blocking(move || sync.sync_destination()).await??;
        self.db.mark_move_published(id, journal).await?;
        let restoring = plan.restoring;
        tokio::task::spawn_blocking(move || plan.cleanup()).await??;
        self.db.finish_quarantine_move(id, journal, restoring, true).await
    }

    pub async fn recover_quarantine_moves(&self) -> Result<()> {
        for id in self.db.pending_move_ids().await? {
            let Ok(_lease) = self.acquire_file_lease(&id).await else { continue };
            // Re-read under the lease. A live operation may have completed since listing.
            let Some((journal, published)) = self.db.pending_move(&id).await? else { continue };
            let result: Result<()> = async {
                let plan: QuarantineMove = serde_json::from_str(&journal)?;
                let op = plan.clone();
                let committed = tokio::task::spawn_blocking(move || {
                    if published { op.verify_published() } else { op.recover() }
                }).await??;
                if committed {
                    self.complete_published_move(&id, &journal, plan).await?;
                } else {
                    self.db.finish_quarantine_move(&id, &journal, plan.restoring, false).await?;
                }
                Ok(())
            }.await;
            if let Err(err) = result {
                warn!(file_id = %id, error = %err, "Move recovery deferred, preserving quarantine record");
            } else if let Some(file) = self.db.get_file(&id).await? {
                let _ = self.events.send(LiveEvent::FileUpdated {
                    file_id: id,
                    library_id: file.library_id,
                });
            }
        }
        Ok(())
    }

    async fn quarantine_file_with_lease(
        &self,
        file_id: &str,
        reason: Option<&str>,
    ) -> std::result::Result<MediaFile, WorkerOpError> {
        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("File not found".into()))?;
        if file.quarantined_path.is_some() {
            return Err(WorkerOpError::Conflict("File is already quarantined".into()));
        }
        if file.status == FileStatus::Processing {
            return Err(WorkerOpError::Conflict(
                "Cannot quarantine a file that is currently processing".into(),
            ));
        }
        let lib = self
            .db
            .get_library(&file.library_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("Library not found".into()))?;
        let q_dir = lib
            .quarantine_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WorkerOpError::BadRequest(format!(
                    "Library '{}' has no Quarantine Directory configured",
                    lib.name
                ))
            })?;
        let allowed_source_roots: Vec<PathBuf> =
            lib.source_paths.iter().map(PathBuf::from).collect();

        // Check source existence up front for accurate 404 reporting
        match fs::symlink_metadata(&file.abs_path).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(WorkerOpError::NotFound(format!(
                    "Source file no longer exists on disk: {}",
                    file.abs_path
                )));
            }
            Err(e) => return Err(WorkerOpError::Internal(e.into())),
            Ok(_) => {}
        }

        if !verify_existing_regular_file_under_roots(Path::new(&file.abs_path), &allowed_source_roots).await {
            return Err(WorkerOpError::BadRequest("Refusing to quarantine outside library source paths".into()));
        }
        let plan = plan_quarantine(
            Path::new(&file.abs_path),
            &file.relative_path,
            Path::new(q_dir),
        )
        .await
        .map_err(classify_quarantine_fs_err)?;

        let cleaned_reason = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(file.last_error.as_deref());
        self.execute_quarantine_move(&file, plan, cleaned_reason).await?;

        if let Some(staged_cache) = file.staged_cache_path.as_deref() {
            if remove_file_if_exists(Path::new(staged_cache)).await {
                let _ = self.db.clear_orphan_staged_cache_path(&file.id).await;
            }
        }

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        self.db
            .get_file(&file.id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("File record disappeared after quarantine".into()))
    }

    pub async fn quarantine_file(
        &self,
        file_id: &str,
        reason: Option<&str>,
    ) -> std::result::Result<MediaFile, WorkerOpError> {
        // A disconnected HTTP client must not drop the lease while a blocking copy runs.
        let manager = self.clone();
        let id = file_id.to_owned();
        let reason = reason.map(str::to_owned);
        tokio::spawn(async move {
            let _lease = manager.acquire_file_lease(&id).await?;
            manager.quarantine_file_with_lease(&id, reason.as_deref()).await
        }).await.map_err(anyhow::Error::from)?
    }

    pub async fn restore_quarantined_file(
        &self, file_id: &str,
    ) -> Result<MediaFile, WorkerOpError> {
        let manager = self.clone();
        let id = file_id.to_owned();
        tokio::spawn(async move {
            let _lease = manager.acquire_file_lease(&id).await?;
            manager.restore_with_lease(&id).await
        }).await.map_err(anyhow::Error::from)?
    }

    async fn restore_with_lease(&self, file_id: &str) -> Result<MediaFile, WorkerOpError> {
        if self.db.pending_move(file_id).await?.is_some() {
            return Err(WorkerOpError::Conflict("File move awaiting recovery".into()));
        }
        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("File not found".into()))?;
        let q_path = file
            .quarantined_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| WorkerOpError::Conflict("File is not currently quarantined".into()))?;
        let lib = self
            .db
            .get_library(&file.library_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("Library not found".into()))?;
        let q_dir = lib
            .quarantine_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WorkerOpError::BadRequest(format!(
                    "Library '{}' has no Quarantine Directory configured; cannot verify quarantine root for restore",
                    lib.name
                ))
            })?;
        let allowed_source_roots: Vec<PathBuf> =
            lib.source_paths.iter().map(PathBuf::from).collect();

        let plan = plan_restore(
            Path::new(q_path), Path::new(q_dir), Path::new(&file.abs_path), &allowed_source_roots,
        ).await.map_err(classify_quarantine_fs_err)?;
        self.execute_quarantine_move(&file, plan, None).await?;

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        self.db
            .get_file(&file.id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("File record disappeared after restore".into()))
    }

    pub async fn delete_quarantined_file_permanently(
        &self,
        file_id: &str,
    ) -> std::result::Result<(), WorkerOpError> {
        let _lease = self.acquire_file_lease(file_id).await?;
        if self.db.pending_move(file_id).await?.is_some() {
            return Err(WorkerOpError::Conflict("File move awaiting recovery".into()));
        }
        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("File not found".into()))?;
        let q_path = file
            .quarantined_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| WorkerOpError::Conflict("File is not currently quarantined".into()))?;
        let lib = self
            .db
            .get_library(&file.library_id)
            .await?
            .ok_or_else(|| WorkerOpError::NotFound("Library not found".into()))?;
        let q_dir = lib
            .quarantine_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WorkerOpError::BadRequest(format!(
                    "Library '{}' has no Quarantine Directory configured; refusing to delete outside verified quarantine root",
                    lib.name
                ))
            })?;

        if let Some(cache) = file.staged_cache_path.as_deref() {
            if !remove_file_if_exists(Path::new(cache)).await {
                return Err(WorkerOpError::Internal(anyhow!("Could not remove pending staged cache file")));
            }
        }
        delete_quarantined_file(Path::new(q_path), Path::new(q_dir))
            .await
            .map_err(classify_quarantine_fs_err)?;
        self.db.delete_file(&file.id).await?;

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_cache_file(
        &self,
        file: &MediaFile,
        job_id: Option<&str>,
        lib: &Library,
        cache_output: &Path,
        target_container: &str,
        new_size: i64,
        probe: &helm_media::MediaProbeSummary,
        expected_source_size: i64,
        expected_source_mtime_ms: i64,
        publication_check: Option<helm_media::PublicationCheck>,
        subtitles: helm_media::subtitles::PendingSubtitles,
    ) -> Result<()> {
        let orig_path = Path::new(&file.abs_path);

        // A large staged file can take minutes to hash. Recheck the source after
        // hashing as well, including changes in inode and link status on Unix.
        let publication_check: Option<helm_media::PublicationCheck> = if publication_check.is_some() || !subtitles.is_empty() {
            let original = orig_path.to_owned();
            let before = staged_identity::read_file_identity(&original).await?;
            Some(Box::new(move |tmp| {
                if let Some(check) = publication_check { check(tmp)?; }
                if staged_identity::read_file_identity_blocking(&original)? != before {
                    return Err(anyhow!("Original source changed during staged approval"));
                }
                Ok(())
            }))
        } else {
            None
        };

        // Verify original source file was NOT modified or replaced since encoding started
        let (curr_size, curr_mtime_ms) = snapshot_source_identity(orig_path).await.map_err(|_| {
            anyhow!(
                "Original source file {} no longer exists; refusing to commit stale output",
                orig_path.display()
            )
        })?;
        if curr_size != expected_source_size || curr_mtime_ms != expected_source_mtime_ms {
            return Err(anyhow!(
                "Original source file changed on disk since encoding started (expected size={expected_source_size}/mtime={expected_source_mtime_ms}, found size={curr_size}/mtime={curr_mtime_ms}); refusing to overwrite newer file"
            ));
        }

        if subtitles.subtitles_only {
            let check = publication_check.ok_or_else(|| anyhow!("Missing subtitle approval check"))?;
            if subtitles.is_empty() {
                return Err(anyhow!("Missing staged subtitles"));
            }
            let preview = cache_output.to_owned();
            let source = orig_path.to_owned();
            let guard = tokio::task::spawn_blocking(move || {
                subtitles.publish_checked(&source, &preview, Some(check))
            }).await??;
            // Keep the preview referenced for cleanup until the DB update succeeds.
            self.db.clear_file_staged(&file.id, FileStatus::Completed, None, false).await?;
            guard.commit();
            if remove_file_if_exists(cache_output).await {
                self.db.clear_orphan_staged_cache_path(&file.id).await?;
            }
            return Ok(());
        }

        let output_dir_opt = lib
            .output_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(Path::new);
        let dest_path = compute_destination_path(
            orig_path,
            &file.relative_path,
            target_container,
            output_dir_opt,
        );
        let dest_str = dest_path.to_string_lossy().to_string();

        // Distinguish a file replacing its own indexed source (`dest_path == orig_path`) from
        // writing to a different path (extension change or `output_dir`).
        // - In-place replacement of `orig_path` is owned by this file even if an upstream library
        //   still points its `output_path` here (e.g. Library B remuxing Library A's output).
        // - Writing to a different path must not collide with any other indexed file or output.
        if dest_path != orig_path && self.db.has_other_file_using_path(&file.id, &dest_str).await? {
            return Err(anyhow!(
                "Destination path {} is already owned by another indexed file; refusing to overwrite",
                dest_path.display()
            ));
        }

        let remove_old = output_dir_opt.is_none();
        let owned_previous_output = file.output_path.as_deref().map(Path::new);

        // Only allow deleting an older `output_path` (when container or output_dir changed) if
        // NO other library/file references that path (e.g. Library B indexing A's old output).
        let remove_prev_output = match owned_previous_output {
            Some(prev) if prev != dest_path && prev != orig_path => {
                let prev_str = prev.to_string_lossy().to_string();
                !self.db.has_other_file_using_path(&file.id, &prev_str).await?
            }
            _ => false,
        };

        // A link can be added after dispatch or while staged without changing size or mtime.
        if lib.skip_hardlinks
            && intake::SourceStamp::read(orig_path, true)
                .await?
                .hardlinks
                .is_some()
        {
            return Err(anyhow!(
                "Source has multiple hardlinks. Refusing to commit output."
            ));
        }

        let published = publish_file_with_subtitles(
            orig_path,
            cache_output,
            &dest_path,
            remove_old,
            owned_previous_output,
            remove_prev_output,
            publication_check,
            subtitles,
        )
        .await?;

        let final_path = published.path;
        let publication = helm_db::Publication {
            kind: if output_dir_opt.is_some() {
                PublicationKind::Output
            } else {
                PublicationKind::Replacement
            },
            job_id,
            removed_bytes: published.removed_bytes,
            written_bytes: published.written_bytes,
        };

        if output_dir_opt.is_some() {
            // Keep source file indexed identity intact and link output_path so rescans do not
            // delete the completed record or re-enqueue the original source.
            self.db
                .mark_file_output_written(
                    &file.id,
                    &final_path.to_string_lossy(),
                    Some(publication),
                )
                .await?;
            return Ok(());
        }

        // If an in-place transform replaced `orig_path` with a different path (extension changed),
        // clear any upstream library's stale `output_path` link pointing to the removed original.
        if final_path != orig_path {
            let _ = self
                .db
                .clear_stale_output_links(&file.id, &file.abs_path)
                .await;
        }

        let new_file_name = final_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&file.file_name)
            .to_string();
        let new_ext = final_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or(&file.extension)
            .to_lowercase();
        let new_rel = compute_relative_path(&final_path, &lib.source_paths);
        let metadata = fs::metadata(&final_path).await.ok();
        let new_mtime = metadata.as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(file.mtime_ms);

        self.db
            .mark_file_replaced(
                &file.id,
                &final_path.to_string_lossy(),
                &new_rel,
                &new_file_name,
                &new_ext,
                new_size,
                new_mtime,
                metadata.as_ref().and_then(source_birth_ms),
                probe.container.as_deref(),
                probe.video_codec.as_deref(),
                probe.video_width,
                probe.video_height,
                probe.video_bit_depth,
                probe.hdr_format.as_deref(),
                &probe.audio_codecs,
                &probe.subtitle_codecs,
                probe.duration_secs,
                probe.bitrate_bps,
                Some(&probe.raw_json),
                Some(publication),
            )
            .await?;

        Ok(())
    }

    async fn reconcile_in_place_mutation(
        &self,
        file: &MediaFile,
        mutation: &helm_flow::InPlaceSourceMutation,
        job_id: &str,
        source_size: i64,
        ltx: &mpsc::UnboundedSender<String>,
    ) {
        let orig_path = Path::new(&file.abs_path);
        let verified = match snapshot_source_identity(orig_path).await {
            Ok((curr_size, curr_mtime)) => {
                if curr_size == mutation.size_bytes && curr_mtime == mutation.mtime_ms {
                    if let Some(p) = mutation.probe.clone() {
                        Some((curr_size, curr_mtime, p))
                    } else if let Ok(p) = probe_file(orig_path).await {
                        if let Ok((after_size, after_mtime)) =
                            snapshot_source_identity(orig_path).await
                        {
                            if after_size == curr_size && after_mtime == curr_mtime {
                                Some((after_size, after_mtime, p))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else if let Ok(p) = probe_file(orig_path).await {
                    if let Ok((after_size, after_mtime)) = snapshot_source_identity(orig_path).await
                    {
                        if after_size == curr_size && after_mtime == curr_mtime {
                            Some((after_size, after_mtime, p))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Err(_) => None,
        };

        if let Some((new_size, new_mtime, probe)) = verified {
            if let Err(err) = self
                .db
                .refresh_file_metadata(
                    &file.id,
                    new_size,
                    new_mtime,
                    probe.container.as_deref(),
                    probe.video_codec.as_deref(),
                    probe.video_width,
                    probe.video_height,
                    probe.video_bit_depth,
                    probe.hdr_format.as_deref(),
                    &probe.audio_codecs,
                    &probe.subtitle_codecs,
                    probe.duration_secs,
                    probe.bitrate_bps,
                    Some(&probe.raw_json),
                    (new_size == mutation.size_bytes && new_mtime == mutation.mtime_ms)
                        .then_some(helm_db::Publication {
                            kind: PublicationKind::Edit,
                            job_id: Some(job_id),
                            removed_bytes: source_size,
                            written_bytes: new_size,
                        }),
                )
                .await
            {
                let _ = ltx.send(format!(
                    "[helm] Warning: failed to reconcile in-place MKV metadata in DB: {err}"
                ));
            } else {
                let _ = ltx.send(
                    "[helm] Reconciled in-place source MKV size/mtime/probe metadata in DB"
                        .to_string(),
                );
            }
        }
    }

    // ─── Distributed Remote Node Hub & HTTP Relay ────────────────────────────

    async fn spawn_remote_health_job(
        &self,
        node: &NodeRecord,
        file: MediaFile,
        lib: Library,
        use_gpu: bool,
    ) -> Result<bool> {
        let (session_id, tx) = {
            let sessions = self.remote_nodes.read().await;
            let Some(sess) = sessions.get(&node.id) else {
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Queued, None)
                    .await;
                return Ok(false);
            };
            (sess.session_id, sess.tx.clone())
        };

        let (source_size, source_mtime_ms) = match snapshot_source_identity(Path::new(&file.abs_path)).await {
            Ok(id) => id,
            Err(e) => {
                let msg = format!("Source file unreadable before remote health check: {e}");
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Error, Some(&msg))
                    .await;
                return Ok(false);
            }
        };

        let job_id = Uuid::new_v4().to_string();
        let report_path = self.report_path(&job_id);
        let (relay_token, relay_token_hash) = if node.storage_mode == StorageMode::Relay {
            let tok = generate_secret_token("hlm_rly");
            let hash = hash_secret_token(&tok);
            (Some(tok), Some(hash))
        } else {
            (None, None)
        };

        let policy = lib.effective_health_policy();
        let engine = if policy.quick_enabled
            && !policy.thorough_enabled
            && policy.quick_engine == QuickHealthEngine::Handbrake
        {
            MediaEngine::Handbrake
        } else {
            MediaEngine::Ffmpeg
        };
        let job = Job {
            id: job_id.clone(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::HealthCheck,
            engine,
            node_id: node.id.clone(),
            worker_slot: if use_gpu { "health_gpu" } else { "health" }.to_string(),
            status: JobStatus::Running,
            priority: lib.priority,
            progress_pct: 0.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: format!(
                "Dispatched to {} ({:?}{})",
                node.name,
                policy.effective_mode(),
                if use_gpu { " · GPU" } else { "" }
            ),
            input_size_bytes: source_size,
            output_size_bytes: None,
            command_preview: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            report_path: Some(report_path.to_string_lossy().to_string()),
            error_summary: None,
            quality_metrics: None,
        };

        self.db.insert_job(&job).await?;
        let lease_db = (Utc::now() + ChronoDuration::seconds(REMOTE_JOB_LEASE_SECS as i64)).to_rfc3339();
        let _ = self.db.renew_job_leases(std::slice::from_ref(&job_id), &lease_db).await;

        let assignment = RemoteJobAssignment {
            job_id: job_id.clone(),
            job_type: JobType::HealthCheck,
            file: file.clone(),
            library: lib.clone(),
            flow_snapshot: None,
            sub_flows: HashMap::new(),
            global_variables: BTreeMap::new(),
            node_tags: node.tags.clone(),
            node_health_check_config: node.health_check_config.clone(),
            resume_handoff: None,
            uses_gpu: use_gpu,
            storage_mode: node.storage_mode,
            path_mappings: node.path_mappings.clone(),
            source_size_bytes: source_size,
            source_mtime_ms,
            transfer_size_bytes: None,
            relay_token,
        };

        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                step: controls::Step::default(),
                acknowledged: false,
                retiring: false,
                node_id: node.id.clone(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::HealthCheck,
                uses_gpu: use_gpu,
                finalizing: false,
                automation_item_id: None,
                handoff_id: None,
                control: JobControl::Remote {
                    session_id,
                    storage_mode: node.storage_mode,
                    relay_token_hash,
                    relay_source_override: None,
                    incoming_handoff_cache_path: None,
                    relay_upload_path: None,
                    in_flight_relay_parts: HashMap::new(),
                    flow_verify_spec: None,
                    flow_snapshot: None,
                    sub_flows: HashMap::new(),
                    allowed_node_ids: Vec::new(),
                    flow_id: None,
                    source_size_bytes: source_size,
                    source_mtime_ms,
                    lease_expires_at: Instant::now() + Duration::from_secs(REMOTE_JOB_LEASE_SECS),
                    last_progress_db: Instant::now() - Duration::from_secs(5),
                    file,
                    lib,
                },
            },
        );

        if tx
            .send(ServerToNodeMsg::AssignJob {
                assignment: Box::new(assignment),
            })
            .is_err()
        {
            self.reap_remote_job(&job_id, "Remote node closed connection during dispatch")
                .await;
            return Ok(false);
        }

        let _ = self.events.send(LiveEvent::JobStarted { job });
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_remote_transcode_job(
        &self,
        node: &NodeRecord,
        file: MediaFile,
        lib: Library,
        flow_snapshot: Option<FlowRecord>,
        sub_flows: HashMap<String, FlowRecord>,
        uses_gpu: bool,
        automation_item_id: Option<String>,
        resume_handoff: Option<FlowHandoffRecord>,
    ) -> Result<bool> {
        let (session_id, tx) = {
            let sessions = self.remote_nodes.read().await;
            let Some(sess) = sessions.get(&node.id) else {
                let _ = self
                    .db
                    .update_file_status(&file.id, FileStatus::Queued, None)
                    .await;
                return Ok(false);
            };
            (sess.session_id, sess.tx.clone())
        };

        let (cur_source_size, cur_source_mtime_ms) = match snapshot_source_identity(Path::new(&file.abs_path)).await {
            Ok(id) => id,
            Err(e) => {
                let msg = format!("Source file unreadable before remote encode: {e}");
                let _ = self
                    .db
                    .update_file_status(&file.id, FileStatus::Error, Some(&msg))
                    .await;
                if let Some(ref h) = resume_handoff {
                    let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                    if let Some(ref cp) = h.working_cache_path {
                        let _ = fs::remove_file(cp).await;
                    }
                }
                if let Some(ref aid) = automation_item_id {
                    let _ = self
                        .db
                        .complete_automation_run_item(aid, "failed", None, Some(&msg))
                        .await;
                }
                return Ok(false);
            }
        };
        let (source_size, source_mtime_ms) = match resume_handoff
            .as_ref()
            .and_then(|h| h.source_size_bytes.zip(h.source_mtime_ms))
        {
            Some((orig_sz, orig_mt)) => {
                if cur_source_size != orig_sz || cur_source_mtime_ms != orig_mt {
                    let msg = format!(
                        "Source media changed on disk while handoff waited (was {} bytes @ {}, now {} bytes @ {}); aborting stale checkpoint",
                        orig_sz, orig_mt, cur_source_size, cur_source_mtime_ms
                    );
                    let _ = self
                        .db
                        .update_file_status(&file.id, FileStatus::Error, Some(&msg))
                        .await;
                    if let Some(ref h) = resume_handoff {
                        let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                        if let Some(ref cp) = h.working_cache_path {
                            let _ = fs::remove_file(cp).await;
                        }
                    }
                    if let Some(ref aid) = automation_item_id {
                        let _ = self
                            .db
                            .complete_automation_run_item(aid, "failed", None, Some(&msg))
                            .await;
                    }
                    return Ok(false);
                }
                (orig_sz, orig_mt)
            }
            None => (cur_source_size, cur_source_mtime_ms),
        };

        let job_id = Uuid::new_v4().to_string();
        let report_path = self.report_path(&job_id);
        let slot = if uses_gpu { "gpu" } else { "cpu" }.to_string();
        let (relay_token, relay_token_hash) = if node.storage_mode == StorageMode::Relay {
            let tok = generate_secret_token("hlm_rly");
            let hash = hash_secret_token(&tok);
            (Some(tok), Some(hash))
        } else {
            (None, None)
        };

        let job = Job {
            id: job_id.clone(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::Transcode,
            engine: lib.transcode_profile.engine,
            node_id: node.id.clone(),
            worker_slot: slot,
            status: JobStatus::Running,
            priority: lib.priority,
            progress_pct: 0.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: format!("Dispatched to {} ({:?})", node.name, node.storage_mode),
            input_size_bytes: source_size,
            output_size_bytes: None,
            command_preview: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            report_path: Some(report_path.to_string_lossy().to_string()),
            error_summary: None,
            quality_metrics: None,
        };

        self.db.insert_dispatched_job(&job, automation_item_id.as_deref()).await?;
        let lease_db = (Utc::now() + ChronoDuration::seconds(REMOTE_JOB_LEASE_SECS as i64)).to_rfc3339();
        let _ = self.db.renew_job_leases(std::slice::from_ref(&job_id), &lease_db).await;

        let flow_verify_spec = flow_snapshot
            .as_ref()
            .map(|f| flow_output_verification_spec_with_subflows(&f.graph, &sub_flows));

        let global_variables = self.db.get_global_variables().await.unwrap_or_default();
        let flow_id = flow_snapshot.as_ref().map(|f| f.id.clone());
        let handoff_id = resume_handoff.as_ref().map(|h| h.id.clone());
        let allowed_node_ids = if let Some(ref h) = resume_handoff {
            h.allowed_node_ids.clone()
        } else if let Some(ref aid) = automation_item_id {
            self.db
                .get_automation_item_allowed_nodes(aid)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let incoming_handoff_cache_path = resume_handoff
            .as_ref()
            .and_then(|h| h.working_cache_path.as_ref().map(PathBuf::from));
        let relay_source_override = resume_handoff
            .as_ref()
            .filter(|h| h.working_is_modified)
            .and_then(|h| h.working_cache_path.as_ref().map(PathBuf::from));
        let transfer_size_bytes = if let Some(ref ov) = relay_source_override {
            match fs::metadata(ov).await {
                Ok(m) => Some(m.len() as i64),
                Err(e) => {
                    let msg = format!(
                        "Handoff checkpoint cache file missing before remote dispatch ({}): {e}",
                        ov.display()
                    );
                    let _ = self
                        .db
                        .finish_job(&job_id, JobStatus::Failed, None, Some(&msg))
                        .await;
                    let _ = self
                        .db
                        .update_file_status(&file.id, FileStatus::Error, Some(&msg))
                        .await;
                    if let Some(ref h) = resume_handoff {
                        let _ = self.db.finish_flow_handoff(&h.id, "failed").await;
                    }
                    if let Some(ref aid) = automation_item_id {
                        let _ = self
                            .db
                            .complete_automation_run_item(aid, "failed", Some(&job_id), Some(&msg))
                            .await;
                    }
                    return Ok(false);
                }
            }
        } else {
            None
        };
        let mut remote_file = file.clone();
        if node.storage_mode == StorageMode::Direct {
            if let Some(ref ov) = relay_source_override {
                remote_file.abs_path = ov.to_string_lossy().into_owned();
            }
        }
        let remote_handoff = resume_handoff.as_ref().map(|h| RemoteFlowHandoffResume {
            resume_node_id: h.resume_node_id.clone(),
            working_is_modified: h.working_is_modified,
            working_target_container: h.working_target_container.clone(),
            flow_variables: h.flow_variables.clone(),
            quality_metrics: h.quality_metrics.clone(),
            error_message: h.error_message.clone(),
        });
        let assignment = RemoteJobAssignment {
            job_id: job_id.clone(),
            job_type: JobType::Transcode,
            file: remote_file,
            library: lib.clone(),
            flow_snapshot: flow_snapshot.clone(),
            sub_flows: sub_flows.clone(),
            global_variables,
            node_tags: node.tags.clone(),
            node_health_check_config: node.health_check_config.clone(),
            resume_handoff: remote_handoff,
            uses_gpu,
            storage_mode: node.storage_mode,
            path_mappings: node.path_mappings.clone(),
            source_size_bytes: source_size,
            source_mtime_ms,
            transfer_size_bytes,
            relay_token,
        };

        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                step: controls::Step::default(),
                acknowledged: false,
                retiring: false,
                node_id: node.id.clone(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::Transcode,
                uses_gpu,
                finalizing: false,
                automation_item_id,
                handoff_id,
                control: JobControl::Remote {
                    session_id,
                    storage_mode: node.storage_mode,
                    relay_token_hash,
                    relay_source_override,
                    incoming_handoff_cache_path,
                    relay_upload_path: None,
                    in_flight_relay_parts: HashMap::new(),
                    flow_verify_spec,
                    flow_snapshot,
                    sub_flows,
                    allowed_node_ids,
                    flow_id,
                    source_size_bytes: source_size,
                    source_mtime_ms,
                    lease_expires_at: Instant::now() + Duration::from_secs(REMOTE_JOB_LEASE_SECS),
                    last_progress_db: Instant::now() - Duration::from_secs(5),
                    file,
                    lib,
                },
            },
        );

        if tx
            .send(ServerToNodeMsg::AssignJob {
                assignment: Box::new(assignment),
            })
            .is_err()
        {
            self.reap_remote_job(&job_id, "Remote node closed connection during dispatch")
                .await;
            return Ok(false);
        }

        let _ = self.events.send(LiveEvent::JobStarted { job });
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn authenticate_and_register_remote_node(
        &self, requested_node_id: Option<String>, name: String, token: String, os: String,
        arch: String, version: String, requested_storage_mode: StorageMode, capabilities: NodeCapabilities,
    ) -> Result<(NodeRecord, Option<String>, mpsc::UnboundedReceiver<ServerToNodeMsg>, watch::Receiver<bool>, u64)> {
        self.register_provisioned_node(requested_node_id, name, token, os, arch, version,
            requested_storage_mode, capabilities, None).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn register_provisioned_node(
        &self,
        requested_node_id: Option<String>,
        name: String,
        token: String,
        os: String,
        arch: String,
        version: String,
        requested_storage_mode: StorageMode,
        capabilities: NodeCapabilities,
        provision: Option<NodeProvision>,
    ) -> Result<(
        NodeRecord,
        Option<String>,
        mpsc::UnboundedReceiver<ServerToNodeMsg>,
        watch::Receiver<bool>,
        u64,
    )> {
        let supports_control = provision.is_some();
        let initial = provision.unwrap_or_default();
        let trimmed_tok = token.trim();
        if trimmed_tok.is_empty() {
            return Err(anyhow!("Missing node authentication or enrollment token"));
        }

        let tok_hash = hash_secret_token(trimmed_tok);
        let mut issued_node_token: Option<String> = None;

        let registration = self.lock_state().await;
        let metrics_guard = self.session_metrics.write().await;
        // 1. Check if this token matches an already-enrolled remote node's persistent auth token.
        let node = if let Some(mut existing) = self.db.find_node_by_token_hash(&tok_hash).await? {
            if let Some(req_id) = requested_node_id.as_deref() {
                if !req_id.is_empty() && req_id != existing.id {
                    return Err(anyhow!(
                        "Node credential belongs to a different node ID"
                    ));
                }
            }
            existing.status = "online".to_string();
            // Wait for this session's first heartbeat before trusting free VRAM.
            existing.metrics = NodeMetrics::default();
            existing.os = os;
            existing.arch = arch;
            existing.version = version;
            existing.capabilities = capabilities;
            existing.last_seen_at = Utc::now().to_rfc3339();
            self.db.upsert_node(&existing).await?;
            existing
        } else {
            // 2. Otherwise validate & atomically consume a one-time / reusable enrollment token.
            controls::validate_provision(&initial)?;
            let Some(_consumed) = self.db.consume_enrollment_token(trimmed_tok).await? else {
                return Err(anyhow!(
                    "Invalid, expired, revoked, or exhausted enrollment token"
                ));
            };
            let new_node_id = format!("node-{}", &Uuid::new_v4().simple().to_string()[..12]);
            let clean_name = if name.trim().is_empty() {
                format!("Remote {os}/{arch}")
            } else {
                name.trim().to_string()
            };
            let has_gpu = !capabilities.hw_encoders.is_empty();
            let node = NodeRecord {
                id: new_node_id.clone(),
                name: clean_name,
                is_embedded: false,
                status: "online".to_string(),
                os,
                arch,
                version,
                storage_mode: requested_storage_mode,
                capabilities,
                worker_limits: WorkerLimits {
                    transcode_gpu: initial.transcode_gpu.unwrap_or(u32::from(has_gpu)),
                    transcode_cpu: initial.transcode_cpu.unwrap_or(1),
                    health_check: initial.health_check.unwrap_or(2),
                    health_check_gpu: initial.health_check_gpu.unwrap_or(0),
                    excluded_library_ids: initial.excluded_library_ids,
                    ..WorkerLimits::default()
                },
                health_check_config: NodeHealthCheckConfig::default(),
                path_mappings: initial.path_mappings,
                allowed_library_ids: Vec::new(),
                tags: Vec::new(),
                paused: initial.paused,
                schedule: default_schedule(),
                priority: initial.priority.unwrap_or(15),
                last_seen_at: Utc::now().to_rfc3339(),
                metrics: NodeMetrics::default(),
            };
            self.db.upsert_node(&node).await?;

            let persistent_token = generate_secret_token("hlm_node");
            let persistent_hash = hash_secret_token(&persistent_token);
            self.db
                .set_node_auth_token_hash(&new_node_id, &persistent_hash)
                .await?;
            issued_node_token = Some(persistent_token);
            node
        };

        let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel::<ServerToNodeMsg>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let replaced_old = {
            let mut sessions = self.remote_nodes.write().await;
            sessions.insert(
                node.id.clone(),
                RemoteNodeSession {
                    supports_control,
                    stopping: false,
                    connected_at: Instant::now(),
                    peer: None,
                    download: bandwidth::RelayRate::new(node.worker_limits.relay_download_mbps),
                    session_id,
                    tx,
                    shutdown_tx,
                    last_heartbeat: Instant::now(),
                    pending_mapping_tests: HashMap::new(),
                    pending_redetect: Vec::new(),
                },
            )
        };

        drop(metrics_guard);
        drop(registration);

        // Actively terminate the superseded WebSocket and reap any orphaned jobs from it
        if let Some(old_sess) = replaced_old {
            let _ = old_sess.shutdown_tx.send(true);
            self.reap_jobs_for_session(
                &node.id,
                old_sess.session_id,
                "Remote node reconnected on a new session",
            )
            .await;
        }

        let _ = self.events.send(LiveEvent::NodeStatusChanged {
            node_id: node.id.clone(),
            status: "online".to_string(),
        });

        info!(
            node_id = %node.id,
            name = %node.name,
            storage_mode = ?node.storage_mode,
            hw_encoders = ?node.capabilities.hw_encoders,
            "Remote worker node connected"
        );
        self.notify_work();

        Ok((node, issued_node_token, rx, shutdown_rx, session_id))
    }

    /// Atomically re-check both session identity and heartbeat age under the write lock before
    /// disconnecting a stale node, preventing a race against a freshly arrived heartbeat.
    async fn unregister_stale_remote_node(
        &self,
        node_id: &str,
        session_id: u64,
        max_age: Duration,
    ) {
        let removed_session = {
            let mut sessions = self.remote_nodes.write().await;
            if sessions
                .get(node_id)
                .is_some_and(|s| s.session_id == session_id && s.last_heartbeat.elapsed() >= max_age)
            {
                sessions.remove(node_id)
            } else {
                None
            }
        };

        let Some(sess) = removed_session else {
            return;
        };

        warn!(node_id = %node_id, "Remote node heartbeat timed out; closing session and marking offline");
        let _ = sess.shutdown_tx.send(true);
        self.reap_jobs_for_session(
            node_id,
            session_id,
            "Remote node heartbeat timed out — requeued for another worker",
        )
        .await;
        let _ = self.db.set_node_status(node_id, "offline").await;
        let _ = self.events.send(LiveEvent::NodeStatusChanged {
            node_id: node_id.to_string(),
            status: "offline".to_string(),
        });
    }

    pub async fn unregister_remote_node(&self, node_id: &str, session_id: u64) {
        let removed_session = {
            let mut sessions = self.remote_nodes.write().await;
            if sessions
                .get(node_id)
                .is_some_and(|s| s.session_id == session_id)
            {
                sessions.remove(node_id)
            } else {
                None
            }
        };

        if let Some(sess) = &removed_session {
            // Signal the WebSocket reader/writer to close cleanly so the remote agent
            // never stays stuck on a half-dead TCP connection after lease/heartbeat expiry.
            let _ = sess.shutdown_tx.send(true);
        }

        self.reap_jobs_for_session(
            node_id,
            session_id,
            "Remote node disconnected — requeued for another worker",
        )
        .await;

        if removed_session.is_some() {
            let _ = self.db.set_node_status(node_id, "offline").await;
            let _ = self.events.send(LiveEvent::NodeStatusChanged {
                node_id: node_id.to_string(),
                status: "offline".to_string(),
            });
            info!(node_id = %node_id, "Remote worker node disconnected");
        }
    }

    async fn reap_jobs_for_session(&self, node_id: &str, session_id: u64, reason: &str) {
        let jids: Vec<String> = {
            let guard = self.active_jobs.read().await;
            guard
                .iter()
                .filter_map(|(jid, job)| {
                    if job.node_id != node_id || job.finalizing {
                        return None;
                    }
                    match &job.control {
                        JobControl::Remote {
                            session_id: sid, ..
                        } if *sid == session_id => Some(jid.clone()),
                        _ => None,
                    }
                })
                .collect()
        };
        for jid in jids {
            self.reap_remote_job(&jid, reason).await;
        }
    }

    pub async fn handle_remote_heartbeat(
        &self,
        node_id: &str,
        session_id: u64,
        metrics: NodeMetrics,
        active_job_ids: Vec<String>,
    ) {
        {
            let mut sessions = self.remote_nodes.write().await;
            if let Some(sess) = sessions.get_mut(node_id) {
                if sess.session_id == session_id {
                    sess.last_heartbeat = Instant::now();
                } else {
                    return;
                }
            } else {
                return;
            }
        }

        let new_expiry = Instant::now() + Duration::from_secs(REMOTE_JOB_LEASE_SECS);
        let mut renewed_ids = Vec::new();
        {
            let mut guard = self.active_jobs.write().await;
            for jid in &active_job_ids {
                if let Some(job) = guard.get_mut(jid) {
                    if job.node_id == node_id {
                        if let JobControl::Remote {
                            lease_expires_at, session_id: active_session, ..
                        } = &mut job.control
                        {
                            if *active_session != session_id { continue; }
                            job.acknowledged = true;
                            *lease_expires_at = new_expiry;
                            renewed_ids.push(jid.clone());
                        }
                    }
                }
            }
        }
        if !renewed_ids.is_empty() {
            let db_exp =
                (Utc::now() + ChronoDuration::seconds(REMOTE_JOB_LEASE_SECS as i64)).to_rfc3339();
            let _ = self.db.renew_job_leases(&renewed_ids, &db_exp).await;
        }

        // An old heartbeat can finish renewing leases after a replacement session connects.
        let _guard = self.session_metrics.read().await;
        if !self.remote_nodes.read().await.get(node_id).is_some_and(|s| s.session_id == session_id) {
            return;
        }
        let _ = self.db.update_node_metrics(node_id, &metrics).await;
        let _ = self.events.send(LiveEvent::NodeMetrics {
            node_id: node_id.to_string(),
            metrics,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_remote_job_progress(
        &self,
        node_id: &str,
        session_id: u64,
        written_bytes: Option<u64>,
        job_id: &str,
        file_id: &str,
        progress_pct: f64,
        fps: f64,
        speed: f64,
        eta_secs: Option<f64>,
        current_step: String,
        command_preview: Option<String>,
    ) {
        let should_write_db = {
            let mut guard = self.active_jobs.write().await;
            let Some(job) = guard.get_mut(job_id) else {
                return;
            };
            if job.node_id != node_id {
                return;
            }
            if !matches!(&job.control,JobControl::Remote{session_id: id,..} if *id==session_id) || job.file_id != file_id {
                return;
            }
            job.acknowledged = true;
            job.step.update(&current_step,written_bytes);
            if let JobControl::Remote {
                lease_expires_at,
                last_progress_db,
                ..
            } = &mut job.control
            {
                *lease_expires_at = Instant::now() + Duration::from_secs(REMOTE_JOB_LEASE_SECS);
                if command_preview.is_some() || last_progress_db.elapsed() >= Duration::from_secs(1) {
                    *last_progress_db = Instant::now();
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };

        let _ = self.events.send(LiveEvent::JobProgress {
            job_id: job_id.to_string(),
            file_id: file_id.to_string(),
            progress_pct,
            fps,
            speed,
            eta_secs,
            current_step: current_step.clone(),
        });

        if should_write_db {
            let _ = self
                .db
                .update_job_progress(
                    job_id,
                    progress_pct,
                    fps,
                    speed,
                    eta_secs,
                    &current_step,
                    command_preview.as_deref(),
                )
                .await;
        }
    }

    pub async fn handle_remote_job_log(&self, node_id: &str, job_id: &str, lines: Vec<String>) {
        if lines.is_empty() {
            return;
        }
        let authorized = {
            let guard = self.active_jobs.read().await;
            guard.get(job_id).is_some_and(|j| j.node_id == node_id)
        };
        if !authorized {
            return;
        }

        let rpath = self.report_path(job_id);
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&rpath)
            .await
        {
            let mut buf = String::new();
            for line in &lines {
                buf.push_str(line);
                buf.push('\n');
            }
            let _ = f.write_all(buf.as_bytes()).await;
        }

        for line in lines {
            let _ = self.events.send(LiveEvent::JobLog {
                job_id: job_id.to_string(),
                line,
            });
        }
    }

    pub async fn handle_remote_capabilities_updated(&self, node_id: &str, caps: NodeCapabilities) {
        let _ = self.db.update_node_capabilities(node_id, &caps).await;
        let waiters = {
            let mut sessions = self.remote_nodes.write().await;
            sessions
                .get_mut(node_id)
                .map(|s| std::mem::take(&mut s.pending_redetect))
                .unwrap_or_default()
        };
        for tx in waiters {
            let _ = tx.send(caps.clone());
        }
        self.notify_work();
    }

    pub async fn handle_remote_path_mapping_test_result(
        &self,
        node_id: &str,
        request_id: &str,
        checks: Vec<PathMappingCheckItem>,
    ) {
        let waiter = {
            let mut sessions = self.remote_nodes.write().await;
            sessions
                .get_mut(node_id)
                .and_then(|s| s.pending_mapping_tests.remove(request_id))
        };
        if let Some(tx) = waiter {
            let _ = tx.send(checks);
        }
    }

    pub async fn authorize_relay_source(
        &self,
        job_id: &str,
        bearer_token: &str,
    ) -> Result<(PathBuf, bandwidth::RelayRate)> {
        let token_hash = hash_secret_token(bearer_token.trim());
        let guard = self.active_jobs.read().await;
        let job = guard
            .get(job_id)
            .ok_or_else(|| anyhow!("Active job not found"))?;
        if job.finalizing {
            return Err(anyhow!("Job is already finalizing"));
        }
        match &job.control {
            JobControl::Remote {
                storage_mode: StorageMode::Relay,
                relay_token_hash: Some(expected),
                relay_source_override,
                session_id,
                file,
                ..
            } if constant_time_eq(expected.as_bytes(), token_hash.as_bytes()) => {
                let path = relay_source_override
                    .clone()
                    .unwrap_or_else(|| PathBuf::from(&file.abs_path));
                let node_id = job.node_id.clone();
                let session_id = *session_id;
                drop(guard);
                let sessions = self.remote_nodes.read().await;
                let session = sessions.get(&node_id)
                    .filter(|s| s.session_id == session_id)
                    .ok_or_else(|| anyhow!("Relay session expired"))?;
                Ok((path, session.download.clone()))
            }
            _ => Err(anyhow!("Unauthorized relay token for job")),
        }
    }

    pub async fn begin_relay_upload(
        &self,
        job_id: &str,
        bearer_token: &str,
        ext_hint: Option<&str>,
    ) -> Result<(String, PathBuf, PathBuf)> {
        let token_hash = hash_secret_token(bearer_token.trim());
        let safe_ext = ext_hint
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or_else(|| "mkv".to_string());
        let upload_id = Uuid::new_v4().simple().to_string();

        let (cache_dir, part_path, final_path) = {
            let mut guard = self.active_jobs.write().await;
            let job = guard
                .get_mut(job_id)
                .ok_or_else(|| anyhow!("Active job not found"))?;
            if job.finalizing {
                return Err(anyhow!("Job is already finalizing"));
            }
            if job.job_type != JobType::Transcode {
                return Err(anyhow!(
                    "Relay output upload is only permitted for transcode jobs"
                ));
            }
            match &mut job.control {
                JobControl::Remote {
                    storage_mode: StorageMode::Relay,
                    relay_token_hash: Some(expected),
                    in_flight_relay_parts,
                    lib,
                    ..
                } if constant_time_eq(expected.as_bytes(), token_hash.as_bytes()) => {
                    let cdir = PathBuf::from(&lib.cache_dir);
                    let final_path = cdir.join(format!("helm-relay-{job_id}-{upload_id}.{safe_ext}"));
                    let part_path =
                        cdir.join(format!("helm-relay-{job_id}-{upload_id}.{safe_ext}.part"));
                    in_flight_relay_parts.insert(upload_id.clone(), part_path.clone());
                    (cdir, part_path, final_path)
                }
                _ => return Err(anyhow!("Unauthorized relay token for job")),
            }
        };

        fs::create_dir_all(&cache_dir).await?;
        Ok((upload_id, part_path, final_path))
    }

    pub async fn abort_relay_upload(&self, job_id: &str, upload_id: &str, part_path: &Path) {
        if let Some(job) = self.active_jobs.write().await.get_mut(job_id) {
            if let JobControl::Remote {
                in_flight_relay_parts,
                ..
            } = &mut job.control
            {
                in_flight_relay_parts.remove(upload_id);
            }
        }
        let _ = fs::remove_file(part_path).await;
    }

    /// Atomically commit a unique uploaded file to the active job ONLY if the job has NOT
    /// entered `finalizing` yet. Because every upload uses a unique `upload_id` filename, a
    /// concurrent or late PUT can NEVER overwrite a file that is already being verified.
    pub async fn complete_relay_upload(
        &self,
        job_id: &str,
        bearer_token: &str,
        upload_id: &str,
        part_path: &Path,
        final_path: PathBuf,
    ) -> Result<()> {
        let token_hash = hash_secret_token(bearer_token.trim());
        fs::rename(part_path, &final_path).await?;

        let mut superseded: Option<PathBuf> = None;
        let commit_res: Result<()> = {
            let mut guard = self.active_jobs.write().await;
            if let Some(job) = guard.get_mut(job_id) {
                if let JobControl::Remote {
                    in_flight_relay_parts,
                    ..
                } = &mut job.control
                {
                    in_flight_relay_parts.remove(upload_id);
                }
                if job.finalizing {
                    Err(anyhow!("Job is already finalizing; late upload rejected"))
                } else {
                    match &mut job.control {
                        JobControl::Remote {
                            storage_mode: StorageMode::Relay,
                            relay_token_hash: Some(expected),
                            relay_upload_path,
                            lease_expires_at,
                            ..
                        } if constant_time_eq(expected.as_bytes(), token_hash.as_bytes()) => {
                            superseded = relay_upload_path.replace(final_path.clone());
                            *lease_expires_at =
                                Instant::now() + Duration::from_secs(REMOTE_JOB_LEASE_SECS);
                            Ok(())
                        }
                        _ => Err(anyhow!("Unauthorized relay token for job")),
                    }
                }
            } else {
                Err(anyhow!("Active job no longer exists"))
            }
        };

        if let Err(err) = commit_res {
            let _ = fs::remove_file(&final_path).await;
            return Err(err);
        }
        if let Some(prev) = superseded {
            if prev != final_path {
                let _ = fs::remove_file(&prev).await;
            }
        }
        Ok(())
    }

    pub async fn handle_remote_job_finished(
        &self,
        node_id: &str,
        job_id: String,
        result: RemoteJobResult,
    ) {
        // Atomically mark job as finalizing so lease reaper & duplicate messages cannot race
        // while the server runs ffprobe verification and atomic file replacement.
        let snapshot = {
            let mut guard = self.active_jobs.write().await;
            let Some(job) = guard.get_mut(&job_id) else {
                return;
            };
            if job.node_id != node_id || job.finalizing {
                return;
            }
            job.finalizing = true;
            match &job.control {
                JobControl::Remote {
                    storage_mode,
                    incoming_handoff_cache_path,
                    relay_upload_path,
                    flow_verify_spec,
                    flow_snapshot,
                    sub_flows,
                    allowed_node_ids,
                    flow_id,
                    source_size_bytes,
                    source_mtime_ms,
                    file,
                    lib,
                    ..
                } => (
                    job.job_type,
                    *storage_mode,
                    incoming_handoff_cache_path.clone(),
                    relay_upload_path.clone(),
                    flow_verify_spec.clone(),
                    flow_snapshot.clone(),
                    sub_flows.clone(),
                    allowed_node_ids.clone(),
                    flow_id.clone(),
                    *source_size_bytes,
                    *source_mtime_ms,
                    file.clone(),
                    lib.clone(),
                    job.automation_item_id.clone(),
                    job.handoff_id.clone(),
                ),
                JobControl::Embedded { .. } => return,
            }
        };

        let (
            job_type,
            storage_mode,
            incoming_handoff_cache_path,
            relay_upload_path,
            flow_verify_spec,
            flow_snapshot,
            sub_flows,
            allowed_node_ids,
            flow_id,
            source_size,
            source_mtime_ms,
            file,
            lib,
            automation_item_id,
            handoff_id,
        ) = snapshot;
        let report_path = self.report_path(&job_id);
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();
        let ev_l = self.events.clone();
        let jid_l = job_id.clone();
        let rpath = report_path.clone();
        let log_task = tokio::spawn(async move {
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&rpath)
                .await
                .ok();
            while let Some(line) = lrx.recv().await {
                if let Some(file_h) = f.as_mut() {
                    let _ = file_h.write_all(format!("{line}\n").as_bytes()).await;
                }
                let _ = ev_l.send(LiveEvent::JobLog {
                    job_id: jid_l.clone(),
                    line,
                });
            }
        });

        let mut remote_corrupted_reason: Option<String> = None;
        let mut remote_handed_off_cache: Option<Option<PathBuf>> = None;
        let final_outcome: Result<(JobStatus, Option<i64>)> = match (job_type, result) {
            (JobType::HealthCheck, RemoteJobResult::HealthOk) => {
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Healthy, None)
                    .await;
                Ok((JobStatus::Completed, None))
            }
            (JobType::HealthCheck, RemoteJobResult::HealthCorrupted { error, confirmed }) => {
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Corrupted, Some(&error))
                    .await;
                if confirmed {
                    remote_corrupted_reason = Some(error.clone());
                }
                Err(anyhow!(error))
            }
            (JobType::HealthCheck, RemoteJobResult::Failed { error, cancelled, .. }) => {
                // Operational remote health-check failures (unreachable mount, missing binary,
                // relay failure) mark HealthStatus::Error and NEVER auto-quarantine the media.
                let health = if cancelled {
                    HealthStatus::Unscanned
                } else {
                    HealthStatus::Error
                };
                let _ = self
                    .db
                    .update_file_health(&file.id, health, Some(&error))
                    .await;
                Err(anyhow!(if cancelled {
                    format!("cancelled: {error}")
                } else {
                    error
                }))
            }
            (
                JobType::Transcode,
                RemoteJobResult::Skipped {
                    reason,
                    post_webhooks,
                    quality_metrics,
                },
            ) => {
                if let Some(qm) = quality_metrics.as_ref().and_then(QualityMetricsSummary::sanitized) {
                    let _ = self.db.set_job_quality_metrics(&job_id, &qm).await;
                }
                let _ = ltx.send(format!("[helm:server] Remote node skipped file: {reason}"));
                let _ = self
                    .db
                    .update_file_status(&file.id, FileStatus::Skipped, None)
                    .await;
                let hooks: Vec<PendingWebhook> = post_webhooks
                    .into_iter()
                    .map(|w| PendingWebhook {
                        url: w.url,
                        event_name: w.event_name,
                    })
                    .collect();
                fire_webhooks(&hooks, &ltx, &file, "skipped", source_size, None).await;
                Ok((JobStatus::Completed, Some(source_size)))
            }
            (
                JobType::Transcode,
                RemoteJobResult::TranscodeOutput {
                    target_container,
                    cache_file_name,
                    uploaded_to_relay,
                    want_stage,
                    last_command,
                    post_webhooks,
                    quality_metrics,
                    ..
                },
            ) => {
                self.finalize_remote_transcode_output(
                    &job_id,
                    storage_mode,
                    relay_upload_path.as_deref(),
                    incoming_handoff_cache_path.as_deref(),
                    flow_verify_spec.as_ref(),
                    cache_file_name.as_deref(),
                    uploaded_to_relay,
                    &target_container,
                    want_stage,
                    last_command.as_deref(),
                    quality_metrics.as_ref(),
                    &post_webhooks,
                    source_size,
                    source_mtime_ms,
                    &file,
                    &lib,
                    &ltx,
                )
                .await
            }
            (
                JobType::Transcode,
                RemoteJobResult::Handoff {
                    resume_node_id,
                    required_tags: _worker_tags,
                    require_embedded: _worker_embedded,
                    target_container,
                    working_is_modified,
                    cache_file_name,
                    uploaded_to_relay,
                    flow_variables,
                    quality_metrics,
                    error_message,
                    post_webhooks,
                },
            ) => {
                // Validate handoff boundary, routing policy, container, and media artifact strictly
                // server-side against the dispatched Flow snapshot (never trust worker claims).
                let verified_handoff: Result<(String, Vec<String>, bool, String, Option<PathBuf>, String, String)> = async {
                    let flow = flow_snapshot
                        .as_ref()
                        .ok_or_else(|| anyhow!("Remote handoff rejected: job was not dispatched with a Flow snapshot"))?;
                    let resume_node = flow
                        .graph
                        .nodes
                        .iter()
                        .find(|n| n.id == resume_node_id && n.block_type == "require_node_tag")
                        .ok_or_else(|| {
                            anyhow!(
                                "Remote handoff rejected: node '{resume_node_id}' is not a valid require_node_tag boundary in Flow '{}'",
                                flow.name
                            )
                        })?;
                    let raw_tags = resume_node
                        .config
                        .get("tags")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let server_required_tags =
                        helm_core::normalize_node_tags(vec![raw_tags.to_string()]);
                    let server_require_embedded = resume_node
                        .config
                        .get("requireEmbedded")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let canonical_container = sanitize_strict_container(&target_container)?;

                    let cache_path = if !working_is_modified {
                        None
                    } else {
                        if let Some(spec) = flow_verify_spec.as_ref() {
                            if !spec.allowed_containers.is_empty()
                                && !spec.allowed_containers.contains(&canonical_container)
                            {
                                return Err(anyhow!(
                                    "Remote handoff produced unexpected container '{canonical_container}' (expected one of {:?})",
                                    spec.allowed_containers
                                ));
                            }
                        }
                        let isolated_path: PathBuf = match storage_mode {
                            StorageMode::Relay => {
                                if !uploaded_to_relay {
                                    return Err(anyhow!(
                                        "Remote relay handoff did not upload modified working file"
                                    ));
                                }
                                relay_upload_path
                                    .clone()
                                    .ok_or_else(|| anyhow!("Remote relay handoff missing uploaded artifact"))?
                            }
                            StorageMode::Direct => {
                                let fname = resolve_direct_job_filename(
                                    &job_id,
                                    cache_file_name.as_deref().unwrap_or(""),
                                    &lib.cache_dir,
                                    incoming_handoff_cache_path.as_deref(),
                                )?;
                                let candidate = PathBuf::from(&lib.cache_dir).join(fname);
                                let meta = fs::symlink_metadata(&candidate).await.map_err(|e| {
                                    anyhow!(
                                        "Direct handoff cache file missing at {}: {e}",
                                        candidate.display()
                                    )
                                })?;
                                if meta.file_type().is_symlink() || !meta.is_file() {
                                    return Err(anyhow!(
                                        "Refusing non-regular or symlink direct handoff artifact at {}",
                                        candidate.display()
                                    ));
                                }
                                let server_owned = PathBuf::from(&lib.cache_dir).join(format!(
                                    "helm-srv-{job_id}-handoff-{}.{canonical_container}",
                                    Uuid::new_v4().simple()
                                ));
                                fs::rename(&candidate, &server_owned).await.map_err(|e| {
                                    anyhow!("Failed to isolate direct handoff artifact: {e}")
                                })?;
                                server_owned
                            }
                        };
                        let tol = flow_verify_spec
                            .as_ref()
                            .map(|s| s.duration_tolerance_pct)
                            .unwrap_or(lib.transcode_profile.duration_tolerance_pct);
                        let vp = TranscodeProfile {
                            target_container: canonical_container.clone(),
                            duration_tolerance_pct: tol,
                            duration_tolerance_secs: lib.transcode_profile.duration_tolerance_secs,
                            strip_attachments: lib.transcode_profile.strip_attachments,
                            reject_if_larger: false,
                            ..Default::default()
                        };
                        if let Err(err) =
                            verify_returned_media(&isolated_path, source_size, Path::new(&file.abs_path), &vp, flow_verify_spec.as_ref())
                                .await
                        {
                            let _ = fs::remove_file(&isolated_path).await;
                            return Err(anyhow!("Remote handoff artifact failed verification: {err}"));
                        }
                        Some(isolated_path)
                    };

                    let flow_snap_json = serde_json::to_string(flow)?;
                    let subs_snap_json = serde_json::to_string(&sub_flows)?;
                    let fid = flow_id
                        .clone()
                        .unwrap_or_else(|| flow.id.clone());
                    Ok((
                        fid,
                        server_required_tags,
                        server_require_embedded,
                        canonical_container,
                        cache_path,
                        flow_snap_json,
                        subs_snap_json,
                    ))
                }
                .await;

                match verified_handoff {
                    Ok((
                        fid,
                        server_required_tags,
                        server_require_embedded,
                        canonical_container,
                        cache_path,
                        flow_snap_json,
                        subs_snap_json,
                    )) => {
                        let sanitized_handoff_metrics = quality_metrics
                            .as_ref()
                            .and_then(QualityMetricsSummary::sanitized);
                        let cache_str = cache_path.as_ref().map(|p| p.to_string_lossy().into_owned());
                        match self
                            .db
                            .create_flow_handoff(
                                &file.id,
                                &lib.id,
                                &fid,
                                &resume_node_id,
                                server_required_tags.clone(),
                                server_require_embedded,
                                cache_str.as_deref(),
                                Some(&canonical_container),
                                working_is_modified,
                                &flow_variables,
                                automation_item_id.as_deref(),
                                Some(source_size),
                                Some(source_mtime_ms),
                                Some(&flow_snap_json),
                                Some(&subs_snap_json),
                                &allowed_node_ids,
                                sanitized_handoff_metrics.as_ref(),
                                error_message.as_deref(),
                            )
                            .await
                        {
                            Ok(_) => {
                                remote_handed_off_cache = Some(cache_path);
                                let _ = self
                                    .db
                                    .update_file_status(&file.id, FileStatus::Queued, None)
                                    .await;
                                let _ = ltx.send(format!(
                                    "[helm:server] Remote node handed off flow at '{resume_node_id}' waiting for tags [{}]{}",
                                    server_required_tags.join(", "),
                                    if server_require_embedded { " + embedded" } else { "" }
                                ));
                                let hooks: Vec<PendingWebhook> = post_webhooks
                                    .into_iter()
                                    .map(|w| PendingWebhook {
                                        url: w.url,
                                        event_name: w.event_name,
                                    })
                                    .collect();
                                fire_webhooks(&hooks, &ltx, &file, "handoff", source_size, None).await;
                                Ok((JobStatus::Completed, None))
                            }
                            Err(e) => {
                                if let Some(ref p) = cache_path {
                                    let _ = fs::remove_file(p).await;
                                }
                                Err(e)
                            }
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            (
                _,
                RemoteJobResult::Failed {
                    error,
                    cancelled,
                    quality_metrics,
                    post_webhooks,
                },
            ) => {
                if let Some(qm) = quality_metrics.as_ref().and_then(QualityMetricsSummary::sanitized) {
                    let _ = self.db.set_job_quality_metrics(&job_id, &qm).await;
                }
                if let Some(p) = &relay_upload_path {
                    let _ = fs::remove_file(p).await;
                }
                let fstatus = if cancelled {
                    FileStatus::Hold
                } else {
                    FileStatus::Error
                };
                let _ = self
                    .db
                    .update_file_status(&file.id, fstatus, Some(&error))
                    .await;
                if !post_webhooks.is_empty() {
                    let hooks: Vec<PendingWebhook> = post_webhooks
                        .into_iter()
                        .map(|w| PendingWebhook {
                            url: w.url,
                            event_name: w.event_name,
                        })
                        .collect();
                    fire_webhooks(&hooks, &ltx, &file, "failed", source_size, None).await;
                }
                Err(anyhow!(if cancelled {
                    format!("cancelled: {error}")
                } else {
                    error
                }))
            }
            _ => Err(anyhow!("Unexpected remote job result type")),
        };

        drop(ltx);
        let _ = log_task.await;

        let remote_handed_off = remote_handed_off_cache.is_some();
        match &final_outcome {
            Ok((job_status, out_size)) => {
                let _ = self.db.finish_job(&job_id, *job_status, *out_size, None).await;
                if let Some(hid) = handoff_id.as_deref() {
                    let _ = self.db.finish_flow_handoff(hid, "completed").await;
                }
                if let Some(ref old_cp) = incoming_handoff_cache_path {
                    let old_str = old_cp.to_string_lossy();
                    let still_staged = self
                        .db
                        .get_file(&file.id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|f| f.staged_cache_path)
                        .as_deref()
                        == Some(old_str.as_ref());
                    let still_handed_off = remote_handed_off_cache
                        .as_ref()
                        .and_then(|opt| opt.as_ref())
                        .is_some_and(|p| p == old_cp);
                    if !still_staged && !still_handed_off {
                        let _ = fs::remove_file(old_cp).await;
                    }
                }
                if !remote_handed_off {
                    if let Some(item_id) = automation_item_id.as_deref() {
                        let item_status = match self.db.get_file(&file.id).await.ok().flatten() {
                            Some(f) if f.status == FileStatus::Skipped => "skipped",
                            _ => "completed",
                        };
                        if let Err(e) = self
                            .db
                            .complete_automation_run_item(item_id, item_status, Some(&job_id), None)
                            .await
                        {
                            warn!(item_id, error = %e, "Failed to finalize remote automation run item");
                        }
                    }
                }
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status: *job_status,
                    output_size_bytes: *out_size,
                    error_summary: None,
                    from_automation: automation_item_id.is_some(),
                });
            }
            Err(err) => {
                let msg = err.to_string();
                let cancelled = msg.contains("cancelled");
                let status = if cancelled {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                };
                if job_type == JobType::Transcode {
                    let fstatus = if cancelled {
                        FileStatus::Hold
                    } else {
                        FileStatus::Error
                    };
                    let _ = self
                        .db
                        .update_file_status(&file.id, fstatus, Some(&msg))
                        .await;
                }
                let _ = self
                    .db
                    .finish_job(&job_id, status, None, Some(&msg))
                    .await;
                if let Some(hid) = handoff_id.as_deref() {
                    let _ = self.db.finish_flow_handoff(hid, "failed").await;
                }
                if let Some(ref old_cp) = incoming_handoff_cache_path {
                    let _ = fs::remove_file(old_cp).await;
                }
                if let Some(item_id) = automation_item_id.as_deref() {
                    let item_status = if cancelled { "cancelled" } else { "failed" };
                    if let Err(e) = self
                        .db
                        .complete_automation_run_item(item_id, item_status, Some(&job_id), Some(&msg))
                        .await
                    {
                        warn!(item_id, error = %e, "Failed to finalize failed remote automation run item");
                    }
                }
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status,
                    output_size_bytes: None,
                    error_summary: Some(msg),
                    from_automation: automation_item_id.is_some(),
                });
            }
        }

        // Clean up any unused relay upload (e.g. HealthOk, Skipped, Failed, or error) AND any
        // leftover in-flight upload part files when releasing the active job.
        let preserved_relay_file = (matches!(final_outcome, Ok((JobStatus::Staged, _)))
            || remote_handed_off)
            && storage_mode == StorageMode::Relay;
        if !preserved_relay_file {
            if let Some(p) = &relay_upload_path {
                let _ = fs::remove_file(p).await;
            }
        }

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        let (removed_job, quarantine_lease) = {
            let _state_guard = self.state_lock.lock().await;
            let removed = self.active_jobs.write().await.remove(&job_id);
            let lease = if remote_corrupted_reason.is_some() {
                self.try_reserve_busy_file_locked(&file.id, &lib.id).await
            } else {
                None
            };
            (removed, lease)
        };
        if let Some(ActiveJob {
            control: JobControl::Remote {
                in_flight_relay_parts,
                ..
            },
            ..
        }) = removed_job
        {
            for (_, part) in in_flight_relay_parts {
                let _ = fs::remove_file(&part).await;
            }
        }
        if let (Some(reason), Some(lease)) = (remote_corrupted_reason, quarantine_lease) {
            self.maybe_auto_quarantine_with_lease(&file, Some((source_size, source_mtime_ms)), &reason, lease)
                .await;
        }
        self.notify_work();
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_remote_transcode_output(
        &self,
        job_id: &str,
        storage_mode: StorageMode,
        relay_upload_path: Option<&Path>,
        incoming_handoff_cache_path: Option<&Path>,
        flow_verify_spec: Option<&FlowOutputVerificationSpec>,
        cache_file_name: Option<&str>,
        uploaded_to_relay: bool,
        target_container: &str,
        want_stage: bool,
        last_command: Option<&str>,
        quality_metrics: Option<&QualityMetricsSummary>,
        post_webhooks: &[RemoteWebhook],
        source_size: i64,
        source_mtime_ms: i64,
        file: &MediaFile,
        lib: &Library,
        ltx: &mpsc::UnboundedSender<String>,
    ) -> Result<(JobStatus, Option<i64>)> {
        // 1. Validate canonical container & staging policy server-side BEFORE touching files!
        let (canonical_container, verify_profile, effective_stage) =
            if let Some(spec) = flow_verify_spec {
                let norm_target = sanitize_strict_container(target_container)?;
                if spec.allowed_containers.is_empty()
                    || !spec.allowed_containers.contains(&norm_target)
                {
                    return Err(anyhow!(
                        "Remote Flow produced unexpected container '{norm_target}' (expected one of {:?})",
                        spec.allowed_containers
                    ));
                }
                if !want_stage && !spec.allows_replace {
                    return Err(anyhow!(
                        "Remote worker requested direct replacement, but this Flow only permits staging"
                    ));
                }
                if want_stage && !spec.allows_stage {
                    return Err(anyhow!(
                        "Remote worker requested staging, but this Flow has no reachable staging block"
                    ));
                }
                let vp = TranscodeProfile {
                    target_container: norm_target.clone(),
                    duration_tolerance_pct: spec.duration_tolerance_pct,
                    duration_tolerance_secs: lib.transcode_profile.duration_tolerance_secs,
                    strip_attachments: lib.transcode_profile.strip_attachments,
                    reject_if_larger: false,
                    ..Default::default()
                };
                (norm_target, vp, want_stage)
            } else {
                // Quick profile: ALWAYS derive container and staging policy from the server-saved
                // library assignment — never trust worker-supplied overrides.
                let is_audio_only = file.video_codec.is_none() && !file.audio_codecs.is_empty();
                let resolved_target = lib
                    .transcode_profile
                    .resolve_effective_container(is_audio_only, &file.extension);
                let canonical = sanitize_strict_container(&resolved_target)?;
                let mut vp = lib.transcode_profile.clone();
                vp.target_container = canonical.clone();
                (canonical, vp, lib.staging_mode)
            };

        // 2. Resolve & isolate the server-controlled cache output path inside `lib.cache_dir`
        let cache_output: PathBuf = match storage_mode {
            StorageMode::Relay => {
                if !uploaded_to_relay {
                    return Err(anyhow!(
                        "Remote relay node reported completion without uploading output"
                    ));
                }
                relay_upload_path
                    .map(Path::to_path_buf)
                    .ok_or_else(|| anyhow!("No relay output file was uploaded for job {job_id}"))?
            }
            StorageMode::Direct => {
                let fname = resolve_direct_job_filename(
                    job_id,
                    cache_file_name.unwrap_or(""),
                    &lib.cache_dir,
                    incoming_handoff_cache_path,
                )?;
                let candidate = PathBuf::from(&lib.cache_dir).join(fname);
                let meta = fs::symlink_metadata(&candidate).await.map_err(|e| {
                    anyhow!(
                        "Direct output file missing at {}: {e}",
                        candidate.display()
                    )
                })?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(anyhow!(
                        "Refusing non-regular or symlink direct output at {}",
                        candidate.display()
                    ));
                }
                // Move the job-owned output to a fresh server-controlled filename before
                // verification so the remote worker cannot modify it post-verification.
                let server_owned = PathBuf::from(&lib.cache_dir).join(format!(
                    "helm-srv-{job_id}-{}.{canonical_container}",
                    Uuid::new_v4().simple()
                ));
                fs::rename(&candidate, &server_owned).await.map_err(|e| {
                    anyhow!(
                        "Failed to take ownership of direct output {}: {e}",
                        candidate.display()
                    )
                })?;
                server_owned
            }
        };

        if let Some(cmd) = last_command {
            let _ = self
                .db
                .update_job_progress(job_id, 100.0, 0.0, 0.0, Some(0.0), "Verifying on server", Some(cmd))
                .await;
        }
        let sanitized_metrics = quality_metrics.and_then(QualityMetricsSummary::sanitized);
        if let Some(qm) = sanitized_metrics.as_ref() {
            let _ = self.db.set_job_quality_metrics(job_id, qm).await;
        }

        let _ = ltx.send(format!(
            "[helm:server] Verifying remote output at {} with ffprobe...",
            cache_output.display()
        ));

        let verified = match verify_returned_media(
            &cache_output, source_size, Path::new(&file.abs_path), &verify_profile, flow_verify_spec,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                self.cleanup_failed_output(&cache_output).await;
                return Err(anyhow!("Server-side output verification failed: {err}"));
            }
        };

        if self.db.get_file(&file.id).await?.is_none()
            || self.db.get_library(&lib.id).await?.is_none()
        {
            self.cleanup_failed_output(&cache_output).await;
            return Err(anyhow!(
                "File or library record was removed while remote job was running; discarding output"
            ));
        }

        let hooks: Vec<PendingWebhook> = post_webhooks
            .iter()
            .map(|w| PendingWebhook {
                url: w.url.clone(),
                event_name: w.event_name.clone(),
            })
            .collect();

        if effective_stage {
            let _ = ltx.send(format!(
                "[helm:server] Holding verified remote output at {} in Staging Queue",
                cache_output.display()
            ));
            self.stage_cache_output(
                &file.id,
                Some(job_id),
                &cache_output,
                verified.size_bytes,
                source_size,
                source_mtime_ms,
                Default::default(),
            )
            .await?;
            if sanitized_metrics.is_some() {
                let _ = self
                    .db
                    .set_file_staged_quality_metrics(&file.id, sanitized_metrics.as_ref())
                    .await;
            }
            fire_webhooks(&hooks, ltx, file, "staged", source_size, Some(verified.size_bytes)).await;
            return Ok((JobStatus::Staged, Some(verified.size_bytes)));
        }

        if let Err(err) = self
            .commit_cache_file(
                file,
                Some(job_id),
                lib,
                &cache_output,
                &canonical_container,
                verified.size_bytes,
                &verified.probe,
                source_size,
                source_mtime_ms,
                None,
                Default::default(),
            )
            .await
        {
            self.cleanup_failed_output(&cache_output).await;
            return Err(err);
        }

        let _ = ltx.send("[helm:server] Safely committed verified remote output".to_string());
        fire_webhooks(
            &hooks,
            ltx,
            file,
            "completed",
            source_size,
            Some(verified.size_bytes),
        )
        .await;
        Ok((JobStatus::Completed, Some(verified.size_bytes)))
    }
}

/// The worker verifies its exact per-step mapping. Independently check the returned file
/// against the server's source and immutable dispatch policy, including relay handoffs.
async fn verify_returned_media(
    path: &Path,
    size: i64,
    source_path: &Path,
    profile: &TranscodeProfile,
    flow: Option<&FlowOutputVerificationSpec>,
) -> Result<helm_media::VerifiedOutput> {
    let source = probe_file(source_path).await?;
    let Some(spec) = flow else {
        let tracks = TrackProcessingPlan::default();
        return OutputPlan::new(&source, profile, &tracks)?.verify(path, size).await;
    };

    let verified = verify_output_file(path, size, source.duration_secs, profile).await?;
    spec.return_checks.verify(&source, &verified.probe, &profile.target_container, profile.strip_attachments)?;
    Ok(verified)
}

fn sanitize_strict_container(raw: &str) -> Result<String> {
    let ext = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 10 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(anyhow!(
            "Invalid output container extension '{raw}': must be 1–10 ASCII alphanumeric characters"
        ));
    }
    Ok(ext)
}

fn resolve_direct_job_filename<'a>(
    job_id: &str,
    raw: &'a str,
    cache_dir: &str,
    incoming_handoff_cache_path: Option<&Path>,
) -> Result<&'a str> {
    let fname = raw.trim();
    if let Some(orig) = incoming_handoff_cache_path {
        if let Some(orig_name) = orig.file_name().and_then(|n| n.to_str()) {
            if !fname.is_empty()
                && fname == orig_name
                && !fname.contains('/')
                && !fname.contains('\\')
                && !fname.contains(':')
                && !fname.contains('\0')
                && !fname.contains("..")
                && Path::new(cache_dir).join(fname) == orig
            {
                return Ok(fname);
            }
        }
    }
    validate_direct_job_filename(job_id, raw)
}

fn validate_direct_job_filename<'a>(job_id: &str, raw: &'a str) -> Result<&'a str> {
    let fname = raw.trim();
    if fname.is_empty()
        || fname.contains('/')
        || fname.contains('\\')
        || fname.contains(':')
        || fname.contains('\0')
        || fname.contains("..")
    {
        return Err(anyhow!("Remote direct node returned invalid cache filename"));
    }
    let comps: Vec<_> = Path::new(fname).components().collect();
    if comps.len() != 1 || !matches!(comps[0], std::path::Component::Normal(_)) {
        return Err(anyhow!("Remote direct node cache filename must be a single basename"));
    }
    let expected_dot = format!("helm-{job_id}.");
    let expected_dash = format!("helm-{job_id}-");
    if !fname.starts_with(&expected_dot) && !fname.starts_with(&expected_dash) {
        return Err(anyhow!(
            "Remote direct node cache filename '{fname}' is not owned by job '{job_id}'"
        ));
    }
    Ok(fname)
}

fn profile_node_has_required_tools(profile: &TranscodeProfile, caps: &NodeCapabilities) -> bool {
    if caps.ffprobe_version.is_none() {
        return false;
    }
    if profile.audio_policy.enabled && caps.ffmpeg_version.is_none() {
        return false;
    }
    match profile.engine {
        MediaEngine::Ffmpeg => caps.ffmpeg_version.is_some(),
        MediaEngine::Handbrake => caps.handbrake_version.is_some(),
        MediaEngine::Mkvtoolnix => caps.mkvmerge_version.is_some(),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Inspect path accessibility locally (used both for the embedded node and by remote agents
/// answering `ServerToNodeMsg::TestPathMappings`).
pub async fn evaluate_local_path_checks(
    server_paths: &[String],
    mappings: Option<&[PathMapping]>,
) -> Vec<PathMappingCheckItem> {
    let mut out = Vec::with_capacity(server_paths.len());
    for sp in server_paths {
        let mapped = match mappings {
            Some(m) => translate_path(sp, m),
            None => Some(sp.clone()),
        };
        let Some(local_str) = mapped else {
            out.push(PathMappingCheckItem {
                server_path: sp.clone(),
                mapped_path: None,
                exists: false,
                readable: false,
                writable: false,
                error: Some("No path mapping matched this server prefix".to_string()),
            });
            continue;
        };

        let p = PathBuf::from(&local_str);
        match fs::metadata(&p).await {
            Ok(meta) => {
                let readable = if meta.is_dir() {
                    fs::read_dir(&p).await.is_ok()
                } else {
                    fs::File::open(&p).await.is_ok()
                };
                let writable = if meta.is_dir() {
                    let probe_file = p.join(format!(".helm-write-test-{}", Uuid::new_v4().simple()));
                    match fs::File::create(&probe_file).await {
                        Ok(_) => {
                            let _ = fs::remove_file(&probe_file).await;
                            true
                        }
                        Err(_) => false,
                    }
                } else {
                    !meta.permissions().readonly()
                };
                out.push(PathMappingCheckItem {
                    server_path: sp.clone(),
                    mapped_path: Some(local_str),
                    exists: true,
                    readable,
                    writable,
                    error: if !readable {
                        Some("Path exists but is not readable".to_string())
                    } else {
                        None
                    },
                });
            }
            Err(e) => {
                out.push(PathMappingCheckItem {
                    server_path: sp.clone(),
                    mapped_path: Some(local_str),
                    exists: false,
                    readable: false,
                    writable: false,
                    error: Some(format!("Path unreachable: {e}")),
                });
            }
        }
    }
    out
}

async fn fire_webhooks(
    hooks: &[PendingWebhook],
    ltx: &mpsc::UnboundedSender<String>,
    file: &MediaFile,
    outcome: &str,
    original_size_bytes: i64,
    output_size_bytes: Option<i64>,
) {
    for h in hooks {
        let payload = serde_json::json!({
            "fileId": file.id,
            "fileName": file.file_name,
            "libraryId": file.library_id,
            "outcome": outcome,
            "originalSizeBytes": original_size_bytes,
            "outputSizeBytes": output_size_bytes,
        });
        match send_webhook(&h.url, &h.event_name, payload).await {
            Ok(()) => {
                let _ = ltx.send(format!("[helm:webhook] Sent '{}' to {}", h.event_name, h.url));
            }
            Err(err) => {
                let _ = ltx.send(format!("[helm:webhook] Warning: failed to notify {}: {err}", h.url));
            }
        }
    }
}

async fn snapshot_source_identity(path: &Path) -> Result<(i64, i64)> {
    let meta = fs::metadata(path).await?;
    let size = meta.len() as i64;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Ok((size, mtime_ms))
}

fn compute_relative_path(path: &Path, roots: &[String]) -> String {
    for root in roots {
        if let Ok(rel) = path.strip_prefix(root) {
            return rel.to_string_lossy().to_string();
        }
    }
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string()
}

async fn remove_file_if_exists(path: &Path) -> bool {
    match fs::remove_file(path).await {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => {
            warn!(
                path = %path.display(),
                error = %err,
                "Failed to remove cached file; keeping DB reference for retry"
            );
            false
        }
    }
}

async fn verify_existing_regular_file_under_roots(path: &Path, roots: &[PathBuf]) -> bool {
    let p = path.to_path_buf();
    let allowed = roots.to_vec();
    tokio::task::spawn_blocking(move || {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            return false;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        let Ok(canon_file) = std::fs::canonicalize(&p) else {
            return false;
        };
        allowed.iter().any(|r| {
            std::fs::canonicalize(r)
                .map(|cr| canon_file.starts_with(&cr))
                .unwrap_or(false)
        })
    })
    .await
    .unwrap_or(false)
}

fn classify_quarantine_fs_err(err: anyhow::Error) -> WorkerOpError {
    let msg = err.to_string();
    if msg.contains("already exists") {
        WorkerOpError::Conflict(msg)
    } else if msg.contains("missing at") || msg.contains("No such file") {
        WorkerOpError::NotFound(msg)
    } else if msg.contains("outside") || msg.contains("symlink") || msg.contains("Refusing") {
        WorkerOpError::BadRequest(msg)
    } else {
        WorkerOpError::Internal(err)
    }
}

pub fn current_schedule_slot_and_tz() -> (usize, String) {
    let now = chrono::Local::now();
    let day = now.weekday().num_days_from_sunday() as usize;
    let hour = now.hour() as usize;
    let tz = now.format("UTC%:z").to_string();
    (day * 24 + hour, tz)
}

pub fn is_within_schedule(schedule: &[bool]) -> bool {
    if schedule.len() != 168 {
        return true;
    }
    let (idx, _) = current_schedule_slot_and_tz();
    schedule.get(idx).copied().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preferred_queue_is_fleet_wide_and_skips_disabled_pools() -> Result<()> {
        use serde_json::{from_value, json};
        for prefer_health in [true, false] {
            let dir = tempfile::tempdir()?;
            let db = Database::connect(&dir.path().join("db")).await?;
            let workers = WorkerManager::new(
                db.clone(),
                broadcast::channel(32).0,
                dir.path().to_owned(),
                "test".into(),
            )
            .await?;
            db.update_node(
                EMBEDDED_NODE_ID,
                UpdateNodeRequest {
                    paused: Some(true),
                    ..Default::default()
                },
            )
            .await?;
            let lib = db.create_library(from_value(json!({
                    "name": "Queue", "sourcePaths": [dir.path().join("media")],
                    "cacheDir": dir.path().join("cache"), "healthCheckMode": "quick",
                    "transcodeProfile": TranscodeProfile { enabled: true, hw_accel: HwAccelPreference::Cpu, ..Default::default() }
                }))?).await?;
            fs::create_dir_all(&lib.source_paths[0]).await?;
            for i in 0..3 {
                let name = format!("{i}.mkv");
                let path = Path::new(&lib.source_paths[0]).join(&name);
                fs::write(&path, b"sample").await?;
                let (size_bytes, mtime_ms) = snapshot_source_identity(&path).await?;
                db.upsert_scanned_file(helm_db::UpsertScannedFile {
                    library_id: lib.id.clone(),
                    abs_path: path.to_string_lossy().into_owned(),
                    relative_path: name.clone(),
                    file_name: name,
                    extension: "mkv".into(),
                    size_bytes,
                    mtime_ms,
                    initial_status: FileStatus::Queued,
                    initial_health_status: HealthStatus::Queued,
                    container: Some("matroska".into()),
                    video_codec: Some("h264".into()),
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
                .await?;
            }
            let token = db
                .create_enrollment_token(CreateEnrollmentTokenRequest {
                    label: "Preference test".into(),
                    max_uses: Some(2),
                    expires_in_hours: Some(1),
                })
                .await?;
            let mut nodes = Vec::new();
            // The fallback-only worker is deliberately considered first.
            for (i, health) in [!prefer_health, prefer_health].into_iter().enumerate() {
                let (node, _, rx, _, _) = workers
                    .authenticate_and_register_remote_node(
                        None,
                        format!("Node {i}"),
                        token.token.clone(),
                        "linux".into(),
                        "x86_64".into(),
                        "test".into(),
                        StorageMode::Relay,
                        NodeCapabilities {
                            ffmpeg_version: Some("test".into()),
                            ffprobe_version: Some("test".into()),
                            ..Default::default()
                        },
                    )
                    .await?;
                db.update_node(
                    &node.id,
                    UpdateNodeRequest {
                        priority: Some(10 - i as i32),
                        worker_limits: Some(WorkerLimitsPatch {
                            transcode_cpu: Some(u32::from(!health)),
                            transcode_gpu: Some(0),
                            health_check: Some(u32::from(health)),
                            health_check_gpu: Some(0),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .await?;
                nodes.push((node.id, rx));
            }
            let preference = if prefer_health {
                "health_check"
            } else {
                "transcode"
            };
            db.set_setting("queue_priority", &json!(preference)).await?;
            workers.dispatch_tick().await?;
            assert!(
                matches!(nodes[1].1.try_recv(), Ok(ServerToNodeMsg::AssignJob { .. })),
                "{preference}"
            );
            workers.dispatch_tick().await?;
            assert!(
                nodes[0].1.try_recv().is_err(),
                "occupied preferred pool still has a backlog"
            );
            db.update_node(
                &nodes[1].0,
                UpdateNodeRequest {
                    worker_limits: Some(WorkerLimitsPatch {
                        transcode_cpu: Some(0),
                        health_check: Some(0),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
            workers.dispatch_tick().await?;
            assert!(
                matches!(nodes[0].1.try_recv(), Ok(ServerToNodeMsg::AssignJob { .. })),
                "{preference}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejected_flow_batch_yields_to_other_libraries_between_ticks() -> Result<()> {
        use serde_json::{from_value, json};

        let dir = tempfile::tempdir()?;
        let db = Database::connect(&dir.path().join("db")).await?;
        let workers = WorkerManager::new(
            db.clone(),
            broadcast::channel(32).0,
            dir.path().to_owned(),
            "test".into(),
        )
        .await?;
        let flow = db
            .create_flow(from_value(json!({
                "name": "Skip",
                "graph": {
                    "nodes": [
                        {"id":"in","blockType":"input_file","label":"Input","position":{"x":0,"y":0}},
                        {"id":"skip","blockType":"stop_skip","label":"Skip","position":{"x":1,"y":0}}
                    ],
                    "edges": [{"id":"out","source":"in","target":"skip","sourceHandle":"out"}]
                }
            }))?)
            .await?;
        let blocked = db
            .create_library(from_value(json!({
                "name":"Manual", "sourcePaths":[dir.path().join("manual")],
                "cacheDir":dir.path().join("cache"), "paused":true, "stagingMode":true,
                "transcodeProfile":TranscodeProfile::bilingual_episode()
            }))?)
            .await?;
        let normal = db
            .create_library(from_value(json!({
                "name":"Normal", "sourcePaths":[dir.path().join("normal")],
                "cacheDir":dir.path().join("cache"), "flowId":flow.id, "healthCheckMode":"off"
            }))?)
            .await?;
        let automation = db
            .create_automation(from_value(json!({
                "name":"Scheduled", "triggerType":"manual", "actionType":"run_flow",
                "targetLibraryIds":[blocked.id], "flowId":flow.id
            }))?)
            .await?;

        let mut files = Vec::new();
        for i in 0..34 {
            let lib = if i == 33 { &normal } else { &blocked };
            let name = format!("{i}.mkv");
            let path = Path::new(&lib.source_paths[0]).join(&name);
            fs::create_dir_all(path.parent().unwrap()).await?;
            fs::write(&path, b"sample").await?;
            let (size_bytes, mtime_ms) = snapshot_source_identity(&path).await?;
            let (file, _) = db
                .upsert_scanned_file(helm_db::UpsertScannedFile {
                    library_id: lib.id.clone(),
                    abs_path: path.to_string_lossy().into_owned(),
                    relative_path: name.clone(),
                    file_name: name,
                    extension: "mkv".into(),
                    size_bytes,
                    mtime_ms,
                    initial_status: FileStatus::Queued,
                    initial_health_status: HealthStatus::Healthy,
                    container: Some("matroska".into()),
                    video_codec: Some("h264".into()),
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
                .await?;
            files.push(file);
        }
        let normal_file = files.pop().unwrap();
        db.create_automation_run_with_items(
            &automation.id,
            "manual",
            "test",
            &flow.id,
            &[blocked.id],
            &[],
            "queued",
            &files,
        )
        .await?;

        // Drive the scheduler directly so the number of rejected items is observable
        // without relying on wall-clock delays or racing the background loop.
        workers.dispatch_tick().await?;
        let mut pending = db.list_queued_automation_run_items(100).await?.len();
        assert!(
            (17..33).contains(&pending),
            "pending after one tick: {pending}"
        );
        assert_eq!(
            db.list_jobs(10, None, Some(&normal_file.id)).await?.len(),
            1
        );
        drop(tokio::time::timeout(Duration::from_secs(1), workers.lock_state()).await?);
        while pending > 0 {
            tokio::time::timeout(Duration::from_secs(1), workers.wake.notified()).await?;
            workers.dispatch_tick().await?;
            let remaining = db.list_queued_automation_run_items(100).await?.len();
            assert!(remaining < pending && pending - remaining <= 16);
            pending = remaining;
        }
        let runs = db.list_automation_runs(Some(&automation.id), 1).await?;
        assert_eq!(runs[0].status, "error");
        assert_eq!(runs[0].failed_files, 33);
        assert_eq!(db.list_jobs(100, None, None).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn successful_direct_edit_records_edit_and_completes_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::connect(&dir.path().join("db")).await?;
        let workers = WorkerManager::new(
            db.clone(),
            broadcast::channel(32).0,
            dir.path().to_owned(),
            "test".into(),
        )
        .await?;
        let caps = workers.capabilities().await;
        if caps.mkvpropedit_version.is_none() {
            return Ok(());
        }
        let media = dir.path().join("media");
        fs::create_dir(&media).await?;
        let path = media.join("clip.mkv");
        let status = tokio::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:duration=0.5",
                "-c:v",
                "mpeg4",
                "-metadata",
                "title=Remove this title",
            ])
            .arg(&path)
            .status()
            .await?;
        assert!(status.success());
        let flow = db.create_flow(serde_json::from_value(serde_json::json!({
            "name": "Direct edit",
            "graph": {
                "nodes": [
                    {"id":"a","blockType":"input_file","label":"Input","position":{"x":0,"y":0}},
                    {"id":"b","blockType":"mkvpropedit_edit","label":"Edit","position":{"x":100,"y":0},
                     "config":{"editMode":"in_place_source","segmentTitleMode":"delete"}}
                ],
                "edges": [{"id":"e","source":"a","target":"b","sourceHandle":"out"}]
            }
        }))?).await?;
        let lib = db
            .create_library(serde_json::from_value(serde_json::json!({
                "name": "Direct edit", "sourcePaths": [media], "cacheDir": dir.path().join("cache"),
                "stagingMode": false, "flowId": flow.id
            }))?)
            .await?;
        let (size_bytes, mtime_ms) = snapshot_source_identity(&path).await?;
        let probe = probe_file(&path).await?;
        let (file, _) = db
            .upsert_scanned_file(helm_db::UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: path.to_string_lossy().into_owned(),
                relative_path: "clip.mkv".into(),
                file_name: "clip.mkv".into(),
                extension: "mkv".into(),
                size_bytes,
                mtime_ms,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Healthy,
                container: probe.container,
                video_codec: probe.video_codec,
                video_width: probe.video_width,
                video_height: probe.video_height,
                video_bit_depth: probe.video_bit_depth,
                hdr_format: probe.hdr_format,
                audio_codecs: probe.audio_codecs,
                subtitle_codecs: probe.subtitle_codecs,
                duration_secs: probe.duration_secs,
                bitrate_bps: probe.bitrate_bps,
                probe_json: Some(probe.raw_json),
            })
            .await?;
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let (status, _, _) = workers
            .run_transcode_pipeline(
                "direct-edit",
                &file,
                &lib,
                Some(&flow),
                &HashMap::new(),
                &lib.transcode_profile,
                &caps,
                &[],
                None,
                None,
                mpsc::unbounded_channel().0,
                mpsc::unbounded_channel().0,
                cancel_rx,
            )
            .await?;
        assert_eq!(status, JobStatus::Completed);
        assert_eq!(
            db.get_file(&file.id).await?.unwrap().status,
            FileStatus::Completed
        );
        let report = db.storage_report(None, None, None, None).await?;
        assert_eq!(report.changes, 1);
        assert_eq!(report.history[0].kind, "edit");
        assert_eq!(
            report.space_saved_bytes,
            size_bytes - fs::metadata(path).await?.len() as i64
        );
        Ok(())
    }

    #[tokio::test]
    async fn returned_quick_and_flow_outputs_must_include_the_source_font() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mkv");
        let returned = dir.path().join("returned.mkv");
        std::fs::write(dir.path().join("font.ttf"), b"sample font").unwrap();
        for with_font in [true, false] {
            let mut cmd = tokio::process::Command::new("ffmpeg");
            cmd.current_dir(dir.path()).args([
                "-v", "error", "-f", "lavfi", "-i", "color=size=32x32:duration=0.5", "-c:v", "mpeg4",
            ]);
            if with_font {
                cmd.args(["-attach", "font.ttf", "-metadata:s:t", "mimetype=application/x-truetype-font"]);
            }
            let path = if with_font { &source } else { &returned };
            assert!(cmd.arg(path).status().await.unwrap().success());
        }
        let bytes = std::fs::read(&source).unwrap();
        let profile = TranscodeProfile {
            target_codec: "copy".into(),
            reject_if_larger: false,
            duration_tolerance_secs: Some(1.0),
            ..Default::default()
        };
        let spec = helm_flow::flow_output_verification_spec(&FlowGraph { nodes: vec![], edges: vec![] });
        for flow in [None, Some(&spec)] {
            let err = verify_returned_media(&returned, bytes.len() as i64, &source, &profile, flow)
                .await.unwrap_err();
            assert!(err.to_string().contains("font.ttf"), "{err}");
            verify_returned_media(&source, bytes.len() as i64, &source, &profile, flow).await.unwrap();
            let mp4 = TranscodeProfile {
                target_container: "mp4".into(),
                strip_attachments: true,
                ..profile.clone()
            };
            let err = verify_returned_media(&returned, bytes.len() as i64, &source, &mp4, flow)
                .await.unwrap_err();
            assert!(err.to_string().contains("Container mismatch"), "{err}");
        }
        assert_eq!(std::fs::read(source).unwrap(), bytes);
    }

    #[test]
    fn sanitize_strict_container_blocks_traversal_and_separators() {
        assert_eq!(sanitize_strict_container(".MKV").unwrap(), "mkv");
        assert_eq!(sanitize_strict_container("mp4").unwrap(), "mp4");
        assert!(sanitize_strict_container("mkv/../../escaped.mkv").is_err());
        assert!(sanitize_strict_container(r"mkv\..\escaped.mkv").is_err());
        assert!(sanitize_strict_container("D:mkv").is_err());
        assert!(sanitize_strict_container("").is_err());
        assert!(sanitize_strict_container("a.b").is_err());
    }

    #[test]
    fn validate_direct_job_filename_enforces_job_ownership_and_basename() {
        assert_eq!(
            validate_direct_job_filename("job123", "helm-job123.mkv").unwrap(),
            "helm-job123.mkv"
        );
        assert_eq!(
            validate_direct_job_filename("job123", "helm-job123-s4-abc.mp4").unwrap(),
            "helm-job123-s4-abc.mp4"
        );
        // Reject another job's file, Windows drive-relative paths, and path separators
        assert!(validate_direct_job_filename("job123", "helm-other.mkv").is_err());
        assert!(validate_direct_job_filename("job123", "D:helm-job123.mkv").is_err());
        assert!(validate_direct_job_filename("job123", "../helm-job123.mkv").is_err());
        assert!(validate_direct_job_filename("job123", "sub/helm-job123.mkv").is_err());
    }

    #[test]
    fn resolve_direct_job_filename_accepts_unchanged_resumed_handoff_cache_only() {
        let cache_dir = "/srv/helm-cache";
        let orig = PathBuf::from("/srv/helm-cache/helm-srv-prevjob-handoff-abc123.mkv");
        assert_eq!(
            resolve_direct_job_filename(
                "job999",
                "helm-srv-prevjob-handoff-abc123.mkv",
                cache_dir,
                Some(&orig),
            )
            .unwrap(),
            "helm-srv-prevjob-handoff-abc123.mkv"
        );
        // Reject any other filename not owned by job999
        assert!(resolve_direct_job_filename(
            "job999",
            "helm-srv-other-handoff-xyz.mkv",
            cache_dir,
            Some(&orig),
        )
        .is_err());
        // Reject if incoming path is outside lib.cache_dir
        let outside = PathBuf::from("/etc/helm-srv-prevjob-handoff-abc123.mkv");
        assert!(resolve_direct_job_filename(
            "job999",
            "helm-srv-prevjob-handoff-abc123.mkv",
            cache_dir,
            Some(&outside),
        )
        .is_err());
        // Still accepts fresh job-owned filenames
        assert_eq!(
            resolve_direct_job_filename("job999", "helm-job999-s2-new.mkv", cache_dir, Some(&orig))
                .unwrap(),
            "helm-job999-s2-new.mkv"
        );
    }
}
