//! Enrollment defaults, node lifecycle requests and live worker snapshots.
use super::*;
use anyhow::{ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

#[derive(Default, Clone)]
pub(super) struct Step {
    name: String,
    changed: Option<Instant>,
    written: Option<u64>,
}
impl Step {
    pub(super) fn update(&mut self, name: &str, written: Option<u64>) {
        if self.name != name {
            self.name = name.into();
            self.changed = Some(Instant::now());
        }
        self.written = written;
    }
}

pub fn accepts_library(node: &NodeRecord, id: &str) -> bool {
    !node
        .worker_limits
        .excluded_library_ids
        .iter()
        .any(|v| v == id)
        && (node.allowed_library_ids.is_empty() || node.allowed_library_ids.iter().any(|v| v == id))
}

/// Charge overflow to real lending capacity only. Immediate automation overrides
/// remain occupied on the next dispatch tick even when no GPU slots are free.
pub(super) fn borrowed_slots(limits: &WorkerLimits, cpu: u32, gpu: u32, health: u32) -> u32 {
    let available = cpu_capacity(limits, gpu, health).saturating_sub(limits.transcode_cpu);
    cpu.saturating_sub(limits.transcode_cpu).min(available)
}

pub fn cpu_capacity(limits: &WorkerLimits, gpu: u32, gpu_health: u32) -> u32 {
    if !limits.gpu_accepts_cpu {
        return limits.transcode_cpu;
    }
    let avail = limits.transcode_gpu.saturating_sub(gpu);
    let lend = if limits.max_gpu_jobs == 0 {
        avail
    } else {
        avail.min(
            limits
                .max_gpu_jobs
                .saturating_sub(gpu.saturating_add(gpu_health)),
        )
    };
    limits.transcode_cpu.saturating_add(lend)
}

pub fn process_metrics(sys: &mut System, peak: &mut u64) -> NodeMetrics {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), false);
    let Some(proc) = sys.process(pid) else {
        return NodeMetrics::default();
    };
    *peak = (*peak).max(proc.memory());
    NodeMetrics {
        process_memory_bytes: proc.memory(),
        peak_process_memory_bytes: *peak,
        process_uptime_secs: proc.run_time(),
        ..Default::default()
    }
}

pub fn validate_provision(p: &NodeProvision) -> Result<()> {
    ensure!(
        [
            p.transcode_cpu,
            p.transcode_gpu,
            p.health_check,
            p.health_check_gpu
        ]
        .into_iter()
        .flatten()
        .all(|n| n <= 32),
        "Enrollment counts must be 0 to 32"
    );
    ensure!(
        p.path_mappings
            .iter()
            .all(|m| !m.server_prefix.trim().is_empty() && !m.node_prefix.trim().is_empty()),
        "Path prefixes cannot be empty"
    );
    Ok(())
}

fn parse_mappings(raw: &str, encoded: bool) -> Result<Vec<PathMapping>> {
    let mappings: Vec<PathMapping> = if encoded {
        serde_json::from_slice(&STANDARD.decode(raw.trim())?)?
    } else {
        serde_json::from_str(raw)?
    };
    ensure!(
        mappings
            .iter()
            .all(|m| !m.server_prefix.trim().is_empty() && !m.node_prefix.trim().is_empty()),
        "Path prefixes cannot be empty"
    );
    Ok(mappings)
}

fn env_value<T: std::str::FromStr>(key: &str) -> Result<Option<T>> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().parse().map_err(|_| anyhow!("Invalid {key}")))
        .transpose()
}

pub fn reconnect_secs() -> Result<Option<u64>> {
    let n = env_value("HELM_NODE_RECONNECT_SECS")?;
    ensure!(
        n.is_none_or(|n| (1..=3600).contains(&n)),
        "HELM_NODE_RECONNECT_SECS must be 1 to 3600"
    );
    Ok(n)
}

