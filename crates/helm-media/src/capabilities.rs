use helm_core::NodeCapabilities;
use tokio::process::Command;

async fn first_line_output(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().map(|l| l.trim().to_string())?;
    if line.is_empty() {
        None
    } else {
        Some(line)
    }
}

async fn test_ffmpeg_encoder(encoder: &str) -> bool {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin"]);

    if encoder.ends_with("_vaapi") {
        cmd.args([
            "-vaapi_device",
            "/dev/dri/renderD128",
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
    let ffmpeg_version = first_line_output("ffmpeg", &["-version"]).await;
    let ffprobe_version = first_line_output("ffprobe", &["-version"]).await;
    let handbrake_version = first_line_output("HandBrakeCLI", &["--version"]).await;
    let mkvpropedit_version = first_line_output("mkvpropedit", &["--version"]).await;
    let mkvmerge_version = first_line_output("mkvmerge", &["--version"]).await;

    let mut hw_encoders = Vec::new();
    if let Ok(enc_out) = Command::new("ffmpeg")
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
            ];
            for cand in candidates {
                if listing.contains(cand) && test_ffmpeg_encoder(cand).await {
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
    if gpus.is_empty() && std::path::Path::new("/dev/dri/renderD128").exists() {
        gpus.push("DRM/VAAPI Render Device (/dev/dri/renderD128)".to_string());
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
        hw_encoders,
        gpus,
        cpu_cores,
        total_memory_bytes: 0,
    }
}
