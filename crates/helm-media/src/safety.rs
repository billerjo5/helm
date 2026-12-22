use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, ensure, Context, Result};
use helm_core::TranscodeProfile;
use tokio::fs;

use crate::probe::{probe_file, MediaProbeSummary};

/// Return the source metadata and, when requested, a link count if the file has aliases.
/// A protected source must have a known link count before any write can proceed.
pub async fn source_metadata(
    path: &Path,
    check_links: bool,
) -> Result<(std::fs::Metadata, Option<i64>)> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    ensure!(meta.is_file(), "Source is no longer a regular file");
    let hardlinks = if check_links {
        #[cfg(unix)]
        let count = std::os::unix::fs::MetadataExt::nlink(&meta);
        #[cfg(windows)]
        let count = {
            let file = tokio::fs::File::open(path).await?.into_std().await;
            winapi_util::file::information(&file)?.number_of_links()
        };
        #[cfg(not(any(unix, windows)))]
        let count = 0u64;
        ensure!(count > 0, "Could not determine source link count");
        (count > 1).then_some(count as i64)
    } else {
        None
    };
    Ok((meta, hardlinks))
}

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
    if target.is_empty() || target == helm_core::ORIGINAL_CONTAINER {
        return true;
    }
    let Some(det) = detected.map(|d| d.to_lowercase()) else {
        return false;
    };
    match target.as_str() {
        "mkv" | "mka" | "mks" => det.contains("matroska") || det.contains("webm"),
        "mp4" | "m4v" | "mov" | "m4a" | "3gp" => {
            det.contains("mp4") || det.contains("mov") || det.contains("m4a")
        }
        "webm" => det.contains("webm") || det.contains("matroska"),
        "ts" | "m2ts" | "mts" => det.contains("mpegts"),
        "mpg" | "mpeg" | "vob" => det.contains("mpeg") || det.contains("vob") || det.contains("svcd"),
        "ogg" | "oga" | "ogv" | "opus" | "ogm" => det.contains("ogg") || det.contains("opus"),
        "wmv" | "wma" | "asf" => det.contains("asf"),
        "aif" | "aiff" => det.contains("aiff"),
        other => det.split(',').any(|part| part.trim() == other) || det.contains(other),
    }
}

