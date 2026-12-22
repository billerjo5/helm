//! Cryptographic fingerprinting and OS-level identity verification for staged cache outputs.
//!
//! Persists a streaming SHA-256 digest at staging time (off the async runtime, without a
//! whole-file timeout) and re-verifies it immediately before manual or automatic publication so
//! substituted or corrupted cache files—including same-size replacements—are refused before
//! touching the original source file. Legacy rows staged without a recorded digest fail safe.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use helm_media::{probe_file, MediaProbeSummary};
use sha2::{Digest, Sha256};

use crate::WorkerManager;

const HASH_BUFFER_BYTES: usize = 256 * 1024;
const PREFLIGHT_STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// OS-level regular-file identity used to detect symlink swaps, atomic replacements, and
/// in-place mutations across staging, hashing, and pre-commit probing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub size_bytes: i64,
    pub mtime_ns: i128,
    #[cfg(unix)]
    pub ctime_ns: i128,
    #[cfg(unix)]
    pub dev: u64,
    #[cfg(unix)]
    pub ino: u64,
}

impl FileIdentity {
    fn from_metadata(meta: &std::fs::Metadata) -> Result<Self> {
        let size_bytes = i64::try_from(meta.len())
            .map_err(|_| anyhow!("Cached output size exceeds supported range"))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mtime_ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
            let ctime_ns = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
            Ok(Self {
                size_bytes,
                mtime_ns,
                ctime_ns,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }

        #[cfg(not(unix))]
        {
            use std::time::UNIX_EPOCH;
            let modified = meta
                .modified()
                .context("Failed to read cached output modification time")?;
            let mtime_ns = match modified.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_nanos() as i128,
                Err(e) => -(e.duration().as_nanos() as i128),
            };
            Ok(Self {
                size_bytes,
                mtime_ns,
            })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedOutputFingerprint {
    pub sha256: String,
    pub identity: FileIdentity,
}

pub fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn read_file_identity_blocking(path: &Path) -> Result<FileIdentity> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("Cached output missing or unreadable: {}", path.display()))?;
    ensure!(
        meta.file_type().is_file(),
        "Cached output is not a regular file: {}",
        path.display()
    );
    FileIdentity::from_metadata(&meta)
}

/// Read the OS-level regular-file identity of `path` off the async runtime without following symlinks.
pub async fn read_file_identity(path: &Path) -> Result<FileIdentity> {
    let path_owned: PathBuf = path.to_path_buf();
    tokio::task::spawn_blocking(move || read_file_identity_blocking(&path_owned))
        .await
        .context("Staged output metadata task failed")?
}

fn compute_staged_fingerprint_blocking(path: &Path) -> Result<StagedOutputFingerprint> {
    let lmeta_before = std::fs::symlink_metadata(path)
        .with_context(|| format!("Cached output missing or unreadable: {}", path.display()))?;
    ensure!(
        lmeta_before.file_type().is_file(),
        "Cached output is not a regular file: {}",
        path.display()
    );
    let expected_identity = FileIdentity::from_metadata(&lmeta_before)?;

    let mut file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open cached output: {}", path.display()))?;
    let fd_before = file
        .metadata()
        .with_context(|| format!("Failed to inspect cached output: {}", path.display()))?;
    ensure!(
        fd_before.file_type().is_file(),
        "Cached output is not a regular file: {}",
        path.display()
    );
    ensure!(
        FileIdentity::from_metadata(&fd_before)? == expected_identity,
        "Cached output changed while opening for fingerprint verification"
    );

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUFFER_BYTES];
    let mut total_read: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("Failed to read cached output: {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_read = total_read
            .checked_add(n as u64)
            .ok_or_else(|| anyhow!("Cached output size overflow during fingerprint hashing"))?;
    }

    ensure!(
        total_read == fd_before.len(),
        "Cached output changed during fingerprint hashing"
    );

