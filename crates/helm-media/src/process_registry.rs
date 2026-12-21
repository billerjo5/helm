use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
struct TrackedEntry {
    pid: u32,
    binary: String,
    args_preview: String,
    started_at: Instant,
    started_at_iso: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackedProcessSnapshot {
    pub pid: u32,
    pub binary: String,
    pub command: String,
    pub started_at: String,
    pub elapsed_secs: u64,
}

fn registry() -> &'static Mutex<HashMap<u32, TrackedEntry>> {
    static REG: OnceLock<Mutex<HashMap<u32, TrackedEntry>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct TrackedProcessGuard {
    pid: Option<u32>,
}

impl Drop for TrackedProcessGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            if let Ok(mut map) = registry().lock() {
                map.remove(&pid);
            }
        }
    }
}

pub fn track_child(
    pid: Option<u32>,
    binary: impl Into<String>,
    args_preview: impl Into<String>,
) -> TrackedProcessGuard {
    if let Some(pid) = pid {
        let entry = TrackedEntry {
            pid,
            binary: binary.into(),
            args_preview: args_preview.into(),
            started_at: Instant::now(),
            started_at_iso: Utc::now().to_rfc3339(),
        };
        if let Ok(mut map) = registry().lock() {
            map.insert(pid, entry);
        }
    }
    TrackedProcessGuard { pid }
}

pub fn list_tracked_processes() -> Vec<TrackedProcessSnapshot> {
    let Ok(map) = registry().lock() else {
        return Vec::new();
    };
    let mut out: Vec<TrackedProcessSnapshot> = map
        .values()
        .map(|e| TrackedProcessSnapshot {
            pid: e.pid,
            binary: e.binary.clone(),
            command: e.args_preview.clone(),
            started_at: e.started_at_iso.clone(),
            elapsed_secs: e.started_at.elapsed().as_secs(),
        })
        .collect();
    out.sort_by_key(|p| p.pid);
    out
}

/// Gracefully terminate all tracked helper child processes (SIGTERM, brief wait, SIGKILL on Unix).
pub fn terminate_tracked_processes() -> usize {
    let pids: Vec<u32> = registry()
        .lock()
        .map(|m| m.keys().copied().collect())
        .unwrap_or_default();
    if pids.is_empty() {
        return 0;
    }

    #[cfg(unix)]
    {
        for &pid in &pids {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline {
            let any_alive = pids.iter().any(|&pid| unsafe {
                libc::kill(pid as libc::pid_t, 0) == 0
            });
            if !any_alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        for &pid in &pids {
            unsafe {
                if libc::kill(pid as libc::pid_t, 0) == 0 {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
        }
    }

    #[cfg(windows)]
    {
        for &pid in &pids {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output();
        }
    }

    pids.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn tracks_and_terminates_helper_child_process() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id().expect("child pid");
        let _guard = track_child(Some(pid), "sleep", "sleep 30");

        let listed = list_tracked_processes();
        assert!(listed.iter().any(|p| p.pid == pid && p.binary == "sleep"));

        let terminated = terminate_tracked_processes();
        assert!(terminated >= 1);

        let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .expect("child should exit after termination")
            .expect("wait");
        assert!(!status.success());

        drop(_guard);
        assert!(!list_tracked_processes().iter().any(|p| p.pid == pid));
    }
}