pub fn verify_duration_tolerance(
    original_duration_secs: Option<f64>,
    output_duration_secs: Option<f64>,
    profile: &TranscodeProfile,
) -> Result<()> {
    if let Some(max_diff_secs) = profile.duration_tolerance_secs {
        if !max_diff_secs.is_finite() || !(0.0..=3600.0).contains(&max_diff_secs) {
            return Err(anyhow!(
                "Invalid absolute duration tolerance ({:?}); expected a finite value between 0 and 3600 seconds",
                max_diff_secs
            ));
        }
        let orig_dur = original_duration_secs.ok_or_else(|| {
            anyhow!(
                "Strict duration check failed: original duration metadata is missing (absolute tolerance {:.3}s)",
                max_diff_secs
            )
        })?;
        let new_dur = output_duration_secs.ok_or_else(|| {
            anyhow!(
                "Strict duration check failed: output duration metadata is missing (absolute tolerance {:.3}s)",
                max_diff_secs
            )
        })?;
        if !orig_dur.is_finite() || orig_dur < 0.0 {
            return Err(anyhow!(
                "Strict duration check failed: original duration is invalid ({:?})",
                orig_dur
            ));
        }
        if !new_dur.is_finite() || new_dur < 0.0 {
            return Err(anyhow!(
                "Strict duration check failed: output duration is invalid ({:?})",
                new_dur
            ));
        }
        // ffprobe reports microseconds. Subtracting binary seconds first can turn an
        // exact 1s boundary (e.g. 1.003 → 2.003) into a false rejection.
        let micros = |secs: f64| (secs * 1_000_000.0).round();
        let diff_secs = (micros(new_dur) - micros(orig_dur)).abs() / 1_000_000.0;
        if !diff_secs.is_finite() || diff_secs > max_diff_secs {
            return Err(anyhow!(
                "Duration mismatch after encode: original {:.3}s vs output {:.3}s ({:.3}s > {:.3}s absolute tolerance)",
                orig_dur,
                new_dur,
                diff_secs,
                max_diff_secs
            ));
        }
        return Ok(());
    }

    if let (Some(orig_dur), Some(new_dur)) = (original_duration_secs, output_duration_secs) {
        if orig_dur.is_finite() && new_dur.is_finite() && orig_dur > 5.0 {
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

    Ok(())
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

    verify_duration_tolerance(original_duration_secs, probe.duration_secs, profile)?;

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
pub(crate) fn sync_parent_dir(dir: &Path) -> Result<()> {
    let d = std::fs::File::open(dir)
        .with_context(|| format!("open destination directory {} for fsync", dir.display()))?;
    d.sync_all()
        .with_context(|| format!("fsync destination directory {}", dir.display()))?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn sync_parent_dir(_dir: &Path) -> Result<()> {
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
    replace_file_safely_checked(
        original_path, cache_file, destination_path, remove_original_if_different,
        owned_previous_output, remove_previous_output_if_different, None,
    ).await
}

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
    pub fn from_metadata(meta: &std::fs::Metadata) -> Result<Self> {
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

pub fn read_file_identity_blocking(path: &Path) -> Result<FileIdentity> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("Cached output missing or unreadable: {}", path.display()))?;
    ensure!(
        meta.file_type().is_file(),
        "Cached output is not a regular file: {}",
        path.display()
    );
    FileIdentity::from_metadata(&meta)
}

/// Runs on the blocking pool against the destination-side temporary file, after
/// transfer and before publication. On failure the original and stage remain intact.
pub type PublicationCheck = Box<dyn FnOnce(&Path) -> Result<()> + Send>;

pub async fn replace_file_safely_checked(
    original_path: &Path,
    cache_file: &Path,
    destination_path: &Path,
    remove_original_if_different: bool,
    owned_previous_output: Option<&Path>,
    remove_previous_output_if_different: bool,
    check: Option<PublicationCheck>,
) -> Result<PathBuf> {
    Ok(publish_file_checked(
        original_path,
        cache_file,
        destination_path,
        remove_original_if_different,
        owned_previous_output,
        remove_previous_output_if_different,
        check,
    )
    .await?
    .path)
}

pub struct PublishedFile {
    pub path: PathBuf,
    pub removed_bytes: i64,
    pub written_bytes: i64,
}

// Count logical file lengths, not allocated filesystem blocks. Only credit a
// superseded path if the rename or unlink actually succeeded.
async fn remove_superseded_file(path: &Path) -> i64 {
    let Ok(metadata) = fs::symlink_metadata(path).await else {
        return 0;
    };
    if !metadata.is_file() || fs::remove_file(path).await.is_err() {
        return 0;
    }
    if let Some(parent) = path.parent() {
        let dir = parent.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || sync_parent_dir(&dir)).await;
    }
    metadata.len() as i64
}

pub async fn publish_file_checked(
    original_path: &Path,
    cache_file: &Path,
    destination_path: &Path,
    remove_original_if_different: bool,
    owned_previous_output: Option<&Path>,
    remove_previous_output_if_different: bool,
    check: Option<PublicationCheck>,
) -> Result<PublishedFile> {
    publish_file_with_subtitles(original_path, cache_file, destination_path,
        remove_original_if_different, owned_previous_output, remove_previous_output_if_different,
        check, Default::default()).await
}

pub async fn publish_file_with_subtitles(
    original_path: &Path,
    cache_file: &Path,
    destination_path: &Path,
    remove_original_if_different: bool,
    owned_previous_output: Option<&Path>,
    remove_previous_output_if_different: bool,
    check: Option<PublicationCheck>,
    subtitles: crate::subtitles::PendingSubtitles,
) -> Result<PublishedFile> {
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
    let tmp_dest = dest_dir.join(format!(".{dest_name}.{}.helm.tmp", uuid::Uuid::new_v4()));

    // Keep a reviewable stage available until the final check passes. A hard link
    // pins the inode even if the cache pathname is subsequently replaced.
    let transferred = if check.is_some() {
        fs::hard_link(cache_file, &tmp_dest).await
    } else {
        fs::rename(cache_file, &tmp_dest).await
    };
    if transferred.is_err() {
        if let Err(err) = fs::copy(cache_file, &tmp_dest).await {
            let _ = fs::remove_file(&tmp_dest).await;
            return Err(err).with_context(|| format!("copy cache {} -> {}", cache_file.display(), tmp_dest.display()));
        }
    }

    let sync_path = tmp_dest.clone();
    let target = destination_path.to_path_buf();
    let source = original_path.to_owned();
    let prepared = tokio::task::spawn_blocking(move || -> Result<_> {
        let f = std::fs::File::open(&sync_path)?;
        f.sync_all()?;
        let written = i64::try_from(f.metadata()?.len())?;
        let replaced = if is_owned_target {
            match std::fs::symlink_metadata(&target) {
                Ok(m) if m.is_file() => i64::try_from(m.len())?,
                Ok(_) => 0,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(e) => return Err(e.into()),
            }
        } else {
            0
        };
        let guard = subtitles.publish_checked(&source, &sync_path, check)?;
        Ok((written, replaced, guard))
    }).await?;
    let (written_bytes, mut removed_bytes, subtitle_guard) = match prepared {
        Ok(sizes) => sizes,
        Err(err) => {
            let _ = fs::remove_file(&tmp_dest).await;
            return Err(err);
        }
    };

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

    subtitle_guard.commit();

    // Sync destination parent directory BEFORE unlinking an old file with a different extension
    let dir_to_sync = dest_dir.to_path_buf();
    tokio::task::spawn_blocking(move || sync_parent_dir(&dir_to_sync)).await??;

    // If extension changed in-place (e.g. .mp4 -> .mkv), remove old file only AFTER new entry is durable
    if remove_original_if_different && original_path != destination_path {
        removed_bytes += remove_superseded_file(original_path).await;
    }

    // Only remove a previous output when no other library owns it.
    if let Some(prev) = owned_previous_output {
        if remove_previous_output_if_different && prev != destination_path && prev != original_path
        {
            removed_bytes += remove_superseded_file(prev).await;
        }
    }

    // Clean up cache file if copy path was used
    if fs::metadata(cache_file).await.is_ok() {
        let _ = fs::remove_file(cache_file).await;
    }

    Ok(PublishedFile {
        path: destination_path.to_path_buf(),
        removed_bytes,
        written_bytes,
    })
}

// Pin the parent during the operation. On Linux, walk from / with O_NOFOLLOW on
// each directory, so replacing an ancestor with a symlink cannot redirect the move.
#[cfg(target_os = "linux")]
pub(crate) fn pin_dir(dir: &Path, create: bool) -> Result<(std::os::fd::OwnedFd, PathBuf)> {
    use rustix::fs::{mkdirat, open, openat, Mode, OFlags};
    use std::os::fd::AsRawFd;
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
    let mut fd = open("/", flags, Mode::empty())?;
    for comp in dir.components() {
        let seg = match comp {
            Component::RootDir => continue,
            Component::Normal(seg) => seg,
            _ => return Err(anyhow!("Refusing unsafe directory {}", dir.display())),
        };
        fd = match openat(&fd, seg, flags, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                match mkdirat(&fd, seg, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                openat(&fd, seg, flags, Mode::empty())?
            }
            other => other.with_context(|| format!("Refusing inaccessible or symlinked directory {}", dir.display()))?,
        };
    }
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()));
    Ok((fd, pinned))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn pin_dir(dir: &Path, create: bool) -> Result<((), PathBuf)> {
    if create {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::canonicalize(dir)? != dir {
        return Err(anyhow!("Refusing symlinked directory {}", dir.display()));
    }
    Ok(((), dir.to_path_buf()))
}

fn pinned_file(path: &Path) -> Result<(impl Sized, PathBuf)> {
    let (guard, dir) = pin_dir(path.parent().context("Missing parent")?, false)?;
    Ok((guard, dir.join(path.file_name().context("Missing filename")?)))
}

/// Paths are chosen once and journaled before the public source name is vacated.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QuarantineMove {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub restoring: bool,
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub index_move: Option<IndexMove>,
    token: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexMove {
    relative: String,
    name: String,
    identity: String,
}

impl QuarantineMove {
    fn new(source: PathBuf, destination: PathBuf, restoring: bool) -> Self {
        Self { source, destination, restoring, index_move: None, token: uuid::Uuid::new_v4().simple().to_string() }
    }

    pub fn quarantine_path(&self) -> &Path {
        if self.restoring { &self.source } else { &self.destination }
    }

    fn with_paths<T>(&self, op: impl FnOnce(&MovePaths) -> Result<T>) -> Result<T> {
        uuid::Uuid::parse_str(&self.token)?;
        let (_src_guard, source) = pinned_file(&self.source)?;
        let (_dst_guard, destination) = pinned_file(&self.destination)?;
        let private = source.parent().unwrap().join(format!(".helm-move-{}", self.token));
        let partial = destination.parent().unwrap().join(format!(".helm-copy-{}", self.token));
        op(&MovePaths { source, destination, private, partial })
    }

    /// A new move claims the source via rename into a newly created private directory.
    /// The original path is never unlinked, even if a replacement appears during copy.
    pub fn publish(&self) -> Result<()> {
        let _reservation = DestinationReservation::acquire(&self.destination)?;
        self.with_paths(|paths| {
            if exists(&paths.destination)? {
                return Err(anyhow!("Destination already exists: {}", self.destination.display()));
            }
            paths.claim()?;
            if let Some(index) = &self.index_move {
                let meta = std::fs::symlink_metadata(paths.payload()?)?;
                anyhow::ensure!(crate::cache::cache_identity(&meta).as_ref()==Some(&index.identity),
                    "Source changed before move");
            }
            paths.publish()
        })
    }

    /// A crash before publication usually rolls back. If another file took the
    /// source name, finish the move instead. Never overwrite either public path.
    pub fn recover(&self) -> Result<bool> {
        self.with_paths(|paths| {
            let payload = paths.payload()?;
            if !exists(&payload)? {
                anyhow::ensure!(regular(&paths.source)?, "Missing source and reserved payload");
                paths.remove_empty_dir()?;
                return Ok(false);
            }
            anyhow::ensure!(regular(&payload)?, "Invalid reserved payload");
            if exists(&paths.partial)? {
                std::fs::remove_file(&paths.partial)?;
            }
            if exists(&paths.destination)? {
                // The process may have stopped after publication but before the
                // SQLite marker. Never adopt an unrelated colliding destination.
                if same_contents(&payload, &paths.destination)? {
                    return Ok(true);
                }
            } else if !exists(&paths.source)? {
                paths.rollback()?;
                return Ok(false);
            } else {
                paths.publish()?;
                return Ok(true);
            }
            paths.rollback()?;
            Ok(false)
        })
    }

    pub fn rollback(&self) -> Result<()> {
        self.with_paths(MovePaths::rollback)
    }

    // After a restart, either the private payload has already been removed or
    // the published destination must still match it before cleanup may proceed.
    pub fn verify_published(&self) -> Result<bool> {
        self.with_paths(|paths| {
            let payload = paths.payload()?;
            anyhow::ensure!(!exists(&payload)? || same_contents(&payload, &paths.destination)?,
                "Published file changed while the move was interrupted");
            Ok(true)
        })
    }

    pub fn sync_destination(&self) -> Result<()> {
        self.with_paths(|paths| {
            anyhow::ensure!(regular(&paths.destination)?, "Missing move destination");
            sync_parent_dir(paths.destination.parent().unwrap())
        })
    }

    /// Called only after SQLite has recorded the successful publication.
    pub fn cleanup(&self) -> Result<()> {
        self.with_paths(|paths| {
            anyhow::ensure!(regular(&paths.destination)?, "Published destination is missing");
            let payload = paths.payload()?;
            if exists(&payload)? {
                std::fs::remove_file(&payload)?;
            }
            paths.remove_empty_dir()
        })
    }
}

fn exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn regular(path: &Path) -> Result<bool> {
    Ok(std::fs::symlink_metadata(path)?.is_file())
}

fn same_contents(a: &Path, b: &Path) -> Result<bool> {
    use std::io::Read;
    let left = std::fs::symlink_metadata(a)?;
    let right = std::fs::symlink_metadata(b)?;
    if !left.is_file() || !right.is_file() || left.len() != right.len() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if left.dev() == right.dev() && left.ino() == right.ino() {
            return Ok(true);
        }
    }
    let mut left = std::fs::File::open(a)?;
    let mut right = std::fs::File::open(b)?;
    let mut x = vec![0; 65536];
    let mut y = vec![0; 65536];
    loop {
        let n = left.read(&mut x)?;
        if n == 0 { return Ok(right.read(&mut y)? == 0); }
        right.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] { return Ok(false); }
    }
}

