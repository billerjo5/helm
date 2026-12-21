use helm_core::{NodeCapabilities, ToolOverrides};
use tokio::process::Command;

use crate::quality::resolve_vmaf_binary;
use crate::tools::{get_tool_overrides, resolve_tool_with_overrides, resolved_tool_paths, ToolKind};

async fn first_line_output(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
        return Some(line.to_string());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

#[cfg(target_os = "linux")]
fn discover_linux_drm_render_device() -> Option<String> {
    if let Ok(env_dev) = std::env::var("HELM_VAAPI_DEVICE") {
        let trimmed = env_dev.trim();
        if !trimmed.is_empty() && std::path::Path::new(trimmed).exists() {
            return Some(trimmed.to_string());
        }
    }
    if std::path::Path::new("/dev/dri/renderD128").exists() {
        return Some("/dev/dri/renderD128".to_string());
    }
    let mut entries: Vec<String> = std::fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("renderD"))
        .map(|name| format!("/dev/dri/{name}"))
        .collect();
    entries.sort();
    entries.into_iter().next()
}

async fn detect_ccextractor_version(bin: &str) -> Option<String> {
    if let Some(line) = first_line_output(bin, &["--version"]).await {
        return Some(line);
    }
    // Some CCExtractor builds print version header on `-h` or `-version` (possibly non-zero exit).
    for flag in ["-version", "-h"] {
        if let Ok(out) = Command::new(bin).arg(flag).output().await {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            if let Some(line) = combined
                .lines()
                .map(str::trim)
                .find(|l| l.to_ascii_lowercase().contains("ccextractor"))
            {
                return Some(line.to_string());
            }
        }
    }
    None
}

async fn test_ffmpeg_encoder(ffmpeg_bin: &str, encoder: &str, vaapi_device: Option<&str>) -> bool {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(["-v", "error", "-nostdin"]);

    if encoder.ends_with("_vaapi") {
        let dev = vaapi_device.unwrap_or("/dev/dri/renderD128");
        cmd.args([
            "-vaapi_device",
            dev,
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.1",
            "-vf",
            "format=nv12,hwupload",
            "-frames:v",
            "1",
            "-c:v",
            encoder,
            "-f",
            "null",
            "-",
        ]);
    } else {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.1",
            "-frames:v",
            "1",
            "-c:v",
            encoder,
            "-f",
            "null",
            "-",
        ]);
    }

    match cmd.output().await {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

pub async fn detect_capabilities() -> NodeCapabilities {
    let overrides = get_tool_overrides();
    detect_capabilities_with_overrides(&overrides).await
}

pub async fn detect_capabilities_with_overrides(overrides: &ToolOverrides) -> NodeCapabilities {
    let ffmpeg_bin = resolve_tool_with_overrides(ToolKind::Ffmpeg, overrides);
    let ffprobe_bin = resolve_tool_with_overrides(ToolKind::Ffprobe, overrides);
    let handbrake_bin = resolve_tool_with_overrides(ToolKind::HandBrake, overrides);
    let mkvpropedit_bin = resolve_tool_with_overrides(ToolKind::MkvPropEdit, overrides);
    let mkvmerge_bin = resolve_tool_with_overrides(ToolKind::MkvMerge, overrides);
    let ccextractor_bin = resolve_tool_with_overrides(ToolKind::CcExtractor, overrides);

    let ffmpeg_version = first_line_output(&ffmpeg_bin, &["-version"]).await;
    let ffprobe_version = first_line_output(&ffprobe_bin, &["-version"]).await;
    let handbrake_version = first_line_output(&handbrake_bin, &["--version"]).await;
    let mkvpropedit_version = first_line_output(&mkvpropedit_bin, &["--version"]).await;
    let mkvmerge_version = first_line_output(&mkvmerge_bin, &["--version"]).await;
    let ccextractor_version = detect_ccextractor_version(&ccextractor_bin).await;
    let vmaf_version = match resolve_vmaf_binary() {
        Some(bin) => first_line_output(&bin.to_string_lossy(), &["--version"]).await,
        None => None,
    };
    let tool_paths = resolved_tool_paths(overrides);

    #[cfg(target_os = "linux")]
    let linux_render_dev = discover_linux_drm_render_device();
    #[cfg(not(target_os = "linux"))]
    let linux_render_dev: Option<String> = None;

    let mut hw_encoders = Vec::new();
    if let Ok(enc_out) = Command::new(&ffmpeg_bin)
        .args(["-hide_banner", "-encoders"])
        .output()
        .await
    {
        if enc_out.status.success() {
            let listing = String::from_utf8_lossy(&enc_out.stdout);
            let candidates = [
                "hevc_nvenc",
                "h264_nvenc",
                "av1_nvenc",
                "hevc_vaapi",
                "h264_vaapi",
                "av1_vaapi",
                "hevc_qsv",
                "h264_qsv",
                "av1_qsv",
                "hevc_amf",
                "h264_amf",
                "av1_amf",
                "hevc_videotoolbox",
                "h264_videotoolbox",
                "hevc_rkmpp",
                "h264_rkmpp",
            ];
            for cand in candidates {
                if listing.contains(cand)
                    && test_ffmpeg_encoder(&ffmpeg_bin, cand, linux_render_dev.as_deref()).await
                {
                    hw_encoders.push(cand.to_string());
                }
            }
        }
    }

    let mut gpus = Vec::new();
    if let Ok(out) = Command::new("nvidia-smi")
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output()
        .await
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let name = line.trim();
                if !name.is_empty() {
                    gpus.push(name.to_string());
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    if std::path::Path::new("/dev/mpp_service").exists() {
        gpus.push("Rockchip RKMPP (/dev/mpp_service)".to_string());
    }

    #[cfg(target_os = "linux")]
    if let Some(ref dev) = linux_render_dev {
        if gpus.is_empty() || hw_encoders.iter().any(|e| e.ends_with("_vaapi")) {
            gpus.push(format!("DRM/VAAPI Render Device ({dev})"));
        }
    }

    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    NodeCapabilities {
        ffmpeg_version,
        ffprobe_version,
        handbrake_version,
        mkvpropedit_version,
        mkvmerge_version,
        ccextractor_version,
        vmaf_version,
        tool_paths,
        hw_encoders,
        gpus,
        cpu_cores,
        total_memory_bytes: 0,
    }
}