pub fn provision_from_env() -> Result<NodeProvision> {
    let mappings = std::env::var("HELM_NODE_PATH_MAPPINGS")
        .ok()
        .map(|s| parse_mappings(&s, false))
        .or_else(|| {
            std::env::var("HELM_NODE_PATH_MAPPINGS_BASE64")
                .ok()
                .map(|s| parse_mappings(&s, true))
        });
    let p = NodeProvision {
        path_mappings: mappings.transpose().unwrap_or_else(|_| {
            warn!("Invalid path mapping array. Keeping server mappings, or none on first enrollment");
            None
        }).unwrap_or_default(),
        paused: env_value("HELM_NODE_PAUSED")?.unwrap_or(false),
        priority: env_value("HELM_NODE_PRIORITY")?,
        transcode_cpu: env_value("HELM_NODE_TRANSCODE_CPU")?,
        transcode_gpu: env_value("HELM_NODE_TRANSCODE_GPU")?,
        health_check: env_value("HELM_NODE_HEALTH_CPU")?,
        health_check_gpu: env_value("HELM_NODE_HEALTH_GPU")?,
        excluded_library_ids: std::env::var("HELM_NODE_EXCLUDED_LIBRARIES").unwrap_or_default()
            .split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
    };
    validate_provision(&p)?;
    Ok(p)
}

pub(crate) fn restart_agent() -> Result<()> {
    // The server cannot supply a binary or replacement arguments.
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec()).context("restarting remote agent")
    }
    #[cfg(not(unix))]
    {
        cmd.spawn().context("restarting remote agent")?;
        Ok(())
    }
}

impl WorkerManager {
    pub async fn request_agent_stop(&self, node_id: &str, restart: bool) -> Result<u64> {
        let _lock = self.lock_state().await;
        ensure!(node_id != EMBEDDED_NODE_ID, "Cannot stop the embedded node");
        ensure!(
            !self
                .active_jobs
                .read()
                .await
                .values()
                .any(|job| job.node_id == node_id),
            "Node is busy. Pause it and wait for active jobs to finish"
        );
        let mut sessions = self.remote_nodes.write().await;
        let session = sessions.get_mut(node_id).context("Node is offline")?;
        ensure!(
            session.supports_control,
            "Upgrade this agent before requesting shutdown"
        );
        ensure!(!session.stopping, "Shutdown already requested");
        session
            .tx
            .send(ServerToNodeMsg::StopAgent { restart })
            .map_err(|_| anyhow!("Node disconnected"))?;
        session.stopping = true;
        Ok(session.session_id)
    }

    pub async fn record_session_peer(
        &self,
        node: &str,
        id: u64,
        peer: Option<std::net::SocketAddr>,
    ) {
        if let Some(s) = self.remote_nodes.write().await.get_mut(node) {
            if s.session_id == id {
                s.peer = peer;
            }
        }
    }
    pub async fn node_sessions(&self) -> Value {
        Value::Object(self.remote_nodes.read().await.iter().map(|(id,s)| (id.clone(),json!({
            "address":s.peer,"sessionId":s.session_id,"stopping":s.stopping,"supportsControl":s.supports_control,
            "connectedSecs":s.connected_at.elapsed().as_secs(),"heartbeatAgeSecs":s.last_heartbeat.elapsed().as_secs()
        }))).collect())
    }

    /// Reduce the base slot count now so dispatch will not refill the slot when the job ends.
    /// Do not hold the active-job lock over a database call or terminate any live process.
    pub async fn retire_worker(&self, id: &str) -> Result<NodeRecord> {
        let _guard = self.lock_state().await;
        let (node_id, kind, gpu) = {
            let jobs = self.active_jobs.read().await;
            let job = jobs.get(id).context("Assignment has ended")?;
            ensure!(
                !job.finalizing && !job.retiring,
                "Assignment is ending or already retiring"
            );
            (job.node_id.clone(), job.job_type.clone(), job.uses_gpu)
        };
        let node = self.db.get_node(&node_id).await?.context("Node removed")?;
        let limits = &node.worker_limits;
        let hour = if limits.schedule_disabled {
            None
        } else {
            limits.hourly_slots.get(current_schedule_slot_and_tz().0)
        };
        let mut patch = helm_core::WorkerLimitsPatch::default();
        let (base, scheduled, field) = match (kind, gpu) {
            (JobType::Transcode, true) => (
                limits.transcode_gpu,
                hour.and_then(|h| h.transcode_gpu),
                &mut patch.transcode_gpu,
            ),
            (JobType::Transcode, false) => (
                limits.transcode_cpu,
                hour.and_then(|h| h.transcode_cpu),
                &mut patch.transcode_cpu,
            ),
            (JobType::HealthCheck, true) => (
                limits.health_check_gpu,
                hour.and_then(|h| h.health_check_gpu),
                &mut patch.health_check_gpu,
            ),
            (JobType::HealthCheck, false) => (
                limits.health_check,
                hour.and_then(|h| h.health_check),
                &mut patch.health_check,
            ),
        };
        ensure!(
            scheduled.is_none(),
            "An hourly override is active. Edit the scheduled count instead."
        );
        *field = Some(
            base.checked_sub(1)
                .context("Base slot count is already zero")?,
        );
        let updated = self
            .db
            .update_node(
                &node_id,
                helm_core::UpdateNodeRequest {
                    worker_limits: Some(patch),
                    ..Default::default()
                },
            )
            .await?
            .context("Node removed")?;
        if let Some(job) = self.active_jobs.write().await.get_mut(id) {
            job.retiring = true;
        }
        self.push_node_config_update(&updated).await;
        Ok(updated)
    }