struct MovePaths {
    source: PathBuf,
    destination: PathBuf,
    private: PathBuf,
    partial: PathBuf,
}

impl MovePaths {
    fn payload(&self) -> Result<PathBuf> {
        if exists(&self.private)? {
            anyhow::ensure!(std::fs::symlink_metadata(&self.private)?.is_dir(), "Refusing symlinked reservation");
        }
        Ok(self.private.join("payload"))
    }

    fn claim(&self) -> Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.private)?;
        let payload = self.payload()?;
        std::fs::rename(&self.source, &payload)?;
        anyhow::ensure!(regular(&payload)?, "Refusing non-regular file or symlink");
        sync_parent_dir(&self.private)?;
        sync_parent_dir(self.source.parent().unwrap())
    }

    fn publish(&self) -> Result<()> {
        let payload = self.payload()?;
        match std::fs::hard_link(&payload, &self.destination) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e.into()),
            Err(_) => self.copy_payload(&payload)?,
        }
        Ok(())
    }

    fn copy_payload(&self, payload: &Path) -> Result<()> {
        let mut input = std::fs::File::open(payload)?;
        let meta = input.metadata()?;
        let mut output = std::fs::File::create_new(&self.partial)?;
        let tmp = tempfile::TempPath::try_from_path(self.partial.clone())?;
        let bytes = std::io::copy(&mut input, &mut output)?;
        let current = input.metadata()?;
        anyhow::ensure!(bytes == meta.len() && current.len() == bytes
            && current.modified()? == meta.modified()?, "Source changed during quarantine move");
        output.set_modified(meta.modified()?)?;
        output.set_permissions(meta.permissions())?;
        output.sync_all()?;
        drop(output);
        tmp.persist_noclobber(&self.destination).map_err(|e| e.error)?;
        Ok(())
    }

    fn rollback(&self) -> Result<()> {
        let payload = self.payload()?;
        if exists(&payload)? {
            let mut reserved = tempfile::TempPath::try_from_path(payload)?;
            // On collision, retain the reserved bytes for recovery, including on Drop.
            reserved.disable_cleanup(true);
            reserved.persist_noclobber(&self.source).map_err(|e| e.error)?;
        } else {
            anyhow::ensure!(regular(&self.source)?, "Source missing during rollback");
        }
        self.remove_empty_dir()
    }

    fn remove_empty_dir(&self) -> Result<()> {
        if exists(&self.private)? {
            std::fs::remove_dir(&self.private)?;
        }
        sync_parent_dir(self.source.parent().unwrap())
    }
}

