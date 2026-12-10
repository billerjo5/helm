use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use helm_core::TranscodeProfile;
use tokio::fs;

use crate::probe::{probe_file, MediaProbeSummary};

#[derive(Debug, Clone)]
pub struct VerifiedOutput {
    pub size_bytes: i64,
    pub probe: MediaProbeSummary,
}

static RESERVED_DESTINATIONS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

/// RAII guard that reserves a destination path in-process before copying or moving any bytes,
/// preventing concurrent workers (e.g. `Movie.mp4` and `Movie.avi` -> `Movie.mkv`) from colliding.
pub struct DestinationReservation {
    key: PathBuf,
}

impl DestinationReservation {
    pub fn acquire(destination_path: &Path) -> Result<Self> {
        let key = normalize_reservation_key(destination_path);
        let set = RESERVED_DESTINATIONS.get_or_init(|| Mutex::new(HashSet::new()));
        let mut guard = set
            .lock()
            .map_err(|_| anyhow!("destination reservation lock poisoned"))?;
        if !guard.insert(key.clone()) {
            return Err(anyhow!(
                "Destination path is already reserved by another active commit: {}",
                destination_path.display()
            ));
        }
        Ok(Self { key })
    }
}

impl Drop for DestinationReservation {
    fn drop(&mut self) {
        if let Some(set) = RESERVED_DESTINATIONS.get() {
            if let Ok(mut guard) = set.lock() {
                guard.remove(&self.key);
            }
        }
    }
}

fn normalize_reservation_key(path: &Path) -> PathBuf {
    if let Some(parent) = path.parent() {
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            if let Some(name) = path.file_name() {
                return canon_parent.join(name);
            }
        }
    }
    path.to_path_buf()
}

