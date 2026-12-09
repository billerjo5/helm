use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use chrono::{Datelike, Timelike, Utc};
use helm_core::*;
use helm_db::Database;
use helm_flow::{execute_flow, flow_uses_gpu, send_webhook, FlowExecutionOutcome, PendingWebhook};
use helm_media::{
    build_transcode_command, compute_destination_path, detect_capabilities, probe_file,
    profile_uses_gpu, replace_file_safely, run_health_check, run_transcode, verify_output_file,
};
use sysinfo::System;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, watch, Mutex, MutexGuard, Notify, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

pub const EMBEDDED_NODE_ID: &str = "embedded-local";

struct ActiveJob {
    file_id: String,
    library_id: String,
    job_type: JobType,
    uses_gpu: bool,
    cancel_tx: watch::Sender<bool>,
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

    pub async fn cancel_job(&self, job_id: &str) -> bool {
        let guard = self.active_jobs.read().await;
        if let Some(active) = guard.get(job_id) {
            let _ = active.cancel_tx.send(true);
            true
        } else {
            false
        }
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
    }

    async fn telemetry_loop(&self) {
        let mut sys = System::new_all();
        loop {
            sys.refresh_cpu_usage();
            sys.refresh_memory();

            let cpu_usage_pct = sys.global_cpu_usage();
            let memory_used_bytes = sys.used_memory();
            let memory_total_bytes = sys.total_memory();
            let active_workers = self.active_jobs.read().await.len() as u32;
            let (gpu_usage_pct, gpu_vram_used_mb, gpu_vram_total_mb) = query_nvidia_metrics().await;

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

        let Some(node) = self.db.get_node(EMBEDDED_NODE_ID).await? else {
            return Ok(());
        };
        if node.paused {
            return Ok(());
        }

        let libraries = self.db.list_libraries().await?;
        let active_libs: HashMap<String, Library> = libraries
            .into_iter()
            .filter(|lib| !lib.paused && is_within_schedule(&lib.schedule))
            .map(|lib| (lib.id.clone(), lib))
            .collect();

        if active_libs.is_empty() {
            return Ok(());
        }

        let caps = self.capabilities.read().await.clone();

        // Count active slots
        let (mut running_cpu, mut running_gpu, mut running_health) = {
            let guard = self.active_jobs.read().await;
            let mut c = 0u32;
            let mut g = 0u32;
            let mut h = 0u32;
            for j in guard.values() {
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

        // 1. Dispatch health checks up to configured health_check slot limit
        let health_libs: Vec<String> = active_libs
            .values()
            .filter(|l| l.health_check_mode != HealthCheckMode::Off)
            .map(|l| l.id.clone())
            .collect();

        while running_health < node.worker_limits.health_check && !health_libs.is_empty() {
            let exclude = self.locked_file_ids().await;
            let Some(file) = self.db.claim_next_health_file(&health_libs, &exclude).await? else {
                break;
            };
            if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                self.spawn_health_job(file, lib).await?;
                running_health += 1;
            }
        }

        // 2. Snapshot Flow graphs ONCE under state_lock and partition libraries strictly by
        //    whether that exact snapshot (or TranscodeProfile) uses GPU. Passing the snapshot into
        //    the spawned job guarantees a concurrent `update_flow` cannot switch a reserved CPU
        //    slot into a GPU encode (or vice versa).
        let mut gpu_libs = Vec::new();
        let mut cpu_libs = Vec::new();
        let mut flow_snapshots: HashMap<String, FlowRecord> = HashMap::new();
        for lib in active_libs.values() {
            let uses_gpu =
                if let Some(flow_id) = lib.flow_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    match self.db.get_flow(flow_id).await? {
                        Some(flow) => {
                            let gpu = flow_uses_gpu(&flow.graph, &caps);
                            flow_snapshots.insert(lib.id.clone(), flow);
                            gpu
                        }
                        None => false,
                    }
                } else if lib.transcode_profile.enabled {
                    profile_uses_gpu(&lib.transcode_profile, &caps)
                } else {
                    continue;
                };
            if uses_gpu {
                gpu_libs.push(lib.id.clone());
            } else {
                cpu_libs.push(lib.id.clone());
            }
        }

        while running_gpu < node.worker_limits.transcode_gpu && !gpu_libs.is_empty() {
            let exclude = self.locked_file_ids().await;
            let Some(file) = self.db.claim_next_transcode_file(&gpu_libs, &exclude).await? else {
                break;
            };
            if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                let flow_snap = flow_snapshots.get(&lib.id).cloned();
                self.spawn_transcode_job(file, lib, flow_snap, caps.clone(), true)
                    .await?;
                running_gpu += 1;
            }
        }

        while running_cpu < node.worker_limits.transcode_cpu && !cpu_libs.is_empty() {
            let exclude = self.locked_file_ids().await;
            let Some(file) = self.db.claim_next_transcode_file(&cpu_libs, &exclude).await? else {
                break;
            };
            if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                let flow_snap = flow_snapshots.get(&lib.id).cloned();
                self.spawn_transcode_job(file, lib, flow_snap, caps.clone(), false)
                    .await?;
                running_cpu += 1;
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
            priority: 0,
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
        };

        self.db.insert_job(&job).await?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::HealthCheck,
                uses_gpu: false,
                cancel_tx,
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

    async fn spawn_transcode_job(
        &self,
        file: MediaFile,
        lib: Library,
        flow_snapshot: Option<FlowRecord>,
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
            priority: 0,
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
        };

        self.db.insert_job(&job).await?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_jobs.write().await.insert(
            job_id.clone(),
            ActiveJob {
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                job_type: JobType::Transcode,
                uses_gpu,
                cancel_tx,
            },
        );
        let _ = self.events.send(LiveEvent::JobStarted { job });

        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.execute_transcode_job(job_id, file, lib, flow_snapshot, caps, report_path, cancel_rx)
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

            let outcome = execute_flow(
                job_id,
                &flow.graph,
                file,
                lib,
                source_size,
                caps,
                ptx,
                ltx.clone(),
                cancel_rx,
            )
            .await?;

            return match outcome {
                FlowExecutionOutcome::Skip {
                    reason,
                    post_webhooks,
                } => {
                    let _ = ltx.send(format!("[helm] Flow skipped file: {reason}"));
                    self.db
                        .update_file_status(&file.id, FileStatus::Skipped, None)
                        .await?;
                    fire_webhooks(&post_webhooks, &ltx, file, "skipped", source_size, None).await;
                    Ok((JobStatus::Completed, Some(source_size)))
                }
                FlowExecutionOutcome::Fail { message } => Err(anyhow!(message)),
                FlowExecutionOutcome::Stage {
                    cache_file,
                    size_bytes,
                    last_command,
                    post_webhooks,
                    ..
                } => {
                    if let Some(cmd) = last_command.as_deref() {
                        let _ = self
                            .db
                            .update_job_progress(job_id, 100.0, 0.0, 0.0, Some(0.0), "Staged", Some(cmd))
                            .await;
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
                    fire_webhooks(&post_webhooks, &ltx, file, "staged", source_size, Some(size_bytes)).await;
                    Ok((JobStatus::Staged, Some(size_bytes)))
                }
                FlowExecutionOutcome::Replace {
                    cache_file,
                    target_container,
                    size_bytes,
                    probe,
                    last_command,
                    post_webhooks,
                } => {
                    if let Some(cmd) = last_command.as_deref() {
                        let _ = self
                            .db
                            .update_job_progress(job_id, 100.0, 0.0, 0.0, Some(0.0), "Committing", Some(cmd))
                            .await;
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
                    Ok((JobStatus::Completed, Some(size_bytes)))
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

async fn query_nvidia_metrics() -> (Option<f32>, Option<u64>, Option<u64>) {
    let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .await
    else {
        return (None, None, None);
    };
    if !out.status.success() {
        return (None, None, None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(first) = text.lines().next() else {
        return (None, None, None);
    };
    let parts: Vec<&str> = first.split(',').map(|s| s.trim()).collect();
    if parts.len() >= 3 {
        (
            parts[0].parse::<f32>().ok(),
            parts[1].parse::<u64>().ok(),
            parts[2].parse::<u64>().ok(),
        )
    } else {
        (None, None, None)
    }
}