/// Walk and create `relative_parent` subdirectories under `root`, rejecting any existing symlink
/// or non-directory component so destinations can never escape `root` via symlinked subfolders.
fn ensure_safe_subdir_under_root(root: &Path, relative_parent: Option<&Path>) -> Result<PathBuf> {
    std::fs::create_dir_all(root)
        .with_context(|| format!("create root directory {}", root.display()))?;
    let canon_root = std::fs::canonicalize(root)
        .with_context(|| format!("canonicalize root directory {}", root.display()))?;
    let mut cur = canon_root.clone();
    if let Some(rel) = relative_parent {
        for comp in rel.components() {
            let Component::Normal(seg) = comp else {
                return Err(anyhow!("Refusing unsafe relative directory {}", rel.display()));
            };
            cur.push(seg);
            #[cfg(not(target_os = "linux"))]
            if std::fs::symlink_metadata(&cur).is_ok_and(|m| !m.is_dir()) {
                return Err(anyhow!("Refusing symlinked subdirectory {}", cur.display()));
            }
        }
    }
    let _guard = pin_dir(&cur, true)?;
    let canon_cur = std::fs::canonicalize(&cur)
        .with_context(|| format!("canonicalize destination directory {}", cur.display()))?;
    if !canon_cur.starts_with(&canon_root) {
        return Err(anyhow!(
            "Destination directory {} escapes root {}",
            canon_cur.display(),
            canon_root.display()
        ));
    }
    Ok(canon_cur)
}