fn container_matches_target(detected: Option<&str>, target_container: &str) -> bool {
    let target = target_container.trim().trim_start_matches('.').to_lowercase();
    if target.is_empty() {
        return true;
    }
    let Some(det) = detected.map(|d| d.to_lowercase()) else {
        return false;
    };
    match target.as_str() {
        "mkv" => det.contains("matroska") || det.contains("webm"),
        "mp4" | "m4v" | "mov" => det.contains("mp4") || det.contains("mov") || det.contains("m4a"),
        "webm" => det.contains("webm") || det.contains("matroska"),
        other => det.contains(other),
    }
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

    if !container_matches_target(probe.container.as_deref(), &profile.target_container) {
        return Err(anyhow!(
            "Container mismatch: expected '{}' but ffprobe detected {:?}",
            profile.target_container,
            probe.container
        ));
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

/// Compute target path when replacing a file or writing into `output_dir`.
/// When `output_dir` is set, preserves sanitized relative subdirectories so files with the same
/// basename in different folders do not collide.
pub fn compute_destination_path(
    original_path: &Path,
    relative_path: &str,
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

    if let Some(out_root) = output_dir {
        let mut dest_dir = out_root.to_path_buf();
        if let Some(rel_parent) = Path::new(relative_path).parent() {
            for comp in rel_parent.components() {
                if let Component::Normal(seg) = comp {
                    dest_dir.push(seg);
                }
            }
        }
        return dest_dir.join(file_name);
    }

    let parent = original_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(file_name)
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) -> Result<()> {
    let d = std::fs::File::open(dir)
        .with_context(|| format!("open destination directory {} for fsync", dir.display()))?;
    d.sync_all()
        .with_context(|| format!("fsync destination directory {}", dir.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

/// Safely replace `original_path` (or write a guarded `output_dir` target) with `cache_file`
/// using destination reservation + temp copy + fsync + collision-safe commit + parent dir fsync.
///
/// Guarantees:
/// - Reserves `destination_path` before copying any bytes so concurrent workers cannot collide.
/// - Refuses to overwrite an unrelated existing file (or symlink) when `destination_path` is
///   neither `original_path` nor this file's own `owned_previous_output`.
/// - Allows guarded atomic replacement when rerunning an existing owned `output_path`.
/// - Never deletes `original_path` (or an older owned output) until `destination_path` and its
///   directory entry are durable.
pub async fn replace_file_safely(
    original_path: &Path,
    cache_file: &Path,
    destination_path: &Path,
    remove_original_if_different: bool,
    owned_previous_output: Option<&Path>,
    remove_previous_output_if_different: bool,
) -> Result<PathBuf> {
    let dest_dir = destination_path
        .parent()
        .ok_or_else(|| anyhow!("destination path has no parent"))?;
    fs::create_dir_all(dest_dir).await?;

    // Reserve destination BEFORE moving any bytes
    let _reservation = DestinationReservation::acquire(destination_path)?;

    let is_owned_target = destination_path == original_path
        || owned_previous_output.is_some_and(|prev| prev == destination_path);

    // Check symlink_metadata (catches regular files, dirs, AND broken symlinks) before copying bytes
    if !is_owned_target && fs::symlink_metadata(destination_path).await.is_ok() {
        return Err(anyhow!(
            "Destination already exists and is not owned by this source file: {} (refusing to overwrite)",
            destination_path.display()
        ));
    }

    let dest_name = destination_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dest = dest_dir.join(format!(".{dest_name}.{}.{nonce}.helm.tmp", std::process::id()));

    // Fast path: rename cache directly to tmp_dest on same filesystem; otherwise copy.
    if fs::rename(cache_file, &tmp_dest).await.is_err() {
        fs::copy(cache_file, &tmp_dest)
            .await
            .with_context(|| format!("copy cache {} -> {}", cache_file.display(), tmp_dest.display()))?;
    }

    // Fsync temp file contents on destination filesystem
    let sync_path = tmp_dest.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let f = std::fs::OpenOptions::new().read(true).open(&sync_path)?;
        f.sync_all()?;
        Ok(())
    })
    .await??;

    // Commit temp file into final destination.
    // For non-owned new targets, use atomic non-overwriting hard_link on Unix so pre-existing or
    // externally created files can NEVER be clobbered.
    let commit_res: Result<()> = if !is_owned_target {
        let tmp_c = tmp_dest.clone();
        let dst_c = destination_path.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            match std::fs::hard_link(&tmp_c, &dst_c) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&tmp_c);
                    Ok(())
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = std::fs::remove_file(&tmp_c);
                    Err(anyhow!(
                        "Destination already exists and is not owned by this source file: {} (refusing to overwrite)",
                        dst_c.display()
                    ))
                }
                Err(_) => {
                    // Fallback only for filesystems that do not support hard links (e.g., some SMB/FAT mounts)
                    if std::fs::symlink_metadata(&dst_c).is_ok() {
                        let _ = std::fs::remove_file(&tmp_c);
                        return Err(anyhow!(
                            "Destination already exists and is not owned by this source file: {} (refusing to overwrite)",
                            dst_c.display()
                        ));
                    }
                    std::fs::rename(&tmp_c, &dst_c).with_context(|| {
                        format!("rename {} -> {} failed", tmp_c.display(), dst_c.display())
                    })
                }
            }
        })
        .await?
    } else {
        fs::rename(&tmp_dest, destination_path)
            .await
            .with_context(|| {
                format!(
                    "atomic rename {} -> {} failed",
                    tmp_dest.display(),
                    destination_path.display()
                )
            })
    };

    if let Err(err) = commit_res {
        let _ = fs::remove_file(&tmp_dest).await;
        return Err(err);
    }

    // Sync destination parent directory BEFORE unlinking an old file with a different extension
    let dir_to_sync = dest_dir.to_path_buf();
    tokio::task::spawn_blocking(move || sync_parent_dir(&dir_to_sync)).await??;

    // If extension changed in-place (e.g. .mp4 -> .mkv), remove old file only AFTER new entry is durable
    if remove_original_if_different
        && original_path != destination_path
        && fs::metadata(original_path).await.is_ok()
    {
        let _ = fs::remove_file(original_path).await;
        if let Some(orig_dir) = original_path.parent() {
            let orig_dir_owned = orig_dir.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || sync_parent_dir(&orig_dir_owned)).await;
        }
    }

    // Only remove an older output_path when the caller verified no other library/file owns it.
    if remove_previous_output_if_different {
        if let Some(prev_out) = owned_previous_output {
            if prev_out != destination_path
                && prev_out != original_path
                && fs::metadata(prev_out).await.is_ok()
            {
                let _ = fs::remove_file(prev_out).await;
                if let Some(prev_dir) = prev_out.parent() {
                    let prev_dir_owned = prev_dir.to_path_buf();
                    let _ = tokio::task::spawn_blocking(move || sync_parent_dir(&prev_dir_owned)).await;
                }
            }
        }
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
    async fn refuses_to_overwrite_unrelated_existing_destination() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("Movie.mp4");
        let existing_mkv = tmp.path().join("Movie.mkv");
        let cache = tmp.path().join("cache.mkv");

        std::fs::write(&src, b"original mp4").unwrap();
        std::fs::write(&existing_mkv, b"unrelated existing mkv").unwrap();
        std::fs::write(&cache, b"new encoded mkv").unwrap();

        let err = replace_file_safely(&src, &cache, &existing_mkv, true, None, false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(&existing_mkv).unwrap(), b"unrelated existing mkv");
        assert!(src.exists());
    }

    #[tokio::test]
    async fn allows_guarded_rerun_replacing_owned_previous_output() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src").join("Movie.mp4");
        let out = tmp.path().join("out").join("Movie.mkv");
        let cache = tmp.path().join("cache.mkv");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::create_dir_all(out.parent().unwrap()).unwrap();

        std::fs::write(&src, b"original mp4").unwrap();
        std::fs::write(&out, b"previous helm output").unwrap();
        std::fs::write(&cache, b"updated helm output").unwrap();

        let final_path = replace_file_safely(&src, &cache, &out, false, Some(&out), false)
            .await
            .unwrap();
        assert_eq!(final_path, out);
        assert_eq!(std::fs::read(&out).unwrap(), b"updated helm output");
        assert!(src.exists(), "source must remain untouched in output_dir mode");
    }

    #[tokio::test]
    async fn preserves_previous_output_when_shared_with_downstream_library() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src").join("Movie.mp4");
        let prev_out = tmp.path().join("out1").join("Movie.mkv");
        let new_out = tmp.path().join("out2").join("Movie.mkv");
        let cache = tmp.path().join("cache.mkv");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::create_dir_all(prev_out.parent().unwrap()).unwrap();
        std::fs::create_dir_all(new_out.parent().unwrap()).unwrap();

        std::fs::write(&src, b"original mp4").unwrap();
        std::fs::write(&prev_out, b"downstream source mkv").unwrap();
        std::fs::write(&cache, b"new output mkv").unwrap();

        let final_path = replace_file_safely(&src, &cache, &new_out, false, Some(&prev_out), false)
            .await
            .unwrap();
        assert_eq!(final_path, new_out);
        assert!(
            prev_out.exists(),
            "previous output must stay untouched when remove_previous_output_if_different is false"
        );
    }

    #[test]
    fn destination_reservation_blocks_concurrent_collision() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("Movie.mkv");
        let guard = DestinationReservation::acquire(&dest).unwrap();
        assert!(DestinationReservation::acquire(&dest).is_err());
        drop(guard);
        assert!(DestinationReservation::acquire(&dest).is_ok());
    }

    #[test]
    fn output_dir_preserves_relative_subdirectories() {
        let out = Path::new("/output");
        let d1 = compute_destination_path(
            Path::new("/media/Action/Movie.mp4"),
            "Action/Movie.mp4",
            "mkv",
            Some(out),
        );
        let d2 = compute_destination_path(
            Path::new("/media/Drama/Movie.mp4"),
            "Drama/Movie.mp4",
            "mkv",
            Some(out),
        );
        assert_eq!(d1, PathBuf::from("/output/Action/Movie.mkv"));
        assert_eq!(d2, PathBuf::from("/output/Drama/Movie.mkv"));
        assert_ne!(d1, d2);
    }

    #[tokio::test]
    async fn end_to_end_synthetic_ffmpeg_transcode_and_atomic_replace() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("sample.mp4");
        let cache = tmp.path().join("cache.mkv");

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

        // Mismatched container check should fail
        let bad_profile = TranscodeProfile {
            target_container: "mp4".into(),
            ..profile.clone()
        };
        assert!(verify_output_file(&cache, orig_size, orig_probe.duration_secs, &bad_profile)
            .await
            .is_err());

        let dest = compute_destination_path(&src, "sample.mp4", "mkv", None);
        let final_path = replace_file_safely(&src, &cache, &dest, true, None, false).await.unwrap();
        assert_eq!(final_path, tmp.path().join("sample.mkv"));
        assert!(final_path.exists());
        assert!(!src.exists());
        assert!(!cache.exists());
    }
}
