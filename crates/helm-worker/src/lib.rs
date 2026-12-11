pub mod agent;
pub mod telemetry;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use chrono::{Datelike, Duration as ChronoDuration, Timelike, Utc};
use helm_core::*;
use helm_db::{generate_secret_token, hash_secret_token, Database};
use helm_flow::{
    collect_sub_flow_snapshots, dispatch_integration, execute_flow_with_context,
    flow_node_has_required_tools_with_subflows, flow_output_verification_spec_with_subflows,
    flow_requires_embedded_node_with_subflows, flow_uses_gpu_with_subflows,
    sanitize_integration_error, send_webhook, FlowExecutionOutcome, FlowOutputVerificationSpec,
    FlowRuntimeContext, PendingIntegration, PendingWebhook,
};
use helm_media::{
    build_transcode_command, compute_destination_path, detect_capabilities, probe_file,
    profile_uses_gpu, replace_file_safely, run_health_check, run_transcode, verify_output_file,
};
use sysinfo::System;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex, MutexGuard, Notify, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::telemetry::query_gpu_metrics;

pub const EMBEDDED_NODE_ID: &str = "embedded-local";
pub const REMOTE_JOB_LEASE_SECS: u64 = 60;
pub const REMOTE_NODE_STALE_SECS: u64 = 35;

enum JobControl {
    Embedded {
        cancel_tx: watch::Sender<bool>,
    },
    Remote {
        session_id: u64,
        storage_mode: StorageMode,
        relay_token_hash: Option<String>,
        relay_upload_path: Option<PathBuf>,
        in_flight_relay_parts: HashMap<String, PathBuf>,
        flow_verify_spec: Option<FlowOutputVerificationSpec>,
        source_size_bytes: i64,
        source_mtime_ms: i64,
        lease_expires_at: Instant,
        last_progress_db: Instant,
        file: MediaFile,
        lib: Library,
    },
}

struct ActiveJob {
    node_id: String,
    file_id: String,
    library_id: String,
    job_type: JobType,
    uses_gpu: bool,
    finalizing: bool,
    control: JobControl,
}

struct RemoteNodeSession {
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

#[derive(Clone)]
pub struct WorkerManager {
    db: Database,
    events: broadcast::Sender<LiveEvent>,
    data_dir: PathBuf,
    version: String,
    active_jobs: Arc<RwLock<HashMap<String, ActiveJob>>>,
    remote_nodes: Arc<RwLock<HashMap<String, RemoteNodeSession>>>,
    next_session_id: Arc<AtomicU64>,
    busy_files: Arc<StdMutex<HashMap<String, String>>>,
    state_lock: Arc<Mutex<()>>,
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
        fs::create_dir_all(data_dir.join("reports")).await?;
        let _ = db.mark_all_remote_nodes_offline().await;

        let mut caps = detect_capabilities().await;
        let mut sys = System::new();
        sys.refresh_memory();
        caps.total_memory_bytes = sys.total_memory();

        let existing = db.get_node(EMBEDDED_NODE_ID).await?;
        let hostname = System::host_name().unwrap_or_else(|| "local-host".to_string());