/// Plan a move of a corrupted library source file into `quarantine_root`, preserving sanitized relative
/// subdirectories (with symlink-escape protection) and picking a collision-safe unique name if a
/// file with the same name already exists in quarantine.
pub async fn plan_quarantine(
    source_path: &Path,
    relative_path: &str,
    quarantine_root: &Path,
) -> Result<QuarantineMove> {
    let src_meta = fs::symlink_metadata(source_path)
        .await
        .with_context(|| format!("source file missing at {}", source_path.display()))?;
    if src_meta.file_type().is_symlink() || !src_meta.is_file() {
        return Err(anyhow!(
            "Refusing to quarantine non-regular file or symlink: {}",
            source_path.display()
        ));
    }

    let qr = quarantine_root.to_path_buf();
    let rel_parent = Path::new(relative_path).parent().map(Path::to_path_buf);
    let dest_dir = tokio::task::spawn_blocking(move || {
        ensure_safe_subdir_under_root(&qr, rel_parent.as_deref())
    })
    .await??;

    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("source path has no valid filename"))?;
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");

    let mut candidate = dest_dir.join(file_name);
    if fs::symlink_metadata(&candidate).await.is_ok() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let unique = if ext.is_empty() {
            format!("{stem}.{nonce}")
        } else {
            format!("{stem}.{nonce}.{ext}")
        };
        candidate = dest_dir.join(unique);
    }

    let source = fs::canonicalize(source_path).await?;
    Ok(QuarantineMove::new(source, candidate, false))
}

fn verify_path_contained_in_root(target: &Path, root: &Path) -> Result<PathBuf> {
    let canon_root = std::fs::canonicalize(root)
        .with_context(|| format!("quarantine root does not exist: {}", root.display()))?;
    let meta = std::fs::symlink_metadata(target)
        .with_context(|| format!("quarantined file missing: {}", target.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(anyhow!(
            "Refusing to operate on non-regular file or symlink inside quarantine: {}",
            target.display()
        ));
    }
    let canon_target = std::fs::canonicalize(target)
        .with_context(|| format!("failed to canonicalize {}", target.display()))?;
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Err(anyhow!(
            "Path {} is outside configured quarantine directory {}",
            target.display(),
            root.display()
        ));
    }
    Ok(canon_target)
}

/// Verify that `restore_destination`'s parent directory chain contains no symlinks escaping
/// `allowed_source_roots`, creating missing subdirectories safely inside the matched root.
fn ensure_safe_restore_destination(
    restore_destination: &Path,
    allowed_source_roots: &[PathBuf],
) -> Result<PathBuf> {
    let file_name = restore_destination
        .file_name()
        .ok_or_else(|| anyhow!("restore destination has no filename"))?;
    let dest_parent = restore_destination
        .parent()
        .ok_or_else(|| anyhow!("restore destination has no parent"))?;

    if allowed_source_roots.is_empty() {
        return Err(anyhow!("Refusing restore without configured source roots"));
    }

    for root in allowed_source_roots {
        let Ok(canon_root) = std::fs::canonicalize(root) else {
            continue;
        };
        if let Ok(rel_parent) = dest_parent
            .strip_prefix(root)
            .or_else(|_| dest_parent.strip_prefix(&canon_root))
        {
            let safe_parent = ensure_safe_subdir_under_root(&canon_root, Some(rel_parent))?;
            return Ok(safe_parent.join(file_name));
        }
    }

    Err(anyhow!(
        "Restore destination {} is outside the library's configured source paths",
        restore_destination.display()
    ))
}

/// Plan a restore of a quarantined file back to its original library path, verifying containment inside
/// `quarantine_root`, symlink-safe destination containment inside `allowed_source_roots`, and
/// refusing to overwrite any existing file at `restore_destination`.
pub async fn plan_restore(
    quarantined_path: &Path,
    quarantine_root: &Path,
    restore_destination: &Path,
    allowed_source_roots: &[PathBuf],
) -> Result<QuarantineMove> {
    let qp = quarantined_path.to_path_buf();
    let qr = quarantine_root.to_path_buf();
    let rd = restore_destination.to_path_buf();
    let roots = allowed_source_roots.to_vec();
    let (verified_src, safe_dst) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf)> {
        let src = verify_path_contained_in_root(&qp, &qr)?;
        let dst = ensure_safe_restore_destination(&rd, &roots)?;
        Ok((src, dst))
    })
    .await??;
    Ok(QuarantineMove::new(verified_src, safe_dst, true))
}

pub async fn plan_library_move(
    source: &Path,
    root: &Path,
    relative: &Path,
) -> Result<QuarantineMove> {
    let mut plan = plan_restore(source, root, &root.join(relative), &[root.to_path_buf()]).await?;
    anyhow::ensure!(
        plan.source == source && plan.destination == root.join(relative),
        "Refusing symlinked move"
    );
    let meta = fs::symlink_metadata(source).await?;
    plan.restoring = false;
    plan.index_move = Some(IndexMove {
        relative: relative
            .to_str()
            .context("Invalid relative path")?
            .to_owned(),
        name: relative
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid filename")?
            .to_owned(),
        identity: crate::cache::cache_identity(&meta)
            .context("File identity unavailable or source linked")?,
    });
    Ok(plan)
}

