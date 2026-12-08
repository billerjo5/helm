use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use chrono::{Datelike, Timelike, Utc};
use helm_core::*;
use helm_db::Database;
use helm_media::{
    build_transcode_command, compute_destination_path, detect_capabilities, probe_file,
    replace_file_safely, run_health_check, run_transcode, verify_output_file,
};
use sysinfo::System;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, watch, Notify, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

pub const EMBEDDED_NODE_ID: &str = "embedded-local";

struct ActiveJob {
    job_type: JobType,
    uses_gpu: bool,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct WorkerManager {
    db: Database,
    events: broadcast::Sender<LiveEvent>,
    data_dir: PathBuf,
    version: String,
    active_jobs: Arc<RwLock<HashMap<String, ActiveJob>>>,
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
        let (running_cpu, running_gpu, running_health) = {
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

        // 1. Dispatch health checks first if slots available
        let health_libs: Vec<String> = active_libs
            .values()
            .filter(|l| l.health_check_mode != HealthCheckMode::Off)
            .map(|l| l.id.clone())
            .collect();

        if running_health < node.worker_limits.health_check && !health_libs.is_empty() {
            if let Some(file) = self.db.claim_next_health_file(&health_libs).await? {
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    self.spawn_health_job(file, lib).await?;
                }
            }
        }

        // 2. Dispatch transcodes if CPU or GPU slots available
        let transcode_libs: Vec<String> = active_libs
            .values()
            .filter(|l| l.transcode_profile.enabled)
            .map(|l| l.id.clone())
            .collect();

        let total_transcode_capacity = node.worker_limits.transcode_cpu + node.worker_limits.transcode_gpu;
        if (running_cpu + running_gpu) < total_transcode_capacity && !transcode_libs.is_empty() {
            if let Some(file) = self.db.claim_next_transcode_file(&transcode_libs).await? {
                if let Some(lib) = active_libs.get(&file.library_id).cloned() {
                    let will_use_gpu = !caps.hw_encoders.is_empty()
                        && lib.transcode_profile.hw_accel != HwAccelPreference::Cpu
                        && lib.transcode_profile.engine != MediaEngine::Mkvtoolnix;

                    let allowed = if will_use_gpu {
                        running_gpu < node.worker_limits.transcode_gpu
                            || running_cpu < node.worker_limits.transcode_cpu
                    } else {
                        running_cpu < node.worker_limits.transcode_cpu
                    };

                    if allowed {
                        self.spawn_transcode_job(file, lib, caps, will_use_gpu).await?;
                    } else {
                        // Put back in queue if only the other slot kind is free
                        self.db
                            .update_file_status(&file.id, FileStatus::Queued, None)
                            .await?;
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
                        .update_job_progress(&jid_p, p.progress_pct, p.fps, p.speed, p.eta_secs, &p.step, None)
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
                let health = if cancelled {
                    HealthStatus::Queued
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
                job_type: JobType::Transcode,
                uses_gpu,
                cancel_tx,
            },
        );
        let _ = self.events.send(LiveEvent::JobStarted { job });

        let mgr = self.clone();
        tokio::spawn(async move {
            mgr.execute_transcode_job(job_id, file, lib, caps, report_path, cancel_rx)
                .await;
        });
        Ok(())
    }

    async fn execute_transcode_job(
        &self,
        job_id: String,
        file: MediaFile,
        lib: Library,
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
                        .update_job_progress(&jid_p, p.progress_pct, p.fps, p.speed, p.eta_secs, &p.step, None)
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
            .run_transcode_pipeline(&job_id, &file, &lib, profile, &caps, ptx, ltx, cancel_rx)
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
                let fstatus = if cancelled {
                    FileStatus::Queued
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
        profile: &TranscodeProfile,
        caps: &NodeCapabilities,
        ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
        ltx: mpsc::UnboundedSender<String>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(JobStatus, Option<i64>)> {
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

        let built = build_transcode_command(Path::new(&file.abs_path), &cache_output, profile, caps);
        self.db
            .update_job_progress(job_id, 0.0, 0.0, 0.0, None, "Starting transcode", Some(&built.preview))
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
            file.size_bytes,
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

        let _ = ltx.send(format!(
            "[helm] Verified output: {} bytes (was {} bytes), codec={:?}",
            verified.size_bytes, file.size_bytes, verified.probe.video_codec
        ));

        if lib.staging_mode {
            let _ = ltx.send(format!(
                "[helm] Staging mode enabled — holding output at {} for approval",
                cache_output.display()
            ));
            self.db
                .set_file_staged(&file.id, &cache_output.to_string_lossy(), verified.size_bytes)
                .await?;
            return Ok((JobStatus::Staged, Some(verified.size_bytes)));
        }

        self.commit_cache_file(file, lib, &cache_output, verified.size_bytes, &verified.probe)
            .await?;
        let _ = ltx.send("[helm] Safely replaced target file".to_string());
        Ok((JobStatus::Completed, Some(verified.size_bytes)))
    }

    pub async fn apply_staging_verdict(&self, file_id: &str, approve: bool) -> Result<MediaFile> {
        let file = self
            .db
            .get_file(file_id)
            .await?
            .ok_or_else(|| anyhow!("File not found"))?;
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
        self.commit_cache_file(&file, &lib, &cache_path, meta.len() as i64, &probe)
            .await?;

        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
        });
        Ok(self.db.get_file(&file.id).await?.unwrap())
    }

    async fn commit_cache_file(
        &self,
        file: &MediaFile,
        lib: &Library,
        cache_output: &Path,
        new_size: i64,
        probe: &helm_media::MediaProbeSummary,
    ) -> Result<()> {
        let orig_path = Path::new(&file.abs_path);
        let output_dir_opt = lib.output_dir.as_deref().filter(|s| !s.trim().is_empty()).map(Path::new);
        let dest_path = compute_destination_path(
            orig_path,
            &lib.transcode_profile.target_container,
            output_dir_opt,
        );
        let remove_old = output_dir_opt.is_none();

        let final_path = replace_file_safely(orig_path, cache_output, &dest_path, remove_old).await?;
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
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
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
    let day = now.weekday().num_days_from_sunday() as usize; // 0..6
    let hour = now.hour() as usize; // 0..23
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