    pub async fn worker_snapshot(&self) -> Result<Vec<Value>> {
        let workers: Vec<_> = self
            .active_jobs
            .read()
            .await
            .iter()
            .map(|(id, j)| {
                (
                    id.clone(),
                    j.uses_gpu,
                    j.finalizing,
                    j.automation_item_id.is_some(),
                    j.handoff_id.is_some(),
                    j.acknowledged,
                    j.retiring,
                    j.step.clone(),
                )
            })
            .collect();
        let mut result = Vec::with_capacity(workers.len());
        for (id, gpu, finalizing, automation, handoff, ack, retiring, step) in workers {
            let Some(job) = self.db.get_job(&id).await? else {
                continue;
            };
            let file = self.db.get_file(&job.file_id).await?;
            let elapsed = chrono::DateTime::parse_from_rfc3339(&job.started_at)
                .ok()
                .map(|start| {
                    (Utc::now() - start.with_timezone(&Utc))
                        .num_seconds()
                        .max(0)
                });
            result.push(json!({
                "job": job, "retiring":retiring, "sourcePath":file.as_ref().map(|f|&f.abs_path),
                "originalBytes":file.as_ref().map(|f|f.original_size_bytes),
                "usesGpu":gpu, "finalizing":finalizing,"acknowledged":ack,
                "reason": if handoff {"handoff"} else if automation {"automation"} else {"library"},
                "elapsedSecs":elapsed,
                "stepSecs":step.changed.map(|at|at.elapsed().as_secs()),
                "step":step.name, "writtenBytes":step.written,
                "estimatedBytes":step.written.filter(|_|job.progress_pct>0.0 && job.current_step==step.name)
                    .map(|bytes| (bytes as f64*100.0/job.progress_pct) as u64)
            }));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retiring_a_slot_leaves_its_job_running_and_rejects_duplicates() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::connect(&dir.path().join("test.db")).await?;
        let mgr = WorkerManager::new(
            db.clone(),
            broadcast::channel(8).0,
            dir.path().to_owned(),
            "test".into(),
        )
        .await?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        mgr.active_jobs.write().await.insert(
            "work".into(),
            ActiveJob {
                step: Step::default(),
                acknowledged: true,
                retiring: false,
                node_id: EMBEDDED_NODE_ID.into(),
                file_id: "media".into(),
                library_id: "library".into(),
                job_type: JobType::HealthCheck,
                uses_gpu: false,
                finalizing: false,
                automation_item_id: None,
                handoff_id: None,
                control: JobControl::Embedded { cancel_tx },
            },
        );
        let before = db.get_node(EMBEDDED_NODE_ID).await?.unwrap().worker_limits;
        let limits = mgr.retire_worker("work").await?.worker_limits;
        assert_eq!(limits.health_check + 1, before.health_check);
        assert_eq!(limits.transcode_cpu, before.transcode_cpu);
        assert!(mgr.retire_worker("work").await.is_err());
        assert_eq!(
            db.get_node(EMBEDDED_NODE_ID)
                .await?
                .unwrap()
                .worker_limits
                .health_check,
            limits.health_check
        );
        assert!(!*cancel_rx.borrow());
        Ok(())
    }

    #[test]
    fn cpu_override_remains_charged_across_ticks() {
        let mut limits = WorkerLimits { transcode_cpu: 1, transcode_gpu: 0,
            gpu_accepts_cpu: true, ..Default::default() };
        for (slots, gpu, health, combined, expected) in
            [(0,0,0,0,2), (2,2,0,0,2), (2,0,1,1,2), (2,0,0,1,3), (2,0,0,0,4)]
        {
            limits.transcode_gpu = slots;
            limits.max_gpu_jobs = combined;
            let mut cpu = 1;
            for _ in 0..10 {
                let charged = cpu - borrowed_slots(&limits, cpu, gpu, health);
                if charged == limits.transcode_cpu { cpu += 1; }
            }
            assert_eq!(cpu, expected);
        }
    }

    #[test]
    fn bootstrap_json_or_base64_and_gpu_lending() {
        let raw = r#"[{"serverPrefix":"/media","nodePrefix":"/media"}]"#;
        for m in [
            parse_mappings(raw, false).unwrap(),
            parse_mappings(&STANDARD.encode(raw), true).unwrap(),
        ] {
            assert_eq!(
                translate_path("/media/f.mkv", &m).as_deref(),
                Some("/media/f.mkv")
            );
        }
        assert!(parse_mappings("{}", false).is_err());
        assert!(parse_mappings("bad", true).is_err());
        assert!(validate_provision(&NodeProvision {
            health_check_gpu: Some(33),
            ..Default::default()
        })
        .is_err());
        let mut limits = WorkerLimits {
            transcode_cpu: 2,
            transcode_gpu: 4,
            max_gpu_jobs: 3,
            ..Default::default()
        };
        assert_eq!(cpu_capacity(&limits, 1, 1), 2);
        limits.gpu_accepts_cpu = true;
        assert_eq!(cpu_capacity(&limits, 1, 1), 3);
        assert_eq!(cpu_capacity(&limits, 4, 1), 2);
    }
}

struct Observation {
    step: String,
    pct: f64,
    changed: Instant,
}
impl Observation {
    fn stalled(&mut self, step: &str, pct: f64, now: Instant, interval: Duration) -> bool {
        if self.step != step || self.pct != pct {
            self.step = step.to_owned();
            self.pct = pct;
            self.changed = now;
        }
        now.duration_since(self.changed) >= interval
    }
}

impl WorkerManager {
    /// This opt-in policy watches persisted processing progress, independent of heartbeats.
    pub(crate) async fn stall_watchdog(&self) {
        let mut last: HashMap<String, Observation> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let seconds = self
                .db
                .get_setting("worker_stall_secs")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if !(60..=86400).contains(&seconds) {
                last.clear();
                continue;
            }
            let active: HashSet<_> = self
                .active_jobs
                .read()
                .await
                .iter()
                .filter(|(_, job)| !job.finalizing && job.acknowledged)
                .map(|(id, _)| id.clone())
                .collect();
            last.retain(|id, _| active.contains(id));
            for id in active {
                let Ok(Some(job)) = self.db.get_job(&id).await else {
                    last.remove(&id);
                    continue;
                };
                if job.progress_pct >= 100.0 {
                    last.remove(&id);
                    continue;
                }
                let now = Instant::now();
                let obs = last.entry(id.clone()).or_insert_with(|| Observation {
                    step: job.current_step.clone(),
                    pct: job.progress_pct,
                    changed: now,
                });
                if obs.stalled(
                    &job.current_step,
                    job.progress_pct,
                    now,
                    Duration::from_secs(seconds),
                ) {
                    if self.cancel_job(&id).await {
                        warn!(job_id=%id, seconds, "Requested cancellation after no worker progress");
                    }
                    last.remove(&id);
                }
            }
        }
    }
}

#[test]
fn unchanged_telemetry_triggers_only_after_full_threshold() {
    let now = Instant::now();
    let mut sample = Observation {
        step: "Encode".into(),
        pct: 0.0,
        changed: now,
    };
    let limit = Duration::from_secs(60);
    assert!(!sample.stalled("Encode", 0.0, now + limit / 2, limit));
    assert!(!sample.stalled("Encode", 25.0, now + limit, limit));
    assert!(!sample.stalled("Remux", 25.0, now + limit * 2, limit));
    assert!(sample.stalled("Remux", 25.0, now + limit * 3, limit));
}