/// Resolve only an already indexed regular source. Open the verified parent
/// through its descriptor and reject a substituted final component.
pub fn open_indexed_media(path: &Path, roots: &[PathBuf]) -> Result<std::fs::File> {
    let verified = roots
        .iter()
        .find_map(|root| verify_path_contained_in_root(path, root).ok())
        .context("File is outside configured source roots or unavailable")?;
    let (_guard, pinned) = pinned_file(&verified)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let file = options.open(pinned)?;
    anyhow::ensure!(file.metadata()?.is_file(), "Expected a media file");
    Ok(file)
}

/// Permanently delete a quarantined file after verifying it is a regular file strictly inside
/// `quarantine_root`. Succeeds idempotently if the file was already removed from disk.
pub async fn delete_quarantined_file(
    quarantined_path: &Path,
    quarantine_root: &Path,
) -> Result<()> {
    match fs::symlink_metadata(quarantined_path).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let qp = quarantined_path.to_path_buf();
    let qr = quarantine_root.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let verified = verify_path_contained_in_root(&qp, &qr)?;
        let (_guard, path) = pinned_file(&verified)?;
        std::fs::remove_file(path)
            .with_context(|| format!("remove quarantined file {}", verified.display()))?;
        Ok(())
    }).await?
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
    async fn publication_credits_only_superseded_paths() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("clip.mp4");
        let old_output = tmp.path().join("previous.mkv");
        let dest = tmp.path().join("clip.mkv");
        let cache = tmp.path().join("cache.mkv");
        std::fs::write(&src, [1; 30]).unwrap();
        std::fs::write(&old_output, [2; 10]).unwrap();
        std::fs::write(&cache, [3; 25]).unwrap();

        let result = publish_file_checked(&src, &cache, &dest, true, Some(&old_output), true, None)
            .await
            .unwrap();
        assert_eq!((result.removed_bytes, result.written_bytes), (40, 25));
        assert!(!src.exists() && !old_output.exists());
        assert!(dest.exists());

        // No deletion credit for a previous output that cannot be removed as a file.
        std::fs::create_dir(&old_output).unwrap();
        std::fs::write(&cache, [4; 30]).unwrap();
        let result =
            publish_file_checked(&dest, &cache, &dest, true, Some(&old_output), true, None)
                .await
                .unwrap();
        assert_eq!((result.removed_bytes, result.written_bytes), (25, 30));
        assert!(old_output.is_dir());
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

        let result = publish_file_checked(&src, &cache, &out, false, Some(&out), false, None)
            .await
            .unwrap();
        assert_eq!(result.path, out);
        assert_eq!(result.removed_bytes, b"previous helm output".len() as i64);
        assert_eq!(result.written_bytes, b"updated helm output".len() as i64);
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

        let result = publish_file_checked(&src, &cache, &new_out, false, Some(&prev_out), false, None)
            .await
            .unwrap();
        assert_eq!(result.path, new_out);
        assert_eq!(result.removed_bytes, 0);
        assert_eq!(result.written_bytes, b"new output mkv".len() as i64);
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

    async fn move_file_to_quarantine(source: &Path, rel: &str, root: &Path) -> Result<PathBuf> {
        let plan = plan_quarantine(source, rel, root).await?;
        plan.publish()?;
        plan.cleanup()?;
        Ok(plan.destination)
    }

    async fn restore_file_from_quarantine(q: &Path, root: &Path, dest: &Path, roots: &[PathBuf]) -> Result<()> {
        let plan = plan_restore(q, root, dest, roots).await?;
        plan.publish()?;
        plan.cleanup()
    }

    #[tokio::test]
    async fn replacement_survives_copy_and_cleanup_in_both_directions() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("movie.mkv");
        let q = tmp.path().join("quarantine");
        std::fs::write(&src, b"original").unwrap();
        let plan = plan_quarantine(&src, "movie.mkv", &q).await.unwrap();
        for restoring in [false, true] {
            let op = if restoring {
                plan_restore(&plan.destination, &q, &src, &[tmp.path().to_owned()]).await.unwrap()
            } else { plan.clone() };
            op.with_paths(|paths| {
                paths.claim()?;
                std::fs::write(&op.source, b"new file")?;
                paths.copy_payload(&paths.payload()?)
            }).unwrap();
            assert!(op.recover().unwrap());
            op.cleanup().unwrap();
            assert_eq!(std::fs::read(&op.source).unwrap(), b"new file");
            assert_eq!(std::fs::read(&op.destination).unwrap(), b"original");
            std::fs::remove_file(&op.source).unwrap();
        }
    }

    #[tokio::test]
    async fn interrupted_copy_rolls_back_without_clobbering_replacements() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("movie.mkv");
        let q = tmp.path().join("quarantine");
        std::fs::write(&src, b"original").unwrap();
        let plan = plan_quarantine(&src, "movie.mkv", &q).await.unwrap();
        plan.with_paths(|paths| {
            paths.claim()?;
            std::fs::write(&paths.partial, b"incomplete")?;
            Ok(())
        }).unwrap();
        assert!(!plan.recover().unwrap());
        assert_eq!(std::fs::read(&src).unwrap(), b"original");
        plan.with_paths(|paths| paths.claim()).unwrap();
        std::fs::write(&src, b"replacement").unwrap();
        assert!(plan.rollback().is_err());
        assert!(plan.recover().unwrap());
        plan.cleanup().unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), b"replacement");
        assert_eq!(std::fs::read(&plan.destination).unwrap(), b"original");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn quarantine_across_filesystems_preserves_data_and_refuses_overwrite() {
        use std::os::unix::fs::MetadataExt;
        let media = TempDir::new().unwrap();
        let Ok(quarantine) = TempDir::new_in("/dev/shm") else { return };
        if media.path().metadata().unwrap().dev() == quarantine.path().metadata().unwrap().dev() {
            return;
        }
        let src = media.path().join("sample.mkv");
        std::fs::write(&src, b"original").unwrap();
        let moved = move_file_to_quarantine(&src, "sample.mkv", quarantine.path()).await.unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&moved).unwrap(), b"original");
        let roots = [media.path().to_owned()];
        std::fs::write(&src, b"other").unwrap();
        assert!(restore_file_from_quarantine(&moved, quarantine.path(), &src, &roots).await.is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"other");
        std::fs::remove_file(&src).unwrap();
        restore_file_from_quarantine(&moved, quarantine.path(), &src, &roots).await.unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), b"original");
        assert!(!moved.exists());
    }

    #[tokio::test]
    async fn quarantine_move_collision_restore_and_containment_guards() {
        let tmp = TempDir::new().unwrap();
        let media_dir = tmp.path().join("media/Show");
        let q_dir = tmp.path().join("quarantine");
        let outside_dir = tmp.path().join("outside");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&q_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let src1 = media_dir.join("ep01.mkv");
        std::fs::write(&src1, b"corrupt-payload-1").unwrap();

        // 1. Move to quarantine preserves relative subdirectory
        let canon_q_dir = std::fs::canonicalize(&q_dir).unwrap();
        let q1 = move_file_to_quarantine(&src1, "Show/ep01.mkv", &q_dir)
            .await
            .unwrap();
        assert_eq!(q1, canon_q_dir.join("Show/ep01.mkv"));
        assert!(q1.exists());
        assert!(!src1.exists());

        // 2. Collision avoidance when same relative path is quarantined again
        std::fs::write(&src1, b"corrupt-payload-2").unwrap();
        let q2 = move_file_to_quarantine(&src1, "Show/ep01.mkv", &q_dir)
            .await
            .unwrap();
        assert_ne!(q2, q1);
        assert!(q2.starts_with(canon_q_dir.join("Show")));
        assert_eq!(std::fs::read(&q1).unwrap(), b"corrupt-payload-1");
        assert_eq!(std::fs::read(&q2).unwrap(), b"corrupt-payload-2");

        // 3. Restore refuses to overwrite an existing file at destination
        let allowed_roots = vec![tmp.path().join("media")];
        std::fs::write(&src1, b"fresh-good-copy").unwrap();
        assert!(restore_file_from_quarantine(&q1, &q_dir, &src1, &allowed_roots).await.is_err());
        assert_eq!(std::fs::read(&src1).unwrap(), b"fresh-good-copy");
        assert!(q1.exists());

        // 4. Restore succeeds when destination is clear
        std::fs::remove_file(&src1).unwrap();
        restore_file_from_quarantine(&q1, &q_dir, &src1, &allowed_roots).await.unwrap();
        assert_eq!(std::fs::read(&src1).unwrap(), b"corrupt-payload-1");
        assert!(!q1.exists());

        // 5. Symlinked subdirectory inside quarantine_root must be rejected (no escape)
        #[cfg(unix)]
        {
            let escape_link = q_dir.join("EscapeShow");
            std::os::unix::fs::symlink(&outside_dir, &escape_link).unwrap();
            let esc_src = tmp.path().join("media/EscapeShow/bad.mkv");
            std::fs::create_dir_all(esc_src.parent().unwrap()).unwrap();
            std::fs::write(&esc_src, b"do-not-escape").unwrap();
            assert!(
                move_file_to_quarantine(&esc_src, "EscapeShow/bad.mkv", &q_dir)
                    .await
                    .is_err(),
                "symlinked subdirectory inside quarantine must be rejected"
            );
            assert!(esc_src.exists(), "source must remain untouched when symlink escape is blocked");
            assert!(!outside_dir.join("bad.mkv").exists());
        }

        // 5. Containment check refuses deleting or restoring files outside quarantine_root
        let outside_file = outside_dir.join("important.mkv");
        std::fs::write(&outside_file, b"keep-me").unwrap();
        assert!(delete_quarantined_file(&outside_file, &q_dir).await.is_err());
        assert!(outside_file.exists());

        // 6. Verified permanent delete removes quarantined file and is idempotent on missing
        delete_quarantined_file(&q2, &q_dir).await.unwrap();
        assert!(!q2.exists());
        delete_quarantined_file(&q2, &q_dir).await.unwrap();
    }

    #[test]
    fn absolute_duration_tolerance_enforces_exact_one_second_limit_on_short_and_long_inputs() {
        let mut strict = TranscodeProfile::default();
        strict.duration_tolerance_pct = 50.0; // Must be overridden by absolute mode
        strict.duration_tolerance_secs = Some(1.0);

        // Short input (<= 5s, where percent mode skips duration checks)
        assert!(verify_duration_tolerance(Some(1.003), Some(2.003), &strict).is_ok());
        assert!(verify_duration_tolerance(Some(1.003), Some(2.003001), &strict).is_err());
        let short_orig = 3.0;
        assert!(verify_duration_tolerance(Some(short_orig), Some(2.0), &strict).is_ok());
        assert!(verify_duration_tolerance(Some(short_orig), Some(4.0), &strict).is_ok());
        assert!(verify_duration_tolerance(Some(short_orig), Some(1.999), &strict).is_err());
        assert!(verify_duration_tolerance(Some(short_orig), Some(4.001), &strict).is_err());

        // Long input (2h, where 50% would allow 3600s)
        let long_orig = 7200.0;
        assert!(verify_duration_tolerance(Some(long_orig), Some(7199.0), &strict).is_ok());
        assert!(verify_duration_tolerance(Some(long_orig), Some(7201.0), &strict).is_ok());
        assert!(verify_duration_tolerance(Some(long_orig), Some(7198.999), &strict).is_err());
        assert!(verify_duration_tolerance(Some(long_orig), Some(7201.001), &strict).is_err());

        // Overrides a tighter percentage limit as well (1% of 20s = 0.2s, but 1.0s absolute allows ±0.8s)
        let mut strict_over_tight_pct = TranscodeProfile::default();
        strict_over_tight_pct.duration_tolerance_pct = 1.0;
        strict_over_tight_pct.duration_tolerance_secs = Some(1.0);
        assert!(verify_duration_tolerance(Some(20.0), Some(20.8), &strict_over_tight_pct).is_ok());
        assert!(verify_duration_tolerance(Some(20.0), Some(19.2), &strict_over_tight_pct).is_ok());
        assert!(verify_duration_tolerance(Some(20.0), Some(21.01), &strict_over_tight_pct).is_err());
        assert!(verify_duration_tolerance(Some(20.0), Some(18.99), &strict_over_tight_pct).is_err());

        // Strict mode fails closed on missing, non-finite, or negative durations
        assert!(verify_duration_tolerance(None, Some(10.0), &strict).is_err());
        assert!(verify_duration_tolerance(Some(10.0), None, &strict).is_err());
        assert!(verify_duration_tolerance(None, None, &strict).is_err());
        assert!(verify_duration_tolerance(Some(f64::NAN), Some(10.0), &strict).is_err());
        assert!(verify_duration_tolerance(Some(10.0), Some(f64::NAN), &strict).is_err());
        assert!(verify_duration_tolerance(Some(f64::INFINITY), Some(f64::INFINITY), &strict).is_err());
        assert!(verify_duration_tolerance(Some(10.0), Some(f64::NEG_INFINITY), &strict).is_err());
        assert!(verify_duration_tolerance(Some(-1.0), Some(0.0), &strict).is_err());
        assert!(verify_duration_tolerance(Some(0.0), Some(-1.0), &strict).is_err());

        // Invalid tolerance values fail closed
        for bad_tol in [f64::NAN, -0.1, f64::INFINITY, 3600.1] {
            let mut bad = strict.clone();
            bad.duration_tolerance_secs = Some(bad_tol);
            assert!(verify_duration_tolerance(Some(10.0), Some(10.0), &bad).is_err());
        }

        // Percent fallback when duration_tolerance_secs is None preserves existing behavior
        let pct_only = TranscodeProfile {
            duration_tolerance_pct: 5.0,
            duration_tolerance_secs: None,
            ..Default::default()
        };
        assert!(verify_duration_tolerance(Some(3.0), Some(1.0), &pct_only).is_ok());
        assert!(verify_duration_tolerance(None, Some(10.0), &pct_only).is_ok());
        assert!(verify_duration_tolerance(Some(100.0), Some(104.9), &pct_only).is_ok());
        assert!(verify_duration_tolerance(Some(100.0), Some(105.1), &pct_only).is_err());
    }

    #[tokio::test]
    async fn verify_output_file_enforces_strict_absolute_duration_on_short_clip() {
        let tmp = TempDir::new().unwrap();
        let clip = tmp.path().join("short.mkv");

        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=2:size=160x120:rate=24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
            ])
            .arg(&clip)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success(), "ffmpeg short testsrc failed");

        let probed = probe_file(&clip).await.unwrap();
        let actual_dur = probed.duration_secs.expect("short clip should have duration");
        assert!(actual_dur <= 5.0, "expected short clip <= 5s, got {actual_dur}");

        let profile = TranscodeProfile {
            target_container: "mkv".into(),
            reject_if_larger: false,
            duration_tolerance_pct: 50.0,
            duration_tolerance_secs: Some(1.0),
            ..Default::default()
        };

        // Exact ±1.0s passes
        assert!(verify_output_file(&clip, 0, Some(actual_dur - 1.0), &profile).await.is_ok());
        assert!(verify_output_file(&clip, 0, Some(actual_dur + 1.0), &profile).await.is_ok());
        // Beyond ±1.0s on either side fails even though clip is <= 5s
        assert!(verify_output_file(&clip, 0, Some(actual_dur - 1.01), &profile).await.is_err());
        assert!(verify_output_file(&clip, 0, Some(actual_dur + 1.01), &profile).await.is_err());
        // Missing or non-finite original duration fails closed
        assert!(verify_output_file(&clip, 0, None, &profile).await.is_err());
        assert!(verify_output_file(&clip, 0, Some(f64::NAN), &profile).await.is_err());
    }
}
