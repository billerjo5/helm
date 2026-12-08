use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use helm_core::TranscodeProfile;
use tokio::fs;

use crate::probe::{probe_file, MediaProbeSummary};

#[derive(Debug, Clone)]
pub struct VerifiedOutput {
    pub size_bytes: i64,
    pub probe: MediaProbeSummary,
}

/// Verify an encoded cache output before replacing or staging the original file.
pub async fn verify_output_file(
    output_path: &Path,
    original_size_bytes: i64,
    original_duration_secs: Option<f64>,
    profile: &TranscodeProfile,
) -> Result<VerifiedOutput> {
    let meta = fs::metadata(output_path)
        .await
        .with_context(|| format!("encoded output missing at {}", output_path.display()))?;
    let size_bytes = meta.len() as i64;
    if size_bytes == 0 {
        return Err(anyhow!("Encoded output file is empty (0 bytes)"));
    }

    let probe = probe_file(output_path)
        .await
        .context("post-encode ffprobe verification failed")?;

    if probe.video_codec.is_none() && probe.audio_codecs.is_empty() {
        return Err(anyhow!("Encoded output contains no playable streams"));
    }

    if let (Some(orig_dur), Some(new_dur)) = (original_duration_secs, probe.duration_secs) {
        if orig_dur > 5.0 {
            let diff_pct = ((new_dur - orig_dur).abs() / orig_dur) * 100.0;
            let tol = profile.duration_tolerance_pct.max(1.0);
            if diff_pct > tol {
                return Err(anyhow!(
                    "Duration mismatch after encode: original {:.1}s vs output {:.1}s ({:.1}% > {:.1}% tolerance)",
                    orig_dur,
                    new_dur,
                    diff_pct,
                    tol
                ));
            }
        }
    }

    if profile.reject_if_larger && original_size_bytes > 0 && size_bytes >= original_size_bytes {
        return Err(anyhow!(
            "Output ({} bytes) is not smaller than original ({} bytes) and reject_if_larger is enabled",
            size_bytes,
            original_size_bytes
        ));
    }

    Ok(VerifiedOutput { size_bytes, probe })
}

/// Compute target path when replacing a file (respecting container extension changes or optional output_dir).
pub fn compute_destination_path(
    original_path: &Path,
    target_container: &str,
    output_dir: Option<&Path>,
) -> PathBuf {
    let stem = original_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = target_container.trim().trim_start_matches('.');
    let file_name = if ext.is_empty() {
        original_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("output.mkv")
            .to_string()
    } else {
        format!("{stem}.{ext}")
    };

    let parent = output_dir
        .or_else(|| original_path.parent())
        .unwrap_or_else(|| Path::new("."));
    parent.join(file_name)
}

/// Safely replace `original_path` with `cache_file` using temp copy + fsync + atomic rename.
/// Never truncates or deletes `original_path` until the new file is safely synced on the destination filesystem.
pub async fn replace_file_safely(
    original_path: &Path,
    cache_file: &Path,
    destination_path: &Path,
    remove_original_if_different: bool,
) -> Result<PathBuf> {
    let dest_dir = destination_path
        .parent()
        .ok_or_else(|| anyhow!("destination path has no parent"))?;
    fs::create_dir_all(dest_dir).await?;

    let dest_name = destination_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    let tmp_dest = dest_dir.join(format!(".{dest_name}.helm.tmp"));

    // Fast path: attempt rename directly to tmp_dest if on same filesystem; otherwise copy + sync.
    if fs::rename(cache_file, &tmp_dest).await.is_err() {
        fs::copy(cache_file, &tmp_dest)
            .await
            .with_context(|| format!("copy cache {} -> {}", cache_file.display(), tmp_dest.display()))?;
    }

    // Fsync temp file on destination filesystem
    let sync_path = tmp_dest.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let f = std::fs::OpenOptions::new().read(true).open(&sync_path)?;
        f.sync_all()?;
        Ok(())
    })
    .await??;

    // Atomic rename into final destination
    if let Err(err) = fs::rename(&tmp_dest, destination_path).await {
        let _ = fs::remove_file(&tmp_dest).await;
        return Err(err).with_context(|| {
            format!(
                "atomic rename {} -> {} failed",
                tmp_dest.display(),
                destination_path.display()
            )
        });
    }

    // If extension changed (e.g. .mp4 -> .mkv), remove old file only AFTER new file is committed
    if remove_original_if_different
        && original_path != destination_path
        && fs::metadata(original_path).await.is_ok()
    {
        let _ = fs::remove_file(original_path).await;
    }

    // Clean up cache file if copy path was used
    if fs::metadata(cache_file).await.is_ok() {
        let _ = fs::remove_file(cache_file).await;
    }

    Ok(destination_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{build_ffmpeg_command, run_transcode};
    use helm_core::{HwAccelPreference, MediaEngine, NodeCapabilities};
    use tempfile::TempDir;
    use tokio::process::Command;
    use tokio::sync::{mpsc, watch};

    #[tokio::test]
    async fn end_to_end_synthetic_ffmpeg_transcode_and_atomic_replace() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("sample.mp4");
        let cache = tmp.path().join("cache.mkv");

        // Generate tiny 2-second H.264 synthetic clip
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=2:size=320x240:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "800k",
                "-c:a",
                "aac",
            ])
            .arg(&src)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success(), "ffmpeg testsrc failed");

        let orig_probe = probe_file(&src).await.unwrap();
        assert_eq!(orig_probe.video_codec.as_deref(), Some("h264"));
        assert_eq!(orig_probe.video_width, Some(320));

        let profile = TranscodeProfile {
            enabled: true,
            engine: MediaEngine::Ffmpeg,
            target_codec: "hevc".into(),
            target_container: "mkv".into(),
            hw_accel: HwAccelPreference::Cpu,
            quality: 32,
            preset: "ultrafast".into(),
            audio_mode: "copy".into(),
            reject_if_larger: false,
            ..Default::default()
        };

        let built = build_ffmpeg_command(&src, &cache, &profile, &NodeCapabilities::default());
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);

        let outcome = run_transcode(&built, MediaEngine::Ffmpeg, orig_probe.duration_secs, ptx, ltx, crx)
            .await
            .unwrap();
        assert_eq!(outcome.exit_code, 0);
        assert!(prx.try_recv().is_ok());

        let orig_size = std::fs::metadata(&src).unwrap().len() as i64;
        let verified = verify_output_file(&cache, orig_size, orig_probe.duration_secs, &profile)
            .await
            .unwrap();
        assert_eq!(verified.probe.video_codec.as_deref(), Some("hevc"));

        let dest = compute_destination_path(&src, "mkv", None);
        let final_path = replace_file_safely(&src, &cache, &dest, true).await.unwrap();
        assert_eq!(final_path, tmp.path().join("sample.mkv"));
        assert!(final_path.exists());
        assert!(!src.exists());
        assert!(!cache.exists());
    }
}
