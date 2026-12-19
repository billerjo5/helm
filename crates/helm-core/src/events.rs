use serde::{Deserialize, Serialize};

use crate::models::{Job, JobStatus, NodeMetrics};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    JobStarted {
        job: Job,
    },
    JobProgress {
        job_id: String,
        file_id: String,
        progress_pct: f64,
        fps: f64,
        speed: f64,
        eta_secs: Option<f64>,
        current_step: String,
    },
    JobLog {
        job_id: String,
        line: String,
    },
    JobFinished {
        job_id: String,
        file_id: String,
        status: JobStatus,
        output_size_bytes: Option<i64>,
        error_summary: Option<String>,
        #[serde(default)]
        from_automation: bool,
    },
    FileUpdated {
        file_id: String,
        library_id: String,
    },
    ScanStatus {
        library_id: String,
        running: bool,
        scanned: usize,
        added: usize,
        message: String,
    },
    NodeMetrics {
        node_id: String,
        metrics: NodeMetrics,
    },
    NodeStatusChanged {
        node_id: String,
        status: String,
    },
    ServerNotice {
        level: String,
        message: String,
    },
    ServerStarted {
        version: String,
    },
    CacheFull {
        used_bytes: u64,
        limit_bytes: u64,
        message: String,
    },
    UpdateReady {
        current_version: String,
        latest_version: String,
        message: String,
    },
}