    let fd_after = file
        .metadata()
        .with_context(|| format!("Failed to re-inspect cached output fd: {}", path.display()))?;
    let lmeta_after = std::fs::symlink_metadata(path).with_context(|| {
        format!(
            "Cached output disappeared during fingerprint hashing: {}",
            path.display()
        )
    })?;
    ensure!(
        lmeta_after.file_type().is_file(),
        "Cached output is no longer a regular file: {}",
        path.display()
    );
    ensure!(
        FileIdentity::from_metadata(&fd_after)? == expected_identity
            && FileIdentity::from_metadata(&lmeta_after)? == expected_identity,
        "Cached output changed during fingerprint hashing"
    );

    Ok(StagedOutputFingerprint {
        sha256: hex::encode(hasher.finalize()),
        identity: expected_identity,
    })
}

/// Stream-hash `path` with SHA-256 on the blocking thread pool (off the async runtime) while
/// guarding against symlinks, in-place writes, and atomic replacements during the read.
pub async fn compute_staged_fingerprint(path: &Path) -> Result<StagedOutputFingerprint> {
    let path_owned: PathBuf = path.to_path_buf();
    tokio::task::spawn_blocking(move || compute_staged_fingerprint_blocking(&path_owned))
        .await
        .context("Staged output fingerprint task failed")?
}

/// Compute a staged output fingerprint and confirm its size still matches the verified output size.
pub async fn fingerprint_staged_output(
    cache_path: &Path,
    expected_size_bytes: i64,
) -> Result<StagedOutputFingerprint> {
    let fp = compute_staged_fingerprint(cache_path).await?;
    ensure!(
        fp.identity.size_bytes == expected_size_bytes,
        "Staged output size changed before staging could be recorded (expected {} bytes, found {} bytes)",
        expected_size_bytes,
        fp.identity.size_bytes
    );
    Ok(fp)
}

/// Preflight verification run before manual or automatic staging approval commits `cache_path`.
///
/// - Uses bounded timeouts for metadata stat and `ffprobe`, while streaming SHA-256 verification
///   runs off the async runtime without a 30s whole-file deadline so large media files succeed.
/// - Fails safe with a clear error when a legacy staged row has no recorded SHA-256 fingerprint.
/// - Refuses any substituted or modified cache file, including same-size replacements.
pub async fn verify_staged_output_for_approval(
    cache_path: &Path,
    expected_size_bytes: Option<i64>,
    expected_sha256: Option<&str>,
) -> Result<(
    FileIdentity,
    MediaProbeSummary,
    helm_media::PublicationCheck,
)> {
    let initial_identity =
        tokio::time::timeout(PREFLIGHT_STEP_TIMEOUT, read_file_identity(cache_path))
            .await
            .map_err(|_| anyhow!("Staged output check timed out"))??;

    if expected_size_bytes != Some(initial_identity.size_bytes) {
        return Err(anyhow!("Cached output size changed since staging"));
    }

    let expected_sha256 = expected_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "Staged output is missing a recorded integrity fingerprint (legacy staged entry); reject and re-transcode before approving"
            )
        })?;
    ensure!(
        is_valid_sha256_hex(expected_sha256),
        "Staged output has an invalid recorded integrity fingerprint; reject and re-transcode before approving"
    );

    let probe = tokio::time::timeout(PREFLIGHT_STEP_TIMEOUT, probe_file(cache_path))
        .await
        .map_err(|_| anyhow!("Staged output probe timed out"))??;

    let after_identity =
        tokio::time::timeout(PREFLIGHT_STEP_TIMEOUT, read_file_identity(cache_path))
            .await
            .map_err(|_| anyhow!("Staged output recheck timed out"))??;

    if after_identity != initial_identity {
        return Err(anyhow!("Cached output changed during review"));
    }

    // Hash once at approval, on the destination filesystem after transfer. Hashing
    // the cache path here would leave a swap window while the commit is prepared.
    let expected = expected_sha256.to_owned();
    let check = Box::new(move |tmp_path: &Path| {
        let actual = compute_staged_fingerprint_blocking(tmp_path)?;
        ensure!(
            actual.sha256.eq_ignore_ascii_case(&expected),
            "Cached output fingerprint mismatch: staged file content changed or was replaced since staging"
        );
        Ok(())
    });
    Ok((after_identity, probe, check))
}

