use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sysinfo::{Pid, ProcessesToUpdate, System};

use crate::{ApiError, ApiResult, AppState};

pub const MIN_COMPATIBLE_NODE_VERSION: &str = "0.1.0";
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionCompatibility {
    pub compatible: bool,
    pub status: String,
    pub reason: String,
}

pub fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let base = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = base.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn evaluate_node_version(server_version: &str, node_version: &str) -> VersionCompatibility {
    let srv_trim = server_version.trim();
    let node_trim = node_version.trim();
    if node_trim.is_empty() {
        return VersionCompatibility {
            compatible: false,
            status: "incompatible".to_string(),
            reason: "Remote node did not report a version".to_string(),
        };
    }

    let (Some(srv), Some(node)) = (
        parse_semver_triplet(srv_trim),
        parse_semver_triplet(node_trim),
    ) else {
        // Non-semver test tags (e.g. "test") remain compatible when matching or in dev builds.
        let aligned = srv_trim == node_trim;
        return VersionCompatibility {
            compatible: true,
            status: if aligned { "aligned" } else { "compatible" }.to_string(),
            reason: if aligned {
                "Node matches server build tag".to_string()
            } else {
                format!("Non-semver build tags ({node_trim} vs {srv_trim}) allowed")
            },
        };
    };

    let min_ver = parse_semver_triplet(MIN_COMPATIBLE_NODE_VERSION).unwrap_or((0, 1, 0));
    if node < min_ver {
        return VersionCompatibility {
            compatible: false,
            status: "incompatible".to_string(),
            reason: format!(
                "Node version {node_trim} is below minimum supported version {MIN_COMPATIBLE_NODE_VERSION}"
            ),
        };
    }
    if node.0 != srv.0 {
        return VersionCompatibility {
            compatible: false,
            status: "incompatible".to_string(),
            reason: format!(
                "Major version mismatch: node is v{node_trim} while server is v{srv_trim}"
            ),
        };
    }
    if node == srv {
        VersionCompatibility {
            compatible: true,
            status: "aligned".to_string(),
            reason: format!("Node v{node_trim} matches server v{srv_trim}"),
        }
    } else if node < srv {
        VersionCompatibility {
            compatible: true,
            status: "upgrade_recommended".to_string(),
            reason: format!(
                "Node v{node_trim} is compatible with server v{srv_trim}; upgrade recommended"
            ),
        }
    } else {
        VersionCompatibility {
            compatible: true,
            status: "downgrade_recommended".to_string(),
            reason: format!(
                "Node v{node_trim} is newer than server v{srv_trim}; align versions for parity"
            ),
        }
    }
}

