use std::time::Duration;
use tokio::process::Command;

const GPU_QUERY_TIMEOUT: Duration = Duration::from_secs(3);

/// Query live GPU utilization (%) and VRAM used/total (MB) with strict timeouts and `kill_on_drop`
/// so a stalled driver utility can never hang telemetry or starve worker heartbeats.
pub async fn query_gpu_metrics() -> (Option<f32>, Option<u64>, Option<u64>) {
    if let Some(nvidia) = query_nvidia_smi().await {
        return nvidia;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(Some(sysfs)) = tokio::time::timeout(GPU_QUERY_TIMEOUT, query_linux_drm_sysfs()).await {
            return sysfs;
        }
    }
    (None, None, None)
}

async fn query_nvidia_smi() -> Option<(Option<f32>, Option<u64>, Option<u64>)> {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=utilization.gpu,memory.used,memory.total",
        "--format=csv,noheader,nounits",
    ])
    .kill_on_drop(true);

    let out = tokio::time::timeout(GPU_QUERY_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next()?;
    let parts: Vec<&str> = first.split(',').map(|s| s.trim()).collect();
    if parts.len() >= 3 {
        let util = parts[0].parse::<f32>().ok();
        let used = parts[1].parse::<u64>().ok();
        let total = parts[2].parse::<u64>().ok();
        if util.is_some() || total.is_some() {
            return Some((util, used, total));
        }
    }
    None
}

#[cfg(target_os = "linux")]
async fn query_linux_drm_sysfs() -> Option<(Option<f32>, Option<u64>, Option<u64>)> {
    let mut entries = tokio::fs::read_dir("/sys/class/drm").await.ok()?;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("card") || name_str.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let busy = tokio::fs::read_to_string(dev.join("gpu_busy_percent"))
            .await
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok());
        let vram_used = tokio::fs::read_to_string(dev.join("mem_info_vram_used"))
            .await
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|b| b / (1024 * 1024));
        let vram_total = tokio::fs::read_to_string(dev.join("mem_info_vram_total"))
            .await
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|b| b / (1024 * 1024));
        if busy.is_some() || vram_total.is_some() {
            return Some((busy, vram_used, vram_total));
        }
    }
    None
}