impl WorkerManager {
    /// Compute the staged cache file's SHA-256 fingerprint off the async runtime and persist
    /// the staged DB state atomically; removes the cache file if fingerprinting or persistence fails.
    pub(super) async fn stage_cache_output(
        &self,
        file_id: &str,
        job_id: Option<&str>,
        cache_path: &Path,
        expected_size_bytes: i64,
        source_size_bytes: i64,
        source_mtime_ms: i64,
        subtitles: helm_media::subtitles::PendingSubtitles,
    ) -> Result<()> {
        let payload = (!subtitles.is_empty())
            .then(|| serde_json::to_string(&subtitles))
            .transpose()?;
        let fp = match fingerprint_staged_output(cache_path, expected_size_bytes).await {
            Ok(fp) => fp,
            Err(err) => {
                let _ = tokio::fs::remove_file(cache_path).await;
                return Err(err);
            }
        };
        if let Err(err) = self
            .db
            .set_file_staged_with_subtitles(
                file_id,
                &cache_path.to_string_lossy(),
                fp.identity.size_bytes,
                source_size_bytes,
                source_mtime_ms,
                &fp.sha256,
                job_id,
                payload.as_deref(),
            )
            .await
        {
            let _ = tokio::fs::remove_file(cache_path).await;
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use helm_core::{FileStatus, HealthStatus, MediaFile, StagingExpireAction};
    use helm_db::{Database, UpsertScannedFile};
    use std::time::UNIX_EPOCH;

    const ORIGINAL_TITLE: &[u8] = b"ORIGINAL_STAGED_CLIP";
    const REPLACED_TITLE: &[u8] = b"REPLACED_STAGED_CLIP";

    fn write_tagged_mp4(path: &Path, title: &str) {
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:duration=0.2",
                "-c:v",
                "mpeg4",
                "-metadata",
            ])
            .arg(format!("title={title}"))
            .arg(path)
            .status()
            .expect("ffmpeg must be available for staged_identity tests");
        assert!(status.success(), "ffmpeg failed generating test clip");
    }

    /// Build a second valid, ffprobe-passing MP4 with the EXACT same byte length as `original`
    /// by swapping the fixed-length ASCII `title` metadata tag bytes in-place.
    fn make_same_size_valid_replacement(original: &[u8]) -> Vec<u8> {
        assert_eq!(ORIGINAL_TITLE.len(), REPLACED_TITLE.len());
        let pos = original
            .windows(ORIGINAL_TITLE.len())
            .position(|w| w == ORIGINAL_TITLE)
            .expect("original mp4 must contain ORIGINAL_STAGED_CLIP metadata marker");
        let mut replaced = original.to_vec();
        replaced[pos..pos + REPLACED_TITLE.len()].copy_from_slice(REPLACED_TITLE);
        assert_eq!(replaced.len(), original.len());
        assert_ne!(replaced, original);
        replaced
    }