pub async fn get_system_version(State(state): State<AppState>) -> ApiResult<Value> {
    let web_bundle_version = crate::runtime::read_web_bundle_version(state.web_dir.as_deref());
    let version_mismatch = web_bundle_version
        .as_deref()
        .is_some_and(|w| w != state.version.as_str());
    Ok(Json(json!({
        "serverVersion": state.version,
        "webBundleVersion": web_bundle_version,
        "versionMismatch": version_mismatch,
        "minCompatibleNodeVersion": MIN_COMPATIBLE_NODE_VERSION,
        "protocolVersion": PROTOCOL_VERSION,
        "inContainer": state.runtime.in_container,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NodeVersionCheckRequest {
    pub node_version: Option<String>,
    pub node_id: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
}

pub async fn check_nodes_version(
    State(state): State<AppState>,
    payload: Option<Json<NodeVersionCheckRequest>>,
) -> ApiResult<Value> {
    let req = payload.map(|p| p.0).unwrap_or_default();
    let nodes = state.db.list_nodes().await?;

    let mut evaluated_nodes = Vec::new();
    for n in &nodes {
        if let Some(ref filter_id) = req.node_id {
            if n.id != *filter_id {
                continue;
            }
        }
        let compat = evaluate_node_version(&state.version, &n.version);
        evaluated_nodes.push(json!({
            "nodeId": n.id,
            "name": n.name,
            "isEmbedded": n.is_embedded,
            "status": n.status,
            "os": n.os,
            "arch": n.arch,
            "version": n.version,
            "compatible": compat.compatible,
            "alignmentStatus": compat.status,
            "reason": compat.reason,
        }));
    }

    let requested_check = req.node_version.as_deref().map(|v| {
        let compat = evaluate_node_version(&state.version, v);
        json!({
            "nodeVersion": v,
            "os": req.os,
            "arch": req.arch,
            "compatible": compat.compatible,
            "status": compat.status,
            "reason": compat.reason,
        })
    });

    let all_aligned = evaluated_nodes
        .iter()
        .all(|n| n["alignmentStatus"] == "aligned");
    let all_compatible = requested_check
        .as_ref()
        .and_then(|c| c["compatible"].as_bool())
        .unwrap_or_else(|| {
            evaluated_nodes
                .iter()
                .all(|n| n["compatible"].as_bool().unwrap_or(false))
        });

    Ok(Json(json!({
        "serverVersion": state.version,
        "minCompatibleNodeVersion": MIN_COMPATIBLE_NODE_VERSION,
        "protocolVersion": PROTOCOL_VERSION,
        "compatible": all_compatible,
        "allAligned": all_aligned,
        "checked": requested_check,
        "nodes": evaluated_nodes,
    })))
}

pub async fn get_process_info(State(state): State<AppState>) -> ApiResult<Value> {
    let self_pid = std::process::id();
    let tracked = helm_media::process_registry::list_tracked_processes();
    let active_workers = state.workers.worker_snapshot().await.unwrap_or_default();

    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);

    let self_info = sys.process(Pid::from_u32(self_pid)).map(|p| {
        json!({
            "pid": self_pid,
            "name": p.name().to_string_lossy(),
            "memoryBytes": p.memory(),
            "virtualMemoryBytes": p.virtual_memory(),
            "cpuUsagePct": p.cpu_usage(),
            "uptimeSecs": state.started_at.elapsed().as_secs(),
            "version": state.version,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        })
    }).unwrap_or_else(|| {
        json!({
            "pid": self_pid,
            "name": "helm",
            "memoryBytes": 0,
            "uptimeSecs": state.started_at.elapsed().as_secs(),
            "version": state.version,
        })
    });

    // Collect all descendant PIDs of the Helm server process via BFS.
    let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, proc_) in sys.processes() {
        if let Some(parent) = proc_.parent() {
            children_by_parent
                .entry(parent.as_u32())
                .or_default()
                .push(pid.as_u32());
        }
    }

    let mut descendant_pids: HashSet<u32> = HashSet::new();
    let mut queue = vec![self_pid];
    while let Some(cur) = queue.pop() {
        if let Some(kids) = children_by_parent.get(&cur) {
            for &kid in kids {
                if descendant_pids.insert(kid) {
                    queue.push(kid);
                }
            }
        }
    }

    let tracked_by_pid: HashMap<u32, &helm_media::process_registry::TrackedProcessSnapshot> =
        tracked.iter().map(|t| (t.pid, t)).collect();
    for t in &tracked {
        descendant_pids.insert(t.pid);
    }

    let mut children = Vec::new();
    let mut sorted_pids: Vec<u32> = descendant_pids.into_iter().collect();
    sorted_pids.sort_unstable();

    for pid in sorted_pids {
        let os_proc = sys.process(Pid::from_u32(pid));
        let tracked_entry = tracked_by_pid.get(&pid).copied();
        let name = os_proc
            .map(|p| p.name().to_string_lossy().to_string())
            .or_else(|| tracked_entry.map(|t| t.binary.clone()))
            .unwrap_or_else(|| "child".to_string());
        let command = tracked_entry
            .map(|t| t.command.clone())
            .unwrap_or_else(|| {
                os_proc
                    .map(|p| {
                        p.cmd()
                            .iter()
                            .map(|s| s.to_string_lossy().to_string())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default()
            });
        let parent_pid = os_proc
            .and_then(|p| p.parent())
            .map(|p| p.as_u32())
            .unwrap_or(self_pid);
        let elapsed_secs = tracked_entry
            .map(|t| t.elapsed_secs)
            .or_else(|| os_proc.map(|p| p.run_time()))
            .unwrap_or(0);
        let memory_bytes = os_proc.map(|p| p.memory()).unwrap_or(0);
        let cpu_usage_pct = os_proc.map(|p| p.cpu_usage()).unwrap_or(0.0);

        children.push(json!({
            "pid": pid,
            "parentPid": parent_pid,
            "name": name,
            "command": command,
            "trackedMediaHelper": tracked_entry.is_some(),
            "elapsedSecs": elapsed_secs,
            "memoryBytes": memory_bytes,
            "cpuUsagePct": cpu_usage_pct,
        }));
    }

    Ok(Json(json!({
        "server": self_info,
        "children": children,
        "trackedHelperCount": tracked.len(),
        "activeWorkerCount": active_workers.len(),
        "activeWorkers": active_workers,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RestartServerRequest {
    pub reason: Option<String>,
    pub delay_ms: Option<u64>,
}

pub async fn restart_server(
    State(state): State<AppState>,
    payload: Option<Json<RestartServerRequest>>,
) -> ApiResult<Value> {
    let req = payload.map(|p| p.0).unwrap_or_default();
    let reason = req
        .reason
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Administrator requested managed server restart".to_string());
    let cancelled_embedded = state.workers.cancel_all_embedded_jobs().await;
    let terminated_helpers = helm_media::process_registry::terminate_tracked_processes();
    let delay_ms = req.delay_ms.unwrap_or(150).min(5_000);

    let runtime = state.runtime.clone();
    let reason_clone = reason.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        let _ = runtime.request_restart(reason_clone, None, None);
    });

    Ok(Json(json!({
        "ok": true,
        "restarting": true,
        "pid": std::process::id(),
        "reason": reason,
        "cancelledEmbeddedJobs": cancelled_embedded,
        "terminatedHelpers": terminated_helpers,
        "inContainer": state.runtime.in_container,
    })))
}

pub async fn restart_ui(State(state): State<AppState>) -> ApiResult<Value> {
    let Some(ui_port) = state.runtime.ui_port else {
        return Err(ApiError::conflict(
            "Dedicated UI listener is not active. Start Helm with --ui-port / HELM_UI_PORT to restart the UI independently, or use POST /api/v1/system/restart.",
        ));
    };
    let count = state.runtime.trigger_ui_restart();
    Ok(Json(json!({
        "ok": true,
        "restarted": true,
        "uiPort": ui_port,
        "restartCount": count,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_version_negotiation_handles_aligned_compatible_and_incompatible_builds() {
        let aligned = evaluate_node_version("0.2.0", "0.2.0");
        assert!(aligned.compatible);
        assert_eq!(aligned.status, "aligned");

        let upgrade = evaluate_node_version("0.2.0", "0.1.5");
        assert!(upgrade.compatible);
        assert_eq!(upgrade.status, "upgrade_recommended");

        let downgrade = evaluate_node_version("0.1.0", "0.2.0");
        assert!(downgrade.compatible);
        assert_eq!(downgrade.status, "downgrade_recommended");

        let incompatible = evaluate_node_version("0.1.0", "2.0.0");
        assert!(!incompatible.compatible);
        assert_eq!(incompatible.status, "incompatible");

        let below_min = evaluate_node_version("0.1.0", "0.0.1");
        assert!(!below_min.compatible);
        assert_eq!(below_min.status, "incompatible");
    }
}