        let node = NodeRecord {
            id: EMBEDDED_NODE_ID.to_string(),
            name: existing
                .as_ref()
                .map(|n| n.name.clone())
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
            path_mappings: existing
                .as_ref()
                .map(|n| n.path_mappings.clone())
                .unwrap_or_default(),
            allowed_library_ids: existing
                .as_ref()
                .map(|n| n.allowed_library_ids.clone())
                .unwrap_or_default(),
            paused: existing.as_ref().map(|n| n.paused).unwrap_or(false),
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

        Ok(Self {
            db,
            events,
            data_dir,
            version,
            active_jobs: Arc::new(RwLock::new(HashMap::new())),
            remote_nodes: Arc::new(RwLock::new(HashMap::new())),
            next_session_id: Arc::new(AtomicU64::new(1)),
            busy_files: Arc::new(StdMutex::new(HashMap::new())),
            state_lock: Arc::new(Mutex::new(())),
            capabilities: Arc::new(RwLock::new(caps)),
            wake: Arc::new(Notify::new()),
        })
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

    pub async fn acquire_file_lease(&self, file_id: &str) -> Result<FileLeaseGuard> {
        let _guard = self.state_lock.lock().await;
        if self.is_file_active(file_id).await {
            return Err(anyhow!(
                "File is currently owned by an active worker or operation; try again once it finishes"
            ));
        }
        let mut library_id = String::new();
        if let Some(f) = self.db.get_file(file_id).await? {
            if f.status == FileStatus::Processing {
                return Err(anyhow!(
                    "File is currently being processed by an active worker"
                ));
            }
            library_id = f.library_id;
        }
        let mut busy = self
            .busy_files
            .lock()
            .map_err(|_| anyhow!("busy_files lock poisoned"))?;
        if busy.contains_key(file_id) {
            return Err(anyhow!("File is currently locked by another operation"));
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
                if !node.allowed_library_ids.is_empty()
                    && !node.allowed_library_ids.iter().any(|id| id == &lib.id)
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
            let _ = session.tx.send(ServerToNodeMsg::ConfigUpdate {
                worker_limits: node.worker_limits.clone(),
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
                let _ = session.tx.send(ServerToNodeMsg::CancelJob {
                    job_id: job_id.to_string(),
                });
                return true;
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
        let mgr_tel = self.clone();
        tokio::spawn(async move {
            mgr_tel.telemetry_loop().await;
        });

        let mgr_disp = self.clone();
        tokio::spawn(async move {
            mgr_disp.dispatch_loop().await;
        });

        let mgr_reap = self.clone();
        tokio::spawn(async move {
            mgr_reap.lease_reaper_loop().await;
        });
    }

    async fn telemetry_loop(&self) {
        let mut sys = System::new_all();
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

            let metrics = NodeMetrics {
                cpu_usage_pct,
                memory_used_bytes,
                memory_total_bytes,
                gpu_usage_pct,
                gpu_vram_used_mb,
                gpu_vram_total_mb,
                active_workers,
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
        // Hold state_lock across DB claim + active_jobs registration so HTTP mutations/deletions
        // can NEVER race with a worker claiming a file or library.
        let _state_guard = self.state_lock.lock().await;

        let libraries = self.db.list_libraries().await?;
        let active_libs: HashMap<String, Library> = libraries
            .into_iter()
            .filter(|lib| !lib.paused && is_within_schedule(&lib.schedule))
            .map(|lib| (lib.id.clone(), lib))
            .collect();

        if active_libs.is_empty() {
            return Ok(());
        }

        let global_queue_order = self.db.get_global_queue_order().await?;

        // Snapshot all referenced flows and their transitive sub-flows ONCE under state_lock so
        // concurrent flow edits cannot switch a reserved CPU slot into a GPU encode (or vice versa)
        // on any node.
        let mut flow_snapshots: HashMap<String, (FlowRecord, HashMap<String, FlowRecord>)> =
            HashMap::new();
        let has_any_flow = active_libs
            .values()
            .any(|l| l.flow_id.as_deref().is_some_and(|s| !s.trim().is_empty()));
        if has_any_flow {
            let all_flows: HashMap<String, FlowRecord> = self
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
        nodes.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| b.is_embedded.cmp(&a.is_embedded))
                .then_with(|| a.name.cmp(&b.name))
        });

        let embedded_caps = self.capabilities.read().await.clone();

        for node in nodes {
            if node.paused || node.status != "online" {
                continue;
            }
            if !node.is_embedded && !self.remote_nodes.read().await.contains_key(&node.id) {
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
                    if !node.allowed_library_ids.is_empty()
                        && !node.allowed_library_ids.iter().any(|id| id == *lid)
                    {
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

            if node_libs.is_empty() {
                continue;
            }

            // Count active slots owned by THIS node
            let (mut running_cpu, mut running_gpu, mut running_health) = {
                let guard = self.active_jobs.read().await;
                let mut c = 0u32;
                let mut g = 0u32;
                let mut h = 0u32;
                for j in guard.values().filter(|j| j.node_id == node.id) {
                    match j.job_type {
                        JobType::HealthCheck => h += 1,
                        JobType::Transcode => {
                            if j.uses_gpu {
                                g += 1;
                            } else {
                                c += 1;
                            }
                        }
                    }
                }
                (c, g, h)
            };

            // 1. Health checks for this node (only when FFmpeg & ffprobe are installed)
            let can_health =
                node_caps.ffmpeg_version.is_some() && node_caps.ffprobe_version.is_some();
            let health_libs: Vec<(String, i32, QueueOrder)> = if can_health {
                node_libs
                    .values()
                    .filter(|l| l.health_check_mode != HealthCheckMode::Off)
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

            while running_health < node.worker_limits.health_check && !health_libs.is_empty() {
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_health_file_ordered(&health_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    if node.is_embedded {
                        self.spawn_health_job(file, lib).await?;
                        running_health += 1;
                    } else if self.spawn_remote_health_job(&node, file, lib).await? {
                        running_health += 1;
                    } else {
                        break;
                    }
                }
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
                                if !flow_node_has_required_tools_with_subflows(
                                    &flow.graph,
                                    subs,
                                    &node_caps,
                                ) {
                                    continue;
                                }
                                flow_uses_gpu_with_subflows(&flow.graph, subs, &node_caps)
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

            while running_gpu < node.worker_limits.transcode_gpu && !gpu_libs.is_empty() {
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_transcode_file_ordered(&gpu_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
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
                            true,
                        )
                        .await?;
                        running_gpu += 1;
                    } else if self
                        .spawn_remote_transcode_job(&node, file, lib, flow_snap, sub_flows, true)
                        .await?
                    {
                        running_gpu += 1;
                    } else {
                        break;
                    }
                }
            }

            while running_cpu < node.worker_limits.transcode_cpu && !cpu_libs.is_empty() {
                let exclude = self.locked_file_ids().await;
                let Some(file) = self
                    .db
                    .claim_next_transcode_file_ordered(&cpu_libs, &exclude)
                    .await?
                else {
                    break;
                };
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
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
                            false,
                        )
                        .await?;
                        running_cpu += 1;
                    } else if self
                        .spawn_remote_transcode_job(&node, file, lib, flow_snap, sub_flows, false)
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

    async fn spawn_health_job(&self, file: MediaFile, lib: Library) -> Result<()> {
        let job_id = Uuid::new_v4().to_string();
        let report_path = self.report_path(&job_id);
        let job = Job {
            id: job_id.clone(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::HealthCheck,
            engine: MediaEngine::Ffmpeg,
            node_id: EMBEDDED_NODE_ID.to_string(),
            worker_slot: "health".to_string(),
            status: JobStatus::Running,
            priority: lib.priority,
            progress_pct: 0.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: format!("Health check ({:?})", lib.health_check_mode),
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
                node_id: EMBEDDED_NODE_ID.to_string(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::HealthCheck,
                uses_gpu: false,
                finalizing: false,
                control: JobControl::Embedded { cancel_tx },
            },
        );
        let _ = self.events.send(LiveEvent::JobStarted { job });

        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.execute_health_job(job_id, file, lib, report_path, cancel_rx)
                .await;
        });

        Ok(())
    }

    async fn execute_health_job(
        &self,
        job_id: String,
        file: MediaFile,
        lib: Library,
        report_path: PathBuf,
        cancel_rx: watch::Receiver<bool>,
    ) {
        let (ptx, mut prx) = mpsc::unbounded_channel::<helm_media::RunProgress>();
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();

        let db_p = self.db.clone();
        let ev_p = self.events.clone();
        let jid_p = job_id.clone();
        let fid_p = file.id.clone();
        let prog_task = tokio::spawn(async move {
            let mut last_db = Instant::now() - Duration::from_secs(5);
            while let Some(p) = prx.recv().await {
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

        let result = run_health_check(
            Path::new(&file.abs_path),
            lib.health_check_mode,
            file.duration_secs,
            ptx,
            ltx,
            cancel_rx,
        )
        .await;

        let _ = prog_task.await;
        let _ = log_task.await;

        match result {
            Ok(()) => {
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
                // Leave cancelled health checks unscanned (stopped) so they do not auto-restart
                let health = if cancelled {
                    HealthStatus::Unscanned
                } else {
                    HealthStatus::Corrupted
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
                    error_summary: Some(msg),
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
    async fn spawn_transcode_job(
        &self,
        file: MediaFile,
        lib: Library,
        flow_snapshot: Option<FlowRecord>,
        sub_flows: HashMap<String, FlowRecord>,
        caps: NodeCapabilities,
        uses_gpu: bool,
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
            current_step: "Preparing transcode".to_string(),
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
                node_id: EMBEDDED_NODE_ID.to_string(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::Transcode,
                uses_gpu,
                finalizing: false,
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
                report_path,
                cancel_rx,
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
        report_path: PathBuf,
        cancel_rx: watch::Receiver<bool>,
    ) {
        let profile = &lib.transcode_profile;
        let (ptx, mut prx) = mpsc::unbounded_channel::<helm_media::RunProgress>();
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();

        let db_p = self.db.clone();
        let ev_p = self.events.clone();
        let jid_p = job_id.clone();
        let fid_p = file.id.clone();
        let prog_task = tokio::spawn(async move {
            let mut last_db = Instant::now() - Duration::from_secs(5);
            while let Some(p) = prx.recv().await {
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
                ptx,
                ltx,
                cancel_rx,
            )
            .await;

        let _ = prog_task.await;
        let _ = log_task.await;

        match outcome {
            Ok((job_status, out_size)) => {
                let _ = self.db.finish_job(&job_id, job_status, out_size, None).await;
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status: job_status,
                    output_size_bytes: out_size,
                    error_summary: None,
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
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status,
                    output_size_bytes: None,
                    error_summary: Some(msg),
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
        ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
        ltx: mpsc::UnboundedSender<String>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(JobStatus, Option<i64>)> {
        // Snapshot the source file's current size & mtime before encoding begins
        let (source_size, source_mtime_ms) = snapshot_source_identity(Path::new(&file.abs_path))
            .await
            .map_err(|e| anyhow!("Source file unreadable before encode: {e}"))?;

        // If this library is wired to a Flow Studio graph, execute the EXACT Flow snapshot
        // that was inspected when choosing this worker's GPU/CPU slot.
        if let Some(flow_id) = lib.flow_id.as_deref().filter(|s| !s.trim().is_empty()) {
            let flow = flow_snapshot
                .ok_or_else(|| anyhow!("Assigned flow '{flow_id}' was not found"))?;

            let _ = ltx.send(format!(
                "[helm] Executing Flow '{}' (v{}) on {}",
                flow.name, flow.version, file.file_name
            ));

            let installed_plugins = self.db.list_plugins().await.unwrap_or_default();
            let runtime_ctx = FlowRuntimeContext {
                plugins_dir: Some(self.data_dir.join("plugins")),
                plugins: installed_plugins
                    .into_iter()
                    .filter(|p| p.enabled)
                    .map(|p| (p.slug.clone(), p))
                    .collect(),
                sub_flows: sub_flows.clone(),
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
            .await?;

            return match outcome {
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
                        self.reconcile_in_place_mutation(file, mut_info, &ltx).await;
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
                    Ok((JobStatus::Completed, Some(out_size)))
                }
                FlowExecutionOutcome::Fail {
                    message,
                    quality_metrics,
                    in_place_mutation,
                } => {
                    if let Some(qm) = quality_metrics.as_ref() {
                        let _ = self.db.set_job_quality_metrics(job_id, qm).await;
                    }
                    if let Some(mut_info) = in_place_mutation.as_ref() {
                        self.reconcile_in_place_mutation(file, mut_info, &ltx).await;
                    }
                    Err(anyhow!(message))
                }
                FlowExecutionOutcome::Stage {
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
                    self.db
                        .set_file_staged(
                            &file.id,
                            &cache_file.to_string_lossy(),
                            size_bytes,
                            source_size,
                            source_mtime_ms,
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
                    Ok((JobStatus::Staged, Some(size_bytes)))
                }
                FlowExecutionOutcome::Replace {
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
                            lib,
                            &cache_file,
                            &target_container,
                            size_bytes,
                            &probe,
                            source_size,
                            source_mtime_ms,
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
                    Ok((JobStatus::Completed, Some(size_bytes)))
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
                    Ok((JobStatus::Completed, Some(final_size)))
                }
            };
        }

        // Check if already matching target codec & container
        if profile.skip_if_already_target_codec && profile.engine != MediaEngine::Mkvtoolnix {
            let current_codec = file.video_codec.as_deref().unwrap_or("").to_lowercase();
            let target_codec = normalize_codec(&profile.target_codec);
            let current_ext = file.extension.to_lowercase();
            let target_ext = profile.target_container.to_lowercase();
            if normalize_codec(&current_codec) == target_codec && current_ext == target_ext {
                let _ = ltx.send(format!(
                    "[helm] Skipping {} — already {current_codec}/{current_ext}",
                    file.file_name
                ));
                self.db
                    .update_file_status(&file.id, FileStatus::Skipped, None)
                    .await?;
                return Ok((JobStatus::Completed, Some(file.size_bytes)));
            }
        }

        let cache_dir = PathBuf::from(&lib.cache_dir);
        fs::create_dir_all(&cache_dir).await?;
        let ext = profile.target_container.trim().trim_start_matches('.');
        let ext = if ext.is_empty() { "mkv" } else { ext };
        let cache_output = cache_dir.join(format!("helm-{job_id}.{ext}"));

        let built = build_transcode_command(Path::new(&file.abs_path), &cache_output, profile, caps)?;
        self.db
            .update_job_progress(
                job_id,
                0.0,
                0.0,
                0.0,
                None,
                "Starting transcode",
                Some(&built.preview),
            )
            .await?;

        let run_res = run_transcode(
            &built,
            profile.engine,
            file.duration_secs,
            ptx,
            ltx.clone(),
            cancel_rx,
        )
        .await;

        if let Err(err) = run_res {
            let _ = fs::remove_file(&cache_output).await;
            return Err(err);
        }

        let _ = ltx.send("[helm] Verifying encoded output with ffprobe...".to_string());
        let verified = match verify_output_file(
            &cache_output,
            source_size,
            file.duration_secs,
            profile,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                let _ = fs::remove_file(&cache_output).await;
                return Err(err);
            }
        };

        // Ensure the file & library still exist before committing or staging
        if self.db.get_file(&file.id).await?.is_none()
            || self.db.get_library(&lib.id).await?.is_none()
        {
            let _ = fs::remove_file(&cache_output).await;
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
            self.db
                .set_file_staged(
                    &file.id,
                    &cache_output.to_string_lossy(),
                    verified.size_bytes,
                    source_size,
                    source_mtime_ms,
                )
                .await?;
            return Ok((JobStatus::Staged, Some(verified.size_bytes)));
        }

        if let Err(err) = self
            .commit_cache_file(
                file,
                lib,
                &cache_output,
                &profile.target_container,
                verified.size_bytes,
                &verified.probe,
                source_size,
                source_mtime_ms,
            )
            .await
        {
            let _ = fs::remove_file(&cache_output).await;
            return Err(err);
        }

        let _ = ltx.send("[helm] Safely committed output file".to_string());
        Ok((JobStatus::Completed, Some(verified.size_bytes)))
    }

    pub async fn apply_staging_verdict(&self, file_id: &str, approve: bool) -> Result<MediaFile> {
        let _lease = self.acquire_file_lease(file_id).await?;

        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| anyhow!("File not found"))?;
        if file.status != FileStatus::Staged {
            return Err(anyhow!("File is not currently staged for approval"));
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

        if !approve {
            if fs::metadata(&cache_path).await.is_ok() {
                let _ = fs::remove_file(&cache_path).await;
            }
            self.db.clear_file_staged(&file.id, FileStatus::Skipped).await?;
            let _ = self.events.send(LiveEvent::FileUpdated {
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
            });
            return Ok(self.db.get_file(&file.id).await?.unwrap());
        }

        let meta = fs::metadata(&cache_path)
            .await
            .map_err(|_| anyhow!("Staged cache file no longer exists on disk"))?;
        let probe = probe_file(&cache_path).await?;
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
            &lib,
            &cache_path,
            &staged_container,
            meta.len() as i64,
            &probe,
            expected_size,
            expected_mtime,
        )
        .await?;

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        Ok(self.db.get_file(&file.id).await?.unwrap())
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_cache_file(
        &self,
        file: &MediaFile,
        lib: &Library,
        cache_output: &Path,
        target_container: &str,
        new_size: i64,
        probe: &helm_media::MediaProbeSummary,
        expected_source_size: i64,
        expected_source_mtime_ms: i64,
    ) -> Result<()> {
        let orig_path = Path::new(&file.abs_path);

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

        let final_path = replace_file_safely(
            orig_path,
            cache_output,
            &dest_path,
            remove_old,
            owned_previous_output,
            remove_prev_output,
        )
        .await?;

        if output_dir_opt.is_some() {
            // Keep source file indexed identity intact and link output_path so rescans do not
            // delete the completed record or re-enqueue the original source.
            self.db
                .mark_file_output_written(&file.id, &final_path.to_string_lossy())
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
        let new_mtime = fs::metadata(&final_path)
            .await
            .ok()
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
            )
            .await?;

        Ok(())
    }

    async fn reconcile_in_place_mutation(
        &self,
        file: &MediaFile,
        mutation: &helm_flow::InPlaceSourceMutation,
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

        let job = Job {
            id: job_id.clone(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::HealthCheck,
            engine: MediaEngine::Ffmpeg,
            node_id: node.id.clone(),
            worker_slot: "health".to_string(),
            status: JobStatus::Running,
            priority: lib.priority,
            progress_pct: 0.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: format!("Dispatched to {} ({:?})", node.name, lib.health_check_mode),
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
            uses_gpu: false,
            storage_mode: node.storage_mode,
            path_mappings: node.path_mappings.clone(),
            source_size_bytes: source_size,
            source_mtime_ms,
            relay_token,
        };

        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                node_id: node.id.clone(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::HealthCheck,
                uses_gpu: false,
                finalizing: false,
                control: JobControl::Remote {
                    session_id,
                    storage_mode: node.storage_mode,
                    relay_token_hash,
                    relay_upload_path: None,
                    in_flight_relay_parts: HashMap::new(),
                    flow_verify_spec: None,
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

        let (source_size, source_mtime_ms) = match snapshot_source_identity(Path::new(&file.abs_path)).await {
            Ok(id) => id,
            Err(e) => {
                let msg = format!("Source file unreadable before remote encode: {e}");
                let _ = self
                    .db
                    .update_file_status(&file.id, FileStatus::Error, Some(&msg))
                    .await;
                return Ok(false);
            }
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

        self.db.insert_job(&job).await?;
        let lease_db = (Utc::now() + ChronoDuration::seconds(REMOTE_JOB_LEASE_SECS as i64)).to_rfc3339();
        let _ = self.db.renew_job_leases(std::slice::from_ref(&job_id), &lease_db).await;

        let flow_verify_spec = flow_snapshot
            .as_ref()
            .map(|f| flow_output_verification_spec_with_subflows(&f.graph, &sub_flows));

        let assignment = RemoteJobAssignment {
            job_id: job_id.clone(),
            job_type: JobType::Transcode,
            file: file.clone(),
            library: lib.clone(),
            flow_snapshot,
            sub_flows,
            uses_gpu,
            storage_mode: node.storage_mode,
            path_mappings: node.path_mappings.clone(),
            source_size_bytes: source_size,
            source_mtime_ms,
            relay_token,
        };

        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                node_id: node.id.clone(),
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::Transcode,
                uses_gpu,
                finalizing: false,
                control: JobControl::Remote {
                    session_id,
                    storage_mode: node.storage_mode,
                    relay_token_hash,
                    relay_upload_path: None,
                    in_flight_relay_parts: HashMap::new(),
                    flow_verify_spec,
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
        &self,
        requested_node_id: Option<String>,
        name: String,
        token: String,
        os: String,
        arch: String,
        version: String,
        requested_storage_mode: StorageMode,
        capabilities: NodeCapabilities,
    ) -> Result<(
        NodeRecord,
        Option<String>,
        mpsc::UnboundedReceiver<ServerToNodeMsg>,
        watch::Receiver<bool>,
        u64,
    )> {
        let trimmed_tok = token.trim();
        if trimmed_tok.is_empty() {
            return Err(anyhow!("Missing node authentication or enrollment token"));
        }

        let tok_hash = hash_secret_token(trimmed_tok);
        let mut issued_node_token: Option<String> = None;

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
            existing.os = os;
            existing.arch = arch;
            existing.version = version;
            existing.capabilities = capabilities;
            existing.last_seen_at = Utc::now().to_rfc3339();
            self.db.upsert_node(&existing).await?;
            existing
        } else {
            // 2. Otherwise validate & atomically consume a one-time / reusable enrollment token.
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
                    transcode_cpu: 1,
                    transcode_gpu: if has_gpu { 1 } else { 0 },
                    health_check: 2,
                },
                path_mappings: Vec::new(),
                allowed_library_ids: Vec::new(),
                paused: false,
                priority: 15,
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
                    session_id,
                    tx,
                    shutdown_tx,
                    last_heartbeat: Instant::now(),
                    pending_mapping_tests: HashMap::new(),
                    pending_redetect: Vec::new(),
                },
            )
        };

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
                            lease_expires_at, ..
                        } = &mut job.control
                        {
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

    pub async fn authorize_relay_source(&self, job_id: &str, bearer_token: &str) -> Result<PathBuf> {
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
                file,
                ..
            } if constant_time_eq(expected.as_bytes(), token_hash.as_bytes()) => {
                Ok(PathBuf::from(&file.abs_path))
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
                    relay_upload_path,
                    flow_verify_spec,
                    source_size_bytes,
                    source_mtime_ms,
                    file,
                    lib,
                    ..
                } => (
                    job.job_type,
                    *storage_mode,
                    relay_upload_path.clone(),
                    flow_verify_spec.clone(),
                    *source_size_bytes,
                    *source_mtime_ms,
                    file.clone(),
                    lib.clone(),
                ),
                JobControl::Embedded { .. } => return,
            }
        };

        let (
            job_type,
            storage_mode,
            relay_upload_path,
            flow_verify_spec,
            source_size,
            source_mtime_ms,
            file,
            lib,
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

        let final_outcome: Result<(JobStatus, Option<i64>)> = match (job_type, result) {
            (JobType::HealthCheck, RemoteJobResult::HealthOk) => {
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Healthy, None)
                    .await;
                Ok((JobStatus::Completed, None))
            }
            (JobType::HealthCheck, RemoteJobResult::HealthCorrupted { error }) => {
                let _ = self
                    .db
                    .update_file_health(&file.id, HealthStatus::Corrupted, Some(&error))
                    .await;
                Err(anyhow!(error))
            }
            (JobType::HealthCheck, RemoteJobResult::Failed { error, cancelled, .. }) => {
                let health = if cancelled {
                    HealthStatus::Unscanned
                } else {
                    HealthStatus::Corrupted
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
            (_, RemoteJobResult::Failed { error, cancelled, quality_metrics }) => {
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

        match &final_outcome {
            Ok((job_status, out_size)) => {
                let _ = self.db.finish_job(&job_id, *job_status, *out_size, None).await;
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status: *job_status,
                    output_size_bytes: *out_size,
                    error_summary: None,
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
                let _ = self.events.send(LiveEvent::JobFinished {
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    status,
                    output_size_bytes: None,
                    error_summary: Some(msg),
                });
            }
        }

        // Clean up any unused relay upload (e.g. HealthOk, Skipped, Failed, or error) AND any
        // leftover in-flight upload part files when releasing the active job.
        let preserved_relay_file = matches!(final_outcome, Ok((JobStatus::Staged, _)))
            && storage_mode == StorageMode::Relay;
        if !preserved_relay_file {
            if let Some(p) = &relay_upload_path {
                let _ = fs::remove_file(p).await;
            }
        }

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id,
            library_id: lib.id,
        });
        let removed_job = self.active_jobs.write().await.remove(&job_id);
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
        self.notify_work();
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_remote_transcode_output(
        &self,
        job_id: &str,
        storage_mode: StorageMode,
        relay_upload_path: Option<&Path>,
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
                    reject_if_larger: false,
                    ..Default::default()
                };
                (norm_target, vp, want_stage)
            } else {
                // Quick profile: ALWAYS derive container and staging policy from the server-saved
                // library assignment — never trust worker-supplied overrides.
                let canonical = sanitize_strict_container(&lib.transcode_profile.target_container)?;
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
                let fname = validate_direct_job_filename(
                    job_id,
                    cache_file_name.unwrap_or(""),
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

        let verified = match verify_output_file(
            &cache_output,
            source_size,
            file.duration_secs,
            &verify_profile,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                let _ = fs::remove_file(&cache_output).await;
                return Err(anyhow!("Server-side output verification failed: {err}"));
            }
        };

        if self.db.get_file(&file.id).await?.is_none()
            || self.db.get_library(&lib.id).await?.is_none()
        {
            let _ = fs::remove_file(&cache_output).await;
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
            self.db
                .set_file_staged(
                    &file.id,
                    &cache_output.to_string_lossy(),
                    verified.size_bytes,
                    source_size,
                    source_mtime_ms,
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
                lib,
                &cache_output,
                &canonical_container,
                verified.size_bytes,
                &verified.probe,
                source_size,
                source_mtime_ms,
            )
            .await
        {
            let _ = fs::remove_file(&cache_output).await;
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

fn sanitize_strict_container(raw: &str) -> Result<String> {
    let ext = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 10 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(anyhow!(
            "Invalid output container extension '{raw}': must be 1–10 ASCII alphanumeric characters"
        ));
    }
    Ok(ext)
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

fn normalize_codec(c: &str) -> &str {
    match c {
        "h265" | "hevc" | "x265" => "hevc",
        "h264" | "avc" | "x264" => "h264",
        other => other,
    }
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

pub fn is_within_schedule(schedule: &[bool]) -> bool {
    if schedule.len() != 168 {
        return true;
    }
    let now = chrono::Local::now();
    let day = now.weekday().num_days_from_sunday() as usize;
    let hour = now.hour() as usize;
    let idx = day * 24 + hour;
    schedule.get(idx).copied().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