    async fn setup_fixture(
        auto_expire_hours: i64,
        expire_action: StagingExpireAction,
    ) -> (
        tempfile::TempDir,
        Database,
        WorkerManager,
        PathBuf,
        PathBuf,
        MediaFile,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let db = Database::connect(&tmp.path().join("db")).await.unwrap();
        let lib = db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name": "StagedIdentityLib",
                    "sourcePaths": [src_dir],
                    "cacheDir": cache_dir,
                    "stagingMode": true,
                    "stagingAutoExpireHours": auto_expire_hours,
                    "stagingExpireAction": expire_action.as_str()
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        let workers = WorkerManager::new(
            db.clone(),
            tokio::sync::broadcast::channel(32).0,
            tmp.path().to_path_buf(),
            "test".into(),
        )
        .await
        .unwrap();

        let src_path = src_dir.join("movie.mp4");
        write_tagged_mp4(&src_path, "SOURCE_ORIGINAL_FILE");
        let src_meta = std::fs::metadata(&src_path).unwrap();
        let src_size = src_meta.len() as i64;
        let src_mtime_ms = src_meta
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        let (file, _) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: src_path.to_string_lossy().into_owned(),
                relative_path: "movie.mp4".into(),
                file_name: "movie.mp4".into(),
                extension: "mp4".into(),
                size_bytes: src_size,
                mtime_ms: src_mtime_ms,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Healthy,
                container: Some("mp4".into()),
                video_codec: Some("mpeg4".into()),
                video_width: Some(32),
                video_height: Some(32),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec![],
                subtitle_codecs: vec![],
                duration_secs: Some(0.2),
                bitrate_bps: Some(10_000),
                probe_json: None,
            })
            .await
            .unwrap();

        let cache_path = cache_dir.join("staged-output.mp4");
        write_tagged_mp4(&cache_path, std::str::from_utf8(ORIGINAL_TITLE).unwrap());
        let cache_size = std::fs::metadata(&cache_path).unwrap().len() as i64;
        workers
            .stage_cache_output(
                &file.id,
                Some("fixture-job"),
                &cache_path,
                cache_size,
                src_size,
                src_mtime_ms,
                Default::default(),
            )
            .await
            .unwrap();

        (tmp, db, workers, src_path, cache_path, file)
    }

    #[tokio::test]
    async fn approving_after_an_external_source_edit_keeps_the_new_source() {
        let (_tmp, _db, workers, source, cache, file) =
            setup_fixture(0, StagingExpireAction::Reject).await;
        std::fs::write(&source, b"newer source").unwrap();
        let err = workers
            .apply_staging_verdict(&file.id, true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Original source file changed"),
            "{err}"
        );
        assert_eq!(std::fs::read(source).unwrap(), b"newer source");
        assert!(cache.exists());
    }

    #[tokio::test]
    async fn replacement_after_preflight_is_caught_before_publication() {
        let (_tmp, db, _workers, source, cache, file) =
            setup_fixture(0, StagingExpireAction::Reject).await;
        let original = std::fs::read(&source).unwrap();
        let bytes = std::fs::read(&cache).unwrap();
        let sha = db.get_file_staged_output_sha256(&file.id).await.unwrap();
        let (_, _, check) =
            verify_staged_output_for_approval(&cache, Some(bytes.len() as i64), sha.as_deref())
                .await
                .unwrap();
        std::fs::write(&cache, make_same_size_valid_replacement(&bytes)).unwrap();
        let err = helm_media::replace_file_safely_checked(
            &source,
            &cache,
            &source,
            false,
            None,
            false,
            Some(check),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("fingerprint mismatch"));
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(cache.exists());
        assert_eq!(
            std::fs::read_dir(source.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[tokio::test]
    async fn same_size_replacement_refused_on_manual_and_automatic_approval() {
        // 1. Manual approval refuses a valid same-size replacement MP4 and preserves the source.
        {
            let (_tmp, db, workers, src_path, cache_path, file) =
                setup_fixture(0, StagingExpireAction::Reject).await;
            let orig_source_bytes = std::fs::read(&src_path).unwrap();
            let orig_staged_bytes = std::fs::read(&cache_path).unwrap();
            let replacement = make_same_size_valid_replacement(&orig_staged_bytes);

            // Sanity check: replacement is itself a valid ffprobe-passing media file of identical size.
            let probe_check_path = cache_path.with_extension("check.mp4");
            std::fs::write(&probe_check_path, &replacement).unwrap();
            assert!(probe_file(&probe_check_path).await.is_ok());
            std::fs::remove_file(&probe_check_path).unwrap();

            std::fs::write(&cache_path, &replacement).unwrap();
            assert_eq!(
                std::fs::metadata(&cache_path).unwrap().len() as usize,
                orig_staged_bytes.len()
            );

            let err = workers
                .apply_staging_verdict(&file.id, true)
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("fingerprint mismatch"),
                "expected fingerprint mismatch error, got: {err}"
            );
            assert_eq!(
                std::fs::read(&src_path).unwrap(),
                orig_source_bytes,
                "original source must remain untouched after refusing substituted cache"
            );
            let after = db.get_file(&file.id).await.unwrap().unwrap();
            assert_eq!(after.status, FileStatus::Staged);
        }

        // 2. Automatic expiry approval refuses a same-size replacement, cleans up cache, and errors.
        {
            let (_tmp, db, workers, src_path, cache_path, file) =
                setup_fixture(1, StagingExpireAction::Approve).await;
            let orig_source_bytes = std::fs::read(&src_path).unwrap();
            let orig_staged_bytes = std::fs::read(&cache_path).unwrap();
            let replacement = make_same_size_valid_replacement(&orig_staged_bytes);
            std::fs::write(&cache_path, &replacement).unwrap();

            let two_hours_ago = (Utc::now() - ChronoDuration::hours(2)).to_rfc3339();
            db.set_file_staged_at(&file.id, &two_hours_ago)
                .await
                .unwrap();

            let processed = workers.process_expired_staged_files().await.unwrap();
            assert_eq!(processed, 1);
            assert!(
                !cache_path.exists(),
                "substituted cache file must be removed after failed auto-approve"
            );
            assert_eq!(
                std::fs::read(&src_path).unwrap(),
                orig_source_bytes,
                "original source must remain untouched after failed auto-approve"
            );
            let after = db.get_file(&file.id).await.unwrap().unwrap();
            assert_eq!(after.status, FileStatus::Error);
            let err_msg = after.last_error.as_deref().unwrap_or("");
            assert!(
                err_msg.contains("Staged auto-approve") && err_msg.contains("fingerprint mismatch"),
                "unexpected auto-approve error: {err_msg}"
            );
            assert_eq!(
                db.get_file_staged_output_sha256(&file.id).await.unwrap(),
                None
            );
        }
    }

    #[tokio::test]
    async fn legacy_staged_row_without_fingerprint_fails_safe_on_approval_but_allows_rejection() {
        // 1. Manual approval refuses legacy row (NULL sha256) with clear error; rejection succeeds.
        {
            let (_tmp, db, workers, src_path, cache_path, file) =
                setup_fixture(0, StagingExpireAction::Reject).await;
            let orig_source_bytes = std::fs::read(&src_path).unwrap();
            sqlx::query("UPDATE media_files SET staged_output_sha256 = NULL WHERE id = ?")
                .bind(&file.id)
                .execute(db.pool())
                .await
                .unwrap();

            let err = workers
                .apply_staging_verdict(&file.id, true)
                .await
                .unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains("missing a recorded integrity fingerprint") && msg.contains("legacy"),
                "expected clear legacy fingerprint error, got: {msg}"
            );
            assert_eq!(std::fs::read(&src_path).unwrap(), orig_source_bytes);
            assert_eq!(
                db.get_file(&file.id).await.unwrap().unwrap().status,
                FileStatus::Staged
            );

            // Rejecting a legacy staged row must still succeed and clean up its cache file.
            let rejected = workers
                .apply_staging_verdict(&file.id, false)
                .await
                .unwrap();
            assert_eq!(rejected.status, FileStatus::Skipped);
            assert!(!cache_path.exists());
        }

        // 2. Auto-approve refuses legacy row (NULL sha256) cleanly and preserves the source.
        {
            let (_tmp, db, workers, src_path, cache_path, file) =
                setup_fixture(1, StagingExpireAction::Approve).await;
            let orig_source_bytes = std::fs::read(&src_path).unwrap();
            sqlx::query("UPDATE media_files SET staged_output_sha256 = NULL WHERE id = ?")
                .bind(&file.id)
                .execute(db.pool())
                .await
                .unwrap();
            let two_hours_ago = (Utc::now() - ChronoDuration::hours(2)).to_rfc3339();
            db.set_file_staged_at(&file.id, &two_hours_ago)
                .await
                .unwrap();

            let processed = workers.process_expired_staged_files().await.unwrap();
            assert_eq!(processed, 1);
            assert!(!cache_path.exists());
            assert_eq!(std::fs::read(&src_path).unwrap(), orig_source_bytes);
            let after = db.get_file(&file.id).await.unwrap().unwrap();
            assert_eq!(after.status, FileStatus::Error);
            let err_msg = after.last_error.as_deref().unwrap_or("");
            assert!(
                err_msg.contains("missing a recorded integrity fingerprint"),
                "unexpected legacy auto-approve error: {err_msg}"
            );
        }
    }

    #[tokio::test]
    async fn untouched_staged_output_approves_manually_and_automatically() {
        // Manual approval succeeds when fingerprint matches.
        {
            let (_tmp, db, workers, src_path, cache_path, file) =
                setup_fixture(0, StagingExpireAction::Reject).await;
            let expected_bytes = std::fs::read(&cache_path).unwrap();

            let approved = workers.apply_staging_verdict(&file.id, true).await.unwrap();
            assert_eq!(approved.status, FileStatus::Completed);
            assert_eq!(std::fs::read(&src_path).unwrap(), expected_bytes);
            let storage = db.storage_report(None, None, None, None).await.unwrap();
            assert_eq!(storage.changes, 1);
            assert_eq!(
                storage.space_saved_bytes,
                file.size_bytes - expected_bytes.len() as i64
            );
            assert_eq!(
                db.get_file_staged_output_sha256(&file.id).await.unwrap(),
                None
            );
        }

        // Auto-approval succeeds when fingerprint matches.
        {
            let (_tmp, db, workers, src_path, cache_path, file) =
                setup_fixture(1, StagingExpireAction::Approve).await;
            let expected_bytes = std::fs::read(&cache_path).unwrap();
            let two_hours_ago = (Utc::now() - ChronoDuration::hours(2)).to_rfc3339();
            db.set_file_staged_at(&file.id, &two_hours_ago)
                .await
                .unwrap();

            let processed = workers.process_expired_staged_files().await.unwrap();
            assert_eq!(processed, 1);
            assert_eq!(std::fs::read(&src_path).unwrap(), expected_bytes);
            let storage = db.storage_report(None, None, None, None).await.unwrap();
            assert_eq!(storage.changes, 1);
            assert_eq!(
                storage.space_saved_bytes,
                file.size_bytes - expected_bytes.len() as i64
            );
            let after = db.get_file(&file.id).await.unwrap().unwrap();
            assert_eq!(after.status, FileStatus::Completed);
            assert_eq!(
                db.get_file_staged_output_sha256(&file.id).await.unwrap(),
                None
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_cache_substitution_is_refused() {
        let (_tmp, db, workers, src_path, cache_path, file) =
            setup_fixture(0, StagingExpireAction::Reject).await;
        let orig_source_bytes = std::fs::read(&src_path).unwrap();
        let decoy = cache_path.with_extension("decoy.mp4");
        std::fs::copy(&cache_path, &decoy).unwrap();
        std::fs::remove_file(&cache_path).unwrap();
        std::os::unix::fs::symlink(&decoy, &cache_path).unwrap();

        let err = workers
            .apply_staging_verdict(&file.id, true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not a regular file"),
            "expected symlink rejection error, got: {err}"
        );
        assert_eq!(std::fs::read(&src_path).unwrap(), orig_source_bytes);
        assert_eq!(
            db.get_file(&file.id).await.unwrap().unwrap().status,
            FileStatus::Staged
        );
    }
    #[tokio::test]
    async fn pending_subtitles_follow_manual_and_expiry_verdicts() {
        use helm_media::subtitles::{PendingSubtitle, PendingSubtitles};
        for (approve, automatic, only) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, true, false),
            (true, false, true),
        ] {
            let action = if approve {
                StagingExpireAction::Approve
            } else {
                StagingExpireAction::Reject
            };
            let (_tmp, db, workers, src, cache, file) = setup_fixture(1, action).await;
            let original = std::fs::read(&src).unwrap();
            let replacement = std::fs::read(&cache).unwrap();
            let old = src.with_extension("eng.srt");
            let new = src.with_extension("jpn.srt");
            std::fs::write(&old, "before").unwrap();
            let mut batch = PendingSubtitles {
                subtitles_only: only,
                ..Default::default()
            };
            for dest in [&old, &new] {
                let mut sub = PendingSubtitle::capture(dest, true).unwrap().unwrap();
                sub.text = "approved".into();
                batch.files.push(sub);
            }
            workers
                .stage_cache_output(
                    &file.id,
                    None,
                    &cache,
                    replacement.len() as i64,
                    file.size_bytes,
                    file.mtime_ms,
                    batch,
                )
                .await
                .unwrap();
            assert_eq!(std::fs::read_to_string(&old).unwrap(), "before");
            assert!(!new.exists());
            if automatic {
                db.set_file_staged_at(
                    &file.id,
                    &(Utc::now() - ChronoDuration::hours(2)).to_rfc3339(),
                )
                .await
                .unwrap();
                assert_eq!(workers.process_expired_staged_files().await.unwrap(), 1);
            } else {
                workers
                    .apply_staging_verdict(&file.id, approve)
                    .await
                    .unwrap();
            }
            assert_eq!(
                std::fs::read_to_string(&old).unwrap(),
                if approve { "approved" } else { "before" }
            );
            assert_eq!(new.exists(), approve);
            assert_eq!(
                std::fs::read(&src).unwrap(),
                if approve && !only {
                    replacement
                } else {
                    original
                }
            );
            assert!(!cache.exists());
            assert!(db
                .get_file_staged_subtitles(&file.id)
                .await
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn changed_subtitle_blocks_the_entire_staged_commit_and_allows_rejection() {
        use helm_media::subtitles::{PendingSubtitle, PendingSubtitles};
        let (_tmp, db, workers, src, cache, file) =
            setup_fixture(0, StagingExpireAction::Reject).await;
        let original = std::fs::read(&src).unwrap();
        let old = src.with_extension("eng.srt");
        let new = src.with_extension("jpn.srt");
        std::fs::write(&old, "before").unwrap();
        let mut batch = PendingSubtitles::default();
        for dest in [&new, &old] {
            let mut sub = PendingSubtitle::capture(dest, true).unwrap().unwrap();
            sub.text = "pending".into();
            batch.files.push(sub);
        }
        workers
            .stage_cache_output(
                &file.id,
                None,
                &cache,
                std::fs::metadata(&cache).unwrap().len() as i64,
                file.size_bytes,
                file.mtime_ms,
                batch,
            )
            .await
            .unwrap();
        std::fs::write(&old, "edited").unwrap();
        let err = workers
            .apply_staging_verdict(&file.id, true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("changed since extraction"),
            "{err}"
        );
        assert!(cache.exists());
        assert_eq!(
            db.get_file(&file.id).await.unwrap().unwrap().status,
            FileStatus::Staged
        );
        workers
            .apply_staging_verdict(&file.id, false)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "edited");
        assert!(!new.exists());
        assert_eq!(std::fs::read(&src).unwrap(), original);
    }
}
