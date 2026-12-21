use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::health::NodeHealthCheckConfig;
use crate::models::{
    FlowRecord, JobType, Library, MediaFile, NodeCapabilities, NodeMetrics, PathMapping,
    QualityMetricsSummary, StorageMode, WorkerLimits,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollmentTokenRecord {
    pub id: String,
    pub label: String,
    pub max_uses: Option<i64>,
    pub used_count: i64,
    pub expires_at: Option<String>,
    pub revoked: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateEnrollmentTokenRequest {
    pub label: String,
    pub max_uses: Option<i64>,
    /// Optional expiration window in hours; omit or 0 for non-expiring token.
    pub expires_in_hours: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateEnrollmentTokenResponse {
    pub token: String,
    pub record: EnrollmentTokenRecord,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestPathMappingsRequest {
    /// Optional explicit server paths to test. When empty, the server checks all configured
    /// library source paths and cache directories.
    #[serde(default)]
    pub server_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathMappingCheckItem {
    pub server_path: String,
    pub mapped_path: Option<String>,
    pub exists: bool,
    pub readable: bool,
    pub writable: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestPathMappingsResponse {
    pub node_id: String,
    pub storage_mode: StorageMode,
    pub checks: Vec<PathMappingCheckItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWebhook {
    pub url: String,
    pub event_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFlowHandoffResume {
    pub resume_node_id: String,
    #[serde(default)]
    pub working_is_modified: bool,
    pub working_target_container: Option<String>,
    #[serde(default)]
    pub flow_variables: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_metrics: Option<QualityMetricsSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteJobAssignment {
    pub job_id: String,
    pub job_type: JobType,
    pub file: MediaFile,
    pub library: Library,
    pub flow_snapshot: Option<FlowRecord>,
    #[serde(default)]
    pub sub_flows: HashMap<String, FlowRecord>,
    #[serde(default)]
    pub global_variables: BTreeMap<String, String>,
    #[serde(default)]
    pub node_tags: Vec<String>,
    #[serde(default)]
    pub node_health_check_config: NodeHealthCheckConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_handoff: Option<RemoteFlowHandoffResume>,
    pub uses_gpu: bool,
    pub storage_mode: StorageMode,
    pub path_mappings: Vec<PathMapping>,
    pub source_size_bytes: i64,
    pub source_mtime_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_size_bytes: Option<i64>,
    pub relay_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RemoteJobResult {
    HealthOk,
    HealthCorrupted {
        error: String,
        // Older agents used this outcome for operational failures too.
        #[serde(default)]
        confirmed: bool,
    },
    Skipped {
        reason: String,
        #[serde(default)]
        post_webhooks: Vec<RemoteWebhook>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality_metrics: Option<QualityMetricsSummary>,
    },
    TranscodeOutput {
        target_container: String,
        size_bytes: i64,
        /// Relative filename inside `lib.cache_dir` (for direct/mapped storage mode) so the
        /// server resolves it strictly inside the library's own cache directory.
        cache_file_name: Option<String>,
        uploaded_to_relay: bool,
        want_stage: bool,
        last_command: Option<String>,
        #[serde(default)]
        post_webhooks: Vec<RemoteWebhook>,
        #[serde(default)]
        quality_metrics: Option<QualityMetricsSummary>,
    },
    Handoff {
        resume_node_id: String,
        #[serde(default)]
        required_tags: Vec<String>,
        #[serde(default)]
        require_embedded: bool,
        target_container: String,
        working_is_modified: bool,
        cache_file_name: Option<String>,
        uploaded_to_relay: bool,
        #[serde(default)]
        flow_variables: serde_json::Map<String, serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality_metrics: Option<QualityMetricsSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
        #[serde(default)]
        post_webhooks: Vec<RemoteWebhook>,
    },
    Failed {
        error: String,
        #[serde(default)]
        cancelled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality_metrics: Option<QualityMetricsSummary>,
        #[serde(default)]
        post_webhooks: Vec<RemoteWebhook>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeToServerMsg {
    Hello {
        #[serde(default)]
        provision: Option<NodeProvision>,
        node_id: Option<String>,
        name: String,
        token: String,
        os: String,
        arch: String,
        version: String,
        storage_mode: StorageMode,
        capabilities: NodeCapabilities,
    },
    Heartbeat {
        metrics: NodeMetrics,
        active_job_ids: Vec<String>,
    },
    JobProgress {
        #[serde(default)]
        written_bytes: Option<u64>,
        job_id: String,
        file_id: String,
        progress_pct: f64,
        fps: f64,
        speed: f64,
        eta_secs: Option<f64>,
        current_step: String,
        command_preview: Option<String>,
    },
    JobLog {
        job_id: String,
        lines: Vec<String>,
    },
    JobFinished {
        job_id: String,
        result: RemoteJobResult,
    },
    CapabilitiesUpdated {
        capabilities: NodeCapabilities,
    },
    PathMappingTestResult {
        request_id: String,
        checks: Vec<PathMappingCheckItem>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToNodeMsg {
    Welcome {
        node_id: String,
        /// Issued on initial enrollment so the remote node can persist and reuse its
        /// dedicated credential across reconnects without re-consuming the enrollment token.
        node_token: Option<String>,
        worker_limits: WorkerLimits,
        path_mappings: Vec<PathMapping>,
        storage_mode: StorageMode,
        paused: bool,
        lease_secs: u64,
    },
    AuthError {
        message: String,
    },
    ConfigUpdate {
        worker_limits: WorkerLimits,
        path_mappings: Vec<PathMapping>,
        storage_mode: StorageMode,
        paused: bool,
    },
    AssignJob {
        assignment: Box<RemoteJobAssignment>,
    },
    CancelJob {
        job_id: String,
    },
    StopAgent { restart: bool },
    RedetectCapabilities,
    TestPathMappings {
        request_id: String,
        server_paths: Vec<String>,
        path_mappings: Vec<PathMapping>,
    },
}

/// Enrollment preferences are only honored when consuming a new enrollment token.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NodeProvision {
    pub paused: bool,
    pub priority: Option<i32>,
    pub transcode_cpu: Option<u32>,
    pub transcode_gpu: Option<u32>,
    pub health_check: Option<u32>,
    pub health_check_gpu: Option<u32>,
    pub path_mappings: Vec<PathMapping>,
    pub excluded_library_ids: Vec<String>,
}

/// Normalize a path prefix for segment-boundary prefix matching across POSIX and Windows.
fn normalize_slashes(p: &str) -> String {
    p.trim().replace('\\', "/")
}

fn strip_trailing_slashes(p: &str) -> &str {
    // Keep bare "/" or "C:/" intact, strip trailing slashes on everything else.
    if p == "/" {
        return "/";
    }
    if p.len() == 3 && p.as_bytes()[1] == b':' && p.as_bytes()[2] == b'/' {
        return p;
    }
    p.trim_end_matches('/')
}

fn is_windows_style_prefix(p: &str) -> bool {
    let t = p.trim();
    t.contains('\\')
        || (t.len() >= 2 && t.as_bytes()[0].is_ascii_alphabetic() && t.as_bytes()[1] == b':')
        || t.starts_with("//")
}

/// Translate a server-side path to a remote node's local path using the longest matching
/// `PathMapping` on a clean path-segment boundary. Supports POSIX ↔ Windows (drive letters and
/// UNC shares) translation seamlessly.
pub fn translate_path(server_path: &str, mappings: &[PathMapping]) -> Option<String> {
    let norm_input_raw = normalize_slashes(server_path);
    let norm_input = strip_trailing_slashes(&norm_input_raw);
    if norm_input.is_empty() {
        return None;
    }

    let mut best: Option<(&PathMapping, usize, &str)> = None;

    for m in mappings {
        let srv_raw = normalize_slashes(&m.server_prefix);
        let srv = strip_trailing_slashes(&srv_raw);
        let node_pref = m.node_prefix.trim();
        if srv.is_empty() || node_pref.is_empty() {
            continue;
        }

        // Case-insensitive prefix comparison if the server prefix looks like Windows (e.g. C:/...)
        let case_insensitive = is_windows_style_prefix(&m.server_prefix);
        let matched_remainder: Option<&str> = if srv == "/" {
            norm_input.strip_prefix('/')
        } else if case_insensitive {
            let low_in = norm_input.to_ascii_lowercase();
            let low_srv = srv.to_ascii_lowercase();
            if low_in == low_srv {
                Some("")
            } else if low_in.starts_with(&low_srv) {
                let rest = &norm_input[srv.len()..];
                if srv.ends_with('/') {
                    // Drive roots like "C:/" already end with a separator boundary
                    Some(rest)
                } else if rest.starts_with('/') {
                    Some(&rest[1..])
                } else {
                    None
                }
            } else {
                None
            }
        } else if norm_input == srv {
            Some("")
        } else if let Some(rest) = norm_input.strip_prefix(srv) {
            if srv.ends_with('/') {
                Some(rest)
            } else if rest.starts_with('/') {
                Some(&rest[1..])
            } else {
                None
            }
        } else {
            None
        };

        if let Some(rem) = matched_remainder {
            let score = srv.len();
            if best.is_none_or(|(_, best_score, _)| score > best_score) {
                best = Some((m, score, rem));
            }
        }
    }

    let (mapping, _, remainder) = best?;
    let target_is_win = is_windows_style_prefix(&mapping.node_prefix);
    let sep = if target_is_win { '\\' } else { '/' };

    let mut base = mapping.node_prefix.trim().to_string();
    if target_is_win {
        base = base.replace('/', "\\");
        while base.len() > 3 && base.ends_with('\\') && !base.starts_with("\\\\") {
            base.pop();
        }
        if base.starts_with("\\\\") {
            while base.len() > 2 && base.ends_with('\\') {
                base.pop();
            }
        }
    } else if base != "/" {
        base = base.trim_end_matches('/').to_string();
    }

    if remainder.is_empty() {
        return Some(base);
    }

    let translated_rem = if target_is_win {
        remainder.replace('/', "\\")
    } else {
        remainder.to_string()
    };

    if base.ends_with(sep) {
        Some(format!("{base}{translated_rem}"))
    } else {
        Some(format!("{base}{sep}{translated_rem}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate_path_linux_to_windows_drive_and_unc() {
        let mappings = vec![
            PathMapping {
                server_prefix: "/media".into(),
                node_prefix: r"Z:\Media".into(),
            },
            PathMapping {
                server_prefix: "/media/4k".into(),
                node_prefix: r"\\nas\uhd".into(),
            },
        ];

        assert_eq!(
            translate_path("/media/movies/Inception.mkv", &mappings).as_deref(),
            Some(r"Z:\Media\movies\Inception.mkv")
        );
        // Longest-prefix wins
        assert_eq!(
            translate_path("/media/4k/Dune/Dune.mkv", &mappings).as_deref(),
            Some(r"\\nas\uhd\Dune\Dune.mkv")
        );
        // Segment boundary protection: /media2 must NOT match /media
        assert_eq!(translate_path("/media2/other.mkv", &mappings), None);
        // Exact prefix match
        assert_eq!(
            translate_path("/media/", &mappings).as_deref(),
            Some(r"Z:\Media")
        );
    }

    #[test]
    fn translate_path_windows_to_linux_case_insensitive() {
        let mappings = vec![PathMapping {
            server_prefix: r"D:\Library".into(),
            node_prefix: "/mnt/library/".into(),
        }];
        assert_eq!(
            translate_path(r"d:\library\TV\Show\S01E01.mkv", &mappings).as_deref(),
            Some("/mnt/library/TV/Show/S01E01.mkv")
        );
    }

    #[test]
    fn translate_path_windows_drive_root() {
        let mappings = vec![PathMapping {
            server_prefix: "/srv/media".into(),
            node_prefix: r"M:\".into(),
        }];
        assert_eq!(
            translate_path("/srv/media/clip.mp4", &mappings).as_deref(),
            Some(r"M:\clip.mp4")
        );
    }

    #[test]
    fn translate_path_windows_source_drive_root() {
        let mappings = vec![PathMapping {
            server_prefix: r"C:\".into(),
            node_prefix: "/mnt/c".into(),
        }];
        assert_eq!(
            translate_path(r"C:\Movies\file.mkv", &mappings).as_deref(),
            Some("/mnt/c/Movies/file.mkv")
        );
        assert_eq!(
            translate_path(r"c:\Movies\Sub\clip.mp4", &mappings).as_deref(),
            Some("/mnt/c/Movies/Sub/clip.mp4")
        );
        assert_eq!(
            translate_path(r"C:\", &mappings).as_deref(),
            Some("/mnt/c")
        );
        assert_eq!(translate_path(r"D:\Movies\file.mkv", &mappings), None);
    }
}
